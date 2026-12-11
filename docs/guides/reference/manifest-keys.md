# Manifest keys

subrosa writes this page from the key tables of `subrosa.toml` (`sr debug reference manifest-keys`).

## The top level

| Key | What it sets |
| --- | --- |
| `default-target` | The built-in target for commands that omit `--target`. The default is the host. Only the root manifest takes it. |
| `subrosa-version` | The oldest release of subrosa that reads the project. An older subrosa reads no other key, and names this release (SR1024). Only the root manifest takes it. |
| `package` | The package of this manifest: its name, its version, and the facts of its registry page. |
| `workspace` | The members of the workspace, the packages that plain commands select, the shared dependencies, and the defaults of each member. Only the root manifest takes it. |
| `domains` | Each group of members with a lock and shared dependencies of its own, by name. `default` is the domain of the workspace. Only the root manifest takes it. |
| `deps` | Each dependency of the crates of the package, by the name that the code uses. |
| `test-deps` | Each dependency that only the test, bench, and example crates of the package use. |
| `build-deps` | Each dependency of the build script of the package. |
| `features` | Each feature of the package, and what it enables: another feature, `dep:<name>`, or `<name>/<feature>`. |
| `feature-groups` | Named groups of features that cannot share one build. A feature is in one group at most. |
| `cfg` | Each custom cfg that the crates of the package read, with its values. An empty list declares a cfg with no value. |
| `crates` | Each crate of the package, by name. Use `kind:name` when targets of different kinds share a name. |
| `lints` | The level of each lint of rustc, Clippy, and rustdoc. The root sets each first-party crate, and a member overrides a lint by its name. |
| `profile` | Each profile, by name: the codegen settings of a build. Only the root manifest takes it. |
| `tools` | The host executables that the project locks independently. Only the root manifest takes it. |
| `target` | The rustc flags and the test runner of each platform, by a condition such as `cfg(windows)`. Only the root manifest takes it. |
| `toolchain` | The Rust toolchain of the project: its channel, its targets, and its components. Only the root manifest takes it. |
| `patch` | Each package that another source replaces in each lock, by name. Only the root manifest takes it. |
| `registries` | Each alternative registry, by name, with the URL of its sparse index. Only the root manifest takes it. |
| `vendor` | The directory that holds the sources of each lock, which `sr vendor` writes and each build reads. Only the root manifest takes it. |
| `policy` | The rules of the dependencies, and the checks that `sr ci` runs. |
| `env` | Each environment variable that each action, each test, and the program of `sr run` get: a string, or `{ path = "<path>" }` below the root. Only the root manifest takes it. |
| `test` | The settings of the tests that `sr test` runs: limits, retries, reuse, and groups. Only the root manifest takes it. |

## `[package]`

| Key | What it sets |
| --- | --- |
| `name` | The name of the package, which `-p` takes. |
| `links` | The native library that the build script of the package links. One package of a domain at most links a name. |
| `default-run` | The binary that `sr run` runs when the request names none. |
| `discover` | The crate kinds that the directory conventions find: `lib`, `bin`, `test`, `bench`, `example`, and `build`. The default finds each kind. |
| `test-layout` | `cargo` keeps one test crate for each file of `tests/`, as Cargo builds them. A legacy form (SR1018). Values: `cargo`. |
| `version` | The version of the package. A package that publishes needs one. |
| `publish` | Use true for any registry or a list for selected registries. The default is private. |
| `edition` | The Rust edition of each crate of the package. The default is 2024. Values: `2015`, `2018`, `2021`, `2024`. |
| `rust-version` | The oldest Rust release that the package supports. |
| `license` | The SPDX license expression of the package. |
| `description` | One line about the package, for its registry page. |
| `repository` | The URL of the source repository. |
| `homepage` | The URL of the home page. |
| `documentation` | The URL of the documentation. |
| `keywords` | The keywords of the registry page. |
| `categories` | The category slugs of the registry page. |
| `include` | The patterns of the only files that `sr package` takes, with the readme and the license file. |
| `exclude` | The patterns of files that `sr package` leaves out, including files that match `include`. |
| `readme` | The readme file, relative to the package, or `false` for none. |
| `license-file` | The file of the license text, relative to the package. |
| `metadata` | A table for other tools. subrosa reads none of it. |

## `[workspace]`

| Key | What it sets |
| --- | --- |
| `members` | The directories of the members. A `*` segment matches one directory. An entry that starts with `!` names a directory that holds no member. |
| `default-members` | The packages, by name, that plain `sr build`, `sr check`, and `sr test` select. The default selects each member. |
| `deps` | The shared requirement of each dependency, by name. A member entry that writes no source takes it. |
| `metadata` | A table for other tools. subrosa reads none of it, and it sets no default of a member. |
| `version` | The default `version` of each member. |
| `publish` | The default `publish` of each member. |
| `edition` | The default `edition` of each member. |
| `rust-version` | The default `rust-version` of each member. |
| `license` | The default `license` of each member. |
| `description` | The default `description` of each member. |
| `repository` | The default `repository` of each member. |
| `homepage` | The default `homepage` of each member. |
| `documentation` | The default `documentation` of each member. |
| `keywords` | The default `keywords` of each member. |
| `categories` | The default `categories` of each member. |
| `include` | The default `include` of each member. |
| `exclude` | The default `exclude` of each member. |

## An entry of `[workspace.deps]` or of the `deps` of a domain

| Key | What it sets |
| --- | --- |
| `version` | The version requirement of the package. |
| `registry` | The registry of the package, by its name in `[registries]`. The default is `crates-io`. |
| `git` | The URL of the git repository of the package. |
| `rev` | The commit of the git repository. |
| `tag` | The tag of the git repository. |
| `branch` | The branch of the git repository. |
| `path` | The directory of the package, relative to the manifest. |
| `features` | The features that each use takes. |
| `default-features` | Whether each use takes the `default` feature, unless the use writes its own value. |

## `[domains.<name>]`

| Key | What it sets |
| --- | --- |
| `members` | The members of the domain, as patterns over the members of the workspace. |
| `deps` | The shared requirement of each dependency of the domain, by name. |

## An entry of `[deps]`, `[test-deps]`, `[build-deps]`, or the `deps` of a crate

| Key | What it sets |
| --- | --- |
| `version` | The version requirement of the package. |
| `registry` | The registry of the package, by its name in `[registries]`. The default is `crates-io`. |
| `git` | The URL of the git repository of the package. |
| `rev` | The commit of the git repository. |
| `tag` | The tag of the git repository. |
| `branch` | The branch of the git repository. |
| `path` | The directory of the package, relative to the manifest. |
| `package` | The name of the package, when it differs from the name that the code uses. |
| `member` | The workspace member to use, even when a crate has the same name. |
| `features` | The features that this use requests. |
| `default-features` | `false` requests no `default` feature. |
| `optional` | `true` takes the dependency only when a feature enables `dep:<name>`. |
| `public` | `true` tells that the public API of the package names types of the dependency. |
| `when` | The condition where the dependency applies, such as `cfg(unix)`. |
| `cfg` | The bare cfg names that the dependency compiles with. Its package declares each one in its `[cfg]`. |
| `artifact` | The kinds of built files that the dependency supplies, such as `bin` or `cdylib:<crate>`, in place of its library. |
| `target` | The target of the files of `artifact`: `host`, or a target name. The default is the target of the consumer. |
| `lib` | `true` also links the Rust library of a dependency with `artifact`. |

## `[crates.<name>]`

| Key | What it sets |
| --- | --- |
| `kind` | What rustc builds from the crate. A list names the library kinds that one compile builds from one root. Values: `lib`, `bin`, `proc-macro`, `cdylib`, `staticlib`, `test`, `bench`, `example`, `build`, `ui`, `fuzz`. |
| `crate-type` | The Rust output types of a library or an example, such as `rlib` and `dylib`. One compile writes each type. |
| `path` | The root source file, relative to the package. |
| `edition` | The edition of the crate, in place of the edition of the package. |
| `deps` | The dependencies of this crate alone, by the name that its code uses. |
| `harness` | Whether a test or bench crate links the harness of libtest. The default is `true` for a test and `false` for a bench. |
| `requires` | The features of the package that the crate needs. The crate builds only where they are on. |
| `test` | Whether `sr test` runs the crate. |
| `doctest` | Whether `sr test` runs the doctests of a library. |
| `doc` | Whether `sr doc` documents the crate. |
| `fail` | The patterns of the compile-fail cases of a `ui` crate. A case must not compile, and its file `<case>.stderr` holds its diagnostics. |
| `pass` | The patterns of the cases of a `ui` crate that must compile. |
| `when` | The `cfg(…)` condition where the cases of a `ui` crate exist. |
| `ignore` | The `cfg(…)` condition where `sr test` ignores the cases of a `ui` crate. |
| `replaces` | The test of libtest that a `ui` crate replaces. |

## An entry of `fail` or `pass` of a `ui` crate

| Key | What it sets |
| --- | --- |
| `path` | The pattern of the files of the cases. |
| `when` | The `cfg(…)` condition where the cases exist. |

## `replaces` of a `ui` crate

| Key | What it sets |
| --- | --- |
| `crate` | The crate that holds the test. |
| `test` | The name of the test. |

## A lint of `[lints]`

| Key | What it sets |
| --- | --- |
| `level` | The level of the lint. Values: `allow`, `warn`, `deny`, `forbid`. |
| `priority` | The order of the entry: a lower priority applies first. The default is 0. |

## `[profile.<name>]`

| Key | What it sets |
| --- | --- |
| `inherits` | The profile that a custom profile starts from. A built-in profile takes none. |
| `deps` | The settings of each unit of a dependency for the target. |
| `host` | The settings of each unit for the host: build scripts, proc macros, and their dependencies. |
| `packages` | The settings of each unit of one package, by its name. `"*"` takes each third-party package. |
| `lto` | Use `"off"` to disable all link-time optimization. With `false`, rustc can optimize within each crate. Use `"thin"` or `"fat"` for optimization across crates. |
| `panic` | What a panic does. It applies to each unit of a target. Values: `unwind`, `abort`. |
| `opt-level` | The optimization level of rustc: 0 to 3, `"s"` for a small file, or `"z"` for the smallest file. |
| `debug` | How much debug information rustc writes. `limited` keeps line tables and functions, but no types or variables. Values: `none`, `line-directives`, `line-tables`, `limited`, `full`. |
| `split-debuginfo` | The debug layout to use when rustc supports it for the target. Values: `off`, `packed`, `unpacked`. |
| `codegen-units` | The most codegen units of rustc for each crate: a whole number above 0. |
| `strip` | Whether the linker removes the symbols of each final file. |
| `overflow-checks` | Whether an integer overflow panics. |
| `debug-assertions` | Whether `debug_assert!` and `cfg(debug_assertions)` are on. |
| `frame-pointers` | Whether rustc keeps the frame pointers. |
| `rustflags` | More rustc flags, in order. A flag with a key of its own is an error (SR1015). |

## `[profile.<name>.deps]`, `[profile.<name>.host]`, and `[profile.<name>.packages.<package>]`

| Key | What it sets |
| --- | --- |
| `opt-level` | The optimization level of rustc: 0 to 3, `"s"` for a small file, or `"z"` for the smallest file. |
| `debug` | How much debug information rustc writes. `limited` keeps line tables and functions, but no types or variables. Values: `none`, `line-directives`, `line-tables`, `limited`, `full`. |
| `split-debuginfo` | The debug layout to use when rustc supports it for the target. Values: `off`, `packed`, `unpacked`. |
| `codegen-units` | The most codegen units of rustc for each crate: a whole number above 0. |
| `strip` | Whether the linker removes the symbols of each final file. |
| `overflow-checks` | Whether an integer overflow panics. |
| `debug-assertions` | Whether `debug_assert!` and `cfg(debug_assertions)` are on. |
| `frame-pointers` | Whether rustc keeps the frame pointers. |
| `rustflags` | More rustc flags, in order. A flag with a key of its own is an error (SR1015). |

## `[target."<platform>"]`

| Key | What it sets |
| --- | --- |
| `linker` | The linker for rustc and doctests. A relative path starts at the workspace root. A program name uses PATH. |
| `rustflags` | The rustc flags of each unit whose target holds the condition, after the flags of the profile. |
| `runner` | The program that starts each test of the target, by its path, and then its arguments. |

## An entry of `[tools]`

| Key | What it sets |
| --- | --- |
| `version` | The version requirement of the package. |
| `registry` | The registry of the package, by its name in `[registries]`. The default is `crates-io`. |
| `git` | The URL of the git repository of the package. |
| `rev` | The commit of the git repository. |
| `tag` | The tag of the git repository. |
| `branch` | The branch of the git repository. |
| `path` | The directory of the package, relative to the manifest. |
| `version-from` | The locked library whose exact version the tool takes. |

## `[toolchain]`

| Key | What it sets |
| --- | --- |
| `channel` | A release such as `1.92`, `stable`, `beta`, or `nightly-YYYY-MM-DD`. The default is the newest stable release at or above `rust-version`. |
| `nightly` | The nightly toolchain of a build with a sanitizer, such as `sr fuzz`: `nightly` or `nightly-YYYY-MM-DD`. A nightly `channel` takes its place. |
| `targets` | Each target of the project. A list closes the target set of the resolution. |
| `std` | Each target whose standard library the toolchain holds, beside the targets of a build. It changes no resolution. |
| `components` | Each component that the toolchain holds, such as `rust-src`. |

## `[patch.<name>]`

| Key | What it sets |
| --- | --- |
| `version` | The version requirement of the package. |
| `registry` | The registry of the package, by its name in `[registries]`. The default is `crates-io`. |
| `git` | The URL of the git repository of the package. |
| `rev` | The commit of the git repository. |
| `tag` | The tag of the git repository. |
| `branch` | The branch of the git repository. |
| `path` | The directory of the package, relative to the manifest. |

## `[registries.<name>]`

| Key | What it sets |
| --- | --- |
| `index` | The URL of the sparse index of the registry. |

## `[vendor]`

| Key | What it sets |
| --- | --- |
| `dir` | The directory below the root that holds the sources of each lock. |

## An entry of `[env]`

| Key | What it sets |
| --- | --- |
| `path` | A path relative to the workspace root. Use `.` for the root. An empty path keeps the final separator. |
| `git` | `"revision"`: the commit of `HEAD` of the checkout. Only a compile gets it, and a commit compiles again only the crates that read it. |

## `[policy]`

| Key | What it sets |
| --- | --- |
| `duplicates` | What two or more buckets of one package do. `deny-public` fails a duplicate behind a public edge, and warns of each other one. Values: `deny-public`, `deny`, `warn`. |
| `required` | The checks that `sr ci` runs, in the order of the values below. Values: `check`, `test`, `fuzz`, `features`, `msrv`, `fmt`, `supply-chain`. |
| `unify-exempt` | Names third-party packages that take features from the selected packages. Use `["*"]` for all dependencies. Other dependencies take features from the domain. |
| `min-publish-age` | How old a version must be before a resolve takes it: `"0"`, or a count and `minutes`, `hours`, `days`, or `weeks`. The default is 7 days. |
| `allow` | The exceptions to each rule, each with its reason. |
| `supply-chain` | The snapshot, licenses, sources, package rules, and dated exceptions for the supply-chain check. |
| `features` | The feature sets that `sr ci` checks for this package. Give a mode or list individual features and modes such as `mode:default`. Values: `none`, `default`, `each`, `all`. |

## `[policy.supply-chain]`

| Key | What it sets |
| --- | --- |
| `snapshot` | The RustSec archive and its SHA-256 digest. The default is the snapshot of this release. |
| `scope` | Use `plans` (the default) for packages in the selected builds. Use `full-lock` to include every locked package. |
| `registry-advisories-only` | Set to true to check advisories only for packages from their registry. |
| `unknown-registries` | The level for an unlisted registry. Use `allow`, `warn`, or `deny` (the default). |
| `unknown-git` | The level for an unlisted Git source. Use `allow`, `warn`, or `deny` (the default). |
| `git-organizations` | Allowed Git organizations as a list of `host/owner` strings. |
| `unmaintained` | Which dependencies to check for unmaintained advisories. Use `all`, `workspace`, `transitive`, or `none`. |
| `unsound` | Which dependencies to check for unsound advisories. Use `all`, `workspace`, `transitive`, or `none`. |
| `all-features` | Set to true to check plans with all features. |
| `no-default-features` | Set to true to check plans without default features. |
| `private-licenses` | Registry names for private packages exempt from license checks. An empty list exempts packages that cannot publish. |
| `build-scripts` | Package names allowed to run build scripts. Omit this list to permit all build scripts. |
| `build-scripts-workspace` | Whether the build script list also applies to workspace members. The default is true. |
| `skip-duplicates` | Package entries exempt from duplicate checks. Each entry can include a version range and dependency depth. |
| `skip-forwarded-duplicates` | Set to true to skip duplicates whose direct dependents all have the same name as the package. |
| `licenses` | Allowed SPDX license identifiers. The default list contains `MIT` and `Apache-2.0`. |
| `registries` | Allowed registry sources. The default list contains `crates-io`. |
| `git` | Allowed Git source URLs. |
| `targets` | Target triples for the build plans to check. |
| `deny` | Package restrictions by name, version range, and direct dependent. |
| `features` | Allowed or denied features for a package. |
| `exceptions` | Exceptions by package and rule. Each entry needs a reason and an expiry date. |
| `yanked` | The level for a yanked package. Use `allow`, `warn`, or `deny` (the default). |
| `duplicates` | The level for duplicate packages. Use `allow` (the default), `warn`, or `deny`. |
| `wildcards` | The level for wildcard dependency requirements. Use `allow` (the default), `warn`, or `deny`. |
| `wildcard-paths` | Set to true to permit wildcard requirements on private path dependencies. |
| `unused-advisories` | The level for unused advisory exceptions. Use `allow` (the default), `warn`, or `deny`. |
| `unused-licenses` | The level for unused license exceptions. Use `allow` (the default), `warn`, or `deny`. |
| `unused-allowed-licenses` | The level for unused entries in `licenses`. Use `allow` (the default), `warn`, or `deny`. |
| `std-replacements` | The level for dependencies with a standard library replacement. Use `allow` (the default), `warn`, or `deny`. |
| `license-confidence` | The minimum score for identifying a license from its file. Give a decimal number from 0.0 to 1.0. |
| `clarify` | Reviewed license expressions for specific package files and checksums. |

## `[policy.supply-chain.snapshot]`

| Key | What it sets |
| --- | --- |
| `source` | The HTTPS URL or file path of the RustSec archive. |
| `sha256` | The SHA-256 digest of the archive as 64 lowercase hexadecimal digits. |

## `[[policy.supply-chain.deny]]`

| Key | What it sets |
| --- | --- |
| `package` | The package name. |
| `version` | The optional package version requirement. |
| `via` | The direct dependents that restrict the scope of this entry. |
| `reason` | Why the rule applies. |
| `duplicates` | Set to true to apply this ban to duplicate versions of the package. |

## `[[policy.supply-chain.features]]`

| Key | What it sets |
| --- | --- |
| `package` | The package name. |
| `allow` | Feature names that the policy permits. |
| `deny` | Feature names that the policy prohibits. |
| `exact` | Set to true to require the enabled features to match the allowed list. |

## `[[policy.supply-chain.exceptions]]`

| Key | What it sets |
| --- | --- |
| `package` | The package name. |
| `via` | The direct dependents that restrict the scope of this entry. |
| `reason` | Why the rule applies. |
| `rule` | The rule or advisory identifier that the exception covers. |
| `expires` | The date on which the exception ends, such as `2027-01-01`. |

## `[[policy.supply-chain.clarify]]`

| Key | What it sets |
| --- | --- |
| `package` | The package name. |
| `file` | The license file path inside the package. |
| `blake3` | The BLAKE3 digest as 64 lowercase hexadecimal digits. Supply exactly one checksum. |
| `xxh32` | The unsigned 32-bit checksum used by cargo-deny. Supply exactly one checksum. |
| `expression` | The reviewed SPDX license expression for those file contents. |

## `[[policy.supply-chain.skip-duplicates]]`

| Key | What it sets |
| --- | --- |
| `package` | The package name. |
| `version` | The optional package version requirement. |
| `depth` | The dependency depth to exempt, counting the named package as level one. Omit it to exempt only that package. |

## `[policy.allow]`

| Key | What it sets |
| --- | --- |
| `duplicates` | Each duplicate that the policy allows. |
| `publish-age` | Each package or registry that `min-publish-age` does not hold back. |
| `publisher` | Each package or registry whose versions a weaker publisher does not hold back. A weaker publisher is a token after a trusted publish, or another repository. |
| `unused-dependencies` | The dependency entries of a package that the check of unused dependencies keeps. |

## `[[policy.allow.duplicates]]`

| Key | What it sets |
| --- | --- |
| `package` | The package that the entry covers. |
| `buckets` | The buckets of the duplicate, such as `1` and `0.9`. |
| `reason` | Why the entry holds. |
| `expires` | The date, such as `2026-11-01`, from which the entry holds no more. |

## `[[policy.allow.publish-age]]`

| Key | What it sets |
| --- | --- |
| `package` | The package that the entry covers. |
| `registry` | The registry that the entry covers. |
| `reason` | Why the entry holds. |
| `expires` | The date, such as `2026-11-01`, from which the entry holds no more. |

## `[[policy.allow.publisher]]`

| Key | What it sets |
| --- | --- |
| `package` | The package that the entry covers. |
| `registry` | The registry that the entry covers. |
| `reason` | Why the entry holds. |
| `expires` | The date, such as `2026-11-01`, from which the entry holds no more. |

## `[[policy.allow.unused-dependencies]]`

| Key | What it sets |
| --- | --- |
| `package` | The package that the entry covers. |
| `aliases` | The name of each dependency entry of the package that the check keeps. |
| `reason` | Why the entry holds. |

## `[test]`

| Key | What it sets |
| --- | --- |
| `timeout` | The seconds after which subrosa stops a process of a test binary, which then fails. |
| `slow` | The seconds after which subrosa reports a process of a test binary as slow. |
| `retries` | How many times subrosa runs the failed tests of a test binary again. The default is 0. |
| `reuse` | Whether a pass that the store holds for the inputs of a test stands for its run. The default is `true`. |
| `groups` | Each group of tests, by name, with its settings. |

## `[test.groups.<name>]`

| Key | What it sets |
| --- | --- |
| `tests` | The selectors of the tests that the group takes. |
| `threads` | The most tests of the group that run at once. |
| `cores` | The job tokens of one test of the group: a count above 0, or `"all"`. |
| `timeout` | The `timeout` of `[test]`, for the tests of the group. |
| `slow` | The `slow` of `[test]`, for the tests of the group. |
| `retries` | The `retries` of `[test]`, for the tests of the group. |
| `process` | How the tests of each libtest binary of the group run. `each`, the default, gives each test a process. `shared` runs them in one process, as `cargo test` does. Values: `each`, `shared`. |

## Legacy forms

subrosa takes a legacy form of Cargo for 12 months. Each use warns with its code, and `sr fix` or the way below replaces it.

| Form | Code | Removal | The way of subrosa |
| --- | --- | --- | --- |
| `test-layout = "cargo"` | SR1018 | The first release 12 months after 0.1.0 | Run `sr fix`, which moves each file of `tests/` into a module of `tests/main.rs` and removes `test-layout`: one test crate links once, in place of one link for each file. |
| `--cfg <name>` in `[target."<platform>"] rustflags` | SR1023 | The first release 12 months after 0.1.0 | Write `x = { cfg = ["<name>"] }` on the entry of each package `x` that reads the cfg: only those crates and their dependents compile with it, so each other crate shares its result with each project of the machine. |
