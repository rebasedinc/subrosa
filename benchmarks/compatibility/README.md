# Top 1,000 Cargo build comparisons

This study used a development build. [v0.1 release benchmarks](../README.md)

Linux x64 measured subrosa `3530ef3a32b8cc5a63eb60fef1498a561a46b0d8`.
The pinned popularity list dates from 2026-12-03T00:57:35Z. [Selection](../../benches/compat/crates.txt)

The run recorded **1,000 of 1,000** selected crates. A dedicated Linux x64 host returned 941 results. GitHub-hosted Linux x64 runners returned 59.
Of 867 judged crates, **854 built as under Cargo (98.50%)**.
The 98% floor holds.

The build percentage excludes Cargo failures and missing prerequisites. It includes subrosa failures, documented boundaries, and timeouts.
Each record gives the class, reason, owner, elapsed seconds, and independent comparison status. [Per-crate results](results.jsonl)

| Result | Crates |
| --- | ---: |
| `equal` | 854 |
| `subrosa` | 13 |
| `boundary` | 0 |
| `timeout` | 0 |
| `cargo` | 127 |
| `prerequisite` | 6 |
| No result | 0 |

## subrosa

| Crate | Version | Owner | Reason |
| --- | --- | --- | --- |
| async-io | 2.6.0 | subrosa | rustix/rustix lib target: env `CARGO_MANIFEST_DIR` differs |
| bytesize | 2.7.0 | subrosa | Test harness `bytesize`: duplicate test outcome for `display::tests::ideal_unit_selection_std_no_std_iec` |
| criterion | 0.8.2 | subrosa | Test harness `criterion_tests`: incomplete libtest output (it exited with code 2, outcomes [2, 0, 0], suite None) |
| crossterm | 0.29.0 | subrosa | crossterm/crossterm (src/lib.rs) test `style::types::colored::tests::test_parse_ansi_bg`: ok in subrosa, failed in Cargo |
| crossterm_winapi | 0.9.1 | subrosa | crossterm_winapi/crossterm_winapi lib target: contexts `crossterm_winapi` only in Cargo |
| json-patch | 5.0.0 | subrosa | rustix/rustix lib target: env `CARGO_MANIFEST_DIR` differs |
| ron | 0.12.3 | subrosa | ron/607_quadratic_float_parsing (tests/607_quadratic_float_parsing.rs) test `parsing_many_floats_scales_linearly`: ok in subrosa, failed in Cargo |
| semver-parser | 0.10.3 | subrosa | Test harness `genpest`: incomplete libtest output (it ran longer than 600 s, outcomes [0, 0, 0], suite None) |
| sysinfo | 0.40.5 | subrosa | sysinfo/process (tests/process.rs) test `test_environ`: ok in subrosa, failed in Cargo |
| ureq | 3.5.2 | subrosa | ureq/ureq (src/lib.rs) test `test::post_big_body_chunked`: ok in subrosa, failed in Cargo |
| wasm-streams | 0.7.1 | subrosa | cfg-if/cfg_if lib target: contexts `cfg_if` only in Cargo |
| widestring | 1.2.1 | subrosa | widestring/widestring test target: links `-L native=<store>/windows_x86_64_gnu-0.52.6/lib` against `-L native=<vendor>/windows_x86_64_gnu-0.52.6/lib` differs |
| windows-targets | 0.53.5 | subrosa | windows-targets/windows_targets lib target: links `-L native=<store>/windows_x86_64_gnu-0.53.1/lib` against `-L native=<vendor>/windows_x86_64_gnu-0.53.1/lib` differs |

## Changes from the preceding full comparison

- `crossterm 0.29.0` moved from `equal` to `subrosa`.
- `darling 0.24.1` moved from `timeout` to `equal`.
- `ron 0.12.3` moved from `equal` to `subrosa`.
- `xml-rs 1.0.0` moved from `subrosa` to `equal`.

The same 127 crates received the Cargo-failure classification in both full comparisons. The plain-build controls cover all 127.
The named `crossterm` and `ron` tests passed under subrosa and failed under Cargo. Both differences count against subrosa.

## Plain builds of the 127 Cargo failures

The full comparison on `df72a7c0` classified 127 published packages as Cargo failures.
On Linux x64, subrosa `3530ef3a` built **101 of 127** with `sr build`. Stock Cargo built **100 of 127** with `cargo build`.
The full comparison also builds test targets and compares behavior. A successful plain build leaves that broader result open.

| Plain build result | Packages |
| --- | ---: |
| Both built | 99 |
| Only subrosa built | 2 |
| Only Cargo built | 1 |
| Both failed | 25 |

Both tools received the same published archive. We checked each archive against its crates.io SHA-256.
The archive supplied a lockfile for 105 packages. The other 22 packages required resolution.
Each build used a fresh output directory. Three initial Cargo builds reached 210 seconds. All three passed with a 780-second limit.

subrosa built `windows-registry 0.101.0` and `windows-future 0.101.0`. Cargo rejected an unused dependency in each package.
subrosa collects unused-dependency diagnostics under its own lint policy. These two results show a policy difference.
subrosa honored the `sqlx 0.9.1` compiler pin. The requested toolchain was absent. The Cargo control explicitly used the benchmark compiler.
[Per-package outcomes, diagnostics, archive checksums, and lockfile checksums](cargo-failures.jsonl)

## Cost of testing the top 5,000

The first full comparison used 23.5 worker-hours for 1,000 packages. A worker-hour means one comparison worker running for one hour.
At the same average cost, 5,000 packages need about 117 worker-hours, or 9.8 hours with twelve workers and no idle time.
The next 4,000 packages can have different build costs. Registry traffic, available memory, disk space, and long-running packages affect elapsed time.
The estimate covers the full compatibility comparison, including test targets.

1. Use a separate checkout on Linux x64.
2. Run `cargo xtask compat list --count 5000` there. Keep the resulting list and publication cutoff with the measurements.
3. Run `cargo xtask compat run --count 5000 --jobs 12 --work "$work"` on a benchmark volume.
4. Count distinct package versions and report all 5,000 outcomes. Reuse a result only when the candidate, selection cutoff, and inputs match.

## Reproduce the comparison

Run the comparison on Linux x64 with the pinned toolchain and the checked-in popularity list.
Set `work` to a directory on the benchmark volume. The runner writes each completed result to `results.jsonl`.

```sh
cargo xtask compat run --count 1000 --jobs 16 --work "$work"
```

An interrupted run can resume from its results on the same revision and inputs. Compare the number of distinct crates with the pinned list.
