# Migrate CI

Preserve the checks that protect the existing branch. Start with a shadow job when the team wants to compare both workflows.
A shadow job runs alongside the required job until the team accepts its results.

## Inventory each job

1. Read the workflow and its included scripts, reusable workflows, actions, and templates.
   Look in `.github/workflows/`, `.gitlab-ci.yml`, `.circleci/`, `.buildkite/`, and the project's other CI files.
2. Record each job's OS, architecture, compiler, packages, features, selectors, external services, and outputs.
   Include path filters, required check names, partitioning, cache access, and artifact consumers.
3. For each job, map each step to a native check or record why the old step stays. Use the tables below.
   Preserve compiler-version matrices, coverage thresholds, Cargo consumers, and required reports.
4. Check release support for the actual runner architecture and system libraries.
   Keep Cargo for unsupported hosts or toolchains. Confirm protected branch requirements with the team.

## Replace each variable, flag and tool

No build, check or test of `sr` takes a setting from a variable of Cargo. So a variable without its native form loses its check.

1. Write the native form of each variable, flag and tool that the workflow uses.
2. Run the check once with the old variables still set, such as `RUSTFLAGS="-D warnings" sr ci --locked`.
   `SR4037` names a check that the run does not make, and gives the text for the manifest.
   `SR4004` names a variable that adds no check.
3. When no `SR4037` is left, remove the variables. Keep them only in the `env` of a job that still runs Cargo.
4. For each job that you want to remove, make a defect that it finds, such as a wrong format.
   Run `sr --format json ci --locked`. The `obligation` record of the new check must have the status `failed`.
   Then restore the file, and remove the job with its actions.

| Variable | Native form |
| --- | --- |
| `RUSTFLAGS="-D warnings"`, `CARGO_BUILD_WARNINGS=deny` | `[lints]` with `warnings = "deny"` |
| `RUSTDOCFLAGS="-D warnings"` | The same key, and `"doc"` in `[policy] required`. Without the key, a broken link is only a warning. |
| `RUSTFLAGS="--cfg loom"` | `[profile.loom]` with `inherits = "test"` and `cfg = ["loom"]`. Run `sr test --profile loom`. |
| `RUSTDOCFLAGS="--cfg docsrs"` | `[profile.docsrs]` with `inherits = "dev"` and `cfg = ["docsrs"]`. Run `sr doc --profile docsrs`. |
| `RUSTFLAGS="-C target-cpu=native"` | `rustflags = ["-C", "target-cpu=x86-64-v3"]` in `[target.x86_64-unknown-linux-gnu]`. `sr import` gives the line for the target of your machine. A Mac with Apple silicon needs no flag. |
| `RUSTFLAGS="-Zsanitizer=address"` | `--sanitize address` or `--sanitize leak`. Keep Cargo for each other sanitizer. |
| Another flag of `RUSTFLAGS` | The key that `SR4037` or `SR4004` names, such as `debug` or `rustflags` of a profile |
| `CARGO_BUILD_TARGET` | `--target TRIPLE`, or `default-target` in the root. [Check more targets](#check-more-targets). |
| `CARGO_PROFILE_DEV_PANIC`, `_OVERFLOW_CHECKS`, `_DEBUG_ASSERTIONS` | `panic`, `overflow-checks` or `debug-assertions` in `[profile.dev]` |
| Another `CARGO_PROFILE_*` | Delete it, because it changes only speed and output. If the job ships the output, write the key in the profile. |
| `CARGO_TARGET_<TRIPLE>_RUNNER`, `_LINKER` | `runner = ["PROGRAM", "ARGUMENT"]` or `linker = "PROGRAM"` in `[target.TRIPLE]` |
| `RUSTUP_TOOLCHAIN` | `channel` in `[toolchain]` |
| `RUST_TEST_THREADS=1` | `[test.groups.serial]` with `tests = ["package:greet"]` and `threads = 1` |
| `NEXTEST_PROFILE` | The `sr test` command that `SR3009` of the import names for this profile |
| `RUST_BACKTRACE` | Keep it. A failed test then prints its frames. Saved passes stay valid. |
| `CARGO_REGISTRY_TOKEN` | Keep it for `sr publish`. |
| `CARGO_TERM_COLOR=always` | Delete it. Add `--color always` to the command. |
| `CARGO_NET_OFFLINE=true`, `CARGO_BUILD_JOBS=2` | `--offline`, `-j 2` |
| `CARGO_INCREMENTAL`, `CARGO_TARGET_DIR`, each other `CARGO_NET_*` and `CARGO_HTTP_*` | Delete them. |
| `RUSTC_WRAPPER`, `SCCACHE_*` | Delete them. Keep a cache that also serves C, C++ or CUDA. |
| A variable that your code reads | [Replace a shell variable](https://subrosa.sh/docs/replace-a-shell-variable) |

| Flag | Native form |
| --- | --- |
| `--workspace`, `--package`, `--features`, `--target`, `--profile`, `--release`, `--locked`, `--offline` | The same. Of these, `sr ci` takes only `--locked` and `--offline`. |
| `--all`, `--frozen` | `--workspace`, `--locked --offline` |
| `--all-targets` | Delete it for `sr ci` and `sr test`. `sr check` and `sr build` take `--kind lib --kind bin --kind test --kind bench --kind example`. |
| `--lib`, `--bins`, `--tests`, `--benches`, `--examples` | `--kind lib`, `bin`, `test`, `bench` or `example` for `sr check` and `sr build` |
| `--all-features` | The same for one command. For `sr ci`, write `features = ["mode:all"]` and `test-features = ["mode:all"]` in `[policy]` of the package. |
| `--no-default-features` | The same for one command. For `sr ci`, use `"mode:none"` in the same keys. |
| `--config KEY=VALUE` | `--set KEY=VALUE` for a key of the root `subrosa.toml`. `sr ci` takes one set of flags, so keep a step of its own. |
| `--exclude NAME` | Name each other member with `--package`. `sr ci` takes each member. Give a program for another target or compiler its own [lock domain](https://subrosa.sh/docs/embed-a-program). |
| `--no-fail-fast`, `--keep-going` | Delete them. This is the default. |
| `--message-format json` | `--format json`, which writes native records. If a tool reads the messages of Cargo, keep the flag. `sr build` takes it. |
| `--test NAME`, `--doc` | `crate:NAME`, `kind:doctest` |
| `-- --ignored`, `-- --include-ignored` | The same for `sr test` |
| `-- --skip NAME`, a default filter of Nextest | `'!NAME'` for one command. For each run, `[test]` with `select = ["!test:*NAME*"]` in the root. |
| `-- --nocapture`, `-- --test-threads=1` | `--no-capture`, the test group of `RUST_TEST_THREADS=1` |
| `clippy -- -W clippy::NAME` | `[lints.clippy]` with `NAME = "warn"` |
| `clippy -- -D warnings` | `[lints]` with `warnings = "deny"` |

In the next table, a name in quotation marks is an entry of `[policy] required` in the root `subrosa.toml`.
`sr ci --locked` runs all entries in one job. Keep one job for each operating system.
`"check"` also builds each fuzz crate. If its build script reads a file that Git ignores, first run the command that fetches the file.

| Step | Native form |
| --- | --- |
| A toolchain action, `rustup toolchain install` | Delete it. `sr` gets the compiler, components and targets of `[toolchain]`. |
| A cache action for `target/`, `~/.cargo` or sccache | Delete it. Subrosa Action restores and saves the store. |
| `taiki-e/install-action`, `cargo install` | Delete it with the last tool that it installs. |
| `cargo fmt` | `"fmt"`. First run `sr fmt` and commit its edits, because it formats code that rustfmt leaves alone. |
| `cargo clippy` | `"check"`. The import writes `[lints.clippy]` when the project runs Clippy. |
| `cargo clippy --all-targets --target TRIPLE` | `sr check --locked --workspace --target TRIPLE --kind test --kind bench --kind example` in a step of its own. `"targets"` checks only the libraries and programs. |
| `cargo build --target TRIPLE` | `sr build --locked --target TRIPLE` in a step of its own, with the same packages, kinds and features. `"targets"` generates no code, so it misses an error in assembly. |
| `cargo test`, `cargo nextest run` | `"test"`. It also runs the doctests, which Nextest never runs. For a Nextest job on another target, run `sr test --locked --workspace --target TRIPLE '!kind:doctest'`. |
| `cargo nextest run --no-default-features` | `test-features = ["mode:none"]` in `[policy]` of the package. It also runs the doctests, which Nextest never runs. If one fails, run `sr test --locked -p NAME --no-default-features '!kind:doctest'` in place of the key. |
| `cargo hack --each-feature` | `"features"`, and `features = ["mode:none", "mode:each", "mode:all"]` in `[policy]` of the package. Keep `--feature-powerset`. |
| `cargo msrv verify`, a job with the oldest compiler | `"msrv"`. Run `sr check --msrv --workspace` once, and commit `subrosa.lock`. |
| A job with a beta or another nightly compiler | Keep Cargo. Each run takes the compiler of the lock. |
| `cargo doc` | `"doc"`. `SR4027` names each crate that it leaves out. For `--all-features`, write `all-features = true` in `[package.metadata.docs.rs]` of the package. |
| `cargo deny`, `cargo audit` | `"supply-chain"` |
| `cargo udeps`, `cargo machete` | `"features"`, which fails with `SR4017` on an unused dependency |
| `cargo llvm-cov` | `sr test --locked --coverage lcov` writes `target/coverage/lcov.info`. Add `"llvm-tools"` to `components`. Keep a step for Cobertura or a minimum coverage. |
| `cargo semver-checks` | Keep it. It reads the exported `Cargo.toml` files. |
| An action that shows Clippy findings on GitHub | Delete it. `sr` writes the annotations and the job summary. |
| Another check, such as Miri, `actionlint` or a benchmark service | Keep it. |

## Check more targets

1. List each target in `targets` of `[toolchain]` in the root. If the import wrote the key `std` there, rename it.
   Add each host that runs `sr`, because no other target builds then (`SR4005`).
2. Add `"targets"` to `[policy] required`.
3. If a package does not support these targets, such as `xtask`, add this table to its `subrosa.toml`:

   ```toml
   [policy.targets]
   "*" = []
   ```

4. If a package supports a target only with some features, name them, such as `wasm32v1-none = "none"`.
5. Run `sr lock`, `sr export` and `sr ci --locked`.

## Select checks and reports

| Workflow | Command or decision |
| --- | --- |
| Evaluate CI on Cargo manifests | Run `sr ci --locked` in an optional job with a committed `Cargo.lock`. This checks and tests the workspace. |
| Required native checks | Set `[policy] required` to the checks the project needs. Run `sr ci --locked`. Keep any external check without equivalent coverage. |
| Changes since a base | Unsharded `sr ci --locked --since <base>...` uses the merge base. Fetch the base commit. Use `sr check --since <base>... --plan` to inspect selection. |
| Verify a reused test pass | Use `sr test --verify-reuse` or `sr ci --verify-reuse` at the frequency the team chooses. |
| Verify a reused compile | Use `sr build --verify-reuse` or `sr test --no-run --verify-reuse`. A difference gives SR5084. |
| JUnit | Run `sr test --locked --junit <file>` for the intended scope. Preserve the upload on failure. Configure the CI reporter to read that path. |
| Machine-readable output | Read one record per line from `sr --format json ci --locked`. Use the process exit status for the job result. |
| Dependency updates | Use the native scheduled update workflow for matching Cargo schedules. Keep alerts, other ecosystems, and custom policies until their replacements work. |

## Split native CI across jobs

1. Generate the plan with `sr --format json ci --plan --shards <n> > plan.json`.
2. Give every shard the same plan, source revision, and `sr` release.
3. Run `sr ci --partition <k>/<n> --plan-file plan.json --record record-<k>.json` for each shard. Number shards from one.
4. Upload each record, including records from failed shards. Make the verifying job depend on every shard.
5. Run `sr ci verify` with the plan followed by each record path. Require the verifying job after comparison with the previous jobs.

| Host | Base for changed work | Shard index |
| --- | --- | --- |
| GitHub Actions | Fetch `origin/${{ github.base_ref }}` for pull requests. Use its merge base with `HEAD`. | Give each matrix entry a one-based index. |
| GitLab CI | Use `CI_MERGE_REQUEST_DIFF_BASE_SHA` in merge request pipelines. | Use `CI_NODE_INDEX` and `CI_NODE_TOTAL` with a numbered parallel job. |
| CircleCI | Fetch the project's configured base branch. | Add one to `CIRCLE_NODE_INDEX`. Use `CIRCLE_NODE_TOTAL` for the count. |
| Buildkite | Fetch `BUILDKITE_PULL_REQUEST_BASE_BRANCH` for pull requests. | Add one to `BUILDKITE_PARALLEL_JOB`. Use `BUILDKITE_PARALLEL_JOB_COUNT` for the count. |

## Keep the store and move the jobs

1. Match the CI cache to the host OS and architecture. Restore the default branch's store for reads.
   Save it from trusted default-branch jobs. Preserve other caches while jobs still need them.
2. On GitHub Actions, pin Subrosa Action to its full release commit. The action installs its default signed CLI release.
   Use `contents: read` for the job and `persist-credentials: false` for checkout. [Action and workflow example](https://github.com/rebasedinc/subrosa-action)
3. For other CI hosts, use the matching installer and the host's cache. Label a recipe unverified until it passes there.
   Compare the shadow job's named cases, reports, artifacts, and exit status with the existing job.
   For a GitLab cache, set `SUBROSA_STORE` below `CI_PROJECT_DIR` and exclude that directory from version control and workspace globs.
   Use a read-only cache policy in merge requests. Attach JUnit output with `artifacts:reports:junit`.
4. Before you replace a team cache, check what a team store shares.
   It holds eligible native libraries of macOS Arm64, GNU/Linux x64 and Arm64, and Windows x64 with MSVC.
   Confirm a signed hit in a fresh store on each host before you remove its existing cache.
5. Select a supported signed-record endpoint and blob store. Options include S3-compatible storage, Azure Blob, Google Cloud Storage, and a shared directory.
   An OCI registry holds blobs. Keep the signing key with the trusted publisher. Preserve read-only access for pull requests.
6. Record new permissions and branch protection changes for the owner. Obtain approval for any remote change.
   Switch required checks after the owner accepts the comparison. Remove old jobs only when their last consumer has moved.
