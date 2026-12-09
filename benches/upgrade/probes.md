# Stock compiler probes

Use the [control](control.md) for the source pins, locks, expected outputs, and thresholds.
The archived probe scripts and raw records are under the revision evidence directory for the upgrade.

## First edit in a new worktree

The probe captures Cargo's full-debug ripgrep invocation and runs its final rustc action in two clean worktrees.
The native dependency paths stay fixed. Each arm receives its own writable incremental directory.
The seed arm copies the slot and verifies each file's digest before the compiler starts.
Its time includes the copy and the verification. Each executable prints the expected text after the frozen edit.
The clean Cargo build supplies the independent executable result.

| Host and compiler | Compiler output path | Empty slot (s) | Private seed (s) | Same-root warm slot (s) | Objects reused from seed |
| --- | --- | ---: | ---: | ---: | ---: |
| Mac arm64, pinned nightly | Different absolute paths | 1.336 | 1.297 | 0.424 | 0 of 256 |
| Mac arm64, 1.100.0 | Different absolute paths | 1.397 | 1.572 | 0.427 | 0 of 256 |
| Mac arm64, pinned nightly | Same relative path in each root | 1.344 | 0.570 | 0.427 | 254 of 256 |
| Linux x64, pinned nightly | Same relative path in each root | 1.856 | 0.518 | 0.373 | 254 of 256 |

The nightly flag `-Zassert-incr-state=loaded` confirms that rustc loaded the copied dependency graph.
The probe counts object inodes that the stock compiler keeps through hard links.
A Mac probe changed the source path alone and reused 254 objects. Changing only the output path reused zero.
Both relative output directories held their own files. The old worktree was absent for the final executable run.
LLDB resolved `rg::main` to `crates/core/main.rs:43` in the Mac relative-path arm.
The Linux ripgrep run selected unpacked split debug information. Its debug inspection command failed.
A six-object Linux fixture reused five objects with a relative output path.
The executable matched clean rustc after removal of the first worktree and its output directory.
The executable with the shared debug path found all six split DWARF files and matched their IDs.
Five of these files kept the names of the first compile. With no shared debug path, only one file resolved.
The installed Linux `sr` path must also keep these files through store eviction.

The six-object Windows x64 MSVC fixture reused five objects with the same relative output path.
It reused zero with different absolute output paths. Each executable printed `7 1 2 3 4 5` after removal of its first worktree.
Clean stock rustc produced the same output. Native MSVC produced a 1,314,816 byte PDB in each arm.
LLVM 23.1.6 matched each PDB's GUID and age to its executable.
It confirmed the checksums and line entries for all seven current source files.
This verifies the native fixture. The installed Windows results appear below. Its first-edit timing stays open.

These are compiler probes. The worktree performance gate requires paired runs of ordinary installed `sr` commands.

## Installed Mac worktree

The release binary with the publication check came from `938c96b1`.
Its SHA-256 was `9f0306be79798c8ea4b9a5de77b6a29f462696737a789d0f13273cd830010122`.
Three quiet pairs ran the frozen full-debug ripgrep edits.
The candidate and clean Cargo produced the expected output at each step.

| Endpoint | Frozen Subrosa (s) | Candidate (s) |
| --- | ---: | ---: |
| Unchanged in the new worktree | 0.252 | 0.300 |
| First edit | 1.928 | 0.804 |
| Second edit | 0.754 | 0.759 |
| Undo | 0.217 | 0.218 |
| Unchanged plus first edit | 2.180 | 1.089 |

The median paired first-edit saving was 1.139 s and 59.0%. The control noise floor was 85 ms.
The installed trace showed zero compiler starts for the unchanged worktree and one for its first edit.
The executable matched clean Cargo after removal of the first worktree. LLDB resolved `crates/core/main.rs:43`.
An earlier candidate compiled during the unchanged command. Its record keyed the generated output link.
The corrected candidate omits that link's kind from the key.
Three separate pairs compared the same edit in the installed candidate at `03132a9a`.
The new worktree took 0.804 s. The warm slot took 0.772 s.
The median paired gap was 32 ms, below the 85 ms noise floor.
Keep Linux and Windows first-edit qualification open.

## Downstream and cross-mode reuse

The pinned nightly rejects `-Zpublic-api-hash` on a compile. The frozen globset body and API changes both rebuilt
five actions on the Mac control. Both reached the expected native output. A separate stock consumer saw a changed
layout and rejected a future that held an `Rc` across an await. It built again after the repair.
Keep downstream invalidation until the selected compiler supplies compatibility evidence.
[Rust compiler tracking issue](https://github.com/rust-lang/rust/issues/158844).

On Mac arm64, installed `8e90fe57` rebuilt `globset`, `grep-cli`, `grep`, `ignore`, and `rg` after either frozen edit.
Both executables printed the same two matches as fresh Cargo. The compiler started the Apple SDK linker in each ordinary build.
The body edit spent 80.754 to 82.265 ms in the linker process. The API edit spent 74.947 to 76.496 ms there.
The bounds use the kernel's process start time and the samples around exit. Each interval comes from one run.
Separately, stock rustc reported 109.212 ms and 117.938 ms in its `run_linker` pass for the fresh Cargo builds.
The process observations, compiler reports, and executable results are under `u3-native-link/`.

The pinned nightly rejects loading the semver check slot for a build. A separate stock consumer printed
`1.2.3` from clean outputs and from the native build after the check. The edited source gave its required error.
Stable 1.100.0 supplied the native build and consumer result. The probe certifies no cross-mode reuse on stable.
[Upstream incremental work](https://goals.rust-lang.org/2026/incremental-system-rethought.html).

## Cold Zed tail

The last action, `fs_benchmarks`, ended at 250.890 s. `dotenv` ended at 250.518 s.
Moving only the last action can save at most 0.372 s. Its two recorded lookups took 18 and 11 μs.
`remote_server`, `editor_benchmarks`, and `collab` also ran near the end.
`accesskit_consumer` waited for a claim for 132.31 s before it could start.
The release chain reached `gpui_linux` through this library.
The replay held readiness fixed. Selecting by queue age placed this claim later.
Selecting by remaining graph depth placed the claim earlier.
The replay supplies no estimate of the build wall time.

The control trace shows 193 memory waits. Of these, 191 started between 180 and 240 s.
At 240 s, four active actions reserved 29.61 GiB. Their individual RSS peaks sum to 4.05 GiB.
The sampled cgroup peak rounds to 32.00 GiB at 215.99 s. The cgroup recorded no swap.
The final cgroup sample includes 26.72 GiB of file pages, of which 5.51 GiB were dirty.
The individual peaks and the cgroup charge measure different quantities.
The admission calculation currently counts the full size of every library in a link closure.

### Paired cold comparison

The candidate at `90bb425f` added 19 ms of startup weight per cold action.
Three untraced pairs per project used the frozen control on one Linux x64 host.
Each build used 12 CPUs, a 32 GiB memory limit, and no swap.
All commands succeeded. Each Zed executable emitted the same nonempty action dump as clean Cargo.

| Workspace | Median control (s) | Median candidate (s) | Median paired change (s) | Control noise (s) |
| --- | ---: | ---: | ---: | ---: |
| Zed | 252.968 | 254.193 | +0.542 | 1.897 |
| Bevy | 147.331 | 147.202 | +0.028 | 1.505 |

A positive change is slower. Both paired medians stayed within noise. Each missed the 5 s and 5% minimum saving.
Clean native Cargo took 258.943 s for Zed and 211.757 s for Bevy in separate runs on this host.
Each untraced Zed build reached 32 GiB. The Bevy builds peaked between 20.32 and 20.39 GiB.

The Zed control and candidate traces both ended at `remote_server`.
The control's chain ran through `accesskit_consumer`. The candidate's chain ran through `dap_adapters`.
Claim waits along these chains totaled 197.43 s in the control and 162.82 s in the candidate.
Token waits totaled 2.03 s and 40.95 s. The traced builds took 252.332 s and 251.383 s.
Both Bevy traces ended at `bevy_dylib` through the same chain. Their builds took 146.608 s and 146.558 s.
Commit `50f5581f` restored the previous claim weights. The cold upgrade gate stays open.

## Verified compiler snapshots

The installed macOS candidate at `ee1d7f36` used SHA-256 `df7ae85762f9dcf1754470dbd90538673002abdb24d3ac7dd8e8179c979aef30`.
The unchanged worktree started zero compilers. The edited build started one rustc for 567 ms.
LLDB located the ripgrep source after removal of the seed worktree.

A separate probe killed the initiating `sr` during a native macro invocation.
The compiler wrote under its private operation directory. The shared slot had an empty seal.
The next build and clean Cargo both printed `7`. A second `sr` run also printed `7`.
The archived commands and traces are under `u4-mac-snapshot/`.

The first verified macOS trial at `ee1d7f36` reached its 30-minute limit without a complete quiet pair.
A later installed build at `a3bfe516` completed three quiet pairs against the frozen control.
Its SHA-256 was `4218f77d0ba2c60155bcf77a79fa371e21d6d2b5694ac2c5e4667470bf49ab87`.
Every edit ran a fresh ripgrep process and produced the expected output.

| Endpoint | Frozen Subrosa (s) | Verified candidate (s) |
| --- | ---: | ---: |
| Unchanged in the new worktree | 0.251 | 0.245 |
| First edit | 1.929 | 0.923 |
| Second edit | 0.751 | 0.838 |
| Undo | 0.218 | 0.216 |
| Unchanged plus first edit | 2.180 | 1.200 |

The median paired first-edit saving was 1.008 s and 52.2%. The second edit took 88 ms longer by the paired median.
Three additional pairs compared the new worktree with a warm slot in the same worktree.
The three gaps were 53, 80, and 88 ms. The median was within the frozen 85 ms noise floor.
The raw turns and commands are in `u4-mac-verified-pairs/` and `u4-mac-verified-warm/`.

After the output-directory correction, `494a5d7e` missed the first-edit threshold in three quiet Mac pairs.
The control took 1.937 s and the candidate took 2.073 s. The paired slowdown was 129 ms against 85 ms of noise.
Every executable printed the expected output. The raw turns are in `u4-mac-output-link/`.

A separate four-case run varied which worktrees had `target/` before the first command.
With that directory in the seed worktree, 254 of 256 edited objects matched the seed bytes and predated the edit.
The two first edits took 0.922 s and 0.926 s. Without that directory, zero objects qualified. The edits took 2.038 s and 2.062 s.
In every case, the unchanged command created or retained `target/` in the edited worktree before its first edit.
The native object evidence and commands are in `u4-mac-target-cases/`.

A Windows qualification at `6e7c685d` returned the frozen control executable for both builds.
The two SHA-256 digests matched. Both builds had shared a Cargo target directory.
The control exposed a source-path difference through `file!()`. Cargo printed `src\main.rs`. The control printed `src/main.rs`.
The timing stopped before the first pair. Commit `641b9c6c` passes relative crate roots with the host separators.

### Linux split debug files

The pinned macOS compiler produced six ELF code-generation units for an x64 Linux library.
Two successive edits each reused five split debug files. Each generation used a private copy of the previous compiler state.
The experiment held immutable files by hard link during compilation. It linked matching output bytes to their original files after compilation.
It then removed the preceding worktree, output, and compiler state. LLVM verified all six original names and debug IDs at each step.
DWARF 4 and DWARF 5 gave the same counts. This experiment checked libraries on the Mac host.

The installed Mac binary at `494a5d7e` also built full-debug Linux x64 and arm64 libraries through `sr build`.
On each target, all six exported functions matched clean Cargo machine code before and after the edit.
After removing the seed checkout, LLVM resolved all six edited debug files to their recorded IDs in `dwo-v1`.
Each edit ran one compiler and shared zero companion names with the seed. These results cover the current native fallback.
The disassembly and companion paths are in `u4-linux-cross-build/receipt.json`.

At `1735fdd7`, the collector alone removes unused debug files. Two simultaneous publishers had tried to remove the same expired file. One failed.
Three x64 cross-build pairs made 35, 39, and 45 fewer allocation calls on an edit. Each build compiled once.
On both Linux targets, collection removed the preceding checkout's output. All six edited functions still matched clean Cargo machine code.
Each object named the debug file with its own DWARF ID. The collector left one verified output tree per target.
The failure, paired counts, and eviction receipts are in `u4-split-publication/`.

Commit `8e90fe57` keeps the debug path in the compiler slot and reuses existing lock paths.
The pending action record shrank from 472 to 448 bytes on Mac arm64.
The edited Linux x64 cross-build made 11 fewer allocation calls in all three pairs. Each produced the expected instructions for all six functions.
The first build used one more allocation in one pair and saved 15 and 14 in the remaining pairs.
The type layouts and allocation counts are in `u4-slot-paths/`.

Installed Linux x64 at `8e90fe57` used rustc `739adecd4` for three revisions of a full-debug executable.
Each program printed the same six values and source paths as clean Cargo.
After deleting the seed checkout and collecting the store, all six edited debug files still matched their executable's DWARF IDs.
The first collection kept one live output and six debug files. The second kept two live outputs and twelve debug files.
Successive revisions shared zero debug names. This qualifies the Linux fallback.

Three full-debug ripgrep pairs compared the frozen control and candidate on Linux x64. Three same-binary pairs measured noise.

| Endpoint | Control median (ms) | Candidate median (ms) | Paired saving (ms) | Noise (ms) |
| --- | ---: | ---: | ---: | ---: |
| Unchanged new worktree | 43.27 | 43.33 | −0.06 | 1.78 |
| First edit | 1,795.69 | 1,789.00 | 33.25 | 45.08 |
| Second edit | 372.12 | 401.26 | −31.80 | 10.46 |
| Undo | 20.69 | 25.31 | −5.12 | 2.96 |
| Unchanged plus first edit | 1,838.95 | 1,835.88 | 38.99 | 46.86 |

The first edit saved 1.81%. It missed the 200 ms and 15% thresholds.
The same edit took 1,619, 1,666, and 1,676 ms longer in new worktrees than in their same-root controls.
The native results, compiler identities, per-turn timings, and teardown receipt are under `u4-linux-native-pinned/`.

## Editor navigation

The same binary supplied projects to rust-analyzer `1.102.0-nightly (739adecd4)`.
In a native workspace and a Cargo import, go-to-definition selected `value` in the aliased dependency.
The host macro expanded to `7u32`. A saved type error yielded `E0308` at columns 27 through 57 on line 1.
The ordinary check reported the same span. The project graphs and server replies are under `u6-navigation/`.

At `ba11cff9`, the same language server opened a generated function in the build script's `OUT_DIR`.
It selected the five letters of the function name in both a native workspace and a Cargo import.
After the generator input changed, the editor and ordinary check reported E0308 in the generated file at columns 25 through 31.
A fresh Cargo check reported the same span. The project graphs and server replies are under `u6-navigation/generated/`.

In a virtual workspace, the check-on-save command received `.` and returned SR4003 for the workspace root.
With `{saved_file}`, rust-analyzer received rustc's E0308 on the saved member and cleared it after the repair.
The native workspace and the Cargo import passed with a linked project file and with project discovery.
The discovery commands and language server messages are under `u6-navigation/discover-file/`.

Rust Glancer v0.4.0 discovers workspaces through Cargo. Discovery runs Cargo metadata. The checker starts the Cargo executable.
Released native discovery and diagnostics remain open. [Discovery](https://github.com/rust-glancer/rust-glancer/blob/v0.4.0/crates/engine/workspace/src/cargo.rs) · [Checker](https://github.com/rust-glancer/rust-glancer/blob/v0.4.0/crates/lsp/engine/src/diagnostics/command.rs)

Five Mac clients ran together against one saved workspace at `494a5d7e`.
Two checks of the same edited bytes shared one crate compile. A different edit received its own `E0308` source span.
A fourth client ran the selected test against the edited value. Cancelling the fifth client preserved both saved files.
A final editor check of the saved file returned no diagnostics. The commands and replies are in `u6-five-clients/`.

Two Mac clients at `ca6e192c` checked different bytes at document version 7. Each diagnostic and fix identified the correct buffer.
After a crab emoji and an accented character, the compiler span began at column 60 in UTF-8, 57 in UTF-16, and 56 in UTF-32.
The client discarded a delayed reply after undo. The editor withheld a fix for another file and rejected an absolute read of the saved document.

A build script changed one byte in a private sibling file and restored its modification time. The previous editor then rejected code that stock rustc accepted.
At `071e7e6e`, the editor restored the saved bytes and returned the stock verdict.
Three Mac runs per revision checked the same buffer with 64 machine-applicable fixes.
The median CLI allocation count fell from 10,237 at `ca6e192c` to 9,546 at `071e7e6e`. These counts exclude the compiler process.
The buffers, results, and allocation counts are under `u6-editor/`.

### Snapshot recovery and debug file ownership

On Windows x64, separate release builds at `3f3dd9f4` and `641b9c6c` produced distinct executables.
The candidate's seed program printed `6 1 2 3 4 5` and reported the native relative crate path.
In the edited worktree, rustc finished. Subrosa refused publication with `SR5032` on the workspace root.
This run yielded zero timing pairs. The native PDB and first-edit qualification remain open.

A separate Windows trace compared each observed root entry before and after rustc.
The output helper added `target/` to the captured root. A recent source edit triggered validation of that directory listing.
The same build passed when `target/` already existed. Both passing edited executables produced the expected values and native paths.
Commit `b5f5cbf7` keeps compiler output links below an existing target directory.
Five Mac tests passed, including refusal to publish a build that read two source revisions.
Both foreign test targets type-checked.

The installed Windows x64 build at `b5f5cbf7` passed all four target-directory cases.
Each fresh process printed its expected values, relative crate path, and current manifest directory.
With existing target directories, four of six native objects had matching contents and predated the new compiler session.
After deleting the seed worktree, clean Cargo and the edited program printed the same output.
Two separate cold Subrosa stores produced identical executable and PDB bytes. The edited pair matched them.
LLVM matched the executable's GUID and age to the 1,241,088-byte PDB.
All seven source checksums and line tables resolved to the edited worktree.
The archived commands, raw products, and inspection are in `u4-windows-output-link/`. This run collected no timing pairs.

The recovery model checked 230 states and 763 transitions with two writers and a damaged source.
Each of five broken variants violated an invariant.
One variant refunded a failed restore while its partial copy still occupied disk.
Commit `b39c7fe6` removes those bytes before returning their reservation.

A native split-debug filename can already name a different file.
Commit `a3bfe516` refuses to publish that collision and preserves the original file.
The store regression accepted the conflicting publication on the previous revision.
The corrected regression passed. The Linux and Windows test targets type-checked on macOS.

Commit `6c09078c` fixes collection of an artifact in use.
Taking a file inside a previously selected output now cancels eviction of its containing directory.
The regression lost the file on the previous revision and retained it after the correction.

Commit `494a5d7e` formats a store hold from its first two to four path components.
Three paired Mac profiles counted allocation calls inside the ordinary CLI.
For a nine-crate store, `sr store stats` made 78, 85, and 72 fewer calls.
Settled unchanged checks reused all nine actions. Their allocation counts matched in each pair.
The fixture and counters are in `u4-store-recovery/holds_profile.py` and `holds-stats.json`.

## Coverage, fuzzing, and edit inputs

The installed macOS binary at `ee1d7f36` passed a real test with coverage.
A second test edit chose the other branch. Subrosa and `cargo-llvm-cov` agreed on both branch counts and the untouched function.
The state fuzz target completed 2,000 inputs with seed 731927 and reported no finding.

Three runs counted allocations and reallocations during the public edit reader call. Each input contained distinct paths and plain replacement text.

| Valid edit rows | Control calls | Calls after `1e41cb59` |
| ---: | ---: | ---: |
| 1 | 8 | 3 |
| 1,024 | 7,177 | 2,057 |
| 4,096 | 28,683 | 8,203 |

The reader now counts preceding lines only on a parse error. The caller owns each returned path and replacement.
The measurement covers the parser. It excludes the compiler, workspace copy, and command startup.

## Compiler flags

Commit `ea50c73f` reads the project's compiler options directly during import, planning, and compilation.
Three paired Mac profiles counted allocations during ordinary CLI commands on a nine-crate workspace with three explicit codegen options.
After each edit both arms compiled `lib0` and `app` and reused seven crates. Both final programs printed `11`.
The edited checks made 341, 340, and 339 fewer allocation calls. Their nine-action build plans made 86, 92, and 92 fewer calls.
Separate unchanged checks reused all nine crates. Their paired median allocation count did not change.
The commands and counters are in `u3-rustflags/`.
The manifest fuzzer completed 2,000 inputs with seed 731927 and reported no finding.

## Snapshot verification allocations

Commit `5013e8df` reuses path buffers while verifying or copying a directory of compiler files.
On macOS, both binaries ran the same 32-module program and printed `496`. They then verified the same store.
Each of three pairs went from 1,486 allocation calls to 1,416. Both arms verified 18 records and three trees.
The store held one compiler snapshot. The allocator counted the ordinary `sr store verify` command.
The profile and verified inventories are in `u4-snapshot-allocations/`.

## Affected build packages

The old Cargo-Rail comparison included nine import changes in the Subrosa plan for one edited file.
Committing the import left one changed file. Subrosa needed a completed workspace build to identify the affected packages.
With both builds recorded, both planners selected `math` and its consumer `app`. Both excluded `spare`.
In one semver trial, both tools selected `semver` for the edit to `src/lib.rs`.
On ripgrep, the original Subrosa plan marked ten workspace packages as roots for an edit to `crates/core/main.rs`.
The prerequisite closure contained 42 packages. The `grep-pcre2` compiler record examined the workspace root and read three other source files.
Commit `3c8fe3a9` keeps each requested root and distinguishes a directory's kind from its entries.
The corrected Subrosa plan and Cargo-Rail both requested only `ripgrep`. Subrosa retained the 34 packages its build required, including `ripgrep`.
Cargo-Rail marked its build evidence incomplete because it lacked build-script output.
Cargo-Rail 0.32.0 also emitted decisions for other work. These runs qualify the build package selection.
One release pair took 191 ms for Subrosa and 261 ms for Cargo-Rail. Preparing their build evidence took 8.167 s and 7.672 s respectively.
One pair gives no timing verdict. The plans and costs are in `u7-since/`.

At `23197a51`, three Mac profiles measured an affected build plan on nine crates.
Both binaries requested only `app`, kept all eight prerequisites, and started zero compilers.
Each pair went from 7,373 allocation calls to 6,806. The counts and binary identities are in `u7-since/allocations/`.

## CPU use in the cold build

Three empty-store Linux controls per project recorded CPU service for the entire build group, including its sampler.
The kernel allowed 12 logical CPUs and 32 GiB of memory. The first and last windows each cover 30 seconds.

| Project | Mean CPUs in first window | Mean CPUs in last window | CPU service divided by 12 |
| --- | ---: | ---: | ---: |
| Zed | 11.20 to 11.21 | 0.78 to 1.80 | 166.06 to 166.49 s |
| Bevy | 11.34 to 11.45 | 2.37 to 2.39 | 61.57 to 61.90 s |

The last column gives the minimum time for the observed CPU work at that capacity. Dependencies and admission can increase elapsed time.
In the separate Bevy control trace, `bevy_dylib` spent 28.335 s from process start through release.
Its compiler process took 28.332 s. Of that time, 28.287 s followed metadata publication.
In Zed, the final `remote_server` action spent 42.388 s waiting for its claim and 7.587 s waiting for memory.
The native process, its output publication, and the scheduler waits need separate measurements for a change to either path.
The samples and calculation are in `u5-cold-pairs/capacity.json` and `u5-cold-pairs/capacity.py`.

On the Bevy control, `bevy_dylib` finished 21.532 s after the next-to-last action. The scheduler experiment gave 22.076 s.
On Zed, `remote_server` finished 1.905 s later on the control and 1.641 s later in the experiment.
If all other action times stay fixed, these gaps bound the saving from shortening the final action alone.
The Zed target of 5% requires other actions to finish earlier too. See `u5-cold-pairs/last-actions.json`.

At `1591688c`, the selector borrows descendant prefixes and changed paths. Three nine-crate plans saved 363, 358, and 368 allocation calls.
All three requested `app`, kept its eight libraries, and started zero compilers. The raw allocation counts are under `u7-since/borrowed/`.

## Installed semver checks and tests

Three quiet Mac pairs compared release `8e90fe57` with `3f3dd9f4` on the frozen edits.
Both binaries matched the fresh Cargo error span, failing assertion, and repaired test. The unchanged check reused all three actions.

| Endpoint | Control (ms) | Candidate (ms) | Median paired change (ms) | Control noise (ms) |
| --- | ---: | ---: | ---: | ---: |
| Unchanged check | 22.44 | 21.48 | −11.52 | 21.15 |
| Passing edited check | 84.72 | 90.67 | +7.97 | 7.95 |
| Failing selected test | 447.79 | 491.17 | +47.30 | 21.66 |
| Failing check | 81.22 | 86.47 | +5.25 | 4.64 |
| Repaired selected test | 283.53 | 298.91 | +15.38 | 11.87 |

A positive change is slower. Each edit missed the 20 ms and 20% saving.
The failing selected test took 10.7% longer by the paired median. The raw commands and verdicts are under `u7-semver-edits/`.

The failing selected test consumed two prior snapshots with 4,547,827 logical bytes in 114 files.
It published 4,697,408 bytes in 116 files. Each snapshot file had a distinct file identity within its own tree.
The unchanged check published and consumed zero snapshot bytes. These byte counts give no duration for hashing.

## Startup on Mac

Three same-binary pairs and three control and candidate pairs used fresh `sr init` packages and independent stores on Mac arm64.
The paired median for init plus the first check rose 0.50 ms within 39.99 ms of noise.
The first check compiled one crate in every arm. It took 1.13 ms longer within 9.08 ms of noise.
The unchanged check started zero compilers and took 0.11 ms longer within 0.66 ms of noise.
Pinned Cargo checked all twelve exports. The control retained 49,827 file bytes per store and the candidate retained 49,921.
These totals count regular files once per inode. The full timings and store counts are under `u1/startup-pairs/`.

## Windows first-edit qualification

Both Windows x64 MSVC binaries built in separate targets. The host had 0.7% CPU use and 26.9 GiB free before the lab.
Release `3c8fe3a9` and control `3f3dd9f4` finished the first ripgrep trial with the expected program output.
Fixture cleanup then reported Windows error 145 on the reserved worktree parent. The three-pair comparison and warm-slot timings remain open.
A Mac regression produced the same failure with a report beside a registered checkout.
At `a1c1b794`, the benchmark removes its reserved directory after Git releases every registered worktree. The neighboring dirty worktree survived.
The native Windows timing and cleanup check remain open.
The original lab log and host teardown receipt are under `u4-windows-first-edit/`.

## File metadata and build-script reuse

A build script read the length of a regular file and passed it to rustc as an environment variable.
On macOS, release `8e90fe57` reused all three actions after the file grew from two bytes to five.
The executable still printed `2`. A fresh Cargo build printed `5`.
The tracer recorded only the kind of the path.
The installed commands and source fixture are under `u6-metadata/`. The regression at `4b41bf3a` also fails through `sr run`.

An installed selected test read the length directly. After the file grew, Subrosa and Cargo both ran the case and reported its failed assertion.

The candidate on macOS printed the same lengths as fresh Cargo. A second fixture declared the same input and read its modification time.
With identical file bytes, the candidate matched four fresh Cargo executables. The build script ran on each edit and reused its result between edits.
The build-script compile and the application compile still ran on both unchanged commands.

In two identical native compiles, pinned rustc called `fstat` on its stderr pipe. The kernel returned a different inode on the second compile.
Clang and ld also examined unnamed pipes. The raw calls establish a limit on reuse that validates the complete native reply.

At `48cff995`, the native length and timestamp regressions passed on Mac arm64, Linux x64, and Windows x64.
The link regression passed on both Unix hosts. The Mac trace fuzzer completed 2,000 inputs with seed 2711.
Rust 1.100.0 and the pinned nightly listed their emission types. Their dependency files named the source path.
Neither compiler supplied a certificate for the fields it consumed from a native metadata query.

At `c0aa3c11`, repeated metadata lookups share the first conversion of a native path.
An ordinary build script queried two paths either twice or 1,026 times. Each executable printed `3`.
Across three pairs, the repeated workload went from 45,736 to 35,648 median allocation calls in the CLI.
The two-query workload went from 36,487 to 35,618. These counts include the whole command.
The runs and the counting allocator are under `u6-metadata/`.

A build script read a file length of two bytes. Another process changed the file before the script read its new length of five bytes.
macOS and Linux x64 rejected publication. On Windows x64 at `0b1abd9d`, the program ran and printed `2 5`.
At `a8419557`, Windows x64 and Linux arm64 rejected publication. The next build read the stable length and printed `5 5`.
The same eight focused checks passed on each host. The native reports are under `u6-editor/`.

The Windows capture showed two successful handle queries. Both opens supplied security quality-of-service settings, so the tracer discarded both replies.
At `8d667247`, a Mac script that only read the workspace directory received SR5032 when an external writer changed its timestamp.
A script that created its own entry still succeeded. When both writers changed the directory, the executable still printed two timestamps.
The native captures and controlled writers are under `u6-editor/`.

On Mac arm64, a build script read the file ID of an unchanged sibling. Cargo and ordinary `sr check` passed.
At `071e7e6e`, the draft's private copy had another ID. The editor returned a false Rust error.
At `889cb35d`, a query by path returned SR5038 without a Rust error. A query through an open file still produced the false Rust error.
Two cold Cargo checks of the same buffer also differed when a script checked the edited file's ID.
An in-place save passed. A replacement save failed. The commands and replies are under `u6-editor/`.

An ordinary Mac build held a two-byte file open while a separate process replaced its name with a five-byte file.
The script read the lengths through the open file and the name. Subrosa returned SR5032 and published no executable.
With the same file at both reads, the program printed `2 2`. Both results are under `u6-metadata/`.

At `889cb35d`, Linux x64 and arm64 passed the two editor checks and the trace version check.
Windows x64 passed the trace version check. One editor check refused an unchanged dependency. The other refused the build script before it read the sibling.
Both returned SR5038. The native Windows editor checks remain open. The logs are under `u6-editor/`.

Five Mac clients checked five different buffers at `889cb35d`. Each received its own digest. The saved source kept its bytes.
Each private workspace retained a copy of one unchanged 4 MiB file. APFS reported the same clone ID and zero private bytes for all five copies.
A separately written copy of those bytes had a different clone ID and 4 MiB of private data.
This measures the file data. The limit for all retained workspaces on each supported filesystem remains open.

## Blaze on Mac

Blaze 0.20261105.4 identified compiler commit `16d1ffac1`. Fresh Cargo and Subrosa both used its installed sysroot.
Both printed only the lower-case match at the base. After the frozen body edit, both printed both matches.
The Blaze build reached `ignore` before the six-minute probe ended. There is no matched executable time.
The isolated daemon recorded its shutdown. The commands and program output are under `u7-blaze-ripgrep/`.

With only `XDG_CACHE_HOME` set, the installed Blaze daemon listened on the user's default socket.
At `da8ddf7f`, every command selects the trial's socket and state. The benchmark checks both paths before it starts a daemon.
A real `cfg-if` benchmark finished its cold, unchanged, and edited checks. A separate running daemon kept its PID, zero requests, and zero workspaces.
This single trial qualifies process isolation. The raw commands and both status reports are under `u7-blaze-ripgrep/`.
[Blaze socket and state selection](https://github.com/indexable-inc/blaze/blob/e930296/docs/cargo.md#files)

## Published Linux ripgrep edit times

Blaze reports 56 ms against Cargo's 508 ms for a one-function edit on Linux x64. Blaze identifies these as v1 results.
Dioxus Labs reports 360 ms against Cargo's 1.28 s for one ripgrep edit on a warm Linux x64 daemon.
Its build compiles changed functions. Its check calls Cargo for the stock compiler verdict.
These trials used each project's own edits and hosts. Subrosa has no matched speed ratio for either tool.
[Blaze v1 results](https://github.com/indexable-inc/blaze/blob/e930296/README.md#how-fast) · [rustd results and scope](https://github.com/DioxusLabs/rustd/blob/ebcd234a02f7/README.md#results)

## Released compilers on native arm64

The November 27 comparison uses Subrosa `0d8df1d2`, Cargo 1.100.0, Blaze 0.20261127.0, rustd nightly, and huacnlee/cargo 0.103.0-1.
The rustd archive identifies itself as 0.0.0. Its asset ID and SHA-256 identify the release.
Rustd requires Rust 1.99.0. Blaze identifies its compiler as nightly-2026-10-27. The stock controls include these toolchains.
[Blaze release](https://github.com/indexable-inc/blaze/releases/tag/v0.20261127.0) · [rustd release](https://github.com/DioxusLabs/rustd/releases/tag/nightly) · [Cargo fork release](https://github.com/huacnlee/cargo/releases/tag/v0.103.0-1)

Use the frozen ripgrep revision and `ripgrep-globset-body.patch` in the control. Use two jobs and request full development debug information.
Prefetch the locked sources. Give each turn independent compiled state, a private tool home, and an empty output directory.
Record source preparation and compiler differences. Run each build and then start its executable, including the first call.
The base and unchanged executable print one matching line. The edited executable prints both lines. A fresh stock build checks the edited output.

| Tool | Build command after preparation |
| --- | --- |
| Subrosa | `sr --offline -j2 build --locked --isolated -p ripgrep --kind bin` |
| Cargo | `cargo build --locked --offline -j2 -p ripgrep --bin rg` |
| rustd | `cargo rustd build -p ripgrep --bin rg` |
| Blaze, standalone | `blaze build --standalone --workers 2 -p ripgrep --bin rg -o target/rg` |
| Blaze, default executable | `blaze build --workers 2 -p ripgrep --bin rg -o target/rg` |
| huacnlee/cargo | Run the Cargo command with the fork's LLVM backend, one compiler frontend thread, and `--config profile.dev.debug=true`. |

Blaze and rustd accepted a crate whose unused function used a moved `String`. Cargo and Subrosa rejected it with `E0382` on both hosts.
The build and execution times cover the tested program output. Compiler verdicts and full debugger equivalence require their own checks.
The Mac unchanged build reran 17 actions. Linux reran 16. Each action reported native metadata that Subrosa could not validate.
The Mac final executable action took 2.876 s on the unchanged build. The Linux trace measured 2.339 s for that action.
The raw turns, compiler identities, release digests, cleanup records, and scripts are under `u7-release-peers/` in the upgrade evidence.

## Compiler preparation on Mac arm64

A private compiler at `c36f3feca90b` prepared the frontend state for the same build arguments, then ran the ordinary backend and linker.
Three paired semver runs saved 49.9 ms by median through the independent consumer. The largest same-route difference was 8.8 ms.
Preparation took 32.9 ms longer and used 736 KiB more disk. The next library build took 86.2 ms less.
Both routes ended with 7,749,632 allocated bytes. Every consumer printed `1.2.3`.
The pinned stock compiler lacks this option. The compiler identity, controls, and turns are under `u3-rdr/` in the upgrade evidence.
