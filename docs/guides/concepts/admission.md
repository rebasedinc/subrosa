# Admission

Admission shares the CPU and memory of the machine among all `sr` commands. Concurrent builds, checks, and tests request capacity before they start work.

## How it works

- Before an action starts, it asks the admission service for CPU slots and a memory reservation.
- The machine has as many slots as the machine key `jobs` gives (`-j`, `SUBROSA_JOBS`). The default is the parallelism
  of the machine.
- Subrosa records the peak memory of each unit and reserves that much the next time the unit runs.
- When two commands need the same action, one runs it and the other waits for its result.
- On Linux, a delegated cgroup can account for action processes.

## When work waits

A wait gives `SR5029` and its reason: `cpu`, `memory`, `pressure` for low available memory, or `exclusive`. Notes name
up to three commands that hold CPU slots. The work continues when capacity returns.

```console
$ sr explain SR5029
SR5029: work waits for machine admission

The machine admission service holds work back. The reason is `cpu` for CPU
slots, `memory` for a memory reservation, `pressure` for low available memory,
or `exclusive` for work that needs an idle machine.
```

A command that writes the workspace, such as `sr import`, also takes the workspace lock. Another such command waits
with `SR5048`.

## Limits

Admission grants capacity only to `sr` commands. It sees other programs, such as `cargo build`, only through the free
memory of the machine.

## Next

- [Reuse](reuse.md)
- [Parallel work](../parallel-work.md)
