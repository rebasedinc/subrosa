//! `cargo xtask lab study [--count N]`: the trial study of top crates, after the 100-project, 12-worktree study of
//! Mitts. It takes the `N` crates ([`COUNT`] by default) of the compatibility list that built as under Cargo in the
//! least time (`benchmarks/compatibility/results.jsonl`), at the versions and the lock time of that list. For each
//! crate, Cargo, Mitts, and subrosa each build [`TREES`] fresh worktrees of one commit at once, cold. Each tool fetches
//! the dependencies into its own empty state outside the measure, then builds offline. subrosa runs as a trial, with no
//! import, as a new user meets it first. Mitts shares the units of the workspace across worktrees, as subrosa does.
//!
//! Each crate gives the wall time, the CPU time, the reported compiler units, the bytes written, and the peak memory of each
//! tool. A miss is a crate where subrosa took more wall time than another tool, or failed where that tool built. The
//! order of the tools rotates from crate to crate. Each run appends one line for each crate to
//! `benchmarks/raw/<host>/study.jsonl`, and prints the misses and the totals.

use std::{collections::BTreeSet, fs, io::Write as _, path::Path, process::Command};

use subrosa::{
    format::json::Writer,
    sys::process::{self, Status},
};

use super::{
    Cost, Json, Summary, bench, cargo_binary, cargo_command, clients, named, read, remove_tree, revision, root,
    scratch, sr_command, sr_toolchain, step,
};
use crate::{compat, run};

/// The crates of a study with no `--count`, as in the study of Mitts.
pub(super) const COUNT: usize = 100;

/// The worktrees of each tool for each crate, as in the study of Mitts.
const TREES: usize = 12;

const TOOLS: [&str; 3] = ["cargo", "mitts", "subrosa"];

struct Sample {
    cost: Cost,
    device_written: Option<u64>,
    units: Result<u64, String>,
    writes: Option<(u64, u64)>,
}

/// Linux charges writes and cancellations to the process and its waited-for children before device writeback.
fn process_writes() -> Option<(u64, u64)> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let fields = fs::read_to_string("/proc/self/io").ok()?;
    let field = |name: &str| {
        fields
            .lines()
            .find_map(|line| line.strip_prefix(name))?
            .trim()
            .parse::<u64>()
            .ok()
    };
    Some((field("write_bytes:")?, field("cancelled_write_bytes:")?))
}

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
        let mut costs = TOOLS.map(|_| None);
        // One more worktree, after those of the tools, where subrosa imports the crate to fetch its sources.
        bench::trial_worktrees(&project, TREES * TOOLS.len() + 1, true, |trees| {
            for &tool in &order {
                let group = &trees[TREES * tool..TREES * (tool + 1)];
                let mut trial = scratch(&format!("study-{}", TOOLS[tool]))?;
                let at: &Path = &trial;
                let command = |tree: &Path, args: &[&str]| -> Command {
                    match TOOLS[tool] {
                        "subrosa" => {
                            let mut command = sr_command(&sr, tree, (&at.join("store"), &compiler), args);
                            // The import reads rustup's selection when it resolves the lock for the fetch.
                            command.env("RUSTUP_TOOLCHAIN", &toolchain);
                            command
                        }
                        "mitts" => {
                            let mut command = cargo_command(&mitts, &toolchain, tree, &at.join("home"), args);
                            command
                                .env("MITTS_CACHE_DIR", at.join("cache/mitts"))
                                .env("MITTS_LOG_COMPILE", "1")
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
                } else if TOOLS[tool] == "cargo" {
                    (
                        &["fetch", "--locked"],
                        &["build", "--locked", "--offline", "--message-format=json"],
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
                let device = super::Writes::start(&group[0]);
                let before = process_writes();
                let (cost, outputs) = clients(&commands)?;
                let device_written = device.and_then(super::Writes::bytes);
                let writes = before
                    .zip(process_writes())
                    .and_then(|((wb, cb), (wa, ca))| Some((wa.checked_sub(wb)?, ca.checked_sub(cb)?)));
                let records = || {
                    outputs
                        .iter()
                        .flat_map(|(_, text)| text.lines())
                        .filter_map(|line| Json::parse(line).ok())
                };
                let starts =
                    if let Some((status, text)) = outputs.iter().find(|(status, _)| *status != Status::Exited(0)) {
                        Err(format!("{}: {}", status.ended(None), run::tail(text)))
                    } else {
                        Ok(match TOOLS[tool] {
                            "cargo" => records()
                                .filter(|row| {
                                    row.get("reason").text() == "compiler-artifact"
                                        && matches!(row.get("fresh"), Json::Bool(false))
                                })
                                .count() as u64,
                            "subrosa" => {
                                // The trials build the same plan. Classify their starts after the timed builds finish.
                                let plan = run::output(&mut command(
                                    &group[0],
                                    &["--format", "json", "--offline", "build", "--locked", "--plan"],
                                ))?;
                                let mut compiles = BTreeSet::new();
                                for line in plan.lines() {
                                    let action = Json::parse(line)?;
                                    if action.get("type").text() == "action"
                                        && matches!(action.get("run"), Json::Bool(false))
                                    {
                                        compiles.insert(action.get("index").number());
                                    }
                                }
                                records()
                                    .filter(|row| {
                                        row.get("type").text() == "event"
                                            && row.get("event").text() == "start"
                                            && compiles.contains(&row.get("action").number())
                                    })
                                    .count() as u64
                            }
                            // Mitts compiles a missed build script before it counts the package's compiler invocation.
                            _ => outputs
                                .iter()
                                .flat_map(|(_, text)| text.lines())
                                .filter(|line| {
                                    line.starts_with("[mitts::compile] package=")
                                        || line.starts_with("[mitts::build_script] miss ")
                                })
                                .count() as u64,
                        })
                    };
                costs[tool] = Some(Sample {
                    cost,
                    device_written,
                    units: starts,
                    writes,
                });
                trial.keep = false;
            }
            Ok(())
        })?;
        let ours = TOOLS.len() - 1;
        let built = |tool: usize| costs[tool].as_ref().filter(|sample| sample.units.is_ok());
        let miss: Vec<&str> = (0..ours)
            .filter(|&tool| match (built(tool), built(ours)) {
                (Some(theirs), Some(sr)) => sr.cost.wall > theirs.cost.wall,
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
            if let Some(Sample {
                cost,
                device_written,
                units: starts,
                writes,
            }) = cost
            {
                cost.write_fields(&mut w);
                w.key("compiler_starts");
                match starts {
                    Ok(units) => w.u64(*units),
                    Err(_) => w.null(),
                }
                w.key("device_written_bytes");
                match *device_written {
                    Some(bytes) => w.u64(bytes),
                    None => w.null(),
                }
                for (key, bytes) in [
                    ("process_write_bytes", writes.map(|w| w.0)),
                    ("cancelled_write_bytes", writes.map(|w| w.1)),
                ] {
                    w.key(key);
                    match bytes {
                        Some(bytes) => w.u64(bytes),
                        None => w.null(),
                    }
                }
                w.key("failure");
                match starts {
                    Err(failure) => w.string(failure),
                    Ok(_) => w.null(),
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
                Some(Sample {
                    cost,
                    units: Ok(starts),
                    ..
                }) => format!("{tool} {:.3} s, {starts} compiler units", cost.wall),
                Some(Sample { units: Err(_), .. }) => format!("{tool} failed"),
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
            if let Some(Sample { cost, units: Ok(_), .. }) = cost {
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
