# Subrosa v0.2 candidate benchmarks

Five concurrent ripgrep builds in separate worktrees took **72% to 75% less elapsed time** with Subrosa than with Cargo.
Subrosa used **80% to 82% less CPU time** in the same runs.
For cold development builds, Subrosa finished faster in 5 comparisons and tied in 23.
Windows could not complete Zed or Iggy.

[Phase comparisons](comparisons.md) · [Full native report](report.md) · [Commands](commands.csv) · [Timings](timings.csv) · [Retained files](retained.csv) · [Windows failures](windows.md)

![Elapsed seconds for five concurrent ripgrep builds in separate worktrees](worktrees.svg)

## Coverage

The driver and each candidate binary used commit [04f0ce2](https://github.com/rebasedinc/subrosa/commit/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc) on December 12, 2026 UTC.
Both the candidate and the earlier binary report version 0.1.0. Their commit IDs and executable digests distinguish them.
These measurements cover this commit and the three hosts below. They do not cover later revisions or macOS.

| Host | Commands | Cold projects | Cargo phases | Faster | Tie | Slower | Timing targets met |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Linux x64](linux-c8i-2xlarge/host-run.json) | 18/18 | 10/10 | 31 | 14 | 17 | 0 | 16/30 |
| [Linux ARM64](linux-c8g-2xlarge/host-run.json) | 18/18 | 10/10 | 31 | 19 | 12 | 0 | 25/30 |
| [Windows x64](windows-c8i-2xlarge/host-run.json) | 16/18 | 8/10 | 29 | 15 | 12 | 2 | 14/28 |

The driver accepted 52 commands with 112 timing pairs and 52 disk comparisons.
The timing pairs include 91 against Cargo, 9 against the previous release and 12 controls.
The Cargo phase counts include the cold projects. Each host has one elapsed-time comparison without a speed target.

A tie means that the elapsed time differs from Cargo by at most 10% of Cargo's time.
Targets use unrounded times. A tie can miss the 1× target.
The 10× target requires Subrosa to finish in one tenth of Cargo's time or less.
Each phase ran once. These observations cannot estimate variation or a Rust-wide average.

## Five concurrent worktrees

Each cell gives Cargo first and Subrosa second.
Each tool built ripgrep 15.2.0 in five separate worktrees with empty targets.
Elapsed time covers the first launch through the last exit. CPU time adds work across cores.

| Host | Elapsed seconds | CPU seconds | Peak MiB | Retained MiB |
| --- | ---: | ---: | ---: | ---: |
| Linux x64 | 21.877 / 5.471 | 128.742 / 23.160 | 2,810.7 / 653.1 | 1,030.1 / 377.3 |
| Linux ARM64 | 26.314 / 6.710 | 154.098 / 27.817 | 3,269.2 / 650.4 | 1,031.4 / 378.3 |
| Windows x64 | 45.763 / 12.604 | 261.234 / 51.688 | 5,837.7 / 1,116.0 | 1,368.7 / 497.4 |

Linux accounts for each workload in a cgroup. Its memory peak includes file cache charges.
Windows uses a Job Object and reports peak committed memory. Compare memory only within a host.
Retained space includes targets, the store and the private package home. The lab counts hard links once.
These values do not measure disk writes or temporary space at peak use.

## Other results

- **Second worktree.** Subrosa met the 10× target on all three hosts. The two-worktree comparison missed the 2× disk target on every host.
  That disk target excludes the package home.
- **Cold projects.** Tokio finished faster on all three hosts. The ARM64 ripgrep and uv builds also finished faster.
  All other completed cold development builds tied. The first worktree supplies the ripgrep result.
- **Slowdowns.** On Windows, the cold ripgrep check took 7.093 seconds with Subrosa and 6.360 with Cargo, an increase of 11.5%.
  The semver edit and test took 0.989 seconds with Subrosa and 0.821 with Cargo, an increase of 20.5%.
- **Scheduling.** All nine `fresh-uv` comparisons tied [v0.1.0](https://github.com/rebasedinc/subrosa/commit/c2aeb142d5381054eb7516235b3125552165c550).
  The candidate matched the named outcomes of all 63 `uv-pep440` cases. The largest elapsed difference was 3.8%.
- **Collection cost.** Turning collection on changed a warm no-op by +4.6 ms on Linux x64, +11.0 ms on ARM64 and −4.5 ms on Windows.
  Each cold control stayed within 4%. Treat small differences with care. No result subtracts the control time.

## Conditions and evidence

Each disposable host had 8 logical CPUs and 16 GiB of memory.
Linux used CPUs 2 through 7. Windows used the default allocation with Defender real-time protection on.
The x64 hosts used Intel Xeon 6975P-C processors on c8i.2xlarge. Linux ARM64 used c8g.2xlarge.
The [benchmark protocol](https://github.com/rebasedinc/subrosa/blob/04f0ce2e76efcfd96709e2a202fbfe6ba9185adc/benches/README.md) lists project pins, toolchains, settings and checks.
Each host had Node.js 26.13.1 for `hd-lang`. Windows enabled `tokio/fs` for both tools in that project.

| Host | Measurements | Hardware and compiler | Executables | Command receipts |
| --- | --- | --- | --- | --- |
| Linux x64 | [Trials](linux-c8i-2xlarge/lab.jsonl) | [Host](linux-c8i-2xlarge/host.json) | [Digests](linux-c8i-2xlarge/binaries.json) | [Steps](linux-c8i-2xlarge/steps.jsonl) |
| Linux ARM64 | [Trials](linux-c8g-2xlarge/lab.jsonl) | [Host](linux-c8g-2xlarge/host.json) | [Digests](linux-c8g-2xlarge/binaries.json) | [Steps](linux-c8g-2xlarge/steps.jsonl) |
| Windows x64 | [Trials](windows-c8i-2xlarge/lab.jsonl) | [Host](windows-c8i-2xlarge/host.json) | [Digests](windows-c8i-2xlarge/binaries.json) | [Steps](windows-c8i-2xlarge/steps.jsonl) |

The CSV field `source_line` starts at 1 in the corresponding host's `lab.jsonl`.
Each row in `commands.csv` includes setup and cleanup time. Use `timings.csv` for the elapsed and CPU time of each tool.
