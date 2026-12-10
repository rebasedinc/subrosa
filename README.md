![subrosa](assets/subrosa-banner.png)

**subrosa is a build system, package manager, and test runner for Rust. Its command is `sr`.**

Build a crate in one worktree and reuse its output in another when the inputs match. On one machine, subrosa commands share a store and a CPU and memory budget across terminals, editors, and coding agents.

On Linux Arm64, building ripgrep in a second worktree took **59 ms with subrosa** and **7.859 s with Cargo**. [Five paired trials](#what-a-second-worktree-costs)

[Try subrosa](#try-it-on-your-cargo-workspace) · [Try CI](#try-ci-before-import) · [Guides](docs/guides/README.md) · [Benchmarks](#measured-build-performance) · [subrosa.sh](https://subrosa.sh)

[![Five Zed worktrees build, check, and test. subrosa verifies 63 uv test passes and three ripgrep CI shards.](assets/subrosa-demo.gif)](assets/subrosa-demo.mp4)

[Watch the 53-second demo](assets/subrosa-demo.mp4) · [Run the same commands](docs/guides/replay-the-demo.md)

## Try it on your Cargo workspace

Check the install page for signed binaries. The release installers verify the archive checksum and its signature. Binary installation requires neither Cargo nor a Rust toolchain. [Release status and downloads](https://subrosa.sh/install)

The v0.1 hosts are Apple silicon macOS, Windows x64, and Linux x64 and Arm64. Linux has GNU archives for glibc 2.17 and static musl archives. Builds use stock `rustc` and need a system linker. [Platform prerequisites](docs/guides/install.md)

To build from source, run this command in a clean subrosa checkout with its pinned Rust toolchain. [Compiler and components](rust-toolchain.toml)

```sh
cargo xtask dist build
```

Extract the native archive from `target/dist/release/`. Put `sr` on your `PATH` (`sr.exe` on Windows).
Then run these commands from the root of the Cargo workspace you want to try.

```sh
sr build
sr test
```

`sr` reads your Cargo manifests and lockfile. It puts trial outputs under `target/.subrosa/`.
Your build scripts and tests still run. The summary shows what compiled, what passed, and what subrosa reused.

### Try CI before import

With `Cargo.lock` committed, run this command from the workspace root.

```sh
sr ci --locked
```

subrosa checks and tests every workspace member using your Cargo manifests. Keep your Cargo job required and add subrosa as an optional job.
For a required subrosa job, `sr ci --locked --verify-reuse` reruns each test whose cached pass would count. [CI setup and test policy](docs/guides/ci.md#try-ci-on-a-cargo-workspace)

On macOS, Cargo and subrosa passed the same 14 scopeguard tests. A fresh checkout reused all four compiled units from the restored subrosa store.
[Scopeguard comparison](docs/guides/ci.md#example-from-scopeguard)

## Standalone download size

Each platform ran the executable from its v0.1 rehearsal archive at `ba27fda6`. The comparison uses the Cargo executable in the pinned Rust toolchain.

| Platform    | subrosa executable | Cargo executable | Difference | subrosa download |
| ----------- | -----------------: | ---------------: | ---------: | ---------------: |
| macOS Arm64 |          21.20 MiB |        30.51 MiB |     -30.5% |        10.11 MiB |
| Linux x64   |          26.39 MiB |        34.72 MiB |     -24.0% |        11.62 MiB |
| Linux Arm64 |          21.78 MiB |        34.25 MiB |     -36.4% |        10.58 MiB |
| Windows x64 |          37.55 MiB |        26.29 MiB |     +42.8% |        13.35 MiB |

The December 10 rehearsal verified all six archives at `888d0934`. [Rehearsal sizes and checksums](benchmarks/release/README.md#december-10-rehearsal)

## What a second worktree costs

Both worktrees started at the same revision. Cargo used separate target directories. subrosa shared its store.

| ripgrep 15.2.0 on Linux Arm64                |   Cargo | subrosa |
| -------------------------------------------- | ------: | ------: |
| Build the same revision in a second worktree | 7.859 s |   59 ms |
| Build the first edit in that worktree        | 1.175 s | 2.031 s |

Each time is the median of five paired trials. A first edit can still need a full compile.
[Five paired trials](benchmarks/additional/README.md#linux-arm64) · [Reproduce the comparison](benches/README.md#paired-measures)

## What else shares the work?

- **Tests and doctests.** `sr test` runs both. An eligible passing test can reuse its result while its observed inputs match.
  Direct system calls can escape observation. Use `sr test --verify-reuse` to rerun those passes. [Test reuse and limits](docs/guides/ci.md#verify-reuse-on-a-schedule)
- **Checks and fixes.** Run configured Clippy lints with `sr check`, format with `sr fmt`, and remove unused dependencies with `sr fix`.
  The same CLI handles coverage, fuzzing, sanitizers, and publishing. [Command reference](docs/guides/reference/commands.md)
- **Agents.** `sr --format json test` reports results as JSON records. After a build, `sr why rebuild <crate>` explains why a crate ran. [Agent guide](docs/guides/agent-workflows.md)
- **Compiler backends.** LLVM is the default. With a matching nightly Cranelift component, subrosa verifies the backend and its loaded libraries before reusing a local build.
  An unchanged macOS Arm64 Cranelift build started zero compilers. A changed library or incomplete evidence triggers another compile. [Choose a backend](docs/guides/manifest.md#profiles)
- **CI.** Pin the GitHub Action to a published release commit. By default, it restores the repository cache and saves it on default-branch pushes.
  Native projects can select required checks, split them across jobs, and verify that the jobs covered the plan. [CI guide](docs/guides/ci.md)
- **Team builds.** A separate CI job signs protected-branch builds and publishes eligible release libraries to your team's storage. A fresh Mac verifies each result before reuse.
  The v0.1 team store supports native macOS Arm64 libraries with a locked compiler and its default backend.
  subrosa keeps build scripts, procedural macros, incremental compiles, and units with custom compiler flags local. Linux and Windows use local stores.

  One protected release build of `regex-syntax` 0.8.12 took 2.585 s, plus 55 ms to sign and publish.
  A fresh store restored it over loopback in 504 ms. Cold Cargo took 2.028 s. The next local build made zero S3 requests. [Team cache setup and eligibility](docs/guides/ci.md#share-a-protected-branchs-builds)

## Adopt it one workspace at a time

Import a workspace when your team wants native CI policy or sharding.

1. Run `sr import --check` to preview migration and time builds in a private copy.
2. Run `sr import` in a clean worktree. Review the diagnostics and generated files before committing.

`sr import` translates supported rules from `deny.toml` and `.cargo/audit.toml` into `[policy.supply-chain]`. It reports settings that need review.
Package bans and feature restrictions can change which versions `sr lock` selects.
Include `supply-chain` in `[policy] required` to check advisories, licenses, and sources for the configured targets and features.
`sr ci --locked` uses a checksum-pinned RustSec snapshot and checks exception expiry even when builds reuse cached libraries.
Keep any whole-lock audit or additional rules your team requires. [Dependency policy](docs/guides/ci.md#check-dependency-policy)

To return to Cargo, run `sr export`. Review its warnings and run Cargo's locked build and tests.

The exported Bun workspace preserved the publication settings of all 145 members and reproduced the original `Cargo.lock` byte for byte.
Original Cargo, subrosa, and exported Cargo built the workspace libraries and passed the same 57 codec tests.
Bun's own build produced both executables. Each passed 116 runtime cases and skipped the same 18.
Import reported all 1,022 dependency requirements that export changed across 131 packages.
[Bun comparison](benchmarks/bun/README.md) · [Migration](docs/guides/migrate.md) · [Export limits](docs/guides/export.md)

To report a problem, run `sr report` and open the link that it prints. After a failure, give its code: `sr report SR5076`.
[Report a problem](https://github.com/rebasedinc/subrosa/issues) · [Beta support and limits](docs/guides/reference/support.md)

## Measured build performance

On December 10, 2026, the daily suite completed twelve workflows on each platform at revision `888d0934`.
The table shows one unchanged ripgrep build per tool. Each cell gives Cargo first and subrosa second.
Peak memory covers the process tree. Device writes cover the host device during the command.

| Platform    | Elapsed (ms) | CPU (ms)     | Peak memory (MiB) | Device writes (MiB) |
| ----------- | ------------ | ------------ | ----------------- | ------------------- |
| macOS Arm64 | 170.7 / 13.5 | 150.3 / 13.5 | 16.7 / 0.2        | 2.9 / 0.5           |
| Linux x64   | 59.5 / 7.9   | 61.0 / 7.5   | 4.3 / 1.7         | 2.1 / 0.5           |
| Linux Arm64 | 55.8 / 7.6   | 57.9 / 7.0   | 8.2 / 1.7         | 2.0 / 0.6           |
| Windows x64 | 121.4 / 66.8 | 109.4 / 93.8 | 13.0 / 7.1        | 0.6 / 1.2           |

The Windows driver suppressed ripgrep's Cargo project flags. That timing cannot establish a Windows speedup with matching flags.
In twelve earlier Windows trials at `3530ef3a`, the median was 125.8 ms for Cargo and 47.5 ms for subrosa.
On Arm64, changing the compiler's path map for build-script output reduced incremental object reuse during the first edit in another worktree.
[Wins, ties, losses, and missing results](benchmarks/comparisons.md) · [All daily measurements](benchmarks/README.md) · [Repeated measurements and compiler controls](benchmarks/additional/README.md#first-edits-on-arm64-and-warm-builds-on-windows) · [Reproduce the benchmarks](benches/README.md#quick-daily-benchmarks)

On December 10, the unchanged ripgrep build missed the 10× target on Linux and Windows. Worktree allocation missed the 2× target on all four hosts.
[December 10 results by target](benchmarks/raw/2026-12-10/report.md) · [Test scheduling, cold builds, and command coverage](benchmarks/raw/2026-12-10/additional/README.md) · [December 9 investigations](benchmarks/gap/2026-12-09/README.md)

Across 9 qualified Linux x64 cold builds, subrosa finished faster on 6. 2 builds took over 10% less time than Cargo. 7 fell within 10% of Cargo.
The corpus contains ten projects. The measured results fall short of the 95% cold-build win target. [Cold-build results and coverage](benchmarks/raw/2026-12-10/additional/follow-up.md#cold-builds-against-cargo)

Runtime wake latency at the 99th percentile was 7.982 µs on Linux x64 and 10.5 µs on Windows. The limit is 50 µs. [Runtime measurements](benchmarks/raw/2026-12-10/additional/follow-up.md#runtime-wake-latency)

## Crates.io compatibility

The December 7, 2026 crates.io snapshot comparison used subrosa `3530ef3a`.
subrosa resolved 387,555 of 391,462 crates (99.00%). The selection used one non-yanked release per crate.
Both resolvers succeeded on 387,507 crates. Package versions, features, and bindings matched on 310,330 of those graphs (80.08%).
[Registry selection and per-crate results](benchmarks/resolution/README.md)

Linux x64 measured subrosa `3530ef3a`. It matched Cargo on 854 of 867 judged crates (98.50%). All 1,000 selected crates received a result.
The denominator excludes 127 Cargo failures and six missing prerequisites. The 13 judged differences count against subrosa. [Top 1,000 build results](benchmarks/compatibility/README.md)

We tested plain builds of all 127 Cargo failures separately. subrosa built 101. Cargo built 100. Both built 99.
[Matched build outcomes and top 5,000 estimate](benchmarks/compatibility/README.md#plain-builds-of-the-127-cargo-failures)

[Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Apache-2.0](LICENSE)

<sub>Rebased, Inc. develops subrosa.</sub>
