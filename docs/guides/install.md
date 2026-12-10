# Install

Install `sr` with one command. You need no Rust toolchain and no login.

`sr` runs on macOS (Apple Silicon), Linux x64 and ARM64, and Windows x64. The installer needs `curl`, `tar`, and
OpenSSH. To build a project, you also need a linker: Xcode Command Line Tools on macOS, a C linker on Linux, or
Visual Studio Build Tools on Windows.

## Install the latest release

On macOS or Linux:

```sh
curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://github.com/rebasedinc/subrosa/releases/latest/download/install.ps1 | iex
```

The installer puts `sr` in `~/.local/bin` (`%USERPROFILE%\.local\bin` on Windows). Its last line names the version,
the revision, and the path. If the directory is not on your `PATH`, the installer prints the line to add.

Check the result:

```sh
sr --version
```

> **Note:** Intel Macs, Windows on Arm, and other hosts have no release. On them, the installer stops with
> `this host has no release of sr`.

To install in another directory, set `SUBROSA_INSTALL`. If `sr` is already installed, the installer updates it and
keeps the old executable as `sr-previous`.

## Install one version

Give the version to the installer. Add the revision as a second argument to require that exact build.

```sh
curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh -s -- 0.1.0
```

```powershell
& ([scriptblock]::Create((irm https://github.com/rebasedinc/subrosa/releases/latest/download/install.ps1))) 0.1.0
```

## What the installer checks

The installer writes `sr` only after these checks pass. A failed check writes no file.

1. The SHA-256 of the archive has the signature of the release key.
2. The archive states the version that you asked for.
3. If you gave a revision, the archive states that revision.

The fingerprint of the release key is `SHA256:tJ8Cd3aEWFm3WQuXiLyqhyb9VSo1W2c5AzXv+ZvXOXA`.

## Check an archive by hand

Each [release](https://github.com/rebasedinc/subrosa/releases) lists each archive with its `.sha256` and
`.sha256.sig` files. On macOS or Linux, run this in an empty directory. Set `archive` to the file for your host.

```sh
archive=subrosa-aarch64-apple-darwin.tar.gz
base=https://github.com/rebasedinc/subrosa/releases/latest/download
for file in "$archive" "$archive.sha256" "$archive.sha256.sig"; do curl -fsSLO "$base/$file" || break; done
sha256sum --check "$archive.sha256"   # on macOS: shasum -a 256 --check
printf '%s\n' 'loadingalias ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBTKsMmaEC5lI60gBO1YhukiNOVX1DSBS3F6ryas5qhf' > signers
ssh-keygen -Y verify -f signers -I loadingalias -n loadingalias/subrosa:cargo-xtask-dist-build \
  -s "$archive.sha256.sig" < "$archive.sha256"
mkdir -p ~/.local/bin && tar -xzf "$archive" -C ~/.local/bin --strip-components=1 "${archive%.tar.gz}/sr"
```

The signature check ends with the fingerprint above. Each public release also has SLSA provenance. To check it, log
in to GitHub CLI and set `tag`, such as `subrosa-v0.1.0`:

```sh
commit=$(gh api "repos/rebasedinc/subrosa/commits/$tag" --jq .sha)
gh attestation verify "$archive" --repo rebasedinc/subrosa \
  --signer-workflow rebasedinc/subrosa/.github/workflows/release.yml \
  --source-ref "refs/tags/$tag" --source-digest "$commit"
```

## Update and roll back

```sh
sr self update          # install the latest release
sr self update 0.1.1    # install one version
sr self rollback        # restore the previous executable
```

The update makes the same checks as the installer. It keeps the replaced executable as `sr-previous`. If a check
fails, `sr` replaces nothing and reports `SR7016`. If the new `sr` does not start, run `sr-previous self rollback`.

To update with no network, put the archive for your host and its `.sha256.sig` file in one directory. In that
directory, run `sr --set releases="$PWD" self update`.

## Remove

Delete `sr`, its backup, and the install lock while no `sr` runs:

```sh
rm -f ~/.local/bin/sr ~/.local/bin/sr-previous ~/.local/bin/.sr-install.lock
```

```powershell
$bin = Join-Path $env:USERPROFILE '.local\bin'
'sr.exe','sr-previous.exe','.sr-install.lock' | ForEach-Object { [IO.File]::Delete((Join-Path $bin $_)) }
```

This keeps the store and the machine configuration. Before you remove `sr`, run `sr query config` to see where the
store is.

## Next

- [Try it on a Cargo project](first-steps.md)
- [Support and limits](reference/support.md)
