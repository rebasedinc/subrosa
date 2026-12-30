---
name: subrosa-migrate
description: Assess, migrate, audit, or improve a Rust repository moving from Cargo to Subrosa. Use when the user requests a migration, trial, migration review, or a cleanup after the import.
---

# Migrate a Rust repository to Subrosa

Use the installed `sr` as the authority for this migration. Run `sr help <command>` before using an unfamiliar command.
Run `sr explain <code>` for each unfamiliar diagnostic. Resolve the links in this skill from the directory containing this file.

Begin when the user requests an assessment, trial, migration, or audit. Follow the scope of that request.
An assessment inventories the repository and reports the choices.
A trial builds or tests with the Cargo files. An import writes native manifests and can rewrite the Cargo export.
For an audit or a resumed migration, find the last verified step in the ledger.

For a whole-project migration, cover every workspace and the project's documented build products.
Establish the Cargo build and test baseline before import. Build and test the same scope after import.
Record the commands, exit status, artifacts, and named test outcomes from both runs.
A package trial supplies evidence only for that package. Report every unfinished workspace or product.

## Establish the baseline

1. Record the checkout path, upstream commit, and output of `sr --format json --version`.
   If `sr` is missing, show the [installation instructions](https://github.com/rebasedinc/subrosa#install).
   The inventory can proceed without a build.
2. Read the project's instructions and check `git status --short --branch`.
   Verify the installer's registration in the root `AGENTS.md` or `CLAUDE.md`.
   If the registration is missing, run `sr skill install` before changing the project.
   If `git check-ignore AGENTS.md` prints the name, only this machine gets the registration. Ask the team where to put it.
   Account for its skill files and instruction edits in the baseline. Preserve all other user changes.
3. Identify each Cargo workspace, its lockfile, its toolchain, and its build prerequisites.
   Check nested workspaces, excluded packages, generated sources, and submodules.
   Read `packages[].targets[].kind` from `cargo metadata --no-deps --format-version 1` in each workspace.
   A workspace named `examples` can ship binary targets. Record which targets have doctests.
4. Read the team's local and CI commands. Record their packages, features, targets, test filters, and external services.
   Ask for missing information only when it affects the requested scope.
5. Use passing CI results for the same revision and scope, or run the team's baseline once.
   If the project ignores `Cargo.lock`, keep the Cargo baseline's lockfile for both runs. Record its digest in the ledger.
   Record each test identity and outcome. If the command fails before discovery, mark the baseline as unverified.
6. Before an import, account for installer files in the baseline. Resolve unrelated worktree changes with their owner.
   Create a migration branch from the agreed revision. Follow the team's branch and commit conventions.
   Resume an existing migration branch after checking its baseline. Leave local edits with their owner.

Keep a Markdown ledger for the baseline, inventory, decisions, changes, differences, kept tools, CI jobs, temporary files, and machine settings.
Use the user's approved location outside the checkout. On Unix, suggest `${XDG_STATE_HOME:-$HOME/.local/state}/subrosa-migrate/<repository>/ledger.md`.
On Windows, suggest `%LOCALAPPDATA%\subrosa-migrate\<repository>\ledger.md`.
If the user authorized no outside writes, keep the ledger in the conversation.
Record the last completed step and the next action before pausing.

## Inventory and try the workspace

1. Find project tools and the files that use them. Start with [the tool inventory](references/tools.md).
   Record each path, tool, replacement, and reason to keep it. An assessment can end here.
2. Check free disk space before running a preview. Allow space for one private copy and its build outputs.
   Run one workspace and one build at a time.
3. Run `sr --format json import --check` when a workspace preview fits the scope. The preview imports and builds a private copy.
   It takes no package selector. For a narrower trial, record the omitted preview and run the selected package in place.
   Project build scripts execute. Record each unsupported setting and any cleanup diagnostic.
   If the copy exceeds its bound (SR3016), record the skipped preview and use an in-place trial.
4. Run `sr build` and `sr --format json test` with the team's scope in the Cargo workspace.
   Look for the trial files under `.subrosa/` in the Cargo target directory. Build scripts and tests can write elsewhere.
   If SR3002 names `CARGO_TARGET_DIR` or `CARGO_BUILD_TARGET_DIR` in Cargo `[env]`, check which child programs need it.
   Subrosa omits these entries. Use the shell or `build.target-dir` to select the trial directory.
5. Compare the package, crate, target kind, test name, and outcome with the baseline. Use the `case` records and process exit status.
   Record missing, extra, ignored, or unstarted cases in the ledger.
   Classify each difference using [the comparison procedure](references/differences.md).
6. Report the trial results. Before adopting Subrosa, resolve each difference or agree which workflow will keep Cargo.
   In an authorized disposable clone, carry open differences through import and compare them again. Record them until resolved.

## Import and verify

1. Decide which consumers need tracked Cargo files. Check publication, Cargo-based tools, dependency updates, and downstream users.
2. Confirm the feature scope. The import normally preserves Cargo's selected-package scope with `unify-exempt = ["*"]`.
   Share dependency features across the domain only when the team chooses that behavior.
3. Review cache wrappers and test runners before importing them. Remove a project hook only when its replacement covers its jobs.
4. Run `sr import` in the selected workspace. Review the native manifests, locks, Cargo export, and diagnostics.
   `sr import --apply-fixes` also changes supported task commands and dependency schedules. Review those edits separately.
5. Read each SR3002, SR3003 and SR3004 of the import. They name a lost setting, a setting to review and a changed meaning.
   Keep the old tool for any requirement the native project cannot express.
6. Edit native settings in `subrosa.toml`. Use `sr export` to regenerate Cargo files.
   Verify each kept export with `cargo metadata --locked --format-version 1` and its Cargo workflow.
   Compare dependency sources and edges from each workspace that consumes a local member. [Comparison procedure](references/differences.md)
   Review every omission (SR3012) and change (SR3004). Verify [embedded programs](references/improve.md#embed-a-program) with each required Cargo toolchain.
7. Run `sr build`, `sr check`, and `sr --format json test` for the baseline scope. Compare the results again.
   For a whole workspace, select `--workspace` and the same targets, features, and profiles used by Cargo.
   Exercise the binaries, generated artifacts, and nested workspace commands that the project ships.
   Record each accepted difference and each open blocker before committing the import.
8. Review `sr fix` separately. It can change dependencies, features, and test process groups.

## Move each workflow

1. For each tool, run the proposed replacement on the same inputs. Check its outputs, exit status, and policy coverage.
   Keep partial replacements and their configuration wherever the old tool still does required work. [Tool inventory](references/tools.md)
2. Update the team's task runners, developer docs, editor settings, and hooks for each verified replacement.
   Preserve existing entry points and explicit Cargo exceptions.
3. Merge the [Subrosa section](assets/agents-section.md) into the registered instruction files or the files the team names.
   If both names link to one project file, edit that file once and preserve both links.
   Replace the template comment with the team's commands. On a repeat run, update the marked section and preserve surrounding instructions.
   A Cargo-blocking hook needs a separate decision and exceptions for kept workflows.
4. Map the old required checks to `[policy] required` in the root manifest.
   Preserve each job, platform, feature matrix, coverage threshold, and report until its replacement has evidence.
5. Use the [CI procedure](references/ci.md) when CI is in scope. Respect the team's local checks and their cost.
6. Commit changes in reviewable units under the team's rules. Leave pushes, remote configuration, and publication to the user unless specifically authorized.

## Improve the project

The import keeps each work-around that the project needed with Cargo. Start this part after each workflow has moved.
`sr ci --locked` must pass before you start, except for a test that starts Cargo. The first row of the table corrects that test.

1. Find the work-arounds and their native forms in [the improvement table](references/improve.md).
2. Replace one work-around at a time. Make the proof of its row, run `sr ci --locked`, and commit.
3. Keep each job, tool and rule that the table does not replace.
4. Report the tools, the CI jobs, the lines and the seconds that went away.

## Clean up and report

1. Remove tracked configuration only after its last consumer moves. Preserve Cargo exports, test data, and shared caches that still have users.
2. Use `sr clean` to remove **trial** outputs while that workspace still uses Cargo manifests.
   In a native workspace, this command cleans native build state. Keep the machine store for other projects.
3. Check the ledger for temporary copies and worktrees. Get approval before deleting untracked data, branches, remote caches, or machine tools.
   Give the owner each machine-level change with its reason. Redact credentials and private URLs from evidence shared outside the team.
4. Give a one-screen report with the revision, commands, matched test identities, differences, kept tools, and open decisions.
   State which checks actually ran. Link the ledger and give up to three next actions specific to this repository.
5. For a Subrosa defect, capture the smallest failing command. Use `sr --format json report <code>` when Subrosa gives a diagnostic.
   If only a downstream tool reports the failure, save its error and the generated input it rejected.
   Show the user the redacted draft before submitting it. Keep migration reports local unless the user chooses a destination.
