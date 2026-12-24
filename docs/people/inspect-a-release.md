# Inspect a crate before publishing

See which files a consumer gets and whether the crate builds outside your workspace.

1. Select a native package that permits publication. Review its version, description and license or license file.
   Replace `greet` with the package name. If it lists several registries, add `--registry NAME` to both commands.
2. Run `sr package -p greet --list`. This step writes no archive.
   Review the generated `Cargo.toml`, source files and any required data.
3. Run `sr package -p greet`. Look for `Verified` and the archive path under `target/package/`.
   Subrosa builds the packaged crate as a dependency with its default features.

On `SR4011`, replace the dependency that no registry can hold. A dependency with `artifact` uses built files of another package.
Add those files to your package and read them from its directory.

On `SR4013`, check for a file, feature or patch that only the workspace provides.
Fix the package and verify it again before you [publish](publish-a-crate.md).

## Record the dependencies

Run `sr query inventory cyclonedx --locked > ../dependencies.json` to save the packages from the project locks.
Use `spdx` or `github` if your scanner needs another format.
This inventory describes the locks. It cannot tell you which code the linker included in a binary.
