//! `sr fmt`, and the clippy run of `sr check`.

use super::Scratch;
use super::age;
use super::pinned;
use super::support::unwaited;
use std::fs;
use std::path::Path;
use std::process::Stdio;

/// Contract: `sr fmt --check` runs the rustfmt of the toolchain on each crate root, with no plan, and rustfmt follows
/// each module, also one that only an inactive cfg reaches. It prints the diff of rustfmt, with each file named from
/// the root, and fails with SR5018. Each check keys the files that its traced run read, so a warm check runs no
/// rustfmt, nor does a second worktree of the same files on the store, and an edit runs the check of its crate root
/// alone. A check whose blob is gone runs again. `sr fmt` rewrites each crate root that drifts, and the next check runs
/// no rustfmt. A crate root takes the nearest `rustfmt.toml` from its directory up to the root, as `cargo fmt` does, so
/// a configuration of a member runs the checks below it again, and no other check. One above the root is the warning
/// SR1020. A crate root that does not parse is SR5019, with what rustfmt printed. A local toolchain with no `rustfmt`
/// is SR2005. A check keeps its result as an action does. On Linux, a `rustfmt` of a local toolchain that writes
/// outside the store gives local checks, so a warm check runs no rustfmt. On macOS, its `/bin/sh` loads no tracer, so
/// no check is tracked: each one holds only in its run, so `sr fmt` checks again after its rewrite, and each later
/// check runs again. Catches checks that miss a module, records that do not key a file, keys that hold the path of a
/// worktree, a diff that names the files of one worktree, a state or a record that names a gone blob and prints no
/// diff, a rewrite that leaves the next check cold, a configuration of a member that subrosa ignores or gives to each
/// member, a failure of rustfmt read as drift, and a `rustfmt` from outside the toolchain. Also catches a check that is
/// not tracked and keeps its drift after the rewrite (SR5018), or its answer in the state, and a local check that runs
/// again in each run. Oracle: the diff, the rewrite, and the errors of rustfmt itself.
#[test]
fn sr_fmt_checks_each_crate_root_once_for_its_files() {
    let scratch = Scratch::new("fmt");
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
    let (broken, ran) = runs(&other, &["fmt", "--check"]);
    let stderr = String::from_utf8_lossy(&broken.stderr);
    assert_eq!((broken.status.code(), ran), (Some(1), 1), "{stderr}");
    let failed = "error[SR5019]: rustfmt cannot check `app/src/main.rs`\n  = note: error: this file contains an unclosed \
                  delimiter\n";
    assert!(format!("\n{stderr}").contains(&format!("\n{failed}")), "{stderr}");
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

/// Contract: a command has one store operation, which the close of its session ends. So a cold `sr fmt` checks,
/// rewrites each crate root that drifts, and checks again in that one operation. Catches a check that ends the
/// operation of the command: the rewrite then begins the operation again with the same ID while the mark of the first
/// end waits for its flush, and `sr fmt` fails with SR5002. Oracle: the first check of a cold store runs rustfmt and
/// writes its records, so an end there leaves a mark. rustfmt gives the rewritten text.
#[test]
fn a_cold_sr_fmt_rewrites_in_the_one_operation_of_its_command() {
    let scratch = Scratch::new("cold-fmt");
    scratch.write("util/src/lib.rs", "pub fn greet()->&'static str{\"hi\"}\n");
    let rewrite = scratch.sr(&["fmt"]);
    let stderr = String::from_utf8_lossy(&rewrite.stderr);
    assert_eq!(rewrite.status.code(), Some(0), "{stderr}");
    assert_eq!(
        fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap(),
        "pub fn greet() -> &'static str {\n    \"hi\"\n}\n"
    );
}

/// Contract: `sr fmt --stdin <path>` prints standard input as `sr fmt` writes the file `path`: with the rustfmt of the
/// toolchain, the edition of its crate, and the configuration of its crate root, the nearest one from the directory of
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
    use std::io::Write;
    let scratch = Scratch::new("fmt-stdin");
    scratch.write("util/src/lib.rs", "mod inner;\n");
    scratch.write("util/rustfmt.toml", "hard_tabs = true\n");
    scratch.write("util/src/inner/rustfmt.toml", "hard_tabs = false\n");
    fs::write(scratch.0.parent().unwrap().join("rustfmt.toml"), "tab_spaces = 2\n").unwrap();
    let stdin = |dir: &str, args: &[&str], text: &str| {
        let mut command = scratch.command(&[&["fmt", "--stdin"][..], args].concat());
        let mut child = (command.current_dir(scratch.0.join(dir)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        (output.status.code(), String::from_utf8(output.stdout).unwrap(), stderr)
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

/// Contract: where the root `[lints]` has a `clippy` table, also an empty one, `sr check` runs the
/// `clippy-driver` of the toolchain for each compile of a member, and `sr build` runs none. A warm check runs no
/// driver. A root `clippy.toml` checks again, also code that did not change, because the key holds the configuration. A
/// second worktree of the same files reuses each check. A denied Clippy lint or group fails its check after the
/// compile, with the groups of the driver. A lint of the group `cargo` gets the answer of `cargo metadata` from subrosa, and a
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
    // A denied lint also runs `clippy-driver -W help` once, for the groups of severity.
    let denied = "error[SR5003]: build failed · 1 crate had errors (util)\n  = note: the `[lints]` of the project deny 1 \
                  warning above\nRun `sr explain SR5003` for the explanation.\n";
    lints("needless_return = \"deny\"\n");
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!((code, ran, stderr.ends_with(denied)), (Some(1), 3, true), "{stderr}");
    lints("style = \"deny\"\n");
    let (code, ran, stderr) = runs(&["check"]);
    assert_eq!((code, ran, stderr.ends_with(denied)), (Some(1), 2, true), "{stderr}");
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
    // Both members check again, and the groups of the driver are in the state from the deny above.
    assert_eq!((code, ran, stderr.contains(&denied)), (Some(1), 2, true), "{stderr}");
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
