# Parallel work

Work in several worktrees and branches with one store.

## One store for the machine

Worktrees and projects on the same machine can use one store. They reuse an output when Subrosa verifies its compiler, configuration, and inputs.
The machine key `store` names its directory ([Configuration](reference/configuration.md)).

Give a new machine access to signed release libraries from a protected CI branch.
An eligible build verifies the result before reuse. Further local hits send zero requests. [Set up the team store](ci.md#share-a-protected-branchs-builds)

`sr store stats` counts the bytes of the store, by class:

```console
$ sr store stats
class         logical   physical     pinned  reclaimable
outputs      19.4 MiB   19.6 MiB   19.6 MiB     24.0 KiB
sources       2.5 MiB    3.1 MiB    2.3 MiB    804.0 KiB
blobs             0 B        0 B        0 B          0 B
logs        151.7 KiB  192.0 KiB  192.0 KiB          0 B
incremental  72.5 KiB  112.0 KiB        0 B    112.0 KiB
staging       1.0 KiB   40.0 KiB        0 B     40.0 KiB
toolchains  457.9 MiB  463.1 MiB  463.1 MiB     12.0 KiB
abandoned         0 B        0 B        0 B          0 B
store  /private/tmp/sr-guides/store · 486.2 MiB of 231.5 GiB · working set 486.2 MiB · 230.9 GiB free
```

On APFS, the physical column counts shared blocks once. A file-by-file allocation total can count the same blocks for several clones.
Subrosa can compress private Rust libraries, metadata, and build-script executables before it publishes them.

## A second worktree

These steps use the `semver` project of [First steps](first-steps.md), after its first build.

1. Add a worktree.

   ```console
   $ git worktree add --quiet --detach ../semver-review HEAD
   ```

2. Enter it.

   ```console
   $ cd ../semver-review
   ```

3. Build it. This run reused both compiles. The build script ran again.

   ```console
   $ sr build
   build        passed     83ms  1 unit compiled · 2 units reused
   ```

Return to the original checkout before removing the worktree with `git worktree remove ../semver-review`.

## A branch switch

The store can retain outputs across branch switches. Each build checks whether its previous outputs still apply.

1. Build the branch `topic`, which changes `src/lib.rs`.

   ```console
   $ sr build
   build        passed    1.46s  1 unit compiled · 2 units reused
   ```

2. Switch to `main`.

   ```console
   $ git switch main
   Switched to branch 'main'
   ```

3. Build `main`.

   ```console
   $ sr build
   build        passed     17ms  3 units reused
   ```

4. Switch back to `topic`.

   ```console
   $ git switch topic
   Switched to branch 'topic'
   ```

5. Build `topic`.

   ```console
   $ sr build
   build        passed     15ms  3 units reused
   ```

## Several commands at once

Several agents can run `sr` commands in one worktree or across many worktrees. Their commands share CPU slots and a memory budget.
When a command waits for either resource, SR5029 names the cause.

`sr test` uses a CPU slot to check saved results. It requests memory for a test process only when it must list or run tests.
`sr test --verify-reuse` runs the tests again and can wait for that memory.
Each fresh case that runs in a separate process reserves memory for its process tree.
If an ungrouped case waits for machine memory, another ready case can finish in the same command.
This also works across test binaries at `-j1`. Explicit test groups keep their order and thread limits.
A nested `sr` command shares that reservation, even when its caller clears the jobserver environment.
Other commands can use the machine's CPU slots while the test holds memory.
SR5029 can therefore report a test with zero machine CPU slots and a memory reservation.

A command that writes the workspace, such as `sr import`, waits for the workspace lock (SR5048).

If the operating system reports a cleanup error, commands waiting for that process tree receive the error.
Subrosa holds its CPU slots until the operating system confirms that the tree has stopped.

On Windows, `sr import` and `sr fetch` release their store files before returning. You can then move a private store.
The shared admission service stays available for other commands.

On Linux, builds under the same delegated memory controller share one limit for their action processes.
The build processes keep memory outside that limit. An action can run again after memory pressure kills it.

The variable `SUBROSA_ADMISSION` gives a command another admission service
([Environment variables](reference/environment.md)).

## Limits

The build script of a workspace package runs once in each worktree, because its process gets the path of that worktree.
A compile that takes a path into the result of that run, as a `DEP_<links>_<key>` value, compiles again there.
So does a workspace package whose proc macro can read the worktree: a file, a variable, the whole environment, or its
own directory. A registry or git package gets no such path, so it builds once for all worktrees.

The first edit of a crate in a new worktree can need a full compile. A supported nightly toolchain can reuse unchanged compiler work from another worktree.
On Linux, the store keeps the original debug files for reused objects. A stable toolchain starts the first edit with an empty compiler cache.

In an idle native worktree, `sr clean` removes its build state and `target/`.
In a Cargo trial, it removes only the trial outputs.
When a build or test holds the target, cleanup leaves it in place and reports `SR5022`.
Use the updated executable for both commands when they use different stores.
Other worktrees keep their state, and the store keeps each shared output.

## Debug generated source

Local incremental builds use versioned filenames when a build script writes generated sources.
Subrosa gives rustc one path prefix across edits. Each generated source name includes its output directory.
The name can appear in `file!()`, diagnostics, and debug information. Each executable keeps access to its own generated files.

In LLDB, map the generated source prefix once per store. Replace `<store>` with the path from `sr store stats`.

```text
settings append target.source-map sr-generated "<store>/out"
```

If a test compares generated filenames, set `generated-paths = "canonical"` in the machine configuration. [Configuration](reference/configuration.md)
For one test run, use `sr --set generated-paths=canonical test`. A change of output directory can then discard the compiler session.
Release builds and builds with `CI=true` use canonical names. Crates with explicit path remapping keep their mapping.
Documentation builds and doctests also keep canonical names on toolchains whose rustdoc lacks stable source remapping.

## Next

- [Agents](agent-workflows.md)
- [CI](ci.md)
