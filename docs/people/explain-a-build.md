# Find out why a crate rebuilt

Identify the input that changed before you clean anything.

1. Run the build. The summary shows how many units Subrosa compiled or reused.

   ```sh
   sr build --workspace --locked
   ```

2. If a crate compiled, ask why in the same worktree. Replace `welcome` with the crate name.

   ```sh
   sr why rebuild welcome
   ```

   After an edit to the program, you might see this result.

   ```text
   welcome, action 1: ran, because the file `cli/src/main.rs` changed
   ```

3. Run `sr query timings` before the next build. Check the critical path and the slowest actions.
   Each action that ran or failed shows its number and the recorded reason when available.
   Match the number when two actions have the same crate name.

Both queries read the latest recorded build in this workspace.
A fully reused build can leave the earlier record in place. Another terminal can replace it.
For the result of a specific run, read that command's summary.

## Why did the query return `SR5007`?

Subrosa could not read a build log for this workspace.
Check the workspace and store. If the build stopped before it wrote the log, finish a build before you repeat the query.

## Check a build identifier

A build script can set a variable that rustc reads at compile time.
For example, a source edit in hd-lang changed the identifier `HD_BUILD_ID`.
The critical path showed this line.

```text
  hd_driver                 75ms waiting    9.25s running  5.16s alone after metadata  · action 72 ran, because the variable `HD_BUILD_ID` changed
```

For the final 5.16 seconds of that action, no other action in the build ran.
The percentage below `Slowest actions` estimates the share of process time after metadata. Use a compiler profile to separate the costs.

1. Find the variable name in your environment, the manifest's `[env]` table or a build script's `rustc-env` directive.
2. For a script, run `sr why rebuild build-script-build`. Check which inputs the script uses to calculate the identifier.
3. Check where the crate reads the variable with `env!` or `option_env!`. Keep required inputs accurate.

The [hd-lang study](https://github.com/rebasedinc/subrosa/tree/main/benchmarks/studies/hd-lang-identifier) shows which objects rustc kept for two edits.
The timings cannot tell you how rustc used the value or how much time a change would save.

## Why does a build script run again on macOS?

Run `sr why rebuild build-script-build`. Look for `missing process records` and a program or interpreter such as `/bin/sh`.
macOS can hide inputs from a protected child process, such as a shell or the `git` of Apple. So the script of a package in your workspace runs again in each build.
`cc`, `make` and the other developer tools of Apple hide no input.
The script of a dependency keeps its result until one of its known inputs changes.

## Before the next build

Run `sr build --locked --plan --explain` to inspect the planned inputs and features.
The plan cannot tell you which results Subrosa will reuse. Before you share the output, look for sensitive values.
