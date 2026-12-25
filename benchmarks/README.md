# Subrosa benchmarks

## Worktree study of December 20, 2026

The [worktree study](studies/2026-12-20/README.md) times the first diagnostic, a verified test, later edits and concurrent builds.
Subrosa kept its session advantage on Linux Arm64. The patch eliminated unchanged lock replacements in 30 tool updates.
The first edit still took longer than Cargo on Linux x64. The [Windows CPU study](studies/2026-12-20-windows-cpu/README.md) checks the effect of run order.

## Three-project study of December 17, 2026

We verified 180 of 192 planned pairs for Subrosa [`5c2eb32`](https://github.com/rebasedinc/subrosa/commit/5c2eb32818a056500e054433e73a16695352e792) and Cargo.
Each pair covers one workflow on one platform. Each tool ran once per verified pair.
We counted times within 10% of Cargo's elapsed time as ties.
We excluded 12 fresh locks because the tools selected different dependency graphs.

| Platform | Verified | All counters | Different graphs | Faster | Tie | Slower |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| macOS Arm64 | 45/48 | 16 | 3 | 25 | 17 | 3 |
| Linux x64 | 45/48 | 16 | 3 | 23 | 19 | 3 |
| Linux Arm64 | 45/48 | 18 | 3 | 23 | 18 | 4 |
| Windows x64 | 45/48 | 20 | 3 | 19 | 11 | 15 |
| **All** | 180/192 | 70 | 12 | 90 | 65 | 25 |

[Mac timings](studies/2026-12-17/README.md#macos-arm64) · [Study and inputs](studies/2026-12-17/README.md) · [Workflow comparisons](comparisons.md) · [Timings](studies/2026-12-17/timings.csv) · [Raw measurements](studies/2026-12-17/metrics.csv) · [Report data](raw/v0.3/report.json)

## Four-project study of December 16, 2026

The [original study](studies/2026-12-16/README.md) verified 250 of 304 planned pairs across four hosts.
It combines four driver revisions for one Subrosa commit. The [measurements](studies/2026-12-16/metrics.csv) identify the driver for each pair.

## Subrosa v0.2 candidate

The three hosts completed 52 of 54 commands at [`04f0ce2`](https://github.com/rebasedinc/subrosa/commit/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc).
Across 91 Cargo comparisons, Subrosa finished faster in 48 phases, tied in 41, and took longer in two.
Each phase ran once. Differences within 10% of Cargo count as ties.
[Windows exclusions](raw/v0.2/windows.md) explain the two missing commands.

[Report and chart](raw/v0.2/README.md) · [All phases](raw/v0.2/comparisons.md) · [Machine-readable report](raw/v0.2/report.json) · [Reproduce a workflow](https://github.com/rebasedinc/subrosa/blob/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc/benches/README.md)

## Subrosa v0.1 benchmarks

One tool pair ran for each completed phase on December 10, 2026. The measured executable came from the v0.1 release rehearsal.

[Wins, ties, and losses](comparisons.md) · [Raw measurements](raw/v0.1/measurements.jsonl) · [Run coverage](raw/v0.1/coverage.json) · [v0.1 report data](raw/v0.1/report.json) · [Archive sizes](release/README.md)

![Elapsed time for an unchanged ripgrep build on three platforms](workflows.svg)

Each cell gives the comparison tool first and Subrosa second. CPU time covers the process tree. Linux sampled resident memory and macOS sampled physical footprint.

The device counter includes writes to the host device during the command. Concurrent activity and delayed writes can affect it.

The ten-project cold suite builds each project in the development profile. The daily build workflow also includes a separate cold phase.

| Platform | Daily workflows | Cold projects | Timing pairs |
| --- | --- | --- | --- |
| macOS Arm64 | 12/12 | 4/10 | 47 |
| Linux x64 | 10/12 | 0/10 | 40 |
| Linux Arm64 | 1/12 | 0/10 | 4 |
| Windows x64 | 0/12 | 0/10 | 0 |

| Host | Hardware | Logical CPUs | Installed memory | Benchmark CPU allocation |
| --- | --- | --- | --- | --- |
| macOS Arm64 | Apple M1 Pro | 10 | 16 GiB | Host scheduler |
| Linux x64 | Intel Xeon 6975P-C | 8 | 16 GiB | CPUs 2 to 7 |
| Linux Arm64 | AWS Graviton4 | 8 | 16 GiB | CPUs 2 to 7 |
| Windows x64 | Intel Xeon, c8i.2xlarge | 8 | 16 GiB | No completed pair |

## macOS Arm64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| build | ripgrep cold build, defaults | cargo | 1 | 7.572931 / 6.409002 | 30.743094 / 32.243256 | 736.45 / 590.59 | 317.70 / 290.69 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.181288 / 0.014384 | 0.162236 / 0.014025 | 14.53 / 0.22 | 4.32 / 0.51 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 5.437618 / 0.016101 | 28.771591 / 0.016085 | 709.65 / 0.23 | 268.32 / 0.52 |
| build | ripgrep edit, build, defaults | cargo | 1 | 0.648140 / 0.613928 | 1.107776 / 0.989683 | 168.19 / 163.99 | 35.71 / 41.12 |
| cold-semver | semver cold build, dev | cargo | 1 | 1.257445 / 0.736401 | 1.010070 / 0.845944 | 105.74 / 65.74 | 10.45 / 7.46 |
| cold-ripgrep | ripgrep cold build, dev | cargo | 1 | 6.519139 / 5.905650 | 30.137603 / 31.644000 | 764.16 / 601.52 | 269.43 / 279.04 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 6.831743 / 6.091540 | 30.141493 / 31.333211 | 763.55 / 682.42 | 252.83 / 284.32 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 5.328200 / 0.108812 | 28.674175 / 0.108505 | 724.96 / 9.80 | 235.70 / 2.34 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 0.680775 / 0.681288 | 1.144046 / 1.157321 | 176.21 / 162.83 | 36.71 / 51.96 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 0.684969 / 0.584201 | 1.113035 / 1.069564 | 159.41 / 174.36 | 36.81 / 38.99 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 0.629960 / 0.016878 | 1.074024 / 0.016551 | 163.94 / 0.22 | 35.66 / 0.53 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 0.644350 / 0.019160 | 1.095133 / 0.018831 | 188.10 / 0.23 | 35.69 / 0.52 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 5.507210 / 0.013961 | 28.677770 / 0.013666 | 718.27 / 0.22 | 230.46 / 0.52 |
| check | ripgrep cold check, defaults | cargo | 1 | 5.000416 / 7.154811 | 19.100227 / 20.772584 | 679.71 / 541.48 | 304.72 / 850.24 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.169365 / 0.013564 | 0.150405 / 0.013391 | 15.30 / 0.23 | 1.66 / 0.49 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.299107 / 0.165657 | 0.283200 / 0.159093 | 64.95 / 59.03 | 8.46 / 10.54 |
| edit | ripgrep body edit | cargo | 1 | 0.677793 / 0.722975 | 1.129441 / 1.098172 | 169.16 / 157.82 | 35.77 / 41.22 |
| edit | ripgrep signature edit | cargo | 1 | 0.919016 / 0.922284 | 1.649335 / 1.664369 | 182.66 / 199.17 | 50.27 / 52.41 |
| test | semver cold test, defaults | cargo | 1 | 11.170139 / 8.818301 | 35.437303 / 36.796658 | 903.44 / 758.44 | 290.55 / 293.67 |
| test | semver warm test, defaults | cargo | 1 | 0.501673 / 0.052926 | 0.945878 / 0.043289 | 218.87 / 5.48 | 4.93 / 0.54 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.486305 / 0.278081 | 0.962727 / 0.981975 | 244.32 / 194.62 | 2.34 / 3.21 |
| test | semver edit, test, defaults | cargo | 1 | 1.334256 / 0.497481 | 2.434892 / 1.611840 | 249.32 / 245.37 | 19.43 / 11.82 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 16.356657 / 7.110956 | 39.422396 / 32.561438 | 1070.06 / 814.71 | 1538.22 / 359.30 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.271016 / 0.017869 | 0.203835 / 0.018016 | 21.80 / 0.22 | 2.41 / 0.50 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 0.843802 / 0.353401 | 0.860663 / 0.383642 | 190.83 / 96.49 | 25.55 / 10.85 |
| since | ripgrep prepare workspaces for affected build plans | cargo | 1 | 6.091960 / 6.428911 | 28.762013 / 31.499160 | 710.01 / 664.21 | 263.31 / 283.47 |
| since | ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 0.203069 / 0.203248 | 0.190516 / 0.191049 | 6.75 / 6.69 | 0.04 / 0.04 |
| coverage | semver cold coverage, defaults | cargo | 1 | 8.710608 / 8.782144 | 33.101037 / 36.624608 | 932.03 / 807.55 | 218.21 / 240.36 |
| coverage | semver warm coverage, defaults | cargo | 1 | 1.912961 / 0.179421 | 2.981685 / 0.301512 | 258.31 / 13.50 | 31.29 / 1.46 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 1.875805 / 0.436208 | 3.014460 / 0.756239 | 232.99 / 78.94 | 26.46 / 9.20 |
| lock | ripgrep lock | cargo | 1 | 0.907054 / 0.575482 | 0.373230 / 0.179041 | 41.30 / 22.36 | 3.60 / 2.56 |
| replay | ripgrep replay, checkpoint 1 | cargo | 1 | 6.198664 / 6.455645 | 28.855103 / 32.457284 | 716.10 / 691.57 | 245.17 / 286.36 |
| replay | ripgrep replay, checkpoint 2 | cargo | 1 | 0.696753 / 0.659031 | 1.161636 / 1.126103 | 195.52 / 169.99 | 36.17 / 37.23 |
| replay | ripgrep replay, checkpoint 3 | cargo | 1 | 5.994701 / 5.931377 | 25.274902 / 27.634419 | 486.04 / 467.24 | 227.56 / 244.52 |
| replay | ripgrep replay, checkpoint 4 | cargo | 1 | 0.716611 / 0.677707 | 1.141825 / 1.136962 | 200.77 / 170.47 | 35.95 / 37.59 |
| replay | ripgrep replay, checkpoint 5 | cargo | 1 | 2.365656 / 2.311492 | 5.819481 / 6.086657 | 247.89 / 277.27 | 84.44 / 91.02 |
| replay | ripgrep replay, checkpoint 6 | cargo | 1 | 2.035979 / 2.029254 | 4.317576 / 4.470168 | 256.03 / 245.60 | 68.76 / 73.59 |
| replay | ripgrep replay, checkpoint 7 | cargo | 1 | 1.971233 / 1.971355 | 4.853642 / 5.094997 | 275.17 / 261.53 | 79.18 / 75.50 |
| replay | ripgrep replay, checkpoint 8 | cargo | 1 | 0.678688 / 0.661861 | 1.319985 / 1.335418 | 171.11 / 179.71 | 37.49 / 39.84 |
| replay | ripgrep replay, checkpoint 9 | cargo | 1 | 2.258760 / 1.881253 | 4.398124 / 4.235636 | 260.58 / 278.47 | 70.97 / 66.62 |
| replay | ripgrep replay, checkpoint 10 | cargo | 1 | 0.712432 / 0.669243 | 1.179388 / 1.109421 | 181.53 / 159.96 | 35.91 / 45.24 |
| replay | ripgrep replay total | cargo | 1 | 23.629475 / 23.248218 | 78.321662 / 84.687065 | 716.10 / 691.57 | 921.61 / 997.51 |
| release | ripgrep cold build, release | cargo | 1 | 14.742279 / 16.734317 | 88.366896 / 87.193418 | 965.62 / 966.32 | 414.93 / 282.87 |
| agents | ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 25.221552 / 7.373930 | 168.712443 / 34.204715 | 3226.93 / 724.18 | 1377.36 / 319.37 |
| agents | ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 6.754861 / 7.373930 | 32.940392 / 34.204715 | 623.10 / 724.18 | 301.12 / 319.37 |
| cold-tokio | tokio cold build, dev | cargo | 1 | 7.001452 / 4.374220 | 20.844711 / 15.171528 | 629.63 / 520.68 | 241.68 / 130.84 |
| cold-image | image cold build, dev | cargo | 1 | 14.519435 / 13.605610 | 65.741465 / 70.014767 | 1093.23 / 903.55 | 709.04 / 511.23 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | --- | --- |
| ripgrep worktree workload, bytes | cargo | 408.8 / 337.3 | 416.7 / 299.7 |
| ripgrep worktree workload, bytes, physical extents | cargo | 408.8 / 337.3 | 388.6 / 188.9 |
| ripgrep worktree workload, bytes, physical bytes including home | cargo | 442.1 / 337.3 | 425.8 / 188.9 |

## Linux x64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| build | ripgrep cold build, defaults | cargo | 1 | 6.302472 / 6.004772 | 24.223990 / 24.247376 | 628.09 / 505.47 | 2.80 / 0.23 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.060136 / 0.006798 | 0.062614 / 0.006638 | 9.82 / 0.72 | 9.85 / 5.20 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 5.790660 / 0.008440 | 23.922239 / 0.008766 | 621.44 / 0.72 | 256.85 / 0.01 |
| build | ripgrep edit, build, defaults | cargo | 1 | 0.421651 / 0.392635 | 0.549515 / 0.532931 | 134.18 / 124.60 | 0.52 / 0.59 |
| worktree | ripgrep worktree 1 build | cargo | 1 | 6.323558 / 6.108484 | 24.362057 / 25.249204 | 634.51 / 476.23 | 82.38 / 118.88 |
| worktree | ripgrep worktree 2 build | cargo | 1 | 6.055570 / 0.054628 | 24.342729 / 0.042947 | 604.43 / 4.02 | 233.29 / 0.22 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 0.394110 / 0.417804 | 0.549348 / 0.617642 | 136.80 / 130.80 | 0.11 / 0.52 |
| worktree | ripgrep worktree 2, edit again | cargo | 1 | 0.392323 / 0.385965 | 0.540158 / 0.524720 | 135.24 / 136.33 | 59.76 / 0.59 |
| worktree | ripgrep worktree 2, undo | cargo | 1 | 0.393247 / 0.016569 | 0.540313 / 0.016677 | 136.56 / 0.71 | 46.26 / 0.26 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 0.405237 / 0.008630 | 0.568526 / 0.008781 | 124.75 / 0.72 | 48.04 / 0.04 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 1 | 6.042320 / 0.008558 | 23.979913 / 0.008832 | 630.83 / 0.71 | 197.28 / 0.23 |
| check | ripgrep cold check, defaults | cargo | 1 | 3.644686 / 3.299675 | 13.935201 / 13.987619 | 562.48 / 398.15 | 2.79 / 0.25 |
| check | ripgrep warm no-op check, defaults | cargo | 1 | 0.060474 / 0.008352 | 0.063149 / 0.006967 | 9.64 / 0.72 | 59.39 / 7.30 |
| check | ripgrep edit, check, defaults | cargo | 1 | 0.199397 / 0.155506 | 0.198016 / 0.147319 | 52.29 / 50.89 | 35.02 / 0.05 |
| edit | ripgrep body edit | cargo | 1 | 0.474428 / 0.409389 | 0.593418 / 0.559579 | 139.72 / 139.58 | 48.26 / 0.59 |
| edit | ripgrep signature edit | cargo | 1 | 0.613292 / 0.635103 | 0.861161 / 0.862113 | 144.95 / 140.04 | 61.25 / 0.69 |
| test | semver cold test, defaults | cargo | 1 | 8.692828 / 8.219542 | 30.125336 / 30.557225 | 648.33 / 600.51 | 47.86 / 234.32 |
| test | semver warm test, defaults | cargo | 1 | 0.242606 / 0.025546 | 0.410630 / 0.023919 | 98.97 / 0.72 | 151.62 / 0.50 |
| test | semver warm test with no reuse, defaults | cargo | 1 | 0.196759 / 0.125798 | 0.404844 / 0.442008 | 83.14 / 99.35 | 0.00 / 0.51 |
| test | semver edit, test, defaults | cargo | 1 | 0.352177 / 0.428121 | 0.960898 / 1.210627 | 107.14 / 179.61 | 0.12 / 0.70 |
| doc | ripgrep cold doc, defaults | cargo | 1 | 10.177765 / 6.893952 | 30.149130 / 23.860069 | 575.08 / 633.48 | 204.81 / 28.46 |
| doc | ripgrep warm doc, defaults | cargo | 1 | 0.063449 / 0.008989 | 0.066175 / 0.007252 | 9.86 / 0.72 | 19.25 / 8.86 |
| doc | ripgrep edit, doc, defaults | cargo | 1 | 0.734576 / 0.327853 | 0.672163 / 0.327522 | 186.54 / 79.84 | 105.29 / 3.88 |
| since | ripgrep prepare workspaces for affected build plans | cargo | 1 | 6.293897 / 6.430845 | 24.500876 / 25.055769 | 576.87 / 471.26 | 42.50 / 137.59 |
| since | ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 0.032346 / 0.040766 | 0.030481 / 0.030423 | 2.51 / 1.92 | 4.38 / 4.78 |
| coverage | semver cold coverage, defaults | cargo | 1 | 8.542266 / 8.268341 | 30.309264 / 30.543557 | 671.64 / 576.37 | 24.67 / 242.46 |
| coverage | semver warm coverage, defaults | cargo | 1 | 0.744868 / 0.166853 | 1.757421 / 0.243735 | 114.04 / 16.71 | 155.63 / 0.77 |
| coverage | semver edit, coverage, defaults | cargo | 1 | 0.714156 / 0.337892 | 1.700042 / 0.825699 | 121.02 / 107.48 | 0.11 / 0.96 |
| lock | ripgrep lock | cargo | 1 | 0.368080 / 0.218148 | 0.161421 / 0.092468 | 29.79 / 18.60 | 0.75 / 0.01 |
| replay | ripgrep replay, checkpoint 1 | cargo | 1 | 6.269615 / 6.043035 | 24.055214 / 24.455266 | 583.35 / 527.86 | 2.58 / 95.66 |
| replay | ripgrep replay, checkpoint 2 | cargo | 1 | 0.446186 / 0.430444 | 0.582569 / 0.571505 | 137.59 / 116.80 | 28.95 / 0.59 |
| replay | ripgrep replay, checkpoint 3 | cargo | 1 | 5.445545 / 5.551225 | 20.158836 / 20.170043 | 508.70 / 469.16 | 94.76 / 16.62 |
| replay | ripgrep replay, checkpoint 4 | cargo | 1 | 0.438543 / 0.451859 | 0.594229 / 0.589690 | 135.67 / 123.33 | 120.55 / 11.54 |
| replay | ripgrep replay, checkpoint 5 | cargo | 1 | 2.246446 / 2.337615 | 5.429556 / 5.630955 | 199.86 / 184.22 | 0.05 / 100.16 |
| replay | ripgrep replay, checkpoint 6 | cargo | 1 | 2.004705 / 2.043857 | 4.220450 / 4.308805 | 205.44 / 186.17 | 4.64 / 0.78 |
| replay | ripgrep replay, checkpoint 7 | cargo | 1 | 1.947062 / 2.000834 | 4.737104 / 4.835332 | 205.39 / 194.59 | 204.76 / 0.85 |
| replay | ripgrep replay, checkpoint 8 | cargo | 1 | 0.421040 / 0.432534 | 0.747365 / 0.761209 | 138.92 / 125.01 | 0.04 / 1.05 |
| replay | ripgrep replay, checkpoint 9 | cargo | 1 | 1.889375 / 1.856259 | 3.981558 / 3.974840 | 203.97 / 198.07 | 0.03 / 0.87 |
| replay | ripgrep replay, checkpoint 10 | cargo | 1 | 0.402236 / 0.419314 | 0.551398 / 0.558751 | 127.32 / 130.83 | 0.04 / 0.62 |
| replay | ripgrep replay total | cargo | 1 | 21.510754 / 21.566977 | 65.058279 / 65.856396 | 583.35 / 527.86 | 456.39 / 228.73 |

| Worktree disk use | Comparison tool | Logical size (MiB) | Allocated size (MiB) |
| --- | --- | --- | --- |
| ripgrep worktree workload, bytes | cargo | 375.5 / 336.2 | 382.2 / 347.6 |
| ripgrep worktree workload, bytes, physical bytes including home | cargo | 408.7 / 336.2 | 419.4 / 347.6 |

## Linux Arm64

| Workflow | Measurement | Comparison tool | Pairs | Wall (s) | CPU (s) | Peak memory (MiB) | Device writes (MiB) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| build | ripgrep cold build, defaults | cargo | 1 | 7.483663 / 6.480688 | 26.743534 / 26.210006 | 702.70 / 490.09 | 65.69 / 191.71 |
| build | ripgrep warm no-op build, defaults | cargo | 1 | 0.056737 / 0.008137 | 0.058934 / 0.007222 | 7.71 / 0.57 | 4.28 / 3.85 |
| build | ripgrep clean rebuild, defaults | cargo | 1 | 6.945742 / 0.008625 | 26.403138 / 0.009093 | 668.37 / 0.57 | 187.04 / 0.26 |
| build | ripgrep edit, build, defaults | cargo | 1 | 1.139430 / 0.495494 | 1.161747 / 0.629779 | 334.34 / 149.97 | 0.06 / 0.12 |

## Windows x64

The time limit expired during both ripgrep commands. Neither command produced a timing pair.
The earlier driver suppressed project flags in 24 Windows ripgrep measurements. The v0.1 flag check passed for both tools with different compilers.

## Earlier studies

The earlier campaigns measured development builds. [December 10 study](https://github.com/rebasedinc/subrosa/blob/11879e0b3a9fdd23a98dfd6499f42f088ec228d8/benchmarks/raw/2026-12-10/report.md) · [Additional comparisons](https://github.com/rebasedinc/subrosa/blob/11879e0b3a9fdd23a98dfd6499f42f088ec228d8/benchmarks/additional/README.md) · [Crate compatibility](compatibility/README.md) · [Dependency resolution](resolution/README.md) · [Bun migration](bun/README.md)
