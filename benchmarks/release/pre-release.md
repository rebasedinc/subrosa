# Earlier standalone executable studies

These studies measured development builds. [v0.1 archive sizes](README.md)

The four native GitHub runners built `sr` with the distribution profile for the first study.
Each executable ran on its native host with an empty search path. The archive contained the executable, the license, and the release revision.

| Platform | subrosa executable | Cargo executable | Difference | subrosa download |
| --- | ---: | ---: | ---: | ---: |
| macOS Arm64 | 21.20 MiB | 30.51 MiB | -30.5% | 10.11 MiB |
| Linux x64 | 26.39 MiB | 34.72 MiB | -24.0% | 11.62 MiB |
| Linux Arm64 | 21.78 MiB | 34.25 MiB | -36.4% | 10.58 MiB |
| Windows x64 | 37.55 MiB | 26.29 MiB | +42.8% | 13.35 MiB |

The platform benchmarks supplied the size of the stock Cargo executable from the same Rust toolchain pin.
The Cargo column measures `cargo 1.102.0-nightly (ae8f06eb4 2026-11-21)` from the pinned toolchain. The figures exclude rustc, linkers, and package caches.
The download column measures the subrosa ZIP on Windows and the compressed tar archive on each other platform.
One MiB equals 1,048,576 bytes.

On Windows, the executable code section (`.text`) occupied 30.87 MiB in subrosa and 19.31 MiB in Cargo.
[Exact byte counts, native executable hashes, and archive checksums](pre-release-sizes.json)

[Four native builds and archive verification](https://github.com/rebasedinc/subrosa/actions/runs/47941779177)

## December 10 rehearsal

The four native hosts started all six executables in the earlier rehearsal. Each archive passed its SHA-256 check.
The executable column counts the extracted binary. The download column counts the compressed archive.

| Target | Executable (MiB) | Download (MiB) |
| --- | ---: | ---: |
| `aarch64-apple-darwin` | 22.57 | 10.84 |
| `x86_64-pc-windows-msvc` | 40.04 | 14.38 |
| `x86_64-unknown-linux-gnu` | 28.06 | 12.36 |
| `x86_64-unknown-linux-musl` | 28.17 | 12.45 |
| `aarch64-unknown-linux-gnu` | 23.20 | 11.32 |
| `aarch64-unknown-linux-musl` | 23.32 | 11.41 |

[Exact byte counts and SHA-256 digests](../raw/2026-12-10/rehearsal.json) · [Release rehearsal](https://github.com/rebasedinc/subrosa/actions/runs/48537120181)

## Why the Windows executable is larger

Two groups of functions account for the excess code. Exception cleanup routines add 5,881,586 bytes.
The functions that own these routines add 9,265,204 bytes. The other code and alignment reduce the difference by 3,027,750 bytes.

| Windows x64 code in bytes | sr | Cargo | sr minus Cargo |
| --- | ---: | ---: | ---: |
| Exception cleanup routines | 9,343,656 | 3,462,070 | +5,881,586 |
| Functions with an EH3 exception map | 18,790,782 | 9,525,578 | +9,265,204 |
| Other functions with a runtime entry | 3,187,284 | 6,481,090 | −3,293,806 |
| Bytes outside runtime entries, including alignment | 1,048,966 | 782,910 | +266,056 |
| Total code section | 32,370,688 | 20,251,648 | +12,119,040 |

Both executables use EH3, the Microsoft exception format that maps cleanup steps to executable addresses.
They have similar numbers of functions with EH3 maps: 9,403 in sr and 9,324 in Cargo.
Those functions in sr contain almost twice as much code. Their maps also reference more cleanup routines: 71,189 against 38,696.
Cleanup routines alone explain 48.5% of the code difference. A function with an EH3 map also performs ordinary application work.
These measurements do not identify individual Rust functions or predict the saving from a different panic strategy.
[Windows x64 exception tables](https://learn.microsoft.com/en-us/cpp/build/exception-handling-x64)
[LLVM emission of Windows exception maps](https://github.com/llvm/llvm-project/blob/main/llvm/lib/CodeGen/AsmPrinter/WinException.cpp)

1. Extract the recorded Windows release archive and the Cargo archive from the pinned Rust distribution.
   Check their SHA-256 values against the [byte counts and hashes](pre-release-sizes.json).
2. Run the command below on either host. It reads each executable as data.

   ```sh
   python3 benchmarks/release/windows-code.py /path/to/sr.exe /path/to/cargo.exe
   ```

The script counts each distinct cleanup address once. It checks that each address starts a complete, disjoint runtime entry in the code section.
The other sections together reduce the file difference by 307,200 bytes.
