# Standalone release sizes

The four native GitHub runners built `sr` with the distribution profile on revision `a93c438bac94aa3a239f1efdd6be99ff0dca1f5c`.
This is the latest complete four-platform archive set. The next revision, `4955fb52`, changes macOS debug-tool selection.
Each executable ran on its native host with an empty search path. The archive contained the executable, the license, and the release revision.

| Platform | Subrosa executable | Cargo executable | Difference | Subrosa download |
| --- | ---: | ---: | ---: | ---: |
| macOS Arm64 | 21.18 MiB | 30.51 MiB | -30.6% | 10.10 MiB |
| Linux x64 | 26.39 MiB | 34.72 MiB | -24.0% | 11.62 MiB |
| Linux Arm64 | 21.78 MiB | 34.25 MiB | -36.4% | 10.58 MiB |
| Windows x64 | 37.55 MiB | 26.29 MiB | +42.8% | 13.35 MiB |

The platform benchmarks supplied the size of the stock Cargo executable from the same Rust toolchain pin.
The Cargo column measures `cargo 1.102.0-nightly (ae8f06eb4 2026-11-21)` from the pinned toolchain. The figures exclude rustc, linkers, and package caches.
The download column measures the Subrosa ZIP on Windows and the compressed tar archive on each other platform.
One MiB equals 1,048,576 bytes.

On Windows, the executable code section (`.text`) occupied 30.87 MiB in Subrosa and 19.31 MiB in Cargo.
[Exact byte counts, native executable hashes, and archive checksums](sizes.json)

## Corrected macOS archive

On `4955fb52`, the native executable measured 22,212,432 bytes (21.18 MiB). The archive measured 10,596,335 bytes (10.11 MiB).
The executable produced matching debug symbols with Xcode’s default tool and a user-selected tool. [Archive measurements](sizes.json)
