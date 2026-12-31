//! Read-only compiler evidence from validated producer records.

use std::io::Write;

use super::{
    EXIT_FAILED, Environment, Failed, Format,
    args::Parsed,
    plan,
    query::{Operation, inputs, summary},
    records,
};
use crate::{
    evidence::Kind,
    ops::query::{self, Request},
    sys::rt,
    toolchain::Mode,
};

/// Prints known facts and missing work. It starts no compiler action or tracer acquisition.
pub(super) async fn run(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let mode = match parsed.value("mode") {
        Some("build") => Mode::Build,
        _ => Mode::Check,
    };
    let wanted = plan::request(parsed, mode)?;
    let mut kinds: Vec<_> = parsed.values("fact").filter_map(Kind::named).collect();
    if kinds.is_empty() {
        kinds = Kind::t0();
    }
    let request = Request {
        locked: true,
        ..inputs.request()
    };
    let operation = Operation::start("Reading evidence", format, environment, &inputs.counts);
    let answer = query::evidence(runtime, &request, &wanted, (mode, &kinds)).await;
    let (known, elapsed) = operation.answer(answer, (stdout, stderr))?;
    for unit in known {
        let result = match format {
            Format::Json => writeln!(stdout, "{}", unit.json(&kinds)),
            Format::Human => (|| -> std::io::Result<()> {
                writeln!(
                    stdout,
                    "{}:{} ({})",
                    unit.record.package, unit.record.krate, unit.record.target
                )?;
                for &kind in &kinds {
                    writeln!(stdout, "  {}: {}", kind.name(), unit.coverage(kind).name())?;
                    for diagnostic in unit.diagnostics(kind) {
                        write!(
                            stdout,
                            "{}",
                            super::render::compiler(&diagnostic.rendered(), environment.stdout_color)
                        )?;
                    }
                }
                if let Some(reason) = &unit.record.missing {
                    writeln!(stdout, "  missing producer: {reason}")?;
                }
                Ok(())
            })(),
        };
        // A closed output ends the results, as for the other query views.
        if result.is_err() {
            break;
        }
    }
    summary(stderr, format, "query", elapsed, &inputs.counts);
    Ok(())
}

/// `sr query invariants`: the unused-dependency invariant of each selected package, then each row of its
/// other invariants, from the plan and the retained facts of each of its policy contexts. It starts no compiler. A
/// readable report exits 0, also with findings.
pub(super) async fn invariants(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let wanted = plan::request(parsed, Mode::Check)?;
    let request = Request {
        locked: true,
        ..inputs.request()
    };
    let operation = Operation::start("Reading evidence", format, environment, &inputs.counts);
    let read = match query::contexts(runtime, &request, (&wanted, crate::plan::contexts), true).await {
        Ok(mut contexts) => {
            let answers = contexts.invariants(runtime).await;
            let minimums = contexts.minimums(runtime).await;
            let locks = contexts.duplicates(runtime).await;
            let closed = contexts.close(runtime, &request).await;
            let answers = answers.and_then(|answers| Ok((answers, minimums?, locks?)));
            (answers, closed.warnings, closed.result)
        }
        Err(answer) => (Ok((Vec::new(), Vec::new(), Vec::new())), answer.warnings, answer.result),
    };
    let elapsed = operation.end();
    let (answers, warnings, closed) = read;
    super::reports(&warnings, format, environment, (stdout, stderr));
    closed.map_err(|errors| (errors, EXIT_FAILED))?;
    let (answers, minimums, locks) = answers.map_err(|errors| (errors, EXIT_FAILED))?;
    for (checked, rows) in answers {
        let minimum = minimums.iter().filter(|row| row.package == checked.package);
        let written = match format {
            Format::Json => stdout.write_all(records::invariant(&checked).as_bytes()),
            Format::Human => (|| -> std::io::Result<()> {
                let answer = &checked.answer;
                writeln!(stdout, "{}: unused dependencies {}", checked.package, checked.result())?;
                let entries = (answer.unused.iter().map(|unused| ("unused", &unused.entry)))
                    .chain(answer.features.iter().map(|(entry, _)| ("feature only", entry)))
                    .chain(answer.doctests.iter().map(|entry| ("doctests only", entry)))
                    .chain(answer.unmet.iter().map(|entry| ("unmet condition", entry)))
                    .chain(answer.attributed.iter().map(|entry| ("source attribute", entry)))
                    .chain(answer.nightly.iter().map(|entry| ("nightly only", entry)))
                    .chain(answer.outside.iter().map(|entry| ("outside policy", entry)))
                    .chain((answer.named.iter()).map(|(unused, _)| ("named in source", &unused.entry)))
                    .chain((answer.allowed.iter()).map(|(entry, _)| ("allowed", entry)));
                for (kind, entry) in entries {
                    writeln!(stdout, "  {kind}: `{}` in `[{}]`", entry.alias, entry.class.table())?;
                }
                for (entry, _) in &answer.test_only {
                    writeln!(
                        stdout,
                        "  test only: consider moving `{}` from `[deps]` to `[test-deps]`",
                        entry.alias
                    )?;
                }
                for missing in &answer.missing {
                    writeln!(stdout, "  missing: {missing}")?;
                }
                for stale in &answer.stale {
                    writeln!(stdout, "  stale allowance: `{}`", stale.alias)?;
                }
                Ok(())
            })(),
        };
        // A closed output ends the results, as for the other query views.
        if written
            .and_then(|()| {
                rows.iter()
                    .chain(minimum)
                    .try_for_each(|row| self::row(stdout, row, format))
            })
            .is_err()
        {
            break;
        }
    }
    // A closed output ends the results.
    drop(locks.iter().try_for_each(|row| self::row(stdout, row, format)));
    summary(stderr, format, "query", elapsed, &inputs.counts);
    Ok(())
}

/// Writes one row of `sr query invariants`: its record, or its lines for people.
fn row(stdout: &mut impl Write, row: &crate::evidence::rows::Row, format: Format) -> std::io::Result<()> {
    if format == Format::Json {
        return stdout.write_all(records::row(row).as_bytes());
    }
    let owner = row.lock.as_deref().unwrap_or(&row.package);
    writeln!(stdout, "{owner}: {} {}", row.invariant.replace('-', " "), row.result())?;
    for finding in &row.findings {
        match &finding.place {
            Some(place) => writeln!(stdout, "  found: `{place}`: {}", finding.message)?,
            None => writeln!(stdout, "  found: {}", finding.message)?,
        }
    }
    for missing in &row.missing {
        writeln!(stdout, "  missing: {missing}")?;
    }
    Ok(())
}
