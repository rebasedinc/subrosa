# Other tools

Use the Cargo export for tools that read manifests. Use the inventory for dependency scanners.

For a tool that runs `$CARGO`, set `CARGO` to the absolute path of `sr`.
It answers `metadata`, `locate-project`, and `--version` from the native project.
For a direct query, run `sr cargo version --offline` or `sr --offline cargo version`.
Both forms print the Cargo version of the selected toolchain.
Full metadata includes optional packages that Cargo resolves for feature references such as `plugin?/active`.
Use `metadata --no-deps` to read the workspace declarations alone.
The build command accepts `--message-format=json`. Its artifact records name each output file and report whether the build reused it.

```sh
export CARGO="$(command -v sr)"
"$CARGO" metadata --format-version 1
"$CARGO" build --message-format=json
```

| Tool | Input | Qualification |
| --- | --- | --- |
| `cargo_metadata` 0.23.1 | `$CARGO` | Parsed the native package ID and build messages. Found the executable on the first build and the cached build. |
| wasm-pack 0.15.1 | Cargo export and `$CARGO` | Built a web package. Its generated JavaScript called the WebAssembly export. [Build patch](https://github.com/wasm-bindgen/wasm-pack/pull/1629) |
| Trunk 0.22.2 | Cargo export and `$CARGO` | Built an offline, locked app with JavaScript and WebAssembly assets. [Build patch](https://github.com/trunk-rs/trunk/pull/1163) |
| Tauri CLI 2.13.0 | Cargo export, `$CARGO`, and `build --runner "$CARGO"` | Built and ran a macOS executable linked against Tauri. |
| maturin 1.16.0 | Cargo export and `$CARGO` | Built an offline Python wheel with `-b bin`. The executable in the wheel ran on macOS. |
| Zed | Cargo export | Zed opened an exported Rust project. Its rust-analyzer returned E0308 for a type mismatch. |
| Miri | Cargo export | The pinned nightly passed all 72 library tests on rscrypto. Cargo used the lock from the preceding semver check. |
| cargo-semver-checks | Cargo export and the original checkout | Version 0.52.0 passed 208 checks on rscrypto and skipped 71. |
| cargo-deny and cargo-audit | Native import | `sr import` converts supported rules and names each key that needs review. [Dependency policy](../ci.md#check-dependency-policy) |
| OSV-Scanner and Trivy | CycloneDX or SPDX inventory | Both read the inventory. Compare the package versions with the lock when findings differ. |
| Grype | CycloneDX or SPDX inventory | Grype can match a workspace package without a package URL to a package from another ecosystem. |
| Dependabot alerts | Submitted native locks | Enable alerts and submit the dependency snapshot. [Dependency submission](../ci.md#dependency-submission) |
| Dependency updates | Native locks | The scheduled job opens pull requests for package groups and individual RustSec advisories. [Scheduled dependency updates](../ci.md#scheduled-dependency-updates) |

The importer also detects cargo-vet, cargo-dist, and release-plz configuration.
Python extension bindings that pass extra compiler arguments to `cargo rustc` still need Cargo.

For SQLx, prepare the database that the selected features and tests require.
For a container dependency layer, run `sr build --deps`. See [Container images](../containers.md).

## Next

- [Cargo export](../export.md)
- [Editors](../editors.md)
- [CI](../ci.md)
