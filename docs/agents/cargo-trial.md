# Cargo workspace trial

Run the current Cargo workspace without writing native manifests into the source tree.

Require a trusted checkout with a current `Cargo.lock` and no `subrosa.toml`. Record the revision and Cargo baseline.
Use the same packages, features, targets and profiles. Run in order from the workspace root.

1. `sr --format json build --workspace --locked`
2. `sr --format json test --workspace --locked`

`sr --format json fmt --check` needs no trial. It [checks the format](fmt.md) and changes no file.
It can report `SR5018` in a workspace that passes `cargo fmt --check`. Before import, `sr ci` does not include this check.

Subrosa can fetch inputs and use the machine store. It writes under `.subrosa/` in the Cargo target directory.
The first setting wins. Check the shell for `CARGO_TARGET_DIR`, then `CARGO_BUILD_TARGET_DIR`. Next check `build.target-dir`.
The default is `target/`. When both files exist, Cargo uses `.cargo/config` and ignores `.cargo/config.toml`.

In Cargo `[env]`, these variables apply only to child processes. Subrosa reports each omitted entry at its source with `SR3002`.
Before import, check scripts that start Cargo. The native `[env]` reserves both names (`SR1005`).
Build scripts and tests can write elsewhere. Treat their output as data.

Read each JSON line on stdout. Keep stderr. Require exit 0 for both, no errors and empty `build.failed`.
Compare `artifact.path`, `crate`, `kind`, `target` and `profile` against expected products.
Compare each `case` by package, crate, kind, name and outcome. Include ignored cases and check doctest runs.

Reject missing results, late errors and unstarted or omitted work. Report every unsupported setting and mismatch before import.
Check that `Cargo.lock` lists each workspace member at its current version with its direct dependencies.
On `SR6008`, resolve the Cargo lock discrepancy before you retry. Keep `--locked`.
