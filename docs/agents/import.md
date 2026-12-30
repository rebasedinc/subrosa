# sr import

Import one Cargo workspace. Start with a trusted checkout, its Cargo build and named test results, and an explicit migration scope.

| Command | Effect |
| --- | --- |
| `sr --format json import --check` | Import and build a private copy with the machine store. Build scripts run. No package selector. |
| `sr --format json import --trial` | Measure a private copy with an empty store, including a leaf edit. Run only for an authorized measurement. |
| `sr --format json import` | Write native manifests and locks. Can rewrite Cargo files. |
| `sr --format json import --apply-fixes` | Also apply supported task and dependency schedule changes. Incompatible with previews. |

1. Preview first. Allow disk for the copy and build. On `SR3016`, report the copy limit and offer an in-place Cargo trial.
   Check each independent Cargo workspace against its own patches and lock. An independent `fuzz/` need not use the root patch.
   On `SR6013`, check the package, source and version against the affected dependency edges before editing.
2. Read all JSON lines and stderr. Check `copy.files`, `bytes` and `wall`. Each `trial` reports `phase`, `wall` and `cpu` in microseconds.
3. Require exit 0 and a `report`. Expect `written=false` for previews. Inspect `unsupported`, `boundary`, `facility` and associated diagnostics.
4. Resolve differences before writing. Use a clean migration branch. Require explicit approval for optional fixes.
5. Require `written=true` after import. Compare `import.file` records, `manifests`, `locks`, `cargo` and `exported` with the actual changes.
6. Repeat the baseline scope with Subrosa. Compare artifacts and individual outcomes. Check the export with stock Cargo before accepting the migration.

`SR3011` identifies a `Makefile` at the workspace root or in a member when a tab starts a direct Cargo recipe.
Import preserves the recipes, including with `--apply-fixes`. Check included files, wrappers and variable expansions separately.
Record the compiler, target, output path and consumer of each program outside the Cargo graph.

Keep dependencies under conditions that never hold, such as `cfg(any())`. They still contribute to the lock.
An inactive entry can name a different package from the same source. All entries that can build must agree on the package.

Import keeps `artifact`, `target` and `lib` in the native manifest. The [export](export.md) depends on the locked toolchain.
If a manifest selects `subrosa-build.rs`, import creates the script in the same transaction.
An existing file at that path stops the import with `SR3014`. A link stops it with `SR1025`.
Move the file or link before importing. Include the new script in the migration and remove it on rollback.
Compare what each consumer reads through `CARGO_BIN_FILE_*`, `CARGO_BIN_DIR_*`, `CARGO_CDYLIB_*` and `CARGO_STATICLIB_*`.
Subrosa gives the directory of these files another name and leaves out the dep-info file (`.d`) that Cargo writes there.

The patterns of `include` and `exclude` stay as they are. A malformed one stops the import, and so does an `include` that matches no path (`SR3002`).
`SR3004` names the hidden files that `cargo package` packs and [sr package](package.md) leaves out. Name each needed one in `include`.

An exception of `deny.toml` or `.cargo/audit.toml` with no date ends 90 days after the import. `SR3003` names the day and the entry in `subrosa.toml`.
From that day, `supply-chain` and [sr export](export.md) refuse it until a person sets its `reason` and `expires`.

For Nextest setup scripts, inspect each command and the test code that uses its output (`SR3002`).
Declare [workspace fixtures](test.md#run-a-fixture) in the root manifest after import.
Keep other setup steps until you verify equivalent behavior.
A repeated import refuses existing native manifests (`SR3001`).

A top-level preview uses the same job limit as an ordinary build.
A preview inside a build script or test shares its caller's reservation.
A successful preview establishes no test parity. Preserve the diff and stop on any unexplained change.
