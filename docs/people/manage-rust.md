# Manage Rust toolchains

See which compiler a project uses, change its Rust version or free disk space.

## Which compiler runs?

Run both commands in the project directory.

```sh
sr toolchain list --offline
sr toolchain run rustc -- --version
```

Look for `selected` in the list. A borrowed installation belongs to rustup or another local owner.
Subrosa can download a missing compiler into its own store. Your shell keeps its default.

## Install Rust

Run `sr toolchain install` for the project or `sr toolchain install stable` for the stable channel.
Add `--target wasm32-unknown-unknown` to include that target's standard library.

Use `sr toolchain default stable` to set a personal fallback. You can specify a channel outside a checkout.
The fallback stays at that release until you update it.
Preview with `sr toolchain update --user --plan`. Omit `--plan` to apply the update.

Subrosa prefers an explicit compiler, then the project selection, then your fallback.

## Change a project's compiler

Start in a Subrosa project with a current `subrosa.lock`. A preview can fetch release metadata.

1. For stable, beta or nightly, preview the update with `sr toolchain update --plan`.
   For an exact version, run `sr toolchain pin 1.100.1 --plan`.
2. Review the release. Run the same command without `--plan` to apply it.
3. Review `subrosa.toml` and `subrosa.lock` together. Run your project tests.

The compiler update keeps locked package versions.

## Free space

1. Run `sr toolchain remove --unused --plan`. Review the paths and reclaimable bytes.
2. To keep a managed installation offline, run `sr toolchain keep ID` with its ID from the list.
3. Review the plan again. If the list is correct, run `sr toolchain remove --unused`.

Use `sr toolchain keep ID --release` to let Subrosa collect that installation again.
