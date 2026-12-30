# Check the Cargo export

Confirm that Cargo can build and test the imported workspace.

1. Run `sr export --check` at the workspace root. Subrosa compares the export with the Cargo files that Git tracks.
   If you see `git tracks no file of the export`, Subrosa compared nothing.
   The warnings name what the next export leaves out or changes.
2. If a file differs, review it and save any edits you need.
   Edit `subrosa.toml`. Run `sr export` and repeat the check.
3. Run the original Cargo workflow. For a whole workspace with default features, use these commands.

   ```sh
   cargo metadata --locked --format-version 1
   cargo build --workspace --locked
   cargo test --workspace --locked
   ```

Compare the dependency sources, artifacts and individual test results with the original run.
A matching export confirms only the file contents.

## If a crate embeds a program

For export to stable Cargo, list the program as a required dependency in `[deps]`.
Use `when` only to exclude the target of a [second build of the same package](embed-a-program.md#embed-a-second-build-of-the-same-library).
Track the generated `subrosa-build.rs` beside the consumer's `Cargo.toml`.
This script builds the program and sets the path that the crate reads.
It uses a separate target directory under Cargo's `OUT_DIR`.

1. Keep the original script until you verify the replacement in a clean checkout.
2. Change a source file of the program. Check the result in the application.
3. Introduce a compile error in the program. Confirm that Cargo fails. Repair the source and repeat the build.

## If export stops with SR3014

Subrosa writes no files. Keep the original build.
Stable Cargo cannot use the generated script for an `artifact` in `[test-deps]` or `[build-deps]`.
An existing build script or a separate compiler can also prevent export.
On nightly Cargo, set `bindeps = true` under `[unstable]` in `.cargo/config.toml` to read an `artifact` entry.
