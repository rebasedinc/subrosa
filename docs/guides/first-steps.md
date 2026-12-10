# First steps

Create a package or try subrosa in an existing Cargo workspace.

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

## Try an existing project

These steps use `semver` 1.0.28. The examples show the final status line of each command. Times and warnings vary by machine.

1. Clone the project.

   ```console
   $ git clone --quiet https://github.com/dtolnay/semver.git
   ```

2. Select the example revision.

   ```console
   $ git -C semver checkout --quiet --detach 7625c7aa3f0e8ba21e099d1765bcebcb72aa8816
   ```

3. Enter the checkout.

   ```console
   $ cd semver
   ```

4. Build the project with its Cargo manifests.

   ```console
   $ sr build
   build        passed    1.86s  3 units compiled
   Trial outputs in `target/.subrosa/semver-7ee64a5c91aa`. Run `sr import` to keep the project.
   Import report: 3 unsupported above, 1 at a boundary, 6 native facilities. `sr import --check` gives each line.
   ```

   subrosa writes its trial outputs under `target/.subrosa/`. The directory name includes a digest of the checkout path.
   Project build scripts and tests can also write files.
   `sr check`, `sr test`, `sr run`, and `sr doc` also use the Cargo manifests.

   With a committed `Cargo.lock`, your team can run `sr ci --locked` alongside its existing Cargo job.
   [Try CI on a Cargo workspace](ci.md#try-ci-on-a-cargo-workspace)
   To remove the trial outputs, run `sr clean`.

5. Preview the import in a private copy. The preview builds once with the machine store.

   ```console
   $ sr import --check
   ```

   After step 4, this preview took 1.34 seconds on the same Mac. It compiled one unit.
   Use `sr import --trial` to time a cold build, reuse, and a source edit with an empty store.

6. Review the warnings. Import the checkout.

   ```console
   $ sr import
   Finished import in 943ms · 2 manifests and 2 locks written · 3 unsupported, 5 at a boundary, 6 native facilities
   ```

   The report names the files that change. [Migrate from Cargo](migrate.md) explains the warnings.

7. Check the library.

   ```console
   $ sr check
   check        passed   185ms  1 unit compiled · 2 units reused
   ```

8. Build the library. With unchanged inputs, this build reuses every unit from the trial.

   ```console
   $ sr build
   build        passed     23ms  3 units reused
   ```

9. Run the tests.

   ```console
   $ sr test
   test         passed   15.91s  69 units compiled · 3 units reused · 38 tests passed
   ```

10. Run them again with the same inputs.

    ```console
    $ sr test
    test         passed    696ms  72 units reused · 38 tests passed (38 reused from this machine)
    ```

    The compile counts describe build actions. The last count describes test cases.
    Run `sr test --no-capture` to see output from passing tests.

    To inspect one case, run this command after import.

    ```sh
    sr --format json test --locked --isolated -p semver crate:test_version test:test_display
    ```

    The first run records the inputs and seed of each eligible case.
    Repeat the command with the same inputs. A reused pass reports `this machine` as its origin and retains the recorded seed.
    If a build script runs again, use `sr why rebuild build-script-build`. On Windows, an unverified file query can identify its API, status, and path.
    The case starts no test process. A change to a file the test reads can require a fresh run.
    To run each reused pass again and compare the outcomes, run `sr test --verify-reuse` ([CI](ci.md#verify-reuse-on-a-schedule)).

11. Add this test to `src/lib.rs`.

    ```rust
    #[test]
    fn accepts_one_version() {
        assert_eq!(Version::parse("1.2.3").unwrap(), Version::new(1, 2, 3));
    }
    ```

12. Run the tests after the edit.

    ```console
    $ sr test
    test         passed    1.63s  6 units compiled · 66 units reused · 39 tests passed
    ```

## Measure an unchanged ripgrep build

1. Create three clean checkouts of ripgrep revision `e89fff89ac9af12e8d4ce9d5fd07beb408ca730f`.
2. Select `nightly-2026-11-25` in each checkout. Use two jobs, the same compiler, and separate output directories.
3. Fetch the Cargo lock with `cargo fetch --locked`. In each subrosa checkout, run `sr import` and `sr fetch --locked`.
4. Use the installed `sr` in one checkout. Use a byte-identical copy and a separate store in the other.
5. Warm each checkout with its build command.

   ```sh
   cargo build --offline --locked -p ripgrep --bin rg
   sr --offline build --locked --isolated -p ripgrep --kind bin
   ```

6. Check each `target/debug/rg` against the [frozen input](../../benches/upgrade/control.md#executables-and-worktrees).
7. Time five alternating pairs of entire commands on an idle host. Reverse the order for every other pair.
8. Repeat with the two copies of `sr` to measure timing noise.
9. Run `sr --trace warm.json --offline build --locked --isolated -p ripgrep --kind bin`. Check the process events.

Divide each Cargo time by its paired subrosa time. Record all five ratios and their median.
The warm-build target is a 10× median above the same-binary noise range. The unchanged build must start zero compilers or linkers.
Use matching features, debug information, incremental settings, and linkers. [Measurement controls](../../benches/README.md#paired-measures)

## Next

- [Migrate from Cargo](migrate.md)
- [The native manifest](manifest.md)
- [Cargo commands](reference/cargo-commands.md)
