//! The hd-lang regression used the default workspace members in a Cargo checkout, with two jobs.
//! A command edit changes the diagnostic. A syntax edit then changes the generated HTML.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use super::{
    BUILD, ProcessSpec, Status, Summary, Turns, bench, cargo_binary, cargo_command, check_tree, completed, named, ran,
    read, scratch, spec, sr_command, sr_toolchain, step, timed, write,
};

pub(super) fn run(sr: &Path, summary: &mut Summary) -> Result<(), String> {
    let project = bench::checkout("hd-lang")?;
    let channel = bench::project_toolchain(&project)?;
    let cargo = cargo_binary(&channel)?;
    bench::prepare_components("hd-lang", &project, &channel, false)?;
    summary.version("cargo", &cargo)?;
    let compiler = sr_toolchain(&cargo, &channel);
    let mut work = scratch("hd-lang")?;
    bench::with_trees(&project, 2, bench::Checkout::Worktree, |trees| {
        let [stock, trial] = trees else {
            return Err("hd-lang requires two worktrees".to_owned());
        };
        let home = work.join("home");
        let store = work.join("store");
        let mut args = vec!["build", "--locked", "-j", "2"];
        // The Windows process implementation uses tokio::fs without enabling the feature at this revision.
        if cfg!(windows) {
            args.extend(["--features", "tokio/fs"]);
        }
        let mut base = cargo_command(&cargo, &channel, stock, &home, &args);
        let mut candidate = sr_command(sr, trial, (&store, &compiler), &["--set", "dist="]);
        candidate.args(&args);
        step("hd-lang Cargo seed", &mut base)?;
        step("hd-lang Subrosa seed", &mut candidate)?;
        base.arg("--offline");
        candidate.arg("--offline");
        let scope = format!("hd-lang {}", args.join(" "));
        let executable = Path::new("debug").join(format!("hd{}", std::env::consts::EXE_SUFFIX));
        let stock_bin = stock.join("target").join(&executable);
        // A Windows build also produces hd.pdb. Resolve the executable once, outside both timers.
        let outputs = trial.join("target/.subrosa");
        let mut binaries = Vec::new();
        for entry in fs::read_dir(&outputs).map_err(named(&outputs))? {
            let path = entry.map_err(named(&outputs))?.path().join(&executable);
            if path.try_exists().map_err(named(&path))? {
                binaries.push(path);
            }
        }
        let [binary] = binaries.as_slice() else {
            return Err(format!("expected one hd executable, got {binaries:?}"));
        };
        let mut measure = |index, phase: &str, floor| {
            let mut pair = Turns::of("cargo");
            pair.turn(index, || timed(&base, BUILD), || timed(&candidate, BUILD))?;
            summary.gate(&pair, format!("{scope}, {phase}"), floor);
            Ok::<_, String>(())
        };
        measure(1, "warm no-op", 10)?;
        for (index, (kind, file, before, after)) in [
            (
                "leaf",
                "hd_command/src/lib.rs",
                "error: {message}",
                "error V: {message}",
            ),
            (
                "deep",
                "hd_syntax/src/highlight.rs",
                r#"Class::Keyword => "keyword","#,
                r#"Class::Keyword => "keyword-v","#,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            for tree in trees {
                let path = tree.join("crates").join(file);
                let text = read(&path)?;
                if text.matches(before).count() != 1 {
                    return Err(format!("expected one edit site in {}", path.display()));
                }
                write(path, text.replace(before, after))?;
            }
            measure(index, &format!("{kind} edit"), 1)?;
            for (label, tree, bin) in [("cargo", stock, &stock_bin), ("sr", trial, binary)] {
                verify(bin, tree, (kind == "deep").then(|| work.join(label)))?;
            }
        }
        // One clean build checks both edits. Its files and time belong only to validation.
        let clean = work.join("reference");
        step("hd-lang clean reference", base.env("CARGO_TARGET_DIR", &clean))?;
        let expected = work.join("docs");
        verify(&clean.join(executable), stock, Some(expected.clone()))?;
        for label in ["cargo", "sr"] {
            check_tree(&expected, &work.join(label)).map_err(named(label))?;
        }
        summary.retained(
            format!("{scope}, after both edits, including home"),
            "cargo",
            [
                &[stock.join("target"), home],
                &[trial.join("target"), store.with_added_extension("cargo-home"), store],
            ],
        )
    })?;
    work.keep = false;
    Ok(())
}

fn verify(bin: &Path, tree: &Path, docs: Option<PathBuf>) -> Result<(), String> {
    let limit = Duration::from_secs(30);
    let mut command = Command::new(bin);
    command.current_dir(tree).arg("fix");
    let (_, status, out, err) = completed(&ProcessSpec {
        deadline: Some(limit),
        stdout: true,
        ..spec(&command)
    })?;
    if status != Status::Exited(101)
        || !out.is_empty()
        || err.trim() != "error V: `fix` is no command of hd; `hd help` lists them"
    {
        return Err(format!(
            "unexpected hd diagnostic from {} ({status:?}) {out}{err}",
            bin.display()
        ));
    }
    if let Some(dir) = docs {
        fs::create_dir(&dir).map_err(named(&dir))?;
        let mut command = Command::new(bin);
        command
            .current_dir(tree.join("examples/package"))
            .args(["doc", "--out"])
            .arg(&dir);
        ran(&command, limit, false)?;
        let mut keywords = 0;
        for page in ["index.html", "models.html", "models/user.html"] {
            keywords += read(dir.join(page))?.matches("keyword-v").count();
        }
        if keywords != 18 {
            return Err(format!("{} did not render the edited syntax class", bin.display()));
        }
    }
    Ok(())
}
