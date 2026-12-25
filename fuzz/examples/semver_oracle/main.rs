//! Generates the SemVer differential fixtures.
//!
//! `tests/fixtures/semver/SOURCE.md` gives the command. It takes a checkout of the index and the output directory.
//!
//! Reads each version (`vers`) and dependency requirement (`deps[].req`) string
//! in a crates.io index checkout, and adds hand-written edge cases. Records
//! what the `semver` crate (the implementation of Cargo) does with each:
//!
//! - `versions.jsonl`: `[text, display]` for accepted versions, in the sort
//!   order of `semver`, then `[text, null]` for rejected ones.
//! - `reqs.jsonl`: `[text, display, checksum]` or `[text, null, null]`. The
//!   checksum covers which probe versions the requirement matches. The probes
//!   come from the comparators of the requirement (see `probes`), so each
//!   boundary is tested. `tests/semver_fixtures.rs` includes the same
//!   `probes.rs`.
//!
//! Expected values come only from `semver`. The JSON reader and writer of
//! subrosa handle input and output. Its SemVer code is never used here.

use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use subrosa::format::json::{self, Event, Line, Writer};

mod probes;
use probes::{checksum, probes};

/// Inputs no index contains but Cargo still has to answer for.
const EXTRA_VERSIONS: &[&str] = &[
    "",
    "1",
    "1.2",
    "1.2.3",
    " 1.2.3",
    "1.2.3 ",
    "v1.2.3",
    "01.2.3",
    "1.02.3",
    "1.2.03",
    "1.2.3-",
    "1.2.3+",
    "1.2.3-01",
    "1.2.3-0",
    "1.2.3-0a",
    "1.2.3+01",
    "1.2.3-a..b",
    "1.2.3-a.",
    "1.2.3-.a",
    "1.2.3-a_b",
    "1.2.3+a+b",
    "1.2.3-a+b-c.d",
    "1.2.3-é",
    "18446744073709551615.0.0",
    "18446744073709551616.0.0",
    "1.2.3.4",
    "1..3",
    "-1.2.3",
    "1.2.3-alpha.1.beta.11",
    "0.0.0",
    "1.2.3-rc.1+build.1",
    "1.2.3+build.01.0",
];

const EXTRA_REQS: &[&str] = &[
    "",
    " ",
    "*",
    "x",
    "X",
    " * ",
    "*, 1",
    "1, *",
    "*1",
    "**",
    "1.*",
    "1.x.X",
    "1.*.3",
    "1.*.*",
    ">=1.*",
    "=1.2",
    "~1",
    "~1.2",
    "~1.2.3",
    "^0",
    "^0.0",
    "^0.0.3",
    "^0.2.3",
    "^1.2.3",
    "1.2.3",
    ">1",
    ">=1.2, <2",
    " >= 1.2 ,< 2 ",
    "1 2",
    "1,",
    ",1",
    "1,,2",
    "=1.2.3-rc.1+build",
    "1.2-alpha",
    "1.2.3-",
    ">= 01",
    "\t1",
    "1\t",
    "<=0.1",
    "<1.2.3-alpha",
    "~1.2.3-beta",
    "^1.0.0-alpha.1",
    "=1.0.0-alpha",
    ">1.0.0-alpha, <1.0.0",
    "1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1",
    "1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1",
    "18446744073709551615.18446744073709551615.18446744073709551615",
    "18446744073709551616",
    "=0.0.0",
    "<0.0.0",
    ">18446744073709551615",
];

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [index, out] = args.as_slice() else {
        eprintln!("usage: semver_oracle <crates.io-index checkout> <output dir>");
        return ExitCode::from(2);
    };
    match run(Path::new(index), Path::new(out)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(index: &Path, out: &Path) -> Result<(), String> {
    let mut versions = BTreeSet::new();
    let mut reqs = BTreeSet::new();
    let mut files = 0usize;
    for path in index_files(index)? {
        files += 1;
        let text = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        for line in json::lines(&text) {
            collect(line, &mut versions, &mut reqs).map_err(|error| {
                let at = line.offset + error.offset;
                format!("{}: {} at byte {at}", path.display(), error.message())
            })?;
        }
    }
    let from_index = (versions.len(), reqs.len());
    versions.extend(EXTRA_VERSIONS.iter().map(|s| (*s).to_owned()));
    reqs.extend(EXTRA_REQS.iter().map(|s| (*s).to_owned()));

    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    write_versions(&versions, &out.join("versions.jsonl"))?;
    write_reqs(&reqs, &out.join("reqs.jsonl"))?;
    eprintln!(
        "{files} index files; {} distinct versions and {} distinct requirements from the index, {} and {} with extras",
        from_index.0,
        from_index.1,
        versions.len(),
        reqs.len()
    );
    Ok(())
}

fn index_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                dirs.push(path);
            } else if dir != root {
                // Index entries are in subdirectories. The root holds
                // `config.json` and documentation.
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Collects `vers` and `deps[].req` from one index line.
fn collect(line: Line<'_>, versions: &mut BTreeSet<String>, reqs: &mut BTreeSet<String>) -> Result<(), json::Error> {
    let mut reader = line.reader()?;
    // The member name each open container sits under.
    let mut containers = Vec::new();
    let mut key = None;
    while let Some(event) = reader.next_event()? {
        match event {
            Event::Key(name) => key = Some(name.decode()),
            Event::ObjectStart | Event::ArrayStart => containers.push(key.take()),
            Event::ObjectEnd | Event::ArrayEnd => {
                containers.pop();
            }
            Event::Str(value) => {
                let key = key.take();
                match (containers.len(), key.as_deref()) {
                    (1, Some("vers")) => {
                        versions.insert(value.decode().into_owned());
                    }
                    (3, Some("req")) if containers[1].as_deref() == Some("deps") => {
                        reqs.insert(value.decode().into_owned());
                    }
                    _ => {}
                }
            }
            Event::Number(_) | Event::Bool(_) | Event::Null => key = None,
        }
    }
    Ok(())
}

fn write_versions(versions: &BTreeSet<String>, path: &Path) -> Result<(), String> {
    let mut accepted: Vec<(semver::Version, &String)> = versions
        .iter()
        .filter_map(|text| text.parse().ok().map(|version| (version, text)))
        .collect();
    accepted.sort();
    let mut lines = String::new();
    for (version, text) in &accepted {
        lines.push_str(&line(|w| {
            w.string(text);
            w.string(&version.to_string());
        }));
    }
    for text in versions.iter().filter(|text| text.parse::<semver::Version>().is_err()) {
        lines.push_str(&line(|w| {
            w.string(text);
            w.null();
        }));
    }
    fs::write(path, lines).map_err(|e| e.to_string())
}

fn write_reqs(reqs: &BTreeSet<String>, path: &Path) -> Result<(), String> {
    let mut lines = String::new();
    for text in reqs {
        lines.push_str(&line(|w| {
            w.string(text);
            match text.parse::<semver::VersionReq>() {
                Ok(req) => {
                    w.string(&req.to_string());
                    let comparators = req
                        .comparators
                        .iter()
                        .map(|c| (c.major, c.minor, c.patch, c.pre.as_str()));
                    let sum = checksum(probes(comparators).into_iter().map(|(a, b, c, pre)| {
                        let mut version = semver::Version::new(a, b, c);
                        version.pre = semver::Prerelease::new(pre).expect("probe prereleases are valid");
                        req.matches(&version)
                    }));
                    w.string(&format!("{sum:016x}"));
                }
                Err(_) => {
                    w.null();
                    w.null();
                }
            }
        }));
    }
    fs::write(path, lines).map_err(|e| e.to_string())
}

/// One JSON array per line.
fn line(fill: impl FnOnce(&mut Writer)) -> String {
    let mut writer = Writer::new();
    writer.array_start();
    fill(&mut writer);
    writer.array_end();
    let mut text = writer.finish();
    text.push('\n');
    text
}
