# sr test

Run `sr --format json test --locked [SELECTOR...] [-- ARGS...]` with the [shared options](build-inputs.md).
Pass harness arguments after `--`. The default selection includes library doctests.
A native package has one integration test crate, `tests/main.rs`, unless it sets `test-layout = "cargo"`.
Declare each other file of `tests/` there as a module, or as a crate in `[crates]`.
The tests of an undeclared file do not run. It gives `SR5015`, also when `tests/main.rs` does not exist.

## Select

- Bare words match name fragments. `package:`, `crate:`, `kind:` and `test:` match whole values with `*` as a wildcard.
  `kind:doctest` selects documentation tests, and `kind:*` also replays the fuzz corpora. Match any term per key and all keys. Exclusions (`!` prefix) win. Quote shell metacharacters.
- For a named libtest case or doctest, `SR5077` supplies the crate, kind and listed case name.
  Use these terms together to avoid building unrelated test binaries. A case name alone can match several binaries.
- A run with no words takes those of `[test] select` in the root `subrosa.toml`. `sr ci`, shards and bundles take them too.
  For example, `select = ["!test:needs_a_lab"]` leaves out each test of that name.
  Words on the command line replace the key, so `sr test 'test:*'` runs each test.
  The text summary counts the tests and the test crates that the key leaves out. The doctests of a library count as one test crate.
  A crate that the key leaves out whole does not build and has no JSON record.
- `--failed` selects failures and tests without recorded outcomes (`SR5028`). `--since REV` selects affected units. `REV...` uses the merge base.
- `--no-run` builds test binaries without executing tests or compiling doctests.
  Combining it with `--no-capture`, `--junit`, `--failed`, `--seed`, `--fixture`, `--bless` or `--coverage` gives `SR0005`.
- `--seed HEX` takes 1–16 hex digits. Another value runs only the tests that took random data of the system. A pass of each other test stands for each seed.
- `--no-capture` shows libtest output.
- `--junit FILE` writes a report. The `time` of a `testcase` is that of the process of the test, so a CI service can split tests by it.
  A reused pass has the time of the run that passed. A test that shares its process with others has no `time`.
- `--coverage` writes `lcov`, `json` or `html` under `target/`. It covers the crates of one compiler.
  `SR4034` names each package of another compiler. Select that package for a report of its own.
- On Linux, running tests keep their trace records in `/dev/shm/sr-<uid>`, or in the store with less than 256 MiB free there.
- `--edits FILE` evaluates a candidate such as an [async helper](preinstantiate.md). Get write permission for `--accept` (passing edits) and `--bless` (compile-fail expectations).

## Test environment

Tests never inherit `SSH_CLIENT`, `SSH_CONNECTION`, `SSH_TTY`, `XDG_SESSION_ID`, `OLDPWD`, `SHLVL` or `_`.
A new SSH session or a `cd` keeps saved passes. On Linux, `PWD` stays an input: run from the same directory of the checkout.
Repeat `--unset-env NAME` on `sr test` or `sr ci` to remove other inherited test variables.
The names add to `[test] unset-env` in the root `subrosa.toml`. Builds keep their inputs.
Project and runner settings can supply values. Cargo ignores this setting after export.
A test that starts `env!("CARGO")` or the value of `CARGO` starts the Cargo of the toolchain, as with Cargo.
Subrosa sets `MAKEFLAGS` to its own jobserver and removes `CARGO_MAKEFLAGS`, so a nested `make -j` supplies the jobs of its children.
It sets `RUSTC_ICE=0` when no variable sets it. A nightly `rustc` then reads no clock at its start, so a test that starts it can keep its pass.
Each test process gets an empty temporary directory of its own. A passing test loses it at its end.
When a failed test leaves a file there, the directory stays and a note of `SR5077` names it. Delete it after you read it.

Use nonempty names without `=` or NUL (`SR0004`). Windows ignores case. Omit `--no-run` (`SR0005`).
Verify with the same options. Read [sr why reuse](why-reuse.md) before the next run.

## Limits

`timeout` and `slow` of `[test]` and its groups are the seconds of one test. The defaults set no limit.
A process of several tests gets that time for each of them: library doctests, and a group with `process = "shared"`.
The compile of doctests has no limit. `SR5024` stops the process and fails each test that had not ended. `SR5025` is a warning.

## Run a fixture

A fixture is a workspace binary that tests run. Declare its consumers in the root `subrosa.toml`.

```toml
[test.groups.requests]
tests = ["package:greet kind:test crate:requests"]
fixtures = ["TEST_SERVER=tools/server"]
```

Use whole test binaries in `tests`. Case selectors and invalid bindings give `SR1003`.
Subrosa combines bindings from all matching groups. Two bindings for one variable in one binary give `SR1003`.
Only selected consumers need the program. Filtering case names still requires the program for a matching binary.
For a single run, repeat `--fixture NAME=PACKAGE/BIN` to add programs for all selected tests.

1. Choose a distinct variable for each binding. Use the same name rules as `--unset-env`.
   Avoid names that Subrosa controls, including `CARGO_BIN_EXE_*` and `SUBROSA_*`. Invalid command bindings give `SR0004`.
2. Check each binary against the workspace (`SR4003`). Enable its required features by default (`SR4006`).
   Subrosa resolves the fixtures together for the test target and profile. Their workspace packages use default features.
   Each third-party package gets the features that a test of the default members gives it, whatever this run selects.
   So the run can download sources that only those tests need.
   Test feature options apply only to the test resolution.
3. Read the path from the variable at run time. Each binding overrides an inherited value for the tests.
   Build scripts and compilers get no fixture binding. A failed link blocks its consumers.
   Run the file at its private path under `target/`. A source edit keeps the path stable. Different build settings can change it.
4. Keep the bindings when you repeat or verify the run. Omit `--fixture` for plans, shards and bundles (`SR0005`).
   `--no-run` skips declared fixtures. Bundles cannot supply declared fixtures (`SR0005`).

## Read results

1. Keep each `case` by `package`, `crate`, `kind`, `name`, `outcome` and `reused`. Preserve duplicates.
   Doctests that one macro writes can share a name. If one of them fails, each gets `failed`.
   For passes, null `reused` means fresh. An object gives `origin`, Unix `time` in seconds and duration in `micros`.
   The origin is `this machine` or `team store`. For a [signed pass](store-publish.md), `time` gives the local import time.
   Subrosa verifies the test program, launch inputs, file reads and variables before reuse.
   Local and signed passes require matching processor capabilities and available processor count. A failed processor check forces execution.
   For a shared process, the signed record includes the names and outcomes of passed and ignored cases.
   A machine-dependent pass stays local.
   Case `status`, `duration` and `seed` can be null.
   Cases follow plan order across run units and inventory order within each unit. Later cases and units can still run.
2. Each `test` run unit has zero or more cases. Keep `harness`, `class`, `status` and `counters`.
   The `test` records follow plan order. Both records use microseconds for `duration`. Non-null `stdout` and `stderr` are output digests.
3. For ordinary execution, require one `tests` summary. Match `runs` to units and counts to cases.
   Report `passed`, `failed`, `ignored`, `filtered`, `unstarted` and `omitted` separately. Absent `omitted` means zero.
4. Reject missing expected cases, unfinished work, failures (`SR5077` case, `SR5017` run) and late errors.
   `SR5047` means no match. In `[test] select`, only a term with no `!` can give it. A build failure (`SR5003`) can follow a zero-case summary. Coverage remains unknown.
   `SR5072` needs two failures alone and a pass after the named test with the same seed. Keep the failure.
   `SR5085` means that no program of this host starts the tests of their target. Those units did not run.
   Its help names a bundle of the tests, `target/tests.tar`. A note says why there is none.
5. For `--verify-reuse`, apply [the verification rules](verify-test-reuse.md).
   With `--no-run`, it verifies the reused compiles instead, under [the rules of a build](build-inputs.md).

## Split or bundle tests

Use [the shard procedure](ci.md) with `sr --format json test --workspace --locked` in place of `sr --format json ci --locked`.
For plans, shards and bundles, omit selectors, `--failed`, `--since`, `--bless` and `--no-run`.

1. `--bundle FILE` builds a test archive and plan without running tests. Accepts `--shards N` and repeated `--weights RECORD`.
   Omit `--plan`, `--partition`, `--plan-file` and `--record`. Neither bundle mode accepts `--coverage`, `--edits` or `--accept`.
2. On `SR5055`, run `sr test --workspace --locked kind:doctest kind:ui` separately for the workspace.
   `SR0018` means a test needs its build host. `SR5044` means the write failed.
3. On a host of the target, or on one with its declared `runner`, run `sr --format json test --run-bundle FILE`.
   Use the same release and trusted archive.
   Omit build, selection and planning options. For shards, add `--partition K/N --record RECORD` and [verify the bundle](ci-verify.md).
   Stop on corruption (`SR5054`) or a release mismatch (`SR5036`).
