# Subrosa Rust (Preview)

Rust support in VS Code from `sr`, the Subrosa command. This extension is a beta. It starts `sr lsp`, the editor preview
of Subrosa.

## What you get

- Syntax errors, highlighting, folding, selection ranges and document symbols while you type.
- Formatting of a file or of the selected code.
- The compiler check of each save: rustc and Clippy diagnostics, with the fixes that they suggest as quick fixes.
- Go to definition, type definition and implementation, find references, highlights of a name, call hierarchy, workspace
  symbols and hover, from the compiler facts of the saved check.
- Completion of paths, names in scope and members after `.`. Completion and quick fixes import a name that is not in
  scope.
- Signature help, and inlay hints for types, parameter names and the ends of long blocks.
- Rename of a name at each of its uses in the project, with a check before the edit.
- **Run test**, **Run tests** and **Run** at each test, module with tests and program, after a saved check.

## Requirements

1. Install `sr` from the [Subrosa releases](https://github.com/rebasedinc/subrosa/releases), version 0.4.0 or later.
   An earlier `sr` has no editor. Run `sr self update` to update it.
2. Open a project that `sr` can read: a Subrosa project or a Cargo project.
3. Save a Rust file once. Navigation, hover, completion, signature help, inlay hints and rename need the compiler facts
   of a saved check, and rustc 1.100 or later from rustup or Subrosa.
   After the first save with a toolchain, `sr` downloads its `rustc-dev` component one time (100 to 140 MB).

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

- Completion, signature help, type hints, hover, go to definition and go to type definition follow the text as you
  type. An edit in another package counts after you save it. So does a new name in the call of a macro that is not of the
  standard library.
- Other navigation and the hints of parameter names come from the last saved check. Until the next save, a name that an
  unsaved edit of an open file can change declines and gives its reason, and its hint goes away. Most new statements,
  imports and items change no other name. An edit of a macro, a module, a glob import or an attribute such as `derive`
  declines each name of the open files.
- References, callers and implementations leave out a package that no check covered since its last change.
- Implementations leave out an `impl` that a `derive` or another macro writes, and those of the standard library and
  of dependencies.
- Type errors show on save, not while you type.
- A rename needs each open file saved. A name that is new to the project usually needs no compile. For another name,
  the compiler first checks the renamed code in a copy of the project, which can take as long as a save check. The
  next save reuses the work of that check.
- That check runs each build script, procedural macro and Clippy that the next save runs, and changes no saved file. A
  rename declines when such code tries to write a saved file. On Linux, the check needs kernel 6.2 or later.
- These answers are not available yet:
  - the types in a method chain, as inlay hints;
  - signature help for a closure, a struct literal or generic arguments;
  - completion after `HashMap::` while `HashMap` is not in scope;
  - go to type definition from a call whose type only the compiler infers, such as `collect()`;
  - a way to run a documentation test or a benchmark, or to debug a program;
  - the import of an item that a package exports only through another crate.
- The extension and the rust-analyzer extension do not run together. Disable one of them.

## Feedback

Report problems and ideas in the [Subrosa issues](https://github.com/rebasedinc/subrosa/issues). Give the version of
`sr` (`sr --version`) and the output of the **Subrosa Rust** output channel.
