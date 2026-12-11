![subrosa](assets/subrosa-banner.png)

**subrosa is a build system, package manager, and test runner for Rust. Its command is `sr`.**

Build a crate in one worktree and reuse its output in another when the inputs match. On one machine, subrosa commands share a store and a CPU and memory budget across terminals, editors, and coding agents.

On an M1 Pro, a second ripgrep worktree built in **109 ms with Subrosa** and **5.328 s with Cargo**. [Worktree measurements](#what-a-second-worktree-costs)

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

The six v0.1 archives range from 10.87 to 14.42 MiB. Each contains the native executable and license. [Native executable sizes, archive sizes, and checksums](benchmarks/release/README.md)

## What a second worktree costs

Each tool built the same ripgrep revision in two worktrees. Cargo used separate target directories. Subrosa reused matching outputs from its shared store.

| M1 Pro, 16 GiB | Cargo | Subrosa |
| --- | ---: | ---: |
| Build the second worktree | 5.328 s | 0.109 s |
| Build its first edit | 0.681 s | 0.681 s |

Each tool ran once. The first edit took the same time to three decimal places. [Release measurements](benchmarks/README.md#macos-arm64)

## What else shares the work?

- **Tests and doctests.** `sr test` runs both. An eligible passing test can reuse its result while its observed inputs match.
  Direct system calls can escape observation. Use `sr test --verify-reuse` to rerun those passes. [Test reuse and limits](docs/guides/ci.md#verify-reuse-on-a-schedule)
- **Checks and fixes.** Run configured Clippy lints with `sr check`, format with `sr fmt`, and remove unused dependencies with `sr fix`.
  The same CLI handles coverage, fuzzing, sanitizers, and publishing. [Command reference](docs/guides/reference/commands.md)
- **Agents.** `sr --format json test` reports results as JSON records. After a build, `sr why rebuild <crate>` explains why a crate ran. [Agent guide](docs/guides/agent-workflows.md)
- **Compiler backends.** LLVM is the default. With a matching nightly Cranelift component, subrosa verifies the backend and its loaded libraries before reusing a local build.
  An unchanged macOS Arm64 Cranelift build started zero compilers. A changed library or incomplete evidence triggers another compile. [Choose a backend](docs/guides/manifest.md#profiles)
- **CI.** Select the v0.1 GitHub Action and its matching binary version. By default, it restores the repository cache and saves it on default-branch pushes.
  Native projects can select required checks, split them across jobs, and verify that the jobs covered the plan. [CI guide](docs/guides/ci.md)
- **Team builds.** A separate CI job signs protected-branch builds and publishes eligible release libraries to your team's storage. A fresh Mac verifies each result before reuse.
  The v0.1 team store supports native macOS Arm64 libraries with a locked compiler and its default backend.
  subrosa keeps build scripts, procedural macros, incremental compiles, and units with custom compiler flags local. Linux and Windows use local stores.

  An earlier team-cache trial with a protected release build of `regex-syntax` 0.8.12 took 2.585 s, plus 55 ms to sign and publish.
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

An earlier migration study found that the exported Bun workspace preserved the publication settings of all 145 members and reproduced the original `Cargo.lock` byte for byte.
Original Cargo, subrosa, and exported Cargo built the workspace libraries and passed the same 57 codec tests.
Bun's own build produced both executables. Each passed 116 runtime cases and skipped the same 18.
Import reported all 1,022 dependency requirements that export changed across 131 packages.
[Bun comparison](benchmarks/bun/README.md) · [Migration](docs/guides/migrate.md) · [Export limits](docs/guides/export.md)

To report a problem, run `sr report` and open the link that it prints. After a failure, give its code: `sr report SR5076`.
[Report a problem](https://github.com/rebasedinc/subrosa/issues) · [Beta support and limits](docs/guides/reference/support.md)

## Measured build performance

For an unchanged ripgrep build, each cell gives Cargo first and Subrosa second. Each tool ran once per host.

| Platform | Elapsed (ms) | CPU (ms) | Peak memory (MiB) | Host writes (MiB) |
| --- | --- | --- | --- | --- |
| macOS Arm64 | 181.3 / 14.4 | 162.2 / 14.0 | 14.5 / 0.2 | 4.3 / 0.5 |
| Linux x64 | 60.1 / 6.8 | 62.6 / 6.6 | 9.8 / 0.7 | 9.9 / 5.2 |
| Linux Arm64 | 56.7 / 8.1 | 58.9 / 7.2 | 7.7 / 0.6 | 4.3 / 3.9 |

Five simultaneous ripgrep builds on the M1 Pro took 25.222 s with Cargo and 7.374 s with Subrosa.
Cargo used 168.7 CPU-seconds and 3,227 MiB of peak memory. Subrosa used 34.2 CPU-seconds and 724 MiB.
Cargo used five separate target directories. The five Subrosa clients shared a store.

The cold ripgrep check took 5.000 s with Cargo and 7.155 s with Subrosa on the same Mac.
The cold release build took 14.742 s and 16.734 s, respectively.
Windows reached its time limit before either ripgrep workload produced a pair. The Bevy CI runner-minute comparison remains open.

[Wins, ties, and losses](benchmarks/comparisons.md) · [All v0.1 measurements](benchmarks/README.md) · [Reproduction commands](benches/README.md#quick-daily-benchmarks)

## Crates.io compatibility

An earlier development build ran the December 7 crates.io comparison.
subrosa resolved 387,555 of 391,462 crates (99.00%). The selection used one non-yanked release per crate.
Both resolvers succeeded on 387,507 crates. Package versions, features, and bindings matched on 310,330 of those graphs (80.08%).
[Registry selection and per-crate results](benchmarks/resolution/README.md)

An earlier development build ran the Linux x64 compilation comparison. It matched Cargo on 854 of 867 judged crates (98.50%). All 1,000 selected crates received a result.
The denominator excludes 127 Cargo failures and six missing prerequisites. The 13 judged differences count against subrosa. [Top 1,000 build results](benchmarks/compatibility/README.md)

We tested plain builds of all 127 Cargo failures separately. subrosa built 101. Cargo built 100. Both built 99.
[Matched build outcomes and top 5,000 estimate](benchmarks/compatibility/README.md#plain-builds-of-the-127-cargo-failures)

[Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Apache-2.0](LICENSE)

<sub>Rebased, Inc. develops subrosa.</sub>
