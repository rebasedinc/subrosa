# Embed a program

Build a program and the crate that embeds or starts it with one command.

1. List the program in the manifest of that crate. This entry takes the binary `guest` of the workspace package `guest`:

   ```toml
   [deps]
   guest = { artifact = "bin:guest" }
   ```

   For stable Cargo, [check the exported build script](check-cargo-export.md#if-a-crate-embeds-a-program).
   On nightly Cargo, use `-Z bindeps` for an `artifact` entry in `Cargo.toml`.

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

## Give the program its own target and profile

By default, a program takes the target and the profile of each command.
A `#![no_std]` program for another machine then fails in `sr ci`. A debug build can be too slow, or change a digest that you compare.
Put the program into a lock domain in the root `subrosa.toml`, and set both:

```toml
[domains.guest]
members = ["guest"]
target = "riscv32im-unknown-none-elf"
profile = "release"
```

Each crate that the program links takes both. An entry with no `target` takes that of the domain, also in `[build-deps]`.
`sr build -p guest` writes the program to `target/riscv32im-unknown-none-elf/release/guest`.
Such a target has no library for tests. Turn them off in `guest/subrosa.toml`:

```toml
[crates.guest]
kind = "bin"
test = false
```

A crate that the program links can need a `cfg`, such as the backend of `getrandom`.
Put it on the entry of that crate in `guest/subrosa.toml`. Each build of the program then takes it:

```toml
[deps]
getrandom = { version = "0.3", cfg = ['getrandom_backend="custom"'] }
```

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

## Build the program with the compiler of a vendor

A program for a virtual machine can need the `rustc` of its vendor, which no release of Rust holds.

1. Find the release of the compiler, its archive for each host that builds the program, and the SHA-256 of each archive.
   Use the original `.tar.gz` or `.tar.bz2` archive of at most 1 GiB. It must contain `bin/rustc` at the top or in one directory.
   It also holds the standard library of the target.
2. Pin the toolchain in the root `subrosa.toml`:

   ```toml
   [toolchains.vendor]
   release = "1.97.0"

   [toolchains.vendor.archives.aarch64-apple-darwin]
   url = "https://example.com/rust-aarch64-apple-darwin.tar.gz"
   sha256 = "<64 hex digits>"

   [toolchains.vendor.archives.x86_64-unknown-linux-gnu]
   url = "https://example.com/rust-x86_64-unknown-linux-gnu.tar.bz2"
   sha256 = "<64 hex digits>"
   ```

3. Name the toolchain where the program gets its target. For a program that builds only for that target, use its lock
   domain. Its dependencies then resolve for `release`:

   ```toml
   [domains.guest]
   members = ["guest"]
   target = "riscv32im-unknown-none-elf"
   profile = "release"
   toolchain = "vendor"
   ```

   For a package that also builds for your machine, such as [a plugin with tests](#test-the-file-that-you-ship), use the
   target. Its versions then stay those of `subrosa.lock`:

   ```toml
   [target.wasm32-unknown-unknown]
   toolchain = "vendor"
   profile = "release"
   ```

4. Run `sr build`. Subrosa downloads the archive of your host when a build needs the program.

If the archive holds another release than `release`, `SR2004` gives the value to write.
If a package of `subrosa.lock` needs a newer Rust than the archive holds, `SR4020` names it. Then take an older version with
`sr update <name> --precise <version>`.
On a host with no archive, a build of the program gives `SR2001` before it compiles a crate. Each other build works there.
`sr check` runs no Clippy on a crate of this compiler.

## Embed a second build of the same library

A host library can embed its own WebAssembly module. For example, the host uses `std` and the module needs only `core`.
Give the library both kinds in its `subrosa.toml`. Keep the dependency out of the WebAssembly build to prevent a cycle.

```toml
[crates.runtime]
kind = ["lib", "cdylib"]

[deps]
module = { package = "runtime", artifact = "cdylib", target = "wasm32v1-none", default-features = false, when = 'cfg(not(target_family = "wasm"))' }
```

For a file of the same package, `default-features = false` stops the file from inheriting the host features.
List any features that the module needs in the entry. In the host code, read `include_bytes!(env!("CARGO_CDYLIB_FILE_MODULE_runtime"))`.
If the builder uses the release profile, set `profile = "release"` under `[target.wasm32v1-none]` in the root `subrosa.toml`.
This setting applies to all crates for that target.
Compare the profile settings, such as `lto` and `panic`, with the manifest from the nested Cargo command.
Check the module's bytes, exports and memory settings before you remove the builder.

## Test the file that you ship

A plugin is a library that a host program loads. Its tests run on your machine, and they load the file for the target.
Name that file as a test dependency of the package on itself:

```toml
[test-deps]
plugin = { artifact = "cdylib", target = "wasm32-unknown-unknown" }

[crates.plugin]
kind = ["cdylib", "lib"]
```

Read its path in a test:

```rust
const PLUGIN: &str = env!("CARGO_CDYLIB_FILE_PLUGIN");
```

`sr test` builds the plugin first, so a test never loads an old file. No feature of `[test-deps]` reaches the plugin.
The [stable Cargo export](check-cargo-export.md#if-a-crate-embeds-a-program) rejects this test dependency with `SR3014`.

Give the target one profile in the root `subrosa.toml`. Each command then makes the same file for it:

```toml
[target.wasm32-unknown-unknown]
profile = "release"
```

`sr build --target wasm32-unknown-unknown` writes that file to `target/wasm32-unknown-unknown/release/plugin.wasm`.

If the plugin has only `kind = "cdylib"`, use `sr build --kind cdylib --target wasm32-unknown-unknown` to build it directly.

## Find the variable

An entry `tool = { member = "codec-tool", artifact = "bin:codec-tool" }` gives `CARGO_BIN_FILE_TOOL_codec-tool`.
`TOOL` is the name of the entry in capitals, with `_` for `-`. `codec-tool` is the name of the binary.
When both names are equal, `CARGO_BIN_FILE_CODEC_TOOL` is enough. `CARGO_BIN_DIR_TOOL` is the directory of the binary.
After a wrong name, a note of `SR5003` gives the names that the crate gets.

For another name, add one line: `const CODEC: &str = env!("CARGO_BIN_FILE_TOOL_codec-tool");`.
