# sr package

Inspect a native crate with `sr --format json package -p NAME --list`. Omit `--list` to write and verify the archive.

- `-p` or `--package` selects a member. Default is the current member, otherwise publishable members.
  Select `--registry NAME` when `publish` lists several. Check all included workspace dependencies.
- Require a version, description and `license` or `license-file`. Inspect files read by the crate and build.
- The archive takes each file below the package that Git tracks or does not ignore. It leaves out hidden files and other packages.
  `include` and `exclude` of `[package]` hold patterns of a `.gitignore`. With `include`, the archive takes only the files that a pattern names, also ignored or hidden ones.
  `exclude` removes files from either selection. The declared readme and license file always enter.
- `--list` emits `file` records with `package`, `path`, nullable `source` and `reason`. Expect `package.archive=null` and `verified=false`.
  `reason` is `default`, `include`, `readme`, `license` or `generated`. Each published file needs a look, because a registry keeps it forever.
- `SR4035` stops the command when a file of an archive differs from the commit. Commit the file, or leave it out.
  `--allow-dirty` permits the difference and warns. Use it only with approval. `--list` warns in place of an error.
  With no commit of a Git repository, each file of the directory enters, and `SR4035` warns that no commit names the archive.
- `SR4036` warns when an archive raises a requirement of the manifest to the version of the lock, and gives the reason.
  Without it, each feature set of `[policy] features` passed a check with the lowest permitted versions.
  With no such key, the check takes all features at once. `--no-verify` makes no check, so it raises each requirement.
- For a release, require exit 0 and `package.verified=true` for each archive under `target/package/`.
  Check `name`, `version`, `archive`, `sha256`, `files`, `bytes` and `compressed`. `--no-verify` skips the consumer build.
- Stop on a failed compile (`SR5003`), missing metadata (`SR1004`), registry selection (`SR4010`), unsupported dependencies (`SR4011`), invalid files (`SR4012`) or consumer failure (`SR4013`).
  Check default features and workspace-only inputs. Review omitted test dependencies (`SR4011`, `SR4014`) before [publication](publish.md).
  With `--list`, an unsupported dependency gives a warning, and the files still come.
- No registry holds a dependency on built files (`artifact`). A normal or build dependency of this kind stops the archive with its manifest and line (`SR4011`).
  Add the built files to the package and read them from its directory. A test dependency of this kind leaves the archive with a warning.
