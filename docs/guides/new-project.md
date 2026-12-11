# Create a Rust package

Create and run a binary with a native `subrosa.toml` manifest.

[Install `sr`](install.md) first. The example uses an empty directory named `hello`.
For a directory that already contains `Cargo.toml`, use the [Cargo trial](first-steps.md).

1. Create the project directory.

   ```sh
   mkdir hello
   ```

2. Enter the directory.

   ```sh
   cd hello
   ```

3. Initialize the package. Subrosa takes the package name from the directory.

   ```console
   $ sr init
   Initialized package `hello`. Try `sr run`.
   ```

4. Run the program.

   ```console
   $ sr run
   Hello, world!
   ```

   The example shows the program's standard output. Build progress appears on standard error.
   Subrosa selects the toolchain, writes `subrosa.lock`, and compiles `src/main.rs`.
   Commit the manifest and lockfile with the source so CI can build the same inputs.

Use `sr init --lib` to create a library. In an existing directory, `sr init` preserves existing source files.

## Next

- [Read the native manifest](manifest.md)
- [Run checks in CI](ci.md)
