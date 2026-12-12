## linux-c8i-2xlarge with driver [04f0ce2e76efcfd96709e2a202fbfe6ba9185adc](https://github.com/rebasedinc/subrosa/commit/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc)

Candidate binary (BLAKE3) `fa9bac914f9de8960b9abd3e9430c383490bb9abd6aba109d5e2f7b93870f265`

[Raw trials](<./linux-c8i-2xlarge/lab.jsonl>)

Each pair lists the comparison tool first and Subrosa second. A dash marks an unavailable or inapplicable value.

A tie means at most 10% of the comparison time in either direction. Targets use the exact times.

### equal work

| Measure | Against | Wall (s) | CPU (s) | Peak (MiB) | Wall change | Target |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep worktree 1 build | cargo | 5.434983 / 5.283305 | 22.545 / 23.067 | 643.82 / 573.62 | tie | 1× pass |
| ripgrep worktree 2 build | cargo | 5.277334 / 0.069436 | 22.585 / 0.044 | 677.90 / 34.84 | faster | 10× pass |
| ripgrep worktree 2, first edit in a new worktree | cargo | 0.396729 / 0.402777 | 0.538 / 0.598 | 191.21 / 204.36 | tie | 1× miss |
| ripgrep worktree 2, edit again | cargo | 0.374763 / 0.370838 | 0.537 / 0.520 | 190.73 / 185.93 | tie | 1× pass |
| ripgrep worktree 2, undo | cargo | 0.374503 / 0.015746 | 0.537 / 0.016 | 191.22 / 27.65 | faster | 1× pass |
| ripgrep worktree 1, branch switch to a built commit | cargo | 0.364719 / 0.008279 | 0.518 / 0.008 | 187.79 / 4.76 | faster | 10× pass |
| ripgrep worktree 1, build from an empty target/ | cargo | 5.457255 / 0.008337 | 22.746 / 0.009 | 675.08 / 4.52 | faster | — |
| ripgrep warm no-op build | cargo | 0.058588 / 0.007544 | 0.057 / 0.006 | 20.24 / 3.50 | faster | 10× miss |
| hd-lang build --locked -j 2, warm no-op | cargo | 2.285348 / 0.064406 | 0.346 / 0.053 | 134.45 / 19.35 | faster | 10× pass |
| hd-lang build --locked -j 2, leaf edit | cargo | 9.466932 / 10.052884 | 12.865 / 12.881 | 912.18 / 1024.74 | tie | 1× miss |
| hd-lang build --locked -j 2, deep edit | cargo | 12.053245 / 13.003264 | 13.509 / 13.757 | 1411.03 / 1440.89 | tie | 1× miss |
| ripgrep cold check, defaults | cargo | 2.896437 / 2.929053 | 12.948 / 13.126 | 596.79 / 441.02 | tie | 1× miss |
| ripgrep warm no-op check, defaults | cargo | 0.054972 / 0.015725 | 0.052 / 0.009 | 20.54 / 4.53 | faster | 10× miss |
| ripgrep edit, check, defaults | cargo | 0.183358 / 0.141004 | 0.190 / 0.144 | 74.07 / 70.78 | faster | 1× pass |
| semver cold test, test_version | cargo | 6.992408 / 6.803778 | 26.972 / 26.716 | 716.95 / 663.64 | tie | 1× pass |
| semver warm test, test_version | cargo | 0.064833 / 0.024343 | 0.059 / 0.013 | 20.67 / 7.47 | faster | 1× pass |
| semver warm test with no reuse, test_version | cargo | 0.064833 / 0.027979 | 0.059 / 0.034 | 20.67 / 13.77 | faster | 1× pass |
| semver edit, test, test_version | cargo | 0.218367 / 0.223572 | 0.320 / 0.309 | 62.99 / 58.95 | tie | 1× miss |
| ripgrep cold, 5 distinct worktrees per project | cargo (separate targets) | 21.876520 / 5.470828 | 128.742 / 23.160 | 2810.69 / 653.14 | faster | 1× pass |
| ripgrep cold doc, defaults | cargo | 10.030890 / 6.001478 | 27.543 / 21.985 | 817.79 / 785.65 | faster | 1× pass |
| ripgrep warm doc, defaults | cargo | 0.067125 / 0.016578 | 0.063 / 0.009 | 21.01 / 4.71 | faster | 1× pass |
| ripgrep cold build --workspace, release | cargo | 13.812349 / 13.896755 | 68.253 / 68.148 | 815.96 / 923.33 | tie | 1× miss |
| uv unchanged tests (uv-pep440, 63 cases) | sr `7aa0eb66e12e` | 0.342590 / 0.336668 | 0.331 / 0.328 | 165.92 / 165.32 | tie | — |
| uv verify saved tests (uv-pep440, 63 cases) | sr `7aa0eb66e12e` | 0.722738 / 0.722328 | 0.737 / 0.743 | 163.51 / 163.34 | tie | — |
| uv five worktrees, two builds, two checks, one test verification (uv-pep440, 63 cases) | sr `7aa0eb66e12e` | 0.625911 / 0.606222 | 1.286 / 1.158 | 219.25 / 193.23 | tie | — |
| semver cold build --workspace, dev | cargo | 0.276902 / 0.283851 | 0.486 / 0.402 | 54.24 / 52.59 | tie | 1× miss |
| image cold build --workspace, dev | cargo | 12.431382 / 12.439161 | 58.197 / 57.187 | 1021.62 / 944.70 | tie | 1× miss |
| serde_json cold build --workspace, dev | cargo | 1.394039 / 1.381916 | 3.227 / 3.237 | 191.41 / 190.12 | tie | 1× pass |
| tokio cold build --workspace, dev | cargo | 5.392133 / 3.387380 | 18.234 / 12.681 | 604.31 / 660.14 | faster | 1× pass |
| uv cold build -p uv, dev | cargo | 95.997689 / 94.790611 | 401.059 / 410.085 | 5647.40 / 4395.74 | tie | 1× pass |
| bevy cold build -p bevy, dev | cargo | 107.866456 / 109.663457 | 509.087 / 515.735 | 9740.73 / 7451.43 | tie | 1× miss |
| wasmtime cold build -p wasmtime-cli, dev | cargo | 87.826107 / 94.490433 | 350.640 / 348.208 | 5938.77 / 6054.70 | tie | 1× miss |
| zed cold build -p zed, dev | cargo | 419.825494 / 458.269806 | 1998.302 / 2006.565 | 13011.36 / 13020.07 | tie | 1× miss |
| iggy cold build -p server, dev | cargo | 88.222199 / 90.475877 | 342.742 / 342.109 | 5478.94 / 5162.31 | tie | 1× miss |

### observer control

| Measure | Against | Wall (s) | CPU (s) | Peak (MiB) | Wall change | Target |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep cold, one / five clients in one worktree | sr (one client) | 5.507200 / 5.432281 | 23.070 / 23.362 | 597.48 / 606.13 | control | — |
| ripgrep warm no-op, collector off / on | collector off | 0.006963 / 0.011559 | 0.007 (waited-children) / 0.005 (cgroup-cpu-stat) | — / 3.50 | control | — |
| ripgrep cold, one client, collector off / on | collector off | 5.406347 / 5.507200 | 22.904 (waited-children) / 23.070 (cgroup-cpu-stat) | — / 597.48 | control | — |
| ripgrep cold, five clients, collector off / on | collector off | 5.461841 / 5.432281 | 23.300 (waited-children) / 23.362 (cgroup-cpu-stat) | — / 606.13 | control | — |

### Retained files

| Workload | Against | Allocated (MiB) | Target |
| --- | --- | --- | --- |
| ripgrep 2 worktrees, excluding home | cargo | 382.20 / 384.79 | 2× miss |
| ripgrep 2 worktrees, including home | cargo | 454.34 / 384.79 | — |
| hd-lang build --locked -j 2, after both edits, including home | cargo | 2320.37 / 2508.63 | — |
| ripgrep check, dev, including home | cargo | 136.39 / 132.72 | — |
| semver test, dev, including home | cargo | 294.48 / 293.88 | — |
| ripgrep 5 worktrees, including home | cargo (separate targets) | 1030.05 / 377.31 | — |
| ripgrep doc, dev, including home | cargo | 330.21 / 529.14 | — |
| ripgrep build, release, including home | cargo | 191.12 / 182.38 | — |
| uv five worktrees after verification, including home | base | 353.00 / 353.14 | — |
| semver build, dev, including home | cargo | 186.75 / 175.95 | — |
| image build, dev, including home | cargo | 466.86 / 447.14 | — |
| serde_json build, dev, including home | cargo | 77.13 / 77.21 | — |
| tokio build, dev, including home | cargo | 337.28 / 231.21 | — |
| uv build, dev, including home | cargo | 5372.35 / 5037.89 | — |
| bevy build, dev, including home | cargo | 6712.41 / 6599.87 | — |
| wasmtime build, dev, including home | cargo | 5471.84 / 5261.05 | — |
| zed build, dev, including home | cargo | 26611.61 / 25839.92 | — |
| iggy build, dev, including home | cargo | 6490.87 / 5156.89 | — |

- CPU `cgroup-cpu-stat`
- CPU `waited-children`
- Comparison binary (BLAKE3) `7aa0eb66e12ecd39ecbde9f79ac22e48ea9ad940eef8407889d0d0ec4be482e9`
- Memory `cgroup-charged-kernel`
- cargo 1.100.1 (3acc79c0c 2026-11-05)
- cargo 1.102.0-nightly (39eba940b 2026-11-27)
- cargo 1.98.0 (797e8a9bc 2026-08-05)
- cargo 1.98.1 (797e8a9bc 2026-08-05)
- cargo 1.99.0 (5f94df478 2026-08-27)
- subrosa 0.1.0 (04f0ce2e76efcfd96709e2a202fbfe6ba9185adc)
- subrosa 0.1.0 (c2aeb142d5381054eb7516235b3125552165c550)

## linux-c8g-2xlarge with driver [04f0ce2e76efcfd96709e2a202fbfe6ba9185adc](https://github.com/rebasedinc/subrosa/commit/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc)

Candidate binary (BLAKE3) `d2d93904b17cecaec888f05936517600f882f4a0b3543dccfa8975a476091a31`

[Raw trials](<./linux-c8g-2xlarge/lab.jsonl>)

Each pair lists the comparison tool first and Subrosa second. A dash marks an unavailable or inapplicable value.

A tie means at most 10% of the comparison time in either direction. Targets use the exact times.

### equal work

| Measure | Against | Wall (s) | CPU (s) | Peak (MiB) | Wall change | Target |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep worktree 1 build | cargo | 7.406347 / 6.476988 | 27.965 / 27.510 | 700.32 / 590.79 | faster | 1× pass |
| ripgrep worktree 2 build | cargo | 7.397693 / 0.049012 | 28.035 / 0.051 | 722.59 / 33.95 | faster | 10× pass |
| ripgrep worktree 2, first edit in a new worktree | cargo | 1.162995 / 0.531996 | 1.215 / 0.747 | 392.51 / 224.96 | faster | 1× pass |
| ripgrep worktree 2, edit again | cargo | 1.139911 / 0.503188 | 1.202 / 0.643 | 388.88 / 207.54 | faster | 1× pass |
| ripgrep worktree 2, undo | cargo | 1.152061 / 0.014152 | 1.217 / 0.014 | 388.39 / 27.93 | faster | 1× pass |
| ripgrep worktree 1, branch switch to a built commit | cargo | 1.130346 / 0.009462 | 1.188 / 0.010 | 387.46 / 4.81 | faster | 10× pass |
| ripgrep worktree 1, build from an empty target/ | cargo | 7.353514 / 0.009209 | 27.879 / 0.010 | 729.99 / 4.50 | faster | — |
| ripgrep warm no-op build | cargo | 0.060228 / 0.005797 | 0.063 / 0.006 | 18.59 / 3.50 | faster | 10× pass |
| hd-lang build --locked -j 2, warm no-op | cargo | 0.640070 / 0.079434 | 0.384 / 0.066 | 140.67 / 19.11 | faster | 10× miss |
| hd-lang build --locked -j 2, leaf edit | cargo | 13.236294 / 12.110231 | 19.375 / 16.551 | 1733.74 / 1148.29 | tie | 1× pass |
| hd-lang build --locked -j 2, deep edit | cargo | 14.658950 / 14.303016 | 20.600 / 18.160 | 2170.97 / 1556.35 | tie | 1× pass |
| ripgrep cold check, defaults | cargo | 3.371572 / 3.323772 | 15.510 / 15.432 | 625.33 / 499.34 | tie | 1× pass |
| ripgrep warm no-op check, defaults | cargo | 0.064139 / 0.015091 | 0.060 / 0.011 | 18.47 / 4.39 | faster | 10× miss |
| ripgrep edit, check, defaults | cargo | 0.236322 / 0.196633 | 0.243 / 0.201 | 79.38 / 75.07 | faster | 1× pass |
| semver cold test, test_version | cargo | 8.600687 / 8.131212 | 32.350 / 31.874 | 743.48 / 718.45 | tie | 1× pass |
| semver warm test, test_version | cargo | 0.070121 / 0.026402 | 0.064 / 0.019 | 22.52 / 6.84 | faster | 1× pass |
| semver warm test with no reuse, test_version | cargo | 0.070121 / 0.037592 | 0.064 / 0.044 | 22.52 / 13.16 | faster | 1× pass |
| semver edit, test, test_version | cargo | 0.384642 / 0.291919 | 0.468 / 0.397 | 147.80 / 66.27 | faster | 1× pass |
| ripgrep cold, 5 distinct worktrees per project | cargo (separate targets) | 26.313901 / 6.709815 | 154.098 / 27.817 | 3269.16 / 650.40 | faster | 1× pass |
| ripgrep cold doc, defaults | cargo | 11.477180 / 6.843348 | 32.927 / 25.371 | 879.30 / 955.35 | faster | 1× pass |
| ripgrep warm doc, defaults | cargo | 0.070477 / 0.022218 | 0.069 / 0.011 | 18.74 / 5.08 | faster | 1× pass |
| ripgrep cold build --workspace, release | cargo | 15.129023 / 14.728246 | 73.180 / 72.826 | 824.83 / 857.45 | tie | 1× pass |
| uv unchanged tests (uv-pep440, 63 cases) | sr `8a3390e5cbe2` | 0.466135 / 0.454729 | 0.457 / 0.447 | 177.43 / 176.25 | tie | — |
| uv verify saved tests (uv-pep440, 63 cases) | sr `8a3390e5cbe2` | 0.998491 / 0.999540 | 1.027 / 1.024 | 174.76 / 174.50 | tie | — |
| uv five worktrees, two builds, two checks, one test verification (uv-pep440, 63 cases) | sr `8a3390e5cbe2` | 0.836336 / 0.818752 | 2.207 / 1.458 | 288.51 / 204.96 | tie | — |
| semver cold build --workspace, dev | cargo | 0.379975 / 0.352170 | 0.626 / 0.520 | 66.44 / 61.34 | tie | 1× pass |
| image cold build --workspace, dev | cargo | 13.977901 / 13.857762 | 65.710 / 64.809 | 1214.86 / 1049.22 | tie | 1× pass |
| serde_json cold build --workspace, dev | cargo | 1.824442 / 1.838588 | 4.038 / 3.999 | 215.11 / 219.30 | tie | 1× miss |
| tokio cold build --workspace, dev | cargo | 6.845361 / 4.056608 | 22.013 / 14.973 | 649.48 / 734.34 | faster | 1× pass |
| uv cold build -p uv, dev | cargo | 126.431937 / 111.189379 | 472.510 / 459.824 | 7322.57 / 5024.21 | faster | 1× pass |
| bevy cold build -p bevy, dev | cargo | 130.026108 / 130.044332 | 607.713 / 608.128 | 10043.75 / 6899.90 | tie | 1× miss |
| wasmtime cold build -p wasmtime-cli, dev | cargo | 117.418645 / 111.681074 | 414.787 / 404.084 | 6658.16 / 5700.43 | tie | 1× pass |
| zed cold build -p zed, dev | cargo | 434.871100 / 467.521259 | 2136.483 / 2162.791 | 13012.71 / 13689.55 | tie | 1× miss |
| iggy cold build -p server, dev | cargo | 114.923113 / 104.970453 | 426.009 / 405.483 | 7204.31 / 5103.00 | tie | 1× pass |

### observer control

| Measure | Against | Wall (s) | CPU (s) | Peak (MiB) | Wall change | Target |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep cold, one / five clients in one worktree | sr (one client) | 6.487164 / 6.603589 | 27.554 / 27.703 | 596.54 / 641.97 | control | — |
| ripgrep warm no-op, collector off / on | collector off | 0.007460 / 0.018479 | 0.008 (waited-children) / 0.006 (cgroup-cpu-stat) | — / 3.25 | control | — |
| ripgrep cold, one client, collector off / on | collector off | 6.648502 / 6.487164 | 27.225 (waited-children) / 27.554 (cgroup-cpu-stat) | — / 596.54 | control | — |
| ripgrep cold, five clients, collector off / on | collector off | 6.773671 / 6.603589 | 27.634 (waited-children) / 27.703 (cgroup-cpu-stat) | — / 641.97 | control | — |

### Retained files

| Workload | Against | Allocated (MiB) | Target |
| --- | --- | --- | --- |
| ripgrep 2 worktrees, excluding home | cargo | 382.75 / 386.55 | 2× miss |
| ripgrep 2 worktrees, including home | cargo | 454.88 / 386.55 | — |
| hd-lang build --locked -j 2, after both edits, including home | cargo | 2347.81 / 2552.40 | — |
| ripgrep check, dev, including home | cargo | 136.21 / 132.93 | — |
| semver test, dev, including home | cargo | 295.54 / 295.80 | — |
| ripgrep 5 worktrees, including home | cargo (separate targets) | 1031.43 / 378.29 | — |
| ripgrep doc, dev, including home | cargo | 327.97 / 525.03 | — |
| ripgrep build, release, including home | cargo | 193.03 / 185.05 | — |
| uv five worktrees after verification, including home | base | 355.67 / 354.75 | — |
| semver build, dev, including home | cargo | 186.82 / 176.04 | — |
| image build, dev, including home | cargo | 455.05 / 436.03 | — |
| serde_json build, dev, including home | cargo | 76.75 / 76.87 | — |
| tokio build, dev, including home | cargo | 338.14 / 231.79 | — |
| uv build, dev, including home | cargo | 5389.40 / 5065.16 | — |
| bevy build, dev, including home | cargo | 6747.74 / 6641.38 | — |
| wasmtime build, dev, including home | cargo | 5335.05 / 5133.23 | — |
| zed build, dev, including home | cargo | 26733.93 / 25961.37 | — |
| iggy build, dev, including home | cargo | 6463.96 / 5148.40 | — |

- CPU `cgroup-cpu-stat`
- CPU `waited-children`
- Comparison binary (BLAKE3) `8a3390e5cbe24f94f78ee1dcecbbc3312e72058f9d4f948e4cf236f001eadf17`
- Memory `cgroup-charged-kernel`
- cargo 1.100.1 (3acc79c0c 2026-11-05)
- cargo 1.102.0-nightly (39eba940b 2026-11-27)
- cargo 1.98.0 (797e8a9bc 2026-08-05)
- cargo 1.98.1 (797e8a9bc 2026-08-05)
- cargo 1.99.0 (5f94df478 2026-08-27)
- subrosa 0.1.0 (04f0ce2e76efcfd96709e2a202fbfe6ba9185adc)
- subrosa 0.1.0 (c2aeb142d5381054eb7516235b3125552165c550)

## windows-c8i-2xlarge with driver [04f0ce2e76efcfd96709e2a202fbfe6ba9185adc](https://github.com/rebasedinc/subrosa/commit/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc)

Candidate binary (BLAKE3) `658278f0bf0491c7deb5585e96479af73e57b5065783793d4100aeb055dfa137`

[Raw trials](<./windows-c8i-2xlarge/lab.jsonl>)

Each pair lists the comparison tool first and Subrosa second. A dash marks an unavailable or inapplicable value.

A tie means at most 10% of the comparison time in either direction. Targets use the exact times.

### equal work

| Measure | Against | Wall (s) | CPU (s) | Peak (MiB) | Wall change | Target |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep worktree 1 build | cargo | 12.469485 / 11.661589 | 49.312 / 49.547 | 1426.83 / 1139.41 | tie | 1× pass |
| ripgrep worktree 2 build | cargo | 12.245571 / 0.522675 | 49.188 / 0.203 | 1393.71 / 15.96 | faster | 10× pass |
| ripgrep worktree 2, first edit in a new worktree | cargo | 1.465027 / 1.436577 | 1.781 / 1.969 | 298.09 / 207.38 | tie | 1× pass |
| ripgrep worktree 2, edit again | cargo | 1.459461 / 1.203001 | 1.625 / 1.656 | 306.34 / 204.49 | faster | 1× pass |
| ripgrep worktree 2, undo | cargo | 1.442818 / 0.076603 | 1.844 / 0.094 | 309.02 / 7.89 | faster | 1× pass |
| ripgrep worktree 1, branch switch to a built commit | cargo | 1.430791 / 0.069281 | 1.672 / 0.078 | 304.79 / 7.92 | faster | 10× pass |
| ripgrep worktree 1, build from an empty target/ | cargo | 11.865555 / 0.185504 | 49.688 / 0.203 | 1369.77 / 7.54 | faster | — |
| ripgrep warm no-op build | cargo | 0.125741 / 0.051145 | 0.125 / 0.078 | 13.05 / 6.66 | faster | 10× miss |
| hd-lang build --locked -j 2 --features tokio/fs, warm no-op | cargo | 0.776319 / 0.472660 | 0.781 / 0.469 | 290.55 / 30.29 | faster | 10× miss |
| hd-lang build --locked -j 2 --features tokio/fs, leaf edit | cargo | 13.793484 / 14.958650 | 21.812 / 21.922 | 1134.04 / 1141.26 | tie | 1× miss |
| hd-lang build --locked -j 2 --features tokio/fs, deep edit | cargo | 16.209262 / 16.395810 | 23.938 / 24.891 | 1055.46 / 1071.72 | tie | 1× miss |
| ripgrep cold check, defaults | cargo | 6.359674 / 7.093089 | 30.766 / 31.016 | 1189.42 / 934.02 | slower | 1× miss |
| ripgrep warm no-op check, defaults | cargo | 0.126146 / 0.052741 | 0.109 / 0.078 | 12.83 / 7.91 | faster | 10× miss |
| ripgrep edit, check, defaults | cargo | 0.362211 / 0.311476 | 0.344 / 0.375 | 162.14 / 157.13 | faster | 1× pass |
| semver cold test, test_version | cargo | 11.510780 / 11.746552 | 47.906 / 49.391 | 1475.56 / 1260.41 | tie | 1× miss |
| semver warm test, test_version | cargo | 0.138342 / 0.046427 | 0.109 / 0.047 | 14.92 / 6.05 | faster | 1× pass |
| semver warm test with no reuse, test_version | cargo | 0.138342 / 0.088591 | 0.109 / 0.125 | 14.92 / 7.90 | faster | 1× pass |
| semver edit, test, test_version | cargo | 0.820772 / 0.989357 | 0.719 / 1.031 | 210.22 / 145.23 | slower | 1× miss |
| ripgrep cold, 5 distinct worktrees per project | cargo (separate targets) | 45.763112 / 12.604316 | 261.234 / 51.688 | 5837.73 / 1116.00 | faster | 1× pass |
| ripgrep cold doc, defaults | cargo | 42.235766 / 30.234031 | 48.844 / 50.484 | 1386.31 / 1107.12 | faster | 1× pass |
| ripgrep warm doc, defaults | cargo | 0.203638 / 0.055345 | 0.219 / 0.062 | 14.45 / 7.91 | faster | 1× pass |
| ripgrep cold build --workspace, release | cargo | 25.769821 / 26.093365 | 141.109 / 140.656 | 1507.58 / 1157.40 | tie | 1× miss |
| uv unchanged tests (uv-pep440, 63 cases) | sr `33b590aa3bd1` | 0.613216 / 0.602505 | 0.562 / 0.500 | 177.18 / 177.52 | tie | — |
| uv verify saved tests (uv-pep440, 63 cases) | sr `33b590aa3bd1` | 1.812017 / 1.837626 | 1.578 / 1.531 | 176.94 / 176.87 | tie | — |
| uv five worktrees, two builds, two checks, one test verification (uv-pep440, 63 cases) | sr `33b590aa3bd1` | 1.348736 / 1.297990 | 2.953 / 3.172 | 505.83 / 503.32 | tie | — |
| semver cold build --workspace, dev | cargo | 1.143560 / 1.064510 | 1.047 / 0.891 | 184.79 / 143.33 | tie | 1× pass |
| image cold build --workspace, dev | cargo | 19.921816 / 20.980889 | 98.547 / 98.875 | 1492.95 / 1325.21 | tie | 1× miss |
| serde_json cold build --workspace, dev | cargo | 2.771975 / 2.845741 | 5.344 / 5.219 | 609.70 / 493.03 | tie | 1× miss |
| tokio cold build --workspace, dev | cargo | 10.898651 / 6.024996 | 30.609 / 21.344 | 1088.58 / 1037.47 | faster | 1× pass |
| uv cold build -p uv, dev | cargo | 149.795299 / 156.621028 | 674.453 / 685.078 | 4296.79 / 3778.53 | tie | 1× miss |
| bevy cold build -p bevy, dev | cargo | 170.376029 / 176.859218 | 849.531 / 870.188 | 7051.99 / 7030.41 | tie | 1× miss |
| wasmtime cold build -p wasmtime-cli, dev | cargo | 134.445734 / 143.064954 | 586.391 / 583.250 | 3869.04 / 3784.89 | tie | 1× miss |

### observer control

| Measure | Against | Wall (s) | CPU (s) | Peak (MiB) | Wall change | Target |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep cold, one / five clients in one worktree | sr (one client) | 11.301148 / 11.632409 | 49.391 / 51.000 | 1189.16 / 1169.00 | control | — |
| ripgrep warm no-op, collector off / on | collector off | 0.060608 / 0.056066 | 0.094 (client-jobs) / 0.078 (job-accounting) | — / 6.82 | control | — |
| ripgrep cold, one client, collector off / on | collector off | 11.725575 / 11.301148 | 51.031 (client-jobs) / 49.391 (job-accounting) | — / 1189.16 | control | — |
| ripgrep cold, five clients, collector off / on | collector off | 11.620011 / 11.632409 | 50.750 (client-jobs) / 51.000 (job-accounting) | — / 1169.00 | control | — |

### Retained files

| Workload | Against | Allocated (MiB) | Target |
| --- | --- | --- | --- |
| ripgrep 2 worktrees, excluding home | cargo | 518.76 / 500.37 | 2× miss |
| ripgrep 2 worktrees, including home | cargo | 588.24 / 500.37 | — |
| hd-lang build --locked -j 2 --features tokio/fs, after both edits, including home | cargo | 2128.17 / 2666.86 | — |
| ripgrep check, dev, including home | cargo | 188.19 / 186.15 | — |
| semver test, dev, including home | cargo | 317.16 / 313.40 | — |
| ripgrep 5 worktrees, including home | cargo (separate targets) | 1368.74 / 497.42 | — |
| ripgrep doc, dev, including home | cargo | 307.72 / 430.97 | — |
| ripgrep build, release, including home | cargo | 221.12 / 218.89 | — |
| uv five worktrees after verification, including home | base | 475.11 / 474.88 | — |
| semver build, dev, including home | cargo | 184.79 / 172.97 | — |
| image build, dev, including home | cargo | 501.76 / 477.94 | — |
| serde_json build, dev, including home | cargo | 78.40 / 77.99 | — |
| tokio build, dev, including home | cargo | 339.17 / 230.97 | — |
| uv build, dev, including home | cargo | 5283.10 / 5242.05 | — |
| bevy build, dev, including home | cargo | 7304.15 / 7190.27 | — |
| wasmtime build, dev, including home | cargo | 6034.08 / 6025.46 | — |

- CPU `client-jobs`
- CPU `job-accounting`
- Comparison binary (BLAKE3) `33b590aa3bd10e5741f9987c77f662ba930a06e5422d03c2cdee3bf9c741c195`
- Memory `job-committed-kernel`
- cargo 1.100.1 (3acc79c0c 2026-11-05)
- cargo 1.102.0-nightly (39eba940b 2026-11-27)
- cargo 1.99.0 (5f94df478 2026-08-27)
- subrosa 0.1.0 (04f0ce2e76efcfd96709e2a202fbfe6ba9185adc)
- subrosa 0.1.0 (c2aeb142d5381054eb7516235b3125552165c550)
