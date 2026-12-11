# The native manifest

Read and edit `subrosa.toml`.

Each package has one `subrosa.toml`. This manifest of `sr init` and `sr add` is complete:

```toml
[package]
name = "hello"
edition = "2024"

[deps]
serde = { version = "1.0.229", features = ["derive"] }
```

A key that Subrosa does not know is an error (SR1002), and the error can name the closest key. Each key and its values
are on [Manifest keys](reference/manifest-keys.md).

Set `default-target = "wasm32-unknown-unknown"` before the first table to make plain builds target WebAssembly.
A command-line `--target` overrides this setting. Without either setting, the build uses the host target.

If a build script starts Git or a shell that the tracer cannot observe, Subrosa runs that script on the next build.
This keeps versions from `git describe` current when tags change.

## The root and its members

Select the packages that developers build at the workspace root.

```toml
[workspace]
members = ["crates/editor", "tools/asset-converter"]
default-members = ["editor"]
```

`members` gives directories. `default-members` gives package names, the same names that `-p` takes.
At the root, a command that builds selects the editor: `sr build`, `sr check`, `sr test`, `sr run`, `sr bench`, `sr doc`,
and `sr fuzz`. In the directory of a member, it selects that member. Each command builds the dependencies it needs.
Use `sr test -p asset-converter` to test the tool. Use `sr test --workspace` to test all members.
`sr ci`, `sr fix`, `sr query invariants`, and `sr query evidence` take all members. A workspace that omits
`default-members` selects all members at the root.

`sr import` takes the selection from the Cargo workspace. SR3002 names a pattern that it cannot take: list the
directories in `workspace.default-members` of Cargo, and import again.

The root also holds each setting of the whole project: `[profile]`, `[toolchain]`, `[target]`, `[policy]`, `[test]`,
and more. A member that holds one of them gets SR1002. A member can hold `[policy] features`.

A build script can read a shell variable after it prints `cargo::rerun-if-env-changed=NAME`.
Set a value for a proc macro in the root `[env]` table, such as `BUILD_FLAVOR = "enterprise"`.
When a build fails, SR5009 (script) or SR5003 (macro) names shell variables that its build environment lacked.

Set a workspace path in `[env]` with `CHECKOUT = { path = "." }`. A second worktree with equal inputs reuses each
compile that cannot read `CHECKOUT`. A build script that gets it runs again in each worktree. So does a compile that
embeds `env!("CHECKOUT")`, or whose proc macro reads it or the whole environment.

Set the commit of `HEAD` in `[env]` with `REVISION = { git = "revision" }`. Read it with `option_env!("REVISION")`.
Only a compile gets it, so a commit compiles again only the crates that read it, and each crate that needs one of
them. Read it in a crate that few crates need, or only in a release build. No build script, test, or program gets
it. A checkout with no commit sets no value. Neither does a repository of the `reftable`
format, because Subrosa reads the files of git and starts no `git`.

## Dependencies

`[deps]` holds the dependencies of the crates of a package, `[test-deps]` those of its tests, benches, and examples,
and `[build-deps]` those of its build script. An entry is a version, a table, or `true`. `true` takes a member of the
workspace, or the shared requirement of `[workspace.deps]`, by its name. If a local crate has the same name,
use `parser = { member = "parser" }` to select the workspace member.
Add `version = "=1.2.3"` to preserve a Cargo version requirement on that member path.

```toml
[deps]
parser = true
serde = { version = "1.0.229", features = ["derive"] }

[test-deps]
criterion = "0.8"
```

An array of tables gives a dependency one entry for each platform. The entries name one package from one source.
Each entry holds its own requirement, features, and `when` condition:

```toml
[deps]
getrandom = [
  { version = ">=0.3.1, <0.5", optional = true },
  { version = "0.4", features = ["wasm_js"], when = "cfg(target_arch = \"wasm32\")" },
]
```

An entry binds the newest version that its package binds and that the entry accepts: the version matches the
requirement and declares each feature of the entry. So these two entries share one release of `getrandom` 0.4, and the
lock holds no second version. An entry that needs a feature of an older version keeps that version, and the lock
records it under `binds`.

Two entries that apply together share one version. They apply together on a declared target in `[toolchain] targets`
that holds both conditions, or everywhere when both have one condition. When no version serves both, `sr lock` stops
and names the target. Other entries that apply on one target and share no version stop the build with `SR4029` before
a compile.

`sr add` and `sr remove` take the entry of one condition with `--when`. With no `--when`, they take the entry that
applies on each target, as `cargo add` does with no `--target`. So `sr add getrandom@0.4.2 --when
'cfg(target_arch = "wasm32")'` changes the requirement of the second entry. A new condition adds an entry to the
array. `sr remove` takes one entry, and the last entry takes the dependency.

`sr add` and `sr remove` edit the entry, keep each other byte of the manifest, and then lock:

```console
$ sr add serde_json --optional
subrosa.toml: set deps.serde_json = { version = "1.0.154", optional = true }
subrosa.toml: set features.serde_json = ["dep:serde_json"]
subrosa.lock: added itoa 1 1.0.19
subrosa.lock: added memchr 2 2.8.3
subrosa.lock: added serde_json 1 1.0.154
subrosa.lock: added zmij 1 1.0.23
Finished add in 659ms · 2 keys changed, 1 lock written
```

```console
$ sr remove serde_json
subrosa.toml: removed deps.serde_json
subrosa.toml: set features.serde_json = []
subrosa.lock: removed itoa 1 1.0.19
subrosa.lock: removed memchr 2 2.8.3
subrosa.lock: removed serde_json 1 1.0.154
subrosa.lock: removed zmij 1 1.0.23
Finished remove in 298ms · 2 keys changed, 1 lock written
```

## Project tools

Declare host tools in the root manifest. Each tool has its own records in `subrosa.lock`.

```toml
[tools]
probe = "=1.2.3"
wasm-bindgen-cli = { version-from = "wasm-bindgen" }
```

The version-matched declaration requires one locked version of the named library.
To change one tool, edit its requirement and run `sr lock`. The application and other tools keep their compatible selections.

1. Run `sr lock` to record the tools.
2. Run `sr tool run probe --locked -- "two words" --flag` to pass both arguments to the selected binary.
3. Run `sr tool install --locked` to place links to the declared binaries in the store's `bin` directory.
4. Run `sr tool run probe --locked --offline` to use a populated store.

With two arguments, the fixture tool prints `1.2.3 ["two words", "--flag"]`.
Use `--bin <name>` for a package with several binaries and no default.
An undeclared package, such as `probe@1.2.3`, uses the project dependency policy.
If an offline input is missing, run the command once online with access to the configured registry.

## Crates

The directory conventions find the crates of a package: `src/lib.rs`, `src/main.rs`, `src/bin/`, `tests/`,
`benches/`, `examples/`, and `build.rs`. `[crates.<name>]` declares a crate that they do not find, or sets a crate
that they find.

A library and a binary can share a name. Qualify their tables when they need different settings.

```toml
[crates."lib:miri"]
doctest = false

[crates."bin:miri"]
test = false
```

Set `crate-type` on a library to request Rust output types. A single compile can produce an archive and a dynamic
library.

```toml
[crates.answer]
kind = "lib"
crate-type = ["rlib", "dylib"]
```

`sr build` places both files in `target/<profile>/` when it selects this library.
A selected procedural macro also publishes its dynamic library there.

Set `crate-type` in an example table to select the output files. The default is a binary.

```toml
[crates.widgets]
kind = "example"
path = "examples/widgets.rs"
crate-type = ["lib"]
```

`sr test` compiles this example as a library. `sr build --kind example` writes the library under `target/debug/examples/`.

## Features

`[features]` names each feature of a package and what it enables. `[feature-groups]` names features that cannot share
one build, such as two backends.

```toml
[features]
default = ["std"]
std = []
json = ["dep:serde_json"]
rustls = []
native-tls = []

[feature-groups]
tls = ["rustls", "native-tls"]
```

`sr why feature` shows why each unit has a feature:

```console
$ sr why feature serde/std
serde/build-script-build build host aarch64-apple-darwin has `std`
  because feature `default` enables it
  because the entry `serde` of `hello` requests it
serde/serde lib target aarch64-apple-darwin has `std`
  because feature `default` enables it
  because the entry `serde` of `hello` requests it
Finished plan in 40ms · 12 units, 16 actions
```

## Profiles

A profile gives the codegen settings of a build. `sr build` takes `dev`, `sr test` takes `test`, and `--profile <name>`
takes another profile. Set a key in `[profile.<name>]`:

```toml
[profile.dev]
debug = "limited"
```

`debug` sets how much debug information rustc writes. `limited` keeps line tables and functions, but no types or
variables, so a binary is smaller than with `full`. [Manifest keys](reference/manifest-keys.md#profilename) gives each
level.

| Profile | Use | Settings |
| --- | --- | --- |
| `dev` | `sr build`, `sr check`, `sr run` | No optimization, full debug information, and each check. Dependencies take `opt-level = 1` and line tables. |
| `test` | `sr test` | The settings of `dev`. |
| `release` | `--release` | `opt-level = 3`, no debug information, no overflow checks, and no debug assertions. |
| `bench` | `sr bench` | The settings of `release`. |
| `profiling` | A profiler | `release` with line tables and frame pointers. |
| `dist` | A shipped binary | `release` with `lto = "fat"`, one codegen unit, and `strip = true`. |
| `coverage` | `sr test --coverage` | `test`, with the coverage instrumentation of each first-party crate. |
| `fuzz` | `sr fuzz` | `release` with line tables, each check, and one codegen unit, as `cargo fuzz build` builds. |

A nightly toolchain can select a codegen backend with `rustflags = ["-Zcodegen-backend=cranelift"]`.
Install the matching backend component in that toolchain. An absolute library path selects a plugin built for that compiler.
Subrosa checks the backend and the libraries that the system loader searched before it reuses a result.
An incomplete loader record makes the unit compile again. `sr why rebuild <crate>` reports the reason.
Custom backends use the local store. [Team store eligibility](ci.md#share-a-protected-branchs-builds)

In each built-in profile, a unit for the host takes `opt-level = 0`, no debug information, and no LTO. A custom profile
starts from a built-in profile with `inherits`. Three tables of a profile take the codegen keys for a part of the
build:

```toml
[profile.custom]
inherits = "release"
debug = "line-tables"

[profile.release.deps]
codegen-units = 16

[profile.release.host]
opt-level = 1

[profile.release.packages.image]
opt-level = 3
```

`deps` sets each unit of a dependency, `host` sets each unit for the host, and `packages.<name>` sets one package.
`packages."*"` sets each third-party package.

## Toolchain

`[toolchain]` in the root names the Rust toolchain of the project. `subrosa.lock` records the exact release. Subrosa
uses the sysroot that a machine key names for it, else the sysroot that rustup installed for that release. Else it
installs the release in the store.

```toml
[toolchain]
channel = "1.92"
targets = ["wasm32-unknown-unknown"]
std = ["x86_64-pc-windows-msvc"]
components = ["rust-src"]
```

`channel` is a release, `stable`, `beta`, or `nightly-YYYY-MM-DD`. With no channel, the lock records the newest stable
release at or above `rust-version`. `targets` names each target of the project. `std` adds the standard library of a
target to the toolchain, and changes no resolution. `components` adds a component, such as `rust-src`.

## Required checks

`[policy] required` in the root names the checks that `sr ci` runs.

```toml
[policy]
required = ["check", "test", "fmt"]
```

[CI](ci.md) gives each value.

## The lock

`subrosa.lock` holds the version of each package and the release of the toolchain. A build locks a new dependency
when the lock needs it, and names each change. `sr lock` writes the lock, and `--locked` makes a command fail when the
lock needs a change.

```console
$ sr lock
Lock unchanged in 3ms · 7 packages
```

`sr update` resolves each lock again and takes newer versions. `sr update <package>` takes newer versions of one
package.

```console
$ sr update
Wrote `subrosa.lock` in 496ms · 7 packages
```

Use `--format json` to get fetch, solve, and validation times for each resolve.

`sr why package` shows why a package is in the lock, and why it has its version:

```console
$ sr why package syn
syn 3: 3.0.10 in subrosa.lock
  path: hello → serde 1.0.229 → serde_derive 1.0.229 → syn 3.0.10
  required: `serde_derive 1.0.229` requires `syn ^3`
  reason: `3.0.10` is the newest version of `syn 3.x` that the filters keep
```

A resolve takes no version that is newer than `[policy] min-publish-age`, 7 days by default. The lock line names each
newer version that it holds back.

## Next

- [Manifest keys](reference/manifest-keys.md)
- [CI](ci.md)
