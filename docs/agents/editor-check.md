# sr editor check

Check the packages that contain a file in a trusted native project. Their crates have the features of a check of the whole workspace. A Cargo-only checkout gives `SR1010`.

## Saved file

Pass `sr editor check [PATH]` to rust-analyzer. Supply a file or directory to select the project. The default is the current directory.
Stdout contains one JSON object per rustc diagnostic. Subrosa reports errors on stderr.

For agents, `sr --format json editor check [PATH]` emits `rustc.message` and `diagnostic` records instead.
Require exit 0 and no errors. Empty stdout can mean success.

## Unsaved file

Run `sr --format json editor check '{"path":"/absolute/path.rs","version":7}'`.
Use a signed 32-bit version. Send the complete buffer on stdin and close it.
Only this mode accepts `--timeout-ms`, from 1 to 900000, default 900000. The saved file stays unchanged.

Match `path`, `version` and `digest` across all records and against the current buffer.
Read `rustc.message`, `rustc.suggestions` and `diagnostic.diagnostic`.
Require a final `editor-check` with `passed=true` and exit 0 for success.
Discard stale or incomplete replies. Never clear current diagnostics from an older reply.
