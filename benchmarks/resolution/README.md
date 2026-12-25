# Crates.io resolution

This study used a development build. [v0.1 release benchmarks](../README.md)

subrosa `3530ef3a32b8cc5a63eb60fef1498a561a46b0d8` and Cargo read crates.io index `fe6b83c18e59e99352af20e4160fd7779fb577f7` from 2026-12-07T17:02:19+00:00.
That commit is older than the public history. The first public commit `3f3f2b1cc8eae02a820a50dc455d22d921710794` holds the same resolver, comparison tool, lock files and toolchain.
The job ran on a 128 GiB Linux Arm64 host with sixteen workers.
The independent Cargo resolver came from commit `3960fa69bb617e3d93c4ddc087c1b32bf12ad907`. [Comparison tool](../../tools/resolve-compare/Cargo.toml)

The index contained 3,969,237 published versions. The selection used the last non-yanked entry for each crate.
It included **391,462 crates** and excluded 8,840 all-yanked crates.

| Measure | Numerator / denominator |
| --- | --- |
| Selected crates with a result | 391,462 / 391,462 (100.00%) |
| subrosa resolved among completed comparisons | 387,555 / 391,462 (99.00%) |
| Cargo resolved among completed comparisons | 387,545 / 391,462 (99.00%) |
| subrosa resolved where Cargo resolved | 387,507 / 387,545 (99.99%) |
| Exact package versions, features, and bindings among joint successes | 310,330 / 387,507 (80.08%) |

Each resolver had ten seconds per root. subrosa reached that limit on 0 roots. Cargo reached it on 13.
A timeout counts as an unsuccessful solve. The comparison requested dependencies from all tables and enabled all root features.
Cargo resolved 38 roots that subrosa rejected. [Those root outcomes](solver-failures.jsonl)

| Comparison outcome | Crates |
| --- | ---: |
| equal | 310,330 |
| fewer duplicates | 68,443 |
| other versions | 8,689 |
| both fail | 3,860 |
| other features or bindings | 45 |
| subrosa fails | 38 |
| a cycle | 23 |
| not compared | 13 |
| cargo fails | 12 |
| both reject the root | 9 |

[Per-crate results](per-crate.csv.gz) · [Harness summary](harness-summary.txt) · [Comparison implementation](../../tools/resolve-compare/src/campaign.rs)

[Earlier independent Linux x64 check of dependency-free roots](independent-roots.md)

## Reproduce this snapshot

Check out `3f3f2b1cc8eae02a820a50dc455d22d921710794` on a Linux host with 128 GiB of memory. Later commits hold another comparison tool.
Set `index` to the local crates.io index checkout.
Set `out` to an empty output directory. The recorded CSV supplies the exact crate names and versions.

```sh
set -eu
test "$(git -C "$index" rev-parse HEAD)" = fe6b83c18e59e99352af20e4160fd7779fb577f7
mkdir -p "$out"
gzip -dc benchmarks/resolution/per-crate.csv.gz | awk -F, 'NR > 1 { print $1, $2 }' > "$out/selected.txt"
cargo build --locked --release --manifest-path tools/resolve-compare/Cargo.toml
timeout -k 15s 86m tools/resolve-compare/target/release/resolve-compare \
  campaign "$index" "$out" --threads 16 --roots "$out/selected.txt" --bound 10 --minutes 72
```

Compare the completed root count with the selection before calculating percentages.
