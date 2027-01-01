# Find out why a test ran again

Use the last run to explain test reuse and find which inputs changed. Inspect it before another terminal replaces it.

1. In the same workspace, run `sr why reuse`. Look for a group of tests with the same changed inputs.
2. For one test, run `sr why reuse test:NAME`. Replace `NAME` with the exact test name.
   Read `Previous` to see why the test ran. Read `Result` to see if Subrosa can reuse the result.
   `Cause` names the program, path or address that prevents reuse.
3. For environment changes, look for added, removed or changed variable names. Subrosa never prints their values here.

A change in processor capabilities or available processor count makes Subrosa run the test again.
A test can pass early on a processor that lacks a required instruction. Changing only `--jobs` preserves the processor check.

On Linux, tests can read the whole environment. A changed variable can invalidate a pass even when the code stays the same.

An untraced test still runs. Subrosa can skip tracing after a clock or host entropy read if the inputs still match.
It also skips tracing when two consecutive traced runs pass without a saved result for the same launch.
The causes can differ.
Use `sr test --verify-reuse` to trace these tests again.

## Check child processes and nested builds

Wait for each child process before the test returns.
If you stop a child, wait for it to exit. A nested build that leaves files outside the test's private directory also prevents reuse.

## Keep a variable out of a test

Tests never inherit the variables that name your login or your shell. They are `SSH_CLIENT`, `SSH_CONNECTION`, `SSH_TTY`,
`XDG_SESSION_ID`, `OLDPWD`, `SHLVL` and `_`. So a new SSH session or a `cd` keeps your saved passes.
On Linux, `PWD` stays an input. Run the command from the same directory of the checkout.

Remove another variable only if the test and its child processes can run without it.
For example, a forwarded SSH agent gets a new socket in each session.

```sh
sr test --locked --unset-env SSH_AUTH_SOCK
```

Add `--verify-reuse` to the same command to [check the saved passes](verify-test-reuse.md).
For a permanent setting, add the list to the root `subrosa.toml` after import.

```toml
[test]
unset-env = ["SSH_AUTH_SOCK"]
```

The same `--unset-env` options work with `sr ci`. Builds keep their inputs.
The project and runner can still set these variables. After export, Cargo ignores this setting.
