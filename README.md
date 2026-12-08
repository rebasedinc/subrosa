![Subrosa](assets/subrosa-banner.png)

**Subrosa is a new foundation for Rust development; a build system, a package manager, and test runner. Its command is `sr`.**

Build a crate in one worktree and use it from another. Terminals, editors, and coding agents share one store and one CPU/RAM budget.

On Linux Arm64, building ripgrep in a second worktree took **59 ms with Subrosa** and **7.859 s with Cargo**. [Five paired trials](#what-a-second-worktree-costs)

[Install](#try-it-on-your-cargo-workspace) · [Try CI](#try-ci-before-import) · [Guides](docs/guides/README.md) · [Benchmarks](#what-a-second-worktree-costs) · [subrosa.sh](https://www.subrosa.sh)

[![Five Zed worktrees build, check, and test. Subrosa verifies 63 uv test passes and three ripgrep CI shards.](assets/subrosa-demo.gif)](assets/subrosa-demo.mp4)

[Watch the 53-second demo](assets/subrosa-demo.mp4) · [Run the same commands](docs/guides/replay-the-demo.md)

## Try it on your Cargo workspace

Install `sr` from a published GitHub Release. The installer downloads the native archive and verifies its signed checksum. Installation requires no Cargo or Rust toolchain.

The beta release (anything pre-v1.0.0) targets macOS (Apple Silicon), Windows x64, and Linux x64 and Arm64 with glibc 2.39 or later.
Builds use stock `rustc` and need a system linker. [Install guide](docs/guides/install.md)

**macOS or Linux**

```sh
curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh
```

**Windows PowerShell**

```powershell
irm https://github.com/rebasedinc/subrosa/releases/latest/download/install.ps1 | iex
```

Run these commands from the root of your Cargo workspace.

```sh
sr build
sr test
```

`sr` reads your Cargo manifests and lockfile. It puts trial outputs under `target/.subrosa/`.
Your build scripts and tests still run. The summary shows what compiled, what passed, and what Subrosa reused.

### Try CI before import

With `Cargo.lock` committed, run this command from the workspace root.

```sh
sr ci --locked
```

Subrosa checks and tests every workspace member using your Cargo manifests. Keep your Cargo job required and add Subrosa as an optional job.
For a required Subrosa job, `sr ci --locked --verify-reuse` reruns each test whose cached pass would count. [CI setup and test policy](docs/guides/ci.md#try-ci-on-a-cargo-workspace)

On macOS, Cargo and Subrosa passed the same 14 scopeguard tests. A fresh checkout reused all four compiled units from the restored Subrosa store.
[Scopeguard comparison](docs/guides/ci.md#example-from-scopeguard)

## Standalone download size

Each platform ran the executable from its v0.1 rehearsal archive at `ba27fda6`. The comparison uses the Cargo executable in the pinned Rust toolchain.

| Platform    | Subrosa executable | Cargo executable | Difference | Subrosa download |
| ----------- | -----------------: | ---------------: | ---------: | ---------------: |
| macOS Arm64 |          21.20 MiB |        30.51 MiB |     -30.5% |        10.11 MiB |
| Linux x64   |          26.39 MiB |        34.72 MiB |     -24.0% |        11.62 MiB |
| Linux Arm64 |          21.78 MiB |        34.25 MiB |     -36.4% |        10.58 MiB |
| Windows x64 |          37.55 MiB |        26.29 MiB |     +42.8% |        13.35 MiB |

[Exact bytes and archive checksums](benchmarks/release/README.md)

## What a second worktree costs

Both worktrees started at the same revision. Cargo used separate target directories. Subrosa shared its store.

| ripgrep 15.2.0 on Linux Arm64                |   Cargo | Subrosa |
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
- **CI.** The GitHub Action restores the store and saves it on default-branch pushes.
  Native projects can select required checks, split them across jobs, and verify that the jobs covered the plan. [CI guide](docs/guides/ci.md)

<!-- Excalidraw: two worktrees request the same crate. One compiles it. Both use the stored output. -->

## Adopt it one workspace at a time

Import a workspace when your team wants native CI policy or sharding.

1. Run `sr import --check` to preview migration and time builds in a private copy.
2. Run `sr import` in a clean worktree. Review the diagnostics and generated files before committing.
3. To return to Cargo, run `sr export`. Review its warnings and run Cargo's locked build and tests.

Bun’s 145-member Rust workspace kept its lockfile and every publication setting. Original Cargo, Subrosa, and exported Cargo built the workspace libraries and passed the same 57 codec tests.
Bun’s own build produced both executables. Each passed 116 runtime cases and skipped the same 18.
Import reported all 1,022 dependency requirements that export changed across 131 packages.
[Bun comparison](benchmarks/bun/README.md) · [Migration](docs/guides/migrate.md) · [Export limits](docs/guides/export.md)

If you try a workspace, share the project revision, OS, command, and result. For a failure, include the `SR` diagnostic.
[Report a problem](https://github.com/rebasedinc/subrosa/issues) · [Beta support and limits](docs/guides/reference/support.md)

## Measured build performance

All twelve daily workflows passed on each platform at revision `3530ef3a`. Each host ran the executable from its standalone release archive.
The table shows one unchanged ripgrep build per tool. Each cell gives Cargo first and Subrosa second.
Peak memory covers the process tree. Device writes cover the host device during the command.

| Platform    |  Elapsed (ms) |     CPU (ms) | Peak memory (MiB) | Device writes (MiB) |
| ----------- | ------------: | -----------: | ----------------: | ------------------: |
| macOS Arm64 |  164.8 / 12.6 | 150.1 / 12.3 |        20.6 / 0.2 |           3.8 / 0.5 |
| Linux x64   |   60.9 / 16.3 |   56.9 / 5.9 |        18.6 / 4.2 |           0.0 / 0.0 |
| Linux Arm64 |   65.8 / 18.6 |   59.1 / 6.6 |        18.8 / 4.3 |           0.0 / 0.2 |
| Windows x64 | 137.5 / 156.2 | 156.2 / 62.5 |        13.0 / 6.6 |           0.0 / 1.3 |

The report includes cold builds, edits, tests, allocated disk space, and the limits of each counter.
The repeated Windows warm-build median was 125.8 ms for Cargo and 47.5 ms for Subrosa.
On Arm64, changing the compiler’s path map for build-script output reduced incremental object reuse during the first edit in another worktree.
[All daily measurements](benchmarks/README.md) · [Repeated measurements and compiler controls](benchmarks/additional/README.md#first-edits-on-arm64-and-warm-builds-on-windows) · [Reproduce the benchmarks](benches/README.md#quick-daily-benchmarks)

## Crates.io compatibility

The complete registry comparison used Subrosa `3530ef3a`.
Subrosa resolved 387,555 of 391,462 crates (99.00%). The selection used one non-yanked release per crate.
Both resolvers succeeded on 387,507 crates. Package versions, features, and bindings matched on 310,330 of those graphs (80.08%).
[Registry selection and per-crate results](benchmarks/resolution/README.md)

Linux x64 measured Subrosa `3530ef3a`. It matched Cargo on 854 of 867 judged crates (98.50%). All 1,000 selected crates received a result.
The denominator excludes 127 Cargo failures and six missing prerequisites. The 13 judged differences count against Subrosa. [Top 1,000 build results](benchmarks/compatibility/README.md)

We tested plain builds of all 127 Cargo failures separately. Subrosa built 101. Cargo built 100. Both built 99.
[Matched build outcomes and top 5,000 estimate](benchmarks/compatibility/README.md#plain-builds-of-the-127-cargo-failures)

[Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Apache-2.0](LICENSE)

<sub>Rebased, Inc. develops Subrosa.</sub>
