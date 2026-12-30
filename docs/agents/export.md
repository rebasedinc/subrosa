# sr export

Regenerate Cargo files from the native project. Use `--check` first to detect drift without writing.

1. Run `sr --format json export --check`. Add `--locked` to refuse a required lock change.
   If a file differs or Git tracks none, warnings name what `sr export` leaves out (`SR3012`) or changes (`SR3004`).
2. Read all `export` records by `file`. Check `status` (`fresh`, `stale`, `missing`, `untracked`) and optional `line`.
3. Require exit 0, no errors, `export-check.applies=true` and a fresh result for each expected tracked file.
   `applies=false` means Git tracks no export files. `processes` counts Git processes.
4. On `SR3013`, inspect the reported files. Save manual changes before regenerating. A legacy `rust-toolchain` can require separate action.
5. After approval, edit `subrosa.toml` and run `sr --format json export [--locked]`.
   Review each `written` or `unchanged` status and the diff. Repeat the check.
6. Run `cargo metadata --locked --format-version 1` and the original Cargo build and tests.
   Compare sources, dependency edges, artifacts and named outcomes with the baseline. Report any difference.

Each `Cargo.toml` has the `include` and `exclude` that make `cargo package` take the files of [sr package](package.md).
An `exclude` pattern with `!` beside `include` has no Cargo form (`SR3014`).
If two domains lock different versions of one compatibility line from the same source, expect `SR3014`.
Check the source in both locks. A Git fork and a registry release have separate identities.

For `files` on a library dependency, `SR3012` names each input. Cargo does not set `RUST_DEP_FILE_NAME`.
Keep a build script that works in a fresh Cargo checkout. The export leaves the script unchanged.

The locked toolchain selects the form of an `artifact` dependency.

| Toolchain | Cargo files |
| --- | --- |
| Nightly | Cargo reads `artifact`, `target` and `lib`. Set `bindeps = true` under `[unstable]` in each Cargo project's `.cargo/config.toml` (`SR3004`). |
| Stable or beta | The consumer manifest names `subrosa-build.rs`. The script builds the program and sets its file variables (`SR3004`). |

Track the generated script with the manifest. For an untracked script, `SR3013` names the manifest that selects it.
Subrosa continues to use the native entry.
The script runs `$CARGO build --locked` for a workspace binary.
For a workspace library, it runs `$CARGO rustc --locked --lib --crate-type <kind>` for the requested `cdylib` or `staticlib`.
The entry can override the domain target. The target profile takes priority over the domain profile.
For a different target, the script clears the caller's `CARGO_ENCODED_RUSTFLAGS`.
Keep the flags for that target in the workspace Cargo configuration.
A dependency with `lib = true` keeps its library.
Stable and beta exports accept only required programs in `[deps]`.
Omit `when` for another workspace member.
For a second build of the same package, name the target and disable default features.
Use `when` with one negated platform condition to exclude that target.
They reject an `artifact` in `[test-deps]` or `[build-deps]`.
A separate compiler or an existing build script can also prevent this export.
On `SR3014`, the export writes nothing. Keep the original script until you verify the Cargo build in a clean checkout.

### Generated files

A private task uses the same exported build script. The script builds the workspace binary for the host and runs it in the consumer directory.
The generator writes its files into `OUT_DIR`. The build script refuses a symbolic link in a declared output path before it runs the generator.
A second private task, a cycle or a task that mixes private and public outputs prevents export (`SR3014`).

Cargo has no workspace step for public files. `SR3012` gives the command and arguments for each public task.

1. Check that the generator and its children can run without `sr`.
2. Set `OUT_DIR` to an empty directory. Run the command from the directory of the manifest that declares the task.
3. Check each declared path under `OUT_DIR` before you publish it. Preserve user edits at the destination.

`rust-toolchain.toml` names the target of each built file that has a standard library in the locked channel manifest.
rustup refuses a toolchain with another target. When the export cannot read that manifest offline, the file keeps the targets that it names.

Nightly Cargo cannot supply a built file of the same package or a procedural macro (`SR3012`).
Cargo refuses a package that names one dependency by two names. The export keeps the first name and leaves out each other entry (`SR3012`).
An optional entry stays. Cargo refuses a build that activates it beside another name of the package (`SR3004`).
A feature loses each item that names an omitted entry.
A Cargo build fails where a package reads files that the export leaves out. Build that package with Subrosa.
