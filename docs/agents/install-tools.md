# sr install

Name a package for a personal install. Omit the name to prepare a native checkout.

## Personal

1. Preview `sr --format json install NAME[@REQUIREMENT] [--bin BINARY] --plan` anywhere. The default requirement is `*`.
   `--locked` is invalid (`SR0005`). This uses user policy and a separate solution. Checkout settings and locks do not apply.
2. Check `tool-plan` for `scope=user`, `package` and `requirement`.
   For `effect=install`, inspect `acquisition`. Expect `version=resolve` and, without `--bin`, `bin=default`.
   For `effect=unchanged`, match the verified [receipt](tool-list.md).
3. With approval, omit `--plan`. The build takes the release profile of the package, as `cargo install` does. Require exit 0 and `installed-tool.effect=install` or `unchanged`.
   Check the receipt. The executable survives cache removal. Shell profiles stay unchanged.

## Checkout

Run `sr --format json install --locked --plan`. A missing `subrosa.lock` stops the preview (`SR6008`).
Expect `tool-plan` with `scope=workspace` and `effect=fetch` for the lock.
Check one `effect=build` per declared tool using the [tool plan fields](tool-run.md). Save binary choices with [sr add](add.md).

Omit `--plan` to [fetch inputs](fetch.md) and build the tools. Without `--locked`, resolution can change project locks.
Require exit 0, a `fetch` record and `installed-tool` with `scope=workspace` and `effect=prepared` per tool. No personal names change.
On `SR1001`, locate the checkout. On `SR1010`, use a [Cargo trial](cargo-trial.md) without converting the project.
