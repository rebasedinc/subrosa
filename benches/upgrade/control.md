# Compiler upgrade control (U1)

The control is subrosa `3f3dd9f43f6b23d0e9b623bc1730834dfc557bc5` from `main`. Its `Cargo.lock` has SHA-256
`5da2d02d4474abb3abc639b2d7c20e1d6c8e4c184d0341dfa9edd4bd9bf38d24`.
Build the control and each candidate in their own clean checkout with `cargo build --release --locked --bin sr`.
Copy each executable to its own directory on `PATH`. Record its SHA-256 and `sr --version`.
Run with the installed command from outside the subrosa checkout.

## Inputs

Use the corpus revisions from [bench.rs](../../xtask/src/bench.rs). For projects with a file in [locks](../locks),
use that file as `Cargo.lock`. Use the upstream lock for ripgrep, Wasmtime, and Zed.
The following digests identify the lock bytes before import. Verify the selected locked sources after import.

| Project | Upstream revision | Cargo.lock SHA-256 | Project compiler |
| --- | --- | --- | --- |
| semver | `7625c7aa3f0e8ba21e099d1765bcebcb72aa8816` | `11e63b1fd0d33f6eaec29e24b04d9b770708e6d4d7dc0cdb2d2676d7c295b8de` | `nightly-2026-11-25` |
| ripgrep | `e89fff89ac9af12e8d4ce9d5fd07beb408ca730f` | `7a7d39cda8a03930e578f1dbb724e055771901842eca239e03b01e19da946a64` | `nightly-2026-11-25` |
| Tokio | `75fef53d0a8590c2d1dbb63672aa7b7d1ef51155` | `6a36ff3c5d99cef5a50bed9d65e20ea22dc7bf5c7f5ac5c62e96e53bc9a41774` | `nightly-2026-11-25` |
| Bevy | `b56fc29d3016e641754765244b5ba3f9cc504671` | `9b118bf11ef4b4fde02f7199b29d954094ea30eefa02374b60f39ef4d10d0876` | `1.100.0` |
| Zed | `76659a55a8c10ed355a070f8764a0b1733e3c115` | `f65a17082a63bc0ceadc5e56e1a83fbaeea1b399f512594fcdbe0045104ed331` | `1.98.1` |
| Image | `76e57184f22772dad1138e96954e57945406b15e` | `4edc48209701269b07d21918923136d30c905b58eb91e718e9b89d19c8a0ce40` | `nightly-2026-11-25` |
| Wasmtime | `3c8a3e79aa3188a1a12b3aebbaa097abccceac92` | `8d101c4b678ed2a178820a60be3726fcd15de1351b3320ce7f1e59266004521b` | `nightly-2026-11-25` |

The pinned nightly has rustc commit `739adecd444342128b4ef32cbbd8352856cb1651` and Cargo commit
`ae8f06eb41b8c4a534d0f280f1b9d287f45ead73`. Rust `1.100.0` has rustc commit
`0ef1bc386059596dada8fb65b50425aab2ea637a`. Rust `1.98.1` has rustc commit
`48a229ceaefd4985c50990b14116b6d856af0985`. Use `1.100.0` as the stable ripgrep slot control.
Use a project that supports `1.78.0` for the oldest toolchain cell.

Record the actual rustc, rustdoc, Cargo, sysroot, host, target, backend, driver, linker and SDK for each arm.
Keep the pinned project's native selection. The Mac preflight found LLVM 23.1.6 with the pinned nightly,
Apple clang `2100.4.1.1`, SDK `27.2`, and Apple ld `27106.1`.
The Mac has 10 cores and 16 GiB of memory. Record the compiler-selected linker for each action.

1. Warm the source caches and use separate build stores per arm. Record acquisition time separately.
2. Run `sr import` once for each subrosa root. Verify the plan against clean Cargo before timing.
3. Use `--locked --offline`. Clear compiler wrappers and ambient flags. Keep native project configuration.
4. Match target, features, profile, compiler, backend, linker and limits. Save the actual compiler commands.
5. For edit and worktree arms, require full developer debug information (`-C debuginfo=2`) on the edited unit.
6. For cold controls, keep the recorded profile of each project. Compare optimization, debug detail and enabled features per unit.
7. Keep the OS file cache warm in every arm. Record interleaving, host load, and any swap or memory pressure.
8. Run a clean Cargo reference in a separate output directory at each revision. Compare to independently specified results below.

## Requests and edits

All patch paths below are relative to [edits](edits/). Apply each patch to its pinned source with `git apply`.
Start each row at the base revision unless the row gives an order. Reverse patches to return to the base.
The arguments below follow the global `--offline` option for `sr`. Pass `--locked --offline` to Cargo.

| Request | Installed subrosa | Clean native control |
| --- | --- | --- |
| Startup | `sr init` then `sr check` in a new directory | Run `sr export` outside the measurement. Check the exported source with pinned Cargo. |
| ripgrep body, API and worktree | `sr run --locked --isolated -p ripgrep --bin rg -- <args>` | `cargo +nightly-2026-11-25 run -p ripgrep --bin rg -- <args>` |
| Tokio body | `sr run --locked --isolated -p examples --example hello_world` | `cargo +nightly-2026-11-25 run -p examples --example hello_world` |
| Zed body | `sr run --locked --isolated -p zed --bin zed -- --dump-all-actions` | `cargo +1.98.1 run -p zed --bin zed -- --dump-all-actions` |
| semver check | `sr check --locked --isolated -p semver --kind lib` | `cargo +nightly-2026-11-25 check -p semver --lib` |
| Bevy check | `sr check --locked --isolated -p bevy --kind lib` | `cargo +1.100.0 check -p bevy --lib` |
| Zed check | `sr check --locked --isolated -p zed --kind bin` | `cargo +1.98.1 check -p zed --bins` |
| semver selected test | `sr test --locked --isolated -p semver crate:test_version test:test_display` | `cargo +nightly-2026-11-25 test -p semver --test test_version test_display -- --exact` |
| Bevy selected test | `sr test --locked --isolated -p bevy_color crate:bevy_color test:srgba::tests::hex_color` | `cargo +1.100.0 test -p bevy_color --lib srgba::tests::hex_color -- --exact` |
| Zed selected test | `sr test --locked --isolated -p zed crate:zed test:watcher_debug::tests::formats_local_times_event_names_and_plain_paths` | `cargo +1.98.1 test -p zed --bin zed watcher_debug::tests::formats_local_times_event_names_and_plain_paths -- --exact` |
| Bevy and Zed cold | `sr build --locked --isolated --workspace` | `cargo +<project channel> build --workspace` |

Keep native arguments on the Cargo side of `--` unless they are program or harness inputs.
If a planned target or feature differs, stop and record the difference before collecting a ratio.
Check that the selected test commands each run one specific named case. Reject zero cases or extra cases.

### Executables and worktrees

- **ripgrep leaf.** Use `a.txt` with `needle lower` and a newline. Pass `--no-config -j1 --stats -N -I --color never needle a.txt`.
  Require exit 0, `needle lower` and one matched line. The base prints `1 matched lines`.
  Apply `ripgrep-leaf.patch`, then `ripgrep-leaf-next.patch` in the same worktree.
  Require `1 lines with matches`, then `1 matching lines`. Undo both and require the base label.
  Exclude only the two variable time fields from the output comparison.
- **ripgrep dependency.** Add `b.TXT` with `needle upper` and a newline. Pass
  `--no-config --no-ignore --sort path -N -I --color never -g '*.txt' needle .`.
  The base prints `needle lower`. With `ripgrep-globset-body.patch` it also prints `needle upper`. Require exit 0.
  Run a separate arm with `ripgrep-globset-api.patch`. Require the same output and compilation of the affected `ignore` consumer.
  Record each compiler action and the final native link for both edits. An rlib is a Rust library archive.
  Compare the dependency's rlib and any separate metadata with a separately compiled native consumer.
- **Tokio.** Use `tokio-example.patch`. Start a ready TCP listener on loopback port 6142 before the command.
  The unedited client writes exactly `hello world\n`. The edited client writes exactly `hello tokio\n`.
  Require exit 0 and the successful write message. Stop if the port is in use.
- **Zed.** Use `zed-executable.patch`. Parse the JSON output. Require the same schema and action records as the clean base.
  Require the edited actions in reverse name order. Start a fresh process and require exit 0.

Run `cargo xtask lab worktree ripgrep` for the existing unused-constant control.
Run `cargo xtask lab worktree-edit ripgrep` for the output-changing control against Cargo.
Pass `--runs 3 --against <control sr>` before `ripgrep` for the paired A/A run.
Use the leaf edit for the executable comparison. Warm the base in root A. Build unchanged in root B.
Run the first and second edits in root B, then undo them. Record every command and the no-op plus first-edit sum.
In separate stores, compare an empty slot, a verified seed copied into a private slot, and a warm same-root slot.
Keep preparation, verification and restoration in the cost of the arm that needs them.
After seeding, remove root A. Inspect debugger source locations and split debug files or PDBs for root B.
Require native-equivalent debug information, `file!()` and `CARGO_MANIFEST_DIR` observations.
A successful process does not qualify a debug companion on its own.

### Checks, selected tests and cross-mode reuse

| Project | Passing check patch | Failing check patch on top | Selected test sequence |
| --- | --- | --- | --- |
| semver | `semver-display.patch` | `semver-type-error.patch` | Base passes. Display edit fails with `1.2.3+BUILD.42` against `1.2.3+build.42`. Add `semver-test.patch` and require a pass. |
| Bevy | `bevy-hex.patch` | `bevy-type-error.patch` | Base passes. Apply `bevy-test.patch` alone and require `Err(Length)` against `Ok(Srgba::WHITE)`. Add `bevy-hex.patch` and require a pass. |
| Zed | `zed-watch-time.patch` | `zed-type-error.patch` | Base passes. Watch time edit fails with `16:25:49.123000` against `16:25:49.123`. Add `zed-test.patch` and require a pass. |

Require `E0308` at the added assignment for each failing check. Save the clean compiler's full diagnostic and span.
Use saved-file checks first. Reuse the same bytes for the editor and candidate checks when the product supports them.
Run a fresh test process for failure and repair. Count eligible reuse on a separate unchanged repetition.
Run `check` followed by `run` or the selected test on the same revision in a distinct store.
Require the same endpoint as a clean execution. Save both times and their sum.

For cold runs, stop at the requested products. Run a fresh Zed binary and the native Bevy link consumers separately.
Match Zed and Bevy's workspace request to the saved cold harness. Use the wider survey to prioritize extra projects.
Use `bevy-api.patch` for the broad Bevy edit. Rebuild the workspace and run `srgba::tests::hex_color`.
Require the new public error variant for `" FFF "`. Use `zed-api.patch` for the broad Zed edit.
Rebuild its workspace. Run `env -i UPGRADE_MARKER=6 <zed binary> --printenv` on Unix.
On Windows, start the same executable with only the marker in its process environment.
Require one line of JSON with the same environment map as the unedited executable. Check that the other callers still compile.

For multiple clients, use one versus five requests on each large project. Give each a recorded revision and configuration.
Include a saved check, a selected test and a candidate edit. Repeat with equal requests and with different edits.
Record each client's result, admission wait, latency, and completion of all clients. Set tail limits from the control.

## Evidence to carry forward

The paths below are relative to that directory. Use each record only for the revisions and inputs it names.

| Record | What it establishes | Current control gap |
| --- | --- | --- |
| `codex-evidence/daily-linux-profile-trace-progress.log` and `daily-workflow-attribution.md` | The full-debug ripgrep first edit took 1.894 s against Cargo's 0.462 s in one pair. One compiler occupied 1.941 s of a separate 1.976 s trace. The next compiler occupied 0.351 s of a 0.372 s request. | The lab added an unused constant. Repeat with the same control binary on empty and warm slots and use the executable edit. |
| `codex-evidence/daily-windows-workflow-costs.json` and `daily-windows-qualified-summary.json` | The first ripgrep edit took 3.333 s against Cargo's 1.409 s. One compiler occupied 3.167 s of a separate 3.373 s trace. The next compiler occupied 1.298 s of 1.444 s. | The ledger gives one pair from the daily binary. Check the PDB and the executable. |
| `codex-evidence/daily-windows-workflow-costs.json` | The historical body edit reached one compiler in 51 ms. Its last 73 ms included 67 ms of file work. The historical signature edit used four compiles in each tool. | Neither trace covers the frozen `globset` or leaf edits. Record the compiler and native link intervals for the frozen edits. |
| `codex-evidence/cold-fair-0ea9d354-summary.json` | Three Linux x64 workspace pairs used 12 CPUs and 32 GiB of memory. Bevy medians were 141.270 s and 211.567 s for subrosa and Cargo. Zed medians were 249.438 s and 253.641 s. | This measures `0ea9d354`, before later scheduler and process changes. Keep the exact historical pair and re-anchor on current `main`. |
| `codex-evidence/cold-c4b3b909-dev-critical.log` | Across three Zed developer traces, memory waits took 21.21 to 36.86 s on the release-aware chain. The final link waited for memory. Its following process took 22.00 to 39.98 s. | The trace spans cover the entire process. Measure the actual native link and admission occupancy separately. |
| `codex-evidence/cold-five-projects.json` and `cold-compiler-metadata-layout.json` | No project won the matched five-project cold median. Wasmtime archives kept about 319 MiB more in subrosa. | Archive bytes establish disk cost. A separate timing and an independent native library consumer must prove any benefit. |

The daily ledgers name dirty measurement trees at `4c79e4a9`. Its final Linux test change is on `main` as `49fa2488`.
Current `main` still disables seeding with MSVC debug paths and Linux split debug files.
Use the saved worktree traces to choose the first experiment. Use current binary digests for comparisons with a candidate.
The pinned nightly rejects `-Zpublic-api-hash`. Its `-Z help` lists `incremental-info` and `assert-incr-state`.
Keep compiler-certified downstream reuse open. Use stock compiler actions for the probe.
The Rust tracking issue names `public_api_hash`. The cross-mode project goal describes planned compatibility.
[Rust tracking issue](https://github.com/rust-lang/rust/issues/158844) · [Rust project goal](https://goals.rust-lang.org/2026/incremental-system-rethought.html)

The saved wider Tokio result covers its runtime library. The `hello_world` example uses a different target and features.
The imported survey mode also used a different debug level. Keep its results outside the matched cold comparison.

For the cold chain, follow each action to the release event that made its successor ready.
Count overlapping code generation and metadata consumers once. Record planning, claims, memory admission, compiler execution,
link execution and publication. Compare the same release boundary across arms.
Measure whether other work is ready during the final-link wait. A full CPU profile alone cannot answer that question.
Reuse the archive size measurements for choosing a disk experiment. Keep the existing native archive contract.

## Mac preflight

- `cargo xtask tools-check` passed on the pinned toolchain.
- All frozen patches applied and reversed on the pinned source files. `git diff --cached --check` passed.
- Pinned Cargo confirmed the semver check, `E0308`, selected-test failure, and repair.
- Pinned Cargo confirmed the ripgrep base, both leaf labels, and the matched lines after both `globset` edits.
- Cargo 1.100.0 confirmed the Bevy color test failure, repair, and new error variant. It also confirmed `E0308` in that crate.
- Pinned Cargo built and ran both Tokio example revisions offline after source acquisition. The loopback listener received both exact payloads.

The installed Mac control for `657d3e3d` reported `subrosa 0.1.0`. Its SHA-256 was
`ae7644b79ed6439da3998f50574d5cc0b2cfbfd44e142aae4f229237df6915f5`.
`sr init`, `sr check`, and `sr run` matched fresh Cargo cases for a single-crate fixture with the pinned nightly.
The base printed `6`. The edited program printed `7`. The invalid edit gave `E0308` at `src/main.rs:2:22`.
The startup fixture set the pin in `subrosa.toml` and used the installed nightly sysroot in a separate offline store.

The corpus spot checks started with empty native outputs. Later edits within each sequence reused that output directory.
Keep the fresh native reference for each corpus revision, installed corpus comparisons, and all Zed runs open.
These spot checks give no performance verdict.

### Current control observations

The Mac release control for `3f3dd9f4` has SHA-256
`b13cfde1ae6fc295712095f1c300634c74955c0376520228b36af2e6a0604240`.
One quiet pair used the frozen ripgrep leaf patches, full debug information, and two jobs.

| Endpoint | subrosa (s) | Cargo (s) |
| --- | ---: | ---: |
| Unchanged build in the new worktree | 0.257 | 11.351 |
| First edit in the new worktree | 1.933 | 0.860 |
| Second edit | 0.776 | 0.857 |
| Undo | 0.211 | 0.864 |

The unchanged build and first edit took 2.190 s with subrosa and 12.211 s with Cargo.
The first edit took 1.158 s longer than the next edit. The second patch differs from the first.
Use the independent warm slot on the first patch to isolate the slot cost.
Three eligible A/A pairs put the first-edit noise floor at 85 ms.
Two other pairs crossed the load limit and do not contribute to that floor.

In separate Mac traces, all three edits produced the same output as clean Cargo.
The leaf edit took 0.486 s in the action log and ran one compiler action for `rg`.
The dependency body edit took 1.246 s. The public API edit took 1.309 s.
Each of those edits ran five compiler actions. The actions included `globset`, `ignore`, and `rg`.
`sr why rebuild ignore` reported a changed `globset` output in both cases.
The trace does not isolate the native linker inside rustc.
With the same leaf patch in a new worktree, one rustc process occupied 1.615 s of a 1.669 s trace.
The warm-slot trace for that patch recorded 0.456 s in rustc.

The installed Mac control matched the clean semver check and the `E0308` diagnostic at `src/display.rs:29:24`.
The selected `test_display` ran on all three revisions. It passed, failed after the display edit, and passed after repair.
A separate fresh `sr init` fixture compiled once on the first check. The unchanged check started no process.

Three alternating Mac pairs ran the same installed control in separate stores on frozen semver.
Every timed command started and finished below a one-minute load of two. Fresh Cargo supplied the reference for each edited revision.
The failing check reported `E0308` on line 29, columns 24 through 43. Each selected-test command ran exactly `test_display`.

| Endpoint | Median of six commands (ms) | Largest absolute paired difference (ms) |
| --- | ---: | ---: |
| Unchanged check | 22.83 | 21.15 |
| Passing edited check | 88.35 | 7.95 |
| Failing selected test | 453.04 | 21.66 |
| Failing check | 85.03 | 4.64 |
| Repaired selected test | 283.98 | 11.87 |

The raw commands and native references are under `u1/semver-aa/`.

The first current Linux trace took 253.106 s and reached its 32 GiB memory limit with zero swap.
The longest overlapping memory waits lasted 21.69 s. The last action was `remote_server` at 251.98 s.
Its action span was 14.14 s. The trace includes rustc and linking in this span.
The follow-up `sr run -p zed` started a different build and reached its 120 s deadline.
The completed workspace build reported `target/debug/zed`. Use this executable for its fresh-process check.
This lease supplies a trace and no native pair. It deleted its volume. The next lease repeats the matched pair.

The repeat built the exact control commit on Linux x64. The subrosa binary SHA-256 was
`a3091d4a2744d7da123bc62e5e7a6bbfdd7f4488d36d3c376a6b3ace988ece12`.

| Workspace | Traced subrosa (s) | Cargo (s) | subrosa peak (GiB) | Cargo peak (GiB) |
| --- | ---: | ---: | ---: | ---: |
| Zed | 252.256 | 253.844 | 32.00 | 32.00 |
| Bevy | 146.302 | 212.008 | 20.38 | 32.00 |

All four commands finished without swap. The emitted Zed executable matched the fresh native action dump.
The current Zed workspace finished at `fs_benchmarks`. That action spent 47.04 s in claim waits and 19.18 s in token waits.
It spent 0.72 s waiting for memory. The span from its last start to release took 1.88 s.
The longest individual memory wait in Zed was 22.21 s for `simplelog`.
Bevy finished at `bevy_dylib`. Its last action ran for 28.19 s. Its longest individual memory wait took 2.03 s.
An action's wait can overlap other work. The wait alone gives no saving in total build time.

The Linux ripgrep pair took 0.028 s and 4.458 s for the unchanged new-worktree build with subrosa and Cargo.
The first edit took 1.531 s and 0.414 s. The same store supplied the second edit in 0.365 s for subrosa.
Three A/A pairs put the first-edit noise floor at 29.0 ms. Both tools produced the expected text for each edit.

Three Linux cold A/A pairs completed for each project. The largest paired difference was 1.897 s for Zed.
It was 1.505 s for Bevy. Each turn completed without swap. The raw turns and host limits are in the U1 evidence directory.

### Windows ripgrep

The Windows x64 MSVC pair used the pinned nightly on `aws-windows-x64-bench`.
The harness ran at `dc5cc91aa1718a7ff6ff1666522333cfd0b55e33`.
The product sources match the implementation control. The lab checked the expected output after each edit.

| Command | subrosa (s) | Cargo (s) |
| --- | ---: | ---: |
| First worktree build | 14.526 | 18.500 |
| Second worktree build with unchanged sources | 0.619 | 17.986 |
| First edit | 3.227 | 1.928 |
| Second edit | 1.492 | 1.916 |
| Undo | 0.130 | 1.958 |

The unchanged build and first edit took 3.846 s with subrosa and 19.915 s with Cargo.
A later run measured three alternating pairs with identical executable bytes.
The installed executable had SHA-256 `b38c4917d57faaa52cb307e7add4da2384bb3f7878d3d34e2dfe0ef256e34dac`.
The OS file cache was warm. CPU use measured 0.47% before the lab started.

| Endpoint | Absolute paired differences (ms) | Noise floor (ms) |
| --- | --- | ---: |
| First worktree build | 403.1, 759.3, 109.2 | 759.3 |
| Unchanged second worktree | 246.8, 265.6, 237.1 | 265.6 |
| First edit | 131.4, 121.9, 158.6 | 158.6 |
| Second edit | 336.4, 268.5, 305.0 | 336.4 |
| Undo | 246.2, 243.1, 259.8 | 259.8 |
| Unchanged plus first edit | 378.2, 387.6, 395.7 | 395.7 |

The installed copy took longer in all three first-edit pairs. Keep this bias in the comparison.
The source archive holds the raw turns, CPU, memory, identities, and teardown receipts under `u1/windows-aa/`.
Only the completed collection contributes samples. The [MSVC results](probes.md#windows-first-edit-qualification) cover the executable and its debug files. The Windows timing comparison remains open.

## Minimum useful savings

These thresholds govern the upgrade comparison to the unmodified control. Existing release floors still apply.
Require the paired median saving to meet both the absolute and relative thresholds where the table gives both.
Also require it to exceed the noise floor of the same endpoint, toolchain and host.

| Endpoint | Minimum absolute saving | Minimum relative saving |
| --- | ---: | ---: |
| First ripgrep edit in a new worktree with full debug information | 200 ms | 15% |
| Edit to final check or selected test on semver | 20 ms | 20% |
| Edit to final check or selected test on Bevy and Zed | 100 ms | 20% |
| Warm body edit to correct execution on ripgrep, Tokio and Zed | 50 ms | 50% |
| Cold Bevy, Zed and Wasmtime | 5 s | 5% |
| Cold Image, ripgrep and Tokio | 100 ms | 5% |
| Cold semver and fresh `sr init` crate | Preserve within the measured noise | Preserve within the measured noise |

For the first edit, report the gap to the warm-slot arm and the aggregate no-op plus edit floor.
For downstream probes, report the first avoided downstream compile and the native link. A compiler count alone cannot establish a time win.
For warm no-op, require zero compiler processes and no median regression beyond measured noise.
Resolve each competitor's latest published release before the run. Record its tag, asset ID, timestamp, and SHA-256.
For rolling releases, also record the source commit when available. Verify the archive against the publisher's digest.
Use the current stable Cargo and Rust for the stock comparison. Add a control for each compiler a peer requires.
Record the host, linker, SDK, features, and profile. Keep older measurements under their original versions.

Compare Blaze and Dioxus Labs' rustd on the frozen edits. Run each product in a fresh process and check its output.
For Blaze, time its default executable through the first call. Time a standalone executable separately.
Also build an invalid revision and record the compiler verdict before claiming equivalent checks.
Record the compiler verdict and artifact requirements each tool covers before calculating a ratio.
Use the maximum absolute paired A/A difference as the initial noise floor.
Use independent stores for each turn. Alternate arm order. A partial or unmatched turn gives no timing verdict.

## First measurement request

The owner gave standing approval for necessary local and remote runs on 2026-11-26.
These limits cover initial attribution and controls. State the bounds for later qualification before it starts.

| Host | Proposed requests and count | Limits |
| --- | --- | --- |
| Mac arm64 | Three A/A turns and one clean reference per ripgrep edit class. Check the semver check and selected-test sequence. | 30 minutes. Begin and end a timed turn below a one-minute load of two. Keep 20 GiB free. |
| Linux x64 | One Zed and one Bevy workspace pair with a traced subrosa arm. Three A/A cold turns per project if time remains. Repeat ripgrep leaf and `globset` edits, plus three A/A turns for each endpoint. | One ephemeral `aws-gate-linux-x64` lease, 110 minutes, 300 GiB disk. Use 12 CPUs and 32 GiB per command. Keep 30 GiB free. |
| Windows x64 MSVC | One native pair for each full-debug ripgrep worktree and edit endpoint. Three A/A turns per endpoint. Keep the empty and warm-slot controls distinct. | One ephemeral `aws-windows-x64-bench` lease, 60 minutes. Keep 12 GiB free. |

Run each host with `~/dev-machines/dev-machine`. Reserve five minutes per host to collect evidence and terminate it.
Stop on a tool or lock mismatch, wrong output, swap, a memory kill, low disk, or the deadline.
Record each unmeasured cell as open. Verify the target's host and volume are gone after each remote run.
Check the project inventory after the last remote run.
Use the saved evidence for conditions that did not change. Do not claim a speedup from this attribution campaign.

## Open gates

These gates qualify the compiler upgrade for the public release. Use the controls and limits above for each comparison.

| Gate | State on 2026-11-29 | Exit |
| --- | --- | --- |
| U1 controls | Three Windows pairs measured 158.577 ms of first-edit noise. Other cells are open. | Fill each missing host, workload, or toolchain control before its comparison. |
| U3 certified reuse | Mac beta rebuilds passed on two stock toolchains. Stock rustc gives no downstream and no cross-mode proof. | Qualify a compiler proof when a stock toolchain supplies it. |
| U4 worktrees and disk | The store accounting fix landed. The observation of worktree paths changed the second-worktree counts. | Meet the first-edit row of the savings table on Linux and Windows. Keep the reference store within half of the Cargo target bytes. |
| U5 cold builds | Bevy and Zed did not improve against the control. Linux controls: Zed 252.968 s, Bevy 147.331 s. | Meet the cold rows of the savings table. |
| U6 unchanged build | Frozen ripgrep repeats 0 of 54 actions. A debug binary on a loaded Mac took about 0.04 s, Cargo about 0.35 s. | Zero compiler and linker launches, and the time from start to exit, against Cargo and peers on each host. |
| U6 dependency edit | 1.6 s with 5 compiles on a loaded Mac. Cargo took 2.1 to 2.5 s. | Halve the control time and save 50 ms on ripgrep, the Tokio example, and Zed. |
| U7 release qualification | Open. The released Glancer v0.5.2 starts `cargo` by name, so its client row waits for a release that starts `sr editor project` and `sr editor check`. | Run the installed candidate on cold builds, a warm body edit, an edit to a check or a selected test, a new worktree, five clients, and the disk and process cost. Report wins, misses, and costs. |
| Compatibility matrix | Open. | Mac arm64, glibc Linux x64 and arm64, Windows x64 MSVC. The oldest and current stable, and the pinned nightly. Backends and linkers, modes and native consumers, installed behavior. Clean Cargo with the same stock tools is the reference. |

`lab test ripgrep` fails in its Cargo arm: the pinned Cargo puts test binaries in `target/debug/build/<pkg>/<hash>/out/`,
and the ripgrep tests run `../rg` from there. Use semver and tokio for `lab test`.
