# sr audit

Run `sr --format json audit` to check a native workspace or supported Cargo policy without building the project.

## Choose the scope

- With no input flag, check workspace policy. Unsupported Cargo policy can stop the audit.
- `--file Cargo.lock` checks registry advisories only. It skips workspace policy and yanks.
- `--binary PATH` checks crates.io entries in a cargo-auditable inventory without executing the binary.
  Add `--link-receipt FILE` to check the signed link map and project license policy. Check `artifact` and `link_inputs`.
- `--refresh` refreshes advisory data in the store. An explicit snapshot pin takes precedence.
  Offline use requires available evidence. Never substitute an unverified archive or disable a required check.

## Enforce in a native workspace

To enforce policy before execution or reuse, add `"supply-chain"` to the root `[policy] required`. Preserve existing checks.
`[policy.supply-chain] scope` defaults to `"plans"`. Use `"full-lock"` for all locked packages.

`build-scripts` permits named packages. Omit it to permit all. An empty list permits none.
`build-scripts-workspace` defaults to true. Package bans can also affect resolution.
A standalone audit does not enforce policy on a later Cargo trial.

## Decide

Read the entire stream. Workspace success requires exit 0, no error diagnostics and a `supply-chain` record.
Read scope and enforcement from the policy. The JSON summary alone cannot establish either.

Keep `snapshot` and `packages`. `stored_bytes` counts bytes. `acquisition_us`, `parse_us` and `check_us` use microseconds.
Keep `signed_advisories` and `signed_reviews` when present.

A summary can precede a refusal. Check warnings and report the actual scope.

- `SR6008` means a lock misses a dependency of a manifest. Run `sr lock`, or update `Cargo.lock` with Cargo. Then audit again.
- `SR6019` means required evidence is unavailable or invalid. Restore trusted inputs before retrying.
- On `SR7007`, restore the missing offline input. Even [vendored sources](vendor.md) can require registry metadata for an audit.
- `SR6020` identifies a violation. Keep the package, version, rule, notes and help. Stop execution and reuse.
- `--deny-exit-code` combines error bits for advisories (1), bans (2), licenses (4) and sources (8).
  Preserve diagnostics. Exit 2 in this mode can mean a ban.

A pass covers only the checked policy and evidence. It cannot certify arbitrary code as safe.
An advisory that RustSec merged with no ID yet (`RUSTSEC-0000-0000`) gives no finding.

## Protected jobs

Require explicit authorization and a trusted signing environment. Keep signing keys out of commands and reports.
Run each job separately. Omit `--refresh` and `--deny-exit-code`. Incompatible modes give `SR0005`.

| Job | Required result |
| --- | --- |
| `--advisory-verifier PUBLISHER`, `--link-verifier PUBLISHER` or `--review-verifier AUDITOR` | Corresponding verifier record with `verifier` |
| `--publish-advisories BODY` | Signed advisory set and `advisories-published.sources` |
| `--sign-review BODY` | `signed-review.note` on stdout |
| `--binary PATH --sign-link FILE` | Receipt at `FILE` and `link-published.inputs` |
