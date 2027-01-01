# sr lock

Resolve each native domain and write its lock with `sr --format json lock`. Use `--locked` to forbid changes.

Start at a native root with `subrosa.toml`. Record the starting manifests and locks. Preserve unrelated edits.
Resolution can fetch inputs. `--offline` requires local inputs. [Preview manual changes](why-lock.md) before accepting lock writes.

A domain with a `toolchain` in `[domains.NAME]` resolves for that compiler.
`subrosa.NAME.lock` pins a Rust release. The root `[toolchains]` pins a custom toolchain, so no lock records it.
A `toolchain` in `[target.TRIPLE]` changes no lock. When a build gives `SR4020`, move the named package with `sr update NAME --precise VERSION`.

Root `[policy] min-publish-age` defaults to seven days for new registry selections.
Locked versions, staged versions, exact first-party requirements, exceptions and precise updates can bypass that filter.
On `SR6001`, check the registry publication timestamps.

For a new selection, the resolver can prefer an older compatible version to avoid a cycle of required library dependencies.
An optional or development dependency does not cause this preference.
A lock can include inactive edges. [Build planning](build-inputs.md) checks which edges the request uses.

## Read a resolution

For `lock`, `add`, `remove` and `update`, read all JSON lines, stderr and exit status.

- `resolve.file` identifies the lock. `move` gives `file`, `identity`, `from`, `to`, `held` and `cause`.
  Null `from` means addition. Null `to` means removal. An unchanged lock can produce no output.
- Require exit 0, no error diagnostics and the intended file changes. Review each affected domain and tool.
- `SR6008` can mean the lock needs a change. Inspect the cause before writing. `SR6010` means the requirements have no solution.
  Preserve policy and report the conflicting requirements.

Verify the reviewed result with `sr --format json lock --locked`. A consistent lock alone does not establish [audit](audit.md) or build success.
