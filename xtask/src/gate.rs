//! `cargo xtask gate` checks the workspace and stops at the first failed step.
//! By default, it applies formatting, Clippy fixes, and Cargo export changes. CI uses `--check` to report differences.
//! CI gives each part of the gate to its own job. The full gate runs each part and records the commit that passed.
//! Every lane replays the committed fuzz corpus. A positive `SUBROSA_FUZZ_RUNS` adds live fuzzing on Unix.
//! Use `cargo xtask fix` and `cargo xtask test` to check selected packages.

use std::{fs, time::Instant};

use crate::{
    fuzz::{self, Budget},
    manifest,
    run::{REGISTRY, Sr, WORKSPACES, cargo, commit, reported_step, root, step, user_git},
    test_only, toolchain,
};

/// The native locks of the main workspace. Only `cargo xtask update` changes them, as it changes each `Cargo.lock`.
const NATIVE_LOCKS: &[&str] = &["subrosa.lock", "subrosa.fuzz.lock"];

/// Default number of live fuzz executions per target.
const FUZZ_RUNS: u64 = 0;

/// The last commit that passed the full gate in a checkout of this repository. `cargo xtask release` reads it.
pub(crate) const PASSED: &str = "refs/gate";

/// The parts of the gate. `unit` and `integration` are two halves of the tests that take the same time.
const PARTS: [&str; 4] = ["lint", "replay", "unit", "integration"];

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (fix, args) = match args {
        [flag, rest @ ..] if flag == "--check" => (false, rest),
        rest => (true, rest),
    };
    let part = match args {
        [] => None,
        [part] if PARTS.contains(&part.as_str()) => Some(part.as_str()),
        _ => return Err(format!("usage: cargo xtask gate [--check] [{}]", PARTS.join(" | "))),
    };
    let runs = |name| part.is_none_or(|part| part == name);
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
    let checked = commit()?;
    toolchain::check()?;
    fuzz::check()?;
    manifest::inherited_lints()?;
    let locks = lockfiles()?;

    if runs("lint") {
        source(fix)?;
    }
    // A fix can change the source of `sr`.
    let sr = fuzz::sr()?;
    if runs("lint") {
        export(&sr, fix)?;
        documents()?;
        dependencies()?;
    }
    // Both test runs share compiled units. Line tables keep file and line information for failures.
    let tests = [
        "test",
        "--locked",
        "--profile",
        "replay",
        "--features",
        "subrosa/toolchain",
    ];
    if runs("replay") {
        reported_step("corpus replay", sr.command(&tests).arg("kind:fuzz"))?;
        test(&["--manifest-path", REGISTRY])?;
    }
    if runs("unit") || runs("integration") {
        // One selector is the complement of the other, so each test runs in exactly one part.
        let half = part.map(|part| if part == "unit" { "kind:lib" } else { "!kind:lib" });
        // The imported Nextest settings supply test deadlines and the machine lease.
        // CI collects the JUnit report at the Nextest path after a failure.
        let report = ["--junit", "target/nextest/ci/junit.xml"];
        reported_step(part.unwrap_or("test"), sr.command(&tests).args(half).args(report))?;
    }
    // The fuzz targets require the Unix sanitizer toolchain.
    if runs("replay") && cfg!(unix) && fuzz_runs > 0 {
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
    if let (None, Some(id)) = (part, checked)
        && commit()?.as_ref() == Some(&id)
    {
        user_git(&["update-ref", PASSED, &id])?;
    }
    eprintln!("gate passed in {:.0}s", started.elapsed().as_secs_f64());
    Ok(())
}

/// Formatting and Clippy for each workspace, with the feature sets that ship.
fn source(fix: bool) -> Result<(), String> {
    lint(fix, &["--workspace", "--features", "subrosa/toolchain"])?;
    // Each release archive builds the editor preview with no other native tool.
    clippy(
        fix,
        "clippy (release features)",
        &["-p", "subrosa", "--features", "subrosa/editor"],
    )?;
    for manifest in &WORKSPACES[1..] {
        // The fuzz targets require the Unix sanitizer toolchain.
        if manifest.starts_with("fuzz/") && !cfg!(unix) {
            continue;
        }
        clippy(
            fix,
            &format!("clippy {manifest}"),
            &["--manifest-path", manifest, "--", "-D", "warnings"],
        )?;
    }
    Ok(())
}

/// The public and the private documentation, with each warning as an error.
fn documents() -> Result<(), String> {
    for (name, private) in [("doc", None), ("doc (private items)", Some("--document-private-items"))] {
        step(
            name,
            cargo(&["doc", "--workspace", "--no-deps", "--locked", "--quiet"])
                .args(private)
                .env("RUSTDOCFLAGS", "-D warnings"),
        )?;
    }
    Ok(())
}

/// The advisories, licenses, bans and sources of each workspace.
fn dependencies() -> Result<(), String> {
    for manifest in WORKSPACES {
        let mut deny = cargo(&["deny", "--manifest-path", manifest, "--workspace", "--locked", "check"]);
        // The wrappers of `bans.deny` admit what the build of libFuzzer takes, and only the fuzz workspace builds it.
        // The graph of each other workspace holds no wrapper, so only the fuzz workspace checks that each one is used.
        if !manifest.starts_with("fuzz/") {
            deny.args(["--allow", "unused-wrapper"]);
        }
        step(&format!("deny {manifest}"), deny.arg("all"))?;
    }
    Ok(())
}

/// Only package pairs have the same meaning for the formatter and Clippy.
/// The gate and all other scopes format every workspace. Each run checks the public items of the library.
pub(crate) fn lint(fix: bool, scope: &[impl AsRef<std::ffi::OsStr>]) -> Result<(), String> {
    if fix
        && !scope.is_empty()
        && scope
            .chunks(2)
            .all(|pair| matches!(pair, [flag, _] if flag.as_ref() == "-p" || flag.as_ref() == "--package"))
    {
        step("fmt", cargo(&["fmt"]).args(scope))?;
    } else {
        for manifest in WORKSPACES {
            let mut command = cargo(&["fmt", "--all", "--manifest-path", manifest]);
            if !fix {
                command.arg("--check");
            }
            step(&format!("fmt {manifest}"), &mut command)?;
        }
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
