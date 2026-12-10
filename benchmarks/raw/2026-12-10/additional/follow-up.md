# Native benchmark corrections

All paired builds used candidate `888d0934`. Each tool ran once per row. The source records identify the executable digests and compiler versions. Each driver ID identifies the temporary measurement checkout.

The original cold builds used the repository nightly. Iggy pins Rust 1.98.0, Zed pins 1.98.1, and uv pins 1.99.0. Both build tools now use the same project pin.
Wasmtime’s native build selects `wasmtime-cli`. Its full workspace includes an adapter that passes WebAssembly flags to the linker. The Iggy build uses hwloc 2.x on Linux and Windows.

The original Windows baseline `d64127b8` recorded the changing PDB endpoint in the test environment. PDB is the Windows program database used by the compiler.
On ripgrep, both runs passed 38 cases. The second run reused zero. The 48 invocation records matched, but the whole-environment digests changed.
Windows scheduling comparisons use `3a6f697`, the first revision that excludes this supervisor setting. Each accepted comparison requires matching named outcomes, reuse, and verification.

## Cold builds against Cargo

This count covers ten pinned projects on each Linux and Windows host. Each pair uses the same compiler and requested packages.
The table excludes trials that used the wrong compiler or suppressed applicable project flags. The earlier driver suppressed Zed’s flags on every host and the Windows runtime flags for ripgrep and uv.
The 10% band uses Cargo wall time. A single pair measures these commands on this host. Build completion checks each command’s exit status.

| Host | Paired projects | Any faster | Over 10% faster | Within 10% | Over 10% slower | Missing pair |
| --- | --- | --- | --- | --- | --- | --- |
| Linux x64 | 9 / 10 | 6 | 2 | 7 | 0 | zed |
| Linux Arm64 | 8 / 10 | 8 | 4 | 4 | 0 | uv, zed |
| Windows x64 | 5 / 10 | 4 | 2 | 3 | 0 | ripgrep, uv, bevy, zed, iggy |

The release target is faster cold builds on 95% of a representative corpus, including Bevy and Zed. These measurements fall short of that target.

Stock Cargo failed to build the full Windows Bevy workspace. MSVC reached its 65,535-member limit while linking `bevy_dylib`.
This workload has no paired time. [Microsoft linker diagnostic](https://learn.microsoft.com/en-us/cpp/error-messages/tool-errors/linker-tools-error-lnk1189) · [Bevy dynamic library](https://github.com/bevyengine/bevy/blob/b56fc29d3016e641754765244b5ba3f9cc504671/crates/bevy_dylib/Cargo.toml)

After hwloc setup, stock Cargo stopped at `libc::SOMAXCONN` in the Windows Iggy Kafka gateway. The compiler returned E0425.
The full Iggy workspace has no Windows time pair. [Pinned gateway source](https://github.com/apache/iggy/blob/71f29618ba04917fded0ef5cd085c206fef0ee49/gateways/kafka/src/server.rs#L157)

The Windows Zed driver cleared the static C runtime flag from the project configuration. MSVC reported LNK2038 while linking WebRTC.
The corrected driver lets Cargo read the committed configuration. The raw records retain the failed command. [Pinned Zed compiler flags](https://github.com/zed-industries/zed/blob/76659a55a8c10ed355a070f8764a0b1733e3c115/.cargo/config.toml)

## Paired measurements

Each scheduling cell gives `3a6f697` first and `888d0934` second. The count gives reused cases for reuse and verified cases for the other workloads.

| Host | Project | Workload | Cases | Count | Wall (ms) | CPU (ms) | Peak (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Windows x64 | ripgrep | Reuse | 38 | 38 / 38 | 67.9 / 68.7 | 62.5 / 46.9 | 5.2 / 5.2 | 0.6 / 0.0 |
| Windows x64 | ripgrep | Verify | 38 | 38 / 38 | 862.1 / 864.9 | 828.1 / 765.6 | 112.6 / 113.5 | 3.9 / 3.9 |
| Windows x64 | ripgrep | Five worktrees | 38 | 38 / 38 | 510.2 / 498.6 | 1,562.5 / 1,546.9 | 313.3 / 298.5 | 8.7 / 9.7 |
| Windows x64 | uv | Reuse | 63 | 63 / 63 | 494.4 / 494.1 | 468.8 / 515.6 | 177.2 / 179.8 | 10.9 / 13.0 |
| Windows x64 | uv | Verify | 63 | 63 / 63 | 1,614.6 / 1,870.8 | 1,765.6 / 1,562.5 | 176.5 / 176.6 | 14.5 / 26.9 |
| Windows x64 | uv | Five worktrees | 63 | 63 / 63 | 1,062.5 / 1,069.8 | 2,765.6 / 2,953.1 | 504.4 / 509.7 | 20.6 / 10.1 |
| Windows x64 | zed | Reuse | 19 | 19 / 19 | 186.6 / 185.2 | 203.1 / 171.9 | 22.4 / 23.4 | 6.4 / 6.7 |
| Windows x64 | zed | Verify | 19 | 19 / 19 | 330.5 / 354.8 | 265.6 / 265.6 | 16.1 / 16.5 | 5.0 / 6.5 |
| Windows x64 | zed | Five worktrees | 19 | 19 / 19 | 1,007.7 / 938.2 | 3,203.1 / 3,031.2 | 878.5 / 874.8 | 72.4 / 15.0 |

Windows verified all 63 uv tests. Verification took 1.871 s on the candidate and 1.615 s on the baseline, 15.9% longer.

Each build cell gives Cargo first and Subrosa second. Local desktop activity can affect elapsed time and device writes.

| Host | Project | Scope | Rust | Wall (s) | CPU (s) | Peak (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Linux x64 | uv | workspace | 1.99.0 | 105.5 / 109.9 | 445.2 / 444.4 | 1,787.1 / 1,570.2 | 5,549.9 / 5,869.6 |
| Linux Arm64 | bevy | workspace | nightly-2026-12-05 | 891.6 / 158.1 | 1,534.3 / 745.8 | 19,312.7 / 7,040.2 | 12,560.4 / 9,192.1 |
| Linux x64 | iggy | workspace | 1.98.0 | 297.6 / 313.0 | 1,534.2 / 1,553.9 | 4,772.8 / 3,253.5 | 17,170.9 / 27,499.6 |
| Linux x64 | wasmtime | wasmtime-cli | nightly-2026-12-05 | 99.2 / 101.7 | 393.8 / 387.6 | 2,525.9 / 2,657.4 | 4,118.4 / 4,699.6 |
| Windows x64 | wasmtime | wasmtime-cli | nightly-2026-12-05 | 129.5 / 124.3 | 579.1 / 583.0 | 5,175.5 / 4,195.2 | 6,082.2 / 6,442.0 |
| Linux Arm64 | wasmtime | wasmtime-cli | nightly-2026-12-05 | 108.6 / 102.1 | 383.0 / 368.7 | 2,258.0 / 2,080.4 | 4,258.9 / 4,623.9 |
| Linux Arm64 | iggy | workspace | 1.98.0 | 320.9 / 303.5 | 1,535.1 / 1,466.5 | 11,912.7 / 3,399.2 | 22,944.5 / 22,793.8 |

Both Mac builds of `wasmtime-cli` completed. A separate gate ran during the comparison. The raw record retains the times as a functional check.

## Runtime wake latency

The wake limit is 50,000 ns at the 99th percentile. The median round-trip limit is 20,000 ns.
The first Linux x64 run exceeded the round-trip limit. The follow-up used a different Linux host.

| Host and run | Wake p99 (ns) | Median round trip (ns) |
| --- | ---: | ---: |
| Linux x64, first run | 26,295 | 20,626 |
| Linux Arm64, first run | 5,792 | 9,770 |
| Linux x64, follow-up | 7,982 | 5,666 |
| Windows x64, follow-up | 10,500 | 1,900 |

[Original samples](native-commands.jsonl) · [Follow-up samples](follow-up.jsonl) · [Runtime limits](../../../../xtask/src/bench.rs)

## Build scope

The Bevy import reported 438 unsupported items and 7 translation boundaries. The raw records preserve the import counts for the other projects.
The cold timings cover the requested build command after import. A separate behavioral check is needed to establish equivalence of the resulting applications.

## Harness checks

A project that required Rust 1.98.1 failed with the old driver. Both build commands passed with the project compiler after the correction.

The Windows runner located hwloc `2.11.2rc2-git` through PATH. A native Rust executable linked the static library and returned API version `0x20b00`.

Both Windows builds passed a compile-time check that requires the static C runtime. The fixture used Zed’s committed target flag and Rust 1.98.1.

On macOS, clearing the project flag reproduced the compiler error. Both corrected build commands passed the same fixture on Rust 1.98.1.

## Command coverage

Each row gives the most recent completed attempt for that host and command. The raw records also retain earlier failures.

| Host | Command | Exit | Result |
| --- | --- | --- | --- |
| Linux Arm64 | `cold-bevy` | 0 | Completed. |
| Linux Arm64 | `cold-iggy` | 0 | Completed. |
| Linux Arm64 | `cold-wasmtime` | 0 | Completed. |
| Linux Arm64 | `cold-zed` | 124 | The host reached its time limit. |
| Linux x64 | `cold-iggy` | 0 | Completed. |
| Linux x64 | `cold-uv` | 0 | Completed. |
| Linux x64 | `cold-wasmtime` | 0 | Completed. |
| Linux x64 | `cold-zed` | 0 | Completed with project flags suppressed. |
| Linux x64 | `runtime-micro` | 0 | Completed. |
| macOS Arm64 | `cold-wasmtime` | 0 | Completed. |
| Windows x64 | `cargo-iggy` | 0 | Completed. |
| Windows x64 | `cargo-uv` | 0 | Completed. |
| Windows x64 | `cargo-ws-1000-f4-k3` | 0 | Completed. |
| Windows x64 | `cargo-zed` | 0 | Completed. |
| Windows x64 | `cold-bevy` | 1 | Stock Cargo reached the MSVC limit of 65,535 library members when linking bevy_dylib. |
| Windows x64 | `cold-iggy` | 1 | Stock Cargo found E0425 in iggy-gateway-kafka. The Windows libc crate has no SOMAXCONN. |
| Windows x64 | `cold-uv` | 124 | The host reached its time limit. |
| Windows x64 | `cold-wasmtime` | 0 | Completed. |
| Windows x64 | `cold-zed` | 1 | The driver suppressed Zed’s static runtime flag. MSVC reported LNK2038 when linking libwebrtc_sys. |
| Windows x64 | `engine` | 0 | Completed. |
| Windows x64 | `fresh-ripgrep` | 0 | Completed. |
| Windows x64 | `fresh-uv` | 0 | Completed. |
| Windows x64 | `fresh-zed` | 0 | Completed. |
| Windows x64 | `micro` | 0 | Completed. |
| Windows x64 | `runtime-micro` | 0 | Completed. |

The earlier suite completed 72 of 94 commands. The follow-ups completed 17 previously failed or unreached commands. Stock Cargo also reported a separate Windows Tokio target limit.

| Host | Previously failed or unreached, now complete | Still failed or unreached |
| --- | --- | --- |
| Linux x64 | `cold-iggy`, `cold-wasmtime`, `runtime-micro` | — |
| Linux Arm64 | `cold-bevy`, `cold-iggy`, `cold-wasmtime` | `cold-zed` |
| Windows x64 | `cargo-iggy`, `cargo-uv`, `cargo-ws-1000-f4-k3`, `cargo-zed`, `cold-wasmtime`, `engine`, `fresh-ripgrep`, `fresh-uv`, `fresh-zed`, `micro`, `runtime-micro` | `cold-bevy`, `cold-iggy`, `cold-zed` |

The final project-flag retries below returned no command receipts. The cold-build count excludes these attempts.

| Host | Requested workload | Runner exit |
| --- | --- | --- |
| Linux x64 | `cold-zed` | 124 |
| Windows x64 | `cold-ripgrep`, `cold-uv` | 124 |

[Original native measurements](README.md) · [Reproduce one workload](../../../../benches/README.md#run-one-native-benchmark-in-ci) · [Command receipts and samples](follow-up.jsonl)
