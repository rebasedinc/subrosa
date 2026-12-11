# How subrosa works

subrosa runs the stock Rust compiler. It changes the work around each compiler run: every command on a machine
shares one store of verified results and one budget of CPU and memory. The aim is to pay once for each piece of work.

## One command, top to bottom

```mermaid
flowchart TD
  R["sr build or sr test plans its actions"] --> S("Verified result<br/>in the store?")
  S -->|Yes| U["Use the result"]
  S -->|No| C("Another command<br/>runs it?")
  C -->|Yes, wait| U
  C -->|No| A["Admission grants CPU and memory"]
  A --> X["Run rustc, then check and store"]
  X --> U
```

1. **Read the project.** A Cargo project gives `Cargo.toml` and `Cargo.lock`. A native project gives `subrosa.toml`
   and `subrosa.lock`. [Trial and import](trial-and-import.md)
2. **Plan the actions.** Each compile, build-script run, and test run is an action. The key of an action holds its
   compiler, its flags, and the inputs that it reads.
3. **Look in the store.** When the store holds a verified result for the key, no compiler starts.
   [The store](store.md) · [Reuse](reuse.md)
4. **Share work in progress.** When another command already runs the action, `sr` waits for that result.
5. **Ask for capacity.** Admission gives each action CPU slots and memory, so concurrent commands do not overload the
   machine. [Admission](admission.md)
6. **Run, check, and store.** `sr` runs `rustc`, checks the result, and stores it for the next request.
7. **Report.** The status line counts the units that compiled and the units that subrosa reused.
   [Output and diagnostics](output.md)

## The parts

| Part | What it does |
| --- | --- |
| Project model | Reads the manifests and groups the packages into a workspace. |
| Resolver | Selects dependency versions and writes the lock. An independent validator checks each resolution. |
| Toolchains | Supplies the Rust release that the lock names. |
| Planner | Turns a command into actions and finds what changed. |
| Admission | Shares the CPU slots and memory of the machine among commands. |
| Store | Keeps toolchains, sources, and verified results for each worktree. |
| Test runner | Runs each test in its own process and records the inputs that it reads. |

## Next

- [The store](store.md)
- [Reuse](reuse.md)
- [Terms](terms.md)
