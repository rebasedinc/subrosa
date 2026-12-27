# sr fetch

Prepare local inputs with `sr --format json fetch --locked` in a native project.

Check the [selected compiler](query-toolchain.md) and [store](query-config.md). Fetching can download locked sources, toolchain components and the archives of custom toolchains.
This includes locked Git and registry tool sources, and the packages and index files that `cargo metadata` of a build script reads.
For a declared target with no published library, it takes `rust-src`, and the first build makes the library offline.
Without `--locked`, resolution can update locks.

Require exit 0 and a `fetch` record. Keep `locks`, `sources` and `components` as counts.
On `SR6008`, review the [lock](lock.md) before proceeding.
Verify the intended [build](build.md) with `--locked --offline`. A successful fetch alone cannot establish offline readiness.
Check required advisory data and external programs separately.
