![Subrosa](assets/subrosa-banner.png)

**Subrosa is a build system, package manager, and test runner for Rust. Its command is `sr`.**

Build a crate in one worktree and reuse its output in another when the inputs match. Terminals, editors, and coding agents share the machine store. Their Subrosa commands also share CPU and memory.

Five concurrent ripgrep builds took **72–75% less elapsed time** and **80–82% less CPU time** than Cargo across three hosts. [Measurements at `04f0ce2`](#measured-build-performance)

[Try Subrosa](#try-it-on-your-cargo-workspace) · [Try CI](#try-ci-before-import) · [Guides](docs/guides/README.md) · [Benchmarks](#measured-build-performance) · [subrosa.sh](https://subrosa.sh)

[![Five Zed worktrees build, check, and test. Subrosa verifies 63 uv test passes and three ripgrep CI shards.](assets/subrosa-demo.gif)](assets/subrosa-demo.mp4)

[Watch the 53-second demo](assets/subrosa-demo.mp4) · [Run the same commands](docs/guides/replay-the-demo.md)

## Try it on your Cargo workspace

Install the signed executable for your host, then open a Cargo workspace. The download page shows release availability and the platform-specific command. [Download Subrosa](https://subrosa.sh/download) · [Host prerequisites](docs/guides/install.md)

```sh
sr build
sr build
```

The second summary shows how many build units Subrosa reused. A trial reads your Cargo manifests and puts its own outputs under `target/.subrosa/`.
Build scripts and tests can still write files. Try `sr test` twice to see whether Subrosa can reuse test passes in your project.
[First build and test](docs/guides/first-steps.md) · [Test reuse limits](docs/guides/concepts/reuse.md)

For coding agents, use `sr --format json test` and check the exit status. [Agent workflow](docs/guides/agent-workflows.md) · [Markdown index](https://subrosa.sh/llms.txt)

To build Subrosa from source, run `cargo xtask dist build` in a clean checkout with its pinned toolchain.
Extract the native archive from `target/dist/release/`. Put `sr` on your path. [Toolchain pin](rust-toolchain.toml)

Subrosa 0.2.0 adds these features.

- `sr test --since HEAD` can omit a verified, unchanged compile-fail case. It runs ordinary Rust tests when their runtime inputs are uncertain. [Affected tests](docs/guides/ci.md#affected-work)
- Declare Rust tools in the root `subrosa.toml`. Commit `subrosa.lock` so developers and CI run the same versions. [Project tools](docs/guides/manifest.md#project-tools)
- Configure a witnessed crates.io checksum log to check new dependencies. If verification fails, `sr lock` preserves the previous lock. [Checksum verification](docs/guides/ci.md#verify-new-packages-against-a-witnessed-checksum-log)

### Try CI before import

With `Cargo.lock` committed, run this command from the workspace root.

```sh
sr ci --locked
```

Subrosa checks and tests every workspace member using your Cargo manifests. Keep your Cargo job required and add Subrosa as an optional job.
For a required Subrosa job, `sr ci --locked --verify-reuse` reruns each test whose cached pass would count. [CI setup and test policy](docs/guides/ci.md#try-ci-on-a-cargo-workspace)

On GitHub, add `uses: rebasedinc/subrosa-action@v0.1.0` after `actions/checkout`. [Subrosa Action](https://github.com/marketplace/actions/subrosa-action) · [Workflow example](https://github.com/rebasedinc/subrosa-action#subrosa-action)

On macOS, Cargo and Subrosa passed the same 14 scopeguard tests. A fresh checkout reused all four compiled units from the restored Subrosa store.
[Scopeguard comparison](docs/guides/ci.md#example-from-scopeguard)

## Standalone download size

The six v0.1 archives range from 10.87 to 14.42 MiB. Each contains the native executable and license. [Native executable sizes, archive sizes, and checksums](benchmarks/release/README.md)

## What a second worktree costs

Each tool built the same ripgrep revision in two worktrees. Cargo used separate target directories. Subrosa reused matching outputs from its shared store.

| M1 Pro, 16 GiB | Cargo | Subrosa |
| --- | ---: | ---: |
| Build the second worktree | 5.328 s | 0.109 s |
| Build its first edit | 0.681 s | 0.681 s |

Each tool ran once in the v0.1 study. The first edit took the same time to three decimal places. [macOS measurements](benchmarks/README.md#macos-arm64)

## What else shares the work?

- **Tests and doctests.** `sr test` runs both. An eligible passing test can reuse its result while its observed inputs match.
  Direct system calls can escape observation. Use `sr test --verify-reuse` to rerun those passes. [Test reuse and limits](docs/guides/ci.md#verify-reuse-on-a-schedule)
- **Checks and fixes.** In a native workspace, run configured Clippy lints with `sr check`. Format with `sr fmt` and remove unused dependencies with `sr fix`.
  The same CLI handles coverage, fuzzing, sanitizers, and publishing. [Command reference](docs/guides/reference/commands.md)
- **Agents.** `sr --format json test` reports results as JSON records. After a build, `sr why rebuild <crate>` explains why a crate ran. [Agent guide](docs/guides/agent-workflows.md)
- **Compiler backends.** LLVM is the default. With a matching nightly Cranelift component, Subrosa verifies the backend and its loaded libraries before reusing a local build.
  An unchanged macOS Arm64 Cranelift build started zero compilers. A changed library or incomplete evidence triggers another compile. [Choose a backend](docs/guides/manifest.md#profiles)
- **CI.** The GitHub Action installs the signed CLI release. By default, it restores the repository cache and saves it on default-branch pushes.
  Native projects can select required checks, split them across jobs, and verify that the jobs covered the plan. [CI guide](docs/guides/ci.md)
- **Team builds.** A separate CI job signs release libraries from protected branches. Each reader verifies the signature and the files before reuse.
  Version 0.2.0 extends native library sharing from macOS Arm64 to GNU/Linux x64 and Arm64 and Windows x64 with MSVC.

  An earlier team-cache trial with a protected release build of `regex-syntax` 0.8.12 took 2.585 s, plus 55 ms to sign and publish.
  A fresh store restored it over loopback in 504 ms. Cold Cargo took 2.028 s. The next local build made zero S3 requests. [Team cache setup and eligibility](docs/guides/ci.md#share-a-protected-branchs-builds)

## Adopt it one workspace at a time

1. Run `sr skill install` from the root of your Cargo repository.
   The installer writes `.agents/skills/subrosa-migrate/` and registers the skill in each existing root `AGENTS.md` and `CLAUDE.md`.
   If neither file exists, it creates `AGENTS.md`.
2. Select `$subrosa-migrate` in Codex or `/subrosa-migrate` in Claude Code.
   If Claude Code does not list the skill, run `sr skill install --agent claude-code`.
3. Ask the agent to `migrate this entire repository from Cargo to Subrosa`.
   For an inventory first, ask it to `assess this repository before import`.

The agent records the original Cargo results, verifies the native build and tests, and checks the exported project with Cargo.
Use Subrosa 0.2.0 or later for `sr skill install`. [Build from source](#try-it-on-your-cargo-workspace) · [Migration guide](docs/guides/migrate.md#use-the-migration-skill)

Watch the agent migrate ast-grep, from a clean clone through the final search. [Terminal walkthrough](assets/ast-grep-migration.mp4)

Import a workspace when your team wants native CI policy or sharding.

1. Run `sr import --check` to preview migration and build a private copy.
2. Run `sr import` in a clean worktree. Review the diagnostics and generated files before committing.

`sr import` translates supported rules from `deny.toml` and `.cargo/audit.toml` into `[policy.supply-chain]`. It reports settings that need review.
Package bans and feature restrictions can change which versions `sr lock` selects.
Include `supply-chain` in `[policy] required` to check advisories, licenses, and sources for the configured targets and features.
`sr ci --locked` uses a checksum-pinned RustSec snapshot and checks exception expiry even when builds reuse cached libraries.
Keep any whole-lock audit or additional rules your team requires. [Dependency policy](docs/guides/ci.md#check-dependency-policy)

To return to Cargo, run `sr export`. Review its warnings and run Cargo's locked build and tests.

An earlier migration study found that the exported Bun workspace preserved the publication settings of all 145 members and reproduced the original `Cargo.lock` byte for byte.
Original Cargo, Subrosa, and exported Cargo built the workspace libraries and passed the same 57 codec tests.
Bun's own build produced both executables. Each passed 116 runtime cases and skipped the same 18.
Import reported all 1,022 dependency requirements that export changed across 131 packages.
[Bun comparison](benchmarks/bun/README.md) · [Migration](docs/guides/migrate.md) · [Export limits](docs/guides/export.md)

To report a problem, run `sr report` and open the link that it prints. After a failure, give its code: `sr report SR5076`.
[Report a problem](https://github.com/rebasedinc/subrosa/issues) · [Beta support and limits](docs/guides/reference/support.md)

## Measured build performance

The v0.2 benchmark used [`04f0ce2`](https://github.com/rebasedinc/subrosa/commit/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc) on all three hosts. It excludes later changes and macOS.
Each tool ran once per phase. The driver completed 52 of 54 commands.
One command can time several phases. A tie means the elapsed time differs from Cargo by at most 10%.

| Host | Commands completed | Faster than Cargo | Ties | Slower than Cargo |
| --- | ---: | ---: | ---: | ---: |
| Linux x64 | 18/18 | 14 | 17 | 0 |
| Linux Arm64 | 18/18 | 19 | 12 | 0 |
| Windows x64 | 16/18 | 15 | 12 | 2 |

Each tool built ripgrep in five separate worktrees with empty targets. Subrosa shared one store.
Elapsed time covers all five builds. CPU time adds the work across cores.

![Elapsed time for five concurrent ripgrep builds on each host](benchmarks/raw/v0.2/worktrees.svg)

On Windows, Subrosa took 11.5% longer for a cold ripgrep check and 20.5% longer to test semver after an edit.
Zed stopped when Subrosa reported incomplete Git output. Iggy requires Unix APIs.
[Neither failure contributed a timing pair.](benchmarks/raw/v0.2/windows.md)

All nine scheduling comparisons against v0.1.0 tied. Those comparisons used the same 63 `uv-pep440` tests.
The [report](benchmarks/raw/v0.2/README.md) separates those pairs and 12 measurement controls from the 91 Cargo comparisons.

[All phases](benchmarks/raw/v0.2/comparisons.md) · [Resource measurements](benchmarks/raw/v0.2/report.md) · [Reproduction commands](benches/README.md#quick-daily-benchmarks) · [Earlier v0.1 results](benchmarks/README.md#subrosa-v01-benchmarks)

## Crates.io compatibility

An earlier development build ran the December 7 crates.io comparison.
Subrosa resolved 387,555 of 391,462 crates (99.00%). The selection used one non-yanked release per crate.
Both resolvers succeeded on 387,507 crates. Package versions, features, and bindings matched on 310,330 of those graphs (80.08%).
[Registry selection and per-crate results](benchmarks/resolution/README.md)

An earlier development build ran the Linux x64 compilation comparison. It matched Cargo on 854 of 867 judged crates (98.50%). All 1,000 selected crates received a result.
The denominator excludes 127 Cargo failures and six missing prerequisites. The 13 judged differences count against subrosa. [Top 1,000 build results](benchmarks/compatibility/README.md)

We tested plain builds of all 127 Cargo failures separately. Subrosa built 101. Cargo built 100. Both built 99.
[Matched build outcomes and top 5,000 estimate](benchmarks/compatibility/README.md#plain-builds-of-the-127-cargo-failures)

[Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Apache-2.0](LICENSE)

<sub>Rebased, Inc. develops subrosa.</sub>
