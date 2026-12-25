# SemVer differential fixtures

`fuzz/examples/semver_oracle` generates these files. Expected values come only from the `semver` crate, the
implementation of Cargo. Run it from the root of the repository:

```sh
cargo run --release --locked --manifest-path fuzz/Cargo.toml --features semver-oracle --example semver_oracle -- \
  <index> tests/fixtures/semver
```

- Index: github.com/rust-lang/crates.io-index at `07449fa4ac1a60d7b0a29fae52889949dd297c68` (2026-09-30)
- Oracle: `semver` 1.0.28
- Inputs: 342,925 index files with 90,048 distinct versions and 56,812 distinct requirements. The generator
  adds hand-written edge cases, for 90,078 versions and 56,847 requirements in total.

`versions.jsonl` lists the accepted versions in the order of Cargo, then the rejected ones. `reqs.jsonl` records
the display form of each requirement and a checksum of which probe versions it matches. The probes come from
the comparators of the requirement, so each boundary is tested. They are in
`fuzz/examples/semver_oracle/probes.rs`, which `tests/semver_fixtures.rs` includes.

Generate the files again after you change the oracle version, which `fuzz/Cargo.toml` pins.
