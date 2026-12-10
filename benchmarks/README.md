# Benchmark results

[December 9 performance investigations and native qualification](gap/2026-12-09/README.md)

These measurements predate the clean organizational Git history. Each report identifies the source that ran. The organizational snapshot has a new commit ID.

Daily workflow revision `3530ef3a32b8cc5a63eb60fef1498a561a46b0d8` on December 7, 2026 UTC.
Compare tools within one row. The [repeated trials](additional/README.md) and the [gap report](gap/README.md) use different subrosa revisions.

The daily suite used observation version 380. The later macOS build and debug-tool corrections changed the observation version.
The daily suite used the executable from each verified platform archive. [Standalone release sizes](release/README.md) · [Archive and executable checksums](raw/release-archives.json)

[Daily workflows](#macos-arm64) · [Repeated trials](additional/README.md) · [Cargo baselines](#cargo-baselines-and-model-benchmarks) · [Registry resolution](resolution/README.md) · [Top 1,000 builds](compatibility/README.md) · [Bun migration](bun/README.md)

Each pair gives the comparison tool first and subrosa second. CPU and peak memory cover the workload process tree.
Device writes cover the host device during the measurement. A dash marks a missing reading.
Writeback can occur after a command exits. Compare allocated disk space in the separate worktree tables.

macOS sampled physical footprint. Linux used a delegated cgroup, and Windows uses job commit when available.
The raw records identify each counter and sampling interval. Sampling can miss the peak of a short command.

| Host | Hardware | Logical CPUs | Installed memory | Benchmark CPU allocation |
| --- | --- | ---: | ---: | --- |
| macOS 27.2.1 Arm64 | Apple M1 Pro | 10 | 16 GiB | Host scheduler |
| Linux x64 (Ubuntu 24.04, glibc 2.39) | c8i.8xlarge, Xeon 6975P-C | 32 | 64 GiB | CPUs 2 to 7 |
| Linux Arm64 (Ubuntu 24.04, glibc 2.39) | r8g.4xlarge, Neoverse V2 | 16 | 128 GiB | CPUs 2 to 7 |
| Windows Server 2025 x64 | c8i.2xlarge | 8 | 16 GiB | Host scheduler |

The Mac ran on AC power. The three busiest processes together used 16.6% of one logical CPU before the run.

[Reproduce the daily workflows](../benches/README.md#quick-daily-benchmarks) · [Bun migration](bun/README.md)

Each single pair describes one observation.
The affected-package benchmark on this measured revision compared subrosa with Cargo-Rail. The current harness checked both forms of the plan against a stock Cargo rebuild on all four platforms. [Current affected-package results](additional/README.md#affected-packages-after-a-change)

![Wall time for the twelve daily workflows on four platforms](workflows.svg)

| Platform | Completed workflows | Remaining workflows |
| --- | ---: | --- |
| macOS Arm64 | 12/12 | Complete |
| Linux x64 | 12/12 | Complete |
| Linux Arm64 | 12/12 | Complete |
| Windows x64 | 12/12 | Complete |

## Daily performance targets

The target for these four operations is a 10× reduction in elapsed time against Cargo.
Each cell divides Cargo time by subrosa time in the daily pair. A value below 10 falls short in that observation.

| Host | Warm check | Warm build | Second worktree | Branch switch |
| --- | ---: | ---: | ---: | ---: |
| macOS Arm64 | 13.46× | 13.06× | 58.78× | 40.79× |
| Linux x64 | 4.66× | 3.73× | 80.08× | 20.65× |
| Linux Arm64 | 5.52× | 3.54× | 124.52× | 72.29× |
| Windows x64 | 1.81× | 0.88× | 12.10× | 12.15× |

The repeated trials give the variation for the host and workload where those runs completed. [Repeated results](additional/README.md)

## macOS Arm64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| check | ripgrep cold check, defaults | cargo | 1 | 4.087 / 3.600 | 17.606 / 17.081 | 601.8 / 439.5 | 135.0 / 111.0 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.158 / 0.012 | 0.145 / 0.012 | 18.9 / 0.2 | 1.4 / 0.5 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.289 / 0.150 | 0.270 / 0.145 | 75.7 / 54.8 | 8.5 / 9.7 |
| build | ripgrep cold build, defaults | cargo | 1 | 5.679 / 5.144 | 27.605 / 27.356 | 738.7 / 658.1 | 250.8 / 253.2 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.165 / 0.013 | 0.150 / 0.012 | 20.6 / 0.2 | 3.8 / 0.5 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 4.710 / 0.011 | 26.754 / 0.011 | 756.4 / 0.2 | 218.6 / 0.5 |
| build | ripgrep edit, build, defaults | cargo | 1 | 0.605 / 0.507 | 1.093 / 0.961 | 192.9 / 184.2 | 35.8 / 41.0 |
| edit | ripgrep body edit | cargo | 1 | 0.701 / 0.550 | 1.082 / 0.993 | 166.2 / 156.5 | 49.0 / 42.0 |
| edit | ripgrep signature edit | cargo | 1 | 0.941 / 0.923 | 1.600 / 1.496 | 204.2 / 196.6 | 252.0 / 103.4 |
| test | semver cold test, defaults | cargo | 1 | 8.388 / 7.255 | 31.424 / 31.522 | 921.9 / 736.0 | 328.8 / 219.2 |
| test | semver warm test, defaults | cargo | 1 | 0.452 / 0.044 | 0.931 / 0.032 | 206.8 / 5.4 | 4.9 / 0.5 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.432 / 0.268 | 0.913 / 0.951 | 220.1 / 196.7 | 2.3 / 10.5 |
| test | semver edit, test, defaults | cargo | 1 | 1.280 / 0.559 | 2.353 / 1.547 | 219.5 / 142.3 | 15.4 / 12.1 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 10.225 / 6.497 | 35.045 / 29.281 | 1090.8 / 795.1 | 594.6 / 324.0 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.169 / 0.013 | 0.157 / 0.014 | 19.0 / 0.2 | 0.1 / 0.5 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 0.783 / 0.789 | 0.802 / 0.809 | 177.8 / 122.0 | 22.6 / 28.5 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 6.223 / 5.667 | 27.877 / 28.328 | 778.1 / 666.5 | 254.5 / 256.2 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 5.054 / 0.086 | 27.640 / 0.088 | 719.2 / 7.0 | 215.1 / 2.2 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 0.610 / 1.338 | 1.077 / 2.956 | 180.9 / 261.0 | 35.8 / 49.1 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 0.616 / 0.521 | 1.091 / 0.992 | 159.9 / 164.5 | 35.9 / 36.9 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 0.617 / 0.015 | 1.100 / 0.014 | 194.2 / 0.2 | 36.0 / 0.5 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 0.630 / 0.015 | 1.090 / 0.015 | 196.3 / 0.2 | 35.9 / 0.5 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 5.187 / 0.012 | 27.796 / 0.012 | 739.5 / 0.2 | 232.2 / 0.5 |
| since | ripgrep prepare affected build plans | cargo-rail | 1 | 7.445 / 6.070 | 29.010 / 28.037 | 758.3 / 634.0 | 305.8 / 259.0 |
| since | ripgrep warm --since affected build packages | cargo-rail | 1 | 0.276 / 0.203 | 0.254 / 0.190 | 11.0 / 6.3 | 0.0 / 0.0 |
| coverage | semver cold coverage, defaults | cargo | 1 | 10.560 / 7.798 | 32.177 / 31.475 | 886.6 / 709.7 | 228.7 / 202.8 |
| coverage | semver warm coverage, defaults | cargo | 1 | 1.825 / 0.127 | 2.901 / 0.345 | 227.2 / 16.7 | 22.6 / 1.0 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 1.833 / 0.338 | 2.930 / 0.737 | 206.3 / 82.2 | 116.2 / 7.8 |
| lock | ripgrep lock | cargo | 1 | 0.556 / 0.510 | 0.190 / 0.140 | 38.0 / 21.3 | 3.6 / 2.5 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 5.782 / 5.268 | 26.881 / 26.536 | 717.7 / 694.0 | 252.4 / 250.4 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 0.627 / 1.285 | 1.123 / 2.910 | 161.8 / 242.5 | 35.8 / 49.1 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 5.006 / 4.817 | 22.862 / 23.007 | 499.5 / 493.7 | 213.8 / 230.8 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 0.636 / 1.275 | 1.116 / 2.925 | 180.0 / 242.5 | 37.7 / 49.4 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 2.158 / 2.167 | 5.579 / 5.553 | 248.9 / 275.6 | 83.6 / 100.5 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 1.886 / 1.831 | 4.063 / 4.107 | 281.3 / 249.8 | 68.4 / 73.0 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 1.868 / 1.776 | 4.689 / 4.691 | 273.2 / 245.8 | 70.9 / 73.8 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 0.626 / 1.298 | 1.294 / 3.095 | 195.6 / 275.1 | 37.6 / 51.6 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 1.732 / 1.707 | 3.822 / 3.866 | 255.0 / 276.4 | 61.5 / 66.4 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 0.626 / 1.291 | 1.100 / 2.914 | 195.2 / 276.6 | 35.8 / 150.6 |
| replay | ripgrep replay total | cargo | 1 | 20.948 / 22.714 | 72.530 / 79.604 | 717.7 / 694.0 | 897.6 / 1095.5 |
| release | ripgrep cold build, release | cargo | 1 | 12.001 / 13.139 | 82.513 / 80.895 | 1005.4 / 949.8 | 205.3 / 194.4 |
| agents | ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 19.424 / 5.588 | 146.567 / 28.039 | 2730.4 / 693.1 | 1133.6 / 258.9 |
| agents | ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 5.237 / 5.588 | 27.392 / 28.039 | 673.5 / 693.1 | 249.6 / 258.9 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | ---: | ---: |
| ripgrep worktree workload, bytes | cargo | 409.7 / 338.8 | 417.1 / 348.0 |

[Host and compiler](raw/macos/host.json) · [Commands](raw/macos/commands.jsonl) · [Paired samples](raw/macos/lab.jsonl) · [Device counters](raw/macos/host-io.jsonl) · [Command logs](raw/macos/command-logs.tar.gz)

## Linux x64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| check | ripgrep cold check, defaults | cargo | 1 | 2.747 / 2.791 | 11.353 / 11.445 | 623.7 / 522.1 | 2.8 / 102.0 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.062 / 0.013 | 0.058 / 0.006 | 18.9 / 4.0 | 0.0 / 0.0 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.191 / 0.159 | 0.179 / 0.131 | 72.1 / 65.1 | 0.4 / 9.8 |
| build | ripgrep cold build, defaults | cargo | 1 | 4.886 / 4.752 | 19.566 / 19.870 | 711.5 / 629.5 | 2.8 / 231.9 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.061 / 0.016 | 0.057 / 0.006 | 18.6 / 4.2 | 0.0 / 0.0 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 4.565 / 0.017 | 19.308 / 0.008 | 685.4 / 4.3 | 0.0 / 0.0 |
| build | ripgrep edit, build, defaults | cargo | 1 | 0.363 / 0.374 | 0.498 / 0.479 | 185.8 / 182.8 | 0.5 / 50.3 |
| edit | ripgrep body edit | cargo | 1 | 0.395 / 0.389 | 0.542 / 0.512 | 192.1 / 194.3 | 0.1 / 47.1 |
| edit | ripgrep signature edit | cargo | 1 | 0.556 / 0.591 | 0.787 / 0.786 | 210.1 / 212.7 | 0.1 / 61.0 |
| test | semver cold test, defaults | cargo | 1 | 6.523 / 6.680 | 24.179 / 24.564 | 892.2 / 730.5 | 5.3 / 191.4 |
| test | semver warm test, defaults | cargo | 1 | 0.191 / 0.040 | 0.366 / 0.024 | 129.1 / 6.5 | 0.0 / 0.6 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.188 / 0.110 | 0.354 / 0.347 | 124.2 / 127.5 | 0.0 / 8.7 |
| test | semver edit, test, defaults | cargo | 1 | 0.305 / 0.392 | 0.800 / 1.052 | 172.6 / 302.3 | 0.1 / 47.8 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 8.385 / 5.972 | 24.814 / 18.892 | 871.9 / 809.6 | 160.4 / 40.4 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.070 / 0.015 | 0.065 / 0.006 | 21.2 / 4.0 | 51.1 / 1.4 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 0.647 / 0.630 | 0.614 / 0.602 | 182.7 / 157.8 | 22.1 / 41.5 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 4.803 / 4.988 | 19.528 / 19.914 | 744.7 / 627.1 | 2.9 / 251.3 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 4.551 / 0.057 | 19.345 / 0.042 | 651.2 / 32.0 | 6.5 / 2.6 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 0.378 / 1.290 | 0.524 / 2.655 | 188.4 / 268.3 | 0.1 / 61.4 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 0.364 / 0.369 | 0.504 / 0.484 | 186.5 / 183.1 | 0.1 / 48.2 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 0.369 / 0.027 | 0.511 / 0.016 | 188.4 / 27.3 | 0.1 / 0.0 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 0.375 / 0.018 | 0.523 / 0.008 | 190.3 / 4.6 | 0.1 / 0.0 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 4.585 / 0.020 | 19.369 / 0.008 | 658.2 / 4.2 | 6.1 / 0.0 |
| since | ripgrep prepare affected build plans | cargo-rail | 1 | 5.370 / 4.955 | 19.880 / 20.066 | 772.3 / 628.4 | 11.6 / 241.7 |
| since | ripgrep warm --since affected build packages | cargo-rail | 1 | 0.132 / 0.048 | 0.126 / 0.032 | 17.7 / 7.8 | 0.0 / 0.6 |
| coverage | semver cold coverage, defaults | cargo | 1 | 6.564 / 6.414 | 24.249 / 24.296 | 870.5 / 688.8 | 11.9 / 226.0 |
| coverage | semver warm coverage, defaults | cargo | 1 | 0.674 / 0.191 | 1.550 / 0.239 | 154.9 / 24.6 | 0.0 / 0.8 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 0.654 / 0.356 | 1.542 / 0.743 | 170.4 / 176.6 | 0.1 / 49.6 |
| lock | ripgrep lock | cargo | 1 | 0.138 / 0.100 | 0.077 / 0.082 | 43.1 / 24.8 | 0.7 / 0.1 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 4.770 / 4.662 | 19.208 / 19.449 | 714.5 / 631.0 | 8.0 / 228.3 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 0.389 / 1.267 | 0.523 / 2.619 | 188.7 / 269.9 | 0.0 / 60.7 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 4.520 / 4.406 | 16.455 / 16.648 | 540.3 / 626.5 | 2.0 / 207.8 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 0.398 / 1.265 | 0.544 / 2.625 | 193.0 / 269.5 | 0.0 / 60.7 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 2.024 / 2.075 | 4.826 / 4.916 | 311.0 / 315.2 | 0.1 / 159.3 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 1.808 / 1.845 | 3.790 / 3.833 | 293.9 / 297.0 | 2.3 / 215.3 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 1.745 / 1.813 | 4.194 / 4.244 | 297.7 / 299.9 | 0.0 / 86.5 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 0.378 / 1.258 | 0.675 / 2.790 | 191.1 / 273.9 | 0.0 / 138.4 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 1.687 / 1.724 | 3.538 / 3.591 | 287.7 / 287.7 | 35.9 / 76.6 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 0.381 / 1.273 | 0.515 / 2.624 | 188.9 / 269.0 | 0.0 / 175.4 |
| replay | ripgrep replay total | cargo | 1 | 18.101 / 21.587 | 54.268 / 63.339 | 714.5 / 631.0 | 48.4 / 1409.0 |
| release | ripgrep cold build, release | cargo | 1 | 10.950 / 11.070 | 57.854 / 57.813 | 868.8 / 933.8 | 2.9 / 167.2 |
| agents | ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 17.986 / 5.251 | 105.408 / 20.860 | 3052.1 / 704.0 | 6.7 / 236.2 |
| agents | ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 4.899 / 5.251 | 19.937 / 20.860 | 633.2 / 704.0 | 230.1 / 236.2 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | ---: | ---: |
| ripgrep worktree workload, bytes | cargo | 375.9 / 338.3 | 382.6 / 350.1 |

[Host and compiler](raw/linux-x64/host.json) · [Commands](raw/linux-x64/commands.jsonl) · [Paired samples](raw/linux-x64/lab.jsonl) · [Device counters](raw/linux-x64/host-io.jsonl) · [Command logs](raw/linux-x64/command-logs.tar.gz)

## Linux Arm64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| check | ripgrep cold check, defaults | cargo | 1 | 3.499 / 3.435 | 14.794 / 14.442 | 683.8 / 555.9 | 14.3 / 102.1 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.064 / 0.012 | 0.058 / 0.006 | 20.9 / 3.7 | 0.0 / 0.3 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.219 / 0.174 | 0.214 / 0.169 | 79.2 / 68.3 | 0.1 / 9.8 |
| build | ripgrep cold build, defaults | cargo | 1 | 7.130 / 6.701 | 26.369 / 25.995 | 775.2 / 654.4 | 2.8 / 232.9 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.066 / 0.019 | 0.059 / 0.007 | 18.8 / 4.3 | 0.0 / 0.2 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 6.897 / 0.017 | 26.170 / 0.009 | 693.6 / 4.1 | 0.1 / 0.2 |
| build | ripgrep edit, build, defaults | cargo | 1 | 1.058 / 0.458 | 1.101 / 0.569 | 387.1 / 205.1 | 35.6 / 50.5 |
| edit | ripgrep body edit | cargo | 1 | 1.094 / 0.475 | 1.147 / 0.607 | 392.8 / 208.0 | 0.1 / 47.1 |
| edit | ripgrep signature edit | cargo | 1 | 1.304 / 0.737 | 1.453 / 0.940 | 411.9 / 228.4 | 0.1 / 66.9 |
| test | semver cold test, defaults | cargo | 1 | 8.667 / 8.273 | 32.070 / 31.334 | 864.7 / 708.6 | 5.4 / 199.7 |
| test | semver warm test, defaults | cargo | 1 | 0.297 / 0.061 | 0.661 / 0.045 | 352.6 / 6.7 | 0.0 / 0.5 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.300 / 0.210 | 0.659 / 0.683 | 337.6 / 329.0 | 0.0 / 0.5 |
| test | semver edit, test, defaults | cargo | 1 | 0.565 / 0.477 | 1.661 / 1.340 | 565.3 / 298.5 | 0.1 / 49.1 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 10.405 / 6.459 | 31.454 / 24.066 | 945.3 / 990.7 | 164.7 / 113.8 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.070 / 0.017 | 0.066 / 0.007 | 18.4 / 3.7 | 9.2 / 0.5 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 0.792 / 0.731 | 0.708 / 0.708 | 197.1 / 145.8 | 16.9 / 61.4 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 7.146 / 6.531 | 26.167 / 25.588 | 756.7 / 636.9 | 2.8 / 239.7 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 6.850 / 0.055 | 25.653 / 0.044 | 686.6 / 32.0 | 0.1 / 2.7 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 1.056 / 1.737 | 1.099 / 3.375 | 388.7 / 284.5 | 0.1 / 61.6 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 1.054 / 0.453 | 1.096 / 0.566 | 387.5 / 203.3 | 0.1 / 76.1 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 1.050 / 0.021 | 1.097 / 0.013 | 387.1 / 27.3 | 47.2 / 0.5 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 1.058 / 0.015 | 1.109 / 0.009 | 388.8 / 4.3 | 0.1 / 0.5 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 6.765 / 0.015 | 25.806 / 0.009 | 739.0 / 4.1 | 0.1 / 0.2 |
| since | ripgrep prepare affected build plans | cargo-rail | 1 | 7.711 / 6.724 | 26.862 / 26.337 | 806.7 / 644.1 | 11.6 / 242.3 |
| since | ripgrep warm --since affected build packages | cargo-rail | 1 | 0.140 / 0.059 | 0.136 / 0.039 | 18.1 / 6.4 | 0.0 / 0.6 |
| coverage | semver cold coverage, defaults | cargo | 1 | 8.864 / 8.337 | 32.419 / 31.190 | 810.9 / 797.0 | 42.5 / 193.4 |
| coverage | semver warm coverage, defaults | cargo | 1 | 0.964 / 0.206 | 2.339 / 0.282 | 460.3 / 23.3 | 0.1 / 0.9 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 0.957 / 0.409 | 2.343 / 0.879 | 465.4 / 176.4 | 0.1 / 50.9 |
| lock | ripgrep lock | cargo | 1 | 0.145 / 0.310 | 0.089 / 0.092 | 43.1 / 24.3 | 0.7 / 6.8 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 6.896 / 6.407 | 25.246 / 24.657 | 714.5 / 639.1 | 2.5 / 229.3 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 1.056 / 1.697 | 1.098 / 3.325 | 388.8 / 286.5 | 0.0 / 61.1 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 6.499 / 5.910 | 21.762 / 21.309 | 621.6 / 565.3 | 8.1 / 223.6 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 1.100 / 1.734 | 1.150 / 3.376 | 395.0 / 286.4 | 15.8 / 70.5 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 3.364 / 2.840 | 6.714 / 6.345 | 508.0 / 331.2 | 133.9 / 102.2 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 3.116 / 2.536 | 5.407 / 4.920 | 488.5 / 310.2 | 0.0 / 156.8 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 2.952 / 2.404 | 5.856 / 5.443 | 491.5 / 317.6 | 0.0 / 211.6 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 1.076 / 1.702 | 1.308 / 3.531 | 390.0 / 290.3 | 0.0 / 85.5 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 2.805 / 2.287 | 4.936 / 4.508 | 482.9 / 304.4 | 46.6 / 105.3 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 1.056 / 1.674 | 1.100 / 3.272 | 390.2 / 284.3 | 0.0 / 61.0 |
| replay | ripgrep replay total | cargo | 1 | 29.919 / 29.190 | 74.578 / 80.686 | 714.5 / 639.1 | 207.1 / 1307.0 |
| release | ripgrep cold build, release | cargo | 1 | 14.783 / 14.383 | 69.014 / 68.813 | 918.2 / 896.3 | 2.8 / 209.0 |
| agents | ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 25.290 / 6.716 | 146.823 / 26.387 | 3334.9 / 750.2 | 66.5 / 274.1 |
| agents | ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 6.262 / 6.716 | 25.407 / 26.387 | 630.8 / 750.2 | 231.1 / 274.1 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | ---: | ---: |
| ripgrep worktree workload, bytes | cargo | 376.8 / 339.2 | 383.0 / 351.5 |

[Host and compiler](raw/linux-arm64/host.json) · [Commands](raw/linux-arm64/commands.jsonl) · [Paired samples](raw/linux-arm64/lab.jsonl) · [Device counters](raw/linux-arm64/host-io.jsonl) · [Command logs](raw/linux-arm64/command-logs.tar.gz)

## Windows x64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| check | ripgrep cold check, defaults | cargo | 1 | 7.140 / 7.626 | 30.922 / 33.531 | 1348.8 / 901.9 | 173.9 / 252.7 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.136 / 0.075 | 0.109 / 0.078 | 13.0 / 6.8 | 0.6 / 1.1 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.357 / 0.349 | 0.391 / 0.312 | 156.8 / 150.7 | 0.3 / 10.1 |
| build | ripgrep cold build, defaults | cargo | 1 | 13.717 / 13.152 | 50.234 / 52.719 | 1388.1 / 1156.7 | 334.1 / 429.4 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.137 / 0.156 | 0.156 / 0.062 | 13.0 / 6.6 | 0.0 / 1.3 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 12.352 / 0.166 | 49.125 / 0.047 | 1389.3 / 6.8 | 257.3 / 1.2 |
| build | ripgrep edit, build, defaults | cargo | 1 | 1.479 / 1.429 | 1.922 / 1.703 | 275.7 / 197.0 | 56.3 / 61.2 |
| edit | ripgrep body edit | cargo | 1 | 1.511 / 1.437 | 1.828 / 1.688 | 278.2 / 202.5 | 56.4 / 60.7 |
| edit | ripgrep signature edit | cargo | 1 | 2.022 / 1.956 | 2.766 / 2.750 | 275.8 / 265.1 | 70.5 / 77.1 |
| test | semver cold test, defaults | cargo | 1 | 14.873 / 14.829 | 54.734 / 56.438 | 1501.8 / 1251.3 | 291.8 / 345.7 |
| test | semver warm test, defaults | cargo | 1 | 0.582 / 0.964 | 1.078 / 0.719 | 651.6 / 140.3 | 3.2 / 1.6 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.595 / 0.434 | 1.188 / 1.016 | 653.8 / 362.6 | 1.8 / 2.3 |
| test | semver edit, test, defaults | cargo | 1 | 1.474 / 1.004 | 3.688 / 1.906 | 663.5 / 281.7 | 34.0 / 15.1 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 40.097 / 23.347 | 51.516 / 53.297 | 1290.5 / 1175.4 | 545.6 / 646.3 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.212 / 0.055 | 0.250 / 0.047 | 14.3 / 6.7 | 0.4 / 1.2 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 2.491 / 6.314 | 1.188 / 1.141 | 266.2 / 177.6 | 23.0 / 32.5 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 14.067 / 12.972 | 50.500 / 53.703 | 1416.6 / 1130.8 | 339.4 / 419.6 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 13.361 / 1.104 | 48.938 / 0.453 | 1396.9 / 14.7 | 262.6 / 36.3 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 1.417 / 2.789 | 1.688 / 4.688 | 276.2 / 283.6 | 55.7 / 77.9 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 1.427 / 1.371 | 1.484 / 1.688 | 283.2 / 198.8 | 56.8 / 62.7 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 1.420 / 0.091 | 1.453 / 0.109 | 277.0 / 7.2 | 55.6 / 35.4 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 1.426 / 0.117 | 1.562 / 0.094 | 280.0 / 7.2 | 32.8 / 1.2 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 12.572 / 0.300 | 49.594 / 0.234 | 1414.4 / 7.0 | 259.1 / 1.3 |
| since | ripgrep prepare affected build plans | cargo-rail | 1 | 16.482 / 13.687 | 51.172 / 53.781 | 1333.9 / 1103.1 | 354.7 / 440.1 |
| since | ripgrep warm --since affected build packages | cargo-rail | 1 | 0.616 / 0.350 | 0.531 / 0.312 | 12.4 / 9.4 | 0.9 / 0.5 |
| coverage | semver cold coverage, defaults | cargo | 1 | 14.476 / 14.077 | 55.625 / 55.719 | 1452.3 / 1225.0 | 296.3 / 344.1 |
| coverage | semver warm coverage, defaults | cargo | 1 | 2.552 / 0.301 | 4.328 / 0.406 | 689.2 / 25.6 | 42.9 / 1.8 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 2.539 / 0.629 | 4.078 / 1.078 | 691.4 / 235.7 | 40.2 / 15.6 |
| lock | ripgrep lock | cargo | 1 | 0.188 / 0.163 | 0.125 / 0.141 | 34.5 / 23.6 | 4.9 / 3.4 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 13.515 / 12.460 | 49.172 / 51.875 | 1395.4 / 1089.2 | 342.0 / 404.8 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 0.134 / 2.807 | 0.156 / 4.859 | 13.2 / 285.5 | 1.0 / 78.5 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 11.834 / 11.705 | 40.516 / 43.641 | 1173.9 / 993.4 | 261.0 / 335.9 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 1.544 / 2.737 | 1.750 / 4.453 | 275.9 / 283.8 | 55.8 / 75.2 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 5.934 / 5.118 | 8.750 / 9.359 | 438.9 / 427.2 | 114.1 / 121.8 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 5.387 / 4.690 | 6.203 / 6.594 | 303.8 / 285.8 | 97.9 / 100.6 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 5.020 / 4.141 | 7.688 / 7.922 | 422.8 / 371.8 | 98.0 / 105.0 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 0.527 / 2.820 | 0.484 / 5.047 | 131.0 / 293.4 | 2.6 / 79.7 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 4.844 / 3.896 | 6.219 / 6.422 | 301.2 / 295.0 | 90.0 / 93.0 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 0.137 / 2.768 | 0.125 / 4.516 | 13.1 / 286.9 | 1.0 / 75.7 |
| replay | ripgrep replay total | cargo | 1 | 48.877 / 53.141 | 121.062 / 144.688 | 1395.4 / 1089.2 | 1063.4 / 1470.3 |
| release | ripgrep cold build, release | cargo | 1 | 28.111 / 28.129 | 145.328 / 147.703 | 1411.2 / 1262.5 | 235.5 / 311.6 |
| agents | ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 47.857 / 13.495 | 260.906 / 54.625 | 6694.3 / 1145.0 | 1482.6 / 470.8 |
| agents | ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 13.015 / 13.495 | 53.984 / 54.625 | 1114.4 / 1145.0 | 429.6 / 470.8 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | ---: | ---: |
| ripgrep worktree workload, bytes | cargo | 434.5 / 478.1 | 439.1 / 483.8 |

[Host and compiler](raw/windows/host.json) · [Commands](raw/windows/commands.jsonl) · [Paired samples](raw/windows/lab.jsonl) · [Device counters](raw/windows/host-io.jsonl) · [Command logs](raw/windows/command-logs.tar.gz)

## Additional macOS measurements

The Cargo baselines covered ten third-party projects and three generated workspaces. Each record identifies the project revision, toolchain, and scenario.
The 100, 1,000, and 10,000-member workspaces each used up to four dependencies per member and three features.
The Cargo records include CPU time and maximum RSS for a single process where the operating system supplied those counters.
[Cargo samples](raw/macos/cargo/) · [Model microbenchmarks](raw/macos/micro.jsonl)

Two Tokio worktrees ran 236 integration tests each. The subrosa store occupied 416,731,136 bytes after both runs.
Of that total, 416,718,848 bytes were pinned. Its configured budget was 536,870,912 bytes.
[Tokio worktree disk measurements](raw/macos/tokio-disk.txt)

[Top 1,000 build comparisons](compatibility/README.md)

[Crates.io resolution](resolution/README.md)

[Repeated trials and extra commands](additional/README.md)

## Cargo baselines and model benchmarks

The thirteen Cargo baselines include ten upstream projects and three generated workspaces. Each project has its own scenarios.
The additional records give each upstream revision, toolchain, command status, and result.

| Host | Cargo projects with completed baselines | Model microbenchmarks | Tokio disk workload |
| --- | ---: | --- | --- |
| macOS Arm64 | 13 / 13 | Passed | Passed |
| Linux x64 | 13 / 13 | Passed | Passed |
| Linux Arm64 | 13 / 13 | Passed | Passed |
| Windows x64 | 12 / 13 | Passed | Passed |

Three Linux Arm64 Cargo baselines used a 128 GiB host. The other ten used the 16 GiB host.
Stock Cargo could not compile two Unix-only Tokio benchmarks on Windows. Its two-worktree disk workload passed.
[Supplemental results and diagnostics](additional/README.md)
