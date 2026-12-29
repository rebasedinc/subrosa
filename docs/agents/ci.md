# sr ci

Run `sr --format json ci --locked` at the trusted workspace root. Require current locks.

- A [Cargo trial](cargo-trial.md) checks and tests all members. Native `[policy] required` accepts the checks below.
  Absent or empty selects `check` and `test`. Native CI also checks [tracked Cargo exports](export.md).

  | Check | Scope |
  | --- | --- |
  | `check` | Each crate of each member with its default features: library, program, test, bench, example and fuzz crate |
  | `test` | The tests of each member with its default features |
  | `fuzz` | A replay of each tracked corpus, or of the empty input for a fuzz crate with none (`SR5063`) |
  | `features` | Each crate of a package other than a fuzz crate, in each set of its `[policy] features` |
  | `targets` | The libraries and programs of each package, on each target of `[toolchain] targets` |
  | `msrv` | Each package with a `rust-version`, on that compiler |
  | `doc` | The page of each member with the denied lints and the features of its page on docs.rs |
  | `fmt` | The format of `sr fmt` |
  | `supply-chain` | The [audit](audit.md) of the locks |

- An entry of `features` is a feature, a mode such as `mode:each`, or an array of features that build together: `["mode:each", ["one", "two"]]`.
- `targets` takes the default features. `[policy.targets]` of a package gives a target other sets, `"*"` each other target, and `[]` no check.
- `SR4038` names each declared target and each fuzz crate that no required check covers. Exit 0 does not cover them.
- To also test a package in other feature contexts, set `[policy] test-features` in its manifest. It takes the forms of `features`.
  `features` and `msrv` check these contexts too.
  Each one adds the required check `test in PACKAGE: CONTEXT`, even if `required` omits `test`. With `test`, the default set adds none.
  `SR4032` names every other declared context where no test runs.
- `--since REV` selects affected work. `REV...` uses the merge base. Keep full scope for release checks.
  `--verify-reuse` [compares eligible passes](verify-test-reuse.md) when testing. Repeat `--unset-env NAME` using the [test environment rules](test.md).
- Require exit 0 and `obligation.status=passed` for every required `name`. Inspect warnings and [case outcomes](test.md).
  Stop on `failed`, `missing`, `SR5030` or incomplete output. A comparison job must match the original targets, cases, reports and artifacts.

## Plan and run shards

1. Save stdout from `sr --format json ci --locked --plan --shards N` outside the Git worktree.
   Planning runs no checks. Omit `--since`. Planning and partitioning imply `--locked`.
2. `N` is a positive maximum, default 1. Repeat `--weights RECORD` for prior shard records. The last usable weight per item wins.
   `SR5043` warns about unusable input. Read `ci-plan.shards`. Keep each `assignment` by `item`, `obligation`, `context` and `shard`.
   `context.mode=test` marks tests from `test-features`.
3. Require exit 0 and `planned` for each required obligation. Replace planning options with `--partition K/N --plan-file PLAN --record RECORD`.
   Use one distinct record per shard. Require `1 ≤ K ≤ N` and `N ≥ ci-plan.shards`.
   Extra slots can exit 0 with `shard-end.items=0`.
   For `check`, each shard checks its fuzz targets separately from its other crates.
   A shard starts no build for a group with no assigned root.
4. Keep the release, Git commit, local edits, toolchain and policy fixed.
   Stop on unavailable Git source (`SR5034`), invalid plan (`SR5035`), changed inputs (`SR5036`) or record write failure (`SR5042`).
   Require all jobs to pass and [verify the records](ci-verify.md).
