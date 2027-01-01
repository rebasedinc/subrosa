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
cargo xtask fix -p subrosa          # daily: format each source file, then lint and fix the selected package
cargo xtask test -p subrosa         # daily: tests of the selected packages; accepts Nextest filters with -E
cargo xtask gate                    # the full gate, once at the end of the work: each fix, then each check
cargo xtask gate --check            # the same with no writes
cargo xtask gate --check unit       # one part of the gate, as each CI job runs it: lint, replay, unit or integration
cargo xtask tools                   # install or repair the pinned tools
cargo xtask tools-check             # verify the toolchain and tools without installing anything
cargo xtask sha256 <file>...         # print SHA-256 digests through rscrypto
cargo xtask update [--check]        # the only command that changes lockfiles
cargo xtask update --workspace      # lock manifest changes and keep compatible dependency revisions
cargo xtask update NAME --precise VERSION # select a native package version or Git revision and keep standalone Cargo locks
cargo xtask update --manifest-path MANIFEST NAME --precise VERSION # select only fuzz/Cargo.toml or tools/resolve-compare/Cargo.toml
cargo xtask fuzz --all --seconds 120 # new inputs for each parser, as the pre-release runs them
cargo xtask oracle --corpus         # compare the builds and test outcomes of subrosa and Cargo on the pinned corpus
cargo xtask mutants --since HEAD~1 --file 'src/store/**' # include changed fields and functions in the store
cargo xtask release                 # check the signed archives of the newest commit of `main` on the signing Mac
cargo xtask lab run all all all --plan # inspect comparisons and native host budgets without reserving a machine
cargo xtask lab run ripgrep deep macos-arm64 # reproduce one dependency edit on an Arm64 Mac (benches/README.md)
cargo xtask soak --seed 1 --hours 0.25 --least 40 # parallel agent work against clean runs (--until STEP replays a seed)
cargo run --locked -- --help        # the `sr` binary
SUBROSA_BLESS=1 cargo test --locked --lib cli::   # rewrite CLI snapshots after an intended output change
```

`fix` formats each source file with `sr fmt` and gives its arguments to Clippy.
Each run checks for public library items that only tests use.

Select the `build`, `cli`, or `formats` integration test binary with `--test`.
The CLI and format suites use their module names as case prefixes.
For example, `cargo xtask test -p subrosa --test cli -E 'test(/^lock::/)'` runs the lock suite.
Nextest counts tests outside the filter as skipped.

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

One command on the signing Mac controls a release. GitHub builds and tests, and it holds no signing key.
Do this setup once:

- Keep the release key in the SSH agent. Set Git's `user.signingkey` to its public key file.
- Log in with `gh auth login --scopes workflow` as an administrator of the repository.
  `gh auth refresh --scopes workflow` adds the scope to an earlier login.
  Without this scope, GitHub refuses the release when a later commit on `main` changed a workflow file.
- Turn on immutable releases in the settings of the repository.
- Install the [WarpBuild](https://www.warpbuild.com/docs/ci/quick-start) app in the organization, and give it this repository.
  Let public repositories use the runner group `Default` of the organization.
  The macOS jobs of a release run on machines of WarpBuild, and each minute costs money.

Then do these steps for each release:

1. Set the version in `subrosa.toml`. Run `cargo xtask update --workspace` and rewrite the CLI snapshots.
   Push the commit to `main`.
2. Check the commit from a clean checkout. This step creates no tag and no release.

   ```sh
   cargo xtask release
   ```

3. Write the release notes in `target/NOTES.md`, which Git ignores. Publish with the same command and that file.

   ```sh
   cargo xtask release target/NOTES.md
   ```

You can start with step 3, which also checks the commit. Only one start can run at a time.
After a failure, start the same command again. A check that passed does not run again. The command does these steps:

1. It takes the newest manual CI run of the commit, or starts one, and waits for it. That run also builds and attests the six
   archives. A new run needs the newest commit of `main`.
   If CI fails, the command names each failed job and stops. `--override` starts the next two steps before CI passes.
2. It checks the GitHub provenance of each archive and signs its checksum. The private key stays on the Mac.
3. It starts `pre-release.yml` with each check that has no pass yet. Each job is one pass.
   At the same time, the Mac runs the full gate, unless the last gate that passed had the same commit.
4. It finds the last agent run of the [migration skill](skills/subrosa-migrate/SKILL.md) in the Git reference `refs/skill`.
   That run counts until the skill changes, or a file that an import or an export writes in a pinned repository.
   The command then names what changed and stops. Run `cargo xtask skill` with one of the repositories and start again.
5. It writes `target/dist/report/report.json` for the website. Only this result file accompanies the release.
   The report starts at v0.4.0. It contains the release version and measurements from that build.
   A missing study has a null value. A missing file from a required job stops the release.
   The signing Mac retains the private report under `~/.local/state/subrosa/qualification/releases/` for regression checks.
   Keep the previous release record there. The command checks the formatter against that record when the inputs match.
6. With release notes and a green CI run, it uploads the files to a draft and compares each checksum.
   Then it publishes the draft, and GitHub creates the tag in the same step.
   `release.yml` publishes the two static Linux archives as the container image on GHCR and attests its index.

`CHECKS` in `xtask/src/release.rs` is the table of the checks. A new check is one more row there.

| Check | It proves that | It runs again after a change of |
| --- | --- | --- |
| `install` | Each platform updates the public release, rolls it back and installs the new one. Then it formats a new project without rustfmt, a toolchain or a network, and runs it | an archive |
| `fuzz` | Each parser takes new inputs for two minutes | the product, `fuzz/` or `xtask/src/fuzz.rs` |
| `soak` | Ten runs of parallel agent work give the results of clean runs while the store evicts | the product, `xtask/src/lab.rs` or `xtask/src/soak.rs` |
| `migrate` | The pinned repositories keep their graph and their policy through an import and an export, and `sr` builds them on Linux, Windows and macOS. Each command of the migration skill works | the product, `benches/`, `xtask/src/bench.rs` or `xtask/src/compat.rs` |
| `audit` | `sr audit` misses no finding of Cargo Audit or Cargo Deny in the same repositories | the same files or `xtask/src/toolchain.rs` |
| `builds` | Of 1,000 crates and the pinned repositories, `sr` builds each one that Cargo builds and passes each test that Cargo passes | the same files as `migrate` |
| `resolve` | `sr` has a dependency graph for each crate on crates.io for which Cargo has one. 50 crates whose graphs differ build and pass their tests with the graph of `sr`, as with that of Cargo | the same files as `migrate` or `tools/resolve-compare/` |
| `benchmark` | The candidate needs at most 10% more time and disk space than the last release, and it compiles and tests no more. A second run must repeat a slowdown before it stops a release. The first two releases with this check only get a warning | the same files as `migrate` or the lab in `xtask/src/lab.rs` and `xtask/src/lab/` |
| `pull-request` | `sr` reports each planted defect that Cargo reports, and it runs as many tests as Cargo. What a pull request costs has a result for `sr`, Cargo, nextest and sccache. A cost stops no release | the same files as `benchmark` |
| `editor` | `sr lsp` does not crash during 500 random edits, and it answers as a new `sr lsp` does. Its answers, time and memory have a result beside those of rust-analyzer and Rust Glancer | the same files as `benchmark` |
| `format` | `sr fmt` loses no word of 1,000 crates and three repositories, and its second run changes nothing. It has no listed defect of rustfmt, needs no toolchain, and takes at most half of the CPU time of `cargo fmt`. `cargo fmt` changes no more of its texts than for the last release | the same files as `benchmark` |

The product is each file that an archive is built from. `OTHER` in the same file names the directories that are not in it.
Each check also runs again after a change of a file in `RECIPE`, or of the workflow on `main`.
Each job has its own seed, which changes with its inputs. The workflow keeps the records of a job for 90 days. A pass counts for the
same time. A job that supplies public measurements also needs the same commit and archive checksums.
An exception in `benches/exceptions.toml` that has ended stops a release, because an old pass can depend on it.
An archive build stops when a linker reads a file from a source that `linked` in `xtask/src/dist.rs` does not approve.

CI also attests the dependencies of each archive as an SPDX document. Verify them with the downloaded archive:

```sh
gh attestation verify "$archive" --repo rebasedinc/subrosa --predicate-type https://spdx.dev/Document/v2.3
```

### Local checks

`cargo xtask gate` runs four parts. CI gives each part to its own job on each native lane.
A full gate that passes on a clean checkout records its commit in the Git reference `refs/gate`.
`git reflog show refs/gate` lists each commit that passed.

Each part first checks the toolchain and components in `rust-toolchain.toml` and the tool versions in `xtask/src/toolchain.rs`.
It reports each version and each environment override it ignores. It also makes these checks:

- Each fuzz target has a committed corpus and each corpus has a target.
- Each main workspace member inherits the workspace lints.
- The native and Cargo lockfiles do not change during the run.

1. **`lint`** formats each source file with `sr fmt`, checks for public library items that only tests use, and runs Clippy.
   It then checks the Cargo files that `sr export` generates. By default, it applies formatting, Clippy fixes, and export changes.
   Pass `--check` to report differences without editing source files.
   It checks public and private documentation with rustdoc and treats warnings as errors.
   cargo-deny checks advisories, licenses, bans, and sources for each workspace in `WORKSPACES`.
   The full gate runs rustdoc and Clippy in two halves at the same time. One half has the documentation and Clippy on
   the main workspace. The other half has Clippy with the release features and on `fuzz/`.
2. **`replay`** runs the committed fuzz inputs with `sr test --locked --profile replay kind:fuzz`.
   A panic or a failed assertion fails the replay.
   On Unix, a positive `SUBROSA_FUZZ_RUNS` adds live fuzzing under AddressSanitizer. The default is zero.
   Each target starts with a fresh corpus and a fixed seed. Set `SUBROSA_FUZZ_SEED` to select another seed.
   The gate rejects nonnumeric values for either variable. Reproduce a failure with `cargo xtask fuzz <target> --runs N --seed S`.
   The pre-release runs a longer campaign ([Long gates](#long-gates)).
3. **`unit`** runs the tests inside the libraries with `sr`, which the selector `kind:lib` takes.
4. **`integration`** runs all other tests and the doctests with the opposite selector `!kind:lib`.
   The full gate runs the replay and all tests as one step with `kind:*`.

The replay and the tests share compiled units and retain file names and line numbers.
Test settings come from `.config/nextest.toml` through `[test]` in `subrosa.toml`.
The gate reports every failure, disables retries, and treats flaky results as failures.

## Determinism contract

- **Toolchain.** The nightly pinned in `rust-toolchain.toml`, everywhere: local, CI, fuzzing, benchmarks, and
  releases. Advance the date only after you review each release note in between and get a clean
  `cargo xtask gate`. There is no `rust-version`, because a release number cannot express a nightly
  requirement.
- **Environment.** Each Cargo command that xtask runs follows these rules:
  - It removes the variables selected by `run::overrides`, including ambient profile variables and target compiler flags.
    It cannot bless snapshots. An empty `RUSTDOCFLAGS` overrides the flags in Cargo configuration, and so does
    `RUSTFLAGS`, which holds only `-Zthreads=4`.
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
  `xtask/src/run.rs`: the main one and `fuzz/`. Routine commands use `--locked`. Only `cargo xtask update` changes
  resolution.
- **Observation version.** `observation/build.rs` derives `OBSERVATION` from the sources that observe a run.
  When you add such a source, add its path to the list in that file.
- **Bytes.** `.gitattributes` makes each text file LF and keeps conformance fixtures and fuzz corpora
  byte-exact. `sr fmt` writes LF.
- **Generated files** say how to generate them again: `src/cli/width_table.rs`
  (`cargo xtask unicode <ucd-dir>`), `tests/fixtures/semver/` (`fuzz/examples/semver_oracle/`), and CLI snapshots
  (`SUBROSA_BLESS=1`). Generated workspaces and benchmark checkouts use a git with no global configuration, a fixed
  identity and fixed dates, and no line-ending conversion.
- **Nightly capabilities in use.** `-Zsanitizer=address`, owned by `xtask fuzz` and validated by each Unix
  `cargo xtask gate`. `-Zthreads=4`, owned by the alias in `.cargo/config.toml`, by `run::cargo_in` and by the profile `replay`. The
  `Allocator` API, which needs no gate from 1.101, owned by `sys::rt::Charge`. No `#![feature]` gates.

## Lanes

The native lanes in `.github/workflows/ci.yml` cover Linux x64 and Arm64 with glibc, and Windows x64 with MSVC.
Each lane runs the four parts of the gate as parallel jobs on standard GitHub-hosted runners.
One more Linux x64 job runs `cargo test`, which starts the tests of a binary in one process.
The Linux jobs compare the kernel's memory kill count with the counts from the two memory recovery tests.
An unexplained kill fails the job.

A static `sr` cannot supply the tracer that native tests need.
`deny.toml` checks the dependency graph for each lane target, the local macOS lane and the run-only tier.
Only `cargo xtask gate` on the local development machine qualifies macOS AArch64. CI never qualifies it.
Each hosted lane must pass on its hosted image.

Pushes compare with the last main commit that passed CI. Pull requests compare with their base commit.
CI skips all of these jobs when the changes affect only benchmark records in `benchmarks/`
or the recorded terminal demo. Changes to benchmark code in `benches/` or `xtask/` run all checks.
CI also runs all checks when it has no comparison commit.
Manual CI runs every job. A newer run on the same branch cancels the older one.
Each run on `main` also builds the five release archives of Linux and Windows.
Only a manual run on `main` builds the archive of macOS, on a machine of WarpBuild. That run attests all six archives.

## Long gates

CI replays the committed fuzz inputs. The [pre-release](#release-subrosa) runs a campaign of each fuzz target and ten soaks.
After a change to a parser, the store or the machine admission, run the matching check before the push.

- **Fuzz.** `cargo xtask fuzz TARGET --seconds 600` runs one target. It copies each input that it finds to `fuzz/artifacts/TARGET/`.
  Correct the cause. Then copy the input into `fuzz/corpus/TARGET/` as a regression.
- **Soak.** `cargo xtask soak --project semver --seed 1 --hours 0.25 --least 40` drives parallel commands in worktrees of one project.
  It compares samples with clean runs. `--least` also requires that the store evicts. Set `SUBROSA_STORE_SIZE=1GiB` for that, or `128MiB` on macOS.
  Find the records under `$XDG_STATE_HOME/subrosa/qualification`. The default state directory is `~/.local/state`.
  Use the same seed and `--until <step>` to replay a difference.
- **Mutation audit.** The tests must catch each selected change. Preview a selection with `--list`, then run it without that flag.
  Keep the selection and the outcomes. Investigate survivors, timeouts and missing outcomes.

  ```sh
  cargo xtask mutants --since initial --file 'src/store/**' --file src/exec/reuse.rs \
    --file src/ops/release.rs --file src/ops/release/receipt.rs --file 'src/format/**' \
    --file src/digest.rs --file src/sys/net/tls.rs --list
  ```

`benches/` contains the executable benchmark, pinned inputs, and reproduction commands.
Its guide shows how to [compare the speed of two releases](benches/README.md#compare-with-the-last-release).
`benchmarks/` contains historical studies. Do not use them for a release report.
Use `cargo xtask` for contributor checks. The workflows use the helper scripts under `.github/`.
The release archives include the public installers from `installer/`. The registry tool in `registry/` builds the signed package index.

## Compare public projects

These commands compare Subrosa with Cargo on public projects. Each one runs from this checkout on the current host.

| Check | Example |
| --- | --- |
| Supply chain | `cargo xtask supply-chain itoa@1.0.15` |
| Migration | `cargo xtask migrate github:tokio-rs/tokio` |
| Resolution | `cargo xtask resolve-compare` |
| Builds and tests | `cargo xtask compat build top:100` |
| One pull request | `cargo xtask compat pull-request ripgrep --sr PATH` |
| Language server | `cargo xtask compat editor ripgrep --sr PATH` |
| Formatter | `cargo xtask compat format top:100 tokio --sr PATH` |
| Migration by an agent | `cargo xtask skill github:hyperium/hyper` |
| Migration, resolution and builds on one selection | `cargo xtask projects top:100` |

1. Give a crate name, an exact version such as `itoa@1.0.15`, a comma-separated list, or `top:N`.
   The ranking uses lifetime downloads. An unversioned name selects the newest stable non-yanked release.
   Supply chain, Migration and Builds also accept a public GitHub URL or `github:OWNER/REPO@REF`. The first two accept a directory.
   The migration by an agent takes one repository.
   Use a full commit to pin a repository. `pinned` selects the repositories of the [pre-release](#release-subrosa) for these two,
   and `pinned:K/N` the part K of N of them.
   For Builds, `list:K/N` selects the part K of N of the 1,000 crates in `benches/compat/crates.txt` and of these repositories.
   Each command runs the `sr` of this checkout. Give `--sr PATH` last to select that of a release archive.
   Use the repository to test policy and workspace files that a published crate omits.
2. Start with one project. Check the time and the disk use before you increase the selection.
   Resolution needs a Unix host and reads all target tables. The commands require Python 3.11 or later.
   Project code can run during these checks. Use a disposable host for untrusted inputs.
3. Read the report in the directory under `benchmark_results/projects/` that the command prints.
   One pull request, Language server and Formatter need Linux x64. They take the names in their help text and write their section
   of `report.json` under `benchmark_results/`. Formatter takes crates first, then the repositories whose costs it measures.
   Start One pull request, and Formatter with a repository, through `.github/run-with-memory --benchmark`.

Open `summary.md` first. It shows coverage, outcomes and examples. The file `summary.json` records the exact inputs and evidence paths.
The report omits empty diagnostic files. When a command makes more than one comparison, each one has a directory of its own.

| Check | Evidence |
| --- | --- |
| Supply chain | `audits.jsonl` records each lock digest, exit status and finding. `issues.jsonl` keeps diagnostics and differences. |
| Migration | `issues.jsonl` identifies the project, workspace, stage, diagnostics and changed Cargo metadata. |
| Resolution | `resolution.csv.gz` holds a line for each crate: the packages, the copies and the error of each tool, and the packages that differ. `builds.jsonl` compares the tests of 50 crates whose graphs differ. |
| Builds and tests | `builds.jsonl` holds one row for each project and tool: the result, the counts of its tests, the reason and the lock digest. `issues.jsonl` names each test that differs, and keeps the diagnostics of the builds. |
| Migration by an agent | `agent.json` holds the two reports of the agent, and `migration.patch` its changes. `builds.jsonl` compares the tests. |

### Supply chain and migration

Both checks discover Cargo workspaces in disposable copies. Neither runs an agent.
Each command freezes its own selection. Give both commands the same exact versions or commit to compare identical roots.

A workspace that differs or has no verdict fails the command. An entry in `benches/exceptions.toml` excuses one known failure.
It names the project, the workspace, the cause and the last day. The report also names each entry that nothing needs.
The checks do not judge a workspace that Cargo refuses. They also skip a pinned workspace without a lock, because a new lock
selects other versions each day.

**Supply chain.** Run `cargo xtask tools supply-chain` one time to install Cargo Audit and Cargo Deny.
Each batch uses the RustSec revision that the candidate pins.
The report identifies the tool versions, revision and snapshot checksum. Registry withdrawals can change during a run.

1. Compare `sr audit --offline --file Cargo.lock` with Cargo Audit outside the project. Exclude yanks and workspace rules from this comparison.
2. Run Cargo Audit for `.cargo/audit.toml` and Cargo Deny for an existing Deny configuration.
   Use `sr audit --deny-exit-code` in the original Cargo workspace.
   `sr` must report each package, version and rule that a Cargo tool reports, with the same severity or a higher one.
   It can report more, because it reads each package of the lock.
3. Run the workspace audit after import and again on the Cargo export. The three audits must be equal.
   Repeat the original Cargo checks on the export. They must give the first result.
   Review changed package counts even when all commands pass. A smaller scope can hide a finding.
   A matching refusal can show that a rule survived. A missing report cannot establish a match.

**Migration.** The worker runs `sr import` and `sr export --locked` in two clean copies with separate stores.
It compares diagnostics and file bytes after each command. It also compares locked Cargo metadata, enabled features and dependency bindings.
Last, it runs `sr build --locked`. When that build fails, Cargo builds the project too. Only the same errors from Cargo excuse it.
For a pinned repository that a free runner cannot build in time, it plans the build. On Windows, `pinned` leaves out these repositories and axum, whose examples link `libpq`.
`cargo xtask migrate pinned` first runs each command of the [migration skill](skills/subrosa-migrate/SKILL.md) on one repository.
With parts, the first one does this.
The report separates repeatable imports, equivalent metadata and policy preservation.
Both checks flag changes to Cargo policy text and new mandatory supply-chain checks. Neither check approves a stricter rule.
Keep the original check until the team reviews each difference. These comparisons do not run a test of a project.

For collections, `before` and `after` show the removed and added entries. Unchanged dependencies and targets are absent.

**Migration by an agent.** The command lets Claude Code migrate a private copy with the skill. The agent gets the two requests of
[the guide](docs/people/migrate-cargo.md). It can start `sr`, `cargo` and `git`, and edit files in the copy.
Then the command compares each test of the migrated project with `cargo test`, as Builds does. A difference fails it.
A run that passes becomes the record of the release. The command needs the login of Claude Code on this machine and the results of
`migrate`, which `cargo xtask release` downloads.

### Resolution and builds

Resolution takes the version of each crate that crates.io published last. Without a selection it takes every crate that is not yanked.
It compares the dependency graph of `sr` with the graphs of Cargo and of Buck2. A copy is each version of a crate after the first one.
Reindeer writes the build files of Buck2 and takes its versions from Cargo. The tool applies the rule of Reindeer before Cargo resolves.
Reindeer takes the newest line of a range such as `>=2, <8`. It stops at an open range such as `>=2` until a person writes a rule.
When the graphs of `sr` and Cargo differ, Cargo reads the graph of `sr` as a lock. `sr` fails when Cargo does not give that graph.
A resolve that takes more than 10 seconds also fails. Give `--index COMMIT` last to repeat a run with the same commit of the index.

Then it builds and tests 50 crates whose graphs differ, the popular ones first. A crate often carries the lock of its author, which
decides the graph of both tools. So the worker deletes that lock, and each tool makes its own graph from the same versions.

Builds runs `cargo build` and `sr build` in two copies of the project, before an import. Both start with the same source and lock.
When both builds work, it runs `cargo test` and `sr test` and compares each case by package, target kind, target name, case name and outcome.
A difference counts when two more runs of both tools repeat it. The report names a test that fails only sometimes under one tool as flaky.
Cargo runs no test when one test program does not compile. An incomplete run gives no compatibility verdict. A late error or unexplained exit invalidates the result.
A test run stops after 10 minutes. When only `sr` gives no test result, the tests differ. `sr` replaces a trybuild test with one test for each of its files, and Cargo prints the same names.
Both tools use the repository compiler. The worker sets that channel in each root toolchain file in the two copies.
The `toolchain_overrides` field of `summary.json` lists each affected project and file. Migration retains the original toolchain files.
Both copies of a crate build as a dependency does. They lose the `.cargo` directory of the crate and `[lints.cargo]` of its manifest, and
rustc gets `--cap-lints=warn`.
If the project has no lock, Cargo generates one at the selection cutoff.
`cargo xtask compat list` renews the list of the 1,000 crates from crates.io.

On Linux x64, Builds also gives each crate to Buck2. Reindeer writes the build files, and `benches/programs.py` pins both programs.
The project is the one of `buck2 init`, with a program that depends on the crate. The crate has its default features and the same lock.
Reindeer stops at a package with a build script until a person writes a rule for it. So Buck2 has two results for a crate.
The first one is without a rule, and then the crate needs one. In the second one, each such package has the rule that runs its script.
Reindeer writes no target for a test, so Buck2 runs none. No result of Buck2 stops a release.
When a download or the server of Buck2 fails, the result is unavailable. It says nothing about the crate.
The machine needs `clang`, `lld` and `zstd`.

These two checks fail when Cargo has a graph, a build or a passed test that `sr` does not have. An entry in
`benches/exceptions.toml` excuses the losses that it names, with their cause, until its last day.
Each other difference stays in the report for review. A missing, duplicate or interrupted comparison also fails each command.

## Tools

The pinned toolchain, rustup, two tools, and an old compiler. `TOOLS` in `xtask/src/toolchain.rs` pins the tools and
is the only authority for their versions. `cargo xtask tools` installs them from source with the pinned nightly and
`--locked`. `OLD_RUSTC` in the same file pins the old stable compiler that tests of an older toolchain use (rustc
1.78.0). `cargo xtask tools` installs it through rustup, and `cargo xtask tools-check` requires it.
The mutation audit uses `cargo xtask tools mutation`. It installs only Nextest and the cargo-mutants version in `xtask/src/mutants.rs`.

| Tool | Configuration |
| --- | --- |
| cargo-nextest | `.config/nextest.toml` (its `nextest-version` is checked against the pin) |
| cargo-deny | `deny.toml` |

`sr` compiles no C or C++: `deny.toml` bans the crates that build or link it.

## Public documentation

List each page once in [the documentation index](docs/README.md). Match the link text to the first heading.
Put workflows in `docs/people/`, the guide of each part of rsc in `docs/rsc/`, and operation contracts in `docs/agents/`.
A guide in `docs/rsc/` names its `sr` command in the first sentences. Each other page names only the command.
The website takes these pages from the same release tag. The index sets the order of the guides.
A guide in `docs/rsc/` can link to its reference pages in `docs/content/<guide>/` of the rsc repository. The website shows them below the guide, at the rsc commit in `Cargo.lock`.

For each public change, verify the guide and agent entry separately.
Keep the main procedure short. Link to optional details.
State all inputs, defaults, effects, outputs and failure conditions in the agent entry. Keep it compact and independent of the guide.

The CLI generates the command, diagnostic, manifest, configuration and environment references.
For an intentional change, compare `sr debug reference <page>` before and after the change.
Review each difference before updating the corresponding digest in `src/cli/tests.rs`.
