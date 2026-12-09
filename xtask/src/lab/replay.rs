//! Build consecutive revisions in one worktree per tool. Keep both checkouts when a step fails.

use super::{
    BUILD, Base, FETCH, Summary, Turns, bench, cargo_command, imports, scratch, sr_command, sr_toolchain, timed,
};
use crate::run::{git, installed_cargo, named, output};
use std::{fs, path::Path};

pub(super) fn run(name: &str, runs: usize, sr: &Path, base: &Base, summary: &mut Summary) -> Result<(), String> {
    if !matches!(base, Base::Cargo | Base::Sr(_) | Base::Mbx(_) | Base::Mitts { .. }) {
        return Err("lab replay takes Cargo, Mr. Boxington, Mitts, or another sr".to_owned());
    }
    let project = bench::CORPUS
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("no corpus pin for {name}"))?;
    let dir = bench::checkout(name)?;
    let revisions = || output(git(&dir).args(["rev-list", "--first-parent", "--max-count=11", project.rev]));
    let mut history = revisions()?;
    if history.lines().count() < 11 {
        bench::git(&dir, &["fetch", "--quiet", "--depth=11", project.url, project.rev])?;
        history = revisions()?;
    }
    let commits: Vec<_> = history.lines().skip(1).collect();
    if commits.len() != 10 {
        return Err(format!(
            "{} has only {} first-parent predecessors",
            project.rev,
            commits.len()
        ));
    }
    let mut steps: Vec<_> = commits
        .into_iter()
        .rev()
        .map(|commit| (commit, Turns::of(base.name())))
        .collect();
    let mut total = Turns::of(base.name());
    let mut locks = scratch(&format!("replay-{name}-locks"))?;
    for turn in 0..runs {
        let mut trial = scratch(&format!("replay-{name}-{turn}"))?;
        bench::trial_worktrees(&dir, 2, true, |trees| {
            let [theirs, ours] = trees else {
                return Err("replay needs two worktrees".to_owned());
            };
            for (commit, times) in &mut steps {
                let commit = *commit;
                for tree in trees {
                    // Only these private worktrees lose generated manifests. Both tools keep their build outputs.
                    bench::git(tree, &["clean", "-dfqx", "-e", "target/"])?;
                    bench::git(tree, &["checkout", "--force", "--detach", "--quiet", commit])?;
                }
                let channel = bench::project_toolchain(ours)?;
                let cargo = installed_cargo(&channel).map_err(|error| format!("{name} replay {commit}: {error}"))?;
                if !summary.versions.contains_key("cargo") {
                    summary.version("cargo", &cargo)?;
                }
                let lock = theirs.join("Cargo.lock");
                if !lock.is_file() {
                    // The corpus lock supplies external versions. Cargo updates the workspace packages for this commit.
                    let saved = locks.join(commit);
                    if !saved.is_file() {
                        fs::copy(dir.join("Cargo.lock"), &lock).map_err(named(&lock))?;
                        timed(
                            &cargo_command(
                                &cargo,
                                &channel,
                                theirs,
                                &locks.join("home"),
                                &["update", "--workspace"],
                            ),
                            FETCH,
                        )?;
                        fs::copy(&lock, &saved).map_err(named(&lock))?;
                    }
                    for tree in trees {
                        fs::copy(&saved, tree.join("Cargo.lock")).map_err(named(&saved))?;
                    }
                }
                let digest = subrosa::digest::B3::of(&fs::read(&lock).map_err(named(&lock))?);
                println!("{name} replay {commit} Cargo.lock {digest}, toolchain {channel}");
                let compiler = sr_toolchain(&cargo, &channel);
                imports(name, (sr, base), trees, (&trial.join("import"), &compiler))?;
                let args = ["build", "--workspace", "--locked"];
                let (other, _) = base.command((&cargo, &channel, &compiler), (theirs, &trial), (&args, &args));
                let sr = sr_command(sr, ours, (&trial.join("store"), &compiler), &args);
                let (theirs, ours) = if turn.is_multiple_of(2) {
                    (timed(&other, BUILD), timed(&sr, BUILD))
                } else {
                    let ours = timed(&sr, BUILD);
                    (timed(&other, BUILD), ours)
                };
                match (theirs, ours) {
                    (Ok(theirs), Ok(ours)) => {
                        println!(
                            "{name} replay {commit} {} {:.3}s, sr {:.3}s",
                            base.name(),
                            theirs.wall,
                            ours.wall
                        );
                        times.push(theirs, ours);
                    }
                    (theirs, ours) => {
                        return Err(format!(
                            "{name} replay {commit}, {}: {theirs:?}, sr: {ours:?}",
                            base.name()
                        ));
                    }
                }
            }
            base.held(&trial)
        })?;
        trial.keep = false;
        let (theirs, ours) = steps
            .iter()
            .map(|(_, step)| (step.base[turn], step.sr[turn]))
            .reduce(|(base, sr), (next_base, next_sr)| (base.then(next_base), sr.then(next_sr)))
            .ok_or("empty replay")?;
        total.push(theirs, ours);
    }
    for (commit, times) in steps {
        summary.publish(&times, format!("{name} replay {commit}"));
    }
    summary.publish(&total, format!("{name} replay total"));
    locks.keep = false;
    Ok(())
}
