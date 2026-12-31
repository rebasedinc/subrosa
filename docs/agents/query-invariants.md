# sr query invariants

Inspect retained evidence without compiling with `sr --format json query invariants`. A readable report can exit 0 with violations.

Default scope is all members, host and `dev`. Select `-p NAME` or `--package NAME`. Use `--workspace` to ignore package selection.
Match `--target TRIPLE` and `--profile NAME` or `--release`. On `SR4003`, check membership.

1. Require exit 0. Group `invariant` records by `package` or `lock` and `invariant`. Preserve nullable `level`.
2. Inspect `result`. Only `passed` confirms that rule. Report `violated`, `unverified` and `off` separately.
   Keep `coverage`, `findings` and `missing` where present. A finding can name `message`, `place` and `fix`.
3. For `unused-dependencies` inspect `unused` by `table`, `crate`, `when`, `alias`, `causes` and `fix`.
   Distinguish `remove` from `move-to-test-deps`. Preserve `allowed` and `stale`. An empty `missing` array can accompany `unverified`.
   Never infer removal from `feature-only`, `fuzz-only`, `doctests-only`, `unmet-condition`, `source-attribute`, `nightly-only`, `outside-policy` or `named-in-source`.
4. Treat each `test-only` entry as advice to review a move from `[deps]` to `[test-deps]`.
   Keep `table`, `crate`, `when`, `alias` and `causes`. The causes identify a test consumer and production consumers that confirm nonuse.
   These entries have no `fix`. They change neither `result` nor the check exit status.
   Draw no conclusion from an empty array. Extra targets or a minimum Rust version can require separate checks.
5. Inspect [compiler evidence](query-evidence.md). If permitted, run [sr check](check.md) with `--all-contexts` for missing work.
   Repeat the query. Leave unsupported contexts unverified.
