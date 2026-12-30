# Tool inventory

Start with the import report when one exists. SR3011 identifies a tool that reads Cargo files or invokes Cargo.
Inspect project files for tools the import missed. Record the file and the workflow that uses each tool.
Skip generated build outputs and the installed copy of this skill when searching instructions.

| Area | Find |
| --- | --- |
| Cargo | Each `Cargo.toml` and `Cargo.lock`. Each `.cargo/config.toml` and `.cargo/config`. Each `[package.metadata.*]` and `[workspace.metadata.*]` table. |
| Toolchain | `rust-toolchain.toml`, `rust-toolchain`, `rust-version`, `components`, `targets`. |
| Cargo variables | `RUSTC_WRAPPER`, `CARGO_BUILD_RUSTC_WRAPPER`, `RUSTFLAGS`, `RUSTDOCFLAGS`, `CARGO_BUILD_TARGET`, `CARGO_BUILD_WARNINGS`, `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR`, `CARGO_INCREMENTAL`, `CARGO_PROFILE_*`, `CARGO_TARGET_*_RUNNER`, `CARGO_TERM_*`, `CARGO_REGISTRIES_*`, `CARGO_NET_*`. |
| Lint and format | `clippy.toml`, `.clippy.toml`, `rustfmt.toml`, `.rustfmt.toml`, the `[lints]` tables, and `-D warnings` in a script or CI. |
| Public API lint | `hawk.toml`, `cargo hawk`, `cargo-hawk-installer.sh`, and the `hawk::` lint names in source attributes. |
| Test | `.config/nextest.toml`, `nextest` in any script, `--partition`, `cargo nextest archive`, `--archive-file`, JUnit paths, and the test dependencies `trybuild`, `macrotest`, `escargot`, `cargo_metadata`, `insta`. |
| Coverage | `cargo llvm-cov`, `cargo tarpaulin`, `tarpaulin.toml`, `.tarpaulin.toml`, `grcov`, `codecov.yml`, `.codecov.yml`, `LLVM_PROFILE_FILE`, `--fail-under`, `--cobertura`, `--out Xml`. In source: `cfg(coverage)`, `cfg(coverage_nightly)`, `#[coverage(off)]`, `cfg(tarpaulin)`, `cfg(tarpaulin_include)`. |
| Supply chain | `deny.toml`, `.cargo/audit.toml`, `supply-chain/` (cargo-vet), and the actions of cargo-deny and cargo-audit. |
| Unused dependencies | The `cargo-machete`, `cargo-udeps`, and `cargo-shear` metadata tables. Each command of those tools. |
| Feature unification | A workspace-hack crate, `.config/hakari.toml`, `cargo hakari`, and `-Zfeature-unification`. |
| Feature checks | `cargo hack`, `--feature-powerset`, `--each-feature`, and `cargo-all-features` metadata. |
| MSRV | `cargo msrv`, `[package.metadata.msrv]`, and a CI job that installs an older toolchain. |
| sccache | `sccache`, `SCCACHE_*`, `.sccache/`, and `rustc-wrapper = "sccache"`. |
| kache | `.kache.toml`, `KACHE_*`, `kache init`, `kache daemon`, `kache-action`, `runner = ["kache", "test-runner"]` in `.cargo/config.toml`, `CARGO_TARGET_<TRIPLE>_RUNNER='kache test-runner'`, and `cache: kache` on `PyO3/maturin-action`. |
| mbx | `mbx` commands, `MBX_*`, `mr-boxington` or `mr_boxington` in `mise.toml`, `.mise.toml`, or `.tool-versions`, `mr-boxington-action`, and `mise exec -- cargo`. A `[remote]` table of `mbx/config.toml` names an mbx-cache server. `MBX_REMOTE_*` and `MBX_CACHE_*` name its tokens and storage. |
| Containers | Each `Dockerfile` and `Containerfile`, `.devcontainer/`, `cargo chef`, `Cross.toml`, `cargo zigbuild`. |
| Task runners | `justfile`, `Makefile`, `Makefile.toml`, `xtask/`, `scripts/`, `package.json` scripts, `.envrc`, `flake.nix`, `shell.nix`, `mise.toml` tasks. |
| Hooks | `.pre-commit-config.yaml`, `lefthook.yml`, `.husky/`, `.git/hooks/` (read only). |
| Releases | `release-plz.toml`, `release.toml` (cargo-release), `dist-workspace.toml` and `[workspace.metadata.dist]` (cargo-dist), `cargo-workspaces`, `cargo-semver-checks`. |
| Cargo-Rail | `rail.toml`, `.rail.toml`, `.cargo/rail.toml`, `.config/rail.toml`, `cargo rail`, and `cargo-rail-action`. |
| Updates | `.github/dependabot.yml` with `package-ecosystem: cargo`, each Renovate file, and `cargo outdated` in a script or CI. |
| Editors | `.vscode/settings.json`, `.zed/settings.json`, `rust-analyzer.toml`, `.idea/`, `.helix/`, `.nvim.lua`. |
| Agents | `AGENTS.md`, `CLAUDE.md`, `.cursor/rules/`, `.github/copilot-instructions.md`, and each skill that runs `cargo`. |
| Documents | Each `cargo` command in `README`, `CONTRIBUTING`, `docs/`, and issue templates. |
| CI | Record the jobs and their included workflows. [CI procedure](ci.md) |
| Artifacts | Each directory that Git ignores and that a Cargo tool writes, such as `target/`, `target/check` (kache), a custom target directory, `.sccache/`, coverage output. |

## Match the workflow

Check the options of the installed release and compare the old and new results before removing a tool.

| Existing workflow | Subrosa workflow | What to verify or keep |
| --- | --- | --- |
| Cargo build, check, run, test, doc, fmt, fix, bench | Use the corresponding `sr` command. | Compare package selection, features, profiles, targets, and program arguments. |
| Cargo metadata, dependency trees, feature explanations | `sr query --view resolved`, `sr why package`, `sr why feature` | Use `sr cargo metadata` when a consumer requires Cargo's JSON schema. |
| Cargo dependency changes, registry operations | `sr add`, `sr remove`, `sr update`, `sr lock`, `sr fetch`, `sr vendor`, `sr package`, `sr publish`, `sr yank` | Use `sr package` to inspect an archive. `sr publish` sends it. |
| Rust tools installed by Cargo or mise | Use `sr add --tool NAME` after approval. Check root `[tools]` and `[tool.NAME]` in `subrosa.lock`. | Preview `sr tool run NAME --locked --plan`. Verify the executable with its version command. Keep personal installations separate. |
| Nextest profiles, filters, process groups | Import the default profile into `[test]`. Its `default-filter` becomes `select`. Run `sr test` and compare every case. | Keep uncovered filters, profiles, and jobs. |
| Nextest partition or archive | Use a native shard plan, or `sr test --bundle <file>` and `sr test --run-bundle <file>`. | CI assigns whole test binaries to shards. Check exclusions for doctests and UI cases before replacing archive jobs. |
| trybuild, escargot, cargo_metadata, insta, Miri | Review SR3011 and any imported UI cases. Use `CARGO_BIN_EXE_<name>` for a built test binary. | Keep Cargo files for remaining Cargo calls, the dependency cache for offline trybuild tests, and tools for snapshot review or Miri. |
| cargo-llvm-cov, tarpaulin | `sr test --coverage lcov`, `json`, or `html` | Compare coverage conditions, totals, and uploaded paths. Keep Cobertura output and minimum coverage checks when required. |
| cargo-fuzz | Build the targets with `sr build --kind fuzz --profile fuzz --sanitize address`. Use `sr fuzz` for a requested campaign. | If SR3002 names a separate fuzz workspace, import inside it. Match Cargo's nightly, target, and features. |
| cargo-deny, cargo-audit | Import supported rules into `[policy.supply-chain]`. Check for `scope = "full-lock"`. Let the team choose whether to require `supply-chain`. | An exception with no date ends 90 days after the import. Give each one of `SR3003` a reason and a date of the team. Run `sr export --check`. Compare findings and exit status with both original tools on the same lock and advisory snapshot. Keep both checks until all rules agree. |
| cargo-vet | Keep all three files in `supply-chain/`. Check `cargo-vet = true` and the imported criteria. | Run `cargo vet --locked` before import and after export. Compare exemptions and missing reviews with `sr audit`. |
| cargo-machete, cargo-udeps, cargo-shear | `sr check --all-contexts` reports unused dependencies (SR4017). | Check contexts and imported exceptions before applying a fix. |
| cargo-hack, cargo-all-features | Declare required feature contexts in `[policy] features`. Name those that also run tests in `[policy] test-features`. | Keep any power set or target combinations the declared contexts omit. |
| cargo-msrv | `sr check --msrv` checks the declared minimum Rust version. | Keep searches for the lowest working compiler. |
| cargo-hakari | The domain can share dependency features. | Removing a workspace-hack crate needs a team decision and separate qualification. Compare each affected member's resolved features and tests before retiring it. |
| cargo-outdated, Dependabot, Renovate | Use `sr update` and regenerate the export. A release can migrate a plain root Dependabot schedule with `sr import --apply-fixes`. | Keep other ecosystems, alerts, and unsupported update rules. Keep cargo-outdated for newer-version discovery. |
| Clippy, rustfmt, hawk | Use `sr check` with the project's Clippy lints and `sr fmt`. | Keep Clippy and rustfmt settings. Put the first edits of `sr fmt` into a commit of their own. The import keeps rustfmt for a setting without a native equivalent (`SR8202`). Keep hawk for workspace-wide public API checks. |
| sccache, kache, mbx | Local Rust builds share the Subrosa store across worktrees. Review remote reuse separately. | Keep caches used by C, C++, CUDA, other repositories, or mise tasks. Review kache shims, `rustc-wrapper`, target runners, and `mbx-cache` namespaces individually. |
| cargo-chef, cross, cargo-zigbuild | Use `sr build --deps` with the final build's packages, features, target, and profile. | Keep cross or Zig when a job requires their container, linker, or target environment. |
| cargo-rail, just, Make, cargo-make, xtask, mise | Use verified `sr` commands from the existing task runner. | Keep release, sync, and non-Rust tasks. Replace affected-work planning only after checking its selected work. |
| cargo-dist, release-plz, cargo-release, cargo-semver-checks | Run the existing workflow against a verified Cargo export. | Preserve publishing restrictions, package metadata, and release dry runs. |
| maturin, Tauri, trunk, wasm-pack, cargo-leptos, cargo-component, cargo-lambda, cbindgen, UniFFI | Check the tool's Cargo calls and the import report. | Keep Cargo for unsupported invocations, packaging, bindings, and post-build steps. |
| rust-analyzer and editors | Use `sr editor project`, `sr editor check`, and `sr fmt --stdin <path>` where the editor supports them. | Verify project loading and a diagnostic through the team's editor settings. |

## Check programs built by Make

1. Inspect each `Makefile`, included file and wrapper. Follow each recipe from its caller to the build command.
   `SR3011` can identify a direct Cargo recipe. Import leaves Make recipes unchanged.
2. Record the compiler, target, features, output path and variables that select the program.
   A test or client can load a file that Cargo metadata omits.
3. Start with an empty output directory in a clean checkout. Verify each program with its original tests and clients.
   Keep the recipe and its Cargo inputs until the native build and the [Cargo export](improve.md#embed-a-program) pass those checks.

## Map test programs

1. Inspect Nextest setup scripts, wrappers and test helpers. Follow each fallback to its build command.
2. Match each variable to its workspace package, binary, features, target, profile and test binaries.
   Check callers outside the setup filters. Keep other setup work and incompatible builds.
3. For default-feature programs that use the test target and profile, declare each binding once after import.
   Select whole test binaries in the root `subrosa.toml`.

   ```toml
   [test.groups.requests]
   tests = ["package:greet kind:test crate:requests"]
   fixtures = ["TEST_SERVER=tools/server"]
   ```

4. Run `sr test` from a clean checkout. Check case outcomes, fixture paths and child processes.
   Check that no test calls Cargo to build the program.
5. Select an unrelated test binary. Check that Subrosa omits the program.
   Change the program and verify that its readers run again.
   Keep archive jobs that need these programs. Test bundles cannot supply them.

## Inspect machine settings

1. Trace the wrappers, runners, tool paths, mirrors, and credential provider names that can affect this project.
   Inspect relevant Cargo configuration, shell settings, and the project's tool manager. Record names and paths. Omit credential values.
2. Check whether a build cache installed shims for `cc`, `c++`, `rustdoc`, or `cargo`.
   Adjust the trial process environment when those shims would change the comparison.
3. Identify each cache and service shared with another project. Record its owner and disk use when cleanup is in scope.
4. Give the user the exact setting or uninstall command for each retired tool they asked to remove.
   List the other consumers before proposing a machine-wide change.
