# Benchmark results

Daily workflow revision `888d0934acfcb45a108f1c474d3f870c1d3d8aa7` on December 10, 2026 UTC.
The twelve workflows ran once on each of four hosts with observation version 396. The subsequent Cargo metadata correction uses observation version 397.
The Mac built the release profile from a clean source checkout. The other hosts used their verified native archives.

[Wins, ties, losses, and missing results](comparisons.md) · [Daily workflows](#macos-arm64) · [Repeated trials](additional/README.md) · [Registry resolution](resolution/README.md) · [Top 1,000 builds](compatibility/README.md) · [Bun migration](bun/README.md)

Each pair gives the comparison tool first and subrosa second. Wall time and CPU time use seconds. Memory and device writes use MiB.
Peak memory covers the process tree. Device writes include other activity on the host and can continue after a command exits.
A dash marks an unavailable counter. One pair gives one observation.

| Host | Hardware | Logical CPUs | Installed memory | Benchmark CPU allocation |
| --- | --- | --- | --- | --- |
| macOS 27.2.1 Arm64 | Apple M1 Pro | 10 | 16 GiB | Host scheduler |
| Linux x64 (Ubuntu 24.04.5) | Intel Xeon Platinum 8488C | 8 | 61.77 GiB visible | CPUs 2 to 7 |
| Linux Arm64 (Ubuntu 24.04) | Neoverse-V2 | 8 | 61.65 GiB visible | CPUs 2 to 7 |
| Windows Server 2025 Datacenter x64 | Intel(R) Xeon(R) 6975P-C | 16 | 62.87 GiB visible | Host scheduler |

The Mac ran on AC power. Linux used a delegated cgroup. Windows used job accounting. The raw samples name each counter.

[Daily performance gates and command timings](raw/2026-12-10/report.md) · [Additional native benchmarks](raw/2026-12-10/additional/README.md) · [Standalone release sizes](release/README.md)

The follow-up records the compiler for each corrected cold build and the earlier archive for Windows scheduling. [Corrected measurements and command coverage](raw/2026-12-10/additional/follow-up.md)

[Reproduce the daily workflows](../benches/README.md#quick-daily-benchmarks) · [December 9 investigations](gap/2026-12-09/README.md) · [December 7 daily measurements](https://github.com/rebasedinc/subrosa/blob/888d0934acfcb45a108f1c474d3f870c1d3d8aa7/benchmarks/README.md)

![Wall time for twelve daily workflows on four platforms](workflows.svg)

## Daily performance targets

The target is a 10× reduction in elapsed time against Cargo. Each cell divides the Cargo time by the subrosa time for that pair.

| Host | Warm check | Warm build | Second worktree | Branch switch |
| --- | --- | --- | --- | --- |
| macOS Arm64 | 12.47× | 12.62× | 52.06× | 36.92× |
| Linux x64 | 8.10× | 7.58× | 120.34× | 49.13× |
| Linux Arm64 | 8.35× | 7.31× | 148.57× | 122.28× |
| Windows x64 | 1.87× | 1.82× | 13.70× | 14.23× |

## macOS Arm64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| check | ripgrep cold check, defaults | cargo | 1 | 5.504 / 3.680 | 17.460 / 18.050 | 586.9 / 470.7 | 117.8 / 130.7 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.167 / 0.013 | 0.151 / 0.013 | 16.7 / 0.2 | 1.4 / 0.5 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.295 / 0.163 | 0.276 / 0.156 | 73.8 / 65.5 | 8.5 / 9.8 |
| build | ripgrep cold build, defaults | cargo | 1 | 7.005 / 5.508 | 27.521 / 29.839 | 752.8 / 633.8 | 270.7 / 279.7 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.171 / 0.014 | 0.150 / 0.013 | 16.7 / 0.2 | 2.9 / 0.5 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 4.691 / 0.013 | 26.979 / 0.012 | 757.9 / 0.2 | 212.3 / 0.5 |
| build | ripgrep edit, build, defaults | cargo | 1 | 0.599 / 0.544 | 1.065 / 1.013 | 193.3 / 185.8 | 35.6 / 36.9 |
| edit | ripgrep body edit | cargo | 1 | 0.606 / 0.554 | 1.064 / 1.021 | 187.0 / 170.5 | 35.8 / 37.0 |
| edit | ripgrep signature edit | cargo | 1 | 0.859 / 0.839 | 1.558 / 1.580 | 178.9 / 167.7 | 51.7 / 52.5 |
| test | semver cold test, defaults | cargo | 1 | 7.830 / 7.654 | 31.250 / 33.824 | 933.2 / 692.0 | 216.8 / 244.7 |
| test | semver warm test, defaults | cargo | 1 | 0.468 / 0.044 | 0.943 / 0.036 | 227.1 / 6.1 | 4.5 / 0.5 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.432 / 0.248 | 0.930 / 0.895 | 214.9 / 185.5 | 5.5 / 3.2 |
| test | semver edit, test, defaults | cargo | 1 | 1.270 / 0.449 | 2.383 / 1.512 | 213.0 / 228.5 | 15.4 / 11.6 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 10.217 / 6.362 | 34.348 / 30.769 | 1028.8 / 842.6 | 631.2 / 356.4 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.175 / 0.015 | 0.162 / 0.015 | 19.5 / 0.2 | 0.0 / 0.5 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 0.795 / 0.337 | 0.807 / 0.365 | 191.1 / 96.5 | 26.3 / 10.4 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 6.828 / 5.478 | 27.159 / 29.977 | 779.5 / 669.1 | 259.9 / 283.4 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 4.693 / 0.090 | 26.778 / 0.089 | 754.8 / 7.3 | 214.1 / 2.0 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 0.588 / 0.540 | 1.054 / 1.164 | 166.9 / 179.4 | 35.7 / 36.8 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 0.624 / 0.544 | 1.077 / 1.009 | 193.4 / 185.0 | 35.9 / 37.0 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 0.594 / 0.016 | 1.044 / 0.015 | 159.4 / 0.2 | 42.6 / 0.5 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 0.595 / 0.016 | 1.036 / 0.016 | 162.9 / 0.2 | 35.7 / 0.5 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 4.681 / 0.013 | 26.709 / 0.013 | 727.3 / 0.2 | 214.3 / 0.5 |
| since | ripgrep prepare workspaces for affected build plans | cargo | 1 | 8.613 / 5.990 | 27.760 / 30.434 | 750.1 / 630.3 | 254.5 / 319.6 |
| since | ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 0.198 / 0.198 | 0.186 / 0.186 | 6.9 / 6.9 | 0.0 / 0.0 |
| coverage | semver cold coverage, defaults | cargo | 1 | 8.082 / 7.586 | 31.140 / 33.513 | 918.2 / 765.5 | 225.0 / 238.2 |
| coverage | semver warm coverage, defaults | cargo | 1 | 1.790 / 0.161 | 2.845 / 0.278 | 198.2 / 14.3 | 19.5 / 1.5 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 1.744 / 0.407 | 2.842 / 0.708 | 207.4 / 105.3 | 17.7 / 8.3 |
| lock | ripgrep lock | cargo | 1 | 0.807 / 0.638 | 0.307 / 0.174 | 37.6 / 22.7 | 3.7 / 4.2 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 5.543 / 5.379 | 26.249 / 28.694 | 700.7 / 757.0 | 248.9 / 277.4 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 0.610 / 0.584 | 1.071 / 1.040 | 175.3 / 169.2 | 35.6 / 37.3 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 4.851 / 4.962 | 22.717 / 24.813 | 500.3 / 506.5 | 215.7 / 246.4 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 0.623 / 0.596 | 1.073 / 1.058 | 199.9 / 161.0 | 35.9 / 37.5 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 2.071 / 2.059 | 5.336 / 5.633 | 247.5 / 246.7 | 85.3 / 91.0 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 1.834 / 1.843 | 4.022 / 4.196 | 281.0 / 271.9 | 69.4 / 73.3 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 1.824 / 1.805 | 4.609 / 4.793 | 272.9 / 248.3 | 70.2 / 78.9 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 0.625 / 0.607 | 1.271 / 1.270 | 162.8 / 189.5 | 37.5 / 39.8 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 1.754 / 1.682 | 3.848 / 3.886 | 248.0 / 252.9 | 63.2 / 65.1 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 0.611 / 0.590 | 1.084 / 1.051 | 193.4 / 166.1 | 35.7 / 37.5 |
| replay | ripgrep replay total | cargo | 1 | 20.346 / 20.106 | 71.280 / 76.433 | 700.7 / 757.0 | 897.3 / 984.0 |
| release | ripgrep cold build, release | cargo | 1 | 11.784 / 13.492 | 80.906 / 81.587 | 1031.6 / 947.9 | 197.1 / 238.7 |
| agents | ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 19.475 / 7.387 | 151.630 / 31.108 | 3515.3 / 704.4 | 1122.0 / 290.2 |
| agents | ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 7.360 / 7.387 | 30.095 / 31.108 | 671.0 / 704.4 | 279.2 / 290.2 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | --- | --- |
| ripgrep worktree workload, bytes | cargo | 408.8 / 337.4 | 416.2 / 299.7 |
| ripgrep worktree workload, bytes, physical extents | cargo | 408.8 / 337.4 | 388.1 / 188.9 |
| ripgrep worktree workload, bytes, physical bytes including home | cargo | 442.1 / 337.4 | 425.3 / 188.9 |

[Commands](raw/2026-12-10/macos/commands.jsonl) · [Paired samples](raw/2026-12-10/macos/lab.jsonl) · [Device counters](raw/2026-12-10/macos/host-io.jsonl) · [Host record](raw/2026-12-10/macos/host.json)

## Linux x64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| check | ripgrep cold check, defaults | cargo | 1 | 3.888 / 3.649 | 15.727 / 15.528 | 592.8 / 390.3 | 2.9 / 0.3 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.060 / 0.007 | 0.063 / 0.007 | 4.1 / 1.8 | 70.4 / 5.2 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.205 / 0.152 | 0.203 / 0.153 | 52.4 / 45.2 | 26.1 / 0.2 |
| build | ripgrep cold build, defaults | cargo | 1 | 6.987 / 6.653 | 27.052 / 27.619 | 632.8 / 470.5 | 2.9 / 0.3 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.060 / 0.008 | 0.061 / 0.008 | 4.3 / 1.7 | 2.1 / 0.5 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 6.789 / 0.009 | 26.646 / 0.009 | 577.4 / 1.9 | 225.8 / 0.0 |
| build | ripgrep edit, build, defaults | cargo | 1 | 0.434 / 0.426 | 0.591 / 0.571 | 133.5 / 128.0 | 11.7 / 0.6 |
| edit | ripgrep body edit | cargo | 1 | 0.452 / 0.453 | 0.634 / 0.616 | 127.3 / 140.4 | 48.2 / 0.6 |
| edit | ripgrep signature edit | cargo | 1 | 0.685 / 0.681 | 0.945 / 0.938 | 145.7 / 139.1 | 61.1 / 0.7 |
| test | semver cold test, defaults | cargo | 1 | 8.714 / 9.142 | 32.295 / 34.286 | 737.0 / 573.4 | 5.4 / 10.4 |
| test | semver warm test, defaults | cargo | 1 | 0.211 / 0.031 | 0.415 / 0.028 | 107.6 / 1.7 | 159.1 / 12.8 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.207 / 0.131 | 0.411 / 0.461 | 98.6 / 72.1 | 0.5 / 0.0 |
| test | semver edit, test, defaults | cargo | 1 | 0.357 / 0.449 | 0.940 / 1.301 | 125.2 / 186.1 | 0.6 / 0.7 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 11.207 / 7.243 | 33.093 / 26.882 | 576.8 / 650.5 | 200.2 / 21.6 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.091 / 0.008 | 0.077 / 0.007 | 10.3 / 0.8 | 52.5 / 6.9 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 0.783 / 0.359 | 0.752 / 0.364 | 173.3 / 79.4 | 35.2 / 4.4 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 6.927 / 6.782 | 26.947 / 27.594 | 616.1 / 483.3 | 2.9 / 0.3 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 6.379 / 0.053 | 26.275 / 0.045 | 659.4 / 4.1 | 232.9 / 0.1 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 0.409 / 0.438 | 0.565 / 0.645 | 135.4 / 125.7 | 2.1 / 0.5 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 0.407 / 0.383 | 0.557 / 0.521 | 134.1 / 136.4 | 60.0 / 0.6 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 0.413 / 0.018 | 0.569 / 0.017 | 130.3 / 1.6 | 46.3 / 0.0 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 0.445 / 0.009 | 0.591 / 0.009 | 138.8 / 1.8 | 62.0 / 0.0 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 6.539 / 0.009 | 26.439 / 0.010 | 575.2 / 1.8 | 0.0 / 0.0 |
| since | ripgrep prepare workspaces for affected build plans | cargo | 1 | 6.965 / 6.992 | 27.139 / 27.949 | 650.7 / 536.5 | 6.5 / 3.7 |
| since | ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 0.047 / 0.045 | 0.037 / 0.037 | 2.1 / 2.3 | 0.0 / 0.0 |
| coverage | semver cold coverage, defaults | cargo | 1 | 9.175 / 9.073 | 33.559 / 33.881 | 688.4 / 581.1 | 5.5 / 39.6 |
| coverage | semver warm coverage, defaults | cargo | 1 | 0.801 / 0.187 | 1.857 / 0.289 | 116.2 / 9.2 | 185.9 / 0.3 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 0.764 / 0.367 | 1.857 / 0.914 | 107.9 / 98.1 | 0.5 / 1.0 |
| lock | ripgrep lock | cargo | 1 | 0.381 / 0.207 | 0.185 / 0.106 | 29.8 / 17.8 | 0.8 / 0.0 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 6.541 / 6.527 | 25.778 / 26.427 | 642.6 / 531.8 | 2.6 / 0.5 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 0.456 / 0.461 | 0.595 / 0.602 | 137.2 / 127.0 | 25.1 / 0.6 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 6.110 / 6.019 | 22.427 / 23.205 | 472.2 / 454.3 | 2.0 / 0.9 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 0.483 / 0.471 | 0.655 / 0.633 | 140.8 / 122.6 | 159.0 / 0.7 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 2.514 / 2.523 | 6.151 / 6.249 | 204.6 / 187.5 | 0.1 / 66.4 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 2.282 / 2.280 | 4.841 / 4.921 | 206.4 / 203.1 | 0.0 / 122.9 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 2.233 / 2.189 | 5.362 / 5.420 | 206.3 / 194.8 | 0.1 / 1.1 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 0.442 / 0.461 | 0.772 / 0.800 | 132.3 / 132.1 | 0.0 / 0.9 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 2.086 / 2.152 | 4.482 / 4.598 | 205.2 / 195.7 | 0.0 / 114.4 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 0.453 / 0.466 | 0.612 / 0.608 | 137.6 / 128.3 | 0.1 / 0.9 |
| replay | ripgrep replay total | cargo | 1 | 23.600 / 23.549 | 71.675 / 73.464 | 642.6 / 531.8 | 189.0 / 309.4 |
| release | ripgrep cold build, release | cargo | 1 | 16.864 / 17.031 | 80.768 / 81.897 | 810.0 / 783.3 | 11.6 / 20.3 |
| agents | ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 27.695 / 6.640 | 159.184 / 26.887 | 2681.3 / 538.8 | 289.1 / 50.3 |
| agents | ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 6.712 / 6.640 | 27.569 / 26.887 | 532.1 / 538.8 | 0.3 / 50.3 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | --- | --- |
| ripgrep worktree workload, bytes | cargo | 375.3 / 336.1 | 382.0 / 347.5 |
| ripgrep worktree workload, bytes, physical bytes including home | cargo | 408.5 / 336.1 | 419.2 / 347.5 |

[Commands](raw/2026-12-10/linux-x64/commands.jsonl) · [Paired samples](raw/2026-12-10/linux-x64/lab.jsonl) · [Device counters](raw/2026-12-10/linux-x64/host-io.jsonl) · [Host record](raw/2026-12-10/linux-x64/host.json)

## Linux Arm64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| check | ripgrep cold check, defaults | cargo | 1 | 3.750 / 3.479 | 15.543 / 14.978 | 626.8 / 492.8 | 2.8 / 0.3 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.056 / 0.007 | 0.059 / 0.007 | 6.9 / 1.7 | 69.3 / 2.0 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.226 / 0.172 | 0.219 / 0.174 | 63.6 / 57.6 | 30.3 / 0.2 |
| build | ripgrep cold build, defaults | cargo | 1 | 7.512 / 6.537 | 27.042 / 26.250 | 651.0 / 527.6 | 2.9 / 0.3 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.056 / 0.008 | 0.058 / 0.007 | 8.2 / 1.7 | 2.0 / 0.6 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 7.033 / 0.009 | 26.854 / 0.009 | 671.3 / 1.8 | 219.5 / 0.0 |
| build | ripgrep edit, build, defaults | cargo | 1 | 1.077 / 0.453 | 1.120 / 0.583 | 334.4 / 151.4 | 0.6 / 0.6 |
| edit | ripgrep body edit | cargo | 1 | 1.101 / 0.473 | 1.160 / 0.613 | 339.4 / 156.9 | 48.4 / 0.7 |
| edit | ripgrep signature edit | cargo | 1 | 1.343 / 0.740 | 1.489 / 0.983 | 345.8 / 163.6 | 61.5 / 0.7 |
| test | semver cold test, defaults | cargo | 1 | 9.103 / 8.622 | 33.037 / 32.288 | 720.2 / 621.4 | 5.4 / 6.6 |
| test | semver warm test, defaults | cargo | 1 | 0.294 / 0.047 | 0.669 / 0.046 | 327.7 / 2.8 | 185.6 / 0.0 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.290 / 0.203 | 0.664 / 0.734 | 309.2 / 296.4 | 0.5 / 0.0 |
| test | semver edit, test, defaults | cargo | 1 | 0.566 / 0.466 | 1.680 / 1.346 | 452.6 / 249.3 | 0.6 / 0.7 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 10.611 / 6.708 | 31.752 / 24.585 | 645.2 / 757.0 | 200.6 / 21.8 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.080 / 0.008 | 0.066 / 0.007 | 10.3 / 1.6 | 36.5 / 11.1 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 0.798 / 0.347 | 0.722 / 0.351 | 185.0 / 89.8 | 42.2 / 4.2 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 7.427 / 6.466 | 26.879 / 26.115 | 633.8 / 546.5 | 3.2 / 0.3 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 7.073 / 0.048 | 26.538 / 0.046 | 671.6 / 3.6 | 260.0 / 0.1 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 1.088 / 0.499 | 1.139 / 0.705 | 335.7 / 153.6 | 2.2 / 0.5 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 1.122 / 0.459 | 1.160 / 0.588 | 334.0 / 151.6 | 60.3 / 0.6 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 1.108 / 0.014 | 1.161 / 0.014 | 333.8 / 1.8 | 46.4 / 0.0 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 1.114 / 0.009 | 1.170 / 0.009 | 336.5 / 1.8 | 48.5 / 0.0 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 7.064 / 0.009 | 26.643 / 0.009 | 661.9 / 1.8 | 57.4 / 0.0 |
| since | ripgrep prepare workspaces for affected build plans | cargo | 1 | 7.323 / 6.516 | 26.407 / 25.445 | 685.4 / 535.5 | 6.8 / 12.4 |
| since | ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 0.050 / 0.045 | 0.038 / 0.038 | 1.9 / 2.5 | 0.0 / 0.0 |
| coverage | semver cold coverage, defaults | cargo | 1 | 8.804 / 8.131 | 31.694 / 31.003 | 689.5 / 586.7 | 5.5 / 29.1 |
| coverage | semver warm coverage, defaults | cargo | 1 | 0.973 / 0.200 | 2.374 / 0.306 | 380.5 / 11.6 | 189.2 / 0.8 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 0.972 / 0.378 | 2.391 / 0.905 | 399.9 / 109.3 | 0.1 / 1.0 |
| lock | ripgrep lock | cargo | 1 | 0.388 / 0.201 | 0.158 / 0.094 | 29.8 / 17.1 | 0.8 / 0.0 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 7.224 / 6.329 | 25.649 / 25.300 | 693.7 / 525.5 | 7.9 / 0.4 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 1.111 / 0.486 | 1.160 / 0.614 | 338.4 / 154.5 | 0.0 / 0.6 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 6.736 / 6.096 | 22.208 / 21.766 | 506.5 / 520.5 | 1.9 / 0.9 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 1.126 / 0.502 | 1.181 / 0.639 | 344.3 / 161.3 | 157.9 / 0.7 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 3.344 / 2.766 | 6.735 / 6.350 | 402.3 / 217.9 | 0.1 / 153.7 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 3.046 / 2.476 | 5.341 / 4.926 | 400.8 / 218.9 | 66.8 / 0.8 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 2.957 / 2.322 | 5.869 / 5.392 | 403.2 / 217.8 | 70.1 / 0.9 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 1.075 / 0.483 | 1.309 / 0.817 | 339.0 / 156.9 | 0.0 / 0.9 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 2.870 / 2.326 | 5.066 / 4.674 | 394.2 / 217.5 | 126.2 / 0.9 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 1.085 / 0.487 | 1.134 / 0.615 | 339.5 / 154.8 | 60.6 / 0.9 |
| replay | ripgrep replay total | cargo | 1 | 30.576 / 24.273 | 75.650 / 71.092 | 693.7 / 525.5 | 491.7 / 160.6 |
| release | ripgrep cold build, release | cargo | 1 | 15.352 / 14.615 | 70.775 / 69.616 | 818.5 / 729.5 | 3.0 / 8.6 |
| agents | ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 25.741 / 6.543 | 147.436 / 26.408 | 3117.9 / 550.7 | 290.0 / 47.5 |
| agents | ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 6.405 / 6.543 | 26.172 / 26.408 | 532.8 / 550.7 | 0.4 / 47.5 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | --- | --- |
| ripgrep worktree workload, bytes | cargo | 376.3 / 337.5 | 382.5 / 349.2 |
| ripgrep worktree workload, bytes, physical bytes including home | cargo | 409.5 / 337.5 | 419.8 / 349.2 |

[Commands](raw/2026-12-10/linux-arm64/commands.jsonl) · [Paired samples](raw/2026-12-10/linux-arm64/lab.jsonl) · [Device counters](raw/2026-12-10/linux-arm64/host-io.jsonl) · [Host record](raw/2026-12-10/linux-arm64/host.json)

## Windows x64

The driver suppressed ripgrep's Cargo project flags on Windows. The Windows ripgrep rows record the observed commands.
The comparisons with matching compiler settings have a separate [results table](comparisons.md#daily-workflows-against-cargo).

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| check | ripgrep cold check, defaults | cargo | 1 | 5.561 / 5.331 | 27.516 / 28.719 | 1555.6 / 1353.9 | 176.3 / 237.6 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.123 / 0.066 | 0.156 / 0.094 | 13.1 / 7.1 | 1.0 / 0.2 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.319 / 0.275 | 0.312 / 0.312 | 156.6 / 151.0 | 8.7 / 10.0 |
| build | ripgrep cold build, defaults | cargo | 1 | 8.453 / 8.721 | 44.938 / 47.125 | 1677.6 / 1311.8 | 326.8 / 416.9 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.121 / 0.067 | 0.109 / 0.094 | 13.0 / 7.1 | 0.6 / 1.2 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 6.810 / 0.235 | 43.938 / 0.266 | 1803.3 / 7.3 | 249.4 / 1.2 |
| build | ripgrep edit, build, defaults | cargo | 1 | 1.145 / 1.145 | 1.703 / 1.672 | 285.7 / 199.7 | 55.9 / 59.7 |
| edit | ripgrep body edit | cargo | 1 | 1.161 / 1.176 | 1.656 / 1.641 | 290.9 / 205.7 | 28.2 / 61.9 |
| edit | ripgrep signature edit | cargo | 1 | 1.585 / 1.680 | 2.391 / 2.578 | 292.4 / 210.9 | 70.2 / 75.7 |
| test | semver cold test, defaults | cargo | 1 | 10.357 / 11.286 | 50.797 / 49.953 | 1817.4 / 1362.7 | 279.1 / 340.4 |
| test | semver warm test, defaults | cargo | 1 | 0.430 / 0.089 | 0.844 / 0.047 | 674.9 / 6.0 | 2.2 / 0.0 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.430 / 0.336 | 0.859 / 1.031 | 677.2 / 280.0 | 1.6 / 2.7 |
| test | semver edit, test, defaults | cargo | 1 | 1.035 / 0.581 | 2.891 / 2.141 | 699.9 / 296.3 | 35.2 / 16.4 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 12.282 / 20.069 | 49.844 / 49.484 | 2090.2 / 1834.8 | 480.6 / 660.1 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.195 / 0.069 | 0.172 / 0.062 | 14.6 / 7.1 | 0.0 / 1.2 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 1.016 / 0.561 | 1.031 / 0.859 | 268.4 / 183.6 | 25.1 / 13.7 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 10.362 / 8.947 | 45.000 / 47.547 | 1752.8 / 1518.9 | 333.6 / 418.8 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 9.082 / 0.663 | 44.422 / 0.406 | 1811.6 / 13.0 | 256.2 / 36.6 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 1.324 / 1.331 | 1.453 / 2.250 | 297.6 / 205.2 | 55.8 / 98.3 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 1.327 / 1.168 | 1.500 / 1.641 | 304.5 / 199.3 | 56.0 / 60.9 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 1.349 / 0.085 | 1.703 / 0.109 | 286.9 / 7.5 | 55.4 / 0.4 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 1.369 / 0.096 | 1.531 / 0.078 | 284.4 / 7.5 | 56.3 / 1.6 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 8.801 / 0.224 | 44.453 / 0.297 | 1907.7 / 7.2 | 250.9 / 0.5 |
| since | ripgrep prepare workspaces for affected build plans | cargo | 1 | 10.522 / 9.531 | 45.141 / 47.625 | 1958.8 / 1484.9 | 337.0 / 419.0 |
| since | ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 0.351 / 0.351 | 0.359 / 0.359 | 9.5 / 9.5 | 0.5 / 0.7 |
| coverage | semver cold coverage, defaults | cargo | 1 | 10.611 / 10.921 | 51.797 / 48.031 | 1836.1 / 1272.6 | 280.5 / 330.0 |
| coverage | semver warm coverage, defaults | cargo | 1 | 1.737 / 0.259 | 3.922 / 0.562 | 616.3 / 24.9 | 43.1 / 0.5 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 1.706 / 0.497 | 4.062 / 0.906 | 603.5 / 235.8 | 41.0 / 15.7 |
| lock | ripgrep lock | cargo | 1 | 0.693 / 0.316 | 0.281 / 0.203 | 34.4 / 22.6 | 5.1 / 3.4 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 8.014 / 8.407 | 44.016 / 44.828 | 1719.6 / 1348.7 | 310.9 / 384.4 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 0.120 / 1.266 | 0.125 / 1.578 | 13.0 / 206.0 | 0.9 / 60.2 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 7.020 / 7.616 | 34.859 / 37.344 | 1707.3 / 1274.0 | 260.2 / 344.1 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 1.172 / 1.279 | 1.781 / 1.688 | 291.1 / 211.0 | 36.1 / 62.9 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 3.309 / 3.429 | 7.359 / 7.938 | 440.6 / 432.7 | 113.2 / 119.4 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 3.012 / 3.114 | 5.672 / 6.203 | 309.3 / 293.2 | 94.4 / 102.1 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 2.960 / 3.025 | 6.781 / 7.109 | 375.2 / 373.3 | 99.4 / 105.7 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 0.307 / 1.285 | 0.406 / 1.953 | 130.9 / 206.2 | 3.1 / 64.1 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 2.820 / 2.882 | 5.828 / 6.016 | 307.9 / 296.1 | 86.4 / 93.2 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 0.122 / 1.243 | 0.109 / 1.703 | 13.0 / 204.7 | 0.3 / 61.8 |
| replay | ripgrep replay total | cargo | 1 | 28.857 / 33.547 | 106.938 / 116.359 | 1719.6 / 1348.7 | 1004.8 / 1397.9 |
| release | ripgrep cold build, release | cargo | 1 | 16.506 / 17.035 | 136.156 / 138.375 | 1770.9 / 1557.9 | 221.4 / 297.6 |
| agents | ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 26.072 / 9.366 | 251.875 / 49.859 | 7985.3 / 1557.6 | 913.2 / 336.1 |
| agents | ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 9.005 / 9.366 | 47.141 / 49.859 | 1382.8 / 1557.6 | 415.3 / 336.1 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | --- | --- |
| ripgrep worktree workload, bytes | cargo | 434.0 / 477.6 | 438.6 / 483.4 |
| ripgrep worktree workload, bytes, physical bytes including home | cargo | 487.3 / 477.6 | 494.9 / 483.4 |

[Commands](raw/2026-12-10/windows/commands.jsonl) · [Paired samples](raw/2026-12-10/windows/lab.jsonl) · [Device counters](raw/2026-12-10/windows/host-io.jsonl) · [Host record](raw/2026-12-10/windows/host.json)

## Additional macOS measurements

The earlier Cargo baselines covered ten third-party projects and three generated workspaces. Each record identifies the project revision, toolchain, and scenario.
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

The previous campaign covered ten upstream projects and three generated workspaces. Each project had its own scenarios.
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
