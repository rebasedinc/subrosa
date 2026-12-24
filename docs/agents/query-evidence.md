# sr query evidence

Read retained compiler facts with `sr --format json query evidence`. This locked query starts no compiler action.

Default scope is every member. Select `-p NAME` or `--workspace` and match the [target, profile and features](build-inputs.md).
`--kind KIND` selects root crates. `--mode` accepts `check` (default) or `build`.

Repeat `--fact KIND` to request specific facts.

- Defaults are `unused-externs`, `check-cfg`, `unreachable-pub`, `dead-code`, `env-reads` and `unsafe-sites`.
- Additional kinds are `loaded-externs`, `items`, `references`, `retentions` and `macro-provenance`.
- A check collects `items` and `references` after the [editor](../people/use-the-editor.md) built the fact collector of the toolchain.

Require exit 0 and `evidence` records with `schema=1` for every requested unit.
Match `unit`, `package`, `crate`, `target` and `producer` to the requested inputs.
Inspect `facts[].kind`, `coverage` and `diagnostics`. Preserve `unused` where present.

Only `complete` covers the full fact. For `partial` or `missing`, report `missing.reason`, `missing.producers` and `missing.kinds`.
If coverage is incomplete, an empty diagnostic list proves nothing.

A `missing.reason` that starts with `result: ` names the damage of the stored facts. Run `sr check` to write changed facts again.
