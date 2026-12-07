# SemVer differential fixtures

`tools/semver-oracle` generates these files. Run `cargo run --release --locked -- <index> tests/fixtures/semver`
from that directory. Expected values come only from the `semver` crate, the implementation of Cargo.

- Index: github.com/rust-lang/crates.io-index at `07449fa4ac1a60d7b0a29fae52889949dd297c68` (2026-09-30)
- Oracle: `semver` 1.0.28
- Inputs: 342,925 index files with 90,048 distinct versions and 56,812 distinct requirements. The generator
  adds hand-written edge cases, for 90,078 versions and 56,847 requirements in total.

`versions.jsonl` lists the accepted versions in the order of Cargo, then the rejected ones. `reqs.jsonl` records
the display form of each requirement and a checksum of which probe versions it matches. The probes come from
the comparators of the requirement, so each boundary is tested. They are in
`tools/semver-oracle/src/probes.rs`, which `tests/semver_fixtures.rs` includes.

Generate the files again after you change the oracle version. `cargo xtask gate` fails unless the differential
fuzzer pins the same `semver`.
