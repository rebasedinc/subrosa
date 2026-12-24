# sr cargo metadata

Run `sr cargo metadata --format-version 1 --frozen` with the [Cargo options](cargo.md).
Select features with `-F LIST` or `--features LIST`, `--all-features` and `--no-default-features`.

Read one JSON object. Match `version=1`, `workspace_root`, `workspace_members`, `workspace_default_members`, `packages` and `target_directory`.
Join `resolve.nodes` to packages by ID. Full metadata needs the reachable dependency sources.
A dependency on built files has an `artifact` object in `packages[].dependencies[]`, as in the metadata of a nightly Cargo.
The items of `resolve.nodes[].deps[].dep_kinds[]` do not name these files.

For workspace packages alone, use `--no-deps`. Expect `resolve=null`. Other format versions give `SR0004`.
