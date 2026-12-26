# sr package

Inspect a native crate with `sr --format json package -p NAME --list`. Omit `--list` to write and verify the archive.

- `-p` or `--package` selects a member. Default is the current member, otherwise publishable members.
  Select `--registry NAME` when `publish` lists several. Check all included workspace dependencies.
- Require a version, description and `license` or `license-file`. Inspect files read by the crate and build.
  With `include`, inspect the selection plus declared readme and license file.
- `--list` emits `file` records with `package`, `path`, nullable `source` and `reason`. Expect `package.archive=null` and `verified=false`.
- For a release, require exit 0 and `package.verified=true` for each archive under `target/package/`.
  Check `name`, `version`, `archive`, `sha256`, `files`, `bytes` and `compressed`. `--no-verify` skips the consumer build.
- Stop on a failed compile (`SR5003`), missing metadata (`SR1004`), registry selection (`SR4010`), unsupported dependencies (`SR4011`), invalid files (`SR4012`) or consumer failure (`SR4013`).
  Check default features and workspace-only inputs. Review omitted test dependencies (`SR4011`, `SR4014`) before [publication](publish.md).
- No registry holds a dependency on built files (`artifact`). A normal or build dependency of this kind stops the archive with its manifest and line (`SR4011`).
  Add the built files to the package and read them from its directory. A test dependency of this kind leaves the archive with a warning.
