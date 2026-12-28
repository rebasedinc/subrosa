# Inspect a crate before publishing

See which files a consumer gets and whether the crate builds outside your workspace.

1. Select a native package that permits publication. Review its version, description and license or license file.
   Replace `greet` with the package name. If it lists several registries, add `--registry NAME` to both commands.
2. Run `sr package -p greet --list`. This step writes no archive.
   Review the generated `Cargo.toml`, source files and any required data.
   The list holds each file that Git tracks or does not ignore, without the hidden ones.
   To select other files, [set `include` or `exclude`](#select-the-files).
3. Commit your changes. Subrosa stops when a file of the archive differs from the commit (`SR4035`).
4. Run `sr package -p greet`. Look for `Verified` and the archive path under `target/package/`.
   Subrosa builds the packaged crate as a dependency with its default features.

On the warning `SR4036`, the package does not build with a lower version that its manifest permits.
The archive then requires the version of the lock. Write that version in the manifest, or correct the package.
If two features exclude each other, name the [feature sets](run-ci.md#check-and-test-optional-features) that build.

On `SR4011`, replace the dependency that no registry can hold. A dependency with `artifact` uses built files of another package.
Add those files to your package and read them from its directory.

On `SR4013`, check for a file, feature or patch that only the workspace provides.
Fix the package and verify it again before you [publish](publish-a-crate.md).

## Select the files

A registry keeps each file forever. Name what a consumer needs, with the patterns of a `.gitignore`:

```toml
[package]
name = "greet"
include = ["/src", "/README.md", "!/src/fixtures"]
```

| Key | Effect |
| --- | --- |
| `include` | The archive takes only what a pattern names, also a file that is hidden or that Git ignores. |
| `exclude` | The archive leaves out what a pattern names. |

The readme and the license file of the manifest always enter. Run step 2 again after a change.

## Record the dependencies

Run `sr query inventory cyclonedx --locked > ../dependencies.json` to save the packages from the project locks.
Use `spdx` or `github` if your scanner needs another format.
This inventory describes the locks. It cannot tell you which code the linker included in a binary.
