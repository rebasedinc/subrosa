//! `sr export`: the Cargo files of the project from its native files, and `sr export --check`, the
//! command of the `export` obligation of `sr ci`.

use std::{fmt::Write as _, io::Write};

use super::{
    EXIT_FAILED, Environment, Failed, Format,
    args::Parsed,
    ci::Ci,
    fail,
    query::{Operation, inputs},
    records,
    term::count,
};
use crate::{
    diagnostic::Diagnostic,
    ops::{
        export::{self, Checked, Status},
        query::Request,
    },
    sys::rt,
};

/// `sr export`: one line for each native item that the export leaves out, then `Wrote <file>` for each file that it
/// writes, then one summary line. JSON gives one `export` record for each file of the export. `--check` checks the
/// export ([`check`]), and SR8005 when git cannot list the index. It implies `--locked`, so it writes no lock.
pub(super) async fn export(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    if parsed.flag("check") {
        let locked = super::ci::locked(parsed);
        return match check(runtime, (&locked, None), format, environment, (stdout, stderr)).await? {
            Checked::Files(_) => Ok(()),
            Checked::Unlisted(why) => Err(fail(Diagnostic::error("SR8005", unlisted(&why)), EXIT_FAILED)),
        };
    }
    let inputs = inputs(parsed)?;
    let request = Request {
        locked: parsed.flag("locked"),
        ..inputs.request()
    };
    let operation = Operation::start("Exporting", format, environment, &inputs.counts);
    let answer = export::export(runtime, &request).await;
    operation.end();
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let exported = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    for line in &exported.lines {
        super::report(stderr, stdout, line, format, environment);
    }
    match format {
        Format::Json => {
            for (file, written) in &exported.files {
                let status = if *written { "written" } else { "unchanged" };
                super::emit(stdout, records::export(file, status, None).as_bytes());
            }
        }
        Format::Human => {
            for (file, _) in exported.files.iter().filter(|(_, written)| *written) {
                writeln!(stderr, "Wrote `{file}`").unwrap_or_default();
            }
            let written = exported.files.iter().filter(|(_, written)| *written).count();
            writeln!(
                stderr,
                "Finished export · {}, {written} written",
                count(exported.files.len(), "file")
            )
            .unwrap_or_default();
        }
    }
    Ok(())
}

/// `sr export --check`, and the `export` obligation of `sr ci` in the session of `ci`: writes nothing,
/// and gives what the check found. The lines of `sr export` come first when it is the next step. Then one summary line,
/// or with JSON an `export` record for each file that it compares or requires and one `export-check` record. In `sr ci`,
/// a project with no file to compare gives no line.
/// SR3013 when a file of the export that git tracks differs from it, or is missing. SR3013 also when git tracks the
/// root `Cargo.toml` and not the `Cargo.toml` of a member in its repository.
pub(super) async fn check(
    runtime: &rt::Context,
    (parsed, ci): (&Parsed, Option<&Ci>),
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<Checked, Failed> {
    let inputs = inputs(parsed)?;
    let request = Request {
        locked: parsed.flag("locked"),
        held: ci.map(|ci| &ci.held),
        ..inputs.request()
    };
    let operation = Operation::start("Checking", format, environment, &inputs.counts);
    let answer = export::check(runtime, &request).await;
    let elapsed = operation.end();
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let (checked, processes, lines) = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    for line in &lines {
        super::report(stderr, stdout, line, format, environment);
    }
    let files = match &checked {
        Checked::Files(files) => files.as_slice(),
        Checked::Unlisted(_) => &[],
    };
    if format == Format::Json {
        for (file, status) in files {
            let line = match status {
                Status::Stale(line, ..) => Some(*line),
                _ => None,
            };
            super::emit(stdout, records::export(file, status.as_str(), line).as_bytes());
        }
        let applies = !matches!(&checked, Checked::Files(files) if files.is_empty());
        super::emit(stdout, records::export_check(applies, processes).as_bytes());
    }
    // A tracked legacy `rust-toolchain` is no file of the export, and `sr export` removes none.
    let legacy = (files.iter()).any(|(file, status)| file == export::LEGACY && matches!(status, Status::Stale(..)));
    let exported: Vec<&(String, Status)> = files.iter().filter(|(file, _)| file != export::LEGACY).collect();
    let notes: Vec<String> = exported
        .iter()
        .filter_map(|(file, status)| note(file, status))
        .collect();
    if !notes.is_empty() || legacy {
        let verb = if notes.len() == 1 { "differs" } else { "differ" };
        let message = match notes.len() {
            0 => "git tracks the legacy toolchain file `rust-toolchain`".to_owned(),
            differ => format!("{} of the export {verb} from what git tracks", count(differ, "file")),
        };
        let mut error = Diagnostic::error("SR3013", message);
        if !notes.is_empty() {
            error = error.help("run `sr export`, then commit each file");
        }
        // A Cargo file whose line 1 differs is no export, so it can hold a key with no native home.
        if (exported.iter()).any(|(file, status)| matches!(status, Status::Stale(1, ..)) && file != "Cargo.lock") {
            error = error.note(
                "`sr export` writes over each file whose line 1 differs, and each key of it with no native home \
                 leaves the project",
            );
        }
        for note in notes {
            error = error.note(note);
        }
        if legacy {
            error = error
                .note(format!(
                    "rustup reads `{}` in place of `rust-toolchain.toml`",
                    export::LEGACY
                ))
                .help(format!("remove `{}`, then commit the removal", export::LEGACY));
        }
        return Err((vec![error], EXIT_FAILED));
    }
    if format == Format::Human
        && let Checked::Files(files) = &checked
    {
        let done = match files.len() {
            0 if ci.is_some() => None,
            0 => Some("git tracks no file of the export".to_owned()),
            compared => Some(format!("{}, each equal to its export", count(compared, "file"))),
        };
        if let Some(done) = done {
            if let Some(check) = environment.check {
                super::term::outcome(
                    stderr,
                    check,
                    "passed",
                    elapsed,
                    &format!("{} checked", count(files.len(), "file")),
                );
            } else {
                writeln!(stderr, "Finished export check · {done}").unwrap_or_default();
            }
        }
    }
    Ok(checked)
}

/// Why the `export` obligation is missing when git cannot list the index: `why`, the reason of git.
pub(super) fn unlisted(why: &str) -> String {
    format!("git cannot list the Cargo files that it tracks: {why}")
}

/// The note of SR3013 for the file `file` of the export, whose status is `status`. `None` for a file that holds its
/// export.
fn note(file: &str, status: &Status) -> Option<String> {
    let line = |line: &Option<String>| {
        line.as_ref()
            .map_or_else(|| "no line".to_owned(), |line| format!("`{line}`"))
    };
    Some(match status {
        Status::Fresh => return None,
        Status::Stale(at, held, export) => {
            format!("`{file}`, line {at}: {}, the export has {}", line(held), line(export))
        }
        Status::Missing => format!("`{file}` is missing"),
        Status::Untracked => match file.strip_suffix(crate::view::cargo::export::script::NAME) {
            Some(dir) => format!("git does not track `{file}`, which `{dir}Cargo.toml` names"),
            None => format!("git does not track `{file}`, which the root `Cargo.toml` names"),
        },
    })
}
