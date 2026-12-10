//! Paired checks of cached tests, verified tests, and five concurrent worktrees on pinned projects.

use super::{
    Cost, Json, ProcessSpec, Status, Summary, Turns, bench, cargo_binary, measured, named, scratch, spec, sr_command,
    sr_toolchain,
};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// The cases and outcomes of one test command. A case in a different harness has a different identity.
type Cases = BTreeMap<[String; 4], String>;

struct Arm<'a> {
    sr: &'a Path,
    trees: &'a [PathBuf],
    store: PathBuf,
    admission: PathBuf,
    compiler: &'a [String],
}

/// These packages use the recorded Zed and uv test commands. The other suites exercise native Rust libraries.
pub(super) fn project(name: &str, runs: usize, binaries: [&Path; 2], summary: &mut Summary) -> Result<(), String> {
    let (packages, filter, source) = match name {
        "zed" => (
            ["rope", "rope", "collections", "streaming_diff", "text"],
            None,
            "crates/rope/src/rope.rs",
        ),
        "uv" => (["uv-pep440"; 5], None, "crates/uv-pep440/src/lib.rs"),
        "ripgrep" => (["grep-matcher"; 5], None, "crates/matcher/src/lib.rs"),
        "tokio" => (
            ["tokio-stream"; 5],
            Some("crate:stream_collect"),
            "tokio-stream/src/lib.rs",
        ),
        "semver" => (["semver"; 5], Some("crate:test_version_req"), "src/lib.rs"),
        _ => return Err(format!("lab fresh-tests has no pinned suite for {name}")),
    };
    let dir = bench::checkout(name)?;
    let channel = bench::project_toolchain(&dir)?;
    let cargo = cargo_binary(&channel)?;
    // A native check runs Clippy when the workspace enables its lints. The project can also require target libraries.
    let (mut components, targets) = crate::run::toolchain_in(&dir)?
        .map(|pin| (pin.components, pin.targets))
        .unwrap_or_default();
    if !components.iter().any(|name| name == "clippy") {
        components.push("clippy".to_owned());
    }
    for (kind, names) in [("component", components), ("target", targets)] {
        if !names.is_empty() {
            let mut command = std::process::Command::new("rustup");
            command.args([kind, "add", "--toolchain", &channel]).args(names);
            crate::run::step(&format!("{name}: prepare {kind} for {channel}"), &mut command)?;
        }
    }
    let compiler = sr_toolchain(&cargo, &channel);
    let rev = bench::CORPUS
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("{name} has no revision"))?
        .rev;
    println!("{name} {rev}, {channel}, packages {packages:?}, test filter {filter:?}");
    summary.version("cargo", &cargo)?;
    let mut work = scratch("fresh")?;
    bench::trial_worktrees(&dir, 10, true, |trees| {
        let [base, candidate] = std::array::from_fn(|i| Arm {
            sr: binaries[i],
            trees: &trees[5 * i..5 * i + 5],
            store: work.join(format!("s{i}")),
            admission: work.join(format!("a{i}")),
            compiler: &compiler,
        });
        let seed = base.run(&packages, filter, Mode::Seed, None)?.1;
        candidate.run(&packages, filter, Mode::Seed, Some(&seed))?;
        println!(
            "{name}: verified the same {} named case outcomes in both seeds",
            seed.len()
        );
        for mode in [Mode::Cached, Mode::Verify, Mode::Mixed] {
            let mut turns = Turns::of("base");
            for turn in 0..runs {
                if mode == Mode::Mixed {
                    // One build and one check see the same edit. Each turn produces a new input in both arms.
                    for arm in [&base, &candidate] {
                        for tree in &arm.trees[..2] {
                            let path = tree.join(source);
                            let mut file = OpenOptions::new().append(true).open(&path).map_err(named(&path))?;
                            writeln!(file, "\nconst _: usize = {turn};").map_err(named(&path))?;
                        }
                    }
                }
                turns.turn(
                    turn,
                    || base.run(&packages, filter, mode, Some(&seed)).map(|r| r.0),
                    || candidate.run(&packages, filter, mode, Some(&seed)).map(|r| r.0),
                )?;
            }
            summary.publish(
                &turns,
                format!("{name} {rev} {} ({}, {} cases)", mode.label(), packages[2], seed.len()),
            );
        }
        for arm in [&base, &candidate] {
            crate::scratch::end_services(&arm.admission).map_err(named(&arm.admission))?;
        }
        Ok(())
    })?;
    work.keep = false;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Seed,
    Cached,
    Verify,
    Mixed,
}

impl Mode {
    const fn label(self) -> &'static str {
        match self {
            Self::Seed => "warm the five worktrees",
            Self::Cached => "unchanged tests",
            Self::Verify => "verify saved tests",
            Self::Mixed => "five worktrees, two builds, two checks, one test verification",
        }
    }
}

impl Arm<'_> {
    fn run(
        &self,
        packages: &[&str; 5],
        filter: Option<&str>,
        mode: Mode,
        expected: Option<&Cases>,
    ) -> Result<(Cost, Cases), String> {
        if mode == Mode::Mixed {
            // Start the private service inside the measured workload. Preserve its learned memory estimates on disk.
            crate::scratch::end_services(&self.admission).map_err(named(&self.admission))?;
        }
        let mut specs = Vec::new();
        for (i, verb) in ["build", "check", "test", "build", "check"].into_iter().enumerate() {
            if verb != "test" && matches!(mode, Mode::Cached | Mode::Verify) {
                continue;
            }
            let args = ["--format", "json", verb, "--locked", "-p", packages[i]];
            let mut cmd = sr_command(self.sr, &self.trees[i], (&self.store, self.compiler), &args);
            cmd.env("SUBROSA_ADMISSION", &self.admission);
            cmd.env_remove("SUBROSA_JOBS").env_remove("CARGO_BUILD_JOBS");
            if matches!(mode, Mode::Cached | Mode::Verify) {
                cmd.args(["-j", "1"]);
            }
            if mode != Mode::Seed {
                cmd.arg("--offline");
            }
            if verb == "test" {
                cmd.args(filter);
                if matches!(mode, Mode::Verify | Mode::Mixed) {
                    cmd.arg("--verify-reuse");
                }
            }
            specs.push(ProcessSpec {
                stdout: true,
                deadline: Some(Duration::from_secs(if mode == Mode::Seed { 900 } else { 240 })),
                ..spec(&cmd)
            });
        }
        let (cost, results) = measured(&specs, true)?;
        let mut suite = None;
        for (spec, result) in specs.iter().zip(results) {
            if result.status != Status::Exited(0) {
                for capture in [&result.stdout, &result.stderr] {
                    let mut reader = capture.reader().map_err(named(self.sr))?;
                    io::copy(&mut reader, &mut io::stderr().lock()).map_err(named(self.sr))?;
                }
                return Err(format!(
                    "{} {:?}: {}",
                    self.sr.display(),
                    spec.args,
                    result.status.ended(spec.deadline)
                ));
            }
            if spec.args.iter().any(|arg| arg == "test") {
                let reader = result.stdout.reader().map_err(named(self.sr))?;
                suite = Some(cases(BufReader::new(reader), mode)?);
            }
        }
        let suite = suite.ok_or("the workload had no test command")?;
        if expected.is_some_and(|expected| expected != &suite) {
            return Err(format!("the test outcomes changed in {}: {suite:?}", mode.label()));
        }
        Ok((cost, suite))
    }
}

/// Check named outcomes and the verification receipt before accepting any timing.
fn cases(output: impl BufRead, mode: Mode) -> Result<Cases, String> {
    let mut cases = Cases::new();
    let mut reused = 0;
    let mut summary = None;
    for line in output.lines() {
        let event = Json::parse(&line.map_err(|e| e.to_string())?)?;
        match event.get("type").text() {
            "case" => {
                let key = ["package", "crate", "kind", "name"].map(|key| event.get(key).text().to_owned());
                let outcome = event.get("outcome").text();
                if key.iter().any(String::is_empty)
                    || outcome.is_empty()
                    || cases.insert(key, outcome.to_owned()).is_some()
                {
                    return Err("a test case has a missing or duplicate identity or outcome".to_owned());
                }
                reused += usize::from(!event.get("reused").is_null());
            }
            "tests" => {
                if summary
                    .replace((event.get("verified").number(), event.get("differed").number()))
                    .is_some()
                {
                    return Err("the command returned two test summaries".to_owned());
                }
            }
            _ => {}
        }
    }
    let (verified, differed) = summary.ok_or("the command returned no test summary")?;
    if differed != 0
        || !cases.values().any(|outcome| outcome == "passed")
        || matches!(mode, Mode::Verify | Mode::Mixed) && !(1..u64::MAX).contains(&verified)
        || mode == Mode::Cached && reused == 0
    {
        return Err(format!(
            "{}: {} cases, {reused} reused, {verified} verified, {differed} differences",
            mode.label(),
            cases.len()
        ));
    }
    println!(
        "{}: {} cases, {reused} reused, {verified} verified",
        mode.label(),
        cases.len()
    );
    Ok(cases)
}
