# sr fmt

Run `sr --format json fmt --check` to check a native workspace without edits. The default scope is `--workspace`.
`cargo fmt --all` also formats local path dependencies that are not members. `sr fmt` formats the members only.

The project toolchain's rustfmt is the default. To use the native formatter (preview), set `engine = "native"` under `[format]` in the root `subrosa.toml`.
The editor and `sr fmt` use the nearest configuration from the crate root's directory up to the workspace root.
`SR2005` reports a missing rustfmt. `SR5019` reports a crate root that rustfmt could not format, for example because of a syntax error.
With the native formatter, `SR8201` reports a file that it could not read or parse.
A broken file or crate root keeps its text. `sr fmt` formats the others, reports each error and exits with 1.
`SR8202` names each unsupported setting and gives the next step. With this code, `sr fmt` writes no file.
The warning `SR8203` names settings without an effect. The exit code stays the same.
Such a setting is unknown, or it selects a report of rustfmt, such as `error_on_line_overflow`. On a stable toolchain, it can also be a nightly setting with an unsupported value.
Each other nightly setting works with each toolchain, for example `wrap_comments` and `imports_granularity`.
A file that `ignore` names keeps its text, also with a syntax error. Its child modules are formatted. The patterns are those of a `.gitignore` in the directory of the configuration.
The warning `SR9004` names an item that keeps its text because its layout has a defect. This is a bug in Subrosa. Report it with `sr report SR9004`.

Inspect each `format` record by `package`, `crate`, `kind` and `path`.
Null `drift` means no difference. Otherwise the value identifies the diff. `SR5018` reports formatting drift.
A crate root with an error has a record only when another of its files drifts.
With write permission, run `sr fmt` to rewrite files. Review the diff and require a clean check with exit 0.

For one buffer, use `sr --format json fmt --stdin PATH`. Send the source on stdin.
Read `formatted.path` and `formatted.text`. Use `.` for the current directory. An `ignore` pattern for one file then has no effect.
Outside a project, this always uses the native formatter with the nearest configuration.
In a project, the native formatter reads only the package of the file. An error in another package does not stop it.
`--check` conflicts with `--stdin` (`SR0005`). A Cargo-only checkout gives `SR1010`.
