# sr publish

Get approval for the exact packages, versions and registry. This command can publish workspace dependencies first.

1. Apply [package selection and verification](package.md). Run `sr --format json publish -p PACKAGE --registry REGISTRY`.
   `--package` also selects a package. `--no-verify` skips the build and still sends archives.
   A file that differs from the commit stops the command (`SR4035`). `--allow-dirty` permits it. Use it only with approval.
2. Use a credential provider or protected environment. `CARGO_REGISTRY_TOKEN` (crates.io) or `CARGO_REGISTRIES_<NAME>_TOKEN` overrides the provider.
   Uppercase the registry name and replace hyphens with underscores. `--token` overrides both and exposes the token in arguments.
3. Match each `publish` record to the approved `name`, `version`, `registry` and `package.sha256`.
   Inspect `warnings` and diagnostics even on exit 0. Keep each outcome on partial failure.

| Signal | Action |
| --- | --- |
| `outcome=published` | Check `indexed` (microseconds). Null or `SR7012` requires index confirmation before dependent releases. |
| `outcome=present` | The registry holds the same files at this version, and `package.sha256` is that of its archive. A later commit with the same files gives this outcome. Null `indexed` is normal. |
| `unknown` or `SR7011` | Stop automated retries. Check the index. An authorized unchanged retry checks it before sending. |
| `SR7009` | The registry holds other bytes at this version, and the files differ or subrosa cannot compare them. Stop and review the version. |
| `SR7005`, `SR7008`, `SR7010` | Resolve credentials, missing registry API or explicit refusal before retrying. |
| `SR7015` | Report failed token revocation. Seek revocation and review activity. |

Require exit 0 and confirmation for every package. `publish-wait` defaults to `60s`. `0s` disables waiting.
A [yank](yank.md) cannot replace published bytes.
