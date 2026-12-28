# sr cargo build

Run `sr cargo build --frozen --message-format json` for Cargo build messages. See [Cargo options](cargo.md).

Use [build selectors](build-inputs.md) or `--lib`, `--bins`, `--examples`, `--bin NAME` and `--example NAME`.
An explicit `--target` takes precedence over `CARGO_BUILD_TARGET`.
`--message-format` accepts `json`, `json-render-diagnostics`, `json-diagnostic-rendered-ansi` and `json-diagnostic-short`.

Read JSON Lines by `reason`. Inspect `compiler-message` and `build-script-executed`. Match `compiler-artifact` by package, target and filenames. Its `executable` is the path of a program, also of a test.
Require exit 0 and a final `build-finished` with `success=true`. Without a JSON message format, success can produce no stdout.
Use [sr build](build.md) for a plan.
