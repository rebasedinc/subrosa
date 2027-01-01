# Verify a reused test result

Compare saved test results with a fresh run before you import a Cargo project.

Start in a trusted Cargo project with a committed `Cargo.lock` and no `subrosa.toml`.
Subrosa writes trial outputs under `.subrosa/` in the [Cargo target directory](try-cargo.md#check-the-target-directory).
Build scripts and tests can write elsewhere.

1. Run the tests twice from the same directory. Stop if either command fails.

   ```sh
   sr test --locked
   sr test --locked
   ```

2. Find `reused from this machine` beside the test count on the second run. The unit count describes build outputs.
   The summary counts reused passes even when a test fails.
3. Ask Subrosa to rerun each test whose result it would reuse.

   ```sh
   sr test --locked --verify-reuse
   ```

## Read the result

Read `unconfirmed` even when the command succeeds.
Suppose four tests ran. If three matched and one remains unconfirmed, Subrosa verified only three.

Zero verified means Subrosa made no comparison.
If a result differs, stop and keep the files that Subrosa names.

## Verify the reused compiles

The commands above can run test programs that an earlier command compiled.
Run each reused compile and build script again, and compare the files with the saved ones:

```sh
sr test --locked --no-run --verify-reuse
```

`sr build` and `sr check` take the same option.
Subrosa counts the units that matched, differed or stayed unverified, and it names the reason for each unverified unit.
If a unit differs, the command fails with `SR5084` and names both results. Subrosa keeps both output directories. No worktree can reuse the disputed result.
A build script that writes the time is a common cause.

[Find out why a test ran again](explain-test-reuse.md) · [Change a test input without editing Rust](change-a-test-input.md)
