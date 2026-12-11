# Repeated default workflows on Linux x64

This study used a development build. [v0.1 release benchmarks](../../README.md)

subrosa executable BLAKE3 digest `58af6c42d43de6c84ac987f9622e10d48526a323f10fcbf1c82f26d0165f6745`.

Linux used the same executable as the daily suite.
The benchmark driver paused between measured workloads for a self-host check.
The enclosing command duration can include this pause. Each workload timer covers only its measured run.

Each trial invoked the same single-pair command from the daily suite. Both tools used the default project settings.
Each invocation restarts the tool order. A multi-trial command alternates the tool order. The tables give median values across completed invocations.
Each cell gives the comparison tool first and subrosa second. Disk writes cover the whole device. A dash marks a missing or incompatible counter.

[Commands, host, counters, and individual trials](pairs.jsonl.gz)

| Workflow | Completed | Command exits in trial order |
| --- | ---: | --- |
| worktree | 3 | 0, 0, 0, 124 |
| edit | 3 | 0, 0, 0 |
| check | 3 | 0, 0, 0 |
| test | 3 | 0, 0, 0 |
| build | 3 | 0, 0, 0 |
| doc | 3 | 0, 0, 0 |
| lock | 3 | 0, 0, 0 |
| since | 3 | 0, 0, 0 |
| coverage | 3 | 0, 0, 0 |
| release | 3 | 0, 0, 0 |
| replay | 3 | 0, 0, 0 |

| Workflow | Measurement | Comparison | Pairs | Wall seconds | CPU seconds | Peak MiB | Device writes (MiB) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| worktree | ripgrep worktree 1 build | cargo | 3 | 4.831 / 4.692 | 19.658 / 20.003 | 716.0 / 621.8 | 7.1 / 232.4 |
| worktree | ripgrep worktree 2 build | cargo | 3 | 4.579 / 0.059 | 19.434 / 0.042 | 650.9 / 32.9 | 0.0 / 2.8 |
| worktree | ripgrep worktree 2, first edit in a new worktree | cargo | 3 | 0.377 / 1.270 | 0.520 / 2.648 | 188.6 / 268.3 | 0.1 / 61.5 |
| worktree | ripgrep worktree 2, edit again | cargo | 3 | 0.373 / 0.366 | 0.508 / 0.489 | 187.3 / 183.3 | 0.1 / 48.3 |
| worktree | ripgrep worktree 2, undo | cargo | 3 | 0.370 / 0.027 | 0.511 / 0.016 | 187.6 / 27.2 | 0.1 / 0.0 |
| worktree | ripgrep worktree 1, branch switch to a built commit | cargo | 3 | 0.382 / 0.016 | 0.526 / 0.008 | 189.4 / 4.6 | 0.1 / 0.0 |
| worktree | ripgrep worktree 1, build from an empty target/ | cargo | 3 | 4.620 / 0.020 | 19.464 / 0.008 | 650.9 / 4.3 | 0.0 / 0.0 |
| edit | ripgrep body edit | cargo | 3 | 0.396 / 0.389 | 0.546 / 0.519 | 191.7 / 194.7 | 0.1 / 47.2 |
| edit | ripgrep signature edit | cargo | 3 | 0.560 / 0.585 | 0.793 / 0.779 | 210.0 / 212.1 | 0.1 / 61.1 |
| check | ripgrep cold check, defaults | cargo | 3 | 2.732 / 2.574 | 11.349 / 11.511 | 632.1 / 526.7 | 2.9 / 103.1 |
| check | ripgrep warm no-op check, defaults | cargo | 3 | 0.062 / 0.016 | 0.058 / 0.006 | 18.5 / 3.8 | 0.0 / 0.0 |
| check | ripgrep edit, check, defaults | cargo | 3 | 0.170 / 0.142 | 0.179 / 0.138 | 69.5 / 65.1 | 0.4 / 19.1 |
| test | semver cold test, defaults | cargo | 3 | 6.400 / 6.515 | 24.314 / 24.709 | 874.4 / 703.9 | 5.5 / 189.1 |
| test | semver warm test, defaults | cargo | 3 | 0.194 / 0.035 | 0.374 / 0.024 | 128.8 / 6.9 | 0.0 / 0.5 |
| test | semver warm test with no reuse, defaults | cargo | 3 | 0.192 / 0.113 | 0.367 / 0.351 | 125.5 / 125.2 | 0.0 / 0.5 |
| test | semver edit, test, defaults | cargo | 3 | 0.311 / 0.377 | 0.812 / 1.055 | 173.2 / 303.5 | 0.1 / 48.0 |
| build | ripgrep cold build, defaults | cargo | 3 | 4.801 / 4.701 | 19.659 / 19.954 | 725.7 / 606.6 | 3.0 / 236.1 |
| build | ripgrep warm no-op build, defaults | cargo | 3 | 0.065 / 0.017 | 0.059 / 0.006 | 19.1 / 4.1 | 0.0 / 0.0 |
| build | ripgrep clean rebuild, defaults | cargo | 3 | 4.605 / 0.016 | 19.451 / 0.008 | 655.1 / 4.2 | 0.0 / 0.0 |
| build | ripgrep edit, build, defaults | cargo | 3 | 0.360 / 0.363 | 0.497 / 0.481 | 185.7 / 182.4 | 0.5 / 50.5 |
| doc | ripgrep cold doc, defaults | cargo | 3 | 8.342 / 5.199 | 24.979 / 19.017 | 866.1 / 851.0 | 162.7 / 104.1 |
| doc | ripgrep warm doc, defaults | cargo | 3 | 0.069 / 0.020 | 0.065 / 0.007 | 18.9 / 4.1 | 0.8 / 0.2 |
| doc | ripgrep edit, doc, defaults | cargo | 3 | 0.662 / 0.627 | 0.618 / 0.607 | 183.6 / 158.1 | 17.7 / 31.6 |
| lock | ripgrep lock | cargo | 3 | 0.122 / 0.071 | 0.078 / 0.083 | 43.6 / 24.5 | 0.8 / 0.0 |
| since | ripgrep prepare affected build plans | cargo-rail | 3 | 5.145 / 4.880 | 19.973 / 20.130 | 734.1 / 637.4 | 28.1 / 238.5 |
| since | ripgrep warm --since affected build packages | cargo-rail | 3 | 0.132 / 0.042 | 0.129 / 0.033 | 17.9 / 7.5 | 0.0 / 0.6 |
| coverage | semver cold coverage, defaults | cargo | 3 | 6.546 / 6.358 | 24.374 / 24.421 | 870.5 / 726.5 | 22.4 / 191.0 |
| coverage | semver warm coverage, defaults | cargo | 3 | 0.662 / 0.191 | 1.550 / 0.242 | 163.4 / 24.5 | 0.1 / 0.8 |
| coverage | semver edit, coverage, defaults | cargo | 3 | 0.668 / 0.339 | 1.544 / 0.749 | 155.2 / 166.6 | 0.1 / 49.7 |
| release | ripgrep cold build, release | cargo | 3 | 10.978 / 11.124 | 58.032 / 58.011 | 890.3 / 916.5 | 2.9 / 152.2 |
| replay | ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 3 | 4.757 / 4.659 | 19.273 / 19.545 | 723.4 / 625.7 | 2.5 / 228.5 |
| replay | ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 3 | 0.381 / 1.280 | 0.521 / 2.648 | 188.9 / 270.5 | 7.3 / 60.9 |
| replay | ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 3 | 4.394 / 4.469 | 16.533 / 16.736 | 555.6 / 591.9 | 2.0 / 208.0 |
| replay | ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 3 | 0.400 / 1.266 | 0.545 / 2.638 | 193.1 / 268.8 | 0.0 / 60.9 |
| replay | ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 3 | 2.021 / 2.073 | 4.837 / 4.930 | 310.8 / 314.0 | 0.0 / 170.3 |
| replay | ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 3 | 1.812 / 1.851 | 3.790 / 3.860 | 295.1 / 294.5 | 0.0 / 179.8 |
| replay | ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 3 | 1.759 / 1.804 | 4.210 / 4.278 | 297.6 / 299.2 | 0.1 / 86.4 |
| replay | ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 3 | 0.385 / 1.262 | 0.681 / 2.804 | 191.4 / 273.5 | 0.2 / 109.9 |
| replay | ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 3 | 1.689 / 1.725 | 3.558 / 3.600 | 287.4 / 287.1 | 36.4 / 76.7 |
| replay | ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 3 | 0.380 / 1.265 | 0.520 / 2.630 | 189.8 / 269.1 | 0.0 / 60.7 |
| replay | ripgrep replay total | cargo | 3 | 17.998 / 21.658 | 54.450 / 63.671 | 723.4 / 625.7 | 52.8 / 1280.6 |

[Logs and available samples from incomplete runs](partial-logs.tar.gz)
