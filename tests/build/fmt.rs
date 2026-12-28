//! `sr fmt`, and the clippy run of `sr check`.

use super::RUSTFMT;
use super::Scratch;
use super::age;
use super::json::Json;
use super::pinned;
use super::records;
use super::support::unwaited;
use std::fs;
use std::path::Path;
use std::process::Stdio;

/// Contract: where `[format] engine` selects rustfmt, `sr fmt --check` runs the rustfmt of the toolchain on each crate
/// root, with no plan, and rustfmt follows
/// each module, also one that only an inactive cfg reaches. It prints the diff of rustfmt, with each file named from
/// the root, and fails with SR5018. Each check keys the files that its traced run read, so a warm check runs no
/// rustfmt, nor does a second worktree of the same files on the store, and an edit runs the check of its crate root
/// alone. A check whose blob is gone runs again. `sr fmt` rewrites each crate root that drifts, and the next check runs
/// no rustfmt. A crate root takes the nearest `rustfmt.toml` from its directory up to the root, as `cargo fmt` does, so
/// a configuration of a member runs the checks below it again, and no other check. One above the root is the warning
/// SR1020. A crate root that does not parse is SR5019, with what rustfmt printed, and stops no other one. Each check runs
/// it again, and no other one. A local toolchain with no `rustfmt` is SR2005. A check keeps its result as an action does. On Linux, a `rustfmt` of a local toolchain that writes
/// outside the store gives local checks, so a warm check runs no rustfmt. On macOS, its `/bin/sh` loads no tracer, so
/// no check is tracked: each one holds only in its run, so `sr fmt` checks again after its rewrite, and each later
/// check runs again. Catches checks that miss a module, records that do not key a file, keys that hold the path of a
/// worktree, a diff that names the files of one worktree, a state or a record that names a gone blob and prints no
/// diff, a rewrite that leaves the next check cold, a configuration of a member that subrosa ignores or gives to each
/// member, a failure of rustfmt read as drift or as the end of the run, and a `rustfmt` from outside the toolchain. Also catches a check that is
/// not tracked and keeps its drift after the rewrite (SR5018), or its answer in the state, and a local check that runs
/// again in each run. Oracle: the diff, the rewrite, and the errors of rustfmt itself.
#[test]
fn sr_fmt_checks_each_crate_root_once_for_its_files() {
    let scratch = Scratch::new("fmt");
    scratch.root(&["util", "app"], RUSTFMT);
    scratch.write(
        "util/src/lib.rs",
        "mod inner;\n#[cfg(any())]\nmod off;\n\npub fn greet() -> &'static str {\n    \"hi\"\n}\n",
    );
    scratch.write("util/src/inner/mod.rs", "pub fn x() {}\n");
    scratch.write("util/src/off.rs", "pub fn   off() {}\n");
    age(&scratch.0);
    // The rustfmt runs of a command: each one is a span of its trace, with the file name of the program.
    let span = format!(
        "\"name\":\"rustfmt{}\",\"cat\":\"process\"",
        std::env::consts::EXE_SUFFIX
    );
    let runs = |dir: &Path, args: &[&str]| {
        let trace = dir.join("trace.json");
        let mut command = scratch.command(&[&["--trace", trace.to_str().unwrap()], args].concat());
        let output = command.current_dir(dir).output().unwrap();
        let text = fs::read_to_string(&trace).unwrap();
        fs::remove_file(&trace).unwrap();
        (output, text.matches(&span).count())
    };
    let (cold, ran) = runs(&scratch.0, &["fmt", "--check"]);
    let stderr = String::from_utf8_lossy(&cold.stderr);
    assert_eq!((cold.status.code(), ran), (Some(1), 2), "{stderr}");
    let stdout = String::from_utf8(cold.stdout).unwrap();
    assert!(
        stdout.contains("Diff in util/src/off.rs:1:\n-pub fn   off() {}\n+pub fn off() {}\n"),
        "{stdout}"
    );
    let drift = "error[SR5018]: format drift · 1 of 2 crate roots drift\n  = note: `util/src/lib.rs` drifts\n  \
                 = help: run `sr fmt` to rewrite them\nRun `sr explain SR5018` for the explanation.\n";
    assert!(stderr.ends_with(drift), "{stderr}");
    let (warm, ran) = runs(&scratch.0, &["fmt", "--check"]);
    assert_eq!((warm.status.code(), ran), (Some(1), 0));
    // The state and the record of the check name its blob, so a check whose blob is gone runs again.
    fs::remove_dir_all(scratch.0.join("store/blobs-v1")).unwrap();
    let (blobless, ran) = runs(&scratch.0, &["fmt", "--check"]);
    let stdout = String::from_utf8(blobless.stdout).unwrap();
    assert_eq!((blobless.status.code(), ran), (Some(1), 1), "{stdout}");
    assert!(
        stdout.contains("Diff in util/src/off.rs:1:\n-pub fn   off() {}\n+pub fn off() {}\n"),
        "{stdout}"
    );
    let (rewrite, _) = runs(&scratch.0, &["fmt"]);
    assert_eq!(
        rewrite.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&rewrite.stderr)
    );
    assert_eq!(
        fs::read_to_string(scratch.0.join("util/src/off.rs")).unwrap(),
        "pub fn off() {}\n"
    );
    let (clean, ran) = runs(&scratch.0, &["fmt", "--check"]);
    assert_eq!((clean.status.code(), ran), (Some(0), 0));
    // A second worktree of the same files keys the same checks.
    let other = scratch.0.join("other");
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/src/lib.rs",
        "util/src/inner/mod.rs",
        "util/src/off.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
    ] {
        fs::create_dir_all(other.join(file).parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), other.join(file)).unwrap();
    }
    age(&other);
    let (copied, ran) = runs(&other, &["fmt", "--check"]);
    assert_eq!(
        (copied.status.code(), ran),
        (Some(0), 0),
        "{}",
        String::from_utf8_lossy(&copied.stderr)
    );
    scratch.write("util/src/off.rs", "pub fn off( ) {}\n");
    let (edited, ran) = runs(&scratch.0, &["fmt", "--check"]);
    assert_eq!((edited.status.code(), ran), (Some(1), 1));
    // With tabs, the library of `util` drifts in each indented line, and the binary of `app` keeps its record.
    scratch.write("util/rustfmt.toml", "hard_tabs = true\n");
    let (nested, ran) = runs(&scratch.0, &["fmt", "--check"]);
    let stdout = String::from_utf8(nested.stdout).unwrap();
    assert_eq!(
        (nested.status.code(), ran, stdout.contains("+\t\"hi\"\n")),
        (Some(1), 1, true),
        "{stdout}"
    );
    // The second worktree is below this root, so a configuration here is one above its root, which `cargo fmt` reads.
    scratch.write("rustfmt.toml", "max_width = 100\n");
    let (above, ran) = runs(&other, &["fmt", "--check"]);
    let stderr = String::from_utf8_lossy(&above.stderr);
    assert_eq!((above.status.code(), ran), (Some(0), 0), "{stderr}");
    let (named, rest) = (stderr.strip_prefix("warning[SR1020]: `"))
        .and_then(|rest| rest.split_once('`'))
        .unwrap_or_else(|| panic!("{stderr}"));
    assert_eq!(
        fs::canonicalize(named).unwrap(),
        fs::canonicalize(scratch.0.join("rustfmt.toml")).unwrap()
    );
    let note = " configures rustfmt above the root\n  = note: subrosa formats each crate with the nearest configuration \
                from the directory of its root up to the root\n";
    assert!(rest.starts_with(note), "{stderr}");
    fs::write(other.join("app/src/main.rs"), "fn main( {\n").unwrap();
    fs::write(other.join("util/src/off.rs"), "pub fn   off() {}\n").unwrap();
    let failed = "error[SR5019]: rustfmt cannot check `app/src/main.rs`\n  = note: error: this file contains an unclosed \
                  delimiter\n";
    let (rewrite, _) = runs(&other, &["fmt"]);
    let (broken, ran) = runs(&other, &["fmt", "--check"]);
    assert_eq!(ran, 1);
    for output in [rewrite, broken] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            (output.status.code(), stderr.matches("error[").count()),
            (Some(1), 1),
            "{stderr}"
        );
        assert!(format!("\n{stderr}").contains(&format!("\n{failed}")), "{stderr}");
    }
    assert_eq!(
        fs::read_to_string(other.join("util/src/off.rs")).unwrap(),
        "pub fn off() {}\n"
    );
    // A local toolchain with no `rustfmt`: its `rustc` runs the pinned one, so it gives the same identity and host.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bare = scratch.0.join("bare");
        let rustc = format!("#!/bin/sh\nexec '{}/bin/rustc' \"$@\"\n", pinned::sysroot());
        scratch.write("bare/bin/rustc", &rustc);
        fs::create_dir_all(bare.join("lib/rustlib")).unwrap();
        fs::set_permissions(bare.join("bin/rustc"), fs::Permissions::from_mode(0o755)).unwrap();
        let key = format!("toolchains.{}={}", pinned::channel(), bare.display());
        let (lacking, _) = runs(&scratch.0, &["--set", &key, "fmt", "--check"]);
        let lacks = format!(
            "error[SR2005]: the toolchain `{}` has no `rustfmt`\n  = help: install its `rustfmt` component\n",
            bare.display()
        );
        let stderr = String::from_utf8_lossy(&lacking.stderr);
        let lacked = format!("\n{stderr}").contains(&format!("\n{lacks}"));
        assert_eq!((lacking.status.code(), lacked), (Some(1), true), "{stderr}");
        // This `rustfmt` writes outside the store, so on Linux, where each of its processes writes its record, each
        // check keeps its result for this workspace alone. On macOS, no check is tracked. The library of `util` drifts.
        let kept = if cfg!(target_os = "linux") { 0 } else { 2 };
        let rustfmt = format!(
            "#!/bin/sh\n: > '{}'\nexec '{}/bin/rustfmt' \"$@\"\n",
            scratch.0.with_file_name("side").display(),
            pinned::sysroot()
        );
        scratch.write("bare/bin/rustfmt", &rustfmt);
        fs::set_permissions(bare.join("bin/rustfmt"), fs::Permissions::from_mode(0o755)).unwrap();
        let (outside, _) = runs(&scratch.0, &["--set", &key, "fmt", "--check"]);
        let stderr = String::from_utf8_lossy(&outside.stderr);
        assert!(outside.status.code() == Some(1) && stderr.ends_with(drift), "{stderr}");
        let (warm, ran) = runs(&scratch.0, &["--set", &key, "fmt", "--check"]);
        assert_eq!((warm.status.code(), ran), (Some(1), kept));
        let (rewrite, _) = runs(&scratch.0, &["--set", &key, "fmt"]);
        let stderr = String::from_utf8_lossy(&rewrite.stderr);
        assert_eq!(rewrite.status.code(), Some(0), "{stderr}");
        let (clean, ran) = runs(&scratch.0, &["--set", &key, "fmt", "--check"]);
        assert_eq!((clean.status.code(), ran), (Some(0), kept));
    }
}

/// Contract: a command has one store operation, which the close of its session ends. So a cold `sr fmt` with rustfmt
/// checks, rewrites each crate root that drifts, and checks again in that one operation. Catches a check that ends the
/// operation of the command: the rewrite then begins the operation again with the same ID while the mark of the first
/// end waits for its flush, and `sr fmt` fails with SR5002. Oracle: the first check of a cold store runs rustfmt and
/// writes its records, so an end there leaves a mark. rustfmt gives the rewritten text.
#[test]
fn a_cold_sr_fmt_rewrites_in_the_one_operation_of_its_command() {
    let scratch = Scratch::new("cold-fmt");
    scratch.root(&["util", "app"], RUSTFMT);
    scratch.write("util/src/lib.rs", "pub fn greet()->&'static str{\"hi\"}\n");
    let rewrite = scratch.sr(&["fmt"]);
    let stderr = String::from_utf8_lossy(&rewrite.stderr);
    assert_eq!(rewrite.status.code(), Some(0), "{stderr}");
    assert_eq!(
        fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap(),
        "pub fn greet() -> &'static str {\n    \"hi\"\n}\n"
    );
}

fn formatted(command: &mut std::process::Command, text: &[u8]) -> (Option<i32>, String, String) {
    use std::io::Write;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(text).unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    (output.status.code(), String::from_utf8(output.stdout).unwrap(), stderr)
}

/// Contract: where `[format] engine` selects rustfmt, `sr fmt --stdin <path>` prints standard input as `sr fmt` writes
/// the file `path`: with the rustfmt of the toolchain, the edition of its crate, and the configuration of its crate root, the nearest one from the directory of
/// the crate root up to the root, else none. A directory stands for a file in it, as
/// `rust-analyzer.rustfmt.overrideCommand` runs `sr fmt --stdin .` in the directory of the file. With `--format json`,
/// the text is a `formatted` record. A text that does not parse is SR5019 with no text, and `--check` is SR0005.
/// Catches a rustfmt that reads the nearest configuration from the directory of the file up to the root of the file
/// system, as the `rustfmt` of `PATH` under rust-analyzer does: it reads the configuration of the directory of a
/// module, and one above the root. Also catches the edition of rustfmt itself (2015), a failure that prints a text,
/// which the editor writes into the file, and a `--check` that `--stdin` ignores. Oracle: rustfmt sorts `a9` before
/// `a10` in the style of the edition 2024 alone, and indents with a tab under `hard_tabs`.
#[test]
fn sr_fmt_stdin_prints_a_text_as_sr_fmt_writes_its_file() {
    let scratch = Scratch::new("fmt-stdin");
    scratch.root(&["util", "app"], RUSTFMT);
    scratch.write("util/src/lib.rs", "mod inner;\n");
    scratch.write("util/rustfmt.toml", "hard_tabs = true\n");
    scratch.write("util/src/inner/rustfmt.toml", "hard_tabs = false\n");
    fs::write(scratch.0.parent().unwrap().join("rustfmt.toml"), "tab_spaces = 2\n").unwrap();
    let stdin = |dir: &str, args: &[&str], text: &str| {
        let mut command = scratch.command(&[&["fmt", "--stdin"][..], args].concat());
        formatted(command.current_dir(scratch.0.join(dir)), text.as_bytes())
    };
    let module = "use m::{a10, a9};\npub fn x() -> u32 {\n  1\n}\n";
    let formatted = "use m::{a9, a10};\npub fn x() -> u32 {\n\t1\n}\n";
    let (code, stdout, stderr) = stdin("util/src/inner", &["."], module);
    assert_eq!((code, stdout.as_str()), (Some(0), formatted), "{stderr}");
    let (code, stdout, stderr) = stdin("", &["app/src/main.rs"], "fn main() {\nlet x = 1;\n}\n");
    assert_eq!(
        (code, stdout.as_str()),
        (Some(0), "fn main() {\n    let x = 1;\n}\n"),
        "{stderr}"
    );
    let (code, stdout, stderr) = stdin("util/src/inner", &[".", "--format", "json"], module);
    let record =
        "{\"type\":\"formatted\",\"path\":\".\",\"text\":\"use m::{a9, a10};\\npub fn x() -> u32 {\\n\\t1\\n}\\n\"}\n";
    assert_eq!((code, stdout.as_str()), (Some(0), record), "{stderr}");
    let (code, stdout, stderr) = stdin("app/src", &["."], "fn main( {\n");
    let failed = "error[SR5019]: rustfmt cannot format standard input as a file of `app/src/main.rs`\n  = note: error: this \
                  file contains an unclosed delimiter\n";
    assert_eq!((code, stdout.as_str()), (Some(1), ""), "{stderr}");
    assert!(stderr.contains(failed), "{stderr}");
    let (code, _, stderr) = stdin("", &[".", "--check"], "");
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.starts_with("error[SR0005]: `--stdin` prints the text, and `--check` checks the files\n"),
        "{stderr}"
    );
}

/// An unsaved file outside a project takes only its buffer and nearest settings. No toolchain or store is available.
/// Rust 2021 permits `gen`. Only the 2024 style sorts a9 before a10. Errors must leave the editor with no replacement.
#[test]
fn sr_fmt_stdin_formats_a_standalone_buffer_offline() {
    let dir = super::scratch::Scratch::new("standalone-stdin").unwrap();
    let run = |args: &[&str], source: &[u8]| {
        let mut command = super::support::sr(&dir);
        formatted(command.args(["--offline", "fmt", "--stdin"]).args(args), source)
    };
    let source = b"use m::{a10,a9};\nfn f(){}";
    let output = "use m::{a9, a10};\nfn f() {}\n";
    let (code, text, error) = run(&["."], source);
    assert_eq!((code, text.as_str()), (Some(0), output), "{error}");
    fs::create_dir(dir.join("child")).unwrap();
    fs::write(dir.join("rustfmt.toml"), "edition = '2021'").unwrap();
    let older = b"use m::{a10,a9};\nfn gen(){}";
    let (code, text, error) = run(&["child/untitled.rs"], older);
    assert_eq!(
        (code, text.as_str()),
        (Some(0), "use m::{a10, a9};\nfn gen() {}\n"),
        "{error}"
    );
    let settings = dir.join("child/.rustfmt.toml");
    fs::write(&settings, "style_edition = '2024'\nedition = '2021'").unwrap();
    let (code, text, error) = run(&["child", "--format", "json"], older);
    let record = "{\"type\":\"formatted\",\"path\":\"child\",\"text\":\"use m::{a9, a10};\\nfn gen() {}\\n\"}\n";
    assert_eq!((code, text.as_str()), (Some(0), record), "{error}");
    fs::write(dir.join("child/rustfmt.toml"), "hard_tabs = true").unwrap();
    fs::write(&settings, "edition = '2024'\nstyle_edition = '2021'").unwrap();
    let (code, text, error) = run(&["child/untitled.rs"], source);
    assert_eq!(
        (code, text.as_str()),
        (Some(0), "use m::{a10, a9};\nfn f() {}\n"),
        "{error}"
    );
    for source in [b"fn f( {".as_slice(), b"//\xff"] {
        let (code, text, error) = run(&["child/untitled.rs"], source);
        assert_eq!((code, text.as_str()), (Some(1), ""), "{error}");
        assert!(error.contains("SR8201") && error.contains("untitled.rs"), "{error}");
    }
    for (config, key, reason) in [
        (
            "max_width = 5",
            "max_width",
            "must be a number from 10 for the native formatter",
        ),
        (
            "style_edition = 2024",
            "style_edition",
            "must be `\"2015\"`, `\"2018\"`",
        ),
    ] {
        fs::write(&settings, config).unwrap();
        let (code, text, error) = run(&["child"], source);
        assert_eq!((code, text.as_str()), (Some(1), ""), "{error}");
        assert!(
            error.contains("SR8202")
                && error.contains(reason)
                && error.contains(key)
                && error.contains(".rustfmt.toml"),
            "{error}"
        );
    }
    fs::write(dir.join("subrosa.toml"), "[broken").unwrap();
    let (code, text, error) = run(&["child/untitled.rs"], source);
    assert_eq!((code, text.as_str()), (Some(1), ""), "{error}");
    assert!(error.contains("SR1001") && error.contains("subrosa.toml"), "{error}");
    assert!(!dir.join("child/untitled.rs").exists());
}

/// Contract: with no `[format] engine`, `sr fmt --check` formats each crate root and each module that it declares, also
/// one that only an inactive cfg reaches, with the nearest rustfmt configuration, and starts no rustfmt. It prints the
/// diff of `rustfmt --check`, which a root with `engine = "rustfmt"` runs, and fails with SR5018. `sr fmt`
/// publishes the files that drift as one edit set, and the next check passes. `sr fmt --stdin` gives a file of the
/// project the bytes of `sr fmt`, with the settings of its crate root. As with `cargo fmt`, the key `edition` changes
/// nothing for a crate. An unsupported setting is SR8202 and writes nothing. Catches a missed module, a setting that does
/// not reach its member or its buffer, a diff in another form, an engine that the key does not select, a rustfmt run, and
/// a partial write. A module that rustfmt skips keeps its files, in both forms of the attribute. Oracle: pinned rustfmt
/// gives each target. The call stays on one row only at 120 columns, and only Rust 2024 sorts `u8` before `u16`.
#[test]
fn sr_fmt_formats_each_module_natively() {
    let scratch = Scratch::new("fmt-native");
    scratch.write(
        "util/src/lib.rs",
        "mod inner;\n#[cfg(any())]\nmod off;\n#[rustfmt::skip]\nmod kept;\n#[cfg_attr(rustfmt, rustfmt::skip)]\nmod held;\n\n\
         pub fn greet() -> &'static str {\n    \"hi\"\n}\n",
    );
    scratch.write("util/src/inner/mod.rs", "pub fn x() {}\n");
    scratch.write("util/src/off.rs", "pub fn   off() {}\n");
    scratch.write("util/src/kept.rs", "pub fn   kept() {}\n");
    scratch.write("util/src/held.rs", "mod   below;\n");
    scratch.write("util/src/held/below.rs", "pub fn   below() {}\n");
    let flat = "use std::{u8, u16};\n\nfn main() {\n    let value = compute(first_argument_value, second_argument_value, \
                third_argument_value);\n}\n";
    scratch.write("app/src/main.rs", flat);
    scratch.write("app/rustfmt.toml", "max_width = 120\nedition = \"2021\"\n");
    let span = format!(
        "\"name\":\"rustfmt{}\",\"cat\":\"process\"",
        std::env::consts::EXE_SUFFIX
    );
    let run = |args: &[&str]| {
        let trace = scratch.0.join("trace.json");
        let mut command = scratch.command(&[&["--trace", trace.to_str().unwrap()], args].concat());
        let output = command.output().unwrap();
        let ran = fs::read_to_string(&trace).unwrap_or_default().matches(&span).count();
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (output.status.code(), text(output.stdout), text(output.stderr), ran)
    };
    // Hunks that share or keep their context lines give the diff of `rustfmt --check` itself.
    let hunks =
        "pub fn a( ) {}\n\npub fn b() {}\n\npub fn c() {}\npub fn d( ) {}\n\n\n\n\n\n\n\npub fn e() {}\nfn f(){}\n";
    scratch.write("util/src/inner/mod.rs", hunks);
    let (code, stdout, stderr, ran) = run(&["fmt", "--check"]);
    assert_eq!((code, ran), (Some(1), 0), "{stderr}");
    scratch.root(&["util", "app"], RUSTFMT);
    let (_, reference, stderr, ran) = run(&["fmt", "--check"]);
    assert_eq!((stdout, ran), (reference, 2), "{stderr}");
    scratch.root(&["util", "app"], "");
    scratch.write("util/src/inner/mod.rs", "pub fn x() {}\n");
    let (code, stdout, stderr, ran) = run(&["fmt", "--check"]);
    assert_eq!((code, ran), (Some(1), 0), "{stderr}");
    assert_eq!(
        stdout,
        "Diff in util/src/off.rs:1:\n-pub fn   off() {}\n+pub fn off() {}\n \n"
    );
    assert!(
        stderr.contains("error[SR5018]: format drift · 1 of 2 crate roots drift\n"),
        "{stderr}"
    );
    // Two files of one crate root drift: the summary counts crate roots.
    scratch.write("util/src/inner/mod.rs", "pub fn   x() {}\n");
    let (code, _, stderr, ran) = run(&["fmt"]);
    assert_eq!((code, ran), (Some(0), 0), "{stderr}");
    assert!(stderr.contains("1 rewritten, 1 unchanged"), "{stderr}");
    for (file, text) in [
        ("util/src/off.rs", "pub fn off() {}\n"),
        ("util/src/inner/mod.rs", "pub fn x() {}\n"),
        ("util/src/kept.rs", "pub fn   kept() {}\n"),
        ("util/src/held/below.rs", "pub fn   below() {}\n"),
    ] {
        assert_eq!(fs::read_to_string(scratch.0.join(file)).unwrap(), text);
    }
    assert_eq!(fs::read_to_string(scratch.0.join("app/src/main.rs")).unwrap(), flat);
    let (code, stdout, stderr, _) = run(&["fmt", "--check"]);
    assert_eq!((code, stdout.as_str()), (Some(0), ""), "{stderr}");
    let vertical = "use std::{u8, u16};\n\nfn main() {\n    let value = compute(\n        first_argument_value,\n        \
                    second_argument_value,\n        third_argument_value,\n    );\n}\n";
    for (at, input, output) in [("app/src/main.rs", vertical, flat), ("util/src/inner", flat, vertical)] {
        let (code, text, stderr) = formatted(&mut scratch.command(&["fmt", "--stdin", at]), input.as_bytes());
        assert_eq!((code, text.as_str()), (Some(0), output), "{stderr}");
    }
    scratch.write("util/src/inner/mod.rs", "pub fn   x() {}\n");
    scratch.write("util/rustfmt.toml", "indent_style = 'Visual'\n");
    let (code, _, stderr, _) = run(&["fmt"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("SR8202") && stderr.contains("indent_style") && stderr.contains("rustfmt.toml"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(scratch.0.join("util/src/inner/mod.rs")).unwrap(),
        "pub fn   x() {}\n"
    );
}

/// Contract: in a Cargo checkout with no `subrosa.toml`, `sr fmt` gives each file the text of `cargo fmt --all`, with the
/// edition of its package and the settings nearest to its crate root. It needs no toolchain, index or lock, and it
/// changes no other file. `--stdin` gives the same text, and it reads no other package. The channel of the toolchain file
/// decides whether a refused key stops the format (SR8202) or gives the warning SR8203. Catches SR1010, a package that
/// only a path dependency adds to the workspace, an edition that the workspace gives, the settings of another package,
/// and a `Cargo.lock`, a native manifest or a `target/` that a format leaves. Oracle: `cargo fmt --all` of the pinned
/// toolchain on a copy of the checkout. Only the style of Rust 2024 sorts `u8` before `u16`, and a stable rustfmt ignores
/// `indent_style`.
#[test]
fn sr_fmt_formats_a_cargo_checkout_as_cargo_fmt_does() {
    let scratch = Scratch(super::scratch::Scratch::new("fmt-cargo").unwrap());
    let toolchain = |channel: &str| format!("[toolchain]\nchannel = \"{channel}\"\n");
    let source = "use m::{u16, u8};\nfn   f() {\n1;\n}\n";
    let near = "[package]\nname = \"near\"\nedition = \"2021\"\n";
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\"]\n\n[workspace.package]\nedition = \"2024\"\n",
        ),
        ("rust-toolchain.toml", &toolchain(pinned::channel())),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nedition.workspace = true\n\n[dependencies]\ncfg-if = \"1\"\nnear = { path = \"../near\" }\n",
        ),
        ("app/build.rs", source),
        ("app/src/main.rs", &format!("mod   inner;\n{source}")),
        ("app/src/inner.rs", source),
        ("app/tests/it.rs", source),
        ("near/Cargo.toml", near),
        ("near/rustfmt.toml", "hard_tabs = true\n"),
        ("near/src/lib.rs", source),
    ] {
        scratch.write(&format!("ws/{path}"), text);
        scratch.write(&format!("cargo/{path}"), text);
    }
    let (ws, cargo) = (scratch.0.join("ws"), scratch.0.join("cargo"));
    let sr = |args: &[&str]| {
        let mut command = super::support::sr(&ws);
        formatted(command.args(["--offline", "fmt"]).args(args), source.as_bytes())
    };
    let before = super::basics::tree(&ws);
    let (code, _, error) = sr(&["--check"]);
    assert_eq!((code, super::basics::tree(&ws)), (Some(1), before), "{error}");
    let (code, _, error) = sr(&[]);
    assert_eq!(code, Some(0), "{error}");
    let oracle = super::cargo::consumer(&cargo, &scratch.0.join("home"))
        .args(["fmt", "--all"])
        .env("PATH", Path::new(pinned::sysroot()).join("bin"))
        .output()
        .unwrap();
    assert!(oracle.status.success(), "{}", String::from_utf8_lossy(&oracle.stderr));
    assert_eq!(super::basics::tree(&ws), super::basics::tree(&cargo));
    scratch.write("ws/near/Cargo.toml", "[broken");
    let (code, text, error) = sr(&["--stdin", "app/src"]);
    let inner = fs::read_to_string(ws.join("app/src/inner.rs")).unwrap();
    assert_eq!((code, text), (Some(0), inner), "{error}");
    scratch.write("ws/near/Cargo.toml", near);
    scratch.write("ws/near/rustfmt.toml", "hard_tabs = true\nindent_style = 'Visual'\n");
    for (channel, expected, report) in [
        (pinned::channel(), 1, "error[SR8202]: "),
        ("stable", 0, "warning[SR8203]: "),
    ] {
        scratch.write("ws/rust-toolchain.toml", &toolchain(channel));
        let (code, _, error) = sr(&["--check"]);
        assert!(code == Some(expected) && error.contains(report), "{code:?}: {error}");
    }
}

/// Contract: the native formatter reads each file with the edition of its crate, also Rust 2015 and 2018. A file
/// without a crate takes the key `edition`. Catches a refused edition, and a file that another edition reads. Oracle:
/// pinned rustfmt gives each text. `async` is a name only in Rust 2015, and `z"a"` is a macro input only up to Rust 2018.
#[test]
fn sr_fmt_formats_the_old_editions() {
    let old = [
        ("2015", "fn async(){}\n", "fn async() {}\n"),
        ("2018", "fn f(){m!(z\"a\");}\n", "fn f() {\n    m!(z\"a\");\n}\n"),
    ];
    let scratch = Scratch::new("fmt-editions");
    let packages = [("util", "util/src/lib.rs"), ("app", "app/src/main.rs")];
    for ((edition, source, _), (package, file)) in old.into_iter().zip(packages) {
        let manifest = format!("[package]\nname = \"{package}\"\nedition = \"{edition}\"\n");
        scratch.write(&format!("{package}/subrosa.toml"), &manifest);
        scratch.write(file, source);
    }
    let output = scratch.sr(&["fmt"]);
    assert_eq!(output.status.code(), Some(0));
    for ((edition, source, target), (_, file)) in old.into_iter().zip(packages) {
        assert_eq!(fs::read_to_string(scratch.0.join(file)).unwrap(), target);
        let dir = super::scratch::Scratch::new("stdin-edition").unwrap();
        fs::write(dir.join("rustfmt.toml"), format!("edition = '{edition}'")).unwrap();
        let mut command = super::support::sr(&dir);
        let (code, text, error) = formatted(command.args(["--offline", "fmt", "--stdin", "."]), source.as_bytes());
        assert_eq!((code, text.as_str()), (Some(0), target), "{error}");
    }
}

/// Contract: the native `sr fmt` formats a file that a path attribute names in the directory of another package, and the
/// child modules of that file. A named file that does not exist changes nothing. Catches a file that no check reads after
/// a project leaves `cargo fmt`. Oracle: `cargo fmt` rewrites both files, and stops when a named file does not exist.
#[test]
fn sr_fmt_formats_a_module_in_the_directory_of_another_package() {
    let scratch = Scratch::new("fmt-outside");
    scratch.root(&["util"], "");
    scratch.write(
        "util/src/lib.rs",
        "#[path = \"../../tool/src/record.rs\"]\nmod record;\n\
         #[cfg(any())]\n#[path = \"../../tool/src/absent.rs\"]\nmod absent;\n",
    );
    scratch.write("tool/Cargo.toml", "[workspace]\n");
    scratch.write("tool/src/record.rs", "mod   below;\n");
    scratch.write("tool/src/below.rs", "pub fn   below() {}\n");
    for (args, code) in [
        (["fmt", "--check"].as_slice(), 1),
        (&["fmt"], 0),
        (&["fmt", "--check"], 0),
    ] {
        let output = scratch.command(args).output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}: {stderr}");
    }
    for (file, text) in [("record.rs", "mod below;\n"), ("below.rs", "pub fn below() {}\n")] {
        assert_eq!(fs::read_to_string(scratch.0.join("tool/src").join(file)).unwrap(), text);
    }
}

/// Contract: a link gives a file of the project a second path, as in `hyper` and `crossbeam`. The native `sr fmt` writes
/// the file once, and the link stays. A file outside the root keeps its text, as with a path attribute. Catches SR5032
/// for a link, a link that becomes a file, and a write outside the project. Oracle: `cargo fmt` writes through each link.
#[cfg(unix)]
#[test]
fn sr_fmt_writes_a_file_behind_a_link_once() {
    use std::path::PathBuf;

    let (scratch, outside) = (Scratch::new("fmt-link"), Scratch::new("fmt-link-outside"));
    scratch.root(&["app", "util"], "");
    scratch.write("app/src/lib.rs", "mod outer;\nmod shared;\n");
    scratch.write("util/src/lib.rs", "mod shared;\n");
    scratch.write("util/src/shared.rs", "pub fn   shared() {}\n");
    outside.write("outer.rs", "pub fn   outer() {}\n");
    let links = [
        ("shared.rs", PathBuf::from("../../util/src/shared.rs")),
        ("outer.rs", outside.0.join("outer.rs")),
    ];
    for (name, target) in &links {
        std::os::unix::fs::symlink(target, scratch.0.join("app/src").join(name)).unwrap();
    }
    for (args, code) in [
        (["fmt", "--check"].as_slice(), 1),
        (&["fmt"], 0),
        (&["fmt", "--check"], 0),
    ] {
        let output = scratch.command(args).output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}: {stderr}");
    }
    for (name, target) in links {
        assert_eq!(fs::read_link(scratch.0.join("app/src").join(name)).unwrap(), target);
    }
    let read = |file: PathBuf| fs::read_to_string(file).unwrap();
    assert_eq!(read(scratch.0.join("util/src/shared.rs")), "pub fn shared() {}\n");
    assert_eq!(read(outside.0.join("outer.rs")), "pub fn   outer() {}\n");
}

/// Contract: the native `sr fmt` formats each file that a condition can select: each path of a `cfg_attr`, the ordinary
/// file beside it, and the modules in each branch of `cfg_if!` and `cfg_select!`. A conditional path moves no inline
/// module, and a file that does not exist changes nothing. Catches a file of another platform that `sr fmt --check`
/// passes without a message. Oracle: `rustfmt --check -l src/lib.rs` lists exactly the files with a new text.
#[test]
fn sr_fmt_formats_each_file_that_a_condition_selects() {
    let scratch = Scratch::new("fmt-conditional");
    scratch.root(&["util"], "");
    scratch.write(
        "util/src/lib.rs",
        r##"#[cfg_attr(unix, path = "unix.rs")]
#[cfg_attr(windows, allow(unused), path = r"windows/mod.rs")]
mod platform;
#[cfg_attr(any(), path = "absent.rs")]
mod only;
#[cfg_attr(any(), path = "other")]
mod inline {
    #[cfg_attr(any(), path = "leaf.rs")]
    mod inner;
    cfg_if::cfg_if! {
        if #[cfg(unix)] {
            mod deep;
        } else if #[cfg(windows)] {
            #[path = "named.rs"]
            mod deeper;
        } else {
            #[rustfmt::skip]
            mod kept;
        }
    }
}
std::cfg_select! {
    any(unix, windows) => {
        mod select;
    }
    _ => {}
}
other! {
    mod opaque;
}
"##,
    );
    let (module, formatted) = ("fn   f() {}\n", "fn f() {}\n");
    let files = [
        ("unix.rs", "mod   below;\n", "mod below;\n"),
        ("below.rs", module, formatted),
        ("windows/mod.rs", module, formatted),
        ("platform.rs", "mod   nested;\n", "mod nested;\n"),
        ("platform/nested.rs", module, formatted),
        ("only.rs", module, formatted),
        ("inline/leaf.rs", module, formatted),
        ("inline/deep.rs", module, formatted),
        ("inline/named.rs", module, formatted),
        ("select.rs", module, formatted),
        ("other/leaf.rs", module, module),
        ("inline/kept.rs", module, module),
        ("opaque.rs", module, module),
    ];
    for (file, source, _) in files {
        scratch.write(&format!("util/src/{file}"), source);
    }
    let output = scratch.command(&["fmt"]).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    for (file, _, target) in files {
        let text = fs::read_to_string(scratch.0.join("util/src").join(file)).unwrap();
        assert_eq!(text, target, "{file}");
    }
}

/// Contract (spec, "Layout"): a file that the native formatter cannot read stops no other file. One run formats each
/// other file, also a module below a broken file, shows the row of each error and exits with 1. An item whose layout
/// would change the program keeps its text, and the rest of its file gets its layout. This is a bug, so the warning
/// SR9004 shows its row. No JSON record tells that a crate root with an error has no drift. The text of one file needs
/// only its own package, so the broken manifest of a dependency does not stop it. Catches a run that stops at the first
/// broken file, a changed broken file, a lost module, a changed program, an item that keeps its text without a report, and
/// an editor that cannot format while another package is broken. Oracle: the rows of the fixture, by hand. Pinned rustfmt
/// gives each layout below a file that parses. No macro accepts the pattern in `layout.rs`.
#[test]
fn a_broken_file_stops_only_itself() {
    let scratch = Scratch::new("fmt-broken");
    let kept = "fn f() {\n    matches!(a, {..{;}});\n}\n";
    let layout = (format!("{kept}fn   g() {{}}\n"), format!("{kept}fn g() {{}}\n"));
    let files = [
        ("util/src/lib.rs", "mod layout;\nmod syntax;\nfn   f( {}\n", None),
        ("util/src/layout.rs", &layout.0, Some(layout.1.as_str())),
        ("util/src/syntax.rs", "mod below;\nfn g( {}\n", None),
        ("util/src/syntax/below.rs", "fn   h() {}\n", Some("fn h() {}\n")),
        ("app/src/main.rs", "fn   main() {}\n", Some("fn main() {}\n")),
    ];
    for (file, text, _) in files {
        scratch.write(file, text);
    }
    let output = scratch.command(&["fmt"]).output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        (output.status.code(), stderr.matches("error[").count()),
        (Some(1), 2),
        "{stderr}"
    );
    for part in [
        "error[SR8201]: cannot format `util/src/lib.rs`",
        "util/src/lib.rs:3:",
        "error[SR8201]: cannot format `util/src/syntax.rs`",
        "util/src/syntax.rs:2:",
        "warning[SR9004]: cannot format an item of `util/src/layout.rs`",
        "util/src/layout.rs:2:5",
        "sr report SR9004",
        "#[rustfmt::skip]",
    ] {
        assert!(stderr.contains(part), "{part} is not in {stderr}");
    }
    for (file, source, target) in files {
        assert_eq!(
            fs::read_to_string(scratch.0.join(file)).unwrap(),
            target.unwrap_or(source)
        );
    }
    let output = scratch
        .command(&["--format", "json", "fmt", "--check"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let count = |part: &str| stdout.lines().filter(|line| line.contains(part)).count();
    assert_eq!(
        (output.status.code(), count("SR8201"), count("SR9004"), count("SR5018")),
        (Some(1), 2, 1, 0),
        "{stdout}"
    );
    assert_eq!(
        (
            count("\"type\":\"format\""),
            count("\"path\":\"app/src/main.rs\",\"drift\":null")
        ),
        (1, 1),
        "{stdout}"
    );
    let mut buffer = scratch.command(&["fmt", "--stdin", "util/src/layout.rs"]);
    let (code, text, error) = formatted(&mut buffer, layout.0.as_bytes());
    assert_eq!((code, text), (Some(0), layout.1), "{error}");
    assert!(error.contains("warning[SR9004]: "), "{error}");
    scratch.write("util/subrosa.toml", "[broken");
    let mut buffer = scratch.command(&["fmt", "--stdin", "app/src/main.rs"]);
    let (code, text, error) = formatted(&mut buffer, b"fn   main() {}\n");
    assert_eq!((code, text.as_str()), (Some(0), "fn main() {}\n"), "{error}");
}

/// Contract (spec, "Incremental"): a warm native `sr fmt --check` with no change reads no file and formats nothing
/// again. After an edit of one module it formats that file alone, and gives the diff of a clean run. A change
/// of a setting reads and formats the files of its crate root again, and no other. Each run gives the warning SR8203 of
/// the settings and the error of a broken file, also a run that reads neither. Catches a check that keeps no state, a check
/// that reads each file again for one edit, a record that a setting does not key, a report that only the cold run gives,
/// and one that stays after its cause is gone. Oracle: the files of the fixture, by hand, and the trace, which has a span for each file
/// that a run reads and for each query that it computes. Rustfmt has no option `widths`.
#[test]
fn a_warm_native_check_reads_only_the_changed_files() {
    let scratch = Scratch::new("fmt-warm");
    scratch.write(
        "util/src/lib.rs",
        "mod broken;\nmod inner;\npub fn greet() -> &'static str {\n    \"hi\"\n}\n",
    );
    scratch.write("util/src/broken.rs", "fn f( {}\n");
    scratch.write("util/src/inner.rs", "pub fn   x() {}\n");
    scratch.write("util/rustfmt.toml", "max_width = 100\nwidths = 1\n");
    age(&scratch.0);
    // An edit keeps the stat of each other file, and is older than the run, so the run trusts its stat.
    let edit = |file: &str, text: &str| {
        scratch.write(file, text);
        age(&scratch.0.join(file));
    };
    // The warnings and the errors of a run, the files that it read, and whether it computed the check of the project.
    let run = || {
        let trace = scratch.0.join("trace.json");
        let mut command = scratch.command(&["--trace", trace.to_str().unwrap(), "fmt", "--check"]);
        let output = command.output().unwrap();
        let text = fs::read_to_string(&trace).unwrap();
        fs::remove_file(&trace).unwrap();
        let read = text.matches("\"name\":\"read\"").count();
        let computed = text.contains("\"name\":\"NativeFormatted\"");
        let stderr = String::from_utf8(output.stderr).unwrap();
        let reports = ["warning[SR8203]: ", "error[SR8201]: "].map(|code| stderr.matches(code).count());
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            reports,
            read,
            computed,
        )
    };
    let (code, cold, reports, _, computed) = run();
    assert_eq!((code, reports, computed), (Some(1), [1, 1], true), "{cold}");
    // The reads of discovery come before the state, so they are the same in each run.
    let (code, warm, reports, found, computed) = run();
    assert_eq!((code, warm, reports, computed), (Some(1), cold, [1, 1], false));
    edit("util/src/inner.rs", "pub fn   y() {}\n");
    // The edited file, and the configuration of its crate root, which the settings of each crate root read again.
    let (code, edited, reports, read, computed) = run();
    assert_eq!((code, reports, read - found, computed), (Some(1), [1, 1], 2, true));
    assert_eq!(
        edited,
        "Diff in util/src/inner.rs:1:\n-pub fn   y() {}\n+pub fn y() {}\n \n"
    );
    // The configuration and the three files of `util`, not the binary of `app`.
    edit("util/rustfmt.toml", "max_width = 120\n");
    let (code, _, reports, read, computed) = run();
    assert_eq!((code, reports, read - found, computed), (Some(1), [0, 1], 4, true));
    edit("util/src/broken.rs", "fn f() {}\n");
    let (code, _, reports, read, computed) = run();
    assert_eq!((code, reports, read - found, computed), (Some(1), [0, 0], 2, true));
}

/// Contract: a file that the nightly key `ignore` takes keeps its text in `sr fmt` and `sr fmt --stdin`, also with a
/// syntax error and on a stable toolchain. Its child modules get their layout. The patterns are those of a `.gitignore`
/// in the directory of the configuration. Catches a pattern that takes too much or too little, an ignored file that hides
/// its children or stops the check, and a key that a stable toolchain loses. Oracle: the files that the pinned nightly
/// rustfmt lists for each configuration. With `!`, it gives one of two results by chance, and Git gives the one here.
#[test]
fn a_file_that_ignore_takes_keeps_its_text() {
    let scratch = Scratch::new("fmt-ignore");
    scratch.root(&["util"], "");
    for (file, text) in [
        ("lib", "mod a;\nmod  out;\n"),
        ("a", "fn  a() {}\n"),
        ("out/mod", "mod a;\nmod  deep;\n"),
        ("out/a", "fn  a() {}\n"),
        ("out/deep/mod", "mod  z;\n"),
        ("out/deep/z", "fn  z() {}\n"),
    ] {
        scratch.write(&format!("util/src/{file}.rs"), text);
    }
    for (patterns, drifts) in [
        ("'/out'", "lib a out/mod out/a out/deep/mod out/deep/z"),
        ("'out/'", "lib a"),
        ("'src/**/'", "lib a"),
        ("'src/*.rs'", "out/mod out/a out/deep/mod out/deep/z"),
        ("'src/**/z.rs'", "lib a out/mod out/a out/deep/mod"),
        ("'a.rs', '!out/'", "lib out/mod out/deep/mod out/deep/z"),
        ("'src/out/**', '!a.rs'", "lib a out/a"),
        ("'/'", ""),
    ] {
        scratch.write("util/rustfmt.toml", &format!("ignore = [{patterns}]\n"));
        let output = scratch.sr(&["fmt", "--check"]);
        let diff = String::from_utf8(output.stdout).unwrap();
        let titles = diff.lines().filter_map(|row| row.strip_prefix("Diff in util/src/"));
        let files: Vec<&str> = titles.map(|title| title.split(".rs:").next().unwrap()).collect();
        assert_eq!(files.join(" "), drifts, "{patterns}: {diff}");
    }
    let broken = "fn  f( {}\n";
    scratch.write("util/src/a.rs", broken);
    let output = scratch.sr(&["fmt", "--check"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut buffer = scratch.command(&["fmt", "--stdin", "util/src/a.rs"]);
    let (code, text, error) = formatted(&mut buffer, broken.as_bytes());
    assert_eq!((code, text.as_str()), (Some(0), broken), "{error}");
}

/// Contract: the settings of rustfmt select the native layout of a buffer. SR8202 names each key that the native
/// formatter does not read, with the values that it supports and the way to give up the key. Rustfmt ignores an unknown
/// key and, on a stable toolchain, a nightly key. One warning SR8203 names these keys, and the buffer gets its layout.
/// Nightly keys such as `imports_granularity` count with each toolchain. A key for a report of rustfmt changes no layout,
/// so it gives the warning too.
/// Catches a value that does not reach the layout, a key that hides behind another one, a key without a next step, a
/// nightly key that stops a stable project, one that a nightly project loses with only a warning, and imports that need a
/// nightly toolchain. Oracle: pinned rustfmt, a nightly, gives each expected text, and it reads value names without regard
/// to case. Rustfmt 1.11.0 of the stable channel prints a warning for each ignored key and formats the file.
#[test]
fn sr_fmt_stdin_reads_the_settings_of_rustfmt() {
    let dir = super::scratch::Scratch::new("stdin-width").unwrap();
    let run = |source: &str| {
        let mut command = super::support::sr(&dir);
        formatted(
            command.args(["--offline", "fmt", "--stdin", "untitled.rs"]),
            source.as_bytes(),
        )
    };
    let flat =
        "fn f() {\n    let value = compute(first_argument_value, second_argument_value, third_argument_value);\n}\n";
    let vertical = "fn f() {\n    let value = compute(\n        first_argument_value,\n        second_argument_value,\n        third_argument_value,\n    );\n}\n";
    let (windows, tabs) = (flat.replace('\n', "\r\n"), flat.replace("    ", "\t"));
    let settings = dir.join("rustfmt.toml");
    for (config, input, expected) in [
        ("", flat, vertical),
        ("max_width = 120", vertical, flat),
        (
            "use_small_heuristics = \"max\"\ntab_spaces = 4\nhard_tabs = true",
            vertical,
            tabs.as_str(),
        ),
        ("max_width = 120\nnewline_style = \"Unix\"", windows.as_str(), flat),
        (
            "tab_spaces = 2\nuse_field_init_shorthand = true\nfn_call_width = 90\nmerge_derives = true",
            "fn f() {\n    S { value: value, other: 1 };\n}\n",
            "fn f() {\n  S { value, other: 1 };\n}\n",
        ),
        (
            "imports_granularity = \"crate\"\ngroup_imports = \"StdExternalCrate\"",
            "use m::a;\nuse std::fs;\nuse crate::x;\nuse m::b;\n",
            "use std::fs;\n\nuse m::{a, b};\n\nuse crate::x;\n",
        ),
    ] {
        fs::write(&settings, config).unwrap();
        let (code, text, error) = run(input);
        assert_eq!((code, text.as_str()), (Some(0), expected), "{config}: {error}");
        assert!(!error.contains("SR8203"), "{config}: {error}");
    }
    // No project names a toolchain for this buffer, so it counts as stable.
    let ignored = [
        ("indent_style = 'Visual'", "has an effect only with a nightly toolchain"),
        ("widths = 1", "is not an option of rustfmt 1.12.0"),
    ];
    fs::write(
        &settings,
        format!("max_width = 120\n{}", ignored.map(|(line, _)| line).join("\n")),
    )
    .unwrap();
    let (code, text, error) = run(vertical);
    assert_eq!((code, text.as_str()), (Some(0), flat), "{error}");
    assert_eq!(error.matches("warning[SR8203]: ").count(), 1, "{error}");
    assert!(error.contains("rustfmt.toml` has keys without an effect"), "{error}");
    for (line, reason) in ignored {
        let key = line.split(' ').next().unwrap();
        assert!(error.contains(&format!("`{key}` {reason}")), "{error}");
    }
    let refused = [
        (
            "max_width = 5",
            "a number from 10 for the native formatter",
            "remove the key to take the native layout",
        ),
        (
            "use_small_heuristics = 'Big'",
            "`\"Default\"`, `\"Max\"` or `\"Off\"`",
            "",
        ),
        (
            "indent_style = 'Visual'",
            "`\"Block\"` for the native formatter",
            "remove the key to take the native layout",
        ),
        (
            "make_backup = true",
            "`false` for the native formatter",
            "remove the key: it does not change the layout",
        ),
    ];
    let nightly = Scratch::new("stdin-nightly");
    nightly.root(&["util"], "");
    nightly.write("util/rustfmt.toml", &refused.map(|(line, ..)| line).join("\n"));
    let mut command = nightly.command(&["fmt", "--stdin", "util/src/lib.rs"]);
    let (code, text, error) = formatted(&mut command, flat.as_bytes());
    assert_eq!((code, text.as_str()), (Some(1), ""), "{error}");
    let reports: Vec<&str> = error.split("error[SR8202]: ").skip(1).collect();
    assert_eq!(reports.len(), refused.len(), "{error}");
    for ((line, reason, help), report) in refused.iter().zip(reports) {
        let key = line.split(' ').next().unwrap();
        assert!(
            report.starts_with(&format!("`{key}` in ")) && report.contains(reason) && report.contains(help),
            "{report}"
        );
    }
    nightly.write("util/rustfmt.toml", "max_width = 120\nerror_on_line_overflow = true\n");
    let mut command = nightly.command(&["fmt", "--stdin", "util/src/lib.rs"]);
    let (code, text, error) = formatted(&mut command, vertical.as_bytes());
    assert_eq!((code, text.as_str()), (Some(0), flat), "{error}");
    let note = "`error_on_line_overflow` selects a report that the native formatter does not have";
    assert!(error.contains("warning[SR8203]: ") && error.contains(note), "{error}");
}

/// Contract: where the root `[lints]` has a `clippy` table, also an empty one, `sr check` runs the
/// `clippy-driver` of the toolchain for each crate of a member, and `sr build` runs none. A warm check runs no
/// driver. A root `clippy.toml` checks again, also code that did not change, because the key holds the configuration. A
/// second worktree of the same files reuses each check. The driver applies project levels before source overrides.
/// A denied lint stops consumers of that crate. A lint of the group `cargo` gets the answer of `cargo metadata` from subrosa, and a
/// warm check of it runs no driver. An `msrv` in the `clippy.toml` of the root is SR1021. A member takes the nearest
/// `clippy.toml` from its directory up to the root, as `cargo clippy` does, and another member does not. A project
/// reads no `clippy.toml` above its root. Catches a check that runs rustc, a driver that runs again warm, a
/// configuration that the key or the slot misses, a key that holds the absolute path of the configuration (Clippy names
/// its canonical path, with the `\\?\` prefix on Windows), a Clippy lint that severity skips, groups read from rustc or
/// from the list of lints of the driver, a configuration above the root, the configuration of a member that subrosa
/// ignores or gives to each member, and a failed check after a clean import. Oracle: the lints of Clippy itself
/// (`needless_return` and `disallowed_names` are in `clippy::style`, and `bar` is no disallowed name by default).
#[test]
fn sr_check_runs_clippy_where_the_lints_name_it() {
    let scratch = Scratch::new("clippy");
    let library =
        "pub fn f(bar: i32) -> i32 {\n    return bar;\n}\n\npub fn greet() -> &'static str {\n    \"hi\"\n}\n";
    scratch.write("util/src/lib.rs", library);
    age(&scratch.0);
    let span = format!(
        "\"name\":\"clippy-driver{}\",\"cat\":\"process\"",
        std::env::consts::EXE_SUFFIX
    );
    let runs_in = |dir: &Path, args: &[&str]| {
        let trace = scratch.0.join("trace.json");
        let mut command = scratch.command(&[&["--trace", trace.to_str().unwrap()], args].concat());
        let output = command.current_dir(dir).output().unwrap();
        let text = fs::read_to_string(&trace).unwrap();
        fs::remove_file(&trace).unwrap();
        let stderr = unwaited(&String::from_utf8_lossy(&output.stderr));
        (output.status.code(), text.matches(&span).count(), stderr)
    };
    let runs = |args: &[&str]| runs_in(&scratch.0, args);
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    let lints = |table: &str| scratch.write("subrosa.toml", &format!("{root}\n[lints.clippy]\n{table}"));
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!((code, ran), (Some(0), 0), "{stderr}");
    lints("");
    // Documentation needs ordinary dependency metadata even when checks run Clippy.
    let (code, ran, stderr) = runs(&["doc", "-p", "app", "--no-deps"]);
    assert_eq!((code, ran), (Some(0), 0), "{stderr}");
    // rustc names each file by the crate root that it gets, which has the separator of the host, as Cargo gives it.
    let separator = std::path::MAIN_SEPARATOR;
    let needless = format!("warning: unneeded `return` statement\n --> util{separator}src{separator}lib.rs:2:5\n");
    let disallowed =
        format!("warning: use of a disallowed/placeholder name `bar`\n --> util{separator}src{separator}lib.rs:1:10\n");
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!((code, ran, stderr.contains(&needless)), (Some(0), 2, true), "{stderr}");
    assert!(!stderr.contains(&disallowed), "{stderr}");
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!((code, ran, stderr.contains(&needless)), (Some(0), 0, true), "{stderr}");
    // A second worktree of the same files reuses each check: no key holds a path of the store or of the first.
    let other = scratch.0.join("other");
    let copy = |files: &[&str]| {
        for file in files {
            fs::create_dir_all(other.join(file).parent().unwrap()).unwrap();
            fs::copy(scratch.0.join(file), other.join(file)).unwrap();
        }
        age(&other);
    };
    copy(&[
        "subrosa.toml",
        "util/subrosa.toml",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
    ]);
    let (code, ran, stderr) = runs_in(&other, &["check"]);
    assert_eq!((code, ran), (Some(0), 0), "{stderr}");
    let (code, ran, stderr) = runs(&["build"]);
    assert_eq!((code, ran), (Some(0), 0), "{stderr}");
    scratch.write("clippy.toml", "disallowed-names = [\"bar\"]\n");
    age(&scratch.0.join("clippy.toml"));
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!(
        (code, ran, stderr.contains(&disallowed)),
        (Some(0), 2, true),
        "{stderr}"
    );
    // With no configuration in the first worktree, a key that names its configuration misses.
    copy(&["clippy.toml"]);
    fs::remove_file(scratch.0.join("clippy.toml")).unwrap();
    let (code, ran, stderr) = runs_in(&other, &["check"]);
    assert_eq!((code, ran), (Some(0), 0), "{stderr}");
    fs::remove_dir_all(&other).unwrap();
    // The driver resolves its own groups. An error in util stops app before it starts.
    // At equal priority Cargo applies `all` after `needless_return`.
    for table in [
        "needless_return = 'deny'",
        "style = 'deny'",
        "all = 'deny'",
        "all = 'deny'\nneedless_return = 'allow'",
    ] {
        lints(table);
        let (code, ran, stderr) = runs(&["check"]);
        assert_eq!(
            (code, ran, stderr.contains("error: unneeded `return` statement")),
            (Some(1), 1, true),
            "{stderr}"
        );
    }
    // A direct source warning overrides the project group. An allowance of warnings cannot hide a denied lint.
    scratch.write(
        "util/src/lib.rs",
        &format!("#[warn(clippy::needless_return)]\n{library}"),
    );
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!(
        (
            code,
            ran,
            stderr.matches("warning: unneeded `return` statement").count()
        ),
        (Some(0), 2, 1),
        "{stderr}"
    );
    scratch.write("util/src/lib.rs", &format!("#![allow(warnings)]\n{library}"));
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!(
        (code, ran, stderr.contains("error: unneeded `return` statement")),
        (Some(1), 1, true),
        "{stderr}"
    );
    scratch.write("util/src/lib.rs", library);
    lints("");
    scratch.write("clippy.toml", "msrv = \"1.70\"\n");
    let (code, _, stderr) = runs(&["check"]);
    let msrv = "error[SR1021]: `clippy.toml` sets `msrv`\n";
    assert_eq!((code, stderr.starts_with(msrv)), (Some(1), true), "{stderr}");
    fs::remove_file(scratch.0.join("clippy.toml")).unwrap();
    scratch.write("util/clippy.toml", "disallowed-names = [\"bar\"]\n");
    let main = fs::read_to_string(scratch.0.join("app/src/main.rs")).unwrap();
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    let bar = util::greet();\n    println!(\"{bar}\");\n}\n",
    );
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!(
        (
            code,
            ran,
            stderr.contains(&disallowed),
            stderr.contains(&format!("app{separator}src{separator}main.rs"))
        ),
        (Some(0), 2, true, false),
        "{stderr}"
    );
    fs::remove_file(scratch.0.join("util/clippy.toml")).unwrap();
    scratch.write("app/src/main.rs", &main);
    // A lint of the group `cargo` runs `cargo metadata` in the compile, which subrosa as `$CARGO` answers and keys.
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[features]\nno-std = []\n",
    );
    lints("negative_feature_names = \"deny\"\n");
    let negative = "the \"no-\" prefix in the feature name \"no-std\" is negative\n";
    let (code, ran, stderr) = runs(&["check"]);
    let denied = format!("error: {negative}");
    // A traced package denial can replay without a compiler. The dependent stays blocked.
    assert_eq!((code, ran, stderr.contains(&denied)), (Some(1), 1, true), "{stderr}");
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!((code, ran, stderr.contains(&denied)), (Some(1), 0, true), "{stderr}");
    lints("cargo = \"warn\"\n");
    let (code, _, stderr) = runs(&["check"]);
    let warned = format!("warning: {negative}");
    assert_eq!((code, stderr.contains(&warned)), (Some(0), true), "{stderr}");
    scratch.write("util/subrosa.toml", "[package]\nname = \"util\"\n");
    // A project below this root reads no `clippy.toml` here, which `cargo clippy` would read.
    let nested = format!(
        "[workspace]\nmembers = [\"inner\"]\n\n[toolchain]\nchannel = \"{}\"\n\n[lints.clippy]\n",
        pinned::channel()
    );
    scratch.write("nested/subrosa.toml", &nested);
    scratch.write("nested/inner/subrosa.toml", "[package]\nname = \"inner\"\n");
    scratch.write("nested/inner/src/lib.rs", "pub fn f(bar: i32) -> i32 {\n    bar\n}\n");
    scratch.write("clippy.toml", "disallowed-names = [\"bar\"]\n");
    let (code, ran, stderr) = runs_in(&scratch.0.join("nested"), &["check"]);
    assert_eq!(
        (code, ran, stderr.contains("disallowed")),
        (Some(0), 1, false),
        "{stderr}"
    );
    let above = "clippy.toml` configures Clippy above the root\n  = note: subrosa lints each member with the nearest \
                 configuration from its directory up to the root\n";
    assert!(
        stderr.contains("warning[SR1020]: `") && stderr.contains(above),
        "{stderr}"
    );
}

/// Contract: a lint of the group `cargo` asks `cargo metadata`, whose answer holds the path of the checkout. No message of
/// the lint holds it, so a second worktree takes each check. Clippy puts a finding of the package into `clippy.toml`, and
/// each worktree names its own file. Catches a check that runs again in each new worktree, and a saved message with the
/// path of the first one. Oracle: the fixture, by hand: two crates, and Clippy reads the features of the workspace in each.
#[test]
fn a_lint_that_asks_cargo_serves_each_worktree() {
    let [one, two] = ["clippy-asks", "clippy-asks-two"].map(Scratch::new);
    let root = fs::read_to_string(one.0.join("subrosa.toml")).unwrap();
    for (dir, compiled) in [(&one, 2), (&two, 0)] {
        dir.write(
            "subrosa.toml",
            &format!("{root}\n[lints.clippy]\nnegative_feature_names = \"warn\"\n"),
        );
        dir.write(
            "util/subrosa.toml",
            "[package]\nname = \"util\"\n\n[features]\nno-std = []\n",
        );
        dir.write("clippy.toml", "disallowed-names = [\"bar\"]\n");
        let mut command = one.command(&["check", "--format", "json"]);
        let output = command.current_dir(&dir.0).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let files: Vec<_> = (records(&text, "diagnostic").into_iter())
            .map(|line| {
                Json::parse(line).get("message").get("spans").items()[0]
                    .get("file_name")
                    .text()
                    .to_owned()
            })
            .map(|file| Path::new(&file).canonicalize().unwrap())
            .collect();
        assert_eq!(
            files,
            vec![dir.0.join("clippy.toml").canonicalize().unwrap(); 2],
            "{text}"
        );
        let build = Json::parse(records(&text, "build")[0]);
        assert_eq!(build.get("compiled"), &Json::Number(compiled), "{text}");
    }
}
