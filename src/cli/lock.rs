//! `sr lock` and `sr update`: the lock of each domain, for people or as JSON Lines. A line names each
//! record that a resolve added, removed, or moved.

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
    format::{json::Writer, semver::Version},
    ops::query::{self, Request},
    resolve::{Move, Precise, Resolved, Update},
    sys::rt,
    vcs::Revision,
};

/// `sr lock`, or `sr update` when `update` holds.
pub(super) async fn run(
    runtime: &rt::Context,
    parsed: &Parsed,
    update: bool,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let advisory = parsed.value("advisory");
    let list = parsed.flag("list");
    if (list || advisory.is_some()) && (!parsed.args.is_empty() || parsed.value("precise").is_some())
        || list && advisory.is_some()
    {
        return Err((
            vec![Diagnostic::error(
                "SR0006",
                "use `--list` or `--advisory <id>` on its own",
            )],
            EXIT_USAGE,
        ));
    }
    if list {
        let request = inputs.request();
        let operation = Operation::start("Listing", format, environment, &inputs.counts);
        let (document, _) = operation.answer(query::update_list(runtime, &request).await, (stdout, stderr))?;
        let line = match format {
            Format::Human => document + "\n",
            Format::Json => records::inventory("updates", crate::LOCK, &document),
        };
        // A reader can close the output after its last package.
        stdout.write_all(line.as_bytes()).unwrap_or_default();
        return Ok(());
    }
    let precise = match parsed.value("precise") {
        None => None,
        Some(_) if parsed.args.len() != 1 => {
            let error = Diagnostic::error("SR0006", "`--precise` requires exactly one package")
                .help("run `sr update <package> --precise <version|revision>`");
            return Err((vec![error], EXIT_USAGE));
        }
        // A version has dots, and the revision of a git source is hex digits alone.
        Some(text) => Some(match (Version::parse(text), Revision::of_hex(text)) {
            (Ok(version), _) => Precise::Version(version),
            (_, Some(revision)) => Precise::Revision(revision),
            _ => {
                let error = Diagnostic::error("SR0004", format!("`{text}` is not a valid <version|revision>"));
                let help = "write a version such as `1.2.3`, or the 40 hex digits of a commit of a git source";
                return Err((vec![error.help(help)], EXIT_USAGE));
            }
        }),
    };
    let request = Request {
        locked: parsed.flag("locked"),
        ..inputs.request()
    };
    let verb = if update { "Updating" } else { "Locking" };
    let operation = Operation::start(verb, format, environment, &inputs.counts);
    let answer = match update {
        true if let Some(id) = advisory => query::repair(runtime, &request, id).await,
        true => {
            let update = Update {
                names: parsed.args.clone(),
                precise,
            };
            query::update(runtime, &request, &update).await
        }
        false => query::lock(runtime, &request).await,
    };
    let (locks, elapsed) = operation.answer(answer, (stdout, stderr))?;
    report(&locks.report.resolved, true, format, environment, (stdout, stderr));
    if format == Format::Human {
        let packages: usize = locks.locks.iter().map(|(_, lock)| lock.packages.len()).sum();
        let written: std::collections::BTreeSet<&str> =
            locks.report.resolved.iter().map(|one| one.file.as_str()).collect();
        let result = match (written.first(), locks.locks.len()) {
            (Some(file), _) if written.len() == 1 => format!("Wrote `{file}`"),
            (Some(_), _) => format!("Wrote {}", count(written.len(), "lock")),
            (None, 1) => "Lock unchanged".to_owned(),
            (None, n) => format!("{} unchanged", count(n, "lock")),
        };
        writeln!(
            stderr,
            "{result} in {} · {}",
            duration(elapsed),
            count(packages, "package")
        )
        .unwrap_or_default();
    }
    Ok(())
}

/// `sr fetch`: each lock, as `sr lock` gives it, then each source and each toolchain component that a build can need,
/// in the store.
pub(super) async fn fetch(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = Request {
        locked: parsed.flag("locked"),
        ..inputs.request()
    };
    let operation = Operation::start("Fetching", format, environment, &inputs.counts);
    let answer = query::fetch(runtime, &request).await;
    let (fetched, elapsed) = operation.answer(answer, (stdout, stderr))?;
    report(
        &fetched.locks.report.resolved,
        false,
        format,
        environment,
        (stdout, stderr),
    );
    match format {
        Format::Human => writeln!(
            stderr,
            "Finished fetch in {} · {}, {}, {}",
            duration(elapsed),
            count(fetched.locks.locks.len(), "lock"),
            count(fetched.sources, "source"),
            count(fetched.components, "toolchain component")
        )
        .unwrap_or_default(),
        Format::Json => {
            let record = records::fetch(fetched.locks.locks.len(), fetched.sources, fetched.components);
            super::emit(stdout, record.as_bytes());
        }
    }
    Ok(())
}

/// `sr vendor`: each lock, as `sr fetch` reads it, then the vendor directory. A `[vendor]` table that it adds to the root
/// `subrosa.toml` is a result.
pub(super) async fn vendor(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = Request {
        locked: parsed.flag("locked"),
        ..inputs.request()
    };
    let operation = Operation::start("Vendoring", format, environment, &inputs.counts);
    let answer = query::vendor(runtime, &request).await;
    let (vendored, elapsed) = operation.answer(answer, (stdout, stderr))?;
    report(
        &vendored.locks.report.resolved,
        false,
        format,
        environment,
        (stdout, stderr),
    );
    if let Some(dir) = &vendored.declared {
        // A closed output ends the results. It is not a failure.
        drop(match format {
            Format::Human => writeln!(stdout, "{}: added [vendor] dir = \"{dir}\"", crate::MANIFEST),
            Format::Json => records::line(stdout, &mut Writer::new(), |w| {
                w.key("type");
                w.string("vendor");
                w.key("file");
                w.string(crate::MANIFEST);
                w.key("dir");
                w.string(dir);
            }),
        });
    }
    if format == Format::Human {
        writeln!(
            stderr,
            "Finished vendor in {} · {}, {}, {} fetched",
            duration(elapsed),
            count(vendored.locks.locks.len(), "lock"),
            count(vendored.sources, "source"),
            vendored.fetched
        )
        .unwrap_or_default();
    }
    Ok(())
}

/// Reports each resolve of `resolved`: its warnings, then each record that it moved. With `results`, as for `sr lock`,
/// a move is a line of stdout. Else it is status on stderr, before the output of the command. JSON mode writes a `move`
/// record to stdout either way.
pub(super) fn report(
    resolved: &[Resolved],
    results: bool,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) {
    let mut line = Writer::new();
    for resolved in resolved {
        for diagnostic in &resolved.warnings {
            super::report(stderr, stdout, diagnostic, format, environment);
        }
        if format == Format::Json {
            let stats = &resolved.stats;
            let written = records::line(stdout, &mut line, |w| {
                w.key("type");
                w.string("resolve");
                w.key("file");
                w.string(&resolved.file);
                for (key, time) in [
                    ("fetch", stats.fetch),
                    ("solve", stats.solve),
                    ("validate", stats.validate),
                ] {
                    w.key(key);
                    w.u64(crate::sys::rt::micros(time));
                }
                w.key("requests");
                w.u64(stats.requests.into());
                w.key("decisions");
                w.u64(stats.decisions.into());
                w.key("backtracks");
                w.u64(stats.backtracks.into());
                w.key("guesses");
                w.u64(stats.guesses.into());
                w.key("wasted");
                w.u64(stats.wasted.into());
            });
            if written.is_err() {
                return;
            }
        }
        for (at, moved) in resolved.moves.iter().enumerate() {
            // The cause that a run of moves shares goes once, after the last move of the run.
            let shared = (resolved.moves.get(at + 1)).is_some_and(|next| next.cause == moved.cause);
            let text = format!("{}: {}", resolved.file, human(moved, !shared));
            // A closed output ends the results. It is not a failure.
            let written = match format {
                Format::Human if results => writeln!(stdout, "{text}"),
                Format::Human => {
                    writeln!(stderr, "Locked {text}").unwrap_or_default();
                    Ok(())
                }
                Format::Json => records::line(stdout, &mut line, |w| {
                    w.key("type");
                    w.string("move");
                    w.key("file");
                    w.string(&resolved.file);
                    w.key("identity");
                    w.string(&moved.identity);
                    for (key, version) in [("from", &moved.from), ("to", &moved.to)] {
                        w.key(key);
                        match version {
                            Some(version) => w.display(version),
                            None => w.null(),
                        }
                    }
                    w.key("held");
                    match &moved.held {
                        Some(held) => w.string(held),
                        None => w.null(),
                    }
                    w.key("cause");
                    w.strings(&moved.cause);
                }),
            };
            if written.is_err() {
                return;
            }
        }
    }
}

/// A move for people: `added`, `removed`, or `moved`, the identity, the versions, and a newer version that a filter
/// held back. With `caused`, the cause of a move of an import goes on the lines after it.
fn human(moved: &Move, caused: bool) -> String {
    let text = match (&moved.from, &moved.to) {
        (None, Some(to)) => format!("added {} {to}", moved.identity),
        (Some(from), None) => format!("removed {} {from}", moved.identity),
        (Some(from), Some(to)) => format!("moved {} {from} to {to}", moved.identity),
        (None, None) => format!("kept {}", moved.identity),
    };
    let text = match &moved.held {
        Some(held) => format!("{text} ({held})"),
        None => text,
    };
    let cause = moved.cause.iter().filter(|_| caused);
    cause.fold(text, |text, line| format!("{text}\n  {line}"))
}

/// `sr why package <name>`: each lock record of the package. Lists paths from members, requirements,
/// and the reason for its version. Data goes to stdout.
pub(super) async fn why(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let name = parsed.args.first().map(String::as_str).unwrap_or_default();
    let answer = query::why(runtime, &request, name).await;
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    report(&answer.resolved, false, format, environment, (stdout, stderr));
    let whys = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    let mut line = Writer::new();
    for why in &whys {
        // A closed output ends the results. It is not a failure.
        let written = match format {
            Format::Human => {
                let mut text = format!("{}: {} in {}\n", why.identity, why.version, why.file);
                for path in &why.paths {
                    writeln!(text, "  path: {}", path.join(" → ")).unwrap_or_default();
                }
                for required in &why.required {
                    writeln!(text, "  required: {required}").unwrap_or_default();
                }
                for reason in &why.reasons {
                    writeln!(text, "  reason: {reason}").unwrap_or_default();
                }
                stdout.write_all(text.as_bytes())
            }
            Format::Json => records::line(stdout, &mut line, |w| {
                w.key("type");
                w.string("why");
                w.key("file");
                w.string(&why.file);
                w.key("identity");
                w.string(&why.identity);
                w.key("version");
                w.display(&why.version);
                w.key("paths");
                w.array_start();
                for path in &why.paths {
                    w.strings(path);
                }
                w.array_end();
                for (key, items) in [("required", &why.required), ("reasons", &why.reasons)] {
                    w.key(key);
                    w.strings(items);
                }
            }),
        };
        if written.is_err() {
            break;
        }
    }
    Ok(())
}

/// `sr why lock`: for each lock, that it replays, or each input that changed and each move that a resolve
/// would make. It writes nothing. Data goes to stdout.
pub(super) async fn draft(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let request = inputs.request();
    let answer = query::draft(runtime, &request).await;
    super::reports(&answer.warnings, format, environment, (stdout, stderr));
    let drafts = answer.result.map_err(|errors| (errors, EXIT_FAILED))?;
    let mut line = Writer::new();
    for drafted in &drafts {
        // A closed output ends the results. It is not a failure.
        let written = match format {
            Format::Human if drafted.changed.is_empty() => {
                writeln!(stdout, "{} replays: its inputs equal the request", drafted.file)
            }
            Format::Human => {
                let changed: String = drafted.changed.iter().map(|change| format!("  {change}\n")).collect();
                write!(stdout, "{} needs a change:\n{changed}", drafted.file)
            }
            Format::Json => records::line(stdout, &mut line, |w| {
                w.key("type");
                w.string("draft");
                w.key("file");
                w.string(&drafted.file);
                w.key("changed");
                w.strings(&drafted.changed);
            }),
        };
        if written.is_err() {
            return Ok(());
        }
        report(
            std::slice::from_ref(drafted),
            true,
            format,
            environment,
            (stdout, stderr),
        );
    }
    Ok(())
}
