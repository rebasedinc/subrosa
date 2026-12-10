# subrosa

subrosa builds and manages Rust projects. Its command is `sr`. These guides are for Rust developers and their agents.

subrosa is experimental in 0.x. [Support and limits](reference/support.md) names what does not work yet.

## Start

- [Installation](install.md): install `sr`, update it, and remove it.
- [First steps](first-steps.md) shows how to build a Cargo project or create a package.
- [Try CI on a Cargo workspace](ci.md#try-ci-on-a-cargo-workspace) shows how to run `sr ci --locked` alongside your required Cargo job.
- [Replay the demo](replay-the-demo.md) with five Zed worktrees, uv test reuse, and three ripgrep CI shards.

Install the native `sr` executable from GitHub Releases. The installation guide covers signature checks, specific versions, and removal. [Installation](install.md)

```sh
curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh    # macOS and Linux
```

```powershell
irm https://github.com/rebasedinc/subrosa/releases/latest/download/install.ps1 | iex    # Windows x86_64
```

![Wall time for twelve workflows on four platforms](../../benchmarks/workflows.svg)

The December 10 suite measured twelve workflows on each of four hosts at `888d0934`.
On the Mac, one unchanged ripgrep build took 170.7 ms with Cargo and 13.5 ms with subrosa.
Compare elapsed time, CPU time, peak memory, and disk use in the full report.
[Current benchmarks and raw samples](../../benchmarks/README.md) · [Counter definitions](../../benches/README.md#workflow-cpu-and-memory)

For cold builds and test reuse, match your project compiler and both executable revisions. [Native benchmark corrections](../../benchmarks/raw/2026-12-10/additional/follow-up.md)

subrosa resolved 99.00% of 391,462 crates. The top 1,000 build comparison matched Cargo on 854 of 867 judged crates (98.50%). [Registry results](../../benchmarks/resolution/README.md) · [Build results](../../benchmarks/compatibility/README.md)

The Bun example compares a Cargo workspace before import and after export.
[Bun migration results](../../benchmarks/bun/README.md)

These examples come from the `semver` project of [First steps](first-steps.md). Each one shows the final line of its
output.

Import a Cargo project:

```console
$ sr import
Finished import in 2.78s · 2 manifests and 2 locks written · 4 unsupported, 8 at a boundary, 6 native facilities
```

Check it:

```console
$ sr check
check        passed   26.65s  3 units compiled
```

Test it with no change. The store gives the result of each of the 38 tests:

```console
$ sr test
test         passed    270ms  72 units reused · 38 tests passed (38 reused from this machine)
```

The terminal shows progress after a short wait. The verb uses a blue accent if the terminal advertises true color
and color is enabled. Use `NO_COLOR=1` or `--color never` for plain text styling.
On Windows, a console with virtual terminal processing disabled shows plain progress lines for slow commands.
`sr doc` can show `Publishing documentation` while it places the public tree or builds its final indexes.

Build a second worktree. The store of the machine gives each compile. The build script of `semver` runs again,
because its process gets the path of its worktree:

```console
$ sr build
build        passed     83ms  1 unit compiled · 2 units reused
```

Write the Cargo files again, for each tool that reads only Cargo files:

```console
$ sr export
Finished export · 2 files, 0 written
```

## Guides

- [Migrate from Cargo](migrate.md): move a Cargo project to subrosa, and read the import report.
- [Return to Cargo](export.md): write the Cargo files from the native files, and leave subrosa.
- [The native manifest](manifest.md): read and edit `subrosa.toml`.
- [Shorten async rebuilds](async-builds.md): move selected async methods into a private helper crate.
- [Parallel work](parallel-work.md): work in several worktrees and branches with one store.
- [Agents](agent-workflows.md): let an agent run `sr` and read its results.
- Enforce dependency policy and share signed release libraries with developers and CI runners. [CI](ci.md)
- [Container images](containers.md): build an image whose layer of dependencies stays after an edit of your code.
- [Editors](editors.md): connect rust-analyzer, and format on save.

## Reference

- [Cargo commands](reference/cargo-commands.md): the `sr` command for each Cargo command.
- [Commands](reference/commands.md): each command and option of `sr`.
- [Diagnostic codes](reference/codes.md): each code, its cause, and its fix.
- [Manifest keys](reference/manifest-keys.md): each key of `subrosa.toml`, and each legacy form with its removal date.
- [Configuration](reference/configuration.md): each key of the machine configuration, and its environment variable.
- [Environment variables](reference/environment.md): each variable that `sr` reads, and each variable that it sets.
- [Build facts](reference/build-facts.md): the file that `RUST_BUILD_FACTS` names, for build-time code.
- [Nested builds](reference/nested-builds.md): each tool that runs Cargo in a build, its state, and its recipe.
- [Other tools](reference/tools.md): each tool that a team runs beside `sr`, and how it works with subrosa.
- [Support and limits](reference/support.md): hosts, toolchains, versions, and the limits of v0.1.

## Help

- `sr help <command>` shows the help of a command.
- `sr explain <code>` explains a diagnostic code. A failed command prints this command with its code.
- `sr why rebuild <crate>` shows why each action of a crate ran in the last build. It needs a project with
  `subrosa.toml`.
- `sr report [code]` prints a problem report and the link that files it.

## Questions and reports

- Ask a question in [GitHub Discussions](https://github.com/rebasedinc/subrosa/discussions).
- Report a defect in [GitHub issues](https://github.com/rebasedinc/subrosa/issues). Include the version, the host, the
  command, and the diagnostic code.
- Report a vulnerability privately, as the [security policy](../../SECURITY.md) tells. Do not open a public issue.
