# Build facts

This page tells how build-time code reads the facts of its action.

Subrosa sets `RUST_BUILD_FACTS` for build-time code. The variable names a JSON file with the facts of the action, which
its key holds: the package, the unit, each direct dependency, and the closure.

Build-time code is a build script, or a proc macro that a compile runs. A compile that runs no proc macro gets no
`RUST_BUILD_FACTS`. Cargo does not set the variable.

## The file

The file holds one JSON object. Each path is absolute.

| Field | Type | Value |
| --- | --- | --- |
| `version` | number | The version of the format: `1`. |
| `root` | string | The root directory of the project. |
| `target_dir` | string | The `target` directory of the root. |
| `package.name` | string | The name of the package of the action. |
| `package.version` | string | The version of the package. |
| `package.manifest_dir` | string | The directory of the package. |
| `package.edition` | string or `null` | The edition of the crate. A run of a build script gives `null`. |
| `package.rust_version` | string or `null` | The `rust-version` of the package. |
| `unit.crate` | string or `null` | The name of the crate. A run of a build script gives `null`. |
| `unit.kind` | string | The kind of the crate, such as `lib` or `bin`. A run of a build script gives `custom-build`. |
| `unit.target` | string | The target of the unit. |
| `unit.host` | string | The target of the host. |
| `unit.features` | array of strings | The features of the package in this unit, sorted. |
| `dependencies` | array of objects | Each Rust library that the crate or the build script links directly, sorted by name. |
| `dependencies[].name` | string | The name that the code uses. |
| `dependencies[].package` | string | The name of the package. |
| `dependencies[].version` | string | The version of the package. |
| `dependencies[].source` | string or `null` | The source of the package, such as `registry+<url>`. A path package gives `null`. |
| `dependencies[].manifest_dir` | string | The directory of the package. |
| `dependencies[].features` | array of strings | The features of the dependency in this build, sorted. |
| `closure` | array of strings | Each package of the libraries that the unit links, as `<name>@<version>`, sorted. |

This file comes from the build script of a package `facts`, which has one build dependency.

```json
{
  "version": 1,
  "root": "/private/tmp/sr-guides/facts",
  "target_dir": "/private/tmp/sr-guides/facts/target",
  "package": {
    "name": "facts",
    "version": "0.0.0",
    "manifest_dir": "/private/tmp/sr-guides/facts",
    "edition": null,
    "rust_version": null
  },
  "unit": {
    "crate": null,
    "kind": "custom-build",
    "target": "aarch64-apple-darwin",
    "host": "aarch64-apple-darwin",
    "features": []
  },
  "dependencies": [
    {
      "name": "serde_json",
      "package": "serde_json",
      "version": "1.0.154",
      "source": "registry+https://github.com/rust-lang/crates.io-index",
      "manifest_dir": "/private/tmp/sr-guides/store/src-v1/serde_json-1.0.154-e7e9cc8b1b85264074fbcc02a88680c4",
      "features": ["default", "std"]
    }
  ],
  "closure": ["itoa@1.0.19", "memchr@2.8.3", "serde_core@1.0.229", "serde_json@1.0.154", "zmij@1.0.23"]
}
```

## The reader

Subrosa supplies no reader crate. Read the file with a JSON parser. Read the variable with `std::env::var_os`, and
handle its absence, because Cargo does not set it.

The key of the action holds each fact of the file. A change of a fact runs the action again. A change that the file
does not show, such as an edit of another member, does not.

1. Add the parser as a build dependency. This excerpt shows the first line.

   ```console
   $ sr add --build serde_json
   subrosa.toml: set build-deps.serde_json = "1.0.154"
   ```

2. Read the file in `build.rs`. This script names each build dependency in a warning.

   ```rust
   use std::{env, error::Error, fs};

   fn main() -> Result<(), Box<dyn Error>> {
       // Cargo sets no `RUST_BUILD_FACTS`. Read its `CARGO_*` variables in place of the file.
       let Some(path) = env::var_os("RUST_BUILD_FACTS") else {
           return Ok(());
       };
       let facts: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
       for dependency in facts["dependencies"].as_array().into_iter().flatten() {
           println!("cargo::warning={} {}", dependency["package"], dependency["version"]);
       }
       Ok(())
   }
   ```

3. Build the package.

   ```console
   $ sr build
   warning: facts@0.0.0: "serde_json" "1.0.154"
   build        passed    1.03s  2 units compiled · 12 units reused
   ```

## Cargo queries that Subrosa answers

Build scripts can call `$CARGO metadata --format-version 1`. Each node in `resolve.nodes` lists its active features.
The answer follows the requested `--features`, `--all-features`, and `--no-default-features` switches across workspace members.
Use `--no-deps` for package declarations alone. That request returns `null` for `resolve`.

Use `$CARGO locate-project` to find the package manifest. Add `--workspace` to find the workspace manifest.
Use `$CARGO --version` to read the selected toolchain release. An unsupported command fails and reports its arguments.

## Legacy forms

The build interface of Cargo stays: the `CARGO_*` variables, the `cargo::` instructions, and the queries above. It is no
legacy form, so it has no removal date. [Manifest keys](manifest-keys.md#legacy-forms) lists each legacy form of a
manifest.
