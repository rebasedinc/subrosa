# Configuration

subrosa writes this page from its surface table (`sr debug reference configuration`).

Each key configures the machine, not the project. A value comes from the first of these sources that sets it:

1. `--set <key>=<value>`, for one command
2. the environment variable of the key
3. the machine configuration file
4. the default

The machine configuration file is `subrosa/config.toml` in the configuration directory of the user: `~/Library/Application Support` on macOS, `%APPDATA%` on Windows, and `$XDG_CONFIG_HOME` or `~/.config` on each other host. `sr query config` shows the value of each key, and its JSON output also gives the source of each value.

| Key | Variable | What it sets |
| --- | --- | --- |
| `store` | `SUBROSA_STORE` | The directory of the store: outputs, their records, and engine state. The default is `subrosa` in the cache directory of the user. An empty value keeps no state. |
| `remote` | `SUBROSA_REMOTE` | The team record endpoint and public verifier key, separated by a space. |
| `remote-required` | `SUBROSA_REMOTE_REQUIRED` | Fail the build when the configured team store is unavailable. |
| `verify-sample` | `SUBROSA_VERIFY_SAMPLE` | Rebuild one in N team hits on protected producers. The default is 1/64. |
| `remote-stage` | `SUBROSA_REMOTE_STAGE` | The private handoff directory for a protected branch build and its separate signing job. |
| `jobs` | `SUBROSA_JOBS` | The most actions and tool threads that run at once. The default is the available parallelism. |
| `generated-paths` | `SUBROSA_GENERATED_PATHS` | Source names for generated files in local incremental builds. The default `versioned` keeps compiler work when the output directory changes. `canonical` gives the same displayed name across generations. |
| `index` | `SUBROSA_INDEX` | The index of the `crates-io` registry: the URL of a sparse index, or a directory in its layout. An empty value names none. |
| `dist` | `SUBROSA_DIST` | The dist of Rust: its URL, by default `https://static.rust-lang.org/dist`, a mirror of it, or a directory in its layout. `subrosa.lock` records the build toolchain from its channel manifest. subrosa installs that toolchain from the dist when no machine key names it and rustup holds no `rustc` of it with the standard library of each target and each component of the root `[toolchain] components`. An empty value names none. |
| `releases` | `SUBROSA_RELEASES` | The URL of the releases of sr on GitHub, or a directory with the signed archives of one release. The default is the releases of `github.com/rebasedinc/subrosa`. |
| `toolchains.<name>` |  | The sysroot of a local toolchain, such as a build of the compiler, for the toolchain `<name>` that `subrosa.lock` records or for the channel `<name>`. Its identity is local. |
| `tls-roots` | `SUBROSA_TLS_ROOTS` | A PEM bundle of the roots that TLS trusts, in place of the store of the host. |
| `registries.<name>.mirror` |  | The URL of a sparse index that subrosa reads in place of the index of the registry `<name>` of `[registries]`, with its archives. A mirror never changes a lock. |
| `registries.<name>.log` |  | The checksum log URL and verifier key for this registry. Append a quorum and witness keys to require independent signatures for each version that enters the lock. |
| `registries.<name>.credential-provider` |  | The credential provider of the registry `<name>`, as Cargo runs it (protocol v1): a program and its arguments, `cargo:token-from-stdout` and a program, a keychain of Cargo, or `cargo:token`, which reads only the token variable of the registry. |
| `net-driver` | `SUBROSA_NET_DRIVER` | `epoll` takes the readiness driver of Linux in place of io_uring. Other hosts have one driver. `sr query config` names the driver in use, and why. |
| `store-size` | `SUBROSA_STORE_SIZE` | The most physical bytes of the store: a whole number and `KiB`, `MiB`, `GiB`, or `TiB`, or `0`. The default is the larger of a quarter of the filesystem and the working set of a day, at most twice that working set. Past 95% of it, a build frees space until the store is at 90%, and a sweep at the close ends at four fifths of it. Only a worktree where a command runs keeps its outputs past it. Each other worktree gives back its outputs and its `target/**/deps/`, oldest use first. |
| `store-free` | `SUBROSA_STORE_FREE` | The least free bytes of the filesystem of the store: a whole number and `KiB`, `MiB`, `GiB`, or `TiB`, or `0`. The default is 2% of the filesystem, from 1 GiB to 4 GiB. Below it, a command sweeps the store first. Below half of it, a build frees space, and below a quarter of it, a build waits while it can free space, and then fails. |
| `publish-wait` | `SUBROSA_PUBLISH_WAIT` | The longest wait of `sr publish` and `sr yank` for the index to show each change: a whole number of seconds and `s`. The default is `60s`, and `0s` waits for nothing. |
| `offline` | `SUBROSA_OFFLINE` | `true` uses no network: subrosa reads only what the store holds, and names each item that it lacks (SR7007). `--offline` sets it for one run. |
