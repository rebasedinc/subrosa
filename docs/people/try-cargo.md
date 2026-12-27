# Try Subrosa in a Cargo workspace

Build and test the workspace before you decide whether to migrate.

Start at the root of a trusted workspace with a current `Cargo.lock` and no `subrosa.toml`.
Subrosa reads the Cargo files and writes trial outputs under `target/.subrosa/`.
Build scripts and tests can write elsewhere.

1. Run both commands. Stop if either fails.

   ```sh
   sr build --workspace --locked
   sr test --workspace --locked
   ```

2. Read the warnings. Even a successful build can report settings that Subrosa did not import.
3. Compare artifacts and individual test results with Cargo. Use the same packages, features and target.

`--locked` prevents changes to `Cargo.lock`. If the lock needs an update, resolve it with Cargo first.

## Try the formatter

`sr fmt --check` shows the edits of `sr fmt`, with the settings of your `rustfmt.toml`. It needs no build, toolchain or network.
A workspace that passes `cargo fmt --check` can still get edits, for example in a statement that rustfmt leaves alone. After `sr fmt`, `cargo fmt --check` usually passes too.

To keep the result, put all edits into one commit and name it in `.git-blame-ignore-revs`.
Then [let your editor run `sr fmt`](use-the-editor.md#format-with-rust-analyzer), and check with `sr fmt --check` in CI.

[Verify a reused test result](verify-test-reuse.md) or [plan a migration](migrate-cargo.md).
To remove the trial outputs, run `sr clean` before import. Cargo keeps its build outputs.
