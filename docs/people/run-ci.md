# Run the same checks locally and in CI

Start with one job. Require the existing checks until the results match.

1. Run `sr ci --locked` at the workspace root. Check the final `ci` line and each check above it.
   In a [Cargo workspace](try-cargo.md), Subrosa checks and tests every member.
   A native workspace uses `[policy] required` and checks [tracked Cargo exports](check-cargo-export.md).
   If you omit the list or leave it empty, Subrosa runs `check` and `test`.

2. Add this step after checkout in a GitHub Actions job with `contents: read`.
   Match the Rust toolchain and Subrosa release to your local run. The pinned action defaults to Subrosa 0.3.0.
   Use the `version` input for a newer signed release.

   ```yaml
   - uses: rebasedinc/subrosa-action@0fd560ffa7ed429b6e816a6c69b67245d3f88355 # v0.3.0
     with:
       run: ci --locked --verify-reuse
   ```

3. Compare test names, outcomes, warnings and artifacts on each target. Account for ignored and unstarted tests.
   `--verify-reuse` reruns eligible passes. Check for [unconfirmed results](verify-test-reuse.md) even if the job passes.

Keep separate jobs for any checks that Subrosa omits. Once the results match, use `ci --locked` for routine runs.

The action can restore the store between jobs. The test summary shows which passes Subrosa reused.

[Split a slow job](split-ci.md) or [share library builds](share-builds.md).

## Test optional features

The `test` check uses the default features of each package. Name other feature sets to test in the `subrosa.toml` of that package:

```toml
[policy]
features = ["mode:none", "mode:all"]
test-features = ["mode:all"]
```

For a package named `store`, `sr ci` adds the check `test in store: all`.
The warning `SR4032` names each set in `features` where no test runs.
