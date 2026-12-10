# Install sr

Install `sr` with one command, check what you installed, update it, and remove it.

GitHub Releases supplies the native `sr` executable for each supported host. Install it without Cargo or a Rust toolchain. [Supported hosts](reference/support.md#hosts)

On macOS and Linux, the installer needs `curl`, `tar`, and OpenSSH with SSH signature support. OpenSSH
checks the signature of the release. Each release download has a 120-second deadline. On Windows, the installer also accepts the OpenSSH client of Git for Windows.

A build needs a linker: Xcode Command Line Tools on macOS, a C linker on Linux, or Visual Studio Build Tools on
Windows.

## Install the latest release

1. On macOS or Linux, run the installer.

   ```sh
   curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh
   ```

   On Windows x86_64, run the installer in PowerShell.

   ```powershell
   irm https://github.com/rebasedinc/subrosa/releases/latest/download/install.ps1 | iex
   ```

2. When the installer says that its directory is not in `PATH`, put the directory on the path of this terminal.

   ```sh
   export PATH="$HOME/.local/bin:$PATH"
   ```

   ```powershell
   $env:Path = "$env:USERPROFILE\.local\bin;$env:Path"
   ```

3. Check the installed version.

   ```console
   $ sr --version
   subrosa 0.1.0 (51e683d8a6c1f0b7e2d94c35a8f6b1d07e3c9a42)
   ```

   The text in parentheses is the revision of the release, which differs for each release.

A first install prints three lines. The first line is the result of the signature check, and it ends with the
fingerprint of the [release key](#what-the-installer-checks). The second line is the checksum line of the archive.
The third line names the version, the revision, and the path of `sr`. When the directory is not in `PATH`, the
installer then prints the line that puts it there. When another `sr` comes first in `PATH`, the installer warns.

The path of step 2 lasts for this terminal. To keep it, put the same line in the startup file of your shell.

When the directory holds an `sr`, the new `sr` of the release replaces it with `sr self update`. The update keeps the
replaced executable as `sr-previous`. The replaced `sr` does not run, so an install also repairs an `sr` that cannot
start.

To install in another directory, set `SUBROSA_INSTALL` for the shell that runs the installer. In PowerShell, set
`$env:SUBROSA_INSTALL` before you run the installer.

```sh
curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh |
  SUBROSA_INSTALL="$HOME/bin" sh
```

## Install one version

Give the installer the version.

```sh
curl -fsSL https://github.com/rebasedinc/subrosa/releases/latest/download/install.sh | sh -s -- 0.1.0
```

```powershell
& ([scriptblock]::Create((irm https://github.com/rebasedinc/subrosa/releases/latest/download/install.ps1))) 0.1.0
```

## What the installer checks

The installer writes `sr` only after each of these checks passes. A failed check writes no file.

| Check | Evidence |
| --- | --- |
| The archive | Its SHA-256 has the signature of the release key, in the namespace `loadingalias/subrosa:cargo-xtask-dist-build`. |
| The version | The file `RELEASE` in the signed archive states the version. It must be the version that you gave. |
| The revision | The same file states the Git revision of the build. A second argument of the installer gives the revision that it must be. |

The release key is an Ed25519 key with this fingerprint.

```text
SHA256:tJ8Cd3aEWFm3WQuXiLyqhyb9VSo1W2c5AzXv+ZvXOXA
```

## Check and install an archive by hand

The page of each [release](https://github.com/rebasedinc/subrosa/releases) holds each archive, its `.sha256` file,
and its `.sha256.sig` file. These steps are for macOS and Linux. On Windows, the archive is a `.zip` file.

1. Enter an empty directory, and name the archive of your host. [Hosts](reference/support.md#hosts) lists each
   archive.

   ```sh
   archive=subrosa-aarch64-apple-darwin.tar.gz
   ```

2. Download the archive, its checksum, and the signature of the checksum. For one version, replace
   `latest/download` with `download/subrosa-v<version>`.

   ```sh
   for file in "$archive" "$archive.sha256" "$archive.sha256.sig"; do
     curl -fsSLO "https://github.com/rebasedinc/subrosa/releases/latest/download/$file" || break
   done
   ```

3. Check the archive against its checksum. On macOS, use `shasum -a 256 --check`.

   ```console
   $ sha256sum --check "$archive.sha256"
   subrosa-aarch64-apple-darwin.tar.gz: OK
   ```

4. Write the release key into the file `signers`.

   ```sh
   printf '%s\n' 'loadingalias ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBTKsMmaEC5lI60gBO1YhukiNOVX1DSBS3F6ryas5qhf' > signers
   ```

5. Check the signature of the checksum against the release key. The output ends with the fingerprint of the key.

   ```console
   $ ssh-keygen -Y verify -f signers -I loadingalias -n loadingalias/subrosa:cargo-xtask-dist-build \
       -s "$archive.sha256.sig" < "$archive.sha256"
   Good "loadingalias/subrosa:cargo-xtask-dist-build" signature for loadingalias with ED25519 key SHA256:tJ8Cd3aEWFm3WQuXiLyqhyb9VSo1W2c5AzXv+ZvXOXA
   ```

6. Read the release that the archive states. The line holds the version, a space, and the revision.

   ```sh
   tar -xOzf "$archive" "${archive%.tar.gz}/RELEASE"
   ```

7. Create the directory of `sr`.

   ```sh
   mkdir -p "$HOME/.local/bin"
   ```

8. Install the program.

   ```sh
   tar -xzf "$archive" -C "$HOME/.local/bin" --strip-components=1 "${archive%.tar.gz}/sr"
   ```

Then put the directory on the path, as step 2 of [Install the latest release](#install-the-latest-release) shows.

A release has the file `sha256.sum` with the checksum of each archive. Public releases also carry SLSA v1 provenance for each archive. GitHub CLI checks that the workflow `release.yml` attested the archive for the tag of the release and
from its commit. This check needs a login of GitHub CLI. Set `tag` to the tag of the release, such as
`subrosa-v0.1.0`.

```sh
commit=$(gh api "repos/rebasedinc/subrosa/commits/$tag" --jq .sha)
gh attestation verify "$archive" --repo rebasedinc/subrosa \
  --signer-workflow rebasedinc/subrosa/.github/workflows/release.yml \
  --source-ref "refs/tags/$tag" --source-digest "$commit"
```

The attestation identifies the GitHub workflow that verified the archive digests.

## Update or roll back

1. Install the latest release in place of the running `sr`. Give a version to install that release.

   ```sh
   sr self update
   ```

2. Check the installed version.

   ```sh
   sr --version
   ```

3. Restore the previous executable when you need it. Use `sr-previous self rollback` if the new executable cannot
   start.

   ```sh
   sr self rollback
   ```

The update makes the same checks as the installer, and it keeps the replaced executable as `sr-previous`.
[SR7016](reference/codes.md#sr7016-release-refused) means that a check failed, and that `sr` replaced nothing.

An older installer can leave several possible backups. SR5074 lists each path with its BLAKE3 digest or read error.
Put a trusted copy of `sr` beside the installation. Run that copy with `self update VERSION` to select a signed release.
Recovery keeps the numbered copies with a `.legacy-N` suffix. A rollback restores the executable that recovery replaced.
Repeat the same command after an interruption.

For an update with no network, put the archive of your host and its `.sha256.sig` file in one directory. Enter that
directory, and name it in the machine key `releases` ([Configuration](reference/configuration.md)).

```sh
sr --set releases="$PWD" self update
```

## Remove

Remove the executable, its backup, and the installation lock while no `sr` runs.

```sh
rm -f "$HOME/.local/bin/sr" "$HOME/.local/bin/sr-previous" "$HOME/.local/bin/.sr-install.lock"
```

```powershell
$bin = Join-Path $env:USERPROFILE '.local\bin'
'sr.exe','sr-previous.exe','.sr-install.lock' | ForEach-Object { [IO.File]::Delete((Join-Path $bin $_)) }
```

The store and the machine configuration file stay. Before you remove `sr`, `sr query config` shows the directory of
the store. [Configuration](reference/configuration.md) names the file.

Report a defect in the [issues of the repository](https://github.com/rebasedinc/subrosa/issues). Include the
version, the revision, the host, the checksum of the archive, the command, and the diagnostic code. The installer and
`sr self update` print the revision and the checksum.

## Next

- [First steps](first-steps.md)
- [Support and limits](reference/support.md)
