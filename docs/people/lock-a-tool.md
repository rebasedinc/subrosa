# Lock a project tool

Use the same version of a host tool in development and CI.

Start in a trusted native workspace with a current lock.

1. Run `sr add --tool ripgrep` from any member. For a library, use `sr add serde`.
2. Check `[tools]` in the root `subrosa.toml` and `[tool.ripgrep]` in `subrosa.lock`. Make sure the locked version satisfies the declaration.
3. Run `sr tool run ripgrep --locked -- --version`. Subrosa runs the locked `rg` even if another copy is on `PATH`.

Once you confirm the version, commit both files.

Run `sr install --locked` to prepare project inputs in advance. Your personal tools stay unchanged.
A Cargo-only checkout returns `SR1010`. You can [try the project](try-cargo.md) without installation.

If the package needs an explicit binary, use `sr add --tool NAME --bin BINARY` to save the choice.
Use `sr update --tool ripgrep` or `sr remove --tool ripgrep` to change only that tool.
For an offline update, run `sr update --tool ripgrep --offline`. Subrosa checks the tool against the local index.
It can reuse a verified application solution when the lock, project inputs and registry records still match.

## Link a tool version to a library

Set `wasm-bindgen-cli = { version-from = "wasm-bindgen" }` under `[tools]`.
Run `sr lock`. The lock must select exactly one version of `wasm-bindgen`.

## Use a local tool

For a package with `tools/report/Cargo.toml`, set `report = { path = "tools/report" }` under `[tools]`.
Run `sr lock`, then `sr tool run report --locked -- hello`.
Commit the source too. A local source edit can keep the same version.

## Update older scripts

Replace `sr tool install ripgrep` followed by `rg` with `sr tool run ripgrep --locked --` and the arguments.
The legacy command copies executables into a shared store directory. Project runs use the declared tool directly.
For a command across projects, [install a personal copy](install-a-tool.md).
