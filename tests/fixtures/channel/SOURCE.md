# Channel manifest fixture

`channel-rust-1.99.1.toml` is the `channel-rust-stable.toml` that static.rust-lang.org served on 2026-10-22: Rust
1.99.1, dated 2026-10-15, SHA-256 `fb152be80975c194aa5fc684b2aec3a6e14e2b855efe2faa4e5f8ae6e590f463`. It is
trimmed to the tables that the test reads, each kept whole and in its order: `manifest-version` and `date`, `rustc` and
`rust-std` for `aarch64-apple-darwin` and `x86_64-unknown-linux-gnu`, `clippy-preview` for `aarch64-apple-darwin`,
`enzyme-preview` for `aarch64-apple-darwin` (unavailable), `rust-src` for `*`, and `renames.clippy`.

`shasum -a 256` of the `rustc` and `rust-std` archives, downloaded from their URLs on 2026-10-22, gives the hash that
the manifest names for each.
