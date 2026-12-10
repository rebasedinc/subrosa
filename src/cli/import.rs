//! `sr import`: writes native manifests and a lock for a Cargo workspace and prints the report.

use std::{
    fmt::Write as _,
    io::{self, IsTerminal, Read, Write},
    path::Path,
    time::{Duration, Instant},
};

use super::{
    EXIT_FAILED, Environment, Failed, Format,
    args::Parsed,
    lock,
    query::inputs,
    records,
    term::{count, duration},
};
use crate::{
    diagnostic::{Severity, and},
    format::json::Writer,
    ops::import,
    project::import::Class,
    sys::rt,
};

/// `sr import`. `sr import --check` writes nothing, and reports the copy that it imported into.
pub(super) async fn run(
    runtime: &rt::Context,
    parsed: &Parsed,
    format: Format,
    environment: Environment,
    (stdout, stderr): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let started = Instant::now();
    let inputs = inputs(parsed)?;
    let timed = parsed.flag("trial");
    let check = timed || parsed.flag("check");
    let apply = parsed.flag("apply-fixes");
    if check && apply {
        let error = crate::diagnostic::Diagnostic::error("SR0004", "`--apply-fixes` requires a writable import")
            .help("run `sr import --apply-fixes` after the preview");
        return Err((vec![error], super::EXIT_USAGE));
    }
    let (imported, copied, trial) = match check {
        true => {
            let checked = import::preview(runtime, Path::new("."), &inputs.env, &inputs.set, timed).await;
            let checked = checked.map_err(|errors| (errors, EXIT_FAILED))?;
            (checked.imported, Some((checked.copied, checked.copy)), checked.trial)
        }
        false => {
            let choose: Option<fn(&[String]) -> bool> = if apply {
                Some(|_| true)
            } else if format == Format::Human
                && io::stdin().is_terminal()
                && io::stderr().is_terminal()
                && std::env::var_os("CI").is_none()
            {
                Some(confirm)
            } else {
                None
            };
            let imported = import::with_fixes(runtime, Path::new("."), &inputs.env, &inputs.set, choose).await;
            (imported.map_err(|errors| (errors, EXIT_FAILED))?, None, Vec::new())
        }
    };
    let mut line = Writer::new();
    // A check writes no file, so it names none.
    for (verb, file) in imported
        .written
        .iter()
        .chain(&imported.locks)
        .map(|file| ("wrote", file))
        .chain(imported.fixed.iter().map(|file| ("applied fix to", file)))
        .filter(|_| !check)
    {
        // A closed output ends the results. It is not a failure.
        let written = match format {
            Format::Human => writeln!(stdout, "{verb} {file}"),
            Format::Json => records::line(stdout, &mut line, |w| {
                w.key("type");
                w.string("import");
                w.key("file");
                w.string(file);
            }),
        };
        if written.is_err() {
            break;
        }
    }
    if let (Some(((files, bytes), wall)), Format::Json) = (copied, format) {
        drop(records::line(stdout, &mut line, |w| {
            w.key("type");
            w.string("copy");
            w.key("files");
            w.u64(files);
            w.key("bytes");
            w.u64(bytes);
            w.key("wall");
            w.u64(crate::sys::rt::micros(wall));
        }));
    }
    for diagnostic in &imported.report {
        super::report(stderr, stdout, diagnostic, format, environment);
    }
    lock::report(&imported.resolved, true, format, environment, (stdout, stderr));
    match format {
        Format::Human if !trial.is_empty() => {
            if timed {
                stderr.push_str("Trial in a private copy, with an empty store\n");
            }
            for phase in &trial {
                let time = duration(phase.wall);
                writeln!(stderr, "  {:<16}{time:>7}   {}", phase.name, counted(phase)).unwrap_or_default();
            }
        }
        Format::Human => {}
        Format::Json => {
            for phase in &trial {
                let [first, second] = match phase.name {
                    "fetch" => ["sources", "components"],
                    _ => ["compiled", "reused"],
                };
                let values = [
                    ("wall", rt::micros(phase.wall)),
                    ("cpu", rt::micros(phase.cpu)),
                    (first, phase.counts.0 as u64),
                    (second, phase.counts.1 as u64),
                ];
                drop(records::line(stdout, &mut line, |w| {
                    w.key("type");
                    w.string("trial");
                    w.key("phase");
                    w.string(phase.name);
                    for (key, value) in values {
                        w.key(key);
                        w.u64(value);
                    }
                    if let Some(file) = &phase.file {
                        w.key("file");
                        w.string(file);
                    }
                    if phase.failed {
                        w.key("failed");
                        w.bool(true);
                    }
                }));
            }
        }
    }
    // The summary counts the lines of each class but the defects, which are errors.
    let [unsupported, boundary, facility] = [Class::Unsupported, Class::Boundary, Class::Facility].map(|class| {
        (imported.report.iter())
            .filter(|line| Class::of(line.code) == Some(class))
            .count()
    });
    match format {
        Format::Human => {
            let locks = match imported.locks.len() {
                0 => String::new(),
                written => format!(" and {}", count(written, "lock")),
            };
            let (what, done) = match check {
                true => ("import check", ", not written"),
                false => ("import", " written"),
            };
            stderr.push_str(&cargo_line(&imported));
            // The summary line ends stderr.
            let facilities = match facility {
                1 => "1 native facility".to_owned(),
                facility => format!("{facility} native facilities"),
            };
            writeln!(
                stderr,
                "Finished {what} in {} · {}{locks}{done} · {unsupported} unsupported, {boundary} at a boundary, \
                 {facilities}",
                duration(started.elapsed()),
                count(imported.written.len(), "manifest")
            )
            .unwrap_or_default();
        }
        Format::Json => drop(records::line(stdout, &mut line, |w| {
            w.key("type");
            w.string("report");
            w.key("written");
            w.bool(!check);
            for (key, value) in [
                ("manifests", imported.written.len()),
                ("locks", imported.locks.len()),
                ("unsupported", unsupported),
                ("boundary", boundary),
                ("facility", facility),
            ] {
                w.key(key);
                w.u64(value as u64);
            }
            for (key, files) in [("cargo", &imported.cargo), ("exported", &imported.exported)] {
                w.key(key);
                w.strings(files);
            }
        })),
    }
    if imported
        .report
        .iter()
        .any(|diagnostic| diagnostic.severity == Severity::Error)
    {
        return Err((Vec::new(), EXIT_FAILED));
    }
    Ok(())
}

/// A terminal user has two minutes to accept all listed task edits. EOF or a closed terminal declines them.
fn confirm(files: &[String]) -> bool {
    let mut out = io::stderr().lock();
    for file in files {
        if writeln!(out, "Replace Cargo commands in {file}").is_err() {
            return false;
        }
    }
    if write!(out, "Apply these fixes? [y/N] ")
        .and_then(|()| out.flush())
        .is_err()
    {
        return false;
    }
    drop(out);
    let (send, reply) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut answer = String::new();
        let accepted = io::BufRead::read_line(&mut io::stdin().lock().take(16), &mut answer).is_ok()
            && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes");
        // The prompt can expire while the terminal waits for input.
        send.send(accepted).unwrap_or(());
    });
    reply.recv_timeout(Duration::from_secs(120)).unwrap_or(false)
}

/// The line of the Cargo files of an import, for people: the files that the import wrote the
/// export over, and each other Cargo file that subrosa reads no more, which stays. An import that wrote no export names
/// each Cargo file that it read.
fn cargo_line(imported: &import::Imported) -> String {
    let named = |files: &[&String]| {
        let (manifests, others): (Vec<&String>, Vec<&String>) =
            (files.iter()).partition(|file| Path::new(file).file_name() == Some("Cargo.toml".as_ref()));
        let manifests = (!manifests.is_empty()).then(|| format!("{} `Cargo.toml`", manifests.len()));
        let files: Vec<String> = (manifests.into_iter())
            .chain(others.iter().map(|file| format!("`{file}`")))
            .collect();
        and(&files)
    };
    let (cargo, exported) = (&imported.cargo, &imported.exported);
    if exported.is_empty() {
        return format!(
            "subrosa reads none of these files again: {}. Keep each one while a tool of this report reads it.\n",
            named(&cargo.iter().collect::<Vec<_>>())
        );
    }
    // A legacy `rust-toolchain` goes, and the `rust-toolchain.toml` of the export takes its place.
    let removed =
        cargo.iter().any(|file| file == "rust-toolchain") && exported.iter().any(|file| file == "rust-toolchain.toml");
    let kept: Vec<&String> = (cargo.iter())
        .filter(|file| !exported.contains(file) && !(removed && *file == "rust-toolchain"))
        .collect();
    // The export writes over each file that the import read: the legacy file when it read no `rust-toolchain.toml`.
    let legacy = "rust-toolchain".to_owned();
    let over: Vec<&String> = (exported.iter())
        .map(|file| match file.as_str() {
            "rust-toolchain.toml" if removed && !cargo.contains(file) => &legacy,
            _ => file,
        })
        .collect();
    let mut line = format!(
        "The import writes the export of `subrosa.toml` over {}. `sr ci` fails while a tracked one differs from its \
         export. subrosa reads none of these files again.",
        named(&over)
    );
    if removed {
        line.push_str(" `rust-toolchain.toml` takes the place of `rust-toolchain`.");
    }
    match kept[..] {
        [] => {}
        [one] => write!(line, " It reads no `{one}` either, which stays.").unwrap_or_default(),
        _ => write!(line, " It reads none of {} either, which stay.", named(&kept)).unwrap_or_default(),
    }
    line + "\n"
}

/// What a phase of the trial counted, for people. The second worktree also counts each
/// output that it reused from the store.
fn counted(phase: &import::Phase) -> String {
    let (first, second) = phase.counts;
    let counts = match (phase.name, &phase.file) {
        ("fetch", _) => format!("{}, {}", count(first, "source"), count(second, "toolchain component")),
        ("second worktree", _) => format!("{first} compiled, {second} reused"),
        (_, Some(file)) => format!("{first} compiled · {file}"),
        _ => format!("{first} compiled"),
    };
    if phase.failed {
        format!("failed · {counts}")
    } else {
        counts
    }
}
