//! `cargo xtask lab study [--count N]`: the trial study of top crates, after the 100-project, 12-worktree study of
//! Mitts. It takes the `N` crates ([`COUNT`] by default) of the compatibility list that built as under Cargo in the
//! least time (`benchmarks/compatibility/results.jsonl`), at the versions and the lock time of that list. For each
//! crate, Cargo, Mitts, and subrosa each build [`TREES`] fresh worktrees of one commit at once, cold. Each tool fetches
//! the dependencies into its own empty state outside the measure, then builds offline. Subrosa runs as a trial, with no
//! import, as a new user meets it first. Mitts shares the units of the workspace across worktrees, as subrosa does.
//!
//! Each crate gives the wall time, the CPU time, the compiler starts, the bytes written, and the peak memory of each
//! tool. A miss is a crate where subrosa took more wall time than another tool, or failed where that tool built. The
//! order of the tools rotates from crate to crate. Each run appends one line for each crate to
//! `benchmarks/raw/<host>/study.jsonl`, and prints the misses and the totals.

use std::{fs, io::Write as _, path::Path, process::Command};

use subrosa::{
    format::json::Writer,
    sys::process::{self, Status},
};

use super::{
    Cost, Json, Summary, bench, cargo_binary, cargo_command, clients, compiled, named, read, remove_tree, revision,
    root, scratch, sr_command, sr_toolchain, step,
};
use crate::{compat, run};

/// The crates of a study with no `--count`, as in the study of Mitts.
pub(super) const COUNT: usize = 100;

/// The worktrees of each tool for each crate, as in the study of Mitts.
const TREES: usize = 12;

const TOOLS: [&str; 3] = ["cargo", "mitts", "subrosa"];

pub(super) fn run(count: usize, summary: &mut Summary) -> Result<(), String> {
    let toolchain = run::pinned_toolchain()?.channel;
    let cargo = cargo_binary(&toolchain)?;
    summary.version("cargo", &cargo)?;
    let mitts = process::found("mitts").ok_or("lab study needs mitts on the PATH")?;
    summary.version("mitts", &mitts)?;
    let sr = super::sr(summary)?;
    let compiler = sr_toolchain(&cargo, &toolchain);
    let results = read(root().join("benchmarks/compatibility/results.jsonl"))?;
    let mut crates: Vec<(u64, String, String, String)> = (results.lines())
        .map(Json::parse)
        .filter_map(Result::ok)
        .filter(|record| record.get("class").text() == "equal")
        .map(|record| {
            let text = |key| record.get(key).text().to_owned();
            (
                record.get("seconds").number(),
                text("name"),
                text("version"),
                text("published"),
            )
        })
        .collect();
    crates.sort();
    crates.truncate(count);
    let cache = bench::bench_dir().join("study");
    let revision = revision()?;
    let path = bench::baseline_dir()?.join("study.jsonl");
    let mut totals = [(0.0, 0.0); TOOLS.len()];
    let mut misses = Vec::new();
    for (number, (_, name, version, published)) in crates.iter().enumerate() {
        // Each crate has a directory of its own: the lock step of `compat` puts the Cargo home beside the project.
        let dir = cache.join(format!("{name}-{version}"));
        let project = dir.join("crate");
        if !project.join(".git").is_dir() {
            let (name, version) = compat::entry(name, version)?;
            // A preparation that stopped leaves a partial directory.
            remove_tree(&dir)?;
            let work = dir.join("unpack");
            fs::create_dir_all(&work).map_err(named(&work))?;
            compat::unpack(&name, &version, &work, &project)?;
            if compat::lock(&name, &project, published)?.is_some() {
                return Err(format!("{name} {version}: Cargo resolves no lock at {published}"));
            }
            fs::remove_dir_all(&work).map_err(named(&work))?;
        }
        let order: Vec<usize> = (0..TOOLS.len()).map(|at| (number + at) % TOOLS.len()).collect();
        let mut costs: Vec<Option<(Cost, u64, Option<String>)>> = vec![None; TOOLS.len()];
        // One more worktree, after those of the tools, where subrosa imports the crate to fetch its sources.
        bench::trial_worktrees(&project, TREES * TOOLS.len() + 1, true, |trees| {
            for &tool in &order {
                let group = &trees[TREES * tool..TREES * (tool + 1)];
                let mut trial = scratch(&format!("study-{}", TOOLS[tool]))?;
                let at: &Path = &trial;
                let command = |tree: &Path, args: &[&str]| -> Command {
                    match TOOLS[tool] {
                        "subrosa" => sr_command(&sr, tree, (&at.join("store"), &compiler), args),
                        "mitts" => {
                            let mut command = cargo_command(&mitts, &toolchain, tree, &at.join("home"), args);
                            command
                                .env("MITTS_CACHE_DIR", at.join("cache/mitts"))
                                .env("MITTS_SHARE_WORKSPACE_CRATES", "1");
                            command
                        }
                        _ => cargo_command(&cargo, &toolchain, tree, &at.join("home"), args),
                    }
                };
                let (fetch, build): (&[&str], &[&str]) = if TOOLS[tool] == "subrosa" {
                    (
                        &["fetch", "--locked"],
                        &["--format", "json", "--offline", "build", "--locked"],
                    )
                } else {
                    (&["fetch", "--locked"], &["build", "--locked", "--offline"])
                };
                // A trial fetches nothing alone (SR1010), so subrosa fetches into its store in an imported worktree
                // that it does not measure. Its 12 measured worktrees stay Cargo checkouts.
                let mut prefetch = match TOOLS[tool] {
                    "mitts" => cargo_command(&cargo, &toolchain, &group[0], &at.join("home"), fetch),
                    "subrosa" => {
                        let helper = trees.last().ok_or("no fetch worktree")?;
                        step(&format!("{name}: subrosa import"), &mut command(helper, &["import"]))?;
                        command(helper, fetch)
                    }
                    _ => command(&group[0], fetch),
                };
                step(&format!("{name}: {} fetch", TOOLS[tool]), &mut prefetch)?;
                let commands: Vec<Command> = group.iter().map(|tree| command(tree, build)).collect();
                let (cost, outputs) = clients(&commands)?;
                let starts = outputs.iter().map(|(_, text)| compiled(text)).sum();
                let failure = (outputs.iter())
                    .find(|(status, _)| *status != Status::Exited(0))
                    .map(|(status, text)| format!("{}: {}", status.ended(None), run::tail(text)));
                costs[tool] = Some((cost, starts, failure));
                trial.keep = false;
            }
            Ok(())
        })?;
        let ours = TOOLS.len() - 1;
        let built = |tool: usize| costs[tool].as_ref().filter(|(_, _, failure)| failure.is_none());
        let miss: Vec<&str> = (0..ours)
            .filter(|&tool| match (built(tool), built(ours)) {
                (Some((theirs, ..)), Some((sr, ..))) => sr.wall > theirs.wall,
                (Some(_), None) => true,
                _ => false,
            })
            .map(|tool| TOOLS[tool])
            .collect();
        let mut w = Writer::new();
        w.object_start();
        for (key, value) in [
            ("crate", name.as_str()),
            ("version", version),
            ("published", published),
            ("revision", &revision),
        ] {
            w.key(key);
            w.string(value);
        }
        w.key("worktrees");
        w.u64(TREES as u64);
        w.key("order");
        w.strings(&order.iter().map(|&tool| TOOLS[tool].to_owned()).collect::<Vec<_>>());
        w.key("misses");
        w.strings(&miss.iter().map(|&tool| tool.to_owned()).collect::<Vec<_>>());
        for (tool, cost) in TOOLS.iter().zip(&costs) {
            w.key(tool);
            w.object_start();
            if let Some((cost, starts, failure)) = cost {
                cost.write_fields(&mut w);
                w.key("compiler_starts");
                w.u64(*starts);
                w.key("device_written_bytes");
                match cost.device_written {
                    Some(bytes) => w.u64(bytes),
                    None => w.null(),
                }
                w.key("failure");
                match failure {
                    Some(failure) => w.string(failure),
                    None => w.null(),
                }
            }
            w.object_end();
        }
        w.object_end();
        let mut file = (fs::OpenOptions::new().create(true).append(true))
            .open(&path)
            .map_err(named(&path))?;
        writeln!(file, "{}", w.finish()).map_err(named(&path))?;
        let walls: Vec<String> = (TOOLS.iter().zip(&costs))
            .map(|(tool, cost)| match cost {
                Some((cost, starts, None)) => format!("{tool} {:.3} s, {starts} starts", cost.wall),
                Some((_, _, Some(_))) => format!("{tool} failed"),
                None => format!("{tool} absent"),
            })
            .collect();
        println!(
            "study {}/{}: {name} {version}: {}{}",
            number + 1,
            crates.len(),
            walls.join(", "),
            if miss.is_empty() {
                String::new()
            } else {
                format!(", miss against {miss:?}")
            }
        );
        for (tool, cost) in costs.iter().enumerate() {
            if let Some((cost, _, None)) = cost {
                totals[tool].0 += cost.wall;
                totals[tool].1 += cost.cpu.unwrap_or_default();
            }
        }
        if !miss.is_empty() {
            misses.push(format!("{name} {version} against {}", miss.join(", ")));
        }
    }
    for (tool, (wall, cpu)) in TOOLS.iter().zip(totals) {
        println!(
            "summary: {tool}: {wall:.1} s wall, {cpu:.1} s CPU over {} crates",
            crates.len()
        );
    }
    println!("summary: {} misses: {misses:?}", misses.len());
    println!("records: {}", path.display());
    Ok(())
}
