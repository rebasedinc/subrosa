# sr toolchain list

Inspect installations offline with `sr --format json toolchain list --offline`. Run inside the workspace for selection evidence.

Require exit 0. Read each `rust-installation` record.

- `channel`, `release`, `host`, `path`, `targets` and `components` identify the installation.
  For a custom toolchain, `channel` is its name in the root `[toolchains]`.
- `origin=managed` has an `id` for retention and removal. `origin=borrowed` has `id=null`.
- `selected` gives the selection reason or null. No selected record gives no evidence of a matching local installation.
- `retained` marks offline retention. `workspaces` lists known owners. `last_use` can be null. `reclaimable` counts bytes.

Outside a project, `selected="user default"` identifies the [personal fallback](toolchain-default.md).
An empty inventory can succeed. Never infer the selected compiler from list order.
