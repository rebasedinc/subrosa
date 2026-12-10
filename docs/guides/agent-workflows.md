# Run subrosa from an agent

Let an agent run `sr` and read its results.

## Check a Cargo workspace before import

Run `sr --format json ci --locked` from the workspace root with a committed `Cargo.lock`.
Read one JSON object per line from standard output. Each `case` record identifies a test and its outcome.
A successful Cargo trial ends with these two records.

```jsonl
{"type":"obligation","name":"check","status":"passed"}
{"type":"obligation","name":"test","status":"passed"}
```

Use the process exit code for the job result. A lockfile error can end CI before it emits an `obligation` record.
[CI setup and test policy](ci.md#try-ci-on-a-cargo-workspace)

## Import a project

1. Run `sr import --check` in the Cargo workspace.
2. Read the report. Check each unsupported setting against the way the project uses it.
3. Run `sr import` in a clean worktree. Review the manifest and lockfile changes.

[Migrate from Cargo](migrate.md) explains the report.

## Read build and test results

1. Run `sr --format json test` from the workspace. Read one JSON object per line from standard output.
2. Read each `case` record. Use its package, crate, target kind, and name to identify the test.
3. Read the `tests` record for the counts of passed, failed, ignored, filtered, and unstarted tests.
4. Check the process exit code. A build failure can stop the command before any test runs.
5. After an edit, run the same command again. The `build` record gives the counts of compiled and reused actions.

`sr --format json test --verify-reuse` runs each reused pass again. The `tests` record counts the passes that it ran
again in `verified`, and those that did not pass again in `differed`. A `diagnostic` record with the code `SR5076`
names each pass that differed, and its notes name the files of both outputs.

Run `sr why rebuild <crate>` to see which input caused an action to run.
Run `sr explain <code>` for a diagnostic such as `SR5018`.

## Report a bug in subrosa

1. Run `sr --format json report <code>`, with the code of the failure. Read the `report` record.
2. Draft one issue for `rebasedinc/subrosa`: the command, what you expected, what happened, `rustc -V`, and the record
   in a `json` code block.
3. Remove each private path and name from the draft. Show the draft to the developer.
4. After approval, run `gh issue create --repo rebasedinc/subrosa --title <title> --body-file <draft>`.

Put this line in the agent instructions of a project: "For a bug in subrosa, follow `Report a bug in subrosa` in the
subrosa agent guide."

## Run a program

1. Run `sr --format json run` from the workspace. The build records come first. A failed build starts no program.
2. Read each `stdout` and `stderr` record. Each one holds up to 16 KiB of its stream, as UTF-8 in `text` or as
   `base64`. Join the chunks of each stream in order.
3. Read the last record, `exit`. It gives the exit `code` of the program, or its Unix `signal`.

This program writes one line and exits:

```jsonl
{"type":"stdout","text":"Hello, world!\n"}
{"type":"exit","code":0}
```

## Check a candidate edit

1. Run `sr --format json check --edits edits.jsonl` from the workspace.
2. Read the `candidate` record for the base and content digest of each edit and the compiler verdict.
3. Match the result to the edit set that the client still requests.

The command checks a private copy of the workspace. A compile or a build script that reads the saved workspace
outside the copy gives `SR5038`. Give that input a path relative to the project.

`sr test --edits edits.jsonl` also tests the draft. On macOS, it runs the native tests of the draft. A test that writes
a saved file, or a saved file with a hard link, gives `SR5038` and no verdict. On Linux and Windows, a draft runs no
native test and gives `SR5038`. In each case, apply the set in a separate worktree with
`sr check --edits edits.jsonl --accept`, then run `sr test` there.

## Next

- [Command reference](reference/commands.md)
- [Diagnostic codes](reference/codes.md)
