# sr fetch

Prepare local inputs with `sr --format json fetch --locked` in a native project.

Check the [selected compiler](query-toolchain.md) and [store](query-config.md). Fetching can download locked sources, toolchain components and the archives of custom toolchains.
This includes locked Git and registry tool sources, and the packages and index files that `cargo metadata` of a build script reads.
For a declared target with no published library, it takes `rust-src`, and the first build makes the library offline.
For a custom toolchain, use the host's original `.tar.gz` or `.tar.bz2` archive and its SHA-256 in `subrosa.toml`.
The download limit is 1 GiB. On `SR2004`, check the digest, archive and compiler release. Subrosa records no partial installation.
Without `--locked`, resolution can update locks.

Require exit 0 and a `fetch` record. Keep `locks`, `sources` and `components` as counts.
On `SR6008`, review the [lock](lock.md) before proceeding.

After an upgrade, the store can hold the archives but lack registry data in the current index format.
On `SR7007`, fetch the named input online and repeat the offline command. Keep the existing store.

Verify the intended [build](build.md) with `--locked --offline`. A successful fetch alone cannot establish offline readiness.
Check required advisory data and external programs separately.
