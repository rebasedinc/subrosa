## linux-arm64 at [888d0934acfcb45a108f1c474d3f870c1d3d8aa7](https://github.com/rebasedinc/subrosa/commit/888d0934acfcb45a108f1c474d3f870c1d3d8aa7)

Candidate binary (BLAKE3) `d2ab354a6645ecf1813ec5824856465df1b836fe28fdb1c9207e5a844d09fae9`

[Raw trials](<./linux-arm64/lab.jsonl>)

- cargo 1.102.0-nightly (39eba940b 2026-11-27)
- cargo-llvm-cov 0.9.2
- subrosa 0.1.0 (888d0934acfcb45a108f1c474d3f870c1d3d8aa7)

### equal work

| Measure | Against | Turns | Wall ratio | CPU ratio | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep body edit | cargo | 1 | 2.328 (2.328 to 2.328) | 1.892 (1.892 to 1.892) | 1 | pass |
| ripgrep clean rebuild, defaults | base `d2ab354a6645` | 1 | 1.158 (1.158 to 1.158) | 1.034 (1.034 to 1.034) | 1 | inconclusive |
| ripgrep clean rebuild, defaults | cargo | 1 | 794.109 (794.109 to 794.109) | 2870.586 (2870.586 to 2870.586) | - | published |
| ripgrep clean rebuild, optimized dependencies | base `d2ab354a6645` | 1 | 1.070 (1.070 to 1.070) | 1.005 (1.005 to 1.005) | 1 | inconclusive |
| ripgrep cold build, defaults | base `d2ab354a6645` | 1 | 0.961 (0.961 to 0.961) | 0.980 (0.980 to 0.980) | 1 | inconclusive |
| ripgrep cold build, defaults | cargo | 1 | 1.149 (1.149 to 1.149) | 1.030 (1.030 to 1.030) | 1 | pass |
| ripgrep cold build, optimized dependencies | base `d2ab354a6645` | 1 | 1.002 (1.002 to 1.002) | 1.006 (1.006 to 1.006) | 1 | inconclusive |
| ripgrep cold build, release | cargo | 1 | 1.050 (1.050 to 1.050) | 1.017 (1.017 to 1.017) | - | published |
| ripgrep cold check, defaults | cargo | 1 | 1.078 (1.078 to 1.078) | 1.038 (1.038 to 1.038) | 1 | pass |
| ripgrep cold doc, defaults | cargo | 1 | 1.582 (1.582 to 1.582) | 1.292 (1.292 to 1.292) | 1 | pass |
| ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 3.934 (3.934 to 3.934) | 5.583 (5.583 to 5.583) | 1 | pass |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 0.979 (0.979 to 0.979) | 0.991 (0.991 to 0.991) | - | published |
| ripgrep edit, build, defaults | base `d2ab354a6645` | 1 | 1.020 (1.020 to 1.020) | 1.024 (1.024 to 1.024) | 1 | inconclusive |
| ripgrep edit, build, defaults | cargo | 1 | 2.377 (2.377 to 2.377) | 1.922 (1.922 to 1.922) | 1 | pass |
| ripgrep edit, build, optimized dependencies | base `d2ab354a6645` | 1 | 1.071 (1.071 to 1.071) | 1.007 (1.007 to 1.007) | 1 | inconclusive |
| ripgrep edit, check, defaults | cargo | 1 | 1.314 (1.314 to 1.314) | 1.261 (1.261 to 1.261) | 1 | pass |
| ripgrep edit, doc, defaults | cargo | 1 | 2.298 (2.298 to 2.298) | 2.057 (2.057 to 2.057) | 1 | pass |
| ripgrep lock | cargo | 1 | 1.936 (1.936 to 1.936) | 1.684 (1.684 to 1.684) | 1 | pass |
| ripgrep prepare workspaces for affected build plans | cargo | 1 | 1.124 (1.124 to 1.124) | 1.038 (1.038 to 1.038) | - | published |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 1.209 (1.209 to 1.209) | 1.061 (1.061 to 1.061) | - | published |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 1.142 (1.142 to 1.142) | 1.014 (1.014 to 1.014) | - | published |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 1.230 (1.230 to 1.230) | 1.084 (1.084 to 1.084) | - | published |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 1.274 (1.274 to 1.274) | 1.088 (1.088 to 1.088) | - | published |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 2.226 (2.226 to 2.226) | 1.601 (1.601 to 1.601) | - | published |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 1.234 (1.234 to 1.234) | 1.084 (1.084 to 1.084) | - | published |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 2.284 (2.284 to 2.284) | 1.889 (1.889 to 1.889) | - | published |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 2.228 (2.228 to 2.228) | 1.843 (1.843 to 1.843) | - | published |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 1.105 (1.105 to 1.105) | 1.020 (1.020 to 1.020) | - | published |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 2.241 (2.241 to 2.241) | 1.849 (1.849 to 1.849) | - | published |
| ripgrep replay total | cargo | 1 | 1.260 (1.260 to 1.260) | 1.064 (1.064 to 1.064) | - | published |
| ripgrep signature edit | cargo | 1 | 1.815 (1.815 to 1.815) | 1.515 (1.515 to 1.515) | 1 | pass |
| ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 1.129 (1.129 to 1.129) | 0.991 (0.991 to 0.991) | - | published |
| ripgrep warm doc, defaults | cargo | 1 | 10.408 (10.408 to 10.408) | 8.995 (8.995 to 8.995) | 1 | pass |
| ripgrep warm no-op build, defaults | base `d2ab354a6645` | 1 | 1.027 (1.027 to 1.027) | 1.034 (1.034 to 1.034) | 1 | inconclusive |
| ripgrep warm no-op build, defaults | cargo | 1 | 7.309 (7.309 to 7.309) | 8.325 (8.325 to 8.325) | 10 | miss |
| ripgrep warm no-op build, optimized dependencies | base `d2ab354a6645` | 1 | 0.997 (0.997 to 0.997) | 1.032 (1.032 to 1.032) | 1 | inconclusive |
| ripgrep warm no-op check, defaults | cargo | 1 | 8.348 (8.348 to 8.348) | 8.452 (8.452 to 8.452) | 10 | miss |
| ripgrep worktree 1 build | cargo | 1 | 1.149 (1.149 to 1.149) | 1.029 (1.029 to 1.029) | - | published |
| ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 122.277 (122.277 to 122.277) | 124.478 (124.478 to 124.478) | 10 | pass |
| ripgrep worktree 1, build from an empty target/ | cargo | 1 | 804.160 (804.160 to 804.160) | 2874.755 (2874.755 to 2874.755) | - | published |
| ripgrep worktree 2 build | cargo | 1 | 148.566 (148.566 to 148.566) | 570.862 (570.862 to 570.862) | 10 | pass |
| ripgrep worktree 2, edit again | cargo | 1 | 2.444 (2.444 to 2.444) | 1.974 (1.974 to 1.974) | 1 | pass |
| ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 2.181 (2.181 to 2.181) | 1.615 (1.615 to 1.615) | 1 | pass |
| ripgrep worktree 2, undo | cargo | 1 | 80.613 (80.613 to 80.613) | 82.788 (82.788 to 82.788) | 1 | pass |
| semver cold coverage, defaults | cargo | 1 | 1.083 (1.083 to 1.083) | 1.022 (1.022 to 1.022) | 1 | pass |
| semver cold test, defaults | cargo | 1 | 1.056 (1.056 to 1.056) | 1.023 (1.023 to 1.023) | 1 | pass |
| semver edit, coverage, defaults | cargo | 1 | 2.571 (2.571 to 2.571) | 2.642 (2.642 to 2.642) | 1 | pass |
| semver edit, test, defaults | cargo | 1 | 1.216 (1.216 to 1.216) | 1.248 (1.248 to 1.248) | 1 | pass |
| semver warm coverage, defaults | cargo | 1 | 4.853 (4.853 to 4.853) | 7.748 (7.748 to 7.748) | 1 | pass |
| semver warm test with no reuse, defaults | cargo | 1 | 1.431 (1.431 to 1.431) | 0.904 (0.904 to 0.904) | 1 | pass |
| semver warm test, defaults | cargo | 1 | 6.270 (6.270 to 6.270) | 14.507 (14.507 to 14.507) | 1 | pass |

Geometric mean of the median wall ratios of the gates against base `d2ab354a6645`: 1.037 (8 gates)
Geometric mean of the median wall ratios of the gates against cargo: 3.812 (24 gates)
Geometric mean of the median wall ratios of the gates against cargo (separate targets): 3.934 (1 gates)

| Measure | Against | Tool | Trials | CPU seconds, median (range) | Peak MiB, median (range) | Memory measure |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep body edit | cargo | cargo | 1 | 1.160 (1.160 to 1.160) (waited-children) | 339.383 (339.383 to 339.383) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep body edit | cargo | sr | 1 | 0.613 (0.613 to 0.613) (waited-children) | 156.898 (156.898 to 156.898) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, defaults | base `d2ab354a6645` | base `d2ab354a6645` | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.652 (1.652 to 1.652) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, defaults | base `d2ab354a6645` | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.750 (1.750 to 1.750) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, defaults | cargo | cargo | 1 | 26.854 (26.854 to 26.854) (waited-children) | 671.344 (671.344 to 671.344) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, defaults | cargo | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.750 (1.750 to 1.750) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, optimized dependencies | base `d2ab354a6645` | base `d2ab354a6645` | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.613 (1.613 to 1.613) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, optimized dependencies | base `d2ab354a6645` | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.805 (1.805 to 1.805) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, defaults | base `d2ab354a6645` | base `d2ab354a6645` | 1 | 25.976 (25.976 to 25.976) (waited-children) | 515.227 (515.227 to 515.227) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, defaults | base `d2ab354a6645` | sr | 1 | 26.503 (26.503 to 26.503) (waited-children) | 526.422 (526.422 to 526.422) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, defaults | cargo | cargo | 1 | 27.042 (27.042 to 27.042) (waited-children) | 651.020 (651.020 to 651.020) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, defaults | cargo | sr | 1 | 26.250 (26.250 to 26.250) (waited-children) | 527.566 (527.566 to 527.566) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, optimized dependencies | base `d2ab354a6645` | base `d2ab354a6645` | 1 | 49.235 (49.235 to 49.235) (waited-children) | 693.309 (693.309 to 693.309) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, optimized dependencies | base `d2ab354a6645` | sr | 1 | 48.964 (48.964 to 48.964) (waited-children) | 694.090 (694.090 to 694.090) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, release | cargo | cargo | 1 | 70.775 (70.775 to 70.775) (waited-children) | 818.531 (818.531 to 818.531) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, release | cargo | sr | 1 | 69.616 (69.616 to 69.616) (waited-children) | 729.484 (729.484 to 729.484) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold check, defaults | cargo | cargo | 1 | 15.543 (15.543 to 15.543) (waited-children) | 626.762 (626.762 to 626.762) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold check, defaults | cargo | sr | 1 | 14.978 (14.978 to 14.978) (waited-children) | 492.848 (492.848 to 492.848) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold doc, defaults | cargo | cargo | 1 | 31.752 (31.752 to 31.752) (waited-children) | 645.250 (645.250 to 645.250) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold doc, defaults | cargo | sr | 1 | 24.585 (24.585 to 24.585) (waited-children) | 757.043 (757.043 to 757.043) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, 5 clients of each | cargo (separate targets) | cargo (separate targets) | 1 | 147.436 (147.436 to 147.436) (waited-children) | 3117.871 (3117.871 to 3117.871) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, 5 clients of each | cargo (separate targets) | sr | 1 | 26.408 (26.408 to 26.408) (waited-children) | 550.684 (550.684 to 550.684) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | sr (one client) | 1 | 26.172 (26.172 to 26.172) (waited-children) | 532.836 (532.836 to 532.836) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | sr | 1 | 26.408 (26.408 to 26.408) (waited-children) | 550.684 (550.684 to 550.684) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, defaults | base `d2ab354a6645` | base `d2ab354a6645` | 1 | 0.604 (0.604 to 0.604) (waited-children) | 152.105 (152.105 to 152.105) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, defaults | base `d2ab354a6645` | sr | 1 | 0.589 (0.589 to 0.589) (waited-children) | 150.488 (150.488 to 150.488) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, defaults | cargo | cargo | 1 | 1.120 (1.120 to 1.120) (waited-children) | 334.363 (334.363 to 334.363) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, defaults | cargo | sr | 1 | 0.583 (0.583 to 0.583) (waited-children) | 151.371 (151.371 to 151.371) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, optimized dependencies | base `d2ab354a6645` | base `d2ab354a6645` | 1 | 0.574 (0.574 to 0.574) (waited-children) | 144.727 (144.727 to 144.727) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, optimized dependencies | base `d2ab354a6645` | sr | 1 | 0.570 (0.570 to 0.570) (waited-children) | 142.660 (142.660 to 142.660) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, check, defaults | cargo | cargo | 1 | 0.219 (0.219 to 0.219) (waited-children) | 63.613 (63.613 to 63.613) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, check, defaults | cargo | sr | 1 | 0.174 (0.174 to 0.174) (waited-children) | 57.605 (57.605 to 57.605) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, doc, defaults | cargo | cargo | 1 | 0.722 (0.722 to 0.722) (waited-children) | 185.043 (185.043 to 185.043) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, doc, defaults | cargo | sr | 1 | 0.351 (0.351 to 0.351) (waited-children) | 89.801 (89.801 to 89.801) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep lock | cargo | cargo | 1 | 0.158 (0.158 to 0.158) (waited-children) | 29.844 (29.844 to 29.844) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep lock | cargo | sr | 1 | 0.094 (0.094 to 0.094) (waited-children) | 17.055 (17.055 to 17.055) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep prepare workspaces for affected build plans | cargo | cargo | 1 | 26.407 (26.407 to 26.407) (waited-children) | 685.359 (685.359 to 685.359) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep prepare workspaces for affected build plans | cargo | sr | 1 | 25.445 (25.445 to 25.445) (waited-children) | 535.480 (535.480 to 535.480) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | cargo | 1 | 6.735 (6.735 to 6.735) (waited-children) | 402.332 (402.332 to 402.332) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | sr | 1 | 6.350 (6.350 to 6.350) (waited-children) | 217.922 (217.922 to 217.922) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | cargo | 1 | 25.649 (25.649 to 25.649) (waited-children) | 693.703 (693.703 to 693.703) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | sr | 1 | 25.300 (25.300 to 25.300) (waited-children) | 525.461 (525.461 to 525.461) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | cargo | 1 | 5.341 (5.341 to 5.341) (waited-children) | 400.805 (400.805 to 400.805) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | sr | 1 | 4.926 (4.926 to 4.926) (waited-children) | 218.922 (218.922 to 218.922) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | cargo | 1 | 5.869 (5.869 to 5.869) (waited-children) | 403.223 (403.223 to 403.223) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | sr | 1 | 5.392 (5.392 to 5.392) (waited-children) | 217.816 (217.816 to 217.816) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | cargo | 1 | 1.309 (1.309 to 1.309) (waited-children) | 338.965 (338.965 to 338.965) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | sr | 1 | 0.817 (0.817 to 0.817) (waited-children) | 156.895 (156.895 to 156.895) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | cargo | 1 | 5.066 (5.066 to 5.066) (waited-children) | 394.246 (394.246 to 394.246) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | sr | 1 | 4.674 (4.674 to 4.674) (waited-children) | 217.500 (217.500 to 217.500) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | cargo | 1 | 1.160 (1.160 to 1.160) (waited-children) | 338.352 (338.352 to 338.352) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | sr | 1 | 0.614 (0.614 to 0.614) (waited-children) | 154.480 (154.480 to 154.480) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | cargo | 1 | 1.134 (1.134 to 1.134) (waited-children) | 339.539 (339.539 to 339.539) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | sr | 1 | 0.615 (0.615 to 0.615) (waited-children) | 154.844 (154.844 to 154.844) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | cargo | 1 | 22.208 (22.208 to 22.208) (waited-children) | 506.465 (506.465 to 506.465) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | sr | 1 | 21.766 (21.766 to 21.766) (waited-children) | 520.539 (520.539 to 520.539) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | cargo | 1 | 1.181 (1.181 to 1.181) (waited-children) | 344.270 (344.270 to 344.270) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | sr | 1 | 0.639 (0.639 to 0.639) (waited-children) | 161.273 (161.273 to 161.273) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay total | cargo | cargo | 1 | 75.650 (75.650 to 75.650) (waited-children) | 693.703 (693.703 to 693.703) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay total | cargo | sr | 1 | 71.092 (71.092 to 71.092) (waited-children) | 525.461 (525.461 to 525.461) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep signature edit | cargo | cargo | 1 | 1.489 (1.489 to 1.489) (waited-children) | 345.793 (345.793 to 345.793) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep signature edit | cargo | sr | 1 | 0.983 (0.983 to 0.983) (waited-children) | 163.574 (163.574 to 163.574) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm affected build plan, explanation off / on | sr plan | sr plan | 1 | 0.038 (0.038 to 0.038) (waited-children) | 1.914 (1.914 to 1.914) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm affected build plan, explanation off / on | sr plan | sr | 1 | 0.038 (0.038 to 0.038) (waited-children) | 2.457 (2.457 to 2.457) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm doc, defaults | cargo | cargo | 1 | 0.066 (0.066 to 0.066) (waited-children) | 10.289 (10.289 to 10.289) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm doc, defaults | cargo | sr | 1 | 0.007 (0.007 to 0.007) (waited-children) | 1.613 (1.613 to 1.613) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, defaults | base `d2ab354a6645` | base `d2ab354a6645` | 1 | 0.007 (0.007 to 0.007) (waited-children) | 1.840 (1.840 to 1.840) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, defaults | base `d2ab354a6645` | sr | 1 | 0.007 (0.007 to 0.007) (waited-children) | 1.754 (1.754 to 1.754) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, defaults | cargo | cargo | 1 | 0.058 (0.058 to 0.058) (waited-children) | 8.184 (8.184 to 8.184) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, defaults | cargo | sr | 1 | 0.007 (0.007 to 0.007) (waited-children) | 1.723 (1.723 to 1.723) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, optimized dependencies | base `d2ab354a6645` | base `d2ab354a6645` | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.777 (1.777 to 1.777) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, optimized dependencies | base `d2ab354a6645` | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.766 (1.766 to 1.766) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op check, defaults | cargo | cargo | 1 | 0.059 (0.059 to 0.059) (waited-children) | 6.934 (6.934 to 6.934) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op check, defaults | cargo | sr | 1 | 0.007 (0.007 to 0.007) (waited-children) | 1.715 (1.715 to 1.715) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1 build | cargo | cargo | 1 | 26.879 (26.879 to 26.879) (waited-children) | 633.762 (633.762 to 633.762) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1 build | cargo | sr | 1 | 26.115 (26.115 to 26.115) (waited-children) | 546.480 (546.480 to 546.480) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1, branch switch to a built commit | cargo | cargo | 1 | 1.170 (1.170 to 1.170) (waited-children) | 336.477 (336.477 to 336.477) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1, branch switch to a built commit | cargo | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.848 (1.848 to 1.848) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1, build from an empty target/ | cargo | cargo | 1 | 26.643 (26.643 to 26.643) (waited-children) | 661.938 (661.938 to 661.938) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1, build from an empty target/ | cargo | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.824 (1.824 to 1.824) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2 build | cargo | cargo | 1 | 26.538 (26.538 to 26.538) (waited-children) | 671.551 (671.551 to 671.551) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2 build | cargo | sr | 1 | 0.046 (0.046 to 0.046) (waited-children) | 3.590 (3.590 to 3.590) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, edit again | cargo | cargo | 1 | 1.160 (1.160 to 1.160) (waited-children) | 333.984 (333.984 to 333.984) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, edit again | cargo | sr | 1 | 0.588 (0.588 to 0.588) (waited-children) | 151.648 (151.648 to 151.648) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, first edit in a new worktree | cargo | cargo | 1 | 1.139 (1.139 to 1.139) (waited-children) | 335.656 (335.656 to 335.656) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, first edit in a new worktree | cargo | sr | 1 | 0.705 (0.705 to 0.705) (waited-children) | 153.609 (153.609 to 153.609) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, undo | cargo | cargo | 1 | 1.161 (1.161 to 1.161) (waited-children) | 333.836 (333.836 to 333.836) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, undo | cargo | sr | 1 | 0.014 (0.014 to 0.014) (waited-children) | 1.836 (1.836 to 1.836) | linux-anonymous-shared-swap-sample, 25 ms |
| semver cold coverage, defaults | cargo | cargo | 1 | 31.694 (31.694 to 31.694) (waited-children) | 689.504 (689.504 to 689.504) | linux-anonymous-shared-swap-sample, 25 ms |
| semver cold coverage, defaults | cargo | sr | 1 | 31.003 (31.003 to 31.003) (waited-children) | 586.688 (586.688 to 586.688) | linux-anonymous-shared-swap-sample, 25 ms |
| semver cold test, defaults | cargo | cargo | 1 | 33.037 (33.037 to 33.037) (waited-children) | 720.250 (720.250 to 720.250) | linux-anonymous-shared-swap-sample, 25 ms |
| semver cold test, defaults | cargo | sr | 1 | 32.288 (32.288 to 32.288) (waited-children) | 621.359 (621.359 to 621.359) | linux-anonymous-shared-swap-sample, 25 ms |
| semver edit, coverage, defaults | cargo | cargo | 1 | 2.391 (2.391 to 2.391) (waited-children) | 399.891 (399.891 to 399.891) | linux-anonymous-shared-swap-sample, 25 ms |
| semver edit, coverage, defaults | cargo | sr | 1 | 0.905 (0.905 to 0.905) (waited-children) | 109.312 (109.312 to 109.312) | linux-anonymous-shared-swap-sample, 25 ms |
| semver edit, test, defaults | cargo | cargo | 1 | 1.680 (1.680 to 1.680) (waited-children) | 452.617 (452.617 to 452.617) | linux-anonymous-shared-swap-sample, 25 ms |
| semver edit, test, defaults | cargo | sr | 1 | 1.346 (1.346 to 1.346) (waited-children) | 249.289 (249.289 to 249.289) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm coverage, defaults | cargo | cargo | 1 | 2.374 (2.374 to 2.374) (waited-children) | 380.516 (380.516 to 380.516) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm coverage, defaults | cargo | sr | 1 | 0.306 (0.306 to 0.306) (waited-children) | 11.629 (11.629 to 11.629) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm test with no reuse, defaults | cargo | cargo | 1 | 0.664 (0.664 to 0.664) (waited-children) | 309.203 (309.203 to 309.203) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm test with no reuse, defaults | cargo | sr | 1 | 0.734 (0.734 to 0.734) (waited-children) | 296.391 (296.391 to 296.391) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm test, defaults | cargo | cargo | 1 | 0.669 (0.669 to 0.669) (waited-children) | 327.668 (327.668 to 327.668) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm test, defaults | cargo | sr | 1 | 0.046 (0.046 to 0.046) (waited-children) | 2.824 (2.824 to 2.824) | linux-anonymous-shared-swap-sample, 25 ms |

### observer control

| Measure | Against | Turns | Wall ratio | CPU ratio | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep cold, five clients, collector off / on | collector off | 1 | 0.989 (0.989 to 0.989) | 0.997 (0.997 to 0.997) | - | inconclusive at 1% CPU |
| ripgrep cold, one client, collector off / on | collector off | 1 | 0.960 (0.960 to 0.960) | 1.001 (1.001 to 1.001) | - | inconclusive at 1% CPU |
| ripgrep warm no-op, collector off / on | collector off | 1 | 1.278 (1.278 to 1.278) | 1.268 (1.268 to 1.268) | - | inconclusive at 1% CPU |


| Measure | Against | Tool | Trials | CPU seconds, median (range) | Peak MiB, median (range) | Memory measure |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep cold, five clients, collector off / on | collector off | collector off | 1 | 26.670 (26.670 to 26.670) (waited-children) | unavailable | — |
| ripgrep cold, five clients, collector off / on | collector off | collector on | 1 | 26.738 (26.738 to 26.738) (waited-children) | 532.715 (532.715 to 532.715) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, one client, collector off / on | collector off | collector off | 1 | 26.228 (26.228 to 26.228) (waited-children) | unavailable | — |
| ripgrep cold, one client, collector off / on | collector off | collector on | 1 | 26.204 (26.204 to 26.204) (waited-children) | 530.633 (530.633 to 530.633) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op, collector off / on | collector off | collector off | 1 | 0.007 (0.007 to 0.007) (waited-children) | unavailable | — |
| ripgrep warm no-op, collector off / on | collector off | collector on | 1 | 0.005 (0.005 to 0.005) (waited-children) | 1.926 (1.926 to 1.926) | linux-anonymous-shared-swap-sample, 25 ms |

### Bytes

| Workload | Mode | Against | Logical, against / sr | Allocated, against / sr | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep worktree workload, bytes | equal work | cargo | 1.115 | 1.095 | 2 | miss |
| ripgrep worktree workload, bytes, physical bytes including home | equal work | cargo | 1.214 | 1.202 | - | published |

## linux-x64 at [888d0934acfcb45a108f1c474d3f870c1d3d8aa7](https://github.com/rebasedinc/subrosa/commit/888d0934acfcb45a108f1c474d3f870c1d3d8aa7)

Candidate binary (BLAKE3) `9fa28d20ab284758646cf81da4a080f56d890ec8164e946bfca68c4be4b6516c`

[Raw trials](<./linux-x64/lab.jsonl>)

- cargo 1.102.0-nightly (39eba940b 2026-11-27)
- cargo-llvm-cov 0.9.2
- subrosa 0.1.0 (888d0934acfcb45a108f1c474d3f870c1d3d8aa7)

### equal work

| Measure | Against | Turns | Wall ratio | CPU ratio | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep body edit | cargo | 1 | 0.999 (0.999 to 0.999) | 1.029 (1.029 to 1.029) | 1 | miss |
| ripgrep clean rebuild, defaults | base `9fa28d20ab28` | 1 | 0.873 (0.873 to 0.873) | 1.003 (1.003 to 1.003) | 1 | inconclusive |
| ripgrep clean rebuild, defaults | cargo | 1 | 732.929 (732.929 to 732.929) | 2839.220 (2839.220 to 2839.220) | - | published |
| ripgrep clean rebuild, optimized dependencies | base `9fa28d20ab28` | 1 | 1.120 (1.120 to 1.120) | 1.029 (1.029 to 1.029) | 1 | inconclusive |
| ripgrep cold build, defaults | base `9fa28d20ab28` | 1 | 1.001 (1.001 to 1.001) | 1.005 (1.005 to 1.005) | 1 | inconclusive |
| ripgrep cold build, defaults | cargo | 1 | 1.050 (1.050 to 1.050) | 0.979 (0.979 to 0.979) | 1 | pass |
| ripgrep cold build, optimized dependencies | base `9fa28d20ab28` | 1 | 0.996 (0.996 to 0.996) | 1.015 (1.015 to 1.015) | 1 | inconclusive |
| ripgrep cold build, release | cargo | 1 | 0.990 (0.990 to 0.990) | 0.986 (0.986 to 0.986) | - | published |
| ripgrep cold check, defaults | cargo | 1 | 1.066 (1.066 to 1.066) | 1.013 (1.013 to 1.013) | 1 | pass |
| ripgrep cold doc, defaults | cargo | 1 | 1.547 (1.547 to 1.547) | 1.231 (1.231 to 1.231) | 1 | pass |
| ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 4.171 (4.171 to 4.171) | 5.920 (5.920 to 5.920) | 1 | pass |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 1.011 (1.011 to 1.011) | 1.025 (1.025 to 1.025) | - | published |
| ripgrep edit, build, defaults | base `9fa28d20ab28` | 1 | 1.052 (1.052 to 1.052) | 1.008 (1.008 to 1.008) | 1 | inconclusive |
| ripgrep edit, build, defaults | cargo | 1 | 1.017 (1.017 to 1.017) | 1.036 (1.036 to 1.036) | 1 | pass |
| ripgrep edit, build, optimized dependencies | base `9fa28d20ab28` | 1 | 1.200 (1.200 to 1.200) | 1.066 (1.066 to 1.066) | 1 | inconclusive |
| ripgrep edit, check, defaults | cargo | 1 | 1.350 (1.350 to 1.350) | 1.331 (1.331 to 1.331) | 1 | pass |
| ripgrep edit, doc, defaults | cargo | 1 | 2.180 (2.180 to 2.180) | 2.062 (2.062 to 2.062) | 1 | pass |
| ripgrep lock | cargo | 1 | 1.840 (1.840 to 1.840) | 1.746 (1.746 to 1.746) | 1 | pass |
| ripgrep prepare workspaces for affected build plans | cargo | 1 | 0.996 (0.996 to 0.996) | 0.971 (0.971 to 0.971) | - | published |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 0.996 (0.996 to 0.996) | 0.984 (0.984 to 0.984) | - | published |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 1.002 (1.002 to 1.002) | 0.975 (0.975 to 0.975) | - | published |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 1.001 (1.001 to 1.001) | 0.984 (0.984 to 0.984) | - | published |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 1.020 (1.020 to 1.020) | 0.989 (0.989 to 0.989) | - | published |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 0.958 (0.958 to 0.958) | 0.966 (0.966 to 0.966) | - | published |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 0.969 (0.969 to 0.969) | 0.975 (0.975 to 0.975) | - | published |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 0.989 (0.989 to 0.989) | 0.989 (0.989 to 0.989) | - | published |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 0.972 (0.972 to 0.972) | 1.006 (1.006 to 1.006) | - | published |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 1.015 (1.015 to 1.015) | 0.966 (0.966 to 0.966) | - | published |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 1.026 (1.026 to 1.026) | 1.035 (1.035 to 1.035) | - | published |
| ripgrep replay total | cargo | 1 | 1.002 (1.002 to 1.002) | 0.976 (0.976 to 0.976) | - | published |
| ripgrep signature edit | cargo | 1 | 1.005 (1.005 to 1.005) | 1.008 (1.008 to 1.008) | 1 | pass |
| ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 1.028 (1.028 to 1.028) | 0.989 (0.989 to 0.989) | - | published |
| ripgrep warm doc, defaults | cargo | 1 | 11.740 (11.740 to 11.740) | 10.404 (10.404 to 10.404) | 1 | pass |
| ripgrep warm no-op build, defaults | base `9fa28d20ab28` | 1 | 0.903 (0.903 to 0.903) | 1.022 (1.022 to 1.022) | 1 | inconclusive |
| ripgrep warm no-op build, defaults | cargo | 1 | 7.577 (7.577 to 7.577) | 8.109 (8.109 to 8.109) | 10 | miss |
| ripgrep warm no-op build, optimized dependencies | base `9fa28d20ab28` | 1 | 0.978 (0.978 to 0.978) | 1.022 (1.022 to 1.022) | 1 | inconclusive |
| ripgrep warm no-op check, defaults | cargo | 1 | 8.098 (8.098 to 8.098) | 8.919 (8.919 to 8.919) | 10 | miss |
| ripgrep worktree 1 build | cargo | 1 | 1.021 (1.021 to 1.021) | 0.977 (0.977 to 0.977) | - | published |
| ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 49.127 (49.127 to 49.127) | 65.829 (65.829 to 65.829) | 10 | pass |
| ripgrep worktree 1, build from an empty target/ | cargo | 1 | 710.207 (710.207 to 710.207) | 2768.457 (2768.457 to 2768.457) | - | published |
| ripgrep worktree 2 build | cargo | 1 | 120.339 (120.339 to 120.339) | 578.134 (578.134 to 578.134) | 10 | pass |
| ripgrep worktree 2, edit again | cargo | 1 | 1.063 (1.063 to 1.063) | 1.069 (1.069 to 1.069) | 1 | pass |
| ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 0.935 (0.935 to 0.935) | 0.876 (0.876 to 0.876) | 1 | miss |
| ripgrep worktree 2, undo | cargo | 1 | 23.407 (23.407 to 23.407) | 33.623 (33.623 to 33.623) | 1 | pass |
| semver cold coverage, defaults | cargo | 1 | 1.011 (1.011 to 1.011) | 0.990 (0.990 to 0.990) | 1 | pass |
| semver cold test, defaults | cargo | 1 | 0.953 (0.953 to 0.953) | 0.942 (0.942 to 0.942) | 1 | miss |
| semver edit, coverage, defaults | cargo | 1 | 2.083 (2.083 to 2.083) | 2.031 (2.031 to 2.031) | 1 | pass |
| semver edit, test, defaults | cargo | 1 | 0.794 (0.794 to 0.794) | 0.723 (0.723 to 0.723) | 1 | miss |
| semver warm coverage, defaults | cargo | 1 | 4.291 (4.291 to 4.291) | 6.434 (6.434 to 6.434) | 1 | pass |
| semver warm test with no reuse, defaults | cargo | 1 | 1.585 (1.585 to 1.585) | 0.890 (0.890 to 0.890) | 1 | pass |
| semver warm test, defaults | cargo | 1 | 6.756 (6.756 to 6.756) | 14.682 (14.682 to 14.682) | 1 | pass |

Geometric mean of the median wall ratios of the gates against base `9fa28d20ab28`: 1.011 (8 gates)
Geometric mean of the median wall ratios of the gates against cargo: 2.830 (24 gates)
Geometric mean of the median wall ratios of the gates against cargo (separate targets): 4.171 (1 gates)

| Measure | Against | Tool | Trials | CPU seconds, median (range) | Peak MiB, median (range) | Memory measure |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep body edit | cargo | cargo | 1 | 0.634 (0.634 to 0.634) (waited-children) | 127.277 (127.277 to 127.277) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep body edit | cargo | sr | 1 | 0.616 (0.616 to 0.616) (waited-children) | 140.398 (140.398 to 140.398) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, defaults | base `9fa28d20ab28` | base `9fa28d20ab28` | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.449 (1.449 to 1.449) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, defaults | base `9fa28d20ab28` | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 0.727 (0.727 to 0.727) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, defaults | cargo | cargo | 1 | 26.646 (26.646 to 26.646) (waited-children) | 577.426 (577.426 to 577.426) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, defaults | cargo | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.867 (1.867 to 1.867) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, optimized dependencies | base `9fa28d20ab28` | base `9fa28d20ab28` | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.875 (1.875 to 1.875) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep clean rebuild, optimized dependencies | base `9fa28d20ab28` | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.852 (1.852 to 1.852) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, defaults | base `9fa28d20ab28` | base `9fa28d20ab28` | 1 | 28.206 (28.206 to 28.206) (waited-children) | 511.637 (511.637 to 511.637) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, defaults | base `9fa28d20ab28` | sr | 1 | 28.066 (28.066 to 28.066) (waited-children) | 566.887 (566.887 to 566.887) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, defaults | cargo | cargo | 1 | 27.052 (27.052 to 27.052) (waited-children) | 632.801 (632.801 to 632.801) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, defaults | cargo | sr | 1 | 27.619 (27.619 to 27.619) (waited-children) | 470.527 (470.527 to 470.527) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, optimized dependencies | base `9fa28d20ab28` | base `9fa28d20ab28` | 1 | 57.045 (57.045 to 57.045) (waited-children) | 658.188 (658.188 to 658.188) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, optimized dependencies | base `9fa28d20ab28` | sr | 1 | 56.209 (56.209 to 56.209) (waited-children) | 654.371 (654.371 to 654.371) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, release | cargo | cargo | 1 | 80.768 (80.768 to 80.768) (waited-children) | 810.004 (810.004 to 810.004) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold build, release | cargo | sr | 1 | 81.897 (81.897 to 81.897) (waited-children) | 783.285 (783.285 to 783.285) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold check, defaults | cargo | cargo | 1 | 15.727 (15.727 to 15.727) (waited-children) | 592.785 (592.785 to 592.785) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold check, defaults | cargo | sr | 1 | 15.528 (15.528 to 15.528) (waited-children) | 390.320 (390.320 to 390.320) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold doc, defaults | cargo | cargo | 1 | 33.093 (33.093 to 33.093) (waited-children) | 576.750 (576.750 to 576.750) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold doc, defaults | cargo | sr | 1 | 26.882 (26.882 to 26.882) (waited-children) | 650.477 (650.477 to 650.477) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, 5 clients of each | cargo (separate targets) | cargo (separate targets) | 1 | 159.184 (159.184 to 159.184) (waited-children) | 2681.348 (2681.348 to 2681.348) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, 5 clients of each | cargo (separate targets) | sr | 1 | 26.887 (26.887 to 26.887) (waited-children) | 538.785 (538.785 to 538.785) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | sr (one client) | 1 | 27.569 (27.569 to 27.569) (waited-children) | 532.078 (532.078 to 532.078) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | sr | 1 | 26.887 (26.887 to 26.887) (waited-children) | 538.785 (538.785 to 538.785) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, defaults | base `9fa28d20ab28` | base `9fa28d20ab28` | 1 | 0.558 (0.558 to 0.558) (waited-children) | 127.469 (127.469 to 127.469) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, defaults | base `9fa28d20ab28` | sr | 1 | 0.553 (0.553 to 0.553) (waited-children) | 116.785 (116.785 to 116.785) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, defaults | cargo | cargo | 1 | 0.591 (0.591 to 0.591) (waited-children) | 133.492 (133.492 to 133.492) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, defaults | cargo | sr | 1 | 0.571 (0.571 to 0.571) (waited-children) | 127.984 (127.984 to 127.984) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, optimized dependencies | base `9fa28d20ab28` | base `9fa28d20ab28` | 1 | 0.570 (0.570 to 0.570) (waited-children) | 126.266 (126.266 to 126.266) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, build, optimized dependencies | base `9fa28d20ab28` | sr | 1 | 0.535 (0.535 to 0.535) (waited-children) | 111.363 (111.363 to 111.363) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, check, defaults | cargo | cargo | 1 | 0.203 (0.203 to 0.203) (waited-children) | 52.379 (52.379 to 52.379) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, check, defaults | cargo | sr | 1 | 0.153 (0.153 to 0.153) (waited-children) | 45.188 (45.188 to 45.188) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, doc, defaults | cargo | cargo | 1 | 0.752 (0.752 to 0.752) (waited-children) | 173.344 (173.344 to 173.344) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep edit, doc, defaults | cargo | sr | 1 | 0.364 (0.364 to 0.364) (waited-children) | 79.438 (79.438 to 79.438) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep lock | cargo | cargo | 1 | 0.185 (0.185 to 0.185) (waited-children) | 29.777 (29.777 to 29.777) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep lock | cargo | sr | 1 | 0.106 (0.106 to 0.106) (waited-children) | 17.832 (17.832 to 17.832) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep prepare workspaces for affected build plans | cargo | cargo | 1 | 27.139 (27.139 to 27.139) (waited-children) | 650.715 (650.715 to 650.715) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep prepare workspaces for affected build plans | cargo | sr | 1 | 27.949 (27.949 to 27.949) (waited-children) | 536.453 (536.453 to 536.453) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | cargo | 1 | 6.151 (6.151 to 6.151) (waited-children) | 204.590 (204.590 to 204.590) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | sr | 1 | 6.249 (6.249 to 6.249) (waited-children) | 187.477 (187.477 to 187.477) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | cargo | 1 | 25.778 (25.778 to 25.778) (waited-children) | 642.582 (642.582 to 642.582) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | sr | 1 | 26.427 (26.427 to 26.427) (waited-children) | 531.812 (531.812 to 531.812) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | cargo | 1 | 4.841 (4.841 to 4.841) (waited-children) | 206.367 (206.367 to 206.367) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | sr | 1 | 4.921 (4.921 to 4.921) (waited-children) | 203.090 (203.090 to 203.090) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | cargo | 1 | 5.362 (5.362 to 5.362) (waited-children) | 206.348 (206.348 to 206.348) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | sr | 1 | 5.420 (5.420 to 5.420) (waited-children) | 194.801 (194.801 to 194.801) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | cargo | 1 | 0.772 (0.772 to 0.772) (waited-children) | 132.266 (132.266 to 132.266) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | sr | 1 | 0.800 (0.800 to 0.800) (waited-children) | 132.133 (132.133 to 132.133) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | cargo | 1 | 4.482 (4.482 to 4.482) (waited-children) | 205.234 (205.234 to 205.234) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | sr | 1 | 4.598 (4.598 to 4.598) (waited-children) | 195.699 (195.699 to 195.699) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | cargo | 1 | 0.595 (0.595 to 0.595) (waited-children) | 137.238 (137.238 to 137.238) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | sr | 1 | 0.602 (0.602 to 0.602) (waited-children) | 127.004 (127.004 to 127.004) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | cargo | 1 | 0.612 (0.612 to 0.612) (waited-children) | 137.609 (137.609 to 137.609) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | sr | 1 | 0.608 (0.608 to 0.608) (waited-children) | 128.336 (128.336 to 128.336) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | cargo | 1 | 22.427 (22.427 to 22.427) (waited-children) | 472.246 (472.246 to 472.246) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | sr | 1 | 23.205 (23.205 to 23.205) (waited-children) | 454.348 (454.348 to 454.348) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | cargo | 1 | 0.655 (0.655 to 0.655) (waited-children) | 140.777 (140.777 to 140.777) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | sr | 1 | 0.633 (0.633 to 0.633) (waited-children) | 122.648 (122.648 to 122.648) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay total | cargo | cargo | 1 | 71.675 (71.675 to 71.675) (waited-children) | 642.582 (642.582 to 642.582) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep replay total | cargo | sr | 1 | 73.464 (73.464 to 73.464) (waited-children) | 531.812 (531.812 to 531.812) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep signature edit | cargo | cargo | 1 | 0.945 (0.945 to 0.945) (waited-children) | 145.699 (145.699 to 145.699) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep signature edit | cargo | sr | 1 | 0.938 (0.938 to 0.938) (waited-children) | 139.082 (139.082 to 139.082) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm affected build plan, explanation off / on | sr plan | sr plan | 1 | 0.037 (0.037 to 0.037) (waited-children) | 2.137 (2.137 to 2.137) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm affected build plan, explanation off / on | sr plan | sr | 1 | 0.037 (0.037 to 0.037) (waited-children) | 2.297 (2.297 to 2.297) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm doc, defaults | cargo | cargo | 1 | 0.077 (0.077 to 0.077) (waited-children) | 10.340 (10.340 to 10.340) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm doc, defaults | cargo | sr | 1 | 0.007 (0.007 to 0.007) (waited-children) | 0.754 (0.754 to 0.754) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, defaults | base `9fa28d20ab28` | base `9fa28d20ab28` | 1 | 0.007 (0.007 to 0.007) (waited-children) | 1.812 (1.812 to 1.812) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, defaults | base `9fa28d20ab28` | sr | 1 | 0.007 (0.007 to 0.007) (waited-children) | 1.816 (1.816 to 1.816) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, defaults | cargo | cargo | 1 | 0.061 (0.061 to 0.061) (waited-children) | 4.281 (4.281 to 4.281) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, defaults | cargo | sr | 1 | 0.008 (0.008 to 0.008) (waited-children) | 1.691 (1.691 to 1.691) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, optimized dependencies | base `9fa28d20ab28` | base `9fa28d20ab28` | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.832 (1.832 to 1.832) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op build, optimized dependencies | base `9fa28d20ab28` | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.871 (1.871 to 1.871) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op check, defaults | cargo | cargo | 1 | 0.063 (0.063 to 0.063) (waited-children) | 4.098 (4.098 to 4.098) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op check, defaults | cargo | sr | 1 | 0.007 (0.007 to 0.007) (waited-children) | 1.824 (1.824 to 1.824) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1 build | cargo | cargo | 1 | 26.947 (26.947 to 26.947) (waited-children) | 616.082 (616.082 to 616.082) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1 build | cargo | sr | 1 | 27.594 (27.594 to 27.594) (waited-children) | 483.312 (483.312 to 483.312) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1, branch switch to a built commit | cargo | cargo | 1 | 0.591 (0.591 to 0.591) (waited-children) | 138.828 (138.828 to 138.828) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1, branch switch to a built commit | cargo | sr | 1 | 0.009 (0.009 to 0.009) (waited-children) | 1.805 (1.805 to 1.805) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1, build from an empty target/ | cargo | cargo | 1 | 26.439 (26.439 to 26.439) (waited-children) | 575.223 (575.223 to 575.223) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 1, build from an empty target/ | cargo | sr | 1 | 0.010 (0.010 to 0.010) (waited-children) | 1.785 (1.785 to 1.785) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2 build | cargo | cargo | 1 | 26.275 (26.275 to 26.275) (waited-children) | 659.438 (659.438 to 659.438) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2 build | cargo | sr | 1 | 0.045 (0.045 to 0.045) (waited-children) | 4.082 (4.082 to 4.082) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, edit again | cargo | cargo | 1 | 0.557 (0.557 to 0.557) (waited-children) | 134.113 (134.113 to 134.113) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, edit again | cargo | sr | 1 | 0.521 (0.521 to 0.521) (waited-children) | 136.441 (136.441 to 136.441) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, first edit in a new worktree | cargo | cargo | 1 | 0.565 (0.565 to 0.565) (waited-children) | 135.363 (135.363 to 135.363) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, first edit in a new worktree | cargo | sr | 1 | 0.645 (0.645 to 0.645) (waited-children) | 125.738 (125.738 to 125.738) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, undo | cargo | cargo | 1 | 0.569 (0.569 to 0.569) (waited-children) | 130.277 (130.277 to 130.277) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep worktree 2, undo | cargo | sr | 1 | 0.017 (0.017 to 0.017) (waited-children) | 1.625 (1.625 to 1.625) | linux-anonymous-shared-swap-sample, 25 ms |
| semver cold coverage, defaults | cargo | cargo | 1 | 33.559 (33.559 to 33.559) (waited-children) | 688.445 (688.445 to 688.445) | linux-anonymous-shared-swap-sample, 25 ms |
| semver cold coverage, defaults | cargo | sr | 1 | 33.881 (33.881 to 33.881) (waited-children) | 581.059 (581.059 to 581.059) | linux-anonymous-shared-swap-sample, 25 ms |
| semver cold test, defaults | cargo | cargo | 1 | 32.295 (32.295 to 32.295) (waited-children) | 736.961 (736.961 to 736.961) | linux-anonymous-shared-swap-sample, 25 ms |
| semver cold test, defaults | cargo | sr | 1 | 34.286 (34.286 to 34.286) (waited-children) | 573.352 (573.352 to 573.352) | linux-anonymous-shared-swap-sample, 25 ms |
| semver edit, coverage, defaults | cargo | cargo | 1 | 1.857 (1.857 to 1.857) (waited-children) | 107.891 (107.891 to 107.891) | linux-anonymous-shared-swap-sample, 25 ms |
| semver edit, coverage, defaults | cargo | sr | 1 | 0.914 (0.914 to 0.914) (waited-children) | 98.082 (98.082 to 98.082) | linux-anonymous-shared-swap-sample, 25 ms |
| semver edit, test, defaults | cargo | cargo | 1 | 0.940 (0.940 to 0.940) (waited-children) | 125.184 (125.184 to 125.184) | linux-anonymous-shared-swap-sample, 25 ms |
| semver edit, test, defaults | cargo | sr | 1 | 1.301 (1.301 to 1.301) (waited-children) | 186.098 (186.098 to 186.098) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm coverage, defaults | cargo | cargo | 1 | 1.857 (1.857 to 1.857) (waited-children) | 116.168 (116.168 to 116.168) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm coverage, defaults | cargo | sr | 1 | 0.289 (0.289 to 0.289) (waited-children) | 9.219 (9.219 to 9.219) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm test with no reuse, defaults | cargo | cargo | 1 | 0.411 (0.411 to 0.411) (waited-children) | 98.602 (98.602 to 98.602) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm test with no reuse, defaults | cargo | sr | 1 | 0.461 (0.461 to 0.461) (waited-children) | 72.133 (72.133 to 72.133) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm test, defaults | cargo | cargo | 1 | 0.415 (0.415 to 0.415) (waited-children) | 107.559 (107.559 to 107.559) | linux-anonymous-shared-swap-sample, 25 ms |
| semver warm test, defaults | cargo | sr | 1 | 0.028 (0.028 to 0.028) (waited-children) | 1.738 (1.738 to 1.738) | linux-anonymous-shared-swap-sample, 25 ms |

### observer control

| Measure | Against | Turns | Wall ratio | CPU ratio | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep cold, five clients, collector off / on | collector off | 1 | 1.010 (1.010 to 1.010) | 1.033 (1.033 to 1.033) | - | inconclusive at 1% CPU |
| ripgrep cold, one client, collector off / on | collector off | 1 | 1.001 (1.001 to 1.001) | 1.024 (1.024 to 1.024) | - | inconclusive at 1% CPU |
| ripgrep warm no-op, collector off / on | collector off | 1 | 1.222 (1.222 to 1.222) | 1.210 (1.210 to 1.210) | - | inconclusive at 1% CPU |


| Measure | Against | Tool | Trials | CPU seconds, median (range) | Peak MiB, median (range) | Memory measure |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep cold, five clients, collector off / on | collector off | collector off | 1 | 27.452 (27.452 to 27.452) (waited-children) | unavailable | — |
| ripgrep cold, five clients, collector off / on | collector off | collector on | 1 | 26.571 (26.571 to 26.571) (waited-children) | 472.105 (472.105 to 472.105) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep cold, one client, collector off / on | collector off | collector off | 1 | 27.973 (27.973 to 27.973) (waited-children) | unavailable | — |
| ripgrep cold, one client, collector off / on | collector off | collector on | 1 | 27.322 (27.322 to 27.322) (waited-children) | 459.145 (459.145 to 459.145) | linux-anonymous-shared-swap-sample, 25 ms |
| ripgrep warm no-op, collector off / on | collector off | collector off | 1 | 0.007 (0.007 to 0.007) (waited-children) | unavailable | — |
| ripgrep warm no-op, collector off / on | collector off | collector on | 1 | 0.006 (0.006 to 0.006) (waited-children) | 2.008 (2.008 to 2.008) | linux-anonymous-shared-swap-sample, 25 ms |

### Bytes

| Workload | Mode | Against | Logical, against / sr | Allocated, against / sr | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep worktree workload, bytes | equal work | cargo | 1.116 | 1.099 | 2 | miss |
| ripgrep worktree workload, bytes, physical bytes including home | equal work | cargo | 1.215 | 1.206 | - | published |

## macos at [888d0934acfcb45a108f1c474d3f870c1d3d8aa7](https://github.com/rebasedinc/subrosa/commit/888d0934acfcb45a108f1c474d3f870c1d3d8aa7)

Candidate binary (BLAKE3) `b1b608a6e7b3347414ea84582e3f6ca3d287197b967da1133eb7fee3a32fc65a`

[Raw trials](<./macos/lab.jsonl>)

- cargo 1.102.0-nightly (39eba940b 2026-11-27)
- cargo-llvm-cov 0.9.2
- subrosa 0.1.0

### equal work

| Measure | Against | Turns | Wall ratio | CPU ratio | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep body edit | cargo | 1 | 1.094 (1.094 to 1.094) | 1.042 (1.042 to 1.042) | 1 | pass |
| ripgrep clean rebuild, defaults | cargo | 1 | 365.754 (365.754 to 365.754) | 2168.197 (2168.197 to 2168.197) | - | published |
| ripgrep cold build, defaults | cargo | 1 | 1.272 (1.272 to 1.272) | 0.922 (0.922 to 0.922) | 1 | pass |
| ripgrep cold build, release | cargo | 1 | 0.873 (0.873 to 0.873) | 0.992 (0.992 to 0.992) | - | published |
| ripgrep cold check, defaults | cargo | 1 | 1.495 (1.495 to 1.495) | 0.967 (0.967 to 0.967) | 1 | pass |
| ripgrep cold doc, defaults | cargo | 1 | 1.606 (1.606 to 1.606) | 1.116 (1.116 to 1.116) | 1 | pass |
| ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 2.636 (2.636 to 2.636) | 4.874 (4.874 to 4.874) | 1 | pass |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 0.996 (0.996 to 0.996) | 0.967 (0.967 to 0.967) | - | published |
| ripgrep edit, build, defaults | cargo | 1 | 1.103 (1.103 to 1.103) | 1.051 (1.051 to 1.051) | 1 | pass |
| ripgrep edit, check, defaults | cargo | 1 | 1.812 (1.812 to 1.812) | 1.768 (1.768 to 1.768) | 1 | pass |
| ripgrep edit, doc, defaults | cargo | 1 | 2.361 (2.361 to 2.361) | 2.210 (2.210 to 2.210) | 1 | pass |
| ripgrep lock | cargo | 1 | 1.264 (1.264 to 1.264) | 1.766 (1.766 to 1.766) | 1 | pass |
| ripgrep prepare workspaces for affected build plans | cargo | 1 | 1.438 (1.438 to 1.438) | 0.912 (0.912 to 0.912) | - | published |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 1.006 (1.006 to 1.006) | 0.947 (0.947 to 0.947) | - | published |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 1.030 (1.030 to 1.030) | 0.915 (0.915 to 0.915) | - | published |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 0.995 (0.995 to 0.995) | 0.959 (0.959 to 0.959) | - | published |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 1.011 (1.011 to 1.011) | 0.962 (0.962 to 0.962) | - | published |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 1.029 (1.029 to 1.029) | 1.001 (1.001 to 1.001) | - | published |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 1.043 (1.043 to 1.043) | 0.990 (0.990 to 0.990) | - | published |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 1.044 (1.044 to 1.044) | 1.029 (1.029 to 1.029) | - | published |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 1.036 (1.036 to 1.036) | 1.032 (1.032 to 1.032) | - | published |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 0.978 (0.978 to 0.978) | 0.916 (0.916 to 0.916) | - | published |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 1.044 (1.044 to 1.044) | 1.015 (1.015 to 1.015) | - | published |
| ripgrep replay total | cargo | 1 | 1.012 (1.012 to 1.012) | 0.933 (0.933 to 0.933) | - | published |
| ripgrep signature edit | cargo | 1 | 1.023 (1.023 to 1.023) | 0.986 (0.986 to 0.986) | 1 | pass |
| ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 0.999 (0.999 to 0.999) | 1.000 (1.000 to 1.000) | - | published |
| ripgrep warm doc, defaults | cargo | 1 | 11.738 (11.738 to 11.738) | 11.087 (11.087 to 11.087) | 1 | pass |
| ripgrep warm no-op build, defaults | cargo | 1 | 12.623 (12.623 to 12.623) | 11.175 (11.175 to 11.175) | 10 | pass |
| ripgrep warm no-op check, defaults | cargo | 1 | 12.475 (12.475 to 12.475) | 11.559 (11.559 to 11.559) | 10 | pass |
| ripgrep worktree 1 build | cargo | 1 | 1.246 (1.246 to 1.246) | 0.906 (0.906 to 0.906) | - | published |
| ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 36.918 (36.918 to 36.918) | 65.551 (65.551 to 65.551) | 10 | pass |
| ripgrep worktree 1, build from an empty target/ | cargo | 1 | 355.855 (355.855 to 355.855) | 2126.677 (2126.677 to 2126.677) | - | published |
| ripgrep worktree 2 build | cargo | 1 | 52.063 (52.063 to 52.063) | 301.530 (301.530 to 301.530) | 10 | pass |
| ripgrep worktree 2, edit again | cargo | 1 | 1.148 (1.148 to 1.148) | 1.067 (1.067 to 1.067) | 1 | pass |
| ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 1.090 (1.090 to 1.090) | 0.905 (0.905 to 0.905) | 1 | pass |
| ripgrep worktree 2, undo | cargo | 1 | 37.584 (37.584 to 37.584) | 67.797 (67.797 to 67.797) | 1 | pass |
| semver cold coverage, defaults | cargo | 1 | 1.065 (1.065 to 1.065) | 0.929 (0.929 to 0.929) | 1 | pass |
| semver cold test, defaults | cargo | 1 | 1.023 (1.023 to 1.023) | 0.924 (0.924 to 0.924) | 1 | pass |
| semver edit, coverage, defaults | cargo | 1 | 4.286 (4.286 to 4.286) | 4.016 (4.016 to 4.016) | 1 | pass |
| semver edit, test, defaults | cargo | 1 | 2.831 (2.831 to 2.831) | 1.576 (1.576 to 1.576) | 1 | pass |
| semver warm coverage, defaults | cargo | 1 | 11.097 (11.097 to 11.097) | 10.239 (10.239 to 10.239) | 1 | pass |
| semver warm test with no reuse, defaults | cargo | 1 | 1.738 (1.738 to 1.738) | 1.040 (1.040 to 1.040) | 1 | pass |
| semver warm test, defaults | cargo | 1 | 10.746 (10.746 to 10.746) | 26.164 (26.164 to 26.164) | 1 | pass |

Geometric mean of the median wall ratios of the gates against cargo: 3.471 (24 gates)
Geometric mean of the median wall ratios of the gates against cargo (separate targets): 2.636 (1 gates)

| Measure | Against | Tool | Trials | CPU seconds, median (range) | Peak MiB, median (range) | Memory measure |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep body edit | cargo | cargo | 1 | 1.064 (1.064 to 1.064) (waited-children) | 186.987 (186.987 to 186.987) | darwin-physical-footprint-sample, 25 ms |
| ripgrep body edit | cargo | sr | 1 | 1.021 (1.021 to 1.021) (waited-children) | 170.472 (170.472 to 170.472) | darwin-physical-footprint-sample, 25 ms |
| ripgrep clean rebuild, defaults | cargo | cargo | 1 | 26.979 (26.979 to 26.979) (waited-children) | 757.930 (757.930 to 757.930) | darwin-physical-footprint-sample, 25 ms |
| ripgrep clean rebuild, defaults | cargo | sr | 1 | 0.012 (0.012 to 0.012) (waited-children) | 0.235 (0.235 to 0.235) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold build, defaults | cargo | cargo | 1 | 27.521 (27.521 to 27.521) (waited-children) | 752.805 (752.805 to 752.805) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold build, defaults | cargo | sr | 1 | 29.839 (29.839 to 29.839) (waited-children) | 633.836 (633.836 to 633.836) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold build, release | cargo | cargo | 1 | 80.906 (80.906 to 80.906) (waited-children) | 1031.586 (1031.586 to 1031.586) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold build, release | cargo | sr | 1 | 81.587 (81.587 to 81.587) (waited-children) | 947.881 (947.881 to 947.881) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold check, defaults | cargo | cargo | 1 | 17.460 (17.460 to 17.460) (waited-children) | 586.868 (586.868 to 586.868) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold check, defaults | cargo | sr | 1 | 18.050 (18.050 to 18.050) (waited-children) | 470.663 (470.663 to 470.663) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold doc, defaults | cargo | cargo | 1 | 34.348 (34.348 to 34.348) (waited-children) | 1028.790 (1028.790 to 1028.790) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold doc, defaults | cargo | sr | 1 | 30.769 (30.769 to 30.769) (waited-children) | 842.569 (842.569 to 842.569) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold, 5 clients of each | cargo (separate targets) | cargo (separate targets) | 1 | 151.630 (151.630 to 151.630) (waited-children) | 3515.318 (3515.318 to 3515.318) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold, 5 clients of each | cargo (separate targets) | sr | 1 | 31.108 (31.108 to 31.108) (waited-children) | 704.370 (704.370 to 704.370) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | sr (one client) | 1 | 30.095 (30.095 to 30.095) (waited-children) | 670.979 (670.979 to 670.979) | darwin-physical-footprint-sample, 25 ms |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | sr | 1 | 31.108 (31.108 to 31.108) (waited-children) | 704.370 (704.370 to 704.370) | darwin-physical-footprint-sample, 25 ms |
| ripgrep edit, build, defaults | cargo | cargo | 1 | 1.065 (1.065 to 1.065) (waited-children) | 193.252 (193.252 to 193.252) | darwin-physical-footprint-sample, 25 ms |
| ripgrep edit, build, defaults | cargo | sr | 1 | 1.013 (1.013 to 1.013) (waited-children) | 185.800 (185.800 to 185.800) | darwin-physical-footprint-sample, 25 ms |
| ripgrep edit, check, defaults | cargo | cargo | 1 | 0.276 (0.276 to 0.276) (waited-children) | 73.767 (73.767 to 73.767) | darwin-physical-footprint-sample, 25 ms |
| ripgrep edit, check, defaults | cargo | sr | 1 | 0.156 (0.156 to 0.156) (waited-children) | 65.486 (65.486 to 65.486) | darwin-physical-footprint-sample, 25 ms |
| ripgrep edit, doc, defaults | cargo | cargo | 1 | 0.807 (0.807 to 0.807) (waited-children) | 191.142 (191.142 to 191.142) | darwin-physical-footprint-sample, 25 ms |
| ripgrep edit, doc, defaults | cargo | sr | 1 | 0.365 (0.365 to 0.365) (waited-children) | 96.501 (96.501 to 96.501) | darwin-physical-footprint-sample, 25 ms |
| ripgrep lock | cargo | cargo | 1 | 0.307 (0.307 to 0.307) (waited-children) | 37.579 (37.579 to 37.579) | darwin-physical-footprint-sample, 25 ms |
| ripgrep lock | cargo | sr | 1 | 0.174 (0.174 to 0.174) (waited-children) | 22.672 (22.672 to 22.672) | darwin-physical-footprint-sample, 25 ms |
| ripgrep prepare workspaces for affected build plans | cargo | cargo | 1 | 27.760 (27.760 to 27.760) (waited-children) | 750.071 (750.071 to 750.071) | darwin-physical-footprint-sample, 25 ms |
| ripgrep prepare workspaces for affected build plans | cargo | sr | 1 | 30.434 (30.434 to 30.434) (waited-children) | 630.259 (630.259 to 630.259) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | cargo | 1 | 5.336 (5.336 to 5.336) (waited-children) | 247.456 (247.456 to 247.456) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | sr | 1 | 5.633 (5.633 to 5.633) (waited-children) | 246.675 (246.675 to 246.675) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | cargo | 1 | 26.249 (26.249 to 26.249) (waited-children) | 700.665 (700.665 to 700.665) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | sr | 1 | 28.694 (28.694 to 28.694) (waited-children) | 756.978 (756.978 to 756.978) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | cargo | 1 | 4.022 (4.022 to 4.022) (waited-children) | 281.034 (281.034 to 281.034) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | sr | 1 | 4.196 (4.196 to 4.196) (waited-children) | 271.925 (271.925 to 271.925) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | cargo | 1 | 4.609 (4.609 to 4.609) (waited-children) | 272.877 (272.877 to 272.877) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | sr | 1 | 4.793 (4.793 to 4.793) (waited-children) | 248.284 (248.284 to 248.284) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | cargo | 1 | 1.271 (1.271 to 1.271) (waited-children) | 162.846 (162.846 to 162.846) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | sr | 1 | 1.270 (1.270 to 1.270) (waited-children) | 189.456 (189.456 to 189.456) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | cargo | 1 | 3.848 (3.848 to 3.848) (waited-children) | 248.049 (248.049 to 248.049) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | sr | 1 | 3.886 (3.886 to 3.886) (waited-children) | 252.878 (252.878 to 252.878) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | cargo | 1 | 1.071 (1.071 to 1.071) (waited-children) | 175.315 (175.315 to 175.315) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | sr | 1 | 1.040 (1.040 to 1.040) (waited-children) | 169.222 (169.222 to 169.222) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | cargo | 1 | 1.084 (1.084 to 1.084) (waited-children) | 193.409 (193.409 to 193.409) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | sr | 1 | 1.051 (1.051 to 1.051) (waited-children) | 166.128 (166.128 to 166.128) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | cargo | 1 | 22.717 (22.717 to 22.717) (waited-children) | 500.255 (500.255 to 500.255) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | sr | 1 | 24.813 (24.813 to 24.813) (waited-children) | 506.536 (506.536 to 506.536) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | cargo | 1 | 1.073 (1.073 to 1.073) (waited-children) | 199.940 (199.940 to 199.940) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | sr | 1 | 1.058 (1.058 to 1.058) (waited-children) | 161.018 (161.018 to 161.018) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay total | cargo | cargo | 1 | 71.280 (71.280 to 71.280) (waited-children) | 700.665 (700.665 to 700.665) | darwin-physical-footprint-sample, 25 ms |
| ripgrep replay total | cargo | sr | 1 | 76.433 (76.433 to 76.433) (waited-children) | 756.978 (756.978 to 756.978) | darwin-physical-footprint-sample, 25 ms |
| ripgrep signature edit | cargo | cargo | 1 | 1.558 (1.558 to 1.558) (waited-children) | 178.877 (178.877 to 178.877) | darwin-physical-footprint-sample, 25 ms |
| ripgrep signature edit | cargo | sr | 1 | 1.580 (1.580 to 1.580) (waited-children) | 167.675 (167.675 to 167.675) | darwin-physical-footprint-sample, 25 ms |
| ripgrep warm affected build plan, explanation off / on | sr plan | sr plan | 1 | 0.186 (0.186 to 0.186) (waited-children) | 6.938 (6.938 to 6.938) | darwin-physical-footprint-sample, 25 ms |
| ripgrep warm affected build plan, explanation off / on | sr plan | sr | 1 | 0.186 (0.186 to 0.186) (waited-children) | 6.860 (6.860 to 6.860) | darwin-physical-footprint-sample, 25 ms |
| ripgrep warm doc, defaults | cargo | cargo | 1 | 0.162 (0.162 to 0.162) (waited-children) | 19.501 (19.501 to 19.501) | darwin-physical-footprint-sample, 25 ms |
| ripgrep warm doc, defaults | cargo | sr | 1 | 0.015 (0.015 to 0.015) (waited-children) | 0.235 (0.235 to 0.235) | darwin-physical-footprint-sample, 25 ms |
| ripgrep warm no-op build, defaults | cargo | cargo | 1 | 0.150 (0.150 to 0.150) (waited-children) | 16.657 (16.657 to 16.657) | darwin-physical-footprint-sample, 25 ms |
| ripgrep warm no-op build, defaults | cargo | sr | 1 | 0.013 (0.013 to 0.013) (waited-children) | 0.235 (0.235 to 0.235) | darwin-physical-footprint-sample, 25 ms |
| ripgrep warm no-op check, defaults | cargo | cargo | 1 | 0.151 (0.151 to 0.151) (waited-children) | 16.735 (16.735 to 16.735) | darwin-physical-footprint-sample, 25 ms |
| ripgrep warm no-op check, defaults | cargo | sr | 1 | 0.013 (0.013 to 0.013) (waited-children) | 0.219 (0.219 to 0.219) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 1 build | cargo | cargo | 1 | 27.159 (27.159 to 27.159) (waited-children) | 779.524 (779.524 to 779.524) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 1 build | cargo | sr | 1 | 29.977 (29.977 to 29.977) (waited-children) | 669.101 (669.101 to 669.101) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 1, branch switch to a built commit | cargo | cargo | 1 | 1.036 (1.036 to 1.036) (waited-children) | 162.924 (162.924 to 162.924) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 1, branch switch to a built commit | cargo | sr | 1 | 0.016 (0.016 to 0.016) (waited-children) | 0.235 (0.235 to 0.235) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 1, build from an empty target/ | cargo | cargo | 1 | 26.709 (26.709 to 26.709) (waited-children) | 727.336 (727.336 to 727.336) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 1, build from an empty target/ | cargo | sr | 1 | 0.013 (0.013 to 0.013) (waited-children) | 0.219 (0.219 to 0.219) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 2 build | cargo | cargo | 1 | 26.778 (26.778 to 26.778) (waited-children) | 754.774 (754.774 to 754.774) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 2 build | cargo | sr | 1 | 0.089 (0.089 to 0.089) (waited-children) | 7.313 (7.313 to 7.313) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 2, edit again | cargo | cargo | 1 | 1.077 (1.077 to 1.077) (waited-children) | 193.362 (193.362 to 193.362) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 2, edit again | cargo | sr | 1 | 1.009 (1.009 to 1.009) (waited-children) | 184.972 (184.972 to 184.972) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 2, first edit in a new worktree | cargo | cargo | 1 | 1.054 (1.054 to 1.054) (waited-children) | 166.893 (166.893 to 166.893) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 2, first edit in a new worktree | cargo | sr | 1 | 1.164 (1.164 to 1.164) (waited-children) | 179.409 (179.409 to 179.409) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 2, undo | cargo | cargo | 1 | 1.044 (1.044 to 1.044) (waited-children) | 159.409 (159.409 to 159.409) | darwin-physical-footprint-sample, 25 ms |
| ripgrep worktree 2, undo | cargo | sr | 1 | 0.015 (0.015 to 0.015) (waited-children) | 0.219 (0.219 to 0.219) | darwin-physical-footprint-sample, 25 ms |
| semver cold coverage, defaults | cargo | cargo | 1 | 31.140 (31.140 to 31.140) (waited-children) | 918.186 (918.186 to 918.186) | darwin-physical-footprint-sample, 25 ms |
| semver cold coverage, defaults | cargo | sr | 1 | 33.513 (33.513 to 33.513) (waited-children) | 765.491 (765.491 to 765.491) | darwin-physical-footprint-sample, 25 ms |
| semver cold test, defaults | cargo | cargo | 1 | 31.250 (31.250 to 31.250) (waited-children) | 933.211 (933.211 to 933.211) | darwin-physical-footprint-sample, 25 ms |
| semver cold test, defaults | cargo | sr | 1 | 33.824 (33.824 to 33.824) (waited-children) | 692.005 (692.005 to 692.005) | darwin-physical-footprint-sample, 25 ms |
| semver edit, coverage, defaults | cargo | cargo | 1 | 2.842 (2.842 to 2.842) (waited-children) | 207.382 (207.382 to 207.382) | darwin-physical-footprint-sample, 25 ms |
| semver edit, coverage, defaults | cargo | sr | 1 | 0.708 (0.708 to 0.708) (waited-children) | 105.300 (105.300 to 105.300) | darwin-physical-footprint-sample, 25 ms |
| semver edit, test, defaults | cargo | cargo | 1 | 2.383 (2.383 to 2.383) (waited-children) | 213.022 (213.022 to 213.022) | darwin-physical-footprint-sample, 25 ms |
| semver edit, test, defaults | cargo | sr | 1 | 1.512 (1.512 to 1.512) (waited-children) | 228.494 (228.494 to 228.494) | darwin-physical-footprint-sample, 25 ms |
| semver warm coverage, defaults | cargo | cargo | 1 | 2.845 (2.845 to 2.845) (waited-children) | 198.241 (198.241 to 198.241) | darwin-physical-footprint-sample, 25 ms |
| semver warm coverage, defaults | cargo | sr | 1 | 0.278 (0.278 to 0.278) (waited-children) | 14.298 (14.298 to 14.298) | darwin-physical-footprint-sample, 25 ms |
| semver warm test with no reuse, defaults | cargo | cargo | 1 | 0.930 (0.930 to 0.930) (waited-children) | 214.897 (214.897 to 214.897) | darwin-physical-footprint-sample, 25 ms |
| semver warm test with no reuse, defaults | cargo | sr | 1 | 0.895 (0.895 to 0.895) (waited-children) | 185.507 (185.507 to 185.507) | darwin-physical-footprint-sample, 25 ms |
| semver warm test, defaults | cargo | cargo | 1 | 0.943 (0.943 to 0.943) (waited-children) | 227.054 (227.054 to 227.054) | darwin-physical-footprint-sample, 25 ms |
| semver warm test, defaults | cargo | sr | 1 | 0.036 (0.036 to 0.036) (waited-children) | 6.094 (6.094 to 6.094) | darwin-physical-footprint-sample, 25 ms |

### Bytes

| Workload | Mode | Against | Logical, against / sr | Allocated, against / sr | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep worktree workload, bytes | equal work | cargo | 1.212 | 1.389 | 2 | miss |
| ripgrep worktree workload, bytes, physical bytes including home | equal work | cargo | 1.310 | 2.252 | - | published |
| ripgrep worktree workload, bytes, physical extents | equal work | cargo | 1.212 | 2.055 | 2 | pass |

## windows at [888d0934acfcb45a108f1c474d3f870c1d3d8aa7](https://github.com/rebasedinc/subrosa/commit/888d0934acfcb45a108f1c474d3f870c1d3d8aa7)

Candidate binary (BLAKE3) `f5497d426b9a9960a3e21fed078bc517619c783866eee1ddbe7203d49446ce02`

[Raw trials](<./windows/lab.jsonl>)

- cargo 1.102.0-nightly (39eba940b 2026-11-27)
- cargo-llvm-cov 0.9.2
- subrosa 0.1.0 (888d0934acfcb45a108f1c474d3f870c1d3d8aa7)

### equal work

| Measure | Against | Turns | Wall ratio | CPU ratio | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep body edit | cargo | 1 | 0.987 (0.987 to 0.987) | 1.010 (1.010 to 1.010) | 1 | miss |
| ripgrep clean rebuild, defaults | base `f5497d426b9a` | 1 | 1.006 (1.006 to 1.006) | 0.944 (0.944 to 0.944) | 1 | inconclusive |
| ripgrep clean rebuild, defaults | cargo | 1 | 28.924 (28.924 to 28.924) | 165.412 (165.412 to 165.412) | - | published |
| ripgrep clean rebuild, optimized dependencies | base `f5497d426b9a` | 1 | 0.975 (0.975 to 0.975) | 0.800 (0.800 to 0.800) | 1 | inconclusive |
| ripgrep cold build, defaults | base `f5497d426b9a` | 1 | 1.015 (1.015 to 1.015) | 1.022 (1.022 to 1.022) | 1 | inconclusive |
| ripgrep cold build, defaults | cargo | 1 | 0.969 (0.969 to 0.969) | 0.954 (0.954 to 0.954) | 1 | miss |
| ripgrep cold build, optimized dependencies | base `f5497d426b9a` | 1 | 0.992 (0.992 to 0.992) | 1.007 (1.007 to 1.007) | 1 | inconclusive |
| ripgrep cold build, release | cargo | 1 | 0.969 (0.969 to 0.969) | 0.984 (0.984 to 0.984) | - | published |
| ripgrep cold check, defaults | cargo | 1 | 1.043 (1.043 to 1.043) | 0.958 (0.958 to 0.958) | 1 | pass |
| ripgrep cold doc, defaults | cargo | 1 | 0.612 (0.612 to 0.612) | 1.007 (1.007 to 1.007) | 1 | miss |
| ripgrep cold, 5 clients of each | cargo (separate targets) | 1 | 2.784 (2.784 to 2.784) | 5.052 (5.052 to 5.052) | 1 | pass |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | 1 | 0.961 (0.961 to 0.961) | 0.945 (0.945 to 0.945) | - | published |
| ripgrep edit, build, defaults | base `f5497d426b9a` | 1 | 1.058 (1.058 to 1.058) | 1.055 (1.055 to 1.055) | 1 | inconclusive |
| ripgrep edit, build, defaults | cargo | 1 | 1.000 (1.000 to 1.000) | 1.019 (1.019 to 1.019) | 1 | pass |
| ripgrep edit, build, optimized dependencies | base `f5497d426b9a` | 1 | 1.019 (1.019 to 1.019) | 1.105 (1.105 to 1.105) | 1 | inconclusive |
| ripgrep edit, check, defaults | cargo | 1 | 1.158 (1.158 to 1.158) | 1.000 (1.000 to 1.000) | 1 | pass |
| ripgrep edit, doc, defaults | cargo | 1 | 1.813 (1.813 to 1.813) | 1.200 (1.200 to 1.200) | 1 | pass |
| ripgrep lock | cargo | 1 | 2.193 (2.193 to 2.193) | 1.385 (1.385 to 1.385) | 1 | pass |
| ripgrep prepare workspaces for affected build plans | cargo | 1 | 1.104 (1.104 to 1.104) | 0.948 (0.948 to 0.948) | - | published |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | 1 | 0.965 (0.965 to 0.965) | 0.927 (0.927 to 0.927) | - | published |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | 1 | 0.953 (0.953 to 0.953) | 0.982 (0.982 to 0.982) | - | published |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | 1 | 0.967 (0.967 to 0.967) | 0.914 (0.914 to 0.914) | - | published |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | 1 | 0.978 (0.978 to 0.978) | 0.954 (0.954 to 0.954) | - | published |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | 1 | 0.239 (0.239 to 0.239) | 0.208 (0.208 to 0.208) | - | published |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | 1 | 0.978 (0.978 to 0.978) | 0.969 (0.969 to 0.969) | - | published |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | 1 | 0.094 (0.094 to 0.094) | 0.079 (0.079 to 0.079) | - | published |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | 1 | 0.098 (0.098 to 0.098) | 0.064 (0.064 to 0.064) | - | published |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | 1 | 0.922 (0.922 to 0.922) | 0.933 (0.933 to 0.933) | - | published |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | 1 | 0.916 (0.916 to 0.916) | 1.056 (1.056 to 1.056) | - | published |
| ripgrep replay total | cargo | 1 | 0.860 (0.860 to 0.860) | 0.919 (0.919 to 0.919) | - | published |
| ripgrep signature edit | cargo | 1 | 0.944 (0.944 to 0.944) | 0.927 (0.927 to 0.927) | 1 | miss |
| ripgrep warm affected build plan, explanation off / on | sr plan | 1 | 1.000 (1.000 to 1.000) | 1.000 (1.000 to 1.000) | - | published |
| ripgrep warm doc, defaults | cargo | 1 | 2.809 (2.809 to 2.809) | 2.750 (2.750 to 2.750) | 1 | pass |
| ripgrep warm no-op build, defaults | base `f5497d426b9a` | 1 | 0.997 (0.997 to 0.997) | 1.167 (1.167 to 1.167) | 1 | inconclusive |
| ripgrep warm no-op build, defaults | cargo | 1 | 1.818 (1.818 to 1.818) | 1.167 (1.167 to 1.167) | 10 | miss |
| ripgrep warm no-op build, optimized dependencies | base `f5497d426b9a` | 1 | 0.986 (0.986 to 0.986) | 0.857 (0.857 to 0.857) | 1 | inconclusive |
| ripgrep warm no-op check, defaults | cargo | 1 | 1.865 (1.865 to 1.865) | 1.667 (1.667 to 1.667) | 10 | miss |
| ripgrep worktree 1 build | cargo | 1 | 1.158 (1.158 to 1.158) | 0.946 (0.946 to 0.946) | - | published |
| ripgrep worktree 1, branch switch to a built commit | cargo | 1 | 14.232 (14.232 to 14.232) | 19.600 (19.600 to 19.600) | 10 | pass |
| ripgrep worktree 1, build from an empty target/ | cargo | 1 | 39.214 (39.214 to 39.214) | 149.737 (149.737 to 149.737) | - | published |
| ripgrep worktree 2 build | cargo | 1 | 13.697 (13.697 to 13.697) | 109.346 (109.346 to 109.346) | 10 | pass |
| ripgrep worktree 2, edit again | cargo | 1 | 1.136 (1.136 to 1.136) | 0.914 (0.914 to 0.914) | 1 | pass |
| ripgrep worktree 2, first edit in a new worktree | cargo | 1 | 0.995 (0.995 to 0.995) | 0.646 (0.646 to 0.646) | 1 | miss |
| ripgrep worktree 2, undo | cargo | 1 | 15.913 (15.913 to 15.913) | 15.571 (15.571 to 15.571) | 1 | pass |
| semver cold coverage, defaults | cargo | 1 | 0.972 (0.972 to 0.972) | 1.078 (1.078 to 1.078) | 1 | miss |
| semver cold test, defaults | cargo | 1 | 0.918 (0.918 to 0.918) | 1.017 (1.017 to 1.017) | 1 | miss |
| semver edit, coverage, defaults | cargo | 1 | 3.433 (3.433 to 3.433) | 4.483 (4.483 to 4.483) | 1 | pass |
| semver edit, test, defaults | cargo | 1 | 1.783 (1.783 to 1.783) | 1.350 (1.350 to 1.350) | 1 | pass |
| semver warm coverage, defaults | cargo | 1 | 6.706 (6.706 to 6.706) | 6.972 (6.972 to 6.972) | 1 | pass |
| semver warm test with no reuse, defaults | cargo | 1 | 1.278 (1.278 to 1.278) | 0.833 (0.833 to 0.833) | 1 | pass |
| semver warm test, defaults | cargo | 1 | 4.807 (4.807 to 4.807) | 18.000 (18.000 to 18.000) | 1 | pass |

Geometric mean of the median wall ratios of the gates against base `f5497d426b9a`: 1.006 (8 gates)
Geometric mean of the median wall ratios of the gates against cargo: 2.014 (24 gates)
Geometric mean of the median wall ratios of the gates against cargo (separate targets): 2.784 (1 gates)

| Measure | Against | Tool | Trials | CPU seconds, median (range) | Peak MiB, median (range) | Memory measure |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep body edit | cargo | cargo | 1 | 1.656 (1.656 to 1.656) (job-accounting) | 290.914 (290.914 to 290.914) | job-committed-kernel |
| ripgrep body edit | cargo | sr | 1 | 1.641 (1.641 to 1.641) (job-accounting) | 205.652 (205.652 to 205.652) | job-committed-kernel |
| ripgrep clean rebuild, defaults | base `f5497d426b9a` | base `f5497d426b9a` | 1 | 0.266 (0.266 to 0.266) (job-accounting) | 7.516 (7.516 to 7.516) | job-committed-kernel |
| ripgrep clean rebuild, defaults | base `f5497d426b9a` | sr | 1 | 0.281 (0.281 to 0.281) (job-accounting) | 7.504 (7.504 to 7.504) | job-committed-kernel |
| ripgrep clean rebuild, defaults | cargo | cargo | 1 | 43.938 (43.938 to 43.938) (job-accounting) | 1803.277 (1803.277 to 1803.277) | job-committed-kernel |
| ripgrep clean rebuild, defaults | cargo | sr | 1 | 0.266 (0.266 to 0.266) (job-accounting) | 7.270 (7.270 to 7.270) | job-committed-kernel |
| ripgrep clean rebuild, optimized dependencies | base `f5497d426b9a` | base `f5497d426b9a` | 1 | 0.250 (0.250 to 0.250) (job-accounting) | 7.270 (7.270 to 7.270) | job-committed-kernel |
| ripgrep clean rebuild, optimized dependencies | base `f5497d426b9a` | sr | 1 | 0.312 (0.312 to 0.312) (job-accounting) | 7.668 (7.668 to 7.668) | job-committed-kernel |
| ripgrep cold build, defaults | base `f5497d426b9a` | base `f5497d426b9a` | 1 | 48.547 (48.547 to 48.547) (job-accounting) | 1372.930 (1372.930 to 1372.930) | job-committed-kernel |
| ripgrep cold build, defaults | base `f5497d426b9a` | sr | 1 | 47.516 (47.516 to 47.516) (job-accounting) | 1437.027 (1437.027 to 1437.027) | job-committed-kernel |
| ripgrep cold build, defaults | cargo | cargo | 1 | 44.938 (44.938 to 44.938) (job-accounting) | 1677.629 (1677.629 to 1677.629) | job-committed-kernel |
| ripgrep cold build, defaults | cargo | sr | 1 | 47.125 (47.125 to 47.125) (job-accounting) | 1311.773 (1311.773 to 1311.773) | job-committed-kernel |
| ripgrep cold build, optimized dependencies | base `f5497d426b9a` | base `f5497d426b9a` | 1 | 107.859 (107.859 to 107.859) (job-accounting) | 1546.348 (1546.348 to 1546.348) | job-committed-kernel |
| ripgrep cold build, optimized dependencies | base `f5497d426b9a` | sr | 1 | 107.156 (107.156 to 107.156) (job-accounting) | 1500.008 (1500.008 to 1500.008) | job-committed-kernel |
| ripgrep cold build, release | cargo | cargo | 1 | 136.156 (136.156 to 136.156) (job-accounting) | 1770.941 (1770.941 to 1770.941) | job-committed-kernel |
| ripgrep cold build, release | cargo | sr | 1 | 138.375 (138.375 to 138.375) (job-accounting) | 1557.867 (1557.867 to 1557.867) | job-committed-kernel |
| ripgrep cold check, defaults | cargo | cargo | 1 | 27.516 (27.516 to 27.516) (job-accounting) | 1555.586 (1555.586 to 1555.586) | job-committed-kernel |
| ripgrep cold check, defaults | cargo | sr | 1 | 28.719 (28.719 to 28.719) (job-accounting) | 1353.898 (1353.898 to 1353.898) | job-committed-kernel |
| ripgrep cold doc, defaults | cargo | cargo | 1 | 49.844 (49.844 to 49.844) (job-accounting) | 2090.227 (2090.227 to 2090.227) | job-committed-kernel |
| ripgrep cold doc, defaults | cargo | sr | 1 | 49.484 (49.484 to 49.484) (job-accounting) | 1834.750 (1834.750 to 1834.750) | job-committed-kernel |
| ripgrep cold, 5 clients of each | cargo (separate targets) | cargo (separate targets) | 1 | 251.875 (251.875 to 251.875) (job-accounting) | 7985.316 (7985.316 to 7985.316) | job-committed-kernel |
| ripgrep cold, 5 clients of each | cargo (separate targets) | sr | 1 | 49.859 (49.859 to 49.859) (job-accounting) | 1557.598 (1557.598 to 1557.598) | job-committed-kernel |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | sr (one client) | 1 | 47.141 (47.141 to 47.141) (job-accounting) | 1382.809 (1382.809 to 1382.809) | job-committed-kernel |
| ripgrep cold, 5 clients of each, against one client of subrosa | sr (one client) | sr | 1 | 49.859 (49.859 to 49.859) (job-accounting) | 1557.598 (1557.598 to 1557.598) | job-committed-kernel |
| ripgrep edit, build, defaults | base `f5497d426b9a` | base `f5497d426b9a` | 1 | 1.500 (1.500 to 1.500) (job-accounting) | 199.801 (199.801 to 199.801) | job-committed-kernel |
| ripgrep edit, build, defaults | base `f5497d426b9a` | sr | 1 | 1.422 (1.422 to 1.422) (job-accounting) | 199.020 (199.020 to 199.020) | job-committed-kernel |
| ripgrep edit, build, defaults | cargo | cargo | 1 | 1.703 (1.703 to 1.703) (job-accounting) | 285.707 (285.707 to 285.707) | job-committed-kernel |
| ripgrep edit, build, defaults | cargo | sr | 1 | 1.672 (1.672 to 1.672) (job-accounting) | 199.719 (199.719 to 199.719) | job-committed-kernel |
| ripgrep edit, build, optimized dependencies | base `f5497d426b9a` | base `f5497d426b9a` | 1 | 1.641 (1.641 to 1.641) (job-accounting) | 199.766 (199.766 to 199.766) | job-committed-kernel |
| ripgrep edit, build, optimized dependencies | base `f5497d426b9a` | sr | 1 | 1.484 (1.484 to 1.484) (job-accounting) | 200.035 (200.035 to 200.035) | job-committed-kernel |
| ripgrep edit, check, defaults | cargo | cargo | 1 | 0.312 (0.312 to 0.312) (job-accounting) | 156.617 (156.617 to 156.617) | job-committed-kernel |
| ripgrep edit, check, defaults | cargo | sr | 1 | 0.312 (0.312 to 0.312) (job-accounting) | 151.020 (151.020 to 151.020) | job-committed-kernel |
| ripgrep edit, doc, defaults | cargo | cargo | 1 | 1.031 (1.031 to 1.031) (job-accounting) | 268.391 (268.391 to 268.391) | job-committed-kernel |
| ripgrep edit, doc, defaults | cargo | sr | 1 | 0.859 (0.859 to 0.859) (job-accounting) | 183.621 (183.621 to 183.621) | job-committed-kernel |
| ripgrep lock | cargo | cargo | 1 | 0.281 (0.281 to 0.281) (job-accounting) | 34.391 (34.391 to 34.391) | job-committed-kernel |
| ripgrep lock | cargo | sr | 1 | 0.203 (0.203 to 0.203) (job-accounting) | 22.566 (22.566 to 22.566) | job-committed-kernel |
| ripgrep prepare workspaces for affected build plans | cargo | cargo | 1 | 45.141 (45.141 to 45.141) (job-accounting) | 1958.809 (1958.809 to 1958.809) | job-committed-kernel |
| ripgrep prepare workspaces for affected build plans | cargo | sr | 1 | 47.625 (47.625 to 47.625) (job-accounting) | 1484.926 (1484.926 to 1484.926) | job-committed-kernel |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | cargo | 1 | 7.359 (7.359 to 7.359) (job-accounting) | 440.625 (440.625 to 440.625) | job-committed-kernel |
| ripgrep replay 28c687d630f1491ccdea078a9be56b4cdc124519 | cargo | sr | 1 | 7.938 (7.938 to 7.938) (job-accounting) | 432.684 (432.684 to 432.684) | job-committed-kernel |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | cargo | 1 | 44.016 (44.016 to 44.016) (job-accounting) | 1719.645 (1719.645 to 1719.645) | job-committed-kernel |
| ripgrep replay 324f7efe5ce92da0c938291fb69a8027cc2b12a8 | cargo | sr | 1 | 44.828 (44.828 to 44.828) (job-accounting) | 1348.738 (1348.738 to 1348.738) | job-committed-kernel |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | cargo | 1 | 5.672 (5.672 to 5.672) (job-accounting) | 309.277 (309.277 to 309.277) | job-committed-kernel |
| ripgrep replay 40ffc6e0bd990ba6e56702ed1ec519b7ad96a1e7 | cargo | sr | 1 | 6.203 (6.203 to 6.203) (job-accounting) | 293.234 (293.234 to 293.234) | job-committed-kernel |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | cargo | 1 | 6.781 (6.781 to 6.781) (job-accounting) | 375.184 (375.184 to 375.184) | job-committed-kernel |
| ripgrep replay 41e0ae702bcbd47b093a33ee73f1497aa4ed20d6 | cargo | sr | 1 | 7.109 (7.109 to 7.109) (job-accounting) | 373.285 (373.285 to 373.285) | job-committed-kernel |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | cargo | 1 | 0.406 (0.406 to 0.406) (job-accounting) | 130.941 (130.941 to 130.941) | job-committed-kernel |
| ripgrep replay 432976d69cdff36d5a0d6845b093cf3f67262b43 | cargo | sr | 1 | 1.953 (1.953 to 1.953) (job-accounting) | 206.238 (206.238 to 206.238) | job-committed-kernel |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | cargo | 1 | 5.828 (5.828 to 5.828) (job-accounting) | 307.926 (307.926 to 307.926) | job-committed-kernel |
| ripgrep replay 576005b322c41174bb21d76122b1411e5d983402 | cargo | sr | 1 | 6.016 (6.016 to 6.016) (job-accounting) | 296.098 (296.098 to 296.098) | job-committed-kernel |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | cargo | 1 | 0.125 (0.125 to 0.125) (job-accounting) | 12.969 (12.969 to 12.969) | job-committed-kernel |
| ripgrep replay d5b85d44057ff729a89be9c6549958c45d95aa99 | cargo | sr | 1 | 1.578 (1.578 to 1.578) (job-accounting) | 206.039 (206.039 to 206.039) | job-committed-kernel |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | cargo | 1 | 0.109 (0.109 to 0.109) (job-accounting) | 13.016 (13.016 to 13.016) | job-committed-kernel |
| ripgrep replay d798261924bbf0327d5477884032779dfd7c2f22 | cargo | sr | 1 | 1.703 (1.703 to 1.703) (job-accounting) | 204.723 (204.723 to 204.723) | job-committed-kernel |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | cargo | 1 | 34.859 (34.859 to 34.859) (job-accounting) | 1707.336 (1707.336 to 1707.336) | job-committed-kernel |
| ripgrep replay e988d4b6182dbd62d9cba636a37140d6885360dc | cargo | sr | 1 | 37.344 (37.344 to 37.344) (job-accounting) | 1274.035 (1274.035 to 1274.035) | job-committed-kernel |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | cargo | 1 | 1.781 (1.781 to 1.781) (job-accounting) | 291.133 (291.133 to 291.133) | job-committed-kernel |
| ripgrep replay f03c67e94f311aff0a24858f71bbc53dcd567422 | cargo | sr | 1 | 1.688 (1.688 to 1.688) (job-accounting) | 211.035 (211.035 to 211.035) | job-committed-kernel |
| ripgrep replay total | cargo | cargo | 1 | 106.938 (106.938 to 106.938) (job-accounting) | 1719.645 (1719.645 to 1719.645) | job-committed-kernel |
| ripgrep replay total | cargo | sr | 1 | 116.359 (116.359 to 116.359) (job-accounting) | 1348.738 (1348.738 to 1348.738) | job-committed-kernel |
| ripgrep signature edit | cargo | cargo | 1 | 2.391 (2.391 to 2.391) (job-accounting) | 292.445 (292.445 to 292.445) | job-committed-kernel |
| ripgrep signature edit | cargo | sr | 1 | 2.578 (2.578 to 2.578) (job-accounting) | 210.934 (210.934 to 210.934) | job-committed-kernel |
| ripgrep warm affected build plan, explanation off / on | sr plan | sr plan | 1 | 0.359 (0.359 to 0.359) (job-accounting) | 9.512 (9.512 to 9.512) | job-committed-kernel |
| ripgrep warm affected build plan, explanation off / on | sr plan | sr | 1 | 0.359 (0.359 to 0.359) (job-accounting) | 9.520 (9.520 to 9.520) | job-committed-kernel |
| ripgrep warm doc, defaults | cargo | cargo | 1 | 0.172 (0.172 to 0.172) (job-accounting) | 14.629 (14.629 to 14.629) | job-committed-kernel |
| ripgrep warm doc, defaults | cargo | sr | 1 | 0.062 (0.062 to 0.062) (job-accounting) | 7.082 (7.082 to 7.082) | job-committed-kernel |
| ripgrep warm no-op build, defaults | base `f5497d426b9a` | base `f5497d426b9a` | 1 | 0.109 (0.109 to 0.109) (job-accounting) | 7.113 (7.113 to 7.113) | job-committed-kernel |
| ripgrep warm no-op build, defaults | base `f5497d426b9a` | sr | 1 | 0.094 (0.094 to 0.094) (job-accounting) | 7.031 (7.031 to 7.031) | job-committed-kernel |
| ripgrep warm no-op build, defaults | cargo | cargo | 1 | 0.109 (0.109 to 0.109) (job-accounting) | 12.980 (12.980 to 12.980) | job-committed-kernel |
| ripgrep warm no-op build, defaults | cargo | sr | 1 | 0.094 (0.094 to 0.094) (job-accounting) | 7.113 (7.113 to 7.113) | job-committed-kernel |
| ripgrep warm no-op build, optimized dependencies | base `f5497d426b9a` | base `f5497d426b9a` | 1 | 0.094 (0.094 to 0.094) (job-accounting) | 7.113 (7.113 to 7.113) | job-committed-kernel |
| ripgrep warm no-op build, optimized dependencies | base `f5497d426b9a` | sr | 1 | 0.109 (0.109 to 0.109) (job-accounting) | 7.105 (7.105 to 7.105) | job-committed-kernel |
| ripgrep warm no-op check, defaults | cargo | cargo | 1 | 0.156 (0.156 to 0.156) (job-accounting) | 13.055 (13.055 to 13.055) | job-committed-kernel |
| ripgrep warm no-op check, defaults | cargo | sr | 1 | 0.094 (0.094 to 0.094) (job-accounting) | 7.094 (7.094 to 7.094) | job-committed-kernel |
| ripgrep worktree 1 build | cargo | cargo | 1 | 45.000 (45.000 to 45.000) (job-accounting) | 1752.848 (1752.848 to 1752.848) | job-committed-kernel |
| ripgrep worktree 1 build | cargo | sr | 1 | 47.547 (47.547 to 47.547) (job-accounting) | 1518.914 (1518.914 to 1518.914) | job-committed-kernel |
| ripgrep worktree 1, branch switch to a built commit | cargo | cargo | 1 | 1.531 (1.531 to 1.531) (job-accounting) | 284.430 (284.430 to 284.430) | job-committed-kernel |
| ripgrep worktree 1, branch switch to a built commit | cargo | sr | 1 | 0.078 (0.078 to 0.078) (job-accounting) | 7.461 (7.461 to 7.461) | job-committed-kernel |
| ripgrep worktree 1, build from an empty target/ | cargo | cargo | 1 | 44.453 (44.453 to 44.453) (job-accounting) | 1907.672 (1907.672 to 1907.672) | job-committed-kernel |
| ripgrep worktree 1, build from an empty target/ | cargo | sr | 1 | 0.297 (0.297 to 0.297) (job-accounting) | 7.207 (7.207 to 7.207) | job-committed-kernel |
| ripgrep worktree 2 build | cargo | cargo | 1 | 44.422 (44.422 to 44.422) (job-accounting) | 1811.590 (1811.590 to 1811.590) | job-committed-kernel |
| ripgrep worktree 2 build | cargo | sr | 1 | 0.406 (0.406 to 0.406) (job-accounting) | 13.012 (13.012 to 13.012) | job-committed-kernel |
| ripgrep worktree 2, edit again | cargo | cargo | 1 | 1.500 (1.500 to 1.500) (job-accounting) | 304.520 (304.520 to 304.520) | job-committed-kernel |
| ripgrep worktree 2, edit again | cargo | sr | 1 | 1.641 (1.641 to 1.641) (job-accounting) | 199.309 (199.309 to 199.309) | job-committed-kernel |
| ripgrep worktree 2, first edit in a new worktree | cargo | cargo | 1 | 1.453 (1.453 to 1.453) (job-accounting) | 297.641 (297.641 to 297.641) | job-committed-kernel |
| ripgrep worktree 2, first edit in a new worktree | cargo | sr | 1 | 2.250 (2.250 to 2.250) (job-accounting) | 205.180 (205.180 to 205.180) | job-committed-kernel |
| ripgrep worktree 2, undo | cargo | cargo | 1 | 1.703 (1.703 to 1.703) (job-accounting) | 286.949 (286.949 to 286.949) | job-committed-kernel |
| ripgrep worktree 2, undo | cargo | sr | 1 | 0.109 (0.109 to 0.109) (job-accounting) | 7.469 (7.469 to 7.469) | job-committed-kernel |
| semver cold coverage, defaults | cargo | cargo | 1 | 51.797 (51.797 to 51.797) (job-accounting) | 1836.148 (1836.148 to 1836.148) | job-committed-kernel |
| semver cold coverage, defaults | cargo | sr | 1 | 48.031 (48.031 to 48.031) (job-accounting) | 1272.559 (1272.559 to 1272.559) | job-committed-kernel |
| semver cold test, defaults | cargo | cargo | 1 | 50.797 (50.797 to 50.797) (job-accounting) | 1817.445 (1817.445 to 1817.445) | job-committed-kernel |
| semver cold test, defaults | cargo | sr | 1 | 49.953 (49.953 to 49.953) (job-accounting) | 1362.684 (1362.684 to 1362.684) | job-committed-kernel |
| semver edit, coverage, defaults | cargo | cargo | 1 | 4.062 (4.062 to 4.062) (job-accounting) | 603.512 (603.512 to 603.512) | job-committed-kernel |
| semver edit, coverage, defaults | cargo | sr | 1 | 0.906 (0.906 to 0.906) (job-accounting) | 235.840 (235.840 to 235.840) | job-committed-kernel |
| semver edit, test, defaults | cargo | cargo | 1 | 2.891 (2.891 to 2.891) (job-accounting) | 699.949 (699.949 to 699.949) | job-committed-kernel |
| semver edit, test, defaults | cargo | sr | 1 | 2.141 (2.141 to 2.141) (job-accounting) | 296.309 (296.309 to 296.309) | job-committed-kernel |
| semver warm coverage, defaults | cargo | cargo | 1 | 3.922 (3.922 to 3.922) (job-accounting) | 616.281 (616.281 to 616.281) | job-committed-kernel |
| semver warm coverage, defaults | cargo | sr | 1 | 0.562 (0.562 to 0.562) (job-accounting) | 24.902 (24.902 to 24.902) | job-committed-kernel |
| semver warm test with no reuse, defaults | cargo | cargo | 1 | 0.859 (0.859 to 0.859) (job-accounting) | 677.227 (677.227 to 677.227) | job-committed-kernel |
| semver warm test with no reuse, defaults | cargo | sr | 1 | 1.031 (1.031 to 1.031) (job-accounting) | 279.973 (279.973 to 279.973) | job-committed-kernel |
| semver warm test, defaults | cargo | cargo | 1 | 0.844 (0.844 to 0.844) (job-accounting) | 674.906 (674.906 to 674.906) | job-committed-kernel |
| semver warm test, defaults | cargo | sr | 1 | 0.047 (0.047 to 0.047) (job-accounting) | 6.031 (6.031 to 6.031) | job-committed-kernel |

### observer control

| Measure | Against | Turns | Wall ratio | CPU ratio | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep cold, five clients, collector off / on | collector off | 1 | 0.939 (0.939 to 0.939) | 0.994 (0.994 to 0.994) | - | inconclusive at 1% CPU |
| ripgrep cold, one client, collector off / on | collector off | 1 | 0.968 (0.968 to 0.968) | 0.997 (0.997 to 0.997) | - | inconclusive at 1% CPU |
| ripgrep warm no-op, collector off / on | collector off | 1 | 1.142 (1.142 to 1.142) | 1.000 (1.000 to 1.000) | - | inconclusive at 1% CPU |


| Measure | Against | Tool | Trials | CPU seconds, median (range) | Peak MiB, median (range) | Memory measure |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep cold, five clients, collector off / on | collector off | collector off | 1 | 47.688 (47.688 to 47.688) (client-jobs) | unavailable | — |
| ripgrep cold, five clients, collector off / on | collector off | collector on | 1 | 47.953 (47.953 to 47.953) (job-accounting) | 1468.027 (1468.027 to 1468.027) | job-committed-kernel |
| ripgrep cold, one client, collector off / on | collector off | collector off | 1 | 46.359 (46.359 to 46.359) (client-jobs) | unavailable | — |
| ripgrep cold, one client, collector off / on | collector off | collector on | 1 | 46.484 (46.484 to 46.484) (job-accounting) | 1458.926 (1458.926 to 1458.926) | job-committed-kernel |
| ripgrep warm no-op, collector off / on | collector off | collector off | 1 | 0.094 (0.094 to 0.094) (client-jobs) | unavailable | — |
| ripgrep warm no-op, collector off / on | collector off | collector on | 1 | 0.094 (0.094 to 0.094) (job-accounting) | 6.609 (6.609 to 6.609) | job-committed-kernel |

### Bytes

| Workload | Mode | Against | Logical, against / sr | Allocated, against / sr | Floor | Verdict |
| --- | --- | --- | --- | --- | --- | --- |
| ripgrep worktree workload, bytes | equal work | cargo | 0.909 | 0.907 | 2 | miss |
| ripgrep worktree workload, bytes, physical bytes including home | equal work | cargo | 1.020 | 1.024 | - | published |
