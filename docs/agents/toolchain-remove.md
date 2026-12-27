# sr toolchain remove

Preview removals before deleting any managed installation. Use one selector.

- `sr --format json toolchain remove --unused --plan` excludes selected installations and known workspace owners.
- `sr --format json toolchain remove ID --plan` can target a workspace's compiler. Review all owners first.
  Add `--component NAME` or `--target TRIPLE` to remove an installed optional component or non-host target.
  A custom toolchain is one archive, so both options give `SR0004` for it. Remove the whole installation.

Require exit 0 and `rust-removal.plan=true`. Check each item's `path`, `workspaces`, `remove` and nullable `reason`.
Inspect `components`, `targets`, nullable `replacement`, reclaimable `bytes` and `shared` item count.
Check for borrowed, retained, active and [user default](toolchain-default.md) installations before expecting removal.

After approval, omit `--plan`. Require `plan=false` and compare the decisions with the plan.
Check the remaining inventory. Exit 0 alone does not prove removal.
