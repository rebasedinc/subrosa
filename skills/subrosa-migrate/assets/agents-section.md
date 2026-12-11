<!-- subrosa:start -->
## Rust builds with Subrosa

Use the project commands below. Run `sr help <command>` for its options.

| Task | Command |
| --- | --- |
| Check, build, test, or run | `sr check`, `sr build`, `sr test`, `sr run` |
| Run the required CI checks | `sr ci --locked` |
| Check changes since the merge base | `sr check --since <base>...` |
| Rerun failed tests and tests without a result | `sr test --failed` |
| Change dependencies | `sr add`, `sr remove`, `sr update` |
| Format or apply fixes | `sr fmt`, `sr fix` |
| Explain a diagnostic or rebuild | `sr explain <code>`, `sr why rebuild <crate>` |
| Explain a dependency or feature | `sr why package <package>`, `sr why feature <package>/<feature>` |

Use `sr --format json test` for case records. Check the exit status.
Edit `subrosa.toml` for project settings. Run `sr export` to regenerate tracked Cargo files.
Record the command and diagnostic from a failure. Run `sr --format json report <code>` for a bug report.

<!-- Add the team's task runner commands and workflows that still require Cargo here. -->
<!-- subrosa:end -->
