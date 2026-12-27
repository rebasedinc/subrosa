# Replace a shell variable

Give a build the variable or the compiler flag that your shell gave to Cargo.

Subrosa reads no Cargo variable, and a build gets no other variable of your shell in silence. So each machine builds the same project.
Write what the build needs in the root `subrosa.toml`.

## Code of the build reads a variable

The warning `SR5086` names a shell variable that a build script or a compile read. Subrosa gave it no value.
Session variables such as `TERM` and `USER` give no warning.

1. Write the variable in the root `[env]`:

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

2. Build again. Expect no warning for the variable.

If each machine needs its own value, name the variable in the build script of your package.
The script then gets the value of your shell and runs again when it changes.

```rust
println!("cargo::rerun-if-env-changed=APP_MODE");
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
