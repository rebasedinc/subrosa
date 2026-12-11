# Repeated trials and supplemental measurements

This study used a development build. [v0.1 release benchmarks](../README.md)

The December 10 report includes native test scheduling, cold builds, and command coverage for `888d0934`. [December 10 measurements](../raw/2026-12-10/additional/README.md)

The follow-up uses project-pinned compilers and records the Windows comparison baseline. [Corrected measurements](../raw/2026-12-10/additional/follow-up.md)

The daily workflow tables report single paired observations. The tables below use the selected trial budget of each command.
Each cell gives the median for the comparison tool first and subrosa second. The raw samples contain each trial. Device-write totals cover the host during each measurement window.
The macOS mbx 1.31.0 timings cover check and build. The installation receipt identifies the official macOS Arm64 archive.
Its executable has SHA-256 `1796105abdb49ebb1fb8e3eaa98892f99c4310f4dd793ad53a7303f48f68868d`. The original timing records omit that digest. [Upstream release archive](https://github.com/jdx/mr-boxington/releases/download/v1.31.0/mbx-aarch64-apple-darwin.tar.gz)
The macOS repeats used Mitts 0.5.9. The [card protocol](../hero/README.md) uses Mitts 0.5.10 and mbx 1.32.0.
The coverage runs used cargo-llvm-cov 0.9.2 on macOS and 0.9.1 on the other hosts.


## First edits on Arm64 and warm builds on Windows

These controls used the native `3530ef3a` archives and ripgrep commit `e89fff89ac9af12e8d4ce9d5fd07beb408ca730f`.

On Linux Arm64, the first edit in a second worktree spent 2.005 s in rustc. The next edit there spent 0.454 s in rustc.
We copied the same incremental compiler state before each control. Each compiler produced an executable that reported `ripgrep 15.2.0`.
The table counts reused object files by inode within each copy. One control ran per row.

| Change to the compiler invocation | Compile time | Reused objects |
| --- | ---: | ---: |
| Original flags | 0.372 s | 255 of 256 |
| Changed library paths | 0.376 s | 255 of 256 |
| Changed build output remap | 1.641 s | 124 of 256 |
| Changed out_dir | 0.382 s | 255 of 256 |
| Changed manifest directory | 0.383 s | 255 of 256 |
| All changes | 1.639 s | 124 of 256 |

Changing the build-script output path in `--remap-path-prefix` reproduced the lost reuse.
This flag keeps generated source paths consistent in diagnostics and debug information. The release retains that behavior.

On Windows x64, twelve alternating warm `build --workspace --locked` runs gave the following results.
Both tools used the same compiler. Each had its own checkout and completed an initial build.

| Windows measurement | Cargo median | subrosa median |
| --- | ---: | ---: |
| Warm build | 125.80 ms | 47.52 ms |
| Executable startup with `--version` | 9.90 ms | 7.16 ms |

The warm subrosa trace showed no compiler or linker process. The December 7 daily suite measured one warm build at 156.22 ms for subrosa and 137.47 ms for Cargo.

Five more trials kept each tool's checkout and build outputs. Each fresh coordinator used its own `SUBROSA_ADMISSION` directory.
The coordinator distributes CPU and memory among subrosa commands on the host.

| Windows warm build | Cargo median | subrosa median |
| --- | ---: | ---: |
| Direct invocation | 137.04 ms | 48.27 ms |
| With resource measurement | 137.86 ms | 52.77 ms |
| Direct invocation with a fresh subrosa coordinator | — | 134.77 ms |

Starting a fresh coordinator added 86.49 ms to the subrosa median. Resource measurement added 4.50 ms.
The daily suite did not record the coordinator state for its timed pair.

[Per-run times, trace summary, and compiler controls](performance-controls.json)

## Affected packages after a change

The current benchmark compares the subrosa build plan with the workspace packages that stock Cargo recompiles after the same edit.
Both forms of the subrosa plan selected the expected packages on each platform with a completed measurement.
The preparation pair shows Cargo and subrosa. The warm pair shows the subrosa plan without and with explanations.
Each pair contains one observation. A dash marks an unavailable counter.

| Platform | Operation | Wall ms | CPU ms | Peak MiB | Device writes MiB |
| --- | --- | ---: | ---: | ---: | ---: |
| macOS Arm64 | Prepare both workspaces | 7082.1 / 6810.8 | 30933.7 / 30110.1 | 736.8 / 675.5 | 261.7 / 273.1 |
| macOS Arm64 | Warm plan | 204.0 / 200.3 | 191.9 / 188.1 | 6.4 / 6.5 | 0.0 / 0.0 |
| Linux x64 | Prepare both workspaces | 22352.4 / 16535.1 | 27294.8 / 25170.6 | 339.7 / 280.9 | 2668.0 / 2066.1 |
| Linux x64 | Warm plan | 42.6 / 75.9 | 28.9 / 29.2 | 2.4 / 1.8 | 5.2 / 9.5 |
| Linux Arm64 | Prepare both workspaces | 6110.7 / 5911.3 | 29810.1 / 29662.8 | 715.5 / 659.7 | — / — |
| Linux Arm64 | Warm plan | 46.9 / 47.4 | 39.7 / 39.6 | 12.9 / 12.9 | — / — |
| Windows x64 | Prepare both workspaces | 46675.4 / 61394.9 | 72562.5 / 79375.0 | 527.2 / 442.4 | 353.5 / 486.4 |
| Windows x64 | Warm plan | 647.9 / 867.0 | 656.2 / 828.1 | 10.4 / 10.3 | 4.9 / 2.4 |

Windows x64 used the verified `a93c438b` archive on a two-CPU GitHub runner. The dedicated Windows daily host had eight logical CPUs. Linux Arm64 used Ubuntu 26.04.1. The host records identify each memory counter, binary, and harness revision.
[Per-platform results](affected-packages.json)

## Repeated daily workflow coverage

A number gives the largest completed set of paired trials for the default comparison. Each timed trial used the measured candidate.
"Limit" marks a command that reached its deadline. "Failed" marks another command error. A dash means no completed or attempted set appears in these receipts.

| Workflow | macOS Arm64 | Linux x64 | Linux Arm64 | Windows x64 |
| --- | ---: | ---: | ---: | ---: |
| check | 5 | — | 5 | 5 |
| build | 5 | — | 5 | Limit |
| edit | 5 | — | 5 | Failed |
| test | 5 | — | 5 | Limit |
| doc | 5 | — | 5 | 5 |
| worktree | 5 | Limit | 5 | Limit |
| since | 5 | — | 5 | 5 |
| coverage | 5 | — | 5 | 5 |
| lock | 5 | — | 5 | 5 |
| replay | 3 | — | 5 | — |
| release | 5 | — | 5 | — |
| agents | 3 | 3 | 3 | 3 |

The [daily suite](../README.md) has a separate successful observation for every cell in this table.

## macOS Arm64

| Command | Exit code |
| --- | ---: |
| `cargo xtask lab build --runs 10 --against $SR_COPY ripgrep` | 0 |
| `cargo xtask lab observer --runs 5 ripgrep` | 0 |
| `cargo xtask lab agents --runs 3 --clients 1 ripgrep` | 0 |
| `cargo xtask lab agents --runs 3 --clients 5 ripgrep` | 0 |
| `cargo xtask lab check --runs 5 ripgrep` | 0 |
| `cargo xtask lab check --runs 5 --against $HOME/.cargo/bin/mbx ripgrep` | 0 |
| `cargo xtask lab check --runs 5 --against $HOME/.cargo/bin/mitts ripgrep` | 0 |
| `cargo xtask lab check --runs 5 --against $HOME/.local/opt/huacnlee-cargo/0.103.0-1/cargo ripgrep` | 0 |
| `cargo xtask lab check --runs 5 --against $HOME/.local/opt/blaze/0.20261127.1/blaze ripgrep` | 0 |
| `cargo xtask lab build --runs 5 ripgrep` | 0 |
| `cargo xtask lab build --runs 5 --against $HOME/.cargo/bin/mbx ripgrep` | 0 |
| `cargo xtask lab build --runs 10 --against $QUALIFIED_SR ripgrep` | 0 |
| `cargo xtask lab worktree --runs 5` | 0 |
| `cargo xtask lab test --runs 5 semver` | 0 |
| `cargo xtask lab doc --runs 5 ripgrep` | 0 |
| `cargo xtask lab lock --runs 5 ripgrep` | 0 |
| `cargo xtask lab since --runs 5 ripgrep` | 0 |
| `cargo xtask lab edit --runs 5` | 0 |
| `cargo xtask lab coverage --runs 5 semver` | 0 |
| `cargo xtask lab build --runs 5 --profile release ripgrep` | 0 |
| `cargo xtask lab replay --runs 3 ripgrep` | 0 |

The first macOS control used two builds with different binary digests. It cannot establish the noise floor.

A 20-second type check overlapped the supplementary five-trial coverage run. Its timings include that background work.

| Measurement | Comparison tool | Pairs | Wall seconds | CPU seconds | Peak MiB | Device writes (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ripgrep cold build, defaults | base | 10 | 5.951 / 6.239 | 29.737 / 29.843 | 680.1 / 656.1 | 257.2 / 262.8 |
| ripgrep warm no-op build, defaults | base | 10 | 0.014 / 0.014 | 0.014 / 0.015 | 0.2 / 0.2 | 0.5 / 0.5 |
| ripgrep clean rebuild, defaults | base | 10 | 0.016 / 0.015 | 0.015 / 0.015 | 0.2 / 0.2 | 0.5 / 0.7 |
| ripgrep edit, build, defaults | base | 10 | 0.532 / 0.531 | 1.015 / 1.020 | 176.4 / 164.4 | 37.2 / 36.8 |
| ripgrep cold build, optimized dependencies | base | 10 | 11.630 / 10.727 | 62.030 / 62.454 | 941.4 / 935.2 | 287.4 / 285.7 |
| ripgrep warm no-op build, optimized dependencies | base | 10 | 0.014 / 0.015 | 0.014 / 0.014 | 0.2 / 0.2 | 0.5 / 0.5 |
| ripgrep clean rebuild, optimized dependencies | base | 10 | 0.016 / 0.016 | 0.015 / 0.015 | 0.2 / 0.2 | 1.7 / 0.9 |
| ripgrep edit, build, optimized dependencies | base | 10 | 0.530 / 0.532 | 0.983 / 0.984 | 149.8 / 169.7 | 33.8 / 34.2 |
| ripgrep warm no-op, collector off / on | collector off | 5 | 0.011 / 0.011 | 0.011 / 0.011 | — / 0.2 | — / 0.0 |
| ripgrep cold, one client, collector off / on | collector off | 5 | 5.364 / 5.567 | 30.467 / 30.377 | — / 641.0 | — / 245.2 |
| ripgrep cold, five clients, collector off / on | collector off | 5 | 5.530 / 5.304 | 30.310 / 29.965 | — / 673.3 | — / 229.9 |
| ripgrep cold, 1 clients of each, with the output of another worktree | cargo (shared target) | 3 | 7.632 / 6.602 | 29.669 / 29.994 | 733.3 / 701.0 | 257.6 / 253.7 |
| ripgrep cold, 1 clients of each | cargo (separate targets) | 3 | 8.136 / 6.602 | 29.618 / 29.994 | 773.4 / 701.0 | 267.1 / 253.7 |
| ripgrep cold, 1 clients of each, against one client of subrosa | sr (one client) | 3 | 7.335 / 6.602 | 29.651 / 29.994 | 664.2 / 701.0 | 254.0 / 253.7 |
| ripgrep cold, 5 clients of each, with the output of another worktree | cargo (shared target) | 3 | 6.439 / 7.375 | 29.816 / 30.339 | 797.9 / 684.6 | 253.0 / 266.3 |
| ripgrep cold, 5 clients of each | cargo (separate targets) | 3 | 23.164 / 7.375 | 156.565 / 30.339 | 3247.9 / 684.6 | 1153.5 / 266.3 |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 3 | 7.403 / 7.375 | 29.677 / 30.339 | 646.5 / 684.6 | 263.4 / 266.3 |
| ripgrep cold check, defaults | cargo | 5 | 5.579 / 3.852 | 18.026 / 18.084 | 644.7 / 495.5 | 128.7 / 113.2 |
| ripgrep warm no-op check, defaults | cargo | 5 | 0.165 / 0.013 | 0.150 / 0.012 | 18.7 / 0.2 | 1.4 / 0.5 |
| ripgrep edit, check, defaults | cargo | 5 | 0.306 / 0.160 | 0.292 / 0.157 | 69.0 / 66.1 | 8.5 / 9.8 |
| ripgrep cold check, optimized dependencies | cargo | 5 | 9.912 / 7.112 | 30.768 / 24.125 | 624.2 / 510.9 | 135.3 / 130.2 |
| ripgrep warm no-op check, optimized dependencies | cargo | 5 | 0.167 / 0.013 | 0.151 / 0.013 | 17.4 / 0.2 | 1.3 / 0.5 |
| ripgrep edit, check, optimized dependencies | cargo | 5 | 0.308 / 0.163 | 0.295 / 0.159 | 65.2 / 65.8 | 8.5 / 9.9 |
| ripgrep cold check, defaults | mbx | 5 | 6.501 / 3.665 | 22.509 / 17.846 | 552.5 / 501.2 | 130.4 / 112.1 |
| ripgrep warm no-op check, defaults | mbx | 5 | 0.214 / 0.013 | 0.190 / 0.012 | 21.9 / 0.2 | 1.9 / 0.5 |
| ripgrep edit, check, defaults | mbx | 5 | 0.720 / 0.160 | 0.843 / 0.157 | 110.4 / 57.4 | 11.7 / 9.7 |
| ripgrep cold check, optimized dependencies | mbx | 5 | 9.932 / 8.089 | 33.808 / 23.691 | 589.5 / 496.7 | 155.0 / 138.5 |
| ripgrep warm no-op check, optimized dependencies | mbx | 5 | 0.229 / 0.012 | 0.188 / 0.012 | 23.4 / 0.2 | 2.0 / 0.5 |
| ripgrep edit, check, optimized dependencies | mbx | 5 | 0.703 / 0.155 | 0.794 / 0.151 | 109.8 / 55.2 | 12.1 / 9.8 |
| ripgrep cold check, defaults | mitts | 5 | 4.212 / 5.815 | 20.079 / 18.499 | 600.0 / 538.2 | 161.5 / 131.6 |
| ripgrep warm no-op check, defaults | mitts | 5 | 0.019 / 0.015 | 0.017 / 0.015 | 0.2 / 0.2 | 0.0 / 0.5 |
| ripgrep edit, check, defaults | mitts | 5 | 0.501 / 0.170 | 0.577 / 0.166 | 71.5 / 56.9 | 9.5 / 10.4 |
| ripgrep cold check, optimized dependencies | mitts | 5 | 9.562 / 8.967 | 31.953 / 25.177 | 564.1 / 532.8 | 154.1 / 138.5 |
| ripgrep warm no-op check, optimized dependencies | mitts | 5 | 0.025 / 0.016 | 0.023 / 0.016 | 0.2 / 0.2 | 0.0 / 0.5 |
| ripgrep edit, check, optimized dependencies | mitts | 5 | 0.519 / 0.177 | 0.598 / 0.171 | 85.8 / 55.9 | 9.4 / 10.5 |
| ripgrep cold check, defaults | cargo-fork | 5 | 5.072 / 3.806 | 25.109 / 18.579 | 778.5 / 509.3 | 201.3 / 117.7 |
| ripgrep warm no-op check, defaults | cargo-fork | 5 | 0.233 / 0.013 | 0.202 / 0.013 | 16.5 / 0.2 | 0.5 / 0.5 |
| ripgrep edit, check, defaults | cargo-fork | 5 | 0.383 / 0.169 | 0.350 / 0.166 | 73.8 / 58.0 | 8.5 / 9.9 |
| ripgrep cold check, optimized dependencies | cargo-fork | 5 | 13.591 / 7.429 | 60.794 / 25.316 | 1030.8 / 557.0 | 205.6 / 139.7 |
| ripgrep warm no-op check, optimized dependencies | cargo-fork | 5 | 0.238 / 0.013 | 0.202 / 0.013 | 17.5 / 0.2 | 1.1 / 0.5 |
| ripgrep edit, check, optimized dependencies | cargo-fork | 5 | 0.388 / 0.170 | 0.352 / 0.165 | 71.0 / 58.1 | 8.5 / 10.4 |
| ripgrep cold check, defaults | blaze | 5 | 49.726 / 4.153 | 119.981 / 16.833 | 3820.2 / 542.7 | 637.2 / 330.3 |
| ripgrep warm no-op check, defaults | blaze | 5 | 0.072 / 0.015 | 0.085 / 0.016 | 18.2 / 0.2 | 3.2 / 0.5 |
| ripgrep edit, check, defaults | blaze | 5 | 0.022 / 0.173 | 0.026 / 0.156 | 0.2 / 53.9 | 0.4 / 10.0 |
| ripgrep cold build, defaults | cargo | 5 | 7.309 / 5.514 | 28.523 / 28.637 | 749.0 / 658.2 | 261.3 / 252.9 |
| ripgrep warm no-op build, defaults | cargo | 5 | 0.169 / 0.013 | 0.153 / 0.013 | 16.9 / 0.2 | 2.4 / 0.5 |
| ripgrep clean rebuild, defaults | cargo | 5 | 4.902 / 0.012 | 28.183 / 0.012 | 729.7 / 0.2 | 211.2 / 0.5 |
| ripgrep clean rebuild with a warm cache, defaults | cargo+sccache | 5 | 2.797 / 0.012 | — / 0.012 | — / 0.2 | 184.6 / 0.5 |
| ripgrep edit, build, defaults | cargo | 5 | 0.635 / 0.514 | 1.108 / 1.008 | 170.3 / 185.8 | 36.0 / 37.0 |
| ripgrep cold build, optimized dependencies | cargo | 5 | 12.849 / 9.335 | 64.188 / 57.901 | 1035.6 / 966.3 | 275.5 / 282.0 |
| ripgrep warm no-op build, optimized dependencies | cargo | 5 | 0.173 / 0.012 | 0.155 / 0.012 | 14.9 / 0.2 | 2.6 / 0.5 |
| ripgrep clean rebuild, optimized dependencies | cargo | 5 | 9.930 / 0.012 | 63.392 / 0.011 | 983.7 / 0.2 | 239.1 / 0.5 |
| ripgrep clean rebuild with a warm cache, optimized dependencies | cargo+sccache | 5 | 2.785 / 0.012 | — / 0.011 | — / 0.2 | 204.0 / 0.5 |
| ripgrep edit, build, optimized dependencies | cargo | 5 | 0.607 / 0.598 | 1.056 / 0.976 | 155.3 / 152.7 | 34.6 / 33.8 |
| ripgrep cold build, defaults | mbx | 5 | 5.834 / 5.256 | 30.146 / 28.113 | 760.1 / 660.4 | 225.5 / 254.4 |
| ripgrep warm no-op build, defaults | mbx | 5 | 0.215 / 0.013 | 0.186 / 0.012 | 23.0 / 0.2 | 2.5 / 0.5 |
| ripgrep clean rebuild, defaults | mbx | 5 | 0.211 / 0.012 | 0.182 / 0.012 | 21.8 / 0.2 | 1.8 / 0.5 |
| ripgrep edit, build, defaults | mbx | 5 | 1.634 / 0.501 | 3.172 / 0.994 | 285.8 / 170.3 | 51.4 / 37.9 |
| ripgrep cold build, optimized dependencies | mbx | 5 | 11.900 / 9.442 | 65.341 / 57.173 | 1091.4 / 974.2 | 243.5 / 278.7 |
| ripgrep warm no-op build, optimized dependencies | mbx | 5 | 0.220 / 0.012 | 0.188 / 0.012 | 22.0 / 0.2 | 3.1 / 0.5 |
| ripgrep clean rebuild, optimized dependencies | mbx | 5 | 0.207 / 0.012 | 0.180 / 0.012 | 21.8 / 0.2 | 1.6 / 0.5 |
| ripgrep edit, build, optimized dependencies | mbx | 5 | 1.626 / 0.488 | 3.158 / 0.964 | 270.8 / 147.4 | 48.1 / 33.7 |
| ripgrep cold build, defaults | base | 10 | 6.131 / 6.138 | 27.618 / 27.550 | 683.2 / 650.1 | 254.8 / 254.7 |
| ripgrep warm no-op build, defaults | base | 10 | 0.013 / 0.013 | 0.013 / 0.013 | 0.2 / 0.2 | 0.5 / 0.5 |
| ripgrep clean rebuild, defaults | base | 10 | 0.013 / 0.013 | 0.013 / 0.013 | 0.2 / 0.2 | 0.8 / 0.8 |
| ripgrep edit, build, defaults | base | 10 | 0.490 / 0.491 | 0.972 / 0.977 | 152.9 / 155.3 | 36.9 / 37.8 |
| ripgrep cold build, optimized dependencies | base | 10 | 9.113 / 10.805 | 56.897 / 57.001 | 971.8 / 970.3 | 280.1 / 276.7 |
| ripgrep warm no-op build, optimized dependencies | base | 10 | 0.013 / 0.013 | 0.012 / 0.012 | 0.2 / 0.2 | 0.5 / 0.5 |
| ripgrep clean rebuild, optimized dependencies | base | 10 | 0.013 / 0.013 | 0.013 / 0.013 | 0.2 / 0.2 | 1.6 / 1.6 |
| ripgrep edit, build, optimized dependencies | base | 10 | 0.484 / 0.483 | 0.955 / 0.952 | 148.0 / 150.3 | 35.1 / 33.8 |
| ripgrep worktree 1 build | cargo | 5 | 7.332 / 6.964 | 27.698 / 27.595 | 744.9 / 672.5 | 263.6 / — |
| ripgrep worktree 1 build | cargo+sccache | 5 | 8.154 / 6.964 | — / 27.595 | — / 672.5 | 271.2 / — |
| ripgrep worktree 2 build | cargo | 5 | 4.697 / 0.081 | 26.952 / 0.083 | 733.8 / 8.0 | 210.6 / — |
| ripgrep worktree 2 build | cargo+sccache | 5 | 3.553 / 0.081 | — / 0.083 | — / 8.0 | 191.8 / — |
| ripgrep worktree 3 build | cargo | 5 | 4.669 / 0.081 | 27.122 / 0.083 | 735.8 / 7.9 | 214.8 / — |
| ripgrep worktree 3 build | cargo+sccache | 5 | 3.576 / 0.081 | — / 0.083 | — / 7.9 | 191.1 / — |
| ripgrep worktree 4 build | cargo | 5 | 4.662 / 0.084 | 26.955 / 0.085 | 725.6 / 7.9 | 213.1 / — |
| ripgrep worktree 4 build | cargo+sccache | 5 | 3.593 / 0.084 | — / 0.085 | — / 7.9 | 191.6 / — |
| ripgrep worktree 5 build | cargo | 5 | 4.701 / 0.082 | 27.016 / 0.083 | 740.4 / 7.8 | 212.1 / — |
| ripgrep worktree 5 build | cargo+sccache | 5 | 3.577 / 0.082 | — / 0.083 | — / 7.8 | 192.3 / — |
| ripgrep worktree 2, first edit in a new worktree | cargo | 5 | 0.606 / 1.310 | 1.090 / 2.900 | 188.1 / 241.0 | 35.9 / — |
| ripgrep worktree 2, first edit in a new worktree | cargo+sccache | 5 | 0.664 / 1.310 | — / 2.900 | — / 241.0 | 35.9 / — |
| ripgrep worktree 2, edit again | cargo | 5 | 0.607 / 0.493 | 1.085 / 0.972 | 191.4 / 159.7 | 37.5 / — |
| ripgrep worktree 2, edit again | cargo+sccache | 5 | 0.664 / 0.493 | — / 0.972 | — / 159.7 | 35.9 / — |
| ripgrep worktree 2, undo | cargo | 5 | 0.601 / 0.014 | 1.059 / 0.014 | 184.0 / 0.2 | 35.9 / — |
| ripgrep worktree 2, undo | cargo+sccache | 5 | 0.663 / 0.014 | — / 0.014 | — / 0.2 | 35.8 / — |
| ripgrep worktree 1, branch switch to a built commit | cargo | 5 | 0.610 / 0.015 | 1.097 / 0.015 | 174.1 / 0.2 | 35.8 / — |
| ripgrep worktree 1, branch switch to a built commit | cargo+sccache | 5 | 0.673 / 0.015 | — / 0.015 | — / 0.2 | 36.0 / — |
| ripgrep worktree 1, build from an empty target/ | cargo | 5 | 4.701 / 0.012 | 27.021 / 0.011 | 717.5 / 0.2 | 213.6 / — |
| ripgrep worktree 1, build from an empty target/ | cargo+sccache | 5 | 2.679 / 0.012 | — / 0.011 | — / 0.2 | 189.9 / — |
| semver cold test, defaults | cargo | 5 | 9.695 / 7.226 | 31.993 / 32.072 | 961.8 / 775.7 | 224.9 / — |
| semver warm test, defaults | cargo | 5 | 0.448 / 0.039 | 0.949 / 0.034 | 215.3 / 5.6 | 5.0 / 0.5 |
| semver warm test with no reuse, defaults | cargo | 5 | 0.452 / 0.251 | 0.936 / 0.936 | 209.0 / 196.0 | 2.3 / 2.8 |
| semver cold test, defaults | cargo-nextest | 5 | 7.944 / 7.226 | 32.550 / 32.072 | 929.8 / 775.7 | 217.6 / — |
| semver warm test, defaults | cargo-nextest | 5 | 0.821 / 0.037 | 1.631 / 0.030 | 194.1 / 5.5 | 2.3 / 0.6 |
| semver warm test with no reuse, defaults | cargo-nextest | 5 | 0.821 / 0.243 | 1.642 / 0.944 | 211.0 / 202.6 | 2.3 / 2.8 |
| semver edit, test, defaults | cargo | 5 | 1.290 / 0.432 | 2.355 / 1.545 | 248.6 / 203.0 | 15.4 / 12.1 |
| semver cold test, optimized dependencies | cargo | 5 | 16.121 / 9.117 | 95.297 / 55.000 | 1286.0 / 1011.0 | 232.2 / — |
| semver warm test, optimized dependencies | cargo | 5 | 0.453 / 0.039 | 0.933 / 0.033 | 217.8 / 5.6 | 3.6 / 0.5 |
| semver warm test with no reuse, optimized dependencies | cargo | 5 | 0.447 / 0.246 | 0.937 / 0.947 | 211.5 / 188.9 | 2.3 / 2.9 |
| semver cold test, optimized dependencies | cargo-nextest | 5 | 14.973 / 9.117 | 95.781 / 55.000 | 1245.5 / 1011.0 | 236.7 / — |
| semver warm test, optimized dependencies | cargo-nextest | 5 | 0.822 / 0.037 | 1.636 / 0.031 | 213.1 / 5.5 | 2.3 / 0.6 |
| semver warm test with no reuse, optimized dependencies | cargo-nextest | 5 | 0.834 / 0.245 | 1.643 / 0.954 | 242.6 / 195.9 | 2.3 / 2.8 |
| semver edit, test, optimized dependencies | cargo | 5 | 1.285 / 0.427 | 2.344 / 1.544 | 227.4 / 206.2 | 15.5 / 11.6 |
| ripgrep cold doc, defaults | cargo | 5 | 11.698 / 7.838 | 34.878 / 29.804 | 1033.5 / 782.3 | 597.6 / 328.2 |
| ripgrep warm doc, defaults | cargo | 5 | 0.175 / 0.013 | 0.162 / 0.013 | 21.9 / 0.2 | 0.0 / 0.5 |
| ripgrep edit, doc, defaults | cargo | 5 | 0.792 / 0.792 | 0.813 / 0.816 | 183.6 / 117.4 | 22.1 / 28.5 |
| ripgrep lock | cargo | 5 | 0.499 / 0.411 | 0.176 / 0.151 | 38.9 / 21.6 | 3.6 / 2.4 |
| ripgrep prepare affected build plans | cargo-rail | 1 | 8.496 / 7.066 | 28.794 / 27.950 | 698.5 / 659.4 | 294.0 / 272.1 |
| ripgrep warm --since affected build packages | cargo-rail | 5 | 0.276 / 0.191 | 0.255 / 0.181 | 11.1 / 6.2 | 0.1 / 0.0 |
| ripgrep body edit | cargo | 5 | 0.617 / 0.505 | 1.103 / 1.004 | 165.2 / 190.1 | 35.9 / 37.0 |
| ripgrep signature edit | cargo | 5 | 0.874 / 0.770 | 1.578 / 1.489 | 178.2 / 163.9 | 50.3 / 51.4 |
| semver cold coverage, defaults | cargo | 5 | 8.866 / 8.705 | 31.879 / 31.204 | 922.0 / 752.0 | 234.1 / 204.7 |
| semver warm coverage, defaults | cargo | 5 | 1.782 / 0.123 | 2.900 / 0.339 | 210.3 / 15.6 | 21.4 / 1.0 |
| semver edit, coverage, defaults | cargo | 5 | 1.758 / 0.332 | 2.873 / 0.742 | 225.4 / 80.3 | 18.1 / 8.4 |
| ripgrep cold build, release | cargo | 5 | 16.549 / 13.011 | 80.298 / 79.272 | 1006.5 / 953.7 | 207.0 / 209.1 |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 3 | 7.266 / 6.900 | 26.933 / 26.841 | 689.8 / 653.5 | 248.4 / 247.7 |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 3 | 0.616 / 1.259 | 1.087 / 2.884 | 168.3 / 252.4 | 35.7 / 49.1 |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 3 | 6.127 / 4.771 | 22.793 / 22.888 | 488.4 / 482.3 | 224.6 / 222.4 |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 3 | 0.629 / 1.243 | 1.106 / 2.875 | 167.8 / 244.7 | 36.1 / 49.2 |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 3 | 2.082 / 2.027 | 5.373 / 5.485 | 267.4 / 249.8 | 85.8 / 88.6 |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 3 | 1.861 / 1.804 | 4.068 / 4.123 | 255.5 / 257.6 | 69.5 / 71.7 |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 3 | 1.871 / 1.760 | 4.732 / 4.724 | 255.3 / 252.3 | 70.5 / 73.9 |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 3 | 0.630 / 1.272 | 1.297 / 3.114 | 182.6 / 249.5 | 37.6 / 51.5 |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 3 | 1.777 / 1.699 | 3.931 / 3.908 | 282.6 / 271.1 | 63.5 / 64.1 |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 3 | 0.623 / 1.254 | 1.099 / 2.892 | 161.9 / 252.5 | 35.9 / 49.2 |
| ripgrep replay total | cargo | 3 | 23.735 / 23.906 | 72.167 / 79.698 | 689.8 / 653.5 | 911.0 / 973.3 |

[commands.jsonl](macos/commands.jsonl) · [host-io.jsonl](macos/host-io.jsonl) · [host.json](macos/host.json) · [lab.jsonl](macos/lab.jsonl)

## Linux Arm64

| Command | Exit code |
| --- | ---: |
| `cargo xtask bench micro` | 0 |
| `cargo xtask lab agents --runs 3 --clients 5 ripgrep` | 0 |
| `cargo xtask lab disk --worktrees 2` | 0 |
| `cargo xtask bench cargo --project semver` | 0 |
| `cargo xtask bench cargo --project image` | 0 |
| `cargo xtask bench cargo --project serde_json` | 0 |
| `cargo xtask bench cargo --project ripgrep` | 0 |
| `cargo xtask bench cargo --project tokio` | 0 |
| `cargo xtask bench cargo --project bevy` | 0 |
| `cargo xtask bench cargo --project wasmtime` | 0 |
| `cargo xtask bench cargo --project ws-100-f4-k3` | 0 |
| `cargo xtask bench cargo --project ws-1000-f4-k3` | 0 |
| `cargo xtask bench cargo --project ws-10000-f4-k3` | 0 |
| `cargo xtask lab observer --runs 5 ripgrep` | 0 |
| `cargo xtask lab check --runs 5 ripgrep` | 0 |
| `cargo xtask lab worktree --runs 5` | 0 |
| `cargo xtask lab test --runs 5 semver` | 124 |

The test command reached its time limit after printing 70 individual samples. [Partial command output](linux-arm64/test-partial.txt.gz)

| Measurement | Comparison tool | Pairs | Wall seconds | CPU seconds | Peak MiB | Device writes (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ripgrep cold, 5 clients of each, with the output of another worktree | cargo (shared target) | 3 | 8.317 / 7.373 | 30.375 / 29.732 | 796.1 / 688.5 | 42.5 / 253.7 |
| ripgrep cold, 5 clients of each | cargo (separate targets) | 3 | 28.375 / 7.373 | 165.363 / 29.732 | 3287.4 / 688.5 | 362.2 / 253.7 |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 3 | 7.238 / 7.373 | 29.789 / 29.732 | 646.3 / 688.5 | 219.0 / 253.7 |
| ripgrep warm no-op, collector off / on | collector off | 5 | 0.006 / 0.012 | 0.006 / 0.006 | — / 3.2 | — / 0.3 |
| ripgrep cold, one client, collector off / on | collector off | 5 | 6.978 / 6.939 | 28.742 / 28.949 | — / 598.0 | — / 277.3 |
| ripgrep cold, five clients, collector off / on | collector off | 5 | 7.294 / 7.051 | 30.014 / 29.880 | — / 630.6 | — / 274.7 |
| ripgrep cold check, defaults | cargo | 5 | 3.917 / 3.676 | 17.075 / 16.559 | 684.1 / 565.4 | 3.1 / 103.4 |
| ripgrep warm no-op check, defaults | cargo | 5 | 0.067 / 0.015 | 0.063 / 0.008 | 18.7 / 3.6 | 0.0 / 0.1 |
| ripgrep edit, check, defaults | cargo | 5 | 0.226 / 0.188 | 0.231 / 0.183 | 77.4 / 72.3 | 0.3 / 10.8 |
| ripgrep cold check, optimized dependencies | cargo | 5 | 4.997 / 3.675 | 24.316 / 16.681 | 700.1 / 571.3 | 4.1 / 98.3 |
| ripgrep warm no-op check, optimized dependencies | cargo | 5 | 0.067 / 0.014 | 0.063 / 0.007 | 18.6 / 3.6 | 0.0 / 0.0 |
| ripgrep edit, check, optimized dependencies | cargo | 5 | 0.224 / 0.191 | 0.233 / 0.188 | 77.2 / 72.8 | 0.3 / 10.8 |
| ripgrep worktree 1 build | cargo | 5 | 8.350 / 7.001 | 30.097 / 28.998 | 743.7 / 630.0 | 48.4 / — |
| ripgrep worktree 1 build | cargo+sccache | 5 | 8.513 / 7.001 | — / 28.998 | — / 630.0 | 139.9 / — |
| ripgrep worktree 2 build | cargo | 5 | 7.859 / 0.059 | 29.408 / 0.051 | 686.8 / 31.6 | 144.5 / — |
| ripgrep worktree 2 build | cargo+sccache | 5 | 5.525 / 0.059 | — / 0.051 | — / 31.6 | 135.1 / — |
| ripgrep worktree 3 build | cargo | 5 | 7.921 / 0.057 | 29.662 / 0.050 | 693.1 / 32.0 | 168.1 / — |
| ripgrep worktree 3 build | cargo+sccache | 5 | 5.505 / 0.057 | — / 0.050 | — / 32.0 | 194.4 / — |
| ripgrep worktree 4 build | cargo | 5 | 7.817 / 0.059 | 29.474 / 0.050 | 695.6 / 31.8 | 138.1 / — |
| ripgrep worktree 4 build | cargo+sccache | 5 | 5.460 / 0.059 | — / 0.050 | — / 31.8 | 196.7 / — |
| ripgrep worktree 5 build | cargo | 5 | 7.895 / 0.060 | 29.516 / 0.050 | 691.3 / 32.0 | 194.9 / — |
| ripgrep worktree 5 build | cargo+sccache | 5 | 5.459 / 0.060 | — / 0.050 | — / 32.0 | 195.1 / — |
| ripgrep worktree 2, first edit in a new worktree | cargo | 5 | 1.175 / 2.031 | 1.225 / 3.893 | 388.8 / 285.7 | 22.8 / — |
| ripgrep worktree 2, first edit in a new worktree | cargo+sccache | 5 | 1.191 / 2.031 | — / 3.893 | — / 285.7 | 0.1 / — |
| ripgrep worktree 2, edit again | cargo | 5 | 1.170 / 0.502 | 1.216 / 0.646 | 387.3 / 205.4 | 0.1 / — |
| ripgrep worktree 2, edit again | cargo+sccache | 5 | 1.180 / 0.502 | — / 0.646 | — / 205.4 | 0.1 / — |
| ripgrep worktree 2, undo | cargo | 5 | 1.161 / 0.020 | 1.211 / 0.015 | 387.4 / 27.2 | 0.5 / — |
| ripgrep worktree 2, undo | cargo+sccache | 5 | 1.165 / 0.020 | — / 0.015 | — / 27.2 | 0.1 / — |
| ripgrep worktree 1, branch switch to a built commit | cargo | 5 | 1.185 / 0.015 | 1.235 / 0.010 | 389.4 / 4.4 | 37.7 / — |
| ripgrep worktree 1, branch switch to a built commit | cargo+sccache | 5 | 1.177 / 0.015 | — / 0.010 | — / 4.4 | 0.1 / — |
| ripgrep worktree 1, build from an empty target/ | cargo | 5 | 7.980 / 0.015 | 29.934 / 0.010 | 692.8 / 4.1 | 60.5 / — |
| ripgrep worktree 1, build from an empty target/ | cargo+sccache | 5 | 4.824 / 0.015 | — / 0.010 | — / 4.1 | 128.3 / — |

The following project pins were unavailable.

- uv required 1.99.0.
- zed required 1.98.1.
- iggy required 1.98.0.

The two-worktree Tokio test used 378,814,464 allocated bytes. Its store budget was 536,870,912 bytes.

[bevy.jsonl](linux-arm64/bevy.jsonl) · [commands.jsonl](linux-arm64/commands.jsonl) · [host-io.jsonl](linux-arm64/host-io.jsonl) · [host.json](linux-arm64/host.json) · [image.jsonl](linux-arm64/image.jsonl) · [lab.jsonl](linux-arm64/lab.jsonl) · [micro.jsonl](linux-arm64/micro.jsonl) · [ripgrep.jsonl](linux-arm64/ripgrep.jsonl) · [semver.jsonl](linux-arm64/semver.jsonl) · [serde_json.jsonl](linux-arm64/serde_json.jsonl) · [tokio-disk.json](linux-arm64/tokio-disk.json) · [tokio.jsonl](linux-arm64/tokio.jsonl) · [wasmtime.jsonl](linux-arm64/wasmtime.jsonl) · [ws-100-f4-k3.jsonl](linux-arm64/ws-100-f4-k3.jsonl) · [ws-1000-f4-k3.jsonl](linux-arm64/ws-1000-f4-k3.jsonl) · [ws-10000-f4-k3.jsonl](linux-arm64/ws-10000-f4-k3.jsonl)

## Windows x64

| Command | Exit code |
| --- | ---: |
| `cargo xtask bench micro` | 0 |
| `cargo xtask lab agents --runs 3 --clients 5 ripgrep` | 0 |
| `cargo xtask lab disk --worktrees 2` | 0 |
| `cargo xtask bench cargo --project semver` | 0 |
| `cargo xtask bench cargo --project image` | 0 |
| `cargo xtask bench cargo --project serde_json` | 0 |
| `cargo xtask bench cargo --project ripgrep` | 0 |
| `cargo xtask bench cargo --project tokio` | 1 |
| `cargo xtask bench cargo --project bevy` | 0 |
| `cargo xtask bench cargo --project wasmtime` | 0 |
| `cargo xtask bench cargo --project ws-100-f4-k3` | 0 |
| `cargo xtask bench cargo --project ws-1000-f4-k3` | 0 |
| `cargo xtask bench cargo --project ws-10000-f4-k3` | 124 |
| `cargo xtask lab observer --runs 5 ripgrep` | 124 |

| Measurement | Comparison tool | Pairs | Wall seconds | CPU seconds | Peak MiB | Device writes (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ripgrep cold, 5 clients of each, with the output of another worktree | cargo (shared target) | 3 | 13.621 / 13.478 | 49.984 / 53.672 | 1435.2 / 1151.3 | 346.4 / 460.3 |
| ripgrep cold, 5 clients of each | cargo (separate targets) | 3 | 46.446 / 13.478 | 259.312 / 53.672 | 5245.0 / 1151.3 | 1475.3 / 460.3 |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 3 | 12.627 / 13.478 | 53.172 / 53.672 | 1140.9 / 1151.3 | 430.7 / 460.3 |

The following project pins were unavailable.

- uv required 1.99.0.
- zed required 1.98.1.
- iggy required 1.98.0.

The two-worktree Tokio test used 425,450,112 allocated bytes. Its store budget was 536,870,912 bytes.

[bevy.jsonl](windows/bevy.jsonl) · [commands.jsonl](windows/commands.jsonl) · [host-io.jsonl](windows/host-io.jsonl) · [host.json](windows/host.json) · [image.jsonl](windows/image.jsonl) · [lab.jsonl](windows/lab.jsonl) · [micro.jsonl](windows/micro.jsonl) · [ripgrep.jsonl](windows/ripgrep.jsonl) · [semver.jsonl](windows/semver.jsonl) · [serde_json.jsonl](windows/serde_json.jsonl) · [tokio-disk.json](windows/tokio-disk.json) · [wasmtime.jsonl](windows/wasmtime.jsonl) · [ws-100-f4-k3.jsonl](windows/ws-100-f4-k3.jsonl) · [ws-1000-f4-k3.jsonl](windows/ws-1000-f4-k3.jsonl)

## Linux x64, second lease

| Command | Exit code |
| --- | ---: |
| `cargo xtask lab worktree --runs 5` | 124 |
| `cargo xtask lab agents --runs 3 --clients 5 ripgrep` | 0 |
| `cargo xtask bench micro` | 124 |
| `cargo xtask bench cargo --project semver` | 0 |
| `cargo xtask bench cargo --project image` | 0 |
| `cargo xtask bench cargo --project serde_json` | 0 |
| `cargo xtask bench cargo --project ripgrep` | 0 |
| `cargo xtask bench cargo --project tokio` | 0 |
| `cargo xtask bench cargo --project bevy` | 0 |
| `cargo xtask bench cargo --project wasmtime` | 0 |
| `cargo xtask bench cargo --project ws-100-f4-k3` | 0 |
| `cargo xtask bench cargo --project ws-1000-f4-k3` | 0 |
| `cargo xtask bench cargo --project ws-10000-f4-k3` | 0 |
| `cargo xtask bench cargo --project uv` | 0 |
| `cargo xtask bench cargo --project zed` | 0 |
| `cargo xtask bench cargo --project iggy` | 0 |
| `cargo xtask lab disk --worktrees 2` | 0 |

| Measurement | Comparison tool | Pairs | Wall seconds | CPU seconds | Peak MiB | Device writes (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ripgrep cold, 5 clients of each, with the output of another worktree | cargo (shared target) | 3 | 5.006 / 5.007 | 20.422 / 20.923 | 772.8 / 668.7 | 25.4 / 232.6 |
| ripgrep cold, 5 clients of each | cargo (separate targets) | 3 | 18.743 / 5.007 | 110.176 / 20.923 | 3042.1 / 668.7 | 33.0 / 232.6 |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 3 | 4.879 / 5.007 | 20.651 / 20.923 | 627.3 / 668.7 | 237.5 / 232.6 |

The two-worktree Tokio test used 421,920,768 allocated bytes. Its store budget was 536,870,912 bytes.

[bevy.jsonl](x64-audit/bevy.jsonl) · [commands.jsonl](x64-audit/commands.jsonl) · [host-io.jsonl](x64-audit/host-io.jsonl) · [host.json](x64-audit/host.json) · [iggy.jsonl](x64-audit/iggy.jsonl) · [image.jsonl](x64-audit/image.jsonl) · [lab.jsonl](x64-audit/lab.jsonl) · [ripgrep.jsonl](x64-audit/ripgrep.jsonl) · [semver.jsonl](x64-audit/semver.jsonl) · [serde_json.jsonl](x64-audit/serde_json.jsonl) · [tokio-disk.json](x64-audit/tokio-disk.json) · [tokio.jsonl](x64-audit/tokio.jsonl) · [uv.jsonl](x64-audit/uv.jsonl) · [wasmtime.jsonl](x64-audit/wasmtime.jsonl) · [ws-100-f4-k3.jsonl](x64-audit/ws-100-f4-k3.jsonl) · [ws-1000-f4-k3.jsonl](x64-audit/ws-1000-f4-k3.jsonl) · [ws-10000-f4-k3.jsonl](x64-audit/ws-10000-f4-k3.jsonl) · [zed.jsonl](x64-audit/zed.jsonl)

## Windows x64, second lease

| Command | Exit code |
| --- | ---: |
| `cargo xtask bench cargo --project tokio` | 1 |
| `cargo xtask bench cargo --project ws-10000-f4-k3` | 0 |
| `cargo xtask bench cargo --project uv` | 0 |
| `cargo xtask bench cargo --project zed` | 0 |
| `cargo xtask bench cargo --project iggy` | 0 |
| `cargo xtask lab worktree --runs 5` | 124 |
| `cargo xtask lab check --runs 5 ripgrep` | 0 |
| `cargo xtask lab test --runs 5 semver` | 124 |
| `cargo xtask lab doc --runs 5 ripgrep` | 0 |
| `cargo xtask lab since --runs 5 ripgrep` | 0 |
| `cargo xtask lab lock --runs 5 ripgrep` | 0 |
| `cargo xtask lab observer --runs 5 ripgrep` | 0 |
| `cargo xtask lab coverage --runs 5 semver` | 0 |
| `cargo xtask lab edit --runs 5` | 1 |
| `cargo xtask lab build --runs 5 ripgrep` | 124 |

The test command reached its time limit after printing 70 individual samples. [Partial command output](windows-repeats/test-partial.txt.gz)
The build command reached its time limit after printing 50 individual samples. [Partial command output](windows-repeats/build-partial.txt.gz)

| Measurement | Comparison tool | Pairs | Wall seconds | CPU seconds | Peak MiB | Device writes (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ripgrep cold check, defaults | cargo | 5 | 6.998 / 8.238 | 31.203 / 34.469 | 1204.0 / 1000.8 | 174.1 / 252.4 |
| ripgrep warm no-op check, defaults | cargo | 5 | 0.134 / 0.074 | 0.125 / 0.078 | 13.0 / 6.9 | 0.4 / 1.4 |
| ripgrep edit, check, defaults | cargo | 5 | 0.351 / 0.315 | 0.312 / 0.328 | 156.3 / 150.8 | 8.8 / 10.2 |
| ripgrep cold check, optimized dependencies | cargo | 5 | 21.365 / 20.457 | 63.188 / 54.828 | 1253.5 / 1013.2 | 176.1 / 252.2 |
| ripgrep warm no-op check, optimized dependencies | cargo | 5 | 0.134 / 0.074 | 0.141 / 0.078 | 13.1 / 6.7 | 0.3 / 1.2 |
| ripgrep edit, check, optimized dependencies | cargo | 5 | 0.352 / 0.312 | 0.375 / 0.344 | 156.4 / 150.7 | 8.7 / 9.9 |
| ripgrep cold doc, defaults | cargo | 5 | 36.684 / 22.030 | 51.953 / 55.297 | 1336.7 / 1066.3 | 541.5 / 648.7 |
| ripgrep warm doc, defaults | cargo | 5 | 0.211 / 0.076 | 0.219 / 0.078 | 14.5 / 7.1 | 0.5 / 1.1 |
| ripgrep edit, doc, defaults | cargo | 5 | 1.890 / 4.486 | 1.156 / 1.234 | 266.1 / 178.0 | 22.0 / 31.2 |
| ripgrep prepare affected build plans | cargo-rail | 1 | 17.353 / 13.391 | 52.234 / 56.141 | 1398.2 / 1115.8 | 371.1 / 438.7 |
| ripgrep warm --since affected build packages | cargo-rail | 5 | 0.631 / 0.336 | 0.578 / 0.328 | 12.3 / 9.4 | 0.2 / 0.4 |
| ripgrep lock | cargo | 5 | 0.216 / 0.176 | 0.141 / 0.234 | 34.9 / 22.9 | 4.4 / 3.4 |
| ripgrep warm no-op, collector off / on | collector off | 5 | 0.145 / 0.147 | 0.062 / 0.062 | — / 6.3 | — / 0.2 |
| ripgrep cold, one client, collector off / on | collector off | 5 | 11.670 / 11.540 | 54.109 / 53.891 | — / 1188.3 | — / 359.2 |
| ripgrep cold, five clients, collector off / on | collector off | 5 | 12.048 / 12.113 | 54.938 / 55.547 | — / 1155.6 | — / 383.7 |
| semver cold coverage, defaults | cargo | 5 | 14.412 / 14.153 | 55.391 / 57.359 | 1503.1 / 1200.4 | 293.6 / 348.1 |
| semver warm coverage, defaults | cargo | 5 | 2.713 / 0.310 | 4.922 / 0.484 | 724.1 / 25.2 | 42.5 / 1.5 |
| semver edit, coverage, defaults | cargo | 5 | 2.680 / 0.632 | 4.922 / 1.000 | 726.7 / 236.9 | 41.2 / 14.9 |

Stock Cargo returned E0601 for Tokio's fs and signal benchmarks. Both disable the Cargo harness and compile their entry points only on Unix.
The Windows all-targets check therefore supplied no successful timing. [Cargo diagnostic](windows-repeats/tokio-cargo-diagnostic.json)

The repeated edit command stopped before sampling. A worktree directory from an earlier run already had its process ID.
The daily Windows edit command completed. [Repeated edit diagnostic](windows-repeats/edit-diagnostic.txt)

[commands.jsonl](windows-repeats/commands.jsonl) · [host-io.jsonl](windows-repeats/host-io.jsonl) · [host.json](windows-repeats/host.json) · [iggy.jsonl](windows-repeats/iggy.jsonl) · [lab.jsonl](windows-repeats/lab.jsonl) · [tokio-cargo-diagnostic.json](windows-repeats/tokio-cargo-diagnostic.json) · [uv.jsonl](windows-repeats/uv.jsonl) · [ws-10000-f4-k3.jsonl](windows-repeats/ws-10000-f4-k3.jsonl) · [zed.jsonl](windows-repeats/zed.jsonl)

## Linux Arm64, 128 GiB host

| Command | Exit code |
| --- | ---: |
| `cargo xtask bench cargo --project uv` | 0 |
| `cargo xtask bench cargo --project zed` | 0 |
| `cargo xtask bench cargo --project iggy` | 0 |

[commands.jsonl](resolution-arm64/commands.jsonl) · [host.json](resolution-arm64/host.json) · [iggy.jsonl](resolution-arm64/iggy.jsonl) · [uv.jsonl](resolution-arm64/uv.jsonl) · [zed.jsonl](resolution-arm64/zed.jsonl)

## Linux Arm64, repeated daily workflows

| Command | Exit code |
| --- | ---: |
| `cargo xtask lab build --runs 10 --against scripts/remote/sr ripgrep` | 0 |
| `cargo xtask lab test --runs 5 semver` | 0 |
| `cargo xtask lab doc --runs 5 ripgrep` | 0 |
| `cargo xtask lab since --runs 5 ripgrep` | 0 |
| `cargo xtask lab lock --runs 5 ripgrep` | 0 |
| `cargo xtask lab coverage --runs 5 semver` | 0 |
| `cargo xtask lab edit --runs 5` | 0 |
| `cargo xtask lab build --runs 5 ripgrep` | 0 |
| `cargo xtask lab build --runs 5 --profile release ripgrep` | 0 |
| `cargo xtask lab replay --runs 5 ripgrep` | 0 |

| Measurement | Comparison tool | Pairs | Wall seconds | CPU seconds | Peak MiB | Device writes (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ripgrep cold build, defaults | base | 10 | 6.077 / 6.113 | 25.208 / 25.239 | 630.6 / 634.8 | 232.2 / 232.1 |
| ripgrep warm no-op build, defaults | base | 10 | 0.014 / 0.013 | 0.007 / 0.007 | 4.2 / 4.4 | 0.5 / 0.5 |
| ripgrep clean rebuild, defaults | base | 10 | 0.009 / 0.009 | 0.009 / 0.009 | 3.8 / 4.0 | 0.5 / 0.5 |
| ripgrep edit, build, defaults | base | 10 | 0.440 / 0.441 | 0.563 / 0.558 | 205.3 / 204.9 | 48.5 / 48.6 |
| ripgrep cold build, optimized dependencies | base | 10 | 9.793 / 9.754 | 46.849 / 46.895 | 838.0 / 839.2 | 135.9 / 211.9 |
| ripgrep warm no-op build, optimized dependencies | base | 10 | 0.025 / 0.018 | 0.007 / 0.007 | 4.1 / 4.1 | 5.6 / 6.6 |
| ripgrep clean rebuild, optimized dependencies | base | 10 | 0.028 / 0.025 | 0.009 / 0.009 | 4.0 / 4.1 | 4.7 / 4.6 |
| ripgrep edit, build, optimized dependencies | base | 10 | 0.449 / 0.438 | 0.555 / 0.548 | 197.7 / 197.5 | 74.5 / 79.0 |
| semver cold test, defaults | cargo | 5 | 8.601 / 8.133 | 32.198 / 31.318 | 829.7 / 758.8 | 8.8 / — |
| semver warm test, defaults | cargo | 5 | 0.297 / 0.053 | 0.650 / 0.045 | 351.0 / 6.5 | 0.0 / 3.9 |
| semver warm test with no reuse, defaults | cargo | 5 | 0.295 / 0.207 | 0.649 / 0.675 | 349.5 / 340.4 | 0.0 / 0.5 |
| semver cold test, defaults | cargo-nextest | 5 | 8.730 / 8.133 | 32.404 / 31.318 | 903.9 / 758.8 | 6.7 / — |
| semver warm test, defaults | cargo-nextest | 5 | 0.436 / 0.025 | 0.913 / 0.016 | 349.7 / 6.5 | 0.0 / 58.2 |
| semver warm test with no reuse, defaults | cargo-nextest | 5 | 0.440 / 0.273 | 0.910 / 0.664 | 352.3 / 257.9 | 110.3 / 4.4 |
| semver edit, test, defaults | cargo | 5 | 0.556 / 0.392 | 1.648 / 1.305 | 540.5 / 399.3 | 0.1 / 50.1 |
| semver cold test, optimized dependencies | cargo | 5 | 19.266 / 10.559 | 91.547 / 52.717 | 1163.6 / 903.0 | 165.2 / — |
| semver warm test, optimized dependencies | cargo | 5 | 0.295 / 0.052 | 0.653 / 0.045 | 356.3 / 6.4 | 0.0 / 0.5 |
| semver warm test with no reuse, optimized dependencies | cargo | 5 | 0.293 / 0.208 | 0.651 / 0.679 | 353.1 / 347.9 | 0.0 / 0.6 |
| semver cold test, optimized dependencies | cargo-nextest | 5 | 19.399 / 10.559 | 92.098 / 52.717 | 1162.8 / 903.0 | 270.1 / — |
| semver warm test, optimized dependencies | cargo-nextest | 5 | 0.436 / 0.021 | 0.904 / 0.016 | 349.3 / 6.2 | 0.0 / 0.5 |
| semver warm test with no reuse, optimized dependencies | cargo-nextest | 5 | 0.434 / 0.268 | 0.905 / 0.663 | 348.7 / 259.6 | 0.0 / 0.5 |
| semver edit, test, optimized dependencies | cargo | 5 | 0.558 / 0.393 | 1.663 / 1.325 | 520.7 / 394.1 | 0.1 / 50.1 |
| ripgrep cold doc, defaults | cargo | 5 | 10.239 / 6.351 | 30.736 / 23.707 | 914.7 / 932.5 | 191.7 / 192.4 |
| ripgrep warm doc, defaults | cargo | 5 | 0.069 / 0.016 | 0.066 / 0.008 | 18.6 / 3.8 | 2.0 / 0.2 |
| ripgrep edit, doc, defaults | cargo | 5 | 0.787 / 0.702 | 0.709 / 0.698 | 197.1 / 146.5 | 16.9 / 78.8 |
| ripgrep prepare affected build plans | cargo-rail | 1 | 7.568 / 6.300 | 26.616 / 25.585 | 813.3 / 647.3 | 58.9 / 388.8 |
| ripgrep warm --since affected build packages | cargo-rail | 5 | 0.138 / 0.044 | 0.134 / 0.037 | 17.9 / 7.4 | 0.0 / 0.0 |
| ripgrep lock | cargo | 5 | 0.117 / 0.073 | 0.086 / 0.097 | 42.8 / 24.3 | 0.7 / 0.0 |
| semver cold coverage, defaults | cargo | 5 | 8.623 / 8.021 | 31.771 / 30.866 | 820.2 / 766.6 | 9.8 / 386.5 |
| semver warm coverage, defaults | cargo | 5 | 0.948 / 0.206 | 2.325 / 0.285 | 482.5 / 22.9 | 0.1 / 0.8 |
| semver edit, coverage, defaults | cargo | 5 | 0.950 / 0.385 | 2.324 / 0.878 | 463.7 / 178.1 | 0.1 / 50.9 |
| ripgrep body edit | cargo | 5 | 1.067 / 0.465 | 1.121 / 0.593 | 392.8 / 208.6 | 0.1 / 47.1 |
| ripgrep signature edit | cargo | 5 | 1.289 / 0.726 | 1.437 / 0.940 | 412.2 / 228.4 | 0.1 / 61.3 |
| ripgrep cold build, defaults | cargo | 5 | 6.944 / 6.008 | 25.854 / 25.213 | 784.5 / 652.9 | 93.8 / 109.2 |
| ripgrep warm no-op build, defaults | cargo | 5 | 0.062 / 0.014 | 0.057 / 0.007 | 18.7 / 4.1 | 0.0 / 0.5 |
| ripgrep clean rebuild, defaults | cargo | 5 | 6.709 / 0.017 | 25.481 / 0.009 | 716.5 / 4.1 | 0.1 / 0.5 |
| ripgrep clean rebuild with a warm cache, defaults | cargo+sccache | 5 | 4.083 / 0.016 | — / 0.009 | — / 3.9 | 103.5 / 0.5 |
| ripgrep edit, build, defaults | cargo | 5 | 1.034 / 0.434 | 1.078 / 0.556 | 387.3 / 205.0 | 0.1 / 52.4 |
| ripgrep cold build, optimized dependencies | cargo | 5 | 11.429 / 9.715 | 53.121 / 46.660 | 976.7 / 924.1 | 83.0 / 292.8 |
| ripgrep warm no-op build, optimized dependencies | cargo | 5 | 0.063 / 0.026 | 0.057 / 0.007 | 18.6 / 4.0 | 7.6 / 3.4 |
| ripgrep clean rebuild, optimized dependencies | cargo | 5 | 11.018 / 0.016 | 52.692 / 0.009 | 917.1 / 4.0 | 116.7 / 0.0 |
| ripgrep clean rebuild with a warm cache, optimized dependencies | cargo+sccache | 5 | 4.501 / 0.015 | — / 0.009 | — / 3.9 | 0.0 / 0.5 |
| ripgrep edit, build, optimized dependencies | cargo | 5 | 0.973 / 0.430 | 1.017 / 0.547 | 381.3 / 197.8 | 60.8 / 77.9 |
| ripgrep cold build, release | cargo | 5 | 14.485 / 13.992 | 69.095 / 68.522 | 905.6 / 869.5 | 10.8 / 173.7 |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 5 | 6.976 / 6.142 | 25.470 / 24.827 | 751.5 / 639.3 | 78.3 / 329.7 |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 5 | 1.063 / 1.684 | 1.108 / 3.313 | 388.5 / 286.6 | 0.0 / 61.0 |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 5 | 6.390 / 5.732 | 21.616 / 21.255 | 620.8 / 617.5 | 64.7 / 216.0 |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 5 | 1.093 / 1.682 | 1.145 / 3.321 | 395.8 / 285.8 | 0.0 / 90.2 |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 5 | 3.251 / 2.694 | 6.531 / 6.185 | 508.2 / 331.6 | 12.5 / 102.0 |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 5 | 3.006 / 2.440 | 5.239 / 4.815 | 488.9 / 311.7 | 4.9 / 130.3 |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 5 | 2.897 / 2.356 | 5.782 / 5.389 | 491.4 / 315.8 | 0.1 / 96.6 |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 5 | 1.068 / 1.677 | 1.298 / 3.509 | 389.4 / 290.1 | 0.0 / 63.4 |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 5 | 2.778 / 2.225 | 4.894 / 4.469 | 483.8 / 304.7 | 36.4 / 141.6 |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 5 | 1.051 / 1.671 | 1.095 / 3.302 | 390.4 / 285.3 | 0.1 / 61.0 |
| ripgrep replay total | cargo | 5 | 29.672 / 28.294 | 74.140 / 80.233 | 751.5 / 639.3 | 207.4 / 1300.9 |

[commands.jsonl](arm-repeats/commands.jsonl) · [host-io.jsonl](arm-repeats/host-io.jsonl) · [host.json](arm-repeats/host.json) · [lab.jsonl](arm-repeats/lab.jsonl)

## Linux Arm64, independent repeat

| Command | Exit code |
| --- | ---: |
| `cargo xtask lab agents --runs 3 --clients 5 ripgrep` | 124 |
| `cargo xtask lab worktree --runs 5` | 0 |
| `cargo xtask lab observer --runs 5 ripgrep` | 0 |

| Measurement | Comparison tool | Pairs | Wall seconds | CPU seconds | Peak MiB | Device writes (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ripgrep worktree 1 build | cargo | 5 | 7.153 / 5.943 | 25.263 / 24.458 | 786.8 / 638.1 | 232.8 / — |
| ripgrep worktree 1 build | cargo+sccache | 5 | 7.192 / 5.943 | — / 24.458 | — / 638.1 | 98.3 / — |
| ripgrep worktree 2 build | cargo | 5 | 6.538 / 0.052 | 24.911 / 0.044 | 708.2 / 32.2 | 207.3 / — |
| ripgrep worktree 2 build | cargo+sccache | 5 | 4.531 / 0.052 | — / 0.044 | — / 32.2 | 170.1 / — |
| ripgrep worktree 3 build | cargo | 5 | 6.491 / 0.051 | 24.867 / 0.044 | 715.3 / 31.6 | 201.5 / — |
| ripgrep worktree 3 build | cargo+sccache | 5 | 4.548 / 0.051 | — / 0.044 | — / 31.6 | 273.6 / — |
| ripgrep worktree 4 build | cargo | 5 | 6.506 / 0.055 | 24.819 / 0.044 | 711.4 / 32.5 | 184.1 / — |
| ripgrep worktree 4 build | cargo+sccache | 5 | 4.574 / 0.055 | — / 0.044 | — / 32.5 | 156.3 / — |
| ripgrep worktree 5 build | cargo | 5 | 6.557 / 0.052 | 24.938 / 0.044 | 698.3 / 31.6 | 178.8 / — |
| ripgrep worktree 5 build | cargo+sccache | 5 | 4.581 / 0.052 | — / 0.044 | — / 31.6 | 141.4 / — |
| ripgrep worktree 2, first edit in a new worktree | cargo | 5 | 1.029 / 1.636 | 1.072 / 3.225 | 389.7 / 284.5 | 0.1 / — |
| ripgrep worktree 2, first edit in a new worktree | cargo+sccache | 5 | 1.041 / 1.636 | — / 3.225 | — / 284.5 | 0.1 / — |
| ripgrep worktree 2, edit again | cargo | 5 | 1.016 / 0.431 | 1.056 / 0.554 | 387.2 / 206.0 | 0.1 / — |
| ripgrep worktree 2, edit again | cargo+sccache | 5 | 1.027 / 0.431 | — / 0.554 | — / 206.0 | 0.1 / — |
| ripgrep worktree 2, undo | cargo | 5 | 1.029 / 0.021 | 1.067 / 0.013 | 387.0 / 27.1 | 0.5 / — |
| ripgrep worktree 2, undo | cargo+sccache | 5 | 1.025 / 0.021 | — / 0.013 | — / 27.1 | 18.0 / — |
| ripgrep worktree 1, branch switch to a built commit | cargo | 5 | 1.022 / 0.015 | 1.070 / 0.009 | 390.1 / 4.4 | 0.1 / — |
| ripgrep worktree 1, branch switch to a built commit | cargo+sccache | 5 | 1.028 / 0.015 | — / 0.009 | — / 4.4 | 0.1 / — |
| ripgrep worktree 1, build from an empty target/ | cargo | 5 | 6.515 / 0.014 | 24.814 / 0.009 | 715.8 / 4.1 | 90.5 / — |
| ripgrep worktree 1, build from an empty target/ | cargo+sccache | 5 | 3.964 / 0.014 | — / 0.009 | — / 4.1 | 37.6 / — |
| ripgrep warm no-op, collector off / on | collector off | 5 | 0.005 / 0.011 | 0.005 / 0.005 | — / 3.2 | — / 0.5 |
| ripgrep cold, one client, collector off / on | collector off | 5 | 5.772 / 5.766 | 24.212 / 24.211 | — / 595.8 | — / 226.6 |
| ripgrep cold, five clients, collector off / on | collector off | 5 | 5.879 / 5.840 | 24.568 / 24.572 | — / 648.4 | — / 274.9 |

[commands.jsonl](arm-reproduction/commands.jsonl) · [host-io.jsonl](arm-reproduction/host-io.jsonl) · [host.json](arm-reproduction/host.json) · [lab.jsonl](arm-reproduction/lab.jsonl)

## Windows x64, corrected worktree harness

| Command | Exit code |
| --- | ---: |
| `cargo xtask lab edit --runs 5` | 124 |

The product source remained at the measured revision. The harness reserved a new directory when another trial already held its first choice.

[commands.jsonl](windows-verified/commands.jsonl)

## Linux x64 model microbenchmarks

The first command reached its 160-second limit. A second run completed all model measurements on the same host.
[Command](x64-micro/commands.jsonl) · [Host](x64-micro/host.json) · [Model measurements](x64-micro/micro.jsonl)

## Repeated README comparisons

The table gives median wall seconds and the full observed range for each tool. Each row uses paired runs.
The two Linux Arm64 machines use c8g.2xlarge instances with CPUs 2 through 7.

| Host | Workload | Pairs | Cargo median (range), s | subrosa median (range), s |
| --- | --- | ---: | ---: | ---: |
| macOS Arm64 | Five clients | 3 | 23.164 (20.183 to 25.230) | 7.375 (6.159 to 7.881) |
| macOS Arm64 | Second worktree | 5 | 4.697 (4.631 to 4.745) | 0.081 (0.081 to 0.082) |
| macOS Arm64 | First edit in second worktree | 5 | 0.606 (0.605 to 0.616) | 1.310 (1.299 to 1.326) |
| Linux x64 | Five clients | 3 | 18.743 (18.625 to 18.967) | 5.007 (4.923 to 5.011) |
| Linux Arm64, first host | Five clients | 3 | 28.375 (28.048 to 28.801) | 7.373 (7.309 to 7.396) |
| Linux Arm64, first host | Second worktree | 5 | 7.859 (7.631 to 7.949) | 0.059 (0.055 to 0.066) |
| Linux Arm64, first host | First edit in second worktree | 5 | 1.175 (1.152 to 1.182) | 2.031 (1.978 to 2.047) |
| Linux Arm64, independent host | Second worktree | 5 | 6.538 (6.509 to 6.567) | 0.052 (0.049 to 0.054) |
| Linux Arm64, independent host | First edit in second worktree | 5 | 1.029 (1.025 to 1.060) | 1.636 (1.627 to 1.709) |
| Windows x64 | Five clients | 3 | 46.446 (46.324 to 48.398) | 13.478 (13.215 to 13.518) |

Each Arm64 host used the same subrosa executable. The five paired Cargo-to-subrosa wall-time ratios ranged from 115.40 to 142.36 on the first host.
The second host ranged from 122.02 to 132.34. Its absolute times for both tools fell outside the first host's ranges.
The first edit took longer with subrosa on both hosts. The two observed ratio ranges were 0.57 to 0.59 and 0.62 to 0.63.


## Linux x64 default comparisons

The final dedicated run completed 33 single-pair commands. Each invocation restarts the tool order.
[Median times, resources, and individual trials](quick-x64/README.md)


## Windows x64 default comparisons

The final dedicated run completed 17 single-pair commands. Each invocation restarts the tool order.
[Median times, resources, and individual trials](quick-windows/README.md)
