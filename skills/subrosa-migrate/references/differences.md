# Compare test results

Match the original Cargo command and the Subrosa command by revision, toolchain, profile, target, packages, features, and test selection.
Compare named outcomes within that scope. Equal totals can hide one missing test and one extra test.

1. Use the team's Cargo log or JUnit file as the baseline. Keep the command, exit status, and compiler version.
2. Capture `sr --format json test` for that scope. Each `case` record identifies the package, crate, target kind, name, and outcome.
   The `tests` record also identifies ignored, filtered, and unstarted cases. A build failure can precede all case records.
3. Record cases that differ, disappear, or appear. Record a baseline without case evidence as unverified.
4. Narrow a difference to one package or test when possible. Repeat a command only to distinguish specific causes.
5. Run `sr explain <code>` for a diagnostic. Record the evidence and resolution before changing a project rule.

| Possible cause | How to distinguish it | Action |
| --- | --- | --- |
| Different scope | Compare the selected packages, features, test binaries, compiler, environment, and services. | Correct the scope and compare the affected cases again. |
| Documented Subrosa behavior | The installed release explains the rule and the affected input. | Show the rule and propose a project fix. Ask before changing observable behavior. |
| Environment | The command identifies a missing tool, generated input, service, or different wrapper. | Restore the agreed prerequisites and run the affected scope. |
| Intermittent test or invalid reuse | A fresh run differs from a reused pass (SR5076), or two fresh runs differ. | Inspect both outputs and inputs. A differing reused pass alone does not establish flakiness. |
| Possible Subrosa defect | The same inputs reproduce a difference outside a documented rule. | Record the smallest example and report its diagnostic. Keep Cargo for the affected workflow. |
| Unknown | The available evidence cannot distinguish the causes. | Mark the case unresolved and record the missing evidence. |

If Cargo rejects a tracked lockfile under `--locked`, save the original before import.
In a disposable checkout, let Cargo update the lockfile and save its diff.
Run Cargo with `--locked` again. Use that lockfile for the trial, import, and export comparison.

For a missing native library, inspect the dependency's build script. Compare its `rerun-if-env-changed` names and `rustc-link-search` directories with Cargo's output.
Record the library and any host-specific settings. The root `[env]` table can supply a variable that only a shell script or `make` reads.

If a changed setting appears to have no effect, run the smallest affected build with a new empty store.
Pass `--set store=<directory>` and keep the source, compiler, settings, and environment identical.
If the outputs differ, inspect the reused actions and check for undeclared inputs. Save both receipts with the smallest example.

For trybuild, SR3004 can map one Cargo test to several native fixtures. Match each enabled fixture path and its expected compile result.

A root Cargo patch can supply a workspace member for a dependency declared on crates.io.
Compare the original and exported declarations in packages that other workspaces consume.
To keep a registry declaration, give the dependency its original version and `registry = "crates-io"` in the native manifest.
Keep the root patch. Check package identities and edges in each workspace with Cargo.
An independent workspace such as `fuzz/` uses its own patches. On SR6013, check which dependency selects the replacement.

For a dependency with `artifact`, compare the files that the consumer reads through `CARGO_BIN_FILE_*`, `CARGO_CDYLIB_FILE_*`, and `CARGO_STATICLIB_FILE_*`.
Run the consumer from the Cargo files, the trial, the import, and the export.
Subrosa gives the directory of these files another name, and leaves out the dep-info file (`.d`) that Cargo writes there.
The export for a nightly toolchain keeps the dependency. Cargo still needs `-Z bindeps`, also in each project that depends on this one.
A stable Cargo refuses a workspace that has one. The export for a stable toolchain leaves out the files, and keeps the library of an entry with `lib = true`.
SR3012 gives the manifest and line of each lost use.
Keep `sr` for that package, or keep a nightly toolchain. Report the export as incomplete for each package in an SR3012 warning.
`sr package` and `sr publish` stop at a normal or build dependency of this kind (SR4011), as no registry holds it.

Check SR4023 for an undeclared cfg.
SR5011 names a build script that builds with Cargo. The nested build works, and the help gives the native form.
For a package that uses `substrate-wasm-builder`, write `WASM_BUILD_WORKSPACE_HINT = { path = "." }` into the root `[env]`.
The builder then finds the lock of the project. Without this line, the runtime gets the newest versions.
SR4037 stops a run when the shell asks for a check, such as `RUSTFLAGS="-D warnings"`. Use the native form of its help, and remove the variable.
SR5086 names a credential of the shell that a dependency or a procedural macro asked for and did not get. Ask the user before you permit it with the `--set` of its help.
SR5072 reports a test that failed alone and passed after another test. Check shared state and intermittent failures.
Keep the failure in the comparison. `sr fix` leaves the test configuration unchanged.
SR5078 reports missing host write protection. Record it separately from a build or test failure.
A procedural macro that writes into the `OUT_DIR` of its own package fails with SR5003, because other builds use that saved directory.
Select a feature of its crate that stops the write, such as `hermetic` of `sailfish`.
On Linux Arm64, `sr` links with the lld of the toolchain, and Cargo with the linker of the system. A tool that reads machine code can give another result.
To keep that linker, write `linker = "cc"` in `[target.aarch64-unknown-linux-gnu]`.
Keep every required check while comparing results.
