# Try Subrosa on a Cargo project

Build your project twice to see which compiler work Subrosa can reuse.

[Install `sr`](install.md), then open a checkout with a `Cargo.toml` and no `subrosa.toml`.
Use a project whose build scripts and tests you normally run. They can write files or start other programs.

## Build twice

1. Build from the workspace root.

   ```sh
   sr build
   ```

   Subrosa reads the Cargo manifests and the lockfile, if present.
   The first build can fetch missing crates or a Rust toolchain.
   The summary names the trial output directory under `target/.subrosa/`. Your Cargo files stay in place.

2. Build again without editing a file.

   ```sh
   sr build
   ```

   Compare the two build summaries. On an Apple Silicon Mac, these lines came from successive builds of `semver` 1.0.28.

   ```text
   build        passed    2.03s  3 units compiled
   build        passed      7ms  3 units reused
   ```

   Your counts depend on the project and the contents of the store. The summary counts build actions, including compilation and build scripts.

## Explain an edit

1. Edit a source file and run `sr build`.
2. Run `sr why rebuild <crate>` with the name of the crate you edited.
3. Run `sr query timings` to see which actions determined the build time.

A trial of a library named `demo` produced this record after an edit to `src/lib.rs`.

```console
$ sr --format json why rebuild demo
{"type":"rebuild","crate":"demo","action":0,"end":"ran","reason":"file","input":"src/lib.rs"}
```

A unit counted as `compiled` can still reuse work inside rustc. [Generated Rust sources](concepts/reuse.md#generated-rust-sources)
To compare edit times, apply the same new edit to each tool's warm checkout. A revert can restore a complete result from the store.

## Run the tests

1. Run your project's tests.

   ```sh
   sr test
   ```

2. Repeat the command. This summary comes from the same `semver` checkout.

   ```console
   $ sr test
   test         passed     55ms  71 units reused · 38 tests passed (38 reused from this machine)
   ```

   The first count describes build actions. The number in parentheses counts test cases that reused a previous pass.
   A test can run again even when its binary stays unchanged.

3. To rerun each reused pass and compare outcomes, run the verification command.

   ```console
   $ sr test --verify-reuse
   Verified 38 reused passes · 0 differed
   test         passed    455ms  71 units reused · 38 tests passed
   ```

   These excerpts omit import warnings and progress. Read the warnings for your project before you rely on a trial result.

## Use the example checkout

To reproduce the example, clone `semver`, select its revision, and run the steps above from that checkout.

```sh
git clone https://github.com/dtolnay/semver.git
git -C semver checkout --detach 7625c7aa3f0e8ba21e099d1765bcebcb72aa8816
cd semver
```

## Finish the trial

- Run `sr skill install` to register the migration skill in the repository. Ask your agent to assess or migrate the project. [Agent prompts](migrate.md#use-the-migration-skill)
- Run `sr clean` to remove this trial's workspace outputs. Cargo's other outputs and the machine store remain available.
- Run `sr import --check` to preview migration. It builds a private copy and reports settings that need review.
- With a committed `Cargo.lock`, try `sr ci --locked` alongside your Cargo job. [Evaluate CI](ci.md#try-ci-on-a-cargo-workspace)

## Next

- [Migrate from Cargo](migrate.md)
- [Build in another worktree](parallel-work.md)
- [Create a new package](new-project.md)
