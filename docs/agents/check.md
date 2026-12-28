# sr check

Request diagnostics with `sr --format json check --locked` and the [shared options](build-inputs.md).
Check success does not establish that the program links or runs.

- `--kind KIND` selects a root crate kind. `--since REV` restricts work to affected units. `REV...` uses the merge base.
- `--plan` lists units and actions. Add `--explain` for inputs and causes. Neither proves a successful check.
  A unit with the role `lint` gives Clippy a crate that the check also builds. Clippy reads no crate of a custom toolchain.
- `--all-contexts` checks declared feature contexts. `--msrv` checks packages declaring `rust-version` with that exact compiler.
  Choose one. Omit explicit feature, isolation, kind and sanitizer flags in either mode. Inspect results for every required context.
- `--verify-reuse` runs each reused unit again. Apply [the verification rules](build-inputs.md).
- `--edits FILE` requests a candidate from JSON Lines. Use `-` for stdin.
  `--accept` can change project files after a pass. Confirm write authority separately.

For ordinary checks, inspect compiler diagnostics and `build.failed`. For edits, distinguish `candidate.passed` from `candidate.accepted`.
Report any unverified context and preserve the original scope on failure.
