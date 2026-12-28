//! The diagnostic codes of `sr`. A code is never used again.

use super::Code;

pub(super) const CODES: &[Code] = &[
    Code {
        code: "SR0001",
        summary: "unknown command",
        explanation: "The first word after `sr` must be a command, or the name of an extension: a program \
                      `sr-<name>` in a directory of `PATH`. Only the first word names an extension. The extension \
                      gets each later word. Run `sr --help` to list the commands.",
    },
    Code {
        code: "SR0002",
        summary: "unknown option",
        explanation: "The option is not one this command accepts. Options are spelled in full, with no \
                      abbreviations. Run `sr <command> --help` to list a command's options.",
    },
    Code {
        code: "SR0003",
        summary: "missing option value",
        explanation: "Supply the value as `--option value` or `--option=value`.",
    },
    Code {
        code: "SR0004",
        summary: "invalid value",
        explanation: "The option or argument accepts only the listed values, or values of the stated form. The \
                      argument of `sr editor` is a path, or the object of rust-analyzer: `{\"path\": \"<file>\"}` \
                      or `{\"buildfile\": \"<file>\"}`. Each word of `sr test` before `--` is a term that selects \
                      tests. \
                      Choose a listed value or follow the argument syntax in `sr <command> --help`.",
    },
    Code {
        code: "SR0005",
        summary: "unexpected argument",
        explanation: "Remove the extra positional argument or the value supplied to a flag that takes none. Run `sr <command> --help` for the accepted arguments.",
    },
    Code {
        code: "SR0006",
        summary: "missing argument",
        explanation: "The command requires an argument that was not given. Run `sr <command> --help` for its \
                      usage.",
    },
    Code {
        code: "SR0007",
        summary: "unknown diagnostic code",
        explanation: "Copy the code in brackets from the diagnostic. For example, run `sr explain SR0002`.",
    },
    Code {
        code: "SR0008",
        summary: "unknown unstable gate",
        explanation: "subrosa has no unstable feature, so a `-Z` names no gate of subrosa. subrosa takes no unstable \
                      flag of Cargo either. When Cargo has a `-Z` of that name, the help gives the way of subrosa. \
                      Remove the `-Z` flag. Use the replacement in the diagnostic when it gives one.",
    },
    Code {
        code: "SR0009",
        summary: "option given more than once",
        explanation: "Each option may appear once. Remove the repetition.",
    },
    Code {
        code: "SR0010",
        summary: "argument is not valid UTF-8",
        explanation: "Encode each command name, option, and value as UTF-8 before you run the command.",
    },
    Code {
        code: "SR0012",
        summary: "file cannot be read",
        explanation: "A file subrosa needs, or one named on the command line, exists but cannot be read. Or \
                      standard input cannot be read. Check read access to the named file. If the input comes from a pipe, check the command that supplies it.",
    },
    Code {
        code: "SR0013",
        summary: "graph capacity exceeded",
        explanation: "Required query data exceeds the runtime graph budget, or a query key exceeds its size limit. Reduce the request to fewer inputs for a graph budget error. Shorten the named input for a key size error.",
    },
    Code {
        code: "SR0014",
        summary: "state not saved",
        explanation: "subrosa could not write the engine state file. The answer is still correct, but the next run cannot \
                      reuse the work of this run. The message gives the reason. A temporary file that remains goes \
                      away when a later save succeeds. Check that the `state` directory is writable.",
    },
    Code {
        code: "SR0015",
        summary: "trace stopped",
        explanation: "subrosa could not write the whole `--trace` file. The result of the command is still correct. \
                      The message gives the reason: the file cannot be written, the file reached its 256 MiB limit, \
                      or the root account has no memory for the 1 MiB trace buffer. \
                      Choose a writable trace path. For a size or memory limit, trace a smaller command.",
    },
    Code {
        code: "SR0016",
        summary: "variable is not valid UTF-8",
        explanation: "subrosa reads a variable whose value is not valid UTF-8. The message names the variable. Set it \
                      to UTF-8 text, or unset it. A variable that subrosa does not read can hold any bytes. A build \
                      script that declares such a variable with `rerun-if-env-changed` gets its exact value, but \
                      subrosa cannot key that value, so the script runs again in each build.",
    },
    Code {
        code: "SR0017",
        summary: "invalid edit set",
        explanation: "The edit set of `--edits` is JSON Lines. Each line is an object with exactly the members \
                      `path`, `base`, and `content`. `path` names a file, relative to the root or absolute below it. \
                      `base` is `sha256:` and the 64 lowercase hex digits of the bytes that the edit replaces, or \
                      `null` for a new file. `content` is the new text of the file, or `null` to remove it. An edit \
                      set is UTF-8 text, so it cannot edit a file of other bytes. A set holds at least one edit, and \
                      it edits each file once. Correct the entry on the reported line. Keep one entry for each file.",
    },
    Code {
        code: "SR0018",
        summary: "test that a bundle cannot hold",
        explanation: "`sr test --bundle` writes each file that the tests need, and the host of the target runs them \
                      with no toolchain and no store. Some tests need what that host does not have: a path in the \
                      store, a tool of the toolchain, subrosa itself, or a Rust dynamic library of the toolchain. \
                      Then subrosa writes no bundle, and names each such test and what it needs. Run those tests with \
                      `sr test` on a host that builds them, and bundle the other packages with `-p`.",
    },
    Code {
        code: "SR0019",
        summary: "command that this build does not run",
        explanation: "A run-only build of subrosa for `riscv64gc-unknown-linux-gnu`, \
                      `powerpc64le-unknown-linux-gnu`, or `s390x-unknown-linux-gnu` builds nothing. It runs the \
                      tests of a bundle with `sr test --run-bundle`, and checks the shard records with \
                      `sr ci verify`. It also gives help, explanations, and completion scripts. It refuses each other \
                      command. No release includes a run-only build, because no release qualifies these targets yet. \
                      Run the command on a host of a full release.",
    },
    Code {
        code: "SR0020",
        summary: "file cannot be written",
        explanation: "A command cannot write a file below the directory that its command line names, such as a file \
                      of `sr query --view skeleton --out <dir>`. The message names the file and gives the reason. \
                      Name a directory that subrosa can write. In a trial, the skeleton also fails when the target \
                      directory of Cargo is outside the root, because no path below `--out` can name its native \
                      files. Keep that directory below the root. For `sr skill install`, review any existing skill \
                      that differs. Move its directory aside before installing another copy. Keep instruction links \
                      inside the checkout. Correct the reported file and run the installer again to finish registration.",
    },
    Code {
        code: "SR0021",
        summary: "host randomness unavailable",
        explanation: "The host refused the random bytes that subrosa needs to protect its in-memory tables. \
                      Check that the process can read system randomness.",
    },
    Code {
        code: "SR1001",
        summary: "manifest cannot be read",
        explanation: "A manifest or a configuration file is missing, unreadable, or not valid TOML: a `subrosa.toml`, a \
                      `Cargo.toml`, the machine config, or a file of Cargo or rustup that `sr import` reads. The \
                      message names the file. For bytes that are not UTF-8, it gives the offset of the first bad \
                      byte. For a syntax error, it points at the text. \
                      Restore the missing file, grant read access, or correct the text at the reported position.",
    },
    Code {
        code: "SR1002",
        summary: "key not allowed here",
        explanation: "The native grammar does not define this key at this place. Or a member has a table that only the root can have: `[workspace]`, `[domains]`, `[patch]`, `[profile]`, `[target]`, `[toolchain]`, `[registries]`, `[vendor]`, `[env]`, `[test]`, `[format]`, or root `[policy]` keys. Remove or move the key. The help suggests the closest known key.",
    },
    Code {
        code: "SR1003",
        summary: "invalid manifest value",
        explanation: "A manifest value has the wrong type or is not one of the allowed values. Change the named key to the type or value shown in the diagnostic.",
    },
    Code {
        code: "SR1004",
        summary: "required manifest key missing",
        explanation: "Add the missing key to the table named in the diagnostic. Each package needs `[package]` with a `name`. A declared crate needs `kind` and `path`, and a crate of kind `ui` needs `fail` or `pass`. A group `[test.groups.<name>]` needs `tests` and at least one setting. Before packaging or publication, supply a version, a description, and a license or license file.",
    },
    Code {
        code: "SR1005",
        summary: "invalid or reserved name",
        explanation: "Package, crate, dependency, and registry names use ASCII letters, digits, `-`, and `_`, start with a letter, and are at most 64 bytes. A crate name can also start with `_`, as rustc and Cargo accept. `/` is reserved for registry namespaces. \
                      Rename the item to fit these rules and update references to its name. A custom toolchain in \
                      `[toolchains]` takes no name of a Rust channel, such as `stable`.",
    },
    Code {
        code: "SR1006",
        summary: "dependency name does not resolve",
        explanation: "A dependency without a version or source must name exactly one target. The target is a crate of the same package, a workspace member, or a shared requirement (`[workspace.deps]` or the `deps` of a domain). Use `member` to select a workspace member with the same name as a local crate. An artifact selector must name existing crates with their required features enabled. Use a named selector for an ambiguous kind. Use distinct aliases for files that share an environment variable. `sr remove` names a dependency that the table of the package does not hold.",
    },
    Code {
        code: "SR1007",
        summary: "version on a workspace crate or member",
        explanation: "A crate of the same package or a workspace member is part of the workspace, so a version alone does not name another package. Name it with `true`, a feature list, or a table of use keys. To take another package of that name, write its source: `registry`, `git`, or `path`. Or the entry names a member by `member` or `path`, and the version of that member does not meet `version`. Correct or remove `version`.",
    },
    Code {
        code: "SR1008",
        summary: "machine-local flag in a project",
        explanation: "A project manifest sets a flag that only fits one machine, such as `target-cpu=native`. In its place, write the line that the help of the error gives. That line names a CPU that other machines of the target have too, such as `x86-64-v3`. Or leave the flag out. subrosa has no machine key for it.",
    },
    Code {
        code: "SR1009",
        summary: "package outside its workspace",
        explanation: "The package is inside a workspace that does not list it. Add its directory to `members`, or move it out of the workspace.",
    },
    Code {
        code: "SR1010",
        summary: "Cargo project without subrosa.toml",
        explanation: "The nearest manifest is a `Cargo.toml`, and the command needs native manifests. The command stops before a fetch, a lock, or a write. Run `sr import` to write native manifests beside the Cargo files. Before import, `sr check`, `sr build`, `sr test`, `sr run`, `sr doc`, and `sr query --view skeleton` run as a trial. `sr fmt` formats the Cargo workspace. `sr why rebuild` and `sr query timings` read the latest build. `sr why reuse` reads the last test selection. Unsharded `sr ci` checks and tests every workspace member. `sr clean` removes the output directory of the trial.",
    },
    Code {
        code: "SR1011",
        summary: "invalid workspace members",
        explanation: "Check the member paths in the workspace manifest. \
                      Native member patterns accept names and `*` in relative path segments. \
                      Each native member needs a `subrosa.toml`, a unique package name, and one domain. \
                      A wildcard can select only paths that rustc can read as UTF-8. \
                      In a Cargo workspace, each selected directory needs a `Cargo.toml`. \
                      An unsupported selection stops the command.",
    },
    Code {
        code: "SR1012",
        summary: "publishable package with several libraries",
        explanation: "A package published to a registry has at most one library crate. Publish each library as its own package, or keep the package private.",
    },
    Code {
        code: "SR1013",
        summary: "feature entry names nothing it can",
        explanation: "A feature entry names a feature of this package (`f`) or an optional dependency to enable (`dep:x`). Use `x/f` to request feature `f` only when the build uses dependency `x`. This also works for test dependencies. Some `dep:` enables each optional dependency. A feature can reach itself, because a feature that is on stays on. A `[policy] features` list takes declared features and entries such as `mode:default`. A member has each feature requested of it. \
                      Correct the feature reference or declare the missing feature on the package that supplies it.",
    },
    Code {
        code: "SR1014",
        summary: "undeclared or reserved cfg name",
        explanation: "The `cfg` list of a dependency passes cfgs, which the package of the target must declare in its \
                      `[cfg]`: `name = []` for `name`, and `name = [\"value\"]` for `name=\"value\"`. The other \
                      crates of a program that an `artifact` entry builds take its cfgs with no declaration. `[cfg]` \
                      cannot hold `feature`, because subrosa declares `cfg(feature)` from `[features]`. For another \
                      cfg of rustc, it can add values. A `when` \
                      condition names platform facts of rustc (`target_*`, `unix`, `windows`), `miri`, and the declared cfgs \
                      of its package. A build name such as `debug_assertions` or `test` is not a platform fact: use a \
                      feature instead. The condition of a `[target]` entry names platform facts alone, because the \
                      entry holds for each unit of a target. \
                      Declare custom cfg names on the package that reads them. Use only platform conditions in `[target]`.",
    },
    Code {
        code: "SR1015",
        summary: "unsupported rustflags option or option with another home",
        explanation: "A profile or target cannot pass this option through `rustflags`. Use the indicated project setting. Remove options that subrosa sets for each invocation. In `[lints]`, use `cap-lints` to limit compiler diagnostics. Use `force-warn` on a compiler rule or group to keep a warning through source suppression.",
    },
    Code {
        code: "SR1016",
        summary: "unknown configuration key",
        explanation: "The machine config file or `--set` names a key that is not a configuration key, or gives \
                      a key a value of the wrong type. `--set` also takes each key of the root `subrosa.toml`, with a \
                      value of TOML, such as `--set 'lints.warnings=\"deny\"'`. It sets one value and replaces no \
                      table. `sr export` and `sr tool` take no such key. A proxy variable, such as `https_proxy`, that \
                      names no proxy URL gets this code too, and so does a `SOURCE_DATE_EPOCH` that is no count of \
                      seconds. Run `sr query config` to list the keys of the machine.",
    },
    Code {
        code: "SR1017",
        summary: "inherited field outside a workspace",
        explanation: "A `Cargo.toml` writes `x.workspace = true`, but no workspace holds it. subrosa finds the workspace \
                      as Cargo does: the `[workspace]` of the package, else the nearest `Cargo.toml` above it with a \
                      `[workspace]` that does not exclude it. A package of a git tree finds no workspace above the \
                      top of its tree. A dependency package from a registry is normalized, so it never inherits a \
                      field. \
                      Add the package to the intended workspace, or replace each inherited field with its value.",
    },
    Code {
        code: "SR1018",
        summary: "the test layout of Cargo",
        explanation: "With `test-layout = \"cargo\"`, each test crate links the test dependencies separately. The \
                      message gives the number of links. Run `sr fix` to combine compatible tests in \
                      `tests/main.rs`. A test crate stays separate if the move would change which groups select \
                      its binary, or if one of its files needs its own program. Examples are `harness = false`, \
                      `fn main`, `extern crate`, a `crate::` path, a global allocator, an exported symbol and a \
                      snapshot file. subrosa removes this form one year after v1.",
    },
    Code {
        code: "SR1020",
        summary: "a tool configuration above the root",
        explanation: "`cargo fmt` reads a `rustfmt.toml` or `.rustfmt.toml` above the root of the project, and \
                      `sr fmt` does not. `cargo clippy` reads a `clippy.toml` or `.clippy.toml` there, \
                      and `sr check` does not. A project thus formats and lints the same on each \
                      machine. Copy the settings your project needs into the corresponding configuration file under its root.",
    },
    Code {
        code: "SR1021",
        summary: "an msrv in clippy.toml",
        explanation: "Clippy reads the `rust-version` of each package. An `msrv` key in the \
                      `clippy.toml` of the root would take its place for each package. Remove `msrv`, and set \
                      `rust-version` in the manifest of each package.",
    },
    Code {
        code: "SR1022",
        summary: "manifest not edited",
        explanation: "`sr add`, `sr remove`, `sr new`, and `sr init` edit each manifest in place and keep each other \
                      byte. A command refuses an entry that one edit cannot change, such as a `[deps.<name>]` table \
                      that takes an entry of a new condition: edit it by hand. `sr new` refuses a directory that \
                      exists. In a Cargo project, \
                      `sr init` directs you to `sr import`. The command writes nothing when another process changed \
                      the file after its plan read it, or when a write fails. A load or a lock that fails after the \
                      write restores each manifest. The message names the file and the cause. `sr preinstantiate` \
                      refuses an unsupported selection or a helper name that is in use: select a direct, \
                      unconditional library dependency of a private package.",
    },
    Code {
        code: "SR1023",
        summary: "a legacy `--cfg` of each crate",
        explanation: "A `[target]` entry of the root holds `--cfg <name>` in its `rustflags`, a legacy form: each \
                      crate of each matching target compiles with the cfg, as Cargo gives it from `RUSTFLAGS`. \
                      subrosa also declares it with `--check-cfg`, so rustc reports no unexpected cfg. The cfg \
                      changes the key of each crate, so no crate shares its result with another project. Write `x = { \
                      cfg = [\"<name>\"] }` on the entry of each package `x` that reads the cfg, and declare `<name> \
                      = []` in the `[cfg]` of that package. For `<name>=\"<value>\"`, declare `<name> = [\"<value>\"]`. \
                      subrosa removes the form one year after v1.",
    },
    Code {
        code: "SR1024",
        summary: "a project requires a newer subrosa",
        explanation: "The key `subrosa-version` of the root manifest names the oldest release of subrosa that reads the \
                      project. This subrosa is older. So it reads no other key of the manifest, and a \
                      key that only a newer subrosa knows is not an unknown key here. Install that release of subrosa or a \
                      newer one.",
    },
    Code {
        code: "SR1025",
        summary: "edit outside the workspace",
        explanation: "An edit names a file below the root of the workspace. subrosa refuses a path with `..`, an \
                      absolute path outside the root, and a path through a symbolic link or a junction below the \
                      root. A write there could leave the workspace, or replace a link with a file. Replace the \
                      link with the file or the directory that it names. subrosa checks and writes nothing.",
    },
    Code {
        code: "SR1026",
        summary: "edit base does not match",
        explanation: "The file does not hold the bytes that the base of its edit names. Another writer changed it \
                      after the edit read it, or the base names other bytes. The note gives the SHA-256 of the bytes \
                      that the file holds. subrosa checks and writes nothing. Read the file again, make the edit \
                      again, and give its new base.",
    },
    Code {
        code: "SR1027",
        summary: "edit set not written",
        explanation: "The candidate passed, but subrosa cannot write its edit set into the workspace. The lock of \
                      the workspace does not open, or a write fails. The message names the file and the cause. \
                      subrosa writes no part of the set. Run the command again.",
    },
    Code {
        code: "SR1028",
        summary: "rollback stopped by a later edit",
        explanation: "subrosa rolls an edit set back when the check of the workspace fails after the write. \
                      Another writer changed a file of the set after subrosa wrote it, so subrosa keeps that change, \
                      and the workspace holds the whole edit set with it. The message names the file. Check the \
                      workspace, and edit it by hand.",
    },
    Code {
        code: "SR1029",
        summary: "edit set that did not settle rolled back",
        explanation: "A command that writes an edit set first keeps a journal of the old bytes of each file. \
                      The journal stays when the set does not settle: the command ends before its answer, \
                      as on a kill, or the host fails before the end of the set reaches the disk. So a host failure \
                      soon after an answer can roll back a set that its command kept. The next command in the \
                      workspace rolls that set back whole: each file takes its old bytes again. Run the command of \
                      the edit set again.",
    },
    Code {
        code: "SR1031",
        summary: "no fix for a finding",
        explanation: "Each dependency alias must name one source. `sr fix` cannot move an alias to `[test-deps]` if that table \
                      uses it for another source. Each required compile of a file must confirm the same edit on the same bytes. \
                      Even when all agree, a Clippy edit can change program behavior. Subrosa keeps such edits for review. \
                      Read the note before you change the source.",
    },
    Code {
        code: "SR1032",
        summary: "edit set that did not settle kept",
        explanation: "Recovery keeps the whole edit set when another writer changes a file. \
                      It also keeps a lockfile when the journal cannot identify its writer. \
                      For a missing file, recovery uses its staged bytes or restores its original bytes. \
                      A note identifies each incomplete restoration and each temporary file that holds an earlier copy. \
                      An I/O error leaves the original bytes in the journal. \
                      Correct the reported file error and run the command again.",
    },
    Code {
        code: "SR1033",
        summary: "journal of an edit set unread",
        explanation: "subrosa cannot inspect an edit journal or acquire its lease. \
                      The message names the path and cause. \
                      Unreadable journals stay in place. \
                      Check access to that path and retry the command. \
                      Inspect the workspace before removing a damaged journal.",
    },
    Code {
        code: "SR1034",
        summary: "ui crate that cannot replace its test",
        explanation: "A crate of kind `ui` names with `replaces` the libtest test that it replaces. That test is a \
                      `#[test] fn` at the top level, or in an inline module, of a root file of a crate of that name. \
                      Its attributes and its body must convert to the set of the `ui` crate, as `sr import` converts \
                      them. Each entry of `fail` and `pass` must match, with its `when`, and so must the `when`, the \
                      `ignore`, and the `requires`. Else `sr test` fails, and nothing builds. The message names the \
                      test and its crate, and the note gives the first difference. Change the `ui` crate to match, \
                      run `sr import` again, or remove `replaces` so that `sr test` runs the test.",
    },
    Code {
        code: "SR1035",
        summary: "replaced test in two crates",
        explanation: "`replaces` names the crate of a test by its name. The library, \
                      the binary, and the test crate `tests/main.rs` of a package can share one name. When the \
                      root files of two such crates each hold a test of the replaced name, `replaces` cannot name \
                      one of them. Then `sr test` fails, and nothing builds. The note names each file. Rename the \
                      test in each file but one, or remove `replaces` so that `sr test` runs each test.",
    },
    Code {
        code: "SR2001",
        summary: "no toolchain found",
        explanation: "subrosa has no toolchain for the project. It uses the sysroot that the machine key \
                      `toolchains.<name>` names. Else it uses the sysroot that rustup installed for the release that \
                      `subrosa.lock` records, when that sysroot holds `rustc`, the standard library of the host, and \
                      each component of the root `[toolchain] components`, with no need of `rustfmt` or `clippy`. \
                      Else it installs that toolchain from the dist. It runs no rustup proxy and reads no `rustc` on \
                      `PATH`. Only `sr import` reads `rust-toolchain.toml`. The lock records no toolchain when the key \
                      `dist` names no dist, or when the channel has no channel manifest. The channel manifest can also \
                      lack a `rustc` for this host, or no dist serves this host. With no channel, a \
                      `rust-version` above the stable release gives this error. So does a key `toolchains.<name>` \
                      that names a directory with no `lib/rustlib`, and an MSRV context with no toolchain of its \
                      `rust-version`. Set the key `dist`, or name a sysroot with `toolchains.<channel>`. A custom \
                      toolchain of a lock domain or of a `[target]` entry needs an archive for this host. Add \
                      `[toolchains.<name>.archives.<host>]` to the root `subrosa.toml`, or run the command on a host \
                      that has an archive.",
    },
    Code {
        code: "SR2002",
        summary: "toolchain probe failed",
        explanation: "`rustc -vV` of the selected toolchain did not start, exited with an error, ran longer \
                      than 30 seconds, or wrote output that subrosa cannot read. The message gives the reason and \
                      the first line of the error output. Repair or reinstall the toolchain.",
    },
    Code {
        code: "SR2003",
        summary: "target capability missing",
        explanation: "The toolchain has no standard library for a target of the build, or the target of an artifact \
                      dependency does not support the requested crate type. subrosa stops before the first compile, \
                      and never substitutes the host for a requested target. For a missing library, the error names \
                      the toolchain and the target. The dist gives each library that the channel manifest of \
                      `subrosa.lock` holds, also for a toolchain of rustup, whose files stay as they are. When that \
                      manifest lists no library for the target, subrosa builds `core` and `alloc` from the `rust-src` \
                      of the toolchain, and no `std`. When the key `dist` names no dist, run the `rustup` command that \
                      the error gives, or install the library or `rust-src` in the sysroot that it names. For a crate \
                      type, select a target that supports it. A custom toolchain of `[toolchains]` has only the \
                      libraries of its archive.",
    },
    Code {
        code: "SR2004",
        summary: "toolchain archive refused",
        explanation: "subrosa installs each component of a toolchain from its archive in the dist. The archive does \
                      not verify or does not unpack: its SHA-256 differs from the channel manifest that \
                      `subrosa.lock` pins, its gzip, xz, or tar is broken, or an entry leaves its directory. subrosa \
                      refuses a channel manifest too when its SHA-256 differs from `subrosa.lock` or from its \
                      `.sha256` file. A checksum that differs means that the dist or a mirror serves other bytes than \
                      the manifest names. subrosa writes no record of the component. Check the `dist` key or the mirror, and run the \
                      command again. The archive of a custom toolchain has the SHA-256 that `subrosa.toml` names. \
                      At its top or in one directory it has `bin/rustc` of the `release` that `[toolchains.<name>]` \
                      names.",
    },
    Code {
        code: "SR2005",
        summary: "a toolchain without a tool",
        explanation: "Where `[format] engine` is `rustfmt`, `sr fmt` and the editor run the `rustfmt` of the \
                      toolchain of the project. `sr check` runs its `clippy-driver` where the \
                      lints name Clippy. subrosa installs each with a toolchain that it installs, unless the channel \
                      manifest of the lock lacks it. A local toolchain, which a machine key names, can lack it: \
                      install its `rustfmt` or `clippy` component. So can the sysroot of rustup, whose minimal \
                      profile installs neither: run the `rustup component add` command of the help. Clippy reads no \
                      crate of a custom toolchain, which takes the lints of `rustc` alone.",
    },
    Code {
        code: "SR2006",
        summary: "a minimum compiler of another release",
        explanation: "An MSRV context checks with the exact stable rustc of its `rust-version`. A \
                      newer compiler cannot prove that users build the package with the older release. The \
                      machine key `toolchains.<release>` names a toolchain of another release. Name a sysroot of \
                      that release, or remove the key, so that subrosa installs the toolchain that `subrosa.lock` records.",
    },
    Code {
        code: "SR2007",
        summary: "a nightly role with no nightly",
        explanation: "`--sanitize` builds with the toolchain of the `nightly` role, because only a \
                      nightly compiler accepts `-Zsanitizer`. A machine key `toolchains.<name>` names a local \
                      toolchain for the role, and that toolchain is a stable or beta release. Name the sysroot of \
                      a nightly, or remove the key, so that subrosa installs the nightly that `subrosa.lock` records.",
    },
    Code {
        code: "SR2008",
        summary: "a sanitizer that the toolchain refuses",
        explanation: "`--sanitize <kind>` probes each target of the plan with `rustc --print cfg -Zsanitizer=<kind>` \
                      before any compile. The toolchain refuses the sanitizer for the target, and \
                      the note gives the line of rustc. LeakSanitizer has no support on macOS. No sanitizer works \
                      with the static libc of a musl target, or for the target of a custom toolchain. Build for \
                      another target, or with another sanitizer.",
    },
    Code {
        code: "SR2009",
        summary: "a target with no profile runtime",
        explanation: "A coverage run instruments each unit of a member with `-C instrument-coverage`, \
                      which links `profiler_builtins` from the standard library of the target. The toolchain \
                      ships it for the hosts and the musl targets. A target with no standard library, such as \
                      `wasm32-unknown-unknown` or a `*-none` target, has none. Measure coverage on a target whose \
                      standard library holds it.",
    },
    Code {
        code: "SR3001",
        summary: "native manifest exists",
        explanation: "`sr import` writes a `subrosa.toml` beside each `Cargo.toml` of the workspace. A `subrosa.toml` \
                      with the bytes of the import counts as written, so an import that stopped completes when it \
                      runs again. A `subrosa.toml` with other bytes stops the import, and the note names each one. \
                      Run `sr export` to keep each `subrosa.toml` with its edits, or remove them to import again and \
                      lose the edits. A Cargo file that starts with the line of the export came from `sr export`, so \
                      it is no input: edit `subrosa.toml`, then run `sr export`. When no `subrosa.toml` is left at \
                      the root, restore the Cargo files, for example from git, or restore `subrosa.toml`.",
    },
    Code {
        code: "SR3002",
        summary: "key not imported",
        explanation: "A key of a Cargo manifest has no native home, so `sr import` does not write it: for example \
                      `badges`, `package.metadata`, or a profile value that native profiles lack. A key that Cargo \
                      does not read gives SR3002 too. So does a setting that a Cargo build inherits and subrosa does \
                      not support, such as `RUSTFLAGS`, or a configuration file of a member or outside the root. The \
                      note gives the reason and the way of subrosa. Of two forms of one configuration file, the \
                      import reads the one that Cargo or rustup reads. Review each omitted setting before adopting the native manifest. Apply the replacement in its note when available.",
    },
    Code {
        code: "SR3003",
        summary: "a Cargo setting needs review",
        explanation: "Subrosa names each setting it cannot import as written. Keep the Cargo configuration for builds that depend on unsupported settings. \
                      For `target-cpu=native`, the help gives a line that a team can commit. Its CPU fits other machines of the target too. \
                      An imported exception with no date ends 90 days after the import. Review it before that day, and set its reason and expiry in the native policy. \
                      A URL-scoped patch stops import and export before either writes a Cargo file. Review the named patch.",
    },
    Code {
        code: "SR3004",
        summary: "the meaning changes between Cargo and subrosa",
        explanation: "A key is imported, but its meaning changes. Native feature unification replaces the resolver \
                      of Cargo. Native lints cover each crate. A git source with no reference takes its \
                      default branch, and a short `rev` takes its full revision. `sr export` gives the code too, \
                      for a native item that Cargo reads with another meaning: Cargo unifies the features of a \
                      dependency over the packages that one command selects, gives each dependency of a \
                      package to each crate, and reads an artifact dependency only with `-Z bindeps`. Compare the reported changes with the feature, dependency, and lint behavior your project requires.",
    },
    Code {
        code: "SR3005",
        summary: "import differs from Cargo",
        explanation: "After `sr import` writes the native manifests, it loads them and lowers each `Cargo.toml` as a \
                      dependency package. A package whose two lowerings differ, or a path dependency that does not \
                      lower, is a bug in the import. Run `sr report SR3005`, and attach the manifests to the report.",
    },
    Code {
        code: "SR3006",
        summary: "machine policy not written",
        explanation: "A key of the Cargo configuration is machine policy in subrosa, so `sr import` does not write it \
                      into the project. Examples are a source replacement, a credential provider, and `net.offline` \
                      or `CARGO_NET_OFFLINE`, which the machine key `offline` holds. The `path` of a local toolchain \
                      in `rust-toolchain.toml` is the machine key `toolchains.<name>`. A source replacement is the \
                      machine key `index` or `registries.<name>.mirror`, and a vendored source becomes the root \
                      `[vendor] dir` (SR3004). Add the line from the import report to the machine configuration. \
                      For a private advisory database of `deny.toml`, follow \
                      https://subrosa.sh/docs/private-advisories.",
    },
    Code {
        code: "SR3007",
        summary: "import files not written",
        explanation: "`sr import` checks all manifests, locks, and Cargo exports before it writes any file. \
                      It checks the inputs again before publication. A concurrent edit or write failure stops the entire import. \
                      Review the reported path and run `sr import` again.",
    },
    Code {
        code: "SR3008",
        summary: "a native facility replaces the item",
        explanation: "subrosa does what a setting of Cargo asks for in its own way, with no key, so `sr import` writes \
                      nothing for it. subrosa keys and reuses each compile itself, so it runs no wrapper of rustc \
                      (`build.rustc-wrapper`, `RUSTC_WRAPPER`). It keeps each output in its store, so it takes no \
                      target directory (`build.target-dir`, `CARGO_TARGET_DIR`). The trial of `sr import --check` \
                      also names each question that build-time code asks Cargo: a query such as `cargo metadata`, \
                      or a Cargo file that the tracer serves. subrosa answers it from the facts of the build. Use the native facility named in the note. Verify that it supplies the result your tool needs.",
    },
    Code {
        code: "SR3009",
        summary: "a flag of each run replaces the item",
        explanation: "A setting of Cargo has its home in a flag that each run of subrosa takes, so `sr import` writes \
                      nothing for it: `build.profile` is `--profile <name>` \
                      and `term.color` is `--color <when>`. Add the flag from the note to each command that needs this setting.",
    },
    Code {
        code: "SR3010",
        summary: "the import writes a legacy form",
        explanation: "subrosa takes a legacy form of Cargo until one year after v1, and `sr import` \
                      writes it: the test layout of Cargo (`test-layout = \"cargo\"`), and a `--cfg` of the flags \
                      of rustc of `.cargo/config.toml`, which stays in its `[target]` entry. Each build then warns \
                      with the code of the form. Migrate the reported setting before then.",
    },
    Code {
        code: "SR3011",
        summary: "a tool of the project builds through Cargo or reads its files",
        explanation: "A file or a `metadata` table of the project configures a tool that builds through Cargo or \
                      reads its files, such as trunk, Dependabot, or cargo-deny. A test can also run Cargo through a \
                      test dependency, such as trybuild or escargot. subrosa gives a test the `cargo` of the locked \
                      toolchain, which it installs beside `rustc`, as `CARGO` and first in `PATH`, as `cargo test` \
                      gives its own. `sr import` names each tool with what replaces it in subrosa. \
                      Keep the Cargo files that the tool reads while it runs. For each trybuild test that it can \
                      read, `sr import` writes a crate of kind `ui` that replaces the test (SR3004). The line of a \
                      test that it keeps gives the cause.",
    },
    Code {
        code: "SR3012",
        summary: "the export leaves out a native item",
        explanation: "`sr export` writes the Cargo files of a project from its native files. An item \
                      of the native files that has no Cargo form stays out of them, and the line names it with \
                      what Cargo does: a policy that Cargo does not check, a table that Cargo reads from \
                      `.cargo/config.toml`, the `public` and the `cfg` of a dependency, or a `ui` crate. subrosa \
                      still reads each one. Review each omitted item. Run the corresponding native checks when Cargo cannot enforce the policy. \
                      A stable Cargo refuses a workspace that has an artifact dependency. The export for a stable \
                      toolchain leaves out the built files, and keeps the library of an entry with `lib = true`. A \
                      Cargo build then fails where the package reads the files. Build that package with `sr`, or \
                      select a nightly toolchain.",
    },
    Code {
        code: "SR3013",
        summary: "the Cargo files that git tracks differ from the export",
        explanation: "`sr ci` checks that each Cargo file that git tracks holds the lines of its export, because \
                      other tools read it. A note names each file that differs, such as a `Cargo.lock` whose version \
                      a bot raised, and each tracked file that the worktree lacks. A note also names the `Cargo.toml` \
                      of a member that git does not track while it tracks the root `Cargo.toml`. A member in another \
                      repository, such as a submodule, needs no such file. CRLF line endings match LF ones. The check \
                      compares no untracked file. Run `sr export`, then commit each file.",
    },
    Code {
        code: "SR3014",
        summary: "the project has no Cargo form",
        explanation: "`sr export` writes nothing if Cargo cannot represent a native item. Examples include two library crates in one package and conflicting dependency entries. \
                      Two domains can also bind different versions of one compatibility line. \
                      Export refuses expired exceptions and conflicting changes to imported Cargo policies. \
                      Compare the original text in `cargo-policy` with the native rules and the files on disk. \
                      Correct the named item and run `sr export` again.",
    },
    Code {
        code: "SR3015",
        summary: "Cargo needs a package that the lock lacks",
        explanation: "Cargo locks optional dependencies named by weak feature references such as `dep?/feature`. \
                      `sr export` resolves them at the native package versions. A restricted target list can omit \
                      packages that Cargo requires on other platforms. Apply the target or dependency change named in the diagnostic. Run `sr export` to write the Cargo lock.",
    },
    Code {
        code: "SR3016",
        summary: "the private copy cannot hold the directories of the build",
        explanation: "`sr import --check` imports into a private copy, so no build-time code writes a saved file. The \
                      copy holds the workspace, and each directory outside it that holds a path package, each with \
                      its checkout. The workspace has no bound. The levels above it and the directories outside it \
                      can hold 1048576 files and 4 GiB together. The note names the directory where the copy passes \
                      that bound, such as a home directory. The preview relocates absolute package paths into the \
                      copy. The message names any path package that the copy cannot contain. The preview \
                      removes its copy. Run `sr import` in a clean worktree, which makes no copy, and review the \
                      changes in git.",
    },
    Code {
        code: "SR4001",
        summary: "source not available",
        explanation: "A plan reads the registry tree that the lock names under `src-v1/<name>-<version>-\
                      <checksum>` in the store. For the default crates.io registry, subrosa checks Cargo's sparse \
                      registry cache for the locked `.crate` file before downloading it. The registry's `config.json` \
                      names a download URL or a local archive in its `dl` field. For a local index, check that \
                      `config.json` and the archive both exist. With `[vendor] dir`, subrosa reads every registry archive from \
                      the directory that `sr vendor` populates. subrosa acquires the tree of a git revision through git.",
    },
    Code {
        code: "SR4002",
        summary: "units form a cycle",
        explanation: "The inputs of the units of a plan form a cycle, so no unit can build first. The message names \
                      each crate on the cycle. Remove one of the dependencies.",
    },
    Code {
        code: "SR4003",
        summary: "unknown package, feature, or profile",
        explanation: "A request names a package that is not a member, a feature that no root package declares, or \
                      a profile that does not exist. Or a dependency entry requests a feature that the package does not declare, or links a \
                      package that has no library. Or no package holds the path of `sr editor`, or no crate root \
                      holds the path of `sr fmt --stdin`. Or `sr fuzz` names \
                      a crate that is no fuzz crate of a root package, or no root package has a fuzz crate. \
                      Check the named package, feature, profile, crate, or path against the manifest of the selected workspace.",
    },
    Code {
        code: "SR4004",
        summary: "variables of Cargo that a run ignores",
        explanation: "subrosa reads no variable of Cargo or rustup, because a value of one shell would change builds \
                      that the project does not declare. One warning names each set variable that adds no check to a \
                      run of Cargo: a linker, debug information, an optimization, `CARGO_INCREMENTAL`, \
                      `CARGO_TERM_*`, or a wrapper such as sccache. A note names the home of each flag of rustc: a \
                      profile key, `[lints]`, `[cfg]`, or the `rustflags` of a profile or a target. A variable that \
                      asks for a check is the error SR4037. Unset the variable, or put its value in the manifest.",
    },
    Code {
        code: "SR4005",
        summary: "target not declared",
        explanation: "`[toolchain] targets` in the root `subrosa.toml` closes the target set of the project, and the \
                      lock holds the requirements of those targets alone. A build for another target, also the \
                      target of an artifact dependency or of a lock domain, could need a requirement that the lock \
                      lacks. Add the target to `[toolchain] targets`, or build for a declared one. A build script and \
                      a proc macro build for the host, whose set stays open. Only the `rustc` of a custom toolchain \
                      knows its targets. So the set bounds no lock domain with such a toolchain, and nothing in a \
                      project whose `[target]` entry names one.",
    },
    Code {
        code: "SR4006",
        summary: "no single crate to run",
        explanation: "`sr run` runs one binary or example of the root packages: the one that `--bin` or \
                      `--example` names, or else the `default-run` of the root package that sets it, or else the \
                      one binary of the root packages. The root packages have no such crate, or more than one, or \
                      its package does not enable each feature that its `requires` names. The note lists the \
                      crates that can run. `sr fuzz` gives it for a fuzz crate that the plan leaves out, because \
                      its package does not enable each feature that its `requires` names. \
                      Select a listed binary with `--bin` or example with `--example`. Enable its required features.",
    },
    Code {
        code: "SR4007",
        summary: "manifest disagrees with the index",
        explanation: "A plan checks each edge that it reads in the lock against the manifests in the store. A \
                      broken lock resolves again against the index. The lock came back with the same records, so \
                      the manifest of a package and the index record of its version state another requirement, \
                      `links` value, or `rust-version`. The notes name each one. Report the package to its \
                      registry.",
    },
    Code {
        code: "SR4008",
        summary: "archive refused",
        explanation: "subrosa verifies the archive's SHA-256 against the lock and checks its gzip and tar before \
                      publishing a tree. It refuses an entry outside its package directory or a name that differs \
                      between hosts. Unpacked entries may total at most the larger of 512 MiB and 20 times the \
                      compressed size. subrosa refuses a Cargo cache archive over 1 GiB or one that grows during \
                      the read. For a damaged crates.io cache archive, run the command online. For a registry or mirror, check \
                      that it serves the archive named by the lock.",
    },
    Code {
        code: "SR4009",
        summary: "vendor directory not written",
        explanation: "`sr vendor` writes the sources of each lock into the directory that the root `[vendor] dir` \
                      names, `vendor` by default. It replaces a vendor directory of subrosa or of Cargo, and an empty \
                      directory. A directory that holds other files stays as it is, so name another directory or \
                      remove the files. For a write error, check space and write access at the named path. Run `sr vendor` again.",
    },
    Code {
        code: "SR4010",
        summary: "package without its registry",
        explanation: "`sr package` archives a package for the registry that its `publish` names. A package with no \
                      `publish` is private, so no registry takes it. A `publish` that names two registries leaves \
                      the registry open, so `--registry` names one of them. A registry that its `publish` does not \
                      name takes no archive of it. \
                      For a publishable package, choose a registry listed in `publish` and pass its name with `--registry`.",
    },
    Code {
        code: "SR4011",
        summary: "edge that a registry cannot hold",
        explanation: "A consumer gets each dependency of a published package from a registry. A path or a git \
                      dependency, an edge to a member that does not publish to the same registry, and the need of \
                      built files of a package have no form in a registry. A normal or a build dependency of this \
                      kind stops the archive, and `sr package --list` still gives its files with a warning. \
                      A test dependency of this kind is left out, because no consumer \
                      builds the tests of a dependency. A warning names each one that needs built files. \
                      Publish the member, or depend on a version of a registry. For built files, add them to the \
                      package and read them from its directory.",
    },
    Code {
        code: "SR4012",
        summary: "file that the archive cannot hold",
        explanation: "The archive holds files below the directory of its package. A build that reads a file \
                      outside that directory and below the root fails in each consumer, so `sr package` names the \
                      file and the action that read it. The archive also holds no link to a directory, no path \
                      that the unpack of a consumer refuses, and no more bytes than that unpack takes: 512 MiB, or \
                      20 times the archive. Move the file into the package, or stop the read.",
    },
    Code {
        code: "SR4013",
        summary: "archive that does not build as a dependency",
        explanation: "`sr package` builds its archives as a consumer gets them from a registry: in a scratch root \
                      of its own, with the default features, and with no feature, `[patch]`, or file of the \
                      workspace. A build that passes only in the workspace fails here. The errors above name the \
                      package and the path from the scratch root. Turn on each feature that the package needs \
                      on its own edges, or `--no-verify` writes the archive with no build.",
    },
    Code {
        code: "SR4014",
        summary: "test edge left out of a cycle",
        explanation: "A warning: the package tests with a member that publishes, and that member needs the \
                      package through its normal or build dependencies. Neither could publish before the other, so \
                      the published form leaves out the test edge, and the tests of the published package do not \
                      build where they need that member. Each other test edge to a member that publishes stays, \
                      and that member publishes first. \
                      Move shared test helpers into a package that both packages can use without a dependency cycle.",
    },
    Code {
        code: "SR4015",
        summary: "mutually exclusive features",
        explanation: "A required unit enables more than one feature from a declared feature group. Each note names \
                      an enabling cause. Select one feature from that group, or change the required feature \
                      contexts. Groups do not change dependency resolution. The policy `all` selects the first \
                      feature of each group. Transitive feature edges can still cause a conflict.",
    },
    Code {
        code: "SR4016",
        summary: "unused dependencies unverified",
        explanation: "A required check cannot prove whether each dependency entry of a first-party package is used. \
                      Each note names the missing work: a compile with no record of unused externs (a toolchain \
                      before 1.79), an entry that no required crate receives, or a compile that failed. Fix each \
                      cause, then run `sr check --all-contexts` again. Some entries give only a warning, because code \
                      that no required context compiles can use them. These are an entry that only doctests can use, \
                      and an entry whose condition no required context meets. An entry of a crate that sets the level \
                      of `unused_crate_dependencies` itself also warns, and so does an entry that a source names \
                      under another `cfg`. So does an entry under a feature that the required contexts never turn on \
                      or never turn off. The feature policy `each` checks each feature both ways. An entry that only \
                      nightly crates can use on a stable toolchain warns too (SR4022). For an unmet condition, run \
                      `sr check --all-contexts --target <target>`. The `[lints]` level of `unused_crate_dependencies` \
                      sets the severity of the other findings: `warn` gives a warning, and `allow` turns the check \
                      off.",
    },
    Code {
        code: "SR4017",
        summary: "unused dependency",
        explanation: "A dependency entry of a first-party package has no use in any required context: each crate that \
                      receives it recorded that it does not use it. A use in a binary or a test keeps the entry, and \
                      so does an entry that only enables features of a package that another edge reaches. Remove or \
                      rescope the entry. When the library has doctests, a `[deps]` entry moves to `[test-deps]` \
                      instead, because a doctest can still use it. An alias in `[policy.allow] unused-dependencies` \
                      keeps the entry (SR4025). The `[lints]` level of `unused_crate_dependencies` sets the severity, \
                      as for SR4016.",
    },
    Code {
        code: "SR4018",
        summary: "attribute of an owned lint",
        explanation: "`sr import` found a crate attribute that names `unused_crate_dependencies`. subrosa checks that \
                      lint once for each package, across each crate and context (SR4017). A crate with the \
                      attribute leaves the lint to rustc, as under stable Cargo, so the check of its package stays \
                      unverified (SR4016). Remove the attribute, then set the level of the lint in the `[lints]` \
                      table of the package.",
    },
    Code {
        code: "SR4019",
        summary: "unused private feature",
        explanation: "No required context enables a feature of a private package: no edge of a member, no default, \
                      and no context of the feature policy enables it, and no crate requires it. Run `sr fix` to add \
                      the feature to the package policy. A publishable package keeps each feature, because its users \
                      can select one. A package that no member depends on keeps each feature, and so does a package \
                      with a binary, because the command line enables them. Each feature that those features enable \
                      stays too, and so does each feature that a conditional entry can enable. `sr query invariants` \
                      lists such a feature as unverified.",
    },
    Code {
        code: "SR4020",
        summary: "a package above the minimum compiler",
        explanation: "An MSRV context reaches a member or a path package whose `rust-version` is above the \
                      compiler of the context. The users of the root package build that package \
                      with that compiler too, so the root package breaks its promise. Raise the `rust-version` \
                      of the root package, or lower that of the package. A program can also link a package that needs a \
                      newer Rust than the toolchain of its `[target]` entry. The program takes the versions of the lock, \
                      so move that package with `sr update <name> --precise <version>`, or name a newer toolchain.",
    },
    Code {
        code: "SR4021",
        summary: "an edition above the minimum compiler",
        explanation: "A package states a `rust-version` below the first release of its edition: 1.31 for 2018, 1.56 \
                      for 2021, and 1.85 for 2024. A manifest with no `edition` takes 2024. That compiler cannot \
                      read the edition, so `sr check --msrv` fails before each context and starts no compiler. Cargo \
                      refuses such a manifest when it loads it, so `sr package` and `sr publish` refuse the package \
                      and build nothing. Raise `rust-version`, or set an older `edition`.",
    },
    Code {
        code: "SR4022",
        summary: "a crate for a nightly compiler",
        explanation: "The crate prelude of a crate holds `#![feature(..)]`, which only a nightly compiler reads, \
                      and the toolchain of the project is not nightly. rustc refuses the attribute, also under \
                      Cargo, so no required context checks the crate, and `sr check --all-contexts` passes without \
                      it. A test or a bench with `#![feature(test)]` is the usual case. An entry that only such crates \
                      can use stays unverified (SR4016). Check the crate with a nightly toolchain, or remove the \
                      attribute.",
    },
    Code {
        code: "SR4023",
        summary: "an undeclared cfg",
        explanation: "A condition in a source of a package names a cfg, or a value of one, that the package does not \
                      declare, so rustc reports `unexpected_cfgs`. `sr check --all-contexts` names each such \
                      condition of each required context once for the package. The `[lints]` level of \
                      `unexpected_cfgs` sets the severity: the default `warn` reports a warning, and `allow` turns \
                      the check off. A source attribute can allow the lint, so `sr query invariants` never reports \
                      this invariant as passed. Declare the name in the `[cfg]` of the package, or remove the \
                      condition.",
    },
    Code {
        code: "SR4024",
        summary: "an unreachable `pub` item",
        explanation: "A `pub` item of a package is visible to no other crate, so rustc reports `unreachable_pub`. \
                      subrosa checks it only when `[lints]` sets that lint: `warn` reports a warning, and `deny` or \
                      `forbid` an error. `sr check --all-contexts` names each such item of each required context \
                      once for the package, with the visibility that rustc suggests. A source attribute can allow \
                      the lint, so `sr query invariants` never reports this invariant as passed. Give the item that \
                      visibility, or remove it.",
    },
    Code {
        code: "SR4025",
        summary: "a stale allowance of an unused dependency",
        explanation: "An entry of `[policy.allow] unused-dependencies` in the root manifest allows each alias that it \
                      names, also an unused one. An alias is stale when it allows nothing: each entry of that name \
                      has a use, the package declares no such entry, or no such package exists. A use that a macro \
                      generates keeps the alias, because another target can leave the entry unused. A stale alias \
                      fails `sr check --all-contexts`, so the list only gets shorter. It warns when the `[lints]` \
                      level of `unused_crate_dependencies` is `warn`, or when its `reason` starts with `imported`, as \
                      `sr import` writes it. Run `sr fix` to remove each stale alias, and each entry that then allows \
                      nothing.",
    },
    Code {
        code: "SR4026",
        summary: "a profile that instruments nothing",
        explanation: "`sr test --coverage <format>` runs the tests in the built-in profile `coverage`, which \
                      instruments each unit of a member. With `--coverage`, `--profile` must name `coverage` or a \
                      custom profile that inherits it. Another profile, also `--release`, instruments no unit, so the \
                      report would be empty. `sr fuzz` builds in the built-in profile `fuzz`, which gives each unit \
                      of the target the coverage of libFuzzer. Its `--profile` must name `fuzz` or a custom profile \
                      that inherits it, because libFuzzer finds no new input with no coverage. \
                      Remove the profile override to use the default coverage or fuzz profile. The `profile` of a lock \
                      domain or of a `[target]` entry also replaces both, so put a package with such tests into another \
                      domain, or run them for another target.",
    },
    Code {
        code: "SR4027",
        summary: "two documented crates with one crate name",
        explanation: "rustdoc writes the docs of a crate into the directory of its crate name, so the doc directory \
                      holds one crate of each name. As `cargo doc` does, subrosa first leaves out the crates of the \
                      host and the older versions of one package. When two crates of one name still stay, the crate \
                      of a member stays, else the first crate of the plan. The warning names each crate that the docs \
                      leave out, and the crate that stays. A link to a crate that the docs leave out goes to the \
                      directory of its name. Cargo documents both crates there and warns of an output filename \
                      collision. When the docs leave out the crate of a member, rename one of the crates, or give one \
                      of them `doc = false`. One `rustdoc` writes the pages of a request. So the docs also leave out \
                      each root crate of a lock domain with a `toolchain` of its own, unless the request names only such \
                      crates, as in `sr doc -p gen`.",
    },
    Code {
        code: "SR4028",
        summary: "no page to open",
        explanation: "`sr doc --open` opens the page of the first root crate of the request. The root crates \
                      are the library and the binaries of each package that the request names. A crate with \
                      `doc = false` is no root crate. When the request documents no root crate, there is no page to \
                      open. The docs that the request built stay, so the exit code stays 0. \
                      Select a package with a documented library or binary, then run `sr doc --open` again.",
    },
    Code {
        code: "SR4029",
        summary: "two packages under one dependency name",
        explanation: "Two entries link different packages under one local name on the target of a crate. \
                      The diagnostic names both packages, the target, and the requirements. Give different packages \
                      different local names. For two versions of the same package, use a common requirement or \
                      conditions that cannot apply together. `sr lock` checks versions that must agree on a declared \
                      target or everywhere under one condition. An entry of `[deps]` and an entry of `[test-deps]` \
                      with no common version take a version each, as in Cargo. Then each crate that links one of \
                      them builds, and only a test crate, which links both, stops.",
    },
    Code {
        code: "SR4030",
        summary: "two owners of one native library",
        explanation: "Two packages declare the same native library with `links`. A linker can silently select the wrong implementation. \
                      Use one package for the library in each resolution domain. Separate domains can choose different owners for \
                      separate programs. If one program links both, change its dependencies to use the same owner.",
    },
    Code {
        code: "SR4031",
        summary: "incompatible deployment target",
        explanation: "A Linux GNU baseline selects the newest glibc symbols that the program can require. \
                      Use a suffix from .2.17 through .2.44 on aarch64-unknown-linux-gnu or x86_64-unknown-linux-gnu. \
                      Remove a linker override for a glibc baseline. Verify the selected Rust distribution and the link inputs. \
                      For an SDK target, supply the local SDK or configure the target linker. A universal2 build requires both Mac slices. \
                      For a chip, add its linker script to the `rustflags` of the target. With no script and no entry point, \
                      the linker keeps no code. Cargo passes that empty program, and subrosa refuses it.",
    },
    Code {
        code: "SR4032",
        summary: "feature contexts with no test",
        explanation: "The `test` check of `sr ci` runs the tests with the default features of each package. No test runs in \
                      the other contexts of `[policy] features`, so a defect that only a test finds there passes. Name \
                      each context whose tests must run in `test-features` of the same table, such as \
                      `test-features = [\"mode:all\"]`. `sr ci` then also runs the tests of the package in it.",
    },
    Code {
        code: "SR4033",
        summary: "a library of another compiler",
        explanation: "A lock domain can name its own compiler, as in \
                      `[domains.gen] toolchain = \"nightly-2026-12-05\"`. rustc reads only a library that the same rustc \
                      wrote, and a proc macro is such a library too. So no crate links a library of a domain with \
                      another compiler. The error names the dependency and both compilers. A file crosses them: take \
                      the program of the package with `artifact = \"bin\"`, or a C library with \
                      `artifact = \"cdylib\"`. When a crate of the domain must link a library of the project, give the \
                      domain a `root` and name the library by its `path`. The domain then builds a copy of its own from \
                      the `Cargo.toml` of the library, which `sr export` writes.",
    },
    Code {
        code: "SR4034",
        summary: "tests with no coverage",
        explanation: "`llvm-cov` reads only the counters of its own LLVM, so one report of `sr test --coverage` holds the \
                      crates of one compiler: that of the project, or that of the first test when the project builds \
                      none of them. The tests of a lock domain with a `toolchain` of its own then run with no \
                      counters, and the warning names their packages. `sr test -p <package> --coverage <format>` \
                      writes a report for them. The tests of a domain with a `profile` never have counters.",
    },
    Code {
        code: "SR4035",
        summary: "archive that no commit holds",
        explanation: "A registry keeps each version forever, so `sr package` and `sr publish` stop when a file of an \
                      archive differs from the commit of `HEAD`. Each note names one: a changed file, a file that Git \
                      does not track, a file that Git ignores and `include` takes, or a manifest or a lock that gives \
                      the published `Cargo.toml` and `Cargo.lock`. Commit the file, or leave it out with `exclude`. \
                      `--allow-dirty` permits it, and `.cargo_vcs_info.json` in the archive then says so. A warning \
                      names a package that no commit of a Git repository holds. Its archive takes each file of its \
                      directory and names no commit.",
    },
    Code {
        code: "SR4036",
        summary: "requirement that an archive raises",
        explanation: "A consumer can take each version that a published requirement permits. So `sr package` and \
                      `sr publish` check the archive again, with the lowest version that each requirement of its \
                      manifest permits. They check each feature set of `[policy] features`, or all features at once \
                      with no such key. A feature that no set turns on gets no check. Every other package keeps the \
                      version of the lock. When each check passes, the archive keeps the requirement of the manifest. \
                      The archive raises a requirement to the version of the lock when a check fails, when no check \
                      links the dependency on this host, and with `--no-verify`, which makes no check. A note names \
                      each such requirement and its new form, and the last note gives the reason. Write the version of \
                      the lock in the manifest, or correct the package for the lower one. If two features exclude each \
                      other, name the sets that build in `[policy] features`.",
    },
    Code {
        code: "SR4037",
        summary: "check that only the shell asks for",
        explanation: "A variable such as `RUSTFLAGS=\"-D warnings\"` makes Cargo fail where subrosa could pass, because \
                      subrosa reads no variable of Cargo or rustup. So a run stops when such a variable asks for a \
                      check that the run does not make: a denied lint, a cfg, a target, a target feature, a panic \
                      strategy, an overflow or debug check, a sanitizer, a runner, or another toolchain. The error \
                      gives the option that makes the check in this run and the text that makes it in the manifest. \
                      With `warnings = \"deny\"` in `[lints]`, a run makes the check of `-D warnings`, so the variable \
                      can stay for the Cargo jobs of the same workflow. A run below `cargo` or a proxy of rustup \
                      does not judge the variables that these set for their children, and `sr tool` judges none.",
    },
    Code {
        code: "SR4038",
        summary: "a target or a fuzz crate with no check",
        explanation: "`[toolchain] targets` names each target of the project, and a member can have a fuzz crate. No check \
                      of `[policy] required` covers what the warning names, so an error there passes `sr ci`. The \
                      check `targets` checks the crates that users build on each target. It takes the default \
                      features of a package, or the feature sets that its `[policy.targets]` gives the target. The \
                      checks `check` and `fuzz` cover each fuzz crate.",
    },
    Code {
        code: "SR5001",
        summary: "no store",
        explanation: "A build writes each output into the store, which the `store` configuration key names. Its \
                      value is empty. Set it to a directory, or remove the empty value to use the default. \
                      Without a store, nothing builds, and no build has an event log.",
    },
    Code {
        code: "SR5002",
        summary: "the store failed",
        explanation: "A file effect in the store failed: an output directory, a record, a dep-info file, the \
                      final flush, or a change of the private copy of `sr import --check`. The message names the \
                      path that failed, then the error of the host. Results that the build published before the \
                      error stay valid. \
                      Check free space and permissions at the reported store path. Correct the filesystem error before you repeat the command.",
    },
    Code {
        code: "SR5003",
        summary: "build failed",
        explanation: "A compile failed, or the `[lints]` of the project deny a warning that it reported. The \
                      diagnostics are above. A note gives what rustc wrote outside its diagnostics, such as a panic \
                      or an internal compiler error, and names a compile that failed with no error. When the kernel \
                      refused a write of a proc macro, a note names each path and what the compile can write. A note \
                      names each shell variable that a proc macro or `env!` read and that the build environment omits. \
                      After a wrong name of an artifact variable, a note gives the names that the crate gets. Each \
                      action that does not need the crate still ran. The next build reuses its result. A compile \
                      that failed only for a denied warning keeps its result too. In `sr ci`, the help gives the \
                      command that compiles the crates of the check again. \
                      Fix the first compiler error or denied lint. In CI, rerun the compile command shown in the diagnostic.",
    },
    Code {
        code: "SR5004",
        summary: "a tool cannot start",
        explanation: "Check the program path and execute permission. The program can be a compiler, an extension, \
                      the program of `sr run`, or the `sr` of a phase of `sr import --check`. \
                      If the optional coordinator cannot accept a request, the editor checks the draft directly. \
                      A versioned editor check has 15 minutes unless `--timeout-ms` sets a shorter limit. \
                      Close standard input and read the reply. \
                      If the caller cannot store the reply, check free space and the file size limit. \
                      If a worker stops, request a new check. If `sr doc --open` cannot open the page, the command \
                      gives a warning and keeps exit code 0. Open the generated page directly.",
    },
    Code {
        code: "SR5005",
        summary: "another tree for one key",
        explanation: "An action built a tree that differs from the tree in the record of its key. The first \
                      record stays. It is not an error, but a key misses an input, or a tool is not \
                      deterministic. Compare the outputs for the two tree digests. Check the action for undeclared inputs or nondeterministic output.",
    },
    Code {
        code: "SR5006",
        summary: "event log not written",
        explanation: "A build ran, but subrosa could not write its event log into the state directory of the \
                      workspace in the store, or the mark that names the build there until it writes its log. The \
                      build and its results are correct, and the next build that runs writes a new log. With no \
                      mark, a kill of the build goes unseen by `sr query timings` and `sr why rebuild`. \
                      Restore write access and free space in the workspace state directory. Run the build again to record its events.",
    },
    Code {
        code: "SR5007",
        summary: "no event log",
        explanation: "`sr query timings` and `sr why rebuild` read the newest event log of the workspace. \
                      Each build that runs writes one into the state directory of the workspace in the store. \
                      No build of this workspace wrote one, or the newest one is damaged or comes from another \
                      version of subrosa. Or the newest build ended before it wrote its log: a kill, an interrupt, \
                      or a crash stopped it. Then the newest log is of an older build, so subrosa shows none. Run \
                      `sr build` or `sr check`, then ask again.",
    },
    Code {
        code: "SR5008",
        summary: "no action of the crate",
        explanation: "`sr why rebuild` reads the newest event log of the workspace, and the last build that ran \
                      has no action of the crate that you named. Check the name of the crate, or build it, then \
                      ask again.",
    },
    Code {
        code: "SR5009",
        summary: "a build script failed",
        explanation: "The build script of a package exited with a code other than 0, wrote `cargo::error`, or wrote a \
                      line that Cargo refuses. A kernel memory kill reports the observed peak. \
                      The diagnostic holds each message and the head of the output of the \
                      script. When the kernel refused a write of the script, a note names each path and what the \
                      script can write. Each action that does not need the package still ran. When rustc found no standard library of a target (E0463), \
                      as in a nested `cargo build --target`, a note names the target. The help then gives the line of `[toolchain] std` that adds it. \
                      Fix the first error from the build script. For a denied write, direct the output to the permitted directory.",
    },
    Code {
        code: "SR5011",
        summary: "a build script runs a nested build of Cargo",
        explanation: "The build script of a member built with Cargo, through `$CARGO` or the `cargo` of `PATH`. The \
                      build goes on, and the result is that of Cargo. subrosa as `$CARGO` answers `metadata`, \
                      `locate-project`, and `--version` of the project from the facts of the build, and the Cargo of \
                      the toolchain takes each other command. The script runs again after a change of a file that the \
                      nested build read. An `artifact` entry then compiles only the changed crates, and each checkout \
                      shares the result. The help names the package, target, features, entry, and variable that \
                      replace the nested build. A known builder crate gets its recipe. A lock domain gives the \
                      package a compiler, a target, and a profile of its own.",
    },
    Code {
        code: "SR5012",
        summary: "an input changed while its action ran",
        explanation: "A file or directory that an action read changed while the action ran, or its times cannot show \
                      that it did not. subrosa keeps no result of that run, so the next build runs the action again. \
                      The build goes on with the outputs of that run. When another writer than the build changed a \
                      source of the build, the build then fails with SR5032. Let writes to the named input finish, \
                      then rebuild the affected crate.",
    },
    Code {
        code: "SR5013",
        summary: "a final artifact cannot be written",
        explanation: "After a build, subrosa copies the selected public products from the store into `target/`. A copy, or its rename \
                      onto the file in `target/`, failed. `sr doc` also writes its doc directory, `target/doc`: \
                      the copy of the docs of the dependencies, or its state. `sr test --run-bundle` writes each \
                      file of the tests of its bundle into `target/`. `sr test --verify-reuse` writes the output of \
                      each pass that differed below `verify-reuse/` in the profile directory of `target/`. The \
                      message names the file and the error of the host. The store keeps each result. The next build \
                      writes a final file again, and the next verification that differs writes its output again. \
                      Close programs that hold the destination open. Check its write access and free space, then repeat the command.",
    },
    Code {
        code: "SR5014",
        summary: "the tracer does not serve the host of the toolchain",
        explanation: "The toolchain runs on a host that this tracer cannot observe. Linux x86_64 and AArch64 releases \
                      carry tracers for GNU and musl toolchains of the same architecture. macOS supports arm64. \
                      Windows supports x86_64. Select a toolchain for a supported host.",
    },
    Code {
        code: "SR5015",
        summary: "a file of `tests/` that no compile reads",
        explanation: "A package has one test crate, `tests/main.rs`, and each other file of `tests/` is a module \
                      of it. subrosa never reads `mod` items, so it learns which files a test crate reads \
                      from the compile. No compile of the build read this file: no `mod` item names it, or a cfg \
                      excludes its `mod` item in this build. Add `mod <name>;` to `tests/main.rs`, or declare the \
                      file as a crate in `[crates]`. A file in a directory of `tests/` gets no warning.",
    },
    Code {
        code: "SR5016",
        summary: "a native compiler or linker cannot start or prepare its inputs",
        explanation: "On a Mac, subrosa starts the tool of the selected developer directory in place of its launcher in `/usr/bin`, such as `/usr/bin/cc`. A Mac link resolves immutable object paths before clang runs. A managed MSVC link uses stable temporary paths before LLD runs. Its arguments cannot be prepared, or the linker cannot start. The compiler reports the failed link. On each target, subrosa also gives stable object names to the archive of each incremental library after its compile, so that each store builds the same archive. When it cannot read that archive, the message names the package. subrosa publishes no result of that action. Check the compiler, linker, SDK, or input path named in the host error. Restore the missing tool or file.",
    },
    Code {
        code: "SR5017",
        summary: "a test or a bench failed",
        explanation: "A run of `sr test`, `sr bench`, or `sr fuzz` failed: a case failed, or the binary of the run \
                      did not exit with 0. subrosa prints the output of each failed run first, then SR5077 for each \
                      failed case, or SR5062 for a failed campaign of `sr fuzz`. Follow the preceding case or fuzz diagnostic to reproduce the failure. Fix it, then repeat the original command.",
    },
    Code {
        code: "SR5018",
        summary: "format drift",
        explanation: "`sr fmt --check` found a crate root that the formatter would rewrite. subrosa prints the \
                      diff first, as `rustfmt --check` prints it. A note names each crate root that drifts. Run `sr fmt` to rewrite \
                      them.",
    },
    Code {
        code: "SR5019",
        summary: "rustfmt failed",
        explanation: "rustfmt could not check or rewrite a crate root, or format the text of `sr fmt --stdin`, \
                      for example because a file does not parse. `sr fmt` still formats each other crate root. Correct the \
                      syntax or file error in the rustfmt output, then run `sr fmt` again.",
    },
    Code {
        code: "SR5020",
        summary: "a filesystem has no headroom",
        explanation: "A filesystem that a command writes has fewer free bytes than its floor, a quarter of the \
                      machine key `store-free`. Below the floor, a build waits while its command removes what it can: \
                      temporary data, unused incremental slots, and outputs that nothing holds. It fails only when \
                      nothing is left to remove. The error names the filesystem, its free bytes, and the floor. A \
                      build that stops also names the bytes that the running commands hold, and the crates that it \
                      skips. Free space on the filesystem, or lower `store-free`.",
    },
    Code {
        code: "SR5021",
        summary: "the store does not verify",
        explanation: "`sr store verify` read a file of the store that does not hold what its record or its name \
                      gives: a record that does not open or decode, an output directory or a source \
                      tree with another digest, or a blob or a file of a toolchain whose digest differs from its \
                      name. The error names the file, its record, and both digests. Remove the file, or the whole \
                      store, and build again. A source tree, `src-v1/<tree>`, that does not verify comes again with \
                      the next build after its removal.",
    },
    Code {
        code: "SR5022",
        summary: "cleanup left a file",
        explanation: "A sweep of the store, `sr clean`, or the end of `sr import --check` could not remove a file or \
                      a directory. For example, a build or a test holds `target/`, or a program on Windows holds \
                      the file. The warning names the path. Close the process that holds the path. Repeat the cleanup operation.",
    },
    Code {
        code: "SR5023",
        summary: "machine admission failed",
        explanation: "subrosa cannot start or use this user's machine admission service. The diagnostic names the \
                      failed resource. When the service ends, each client starts the next service and goes on: its \
                      processes keep their CPU slots, and each wait goes to the next service. A client that cannot \
                      start the next service stops its process trees before their CPU slots return. A memory request \
                      that cannot fit reports its required capacity. \
                      Restore access to the named resource. For a request above capacity, reduce its memory requirement or use a larger host.",
    },
    Code {
        code: "SR5024",
        summary: "a test ran longer than its timeout",
        explanation: "A process of `sr test` ran longer than its `timeout`, so subrosa stopped its process tree. The \
                      first group of the root `[test]` that takes the case and sets `timeout` sets it, else `[test]` \
                      itself, and the help names that table. A libtest case runs in a process of its own, so only \
                      that case failed. The doctests of a library, and the tests of a group with `process = \
                      \"shared\"`, run in one process. It gets `timeout` for each of its tests, and the compile of \
                      doctests has no limit. There, and in a custom harness, each selected case that had not ended \
                      failed. For a fuzz crate, `timeout` applies to each input, and libFuzzer fails the input that \
                      it ran. A retry of `retries` runs the failed cases again. Raise `timeout`, or make the test end \
                      sooner.",
    },
    Code {
        code: "SR5025",
        summary: "a slow test",
        explanation: "A test process exceeded its `slow` limit, which a process of several tests gets for each of \
                      them. The warning gives the longest attempt and the table that sets the limit. The first matching group that sets `slow` supplies the limit. Other cases \
                      use the root `[test]`. The run keeps its outcome. The warning names each libtest case that ran \
                      in its own process and exceeded the limit. Make the test faster, or raise `slow`.",
    },
    Code {
        code: "SR5026",
        summary: "a flaky test",
        explanation: "A case of a run of `sr test` failed, then passed when its `retries` ran it again. \
                      The first group of the root `[test]` that takes the case and sets \
                      `retries` sets them, else `[test]` itself. subrosa counts the case as passed and names it \
                      here. A case that fails on each attempt stays failed. Make the test give one outcome on each \
                      run.",
    },
    Code {
        code: "SR5027",
        summary: "the JUnit report cannot be written",
        explanation: "`sr test --junit <file>` writes the JUnit report of each run to the file, and \
                      subrosa cannot write it. The error names the file and the cause. The runs keep their outcomes. \
                      Name a file in a directory that exists and that subrosa can write.",
    },
    Code {
        code: "SR5028",
        summary: "a test run has no recorded outcome",
        explanation: "`sr test --failed` runs only the cases whose last recorded outcome failed. \
                      subrosa records the outcome of each case of each run. This run unit has no record: it \
                      never ran in this workspace, or GC removed its record. Let this run finish to record the outcomes. A later `sr test --failed` can use them.",
    },
    Code {
        code: "SR5029",
        summary: "work waits for machine admission",
        explanation: "The machine admission service holds work back. The reason is `cpu` for CPU slots, \
                      `memory` for a memory reservation, `pressure` for low available memory, or `exclusive` for \
                      work that needs an idle machine. A memory wait gives the requested and available bytes for one waiting \
                      request at its scheduling decision. Notes identify up to three commands that hold CPU slots. Each note \
                      gives the process ID, CPU slots, reserved bytes, command, and directory. A holder can be this \
                      command. Work continues when capacity returns. Without a terminal, each reason must last five \
                      continuous seconds. The command warns once per reason. A terminal shows the wait on its live line. \
                      Wait, or stop a holder that a note names.",
    },
    Code {
        code: "SR5030",
        summary: "a required check did not pass",
        explanation: "A required CI check failed or lacks an input. Each failed check gives its diagnostic. The summary names each missing input. Restore the verified snapshot when the supply-chain check cannot read it.",
    },
    Code {
        code: "SR5031",
        summary: "subrosa writes no step summary",
        explanation: "In GitHub Actions, each command appends one section to the file that `GITHUB_STEP_SUMMARY` \
                      names. subrosa cannot write that file, or the section would take the file of the step \
                      past 960 KiB. GitHub shows at most 1 MiB of summary for one step, and it drops a summary near \
                      that size. The log and the annotations stay. Run a command whose summary is large in a step \
                      of its own.",
    },
    Code {
        code: "SR5032",
        summary: "an input changed while subrosa used it",
        explanation: "Another writer changed a file while the command used it, so the result could mix two states of \
                      the inputs. The command fails and publishes no part of its result. A file that the command \
                      wrote does not count, and neither does a file in the store or in `target/`. In a build, only \
                      the checkout, the path packages, and the compilers count. A change elsewhere is SR5012, and the \
                      build goes on. The store keeps each result record, so the next run reuses each one that still \
                      holds. The message names the file. Run the command again.",
    },
    Code {
        code: "SR5033",
        summary: "a test crate did not run for its `requires`",
        explanation: "A crate of a root package of `sr test`, `sr bench`, or `sr fuzz` names features in its \
                      `requires` that the request does not enable. The plan leaves the \
                      crate out, so none of its tests ran, or no campaign of the fuzz crate ran. `cargo test` skips \
                      such a crate with no message. Enable the features with `--features`, or remove them from \
                      `requires`.",
    },
    Code {
        code: "SR5034",
        summary: "a plan of `sr ci` has no source",
        explanation: "A plan of `sr ci` binds the commit of `HEAD` and each change of the worktree, so that each \
                      shard can check that it runs the same source. A host can check no other source \
                      without git. The message gives why git cannot compare the worktree with `HEAD`. Create the plan and run each shard in a Git worktree of the commit to check.",
    },
    Code {
        code: "SR5035",
        summary: "a plan file is not intact",
        explanation: "`sr ci --partition` and `sr ci verify` read a plan file, and check the ID of each item and \
                      the digest of the plan, which covers each item and the status of each obligation. \
                      The file holds no plan, another version of it, a record of another shape, or a record \
                      that changed after `sr ci --plan` wrote it. The message names the first fault. Give each \
                      shard the file of one `sr ci --plan --format json`.",
    },
    Code {
        code: "SR5036",
        summary: "a plan is of another source or release",
        explanation: "A plan, its shards, and `sr ci verify` must run one release of subrosa. Before it runs, `sr ci \
                      --partition` also checks the commit of `HEAD`, each change of the worktree, the build \
                      toolchain, and the policy against its plan. One of them differs, so the shard runs nothing, \
                      because its results would not count. The message names the first input that differs. Generate a new plan, or use the release, commit, toolchain, and policy that produced the existing plan.",
    },
    Code {
        code: "SR5037",
        summary: "edit set failed in the workspace",
        explanation: "The candidate passed in its copy. After the write of its edit set, the check of the same \
                      request in the workspace failed. Another writer changed a file after the copy, or an action \
                      read a path outside the root. subrosa rolled the edit set back. The notes give each cause. Run \
                      the command again.",
    },
    Code {
        code: "SR5038",
        summary: "candidate workspace unavailable",
        explanation: "subrosa could not prepare the private workspace, validate an input, or protect a saved file during a draft check or test. \
                      The message gives the cause. For an unsaved buffer, save the document and run `sr check` to get a verdict.",
    },
    Code {
        code: "SR5039",
        summary: "a test left a process running",
        explanation: "A process of a test ended, and a process that it started still ran 100 ms later. \
                      subrosa killed the process tree of the test, and the test keeps \
                      its outcome. Such a process can hold a port, a lock, or a file of the next test. Wait for each \
                      process that the test starts, or end it before the test ends.",
    },
    Code {
        code: "SR5040",
        summary: "fixes rolled back",
        explanation: "`sr fix` writes the fixes of each round as one edit set, then checks each \
                      required context again. That check had an error that the check before the round did not \
                      have, so subrosa rolled the round back, with each lock that the check wrote. The rounds \
                      before it stay. The notes give each new error, and the first one of rustc. Make the fix by hand.",
    },
    Code {
        code: "SR5041",
        summary: "the shard records do not cover a plan of `sr ci`",
        explanation: "`sr ci verify` checks that the shard records cover each assignment of the plan. An assignment \
                      verifies when one record of its shard binds the plan, its source, and its toolchain, ends, and \
                      covers the assignment with work that ran or reused its result. A note names each assignment \
                      that did not verify, and why: no record, a record of another plan, two records, a record that \
                      did not end, or work that failed. A test count or an exit code proves nothing. A required check \
                      that the plan does not mark `planned` never verifies. With `--base`, a note also names each \
                      failure that the records of the base commit have too. Run each shard that did not verify again, \
                      and give the record of its last run.",
    },
    Code {
        code: "SR5042",
        summary: "a shard record cannot be written",
        explanation: "`sr ci --partition --record <file>` writes the shard record of the shard to the file: its \
                      `shard` record before the shard runs, then the rest when it ends. The file \
                      cannot be written: its directory is missing or cannot be written, or the disk is full. A \
                      shard that cannot start its record runs nothing. Give `--record` a file in a directory that \
                      subrosa can write.",
    },
    Code {
        code: "SR5043",
        summary: "a shard record of `--weights` gives no weights",
        explanation: "`sr ci --plan --weights <record>` weighs each item of the plan by the work that the shard \
                      records of an earlier run recorded. The file cannot be read, or it holds no \
                      intact shard record of this version. The message gives why. The plan weighs the items of \
                      that record by the store, as with no record, so the shards can balance less well. Give \
                      `--weights` the files that `sr ci --partition --record` wrote.",
    },
    Code {
        code: "SR5044",
        summary: "a bundle cannot be written",
        explanation: "`sr test --bundle <file>` writes the plan of the tests and each file that they need to the \
                      file. The file cannot be written: its directory is missing or \
                      cannot be written, or the disk is full. Give `--bundle` a file in a directory that subrosa can \
                      write. Write it outside the worktree, or below an ignored path: an untracked file changes the \
                      source that the plan binds.",
    },
    Code {
        code: "SR5045",
        summary: "a set of files cannot be written",
        explanation: "`sr test --bless` writes the `<case>.stderr` file of each compile-fail case, and `sr fuzz \
                      --minimize` writes each merged corpus, as one set of files. Each writes under the lock of the \
                      workspace, and only over the bytes that the run read. A file changed after the run read it, a \
                      write failed, or the lock did not open. The error names the file and the cause, and subrosa \
                      writes no part of the set. Run the command again. When a corpus file has the SHA-1 name of \
                      other bytes, rename it first.",
    },
    Code {
        code: "SR5046",
        summary: "the cases of a ui crate are ignored",
        explanation: "The `ignore` of a crate of kind `ui` holds in this context, so `sr test` builds \
                      and compares none of its cases, as `cargo test` ignores the trybuild test that holds them. Its \
                      condition can test a feature, the target, or the compiler: `rustversion = \"nightly\"` holds \
                      only on a nightly toolchain. The note gives the condition. Run the cases where it does not \
                      hold, or remove the `ignore`.",
    },
    Code {
        code: "SR5047",
        summary: "the words of sr test select no test",
        explanation: "The words of `sr test` before `--` select its tests: `package:<pattern>`, `crate:<pattern>`, \
                      `test:<pattern>`, `kind:<pattern>`, or a part of a test name, each also after `!`. In a pattern, \
                      `*` stands for any text. No test of the run meets the words, so the run fails, because a typo \
                      must not pass. With `--since`, a run of no test passes when `--since` leaves out a crate that \
                      the words can select. A term that can select no crate, such as `package:nope`, still fails. A \
                      part of a test name selects each libtest binary and the doctests of each library, so with \
                      `--since`, a typo in a test name can pass. Name a package, a crate, a kind, or a test that the \
                      run holds. A run with no words takes those of `[test] select` in the root `subrosa.toml`. It \
                      fails only for a term with no `!`.",
    },
    Code {
        code: "SR5048",
        summary: "work waits for the lock of the workspace",
        explanation: "Another process holds the workspace lock while it validates and publishes an edit. \
                      The notice identifies the holder when its record is available. \
                      subrosa waits up to 30 seconds. \
                      An interrupt or timeout ends the wait and leaves the holder in control. \
                      Wait for the process that holds the lock. Repeat the command if the wait expires.",
    },
    Code {
        code: "SR5049",
        summary: "a command wrote more than the store budget",
        explanation: "A command wrote more bytes into the store than the machine key `store-size` allows. The store \
                      cannot hold the working set of the command in its budget, and no sweep removes what the command \
                      uses. The warning names the budget, the bytes that the command wrote, and the class of the \
                      largest part. Raise `store-size`, or write less, such as less debug information.",
    },
    Code {
        code: "SR5050",
        summary: "a project root whose path is not UTF-8",
        explanation: "The real path of the project root is not valid UTF-8. rustc refuses an argument that is not \
                      UTF-8, and each compile names the root, so each compile below it fails, as under Cargo. subrosa \
                      refuses each build there before its first action, so a warm store cannot hide the fault until \
                      the first edit. A note names the directory whose name is not UTF-8. Rename it, or move the \
                      project.",
    },
    Code {
        code: "SR5051",
        summary: "the store belongs to another user",
        explanation: "On Unix, the store root that the `store` key names belongs to another user, who is not user 0. \
                      That user can put a result into the store that your build then runs or links. The notes name \
                      both user IDs. On NFS with `all_squash`, or behind an EFS access point, each user writes as one \
                      owner, so each root there fails this check. Set `store` to a directory of your own on a local \
                      filesystem. A root of user 0 passes, and user 0 passes with each root. subrosa makes a new \
                      store root with mode 0700, and changes the mode of no root that exists.",
    },
    Code {
        code: "SR5052",
        summary: "a compile-fail case does not give its expected diagnostics",
        explanation: "A case of a crate of kind `ui` must fail to compile, and its normalized diagnostics must equal \
                      its expected file `<case>.stderr`. The message gives the reason: the diagnostics \
                      differ from the file, the file is missing or does not read, or the case compiled. The output of \
                      the case shows the diff or the diagnostics. Review the diff. Run `sr test --bless` only if the new diagnostics are correct. Fix the source if the case unexpectedly compiled.",
    },
    Code {
        code: "SR5053",
        summary: "two crates give one final file",
        explanation: "Two crates of one build give one file in `target/`. Examples are two crates of one name and one \
                      kind in two packages, and a binary and a fuzz crate of one name. On an MSVC target, a binary \
                      and a `cdylib` of one name share the PDB `<name>.pdb`. On a volume that ignores case, such as \
                      APFS and NTFS by default, names that differ only in case also give one file. One crate places \
                      the file, in this order: a binary, an example, a fuzz crate, a `cdylib`, and a `staticlib`. Of \
                      two crates of one kind, the package whose name sorts first places it, else the first crate of \
                      the plan. The notes name both crates. The other file stays in the store, and each build warns \
                      again. Give the crates names that differ in more than case, or build them in two runs.",
    },
    Code {
        code: "SR5054",
        summary: "a bundle that is not intact",
        explanation: "`sr test --run-bundle` and `sr ci verify` check a bundle of `sr test --bundle` before they use \
                      it. A bundle is a tar archive: a manifest with the plan of the tests, then each file of the \
                      tests, named by its digest. They refuse a bundle with a missing or damaged manifest, a plan \
                      that is not intact, a run unit that does not match the plan, a file outside the target \
                      directory, or two files at one place. `--run-bundle` also refuses a file whose bytes give \
                      another digest, and a file that the bundle lacks. The message gives the reason. A digest shows \
                      that the bundle is intact, not who wrote it. Give each host the whole file of one `sr test \
                      --bundle`.",
    },
    Code {
        code: "SR5055",
        summary: "tests that a bundle leaves out",
        explanation: "A bundle holds no test that compiles when it runs: rustdoc \
                      compiles each doctest, and each case of a `ui` crate is a compile. The host of a bundle runs \
                      no compile. The notes name each library whose doctests, and each `ui` crate whose cases, the \
                      bundle leaves out. Run them with `sr test kind:doctest kind:ui` on a host that builds them.",
    },
    Code {
        code: "SR5060",
        summary: "a coverage tool failed",
        explanation: "After the runs of a coverage run, `llvm-profdata` merges the counter files of each process, and \
                      `llvm-cov` writes each report. The tool named in the message did not start or \
                      failed, and the notes give its standard error. The runs keep their outcomes. The tools come \
                      from the component `llvm-tools` of the toolchain of the build. \
                      Check the named tool and its input files. Restore the matching `llvm-tools` component if the tool is missing.",
    },
    Code {
        code: "SR5061",
        summary: "a coverage run with no counters",
        explanation: "No process of an instrumented binary ended in the coverage run, so no counter file holds a \
                      count, and subrosa writes no report. The words of `sr test` can select only \
                      doctests, which a coverage run does not build, or a selection can leave each test out. \
                      Select a test that runs an instrumented binary, then repeat the coverage command.",
    },
    Code {
        code: "SR5062",
        summary: "a fuzz process failed",
        explanation: "A campaign of `sr fuzz`, its run of one input with `--input`, or its merge with `--minimize` \
                      did not exit with 0. A merge that finds a failing input fails too, and then no corpus changes. \
                      When libFuzzer found a failing input, the store keeps it as a blob, and a note gives its kind, \
                      such as `crash` or `timeout`, and its path. A note gives the first `SUMMARY:` line of libFuzzer \
                      or the sanitizer. Another note gives the seed of the campaign, which `--runs` takes to run the \
                      same inputs. Run `sr fuzz <crate> --input <path>` to run the input alone. Fix the cause, then \
                      copy the input into `corpus/<crate>/`, so that `sr test kind:fuzz` replays it. The store keeps \
                      a blob until its garbage collection.",
    },
    Code {
        code: "SR5063",
        summary: "a fuzz crate with no input",
        explanation: "`sr test kind:fuzz` replays each input of `corpus/<crate>/` of each fuzz crate. The corpus of \
                      the fuzz crate that the message names holds no file, so its replay runs only the empty input. \
                      This finds a target that cannot start, and few other defects. `cargo fuzz init` makes git \
                      ignore `corpus/`, so a corpus can be local only. Add a representative input to the corpus and \
                      commit it. To exclude this crate, pass `!crate:<name>`.",
    },
    Code {
        code: "SR5064",
        summary: "a corpus input whose name is no UTF-8",
        explanation: "Each input of the corpus `corpus/<crate>/` of a fuzz crate is a case of `sr test kind:fuzz`, \
                      named by its file. The name of a case is UTF-8, and the file that the message \
                      names has a name that is not. So the replay of that fuzz crate starts no process, and \
                      neither does its merge of `sr fuzz --minimize`. Rename the file: libFuzzer names each input \
                      that it finds by the hex digits of its SHA-1.",
    },
    Code {
        code: "SR5065",
        summary: "work waits for the doc directory",
        explanation: "One `sr doc` at a time writes the doc directory of a worktree, `target/doc`. \
                      Another `sr doc` of the worktree holds it, so this run waits before it builds. Then it reads \
                      the state that the other run wrote, and builds what that state needs. The wait holds no CPU \
                      slot. An interrupt stops the wait, and the run writes nothing. \
                      Wait for the current documentation build to finish, or stop the waiting command.",
    },
    Code {
        code: "SR5066",
        summary: "work waits for the docs of the dependencies",
        explanation: "The dependencies of a doc request are one result of the store, the group. \
                      Another `sr doc`, also of another worktree, documents the same dependencies and holds the \
                      claim of the group. So this run waits until that run records those docs, or gives them up \
                      when a step of the group fails or the run ends. Then this run takes those docs, or documents \
                      the dependencies when that run left none. The wait holds no CPU slot. \
                      Let the other documentation build finish. The waiting command then continues on its own.",
    },
    Code {
        code: "SR5067",
        summary: "a path that is not UTF-8",
        explanation: "A file or a directory has a name that is not valid UTF-8, and the command must give its path as \
                      text. Its lossy text names another file, so subrosa refuses the path. As Cargo does, `sr \
                      package` refuses such a file, and `sr new` refuses such a member. rustc takes no such argument, \
                      so each build skips a crate file or a `ui` case of such a name and warns, as Cargo and trybuild \
                      skip them. Rename it. In a package, you can also leave it out with `exclude`.",
    },
    Code {
        code: "SR5068",
        summary: "a test that ran out of memory beside other tests",
        explanation: "The kernel killed the process tree of a case of `sr test` for memory while other tests ran \
                      beside it. Only a delegated memory controller of Linux gives this \
                      evidence. subrosa ran the case once more, alone, and the outcome is that of this run. The \
                      history keeps the peak of the case, so the next run gives it room for that peak. Lower the \
                      memory that the test uses, or put it in a group of `[test]` with `threads = 1`.",
    },
    Code {
        code: "SR5069",
        summary: "a test that ran out of memory alone",
        explanation: "The kernel killed the process tree of a case of `sr test` for memory with no more room to \
                      give it: it reached the memory capacity of the machine, its own limit, or it ran out once more \
                      while it ran alone after SR5068. So the case needs more memory than \
                      the host gives it, and it fails. The message gives its peak. Lower the memory that the test \
                      uses, or run it on a host with more memory.",
    },
    Code {
        code: "SR5070",
        summary: "a seed that fixes no entropy",
        explanation: "`sr test --seed` serves the entropy of each test from its seed through the tracer. The \
                      tracer does not run on this host, so each test gets the entropy of the host, and the seed \
                      fixes none of it. Run the seeded test on a host with tracer support when you need repeatable entropy.",
    },
    Code {
        code: "SR5071",
        summary: "a child cannot start",
        explanation: "subrosa starts each child through a start helper. The helper leads the session of a child \
                      with no terminal, joins its memory group, records its process group with the guardian, gives \
                      the kernel the write rule of a build script of a dependency or of a compile, and executes the \
                      program. The message names the step that failed and its cause. The child exits with 127, and \
                      no program runs outside its session, its group, its rule, or the guardian. \
                      Check access to the executable and the resource named for the failed step. Correct the host error before starting the child again.",
    },
    Code {
        code: "SR5072",
        summary: "a test failed alone and passed after another test",
        explanation: "The case failed twice alone. It passed after the named case in one process. \
                      Subrosa used the same seed for the comparison. The failure still counts. \
                      Check for shared state or an intermittent failure. Make each test set up the state it needs. \
                      `sr fix` leaves the test configuration unchanged.",
    },
    Code {
        code: "SR5073",
        summary: "a final file changed through its link to the store",
        explanation: "When the volume cannot clone, a final file in `target/` is a hard link to its file in the \
                      store. The link of a test binary and of a library is read-only. A write through another link \
                      changes the file in the store. Each build checks the file before it uses the link again, and \
                      makes the file again when it changed. Here a process wrote the file after that check and before \
                      its placement, so the store drops the file, and the command stops. Run the command again.",
    },
    Code {
        code: "SR5074",
        summary: "sr cannot be updated in place",
        explanation: "A busy directory or a file error can stop installation. \
                      An ambiguous legacy installation lists each candidate and its digest or read error. \
                      Run a trusted copy of `sr` with `self update <version>` to select a signed release. \
                      On Windows, close programs that still use the previous executable. Check write access \
                      before you retry.",
    },
    Code {
        code: "SR5075",
        summary: "no previous version of sr",
        explanation: "`sr self rollback` swaps `sr` and `sr-previous` in the directory of the running `sr`. That \
                      directory holds no `sr-previous`: no `sr self update` replaced a version there. Install \
                      the version that you want with the installer of its release.",
    },
    Code {
        code: "SR5076",
        summary: "a reused pass that a fresh run did not repeat",
        explanation: "`sr test --verify-reuse` runs each test whose recorded pass would stand for its run. The \
                      fresh run takes the seed of that pass and no result from the store. Here the fresh run failed, \
                      so the test ran once more. When that run passed, the test is flaky. Otherwise the test reads an \
                      input that subrosa does not observe, and its pass was reused in error. The message names the \
                      record, the outcome of each run, and each input that both traces observed with another value. \
                      A record of a pass keeps no output. So the output of both fresh runs stays in `verify-reuse/` \
                      in the profile directory of `target/`, and the message names each file. The record grants no \
                      later reuse, and the fresh outcome is the result of the test. Make a flaky test give one \
                      outcome for one set of inputs. For another difference, run `sr report SR5076` and attach both outputs.",
    },
    Code {
        code: "SR5077",
        summary: "a test failed",
        explanation: "A case of a run of `sr test` or `sr bench` failed, or a run failed with no failed case. The \
                      output of the run is above. When the output names where the thread of the case panicked last, in \
                      a file below the root, the diagnostic shows that line. The output names the thread of a panic \
                      and no process. So a crate with `harness = false` shows the last panic of its run, and a test \
                      that runs its own binary again shows the last panic of its name. Each can be the panic of a \
                      process that the test started. The help gives the command that runs the \
                      case again: its package, the options that build its binary, its whole name, its seed when it ran \
                      with one, and the words after `--`. Run the command in the help line to reproduce that case with the same arguments and seed. \
                      Each process of a test has a temporary directory of its own. The diagnostic names the directory when \
                      the failed test left a file there. Delete it when you have read it.",
    },
    Code {
        code: "SR5078",
        summary: "no write rule on this host",
        explanation: "A build script of a dependency runs the code of others. So does a compile or a rustdoc that \
                      loads a proc macro. \
                      On a host that can, the kernel lets that code write only below its own directories. On Linux, \
                      the rule needs Landlock of ABI 2 or later: a kernel from 5.19, with Landlock among its \
                      security modules, and a sandbox that permits the system calls of Landlock. This host has none, \
                      so that code can write each path that the user can. The build is correct. The warning comes \
                      one time in a command that runs such code. \
                      Use a host with the required write protection for builds that need it.",
    },
    Code {
        code: "SR5080",
        summary: "a team build stays local or fails",
        explanation: "Subrosa reports why a unit stays local or a team exchange fails. A producer needs a locked compiler \
                      and an enforced read policy. It shares only a Rust library with no macro, no `rustflags` and no \
                      build script, and gives the number of units that it leaves out for each reason. \
                      A consumer verifies the signer, namespace, action key, and each output. \
                      A bad signature or digest fails the build. An unavailable store causes a local compile unless \
                      `remote-required` is true. Check the endpoint and verifier in `remote`.",
    },
    Code {
        code: "SR5081",
        summary: "stored tool executable failed verification",
        explanation: "The executable differs from the digest recorded when its build completed. Subrosa stops before launch or installation. Restore the store from a trusted copy or rebuild the tool in a fresh store.",
    },
    Code {
        code: "SR5082",
        summary: "test reuse report unavailable",
        explanation: "Subrosa could not save or read the last test selection. Check the store, available space and write access. A report can hold up to 64 MiB. Run `sr test` again with the same store. A missing report grants no reuse.",
    },
    Code {
        code: "SR5083",
        summary: "test selector has no unique match",
        explanation: "`sr why reuse` needs one matching case when you supply a selector. List recorded cases with `sr why reuse`. Combine `package:`, `crate:`, `kind:` and `test:` terms to identify one case.",
    },
    Code {
        code: "SR5084",
        summary: "a reused result that a second run did not repeat",
        explanation: "`--verify-reuse` of `sr build`, `sr check` and `sr test --no-run` runs each reused compile and \
                      build script again beside its saved result. The second run failed, or it gave other files, \
                      inputs, diagnostics or directives. So a build script, a proc macro or a tool gives more than \
                      one result for equal inputs, or it reads an input that subrosa does not observe. The notes \
                      name each difference and both directories. The saved result stays, and the command fails. Give \
                      the tool a fixed order, time and seed. Declare each file and variable that a build script \
                      reads.",
    },
    Code {
        code: "SR5085",
        summary: "no runner for the tests of a target",
        explanation: "`--target` or the lock domain of a package names the target of its tests. `sr test` starts each \
                      one through the `runner` of `[target.<triple>]`, or on this host itself when the project names no \
                      runner. This host did not start them. It cannot run a program of that target, or it lacks the \
                      runner. The note gives the error of the host. None of these tests ran, so none passed. `sr test` \
                      also bundles them into a file of the output directory. Name or install a runner, or run the \
                      bundle with `sr test --run-bundle` on a host of the target or a host with the runner. The \
                      checkout must be the same. A bundle holds no doctest and no case of a `ui` crate, so run those \
                      on a host that builds and runs them.",
    },
    Code {
        code: "SR5086",
        summary: "a build got no credential of the shell",
        explanation: "The code of a build gets each variable of the shell that it asks for by name. A name with a word \
                      such as `TOKEN`, `SECRET` or `PASSWORD` is a credential. The code of a dependency gets none, so a \
                      package that you did not write cannot take one. A procedural macro gets none in any package, \
                      because no trace shows which macro asked. The build script and `env!` of a member get it. A macro \
                      can read it too in a crate whose own `env!` names it. The message names the package and the \
                      variable in each build, and never the value. When the build needs the value, pass \
                      `--set 'env.NAME=\"<value>\"'` for one run. An entry of the root `[env]` gives it to each run, \
                      but Git tracks that file, so write no secret there. No code of a build gets a token of a \
                      registry.",
    },
    Code {
        code: "SR5087",
        summary: "a build script passed after a refused write",
        explanation: "The build script of a dependency writes only its package, `OUT_DIR`, its temporary directory, and a \
                      home of its own. A script can try to write below the home of the user, or below another directory \
                      that a variable such as `XDG_CACHE_HOME` names. subrosa then runs it again, and that variable \
                      names a directory of its output. The kernel refuses each other write. This script ignored the \
                      error and passed, so a later step can miss the file that the message names. When a compile or a \
                      link misses it, give the script another path through a variable that it reads, in the root \
                      `[env]`. Report the write to the author of the package.",
    },
    Code {
        code: "SR6001",
        summary: "a registry serves no publish time",
        explanation: "`[policy] min-publish-age` holds back each version that is newer than its span. \
                      A registry that serves no publish time cannot show that a version is old, so a fresh \
                      resolve fails. Exempt the registry with an entry of `[policy.allow] publish-age`, or set \
                      `min-publish-age = \"0\"`.",
    },
    Code {
        code: "SR6002",
        summary: "a locked version is yanked",
        explanation: "The registry yanked a version that the lock holds. The version stays, so the build does not \
                      change. A resolve with no lock never selects it. Run `sr update <package>` to select another version.",
    },
    Code {
        code: "SR6003",
        summary: "an allowlist entry expired",
        explanation: "An entry of `[policy.allow]` has an `expires` date in the past, so it applies to nothing. \
                      Remove it, or move its date.",
    },
    Code {
        code: "SR6004",
        summary: "a duplicate package",
        explanation: "The solution holds two or more packages of one name, and the duplicate policy allows them. \
                      The packages differ in their bucket, their source, or both. `deny-public` warns on a \
                      duplicate behind no public edge, and `warn` on each one. The message names the version and \
                      the source of each package, and each manifest that writes a requirement on the name. Move \
                      each requirement to one bucket and one source, or allow the duplicate with an entry of \
                      `[policy.allow] duplicates` that names its buckets and a reason.",
    },
    Code {
        code: "SR6005",
        summary: "an allowlist entry no longer matches",
        explanation: "An entry of `[policy.allow] duplicates` names a bucket of its package that the solution of no \
                      lock domain holds, so the duplicate that it allows is gone. The list only gets shorter: \
                      remove the entry, or each bucket that no solution holds. An entry with the reason \
                      `imported`, which `sr import` wrote, warns: the resolve goes on.",
    },
    Code {
        code: "SR6006",
        summary: "metadata not available",
        explanation: "A resolve needs the versions of a package that this machine cannot read: a registry other \
                      than `crates-io`, a git source with no store, `crates-io` with an empty `index` key, or an index with no \
                      `config.json` of a sparse index, as an index that a registry serves only over git. \
                      Or a new toolchain channel needs its channel manifest, and no `dist` key names a dist \
                      that holds it with its `.sha256` file. This is never a conflict of versions. Set the `index` key to \
                      the URL of a sparse index or to a directory in its layout, and the `dist` key to a \
                      directory in the layout of static.rust-lang.org/dist.",
    },
    Code {
        code: "SR6007",
        summary: "a lock does not read",
        explanation: "A lock file is not valid TOML, has a format other than the one of this subrosa, or holds a key \
                      or value that the lock does not take. `sr import` reads a `Cargo.lock` too. \
                      The message names the place. subrosa writes nothing over the file. Fix the text there, or \
                      restore the file from version control, so each locked version stays. A resolve with no \
                      `subrosa.lock` chooses each version again, so versions can move.",
    },
    Code {
        code: "SR6008",
        summary: "a lock needs a change",
        explanation: "`--locked` forbids each change of a lock, and the inputs of the lock differ from the \
                      manifests. `sr audit` implies `--locked`, so that no dependency escapes its checks. \
                      `sr ci --plan` and `sr ci --partition` imply it too, so that \
                      each shard runs the lock of its plan. The message names each input that changed. Run the \
                      command without `--locked`, or run `sr lock`, and commit the lock. In a trial, `--locked` \
                      forbids each change of `Cargo.lock`, as Cargo does. The trial completes its own lock, also with \
                      a toolchain record, and the message names each record that a change adds or moves. Update \
                      `Cargo.lock` with Cargo. A trial with no `Cargo.lock` fails under `--locked`, as Cargo does: \
                      commit a `Cargo.lock`.",
    },
    Code {
        code: "SR6009",
        summary: "a lock cannot be written",
        explanation: "subrosa resolved a domain but could not write its lock: the directory cannot be written, or \
                      another process changed the lock while subrosa resolved it. Run the command \
                      again.",
    },
    Code {
        code: "SR6010",
        summary: "no solution",
        explanation: "No set of versions meets each requirement of the domain together with its policy. \
                      The validator checked the proof, and each note states one step of it. \
                      Each help line is a fix that a solve proved: one edit of a requirement or of the policy. \
                      Or `sr update --precise` names a version that no requirement takes, or a revision that no \
                      git source of the package takes: a `rev` of a full revision keeps its revision. \
                      Apply a suggested requirement change that meets your policy, or select a revision that the source accepts.",
    },
    Code {
        code: "SR6011",
        summary: "a checksum of a lock differs",
        explanation: "A resolve keeps a version of the lock, and the lock holds another checksum for it than the \
                      index. So one of them does not describe the archive: the registry \
                      changed a published archive, or the lock was edited. `sr import` writes the checksums of \
                      `Cargo.lock` into `subrosa.lock`, so they are checked too. Check the registry of the project, \
                      then remove the record of the package from the lock.",
    },
    Code {
        code: "SR6012",
        summary: "no lock holds the package",
        explanation: "`sr update` names a package whose versions move, and no lock of the project holds a record \
                      of it. Name a package of a lock, or run `sr update` with no name to \
                      move each package.",
    },
    Code {
        code: "SR6013",
        summary: "a `[patch]` entry matches nothing",
        explanation: "No dependency in the covered domains selected this replacement. \
                      Check the package name, registry, domain, and version requirement. \
                      A direct path or Git dependency of a member does not use a registry patch. \
                      A matching workspace member can provide the package. Remove an unused entry.",
    },
    Code {
        code: "SR6014",
        summary: "the `rust-version` promise does not hold",
        explanation: "The named solution `msrv` of a lock proves that the users of each member build it with its \
                      `rust-version`: it resolves the requirements outside the test tables with each version \
                      within that rustc. No such versions exist. The `default` solution, which \
                      development builds, stays usable. The notes give the proof, and each help line is a fix \
                      that a solve proved. `sr check --msrv` fails a context with this error when \
                      the lock holds no such solution, and when the lock binds no requirement of a \
                      member that the context reaches. `sr update` solves each bound again. \
                      Select dependency versions compatible with the promised compiler. Run `sr update` and `sr check --msrv` to verify the result.",
    },
    Code {
        code: "SR6015",
        summary: "a resolve needs versions that subrosa cannot read",
        explanation: "The proof that no solution exists rests on versions that hold what subrosa cannot state, such \
                      as an artifact dependency. This is a limit of subrosa, not of the requirements. \
                      Each note names a version and what it holds. Require another version, or run `sr report SR6015`.",
    },
    Code {
        code: "SR6016",
        summary: "a lock whose records do not solve together",
        explanation: "git can merge two locks cleanly into records that no resolve chose together, while the \
                      inputs of the lock still equal the manifests. Each store checks each \
                      lock once, by its bytes: a resolve with its versions first must give it back. This one does \
                      not, and `--locked` forbids the change. A note names an edge of a record that the \
                      version of its target in the lock does not meet. Another note names two records of one name \
                      that the duplicate policy forbids. Run `sr lock` and commit the lock.",
    },
    Code {
        code: "SR6017",
        summary: "checksum differs from the log",
        explanation: "The checksum log of a registry records the checksum of each version once. The \
                      index gives another checksum for this version than the log, and a proof shows that the log \
                      holds its entry. So the index, a CDN, or a mirror serves other bytes than the registry \
                      published. The notes name both sources. subrosa uses neither version: report it to the registry.",
    },
    Code {
        code: "SR6018",
        summary: "a locked version left the index",
        explanation: "A resolve keeps the versions of the lock, and the index of the registry no longer lists this \
                      one. A yanked version stays in the index, so the registry removed it, as a registry removes \
                      malware or a publish by mistake. subrosa moves a locked version only when you ask. Check why the \
                      registry removed it. Then run `sr update <package>`, which locks another version.",
    },
    Code {
        code: "SR6019",
        summary: "the advisory snapshot is unavailable",
        explanation: "Run `sr audit --refresh` to refresh RustSec in the store. For a pinned archive, restore the exact bytes or review the pin and its expiry. For a signed set, check `advisory-trust`, `advisory-dir`, the sequence and the expiry.",
    },
    Code {
        code: "SR6020",
        summary: "a package violates supply-chain policy",
        explanation: "A required context includes a package that the project policy rejects. Apply the correction for the named rule, then run `sr ci --locked` again. Each exception needs a reason and an expiry date.",
    },
    Code {
        code: "SR6021",
        summary: "incomplete binary evidence",
        explanation: "Supply a binary with one cargo-auditable inventory. The audit checks crates.io entries only. Verify the signed artifact separately. An inventory cannot prove which objects the linker included.",
    },
    Code {
        code: "SR6022",
        summary: "cannot sign or verify a package review",
        explanation: "Set `review-trust` and `review-dir` outside the checkout. Check the auditor key, archive checksum, criteria and expiry. Keep the signing seed in the review job.",
    },
    Code {
        code: "SR6023",
        summary: "cannot apply the Cargo Vet policy",
        explanation: "Check the config, audits and locked imports in `supply-chain/`. Resolve each conflict with the source of the review before using the package.",
    },
    Code {
        code: "SR7001",
        summary: "no trusted roots",
        explanation: "subrosa checks the certificate of each origin against the roots of the host: Security.framework \
                      on macOS, the store of Windows, and on Linux the files that `SSL_CERT_FILE` and \
                      `SSL_CERT_DIR` name, else the bundle of the distribution. The host has none of them, or the \
                      PEM bundle of the key `tls-roots` cannot be read. subrosa ships no roots. Install the root \
                      certificates of the host, as the package `ca-certificates`, or name a PEM bundle in \
                      `tls-roots`.",
    },
    Code {
        code: "SR7002",
        summary: "no TLS 1.3",
        explanation: "subrosa connects only with TLS 1.3, and the origin offers TLS 1.2 or older. Each registry and \
                      mirror of the ecosystem offers TLS 1.3. Ask the owner of the origin to turn it on.",
    },
    Code {
        code: "SR7003",
        summary: "certificate refused",
        explanation: "The verifier of the host refused the certificate of the origin: it expired, it names \
                      another host, its signature is broken, or no root that the host trusts signs it. A proxy \
                      that inspects TLS needs its root in the store of the host, or in a PEM bundle that the key \
                      `tls-roots` names. \
                      Verify the origin hostname and certificate chain. Ask the origin operator to renew an expired certificate.",
    },
    Code {
        code: "SR7004",
        summary: "request failed",
        explanation: "A request of the network failed: subrosa found no address of the host, could not connect, the \
                      origin broke a rule of HTTP or sent less than 10 bytes each second for 30 s, or it answered \
                      with a status that subrosa does not take. A resolve that needs the response stops, and reports no \
                      conflict of versions. Check the network and the proxy settings, and run the command again.",
    },
    Code {
        code: "SR7005",
        summary: "credential not available",
        explanation: "A registry asks for a credential: its `config.json` holds `auth-required`, or it answers 401. \
                      subrosa takes the token from the variable of the registry (`CARGO_REGISTRY_TOKEN` for \
                      `crates-io`, else `CARGO_REGISTRIES_<NAME>_TOKEN`). Else it asks the credential provider that \
                      `registries.<name>.credential-provider` names, through the protocol of Cargo (version 1). None \
                      gave a token, or the registry refused it. `cargo:token` reads only the variable. subrosa reads \
                      no token in plain text, such as `credentials.toml`: a keychain provider of Cargo reads the \
                      token that `cargo login` keeps. \
                      Supply a valid token through the named registry variable or sign in with the configured credential provider.",
    },
    Code {
        code: "SR7006",
        summary: "checksum log check failed",
        explanation: "`registries.<name>.log` selects the checksum log and its verification key. \
                      Each package entering a lock needs a signed tree that proves its name, version, and checksum. \
                      subrosa rejects an invalid signature, an invalid inclusion proof, or an entry for another package. \
                      Two checkpoints for one registry key must share an append-only history, including during concurrent verification. \
                      The command preserves the lock when verification fails. \
                      Verify the configured registry and log key with their operator. Report a conflicting checkpoint before accepting a new lock.",
    },
    Code {
        code: "SR7007",
        summary: "not in the store, and offline",
        explanation: "subrosa runs offline, as `--offline` or the machine key `offline` says, so it sends no request, \
                      and the store does not hold what the command needs: the index file of a package, the \
                      source of a version, a component of a toolchain, a channel manifest, or a proof of a \
                      checksum log. The message names each one. Run the command once with the network, then run it \
                      offline. In a project with a `subrosa.toml`, `sr fetch` acquires the sources and the \
                      toolchains with no build.",
    },
    Code {
        code: "SR7008",
        summary: "registry with no API",
        explanation: "`sr publish` sends an archive to the web API of a registry, whose root the `api` of the \
                      `config.json` of its sparse index names. The index names no `api`, or it is a directory, \
                      which has no API. Publish to a registry that serves its index over HTTP with an `api`.",
    },
    Code {
        code: "SR7009",
        summary: "version with other bytes",
        explanation: "The index of the registry lists the version of the package with a checksum other than that of \
                      this archive, and the two archives do not hold the same files. A note tells when subrosa cannot \
                      compare them. The commit that an archive names is no difference. A version number holds one \
                      archive forever, so `sr publish` sends nothing. Raise the version of the package, then publish \
                      again.",
    },
    Code {
        code: "SR7010",
        summary: "publish refused",
        explanation: "The registry answered the publish with errors, which the notes give, or with a status that \
                      refuses it. The registry holds nothing new. Fix the cause that it names, then publish \
                      again.",
    },
    Code {
        code: "SR7011",
        summary: "outcome of a publish unknown",
        explanation: "The send of the archive ended with no answer that proves its outcome, such as a lost \
                      connection, a stall, or a status of 5xx or 429, and the index did not list the version \
                      within the machine key `publish-wait`. subrosa sends an archive once. Run `sr publish` again: it \
                      reads the index first, so it never publishes twice.",
    },
    Code {
        code: "SR7012",
        summary: "change not indexed in time",
        explanation: "A warning: the registry made the change, a publish or a yank, and its index did not show it \
                      within the machine key `publish-wait`. A registry can index late. A package that depends on \
                      a new version can fail to resolve until the index lists it. Raise `publish-wait` to wait \
                      longer.",
    },
    Code {
        code: "SR7013",
        summary: "warning of a registry",
        explanation: "A warning: the registry took the archive and warned about it, for example about a \
                      category or a badge that it does not know. Review the registry warning. Correct the named metadata for the next release.",
    },
    Code {
        code: "SR7014",
        summary: "no such version to yank",
        explanation: "`sr yank` yanks a version that the index of the registry lists, and the index lists no \
                      such version of the package. The command sends nothing. Check the name, the version, and \
                      the registry, which `--registry` names.",
    },
    Code {
        code: "SR7015",
        summary: "token of trusted publishing not revoked",
        explanation: "A warning: `sr publish` took a token of trusted publishing from the registry, and the \
                      revoke of it at the end of the command failed. The token holds until it ends, in at most 30 \
                      minutes, and it can publish only the packages of its trusted publisher. \
                      Ask the registry operator to revoke the token if it is still active. Check publication activity during its lifetime.",
    },
    Code {
        code: "SR7016",
        summary: "release refused",
        explanation: "The archive does not match its signed SHA-256 checksum or its producer, or it does not hold \
                      the requested version. subrosa verifies the receipt before extraction, and it replaces \
                      nothing. Run `sr self update` again, or give the version of a release, such as `0.1.0`.",
    },
    Code {
        code: "SR7017",
        summary: "no release to install",
        explanation: "This host has no release of subrosa, or the machine key `releases` is empty. Build `sr` \
                      from its source on such a host, or set `releases` to the URL or the directory of the \
                      releases.",
    },
    Code {
        code: "SR8001",
        summary: "git not found",
        explanation: "subrosa fetches a git source with the git of the machine: the first `git` on `PATH`, and on macOS \
                      the git of the developer directory that `xcode-select` selects. Install git 2.30 or newer, \
                      and put it on `PATH`.",
    },
    Code {
        code: "SR8002",
        summary: "git too old",
        explanation: "subrosa fetches a git source with the git of the machine, which must be 2.30 or newer: SHA-256 \
                      repositories came in 2.29.0, and 2.30.6 runs each command of subrosa. The message \
                      names the git that subrosa found and the oldest one that it runs. Install a newer git.",
    },
    Code {
        code: "SR8003",
        summary: "git URL not safe",
        explanation: "subrosa fetches a git source only through `https` and `ssh`, and `file` for a path that the user \
                      wrote. A plain `http` or `git` URL sends the source with no protection, so subrosa names its \
                      `https` form. A URL with a credential would put it in the lock and in each source ID, so \
                      give the credential to a credential helper of git. A manifest writes ssh as `ssh://`, not in \
                      the form `user@host:path`. \
                      Use the reported HTTPS URL or an SSH URL without an embedded secret.",
    },
    Code {
        code: "SR8004",
        summary: "git transport refused",
        explanation: "subrosa never runs a transport of git that can run a program or read the machine for a \
                      repository: `ext::`, `fd::`, each other `<transport>::` form, a scheme other than `https`, \
                      `ssh`, and `file`, a host or a user that starts with `-`, and a `file` URL or a path that a \
                      repository writes in its `.gitmodules`. subrosa checks each URL before git runs, and each git \
                      process allows only the protocols of its origin, also after a rewrite of `insteadOf`. \
                      Replace the refused origin, submodule URL, or Git URL rewrite with an allowed HTTPS or SSH URL.",
    },
    Code {
        code: "SR8005",
        summary: "git failed",
        explanation: "A git process of subrosa failed: it could not reach the origin, the origin refused its \
                      credentials, or it broke a rule of its output. The notes give the last lines of its \
                      standard error. git runs with no terminal, so a prompt fails at once: give git a \
                      credential helper for `https`, put the key in the ssh agent for `ssh` (`ssh-add`), and \
                      accept the key of a new ssh host once with `ssh <host>`. `sr export --check` gives it when \
                      git cannot list the index of the checkout, with the reason in the message.",
    },
    Code {
        code: "SR8006",
        summary: "git revision not found",
        explanation: "The origin has no branch, tag, or reference of the name, or no revision of the hex digits. A \
                      force push can remove a revision from each branch and tag: name another revision, or a \
                      branch or a tag.",
    },
    Code {
        code: "SR8007",
        summary: "package not in the git repository",
        explanation: "The tree of the revision of a git source holds no package of the name that a dependency \
                      names. subrosa reads each `Cargo.toml` of the tree as Cargo walks it: no directory whose name \
                      starts with `.`, no `target` beside a manifest, and no submodule. Select a package listed in the note, or pin a revision that contains the required package.",
    },
    Code {
        code: "SR8008",
        summary: "git tree refused",
        explanation: "The tree of a git source breaks a rule of the store: an entry with a name that is not one \
                      name on each host, a component that names `.git` on some host, a link outside the tree, or a \
                      `.gitmodules` that does not read as git reads it. subrosa publishes no tree of it. \
                      Fix the named entry in the source repository. Pin a revision with a portable path and links inside the tree.",
    },
    Code {
        code: "SR8201",
        summary: "the native formatter could not format a file",
        explanation: "The native formatter could not read or parse a file of `sr fmt`, or the text of `sr fmt --stdin`. \
                      The message names the file and shows the place of a syntax error. The file stays unchanged, and \
                      `sr fmt` still formats each other file. Fix the error, then run `sr fmt` again.",
    },
    Code {
        code: "SR8202",
        summary: "a formatter setting without a native equivalent",
        explanation: "The native formatter reads the settings of rustfmt 1.12.0 from `rustfmt.toml` or \
                      `.rustfmt.toml`. The message names a setting that it does not support, the values that it \
                      supports, and the way to give up that setting. To keep the setting, select rustfmt with \
                      `[format] engine = \"rustfmt\"` in the root `subrosa.toml`. `sr import` writes this key for a \
                      Cargo project with such a setting.",
    },
    Code {
        code: "SR8203",
        summary: "formatter settings without an effect",
        explanation: "The native formatter ignores some keys of `rustfmt.toml` or `.rustfmt.toml`. The notes name each \
                      key and the reason: rustfmt 1.12.0 has no such option, only a nightly toolchain reads it, or it \
                      selects a report that the formatter does not have, such as `error_on_line_overflow`. Correct or \
                      remove an unknown key. A nightly key has an effect with a nightly \
                      `[toolchain] channel` and `[format] engine = \"rustfmt\"` in the root `subrosa.toml`. Remove it \
                      unless you also run rustfmt with a nightly toolchain. A nightly key that has an effect with each \
                      toolchain, such as `imports_granularity` or `ignore`, gets no warning.",
    },
    Code {
        code: "SR9001",
        summary: "internal error",
        explanation: "subrosa reached a state its own checks rule out. This is a bug in subrosa, not a problem with \
                      your input or project. Run `sr report SR9001` and open its link to report it.",
    },
    Code {
        code: "SR9002",
        summary: "query cycle",
        explanation: "An engine query reads itself, directly or through others, so it can never be computed. \
                      This is a bug in subrosa. Run `sr report SR9002` and open its link to report it.",
    },
    Code {
        code: "SR9003",
        summary: "an edit does not read back",
        explanation: "subrosa edits a manifest in place and reads the result again. The result must parse, and hold \
                      each entry of the manifest but the edited one, as it was. This is a bug in subrosa, and the \
                      command writes nothing. Run `sr report SR9003` and open its link to report it.",
    },
    Code {
        code: "SR9004",
        summary: "a row has no correct layout",
        explanation: "The native formatter reads each new layout again and compares it with the source. The layout of \
                      the row that the message shows would change the program, the input of a macro or a comment, or \
                      it would change again in each format. This is a bug in subrosa. An item with very deep nesting \
                      also gets this code, because the formatter limits its work for each item. As a warning, the item \
                      of the row keeps its text, and the rest of the file gets its layout. Put `#[rustfmt::skip]` on \
                      the item to stop the warning. As an error, the complete file keeps its text. \
                      Run `sr report SR9004` and open its link to report it.",
    },
];

/// The private toolchain commands explain their own codes. The release reference lists only shipped codes.
pub(in crate::cli) const TOOLCHAIN_CODES: &[Code] = &[
    Code {
        code: "SR8301",
        summary: "the editor could not complete a syntax request",
        explanation: "Check the file, version and project settings. Open the current bytes again after a synchronization error.",
    },
    Code {
        code: "SR8302",
        summary: "the editor has no compiler fact for the request",
        explanation: "Save the file and wait for its check. Facts need rustc 1.100 or later. The first save or `sr query \
                      code` for a toolchain builds its fact collector one time, and a second check then gives the facts. \
                      The build downloads rustc-dev when the toolchain has none. A check with an error keeps the facts \
                      that type checking gives. After an unsaved edit, hover and go to definition also read the open \
                      text. Other requests for a name that the edit adds or can change get facts after its save.",
    },
    Code {
        code: "SR8101",
        summary: "lint policy needs attention",
        explanation: "Use supported definitions in subrosa.rules. Check unknown names and levels. \
                      For a renamed lint, use the new name. For a removed lint, delete its setting.",
    },
    Code {
        code: "SR8102",
        summary: "incomplete native lint check",
        explanation: "Check the source path, syntax and expectations. Resolve the reported error before using this result.",
    },
    Code {
        code: "SR8103",
        summary: "native lint finding",
        explanation: "The source matches a native rule. Read its message and level in the report.",
    },
    Code {
        code: "SR8104",
        summary: "native lint example mismatch",
        explanation: "Name an enabled rule. Give its exact byte ranges in source order. Omit all ranges for a negative example.",
    },
];
