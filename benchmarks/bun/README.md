# Bun migration on macOS Arm64

This study used a development build. [v0.1 release benchmarks](../README.md)

Original Cargo, subrosa, and exported Cargo built the libraries of Bun's Rust workspace. All three passed the same 57 named codec tests.
Bun's own build produced the complete executable from each Cargo checkout. Both executables passed the same 116 runtime cases and skipped the same 18.
All 145 members kept their Cargo publication settings. The two Cargo checkouts had identical lockfile bytes, targets, and resolved graphs.

The Rust comparison uses subrosa `56c2617f`, Bun `b3072c3a`, and Bun's pinned nightly from November 14, 2026.
The Rust compiler commit was `5f4effd579500175af844241eb179e756190f1e7`.
[Upstream workspace](https://github.com/oven-sh/bun/blob/b3072c3a40d5169b12617042107c0fdf6bab10b1/Cargo.toml) · [Commands, source revisions, and named results](comparison.json)

| Check | Original Cargo | Imported subrosa | Exported Cargo |
| --- | --- | --- | --- |
| All Rust workspace libraries, locked | 262 compiler artifacts | Passed | 262 compiler artifacts |
| Named tests in `bun_hpack` target `codec` | 57 passed | 57 passed | 57 passed |
| Rust workspace with all binaries, locked | Missing C++ symbols at link | Missing C++ symbols at link | Missing C++ symbols at link |

## Reproduce the comparison

1. Check out Bun at `b3072c3a40d5169b12617042107c0fdf6bab10b1` in two disposable directories.
2. Prepare Bun's pinned `vendor/lolhtml` and `vendor/rust-argon2` sources in both directories. Apply Bun's two rust-argon2 patches.
3. Set `WEBKIT` to a WebKit checkout at `2a55c6971f2840c02bf3b2f1e113869832cae705`. Generate the Rust inputs in each Bun checkout.
4. Run `sr import` in one checkout. Read its diagnostics. Run `sr export` there.
5. Run the locked Cargo commands in both checkouts. Compare the metadata after normalizing checkout paths.
6. Run the subrosa commands in the imported checkout with the same compiler. Compare the JUnit case names and outcomes with Cargo.

```sh
export AOT_ENGINE_DIRECTORY="$WEBKIT/Source/JavaScriptCore/aot"
export BUN_CODEGEN_DIR="$PWD/build/debug/codegen"
bun scripts/build.ts --profile=debug --mode=codegen --build-dir="$PWD/build/debug" -j2
bun run "$AOT_ENGINE_DIRECTORY/ir/generator/index.ts" \
  --schema "$AOT_ENGINE_DIRECTORY/ir/AOTSchema.def" --rust-out "$BUN_CODEGEN_DIR"
BINDGEN_SOURCES=$(bun -e 'import {globAllSources} from "./scripts/glob-sources.ts";
  import {crateOf} from "./scripts/build/codegen.ts";
  console.log(globAllSources().bindgen.map(p => crateOf(p) + "=" + p).join(","))')
bun run src/codegen/builtins/index.ts --codegen-path="$BUN_CODEGEN_DIR" \
  --target=Darwin --sources="$BINDGEN_SOURCES" --engine-directory="$AOT_ENGINE_DIRECTORY" \
  --javascriptcore="$WEBKIT/Source/JavaScriptCore" --engine-out="$PWD/build/debug/aot-engine" --types-only=

cargo +nightly-2026-11-14 metadata --locked --format-version 1
cargo +nightly-2026-11-14 build --workspace --lib --locked
cargo +nightly-2026-11-14 test --locked -p bun_hpack --test codec

bun_toolchain=$(rustc +nightly-2026-11-14 --print sysroot)
sr --set "toolchains.nightly-2026-11-14=$bun_toolchain" build --workspace --kind lib --locked
sr --set "toolchains.nightly-2026-11-14=$bun_toolchain" test --locked -p bun_hpack crate:codec --junit codec.xml
```

## Migration limits

Export wrote explicit version requirements for 1,022 member path dependencies in 131 packages.
Each change was from `*` to `^0.0.0` on a normal dependency. One example is the dependency of `bun_runtime` on `bun_histogram`.
A stock Cargo control accepted a member bump from `0.0.0` to `0.0.1` with the original path declaration. The exported declaration rejected it until its version changed.
Import reported every changed requirement through `SR3004`. Both checkouts resolved the same 326 packages, features, and dependency edges under the tested lockfile.
[Per-dependency results](requirements.jsonl.gz)

After code generation, the Rust-only binary build reached the linker in all three configurations.
Each needed symbols supplied by Bun's C++ build, including `_Bun__AOT__offsetInCode`.

## Complete Bun executable

Run Bun's build in each checkout. It supplies the C++ objects and performs the final link.
Both builds passed Bun's executable verification. Both executables reported version `1.4.6-debug`.

```sh
bun scripts/build.ts --profile=debug -j2
build/debug/bun-debug --version
build/debug/bun-debug test --reporter=junit --reporter-outfile=runtime.xml \
  test/js/bun/util/cookie.test.js test/js/bun/util/escapeHTML.test.js test/js/bun/util/concat.test.js
```

The three upstream suites cover cookies, HTML escaping, and buffer concatenation.
The result file records each case and its outcome for both executables. [Runtime comparison](comparison.json)
