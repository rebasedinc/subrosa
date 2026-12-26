# sr query inventory

Run `sr query inventory FORMAT --locked` to print one JSON document. No submission occurs.

- `FORMAT` is `github`, `cyclonedx` or `spdx`. Default scope merges project locks.
  Use `--lock subrosa.lock` or another project lock for one file. Unknown names give `SR0004` (exit 2).
- With `sr --format json query inventory FORMAT --locked`, require exit 0 and one `inventory` record.
  Check `format` and `file`. A merged document names the root lock. Extract `document` as JSON for downstream tools.
- For `cyclonedx`, compare `serialNumber` to see a change. It is a hash of the document, so an unchanged lock keeps it.
- For `github`, check `GITHUB_SHA`, `GITHUB_REF`, `GITHUB_RUN_ID`, `GITHUB_WORKFLOW` and `GITHUB_JOB` against the intended run before submission.
  For reproducible timestamps, set `SOURCE_DATE_EPOCH` in Unix seconds.
- Match package identities, versions and lock scope. Use [binary evidence](audit.md) for questions about a shipped executable.
