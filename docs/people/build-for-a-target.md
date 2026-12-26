# Build for another target

Choose a deployment target. Subrosa prepares the required Rust libraries.
It downloads only the missing library when rustup holds the toolchain, and leaves rustup unchanged.

1. In a trusted project, build for ARM64 Linux with glibc 2.17 as the minimum version.
   For the demo, use `tests/fixtures/portable` in the Subrosa repository.

   ```sh
   sr build -r --target aarch64-unknown-linux-gnu.2.17
   ```

2. Find the executable under `target/aarch64-unknown-linux-gnu.2.17/release/`.
   Rust targets `aarch64-unknown-linux-gnu`. Subrosa checks the linked executable against the requested glibc version.

## Try two versions side by side

In the same fixture, build offline for a second glibc version.

```sh
sr build -r --target aarch64-unknown-linux-gnu.2.44 --locked --offline
```

Both release directories contain `portable`. The builds share the Rust standard library.
A 2.44 build can require older symbols. Test the executable on the systems you deploy to.

## Choose another target

| Output | Command |
| --- | --- |
| Static Linux x64 executable | `sr build -r --target x86_64-unknown-linux-musl` |
| WASI module | `sr build --target wasm32-wasip1` |
| Windows x64 executable | `sr build -r --target x86_64-pc-windows-gnullvm` |

Rust publishes no library for some targets, such as `riscv32e-unknown-none-elf`.
Subrosa then builds `core` and `alloc` from the Rust sources, once for all your projects. A crate that needs `std` cannot build there.

On `SR2003`, the selected toolchain has no standard library for the target. Run the command in the error.
On `SR4031`, check the version suffix, linker override and [target requirements](target-support.md).
For a chip, add its linker script to the `rustflags` of the target.
Use a plain triple for a custom linker. A plain triple does not enforce the glibc limit.
