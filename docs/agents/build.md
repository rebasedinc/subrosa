# sr build

Produce artifacts with `sr --format json build --locked` and the [shared options](build-inputs.md).

- `--kind KIND` selects a root crate kind. Defaults include libraries and binaries.
- `--deps` builds third-party units only. `--since REV` limits work to affected units. Use `REV...` for the merge base.
- Use `--message-format json` for tools that expect Cargo compiler messages.
- `--verify-reuse` runs each reused unit again. Apply [the verification rules](build-inputs.md).
- `--plan` lists units and actions without running them. `--explain` adds feature causes, requirements, keys and environment.
  Match `action.unit` to `unit.index`. Redact sensitive inputs. A plan gives no evidence of execution or reuse.

When the build runs, match `build` and each requested `artifact` by `crate`, `kind`, `profile`, `target` and `path`.
For `aarch64-unknown-linux-gnu.2.17`, expect `artifact.target=aarch64-unknown-linux-gnu` and the full suffixed target in `artifact.path`.

When Rust publishes no library for a target, the first build makes `core` and `alloc` from `rust-src` in the store.
On `SR5003` with the note that a crate needs `std`, change its features or the target. Add no Cargo flag.

On `SR4031`, inspect the baseline, linker and SDK. For a chip, inspect its linker script. Never silently drop the suffix.
An Android link preview needs a linker. Set `ANDROID_NDK_HOME` to the local NDK. A metadata check can pass without it.

Verify the expected file before use. On `SR4003`, check the package name.
For a miss, inspect [sr why rebuild](why-rebuild.md) before another operation replaces the record.
