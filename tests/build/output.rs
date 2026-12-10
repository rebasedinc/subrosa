//! What a build prints: its diagnostics, its events, its status, the editor protocol, and its answers of why.

use super::Scratch;
use super::age;
use super::await_file;
use super::bounded;
use super::entries;
use super::exit_of;
use super::json::Json;
use super::pinned;
use super::reaped;
use super::summary_of;
#[cfg(unix)]
use super::terminal;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

/// Contract: rustc diagnostics arrive once while actions still run. Includes non-terminal
/// stderr. JSON gets its record the same way. A warm no-op prints the diagnostics of its records once. Catches
/// diagnostics delayed until action or build completion in either format. Catches duplicate diagnostics and warm
/// no-op builds losing diagnostics. Oracle: parentheses in `one` cause an early lint before seconds-long constant
/// evaluation. rustc writes `slow` metadata only after that evaluation.
#[test]
fn each_diagnostic_prints_as_it_comes() {
    use std::io::BufRead;

    let scratch = Scratch::new("diagnostics");
    let slow = "#![allow(long_running_const_eval)]\n\npub fn one() -> u64 {\n    (1)\n}\n\npub const SLOW: u64 = {\n    let (mut \
                sum, mut i) = (0u64, 0u64);\n    while i < 1_000_000 {\n        sum = sum.wrapping_add(i);\n        i += 1;\n    }\n    \
                sum\n};\n";
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"util\", \"app\"", "\"slow\""));
    scratch.write("slow/subrosa.toml", "[package]\nname = \"slow\"\n");
    scratch.write("slow/src/lib.rs", slow);
    let warning = "warning: unnecessary parentheses around block return value";
    // The parentheses are the one diagnostic of `slow`.
    let record = r#"{"type":"diagnostic","reason":"compiler-message","package_id":"#;
    for json in [true, false] {
        fs::remove_dir_all(scratch.0.join("store")).unwrap_or_default();
        let (args, wanted): (&[&str], _) = match json {
            true => (&["build", "--format", "json"], record),
            false => (&["build"], warning),
        };
        let mut command = scratch.command(args);
        let piped = || std::process::Stdio::piped();
        let mut child = reaped::Reaped(Some(
            if json {
                command.stdout(piped())
            } else {
                command.stderr(piped())
            }
            .spawn()
            .unwrap(),
        ));
        let spawned = child.0.as_mut().unwrap();
        let output: Box<dyn std::io::Read + Send> = match json {
            true => Box::new(spawned.stdout.take().unwrap()),
            false => Box::new(spawned.stderr.take().unwrap()),
        };
        let (sender, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(output).lines() {
                sender.send(line.unwrap()).unwrap_or_default();
            }
        });
        let limit = std::time::Duration::from_secs(60);
        while !lines.recv_timeout(limit).unwrap().starts_with(wanted) {}
        let written: Vec<PathBuf> = (scratch.outputs().iter())
            .flat_map(|dir| fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()))
            .filter(|path| path.extension().is_some_and(|extension| extension == "rmeta"))
            .collect();
        let rest: Vec<String> = lines.iter().collect();
        assert!(child.0.take().unwrap().wait().unwrap().success(), "{rest:?}");
        assert_eq!(written, Vec::<PathBuf>::new(), "the diagnostic came after the metadata");
        assert!(!rest.iter().any(|line| line.starts_with(wanted)), "{rest:?}");
    }
    let warm = String::from_utf8(scratch.sr(&["build"]).stderr).unwrap();
    assert_eq!(warm.matches(warning).count(), 1, "{warm}");
    assert!(warm.ends_with("  1 unit reused\n"), "{warm}");
}

/// Contract: JSON builds emit each unit diagnostic as a Cargo
/// `compiler-message`. Includes package ID, manifest, target, operation, action, crate, and reuse flag. Includes
/// complete machine-applicable suggestions and base digests for each named source. `message` preserves rustc's object
/// bytes except for absolute paths under the real root and removal of rendered-text color. Makes no other
/// rendered-text changes, and an SGR sequence in the source text of a span stays. A warm no-op gives the same records,
/// reused. A first compile knows no base. A run after an
/// edit takes it from keying, and a reused record from its observed set. People get a diagnostic of two units once.
/// Denied warnings become errors: rustc red in human output and error levels and headings in JSON. SR5003 fails the
/// build, naming crates and counting denied warnings. The count of rustc is no record. Catches lost children,
/// secondary spans, labels, or source lines in fresh or reused diagnostics. Catches missing unit records, incorrect
/// unit identities, and relative paths. Catches JSON color, terminal-filtered characters, lost edit bounds, and
/// partial suggestions. Catches missing or incorrect source digests, repeated human output, and lost replay. Catches
/// warning levels or headings on denied warnings and rustc counts emitted as records. Catches the color filter of the
/// rendered text applied to another string. Oracle: pinned rustc JSON for this source, shaped like
/// `tests/fixtures/rustc/messages.jsonl`, and Cargo `compiler-message` read by `cargo_metadata` 0.23. Includes
/// `package_id`, `target` (`name`, `kind`, `src_path`), and `message`. The parentheses are bytes 23 and 25 of the first
/// line, and the removal of both leaves the expression `7`. The red of rustc is SGR 91. rustc keeps the U+202E of a
/// file name in its rendered text, which a terminal gets as U+FFFD. rustc writes the ESC of a source line as U+241B in
/// its rendered text, and as `\u001b` in the text of a span. A base is the BLAKE3 of the bytes of the source (`B3`, as
/// `sr debug hash` gives it).
#[test]
fn structured_diagnostics_keep_edits_and_print_once() {
    let scratch = Scratch::new("structured-diagnostics");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"util\", \"app\"", "\"util\""));
    // A bidirectional override is a valid character of a file name on each host.
    let source = "bi\u{202e}di.rs";
    scratch.write(
        "util/subrosa.toml",
        &format!(
            "[package]\nname = \"util\"\ndiscover = []\n\n\
            [crates.util]\nkind = \"lib\"\npath = \"src/{source}\"\n\n\
            [crates.demo]\nkind = \"bin\"\npath = \"src/{source}\"\n"
        ),
    );
    // The module is a second source with a digest, which no diagnostic names. The comment holds an SGR sequence.
    let text = "pub fn value() -> u8 { (7) } // \u{1b}[1m\n#[allow(dead_code)] fn main() {}\nmod other;\n";
    scratch.write(&format!("util/src/{source}"), text);
    scratch.write("util/src/other.rs", "");
    // The real path of the root, as JSON writes it, and the path of the source as rustc wrote it in its rendered text.
    let real = fs::canonicalize(&scratch.0).unwrap().display().to_string();
    let real = real.strip_prefix(r"\\?\").unwrap_or(&real).to_owned();
    let escaped = |path: &str| path.replace('\\', r"\\");
    let (util, slash) = (Path::new(&real).join("util"), if cfg!(windows) { r"\\" } else { "/" });
    let url = format!(
        "file://{}{}",
        if cfg!(windows) { "/" } else { "" },
        util.display().to_string().replace('\\', "/")
    );
    let manifest = escaped(&util.join("Cargo.toml").display().to_string());
    let src = escaped(&util.join("src").join(source).display().to_string());
    let records = |stdout: &str| -> Vec<String> {
        let mut records: Vec<String> = (stdout.lines())
            .filter(|line| line.starts_with(r#"{"type":"diagnostic","reason":"compiler-message","#))
            .map(|line| {
                let operation = line
                    .split(r#""operation":""#)
                    .nth(1)
                    .unwrap()
                    .split('"')
                    .next()
                    .unwrap();
                line.replacen(&format!(r#""operation":"{operation}""#), r#""operation":"-""#, 1)
            })
            .collect();
        records.sort();
        records
    };
    let json = || {
        let output = scratch.sr(&["build", "--format", "json"]);
        (output.status.code(), String::from_utf8(output.stdout).unwrap())
    };
    let (fresh, warm) = (json(), json());
    let rel = fresh.1.split(" --> ").nth(1).unwrap().split(":1:24").next().unwrap();
    let file = format!("{}{slash}{rel}", escaped(&real));
    let span = |start: u64, suggested: &str| {
        let (end, column, end_column) = (start + 1, start + 1, start + 2);
        format!(
            r#"{{"file_name":"{file}","byte_start":{start},"byte_end":{end},"line_start":1,"line_end":1,"column_start":{column},"column_end":{end_column},"is_primary":true,"text":[{{"text":"pub fn value() -> u8 {{ (7) }} // \u001b[1m","highlight_start":{column},"highlight_end":{end_column}}}],"label":null,{suggested},"expansion":null}}"#
        )
    };
    let (none, removal) = (
        r#""suggested_replacement":null,"suggestion_applicability":null"#,
        r#""suggested_replacement":"","suggestion_applicability":"MachineApplicable""#,
    );
    let payload = format!(
        r#"{{"$message_type":"diagnostic","message":"unnecessary parentheses around block return value","code":{{"code":"unused_parens","explanation":null}},"level":"warning","spans":[{},{}],"children":[{{"message":"`#[warn(unused_parens)]` (part of `#[warn(unused)]`) on by default","code":null,"level":"note","spans":[],"children":[],"rendered":null}},{{"message":"remove these parentheses","code":null,"level":"help","spans":[{},{}],"children":[],"rendered":null}}],"rendered":"warning: unnecessary parentheses around block return value\n --> {rel}:1:24\n  |\n1 | pub fn value() -> u8 {{ (7) }} // ␛[1m\n  |                        ^ ^\n  |\n  = note: `#[warn(unused_parens)]` (part of `#[warn(unused)]`) on by default\nhelp: remove these parentheses\n  |\n1 - pub fn value() -> u8 {{ (7) }} // ␛[1m\n1 + pub fn value() -> u8 {{ 7 }} // ␛[1m\n  |\n\n"}}"#,
        span(23, none),
        span(25, none),
        span(23, removal),
        span(25, removal),
    );
    let edit = |start: u64| {
        format!(
            r#"{{"span":{{"file":"{file}","start":{start},"end":{},"line":1,"column":{},"end_line":1,"end_column":{}}},"replacement":""}}"#,
            start + 1,
            start + 1,
            start + 2
        )
    };
    let record = |(name, kind, action): (&str, &str, u32), (reused, sources): (bool, &str), message: &str| {
        format!(
            r#"{{"type":"diagnostic","reason":"compiler-message","package_id":"path+{url}#0.0.0","manifest_path":"{manifest}","target":{{"name":"{name}","kind":["{kind}"],"crate_types":["{kind}"],"src_path":"{src}","edition":"2024"}},"operation":"-","generation":1,"action":{action},"crate":"{name}","reused":{reused},"suggestions":[{{"edits":[{},{}]}}],"sources":{sources},"message":{message}}}"#,
            edit(23),
            edit(25)
        )
    };
    let base = |text: &str| {
        let digest = subrosa::digest::B3::of(text.as_bytes());
        format!(r#"[{{"file":"{file}","digest":"{digest}"}}]"#)
    };
    let units = [("demo", "bin", 1), ("util", "lib", 0)];
    // A public constant changes the library metadata and keeps each diagnostic. The library takes its base from keying.
    // The binary links the changed library, so its invocation is new, and no set of it gives a base.
    let edited = format!("{text}pub const EDIT: () = ();\n");
    scratch.write(&format!("util/src/{source}"), &edited);
    let after = json();
    let none = "[]".to_owned();
    for (compiled, (code, stdout), sources) in [
        (2, &fresh, [none.clone(), none.clone()]),
        (0, &warm, [base(text), base(text)]),
        (2, &after, [none, base(&edited)]),
    ] {
        assert_eq!(*code, Some(0), "{stdout}");
        let wanted: Vec<String> = (units.iter().zip(&sources))
            .map(|(&unit, sources)| record(unit, (compiled == 0, sources), &payload))
            .collect();
        assert_eq!(records(stdout), wanted, "{stdout}");
        let build = format!(
            r#"{{"type":"build","profile":"dev","compiled":{compiled},"reused":{},"failed":[]}}"#,
            2 - compiled
        );
        assert_eq!(stdout.lines().last(), Some(build.as_str()));
    }
    // A diagnostic names the operation of the events of its run.
    let operation = fresh
        .1
        .split(r#""operation":""#)
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert!(
        fresh
            .1
            .contains(&format!(r#"{{"type":"event","operation":"{operation}","#)),
        "{}",
        fresh.1
    );
    let stderr = String::from_utf8(scratch.sr(&["build", "--color", "always"]).stderr).unwrap();
    let message = "unnecessary parentheses around block return value";
    assert_eq!(stderr.matches(message).count(), 1, "{stderr}");
    let heading = stderr.lines().find(|line| line.contains(message)).unwrap_or_default();
    assert!(
        heading.starts_with("\u{1b}[") && heading.contains("warning"),
        "{stderr}"
    );
    scratch.write(
        "subrosa.toml",
        &format!("{root}\n[lints]\nwarnings = \"deny\"\n").replace("\"util\", \"app\"", "\"util\""),
    );
    let output = scratch.sr(&["build", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    // The level and the heading of the object say `error`. Each other byte stays, also the levels of the children.
    let denied = (payload.replacen(r#""level":"warning""#, r#""level":"error""#, 1)).replacen(
        r#""rendered":"warning:"#,
        r#""rendered":"error:"#,
        1,
    );
    let wanted: Vec<String> = units.map(|unit| record(unit, (true, &base(&edited)), &denied)).into();
    assert_eq!(records(&stdout), wanted, "{stdout}");
    let build = r#"{"type":"build","profile":"dev","compiled":0,"reused":2,"failed":["demo","util"]}"#;
    assert!(stdout.contains(build), "{stdout}");
    let stderr = String::from_utf8(scratch.sr(&["build", "--color", "always"]).stderr).unwrap();
    // rustc colors a warning yellow, or bright yellow on Windows. A denied one takes the red of its errors.
    let heading = stderr.lines().find(|line| line.contains(message)).unwrap_or_default();
    assert!(heading.contains("\u{1b}[91merror\u{1b}[0m"), "{stderr}");
    assert!(!heading.contains("warning"), "{stderr}");
    let stderr = String::from_utf8(scratch.sr(&["build", "--color", "never"]).stderr).unwrap();
    assert!(
        stderr.lines().any(|line| line == format!("error: {message}")),
        "{stderr}"
    );
    let failed = "error[SR5003]: build failed · 2 crates had errors (demo, util)\n  = note: the `[lints]` of the project deny 1 warning above\n";
    assert!(stderr.contains(failed), "{stderr}");
}

/// Contract: `sr editor check` of the argument of rust-analyzer checks the package of
/// its path and each member that a dependency entry of a root package names, with each kind. It writes each diagnostic
/// of rustc once, as the JSON object of rustc, with each `file_name` absolute below the root as the path names it.
/// Standard output holds nothing else. A crate with errors exits 1 (SR5003), and a clean check writes nothing and
/// exits 0. An argument that starts with `{` and is no object of rust-analyzer is SR0004 (exit 2). Catches a
/// `compiler-message` in place of the object, a relative or real path, a repeat for a binary and its test harness, a
/// request without a member that a dependency entry names, also in `[test-deps]`, and a wrong exit. The test harness
/// of `util` does not use `testkit`, so its compile keeps a record of unused externs that names it. Each
/// line of stdout is an object of rustc, so the test also catches that record on its way to the editor. Oracle: the
/// fixture, read by hand: `unused` is at line 2, column 9 of `app/src/main.rs`, and `"text"` at line 9, column 22 of
/// `testkit/src/lib.rs`, in a test module that only a root `testkit` checks.
#[test]
fn sr_editor_check_writes_each_rustc_diagnostic_once() {
    let scratch = Scratch::new("editor-check");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &root.replace("\"util\", \"app\"", "\"util\", \"app\", \"testkit\""),
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[test-deps]\ntestkit = true\n",
    );
    scratch.write("testkit/subrosa.toml", "[package]\nname = \"testkit\"\n");
    let testkit = "pub fn value() -> u32 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn value() {\n        \
                   let _: u32 = \"text\";\n    }\n}\n";
    scratch.write("testkit/src/lib.rs", testkit);
    let main = "fn main() {\n    let unused = 1;\n    println!(\"{}\", util::greet());\n}\n";
    scratch.write("app/src/main.rs", main);
    let path = scratch.0.join("app/src/main.rs").display().to_string();
    let argument = format!(r#"{{"path":"{}"}}"#, path.replace('\\', r"\\"));
    let check = |argument: &str| {
        let output = scratch.sr(&["editor", "check", argument]);
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    // Whether a line is an object of rustc, then its message, code, and level, and the file, line, and column of its
    // first span, with `/` for each separator.
    let summary = |line: &str| {
        let text = |key: &str| {
            let rest = line.split(&format!(r#""{key}":""#)).nth(1)?;
            Some(rest.split('"').next().unwrap().replace(r"\\", "/"))
        };
        let number = |key: &str| {
            Some(
                line.split(&format!(r#""{key}":"#))
                    .nth(1)?
                    .split(',')
                    .next()
                    .unwrap()
                    .to_owned(),
            )
        };
        let at = (text("file_name"), number("line_start"), number("column_start"));
        let object = line.starts_with(r#"{"$message_type":"diagnostic","#);
        (object, text("message"), text("code"), text("level"), at)
    };
    let (code, stdout, stderr) = check(&argument);
    let mut lines: Vec<_> = stdout.lines().map(summary).collect();
    lines.sort();
    let file = |path: &str| Some(scratch.0.join(path).display().to_string().replace('\\', "/"));
    let some = |text: &str| Some(text.to_owned());
    let explain = "For more information about this error, try `rustc --explain E0308`.";
    let wanted = vec![
        (true, some(explain), None, some("failure-note"), (None, None, None)),
        (
            true,
            some("mismatched types"),
            some("E0308"),
            some("error"),
            (file("testkit/src/lib.rs"), some("9"), some("22")),
        ),
        (
            true,
            some("unused variable: `unused`"),
            some("unused_variables"),
            some("warning"),
            (file("app/src/main.rs"), some("2"), some("9")),
        ),
    ];
    assert_eq!((code, lines), (Some(1), wanted), "{stdout}");
    assert!(
        stderr
            .lines()
            .any(|line| line.starts_with("error[SR5003]: build failed")),
        "{stderr}"
    );
    scratch.write("testkit/src/lib.rs", &testkit.replace("\"text\"", "1"));
    scratch.write("app/src/main.rs", &main.replace("    let unused = 1;\n", ""));
    let (code, stdout, stderr) = check(&argument);
    assert_eq!(
        (code, stdout.as_str(), stderr.contains("[SR5003]")),
        (Some(0), "", false),
        "{stderr}"
    );
    let (code, _, stderr) = check(r#"{"path":"#);
    assert_eq!((code, stderr.starts_with("error[SR0004]")), (Some(2), true), "{stderr}");
}

const DRAFT_APP_REFUSAL: &str = "this host cannot isolate writes for the draft of package `app`";

/// Two editors can use the same version for different bytes. Each gets its own verdict and fixes.
/// A build script that replaces the checked text must invalidate the verdict. The saved program stays untouched.
/// The BLAKE3 reference implementation supplies the three literal digests.
#[test]
fn editor_diagnostics_and_fixes_follow_the_exact_unsaved_buffer() {
    use std::{io::Write, process::Stdio};
    let scratch = Scratch::new("editor-buffer");
    let file = scratch.0.join("app/src/main.rs");
    let saved = fs::read(&file).unwrap();
    let request = format!(
        r#"{{"version":7,"path":"{}"}}"#,
        file.display().to_string().replace('\\', r"\\")
    );
    let launch = |source: &[u8]| {
        let mut child = scratch
            .command(&["editor", "check", &request])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(source).unwrap();
        child
    };
    let warning = launch(b"fn main() { let mut number = 3; println!(\"{number}\"); }\n");
    let failure = launch(b"fn main() { let _: u32 = \"wrong\"; }\n");
    let records = |child: std::process::Child, status, digest: &str| {
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            output.status.code(),
            Some(status),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let records: Vec<_> = stdout.lines().map(Json::parse).collect();
        for record in &records {
            assert_eq!(Path::new(record.get("path").text()), file);
            assert_eq!(record.get("version"), &Json::Number(7));
            assert_eq!(record.get("digest").text(), digest);
        }
        let last = records.last().unwrap();
        assert_eq!(last.get("type").text(), "editor-check");
        assert_eq!(last.get("passed"), &Json::Bool(status == 0));
        records
    };
    let warnings = records(
        warning,
        0,
        "b3:3cdcbabd8d2f1849a76588698acda9395319c948704a056173fcd27ed1ce2c77",
    );
    let lint = warnings
        .iter()
        .find(|r| r.get("message").get("code").get("code").text() == "unused_mut")
        .unwrap();
    let [group] = lint.get("suggestions").items() else {
        panic!("{lint:?}")
    };
    let [edit] = group.get("edits").items() else {
        panic!("{group:?}")
    };
    let span = edit.get("span");
    assert_eq!(Path::new(span.get("file").text()), file);
    assert_eq!(
        (span.get("start"), span.get("end")),
        (&Json::Number(16), &Json::Number(20))
    );
    assert_eq!(edit.get("replacement"), &Json::Text(String::new()));
    let failed = records(
        failure,
        1,
        "b3:a197c30b02d9e4e10f2c74dc93512bc0e24d197310d9fac00ceb6d45697f44ed",
    );
    let error = failed
        .iter()
        .find(|r| r.get("message").get("code").get("code").text() == "E0308")
        .unwrap();
    let span = &error.get("message").get("spans").items()[0];
    assert_eq!(Path::new(span.get("file_name").text()), file);
    assert_eq!(span.get("line_start"), &Json::Number(1));
    let clean = records(
        launch(b"fn main() {}\n"),
        0,
        "b3:2d1ebfa706ba230165250f744796a92accba5e1b6fa357983b65319da33f8e93",
    );
    assert_eq!(
        clean.iter().map(|r| r.get("type").text()).collect::<Vec<_>>(),
        ["editor-check"]
    );
    scratch.write(
        "app/build.rs",
        r#"fn main() { std::fs::write("src/main.rs", "fn main() {}\n").unwrap(); }"#,
    );
    let changed = records(
        launch(b"fn main() { let _: u32 = \"wrong\"; }\n"),
        1,
        "b3:a197c30b02d9e4e10f2c74dc93512bc0e24d197310d9fac00ceb6d45697f44ed",
    );
    let [diagnostic, _] = changed.as_slice() else {
        panic!("{changed:?}")
    };
    let diagnostic = diagnostic.get("diagnostic");
    if cfg!(target_os = "macos") {
        assert_eq!(diagnostic.get("code").text(), "SR5032");
    } else {
        assert_eq!(diagnostic.get("code").text(), "SR5038");
        assert_eq!(diagnostic.get("message").text(), DRAFT_APP_REFUSAL);
    }
    assert_eq!(fs::read(file).unwrap(), saved);
}

/// Starts `sr editor check` for the unsaved `buffer` of `path` at version 7. Gives the process and its trace file.
fn draft(scratch: &Scratch, turn: &str, path: &str, buffer: &str) -> (std::process::Child, PathBuf) {
    use std::{io::Write, process::Stdio};
    let trace = scratch.0.with_extension(format!("{turn}.json"));
    let request = format!(r#"{{"path":"{path}","version":7}}"#);
    let mut child = scratch
        .command(&["--trace", trace.to_str().unwrap(), "editor", "check", &request])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(buffer.as_bytes()).unwrap();
    (child, trace)
}

/// Waits for a draft. Gives its exit code, its records, and the text of its trace.
fn drafted((child, trace): (std::process::Child, PathBuf)) -> (Option<i32>, String, String) {
    let output = child.wait_with_output().unwrap();
    let records = String::from_utf8(output.stdout).unwrap();
    (output.status.code(), records, fs::read_to_string(trace).unwrap())
}

/// The number of compiles of `krate` that the draft of `trace` started. A reused action leaves no span.
fn started(trace: &str, krate: &str) -> usize {
    trace.matches(&format!(r#""name":"{krate}","cat":"action""#)).count()
}

/// Holds the lock of the first candidate slot, as a running draft does. Each later draft takes another private copy.
fn hold_first_slot(scratch: &Scratch) -> fs::File {
    let lock = scratch.0.join("target/candidates/0.lock");
    let lock = fs::File::options().read(true).write(true).open(lock).unwrap();
    lock.try_lock().unwrap();
    lock
}

/// Contract: equal actions are shared, and a miss starts one execution of an action. Two drafts with one path, one
/// version, and the same bytes are equal, also when each one has its own private copy. The request of `app` holds its
/// binary and its test harness, so one buffer has two compiles of `app`. The first draft starts both. The test then
/// holds the first slot. The equal draft runs in the second slot, starts none, and gives the same records. Two drafts
/// of a second buffer run at once and start two in total. A third buffer starts its own two. Catches an action key
/// that holds the path of the private copy. Oracle: the fixture and the contract, by hand.
#[test]
fn equal_editor_drafts_share_each_compile_between_private_copies() {
    let scratch = Scratch::new("editor-shared");
    let path = "app/src/main.rs";
    let warned = "fn main() { let mut number = 3; println!(\"{number}\"); }\n";
    let first = drafted(draft(&scratch, "first", path, warned));
    assert_eq!((first.0, started(&first.2, "app")), (Some(0), 2), "{}", first.1);
    assert_eq!(first.1.matches(r#""code":"unused_mut""#).count(), 1, "{}", first.1);
    let _held = hold_first_slot(&scratch);
    let equal = drafted(draft(&scratch, "equal", path, warned));
    assert_eq!((equal.0, &equal.1, started(&equal.2, "app")), (Some(0), &first.1, 0));
    assert!(scratch.0.join("target/candidates/1/r").join(path).is_file());
    let clean = "fn main() {}\n";
    let pair = [
        draft(&scratch, "left", path, clean),
        draft(&scratch, "right", path, clean),
    ];
    let [left, right] = pair.map(drafted);
    assert_eq!((left.0, right.0, &left.1), (Some(0), Some(0), &right.1), "{}", left.1);
    assert_eq!(started(&left.2, "app") + started(&right.2, "app"), 2);
    let other = drafted(draft(&scratch, "other", path, "fn main() { println!(); }\n"));
    assert_eq!((other.0, started(&other.2, "app")), (Some(0), 2), "{}", other.1);
}

/// Contract: no key holds the path of the private copy of a draft, so a compile that observed that path serves its
/// copy alone. `named` holds the directory of the package, which `CARGO_MANIFEST_DIR` gives. `included` includes a
/// file below the working directory by its absolute path, as a template macro does. The request of `util` holds its
/// library and its test harness. The test holds the first slot, so the second draft has another copy. It passes,
/// starts both compiles of `util` again, and starts no compile of `derive`. Catches a second copy that takes a result
/// with the path of the first copy, and one that gets SR5038 for a file of the first copy. Oracle: the fixture, by
/// hand. Only macOS starts build-time code in a draft (`docs/guides/editors.md`).
#[cfg(target_os = "macos")]
#[test]
fn a_draft_compile_that_observed_its_private_copy_stays_with_that_copy() {
    let named = "let dir = std::env::var(\"CARGO_MANIFEST_DIR\").unwrap();\n    \
                 [\"pub const DATA: &str = \\\"\", dir.as_str(), \"\\\";\"].concat()";
    let included = "let dir = std::env::current_dir().unwrap();\n    \
                    [\"pub const DATA: &str = include_str!(\\\"\", dir.to_str().unwrap(), \
                    \"/util/data.txt\\\");\"].concat()";
    for (name, body) in [("editor-named-copy", named), ("editor-included-copy", included)] {
        let scratch = Scratch::new(name);
        let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
        scratch.write(
            "subrosa.toml",
            &root.replace("\"util\", \"app\"", "\"util\", \"app\", \"derive\""),
        );
        scratch.write(
            "util/subrosa.toml",
            "[package]\nname = \"util\"\n\n[deps]\nderive = true\n",
        );
        scratch.write("util/data.txt", "data\n");
        scratch.write(
            "derive/subrosa.toml",
            "[package]\nname = \"derive\"\n\n[crates.derive]\nkind = \"proc-macro\"\n",
        );
        let derive = format!(
            "#[proc_macro]\npub fn data(_: proc_macro::TokenStream) -> proc_macro::TokenStream {{\n    \
             {body}.parse().unwrap()\n}}\n"
        );
        scratch.write("derive/src/lib.rs", &derive);
        let (path, buffer) = ("util/src/lib.rs", "derive::data!();\n");
        let first = drafted(draft(&scratch, "first", path, buffer));
        assert_eq!(
            (first.0, started(&first.2, "util")),
            (Some(0), 2),
            "{name}: {}",
            first.1
        );
        let _held = hold_first_slot(&scratch);
        let second = drafted(draft(&scratch, "second", path, buffer));
        let starts = (started(&second.2, "util"), started(&second.2, "derive"));
        assert_eq!((second.0, &second.1, starts), (Some(0), &first.1, (2, 0)), "{name}");
    }
}

/// An external link to the edited file must refuse a draft. Equal bytes in a different file remain a valid input.
/// The fixture compares a hard link with a distinct file of equal bytes. Rejecting by content alone would
/// reject both.
#[test]
fn an_editor_draft_rejects_external_names_of_its_saved_document() {
    use std::{io::Write, process::Stdio};
    let scratch = Scratch::new("editor-document-alias");
    let outside = super::scratch::Scratch::new("editor-alias-outside").unwrap();
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    let saved = b"// saved bytes\nfn main() {}\n";
    let directory = scratch.0.join("app").join("src");
    let source = directory.join("main.rs");
    fs::write(&source, saved).unwrap();
    let hard = outside.join("second.rs");
    let independent = outside.join("other.rs");
    let parent = outside.join("source");
    fs::hard_link(&source, &hard).unwrap();
    fs::write(&independent, saved).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&directory, &parent).unwrap();
    #[cfg(windows)]
    {
        let output = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&parent)
            .arg(&directory)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    let request = format!(r#"{{"path":{:?},"version":7}}"#, source.to_str().unwrap());
    for (input, alias) in [(&hard, true), (&parent.join("main.rs"), true), (&independent, false)] {
        // The draft starts with 'c'. Only an actual read of the saved bytes satisfies the assertion.
        let buffer = format!(
            "const _: () = assert!(include_bytes!({:?})[0] == b'/');\nfn main() {{}}\n",
            input.to_str().unwrap()
        );
        let mut child = scratch
            .command(&["editor", "check", &request])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(buffer.as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let records: Vec<_> = stdout.lines().map(Json::parse).collect();
        let refused = records
            .iter()
            .any(|row| row.get("diagnostic").get("code") == &Json::Text("SR5038".into()));
        assert_eq!(
            (output.status.code(), refused),
            (Some(i32::from(alias)), alias),
            "{stdout}"
        );
        assert_eq!(records.last().unwrap().get("passed"), &Json::Bool(!alias));
    }
    assert_eq!(fs::read(&source).unwrap(), saved);
}

/// A generator can name its saved output by absolute path. A versioned check must protect that file.
/// A generator that handles the write error must still receive no verdict for the draft.
/// The fixture supplies the saved bytes and a generator that handles a failed write. The editor must still
/// report a refused verdict.
#[test]
fn a_versioned_editor_check_preserves_the_saved_generator_output() {
    let scratch = Scratch::new("editor-generated");
    let manifest = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &manifest.replace("\"util\", \"app\"", "\"app\""));
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    let file = scratch.0.join("app/src/main.rs");
    let saved = fs::read(&file).unwrap();
    let request = format!(
        r#"{{"path":"{}","version":7}}"#,
        file.display().to_string().replace('\\', r"\\")
    );
    scratch.write("target/draft.rs", "fn main() {}\n");
    let check = || {
        scratch
            .command(&["editor", "check", &request])
            .stdin(fs::File::open(scratch.0.join("target/draft.rs")).unwrap())
            .output()
            .unwrap()
    };
    let pure = check();
    let answer = String::from_utf8(pure.stdout).unwrap();
    assert_eq!(pure.status.code(), Some(0), "{answer}");
    let answer = Json::parse(&answer);
    assert_eq!(answer.get("type").text(), "editor-check");
    assert_eq!(answer.get("passed"), &Json::Bool(true));
    scratch.write(
        "app/build.rs",
        &format!(r#"fn main() {{ let _generated = std::fs::write({file:?}, "fn main() {{}}\n"); }}"#),
    );
    let output = check();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(fs::read(file).unwrap(), saved, "{stdout}");
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    let rows: Vec<_> = stdout.lines().map(Json::parse).collect();
    let [diagnostic, answer] = rows.as_slice() else {
        panic!("{stdout}")
    };
    assert_eq!(diagnostic.get("diagnostic").get("code").text(), "SR5038", "{stdout}");
    if !cfg!(target_os = "macos") {
        assert_eq!(
            diagnostic.get("diagnostic").get("message").text(),
            DRAFT_APP_REFUSAL,
            "{stdout}"
        );
    }
    assert_eq!(answer.get("type").text(), "editor-check");
    assert_eq!(answer.get("passed"), &Json::Bool(false));
}

const OPEN_SIBLING: &str = r#"std::fs::File::open("src/sibling").unwrap().metadata()"#;

/// A draft preserves native observations of unchanged inputs or refuses the verdict.
/// A private copy that loses a hard link must never report the resulting Rust error.
/// The fixture gives the sibling two names. The source assertion requires the resulting link count.
#[test]
fn an_unchanged_siblings_link_count_cannot_create_an_editor_error() {
    draft_link_count(if cfg!(windows) {
        OPEN_SIBLING
    } else {
        r#"std::fs::metadata("src/sibling")"#
    });
}

/// A Unix file descriptor gives the script the link count of its open file.
/// A private copy must never turn that count into a false Rust error.
/// The fixture gives the sibling two names. The open descriptor must report that count or the check must
/// refuse.
#[cfg(unix)]
#[test]
fn an_open_siblings_link_count_cannot_create_an_editor_error() {
    draft_link_count(OPEN_SIBLING);
}

fn draft_link_count(query: &str) {
    let scratch = Scratch::new("draft-link-count");
    let file = scratch.0.join("app/src/main.rs");
    let saved = "fn main() {}\n";
    let draft = "#[cfg(lost_link)] compile_error!(\"sibling lost a link\");\nfn main() {}\n";
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n");
    scratch.write("app/src/sibling", "same bytes");
    scratch.write("target/draft.rs", draft);
    fs::hard_link(scratch.0.join("app/src/sibling"), scratch.0.join("target/second-name")).unwrap();
    scratch.write(
        "app/build.rs",
        &r#"#![cfg_attr(windows, feature(windows_by_handle))]
fn main() {
    let metadata = QUERY.unwrap();
    #[cfg(unix)]
    let count = std::os::unix::fs::MetadataExt::nlink(&metadata);
    #[cfg(windows)]
    let count = std::os::windows::fs::MetadataExt::number_of_links(&metadata).unwrap();
    println!("cargo:rustc-check-cfg=cfg(lost_link)");
    if count != 2 { println!("cargo:rustc-cfg=lost_link"); }
}
"#
        .replace("QUERY", query),
    );
    scratch.write("app/src/main.rs", draft);
    assert_eq!(scratch.sr(&["check", "-p", "app"]).status.code(), Some(0));
    scratch.write("app/src/main.rs", saved);
    let request = format!(
        r#"{{"path":"{}","version":7}}"#,
        file.display().to_string().replace('\\', r"\\")
    );
    let output = scratch
        .command(&["editor", "check", &request])
        .stdin(fs::File::open(scratch.0.join("target/draft.rs")).unwrap())
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<_> = stdout.lines().map(Json::parse).collect();
    let (answer, reports) = rows.split_last().unwrap();
    assert_eq!(answer.get("type").text(), "editor-check");
    match output.status.code() {
        Some(0) => assert!(
            reports.is_empty() && answer.get("passed") == &Json::Bool(true),
            "{stdout}"
        ),
        Some(1) => {
            let [row] = reports else { panic!("{stdout}") };
            let diagnostic = row.get("diagnostic");
            assert_eq!(diagnostic.get("code").text(), "SR5038", "{stdout}");
            let cause = diagnostic.get("message").text();
            assert!(
                cause.contains("sibling") || !cfg!(target_os = "macos") && cause == DRAFT_APP_REFUSAL,
                "{stdout}"
            );
            assert_eq!(answer.get("passed"), &Json::Bool(false));
        }
        status => panic!("{status:?} {stdout}"),
    }
    assert_eq!(fs::read(file).unwrap(), saved.as_bytes());
}

/// The workspace of the editor tests: `app`, a binary that names `util` as `helper` and uses the proc
/// macro `derive`; `util`, a library whose build script writes `gen.rs` into `OUT_DIR`, gives the cfg `generated` and
/// the variable `GREETING`, and which tests with `testkit`.
pub(super) fn editor_scratch(name: &str) -> Scratch {
    let scratch = Scratch::new(name);
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &root.replace("\"util\", \"app\"", "\"util\", \"app\", \"testkit\", \"derive\""),
    );
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nhelper = { package = \"util\" }\nderive = true\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}\", helper::greet());\n}\n",
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[test-deps]\ntestkit = true\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\n\npub fn greet() -> &'static str {\n    \
         env!(\"GREETING\")\n}\n",
    );
    scratch.write(
        "util/build.rs",
        "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    std::fs::write(format!(\"{out}/gen.rs\"), \
         \"pub const N: u32 = 1;\\n\").unwrap();\n    println!(\"cargo::rustc-cfg=generated\");\n    \
         println!(\"cargo::rustc-check-cfg=cfg(generated)\");\n    println!(\"cargo::rustc-env=GREETING=hi\");\n}\n",
    );
    scratch.write("testkit/subrosa.toml", "[package]\nname = \"testkit\"\n");
    scratch.write("testkit/src/lib.rs", "pub fn kit() {}\n");
    scratch.write(
        "derive/subrosa.toml",
        "[package]\nname = \"derive\"\n\n[crates.derive]\nkind = \"proc-macro\"\n",
    );
    scratch.write(
        "derive/src/lib.rs",
        "#[proc_macro_derive(Nothing)]\npub fn nothing(_: proc_macro::TokenStream) -> proc_macro::TokenStream {\n    \
         proc_macro::TokenStream::new()\n}\n",
    );
    scratch
}

/// Contract: the project file of a file of `app` holds a crate for each crate of the
/// request, `app` and each member that a dependency entry names, also in `[test-deps]`: `app`, `derive`, `util` with
/// its test harness as one crate, its build script, and `testkit`. Each crate names each library that its compile links
/// by the name that its code uses, and its cfgs and variables, also those of a build-script run, with its `OUT_DIR`.
/// Each path keeps the root as the argument names it. A proc macro names its dynamic library. The `flycheck` runnable
/// checks the request of the manifest of `app`. After `sr check` of the same packages and kinds, the project runs no
/// process, and a second call prints the same bytes. Catches a dependency named by its package, a cfg or a variable of
/// a run left out, a second crate for one root module, a request of the member of the path alone, a root under its real
/// path, an `OUT_DIR` outside `include_dirs`, and the dynamic library of the test harness. Oracle: the fixture, read by
/// hand.
#[test]
fn sr_editor_project_names_what_each_compile_gets() {
    let scratch = editor_scratch("editor-project");
    let kinds = ["lib", "bin", "test", "bench", "example", "cdylib", "staticlib"];
    let mut check = vec!["check", "-p", "app", "-p", "derive", "-p", "testkit", "-p", "util"];
    for kind in kinds {
        check.extend(["--kind", kind]);
    }
    age(&scratch.0);
    assert_eq!(scratch.sr(&check).status.code(), Some(0));
    let trace = scratch.0.with_extension("trace.json");
    let main = scratch.0.join("app/src/main.rs").display().to_string();
    let argument = format!(r#"{{"path":"{}"}}"#, main.replace('\\', r"\\"));
    // The processes of a call, but the probe of Xcode on macOS (`/usr/bin/env`), which is no action.
    let project = |args: &[&str]| {
        let mut command = scratch.command(&[&["--trace", trace.to_str().unwrap()], args].concat());
        let output = command.output().unwrap();
        let text = fs::read_to_string(&trace).unwrap();
        let spans =
            text.matches("\"cat\":\"process\"").count() - text.matches("\"name\":\"env\",\"cat\":\"process\"").count();
        fs::remove_file(&trace).unwrap();
        (output.status.code(), String::from_utf8(output.stdout).unwrap(), spans)
    };
    let (code, stdout, spans) = project(&["editor", "project", &argument]);
    assert_eq!((code, spans), (Some(0), 0));
    let line = Json::parse(&stdout);
    // The path of `relative` with the separator of the host, as subrosa prints it.
    let path = |relative: &str| {
        (relative.split('/'))
            .fold(scratch.0.clone(), |path, part| path.join(part))
            .display()
            .to_string()
    };
    assert_eq!(
        (line.get("kind").text(), line.get("buildfile").text()),
        ("finished", path("app/subrosa.toml").as_str())
    );
    let crates = line.get("project").get("crates").items();
    let names: Vec<&str> = crates.iter().map(|krate| krate.get("display_name").text()).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, ["app", "build_script_build", "derive", "testkit", "util"]);
    let named = |name: &str| &crates[names.iter().position(|known| *known == name).unwrap()];
    // Each dependency as `<the crate that it names> as <the name that the code uses>`.
    let deps = |krate: &Json| {
        let mut deps: Vec<String> = (krate.get("deps").items().iter())
            .map(|dep| {
                let Json::Number(at) = dep.get("crate") else {
                    panic!("{dep:?}")
                };
                format!("{} as {}", names[usize::try_from(*at).unwrap()], dep.get("name").text())
            })
            .collect();
        deps.sort_unstable();
        deps
    };
    let (app, util, derive) = (named("app"), named("util"), named("derive"));
    assert_eq!(deps(app), ["derive as derive", "util as helper"]);
    assert_eq!(deps(util), ["testkit as testkit"]);
    assert_eq!(
        (
            app.get("root_module").text(),
            util.get("root_module").text(),
            util.get("cfg").texts(),
            util.get("env").get("GREETING").text(),
        ),
        (
            path("app/src/main.rs").as_str(),
            path("util/src/lib.rs").as_str(),
            vec!["generated", "test"],
            "hi"
        )
    );
    let out = util.get("env").get("OUT_DIR").text();
    assert!(Path::new(out).join("gen.rs").is_file(), "{out}");
    let include = util.get("source").get("include_dirs").texts();
    assert!(
        include.contains(&out) && include.contains(&path("util").as_str()),
        "{include:?}"
    );
    let dylib = derive.get("proc_macro_dylib_path").text();
    assert!(
        dylib.ends_with(std::env::consts::DLL_EXTENSION) && Path::new(dylib).is_file(),
        "{dylib}"
    );
    let flycheck = &line.get("project").get("runnables").items()[0];
    assert_eq!(
        (flycheck.get("kind").text(), flycheck.get("args").texts()),
        ("flycheck", vec!["editor", "check", path("app/subrosa.toml").as_str()])
    );
    assert_eq!(project(&["editor", "project", &argument]), (Some(0), stdout, 0));
}

/// Contract: an error in the code of a member leaves the project file, because the
/// project runs only the build-script runs and the proc-macro compiles. A build script that fails leaves its crate
/// without its `OUT_DIR`, with SR5009 on standard error, and the next call runs it again. A path that no package holds
/// is one `error` line with SR4003 (exit 1), and an argument that is no object of rust-analyzer one with SR0004 (exit 2).
/// Catches a whole check before the project file, a failed run that blocks the project or that the next call keeps,
/// and a failure that writes no `error` line or a second line. Oracle: `crates/rust-analyzer/src/discover.rs`, and the
/// fixture.
#[test]
fn an_error_in_a_member_leaves_the_editor_project() {
    let scratch = editor_scratch("editor-error");
    scratch.write("app/src/main.rs", "fn main() {\n    let _: u32 = \"text\";\n}\n");
    let build = fs::read_to_string(scratch.0.join("util/build.rs")).unwrap();
    scratch.write(
        "util/build.rs",
        &build.replace("fn main() {\n", "fn main() {\n    std::process::exit(1);\n"),
    );
    let trace = scratch.0.with_extension("trace.json");
    let project = |argument: &str| {
        let mut command = scratch.command(&["--trace", trace.to_str().unwrap(), "editor", "project", argument]);
        let output = command.output().unwrap();
        let spans = fs::read_to_string(&trace)
            .unwrap()
            .matches("\"cat\":\"process\"")
            .count();
        fs::remove_file(&trace).unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        (
            output.status.code(),
            stdout,
            String::from_utf8(output.stderr).unwrap(),
            spans,
        )
    };
    let main = scratch.0.join("app/src/main.rs").display().to_string();
    for turn in ["cold", "again"] {
        let (code, stdout, stderr, spans) = project(&main);
        let line = Json::parse(&stdout);
        let crates = line.get("project").get("crates").items();
        let util = crates
            .iter()
            .find(|krate| krate.get("display_name").text() == "util")
            .unwrap();
        assert_eq!(
            (
                code,
                stdout.lines().count(),
                line.get("kind").text(),
                util.get("env").get("OUT_DIR")
            ),
            (Some(0), 1, "finished", &Json::Null),
            "{turn}: {stderr}"
        );
        assert!(stderr.contains("error[SR5009]"), "{turn}: {stderr}");
        assert!(spans > 0, "{turn}: the build script did not run");
    }
    let (code, stdout, _, _) = project(&scratch.0.display().to_string());
    let line = Json::parse(&stdout);
    assert_eq!(
        (code, stdout.lines().count(), line.get("kind").text()),
        (Some(1), 1, "error")
    );
    assert!(
        line.get("error")
            .text()
            .starts_with("error[SR4003]: no package of the project holds"),
        "{stdout}"
    );
    let (code, stdout, _, _) = project(r#"{"path":"#);
    assert_eq!(
        (code, Json::parse(&stdout).get("error").text().get(..14)),
        (Some(2), Some("error[SR0004]:"))
    );
}

/// Contract: `sr why rebuild <crate>` uses the last build. Reports each action's
/// outcome and run reason as human lines or `rebuild` records. A crate with no action in it is SR5008. Catches an
/// answer from an older build, a reason of another action, and a lost or extra field. Oracle: after an edit of `app`,
/// the last build compiles `app` alone, because of that file, and `util` takes its earlier result.
#[test]
fn why_rebuild_answers_from_the_last_build() {
    let scratch = Scratch::new("why-rebuild");
    scratch.sr(&["build"]);
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}!\", util::greet());\n}\n",
    );
    scratch.sr(&["build"]);
    let why = |args: &[&str]| String::from_utf8(scratch.sr(args).stdout).unwrap();
    assert_eq!(
        why(&["why", "rebuild", "app"]),
        "app, action 1: ran, because the file `app/src/main.rs` changed\n"
    );
    assert_eq!(
        why(&["why", "rebuild", "util"]),
        "util, action 0: took its earlier result\n"
    );
    assert_eq!(
        why(&["why", "rebuild", "app", "--format", "json"]),
        "{\"type\":\"rebuild\",\"crate\":\"app\",\"action\":1,\"end\":\"ran\",\"reason\":\"file\",\
         \"input\":\"app/src/main.rs\"}\n"
    );
    let none = String::from_utf8(scratch.sr(&["why", "rebuild", "nothing"]).stderr).unwrap();
    assert!(
        none.starts_with("error[SR5008]: the last build has no action of the crate `nothing`\n"),
        "{none}"
    );
}

/// Contract: `sr build` keeps going past a failure, and `sr build --fail-fast` starts no action after
/// the first failure. The scheduler tests prove the rule. This test proves that the command line gives it the option.
/// Catches a parse that ignores the option, or that reads another option as `--fail-fast`.
/// Oracle: the two crates fail on their own, with equal weights, and one token runs them in plan order.
#[test]
fn fail_fast_starts_no_action_after_the_first_failure() {
    let scratch = Scratch::new("fail-fast");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"util\", \"app\"", "\"bad1\", \"bad2\""));
    for name in ["bad1", "bad2"] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "pub fn bad() -> u32 {\n    \"x\"\n}\n");
    }
    for (args, failed) in [
        (&["build", "--set", "jobs=1"][..], "2 crates had errors (bad1, bad2)"),
        (
            &["build", "--set", "jobs=1", "--fail-fast"][..],
            "1 crate had errors (bad1)",
        ),
    ] {
        let stderr = String::from_utf8(scratch.sr(args).stderr).unwrap();
        let summary = format!("error[SR5003]: build failed · {failed}\nRun `sr explain SR5003` for the explanation.\n");
        assert!(stderr.ends_with(&summary), "{stderr}");
    }
}

/// The waits for the machine that another test of the checkout or the host can cause. The fixtures of a checkout share
/// one admission root, so another fixture can hold the CPU slots of its service. The room of its service is the memory
/// that the host has free, which other processes of the host take, and the host can be under pressure. A bench that
/// holds the whole machine takes the machine lease of the checkout alone, so no test waits for it.
const MACHINE_WAITS: [&str; 3] = ["cpu", "memory", "pressure"];

/// Contract: with `--format json`, a build writes one `actions` record, then
/// one `event` record for each event, schema v1, before its `build` record. Each record names the operation, its
/// generation, its sequence, and the attempt of its action. A wait
/// and an end name their reason, and an end names the microseconds that its process ran. The metadata of a library
/// comes between its start and its end. Catches a lost, reordered, or late record, and a lost or extra field. Oracle:
/// `app` depends on `util`. With one token, each action waits for its lane and token, starts, then ends. `app`
/// follows `util`. Only the library `util` has metadata. Each sequence is one more than the one before. Another test of
/// the checkout or the host can make a compile of the fixture wait for the machine ([`MACHINE_WAITS`]): the oracle takes
/// such a wait of `util` or `app` only before the start of that action.
#[test]
fn a_json_build_writes_each_event_before_its_result() {
    let scratch = Scratch::new("events");
    let stdout = String::from_utf8(scratch.sr(&["build", "--format", "json", "--set", "jobs=1"]).stdout).unwrap();
    let operation = stdout
        .split("\"operation\":\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let mut expected = vec![format!(
        r#"{{"type":"actions","operation":"{operation}","generation":1,"crates":["util","app"]}}"#
    )];
    for (action, name) in ["util", "app"].into_iter().enumerate() {
        let metadata = (name == "util").then_some(r#""event":"metadata","action":A,"attempt":1,"crate":"C""#);
        // An action waits for the lane, takes its claim, and waits for the lane again to check the store under it.
        let events = [
            r#""event":"wait","action":A,"attempt":1,"crate":"C","reason":"lane""#,
            r#""event":"wait","action":A,"attempt":1,"crate":"C","reason":"claim""#,
            r#""event":"wait","action":A,"attempt":1,"crate":"C","reason":"lane""#,
            r#""event":"wait","action":A,"attempt":1,"crate":"C","reason":"token""#,
            r#""event":"start","action":A,"attempt":1,"crate":"C""#,
        ];
        let end = r#""event":"end","action":A,"attempt":1,"crate":"C","reason":"ran","duration":D"#;
        for event in events.into_iter().chain(metadata).chain([end]) {
            let event = event.replace('A', &action.to_string()).replace('C', name);
            expected.push(format!(
                r#"{{"type":"event","operation":"{operation}","generation":1,"sequence":S,{event}}}"#
            ));
        }
    }
    expected.push(r#"{"type":"build","profile":"dev","compiled":2,"reused":0,"failed":[]}"#.to_owned());
    // `a_build_copies_its_final_files_into_target` checks the records of the final artifacts.
    let lines: Vec<String> = (stdout.lines())
        .filter(|line| !line.starts_with(r#"{"type":"artifact","#))
        // `a_fresh_resolve_reports_its_time` checks the record of the resolve that the plan runs first.
        .filter(|line| !line.starts_with(r#"{"type":"resolve","#))
        .map(|line| match line.split_once(r#""duration":"#) {
            Some((head, micros)) => {
                assert!(micros.trim_end_matches('}').parse::<u64>().unwrap() > 0, "{line}");
                format!("{head}\"duration\":D}}")
            }
            None => line.to_owned(),
        })
        .collect();
    let mut kept = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let Some((head, rest)) = line.split_once(r#""sequence":"#) else {
            kept.push(line.clone());
            continue;
        };
        let (sequence, event) = rest.split_once(',').unwrap();
        assert_eq!(sequence.parse::<usize>().unwrap(), at - 1, "{stdout}");
        let machine = ["util", "app"].into_iter().enumerate().find(|(action, name)| {
            let wait = format!(r#""event":"wait","action":{action},"attempt":1,"crate":"{name}","reason":""#);
            (MACHINE_WAITS.iter()).any(|reason| event == format!("{wait}{reason}\"}}"))
        });
        match machine {
            Some((action, name)) => {
                let start = format!(r#","event":"start","action":{action},"attempt":1,"crate":"{name}"}}"#);
                assert!(lines[at..].iter().any(|later| later.ends_with(&start)), "{stdout}");
            }
            None => kept.push(format!("{head}\"sequence\":S,{event}")),
        }
    }
    assert_eq!(kept, expected);
}

/// Contract: terminal live lines count completed actions. They name each
/// running action's crate. Its thread sends a `working` report with the verb as its message when the line first
/// draws, and again only when the whole percent changes. A percent needs recorded durations. The last report is
/// `done` or `error`, with the summary line as its message. JSON mode draws nothing on the terminal. Catches live
/// lines without actions, per-frame reports, percentages without recorded durations, and missing or incorrect final
/// reports. Also catches live lines in JSON mode. Oracle: `slow` evaluates a constant for about a second, and `fast`
/// ends at once, so 100 ms frames show `Building  1/2  slow` with the palette accent. The second build has recorded durations, and
/// `fast` fails in it. The messages are base64 by hand: `Building` and `build failed · 1 crate had errors (fast)`.
#[cfg(unix)]
#[test]
fn a_build_on_a_terminal_shows_its_actions_and_its_status() {
    use std::io::Read;

    let scratch = Scratch::new("terminal");
    let slow = "#![allow(long_running_const_eval)]\n\npub const SLOW: u64 = {\n    let (mut sum, mut i) = (0u64, 0u64);\n    \
                while i < 400_000 {\n        sum = sum.wrapping_add(i);\n        i += 1;\n    }\n    sum\n};\n";
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"util\", \"app\"", "\"slow\", \"fast\""));
    scratch.write("slow/subrosa.toml", "[package]\nname = \"slow\"\n");
    scratch.write("slow/src/lib.rs", slow);
    scratch.write("fast/subrosa.toml", "[package]\nname = \"fast\"\n");
    scratch.write("fast/src/lib.rs", "pub fn fast() {}\n");
    let on_terminal = |args: &[&str]| {
        let (mut controller, terminal) = terminal::open();
        let mut child = scratch
            .command(args)
            .env("COLORTERM", "truecolor")
            .stderr(terminal)
            .spawn()
            .unwrap();
        let mut shown = Vec::new();
        // The terminal reports an error once `sr` closes it.
        drop(controller.read_to_end(&mut shown));
        child.wait().unwrap();
        let shown = String::from_utf8(shown).unwrap();
        let reports: Vec<String> = (shown.split("\x1b]7501;").skip(1))
            .map(|report| report.split('\x07').next().unwrap().to_owned())
            .collect();
        (shown, reports)
    };
    let (shown, reports) = on_terminal(&["build", "--set", "jobs=2"]);
    let frames: Vec<&str> = (shown.split("\r\x1b[2K"))
        .filter_map(|frame| frame.strip_prefix("\x1b[1;38;2;10;10;10;48;2;64;116;251mBuilding\x1b[0m"))
        .collect();
    assert!(
        frames
            .iter()
            .any(|frame| frame.split('\x1b').next() == Some("  1/2  slow")),
        "{frames:?}"
    );
    assert_eq!(reports[0], "state=working:msg=QnVpbGRpbmc=:app=sr");
    assert_eq!(reports.len(), 2, "{reports:?}");
    assert!(reports[1].starts_with("state=done:msg="), "{reports:?}");
    // Each edit changes the constant, so an incremental compile evaluates it again.
    scratch.write("slow/src/lib.rs", &slow.replace("400_000", "400_001"));
    scratch.write("fast/src/lib.rs", "pub fn fast() -> u32 {\n    \"x\"\n}\n");
    let (_, reports) = on_terminal(&["build", "--set", "jobs=2"]);
    let (working, last) = reports.split_at(reports.len() - 1);
    assert_eq!(
        last,
        ["state=error:msg=YnVpbGQgZmFpbGVkIMK3IDEgY3JhdGUgaGFkIGVycm9ycyAoZmFzdCk=:app=sr"]
    );
    for pair in working.windows(2) {
        assert_ne!(pair[0], pair[1]);
    }
    for report in working {
        let (state, rest) = report.split_once(":progress=").unwrap();
        let (percent, message) = rest.split_once(':').unwrap();
        assert!(percent.parse::<u64>().unwrap() <= 100, "{report}");
        assert_eq!((state, message), ("state=working", "msg=QnVpbGRpbmc=:app=sr"));
    }
    // JSON mode draws nothing on the terminal, also when the build takes far longer than the first frame.
    scratch.write("slow/src/lib.rs", &slow.replace("400_000", "400_002"));
    let (shown, reports) = on_terminal(&["build", "--set", "jobs=2", "--format", "json"]);
    assert_eq!((shown.as_str(), reports.len()), ("", 0));
}

/// A build still answers if its event directory has no available log number.
/// Catches a panic or a stale answer from `sr query timings` after the newest build fails to save its log.
/// Oracle: the fixture puts the largest u64 filename in the log directory, which exhausts the number range.
#[test]
fn an_exhausted_event_log_keeps_the_build_result_and_reports_the_missing_log() {
    let scratch = Scratch::new("events-exhausted");
    assert_eq!(scratch.sr(&["build"]).status.code(), Some(0));
    let logs = entries(&scratch.0.join("store/state"))[0].join("events");
    let last = logs.join("18446744073709551615");
    fs::rename(logs.join("1"), &last).unwrap();
    let saved = fs::read(&last).unwrap();
    scratch.write("app/src/main.rs", "fn main() { println!(\"new\"); }\n");
    let built = scratch.sr(&["build"]);
    let stderr = String::from_utf8(built.stderr).unwrap();
    assert_eq!(built.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("warning[SR5006]") && stderr.contains("event log numbers are exhausted"),
        "{stderr}"
    );
    assert_eq!(fs::read(&last).unwrap(), saved);
    let timings = scratch.sr(&["query", "timings"]);
    let stderr = String::from_utf8(timings.stderr).unwrap();
    assert_eq!(timings.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.starts_with("error[SR5007]: the newest build of this workspace left no event log\n"),
        "{stderr}"
    );
}

/// Contract: `sr query timings` reads the newest workspace event log. Gives a human table or
/// one JSON record per table line. The slowest action of a library also gives its code generation: the time after its
/// metadata, as a share in the table. With no log, it is SR5007. Catches answers without logs, logs from other
/// workspaces or older builds, misplaced records, and missing or incorrect code-generation times. Oracle: one token,
/// and `app` needs `util`, so the critical path is `util`, then `app`. Both actions wait once for the lane and once
/// for a token. Neither waits for producers. Both run on the one token, whose share of the build the JSON record gives
/// by hand. After an edit of `app`, the newest build compiles `app` alone. Another test of the checkout or the host can
/// make a compile of the fixture wait for the machine ([`MACHINE_WAITS`]): the oracle takes the row of each such wait,
/// and not its count.
#[test]
fn timings_answer_from_the_last_build() {
    let scratch = Scratch::new("timings");
    let none = String::from_utf8(scratch.sr(&["query", "timings"]).stderr).unwrap();
    assert!(
        none.starts_with("error[SR5007]: no build of this workspace has an event log\n"),
        "{none}"
    );
    scratch.sr(&["build", "--set", "jobs=1"]);
    let table = String::from_utf8(scratch.sr(&["query", "timings"]).stdout).unwrap();
    let lines: Vec<&str> = table.lines().collect();
    assert!(
        lines[0].ends_with(" on 1 token · 2 compiled, 0 reused, 0 failed, 0 skipped"),
        "{table}"
    );
    assert_eq!((lines[2], lines[5]), ("Critical path", ""), "{table}");
    assert!(
        lines[3].starts_with("  util ") && lines[4].starts_with("  app "),
        "{table}"
    );
    let json = String::from_utf8(scratch.sr(&["query", "timings", "--format", "json"]).stdout).unwrap();
    let field = |line: &str, key: &str| {
        let (_, value) = line.split_once(&format!("\"{key}\":")).unwrap();
        value.split([',', '}']).next().unwrap().trim_matches('"').to_owned()
    };
    let records: Vec<(String, String)> = (json.lines())
        .map(|line| {
            let kind = field(line, "type");
            let detail = match kind.as_str() {
                "timings" => ["tokens", "compiled", "reused", "failed", "skipped"]
                    .map(|key| field(line, key))
                    .join(" "),
                "critical" | "slowest" => field(line, "crate"),
                "wait" => match field(line, "reason") {
                    reason if MACHINE_WAITS.contains(&reason.as_str()) => reason,
                    reason => format!("{reason} {}", field(line, "count")),
                },
                _ => format!("{} {}", field(line, "token"), field(line, "busy")),
            };
            (kind, detail)
        })
        .collect();
    let slowest: Vec<&str> = (records.iter())
        .filter(|(kind, _)| kind == "slowest")
        .map(|(_, name)| name.as_str())
        .collect();
    assert!(slowest == ["util", "app"] || slowest == ["app", "util"], "{json}");
    // The library `util` has metadata, so its record gives the time after it, its code generation, and so does its line.
    let slow = |name: &str| {
        let line = (json.lines()).find(|line| {
            line.contains(r#""type":"slowest","action":"#) && line.contains(&format!(r#""crate":"{name}""#))
        });
        line.unwrap()
    };
    let (ran, codegen) = (field(slow("util"), "duration"), field(slow("util"), "codegen"));
    let (ran, codegen) = (ran.parse::<u64>().unwrap(), codegen.parse::<u64>().unwrap());
    assert!(codegen <= ran && !slow("app").contains("codegen"), "{json}");
    let share = format!(" codegen {}%", codegen * 100 / ran);
    assert!(
        table
            .lines()
            .any(|line| line.starts_with("  util ") && line.ends_with(&share)),
        "{table}"
    );
    let others: Vec<(&str, &str)> = (records.iter())
        .filter(|(kind, _)| kind != "slowest")
        .map(|(kind, detail)| (kind.as_str(), detail.as_str()))
        .collect();
    let (token, busy) = others[11].1.split_once(' ').unwrap();
    let expected = [
        ("timings", "1 2 0 0 0"),
        ("critical", "util"),
        ("critical", "app"),
        ("wait", "lane 4"),
        ("wait", "token 2"),
        ("wait", "producer 0"),
        ("wait", "claim 2"),
        ("wait", "cpu"),
        ("wait", "memory"),
        ("wait", "pressure"),
        ("wait", "exclusive 0"),
        ("token", others[11].1),
    ];
    assert_eq!((others.as_slice(), token), (expected.as_slice(), "1"), "{json}");
    // The table gives the busy share of each token in whole percent of the build.
    let (busy, wall) = (
        busy.parse::<u64>().unwrap(),
        field(json.lines().next().unwrap(), "wall").parse::<u64>().unwrap(),
    );
    let share = format!(" busy, {}% of the build", busy * 100 / wall);
    assert!(
        table
            .lines()
            .any(|line| line.starts_with("  token 1 ") && line.ends_with(&share)),
        "{table}"
    );
    assert_eq!(records[3].0, "slowest", "{json}");
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}!\", util::greet());\n}\n",
    );
    scratch.sr(&["build", "--set", "jobs=1"]);
    let table = String::from_utf8(scratch.sr(&["query", "timings"]).stdout).unwrap();
    assert!(
        table
            .lines()
            .next()
            .unwrap()
            .ends_with(" · 1 compiled, 1 reused, 0 failed, 0 skipped"),
        "{table}"
    );
}

/// Contract: a build script that changes the directory that it observes
/// changes its input while it runs. A new file, a file that becomes a directory, and a missing directory that it
/// creates are changes. The build goes on and warns with SR5012, which names a path in the directory and the crate. The
/// script made each change itself, so the build mixes no two states of its inputs and passes. A run that
/// writes a file again through a rename, with the same bytes, reads the same input and gets no warning. Runs write
/// inside their packages, outside output directories, so results remain local. Workspaces reuse
/// results while inputs and written files still match. The compile of the library takes its earlier result. Catches
/// unchecked post-run directories, results retained under changed trees, lost warnings, and known listings not reread.
/// Catches file-to-directory changes without warnings or with failures, and a build that fails for a change of its own
/// run. Also catches missed new directories and package-writing runs unable to retain workspace results. Oracle: by
/// hand. The script acts by the
/// number of entries in `data`. It adds the next file at one and two, writes `0` again at three, and makes `0` a
/// directory at four. It creates `data` when it is missing.
#[test]
fn a_build_script_that_changes_its_input_keeps_no_result() {
    let scratch = Scratch::new("drift");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"util\", \"app\"", "\"util\""));
    scratch.write("util/data/0", "");
    scratch.write(
        "util/build.rs",
        "use std::fs;\n\nfn main() {\n    println!(\"cargo::rerun-if-changed=data\");\n    \
         fs::create_dir_all(\"data\").unwrap();\n    match fs::read_dir(\"data\").unwrap().count() {\n        \
         0 => {}\n        3 => {\n            fs::write(\"data/new\", \"\").unwrap();\n            \
         fs::rename(\"data/new\", \"data/0\").unwrap();\n        }\n        4 => {\n            \
         fs::remove_file(\"data/0\").unwrap();\n            fs::create_dir(\"data/0\").unwrap();\n        }\n        \
         next => fs::write(format!(\"data/{next}\"), \"\").unwrap(),\n    }\n}\n",
    );
    // Runs a build, and checks its summary and whether the run changed its input.
    let build = |compiled: &str, changed: bool| {
        let output = scratch.sr(&["build"]);
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        let warning = stderr.lines().find(|line| line.starts_with("warning[SR5012]: `"));
        assert_eq!(warning.is_some(), changed, "{stderr}");
        if let Some(warning) = warning {
            assert!(
                warning.ends_with("` changed while the build script of `util` ran"),
                "{stderr}"
            );
            assert!(warning.starts_with("warning[SR5012]: `util/data"), "{warning}");
        }
        assert!(
            summary_of(&stderr).contains(&format!("profile=dev · {compiled}\n")),
            "{stderr}"
        );
    };
    build("3 compiled, 0 reused", true);
    build("1 compiled, 2 reused", true);
    build("1 compiled, 2 reused", false);
    build("0 compiled, 3 reused", false);
    scratch.write("util/data/3", "");
    build("1 compiled, 2 reused", true);
    fs::remove_dir_all(scratch.0.join("util/data")).unwrap();
    build("1 compiled, 2 reused", true);
}

/// Contract: a build prints what a clean build prints after another worktree takes the place of its own, and
/// after a kill or an interrupt stops a build while its build script runs. A stopped build saves no state, and the next
/// build loads the state of the build before it. Catches stamps of a replaced worktree that verify its files by their
/// sizes and modification times, and a stopped build that saves its state or keeps a result. Oracle: literal programs,
/// one greeting of two letters for each version of `util`, by hand. The new worktree takes the sizes and the
/// modification times of the old one, so each file differs only in its identity and its change time. A test of the
/// engine covers a file that differs only in its identity. The state file keeps each byte across a stopped build.
/// Windows sends no interrupt to another process, so there a kill stops the one build.
#[test]
fn a_build_after_a_replaced_worktree_or_a_stopped_build_prints_what_a_clean_build_prints() {
    let scratch = Scratch::new("replaced");
    let (root, go, started) = (scratch.0.join("wt"), scratch.0.join("go"), scratch.0.join("started"));
    fs::write(&go, "").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    // Writes the workspace with the greeting `word` into `dir`, each file at the time `old`. The build script of `util`
    // reads the library, so it runs again after each edit of it. It marks its start, then waits until `go` exists.
    let workspace = |dir: &Path, word: &str| {
        let pin = pinned::channel();
        let script = format!(
            "fn main() {{\n    std::fs::read(\"src/lib.rs\").unwrap();\n    std::fs::write({started:?}, \"\").unwrap();\n    \
             let start = std::time::Instant::now();\n    while !std::path::Path::new({go:?}).exists() {{\n        assert!(start.elapsed().as_secs() < 300, \"the test did not release the fixture\");\n        \
             std::thread::sleep(std::time::Duration::from_millis(10));\n    }}\n}}\n"
        );
        let files = [
            (
                "subrosa.toml",
                format!("[workspace]\nmembers = [\"util\", \"app\"]\n\n[toolchain]\nchannel = \"{pin}\"\n"),
            ),
            ("util/subrosa.toml", "[package]\nname = \"util\"\n".to_owned()),
            ("util/build.rs", script),
            (
                "util/src/lib.rs",
                format!("pub fn greet() -> &'static str {{\n    \"{word}\"\n}}\n"),
            ),
            (
                "app/subrosa.toml",
                "[package]\nname = \"app\"\n\n[deps]\nutil = true\n".to_owned(),
            ),
            (
                "app/src/main.rs",
                "fn main() {\n    println!(\"{}\", util::greet());\n}\n".to_owned(),
            ),
        ];
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
    };
    // A nested build that waits with no end, as for the machine behind the run that holds this test, ends in 300 s and
    // fails the test.
    let build = || {
        let output = bounded(scratch.command(&["build"]).current_dir(&root));
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let app = root
        .join("target/debug")
        .join(format!("app{}", std::env::consts::EXE_SUFFIX));
    let printed = || String::from_utf8(Command::new(&app).output().unwrap().stdout).unwrap();
    workspace(&root, "hi");
    build();
    assert_eq!(printed(), "hi\n");
    let next = scratch.0.join("next");
    workspace(&next, "yo");
    fs::remove_dir_all(&root).unwrap();
    fs::rename(&next, &root).unwrap();
    build();
    assert_eq!(printed(), "yo\n");
    // The bytes of the one state file of the store.
    let state = || {
        let dirs = fs::read_dir(scratch.0.join("store/state")).unwrap().flatten();
        let files = dirs.flat_map(|dir| fs::read_dir(dir.path()).unwrap().flatten());
        let mut states = files.filter(|file| {
            let name = file.file_name().to_string_lossy().into_owned();
            name.starts_with("state-") && !name.contains('.')
        });
        let state = fs::read(states.next().unwrap().path()).unwrap();
        assert!(states.next().is_none());
        state
    };
    let stops: &[(&str, &str)] = if cfg!(windows) {
        &[("ok", "KILL")]
    } else {
        &[("ok", "KILL"), ("up", "INT")]
    };
    for &(word, signal) in stops {
        let lib = format!("pub fn greet() -> &'static str {{\n    \"{word}\"\n}}\n");
        fs::write(root.join("util/src/lib.rs"), lib).unwrap();
        fs::remove_file(&go).unwrap();
        fs::remove_file(&started).unwrap();
        let before = state();
        let mut command = scratch.command(&["build"]);
        let log = scratch.0.join("stopped.log");
        let mut child = (command.current_dir(&root))
            .stdout(std::process::Stdio::null())
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        await_file(&started, &mut child, &log);
        match signal {
            "KILL" => child.kill().unwrap(),
            _ => {
                let sent = Command::new("kill")
                    .args(["-s", signal])
                    .arg(child.id().to_string())
                    .status();
                assert!(sent.unwrap().success());
            }
        }
        let stopped = exit_of(child, format_args!("`sr build` after SIG{signal}"));
        // On Unix, an interrupt ends subrosa by its signal. Windows kills the one build.
        #[cfg(unix)]
        assert!(
            signal == "KILL" || std::os::unix::process::ExitStatusExt::signal(&stopped) == Some(libc::SIGINT),
            "{stopped:?}"
        );
        #[cfg(windows)]
        assert!(!stopped.success(), "{stopped:?}");
        fs::write(&go, "").unwrap();
        assert!(state() == before, "a stopped build saved its state");
        build();
        assert_eq!(printed(), format!("{word}\n"));
    }
}
