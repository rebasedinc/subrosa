# Comparison tool security

This development oracle uses Cargo at `3960fa69bb617e3d93c4ddc087c1b32bf12ad907`.
The oracle remains in use. Its dependencies enter only this workspace and its binary.
The main, fuzz, and SemVer workspaces do not link Cargo or these dependencies.
`cargo xtask gate` does not build or check this workspace.

The lock has four RustSec warnings as of 2026-10-24:

| Dependency | Version | Warning |
| --- | --- | --- |
| `bitmaps` | 2.1.0 | [RUSTSEC-2026-0247](https://rustsec.org/advisories/RUSTSEC-2026-0247.html): unmaintained |
| `im-rc` | 15.1.0 | [RUSTSEC-2026-0250](https://rustsec.org/advisories/RUSTSEC-2026-0250.html): unmaintained |
| `sized-chunks` | 0.6.5 | [RUSTSEC-2026-0251](https://rustsec.org/advisories/RUSTSEC-2026-0251.html): unmaintained |
| `sized-chunks` | 0.6.5 | [RUSTSEC-2026-0255](https://rustsec.org/advisories/RUSTSEC-2026-0255.html): panic-safety unsoundness |

Cargo uses `im-rc` hash maps, hash sets, ordered maps, and ordered sets in its resolver.
The hash nodes use `SparseChunk`. The ordered nodes use `Chunk`.
These nodes do not call the affected `Chunk::clear`, `Chunk::drop_left`, or `Chunk::drop_right` methods.
Cargo does not use `im-rc::Vector`, which uses the affected vector paths.
The locked graph does not enable `sized-chunks/ringbuffer`.
This source review finds no call to the affected methods through this oracle.
It does not prove that the dependency is safe. Keep all four warnings open.

The campaign reads a local index snapshot through an in-memory Cargo registry.
Worker processes have the permissions of the parent. A fork provides no security sandbox.
The binary also links Cargo's network libraries. It uses the host trust configuration if those libraries make a request.
Recheck the warnings and the call paths when the Cargo pin or oracle changes.
