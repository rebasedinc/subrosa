# Use the Subrosa editor (preview)

`sr lsp` checks Rust syntax as you type. When you save, it checks the saved files with the compiler.
Pending saves in the same directory can share one check.

1. Use a [Subrosa installation](install.md) with the editor preview (0.4.0 or later).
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

## Run a test or a program

After a saved check, VS Code and Cursor show **Run test** at each test, **Run tests** at each module with tests, and
**Run** at the `main` of a binary or an example. A terminal shows the `sr` command and its output.

## Format Rust files

The editor formats a file with the rustfmt of the project toolchain and the `rustfmt.toml` of its crate.
In a Subrosa project, `sr fmt` gives the same format.
If a toolchain of rustup has no rustfmt, run `rustup component add rustfmt`.

To format only a part of a file, select it and use the command of your editor:

| Editor | Command |
| --- | --- |
| VS Code, Cursor | **Format Selection** |
| Zed | `editor: format selections` |
| Helix | `=` |
| Neovim | `gq` |

The edit covers complete items, statements, fields and match arms, so it can start above the selection and end below it.
In Neovim, `gq` then wraps no comment. Use `gw` to wrap one.

To try the native formatter (preview), set `engine = "native"` under `[format]` in the root `subrosa.toml`.
It needs no rustfmt and reads `rustfmt.toml`. Many nightly settings work with a stable toolchain too, for example `imports_granularity`, `wrap_comments`, `format_code_in_doc_comments` and `ignore`.
`SR8202` names a setting that it does not support and gives the next step.

## Format with rust-analyzer

If you keep rust-analyzer, let it run `sr fmt` when you save. Without this setting it runs rustfmt, whatever engine the project selects.
`sr fmt --check` can then reject a file that the editor just formatted.

1. Add the setting to the project, so that each person gets it.

   | Editor | File | Setting |
   | --- | --- | --- |
   | VS Code, Cursor | `.vscode/settings.json` | `"rust-analyzer.rustfmt.overrideCommand": ["sr", "fmt", "--stdin", "."]` |
   | Zed | `.zed/settings.json` | `"lsp": {"rust-analyzer": {"initialization_options": {"rustfmt": {"overrideCommand": ["sr", "fmt", "--stdin", "."]}}}}` |
   | Helix | `.helix/languages.toml` | `overrideCommand = ["sr", "fmt", "--stdin", "."]` under `[language-server.rust-analyzer.config.rustfmt]` |
   | Neovim | `.nvim.lua` | `vim.lsp.config('rust_analyzer', { settings = { ['rust-analyzer'] = { rustfmt = { overrideCommand = { 'sr', 'fmt', '--stdin', '.' } } } } })` |

2. Turn on format on save. In VS Code and Cursor, add `"editor.formatOnSave": true` to the same file. Zed and Helix format Rust files by default.
   In Neovim, call `vim.lsp.buf.format()` before each write. Also set `vim.o.exrc = true`, and allow `.nvim.lua` when Neovim asks.
3. Restart the language server. Save a file with a wrong layout, then run `sr fmt --check`.

rust-analyzer starts the command in the directory of the file. `.` therefore selects the crate and its `rustfmt.toml`.

- If a save changes nothing, run `sr fmt --check` in the terminal. It gives the reason, such as a syntax error or `SR8202`.
- In a Cargo project without a `subrosa.toml`, the command gives an error (`SR1010`). So keep this setting out of your personal settings.
- With this setting, rust-analyzer does not format a selection. `sr lsp` does.
- The command does not get the name of the file, so it also formats a file that `ignore` names. `sr lsp` keeps the text.
- A `rust-analyzer.toml` does not replace the setting. Until the project is loaded, rust-analyzer ignores it and runs rustfmt.

## Limits of the preview

- Completion after `.` and `::`, signature help, type hints and go to type definition follow the text as you type. An
  edit in another package counts after you save it.
- Other navigation, the hover of an item and the hints of parameter names come from the last saved check. Until the next
  save, a name that an unsaved edit of an open file can change declines and gives its reason, and its hint goes away.
  Most new statements, imports and items change no other name. An edit of a macro, a module, a glob import or an
  attribute such as `derive` declines each name of the open files.
- References, callers and implementations leave out a package that no check covered since its last change.
- Implementations leave out an `impl` that a `derive` or another macro writes, and those of the standard library and
  of dependencies.
- Type errors appear when you save.
- A rename needs each open file saved. A name that is new to the project usually needs no compile. For another name,
  the compiler first checks the renamed code in a copy of the project, which can take as long as a save check. The
  next save reuses the work of that check.
- That check runs each build script, procedural macro and Clippy that the next save runs, and changes no saved file. A
  rename declines when such code tries to write a saved file. On Linux, the check needs kernel 6.2 or later.
- A rename that does not compile, or that gives a name another meaning, declines and gives its reason. The rename of a
  module also moves its files. Code that the save check does not compile keeps the old name.
- These answers are not available yet:
  - the types in a method chain, as inlay hints;
  - signature help for a closure, a struct literal or generic arguments;
  - completion after `HashMap::` while `HashMap` is not in scope;
  - completion after `.` or `::` in the body of a `macro_rules!`, and in code that a `cfg` turns off, such as
    `#[cfg(windows)]` on Linux;
  - a way to run a documentation test or a benchmark, or to debug a program;
  - the import of an item that a package exports only through another crate.
- RustRover and the JetBrains Rust plugin are not supported. Their own analysis shows each finding and completion a
  second time.

Report problems in the [Subrosa issues](https://github.com/rebasedinc/subrosa/issues). Give the output of `sr --version`.
