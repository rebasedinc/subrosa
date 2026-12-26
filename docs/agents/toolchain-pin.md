# sr toolchain pin

Preview `sr --format json toolchain pin CHANNEL --plan` in a native project with a complete `subrosa.lock`.

Accept an exact release, `stable`, `beta`, `nightly` or `nightly-YYYY-MM-DD`.
The lock holds one dated release of a channel that moves.
The plan can fetch metadata. Use `--offline` for local inputs only.
Require exit 0 and `rust-change.plan=true`. Review `channel`, `release`, nullable `previous` and `path`.

After approval, omit `--plan`. Subrosa installs the compiler before editing `subrosa.toml` and `subrosa.lock`.
Require `plan=false`. Check both files, the selected compiler and project tests.
On `SR6007`, inspect the project lock. Resolve the missing lock separately before changing compilers.
