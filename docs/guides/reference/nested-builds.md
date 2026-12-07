# Nested builds

A build script receives `sr` as `$CARGO`. It can request `metadata`, `locate-project`, or `--version`.
A test or a program started by `sr run` receives Cargo from the locked toolchain.

When metadata needs a locked source for another platform, subrosa acquires the missing sources.
It gives the build script a complete view and runs the script once more.
An offline build can use a local archive or a previously fetched source.

| Tool | What to expect |
| --- | --- |
| `substrate-wasm-builder` | A nested `cargo build` stops with SR5011. The diagnostic gives the artifact dependency and its environment variable. |
| `sp1-build` | The builder requests metadata for the guest manifest. Its Cargo build also requires the Succinct toolchain. |
| `risc0-build` | The builder reads the user's home directory. Its Cargo build requires the RISC Zero toolchain. |
| `aya-build` | Both the native build and Cargo require the builder's nightly toolchain. |

The corpus includes rust-analyzer’s `proc-macro-test` and wasmtime’s `test-programs`. Their full builder workflows still need qualification.

For a project-specific builder, check the command in SR5011. Declare the guest binary or library in `[build-deps]` when the diagnostic gives an artifact entry.

## Next

- [Manifest keys](manifest-keys.md)
- [Diagnostic codes](codes.md)
