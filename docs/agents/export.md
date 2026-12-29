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

For `files` on a library dependency, `SR3012` names each input. Cargo does not set `RUST_DEP_FILE_NAME`.
Keep a build script that works in a fresh Cargo checkout. The export leaves the script unchanged.

A dependency with `artifact` needs a nightly Cargo.

| Toolchain of the project | Export of the dependency |
| --- | --- |
| Nightly | Complete, with `artifact`, `target` and `lib`. Cargo needs `bindeps = true` below `[unstable]` in `.cargo/config.toml`, also in each project that depends on this one (`SR3004`). |
| Stable or beta | Only its library, for an entry with `lib = true`. `SR3012` gives the manifest and line of each dependency that loses its built files. |

`rust-toolchain.toml` names the target of each built file that has a standard library in the locked channel manifest.
rustup refuses a toolchain with another target. When the export cannot read that manifest offline, the file keeps the targets that it names.

No toolchain gets the built files of the same package or of a procedural macro (`SR3012`).
Cargo refuses a package that names one dependency by two names. The export keeps the first name and leaves out each other entry (`SR3012`).
An optional entry stays. Cargo refuses a build that activates it beside another name of the package (`SR3004`).
A feature loses each item that names an omitted entry.
A Cargo build fails where a package reads files that the export leaves out. Build that package with Subrosa.
