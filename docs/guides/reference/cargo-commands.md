# Cargo commands

Find the Subrosa command for a Cargo workflow and check whether it requires a native manifest.

In a Cargo trial, use `sr check`, `sr build`, `sr test`, `sr run`, `sr doc`, or unsharded `sr ci`.
Use `sr clean` for trial outputs and `sr query --view skeleton --out <dir>` for a container build context.
A command that requires native manifests reports `SR1010`. Project-independent commands such as `sr explain` also work before import.

| Use | Cargo | Subrosa | Notes |
| --- | --- | --- | --- |
| Create a package in a new directory | `cargo new` | [`sr new`](commands.md#sr-new) | |
| Create a package in an existing directory | `cargo init` | [`sr init`](commands.md#sr-init) | Use `sr import --check` for an existing Cargo project. |
| Check | `cargo check` | [`sr check`](commands.md#sr-check) | |
| Lint | `cargo clippy` | [`sr check`](commands.md#sr-check) | `sr check` runs Clippy when the root `[lints]` has a `clippy` table. |
| Build | `cargo build` | [`sr build`](commands.md#sr-build) | |
| Run a binary | `cargo run` | [`sr run`](commands.md#sr-run) | |
| Test | `cargo test`, `cargo nextest run` | [`sr test`](commands.md#sr-test) | Eligible cases run separately by default. Shared test groups and custom harnesses keep their process model. |
| Check and test a workspace in CI | `cargo check --workspace --locked`, then `cargo test --workspace --locked` | [`sr ci --locked`](commands.md#sr-ci) | Uses the existing Cargo manifests and committed lockfile. [Cargo CI trial](../ci.md#try-ci-on-a-cargo-workspace) |
| Measure the coverage of the tests | `cargo llvm-cov` | [`sr test --coverage <format>`](commands.md#sr-test) | |
| Bench | `cargo bench` | [`sr bench`](commands.md#sr-bench) | |
| Fuzz | `cargo fuzz` | [`sr fuzz`](commands.md#sr-fuzz) | |
| Document | `cargo doc` | [`sr doc`](commands.md#sr-doc) | |
| Format | `cargo fmt` | [`sr fmt`](commands.md#sr-fmt) | |
| Apply the fixes of the compiler | `cargo fix` | [`sr fix`](commands.md#sr-fix) | `sr fix` also fixes unused dependencies (SR4017) and unused private features (SR4019). It writes the test group that SR5072 names. |
| Add a dependency | `cargo add` | [`sr add`](commands.md#sr-add) | |
| Remove a dependency | `cargo remove` | [`sr remove`](commands.md#sr-remove) | |
| Write the lock | `cargo generate-lockfile` | [`sr lock`](commands.md#sr-lock) | |
| Take newer versions | `cargo update` | [`sr update`](commands.md#sr-update) | |
| Show why a package is in the lock | `cargo tree -i <package>` | [`sr why package`](commands.md#sr-why-package) | |
| Show why a unit has a feature | `cargo tree -e features -i <package>` | [`sr why feature`](commands.md#sr-why-feature) | |
| Show the packages of each lock | `cargo tree` | [`sr query --view resolved`](commands.md#sr-query) | It gives a list for each lock, not a tree. |
| Show the facts of the project | `cargo metadata` | [`sr query`](commands.md#sr-query) | Use `sr cargo metadata --format-version 1` for Cargo-compatible package records. [External tools](tools.md) |
| Show the configuration | `cargo config get` | [`sr query config`](commands.md#sr-query-config) | |
| Check the manifests | `cargo verify-project` | [`sr query`](commands.md#sr-query) | Each command checks each manifest first. |
| Fetch the sources | `cargo fetch` | [`sr fetch`](commands.md#sr-fetch) | |
| Vendor the sources | `cargo vendor` | [`sr vendor`](commands.md#sr-vendor) | |
| Package | `cargo package` | [`sr package`](commands.md#sr-package) | |
| Publish | `cargo publish` | [`sr publish`](commands.md#sr-publish) | |
| Yank | `cargo yank` | [`sr yank`](commands.md#sr-yank) | |
| Clean | `cargo clean` | [`sr clean`](commands.md#sr-clean) | `sr clean` keeps each output that the store shares. |
| Show help | `cargo help` | [`sr help`](commands.md#sr-help) | |
| Show the version | `cargo version` | [`sr --version`](commands.md#sr) | |
| Compile one crate with more flags | `cargo rustc` | Not in v0.1 | Set the flags in `rustflags` of a profile or of a `[target]` entry. |
| Document one crate with more flags | `cargo rustdoc` | Not in v0.1 | `sr doc` takes `--no-deps`, `--document-private-items`, and `--open`. |
| Find the manifest | `cargo locate-project` | `sr cargo locate-project` | Add `--message-format plain` to print the path. [External tools](tools.md) |
| Show the ID of a package | `cargo pkgid` | Not in v0.1 | `sr query --field version` gives the version of each package. |
| Show a future incompatibility report | `cargo report` | Not in v0.1 | |
| Install a project tool | `cargo install` | [`sr tool install --locked`](commands.md#sr-tool-install) | On `main`, declare the tool in the root manifest. For v0.1.0, use Cargo. [Project tools](../manifest.md#project-tools) |
| Remove a tool | `cargo uninstall` | Not in v0.1 | Cargo manages installed tools. |
| Log in to a registry | `cargo login` | Not in v0.1 | Subrosa does not read plaintext token files. Set `CARGO_REGISTRY_TOKEN`, or name a credential provider in the machine key `registries.<name>.credential-provider`. |
| Log out of a registry | `cargo logout` | Not in v0.1 | Subrosa does not store registry tokens. |
| Manage the owners of a crate | `cargo owner` | Not in v0.1 | Use the web page of the registry. |
| Search a registry | `cargo search` | Not in v0.1 | Use the web page of the registry. |
| Show a package of a registry | `cargo info` | Not in v0.1 | Use the web page of the registry. |
