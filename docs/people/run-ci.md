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

[Split a slow job](split-ci.md) or [share builds and test results](share-builds.md).

## Choose the checks

Name each check that a change must pass in the root `subrosa.toml`:

```toml
[policy]
required = ["check", "test", "features", "targets", "doc"]
```

| Check | It fails on |
| --- | --- |
| `check` | An error or a denied lint in any crate, also a bench, an example or a fuzz crate |
| `test` | A failed test |
| `fuzz` | A failed input of a corpus, or of the empty input for a fuzz crate with no corpus |
| `features` | An error in a feature set that the package declares |
| `targets` | An error on a target of `[toolchain] targets` |
| `msrv` | An error with the `rust-version` of a package |
| `doc` | A denied lint in the documentation, such as a broken link with `warnings = "deny"`. It takes the features of `[package.metadata.docs.rs]`. |
| `fmt` | A file that `sr fmt` would change |
| `supply-chain` | A dependency that [your policy refuses](require-an-audit.md) |

`check` runs Clippy only if `[lints.clippy]` names a lint. `correctness = "deny"` keeps each default level of Clippy.
`sr import` writes this line for a project that runs Clippy.
Before you require `msrv`, run `sr check --msrv --workspace` once and commit `subrosa.lock`.
The warning `SR4038` names each target and each fuzz crate that no check of the list covers.

## Check and test optional features

The checks `check` and `test` use the default features of each package. Name other sets in the `subrosa.toml` of that package:

```toml
[policy]
features = ["mode:none", "mode:each", ["json", "http"]]
test-features = ["mode:all"]
```

| Entry | Features |
| --- | --- |
| `"mode:none"`, `"mode:default"`, `"mode:all"` | No feature, the default ones, or all |
| `"mode:each"` | One check for each feature |
| `"json"` | This feature |
| `["json", "http"]` | Both features together |

For a package named `store`, `sr ci` adds the check `test in store: all`.
The warning `SR4032` names each set in `features` where no test runs.

## Check other targets

The check `targets` takes the libraries and programs of each package on each target of `[toolchain] targets`.
List each host that runs `sr` there too. The check generates no code, so `sr build --target` finds an error in assembly.
If a package supports a target only with some features, or not at all, say so in its `subrosa.toml`:

```toml
[policy.targets]
wasm32v1-none = "none"
"*" = []
```

This package is checked on `wasm32v1-none` with no feature, and on no other target.

## Try new random cases on a schedule

A saved pass keeps the random data of its test, so a routine run tries no new case. Give a scheduled job a new seed:

```yaml
- uses: rebasedinc/subrosa-action@0fd560ffa7ed429b6e816a6c69b67245d3f88355 # v0.3.0
  with:
    run: test --locked --seed ${{ github.run_id }}
```

Only the tests that took random data from the system run again. A failure gives the command that repeats it with its seed.

The seed fixes each byte that a test asks of the system, such as the keys of a `HashMap`.
It fixes no clock, no order of threads and no random number of the processor.
