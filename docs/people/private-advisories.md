# Use a private advisory database

Stop each build that uses a package version with an advisory in the private database of your team.

Subrosa downloads only the database of RustSec. A trusted job signs each other database, and each machine trusts the key of that job.
The examples use the private repository `https://github.com/acme/advisories` and the publisher name `security`.
Write your address the same way in each place, with `https://` and without `.git`.

## Prepare the database

The repository has the layout of [RustSec](https://github.com/RustSec/advisory-db), with one file `crates/PACKAGE/ID.md` for each advisory.

- An ID has the form `RUSTSEC-YYYY-NNNN` or `CVE-YYYY-NNNN`. Rename each other ID, also if cargo-deny accepts it.
  Use a number that RustSec does not reach, such as `RUSTSEC-2026-9001`.
- Set `url` in the `[advisory]` table. Each refused build shows this address.

## Sign it

A job in the private repository makes a signed set: an archive of the database, and a note with the signature.

1. Make a seed with `openssl rand -hex 32`. Save it only as the secret `SUBROSA_ADVISORY_SIGNING_KEY` of the private repository.
2. Protect the branch `main` there, because the job signs each commit of it.
3. Add this workflow to the private repository as `.github/workflows/sign.yml`:

   ```yaml
   name: Sign the advisories
   on:
     push:
       branches: [main]
     schedule:
       - cron: '17 5 * * *'
   permissions:
     contents: read
   concurrency: sign
   jobs:
     sign:
       runs-on: ubuntu-24.04
       timeout-minutes: 10
       env:
         SOURCE: https://github.com/acme/advisories
       steps:
         - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
           with:
             path: database
             persist-credentials: false
         - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
           with:
             repository: rebasedinc/subrosa
             ref: 7111785295d47628fe6aa2b56f0b8eb29369a42d # subrosa-v0.3.0
             path: subrosa
             persist-credentials: false
         - uses: rebasedinc/subrosa-action@0fd560ffa7ed429b6e816a6c69b67245d3f88355 # v0.3.0
           with:
             run: --version
         - name: Stage the commit
           run: |
             cat > digest <<'END'
             #!/bin/sh
             exec sha256sum "$2"
             END
             chmod +x digest
             mkdir signed
             subrosa/.github/stage-advisories --xtask "$PWD/digest" --directory signed \
               --publisher security --sequence "$GITHUB_RUN_NUMBER" \
               --expires "$(($(date +%s) + 7 * 86400))" \
               --source "$SOURCE" "$GITHUB_SHA" database
         - name: Sign the set
           env:
             SUBROSA_ADVISORY_SIGNING_KEY: ${{ secrets.SUBROSA_ADVISORY_SIGNING_KEY }}
           run: |
             key=$(sr audit --advisory-verifier security)
             echo "$key"
             sr --set "advisory-trust=$key 1 $SOURCE" --set "advisory-dir=$PWD/signed" \
               audit --publish-advisories "signed/proposal-$GITHUB_RUN_NUMBER"
         - uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
           with:
             name: advisories
             path: |
               signed/advisories.note
               signed/*.tar.gz
   ```

4. Copy the public key that the step `Sign the set` prints, such as `security+a3ae88cb+AZ6+HbscJAW6eHM+Lm0dJS5b7QblQAHs6L/neCQ7b4Wf`.

A set is valid for seven days, and the schedule signs it again each day.
The run number orders the sets. A machine refuses a set with a lower number than its last one.
Keep the name of the workflow file, because a renamed workflow counts from 1 again.
For a second database, add a checkout and a `--source` line. Write its address after the first one in `advisory-trust`.

## Trust it on each machine

1. Download the last set into a directory outside each project:

   ```sh
   dir="$HOME/.local/share/advisories"
   gh run download --repo acme/advisories --name advisories --dir "$dir.new" &&
     rm -rf "$dir" && mv "$dir.new" "$dir"
   ```

2. Write the key and the absolute path into the configuration file of Subrosa:

   ```toml
   advisory-trust = "security+a3ae88cb+AZ6+HbscJAW6eHM+Lm0dJS5b7QblQAHs6L/neCQ7b4Wf 1 https://github.com/acme/advisories"
   advisory-dir = "/home/me/.local/share/advisories"
   ```

   | System | File |
   | --- | --- |
   | Linux | `~/.config/subrosa/config.toml` |
   | macOS | `~/Library/Application Support/subrosa/config.toml` |
   | Windows | `%APPDATA%\subrosa\config.toml` |

   `advisory-trust` holds the key, the lowest run number that this machine accepts, and the address of each signed database.

In a CI job, do both steps before `sr`, with a directory such as `$RUNNER_TEMP/advisories`.
Set `GH_TOKEN` to a token that can [read the artifacts](https://docs.github.com/en/rest/actions/artifacts) of the private repository.

## Require it in the project

1. Edit the root `subrosa.toml`. `sr import` writes `advisory-sources` from the `db-urls` of your `deny.toml`.
   It leaves out an `ssh://` address. Write the `https://` form of that one yourself.

   ```toml
   [policy]
   required = ["check", "test", "supply-chain"]

   [policy.supply-chain]
   scope = "full-lock"
   advisory-sources = ["https://github.com/acme/advisories"]
   ```

2. Run `sr audit`. Look for `required before builds`.
   In `sr --format json audit`, `signed_advisories` holds the publisher and the number of the set, such as `security 5`.

## When an advisory stops a build

A new advisory also stops a build that passed before:

```text
error[SR6020]: package `cfg-if 1.0.1` violates `RUSTSEC-2026-9001`
```

1. Run `sr update --advisory RUSTSEC-2026-9001`. It takes the smallest version with the fix.
2. If Git tracks `Cargo.lock`, run `sr export`. The full lock includes this file.
3. Build again.

If no version has a fix, remove the package. To accept the risk until a date, add an exception to `[policy.supply-chain]`:

```toml
exceptions = [{ rule = "RUSTSEC-2026-9001", package = "cfg-if", reason = "We do not use this macro branch", expires = 2027-01-31 }]
```

## When a machine refuses the set

Each of these messages has the code `SR6019`:

| Message | Correction |
| --- | --- |
| `the project requires signed advisory sources` | Set `advisory-trust` and `advisory-dir` on this machine. |
| `the machine has not approved advisory source` | Write the same address in `advisory-sources` and in `advisory-trust`. |
| `the signed advisory set is stale` or `rolls back` | Download the last set. If it is old too, check the signing job. |
| `raise the trusted sequence floor` | The job has a new seed. Write its new key, and its first run number in place of `1`. |
