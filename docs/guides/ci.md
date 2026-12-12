# CI

Run workspace checks alongside Cargo or run the required checks of a native Subrosa project.

## Try CI on a Cargo workspace

Start at the Cargo workspace root with a committed `Cargo.lock`.
`sr ci` checks and tests every member, including members outside Cargo's `default-members`.

Subrosa reads the Cargo manifests and lockfile. It writes its own files under the Cargo target directory and in the Subrosa store.
Project build scripts and tests can still write files. Read the trial warnings for settings that Subrosa handles differently.

1. Add a shadow job that runs `sr ci --locked` alongside Cargo. Keep the Cargo job required and the shadow job optional.
   [GitHub Actions workflow](#github-actions) · [Store setup for other CI systems](#keep-the-store-in-the-ci-cache)
2. Check that both jobs use the same `Cargo.lock`. A missing lock or a required dependency change gives SR6008.
3. Compare the named tests, outcomes, and skips for the same commit, compiler, features, and target.
   Use `cargo check --workspace --locked` and `cargo test --workspace --locked` for the Cargo baseline.
   Use `sr --format json ci --locked` for per-case outcomes and counts of compiled and reused units.
4. Record elapsed time for each whole job, including cache transfers. Compare cold jobs separately from jobs with restored stores.
   Use the same runner type and collector for CPU time and peak memory.

A failed check or test fails the shadow job. Its status stays visible on the pull request.
For a required Subrosa check, run `sr ci --locked --verify-reuse` until your team evaluates the test observation limits.
Subrosa reruns eligible cached passes in fresh processes and reuses compiled artifacts. [Test observation limits](#verify-reuse-on-a-schedule)
Sharding and the optional GitHub dependency submission require native manifests. A shard request in a Cargo trial gives SR1010.

### Example from scopeguard

Cargo and Subrosa used rustc 1.100.1 on macOS Arm64 with scopeguard 1.2.0 at `bb988222`.
The checkout included a Cargo-generated `Cargo.lock`. Both tools passed the same eight unit tests and six doctests.
With an empty store, Subrosa compiled one unit for the check and three for the tests.

We then ran two local jobs in fresh checkouts at the original path. Each job restored a copy of that store.
The ordinary shadow job compiled nothing and reused eight test passes. The verification job printed these status lines.

```console
$ sr ci --locked --verify-reuse
check        passed      7ms  1 unit reused
Verified 8 reused passes · 0 differed
test         passed    493ms  3 units reused · 14 tests passed
ci           passed    518ms  2 checks
```

Changing one assertion made both tools identify `tests::test_defer` as the only failing test. Cargo exited 101 and Subrosa exited 1.

## Required checks

In a native project, `sr ci` runs each check that the root `[policy] required` names. With no `required`, it runs `check` and `test`.

```toml
[policy]
required = ["check", "test", "fmt"]
```

| Value | What `sr ci` runs |
| --- | --- |
| `check` | `sr check` of each member. |
| `test` | `sr test` of each member. |
| `fuzz` | `sr test kind:fuzz`, which replays the corpus of each fuzz crate. |
| `features` | `sr check --all-contexts`: each feature context that `[policy] features` of a package names. |
| `msrv` | `sr check --msrv`: each package that states `rust-version`, with that exact rustc. |
| `fmt` | `sr fmt --check`, which changes no file. |
| `supply-chain` | Check the selected plans or the full lock against the root policy and a checksum-pinned RustSec snapshot. |

`sr ci` runs the checks in the order of this table. When git tracks a native project's exported Cargo file, `sr ci` also
checks that the file equals its export.

A check that has nothing to check is missing, and `sr ci` fails with SR5030. `fuzz` is missing when no fuzz crate has
an input, and `msrv` when no member states `rust-version`. SR6019 names a missing or invalid supply-chain snapshot.

The output names each check, its result, and its elapsed time. Counts show what compiled or what Subrosa reused.
For a failed test, the diagnostic names the test and gives the command that runs it again.

## Check dependency policy

Add `supply-chain` to the required checks in the root manifest. This policy permits two licenses.

```toml
[policy]
required = ["check", "test", "supply-chain"]

[policy.supply-chain]
licenses = ["MIT", "Apache-2.0"]
registries = ["crates-io"]
deny = [{ package = "obsolete", reason = "The team removed this dependency" }]
```

Run `sr ci --locked`. SR6020 names the package, the rule, and the fix.
The check uses the sources, versions, features, and dependent packages that the build plan selects.
A package ban or feature restriction can change which version `sr lock` selects. If no permitted version fits, resolution reports the conflict.
CI checks advisories and licenses against the selected host and target packages, including after a build cache hit.
A package can satisfy an SPDX `OR` expression with either license. It must satisfy both licenses in an `AND` expression.

The release includes the checksum of a RustSec snapshot. The first check reads the archive and stores its verified index.
RustSec publishes most records under CC0. Records adapted from GitHub use CC BY 4.0 and identify their source. [RustSec license](https://github.com/RustSec/advisory-db/blob/35cac1c5054654c38bccc4e77818412dd03f1f3d/LICENSE.txt)

Later checks reuse that index. To update it, set `snapshot = { source = "advisories.tar.gz", sha256 = "<64 lowercase hex digits>" }`.
The source can also be an HTTPS URL. The JSON `supply-chain` record gives the checksum, stored bytes, and acquisition, parsing, and check times.

Use `git` for permitted repository URLs and `targets` for target triples. Use `features` to permit or deny package features.
Give each exception a package, rule, reason, and expiry date. An optional `via` list restricts it to the named direct dependents.
An expired exception fails CI. For a license file, `clarify` binds the reviewed `expression` to its `package`, `file`, and `blake3` digest.

`sr import` reads `deny.toml` and `.cargo/audit.toml`. Review each reported key and set an expiry for each imported exception.
Keep a separate check for any rule you still need outside the imported policy.
Set `scope = "full-lock"` in `[policy.supply-chain]` to check packages outside the selected build plans.
The check reads each domain lock and the original `Cargo.lock`. It includes optional packages and packages for other targets.
The default `scope = "plans"` checks the packages in the selected build plans. Feature rules use the features of each selected plan.

The full-lock check covered all 39 pinned projects in the comparison with cargo-deny 0.22.3.
It found each package warning and error that cargo-deny reported. A full lock can expose additional findings in optional and target-specific dependencies.
An allowance that cargo-deny calls unused can apply to one of those packages.
For Agave, cargo-deny needed Cargo metadata with one additional forwarded feature. The package versions and dependency edges were identical.

1. Import the policy. Review each reported input and set an expiry for each waiver.
2. Run both checks against the same lock and advisory snapshot. Inspect the additional full-lock findings.
3. Remove the corresponding cargo-deny or cargo-audit job once the native check covers your policy.

Keep an external check for these settings when your policy uses them.

| Policy | Settings that need cargo-deny |
| --- | --- |
| Graph | Package exclusions, named features, per-target feature lists, `exclude-dev`, and `exclude-unpublished` |
| Advisories | Additional databases, freshness limits, Git options, patch policy, scoped or time-limited advisory ignores, and individual yanked-version ignores |
| Bans | Nonempty package allowlists, workspace dependency rules, dev-only duplicate settings, and default-feature levels other than `allow` |
| Build scripts | Executable or interpreted-file detection, file globs, checksum bypasses, and scans of build dependencies |
| Licenses | Build or dev filters, private source exclusions, versioned exceptions, and clarifications with multiple files |
| Sources | Private sources, required Git reference types, unused allowed sources, and unused organization levels other than `allow` |

For `.cargo/audit.toml`, import converts `advisories.ignore`. Review other cargo-audit settings when the importer reports them.
CI treats a newly imported waiver as expired until you set its expiry.

### Verify new packages against a witnessed checksum log

Obtain the log URL, its verifier key, and the witness keys from your organization.
A witness signs a checkpoint that states the size and root hash of the log.
A database observation records the crates.io account ID when available. An API observation can also identify the provider, repository, build, and commit.
Missing publisher evidence cannot confirm continuity with an earlier trusted publish.
The quorum is the number of different witness signatures your policy requires.

1. Set `registries.crates-io.log` to `<url> <log-key> <quorum> <witness-key> ...` in the machine configuration.
2. Run `sr lock` to verify each new package version against the configured history.
3. Run `sr lock --locked --offline` to replay the accepted lock from the populated store.

SR7006 reports a missing witness signature, an invalid signature, or inconsistent history. A refusal preserves the previous lock.
If a witness is unavailable, keep the accepted lock and restore access to a checkpoint with the required signatures.
Then run `sr lock` again. [Diagnostic SR7006](reference/codes.md#sr7006-checksum-log-check-failed)

## Incremental state

A build for CI writes no incremental state, because no edit follows it. This applies to each command while the
variable `CI` is `true`. Most CI hosts set it. On a developer host, each command keeps incremental state for each
workspace member, so `sr ci` reuses the results of `sr check` and `sr test`.
Use `sr why rebuild <crate>` after a build to see why its actions ran.

## GitHub Actions

The action installs Subrosa and runs `sr ci` after `actions/checkout`. [GitHub Marketplace](https://github.com/marketplace/actions/subrosa-action) · [Action repository](https://github.com/rebasedinc/subrosa-action)

```yaml
name: subrosa shadow
on:
  push:
    branches: [main]
  pull_request:
permissions:
  contents: read
jobs:
  subrosa-shadow:
    runs-on: ubuntu-24.04
    steps:
      - uses: "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1" # v7.0.1
        with:
          persist-credentials: false
      - uses: "rebasedinc/subrosa-action@f0e5fdc2479449a82ad43b9ba23770af3e0c933f" # v0.1.0
        with:
          run: ci --locked
```

The example pins version 0.1.0 of the action to its full commit. Marketplace also supports `rebasedinc/subrosa-action@v0.1.0`.
The action verifies the signed CLI archive, version, and source revision before installation.

| Input | Default | Value |
| --- | --- | --- |
| `run` | `ci` | The arguments of `sr`, as words separated by spaces. No word is a glob, and a quote groups no words. |
| `version` | `0.1.0` | The version of the release of `sr`, such as `0.1.0`. |
| `remote` | Environment variable `SUBROSA_REMOTE` | The record endpoint and public verifier for signed team builds. [Team store setup](#share-a-protected-branchs-builds) |
| `submit-dependencies` | `false` | When `true`, a push to the default branch submits the dependencies to GitHub. See [Dependency submission](#dependency-submission). |

The action runs `sr` in the root of the checkout, so the root of the project is the root of the repository. It runs
on the hosts of the release: Linux x86_64 and AArch64 with glibc 2.17 or later, such as `ubuntu-24.04`, macOS on Apple
silicon, and Windows x86_64.

With the default repository cache, the action runs these steps.

| Step | What it does |
| --- | --- |
| Install sr | Runs the installer of the commit of the action, which verifies the signed SHA-256 digest and the version. For its default CLI release, it also verifies the source revision. Prints one line. |
| Restore the store | Restores the newest store of the same OS and architecture, of the same `run` when one exists. A failed restore warns, and `sr` starts with an empty store. |
| Run sr | Runs `sr` with the words of `run`. |
| Submit the dependencies | With `submit-dependencies: true`, on a push to the default branch only: submits the snapshot of the locks to GitHub. |
| Collect the store | On a push to the default branch only: `sr store gc --ci`. Prints one line. |
| Save the store | On a push to the default branch only: saves the store with a key for the commit. |

A pull request saves no store. Each entry of a pull request takes the cache quota of the repository, and GitHub then
removes the older stores of the default branch. The key of a store also names the words of `run`, so two jobs of one
commit save two stores.

The check rows have the same format locally and in GitHub Actions. This native project also requires `fmt`.

```console
$ sr ci
check        passed      1ms  1 unit reused
test         passed     33ms  2 units reused · 1 test passed (1 reused from this machine)
fmt          passed    424µs  1 crate root checked
ci           passed     45ms  3 checks
```

In GitHub Actions, an annotation links to its source location when one is available. The log keeps diagnostics
beyond the annotation limit. The job summary lists the checks and diagnostics. Expand **Test output** in the log to see what a
failed test wrote. SR5077 gives the command that runs the test again. SR5003 gives the command that compiles the
failed check again. A check that takes five seconds gives a plain progress line. Later updates show changes
in its completed work.

## Share a protected branch's builds

Set `SUBROSA_REMOTE` to a record endpoint, a space, and the public verifier.
The signing job creates each record once. Each reader verifies its signature and every output before reuse.
A local hit sends no request.

| Storage | Record or blob endpoint | Access |
| --- | --- | --- |
| S3-compatible | `https://BUCKET.s3.REGION.amazonaws.com` | AWS access key, secret, optional session token, and `AWS_REGION` |
| Azure Blob Storage | `azure+https://ACCOUNT.blob.core.windows.net/CONTAINER` | Microsoft Entra access token in `SUBROSA_AZURE_TOKEN` |
| Google Cloud Storage | `gcs+https://storage.googleapis.com/BUCKET` | OAuth access token in `SUBROSA_GCS_TOKEN` |
| Shared directory | `dir:/absolute/path` | Read access for consumers and write access for the signing job |
| OCI registry | `oci+https://HOST/REPOSITORY` in `SUBROSA_REMOTE_BLOBS` | Registry bearer token in `SUBROSA_OCI_TOKEN` |

The default blob endpoint is the record endpoint. To select different storage for outputs, set `SUBROSA_REMOTE_BLOBS` on readers and signers.
An OCI registry stores outputs. Keep signed records in a directory or an object store that supports create-only writes.
The shared filesystem must support atomic hard links. Cloud and registry clients can read public objects anonymously.

1. Generate a 32-byte Ed25519 seed in your secret manager. Store its 64 lowercase hexadecimal digits as `SUBROSA_REMOTE_SIGNING_KEY`.
2. On the signing machine, run `sr store publish --verifier acme-ci` with that secret in the environment. Copy the public output.
3. Set the repository variable `SUBROSA_REMOTE` to your record endpoint, a space, and the public verifier. Use the same setting on developer machines.
4. Give readers permission to get objects and detect missing keys. Give the signing job permission to create objects under `team-v1/acme-ci/`.
5. Run a protected build and a separate signing job. Pin both to the same action commit and CLI version.

The example pins the published 0.1.0 release. Its team builds require macOS Arm64.
For Linux or Windows, follow the [source build instructions](#share-libraries-from-a-source-build).

```yaml
on: [push, pull_request]
permissions:
  contents: read
env:
  SUBROSA_REMOTE: ${{ vars.SUBROSA_REMOTE }}
jobs:
  build:
    runs-on: macos-15
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
      - uses: rebasedinc/subrosa-action@f0e5fdc2479449a82ad43b9ba23770af3e0c933f # v0.1.0
        with:
          run: build --release
        env:
          AWS_REGION: ${{ vars.AWS_REGION }}
          AWS_ACCESS_KEY_ID: ${{ secrets.TEAM_READ_ACCESS_KEY_ID }}
          AWS_SECRET_ACCESS_KEY: ${{ secrets.TEAM_READ_SECRET_ACCESS_KEY }}
  sign:
    needs: build
    if: github.event_name == 'push' && github.ref_protected && startsWith(github.ref, 'refs/heads/')
    runs-on: ubuntu-latest
    permissions:
      actions: read
      contents: read
    environment: team-signing
    steps:
      - uses: rebasedinc/subrosa-action@f0e5fdc2479449a82ad43b9ba23770af3e0c933f # v0.1.0
        with:
          run: store publish
        env:
          AWS_REGION: ${{ vars.AWS_REGION }}
          AWS_ACCESS_KEY_ID: ${{ secrets.AWS_ACCESS_KEY_ID }}
          AWS_SECRET_ACCESS_KEY: ${{ secrets.AWS_SECRET_ACCESS_KEY }}
          SUBROSA_REMOTE_SIGNING_KEY: ${{ secrets.SUBROSA_REMOTE_SIGNING_KEY }}
```

For a public bucket, omit the two reader credentials. Give a private bucket's build job separate read credentials.
Keep write credentials and the signing seed in the protected `team-signing` environment.
Restrict that environment to the protected branches. The signing job receives the build's files and runs no project command.

### Share libraries from a source build

GitHub Actions can stage and publish libraries only on a push to a protected branch.
Other jobs and developer machines can read signed results.
Use a [source build](../../README.md#try-it-on-your-cargo-workspace) on GNU/Linux x64 or Arm64, Windows x64 with MSVC, or macOS Arm64.
The pinned action above installs the signed release.

1. Build `sr` from the same revision for each job and reader. Configure `SUBROSA_REMOTE` on each machine.
2. Give the build job read access. Set `SUBROSA_REMOTE_STAGE` to an empty directory outside the checkout.
3. Run `sr build --release`. Transfer the directory to a separate signing job as a private artifact.
4. Give only the signing job the signing key and write access. Set `SUBROSA_REMOTE_STAGE` to its downloaded directory.
5. Run `sr store publish` in the signing job without checking out the project.
6. On a matching host, point `SUBROSA_STORE` at a new empty directory. Run `sr build --release --format json`.

In a matrix, give each build and its signer the same artifact name. Use a distinct name for each build.
The [current action source](https://github.com/rebasedinc/subrosa-action#readme) calls this input `handoff`. The pinned v0.1.0 action lacks this input.

### Check a remote hit

Look for a positive `hits` value in `remote-cache`. The `reused` count also includes local results.
This macOS Arm64 example uses an empty local store and one eligible library. The final two records show the result.

```console
$ sr build --release --format json
{"type":"remote-cache","hits":1,"bytes":3659,"lookup_us":491,"transfer_us":4963,"verify_us":558}
{"type":"build","profile":"release","compiled":0,"reused":1,"failed":[]}
```

Each producer restricts compiler reads to the package snapshot, dependencies, compiler, and system runtime.
Linux producers need Landlock ABI 3 or later. Windows producers use a restricted process token.
On the first eligible miss, a Windows producer makes a private compiler copy for the build. Readers need no copy.
If the host cannot enforce the rule, Subrosa reports SR5080 and keeps the build local.
Each host architecture, runtime, and compiler has a separate cache key.
Eligible workspace and registry libraries can share results. A restored registry library keeps its published path in `file!()`.
The project must lock its compiler. Build scripts, procedural macros, custom compiler flags, and incremental compilations stay local.
A library that needs a file outside its package can still build locally.

Each signed record identifies the output tree, file sizes, and object times.
Subrosa verifies the signature, namespace, tree, and each blob before it uses the result.
A missing blob causes a local compile. An invalid signature or a changed blob fails the build with SR5080.
A lookup can take five seconds. A result's transfers can take thirty seconds.
An unavailable store gives a warning and the build continues locally. Set `SUBROSA_REMOTE_REQUIRED=true` to fail on an outage.
The GitHub action requires the remote store by default. Set `SUBROSA_REMOTE_REQUIRED=false` to permit local fallback in that job.
Protected producers rebuild one in 64 remote hits and compare output trees. Set `SUBROSA_VERIFY_SAMPLE=1/1` to rebuild every remote hit on the producer.

The `remote-cache` record gives retained bytes and microseconds spent on lookup, transfer, and verification.
The next unchanged build uses the local store and sends no request. Run `sr store verify` to check the local store.

## Keep the store in the CI cache

The default GitHub action cache keeps the store. On another CI system, use these steps.

1. Put the store on the volume of the checkout, with the variable `SUBROSA_STORE`. Each final file in `target/` then
   takes no new blocks ([Final files](reference/support.md#final-files-in-target)).
2. Restore the newest store of the same OS and architecture.
3. Run `sr ci`.
4. On a push to the default branch only, run `sr store gc --ci`.
5. On a push to the default branch only, save the store with a new key for the commit.

`sr store gc --ci` keeps each output and record. It removes blobs and sources by their age and the budget, because a
CI cache can fetch them again. A cache never replaces the value of a key, so a key that stays the same keeps the
first store that it saved.

## Shards

Commit the lock before you plan. Keep the plan and records outside the checkout so that they do not change its
inputs. This example uses a workspace with one crate root and `required = ["fmt"]`.

1. Create a temporary directory and write the plan as JSON.

   ```console
   $ ci_dir=$(mktemp -d)
   $ sr --format json ci --plan --shards 2 > "$ci_dir/plan.json"
   ```

2. Run each shard of the plan, and write its record.

   ```console
   $ sr ci --partition 1/2 --plan-file "$ci_dir/plan.json" --record "$ci_dir/record-1.json"
   fmt          passed    105ms  1 crate root checked
   shard 1/1 · 1 ran
   ```

   The plan of this small project holds one shard, so shard 2 holds no item. A shard holds at least the work that pays
   for the start of a CI job, and each test binary whole.

   ```console
   $ sr ci --partition 2/2 --plan-file "$ci_dir/plan.json" --record "$ci_dir/record-2.json"
   shard 2 · no work
   ```

3. Check that the records cover each assignment of the plan.

   ```console
   $ sr ci verify "$ci_dir/plan.json" "$ci_dir/record-1.json" "$ci_dir/record-2.json"
   1 of 1 assignment verified
   ```

4. Weigh the next plan with a record of an earlier run. Each item then weighs the work that it recorded.

   ```console
   $ sr ci --plan --shards 2 --weights "$ci_dir/record-1.json"
   Shard 1 of 1: 1 item · weight 1µs
   Planned ci · 1 item on 1 shard
   ```

In GitHub Actions, one job writes the plan, one job runs each shard with the action, and one job verifies the
records. The jobs of the plan and of the check need `sr` and no store, so they run the installer of
[Install](install.md) in place of the action. Give the installer the version of the release that the action is pinned
to. A job of another release stops with
[SR5036](reference/codes.md#sr5036-a-plan-is-of-another-source-or-release). The record of a shard goes up also when
the shard fails.

```yaml
jobs:
  plan:
    runs-on: ubuntu-24.04
    steps:
      - uses: "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1" # v7.0.1
        with:
          persist-credentials: false
      - run: |
          curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh -s -- 0.1.0
          "$HOME/.local/bin/sr" --format json ci --plan --shards 2 > "$RUNNER_TEMP/plan.json"
      - uses: "actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9" # v7.0.2
        with:
          name: plan
          path: ${{ runner.temp }}/plan.json
  shard:
    needs: plan
    strategy:
      fail-fast: false
      matrix:
        shard: [1, 2]
    runs-on: ubuntu-24.04
    steps:
      - uses: "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1" # v7.0.1
        with:
          persist-credentials: false
      - uses: "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333" # v8.0.2
        with:
          name: plan
          path: ${{ runner.temp }}
      - uses: "rebasedinc/subrosa-action@f0e5fdc2479449a82ad43b9ba23770af3e0c933f" # v0.1.0
        with:
          run: ci --partition ${{ matrix.shard }}/2 --plan-file ${{ runner.temp }}/plan.json --record ${{ runner.temp }}/record-${{ matrix.shard }}.json
      - if: ${{ !cancelled() }}
        uses: "actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9" # v7.0.2
        with:
          name: record-${{ matrix.shard }}
          path: ${{ runner.temp }}/record-${{ matrix.shard }}.json
  verify:
    needs: shard
    if: ${{ !cancelled() }}
    runs-on: ubuntu-24.04
    steps:
      - uses: "actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333" # v8.0.2
        with:
          merge-multiple: true
          path: ${{ runner.temp }}
      - run: |
          curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh -s -- 0.1.0
          "$HOME/.local/bin/sr" ci verify "$RUNNER_TEMP/plan.json" "$RUNNER_TEMP/record-1.json" "$RUNNER_TEMP/record-2.json"
```

Each shard saves its own store on a push to the default branch, because the words of `run` differ.

## Affected work

`sr build`, `sr check`, `sr test`, and unsharded `sr ci` take `--since <revision>`. Each one then selects only the work that the changes
since that commit can affect. `<revision>...` takes the merge base of the revision and `HEAD`, as a pull request
needs.

In this workspace of two members, the branch changes only `parser`:

```console
$ sr check --since main...
Selected 1 of 2 units since `main...` (sha1:8ae36fd0a2edd3731d982d71a60cb7bb51892ec6)
check        passed    456ms  1 unit compiled
```

Preview the affected units with `sr check --since HEAD --plan`. The preview prints the selection and starts no build action.

When a revision names no commit, the command selects each unit and reports the cause.

Subrosa can omit a compile-fail case that replaces a tracked `trybuild` test on four hosts.
These hosts are macOS ARM64, Linux x64 and ARM64 with glibc, and Windows x64 with MSVC.
The case must have passed with the same test binary, compiler diagnostics, path mappings, and expected file.

1. Run `sr test` once on the base commit.
2. Change only `tests/ui/right.stderr` in a suite with two compile-fail cases, `left` and `right`.
3. Run `sr test --since HEAD`. The output marks `left` as `omitted` and reports the mismatch in `right`.
4. Run `sr test` with a fresh store. Both cases execute. Only `right` fails.

Subrosa checks these inputs before queuing the case. Missing history, an untracked case, or a different test binary requires execution.
If a group uses a shared process, Subrosa preserves that boundary.
Other native tests can read files that Git ignores. Their case records cannot prove that the observer saw every runtime input.
For that reason, `sr test --since HEAD` executes these cases, even with a clean Git diff.
The JSON `comparison` record gives `"widened":"runtime"` when incomplete case coverage causes this decision.

For example, the `settings` case reads an ignored settings file. The `words` case reads a tracked dictionary.
Changing the settings makes `settings` fail and leaves `words` passing. A full run in a fresh store gives the same results.
Changing the dictionary instead makes only `words` fail. Stock Cargo finds the same failure for each edit.

## Verify reuse on a schedule

`sr test` reuses the pass of a test while each input that its trace observed keeps its value. A test can reach an
input that the trace does not see, such as a socket that a system call instruction opens. Then a reused pass can hide
a failure. [Support and limits](reference/support.md) names such inputs.

`sr test --verify-reuse` runs each test whose recorded pass would stand for its run in a fresh process. The fresh run
takes the seed of the pass and no result from the store. Each fresh run that passes keeps the record of its pass.

This output comes from the tests of the crate `semver`:

```console
$ sr test --verify-reuse
Verified 38 reused passes · 0 differed
test         passed    357ms  72 units reused · 38 tests passed
```

When a fresh run fails, the test runs once more. Each difference fails the command with
[SR5076](reference/codes.md#sr5076-a-reused-pass-that-a-fresh-run-did-not-repeat), and the record of the pass grants no
later reuse. When the second run passes, SR5076 names the test as flaky. Otherwise, report the test to Subrosa with
both outputs. SR5076 names each file of the output below `target/<profile>/verify-reuse/`.

A verification costs a run of each test that it verifies. If your team accepts pass reuse on pushes, verify it on a schedule. Give
the job the steps that check out the repository, install `sr`, and restore the store. Then run
`sr test --verify-reuse`. The job verifies only the passes that the restored store holds.

```yaml
on:
  schedule:
    - cron: "17 4 * * 1"
```

## Scheduled dependency updates

The scheduled workflow opens one pull request per package group and one per RustSec advisory.
It reads the native locks and the same verified advisory snapshot as CI.
It runs `sr ci --locked --since` against the scheduled commit before it opens a pull request.
CI applies the required project policy. A failed group leaves other groups free to finish.

A release can migrate a plain root Cargo entry with `sr import --apply-fixes`. The generated workflow pins the reusable workflow to a full commit. If an older CLI generates a call to `rebasedinc/subrosa`, replace its `uses` line with the example below.
For a custom schedule or group policy, follow these steps.

1. Allow GitHub Actions to create pull requests in the repository's Actions settings.
2. Add this workflow to the default branch. Pin the reusable workflow to the full commit of the action release.
3. Remove the Cargo entries from `.github/dependabot.yml`. Keep the entries for other ecosystems.

```yaml
name: Update Rust dependencies
on:
  schedule:
    - cron: '17 5 * * 1'
  workflow_dispatch:
jobs:
  updates:
    permissions:
      actions: read
      contents: write
      pull-requests: write
    uses: rebasedinc/subrosa-action/.github/workflows/dependency-updates.yml@f0e5fdc2479449a82ad43b9ba23770af3e0c933f # v0.1.0
    with:
      groups: '{"serde":["serde","serde_json"]}'
```

Omit `groups` to put ordinary updates in one pull request. Unlisted packages share the `other` group.
An affected package leaves its ordinary group. Its advisory selects the smallest published fix that the project permits.
A fix that violates a version requirement, publisher rule, or minimum publish age cannot open a pull request.
The default minimum publish age is seven days. A run with no changes opens no pull request.

Run `sr update --list` to see each locked package and its advisory IDs.
Use `sr update --advisory <id>` to apply one fix locally. Use `sr update <package>...` to update a group.
The check job has read permission. A separate job publishes the patch that the check job captured before it ran dependency code.

## Dependency submission

GitHub takes the dependencies of a commit as a snapshot, through its
[dependency submission API](https://docs.github.com/en/rest/dependency-graph/dependency-submission#create-a-snapshot-of-dependencies-for-a-repository).
`sr query inventory github` writes the snapshot, with one manifest for each native lock. A manifest holds each locked
package that has a package URL. A member and a path package have none.

To submit the snapshot of each push to the default branch, set the input `submit-dependencies` of the action. The
permission `contents: write` lets the token of the job submit.

```yaml
jobs:
  ci:
    runs-on: ubuntu-24.04
    permissions:
      contents: write
    steps:
      - uses: "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1" # v7.0.1
        with:
          persist-credentials: false
      - uses: "rebasedinc/subrosa-action@f0e5fdc2479449a82ad43b9ba23770af3e0c933f" # v0.1.0
        with:
          submit-dependencies: true
```

The step runs `sr query inventory github --locked` after `sr`, with the store of the job. `--locked` fails the step
when a lock needs a change. In GitHub Actions, the snapshot names the commit, its ref, and the job from the variables
of the run: `GITHUB_SHA`, `GITHUB_REF`, `GITHUB_RUN_ID`, `GITHUB_WORKFLOW`, and `GITHUB_JOB`. GitHub answers a snapshot
that it takes with status 201. For an error status, the step prints the answer of GitHub and fails.

Enable the dependency graph and Dependabot alerts in repository settings.
Open **Security → Dependabot alerts** and check the manifest path on the alert.
On 2026-12-10, GitHub accepted snapshot `133622884` from a private fixture with only native manifests and locks.
Dependabot opened alert #1 for `shlex` 1.1.0 and named `subrosa.lock` as its manifest.
The update publisher opened one pull request for the fix in 1.3.0.
After the merge, a snapshot of the fixed lock closed the alert.
[GitHub advisory for shlex](https://github.com/advisories/GHSA-r7qv-8r2h-pg27)

## Next

- [Agents](agent-workflows.md)
- [Other tools](reference/tools.md)
