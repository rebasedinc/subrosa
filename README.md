<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/subrosa-github-dark.svg">
  <img src="assets/subrosa-github-light.svg" alt="Subrosa">
</picture>

**Subrosa (`sr`) builds, checks and tests Rust projects.**
Reuse compiled crates and passing test results across terminals, Git worktrees, and projects.
If you change a file that only one test reads, Subrosa can rerun that test without recompiling.

Try `sr test --locked` in a trusted Cargo workspace. Keep `Cargo.toml` and `Cargo.lock` unchanged.

[Install](#install) · [Try it](#try-it-in-a-cargo-workspace) · [For agents](#verify-test-results-with-an-agent) · [Migrate](#move-a-workspace-to-subrosa) · [Tools](#manage-rust-and-project-tools) · [CI](#run-the-same-checks-in-ci) · [Benchmarks](#benchmarks) · [Guides](docs/README.md) · [subrosa.sh](https://subrosa.sh)

## Install

Subrosa is in beta. The installer verifies the [latest release archive](https://github.com/rebasedinc/subrosa/releases/latest) against a signed checksum.
You can install without Cargo.

**macOS on Apple silicon and Linux on x64 or Arm64** need `curl`, `tar`, and OpenSSH with `ssh-keygen`.

```sh
curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh
```

**Windows x64** needs PowerShell, Windows `tar.exe`, and OpenSSH from Windows or Git for Windows.

```powershell
irm https://github.com/rebasedinc/subrosa/releases/latest/download/install.ps1 | iex
```

The installer puts `sr` in `~/.local/bin` (`%USERPROFILE%\.local\bin` on Windows).
Follow the instructions for `PATH`. Run `sr --version`.

Subrosa can use rustup or [download the compiler](#manage-rust-and-project-tools) your project needs. The first run can require network access.
Builds need Xcode Command Line Tools on macOS, a C linker on Linux, or Visual Studio Build Tools on Windows.

## Try it in a Cargo workspace

Start at the root of a trusted Cargo workspace with a current `Cargo.lock` and no `subrosa.toml`.
If you have no lockfile, omit `--locked`.
Subrosa reads your Cargo files and writes trial outputs under `target/.subrosa/`. Build scripts and tests can still write files.

```sh
sr test --locked
sr test --locked
sr test --locked --verify-reuse
```

1. On the first run, look for test failures and unsupported Cargo settings.
2. On the second run, read the build and test counts separately.
   For example, `2 units reused` means Subrosa skipped two compilations.
   After the test count, `2 reused from this machine` means it also skipped two tests.
3. The last run repeats eligible tests. If you see `Verified 2 reused passes · 0 differed`, both results matched.

If Subrosa cannot confirm a test's inputs, it runs the test again.
In Subrosa 0.4.0, [see why a test ran again](docs/people/explain-test-reuse.md) with `sr why reuse`.

[Change one test input](docs/people/change-a-test-input.md) to see which test runs again.

**Starting a new project?** Run `sr new hello`, enter `hello`, and run `sr run`.
Expect `Hello, world!`. Commit `subrosa.toml` and `subrosa.lock` with the source.

## Verify test results with an agent

Ask your agent to [repeat the Cargo trial](docs/people/verify-test-reuse.md) and report failures, verified passes and file changes.
With Subrosa 0.4.0, ask for unconfirmed results separately. They can occur even when no result differs.

[Agent commands](docs/README.md#for-agents) · [Project instructions](skills/subrosa-migrate/assets/agents-section.md)

## Share work across terminals and worktrees

To try three fixes at once, give each agent a separate Git worktree at the same commit.
Keep the compiler, lockfile, and store the same. Run `sr check`, `sr test`, or `sr build` in each terminal.

Commands share a CPU and memory budget. Several commands can use the result of one compilation.
While a command waits for that result, independent work can continue. Each worktree keeps its own outputs.

![Worktree A compiles and links an executable. Worktree B checks the inputs and reuses it. The last row shows separate source tools.](assets/subrosa-architecture.svg)

The top two rows show `sr build`. The last row shows the source tools.
[`sr fmt`](docs/rsc/rsc-fmt.md) formats a Subrosa or Cargo workspace with its `rustfmt.toml`. It needs no import and no toolchain.
In Subrosa 0.4.0, the [editor](docs/rsc/rsc-lsp.md) is a preview. The linter is only on `main`.

Unrelated projects can [share a dependency](docs/people/parallel-work.md) when the compiler, backend, target, profile, features, and observed inputs match.
A build script that reads the checkout path can run again. A check can stop after producing metadata. A build still needs code to link.
To rerun every selected test after migration, set `reuse = false` under `[test]` in the root `subrosa.toml`.

[Try a second worktree](docs/people/parallel-work.md) · [Check on save in Zed](docs/people/zed.md)

## Move a workspace to Subrosa

1. Run `sr import --check` in a clean worktree. Review the settings that need attention.
2. Run `sr import` to write the native manifests and locks. Review changes to the Cargo files.
3. Compare builds and test results. Before you commit, run `sr export --check`.

[Import by hand](docs/people/import-cargo.md) · [Migrate with an agent](docs/people/migrate-cargo.md) · [Check the Cargo export](docs/people/check-cargo-export.md)

## Compatibility

To keep the dependency versions Cargo selected, keep `Cargo.lock` and use `--locked` during the trial.

**Subrosa's resolver looks for one version that satisfies several crates.**
When it creates a lockfile, it applies your policy for duplicate versions and the minimum age of registry releases.
By default, Subrosa waits seven days before selecting a new registry release. It exempts exact project requirements and versions already in the lockfile.

## Manage Rust and project tools

Subrosa uses a matching Rust installation or prepares the selected compiler. Other shells keep their settings.
Run `sr toolchain list --offline` to see which compiler Subrosa selected.

With Subrosa 0.4.0, use `sr install ripgrep` for yourself or `sr add --tool ripgrep` for a project.
Run the project tool with `sr tool run ripgrep -- --version`.
Build for ARM64 Linux with `sr build -r --target aarch64-unknown-linux-gnu.2.17`.

[Personal tools](docs/people/install-a-tool.md) · [Project tools](docs/people/lock-a-tool.md) · [Manage Rust](docs/people/manage-rust.md) · [Target support](docs/people/target-support.md) · [Audit dependencies](docs/people/require-an-audit.md)

## Run the same checks in CI

Run `sr ci --locked` locally. In a Cargo trial, it checks and tests every workspace member.
In a native project, it runs the required checks and verifies tracked Cargo exports.

Keep the Cargo job until the results match. Use `sr ci --locked --verify-reuse` to rerun eligible tests.

[Set up GitHub Actions](docs/people/run-ci.md) · [Split a CI run](docs/people/split-ci.md) · [Share signed builds](docs/people/share-builds.md)

## Benchmarks

[Benchmarks](https://subrosa.sh/docs/benchmarks) show the time and resources that a workflow needs.
[Correctness](https://subrosa.sh/docs/benchmarks/correctness) covers dependency resolution and builds.
[Comparisons](https://subrosa.sh/docs/benchmarks/comparisons) explain the scope of each tool.

Results start with v0.4.0. Each result belongs to the version in the sidebar.
A pending result has no measurement for that version.

## Help and contributions

Run `sr help <command>` for options or `sr explain <code>` for a diagnostic.
To report a problem, run `sr report` and open the link it prints.
Include the code if you have one, as in `sr report SR5076`.

[Contributing](CONTRIBUTING.md) · [Code of conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Apache-2.0](LICENSE)

<sub>Rebased, Inc. develops Subrosa.</sub>
