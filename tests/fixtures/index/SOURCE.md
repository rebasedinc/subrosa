# Index-line differential fixtures

`tools/resolve-compare` generates `cargo.jsonl` from `lines.jsonl`. From that directory, run
`cargo run --release --locked -- fixtures ../../tests/fixtures/index/lines.jsonl ../../tests/fixtures/index/cargo.jsonl`.
Expected values come only from `IndexPackage` of `cargo-util-schemas`, at the commit of the pinned Cargo.

- Oracle: `cargo-util-schemas` 0.16.0 at rust-lang/cargo `3960fa69bb617e3d93c4ddc087c1b32bf12ad907`, the cargo of
  `rust-toolchain.toml`.
- Lines 1 to 25: real lines of the sparse index of crates.io, read 2026-10-17, from the files of cc, clap, getrandom,
  libc, openssl-sys, rand, reqwest, ring, serde, time, tokio, and wasm-bindgen. Each line adds a field, a kind of
  dependency, or a flag that no line before it has. The newest line of each file is also kept.
- Lines 26 to 43: hand-written lines that Cargo reads: each default and `null`, unknown keys, a feature written twice, the
  merge of `features2`, each form of `rust_version`, and an artifact dependency.
- Lines 44 to 79: hand-written lines that Cargo rejects. Line 79 rejects a leading `+` in `rust_version`.

`cargo.jsonl` writes each record with its fields in the order of their names, `rust_version` with three numbers, and
`pubtime` in seconds since the Unix epoch. A line that Cargo rejects is `{"error":true}`. Generate the file again after
you advance the toolchain pin.
