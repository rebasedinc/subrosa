# Build inputs and results

Shared rules for `build`, `check`, `run`, `test`, `doc` and `bench`.

## Request

Use `sr --format json COMMAND --locked` in a trusted project. Match `sr --version` to the reference.
Record the revision, edits, directory, command, selected packages, features, toolchain, target and profile.

| Option | Scope |
| --- | --- |
| `-p NAME` or `--package NAME` | Repeat to select packages. Default is the current member or workspace defaults. |
| `--workspace` | Select all members and ignore `-p`. Unavailable for `run`. |
| `--target TRIPLE` | Use the project default or host if omitted. Linux GNU x64 and ARM64 accept suffixes from `.2.17` through `.2.44`. Keep the full target in the output path. |
| `--profile NAME` | Default is `dev` for build, check, run and doc, `test` for test and `bench` for bench. The `profile` of `[target.TRIPLE]` replaces it for each crate of that target, and that of `[domains.NAME]` for each crate of the domain. |
| `-r` or `--release` | Select `release`. Combining with `--profile` gives `SR0005`. |
| `-F LIST` or `--features LIST` | Repeat or use commas to add root features. `--all-features` enables all. `--no-default-features` disables root defaults. |
| `--isolated` | Limit third-party features to this request. |
| `--fail-fast` | Stop starting actions after a failure. Inspect unfinished work. |

Where available, repeat `--kind` with `lib`, `bin`, `test`, `bench`, `example`, `cdylib`, `staticlib` or `fuzz`.
`--sanitize` accepts `address` or `leak` on nightly for build, check, run, test and bench. No crate of a custom toolchain takes it.

`--locked` prevents lock changes but can still require downloads. `--offline` requires local inputs.

An unlocked build can select other compatible versions if the active units form a cycle in one domain.
The resolver first tries releases that remove a dependency from that cycle. The planner checks each new selection.
It checks the plan before it writes the project lock. Inactive dependencies alone do not cause a change.
A preview with `--plan` writes no lock. With `--locked`, expect `SR4002` and the cycle path.
If no compatible selection works, remove an edge on that path or change the feature request.

Native commands can write under `target/` and use the machine store.
Without `subrosa.toml`, build, check, run, test and doc can use a [Cargo trial](cargo-trial.md).
An unlocked trial keeps its first solution in its private output directory even if a later download fails.
Programs and the build scripts of the workspace can write elsewhere. Treat their output as data.
The build script of a registry or git package writes only its package, `OUT_DIR` and its temporary directory.
When it keeps a cache below `HOME`, it gets a `HOME` of its own in the store. That cache and each file that it downloads serve each checkout of the machine.
As with Cargo, Subrosa shows no `cargo::warning` of such a script.
Build scripts and generators receive the job limit in `NUM_JOBS`.
Use the same `-j` value to share their results. A different limit can run a script again.
If the script produces the same inputs for the compiler, Subrosa can reuse the compilation.
A build script also runs again when the checkout no longer holds what that run left. The new run writes its files again.
This covers a written file that changes or is missing, a removed path that is back, and another entry in a directory that the script replaced.
It includes each file of a directory that the script created or moved there.
On Linux and macOS, a script can reuse a C++ compile with `-c`.
This also applies to C in a workspace member and to CUDA with `-c` or `nvcc --ptx` on Linux.
On Windows, Subrosa can reuse a `cl.exe` compile with `/c` or `-c` and a private object file.
It runs the compiler again for response files, precompiled headers, shared program databases or options from `CL` or `_CL_`.

Subrosa keeps compiler records for up to eight script results per package and build configuration.
After undo, it first looks for records from the restored result. If a record is missing, it checks the newest set.
The store can discard records to stay within its budget.
The arguments, input files and variables must match. Subrosa needs a complete trace and the original output files.
On macOS, a protected program such as `/bin/sh` can hide a compiler that it starts.
`--verify-reuse` starts each compiler.
A procedural macro can write into the `OUT_DIR` of its caller. That compile gets its own copy, and no other compile sees the file.
A build script can start `sr` directly. Subrosa handles its arguments.
For a nested Cargo build, use `$CARGO`. The locked toolchain runs that build. An edit to a file it read runs the script again.
`SR5011` warns for a nested build of a member. Its `help` gives the `artifact` entry that replaces it.

### Files from a dependency

In `[deps]`, add `files` to a library dependency. Each value names a file or directory below that package.

```toml
[deps]
ui = { package = "util", files = { THEME = "theme", ICONS = "icons" } }
```

The build script gets `RUST_DEP_FILE_THEME` and `RUST_DEP_FILE_ICONS` for the selected target.
Use a name that starts with an uppercase ASCII letter. The other characters can be uppercase ASCII letters, digits and underscores.
Directory inputs include nested files and names that start with a dot.
An invalid declaration gives `SR1003`. Two active dependencies that supply the same name give `SR4003`.
If the file is missing or outside the package, `SR5009` identifies the input. Correct the name or the selected package.
Cargo does not set these variables. Check the [export](export.md) before you depend on them.

### Generated files

Declare a generator in `subrosa.toml`. The first item in `run` names one workspace binary. The other items are its arguments.

```toml
[tasks.idl]
run = ["emit", "public"]
outputs = ["target/idl/counter.json"]
```

The binary runs on the host. Write each declared file below `OUT_DIR`, including the `target/` part of the path.
A workspace build publishes its `target/` files. An explicit package build selects that package and its required inputs.
Use a package task for private files. Omit `target/` from their names. Read them from `OUT_DIR` with `include!` or `include_bytes!`.
Keep generated Rust private. Use one task for the private files of a package that has no build script.

Give each path one owner. `SR1003` can indicate a path conflict. `SR4003` can indicate an absent or ambiguous program.
A missing output gives `SR5003`. A failed generator gives `SR5009`.
If `SR5013` names a file that you changed, preserve your changes before you move the file or select another path.

### Shell variables

Subrosa reads no variable of Cargo or rustup. A build script and a compile get host variables such as `HOME` and `PATH`, the root `[env]`, and each shell variable that their code asks for by name.
Such a name is an input, also when the shell does not set it. A shell script or `make` asks for no name, so its build script must name the variable with `cargo::rerun-if-env-changed`.
The loader gets `LD_LIBRARY_PATH` on Linux and both `DYLD_LIBRARY_PATH` and `DYLD_FALLBACK_LIBRARY_PATH` on macOS at startup.
A directly linked library must load before a script can run.
On Linux and macOS, a linked or loaded tool cannot request a missing session variable such as `PWD` for the script.
If the script itself reads `PWD`, a change to its value runs the script again.
An entry of `[env]` is a string, `{ path = "DIR" }` below the root, or `{ git = "revision" }`. The last one is the commit of `HEAD`, which only a compile gets.
The build script and the library compile of a registry or git package get an entry only after their code asks for the name, or when they start a program such as `sh` or `make`. So a new value repeats only these. A new name also repeats each such compile whose macros start a program or list their variables. Code that lists its variables and asks for no name does not see the entry.

Equal inputs give equal bytes, so a build script gets no time and no random order that its code did not ask for:

- Each script gets `ZERO_AR_DATE=1`. The script of a dependency also gets `SOURCE_DATE_EPOCH=315532800`, which is 1 January 1980. An entry of `[env]` or a variable of the shell replaces the value.
- The script of a member gets no `SOURCE_DATE_EPOCH`, because a program can show when it was built. Set the variable to fix that time.
- On Linux and macOS, the hash maps of the standard library have one order in each run of a script or a procedural macro. Threads that start at one time can swap their orders. For such threads, and on Windows, sort the entries before you write them.
- Each other request for random data gets it from the host. Set `CONST_RANDOM_SEED` in `[env]` for the crate `const-random`.
- `CARGO_TRIM_PATHS_REMAP` keeps the directories of the store out of the debug data of C code. The crate `cc` applies it from version 1.4.3. A script that starts a compiler itself must apply each pair.

| Signal | Action |
| --- | --- |
| `SR4037` error | The shell asks for a check that the run does not make, such as `RUSTFLAGS="-D warnings"`. Use the option or the manifest text of its `help`. Unset the variable only when nobody needs the check. |
| `SR4004` warning | The named variables add no check. Unset them. |
| `SR5086` warning | A dependency or a procedural macro asked for a credential of the shell, such as `API_TOKEN`, and got no value. Each build repeats the warning. Ask the user before you permit it with the `--set` of its `help`. Write no secret in `[env]`. |
| `SR5087` warning | The build script of a dependency passed after the system refused its write. When a later step misses the named file, give the script another path through a variable that it reads, in the root `[env]`. |

For a Windows GNU x64 or gnullvm x64 or ARM64 cross-link, managed Rust supplies `rust-mingw` and `rust-lld`.
An explicit linker takes precedence for plain triples. A glibc suffix conflicts with a linker override (`SR4031`). MSVC cross-links need `VCToolsInstallDir`, `WindowsSdkDir` and `WindowsSDKVersion`.
For Android ARM64, use a local NDK with `ANDROID_NDK_HOME`.

## Result

Keep stderr and exit status. Parse every stdout JSON line by `type`. Reject malformed or incomplete streams.

- `actions` and `event` describe progress. Match `operation` and `generation`. Events can be absent on full reuse.
  See [concurrent worktrees](parallel-work.md) for waits and cancellation.
- `diagnostic` with `reason="compiler-message"` uses `message.level`, `message.message` and nullable `message.code`.
  Subrosa diagnostics use `severity`, `code` and `message`. Errors can follow summaries.
- For a successful build, require `build.failed=[]`. On failure, report the crate names in `failed` and the diagnostics.
  The list includes failed build scripts. It excludes skipped actions and test cases.
- Report `profile`, `compiled` and `reused`. These counts describe build units. A unit can start more than one process.
  `compiled` includes work during compiler installation. The events describe the full plan that follows installation.
- Require exit 0, no errors and the requested outputs. Exit 1 can indicate failure and 2 incorrect usage. Programs can return their own codes.
- On `SR5004`, report the worker or process error. On `SR6008`, check the lock. On `SR5003`, report a build failure. Neither establishes test coverage.

## Verify reused units

`sr --format json build --locked --verify-reuse` runs each reused compile and build script again beside its saved result.
`check` and `test --no-run` take the same option. Combining it with `--plan`, `--edits`, `--all-contexts` or `--msrv` gives `SR0005`.
The second runs change no saved result and no file in `target/`.

1. Build once and require success. Repeat the command with `--verify-reuse` and the same inputs.
2. Read one `verified` record for each reused unit. Match `package`, `crate`, `kind` and `run`, which marks the run of a build script.
   `outcome` is `matched`, `differed` or `unverified`. `result` names the saved directory.
   A difference adds `differences` and the kept `second` directory. Each file in `differences` is a path below both directories.
   When the second run fails, `differences` holds its error.
   An unverified unit adds `reason`.
3. Read the final `verification` counts: `matched`, `differed`, `unverified`, compared `bytes` and `us` of the second runs.

- On `SR5084` or positive `differed`, stop. Subrosa revokes reuse across worktrees. Inspect both output directories before you remove them.
- Report full agreement only on exit 0 with `matched > 0`, `differed = 0` and `unverified = 0`.
- An unverified unit fails nothing and proves nothing. Causes include a changed input, an incomplete trace, a team store result,
  a second run that a signal or the memory limit ended, a Windows link from another worktree and a Linux link with split debug files.
  After an edit of a comment, rustc can keep the library metadata of the earlier text. This library is then unverified.
- A unit that compiled in this command has no record.
