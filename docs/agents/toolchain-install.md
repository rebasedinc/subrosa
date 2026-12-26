# sr toolchain install

Preview `sr --format json toolchain install [CHANNEL] [--component NAME] [--target TRIPLE] --plan`.

Omit `CHANNEL` for the project's compiler and components. An explicit version, `stable`, `beta`, `nightly` or `nightly-YYYY-MM-DD` works outside a checkout.
A target adds its standard library. A plan can fetch metadata. `--offline` requires local inputs.

Require exit 0 and `rust-change.plan=true`. Review `channel`, `release`, nullable `previous` and destination `path`.

After approval, omit `--plan` to install into the machine store. Require `plan=false` and verify the inventory.
Installation keeps the project channel and shell default. Set a [personal fallback](toolchain-default.md) separately.
On `SR7007`, report the missing input and preserve offline mode.
