# Migrate a Cargo workspace

Use the migration skill to compare the whole project before you change its manifests.

Start on a clean branch in a trusted repository. [Try the workspace](try-cargo.md) first.
For a small project with a known build and test workflow, you can [import by hand](import-cargo.md).

## Give an agent the migration

1. Install the bundled skill at the repository root.

   | Agent | Install | Invoke |
   | --- | --- | --- |
   | Codex | `sr skill install` | `$subrosa-migrate` |
   | Claude Code | `sr skill install --agent claude-code` | `/subrosa-migrate` |

2. Review the skill files and changes to `AGENTS.md` or `CLAUDE.md`.
3. Invoke the skill with this request.

   > Assess every Cargo workspace. Record the builds, artifacts and named test outcomes.
   > Preview the import. Report unsupported settings and workflows that need Cargo.
   > Stop before changing manifests.

4. Resolve each difference. If you accept the plan, ask the agent to continue.

   > Import the agreed workspaces. Repeat the same checks with Subrosa.
   > Verify the Cargo export with stock Cargo. Report missing or changed results before committing.

5. After each workflow has moved, ask the agent to remove what only Cargo needed.

   > Improve the project. Replace one work-around at a time, and run `sr ci --locked` after each one.
   > Keep each job that nothing native replaces. Report the tools, CI jobs, lines and seconds that went away.

Before you merge, review the changes and [check the export](check-cargo-export.md).
