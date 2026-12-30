# Improve the project

Cargo needed work-arounds that `sr` does not need. Replace them one at a time, after each workflow has moved.

1. Take the rows from top to bottom. For example, the check `features` refuses a workspace-hack crate, so that row comes first.
2. Write the native form, and make its proof. After a change of `subrosa.toml`, run `sr lock` and `sr export`.
3. Run `sr ci --locked`, then commit the change.
   If a check fails and you find no native correction, restore the old form. Record the reason.

| Found | Native form | Proof |
| --- | --- | --- |
| A test that starts Cargo to build a program | [A fixture](#give-a-test-its-program) | The test passes in a new clone. |
| A script that builds a program for another crate | [An artifact](#embed-a-program) | An edit of the program changes the crate that reads it. |
| A shell variable that changes a check | [Its key in the manifest](ci.md#replace-each-variable-flag-and-tool) | With the variable still set, `sr ci --locked` gives no `SR4037`. |
| A compiler wrapper or a cache that serves only Rust | Nothing | The second of two equal runs compiles nothing. |
| A workspace-hack crate | Nothing. Delete `unify-exempt = ["*"]` too. Each build then takes the features of the whole workspace, as with the crate. | `sr build -p PACKAGE --plan --explain` shows the same features as before. |
| One CI job for each check | [One `sr ci --locked`](ci.md#replace-each-variable-flag-and-tool) with `[policy] required` | A defect for each old job fails the new check. |
| A file that only a removed tool reads, such as `.config/nextest.toml` | Nothing. Before you delete `deny.toml`, delete the key `cargo-policy` in the root. | `sr export` does not write the file again. |
| Several files in `tests/` (`SR1018`) | One test crate, which `sr fix` writes | The same cases pass. The module comes before the name, such as `greeting::it_counts`. |
| A runner that is `wasmtime` | [No module cache, and one process](#run-tests-in-wasmtime) | The second of two equal runs reuses each pass. |
| A sentence for agents that a lint can check | [A denied lint](#let-a-lint-check-a-rule), which the sentence names | A defect fails `sr check`. |
| `rerun-if-changed` in a package that no Cargo user builds | Nothing. `sr` sees each file that a build script reads. | An edit of the file changes the output. |

## Give a test its program

Declare the program in the root `subrosa.toml`. [Map test programs](tools.md#map-test-programs) has the whole procedure.

```toml
[test.groups.requests]
tests = ["package:greet kind:test crate:requests"]
fixtures = ["TEST_SERVER=tools/server"]
```

The test then starts this program, not `cargo run`:

```rust
let server = std::env::var_os("TEST_SERVER").unwrap();
let output = Command::new(server).arg("ping").output().unwrap();
```

`cargo test` does not set the variable. A Cargo user must build the program and set it.

## Embed a program

1. Identify every Cargo consumer and the toolchain it uses. Record the original script, inputs, outputs and other effects.
   Keep the script if it also generates files, emits link instructions or needs another compiler.
2. Try the change in a clean copy. Save the original script outside that copy.
   Remove the nested build from the copy. Declare the program in the consumer's `subrosa.toml`.

   ```toml
   [deps]
   guest = { artifact = "bin:guest" }
   ```

3. Match the target, features and profile settings of the nested build. Check `lto` and `panic` in its manifest.
   For a release build, use the root `subrosa.toml`.

   ```toml
   [domains.guest]
   members = ["guest"]
   profile = "release"
   ```

   For a library that builds itself, follow the `SR5011` recipe for the second target.
   Check each crate of that target before you set its profile. Keep the host defaults out of the module.
4. Read the file with `include_bytes!(env!("CARGO_BIN_FILE_GUEST"))`.
   For a library, use the variable from the recipe. Compare the module's bytes, imports, exports and memory settings.
   Run `sr lock`, `sr ci --locked` and `sr export --locked`. Keep the original build if export gives SR3014.
5. For stable Cargo, include the generated `subrosa-build.rs` beside the consumer manifest.
   Keep the target flags in the workspace Cargo configuration.
   For nightly Cargo, enable `CARGO_UNSTABLE_BINDEPS=true` in each Cargo job.
   Nightly Cargo cannot use an artifact of the same package. Keep the original build for that case.
6. Repeat the original build and named tests with stock Cargo in a fresh checkout.
   Check the embedded program after an edit, a compile error, a repair and an undo.
   Compare the results with Subrosa. Keep the original script if any required result differs.
7. Apply the verified change. Include the domain lock, the exported manifests and any generated script in the review.

[Other programs, such as one for a build script or a virtual machine](https://subrosa.sh/docs/embed-a-program)

## Run tests in Wasmtime

Each `wasmtime` process writes into the module cache of the user. `sr` then reuses no pass.
Turn off this cache, and run the tests of each crate in one process.
In the root `subrosa.toml`, change the runner and add the group:

```toml
[target.wasm32-wasip1]
runner = ["wasmtime", "-C", "cache=n"]

[test.groups.wasm]
tests = ["package:greet"]
process = "shared"
```

- Always add the group. Without it, each test has its own process, which compiles the module again.
- If the runner has `run`, write `["wasmtime", "run", "-C", "cache=n"]`.
- The group also takes the tests of the host. If a test crate needs one process for each test, exclude it:
  `tests = ["package:greet !crate:requests"]`.

## Let a lint check a rule

| Sentence | Lint |
| --- | --- |
| Do not use `#[allow]`. | `allow_attributes = "deny"` in `[lints.clippy]` |
| Do not call `std::thread::sleep`. | `disallowed_methods = "deny"` in `[lints.clippy]`, and in `clippy.toml`: `disallowed-methods = [{ path = "std::thread::sleep", reason = "Wait for the event." }]` |

Correct the code that the lint finds. Then name the lint in the sentence:
"Write `#[expect]` with a reason. The lint `clippy::allow_attributes` denies `#[allow]`."

## Keep

- A job, platform or tool that no row replaces, such as a release, Miri, a benchmark service or a check of another language.
- The exported Cargo files, while a person, a tool or a registry reads them.
- `clippy.toml` and `rustfmt.toml`, because `sr` reads them.
- A cache that also serves C, C++, CUDA or another repository.
- `rerun-if-env-changed` in a package that Cargo users build, and for a variable that only `make` or a shell script reads. `sr` sees each other variable that a build script asks for.
- `rerun-if-changed` in a package that Cargo users build. Without it, Cargo runs the script after each edit of the package.
- A rule that needs judgment.

## Report

Take each count before the first change and after the last one.

| Count | Source |
| --- | --- |
| Tools | The actions and programs that the workflows and the developer documents install |
| CI jobs | The jobs of all workflow files |
| Lines | `git diff --shortstat IMPORT_COMMIT -- . ':!*.lock'` |
| Seconds | The sum of the job times of one CI run on the same runners. Without a CI run, write "not measured". |

Name each work-around that stays, with its reason.
