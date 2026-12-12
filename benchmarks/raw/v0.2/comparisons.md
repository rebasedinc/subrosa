# Cargo and Subrosa by phase

Read each cell as Cargo seconds / Subrosa seconds, time result and speed target. A dash indicates no target or no completed measurement.

Each host ran each phase once. A tie covers changes of 10% or less against Cargo. Each target uses exact nanoseconds.

For a 1× target, Subrosa must finish within the Cargo time. A result can tie and miss a target.

The [native report](report.md) includes CPU, peak memory, retained files and measurements against the previous release.

| Host | Phases | Faster | Tie | Slower | Target met | Target missed |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Linux x64 | 31 | 14 | 17 | 0 | 16 | 14 |
| Linux ARM64 | 31 | 19 | 12 | 0 | 25 | 5 |
| Windows x64 | 29 | 15 | 12 | 2 | 14 | 14 |

## Worktrees and edits

| Phase | Linux x64 | Linux ARM64 | Windows x64 |
| --- | ---: | ---: | ---: |
| ripgrep worktree 1 build | 5.435 / 5.283 · tie · 1× pass | 7.406 / 6.477 · faster · 1× pass | 12.469 / 11.662 · tie · 1× pass |
| ripgrep worktree 2 build | 5.277 / 0.069 · faster · 10× pass | 7.398 / 0.049 · faster · 10× pass | 12.246 / 0.523 · faster · 10× pass |
| ripgrep worktree 2, first edit in a new worktree | 0.397 / 0.403 · tie · 1× miss | 1.163 / 0.532 · faster · 1× pass | 1.465 / 1.437 · tie · 1× pass |
| ripgrep worktree 2, edit again | 0.375 / 0.371 · tie · 1× pass | 1.140 / 0.503 · faster · 1× pass | 1.459 / 1.203 · faster · 1× pass |
| ripgrep worktree 2, undo | 0.375 / 0.016 · faster · 1× pass | 1.152 / 0.014 · faster · 1× pass | 1.443 / 0.077 · faster · 1× pass |
| ripgrep worktree 1, branch switch to a built commit | 0.365 / 0.008 · faster · 10× pass | 1.130 / 0.009 · faster · 10× pass | 1.431 / 0.069 · faster · 10× pass |
| ripgrep worktree 1, build from an empty target/ | 5.457 / 0.008 · faster · — | 7.354 / 0.009 · faster · — | 11.866 / 0.186 · faster · — |
| ripgrep warm no-op build | 0.059 / 0.008 · faster · 10× miss | 0.060 / 0.006 · faster · 10× pass | 0.126 / 0.051 · faster · 10× miss |
| hd-lang build --locked -j 2, warm no-op | 2.285 / 0.064 · faster · 10× pass | 0.640 / 0.079 · faster · 10× miss | 0.776 / 0.473 · faster · 10× miss |
| hd-lang build --locked -j 2, leaf edit | 9.467 / 10.053 · tie · 1× miss | 13.236 / 12.110 · tie · 1× pass | 13.793 / 14.959 · tie · 1× miss |
| hd-lang build --locked -j 2, deep edit | 12.053 / 13.003 · tie · 1× miss | 14.659 / 14.303 · tie · 1× pass | 16.209 / 16.396 · tie · 1× miss |

## Checks, tests, five clients, documentation and release builds

| Phase | Linux x64 | Linux ARM64 | Windows x64 |
| --- | ---: | ---: | ---: |
| ripgrep cold check, defaults | 2.896 / 2.929 · tie · 1× miss | 3.372 / 3.324 · tie · 1× pass | 6.360 / 7.093 · slower · 1× miss |
| ripgrep warm no-op check, defaults | 0.055 / 0.016 · faster · 10× miss | 0.064 / 0.015 · faster · 10× miss | 0.126 / 0.053 · faster · 10× miss |
| ripgrep edit, check, defaults | 0.183 / 0.141 · faster · 1× pass | 0.236 / 0.197 · faster · 1× pass | 0.362 / 0.311 · faster · 1× pass |
| semver cold test, test_version | 6.992 / 6.804 · tie · 1× pass | 8.601 / 8.131 · tie · 1× pass | 11.511 / 11.747 · tie · 1× miss |
| semver warm test, test_version | 0.065 / 0.024 · faster · 1× pass | 0.070 / 0.026 · faster · 1× pass | 0.138 / 0.046 · faster · 1× pass |
| semver warm test with no reuse, test_version | 0.065 / 0.028 · faster · 1× pass | 0.070 / 0.038 · faster · 1× pass | 0.138 / 0.089 · faster · 1× pass |
| semver edit, test, test_version | 0.218 / 0.224 · tie · 1× miss | 0.385 / 0.292 · faster · 1× pass | 0.821 / 0.989 · slower · 1× miss |
| ripgrep cold, 5 distinct worktrees per project | 21.877 / 5.471 · faster · 1× pass | 26.314 / 6.710 · faster · 1× pass | 45.763 / 12.604 · faster · 1× pass |
| ripgrep cold doc, defaults | 10.031 / 6.001 · faster · 1× pass | 11.477 / 6.843 · faster · 1× pass | 42.236 / 30.234 · faster · 1× pass |
| ripgrep warm doc, defaults | 0.067 / 0.017 · faster · 1× pass | 0.070 / 0.022 · faster · 1× pass | 0.204 / 0.055 · faster · 1× pass |
| ripgrep cold build --workspace, release | 13.812 / 13.897 · tie · 1× miss | 15.129 / 14.728 · tie · 1× pass | 25.770 / 26.093 · tie · 1× miss |

## Cold development builds

| Phase | Linux x64 | Linux ARM64 | Windows x64 |
| --- | ---: | ---: | ---: |
| semver cold build --workspace, dev | 0.277 / 0.284 · tie · 1× miss | 0.380 / 0.352 · tie · 1× pass | 1.144 / 1.065 · tie · 1× pass |
| image cold build --workspace, dev | 12.431 / 12.439 · tie · 1× miss | 13.978 / 13.858 · tie · 1× pass | 19.922 / 20.981 · tie · 1× miss |
| serde_json cold build --workspace, dev | 1.394 / 1.382 · tie · 1× pass | 1.824 / 1.839 · tie · 1× miss | 2.772 / 2.846 · tie · 1× miss |
| tokio cold build --workspace, dev | 5.392 / 3.387 · faster · 1× pass | 6.845 / 4.057 · faster · 1× pass | 10.899 / 6.025 · faster · 1× pass |
| uv cold build -p uv, dev | 95.998 / 94.791 · tie · 1× pass | 126.432 / 111.189 · faster · 1× pass | 149.795 / 156.621 · tie · 1× miss |
| bevy cold build -p bevy, dev | 107.866 / 109.663 · tie · 1× miss | 130.026 / 130.044 · tie · 1× miss | 170.376 / 176.859 · tie · 1× miss |
| wasmtime cold build -p wasmtime-cli, dev | 87.826 / 94.490 · tie · 1× miss | 117.419 / 111.681 · tie · 1× pass | 134.446 / 143.065 · tie · 1× miss |
| zed cold build -p zed, dev | 419.825 / 458.270 · tie · 1× miss | 434.871 / 467.521 · tie · 1× miss | — |
| iggy cold build -p server, dev | 88.222 / 90.476 · tie · 1× miss | 114.923 / 104.970 · tie · 1× pass | — |

The first ripgrep worktree supplies the tenth cold project. Windows enables `tokio/fs` for both tools on `hd-lang`.

The semver test phases share one warm Cargo time. A single run gives no estimate of variation.

## Test scheduling against v0.1.0

Read each pair as v0.1.0 seconds / candidate seconds. Both binaries must return the same named outcomes for the 63 cases of `uv-pep440`.

| Phase | Linux x64 | Linux ARM64 | Windows x64 |
| --- | ---: | ---: | ---: |
| Unchanged tests | 0.34259 / 0.33667 | 0.46613 / 0.45473 | 0.61322 / 0.60250 |
| Verify saved results | 0.72274 / 0.72233 | 0.99849 / 0.99954 | 1.81202 / 1.83763 |
| Five worktrees with two builds, two checks and one verification | 0.62591 / 0.60622 | 0.83634 / 0.81875 | 1.34874 / 1.29799 |

## Measurement controls

Each control uses the same candidate. The first row compares one client with five. The other rows give collection off / on in seconds.

| Phase | Linux x64 | Linux ARM64 | Windows x64 |
| --- | ---: | ---: | ---: |
| ripgrep cold, one / five clients in one worktree | 5.507200 / 5.432281 | 6.487164 / 6.603589 | 11.301148 / 11.632409 |
| ripgrep warm no-op, collector off / on | 0.006963 / 0.011559 | 0.007460 / 0.018479 | 0.060608 / 0.056066 |
| ripgrep cold, one client, collector off / on | 5.406347 / 5.507200 | 6.648502 / 6.487164 | 11.725575 / 11.301148 |
| ripgrep cold, five clients, collector off / on | 5.461841 / 5.432281 | 6.773671 / 6.603589 | 11.620011 / 11.632409 |

The five control clients share one worktree. The five-client Cargo comparison gives each client a separate worktree.
