# How Subrosa builds a project

Two worktrees can share a compiled dependency even when each has its own output directory.

```mermaid
flowchart TD
  P["Plan a build action"] --> Q{"Does the store have a verified result?"}
  Q -->|Yes| O["Use the output in this workspace"]
  Q -->|No| C["Claim the action or wait for its producer"]
  C -->|Peer produced a verified result| O
  C -->|Work remains| A["Reserve CPU and memory"]
  A --> R["Run the action and validate its output"]
  R --> O
```

1. **Read the project.** The manifest identifies packages and targets. The lockfile selects dependency versions.
   Subrosa reads Cargo files during a trial and native files after import. [Trial and import](trial-and-import.md)
2. **Plan the build.** Subrosa selects the compiler, profile, and features. It divides the build into actions, such as compiling a crate.
3. **Check the store.** A matching, verified result supplies the output. If another command already runs that action, the requester can wait for its result.
4. **Run the missing work.** The scheduler reserves CPU and memory. Subrosa runs the stock compiler for a compile action. [Machine admission](admission.md)
5. **Return the result.** Subrosa makes the output available in the workspace. The terminal summary counts compiled and reused units.

A test pass has its own record. A reused test binary can still contain cases that need fresh execution.

## Next

- [Artifact and test reuse](reuse.md)
- [The machine store](store.md)
- [Projects and locks](projects-and-locks.md)
