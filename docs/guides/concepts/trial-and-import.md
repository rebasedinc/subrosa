# Trial, import, and export

Choose a trial to evaluate an existing project. Import it when you want native manifests to own its build configuration.

| Operation | Inputs | Changes in the checkout |
| --- | --- | --- |
| `sr build` in a Cargo trial | `Cargo.toml` and the Cargo lockfile when present | Subrosa puts trial outputs under `target/.subrosa/`. Project code can write other files. |
| `sr import --check` | The Cargo workspace | Subrosa imports and builds a private copy. The original checkout keeps its files. |
| `sr import` | The Cargo workspace | Writes native manifests and locks. Rewrites the Cargo files that the report identifies. |
| `sr export` | Native manifests and locks | Writes the Cargo representation. Reports settings that Cargo cannot express. |

## During a trial

Build, check, run, test, and generate documentation in the Cargo checkout. `sr ci --locked` also works with a committed lockfile and no shards.
Inspect the last build that scheduled actions with `sr query timings`. Use `sr why rebuild <crate>` to identify a changed input.
Generate a container build context with `sr query --view skeleton --out <dir>`. Use `sr clean` to remove this trial's outputs.
Commands that need native manifests, such as `sr fmt` and `sr query toolchain`, report `SR1010`.

## After import

Edit `subrosa.toml` and commit the native lockfiles. When a tool reads Cargo files, update them with `sr export`.
Read each export warning before returning to Cargo. For example, Cargo cannot enforce the native project's dependency policy.

## Next

- [Preview and review a migration](../migrate.md)
- [Validate an export with Cargo](../export.md)
- [Cargo command equivalents](../reference/cargo-commands.md)
