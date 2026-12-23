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
cargo xtask fix -p subrosa          # daily: format, lint and fix the selected package
cargo xtask test -p subrosa         # daily: tests of the selected packages; accepts Nextest filters with -E
cargo xtask gate                    # the full gate, once at the end of the work: each fix, then each check
cargo xtask gate --check            # the same with no writes, as CI runs it
cargo xtask tools                   # install or repair the pinned tools
cargo xtask tools-check             # verify the toolchain and tools without installing anything
cargo xtask sha256 <file>...         # print SHA-256 digests through rscrypto
cargo xtask update [--check]        # the only command that changes lockfiles
cargo xtask update --workspace      # lock manifest changes and keep compatible dependency revisions
cargo xtask update NAME --precise VERSION # select a native package version and keep standalone Cargo locks
cargo xtask explore                 # explore admission, cancellation and client disconnects with Loom
cargo xtask fuzz --all --runs push --seed 1 # the manual qualification budget
cargo xtask oracle --corpus         # compare the builds and test outcomes of subrosa and Cargo on the pinned corpus
cargo xtask mutants --since HEAD~1 --file 'src/store/**' # include changed fields and functions in the store
cargo xtask self-host               # subrosa formats, checks, builds, and tests this repository, then Cargo does
cargo xtask lab run all all all --plan # inspect comparisons and native host budgets without reserving a machine
cargo xtask lab run ripgrep deep macos-arm64 # reproduce one dependency edit on an Arm64 Mac (benches/README.md)
cargo xtask soak --seed 1 --hours 168 # the soak of parallel agent work, a long gate (--until STEP replays a seed)
cargo run --locked -- --help        # the `sr` binary
SUBROSA_BLESS=1 cargo test --locked --lib cli::   # rewrite CLI snapshots after an intended output change
```

For a focused fix, use only `-p NAME` or `--package NAME` pairs. Other options and the gate format every workspace.
Each run checks for public library items that only tests use.

Select the `build`, `cli`, or `formats` integration test binary with `--test`.
The CLI and format suites use their module names as case prefixes.
For example, `cargo xtask test -p subrosa --test cli -E 'test(/^lock::/)'` runs the lock suite.
Nextest counts tests outside the filter as skipped. `cargo xtask explore` selects only the Loom models.

Run the two ignored Windows tests only on a disposable host.
One changes the certificate stores. The other needs a password logon for the credential vault.

For a change to the private lint comparison, run the host checks in the `build` binary.

```sh
cargo xtask test -p subrosa --features toolchain --test build -E 'test(native_lint_comparison)'
```

For a new worktree, you can reuse a built `xtask` from a clean checkout with the same runner and pin.
Run this command there. Set `worktree` to the absolute path of the worktree under test.

```sh
cargo xtask test --manifest-path "$worktree/Cargo.toml" -p subrosa --features toolchain --test build -E 'test(native_lint_comparison)'
```

Nextest builds the selected package in that worktree. Run the gate in the worktree itself.
The trace checks that a source edit visits only its root and starts no compiler.
For a reference check, select Clippy in project settings. A crate attribute alone does not select the driver.
For a rule change, use `cargo xtask compare-lint` in rsc with the affected rule names.
For shared feature inputs, use `cargo xtask compare-lint --feature-corpus "$capture" --targets "$targets"` instead.
It includes the feature fixture and replays recorded invocations without rebuilding the projects.

`fix`, `test`, and `gate` share one implementation. Doctests run in the gate.

`cargo check` does not run Clippy. A `#[cfg]` condition can remove the last use of a value on another target.
With both targets installed, use this command to lint `xtask` for Linux and Windows from macOS.

```sh
cargo xtask fix -p xtask --target x86_64-unknown-linux-gnu --target x86_64-pc-windows-msvc
```

Review the automatic fixes before the local gate. A fix for one target can break another.

### Release Subrosa

Use a clean checkout of the reviewed commit on `main`. Set the same version in both manifests.
Keep the release key in the SSH agent on the signing Mac. Set Git's `user.signingkey` to its public key file.

1. Push the version tag. The [Release workflow](https://github.com/rebasedinc/subrosa/actions/workflows/release.yml) builds the six archives in parallel.
   A build stops when a linker reads a file from a source that `linked` in `xtask/src/dist.rs` does not approve.

   ```sh
   tag=$(.github/release-tag)
   git push origin "HEAD:refs/tags/$tag"
   ```

2. Approve the draft job for that commit in the `release` environment.
   GitHub checks the archives, attests their checksums and creates a draft with both installers.
   If a runner fails, rerun only its job. Keep the tag on the original commit.
3. Review the draft notes. After CI passes, publish from the same checkout on the signing Mac.

   ```sh
   cargo xtask dist publish "$tag"
   ```

The command checks CI, the tag, installers, checksums and GitHub provenance.
It signs missing checksums locally, verifies all six signatures and publishes the complete draft as the latest release.
The private key stays on the Mac.

Approve the container job for the same tag. It verifies the two static Linux archives and publishes the versioned image to GHCR.
The workflow attests the image index and prints its digest.

### Local checks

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
- **Observation version.** When you raise `OBSERVATION`, check both pins.
  Verify the source digest in `src/exec/tests.rs` and the macOS team action in `tests/build/team.rs`.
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

A static `sr` cannot supply the tracer that native tests need (owner, 2026-11-25).
`deny.toml` checks the dependency graph for each lane target, the local macOS lane and the run-only tier.
Only `cargo xtask gate` on the local development machine qualifies macOS AArch64. CI never qualifies it.
Each hosted lane must pass on its hosted image.

Pushes compare with the last main commit that passed CI. Pull requests compare with their base commit.
CI skips the native lanes and self-host when all changes affect only benchmark records in `benchmarks/`
or the recorded terminal demo. Changes to benchmark code in `benches/` or `xtask/` run all checks.
CI also runs all checks when it has no comparison commit.
Manual CI runs every lane and self-hosting. Publication requires their passing results on the tagged commit.

The Linux self-host job uploads two snapshots of its log. Each checkpoint waits up to ten minutes or until the command exits.
The job also uploads the final log.

## Long gates

The native CI lanes replay the committed fuzz inputs. Run the long checks on the reviewed commit.

1. Dispatch `gh workflow run fuzz.yml --ref main` for one fuzz campaign on the 16 GiB Linux x64 runner.
   Set the optional `sha` input to qualify an earlier commit on the same branch.
   Setup, testing, and uploads share a 60-minute job limit. The test step has a 50-minute limit.
   It runs `cargo xtask fuzz --all --runs push --seed 1`. Each target runs 20,000 inputs, except `nextest`, which runs 256 workspace imports.
   The job checks the count, seed, exit status, and findings for every target in the manifest.
2. Dispatch `gh workflow run fuzz.yml --ref main -f suite=mutation` for the release mutation audit.
   One worker runs `cargo xtask mutants release` in a disposable clone. Preview the selection with `--list`.
   The tests must catch every selected change to hashing, version selection, signed reviews and advisory indexes.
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

## Compare public projects

Select the Subrosa branch or tag in Actions. Each workflow also has a local command.

| Manual workflow | Example from this checkout | Default in Actions |
| --- | --- | --- |
| Supply chain | `cargo xtask supply-chain itoa@1.0.15` | `tokio` |
| Migration | `cargo xtask migrate github:tokio-rs/tokio` | `tokio` |
| Resolution | `cargo xtask resolve-compare` | `all` |
| Build compatibility | `cargo xtask compat build top:5000` | `top:5000` |
| Project comparisons | `cargo xtask projects top:100` | Migration, resolution and builds on the same 100 versions |

1. Give a crate name, an exact version such as `itoa@1.0.15`, a comma-separated list, or `top:N`.
   The ranking uses lifetime downloads. An unversioned name selects the newest stable non-yanked release.
   Supply chain and Migration also accept a public GitHub URL or `github:OWNER/REPO@REF`.
   Use a full commit to pin a repository. A local run also accepts a directory.
   Use the repository to test policy and workspace files that a published crate omits.
2. Select one platform, both Linux platforms, both with Windows x64, or `all`. The reusable workflow also accepts a comma-separated list.
   Supply chain and Migration assign up to 250 projects per job. Builds assign up to 1,000.
   Each of the first two workflows plans 160 comparison jobs for `top:10000` on `all`.
   Start with one project. Check job time and cost before increasing the selection.
   Resolution accepts either Linux platform or both. Each uses the same index commit and reads all target tables.
   A combined run resolves once on the first selected Linux host or Linux ARM64.
3. Read the summary in Actions. Download the report named for the check, selection, platforms, Subrosa commit and invocation.
   Local runs print the report directory under `benchmark_results/projects/`. They require Python 3.11 or later.
   Project code can run during these checks. Use a disposable host for untrusted inputs.

Open `summary.md` first. It shows coverage, outcomes and examples. The file `summary.json` records the exact inputs and evidence paths for each platform.
Platforms with identical evidence share one file. The report omits empty diagnostic files.

| Check | Evidence |
| --- | --- |
| Supply chain | `audits.jsonl` records each lock digest, exit status and finding. `issues.jsonl` keeps diagnostics and differences. |
| Migration | `issues.jsonl` identifies the project, workspace, stage, diagnostics and changed Cargo metadata. |
| Resolution | `differences.jsonl` records unique packages, features, bindings and resolver errors. The full index uses `differences.jsonl.gz`. |
| Build | `results.csv` records both outcomes and each lock digest. The file `issues.jsonl` keeps diagnostics from either tool, including warnings on success. |

### Supply chain and migration

Both checks discover Cargo workspaces in disposable copies. Neither runs an agent or the migration skill.
Each workflow freezes its own selection. Give both workflows the same exact versions or commit to compare identical roots.

**Supply chain.** The workflow runs `cargo xtask tools supply-chain` to prepare Cargo Audit and Cargo Deny.
Local comparisons use the installed tools. Each batch uses the RustSec revision that the candidate pins.
The report identifies the tool versions, revision and snapshot checksum. Registry withdrawals can change during a run.

1. Compare `sr audit --offline --file Cargo.lock` with Cargo Audit outside the project. Exclude yanks and workspace rules from this comparison.
2. Run Cargo Audit for `.cargo/audit.toml` and Cargo Deny for an existing Deny configuration.
   Use `sr audit --deny-exit-code` in the original Cargo workspace.
   Compare package, version, rule, severity and exit bits. Keep both missing and additional findings.
3. Run the workspace audit after import and again on the Cargo export. Repeat the original Cargo checks on the export.
   Review changed package counts even when all commands pass. A smaller scope can hide a finding.
   A matching refusal can show that a rule survived. A missing report cannot establish a match.

**Migration.** The worker runs `sr import` and `sr export --locked` in two clean copies with separate stores.
It compares diagnostics and file bytes after each command. It also compares locked Cargo metadata, enabled features and dependency bindings.
The report separates repeatable imports, equivalent metadata and policy preservation.
Both checks flag changes to Cargo policy text and new mandatory supply-chain checks. Neither check approves a stricter rule.
Keep the original check until the team reviews each difference. These comparisons do not establish build or test equivalence.

For collections, `before` and `after` show the removed and added entries. Unchanged dependencies and targets are absent.

### Resolution and builds

Resolution checks every non-yanked version by default. An equal graph contributes only to the count.
Build compatibility compares plain builds. Both tools start with the same archive and lock.
Both builds use the repository compiler. The worker sets that channel in each root toolchain file in the two build copies.
The `toolchain_overrides` field of `summary.json` lists each affected project and file. Migration retains the original toolchain files.
If the archive has no lock, Cargo generates one at the selection cutoff.
The existing `cargo xtask compat run` command also compares test targets and behavior.

The workflow reports differences for review. A complete run can have differences. Missing, duplicate or interrupted comparisons fail collection.
Rerun failed jobs to retain the successful batches. The worker artifacts and the selection expire after two days.
The combined report remains available for 30 days.

### Call a comparison from another workflow

Call either workflow independently. Each supports manual dispatch and `workflow_call`.
Use `projects.yml` for a combined run of migration, resolution and builds with `operation: all`.

```yaml
permissions:
  contents: read
jobs:
  compare:
    uses: ./.github/workflows/supply-chain.yml
    with:
      projects: itoa@1.0.15
      platform: linux-x64
  migrate:
    uses: ./.github/workflows/migration.yml
    with:
      projects: itoa@1.0.15
      platform: linux-x64
```

Require `needs.compare.result == 'success'` and `needs.compare.outputs.complete == 'true'` before using the counts.
Apply the same conditions to `needs.migrate`. Check the relevant count against the string `'0'` to require agreement.
Treat an absent count as missing evidence. Each caller gets the report name in `artifact`.
The `findings` output counts affected projects per check and platform plus index issues.
It includes warnings and matched policy findings. A check that did not run has no count.

| Output | Count |
| --- | --- |
| `supply_chain_differences` | Projects with changed decisions, package counts, enforcement, policy files or blocked checks |
| `migration_failures` | Projects with failed commands, different repeats, changed metadata or policy changes |
| `resolution_differences` | Roots with different graphs or a failure from only one resolver |
| `cargo_only` | Builds that passed with Cargo and failed with Subrosa |

These counts describe the selected versions. They do not measure a change from a previous release.

Use trusted Subrosa revisions. Do not pass secrets. Supply chain and Migration use disposable GitHub hosts.
Builds use the same host types by default. For long builds, set the repository variable `PROJECTS_RUNS_ON_ENV` to a separate RunsOn environment.
Use a stack without access to release credentials, caches or private services.
The build matrix assigns ten 16-CPU workers per Linux or Windows platform for `top:10000` on that stack.
Linux workflow workers run each package as a separate temporary user. The resolution worker only reads index data.
Windows, macOS and local workers run projects as the worker user. A complete report establishes coverage for these checks only.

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

## Public documentation

List each page once in [the documentation index](docs/README.md). Match the link text to the first heading.
Put workflows in `docs/people/` and operation contracts in `docs/agents/`.
The website takes both from the same release tag. The index sets the order of the guides.

For each public change, verify the guide and agent entry separately.
Keep the main procedure short. Link to optional details.
State all inputs, defaults, effects, outputs and failure conditions in the agent entry. Keep it compact and independent of the guide.

The CLI generates the command, diagnostic, manifest, configuration and environment references.
For an intentional change, compare `sr debug reference <page>` before and after the change.
Review each difference before updating the corresponding digest in `src/cli/tests.rs`.
