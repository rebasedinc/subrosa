# The store

The store is one directory for the machine. It keeps Rust toolchains, package sources, and verified results for every
project and worktree on the machine.

## Why one store

By default, Cargo gives each checkout its own `target/` directory. A second worktree starts with an empty target directory. Subrosa keeps outputs in one place and gives each worktree the results that it needs.

## What it holds

- **Toolchains:** the Rust releases that Subrosa installed.
- **Sources:** the package archives that locks name.
- **Results:** the outputs of compiles, build scripts, and tests, each with a record of its inputs.

Subrosa uses a result only after it checks that record against the new request. [Reuse](reuse.md)

## Where it is

| Host | Default directory |
| --- | --- |
| macOS | `~/Library/Caches/subrosa` |
| Linux | `$XDG_CACHE_HOME/subrosa`, or `~/.cache/subrosa` |
| Windows | `%LOCALAPPDATA%\subrosa` |

To use another directory, set the machine key `store` or the variable `SUBROSA_STORE`.

## Size

Subrosa reclaims eligible files according to the configured store budget. `sr store stats`
shows the bytes of each class, the bytes that a workspace still holds (`pinned`), and the bytes that Subrosa can free
(`reclaimable`):

```console
$ sr store stats
class         logical   physical     pinned  reclaimable
outputs     168.7 MiB   69.3 MiB   68.8 MiB    592.0 KiB
sources      26.3 MiB   33.2 MiB   30.4 MiB      2.8 MiB
incremental   9.5 MiB    8.1 MiB        0 B      8.1 MiB
store  ~/Library/Caches/subrosa · 111.3 MiB of 231.5 GiB · working set 111.3 MiB · 245.8 GiB free
```

Operators can change the limit with the machine keys `store-size` and `store-free`.

The store is local to one machine. To share results across machines, see [Team store](team-store.md).

## Next

- [Machine configuration](../reference/configuration.md)
- [Worktrees](../parallel-work.md)
