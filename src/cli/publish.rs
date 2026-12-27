//! `sr publish` and `sr yank`: the steps of `sr package`, then one line or record for the publish of each
//! archive, and the line or the record of a yank.

use std::{fmt::Write as _, io::Write};

use super::{
    EXIT_FAILED, EXIT_USAGE, Environment, Failed, Format,
    args::Parsed,
    query::{Operation, inputs},
    records,
    term::{count, duration},
};
use crate::{
    diagnostic::Diagnostic,
    ops::{
        package::Wanted,
        publish::{self, Outcome},
    },
    sys::rt,
};

/// `sr publish`: the output of the steps of `sr package`, then a line for each archive that the registry holds, with a
/// line of the time until its index listed it, then one summary line. The error that stopped the publish comes after
/// the line of each archive before it.
pub(super) async fn publish(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let wanted = publish::Wanted {
        package: Wanted {
            packages: parsed.values("package").map(str::to_owned).collect(),
            list: false,
            dirty: parsed.flag("allow-dirty"),
            verify: !parsed.flag("no-verify"),
            registry: parsed.value("registry").map(str::to_owned),
            rooted: environment.github.is_some(),
        },
        token: parsed.value("token").map(str::to_owned),
    };
    let operation = Operation::start("Publishing", format, environment, &inputs.counts);
    let answer = publish::publish(runtime, &request, &wanted).await;
    let elapsed = operation.end();
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let publishes = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    super::package::rendered(&publishes.packages, false, format, environment, (stdout, stderr))?;
    for published in &publishes.published {
        super::reports(&published.warnings, format, environment, (stdout, stderr));
        let named = format!("{} {}", published.name, published.version);
        // The first and the last 4 hex digits name a checksum for people.
        let sha256 = &published.sha256;
        let (head, tail) = (sha256.get(..4), sha256.get(sha256.len().saturating_sub(4)..));
        let short = format!("{}…{}", head.unwrap_or_default(), tail.unwrap_or_default());
        match (format, published.outcome) {
            (Format::Human, Outcome::Published) => {
                writeln!(stderr, "  Published {named} to {} · sha256 {short}", published.registry).unwrap_or_default();
                if let Some(indexed) = published.indexed {
                    writeln!(stderr, "    Indexed {named} in {}", duration(indexed)).unwrap_or_default();
                }
            }
            (Format::Human, Outcome::Present) => {
                writeln!(stderr, "    Present {named} in {} · sha256 {short}", published.registry).unwrap_or_default();
            }
            (Format::Human, Outcome::Unknown) => {}
            (Format::Json, _) => super::emit(stdout, records::publish(published).as_bytes()),
        }
    }
    super::reports(&publishes.warnings, format, environment, (stdout, stderr));
    if !publishes.errors.is_empty() {
        return Err((publishes.errors, EXIT_FAILED));
    }
    if format == Format::Human {
        writeln!(
            stderr,
            "Finished publish in {} · {}",
            duration(elapsed),
            count(publishes.published.len(), "package")
        )
        .unwrap_or_default();
    }
    Ok(())
}

/// `sr yank`: one line or one `yank` record, then one summary line.
pub(super) async fn yank(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let given = parsed.args.first().map_or("", String::as_str);
    let Some((name, version)) = given
        .split_once('@')
        .filter(|(name, version)| !name.is_empty() && !version.is_empty())
    else {
        let error = Diagnostic::error(
            "SR0004",
            format!("`{given}` is not a valid value for the version to yank"),
        )
        .help("write `<name>@<version>`, such as `app@0.1.0`");
        return Err((vec![error], EXIT_USAGE));
    };
    let wanted = publish::Yank {
        name: name.to_owned(),
        version: version.to_owned(),
        undo: parsed.flag("undo"),
        registry: parsed.value("registry").map(str::to_owned),
        token: parsed.value("token").map(str::to_owned),
    };
    let operation = Operation::start("Yanking", format, environment, &inputs.counts);
    let answer = publish::yank(runtime, &request, &wanted).await;
    let (yanked, elapsed) = operation.answer(answer, (stdout, stderr))?;
    super::reports(&yanked.warnings, format, environment, (stdout, stderr));
    let named = format!("{} {}", yanked.name, yanked.version);
    match format {
        Format::Human => {
            let verb = if yanked.yanked { "     Yanked" } else { "   Unyanked" };
            writeln!(stderr, "{verb} {named} in {}", yanked.registry).unwrap_or_default();
            if let Some(indexed) = yanked.indexed.filter(|indexed| !indexed.is_zero()) {
                writeln!(stderr, "    Indexed {named} in {}", duration(indexed)).unwrap_or_default();
            }
            writeln!(stderr, "Finished yank in {}", duration(elapsed)).unwrap_or_default();
        }
        Format::Json => super::emit(stdout, records::yank(&yanked).as_bytes()),
    }
    Ok(())
}
