# Platform condition differential fixtures

`cargo xtask fixtures cfg` generates these files with the pinned toolchain. Expected values come only from Cargo
and rustc.

- `<target>.cfg` is the output of `rustc --print cfg --target <target>` for each fixture target.
- Each line of `conditions.jsonl` holds a condition and the targets where `cargo metadata --filter-platform` keeps
  a dependency under `[target.<condition>.dependencies]`. `null` means that Cargo rejects the condition.

The conditions and targets are in `xtask/src/fixtures.rs`. `src/toolchain/facts/tests.rs` reads the files.
Generate them again after the toolchain pin advances.
