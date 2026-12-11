# Terms

Use these definitions when you read a build summary or a manifest.

| Term | Meaning |
| --- | --- |
| action | One step of the work: a compile, a build-script run, or a test run. |
| admission | The service that shares the CPU slots and memory of the machine among commands. |
| Cargo project | A project that has `Cargo.toml` and no `subrosa.toml`. `sr` runs it as a trial. |
| context | The role, target, profile, features, and toolchain of a unit. |
| domain | Members of a workspace that share one lock and one dependency policy. |
| export | Writing `Cargo.toml` and `Cargo.lock` from the native files. |
| import | Writing `subrosa.toml` and `subrosa.lock` from the Cargo files. |
| lock | The `subrosa.lock` of a domain. The workspace lock (`SR5048`) is a different thing and keeps its full name. |
| machine | The host that runs `sr`, with its user configuration. |
| member | A package that the root manifest lists in `members`. |
| native project | A project with `subrosa.toml` files. |
| package | The unit of versioning, with one manifest. |
| policy | The rules of the root `[policy]` table. |
| profile | A named set of compiler settings, such as `dev` or `release`. |
| release | A version of `sr`. A version of Rust is a Rust release. |
| result | The verified outputs of an action. |
| reuse | Using an earlier result after Subrosa checks its inputs. |
| reused pass | A passed test that Subrosa reused instead of running it again. |
| shard | The part of a CI plan that one job runs. |
| store | The directory on each machine that holds toolchains, sources, and results. |
| target | A target triple, such as `x86_64-unknown-linux-gnu`. The `target/` directory keeps its full name. |
| team store | Signed results that protected CI shares with other machines. |
| toolchain | The Rust release and components that the lock records. |
| trial | Running `sr` on a Cargo project without importing it. |
| unit | One crate in a build context. The build summary counts compiled and reused actions. |
| worktree | A git worktree directory. |

## Next

- [How a build works](how-subrosa-works.md)
