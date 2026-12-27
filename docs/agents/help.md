# sr help

Run `sr --format json help [COMMAND ...]` without a project. Use separate words for nested commands, such as `help tool run`.

Require exit 0 and a `help` record. Match `command` and inspect `summary`, `detail`, `commands`, `args` and `options`.
On `SR0001`, check the parent command and the installed version. Use [sr explain](explain.md) for a diagnostic.

Bare `sr editor`, `sr self`, `sr skill`, `sr store`, `sr tool`, `sr toolchain` and `sr why` print help.
Use `sr help cargo` for the [Cargo interface](cargo.md). Bare [sr query](query.md) reads the project.

## Shared options

- `-h` or `--help` prints help. `-V` or `--version` identifies the build. A local build can have a null `revision`.
- `--format` selects `human` (default) or `json`. `--color` accepts `auto`, `always` or `never`.
- `--set KEY=VALUE` overrides a [key](query-config.md) of the machine or the root manifest for one request. `-j N` or `--jobs N` limits parallel work.
- `--offline` limits Subrosa downloads. A child process can still use the network.
- `--trace FILE` writes a Chrome trace. Choose a private output path and review before sharing.
  A `trace read` job shows when a file worker reads the records of a process tree.
