# Trial and import

A Cargo project runs as a trial. An import writes the native manifests. An export writes the Cargo files back.

## Trial

In a Cargo project with no `subrosa.toml`, `sr` reads `Cargo.toml` and `Cargo.lock` and changes neither. It keeps its
outputs in `target/.subrosa/`. These commands run: `sr check`, `sr build`, `sr test`, `sr run`, `sr doc`, `sr clean`,
and `sr ci` without shards. Other project commands stop with `SR1010`. `sr clean` removes the trial outputs.
[Try it on a Cargo project](../first-steps.md)

## Preview

`sr import --check` imports into a private copy, builds it once, and names each setting that does not import as
written. It writes nothing in your checkout.

```console
$ sr import --check
Finished import check in 1.45s · 2 manifests and 2 locks, not written · 3 unsupported, 5 at a boundary, 6 native facilities
```

## Import

`sr import` writes `subrosa.toml` and `subrosa.lock` beside the Cargo files. It also writes its export over
`Cargo.toml` and `Cargo.lock`, so Cargo still builds the project. After the import, `subrosa.toml` is the source.
`sr ci` fails while a tracked Cargo file differs from its export. [Migrate from Cargo](../migrate.md)

## Export

`sr export` writes `Cargo.toml` for the root and each member, `Cargo.lock`, and `rust-toolchain.toml` when the
project selects a channel. Stock Cargo builds the result with `--locked`. `SR3012` names each native setting that the
Cargo files cannot hold, such as `[policy]` and `[test]`. [Return to Cargo](../export.md)

## Next

- [Projects and locks](projects-and-locks.md)
