# Where Subrosa wins, ties, and loses

The December 10 candidate was `888d0934`. A win uses over 10% less elapsed time than the comparison tool. A loss uses over 10% more.
A tie falls within the 10% band. It establishes no material difference on the measured host.
Each December 10 pair ran once. Each older campaign below names its own revision or links its records.

## Daily workflows against Cargo

All twelve commands finished on each of four hosts. Each command can measure several phases.
The table counts 31 Cargo comparisons per host. It counts the ten-commit replay once, using its total.
The raw data also give each replay commit, the plan explanation control, and the client-count control.

| Host | Wins | Ties | Losses | Unranked |
| --- | ---: | ---: | ---: | ---: |
| macOS Arm64 | 23 | 7 | 1 | 0 |
| Linux x64 | 17 | 13 | 1 | 0 |
| Linux Arm64 | 27 | 4 | 0 | 0 |
| Windows x64 | 5 | 2 | 0 | 24 |

For the warm ripgrep build, Cargo took 12.62× as long on macOS, 7.58× on Linux x64, and 7.31× on Linux Arm64.
For the second worktree, Cargo took 52.06×, 120.34×, and 148.57× as long on those hosts, respectively.
On macOS, the cold release build took 13.492 s against Cargo's 11.784 s. On Linux x64, the semver edit-and-test took 449 ms against 357 ms.

The Windows driver suppressed ripgrep's Cargo project flags. The table ranks the seven semver phases and leaves all 24 ripgrep phases unranked.
The recorded Windows warm build took 66.8 ms against 121.4 ms with Cargo.
Cold documentation took 20.069 s against 12.282 s. The ten-commit replay took 33.547 s against 28.857 s.
Cargo can retain an old Git revision on this replay. These Windows timings cannot establish equal-work performance. [Daily measurements](README.md) · [Project flag correction](raw/2026-12-10/additional/follow-up.md)

## Cold builds against Cargo

| Project | Linux x64 | Linux Arm64 | Windows x64 |
| --- | --- | --- | --- |
| semver | Win | Win | Win |
| image | Tie | Tie | Tie |
| serde_json | Tie | Tie | Tie |
| ripgrep | Tie | Win | Missing |
| Tokio | Win | Win | Win |
| uv | Tie | Missing | Missing |
| Bevy | Tie | Win* | Missing |
| Wasmtime CLI | Tie | Tie | Tie |
| Zed | Missing | Missing | Missing |
| Iggy | Tie | Tie | Missing |

Subrosa finished first in 18 of 22 pairs. Eight differences exceeded 10%. Fourteen were ties.
Eight of the planned 30 comparisons lack a valid pair. The 95% target requires Bevy and Zed wins.
The Mac Wasmtime CLI build completed while another gate ran. It supplies a functional check only.

\* The Bevy Arm64 import reported 438 unsupported items and seven translation boundaries. Both requested builds exited successfully.
The comparison did not establish application equivalence. Windows stock Cargo hit the MSVC limit in Bevy and a missing libc constant in Iggy.
Missing cells also include incorrect compiler settings and runner deadlines. [Cold-build coverage, compilers, and raw samples](raw/2026-12-10/additional/follow-up.md)

## Saved tests against earlier Subrosa builds

Each project compared the same named cases on both archives. Each workload ran on Linux x64, Linux Arm64, and Windows x64.
The earlier archive was `d64127b8`, except for Windows ripgrep, uv, and Zed, which used `3a6f697`.

| Workload | Wins | Ties | Losses | Where the candidate took over 10% longer |
| --- | ---: | ---: | ---: | --- |
| Reuse unchanged tests | 1 | 14 | 0 | None |
| Verify saved tests by rerunning them | 0 | 6 | 9 | Linux x64 Tokio, uv, Zed. Linux Arm64 semver, ripgrep, Tokio. Windows semver, Tokio, uv. |
| Five worktrees with two builds, two checks, and one verification | 4 | 8 | 3 | Linux x64 Zed. Linux Arm64 ripgrep and Zed. |

On Windows, uv verified all 63 cases in 1.871 s. The earlier archive took 1.615 s. Zed verified 19 cases from its collections package.
Those tests do not qualify a full Zed workspace build. [Original archive pairs](raw/2026-12-10/additional/README.md) · [Windows follow-up](raw/2026-12-10/additional/follow-up.md#paired-measurements)

## Competitor comparisons

| Workload | Result | Limit |
| --- | --- | --- |
| Second ripgrep worktree, `bef88a07` | Subrosa beat the fastest setup with correct output on macOS and both Linux hosts. Mitts was closest on all three. | The Windows sample also finished first. Its Cargo tools suppressed project flags. |
| Five concurrent Tokio builds, `bef88a07` | Subrosa beat the fastest valid setup on all four hosts. Mitts was closest on three hosts and mbx on Linux x64. | Cargo with one shared target produced warnings from another worktree's edit. |
| First build and first edit in the card | The first Mac build took 36.6% longer than Cargo. The first Linux x64 edit took 11.1% longer. | These steps precede or follow the timed second-worktree build. |
| Twelve worktrees per crate, 100 selected Linux x64 crates | Against Cargo, 100 wins. Against Mitts, 16 wins, 56 ties, 28 losses. | Total time was 20.0 s for Subrosa, 20.5 s for Mitts, and 72.0 s for Cargo. The selection favored short builds. |
| rustls tests on Linux | Subrosa beat the fastest valid setup on x64 (1.487 s against 2.196 s) and Arm64 (2.264 s against 3.646 s). | The card lacks an eligible macOS or Windows test timing. |
| Undeclared build inputs, six cases per host | Subrosa returned four correct outputs and stopped two builds. The tested competing setups returned six stale outputs each. | The two stopped builds required undeclared environment variables. |
| Bevy CI runner minutes | No timed result. | The CI comparison requires a published release. |

The earlier trials also measured Cargo with sccache, Kache, mbx, Mitts, Nextest, cargo-rail, and a Cargo fork.
The Forge and Flint results distinguish their own compilers from the matched LLVM runs. Blaze used its own defaults.
The data file includes the individual comparisons and identifies known exclusions. [Card records](hero/README.md) · [Competitor study](gap/README.md) · [Follow-up investigations](gap/2026-12-09/README.md) · [Repeated trials](additional/README.md)

## CPU, memory, storage, and runtime

Each cell lists wins / ties / losses for the measured quantity. Lower values win.
RAM measures the peak for the process tree. Device writes measure the host during the command and can include other activity.

| Suite | CPU time | Peak memory | Device writes |
| --- | ---: | ---: | ---: |
| 100 ranked daily phases | 59 / 34 / 7 | 80 / 16 / 4 | 67 / 10 / 21, with 2 zero-baseline comparisons unranked |
| 22 cold builds | 7 / 15 / 0 | 16 / 4 / 2 | 8 / 4 / 10 |
| 45 saved-test comparisons | 10 / 23 / 12 | 5 / 33 / 7 | 16 / 10 / 19 |

The two-worktree per-file allocation missed the 2× target on every host.
Cargo-to-Subrosa allocation ratios were 1.389 on macOS, 1.099 on Linux x64, 1.095 on Linux Arm64, and 0.907 in the Windows record.
Counting unique physical blocks on macOS gave 2.055×. Copies can share blocks on APFS. [Disk measurements](raw/2026-12-10/report.md) · [Storage accounting](gap/2026-12-09/README.md#l13-mac-worktree-storage)

The runtime wake limit is 50 µs at the 99th percentile. Each recorded host met it.
The first Linux x64 median round trip took 20.626 µs against a 20 µs limit. A second host measured 5.666 µs.
Model microbenchmarks, engine timings, Cargo-only baselines, and the Tokio disk workload have no paired competitor. [Runtime samples and limits](raw/2026-12-10/additional/follow-up.md#runtime-wake-latency) · [Standalone measurements](raw/2026-12-10/additional/README.md)

## Compatibility and distribution

| Check | Result | Scope |
| --- | --- | --- |
| Top 1,000 Cargo builds | 854 of 867 judged crates matched (98.50%). Thirteen differed. | Cargo failed on 127. Six lacked prerequisites. [Per-crate results](compatibility/README.md) |
| Registry resolution | Subrosa resolved 387,555 of 391,462 roots (99.00%). Both tools succeeded on 387,507. | Versions, features, and bindings matched exactly on 310,330 joint successes (80.08%). [Resolver results](resolution/README.md) |
| Bun migration | All three Rust workflows passed the same 57 HPACK tests. The original and exported builds passed the same 116 Bun runtime cases. | Bun supplied the native build. All three standalone Rust binary links lacked C++ symbols. [Bun results](bun/README.md) |
| Executable size at `ba27fda6` | Subrosa was smaller than Cargo on macOS (30.5%), Linux x64 (24.0%), and Linux Arm64 (36.4%). | The Windows executable was 42.8% larger. Six later archives have standalone sizes at `888d0934`. [Byte counts](release/README.md) |
| Protected team cache on macOS | A fresh store restored `regex-syntax` over loopback in 504 ms. Cold Cargo took 2.028 s. | A protected Subrosa build took 2.585 s before the 55 ms publication. The restore used previously built outputs. [Setup and eligibility](../docs/guides/ci.md#share-a-protected-branchs-builds) |

## Individual results

The tab-separated file lists the baseline, Subrosa value, unit, percentage change, outcome, eligibility, revision, and source of each measurement.
A positive change means Subrosa used more time or resources. A missing counter has an empty value.
The revision column gives the driver revision when the executable omits its revision.
Filter by suite and metric. Replay totals include the individual commits. Card totals and their component steps describe the same trials.
Earlier repeats and separate workloads do not form one release-wide win percentage. [Download the comparison data](raw/2026-12-10/comparisons.tsv.gz)
