//! Edit sets, candidates, and `sr fix`.

use super::Scratch;
use super::await_file;
use super::coded;
use super::diagnostics_of;
use super::doc_events;
use super::doc_step;
use super::edit_line;
#[cfg(unix)]
use super::exit_of;
use super::json::Json;
use super::keys;
use super::link_dir;
use super::manifest;
use super::pinned;
use super::records;
use super::sources::{registry_line, registry_tree};
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;

/// A library client without a CLI start helper preserves the saved workspace and refuses the draft generator.
/// The start helper installs the write rule of macOS and of Linux, so the check of a rename refuses the generator too.
/// On Windows the tracer keeps the rule, so that check runs the generator, and refuses its write.
/// The CLI tests start separate processes, so their linker registrations cannot reach this library client.
#[test]
fn a_library_draft_protects_saved_generator_output() {
    use subrosa::{
        diagnostic::Diagnostic,
        ops::{edit::Purpose, query::Request},
        sys::rt,
    };

    let pin = pinned::channel();
    let scratch = super::scratch::Scratch::new("library-draft").unwrap();
    let manifest = format!("[package]\nname = \"app\"\n\n[toolchain]\nchannel = \"{pin}\"\n");
    fs::write(scratch.join("subrosa.toml"), manifest).unwrap();
    fs::create_dir(scratch.join("src")).unwrap();
    let path = "src/lib.rs";
    let saved = "pub const VALUE: u8 = 1;\n";
    fs::write(scratch.join(path), saved).unwrap();
    let output = scratch.join("generated.txt");
    fs::write(
        scratch.join("build.rs"),
        format!("fn main() {{ std::fs::write({output:?}, \"built\").unwrap(); }}"),
    )
    .unwrap();
    let mut set = pinned::keys(pin, pinned::sysroot()).to_vec();
    set.push(("store".to_owned(), scratch.join("store").display().to_string()));
    // On Windows, the link of the generator needs the `LIB` of the process.
    let env = subrosa::engine::inputs::Variables::of_process();
    let request = Request {
        start: &scratch,
        env: &env,
        set: &set,
        explain: true,
        counts: &Default::default(),
        locked: false,
        held: None,
        worker: Default::default(),
        verify_reuse: false,
    };
    let edit = subrosa::format::edits::Edit {
        path: path.to_owned(),
        base: Some(subrosa::digest::Sha256::of(saved.as_bytes())),
        content: Some("pub const VALUE: u8 = 2;\n".to_owned()),
    };
    let refused = |purpose| {
        let answer = rt::Runtime::new().unwrap().run(async |runtime| {
            subrosa::ops::edit::candidate(
                runtime,
                &request,
                (
                    &subrosa::plan::Request::default(),
                    subrosa::toolchain::Mode::Check,
                    None,
                ),
                (vec![edit.clone()], purpose),
                (false, None),
            )
            .await
        });
        assert!(!output.exists(), "the draft wrote its generated file");
        assert_eq!(fs::read(scratch.join(path)).unwrap(), saved.as_bytes());
        answer.result.unwrap_err()
    };
    let unprotected = [Diagnostic::error(
        "SR5038",
        "this host cannot isolate writes for the draft of package `app`",
    )
    .help("save the document and run `sr check`")];
    assert_eq!(refused(Purpose::Check), unprotected);
    let rename = refused(Purpose::Rename);
    match cfg!(windows) {
        true => assert_eq!(
            rename[0].message,
            format!("the private check could not write `{}`", output.display())
        ),
        false => assert_eq!(rename, unprotected),
    }
}

/// Asserts that `output` is the refusal of a draft on a host that cannot protect its saved files. Only macOS keeps the
/// saved workspace read-only to the code of the user. Each other host starts no build script, no link, and no native
/// test of a draft (owner, 2026-11-27), but for the check of a rename in an editor (owner, 2026-12-22). Its command
/// exits with 1, gives SR5038 as its one error, and gives no verdict.
/// The error names `package`, whose build-time code the draft must start, or the test runner for `None`. `output`
/// holds JSON records on its standard output, or human text on its standard error. The caller then checks that each
/// saved file kept its bytes.
fn assert_refused(output: &Output, package: Option<&str>) {
    let message = match package {
        Some(package) => format!("this host cannot isolate writes for the draft of package `{package}`"),
        None => "the draft test runner cannot protect the saved workspace".to_owned(),
    };
    let (stdout, stderr) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let recorded = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .filter(|record| record.get("severity").text() == "error")
        .map(|record| format!("error[{}]: {}", record.get("code").text(), record.get("message").text()));
    let printed = stderr
        .lines()
        .filter(|line| line.starts_with("error"))
        .map(str::to_owned);
    let errors: Vec<String> = recorded.chain(printed).collect();
    assert_eq!(
        (output.status.code(), errors),
        (Some(1), vec![format!("error[SR5038]: {message}")]),
        "{stdout}\n{stderr}"
    );
    let verdict =
        !records(&stdout, "candidate").is_empty() || stderr.lines().any(|line| line.starts_with("Candidate "));
    assert!(!verdict, "{stdout}\n{stderr}");
}

/// A candidate can edit an executable generator. The checked and accepted files keep its access rules. A host that
/// starts no build script of a draft refuses the candidate, and the generator keeps its bytes ([`assert_refused`]).
#[cfg(unix)]
#[test]
fn an_edited_generator_keeps_its_execute_and_read_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let scratch = Scratch::new("executable-edit");
    let before = "#!/bin/sh\necho before\n";
    let after = "#!/bin/sh\necho after\n";
    scratch.write("app/generate", before);
    let generator = scratch.0.join("app/generate");
    fs::set_permissions(&generator, fs::Permissions::from_mode(0o700)).unwrap();
    #[cfg(target_os = "macos")]
    assert_eq!(
        Command::new("/bin/chmod")
            .args(["+a", "user:nobody deny read"])
            .arg(&generator)
            .status()
            .unwrap()
            .code(),
        Some(0)
    );
    scratch.write(
        "app/build.rs",
        r#"fn main() {
    let result = std::process::Command::new("./generate").output().unwrap();
    assert!(result.status.success());
    println!("cargo:rustc-env=GENERATED={}", String::from_utf8(result.stdout).unwrap().trim_end());
}"#,
    );
    scratch.write("app/src/main.rs", r#"fn main() { println!("{}", env!("GENERATED")); }"#);
    let edits = scratch.0.parent().unwrap().join("change.jsonl");
    fs::write(&edits, edit_line("app/generate", Some(before.as_bytes()), Some(after))).unwrap();
    let check = scratch.sr(&["check", "-p", "app", "--edits", edits.to_str().unwrap(), "--accept"]);
    assert_eq!(fs::metadata(&generator).unwrap().permissions().mode() & 0o7777, 0o700);
    if !cfg!(target_os = "macos") {
        assert_refused(&check, Some("app"));
        assert_eq!(fs::read_to_string(&generator).unwrap(), before);
        return;
    }
    assert_eq!(check.status.code(), Some(0));
    #[cfg(target_os = "macos")]
    for file in [&generator, &scratch.0.join("target/candidates/0/r/app/generate")] {
        let list = Command::new("/bin/ls").arg("-led").arg(file).output().unwrap();
        assert_eq!(list.status.code(), Some(0));
        // `ls` takes the name of the user of an entry from the directory service, and prints the UUID of the user when
        // the service gives no name. The UUID of a local user ends with its ID, and the ID of `nobody` is -2.
        let listed = String::from_utf8(list.stdout)
            .unwrap()
            .replace("FFFFEEEE-DDDD-CCCC-BBBB-AAAAFFFFFFFE", "user:nobody");
        assert_eq!(
            listed.lines().skip(1).collect::<Vec<_>>(),
            [" 0: user:nobody deny read"]
        );
    }
    let run = scratch.sr(&["run", "-p", "app"]);
    assert_eq!(
        (run.status.code(), run.stdout.as_slice()),
        (Some(0), b"after\n".as_slice())
    );
}

/// Contract: `sr check --edits` answers for the workspace with the edit set, and changes
/// no byte of the workspace. Each `diagnostic` record names the files of the workspace, as `sr check` names them after
/// the same edits by hand. The `candidate` record gives each base and each new digest. The next candidate takes the
/// same slot, whose copy then holds the workspace with its own edits only. The copy holds no store. `--accept` writes
/// the set, and `sr check` after it compiles nothing. Catches an evaluation that writes the workspace, a record that
/// names the copy, a lost new file or deletion, an empty content taken as a deletion, a slot that keeps the edits of an
/// earlier candidate, a copy of the store, and an acceptance whose results the workspace cannot reuse. Oracle: the
/// files and the edit set, by hand. `(7)` gives one `unused_parens` warning, and `app/notes.txt` takes no part in a
/// build. The store is `store/` of the root. On macOS a link above the fixture (`/tmp`) gives the store another
/// spelling than the root has.
#[test]
fn a_candidate_answers_as_the_workspace_that_holds_its_edits() {
    let scratch = Scratch::new("candidate");
    scratch.write("app/notes.txt", "old\n");
    let lib = fs::read(scratch.0.join("util/src/lib.rs")).unwrap();
    let edited = format!(
        "{}\npub fn seven() -> u8 {{ (7) }}\nmod extra;\n",
        String::from_utf8_lossy(&lib)
    );
    let set = [
        edit_line("util/src/lib.rs", Some(&lib), Some(&edited)),
        edit_line(
            &scratch.0.join("util/src/extra.rs").display().to_string(),
            None,
            Some(""),
        ),
        edit_line("app/notes.txt", Some(b"old\n"), None),
    ]
    .concat();
    let file = scratch.0.parent().unwrap().join("edits.jsonl");
    fs::write(&file, &set).unwrap();
    let edits = file.display().to_string();
    let output = scratch.sr(&["check", "--format", "json", "--edits", &edits]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert_eq!(fs::read(scratch.0.join("util/src/lib.rs")).unwrap(), lib);
    assert!(!scratch.0.join("util/src/extra.rs").exists());
    assert_eq!(fs::read_to_string(scratch.0.join("app/notes.txt")).unwrap(), "old\n");
    let digest = |bytes: &[u8]| subrosa::digest::Sha256::of(bytes).to_string();
    let wanted = format!(
        r#"{{"type":"candidate","edits":[{{"path":"util/src/lib.rs","base":"{}","digest":"{}"}},{{"path":"util/src/extra.rs","base":null,"digest":"{}"}},{{"path":"app/notes.txt","base":"{}","digest":null}}],"passed":true,"accepted":false,"times":{{"#,
        digest(&lib),
        digest(edited.as_bytes()),
        digest(b""),
        digest(b"old\n")
    );
    let candidate = records(&stdout, "candidate");
    assert!(candidate.len() == 1 && candidate[0].starts_with(&wanted), "{stdout}");
    let times = Json::parse(candidate[0]);
    assert_eq!(keys(times.get("times")), ["capture", "copy", "evaluate"]);
    let diagnostics = diagnostics_of(&stdout);
    assert_eq!(diagnostics.len(), 1, "{stdout}");
    let slot = scratch.0.join("target/candidates/0/r");
    assert_eq!(fs::read(slot.join("util/src/extra.rs")).unwrap(), b"");
    let other = scratch.0.parent().unwrap().join("other.jsonl");
    fs::write(&other, edit_line("app/notes.txt", Some(b"old\n"), Some("new\n"))).unwrap();
    let output = scratch.sr(&["check", "--format", "json", "--edits", &other.display().to_string()]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        (output.status.code(), diagnostics_of(&stdout)),
        (Some(0), Vec::new()),
        "{stdout}"
    );
    assert_eq!(fs::read(slot.join("util/src/lib.rs")).unwrap(), lib);
    assert!(!slot.join("util/src/extra.rs").exists());
    assert!(!slot.join("store").exists());
    let mut slots: Vec<String> = (fs::read_dir(scratch.0.join("target/candidates")).unwrap().flatten())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    slots.sort();
    // On Windows, each copy into a slot and each compiler of a draft also holds `sources.lock`, which serves each slot.
    let held: &[&str] = match cfg!(windows) {
        true => &["0", "0.lock", "sources.lock"],
        false => &["0", "0.lock"],
    };
    assert_eq!(slots, held);
    fs::write(scratch.0.join("util/src/lib.rs"), &edited).unwrap();
    fs::write(scratch.0.join("util/src/extra.rs"), "").unwrap();
    fs::remove_file(scratch.0.join("app/notes.txt")).unwrap();
    let stdout = String::from_utf8(scratch.sr(&["check", "--format", "json"]).stdout).unwrap();
    assert_eq!(diagnostics_of(&stdout), diagnostics, "{stdout}");
    fs::write(scratch.0.join("util/src/lib.rs"), &lib).unwrap();
    fs::remove_file(scratch.0.join("util/src/extra.rs")).unwrap();
    fs::write(scratch.0.join("app/notes.txt"), "old\n").unwrap();
    let output = scratch.sr(&["check", "--format", "json", "--edits", &edits, "--accept"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let candidate = Json::parse(records(&stdout, "candidate")[0]);
    assert_eq!(candidate.get("accepted"), &Json::Bool(true), "{stdout}");
    assert_eq!(
        keys(candidate.get("times")),
        ["capture", "copy", "evaluate", "accept", "validate"]
    );
    assert_eq!(fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap(), edited);
    assert_eq!(fs::read(scratch.0.join("util/src/extra.rs")).unwrap(), b"");
    assert!(!scratch.0.join("app/notes.txt").exists());
    let stdout = String::from_utf8(scratch.sr(&["check", "--format", "json"]).stdout).unwrap();
    let build = r#"{"type":"build","profile":"dev","compiled":0,"reused":2,"failed":[]}"#;
    assert_eq!(stdout.lines().last(), Some(build), "{stdout}");
}

/// Acceptance validates the saved library against the check of the proposed source. Catch a second compile of
/// identical inputs and a false pass when the new source requires the longer path of the private copy.
#[test]
fn an_accepted_check_reuses_only_the_same_library_inputs() {
    let scratch = Scratch::new("accept-library");
    let name = "util/src/lib.rs";
    let path = scratch.0.join(name);
    let edits = scratch.0.parent().unwrap().join("edits.jsonl");
    let accept = |source: &str| {
        let before = fs::read(&path).unwrap();
        fs::write(&edits, edit_line(name, Some(&before), Some(source))).unwrap();
        scratch.sr(&[
            "check",
            "-p",
            "util",
            "--edits",
            edits.to_str().unwrap(),
            "--accept",
            "--format",
            "json",
        ])
    };
    let edited = "pub fn greet() -> &'static str { \"hello\" }\n";
    let accepted = accept(edited);
    let stdout = String::from_utf8(accepted.stdout).unwrap();
    assert_eq!(accepted.status.code(), Some(0), "{stdout}");
    assert_eq!(
        Json::parse(records(&stdout, "candidate")[0]).get("accepted"),
        &Json::Bool(true)
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    let why = scratch.sr(&["why", "rebuild", "util", "--format", "json"]);
    let saved = String::from_utf8(why.stdout).unwrap();
    assert_eq!(
        Json::parse(records(&saved, "rebuild")[0]).get("end").text(),
        "reused",
        "{saved}"
    );

    let evidence = scratch.sr(&[
        "query",
        "evidence",
        "-p",
        "util",
        "--fact",
        "unused-externs",
        "--format",
        "json",
    ]);
    let facts = String::from_utf8(evidence.stdout).unwrap();
    assert!(
        facts.contains(r#""kind":"unused-externs","coverage":"complete""#),
        "{facts}"
    );

    let len = fs::canonicalize(scratch.0.join("util"))
        .unwrap()
        .to_str()
        .unwrap()
        .len();
    let local = format!("const _: () = assert!(env!(\"CARGO_MANIFEST_DIR\").len() > {len});\n{edited}");
    let rejected = accept(&local);
    let stdout = String::from_utf8(rejected.stdout).unwrap();
    assert_eq!(rejected.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("\"code\":\"SR5037\""), "{stdout}");
    assert_eq!(fs::read_to_string(path).unwrap(), edited);
}

/// Contract: an edit set names only files of the workspace, each once,
/// each on its base, before any other work. A path with `..`, an absolute path outside the root, and a path through a
/// link below the root are SR1025. An absolute path through a link above the root names a file of the workspace, as a
/// path below `/var` does on macOS, where `/var` is a link to `/private/var`. A base that the file does not hold is
/// SR1026, which gives the digest of the bytes of the file. A file that two spellings of one path name is SR0017, and so
/// is a line that holds no edit (exit 2). No refusal makes a copy or writes a file. Catches a write through a link out
/// of the workspace, a path that leaves the root through `..`, a stale base that a candidate checks, a duplicate that
/// two spellings hide, a root that a link above it names refused as outside, and a link below the root that a spelling
/// through such a link hides. Oracle: the paths, by hand, and the digest of the library.
#[test]
fn an_edit_set_names_each_file_of_the_workspace_once_on_its_base() {
    let scratch = Scratch::new("confined");
    let lib = fs::read(scratch.0.join("util/src/lib.rs")).unwrap();
    let outside = scratch.0.parent().unwrap().join("outside.rs");
    fs::write(&outside, "").unwrap();
    let file = scratch.0.parent().unwrap().join("edits.jsonl");
    let refused = |set: &str, code: &str, cause: &str| {
        fs::write(&file, set).unwrap();
        let output = scratch.sr(&["check", "--edits", &file.display().to_string(), "--accept"]);
        let stderr = String::from_utf8(output.stderr).unwrap();
        let exit = if cause.starts_with("line") { 2 } else { 1 };
        assert_eq!(output.status.code(), Some(exit), "{set}{stderr}");
        assert!(
            stderr.contains(&format!("error[{code}]")) && stderr.contains(cause),
            "{set}{stderr}"
        );
        assert_eq!(fs::read(scratch.0.join("util/src/lib.rs")).unwrap(), lib);
        assert_eq!(fs::read(&outside).unwrap(), b"");
        assert!(!scratch.0.join("target/candidates").exists(), "{set}");
        stderr
    };
    refused(
        &edit_line("../outside.rs", Some(b""), Some("x")),
        "SR1025",
        "it leaves the root",
    );
    let named = outside.display().to_string();
    refused(
        &edit_line(&named, Some(b""), Some("x")),
        "SR1025",
        "it is outside the root",
    );
    let stderr = refused(
        &edit_line("util/src/lib.rs", Some(b"other"), Some("x")),
        "SR1026",
        "does not hold the base",
    );
    let held = subrosa::digest::Sha256::of(&lib);
    assert!(stderr.contains(&format!("it holds `{held}`")), "{stderr}");
    let absolute = scratch.0.join("util/./src/lib.rs").display().to_string();
    let twice = [
        edit_line("util/src/lib.rs", Some(&lib), Some("x")),
        edit_line(&absolute, Some(&lib), Some("y")),
    ];
    refused(&twice.concat(), "SR0017", "the edit set edits `util/src/lib.rs` twice");
    refused("{\"path\":\"a\"}\n", "SR0017", "line 1 of the edit set holds no edit");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(scratch.0.parent().unwrap(), scratch.0.join("up")).unwrap();
        std::os::unix::fs::symlink("src/lib.rs", scratch.0.join("util/link.rs")).unwrap();
        refused(
            &edit_line("up/outside.rs", Some(b""), Some("x")),
            "SR1025",
            "`up` is a link",
        );
        refused(
            &edit_line("util/link.rs", Some(&lib), Some("x")),
            "SR1025",
            "`util/link.rs` is a link",
        );
        // A link above the root gives the root another spelling.
        let linked = scratch.0.parent().unwrap().join("linked");
        std::os::unix::fs::symlink(&scratch.0, &linked).unwrap();
        let spelled = |path: &str| linked.join(path).display().to_string();
        let twice = [
            edit_line("util/src/lib.rs", Some(&lib), Some("x")),
            edit_line(&spelled("util/src/lib.rs"), Some(&lib), Some("y")),
        ];
        refused(&twice.concat(), "SR0017", "the edit set edits `util/src/lib.rs` twice");
        refused(
            &edit_line(&spelled("up/outside.rs"), Some(b""), Some("x")),
            "SR1025",
            "`up` is a link",
        );
    }
}

/// Contract: a tagged project directory can contain an input of a candidate build.
/// Catches a false pass when the candidate's build script cannot find a tagged input.
/// Oracle: the file exists, so the build script selects a compile error in the edited program.
/// A host that starts no build script of a draft refuses the candidate ([`assert_refused`]).
#[test]
fn a_candidate_reads_inputs_below_a_tagged_directory() {
    let scratch = Scratch::new("tagged-input");
    scratch.write(
        "app/input/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    scratch.write("app/input/flag", "present");
    scratch.write(
        "app/build.rs",
        r#"fn main() {
    println!("cargo:rustc-check-cfg=cfg(input_present)");
    println!("cargo:rerun-if-changed=input/flag");
    if std::path::Path::new("input/flag").is_file() {
        println!("cargo:rustc-cfg=input_present");
    }
}"#,
    );
    let file = "app/src/main.rs";
    let old = fs::read(scratch.0.join(file)).unwrap();
    let edited = "#[cfg(input_present)]\ncompile_error!(\"the tagged input is present\");\nfn main() {}\n";
    let edits = scratch.0.join("tagged.jsonl");
    fs::write(&edits, edit_line(file, Some(&old), Some(edited))).unwrap();
    let checked = scratch.sr(&["check", "--edits", edits.to_str().unwrap()]);
    assert_eq!(fs::read(scratch.0.join(file)).unwrap(), old);
    if !cfg!(target_os = "macos") {
        assert_refused(&checked, Some("app"));
        return;
    }
    let stderr = String::from_utf8_lossy(&checked.stderr);
    assert_eq!(checked.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("error: the tagged input is present"), "{stderr}");
}

/// A Unix draft compiler must receive its complete output directory when a store name contains a line break.
/// The fixture supplies a store path with a line break. Splitting that path would fail a candidate whose source
/// compiles.
#[cfg(unix)]
#[test]
fn a_draft_compiler_writes_to_a_store_with_a_line_break() {
    let scratch = Scratch::new("draft-store-path");
    let top = scratch.0.parent().unwrap();
    let file = scratch.0.join("util/src/lib.rs");
    let saved = fs::read(&file).unwrap();
    let edits = top.join("edits.jsonl");
    fs::write(
        &edits,
        edit_line("util/src/lib.rs", Some(&saved), Some("pub const VALUE: u8 = 7;\n")),
    )
    .unwrap();
    let store = format!("store={}", top.join("store\nprivate").display());
    let output = scratch.sr(&[
        "--set",
        &store,
        "check",
        "-p",
        "util",
        "--format",
        "json",
        "--edits",
        edits.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let candidates = records(&stdout, "candidate");
    let [candidate] = candidates.as_slice() else {
        panic!("{stdout}");
    };
    let candidate = Json::parse(candidate);
    assert_eq!(candidate.get("passed"), &Json::Bool(true));
    assert_eq!(candidate.get("accepted"), &Json::Bool(false));
    assert_eq!(fs::read(file).unwrap(), saved);
}

/// A generator with a configured output must preserve the saved workspace during a candidate check.
/// A generator can handle a write error. Its exit status alone cannot establish that the candidate passed.
/// The fixture supplies the saved bytes and an attempted replacement. SR5038 must prevent a candidate verdict.
#[test]
fn a_candidate_preserves_the_saved_generator_output() {
    let scratch = Scratch::new("editset-generated");
    let name = "app/src/main.rs";
    let file = scratch.0.join(name);
    let saved = fs::read(&file).unwrap();
    scratch.write(
        "app/build.rs",
        &format!(r#"fn main() {{ let _generated = std::fs::write({file:?}, "fn main() {{}}\n"); }}"#),
    );
    let edits = scratch.0.parent().unwrap().join("edits.jsonl");
    fs::write(&edits, edit_line(name, Some(&saved), Some("fn main() {}\n"))).unwrap();
    let output = scratch.sr(&[
        "check",
        "-p",
        "app",
        "--format",
        "json",
        "--edits",
        edits.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(fs::read(file).unwrap(), saved, "{stdout}");
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    let diagnostics = records(&stdout, "diagnostic");
    let [diagnostic] = diagnostics.as_slice() else {
        panic!("{stdout}");
    };
    assert_eq!(Json::parse(diagnostic).get("code").text(), "SR5038", "{stdout}");
    assert!(records(&stdout, "candidate").is_empty(), "{stdout}");
}

/// Contract: a candidate that reads an edited file in the saved workspace gives no verdict. A saved file that the
/// candidate does not change has the bytes of its copy, so a read of it gives one.
/// Catches a false pass or error from an absolute include, and a refusal of each absolute include. Oracle: the candidate
/// changes the included byte to 7. The path in the include can still see the workspace byte 6, so the private copy
/// cannot establish that verdict.
#[test]
fn a_candidate_refuses_an_absolute_read_of_saved_bytes() {
    let scratch = Scratch::new("saved-bytes");
    let file = "util/src/data.txt";
    scratch.write(file, "6");
    let path = fs::canonicalize(scratch.0.join(file)).unwrap();
    let before = format!(
        "const _: () = assert!(include_bytes!({path:?})[0] == b'6');\npub fn greet() -> &'static str {{ \"hi\" }}\n"
    );
    scratch.write("util/src/lib.rs", &before);
    let edits = scratch.0.join("absolute.jsonl");
    let source = |text: &str| edit_line("util/src/lib.rs", Some(before.as_bytes()), Some(text));
    let checked = |set: String| {
        fs::write(&edits, set).unwrap();
        let answer = scratch.sr(&[
            "check",
            "-p",
            "util",
            "--edits",
            edits.to_str().unwrap(),
            "--format",
            "json",
        ]);
        (answer.status.code(), String::from_utf8(answer.stdout).unwrap())
    };
    let data = edit_line(file, Some(b"6"), Some("7"));
    for set in [data.clone(), data + &source(&before.replace("b'6'", "b'7'"))] {
        let (code, output) = checked(set);
        assert_eq!(code, Some(1), "{output}");
        assert!(
            output.contains("SR5038") && output.contains("outside its private view"),
            "{output}"
        );
        assert!(
            !output.contains("\"type\":\"candidate\"") && !output.contains("E0080"),
            "{output}"
        );
        assert_eq!(fs::read(scratch.0.join(file)).unwrap(), b"6");
    }
    let (code, output) = checked(source(&format!("{before}// The same include.\n")));
    assert_eq!((code, records(&output, "candidate").len()), (Some(0), 1), "{output}");
}

/// A saved result cannot prove that a draft used its private source. Both draft commands must refuse the absolute read.
/// The saved file has fewer than 64 bytes. Only the longer draft satisfies the compiler assertion.
#[test]
fn a_warm_saved_result_cannot_answer_an_absolute_read_in_a_draft() {
    let scratch = Scratch::new("saved-draft-origin");
    let name = "util/src/lib.rs";
    let path = fs::canonicalize(scratch.0.join(name)).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    let draft = format!("const _: () = assert!(include_bytes!({path:?}).len() > 64);\n{saved}");
    scratch.write(name, &draft);
    assert_eq!(scratch.sr(&["check", "-p", "util"]).status.code(), Some(0));
    assert_eq!(scratch.sr(&["editor", "check", name]).status.code(), Some(0));
    scratch.write(name, &saved);
    let base = scratch.0.parent().unwrap();
    let edits = base.join("edits.jsonl");
    fs::write(&edits, edit_line(name, Some(saved.as_bytes()), Some(&draft))).unwrap();
    let candidate = scratch.sr(&[
        "--format",
        "json",
        "check",
        "-p",
        "util",
        "--edits",
        edits.to_str().unwrap(),
    ]);
    let input = base.join("buffer.rs");
    fs::write(&input, draft).unwrap();
    let editor = || {
        scratch
            .command(&["editor", "check", r#"{"path":"util/src/lib.rs","version":7}"#])
            .stdin(fs::File::open(&input).unwrap())
            .output()
            .unwrap()
    };
    let first = editor();
    // A saved check in the private workspace can also leave a complete build graph for this exact request.
    let slot = scratch.0.join("target/candidates/0/r");
    let unchecked = format!("pub const BYTES: &[u8] = include_bytes!({path:?});\n{saved}");
    fs::write(slot.join(name), &unchecked).unwrap();
    fs::write(&input, unchecked).unwrap();
    let primed = scratch
        .command(&["editor", "check", name])
        .current_dir(slot)
        .output()
        .unwrap();
    assert_eq!(
        primed.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&primed.stderr)
    );
    let second = editor();
    for answer in [&candidate, &first, &second] {
        let records = String::from_utf8_lossy(&answer.stdout);
        assert_eq!(
            answer.status.code(),
            Some(1),
            "{records}\n{}",
            String::from_utf8_lossy(&answer.stderr)
        );
        assert!(records.contains(r#""code":"SR5038""#), "{records}");
        assert!(
            !records.contains("E0080") && !records.contains(r#""passed":true"#),
            "{records}"
        );
    }
    let last = String::from_utf8(second.stdout).unwrap();
    let verdict = Json::parse(last.lines().last().unwrap());
    assert_eq!(verdict.get("type").text(), "editor-check");
    assert_eq!(verdict.get("passed"), &Json::Bool(false));
    assert_eq!(fs::read_to_string(path).unwrap(), saved);
}

/// Contract: an edit set goes into the workspace only while each file that the candidate read holds, it goes back when
/// the check of the workspace fails, and a later edit of another writer stops the rollback and stays. On Unix, an
/// interrupt (`SIGINT`) and a request to end (`SIGTERM`, `SIGHUP`) while the workspace checks each roll the set back
/// too, and then subrosa ends by that signal. Under `nohup`, `SIGHUP` stays ignored, and the check runs on to its end.
/// Catches a write over a changed input, a rollback that overwrites a later edit, a rollback of a part of the set, a
/// failed check that keeps the set, a rollback that leaves a deleted file gone, a `SIGTERM` or `SIGHUP` that ends
/// subrosa with its set in the workspace, a rollback that keeps the new dependency lock, and a handler that undoes the
/// `nohup` of the parent. Oracle: the fixture, by hand. The candidate build script fails while the workspace validates
/// the set, and waits for `go` before it passes. While it waits, another writer changes `util/src/lib.rs`: SR5032 names
/// that path, and no file of the set changes. Each run that the workspace fails gives SR5037, and each file of the set
/// holds its old bytes again: the edit, the new file, and the deletion. In the last run, another writer changes
/// `util/src/lib.rs` while the workspace checks: SR1028 names it, the file keeps the bytes of that writer, and the new
/// file of the set stays. The script removes `go`, so `go` is no input of its run. A host that starts no build script
/// of a draft refuses the candidate, and the workspace keeps each byte ([`assert_refused`]).
#[test]
fn a_set_goes_in_only_on_its_inputs_and_back_without_a_later_edit() {
    let scratch = Scratch::new("rollback");
    let base = scratch.0.parent().unwrap().to_path_buf();
    let (held, release, copied, go, validating) = (
        base.join("held"),
        base.join("release"),
        base.join("copied"),
        base.join("go"),
        base.join("validating"),
    );
    let script = format!(
        r#"fn main() {{
    println!("cargo:rerun-if-changed={{}}", {validating:?});
    if std::path::Path::new({validating:?}).is_file() {{
        std::fs::remove_file({validating:?}).unwrap();
        std::fs::write({held:?}, "").unwrap();
        for _ in 0..3000 {{
            if std::path::Path::new({release:?}).exists() {{
                panic!("the workspace validation fails");
            }}
            std::thread::sleep(std::time::Duration::from_millis(10));
        }}
        panic!("the validation gate stayed closed");
    }}
    std::fs::write({copied:?}, "").unwrap();
    for _ in 0..3000 {{
        if std::fs::remove_file({go:?}).is_ok() {{
            std::fs::write({validating:?}, "").unwrap();
            return;
        }}
        std::thread::sleep(std::time::Duration::from_millis(10));
    }}
    panic!("the candidate gate stayed closed");
}}"#
    );
    scratch.write("app/build.rs", &script);
    scratch.write("app/notes.txt", "old\n");
    scratch.write("extra/subrosa.toml", "[package]\nname = \"extra\"\n");
    scratch.write("extra/src/lib.rs", "pub const VALUE: bool = true;\n");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    let lock = fs::read(scratch.0.join("subrosa.lock")).unwrap();
    let manifest = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    let added = manifest.replace("[\"util\", \"app\"]", "[\"util\", \"app\", \"extra\"]");
    let lib = fs::read(scratch.0.join("util/src/lib.rs")).unwrap();
    let set = [
        edit_line(
            "util/src/lib.rs",
            Some(&lib),
            Some("pub fn greet() -> &'static str {\n    \"yo\"\n}\n"),
        ),
        edit_line("util/src/new.rs", None, Some("")),
        edit_line("app/notes.txt", Some(b"old\n"), None),
        edit_line("subrosa.toml", Some(manifest.as_bytes()), Some(&added)),
    ]
    .concat();
    let file = base.join("edits.jsonl");
    fs::write(&file, set).unwrap();
    let log = base.join("accept.log");
    // A script that writes outside its output keeps a result for its workspace alone, so each copy runs it.
    let accepting = || scratch.command(&["check", "--edits", &file.display().to_string(), "--accept"]);
    let spawn = |command: &mut Command| {
        (command.stdout(std::process::Stdio::null()))
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap()
    };
    let accept = || spawn(&mut accepting());
    let unchanged = |lib: &[u8]| {
        assert_eq!(fs::read(scratch.0.join("subrosa.lock")).unwrap(), lock);
        assert_eq!(fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap(), manifest);
        assert_eq!(fs::read(scratch.0.join("util/src/lib.rs")).unwrap(), lib);
        assert!(!scratch.0.join("util/src/new.rs").exists());
        assert_eq!(fs::read_to_string(scratch.0.join("app/notes.txt")).unwrap(), "old\n");
    };
    let changed = b"pub fn greet() -> &'static str {\n    \"me\"\n}\n";
    if !cfg!(target_os = "macos") {
        assert_refused(&accepting().output().unwrap(), Some("app"));
        unchanged(&lib);
        return;
    }
    let mut child = accept();
    await_file(&copied, &mut child, &log);
    fs::write(scratch.0.join("util/src/lib.rs"), changed).unwrap();
    fs::write(&go, "").unwrap();
    let status = child.wait().unwrap();
    let stderr = fs::read_to_string(&log).unwrap();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR5032]: `util/src/lib.rs` changed while subrosa used it"),
        "{stderr}"
    );
    unchanged(changed);
    fs::remove_file(&validating).unwrap();
    fs::write(scratch.0.join("util/src/lib.rs"), &lib).unwrap();
    #[cfg(unix)]
    for (signal, number) in [("INT", libc::SIGINT), ("TERM", libc::SIGTERM), ("HUP", libc::SIGHUP)] {
        drop(fs::remove_file(&held));
        fs::write(&go, "").unwrap();
        let mut child = accept();
        await_file(&held, &mut child, &log);
        let sent = Command::new("kill")
            .args(["-s", signal])
            .arg(child.id().to_string())
            .status();
        assert!(sent.unwrap().success());
        let status = exit_of(child, format_args!("`sr check --accept` after SIG{signal}"));
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(number),
            "{signal}: {status:?} {}",
            fs::read_to_string(&log).unwrap()
        );
        unchanged(&lib);
    }
    // `nohup` makes `SIGHUP` ignored, and it stays ignored: the check of the workspace runs on to its end, and fails.
    #[cfg(unix)]
    {
        drop(fs::remove_file(&held));
        fs::write(&go, "").unwrap();
        let sr = accepting();
        let mut nohup = Command::new("nohup");
        nohup.arg(sr.get_program()).args(sr.get_args()).env_clear();
        (nohup.current_dir(sr.get_current_dir().unwrap()))
            .envs(sr.get_envs().filter_map(|(name, value)| Some((name, value?))));
        let mut child = spawn(&mut nohup);
        await_file(&held, &mut child, &log);
        let sent = Command::new("kill")
            .args(["-s", "HUP"])
            .arg(child.id().to_string())
            .status();
        assert!(sent.unwrap().success());
        fs::write(&release, "").unwrap();
        let status = exit_of(child, "`sr check --accept` under `nohup` after SIGHUP");
        let stderr = fs::read_to_string(&log).unwrap();
        assert_eq!(status.code(), Some(1), "{status:?} {stderr}");
        assert!(
            stderr.contains("error[SR5037]: the edit set failed in the workspace"),
            "{stderr}"
        );
        unchanged(&lib);
    }
    for later in [None, Some(changed)] {
        drop(fs::remove_file(&held));
        drop(fs::remove_file(&release));
        fs::write(&go, "").unwrap();
        let mut child = accept();
        await_file(&held, &mut child, &log);
        if let Some(later) = later {
            fs::write(scratch.0.join("util/src/lib.rs"), later).unwrap();
        }
        fs::write(&release, "").unwrap();
        let status = child.wait().unwrap();
        let stderr = fs::read_to_string(&log).unwrap();
        assert_eq!(status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("error[SR5037]: the edit set failed in the workspace"),
            "{stderr}"
        );
        match later {
            None => {
                assert!(!stderr.contains("SR1028"), "{stderr}");
                unchanged(&lib);
            }
            Some(later) => {
                let stopped =
                    "error[SR1028]: the workspace keeps the edit set: `util/src/lib.rs` changed after subrosa wrote it";
                assert!(stderr.contains(stopped), "{stderr}");
                assert_eq!(fs::read(scratch.0.join("util/src/lib.rs")).unwrap(), later);
                assert!(scratch.0.join("util/src/new.rs").exists());
                assert!(!scratch.0.join("app/notes.txt").exists());
            }
        }
    }
}

/// Contract: a kill between the write of an edit set and its answer leaves the set and its journal, and the next
/// command in the workspace rolls the set back with SR1029: the edit, the new file, and the deletion. While another
/// process holds the lock of the workspace, the recovery waits with SR5048, and rolls back when the lock goes. Catches
/// a journal that no command reads, a recovery of a part of the set, a recovery that leaves its journal, so that it
/// runs again, and a recovery that a busy lock skips. Oracle: the fixture, by hand. The build script of `app` holds the
/// check of the workspace, as in `a_set_goes_in_only_on_its_inputs_and_back_without_a_later_edit`. A host that starts
/// no build script of a draft refuses the candidate, and the workspace keeps each byte ([`assert_refused`]).
#[test]
fn the_next_command_rolls_back_the_set_of_a_killed_command() {
    let scratch = Scratch::new("recovered");
    let base = scratch.0.parent().unwrap().to_path_buf();
    let (held, release) = (base.join("held"), base.join("release"));
    let validating = base.join("validating");
    let script = format!(
        r#"fn main() {{
    println!("cargo:rerun-if-changed={{}}", {validating:?});
    if std::path::Path::new({validating:?}).is_file() {{
        std::fs::remove_file({validating:?}).unwrap();
        std::fs::write({held:?}, "").unwrap();
        for _ in 0..3000 {{
            if std::path::Path::new({release:?}).exists() {{
                return;
            }}
            std::thread::sleep(std::time::Duration::from_millis(10));
        }}
        panic!("the validation gate stayed closed");
    }}
    std::fs::write({validating:?}, "").unwrap();
}}"#
    );
    scratch.write("app/build.rs", &script);
    scratch.write("app/notes.txt", "old\n");
    let lib = fs::read(scratch.0.join("util/src/lib.rs")).unwrap();
    let edited = "pub fn greet() -> &'static str {\n    \"yo\"\n}\n";
    let set = [
        edit_line("util/src/lib.rs", Some(&lib), Some(edited)),
        edit_line("util/src/new.rs", None, Some("")),
        edit_line("app/notes.txt", Some(b"old\n"), None),
    ];
    let (file, log) = (base.join("edits.jsonl"), base.join("killed.log"));
    fs::write(&file, set.concat()).unwrap();
    let edits = file.display().to_string();
    let accept = ["check", "--edits", &edits, "--accept"];
    let unchanged = || {
        assert_eq!(fs::read(scratch.0.join("util/src/lib.rs")).unwrap(), lib);
        assert!(!scratch.0.join("util/src/new.rs").exists());
        assert_eq!(fs::read_to_string(scratch.0.join("app/notes.txt")).unwrap(), "old\n");
    };
    if !cfg!(target_os = "macos") {
        assert_refused(&scratch.sr(&accept), Some("app"));
        unchanged();
        return;
    }
    let mut child = (scratch.command(&accept))
        .stdout(std::process::Stdio::null())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    await_file(&held, &mut child, &log);
    child.kill().unwrap();
    child.wait().unwrap();
    fs::write(&release, "").unwrap();
    assert_eq!(fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap(), edited);
    assert!(scratch.0.join("util/src/new.rs").exists());
    let state = (fs::read_dir(scratch.0.join("store/state")).unwrap())
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("edits-v1").is_dir())
        .unwrap();
    let lock = fs::File::create(state.join("subrosa.lock")).unwrap();
    lock.try_lock().unwrap();
    let mut query = (scratch
        .command(&["query"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn())
    .unwrap();
    let mut lines = std::io::BufRead::lines(std::io::BufReader::new(query.stderr.take().unwrap())).map(Result::unwrap);
    let wait = "warning[SR5048]: work waits for the lock of the workspace";
    assert!(lines.any(|line| line == wait), "the query ends before its wait");
    assert_eq!(fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap(), edited);
    drop(lock);
    let rest: Vec<String> = lines.collect();
    assert_eq!(query.wait().unwrap().code(), Some(0), "{rest:?}");
    assert!(rest.iter().any(|line| line.starts_with("warning[SR1029]")), "{rest:?}");
    let warned = |output: Output| String::from_utf8(output.stderr).unwrap().contains("warning[SR1029]");
    unchanged();
    assert!(!warned(scratch.sr(&["query"])));
}

/// Recovery must restore both an exchanged file and a file between two renames.
/// Polling a live writer can miss both states. Leave the journal and files exactly at those boundaries.
/// Recovery must remove the old and staged copies without touching another writer's copy.
#[test]
fn an_interrupted_replacement_restores_the_old_bytes_and_removes_only_its_copies() {
    use subrosa::{
        digest::B3,
        format::edits::{Journal, Wrote, journal},
    };

    let scratch = Scratch::new("killed-write");
    assert_eq!(scratch.sr(&["query"]).status.code(), Some(0));
    let states = scratch.0.join("store/state");
    let state = fs::read_dir(states).unwrap().next().unwrap().unwrap().path();
    let path = state.join("edits-v1/0123456789abcdef");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let record = Journal {
        process: 42,
        files: vec![
            ("app/a".into(), Wrote::Bytes(B3::of(b"new a")), Some(b"old a".to_vec())),
            ("app/b".into(), Wrote::Bytes(B3::of(b"new b")), Some(b"old b".to_vec())),
        ],
    };
    fs::write(&path, journal(&record)).unwrap();
    scratch.write("app/a", "new a");
    scratch.write("app/a.42.0", "old a");
    scratch.write("app/b.42.1", "new b");
    scratch.write("app/b.42.2", "old b");
    scratch.write("app/b.43.2", "old b");

    let output = scratch.sr(&["query"]);
    assert_eq!(output.status.code(), Some(0));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr.matches("warning[SR1029]").count(), 1, "{stderr}");
    for (name, bytes) in [("a", "old a"), ("b", "old b"), ("b.43.2", "old b")] {
        assert_eq!(fs::read_to_string(scratch.0.join("app").join(name)).unwrap(), bytes);
    }
    for name in ["a.42.0", "b.42.1", "b.42.2"] {
        assert!(!scratch.0.join("app").join(name).try_exists().unwrap(), "{name}");
    }
    assert!(!path.try_exists().unwrap());
    let next = scratch.sr(&["query"]);
    assert_eq!(next.status.code(), Some(0));
    assert!(!String::from_utf8(next.stderr).unwrap().contains("SR1029"));
}

/// Contract: a command reports what the recovery of the edit sets of dead commands found (SR1029, SR1032, SR1033),
/// also beside SR0014 when its state does not save. `sr ci` reports it once, at the close of the session that its
/// commands share. A journal that does not read stays (SR1033), so each command reports it. Catches the close of a held
/// session that gave the recovery to the first command of `sr ci`, whose warnings `sr ci` dropped, and a
/// failed save whose SR0014 took the place of the recovery. Oracle: the recovery rules of `ops::edit::recover`, by hand.
#[test]
fn each_command_reports_the_recovery_of_an_edit_set_once() {
    let scratch = Scratch::new("ci-recovered");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &format!("{root}\n[policy]\nrequired = [\"fmt\"]\n"));
    assert_eq!(scratch.sr(&["query"]).status.code(), Some(0));
    // The path takes the separator of the host, as each path that subrosa names does.
    let states = scratch.0.join("store").join("state");
    let state = fs::read_dir(&states).unwrap().next().unwrap().unwrap().path();
    let journal = state.join("edits-v1").join("0123456789abcdef");
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    fs::write(&journal, "damaged").unwrap();
    let damaged = format!(
        "warning[SR1033]: subrosa cannot read the journal `{}` of an edit set\n",
        journal.display()
    );
    let ci = scratch.sr(&["ci"]);
    let stderr = String::from_utf8(ci.stderr).unwrap();
    assert_eq!(
        (ci.status.code(), stderr.matches(&damaged).count()),
        (Some(0), 1),
        "{stderr}"
    );
    // A directory at the state file makes its save fail.
    let saved = (fs::read_dir(&state).unwrap().map(|entry| entry.unwrap().path()))
        .find(|path| path.extension().is_none() && path.file_name().unwrap().to_string_lossy().starts_with("state-"))
        .unwrap();
    fs::remove_file(&saved).unwrap();
    fs::create_dir_all(saved.join("kept")).unwrap();
    let query = scratch.sr(&["query"]);
    let stderr = String::from_utf8(query.stderr).unwrap();
    let unsaved = format!("warning[SR0014]: cannot save `{}`: ", saved.display());
    assert!(stderr.contains(&damaged) && stderr.contains(&unsaved), "{stderr}");
}

/// Contract: an interrupt drops a candidate. Its operation stops, the process of each of its actions ends, and the
/// workspace keeps each byte. A second candidate of the same base that waits for the claim of the dropped one takes the
/// claim, runs the action, and passes in a slot of its own. Catches a candidate that leaves a process after an
/// interrupt, an interrupt that writes, two candidates in one slot, and a waiter that the interrupt of another
/// candidate fails. Oracle: the fixture, by hand. The build script of `util` writes its process ID, then waits for
/// `go`. Both candidates edit `app` only, so the script of `util` has one key in both. The script removes `go`, so `go`
/// is no input of its run. Windows sends no interrupt to another process. A host that starts no build script of a draft
/// refuses the first candidate ([`assert_refused`]).
#[cfg(unix)]
#[test]
fn an_interrupt_drops_one_candidate_and_another_takes_its_work() {
    let scratch = Scratch::new("dropped");
    let base = scratch.0.parent().unwrap().to_path_buf();
    let (started, go) = (base.join("started"), base.join("go"));
    let script = format!(
        "fn main() {{\n    std::fs::write({started:?}, std::process::id().to_string()).unwrap();\n    \
         let start = std::time::Instant::now();\n    while std::fs::remove_file({go:?}).is_err() {{\n        assert!(start.elapsed().as_secs() < 300, \"the test did not release the fixture\");\n        \
         std::thread::sleep(std::time::Duration::from_millis(10));\n    }}\n}}\n"
    );
    scratch.write("util/build.rs", &script);
    let main = fs::read(scratch.0.join("app/src/main.rs")).unwrap();
    let candidate = |word: &str, name: &str| {
        let file = base.join(format!("{name}.jsonl"));
        let text = format!("fn main() {{\n    println!(\"{{}} {word}\", util::greet());\n}}\n");
        fs::write(&file, edit_line("app/src/main.rs", Some(&main), Some(&text))).unwrap();
        let log = base.join(format!("{name}.log"));
        let child = (scratch.command(&["check", "--format", "json", "--edits", &file.display().to_string()]))
            .stdout(std::process::Stdio::piped())
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        (child, log)
    };
    let (mut first, first_log) = candidate("one", "first");
    if !cfg!(target_os = "macos") {
        assert_refused(&first.wait_with_output().unwrap(), Some("util"));
        assert_eq!(fs::read(scratch.0.join("app/src/main.rs")).unwrap(), main);
        return;
    }
    await_file(&started, &mut first, &first_log);
    let pid = fs::read_to_string(&started).unwrap();
    fs::remove_file(&started).unwrap();
    let (mut second, second_log) = candidate("two", "second");
    let mut lines = std::io::BufRead::lines(std::io::BufReader::new(second.stdout.take().unwrap()));
    let waits = (lines.by_ref())
        .map_while(Result::ok)
        .any(|line| line.contains(r#""event":"wait""#) && line.contains(r#""reason":"claim""#));
    assert!(waits, "{}", fs::read_to_string(&second_log).unwrap());
    super::signal(first.id(), "INT");
    let status = exit_of(first, "the first candidate after SIGINT");
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(libc::SIGINT),
        "{status:?} {}",
        fs::read_to_string(&first_log).unwrap()
    );
    let alive = Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status();
    assert!(
        !alive.unwrap().success(),
        "the build script of the dropped candidate runs"
    );
    await_file(&started, &mut second, &second_log);
    fs::write(&go, "").unwrap();
    let rest: Vec<String> = lines.map_while(Result::ok).collect();
    assert_eq!(second.wait().unwrap().code(), Some(0), "{rest:?}");
    assert!(
        rest.iter()
            .any(|line| line.contains(r#""passed":true,"accepted":false"#)),
        "{rest:?}"
    );
    assert_eq!(fs::read(scratch.0.join("app/src/main.rs")).unwrap(), main);
    // The second candidate took the second slot, because the first one held the first.
    assert!(scratch.0.join("target/candidates/1/r/app/src/main.rs").is_file());
}

/// A helper keeps a renamed dependency and its features. Only named methods enter the helper.
/// This catches source scans that compile unused methods, lost dependency settings, and edits that overwrite a crate root.
#[test]
fn preinstantiate_previews_only_the_selected_methods_and_keeps_the_dependency() {
    let scratch = Scratch::new("async-helper-preview");
    let app = "#![deny(deprecated)]\r\nfn main() {}";
    let dep = "api-util = { package = \"util\", features = [\"read\"], default-features = false }";
    scratch.write("app/src/main.rs", app);
    scratch.write(
        "app/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[deps]\n{dep}\n"),
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[features]\nread = []\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "pub struct Store;\nimpl Store {\n    #[cfg(feature = \"read\")]\n    pub async fn read(&self) -> usize { 42 }\n    pub async fn unused(&self) {}\n}\n",
    );
    let command = ["preinstantiate", "app/src/main.rs", "api_util::Store::read/1"];
    let output = scratch.sr(&[&["--format", "json"][..], &command].concat());
    assert_eq!(output.status.code(), Some(0));
    let edits = subrosa::format::edits::read(&output.stdout).unwrap();
    let files: Vec<_> = edits.iter().map(|edit| edit.path.as_str()).collect();
    assert_eq!(
        files,
        [
            "subrosa.toml",
            "app/subrosa.toml",
            "app/src/main.rs",
            "app-preinstantiate/subrosa.toml",
            "app-preinstantiate/build.rs",
            "app-preinstantiate/src/lib.rs"
        ]
    );
    assert_eq!(edits[2].base, Some(subrosa::digest::Sha256::of(app.as_bytes())));
    assert_eq!(
        edits[2].content.as_deref(),
        Some(format!("{app}\r\n\r\nextern crate app_preinstantiate as _;\r\n").as_str())
    );
    let manifest = edits[3].content.as_ref().unwrap();
    assert!(
        manifest.lines().any(
            |line| line == "\"api-util\" = { package = \"util\", default-features = false, features = [\"read\"] }"
        ),
        "{manifest}"
    );
    let calls: Vec<_> = edits[5]
        .content
        .as_ref()
        .unwrap()
        .lines()
        .filter(|line| line.contains("preinstantiate_async_fn"))
        .collect();
    assert_eq!(
        calls,
        ["    preinstantiate::preinstantiate_async_fn_1(api_util::Store::read);"]
    );
    assert_eq!(fs::read(scratch.0.join("app/src/main.rs")).unwrap(), app.as_bytes());
    assert!(!scratch.0.join("app-preinstantiate").exists());
    let saved = scratch.0.parent().unwrap().join("async-edits.jsonl");
    let save = [command.as_slice(), &["--output", saved.to_str().unwrap()]].concat();
    let preview = scratch.sr(&save);
    assert_eq!(preview.status.code(), Some(0));
    let preview = String::from_utf8(preview.stdout).unwrap();
    assert!(preview.contains("+extern crate app_preinstantiate as _;"), "{preview}");
    assert_eq!(fs::read(&saved).unwrap(), output.stdout);
    fs::write(&saved, "owned").unwrap();
    assert_eq!(scratch.sr(&save).status.code(), Some(1));
    assert_eq!(fs::read(&saved).unwrap(), b"owned");
    scratch.write(
        "app/subrosa.toml",
        &format!("[package]\nname = \"app\"\n\n[crates.app.deps]\n{dep}\n"),
    );
    fs::create_dir_all(scratch.0.join("app-preinstantiate/src")).unwrap();
    let scoped = scratch.sr(&[&["--format", "json"][..], &command].concat());
    assert_eq!(scoped.status.code(), Some(0));
    let edits = subrosa::format::edits::read(&scoped.stdout).unwrap();
    let manifest = edits.iter().find(|edit| edit.path == "app/subrosa.toml").unwrap();
    assert_eq!(
        manifest.content.as_deref(),
        Some(format!("[package]\nname = \"app\"\n\n[crates.app.deps]\n{dep}\napp-preinstantiate = true\n").as_str())
    );
    scratch.write("app-preinstantiate/owned", "keep");
    let refusal = scratch.sr(&command);
    assert_eq!(refusal.status.code(), Some(1));
    assert!(
        String::from_utf8(refusal.stderr)
            .unwrap()
            .contains("the helper directory already exists")
    );
    assert_eq!(fs::read(scratch.0.join("app-preinstantiate/owned")).unwrap(), b"keep");
}

/// A draft test that updates its source must preserve the saved file and report the refused write.
/// A test can handle a file error and return success. macOS keeps the saved workspace read-only to a native test, so
/// the diagnostic names the file that the test could not write. Each other host refuses the draft
/// ([`assert_refused`]).
#[test]
fn a_draft_test_preserves_its_saved_source() {
    let scratch = Scratch::new("draft-test-write");
    let name = "util/src/lib.rs";
    let file = scratch.0.join(name);
    let real = fs::canonicalize(&file).unwrap();
    let saved = fs::read_to_string(&file).unwrap();
    let draft = format!("{saved}\n#[test] fn refresh() {{ let _result = std::fs::write({file:?}, \"updated\"); }}\n");
    let edits = scratch.0.parent().unwrap().join("tests.jsonl");
    fs::write(&edits, edit_line(name, Some(saved.as_bytes()), Some(&draft))).unwrap();
    let output = scratch.sr(&[
        "test",
        "--format",
        "json",
        "--edits",
        edits.to_str().unwrap(),
        "test:refresh",
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(fs::read_to_string(file).unwrap(), saved, "{stdout}");
    if !cfg!(target_os = "macos") {
        assert_refused(&output, None);
        return;
    }
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    let diagnostics = records(&stdout, "diagnostic");
    let [diagnostic] = diagnostics.as_slice() else {
        panic!("{stdout}");
    };
    let diagnostic = Json::parse(diagnostic);
    assert_eq!(diagnostic.get("code").text(), "SR5038", "{stdout}");
    let named = format!("`{}`", real.display());
    assert!(diagnostic.get("message").text().contains(&named), "{stdout}");
    assert!(records(&stdout, "candidate").is_empty(), "{stdout}");
}

/// Contract: a draft keeps each saved file also from a process that moves a directory above the saved workspace. The
/// rule of the host names each saved path, so a move of a directory above it would give the saved file a path that no
/// rule names. Catches a test of a draft that moves that directory and writes the saved file at its new path. Oracle:
/// the bytes of the saved file, by hand. A host that cannot protect a saved file refuses the draft.
#[test]
fn a_draft_test_cannot_move_a_directory_above_the_saved_workspace() {
    let scratch = Scratch::new("draft-moved-above");
    let outer = scratch.0.join("outer");
    let ws = outer.join("ws");
    for file in [
        "subrosa.toml",
        "util/subrosa.toml",
        "util/src/lib.rs",
        "app/subrosa.toml",
        "app/src/main.rs",
    ] {
        let to = ws.join(file);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(scratch.0.join(file), to).unwrap();
    }
    let (outer, file) = (fs::canonicalize(&outer).unwrap(), ws.join("util/src/lib.rs"));
    let saved = fs::read_to_string(&file).unwrap();
    let draft = format!(
        "{saved}\n#[test] fn moves() {{\n    let outer = std::path::Path::new({outer:?});\n    \
         let moved = outer.with_file_name(\"moved\");\n    \
         if std::fs::rename(outer, &moved).is_ok() {{\n        \
         let _written = std::fs::write(moved.join(\"ws/util/src/lib.rs\"), \"moved\");\n        \
         std::fs::rename(&moved, outer).unwrap();\n    }}\n}}\n"
    );
    let edits = scratch.0.parent().unwrap().join("moves.jsonl");
    fs::write(
        &edits,
        edit_line("util/src/lib.rs", Some(saved.as_bytes()), Some(&draft)),
    )
    .unwrap();
    let args = [
        "test",
        "--format",
        "json",
        "--edits",
        edits.to_str().unwrap(),
        "test:moves",
    ];
    let output = scratch.command(&args).current_dir(&ws).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(fs::read_to_string(&file).unwrap(), saved, "{stdout}");
    if !cfg!(target_os = "macos") {
        assert_refused(&output, None);
    }
}

/// Contract: `sr test --edits` runs the tests of the candidate, and each `case` record
/// gives its outcome. A candidate whose test fails did not pass, so `--accept` writes nothing. A candidate whose tests
/// pass is written, and the check of the workspace builds the tests and runs none. Catches a candidate that runs the
/// tests of the workspace, a failed test that a candidate writes, and a check of the workspace that runs the tests
/// again, or a passed edit that cannot create its new directory. The fixture gives `hi` and records each test run.
/// The test writes its record outside the workspace, which a draft allows. Each host but macOS refuses the draft before
/// it lists a case, and it writes nothing ([`assert_refused`]).
#[test]
fn sr_test_edits_gives_each_outcome_and_writes_only_a_set_that_passes() {
    let scratch = Scratch::new("candidate-test");
    let ran = scratch.0.parent().unwrap().join("ran");
    let lib = fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap();
    let file = scratch.0.parent().unwrap().join("edits.jsonl");
    let expected = "util/checks/expected.rs";
    let run = |word: &str| {
        let test = format!(
            "{lib}\n#[test]\nfn greets() {{\n    use std::io::Write as _;\n    \
             let mut ran = std::fs::File::options().append(true).create(true).open({ran:?}).unwrap();\n    \
             ran.write_all(b\"ran\\n\").unwrap();\n    assert_eq!(greet(), include!(\"../checks/expected.rs\"));\n}}\n"
        );
        let mut edits = edit_line("util/src/lib.rs", Some(lib.as_bytes()), Some(&test));
        edits.push_str(&edit_line(expected, None, Some(&format!("\"{word}\""))));
        fs::write(&file, edits).unwrap();
        let output = scratch.sr(&[
            "test",
            "--format",
            "json",
            "--edits",
            &file.display().to_string(),
            "--accept",
        ]);
        (output, test)
    };
    let outcome = |output: &Output| {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
            .map(|case| ["crate", "name", "outcome"].map(|key| case.get(key).text()).join(" "))
            .collect();
        let candidate = Json::parse(records(&stdout, "candidate")[0]);
        let flags = ["passed", "accepted"].map(|key| candidate.get(key) == &Json::Bool(true));
        (output.status.code(), cases, flags)
    };
    if !cfg!(target_os = "macos") {
        assert_refused(&run("hi").0, None);
        assert_eq!(fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap(), lib);
        assert!(!ran.exists() && !scratch.0.join("util/checks").exists());
        return;
    }
    assert_eq!(
        outcome(&run("yo").0),
        (Some(1), vec!["util greets failed".to_owned()], [false, false])
    );
    assert_eq!(fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap(), lib);
    assert!(!scratch.0.join("util/checks").exists());
    let (output, written) = run("hi");
    assert_eq!(
        outcome(&output),
        (Some(0), vec!["util greets passed".to_owned()], [true, true])
    );
    assert_eq!(fs::read_to_string(scratch.0.join("util/src/lib.rs")).unwrap(), written);
    assert_eq!(fs::read_to_string(&ran).unwrap(), "ran\nran\n");
    assert_eq!(fs::read_to_string(scratch.0.join(expected)).unwrap(), "\"hi\"");
}

/// Contract: a draft starts no code of its user while a saved file has another name. The host keeps the saved paths
/// read-only, so a write through the other name changes the saved file. Catches a build script that writes a saved
/// file through a hard link outside the workspace, in a new copy of the workspace. Also catches a test that does so
/// when each action of its draft takes an earlier result. Oracle: the fixture. With the other name, each command
/// gives SR5038 and no verdict, and the saved file keeps its bytes. With one name, the test of the draft passes on
/// macOS. A host that cannot protect a saved file gives SR5038 for each such draft, so both refusals hold on each
/// Unix host.
#[cfg(unix)]
#[test]
fn a_draft_starts_no_code_of_its_user_while_a_saved_file_has_another_name() {
    let scratch = Scratch::new("draft-other-name");
    let name = "util/src/lib.rs";
    let file = scratch.0.join(name);
    let saved = fs::read_to_string(&file).unwrap();
    let top = scratch.0.parent().unwrap();
    let other = top.join("other-name.rs");
    // Each writer opens the other name and creates no file, so it writes only while that name exists.
    let write = format!(
        "std::fs::File::options().write(true).open({other:?})\
         .and_then(|mut file| std::io::Write::write_all(&mut file, b\"written\"))"
    );
    scratch.write("app/build.rs", &format!("fn main() {{ let _written = {write}; }}\n"));
    let main = fs::read(scratch.0.join("app/src/main.rs")).unwrap();
    let script = top.join("script.jsonl");
    fs::write(
        &script,
        edit_line("app/src/main.rs", Some(&main), Some("fn main() {}\n")),
    )
    .unwrap();
    let draft = format!("{saved}\n#[test] fn refresh() {{ let _written = {write}; }}\n");
    let test = top.join("test.jsonl");
    fs::write(&test, edit_line(name, Some(saved.as_bytes()), Some(&draft))).unwrap();
    let run = |args: &[&str]| {
        let output = scratch.sr(args);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let errors: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .map(|diagnostic| diagnostic.get("code").text().to_owned())
            .collect();
        assert_eq!(fs::read_to_string(&file).unwrap(), saved, "{stdout}");
        (output.status.code(), errors, records(&stdout, "candidate").len())
    };
    let check = [
        "check",
        "-p",
        "app",
        "--format",
        "json",
        "--edits",
        script.to_str().unwrap(),
    ];
    let edits = test.to_str().unwrap();
    let tests = [
        "test",
        "-p",
        "util",
        "--format",
        "json",
        "--edits",
        edits,
        "test:refresh",
    ];
    let refused = (Some(1), vec!["SR5038".to_owned()], 0);
    fs::hard_link(&file, &other).unwrap();
    assert_eq!(run(&check), refused);
    fs::remove_file(&other).unwrap();
    let (code, _, verdicts) = run(&tests);
    if cfg!(target_os = "macos") {
        assert_eq!((code, verdicts), (Some(0), 1));
    }
    fs::hard_link(&file, &other).unwrap();
    assert_eq!(run(&tests), refused);
}

/// A workspace of private members for `sr fix`: `app` uses `subject`, and `subject` uses `used`. `spare` and
/// `helper` are libraries that no source uses. No context enables the feature `loud`. The library of `doc` runs its
/// doctests.
fn fixable(name: &str) -> Scratch {
    let scratch = Scratch::new(name);
    let pin = pinned::channel();
    let members = ["subject", "app", "used", "spare", "doc", "helper"];
    scratch.write(
        "subrosa.toml",
        &format!("[workspace]\nmembers = {members:?}\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    for name in ["used", "spare", "helper"] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "pub fn id() -> u8 {\n    1\n}\n");
    }
    scratch.write(
        "subject/subrosa.toml",
        "[package]\nname = \"subject\"\n\n[deps]\nused = true\n# Only an old binary used it.\nspare = true\n\n\
         [features]\nloud = []\n\n[crates.subject]\nkind = \"lib\"\ndoctest = false\n",
    );
    scratch.write("subject/src/lib.rs", "pub fn value() -> u8 {\n    used::id()\n}\n");
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nsubject = true\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}\", subject::value());\n}\n",
    );
    scratch.write(
        "doc/subrosa.toml",
        "[package]\nname = \"doc\"\n\n[deps]\nhelper = { path = \"../helper\" }\n",
    );
    scratch.write("doc/src/lib.rs", "/// One.\npub fn one() -> u8 {\n    1\n}\n");
    scratch
}

/// Each `fix` record of `stdout`: its round, whether the workspace keeps it, each edit as `path base digest`,
/// and each fix as `code file change`. The edits and the fixes are sorted.
fn rounds_of(stdout: &str) -> Vec<(u64, bool, Vec<String>, Vec<String>)> {
    (records(stdout, "fix").into_iter().map(Json::parse))
        .map(|round| {
            let joined = |key: &str, members: [&str; 3]| {
                let mut lines: Vec<String> = (round.get(key).items().iter())
                    .map(|item| members.map(|member| item.get(member).text()).join(" "))
                    .collect();
                lines.sort_unstable();
                lines
            };
            let Json::Number(at) = round.get("round") else {
                panic!("a round with no number: {stdout}");
            };
            (
                *at,
                round.get("kept") == &Json::Bool(true),
                joined("edits", ["path", "base", "digest"]),
                joined("fixes", ["code", "file", "change"]),
            )
        })
        .collect()
}

/// A fix keeps each private feature available to callers and adds a check for each missing feature.
/// The next round can remove a dependency after every context checks it. A second fix writes and compiles nothing.
/// The file contents and digests below specify both rounds, including the move of the doctest dependency.
#[test]
fn sr_fix_writes_each_confirmed_fix_and_the_repeated_check_passes() {
    let scratch = fixable("fix");
    let read = |path: &str| fs::read(scratch.0.join(path)).unwrap();
    let original = fs::read_to_string(scratch.0.join("subject/subrosa.toml")).unwrap();
    scratch.write(
        "subject/subrosa.toml",
        &original.replace("loud = []", "loud = []\nsoft = []"),
    );
    let before = [read("subject/subrosa.toml"), read("doc/subrosa.toml")];
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let subject = "[package]\nname = \"subject\"\n\n[deps]\nused = true\n\n[features]\nloud = []\nsoft = []\n\n\
                   [crates.subject]\nkind = \"lib\"\ndoctest = false\n\n[policy]\nfeatures = [\"mode:default\", \"loud\", \"soft\"]\n";
    let between = subject.replace(
        "used = true\n",
        "used = true\n# Only an old binary used it.\nspare = true\n",
    );
    let doc = "[package]\nname = \"doc\"\n\n[test-deps]\nhelper = { path = \"../helper\" }\n";
    assert_eq!(
        [read("subject/subrosa.toml"), read("doc/subrosa.toml")],
        [subject.as_bytes(), doc.as_bytes()]
    );
    let sha = |bytes: &[u8]| subrosa::digest::Sha256::of(bytes).to_string();
    let edit = |path: &str, base: &[u8], new: &[u8]| format!("{path} {} {}", sha(base), sha(new));
    assert_eq!(
        rounds_of(&stdout),
        [
            (
                1,
                true,
                vec![
                    edit("doc/subrosa.toml", &before[1], doc.as_bytes()),
                    edit("subject/subrosa.toml", &before[0], between.as_bytes()),
                ],
                vec![
                    "SR4017 doc/subrosa.toml removed deps.helper".to_owned(),
                    "SR4017 doc/subrosa.toml set test-deps.helper = { path = \"../helper\" }".to_owned(),
                    "SR4019 subject/subrosa.toml set policy.features = [\"mode:default\", \"loud\", \"soft\"]"
                        .to_owned(),
                ]
            ),
            (
                2,
                true,
                vec![edit("subject/subrosa.toml", between.as_bytes(), subject.as_bytes())],
                vec!["SR4017 subject/subrosa.toml removed deps.spare".to_owned()]
            ),
        ]
    );
    // The doctests of `doc` can still use `helper`.
    let codes: Vec<String> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|record| format!("{} {}", record.get("code").text(), record.get("severity").text()))
        .collect();
    assert_eq!(codes, ["SR4016 warning"], "{stdout}");
    assert_eq!(
        scratch.sr(&["check", "--all-contexts", "--locked"]).status.code(),
        Some(0)
    );
    let trace = scratch.0.join("fix.trace.json");
    let again = scratch.sr(&["fix", "--trace", trace.to_str().unwrap()]);
    let stderr = String::from_utf8(again.stderr).unwrap();
    assert_eq!(
        (again.status.code(), again.stdout.is_empty()),
        (Some(0), true),
        "{stderr}"
    );
    assert!(stderr.contains(" · 0 changes in 0 files, 0 rounds\n"), "{stderr}");
    assert!(
        !fs::read_to_string(&trace).unwrap().contains("\"name\":\"rustc"),
        "a second fix compiles"
    );
    assert_eq!(
        [read("subject/subrosa.toml"), read("doc/subrosa.toml")],
        [subject.as_bytes(), doc.as_bytes()]
    );
}

/// A new feature check can expose a compiler error. The fix must restore both manifests and the lock.
/// The compiler error applies only to the newly checked feature. The original findings must remain.
/// The fixture supplies the saved manifests and lock. Keeping any edit after the compiler error changes those
/// bytes. The last note gives the message of the compiler, because no later check shows it.
#[test]
fn sr_fix_rolls_back_a_round_that_adds_an_error() {
    let scratch = fixable("fix-rollback");
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &format!("{root}\n[lints]\nwarnings = \"deny\"\n"));
    scratch.write(
        "subject/src/lib.rs",
        "pub fn value() -> u8 {\n    used::id()\n}\n\n#[cfg(feature = \"loud\")]\ncompile_error!(\"loud is broken\");\n",
    );
    assert_eq!(scratch.sr(&["check", "--all-contexts"]).status.code(), Some(1));
    let read = |path: &str| fs::read(scratch.0.join(path)).unwrap();
    let files = ["subject/subrosa.toml", "doc/subrosa.toml", "subrosa.lock"];
    let before = files.map(read);
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert_eq!(files.map(read), before);
    let rounds = rounds_of(&stdout);
    assert_eq!(
        (rounds.len(), rounds[0].1, &rounds[0].3),
        (
            1,
            false,
            &vec![
                "SR4017 doc/subrosa.toml removed deps.helper".to_owned(),
                "SR4017 doc/subrosa.toml set test-deps.helper = { path = \"../helper\" }".to_owned(),
                "SR4019 subject/subrosa.toml set policy.features = [\"mode:default\", \"loud\"]".to_owned(),
            ]
        )
    );
    let found = |code: &str| {
        (records(&stdout, "diagnostic").into_iter().map(Json::parse))
            .filter(|record| record.get("code").text() == code)
            .map(|record| {
                (
                    record.get("message").text().to_owned(),
                    record.get("notes").texts().join("\n"),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        found("SR5040"),
        [(
            "the fixes of round 1 add errors to the required check, so subrosa rolled them back".to_owned(),
            "subject: feature:loud: `subject` has errors\nsubject: SR4016: unused dependencies of package `subject` are unverified\n`subject/src/lib.rs`: loud is broken"
                .to_owned()
        )]
    );
    assert_eq!((found("SR4019").len(), found("SR4017").len()), (1, 1), "{stdout}");
}

/// Contract: `sr fix` writes only a fix that each required context confirms, and it moves one entry of a platform array
/// alone. The doctests keep each moved entry where its condition holds, with each feature and the default features.
/// `broken` fails to compile in its context `feature:extra`, so that context gives no facts, and its entry stays
/// unverified (SR4016). Each required context leaves the entry of the host in the `[[deps.spare]]` array of `arrays`
/// unused. Its doctests can still use it, so it moves to `[test-deps]` with its condition, and the other entry stays.
/// In `split`, the moved entry joins the `[test-deps]` entry of another condition in a platform array. In `merged`, the
/// `[test-deps]` entry of the same condition takes the feature and the default features of the moved entry. In
/// `forked`, `[test-deps]` takes the alias from another package for a condition that never holds with the host, so the
/// move is SR1031, and SR4017 stays. The command fails and gives the error of `broken`.
/// Catches a fix from the facts of a part of the contexts, a fix of each entry of a platform array for one
/// unused entry, the SR1031 that skipped such an entry or a move beside another condition (2026-12-04), a move that
/// takes a feature or the entry from the doctests, a platform array of two sources, and a silent pass. Oracle: the
/// fixture, by hand: the host is Unix or Windows, so one entry of each array applies, and no source uses `spare`.
#[test]
fn sr_fix_writes_only_what_each_context_confirms() {
    let scratch = fixable("fix-unconfirmed");
    let pin = pinned::channel();
    let members = ["broken", "arrays", "split", "merged", "forked", "spare"];
    scratch.write(
        "subrosa.toml",
        &format!("[workspace]\nmembers = {members:?}\n\n[toolchain]\nchannel = \"{pin}\"\n"),
    );
    scratch.write(
        "spare/subrosa.toml",
        "[package]\nname = \"spare\"\n\n[features]\nextra = []\n",
    );
    scratch.write(
        "broken/subrosa.toml",
        "[package]\nname = \"broken\"\n\n[deps]\nspare = true\n\n[features]\nextra = []\n\n[policy]\nfeatures = \
         \"each\"\n",
    );
    scratch.write(
        "broken/src/lib.rs",
        "#[cfg(feature = \"extra\")]\ncompile_error!(\"extra\");\n\npub fn one() -> u8 {\n    1\n}\n",
    );
    let (host, other) = if cfg!(unix) {
        ("unix", "windows")
    } else {
        ("windows", "unix")
    };
    let element = |when: &str| format!("[[deps.spare]]\npath = \"../spare\"\nwhen = \"cfg({when})\"\n");
    let package = |name: &str| format!("[package]\nname = \"{name}\"\n\n");
    let none = "{ path = \"../spare\", when = 'cfg(target_os = \"none\")' }";
    let moved = format!("{{ path = \"../spare\", when = \"cfg({host})\" }}");
    let forked = format!(
        "{}[deps]\nspare = {moved}\n\n[test-deps]\nspare = {{ path = \"../split\", package = \"split\", when = \
         'cfg(target_os = \"none\")' }}\n",
        package("forked")
    );
    for (member, manifest) in [
        (
            "arrays",
            format!("{}{}\n{}", package("arrays"), element("unix"), element("windows")),
        ),
        (
            "split",
            format!(
                "{}[deps]\nspare = {moved}\n\n[test-deps]\nspare = {none}\n",
                package("split")
            ),
        ),
        (
            "merged",
            format!(
                "{}[deps]\nspare = {{ path = \"../spare\", features = [\"extra\"] }}\n\n[test-deps]\nspare = {{ path = \
                 \"../spare\", default-features = false }}\n",
                package("merged")
            ),
        ),
        ("forked", forked.clone()),
    ] {
        scratch.write(&format!("{member}/subrosa.toml"), &manifest);
        scratch.write(&format!("{member}/src/lib.rs"), "pub fn one() -> u8 {\n    1\n}\n");
    }
    let read = |path: &str| fs::read_to_string(scratch.0.join(path)).unwrap();
    let broken = read("broken/subrosa.toml");
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    let joined = format!("[{none}, {moved}]");
    let features = "{ path = \"../spare\", features = [\"extra\"] }";
    assert_eq!(
        ["broken", "arrays", "split", "merged", "forked"].map(|member| read(&format!("{member}/subrosa.toml"))),
        [
            broken,
            format!(
                "{}{}\n[test-deps]\nspare = {moved}\n",
                package("arrays"),
                element(other)
            ),
            format!("{}[test-deps]\nspare = {joined}\n", package("split")),
            format!("{}[test-deps]\nspare = {features}\n", package("merged")),
            forked,
        ]
    );
    let index = usize::from(host == "windows");
    let rounds: Vec<_> = (rounds_of(&stdout).into_iter())
        .map(|(round, kept, _, fixes)| (round, kept, fixes))
        .collect();
    let fixes = vec![
        format!("SR4017 arrays/subrosa.toml removed deps.spare.{index}"),
        format!("SR4017 arrays/subrosa.toml set test-deps.spare = {moved}"),
        "SR4017 merged/subrosa.toml removed deps.spare".to_owned(),
        "SR4017 merged/subrosa.toml removed test-deps.spare.default-features".to_owned(),
        "SR4017 merged/subrosa.toml set test-deps.spare.features = [\"extra\"]".to_owned(),
        "SR4017 split/subrosa.toml removed deps.spare".to_owned(),
        format!("SR4017 split/subrosa.toml set test-deps.spare = {joined}"),
    ];
    assert_eq!(rounds, [(1, true, fixes)], "{stdout}");
    let diagnostics: Vec<Json> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
    // The library and its test harness.
    let errors = diagnostics
        .iter()
        .map(|record| record.get("message").get("message").text());
    assert_eq!(
        errors.filter(|text| !text.is_empty()).collect::<Vec<_>>(),
        ["extra"; 2],
        "{stdout}"
    );
    let found: Vec<String> = (diagnostics.iter())
        .filter(|record| record.get("code").text().starts_with("SR"))
        .map(|record| {
            let fields = ["code", "severity", "message"].map(|key| record.get(key).text().to_owned());
            format!(
                "{} {}",
                fields.join(" "),
                record.get("notes").texts().first().copied().unwrap_or_default()
            )
        })
        .collect();
    let doctests = |package: &str| {
        format!(
            "SR4016 warning the doctests of package `{package}` leave test dependencies unverified toolchain `{pin}` \
             keeps no record of the dependencies that doctests use"
        )
    };
    let unmet = |package: &str| {
        format!(
            "SR4016 warning the required contexts of package `{package}` leave conditional dependencies unverified no \
             required context meets the condition of these entries"
        )
    };
    assert_eq!(
        found,
        [
            "SR1031 warning subrosa fixes no `deps.spare` in `forked/subrosa.toml` its fix moves it to `[test-deps]`, \
             which takes its alias from another package or source"
                .to_owned(),
            "SR5003 error build failed · 2 crates had errors (broken, broken) in context `broken: feature:extra`"
                .to_owned(),
            doctests("arrays"),
            unmet("arrays"),
            format!(
                "SR4017 error dependency `spare` of package `forked` is unused in every required context the entry is \
                 `spare` in `[deps]`, when `cfg({host})`"
            ),
            unmet("forked"),
            doctests("merged"),
            doctests("split"),
            unmet("split"),
            "SR4016 error unused dependencies of package `broken` are unverified a compile of a required context left \
             no result"
                .to_owned(),
        ],
        "{stdout}"
    );
}

/// [`fixable`] with the member `racer`, whose build script the caller writes, and the file `race` beside the root,
/// which the script removes to act once. Gives the scratch and the path of `race`.
fn with_racer(name: &str) -> (Scratch, PathBuf) {
    let scratch = fixable(name);
    let race = scratch.0.parent().unwrap().join("race");
    fs::write(&race, "").unwrap();
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace("\"helper\"]", "\"helper\", \"racer\"]"));
    scratch.write("racer/subrosa.toml", "[package]\nname = \"racer\"\n");
    scratch.write("racer/src/lib.rs", "");
    (scratch, race)
}

/// [`with_racer`], whose build script reads `racer/data.txt` and the manifest of `doc`. Then it waits for the test
/// once, when that manifest holds `when`: it writes `started`, and goes on when `go` exists. Gives the scratch with the
/// paths of `started` and `go`.
fn racer(name: &str, when: &str) -> (Scratch, PathBuf, PathBuf) {
    let (scratch, race) = with_racer(name);
    let (started, go) = (race.with_file_name("started"), race.with_file_name("go"));
    scratch.write("racer/data.txt", "one\n");
    let (data, manifest) = (scratch.0.join("racer/data.txt"), scratch.0.join("doc/subrosa.toml"));
    scratch.write(
        "racer/build.rs",
        &format!(
            "fn main() {{\n    std::fs::read({data:?}).unwrap();\n    \
             let manifest = std::fs::read_to_string({manifest:?}).unwrap();\n    \
             if manifest.contains({when:?}) && std::fs::remove_file({race:?}).is_ok() {{\n        \
             std::fs::write({started:?}, \"\").unwrap();\n        \
             let start = std::time::Instant::now();\n    while std::fs::remove_file({go:?}).is_err() {{\n        assert!(start.elapsed().as_secs() < 300, \"the test did not release the fixture\");\n            \
             std::thread::sleep(std::time::Duration::from_millis(10));\n        }}\n    }}\n}}\n"
        ),
    );
    (scratch, started, go)
}

/// The output of `sr fix --format json` in `scratch`, with `write` as another writer while the build script of `racer`
/// waits for the test ([`racer`]).
fn raced(scratch: &Scratch, (started, go): (&Path, &Path), write: impl FnOnce()) -> Output {
    let log = started.with_file_name("fix.log");
    let mut child = (scratch.command(&["fix", "--format", "json"]))
        .stdout(std::process::Stdio::piped())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    await_file(started, &mut child, &log);
    write();
    fs::write(go, "").unwrap();
    child.wait_with_output().unwrap()
}

/// Each SR5032 and SR5040 of `stdout`, as `code message`.
fn stale_of(stdout: &str) -> Vec<String> {
    (records(stdout, "diagnostic").into_iter().map(Json::parse))
        .filter(|record| ["SR5032", "SR5040"].contains(&record.get("code").text()))
        .map(|record| format!("{} {}", record.get("code").text(), record.get("message").text()))
        .collect()
}

/// Contract: `sr fix` writes a round only while each file that its check read
/// holds. The test changes `doc/subrosa.toml` once while the build script of `racer` reads it in the required check, as
/// another writer does. SR5032 names the file, no file of the round changes, and the manifest keeps the bytes of that
/// writer. Catches a fix that overwrites a concurrent edit, a round from a check that saw a change, a part of a round
/// that goes in, and a silent pass. Oracle: the fixture, by hand: the script waits for the test in its first run alone.
/// A write of the script itself is a write of the build, so the test writes the file.
#[test]
fn sr_fix_keeps_a_concurrent_edit() {
    let (scratch, started, go) = racer("fix-race", "");
    let read = |path: &str| fs::read(scratch.0.join(path)).unwrap();
    let (subject, doc) = (read("subject/subrosa.toml"), read("doc/subrosa.toml"));
    let edited = [&doc[..], b"# edited\n"].concat();
    let output = raced(&scratch, (&started, &go), || {
        fs::write(scratch.0.join("doc/subrosa.toml"), &edited).unwrap();
    });
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert_eq!(
        (read("subject/subrosa.toml"), read("doc/subrosa.toml")),
        (subject, edited)
    );
    assert_eq!(records(&stdout, "fix"), Vec::<&str>::new());
    assert_eq!(
        stale_of(&stdout),
        ["SR5032 `doc/subrosa.toml` changed while subrosa used it"],
        "{stdout}"
    );
}

/// Contract: a round goes back when the check after it read a file while another writer
/// changed it, and the error is the SR5032 of that check, which names the file. Round 1 moves the entry of `doc` to
/// `[test-deps]`, so the build script of `racer` runs again in the check after it. The test changes `racer/data.txt`
/// while that script reads it. Catches a round that a check of two states keeps, the error of a round that adds an
/// error (SR5040) in place of SR5032, a rollback that takes the bytes of the other writer, and a build script that
/// cannot run again after a round changes the facts of the project (Windows refused the new link of the facts). Oracle:
/// the fixture, by hand: only the check after round 1 sees `[test-deps]` in the manifest of `doc`.
#[test]
fn sr_fix_rolls_back_a_round_whose_check_sees_another_writer() {
    let (scratch, started, go) = racer("fix-race-after", "[test-deps]");
    let read = |path: &str| fs::read(scratch.0.join(path)).unwrap();
    let files = ["subject/subrosa.toml", "doc/subrosa.toml"];
    let before = files.map(read);
    let output = raced(&scratch, (&started, &go), || {
        fs::write(scratch.0.join("racer/data.txt"), "two\n").unwrap();
    });
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert_eq!((files.map(read), read("racer/data.txt")), (before, b"two\n".to_vec()));
    let rounds = rounds_of(&stdout);
    assert_eq!((rounds.len(), rounds[0].1), (1, false), "{stdout}");
    assert_eq!(
        stale_of(&stdout),
        ["SR5032 `racer/data.txt` changed while subrosa used it"],
        "{stdout}"
    );
}

/// Contract: a file that a build script writes is a write of the build, at the file that the kernel wrote. The script
/// of `racer` adds a line to the manifest of `doc` in the required check, once through `../doc` from its working
/// directory, and once through `shared`, a link to `../doc`. So `sr fix` takes the bytes of the script as its input,
/// keeps each round, and the manifest keeps the line. Each case runs again from the root in another spelling
/// ([`spelled_root`]). The write then names the real path, and the command reads the file in the spelling of its root.
/// Catches a write of the build that counts as another writer (SR5032), because the trace names it with `..` (Unix) or
/// through a link (each host). Catches a read after the write that takes the bytes that the run kept from before it, so
/// the edit of the round has a stale base (SR5032), as under a `TEMP` with a short name on Windows. Oracle: the
/// fixture, by hand, and the fix of `doc` in `sr_fix_writes_each_confirmed_fix_and_the_repeated_check_passes` with the
/// line of the script, which stays in `[deps]`.
#[test]
fn a_write_of_a_build_script_is_a_write_of_the_build_in_each_spelling() {
    for (name, through, spelled) in [
        ("fix-own-up", "../doc", false),
        ("fix-own-link", "shared", false),
        ("fix-own-up-spelled", "../doc", true),
        ("fix-own-link-spelled", "shared", true),
    ] {
        let (scratch, race) = with_racer(name);
        let manifest = format!("{through}/subrosa.toml");
        scratch.write(
            "racer/build.rs",
            &format!(
                "use std::io::Write as _;\n\nfn main() {{\n    if std::fs::remove_file({race:?}).is_ok() {{\n        \
                 let mut file = std::fs::OpenOptions::new().append(true).open({manifest:?}).unwrap();\n        \
                 file.write_all(b\"# edited\\n\").unwrap();\n    }}\n}}\n"
            ),
        );
        if through == "shared" {
            link_dir(&scratch.0.join("doc"), &scratch.0.join("racer").join("shared"));
        }
        let mut fix = scratch.command(&["fix", "--format", "json"]);
        if spelled {
            fix.current_dir(spelled_root(&scratch.0));
        }
        let output = fix.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            (output.status.code(), stale_of(&stdout)),
            (Some(0), Vec::<String>::new()),
            "{stdout}"
        );
        assert_eq!(
            fs::read_to_string(scratch.0.join("doc/subrosa.toml")).unwrap(),
            "[package]\nname = \"doc\"\n\n[deps]\n# edited\n\n[test-deps]\nhelper = { path = \"../helper\" }\n",
            "{through}"
        );
    }
}

/// The directory `dir` in another spelling: on Windows its short name, or a junction to it where the volume has
/// no short names, and on Unix a symlink to it.
fn spelled_root(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let short = Command::new("cmd")
            .raw_arg(format!("/c for %I in (\"{}\") do @echo %~sI", dir.display()))
            .output()
            .unwrap();
        let short = PathBuf::from(String::from_utf8(short.stdout).unwrap().trim());
        if short != dir {
            return short;
        }
    }
    let link = dir.with_extension("spelled");
    link_dir(dir, &link);
    link
}

/// A successful recheck cannot detect a lost comment. Keep each warning and apply the three independent edits.
/// A trailing comment, a quoted URL and a multibyte prefix must leave the edited bytes eligible.
#[test]
fn sr_fix_keeps_comments_in_attributes_and_expressions() {
    let scratch = Scratch::new("fix-comments");
    scratch.root(&["sample"], "");
    scratch.write(
        "sample/subrosa.toml",
        r#"[package]
name = "sample"

[lints.clippy]
unnecessary_clippy_cfg = "warn"
deprecated_cfg_attr = "warn"
deprecated_clippy_cfg_attr = "warn"
double_parens = "warn"
let_with_type_underscore = "warn"
"#,
    );
    let source = r#"#![expect(unused_parens, reason = "compare the Clippy suggestions")]
#[cfg_attr(clippy, warn(clippy::unwrap_used /* inside */))] // keep this
pub fn plain() {}
#[cfg_attr(clippy,
    /* rationale */ warn(clippy::unwrap_used /* inside */)
)]
pub fn documented() {}
#[cfg_attr(rustfmt, /* format */ rustfmt_skip)]
pub fn format() {}
#[cfg(feature /* legacy */ = "cargo-clippy")]
pub fn old() {}
pub fn f(x: u32) -> u32 {
    let n: /* infer */ _ = x;
    let _ = core::hint::black_box((/* retain */ x));
    let _ = core::hint::black_box(("https://example.com"));
    let _ = "λ"; let y: _ = n;
    y + 1
}
"#;
    let file = "sample/src/lib.rs";
    scratch.write(file, source);
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert_eq!(
        fs::read_to_string(scratch.0.join(file)).unwrap(),
        source
            .replace(
                "#[cfg_attr(clippy, warn(clippy::unwrap_used /* inside */))]",
                "#[warn(clippy::unwrap_used /* inside */)]"
            )
            .replace("(\"https://example.com\")", "\"https://example.com\"")
            .replace("let y: _", "let y"),
        "{stdout}"
    );
    let records = records(&stdout, "diagnostic")
        .into_iter()
        .map(Json::parse)
        .collect::<Vec<_>>();
    for rule in [
        "unnecessary_clippy_cfg",
        "deprecated_cfg_attr",
        "deprecated_clippy_cfg_attr",
        "double_parens",
        "let_with_type_underscore",
    ] {
        let code = format!("clippy::{rule}");
        let row = records
            .iter()
            .find(|row| row.get("message").get("code").get("code").text() == code)
            .unwrap_or_else(|| panic!("missing {code}: {stdout}"));
        assert_eq!(row.get("suggestions"), &Json::Null, "{code}");
        let advice = format!("review `{code}` at `{file}:");
        assert!(
            records
                .iter()
                .any(|row| row.get("code").text() == "SR1031" && row.get("message").text().starts_with(&advice)),
            "{code}: {stdout}"
        );
    }
}

/// All required contexts can agree on an edit that changes the program. Preserve the warning and its
/// source, explain each risk once, and still apply an independent comparison that preserves NaN behavior.
#[test]
fn sr_fix_preserves_behavior_when_clippy_changes_the_result() {
    let scratch = Scratch::new("fix-behavior");
    scratch.root(&["sample"], "\n[lints.clippy]\n");
    scratch.write("sample/subrosa.toml", "[package]\nname = \"sample\"\n");
    let source = r#"pub fn invert() -> i32 {
    let bytes = [128];
    let v = bytes[0] + 0u8;
    i32::from(!v)
}
pub fn differs(a: f64, b: f64) -> bool {
    a > b || a < b
}
pub fn address() -> usize {
    let p = 1 as *const u32;
    p.addr()
}
pub fn second() -> Option<i32> {
    let mut count = 0;
    [3, 5, 7].into_iter().filter(move |_| {
        count += 1;
        count <= 2
    }).last()
}
#[track_caller]
pub fn caller(n: Option<u32>) -> Option<u32> {
    match n {
        Some(_) => Some(std::panic::Location::caller().line()),
        None => None,
    }
}
pub fn at_least(a: f64, b: f64) -> bool { a > b || a == b }
"#;
    let file = "sample/src/lib.rs";
    scratch.write(file, source);
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert_eq!(
        fs::read_to_string(scratch.0.join(file)).unwrap(),
        source.replace("a > b || a == b", "a >= b")
    );
    // An editor can also read the applicability in the compiler message.
    let records = records(&stdout, "diagnostic")
        .into_iter()
        .map(Json::parse)
        .collect::<Vec<_>>();
    let identity = records
        .iter()
        .find(|row| row.get("message").get("code").get("code").text() == "clippy::identity_op")
        .unwrap();
    assert_eq!(identity.get("suggestions"), &Json::Null);
    let replacements = identity
        .get("message")
        .get("children")
        .items()
        .iter()
        .flat_map(|child| child.get("spans").items())
        .filter_map(|span| match span.get("suggested_replacement") {
            Json::Text(text) => Some((text.as_str(), span.get("suggestion_applicability").text())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(replacements, [("bytes[0]", "MaybeIncorrect")]);
    let mut reviews = records
        .into_iter()
        .filter(|row| row.get("code").text() == "SR1031")
        .map(|row| row.get("message").text().to_owned())
        .collect::<Vec<_>>();
    reviews.sort();
    assert_eq!(
        reviews,
        [
            "review `clippy::double_comparisons` at `sample/src/lib.rs:7:5`",
            "review `clippy::double_ended_iterator_last` at `sample/src/lib.rs:18:8`",
            "review `clippy::identity_op` at `sample/src/lib.rs:3:13`",
            "review `clippy::manual_dangling_ptr` at `sample/src/lib.rs:10:13`",
            "review `clippy::manual_map` at `sample/src/lib.rs:22:5`",
        ]
    );
}

/// Contract: `sr fix` writes each machine-applicable suggestion of a warning of rustc
/// that each compile of each required context that reads its file gives on the same bytes. It reads the suggestions
/// from the records of the check, and it compiles nothing to find them. The import of `Debug` is unused only where
/// `loud` is off, so the context `feature:loud` gives no such fix: SR1031 names it at its line after the round, and the
/// import stays. The command
/// passes, because each finding left is a warning. Then a context whose check fails has no result, so no suggestion has
/// each confirmation, and no file changes. Catches a fix that one context alone confirms, a lost or doubled edit of two
/// suggestions in one file, and a fix of a suggestion that the check of a part of the contexts gives.
/// Oracle: the source, by hand, and the suggestions of the pinned rustc for an unused import and an unused `mut`.
#[test]
fn sr_fix_writes_each_suggestion_of_rustc_that_each_compile_confirms() {
    let scratch = Scratch::new("fix-source");
    scratch.root(&["shown"], "");
    scratch.write(
        "shown/subrosa.toml",
        "[package]\nname = \"shown\"\n\n[features]\nloud = []\n\n[policy]\nfeatures = \"each\"\n",
    );
    let tail = "pub fn one() -> u8 {\n    let mut x = 1;\n    x\n}\n\n#[cfg(feature = \"loud\")]\npub fn show(value: \
                impl Debug) -> String {\n    format!(\"{value:?}\")\n}\n";
    let source = format!("use std::collections::HashMap;\nuse std::fmt::Debug;\n\n{tail}");
    scratch.write("shown/src/lib.rs", &source);
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let fixed = format!("use std::fmt::Debug;\n\n{}", tail.replace("let mut x", "let x"));
    assert_eq!(fs::read_to_string(scratch.0.join("shown/src/lib.rs")).unwrap(), fixed);
    let sha = |text: &str| subrosa::digest::Sha256::of(text.as_bytes()).to_string();
    assert_eq!(
        rounds_of(&stdout),
        [(
            1,
            true,
            vec![format!("shown/src/lib.rs {} {}", sha(&source), sha(&fixed))],
            vec![
                "unused_imports shown/src/lib.rs 1:1: unused import: `std::collections::HashMap`".to_owned(),
                "unused_mut shown/src/lib.rs 5:9: variable does not need to be mutable".to_owned(),
            ]
        )]
    );
    let skipped = |stdout: &str| -> Vec<[String; 3]> {
        (records(stdout, "diagnostic").into_iter().map(Json::parse))
            .filter(|record| record.get("code").text() == "SR1031")
            .map(|record| {
                let notes = record.get("notes").texts().join("\n");
                [
                    record.get("severity").text().to_owned(),
                    record.get("message").text().to_owned(),
                    notes,
                ]
            })
            .collect()
    };
    assert_eq!(
        skipped(&stdout),
        [[
            "warning".to_owned(),
            "subrosa fixes no `unused_imports` at `shown/src/lib.rs:1`".to_owned(),
            "context `shown: feature:loud` compiles the file and gives no such fix".to_owned()
        ]]
    );
    let manifest =
        "[package]\nname = \"shown\"\n\n[features]\nloud = []\nbroken = []\n\n[policy]\nfeatures = \"each\"\n";
    scratch.write("shown/subrosa.toml", manifest);
    let broken =
        format!("use std::collections::BTreeMap;\n{fixed}\n#[cfg(feature = \"broken\")]\ncompile_error!(\"no\");\n");
    scratch.write("shown/src/lib.rs", &broken);
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert_eq!(fs::read_to_string(scratch.0.join("shown/src/lib.rs")).unwrap(), broken);
    assert_eq!(records(&stdout, "fix"), Vec::<&str>::new());
    let unknown = |line: u32| {
        [
            "warning".to_owned(),
            format!("subrosa fixes no `unused_imports` at `shown/src/lib.rs:{line}`"),
            "context `shown: feature:broken` has no result of its check".to_owned(),
        ]
    };
    assert_eq!(skipped(&stdout), [unknown(1), unknown(2)]);
}

/// `sr fix` must edit only the file below the root. A `#[path]` module above it also has an unused `mut`.
/// A relative name with `..` must not permit an external write. Windows removes those steps from the recorded path.
/// A mismatch with the compiler span must not discard the verified edit inside the project.
#[test]
fn sr_fix_writes_no_file_above_the_root() {
    let scratch = Scratch::new("fix-above");
    scratch.root(&["shown"], "");
    scratch.write("shown/subrosa.toml", "[package]\nname = \"shown\"\n");
    let source = "#[path = \"../../../above.rs\"]\nmod above;\n\npub use above::one;\n\n\
                  pub fn two() -> u8 {\n    let mut y = 2;\n    y\n}\n";
    scratch.write("shown/src/lib.rs", source);
    let above = scratch.0.parent().unwrap().join("above.rs");
    let outside = "pub fn one() -> u8 {\n    let mut x = 1;\n    x\n}\n";
    fs::write(&above, outside).unwrap();
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let fixed = source.replace("let mut y", "let y");
    let sha = |text: &str| subrosa::digest::Sha256::of(text.as_bytes()).to_string();
    assert_eq!(
        (
            fs::read_to_string(&above).unwrap().as_str(),
            fs::read_to_string(scratch.0.join("shown/src/lib.rs")).unwrap(),
            rounds_of(&stdout)
        ),
        (
            outside,
            fixed.clone(),
            vec![(
                1,
                true,
                vec![format!("shown/src/lib.rs {} {}", sha(source), sha(&fixed))],
                vec!["unused_mut shown/src/lib.rs 7:9: variable does not need to be mutable".to_owned()]
            )]
        )
    );
}

/// Contract: `sr fix` moves the test layout of Cargo (SR1018) into the native layout:
/// one test crate, `tests/main.rs`, with a `#[path]` module for each test crate of `tests/`, so each file keeps its own
/// `mod common;`. A crate that a module cannot hold stays declared, with its kind and its path: `gamma` has a crate
/// attribute, `delta` runs with no harness, and `theta` has its own fixture, so a merge would leave it without its
/// program. `heap` has a global allocator, a module of `kappa` exports a symbol, and `iota` reads the snapshot file of
/// its module path, so each of them needs its own program. The repeated required check has no SR1018 for the package, and
/// `sr test` runs each test. `seeded` keeps its layout with SR1031, because `proptest` finds the seeds beside a test only
/// while no `tests/main.rs` exists. `strict` denies a crate without documentation, and `clippy::duplicate_mod` finds the
/// `mod common;` of two files, so `tests/main.rs` has a first line and accepts that lint: else the fix goes back
/// (SR5040). Catches a `mod` that loses the module of its file, a converted crate attribute or
/// `main`, a module name with `-`, a lost test, a passing test that fails after the fix, saved seeds that no test reads,
/// a string or an inline snapshot that keeps a file separate, and a layout that stays. Oracle: the fixture, by hand, the
/// Rust reference (Modules, the `path` attribute): a module that `path` names resolves its own `mod` items as a `mod.rs`
/// file does, and the documentation of `FileFailurePersistence::SourceParallel` of proptest 1.12.
#[test]
fn sr_fix_moves_the_test_layout_of_cargo_into_one_test_crate() {
    let scratch = Scratch::new("fix-layout");
    scratch.root(
        &["layered", "seeded", "strict"],
        "[test.groups.client]\ntests = [\"crate:theta kind:test\"]\nfixtures = [\"CLIENT=layered/client\"]\n",
    );
    let seeded = "[package]\nname = \"seeded\"\ntest-layout = \"cargo\"\n";
    scratch.write("seeded/subrosa.toml", seeded);
    scratch.write("seeded/tests/seeds.rs", "#[test]\nfn holds() {}\n");
    scratch.write("seeded/tests/seeds.proptest-regressions", "cc 00\n");
    let strict = "[package]\nname = \"strict\"\ntest-layout = \"cargo\"\n\n[lints]\nmissing_docs = \"deny\"\n";
    scratch.write("strict/subrosa.toml", strict);
    scratch.write("strict/tests/one.rs", "//! One.\n\n#[test]\nfn holds() {}\n");
    scratch.write("layered/src/bin/client.rs", "fn main() {}\n");
    scratch.write(
        "layered/subrosa.toml",
        "[package]\nname = \"layered\"\ntest-layout = \"cargo\"\n\n[crates.delta]\nharness = false\n",
    );
    let library = r#"pub fn two() -> u8 {
    2
}

#[macro_export]
macro_rules! assert_snapshot {
    ($value:expr) => {
        let file = format!("tests/snapshots/{}.snap", module_path!().replace("::", "__"));
        assert_eq!(std::fs::read_to_string(file).unwrap(), $value);
    };
    ($value:expr, @$text:literal) => {
        assert_eq!($text, $value);
    };
}
"#;
    scratch.write("layered/src/lib.rs", library);
    scratch.write("layered/tests/snapshots/iota.snap", "text");
    scratch.write("layered/tests/common/mod.rs", "pub fn one() -> u8 {\n    1\n}\n");
    scratch.write(
        "layered/tests/exported/mod.rs",
        "#[unsafe(no_mangle)]\npub extern \"C\" fn layered_exported() -> u8 {\n    1\n}\n",
    );
    let test = |name: &str, body: &str| format!("#[test]\nfn {name}() {{\n    assert_eq!({body});\n}}\n");
    let files = [
        (
            "alpha.rs",
            format!("mod common;\n\n{}", test("adds", "layered::two(), common::one() + 1")),
        ),
        (
            "beta.rs",
            format!(
                "//! Beta.\n#![allow(dead_code)]\nmod common;\n\n{}",
                test("halves", "common::one(), 1")
            ),
        ),
        (
            "gamma.rs",
            format!("#![cfg_attr(any(), feature(test))]\n\n{}", test("stays", "1, 1")),
        ),
        (
            "delta.rs",
            "fn main() {\n    assert_eq!(layered::two(), 2);\n}\n".to_owned(),
        ),
        (
            "heap.rs",
            format!(
                "#[global_allocator]\nstatic HEAP: std::alloc::System = std::alloc::System;\n\n{}",
                test("allocates", "vec![1].len(), 1")
            ),
        ),
        (
            "iota.rs",
            "#[test]\nfn shows() {\n    layered::assert_snapshot!(\"text\");\n}\n".to_owned(),
        ),
        (
            "kappa.rs",
            format!(
                "mod exported;\n\n{}",
                test("exports", "exported::layered_exported(), 1")
            ),
        ),
        (
            "my-epsilon.rs",
            "#[test]\nfn dashes() {\n    layered::assert_snapshot!(\"fn main() {}\", @\"fn main() {}\");\n}\n"
                .to_owned(),
        ),
        (
            "theta.rs",
            test(
                "reads",
                r#"std::path::PathBuf::from(std::env::var_os("CLIENT").unwrap()).file_stem().unwrap(), "client""#,
            ),
        ),
    ];
    for (file, text) in &files {
        scratch.write(&format!("layered/tests/{file}"), text);
    }
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let read = |path: &str| fs::read_to_string(scratch.0.join(path)).unwrap();
    let main = "//! The tests of `layered`.\n\n// Each test file keeps its own copy of a shared module.\n\
                #![allow(clippy::duplicate_mod)]\n\n#[path = \"alpha.rs\"]\nmod alpha;\n#[path = \"beta.rs\"]\nmod beta;\n\
                #[path = \"my-epsilon.rs\"]\nmod my_epsilon;\n";
    assert_eq!(read("layered/tests/main.rs"), main);
    let main = "//! The tests of `strict`.\n\n#[path = \"one.rs\"]\nmod one;\n";
    assert_eq!(read("strict/tests/main.rs"), main);
    let manifest = "[package]\nname = \"layered\"\n\n[crates.delta]\nharness = false\nkind = \"test\"\npath = \
                    \"tests/delta.rs\"\n\n[crates.gamma]\nkind = \"test\"\npath = \"tests/gamma.rs\"\n\n\
                    [crates.heap]\nkind = \"test\"\npath = \"tests/heap.rs\"\n\n\
                    [crates.iota]\nkind = \"test\"\npath = \"tests/iota.rs\"\n\n\
                    [crates.kappa]\nkind = \"test\"\npath = \"tests/kappa.rs\"\n\n\
                    [crates.theta]\nkind = \"test\"\npath = \"tests/theta.rs\"\n";
    assert_eq!(read("layered/subrosa.toml"), manifest);
    assert_eq!(read("seeded/subrosa.toml"), seeded);
    assert!(!scratch.0.join("seeded/tests/main.rs").exists());
    for (file, text) in &files {
        assert_eq!(&read(&format!("layered/tests/{file}")), text);
    }
    let rounds = rounds_of(&stdout);
    assert_eq!(
        (rounds.len(), rounds[0].1, &rounds[0].3),
        (
            1,
            true,
            &vec![
                "SR1018 layered/subrosa.toml removed package.test-layout".to_owned(),
                "SR1018 layered/subrosa.toml set crates.delta.kind = \"test\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.delta.path = \"tests/delta.rs\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.gamma.kind = \"test\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.gamma.path = \"tests/gamma.rs\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.heap.kind = \"test\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.heap.path = \"tests/heap.rs\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.iota.kind = \"test\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.iota.path = \"tests/iota.rs\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.kappa.kind = \"test\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.kappa.path = \"tests/kappa.rs\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.theta.kind = \"test\"".to_owned(),
                "SR1018 layered/subrosa.toml set crates.theta.path = \"tests/theta.rs\"".to_owned(),
                "SR1018 layered/tests/main.rs made it with the modules `alpha`, `beta`, `my_epsilon`".to_owned(),
                "SR1018 strict/subrosa.toml removed package.test-layout".to_owned(),
                "SR1018 strict/tests/main.rs made it with the modules `one`".to_owned(),
            ]
        )
    );
    let warned = coded(stdout.as_bytes());
    assert!(
        !warned.iter().any(|shown| shown.starts_with("SR1018 `layered`")),
        "{stdout}"
    );
    let kept = "SR1031 subrosa fixes no test layout of Cargo in `seeded/subrosa.toml`".to_owned();
    assert!(warned.contains(&kept), "{stdout}");
    let moves = "move it to `seeded/proptest-regressions/seeds.txt`, and run `sr fix` again";
    assert!(stdout.contains(moves), "{stdout}");
    let tested = scratch.sr(&["test", "--format", "json"]);
    let stdout = String::from_utf8(tested.stdout).unwrap();
    assert_eq!(tested.status.code(), Some(0), "{stdout}");
    let mut cases: Vec<String> = (records(&stdout, "case").into_iter().map(Json::parse))
        .map(|case| ["crate", "name", "outcome"].map(|key| case.get(key).text()).join(" "))
        .collect();
    cases.sort_unstable();
    assert_eq!(
        cases,
        [
            "delta delta passed",
            "gamma stays passed",
            "heap allocates passed",
            "iota shows passed",
            "kappa exports passed",
            "layered alpha::adds passed",
            "layered beta::halves passed",
            "layered my_epsilon::dashes passed",
            "seeds holds passed",
            "strict one::holds passed",
            "theta reads passed",
        ]
    );
}

/// Contract: `sr fix --baseline` keeps each unused entry in the allowance of its
/// package in the root manifest, a new one with the reason `baseline`, and writes no other fix. Each fix of `sr fix`,
/// also with `--baseline`, takes each stale alias from its allowance, and an allowance with no alias left goes with the
/// comments above its header, also one of a package that the project does not have. Each other byte stays, and the lock
/// stays: an allowance is no input of a resolve. Each repeated required check passes, and a second run changes nothing.
/// Catches a baseline that removes an entry, a stale alias that stays, an allowance with no alias, an edit of another
/// byte of the root manifest, a lost comment of the manifest, and a lock that an allowance changes.
/// Oracle: the fixture by hand. `subject` and `extra` each use `used` at first, and no crate uses `spare`. `subject`
/// declares no `ghost`, and the project has no package `gone`.
#[test]
fn sr_fix_keeps_a_baseline_and_removes_each_stale_alias() {
    let scratch = Scratch::new("baseline");
    let head = manifest(&["subject", "extra", "used", "spare"], "");
    let element = |package: &str, aliases: &str, reason: &str| {
        format!(
            "\n[[policy.allow.unused-dependencies]]\npackage = \"{package}\"\naliases = [{aliases}]\nreason = \"{reason}\"\n"
        )
    };
    let root = format!(
        "{head}\n# Kept by hand.{}{}",
        element("gone", "\"spare\"", "kept"),
        element("subject", "\"used\", \"ghost\"", "kept")
    );
    scratch.write("subrosa.toml", &root);
    for name in ["used", "spare"] {
        scratch.write(
            &format!("{name}/subrosa.toml"),
            &format!("[package]\nname = \"{name}\"\n"),
        );
        scratch.write(&format!("{name}/src/lib.rs"), "pub fn id() -> u8 {\n    1\n}\n");
    }
    let manifest = |name: &str, deps: &str| {
        format!("[package]\nname = \"{name}\"\n\n[deps]\n{deps}\n[crates.{name}]\nkind = \"lib\"\ndoctest = false\n")
    };
    scratch.write(
        "subject/subrosa.toml",
        &manifest("subject", "used = true\nspare = true\n"),
    );
    scratch.write("extra/subrosa.toml", &manifest("extra", "used = true\n"));
    let uses = |names: &[&str]| {
        let calls: Vec<String> = names.iter().map(|name| format!("{name}::id()")).collect();
        format!("pub fn id() -> u8 {{\n    {}\n}}\n", calls.join(" + "))
    };
    scratch.write("subject/src/lib.rs", &uses(&["used"]));
    scratch.write("extra/src/lib.rs", &uses(&["used"]));
    let read = |path: &str| fs::read_to_string(scratch.0.join(path)).unwrap();
    // The exit status, each fix of each round, and the codes of the repeated required check.
    let fix = |args: &[&str]| {
        let mut all = vec!["fix", "--format", "json"];
        all.extend(args);
        let output = scratch.sr(&all);
        let stdout = String::from_utf8(output.stdout).unwrap();
        let fixes: Vec<String> = rounds_of(&stdout).into_iter().flat_map(|(.., fixes)| fixes).collect();
        let codes: Vec<String> = coded(stdout.as_bytes())
            .into_iter()
            .filter(|code| code.starts_with("SR40"))
            .collect();
        (output.status.code(), fixes, codes)
    };
    let set = |index: usize, aliases: &str| {
        format!("SR4017 subrosa.toml set policy.allow.unused-dependencies.{index}.aliases = [{aliases}]")
    };
    let removed = |index: usize| format!("SR4025 subrosa.toml removed policy.allow.unused-dependencies.{index}");
    assert_eq!(
        fix(&["--baseline"]),
        (Some(0), vec![set(1, "\"spare\""), removed(0)], Vec::new())
    );
    let baseline = format!("{head}{}", element("subject", "\"spare\"", "kept"));
    assert_eq!(read("subrosa.toml"), baseline);
    let lock = read("subrosa.lock");
    assert_eq!(fix(&["--baseline"]), (Some(0), Vec::new(), Vec::new()));
    assert_eq!(read("subrosa.toml"), baseline);
    scratch.write("subject/src/lib.rs", &uses(&["used", "spare"]));
    scratch.write("extra/src/lib.rs", &uses(&[]).replace("    \n", "    1\n"));
    let pushed = "SR4017 subrosa.toml set policy.allow.unused-dependencies.0 = { package = \"extra\", aliases = \
                  [\"used\"], reason = \"baseline\" }";
    assert_eq!(
        fix(&["--baseline"]),
        (Some(0), vec![pushed.to_owned(), removed(0)], Vec::new())
    );
    assert_eq!(
        read("subrosa.toml"),
        format!("{head}{}", element("extra", "\"used\"", "baseline"))
    );
    scratch.write("extra/src/lib.rs", &uses(&["used"]));
    assert_eq!(fix(&[]), (Some(0), vec![removed(0)], Vec::new()));
    assert_eq!(read("subrosa.toml"), head);
    assert_eq!(read("subrosa.lock"), lock);
}

/// Checks the crate names in the index. Rustdoc 1.102 puts each name in the `c` field of an object.
pub(super) fn assert_doc_crates(doc: &Path, expected: &[&str]) {
    let script = fs::read_to_string(doc.join("crates.js")).unwrap();
    let (assignment, _) = script.split_once(';').unwrap();
    let index = Json::parse(assignment.strip_prefix("window.ALL_CRATES = ").unwrap());
    let names: Vec<_> = index
        .items()
        .iter()
        .map(|entry| match entry {
            Json::Text(name) => name.as_str(),
            _ => entry.get("c").text(),
        })
        .collect();
    assert_eq!(names, expected);
}

/// A workspace for `sr doc` in each of `projects`, beside the store and a registry of two crates. Member
/// `b` uses member `a` and `mid`. Member `c` uses neither. `a` uses `mid`, and implements its trait `Named` for `A` and
/// for `Gone`. The registry crate `mid` uses `leaf`, whose build script sets a cfg.
pub(super) fn doc_fixture(name: &str, projects: &[&str]) -> Scratch {
    let channel = pinned::channel();
    let scratch = Scratch::new(name);
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    for project in projects {
        scratch.write(
            &format!("{project}/subrosa.toml"),
            &format!("[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n\n[toolchain]\nchannel = \"{channel}\"\n"),
        );
        scratch.write(
            &format!("{project}/a/subrosa.toml"),
            "[package]\nname = \"a\"\n\n[deps]\nmid = \"1\"\n",
        );
        scratch.write(
            &format!("{project}/a/src/lib.rs"),
            "//! The crate `a`.\n\n/// A thing.\npub struct A;\n\n/// A thing that an edit removes.\npub struct Gone;\n\n\
             impl mid::Named for A {}\n\nimpl mid::Named for Gone {}\n",
        );
        scratch.write(
            &format!("{project}/b/subrosa.toml"),
            "[package]\nname = \"b\"\n\n[deps]\na = true\nmid = \"1\"\n",
        );
        scratch.write(
            &format!("{project}/b/src/lib.rs"),
            "/// Makes an `A`.\npub fn make() -> a::A {\n    a::A\n}\n\n/// The leaf of `mid`.\npub fn leaf() -> mid::Leaf {\n    \
             mid::Leaf\n}\n",
        );
        scratch.write(&format!("{project}/c/subrosa.toml"), "[package]\nname = \"c\"\n");
        scratch.write(
            &format!("{project}/c/src/lib.rs"),
            "/// Nothing.\npub fn c() {}\n\n/// Hidden.\nfn hidden() {}\n",
        );
    }
    let leaf = r#"{"name":"leaf","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    scratch.write("registry/le/af/leaf", &registry_line("leaf", "", '1'));
    scratch.write("registry/3/m/mid", &registry_line("mid", leaf, '2'));
    let leaf = registry_tree("leaf", '1');
    scratch.write(
        &format!("{leaf}/Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n",
    );
    scratch.write(
        &format!("{leaf}/build.rs"),
        "fn main() {\n    println!(\"cargo::rustc-check-cfg=cfg(built)\");\n    println!(\"cargo::rustc-cfg=built\");\n}\n",
    );
    scratch.write(
        &format!("{leaf}/src/lib.rs"),
        "//! The crate `leaf`.\n\n/// Whether the build script ran.\npub const BUILT: bool = cfg!(built);\n",
    );
    let mid = registry_tree("mid", '2');
    scratch.write(
        &format!("{mid}/Cargo.toml"),
        "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nleaf = \"1\"\n",
    );
    scratch.write(
        &format!("{mid}/src/lib.rs"),
        "//! The crate `mid`.\n\n/// A name.\npub trait Named {}\n\n/// A leaf.\npub struct Leaf;\n\n\
         /// Whether the build script of `leaf` ran.\npub const BUILT: bool = leaf::BUILT;\n",
    );
    scratch
}

/// Runs `sr <args>` in `project` of `scratch` with the index of its registry and a trace of the run. Gives the output and
/// the count of the processes that the run started.
pub(super) fn doc_run(scratch: &Scratch, project: &str, args: &[&str]) -> (Output, usize) {
    let index = format!("index={}", scratch.0.join("registry").display());
    let trace = scratch.0.join(format!("{project}.trace.json"));
    let args = [&["--trace", trace.to_str().unwrap(), "--set", &index][..], args].concat();
    let mut command = scratch.command(&args);
    let output = command.current_dir(scratch.0.join(project)).output().unwrap();
    eprintln!(
        "subrosa {}: {}\nstderr:\n{}",
        args.join(" "),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let text = fs::read_to_string(&trace).unwrap_or_default();
    let spans =
        text.matches("\"cat\":\"process\"").count() - text.matches("\"name\":\"env\",\"cat\":\"process\"").count();
    (output, spans)
}

/// Each file below `dir` but those of `.subrosa/`, whose private state can name its workspace, by its path relative to
/// `dir`, with its bytes.
pub(super) fn doc_tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(at) = dirs.pop() {
        for entry in fs::read_dir(&at).unwrap().flatten() {
            let path = entry.path();
            let name = path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/");
            if name == ".subrosa" {
                continue;
            }
            match entry.file_type().unwrap().is_dir() {
                true => dirs.push(path),
                false => files.push((name, fs::read(&path).unwrap())),
            }
        }
    }
    files.sort();
    files
}

/// The crates of [`doc_fixture`] whose steps a run of `sr doc <args>` in `project` of `scratch` started, in the order
/// of their names. The run succeeds.
pub(super) fn doc_started(scratch: &Scratch, project: &str, args: &[&str]) -> Vec<&'static str> {
    let (output, _) = doc_run(scratch, project, &[&["--format", "json", "doc"][..], args].concat());
    assert_eq!(output.status.code(), Some(0));
    let (crates, events) = doc_events(&output.stdout);
    let started = |name: &&str| {
        crates.iter().any(|known| known == name) && events.contains(&("start".to_owned(), doc_step(&crates, name)))
    };
    ["a", "b", "c", "d", "leaf", "mid"]
        .into_iter()
        .filter(started)
        .collect()
}

/// Replaces `from` with `to` in `file` of each project of [`doc_fixture`], `one` and `two`.
pub(super) fn doc_edit(scratch: &Scratch, file: &str, from: &str, to: &str) {
    for project in ["one", "two"] {
        let path = scratch.0.join(project).join(file);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "{text}");
        fs::write(&path, text.replace(from, to)).unwrap();
    }
}

/// Compiler agreement cannot establish dispatch, bounds or comment preservation. Check each proposed
/// replacement on its own bytes. A shared get cannot return the mutable reference that the caller needs.
/// The editor and replay must preserve the correction and withhold the same rewrite without a sufficient bound.
#[cfg(feature = "toolchain")]
#[test]
fn sr_fix_checks_slice_edits_on_their_source() {
    let scratch = Scratch::new("fix-slices");
    scratch.root(&["sample"], "\n[lints.clippy]\n");
    scratch.write("sample/subrosa.toml", "[package]\nname = \"sample\"\n");
    let source = r"pub struct Wrapped(pub [i32; 2]);
impl std::ops::Deref for Wrapped {
    type Target = [i32];
    fn deref(&self) -> &[i32] { &self.0 }
}
impl Wrapped {
    pub fn first(&self) -> Option<&i32> { self.0.last() }
}
pub fn wrapped(s: &Wrapped) -> Option<&i32> { s.get(0) }
pub fn commented(s: &[i32]) -> Option<&i32> { s.get(/* keep */ 0) }
pub fn first(s: &[i32]) -> Option<&i32> { s.get(0) }
pub fn last(s: &[i32]) -> Option<&i32> { s.get(s.len() - 1) }
pub fn second(s: &[i32]) -> Option<&i32> { s[1..].iter().next() }
pub fn tail(a: &[i32; 2]) -> Option<&i32> { a.get(a.len() - 1) }
pub fn next(a: &[i32; 2]) -> Option<&i32> { a[1..].iter().next() }
pub fn at_least(a: f64, b: f64) -> bool { a > b || a == b }
pub fn pair_mut(a: &mut [i32; 2]) -> Option<&mut i32> { a[1..].iter_mut().next() }
pub fn head_mut(a: &mut [i32]) -> Option<&mut i32> { a[0..].iter_mut().next() }
pub fn unknown(s: &mut [i32]) -> Option<&mut i32> { s[1..].iter_mut().next() }
pub fn guarded(a: &mut [i32]) -> Option<&mut i32> { if a.is_empty() { return None; } a[1..].iter_mut().next() }
";
    let file = "sample/src/lib.rs";
    scratch.write(file, source);
    let output = scratch.sr(&["editor", "check", file]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let messages: Vec<_> = stdout.lines().map(Json::parse).collect();
    let proposals = messages
        .iter()
        .filter(|m| m.get("code").get("code").text() == "clippy::iter_next_slice")
        .flat_map(|m| m.get("children").items())
        .flat_map(|child| child.get("spans").items())
        .filter_map(|span| match span.get("suggested_replacement") {
            Json::Text(text) => Some((
                span.get("line_start"),
                text.as_str(),
                span.get("suggestion_applicability").text(),
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        proposals,
        [
            (&Json::Number(13), "s.get(1)", "MaybeIncorrect"),
            (&Json::Number(15), "a.get(1)", "MachineApplicable"),
            (&Json::Number(17), "a.get_mut(1)", "MachineApplicable"),
            (&Json::Number(18), "a.first_mut()", "MachineApplicable"),
            (&Json::Number(19), "s.get(1)", "MaybeIncorrect"),
            (&Json::Number(20), "a.get_mut(1)", "MachineApplicable"),
        ],
        "{stdout}"
    );
    let expected = source
        .replace(
            "first(s: &[i32]) -> Option<&i32> { s.get(0) }",
            "first(s: &[i32]) -> Option<&i32> { s.first() }",
        )
        .replace("a.get(a.len() - 1)", "a.last()")
        .replace("a[1..].iter().next()", "a.get(1)")
        .replace("a[0..].iter_mut().next()", "a.first_mut()")
        .replace("a[1..].iter_mut().next()", "a.get_mut(1)")
        .replace("a > b || a == b", "a >= b");
    for round in 0..2 {
        let output = scratch.sr(&["fix", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        assert_eq!(fs::read_to_string(scratch.0.join(file)).unwrap(), expected, "{stdout}");
        let mut reviews = records(&stdout, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .filter(|r| r.get("code").text() == "SR1031")
            .map(|r| r.get("message").text().to_owned())
            .collect::<Vec<_>>();
        reviews.sort();
        assert_eq!(
            reviews,
            [
                "review `clippy::get_first` at `sample/src/lib.rs:10:47`",
                "review `clippy::get_first` at `sample/src/lib.rs:9:47`",
                "review `clippy::get_last_with_len` at `sample/src/lib.rs:12:42`",
                "review `clippy::iter_next_slice` at `sample/src/lib.rs:13:44`",
                "review `clippy::iter_next_slice` at `sample/src/lib.rs:19:53`",
            ]
        );
        if round == 1 {
            assert!(records(&stdout, "fix").is_empty(), "{stdout}");
        }
    }
}

/// Calling next can bypass a custom nth. Replacing a consuming adapter with a borrow can postpone Drop.
/// The editor and fix must agree on those risks and on a comment inside a partial edit.
/// A standard iterator still permits the neighboring fixes, including the second round after skip.
#[cfg(feature = "toolchain")]
#[test]
fn sr_fix_preserves_iterator_effects() {
    let scratch = Scratch::new("fix-iterators");
    scratch.root(&["sample"], "\n[lints.clippy]\n");
    scratch.write("sample/subrosa.toml", "[package]\nname = \"sample\"\n");
    let file = "sample/src/lib.rs";
    let source = r"pub fn step(mut it: impl Iterator<Item = i32>) -> Option<i32> { it.nth(0) }
pub fn cloned(it: impl Iterator<Item = i32> + Clone) -> Option<i32> { it.clone().nth(0) }
pub fn skipping(mut it: impl Iterator<Item = i32>, closed: &std::cell::Cell<bool>) -> bool {
    let _ = it.next();
    let _ = it.skip(1).next();
    closed.get()
}
pub fn filtering(mut it: impl Iterator<Item = i32>, closed: &std::cell::Cell<bool>) -> bool {
    let _ = it.next();
    let _ = it.filter(|&i| i > 0).next();
    closed.get()
}
pub fn read(s: &[i32], n: usize) -> Option<&i32> { s.iter().skip(n).next() }
pub fn keep(s: &[i32]) -> Option<&i32> { s.iter().filter(|&&x| x > 0).next() }
pub fn first(s: &str) -> Option<char> { s.chars().nth(0) }
pub fn skip_imm(it: impl Iterator<Item = i32>) -> Option<i32> { it.skip(1).next() }
pub fn filter_imm(it: impl Iterator<Item = i32>) -> Option<i32> { it.filter(|&i| i > 0).next() }
pub fn commented(s: &[i32]) -> Option<&i32> { s.iter() /* retain */ .nth(1) }
";
    scratch.write(file, source);
    let output = scratch.sr(&["editor", "check", file]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let messages: Vec<_> = stdout.lines().map(Json::parse).collect();
    let edits = messages
        .iter()
        .flat_map(|m| m.get("children").items())
        .flat_map(|child| child.get("spans").items())
        .filter_map(|span| match span.get("suggested_replacement") {
            Json::Text(text) => Some((text.as_str(), span.get("suggestion_applicability").text())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        edits,
        [
            ("it.next()", "MaybeIncorrect"),
            ("it.clone().next()", "MaybeIncorrect"),
            (".nth(1)", "MaybeIncorrect"),
            ("it.find(|&i| i > 0)", "MaybeIncorrect"),
            (".nth(n)", "MachineApplicable"),
            ("s.iter().find(|&&x| x > 0)", "MachineApplicable"),
            ("s.chars().next()", "MachineApplicable"),
            (".nth(1)", "Unspecified"),
            ("it.find(|&i| i > 0)", "Unspecified"),
            ("get", "MaybeIncorrect"),
        ],
        "{stdout}"
    );
    let expected = source
        .replace("s.iter().skip(n).next()", "s.get(n)")
        .replace("s.iter().filter(|&&x| x > 0).next()", "s.iter().find(|&&x| x > 0)")
        .replace("s.chars().nth(0)", "s.chars().next()");
    for rounds in [2, 0] {
        let output = scratch.sr(&["fix", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        assert_eq!(fs::read_to_string(scratch.0.join(file)).unwrap(), expected, "{stdout}");
        assert_eq!(records(&stdout, "fix").len(), rounds, "{stdout}");
        let mut reviews = records(&stdout, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .filter(|r| r.get("code").text() == "SR1031")
            .map(|r| r.get("message").text().to_owned())
            .collect::<Vec<_>>();
        reviews.sort();
        assert_eq!(
            reviews,
            [
                "review `clippy::filter_next` at `sample/src/lib.rs:10:13`",
                "review `clippy::iter_nth_zero` at `sample/src/lib.rs:1:65`",
                "review `clippy::iter_nth_zero` at `sample/src/lib.rs:2:71`",
                "review `clippy::iter_nth` at `sample/src/lib.rs:18:49`",
                "review `clippy::iter_skip_next` at `sample/src/lib.rs:5:15`",
            ],
            "{stdout}"
        );
    }
}

/// Import removal must preserve a public path and a comment on fresh checks and replay.
/// Keep the neighboring deletion automatic. A failed recheck would roll back that valid edit too.
#[cfg(feature = "toolchain")]
#[test]
fn sr_fix_checks_import_deletions() {
    let scratch = Scratch::new("fix-imports");
    scratch.root(
        &["sample"],
        "\n[lints.clippy]\nsingle_component_path_imports = 'warn'\n",
    );
    scratch.write("sample/subrosa.toml", "[package]\nname = 'sample'\n");
    let file = "sample/src/lib.rs";
    let source = "#![allow(unused_imports)]\nmod a { use core; pub use self::core::fmt; }\n\
        mod b { use /* reason */ std; }\nmod c {\nuse std;\n}\npub mod visible { use core; }\n";
    scratch.write(file, source);
    for reused in [false, true] {
        let output = scratch.sr(&["check", "-p", "sample", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let messages: Vec<_> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
        let suggestions = messages
            .iter()
            .filter(|r| r.get("message").get("code").get("code").text() == "clippy::single_component_path_imports")
            .flat_map(|r| {
                assert_eq!(r.get("reused"), &Json::Bool(reused), "{stdout}");
                r.get("message").get("children").items()
            })
            .flat_map(|c| c.get("spans").items())
            .filter_map(|s| match s.get("suggested_replacement") {
                Json::Text(text) => Some((text.as_str(), s.get("suggestion_applicability").text())),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            suggestions,
            [
                ("", "MaybeIncorrect"),
                ("", "MaybeIncorrect"),
                ("", "MachineApplicable")
            ],
            "{stdout}"
        );
    }
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert_eq!(
        fs::read_to_string(scratch.0.join(file)).unwrap(),
        source.replace("use std;\n", ""),
        "{stdout}"
    );
}

/// Equal ranges in two files can need different edits. A change in a third file can reverse the selection.
/// Check both on replay and keep the warning when a local trait can change the mutable replacement.
#[cfg(feature = "toolchain")]
#[test]
fn sr_fix_follows_method_reexports_across_files() {
    let scratch = Scratch::new("fix-reexports");
    scratch.root(
        &["sample"],
        "\n[lints.clippy]\nget_first = 'warn'\niter_next_slice = 'warn'\n",
    );
    scratch.write("sample/subrosa.toml", "[package]\nname = \"sample\"\n");
    scratch.write(
        "sample/src/lib.rs",
        "pub mod read; pub mod other; pub mod api; #[path = \"kinds.rs\"] pub mod storage;\n",
    );
    scratch.write(
        "sample/src/api.rs",
        "pub(crate) use crate::storage::Items as Queue;\npub(crate) use std::vec::Vec as Array;\n",
    );
    let storage = "sample/src/kinds.rs";
    let read = "sample/src/read/mod.rs";
    let other = "sample/src/other.rs";
    let child = "sample/src/read/rival.rs";
    let queue = "use crate::api::Queue;\npub fn head(s: &Queue<i32>) -> Option<&i32> { s.get(0) }\npub mod rival;\n";
    let array = "use crate::api::Array;\npub fn head(s: &Array<i32>) -> Option<&i32> { s.get(0) }\n";
    let rival = "pub trait Pick { fn get_mut(&mut self, i: usize) -> Option<&mut i32>; }
impl Pick for [i32; 2] {
    fn get_mut(&mut self, _: usize) -> Option<&mut i32> { self.first_mut() }
}
pub fn pick(s: &mut [i32; 2]) -> Option<&mut i32> { s[1..].iter_mut().next() }
";
    scratch.write(child, rival);
    for (ty, method) in [("collections::VecDeque", "front"), ("vec::Vec", "first")] {
        scratch.write(storage, &format!("pub use std::{ty} as Items;\n"));
        scratch.write(read, queue);
        scratch.write(other, array);
        let output = scratch.sr(&["editor", "check", read]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let expected = format!("s.{method}()");
        let messages: Vec<_> = stdout.lines().map(Json::parse).collect();
        let proposals = messages
            .iter()
            .filter(|m| m.get("code").get("code").text() == "clippy::get_first")
            .flat_map(|m| m.get("children").items())
            .flat_map(|child| child.get("spans").items())
            .filter(|s| s.get("suggestion_applicability").text() == "MachineApplicable")
            .map(|s| {
                (
                    Path::new(s.get("file_name").text()),
                    s.get("suggested_replacement").text(),
                )
            })
            .collect::<Vec<_>>();
        for (file, answer) in [(read, expected.as_str()), (other, "s.first()")] {
            let edits = proposals
                .iter()
                .filter_map(|(path, text)| path.ends_with(file).then_some(*text))
                .collect::<Vec<_>>();
            assert_eq!(edits, [answer], "{stdout}");
        }
        let output = scratch.sr(&["fix", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        assert_eq!(
            fs::read_to_string(scratch.0.join(read)).unwrap(),
            queue.replace("s.get(0)", &expected),
            "{stdout}"
        );
        assert_eq!(
            fs::read_to_string(scratch.0.join(other)).unwrap(),
            array.replace("s.get(0)", "s.first()"),
            "{stdout}"
        );
        assert_eq!(fs::read_to_string(scratch.0.join(child)).unwrap(), rival);
        let reviews = records(&stdout, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .filter(|r| r.get("code").text() == "SR1031")
            .map(|r| r.get("message").text().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            reviews,
            ["review `clippy::iter_next_slice` at `sample/src/read/rival.rs:5:53`"]
        );
    }
}

/// A feature can change an unchanged caller through a nested reexport. Each check and replay must
/// select its own method. Report each disputed call once, even when two calls share a line.
/// The local `first()` reads the second element. Keep that review and the conflict in one warning.
#[cfg(feature = "toolchain")]
#[test]
fn sr_fix_requires_agreement_on_conditional_imports() {
    let scratch = Scratch::new("fix-conditional");
    scratch.root(&["sample"], "\n[lints.clippy]\nget_first = 'warn'\n");
    scratch.write(
        "sample/subrosa.toml",
        "[package]\nname = 'sample'\n\n[features]\nqueue = []\n\n[policy]\nfeatures = 'each'\n",
    );
    scratch.write("sample/src/lib.rs", "pub mod api { pub mod storage; }\npub mod read;\n");
    scratch.write(
        "sample/src/api/storage.rs",
        r#"#[cfg(feature = "queue")] pub use std::collections::VecDeque as Items;
#[cfg(not(feature = "queue"))] pub use std::vec::Vec as Items;
pub use std::vec::Vec as Array;
"#,
    );
    let path = "sample/src/read.rs";
    let source = "use crate::api::storage::{Items as Vec, Array};
pub fn pair(s: &Vec<i32>, u: &Vec<i32>) { let _ = s.get(0); let _ = u.get(0); }
pub fn other(t: &Array<i32>) -> Option<&i32> { t.get(0) }
pub mod rival {
    use crate::api::storage::Items as Vec;
    pub trait Pick { fn first(&self) -> Option<&i32>; }
    impl Pick for Vec<i32> { fn first(&self) -> Option<&i32> { self.get(1) } }
    pub fn read(a: &Vec<i32>) -> Option<&i32> { a.get(0) }
}
";
    scratch.write(path, source);
    for (queue, expected) in [
        (false, &["s.first()", "u.first()", "t.first()"][..]),
        (true, &["s.front()", "u.front()", "t.first()", "a.front()"][..]),
    ] {
        let mut args = vec!["check", "-p", "sample", "--format", "json"];
        if queue {
            args.extend(["--features", "queue"]);
        }
        for reused in [false, true] {
            let output = scratch.sr(&args);
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert_eq!(output.status.code(), Some(0), "{stdout}");
            let messages: Vec<_> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
            let edits = messages
                .iter()
                .filter(|r| r.get("message").get("code").get("code").text() == "clippy::get_first")
                .flat_map(|r| {
                    assert_eq!(r.get("reused"), &Json::Bool(reused), "{stdout}");
                    r.get("suggestions").items()
                })
                .flat_map(|group| group.get("edits").items())
                .map(|edit| edit.get("replacement").text())
                .collect::<Vec<_>>();
            assert_eq!(edits, expected, "{stdout}");
        }
    }
    let output = scratch.sr(&["fix", "--format", "json"]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    assert_eq!(
        fs::read_to_string(scratch.0.join(path)).unwrap(),
        source.replace("t.get(0)", "t.first()"),
        "{stdout}"
    );
    let reviews: Vec<_> = records(&stdout, "diagnostic")
        .into_iter()
        .map(Json::parse)
        .filter(|r| r.get("code").text() == "SR1031")
        .collect();
    assert_eq!(reviews.len(), 3, "{stdout}");
    for (warning, column) in reviews.iter().zip([51, 69]) {
        assert_eq!(
            warning.get("message").text(),
            format!("subrosa fixes no `clippy::get_first` at `sample/src/read.rs:2:{column}`")
        );
        assert_eq!(
            warning.get("notes").texts(),
            [
                "context `sample: feature:queue` compiles the file and gives no such fix",
                "context `sample: none` compiles the file and gives no such fix"
            ]
        );
    }
    assert_eq!(
        reviews[2].get("message").text(),
        "review `clippy::get_first` at `sample/src/read.rs:8:49`"
    );
    assert_eq!(
        reviews[2].get("notes").texts(),
        [
            "the replacement can select another method or remove a comment",
            "context `sample: none` compiles the file and gives no such fix"
        ]
    );
}

/// The text of each edit that the diagnostics `calls` of `sr check --format json` offer.
#[cfg(feature = "toolchain")]
fn edits_of(calls: &[Json]) -> Vec<&str> {
    (calls.iter())
        .flat_map(|call| call.get("suggestions").items())
        .flat_map(|group| group.get("edits").items())
        .map(|edit| edit.get("replacement").text())
        .collect()
}

/// Resolve the selected target and profile on fresh checks and replay. A profile can override debug
/// assertions. Its flags can change target features, so the probe cannot rule out the local `Vec` then.
#[cfg(feature = "toolchain")]
#[test]
fn sr_fix_uses_the_target_and_profile_of_the_method_call() {
    let scratch = Scratch::new("fix-target");
    scratch.root(
        &["sample"],
        "\n[lints.clippy]\nget_first = 'warn'\n\n[profile.flags]\ninherits = 'dev'\nrustflags = ['-Cforce-unwind-tables=yes']\n",
    );
    scratch.write("sample/subrosa.toml", "[package]\nname = 'sample'\n");
    let path = "sample/src/lib.rs";
    let source = r#"#[cfg(all(not(target_family = "wasm"), debug_assertions))]
use std::collections::VecDeque as Items;
#[cfg(any(target_family = "wasm", not(debug_assertions)))]
use std::vec::Vec as Items;
#[cfg(target_feature = "exception-handling")]
use std::collections::VecDeque as Vec;
pub fn read(s: &Items<u8>) -> Option<&u8> { s.get(0) }
pub fn keep(t: &Vec<u8>) -> Option<&u8> { t.get(0) }
"#;
    for (profile, expected) in [
        ("dev", &["s.front()", "t.first()"][..]),
        ("release", &["s.first()", "t.first()"]),
        ("flags", &["s.front()"]),
    ] {
        scratch.write(path, source);
        for reused in [false, true] {
            let output = scratch.sr(&["check", "--profile", profile, "--format", "json"]);
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert_eq!(output.status.code(), Some(0), "{stdout}");
            let calls: Vec<_> = records(&stdout, "diagnostic")
                .into_iter()
                .map(Json::parse)
                .filter(|row| row.get("message").get("code").get("code").text() == "clippy::get_first")
                .collect();
            assert_eq!(calls.len(), 2, "{stdout}");
            for call in &calls {
                assert_eq!(call.get("reused"), &Json::Bool(reused), "{stdout}");
            }
            assert_eq!(edits_of(&calls), expected, "{stdout}");
        }
        let output = scratch.sr(&["fix", "--profile", profile, "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        assert_eq!(
            fs::read_to_string(scratch.0.join(path)).unwrap(),
            (["s", "t"].iter().zip(expected)).fold(source.to_owned(), |text, (name, edit)| {
                text.replace(&format!("{name}.get(0)"), edit)
            }),
            "{stdout}"
        );
    }
}

/// Contract: a check offers an edit only when no trait of a library can answer the new call. rsc reads each library from
/// its source, so an edit of a member counts at once.
/// Catches a library without its types, which hides the edit of `a`. Also catches an old record of a member, which keeps
/// the edit of `c` after the member adds a `first()` for `Vec`.
/// Oracle: the method lookup of Rust by hand. A method of `Vec` comes before the method of its slice.
#[cfg(feature = "toolchain")]
#[test]
fn sr_check_reads_the_traits_of_each_library() {
    let scratch = Scratch::new("fix-libraries");
    scratch.root(&["tools", "util"], "\n[lints.clippy]\nget_first = 'warn'\n");
    scratch.write("tools/subrosa.toml", "[package]\nname = 'tools'\n");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = 'util'\n\n[deps]\nleaf = '1'\ntools = true\n",
    );
    let lock = super::sources::util_lock(&format!(
        "requires.deps = [{{ key = \"deps.leaf\", version = \"^1\" }}]\n\n\
         [package.\"leaf 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n",
        "1".repeat(64)
    ));
    let members = "[member.tools]\ndir = \"tools\"\n\n[member.util]";
    scratch.write("subrosa.lock", &lock.replace("[member.util]", members));
    let leaf = super::sources::registry_tree("leaf", '1');
    scratch.write(
        &format!("{leaf}/Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
    );
    scratch.write(
        &format!("{leaf}/src/lib.rs"),
        "pub trait Grow { fn grow(&self) {} }\nimpl Grow for Vec<u8> {}\n\
         pub trait Rival { fn first(&self) -> Option<&u8>; }\n\
         impl Rival for Vec<u8> { fn first(&self) -> Option<&u8> { self.last() } }\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "pub fn with_leaf(a: &Vec<u8>) -> Option<&u8> { use leaf::Grow; a.grow(); a.get(0) }\n\
         pub fn with_rival(b: &Vec<u8>) -> Option<&u8> { use leaf::Rival; b.first().and(b.get(0)) }\n\
         pub fn with_tools(c: &Vec<u8>) -> Option<&u8> { use tools::Pick; c.pick(); c.get(0) }\n",
    );
    let pick = "pub trait Pick { fn pick(&self) {} }\nimpl Pick for Vec<u8> {}\n";
    let rival = "pub trait Pick { fn pick(&self) {} fn first(&self) -> Option<&u8>; }\n\
                 impl Pick for Vec<u8> { fn first(&self) -> Option<&u8> { self.last() } }\n";
    for (tools, expected) in [(pick, &["a.first()", "c.first()"][..]), (rival, &["a.first()"])] {
        scratch.write("tools/src/lib.rs", tools);
        let output = scratch.sr(&["check", "--offline", "--format", "json"]);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let calls: Vec<_> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
        assert_eq!(calls.len(), 3, "{stdout}");
        assert_eq!(edits_of(&calls), expected, "{stdout}");
    }
}
