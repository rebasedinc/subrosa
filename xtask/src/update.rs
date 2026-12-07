//! `cargo xtask update [--check | --workspace]`: the only command that changes lockfiles.
//!
//! `sr update` takes the newest versions that the native manifests of the main workspace allow, and `sr export` writes
//! its Cargo files from them. `cargo update` updates the `Cargo.lock` of each standalone Cargo workspace to the newest
//! versions that its manifest allows. `--check` reports whether a standalone lockfile would change. The native
//! `sr update` command has no such check. `--workspace` keeps compatible locked dependencies after a manifest edit.
//! Review the lockfile diff, then run `cargo xtask gate`.

use crate::{
    fuzz,
    run::{cargo, git, manifests, output, root, step},
};

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    match args {
        [] => update("update", &[]),
        [flag] if flag == "--workspace" => update("lock", &["--workspace"]),
        [flag] if flag == "--check" => check(),
        _ => Err("usage: cargo xtask update [--check | --workspace]".to_owned()),
    }
}

/// Fails if the lockfile of a standalone workspace is behind its manifest, writing nothing.
fn check() -> Result<(), String> {
    eprintln!("── Cargo.toml: `sr update` updates the main workspace, with no check. Run `cargo xtask update`.");
    let mut stale = Vec::new();
    for manifest in manifests().skip(1) {
        let changes = stale_count(manifest)?;
        eprintln!("── {manifest}: {changes} package(s) would change");
        if changes > 0 {
            stale.push(manifest);
        }
    }
    if stale.is_empty() {
        Ok(())
    } else {
        Err(format!("lockfiles are behind their manifests: {}", stale.join(", ")))
    }
}

/// Updates the native locks and the export of the main workspace, and the lockfile of each standalone workspace. Then
/// shows what changed. The export reads the trees of the store for its SR3015 lines, so `sr fetch` comes first.
fn update(native: &str, cargo_args: &[&str]) -> Result<(), String> {
    let sr = fuzz::sr()?;
    for words in [&[native][..], &["fetch"], &["export"]] {
        step(&format!("sr {}", words[0]), &mut sr.command(words))?;
    }
    for manifest in manifests().skip(1) {
        step(
            &format!("update {manifest}"),
            cargo(&["update", "--manifest-path", manifest]).args(cargo_args),
        )?;
    }
    // The paths are those of the root, from each directory that runs the task.
    let diff = output(git(root()).args(["diff", "--stat", "--", "*Cargo.lock", "subrosa*.lock"]))?;
    eprintln!("{}", if diff.is_empty() { "no lockfile changed" } else { &diff });
    Ok(())
}

/// How many packages `cargo update` would change in `manifest`'s lockfile.
fn stale_count(manifest: &str) -> Result<u64, String> {
    // Cargo reports the plan on stderr.
    let mut command = cargo(&["update", "--dry-run", "--manifest-path", manifest]);
    let report = command.output().map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&report.stderr);
    text.lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("Locking ")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .ok_or_else(|| format!("{manifest}: could not read `cargo update --dry-run` output:\n{text}"))
}
