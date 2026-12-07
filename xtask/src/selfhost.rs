//! `cargo xtask self-host`: subrosa formats, checks, builds, and tests this repository, beside Cargo on the same steps.
//!
//! Stage 0: Cargo builds `sr`. Stage 1: that `sr` runs `fmt --check`, `check`, `build`, and `test` on this
//! repository, with the pinned toolchain of rustup as a local toolchain, as the Cargo lane takes it. Then Cargo runs the
//! same four steps. Each step prints its wall time, which the benchmarks read (CI job `self-host`).

use std::path::PathBuf;

use crate::run::{Sr, cargo, root, step};

/// Runs both stages. `--store DIR` names the store of subrosa, else `target/self-host/store`.
pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let store = match args {
        [] => root().join("target/self-host/store"),
        [flag, dir] if flag == "--store" => PathBuf::from(dir),
        _ => return Err("usage: cargo xtask self-host [--store <dir>]".to_owned()),
    };
    let sr = Sr::build(
        "self-host: cargo builds subrosa",
        &root().join("target/self-host"),
        &store,
    )?;
    for words in [&["fmt", "--check"][..], &["check"], &["build"], &["test"]] {
        step(
            &format!("self-host: subrosa {}", words.join(" ")),
            &mut sr.command(words),
        )?;
    }
    for words in [
        &["fmt", "--all", "--check"][..],
        &["clippy", "--workspace", "--all-targets", "--locked"],
        &["build", "--workspace", "--locked"],
        &["test", "--workspace", "--locked"],
    ] {
        step(&format!("self-host: cargo {}", words.join(" ")), &mut cargo(words))?;
    }
    Ok(())
}
