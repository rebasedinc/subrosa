# Check for unused dependencies

See which dependencies you can remove and where you need more evidence.

1. In a native workspace, read the existing results for your package. Replace `welcome` with its name.

   ```sh
   sr query invariants -p welcome
   ```

2. If the report says `unverified`, run `sr check --locked --all-contexts`.
   Subrosa checks the feature combinations that the project declares. Repeat the query even if Subrosa reports a violation.
3. Before you edit the manifest, review each finding. A test, documentation example or feature can still need the dependency.

## Check the evidence

If you see `SR4016`, check the listed targets or contexts before you remove anything.
For `SR4019`, no required context enables the private feature. Decide whether to test it or remove it.
Set `features = "each"` in the package's `[policy]` table to check individual features.
Repeat the check before you decide what to remove.

## Review test dependencies

A `test only` suggestion means you can review a move from `[deps]` to `[test-deps]`.
A test, example or benchmark uses the dependency. Each required production compile reports it unused.
The query omits suggestions when it lacks evidence across targets, compiler versions or feature contexts.
The suggestion cannot fail a check. `sr fix` leaves the dependency in place.

For `SR4017`, review the proposed removal or move. `sr fix` can change the manifest, lock and policy.
After an edit, check the affected feature combinations and run the package tests.

## Check public visibility

Set `unreachable_pub = "warn"` under `[lints]`. Repeat the checks.
`SR4024` identifies a public item that other crates cannot reach. You still decide which reachable items belong in the API.

[Trace a dependency](trace-a-dependency.md) · [Change a dependency](change-a-dependency.md)
