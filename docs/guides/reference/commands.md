# Command reference

subrosa writes this page from its surface table (`sr debug reference commands`).

## `sr`

```text
subrosa 0.1.0 — build and manage Rust projects

Usage: sr <command> [options]

Project
  init            Create a package in an existing directory
  new             Create a package in a new directory
  import          Write native manifests for a Cargo workspace
  export          Write the Cargo files of the project

Build
  build           Build the project
  check           Check the project
  run             Build a binary and run it
  tool            Run or install a project tool
  test            Build the tests and run them
  bench           Build the benches and run each one alone
  fuzz            Fuzz each fuzz crate
  doc             Document the project with rustdoc
  fmt             Format each crate of the project with rustfmt
  fix             Write each confirmed fix, then check again
  ci              Run each required check
  preinstantiate  Preview a helper that compiles selected async methods

Inspect
  query           Show the facts of the project
  why             Explain a plan or a build
  editor          Give an editor what a file needs
  cargo           Answer a Cargo command for a tool that runs Cargo

Dependencies
  lock            Resolve each domain and write its lock
  update          Take newer versions of locked packages
  add             Add dependencies to a manifest, then lock
  remove          Remove dependencies from a manifest, then lock
  fetch           Fetch each source and toolchain into the store
  vendor          Write locked sources into the vendor directory

Publish
  package         Write the archive of each package
  publish         Publish each package to its registry
  yank            Yank a version of a package

Help
  help            Show help for subrosa or a command
  explain         Explain a diagnostic code
  report          Print a report of a problem and the link to file it

Setup
  self            Manage the installed sr executable
  skill           Manage the bundled migration skill
  completions     Print a shell completion script
  clean           Remove the build state of this workspace
  store           Manage the store of this machine

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Run `sr help <command>` for details. Everything is experimental in 0.x.
```

## `sr init`

```text
sr init — Create a package in an existing directory

Existing source files stay.

Usage: sr init [options] [path]

Arguments
  <path>  The package directory (the current directory when none)

Options
      --lib              Create a library, not a binary
      --name <name>      The package name (the directory name when none)
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr new`

```text
sr new — Create a package in a new directory

The package becomes a member of the workspace above it.

Usage: sr new [options] <path>

Arguments
  <path>  The new directory

Options
      --lib              Create a library, not a binary
      --name <name>      The package name (the directory name when none)
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr import`

```text
sr import — Write native manifests for a Cargo workspace

Usage: sr import [options]

Options
      --check            Build once in a private copy with the machine store
      --trial            Measure fetch, builds, reuse, and a leaf edit in a
                         private copy with an empty store
      --apply-fixes      Apply supported task commands and dependency schedules
                         without a terminal prompt
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr export`

```text
sr export — Write the Cargo files of the project

The native files of the project are the source.

Usage: sr export [options]

Options
      --check            Write no file, and fail when a Cargo file that git
                         tracks differs from its export
      --locked           Fail when a lock needs a change
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr build`

```text
sr build — Build the project

In a Cargo checkout with no `subrosa.toml`, the command is a trial. It reads the
Cargo files as `sr import` does. It writes its outputs below its own output
directory. Build scripts and tests can write other files. With `--locked`,
`Cargo.lock` must exist and must not change, as with Cargo.

Usage: sr build [options]

Options
  -p, --package <name>           Select this package (when none: the member of
                                 this directory, else the default members)
      --workspace                Select each member, and ignore `--package`
      --kind <kind>              Select this kind of root crate (lib and bin
                                 when none). `sr build` builds lib in each of
                                 its kinds
      --target <target>          The target (the host when none)
      --profile <name>           The profile (dev when none)
  -r, --release                  Use the release profile, as `--profile release`
  -F, --features <list>          Enable these features of the root packages,
                                 separated by commas
      --all-features             Enable each feature of the root packages
      --no-default-features      Disable the default features of the root
                                 packages
      --isolated                 Give third-party packages only the features
                                 that this request enables
      --plan                     Print the plan and run nothing
      --explain                  With `--plan`, show the cause of each feature,
                                 and the needs, key, and environment of each
                                 action
      --fail-fast                Start no action after the first failure
      --locked                   Fail when a lock needs a change
      --since <revision>         Run only the work that the changes since this
                                 revision can affect (`<revision>...` for the
                                 merge base)
      --sanitize <kind>          Build each unit of the target with this
                                 sanitizer, on the nightly toolchain
      --deps                     Build only the third-party units, from the
                                 manifests and the lock
      --message-format <format>  Emit Cargo compiler messages for external tools
  -h, --help                     Show help
  -V, --version                  Show version
      --format <format>          human or json
      --color <when>             auto, always, or never
      --set <key=value>          Override a configuration key for this run
      --offline                  Use no network, and name what the store lacks
  -j, --jobs <n>                 Run at most this many actions and tool threads
                                 at once (the machine key `jobs`)
      --trace <file>             Write a Chrome trace of the command to this
                                 file

Everything is experimental in 0.x.
```

## `sr check`

```text
sr check — Check the project

In a Cargo checkout with no `subrosa.toml`, the command is a trial. It reads the
Cargo files as `sr import` does. It writes its outputs below its own output
directory. Build scripts and tests can write other files. With `--locked`,
`Cargo.lock` must exist and must not change, as with Cargo.

Usage: sr check [options]

Options
  -p, --package <name>       Select this package (when none: the member of this
                             directory, else the default members)
      --workspace            Select each member, and ignore `--package`
      --kind <kind>          Select this kind of root crate (lib and bin when
                             none). `sr build` builds lib in each of its kinds
      --target <target>      The target (the host when none)
      --profile <name>       The profile (dev when none)
  -r, --release              Use the release profile, as `--profile release`
  -F, --features <list>      Enable these features of the root packages,
                             separated by commas
      --all-features         Enable each feature of the root packages
      --no-default-features  Disable the default features of the root packages
      --isolated             Give third-party packages only the features that
                             this request enables
      --plan                 Print the plan and run nothing
      --explain              With `--plan`, show the cause of each feature, and
                             the needs, key, and environment of each action
      --fail-fast            Start no action after the first failure
      --locked               Fail when a lock needs a change
      --since <revision>     Run only the work that the changes since this
                             revision can affect (`<revision>...` for the merge
                             base)
      --sanitize <kind>      Build each unit of the target with this sanitizer,
                             on the nightly toolchain
      --all-contexts         Check each feature context that the feature policy
                             of a root package declares
      --msrv                 Check each feature context of each root package
                             that states `rust-version`, with that exact rustc
      --edits <file>         Check a candidate: the project with the edit set of
                             this JSON Lines file (`-` for standard input)
      --accept               Write the edit set into the project when the
                             candidate passes
  -h, --help                 Show help
  -V, --version              Show version
      --format <format>      human or json
      --color <when>         auto, always, or never
      --set <key=value>      Override a configuration key for this run
      --offline              Use no network, and name what the store lacks
  -j, --jobs <n>             Run at most this many actions and tool threads at
                             once (the machine key `jobs`)
      --trace <file>         Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr run`

```text
sr run — Build a binary and run it

In a Cargo checkout with no `subrosa.toml`, the command is a trial. It reads the
Cargo files as `sr import` does. It writes its outputs below its own output
directory. Build scripts and tests can write other files. With `--locked`,
`Cargo.lock` must exist and must not change, as with Cargo.

Usage: sr run [options] [-- <args>...]

Arguments
  <args>  The arguments of the program, after `--`

Options
  -p, --package <name>       Select this package (when none: the member of this
                             directory, else the default members)
      --target <target>      The target (the host when none)
      --profile <name>       The profile (dev when none)
  -r, --release              Use the release profile, as `--profile release`
  -F, --features <list>      Enable these features of the root packages,
                             separated by commas
      --all-features         Enable each feature of the root packages
      --no-default-features  Disable the default features of the root packages
      --isolated             Give third-party packages only the features that
                             this request enables
      --fail-fast            Start no action after the first failure
      --locked               Fail when a lock needs a change
      --bin <name>           The binary to run
      --example <name>       The example to run
      --sanitize <kind>      Build each unit of the target with this sanitizer,
                             on the nightly toolchain
  -h, --help                 Show help
  -V, --version              Show version
      --format <format>      human or json
      --color <when>         auto, always, or never
      --set <key=value>      Override a configuration key for this run
      --offline              Use no network, and name what the store lacks
  -j, --jobs <n>             Run at most this many actions and tool threads at
                             once (the machine key `jobs`)
      --trace <file>         Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr tool`

```text
sr tool — Run or install a project tool

Each tool builds for the host with its own locked dependencies.

Usage: sr tool <command> [options]

Commands
  run      Run a project tool
  install  Link verified project tools into the store's bin directory

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Run `sr tool <command> --help` for details.
```

## `sr tool run`

```text
sr tool run — Run a project tool

Usage: sr tool run [options] <package> [-- <args>...]

Arguments
  <package>  The tool package, optionally followed by @ and an exact version
  <args>     Arguments to pass after `--`

Options
      --locked           Fail when a lock needs a change
      --bin <name>       The binary to run
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr tool install`

```text
sr tool install — Link verified project tools into the store's bin directory

With no package, install all declared tools.

Usage: sr tool install [options] [package]

Arguments
  <package>  The tool package, optionally followed by @ and an exact version

Options
      --locked           Fail when a lock needs a change
      --bin <name>       The binary to run
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr test`

```text
sr test — Build the tests and run them

In a Cargo checkout with no `subrosa.toml`, the command is a trial. It reads the
Cargo files as `sr import` does. It writes its outputs below its own output
directory. Build scripts and tests can write other files. With `--locked`,
`Cargo.lock` must exist and must not change, as with Cargo.

Usage: sr test [options] [selector]... [-- <args>...]

Arguments
  <selector>  Terms that select the tests, such as `crate:main`, `kind:doctest`,
              `!test:slow*`, or a part of a name
  <args>      The arguments of each test harness, after `--`

Options
  -p, --package <name>       Select this package (when none: the member of this
                             directory, else the default members)
      --workspace            Select each member, and ignore `--package`
      --target <target>      The target (the host when none)
      --profile <name>       The profile (test when none)
  -r, --release              Use the release profile, as `--profile release`
  -F, --features <list>      Enable these features of the root packages,
                             separated by commas
      --all-features         Enable each feature of the root packages
      --no-default-features  Disable the default features of the root packages
      --isolated             Give third-party packages only the features that
                             this request enables
      --fail-fast            Start no action after the first failure
      --locked               Fail when a lock needs a change
      --no-capture           Give each libtest harness `--nocapture`, and print
                             the output of each run, also when it passed
      --no-run               Build each selected test binary, and run no test
      --since <revision>     Run only the work that the changes since this
                             revision can affect (`<revision>...` for the merge
                             base)
      --junit <file>         Write a JUnit report of each run to this file, also
                             when a run failed
      --failed               Run only the tests that failed last time or have no
                             recorded outcome
      --seed <seed>          Seed the entropy of each test with this value of 1
                             to 16 hex digits
      --verify-reuse         Run each test whose recorded pass would stand for
                             its run, and compare the two outcomes
      --edits <file>         Check a candidate: the project with the edit set of
                             this JSON Lines file (`-` for standard input)
      --accept               Write the edit set into the project when the
                             candidate passes
      --bless                Write each expected file of a compile-fail case
                             that is missing or differs, and pass its case
      --plan                 Print the items of the tests and their shards, and
                             run nothing
      --shards <count>       Give the plan at most this many shards (1 by
                             default)
      --weights <record>     Weigh each item of the plan by its work in this
                             shard record of an earlier run
      --partition <k/n>      Run shard k of n of the plan of `--plan-file`. A
                             shard past the plan is empty
      --plan-file <file>     The JSON output of `sr test --plan` that
                             `--partition` runs
      --record <file>        Also write the shard record of `--partition` to
                             this file
      --coverage <format>    Run the tests with the coverage profile, then write
                             this coverage report below target/
      --sanitize <kind>      Build each unit of the target with this sanitizer,
                             on the nightly toolchain
      --bundle <file>        Build the tests, then write their plan and each
                             file that they need to this file, and run nothing
      --run-bundle <file>    Run the tests of this bundle with no compile: the
                             shard of `--partition`, else each test
  -h, --help                 Show help
  -V, --version              Show version
      --format <format>      human or json
      --color <when>         auto, always, or never
      --set <key=value>      Override a configuration key for this run
      --offline              Use no network, and name what the store lacks
  -j, --jobs <n>             Run at most this many actions and tool threads at
                             once (the machine key `jobs`)
      --trace <file>         Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr bench`

```text
sr bench — Build the benches and run each one alone

Usage: sr bench [options] [-- <args>...]

Arguments
  <args>  The arguments of each bench, after `--`

Options
  -p, --package <name>       Select this package (when none: the member of this
                             directory, else the default members)
      --workspace            Select each member, and ignore `--package`
      --target <target>      The target (the host when none)
      --profile <name>       The profile (bench when none)
  -r, --release              Use the release profile, as `--profile release`
  -F, --features <list>      Enable these features of the root packages,
                             separated by commas
      --all-features         Enable each feature of the root packages
      --no-default-features  Disable the default features of the root packages
      --isolated             Give third-party packages only the features that
                             this request enables
      --fail-fast            Start no action after the first failure
      --locked               Fail when a lock needs a change
      --sanitize <kind>      Build each unit of the target with this sanitizer,
                             on the nightly toolchain
  -h, --help                 Show help
  -V, --version              Show version
      --format <format>      human or json
      --color <when>         auto, always, or never
      --set <key=value>      Override a configuration key for this run
      --offline              Use no network, and name what the store lacks
  -j, --jobs <n>             Run at most this many actions and tool threads at
                             once (the machine key `jobs`)
      --trace <file>         Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr fuzz`

```text
sr fuzz — Fuzz each fuzz crate

The build uses the coverage of libFuzzer and a sanitizer. A run fuzzes each
crate, runs one input, or minimizes each corpus.

Usage: sr fuzz [options] [crate]...

Arguments
  <crate>  A fuzz crate to fuzz (each fuzz crate of the root packages when
           none), or the one fuzz crate of `--input`

Options
  -p, --package <name>       Select this package (when none: the member of this
                             directory, else the default members)
      --target <target>      The target (the host when none)
      --profile <name>       The profile (fuzz when none)
  -F, --features <list>      Enable these features of the root packages,
                             separated by commas
      --all-features         Enable each feature of the root packages
      --no-default-features  Disable the default features of the root packages
      --fail-fast            Start no action after the first failure
      --locked               Fail when a lock needs a change
      --sanitize <kind>      The sanitizer of each unit of the target (address
                             when none)
      --runs <count>         Run each campaign for this many inputs, from an
                             empty scratch corpus, with the seed 1 when none
      --seconds <count>      Run each campaign for this many seconds, from the
                             scratch corpus of the last one
      --seed <seed>          The seed of libFuzzer for each campaign
      --input <file>         Run the fuzz crate once on this file, in place of a
                             campaign, and print its output
      --minimize             Write the smallest corpus of equal coverage into
                             the corpus of each fuzz crate, in place of a
                             campaign
      --no-capture           Print the kept output of each campaign, also when
                             it passed: the head and the tail of each stream
  -h, --help                 Show help
  -V, --version              Show version
      --format <format>      human or json
      --color <when>         auto, always, or never
      --set <key=value>      Override a configuration key for this run
      --offline              Use no network, and name what the store lacks
  -j, --jobs <n>             Run at most this many actions and tool threads at
                             once (the machine key `jobs`)
      --trace <file>         Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr doc`

```text
sr doc — Document the project with rustdoc

In a Cargo checkout with no `subrosa.toml`, the command is a trial. It reads the
Cargo files as `sr import` does. It writes its outputs below its own output
directory. Build scripts and tests can write other files. With `--locked`,
`Cargo.lock` must exist and must not change, as with Cargo.

Usage: sr doc [options]

Options
  -p, --package <name>          Select this package (when none: the member of
                                this directory, else the default members)
      --workspace               Select each member, and ignore `--package`
      --target <target>         The target (the host when none)
      --profile <name>          The profile (dev when none)
  -r, --release                 Use the release profile, as `--profile release`
  -F, --features <list>         Enable these features of the root packages,
                                separated by commas
      --all-features            Enable each feature of the root packages
      --no-default-features     Disable the default features of the root
                                packages
      --isolated                Give third-party packages only the features that
                                this request enables
      --plan                    Print the plan and run nothing
      --explain                 With `--plan`, show the cause of each feature,
                                and the needs, key, and environment of each
                                action
      --fail-fast               Start no action after the first failure
      --locked                  Fail when a lock needs a change
      --no-deps                 Document the root crates only, not the libraries
                                that they link
      --document-private-items  Document the private items of each root crate
      --open                    Open the page of the first root crate after a
                                success
  -h, --help                    Show help
  -V, --version                 Show version
      --format <format>         human or json
      --color <when>            auto, always, or never
      --set <key=value>         Override a configuration key for this run
      --offline                 Use no network, and name what the store lacks
  -j, --jobs <n>                Run at most this many actions and tool threads
                                at once (the machine key `jobs`)
      --trace <file>            Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr fmt`

```text
sr fmt — Format each crate of the project with rustfmt

Usage: sr fmt [options]

Options
      --check            Change no file, and fail when a crate needs formatting
      --stdin <path>     Print standard input as `sr fmt` formats the file or
                         directory `path`. For
                         `rust-analyzer.rustfmt.overrideCommand`, give `.`
      --workspace        Each crate of the project (the default)
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr fix`

```text
sr fix — Write each confirmed fix, then check again

Every required context must confirm a fix. The command then checks each context
again.

Usage: sr fix [options]

Options
  -p, --package <name>   Select this package (each member when none)
      --workspace        Select each member, and ignore `--package`
      --target <target>  The target (the host when none)
      --profile <name>   The profile (dev when none)
  -r, --release          Use the release profile, as `--profile release`
      --baseline         Allow each unused dependency in the root manifest, and
                         write no other fix
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr ci`

```text
sr ci — Run each required check

In a Cargo workspace, `sr ci` runs check and test for every member. Native
projects take the checks from `[policy] required`.

Usage: sr ci [command] [options]

Commands
  verify  Check that shard records cover a plan

Options
      --locked            Fail when a lock needs a change
      --plan              Print the items of the required checks and their
                          shards, and run nothing
      --shards <count>    Give the plan at most this many shards (1 by default)
      --weights <record>  Weigh each item of the plan by its work in this shard
                          record of an earlier run
      --partition <k/n>   Run shard k of n of the plan of `--plan-file`. A shard
                          past the plan is empty
      --plan-file <file>  The JSON output of `sr ci --plan` that `--partition`
                          runs
      --record <file>     Also write the shard record of `--partition` to this
                          file
      --verify-reuse      Run each test whose recorded pass would stand for its
                          run, and compare the two outcomes
      --since <revision>  Run only the work that the changes since this revision
                          can affect (`<revision>...` for the merge base)
  -h, --help              Show help
  -V, --version           Show version
      --format <format>   human or json
      --color <when>      auto, always, or never
      --set <key=value>   Override a configuration key for this run
      --offline           Use no network, and name what the store lacks
  -j, --jobs <n>          Run at most this many actions and tool threads at once
                          (the machine key `jobs`)
      --trace <file>      Write a Chrome trace of the command to this file

Run `sr ci <command> --help` for details.
```

## `sr ci verify`

```text
sr ci verify — Check that shard records cover a plan

The records must cover each assignment of the plan.

Usage: sr ci verify [options] <plan> [record]...

Arguments
  <plan>    The JSON output of `sr ci --plan`, or a bundle of `sr test --bundle`
  <record>  The JSON output of `sr ci --partition` for a shard of the plan

Options
      --base <record>    Compare with this shard record of the base commit, and
                         name each failure that it has too
      --native           Require that each shard of a bundle ran on a host of
                         its target
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr preinstantiate`

```text
sr preinstantiate — Preview a helper that compiles selected async methods

The helper is private. The JSON output gives the edit set for `sr test --edits`.

Usage: sr preinstantiate [options] <crate-root> <method>...

Arguments
  <crate-root>  The consuming library or binary source file
  <method>      A direct dependency method as dependency::Type::method/N (count
                self among the arguments)

Options
      --output <file>    Save the exact edit set to a new file for `sr test
                         --edits`
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr self`

```text
sr self — Manage the installed sr executable

Usage: sr self <command> [options]

Commands
  update    Install a verified release
  rollback  Restore the previous release

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Run `sr self <command> --help` for details.
```

## `sr self update`

```text
sr self update — Install a verified release

Run `sr self rollback` to restore the previous executable.

Usage: sr self update [options] [version]

Arguments
  <version>  Version of the release. The default is the latest release

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr self rollback`

```text
sr self rollback — Restore the previous release

Usage: sr self rollback [options]

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr query`

```text
sr query — Show the facts of the project

Usage: sr query [command] [options]

Commands
  evidence    Show known compiler facts and missing work
  invariants  Check the invariants of each package
  config      Show the effective configuration
  toolchain   Show the selected Rust toolchain
  inventory   Print the packages of the locks
  timings     Show the timings of the last build

Options
  -p, --package <name>   Only this package
      --crate <name>     Only crates with this name
      --field <field>    Only this field of each package
      --target <target>  Only dependencies that can apply on this target
      --view <view>      Declared facts, resolved locks, required feature
                         contexts, or the files of `sr build --deps`
      --out <dir>        The directory that `--view skeleton` writes its files
                         to
      --explain          Show what was recomputed and read, and why
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Run `sr query <command> --help` for details.
```

## `sr query evidence`

```text
sr query evidence — Show known compiler facts and missing work

The command compiles nothing.

Usage: sr query evidence [options]

Options
  -p, --package <name>       Select this package (each member when none)
      --workspace            Select each member, and ignore `--package`
      --kind <kind>          Select this kind of root crate (lib and bin when
                             none). `sr build` builds lib in each of its kinds
      --target <target>      The target (the host when none)
      --profile <name>       The profile (dev when none)
  -r, --release              Use the release profile, as `--profile release`
  -F, --features <list>      Enable these features of the root packages,
                             separated by commas
      --all-features         Enable each feature of the root packages
      --no-default-features  Disable the default features of the root packages
      --isolated             Give third-party packages only the features that
                             this request enables
      --mode <mode>          The producer mode (check when none)
      --fact <kind>          A requested fact kind (native-output facts when
                             none)
  -h, --help                 Show help
  -V, --version              Show version
      --format <format>      human or json
      --color <when>         auto, always, or never
      --set <key=value>      Override a configuration key for this run
      --offline              Use no network, and name what the store lacks
  -j, --jobs <n>             Run at most this many actions and tool threads at
                             once (the machine key `jobs`)
      --trace <file>         Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr query invariants`

```text
sr query invariants — Check the invariants of each package

The command reads the retained facts and compiles nothing.

Usage: sr query invariants [options]

Options
  -p, --package <name>   Select this package (each member when none)
      --workspace        Select each member, and ignore `--package`
      --target <target>  The target (the host when none)
      --profile <name>   The profile (dev when none)
  -r, --release          Use the release profile, as `--profile release`
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr query config`

```text
sr query config — Show the effective configuration

Usage: sr query config [options]

Options
      --explain          Show where each value comes from
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr query toolchain`

```text
sr query toolchain — Show the selected Rust toolchain

Usage: sr query toolchain [options]

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr query inventory`

```text
sr query inventory — Print the packages of the locks

The output is one document that dependency tools read.

Usage: sr query inventory [options] <format>

Arguments
  <format>  The document to print: github, cyclonedx, spdx

Options
      --locked           Fail when a lock needs a change
      --lock <file>      Print the packages of this lock alone, such as
                         subrosa.lock
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr query timings`

```text
sr query timings — Show the timings of the last build

Usage: sr query timings [options]

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr why`

```text
sr why — Explain a plan or a build

The answer tells why a plan has something, or why a build ran it.

Usage: sr why <command> [options]

Commands
  feature  Show why each unit has a feature
  lock     Show what a resolve would change, and why
  package  Show why the lock has a package
  rebuild  Show why the last build ran a crate

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Run `sr why <command> --help` for details.
```

## `sr why feature`

```text
sr why feature — Show why each unit has a feature

Usage: sr why feature [options] <feature>

Arguments
  <feature>  A feature, as `package/feature` or `feature`

Options
  -p, --package <name>       Select this package (when none: the member of this
                             directory, else the default members)
      --workspace            Select each member, and ignore `--package`
      --kind <kind>          Select this kind of root crate (lib and bin when
                             none). `sr build` builds lib in each of its kinds
      --target <target>      The target (the host when none)
      --profile <name>       The profile (dev when none)
  -r, --release              Use the release profile, as `--profile release`
  -F, --features <list>      Enable these features of the root packages,
                             separated by commas
      --all-features         Enable each feature of the root packages
      --no-default-features  Disable the default features of the root packages
      --isolated             Give third-party packages only the features that
                             this request enables
  -h, --help                 Show help
  -V, --version              Show version
      --format <format>      human or json
      --color <when>         auto, always, or never
      --set <key=value>      Override a configuration key for this run
      --offline              Use no network, and name what the store lacks
  -j, --jobs <n>             Run at most this many actions and tool threads at
                             once (the machine key `jobs`)
      --trace <file>         Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr why lock`

```text
sr why lock — Show what a resolve would change, and why

Usage: sr why lock [options]

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr why package`

```text
sr why package — Show why the lock has a package

The answer also tells why the package has its version.

Usage: sr why package [options] <name>

Arguments
  <name>  A package of a lock

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr why rebuild`

```text
sr why rebuild — Show why the last build ran a crate

The answer gives the cause of each action of the crate.

Usage: sr why rebuild [options] <crate>

Arguments
  <crate>  A crate of the last build

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr editor`

```text
sr editor — Give an editor what a file needs

Usage: sr editor <command> [options]

Commands
  project  Print the rust-analyzer project of a file
  check    Check the packages of a file

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Run `sr editor <command> --help` for details.
```

## `sr editor project`

```text
sr editor project — Print the rust-analyzer project of a file

The project file holds the packages of the file.

Usage: sr editor project [options] [path]

Arguments
  <path>  A file or directory of the project, or the argument of rust-analyzer
          (the current directory when none)

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr editor check`

```text
sr editor check — Check the packages of a file

The command prints each rustc diagnostic once. A JSON request with path and
version reads the unsaved buffer from standard input.

Usage: sr editor check [options] [path]

Arguments
  <path>  A file or directory of the project, or the argument of rust-analyzer
          (the current directory when none)

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr lock`

```text
sr lock — Resolve each domain and write its lock

A lock that records the current inputs stays as it is.

Usage: sr lock [options]

Options
      --locked           Fail when a lock needs a change
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr update`

```text
sr update — Take newer versions of locked packages

Named packages update together. With no name, all packages update.

Usage: sr update [options] [package]...

Arguments
  <package>  The packages whose versions can move

Options
      --list                        List locked packages and their RustSec
                                    advisories as JSON
      --advisory <id>               Take the smallest permitted fix for this
                                    RustSec advisory
      --precise <version|revision>  Take this version of the package, or this
                                    revision of its git source
  -h, --help                        Show help
  -V, --version                     Show version
      --format <format>             human or json
      --color <when>                auto, always, or never
      --set <key=value>             Override a configuration key for this run
      --offline                     Use no network, and name what the store
                                    lacks
  -j, --jobs <n>                    Run at most this many actions and tool
                                    threads at once (the machine key `jobs`)
      --trace <file>                Write a Chrome trace of the command to this
                                    file

Everything is experimental in 0.x.
```

## `sr add`

```text
sr add — Add dependencies to a manifest, then lock

The edit keeps each other byte of the manifest.

Usage: sr add [options] <dep>...

Arguments
  <dep>  A dependency: `name`, or `name@requirement`

Options
  -p, --package <name>       The package to edit (the member of this directory
                             when none)
      --test                 Edit `[test-deps]`, not `[deps]`
      --build                Edit `[build-deps]`, not `[deps]`
      --when <condition>     Edit the entry of this `cfg(…)` condition (the
                             entry of each target when none)
  -F, --features <list>      Enable these features of the dependency, separated
                             by commas
      --no-default-features  Disable the default features of the dependency
      --optional             Make the dependency optional, for a `dep:` feature
      --registry <name>      The registry of the dependency (crates-io when
                             none)
      --path <dir>           The directory of the dependency, relative to the
                             manifest
      --git <url>            The git repository of the dependency, with `--rev`,
                             `--tag`, or `--branch`
      --rev <commit>         The commit of `--git`
      --tag <tag>            The tag of `--git`
      --branch <branch>      The branch of `--git`
  -h, --help                 Show help
  -V, --version              Show version
      --format <format>      human or json
      --color <when>         auto, always, or never
      --set <key=value>      Override a configuration key for this run
      --offline              Use no network, and name what the store lacks
  -j, --jobs <n>             Run at most this many actions and tool threads at
                             once (the machine key `jobs`)
      --trace <file>         Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr remove`

```text
sr remove — Remove dependencies from a manifest, then lock

The command also removes the feature entries that name them.

Usage: sr remove [options] <dep>...

Arguments
  <dep>  The name of a dependency

Options
  -p, --package <name>    The package to edit (the member of this directory when
                          none)
      --test              Edit `[test-deps]`, not `[deps]`
      --build             Edit `[build-deps]`, not `[deps]`
      --when <condition>  Edit the entry of this `cfg(…)` condition (the entry
                          of each target when none)
  -h, --help              Show help
  -V, --version           Show version
      --format <format>   human or json
      --color <when>      auto, always, or never
      --set <key=value>   Override a configuration key for this run
      --offline           Use no network, and name what the store lacks
  -j, --jobs <n>          Run at most this many actions and tool threads at once
                          (the machine key `jobs`)
      --trace <file>      Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr fetch`

```text
sr fetch — Fetch each source and toolchain into the store

The store then holds what a build can need, so the project builds offline.

Usage: sr fetch [options]

Options
      --locked           Fail when a lock needs a change
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr vendor`

```text
sr vendor — Write locked sources into the vendor directory

Each build then reads that directory.

Usage: sr vendor [options]

Options
      --locked           Fail when a lock needs a change
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr package`

```text
sr package — Write the archive of each package

Each archive is for the registry of its package. It holds the files that the
crates and the build of the package read. With `include`, it holds the selected
files and the declared readme and license file.

Usage: sr package [options]

Options
  -p, --package <name>   A package to archive (the member of this directory,
                         else each member with `publish`)
      --registry <name>  The registry to use when `publish` names more than one
      --list             Print the files of each archive, and write no archive
      --no-verify        Do not build each archive as a consumer gets it
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr publish`

```text
sr publish — Publish each package to its registry

The command packages each package and sends each archive once. Then it waits for
the index of the registry.

Usage: sr publish [options]

Options
  -p, --package <name>   A package to publish (the member of this directory,
                         else each member with `publish`)
      --registry <name>  The registry to use when `publish` names more than one
      --token <token>    Use this registry token, not its variable or credential
                         provider
      --no-verify        Do not build each archive as a consumer gets it
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr yank`

```text
sr yank — Yank a version of a package

`--undo` takes the yank back. The command waits for the index of the registry.

Usage: sr yank [options] <name@version>

Arguments
  <name@version>  The version to yank

Options
      --undo             Take the yank of the version back
      --registry <name>  The registry to use when `publish` names more than one
      --token <token>    Use this registry token, not its variable or credential
                         provider
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr help`

```text
sr help — Show help for subrosa or a command

Usage: sr help [options] [command]...

Arguments
  <command>  The command to describe

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr explain`

```text
sr explain — Explain a diagnostic code

Usage: sr explain [options] <code>

Arguments
  <code>  A diagnostic code, such as SR0002

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr report`

```text
sr report — Print a report of a problem and the link to file it

The report holds the version and the revision of `sr`, the target, the OS and
its version, the CPUs, the memory and its limit, the glibc version, the state of
the write rule, the code that you give, and the source location of a panic of
`sr`. It holds no path, argument, name, or value of your project or environment.
Nothing leaves the machine until you open the link, which fills in the problem
form of subrosa on GitHub.

Usage: sr report [options] [code]

Arguments
  <code>  The diagnostic code of the problem, such as SR9001

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr skill`

```text
sr skill — Manage the bundled migration skill

Usage: sr skill <command> [options]

Commands
  install  Install the migration skill in this project

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Run `sr skill <command> --help` for details.
```

## `sr skill install`

```text
sr skill install — Install the migration skill in this project

Install the bundled skill and register it in each existing root AGENTS.md and
CLAUDE.md. When both are absent, create AGENTS.md for the shared install or
CLAUDE.md for Claude Code. Run in a Git checkout or the intended project
directory. Existing skill files must match the bundle.

Usage: sr skill install [options]

Options
      --agent <agent>    Use .agents/skills for codex (default) or
                         .claude/skills for claude-code
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr completions`

```text
sr completions — Print a shell completion script

Usage: sr completions [options] <shell>

Arguments
  <shell>  The shell to complete for: bash, zsh, fish, powershell

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr clean`

```text
sr clean — Remove the build state of this workspace

The command removes the state, the incremental slots, and `target/`. In a Cargo
checkout with no `subrosa.toml`, it removes the output directory of the trial,
and `target/` of Cargo stays. It keeps each output that the store shares.

Usage: sr clean [options]

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr store`

```text
sr store — Manage the store of this machine

Usage: sr store <command> [options]

Commands
  gc       Remove what no workspace holds
  stats    Count the bytes of each store class
  publish  Publish signed team builds
  verify   Verify each record, tree, and file

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Run `sr store <command> --help` for details.
```

## `sr store gc`

```text
sr store gc — Remove what no workspace holds

The command then removes the oldest items until the store is in its budget.

Usage: sr store gc [options]

Options
      --ci               Keep outputs and records, and remove blobs and sources
                         by age and budget, because CI fetches them again
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr store stats`

```text
sr store stats — Count the bytes of each store class

The classes are logical, physical, pinned, and reclaimable.

Usage: sr store stats [options]

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr store publish`

```text
sr store publish — Publish signed team builds

Run this command in a separate signing job. The remote-stage setting names its
handoff directory.

Usage: sr store publish [options]

Options
      --verifier <namespace>  Print the public verifier for the signing seed and
                              namespace
  -h, --help                  Show help
  -V, --version               Show version
      --format <format>       human or json
      --color <when>          auto, always, or never
      --set <key=value>       Override a configuration key for this run
      --offline               Use no network, and name what the store lacks
  -j, --jobs <n>              Run at most this many actions and tool threads at
                              once (the machine key `jobs`)
      --trace <file>          Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr store verify`

```text
sr store verify — Verify each record, tree, and file

The command stops at the first one that does not verify.

Usage: sr store verify [options]

Options
  -h, --help             Show help
  -V, --version          Show version
      --format <format>  human or json
      --color <when>     auto, always, or never
      --set <key=value>  Override a configuration key for this run
      --offline          Use no network, and name what the store lacks
  -j, --jobs <n>         Run at most this many actions and tool threads at once
                         (the machine key `jobs`)
      --trace <file>     Write a Chrome trace of the command to this file

Everything is experimental in 0.x.
```

## `sr cargo`

```text
sr cargo — Answer a Cargo command for a tool that runs Cargo

The words after `cargo` are a Cargo command line. A tool that runs `$CARGO` gets
the same answers when `CARGO` names `sr`. subrosa refuses each command and each
option of Cargo that it does not answer.

Usage: sr cargo <command> [options]

Commands
  metadata        Print the project as Cargo metadata of format version 1
  locate-project  Print the path of the `Cargo.toml` of the project
  version         Print the Cargo version of the selected toolchain
  build           Build as `sr build`, with the JSON messages of Cargo
  rustc           Build as `sr cargo build`, for tools that run `cargo rustc`

Options
  -h, --help          Show help
      --color <when>  auto, always, or never
      --offline       Use no network, and name what the store lacks

Run `sr cargo <command> --help` for details.
```

## `sr cargo metadata`

```text
sr cargo metadata — Print the project as Cargo metadata of format version 1

Usage: sr cargo metadata [options]

Options
      --format-version <version>  The format of the output: 1
      --no-deps                   Leave out the dependencies
  -F, --features <features>       Select these features
      --all-features              Select each feature
      --no-default-features       Leave out the default features
      --manifest-path <path>      The `Cargo.toml` of the project to answer for
      --locked                    Fail when a lock needs a change
      --frozen                    `--locked` and `--offline`
  -q, --quiet                     Accepted, with no effect
  -v, --verbose                   Accepted, with no effect
  -h, --help                      Show help
      --color <when>              auto, always, or never
      --offline                   Use no network, and name what the store lacks

Everything is experimental in 0.x.
```

## `sr cargo locate-project`

```text
sr cargo locate-project — Print the path of the `Cargo.toml` of the project

Usage: sr cargo locate-project [options]

Options
      --workspace                Name the manifest of the workspace root
      --message-format <format>  The form of the output: json or plain
      --manifest-path <path>     The `Cargo.toml` of the project to answer for
      --locked                   Fail when a lock needs a change
      --frozen                   `--locked` and `--offline`
  -q, --quiet                    Accepted, with no effect
  -v, --verbose                  Accepted, with no effect
  -h, --help                     Show help
      --color <when>             auto, always, or never
      --offline                  Use no network, and name what the store lacks

Everything is experimental in 0.x.
```

## `sr cargo version`

```text
sr cargo version — Print the Cargo version of the selected toolchain

`sr cargo --version` and `sr cargo -V` print the same line.

Usage: sr cargo version [options]

Options
  -h, --help          Show help
      --color <when>  auto, always, or never
      --offline       Use no network, and name what the store lacks

Everything is experimental in 0.x.
```

## `sr cargo build`

```text
sr cargo build — Build as `sr build`, with the JSON messages of Cargo

With a JSON message format, the command prints the messages of `cargo build`.
Each other option is an option of `sr build`.

Usage: sr cargo build [options]

Options
      --message-format <format>  Print the build messages of Cargo in a JSON
                                 form
      --manifest-path <path>     The `Cargo.toml` of the project to answer for
      --lib                      Build the library
      --bins                     Build each binary
      --examples                 Build each example
      --bin <name>               Build this binary
      --example <name>           Build this example
      --frozen                   `--locked` and `--offline`
  -q, --quiet                    Accepted, with no effect
  -v, --verbose                  Accepted, with no effect
  -h, --help                     Show help
      --color <when>             auto, always, or never
      --offline                  Use no network, and name what the store lacks

Everything is experimental in 0.x.
```

## `sr cargo rustc`

```text
sr cargo rustc — Build as `sr cargo build`, for tools that run `cargo rustc`

The command takes no argument for rustc after `--`.

Usage: sr cargo rustc [options]

Options
      --message-format <format>  Print the build messages of Cargo in a JSON
                                 form
      --manifest-path <path>     The `Cargo.toml` of the project to answer for
      --lib                      Build the library
      --bins                     Build each binary
      --examples                 Build each example
      --bin <name>               Build this binary
      --example <name>           Build this example
      --frozen                   `--locked` and `--offline`
  -q, --quiet                    Accepted, with no effect
  -v, --verbose                  Accepted, with no effect
  -h, --help                     Show help
      --color <when>             auto, always, or never
      --offline                  Use no network, and name what the store lacks

Everything is experimental in 0.x.
```
