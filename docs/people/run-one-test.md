# Run one failing test

Try a fix without waiting for the whole workspace.

1. Select a test, such as `handles_name` in the `greet` package.

   ```sh
   sr test --locked -p greet handles_name
   ```

2. Confirm how many tests Subrosa selected. A name fragment can match several tests.
   For an exact match, use `test:handles_name`.
   If you get `SR5047`, check the spelling or run `sr test --locked -p greet` to widen the selection.
3. After the fix, run the command from `SR5077`. It selects the failed test in its crate.
   For example, this command skips other test binaries with the same case name.

   ```sh
   sr test --locked -p greet crate:greet kind:lib test:handles_name
   ```

4. Run the package's tests.

## Does a test need a laboratory?

Leave it out of each run that names no test. Write the selection into the root `subrosa.toml`:

```toml
[test]
select = ["!test:needs_a_lab"]
```

`sr test` and `sr ci` then skip the test, and the summary counts it.
A selection on the command line replaces this one. In the laboratory, run `sr test --locked test:needs_a_lab`.

## Does the test start another program?

A fixture is a workspace binary that a test runs.
For example, `handles_name` can start the `server` binary of the `tools` package.

1. Read the path with `std::env::var_os("TEST_SERVER")` in the test.
2. Name the test binary and its fixture in the root `subrosa.toml`.
   This example selects the integration test `requests`.

   ```toml
   [test.groups.requests]
   tests = ["package:greet kind:test crate:requests"]
   fixtures = ["TEST_SERVER=tools/server"]
   ```

3. Run `sr test` or select a test as before.

Subrosa builds the fixture when you select its test binary.
Other test binaries can start before the fixture links.
The fixture uses default features even when you select other features for the test.
Its third-party libraries have the same features as in a full test run.

For a single run, omit the declaration and use `sr test --locked -p greet handles_name --fixture TEST_SERVER=tools/server`.
This gives the path to all selected tests.

## Which tests ran?

The build summary counts compiled and reused units. The test summary counts outcomes.
Subrosa can reuse the binary and still run a test again.
With `sr --format json test`, you can read cases in plan order while later cases run.
Wait for the exit status. Another test or a build step can still fail.

Use `sr test --locked -p greet --failed` to revisit failures and tests with no recorded outcome.
To compare saved passes with fresh runs, [verify test reuse](verify-test-reuse.md).

## Why did a test pass after another test?

`SR5072` means the test failed twice alone and passed after the named test. The failure still counts.
Look for shared state or an intermittent failure. Make each test create the state it needs.
