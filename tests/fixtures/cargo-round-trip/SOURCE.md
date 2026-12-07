# Cargo round-trip registry

Both releases of `parent` return 42. Their default feature forwards `plugin?/active`.
The alias names `older` at version 1.0.0 and `newer` at version 1.1.0.
Both optional packages declare the empty feature `active`.
Python's `tarfile` and `gzip` wrote each crate with timestamps of zero.
The index contains the SHA-256 of each archive.
The regression test uses the pinned Cargo to resolve both releases independently.
