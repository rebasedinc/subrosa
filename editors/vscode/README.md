# Subrosa Rust (Preview)

Rust support in VS Code from `sr`, the Subrosa command. This extension is a beta. It starts `sr lsp`, the editor preview
of Subrosa.

## What you get

- Syntax errors, highlighting, folding, selection ranges, document symbols and formatting while you type.
- The compiler check of each save: rustc and Clippy diagnostics, with the fixes that they suggest as quick fixes.
- Go to definition, find references, workspace symbols and hover, from the compiler facts of the saved check.
- Completion of paths, names in scope and members after `.`.
- Rename of a name at each of its uses in the project, with a check before the edit.

## Requirements

1. Install `sr` from the [Subrosa releases](https://github.com/rebasedinc/subrosa/releases), version 0.4.0 or later.
   An earlier `sr` has no editor. Run `sr self update` to update it.
2. Open a project that `sr` can read: a Subrosa project or a Cargo project.
3. Navigation, hover, completion and rename need the compiler facts of a saved check. These need rustc 1.100 or later
   with the `rustc-dev` component:
   - With rustup: run `rustup component add rustc-dev` for the toolchain of the project.
   - With a toolchain that Subrosa installs: add `rustc-dev` to `components` in the `[toolchain]` table of `subrosa.toml`.

   Without `rustc-dev`, syntax features and the save check still work.
4. Save a Rust file once. The first saved check gives the facts.

## Settings

| Setting | Default | Meaning |
| --- | --- | --- |
| `subrosa.rust.server.path` | `sr` | The `sr` program that serves the editor. Give a path when `sr` is not on the `PATH` of VS Code. Only user settings can set it. |
| `subrosa.rust.provider` | `sr` | The provider of Rust support. With another value, or with the rust-analyzer extension active, this extension starts no server. |

## Trust, privacy and updates

- The extension runs only in a trusted workspace. Each save starts the compiler check, which runs the build scripts and
  procedural macros of the project. In Restricted Mode, the extension stays off.
- The extension and `sr` send no telemetry.
- VS Code updates the extension. Run `sr self update` to update `sr`, which gives most of the improvements.

## Known limits of the preview

- Navigation and hover come from the last saved check. Until the next save, a name that an unsaved edit of an open
  file can change declines and gives its reason. An edit of a macro, a module, a glob import or an attribute such as
  `derive` declines each name of the open files.
- Type errors show on save, not while you type.
- A rename needs each open file saved. A name that is new to the project usually needs no compile. For another name,
  the compiler first checks the renamed code in a copy of the project, which can take as long as a save check. The
  next save reuses the work of that check.
- That check runs each build script, procedural macro and Clippy that the next save runs, and changes no saved file. A
  rename declines when such code tries to write a saved file. On Linux, the check needs kernel 6.2 or later.
- There is no auto-import, signature help or inlay hint yet.
- The extension and the rust-analyzer extension do not run together. Disable one of them.

## Feedback

Report problems and ideas in the [Subrosa issues](https://github.com/rebasedinc/subrosa/issues). Give the version of
`sr` (`sr --version`) and the output of the **Subrosa Rust** output channel.
