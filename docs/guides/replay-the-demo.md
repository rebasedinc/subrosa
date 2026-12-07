# Replay the Subrosa demo

Run five Zed worktrees together, verify reused uv test results, or split ripgrep CI across three jobs. [Watch the 53-second recording](../../assets/subrosa-demo.mp4) · [Read the recorded commands and results](../../assets/subrosa-demo.txt)

The video shows live terminal sessions on Apple Silicon with a local Subrosa 0.1.0 build and a warm store.
Cuts skip typing and waits. The commands run at their original speed. Your times and reuse counts can differ.
Replay the uncut terminal sessions with asciinema. Download a cast for [Zed](../../assets/zed.cast.gz), [uv](../../assets/uv.cast.gz), or [ripgrep](../../assets/ripgrep.cast.gz).

```sh
gzip -dc zed.cast.gz | asciinema play -
```

Use Git, a POSIX shell, the projects’ build prerequisites, and a working installation of `sr`. [Install Subrosa](install.md)

## Set up a disposable directory

1. Start `sh`. Run this setup once. Each example below uses its own checkout.
2. Pick a project below. The shell prints the path to your checkouts and logs.

```sh
demo=$(mktemp -d)
echo "$demo"

checkout() {
    git init -q "$demo/$1" &&
    git -C "$demo/$1" fetch -q --depth=1 "https://github.com/$2.git" "$3" &&
    git -C "$demo/$1" checkout -q --detach FETCH_HEAD
}

jobs_started=""
start_job() {
    (cd "$demo/$1" && shift && "$@") > "$demo/$1.log" 2>&1 &
    jobs_started="$jobs_started $!"
}
finish_jobs() {
    result=0
    for pid in $jobs_started; do wait "$pid" || result=1; done
    jobs_started=""
    return "$result"
}
```

## Zed · five worktrees at once

1. Check out Zed at the recorded revision. Each worktree uses Zed’s Rust 1.98.1 pin.
2. Start two builds, two checks, and one test run. Each job writes its own log.

```sh
checkout zed zed-industries/zed 76659a55a8c10ed355a070f8764a0b1733e3c115
for tree in editor review tests diff types; do
    git -C "$demo/zed" worktree add -q -b "$tree" "$demo/$tree" HEAD
done

start_job editor sr build --locked -p rope
start_job review sr check --locked -p rope
start_job tests sr test --locked -p collections
start_job diff sr build --locked -p streaming_diff
start_job types sr check --locked -p text
finish_jobs
for tree in editor review tests diff types; do
    echo "[$tree]"
    grep -E '^(build|check|test)[[:space:]]|^error\[SR' "$demo/$tree.log"
done
```

All five commands overlapped in the recording. The `rope` build reused 296 units. The `collections` suite passed 19 tests.
If a job reports `SR0013` with “no free byte credits,” the machine cannot admit its memory request.
Keep its log. Run the five jobs again when other memory-intensive work finishes.

## uv · verify a reused pass

1. Import a disposable copy of uv, as in the recording. Run the suite twice, then verify every eligible pass.

```sh
checkout uv astral-sh/uv 46b84fd0bfec23b72f29e8e2185ba68a65052f48
cd "$demo/uv"
sr import
sr test --locked -p uv-pep440
sr test --locked -p uv-pep440
sr test --locked -p uv-pep440 --verify-reuse
```

The second run reused all 63 passes. The verification command printed this comparison.

```console
$ sr test --locked -p uv-pep440 --verify-reuse
Verified 63 reused passes · 0 differed
```

2. Change one expectation in the disposable checkout. Leave the input string as `1.0.dev456`.

```sh
file=crates/uv-pep440/src/version.rs
sed '/"1\.0\.dev456", Version::new/s/with_dev(Some(456))/with_dev(Some(457))/' "$file" > "$demo/version.edited"
cp "$demo/version.edited" "$file"
git diff -- "$file"
sr test --locked -p uv-pep440
```

The changed expectation failed in `version::tests::test_packaging_versions`. Subrosa reported `SR5077` and 62 other tests passed.

3. Restore the original expectation. All 63 tests passed again in the recording.

```sh
git restore -- "$file"
sr test --locked -p uv-pep440
```

## ripgrep · verify three CI shards

1. Import ripgrep at the recorded revision with Rust 1.99.0. Commit the import so every shard sees the same files.

```sh
checkout ripgrep BurntSushi/ripgrep e89fff89ac9af12e8d4ce9d5fd07beb408ca730f
cd "$demo/ripgrep"
printf '[toolchain]\nchannel = "1.99.0"\n' > rust-toolchain.toml
sr import
git add -A
git -c user.name=Demo -c user.email=demo@localhost commit -qm 'Import ripgrep'
```

2. Run all three jobs locally against one plan. Keep the plan, logs, and records outside the checkout.

```sh
(
    export CI=true
    sr --format json ci --plan --shards 3 > "$demo/plan.json" || exit 1
    for n in 1 2 3; do
        git worktree add -q --detach "$demo/shard-$n" HEAD || exit 1
    done
    for n in 1 2 3; do
        start_job "shard-$n" sr ci --partition "$n/3" --plan-file "$demo/plan.json" --record "$demo/$n.json"
    done
    finish_jobs || exit 1
    sr ci verify "$demo/plan.json" "$demo/1.json" "$demo/2.json"
    sr ci verify "$demo/plan.json" "$demo/1.json" "$demo/2.json" "$demo/3.json"
)
```

The plan assigned 13, 12, and 12 items. With two records, verification failed with `SR5041` and named 12 missing assignments.
With all three records it verified **37 of 37**. [Run shards on CI workers](ci.md)

Keep the printed directory to inspect every job log. Remove it when you finish with the checkouts.

## Next

To share your run, include the project revision, host, commands, and whether the store already held results. [Share a result](https://github.com/rebasedinc/subrosa/issues)
