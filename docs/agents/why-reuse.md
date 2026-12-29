# sr why reuse

Read the last recorded test selection in this workspace.

Run `sr --format json why reuse [SELECTOR...]` before another test run, including verification.
Match `operation` and `profile` to the intended run. Another terminal can replace the report.
The query reads history. It never checks current inputs or authorizes reuse.

- Without selectors, expect a `reuse` line per selected case and one `reuse-summary`.
  Check `selected`, `executed`, `reused`, `executed_by_reason` and the [verification counts](verify-test-reuse.md).
- With [test selectors](test.md), require one `reuse` line and no summary.
  On `SR5083`, list the selection and narrow the match with `package:`, `crate:` or `test:`.
- On `SR5082`, missing records or an operation mismatch, use the original test output. Report any gaps.

Keep `package`, `kind`, `crate`, `name`, `scope` and `outcome`. Read `previous` for the prior decision,
`execution` for what ran, `result` for future eligibility and `verification` for the comparison.
The recorded reason (`recorded`) and input name (`input`) can be null.
When Subrosa cannot save a pass, `cause` names the program, path or address that prevents it.
Subrosa omits `cause` when the trace names none. A failed test has no `cause`.

For `execution = untraced`, count an execution. Read `recorded` for the last reason and `cause` for its cause.
Subrosa skips tracing when a clock or host entropy exclusion still matches its inputs.
It also skips tracing after two consecutive traced passes with no saved result for the same launch.
The reasons can differ. Observation and storage errors do not count.
A seed, verification, affected selection or a changed launch requires tracing again.
Neither rule supplies a pass.

For `process-leak`, wait for each child to exit before the test returns.
For `unobserved-child` or `incomplete-trace`, find the program in `cause`. A missing trace prevents reuse even after the
process exits. Check the same cause for an external write or socket that also prevents reuse.
For `other-checkout`, the pass came from another checkout, and its test finds where its checkout is. It runs once in
each checkout.
For `external-write`, `cause` names one path. Include writes from nested commands when you check for other paths outside
the private directory.
On Linux and macOS, a directory that the run itself makes and removes is private too.

## Environment changes

For `variable-changed`, check `input`. For `environment-changed`, a process could read the whole environment.
Match `environment_group` to an `id` in `reuse-summary.environment_changes` within the same report.
For `sr --format json why reuse test:NAME`, read the group under `environment`.
In live test output, use `case.reuse.environment_group` and `tests.environment_changes`.

Each group gives `cases` and lists of `added`, `removed` and `changed` names. Subrosa omits the group when evidence is unavailable.
Never infer an unchanged environment from missing names. Reports omit values.
The local store keeps names and fingerprints. Someone with access can check guesses about values.
