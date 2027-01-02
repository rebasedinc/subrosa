# Use an editor with rsc-lsp (preview)

rsc-lsp is the Rust language server of Subrosa. Your editor starts it with `sr lsp`, in place of rust-analyzer.

It checks syntax as you type. When you save, the compiler checks the saved files for type errors.

## Set up your editor

1. Use a [Subrosa installation](../people/install.md) of version 0.4.0 or later.
   Run `sr lsp --help` in your editor's terminal to check availability.
2. Set up your editor.

   | Editor | Setup |
   | --- | --- |
   | VS Code | Install the extension **Subrosa Rust (Preview)** of Rebased Inc, ID `rebasedinc.subrosa-rust`. Disable the rust-analyzer extension for the workspace. |
   | Cursor | Install `rebasedinc.subrosa-rust` from the Open VSX extensions. Disable rust-analyzer for the workspace. |
   | Zed | Install the extension **Subrosa Rust (Preview)**. Set `"languages": {"Rust": {"language_servers": ["subrosa", "!rust-analyzer", "..."]}}`. |
   | IntelliJ IDEA without the Rust plugin | Install the LSP4IJ plugin. Add a language server from the template in `editors/jetbrains` of the Subrosa repository. |
   | Neovim 0.11 or later | Add `vim.lsp.config('sr', { cmd = { 'sr', 'lsp' }, filetypes = { 'rust' } })` and `vim.lsp.enable('sr')` to your configuration. |
   | Helix | In `languages.toml`, add a language server `sr` with `command = "sr"` and `args = ["lsp"]`, and select it for Rust. |
   | Vim 9 | Start `sr lsp` from an LSP plugin for Rust files. The plugin at `editors/vim` in the Subrosa repository gives diagnostics and quick fixes only. |

3. Open a trusted project and save a Rust file. A save can run build scripts and procedural macros.
   VS Code and Cursor disable the extension in untrusted workspaces.
4. Go to a definition to confirm the setup.
   Navigation, hover, completion, signature help, inlay hints and rename need rustc 1.100 or later from rustup or Subrosa.
   After the first save with a toolchain, `sr` builds its fact collector in a few seconds and checks the file again.
   The build needs the `rustc-dev` component. If the toolchain has none, `sr` downloads it one time (100 to 140 MB).
   If the download fails, the reply gives the reason, and the next save tries again.
   A nightly toolchain that is newer than `sr` can need a newer `sr`.
5. To show inlay hints, turn them on in Zed, Helix or Neovim. VS Code shows them by default.
   - Zed: set `"inlay_hints": {"enabled": true}` in `settings.json`.
   - Helix: set `display-inlay-hints = true` under `[editor.lsp]` in `config.toml`.
   - Neovim: call `vim.lsp.inlay_hint.enable()` in your configuration.

Check the language client's output or log for errors.
Your editor updates the extension. Run `sr self update` to update the server.

## Use Save All

You can save again while `sr` collects names for completion. Compiler diagnostics can arrive before completion is ready.
Pending saves across workspace members can share one compiler check. Each separate project gets its own check, even inside another project.
After a change to the lint policy, wait for the new check before you request a compiler quick fix.

## Run a test or a program

After a saved check, VS Code and Cursor show **Run test** at each test, **Run tests** at each module with tests, and
**Run** at the `main` of a binary or an example. A terminal shows the `sr` command and its output.

## Format Rust files

The editor formats a file as `sr fmt` does, with the `rustfmt.toml` of its crate. It needs no rustfmt, also in a Cargo project.
[This guide](rsc-fmt.md#in-your-editor) has the command for a selection.

## Go back to rust-analyzer

Turn on the rust-analyzer extension again, and disable or remove the Subrosa one. In an editor without an extension, remove the lines of step 2.
rust-analyzer can still [format with `sr fmt`](rsc-fmt.md#keep-rust-analyzer). In Zed, it can also [check with `sr` when you save](../people/zed.md).

## Limits of the preview

- Completion, signature help, type hints, hover, go to definition and go to type definition follow the text as you
  type. An edit in another package counts after you save it. So does a new name in the call of a macro that is not of the
  standard library.
- Go to definition omits a dependency location if the source file is missing or the name no longer matches.
- Other navigation and parameter name hints use the last saved check. An edit that can change a name hides its hint.
  If `SR8302` names an unsaved edit, save the changed file and wait for the check.
  Most new statements, imports and items change no other name. A macro, module, glob import or attribute can affect each name.
  An application edit preserves library hovers and definitions when the build plan proves the library does not use the application.
  The reverse edit can change answers in the application.
- References, callers and implementations leave out a package that no check covered since its last change.
- For a generated implementation of a named type, navigation uses the type argument or the macro invocation.
  The compiler must identify the implementation and its project source. The invocation gives no rename edit.
  Lookup omits implementations in dependencies and the standard library.
- Save each open file before a rename. The first rename of a field or method can ask rustc for the public names of dependencies.
  A name that is new to the project usually needs no compile.
  For another name, the compiler first checks the renamed code in a copy of the project.
  This check can take as long as a save check. The next save reuses its work.
- That check runs each build script, procedural macro and Clippy that the next save runs, and changes no saved file. A
  rename declines when such code tries to write a saved file. On Linux, the check needs kernel 6.2 or later.
- A rename that does not compile, or that gives a name another meaning, declines and gives its reason. The rename of a
  module also moves its files. Code that the save check does not compile keeps the old name.
- These answers are not available yet:
  - the types in a method chain, as inlay hints;
  - signature help for a closure, a struct literal or generic arguments;
  - completion after `HashMap::` while `HashMap` is not in scope;
  - completion after `.` or `::` in the body of a `macro_rules!`;
  - a way to run a documentation test or a benchmark, or to debug a program.
- RustRover and the JetBrains Rust plugin are not supported. Their own analysis shows each finding and completion a
  second time.

Report problems in the [Subrosa issues](https://github.com/rebasedinc/subrosa/issues). Give the output of `sr --version`.
