# Return to Cargo

Write the Cargo files from the native files, and leave subrosa.

`sr export` writes `Cargo.toml` for the root and each member, and `Cargo.lock`. It writes `rust-toolchain.toml` when
the root `[toolchain]` names a `channel`. It prints a line for each native item that the Cargo files leave out.

## Steps

1. Run `sr export`. Review the reported settings and generated files.
2. Run `cargo fetch --locked` if your Cargo cache lacks dependencies.
3. Run `cargo metadata --locked --offline`, `cargo build --locked`, and `cargo test --locked`.
4. Commit the exported files. Run `sr export --check` to check them for changes.
5. To return to Cargo, remove the native manifests and locks in a separate checkout.
6. Run `cargo metadata --locked`, `cargo build --locked`, and `cargo test --locked` there before committing the removal.

## Limits

The Cargo files cannot hold each native item. SR3012 names each item that the export leaves out, and SR3004 names each
item that Cargo reads with another meaning. This output comes from the `semver` example of [First steps](first-steps.md):

```console
$ sr export
warning[SR3012]: `subrosa.toml`: the export leaves out `[policy] allow`
  = note: Cargo runs no check of the policy. `sr ci` runs it.
warning[SR3012]: `subrosa.lock`: the export leaves out each solution but `default`
  = note: `Cargo.lock` holds the `default` solution of each domain.
warning[SR3012]: `fuzz/subrosa.toml`: the export leaves out the fuzz crate `parse_version`
  = note: Cargo builds no fuzz crate of a package. cargo-fuzz takes its own package.
warning[SR3012]: `fuzz/subrosa.toml`: the export leaves out the fuzz crate `parse_version_req`
  = note: Cargo builds no fuzz crate of a package. cargo-fuzz takes its own package.
warning[SR3012]: `fuzz/subrosa.toml`: the export leaves out the fuzz crate `sort_version`
  = note: Cargo builds no fuzz crate of a package. cargo-fuzz takes its own package.
Finished export · 2 files, 0 written
```

| Native item | What Cargo does |
| --- | --- |
| `[policy]` keys of the root, and `[policy] features` of a member | Cargo runs no check of the policy. `sr ci` runs it. |
| `[test]` | Cargo has no timeout, slow test, retry, or test group. |
| `default-target` (Cargo `build.target`), `[env]`, `[target]`, `[registries]`, and `[vendor]` | Cargo reads them from `.cargo/config.toml`, which the export does not write. |
| `[domains]` | Cargo resolves each member in one workspace, with one lock. |
| Each solution of `subrosa.lock` but `default` | `Cargo.lock` holds the `default` solution of each domain. |
| `[toolchain] nightly` | Cargo builds each unit with one toolchain. |
| `[toolchain] components` and `std`, with no `channel` | The export writes no `rust-toolchain.toml`, so rustup installs nothing more for Cargo. |
| A `!` entry of `members` | Cargo never excludes a path below a member that `members` names by its path. |
| `frame-pointers`, `rustflags`, the coverage instrumentation, and the flags of libFuzzer of a profile | Cargo has no key for them. It reads the `rustflags` of a profile only with `-Z profile-rustflags`. |
| A `ui` crate that replaces no test | Cargo runs none of its cases. `sr test` runs each one. |
| A fuzz crate | Cargo builds no fuzz crate of a package. cargo-fuzz takes its own package. |
| A feature group | Cargo can enable two features of one group. |
| An artifact dependency | Cargo stable builds no artifact dependency, so the export leaves the dependency out. |
| `public` of a dependency | Cargo stable checks no public dependency, and warns of `public` at each run. |
| `cfg` of a dependency | Cargo passes no `--cfg` to one dependency. |
| The features of a dependency in a workspace of more than one member (SR3004) | Cargo unifies them over the packages that one command selects. Subrosa unifies them over each member of the domain. |
| `[policy] unify-exempt` (SR3004) | Cargo uses the selected packages for all dependencies. A list of individual names applies this rule to those dependencies. `["*"]` matches Cargo. |
| The `deps` of one crate (SR3004) | Cargo gives each dependency of a package to each crate of the package. |
| A key of `[profile.<name>.host]` that differs from the dependency settings (SR3004) | Cargo gives a host unit of a dependency the settings of `package."*"` before those of `build-override`. |

After a native update, the export resolves the optional dependencies that Cargo locks for the new versions.
Cargo needs local copies of dependencies for offline commands.

With an empty source store, `sr export` reads package metadata from the configured registry.

## Next

- [Other tools](reference/tools.md)
- [CI](ci.md)
