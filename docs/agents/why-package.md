# sr why package

Use `sr --format json why package NAME` to explain a dependency version in a native lock.

Read every `why` record. Keep `file`, `identity`, `version`, `paths`, `required` and `reasons`.
Separate records by lock and identity. A package can have multiple versions and paths.
`paths` holds the shortest paths from a member, at most 8. A path that only a test needs is there when no other one exists.

Require exit 0 and a record for the intended dependency. `SR6012` means no lock record matches the name.
A workspace member alone needs no dependency version record. Use [sr why feature](why-feature.md) for feature selection.
