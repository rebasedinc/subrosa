# Benchmarks

Run one comparison per phase on each native host. Keep the raw observations and publish the results with their limits.
The [v0.1 report](../benchmarks/README.md) uses the previous protocol. Use its driver revision to reproduce those measurements.
The release comparisons cover the workflows below. A new feature also needs a real example and an independent check of its result.

## Quick daily benchmarks

The full release suite has 18 commands. Each command can measure several different phases.
Use one host each for Linux x64, Linux ARM64, Windows x64 and macOS ARM64.

| Command | Question | Check |
| --- | --- | --- |
| `observer` | What does collection cost on a warm no-op and on one or five cold ripgrep clients? | Compare the same binary with collection off and on. The two collected cold runs also show scaling in one worktree. |
| `worktree` | How fast does ripgrep build cold, unchanged, in a second worktree, after edits, after a branch switch and after deleting the target? | Run each executable. Check the statistics after each edit and undo. Check warning isolation. |
| `hd-lang` | Does an unchanged build, a command edit or a syntax edit cause a regression? | Check the diagnostic and generated files against a clean Cargo build. |
| `check` | What does ripgrep cost to check cold, unchanged and after a source edit? | Apply the same statistics patch to both checkouts. |
| `test` | What does semver cost to test cold, unchanged, without reuse and after an edit? | Check all ten named cases of `test_version`. Change both the display code and its assertion. Use the warm Cargo time once. |
| `agents` | What do five simultaneous cold builds cost? | Give each tool five separate ripgrep worktrees. A warning in one must stay there. |
| `doc`, `release` | What do cold and warm documentation builds and an optimized build cost? | Build the locked ripgrep workspace. |
| `fresh-uv` | Did test scheduling regress since the last release? | Compare cached and verified `uv-pep440` cases and a mixed five-worktree run. Require identical named outcomes. |
| Nine `cold-*` commands | Does cold development build time depend on project size or workload? | Build the [same native products](#corpus) on each host. The first worktree supplies the tenth cold build. |

### Run one native benchmark in CI

1. Select a clean driver revision and a qualified candidate commit. Use the same pair on all hosts.
2. Read `cargo xtask lab quick --list` for the Cargo comparisons and the observer control.
3. Choose `all`, `workflows`, `cold` or one exact command name. The driver adds `fresh-uv` to `workflows`.
4. Dispatch [Native benchmarks](../.github/workflows/benchmarks.yml) once per Linux and Windows platform.
   The platform names are `linux-x64`, `linux-arm64` and `windows`. Each dispatch uses one machine.
   The job limits are 120 minutes for Linux and 135 minutes for Windows. Setup and collection share these limits.
5. Run the same [driver](../.github/benchmark-host.py) once on a quiet Mac on AC power. Keep the output outside the checkout.

```sh
python3 .github/benchmark-host.py --sha "$(git rev-parse HEAD)" --workload all \
  --minutes 120 --out "$HOME/.local/state/subrosa/qualification/bench-$(git rev-parse HEAD)-macos"
```

6. Read `raw/report.md` and `host-run.json`. Keep the command logs, `steps.jsonl`, `binaries.json`, host settings and raw measurements together.
7. Report each failed or unfinished command. Run only a missing command when its blocker clears. Keep all valid results.

The driver checks each release archive, executable digest and revision. The scheduling baseline defaults to `subrosa-v0.1.0`.
Use a full commit ID for the optional `baseline` input. Only `fresh-uv` needs the earlier archive.
Its mixed phase runs two builds, two checks and one test verification. One build and one check receive the same change.
The two single-client test phases use one job. The mixed phase uses the default job count.

To investigate one case locally, use `cargo xtask lab quick hd-lang` or another listed name.
Use `cargo xtask lab fresh-tests --against /path/to/previous/sr uv` for scheduling.
Set `SUBROSA_BENCH_SR` to select the release binary. Set `SUBROSA_BENCH_BASELINES` to a new output directory.
Generate a local report with `cargo xtask bench report [HOST...]`. Keep it beside the host directories.

## Reference hardware

The five-client target uses an Apple M1 Pro MacBook Pro (`MacBookPro18,3`) with 10 cores and 16 GiB on AC power.
The December 7 run used macOS 27.2.1. The current report gives the operating system, memory, and CPU allocation for each host.
[Measured hardware and software](../benchmarks/README.md)

## Corpus

The release suite covers small libraries, services, command-line programs, a game engine, a compiler and a desktop application.
The sample supports claims about these projects and configurations. It gives no Rust-wide average.
[`xtask/src/bench.rs`](../xtask/src/bench.rs) pins the sources. [`xtask/src/lab.rs`](../xtask/src/lab.rs) selects the phases.

| Project | Release | Revision | Reason | Scope |
| --- | --- | --- | --- | --- |
| semver | 1.0.28 | `7625c7aa3f0e8ba21e099d1765bcebcb72aa8816` | Small crate and named tests | Workspace build |
| serde_json | 1.0.151 | `de8500740cdcabffb9734f503e4889def823cf10` | Common library with dependencies | Workspace |
| image | 0.25.10 | `76e57184f22772dad1138e96954e57945406b15e` | Many codecs and dependencies | Workspace |
| ripgrep | 15.2.0 | `e89fff89ac9af12e8d4ce9d5fd07beb408ca730f` | Command-line program with observable edits | Workspace |
| Tokio | 1.53.1 | `75fef53d0a8590c2d1dbb63672aa7b7d1ef51155` | Async library workspace | Workspace |
| uv | 0.12.23 | `46b84fd0bfec23b72f29e8e2185ba68a65052f48` | Package manager | `-p uv` |
| Bevy | 0.19.1 | `b56fc29d3016e641754765244b5ba3f9cc504671` | Game engine | `-p bevy` |
| Wasmtime | 49.0.2 | `3c8a3e79aa3188a1a12b3aebbaa097abccceac92` | Compiler and WebAssembly runtime | `-p wasmtime-cli` |
| Zed | 1.22.0 | `76659a55a8c10ed355a070f8764a0b1733e3c115` | Desktop application | `-p zed` |
| Iggy | server-0.9.0 | `71f29618ba04917fded0ef5cd085c206fef0ee49` | Streaming server | `-p server` |
| [hd-lang](https://github.com/HerringtonDarkholme/hd-lang/tree/19b08b83dfe66303f7273a8d84056feb1f771183) | Regression revision | `19b08b83dfe66303f7273a8d84056feb1f771183` | Incremental compilation | Default members, two jobs |

The named packages exclude Bevy’s dynamic library, Iggy’s Kafka gateway and Wasmtime’s WebAssembly adapter.
The [Windows investigation](../benchmarks/raw/2026-12-10/additional/follow-up.md#cold-builds-against-cargo) explains the upstream failures.
Use hwloc 2.x on Linux. Windows uses the pinned vcpkg ports for hwloc and pkgconf.

The [hd-lang comparison](../xtask/src/lab/hd.rs) starts in ordinary Cargo checkouts. It uses Rust 1.100.1 and the default members.
Both Windows builds enable `tokio/fs` because this revision uses that feature without enabling it.
Each tool builds once before timing. A leaf edit changes the error from `hd fix`. A deeper edit changes syntax highlighting.
The lab checks 18 changed keyword markers and compares the generated tree byte for byte with a clean Cargo result.

### Separate compatibility checks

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

## Conditions

1. State the question, budget and deadline before starting. Stop competing builds, tests and profilers.
2. Give both tools the same source revision, lock, compiler, project flags, features and CPU allocation.
3. Start with private package homes and build outputs. Disable inherited wrappers, compiler overrides and target directories.
4. Prepare sources before timing. Run the measured commands with `--locked --offline`.
5. Rotate the starting tool across phases or projects. Run each phase once. Validate the result outside its timer.

A cold build starts with sources available and no compiled targets. A warm build keeps the preceding outputs.
A clean rebuild removes the first target directory and keeps each tool’s cache. These caches differ.
The second worktree starts without a target and shares the first worktree’s package home and store.
The host file cache can stay warm across phases. A single observation cannot estimate run-to-run variation.

## Paired measures

The report lists the comparison tool first. Divide the elapsed time difference by the comparison time.
Treat an absolute change of 10% or less as a tie. Check each target separately against the unrounded times.
For example, 1.05 seconds against 1.00 second gives a tie and misses a 1× target.
Keep misses and unavailable measurements visible. Compare only rows with the same scope, host and counter.
Use the raw JSON Lines records for exact nanoseconds, bytes, project pins, tool versions and executable identities.

The observer control runs the same binary with collection off and on. It can expose a large measurement cost.
One pair cannot establish its distribution or remove that cost from another result.
Do not claim a gain that the control could explain. Keep traces and profiles separate.

## Workflow CPU and memory

The clock starts at the first client launch and stops at the last client exit.
All five concurrent clients share one window. CPU seconds add across cores.
The counters exclude the driver and services that already run outside the workload.

| Host | CPU time | Peak memory |
| --- | --- | --- |
| Linux x64 and ARM64 | `cpu.stat` of one cgroup v2 per workload | `memory.peak` includes file cache charged to the group |
| Windows x64 | User and kernel time in the outer Job Object | Peak committed bytes in that job |
| macOS ARM64 | CPU of clients and children they waited for | Sampled sum of physical footprints |

The Linux runner pins the commands to CPUs 2–7. It creates each trial beside the driver under the same delegated parent.
An explicit group must support kernel accounting. A standalone run without delegation can use waited-child CPU and sampled anonymous, shared and swap bytes.
A cached page retains its original [Linux memory charge](https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-ownership).
Windows [job commit](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_extended_limit_information) can include memory outside physical RAM.
The Unix sampler checks process identities every 25 ms. It can miss short peaks.
A failed sample or a run shorter than one interval gives no peak. A dash means unavailable or inapplicable.

### Retained disk space

After timing, the lab counts allocated files in each tool’s target directories, store and private package home.
It counts hard links once. On APFS it also counts shared extents once.
The worktree target compares per-file allocations without the package home. Its APFS row also shows distinct physical extents.
These values describe retained space. They cannot establish peak temporary space or bytes written.
Host free-space changes in `steps.jsonl` include unrelated activity. Never attribute them to a tool.

## Daily workflows and competitors

Use these diagnostics for a specific question outside the release round.
Prefix each command with `cargo xtask`. Optional tools on `PATH` join standalone comparisons.
Use `--against PATH` to select another executable. Its first version line identifies the tool.

| Daily workflow | Command | Base tools |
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
  and no import. The hd-lang and fresh-test cases also use Cargo checkouts.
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
  A build failure keeps both worktrees. Use `--against` with the same `sr` for a control.
  The Linux record includes ten commits each for ripgrep and Tokio, with two identical-binary trials per project.
  The Mac record compares the same commits with Mitts 0.5.10 on macOS 27.2.1.
- **Archive reuse.** The cold fetch starts each tool with an empty Cargo home. Project Cargo configuration still applies.
  Cargo finds the workspace of each imported manifest and fetches each workspace with `--locked`. The workspaces share one Cargo home.
  The next pair uses the Cargo home from the successful fetch. subrosa starts with an empty store.
  Both tools can reach the origin for a missing archive. The lab publishes the warm pair without a speed requirement.
The separate `lab study` diagnostic records whole-device writes. Other processes and delayed writeback can change this counter.
Use `cargo xtask lab capture FILE DIR -- PROGRAM [ARG...]` for one prepared command with the workload counters.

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

The separate `cargo xtask bench cargo` diagnostic measures Cargo alone.
It also supports generated workspaces of 100, 1,000 and 10,000 members.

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
