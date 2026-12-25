# sr cargo

Use `sr cargo COMMAND` when a tool expects Cargo output from a trusted native project.
A child whose `CARGO` resolves to `sr` can invoke these commands directly. Keep that setting local to the child.

- [metadata](cargo-metadata.md), [locate-project](cargo-locate-project.md) and [version](cargo-version.md) answer project queries.
- [build](cargo-build.md) and [rustc](cargo-rustc.md) can run project code.

Put the options of `sr` before `cargo`, such as `sr --set KEY=VALUE cargo metadata`. Put the options of Cargo after it.
The output has the format of Cargo, so `--format`, `--color` and `--trace` have no effect.

For queries and builds that accept `--manifest-path PATH`, supply the path to `Cargo.toml`.
These commands accept `--quiet` (`-q`) and `--verbose` (`-v`) with no effect.
`--frozen` combines `--locked` and `--offline`. `--locked` alone still permits downloads.

Expect exit 0 on success. On exit 101, read stderr. Check unsupported arguments (`SR0004`) with `sr help cargo COMMAND`.
On `SR1010`, check the workspace type before trying the [Cargo trial](cargo-trial.md).
