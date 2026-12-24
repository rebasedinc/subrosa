# Start a Rust project

Create a binary and run it with the Rust compiler that Subrosa selects.

You need a system linker.
On macOS, use Xcode Command Line Tools. On Linux, use a C toolchain. On Windows, use Visual Studio Build Tools.

The first build can download Rust release metadata and missing components.

1. Start outside any workspace. Choose a directory name that does not exist.

   ```sh
   sr new hello
   cd hello
   sr run
   ```

2. Look for `Hello, world!`. Edit `src/main.rs`. Repeat `sr run`.

`subrosa.toml` describes the package. The first build writes `subrosa.lock`.
Keep both files in version control.

Put integration tests in `tests/main.rs`. Declare each other file of `tests/` there as a module.

For a library, use `sr new --lib hello`.
For existing source without a manifest, use `sr init` in its directory.
If you have a `Cargo.toml`, [try the Cargo project](try-cargo.md) first.
