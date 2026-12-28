# Require a dependency audit

Enforce your dependency policy before Subrosa runs a native build or reuses earlier work.

1. From the native workspace root, run `sr audit`. It checks dependencies without building the project.
   Look for `audit only` or `required before builds`. Check the package count and the RustSec advisory snapshot.
2. Edit the root `subrosa.toml`. Add `"supply-chain"` to the existing required checks. Keep your other checks and rules.

   ```toml
   [policy]
   required = ["check", "test", "supply-chain"]

   [policy.supply-chain]
   scope = "full-lock"
   ```

   The default scope covers selected build plans. Use `full-lock` to include every locked package, also those of your `[tools]`.
3. Run `sr audit` again. Look for `full lock` and `required before builds`. Resolve findings before you build.

Some rules also affect version selection. A ban can prevent resolution even when the report says `audit only`.

## Check a refusal

1. Use a disposable copy that has a workspace build script. Add `build-scripts = []` under `[policy.supply-chain]`.
   An empty list denies all build scripts. By default, that includes workspace scripts. If you omit the list, Subrosa permits them.
2. Run `sr build --locked`. Expect `SR6020` to name the package and `build-script`, even after a successful build.

On `SR6008`, run `sr lock` first. The lock misses a dependency that a manifest names.
On `SR6019`, restore the required advisory snapshot. A refresh keeps an explicit snapshot pin.

Before you change a rule, [trace the dependency](trace-a-dependency.md).
If your team writes its own advisories, [use a private advisory database](private-advisories.md).
