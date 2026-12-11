# Reuse

subrosa reuses a result only when it can show that the inputs match. A build result needs the same compiler, flags, and
input files. A passed test needs the same inputs that the test read.

## Builds

The key of an action holds the compiler and its backend, the flags, the metadata of each input file, and the libraries
that the action loads. When the store holds a result for the key, subrosa gives it to the worktree and starts no
compiler:

```console
$ sr build
build        passed     25ms  3 units reused
```

## Tests

The test runner records the inputs that each test reads. A passed test is reused while those inputs stay the same. The
status line names each reused pass:

```console
$ sr test
test         passed     82ms  71 units reused · 38 tests passed (38 reused from this machine)
```

To run the reused passes again and compare the outcomes, use `--verify-reuse`. A pass that differs gives `SR5076`.

```console
$ sr test --verify-reuse
Verified 38 reused passes · 0 differed
test         passed    446ms  71 units reused · 38 tests passed
```

To turn test reuse off in a native project, set `reuse = false` under `[test]` in the root manifest.

## Limits

- Observation can miss an input. Run `sr test --verify-reuse` where a check must be fresh, such as a scheduled CI job.
- A build script of a workspace package runs again in each worktree, because it gets the path of the worktree.
- The first edit of a crate in a new worktree can need a full compile.

## Next

- [Admission](admission.md)
- [Parallel work](../parallel-work.md)
