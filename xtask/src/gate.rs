//! `cargo xtask gate` checks the workspace and stops at the first failed step.
//! By default, it applies formatting, Clippy fixes, and Cargo export changes. CI uses `--check` to report differences.
//! Every lane replays the committed fuzz corpus. A positive `SUBROSA_FUZZ_RUNS` adds live fuzzing on Unix.
//! Use `cargo xtask fix` and `cargo xtask test` to check selected packages.

use std::{fs, time::Instant};

use crate::{
    fuzz::{self, Budget},
    manifest,
    run::{REGISTRY, Sr, WORKSPACES, cargo, reported_step, root, step},
    test_only, toolchain,
};

/// The native locks of the main workspace. Only `cargo xtask update` changes them, as it changes each `Cargo.lock`.
const NATIVE_LOCKS: &[&str] = &["subrosa.lock", "subrosa.fuzz.lock"];

/// Default number of live fuzz executions per target.
const FUZZ_RUNS: u64 = 0;

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (fix, args) = match args {
        [flag, rest @ ..] if flag == "--check" => (false, rest),
        rest => (true, rest),
    };
    if !args.is_empty() {
        return Err("usage: cargo xtask gate [--check]".to_owned());
    }
    // Reject invalid budgets before the gate starts.
    let number = |name: &str, default: u64| {
        std::env::var_os(name).map_or(Ok(default), |value| fuzz::number(name, &value.to_string_lossy()))
    };
    let fuzz_runs =
        number("SUBROSA_FUZZ_RUNS", FUZZ_RUNS).map_err(|error| match std::env::var("SUBROSA_FUZZ_RUNS") {
            Ok(value) if value == "push" => {
                format!("{error}. `cargo xtask fuzz --all --runs push` runs the push counts")
            }
            _ => error,
        })?;
    let fuzz_seed = number("SUBROSA_FUZZ_SEED", fuzz::DEFAULT_SEED)?;
    let started = Instant::now();
    toolchain::check()?;
    fuzz::check()?;
    manifest::inherited_lints()?;
    let locks = lockfiles()?;

    lint(fix, &["--workspace"])?;
    // The fuzz targets require the Unix sanitizer toolchain.
    let fuzz_host = cfg!(unix);
    let fuzz_here = fuzz_host && fuzz_runs > 0;
    for manifest in &WORKSPACES[1..] {
        if manifest.starts_with("fuzz/") && !fuzz_host {
            continue;
        }
        clippy(
            fix,
            &format!("clippy {manifest}"),
            &["--manifest-path", manifest, "--", "-D", "warnings"],
        )?;
    }
    let sr = fuzz::sr()?;
    export(&sr, fix)?;
    // Both test runs share compiled units. Line tables keep file and line information for failures.
    let tests = ["test", "--locked", "--profile", "replay"];
    reported_step("corpus replay", sr.command(&tests).arg("kind:fuzz"))?;
    // The imported Nextest settings supply test deadlines and the machine lease.
    // CI collects the JUnit report at the Nextest path after a failure.
    reported_step(
        "test",
        sr.command(&tests).args(["--junit", "target/nextest/ci/junit.xml"]),
    )?;
    test(&["--manifest-path", REGISTRY])?;
    step(
        "doc",
        cargo(&["doc", "--workspace", "--no-deps", "--locked", "--quiet"]).env("RUSTDOCFLAGS", "-D warnings"),
    )?;
    step(
        "doc (private items)",
        cargo(&[
            "doc",
            "--workspace",
            "--no-deps",
            "--document-private-items",
            "--locked",
            "--quiet",
        ])
        .env("RUSTDOCFLAGS", "-D warnings"),
    )?;
    for manifest in WORKSPACES {
        let mut deny = cargo(&["deny", "--manifest-path", manifest, "--workspace", "--locked", "check"]);
        // The wrappers of `bans.deny` admit what the build of libFuzzer takes, and only the fuzz workspace builds it.
        // The graph of each other workspace holds no wrapper, so only the fuzz workspace checks that each one is used.
        if !manifest.starts_with("fuzz/") {
            deny.args(["--allow", "unused-wrapper"]);
        }
        step(&format!("deny {manifest}"), deny.arg("all"))?;
    }
    if fuzz_here {
        fuzz::fuzz(
            &sr,
            &fuzz::Options {
                targets: fuzz::targets()?,
                budget: Budget::Runs {
                    runs: fuzz::Runs::Each(fuzz_runs),
                    seed: fuzz_seed,
                },
            },
        )?;
    }

    eprintln!("── lockfiles unchanged");
    if lockfiles()? != locks {
        return Err(
            "a routine command changed a lockfile. Update dependencies only with `cargo xtask update`".to_owned(),
        );
    }
    eprintln!("gate passed in {:.0}s", started.elapsed().as_secs_f64());
    Ok(())
}

/// Formats each workspace, fails on a public item of the library that only tests name, then lints the selected Cargo
/// scope of the main workspace. With `fix`, each step that can fix writes its fixes first. Else each step only checks.
pub(crate) fn lint(fix: bool, scope: &[impl AsRef<std::ffi::OsStr>]) -> Result<(), String> {
    for manifest in WORKSPACES {
        let mut command = cargo(&["fmt", "--all", "--manifest-path", manifest]);
        if !fix {
            command.arg("--check");
        }
        step(&format!("fmt {manifest}"), &mut command)?;
    }
    test_only::check()?;
    clippy(fix, "clippy", scope)
}

/// Runs Clippy on `scope`. The fix pass uses a separate build fingerprint, so a clean check skips it.
/// A fix pass can succeed with unresolved lints. The final check reports them.
fn clippy(fix: bool, name: &str, scope: &[impl AsRef<std::ffi::OsStr>]) -> Result<(), String> {
    let check = || {
        step(
            name,
            cargo(&["clippy", "--all-targets", "--locked", "--quiet"]).args(scope),
        )
    };
    let result = check();
    if !fix || result.is_ok() {
        return result;
    }
    step(
        &format!("{name} --fix"),
        cargo(&[
            "clippy",
            "--fix",
            "--allow-dirty",
            "--allow-staged",
            "--all-targets",
            "--locked",
            "--quiet",
        ])
        .args(scope),
    )?;
    check()
}

/// `cargo xtask test`: Nextest for the selected scope, for focused runs. Required completion shells must exist.
pub(crate) fn test(args: &[impl AsRef<std::ffi::OsStr>]) -> Result<(), String> {
    step("test", cargo(&["nextest", "run", "--locked"]).args(args))
}

/// Explore every schedule in the admission model. A partial search cannot qualify the candidate.
pub(crate) fn explore() -> Result<(), String> {
    step(
        "Loom admission exploration",
        cargo(&[
            "nextest",
            "run",
            "--locked",
            "--target-dir",
            "target/loom",
            "-p",
            "subrosa",
            "--lib",
            "--no-tests",
            "fail",
            "-E",
            "test(~policy::tests::exploration::)",
        ])
        .env("RUSTFLAGS", "--cfg subrosa_loom")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("LOOM_MAX_DURATION")
        .env_remove("LOOM_MAX_PERMUTATIONS")
        .env_remove("LOOM_CHECKPOINT_FILE")
        .env_remove("LOOM_MAX_PREEMPTIONS"),
    )
}

/// `sr export --check`: each Cargo file of the main workspace that git tracks holds the export of the native files.
/// With `fix`, `sr export` writes them first. The gate runs in a checkout, so a check that does not apply
/// fails too. A failure runs the check again for people, which names each file that differs.
fn export(sr: &Sr, fix: bool) -> Result<(), String> {
    if fix {
        step("export", &mut sr.command(&["export"]))?;
    }
    eprintln!("── export check");
    let output = (sr.command(&["export", "--check", "--format", "json"]).output())
        .map_err(|error| format!("export: could not start sr: {error}"))?;
    let applies = (String::from_utf8_lossy(&output.stdout).lines())
        .any(|line| line.starts_with(r#"{"type":"export-check","applies":true"#));
    match (output.status.success(), applies) {
        (true, true) => Ok(()),
        (true, false) => {
            Err("export: git tracks no Cargo file of the export, so the gate runs in no checkout".to_owned())
        }
        (false, _) => {
            drop(sr.command(&["export", "--check"]).status());
            Err("export failed: run `sr export`, then commit each Cargo file".to_owned())
        }
    }
}

/// The bytes of each native lock and of the `Cargo.lock` of each workspace.
fn lockfiles() -> Result<Vec<Vec<u8>>, String> {
    let cargo = crate::run::manifests().map(|manifest| manifest.replace("Cargo.toml", "Cargo.lock"));
    (NATIVE_LOCKS.iter().map(|lock| (*lock).to_owned()).chain(cargo))
        .map(|lock| {
            let lock = root().join(lock);
            fs::read(&lock)
                .map_err(|error| format!("{}: {error} (each workspace commits its lockfile)", lock.display()))
        })
        .collect()
}
