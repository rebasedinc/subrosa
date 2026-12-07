# Shorten async rebuilds

Move the compilation of selected async methods into a private helper crate.

Use this edit when a change in your consuming crate takes a long time to build.
The helper compiles the selected method bodies so rustc can reuse them when the consumer changes.
Measure the same edit before and after adoption. A change in the library that defines a method also rebuilds the helper.

## Choose the methods

Start in a native workspace with a private binary or library and a Rust toolchain of version 1.88 or later.
The helper uses `preinstantiate` 0.1.2. Each target you build for must support the Rust standard library.
Select public async methods on concrete types in a direct, unconditional library dependency. Choose methods that need no explicit generic arguments.
Give the Rust path and the number of arguments, including `self`. The crate supports zero through twelve arguments.

For example, `api::Store::read/1` names `async fn read(&self)`. Give each additional method as another argument.
Keep the methods that the consumer actually uses. A method can fail to compile when its first caller requests machine code.

## Review and apply the edit

1. Save the proposed edit set and read its preview. Use a new output path. This excerpt shows the import.

   ```console
   $ sr preinstantiate app/src/main.rs api::Store::read/1 --output ../async-edits.jsonl
   app/src/main.rs (line 16)
   +
   +extern crate app_preinstantiate as _;
   ```

2. In a separate worktree at the same revision, check and apply the edit set.

   ```console
   $ sr check -p app --edits ../async-edits.jsonl --accept
   Candidate passed · 6 edits, written
   ```

3. Run `sr build` and `sr test` in that worktree. Review the helper, changed source, manifests, and lockfile in Git.
4. Run `sr export` if the team also builds with Cargo. Commit the exported manifests and lockfile with the other changes.

Omit `--accept` to check the edit in a private copy. A compiler error leaves the project files intact.
If a file changes after the preview, SR1026 names it. Generate and review a fresh edit set.
For an agent, `sr --format json preinstantiate` writes the same edit set to standard output.

## Limits

The helper compiles method bodies at optimization levels `0`, `1`, `s`, and `z`. Stock rustc shares compiled code at these levels by default.
Levels `2` and `3` keep an empty helper. Explicit compiler settings can change whether rustc shares code.
SR1022 explains a refused selection, a helper name already in use, or a file the command cannot write.
The command refuses optional and platform-specific dependencies. It also refuses packages that publish to a registry or support Rust before 1.88.
Keep an existing helper under version control. Edit its source to change the selection.

## Next

- [The native manifest](manifest.md)
- [Return to Cargo](export.md)
- [Command reference](reference/commands.md)
