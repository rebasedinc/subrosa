# Toolchains

The lock names the Rust release of the project. subrosa runs that release on each machine and leaves the default of
your shell unchanged.

## How subrosa finds Rust

1. The lock names a channel and an exact release.
2. When rustup already holds that release with the components that the project needs, subrosa uses it.
3. Otherwise, subrosa downloads the release into the store and checks its checksums.

subrosa never writes into rustup. In a Cargo trial, it reads `rust-toolchain.toml`. Without one, it uses the stable
release of rustup when that release meets `rust-version`.

`sr query toolchain` shows the release of a native project and where it comes from:

```console
$ sr query toolchain
origin       local stable
release      1.100.1
host         aarch64-apple-darwin
```

## Pin and update

Select the channel, extra components, and target standard libraries in the root manifest:

```toml
[toolchain]
channel = "stable"
components = ["rustfmt"]
std = ["wasm32-unknown-unknown"]
```

Commit `subrosa.lock` so that every developer and CI job uses the same release. `sr update` moves a floating channel,
such as `stable`, to a newer release. An exact version or a dated nightly stays fixed.

## Next

- [Output and diagnostics](output.md)
