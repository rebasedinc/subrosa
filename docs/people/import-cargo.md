# Import a workspace by hand

Migrate a Cargo workspace in a separate commit that you can revert.

Start on a clean branch with a trusted workspace and a tracked `Cargo.lock`.
Use the same features, profiles and targets throughout.

1. Record the original artifacts and named test results. Include ignored tests and doctests.

   ```sh
   cargo build --workspace --locked
   cargo test --workspace --locked
   ```

2. Run `sr import --check`. Subrosa builds a private copy, but build scripts still run.
   Resolve unsupported settings and [compare the trial](try-cargo.md) with Cargo.
3. The import can rewrite Cargo files. If you accept the differences, run `sr import`.
   Inspect the new `subrosa.toml` files and `subrosa.lock`. Review tracked changes with `git diff`.
   An audit exception with no date ends 90 days after the import. `SR3003` names each one. Set its reason and date.
4. Check the imported workspace.

   ```sh
   sr build --workspace --locked
   sr check --workspace --locked
   sr test --workspace --locked
   ```

5. Compare the artifacts and each named result. Before you merge, [verify the Cargo export](check-cargo-export.md).

Keep the migration in a separate commit. To undo it, revert that commit and repeat the original Cargo checks.

## What happens to Make recipes?

`SR3011` names a `Makefile` with a direct Cargo recipe. Import leaves the recipe unchanged.
Check which programs it builds and which tests load those programs. Keep the recipe until the tests pass with the replacement.

## Why does a patch look unused?

`SR6013` means no matching dependency selected the patch. Check the package, registry and version in the workspace that declares it.
An independent workspace such as `fuzz/` uses its own patches. It need not use the root patch.
