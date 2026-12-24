//! `sr editor`: the commands that an editor runs. Standard output holds what the editor reads. Each
//! diagnostic of subrosa goes to standard error for people, or with `--format json` to standard output as its record.

use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use super::{
    EXIT_FAILED, EXIT_USAGE, Environment, Failed, Format,
    args::Parsed,
    plan::failed_crates,
    query::{Operation, inputs},
    records,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    ops::{
        editor,
        query::{Answer, Request},
    },
    sys::{fs::normal, rt},
};

/// `sr editor project`: the project file of rust-analyzer for the packages of the file of the argument.
/// Standard output holds one line of the protocol of rust-analyzer: `finished` with the project file, or `error`. With
/// `--format json`, it holds a `project` record, or the record of each error. Each failed action that the project
/// file reads gives its diagnostics on standard error.
pub(super) async fn project(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let typed = format == Format::Json;
    let loaded = async {
        let (path, _) = argument(parsed, false)?;
        run(
            runtime,
            parsed,
            (format, environment),
            ("Loading", &path),
            async |runtime, request| editor::project(runtime, request).await,
        )
        .await
    }
    .await;
    let answer = match loaded {
        Ok(answer) => answer,
        Err(failed) => return unloaded(stdout, typed, failed),
    };
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let project = match answer.result {
        Ok(project) => project,
        Err(errors) => return unloaded(stdout, typed, (errors, EXIT_FAILED)),
    };
    super::reports(&project.diagnostics, format, environment, (stdout, stderr));
    for given in &project.rendered {
        match typed {
            true => super::emit(stdout, records::rustc(given, &project.root, true).as_bytes()),
            false => {
                stderr.push_str(&super::reported(given, Some(&project.root), environment));
                super::spill(stdout, stderr);
            }
        }
    }
    super::emit(
        stdout,
        records::project(&project.buildfile, &project.project, typed).as_bytes(),
    );
    Ok(())
}

/// Writes the `error` line of rust-analyzer for `errors`, unless the output is `typed`, and gives them back with
/// `code`.
fn unloaded(stdout: &mut impl Write, typed: bool, (errors, code): Failed) -> Result<(), Failed> {
    if !typed {
        super::emit(stdout, records::unloaded(&errors).as_bytes());
    }
    Err((errors, code))
}

/// `sr editor check`: each diagnostic of rustc once, as its JSON object, on standard output. With
/// `--format json`, each one is a `rustc` record.
pub(super) async fn check(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let (path, draft) = argument(parsed, true)?;
    if let Some(Draft { version, .. }) = draft {
        return buffer(runtime, parsed, (format, environment), (path, version), stdout).await;
    }
    let checked = run(
        runtime,
        parsed,
        (format, environment),
        ("Checking", &path),
        async |runtime, request| editor::check(runtime, request).await,
    );
    let answer = checked.await?;
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    super::lock::report(&answer.resolved, false, format, environment, (stdout, stderr));
    let (root, build) = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    super::reports(&build.warnings, format, environment, (stdout, stderr));
    for given in &build.report.rendered {
        // A closed output ends the results. It is not a failure.
        if stdout
            .write_all(records::rustc(given, &root, format == Format::Json).as_bytes())
            .is_err()
        {
            break;
        }
    }
    let errors: Vec<Diagnostic> = (build.outcome.err().unwrap_or_default().into_iter())
        .chain(build.stale)
        .chain(failed_crates(&build.report))
        .collect();
    match errors.is_empty() {
        true => Ok(()),
        false => Err((errors, EXIT_FAILED)),
    }
}

/// Reads one charged buffer. The final record lets a client clear diagnostics for a clean version.
async fn buffer(
    runtime: &rt::Context,
    parsed: &Parsed,
    rendering: (Format, Environment),
    (path, version): (PathBuf, i32),
    stdout: &mut impl Write,
) -> Result<(), Failed> {
    let bytes = crate::sys::process::draft_input(runtime).await.map_err(|error| {
        (
            vec![Diagnostic::error(
                "SR0012",
                format!("cannot read standard input: {error}"),
            )],
            EXIT_FAILED,
        )
    })?;
    let digest = B3::of(&bytes);
    let file = path.clone();
    let checked = run(
        runtime,
        parsed,
        rendering,
        ("Checking", &path),
        async move |runtime, request| editor::buffer(runtime, request, file, bytes, digest).await,
    )
    .await;
    if rt::coordinator::is_worker() || crate::sys::process::program().is_none() {
        return reply(stdout, &path, version, digest, checked);
    }
    // Only the one-shot command owns the editor's streams. An interrupt can discard
    // the result while a write waits for the editor to read it.
    rt::request_io("sr-draft-reply", move || {
        Ok(reply(&mut std::io::stdout().lock(), &path, version, digest, checked))
    })
    .await
    .map_err(|error| {
        super::fail(
            Diagnostic::error("SR5004", format!("cannot start the editor reply: {error}")),
            EXIT_FAILED,
        )
    })?
}

/// Identifies each record by the document, its version and the digest of the input.
fn reply(
    stdout: &mut impl Write,
    path: &Path,
    version: i32,
    digest: B3,
    checked: Result<Answer<(PathBuf, crate::ops::query::Build)>, Failed>,
) -> Result<(), Failed> {
    let shown = digest.to_string();
    let id = (path, version, shown.as_str());
    let mut writer = crate::format::json::Writer::new();
    let mut messages = None;
    let (errors, exit) = match checked {
        Err(failed) => failed,
        Ok(answer) => {
            let mut errors = answer.warnings;
            match answer.result {
                Err(failed) => errors.extend(failed),
                Ok((root, build)) => {
                    errors.extend(build.warnings);
                    errors.extend(build.outcome.err().unwrap_or_default());
                    errors.extend(failed_crates(&build.report));
                    messages = Some((root, build.report.rendered));
                }
            }
            (errors, EXIT_FAILED)
        }
    };
    // The editor can close its pipe at any record. Keep the verdict of the check.
    let passed = !errors
        .iter()
        .any(|error| error.severity == crate::diagnostic::Severity::Error);
    let verdict = if passed { Ok(()) } else { Err((Vec::new(), exit)) };
    if let Some((root, rendered)) = messages {
        for given in rendered {
            let line = records::editor_record((stdout, &mut writer), id, "rustc", |w| {
                records::buffer_message(w, &given, &root, path);
            });
            if line.is_err() {
                return verdict;
            }
        }
    }
    for error in &errors {
        let line = records::editor_record((stdout, &mut writer), id, "diagnostic", |w| {
            w.key("diagnostic");
            super::render::write_json(w, error);
        });
        if line.is_err() {
            return verdict;
        }
    }
    // A client that closed its output already discarded this request.
    drop(records::editor_record((stdout, &mut writer), id, "editor-check", |w| {
        w.key("passed");
        w.bool(passed);
    }));
    verdict
}

/// Runs the command from the directory that holds the editor path. A Cargo checkout with no `subrosa.toml` there stops
/// it with SR1010 before any effect, and the editor gets the error in its protocol.
async fn run<T>(
    runtime: &rt::Context,
    parsed: &Parsed,
    (format, environment): (Format, Environment),
    (verb, path): (&'static str, &Path),
    command: impl AsyncFnOnce(&rt::Context, &Request<'_>) -> Answer<T>,
) -> Result<Answer<T>, Failed> {
    let start = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    super::native(runtime, start).await?;
    let inputs = inputs(parsed)?;
    let request = Request {
        start,
        ..inputs.request()
    };
    let operation = Operation::start(verb, format, environment, &inputs.counts);
    let answer = command(runtime, &request).await;
    operation.end();
    Ok(answer)
}

/// The version identifies the reply. Only the caller uses the timeout.
pub(super) struct Draft {
    pub(super) version: i32,
    pub(super) timeout: Duration,
}

/// The absolute path and the draft request, if any. Saved requests also accept a buildfile.
pub(super) fn argument(parsed: &Parsed, check: bool) -> Result<(PathBuf, Option<Draft>), Failed> {
    let (path, version) = match parsed.args.first().map(String::as_str) {
        None => (PathBuf::from("."), None),
        Some(text) if text.starts_with('{') => crate::format::edits::document(text.as_bytes(), check)
            .map(|(path, version)| (PathBuf::from(path.into_owned()), version))
            .ok_or_else(|| {
                let error = Diagnostic::error("SR0004", format!("`{text}` is no editor request"))
                    .help("give a path or a JSON object with a path or buildfile");
                (vec![error], EXIT_USAGE)
            })?,
        Some(text) => (PathBuf::from(text), None),
    };
    let timeout = match parsed.value("timeout-ms") {
        None => rt::coordinator::LIMIT,
        Some(_) if version.is_none() => {
            return Err(super::fail(
                Diagnostic::error("SR0004", "`--timeout-ms` requires a document path and version"),
                EXIT_USAGE,
            ));
        }
        Some(value) => value
            .parse::<u64>()
            .ok()
            .map(Duration::from_millis)
            .filter(|limit| !limit.is_zero() && *limit <= rt::coordinator::LIMIT)
            .ok_or_else(|| {
                super::fail(
                    Diagnostic::error(
                        "SR0004",
                        format!("`--timeout-ms` needs 1 through 900000 milliseconds, found `{value}`"),
                    ),
                    EXIT_USAGE,
                )
            })?,
    };
    let draft = version.map(|version| Draft { version, timeout });
    Ok((normal(&std::path::absolute(&path).unwrap_or(path)), draft))
}
