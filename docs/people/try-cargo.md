# Try Subrosa in a Cargo workspace

Build and test the workspace before you decide whether to migrate.

Start at the root of a trusted workspace with a current `Cargo.lock` and no `subrosa.toml`.
Subrosa reads the Cargo files and writes trial outputs under `.subrosa/` in the Cargo target directory, usually `target/.subrosa/`.
Build scripts and tests can write elsewhere.

1. Run both commands. Stop if either fails.

   ```sh
   sr build --workspace --locked
   sr test --workspace --locked
   ```

2. Read the warnings. Even a successful build can report settings that Subrosa did not import.
3. Compare artifacts and individual test results with Cargo. Use the same packages, features and target.

`--locked` prevents changes to `Cargo.lock`. If the lock needs an update, resolve it with Cargo first.

## Check the target directory

If `SR3002` names `CARGO_TARGET_DIR` or `CARGO_BUILD_TARGET_DIR` in Cargo `[env]`, check which programs need that variable.
Cargo passes it to child processes. Subrosa omits it.
To select the directory for a trial, set `CARGO_TARGET_DIR` in the shell or use `build.target-dir` in the Cargo configuration.

## Try the formatter

`sr fmt --check` shows the edits of `sr fmt`, with the settings of your `rustfmt.toml`. It needs no build, toolchain or network, and it changes no file.
A workspace that passes `cargo fmt --check` can still get edits. [Move a team to `sr fmt`](../rsc/rsc-fmt.md#move-a-team) when you want to keep them.

[Verify a reused test result](verify-test-reuse.md) or [plan a migration](migrate-cargo.md).
To remove the trial outputs, run `sr clean` before import. Cargo keeps its build outputs.
