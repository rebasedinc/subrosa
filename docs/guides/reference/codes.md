# Diagnostic codes

subrosa writes this page from its surface table (`sr debug reference codes`). `sr explain <code>` gives one entry.

## SR0001: unknown command

The first word after `sr` must be a command, or the name of an extension: a program `sr-<name>` in a directory of `PATH`. Only the first word names an extension. The extension gets each later word. Run `sr --help` to list the commands.

## SR0002: unknown option

The option is not one this command accepts. Options are spelled in full, with no abbreviations. Run `sr <command> --help` to list a command's options.

## SR0003: missing option value

Supply the value as `--option value` or `--option=value`.

## SR0004: invalid value

The option or argument accepts only the listed values, or values of the stated form. The argument of `sr editor` is a path, or the object of rust-analyzer: `{"path": "<file>"}` or `{"buildfile": "<file>"}`. Each word of `sr test` before `--` is a term that selects tests. Choose a listed value or follow the argument syntax in `sr <command> --help`.

## SR0005: unexpected argument

Remove the extra positional argument or the value supplied to a flag that takes none. Run `sr <command> --help` for the accepted arguments.

## SR0006: missing argument

The command requires an argument that was not given. Run `sr <command> --help` for its usage.

## SR0007: unknown diagnostic code

Copy the code in brackets from the diagnostic. For example, run `sr explain SR0002`.

## SR0008: unknown unstable gate

subrosa has no unstable feature, so a `-Z` names no gate of subrosa. subrosa takes no unstable flag of Cargo either. When Cargo has a `-Z` of that name, the help gives the way of subrosa. Remove the `-Z` flag. Use the replacement in the diagnostic when it gives one.

## SR0009: option given more than once

Each option may appear once. Remove the repetition.

## SR0010: argument is not valid UTF-8

Encode each command name, option, and value as UTF-8 before you run the command.

## SR0012: file cannot be read

A file subrosa needs, or one named on the command line, exists but cannot be read. Or standard input cannot be read. Check read access to the named file. If the input comes from a pipe, check the command that supplies it.

## SR0013: graph capacity exceeded

Required query data exceeds the runtime graph budget, or a query key exceeds its size limit. Reduce the request to fewer inputs for a graph budget error. Shorten the named input for a key size error.

## SR0014: state not saved

subrosa could not write the engine state file. The answer is still correct, but the next run cannot reuse the work of this run. The message gives the reason. A temporary file that remains goes away when a later save succeeds. Check that the `state` directory is writable.

## SR0015: trace stopped

subrosa could not write the whole `--trace` file. The result of the command is still correct. The message gives the reason: the file cannot be written, the file reached its 256 MiB limit, or the root account has no memory for the 1 MiB trace buffer. Choose a writable trace path. For a size or memory limit, trace a smaller command.

## SR0016: variable is not valid UTF-8

subrosa reads a variable whose value is not valid UTF-8. The message names the variable. Set it to UTF-8 text, or unset it. A variable that subrosa does not read can hold any bytes. A build script that declares such a variable with `rerun-if-env-changed` gets its exact value, but subrosa cannot key that value, so the script runs again in each build.

## SR0017: invalid edit set

The edit set of `--edits` is JSON Lines. Each line is an object with exactly the members `path`, `base`, and `content`. `path` names a file, relative to the root or absolute below it. `base` is `sha256:` and the 64 lowercase hex digits of the bytes that the edit replaces, or `null` for a new file. `content` is the new text of the file, or `null` to remove it. An edit set is UTF-8 text, so it cannot edit a file of other bytes. A set holds at least one edit, and it edits each file once. Correct the entry on the reported line. Keep one entry for each file.

## SR0018: test that a bundle cannot hold

`sr test --bundle` writes each file that the tests need, and the host of the target runs them with no toolchain and no store. Some tests need what that host does not have: a path in the store, a tool of the toolchain, subrosa itself, or a Rust dynamic library of the toolchain. Then subrosa writes no bundle, and names each such test and what it needs. Run those tests with `sr test` on a host that builds them, and bundle the other packages with `-p`.

## SR0019: command that this build does not run

A run-only build of subrosa for `riscv64gc-unknown-linux-gnu`, `powerpc64le-unknown-linux-gnu`, or `s390x-unknown-linux-gnu` builds nothing. It runs the tests of a bundle with `sr test --run-bundle`, and checks the shard records with `sr ci verify`. It also gives help, explanations, and completion scripts. It refuses each other command. No release includes a run-only build, because no release qualifies these targets yet. Run the command on a host of a full release.

## SR0020: file cannot be written

A command cannot write a file below the directory that its command line names, such as a file of `sr query --view skeleton --out <dir>`. The message names the file and gives the reason. Name a directory that subrosa can write. In a trial, the skeleton also fails when the target directory of Cargo is outside the root, because no path below `--out` can name its native files. Keep that directory below the root. For `sr skill install`, review any existing skill that differs. Move its directory aside before installing another copy. Keep instruction links inside the checkout. Correct the reported file and run the installer again to finish registration.

## SR1001: manifest cannot be read

A manifest or a configuration file is missing, unreadable, or not valid TOML: a `subrosa.toml`, a `Cargo.toml`, the machine config, or a file of Cargo or rustup that `sr import` reads. The message names the file. For bytes that are not UTF-8, it gives the offset of the first bad byte. For a syntax error, it points at the text. Restore the missing file, grant read access, or correct the text at the reported position.

## SR1002: key not allowed here

The native grammar does not define this key at this place. Or a member has a table that only the root can have: `[workspace]`, `[domains]`, `[patch]`, `[profile]`, `[target]`, `[toolchain]`, `[registries]`, `[vendor]`, `[env]`, `[test]`, or root `[policy]` keys. Remove or move the key. The help suggests the closest known key.

## SR1003: invalid manifest value

A manifest value has the wrong type or is not one of the allowed values. Change the named key to the type or value shown in the diagnostic.

## SR1004: required manifest key missing

Add the missing key to the table named in the diagnostic. Each package needs `[package]` with a `name`. A declared crate needs `kind` and `path`, and a crate of kind `ui` needs `fail` or `pass`. A group `[test.groups.<name>]` needs `tests` and at least one setting. Before packaging or publication, supply a version, a description, and a license or license file.

## SR1005: invalid or reserved name

Package, crate, dependency, and registry names use ASCII letters, digits, `-`, and `_`, start with a letter, and are at most 64 bytes. A crate name can also start with `_`, as rustc and Cargo accept. `/` is reserved for registry namespaces. Rename the item to fit these rules and update references to its name.

## SR1006: dependency name does not resolve

A dependency without a version or source must name exactly one target. The target is a crate of the same package, a workspace member, or a shared requirement (`[workspace.deps]` or the `deps` of a domain). Use `member` to select a workspace member with the same name as a local crate. An artifact selector must name existing crates with their required features enabled. Use a named selector for an ambiguous kind. Use distinct aliases for files that share an environment variable. `sr remove` names a dependency that the table of the package does not hold.

## SR1007: version on a workspace crate or member

A crate of the same package or a workspace member is part of the workspace, so a version alone does not name another package. Name it with `true`, a feature list, or a table of use keys. To take another package of that name, write its source: `registry`, `git`, or `path`.

## SR1008: machine-local flag in a project

A project manifest sets a flag that only fits one machine, such as `target-cpu=native`. Set it in the machine config so it never reaches a shared cache.

## SR1009: package outside its workspace

The package is inside a workspace that does not list it. Add its directory to `members`, or move it out of the workspace.

## SR1010: Cargo project without subrosa.toml

The nearest manifest is a `Cargo.toml`, and the command needs native manifests. The command stops before a fetch, a lock, or a write. Run `sr import` to write native manifests beside the Cargo files. Before import, `sr check`, `sr build`, `sr test`, `sr run`, `sr doc`, and `sr query --view skeleton` run as a trial. `sr why rebuild` and `sr query timings` read the latest build. Unsharded `sr ci` checks and tests every workspace member. `sr clean` removes the output directory of the trial.

## SR1011: invalid workspace members

Check the member paths in the workspace manifest. Native member patterns accept names and `*` in relative path segments. Each native member needs a `subrosa.toml`, a unique package name, and one domain. A wildcard can select only paths that rustc can read as UTF-8. In a Cargo workspace, each selected directory needs a `Cargo.toml`. An unsupported selection stops the command.

## SR1012: publishable package with several libraries

A package published to a registry has at most one library crate. Publish each library as its own package, or keep the package private.

## SR1013: feature entry names nothing it can

A feature entry names a feature of this package (`f`) or an optional dependency to enable (`dep:x`). It can also name a feature of a package dependency that is not test-only (`x/f`, which never enables `x`). Some `dep:` enables each optional dependency. A feature can reach itself, because a feature that is on stays on. A `[policy] features` list takes declared features and entries such as `mode:default`. A member has each feature requested of it. Correct the feature reference or declare the missing feature on the package that supplies it.

## SR1014: undeclared or reserved cfg name

The `cfg` list of a dependency passes bare cfg names, which the package of the target must declare in its `[cfg]` (`name = []`). `[cfg]` cannot hold `feature`, because subrosa declares `cfg(feature)` from `[features]`. For another cfg of rustc, it can add values. A `when` condition names platform facts of rustc (`target_*`, `unix`, `windows`) and the declared cfgs of its package. A build name such as `debug_assertions` or `test` is not a platform fact: use a feature instead. The condition of a `[target]` entry names platform facts alone, because the entry holds for each unit of a target. Declare custom cfg names on the package that reads them. Use only platform conditions in `[target]`.

## SR1015: rustflags option with another home

The `rustflags` of a profile or of a `[target]` entry hold an option that subrosa sets for every invocation, or an option that has a typed home. A typed home is a profile key, `[lints]`, `edition`, `[cfg]`, the `cfg` list of a dependency, the built-in profile `coverage`, or `--sanitize`. Use the typed home, which scopes the flag and its rebuilds exactly, or remove the option.

## SR1016: unknown configuration key

The machine config file or `--set` names a key that is not a configuration key, or gives a key a value of the wrong type. A proxy variable, such as `https_proxy`, that names no proxy URL gets this code too, and so does a `SOURCE_DATE_EPOCH` that is no count of seconds. Run `sr query config` to list the keys.

## SR1017: inherited field outside a workspace

A `Cargo.toml` writes `x.workspace = true`, but no workspace holds it. subrosa finds the workspace as Cargo does: the `[workspace]` of the package, else the nearest `Cargo.toml` above it with a `[workspace]` that does not exclude it. A package of a git tree finds no workspace above the top of its tree. A dependency package from a registry is normalized, so it never inherits a field. Add the package to the intended workspace, or replace each inherited field with its value.

## SR1018: the test layout of Cargo

The package keeps the test layout of Cargo with `test-layout = "cargo"`, a legacy form: each file of `tests/` is its own test crate, so each one links the test dependencies again. The message gives the number of links. Native discovery builds one test crate, `tests/main.rs`, with each other file of `tests/` as a module. Run `sr fix` to move each file into a module and remove `test-layout`. A file with crate attributes, `harness = false`, or `fn main` stays a declared crate.

## SR1020: a tool configuration above the root

`cargo fmt` reads a `rustfmt.toml` or `.rustfmt.toml` above the root of the project, and `sr fmt` does not. `cargo clippy` reads a `clippy.toml` or `.clippy.toml` there, and `sr check` does not. A project thus formats and lints the same on each machine. Copy the settings your project needs into the corresponding configuration file under its root.

## SR1021: an msrv in clippy.toml

Clippy reads the `rust-version` of each package. An `msrv` key in the `clippy.toml` of the root would take its place for each package. Remove `msrv`, and set `rust-version` in the manifest of each package.

## SR1022: manifest not edited

`sr add`, `sr remove`, `sr new`, and `sr init` edit each manifest in place and keep each other byte. A command refuses an entry that one edit cannot change, such as a `[deps.<name>]` table that takes an entry of a new condition: edit it by hand. `sr new` refuses a directory that exists. In a Cargo project, `sr init` directs you to `sr import`. The command writes nothing when another process changed the file after its plan read it, or when a write fails. A load or a lock that fails after the write restores each manifest. The message names the file and the cause. `sr preinstantiate` refuses an unsupported selection or a helper name that is in use: select a direct, unconditional library dependency of a private package.

## SR1023: a legacy `--cfg` of each crate

A `[target]` entry of the root holds `--cfg <name>` in its `rustflags`, a legacy form: each crate of each matching target compiles with the cfg, as Cargo gives it from `RUSTFLAGS`. subrosa also passes `--check-cfg cfg(<name>)`, so rustc reports no unexpected cfg. The cfg changes the key of each crate, so no crate shares its result with another project. Write `x = { cfg = ["<name>"] }` on the entry of each package `x` that reads the cfg, and declare `<name> = []` in the `[cfg]` of that package. The first release 12 months after subrosa 0.1.0 removes the form.

## SR1024: a project requires a newer subrosa

The key `subrosa-version` of the root manifest names the oldest release of subrosa that reads the project. This subrosa is older. So it reads no other key of the manifest, and a key that only a newer subrosa knows is not an unknown key here. Install that release of subrosa or a newer one.

## SR1025: edit outside the workspace

An edit names a file below the root of the workspace. subrosa refuses a path with `..`, an absolute path outside the root, and a path through a symbolic link or a junction below the root. A write there could leave the workspace, or replace a link with a file. Replace the link with the file or the directory that it names. subrosa checks and writes nothing.

## SR1026: edit base does not match

The file does not hold the bytes that the base of its edit names. Another writer changed it after the edit read it, or the base names other bytes. The note gives the SHA-256 of the bytes that the file holds. subrosa checks and writes nothing. Read the file again, make the edit again, and give its new base.

## SR1027: edit set not written

The candidate passed, but subrosa cannot write its edit set into the workspace. The lock of the workspace does not open, or a write fails. The message names the file and the cause. subrosa writes no part of the set. Run the command again.

## SR1028: rollback stopped by a later edit

subrosa rolls an edit set back when the check of the workspace fails after the write. Another writer changed a file of the set after subrosa wrote it, so subrosa keeps that change, and the workspace holds the whole edit set with it. The message names the file. Check the workspace, and edit it by hand.

## SR1029: edit set that did not settle rolled back

A command that writes an edit set first keeps a journal of the old bytes of each file. The journal stays when the set does not settle: the command ends before its answer, as on a kill, or the host fails before the end of the set reaches the disk. So a host failure soon after an answer can roll back a set that its command kept. The next command in the workspace rolls that set back whole: each file takes its old bytes again. Run the command of the edit set again.

## SR1031: no fix for a finding

A move to `[test-deps]` by `sr fix` takes only an entry of the `[deps]` of the package. When `[test-deps]` takes the alias from another package or source, the move cannot add the entry there. Each entry of a dependency names one package from one source. A suggestion of rustc needs a record of each compile, and the same fix on the same bytes from each compile of each required context that reads its file. The finding stays, and the note gives the cause. Make the change by hand.

## SR1032: edit set that did not settle kept

Recovery keeps the whole edit set when another writer changes a file. It also keeps a lockfile when the journal cannot identify its writer. For a missing file, recovery uses its staged bytes or restores its original bytes. A note identifies each incomplete restoration and each temporary file that holds an earlier copy. An I/O error leaves the original bytes in the journal. Correct the reported file error and run the command again.

## SR1033: journal of an edit set unread

subrosa cannot inspect an edit journal or acquire its lease. The message names the path and cause. Unreadable journals stay in place. Check access to that path and retry the command. Inspect the workspace before removing a damaged journal.

## SR1034: ui crate that cannot replace its test

A crate of kind `ui` names with `replaces` the libtest test that it replaces. That test is a `#[test] fn` at the top level, or in an inline module, of a root file of a crate of that name. Its attributes and its body must convert to the set of the `ui` crate, as `sr import` converts them. Each entry of `fail` and `pass` must match, with its `when`, and so must the `when`, the `ignore`, and the `requires`. Else `sr test` fails, and nothing builds. The message names the test and its crate, and the note gives the first difference. Change the `ui` crate to match, run `sr import` again, or remove `replaces` so that `sr test` runs the test.

## SR1035: replaced test in two crates

`replaces` names the crate of a test by its name. The library, the binary, and the test crate `tests/main.rs` of a package can share one name. When the root files of two such crates each hold a test of the replaced name, `replaces` cannot name one of them. Then `sr test` fails, and nothing builds. The note names each file. Rename the test in each file but one, or remove `replaces` so that `sr test` runs each test.

## SR2001: no toolchain found

subrosa has no toolchain for the project. It uses the sysroot that the machine key `toolchains.<name>` names. Else it uses the sysroot that rustup installed for the release that `subrosa.lock` records, when that sysroot holds `rustc`, the standard library of each target of the build, and each component of the root `[toolchain] components`, with no need of `rustfmt` or `clippy`. Else it installs that toolchain from the dist. It runs no rustup proxy and reads no `rustc` on `PATH`. Only `sr import` reads `rust-toolchain.toml`. The lock records no toolchain when the key `dist` names no dist, or when the channel has no channel manifest. The channel manifest can also lack a `rustc` for this host, or no dist serves this host. With no channel, a `rust-version` above the stable release gives this error. So does a key `toolchains.<name>` that names a directory with no `lib/rustlib`, and an MSRV context with no toolchain of its `rust-version`. Set the key `dist`, or name a sysroot with `toolchains.<channel>`.

## SR2002: toolchain probe failed

`rustc -vV` of the selected toolchain did not start, exited with an error, ran longer than 30 seconds, or wrote output that subrosa cannot read. The message gives the reason and the first line of the error output. Repair or reinstall the toolchain.

## SR2003: target capability missing

An artifact dependency selects a target that lacks its standard library, or the target does not support the requested crate type. Install the target's standard library in the selected toolchain, or select a target that supports the artifact. subrosa never substitutes the host for a requested target.

## SR2004: toolchain archive refused

subrosa installs each component of a toolchain from its archive in the dist. The archive does not verify or does not unpack: its SHA-256 differs from the channel manifest that `subrosa.lock` pins, its gzip, xz, or tar is broken, or an entry leaves its directory. subrosa refuses a channel manifest too when its SHA-256 differs from `subrosa.lock` or from its `.sha256` file. A checksum that differs means that the dist or a mirror serves other bytes than the manifest names. subrosa writes no record of the component. Check the `dist` key or the mirror, and run the command again.

## SR2005: a toolchain without a tool

`sr fmt` runs the `rustfmt` of the toolchain of the project, and `sr check` runs its `clippy-driver` where the lints name Clippy. subrosa installs each with a toolchain that it installs, unless the channel manifest of the lock lacks it. A local toolchain, which a machine key names, can lack it: install its `rustfmt` or `clippy` component. So can the sysroot of rustup, whose minimal profile installs neither: run the `rustup component add` command of the help.

## SR2006: a minimum compiler of another release

An MSRV context checks with the exact stable rustc of its `rust-version`. A newer compiler cannot prove that users build the package with the older release. The machine key `toolchains.<release>` names a toolchain of another release. Name a sysroot of that release, or remove the key, so that subrosa installs the toolchain that `subrosa.lock` records.

## SR2007: a nightly role with no nightly

`--sanitize` builds with the toolchain of the `nightly` role, because only a nightly compiler accepts `-Zsanitizer`. A machine key `toolchains.<name>` names a local toolchain for the role, and that toolchain is a stable or beta release. Name the sysroot of a nightly, or remove the key, so that subrosa installs the nightly that `subrosa.lock` records.

## SR2008: a sanitizer that the toolchain refuses

`--sanitize <kind>` probes each target of the plan with `rustc --print cfg -Zsanitizer=<kind>` before any compile. The toolchain refuses the sanitizer for the target, and the note gives the line of rustc. LeakSanitizer has no support on macOS. No sanitizer works with the static libc of a musl target. Build for another target, or with another sanitizer.

## SR2009: a target with no profile runtime

A coverage run instruments each unit of a member with `-C instrument-coverage`, which links `profiler_builtins` from the standard library of the target. The toolchain ships it for the hosts and the musl targets. A target with no standard library, such as `wasm32-unknown-unknown` or a `*-none` target, has none. Measure coverage on a target whose standard library holds it.

## SR3001: native manifest exists

`sr import` writes a `subrosa.toml` beside each `Cargo.toml` of the workspace. A `subrosa.toml` with the bytes of the import counts as written, so an import that stopped completes when it runs again. A `subrosa.toml` with other bytes stops the import, and the note names each one. Run `sr export` to keep each `subrosa.toml` with its edits, or remove them to import again and lose the edits. A Cargo file that starts with the line of the export came from `sr export`, so it is no input: edit `subrosa.toml`, then run `sr export`. When no `subrosa.toml` is left at the root, restore the Cargo files, for example from git, or restore `subrosa.toml`.

## SR3002: key not imported

A key of a Cargo manifest has no native home, so `sr import` does not write it: for example `badges`, `package.metadata`, or a profile value that native profiles lack. A key that Cargo does not read gives SR3002 too. So does a setting that a Cargo build inherits and subrosa does not support, such as `RUSTFLAGS`, or a configuration file of a member or outside the root. The note gives the reason and the way of subrosa. Of two forms of one configuration file, the import reads the one that Cargo or rustup reads. Review each omitted setting before adopting the native manifest. Apply the replacement in its note when available.

## SR3003: key imported later

subrosa does not import the key of Cargo yet, so `sr import` names it and writes nothing for it. A URL-scoped patch stops import and export before either writes a Cargo file. Keep the Cargo configuration for builds that depend on this setting. For a blocked import, review the named patch.

## SR3004: the meaning changes between Cargo and subrosa

A key is imported, but its meaning changes. Native feature unification replaces the resolver of Cargo. Native lints cover each crate. A git source with no reference takes its default branch, and a short `rev` takes its full revision. `sr export` gives the code too, for a native item that Cargo reads with another meaning: Cargo unifies the features of a dependency over the packages that one command selects, and gives each dependency of a package to each crate. Compare the reported changes with the feature, dependency, and lint behavior your project requires.

## SR3005: import differs from Cargo

After `sr import` writes the native manifests, it loads them and lowers each `Cargo.toml` as a dependency package. A package whose two lowerings differ, or a path dependency that does not lower, is a bug in the import. Run `sr report SR3005`, and attach the manifests to the report.

## SR3006: machine policy not written

A key of the Cargo configuration is machine policy in subrosa, so `sr import` does not write it into the project. Examples are a source replacement, a credential provider, and `net.offline` or `CARGO_NET_OFFLINE`, which the machine key `offline` holds. The `path` of a local toolchain in `rust-toolchain.toml` is the machine key `toolchains.<name>`. A source replacement is the machine key `index` or `registries.<name>.mirror`, and a vendored source becomes the root `[vendor] dir` (SR3004). Add the line from the import report to the machine configuration.

## SR3007: import files not written

`sr import` writes each `subrosa.toml` and `subrosa.lock` as one set of new files. When a file that it read changed before the write, or when a write fails, it writes nothing. When the load of the result fails, it removes the set again. Then it writes the export over each Cargo file that it read, as one edit set. A file that changed since, or a write that fails, gives SR3007 too: the native files stay, and each Cargo file keeps its bytes. The message names the file and the cause. Run `sr import` again.

## SR3008: a native facility replaces the item

subrosa does what a setting of Cargo asks for in its own way, with no key, so `sr import` writes nothing for it. subrosa keys and reuses each compile itself, so it runs no wrapper of rustc (`build.rustc-wrapper`, `RUSTC_WRAPPER`). It keeps each output in its store, so it takes no target directory (`build.target-dir`, `CARGO_TARGET_DIR`). The trial of `sr import --check` also names each question that build-time code asks Cargo: a query such as `cargo metadata`, or a Cargo file that the tracer serves. subrosa answers it from the facts of the build. Use the native facility named in the note. Verify that it supplies the result your tool needs.

## SR3009: a flag of each run replaces the item

A setting of Cargo has its home in a flag that each run of subrosa takes, so `sr import` writes nothing for it: `build.profile` is `--profile <name>` and `term.color` is `--color <when>`. Add the flag from the note to each command that needs this setting.

## SR3010: the import writes a legacy form

subrosa takes a form of Cargo for 12 months as a legacy form, and `sr import` writes it: the test layout of Cargo (`test-layout = "cargo"`), and a `--cfg` of the flags of rustc of `.cargo/config.toml`, which stays in its `[target]` entry. Each build then warns with the code of the form. Migrate the reported setting before the removal release named in its note.

## SR3011: a tool of the project builds through Cargo or reads its files

A file or a `metadata` table of the project configures a tool that builds through Cargo or reads its files, such as trunk, Dependabot, or cargo-deny. A test can also run Cargo through a test dependency, such as trybuild or escargot. subrosa gives a test the `cargo` of the locked toolchain, which it installs beside `rustc`, as `CARGO` and first in `PATH`, as `cargo test` gives its own. `sr import` names each tool with what replaces it in subrosa. Keep the Cargo files that the tool reads while it runs. For each trybuild test that it can read, `sr import` writes a crate of kind `ui` that replaces the test (SR3004). The line of a test that it keeps gives the cause.

## SR3012: the export leaves out a native item

`sr export` writes the Cargo files of a project from its native files. An item of the native files that has no Cargo form stays out of them, and the line names it with what Cargo does: a policy that Cargo does not check, a table that Cargo reads from `.cargo/config.toml`, the `public` and the `cfg` of a dependency, or a `ui` crate. subrosa still reads each one. Review each omitted item. Run the corresponding native checks when Cargo cannot enforce the policy.

## SR3013: the Cargo files that git tracks differ from the export

`sr ci` checks that each Cargo file that git tracks holds the lines of its export, because other tools read it. A note names each file that differs, such as a `Cargo.lock` whose version a bot raised, and each tracked file that the worktree lacks. A note also names the `Cargo.toml` of a member that git does not track while it tracks the root `Cargo.toml`. A member in another repository, such as a submodule, needs no such file. CRLF line endings match LF ones. The check compares no untracked file. Run `sr export`, then commit each file.

## SR3014: the project has no Cargo form

`sr export` writes nothing when an item of the native files has no Cargo form at all: a package with two library crates, two domains that bind two versions of one compatibility line of a package, or two entries of one dependency of a package that differ. Apply the change in the diagnostic to the named item. Run `sr export` again.

## SR3015: Cargo needs a package that the lock lacks

Cargo locks optional dependencies named by weak feature references such as `dep?/feature`. `sr export` resolves them at the native package versions. A restricted target list can omit packages that Cargo requires on other platforms. Apply the target or dependency change named in the diagnostic. Run `sr export` to write the Cargo lock.

## SR3016: the private copy cannot hold the directories of the build

`sr import --check` imports into a private copy, so no build-time code writes a saved file. The copy holds the workspace, and each directory outside it that holds a path package, each with its checkout. The workspace has no bound. The levels above it and the directories outside it can hold 1048576 files and 4 GiB together. The note names the directory where the copy passes that bound, such as a home directory. The preview relocates absolute package paths into the copy. The message names any path package that the copy cannot contain. The preview removes its copy. Run `sr import` in a clean worktree, which makes no copy, and review the changes in git.

## SR4001: source not available

A plan reads the registry tree that the lock names under `src-v1/<name>-<version>-<checksum>` in the store. For the default crates.io registry, subrosa checks Cargo's sparse registry cache for the locked `.crate` file before downloading it. The registry's `config.json` names a download URL or a local archive in its `dl` field. For a local index, check that `config.json` and the archive both exist. With `[vendor] dir`, subrosa reads every registry archive from the directory that `sr vendor` populates. subrosa acquires the tree of a git revision through git.

## SR4002: units form a cycle

The inputs of the units of a plan form a cycle, so no unit can build first. The message names each crate on the cycle. Remove one of the dependencies.

## SR4003: unknown package, feature, or profile

A request names a package that is not a member, a feature that no root package declares, or a profile that does not exist. Or a dependency entry requests a feature that the package does not declare, or links a package that has no library. Or no package holds the path of `sr editor`, or no crate root holds the path of `sr fmt --stdin`. Or `sr fuzz` names a crate that is no fuzz crate of a root package, or no root package has a fuzz crate. Check the named package, feature, profile, crate, or path against the manifest of the selected workspace.

## SR4004: RUSTFLAGS is ignored

A native project does not read the `RUSTFLAGS` environment variable, because a flag of the shell would change builds that the project does not declare. The warning names the typed home of each flag that has one: a profile key, `[lints]`, `[cfg]`, or the `cfg` list of a dependency. Put each other flag in the `rustflags` of a profile.

## SR4005: target not declared

`[toolchain] targets` in the root `subrosa.toml` closes the target set of the project, and the lock holds the requirements of those targets alone. A build for another target, also the target of an artifact dependency, could need a requirement that the lock lacks. Add the target to `[toolchain] targets`, or build for a declared one. A build script and a proc macro build for the host, whose set stays open.

## SR4006: no single crate to run

`sr run` runs one binary or example of the root packages: the one that `--bin` or `--example` names, or else the `default-run` of the root package that sets it, or else the one binary of the root packages. The root packages have no such crate, or more than one, or its package does not enable each feature that its `requires` names. The note lists the crates that can run. `sr fuzz` gives it for a fuzz crate that the plan leaves out, because its package does not enable each feature that its `requires` names. Select a listed binary with `--bin` or example with `--example`. Enable its required features.

## SR4007: manifest disagrees with the index

A plan checks each edge that it reads in the lock against the manifests in the store. A broken lock resolves again against the index. The lock came back with the same records, so the manifest of a package and the index record of its version state another requirement, `links` value, or `rust-version`. The notes name each one. Report the package to its registry.

## SR4008: archive refused

subrosa verifies the archive's SHA-256 against the lock and checks its gzip and tar before publishing a tree. It refuses an entry outside its package directory or a name that differs between hosts. Unpacked entries may total at most the larger of 512 MiB and 20 times the compressed size. subrosa refuses a Cargo cache archive over 512 MiB or one that grows during the read. For a damaged crates.io cache archive, run `sr fetch --locked` online. For a registry or mirror, check that it serves the archive named by the lock.

## SR4009: vendor directory not written

`sr vendor` writes the sources of each lock into the directory that the root `[vendor] dir` names, `vendor` by default. It replaces a vendor directory of subrosa or of Cargo, and an empty directory. A directory that holds other files stays as it is, so name another directory or remove the files. For a write error, check space and write access at the named path. Run `sr vendor` again.

## SR4010: package without its registry

`sr package` archives a package for the registry that its `publish` names. A package with no `publish` is private, so no registry takes it. A `publish` that names two registries leaves the registry open, so `--registry` names one of them. A registry that its `publish` does not name takes no archive of it. For a publishable package, choose a registry listed in `publish` and pass its name with `--registry`.

## SR4011: edge that a registry cannot hold

A consumer gets each dependency of a published package from a registry. A path or a git dependency, an edge to a member that does not publish to the same registry, and the need of built files of a package have no form in a registry. A normal or a build dependency of this kind stops the archive. A test dependency of this kind is left out, because no consumer builds the tests of a dependency. Publish the member, or depend on a version of a registry.

## SR4012: file that the archive cannot hold

The archive holds the files below the directory of its package. A build that reads a file outside that directory and below the root fails in each consumer, so `sr package` names the file and the action that read it. The archive also holds no link to a directory, no path that the unpack of a consumer refuses, and no more bytes than that unpack takes: 512 MiB, or 20 times the archive. Move the file into the package, or stop the read.

## SR4013: archive that does not build as a dependency

`sr package` builds its archives as a consumer gets them from a registry: in a scratch root of its own, with the default features, and with no feature, `[patch]`, or file of the workspace. A build that passes only in the workspace fails here. The errors above name the package and the path from the scratch root. Turn on each feature that the package needs on its own edges, or `--no-verify` writes the archive with no build.

## SR4014: test edge left out of a cycle

A warning: the package tests with a member that publishes, and that member needs the package through its normal or build dependencies. Neither could publish before the other, so the published form leaves out the test edge, and the tests of the published package do not build where they need that member. Each other test edge to a member that publishes stays, and that member publishes first. Move shared test helpers into a package that both packages can use without a dependency cycle.

## SR4015: mutually exclusive features

A required unit enables more than one feature from a declared feature group. Each note names an enabling cause. Select one feature from that group, or change the required feature contexts. Groups do not change dependency resolution. The policy `all` selects the first feature of each group. Transitive feature edges can still cause a conflict.

## SR4016: unused dependencies unverified

A required check cannot prove whether each dependency entry of a first-party package is used. Each note names the missing work: a compile with no record of unused externs (a toolchain before 1.79), an entry that no required crate receives, or a compile that failed. Fix each cause, then run `sr check --all-contexts` again. Some entries give only a warning, because code that no required context compiles can use them. These are an entry that only doctests can use, and an entry whose condition no required context meets. An entry of a crate that sets the level of `unused_crate_dependencies` itself also warns, and so does an entry that a source names under another `cfg`. So does an entry under a feature that the required contexts never turn on or never turn off. The feature policy `each` checks each feature both ways. An entry that only nightly crates can use on a stable toolchain warns too (SR4022). For an unmet condition, run `sr check --all-contexts --target <target>`. The `[lints]` level of `unused_crate_dependencies` sets the severity of the other findings: `warn` gives a warning, and `allow` turns the check off.

## SR4017: unused dependency

A dependency entry of a first-party package has no use in any required context: each crate that receives it recorded that it does not use it. A use in a binary or a test keeps the entry, and so does an entry that only enables features of a package that another edge reaches. Remove or rescope the entry. When the library has doctests, a `[deps]` entry moves to `[test-deps]` instead, because a doctest can still use it. An alias in `[policy.allow] unused-dependencies` keeps the entry (SR4025). The `[lints]` level of `unused_crate_dependencies` sets the severity, as for SR4016.

## SR4018: attribute of an owned lint

`sr import` found a crate attribute that names `unused_crate_dependencies`. subrosa checks that lint once for each package, across each crate and context (SR4017). A crate with the attribute leaves the lint to rustc, as under stable Cargo, so the check of its package stays unverified (SR4016). Remove the attribute, then set the level of the lint in the `[lints]` table of the package.

## SR4019: unused private feature

No required context enables a feature of a private package: no edge of a member, no default, and no context of the feature policy enables it, and no crate requires it. Run `sr fix` to add the feature to the package policy. A publishable package keeps each feature, because its users can select one. A package that no member depends on keeps each feature, and so does a package with a binary, because the command line enables them. Each feature that those features enable stays too, and so does each feature that a conditional entry can enable. `sr query invariants` lists such a feature as unverified.

## SR4020: a package above the minimum compiler

An MSRV context reaches a member or a path package whose `rust-version` is above the compiler of the context. The users of the root package build that package with that compiler too, so the root package breaks its promise. Raise the `rust-version` of the root package, or lower that of the package.

## SR4021: an edition above the minimum compiler

A package states a `rust-version` below the first release of its edition: 1.31 for 2018, 1.56 for 2021, and 1.85 for 2024. A manifest with no `edition` takes 2024. That compiler cannot read the edition, so `sr check --msrv` fails before each context and starts no compiler. Cargo refuses such a manifest when it loads it, so `sr package` and `sr publish` refuse the package and build nothing. Raise `rust-version`, or set an older `edition`.

## SR4022: a crate for a nightly compiler

The crate prelude of a crate holds `#![feature(..)]`, which only a nightly compiler reads, and the toolchain of the project is not nightly. rustc refuses the attribute, also under Cargo, so no required context checks the crate, and `sr check --all-contexts` passes without it. A test or a bench with `#![feature(test)]` is the usual case. An entry that only such crates can use stays unverified (SR4016). Check the crate with a nightly toolchain, or remove the attribute.

## SR4023: an undeclared cfg

A condition in a source of a package names a cfg, or a value of one, that the package does not declare, so rustc reports `unexpected_cfgs`. `sr check --all-contexts` names each such condition of each required context once for the package. The `[lints]` level of `unexpected_cfgs` sets the severity: the default `warn` reports a warning, and `allow` turns the check off. A source attribute can allow the lint, so `sr query invariants` never reports this invariant as passed. Declare the name in the `[cfg]` of the package, or remove the condition.

## SR4024: an unreachable `pub` item

A `pub` item of a package is visible to no other crate, so rustc reports `unreachable_pub`. subrosa checks it only when `[lints]` sets that lint: `warn` reports a warning, and `deny` or `forbid` an error. `sr check --all-contexts` names each such item of each required context once for the package, with the visibility that rustc suggests. A source attribute can allow the lint, so `sr query invariants` never reports this invariant as passed. Give the item that visibility, or remove it.

## SR4025: a stale allowance of an unused dependency

An entry of `[policy.allow] unused-dependencies` in the root manifest allows each alias that it names, also an unused one. An alias is stale when it allows nothing: each entry of that name has a use, the package declares no such entry, or no such package exists. A use that a macro generates keeps the alias, because another target can leave the entry unused. A stale alias fails `sr check --all-contexts`, so the list only gets shorter. It warns when the `[lints]` level of `unused_crate_dependencies` is `warn`, or when its `reason` starts with `imported`, as `sr import` writes it. Run `sr fix` to remove each stale alias, and each entry that then allows nothing.

## SR4026: a profile that instruments nothing

`sr test --coverage <format>` runs the tests in the built-in profile `coverage`, which instruments each unit of a member. With `--coverage`, `--profile` must name `coverage` or a custom profile that inherits it. Another profile, also `--release`, instruments no unit, so the report would be empty. `sr fuzz` builds in the built-in profile `fuzz`, which gives each unit of the target the coverage of libFuzzer. Its `--profile` must name `fuzz` or a custom profile that inherits it, because libFuzzer finds no new input with no coverage. Remove the profile override to use the default coverage or fuzz profile.

## SR4027: two documented crates with one crate name

rustdoc writes the docs of a crate into the directory of its crate name, so the doc directory holds one crate of each name. As `cargo doc` does, subrosa first leaves out the crates of the host and the older versions of one package. When two crates of one name still stay, the crate of a member stays, else the first crate of the plan. The warning names each crate that the docs leave out, and the crate that stays. A link to a crate that the docs leave out goes to the directory of its name. Cargo documents both crates there and warns of an output filename collision. When the docs leave out the crate of a member, rename one of the crates, or give one of them `doc = false`.

## SR4028: no page to open

`sr doc --open` opens the page of the first root crate of the request. The root crates are the library and the binaries of each package that the request names. A crate with `doc = false` is no root crate. When the request documents no root crate, there is no page to open. The docs that the request built stay, so the exit code stays 0. Select a package with a documented library or binary, then run `sr doc --open` again.

## SR4029: two packages under one dependency name

Two entries link different packages under one local name on the target of a crate. The diagnostic names both packages, the target, and the requirements. Give different packages different local names. For two versions of the same package, use a common requirement or conditions that cannot apply together. `sr lock` checks versions that must agree on a declared target or everywhere under one condition. An entry of `[deps]` and an entry of `[test-deps]` with no common version take a version each, as in Cargo. Then each crate that links one of them builds, and only a test crate, which links both, stops.

## SR5001: no store

A build writes each output into the store, which the `store` configuration key names. Its value is empty. Set it to a directory, or remove the empty value to use the default. Without a store, nothing builds, and no build has an event log.

## SR5002: the store failed

A file effect in the store failed: an output directory, a record, a dep-info file, the final flush, or a change of the private copy of `sr import --check`. The message names the path that failed, then the error of the host. Results that the build published before the error stay valid. Check free space and permissions at the reported store path. Correct the filesystem error before you repeat the command.

## SR5003: build failed

A compile failed, or the `[lints]` of the project deny a warning that it reported. The diagnostics are above. A note gives what rustc wrote outside its diagnostics, such as a panic or an internal compiler error, and names a compile that failed with no error. When the kernel refused a write of a proc macro, a note names each path and what the compile can write. A note names each shell variable the failed process read that the build environment omitted. Each action that does not need the crate still ran. The next build reuses its result. A compile that failed only for a denied warning keeps its result too. In `sr ci`, the help gives the command that compiles the crates of the check again. Fix the first compiler error or denied lint. In CI, rerun the compile command shown in the diagnostic.

## SR5004: a tool cannot start

A program cannot start. It is the program of an action, such as `rustc`, the program of `sr run`, or an extension. It can also be the `sr` of a phase of `sr import --check`. The message names the program and the error of the host. The browser of `sr doc --open` that cannot start or open the page gives a warning, and the exit code stays 0: the docs exist. Check the named program path and execute permission. For a browser failure, open the generated page directly.

## SR5005: another tree for one key

An action built a tree that differs from the tree in the record of its key. The first record stays. It is not an error, but a key misses an input, or a tool is not deterministic. Compare the outputs for the two tree digests. Check the action for undeclared inputs or nondeterministic output.

## SR5006: event log not written

A build ran, but subrosa could not write its event log into the state directory of the workspace in the store, or the mark that names the build there until it writes its log. The build and its results are correct, and the next build that runs writes a new log. With no mark, a kill of the build goes unseen by `sr query timings` and `sr why rebuild`. Restore write access and free space in the workspace state directory. Run the build again to record its events.

## SR5007: no event log

`sr query timings` and `sr why rebuild` read the newest event log of the workspace. Each build that runs writes one into the state directory of the workspace in the store. No build of this workspace wrote one, or the newest one is damaged or comes from another version of subrosa. Or the newest build ended before it wrote its log: a kill, an interrupt, or a crash stopped it. Then the newest log is of an older build, so subrosa shows none. Run `sr build` or `sr check`, then ask again.

## SR5008: no action of the crate

`sr why rebuild` reads the newest event log of the workspace, and the last build that ran has no action of the crate that you named. Check the name of the crate, or build it, then ask again.

## SR5009: a build script failed

The build script of a package exited with a code other than 0, wrote `cargo::error`, or wrote a line that Cargo refuses. A kernel memory kill reports the observed peak. The diagnostic holds each message and the head of the output of the script. When the kernel refused a write of the script, a note names each path and what the script can write. A note names each shell variable the failed script read that the build environment omitted. Each action that does not need the package still ran. When rustc found no standard library of a target (E0463), as in a nested `cargo build --target`, a note names the target. The help then gives the line of `[toolchain] std` that adds it. Fix the first error from the build script. For a denied write, direct the output to the permitted directory.

## SR5011: a build script ran a command of Cargo

The build script of a package ran a command of `$CARGO` that subrosa does not answer. subrosa answers `metadata`, `locate-project`, and `--version` from the facts of the build, and fails each other command. When the script then fails, this error names each command. When the script goes on, its result stands, and the build warns for each command. For a nested build, the help names the package, target, artifact entry, and variable that replace it. A known builder crate gets its recipe. Use native `artifact` dependencies for built files.

## SR5012: an input changed while its action ran

A file that an action read changed while the action ran, or its times cannot show that it did not. subrosa keeps no result of that run, so the next build runs the action again. The build goes on with the outputs of that run. When the file shows a change from another writer than the build, the build then fails with SR5032. Times that only cannot show that the file stayed, such as times in whole seconds just before the run, fail nothing. Let writes to the named input finish, then rebuild the affected crate.

## SR5013: a final artifact cannot be written

After a build, subrosa copies the selected public products from the store into `target/`. A copy, or its rename onto the file in `target/`, failed. `sr doc` also writes its doc directory, `target/doc`: the copy of the docs of the dependencies, or its state. `sr test --run-bundle` writes each file of the tests of its bundle into `target/`. `sr test --verify-reuse` writes the output of each pass that differed below `verify-reuse/` in the profile directory of `target/`. The message names the file and the error of the host. The store keeps each result. The next build writes a final file again, and the next verification that differs writes its output again. Close programs that hold the destination open. Check its write access and free space, then repeat the command.

## SR5014: the tracer does not serve the host of the toolchain

The toolchain runs on a host that this tracer cannot observe. Linux x86_64 and AArch64 releases carry tracers for GNU and musl toolchains of the same architecture. macOS supports arm64. Windows supports x86_64. Select a toolchain for a supported host.

## SR5015: a file of `tests/` that no compile reads

A package has one test crate, `tests/main.rs`, and each other file of `tests/` is a module of it. subrosa never reads `mod` items, so it learns which files a test crate reads from the compile. No compile of the build read this file: no `mod` item names it, or a cfg excludes its `mod` item in this build. Add `mod <name>;` to `tests/main.rs`, or declare the file as a crate in `[crates]`. A file in a directory of `tests/` gets no warning.

## SR5016: a native compiler or linker cannot start or prepare its inputs

A Mac build script needs the selected C or C++ compiler and SDK. A Mac link resolves immutable object paths before clang runs. A managed MSVC link uses stable temporary paths before LLD runs. Its arguments cannot be prepared, or the linker cannot start. The compiler reports the failed link. On each target, subrosa also gives stable object names to the archive of each incremental library after its compile, so that each store builds the same archive. When it cannot read that archive, the message names the package. subrosa publishes no result of that action. Check the compiler, linker, SDK, or input path named in the host error. Restore the missing tool or file.

## SR5017: a test or a bench failed

A run of `sr test`, `sr bench`, or `sr fuzz` failed: a case failed, or the binary of the run did not exit with 0. subrosa prints the output of each failed run first, then SR5077 for each failed case, or SR5062 for a failed campaign of `sr fuzz`. Follow the preceding case or fuzz diagnostic to reproduce the failure. Fix it, then repeat the original command.

## SR5018: format drift

`sr fmt --check` found a crate root that rustfmt would rewrite. subrosa prints the diff of rustfmt first. A note names each crate root that drifts. Run `sr fmt` to rewrite them.

## SR5019: rustfmt failed

rustfmt could not check or rewrite a crate root, or format the text of `sr fmt --stdin`, for example because a file does not parse. Correct the syntax or file error in the rustfmt output, then run `sr fmt` again.

## SR5020: a filesystem has no headroom

A filesystem that a command writes has fewer free bytes than its floor, a quarter of the machine key `store-free`. Below the floor, a build waits while its command removes what it can: temporary data, unused incremental slots, and outputs that nothing holds. It fails only when nothing is left to remove. The error names the filesystem, its free bytes, and the floor. A build that stops also names the bytes that the running commands hold, and the crates that it skips. Free space on the filesystem, or lower `store-free`.

## SR5021: the store does not verify

`sr store verify` read a file of the store that does not hold what its record or its name gives: a record that does not open or decode, an output directory or a source tree with another digest, or a blob or a file of a toolchain whose digest differs from its name. The error names the file, its record, and both digests. Remove the file, or the whole store, and build again. A source tree, `src-v1/<tree>`, that does not verify comes again with the next build after its removal.

## SR5022: cleanup left a file

A sweep of the store, `sr clean`, or the end of `sr import --check` could not remove a file or a directory. For example, a build or a test holds `target/`, or a program on Windows holds the file. The warning names the path. Close the process that holds the path. Repeat the cleanup operation.

## SR5023: machine admission failed

subrosa cannot start or use this user's machine admission service. The diagnostic names the failed resource. When the service ends, each client starts the next service and goes on: its processes keep their CPU slots, and each wait goes to the next service. A client that cannot start the next service stops its process trees before their CPU slots return. A memory request that cannot fit reports its required capacity. Restore access to the named resource. For a request above capacity, reduce its memory requirement or use a larger host.

## SR5024: a test ran longer than its timeout

A process of `sr test` ran longer than its `timeout`, so subrosa stopped its process tree. The first group of the root `[test]` that takes the case and sets `timeout` sets it, else `[test]` itself, and the help names that table. A libtest case runs in a process of its own, so only that case failed. In a doctest or a custom harness, each selected case that had not ended failed. For a fuzz crate, `timeout` applies to each input, and libFuzzer fails the input that it ran. A retry of `retries` runs the failed cases again. Raise `timeout`, or make the test end sooner.

## SR5025: a slow test

A test process exceeded its `slow` limit. The warning gives the longest attempt and the table that sets the limit. The first matching group that sets `slow` supplies the limit. Other cases use the root `[test]`. The run keeps its outcome. The warning names each libtest case that ran in its own process and exceeded the limit. Make the test faster, or raise `slow`.

## SR5026: a flaky test

A case of a run of `sr test` failed, then passed when its `retries` ran it again. The first group of the root `[test]` that takes the case and sets `retries` sets them, else `[test]` itself. subrosa counts the case as passed and names it here. A case that fails on each attempt stays failed. Make the test give one outcome on each run.

## SR5027: the JUnit report cannot be written

`sr test --junit <file>` writes the JUnit report of each run to the file, and subrosa cannot write it. The error names the file and the cause. The runs keep their outcomes. Name a file in a directory that exists and that subrosa can write.

## SR5028: a test run has no recorded outcome

`sr test --failed` runs only the cases whose last recorded outcome failed. subrosa records the outcome of each case of each run. This run unit has no record: it never ran in this workspace, or GC removed its record. Let this run finish to record the outcomes. A later `sr test --failed` can use them.

## SR5029: work waits for machine admission

The machine admission service holds work back. The reason is `cpu` for CPU slots, `memory` for a memory reservation, `pressure` for low available memory, or `exclusive` for work that needs an idle machine. A memory wait gives the requested and available bytes for one waiting request at its scheduling decision. Notes identify up to three commands that hold CPU slots. Each note gives the process ID, CPU slots, reserved bytes, command, and directory. A holder can be this command. Work continues when capacity returns. Without a terminal, each reason must last five continuous seconds. The command warns once per reason. A terminal shows the wait on its live line. Wait, or stop a holder that a note names.

## SR5030: a required check did not pass

A required CI check failed or lacks an input. Each failed check gives its diagnostic. The summary names each missing input. Restore the verified snapshot when the supply-chain check cannot read it.

## SR5031: subrosa writes no step summary

In GitHub Actions, each command appends one section to the file that `GITHUB_STEP_SUMMARY` names. subrosa cannot write that file, or the section would take the file of the step past 960 KiB. GitHub shows at most 1 MiB of summary for one step, and it drops a summary near that size. The log and the annotations stay. Run a command whose summary is large in a step of its own.

## SR5032: an input changed while subrosa used it

Another writer changed a file while the command used it, so the result could mix two states of the inputs. The command fails and publishes no part of its result. A file that the command wrote does not count, and neither does a file in the store or in `target/`. The store keeps each result record, so the next run reuses each one that still holds. The message names the file. Run the command again.

## SR5033: a test crate did not run for its `requires`

A crate of a root package of `sr test`, `sr bench`, or `sr fuzz` names features in its `requires` that the request does not enable. The plan leaves the crate out, so none of its tests ran, or no campaign of the fuzz crate ran. `cargo test` skips such a crate with no message. Enable the features with `--features`, or remove them from `requires`.

## SR5034: a plan of `sr ci` has no source

A plan of `sr ci` binds the commit of `HEAD` and each change of the worktree, so that each shard can check that it runs the same source. A host can check no other source without git. The message gives why git cannot compare the worktree with `HEAD`. Create the plan and run each shard in a Git worktree of the commit to check.

## SR5035: a plan file is not intact

`sr ci --partition` and `sr ci verify` read a plan file, and check the ID of each item and the digest of the plan, which covers each item and the status of each obligation. The file holds no plan, another version of it, a record of another shape, or a record that changed after `sr ci --plan` wrote it. The message names the first fault. Give each shard the file of one `sr ci --plan --format json`.

## SR5036: a plan is of another source or release

A plan, its shards, and `sr ci verify` must run one release of subrosa. Before it runs, `sr ci --partition` also checks the commit of `HEAD`, each change of the worktree, the build toolchain, and the policy against its plan. One of them differs, so the shard runs nothing, because its results would not count. The message names the first input that differs. Generate a new plan, or use the release, commit, toolchain, and policy that produced the existing plan.

## SR5037: edit set failed in the workspace

The candidate passed in its copy. After the write of its edit set, the check of the same request in the workspace failed. Another writer changed a file after the copy, or an action read a path outside the root. subrosa rolled the edit set back. The notes give each cause. Run the command again.

## SR5038: candidate workspace unavailable

subrosa could not prepare the private workspace, validate an input, or protect a saved file during a draft check or test. The message gives the cause. For an unsaved buffer, save the document and run `sr check` to get a verdict.

## SR5039: a test left a process running

A process of a test ended, and a process that it started still ran 100 ms later. subrosa killed the process tree of the test, and the test keeps its outcome. Such a process can hold a port, a lock, or a file of the next test. Wait for each process that the test starts, or end it before the test ends.

## SR5040: fixes rolled back

`sr fix` writes the fixes of each round as one edit set, then checks each required context again. That check had an error that the check before the round did not have, so subrosa rolled the round back, with each lock that the check wrote. The rounds before it stay. The notes give each new error. Make the fix by hand.

## SR5041: the shard records do not cover a plan of `sr ci`

`sr ci verify` checks that the shard records cover each assignment of the plan. An assignment verifies when one record of its shard binds the plan, its source, and its toolchain, ends, and covers the assignment with work that ran or reused its result. A note names each assignment that did not verify, and why: no record, a record of another plan, two records, a record that did not end, or work that failed. A test count or an exit code proves nothing. A required check that the plan does not mark `planned` never verifies. With `--base`, a note also names each failure that the records of the base commit have too. Run each shard that did not verify again, and give the record of its last run.

## SR5042: a shard record cannot be written

`sr ci --partition --record <file>` writes the shard record of the shard to the file: its `shard` record before the shard runs, then the rest when it ends. The file cannot be written: its directory is missing or cannot be written, or the disk is full. A shard that cannot start its record runs nothing. Give `--record` a file in a directory that subrosa can write.

## SR5043: a shard record of `--weights` gives no weights

`sr ci --plan --weights <record>` weighs each item of the plan by the work that the shard records of an earlier run recorded. The file cannot be read, or it holds no intact shard record of this version. The message gives why. The plan weighs the items of that record by the store, as with no record, so the shards can balance less well. Give `--weights` the files that `sr ci --partition --record` wrote.

## SR5044: a bundle cannot be written

`sr test --bundle <file>` writes the plan of the tests and each file that they need to the file. The file cannot be written: its directory is missing or cannot be written, or the disk is full. Give `--bundle` a file in a directory that subrosa can write. Write it outside the worktree, or below an ignored path: an untracked file changes the source that the plan binds.

## SR5045: a set of files cannot be written

`sr test --bless` writes the `<case>.stderr` file of each compile-fail case, and `sr fuzz --minimize` writes each merged corpus, as one set of files. Each writes under the lock of the workspace, and only over the bytes that the run read. A file changed after the run read it, a write failed, or the lock did not open. The error names the file and the cause, and subrosa writes no part of the set. Run the command again. When a corpus file has the SHA-1 name of other bytes, rename it first.

## SR5046: the cases of a ui crate are ignored

The `ignore` of a crate of kind `ui` holds in this context, so `sr test` builds and compares none of its cases, as `cargo test` ignores the trybuild test that holds them. Its condition can test a feature, the target, or the compiler: `rustversion = "nightly"` holds only on a nightly toolchain. The note gives the condition. Run the cases where it does not hold, or remove the `ignore`.

## SR5047: the words of sr test select no test

The words of `sr test` before `--` select its tests: `package:<pattern>`, `crate:<pattern>`, `test:<pattern>`, `kind:<kind>`, or a part of a test name, each also after `!`. In a pattern, `*` stands for any text. No test of the run meets the words, so the run fails, because a typo must not pass. With `--since`, a run of no test passes when `--since` leaves out a crate that the words can select. A term that can select no crate, such as `package:nope`, still fails. A part of a test name selects each libtest binary and the doctests of each library, so with `--since`, a typo in a test name can pass. Name a package, a crate, a kind, or a test that the run holds.

## SR5048: work waits for the lock of the workspace

Another process holds the workspace lock while it validates and publishes an edit. The notice identifies the holder when its record is available. subrosa waits up to 30 seconds. An interrupt or timeout ends the wait and leaves the holder in control. Wait for the process that holds the lock. Repeat the command if the wait expires.

## SR5049: a command wrote more than the store budget

A command wrote more bytes into the store than the machine key `store-size` allows. The store cannot hold the working set of the command in its budget, and no sweep removes what the command uses. The warning names the budget, the bytes that the command wrote, and the class of the largest part. Raise `store-size`, or write less, such as less debug information.

## SR5050: a project root whose path is not UTF-8

The real path of the project root is not valid UTF-8. rustc refuses an argument that is not UTF-8, and each compile names the root, so each compile below it fails, as under Cargo. subrosa refuses each build there before its first action, so a warm store cannot hide the fault until the first edit. A note names the directory whose name is not UTF-8. Rename it, or move the project.

## SR5051: the store belongs to another user

On Unix, the store root that the `store` key names belongs to another user, who is not user 0. That user can put a result into the store that your build then runs or links. The notes name both user IDs. On NFS with `all_squash`, or behind an EFS access point, each user writes as one owner, so each root there fails this check. Set `store` to a directory of your own on a local filesystem. A root of user 0 passes, and user 0 passes with each root. subrosa makes a new store root with mode 0700, and changes the mode of no root that exists.

## SR5052: a compile-fail case does not give its expected diagnostics

A case of a crate of kind `ui` must fail to compile, and its normalized diagnostics must equal its expected file `<case>.stderr`. The message gives the reason: the diagnostics differ from the file, the file is missing or does not read, or the case compiled. The output of the case shows the diff or the diagnostics. Review the diff. Run `sr test --bless` only if the new diagnostics are correct. Fix the source if the case unexpectedly compiled.

## SR5053: two crates give one final file

Two crates of one build give one file in `target/`. Examples are two crates of one name and one kind in two packages, and a binary and a fuzz crate of one name. On an MSVC target, a binary and a `cdylib` of one name share the PDB `<name>.pdb`. On a volume that ignores case, such as APFS and NTFS by default, names that differ only in case also give one file. One crate places the file, in this order: a binary, an example, a fuzz crate, a `cdylib`, and a `staticlib`. Of two crates of one kind, the package whose name sorts first places it, else the first crate of the plan. The notes name both crates. The other file stays in the store, and each build warns again. Give the crates names that differ in more than case, or build them in two runs.

## SR5054: a bundle that is not intact

`sr test --run-bundle` and `sr ci verify` check a bundle of `sr test --bundle` before they use it. A bundle is a tar archive: a manifest with the plan of the tests, then each file of the tests, named by its digest. They refuse a bundle with a missing or damaged manifest, a plan that is not intact, a run unit that does not match the plan, a file outside the target directory, or two files at one place. `--run-bundle` also refuses a file whose bytes give another digest, and a file that the bundle lacks. The message gives the reason. A digest shows that the bundle is intact, not who wrote it. Give each host the whole file of one `sr test --bundle`.

## SR5055: tests that a bundle leaves out

A bundle holds no test that compiles when it runs: rustdoc compiles each doctest, and each case of a `ui` crate is a compile. The host of a bundle runs no compile. The notes name each library whose doctests, and each `ui` crate whose cases, the bundle leaves out. Run them with `sr test kind:doctest kind:ui` on a host that builds them.

## SR5060: a coverage tool failed

After the runs of a coverage run, `llvm-profdata` merges the counter files of each process, and `llvm-cov` writes each report. The tool named in the message did not start or failed, and the notes give its standard error. The runs keep their outcomes. The tools come from the component `llvm-tools` of the toolchain of the build. Check the named tool and its input files. Restore the matching `llvm-tools` component if the tool is missing.

## SR5061: a coverage run with no counters

No process of an instrumented binary ended in the coverage run, so no counter file holds a count, and subrosa writes no report. The words of `sr test` can select only doctests, which a coverage run does not build, or a selection can leave each test out. Select a test that runs an instrumented binary, then repeat the coverage command.

## SR5062: a fuzz process failed

A campaign of `sr fuzz`, its run of one input with `--input`, or its merge with `--minimize` did not exit with 0. A merge that finds a failing input fails too, and then no corpus changes. When libFuzzer found a failing input, the store keeps it as a blob, and a note gives its kind, such as `crash` or `timeout`, and its path. A note gives the first `SUMMARY:` line of libFuzzer or the sanitizer. Another note gives the seed of the campaign, which `--runs` takes to run the same inputs. Run `sr fuzz <crate> --input <path>` to run the input alone. Fix the cause, then copy the input into `corpus/<crate>/`, so that `sr test kind:fuzz` replays it. The store keeps a blob until its garbage collection.

## SR5063: a fuzz crate with no input

`sr test kind:fuzz` replays each input of `corpus/<crate>/` of each fuzz crate. The corpus of the fuzz crate that the message names holds no file, so its replay starts no process. `cargo fuzz init` makes git ignore `corpus/`, so a corpus can be local only. Add a representative input to the corpus and commit it. To exclude this crate, pass `!crate:<name>`.

## SR5064: a corpus input whose name is no UTF-8

Each input of the corpus `corpus/<crate>/` of a fuzz crate is a case of `sr test kind:fuzz`, named by its file. The name of a case is UTF-8, and the file that the message names has a name that is not. So the replay of that fuzz crate starts no process, and neither does its merge of `sr fuzz --minimize`. Rename the file: libFuzzer names each input that it finds by the hex digits of its SHA-1.

## SR5065: work waits for the doc directory

One `sr doc` at a time writes the doc directory of a worktree, `target/doc`. Another `sr doc` of the worktree holds it, so this run waits before it builds. Then it reads the state that the other run wrote, and builds what that state needs. The wait holds no CPU slot. An interrupt stops the wait, and the run writes nothing. Wait for the current documentation build to finish, or stop the waiting command.

## SR5066: work waits for the docs of the dependencies

The dependencies of a doc request are one result of the store, the group. Another `sr doc`, also of another worktree, documents the same dependencies and holds the claim of the group. So this run waits until that run records those docs, or gives them up when a step of the group fails or the run ends. Then this run takes those docs, or documents the dependencies when that run left none. The wait holds no CPU slot. Let the other documentation build finish. The waiting command then continues on its own.

## SR5067: a path that is not UTF-8

A file or a directory has a name that is not valid UTF-8, and the command must give its path as text. Its lossy text names another file, so subrosa refuses the path. As Cargo does, `sr package` refuses such a file, and `sr new` refuses such a member. rustc takes no such argument, so each build skips a crate file or a `ui` case of such a name and warns, as Cargo and trybuild skip them. Rename it. In a package, you can also leave it out with `exclude`.

## SR5068: a test that ran out of memory beside other tests

The kernel killed the process tree of a case of `sr test` for memory while other tests ran beside it. Only a delegated memory controller of Linux gives this evidence. subrosa ran the case once more, alone, and the outcome is that of this run. The history keeps the peak of the case, so the next run gives it room for that peak. Lower the memory that the test uses, or put it in a group of `[test]` with `threads = 1`.

## SR5069: a test that ran out of memory alone

The kernel killed the process tree of a case of `sr test` for memory with no more room to give it: it reached the memory capacity of the machine, its own limit, or it ran out once more while it ran alone after SR5068. So the case needs more memory than the host gives it, and it fails. The message gives its peak. Lower the memory that the test uses, or run it on a host with more memory.

## SR5070: a seed that fixes no entropy

`sr test --seed` serves the entropy of each test from its seed through the tracer. The tracer does not run on this host, so each test gets the entropy of the host, and the seed fixes none of it. Run the seeded test on a host with tracer support when you need repeatable entropy.

## SR5071: a child cannot start

subrosa starts each child through a start helper. The helper leads the session of a child with no terminal, joins its memory group, records its process group with the guardian, gives the kernel the write rule of a build script of a dependency or of a compile, and executes the program. The message names the step that failed and its cause. The child exits with 127, and no program runs outside its session, its group, its rule, or the guardian. Check access to the executable and the resource named for the failed step. Correct the host error before starting the child again.

## SR5072: a test that passes only in one process with the other tests of its binary

`sr test` runs each case of a libtest binary in a process of its own, and `cargo test` runs the cases of a binary in one process. A case failed alone, so subrosa ran its binary once in one process, and there the case passed. Another case can leave state in the process that the case needs, such as a global default, or the case is flaky. The case stays failed. Make the case set up what it needs, or give its binary a group of `[test]` with `process = "shared"`, whose cases run in one process. The history of the binary marks the case until it passes, and `sr fix` writes the group of each marked case into the root `subrosa.toml`.

## SR5073: a final file changed through its link to the store

When the volume cannot clone, a final file in `target/` is a hard link to its file in the store. The link of a test binary and of a library is read-only. A write through another link changes the file in the store. Each build checks the file before it uses the link again, and makes the file again when it changed. Here a process wrote the file after that check and before its placement, so the store drops the file, and the command stops. Run the command again.

## SR5074: sr cannot be updated in place

A busy directory or a file error can stop installation. An ambiguous legacy installation lists each candidate and its digest or read error. Run a trusted copy of `sr` with `self update <version>` to select a signed release. On Windows, close programs that still use the previous executable. Check write access before you retry.

## SR5075: no previous version of sr

`sr self rollback` swaps `sr` and `sr-previous` in the directory of the running `sr`. That directory holds no `sr-previous`: no `sr self update` replaced a version there. Install the version that you want with the installer of its release.

## SR5076: a reused pass that a fresh run did not repeat

`sr test --verify-reuse` runs each test whose recorded pass would stand for its run. The fresh run takes the seed of that pass and no result from the store. Here the fresh run failed, so the test ran once more. When that run passed, the test is flaky. Otherwise the test reads an input that subrosa does not observe, and its pass was reused in error. The message names the record, the outcome of each run, and each input that both traces observed with another value. A record of a pass keeps no output. So the output of both fresh runs stays in `verify-reuse/` in the profile directory of `target/`, and the message names each file. The record grants no later reuse, and the fresh outcome is the result of the test. Make a flaky test give one outcome for one set of inputs. For another difference, run `sr report SR5076` and attach both outputs.

## SR5077: a test failed

A case of a run of `sr test` or `sr bench` failed, or a run failed with no failed case. The output of the run is above. When the output names where the thread of the case panicked last, in a file below the root, the diagnostic shows that line. The output names the thread of a panic and no process. So a crate with `harness = false` shows the last panic of its run, and a test that runs its own binary again shows the last panic of its name. Each can be the panic of a process that the test started. The help gives the command that runs the case again: its package, the options that build its binary, its whole name, its seed when it ran with one, and the words after `--`. Run the command in the help line to reproduce that case with the same arguments and seed.

## SR5078: no write rule on this host

A build script of a dependency and a compile that loads a proc macro run the code of others. On a host that can, the kernel lets that code write only below its own directories. On Linux, the rule needs Landlock of ABI 2 or later: a kernel from 5.19, with Landlock among its security modules, and a sandbox that permits the system calls of Landlock. This host has none, so that code can write each path that the user can. The build is correct. The warning comes one time in a command that runs such code. Use a host with the required write protection for builds that need it.

## SR5080: a team build stays local or fails

subrosa reports the reason a unit stays local or a team exchange fails. Team builds run on macOS Arm64 only, so each unit stays local on Linux and Windows. A consumer verifies the producer, the namespace, the action key, and every output. A rejected signature or digest fails the build. An unavailable store falls back to local compilation unless `remote-required` is true. Check the endpoint and the verifier in `remote`, and run the command again.

## SR5081: stored tool executable failed verification

The executable differs from the digest recorded when its build completed. Subrosa stops before launch or installation. Restore the store from a trusted copy or rebuild the tool in a fresh store.

## SR6001: a registry serves no publish time

`[policy] min-publish-age` holds back each version that is newer than its span. A registry that serves no publish time cannot show that a version is old, so a fresh resolve fails. Exempt the registry with an entry of `[policy.allow] publish-age`, or set `min-publish-age = "0"`.

## SR6002: a locked version is yanked

The registry yanked a version that the lock holds. The version stays, so the build does not change. A resolve with no lock never selects it. Run `sr update <package>` to select another version.

## SR6003: an allowlist entry expired

An entry of `[policy.allow]` has an `expires` date in the past, so it applies to nothing. Remove it, or move its date.

## SR6004: a duplicate package

The solution holds two or more packages of one name, and the duplicate policy allows them. The packages differ in their bucket, their source, or both. `deny-public` warns on a duplicate behind no public edge, and `warn` on each one. The message names the version and the source of each package, and each manifest that writes a requirement on the name. Move each requirement to one bucket and one source, or allow the duplicate with an entry of `[policy.allow] duplicates` that names its buckets and a reason.

## SR6005: an allowlist entry no longer matches

An entry of `[policy.allow] duplicates` names a bucket of its package that the solution does not hold, so the duplicate that it allows is gone. The list only gets shorter: remove the entry, or each bucket that the solution does not hold. An entry with the reason `imported`, which `sr import` wrote, warns: the resolve goes on.

## SR6006: metadata not available

A resolve needs the versions of a package that this machine cannot read: a registry other than `crates-io`, a git source with no store, `crates-io` with an empty `index` key, or an index with no `config.json` of a sparse index, as an index that a registry serves only over git. Or a new toolchain channel needs its channel manifest, and no `dist` key names a dist that holds it with its `.sha256` file. This is never a conflict of versions. Set the `index` key to the URL of a sparse index or to a directory in its layout, and the `dist` key to a directory in the layout of static.rust-lang.org/dist.

## SR6007: a lock does not read

A lock file is not valid TOML, has a format other than the one of this subrosa, or holds a key or value that the lock does not take. `sr import` reads a `Cargo.lock` too. The message names the place. subrosa writes nothing over the file. Fix the text there, or restore the file from version control, so each locked version stays. A resolve with no `subrosa.lock` chooses each version again, so versions can move.

## SR6008: a lock needs a change

`--locked` forbids each change of a lock, and the inputs of the lock differ from the manifests. `sr ci --plan` and `sr ci --partition` imply `--locked`, so that each shard runs the lock of its plan. The message names each input that changed. Run the command without `--locked`, or run `sr lock`, and commit the lock. In a trial, `--locked` forbids each change of `Cargo.lock`, as Cargo does. The trial completes its own lock, also with a toolchain record, and the message names each record that a change adds or moves. Update `Cargo.lock` with Cargo. A trial with no `Cargo.lock` fails under `--locked`, as Cargo does: commit a `Cargo.lock`.

## SR6009: a lock cannot be written

subrosa resolved a domain but could not write its lock: the directory cannot be written, or another process changed the lock while subrosa resolved it. Run the command again.

## SR6010: no solution

No set of versions meets each requirement of the domain together with its policy. The validator checked the proof, and each note states one step of it. Each help line is a fix that a solve proved: one edit of a requirement or of the policy. Or `sr update --precise` names a version that no requirement takes, or a revision that no git source of the package takes: a `rev` of a full revision keeps its revision. Apply a suggested requirement change that meets your policy, or select a revision that the source accepts.

## SR6011: a checksum of a lock differs

A resolve keeps a version of the lock, and the lock holds another checksum for it than the index. So one of them does not describe the archive: the registry changed a published archive, or the lock was edited. `sr import` writes the checksums of `Cargo.lock` into `subrosa.lock`, so they are checked too. Check the registry of the project, then remove the record of the package from the lock.

## SR6012: no lock holds the package

`sr update` names a package whose versions move, and no lock of the project holds a record of it. Name a package of a lock, or run `sr update` with no name to move each package.

## SR6013: a `[patch]` entry matches nothing

A root `[patch]` entry replaces a package, and no package of the resolved graph comes from its source. The entry is stale, or its name is wrong. Remove it, or require the package that it replaces.

## SR6014: the `rust-version` promise does not hold

The named solution `msrv` of a lock proves that the users of each member build it with its `rust-version`: it resolves the requirements outside the test tables with each version within that rustc. No such versions exist. The `default` solution, which development builds, stays usable. The notes give the proof, and each help line is a fix that a solve proved. `sr check --msrv` fails a context with this error when the lock holds no such solution, and when the lock binds no requirement of a member that the context reaches. `sr update` solves each bound again. Select dependency versions compatible with the promised compiler. Run `sr update` and `sr check --msrv` to verify the result.

## SR6015: a resolve needs versions that subrosa cannot read

The proof that no solution exists rests on versions that hold what subrosa cannot state, such as an artifact dependency. This is a limit of subrosa, not of the requirements. Each note names a version and what it holds. Require another version, or run `sr report SR6015`.

## SR6016: a lock whose records do not solve together

git can merge two locks cleanly into records that no resolve chose together, while the inputs of the lock still equal the manifests. Each store checks each lock once, by its bytes: a resolve with its versions first must give it back. This one does not, and `--locked` forbids the change. A note names an edge of a record that the version of its target in the lock does not meet. Another note names two records of one name that the duplicate policy forbids. Run `sr lock` and commit the lock.

## SR6017: checksum differs from the log

The checksum log of a registry records the checksum of each version once. The index gives another checksum for this version than the log, and a proof shows that the log holds its entry. So the index, a CDN, or a mirror serves other bytes than the registry published. The notes name both sources. subrosa uses neither version: report it to the registry.

## SR6018: a locked version left the index

A resolve keeps the versions of the lock, and the index of the registry no longer lists this one. A yanked version stays in the index, so the registry removed it, as a registry removes malware or a publish by mistake. subrosa moves a locked version only when you ask. Check why the registry removed it. Then run `sr update <package>`, which locks another version.

## SR6019: the advisory snapshot is unavailable

The supply-chain check needs a RustSec archive with the configured SHA-256. Restore access to the snapshot or select a verified archive.

## SR6020: a package violates supply-chain policy

A required context includes a package that the project policy rejects. Apply the correction for the named rule, then run `sr ci --locked` again. Each exception needs a reason and an expiry date.

## SR7001: no trusted roots

subrosa checks the certificate of each origin against the roots of the host: Security.framework on macOS, the store of Windows, and on Linux the files that `SSL_CERT_FILE` and `SSL_CERT_DIR` name, else the bundle of the distribution. The host has none of them, or the PEM bundle of the key `tls-roots` cannot be read. subrosa ships no roots. Install the root certificates of the host, as the package `ca-certificates`, or name a PEM bundle in `tls-roots`.

## SR7002: no TLS 1.3

subrosa connects only with TLS 1.3, and the origin offers TLS 1.2 or older. Each registry and mirror of the ecosystem offers TLS 1.3. Ask the owner of the origin to turn it on.

## SR7003: certificate refused

The verifier of the host refused the certificate of the origin: it expired, it names another host, its signature is broken, or no root that the host trusts signs it. A proxy that inspects TLS needs its root in the store of the host, or in a PEM bundle that the key `tls-roots` names. Verify the origin hostname and certificate chain. Ask the origin operator to renew an expired certificate.

## SR7004: request failed

A request of the network failed: subrosa found no address of the host, could not connect, the origin broke a rule of HTTP or sent less than 10 bytes each second for 30 s, or it answered with a status that subrosa does not take. A resolve that needs the response stops, and reports no conflict of versions. Check the network and the proxy settings, and run the command again.

## SR7005: credential not available

A registry asks for a credential: its `config.json` holds `auth-required`, or it answers 401. subrosa takes the token from the variable of the registry (`CARGO_REGISTRY_TOKEN` for `crates-io`, else `CARGO_REGISTRIES_<NAME>_TOKEN`). Else it asks the credential provider that `registries.<name>.credential-provider` names, through the protocol of Cargo (version 1). None gave a token, or the registry refused it. `cargo:token` reads only the variable. subrosa reads no token in plain text, such as `credentials.toml`: a keychain provider of Cargo reads the token that `cargo login` keeps. Supply a valid token through the named registry variable or sign in with the configured credential provider.

## SR7006: checksum log check failed

`registries.<name>.log` selects the checksum log and its verification key. Each package entering a lock needs a signed tree that proves its name, version, and checksum. subrosa rejects an invalid signature, an invalid inclusion proof, or an entry for another package. Two checkpoints for one registry key must share an append-only history, including during concurrent verification. The command preserves the lock when verification fails. Verify the configured registry and log key with their operator. Report a conflicting checkpoint before accepting a new lock.

## SR7007: not in the store, and offline

subrosa runs offline, as `--offline` or the machine key `offline` says, so it sends no request, and the store does not hold what the command needs: the index file of a package, the source of a version, a component of a toolchain, a channel manifest, or a proof of a checksum log. The message names each one. Run the command once with the network, or run `sr fetch`, which acquires the sources and the toolchains of the project, then run offline.

## SR7008: registry with no API

`sr publish` sends an archive to the web API of a registry, whose root the `api` of the `config.json` of its sparse index names. The index names no `api`, or it is a directory, which has no API. Publish to a registry that serves its index over HTTP with an `api`.

## SR7009: version with other bytes

The index of the registry lists the version of the package with a checksum other than that of this archive. A version number holds one archive forever, so `sr publish` sends nothing. Raise the version of the package, then publish again.

## SR7010: publish refused

The registry answered the publish with errors, which the notes give, or with a status that refuses it. The registry holds nothing new. Fix the cause that it names, then publish again.

## SR7011: outcome of a publish unknown

The send of the archive ended with no answer that proves its outcome, such as a lost connection, a stall, or a status of 5xx or 429, and the index did not list the version within the machine key `publish-wait`. subrosa sends an archive once. Run `sr publish` again: it reads the index first, so it never publishes twice.

## SR7012: change not indexed in time

A warning: the registry made the change, a publish or a yank, and its index did not show it within the machine key `publish-wait`. A registry can index late. A package that depends on a new version can fail to resolve until the index lists it. Raise `publish-wait` to wait longer.

## SR7013: warning of a registry

A warning: the registry took the archive and warned about it, for example about a category or a badge that it does not know. Review the registry warning. Correct the named metadata for the next release.

## SR7014: no such version to yank

`sr yank` yanks a version that the index of the registry lists, and the index lists no such version of the package. The command sends nothing. Check the name, the version, and the registry, which `--registry` names.

## SR7015: token of trusted publishing not revoked

A warning: `sr publish` took a token of trusted publishing from the registry, and the revoke of it at the end of the command failed. The token holds until it ends, in at most 30 minutes, and it can publish only the packages of its trusted publisher. Ask the registry operator to revoke the token if it is still active. Check publication activity during its lifetime.

## SR7016: release refused

The archive does not match its signed SHA-256 checksum or its producer, or it does not hold the requested version. subrosa verifies the receipt before extraction, and it replaces nothing. Run `sr self update` again, or give the version of a release, such as `0.1.0`.

## SR7017: no release to install

This host has no release of subrosa, or the machine key `releases` is empty. Build `sr` from its source on such a host, or set `releases` to the URL or the directory of the releases.

## SR8001: git not found

subrosa fetches a git source with the git of the machine: the first `git` on `PATH`, and on macOS the git of the developer directory that `xcode-select` selects. Install git 2.30 or newer, and put it on `PATH`.

## SR8002: git too old

subrosa fetches a git source with the git of the machine, which must be 2.30 or newer: SHA-256 repositories came in 2.29.0, and 2.30.6 runs each command of subrosa. The message names the git that subrosa found and the oldest one that it runs. Install a newer git.

## SR8003: git URL not safe

subrosa fetches a git source only through `https` and `ssh`, and `file` for a path that the user wrote. A plain `http` or `git` URL sends the source with no protection, so subrosa names its `https` form. A URL with a credential would put it in the lock and in each source ID, so give the credential to a credential helper of git. A manifest writes ssh as `ssh://`, not in the form `user@host:path`. Use the reported HTTPS URL or an SSH URL without an embedded secret.

## SR8004: git transport refused

subrosa never runs a transport of git that can run a program or read the machine for a repository: `ext::`, `fd::`, each other `<transport>::` form, a scheme other than `https`, `ssh`, and `file`, a host or a user that starts with `-`, and a `file` URL or a path that a repository writes in its `.gitmodules`. subrosa checks each URL before git runs, and each git process allows only the protocols of its origin, also after a rewrite of `insteadOf`. Replace the refused origin, submodule URL, or Git URL rewrite with an allowed HTTPS or SSH URL.

## SR8005: git failed

A git process of subrosa failed: it could not reach the origin, the origin refused its credentials, or it broke a rule of its output. The notes give the last lines of its standard error. git runs with no terminal, so a prompt fails at once: give git a credential helper for `https`, put the key in the ssh agent for `ssh` (`ssh-add`), and accept the key of a new ssh host once with `ssh <host>`. `sr export --check` gives it when git cannot list the index of the checkout, with the reason in the message.

## SR8006: git revision not found

The origin has no branch, tag, or reference of the name, or no revision of the hex digits. A force push can remove a revision from each branch and tag: name another revision, or a branch or a tag.

## SR8007: package not in the git repository

The tree of the revision of a git source holds no package of the name that a dependency names. subrosa reads each `Cargo.toml` of the tree as Cargo walks it: no directory whose name starts with `.`, no `target` beside a manifest, and no submodule. Select a package listed in the note, or pin a revision that contains the required package.

## SR8008: git tree refused

The tree of a git source breaks a rule of the store: an entry with a name that is not one name on each host, a component that names `.git` on some host, a link outside the tree, or a `.gitmodules` that does not read as git reads it. subrosa publishes no tree of it. Fix the named entry in the source repository. Pin a revision with a portable path and links inside the tree.

## SR9001: internal error

subrosa reached a state its own checks rule out. This is a bug in subrosa, not a problem with your input or project. Run `sr report SR9001` and open its link to report it.

## SR9002: query cycle

An engine query reads itself, directly or through others, so it can never be computed. This is a bug in subrosa. Run `sr report SR9002` and open its link to report it.

## SR9003: an edit does not read back

subrosa edits a manifest in place and reads the result again. The result must parse, and hold each entry of the manifest but the edited one, as it was. This is a bug in subrosa, and the command writes nothing. Run `sr report SR9003` and open its link to report it.
