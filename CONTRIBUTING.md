# Contributing

## Setup

Install [rustup](https://rustup.rs). CI uses the release that `.github/actions/rust` pins.
Then install the pinned toolchain once:

```sh
rustup toolchain install     # reads rust-toolchain.toml
cargo xtask tools            # installs the pinned cargo-nextest, cargo-deny, and old compiler
cargo xtask tools-check      # proves the toolchain, components, and tools, installing nothing
```

Live fuzzing also needs a C++ compiler: the Xcode command-line tools on macOS, `build-essential` on Linux.

`cargo xtask test` checks each completion script with its own shell, and fails if a shell is missing:

- Unix: bash, zsh, and fish (`brew install fish` on macOS, `apt-get install zsh fish` on Linux).
- Windows: PowerShell 7 (`pwsh`).

## Commands

Run contributor commands with `cargo xtask`. The alias in `.cargo/config.toml` builds xtask with `--locked`.

```sh
cargo xtask fix -p subrosa          # daily: format each workspace, then lint and fix the selected packages
cargo xtask test -p subrosa         # daily: tests of the selected packages; accepts Nextest filters with -E
cargo xtask gate                    # the full gate, once at the end of the work: each fix, then each check
cargo xtask gate --check            # the same with no writes, as CI runs it
cargo xtask tools                   # install or repair the pinned tools
cargo xtask tools-check             # verify the toolchain and tools without installing anything
cargo xtask sha256 <file>...         # print SHA-256 digests through rscrypto
cargo xtask update [--check]        # the only command that changes lockfiles
cargo xtask update --workspace      # lock manifest changes and keep compatible dependency revisions
cargo xtask explore                 # check admission decisions under all schedules of the Loom test
cargo xtask fuzz --all --runs push --seed 1 # the manual qualification budget
cargo xtask oracle --corpus         # compare the builds and test outcomes of subrosa and Cargo on the pinned corpus
cargo xtask mutants --since HEAD~1 --file 'src/store/**' # include changed fields and functions in the store
cargo xtask self-host               # subrosa formats, checks, builds, and tests this repository, then Cargo does
cargo xtask bench gzip <manifest>   # compress each archive of a pinned path list, with hashes and raw timings
cargo xtask lab check ripgrep       # a daily workflow against Cargo or --against TOOL (benches/README.md)
cargo xtask bench report            # the tables of the daily workflows from the records of each lab run
cargo xtask soak --seed 1 --hours 168 # the soak of parallel agent work, a long gate (--until STEP replays a seed)
cargo run --locked -- --help        # the `sr` binary
SUBROSA_BLESS=1 cargo test --locked --lib cli::   # rewrite CLI snapshots after an intended output change
```

Select the `build`, `cli`, or `formats` integration test binary with `--test`.
The CLI and format suites use their module names as case prefixes.
For example, `cargo xtask test -p subrosa --test cli -E 'test(/^lock::/)'` runs the lock suite.

`fix`, `test`, and `gate` share one implementation. Doctests run in the gate.

`cargo check` does not run Clippy. A `#[cfg]` condition can remove the last use of a value on another target.
With both targets installed, use this command to lint `xtask` for Linux and Windows from macOS.

```sh
cargo xtask fix -p xtask --target x86_64-unknown-linux-gnu --target x86_64-pc-windows-msvc
```

Review the automatic fixes before the local gate. A fix for one target can break another.

Rehearse the release from the pushed commit under review. Set `BRANCH` to its branch and `CAND` to its full Git commit.

```sh
gh workflow run release.yml --repo rebasedinc/subrosa --ref "$BRANCH" -f sha="$CAND" -f dry_run=true
```

The rehearsal requires passing native CI and Linux self-hosting on the same commit.
It builds six archives, verifies their checksums, and runs each executable on its native host.
Download the verified archives and installers from its `release-bundle` artifact.
Rehearse on `main` before a production release. Dispatch the same workflow with `dry_run=false` and the same commit.
It creates the version tag, attests the rehearsed archives in the public repository, and stages a draft.
Sign the six checksum files with the release key and upload their signatures to the draft.
Run `cargo xtask dist publish <tag>` from the clean tagged checkout.
It verifies the installers, digests, signatures, and provenance before publication.
It then dispatches the website update for both languages.
Publication of the GitHub release starts the container image workflow.
It verifies the provenance of both static Linux archives and publishes their executables under the release version on GHCR.
The workflow signs a provenance attestation for the image index and prints its digest.
The rehearsal builds a local OCI image from both verified static Linux archives.

The local gate and native CI lanes run these steps.

1. The gate checks the toolchain and components in `rust-toolchain.toml` and the tool versions in `xtask/src/toolchain.rs`.
   It reports each version and each environment override it ignores.
2. The gate checks that each fuzz target has a committed corpus and each corpus has a target.
   The fuzz workspace and `tools/semver-oracle` must pin the same `semver` version. Each main workspace member must inherit the workspace lints.
3. The gate formats the workspaces, checks for public library items that only tests use, and runs Clippy.
   It then checks the Cargo files that `sr export` generates. By default, it applies formatting, Clippy fixes, and export changes.
   Pass `--check` to report differences without editing source files.
4. The gate replays the committed fuzz inputs with `sr test --locked --profile replay kind:fuzz`, then runs the tests and doctests.
   A panic or a failed assertion fails the replay. Nextest runs the checksum log writer tests with the registry workspace lockfile.
   Both runs share compiled units and retain file names and line numbers. Test settings come from `.config/nextest.toml` through `[test]` in `subrosa.toml`.
   The gate reports every failure, disables retries, and treats flaky results as failures.
5. The gate checks public and private documentation with rustdoc and treats warnings as errors.
   cargo-deny checks advisories, licenses, bans, and sources for each workspace in `WORKSPACES`.
6. On Unix, a positive `SUBROSA_FUZZ_RUNS` adds live fuzzing under AddressSanitizer. The default is zero.
   Each target starts with a fresh corpus and a fixed seed. Set `SUBROSA_FUZZ_SEED` to select another seed.
   The gate rejects nonnumeric values for either variable. Reproduce a failure with `cargo xtask fuzz <target> --runs N --seed S`.
   The manual workflow runs the campaign under [Long gates](#long-gates).
7. The gate checks that the native and Cargo lockfiles still match their contents at the start of the checks.

## Determinism contract

- **Toolchain.** The nightly pinned in `rust-toolchain.toml`, everywhere: local, CI, fuzzing, benchmarks, and
  releases. Advance the date only after you review each release note in between and get a clean
  `cargo xtask gate`. There is no `rust-version`, because a release number cannot express a nightly
  requirement.
- **Environment.** Each Cargo command that xtask runs follows these rules:
  - It removes the variables selected by `run::overrides`, including ambient profile variables and target compiler flags.
    It cannot bless snapshots. Empty `RUSTFLAGS` and `RUSTDOCFLAGS` override flags in Cargo configuration.
  - It selects Cargo through `rustup run` with the repository pin. Version probes use the same selection.
  - It sets `RUSTUP_TOOLCHAIN` to the pin, so `rustc` runs from dependency directories cannot fall back to
    another toolchain. It also sets `RUSTUP_AUTO_INSTALL=0`.
  - It runs no `rustc` wrapper, also when `~/.cargo/config.toml` configures one. `cargo xtask oracle` alone runs
    xtask as the wrapper of Cargo, and a copy of it as the `rustc` of the toolchain of subrosa, which record each rustc
    run.
  - `cargo xtask oracle` gives the Cargo of each project copy the configuration of that project, as `sr import`
    reads it: a private `CARGO_HOME` with no configuration of the user, no `RUSTFLAGS`, and no inherited `CARGO_*`
    variable.
  - xtask sets the few flags that it needs explicitly.
- **Lockfiles.** Each workspace commits its `Cargo.lock`. The workspaces are in `WORKSPACES` in
  `xtask/src/run.rs`: the main one, `fuzz/`, `tools/semver-oracle/`, and `registry/`. Routine commands use `--locked`. Only
  `cargo xtask update` changes resolution.
- **Bytes.** `.gitattributes` makes each text file LF and keeps conformance fixtures and fuzz corpora
  byte-exact. rustfmt writes LF.
- **Generated files** say how to generate them again: `src/cli/width_table.rs`
  (`cargo xtask unicode <ucd-dir>`), `tests/fixtures/semver/` (`tools/semver-oracle`), and CLI snapshots
  (`SUBROSA_BLESS=1`). Generated workspaces and benchmark checkouts use a git with no global configuration, a fixed
  identity and fixed dates, and no line-ending conversion.
- **Nightly capabilities in use.** `-Zsanitizer=address`, owned by `xtask fuzz` and validated by each Unix
  `cargo xtask gate`. The `Allocator` API, which needs no gate from 1.101, owned by `sys::rt::Charge`. No
  `#![feature]` gates.

## Lanes

The native lanes in `.github/workflows/ci.yml` cover Linux x64 and Arm64 with glibc, and Windows x64 with MSVC.
All three lanes and the Linux self-host job run in parallel on standard GitHub-hosted runners.
The Linux jobs compare the kernel's memory kill count with the counts from the two memory recovery tests.
An unexplained kill fails the job.
A static `sr` cannot supply the tracer that native tests need (owner, 2026-11-25). `deny.toml` checks the graph of
each lane target, of the local macOS lane, and of the run-only tier. macOS AArch64 is qualified by `cargo xtask gate`
on the local development machine, never in CI. Only a passing run on the hosted image qualifies its hosted lane.

Pushes compare with the last main commit that passed CI. Pull requests compare with their base commit.
CI skips the native lanes and self-host when all changes affect only benchmark records in `benchmarks/`,
the recorded terminal demo, or its replay guide. Changes to benchmark code in `benches/` or `xtask/` run all checks.
CI also runs all checks when it has no comparison commit.
Manual CI runs every lane and self-hosting. Release rehearsals require their passing results.
The Linux self-host job uploads two snapshots of its log. Each checkpoint waits up to ten minutes or until the command exits.
The job also uploads the final log.

## Long gates

The native CI lanes replay the committed fuzz inputs. Run the long checks on the reviewed commit.

1. Dispatch `gh workflow run fuzz.yml --ref main` for one fuzz campaign on the 16 GiB Linux x64 runner.
   Set the optional `sha` input to qualify an earlier commit on the same branch.
   Setup, testing, and uploads share a 60-minute job limit. The test step has a 50-minute limit.
   It runs `cargo xtask fuzz --all --runs push --seed 1`. Each target runs 20,000 inputs, except `nextest`, which runs 256 workspace imports.
   The job checks the count, seed, exit status, and findings for every target in the manifest.
2. Dispatch `gh workflow run fuzz.yml --ref main -f suite=mutation` for the leaf count and hash audit.
   One worker runs `cargo xtask mutants leaves` in a disposable clone. The leaf test must catch each selected mutation.
   For a broader audit, use the previous qualified commit for later releases.
   For the first release, list the selection with the command below.
   Remove `--list` to run it. Keep the selection and outcomes. Investigate survivors, timeouts, and missing outcomes.

   ```sh
   cargo xtask mutants --since initial --file 'src/store/**' --file src/exec/reuse.rs \
     --file src/ops/release.rs --file src/ops/release/receipt.rs --file 'src/format/**' \
     --file src/digest.rs --file src/sys/net/tls.rs --list
   ```

3. Dispatch `qualification-hour.yml` with the full product commit SHA for four one-hour Arm64 soaks of `semver`.
   Select one soak seed with `role`. Each seed must record a comparison with a clean run.
   Find its records under `$XDG_STATE_HOME/subrosa/qualification`. The default state directory is `~/.local/state`.
   Use the same seed and `--until <step>` to replay a difference.

`benches/` contains the executable benchmark, pinned inputs, and reproduction commands.
`benchmarks/` contains the current measurements and reports.
Use `cargo xtask` for contributor checks. The workflows use the helper scripts under `.github/`.
The release archives include the public installers from `installer/`. The registry tool in `registry/` builds the signed package index.

## Tools

The pinned toolchain, rustup, two tools, and an old compiler. `TOOLS` in `xtask/src/toolchain.rs` pins the tools and
is the only authority for their versions. `cargo xtask tools` installs them from source with the pinned nightly and
`--locked`. `OLD_RUSTC` in the same file pins the old stable compiler that tests of an older toolchain use (rustc
1.78.0). `cargo xtask tools` installs it through rustup, and `cargo xtask tools-check` requires it.
The mutation job uses `cargo xtask tools mutation`. It installs only Nextest and the cargo-mutants version in `xtask/src/mutants.rs`.

| Tool | Configuration |
| --- | --- |
| cargo-nextest | `.config/nextest.toml` (its `nextest-version` is checked against the pin) |
| cargo-deny | `deny.toml` |

`sr` compiles no C or C++: `deny.toml` bans the crates that build or link it.

## Guides

`docs/guides/` holds the public guides for Rust developers and their agents, in plain Markdown. `README.md` is their
human entry point. `llms.txt` directs coding agents to structured output and the same references.

1. Write in ASD-STE100 Issue 9: one idea in each sentence, the active voice, and the imperative for instructions.
2. Give each page one job. Its title names the job.
3. Under the title, write one sentence that tells what the page does for the reader.
4. Write each procedure as numbered steps. Give each step one command.
5. Show the exact command and its exact output in a `console` block.
6. Keep a guide to its task. Link the reference for each detail, and do not copy the detail.
7. Put each limit on the page where it applies, with its code. `reference/support.md` lists each limit.
8. End each guide with `## Next`, with at most three links.
9. Do not edit a generated page. Change its source, then write the page again with its command.
10. Use the same reference for both audiences. Lead the human guide with an outcome and the agent guide with the command contract.

Use the [Subrosa documentation skill](skills/subrosa-docs/SKILL.md) when a change affects a public workflow.
Codex and Claude Code can share the versioned skill through local directory links.

To install the skill in a fresh checkout on macOS or Linux, run these commands from the repository root.

```sh
mkdir -p .agents/skills .claude/skills
ln -s ../../skills/subrosa-docs .agents/skills/subrosa-docs
ln -s ../../skills/subrosa-docs .claude/skills/subrosa-docs
```

On Windows, create directory junctions from PowerShell at the repository root.

```powershell
New-Item -ItemType Directory -Force .agents/skills, .claude/skills | Out-Null
$skill = (Resolve-Path skills/subrosa-docs).Path
New-Item -ItemType Junction -Path .agents/skills/subrosa-docs -Target $skill
New-Item -ItemType Junction -Path .claude/skills/subrosa-docs -Target $skill
```

Git tracks the skill under `skills/`. The public file check rejects tracked files under `.agents/` and `.claude/`.
