# Compare Subrosa with Cargo

Run one comparison on one native host. Each pair runs Cargo once and Subrosa once.
The [project table](../xtask/src/bench.rs) pins the inputs. The [plan](../xtask/src/lab/plan.rs) selects each pair once.

## Measure the first test before import

Use the release archive for the signing Mac. Keep its `.revision` and `.sha256` files beside it.
The trial runs upstream code with network access. It uses the installed compiler and takes at most 30 minutes.

1. Check out the candidate on the signing Mac. Connect AC power.
2. Run `cargo xtask lab trial /path/to/archive.tar.gz`.
3. Look for `Verified first test` and the directory of the measurements. Inspect each command and its output there.

The trial runs `sr test --locked` and `cargo test --locked` in separate copies of ripgrep.
Both start with the upstream lock and empty caches. Output options select JSON. Both tools get eight jobs.
The time includes dependency downloads. The trial records the repeat and `sr test --locked --verify-reuse` separately.
It checks the identity and outcome of each test. It rejects missing work and changes to the Cargo files.
A failure leaves the logs in the directory that the command prints at startup.
The release report accepts a completed trial only for the matching archive.

## Select the work

1. Check the plan before you reserve machines. Review the disk, time, job and memory budgets for each host.

   ```sh
   cargo xtask lab run all all all --plan
   cargo xtask lab run zed,bevy cold,edits linux-x64,windows-x64 --plan
   cargo xtask lab run all resolve all --plan
   ```

2. Use a clean commit. Choose projects, comparisons and hosts in that order. Separate names with commas.

   ```sh
   cargo xtask lab run hd-lang deep macos-arm64
   cargo xtask lab run ripgrep build,leaf,deep linux-arm64
   ```

3. Use the reproduction command in the report for a single loss. Each selection gets its own default directory.

A full plan contains 760 pairs. Each of the four hosts runs 19 comparisons on ten projects.
The projects are Zed, Bevy, Tokio, ripgrep, rscrypto, hd-lang, Bun, uv, Oxc and Helix.
Use the lowercase names from the plan. Bun covers the Rust libraries only.
The plan lists the exact compiler, product, features, source paths, test selection, revision and lock digest for each project.

| Group | Comparisons | Starting state |
| --- | --- | --- |
| `cold` | `build`, `check`, `test`, `doc`, `release` | Private output directories and staged sources |
| `edits` | `leaf`, `deep`, `edit-check`, `edit-test` | A build, check or named test run before the edit |
| `trees` | `build`, `tree-2`, `tree-edit`, `tree-8` | A second checkout with private outputs, or eight concurrent cold builds |
| `resolve` | `lock`, `locked`, `update` | Disposable copies of the manifests and locks with local sources |
| `warm` | `warm-build`, `warm-check`, `warm-test`, `warm-doc` | The corresponding cold command with no change |

The `cold` and `trees` groups share `build`. The plan marks prerequisites with `"score": false` when you omit them.
For `deep` alone, the runner prepares the initial build and the leaf edit. Only the dependency edit contributes a pair.
With a table `[lints.clippy]` in the imported `subrosa.toml`, `sr check` runs Clippy. The checks then compare it with `cargo clippy`.
In `tree-8`, each checkout gets a distinct edit and one compiler job. In `tree-5`, each gets a distinct edit and all jobs.
The report records each exit and the last exit.

The runner copies the prepared store for each starting state. Before the timer, Subrosa creates an empty package with each copy.
On Windows, that command sets the access rights of each copied file. The comparisons exclude this cost.
A store that another tool restores, such as a CI cache, has the same cost in its first command.

## Select stable releases

Use the latest stable release available when you select a project. Pin its commit and lock before either tool runs.
Keep the upstream lock digest in the table below. Record the benchmark lock digest in the plan.
The release runner copies `locks/<project>-<revision>.lock` over the upstream lock when the file exists.
Both tools start from the same bytes. Keep the compatibility and regression controls at their original commits.

The [December 17 study](../benchmarks/studies/2026-12-17/README.md) compared Oxc, ripgrep and Tokio on four platforms.
Its 16 workflows exclude the three additional worktree comparisons. Preview the 192 pairs before you reserve a host.

```sh
cargo xtask lab run oxc,ripgrep,tokio cold,warm,edits,resolve all --plan
```

Oxc needs Rust 1.100.1 with Clippy for `check`. Tokio and ripgrep use `nightly-2026-12-05` at this revision.
Check the [policy inputs](../benchmarks/studies/2026-12-17/README.md#policy-inputs) before you run the resolution workflows.

The [December 16 study](../benchmarks/studies/2026-12-16/README.md) also included hd-lang and the worktree comparisons.
Each replacement below changes one package and its checksum. Preview that selection with the following command.

```sh
cargo xtask lab run oxc,ripgrep,tokio,hd-lang all all --plan
```

| Project | Release | Original Cargo.lock SHA-256 | Benchmark change |
| --- | --- | --- | --- |
| oxc | [crates_v0.163.0](https://github.com/oxc-project/oxc/releases/tag/crates_v0.163.0) | `4153524b902b87e104d3591ac35d66000125330538cc9aae00f2ad9349c99ae8` | `cookie` 0.18.1 to 0.18.3 |
| ripgrep | [16.0.0](https://github.com/BurntSushi/ripgrep/releases/tag/16.0.0) | `4216c9689e2f80812a51abde30731dbbf5f36d404fda3945bb50f10973336361` | `serde_json` 1.0.154 to 1.0.157 |
| tokio | [tokio-1.54.2](https://github.com/tokio-rs/tokio/releases/tag/tokio-1.54.2) | `3a08281c974ee51a496f7470e68db2598d762d5198cd544926ebb9f20bfe42d3` | None |
| hd-lang | [v0.0.11](https://github.com/HerringtonDarkholme/hd-lang/releases/tag/v0.0.11) | `2ea2f66005ff960501d553f0fbc3b733b7a7a951d397a554ab07c3437826da81` | `serde_json` 1.0.154 to 1.0.157 |

The update comparison changes only `unicode-ident`. Oxc moves from 1.0.24 to 1.0.27. The other three move from 1.0.27 to 1.0.26.
The hd-lang release edit changes the documentation parser. Check both descriptions in each summary and body across HTML, Markdown and `llms-full.txt`.
The historical four-edit control still changes syntax highlighting.

For a separate setup budget, set `SUBROSA_BENCH_SETUP_SECONDS` to the remaining allowance, up to 2,700 seconds.
The projects share that allowance. The run budget still covers all comparisons and output checks.

### Use reviewed policies

Only an operator can supply `SUBROSA_BENCH_REVIEWS`. Keep that directory outside the checkouts.
Leave it unset to run the imported rules without approvals. A pending exception can stop that project before timing.

1. Create a directory named `<project>-<revision>` under the review directory.
2. Supply a reviewed `deny.toml` only when both disposable copies need that exact change. Disclose it in the results.
3. Copy the imported `exceptions` assignment into `original.toml`. Write the same assignment with reviewed reasons and dates in `reviewed.toml`.
4. Put any approved `[[policy.allow.publish-age]]` entries for fresh resolution in `fresh.toml`. The locked workflows keep the original age rule.
5. For a required signed source, put the public `advisory-trust` value in `trust`.
   Supply the signed note and verified archives in that directory. Never send a signing key.

The driver records the review digests and checks the full imported policy before measurement.
Keep the original target clauses in each `graph.json`.
For one dependency and one kind, the comparison accepts the exact `cfg(any(...))` union of the same target conditions.
It keeps development and build dependencies separate.

A fresh resolution can select a different graph. Exclude that pair from comparisons of speed.

## Compare local development workflows

Choose one host and add `--local`. The following groups extend the same plan. The name `all` does not select them.

| Group | Timed work |
| --- | --- |
| `session` | Build, edit the leaf, edit a dependency, edit the leaf again, undo, redo, switch away and switch back. |
| `agents` | Build in checkout two and edit it twice. Build a different edit in checkout three. Build five more checkouts concurrently from the same store. Then build eight cold checkouts concurrently. |
| `developer` | Format a saved edit, check a warning, run a selected test, edit again and verify the product. |
| `requests` | Compare one cold build with eight identical builds and eight distinct builds. |
| `feedback` | Check a compiler error, check its correction, run Clippy, then run Clippy after an edit. |
| `workspace` | Run all workspace tests. Repeat with the same inputs. |
| `deps` | Resolve after adding a direct dependency on the locked version of `unicode-ident`. Resolve again after removal. |
| `native` | Build ripgrep with the bundled C library PCRE2. Rebuild after a leaf edit. Verify a search that requires PCRE2. |
| `team` | Build a release with a fresh private store and an existing signed directory store. Require a verified library hit. |

1. Inspect the comparisons, tool order, prerequisites and budgets.

   ```sh
   cargo xtask lab run ripgrep session,agents,warm-build macos-arm64 --local --against all --plan
   cargo xtask lab run tokio tree-2,tree-edit,tree-edit-again macos-arm64 --local --plan
   ```

2. Compare Cargo and Subrosa with Cargo plus sccache and Cargo plus Kache.

   ```sh
   cargo xtask lab run ripgrep session,agents,warm-build macos-arm64 --local --against sccache,kache
   ```

3. For a one-time comparison with MBX and Mitts, use `--against all` on the same command.
   Select all four tools together when you need the same Subrosa measurements.
   The driver records each executable digest and version. Each cold workflow gets its own cache, configuration and private services.
   The driver enables [incremental caching in sccache](https://github.com/mozilla/sccache/blob/main/docs/Rust.md) and executable caching in Kache.
   MBX uses a local cache. [Mitts](https://docs.rs/mitts/latest/mitts/) shares workspace crates between checkouts and fetches its own sources.

4. Select other workflows by name. Leave out compiler caches for dependency resolution.

   ```sh
   cargo xtask lab run ripgrep developer,requests linux-x64 --local --plan
   cargo xtask lab run ripgrep feedback,workspace,deps,native macos-arm64 --local
   cargo xtask lab run ripgrep fix-check macos-arm64 --local --plan
   ```

5. For `team`, set `SUBROSA_BENCH_TEAM` to `dir:/absolute/path`, one space and the public verifier.
   Use a signed team store with matching libraries.
   The lab only reads this directory. This measurement excludes cloud network latency.

Each elapsed time covers the command. Only `saved` edits a source during the command. Git switches finish before the command starts.
Before the timer, the runner ends all pending disk writes and reads the store and the outputs of the tool.
Thus the clean reference build of an earlier comparison delays no tool, and each tool starts with its files in memory.
`tree-edit` and `tree-edit-again` change the same source in checkout two. Each change has a new value and an independent clean check.
`tree-next` starts checkout three.

Select `developer` for one `saved` comparison. It starts with an empty build cache.
The first edit names a test and adds a warning. The second edit changes the program output.
Each tool must match clean Cargo on the formatted bytes, diagnostics, test results and product.
The control uses rustfmt on the same buffer. The formatter leaves the file unchanged.

Read each timed tool’s `0.stderr` for nanoseconds since the first edit finished.
The entries give the end of formatting, the check, the test, the second write and the build.
The check time includes delivery of the diagnostic. It gives no timestamp for the first byte.
One process tree includes the Python driver and all tool commands.

Select `requests` for three independent starts. Each start uses a fresh store and eight compiler jobs in total.
In `tree-1`, one client builds the edited source. In `tree-8-same`, eight clients build that source in private checkouts.
In `tree-8`, the first client gets the same edit. The other seven get distinct edits.
Each client must match its clean Cargo result.

For a source edit, read each timed tool’s `verification.log` for nanoseconds from the last write through the last output check.
The reports measure client time. The last client can exit before the service and the output checks finish.
The lab prepares the disk before the write for `developer` and `requests`.
Other workflows include disk synchronization in preparation. The command ends when the last client exits.
Sampling and counters include the disk scan. The output check reads each result in checkout order.
The separate clean Cargo comparison still decides whether to accept the measurement.

The session total sums the seven build commands after the first build. It excludes verification and preparation.
The error check records the first matching error line on standard error and the full command time.
The test inventory includes each package, harness, case and outcome.
Keep ripgrep 16's executable lookup unchanged. Its integration suite reads `CARGO_BIN_EXE_rg` and supplies its own fallback.
The test edit changes the input and expected filename.

The library consumer takes archive and metadata paths from each build's `compiler-artifact` messages.
For a release it follows the project's panic and link-time optimization settings. The consumer runs after timing.
The eight clean reference builds run together in separate worktrees. Each gets one job and must pass the same checks.

Private sccache and Kache services run outside the measured client tree.
Their raw client readings omit the service. The comparisons omit CPU, memory and I/O for these tools.
Inspect `cache.json` for the service statistics after a command. Those totals can span several commands.
The disk scan includes the private cache and all checkouts that the workflow retains.

## Compare with the last release

This check of the [pre-release](../CONTRIBUTING.md#release-subrosa) compares two release versions of `sr` with each other and with Cargo.
It needs a quiet machine with 8 CPUs and 16 GiB of memory.

1. Give the last release first. On Linux, start the command with the launcher, which delegates the counters.
   To measure one project, give `ripgrep` or `tokio` after the last release.

   ```sh
   cargo xtask benchmark last/sr --sr candidate/sr
   .github/run-with-memory --benchmark cargo xtask benchmark last/sr --sr candidate/sr
   ```

2. Read the medians that the command prints. `speed.json` in a new directory `benchmark_results/speed_*` keeps each sample.

The check measures seven steps on ripgrep and Tokio: a cold build, an unchanged build, a second worktree, one edit, five
worktrees at once, an unchanged check and a repeated test. The three tools take each step in turn after the same edit.
A step runs three times, and a step without a change 15 times. The three tools must give the same output.

| Compared with the last release | Limit | Platform |
| --- | --- | --- |
| CPU time | 10% more | Linux and macOS |
| Elapsed time | 10% more | Windows, because its CPU time has steps of 15.6 ms |
| Retained disk space | 10% more | All |
| Compiled packages and tests that run | None more | All |

The command fails when a row is above its limit in two runs. It makes at most three runs in 30 minutes. A later run repeats only
the work with a row above its limit, and without Cargo. When the time ends first, the command names these rows and passes.
Memory and the elapsed time on Linux are for information, because they vary more between runs.
The counters add up to 9 ms to the elapsed time of each command on Linux. Do not use these numbers as absolute times.

## Prepare a native host

1. Choose a quiet host with Python 3.11 or later, Git, the specified Rust toolchains and native libraries.
2. Use `linux-x64`, `linux-arm64`, `windows-x64` with MSVC, or `macos-arm64` on AC power.
3. Configure `~/dev-machines/dev-machine` and the [native lanes](../scripts/remote/lanes.sh) for remote runs.
4. Set `SUBROSA_BENCH_MAC` to a configured Mac target for a remote Mac.
   A single `macos-arm64` selection on that platform uses the local Mac.
   Add `--local` to include the current host in a multi-host run.
5. Check the maximum disk estimate against the machine volume. Use `SUBROSA_BENCH_MINUTES` to limit the host budget in minutes.
6. Run `cargo xtask lab run all all all` only after the selected hosts meet the plan.

Linux needs memory and I/O controller delegation. For local Linux runs, prefix the command with
`.github/run-with-memory --benchmark` and add `--local`.
The launcher reserves time for teardown. Check `~/dev-machines/dev-machine status subrosa` after cancellation.

The driver builds one release archive per host. To compare a local ancestor, set `SUBROSA_BENCH_CANDIDATE` to its full commit.
Set `SUBROSA_BENCH_ARCHIVE` to its archive with the adjacent `.revision` and `.sha256` files.
The driver checks both receipts and the version of the extracted executable.

`SUBROSA_BENCH_DIR` selects a local source cache. The default is `~/.cache/subrosa-bench`.
The driver uses the cache only when it contains the selected commit. Otherwise, it fetches that commit from the project repository.
For hd-lang, put the Node.js version from its `.node-version` on `PATH`. The build script uses Node.js to prepare the host.
On Windows x64, Cargo and the clean reference use the same `rust-lld.exe` as Subrosa.
The project receipt records the Node.js version for hd-lang and the linker digest on Windows.
Bun requires `SUBROSA_BENCH_BUN` with the [pinned generated inputs](../benchmarks/bun/README.md), patched vendor sources and `inputs.json`.
The receipt contains `revision`, `codegen` and `digests` in generated-file order.
A missing input blocks the project. Each other project keeps its original scope.

## Read and resume a run

1. Use the default directory or set `SUBROSA_BENCH_BASELINES` to a private directory for one plan.
   The default is `~/.local/state/subrosa/qualification/lab-<driver commit>/<plan digest>`.
2. Share `<host>/report.html` for offline browsing and `metrics.csv` for analysis.
   Use `report.md` for ranked changes. Use `commands.csv` for failures and reproduction commands.
   Keep raw logs private. They can contain local paths and compiler messages.
3. Inspect `setup-ns.json` for fetch, import and policy costs. These costs stay outside the source-ready measurements.
4. Inspect `result.json` and the two `measurement.json` files for the commands, input receipts, rebuilds and raw counters.
   The `rebuilt` lists exclude test runs and documentation steps. A Subrosa build action can run a build script.
5. Resume with the same selection, directory, executables, hardware and limits. A missing dependent can require untimed preparation.
6. Use a new directory after any input change. Keep incomplete records with the original run.

Time values use nanoseconds. Storage and memory use bytes. The clock spans the first launch through the last exit.
Each memory reading covers the simultaneous workload. The receipt names the counter and the sampling interval where applicable.
Linux uses cgroup I/O. Windows job transfers can include other I/O. macOS samples disk I/O and can miss short processes.
The disk sampler scans private homes, stores and outputs at one-second intervals. A short run can lack a peak sample.
An unavailable counter leaves a timing usable and coverage incomplete. A different valid resolution graph gets a separate result.

Changes use the selected baseline as the denominator. The default baseline is plain Cargo.
Differences up to 10% in either direction count as ties.
A slower edit can still miss parity. One pair gives no estimate of variation.

The documentation check compares all public HTML. It omits the private `.subrosa/base` cache.
In a multi-crate build, the last rustdoc writer can change `data-current-crate` in `help.html` and `settings.html`.
The check accepts an empty value or the name of a documented crate. All other bytes must match.
The driver keeps the original page digests in `html.json` and both shared pages in `shared.json`.

### Resource targets

For each verified pair, Subrosa aims to use at most 110% of the baseline for each resource.
The reports compare CPU time, peak memory, retained storage, sampled workspace peak, bytes read and bytes written separately.
The summary flags increases above 10%, increases from zero and missing readings, even when Subrosa finishes faster.
An increase from zero has only an absolute change. A missing reading leaves that target unavailable.
The existing time targets still apply. A resource miss does not block a release.

1. Compare the same host, project and command. Check the counter method and absolute change before investigating a percentage.
2. Separate the first repeat from later repeats. The first can save file timestamps that the filesystem can now distinguish.
3. Verify current inputs, policy and outputs on every repeat. Once the evidence stabilizes, expect no state replacement or artifact copy.
4. Keep the required evidence fixed and increase unrelated saved history. Check for extra reads, allocations and writes.
5. Use a separate trace to locate work in resolution, policy, planning, scheduling, execution, storage or publication.
6. Report costs that the trace cannot explain. Overlapping durations cannot establish CPU time.

## Separate controls and compatibility checks

These commands are not part of the plan.

```sh
cargo xtask lab observer ripgrep
cargo xtask lab deep hd-lang
cargo xtask lab study --count 10
cargo xtask oracle --corpus
cargo xtask oracle --worktree-paths --corpus --work DIR
cargo xtask oracle --plan-only --large
```

The four-edit hd-lang control accepts `--from hd_diag`. The registry study compares builds across worktrees.
The compatibility oracle uses its own project selection. For projects without an upstream lock, `locks/` supplies the pinned lock.
The path oracle checks shared outputs for paths from another worktree. The large plan oracle compares compilation plans without compiling.
