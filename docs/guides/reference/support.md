# Support and limits

This page tells what Subrosa supports, and what does not work yet.

## Versions

Subrosa is experimental in 0.x. Each command, key, and code of the surface is experimental, so a release can change
it.

A legacy form is a form of Cargo that Subrosa takes for 12 months. The first release 12 months after the release that
adds a legacy form removes it. Each legacy form of v0.1 comes with 0.1.0. [Manifest keys](manifest-keys.md#legacy-forms)
lists them.

The root key `subrosa-version` names the oldest release of Subrosa that reads a project. An older release stops with
SR1024.

## Hosts

Each release has one archive for each of these hosts. The archive holds `sr`, the license, and the file `RELEASE`,
which states the version and the revision.

| Host | Target | Archive |
| --- | --- | --- |
| Apple Silicon macOS | `aarch64-apple-darwin` | `subrosa-aarch64-apple-darwin.tar.gz` |
| Linux on x86_64 with glibc 2.17 or later | `x86_64-unknown-linux-gnu` | `subrosa-x86_64-unknown-linux-gnu.tar.gz` |
| Linux on AArch64 with glibc 2.17 or later | `aarch64-unknown-linux-gnu` | `subrosa-aarch64-unknown-linux-gnu.tar.gz` |
| Linux on x86_64 with musl | `x86_64-unknown-linux-musl` | `subrosa-x86_64-unknown-linux-musl.tar.gz` |
| Linux on AArch64 with musl | `aarch64-unknown-linux-musl` | `subrosa-aarch64-unknown-linux-musl.tar.gz` |
| Windows on x86_64 | `x86_64-pc-windows-msvc` | `subrosa-x86_64-pc-windows-msvc.zip` |

The installer selects the GNU archive on supported glibc systems. It selects the static musl archive on Alpine.
Both static archives run without a system C library.
In an x86_64 allocation test, four threads copied 52.7 MB of lockfile text in 53 ms with glibc and 1,396 ms with musl.

Both GNU archives run with the glibc 2.17 loader. The newest required symbol is `GLIBC_2.16` on x86_64 and `GLIBC_2.17` on AArch64.

On Linux, `sr` selects the tracer for the toolchain host. It supports dynamic glibc and musl processes of the release architecture.
An outer build cannot trace a static executable. A toolchain for an unsupported host reports SR5014.

The kernel keeps the writes of the code of a dependency below its own directories. That code is a build script of a
dependency, or a proc macro in a compile. macOS keeps the rule. Windows keeps the rule for the store. Linux keeps it
with Landlock of ABI 2 or later: a kernel from 5.19, with Landlock among its security modules. A container also needs
a seccomp profile that permits the system calls of Landlock. On a host with no rule, each command that runs such code
gives SR5078 one time. On a kernel with Landlock, `cat /sys/kernel/security/lsm` lists `landlock`.

## Toolchains

Each build uses stock rustc with the flags of its toolchain channel. Subrosa sets no `RUSTC_BOOTSTRAP`, gives no `-Z`
flag to a stable toolchain, and uses no compiler fork.

With Rust 1.90 and later, native `x86_64-unknown-linux-gnu` doctests use the system linker when test reuse is enabled.
With `[test] reuse = false`, rustc uses its default linker.
The bundled linker reads system entropy, which prevents reuse of a passing doctest.
A configured target linker takes precedence.

Subrosa keeps the compiler output as rustc wrote it, with one change. On rustc 1.88 and later, it sets the random part
of each incremental object name to a fixed value, so equal inputs give equal bytes. One compile keeps a random name: an
incremental Linux compile with debug information names each split debug file by the random string of its session. So
a developer build gives other bytes in each new store. A build for CI takes no incremental slot, so it gives equal
bytes.

## Final files in `target/`

On a developer build, `sr build`, `sr run`, and `sr test` can create the workspace `target/` before planning.
A failed command can leave the directory empty.

`sr build` and `sr run` place each binary, example, `cdylib`, and `staticlib` in `target/<profile>/`. They also place
each proc macro, and each library that declares its output types (`rlib`, `dylib`). `sr test` places each test binary
in `target/<profile>/deps/`, where a test finds the binaries of its package. When the store is on the same volume, the
file takes no new blocks:

- On a volume that clones (APFS, btrfs, XFS), the file is a clone, which you can change.
- On another volume (ext4, NTFS), the file is a hard link to its file in the store, as under Cargo. Subrosa reads a
  test binary, a library, and a proc macro again, so the link of each one is read-only. The link of each other file is
  writable.

One worktree holds the writable link of a file. Another worktree that builds the same file takes a copy, so your change
in one worktree reaches no other worktree. A write through a link changes the file in the store, so the next build
makes that file again. A file that you remove or replace takes its link again, and no compiler runs. Copy a test
binary, a library, or a proc macro out of `target/` to change it.

On Rust 1.101 and later, a private library keeps its full compiler metadata in one `.rmeta` file.
Subrosa gives rustc and rustdoc both files when they need to link code.
By default, a workspace library with declared output types keeps its metadata in the public archive or dynamic library.

A writable incremental compiler cache keeps a separate file for each work product that a build also publishes.
Editing the cache cannot change that sealed output.

## Linkers and debug files

The `linker` key of a `[target]` entry selects the linker of rustc and doctests ([Manifest keys](manifest-keys.md#targetplatform)).
An exact target comes before a matching `cfg` condition, and only one matching condition can set it. A `-Clinker` in
`rustflags` overrides it for rustc, and doctests keep it. Build scripts receive it in `RUSTC_LINKER`. On GNU Linux,
Subrosa adds its default LLD arguments only when the profile and the target give no link options. On macOS and MSVC,
`-Clinker-flavor` lets rustc select the program for that interface.

On Windows, .NET Framework build tools compile their managed assemblies as they run.
This lets Windows replace the native images of MSBuild and its dependencies during a build. MSBuild startup can take longer.
To use installed native images, set `COMPlus_ZapDisable = "0"` in the root `[env]`.

On macOS, a build script's default C and C++ compilers search `/usr/local/include` with the implicit SDK.
An explicit SDK or `-nostdinc` changes the search order as it does under Cargo. The compiler preserves `CPATH`.

When an Apple or an ELF build packs its debug information, keep the `.dSYM` directory or the `.dwp` file beside the
executable, so that the debugger finds the source lines. A later build restores each missing member of a `.dSYM`.

## Paths of the store in a build

A build for CI names each source file of a dependency with no path of the store. So it gives the same bytes in each
store, on one host with one toolchain, with the exceptions below.

- rustc names each source file of a dependency `<name>-<version>/<path>`, as Cargo `trim-paths` does. A panic in a
  dependency reads `serde-1.0.219/src/de.rs:10:5`.
- A build for CI keeps its debug information in the binary on Linux, and in a `.dSYM` directory beside the binary on
  macOS. A developer build keeps it beside its objects in the store.
  Each host or target compile uses its profile's `split-debuginfo` layout when its rustc lists that layout.
- On macOS, the `LC_UUID` and the code signature of a binary differ in each store. ld64 derives them from the debug map
  of the link, which names each object in the store, before rustc strips that map. The relocation map of the `.dSYM`
  names the binary in the store.
- A path that a dependency reads from a variable, such as `env!("CARGO_MANIFEST_DIR")`, is a path of the store. A file
  of a git dependency outside the directory of its package keeps the path of the store too.
- A C or C++ compile of a build script takes the same rule through `cc` 1.4.3 and later. An older `cc` keeps the path
  of the store.

A debugger finds the sources of a dependency in `<store>/src-v1/<name>-<version>-<hash>/`. `sr store stats` shows the
path of the store. For each dependency that you step into, map its name to that directory:

| Debugger | Command |
| --- | --- |
| gdb | `set substitute-path serde-1.0.219 <store>/src-v1/serde-1.0.219-<hash>` |
| lldb | `settings set target.source-map serde-1.0.219 <store>/src-v1/serde-1.0.219-<hash>` |

## Limits of v0.1

| Limit | Code | Page |
| --- | --- | --- |
| A C or C++ compile of a build script with `cc` before 1.4.3 keeps the path of the store, so a build for CI gives other bytes in each store. | | [Paths of the store](#paths-of-the-store-in-a-build) |
| A path of a dependency from a variable, such as `env!("CARGO_MANIFEST_DIR")`, and a file of a git dependency outside its package keep the path of the store, so a build for CI gives other bytes in each store. | | [Paths of the store](#paths-of-the-store-in-a-build) |
| `sr preinstantiate` supports only private consumers with direct, unconditional Rust library dependencies. | SR1022 | [Shorten async rebuilds](../async-builds.md) |
| The first edit of a unit in a new worktree can take more time than with Cargo. | | [Parallel work](../parallel-work.md#limits) |
| The build script of a workspace package runs once in each worktree. | | [Parallel work](../parallel-work.md#limits) |
| A workspace package whose proc macro can take the path of its worktree compiles once in each worktree. | | [Parallel work](../parallel-work.md#limits) |
| A change of one environment variable runs each test case again. A process can read each variable with no lookup by name. | | |
| The replay of a fuzz crate runs in each `sr test`, because libFuzzer reads the time of day in the target. | | |
| A build script or proc macro can read native file metadata. Subrosa runs the action again when it cannot validate the reply. Windows examples include compressed file size and ANSI file attributes. Use `sr why rebuild <crate>` to see the reason. | | |
| A successful compile and a reused result show no line that rustc wrote outside its JSON. | | |
| A change of the dependency closure makes `sr doc` document each dependency again. Cargo documents only the changed crates and their dependents. | | |
| Nightly rustdoc with per-crate index metadata keeps unchanged crate pages after an edit. It updates shared indexes when a fragment changes. Overlapping crate directories or missing fragments require a fresh tree. | | |
| Nightly rustdoc versions with per-crate index metadata produce repeatable parallel indexes. Stable Rust 1.100 also produces repeatable indexes. Other versions use their native index writer. After an upgrade, `sr doc --no-deps` preserves a previous dependency index. A full `sr doc` builds a new index. | | |
| A toolchain of a host that the tracer does not serve fails each traced action. | SR5014 | [Hosts](#hosts) |
| A Linux host with no Landlock of ABI 2 keeps no write rule. A build script of a dependency and a proc macro can then write each path that the user can. | SR5078 | [Hosts](#hosts) |
| Import identifies Cargo update entries that the scheduled native job can replace. | SR3011 | [Other tools](tools.md) |
| The private copy of `sr import --check` holds at most 1048576 files and 4 GiB outside the workspace: the levels of its checkout above it, and the directories that path dependencies name. | SR3016 | [Migrate from Cargo](../migrate.md#preview-the-changes) |
| A build script in the preview of `sr import --check` that writes by an absolute path outside its package still writes there. The copy holds each path package, but not such a path. | | [Migrate from Cargo](../migrate.md#preview-the-changes) |
| In a linked worktree, the private copy of `sr import --check` shares the objects and the refs of the main repository. A git command of build-time code that writes an object or a ref writes that repository. | | [Migrate from Cargo](../migrate.md#preview-the-changes) |
| After a change of `subrosa.lock`, the packages that only Cargo locks can be stale in the export. Cargo then refuses `--locked` until one run of Cargo completes `Cargo.lock`, which `sr export` keeps. | | [Return to Cargo](../export.md#limits) |
| SQLx needs the preparation of its database. | | [Other tools](tools.md) |
| The supply-chain check needs a verified RustSec snapshot. Restore access to its HTTPS source or configure a local archive and its SHA-256. | SR6019 | [Dependency policy](../ci.md#check-dependency-policy) |
| Release 0.1.0 shares native release libraries on macOS Arm64. Source builds also support GNU/Linux x64 and Arm64 and Windows x64 with MSVC. Linux producers need Landlock ABI 3 or later. Custom backends stay local. | SR5080 | [Team store](../ci.md#share-a-protected-branchs-builds) |
| A linked package violates the root policy. Review the package, rule, and fix in the diagnostic. | SR6020 | [Dependency policy](../ci.md#check-dependency-policy) |
| `sr test --since` runs ordinary Rust tests when runtime input coverage is incomplete. It can omit a verified, unchanged compile-fail case on supported hosts. | | [Affected tests](../ci.md#affected-work) |
| A Cargo workspace supports unsharded `sr ci`. Import the workspace to create a CI shard plan. | SR1010 | [Cargo CI trial](../ci.md#try-ci-on-a-cargo-workspace) |
| A shard of `sr ci` holds each test binary whole. A partition of the tests of one binary, as `hash:k/n` of nextest gives, waits for v0.2. | | [CI](../ci.md#shards) |
| A test that passes only in one process with the other tests of its binary needs a `[test.groups]` group with `process = "shared"`. Only a full run names the group to add. `sr fix` then writes it into the root `subrosa.toml`. | SR5072 | [Manifest keys](manifest-keys.md#testgroupsname) |
| SR5077 shows the last panic that the output of a failed test names for its thread. The output names no process. So the line can be that of a process that the test started: for a crate with `harness = false`, and for a test that runs its own binary again. | SR5077 | [CI](../ci.md#github-actions) |
| A doctest, a test with a custom harness, and `sr bench` keep one process and one private temporary directory for each run. | | |
| `sr test --no-run` leaves the test binaries in the store. Cargo prints the path of each one in `target/<profile>/deps/`. | | |
| The `runner` of a `[target]` entry must name its program by its path. A runner by its name waits for a later release. | | [Manifest keys](manifest-keys.md#targetplatform) |
| `--target` takes only the name of a built-in target. Subrosa reads no target specification file. | SR0004 | |
| A test is not reused when it uses a socket that the trace cannot keep inside its run: an unconnected datagram socket, a Unix datagram socket, a send to an address, or a connect that the tracer does not see. A socket call through the libc `syscall()` is a gap. | | |
| A system call instruction in the code of a test, such as one in inline assembly, passes each hook of the tracer, so the trace records no gap. A test that reaches an input in this way can be reused after that input changes. `sr test --verify-reuse` runs each reused pass again and names each difference. | SR5076 | [CI](../ci.md#verify-reuse-on-a-schedule) |
| A test whose pass depends only on the times that a nested `sr` prints can be reused while its inputs do not change. | | |
| `--seed` does not repeat each run of a static Go program, because Go draws random values for each thread. | | |
| A request with a sanitizer, in a project with no nightly build toolchain, also installs and probes the build toolchain. With declared `targets`, the lock keeps no record of a dependency under `cfg(sanitize)`. On `x86_64-pc-windows-msvc`, no host run confirms the ASan runtime. The `memory` and `thread` sanitizers, and an instrumented standard library, wait for a later release. | | |
| No run proves a Cargo `[profile.fuzz]` beside a package of cargo-fuzz, or a real `cargo fuzz build`. | | |
| A compile-fail test that builds its patterns at run time stays a trybuild test, and its Cargo reads the Cargo home of the user. A macro that reads a path from its working directory reads it from the root. | | |
