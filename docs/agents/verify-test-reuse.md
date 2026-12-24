# sr test --locked --verify-reuse

Compare eligible passes with fresh outcomes. Verification can reuse binaries.
To verify those first, add `--no-run` and apply [the rules of a build](build-inputs.md).

1. For a [Cargo trial](cargo-trial.md), require a trusted checkout with a matching committed `Cargo.lock` and no `subrosa.toml`.
   Keep the directory, inputs, toolchain and [build options](build-inputs.md) fixed.
2. Run `sr --format json test --locked` twice, then `sr --format json test --locked --verify-reuse`.
   Use the same selection each time. Stop on a failure, a selection change or incomplete [test records](test.md).
3. Read the final `tests` summary. Report `selected`, `candidates`, `fresh`, `matched`, `differed`, `verified`, `excluded` and `unconfirmed`.
   Require `verified = matched + differed` and `candidates = verified + unconfirmed`.
   Use `case.reuse.verification` for each result. Count unconfirmed and excluded cases separately.

- On `SR5076` or positive `differed`, stop. Keep both fresh outputs named by the diagnostic. Investigate before trusting the prior pass.
- Report full agreement for eligible cases only on exit 0 with `verified > 0`, `differed = 0` and `unconfirmed = 0`.
- Zero verified means no comparison. Check that the first two runs completed the same cases and the second reused a pass.
