# Publish a crate

You cannot change the bytes of a published version.

1. [Inspect the archive](inspect-a-release.md) and commit each change. Confirm the registry and every package in the release.
   Subrosa can publish workspace dependencies before the package you select.
   Configure credentials in the release job. Keep tokens out of command lines.
2. Run `sr publish -p greet --registry local` with your package and registry names.
3. Expect `Published` followed by `Indexed` for each package. `Present` means that the registry holds the same files already.
   Before you release a dependent package, confirm the version and checksum.

## If the version is missing or different

- `SR7011` means the outcome is unknown. Check the index. Retry the unchanged release once the registry responds.
  Subrosa checks the index before it sends the archive.
- `SR7012` can appear after a successful upload. Wait for the index before you continue.
- `SR7009` means that the registry holds other files at this version. Before you choose a new version, inspect the existing release.
- `SR4035` means that a file of the archive differs from the commit. Commit it, or leave it out. Then publish again.

## Withdraw a version

A [yank](https://doc.rust-lang.org/cargo/commands/cargo-yank.html) keeps the archive available to existing locks and excludes it from new resolutions.

1. Confirm the registry, package and version. Run `sr yank greet@0.1.0 --registry local` with those values.
2. Look for the yanked version in the index. If you made a mistake, repeat the command with `--undo`.
   Confirm the change in the index.
