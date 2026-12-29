# sr why rebuild

Run `sr --format json why rebuild CRATE` in the build's worktree. Use the crate name.

Read one `rebuild` record per matching action. Keep `crate`, `action`, `end` and optional `reason` and `input`.
`end="reused"` means the action reused a result. `end="ran"` with `reason="file"` names the changed input.
A null `end` gives no final outcome.

On the first build in a checkout, `reason="variable"` can identify a path that an earlier compile read in another checkout.
Check `input` for a name such as `CARGO_MANIFEST_DIR` or `CARGO_BIN_EXE_app`.
A test that embeds this path with `env!` needs a new compile for each checkout.
Read it at run time if the runner supplies it and the test needs the current checkout.

For scripts, query `build-script-build`. A reused compile can coexist with `end=ran` and `reason=impure` for execution.
When a script receives a checkout path, each checkout needs its own result.
After another checkout records the inputs, `reason="variable"` can name that path variable even if the script never reads it.
On macOS, `input` can identify missing process records, the protected program and its interpreter. Preserve the reason.

The newest event log can predate the command or belong to another terminal.
Check [sr query timings](query-timings.md) against the original events. The rebuild records lack operation IDs.
If attribution is uncertain, report only the original command's results.
On `SR5008`, check the crate name and log. These records cannot explain individual test outcomes.
