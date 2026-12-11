# Try it on a Cargo project

Run `sr` in the Cargo project that you have. It reads your Cargo files and changes none of them.

## Build and test

In the root of your Cargo workspace, run:

```sh
sr build
sr test
```

The first build of `semver` 1.0.28 on an Apple Silicon Mac, with an empty store:

```console
$ sr build
build        passed    2.41s  3 units compiled
Trial outputs in `target/.subrosa/semver-521788dd3998`. Run `sr import` to keep the project.
Import report: 3 unsupported above, 1 at a boundary, 6 native facilities. `sr import --check` gives each line.
```

subrosa keeps its outputs in `target/.subrosa/`. The first run can fetch crates. If rustup does not have the Rust
release of the project, subrosa downloads it. Without a committed `Cargo.lock`, the first run selects the dependency
versions and prints each one. Warnings such as `SR3002` name a Cargo setting that an import would change. They do not
stop the trial. Build scripts and tests run as they do under Cargo, so they can write files.

## See what was reused

Run the same commands again:

```console
$ sr build
build        passed     25ms  3 units reused
$ sr test
test         passed     82ms  71 units reused · 38 tests passed (38 reused from this machine)
```

Each status line counts the units that compiled and the units that subrosa reused. subrosa reuses a passed test while
the inputs that the test read stay the same. To run the reused tests again and compare the results, run
`sr test --verify-reuse`.

Other terminals and worktrees on this machine reuse the same results. [Parallel work](parallel-work.md) shows a second
worktree.

## What a trial can run

In a Cargo project with no `subrosa.toml`, these commands work: `sr check`, `sr build`, `sr test`, `sr run`, `sr doc`,
`sr clean`, and `sr ci` without shards. Other project commands stop with `SR1010` until you import:

```console
$ sr fmt
error[SR1010]: `/home/you/semver` is a Cargo project with no `subrosa.toml`
  = help: run `sr import` to write native manifests beside the Cargo files
```

Use Cargo for those commands.

## Stop, or keep subrosa

- To stop, run `sr clean`. It removes the trial outputs. The rest of `target/` stays.
- To keep subrosa, run `sr import --check`. It builds a private copy and writes nothing in your checkout. Then follow
  [Migrate from Cargo](migrate.md).
- To try subrosa in CI with a committed `Cargo.lock`, run `sr ci --locked` beside your Cargo job. [CI](ci.md)

## Next

- [Migrate from Cargo](migrate.md)
- [Parallel work](parallel-work.md)
- [Run subrosa from an agent](agent-workflows.md)
