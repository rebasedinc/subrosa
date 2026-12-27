# sr doc

Generate Rust API documentation with `sr --format json doc --locked` and the [shared options](build-inputs.md).

By default rustdoc documents root crates and linked libraries. `--no-deps` limits documentation to roots.
`--document-private-items` includes private root items. `--open` launches the first root page after success.
With no feature option, each page has the features that `[package.metadata.docs.rs]` of its package selects: `features`, `all-features` and `no-default-features`.
So a local page equals the page on docs.rs. An option such as `--features` replaces the table. Subrosa reads no other key of it.
One request documents the crates of one compiler. `SR4027` names each root crate of a lock domain with another one.
Select such a package with `-p`.
`--plan` prints the plan without executing it. Add `--explain` to inspect inputs.

Require exit 0 and verify the requested pages. For a native host build, check `target/doc/CRATE/index.html`.
Compiler unit counts can both be zero while rustdoc runs. Serialize publication to one worktree's doc output.
Run [sr test](test.md) with `kind:doctest` separately for examples.
