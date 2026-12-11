# Run Subrosa from a coding agent

Read JSON Lines from `sr` and use its process exit status to decide whether a task succeeded.

## Select the workspace mode

A checkout with only Cargo manifests supports a trial. Run `sr --format json build` or `sr --format json test` there.
The checkout's build scripts and tests still execute. A command that requires a native manifest reports `SR1010`.
Use `sr import --check` for a preview. Apply an import only when the project owner wants the Cargo files rewritten.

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

Install the bundled skill from the checkout. This example starts with no root agent instructions.

```console
$ sr --offline --format json skill install
{"type":"skill","path":".agents/skills/subrosa-migrate","instructions":["AGENTS.md"],"status":"installed"}
```

After a successful exit, check the registration in each file listed in `instructions`. Read `SKILL.md` under `path`.
A repeat install reports `unchanged` when the bundle and registrations match.
Ask the agent to assess the repository or migrate the entire project. [Migration skill and Claude Code instructions](migrate.md#use-the-migration-skill)

1. Run `sr import --check` in the Cargo workspace.
2. Read the report. Check each unsupported setting against the way the project uses it.
3. Account for the installer files in the worktree. Run `sr import` and review the manifest and lockfile changes.

[Migrate from Cargo](migrate.md) explains the report.

## Read build and test results

1. Run `sr --format json test` from the workspace. Read one JSON object per line from standard output.
2. Read each `case` record. Use its package, crate, target kind, and name to identify the test.
3. Read the `tests` record for the counts of passed, failed, ignored, filtered, and unstarted tests.
4. Check the process exit code. A build failure can stop the command before any test runs.
5. After an edit, run the same command again. The `build` record gives the counts of compiled and reused actions.

`sr --format json test --verify-reuse` reruns each reused pass. In the `tests` record, `verified` counts those reruns.
`differed` counts the reruns that failed to pass. Each `SR5076` diagnostic identifies the test and gives the paths to both outputs.

These two records came from an unchanged run of `semver` 1.0.28. The stream also contained events, diagnostics, and individual case records.

```jsonl
{"type":"build","profile":"test","compiled":0,"reused":71,"failed":[]}
{"type":"tests","runs":6,"passed":38,"failed":0,"ignored":0,"filtered":0,"unstarted":0,"verified":0,"differed":0}
```

A reused case identifies its origin in `reused.origin`. A zero `verified` count means this run did not verify any reused passes.
In a trial or a native workspace, run `sr why rebuild <crate>` to see which input caused an action to run.
Run `sr explain <code>` for a diagnostic such as `SR5018`.

## Report a bug in Subrosa

1. Run `sr --format json report <code>`, with the code of the failure. Read the `report` record.
2. Draft one issue for `rebasedinc/subrosa`: the command, what you expected, what happened, `rustc -V`, and the record
   in a `json` code block.
3. Remove each private path and name from the draft. Show the draft to the developer.
4. After approval, run `gh issue create --repo rebasedinc/subrosa --title <title> --body-file <draft>`.

Put this line in the agent instructions of a project: "For a bug in Subrosa, follow `Report a bug in Subrosa` in the
Subrosa agent guide."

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
native test and gives `SR5038`. When the developer wants to apply the edit, use a separate worktree with
`sr check --edits edits.jsonl --accept`, then run `sr test` there.

## Next

- [Command reference](reference/commands.md)
- [Diagnostic codes](reference/codes.md)
