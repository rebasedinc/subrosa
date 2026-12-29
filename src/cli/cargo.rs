//! The Cargo command line for external tools. Build scripts use their immutable action facts.

use std::{
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use super::{SURFACE, args, records};
use crate::{
    diagnostic::Diagnostic,
    exec::Named,
    format::{
        events::{End, Kind},
        json::Writer,
    },
    model::hash::FastMap,
    ops::query,
    project::CrateKind,
    sys::rt,
    toolchain::{Mode, lower},
    view::cargo::{self, Ask},
};

/// The options of `sr` and the Cargo command line after them: the explicit interface, or an external process whose CARGO
/// names this executable.
pub(super) fn selected(args: &[OsString]) -> Option<(&[OsString], &[OsString])> {
    let options = |index: usize| {
        let options = &args[..index];
        let parsed = args::parse(&SURFACE, options).ok()?;
        // The native surface owns the help and the version of `sr`.
        let own = !parsed.commands.is_empty() || parsed.flag("help") || parsed.flag("version");
        (!own).then_some(options)
    };
    if let Some(index) = args.iter().position(|word| word == "cargo")
        && let Some(options) = options(index)
    {
        let rest = &args[index + 1..];
        // The native surface owns help for each Cargo command.
        let help = rest.iter().any(|word| word == "--help" || word == "-h");
        return (!help).then_some((options, rest));
    }
    if json_messages(args)
        && let Some(index) = args.iter().position(|arg| arg == "build" || arg == "rustc")
        && let Some(options) = options(index)
    {
        return Some((options, &args[index..]));
    }
    let first = args.first()?.to_str()?;
    if !matches!(
        first,
        "build"
            | "rustc"
            | "metadata"
            | "locate-project"
            | "version"
            | "--version"
            | "-V"
            | "--offline"
            | "--locked"
            | "--frozen"
    ) {
        return None;
    }
    let path = PathBuf::from(std::env::var_os("CARGO").filter(|name| !cargo::tagged(name))?);
    let path = if path.components().count() == 1 {
        crate::sys::process::found(path)?
    } else {
        path
    };
    (path.canonicalize().ok()? == std::env::current_exe().ok()?.canonicalize().ok()?).then_some((&[], args))
}

/// Whether Cargo requested JSON output before the arguments for rustc.
fn json_messages(args: &[OsString]) -> bool {
    let mut words = args
        .iter()
        .take_while(|word| *word != "--")
        .filter_map(|word| word.to_str());
    while let Some(word) = words.next() {
        let format = if word == "--message-format" {
            words.next()
        } else {
            word.strip_prefix("--message-format=")
        };
        if format.is_some_and(|value| value.split(',').any(|format| format.starts_with("json"))) {
            return true;
        }
    }
    false
}

fn usage(message: impl Into<String>) -> Vec<Diagnostic> {
    vec![Diagnostic::error("SR0004", message.into())]
}

pub(super) async fn run(runtime: &rt::Context, (options, args): (&[OsString], &[OsString])) -> ExitCode {
    let mut stdout = io::BufWriter::new(io::stdout());
    let verb = args.iter().filter_map(|arg| arg.to_str()).find(|arg| {
        matches!(
            *arg,
            "build" | "rustc" | "metadata" | "locate-project" | "version" | "--version" | "-V"
        )
    });
    let build = matches!(verb, Some("build" | "rustc"));
    let json = build && json_messages(args);
    let answer = async {
        runtime.admit(false, "sr cargo").await.map_err(|error| {
            vec![Diagnostic::error(
                "SR5023",
                format!("cannot start machine admission: {error}"),
            )]
        })?;
        let words: Vec<_> = args
            .iter()
            .map(|arg| arg.to_str().ok_or_else(|| usage("a Cargo argument is not UTF-8")))
            .collect::<Result<_, _>>()?;
        let cwd = std::env::current_dir().map_err(|error| usage(error.to_string()))?;
        if build {
            return build_messages(runtime, (options, &words), &cwd, json, &mut stdout).await;
        }
        let (ask, manifest) = Ask::arguments(&words).map_err(usage)?;
        let start = start(&cwd, manifest)?;
        super::native(runtime, &start).await.map_err(|(errors, _)| errors)?;
        let parsed = args::parse(&SURFACE, options).map_err(|error| vec![error])?;
        let mut inputs = super::query::inputs(&parsed).map_err(|(errors, _)| errors)?;
        if words.iter().any(|arg| matches!(*arg, "--offline" | "--frozen")) {
            inputs.set.push(("offline".to_owned(), "true".to_owned()));
        }
        let request = query::Request {
            start: &start,
            locked: words.iter().any(|arg| matches!(*arg, "--locked" | "--frozen")),
            ..inputs.request()
        };
        let facts = query::cargo_facts(runtime, &request, &ask).await;
        diagnostics(&facts.warnings);
        let facts = facts.result?;
        let view = crate::view::read::read(&facts).ok_or_else(crate::view::read::unread)?;
        let ask = ask.at(manifest, &cwd, &view).map_err(usage)?;
        let answer = cargo::answer(&view, &ask, &view.root).map_err(usage)?;
        stdout
            .write_all(answer.as_bytes())
            .map_err(|error| usage(error.to_string()))
    }
    .await;
    if json {
        let line = if answer.is_ok() {
            b"{\"reason\":\"build-finished\",\"success\":true}\n".as_slice()
        } else {
            b"{\"reason\":\"build-finished\",\"success\":false}\n".as_slice()
        };
        // A client that closes its pipe stops reading the build.
        drop(stdout.write_all(line));
    }
    if let Err(errors) = answer {
        diagnostics(&errors);
        return ExitCode::from(101);
    }
    ExitCode::SUCCESS
}

fn diagnostics(lines: &[Diagnostic]) {
    if lines.is_empty() {
        return;
    }
    let mut text = String::new();
    super::reports(
        lines,
        super::Format::Human,
        super::environment(&[]),
        (&mut io::sink(), &mut text),
    );
    // A closed error stream ends the diagnostic output.
    drop(io::stderr().write_all(text.as_bytes()));
}

fn start(cwd: &Path, manifest: Option<&str>) -> Result<PathBuf, Vec<Diagnostic>> {
    match manifest {
        None => Ok(cwd.to_owned()),
        Some(manifest) => {
            let path = cwd.join(manifest);
            if path.file_name().is_some_and(|name| name == "Cargo.toml")
                && let Some(dir) = path.parent()
            {
                return Ok(dir.to_owned());
            }
            Err(usage(format!("`--manifest-path` needs a Cargo.toml path: {manifest}")))
        }
    }
}

/// Maps Cargo's target selectors to the native plan. It keeps the workspace directory of --manifest-path.
async fn build_messages(
    runtime: &rt::Context,
    (options, words): (&[OsString], &[&str]),
    cwd: &Path,
    json: bool,
    stdout: &mut impl Write,
) -> Result<(), Vec<Diagnostic>> {
    let mut native = options.to_vec();
    native.push("build".into());
    let mut manifest = None;
    let mut crates = Vec::new();
    let mut words = words.iter().copied();
    while let Some(word) = words.next() {
        if word == "--" {
            if words.len() > 0 {
                return Err(usage("this Cargo interface does not accept trailing rustc arguments"));
            }
            break;
        }
        let (key, inline) = word
            .split_once('=')
            .map_or((word, None), |(key, value)| (key, Some(value)));
        let mut value = || {
            inline
                .or_else(|| words.next())
                .ok_or_else(|| usage(format!("{key} requires a value")))
        };
        match key {
            "build" | "rustc" | "-q" | "--quiet" | "-v" | "--verbose" => {}
            "--message-format" => {
                let value = value()?;
                if !value.split(',').all(|word| {
                    matches!(
                        word,
                        "json" | "json-render-diagnostics" | "json-diagnostic-rendered-ansi" | "json-diagnostic-short"
                    )
                }) {
                    return Err(usage(format!("unsupported Cargo message format `{value}`")));
                }
            }
            "--manifest-path" => manifest = Some(value()?),
            "--lib" | "--bins" | "--examples" => native.extend([
                "--kind".into(),
                key.trim_start_matches('-').trim_end_matches('s').into(),
            ]),
            "--bin" | "--example" => {
                native.extend(["--kind".into(), key.trim_start_matches('-').into()]);
                crates.push(value()?.to_owned());
            }
            "--frozen" => native.extend(["--locked".into(), "--offline".into()]),
            _ => native.push(word.into()),
        }
    }
    let parsed = args::parse(&SURFACE, &native).map_err(|error| vec![error])?;
    let inputs = super::query::inputs(&parsed).map_err(|(errors, _)| errors)?;
    let at = start(cwd, manifest)?;
    let request = query::Request {
        start: &at,
        locked: parsed.flag("locked"),
        ..inputs.request()
    };
    let mut plan = super::plan::request(&parsed, Mode::Build).map_err(|(errors, _)| errors)?;
    if plan.target.is_none() {
        plan.target = std::env::var("CARGO_BUILD_TARGET").ok();
    }
    plan.crates = crates;
    let answer = query::cargo_build(runtime, &request, &plan).await;
    diagnostics(&answer.warnings);
    let (build, planned, root, store) = answer.result?;
    diagnostics(&build.warnings);
    if json {
        messages(stdout, &build, &planned, (&root, &store)).map_err(|error| usage(error.to_string()))?;
    }
    if build.passed() {
        Ok(())
    } else {
        Err(super::plan::build_errors(&build))
    }
}

fn messages(
    out: &mut impl Write,
    build: &query::Build,
    plan: &query::Planned,
    (root, store): (&Path, &Path),
) -> io::Result<()> {
    let mut w = Writer::new();
    let names = plan.names.read();
    let identity = |unit| Named::of(&plan.units.units[unit], &names, plan.actions.version(unit));
    for given in &build.report.rendered {
        let (unit, _) = plan.actions.unit(given.action as usize);
        records::line(out, &mut w, |w| {
            w.key("reason");
            w.string("compiler-message");
            cargo::unit(w, &identity(unit), (root, store));
            w.key("message");
            w.raw(given.reported.json());
        })?;
    }
    let Ok(outcome) = &build.outcome else { return Ok(()) };
    let placed: FastMap<_, _> = build
        .placed
        .iter()
        .flat_map(|crates| crates.iter())
        .map(|p| {
            (
                (p.package.as_str(), p.krate.as_str(), p.kind, p.triple.as_str()),
                &p.files,
            )
        })
        .collect();
    let mut ran = vec![false; outcome.actions.len()];
    for event in &build.report.log.events {
        if matches!(event.kind, Kind::End(End::Ran, _))
            && let Some(slot) = ran.get_mut(event.action as usize)
        {
            *slot = true;
        }
    }
    for (index, done) in outcome
        .actions
        .iter()
        .enumerate()
        .filter_map(|(i, done)| Some((i, done.as_ref()?)))
    {
        let (unit, script) = plan.actions.unit(index);
        let u = &plan.units.units[unit];
        let named = identity(unit);
        let directory = store.join(&done.dir);
        if script {
            if let Some(found) = &done.found {
                let mut out_dir = directory.as_os_str().to_owned();
                let run = u32::try_from(index).map_err(io::Error::other)?;
                plan.actions.out_dir(&plan.units, &names, run, |parts| {
                    for part in parts {
                        out_dir.push(part);
                    }
                });
                let dir = PathBuf::from(out_dir);
                records::line(out, &mut w, |w| {
                    w.key("reason");
                    w.string("build-script-executed");
                    cargo::unit(w, &named, (root, store));
                    let part_value = |w: &mut Writer, part: &lower::Part| {
                        if let Some((at, symbol)) = part.at
                            && let Some((before, after)) = part.text.split_at_checked(at as usize)
                        {
                            let path = match symbol {
                                crate::toolchain::Symbol::Root => root,
                                crate::toolchain::Symbol::Store => store,
                                _ => &directory,
                            };
                            w.display(format_args!("{before}{}{after}", path.display()));
                        } else {
                            w.string(&part.text);
                        }
                    };
                    for (key, parts) in [
                        ("linked_libs", &found.libs),
                        ("linked_paths", &found.search),
                        ("cfgs", &found.cfgs),
                    ] {
                        w.key(key);
                        w.array_start();
                        for part in parts {
                            part_value(w, part);
                        }
                        w.array_end();
                    }
                    w.key("env");
                    w.array_start();
                    for (name, part) in &found.env {
                        w.array_start();
                        w.string(name);
                        part_value(w, part);
                        w.array_end();
                    }
                    w.array_end();
                    w.key("out_dir");
                    w.display(dir.display());
                })?;
            }
            continue;
        }
        let selected = placed.get(&(
            named.package.as_str(),
            named.krate.as_str(),
            named.kind,
            names.text(u.triple),
        ));
        let paths: Vec<PathBuf> = selected.map_or_else(
            || done.artifacts.iter().map(|(name, _)| directory.join(name)).collect(),
            |files| {
                files
                    .iter()
                    .filter(|file| !file.path.extension().is_some_and(|ext| ext == "dSYM"))
                    .map(|file| file.path.clone())
                    .collect()
            },
        );
        let code = &plan.units.codegen[u.codegen.index()];
        records::line(out, &mut w, |w| {
            w.key("reason");
            w.string("compiler-artifact");
            cargo::unit(w, &named, (root, store));
            w.key("profile");
            w.object_start();
            w.key("opt_level");
            w.string(code.opt_level);
            w.key("debuginfo");
            let level = lower::debuginfo(code.debug);
            match level.parse() {
                Ok(number) => w.u64(number),
                Err(_) => w.string(level),
            }
            w.key("debug_assertions");
            w.bool(code.debug_assertions);
            w.key("overflow_checks");
            w.bool(code.overflow_checks);
            w.key("test");
            w.bool(u.harness);
            w.object_end();
            w.key("features");
            w.array_start();
            for &(feature, _) in &u.features {
                w.string(names.text(feature));
            }
            w.array_end();
            w.key("filenames");
            w.array_start();
            for path in &paths {
                w.display(path.display());
            }
            w.array_end();
            w.key("executable");
            let program = u.harness
                || matches!(
                    u.kind,
                    CrateKind::Bin | CrateKind::Example | CrateKind::Test | CrateKind::Bench | CrateKind::Fuzz
                );
            if program && let Some(path) = paths.first() {
                w.display(path.display());
            } else {
                w.null();
            }
            w.key("fresh");
            w.bool(!ran[index]);
        })?;
    }
    Ok(())
}
