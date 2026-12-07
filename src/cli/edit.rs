//! Package creation, manifest edits, and lock changes for people and JSON Lines consumers.

use std::{fmt::Write as _, io::Write, path::Path};

use super::{
    EXIT_FAILED, EXIT_USAGE, Environment, Failed, Format,
    args::Parsed,
    lock::report,
    query::{Operation, inputs},
    records,
    term::{count, duration},
};
use crate::{
    diagnostic::Diagnostic,
    format::{cfg::Condition, json::Writer},
    ops::{
        edit::{self, Add, Edited, New, Remove},
        query::{Answer, Request},
    },
    project::{GitRef, Source},
    source::CRATES_IO,
    sys::{fs::normal, rt},
};

/// `sr add`.
pub(super) async fn add(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    out: (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let add = Add {
        deps: (parsed.args.iter())
            .map(|dep| match dep.split_once('@') {
                Some((name, requirement)) => (name.to_owned(), Some(requirement.to_owned())),
                None => (dep.clone(), None),
            })
            .collect(),
        package: parsed.value("package").map(str::to_owned),
        table: table(parsed)?,
        features: parsed
            .values("features")
            .flat_map(|list| list.split(','))
            .map(str::trim)
            .filter(|feature| !feature.is_empty())
            .map(str::to_owned)
            .collect(),
        default_features: !parsed.flag("no-default-features"),
        optional: parsed.flag("optional"),
        source: source(parsed)?,
        when: when(parsed)?,
    };
    command(
        runtime,
        parsed,
        ("Adding", "add"),
        format,
        environment,
        out,
        async |runtime, request| edit::add(runtime, request, &add).await,
    )
    .await
}

/// `sr remove`.
pub(super) async fn remove(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    out: (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let remove = Remove {
        names: parsed.args.clone(),
        package: parsed.value("package").map(str::to_owned),
        table: table(parsed)?,
        when: when(parsed)?,
    };
    command(
        runtime,
        parsed,
        ("Removing", "remove"),
        format,
        environment,
        out,
        async |runtime, request| edit::remove(runtime, request, &remove).await,
    )
    .await
}

/// `sr new` and `sr init`. The new package of `sr new` joins the project above it, so a Cargo checkout with no
/// `subrosa.toml` there stops it with SR1010 before any effect. `sr init` gives its own answer for a Cargo manifest.
pub(super) async fn new(
    runtime: &rt::Context,
    parsed: &Parsed,
    name: &'static str,
    format: Format,
    environment: Environment,
    out: (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let new = New {
        path: parsed.args.first().map(Into::into).unwrap_or_default(),
        name: parsed.value("name").map(str::to_owned),
        lib: parsed.flag("lib"),
    };
    if name == "new" {
        let dir = normal(&std::path::absolute(&new.path).unwrap_or_else(|_| new.path.clone()));
        super::native(runtime, dir.parent().unwrap_or(&dir)).await?;
    }
    command(
        runtime,
        parsed,
        ("Creating", name),
        format,
        environment,
        out,
        async |runtime, request| {
            if name == "init" {
                edit::init(runtime, request, &new).await
            } else {
                edit::new(runtime, request, &new).await
            }
        },
    )
    .await
}

/// Preview the proposed helper. JSON output uses the edit-set format accepted by `sr test --edits`.
pub(super) async fn preinstantiate(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let (file, methods) = parsed.args.split_first().ok_or_else(|| {
        usage(
            "SR0006",
            "missing crate root",
            "name the consuming crate root and its methods",
        )
    })?;
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let answer = edit::preinstantiate(runtime, &request, Path::new(file), methods).await;
    // Standard output holds only the edit set when the operation succeeds.
    for warning in &answer.warnings {
        match format {
            Format::Human => super::report(stderr, stdout, warning, format, environment),
            Format::Json => {
                stderr.push_str(&super::render::json(warning));
                stderr.push('\n');
            }
        }
    }
    let changes = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    let failed = |error: std::io::Error| {
        let diagnostic = Diagnostic::error("SR1022", format!("cannot write the proposed edit set: {error}"));
        (
            vec![diagnostic.help("use a new file in a writable directory")],
            EXIT_FAILED,
        )
    };
    if let Some(file) = parsed.value("output") {
        let mut bytes = Vec::new();
        write_changes(&mut bytes, &changes).map_err(failed)?;
        let file = Path::new(file).to_owned();
        let bytes = runtime
            .blocking(bytes.len(), move || {
                let edit = crate::sys::fs::Edit {
                    path: file,
                    base: None,
                    bytes: Some(bytes),
                };
                crate::sys::fs::apply(std::slice::from_ref(&edit), None).map_err(|(_, error)| error)?;
                Ok::<_, std::io::Error>(edit.bytes.unwrap_or_default())
            })
            .await
            .map_err(failed)?;
        if format == Format::Json {
            stdout.write_all(&bytes).map_err(failed)?;
        }
    } else if format == Format::Json {
        write_changes(stdout, &changes).map_err(failed)?;
    }
    if format == Format::Human {
        for change in &changes {
            preview(stdout, change).map_err(failed)?;
        }
    }
    Ok(())
}

fn write_changes(out: &mut impl Write, changes: &[edit::Change]) -> std::io::Result<()> {
    let mut line = Writer::new();
    for change in changes {
        records::line(out, &mut line, |w| {
            w.key("path");
            w.string(&change.path);
            w.key("base");
            match &change.before {
                Some(before) => w.display(crate::digest::Sha256::of(before.as_bytes())),
                None => w.null(),
            }
            w.key("content");
            w.string(&change.after);
        })?;
    }
    Ok(())
}

/// Show the changed lines of each file. A common prefix and suffix keep large crate roots out of the preview.
fn preview(out: &mut impl Write, change: &edit::Change) -> std::io::Result<()> {
    let before = change.before.as_deref().unwrap_or_default();
    let after = change.after.as_str();
    let (prefix, start) = before
        .split_inclusive('\n')
        .zip(after.split_inclusive('\n'))
        .take_while(|(a, b)| a == b)
        .fold((0, 1), |(bytes, line), (text, _)| (bytes + text.len(), line + 1));
    let (before, after) = (before.split_at(prefix).1, after.split_at(prefix).1);
    let suffix: usize = before
        .split_inclusive('\n')
        .rev()
        .zip(after.split_inclusive('\n').rev())
        .take_while(|(a, b)| a == b)
        .map(|(line, _)| line.len())
        .sum();
    writeln!(out, "{} (line {start})", change.path)?;
    for (mark, text) in [('-', before), ('+', after)] {
        let (changed, _) = text.split_at(text.len() - suffix);
        for line in changed.split_inclusive('\n') {
            writeln!(out, "{mark}{}", line.trim_end_matches(['\r', '\n']))?;
        }
    }
    Ok(())
}

/// Runs `run` for the command `done`, with the status `verb`. Reports each key that it changed, then each move of a
/// lock, as `sr lock` does.
async fn command(
    runtime: &rt::Context,
    parsed: &Parsed,
    (verb, done): (&'static str, &str),
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
    run: impl AsyncFnOnce(&rt::Context, &Request<'_>) -> Answer<Edited>,
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let operation = Operation::start(verb, format, environment, &inputs.counts);
    let answer = run(runtime, &request).await;
    let (edited, elapsed) = operation.answer(answer, (stdout, stderr))?;
    let mut line = Writer::new();
    if let Some(name) = &edited.created {
        let written = match format {
            Format::Human if done == "init" => {
                initialized(stdout, name, parsed.args.first().map(String::as_str), &edited)
            }
            Format::Human => writeln!(stdout, "created the package `{name}`"),
            Format::Json => records::line(stdout, &mut line, |w| {
                w.key("type");
                w.string("new");
                w.key("name");
                w.string(name);
                if done == "init" {
                    w.key("created");
                    w.strings(&edited.created_files);
                }
            }),
        };
        if written.is_err() {
            return Ok(());
        }
    }
    for (file, key, value) in &edited.keys {
        // A closed output ends the results. It is not a failure.
        let written = match format {
            Format::Human => match value {
                Some(value) => writeln!(stdout, "{file}: set {key} = {value}"),
                None => writeln!(stdout, "{file}: removed {key}"),
            },
            Format::Json => records::line(stdout, &mut line, |w| {
                w.key("type");
                w.string("edit");
                w.key("file");
                w.string(file);
                w.key("key");
                w.string(key);
                w.key("value");
                match value {
                    Some(value) => w.string(value),
                    None => w.null(),
                }
            }),
        };
        if written.is_err() {
            return Ok(());
        }
    }
    let resolved = edited.locks.as_ref().map_or(&[][..], |locks| &locks.report.resolved);
    report(resolved, true, format, environment, (stdout, stderr));
    if format == Format::Human && done != "init" {
        writeln!(
            stderr,
            "Finished {done} in {} · {} changed, {} written",
            duration(elapsed),
            count(edited.keys.len(), "key"),
            count(resolved.len(), "lock")
        )
        .unwrap_or_default();
    }
    Ok(())
}

/// Shows the requested directory or the next command for the source template created here.
fn initialized(out: &mut impl Write, name: &str, path: Option<&str>, edited: &Edited) -> std::io::Result<()> {
    write!(out, "Initialized package `{name}`")?;
    if let Some(path) = path
        && !edited.created_files.iter().any(|file| file == crate::MANIFEST)
    {
        let path = path.replace(super::render::is_unsafe, "�");
        return writeln!(out, " in `{path}`.");
    }
    let command = edited.created_files.iter().find_map(|file| match file.as_str() {
        "src/main.rs" => Some("run"),
        "src/lib.rs" => Some("check"),
        _ => None,
    });
    match command {
        // Initialization locks a workspace only when the new package joins it.
        Some(command) if edited.locks.is_some() => writeln!(out, ". Try `sr {command} -p {name}`."),
        Some(command) => writeln!(out, ". Try `sr {command}`."),
        None => writeln!(out, "."),
    }
}

/// The table of `--test` or `--build`, else `deps`. SR0005 for both.
fn table(parsed: &Parsed) -> Result<&'static str, Failed> {
    match (parsed.flag("test"), parsed.flag("build")) {
        (true, true) => Err(usage(
            "SR0005",
            "`--test` and `--build` name two tables",
            "give one of them",
        )),
        (true, false) => Ok("test-deps"),
        (false, true) => Ok("build-deps"),
        (false, false) => Ok("deps"),
    }
}

/// The condition of `--when`. SR0004 for a value that is no platform condition.
fn when(parsed: &Parsed) -> Result<Option<Condition>, Failed> {
    let Some(text) = parsed.value("when") else {
        return Ok(None);
    };
    match Condition::parse(text) {
        Ok(Condition::Target(name)) if name.is_empty() => Err(usage(
            "SR0004",
            "`--when` takes a condition, and an empty one names no target",
            "give `cfg(<predicate>)` or a target name",
        )),
        Ok(condition) => Ok(Some(condition)),
        Err(error) => Err(usage(
            "SR0004",
            &format!("`--when {text}` is not a platform condition: {}", error.message()),
            "give `cfg(<predicate>)` or a target name",
        )),
    }
}

/// The source of `--registry`, `--path`, or `--git` with its reference, else crates-io. SR0005 for two sources, or for
/// a reference with no `--git`, and SR0006 for `--git` with no reference.
fn source(parsed: &Parsed) -> Result<Source, Failed> {
    let sources = ["registry", "path", "git"].map(|name| parsed.value(name));
    if sources.into_iter().flatten().nth(1).is_some() {
        return Err(usage(
            "SR0005",
            "an entry takes one source",
            "give one of `--registry`, `--path`, and `--git`",
        ));
    }
    let one = "give one of `--rev`, `--tag`, and `--branch`";
    let refs = ["rev", "tag", "branch"].map(|name| parsed.value(name));
    if refs.into_iter().flatten().nth(1).is_some() {
        return Err(usage("SR0005", "`--git` takes one reference", one));
    }
    let [registry, path, git] = sources;
    if let Some(url) = git {
        let reference = match refs {
            [Some(rev), _, _] => GitRef::Rev(rev.to_owned()),
            [_, Some(tag), _] => GitRef::Tag(tag.to_owned()),
            [_, _, Some(branch)] => GitRef::Branch(branch.to_owned()),
            _ => return Err(usage("SR0006", "`--git` needs a reference", one)),
        };
        return Ok(Source::Git {
            url: url.to_owned(),
            reference,
        });
    }
    if refs.iter().any(Option::is_some) {
        return Err(usage(
            "SR0005",
            "a reference needs `--git`",
            "give the repository with `--git`",
        ));
    }
    Ok(match path {
        Some(path) => Source::Path(path.to_owned()),
        None => Source::Registry(registry.unwrap_or(CRATES_IO).into()),
    })
}

/// A usage error with its `code`, `message`, and `help`.
fn usage(code: &'static str, message: &str, help: &str) -> Failed {
    (vec![Diagnostic::error(code, message).help(help)], EXIT_USAGE)
}
