//! `sr store gc`, `sr store stats`, `sr store verify`, and `sr clean`: one sweep of the store, the bytes of
//! each of its classes, a check of each record and tree, or the removal of the roots of a workspace.

use std::{fmt::Write as _, io::Write};

use super::{
    Environment, Failed, Format,
    args::Parsed,
    query::{Operation, inputs},
    records,
    term::{count, duration},
};
use crate::{
    diagnostic::{Diagnostic, bytes},
    ops::store,
    sys::rt,
};

/// `sr store gc`: one sweep of the store. Each path that a removal left is the warning SR5022.
pub(super) async fn gc(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let operation = Operation::start("Collecting", format, environment, &inputs.counts);
    let answer = store::gc(runtime, &request, parsed.flag("ci")).await;
    let (swept, elapsed) = operation.answer(answer, (stdout, stderr))?;
    for path in &swept.left {
        let warning = Diagnostic::warning("SR5022", format!("cleanup left `{path}` in the store"));
        super::report(stderr, stdout, &warning, format, environment);
    }
    match format {
        Format::Json => super::emit(stdout, records::gc(&swept).as_bytes()),
        Format::Human => {
            let items = usize::try_from(swept.items).unwrap_or(usize::MAX);
            let mut done = format!(
                "{} removed ({}) · {} → {}",
                bytes(swept.removed),
                count(items, "item"),
                bytes(swept.before),
                bytes(swept.after)
            );
            if swept.waiting > 0 {
                write!(done, " · {} wait for operations that run", bytes(swept.waiting)).unwrap_or_default();
            }
            writeln!(stderr, "Finished gc in {} · {done}", duration(elapsed)).unwrap_or_default();
        }
    }
    Ok(())
}

/// `sr store stats`: the bytes of each class of the store, one line each, then one line of the store. Each path that a
/// removal left is the warning SR5022.
pub(super) async fn stats(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let operation = Operation::start("Counting", format, environment, &inputs.counts);
    let answer = store::stats(runtime, &request).await;
    let (stats, _) = operation.answer(answer, (stdout, stderr))?;
    for path in &stats.left {
        let warning = Diagnostic::warning("SR5022", format!("cleanup left `{path}` in the store"));
        super::report(stderr, stdout, &warning, format, environment);
    }
    let text = match format {
        Format::Json => records::stats(&stats),
        Format::Human => {
            let mut text = format!(
                "{:<11}{:>10}{:>11}{:>11}{:>13}\n",
                "class", "logical", "physical", "pinned", "reclaimable"
            );
            for class in &stats.classes {
                writeln!(
                    text,
                    "{:<11}{:>10}{:>11}{:>11}{:>13}",
                    class.name,
                    bytes(class.logical),
                    bytes(class.physical),
                    bytes(class.pinned),
                    bytes(class.reclaimable)
                )
                .unwrap_or_default();
            }
            write!(
                text,
                "store  {} · {} of {} · working set {} · {} free",
                stats.path.display(),
                bytes(stats.physical),
                bytes(stats.size),
                bytes(stats.working),
                bytes(stats.free)
            )
            .unwrap_or_default();
            if stats.waiting > 0 {
                write!(text, " · {} wait for operations that run", bytes(stats.waiting)).unwrap_or_default();
            }
            text + "\n"
        }
    };
    super::emit(stdout, text.as_bytes());
    Ok(())
}

/// `sr clean`: the removal of the roots of the workspace of the working directory, then one summary line, or one record.
/// Each path that a removal left is the warning SR5022.
pub(super) async fn clean(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let operation = Operation::start("Cleaning", format, environment, &inputs.counts);
    let answer = store::clean(runtime, &request).await;
    let (cleaned, elapsed) = operation.answer(answer, (stdout, stderr))?;
    for path in &cleaned.left {
        let warning = Diagnostic::warning("SR5022", format!("cleanup left `{path}`"));
        super::report(stderr, stdout, &warning, format, environment);
    }
    match format {
        Format::Json => super::emit(stdout, records::clean(&cleaned).as_bytes()),
        Format::Human => {
            let slots = count(usize::try_from(cleaned.slots).unwrap_or(usize::MAX), "slot");
            writeln!(
                stderr,
                "Finished clean in {} · {} removed, with {slots}",
                duration(elapsed),
                bytes(cleaned.removed)
            )
            .unwrap_or_default();
        }
    }
    Ok(())
}

/// `sr store verify`: a check of each record, tree, and file of the store, which stops at the first mismatch (SR5021).
pub(super) async fn verify(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let operation = Operation::start("Verifying", format, environment, &inputs.counts);
    let answer = store::verify(runtime, &request).await;
    let (verified, elapsed) = operation.answer(answer, (stdout, stderr))?;
    match format {
        Format::Json => super::emit(stdout, records::verify(&verified).as_bytes()),
        Format::Human => {
            let count = |value: u64, noun: &str| count(usize::try_from(value).unwrap_or(usize::MAX), noun);
            writeln!(
                stderr,
                "Finished verify in {} · {}, {}, and {} verified",
                duration(elapsed),
                count(verified.records, "record"),
                count(verified.trees, "tree"),
                count(verified.files, "file")
            )
            .unwrap_or_default();
        }
    }
    Ok(())
}

/// Signs the protected build job's handoff without starting any project process.
pub(super) async fn publish(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    if let Some(namespace) = parsed.value("verifier") {
        let key = store::team_verifier(namespace).map_err(|e| super::fail(e, super::EXIT_FAILED))?;
        match format {
            Format::Human => writeln!(stdout, "{key}").unwrap_or_default(),
            Format::Json => super::emit(stdout, records::remote_verifier(&key).as_bytes()),
        }
        return Ok(());
    }
    let inputs = inputs(parsed)?;
    let op = Operation::start("Publishing team builds", format, environment, &inputs.counts);
    let (published, _) = op.answer(store::publish_team(runtime, &inputs.request()).await, (stdout, stderr))?;
    match format {
        Format::Human => writeln!(stderr, "Published {published} team build records").unwrap_or_default(),
        Format::Json => super::emit(stdout, records::remote_published(published).as_bytes()),
    }
    Ok(())
}
