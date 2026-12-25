//! `sr fmt`: the diff of each crate root that drifts, then one summary line, or a `format` record for each
//! crate root.

use std::{io::Write, path::PathBuf};

use super::{
    EXIT_FAILED, EXIT_USAGE, Environment, Failed, Format,
    args::Parsed,
    ci::Ci,
    query::{Operation, inputs},
    records,
    term::{count, outcome},
};
use crate::{
    diagnostic::Diagnostic,
    ops::query::{self, Request},
    sys::{fs::normal, rt},
};

/// `sr fmt`: rewrites each crate root that drifts. `sr fmt --check`, when `check`: prints the diff of each, then SR5018.
/// Both end with the error of each file or crate root that the formatter could not format.
pub(super) async fn fmt(
    runtime: &rt::Context,
    (parsed, ci): (&Parsed, Option<&Ci>),
    check: bool,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = Request {
        held: ci.map(|ci| &ci.held),
        ..inputs.request()
    };
    let operation = Operation::start("Formatting", format, environment, &inputs.counts);
    let answer = query::fmt(runtime, &request, check).await;
    let elapsed = operation.end();
    for warning in (answer.warnings.iter()).chain(answer.result.iter().flat_map(|fmt| &fmt.warnings)) {
        super::report(stderr, stdout, warning, format, environment);
    }
    let fmt = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    let roots = &fmt.formats.roots;
    let drifting: Vec<_> = roots.iter().filter(|root| root.drift.is_some()).collect();
    match format {
        // A diff is a result, so it goes to stdout, as `cargo fmt --check` gives it.
        Format::Human => {
            for diff in &fmt.diffs {
                super::emit(stdout, diff);
            }
        }
        Format::Json => {
            // The check of a crate root with an error is not complete, so no record says that it has no drift.
            for root in (roots.iter()).filter(|root| root.errors.is_empty() || root.drift.is_some()) {
                super::emit(stdout, records::format(root).as_bytes());
            }
        }
    }
    let mut errors: Vec<_> = roots.iter().flat_map(|root| &root.errors).cloned().collect();
    let total = roots.len();
    if !drifting.is_empty() {
        let message = format!(
            "format drift · {} of {} drift",
            drifting.len(),
            count(total, "crate root")
        );
        let mut error = Diagnostic::error("SR5018", message).help("run `sr fmt` to rewrite them");
        for root in &drifting {
            error = error.note(format!("`{}` drifts", root.path));
        }
        errors.push(error);
    }
    if !errors.is_empty() {
        return Err((errors, EXIT_FAILED));
    }
    if format == Format::Human {
        let done = match check {
            true => format!("{} checked", count(total, "crate root")),
            false => format!(
                "{} rewritten, {} unchanged",
                fmt.rewritten.len(),
                total - fmt.rewritten.len()
            ),
        };
        outcome(stderr, "fmt", "passed", elapsed, &done);
    }
    Ok(())
}

/// `sr fmt --stdin <path>`: standard input, formatted as `sr fmt` formats the file `path`, on standard output, or with
/// `--format json` as a `formatted` record. A directory stands for a file in it. So
/// `rust-analyzer.rustfmt.overrideCommand` is `["sr", "fmt", "--stdin", "."]`: rust-analyzer gives no path, and runs
/// it in the directory of the file. SR0005 with `--check`, SR0012 when standard input cannot be read, and SR1010 when
/// the project of `path` is a Cargo checkout with no `subrosa.toml`.
pub(super) async fn stdin(
    runtime: &rt::Context,
    parsed: &Parsed,
    (path, check): (&str, bool),
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    if check {
        let error = Diagnostic::error("SR0005", "`--stdin` prints the text, and `--check` checks the files");
        return Err((vec![error.help("give one of them")], EXIT_USAGE));
    }
    let inputs = inputs(parsed)?;
    let budget = runtime.buffers().clone();
    let read = runtime
        .blocking(0, move || budget.read(std::io::stdin().lock(), 0))
        .await;
    let text = read.map_err(|error| {
        let error = Diagnostic::error("SR0012", format!("cannot read standard input: {error}"));
        (vec![error], EXIT_FAILED)
    })?;
    let text = text.to_vec();
    let named = normal(&std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path)));
    let start = match named.is_dir() {
        true => named.as_path(),
        false => named.parent().unwrap_or(&named),
    };
    // The read of the whole text comes first, so an editor that writes it meets no closed pipe.
    let request = Request {
        start,
        ..inputs.request()
    };
    let operation = Operation::start("Formatting", format, environment, &inputs.counts);
    let answer = query::fmt_text(runtime, &request, (&named, text)).await;
    let ((text, warnings), _) = operation.answer(answer, (stdout, stderr))?;
    super::reports(&warnings, format, environment, (stdout, stderr));
    // A closed output ends the result. It is not a failure.
    drop(match format {
        Format::Human => stdout.write_all(&text),
        Format::Json => stdout.write_all(records::formatted(path, &String::from_utf8_lossy(&text)).as_bytes()),
    });
    Ok(())
}
