//! `cargo xtask gate [--check]`: the full gate, in order. It stops at the first failure.
//! `cargo xtask fix` and `cargo xtask test` are the daily loop over a selected scope.
//!
//! The gate first writes each fix: the formatting, the fixes of Clippy, and the Cargo files of `sr export`. CI passes
//! `--check`, which writes nothing and fails on each difference. The gate runs in a known environment
//! (`run::qualified`). It checks the pinned toolchain and the tools. Cargo builds `sr`, which runs the tests and
//! doctests of this repository (`sr test`). cargo-deny checks each workspace. The gate fails if a lockfile changed, or
//! if a Cargo file that git tracks is not the export of the native files.
//!
//! Live fuzzing needs libFuzzer and AddressSanitizer. Thus it runs on Unix
//! hosts, with the executions of `SUBROSA_FUZZ_RUNS` and a fixed seed. Each
//! lane replays the committed corpus with the `replay` profile.

use std::{fs, time::Instant};

use crate::{
    fuzz::{self, Budget},
    manifest,
    run::{Sr, WORKSPACES, cargo, reported_step, root, step},
    test_only, toolchain,
};

/// The native locks of the main workspace. Only `cargo xtask update` changes them, as it changes each `Cargo.lock`.
const NATIVE_LOCKS: &[&str] = &["subrosa.lock", "subrosa.fuzz.lock"];

/// Executions per target when `SUBROSA_FUZZ_RUNS` is unset: none. No long gate
/// runs before the readiness campaign of v0.1 (owner, 2026-11-09). The campaign sets `SUBROSA_FUZZ_RUNS=20000`, and
/// runs `cargo xtask fuzz --all --runs push` for the counts of `fuzz::PUSH`.
const FUZZ_RUNS: u64 = 0;

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let (fix, args) = match args {
        [flag, rest @ ..] if flag == "--check" => (false, rest),
        rest => (true, rest),
    };
    if !args.is_empty() {
        return Err("usage: cargo xtask gate [--check]".to_owned());
    }
    // A set variable must give a number, so a typo does not fuzz with the default. The gate checks both before its
    // first step.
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
    // libFuzzer and AddressSanitizer need a Unix host. Such a host lints the fuzz workspace also when it does not
    // fuzz. `SUBROSA_FUZZ_RUNS=0` skips live fuzzing. Each lane still replays the corpus.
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
    // The `[test]` of `subrosa.toml` is the import of `.config/nextest.toml`: the deadline of each test and the group
    // `machine-lease`. With no `--fail-fast`, `sr test` runs each test, as the profile `ci` does. The report keeps the
    // path of Nextest, which CI keeps when a lane fails.
    reported_step(
        "test",
        sr.command(&tests).args(["--junit", "target/nextest/ci/junit.xml"]),
    )?;
    step(
        "doc",
        cargo(&["doc", "--workspace", "--no-deps", "--locked", "--quiet"]).env("RUSTDOCFLAGS", "-D warnings"),
    )?;
    // Each contributor reads the internal docs. Check them as the public ones.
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
pub(crate) fn lint(fix: bool, scope: &[&str]) -> Result<(), String> {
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

/// Clippy over `scope`. With `fix`, a failed check runs the fixes of Clippy, then checks again. The fix pass runs only
/// after a failure, because it shares no build fingerprint with a check and so costs a full check. It exits 0 when a
/// lint that it cannot fix remains, so the second check decides.
fn clippy(fix: bool, name: &str, scope: &[&str]) -> Result<(), String> {
    let check = || {
        step(
            name,
            cargo(&["clippy", "--all-targets", "--locked", "--quiet"]).args(scope),
        )
    };
    if !fix {
        return check();
    }
    // The failed check printed its diagnostics. The fix pass and the second check decide the result.
    if check().is_ok() {
        return Ok(());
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
pub(crate) fn test(args: &[&str]) -> Result<(), String> {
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
