# Homepage card benchmarks

The homepage card compares subrosa with the other setups of each view, in five views on four platforms. Each tool
runs once on each host (owner, 2026-12-08). In each timed view, the card compares subrosa with the fastest valid
setup. The correctness view counts wrong results and measures no time.

| View | Project | Setups |
| --- | --- | --- |
| [Worktrees](#worktrees) | ripgrep 15.2.0, `e89fff89ac9af12e8d4ce9d5fd07beb408ca730f` | subrosa, Cargo, Cargo + sccache, Cargo + Kache, Cargo + mbx, Mitts |
| [Parallel](#parallel) | Tokio 1.53.1, `75fef53d0a8590c2d1dbb63672aa7b7d1ef51155` | subrosa, Cargo with separate targets, Cargo with one shared target, Mitts, Cargo + mbx |
| [Tests](#tests) | rustls 0.23.48, `caa8b108a545eebbb9e7425a501660f464389a82` | subrosa, `cargo test`, Nextest, Cargo + Kache + Nextest |
| [Correctness](#correctness) | Six generated projects of `lab stale` | subrosa, Cargo, Cargo + sccache, Cargo + Kache, Mitts, Cargo + mbx |
| [CI](#ci) | Bevy 0.19.1, `b56fc29d3016e641754765244b5ba3f9cc504671` | subrosa shards, Cargo matrix, Cargo matrix + Rust Cache, Nextest archive |

## December 10 qualification

The runs used subrosa `bef88a072011b0f68437be352de137a26a55a973`, mbx 1.32.0, and Mitts 0.5.10.
Each card record gives the individual samples, output checks, tool order, and executable digests.
A failing output check excludes that setup from the comparison. [Card records](2026-12-10/hero.jsonl)

The table gives whole milliseconds for subrosa and the fastest comparison setup that passed every output check. Each setup ran once.

| Platform | Second worktree | Five concurrent builds |
| --- | --- | --- |
| macOS Arm64 | 125 / 530 (Mitts) | 7,964 / 11,372 (Mitts) |
| Linux x64 | 41 / 52 (Mitts) | 8,993 / 15,289 (mbx) |
| Linux Arm64 | 43 / 51 (Mitts) | 10,048 / 18,503 (Mitts) |
| Windows x64 | 556 / 3,524 (Mitts) | 20,206 / 30,733 (Mitts) |

The Windows ripgrep worktree passed its output checks. Its driver suppressed the Cargo project flags.
The time for that worktree cannot establish a speedup with matching compiler settings. [Comparison scope](../comparisons.md#competitor-comparisons)

The separate ripgrep controls pair one tool with subrosa on the same host.
Compare the two timings within that pair. [Worktree controls](2026-12-10/worktree-controls.jsonl)

The mbx release sources identify the exact dependency lock and license.
[1.32.0 lock](https://github.com/jdx/mr-boxington/blob/97d83bf6bee6ea1b9d8d594c4c5c1acbe013ce27/Cargo.lock) · [1.32.0 license](https://github.com/jdx/mr-boxington/blob/97d83bf6bee6ea1b9d8d594c4c5c1acbe013ce27/LICENSE).
The earlier macOS check and build runs used mbx 1.31.0.
[1.31.0 lock](https://github.com/jdx/mr-boxington/blob/5248965f61bfb414a3faae30e547bcef45ea9d44/Cargo.lock) · [1.31.0 license](https://github.com/jdx/mr-boxington/blob/5248965f61bfb414a3faae30e547bcef45ea9d44/LICENSE).

## Run the local views

1. Check out the subrosa commit that you measure.
2. Put the tools of the table below on the `PATH`.
3. Run the four local views. The command builds the release `sr` of the checkout first.

   ```sh
   cargo xtask lab hero
   ```

4. To measure one view, name it: `cargo xtask lab hero worktrees`.

An override in `SUBROSA_BENCH_SR` produces an unverified record. A verified record uses the release build of the measured checkout.
The versions include the BLAKE3 digests of `sr` and mbx when the view uses them. Each view appends one record to
`benchmarks/raw/<host>/hero.jsonl`. The record has the format of the `hero.json` asset of the website. Its member
`raw` holds each sample in run order, the tool order, the versions, the settings, each check, and the log directory.
The log directory holds the output of each command. The record of the correctness view has counts in place of times.

| Tool | Version |
| --- | --- |
| sccache | 0.20.1 |
| Kache | 2.4.0 |
| mbx | 1.32.0 |
| Mitts | 0.5.10 |
| Nextest | 0.9.152 |

The minute of the start of a view rotates the order of its tools. A failed check of subrosa clears `verified`. A failed
check of another setup puts that setup in `raw.invalid`. The card must not use an invalid setup as its baseline.

## Worktrees

1. Each setup builds worktree A. This build fills the cache of the setup.
2. Each setup builds the same commit in worktree B, which has an empty `target/`. This build is the headline. It
   includes the time to put cached outputs in place.
3. The `rg` of worktree B must search a pinned file and print `1 matched lines`.
4. The edit `benches/upgrade/edits/ripgrep-leaf.patch` goes into worktree B. The next build is the first-edit time.
5. The `rg` of worktree B must then print `1 lines with matches`.

Kache caches executables on each host (`KACHE_CACHE_EXECUTABLES=1`). Kache leaves this setting off by default on
Windows only. mbx (Mr. Boxington) runs Cargo with its cache and no remote cache. Mitts shares the units of the
workspace across worktrees (`MITTS_SHARE_WORKSPACE_CRATES=1`), as subrosa does. Each setup has a private cache in its
trial. The record keeps the sccache counts and the Kache statistics after the build of B, which show the cache hits.

## Parallel

1. Each setup gets five worktrees of one commit.
2. Worktree `n` gets its own edit of `tokio/src/lib.rs`: one unused variable `subrosa_lab_edit_n`.
3. The five builds (`build --locked --workspace`) start at once. The headline is the time until all five finish.
4. The build of each worktree must report the warning of its own edit and of no other edit.

A build that reports the warning of another edit reused the output of another worktree. Mitts shares the units of the workspace across worktrees
(`MITTS_SHARE_WORKSPACE_CRATES=1`), as subrosa does. mbx shares one cache between the five builds. The record gives the
CPU time, the peak memory of all five builds, and the allocated bytes of each setup.

## Tests

The inventory is `-p rustls --no-default-features --features ring,std,tls12,logging`. It holds the unit tests, the
integration tests, and the doctests of rustls with the ring provider. Nextest runs no doctest, so both Nextest setups
add `cargo test --doc`.

1. Each setup runs the inventory once.
2. One new test goes into `rustls/tests/server_cert_verifier.rs`.
3. Each setup validates the change. This run is the headline.
4. subrosa runs again with `--verify-reuse`, which runs each reused pass again. No outcome may differ.
5. The outcome of each case of subrosa must equal the fresh outcome of `cargo test`.
6. The first byte of `rustls/tests/data/bug2227-clienthello.bin` becomes an alert record. The tests
   `large_client_hello` and `large_client_hello_acceptor` read this file. They passed before, so subrosa must now
   report them as failed.

The record gives the executed tests, the reused passes, and the compiler starts of each setup.

## Correctness

The view runs the stale-reuse corpus of `cargo xtask lab stale`. Each of its six cases is a small generated project.
Its build script or its proc macro reads a file, a variable, or the commit of its repository, and declares none of
them.

1. Stock Cargo runs the case with an empty target directory. Its output is the expected output.
2. Each setup runs the case.
3. The input that the build does not declare changes.
4. Each setup runs the case again. Its output must be the expected output for the new input.

A setup that prints the output for the old input gave a wrong result. A setup that stops the build gave none: the
record counts that build as stopped. subrosa runs as a trial, with no import, as a new user meets it first. A wrong
result of subrosa fails the run, and the view then writes no record.

The record gives `cases`, and for each setup its `wrongResults` and its `stoppedBuilds`.
`benchmarks/raw/<host>/stale.jsonl` keeps each output of each setup in each case.

## CI

The CI view runs on GitHub-hosted runners of the public repository `rebasedinc/subrosa-bench`. Each platform runs four
setups with two shards each. Each setup checks and tests the 89 packages of the pinned Bevy workspace.
Cargo metadata lists 539 targets. The setups use Rust 1.100.1 and the same dependency lock.
The benchmark disables debug information and incremental compilation in both the development and test profiles.
The timed jobs include checkout, setup, cache restore, artifact transfer, and verification. Report cache seed jobs separately. The headline is the sum of
the runner minutes of the jobs of a setup, in milliseconds. Its workflow and its results are in that repository.

## Assemble the release asset

1. Collect `benchmarks/raw/<host>/hero.jsonl` of each host and the CI records.
2. Keep the last record of each view and platform, and retain the comparison checks and samples:

   ```sh
   jq -cs 'group_by(.workflow + .platform) | map(last | select(.verified) | .invalid = .raw.invalid | .raw |= ({invalid, samples, unix_seconds, checks} | with_entries(select(.value != null))))' benchmarks/raw/*/hero.jsonl ci.jsonl > hero.json
   ```

3. Upload the file to the release: `gh release upload <tag> hero.json`.

The website reads the asset `hero.json` of the release. Each record names the measured commit. The website accepts a
record only when that commit is the commit of the release.
