# sr query toolchain

Run `sr --format json query toolchain` in the intended project to identify its selected compiler.

Require exit 0. Match `toolchain.origin`, `name`, `rustc`, `sysroot`, `release`, `host`, `commit-hash` and `identity`.
Keep `commit-date`, `llvm`, `binary` and `manifest` when comparing installations.
Inspect `capabilities` and `missing` for the requested operation.

For a pinned distribution that Subrosa installs, `sysroot` includes the declared host components.
The build plan selects additional target libraries.

A missing capability can leave a check unverified. Inspect [available toolchains](toolchain-list.md) before proposing any change.
Never change the project pin to make a query pass.
