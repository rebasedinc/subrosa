# sr fix

Run `sr --format json fix` only with permission to edit project files, including dependencies and policy.

Start with [sr query invariants](query-invariants.md). Preserve the original diff and use a disposable worktree for review.

The default is all members. Use `--package NAME` or `-p NAME` for one. `--workspace` overrides that selection.
Match `--target TRIPLE` and `--profile NAME` or `--release`.
`--baseline` only adds exceptions for unused dependencies to the root manifest. It requires a policy decision.

Inspect each `fix.round`, `edits[]` by `path`, `base` and `digest`, and `fixes[]` by `code`, `file` and `change`.
Count changes only when `kept` is true. Check [lock changes](lock.md).

`sr fix` can merge test files into `tests/main.rs`. It keeps a separate crate when the new name changes which groups select the binary,
or when a file needs its own program: `fn main`, a `crate::` path, a global allocator, an exported symbol or a snapshot file.
`SR1031` names each reason that keeps the whole layout, such as the saved seeds of `proptest` beside a test.
Each file keeps its own copy of a shared module, so `tests/main.rs` can allow `clippy::duplicate_mod`.
Check the [fixture bindings](test.md#run-a-fixture) and case selectors after the move.

Require exit 0 for success. Review the diff even if the command fails. Verify affected contexts, tests and any [Cargo export](export.md).
Stop on unapproved changes. Preserve unrelated edits.
