# New project

Create a package with a native `subrosa.toml`.

[Install `sr`](install.md) first. `sr` shows starting commands for your host. `sr --help` lists the commands.

## Start a new package

1. Open the directory for your project. This example uses an existing directory named `hello`.
2. Initialize the package.

   ```console
   $ sr init
   Initialized package `hello`. Try `sr run`.
   ```

   `sr init` keeps existing source files. Use `sr init --lib` for a library.
   In a workspace, the suggested command selects the new package with `-p`.

3. Run the binary.

   ```console
   $ sr run
   Installing Rust toolchain · 0/5 components installed
   ...
   Installing Rust toolchain · 5/5 components installed
   Locked subrosa.lock: added toolchain build 1.100.1
   build        passed    7.21s  1 unit compiled
   Hello, world!
   ```

   On an Apple Silicon Mac, this run took 7.37 seconds with an empty store and no rustup toolchain.
   The last component finished after 3.63 seconds. The command then prepared the toolchain, built the binary, and ran it.
   With the same toolchain cached, a changed one-unit program took 0.37 seconds and compiled one unit.
