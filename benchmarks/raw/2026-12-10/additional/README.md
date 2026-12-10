# Additional native benchmarks

The candidate archive contains Subrosa `888d0934acfcb45a108f1c474d3f870c1d3d8aa7`. The scheduling comparison uses the earlier archive at `d64127b8a8ad73afdd31c8eba1d75076dc450fdc`.

Each paired comparison ran once. The harness checked both executable revisions. The records identify the harness revision separately.
Linux used CPUs 2 through 7. Windows used the host scheduler. The command receipts give the available hardware counters.

The cold builds in this report used the repository nightly. The uv, Zed, and Iggy projects pin different compilers.
The earlier driver also suppressed project flags. The follow-up excludes affected trials from the win counts. [Current cold-build counts](follow-up.md#cold-builds-against-cargo)

| Host | Processor | Logical CPUs | Visible memory (GiB) |
| --- | --- | --- | --- |
| Linux x64 | Intel(R) Xeon(R) 6975P-C | 32 | 61.77 |
| Linux Arm64 | Neoverse-V2 | 16 | 61.64 |
| Linux Arm64 | Neoverse-V2 | 8 | 15.30 |
| Windows x64 | Intel(R) Xeon(R) 6975P-C | 16 | 62.87 |

## Test scheduling

Both tools first produced the same named test outcomes. The samples give the number of reused and verified cases for each tool.
The mixed workload ran two builds, two checks, and one test verification across five worktrees. Each cell lists the earlier archive first.

| Host | Project | Named cases | Workload | Wall (ms) | CPU (ms) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Linux x64 | semver | 20 | Reuse | 18.3 / 19.2 | 17.1 / 17.2 | 1.5 / 1.5 | 8.8 / 16.2 |
| Linux x64 | semver | 20 | Verify | 53.1 / 56.5 | 51.0 / 59.3 | 2.4 / 2.7 | 49.8 / 39.5 |
| Linux x64 | semver | 20 | Five worktrees | 145.4 / 99.1 | 200.3 / 206.5 | 41.0 / 44.9 | 29.9 / 3.7 |
| Linux x64 | ripgrep | 38 | Reuse | 22.9 / 24.9 | 19.0 / 19.1 | 1.4 / 1.4 | 15.0 / 19.3 |
| Linux x64 | ripgrep | 38 | Verify | 341.3 / 361.7 | 360.1 / 368.0 | 112.9 / 112.4 | 27.7 / 0.2 |
| Linux x64 | ripgrep | 38 | Five worktrees | 233.4 / 240.5 | 464.0 / 478.3 | 113.6 / 112.8 | 4.7 / 4.9 |
| Linux x64 | tokio | 17 | Reuse | 24.9 / 25.0 | 24.1 / 21.6 | 1.9 / 0.7 | 5.5 / 17.1 |
| Linux x64 | tokio | 17 | Verify | 50.1 / 59.2 | 50.7 / 59.0 | 2.9 / 3.3 | 36.7 / 42.0 |
| Linux x64 | tokio | 17 | Five worktrees | 216.7 / 188.2 | 296.9 / 314.0 | 76.8 / 70.9 | 59.3 / 20.0 |
| Linux x64 | uv | 63 | Reuse | 366.8 / 382.0 | 324.5 / 332.5 | 148.9 / 148.0 | 45.7 / 47.7 |
| Linux x64 | uv | 63 | Verify | 739.7 / 898.3 | 727.1 / 755.2 | 144.8 / 146.0 | 92.4 / 112.4 |
| Linux x64 | uv | 63 | Five worktrees | 663.2 / 673.7 | 1043.5 / 1085.9 | 167.9 / 146.0 | 82.8 / 84.4 |
| Linux x64 | zed | 19 | Reuse | 124.2 / 117.3 | 71.8 / 82.1 | 19.1 / 19.2 | 15.3 / 14.8 |
| Linux x64 | zed | 19 | Verify | 97.3 / 124.4 | 64.3 / 84.2 | 11.4 / 14.8 | 12.2 / 15.5 |
| Linux x64 | zed | 19 | Five worktrees | 469.7 / 653.6 | 652.8 / 727.5 | 130.9 / 139.6 | 58.6 / 81.5 |
| Linux Arm64 | semver | 20 | Reuse | 25.9 / 26.8 | 25.6 / 26.8 | 10.6 / 8.7 | 27.6 / 44.2 |
| Linux Arm64 | semver | 20 | Verify | 64.3 / 84.3 | 69.5 / 83.3 | 16.8 / 16.9 | 46.4 / 28.7 |
| Linux Arm64 | semver | 20 | Five worktrees | 126.2 / 117.3 | 332.1 / 269.6 | 90.8 / 76.3 | 5.5 / 3.3 |
| Linux Arm64 | ripgrep | 38 | Reuse | 37.2 / 38.6 | 34.2 / 35.0 | 16.8 / 16.9 | 44.8 / 14.6 |
| Linux Arm64 | ripgrep | 38 | Verify | 407.9 / 459.2 | 441.5 / 477.7 | 93.3 / 91.0 | 0.4 / 0.2 |
| Linux Arm64 | ripgrep | 38 | Five worktrees | 266.4 / 294.3 | 603.0 / 630.5 | 109.3 / 113.7 | 5.1 / 5.4 |
| Linux Arm64 | tokio | 17 | Reuse | 37.8 / 34.5 | 37.2 / 32.8 | 18.9 / 16.7 | 16.4 / 53.5 |
| Linux Arm64 | tokio | 17 | Verify | 77.6 / 91.3 | 65.2 / 82.7 | 16.8 / 16.9 | 73.4 / 11.5 |
| Linux Arm64 | tokio | 17 | Five worktrees | 236.0 / 169.2 | 394.6 / 396.4 | 114.6 / 113.4 | 26.6 / 7.1 |
| Linux Arm64 | uv | 63 | Reuse | 424.2 / 412.5 | 375.4 / 380.7 | 125.4 / 126.0 | 52.9 / 51.8 |
| Linux Arm64 | uv | 63 | Verify | 860.5 / 929.6 | 849.3 / 889.2 | 127.4 / 123.7 | 107.6 / 116.3 |
| Linux Arm64 | uv | 63 | Five worktrees | 816.8 / 778.8 | 1256.2 / 1327.8 | 166.4 / 248.6 | 102.4 / 67.8 |
| Linux Arm64 | zed | 19 | Reuse | 171.9 / 131.9 | 87.5 / 101.3 | 32.4 / 33.3 | 21.5 / 16.4 |
| Linux Arm64 | zed | 19 | Verify | 136.1 / 139.9 | 81.7 / 105.7 | 24.4 / 27.6 | 17.2 / 17.7 |
| Linux Arm64 | zed | 19 | Five worktrees | 512.7 / 635.3 | 853.4 / 949.6 | 198.8 / 196.0 | 64.1 / 79.5 |
| Windows x64 | semver | 20 | Reuse | 79.2 / 75.7 | 62.5 / 78.1 | 5.5 / 6.0 | 0.0 / 0.5 |
| Windows x64 | semver | 20 | Verify | 288.8 / 325.5 | 296.9 / 265.6 | 7.7 / 8.2 | 0.0 / 1.7 |
| Windows x64 | semver | 20 | Five worktrees | 463.6 / 405.8 | 1265.6 / 937.5 | 258.8 / 244.8 | 4.0 / 3.4 |
| Windows x64 | tokio | 17 | Reuse | 62.8 / 66.1 | 78.1 / 46.9 | 6.3 / 7.0 | 0.8 / 62.2 |
| Windows x64 | tokio | 17 | Verify | 233.8 / 260.6 | 203.1 / 171.9 | 8.1 / 8.4 | 1.3 / 1.6 |
| Windows x64 | tokio | 17 | Five worktrees | 347.1 / 361.1 | 687.5 / 1093.8 | 273.2 / 269.8 | 16.3 / 24.3 |

## Historical cold development builds

Each pair lists Cargo first and Subrosa second. Both used `nightly-2026-12-05`. The Linux x64 Zed run also omitted its project flags.
The release comparison excludes that run. [Qualified cold-build pairs](follow-up.md#cold-builds-against-cargo)

| Host | Project | Wall (ms) | CPU (ms) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- |
| Linux x64 | semver | 453.1 / 249.7 | 513.1 / 383.3 | 67.7 / 40.5 | 0.6 / 0.0 |
| Linux x64 | image | 10634.4 / 10197.8 | 48043.1 / 48106.6 | 1038.9 / 770.3 | 12.9 / 0.4 |
| Linux x64 | serde_json | 1614.0 / 1455.2 | 3118.1 / 3058.8 | 187.0 / 163.4 | 0.9 / 6.5 |
| Linux x64 | ripgrep | 4903.9 / 4712.1 | 19212.7 / 19565.2 | 610.7 / 474.3 | 20.9 / 6.7 |
| Linux x64 | tokio | 5421.4 / 3173.8 | 16392.8 / 11152.5 | 534.9 / 599.2 | 5.5 / 0.2 |
| Linux x64 | uv | 88366.9 / 86252.4 | 389164.8 / 388570.0 | 2051.6 / 1814.4 | 2834.6 / 4857.0 |
| Linux x64 | bevy | 127933.4 / 122880.2 | 595540.5 / 600789.7 | 7167.6 / 7043.1 | 7099.7 / 12509.4 |
| Linux x64 | zed | 489755.6 / 380099.5 | 2026575.3 / 1901937.6 | 6150.2 / 6705.9 | 22592.3 / 33191.5 |
| Linux Arm64 | semver | 536.5 / 336.0 | 626.5 / 480.0 | 97.4 / 56.4 | 0.7 / 0.0 |
| Linux Arm64 | image | 14156.2 / 13489.2 | 62492.4 / 60984.0 | 1184.0 / 908.6 | 12.2 / 38.1 |
| Linux Arm64 | serde_json | 1968.6 / 1830.9 | 3841.0 / 3762.9 | 245.4 / 210.8 | 0.9 / 0.0 |
| Linux Arm64 | ripgrep | 7381.8 / 6299.1 | 25992.7 / 25400.0 | 672.5 / 546.8 | 8.4 / 0.2 |
| Linux Arm64 | tokio | 6961.6 / 4004.2 | 20762.9 / 14044.0 | 610.2 / 683.7 | 5.6 / 10.3 |
| Linux Arm64 | uv | 121320.0 / 115972.7 | 527311.4 / 522066.7 | 2444.0 / 1806.8 | 3726.5 / 5126.0 |
| Windows x64 | semver | 907.9 / 666.0 | 1203.1 / 828.1 | 221.9 / 140.4 | 15.2 / 26.4 |
| Windows x64 | image | 16471.4 / 17783.4 | 93781.2 / 92171.9 | 2194.3 / 2197.6 | 353.5 / 689.6 |
| Windows x64 | serde_json | 2500.6 / 2319.4 | 5046.9 / 4796.9 | 681.5 / 491.0 | 27.4 / 40.7 |
| Windows x64 | ripgrep | 8530.0 / 9068.5 | 45375.0 / 48140.6 | 1818.6 / 1381.8 | 60.9 / 391.2 |
| Windows x64 | tokio | 10252.5 / 5261.1 | 28718.8 / 19625.0 | 1709.1 / 1091.4 | 77.9 / 106.1 |
| Windows x64 | uv | 105487.2 / 119325.8 | 692250.0 / 750687.5 | 3881.0 / 3467.2 | 4113.8 / 7198.7 |

The cold-build target is a win on at least 95% of a representative corpus, including Bevy and Zed.
This historical table counts completed pairs from the original nightly run. The 10% band uses Cargo wall time for each project.

| Host | Paired projects | Subrosa over 10% faster | Within 10% | Subrosa over 10% slower |
| --- | --- | --- | --- | --- |
| Linux x64 | 8 / 10 | 3 | 5 | 0 |
| Linux Arm64 | 6 / 10 | 3 | 3 | 0 |
| Windows x64 | 6 / 10 | 2 | 3 | 1 |

## Other native commands

The records preserve each available measurement. Each record includes the command exit code.

| Host | Command | Records |
| --- | --- | --- |
| Linux x64 | worktree-disk | 15 |
| Linux x64 | micro | 6 |
| Linux x64 | runtime-micro | 1 |
| Linux x64 | engine | 18 |
| Linux x64 | cargo-semver | 10 |
| Linux x64 | cargo-serde_json | 10 |
| Linux x64 | cargo-image | 10 |
| Linux x64 | cargo-ripgrep | 10 |
| Linux x64 | cargo-bevy | 4 |
| Linux x64 | cargo-wasmtime | 4 |
| Linux x64 | cargo-ws-100-f4-k3 | 10 |
| Linux x64 | cargo-ws-1000-f4-k3 | 10 |
| Linux x64 | cargo-ws-10000-f4-k3 | 4 |
| Linux x64 | cargo-uv | 4 |
| Linux x64 | cargo-iggy | 4 |
| Linux x64 | cargo-zed | 4 |
| Linux x64 | cargo-tokio | 10 |
| Linux Arm64 | worktree-disk | 17 |
| Linux Arm64 | micro | 6 |
| Linux Arm64 | runtime-micro | 1 |
| Linux Arm64 | engine | 18 |
| Linux Arm64 | cargo-semver | 10 |
| Linux Arm64 | cargo-serde_json | 10 |
| Linux Arm64 | cargo-image | 10 |
| Linux Arm64 | cargo-ripgrep | 10 |
| Linux Arm64 | cargo-tokio | 10 |
| Linux Arm64 | cargo-bevy | 4 |
| Linux Arm64 | cargo-wasmtime | 4 |
| Linux Arm64 | cargo-ws-10000-f4-k3 | 4 |
| Linux Arm64 | cargo-ws-100-f4-k3 | 10 |
| Linux Arm64 | cargo-ws-1000-f4-k3 | 10 |
| Windows x64 | worktree-disk | 22 |
| Windows x64 | cargo-semver | 10 |
| Windows x64 | cargo-serde_json | 10 |
| Windows x64 | cargo-image | 10 |
| Windows x64 | cargo-ripgrep | 10 |
| Windows x64 | cargo-tokio | 4 |
| Windows x64 | cargo-bevy | 4 |
| Windows x64 | cargo-wasmtime | 4 |
| Windows x64 | cargo-ws-10000-f4-k3 | 4 |
| Windows x64 | cargo-ws-100-f4-k3 | 10 |

[Native command records](native-commands.jsonl)

### Runtime costs

The runtime reports nanoseconds for each timed operation. A failed bound appears in the command coverage.

| Host | Start (ns) | Yield (ns) | Round trip (ns) | Wake p99 (ns) | Idle polls | Result |
| --- | --- | --- | --- | --- | --- | --- |
| Linux x64 | 62066 | 278 | 20626 | 26295 | 2 | Missed a bound |
| Linux Arm64 | 64954 | 410 | 9770 | 5792 | 2 | Passed |

## Coverage

These counts cover the additional hosted commands. The twelve daily workflows completed on each of the four platforms.

| Host | Completed | Failed | Upstream limitations | Unreached |
| --- | --- | --- | --- | --- |
| Linux x64 | 29 | 3 | 0 | 0 |
| Linux Arm64 | 25 | 4 | 0 | 0 |
| Windows x64 | 18 | 9 | 1 | 5 |

The coverage record lists each command and its diagnostic. A paired comparison requires two completed measurements.

[Coverage by command](coverage.json)

The command receipts identify each host, the archive hashes, and the harness revision. Device writes include other activity on the host.

[Paired samples](pairs.jsonl) · [Command receipts](commands.jsonl) · [Daily workflows](../../../README.md)

## Benchmark harness revisions

Start from `888d0934` to reproduce the measurement harness. Apply the listed xtask changes in order through the recorded driver revision. Each change has the same Git patch ID in the measurement checkout and on main. The measured executables came from their archives.

| Measurement checkout | Equivalent main commit | Change |
| --- | --- | --- |
| `e26d761a` | `e26d761a` | Keep the seed environment |
| `e3e45d53` | `0fa542e2` | Prepare the project tools |
| `3c2a049e` | `9043f962` | Retain compiler errors |
| `d1425d83` | `105f6e0b` | Check out pinned submodules |

The command receipts include the workload arguments. Replace the archive and checkout placeholders with local paths.
