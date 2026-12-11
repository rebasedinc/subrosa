# Artifact and test reuse

An unchanged test binary can still need to run. Subrosa checks build results and test passes separately.

## When a build can reuse an artifact

A build action can reuse an output from the machine store when the compiler, settings, and recorded inputs match.
A change to a feature, target, compiler backend, or library can invalidate the result even when the crate's source stays unchanged.

A build script can read more than it declares to Cargo. If the recorded value changes, Subrosa runs the script again.
For example, a script that embeds the Git revision can rebuild after a commit that changes no Rust source.
Use `sr why rebuild <crate>` in a trial or an imported project to see what changed.

## When a test can reuse a pass

Subrosa records the inputs it observes during an eligible passing test. A later run can report that pass and its origin.
A change to an observed file can require a fresh test process even when the build reuses the binary.
Tests with unverified inputs can run on every invocation.

| What you need | What to use |
| --- | --- |
| The result under the project's reuse policy | `sr test` |
| A fresh comparison for each pass eligible for reuse | `sr test --verify-reuse` |
| Fresh test execution by default in a native project | Set `reuse = false` under `[test]` in the root manifest. |

Verification reports how many passes it reran. A different outcome produces `SR5076`.
Some native operations fall outside the tracer's coverage. Use the support table to decide which checks need fresh execution. [Observation limits](../reference/support.md#limits-of-v01)

## Across worktrees

Subrosa checks paths that a build can observe. A workspace build script that sees a different path can run again in a second worktree.
On one M1 Pro, a second ripgrep worktree took 5.328 s with Cargo and 0.109 s with Subrosa.
The first edit took 0.681 s with each tool. Each figure comes from one run per tool. [Release measurements](../../../benchmarks/README.md)

## Next

- [Try two builds](../first-steps.md)
- [Work in several worktrees](../parallel-work.md)
- [Verify test reuse in CI](../ci.md#verify-reuse-on-a-schedule)
