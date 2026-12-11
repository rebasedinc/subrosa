# Migrate from Cargo

Move a Cargo project to Subrosa, and read the import report.

Follow an agent through an ast-grep migration on macOS. The recording covers skill installation, Cargo and Subrosa tests, and a structural search.
[Watch the terminal walkthrough](../../assets/ast-grep-migration.mp4) · [Download the terminal recording](../../assets/ast-grep-migration.cast.gz)

Bun's Rust workspace provides a larger example. The guide builds `bun_hpack`, compares its 57 codec tests, and identifies the settings that changed on export.
[Bun migration example](../../benchmarks/bun/README.md)

## Use the migration skill

The `sr` executable includes the migration instructions, tool and CI references, and a template for your project's agent instructions.

1. Open the Cargo checkout you want to assess. Run `sr skill install --help` to check the executable on your path.
   The signed `subrosa-v0.1.0` binary predates the installer. If it reports `SR0001`, select a newer executable. [Build from source](../../README.md#try-it-on-your-cargo-workspace)
   Run `sr --format json --version` to identify your build.
2. Install the skill in the shared project directory.

   ```console
   $ sr skill install
   Installed `.agents/skills/subrosa-migrate`
   Registered in AGENTS.md
   ```

   The command installs at the Git checkout root. Outside Git, it uses the current directory.
   It works offline with the files from the running executable.
   It registers the skill in every existing root `AGENTS.md` and `CLAUDE.md`.
   When neither file exists, the shared install creates `AGENTS.md`. The Claude Code install creates `CLAUDE.md`.
   The installer preserves existing text and updates a shared link target once. An instruction link must stay inside the checkout.
3. Open your agent in the project. Codex discovers skills in `.agents/skills/`.
   If Claude Code does not list `/subrosa-migrate`, install the skill in its project directory.

   ```console
   $ sr skill install --agent claude-code
   Installed `.claude/skills/subrosa-migrate`
   Registered in AGENTS.md
   ```

4. Ask for the scope you want. For an assessment, enter `Use the migration skill to assess this repository before import.`
   For a whole migration, enter `Use the migration skill to migrate this entire repository from Cargo to Subrosa.`
   Select `$subrosa-migrate` in Codex or `/subrosa-migrate` in Claude Code.
   Codex suggests an assessment. Use the whole-migration request above to authorize an import.
5. For a whole migration, review every workspace and the project's build products in the inventory.
   Compare the original Cargo build and named tests with the native build and tests after import.
   Verify required Cargo exports and record any workflow that still needs Cargo.

   Use `cargo metadata --no-deps --format-version 1` in each workspace to identify its targets.
   A directory named `examples` can contain binary packages. Cargo lists each target's kind under `packages[].targets[].kind`.
   `sr build --workspace` builds libraries and binaries. For example and benchmark targets, use `--kind example` and `--kind bench` in separate builds.
   Keep the Cargo feature selection in each build.

Running the installer again checks the bundle and restores a missing registration. Matching registrations stay in place.
SR0020 identifies a conflicting skill file or instruction file. Correct the reported cause and run the installer again.
To change releases, move the old directory aside, run the new installer, and review any local edits.

From a Subrosa source checkout, an agent can also open `skills/subrosa-migrate/SKILL.md` directly.
Give the agent the path to that file and the checkout to assess. Use the Subrosa revision that matches your executable.
Run `sr skill install` in the project to register a matching copy installed from source.

## Try the project first

1. Open the root of your Cargo workspace.
2. Build it as a trial. These lines come from the `semver` example.

   ```console
   $ sr build
   build        passed    465ms  3 units compiled
   Trial outputs in `target/.subrosa/semver-b85c52e4326f`. Run `sr import` to keep the project.
   Import report: 2 unsupported above, 1 at a boundary, 5 native facilities. `sr import --check` gives each line.
   ```

   The trial reads the Cargo files as `sr import` does. Subrosa writes its trial outputs under `target/.subrosa/`.
   Project build scripts and tests can also write files.
   Each warning above the status is an unsupported line of the import report: a Cargo behavior that the trial does
   not keep. `sr check`, `sr test`, `sr run`, and `sr doc` run as a trial too.
   Commands that require native manifests stop with `SR1010`. With `--locked`, a missing or stale `Cargo.lock` gives `SR6008`.
   If the project ignores `Cargo.lock`, keep the lockfile from the Cargo baseline for the Subrosa trial.
   Record its digest with the test results so both runs identify the same dependencies.

3. To evaluate CI before import, run `sr ci --locked` in an optional job with a committed `Cargo.lock`.
   Compare its workspace checks and test results with your required Cargo job. [Try CI on a Cargo workspace](ci.md#try-ci-on-a-cargo-workspace)
4. To remove the trial outputs, run `sr clean`. It keeps Cargo's own build outputs.

The trial and import read a single built-in `build.target` from the project's Cargo configuration.
Import writes that target to `default-target`. Export keeps the original Cargo configuration.
A Cargo patch scoped to a source URL stops migration with SR3003. The Cargo files keep their original bytes.

## Preview the changes

1. Open the root of your Cargo workspace.
2. Run `sr import --check`. It imports into a private copy and builds that copy once.
   The build uses the machine store for dependencies, toolchains, and compiled outputs.
   The checkout keeps its files. A copy that exceeds the size bound stops with `SR3016`.

   To measure the five phases with an empty store, run `sr import --trial`.
   It reports fetch, cold build, warm no-op, second worktree, and leaf edit.
   For a Cargo comparison, use the same compiler, target, packages, and project flags. Record any unsupported settings in the import report.

3. Read each diagnostic that names a project file or a setting. The report gives the reason and a correction when one exists.

   | Code | What to check |
   | --- | --- |
   | `SR3002` | Check the named setting. For example, the Cargo export omits `package.authors`. |
   | `SR3003` | Set the key by hand. For example, name a test runner by its path from the workspace root. |
   | `SR3004` | Check the native replacement. For example, the import recognizes the fuzz crates in `semver`. |
   | `SR3006` | Put machine-specific settings, such as a credential provider, in the machine configuration. |
   | `SR3010` | The project keeps the Cargo test layout. Review the proposed `sr fix` separately. |
   | `SR3015` | The export cannot check the packages that Cargo locks, or `subrosa.lock` lacks one. Run the command that the help names. |

   Run `sr explain <code>` for the full explanation of a code.

## Apply the import

Run `sr import --apply-fixes` to update literal Cargo commands in `justfile` and `Makefile.toml`.
A release binary can also move a plain Dependabot schedule for the root Cargo package to a pinned GitHub workflow.
The workflow uses the same calendar interval at 05:17 UTC. Other ecosystems keep their entries.
Review custom schedules, groups, and registries in the CI guide. [Scheduled dependency updates](ci.md#scheduled-dependency-updates)

In a terminal, `sr import` lists the affected files and asks before it edits them.
CI and agents must pass the flag to apply the edits. Review any remaining commands in the import report.

1. Check `git status --short` before import. Account for the installed skill, its registration, and any other edits.
   Run the import. The first four lines below name the native files of the example.

   ```console
   $ sr import
   wrote subrosa.toml
   wrote fuzz/subrosa.toml
   wrote subrosa.lock
   wrote subrosa.fuzz.lock
   ```

   The native files become the project inputs. The report also names each Cargo file that the export rewrites.
   Review the changes in Git before you commit them.

   Import and export preserve Cargo's publication setting. An unrestricted package can publish to any configured registry.
   A registry list restricts publication to its entries. A private package stays private.
   You can build before you supply publication metadata. `sr package` and `sr publish` check every selected package and its packaged dependencies.

   With Cargo's default feature scope, the import writes `unify-exempt = ["*"]` under `[policy]` in the root manifest.
   A build enables dependency features from its selected packages. An unselected member cannot enable a feature in your binary.
   To use this policy in an earlier import, add the setting. To share dependency features across the domain, remove it.
   The import preserves nightly Cargo's workspace-wide setting when the project enables it.
   For Cargo's per-package setting, the import report explains how to build each package separately.

   In semver 1.0.28, SR3004 names a `serde` dependency under `cfg(any())`. That condition selects no target.
   The import removes that edge from `Cargo.lock`. Run `cargo metadata --locked --offline` to check the imported lock with Cargo.

   For the default crates.io index, Subrosa reads regular `.crate` files from Cargo's sparse registry cache.
   Subrosa uses `CARGO_HOME` first. Otherwise it reads `.cargo` under `HOME` on Unix or `USERPROFILE` on Windows.
   If neither variable gives a location, Subrosa uses the configured registry.
   The first fetch or build checks each archive against its locked SHA-256 checksum.
   If permissions or the directory layout block the cache, an online fetch uses crates.io.
   If the lock uses only crates.io, install the toolchain and cache each required archive with Cargo.
   Then run `sr fetch --locked --offline`.
   A damaged archive gives SR4008 offline. Run `sr fetch --locked` online to download a verified copy.

2. Check the imported project.

   ```console
   $ sr check
   check        passed   14.67s  3 units compiled
   ```

3. Run its tests. This is the final line from the example.

   ```console
   $ sr test
   test         passed   15.91s  69 units compiled · 3 units reused · 38 tests passed
   ```

4. Compare the test names and outcomes with those of the original Cargo worktree.
5. Review each change to a feature, build script, test layout, or exported file before you adopt it.

A build script that runs Cargo can require extra configuration. [Nested builds](reference/nested-builds.md)

Import reads package, source, license, and advisory rules from `deny.toml` and `.cargo/audit.toml`.
Review each reported setting and each exception before retiring the corresponding Cargo check.
Require `supply-chain` in the root policy and run `sr ci --locked` for your target and feature contexts. [Dependency policy](ci.md#check-dependency-policy)

An import preserves Cargo's `split-debuginfo` profile setting. Each compiler uses a layout that it supports for its target.
For an older import, replace the generated `"-Csplit-debuginfo=unpacked"` entry in the profile's `rustflags` with `split-debuginfo = "unpacked"`.
Keep the other flags in their original order.

## Check nested Cargo workspaces

A nested workspace can keep its own lock and depend on a package in the parent workspace.
Run `sr import` inside each workspace that the root import omitted.
For a cargo-fuzz workspace, build its targets with `sr build --locked --kind fuzz --profile fuzz --sanitize address`.
Use the same nightly, target, and features as the Cargo build.

Run `cargo metadata --locked --format-version 1` in each workspace that keeps Cargo files.
Compare its package sources and dependency edges with the original Cargo result.
A root patch can supply a local member for a registry dependency. A separate workspace can still need the published crate.
Keep the original version and set `registry = "crates-io"` on that native dependency. Keep the root patch.
Run `sr export` and check both workspaces again.

## Example from Bun

Bun's Rust workspace pins a nightly compiler. Use that compiler for both sides of the comparison.
After import and code generation, build the libraries and run the codec tests in Bun's checkout.

```sh
bun_toolchain=$(rustc +nightly-2026-11-14 --print sysroot)
sr --set "toolchains.nightly-2026-11-14=$bun_toolchain" build --workspace --kind lib --locked
sr --set "toolchains.nightly-2026-11-14=$bun_toolchain" test --locked -p bun_hpack crate:codec
```

All three builds passed the same 57 codec tests. The comparison includes the original Cargo workspace and the exported Cargo workspace.
[Source revisions, code generation, and results](../../benchmarks/bun/README.md)

## Next

- [First steps](first-steps.md)
- [Return to Cargo](export.md)
- [The native manifest](manifest.md)
