# sr toolchain update

Preview `sr --format json toolchain update --plan` in a native workspace with a current lock.
This updates stable, beta or nightly within the channel. It preserves locked dependency versions.

Require exit 0 and `rust-change.plan=true`. Compare `previous` with `release` and review `channel` and `path`.
The plan can fetch metadata. Use `--offline` for local inputs only.
After approval, omit `--plan`. Require `plan=false`, inspect `subrosa.lock` and repeat the project checks.

For the [personal fallback](toolchain-default.md), use `sr --format json toolchain update --user --plan` from any directory.
Review the same fields. Omit `--plan` to switch after preparation. Keep project locks and rustup unchanged.
On `SR2001`, select a user channel first or replace an exact user pin with `sr toolchain default CHANNEL`.

For an exact project release or dated nightly (`SR2001`), use a separate `sr toolchain pin` plan.
On `SR2004`, stop and report the proposed downgrade.
