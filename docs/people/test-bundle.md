# Build tests once for another runner

Use a test bundle when the runner can execute the tests but lacks a Rust compiler.

1. Build the bundle on a trusted host. This step runs no tests.

   ```sh
   sr test --workspace --locked --bundle ../tests.tar
   ```

2. Look for `SR5055`. The bundle omits doctests and UI tests that compile code during the run.
   If Subrosa lists any, run `sr test --workspace --locked kind:doctest kind:ui` on the build host.

3. Give the runner the same checkout, Subrosa release and trusted bundle.
   Use a host of the bundle target, or a host with the program that `runner` names in `[target.<triple>]`.

   ```sh
   sr test --run-bundle ../tests.tar --partition 1/1 --record ../tests.jsonl
   sr ci verify --native ../tests.tar ../tests.jsonl
   ```

Both commands must pass. Verification covers only the bundle. Verify omitted tests separately.

## Test a target that your host cannot run

`sr test --target <triple>` fails with `SR5085` when no program of your host starts the tests.
It writes their bundle to `target/tests.tar`. Take the bundle to a host that has the runner, and follow step 3.
Omit `--native` there, because the runner starts the tests on a host of another target.

## Use two runners

Add `--shards 2` to the build command. If Subrosa plans two shards, use `1/2` and `2/2` with separate records.
Keep `--run-bundle` on both runners. [Verify both records together](split-ci.md) against the bundle.
