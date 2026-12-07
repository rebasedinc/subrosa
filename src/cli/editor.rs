//! `sr editor`: the commands that an editor runs. Standard output holds what the editor reads. Each
//! diagnostic of subrosa goes to standard error for people, or with `--format json` to standard output as its record.

use std::{
    io::Write,
    path::{Path, PathBuf},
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
    for failure in &project.failures {
        super::report(stderr, stdout, failure, format, environment);
    }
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
    let (path, version) = argument(parsed, true)?;
    if let Some(version) = version {
        return buffer(runtime, parsed, (format, environment), (&path, version), stdout).await;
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
    (path, version): (&Path, i32),
    stdout: &mut impl Write,
) -> Result<(), Failed> {
    let budget = runtime.buffers().clone();
    let (bytes, digest) = runtime
        .blocking(0, move || {
            let bytes = budget.read(std::io::stdin().lock(), 0)?;
            let digest = B3::of(&bytes);
            Ok::<_, std::io::Error>((bytes, digest))
        })
        .await
        .map_err(|error| {
            (
                vec![Diagnostic::error(
                    "SR0012",
                    format!("cannot read standard input: {error}"),
                )],
                EXIT_FAILED,
            )
        })?;
    let shown = digest.to_string();
    let id = (path, version, shown.as_str());
    let mut writer = crate::format::json::Writer::new();
    let file = path.to_path_buf();
    let checked = run(
        runtime,
        parsed,
        rendering,
        ("Checking", path),
        async move |runtime, request| editor::buffer(runtime, request, file, bytes, digest).await,
    )
    .await;
    let mut errors = Vec::new();
    let mut exit = EXIT_FAILED;
    match checked {
        Err((failed, code)) => {
            errors.extend(failed);
            exit = code;
        }
        Ok(answer) => {
            errors.extend(answer.warnings);
            match answer.result {
                Err(failed) => errors.extend(failed),
                Ok((root, build)) => {
                    errors.extend(build.warnings);
                    for given in &build.report.rendered {
                        let line = records::editor_record((stdout, &mut writer), id, "rustc", |w| {
                            records::buffer_message(w, given, &root, path);
                        });
                        if line.is_err() {
                            return Ok(());
                        }
                    }
                    errors.extend(build.outcome.err().unwrap_or_default());
                    errors.extend(failed_crates(&build.report));
                }
            }
        }
    }
    let passed = !errors
        .iter()
        .any(|error| error.severity == crate::diagnostic::Severity::Error);
    for error in &errors {
        let line = records::editor_record((stdout, &mut writer), id, "diagnostic", |w| {
            w.key("diagnostic");
            super::render::write_json(w, error);
        });
        if line.is_err() {
            return Ok(());
        }
    }
    // A client that closed its output already discarded this request.
    drop(records::editor_record((stdout, &mut writer), id, "editor-check", |w| {
        w.key("passed");
        w.bool(passed);
    }));
    if passed { Ok(()) } else { Err((Vec::new(), exit)) }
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

/// The absolute document path and optional LSP document version. Saved requests also accept a buildfile.
fn argument(parsed: &Parsed, check: bool) -> Result<(PathBuf, Option<i32>), Failed> {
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
    Ok((normal(&std::path::absolute(&path).unwrap_or(path)), version))
}
