# sr fmt

Run `sr --format json fmt --check` to check a native workspace without edits. The default scope is `--workspace`.

The project toolchain's rustfmt is the default. To use the native formatter (preview), set `engine = "native"` under `[format]` in the root `subrosa.toml`.
The editor and `sr fmt` use the nearest configuration from the crate root's directory up to the workspace root.
`SR2005` reports a missing rustfmt. `SR5019` reports a rustfmt failure, such as a syntax error.
With the native formatter, `SR8202` names each unsupported setting or edition and gives the next step. `SR8201` reports a file that it cannot format.
`SR9004` reports a layout that would change the program, which is a bug in Subrosa. With each of these codes, `sr fmt` writes no file.
The warning `SR8203` names settings that rustfmt ignores too: an unknown one, or a nightly one on a stable toolchain. The exit code stays the same.
To format the rest of a file, put `#[rustfmt::skip]` on the named item.

Inspect each `format` record by `package`, `crate`, `kind` and `path`.
Null `drift` means no difference. Otherwise the value identifies the diff. `SR5018` reports formatting drift.
With write permission, run `sr fmt` to rewrite files. Review the diff and require a clean check with exit 0.

For one buffer, use `sr --format json fmt --stdin PATH`. Send the source on stdin.
Read `formatted.path` and `formatted.text`. Use `.` for the current directory.
Outside a project, this always uses the native formatter with the nearest configuration.
`--check` conflicts with `--stdin` (`SR0005`). A Cargo-only checkout gives `SR1010`.
