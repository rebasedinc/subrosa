# Embed a program

Build a program and the crate that embeds or starts it with one command.

1. List the program in the manifest of that crate. This entry takes the binary `guest` of the workspace package `guest`:

   ```toml
   [deps]
   guest = { artifact = "bin:guest" }
   ```

   In a `Cargo.toml`, write `guest = { path = "../guest", artifact = "bin:guest" }` below `[dependencies]`.
   Cargo itself accepts such an entry only on nightly with `-Z bindeps`.

2. Read the path of the program in the code of the crate:

   ```rust
   static GUEST: &[u8] = include_bytes!(env!("CARGO_BIN_FILE_GUEST"));
   ```

3. Run `sr build`. After an edit of `guest`, the next build compiles only `guest` and the crates that read it.

## Start the program in a build script

Use `[build-deps]`, or `[build-dependencies]` in a `Cargo.toml`. Subrosa then builds the program for your machine.
Read the variable while the script runs. As with Cargo, `env!` does not find it there.

```rust
let guest = std::env::var("CARGO_BIN_FILE_GUEST").unwrap();
```

## Build the program for each processor

A program such as an eBPF probe can depend on the processor of the application. Give it a `cfg`, and one entry for each value:

```toml
[deps]
probe-x64 = { member = "probe", artifact = "bin", target = "bpfel-unknown-none", when = 'cfg(target_arch = "x86_64")', cfg = ['bpf_target_arch="x86_64"'] }
probe-arm = { member = "probe", artifact = "bin", target = "bpfel-unknown-none", when = 'cfg(target_arch = "aarch64")', cfg = ['bpf_target_arch="aarch64"'] }
```

Declare the values in `probe/subrosa.toml`:

```toml
[cfg]
bpf_target_arch = ["x86_64", "aarch64"]
```

Each build takes the entry of its target. The `cfg` reaches `probe` and each crate that it links, and their build scripts
read it in `CARGO_CFG_BPF_TARGET_ARCH`. It reaches no crate of the application.

## Build the program with another compiler

A program such as a code generator can need a nightly compiler while your project stays on stable.
Put its package into a lock domain in the root `subrosa.toml`, and name the compiler:

```toml
[domains.guest]
root = "guest"
members = ["guest"]
toolchain = "nightly-2026-12-05"
```

Run `sr lock`. `subrosa.guest.lock` then pins this compiler, as `subrosa.lock` pins that of your project.
`sr build` and `sr fetch` take both compilers. A build that needs no file of `guest` installs only the compiler of your
project.

Only a file crosses the two compilers. A crate that links a library of the other compiler gives `SR4033`.
Name a library that both sides use by its path in `guest/subrosa.toml`, such as `codec = { path = "../codec" }`.
The domain then builds a copy of its own from `codec/Cargo.toml`, which `sr export` writes.

## Find the variable

An entry `tool = { member = "codec-tool", artifact = "bin:codec-tool" }` gives `CARGO_BIN_FILE_TOOL_codec-tool`.
`TOOL` is the name of the entry in capitals, with `_` for `-`. `codec-tool` is the name of the binary.
When both names are equal, `CARGO_BIN_FILE_CODEC_TOOL` is enough. `CARGO_BIN_DIR_TOOL` is the directory of the binary.
After a wrong name, a note of `SR5003` gives the names that the crate gets.

For another name, add one line: `const CODEC: &str = env!("CARGO_BIN_FILE_TOOL_codec-tool");`.
