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
Record the library and any host-specific settings. The root `[env]` table can supply a variable that the script reads without declaring.

If a changed setting appears to have no effect, run the smallest affected build with a new empty store.
Pass `--set store=<directory>` and keep the source, compiler, settings, and environment identical.
If the outputs differ, inspect the reused actions and check for undeclared inputs. Save both receipts with the smallest example.

For trybuild, SR3004 can map one Cargo test to several native fixtures. Match each enabled fixture path and its expected compile result.

A root Cargo patch can supply a workspace member for a dependency declared on crates.io.
Compare the original and exported declarations in packages that other workspaces consume.
To keep a registry declaration, give the dependency its original version and `registry = "crates-io"` in the native manifest.
Keep the root patch. Check the package identities and dependency edges in both workspaces with Cargo.

Check SR5011 for a build script that runs a Cargo command, SR4004 for ignored `RUSTFLAGS`, and SR4023 for an undeclared cfg.
SR5072 identifies tests that depend on shared process state. Review the proposed test group before running `sr fix`.
SR5078 reports missing host write protection. Record it separately from a build or test failure.
Keep every required check while comparing results.
