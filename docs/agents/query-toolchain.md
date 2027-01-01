# sr query toolchain

Run `sr --format json query toolchain` in the intended project to identify its selected compiler.

Require exit 0. Match `toolchain.origin`, `name`, `release`, `host`, `commit-hash` and `identity`.
Keep `commit-date` and `llvm` when comparing installations.
Inspect `capabilities` and `missing` for the requested operation.

For a local compiler, compare `rustc`, `sysroot`, `binary` and `manifest` when available.
For an installed compiler, JSON reports `null` for those four fields. Run `sr query toolchain` to see the current paths.
Subrosa installs the declared host components together. The build plan selects additional target libraries.

A missing capability can leave a check unverified. Inspect [available toolchains](toolchain-list.md) before proposing any change.
Never change the project pin to make a query pass.
