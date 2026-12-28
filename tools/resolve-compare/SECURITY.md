# Comparison tool security

This development oracle uses Cargo at `39eba940bf913a566c4763c836cbe24b9f975200`.
The oracle remains in use. Its dependencies enter only this workspace and its binary.
The main, fuzz, and SemVer workspaces do not link Cargo or these dependencies.
`cargo xtask gate` does not build or check this workspace.

The lock has 14 RustSec advisories as of 2026-12-27. No version that Cargo accepts corrects them:

| Dependency | Version | Advisory |
| --- | --- | --- |
| `bitmaps` | 2.1.0 | [RUSTSEC-2026-0247](https://rustsec.org/advisories/RUSTSEC-2026-0247.html): unmaintained |
| `im-rc` | 15.1.0 | [RUSTSEC-2026-0250](https://rustsec.org/advisories/RUSTSEC-2026-0250.html): unmaintained |
| `sized-chunks` | 0.6.5 | [RUSTSEC-2026-0251](https://rustsec.org/advisories/RUSTSEC-2026-0251.html): unmaintained |
| `sized-chunks` | 0.6.5 | [RUSTSEC-2026-0255](https://rustsec.org/advisories/RUSTSEC-2026-0255.html): panic-safety unsoundness |
| `heapless` | 0.8.0 | [RUSTSEC-2026-0574](https://rustsec.org/advisories/RUSTSEC-2026-0574.html) through [RUSTSEC-2026-0582](https://rustsec.org/advisories/RUSTSEC-2026-0582.html): nine unsound functions. Version 0.9.4 corrects them. |
| `git2` | 0.21.0 | [RUSTSEC-2026-0706](https://rustsec.org/advisories/RUSTSEC-2026-0706.html): undefined behavior in `DiffBinaryFile::data`. Version 0.22.0 corrects it. |

Cargo uses `im-rc` hash maps, hash sets, ordered maps, and ordered sets in its resolver.
The hash nodes use `SparseChunk`. The ordered nodes use `Chunk`.
These nodes do not call the affected `Chunk::clear`, `Chunk::drop_left`, or `Chunk::drop_right` methods.
Cargo does not use `im-rc::Vector`, which uses the affected vector paths.
The locked graph does not enable `sized-chunks/ringbuffer`.

`heapless` is a dependency of `faster-hex` 0.10.1. That crate uses it only without the feature `alloc`, and the locked graph enables `alloc`.
Cargo does not call `DiffBinaryFile::data`.

This source review finds no call to the affected functions through this oracle.
It does not prove that the dependencies are safe. Keep the 14 advisories open.

The campaign reads a local index snapshot through an in-memory Cargo registry.
Worker processes have the permissions of the parent. A fork provides no security sandbox.
The binary also links Cargo's network libraries. It uses the host trust configuration if those libraries make a request.
Recheck the advisories and the call paths when the Cargo pin or oracle changes. From the root of the repository, run
`cargo deny --manifest-path tools/resolve-compare/Cargo.toml --config deny.toml --workspace --locked check advisories`.
