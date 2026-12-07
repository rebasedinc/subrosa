//! `sr package`: the archive of each package of the request, its line, and the selection of `--list`.

use std::{fmt::Write as _, io::Write, path::Path};

use super::{
    EXIT_FAILED, Environment, Failed, Format,
    args::Parsed,
    plan::failed_crates,
    query::{Operation, inputs},
    records,
    term::{count, duration},
};
use crate::{
    diagnostic::bytes,
    exec::Feed,
    ops::package::{self, Packages, Wanted},
    sys::rt,
};

/// `sr package`: the check of the packages, then one line for each archive, or each file of each archive with
/// `--list`, then one summary line. A check that fails gives its diagnostics and SR5003, as `sr check` does.
pub(super) async fn package(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let wanted = Wanted {
        packages: parsed.values("package").map(str::to_owned).collect(),
        list: parsed.flag("list"),
        verify: !parsed.flag("no-verify"),
        registry: parsed.value("registry").map(str::to_owned),
        rooted: environment.github.is_some(),
    };
    let operation = Operation::start("Packaging", format, environment, &inputs.counts);
    let answer = package::package(runtime, &request, &wanted).await;
    let elapsed = operation.end();
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let packages = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    rendered(&packages, wanted.list, format, environment, (stdout, stderr))?;
    if format == Format::Human {
        let state = match (wanted.list, packages.verified.is_some()) {
            (true, _) => "",
            (false, true) => ", verified",
            (false, false) => ", not verified",
        };
        writeln!(
            stderr,
            "Finished package in {} · {}{state}",
            duration(elapsed),
            count(packages.archives.len(), "package")
        )
        .unwrap_or_default();
    }
    Ok(())
}

/// The output of the steps of `sr package` in `packages`, with the files of each archive when `list` holds: the
/// diagnostics of the check, then one line or record for each archive, then the line of the verification. A check or a
/// verification that failed gives its errors, and SR4013 for each archive of a failed verification.
pub(super) fn rendered(
    packages: &Packages,
    list: bool,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let report = &packages.check.report;
    for warning in packages.check.warnings.iter().chain(&packages.warnings) {
        super::report(stderr, stdout, warning, format, environment);
    }
    if format == Format::Human {
        let root = report.feed.as_deref().and_then(Feed::root);
        for text in &report.rendered {
            stderr.push_str(&super::reported(text, root, environment));
            super::spill(stdout, stderr);
        }
    }
    if packages.check.outcome.is_err() || packages.check.stale.is_some() {
        // Errors of a check whose input changed can come from either state, so its SR5032 comes with them.
        let mut errors = packages.check.outcome.as_ref().err().cloned().unwrap_or_default();
        errors.extend(packages.check.stale.clone());
        return Err((errors, EXIT_FAILED));
    }
    if let Some(error) = failed_crates(report) {
        return Err((vec![error], EXIT_FAILED));
    }
    let verified = packages.verified.as_ref();
    if let Some(built) = verified {
        super::reports(&built.warnings, format, environment, (stdout, stderr));
        if format == Format::Human {
            let root = built.report.feed.as_deref().and_then(Feed::root);
            for text in &built.report.rendered {
                stderr.push_str(&super::reported(text, root, environment));
                super::spill(stdout, stderr);
            }
        }
        if built.outcome.is_err() || !built.report.failed.is_empty() || built.stale.is_some() {
            let mut errors = built.outcome.as_ref().err().cloned().unwrap_or_default();
            errors.extend(built.stale.clone());
            errors.extend(failed_crates(&built.report));
            for (archive, _) in &packages.archives {
                let message = format!(
                    "the archive of `{} {}` does not build as a dependency",
                    archive.name, archive.version
                );
                errors.push(
                    crate::diagnostic::Diagnostic::error("SR4013", message)
                        .note(format!("its checksum is {}", archive.sha256.hex().digits(64)))
                        .note("each consumer of the archive gets this failure"),
                );
            }
            return Err((errors, EXIT_FAILED));
        }
    }
    for (archive, file) in &packages.archives {
        let root = format!("{}-{}", archive.name, archive.version);
        match format {
            Format::Human if list => {
                for entry in &archive.entries {
                    super::emit_line(stdout, format_args!("{root}/{}", entry.path));
                }
            }
            Format::Human => {
                let shown = file
                    .as_deref()
                    .map(|file| file.strip_prefix(project(file)).unwrap_or(file));
                writeln!(
                    stderr,
                    "   Packaged {} {} · {}, {}, {} compressed{}",
                    archive.name,
                    archive.version,
                    count(archive.entries.len(), "file"),
                    bytes(archive.tar),
                    bytes(archive.length),
                    shown.map_or_else(String::new, |file| format!(" · {}", file.display()))
                )
                .unwrap_or_default();
            }
            Format::Json => {
                if list {
                    for entry in &archive.entries {
                        super::emit(stdout, records::file(&archive.name, entry).as_bytes());
                    }
                }
                super::emit(
                    stdout,
                    records::package(archive, file.as_deref(), verified.is_some()).as_bytes(),
                );
            }
        }
    }
    if let (Some(built), Format::Human) = (verified, format) {
        let names: Vec<String> = (packages.archives.iter())
            .map(|(archive, _)| format!("{} {}", archive.name, archive.version))
            .collect();
        let reused =
            (built.outcome.as_ref()).map_or(0, |outcome| outcome.done().count().saturating_sub(built.report.ran));
        writeln!(
            stderr,
            "   Verified {} as a dependency · {} compiled, {reused} reused",
            names.join(", "),
            built.report.ran
        )
        .unwrap_or_default();
    }
    Ok(())
}

/// The root of the project of the archive `file`: the directory above its `target/package/`.
fn project(file: &Path) -> &Path {
    file.ancestors().nth(3).unwrap_or(file)
}
