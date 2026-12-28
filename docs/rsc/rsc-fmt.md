# Format a project with rsc-fmt

rsc-fmt is the Rust formatter of Subrosa. You run it with `sr fmt`, in place of `cargo fmt`.

It writes the layout of rustfmt 1.12.0 and reads your `rustfmt.toml`. It also formats most statements that rustfmt leaves alone.
It works in a Cargo workspace before you import it. It needs no build, Rust toolchain or network.

## Try it

1. Use a [Subrosa installation](../people/install.md) of version 0.4.0 or later.
2. At the root of the workspace, look at the edits. This command changes no file.

   ```sh
   sr fmt --check
   ```

3. Read the result. `passed` means that `sr fmt` changes nothing. `SR5018` names each crate that gets an edit.

A workspace that passes `cargo fmt --check` can still get edits. For example, rustfmt keeps a complete statement as it is when one string in it is too long.
[Differences from rustfmt](https://github.com/rebasedinc/rsc/blob/main/docs/content/rsc-fmt/differences.md) lists the cases.
To keep the layout of one item, put `#[rustfmt::skip]` in front of it. Both formatters obey it.

A setting that only nightly rustfmt reads, such as `imports_granularity`, works with a stable toolchain too.
`SR8202` names a setting that the formatter does not support, and gives the next step.
[Settings of rsc-fmt](https://github.com/rebasedinc/rsc/blob/main/docs/content/rsc-fmt/settings.md) says what each option does.

## Move a team

1. Merge one commit that has only the format edits.

   ```sh
   sr fmt
   git commit -am "Format with sr fmt"
   ```

2. After the merge, write the full ID of this commit into the file `.git-blame-ignore-revs` at the root. A squash or a rebase gives the commit a new ID, so take the one of your main branch.
   GitHub and `git blame` then show the commit that wrote a line. If `git blame` still shows the format commit, run `git config blame.ignoreRevsFile .git-blame-ignore-revs` in your clone.
3. Set up [each editor](#in-your-editor) and [CI](#in-ci). Commit the editor settings, so that each person gets them.
4. Merge your main branch into each open branch. In a conflict with the format commit, keep the text of the open branch. Then run `sr fmt`.

A person who still runs `cargo fmt` changes nothing in most files. In some [cases](https://github.com/rebasedinc/rsc/blob/main/docs/content/rsc-fmt/differences.md), rustfmt changes a line back, and `sr fmt --check` then fails.
Run `sr fmt` last to correct it.

## In your editor

`sr lsp` formats a file as `sr fmt` does, with the `rustfmt.toml` of its crate. [Set up your editor](rsc-lsp.md) to use it.

To format only a part of a file, select it and use the command of your editor:

| Editor | Command |
| --- | --- |
| VS Code, Cursor | **Format Selection** |
| Zed | `editor: format selections` |
| Helix | `=` |
| Neovim | `gq` |

The edit covers complete items, statements, fields and match arms, so it can start above the selection and end below it.
In Neovim, `gq` then wraps no comment. Use `gw` to wrap one.

### Keep rust-analyzer

If you keep rust-analyzer, let it run `sr fmt` when you save. Without this setting it runs rustfmt.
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
- With this setting, rust-analyzer does not format a selection. `sr lsp` does.
- The command does not get the name of the file, so it also formats a file that `ignore` names. `sr lsp` keeps the text.
- A `rust-analyzer.toml` does not replace the setting. Until the project is loaded, rust-analyzer ignores it and runs rustfmt.

## In CI

Run `sr fmt --check` in place of `cargo fmt --check`. The job needs no Rust toolchain.

- In GitHub Actions, take the step of [this guide](../people/run-ci.md). Set `version: "0.4.0"` or later, and `run: fmt --check`.
- In a Subrosa project, add `"fmt"` to `[policy] required`. `sr ci` then checks the format too.

## For agents

Run `sr --format json fmt --check`. It writes one `format` record for each crate root. `drift` is `null` when no file of the crate gets an edit.
The exit code is 0 when each `drift` is `null`. It is 1 when a file gets an edit or has an error.
For one text, send it to `sr --format json fmt --stdin PATH` and read `formatted.text`.

The [operation contract](../agents/fmt.md) has each field and each code.

## Go back to rustfmt

- In a Cargo workspace, run `cargo fmt` again. Remove the editor setting, and put `cargo fmt --check` back into CI.
- In a Subrosa project, select the rustfmt of the project toolchain in the root `subrosa.toml`. `sr fmt`, `sr lsp` and `sr ci` then use it.

  ```toml
  [format]
  engine = "rustfmt"
  ```

  If a toolchain of rustup has no rustfmt, run `rustup component add rustfmt`.

The first run of rustfmt can change some files again. Commit these edits.

## Limits

- `sr fmt` takes the complete project. It has no `-p`, takes no file name and passes no option such as `--config` to rustfmt.
- It formats the members of the workspace, and the package of `cargo fuzz init`. `cargo fmt --all` also formats local path dependencies that are not members.
- `indent_style = "Visual"` and a name in `skip_macro_invocations` have no equivalent.
- A file with a syntax error keeps its text. `sr fmt` formats the other files and exits with 1.
- The warning `SR9004` names an item without a correct layout. The item keeps its text. Report it with `sr report SR9004`.
