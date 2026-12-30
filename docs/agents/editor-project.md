# sr editor project

Load the rust-analyzer project for a file or directory in a trusted native workspace.

Use `sr editor project [PATH]` for rust-analyzer. The default is the current directory.
Stdout carries one `finished` or `error` reply. Check stderr for action failures.

Use `sr --format json editor project [PATH]` for agents.
Require exit 0 and a `project` record. Match `buildfile` to the expected manifest.
Inspect `project.crates`, `sysroot` and `sysroot_src` inside the project object.
The project holds the crates of one compiler, that of the package at the path.
Project discovery runs build scripts and builds procedural macros. It omits paths to programs that only a test request places.
Use [sr test](test.md) to prepare and run those tests.

Keep `rustc` and `diagnostic` records. A usable graph can contain failed actions.
Use [sr editor check](editor-check.md) to check the file.

On `SR1010`, find the native workspace. On `SR2005` for missing `rust-src`, check the selected toolchain and matching sources.
