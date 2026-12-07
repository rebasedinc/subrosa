//! Check the bytes of each action output that a second checkout takes from the first.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, Read},
    path::Path,
};

use super::Json;
use crate::{
    bench, lab,
    run::{self, named, write},
    scratch,
};
use subrosa::sys::process::{ProcessSpec, Status};

pub(super) fn check(
    sr: &Path,
    project: &Path,
    work: &Path,
    features: Option<&str>,
    profile: Option<&str>,
    corpus: bool,
) -> Result<(), String> {
    let project = std::path::absolute(project).map_err(named(project))?;
    let name = project.file_name().ok_or("the project has no name")?;
    let work = work.join(name);
    fs::create_dir_all(&work).map_err(named(&work))?;
    let cache = work.join("path-store");
    // The store and its private Cargo home start empty.
    fs::create_dir(&cache).map_err(|error| format!("create empty {}: {error}", cache.display()))?;
    let store = cache.join("store");
    let channel = if corpus {
        run::pinned_toolchain()?.channel
    } else if project.join("subrosa.toml").is_file() {
        use subrosa::{engine::Engine, project, sys::rt::Runtime};
        let selected = Runtime::new()
            .map_err(|error| error.to_string())?
            .run(async |runtime| {
                let mut engine = Engine::new(runtime, Default::default());
                let root = project::find(runtime, &mut engine, &project).await?;
                engine.get::<project::Selected>(runtime, &root).await
            })
            .map_err(|errors| format!("{errors:?}"))?;
        selected.pin.as_ref().map_or_else(
            || selected.channel.as_deref().unwrap_or("stable").to_owned(),
            subrosa::toolchain::locked_rustup_name,
        )
    } else {
        bench::project_toolchain(&project)?
    };
    let cargo = run::installed_cargo(&channel)?;
    let compiler = lab::sr_toolchain(&cargo, &channel);
    let (key, admission) = scratch::admission().map_err(|error| error.to_string())?;
    let command = |tree: &Path| {
        let mut command = lab::sr_command(sr, tree, (&store, &compiler), &["--set", "dist="]);
        command.env(key, &admission);
        command
    };
    bench::trial_worktrees(&project, 2, true, |trees| {
        let mut outputs = BTreeMap::new();
        for (side, tree) in ["from", "to"].into_iter().zip(trees) {
            if !tree.join("subrosa.toml").is_file() {
                if corpus {
                    super::select_channel(tree, &channel)?;
                }
                lab::timed(command(tree).arg("import"), lab::BUILD)?;
            }
            let trace = work.join(format!("{side}.trace.json"));
            let mut build = command(tree);
            build
                .args(["--format", "json", "--trace"])
                .arg(&trace)
                .args(["build", "--locked"])
                .args(features.into_iter().flat_map(|value| ["--features", value]))
                .args(profile.into_iter().flat_map(|value| ["--profile", value]));
            let (_, status, output, errors) = lab::completed(&ProcessSpec {
                deadline: Some(lab::BUILD),
                stdout: true,
                ..lab::spec(&build)
            })?;
            let events = work.join(format!("{side}.jsonl"));
            write(&events, &output)?;
            if status != Status::Exited(0) {
                return Err(format!(
                    "build in {} {}. See {}\n{errors}",
                    tree.display(),
                    status.ended(Some(lab::BUILD)),
                    events.display()
                ));
            }
            let summary = output
                .lines()
                .rev()
                .find(|line| line.contains(r#""type":"build""#))
                .ok_or("the build has no summary")?;
            let summary = Json::parse(summary)?;
            let (Json::Number(compiled), Json::Number(reused)) = (summary.get("compiled"), summary.get("reused"))
            else {
                return Err(format!("{} has no build counts", events.display()));
            };
            println!("{} {side}: {compiled} compiled, {reused} reused", project.display());
            read_trace(&trace, |record| {
                let args = record.get("args");
                match (side, record.get("cat").text(), record.get("name").text()) {
                    ("from", "execution", "executed") => {
                        let dir = args.get("directory").text();
                        let id = dir
                            .strip_prefix("out/")
                            .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                            .ok_or_else(|| format!("action has an invalid output directory {dir:?}"))?;
                        let path = store.join("out").join(id);
                        let Json::Number(action) = args.get("action") else {
                            return Err(format!("{} has no producer action for {dir}", trace.display()));
                        };
                        outputs.insert(format!("DirEntries({path:?})"), (path, *action, false));
                    }
                    // Exec::kept lists the actual output of a hit and each earlier build-script directory it retains.
                    ("to", "query", "DirEntries") => {
                        if let Some((_, _, shared)) = outputs.get_mut(args.get("query").text()) {
                            *shared = true;
                        }
                    }
                    _ => {}
                }
                Ok(())
            })?;
            if outputs.is_empty() || (side == "to" && (*reused == 0 || !outputs.values().any(|(_, _, shared)| *shared)))
            {
                return Err(format!(
                    "{} cannot identify the action outputs in {}",
                    side,
                    trace.display()
                ));
            }
        }
        let first = &trees[0];
        let real = fs::canonicalize(first).map_err(named(&first))?;
        let mut roots = vec![first.as_path()];
        if real != *first {
            roots.push(&real);
        }
        let (mut files, mut shared_files, mut hits) = (0_u64, 0_u64, 0_u64);
        for (dir, action, shared) in outputs.into_values() {
            let count = scan(&dir, &roots, |file, root, offset| {
                let scope = if shared { "shared" } else { "producer only" };
                println!(
                    "{scope}: action {action}, {} at byte {offset} contains {}",
                    file.display(),
                    root.display()
                );
                hits += u64::from(shared);
            })
            .map_err(named(&dir))?;
            files += count;
            if shared {
                shared_files += count;
            }
        }
        println!(
            "{}: {shared_files} shared files, {files} producer files, {hits} shared path hits",
            project.display()
        );
        if shared_files == 0 {
            return Err(format!("{} yielded no shared output files", project.display()));
        }
        if hits > 0 {
            return Err(format!("{hits} shared path hits. Evidence is in {}", work.display()));
        }
        Ok(())
    })?;
    subrosa::sys::fs::remove_protected(&cache).map_err(named(&cache))
}

/// Read the complete array from the trace writer. Each line contains at most one bounded record.
fn read_trace(path: &Path, mut visit: impl FnMut(&Json) -> Result<(), String>) -> Result<(), String> {
    let file = fs::File::open(path).map_err(named(&path))?;
    let mut lines = io::BufReader::new(file).lines();
    if lines.next().transpose().map_err(named(path))?.as_deref() != Some("[") {
        return Err(format!("{} has no trace array", path.display()));
    }
    for line in lines {
        let line = line.map_err(named(path))?;
        if line == "]" {
            return Ok(());
        }
        if line.contains(r#""name":"executed""#) || line.contains(r#""name":"DirEntries""#) {
            visit(&Json::parse(line.trim_end_matches(','))?)?;
        }
    }
    Err(format!("{} ends before the trace is complete", path.display()))
}

/// Scan file contents and link targets. Keep enough bytes between reads to find a path across the buffer boundary.
fn scan(dir: &Path, roots: &[&Path], mut hit: impl FnMut(&Path, &Path, u64)) -> io::Result<u64> {
    // Horspool skips bytes that cannot start a path. The oracle also scans large binaries in debug builds.
    let patterns: Vec<_> = roots
        .iter()
        .map(|&root| {
            let bytes = root.as_os_str().as_encoded_bytes();
            let end = bytes.len() - 1;
            let mut shift = [bytes.len(); 256];
            for (at, &byte) in bytes[..end].iter().enumerate() {
                shift[usize::from(byte)] = end - at;
            }
            (root, bytes, shift)
        })
        .collect();
    let overlap = roots.iter().map(|root| root.as_os_str().len()).max().unwrap_or(1) - 1;
    let mut buffer = vec![0; 64 * 1024 + overlap];
    let mut pending = vec![dir.to_owned()];
    let mut count = 0;
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            let mut input: Box<dyn Read> = if kind.is_symlink() {
                Box::new(io::Cursor::new(
                    fs::read_link(&path)?.into_os_string().into_encoded_bytes(),
                ))
            } else if kind.is_file() {
                Box::new(fs::File::open(&path)?)
            } else {
                return Err(io::Error::other(format!("unexpected file type at {}", path.display())));
            };
            count += 1;
            let (mut saved, mut offset) = (0, 0);
            loop {
                let read = input.read(&mut buffer[saved..])?;
                if read == 0 {
                    break;
                }
                let end = saved + read;
                for (root, needle, shift) in &patterns {
                    let last = needle.len() - 1;
                    let mut at = saved.saturating_sub(last);
                    while at + needle.len() <= end {
                        let byte = buffer[at + last];
                        if byte == needle[last] && &buffer[at..=at + last] == *needle {
                            hit(&path, root, offset + at as u64);
                        }
                        at += shift[usize::from(byte)];
                    }
                }
                saved = overlap.min(end);
                buffer.copy_within(end - saved..end, 0);
                offset += (end - saved) as u64;
            }
        }
    }
    Ok(count)
}
