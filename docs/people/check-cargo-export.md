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

## If the export leaves out a dependency on built files

A dependency with `artifact` uses the program or library file of another package. Only a nightly Cargo supports it.
With a stable toolchain, `sr export` leaves out the files and names the line of each dependency with `SR3012`.
It keeps the library of a dependency with `lib = true`.

- To keep the Cargo build, select a nightly toolchain in `subrosa.toml` and run `sr export`.
  Set `bindeps = true` below `[unstable]` in `.cargo/config.toml`.
- To stay on a stable toolchain, build that package with `sr`.
