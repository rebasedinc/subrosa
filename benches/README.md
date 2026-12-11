# Benchmarks

This page explains the Cargo baselines and the micro-benchmarks. `xtask/src/bench.rs` is the only definition
of the corpus and the scenarios.

```sh
cargo xtask bench host                                   # print this machine's fingerprint
cargo xtask bench cargo                                  # every project, its own scenarios, one trial
cargo xtask bench cargo --project ripgrep --trials 3     # a subset
cargo xtask bench micro                                  # model/ micro-benchmarks
cargo xtask bench build <workspace> <store> <trace>       # one release build and its process trace
```

New runs write to `benchmarks/raw/<host>/`. The [v0.1 benchmark report](../benchmarks/README.md) lists each completed phase and its resource use.

- `host.json`: the machine.
- `<project>.jsonl`: one `run` record for each measured command, then one `summary` for each scenario.
- `micro.jsonl`: the micro-benchmarks.

Set `SUBROSA_BENCH_BASELINES` to select the parent directory of the host records for both measurements and reports.

### Run one native benchmark in CI

1. Select a product commit from the history of the workflow branch.
2. Dispatch the native benchmark with one platform and one workload.

   ```sh
   gh workflow run benchmarks.yml --ref main -f sha="$(git rev-parse 'subrosa-v0.1.0^{commit}')" -f platform=linux-x64 -f workload=cold-iggy
   ```

3. Open the native benchmark run and download its measurement artifact. Read `steps.jsonl` for exit codes and `host-run.json` for unreached commands.

Select `workflows`, `cold`, or `cargo` to run one group. A full run builds both archives once and measures the three groups on separate hosts.
Each host retains its completed measurements when a command fails. A single command uses the same inputs as its group.
The workflow branch supplies the harness. The selected product commit supplies the native executable and the model, runtime, and engine benchmarks.

Paired builds use each project's pinned compiler and committed compiler flags. The Wasmtime native build selects `wasmtime-cli`. Its workspace also contains a WebAssembly-only adapter.
The Linux Iggy build requires the development files for hwloc 2.x.
The Windows Iggy build uses the static MSVC library and pkgconf from the runner's pinned vcpkg ports.

Stock Cargo reports a linker limit in the full Windows Bevy workspace and a compiler error in Iggy's Kafka gateway.
The earlier driver suppressed Zed's static runtime flag on Windows. The cold-build counts exclude runs that suppressed applicable project flags. [Windows diagnostics and cold-build coverage](../benchmarks/raw/2026-12-10/additional/follow-up.md#cold-builds-against-cargo)

### Compare test scheduling on five projects

Run `cargo xtask lab fresh-tests --runs 2 --against /path/to/previous/sr zed`.
Use `uv`, `ripgrep`, `tokio`, or `semver` to select another pinned project.
Set `SUBROSA_BENCH_SR` to the candidate release binary.

The native workflow uses `3a6f697` as its Windows scheduling baseline. Earlier binaries include a temporary compiler-service endpoint in whole-environment test keys.
The Linux baseline is `d64127b8`. Set the workflow input `baseline` to a full commit ID to reproduce another comparison.

Each revision gets five worktrees, a private store, and its own admission service.
Setup builds the selected packages and saves their test results before timing starts.
The lab times unchanged tests, test verification with one job, and five concurrent commands.
The concurrent commands run two builds, two checks, and one test verification.
One build and one check receive the same source edit before each trial. All five commands use their default job counts.
The two trials reverse the order of the binaries. Both binaries must report the same named outcomes.
The lab records the native memory counter for each workload and the scope of the CPU counter.
The concurrent trial starts the admission service inside the measured workload.

Run the comparison on each native host. Record both source revisions, executable digests, raw pairs, and command logs.
Run `cargo xtask explore` separately to check the subrosa admission model with Loom.
Relative paths start at the repository root.
On a retained host, select a directory under `benchmark_results/` so that the next source sync preserves each turn.

The paired lab builds the release `sr` by default. Set `SUBROSA_BENCH_SR` to a prebuilt executable to measure that binary.
Each record includes its version and BLAKE3 digest.

## Quick daily benchmarks

[Current wall time, CPU, memory, and disk measurements](../benchmarks/README.md)

Run one pair per missing daily workflow and host during development. Use one machine for each supported platform.
Run the platforms concurrently. Run the workflows in sequence on each machine.

1. Read the saved host records and the outcome of each command. Match the project, workflow, build settings, and tools.
   Keep the candidate and machine with each result. Reuse a completed comparison when its measured inputs still apply.
2. Run `cargo xtask lab quick --list` to list the twelve workflows and their projects.
3. Run `cargo xtask lab quick WORKFLOW` once for each missing workflow. For example, `cargo xtask lab quick test` measures semver.
   The lab uses the primary comparison tool and the default dependency settings. The release case selects the release profile.
4. Set `DEV_MACHINE_MAX_LEASE_MINUTES` to `120` for a Linux lease or `135` for Windows.
   Allow 120 minutes on macOS. Include setup and collection in each limit.
   Save each completed command and its raw records as it finishes.
   After a source correction on a retained DevMachine host, check that `git status --porcelain` gives no output.
   For the next command, set `DM_SOURCE_REVISION` to the output of `git rev-parse HEAD`.
5. Reserve five minutes for collection and teardown. At the deadline, stop the queue, retain the current log, and release the machine.
   Record the unfinished workflow and its cause.
6. Report wall seconds, workload CPU seconds, peak MiB, device writes where available, and the memory counter.
   A single pair gives an observation. Repeated trials and separate profiles belong to a specific later investigation.

When all twelve workflows need measurements, run this Bash block once on each prepared host.
On Windows, use Git Bash. The loop stops at the first failed command.

```bash
set -e -o pipefail
logs=$(mktemp -d)
cargo xtask lab quick --list | while IFS=: read -r workflow recipe; do
    cargo xtask lab quick "$workflow" </dev/null 2>&1 | tee "$logs/$workflow.log"
done
cargo xtask bench report
echo "Command logs: $logs"
```

Save the command logs with the host records. The sample lines contain the device-write counter for each tool and trial.

Use AC power on macOS. On Linux, use CPUs 2 through 7 in the delegated memory cgroup.

## Reference hardware

The five-client target uses an Apple M1 Pro MacBook Pro (`MacBookPro18,3`) with 10 cores and 16 GiB on AC power.
The December 7 run used macOS 27.2.1. The current report gives the operating system, memory, and CPU allocation for each host.
[Measured hardware and software](../benchmarks/README.md)

## Corpus

The corpus holds well-known third-party projects at upstream releases. It holds none of the owner's projects,
so no result can favor them.

| Project | Release | Revision | Shape | Scenarios |
| --- | --- | --- | --- | --- |
| `semver` | 1.0.28 | `7625c7aa3f0e8ba21e099d1765bcebcb72aa8816` | Small single crate | Planning, build |
| `image` | 0.25.10 | `76e57184f22772dad1138e96954e57945406b15e` | Large single crate with many dependencies | Planning, build |
| `serde_json` | 1.0.151 | `de8500740cdcabffb9734f503e4889def823cf10` | Single crate with dependencies | Planning, build |
| ripgrep | 15.2.0 | `e89fff89ac9af12e8d4ce9d5fd07beb408ca730f` | Mid-size workspace, binary | Planning, build |
| tokio | 1.53.1 | `75fef53d0a8590c2d1dbb63672aa7b7d1ef51155` | Mid-size library workspace | Planning, build |
| uv | 0.12.23 | `46b84fd0bfec23b72f29e8e2185ba68a65052f48` | Large application workspace | Planning |
| bevy | 0.19.1 | `b56fc29d3016e641754765244b5ba3f9cc504671` | Large workspace, many dependencies | Planning |
| wasmtime | 49.0.2 | `3c8a3e79aa3188a1a12b3aebbaa097abccceac92` | Very large workspace | Planning |
| zed | 1.22.0 | `76659a55a8c10ed355a070f8764a0b1733e3c115` | Very large application workspace | Planning |
| iggy | server-0.9.0 | `71f29618ba04917fded0ef5cd085c206fef0ee49` | Large service workspace | Planning |
| Generated | `ws-100`, `ws-1000` | — | Synthetic monorepos (`cargo xtask fixtures generate`) | Planning, build |
| Generated | `ws-10000` | — | Synthetic monorepo | Planning |

The oracle corpus (`cargo xtask oracle --corpus`) is the 24 projects of task 4.13 and sqlx 0.9.0, each at a release
tag that `bench.rs` pins: `serde_json`, ripgrep, tokio, serde, clap, hyper (`full`), reqwest, axum, rustix, nix,
getrandom, cfg-if, thiserror, darling, tracing, rusqlite, rustls, rustls-ffi, BLAKE3, rand, itertools, scopeguard,
winapi, rust-analyzer, and sqlx. axum takes `main` of 2026-10-11, because the workspace of its 0.8.9 release holds
examples that link `libpq`. Each checkout uses the lockfile of its upstream revision.
For revisions without a lockfile, `benches/locks/<name>-<revision>.lock` supplies the exact dependencies.
These locks use the corpus cutoff of 2026-10-14. The SQLx lock uses the registry index at
`03aef0396747a89b5829d8e23edc2d1ab27614e1`, when `crypto-bigint 0.7.5` was available.

Run `cargo xtask oracle --worktree-paths --corpus --work DIR` to check outputs shared across two worktrees.
Corpus projects build their locked default members with the oracle compiler. A project directory uses its own compiler.
The trace identifies which outputs the second worktree takes from the first.
The oracle scans their bytes, including debug information, for both spellings of the first worktree's path.
Each hit names its producer action, file, and byte offset. A shared hit fails the check and keeps both worktrees.

The plan-only corpus (`cargo xtask oracle --plan-only --large`) is the 11 projects of task 11.15. This mode compiles
nothing and runs no build script. It compares the compiles of `sr build --plan` with the compiles that Cargo starts
when its rustc wrapper compiles nothing. The comparison takes the features, cfgs, check-cfg, profile settings, extern
names, and variables of each crate in each context. uv, bevy, wasmtime, and zed come from the corpus above. `LARGE` in
`bench.rs` pins the other seven. The bench, the lab, and the registry snapshot leave them out:

| Project | Release | Revision | Shape |
| --- | --- | --- | --- |
| rust | 1.100.0 | `0ef1bc386059596dada8fb65b50425aab2ea637a` | Root workspace of the compiler and its tools |
| servo | v0.8.0 | `4e136d8ef31b7c4748fbfac606ca463f3efd7537` | Very large browser engine workspace |
| polkadot-sdk | polkadot-stable2609-2 | `9448fe4f252936d241b8d2663506813b884f94f3` | Very large blockchain workspace |
| agave | v4.4.1 | `5bb304027fe1a166b02cb26dc8c161593f416fca` | Very large validator workspace |
| deno | v2.9.8 | `fe7ed012d92c642fd8e5607ac5a45d517538b5c5` | Very large runtime workspace |
| ruff | 0.17.6 | `a7ba68b4919e56b6af949a42b2da38fe4eec67a9` | Large tool workspace |
| polars | rs-0.55.2 | `d7488c71ecfbc77790292ff5b365b991c08380ce` | Large library workspace |

The plan-only comparison has these limits:

- A plan holds nothing that a build script prints: no cfg, no variable, and no link argument of a build script.
- A plan holds no jobserver, so the comparison leaves out `CARGO_MAKEFLAGS`.
- The profile settings are `opt-level`, `debuginfo`, `debug-assertions`, `overflow-checks`, `panic`, and `strip`. The
  comparison also checks explicit `-C lto=off` on optimized units. Named profiles check each LTO option. Other
  options of build speed and file layout stay out: `codegen-units`, `incremental`, `embed-bitcode`, and
  `split-debuginfo`.
- rust is its root workspace as Cargo plans it. Bootstrap (`x.py`) gives the compiler flags, features, and cfgs of its
  own, and it builds `library/` as a workspace of its own. The comparison takes neither.
- The plan comparison uses the committed tree of the project.
  The build workflows also check out each pinned Git submodule before they measure either tool.
  Wasmtime builds require the `wasm32-wasip2`, `wasm32-wasip1`, and `wasm32-unknown-unknown` standard libraries. The native benchmark workflow prepares these targets.

The generated workspaces have fan-out 4 and 3 features. Checkouts are in `~/.cache/subrosa-bench/`
(`SUBROSA_BENCH_DIR` overrides it). This location is outside this repository, so Cargo never reads its workspace,
configuration, or toolchain file. A project's `target/` is removed when its run ends.

Each project checks with the same command, with no flags or components for one project. `syn` left the corpus
for this reason: its test suite compiles only with `--all-features` and the `rustc-dev` component.

## Conditions

Measure a concrete cost risk or performance claim. Unrelated changes need no benchmark.
Before measuring, state the practical effect size, trial budget, and stopping rule.
Use a quiet host with no competing builds, tests, fuzzing, or profiling.
Retain raw results and uncertainty. Report an inconclusive result when noise hides the effect (Paired measures,
noise floor). Do not rerun until a preferred result wins.

- **Plain Cargo.** Every measured command sets `RUSTC_WRAPPER` and `RUSTC_WORKSPACE_WRAPPER` to empty. This
  overrides a compiler cache in `~/.cargo/config.toml`. No `CARGO_TARGET_DIR` is inherited.
  The benchmark removes ambient compiler flag variables so Cargo reads the flags in the project's configuration.
- **Toolchain.** A project's own `rust-toolchain.toml` (or legacy `rust-toolchain`) if it has one. Otherwise,
  the nightly this repository pins. Every record names the toolchain. Micro-benchmarks always use the pinned
  nightly, in the same environment as `cargo xtask ci`.
- **Network.** Dependencies are fetched before the first timed run. Every command runs `--offline --locked`.
- **Check.** `cargo check --workspace --all-targets --locked --offline`.

## Paired measures

`cargo xtask lab` runs a base tool and subrosa in turns. The base tool is Cargo, or the tool of `--against TOOL`.
Each turn gives the ratio of the wall times and of the CPU times of the two tools. A ratio above 1 means that subrosa
took less. A measure reports the median and the range of these ratios. Each gate compares the median with the floor
of its row of overview §16.2: 10 for a warm no-op, a second worktree, and a branch switch against Cargo, 2 for bytes
against Cargo, and 1 (no slower) for each other gate. The last lines of a run give the geometric mean of the median
ratios of its gates, and each gate below its floor. The mean is for the public summary. It never replaces the gate of a
measure.

- **Noise floor.** An A/A run measures two copies of one binary in the same turns. The range of its ratios is the
  noise floor of that measure on that host. A ratio inside the noise floor is inconclusive. On 2026-11-21, two
  identical binaries differed by 1 to 2% on the Mac.
- **Before and after.** `--against` with the `sr` of another revision measures a change. Build that `sr` in a worktree
  of the revision.
- **CPU set (Linux).** `taskset -c <set> cargo xtask lab ...` runs each tool on one fixed set of CPUs, and the first
  line of the run records the set. Use a set only where an A/A run with it shows a lower noise floor than without it.
  On aws-linux-x64 (8 vCPU), `taskset -c 2-7` narrowed the A/A range of the edits of ripgrep from 0.805 to 1.140 to
  0.967 to 1.095 (2026-11-22), so a Linux measure there runs under it.

Build the control binary in the same environment that the lab uses.

```sh
bench_dir=$(mktemp -d)
cargo xtask lab capture "$bench_dir/prepare.json" "$PWD" -- "$(rustup which cargo)" build --release --locked --bin sr
cp target/release/sr "$bench_dir/sr-copy"
SUBROSA_BENCH_SR="$bench_dir/sr-copy" cargo xtask lab build --runs 10 --against "$bench_dir/sr-copy" ripgrep
```

## Workflow CPU and memory

A lab trial starts its clock at the first client launch and stops it at the last client exit.
The lab reads host disk and network counters once around the trial.
The clock excludes these probes, output decoding, and report generation.
The process counters cover the clients and their workers. Five clients share one measurement window.
CPU seconds add across cores, so a parallel build can use more CPU seconds than elapsed seconds.
Services that already run outside that workload have separate resource use.

| Host | Total CPU | Peak memory |
| --- | --- | --- |
| Linux with delegated cgroup v2 | User and system CPU in `cpu.stat` | `memory.peak` of the trial, including charged file cache |
| Linux without delegation | CPU of clients and descendants that they waited for | Sampled sum of anonymous resident memory, shared resident memory, and swap |
| Windows | User and kernel CPU of the outer Job Object | Peak committed bytes of that job |
| macOS | CPU of clients and descendants that they waited for | Sampled sum of physical footprints |

On Linux the lab first tries the current cgroup. On a delegated host, `SUBROSA_BENCH_CGROUP` can name the delegated directory for trials.
Use the same CPU and memory limits for the driver and each trial. The lab creates one private group per trial.
An explicit group that cannot start kernel accounting fails the trial.
The lab reads the counters when the last client exits. It waits until the latest client deadline for the kernel to report an empty group.
A cached page keeps its original cgroup charge until the kernel releases it. Record the cache state for each comparison.
[Linux memory ownership](https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-ownership)

The Unix sampler follows children across process groups. It checks process birth times before reusing a PID.
The nominal interval is 25 ms. Each scan reads the processes in sequence. Short peaks can fall between scans.
The peak of a sample is an estimate. A failed footprint reading for a live worker makes the peak unavailable.
Compare memory only on the same host with the same method.
The separate sccache server does the compilation. Its CPU and memory totals are unavailable in the client trial.

Run the controls on each host before its daily measures.

1. Run the identical-binary A/A comparison to measure ordinary variation.
2. Run `cargo xtask lab observer --runs 5 ripgrep` with the same host settings.
3. Compare the paired wall and CPU ratios with the smallest change that the row claims.
4. Record an inconclusive result when the controls cannot resolve that change.
5. Run diagnostic profiles separately from the published trials.

The observer control alternates collection off and on for the same release binary.
It measures a warm no-op and cold builds with one and five clients.
The off setting uses passive CPU accounting from waits on Unix and each client job on Windows.
It skips the trial group, memory collection, and host probes.
The report prints the median and range of the off/on ratios. It marks a CPU control inconclusive if the range exceeds 1% in either direction.
A control needs at least two complete pairs for that check. A ratio below one means the collector increased the cost.

For a prepared corpus build, run `cargo xtask lab capture FILE DIR -- PROGRAM [ARG...]`.
It runs the command in `DIR` and writes the same raw workload counters to `FILE` after a successful exit.
Keep this file with the candidate, corpus revision, and host settings.

## Daily workflows and competitors

Each row of 11.14 is one command. A tool on the `PATH` joins the measures against Cargo (sccache, Nextest, and cargo-llvm-cov). Each other tool is the path of `--against`, and the first word of its `--version` names it. `~/machine`
installs each tool at the version that the owner approves, and each record names the version of each tool.

| Daily workflow (11.14) | Command | Base tools |
| --- | --- | --- |
| Warm no-op, edit, cold, and clean rebuild | `lab check NAME`, `lab build NAME`, `lab edit` | Cargo, sccache, `--against` mbx, Blaze, huacnlee/cargo, Mitts |
| Cold workspace build with a named profile | `lab build --profile PROFILE NAME` | Cargo or another `sr` |
| Ten consecutive commits | `lab replay NAME` | Cargo, `--against` mbx, Mitts, or another `sr` |
| A test run with no change, cold, and no reuse | `lab test NAME` | Cargo, Nextest, `--against` Blaze |
| A second worktree and a branch switch, and bytes | `lab worktree NAME...` | Cargo, sccache, `--against` mbx, huacnlee/cargo, Mitts |
| A warm `sr doc` | `lab doc NAME` | Cargo |
| Affected build packages after one edit | `lab since NAME` | subrosa with explanations off and on |
| Coverage (8.12, 12.8) | `lab coverage NAME` | cargo-llvm-cov |
| Concurrent clients (8.4) | `lab agents --clients N NAME...` | Cargo, `--against` mbx, huacnlee/cargo, Mitts |
| Fresh locks for all imported workspaces, with their differences | `lab lock NAME` | Cargo |
| The local views of the homepage card, one run each | `lab hero [VIEW...]` | Cargo, sccache, Kache, mbx, Mitts, Nextest ([views](../benchmarks/hero/README.md)) |
| Reuse after a change of an input that the build does not declare | `lab stale` | Cargo, sccache, Kache, Mitts, and each of mbx, Forge, and Flint on the `PATH` |
| Top crates in 12 worktrees each, cold, with subrosa as a trial | `lab study [--count N]` | Cargo, Mitts |

For a separate cargo-fuzz workspace, Cargo generates its second lock with the same cache.
subrosa generates both locks in one command. Each turn starts with empty caches and no locks.

- **Equal work.** Each tool takes the flags, features, toolchain, and cache state of subrosa. huacnlee/cargo builds with
  LLVM, one front-end thread, and the debug information of Cargo. Mitts shares the units of the workspace across
  worktrees (`MITTS_SHARE_WORKSPACE_CRATES=1`), as subrosa does. Blaze uses its own compiler and can compile functions on first execution.
  The lab reports Blaze under its own defaults. It gives each trial a private home with the released toolchain records.
  subrosa uses the corresponding stock nightly. Use `--own-defaults` to measure another tool with its defaults.
- **Trials.** `lab stale` and `lab study` run subrosa as a trial: `sr` in a Cargo checkout with no `subrosa.toml`
  and no import. A new user meets the trial first. Each other measure imports the project outside the timer.
- **Stale reuse.** Each case of `lab stale` is a generated project whose build script or proc macro reads a file, a
  variable, or the commit without a declaration. Each tool runs the case, the input changes, and the tool runs it
  again. A run of Cargo with an empty target directory gives the expected output. The record counts the wrong results
  of each tool. A wrong result of subrosa fails the run.
- **Top crates.** `lab study` takes the crates of the compatibility list that built as under Cargo in the least time.
  Each tool fetches outside the timer, then builds 12 fresh worktrees of the crate at once, offline. The record gives
  the wall time, CPU time, compiler starts, device writes, and peak memory of each tool. Cargo reports newly built artifacts.
  subrosa counts compile starts from the action plan. Mitts supplies its own compiler counter. Linux also reports process writes and cancelled writes.
  Device writeback can cross the boundary between prefetch and build. A miss is a crate where subrosa took more wall time than another tool.
- **Affected packages.** Stock Cargo builds the workspace. subrosa imports the project, commits the import, and builds the workspace.
  The lab measures preparation separately. After one edit, both subrosa plans must identify the edited path and the workspace packages Cargo recompiles.
  The timed pair measures the cost of the plan with explanations off and on.
- **Disposable worktrees.** `cargo xtask lab disk --worktrees 2` builds the tests of two distinct Tokio commits with a 512 MiB store.
  Each commit changes the Tokio library. Each checkout stays on disk through the last store scan.
  The lab records free bytes every ten seconds, build times, store statistics, and the distinct bytes of Cargo's declared integration tests.
  After each build, `sr store gc` waits for the sweep that the close started. With each build idle, the store must hold at most its budget and 5% of it (disk promise 2).
  Each compiler result identifies a new executable or one reused from the preceding commit.
  A failed build or disk check keeps the worktrees and the build output. Set `SUBROSA_BENCH_DIR` on the filesystem under test.
- **Worktree storage.** The disk target compares workspace targets and build stores. Per-file allocation counts each hard link once.
  On APFS, the physical measurement also counts each shared extent once. A separate total includes each tool's private package home.
- **Worktree diagnostics.** After timing, `lab worktree` and `lab agents` add one unused variable to a workspace library in the second checkout.
  A separate Cargo check must report the warning. Each tool builds every checkout and must report the warning only in the second.
  The shared-target Cargo clients use the same target directory for this check. A failed check keeps the worktrees and rejects the times.
- **Commit replay.** Each tool builds the ten first-parent commits before the release pin in order, oldest first.
  Each tool keeps one checkout and its build outputs. Both tools build the locked workspace.
  Each step prints its toolchain channel and lock digest. The record names the first Cargo version.
  An unavailable compiler stops the replay and identifies the affected commit.
  When a commit lacks a lock, Cargo updates the workspace entries of the corpus lock before import.
  The lab publishes each build time and their sum. Setup and import run outside the timer.
  A build failure keeps both worktrees. Use `--against` with the same `sr` to measure the noise floor.
  The Linux record includes ten commits each for ripgrep and Tokio, with two identical-binary trials per project.
  The Mac record compares the same commits with Mitts 0.5.10 on macOS 27.2.1.
- **Archive reuse.** The cold fetch starts each tool with an empty Cargo home. Project Cargo configuration still applies.
  Cargo finds the workspace of each imported manifest and fetches each workspace with `--locked`. The workspaces share one Cargo home.
  The next pair uses the Cargo home from the successful fetch. subrosa starts with an empty store.
  Both tools can reach the origin for a missing archive. The lab publishes the warm pair without a speed requirement.
- **Device writes.** The sample output records the bytes written to the whole device during the command.
  Linux reads the block device of the trial. macOS reads each block storage driver, and Windows each physical disk.
  On Linux, put `TMPDIR` and `SUBROSA_BENCH_DIR` on the same block device. Keep the host quiet.
  Other processes can write during the sample. Buffered writes can finish later.
  Concurrent clients share one measurement window. A missing counter gives no measurement.
- **Records.** Each run appends one record of each measure to `benchmarks/raw/<host>/lab.jsonl`. A record holds the
  command, the revision, the version of each tool, the mode, the floor, and the raw costs of each turn. Times are in
  nanoseconds, and sizes in bytes.
- **Tables.** `cargo xtask bench report [HOST...]` prints tables by host and candidate with a link to the raw trials.
  Save the report beside the host directories and share them together. For the default location, use
  `cargo xtask bench report > benchmarks/raw/report.md`.
  Each workload row gives the trial count, CPU seconds, and peak MiB for each tool.
  It names the counters and gives the median and range for each value.
  A missing reading or a change of memory method within one tool gives no aggregate for that metric.
  Older records retain their timing tables. Only records with workload accounting supply the resource tables.
  The report excludes diagnostic traces. Put external profiler runs in a separate results directory.
- **Limits.** A clone shares its blocks, and the allocated bytes count it twice, so the line of a workload also gives the bytes that
  the volume lost. Mr. Boxington's own six-job workload (Aube) stays outside the lab: it needs CMake and its own
  checkout.

## Resolver against PubGrub

Campaign 6.5 (`tools/resolve-compare`) resolves each published version as a root with subrosa and the pinned Cargo. Its
summary names the commit of its index. The PubGrub comparison of 11.14 joins its roots with the output of
`pubgrub-crates-benchmark` at that commit:

```sh
# in a checkout of pubgrub-crates-benchmark whose `index` is a clone of the crates.io index
cargo run --release -- --commit <index commit> --with-solana --mode pub --threads <threads of the campaign>
# in tools/resolve-compare
cargo run --release --locked -- pubgrub <campaign output> <out_with_solana_index_hash_XXXX.csv>
```

## Scenarios

| Scenario | Group | Start state (not timed) | Timed |
| --- | --- | --- | --- |
| `metadata` | Planning | Registry warm | `cargo metadata --format-version 1` |
| `locked-resolve` | Planning | Registry warm, lockfile unchanged | `cargo fetch` (resolution against the lock) |
| `check-cold` | Build | `cargo clean`, registry warm | check |
| `check-noop` | Build | The same check just passed | check |
| `check-edit` | Build | Warm, then one code line added to a leaf crate | check |
| `second-worktree` | Heavy | First worktree built, and a new worktree of the same revision | check in the new worktree |
| `concurrent-5` | Heavy | Five new worktrees | five checks at once |

Every project runs the planning scenarios. A project with an edit file also runs the build scenarios.
`check-cold` runs once, first, because it removes the build output that the other scenarios share. Each other
scenario runs `--trials` times: once by default (CONTRIBUTING.md, Long gates). The order rotates by one each trial, so
drift (thermal state, caches) spreads across scenarios.

The heavy scenarios run only by name (`--scenario`). Part 5.12 runs them, interleaved with subrosa, on equal work.
For Cargo, `second-worktree` is a cold check in a new directory.

Each summary gives the minimum, median, p90, maximum, and median absolute deviation of wall time. It also gives
two memory figures:

- `max_process_rss_bytes`: the largest peak RSS of one process, usually the largest `rustc`. `/usr/bin/time`
  reports it from getrusage's `ru_maxrss` for children.
- `peak_tree_bytes`: for `concurrent-5` only. The five checks run as one process tree under one parent, and
  `sys::process` measures that tree as machine admission does. So it is the peak of the sum of the
  five checks. The five-agent memory gate uses this figure.
- `tree_measure`: the measure of `peak_tree_bytes` on the host. On Linux, it is the charge of a delegated cgroup
  (`cgroup-charged-kernel`), or else the sum of the footprint of each process (`tree-rss-sample`). On macOS, it is
  the sum of the footprint of each process (`tree-rss-sample`). On Windows, it is the commit of the job of the tree
  (`job-committed-kernel`).

CPU time (`user_ns`, `sys_ns`) comes from `/usr/bin/time`. It is the sum over the whole process tree.

**File-operation counts are not recorded.** On macOS they need root (`dtrace` or `fs_usage`). Every record has
`"file_ops": null`. A Linux host can count them later with `strace -c -f`.

## Micro-benchmarks

`benches/model.rs` measures these operations:

- Build an interner and look up names in it.
- `BitSet` union and iteration.
- CSR construction.
- A full affected closure over a workspace graph of 10,000 nodes and 40,000 edges.

Each row runs in batches of at least 20 ms. It records the fastest, median, and slowest of 15 batches
(`min_ns`, `median_ns`, `max_ns` for each iteration) and the rustc commit that built it. Each result is checked
once before timing, so a wrong answer fails the run. Cite the median with its range.

`cargo xtask bench engine <workspace>` measures release queries with one and five operations on one runtime.
It reports cold and warm time, maximum poll time, future-drop time, and root cleanup time.
Cancellation samples drop pending operations after 16, 256, and 4096 root polls. Completed operations keep their result.

`cargo xtask bench build` runs one release build through the production executor. It leaves the store in place.
Its first JSON line gives the benchmark PID, so a caller can retain a process handle for CPU accounting.
Its final line gives elapsed time, executed actions, and input counts. The trace gives each child tree's CPU time.
For a cold comparison, seed each store with the tracer first. Alternate traced and untraced builds of identical inputs.

## Linux tracer profiles

The tracer runs inside compilers and their children. Record the command and its descendants with Linux `perf`.
Keep the loaded `libsr_tracer.so` at its recorded path. Use the source revision and Rust toolchain that built it.

```sh
symbols=$(mktemp -d)
bash benches/linux-tracer-symbols.sh /absolute/path/to/libsr_tracer.so "$symbols"
perf report --stdio --no-children --symfs "$symbols" --dsos libsr_tracer.so \
    --sort comm,dso,symbol --show-nr-samples --percent-limit 0 -i perf.data
```

The helper checks the bytes, file offsets, and virtual addresses of every executable segment before installing function symbols.
The report includes compiler threads. Use an ordinary `dist` executable for elapsed-time comparisons.
