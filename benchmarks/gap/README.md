# Measure-first gap and homepage card, December 8, 2026

This study used a development build. [v0.1 release benchmarks](../README.md)

Each tool ran once on each host (owner, 2026-12-08). Each pair gives the other tool first and subrosa second, in
milliseconds of wall time. A **loss** marks a row where subrosa took more time. Each directory below holds the raw
records, the logs, and the host description of one session. See the [December 9 follow-up](2026-12-09/README.md).

subrosa ran from the commits `b716535`, `b7a6256`, `ac3c23a`, and `bd2567e` of `task/perf-measure`, which the tag
`measured/perf-gap-20261208` keeps. These commits change only
`xtask/`, `benches/`, and `benchmarks/`. Their `src/`, `Cargo.toml`, `Cargo.lock`, and `build.rs` equal those of
`main` `059b0d8`, so each session measured the same `sr`.

| Host | Hardware | CPUs of the lab | Directory |
| --- | --- | --- | --- |
| Linux x64 | AWS c8i.2xlarge, on demand | 2 to 7 | [linux-x64](linux-x64/) |
| Linux Arm64 | AWS c8g.2xlarge, on demand | 2 to 7 | [linux-arm64](linux-arm64/) |
| Windows x64 | AWS c8i.2xlarge, on demand | Host scheduler | [windows-x64](windows-x64/) |
| macOS Arm64 | Apple M1 Pro, 10 CPUs | Host scheduler | [macos-arm64](macos-arm64/) |

Other work held the Mac at a load average of 30 to 50. The Mac timing rows are not evidence, so this page gives no
Mac time except probe P0. The stale corpus measures correctness, so its Mac result counts.

| Tool | Version |
| --- | --- |
| Kache | 2.4.0 |
| Mitts | 0.5.10 |
| sccache | 0.20.1 |
| Nextest | 0.9.152 |
| Mr. Boxington | 1.31.0 |
| Forge | v0.1.8 (`971009de`) |
| Flint | nightly (`e68e3673`, 2026-12-08) |

Forge and Flint each pass `-Zcodegen-backend=<library>` to rustc. Their wrappers also select which crates use that backend.
A direct library selection uses the native backend contract. A workflow that needs wrapper routing uses an external driver.
[Forge wrapper](https://github.com/0xtlt/forge/blob/971009de17c8291a6086274a6cd971573eedddd0/crates/forge-tool/src/wrapper.rs#L3745)
and [Flint wrapper](https://github.com/Ataraxy-Labs/flint/blob/e68e3673b69486d32b3b265d0ca20d8edafbaf18/crates/flint-tool/src/wrapper.rs#L3507).

## 1. Mitts on each native host

The Mac cold-check loss of the earlier record (5.815 s against 4.212 s) has no cause in Mitts. The subrosa cold check
of the Mac has two modes in each pairing, about 3.7 s and about 5.6 s, with the same CPU time. Cargo's own check shows
the same two modes. No Mitts process remains after a Mitts check. Linux Arm64 shows one mode only (3.59 to 3.71 s). A
wait of the Mac on its network or its disk is a possible cause. No measure proves it yet.

| Measure | Linux x64 | Linux Arm64 | Windows x64 |
| --- | ---: | ---: | ---: |
| cold build, defaults | 6,497 / 5,737 | 6,884 / 5,801 | 16,812 / 14,074 |
| edit, build, defaults | 1,613 / 358 | 2,384 / 397 | 3,405 / 1,203 |
| clean rebuild, defaults | 33 / 11 | 32 / 10 | 269 / 181 |
| body edit | 651 / 375 | 1,267 / 417 | 1,583 / 1,236 |
| signature edit | 718 / 574 | 1,347 / 627 | 1,958 / 1,704 |
| replay of 10 commits, total | 17,168 / 24,136 **loss** | 23,107 / 25,905 **loss** | 41,454 / 51,673 **loss** |
| worktree 2 build | 45 / 40 | 53 / 41 | 4,543 / 669 |
| first edit in a new worktree | 1,617 / 1,358 | 2,430 / 1,547 | 1,500 / 2,721 **loss** |
| five concurrent clients | 5,941 / 5,543 | 6,964 / 5,821 | 20,128 / 14,800 |

The first concurrent-client runs failed because the session script put `--clients` before `--against`. The later
sessions ran the row again.

## 2. Forge and Flint

Forge and Flint replace the code generator of rustc. subrosa ships no code generator, so they are no competitors of
11.14 (owner, 2026-12-09), and each row below is a published number with no gate. Only the LLVM arm (`--llvm`) is
equal work. They ran on Linux only: neither has a native Windows build, and the Mac takes no release younger than the
seven-day cooldown of `~/machine`.

The valid rows are those of the Arm64 session `20261209T001932Z`. Before it, `forge doctor` and `flint doctor`
passed with the environment of the lab, and a build loaded each plugin. That session also made the parent
directories of each plugin unwritable for other users. In the earlier sessions, each tool took the same time with its
own generator and with LLVM, so its plugin probably did not load. Those earlier rows stay in the raw records only.

| Measure, Linux Arm64 | Forge | Forge, LLVM | Flint | Flint, LLVM |
| --- | ---: | ---: | ---: | ---: |
| cold check, defaults | 3,589 / 3,312 | 3,569 / 3,301 | 3,709 / 3,315 | 3,633 / 3,295 |
| edit, check, defaults | 161 / 135 | 155 / 132 | 157 / 134 | 161 / 136 |
| cold build, defaults | 5,260 / 5,977 | 6,451 / 5,988 | 5,520 / 6,022 | 6,733 / 6,018 |
| cold build, optimized dependencies | 5,443 / 9,051 | 10,210 / 9,083 | 5,557 / 9,033 | 10,593 / 9,033 |
| warm no-op build, defaults | 31 / 6 | 31 / 7 | 29 / 6 | 31 / 6 |
| clean rebuild, defaults | 448 / 15 | 507 / 28 | 10 / 9 | 23 / 9 |
| edit, build, defaults | 1,791 / 379 | 2,411 / 388 | 2,905 / 394 | 3,844 / 380 |
| body edit | 963 / 426 | 1,133 / 421 | 951 / 421 | 1,119 / 418 |
| signature edit | 1,530 / 625 | 1,356 / 642 | 1,525 / 628 | 1,307 / 619 |

At equal work, with LLVM, subrosa wins each row. Their own code generator takes less time in each cold build, which
is a gain of code generation and not of reuse. subrosa wins each check, no-op, clean rebuild, and edit in both arms.

## 3. Probe P0 on the Mac

One run of Cargo with `-Ztime-passes` on the pinned nightly, at a load average of 10 to 15. The shares sum the passes
of all rustc processes, so they are shares of compile work, not of wall time. Codegen is `codegen_crate` and
`finish_ongoing_codegen`. The harness and the logs are in `~/.local/state/subrosa/qualification/toolchain-p0-20261208/`.

| Workflow | rustc processes | Compile work (s) | Frontend | Codegen | Link |
| --- | ---: | ---: | ---: | ---: | ---: |
| cold check | 54 | 22.67 | 83.6% | 7.0% | 9.4% |
| check after a body edit | 1 | 0.18 | 98.9% | 0.0% | 1.1% |
| cold build | 53 | 44.71 | 72.1% | 22.0% | 5.9% |
| build after a body edit | 1 | 0.78 | 38.0% | 36.7% | 25.3% |
| build after a signature edit | 4 | 0.79 | 42.2% | 36.2% | 21.6% |
| cold test build | 80 | 69.78 | 57.4% | 34.6% | 7.9% |
| cold release build | 54 | 66.36 | 43.1% | 53.8% | 3.0% |

A faster backend can save at most the codegen share: about a third of an edit build, and half of a release build. A
check gains nothing. TC0.1 still needs a second run on a quiet Mac to show the dispersion.

## 4. Top crates in 12 worktrees, subrosa as a trial

Linux x64, session `20261209T001932Z`, at `bd2567e`: the 100 crates of the compatibility list that built as under Cargo
in the least time. Each tool built 12 fresh worktrees of each crate at once, cold, offline after its own fetch.
subrosa ran as a trial. The raw record gives each crate, each miss, and each sample.

| Tool | Wall (s) | CPU (s) | Reported build units | Device writes (GiB) | Largest peak (MiB) | Crates slower than subrosa |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Cargo | 72.0 | 408.4 | 1,812 | 0.11 | 1,253 | 100 |
| Mitts | 20.5 | 55.0 | 250 | 0.12 | 211 | 30 |
| subrosa | 20.0 | 43.3 | 356 | 1.08 | 214 | - |

No crate failed. subrosa used less wall time than Cargo on each crate. Mitts used less wall time than subrosa on 70
crates. The device counter includes delayed writes. The subrosa counter also included build-script executions.
The [phase measurements](2026-12-09/README.md#l6-twelve-worktrees) distinguish these costs.

The first two sessions stopped early on two harness defects. Commit `ac3c23a` fetches the sources of a trial in an
imported worktree that the study does not measure. Commit `6ddf599` gives each crate its own Cargo home and counts
the compiles of Mitts from its line `[mitts::stats] compiled=N`.

## 5. Stale reuse

Each case changes an input that the build reads and does not declare. A clean Cargo build gives the expected output.
Each host gave the same verdicts. Forge and Flint ran on Linux only.

| Case | Cargo, sccache, Kache, Mitts, Mr. Boxington, Forge, Flint | subrosa |
| --- | --- | --- |
| build script reads a file that it does not name | wrong | correct |
| build script reads a variable that it does not name | wrong | failed |
| build script reads a file outside its package | wrong | correct |
| proc macro reads a file | wrong | correct |
| proc macro reads a variable | wrong | failed |
| build script reads the commit of its repository | wrong | correct |
| **wrong results of 6** | **6 each** | **0** |

subrosa returned no wrong result. In the two variable cases, the build stopped: a subrosa trial gives no undeclared
variable to a build script or a proc macro (`NotPresent`). Cargo builds these two cases.

## 6. Homepage card views

| Host | View | subrosa | Cargo | Other setups | Invalid |
| --- | --- | ---: | ---: | --- | --- |
| Linux x64 | worktrees | 38 | 5,642 | sccache 3,638, Kache 314 | - |
| Linux Arm64 | worktrees | 38 | 6,281 | sccache 4,409, Kache 251 | - |
| Windows x64 | worktrees | 676 | 11,895 | sccache 9,771, Kache 4,593 | - |
| Linux x64 | parallel | 6,202 | separate 18,539 | shared 6,018, Mitts 9,560 | Cargo, shared target |
| Windows x64 | parallel | 17,788 | separate 35,291 | shared 15,900, Mitts 29,808 | Cargo, shared target |
| Linux Arm64 | parallel | 6,567 | separate 18,582 | shared 7,827, Mitts 9,623 | Cargo, shared target |
| Linux x64 | tests | 1,487 | `cargo test` 2,196 | Nextest 2,362, Kache + Nextest 2,662 | - |
| Linux Arm64 | tests | 2,264 | `cargo test` 3,773 | Nextest 3,646, Kache + Nextest 3,791 | - |

With one shared target directory, Cargo gave four of five worktrees the warning of another worktree's edit. So it
reused another worktree's output, and the card must not use it. In the Linux x64 tests view, each check passed: 542
of 542 cases equal the fresh outcomes of `cargo test`, `--verify-reuse` found 0 differences, and both tests whose input
changed failed, on both Linux hosts. The parallel and tests views of the first Linux sessions had two harness
defects, so they stay in the raw records only: a check that read a library path that Cargo does not write, and an
option that `sr test` rejects. The Windows tests view has no result. In the first session it did not run: the dev
dependency `rcgen` of rustls builds `aws-lc-sys`, which needs NASM, and the host has none. In the second session, with `AWS_LC_SYS_PREBUILT_NASM=1`, the full suite of
subrosa stopped with SR5032: `C:\Program Files (x86)\Windows Kits\10\include\10.0.28000.0\cppwinrt` changed while
subrosa used it. subrosa then publishes no result that could mix two states of its inputs. Which process changed the
Windows SDK on the new host is not known.

The CI view needs a published release, because the installer of each runner needs one. Its workflow is ready in
`~/rebased/subrosa-bench`, not pushed.
