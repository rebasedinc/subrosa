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

Check SR5011 for a build script that runs a Cargo command, SR4004 for ignored `RUSTFLAGS`, and SR4023 for an undeclared cfg.
SR5072 identifies tests that depend on shared process state. Review the proposed test group before running `sr fix`.
SR5078 reports missing host write protection. Record it separately from a build or test failure.
Keep every required check while comparing results.
