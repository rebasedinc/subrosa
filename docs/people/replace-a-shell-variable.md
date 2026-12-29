# Replace a shell variable

Give a build the variable or the compiler flag that your shell gave to Cargo.

The code of a build gets each variable of your shell that it asks for by name, as with Cargo.
Subrosa itself reads no Cargo variable. Write such a setting in the root `subrosa.toml`.

## Code of the build reads a variable

A build script, a procedural macro, `env!` and `option_env!` get the value of your shell. When the value changes, only the code that asked builds again.
On Linux and macOS, a tool such as libclang can ask for `PWD` when the script links or loads it.
That request alone does not make the script depend on your current directory.

To give each machine the same value, write the variable in the root `[env]`. This entry comes before your shell:

```toml
[env]
APP_MODE = "fast"
APP_DATA = { path = "data" }
APP_COMMIT = { git = "revision" }
```

| Form | Value |
| --- | --- |
| Text | The same text on each machine |
| `path` | The absolute path of a file or directory below the root |
| `git = "revision"` | The commit of the checkout. Only a compile gets it, so read it with `env!` or `option_env!` |

A shell script or `make` takes its whole environment and asks for no name. Name its variable in the build script that starts it:

```rust
println!("cargo::rerun-if-env-changed=APP_MODE");
```

## A dependency asks for a credential

The warning `SR5086` names a package and a variable such as `API_TOKEN`. The code of a dependency and a procedural macro get no credential of your shell.
The build script and `env!` of your own packages get it. A macro can read it too in a crate whose own `env!` names it.

When the build needs the value, permit it in one run:

```sh
sr --set "env.API_TOKEN=\"$API_TOKEN\"" build
```

Keep secrets out of `subrosa.toml`, because Git tracks the file.

## A variable asks for a check

The error `SR4037` stops a run that could pass where Cargo fails. Use one of the two forms that it gives.

| Shell | For one run | In the root `subrosa.toml` |
| --- | --- | --- |
| `RUSTFLAGS="-D warnings"` | `--set 'lints.warnings="deny"'` | `[lints]` with `warnings = "deny"` |
| `RUSTFLAGS="--cfg loom"` | `--set 'profile.test.cfg=["loom"]'` | `[profile.loom]` with `inherits = "test"` and `cfg = ["loom"]`. Run `sr test --profile loom`. |
| `CARGO_BUILD_TARGET=TRIPLE` | `--target TRIPLE` | `default-target = "TRIPLE"` |
| `CARGO_PROFILE_DEV_PANIC=abort` | `--set 'profile.dev.panic="abort"'` | `[profile.dev]` with `panic = "abort"` |

Then remove the variable from your shell and from CI. A Cargo job of the same workflow can keep it once the manifest makes the check.

The warning `SR4004` names each variable that changes only speed or output, such as `RUSTC_WRAPPER`. Unset it.
