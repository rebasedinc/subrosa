# sr toolchain default

Preview `sr --format json toolchain default CHANNEL --plan`. No checkout is necessary.

Choose `stable`, `beta`, `nightly`, an exact release or `nightly-YYYY-MM-DD`. A plan can fetch metadata.
Check `rust-change.plan=true`, `channel`, `release`, nullable `previous` and `path`.
With approval, omit `--plan`. Require exit 0 and `plan=false`. Check the [inventory](toolchain-list.md) outside a workspace.

The user fallback stores the channel and exact release. An explicit selection takes precedence, then the project, then the fallback.
It leaves rustup and parent shells unchanged. Use [sr toolchain update --user](toolchain-update.md) for a moving channel.
