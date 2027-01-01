//! `sr import` and the commands of a Cargo checkout with no `subrosa.toml`, end to end: the real binary on a Cargo
//! workspace in a scratch directory, with a clean environment.

use std::{fmt::Write as _, fs, path::Path, process::Command};

use crate::support::{self, cargo, git, json, pinned, scratch};
#[path = "support/inherited.rs"]
mod inherited;

/// Writes each file of `files` below `dir`, with its parent directories.
fn write_files(dir: &Path, files: &[(&str, impl AsRef<[u8]>)]) {
    for (path, text) in files {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

/// An unattended import edits task files only with explicit consent. Literal commands change and shell data stays.
/// A Make recipe can supply a guest program outside the Cargo graph. Import must report it and preserve the recipe.
#[test]
fn an_import_applies_only_literal_commands_with_consent() {
    let dir = scratch::Scratch::new("import-recipes").unwrap();
    let cargo = "[package]\nname = \"recipe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let just = "build:\r\n    @cargo build --release\r\ncheck:\r\n    cargo check\r\nexample:\r\n    echo 'cargo test'\r\nscript:\r\n    #!/bin/sh\r\n    cargo build\r\ncustom:\r\n    cargo unknown\r\n";
    let make = "[tasks.test]\ncommand = 'cargo' # keep\nargs = ['test', '--locked']\n[tasks.example]\ncommand = 'echo'\nargs = ['cargo']\n[tasks.other]\ncommand = 'cargo'\nargs = ['+nightly', 'build']\n";
    let guest = "program:\n\t@SBF_OUT_DIR=$(PWD)/target/deploy cargo build-sbf --manifest-path program/Cargo.toml\n";
    for apply in [false, true] {
        let root = dir.join(if apply { "apply" } else { "default" });
        write_files(
            &root,
            &[
                ("Cargo.toml", cargo),
                ("src/lib.rs", ""),
                ("justfile", just),
                ("Makefile.toml", make),
                ("Makefile", guest),
            ],
        );
        let mut command = support::sr(&root);
        command.args(["--set", "dist=", "import", "--format", "json"]);
        if apply {
            command.arg("--apply-fixes");
        }
        let result = command.output().unwrap();
        assert_eq!(
            result.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        assert_eq!(result.stderr, b"");
        let expected = if apply {
            just.replacen("cargo build", "sr build", 1)
                .replace("cargo check", "sr check")
        } else {
            just.to_owned()
        };
        assert_eq!(fs::read(root.join("justfile")).unwrap(), expected.as_bytes());
        let expected = if apply {
            make.replacen("'cargo' #", "'sr' #", 1)
        } else {
            make.to_owned()
        };
        assert_eq!(fs::read(root.join("Makefile.toml")).unwrap(), expected.as_bytes());
        let stdout = String::from_utf8(result.stdout).unwrap();
        assert_eq!(fs::read(root.join("Makefile")).unwrap(), guest.as_bytes());
        let notice = stdout
            .lines()
            .map(json::Json::parse)
            .find(|row| row.get("type").text() == "diagnostic" && row.get("message").text().starts_with("`Makefile`"));
        assert_eq!(
            notice.as_ref().map(|row| row.get("code").text()),
            Some("SR3011"),
            "{stdout}"
        );
        for file in ["justfile", "Makefile.toml"] {
            let record = format!(r#"{{"type":"import","file":"{file}"}}"#);
            assert_eq!(stdout.lines().any(|line| line == record), apply, "{stdout}");
        }
    }
}

/// Contract: an import whose report has only warnings exits 0. It
/// names each manifest that it writes with `/` on each host, as its report does. For people, a line names the Cargo
/// files that the import writes the export over, and the summary line after it counts the lines of each
/// class but the defects. In JSON mode, stderr stays empty, and the last record is the `report` record with the same
/// counts and files. A manifest that holds the bytes of the plan counts as written, so an import that
/// a kill cut short completes when it runs again. A manifest of other bytes, also a symlink to nothing, is SR3001:
/// the import writes nothing, and its note names only that manifest. The workspace lock of the store covers the new
/// files: while another process holds it, the import waits, as Cargo waits for a file lock. It says so at once
/// with SR5048, whose note names the holder from its record beside the lock, and writes nothing. In JSON mode, that
/// warning is a `waiting` record on stdout, at once, and stderr stays empty. A wait is no diagnostic
/// of the project: the `diagnostic` records of the import that waited equal those of the import that did not. On Unix,
/// an interrupt stops the wait. When the lock goes, the import writes, and the record names the import. Catches warnings failing
/// imports, incorrect summary modes or plurals, Windows separators, and imports rejecting their own manifests or
/// reporting them. Also catches writes through symlinks, writes outside the workspace lock, a line counted in another
/// class, a busy lock that fails the import (SR3007), a wait that says nothing or names no holder, a warning
/// of JSON mode in human text on stderr or as a diagnostic, and a wait that an interrupt does not stop.
/// Oracle: by hand, the workspace below gives one SR3004 warning for the default resolver 1 of Cargo. The import report gives SR3004 the class of native facilities. The test holds the lock
/// with a holder record of its own process that names `sr fix` (`format::admission`).
#[test]
fn an_import_with_warnings_exits_0_and_ends_with_its_summary() {
    let scratch = scratch::Scratch::new("import").unwrap();
    let dir = scratch.join("ws");
    fs::create_dir_all(dir.join("a/src")).unwrap();
    // The Cargo files of the team. An import that locks writes the export over them, so each import after one writes
    // them again first.
    let cargo = || {
        for (path, text) in [
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            (
                "a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("a/src/lib.rs", ""),
        ] {
            fs::write(dir.join(path), text).unwrap();
        }
    };
    cargo();
    let import = |format: &str| {
        let output = crate::support::sr(&dir)
            .args(["--set", "dist=", "import", "--format", format])
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (output.status.code(), text(output.stdout), text(output.stderr))
    };
    let (code, json, stderr) = import("json");
    assert_eq!((code, stderr.as_str()), (Some(0), ""));
    // The next import writes each manifest again.
    for path in ["subrosa.toml", "a/subrosa.toml"] {
        fs::remove_file(dir.join(path)).unwrap();
    }
    cargo();
    let (code, stdout, stderr) = import("human");
    let (_, summary) = stderr.split_once("Finished import in ").unwrap_or_default();
    assert_eq!(
        (code, stdout.as_str()),
        (Some(0), "wrote subrosa.toml\nwrote a/subrosa.toml\n")
    );
    // The summary counts the two native facilities of the fixture, and each line of a file of the host above the
    // scratch root.
    let mut counts = classes(&stderr, &dir);
    counts[2] += 1;
    let (files, end) = ended(counts, "2 `Cargo.toml`");
    let (before, _) = stderr.split_once("Finished import in ").unwrap_or_default();
    let wanted = format!(" · 2 manifests written{end}");
    assert!(before.ends_with(&files) && summary.ends_with(&wanted), "{stderr}");
    // The first import, in JSON, wrote `subrosa.lock`: a project with no dependency locks with no index.
    let [unsupported, boundary, facility] = counts;
    let report = format!(
        "{{\"type\":\"report\",\"written\":true,\"manifests\":2,\"locks\":1,\"unsupported\":{unsupported},\
         \"boundary\":{boundary},\"facility\":{facility},\"cargo\":[\"Cargo.toml\",\"a/Cargo.toml\"],\
         \"exported\":[\"Cargo.toml\",\"a/Cargo.toml\"]}}"
    );
    assert_eq!(json.lines().last(), Some(report.as_str()), "{json}");
    // A kill cut this import short after its first manifest, so it wrote no export.
    fs::remove_file(dir.join("a/subrosa.toml")).unwrap();
    cargo();
    let (code, stdout, _) = import("human");
    assert_eq!(
        (code, stdout.as_str()),
        (Some(0), "wrote subrosa.toml\nwrote a/subrosa.toml\n")
    );
    fs::write(dir.join("a/subrosa.toml"), "[package]\nname = \"a\"\n").unwrap();
    cargo();
    let (code, _, stderr) = import("human");
    assert_eq!(code, Some(1));
    assert!(stderr.contains("\n  = note: found `a/subrosa.toml`\n"), "{stderr}");
    // A symlink to nothing is a manifest too: no write goes through it.
    #[cfg(unix)]
    {
        fs::remove_file(dir.join("a/subrosa.toml")).unwrap();
        std::os::unix::fs::symlink("../outside.toml", dir.join("a/subrosa.toml")).unwrap();
        let (code, _, stderr) = import("human");
        let found = stderr.contains(
            "error[SR1025]: the write of `a/subrosa.toml` names no file of the workspace: `a/subrosa.toml` is a link",
        );
        assert_eq!(
            (code, found, dir.join("outside.toml").exists()),
            (Some(1), true, false),
            "{stderr}"
        );
    }
    // A first import with a store makes the state directory of the workspace, which holds its lock.
    let store = scratch.join("store");
    let stored = || {
        let store = format!("store={}", store.display());
        let mut command = crate::support::sr(&dir);
        command.args(["--set", "dist=", "--set", &store, "import"]);
        command
    };
    let manifests = ["subrosa.toml", "a/subrosa.toml"].map(|path| dir.join(path));
    manifests
        .iter()
        .for_each(|path| fs::remove_file(path).unwrap_or_default());
    assert_eq!(stored().output().unwrap().status.code(), Some(0));
    manifests.iter().for_each(|path| fs::remove_file(path).unwrap());
    cargo();
    let state = (fs::read_dir(store.join("state")).unwrap())
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_dir())
        .unwrap();
    let lock = fs::File::create(state.join("subrosa.lock")).unwrap();
    lock.try_lock().unwrap();
    let record = subrosa::format::admission::holder_write(std::process::id(), "sr fix", &dir).unwrap();
    fs::write(state.join("subrosa.holder"), record).unwrap();
    // Each import waits with SR5048, which names this process, and writes nothing. Its stderr stays open to its end.
    let waiting = || {
        use std::io::BufRead;
        let mut import = crate::spawn_interruptible(stored().stderr(std::process::Stdio::piped()));
        let mut lines = std::io::BufReader::new(import.stderr.take().unwrap()).lines();
        let mut read = || lines.next().expect("the import ends before its wait").unwrap();
        while read() != "warning[SR5048]: work waits for the lock of the workspace" {}
        let note = format!(
            "  = note: process {} holds it: `sr fix` in `{}`",
            std::process::id(),
            dir.display()
        );
        assert_eq!(read(), note);
        assert_eq!(manifests.each_ref().map(|path| path.exists()), [false, false]);
        (import, lines)
    };
    #[cfg(unix)]
    {
        let (mut import, _lines) = waiting();
        let pid = import.id().to_string();
        assert!(Command::new("kill").args(["-INT", &pid]).status().unwrap().success());
        let start = std::time::Instant::now();
        let ended = loop {
            if let Some(ended) = import.try_wait().unwrap() {
                break ended;
            }
            assert!(
                start.elapsed() < std::time::Duration::from_secs(30),
                "the interrupt does not stop the wait"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&ended),
            Some(libc::SIGINT)
        );
        assert_eq!(manifests.each_ref().map(|path| path.exists()), [false, false]);
    }
    // In JSON mode, the wait is the `waiting` record of SR5048, the first line of stdout. When the lock goes, the import
    // writes, and its `diagnostic` records equal those of the same import with no wait. A wait of 300 s ends the test.
    let json = || {
        let mut command = stored();
        command.args(["--format", "json"]);
        command
    };
    let mut contended = (json().stdout(std::process::Stdio::piped()))
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (stdout, mut stderr) = (contended.stdout.take().unwrap(), contended.stderr.take().unwrap());
    let (sent, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufRead::lines(std::io::BufReader::new(stdout)) {
            drop(sent.send(line.unwrap_or_default()));
        }
    });
    let first = (lines.recv_timeout(std::time::Duration::from_secs(300))).unwrap_or_default();
    assert!(first.starts_with('{'), "no record in 300 s: {first:?}");
    let notice = json::Json::parse(&first);
    let holder = format!(
        "process {} holds it: `sr fix` in `{}`",
        std::process::id(),
        dir.display()
    );
    assert_eq!(
        (
            ["type", "code", "message"].map(|key| notice.get(key).text().to_owned()),
            notice.get("notes").texts(),
            notice.get("help").texts()
        ),
        (
            ["waiting", "SR5048", "work waits for the lock of the workspace"].map(str::to_owned),
            vec![holder.as_str()],
            vec!["subrosa waits up to 30 seconds for that process to release the lock"]
        ),
        "{first}"
    );
    drop(lock);
    let rest: Vec<String> = lines.iter().collect();
    let code = contended.wait().unwrap().code();
    let mut text = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut text).unwrap();
    assert_eq!((code, text.as_str()), (Some(0), ""), "{rest:?}");
    let diagnostics = |lines: &[String]| -> Vec<String> {
        (lines.iter())
            .filter(|line| json::Json::parse(line).get("type").text() == "diagnostic")
            .cloned()
            .collect()
    };
    manifests.iter().for_each(|path| fs::remove_file(path).unwrap());
    cargo();
    let quiet = json().output().unwrap();
    let quiet: Vec<String> = String::from_utf8(quiet.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(diagnostics(&rest), diagnostics(&quiet));
    assert!(!diagnostics(&quiet).is_empty(), "{quiet:?}");
    // The lock again, for the wait of the human mode.
    manifests.iter().for_each(|path| fs::remove_file(path).unwrap());
    cargo();
    let lock = fs::File::create(state.join("subrosa.lock")).unwrap();
    lock.try_lock().unwrap();
    let record = subrosa::format::admission::holder_write(std::process::id(), "sr fix", &dir).unwrap();
    fs::write(state.join("subrosa.holder"), record).unwrap();
    let (mut import, lines) = waiting();
    let pid = import.id();
    drop(lock);
    let rest: Vec<String> = lines.map(Result::unwrap).collect();
    assert_eq!(import.wait().unwrap().code(), Some(0), "{rest:?}");
    assert_eq!(manifests.each_ref().map(|path| path.exists()), [true, true]);
    let held = subrosa::format::admission::holder_read(&fs::read(state.join("subrosa.holder")).unwrap());
    let (process, command, holder) = held.unwrap();
    let named = (process, command.as_str(), fs::canonicalize(holder).unwrap());
    assert_eq!(named, (pid, "sr import", fs::canonicalize(&dir).unwrap()));
}

/// Contract: a write of a command is no change of another writer.
/// A session makes its store before it reads the project, and the import makes the state directory of the workspace,
/// and with it the store, before its first listing. So a first import whose store is a new directory below the
/// workspace writes each manifest: directly below the root, deeper, and through a relative path. The check of the
/// acceptance stays: a file of the workspace that another writer changes while the import waits for the lock is
/// SR3007, which names the file, and the import writes nothing. Catches a store that the lock of the acceptance makes
/// after the reads: SR3007 for the first import of a usual CI cache layout, which passes when it runs again. Also
/// catches an acceptance that no longer checks its inputs.
/// Oracle: the fixture by hand. The first import of a workspace with no dependency writes two manifests and the lock.
/// The test holds the lock of the workspace, as another process of subrosa does, and changes `a/Cargo.toml` while the
/// import says that it waits (SR5048).
#[test]
fn a_first_import_makes_its_store_below_the_workspace() {
    let scratch = scratch::Scratch::new("import-store").unwrap();
    let manifest = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let workspace = |name: &str| {
        let dir = scratch.join(name);
        fs::create_dir_all(dir.join("a/src")).unwrap();
        for (path, text) in [
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("a/Cargo.toml", manifest),
            ("a/src/lib.rs", ""),
        ] {
            fs::write(dir.join(path), text).unwrap();
        }
        dir
    };
    let import = |dir: &Path, store: &str| {
        let mut command = crate::support::sr(dir);
        command.args(["--set", "dist=", "--set", &format!("store={store}"), "import"]);
        command
    };
    let written = ["subrosa.toml", "a/subrosa.toml", "subrosa.lock"];
    for name in ["near", "deep", "relative"] {
        let dir = workspace(name);
        // The store: a new directory of the root, a new directory two levels below it, and a path from the root.
        let store = match name {
            "near" => dir.join(".store").display().to_string(),
            "deep" => dir.join("cache/sr/store").display().to_string(),
            _ => ".store".to_owned(),
        };
        let output = import(&dir, &store).output().unwrap();
        assert_eq!(
            (
                output.status.code(),
                String::from_utf8_lossy(&output.stdout).into_owned(),
                written.map(|path| dir.join(path).exists())
            ),
            (
                Some(0),
                "wrote subrosa.toml\nwrote a/subrosa.toml\nwrote subrosa.lock\n".to_owned(),
                [true; 3]
            ),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    // The store of `near` is there now, and holds the state directory of the workspace with its lock. The import wrote
    // the export over the Cargo files, so the next one takes the files of the team again.
    let dir = workspace("near");
    let store = dir.join(".store");
    written.iter().for_each(|path| fs::remove_file(dir.join(path)).unwrap());
    let state = (fs::read_dir(store.join("state")).unwrap())
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_dir())
        .unwrap();
    let lock = fs::File::create(state.join("subrosa.lock")).unwrap();
    lock.try_lock().unwrap();
    let record = subrosa::format::admission::holder_write(std::process::id(), "sr fix", &dir).unwrap();
    fs::write(state.join("subrosa.holder"), record).unwrap();
    let mut waiting = import(&dir, &store.display().to_string())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = std::io::BufRead::lines(std::io::BufReader::new(waiting.stderr.take().unwrap()));
    let mut read = || lines.next().expect("the import ends before its wait").unwrap();
    while read() != "warning[SR5048]: work waits for the lock of the workspace" {}
    // The import read this file before its wait. Another writer changes it now.
    fs::write(
        dir.join("a/Cargo.toml"),
        format!("{manifest}description = \"Changed.\"\n"),
    )
    .unwrap();
    drop(lock);
    let rest: Vec<String> = lines.map(Result::unwrap).collect();
    let refused: Vec<&str> = (rest.iter())
        .filter_map(|line| line.strip_prefix("error[SR3007]: `"))
        .filter_map(|line| line.strip_suffix("` changed while subrosa imported the workspace, so nothing is written"))
        .collect();
    assert_eq!(
        (
            waiting.wait().unwrap().code(),
            refused.len(),
            written.map(|path| dir.join(path).exists())
        ),
        (Some(1), 1, [false; 3]),
        "{rest:?}"
    );
    assert_eq!(
        fs::canonicalize(refused[0]).unwrap(),
        fs::canonicalize(dir.join("a/Cargo.toml")).unwrap()
    );
}

/// Contract (and The trial): `sr import --check` imports into a private
/// copy of the workspace. A check reuses the machine store. An explicit trial measures five phases. The workspace keeps each entry and
/// each byte, and the store keeps no entry of the operation. Its report is the report of `sr import`. Its summary and
/// its `report` record say that it wrote nothing, and name the Cargo files of the fixture, with `rust-toolchain.toml`.
/// The copy leaves out each directory that holds a `CACHEDIR.TAG`. The trial gives its
/// five phases in order, in the human layout of the design and as JSON records. Its leaf is the binary of the member
/// with the largest closure, not the first by path. Catches a check that writes or builds in the workspace, an
/// operation of the store that stays, and a copy that takes the target directory of Cargo. Also catches phases out of
/// order, a second worktree that compiles again, and a leaf of the wrong member. Oracle: the import report, and the
/// manifest rules for the report: one SR3004 line for `workspace.resolver`, by hand, and the Cargo table for the SR3008
/// line of the `CARGO_HOME` of the host. The `copy` record counts the eight files that
/// the test writes outside `target/`, and their bytes. By hand: the cold build compiles `util`, `app`, and `alt`. The
/// no-op compiles none, and the second worktree reuses the three. The leaf is `app`, whose closure also holds `util`,
/// so its edit compiles one crate.
#[test]
fn an_import_check_writes_nothing_and_builds_a_private_copy() {
    let dir = scratch::Scratch::new("check").unwrap();
    let (root, store) = (dir.join("ws"), dir.join("store"));
    let toolchain = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"util\", \"app\", \"alt\"]\nresolver = \"2\"\n",
        ),
        ("rust-toolchain.toml", &toolchain),
        (
            "util/Cargo.toml",
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        ("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hi\"\n}\n"),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
             [dependencies]\nutil = { path = \"../util\" }\n",
        ),
        (
            "app/src/main.rs",
            "fn main() {\n    println!(\"{}\", util::greet());\n}\n",
        ),
        // A second leaf with a smaller closure, first by path.
        (
            "alt/Cargo.toml",
            "[package]\nname = \"alt\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        ("alt/src/main.rs", "fn main() {}\n"),
    ];
    let cache = [
        ("target/CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n"),
        ("target/debug/app", "a build of Cargo\n"),
    ];
    write_files(&root, &files);
    write_files(&root, &cache);
    let before = tree(&root);
    let (code, stdout, stderr) = check(&root, &store, ["--trial", "human"], &[]);
    assert_eq!((code, stdout.as_str()), (Some(0), ""), "{stderr}");
    assert_eq!(tree(&root), before);
    let own: Vec<&str> = (stderr.lines())
        .filter(|line| line.starts_with("warning[") && !inherited::foreign(line.split_once("]: ").unwrap().1, &root))
        .collect();
    let resolver = "warning[SR3004]: Cargo.toml: `workspace.resolver` is not imported as written";
    assert_eq!(
        own,
        [Some(resolver), home()].into_iter().flatten().collect::<Vec<_>>(),
        "{stderr}"
    );
    // Each line of the trial: the phase in 16 columns, its time in the next 7, and what it counted.
    let (_, trial) = (stderr.split_once("\nTrial in a private copy, with an empty store\n")).unwrap_or_default();
    let trial: Vec<String> = (trial.lines().take(5))
        .map(|line| {
            let (phase, time) = (line.get(..18).unwrap_or_default(), line.get(18..25).unwrap_or_default());
            assert!(time.starts_with(' ') && time.ends_with('s'), "{stderr}");
            format!("{phase}{:>7}{}", "<time>", line.get(25..).unwrap_or_default())
        })
        .collect();
    let wanted = [
        ("fetch", "0 sources, 0 toolchain components"),
        ("cold build", "3 compiled"),
        ("warm no-op", "0 compiled"),
        ("second worktree", "0 compiled, 3 reused"),
        ("leaf edit", "1 compiled · app/src/main.rs"),
    ];
    let wanted = wanted.map(|(phase, counted)| format!("  {phase:<16} <time>   {counted}"));
    assert_eq!(trial, wanted, "{stderr}");
    // The summary counts the one native facility of the fixture, that of `CARGO_HOME`, and each line of a file of the
    // host.
    let mut counts = classes(&stderr, &root);
    counts[2] += 1 + usize::from(home().is_some());
    let (cargo, end) = ended(counts, "4 `Cargo.toml` and `rust-toolchain.toml`");
    let wanted = format!(" · 4 manifests and 1 lock, not written{end}");
    let (head, finished) = stderr.split_once("Finished import check in ").unwrap_or_default();
    assert!(head.ends_with(&cargo) && finished.ends_with(&wanted), "{stderr}");
    let (code, stdout, _) = check(&root, &store, ["--check", "json"], &[]);
    let bytes: usize = files.iter().map(|(_, text)| text.len()).sum();
    let copy = format!("{{\"type\":\"copy\",\"files\":8,\"bytes\":{bytes},\"wall\":");
    assert_eq!(
        (code, stdout.lines().next().unwrap().starts_with(&copy)),
        (Some(0), true),
        "{stdout}"
    );
    assert_eq!(
        trial_records(&stdout),
        [r#"{"type":"trial","phase":"build","compiled":3,"reused":0}"#],
        "{stdout}"
    );
    let [unsupported, boundary, facility] = counts;
    let report = format!(
        "{{\"type\":\"report\",\"written\":false,\"manifests\":4,\"locks\":1,\"unsupported\":{unsupported},\
         \"boundary\":{boundary},\"facility\":{facility},\"cargo\":[\"Cargo.toml\",\"alt/Cargo.toml\",\
         \"app/Cargo.toml\",\"util/Cargo.toml\",\"rust-toolchain.toml\"],\"exported\":[\"Cargo.toml\",\
         \"alt/Cargo.toml\",\"app/Cargo.toml\",\"rust-toolchain.toml\",\"util/Cargo.toml\"]}}"
    );
    assert_eq!(stdout.lines().last(), Some(report.as_str()), "{stdout}");
    assert_eq!(tree(&root), before);
    let (code, repeated, stderr) = check(&root, &store, ["--check", "json"], &[]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        trial_records(&repeated),
        [r#"{"type":"trial","phase":"build","compiled":0,"reused":3}"#]
    );
}

/// The preview must give build scripts the normal job count. Treating the build as one action forced it to one job.
/// The report of `sr import --check` gives one SR3008 line for each package
/// and question of the build-time code of its cold build, which subrosa answers from the facts of the build. Catches a
/// build that gives no `asked` record, and one line for each action in place of each package: the build script of
/// `util` runs twice, for the host of the build script of `tool` and for the target. Oracle: the Cargo view gives the
/// canonical query of the script by hand: `cargo metadata --format-version 1 --no-deps in util`. The manifest rules
/// give the SR3004 line of `workspace.resolver`, and the Cargo table the SR3008 line of the `CARGO_HOME` of the host.
#[test]
fn an_import_check_names_each_question_of_build_time_code() {
    let dir = scratch::Scratch::new("asked").unwrap();
    let (root, store) = (dir.join("ws"), dir.join("store"));
    let toolchain = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
    let script = "fn main() {\n    \
                  let jobs = std::thread::available_parallelism().unwrap();\n    \
                  assert_eq!(std::env::var(\"NUM_JOBS\").unwrap(), jobs.to_string());\n    \
                  let cargo = std::env::var_os(\"CARGO\").unwrap();\n    \
                  let output = std::process::Command::new(cargo)\n        \
                  .args([\"metadata\", \"--format-version\", \"1\", \"--no-deps\"])\n        \
                  .output()\n        \
                  .unwrap();\n    \
                  assert!(output.status.success());\n}\n";
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"util\", \"app\", \"tool\"]\nresolver = \"2\"\n",
        ),
        ("rust-toolchain.toml", &toolchain),
        (
            "util/Cargo.toml",
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        ("util/build.rs", script),
        ("util/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hi\"\n}\n"),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
             [dependencies]\nutil = { path = \"../util\" }\n",
        ),
        (
            "app/src/main.rs",
            "fn main() {\n    println!(\"{}\", util::greet());\n}\n",
        ),
        (
            "tool/Cargo.toml",
            "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
             [build-dependencies]\nutil = { path = \"../util\" }\n",
        ),
        ("tool/build.rs", "fn main() {\n    let _ = util::greet();\n}\n"),
        ("tool/src/main.rs", "fn main() {}\n"),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let (code, _, stderr) = check(&root, &store, ["--check", "human"], &[]);
    let own: Vec<&str> = (stderr.lines())
        .filter(|line| line.starts_with("warning[") && !inherited::foreign(line.split_once("]: ").unwrap().1, &root))
        .collect();
    let (resolver, asked) = (
        "warning[SR3004]: Cargo.toml: `workspace.resolver` is not imported as written",
        "warning[SR3008]: `util` asks `cargo metadata --format-version 1 --no-deps in util`",
    );
    assert_eq!(
        (code, own),
        (
            Some(0),
            [Some(resolver), home(), Some(asked)].into_iter().flatten().collect()
        ),
        "{stderr}"
    );
}

/// Contract: a failed phase retains its cost and diagnostics. It ends the trial and removes its copy. The
/// private store holds no tree before the trial, so the report of a registry package has no line of the edges that
/// subrosa cannot check without one. Catches a missing failure record, lost
/// compiler errors, success after failure, later phases, and that line of the export. Oracle: the script compile and
/// failed run count as two actions. The failed library compile counts as one. The first two trials fail in the cold
/// build, and the third in its fetch. The library uses one literal `compile_error!`.
#[test]
fn an_import_check_that_does_not_build_exits_1() {
    let dir = scratch::Scratch::new("fails").unwrap();
    let (root, store) = (dir.join("ws"), dir.join("store"));
    let toolchain = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
    for (path, text) in [
        (
            "Cargo.toml",
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        ("rust-toolchain.toml", &toolchain),
        ("build.rs", "fn main() {\n    panic!(\"no build\");\n}\n"),
        ("src/lib.rs", ""),
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let (code, stdout, _) = check(&root, &store, ["--check", "json"], &[]);
    let errors: Vec<&str> = (stdout.lines())
        .filter(|line| line.contains(r#""severity":"error""#))
        .collect();
    let failed = r#"{"type":"diagnostic","severity":"error","code":"SR5009","message":"the build script of `util` failed: it exited with code 101","#;
    assert_eq!(
        (
            code,
            errors.len(),
            errors.first().is_some_and(|line| line.starts_with(failed))
        ),
        (Some(1), 1, true),
        "{stdout}"
    );
    assert_eq!(
        trial_records(&stdout),
        [r#"{"type":"trial","phase":"build","compiled":2,"reused":0,"failed":true}"#],
        "{stdout}"
    );

    fs::remove_file(root.join("build.rs")).unwrap();
    fs::write(root.join("src/lib.rs"), "compile_error!(\"select a database\");\n").unwrap();
    let (code, stdout, stderr) = check(&root, &store, ["--check", "json"], &[]);
    assert_eq!((code, stderr.as_str()), (Some(1), ""), "{stdout}");
    let records: Vec<json::Json> = stdout.lines().map(json::Json::parse).collect();
    let errors: Vec<&json::Json> = records
        .iter()
        .filter(|record| record.get("severity").text() == "error")
        .collect();
    assert_eq!(errors.len(), 1, "{stdout}");
    let error = errors[0];
    assert_eq!(
        (error.get("code").text(), error.get("message").text()),
        ("SR5003", "build failed · 1 crate had errors (util)"),
        "{stdout}"
    );
    let notes = error.get("notes").texts();
    assert_eq!(notes.len(), 1, "{stdout}");
    let lines: Vec<&str> = notes[0].lines().collect();
    assert_eq!(lines[0], "error: select a database");
    assert!(lines[1].replace('\\', "/").ends_with("src/lib.rs:1:1"), "{}", notes[0]);
    assert_eq!(lines[3], "1 | compile_error!(\"select a database\");");
    assert_eq!(
        trial_records(&stdout),
        [r#"{"type":"trial","phase":"build","compiled":1,"reused":0,"failed":true}"#],
        "{stdout}"
    );

    // A registry package whose archive the index does not hold: its fetch fails. The private store holds no tree before
    // the trial, so the report has no line of the edges that subrosa cannot check without one.
    let index = concat!(
        r#"{"name":"cfg-if","vers":"1.0.4","deps":[],"#,
        r#""cksum":"9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801","#,
        r#""features":{},"yanked":false,"pubtime":"2025-10-15T08:12:46Z"}"#
    );
    for (path, text) in [
        ("registry/config.json", r#"{"dl":"crates/{crate}-{version}.crate"}"#),
        ("registry/cf/g-/cfg-if", &format!("{index}\n")),
        ("ws/src/lib.rs", ""),
        (
            "ws/Cargo.toml",
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
             [dependencies]\ncfg-if = \"1\"\n",
        ),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    let registry = format!("index={}", dir.join("registry").display());
    let (code, stdout, stderr) = check(&root, &store, ["--check", "json"], &[&registry]);
    let phases: Vec<&str> = (stdout.lines())
        .filter_map(|line| line.strip_prefix(r#"{"type":"trial","phase":""#)?.split('"').next())
        .collect();
    assert_eq!(
        (
            code,
            phases.as_slice(),
            stdout.contains("because the store lacks a tree")
        ),
        (Some(1), &["build"][..], false),
        "{stdout}{stderr}"
    );
}

/// An import preview can generate bindings beside a schema above the workspace root.
/// A link to the saved schema directory lets that generator replace the user's bindings.
/// The private build passes. The saved bindings and Git index keep their bytes.
/// On Unix the checkout also holds a file and a directory that the user cannot read, and a socket. `sr import` reads
/// none of them, so the preview passes too. Catches a copy that stops at such an entry with SR3007.
#[test]
fn an_import_check_reads_a_path_above_the_root_in_the_repository() {
    let dir = scratch::Scratch::new("repo").unwrap();
    let (repo, store) = (dir.join("repo"), dir.join("store"));
    let toolchain = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
    let script = "fn main() {\n    \
                  assert_eq!(std::fs::read_to_string(\"../../proto/api.txt\").unwrap(), \"api v1\\n\");\n    \
                  std::fs::write(\"../../proto/bindings.rs\", \"pub const VERSION: u32 = 2;\\n\").unwrap();\n    \
                  let status = std::process::Command::new(\"git\").arg(\"status\").output().unwrap();\n    \
                  assert!(status.status.success());\n}\n";
    for (path, text) in [
        ("proto/api.txt", "api v1\n"),
        ("proto/bindings.rs", "pub const VERSION: u32 = 1;\n"),
        ("rust/Cargo.toml", "[workspace]\nmembers = [\"util\"]\n"),
        ("rust/rust-toolchain.toml", &toolchain),
        (
            "rust/util/Cargo.toml",
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        ("rust/util/build.rs", script),
        ("rust/util/src/lib.rs", ""),
    ] {
        let path = repo.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    git::run(&repo, &["init", "--quiet"]);
    git::run(&repo, &["add", "--all"]);
    let index = fs::read(repo.join(".git/index")).unwrap();
    #[cfg(unix)]
    let (closed, _socket) = {
        use std::os::unix::fs::PermissionsExt;
        let closed = [repo.join("secret.key"), repo.join("private")];
        fs::write(&closed[0], "key\n").unwrap();
        fs::create_dir(&closed[1]).unwrap();
        for path in &closed {
            fs::set_permissions(path, fs::Permissions::from_mode(0o0)).unwrap();
        }
        (
            closed,
            std::os::unix::net::UnixListener::bind(repo.join("daemon.sock")).unwrap(),
        )
    };
    let (code, stdout, _) = check(&repo.join("rust"), &store, ["--check", "json"], &[]);
    // The fixture goes at the end of the test, which needs each entry readable.
    #[cfg(unix)]
    for (path, mode) in closed.iter().zip([0o600, 0o700]) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    let phases: Vec<&str> = (stdout.lines())
        .filter_map(|line| line.strip_prefix(r#"{"type":"trial","phase":""#)?.split('"').next())
        .collect();
    let all = ["build"];
    assert_eq!((code, phases.as_slice()), (Some(0), &all[..]), "{stdout}");
    assert_eq!(
        fs::read_to_string(repo.join("proto/bindings.rs")).unwrap(),
        "pub const VERSION: u32 = 1;\n"
    );
    assert!(
        fs::read(repo.join(".git/index")).unwrap() == index,
        "git rewrote the index of the user"
    );
}

/// Two relative paths to one package must export one Cargo lock record. Tokio's nested fuzz workspace reaches
/// its parent directly and through a sibling. Cargo supplies the original lock for the same three packages.
#[test]
fn an_import_keeps_one_lock_record_for_an_external_path_package() {
    let dir = scratch::Scratch::new("import-one-path").unwrap();
    for (path, name, deps) in [
        ("stream", "stream", ""),
        ("helper", "helper", "[dependencies]\nstream = { path = '../stream' }\n"),
        (
            "stream/fuzz",
            "consumer",
            "[workspace]\n\n[dependencies]\nstream = { path = '..' }\nhelper = { path = '../../helper' }\n",
        ),
    ] {
        let manifest = format!("[package]\nname = '{name}'\nversion = '1.0.0'\nedition = '2021'\n\n{deps}");
        write_files(
            &dir.join(path),
            &[("Cargo.toml", manifest.as_str()), ("src/lib.rs", "")],
        );
    }
    let ws = dir.join("stream/fuzz");
    let lock = ws.join("Cargo.lock");
    let cargo = cargo::consumer(&ws, &dir.join("cargo-home"))
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert_eq!(
        cargo.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&cargo.stderr)
    );
    let expected = fs::read_to_string(&lock).unwrap();
    let (code, _, stderr) = native_in(&dir, "stream/fuzz", &["--offline", "import"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(fs::read_to_string(lock).unwrap(), expected);
}

/// A locked import keeps two local versions of one dependency outside a lone package's workspace.
/// Catch duplicate member tables in the translation and Cargo adding both paths to the export.
#[test]
fn an_import_keeps_two_path_versions_outside_the_workspace() {
    let dir = scratch::Scratch::new("import-two-paths").unwrap();
    let root = dir.join("app");
    let deps =
        "[dependencies]\nold = { package = 'shared', path = 'old' }\nnew = { package = 'shared', path = 'new' }\n";
    for (path, name, major, deps) in [("", "app", 1, deps), ("old", "shared", 1, ""), ("new", "shared", 2, "")] {
        let text = format!("[package]\nname = '{name}'\nversion = '{major}.0.0'\nedition = '2021'\n{deps}");
        write_files(&root.join(path), &[("Cargo.toml", text.as_str()), ("src/lib.rs", "")]);
    }
    let metadata = || {
        let output = cargo::consumer(&root, &dir.join("cargo-home"))
            .args(["metadata", "--offline", "--format-version", "1"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let graph = json::Json::parse(&String::from_utf8(output.stdout).unwrap());
        assert_eq!(graph.get("workspace_members").items().len(), 1);
        assert_eq!(graph.get("packages").items().len(), 3);
    };
    metadata();
    let lock = root.join("Cargo.lock");
    let expected = fs::read(&lock).unwrap();
    let (code, _, stderr) = native_in(&dir, "app", &["--offline", "import"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(fs::read(&lock).unwrap(), expected);
    metadata();
    assert_eq!(fs::read(lock).unwrap(), expected);
}

/// The exported Cargo lock keeps a registry dependency that a root patch binds to another member.
/// Tokio's exported crates lost these edges when they kept their registry declarations for downstream workspaces.
#[test]
fn an_export_keeps_a_members_dependency_on_a_patched_member() {
    let dir = scratch::Scratch::new("export-patched-member").unwrap();
    let ws = dir.join("ws");
    write_files(
        &ws,
        &[
            (
                "subrosa.toml",
                "[workspace]\nmembers = ['app', 'base']\n\n[patch]\nbase = { path = 'base' }\n",
            ),
            (
                "app/subrosa.toml",
                "[package]\nname = 'app'\nversion = '1.0.0'\nedition = '2021'\n\n[deps]\nbase = { version = '1', registry = 'crates-io' }\n",
            ),
            (
                "base/subrosa.toml",
                "[package]\nname = 'base'\nversion = '1.0.0'\nedition = '2021'\n",
            ),
            ("app/src/lib.rs", ""),
            ("base/src/lib.rs", ""),
        ],
    );
    let (code, _, stderr) = native(&dir, &["--offline", "export"]);
    assert_eq!(code, Some(0), "{stderr}");
    let lock = ws.join("Cargo.lock");
    let exported = fs::read_to_string(&lock).unwrap();
    let cargo = cargo::consumer(&ws, &dir.join("cargo-home"))
        .args(["metadata", "--offline", "--format-version", "1"])
        .output()
        .unwrap();
    assert_eq!(
        cargo.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&cargo.stderr)
    );
    assert_eq!(exported, fs::read_to_string(lock).unwrap());
}

/// Contract: `sr import --check` answers as `sr import` does when the lock reads a directory outside the workspace,
/// and no checkout holds both. Four cases: a path dependency beside the workspace, a path dependency of that path
/// package, a path package that inherits from the workspace above it, and a `[patch]` that gives a registry package
/// a path. The private copy holds each such directory at its relative path. So the lock reads each `Cargo.toml`, the
/// import writes its export, and the trial builds each crate. The copy takes no other file of the directory above
/// them, and each saved file keeps its bytes. Catches a copy of the workspace alone: SR1001 for
/// `../companion/Cargo.toml`, no export, and no trial. Also catches a copy with no manifest of the inherited
/// workspace (SR1017), and a copy of the whole directory above them. Oracle: the fixture by hand.
/// The `copy` record counts the files of the workspace and
/// of each named directory. The export goes over the two Cargo files that the import read. No case has a source to
/// fetch. The cold build compiles each crate once, the no-op compiles none, and the edit of the binary compiles one.
#[test]
fn an_import_check_copies_each_path_package_outside_the_workspace() {
    let dir = scratch::Scratch::new("outside").unwrap();
    let store = dir.join("store");
    let package = |name: &str, version: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2024\"\n")
    };
    let beside = "companion = { path = \"../companion\" }\n";
    let cases = [
        (
            "sibling",
            beside,
            vec![
                ("companion/Cargo.toml", package("companion", "0.1.0")),
                ("companion/src/lib.rs", "pub const N: u32 = 41 + 1;\n".to_owned()),
            ],
            2,
        ),
        (
            "indirect",
            beside,
            vec![
                (
                    "companion/Cargo.toml",
                    format!(
                        "{}[dependencies]\ninner = {{ path = \"../deeper\" }}\n",
                        package("companion", "0.1.0")
                    ),
                ),
                ("companion/src/lib.rs", "pub const N: u32 = inner::N;\n".to_owned()),
                ("deeper/Cargo.toml", package("inner", "0.1.0")),
                ("deeper/src/lib.rs", "pub const N: u32 = 42;\n".to_owned()),
            ],
            3,
        ),
        (
            "inherits",
            "companion = { path = \"../lib/crates/companion\" }\n",
            vec![
                (
                    "lib/Cargo.toml",
                    "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"0.1.0\"\nedition = \"2024\"\n"
                        .to_owned(),
                ),
                (
                    "lib/crates/companion/Cargo.toml",
                    "[package]\nname = \"companion\"\nversion.workspace = true\nedition.workspace = true\n".to_owned(),
                ),
                ("lib/crates/companion/src/lib.rs", "pub const N: u32 = 42;\n".to_owned()),
            ],
            2,
        ),
        (
            "patched",
            "companion = \"1\"\n\n[patch.crates-io]\ncompanion = { path = \"../companion\" }\n",
            vec![
                ("companion/Cargo.toml", package("companion", "1.0.0")),
                ("companion/src/lib.rs", "pub const N: u32 = 42;\n".to_owned()),
            ],
            2,
        ),
    ];
    // Only the `patched` case reads the registry. Its package comes from the path, so the registry needs no archive.
    let index = concat!(
        r#"{"name":"companion","vers":"1.0.0","deps":[],"#,
        r#""cksum":"9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801","#,
        r#""features":{},"yanked":false,"pubtime":"2025-10-15T08:12:46Z"}"#
    );
    for (path, text) in [
        (
            "registry/config.json",
            r#"{"dl":"crates/{crate}-{version}.crate"}"#.to_owned(),
        ),
        ("registry/co/mp/companion", format!("{index}\n")),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    let registry = format!("index={}", dir.join("registry").display());
    for (case, dependencies, named, crates) in cases {
        let saved = dir.join(case);
        let consumer = format!(
            "[workspace]\n{}[dependencies]\n{dependencies}",
            package("consumer", "0.1.0")
        );
        let mut files = vec![
            ("ws/Cargo.toml", consumer),
            (
                "ws/rust-toolchain.toml",
                format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel()),
            ),
            (
                "ws/src/main.rs",
                "fn main() {\n    println!(\"{}\", companion::N);\n}\n".to_owned(),
            ),
        ];
        files.extend(named);
        write_files(&saved, &files);
        // The lock reads no file of this name, so the copy leaves it out.
        fs::write(saved.join("notes.txt"), "saved\n").unwrap();
        let before = tree(&saved);
        let (code, stdout, stderr) = check(&saved.join("ws"), &store, ["--check", "json"], &[&registry]);
        let errors: Vec<&str> = (stdout.lines())
            .filter(|line| line.contains(r#""severity":"error""#))
            .collect();
        assert_eq!((code, errors), (Some(0), Vec::new()), "{case}: {stdout}{stderr}");
        let bytes: usize = files.iter().map(|(_, text)| text.len()).sum();
        let copy = format!(
            "{{\"type\":\"copy\",\"files\":{},\"bytes\":{bytes},\"wall\":",
            files.len()
        );
        let exported =
            r#""cargo":["Cargo.toml","rust-toolchain.toml"],"exported":["Cargo.toml","rust-toolchain.toml"]}"#;
        let (first, last) = (stdout.lines().next().unwrap(), stdout.lines().last().unwrap());
        assert!(first.starts_with(&copy) && last.ends_with(exported), "{case}: {stdout}");
        // The second worktree is a moved copy. This contract does not give its counts for a package outside the root.
        assert_eq!(
            trial_records(&stdout),
            [format!(
                r#"{{"type":"trial","phase":"build","compiled":{crates},"reused":0}}"#
            )],
            "{case}: {stdout}"
        );
        assert_eq!(tree(&saved), before, "{case}");
    }
}

/// Contract: the private copy of `sr import --check` has a bound. Outside the workspace, the levels of its checkout
/// above it and the directories that the lock reads hold at most 1048576 files and 4 GiB together. At that bound the
/// preview stops with SR3016, whose note names the directory. It then copies no more, builds nothing, removes its copy,
/// and exits 1. Each saved file keeps its bytes. Catches a copy with no bound, which fills the store when a path names
/// a wide directory, or when `.git` is in a wide directory above the workspace, such as a home directory. Oracle: the
/// code table gives the bound, and each fixture is by hand. A file of 4 GiB and one byte is in the named directory, or
/// in a level of the checkout above the workspace. The file is sparse, so it takes no block of the disk. NTFS gives
/// each byte of a new length a block, so the test runs on Unix.
#[cfg(unix)]
#[test]
fn an_import_check_stops_at_the_bound_of_its_copy() {
    let dir = scratch::Scratch::new("bound").unwrap();
    let package = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
    let consumer = |deps: &str| format!("[workspace]\n{}{deps}", package("consumer"));
    let main = "fn main() {}\n".to_owned();
    let outside = [
        (
            "outside/ws/Cargo.toml",
            consumer("[dependencies]\ncompanion = { path = \"../companion\" }\n"),
        ),
        ("outside/ws/src/main.rs", main.clone()),
        ("outside/companion/Cargo.toml", package("companion")),
        ("outside/companion/src/lib.rs", String::new()),
    ];
    let checkout = [
        ("checkout/one/two/ws/Cargo.toml", consumer("")),
        ("checkout/one/two/ws/src/main.rs", main),
    ];
    fs::create_dir_all(dir.join("checkout/.git")).unwrap();
    // Each case: its files, its workspace, its wide file, and the note of the error with the directory that it names.
    let cases = [
        (
            &outside[..],
            "outside/ws",
            "outside/companion/wide.bin",
            [
                "the copy stopped in `",
                "`, which holds a path package or its workspace",
            ],
            "outside/companion",
        ),
        (
            &checkout[..],
            "checkout/one/two/ws",
            "checkout/one/wide.bin",
            [
                "the copy stopped in the levels of the checkout `",
                "` above the workspace",
            ],
            "checkout",
        ),
    ];
    for (files, root, wide, [before, after], named) in cases {
        write_files(&dir, files);
        let (wide, length) = (dir.join(wide), (4 << 30) + 1);
        fs::File::create(&wide).unwrap().set_len(length).unwrap();
        let store = dir.join(named).with_extension("store");
        let (code, stdout, stderr) = check(&dir.join(root), &store, ["--check", "json"], &[]);
        assert_eq!((code, stderr.as_str()), (Some(1), ""), "{named}: {stdout}");
        let records: Vec<json::Json> = stdout.lines().map(json::Json::parse).collect();
        let kinds: Vec<&str> = (records.iter())
            .filter(|record| record.get("severity").text() != "warning")
            .map(|record| record.get("type").text())
            .collect();
        assert_eq!(kinds, ["diagnostic"], "{named}: {stdout}");
        let error = (records.iter())
            .find(|record| record.get("severity").text() == "error")
            .unwrap();
        assert_eq!(
            (error.get("code").text(), error.get("message").text()),
            (
                "SR3016",
                "the private copy passes its bound of 1048576 files and 4 GiB outside the workspace"
            ),
            "{named}: {stdout}"
        );
        let notes = error.get("notes").texts();
        let stopped = (notes.first())
            .and_then(|note| note.strip_prefix(before))
            .and_then(|note| note.strip_suffix(after));
        assert_eq!(
            (notes.len(), stopped.map(|path| fs::canonicalize(path).unwrap())),
            (1, Some(fs::canonicalize(dir.join(named)).unwrap())),
            "{named}: {stdout}"
        );
        for (path, text) in files {
            assert_eq!(&fs::read_to_string(dir.join(path)).unwrap(), text, "{path}");
        }
        assert_eq!(fs::metadata(&wide).unwrap().len(), length, "{named}");
    }
}

/// Contract: the private copy of `sr import --check` stays below its private directory. A path dependency with more
/// `..` than the workspace has levels names a directory above the top of the file system. The host reads that path
/// from the top, so Cargo and `sr import` find the package. No place below the private directory is at that relative
/// path. So the preview stops with SR3007, which names the cause, before it copies a file, and it removes its
/// directory. Each saved file keeps its bytes. Catches a copy at that relative path from the private tree. Such a
/// copy leaves the private directory, and with enough `..` its target is the saved directory. Oracle: the fixture by
/// hand. The path has eight more `..` than the path of the workspace has parts, and then the path of the package
/// from the top.
#[test]
fn an_import_check_copies_no_directory_above_the_top_of_the_file_system() {
    let dir = scratch::Scratch::new("climbs").unwrap();
    let (root, store) = (dir.join("ws"), dir.join("store"));
    let package = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
    let below: Vec<String> = (dir.join("companion").components())
        .filter_map(|part| match part {
            std::path::Component::Normal(name) => Some(name.to_str().unwrap().to_owned()),
            _ => None,
        })
        .collect();
    let climbs = format!("{}{}", "../".repeat(root.components().count() + 8), below.join("/"));
    for (path, text) in [
        (
            "ws/Cargo.toml",
            format!(
                "[workspace]\n{}[dependencies]\ncompanion = {{ path = \"{climbs}\" }}\n",
                package("consumer")
            ),
        ),
        ("ws/src/main.rs", "fn main() {}\n".to_owned()),
        ("companion/Cargo.toml", package("companion")),
        ("companion/src/lib.rs", String::new()),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let before = [tree(&root), tree(&dir.join("companion"))];
    let (code, stdout, stderr) = check(&root, &store, ["--check", "json"], &[]);
    let records: Vec<json::Json> = stdout.lines().map(json::Json::parse).collect();
    let errors: Vec<&json::Json> = (records.iter())
        .filter(|record| record.get("severity").text() == "error")
        .collect();
    let error = errors.first().copied().unwrap_or(&json::Json::Null);
    let message = error.get("message").text();
    let named = message.starts_with("cannot copy the workspace: `")
        && message.ends_with("` is above the top of the file system");
    assert_eq!(
        (code, errors.len(), error.get("code").text(), named),
        (Some(1), 1, "SR3007", true),
        "{stdout}{stderr}"
    );
    assert_eq!(
        error.get("help").texts(),
        ["write the path of that package with fewer `..`"],
        "{stdout}"
    );
    assert_eq!([tree(&root), tree(&dir.join("companion"))], before);
}

/// Contract: build-time code in the preview writes no file of the repository of the user, also when the workspace is
/// in a linked worktree. The `.git` of such a worktree is a file that names its directory of git in the main
/// repository, which holds its `HEAD` and its index (`gitrepository-layout`). The copy holds a directory of git of its
/// own. So a `git status` of a build script reads a valid repository on the branch of the worktree, and writes the
/// index of the copy. Each file of the main repository keeps its length and its time, the index of the worktree keeps
/// its bytes, and the worktree keeps each entry. Catches a copy of the `.git` file as it is: git in the copy then
/// writes the index of the saved worktree again. Oracle: the fixture by hand. The worktree is on the branch `side`,
/// which the script reads, and the layout of git gives the place of its index.
#[test]
fn an_import_check_writes_no_file_of_the_repository_of_a_linked_worktree() {
    let dir = scratch::Scratch::new("linked").unwrap();
    let (main, linked, store) = (dir.join("main"), dir.join("linked"), dir.join("store"));
    let script = "fn main() {\n    \
                  let git = |args: &[&str]| std::process::Command::new(\"git\").args(args).output().unwrap();\n    \
                  assert!(git(&[\"status\"]).status.success());\n    \
                  let branch = git(&[\"rev-parse\", \"--abbrev-ref\", \"HEAD\"]);\n    \
                  assert_eq!(String::from_utf8(branch.stdout).unwrap().trim(), \"side\");\n}\n";
    for (path, text) in [
        (
            "Cargo.toml",
            "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        (
            "rust-toolchain.toml",
            &format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel()),
        ),
        ("build.rs", script),
        ("src/lib.rs", ""),
    ] {
        let path = main.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    git::run(&main, &["init", "--quiet"]);
    git::run(&main, &["add", "--all"]);
    git::run(&main, &["commit", "--quiet", "-m", "one"]);
    git::run(
        &main,
        &["worktree", "add", "--quiet", "-b", "side", linked.to_str().unwrap()],
    );
    // Each file below the main repository, with its length and its time.
    let stamps = || {
        let (mut files, mut pending) = (Vec::new(), vec![main.join(".git")]);
        while let Some(next) = pending.pop() {
            for entry in fs::read_dir(&next).unwrap() {
                let (path, metadata) = (entry.as_ref().unwrap().path(), entry.unwrap().metadata().unwrap());
                match metadata.is_dir() {
                    true => pending.push(path),
                    false => files.push((path, metadata.len(), metadata.modified().unwrap())),
                }
            }
        }
        files.sort();
        files
    };
    let index = main.join(".git/worktrees/linked/index");
    let before = (stamps(), fs::read(&index).unwrap(), tree(&linked));
    let (code, stdout, stderr) = check(&linked, &store, ["--check", "json"], &[]);
    let phases: Vec<&str> = (stdout.lines())
        .filter_map(|line| line.strip_prefix(r#"{"type":"trial","phase":""#)?.split('"').next())
        .collect();
    let all = ["build"];
    assert_eq!((code, phases.as_slice()), (Some(0), &all[..]), "{stdout}{stderr}");
    let after = (stamps(), fs::read(&index).unwrap(), tree(&linked));
    assert!(after == before, "the preview wrote the repository of the user");
}

/// A preview relocates literal and escaped dependency paths. Its build script writes only into the private copy.
/// The package description contains the same path. The build checks that the preview preserves that value.
#[test]
fn an_import_check_builds_a_copy_of_an_absolute_path_dependency() {
    let dir = scratch::Scratch::new("absolute").unwrap();
    let package = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    for escaped in [false, true] {
        let (repo, store) = (
            dir.join(format!("repo-{escaped}")),
            dir.join(format!("store-{escaped}")),
        );
        let generator = repo.join("libs").join("gen");
        // The escape spells the first character of the path as a code point.
        let plain = format!("{generator:?}");
        let first = generator.to_str().unwrap().chars().next().unwrap();
        let path = match escaped {
            false => plain,
            true => {
                let rest = plain
                    .strip_prefix('"')
                    .and_then(|rest| rest.strip_prefix(first))
                    .unwrap();
                format!("\"\\u{:04X}{rest}", u32::from(first))
            }
        };
        let consumer = format!(
            "{}description = {path}\n[workspace]\n[dependencies]\ngen = {{ path = {path} }}\n",
            package("consumer")
        );
        for (path, text) in [
            ("ws/Cargo.toml", consumer),
            (
                "ws/rust-toolchain.toml",
                format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel()),
            ),
            (
                "ws/build.rs",
                format!(
                    "fn main() {{ assert_eq!(std::env::var(\"CARGO_PKG_DESCRIPTION\").unwrap(), {generator:?}); }}"
                ),
            ),
            ("ws/src/main.rs", "fn main() {\n    gen::f();\n}\n".to_owned()),
            ("libs/gen/Cargo.toml", package("gen")),
            ("libs/gen/src/lib.rs", "pub fn f() {}\n".to_owned()),
            (
                "libs/gen/build.rs",
                "fn main() {\n    std::fs::write(\"written.txt\", \"x\").unwrap();\n}\n".to_owned(),
            ),
        ] {
            let path = repo.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        git::run(&repo, &["init", "--quiet"]);
        let before = tree(&generator);
        let (code, stdout, stderr) = check(&repo.join("ws"), &store, ["--check", "json"], &[]);
        let phases: Vec<&str> = (stdout.lines())
            .filter_map(|line| line.strip_prefix(r#"{"type":"trial","phase":""#)?.split('"').next())
            .collect();
        let error = (stdout.lines().map(json::Json::parse))
            .find(|record| record.get("severity").text() == "error")
            .map(|error| {
                (
                    error.get("code").text().to_owned(),
                    error.get("message").text().to_owned(),
                )
            });
        let all = ["build"];
        assert_eq!(
            (code, phases.as_slice(), error),
            (Some(0), &all[..], None),
            "{stdout}{stderr}"
        );
        assert_eq!(tree(&generator), before, "escaped: {escaped}");
    }
}

fn check(root: &Path, store: &Path, [mode, format]: [&str; 2], keys: &[&str]) -> (Option<i32>, String, String) {
    let mut command = Command::new(crate::support::executable());
    command.args(["--set", &format!("store={}", store.display())]);
    for key in keys {
        command.args(["--set", key]);
    }
    for (key, value) in pinned::keys(pinned::channel(), pinned::sysroot()) {
        command.args(["--set", &format!("{key}={value}")]);
    }
    command.args(["import", mode, "--format", format]).current_dir(root);
    host(&mut command);
    let output = command.output().unwrap();
    // The shared store can still flush compiled units. Each finished import must release its own private copy.
    let staging = store.join("tmp");
    if staging.try_exists().unwrap() {
        for operation in fs::read_dir(staging).unwrap() {
            let copy = operation.unwrap().path().join("import");
            assert!(!copy.try_exists().unwrap(), "import left {}", copy.display());
        }
    }
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (output.status.code(), text(output.stdout), text(output.stderr))
}

/// Contract: a git dependency and a path dependency outside the workspace keep their
/// `version` through the import, the native manifest, and the export. Cargo checks that version against the package of
/// the source, and `cargo publish` writes it in place of the source. A resolve fails when the package does not meet the
/// version, as Cargo fails. Catches a version that one of the three drops, so that Cargo reads the requirement `*` of the
/// export, and a resolve that takes a package of another version. Oracle: the `req` of each dependency in `cargo
/// metadata --no-deps` of the pinned Cargo, on the Cargo files of the team and on the export, and the rule of Cargo for
/// a git or a path dependency. Stock Cargo must accept the first export from an empty store under `--locked`, also the
/// edge of the path package `ext` to the member `base`, which the resolved view names as a member. The same holds for
/// the edge of `app` to `base`, which a hand-written entry names by its path.
#[test]
fn a_git_or_path_dependency_keeps_its_version_through_the_import_and_the_export() {
    let dir = scratch::Scratch::new("git-version").unwrap();
    let (up, ws) = (dir.join("up"), dir.join("ws"));
    for (path, text) in [
        (
            "up/Cargo.toml",
            "[package]\nname = \"side\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("up/src/lib.rs", ""),
        (
            "ext/Cargo.toml",
            "[package]\nname = \"ext\"\nversion = \"0.3.1\"\nedition = \"2021\"\n\n[dependencies]\nbase = { path = \"../ws/base\" }\n",
        ),
        ("ext/src/lib.rs", ""),
        (
            "ws/base/Cargo.toml",
            "[package]\nname = \"base\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n",
        ),
        ("ws/base/src/lib.rs", ""),
        ("ws/src/lib.rs", ""),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    git::run(&up, &["init", "-q"]);
    git::run(&up, &["add", "-A"]);
    git::run(&up, &["commit", "-q", "-m", "one"]);
    let (url, rev) = (git::file_url(&up), git::run(&up, &["rev-parse", "HEAD"]));
    let entries = [
        "ext = { version = \"=0.3.1\", path = \"../ext\" }\n".to_owned(),
        format!("side = {{ version = \"=0.1.0\", git = \"{url}\", rev = \"{rev}\" }}\n"),
    ];
    fs::write(
        ws.join("Cargo.toml"),
        format!(
            "[workspace]\nmembers = [\"base\"]\n\n[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n[dependencies]\n{}",
            entries.concat()
        ),
    )
    .unwrap();
    let reqs = || {
        let output = (cargo::consumer(&ws, &dir.join("home")))
            .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let metadata = json::Json::parse(&String::from_utf8(output.stdout).unwrap());
        let mut packages = metadata.get("packages").items().iter();
        let package = packages.find(|package| package.get("name").text() == "app").unwrap();
        let mut reqs: Vec<(String, String)> = (package.get("dependencies").items().iter())
            .map(|dep| (dep.get("name").text().to_owned(), dep.get("req").text().to_owned()))
            .collect();
        reqs.sort();
        reqs
    };
    let written = [("ext", "=0.3.1"), ("side", "=0.1.0")].map(|(name, req)| (name.to_owned(), req.to_owned()));
    assert_eq!(reqs(), written);
    let (code, _, stderr) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{stderr}");
    let manifest = fs::read_to_string(ws.join("subrosa.toml")).unwrap();
    for entry in &entries {
        assert!(manifest.contains(entry), "{entry}\n{manifest}");
    }
    assert_eq!(reqs(), written);
    let manifest = manifest.replace("[deps]\n", "[deps]\nbase = { path = \"base\" }\n");
    fs::write(ws.join("subrosa.toml"), &manifest).unwrap();
    let (code, _, stderr) = native(&dir, &["lock"]);
    assert_eq!(code, Some(0), "{stderr}");
    // The fresh-store export starts after the import store finishes writing to its original path.
    scratch::wait_for_flushes(&dir.join("store"), true).unwrap();
    fs::rename(dir.join("store"), dir.join("import-store")).unwrap();
    let (code, _, stderr) = native(&dir, &["export"]);
    assert!(code == Some(0) && !stderr.contains("SR3015"), "{stderr}");
    let root = fs::read_to_string(ws.join("Cargo.toml")).unwrap();
    assert!(!root.contains("exclude"), "{root}");
    let checked = cargo::consumer(&ws, &dir.join("home"))
        .args(["metadata", "--locked", "--format-version", "1"])
        .output()
        .unwrap();
    assert!(checked.status.success(), "{}", String::from_utf8_lossy(&checked.stderr));
    let metadata = json::Json::parse(&String::from_utf8(checked.stdout).unwrap());
    let side = metadata
        .get("packages")
        .items()
        .iter()
        .find(|pkg| pkg.get("name").text() == "side")
        .unwrap();
    assert_eq!(side.get("version").text(), "0.1.0");
    assert!(side.get("source").text().ends_with(&format!("#{rev}")));
    let stable = format!("toolchains.stable={}", pinned::sysroot());
    let query = ["--set", &stable, "query", "--view", "resolved", "--format", "json"];
    let (code, view, stderr) = native(&dir, &query);
    assert_eq!(code, Some(0), "{stderr}");
    let ext = view
        .lines()
        .find(|line| line.contains(r#""id":"ext 0.3 (path ../ext)""#))
        .unwrap();
    assert!(ext.ends_with(r#""binds":[{"member":"base"}]}"#), "{ext}");
    // As Cargo, a resolve takes the package of the source only when it meets the version.
    for (held, wanted, name, near) in [
        ("=0.1.0", "=0.2.0", "side", "0.1.0"),
        ("=0.3.1", "=0.4.0", "ext", "0.3.1"),
    ] {
        fs::write(ws.join("subrosa.toml"), manifest.replace(held, wanted)).unwrap();
        let (code, _, stderr) = native(&dir, &["lock"]);
        let note =
            format!("= note: Because no version of `{name}` matches `{wanted}` (the newest near it is `{near}`)");
        assert!(code == Some(1) && stderr.contains(&note), "{stderr}");
    }
}

/// Contract: the export of each member names the version of each member that an edge of a normal or a build table
/// names. So `cargo package` takes a member that publishes, and the registry gets the version in place of the path, as
/// in the form of `sr publish`. A member that publishes nowhere names it too, so a check of the Cargo form finds it.
/// Catches such an edge with no version, which `cargo package` refuses: "all dependencies must have a version
/// requirement specified when packaging". Oracle: `cargo package --no-verify --offline --exclude-lockfile` of the
/// pinned Cargo on the export, and the version of `util`, by hand.
#[test]
fn an_exported_member_names_the_version_of_each_member_that_it_needs() {
    let dir = scratch::Scratch::new("member-version").unwrap();
    let package = |name: &str, version: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"{version}\"\nlicense = \"MIT\"\ndescription = \"{name}\"\n\
             publish = [\"crates-io\"]\n"
        )
    };
    for (path, text) in [
        (
            "ws/subrosa.toml",
            "[workspace]\nmembers = [\"app\", \"cli\", \"util\"]\n".to_owned(),
        ),
        (
            "ws/app/subrosa.toml",
            format!("{}\n[deps]\nutil = true\n", package("app", "0.1.0")),
        ),
        ("ws/app/src/lib.rs", String::new()),
        (
            "ws/cli/subrosa.toml",
            "[package]\nname = \"cli\"\npublish = []\n\n[deps]\nutil = true\n".to_owned(),
        ),
        ("ws/cli/src/lib.rs", String::new()),
        ("ws/util/subrosa.toml", package("util", "0.2.0")),
        ("ws/util/src/lib.rs", String::new()),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    let (code, _, stderr) = native(&dir, &["export"]);
    assert_eq!(code, Some(0), "{stderr}");
    let edge = "[dependencies]\nutil = { version = \"0.2.0\", path = \"../util\" }\n";
    for member in ["app", "cli"] {
        let manifest = fs::read_to_string(dir.join(format!("ws/{member}/Cargo.toml"))).unwrap();
        assert!(manifest.contains(edge), "{member}: {edge}\n{manifest}");
    }
    let output = (cargo::consumer(&dir.join("ws"), &dir.join("home")))
        .args(["package", "-p", "app", "--no-verify", "--offline", "--exclude-lockfile"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// Import preserves wildcard and bounded member paths through Cargo export. A changed bound changes dependency policy findings.
#[test]
fn an_import_preserves_the_requirements_of_member_paths() {
    let dir = scratch::Scratch::new("member-requirements").unwrap();
    let ws = dir.join("ws");
    write_files(
        &ws,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"app\", \"util\"]\nresolver = \"2\"\n[workspace.dependencies]\nutil = { path = \"util\" }\n",
            ),
            (
                "app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"1.0.0\"\npublish = false\n[dependencies]\nutil.workspace = true\n[dev-dependencies]\nutil = { path = \"../util\", version = \"=0.2.0\" }\n",
            ),
            ("app/src/lib.rs", ""),
            (
                "util/Cargo.toml",
                "[package]\nname = \"util\"\nversion = \"0.2.0\"\npublish = false\n",
            ),
            ("util/src/lib.rs", ""),
        ],
    );
    let (code, _, stderr) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{stderr}");
    let exported = fs::read_to_string(ws.join("app/Cargo.toml")).unwrap();
    assert!(
        exported.contains("[dependencies]\nutil = { path = \"../util\" }"),
        "{exported}"
    );
    assert!(
        exported.contains("[dev-dependencies]\nutil = { version = \"=0.2.0\", path = \"../util\" }"),
        "{exported}"
    );
}

/// The default build skips the locked codec. The `std` feature needs both of its features.
fn imported_codec() -> scratch::Scratch {
    let dir = scratch::Scratch::new("optional-codec").unwrap();
    let ws = dir.join("ws");
    write_files(
        &ws,
        &[
            (
                "rust-toolchain.toml",
                format!("[toolchain]\nchannel='{}'\n", pinned::channel()).as_str(),
            ),
            (
                "Cargo.toml",
                "[package]\nname='app'\nversion='1.0.0'\nedition='2024'\nlicense='MIT'\n\
                 [dependencies]\ncodec={package='other',path='codec',optional=true}\n\
                 [features]\nstd=['alloc','codec/std','codec/io']\nalloc=[]\nweak=['codec?/std']\n\
                 explicit=['dep:codec','codec?/std','codec']\ncodec=['dep:codec']\n",
            ),
            (
                "Cargo.lock",
                "version=4\n[[package]]\nname='app'\nversion='1.0.0'\ndependencies=['other']\n\
                 [[package]]\nname='other'\nversion='1.0.0'\n",
            ),
            (
                "src/lib.rs",
                r#"#[cfg(all(feature="std", not(feature="codec")))] compile_error!("missing codec");
                   #[cfg(feature="std")] pub fn run() { codec::both() }"#,
            ),
            (
                "codec/Cargo.toml",
                "[package]\nname='other'\nversion='1.0.0'\nedition='2024'\nlicense='ISC'\n[features]\nstd=[]\nio=[]\n",
            ),
            (
                "codec/src/lib.rs",
                r#"#[cfg(all(feature="std", feature="io"))] pub fn both() {}"#,
            ),
        ],
    );
    let (code, _, err) = native(&dir, &["import", "--offline"]);
    assert_eq!(code, Some(0), "{err}");
    dir
}

/// Cargo metadata distinguishes a strong forward from separate activation and weak forwarding.
/// A clean export must preserve both declarations even when they activate the same features.
#[test]
fn export_preserves_optional_feature_declarations() {
    let dir = imported_codec();
    let ws = dir.join("ws");
    let (code, _, err) = native(&dir, &["check", "--locked", "--offline", "--features", "std"]);
    assert_eq!(code, Some(0), "{err}");
    fs::remove_file(ws.join("Cargo.toml")).unwrap();
    let (code, _, err) = native(&dir, &["export", "--locked", "--offline"]);
    assert_eq!(code, Some(0), "{err}");
    let output = cargo::consumer(&ws, &dir.join("home"))
        .args(["metadata", "--offline", "--locked", "--format-version", "1"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let data = json::Json::parse(&String::from_utf8(output.stdout).unwrap());
    let features = data.get("packages").items()[0].get("features");
    assert_eq!(features.get("std").texts(), ["alloc", "codec/std", "codec/io"]);
    assert_eq!(features.get("weak").texts(), ["codec?/std"]);
    assert_eq!(features.get("explicit").texts(), ["dep:codec", "codec?/std", "codec"]);
}

/// Contract: an import keeps a dev-dependency of a package on itself, which gives the tests of the package the features
/// of the edge. The native manifest holds it as a test edge to the library of the package, and the export writes it
/// back. So the import changes no byte of `Cargo.lock`, and Cargo accepts the export with `--locked`. Catches an export
/// with no such edge: Cargo then builds the tests with no feature of the edge, and the import takes the package out of
/// its own dependencies in `Cargo.lock`. Oracle: the `Cargo.lock`
/// that Cargo 1.100 writes for this manifest, and `cargo metadata --locked --offline` of the pinned Cargo on the export.
#[test]
fn an_import_keeps_a_test_edge_of_a_package_to_its_own_library() {
    let dir = scratch::Scratch::new("self-edge").unwrap();
    let lock = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\n\
                version = 4\n\n[[package]]\nname = \"cfg\"\nversion = \"0.1.0\"\ndependencies = [\n \"cfg\",\n]\n";
    let edge = "[dev-dependencies]\ncfg = { path = \".\", features = [\"tt\"] }\n";
    let manifest =
        format!("[package]\nname = \"cfg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\ntt = []\n\n{edge}");
    for (path, text) in [
        ("ws/Cargo.toml", manifest.as_str()),
        ("ws/Cargo.lock", lock),
        ("ws/src/lib.rs", ""),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    let (code, _, stderr) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{stderr}");
    let exported = fs::read_to_string(dir.join("ws/Cargo.toml")).unwrap();
    let metadata = (cargo::consumer(&dir.join("ws"), &dir.join("home")))
        .args(["metadata", "--locked", "--offline", "--format-version", "1"])
        .output()
        .unwrap();
    assert_eq!(
        (
            exported.contains(edge),
            fs::read_to_string(dir.join("ws/Cargo.lock")).unwrap(),
            metadata.status.success()
        ),
        (true, lock.to_owned(), true),
        "{exported}{}",
        String::from_utf8_lossy(&metadata.stderr)
    );
}

/// Import keeps the library and binary settings of Miri. A library can also use a workspace member with its name.
/// The binary must build with the original library name. The desktop library must link the member's function.
/// Cargo metadata supplies the target names and kinds. Renaming or dropping a target changes those records.
#[test]
fn an_import_keeps_same_named_targets_and_their_member_dependency() {
    let dir = scratch::Scratch::new("target-names").unwrap();
    for (path, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"runtime\", \"desktop\"]\nresolver = \"2\"\n",
        ),
        (
            "runtime/Cargo.toml",
            "[package]\nname = \"denort\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\ndoctest = false\n[[bin]]\nname = \"denort\"\ntest = false\n",
        ),
        ("runtime/src/lib.rs", "pub fn answer() -> u8 { 42 }\n"),
        (
            "runtime/src/main.rs",
            "fn main() { println!(\"{}\", denort::answer()); }\n",
        ),
        (
            "desktop/Cargo.toml",
            "[package]\nname = \"denort_desktop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\nname = \"denort\"\ncrate-type = [\"cdylib\"]\n[dependencies]\ndenort = { path = \"../runtime\" }\n",
        ),
        (
            "desktop/src/lib.rs",
            "#[no_mangle] pub extern \"C\" fn answer() -> u8 { denort::answer() }\n",
        ),
    ] {
        let path = dir.join("ws").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fs::write(
        dir.join("ws/rust-toolchain.toml"),
        format!("[toolchain]\nchannel = {:?}\n", pinned::channel()),
    )
    .unwrap();
    let lock = cargo::consumer(&dir.join("ws"), &dir.join("home"))
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(lock.status.success(), "{}", String::from_utf8_lossy(&lock.stderr));
    let (code, _, stderr) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{stderr}");
    let metadata = cargo::consumer(&dir.join("ws"), &dir.join("home"))
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--format-version",
            "1",
            "--no-deps",
        ])
        .output()
        .unwrap();
    assert!(
        metadata.status.success(),
        "{}",
        String::from_utf8_lossy(&metadata.stderr)
    );
    let metadata = json::Json::parse(&String::from_utf8(metadata.stdout).unwrap());
    let runtime = metadata
        .get("packages")
        .items()
        .iter()
        .find(|p| p.get("name").text() == "denort")
        .unwrap();
    let targets: Vec<_> = runtime
        .get("targets")
        .items()
        .iter()
        .map(|t| {
            (
                t.get("name").text(),
                t.get("kind").items()[0].text(),
                t.get("test"),
                t.get("doctest"),
            )
        })
        .collect();
    use json::Json::Bool;
    assert_eq!(
        targets,
        [
            ("denort", "lib", &Bool(true), &Bool(false)),
            ("denort", "bin", &Bool(false), &Bool(false))
        ]
    );
    let (code, _, stderr) = native(&dir, &["build", "--workspace"]);
    assert_eq!(code, Some(0), "{stderr}");
}

/// Contract: a dependency with a version comes from its registry, also when a binary of the package has its name, as
/// in Cargo. Only a library, or the binary of an artifact entry, takes the name of a dependency (`Resolver::target`).
/// The fixture has the shape of rust 1.100.0 `src/tools/wasm-component-ld`: the member `wasm-component-ld-wrapper` has
/// the binary `wasm-component-ld` and depends on the registry package `wasm-component-ld`. Catches a binary that takes
/// the name of the dependency: the versioned entry then gets SR1007, and the import of rust fails. Oracle: the fixture
/// by hand. The binary expands the macro of cfg-if 1.0.4 from the fixture registry and prints `registry`.
#[test]
fn a_binary_with_the_name_of_its_registry_dependency_builds_with_that_dependency() {
    let dir = scratch::Scratch::new("bin-dependency-name").unwrap();
    let main = "cfg_if::cfg_if! {\n    if #[cfg(any())] {\n        const FROM: &str = \"none\";\n    } else {\n        \
                const FROM: &str = \"registry\";\n    }\n}\n\nfn main() {\n    println!(\"{FROM}\");\n}\n";
    for (path, text) in [
        (
            "ws/Cargo.toml",
            "[workspace]\nmembers = [\"wrapper\"]\nresolver = \"2\"\n".to_owned(),
        ),
        (
            "ws/Cargo.lock",
            "version = 4\n\n[[package]]\nname = \"cfg-if\"\nversion = \"1.0.4\"\n\
             source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
             checksum = \"9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801\"\n\n\
             [[package]]\nname = \"cfg-if-wrapper\"\nversion = \"0.1.0\"\ndependencies = [\n \"cfg-if\",\n]\n"
                .to_owned(),
        ),
        (
            "ws/rust-toolchain.toml",
            format!("[toolchain]\nchannel = {:?}\n", pinned::channel()),
        ),
        (
            "ws/wrapper/Cargo.toml",
            "[package]\nname = \"cfg-if-wrapper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"cfg-if\"\n\
             path = \"src/main.rs\"\n\n[dependencies]\ncfg-if = \"1.0.4\"\n"
                .to_owned(),
        ),
        ("ws/wrapper/src/main.rs", main.to_owned()),
        (
            "registry/config.json",
            r#"{"dl":"crates/{crate}-{version}.crate"}"#.to_owned(),
        ),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    cfg_if(&dir, ("registry/cf/g-/cfg-if", "registry/crates/cfg-if-1.0.4.crate"));
    let (code, _, stderr) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{stderr}");
    let (code, stdout, stderr) = native(&dir, &["run", "-p", "cfg-if-wrapper"]);
    assert_eq!((code, stdout.as_str()), (Some(0), "registry\n"), "{stderr}");
}

/// Keep the relative paths of the approved external packages and the Cargo manifests they inherit from.
fn export_checkout(dir: &Path) -> std::path::PathBuf {
    use subrosa::format::toml;
    let root = crate::support::scratch::root().canonicalize().unwrap();
    let bytes = fs::read(root.join("subrosa.toml")).unwrap();
    let manifest = toml::parse(&bytes).unwrap();
    let policy = manifest.table(manifest.root(), "policy").unwrap().unwrap();
    let supply = manifest.table(policy, "supply-chain").unwrap().unwrap();
    let mut packages = Vec::new();
    if let Some(paths) = manifest.array(supply, "external-paths").unwrap() {
        for node in manifest.items(paths) {
            let toml::Value::String(path) = &node.value else {
                panic!("external package path")
            };
            packages.push(root.join(path.as_ref()).canonicalize().unwrap());
        }
    }
    let base = root
        .ancestors()
        .find(|dir| packages.iter().all(|path| path.starts_with(dir)))
        .unwrap();
    let mirror = |path: &Path| dir.join("checkout").join(path.strip_prefix(base).unwrap());
    for path in packages {
        copy(&path, &mirror(&path));
        for parent in path.ancestors().skip(1).take_while(|&dir| dir != base) {
            let file = parent.join("Cargo.toml");
            if file.is_file() {
                fs::copy(&file, mirror(&file)).unwrap();
                break;
            }
        }
    }
    let repository = mirror(&root);
    copy(&root, &repository);
    repository
}

/// Reimport accepts the native fuzz manifest of this repository. Both domains need an index.
/// A failed resolve leaves the existing fuzz manifest in place and creates no other native manifest.
#[test]
fn the_export_of_this_repository_imports_again() {
    let dir = scratch::Scratch::new("self").unwrap();
    let store = dir.join("store");
    // The import runs in a copy of the checkout, so no write of an import can reach a file of the checkout.
    let repository = export_checkout(&dir);
    let fuzz = repository.join("fuzz/subrosa.toml");
    let existing = fs::read(&fuzz).unwrap();
    let members = ["", "observation", "registry", "tracer", "xtask"].map(|dir| repository.join(dir));
    let cargo = members.iter().map(|dir| dir.join("Cargo.toml"));
    for path in cargo.chain([repository.join("rust-toolchain.toml")]) {
        let text = fs::read_to_string(&path).unwrap();
        let (header, rest) = text.split_once('\n').unwrap();
        assert!(
            header.starts_with("# sr export writes this file"),
            "{}: {header}",
            path.display()
        );
        fs::write(&path, rest).unwrap();
    }
    let native = members.map(|dir| dir.join("subrosa.toml"));
    for file in &native {
        fs::remove_file(file).unwrap();
    }
    let mut command = Command::new(crate::support::executable());
    command
        .args(["--set", &format!("store={}", store.display())])
        .args(["--set", "index=", "--set", "dist=", "import"])
        .current_dir(&repository);
    host(&mut command);
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let errors: Vec<&str> = (stderr.lines())
        .filter_map(|line| line.strip_prefix("error[")?.split_once(']').map(|(code, _)| code))
        .collect();
    assert_eq!(
        (String::from_utf8_lossy(&output.stdout).as_ref(), errors),
        ("", vec!["SR6006"; 2]),
        "{stderr}"
    );
    assert_eq!(fs::read(fuzz).unwrap(), existing);
    for file in &native {
        assert!(!file.exists(), "{}", file.display());
    }
}

/// Each `trial` record of `stdout`, without the wall and CPU times of its phase, which vary.
fn trial_records(stdout: &str) -> Vec<String> {
    let times = |line: &str| {
        let (head, tail) = line.split_once(r#","wall":"#).unwrap();
        let tail = tail.trim_start_matches(|c: char| c.is_ascii_digit());
        let tail = tail.strip_prefix(r#","cpu":"#).unwrap();
        format!("{head}{}", tail.trim_start_matches(|c: char| c.is_ascii_digit()))
    };
    (stdout.lines())
        .filter(|line| line.starts_with(r#"{"type":"trial","#))
        .map(times)
        .collect()
}

/// The lines of each class in the report `stderr` for people that a file of the host outside `fixture` gives:
/// unsupported, at a boundary, and native facilities, by the table of classes of the import report.
fn classes(stderr: &str, fixture: &Path) -> [usize; 3] {
    let mut counts = [0; 3];
    for line in stderr.lines() {
        let Some((code, message)) = (line.strip_prefix("warning[")).and_then(|line| line.split_once("]: ")) else {
            continue;
        };
        let class = match code {
            "SR1020" | "SR3002" | "SR3003" => 0,
            "SR3006" | "SR3009" | "SR3010" | "SR3011" => 1,
            "SR3004" | "SR3008" => 2,
            _ => continue,
        };
        counts[class] += usize::from(inherited::foreign(message, fixture));
    }
    counts
}

/// The two last lines of an import for people. First the line that names `files`, the Cargo files that the import writes
/// the export over. Then the end of the summary, with the lines of each class that its report has: unsupported, at a
/// boundary, and native facilities.
fn ended([unsupported, boundary, facility]: [usize; 3], files: &str) -> (String, String) {
    let facilities = match facility {
        1 => "1 native facility".to_owned(),
        facility => format!("{facility} native facilities"),
    };
    (
        format!(
            "Import writes {files} from `subrosa.toml`. `sr ci` rejects changes to tracked exports. \
             Run `sr audit` to check the full lock, including `Cargo.lock` when present. \
             Add `supply-chain` to `[policy] required` to enforce the check before builds.\n"
        ),
        format!(" · {unsupported} unsupported, {boundary} at a boundary, {facilities}\n"),
    )
}

/// Installation before import registers every release asset at the checkout root and preserves a team's instructions.
/// Catches a missing reference, a duplicate registration, a lost line ending, or an overwrite of an edited skill.
#[test]
fn the_migration_skill_installs_before_import_and_preserves_edits() {
    let dir = scratch::Scratch::new("migration-skill").unwrap();
    crate::support::git::run(&dir, &["init", "-q"]);
    let member = dir.join("member");
    fs::create_dir(&member).unwrap();
    fs::write(dir.join("Cargo.toml"), "[workspace]\nmembers = ['member']\n").unwrap();
    let install = |args: &[&str]| {
        crate::support::sr(&member)
            .args(["--offline", "--format", "json", "skill", "install"])
            .args(args)
            .output()
            .unwrap()
    };
    let expected = tree(&crate::support::scratch::root().join("skills/subrosa-migrate"));
    let line =
        "For Cargo migrations to Subrosa, follow `subrosa-migrate/SKILL.md` in `.agents/skills/` or `.claude/skills/`.";
    for (args, base) in [(&[][..], ".agents"), (&["--agent", "claude-code"][..], ".claude")] {
        let names = if args.is_empty() {
            r#"["AGENTS.md"]"#
        } else {
            fs::write(dir.join("CLAUDE.md"), "Team rules\r\nLast rule").unwrap();
            r#"["AGENTS.md","CLAUDE.md"]"#
        };
        let path = format!("{base}/skills/subrosa-migrate");
        for status in ["installed", "unchanged"] {
            let output = install(args);
            assert_eq!(output.status.code(), Some(0), "{output:?}");
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!(
                    "{{\"type\":\"skill\",\"path\":\"{path}\",\"instructions\":{names},\"status\":\"{status}\"}}\n"
                )
            );
            assert_eq!(tree(&dir.join(&path)), expected);
            assert_eq!(fs::read_to_string(dir.join("AGENTS.md")).unwrap(), format!("{line}\n"));
            if !args.is_empty() {
                assert_eq!(
                    fs::read_to_string(dir.join("CLAUDE.md")).unwrap(),
                    format!("Team rules\r\nLast rule\r\n{line}\r\n")
                );
            }
        }
    }
    let path = dir.join(".agents/skills/subrosa-migrate/references/tools.md");
    fs::write(&path, "Team commands\n").unwrap();
    let refused = install(&[]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8(refused.stdout).unwrap().contains("SR0020"));
    assert_eq!(fs::read_to_string(path).unwrap(), "Team commands\n");
    assert!(!dir.join("subrosa.toml").exists());
}

/// Zed links both instruction names to one rules file. Registration must retain those links and append exactly once.
/// An instruction link outside the checkout must stop installation before either the external file or the bundle changes.
#[cfg(unix)]
#[test]
fn migration_skill_registration_preserves_instruction_links_and_the_checkout_boundary() {
    use std::os::unix::fs::symlink;

    let dir = scratch::Scratch::new("migration-instruction-links").unwrap();
    let ws = dir.join("project");
    fs::create_dir(&ws).unwrap();
    crate::support::git::run(&ws, &["init", "-q"]);
    fs::write(ws.join(".rules"), "# Team rules\n").unwrap();
    symlink(".rules", ws.join("AGENTS.md")).unwrap();
    symlink(".rules", ws.join("CLAUDE.md")).unwrap();
    let install = |extra: &[&str]| {
        crate::support::sr(&ws)
            .args(["--offline", "--format", "json", "skill", "install"])
            .args(extra)
            .output()
            .unwrap()
    };
    for status in ["installed", "unchanged"] {
        let output = install(&[]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(
            json::Json::parse(std::str::from_utf8(&output.stdout).unwrap())
                .get("status")
                .text(),
            status
        );
    }
    assert_eq!(
        fs::read_to_string(ws.join(".rules")).unwrap(),
        "# Team rules\nFor Cargo migrations to Subrosa, follow `subrosa-migrate/SKILL.md` in `.agents/skills/` or `.claude/skills/`.\n"
    );
    for name in ["AGENTS.md", "CLAUDE.md"] {
        assert_eq!(fs::read_link(ws.join(name)).unwrap(), Path::new(".rules"));
    }
    fs::write(dir.join("outside"), "Other project\n").unwrap();
    fs::remove_file(ws.join("CLAUDE.md")).unwrap();
    symlink("../outside", ws.join("CLAUDE.md")).unwrap();
    let refused = install(&["--agent", "claude-code"]);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(
        json::Json::parse(std::str::from_utf8(&refused.stdout).unwrap())
            .get("code")
            .text(),
        "SR0020"
    );
    assert_eq!(fs::read_to_string(dir.join("outside")).unwrap(), "Other project\n");
    assert!(!ws.join(".claude").exists());
}

/// Each entry below `dir`, by its path relative to `dir` with `/`, with the text of each file.
fn tree(dir: &Path) -> Vec<(String, Option<String>)> {
    let mut entries = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/");
            if path.is_dir() {
                entries.push((name, None));
                pending.push(path);
            } else {
                entries.push((name, Some(fs::read_to_string(&path).unwrap())));
            }
        }
    }
    entries.sort();
    entries
}

/// Contract: subrosa `$CARGO` answers `metadata`, with or without `--no-deps`,
/// `locate-project`, and `--version` from resolved-view facts. Matches pinned Cargo for imported workspaces:
/// packages, crate types, dependencies, edges, and paths. Omits `build_directory`. Each node lists its active features. An option that
/// changes no answer changes nothing. The Cargo of the toolchain takes each other command, also a question about a package
/// that is no member, with its output and its exit code. Catches dropped, renamed, or reordered Cargo fields, incorrect
/// package IDs, omitted path packages, and incorrect current packages. Catches a refused command, and an answer about the
/// project for a package that is no member. Also catches a refused `--features`, `-v`, or `--message-format json`, and a
/// dropped `default-run`, `publish` list, or library name of an edge. For path packages, catches absent `publish`
/// treated as private, incorrect dependency paths, and missing edges in views or locks, also the edge of a package to
/// itself. Catches unescaped package-ID
/// bytes, lost `staticlib`, and incorrect git references. Also catches incorrect merging of library-named tests or
/// second crate types. Catches incorrect nested-member paths, harnesses, `test`, `doctest`, and `doc` flags, editions,
/// or crate types in served manifests. Catches non-long-option arguments split at `=`. Also catches the name of a library with a `-`, which
/// Cargo gives with `_` and rejects in a served `[lib]` (wasmtime). Catches the native `dep/fast` on the optional
/// `dep` given to Cargo as written, where it turns `dep` on, in place of `dep?/fast`, and a publication key
/// or the `[package.metadata]` of a member that the answer drops or names apart from Cargo. Oracle: pinned
/// Cargo on the same workspace and the served manifest and report formats of the Cargo view. Answers use `+<query>`.
/// Catches an explicit `sr --version` that selects Cargo because it inherits the `CARGO` of a build.
#[test]
fn sr_answers_the_queries_of_cargo_as_cargo_does() {
    let dir = scratch::Scratch::new("cargo").unwrap();
    // The build script of `app` copies each Cargo file that subrosa serves it.
    let copies = format!(
        "fn main() {{\n    for (from, to) in [(\"Cargo.toml\", \"app/Cargo.toml\"), (\"mac/Cargo.toml\", \"app/mac/Cargo.toml\"), \
         (\"../util/Cargo.toml\", \"util/Cargo.toml\"), (\"../Cargo.toml\", \"Cargo.toml\"), (\"../Cargo.lock\", \"Cargo.lock\")] {{\n        \
         let to = std::path::Path::new({:?}).join(to);\n        \
         std::fs::create_dir_all(to.parent().unwrap()).unwrap();\n        \
         std::fs::write(to, std::fs::read(from).unwrap()).unwrap();\n    }}\n}}\n",
        dir.join("ws-served")
    );
    let pin = pinned::channel();
    let app = concat!(
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n",
        "default-run = \"tool\"\n\n",
        "[[bin]]\nname = \"tool\"\npath = \"src/main.rs\"\nrequired-features = [\"x\"]\ntest = false\ndoc = false\n\n",
        "[[bench]]\nname = \"bench\"\nharness = false\n\n",
        "[dependencies]\nutils = { path = \"../util\", package = \"app-util\", features = [\"fast\"] }\n",
        "mac = { path = \"mac\" }\ndep = { path = \"../../vendor/dep\", optional = true, default-features = false }\n\n",
        "[dev-dependencies]\nutils = { path = \"../util\", package = \"app-util\" }\n\n",
        "[target.'cfg(unix)'.build-dependencies]\nutils = { path = \"../util\", package = \"app-util\" }\n\n",
        "[features]\ndefault = [\"x\"]\nx = []\nextra = [\"dep:dep\"]\nquick = [\"dep?/fast\"]\n",
    );
    for (path, text) in [
        (
            "ws/Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"app/mac\", \"util\"]\nresolver = \"3\"\n",
        ),
        ("ws/rust-toolchain.toml", &format!("[toolchain]\nchannel = \"{pin}\"\n")),
        ("ws/app/Cargo.toml", app),
        ("ws/app/build.rs", &copies),
        ("ws/app/src/lib.rs", ""),
        ("ws/app/src/main.rs", "fn main() {}\n"),
        ("ws/app/examples/demo.rs", "fn main() {}\n"),
        ("ws/app/tests/app.rs", ""),
        ("ws/app/benches/bench.rs", "fn main() {}\n"),
        (
            "ws/app/mac/Cargo.toml",
            "[package]\nname = \"mac\"\nversion = \"0.0.1\"\nedition = \"2021\"\npublish = false\n\n\
             [lib]\nname = \"macros\"\nproc-macro = true\ndoctest = false\ndoc = false\n",
        ),
        ("ws/app/mac/src/lib.rs", ""),
        (
            "ws/util/Cargo.toml",
            concat!(
                "[package]\nname = \"app-util\"\nversion = \"0.2.0\"\nedition = \"2021\"\nlinks = \"foo\"\nlicense = \"MIT\"\n",
                "description = \"Helps.\"\nrepository = \"https://example.com/util\"\nrust-version = \"1.70\"\n",
                "publish = [\"crates-io\"]\nhomepage = \"https://util.test\"\ndocumentation = \"https://docs.rs/app-util\"\n",
                "keywords = [\"helper\", \"util\"]\ncategories = [\"development-tools\"]\nreadme = \"docs/README.md\"\n",
                "license-file = \"../LICENSE\"\n\n[package.metadata.docs.rs]\nall-features = true\n",
                "released = 1979-05-27T07:32:00Z\n\n[features]\nfast = []\n\n",
                "[dev-dependencies]\napp-util = { path = \".\", features = [\"fast\"] }\n",
            ),
        ),
        ("ws/util/build.rs", "fn main() {}\n"),
        ("ws/util/src/lib.rs", ""),
        (
            "vendor/dep/Cargo.toml",
            "[package]\nname = \"dep\"\nversion = \"1.2.3\"\nedition = \"2021\"\npublish = false\n\
             default-run = \"dep\"\n\n[lib]\ncrate-type = [\"lib\", \"cdylib\", \"staticlib\"]\n\n\
             [features]\nfast = []\n\n[dependencies]\nleaf = { path = \"../leaf copy\" }\n\n\
             [dev-dependencies]\npinned = { git = \"https://example.com/pinned\", rev = \"0123abc\" }\n\
             tagged = { git = \"https://example.com/tagged\", tag = \"v1\" }\n\
             tracked = { git = \"https://example.com/tracked\", branch = \"main\" }\n",
        ),
        ("vendor/dep/src/lib.rs", ""),
        ("vendor/dep/src/main.rs", "fn main() {}\n"),
        (
            "vendor/leaf copy/Cargo.toml",
            "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("vendor/leaf copy/src/lib.rs", ""),
    ] {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let ws = fs::canonicalize(dir.join("ws")).unwrap();
    let sr = crate::support::executable();
    let tagged = crate::support::as_cargo();
    let report = dir.join("op/0.cargo");
    let run = |program: &str, args: &[&str], cwd: &str| {
        let mut command = Command::new(program);
        if program == sr {
            for (key, value) in pinned::keys(pinned::channel(), pinned::sysroot()) {
                command.args(["--set", &format!("{key}={value}")]);
            }
        }
        command.args(args).current_dir(ws.join(cwd));
        host(&mut command);
        if program == tagged {
            command.env("SUBROSA_CARGO_REPORT", &report);
        } else if program != sr {
            // Ignore wrappers from the home of the host ([`cargo::selected`]).
            command.env("RUSTC_WRAPPER", "");
        }
        let output = command.output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{program} {args:?}: {}",
            text(output.stderr)
        );
        text(output.stdout)
    };
    let store = format!("store={}", dir.join("store").display());
    run(sr, &["--set", &store, "import"], "");
    let facts = run(
        sr,
        &["--set", &store, "query", "--view", "resolved", "--format", "json"],
        "",
    );
    fs::create_dir_all(dir.join("op")).unwrap();
    fs::write(dir.join("op/facts"), &facts).unwrap();
    for (args, cwd) in [
        (
            &[
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--features",
                "x",
                "--offline",
            ][..],
            "",
        ),
        (
            &["metadata", "--format-version=1", "--all-features", "-v", "--offline"],
            "app/mac",
        ),
        (&["metadata", "--format-version=1"], ""),
        (&["metadata", "--format-version=1", "--no-default-features"], ""),
        (&["metadata", "--format-version=1", "--features=quick"], ""),
        (&["metadata", "--format-version=1", "-Fdep/fast"], ""),
        (
            &[
                "metadata",
                "--format-version=1",
                "-F",
                "quick,extra",
                "--features",
                "quick",
            ],
            "",
        ),
        (
            &[
                "metadata",
                "--format-version=1",
                "--features=app/x",
                "--no-default-features",
            ],
            "util",
        ),
        (
            &["locate-project", "--color", "never", "--message-format", "json"],
            "app/src",
        ),
        (&["locate-project", "--workspace", "--message-format", "plain"], "util"),
    ] {
        let (sr, cargo) = (run(&tagged, args, cwd), without(&run(&cargo::path(), args, cwd)));
        let at = (sr.bytes().zip(cargo.bytes())).position(|(a, b)| a != b);
        let near = |text: &str| {
            text.get(at.unwrap_or(0).saturating_sub(100)..)
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(
            sr,
            cargo,
            "{args:?} differs at {at:?}:\nsr:    {:.300}\ncargo: {:.300}",
            near(&sr),
            near(&cargo)
        );
    }
    // A version query outside the project uses only the toolchain. An unreadable package record cannot change it.
    fs::write(dir.join("op/facts"), format!("{facts}unreadable package record\n")).unwrap();
    let version = run(&tagged, &["--version"], "..");
    let mut child = crate::support::sr(ws.parent().unwrap());
    let direct = child.arg("--version").output().unwrap();
    assert!(direct.status.success());
    child.env("CARGO", &tagged).env("SUBROSA_CARGO_REPORT", &report);
    assert_eq!(child.output().unwrap(), direct);
    fs::write(dir.join("op/facts"), facts).unwrap();
    let cargo = run(&cargo::path(), &["--version"], "");
    assert!(
        cargo.starts_with(&format!("{} (", version.trim_end())),
        "{version}{cargo}"
    );
    // The Cargo of the toolchain takes each other command: one that builds, an unknown one, and a question about a package
    // that is no member, by its manifest or by its directory, as the workspace `fuzz/` of cargo-fuzz.
    let fuzz = "[package]\nname = \"fuzz\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n";
    fs::create_dir_all(ws.join("fuzz/src")).unwrap();
    fs::write(ws.join("fuzz/Cargo.toml"), fuzz).unwrap();
    fs::write(ws.join("fuzz/src/lib.rs"), "").unwrap();
    for (args, cwd) in [
        (&["build", "--manifest-path", "two words/Cargo.toml"][..], ""),
        (&["metadata=1", "--format-version", "1"], ""),
        (
            &[
                "metadata",
                "--format-version=1",
                "--no-deps",
                "--manifest-path",
                "fuzz/Cargo.toml",
            ],
            "",
        ),
        (&["metadata", "--format-version=1", "--no-deps"], "fuzz/src"),
    ] {
        let [ours, theirs] = [&tagged, &cargo::path()].map(|program| {
            let mut command = Command::new(program);
            command.args(args).current_dir(ws.join(cwd));
            host(&mut command);
            let command = command.env("SUBROSA_CARGO_REPORT", &report).env("RUSTC_WRAPPER", "");
            let output = command.env("SUBROSA_TOOLCHAIN_CARGO", cargo::path()).output().unwrap();
            let [stdout, stderr] = [output.stdout, output.stderr].map(|bytes| String::from_utf8(bytes).unwrap());
            (output.status.code(), stdout, stderr)
        });
        assert_eq!(ours, theirs, "{args:?} in `{cwd}`");
    }
    // The report names each answered question, and no command that Cargo took.
    assert_eq!(
        fs::read_to_string(&report).unwrap(),
        "+cargo metadata --format-version 1 --no-deps in .\n\
         +cargo metadata --format-version 1 --all-features in app/mac\n\
         +cargo metadata --format-version 1 in .\n\
         +cargo metadata --format-version 1 --no-default-features in .\n\
         +cargo metadata --format-version 1 --features=quick in .\n\
         +cargo metadata --format-version 1 --features=dep/fast in .\n\
         +cargo metadata --format-version 1 --features=extra,quick in .\n\
         +cargo metadata --format-version 1 --no-default-features --features=app/x in util\n\
         +cargo locate-project --message-format json in app\n\
         +cargo locate-project --workspace --message-format plain\n\
         +cargo --version\n"
    );

    // Cargo lowers the files that subrosa serves to the same packages, and takes the lock that subrosa serves as it is.
    run(sr, &["--set", &store, "build"], "");
    copy(&ws, &dir.join("ws-served"));
    // The manifest that subrosa serves to `app`: each crate is one target, with no discovery. A target writes `edition`,
    // `crate-type`, `test`, `doctest`, `doc`, and `harness` only where the default of Cargo differs, and each path is the
    // shortest from `app`.
    assert_eq!(
        fs::read_to_string(dir.join("ws-served/app/Cargo.toml")).unwrap(),
        concat!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\ndefault-run = \"tool\"\n",
            "build = \"build.rs\"\npublish = false\n",
            "autolib = false\nautobins = false\nautoexamples = false\nautotests = false\nautobenches = false\n",
            "\n[lib]\nname = \"app\"\npath = \"src/lib.rs\"\ncrate-type = [\"lib\"]\nbench = false\n",
            "\n[[bin]]\nname = \"tool\"\npath = \"src/main.rs\"\nrequired-features = [\"x\"]\ntest = false\ndoc = false\nbench = false\n",
            "\n[[example]]\nname = \"demo\"\npath = \"examples/demo.rs\"\n",
            "\n[[test]]\nname = \"app\"\npath = \"tests/app.rs\"\n",
            "\n[[bench]]\nname = \"bench\"\npath = \"benches/bench.rs\"\nharness = false\n",
            "\n[features]\ndefault = [\"x\"]\nx = []\nextra = [\"dep:dep\"]\nquick = [\"dep?/fast\"]\n",
            "\n[dependencies]\ndep = { path = \"../../vendor/dep\", default-features = false, optional = true }\n",
            "mac = { path = \"mac\" }\n",
            "utils = { path = \"../util\", package = \"app-util\", features = [\"fast\"] }\n",
            "\n[dev-dependencies]\nutils = { path = \"../util\", package = \"app-util\" }\n",
            "\n[target.\"cfg(unix)\".build-dependencies]\n",
            "utils = { path = \"../util\", package = \"app-util\" }\n",
        )
    );
    for args in [
        &["metadata", "--format-version", "1", "--no-deps", "--offline"][..],
        &["metadata", "--format-version", "1", "--all-features", "--offline"],
    ] {
        // `--locked`: Cargo fails when the lock that subrosa served needs a change.
        let ours = run(&cargo::path(), &[args, &["--locked"]].concat(), "../ws-served");
        assert_eq!(
            ours.replace("ws-served", "ws"),
            run(&cargo::path(), args, ""),
            "{args:?}"
        );
    }
    // Cargo writes format 3 for `rust-version = "1.70"` of `util`. Each package reads the same in formats 3 and 4.
    let lock = |dir: &str| {
        let text = fs::read_to_string(ws.join(dir).join("Cargo.lock")).unwrap();
        text.split_once("\n[[package]]").unwrap().1.to_owned()
    };
    assert_eq!(lock("../ws-served"), lock(""));
}

/// The line of `CARGO_HOME` of the host, which [`host`] gives a check: the store of subrosa holds each download.
fn home() -> Option<&'static str> {
    std::env::var_os("CARGO_HOME").map(|_| "warning[SR3008]: the environment: `CARGO_HOME` is not imported as written")
}

/// Gives `command` only the variables of the host that a build reads, and the admission root of the test, with no
/// other variable. rustc on Windows finds the libraries of MSVC through the program directories.
fn host(command: &mut Command) {
    command.env_clear().envs([scratch::admission().unwrap()]);
    cargo::host(command);
    for name in ["RUSTUP_HOME", "CARGO_HOME"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
}

/// Copies each file of `from` that `to` lacks into `to`, but those of each `target` directory and of `.git`. So the Cargo
/// files that subrosa served replace those of `from`, and a copy of a checkout holds no output and no repository.
fn copy(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        if name == ".git" {
            continue;
        }
        if entry.file_type().unwrap().is_dir() && name != "target" {
            copy(&path, &to.join(name));
        } else if !to.join(&name).exists() && entry.file_type().unwrap().is_file() {
            fs::create_dir_all(to).unwrap();
            fs::copy(&path, to.join(name)).unwrap();
        }
    }
}

/// Cargo can configure a separate build directory. subrosa writes public output under the target directory.
fn without(cargo: &str) -> String {
    match cargo.split_once(",\"build_directory\":\"") {
        Some((head, tail)) => format!("{head},{}", tail.split_once("\",").map_or(tail, |(_, rest)| rest)),
        None => cargo.to_owned(),
    }
}

/// Build a trial command with the pinned compiler and an isolated rustup home.
fn trial_command(scratch: &Path, ws: &Path, index: Option<&Path>, args: &[&str]) -> Command {
    let mut command = Command::new(crate::support::executable());
    let index = index.unwrap_or_else(|| Path::new(""));
    command
        .args([
            "--set",
            &format!("index={}", index.display()),
            "--set",
            "dist=",
            "--set",
            &format!("store={}", scratch.join("store").display()),
            "--set",
            &format!("toolchains.stable={}", pinned::sysroot()),
        ])
        .args(args)
        .current_dir(ws);
    host(&mut command);
    command.env("RUSTUP_HOME", scratch.join("rustup"));
    command
}

/// Runs `sr <args>` in `<dir>/ws` with the store `<dir>/store`, the index `<dir>/registry`, the pinned toolchain, and
/// the variables of the host.
fn native(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    native_in(dir, "ws", args)
}

/// [`native`] in the directory `<dir>/<at>`.
fn native_in(dir: &Path, at: &str, args: &[&str]) -> (Option<i32>, String, String) {
    let mut command = Command::new(crate::support::executable());
    for (key, at) in [("store", "store"), ("index", "registry")] {
        command.args(["--set", &format!("{key}={}", dir.join(at).display())]);
    }
    for (key, value) in pinned::keys(pinned::channel(), pinned::sysroot()) {
        command.args(["--set", &format!("{key}={value}")]);
    }
    command.args(args).current_dir(dir.join(at));
    host(&mut command);
    let output = command.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (output.status.code(), text(output.stdout), text(output.stderr))
}

/// Trial, import, and export protect Cargo source patches. A refused migration must preserve each original file.
/// The Cargo fixture supplies the original manifest and lock text. A refusal must keep those exact bytes.
#[test]
fn a_source_patch_survives_refused_migration_and_export() {
    let scratch = scratch::Scratch::new("patch-url").unwrap();
    let root = scratch.join("ws");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), "").unwrap();
    let cargo = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[patch.'file:///upstream']\nleaf = { path = \"../patched\" }\n";
    fs::write(root.join("Cargo.toml"), cargo).unwrap();
    let lock = "version = 4\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n";
    fs::write(root.join("Cargo.lock"), lock).unwrap();
    for args in [&["build"][..], &["import", "--check"], &["import"], &["export"]] {
        if args == ["export"] {
            fs::write(
                root.join("subrosa.toml"),
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
            )
            .unwrap();
            let (code, _, error) = native(&scratch, &["lock"]);
            assert_eq!(code, Some(0), "{error}");
        }
        let (code, out, err) = native(&scratch, args);
        assert_eq!(code, Some(1), "{args:?}: {out}{err}");
        assert!(format!("{out}{err}").contains("SR3003"), "{out}{err}");
        assert_eq!(fs::read_to_string(root.join("Cargo.toml")).unwrap(), cargo);
        assert_eq!(fs::read_to_string(root.join("Cargo.lock")).unwrap(), lock);
        assert_eq!(root.join("subrosa.toml").exists(), args == ["export"]);
    }
}

/// A plain build honors the project's built-in target before and after import. An explicit target overrides it.
/// The fixture contains a compile-time platform assertion. Ignoring either the configured or explicit target
/// fails a build.
#[test]
fn plain_build_uses_the_configured_target() {
    let scratch = scratch::Scratch::new("default-target").unwrap();
    let root = scratch.join("ws");
    fs::create_dir_all(root.join(".cargo")).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"target-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        root.join("rust-toolchain.toml"),
        format!("[toolchain]\nchannel = {:?}\n", pinned::channel()),
    )
    .unwrap();
    let target = "wasm32-unknown-unknown";
    let linked = scratch.join("linked");
    support::linked(&linked, pinned::sysroot(), &[target]);
    let key = format!("toolchains.{}={}", pinned::channel(), linked.display());
    let native = |args: &[&str]| native(&scratch, &[&["--set", &key][..], args].concat());
    fs::write(
        root.join(".cargo/config.toml"),
        format!("[build]\ntarget = {target:?}\n"),
    )
    .unwrap();
    // The nightly of the test can compile this empty library without downloading a target standard library.
    fs::write(
        root.join("src/lib.rs"),
        "#![feature(no_core)]\n#![no_core]\n#[cfg(not(target_arch = \"wasm32\"))] use wrong_target;\n",
    )
    .unwrap();
    for args in [&["build"][..], &["import"], &["build"]] {
        if args == ["import"] {
            fs::write(
                root.join(".cargo/config.toml"),
                format!("[build]\ntarget = [{target:?}]\n"),
            )
            .unwrap();
        }
        let (code, out, err) = native(args);
        assert_eq!(code, Some(0), "{args:?}: {out}{err}");
    }
    let manifest = root.join("subrosa.toml");
    let native_text = fs::read_to_string(&manifest).unwrap();
    let setting = format!("default-target = {target:?}");
    assert!(native_text.lines().any(|line| line == setting), "{native_text}");
    fs::write(
        manifest,
        native_text.replace(&setting, "default-target = \"aarch64-unknown-none\""),
    )
    .unwrap();
    let (code, out, err) = native(&["build", "--target", target]);
    assert_eq!(code, Some(0), "{out}{err}");
}

/// Plain commands at the root select the imported editor and its dependency, and a command in a member directory selects
/// that member. Workspace CI must still find an unrelated compiler error. Catches lost defaults, package names mistaken
/// for directories, a command that ignores its directory, and CI that tests only the default product.
#[test]
fn imported_default_members_select_daily_commands_and_workspace_ci_checks_every_member() {
    let dir = scratch::Scratch::new("default-members").unwrap();
    let ws = dir.join("ws");
    for (file, text) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"products/*\", \"shared\", \"tools/broken\"]\ndefault-members = [\"products/desk*\"]\nresolver = \"3\"\n",
        ),
        (
            "products/desktop-notes.txt",
            "A regular file also matches the default member glob.",
        ),
        (
            "products/desktop/Cargo.toml",
            "[package]\nname = \"editor\"\nversion = \"1.0.0\"\nedition = \"2024\"\n[dependencies]\nshared = { path = \"../../shared\" }\n",
        ),
        (
            "products/desktop/src/lib.rs",
            "pub fn answer() -> u8 { shared::answer() }\n#[test]\nfn works() { assert_eq!(answer(), 42); }\n",
        ),
        (
            "shared/Cargo.toml",
            "[package]\nname = \"shared\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
        ),
        ("shared/src/lib.rs", "pub fn answer() -> u8 { 42 }\n"),
        (
            "tools/broken/Cargo.toml",
            "[package]\nname = \"other-tool\"\nversion = \"1.0.0\"\nedition = \"2024\"\n",
        ),
        (
            "tools/broken/src/lib.rs",
            "compile_error!(\"the unrelated tool was selected\");\n",
        ),
    ] {
        let path = ws.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fs::write(
        ws.join("rust-toolchain.toml"),
        format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel()),
    )
    .unwrap();
    let (code, _, errors) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{errors}");
    let manifest = fs::read_to_string(ws.join("subrosa.toml")).unwrap();
    assert!(
        manifest.lines().any(|line| line == "default-members = [\"editor\"]"),
        "{manifest}"
    );
    fs::write(
        ws.join("subrosa.toml"),
        manifest.replace("[policy]\n", "[policy]\nrequired = [\"check\"]\n"),
    )
    .unwrap();
    for args in [&["build"][..], &["check"], &["test"], &["doc"], &["export"]] {
        let (code, _, errors) = native(&dir, args);
        assert_eq!(code, Some(0), "{args:?} {errors}");
    }
    let exported = fs::read_to_string(ws.join("Cargo.toml")).unwrap();
    assert!(
        exported
            .lines()
            .any(|line| line == "default-members = [\"products/desktop\"]"),
        "{exported}"
    );
    git::run(&ws, &["init", "-q"]);
    git::run(
        &ws,
        &["add", "subrosa.toml", "subrosa.lock", "products", "shared", "tools"],
    );
    git::run(&ws, &["commit", "-qm", "import workspace"]);
    git::run(&ws, &["worktree", "add", "--quiet", "--detach", "../second", "HEAD"]);
    let (code, _, errors) = native_in(&dir, "second", &["test"]);
    assert_eq!(code, Some(0), "{errors}");
    for args in [&["build", "--workspace"][..], &["test", "-p", "other-tool"], &["ci"]] {
        let (code, _, errors) = native(&dir, args);
        assert_eq!(code, Some(1), "{args:?} {errors}");
        assert!(errors.contains("the unrelated tool was selected"), "{args:?} {errors}");
    }
    let (code, _, errors) = native_in(&dir, "ws/tools/broken/src", &["check"]);
    assert_eq!(code, Some(1), "{errors}");
    assert!(errors.contains("the unrelated tool was selected"), "{errors}");
    let default = "default-members = [\"editor\"]";
    for (selection, reason) in [
        ("[\"other-tool\"]", "the unrelated tool was selected"),
        ("[]", "the workspace selects no default package"),
        ("[\"renamed\"]", "no workspace member is named `renamed`"),
    ] {
        fs::write(
            ws.join("subrosa.toml"),
            manifest.replace(default, &format!("default-members = {selection}")),
        )
        .unwrap();
        let (code, _, errors) = native(&dir, &["build"]);
        assert_eq!(code, Some(1), "{selection} {errors}");
        assert!(errors.contains(reason), "{selection} {errors}");
    }
}

/// Writes the native workspace of the export in `<dir>/ws`, then runs `sr fetch`: a root
/// package, the members `app` and `util`, cfg-if 1.0.4 of the fixture registry `<dir>/registry`, a
/// `[cfg]`, a lint of a member, a `[profile.dev.deps]`, a `ui` crate, and the `!` entry `!fixtures`, below which the
/// Cargo package `fixtures/probe` is no member. The local registry `<dir>/local` of Cargo holds the same archive.
fn exported_workspace(dir: &Path) {
    let pin = pinned::channel();
    let fixture = [
        (
            "ws/subrosa.toml",
            format!(
                "[package]\nname = \"root\"\n\n[workspace]\nmembers = [\"app\", \"util\", \"!fixtures\"]\n\
                 edition = \"2021\"\n\n[lints]\nunsafe_code = \"deny\"\n\n[profile.dev.deps]\nopt-level = 2\n\
                 overflow-checks = false\n\n[toolchain]\nchannel = \"{pin}\"\n"
            ),
        ),
        ("ws/src/main.rs", "fn main() {}\n".to_owned()),
        (
            "ws/app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\ncfg-if = \"1\"\nutil = true\n\n[cfg]\napp_trace = []\n\n[lints]\n\
             dead_code = \"allow\"\n"
                .to_owned(),
        ),
        ("ws/app/src/main.rs", "fn main() {}\n".to_owned()),
        (
            "ws/util/subrosa.toml",
            "[package]\nname = \"util\"\nversion = \"0.2.0\"\n\n[crates.util-ui]\nkind = \"ui\"\nfail = [\"ui/*.rs\"]\n"
                .to_owned(),
        ),
        ("ws/util/src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n".to_owned()),
        (
            "ws/util/ui/wrong.rs",
            "fn main() {\n    let _: u8 = \"one\";\n}\n".to_owned(),
        ),
        (
            "ws/fixtures/probe/Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".to_owned(),
        ),
        ("ws/fixtures/probe/src/lib.rs", String::new()),
        (
            "registry/config.json",
            r#"{"dl":"crates/{crate}-{version}.crate"}"#.to_owned(),
        ),
    ];
    write_files(dir, &fixture);
    // The index of subrosa and the local registry of Cargo hold the same archive.
    cfg_if(dir, ("registry/cf/g-/cfg-if", "registry/crates/cfg-if-1.0.4.crate"));
    cfg_if(dir, ("local/index/cf/g-/cfg-if", "local/cfg-if-1.0.4.crate"));
    let (code, _, stderr) = native(dir, &["fetch"]);
    assert_eq!(code, Some(0), "{stderr}");
}

/// Writes cfg-if 1.0.4 below `dir`: its index line of crates.io at `index`, and its archive
/// (`tests/fixtures/gzip/cfg-if-1.0.4.crate`) at `archive`.
fn cfg_if(dir: &Path, (index, archive): (&str, &str)) {
    let line = concat!(
        r#"{"name":"cfg-if","vers":"1.0.4","deps":[{"name":"core","req":"^1.0.0","features":[],"optional":true,"#,
        r#""default_features":true,"target":null,"kind":"normal","package":"rustc-std-workspace-core"}],"#,
        r#""cksum":"9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801","#,
        r#""features":{"rustc-dep-of-std":["core"]},"yanked":false,"rust_version":"1.32","pubtime":"2025-10-15T08:12:46Z"}"#,
        "\n"
    );
    let bytes = fs::read(crate::support::scratch::root().join("tests/fixtures/gzip/cfg-if-1.0.4.crate")).unwrap();
    write_files(dir, &[(index, line.as_bytes()), (archive, &bytes[..])]);
}

/// Windows import and fetch release their store before exit. A pending flush used to prevent an immediate rename.
/// The registry contains the published cfg-if archive. Each command must leave no operation and permit the rename.
#[cfg(windows)]
#[test]
fn windows_import_and_fetch_release_the_store_before_exit() {
    let scratch = scratch::Scratch::new("store-release").unwrap();
    let toolchain = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
    write_files(
        &scratch,
        &[
            (
                "ws/Cargo.toml",
                "[package]\nname='probe'\nversion='0.1.0'\nedition='2021'\n[dependencies]\ncfg-if='1'\n",
            ),
            ("ws/rust-toolchain.toml", toolchain.as_str()),
            ("ws/src/lib.rs", ""),
            ("registry/config.json", r#"{"dl":"crates/{crate}-{version}.crate"}"#),
        ],
    );
    cfg_if(
        &scratch,
        ("registry/cf/g-/cfg-if", "registry/crates/cfg-if-1.0.4.crate"),
    );
    let store = scratch.join("store");
    let moved = scratch.join("moved");
    for args in [&["import"][..], &["fetch", "--locked"][..]] {
        let (code, _, stderr) = native(&scratch, args);
        assert_eq!(code, Some(0), "{args:?}: {stderr}");
        fs::rename(&store, &moved).unwrap();
        // Import can resolve the index without starting a store operation or creating its directory.
        let staging = moved.join("tmp");
        if staging.try_exists().unwrap() {
            let marks: Vec<_> = fs::read_dir(staging)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert!(marks.is_empty(), "{args:?}: {marks:?}");
        }
        fs::rename(&moved, &store).unwrap();
    }
    assert!(
        store
            .join("src-v1")
            .read_dir()
            .unwrap()
            .any(|entry| entry.unwrap().path().join("src/lib.rs").is_file())
    );
}

/// Contract (and Items with no Cargo form): `sr export` writes the Cargo files of a
/// native workspace, which the pinned Cargo takes as they are. The root package and each member `Cargo.toml` is the
/// served form with `version = "0.0.0"` for a package with no version, its effective lints, and no case of a `ui`
/// crate. The root holds `[workspace]` with each `!` entry of `members` in `exclude`, its lints, and the effective
/// settings of each profile, with each key of the tables that Cargo merges into a profile. `Cargo.lock` holds the lines
/// that Cargo writes, with the source and the checksum of a registry package. `rust-toolchain.toml` holds the channel.
/// Each native item with no Cargo form gives its line, and a built-in default gives none. The line of a dependency
/// gives the place of its entry. A second run writes nothing, also when each file has CRLF endings, and its JSON gives
/// each file as `unchanged`. Catches a lock that Cargo writes again (the header of subrosa), a registry package that
/// Cargo refuses, a manifest that Cargo refuses, a package below a `!` entry that Cargo takes into the workspace, a
/// compile-fail case as a test of Cargo, a false or a lost line, a line with no place, a key of `dev` that reaches
/// `test` in Cargo, a write of a file whose lines hold, and a comparison of bytes. Oracle: each file and each line,
/// written by hand from the export rules, the index line of cfg-if 1.0.4 on crates.io, and the pinned Cargo with a
/// local registry that holds the archive: `cargo metadata --locked --offline` exits 0. `cargo metadata --offline` keeps
/// the bytes of `Cargo.lock`, and it exits 0 in the package below the `!` entry. The flags of cfg-if in `cargo build -v
/// --profile test` follow the precedence of the Cargo book.
#[test]
fn an_export_gives_cargo_the_workspace_and_its_lock() {
    let dir = scratch::Scratch::new("export").unwrap();
    let pin = pinned::channel();
    exported_workspace(&dir);
    let (code, stdout, stderr) = native(&dir, &["export"]);
    let line = |code: &str, message: &str, note: &str| format!("warning[{code}]: {message}\n  = note: {note}\n");
    let host = |profile: &str, key: &str| {
        line(
            "SR3004",
            &format!("`subrosa.toml`: Cargo reads `{key}` of `[profile.{profile}.host]` with another meaning"),
            "Cargo gives a host unit of a dependency the settings of `package.\"*\"` before those of `build-override`.",
        )
    };
    let lines = [
        line(
            "SR3004",
            "`subrosa.toml`: Cargo reads the features of each dependency with another meaning",
            "Cargo unifies the features of a dependency over the packages that one command selects. subrosa unifies them \
             over each member of the domain.",
        ),
        host("dev", "opt-level"),
        host("dev", "overflow-checks"),
        line(
            "SR3012",
            "`util/subrosa.toml`: the export leaves out the `ui` crate `util-ui`",
            "Cargo runs none of its cases. `sr test` runs each one.",
        ),
    ];
    let wrote = "Wrote `Cargo.lock`\nWrote `Cargo.toml`\nWrote `app/Cargo.toml`\nWrote `rust-toolchain.toml`\n\
                 Wrote `util/Cargo.toml`\nFinished export · 5 files, 5 written\n";
    assert_eq!(
        (code, stdout.as_str(), stderr.as_str()),
        (Some(0), "", &*(lines.concat() + wrote))
    );
    let header = "# sr export writes this file from subrosa.toml. Edit subrosa.toml, then run sr export.\n";
    let package = |name: &str, version: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\nbuild = false\npublish = false\n\
             autolib = false\nautobins = false\nautoexamples = false\nautotests = false\nautobenches = false\n"
        )
    };
    let class = |opt: &str, debug: &str, checks: bool| {
        format!(
            "opt-level = {opt}\ndebug = {debug}\nlto = false\nstrip = false\noverflow-checks = {checks}\n\
             debug-assertions = {checks}\n"
        )
    };
    let profiles = [
        format!("\n[profile.dev]\n{}", class("0", "true", true)),
        "\n[profile.dev.package.\"*\"]\nopt-level = 2\ndebug = \"line-tables-only\"\noverflow-checks = false\n"
            .to_owned(),
        format!("\n[profile.release]\n{}", class("3", "false", false)),
        concat!(
            "\n[profile.dist]\ninherits = \"release\"\nopt-level = 3\ndebug = false\nlto = \"fat\"\ncodegen-units = 1\n",
            "strip = true\noverflow-checks = false\ndebug-assertions = false\n",
            "\n[profile.dist.build-override]\nstrip = false\n"
        )
        .to_owned(),
        format!("\n[profile.test]\n{}", class("0", "true", true)),
        // Cargo merges the tables of `dev` into `test`, so `test` writes each key that they write.
        "\n[profile.test.package.\"*\"]\nopt-level = 1\ndebug = \"line-tables-only\"\noverflow-checks = true\n"
            .to_owned(),
        format!("\n[profile.bench]\n{}", class("3", "false", false)),
        format!(
            "\n[profile.profiling]\ninherits = \"release\"\n{}",
            class("3", "\"line-tables-only\"", false)
        ),
    ];
    let expected = [
        (
            "Cargo.lock",
            concat!(
                "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\n",
                "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.0.0\"\ndependencies = [\n \"cfg-if\",\n",
                " \"util\",\n]\n\n[[package]]\nname = \"cfg-if\"\nversion = \"1.0.4\"\n",
                "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
                "checksum = \"9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801\"\n\n",
                "[[package]]\nname = \"root\"\nversion = \"0.0.0\"\n\n[[package]]\nname = \"util\"\nversion = \"0.2.0\"\n"
            )
            .to_owned(),
        ),
        (
            "Cargo.toml",
            format!(
                "{header}{}\n[[bin]]\nname = \"root\"\npath = \"src/main.rs\"\nbench = false\n\n[lints]\nworkspace = true\n\n\
                 [workspace]\nmembers = [\"app\", \"util\"]\ndefault-members = [\"app\", \"util\", \".\"]\nexclude = [\"fixtures\"]\nresolver = \"3\"\n\n\
                 [workspace.lints.rust]\n\
                 unsafe_code = \"deny\"\n{}",
                package("root", "0.0.0"),
                profiles.concat()
            ),
        ),
        (
            "app/Cargo.toml",
            format!(
                "{header}{}\n[[bin]]\nname = \"app\"\npath = \"src/main.rs\"\nbench = false\n\n[dependencies]\n\
                 cfg-if = {{ version = \"^1\" }}\nutil = {{ version = \"0.2.0\", path = \"../util\" }}\n\n[lints.rust]\n\
                 unsafe_code = \"deny\"\ndead_code = \"allow\"\n\
                 unexpected_cfgs = {{ level = \"warn\", check-cfg = [\"cfg(app_trace)\"] }}\n",
                package("app", "0.0.0")
            ),
        ),
        (
            "rust-toolchain.toml",
            format!("{header}[toolchain]\nchannel = \"{pin}\"\n"),
        ),
        (
            "util/Cargo.toml",
            format!(
                "{header}{}\n[lib]\nname = \"util\"\npath = \"src/lib.rs\"\ncrate-type = [\"lib\"]\nbench = false\n\n[lints]\n\
                 workspace = true\n",
                package("util", "0.2.0")
            ),
        ),
    ];
    let root = dir.join("ws");
    for (path, text) in &expected {
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), *text, "{path}");
    }
    let home = dir.join("cargo-home");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.toml"),
        format!(
            "[source.crates-io]\nreplace-with = \"local\"\n\n[source.local]\nlocal-registry = '{}'\n",
            dir.join("local").display()
        ),
    )
    .unwrap();
    let metadata = |at: &Path, locked: bool| {
        let mut cargo = cargo::consumer(at, &home);
        cargo.args(["metadata", "--format-version", "1", "--offline"]);
        if locked {
            cargo.arg("--locked");
        }
        let output = cargo.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    metadata(&root, true);
    metadata(&root, false);
    // Cargo takes the package below the `exclude` entry as a root of its own, and the root as no workspace of it.
    metadata(&root.join("fixtures/probe"), false);
    assert_eq!(fs::read_to_string(root.join("Cargo.lock")).unwrap(), expected[0].1);
    // By the precedence of the Cargo book, a dependency in `test` takes `[profile.test.package."*"]` over the tables of
    // `dev` that Cargo merges into `test`: opt-level 1, line tables, and the overflow checks of `test`.
    let mut cargo = cargo::consumer(&root, &home);
    let built = (cargo.args([
        "build",
        "-v",
        "--offline",
        "--locked",
        "--profile",
        "test",
        "-p",
        "cfg-if",
    ]))
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&built.stderr);
    let compile = stderr
        .lines()
        .find(|line| line.contains("--crate-name cfg_if"))
        .unwrap_or_default();
    assert_eq!(
        (
            built.status.success(),
            compile.contains(" -C opt-level=1 "),
            compile.contains(" -C debuginfo=line-tables-only "),
            compile.contains("overflow-checks=off")
        ),
        (true, true, true, false),
        "{stderr}"
    );
    // Each file of the export with CRLF endings holds its lines, so a second export writes nothing.
    for (path, text) in &expected {
        fs::write(root.join(path), text.replace('\n', "\r\n")).unwrap();
    }
    let (code, _, stderr) = native(&dir, &["export"]);
    assert_eq!(
        (code, stderr),
        (Some(0), lines.concat() + "Finished export · 5 files, 0 written\n")
    );
    let (code, stdout, stderr) = native(&dir, &["export", "--format", "json"]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{stdout}");
    let records: Vec<json::Json> = stdout.lines().map(json::Json::parse).collect();
    let said: Vec<(&str, &str)> = (records.iter())
        .filter(|record| record.get("type").text() == "diagnostic")
        .map(|record| (record.get("code").text(), record.get("message").text()))
        .collect();
    let told: Vec<(&str, &str)> = (lines.iter())
        .map(|line| {
            let (code, message) = line.trim_start_matches("warning[").split_once("]: ").unwrap();
            (code, message.split_once('\n').unwrap().0)
        })
        .collect();
    assert_eq!(said, told, "{stdout}");
    let exported: Vec<String> = (stdout.lines())
        .filter(|line| line.starts_with(r#"{"type":"export","#))
        .map(str::to_owned)
        .collect();
    let unchanged: Vec<String> = (expected.iter())
        .map(|(path, _)| format!(r#"{{"type":"export","file":"{path}","status":"unchanged"}}"#))
        .collect();
    assert_eq!(
        (said.len() + exported.len(), exported),
        (records.len(), unchanged),
        "{stdout}"
    );
    // The line of an optional second name of a package gives the place of its entry, line 7 of the manifest.
    let app = dir.join("ws/app/subrosa.toml");
    let manifest = fs::read_to_string(&app).unwrap();
    let second = "util = true\ntool = { member = \"util\", optional = true }\n";
    let manifest = manifest.replacen("util = true\n", second, 1) + "\n[features]\nextra = [\"dep:tool\"]\n";
    fs::write(&app, manifest).unwrap();
    let (code, _, stderr) = native(&dir, &["export"]);
    let named = "warning[SR3004]: `app/subrosa.toml`: Cargo reads the dependency `tool` with another meaning\n \
                 --> app/subrosa.toml:7:8\n";
    assert_eq!((code, stderr.contains(named)), (Some(0), true), "{stderr}");
}

/// Contract: the export writes each member by its directory. A pattern whose `*` takes a member
/// with a `!` entry below it is the exception: the export writes it as the manifest spells it. Cargo never excludes a
/// path below a string of `members` that names a directory, so only a glob lets `exclude` work. Then `exclude` names
/// each `!` entry. It also names each directory that the glob takes in Cargo and that holds no member: a hidden one,
/// and one with no package. A project with no such `!` entry names no other directory, so a new one changes no file.
/// The export leaves out a fuzz crate, its dependency of its own, and the record of that dependency in `Cargo.lock`.
/// Catches a member by its directory above a `!` entry, which Cargo in the fixture refuses. Also catches a directory
/// that the glob takes and the export does not exclude: each command of Cargo fails on it. Also catches a lock that
/// Cargo writes again. Oracle: the `[workspace]` of each root `Cargo.toml`, by hand, and the pinned Cargo. `cargo metadata --locked
/// --offline` runs at the root, and `cargo metadata --offline` in the fixture package.
#[test]
fn an_export_writes_a_glob_where_a_bang_entry_needs_one() {
    let dir = scratch::Scratch::new("export-members").unwrap();
    let pin = pinned::channel();
    let root = |members: &str| format!("[workspace]\nmembers = [{members}]\n\n[toolchain]\nchannel = \"{pin}\"\n");
    let files = [
        ("ws/subrosa.toml", root("\"crates/*\", \"!crates/a/tests/fixture\"")),
        (
            "ws/crates/a/subrosa.toml",
            "[package]\nname = \"a\"\n\n[crates.parse]\nkind = \"fuzz\"\npath = \"fuzz/parse.rs\"\n\
             deps = { only = { path = \"../../only\" } }\n"
                .to_owned(),
        ),
        ("ws/crates/a/src/lib.rs", String::new()),
        ("ws/crates/a/fuzz/parse.rs", "fn main() {}\n".to_owned()),
        (
            "ws/crates/a/tests/fixture/Cargo.toml",
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".to_owned(),
        ),
        ("ws/crates/a/tests/fixture/src/lib.rs", String::new()),
        ("ws/crates/b/subrosa.toml", "[package]\nname = \"b\"\n".to_owned()),
        ("ws/crates/b/src/lib.rs", String::new()),
        ("ws/crates/docs/README.md", String::new()),
        ("ws/crates/.cache/entry", String::new()),
        (
            "ws/only/Cargo.toml",
            "[package]\nname = \"only\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".to_owned(),
        ),
        ("ws/only/src/lib.rs", String::new()),
        ("plain/subrosa.toml", root("\"crates/*\"")),
        ("plain/crates/a/subrosa.toml", "[package]\nname = \"a\"\n".to_owned()),
        ("plain/crates/a/src/lib.rs", String::new()),
        ("plain/crates/docs/README.md", String::new()),
    ];
    write_files(&dir, &files);
    let workspace = |at: &str| {
        let (code, _, stderr) = native_in(&dir, at, &["export"]);
        assert_eq!(code, Some(0), "{stderr}");
        let text = fs::read_to_string(dir.join(at).join("Cargo.toml")).unwrap();
        let (_, table) = text.split_once("[workspace]\n").unwrap();
        table.split("\n\n").next().unwrap().to_owned()
    };
    assert_eq!(
        workspace("ws"),
        "members = [\"crates/*\"]\nexclude = [\"crates/a/tests/fixture\", \"crates/.cache\", \"crates/docs\"]\n\
         resolver = \"3\""
    );
    let a = fs::read_to_string(dir.join("ws/crates/a/Cargo.toml")).unwrap();
    assert!(!a.contains("parse") && !a.contains("only"), "{a}");
    let home = dir.join("cargo-home");
    fs::create_dir_all(&home).unwrap();
    let metadata = |at: &str, locked: bool| {
        let mut cargo = cargo::consumer(&dir.join(at), &home);
        cargo.args(["metadata", "--format-version", "1", "--offline"]);
        if locked {
            cargo.arg("--locked");
        }
        let output = cargo.output().unwrap();
        assert!(
            output.status.success(),
            "{at}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    metadata("ws", true);
    metadata("ws/crates/a/tests/fixture", false);
    assert_eq!(workspace("plain"), "members = [\"crates/a\"]\nresolver = \"3\"");
    fs::create_dir_all(dir.join("plain/crates/later")).unwrap();
    let (code, _, stderr) = native_in(&dir, "plain", &["export"]);
    assert_eq!((code, stderr.ends_with(" 0 written\n")), (Some(0), true), "{stderr}");
}

/// Contract: the export takes the locked release, that of the build toolchain of
/// `subrosa.lock`, and reads no installed toolchain. So with a lock that records a toolchain, `sr export` and `sr
/// export --check` with no toolchain to find write and compare the files that they write and compare with one. A locked
/// release below 1.83 gives resolver 2 and the lock format 3. A lock with no record of a toolchain gives the release
/// that the root channel names. Catches an export that installs or finds the toolchain, which fails with no dist and no
/// machine key of a local toolchain, a file whose text depends on the toolchain that the machine holds, and an export
/// that does not read the lock record or the channel: it then gives resolver 3 and the format 4 of a new Cargo. Oracle:
/// the export rules, the record of `stable` 1.99.1 of the fixture dist, with its release set to
/// 1.82.0 by hand, and the release notes of Cargo 1.83 (lock format 4) and 1.84 (resolver 3).
#[test]
fn an_export_takes_the_locked_release_and_reads_no_installed_toolchain() {
    let dir = scratch::Scratch::new("export-release").unwrap();
    let ws = dir.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(ws.join("subrosa.toml"), "[package]\nname = \"app\"\n").unwrap();
    fs::write(ws.join("src/lib.rs"), "").unwrap();
    let sr = |keys: &[&str], args: &[&str]| bare(&dir, keys, args);
    let fixture = format!("dist={}", fixture_dist().display());
    let (code, stderr) = sr(&[&fixture], &["lock"]);
    assert_eq!(code, Some(0), "{stderr}");
    let lock = fs::read_to_string(ws.join("subrosa.lock")).unwrap();
    assert!(lock.contains("\nrelease = \"1.99.1\"\n"), "{lock}");
    fs::write(
        ws.join("subrosa.lock"),
        lock.replace("\nrelease = \"1.99.1\"\n", "\nrelease = \"1.82.0\"\n"),
    )
    .unwrap();
    let local = format!("toolchains.stable={}", pinned::sysroot());
    let (code, stderr) = sr(&[], &["export"]);
    assert_eq!((code, stderr.ends_with(" 2 written\n")), (Some(0), true), "{stderr}");
    let read = |file: &str| fs::read_to_string(ws.join(file)).unwrap();
    assert!(
        read("Cargo.toml").contains("\nresolver = \"2\"\n"),
        "{}",
        read("Cargo.toml")
    );
    assert!(read("Cargo.lock").contains("\nversion = 3\n"), "{}", read("Cargo.lock"));
    let (code, stderr) = sr(&[&local], &["export"]);
    assert_eq!((code, stderr.ends_with(" 0 written\n")), (Some(0), true), "{stderr}");
    git::run(&ws, &["init", "-q"]);
    git::run(&ws, &["add", "-A"]);
    let equal = "Finished export check · 2 files, each equal to its export\n";
    for keys in [&[][..], &[local.as_str()]] {
        assert_eq!(sr(keys, &["export", "--check"]), (Some(0), equal.to_owned()));
    }
    // With no dist, the lock holds no record of a toolchain, and the export takes the release that the channel names.
    let channel = "[package]\nname = \"app\"\n\n[toolchain]\nchannel = \"1.82.0\"\n";
    fs::write(ws.join("subrosa.toml"), channel).unwrap();
    fs::remove_file(ws.join("subrosa.lock")).unwrap();
    let (code, stderr) = sr(&[], &["lock"]);
    assert_eq!(
        (code, read("subrosa.lock").contains("\nrelease = ")),
        (Some(0), false),
        "{stderr}"
    );
    let (code, stderr) = sr(&[], &["export"]);
    assert_eq!(
        (
            code,
            read("Cargo.toml").contains("\nresolver = \"2\"\n"),
            read("Cargo.lock").contains("\nversion = 3\n")
        ),
        (Some(0), true, true),
        "{stderr}"
    );
}

/// A stable Cargo checkout must select the target profile before the domain profile. A missing script, a stale transitive
/// input or a failed guest build can otherwise leave a working host that still runs the old program.
/// The export check must name the manifest that selects an untracked script.
/// Building the Rust library beside the requested cdylib can disable link-time optimization and change the embedded bytes.
#[test]
fn a_stable_export_rebuilds_the_embedded_program() {
    let dir = scratch::Scratch::new("export-guest").unwrap();
    let ws = dir.join("ws");
    let app = r#"[package]
name = "app"

[workspace]
members = ["guest", "leaf"]

[domains.vm]
members = ["guest", "leaf"]
target = "TRIPLE"
profile = "dev"

[target.TRIPLE]
profile = "release"

[deps]
guest = { artifact = "bin:guest" }
leaf = { artifact = "cdylib" }
"#;
    let app = app.replace("TRIPLE", &support::host());
    let host = r#"fn main() {
    let library = std::path::Path::new(env!("CARGO_CDYLIB_FILE_LEAF"));
    assert!(library.is_file());
    assert!(!library.with_file_name("libleaf.rlib").exists());
    let program = env!("CARGO_BIN_FILE_GUEST");
    assert_eq!(program, env!("CARGO_BIN_FILE_GUEST_guest"));
    assert!(std::process::Command::new(program).status().unwrap().success());
}
"#;
    write_files(
        &ws,
        &[
            ("subrosa.toml", app.as_str()),
            ("src/main.rs", host),
            (
                "guest/subrosa.toml",
                "[package]\nname = \"guest\"\n\n[deps]\nleaf = {}\n",
            ),
            (
                "guest/src/main.rs",
                "fn main() { assert!(!cfg!(debug_assertions)); print!(\"{}\", leaf::N); }\n",
            ),
            (
                "leaf/subrosa.toml",
                "[package]\nname = \"leaf\"\n\n[crates.leaf]\nkind = [\"lib\", \"cdylib\"]\n",
            ),
            ("leaf/src/lib.rs", "pub const N: u8 = 13;\n"),
        ],
    );
    let fixture = format!("dist={}", fixture_dist().display());
    let (code, err) = bare(&dir, &[&fixture], &["lock"]);
    assert_eq!(code, Some(0), "{err}");
    let export = || bare(&dir, &[], &["export", "--locked"]);
    let script = ws.join("subrosa-build.rs");
    fs::write(&script, "// owned by the team\n").unwrap();
    let (code, err) = export();
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("SR3014") && err.contains("subrosa-build.rs"), "{err}");
    assert_eq!(fs::read_to_string(&script).unwrap(), "// owned by the team\n");
    assert!(!ws.join("Cargo.toml").exists());
    fs::remove_file(&script).unwrap();
    let (code, err) = export();
    assert_eq!(code, Some(0), "{err}");
    let checkout = dir.join("checkout");
    copy(&ws, &checkout);
    git::run(&ws, &["init", "-q"]);
    git::run(&ws, &["add", "--", "Cargo.toml", "guest/Cargo.toml", "leaf/Cargo.toml"]);
    let check = || bare(&dir, &[], &["export", "--check"]);
    let (code, err) = check();
    assert_eq!(code, Some(1), "{err}");
    assert!(
        err.contains("SR3013") && err.contains("git does not track `subrosa-build.rs`, which `Cargo.toml` names"),
        "{err}"
    );
    git::run(&ws, &["add", "--", "subrosa-build.rs"]);
    let (code, err) = check();
    assert_eq!(code, Some(0), "{err}");
    let run = || {
        cargo::consumer(&checkout, &dir.join("home"))
            .args(["run", "--offline", "--locked", "-p", "app"])
            .output()
            .unwrap()
    };
    let value = |expected: &[u8]| {
        let output = run();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, expected);
    };
    value(b"13");
    let leaf = checkout.join("leaf/src/lib.rs");
    fs::write(&leaf, "pub const N: u8 = 234;\n").unwrap();
    value(b"234");
    fs::write(&leaf, "pub const N: u8 = false;\n").unwrap();
    let bad = run();
    assert_eq!(bad.status.code(), Some(101));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("E0308"), "{bad:?}");
    fs::write(&leaf, "pub const N: u8 = 13;\n").unwrap();
    value(b"13");
}

/// Contract: `rust-toolchain.toml` names the target of a built file only when the locked channel manifest has a standard
/// library for it, because rustup refuses a toolchain with another target. An export that cannot read the manifest keeps
/// the targets that the file names, so the check of the right file passes with no network. With no such file, it names
/// each target. The next export that reads the manifest corrects the file. Catches an export that names each target, one
/// that fails with no manifest, and a check that then refuses the right file. Oracle: the channel manifest of
/// `nightly-2026-12-05` on static.rust-lang.org, which has a `rust-std` for `x86_64-unknown-none` and none for
/// `bpfel-unknown-none`.
#[test]
fn an_exported_toolchain_names_only_a_target_that_the_dist_has() {
    let dir = scratch::Scratch::new("export-targets").unwrap();
    let ws = dir.join("ws");
    let nightly = "2026-10-15/channel-rust-nightly.toml";
    let library = format!(
        "\n[pkg.rust-std.target.x86_64-unknown-none]\navailable = true\nurl = \"https://static.rust-lang.org/std.tar.gz\"\n\
         hash = \"{}\"\n",
        "a".repeat(64)
    );
    let manifest = fs::read_to_string(fixture_dist().join(nightly)).unwrap() + &library;
    let digest = subrosa::digest::Sha256::of(manifest.as_bytes()).hex();
    let digest = format!("{}  channel-rust-nightly.toml\n", digest.digits(64));
    let app = "[package]\nname = \"app\"\n\n[workspace]\nmembers = [\"boot\", \"probe\"]\n\n\
               [toolchain]\nchannel = \"nightly-2026-10-15\"\n\n[deps]\n\
               boot = { artifact = \"bin\", target = \"x86_64-unknown-none\" }\n\
               probe = { artifact = \"bin\", target = \"bpfel-unknown-none\" }\n";
    write_files(
        &dir,
        &[
            (&format!("dist/{nightly}"), manifest.as_str()),
            (&format!("dist/{nightly}.sha256"), &digest),
            ("ws/subrosa.toml", app),
            ("ws/src/lib.rs", ""),
            ("ws/boot/subrosa.toml", "[package]\nname = \"boot\"\n"),
            ("ws/boot/src/main.rs", "fn main() {}\n"),
            ("ws/probe/subrosa.toml", "[package]\nname = \"probe\"\n"),
            ("ws/probe/src/main.rs", "fn main() {}\n"),
        ],
    );
    let dist = format!("dist={}", dir.join("dist").display());
    let exported = |keys: &[&str]| {
        let (code, stderr) = bare(&dir, keys, &["export"]);
        assert_eq!(code, Some(0), "{stderr}");
        let file = fs::read_to_string(ws.join("rust-toolchain.toml")).unwrap();
        file.split_once("\ntargets = ").unwrap().1.to_owned()
    };
    let (one, both) = (
        "[\"x86_64-unknown-none\"]\n",
        "[\"x86_64-unknown-none\", \"bpfel-unknown-none\"]\n",
    );
    assert_eq!(bare(&dir, &[&dist], &["lock"]).0, Some(0));
    assert_eq!(exported(&[]), one);
    git::run(&ws, &["init", "-q"]);
    git::run(&ws, &["add", "-A"]);
    // The store held the manifest.
    fs::remove_dir_all(dir.join("store")).unwrap();
    let equal = "Finished export check · 5 files, each equal to its export\n";
    assert_eq!(bare(&dir, &[], &["export", "--check"]), (Some(0), equal.to_owned()));
    fs::remove_file(ws.join("rust-toolchain.toml")).unwrap();
    assert_eq!(exported(&[]), both);
    assert_eq!(exported(&[&dist]), one);
}

/// Runs `sr` in `<dir>/ws` with the machine keys `keys`, no dist, no index, and the store `<dir>/store`.
fn bare(dir: &Path, keys: &[&str], args: &[&str]) -> (Option<i32>, String) {
    let store = format!("store={}", dir.join("store").display());
    let mut command = Command::new(crate::support::executable());
    for key in [&["dist=", "index=", &store][..], keys].concat() {
        command.args(["--set", key]);
    }
    command.args(args).current_dir(dir.join("ws"));
    host(&mut command);
    let output = command.output().unwrap();
    (output.status.code(), String::from_utf8(output.stderr).unwrap())
}

fn fixture_dist() -> std::path::PathBuf {
    crate::support::scratch::root().join("tests/fixtures/dist")
}

/// Contract: `sr export` writes no file that is a symbolic
/// link, and no file below a member directory that is a link. A write there could leave the workspace, or replace a
/// link with a file. SR1025 names the path, and the command writes nothing. A link whose file holds its export passes.
/// Catches an export that replaces a link with a file, one that writes through a linked member into a directory outside
/// the root, and one that refuses a link that it does not write. Oracle: the link, the bytes of its target, and the
/// files outside the root, by hand.
#[cfg(unix)]
#[test]
fn an_export_writes_no_file_through_a_link() {
    let dir = scratch::Scratch::new("export-link").unwrap();
    let (ws, shared) = (dir.join("ws"), dir.join("shared"));
    for (path, text) in [
        (
            "ws/subrosa.toml",
            "[package]\nname = \"app\"\n\n[workspace]\nmembers = [\"a\"]\n",
        ),
        ("ws/src/lib.rs", ""),
        ("shared/a/subrosa.toml", "[package]\nname = \"a\"\n"),
        ("shared/a/src/lib.rs", ""),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    std::os::unix::fs::symlink("../shared/a", ws.join("a")).unwrap();
    let (code, stderr) = bare(&dir, &[], &["export"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR1025]: the write of `a/Cargo.toml` names no file of the workspace: `a` is a link"),
        "{stderr}"
    );
    assert!(
        !shared.join("a/Cargo.toml").exists() && !ws.join("Cargo.toml").exists(),
        "{stderr}"
    );
    // A linked file keeps its link, and its target keeps its bytes.
    fs::remove_file(ws.join("a")).unwrap();
    fs::rename(shared.join("a"), ws.join("a")).unwrap();
    fs::write(shared.join("Cargo.lock"), "kept\n").unwrap();
    std::os::unix::fs::symlink("../shared/Cargo.lock", ws.join("Cargo.lock")).unwrap();
    let (code, stderr) = bare(&dir, &[], &["export"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "error[SR1025]: the write of `Cargo.lock` names no file of the workspace: `Cargo.lock` is a link"
        ),
        "{stderr}"
    );
    assert!(fs::symlink_metadata(ws.join("Cargo.lock")).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(shared.join("Cargo.lock")).unwrap(), "kept\n");
    assert!(
        !ws.join("Cargo.toml").exists() && !ws.join("a/Cargo.toml").exists(),
        "{stderr}"
    );
    // A link whose file holds its export passes: the command writes no such file.
    fs::remove_file(ws.join("Cargo.lock")).unwrap();
    assert_eq!(bare(&dir, &[], &["export"]).0, Some(0));
    fs::rename(ws.join("Cargo.lock"), shared.join("Cargo.lock")).unwrap();
    std::os::unix::fs::symlink("../shared/Cargo.lock", ws.join("Cargo.lock")).unwrap();
    let (code, stderr) = bare(&dir, &[], &["export"]);
    assert_eq!((code, stderr.ends_with(" 0 written\n")), (Some(0), true), "{stderr}");
}

/// Contract (SR3001): each Cargo file that the import reads
/// and that starts with the line of the export is no Cargo input. SR3001 names each such file, and the import writes
/// nothing. With a root `subrosa.toml`, the help is `sr export`. With none, the help names the way out: restore the
/// Cargo files, or restore `subrosa.toml`. Catches a check of the root file alone, which reads an exported member as a
/// Cargo input, and a help that names a file that is not there. Oracle: the header line of an export, by hand.
#[test]
fn an_import_reads_no_export_as_a_cargo_input() {
    let dir = scratch::Scratch::new("import-export").unwrap();
    let ws = dir.join("ws");
    let header = "# sr export writes this file from subrosa.toml. Edit subrosa.toml, then run sr export.\n";
    let member = format!("{header}[package]\nname = \"a\"\nversion = \"0.0.0\"\nedition = \"2021\"\n");
    for (path, text) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n".to_owned()),
        ("a/Cargo.toml", member.replace('\n', "\r\n")),
        ("a/src/lib.rs", String::new()),
    ] {
        fs::create_dir_all(ws.join(path).parent().unwrap()).unwrap();
        fs::write(ws.join(path), text).unwrap();
    }
    let (code, stderr) = bare(&dir, &[], &["import"]);
    assert_eq!(code, Some(1), "{stderr}");
    let wanted = "error[SR3001]: the Cargo files are the export of a native manifest, so nothing is written\n  \
                  = note: found `a/Cargo.toml`, and no `subrosa.toml` at the root\n  \
                  = help: restore the Cargo files of the project, for example from git, or restore `subrosa.toml`\n";
    assert!(stderr.starts_with(wanted), "{stderr}");
    assert!(!ws.join("subrosa.toml").exists() && !ws.join("a/subrosa.toml").exists());
    fs::write(
        ws.join("Cargo.toml"),
        format!("{header}[workspace]\nmembers = [\"a\"]\n"),
    )
    .unwrap();
    fs::write(ws.join("subrosa.toml"), "[workspace]\nmembers = [\"a\"]\n").unwrap();
    let (code, stderr) = bare(&dir, &[], &["import"]);
    assert_eq!(code, Some(1), "{stderr}");
    let wanted = "error[SR3001]: the workspace has a native manifest already, so nothing is written\n  \
                  = note: the Cargo files are the export of `subrosa.toml`\n  \
                  = note: found `Cargo.toml`, `a/Cargo.toml`\n  \
                  = help: edit `subrosa.toml`, then run `sr export`\n";
    assert!(stderr.starts_with(wanted), "{stderr}");
}

/// Contract: the tracer serves the root `Cargo.toml` of the view to each traced process,
/// in place of the file at the root. That file names each `!` entry of `members` in `exclude`, as the export does. So the
/// pinned Cargo that a build script runs in a package below a `!` entry takes that package as a root of its own. The
/// `Cargo.toml` at the root holds no `exclude`, as an export from before the `!` entry. Catches a served root with no
/// `exclude`, and a traced Cargo that reads the root file on disk: Cargo then fails with "current package believes it's
/// in a workspace when it's not". Oracle: the pinned Cargo in the package below the `!` entry.
#[test]
fn a_build_script_runs_cargo_below_a_bang_entry_of_the_served_root() {
    let dir = scratch::Scratch::new("served-bang").unwrap();
    // The build script runs the pinned Cargo in the package below the `!` entry.
    let script = r#"fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let output = std::process::Command::new(PINNED)
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .current_dir(std::path::Path::new(&dir).join("../fixtures/probe"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}
"#
    .replace("PINNED", &format!("{:?}", cargo::path()));
    let files = [
        (
            "ws/subrosa.toml",
            format!(
                "[workspace]\nmembers = [\"app\", \"!fixtures/probe\"]\n\n[toolchain]\nchannel = \"{}\"\n",
                pinned::channel()
            ),
        ),
        ("ws/Cargo.toml", "[workspace]\nmembers = [\"app\"]\n".to_owned()),
        ("ws/app/subrosa.toml", "[package]\nname = \"app\"\n".to_owned()),
        ("ws/app/src/lib.rs", String::new()),
        ("ws/app/build.rs", script),
        (
            "ws/fixtures/probe/Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".to_owned(),
        ),
        ("ws/fixtures/probe/src/lib.rs", String::new()),
    ];
    write_files(&dir, &files);
    let (code, _, stderr) = native(&dir, &["build"]);
    assert_eq!(code, Some(0), "{stderr}");
}

/// The workspace of [`exported_workspace`] with `required = ["fmt"]`, so `sr ci` builds nothing, after `sr export`. A git
/// repository at `top`, `<dir>` or `<dir>/ws`, commits each file of the workspace.
fn committed(dir: &Path, top: &Path) {
    exported_workspace(dir);
    let manifest = dir.join("ws/subrosa.toml");
    let text = fs::read_to_string(&manifest).unwrap() + "\n[policy]\nrequired = [\"fmt\"]\n";
    fs::write(&manifest, text).unwrap();
    let (code, _, stderr) = native(dir, &["export"]);
    assert_eq!(code, Some(0), "{stderr}");
    // A repository at `<dir>` holds the workspace alone.
    fs::write(dir.join(".gitignore"), "/*\n!/ws/\n").unwrap();
    git::run(top, &["init", "-q"]);
    git::run(top, &["add", "-A"]);
    git::run(top, &["commit", "-q", "-m", "export"]);
}

/// The exit code of `sr ci --format json <args>` in `<dir>/ws`, and its records of each type of `types`.
fn ci_records(dir: &Path, args: &[&str], types: &[&str]) -> (Option<i32>, Vec<json::Json>) {
    let (code, stdout, _) = native(dir, &[&["ci", "--format", "json"][..], args].concat());
    let records = (stdout.lines().map(json::Json::parse))
        .filter(|record| types.contains(&record.get("type").text()))
        .collect();
    (code, records)
}

/// Contract: `sr ci` checks each Cargo file that git tracks against the export
/// of the native files, by its lines, after each value of `[policy] required`. The root is below the top of the
/// checkout, so each path comes from the root. `sr export --check` alone checks the same, and implies `--locked`. A
/// linked worktree passes. A version that a bot raises in `Cargo.lock` fails with SR3013 and the first line that
/// differs. A `Cargo.toml` whose line 1 differs is no export, and the error says that its keys with no native home go
/// with `sr export`. A tracked file that the worktree lacks fails. CRLF endings pass. A git that cannot list the index
/// makes the obligation missing, and the check alone SR8005. A member whose `Cargo.toml` git does not track fails while
/// git tracks the root `Cargo.toml`, unless it is in a repository of its own. A tracked legacy `rust-toolchain`, which
/// rustup reads in place of the exported `rust-toolchain.toml`, fails as no file of the export, with the help to remove
/// it, and its removal passes. A stale file that git does not track passes, and with no tracked file `sr ci` has no
/// `export` obligation and no line of it. `sr ci --plan` gives `export` one item with no context and no unit. When a
/// file differs or git tracks none, `sr export` is the next step, so the check alone first names what that command
/// changes or leaves out.
/// Catches a comparison of bytes, a check of each file that exists, which fails a local export for Miri, no rule
/// for the members, which leaves a checkout that Cargo cannot load, a false failure of a submodule, a path from the top
/// of the checkout, a check that writes a lock, and a loss that has no name before the write. Oracle: the export rules,
/// by hand: the lock of `an_export_gives_cargo_the_workspace_and_its_lock` holds the version of cfg-if on line 15.
#[test]
fn sr_ci_fails_on_a_tracked_cargo_file_that_differs_from_its_export() {
    let dir = scratch::Scratch::new("export-ci").unwrap();
    committed(&dir, &dir);
    let ws = dir.join("ws");
    let paths = [
        "Cargo.lock",
        "Cargo.toml",
        "app/Cargo.toml",
        "rust-toolchain.toml",
        "util/Cargo.toml",
    ];
    let equal = "Finished export check · 5 files, each equal to its export\n";
    let (code, _, stderr) = native(&dir, &["export", "--check"]);
    assert_eq!((code, stderr.as_str()), (Some(0), equal));
    let passed =
        |name: &str| json::Json::parse(&format!(r#"{{"type":"obligation","name":"{name}","status":"passed"}}"#));
    let fresh: Vec<json::Json> = (paths.iter())
        .map(|path| json::Json::parse(&format!(r#"{{"type":"export","file":"{path}","status":"fresh"}}"#)))
        .chain([passed("fmt"), passed("export")])
        .collect();
    let (code, checked) = ci_records(&dir, &[], &["export", "obligation"]);
    assert_eq!((code, checked), (Some(0), fresh));
    let (code, planned) = ci_records(&dir, &["--plan"], &["assignment", "obligation"]);
    let export: Vec<(&json::Json, &json::Json)> = (planned.iter())
        .filter(|record| record.get("obligation").text() == "export")
        .map(|record| (record.get("context"), record.get("unit")))
        .collect();
    let planned: Vec<(&str, &str)> = (planned.iter())
        .filter(|record| record.get("type").text() == "obligation")
        .map(|record| (record.get("name").text(), record.get("status").text()))
        .collect();
    assert_eq!(
        (code, export, planned),
        (
            Some(0),
            vec![(&json::Json::Null, &json::Json::Null)],
            vec![("fmt", "planned"), ("export", "planned")]
        )
    );
    // The `.git` file of a linked worktree names the directory of git, which holds its index.
    git::run(&dir, &["worktree", "add", "-q", "--detach", "linked"]);
    let row = |stderr: &str, label: &str, detail: &str| {
        stderr
            .lines()
            .any(|line| line.starts_with(label) && line.ends_with(detail))
    };
    let exported = |stderr: &str| row(stderr, "export       passed ", "5 files checked");
    let passes = |stderr: &str| row(stderr, "ci           passed ", "2 checks");
    let (code, _, stderr) = native_in(&dir, "linked/ws", &["ci"]);
    assert_eq!(
        (code, exported(&stderr), passes(&stderr)),
        (Some(0), true, true),
        "{stderr}"
    );
    // A tracked legacy `rust-toolchain` hides the exported `rust-toolchain.toml` from rustup, and the export removes no
    // file.
    fs::write(ws.join("rust-toolchain"), "stable\n").unwrap();
    git::run(&ws, &["add", "rust-toolchain"]);
    let hidden = "error[SR3013]: git tracks the legacy toolchain file `rust-toolchain`\n  = note: rustup reads \
                  `rust-toolchain` in place of `rust-toolchain.toml`\n  = help: remove `rust-toolchain`, then commit \
                  the removal\n";
    let (code, _, alone) = native(&dir, &["export", "--check"]);
    let (ci, _, stderr) = native(&dir, &["ci"]);
    assert_eq!(
        (code, alone.contains(hidden), ci, stderr.contains(hidden)),
        (Some(1), true, Some(1), true),
        "{alone}{stderr}"
    );
    git::run(&ws, &["rm", "-q", "-f", "rust-toolchain"]);
    let (code, _, stderr) = native(&dir, &["export", "--check"]);
    assert_eq!((code, stderr.as_str()), (Some(0), equal));
    let (code, _, stderr) = native(&dir, &["ci"]);
    assert_eq!((code, passes(&stderr)), (Some(0), true), "{stderr}");
    // A `Cargo.toml` of the team, as after an import that a kill cut short, holds no line of the export. Its keys with
    // no native home go when `sr export` writes over it.
    let manifest = fs::read_to_string(ws.join("util/Cargo.toml")).unwrap();
    fs::write(ws.join("util/Cargo.toml"), manifest.split_once('\n').unwrap().1).unwrap();
    let (code, _, stderr) = native(&dir, &["export", "--check"]);
    let team = "\n  = note: `sr export` writes over each file whose line 1 differs, and each key of it with no native \
                home leaves the project\n  = note: `util/Cargo.toml`, line 1: ";
    let named = "warning[SR3004]: `subrosa.toml`: Cargo reads the features of each dependency with another meaning\n";
    assert_eq!(
        (code, stderr.starts_with(named), stderr.contains(team)),
        (Some(1), true, true),
        "{stderr}"
    );
    fs::write(ws.join("util/Cargo.toml"), &manifest).unwrap();
    // Dependabot raises the version of cfg-if in `Cargo.lock`, and the worktree lacks a tracked file.
    let (lock, util) = (ws.join("Cargo.lock"), ws.join("util/Cargo.toml"));
    let (locked, manifest) = (fs::read_to_string(&lock).unwrap(), fs::read_to_string(&util).unwrap());
    let raised = locked.replace("version = \"1.0.4\"", "version = \"1.0.5\"");
    fs::write(&lock, &raised).unwrap();
    fs::remove_file(&util).unwrap();
    let (code, _, stderr) = native(&dir, &["ci"]);
    let differ = "error[SR3013]: 2 files of the export differ from what git tracks\n  = note: `Cargo.lock`, line 15: \
                  `version = \"1.0.5\"`, the export has `version = \"1.0.4\"`\n  = note: `util/Cargo.toml` is \
                  missing\n  = help: run `sr export`, then commit each file\n";
    let fails = |stderr: &str| row(stderr, "ci           failed ", "1 passed, 1 failed");
    assert_eq!(
        (code, stderr.contains(differ), fails(&stderr)),
        (Some(1), true, true),
        "{stderr}"
    );
    // A checkout on Windows with `core.autocrlf` holds each file with CRLF endings.
    fs::write(&lock, &locked).unwrap();
    fs::write(&util, &manifest).unwrap();
    for path in paths {
        let text = fs::read_to_string(ws.join(path)).unwrap();
        fs::write(ws.join(path), text.replace('\n', "\r\n")).unwrap();
    }
    let (code, _, stderr) = native(&dir, &["ci"]);
    assert_eq!(
        (code, exported(&stderr), passes(&stderr)),
        (Some(0), true, true),
        "{stderr}"
    );
    // Git cannot read a broken index, so it cannot list the Cargo files that it tracks.
    let index = dir.join(".git/index");
    let held = fs::read(&index).unwrap();
    fs::write(&index, "not an index").unwrap();
    let unlisted = "git cannot list the Cargo files that it tracks: no git repository is readable here: ";
    let (code, _, stderr) = native(&dir, &["ci"]);
    let missing = format!("`export` is missing: {unlisted}");
    let (alone, _, said) = native(&dir, &["export", "--check"]);
    assert_eq!(
        (
            code,
            stderr.contains(&missing),
            row(&stderr, "ci           failed ", "1 passed, 1 missing"),
            alone,
            said.starts_with(&format!("error[SR8005]: {unlisted}"))
        ),
        (Some(1), true, true, Some(1), true),
        "{stderr}{said}"
    );
    fs::write(&index, held).unwrap();
    // A new member that `sr export` writes and git does not track. Its lock needs a change, which the check refuses.
    fs::create_dir_all(ws.join("extra/src")).unwrap();
    fs::write(ws.join("extra/subrosa.toml"), "[package]\nname = \"extra\"\n").unwrap();
    fs::write(ws.join("extra/src/lib.rs"), "pub fn two() -> u8 {\n    2\n}\n").unwrap();
    let root = fs::read_to_string(ws.join("subrosa.toml")).unwrap();
    let members = "members = [\"app\", \"util\", \"!fixtures\", \"extra\"]";
    fs::write(
        ws.join("subrosa.toml"),
        root.replace("members = [\"app\", \"util\", \"!fixtures\"]", members),
    )
    .unwrap();
    let native_lock = fs::read(ws.join("subrosa.lock")).unwrap();
    let (code, _, stderr) = native(&dir, &["export", "--check"]);
    assert_eq!(
        (
            code,
            stderr.contains("error[SR6008]"),
            fs::read(ws.join("subrosa.lock")).unwrap() == native_lock
        ),
        (Some(1), true, true),
        "{stderr}"
    );
    let (code, _, stderr) = native(&dir, &["export"]);
    assert_eq!(code, Some(0), "{stderr}");
    let (code, _, stderr) = native(&dir, &["ci"]);
    let untracked = "error[SR3013]: 1 file of the export differs from what git tracks\n  = note: git does not track \
                     `extra/Cargo.toml`, which the root `Cargo.toml` names\n  = help: run `sr export`, then \
                     commit each file\n";
    assert_eq!(
        (code, stderr.contains(untracked), fails(&stderr)),
        (Some(1), true, true),
        "{stderr}"
    );
    // The member in a repository of its own, as a submodule: the index of the root holds none of its files.
    git::run(&ws.join("extra"), &["init", "-q"]);
    let (code, _, stderr) = native(&dir, &["ci"]);
    assert_eq!(
        (code, exported(&stderr), passes(&stderr)),
        (Some(0), true, true),
        "{stderr}"
    );
    // A local export that nobody commits, for Miri, is no promise: a stale file passes, and the obligation goes.
    git::run(&ws, &[&["rm", "-q", "--cached"][..], &paths[..]].concat());
    fs::write(&lock, &raised).unwrap();
    let (code, _, stderr) = native(&dir, &["ci"]);
    let (alone, _, said) = native(&dir, &["export", "--check"]);
    assert_eq!(
        (
            code,
            stderr.contains("export"),
            row(&stderr, "ci           passed ", "1 check"),
            alone,
            said.starts_with(named),
            said.ends_with("\nFinished export check · git tracks no file of the export\n")
        ),
        (Some(0), false, true, Some(0), true, true),
        "{stderr}{said}"
    );
    let (code, checked) = ci_records(&dir, &[], &["export", "export-check", "obligation"]);
    let shown: Vec<(&str, &json::Json)> = (checked.iter())
        .map(|record| (record.get("type").text(), record.get("applies")))
        .collect();
    assert_eq!(
        (code, shown),
        (
            Some(0),
            vec![
                ("export-check", &json::Json::Bool(false)),
                ("obligation", &json::Json::Null)
            ]
        )
    );
    assert_eq!(checked[1], passed("fmt"));
}

/// Contract (and Cost): the stat of the index of git keys the paths that git tracks. So a
/// warm `sr ci` starts no git, and checks no Cargo file again. Catches a check that starts git at each run, which only
/// a slower `sr ci` shows. Also catches a check that compares each Cargo file again at each run. Oracle, by hand from
/// the design: the `processes` of the `export-check` record. It is 1 at the first run (`ls-files`), 0 at a second run,
/// and 1 after a `git add` of another file. The trace of the second run holds no query of the check, so it reads no
/// Cargo file.
#[test]
fn a_warm_ci_starts_no_git() {
    let dir = scratch::Scratch::new("export-warm").unwrap();
    committed(&dir, &dir.join("ws"));
    let count = |record: &json::Json| match record.get("processes") {
        json::Json::Number(count) => Some(*count),
        _ => None,
    };
    let records = |stdout: &str| -> Vec<Option<u64>> {
        (stdout.lines().map(json::Json::parse))
            .filter(|record| record.get("type").text() == "export-check")
            .map(|record| count(&record))
            .collect()
    };
    let processes = |args: &[&str]| {
        let (code, stdout, _) = native(&dir, &[args, &["ci", "--format", "json"][..]].concat());
        (code, records(&stdout))
    };
    let trace = dir.join("warm.json");
    let (first, second) = (processes(&[]), processes(&["--trace", trace.to_str().unwrap()]));
    let spans = fs::read_to_string(&trace).unwrap();
    let computed: Vec<&str> = (["Fresh", "Export", "Tracked", "GitDir"].into_iter())
        .filter(|name| spans.contains(&format!(r#""name":"{name}","cat":"query""#)))
        .collect();
    fs::write(dir.join("ws/notes.txt"), "notes\n").unwrap();
    git::run(&dir.join("ws"), &["add", "notes.txt"]);
    let started = |count: u64| (Some(0), vec![Some(count)]);
    assert_eq!(
        ([first, second, processes(&[])], computed),
        ([started(1), started(0), started(1)], Vec::<&str>::new())
    );
}
/// Writes the Cargo workspace of the import of comments in `<dir>/ws`. It has a virtual
/// root, the members `app` and `cli`, and a `rust-toolchain.toml` of the pinned channel. Its `exclude` entry `fixtures`
/// holds the Cargo package `fixtures/probe`. `app/Cargo.toml` has CRLF endings and no last line ending. Its comments
/// are of each form that `toml::edit::comments` reads, in each kind of item that the import writes.
fn commented_workspace(dir: &Path) {
    let pin = pinned::channel();
    let app = "[package]\nname = \"app\"\n# The version of the workspace.\nversion.workspace = true\n\
               # The authors stay in Cargo.\nauthors = [\"t\"]\nedition.workspace = true\ndescription = 'one # two'\n\n\
               # docs.rs builds the documentation with these keys.\n[package.metadata.docs.rs]\n# All the features.\n\
               all-features = true\n\n[lib]\n# The library keeps its name.\nname = \"app\"\npath = \"src/lib.rs\"\n\
               bench = false";
    let files = [
        (
            "Cargo.toml",
            "# The workspace of the fixture.\n[workspace]\nmembers = [\"app\", \"cli\"] # Each member is a package.\n\
             exclude = [\"fixtures\"]\nresolver = \"2\"\n\n# The table of a tool of the team.\n\
             [workspace.metadata.fixture]\nlevel = 1\n\n\
             # The defaults of each member.\n[workspace.package]\n\
             version = \"0.1.0\"\nedition = \"2021\"\n\n[workspace.dependencies] # The shared requirements.\n\
             # The library of the workspace.\napp = { path = \"app\" }\n# A tool that no member takes.\n\
             tool = { path = \"tool\" }\n# The end of the file.\n"
                .to_owned(),
        ),
        ("app/Cargo.toml", app.replace('\n', "\r\n")),
        ("app/src/lib.rs", "pub fn app() {}\n".to_owned()),
        (
            "cli/Cargo.toml",
            "[package]\nname = \"cli\"\nversion.workspace = true\nedition.workspace = true\ndescription = \"\"\"\n\
             The command line of the fixture.\n\"\"\" # The summary.\n# Cargo has no use of it.\nauthors = [\"t\"]\n\n\
             # The binary of the fixture.\n[[bin]]\n\
             name = \"cli\"\npath = \"src/main.rs\"\ntest = false # Cargo runs no test of it.\n\n\
             # The dependencies of Unix.\n[target.'cfg(unix)'.dependencies]\n# The library on Unix.\n\
             app.workspace = true\n\n\
             [target.'cfg(windows)'.dependencies]\n# The library on Windows.\napp = { workspace = true }\n"
                .to_owned(),
        ),
        ("cli/src/main.rs", "fn main() {}\n".to_owned()),
        (
            "fixtures/probe/Cargo.toml",
            "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n".to_owned(),
        ),
        ("fixtures/probe/src/lib.rs", String::new()),
        (
            "rust-toolchain.toml",
            format!(
                "# The toolchain of the fixture.\n[toolchain]\nchannel = \"{pin}\"\n\
                 targets = [\"wasm32-unknown-unknown\"]\ncomponents = [\"rustfmt\", \"rustfmt\"] # The formatter of `sr fmt`.\n\
                 profile = \"minimal\" # rustup installs less.\n"
            ),
        ),
        // A lock of an older Cargo, which the export writes again in format 4.
        (
            "Cargo.lock",
            "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 3\n\n\
             [[package]]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"cli\"\nversion = \"0.1.0\"\n\
             dependencies = [\n \"app\",\n]\n"
                .to_owned(),
        ),
    ];
    write_files(&dir.join("ws"), &files);
}

/// Contract (and Comments): `sr import` carries each comment of each file
/// that it writes over into the native files, then writes the export over each Cargo file that it read. A comment goes
/// above the native line of its item, in the order of the Cargo file. A comment line belongs to the first key or header
/// below it, and a trailing comment to the key or the header of its line. A comment inside a value of more than one
/// line belongs to the key of the value. A key of a dotted key takes the native line of the key of its line, and two
/// entries of one name share one native line. `[deps]` holds the entries of each platform, so the comment of the header of
/// one platform goes to its first entry. An item with no native line gives its comments to the nearest native line
/// of its table, else to the end of the file. Its block starts with a line that names it, and an empty line ends it,
/// before the comments of that native line. The comments of `rust-toolchain.toml` go to the root `subrosa.toml`. A `#`
/// in a string is no comment, and CRLF endings and a last line with no ending keep each comment. Each `exclude` entry
/// becomes a `!` entry. `rust-toolchain.toml` keeps its channel, its components, each name once, and its targets. The
/// line of each key with no native home of a file that the export writes over, as `package.authors` and `profile`, says
/// that the export holds no such key. A table of `workspace.metadata` goes into the root `subrosa.toml` as written, with
/// its comment and no line, and the export of `Cargo.toml` holds it. `bench = false` of a library is the native rule,
/// so it has no line. So the first `sr ci` passes, with each Cargo file that git tracks equal to its
/// export, and Cargo in the package below the `exclude` entry takes it as its own root. A second import is SR3001: the
/// Cargo files are the export. Catches an import that leaves the Cargo files of the team, a lost comment, a comment
/// above another item, a comment of a string, a lost component, a repeated component, which the native loader refuses,
/// and a lost `exclude`. Also catches a comment of a key with no native home that goes silently, a key that leaves the
/// project with no line that says so, and a table of `workspace.metadata` that the import or the export drops. Oracle: each `subrosa.toml` and `rust-toolchain.toml`, by hand from the comment
/// rules of `Text::commented` and from the native form, and the pinned Cargo in the package below the `exclude`
/// entry.
#[test]
fn an_import_leaves_a_green_ci_and_keeps_each_comment() {
    let dir = scratch::Scratch::new("comments").unwrap();
    commented_workspace(&dir);
    let ws = dir.join("ws");
    // The team commits its Cargo files, so git tracks each one.
    git::run(&ws, &["init", "-q"]);
    git::run(&ws, &["add", "-A"]);
    git::run(&ws, &["commit", "-q", "-m", "cargo"]);
    let (code, stdout, stderr) = native(&dir, &["import", "--format", "json"]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{stdout}");
    let records: Vec<json::Json> = stdout.lines().map(json::Json::parse).collect();
    let report = (records.iter())
        .find(|record| record.get("type").text() == "report")
        .unwrap();
    let line = |message: &str| {
        let record = (records.iter()).find(|record| record.get("message").text() == message);
        record.map(|record| (record.get("code").text(), record.get("notes").texts()))
    };
    // A key with no native home leaves the project with the Cargo file that the export writes over.
    let authors = "the export of `app/Cargo.toml` holds no `package.authors`, so the item leaves the project";
    let last = |message: &str| line(message).map(|(_, notes)| notes.last().cloned());
    assert_eq!(
        (
            last("app/Cargo.toml: `package.authors` is not imported as written"),
            line("Cargo.toml: `workspace.metadata.fixture` is not imported as written"),
            line("app/Cargo.toml: `lib.bench` is not imported as written")
        ),
        (Some(Some(authors)), None, None),
        "{stdout}"
    );
    let (code, notes) = line("rust-toolchain.toml: `toolchain.profile` is not imported as written").unwrap();
    assert_eq!(
        (report.get("exported").texts(), code, notes),
        (
            vec![
                "Cargo.lock",
                "Cargo.toml",
                "app/Cargo.toml",
                "cli/Cargo.toml",
                "rust-toolchain.toml"
            ],
            "SR3008",
            vec![
                "each toolchain that subrosa installs holds `cargo`, `rustfmt`, and `clippy`, and a command that \
                 needs `rust-src` installs it",
                "the export of `rust-toolchain.toml` holds no `toolchain.profile`, so rustup installs the `default` \
                 profile for a Cargo tool"
            ]
        ),
        "{stdout}"
    );
    let pin = pinned::channel();
    let root = format!(
        "# The workspace of the fixture.\n# The defaults of each member.\n[workspace]\n# Each member is a package.\n\
         members = [\"app\", \"cli\", \"!fixtures\"]\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         # The shared requirements.\n[workspace.deps]\n# Cargo.toml: workspace.dependencies.app\n\
         # The library of the workspace.\n\n# A tool that no member takes.\ntool = {{ path = \"tool\" }}\n\n\
         # The table of a tool of the team.\n[workspace.metadata.fixture]\nlevel = 1\n\n\
         [profile.dev]\ndebug = \"line-tables\"\n\n[profile.dev.deps]\nopt-level = 0\ndebug = \"line-tables\"\n\n\
         [profile.test]\ndebug = \"line-tables\"\n\n[profile.test.deps]\nopt-level = 0\ndebug = \"line-tables\"\n\n\
         # The toolchain of the fixture.\n[toolchain]\nchannel = \"{pin}\"\nstd = [\"wasm32-unknown-unknown\"]\n\
         # rust-toolchain.toml: toolchain.profile\n# rustup installs less.\n\n# The formatter of `sr fmt`.\n\
         components = [\"rustfmt\"]\n\n[policy]\nunify-exempt = [\"*\"]\n\
         \n[policy.supply-chain]\nscope = \"full-lock\"\nregistry-advisories-only = true\ncargo-policy = {{}}\n# The end of the file.\n"
    );
    let app = "[package]\nname = \"app\"\n# Cargo.toml: package.version.workspace\n# The version of the workspace.\n\n\
               # Cargo.toml: package.authors\n# The authors stay in Cargo.\n\ndescription = \"one # two\"\npublish = true\n\n\
               # docs.rs builds the documentation with these keys.\n[package.metadata.docs.rs]\n# All the features.\n\
               all-features = true\n# Cargo.toml: lib.name\n# The library keeps its name.\n";
    let cli = "[package]\nname = \"cli\"\n# Cargo.toml: package.authors\n# Cargo has no use of it.\n\n\
               # The summary.\ndescription = \"The command line of the fixture.\\n\"\npublish = true\n\n\
               [deps]\n# The dependencies of Unix.\n# The library on Unix.\n# The library on Windows.\n\
               app = [{ member = \"app\", version = \"*\", when = \"cfg(unix)\" }, { member = \"app\", version = \"*\", when = \"cfg(windows)\" }]\n\n# The binary of the fixture.\n[crates.cli]\n\
               kind = \"bin\"\n# Cargo runs no test of it.\ntest = false\n";
    let toolchain = format!(
        "# sr export writes this file from subrosa.toml. Edit subrosa.toml, then run sr export.\n[toolchain]\n\
         channel = \"{pin}\"\ncomponents = [\"rustfmt\"]\ntargets = [\"wasm32-unknown-unknown\"]\n"
    );
    let read = |path: &str| fs::read_to_string(ws.join(path)).unwrap();
    assert_eq!(
        (
            read("subrosa.toml"),
            read("app/subrosa.toml"),
            read("cli/subrosa.toml"),
            read("rust-toolchain.toml")
        ),
        (root, app.to_owned(), cli.to_owned(), toolchain)
    );
    let exported = read("Cargo.toml");
    assert!(
        exported.contains("\n[workspace.metadata.fixture]\nlevel = 1\n"),
        "{exported}"
    );
    // `sr ci` builds nothing with `required = ["fmt"]`, and finds each Cargo file that git tracks equal to its export.
    fs::write(
        ws.join("subrosa.toml"),
        read("subrosa.toml").replace("[policy]\n", "[policy]\nrequired = [\"fmt\"]\n"),
    )
    .unwrap();
    let (code, checked) = ci_records(&dir, &[], &["export", "obligation"]);
    let fresh: Vec<json::Json> = [
        "Cargo.lock",
        "Cargo.toml",
        "app/Cargo.toml",
        "cli/Cargo.toml",
        "rust-toolchain.toml",
    ]
    .iter()
    .map(|path| json::Json::parse(&format!(r#"{{"type":"export","file":"{path}","status":"fresh"}}"#)))
    .chain(
        ["fmt", "export"]
            .map(|name| json::Json::parse(&format!(r#"{{"type":"obligation","name":"{name}","status":"passed"}}"#))),
    )
    .collect();
    assert_eq!((code, checked), (Some(0), fresh));
    let home = dir.join("cargo-home");
    fs::create_dir_all(&home).unwrap();
    let probe = (cargo::consumer(&ws.join("fixtures/probe"), &home))
        .args(["metadata", "--format-version", "1", "--offline"])
        .output()
        .unwrap();
    assert!(probe.status.success(), "{}", String::from_utf8_lossy(&probe.stderr));
    let (code, _, stderr) = native(&dir, &["import"]);
    assert_eq!(
        (code, stderr.as_str()),
        (
            Some(1),
            "error[SR3001]: the workspace has a native manifest already, so nothing is written\n  \
             = note: the Cargo files are the export of `subrosa.toml`\n  = note: found `Cargo.toml`, `app/Cargo.toml`, \
             `cli/Cargo.toml`, `rust-toolchain.toml`\n  = help: edit `subrosa.toml`, then run `sr export`\n\
             Run `sr explain SR3001` for the explanation.\n"
        )
    );
}

/// Contract: after `sr import`, the first `sr test` runs each test that
/// `cargo test` runs. No SR1003 or SR1034 stops it. A replaced test is `filtered`, and the cases of its `ui` crate run
/// in its place. Each shape that converts is here:
/// - a test beside a plain test and a test of `#[cfg_attr(not(miri), test)]`;
/// - a test in an inline `#[cfg(test)] mod tests`;
/// - two tests of two names, one with a compile-fail case;
/// - a `#![cfg(not(miri))]` with a gate of a feature and `#[cfg_attr(miri, ignore)]`;
/// - an `#[ignore]`, and the `required-features` of the crate;
/// - a test crate that shares its name with the library (`foo`).
///
/// Two tests of one name under two conditions stay, with their patterns apart or shared. The test of the request runs.
/// The set of the ignored test is one SR5046 line. Catches a test that no longer runs, a `replaces` that names one of
/// two tests of a name, and a replacement that selects the wrong crate. Also catches a
/// key that the import writes and the load or the check refuses, a case of the wrong kind, and an ignored set that
/// is lost. Oracle: by hand, with the default feature `full`. `cargo test` runs `ui`, `plain`, and `runs` of
/// `ui`, and `tests::ui` of `modules`. It runs `one` and `two` of `two`, `ui` of `gated`, and `plain` of `ignored`, where it
/// ignores `ui`. It runs `ui` of `required`, of `same`, and of `apart`, and `ui` and `plain` of `foo`. The stand-in of
/// trybuild does nothing, so a kept test passes. A crate whose each test is replaced does not build, so it gives no
/// `case` record. The expected file of the compile-fail case is the rendering of rustc, by hand.
#[test]
fn the_first_test_after_an_import_runs_each_test_that_cargo_test_runs() {
    let dir = scratch::Scratch::new("trybuild").unwrap();
    let call = |name: &str, method: &str, pattern: &str| {
        format!(
            "#[test]\nfn {name}() {{\n    let t = trybuild::TestCases::new();\n    t.{method}(\"{pattern}\");\n}}\n"
        )
    };
    let test = |name: &str, pattern: &str| call(name, "pass", pattern);
    let trybuild = "trybuild = { path = \"../../vendor/trybuild\" }\n";
    let a = format!(
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
         [features]\ndefault = [\"full\"]\nfull = []\n\n[dev-dependencies]\n{trybuild}\n\
         [[test]]\nname = \"required\"\nrequired-features = [\"full\"]\n"
    );
    let foo = format!(
        "[package]\nname = \"foo\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
         [lib]\ndoctest = false\n\n[[test]]\nname = \"foo\"\npath = \"tests/it.rs\"\n\n[dev-dependencies]\n{trybuild}"
    );
    let gates = |full: &str, core: &str| {
        format!(
            "#[cfg(feature = \"full\")]\n{}\n#[cfg(not(feature = \"full\"))]\n{}",
            test("ui", full),
            test("ui", core)
        )
    };
    let files = [
        (
            "ws/Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"foo\"]\nresolver = \"2\"\n".to_owned(),
        ),
        (
            "ws/rust-toolchain.toml",
            format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel()),
        ),
        ("ws/a/Cargo.toml", a),
        ("ws/a/src/lib.rs", String::new()),
        (
            "ws/a/tests/ui.rs",
            format!(
                "{}\n#[test]\nfn plain() {{}}\n\n#[cfg_attr(not(miri), test)]\nfn runs() {{}}\n",
                test("ui", "tests/ui/*.rs")
            ),
        ),
        (
            "ws/a/tests/modules.rs",
            format!("#[cfg(test)]\nmod tests {{\n{}}}\n", test("ui", "tests/modules/*.rs")),
        ),
        (
            "ws/a/tests/two.rs",
            format!(
                "{}\n{}",
                test("one", "tests/one/*.rs"),
                call("two", "compile_fail", "tests/two/*.rs")
            ),
        ),
        (
            "ws/a/tests/gated.rs",
            format!(
                "#![cfg(not(miri))]\n\n#[cfg(feature = \"full\")]\n#[cfg_attr(miri, ignore)]\n{}",
                test("ui", "tests/gated/*.rs")
            ),
        ),
        (
            "ws/a/tests/ignored.rs",
            format!(
                "#[ignore]\n{}\n#[test]\nfn plain() {{}}\n",
                test("ui", "tests/ignored/*.rs")
            ),
        ),
        ("ws/a/tests/required.rs", test("ui", "tests/required/*.rs")),
        ("ws/a/tests/same.rs", gates("tests/same/*.rs", "tests/same/*.rs")),
        (
            "ws/a/tests/apart.rs",
            gates("tests/apart/full/*.rs", "tests/apart/core/*.rs"),
        ),
        ("ws/foo/Cargo.toml", foo),
        ("ws/foo/src/lib.rs", String::new()),
        (
            "ws/foo/tests/it.rs",
            format!("{}\n#[test]\nfn plain() {{}}\n", test("ui", "tests/pass/*.rs")),
        ),
        (
            "vendor/trybuild/Cargo.toml",
            "[package]\nname = \"trybuild\"\nversion = \"1.0.0\"\nedition = \"2021\"\n".to_owned(),
        ),
        (
            "vendor/trybuild/src/lib.rs",
            "pub struct TestCases;\n\nimpl TestCases {\n    pub fn new() -> Self {\n        Self\n    }\n\n    \
             pub fn pass(&self, _: &str) {}\n\n    pub fn compile_fail(&self, _: &str) {}\n}\n"
                .to_owned(),
        ),
    ];
    let cases = [
        "ui",
        "modules",
        "one",
        "gated",
        "ignored",
        "required",
        "same",
        "apart/full",
        "apart/core",
    ];
    let cases = (cases.iter()).map(|case| (format!("ws/a/tests/{case}/a.rs"), "fn main() {}\n".to_owned()));
    let pass = ("ws/foo/tests/pass/a.rs".to_owned(), "fn main() {}\n".to_owned());
    let fail = "error[E0308]: mismatched types\n --> tests/two/a.rs:2:17\n  |\n2 |     let _: () = 1;\n  \
                |            --   ^ expected `()`, found integer\n  |            |\n  |            expected due to this\n";
    let fail = [
        ("ws/a/tests/two/a.rs", "fn main() {\n    let _: () = 1;\n}\n"),
        ("ws/a/tests/two/a.stderr", fail),
    ]
    .map(|(path, text)| (path.to_owned(), text.to_owned()));
    for (path, text) in files
        .into_iter()
        .map(|(path, text)| (path.to_owned(), text))
        .chain(cases)
        .chain([pass])
        .chain(fail)
    {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let (code, _, stderr) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{stderr}");
    let (code, stdout, stderr) = native(&dir, &["--format", "json", "test"]);
    let records: Vec<json::Json> = stdout.lines().map(json::Json::parse).collect();
    let of = |kind: &'static str| (records.iter()).filter(move |record| record.get("type").text() == kind);
    let mut cases: Vec<String> = of("case")
        .map(|case| ["crate", "name", "outcome"].map(|key| case.get(key).text()).join(" "))
        .collect();
    cases.sort();
    let errors: Vec<&str> = of("diagnostic")
        .filter(|diagnostic| diagnostic.get("severity").text() == "error")
        .map(|diagnostic| diagnostic.get("code").text())
        .collect();
    let ignored: Vec<&str> = of("diagnostic")
        .filter(|diagnostic| diagnostic.get("code").text() == "SR5046")
        .map(|diagnostic| diagnostic.get("message").text())
        .collect();
    let mut expected = [
        "ui ui filtered",
        "ui plain passed",
        "ui runs passed",
        "ui-ui tests/ui/a.rs passed",
        "modules-ui tests/modules/a.rs passed",
        "two-ui tests/one/a.rs passed",
        "two-ui-2 tests/two/a.rs passed",
        "gated-ui tests/gated/a.rs passed",
        "ignored ui filtered",
        "ignored plain passed",
        "required-ui tests/required/a.rs passed",
        "same ui passed",
        "apart ui passed",
        "foo ui filtered",
        "foo plain passed",
        "foo-ui tests/pass/a.rs passed",
    ];
    expected.sort_unstable();
    assert_eq!(
        (code, cases, errors, ignored),
        (
            Some(0),
            expected.map(str::to_owned).to_vec(),
            Vec::<&str>::new(),
            vec!["the case of the ui crate `ignored-ui` of `a` did not build or run"]
        ),
        "{stderr}"
    );
}

/// Contract (and Comments, rule 6): with both forms of the toolchain file,
/// rustup reads `rust-toolchain`, and so does the import. The export writes `rust-toolchain.toml` over the other form, and
/// removes `rust-toolchain`. So the import carries each comment of the form that rustup does not read into the root
/// `subrosa.toml`. None of its items has a native line, so its comments go to the end of the file, each block after a
/// line that names its item. Catches the comments of a file that the export writes over and that the import did not
/// read, a `rust-toolchain` that stays beside the export, which rustup reads first, and an end comment of `Cargo.toml`
/// that the blocks of the other file split from its file. Oracle: the files by hand from the comment rules of
/// `Text::commented` and from the files of the export.
#[test]
fn an_import_keeps_the_comments_of_the_toolchain_file_that_rustup_does_not_read() {
    let dir = scratch::Scratch::new("shadowed").unwrap();
    let pin = pinned::channel();
    let files = [
        (
            "Cargo.toml",
            "[package]\nname = \"one\"\nversion = \"0.1.0\"\nedition = \"2021\"\n# Keep this package small.\n"
                .to_owned(),
        ),
        ("src/lib.rs", String::new()),
        ("rust-toolchain", format!("{pin}\n")),
        (
            "rust-toolchain.toml",
            "# The toolchain of the docs.\n[toolchain]\nchannel = \"1.80.0\" # An old release.\n# The end.\n"
                .to_owned(),
        ),
    ];
    write_files(&dir.join("ws"), &files);
    let (code, stdout, stderr) = native(&dir, &["import", "--format", "json"]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""), "{stdout}");
    let report = json::Json::parse(stdout.lines().last().unwrap());
    let ws = dir.join("ws");
    let manifest = fs::read_to_string(ws.join("subrosa.toml")).unwrap();
    let end = "\nedition = \"2021\"\npublish = true\n# Keep this package small.\n# rust-toolchain.toml: toolchain\n# The toolchain of the docs.\n\
               # rust-toolchain.toml: toolchain.channel\n# An old release.\n# The end.\n";
    let toolchain = format!(
        "# sr export writes this file from subrosa.toml. Edit subrosa.toml, then run sr export.\n[toolchain]\n\
         channel = \"{pin}\"\n"
    );
    assert_eq!(
        (
            report.get("exported").texts(),
            manifest.ends_with(end),
            fs::read_to_string(ws.join("rust-toolchain.toml")).unwrap(),
            ws.join("rust-toolchain").exists()
        ),
        (vec!["Cargo.toml", "rust-toolchain.toml"], true, toolchain, false),
        "{manifest}"
    );
}

/// Contract: `sr import` writes no file that
/// is a symbolic link, and no file below a member directory that is a link: no native file, and no export of a Cargo
/// file that it read. SR1025 names the path, and the import writes nothing. The export holds `rust-toolchain.toml` only
/// with a channel. A linked one with no channel passes. Catches an import that replaces a linked `Cargo.lock` or
/// `rust-toolchain.toml` with its export, one that writes `subrosa.toml` and the export through a linked member into a
/// directory outside the root, one that refuses a link that it does not write, and a stop that hides what it wrote.
/// Oracle: the link, the bytes of its target, and the files outside the root, by hand.
#[cfg(unix)]
#[test]
fn an_import_writes_no_file_through_a_link() {
    let dir = scratch::Scratch::new("import-link").unwrap();
    let (ws, shared) = (dir.join("ws"), dir.join("shared"));
    let member = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    for (path, text) in [
        ("ws/Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        ("shared/a/Cargo.toml", member),
        ("shared/a/src/lib.rs", ""),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    std::os::unix::fs::symlink("../shared/a", ws.join("a")).unwrap();
    let (code, stderr) = bare(&dir, &[], &["import"]);
    assert_eq!(code, Some(1), "{stderr}");
    let refused = "error[SR1025]: the write of `a/subrosa.toml` names no file of the workspace: `a` is a link";
    assert!(stderr.contains(refused), "{stderr}");
    assert!(
        !shared.join("a/subrosa.toml").exists() && !ws.join("subrosa.toml").exists(),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(shared.join("a/Cargo.toml")).unwrap(), member);
    // A linked file keeps its link, and its target keeps its bytes.
    fs::remove_file(ws.join("a")).unwrap();
    fs::rename(shared.join("a"), ws.join("a")).unwrap();
    let lock = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n\
                [[package]]\nname = \"a\"\nversion = \"0.1.0\"\n";
    fs::write(shared.join("Cargo.lock"), lock).unwrap();
    std::os::unix::fs::symlink("../shared/Cargo.lock", ws.join("Cargo.lock")).unwrap();
    let (code, stderr) = bare(&dir, &[], &["import"]);
    assert_eq!(code, Some(1), "{stderr}");
    let refused = "error[SR1025]: the write of `Cargo.lock` names no file of the workspace: `Cargo.lock` is a link";
    assert!(stderr.contains(refused), "{stderr}");
    assert!(fs::symlink_metadata(ws.join("Cargo.lock")).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(shared.join("Cargo.lock")).unwrap(), lock);
    assert!(
        !ws.join("subrosa.toml").exists() && !ws.join("a/subrosa.toml").exists(),
        "{stderr}"
    );
    // The export holds `rust-toolchain.toml` only when it names a channel, so only then does the import refuse a linked
    // one, before any file is written.
    fs::remove_file(ws.join("Cargo.lock")).unwrap();
    std::os::unix::fs::symlink("../shared/rust-toolchain.toml", ws.join("rust-toolchain.toml")).unwrap();
    let channel = "[toolchain]\nchannel = \"1.90.0\"\n";
    fs::write(shared.join("rust-toolchain.toml"), channel).unwrap();
    let (code, stderr) = bare(&dir, &[], &["import"]);
    assert_eq!(code, Some(1), "{stderr}");
    let refused = "error[SR1025]: the write of `rust-toolchain.toml` names no file of the workspace: \
                   `rust-toolchain.toml` is a link\n  = help: replace the link with the file or the directory that it names\n";
    assert!(stderr.contains(refused), "{stderr}");
    assert_eq!(fs::read_to_string(shared.join("rust-toolchain.toml")).unwrap(), channel);
    assert_eq!(fs::read_to_string(ws.join("a/Cargo.toml")).unwrap(), member);
    for path in ["subrosa.toml", "a/subrosa.toml", "subrosa.lock"] {
        assert!(!ws.join(path).exists(), "{path}");
    }
    let path = "[toolchain]\npath = \"/opt/rust\"\n";
    fs::write(shared.join("rust-toolchain.toml"), path).unwrap();
    let (code, stderr) = bare(&dir, &[], &["import"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        fs::symlink_metadata(ws.join("rust-toolchain.toml"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(shared.join("rust-toolchain.toml")).unwrap(), path);
}

/// An unwritable export or journal stops the entire import with SR3007. Each existing file keeps its bytes.
/// An identical member manifest must keep its modification time. No new lock, root manifest or temporary file survives.
#[cfg(unix)]
#[test]
fn an_export_that_the_import_cannot_write_leaves_each_cargo_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch::Scratch::new("import-unwritten").unwrap();
    let ws = dir.join("ws");
    let team = [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\nauthors = [\"t\"]\n",
        ),
    ];
    fs::create_dir_all(ws.join("a/src")).unwrap();
    fs::write(ws.join("a/src/lib.rs"), "").unwrap();
    let restore = || {
        team.iter()
            .for_each(|(path, text)| fs::write(ws.join(path), text).unwrap())
    };
    restore();
    let (code, stderr) = bare(&dir, &[], &["import"]);
    assert_eq!(code, Some(0), "{stderr}");
    restore();
    for path in ["subrosa.toml", "subrosa.lock"] {
        fs::remove_file(ws.join(path)).unwrap();
    }
    let member = ws.join("a/subrosa.toml");
    let held = || {
        (
            fs::read(&member).unwrap(),
            fs::metadata(&member).unwrap().modified().unwrap(),
        )
    };
    let existing = held();
    let names = |at: &Path| {
        let mut names: Vec<String> = (fs::read_dir(at).unwrap())
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let before = (names(&ws), names(&ws.join("a")));
    fs::set_permissions(ws.join("a"), fs::Permissions::from_mode(0o555)).unwrap();
    let (code, stderr) = bare(&dir, &[], &["import"]);
    fs::set_permissions(ws.join("a"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code, Some(1), "{stderr}");
    // The root of the import is the real path of the scratch directory.
    assert!(
        stderr.contains("error[SR3007]: cannot write `")
            && stderr.contains("/ws/a/Cargo.toml`: Permission denied (os error 13)"),
        "{stderr}"
    );
    assert_eq!(held(), existing);
    for (path, text) in team {
        assert_eq!(fs::read_to_string(ws.join(path)).unwrap(), text);
    }
    assert_eq!((names(&ws), names(&ws.join("a"))), before);
    let state = (fs::read_dir(dir.join("store/state")).unwrap())
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_dir())
        .unwrap();
    let journals = state.join("edits-v1");
    assert_eq!(fs::read_dir(&journals).map_or(0, Iterator::count), 0);
    // The common journal cannot be written.
    fs::create_dir_all(&journals).unwrap();
    fs::set_permissions(&journals, fs::Permissions::from_mode(0o555)).unwrap();
    let (code, stderr) = bare(&dir, &[], &["import"]);
    fs::set_permissions(&journals, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code, Some(1), "{stderr}");
    assert!(
        stderr.contains("error[SR3007]: cannot write `")
            && stderr.contains("/store/state/")
            && stderr.contains("Permission denied (os error 13)"),
        "{stderr}"
    );
    assert_eq!(held(), existing);
    for (path, text) in team {
        assert_eq!(fs::read_to_string(ws.join(path)).unwrap(), text);
    }
    assert_eq!((names(&ws), names(&ws.join("a"))), before);
}

/// Contract: `sr import` writes the profile
/// `default` of `.config/nextest.toml` into the root `[test]`, at the end of the root manifest, with the test groups and
/// the overrides as groups: the groups of `threads` first, then `override-<i>`, so each key of a test comes from the
/// first entry that sets it, as in Nextest. Each other key gives its line, and each other profile gives one line. The
/// configurations of subrosa, rscrypto, and cargo-rail, which the owner keeps, give the exact `[test]` and lines, each
/// stand-in workspace with the Cargo targets that their filters name. So does a library of the crate types `cdylib` and
/// `staticlib`, which Nextest builds as one library with the name of its crate and the ID of its package. Catches a
/// group out of order, so that a test takes another timeout (`real_cargo_build_reuses_exact_outputs` takes 1200 from its
/// first entry, and 360 from a later one), a filter that takes other tests, a key with no line, and a profile with the
/// wrong command. Oracle: the tables of the import report and the reference of cargo-nextest 0.9.150 (`RustBinaryId` of
/// nextest-metadata 0.15.0 for the library), applied to the four files by hand.
#[test]
fn an_import_writes_the_default_profile_of_nextest_into_test() {
    let output = "subrosa prints a line for each test, and the output of each failed test";
    let version = "subrosa needs no release of Nextest, and keeps its results in its store";
    let leak = "SR5039 warns, and the test keeps its outcome";
    let one = "`sr test` has no flag for its `default-filter`: the filter gives 2 selectors, and the words of `sr test` \
               are one";
    let priority = "subrosa orders the tests by their recorded runs";
    let rsa = "package:rscrypto crate:rsa_wycheproof kind:test test:wycheproof";
    let rscrypto = format!(
        "\n[test]\ntimeout = 120\nslow = 30\n\n\
         [test.groups.override-3]\ntests = [\"package:rscrypto crate:rsa_public_key kind:test \
         test:generated_modern_private_key_outputs_verify_and_decrypt_with_external_oracles\"]\ntimeout = 480\nslow = 60\n\n\
         [test.groups.override-4]\ntests = [\"{rsa}_rsaes_pkcs1v15_3072_decrypt_vectors_match_expected_results\"]\n\
         timeout = 480\nslow = 60\n\n\
         [test.groups.override-5]\ntests = [\"{rsa}_oaep_mgf1sha1_vectors_are_rejected_by_sha2_mgf1sha2_profiles\", \
         \"{rsa}_pkcs1v15_sha2_sig_gen_vectors_match_expected_signatures\"]\ntimeout = 240\nslow = 60\n\n\
         [test.groups.override-6]\ntests = [\"{rsa}_oaep_sha2_decrypt_vectors_match_expected_results\"]\n\
         timeout = 240\nslow = 60\n\n\
         [test.groups.override-7]\ntests = [\"package:rscrypto crate:rscrypto kind:lib \
         test:auth::slhdsa::tests::acvp_signing_*s_deterministic test:auth::slhdsa::tests::acvp_signing_*s_hedged\", \
         \"package:rscrypto crate:rscrypto kind:lib test:auth::slhdsa::tests::acvp_key_generation_matches_all_cases\"]\n\
         timeout = 480\nslow = 60\n\n\
         [test.groups.override-8]\ntests = [\"package:rscrypto crate:slhdsa kind:test {}\"]\ntimeout = 480\nslow = 60\n",
        [
            "sha2_128s",
            "sha2_192s",
            "sha2_256s",
            "shake_128s",
            "shake_192s",
            "shake_256s"
        ]
        .map(|set| format!("test:{set}_matches_independent_implementations"))
        .join(" ")
    );
    let cache = "package:cargo-rail crate:cache kind:test";
    let fixture = "test_native_cache_fixture";
    let installation = "test_cache_installation";
    let cranelift =
        format!("{installation}::cranelift_emitted_library_reuse_binds_backend_bytes_and_preserves_assembly_bypass");
    let entries = [
        format!("{cache} test:{fixture}::windows_native_driver_bypass_preserves_cargo_workloads"),
        format!("test:{cranelift}"),
        format!("{cache} test:{fixture}::real_cargo_build_reuses_exact_outputs"),
        format!("{cache} test:*{fixture}::real_cargo_check_reuse* test:*{fixture}::real_cargo_test_targets_reuse*"),
        format!("{cache} test:*{fixture}::*"),
        format!("{cache} test:{installation}::direct_s3_remote_is_l2_only_and_falls_back_cold_on_corruption_or_outage"),
        format!("{cache} test:{installation}::setup_owned_remote_is_automatic_coordinated_and_removable"),
        format!(
            "{cache} {}",
            [
                "workspace_member_clippy_replays",
                "procedural_macro_consumers_reuse",
                "native_search_directories_bind",
                "cross_windows_link",
            ]
            .map(|name| format!("test:*{installation}::{name}_*"))
            .join(" ")
        ),
    ];
    let integration = [
        format!(
            "package:cargo-rail crate:integration kind:test {}",
            [
                "instrumentation",
                "release_cargo",
                "scale_fixture",
                "source_snapshot",
                "surface",
                "unify",
                "unused_detection",
                "undeclared_features",
            ]
            .map(|name| format!("test:*test_{name}*"))
            .join(" ")
        ),
        "test:*test_compiler_observation::stable_wrapper_authorizes_the_matched_driver_per_compilation_unit \
         test:*test_compiler_observation::stable_rustdoc_proxy_authorizes_generated_doctest_units"
            .to_owned(),
        "test:compiler::facts::tests::manufactured_driver_fragment_passes_the_stable_admission_boundary".to_owned(),
    ];
    let quoted = |tests: &[String]| {
        tests
            .iter()
            .map(|test| format!("\"{test}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let group = |number: usize, keys: &str| {
        format!(
            "\n[test.groups.override-{number}]\ntests = [\"{}\"]\n{keys}",
            entries[number - 1]
        )
    };
    let mut threads = entries.to_vec();
    threads.push(cache.to_owned());
    let rail = [
        "\n[test]\ntimeout = 120\nslow = 30\n".to_owned(),
        format!(
            "\n[test.groups.cache-subprocess]\ntests = [{}]\nthreads = 4\n",
            quoted(&threads)
        ),
        format!(
            "\n[test.groups.integration-subprocess]\ntests = [{}]\nthreads = 10\n",
            quoted(&integration)
        ),
        group(1, "cores = \"all\"\ntimeout = 360\nslow = 60\n"),
        group(2, "timeout = 300\nslow = 60\n"),
        group(3, "timeout = 1200\nslow = 60\n"),
        group(4, "timeout = 600\nslow = 60\n"),
        group(5, "timeout = 360\nslow = 60\n"),
        group(6, "timeout = 360\nslow = 60\n"),
        group(7, "timeout = 360\nslow = 60\n"),
        group(8, "timeout = 360\nslow = 60\n"),
        "\n[test.groups.override-11]\ntests = [\"test:test_instrumentation::unify_compiles_each_shared_dependency_unit_once\"]\n\
         cores = \"all\"\n"
            .to_owned(),
    ]
    .concat();
    let overrides = |code: &str, numbers: &[usize], key: &str, why: &str| -> Vec<String> {
        (numbers.iter())
            .map(|number| format!("{code} `profile.default.overrides.{number}.{key}`: {why}"))
            .collect()
    };
    let slow = "nextest warns of each test that runs for 60 s: set `slow = 60` in `[test]`";
    // The tests that an earlier revision of this repository ran one at a time.
    let leases = [
        "sr_bench_runs_each_bench_alone_after_the_build",
        "a_nested_sr_without_its_variable_uses_the_reservation_of_its_caller",
        "a_wait_for_the_machine_names_its_holder_and_outlives_the_service",
        "a_bench_that_waits_for_the_machine_stops_no_other_command",
        "a_client_that_took_over_admission_and_died_gives_back_its_row_and_its_slots",
        "a_command_whose_service_ends_before_its_welcome_reaches_the_next_one",
        "a_command_whose_service_ends_during_its_flush_handoff_reaches_the_next_one",
        "a_service_answers_a_flush_handoff_that_it_holds_or_whose_mark_is_gone",
    ]
    .map(|name| format!("test:{name}"));
    let lease = format!(
        "\n[test.groups.machine-lease]\ntests = [{}]\nthreads = 1\n",
        quoted(&leases)
    );
    let ffi = "\n[test.groups.override-1]\ntests = [\"package:my-ffi crate:my-ffi kind:cdylib\"]\nretries = 2\n\n\
               [test.groups.override-2]\ntests = [\"!crate:my-ffi\"]\nslow = 30\n";
    // A fixture: its name, the `[lib]` text of its package, its test crates, its `[test]` text, and its lines.
    type Case<'a> = (&'a str, &'a str, &'a [&'a str], String, Vec<String>);
    let cases: [Case<'_>; 4] = [
        (
            "subrosa",
            "",
            &[],
            lease,
            vec![
                format!("SR3008 `nextest-version`: {version}"),
                format!("SR3008 `profile.default.failure-output`: {output}"),
                "SR3009 `profile.default.fail-fast`: run `sr test --fail-fast`".to_owned(),
                format!("SR3009 `profile.default`: {slow}"),
                "SR3003 `profile.ci`: `sr test` has no flag for its `junit.report-skipped`".to_owned(),
            ],
        ),
        (
            "rscrypto",
            "",
            &[
                "aead_kernel_equivalence",
                "aes_gcm_aesni_tier",
                "rsa_public_key",
                "rsa_wycheproof",
                "slhdsa",
            ],
            rscrypto,
            vec![
                format!("SR3008 `nextest-version`: {version}"),
                format!("SR3008 `profile.default.status-level`: {output}"),
                format!("SR3008 `profile.default.failure-output`: {output}"),
                "SR3009 `profile.default.overrides.1.success-output`: run `sr test --no-capture`".to_owned(),
                "SR3009 `profile.default.overrides.2.success-output`: run `sr test --no-capture`".to_owned(),
                format!("SR3003 `profile.cross`: {one}"),
                format!("SR3003 `profile.cross-internal`: {one}"),
            ],
        ),
        (
            "cargo-rail",
            "",
            &["cache", "integration"],
            rail,
            [
                format!("SR3008 `nextest-version`: {version}"),
                format!("SR3008 `profile.default.status-level`: {output}"),
                format!("SR3008 `profile.default.failure-output`: {output}"),
                format!("SR3003 `profile.default.leak-timeout`: {leak}"),
                format!("SR3009 `profile.cranelift`: the profile `cranelift` of nextest is `sr test test:{cranelift}`"),
                "SR3003 `profile.slow-host`: `sr test` has no flag for its `slow-timeout` and `overrides`".to_owned(),
                "SR3003 `profile.cache-host`: `sr test` has no flag for its `overrides`".to_owned(),
            ]
            .into_iter()
            .chain(overrides("SR3003", &[4, 9], "leak-timeout", leak))
            .chain(overrides("SR3008", &[1, 2, 3, 4, 6, 7], "priority", priority))
            .collect(),
        ),
        (
            "my-ffi",
            "\n[lib]\ncrate-type = [\"cdylib\", \"staticlib\"]\n",
            &[],
            ffi.to_owned(),
            vec![format!(
                "SR3009 `profile.default`: nextest stops at the first failure: run `sr test --fail-fast` {slow}"
            )],
        ),
    ];
    for (name, lib, tests, expected, mut lines) in cases {
        let dir = scratch::Scratch::new(&format!("nextest-{name}")).unwrap();
        let ws = dir.join("ws");
        fs::create_dir_all(ws.join(".config")).unwrap();
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::create_dir_all(ws.join("tests")).unwrap();
        let package =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n{lib}");
        fs::write(ws.join("Cargo.toml"), package).unwrap();
        fs::write(ws.join("src/lib.rs"), "").unwrap();
        for test in tests {
            fs::write(ws.join("tests").join(format!("{test}.rs")), "").unwrap();
        }
        let config = crate::support::scratch::root().join(format!("tests/fixtures/nextest/{name}.toml"));
        fs::copy(config, ws.join(".config/nextest.toml")).unwrap();
        let (code, stdout, stderr) = native(&dir, &["import", "--format", "json"]);
        assert_eq!(code, Some(0), "{name}: {stdout}{stderr}");
        let manifest = fs::read_to_string(ws.join("subrosa.toml")).unwrap();
        let test = (manifest.find("\n[test"))
            .and_then(|at| manifest.get(at..))
            .unwrap_or_default();
        assert_eq!(test, expected, "{name}");
        let mut said: Vec<String> = (stdout.lines().map(json::Json::parse))
            .filter(|record| record.get("type").text() == "diagnostic")
            .filter_map(|record| {
                let message = record.get("message").text();
                let key = message
                    .strip_prefix(".config/nextest.toml: ")?
                    .strip_suffix(" is not imported as written")?;
                Some(format!(
                    "{} {key}: {}",
                    record.get("code").text(),
                    record.get("notes").texts().join(" ")
                ))
            })
            .collect();
        said.sort();
        lines.sort();
        assert_eq!(said, lines, "{name}");
    }
}

/// Contract: the import writes no export over the Cargo files of a package of
/// `cargo fuzz init` at `fuzz/` that is the root of its own workspace, because cargo-fuzz reads them. The export leaves
/// that package out of the Cargo workspace of the root, and `exclude` names its directory. The domain `fuzz` gives no
/// record to `Cargo.lock`, so its lock can bind another version of a compatibility line of the default domain.
///
/// The cases: the package beside a lone root package, and beside a root workspace that excludes it. Catches an export
/// over `fuzz/Cargo.toml` with no `[[bin]]`, and a root workspace that names the package or does not exclude it. Also
/// catches a record of the domain `fuzz` in `Cargo.lock`, and a SR3014 that stops the import. Oracle: the bytes of the
/// files of cargo-fuzz, the lock that Cargo writes for the root package, by hand, and `cargo metadata --no-deps
/// --offline` of the pinned Cargo at the root and in `fuzz/`.
#[test]
fn an_import_keeps_the_cargo_files_of_cargo_fuzz() {
    let line = |name: &str, version: &str, checksum: char, deps: &str| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            checksum.to_string().repeat(64)
        )
    };
    let arbitrary = r#"{"name":"arbitrary","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    let source = "source = \"registry+https://github.com/rust-lang/crates.io-index\"";
    let package = |name: &str, version: &str, checksum: Option<char>, deps: &[&str]| {
        let mut text = format!("\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n");
        if let Some(checksum) = checksum {
            writeln!(text, "{source}\nchecksum = \"{}\"", checksum.to_string().repeat(64)).unwrap();
        }
        if !deps.is_empty() {
            let deps: Vec<String> = deps.iter().map(|dep| format!(" \"{dep}\",\n")).collect();
            writeln!(text, "dependencies = [\n{}]", deps.concat()).unwrap();
        }
        text
    };
    let header =
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n";
    // The root binds `arbitrary` 1.3.0, and the lock of cargo-fuzz binds 1.4.1 of the same compatibility line.
    let root_lock = [
        header.to_owned(),
        package("arbitrary", "1.3.0", Some('1'), &[]),
        package("parser", "0.1.0", None, &["arbitrary"]),
    ]
    .concat();
    let fuzz_lock = [
        header.to_owned(),
        package("arbitrary", "1.4.1", Some('2'), &[]),
        package("libfuzzer-sys", "0.4.13", Some('3'), &["arbitrary"]),
        package("parser", "0.1.0", None, &["arbitrary"]),
        package("parser-fuzz", "0.0.0", None, &["libfuzzer-sys", "parser"]),
    ]
    .concat();
    let manifest = "[package]\nname = \"parser-fuzz\"\nversion = \"0.0.0\"\npublish = false\nedition = \"2024\"\n\n\
                    [package.metadata]\ncargo-fuzz = true\n\n[dependencies]\nlibfuzzer-sys = \"0.4\"\n\n\
                    [dependencies.parser]\npath = \"..\"\n\n\
                    [[bin]]\nname = \"fuzz_target_1\"\npath = \"fuzz_targets/fuzz_target_1.rs\"\ntest = false\n\
                    doc = false\nbench = false\n";
    let parser =
        "[package]\nname = \"parser\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\narbitrary = \"1\"\n";
    for (case, root) in [
        ("fuzz-lone", parser.to_owned()),
        (
            "fuzz-excluded",
            format!("{parser}\n[workspace]\nexclude = [\"fuzz\"]\n"),
        ),
    ] {
        let dir = scratch::Scratch::new(case).unwrap();
        let files = [
            ("ws/Cargo.toml", root),
            ("ws/Cargo.lock", root_lock.clone()),
            ("ws/src/lib.rs", String::new()),
            ("ws/fuzz/Cargo.toml", manifest.to_owned()),
            ("ws/fuzz/Cargo.lock", fuzz_lock.clone()),
            ("ws/fuzz/fuzz_targets/fuzz_target_1.rs", "#![no_main]\n".to_owned()),
            (
                "registry/config.json",
                r#"{"dl":"crates/{crate}-{version}.crate"}"#.to_owned(),
            ),
            (
                "registry/ar/bi/arbitrary",
                line("arbitrary", "1.3.0", '1', "") + &line("arbitrary", "1.4.1", '2', ""),
            ),
            (
                "registry/li/bf/libfuzzer-sys",
                line("libfuzzer-sys", "0.4.13", '3', arbitrary),
            ),
        ];
        write_files(&dir, &files);
        let (code, stdout, stderr) = native(&dir, &["import", "--format", "json"]);
        assert_eq!((code, stderr.as_str()), (Some(0), ""), "{case}: {stdout}");
        let records: Vec<json::Json> = stdout.lines().map(json::Json::parse).collect();
        let report = (records.iter())
            .find(|record| record.get("type").text() == "report")
            .unwrap();
        let ws = dir.join("ws");
        let read = |path: &str| fs::read_to_string(ws.join(path)).unwrap();
        let exported = read("Cargo.toml");
        let workspace = exported.split_once("\n[workspace]\n").map(|(_, workspace)| workspace);
        assert_eq!(
            (
                report.get("exported").texts(),
                read("fuzz/Cargo.toml"),
                read("fuzz/Cargo.lock"),
                read("Cargo.lock"),
                workspace.and_then(|text| text.split("\nresolver").next()),
            ),
            (
                vec!["Cargo.lock", "Cargo.toml"],
                manifest.to_owned(),
                fuzz_lock.clone(),
                root_lock.clone(),
                Some("members = []\nexclude = [\"fuzz\"]"),
            ),
            "{case}: {stdout}"
        );
        let home = dir.join("cargo-home");
        fs::create_dir_all(&home).unwrap();
        for at in [ws.clone(), ws.join("fuzz")] {
            let output =
                (cargo::consumer(&at, &home).args(["metadata", "--format-version", "1", "--no-deps", "--offline"]))
                    .output()
                    .unwrap();
            assert!(
                output.status.success(),
                "{case}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

/// Contract: `[profile.<name>.package."*"]` imports into
/// `[profile.<name>.packages."*"]`. Its settings reach each unit of each third-party package in both roles, before the
/// class tables, as Cargo gives `package."*"` before `build-override`. So a library that a build script and the program
/// both link compiles once, and a library of the build script alone takes the settings too. A member takes none, and
/// the table of a package wins over it. The export gives back the Cargo table. Catches the table imported into
/// `[profile.<name>.deps]` alone (two compiles of `shared`), a member that takes it, a table of a package that it
/// overrides, and an export that drops it. Oracle: the unit graph of the pinned Cargo for this fixture (`cargo build
/// --unit-graph`): one unit of `shared` at `opt-level = 3`, one of `tool` at `opt-level = 1`, and the build script and
/// the binary of `app` at `opt-level = 0`, by hand.
#[test]
fn the_table_of_each_third_party_package_reaches_its_host_units_as_in_cargo() {
    let dir = scratch::Scratch::new("third-party").unwrap();
    let package = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let table = "[profile.dev.package.\"*\"]\nopt-level = 3\n";
    let app = format!(
        "{}publish = false\n\n[dependencies]\nshared = {{ path = \"../shared\" }}\n\n\
         [build-dependencies]\nshared = {{ path = \"../shared\" }}\ntool = {{ path = \"../tool\" }}\n\n{table}\n\
         [profile.dev.package.tool]\nopt-level = 1\n",
        package("app")
    );
    let value = "pub fn value() -> u32 {\n    1\n}\n";
    let toolchain = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
    for (path, text) in [
        ("ws/Cargo.toml", app.as_str()),
        ("ws/rust-toolchain.toml", &toolchain),
        (
            "ws/build.rs",
            "fn main() {\n    println!(\"cargo::rustc-env=SHARED={}\", shared::value() + tool::value());\n}\n",
        ),
        (
            "ws/src/main.rs",
            "fn main() {\n    println!(\"{} {}\", env!(\"SHARED\"), shared::value());\n}\n",
        ),
        ("shared/Cargo.toml", &package("shared")),
        ("shared/src/lib.rs", value),
        ("tool/Cargo.toml", &package("tool")),
        ("tool/src/lib.rs", value),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    let (code, _, stderr) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{stderr}");
    // The import writes the export over `Cargo.toml`.
    let exported = fs::read_to_string(dir.join("ws/Cargo.toml")).unwrap();
    assert!(exported.contains(&format!("\n{table}")), "{exported}");
    let (code, stdout, stderr) = native(&dir, &["build", "--plan", "--format", "json"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let records: Vec<json::Json> = stdout.lines().map(json::Json::parse).collect();
    let of = |kind: &'static str| (records.iter()).filter(move |record| record.get("type").text() == kind);
    // The package of each distinct compile (`-C metadata`), with its `opt-level`.
    let mut compiles: Vec<(&str, &str, &str)> = (of("action"))
        .filter(|action| action.get("run") == &json::Json::Bool(false))
        .map(|action| {
            let unit = of("unit").find(|unit| unit.get("index") == action.get("unit")).unwrap();
            let args = action.get("args").items();
            let value = |prefix: &str| (args.iter()).find_map(|arg| arg.text().strip_prefix(prefix)).unwrap();
            (unit.get("package").text(), value("metadata="), value("opt-level="))
        })
        .collect();
    compiles.sort_unstable();
    compiles.dedup();
    let compiles: Vec<(&str, &str)> = compiles.iter().map(|&(package, _, opt)| (package, opt)).collect();
    assert_eq!(compiles, [("app", "0"), ("app", "0"), ("shared", "3"), ("tool", "1")]);
}

/// An optimized development build preserves explicit LTO-off and keeps separate incremental state for a workspace build dependency.
/// The exported Cargo profile preserves the difference between disabling local LTO and selecting the compiler default.
#[test]
fn a_workspace_build_dependency_keeps_its_incremental_state_and_explicit_lto() {
    let scratch = scratch::Scratch::new("host-incremental").unwrap();
    let pin = format!("[toolchain]\nchannel = \"{}\"\n", pinned::channel());
    for (setting, explicit) in [("\"off\"", true), ("false", false)] {
        let dir = scratch.join(if explicit { "disabled" } else { "default" });
        let manifest = format!(
            "[workspace]\nmembers=['helper']\nresolver='3'\n[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n\
             [dependencies]\nhelper={{path='helper'}}\n[build-dependencies]\nhelper={{path='helper'}}\n\
             [profile.dev]\nopt-level=1\nlto={setting}\n"
        );
        write_files(
            &dir,
            &[
                ("ws/Cargo.toml", manifest.as_str()),
                ("ws/rust-toolchain.toml", &pin),
                ("ws/src/lib.rs", "pub fn value() -> u8 { helper::value() }"),
                (
                    "ws/build.rs",
                    "fn main() { println!(\"cargo::rustc-env=VALUE={}\", helper::value()); }",
                ),
                (
                    "ws/helper/Cargo.toml",
                    "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
                ),
                ("ws/helper/src/lib.rs", "pub fn value() -> u8 { 1 }"),
            ],
        );
        let (code, stdout, stderr) = native(&dir, &["build", "--plan", "--format", "json"]);
        assert_eq!(code, Some(0), "{stdout}{stderr}");
        let rows: Vec<_> = stdout.lines().map(json::Json::parse).collect();
        let mut flags = Vec::new();
        for unit in rows
            .iter()
            .filter(|row| row.get("type").text() == "unit" && row.get("crate").text() == "helper")
        {
            let action = rows
                .iter()
                .find(|row| row.get("type").text() == "action" && row.get("unit") == unit.get("index"))
                .unwrap();
            let args = action.get("args").texts();
            flags.push((
                unit.get("role").text(),
                args.contains(&"incremental={incremental}"),
                args.contains(&"lto=off"),
            ));
        }
        flags.sort_unstable();
        assert_eq!(flags, [("host", true, false), ("target", true, explicit)], "{stdout}");
        let (code, _, stderr) = native(&dir, &["import"]);
        assert_eq!(code, Some(0), "{stderr}");
        let exported = fs::read_to_string(dir.join("ws/Cargo.toml")).unwrap();
        let dev = exported
            .split_once("[profile.dev]\n")
            .unwrap()
            .1
            .split("\n[")
            .next()
            .unwrap();
        assert!(dev.lines().any(|line| line == format!("lto = {setting}")), "{dev}");
    }
}

/// A fresh checkout exports the updated Cargo-only optional edge without changing the native build graph.
/// Full metadata includes the optional package that the native build omits. Stock Cargo supplies the expected lock and graph.
#[test]
fn an_export_resolves_the_new_versions_cargo_only_edge() {
    let dir = scratch::Scratch::new("cargo-return").unwrap();
    let ws = dir.join("ws");
    let oracle = dir.join("oracle");
    let local = dir.join("local");
    let home = dir.join("cargo-home");
    let fixture = crate::support::scratch::root().join("tests/fixtures/cargo-round-trip");
    copy(&fixture, &dir.join("registry"));
    for prefix in ["pa", "ol", "ne"] {
        copy(&fixture.join(prefix), &local.join("index").join(prefix));
    }
    copy(&fixture.join("crates"), &local);
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.toml"),
        format!(
            "[source.crates-io]\nreplace-with='local'\n[source.local]\nlocal-registry='{}'\n",
            local.display()
        ),
    )
    .unwrap();
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname='fixture'\nversion='1.0.0'\nedition='2021'\n[dependencies]\nparent='1'\n",
    )
    .unwrap();
    fs::write(
        ws.join("src/lib.rs"),
        "pub fn answer() -> u8 { parent::answer() }\n#[test] fn answer_is_42() { assert_eq!(answer(), 42); }\n",
    )
    .unwrap();
    fs::write(
        ws.join("rust-toolchain.toml"),
        format!("[toolchain]\nchannel='{}'\n", pinned::channel()),
    )
    .unwrap();
    let cargo = |root: &Path, args: &[&str]| {
        let output = cargo::consumer(root, &home)
            .args(args)
            .arg("--offline")
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "cargo {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    cargo(&ws, &["generate-lockfile"]);
    cargo(&ws, &["update", "-p", "parent", "--precise", "1.0.0"]);
    let original = fs::read(ws.join("Cargo.lock")).unwrap();
    copy(&ws, &oracle);
    cargo(&oracle, &["update", "-p", "parent", "--precise", "1.1.0"]);
    let expected = fs::read(oracle.join("Cargo.lock")).unwrap();
    let native = |root: &Path, at, args: &[&str]| {
        let (code, _, error) = native_in(root, at, args);
        assert_eq!(code, Some(0), "sr {args:?}: {error}");
    };
    native(&dir, "ws", &["import"]);
    assert_eq!(fs::read(ws.join("Cargo.lock")).unwrap(), original);
    native(&dir, "ws", &["update", "parent", "--precise", "1.1.0"]);
    let native_lock = fs::read_to_string(ws.join("subrosa.lock")).unwrap();
    assert!(!native_lock.contains("newer") && !native_lock.contains("older"));
    git::run(&ws, &["init", "--quiet"]);
    git::run(
        &ws,
        &[
            "add",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            "src",
            "subrosa.toml",
            "subrosa.lock",
        ],
    );
    git::run(&ws, &["commit", "--quiet", "-m", "Fixture"]);
    let clean = dir.join("clean");
    fs::create_dir(&clean).unwrap();
    copy(&fixture, &clean.join("registry"));
    git::run(&clean, &["clone", "--quiet", "--no-local", "../ws", "fresh"]);
    let fresh = clean.join("fresh");
    native(&clean, "fresh", &["export"]);
    assert_eq!(fs::read(fresh.join("Cargo.lock")).unwrap(), expected);
    let args = ["metadata", "--format-version", "1", "--locked"];
    let stock = cargo(&fresh, &args);
    let home = clean.join("home");
    let config = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        home.clone()
    };
    let config = config.join("subrosa");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        format!("[toolchains]\n{} = '{}'\n", pinned::channel(), pinned::sysroot()),
    )
    .unwrap();
    let mut command = Command::new(crate::support::executable());
    host(&mut command);
    let output = command
        .current_dir(&fresh)
        .env("HOME", &home)
        .env("APPDATA", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("SUBROSA_STORE", clean.join("store"))
        .env("SUBROSA_INDEX", clean.join("registry"))
        .arg("cargo")
        .args(args)
        .arg("--offline")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let features = |text: &str| {
        let metadata = json::Json::parse(text);
        let nodes = metadata.get("resolve").get("nodes").items();
        let newer = nodes
            .iter()
            .find(|node| node.get("id").text().ends_with("#newer@1.0.0"))
            .unwrap();
        newer.get("features").texts().join(",")
    };
    assert_eq!(features(&String::from_utf8(output.stdout).unwrap()), features(&stock));
    native(&clean, "fresh", &["fetch", "--locked"]);
    native(&clean, "fresh", &["export"]);
    assert_eq!(fs::read(fresh.join("Cargo.lock")).unwrap(), expected);
    cargo(&fresh, &["metadata", "--format-version", "1", "--locked"]);
    cargo(&fresh, &["build", "--locked"]);
    assert!(
        cargo(&fresh, &["test", "--locked"])
            .lines()
            .any(|line| line == "test answer_is_42 ... ok")
    );
    git::run(&fresh, &["add", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml"]);
    native(&clean, "fresh", &["export", "--check"]);
    assert_eq!(git::run(&fresh, &["diff", "--name-only"]), "");
}

/// Contract (first-use spec, "The toolchain on the machine"): with no pinned release, `sr import` records the stable
/// release that rustup selects for Cargo at the root, under the channel `stable`, when that release meets each
/// `rust-version`. rustup takes `RUSTUP_TOOLCHAIN`, then a directory override, then a toolchain file, then its default.
/// A toolchain file of the channel `stable` takes the stable release that rustup holds. Otherwise the import records the
/// newest stable release, as before. Only a sysroot below `toolchains` of the home of rustup, with the channel manifest
/// of rustup, runs: a `path` of a toolchain file runs no program. A channel manifest of the dist that names another
/// release than the sysroot gives no record of that release. Catches an import that records the newest stable release,
/// so a first build downloads a toolchain that rustup already holds, a record under the name of the release, which
/// `sr update` would not move, a release below a `rust-version`, a pin of `stable` that skips rustup, an import that
/// runs the `rustc` of a path or of a channel that leaves the home of rustup, and a record of a manifest of another
/// release. Oracle:
/// the fixture dist with added `1.98.0` and `1.97.0` manifests, their SHA-256, the toolchains of the fixture home of
/// rustup, and the file that the program of the `path` writes when it runs.
#[cfg(unix)]
#[test]
fn an_import_records_the_stable_release_that_rustup_selects() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch::Scratch::new("rustup-release").unwrap();
    let triple = &*support::host();
    // The fixture dist with two older stable releases.
    let dist = dir.join("dist");
    fs::create_dir_all(&dist).unwrap();
    for entry in fs::read_dir(fixture_dist()).unwrap().flatten() {
        if entry.path().is_file() {
            fs::copy(entry.path(), dist.join(entry.file_name())).unwrap();
        }
    }
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let older = |release: &str, commit: &str| {
        fs::read_to_string(fixture_dist().join("channel-rust-stable.toml"))
            .unwrap()
            .replace("1.99.1 (58cf8f9c3", &format!("{release} ({}", commit.get(..9).unwrap()))
            .replace("58cf8f9c35b355199727627d07ae34a4e2846d67", commit)
    };
    let publish = |file: &str, text: &str| {
        let digest = subrosa::digest::Sha256::of(text.as_bytes()).hex();
        let digest = digest.digits(64).to_owned();
        fs::write(dist.join(file), text).unwrap();
        fs::write(dist.join(format!("{file}.sha256")), format!("{digest}  {file}\n")).unwrap();
        digest
    };
    let digest = publish("channel-rust-1.98.0.toml", &older("1.98.0", commit));
    // A home of rustup with the sysroots of `1.98.0` and of `stable`, each of the release 1.98.0.
    let rustup = dir.join("rustup");
    let sysroot = |dir: &Path, marker: Option<&Path>| {
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("lib/rustlib")).unwrap();
        fs::write(
            dir.join("lib/rustlib/multirust-channel-manifest.toml"),
            "manifest-version = \"2\"\n",
        )
        .unwrap();
        let touch = marker
            .map(|marker| format!("touch '{}'\n", marker.display()))
            .unwrap_or_default();
        let script = format!(
            "#!/bin/sh\n{touch}[ \"$1\" = -vV ] && printf '%s' 'rustc 1.98.0 (012345678 2026-10-14)\nbinary: rustc\n\
             commit-hash: {commit}\ncommit-date: 2026-10-14\nhost: {triple}\nrelease: 1.98.0\nLLVM version: 21.1.1\n'\n"
        );
        fs::write(dir.join("bin/rustc"), script).unwrap();
        fs::set_permissions(dir.join("bin/rustc"), fs::Permissions::from_mode(0o755)).unwrap();
    };
    sysroot(&rustup.join(format!("toolchains/1.98.0-{triple}")), None);
    sysroot(&rustup.join(format!("toolchains/stable-{triple}")), None);
    let settings = |text: &str| fs::write(rustup.join("settings.toml"), text).unwrap();
    let default = format!("default_toolchain = \"1.98.0-{triple}\"\n");
    settings(&default);
    let import = |name: &str, rust_version: &str, file: &str, env: &[(&str, &str)]| {
        let ws = dir.join(name);
        fs::create_dir_all(ws.join("src")).unwrap();
        let manifest = format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{rust_version}");
        fs::write(ws.join("Cargo.toml"), manifest).unwrap();
        fs::write(ws.join("src/lib.rs"), "").unwrap();
        if !file.is_empty() {
            fs::write(ws.join("rust-toolchain.toml"), file).unwrap();
        }
        let store = format!("store={}", dir.join(format!("store-{name}")).display());
        let dist = format!("dist={}", dist.display());
        let mut command = Command::new(crate::support::executable());
        for key in ["index=", &store, &dist] {
            command.args(["--set", key]);
        }
        command.arg("import").current_dir(&ws);
        host(&mut command);
        let output = command
            .env("RUSTUP_HOME", &rustup)
            .envs(env.iter().copied())
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let lock = fs::read_to_string(ws.join("subrosa.lock")).unwrap();
        let (_, record) = lock.split_once("[toolchain.build]").unwrap();
        format!("[toolchain.build]{}", record.split("\n\n").next().unwrap())
    };
    let record = |release: &str, date: &str, commit: &str, manifest: &str| {
        format!(
            "[toolchain.build]\nchannel = \"stable\"\nrelease = \"{release}\"\ndate = \"{date}\"\ncommit = \
             \"{commit}\"\nmanifest = \"sha256:{manifest}\""
        )
    };
    let held = record("1.98.0", "2026-10-15", commit, &digest);
    let newest = fs::read_to_string(fixture_dist().join("channel-rust-stable.toml.sha256")).unwrap();
    let newest = newest.split_whitespace().next().unwrap();
    let newest = record(
        "1.99.1",
        "2026-10-15",
        "58cf8f9c35b355199727627d07ae34a4e2846d67",
        newest,
    );
    assert_eq!(import("served", "", "", &[]), held);
    assert_eq!(import("below", "rust-version = \"1.99\"\n", "", &[]), newest);
    // `RUSTUP_TOOLCHAIN` and then a directory override come before the default, which names no toolchain here.
    settings(&format!("default_toolchain = \"none-{triple}\"\n"));
    assert_eq!(import("unset", "", "", &[]), newest);
    assert_eq!(import("variable", "", "", &[("RUSTUP_TOOLCHAIN", "1.98.0")]), held);
    // `rustup override set` keys the override by the canonical path of the directory, which differs from the path of the
    // scratch where a link leads to it, as `/var` to `/private/var` on macOS.
    let over = dir.join("override");
    fs::create_dir_all(&over).unwrap();
    let over = fs::canonicalize(&over).unwrap();
    settings(&format!(
        "default_toolchain = \"none-{triple}\"\n\n[overrides]\n\"{}\" = \"1.98.0-{triple}\"\n",
        over.display()
    ));
    assert_eq!(import("override", "", "", &[]), held);
    // A toolchain file of the channel `stable` takes the stable release of rustup. A minor channel keeps its pin.
    settings(&format!("default_toolchain = \"none-{triple}\"\n"));
    assert_eq!(import("stable", "", "[toolchain]\nchannel = \"stable\"\n", &[]), held);
    // A `path` of a toolchain file names a sysroot outside the home of rustup, and its `rustc` does not run.
    let ran = dir.join("ran");
    let elsewhere = dir.join("elsewhere");
    sysroot(&elsewhere, Some(&ran));
    let file = format!("[toolchain]\npath = \"{}\"\n", elsewhere.display());
    assert_eq!(import("path", "", &file, &[]), newest);
    assert!(!ran.exists());
    // So does a channel of a toolchain file above the root that leaves `toolchains` of the home of rustup.
    fs::write(
        dir.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"../../elsewhere\"\n",
    )
    .unwrap();
    assert_eq!(import("parent", "", "", &[]), newest);
    assert!(!ran.exists());
    fs::remove_file(dir.join("rust-toolchain.toml")).unwrap();
    // A channel manifest of `1.98.0` that names 1.97.0 gives no record of the release that rustup holds.
    settings(&default);
    publish(
        "channel-rust-1.98.0.toml",
        &older("1.97.0", "fedcba9876543210fedcba9876543210fedcba98"),
    );
    assert_eq!(import("named", "", "", &[]), newest);
}

/// Contract: with a home of rustup that holds the release that the import records, `sr import` and
/// then `sr --offline build` build the project with the sysroot of rustup. The store holds the channel manifest of the
/// record, and no component and no sysroot. Catches a
/// first build that installs or downloads a toolchain that rustup holds, and an import that records another release.
/// Oracle: the release 1.99.1 and the commit of the fixture dist, which the `rustc -vV` of the fixture sysroot names.
/// That `rustc` runs the compiler of the tests for each other command, and the program prints what its source says.
#[cfg(unix)]
#[test]
fn an_import_builds_offline_with_the_sysroot_of_rustup() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch::Scratch::new("rustup-build").unwrap();
    let triple = &*support::host();
    // The stable sysroot of a home of rustup: its `rustc -vV` names the stable release of the fixture dist.
    let rustup = dir.join("rustup");
    let sysroot = rustup.join(format!("toolchains/stable-{triple}"));
    let rustlib = sysroot.join("lib/rustlib");
    let library = rustlib.join(triple).join("lib");
    fs::create_dir_all(sysroot.join("bin")).unwrap();
    fs::create_dir_all(&library).unwrap();
    fs::write(library.join("libcore-none.rlib"), "").unwrap();
    fs::write(
        rustlib.join("multirust-channel-manifest.toml"),
        "manifest-version = \"2\"\n",
    )
    .unwrap();
    fs::write(
        rustlib.join("components"),
        format!("rustc-{triple}\ncargo-{triple}\nrust-std-{triple}\n"),
    )
    .unwrap();
    let real = Path::new(pinned::sysroot()).join("bin/rustc");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = -vV ]; then printf '%s' 'rustc 1.99.1 (58cf8f9c3 2026-10-15)\nbinary: rustc\n\
         commit-hash: 58cf8f9c35b355199727627d07ae34a4e2846d67\ncommit-date: 2026-10-15\nhost: {triple}\nrelease: \
         1.99.1\nLLVM version: 21.1.1\n'; else exec '{}' \"$@\"; fi\n",
        real.display()
    );
    fs::write(sysroot.join("bin/rustc"), script).unwrap();
    fs::set_permissions(sysroot.join("bin/rustc"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        rustup.join("settings.toml"),
        format!("default_toolchain = \"stable-{triple}\"\n"),
    )
    .unwrap();
    let ws = dir.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(ws.join("src/main.rs"), "fn main() {\n    println!(\"built\");\n}\n").unwrap();
    // The fixture dist names its stable release by its number too, as the dist does.
    let dist = dir.join("dist");
    fs::create_dir_all(&dist).unwrap();
    for entry in fs::read_dir(fixture_dist()).unwrap().flatten() {
        if entry.path().is_file() {
            fs::copy(entry.path(), dist.join(entry.file_name())).unwrap();
        }
    }
    let stable = fs::read_to_string(dist.join("channel-rust-stable.toml.sha256")).unwrap();
    fs::copy(
        dist.join("channel-rust-stable.toml"),
        dist.join("channel-rust-1.99.1.toml"),
    )
    .unwrap();
    let listed = stable.replace("channel-rust-stable.toml", "channel-rust-1.99.1.toml");
    fs::write(dist.join("channel-rust-1.99.1.toml.sha256"), listed).unwrap();
    let store = dir.join("store");
    let sr = |args: &[&str]| {
        let mut command = Command::new(crate::support::executable());
        let keys = [
            "index=".to_owned(),
            format!("store={}", store.display()),
            format!("dist={}", dist.display()),
        ];
        for key in &keys {
            command.args(["--set", key]);
        }
        command.args(args).current_dir(&ws);
        host(&mut command);
        let output = command.env("RUSTUP_HOME", &rustup).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    sr(&["import"]);
    let lock = fs::read_to_string(ws.join("subrosa.lock")).unwrap();
    assert!(
        lock.contains("[toolchain.build]\nchannel = \"stable\"\nrelease = \"1.99.1\"\n"),
        "{lock}"
    );
    sr(&["--offline", "build"]);
    // The store keeps the channel manifest of the record, and no component or sysroot.
    let kept: Vec<_> = fs::read_dir(store.join("toolchains-v1"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(kept, ["manifests"]);
    let ran = Command::new(ws.join("target/debug/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "built\n");
}

/// The workspace `ws` of `dir` with the members of `members` (name, version, `[dependencies]`) and the root `extra`
/// text, and the Cargo home `home` whose crates.io is the local registry of the export-edge fixture. Cargo writes its
/// `Cargo.lock`, which is the oracle of the export.
fn export_edges(
    dir: &Path,
    members: &[(&str, &str, &str)],
    extra: &str,
) -> (std::path::PathBuf, std::path::PathBuf, Vec<u8>) {
    let (ws, local, home) = (dir.join("ws"), dir.join("local"), dir.join("cargo-home"));
    let fixture = crate::support::scratch::root().join("tests/fixtures/export-edges");
    copy(&fixture, &dir.join("registry"));
    for prefix in ["us", "mu", "wi", "ho", "br", "po"] {
        copy(&fixture.join(prefix), &local.join("index").join(prefix));
    }
    copy(&fixture.join("crates"), &local);
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.toml"),
        format!(
            "[source.crates-io]\nreplace-with='local'\n[source.local]\nlocal-registry='{}'\n",
            local.display()
        ),
    )
    .unwrap();
    let names: Vec<String> = members.iter().map(|(name, ..)| format!("\"{name}\"")).collect();
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("Cargo.toml"),
        format!(
            "[workspace]\nmembers = [{}]\nresolver = \"2\"\n{extra}",
            names.join(", ")
        ),
    )
    .unwrap();
    for (name, version, deps) in members {
        fs::create_dir_all(ws.join(name).join("src")).unwrap();
        fs::write(
            ws.join(name).join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n[dependencies]\n{deps}"
            ),
        )
        .unwrap();
        fs::write(ws.join(name).join("src/lib.rs"), "").unwrap();
    }
    fs::write(
        ws.join("rust-toolchain.toml"),
        format!("[toolchain]\nchannel='{}'\n", pinned::channel()),
    )
    .unwrap();
    let output = cargo::consumer(&ws, &home)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let original = fs::read(ws.join("Cargo.lock")).unwrap();
    (ws, home, original)
}

/// Contract (promise 11.22): the `Cargo.lock` of the export binds each edge of a registry package to the member that a
/// root `[patch]` gives, with an optional edge only when a feature turns it on, whatever the store holds. So two
/// machines give one export, and stock Cargo takes it with `--locked`. Catches the edges of serde, rustls, and tokio
/// that the export lost (2026-12-02), an optional edge that a filled store dropped, and an export that changes with the
/// store. Oracle: the `Cargo.lock` that the pinned Cargo writes: `user` takes `base`, and `extra` that `with-extra`
/// turns on, but not `spare`.
#[test]
fn an_export_binds_each_edge_to_a_patched_member_whatever_the_store_holds() {
    let dir = scratch::Scratch::new("member-edges").unwrap();
    let members = [
        (
            "app",
            "0.1.0",
            "user = { version = \"1\", features = [\"with-extra\"] }\n",
        ),
        ("base", "1.0.0", ""),
        ("extra", "1.0.0", ""),
        ("spare", "1.0.0", ""),
    ];
    let patch =
        "[patch.crates-io]\nbase = { path = \"base\" }\nextra = { path = \"extra\" }\nspare = { path = \"spare\" }\n";
    let (ws, home, original) = export_edges(&dir, &members, patch);
    let native = |args: &[&str]| {
        let (code, _, error) = native_in(&dir, "ws", args);
        assert_eq!(code, Some(0), "sr {args:?}: {error}");
    };
    native(&["import"]);
    assert_eq!(fs::read(ws.join("Cargo.lock")).unwrap(), original);
    // An empty store holds no tree of `user`, and a filled one holds it. Each export, with no `Cargo.lock` to keep,
    // gives the lock of Cargo.
    fs::remove_dir_all(dir.join("store")).unwrap();
    for args in [&[][..], &["fetch", "--locked"][..]] {
        if !args.is_empty() {
            native(args);
        }
        fs::remove_file(ws.join("Cargo.lock")).unwrap();
        native(&["export"]);
        assert_eq!(
            fs::read_to_string(ws.join("Cargo.lock")).unwrap(),
            String::from_utf8_lossy(&original),
            "{args:?}"
        );
    }
    let output = cargo::consumer(&ws, &home)
        .args(["metadata", "--format-version", "1", "--locked", "--offline"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Contract (promise 11.22): `sr import` changes no byte of `Cargo.lock`. A package that only the lock rule of Cargo
/// needs keeps the compatibility line of each of its edges in that file, also when its requirement matches several
/// lines that the lock holds. Catches an import that moves such an edge to another line. The fixture has the shape of
/// `termina` 0.3.3 in sqlx, whose edge an import moved from `windows-sys` 0.101 to 0.61 (2026-12-02).
/// Cargo accepts either binding in this graph. A resolver that always selects its preferred version loses one of them.
#[test]
fn an_import_keeps_the_line_of_an_edge_of_a_cargo_only_package() {
    let dir = scratch::Scratch::new("cargo-only-line").unwrap();
    let members = [(
        "app",
        "0.1.0",
        "hold52 = \"1\"\nhold59 = \"1\"\nhold61 = \"1\"\nhold61b = \"1\"\nhold61c = \"1\"\nhold101 = \"1\"\nhost = \"1\"\n",
    )];
    for version in ["0.101.0", "0.61.2"] {
        let case = dir.join(version);
        let (ws, home, original) = export_edges(&case, &members, "");
        let text = std::str::from_utf8(&original).unwrap();
        let (prefix, wide) = text.split_once("name = \"wide\"\nversion = \"1.0.0\"").unwrap();
        assert!(wide.split("[[package]]").next().unwrap().contains("\"multi 0.101.0\""));
        let expected = format!(
            "{prefix}name = \"wide\"\nversion = \"1.0.0\"{}",
            wide.replacen("\"multi 0.101.0\"", &format!("\"multi {version}\""), 1)
        );
        let lock = ws.join("Cargo.lock");
        fs::write(&lock, &expected).unwrap();
        let control = cargo::consumer(&ws, &home)
            .args(["metadata", "--locked", "--offline", "--format-version", "1"])
            .output()
            .unwrap();
        assert_eq!(
            control.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&control.stderr)
        );
        let (code, _, error) = native_in(&case, "ws", &["import"]);
        assert_eq!(code, Some(0), "{error}");
        assert_eq!(fs::read_to_string(&lock).unwrap(), expected);
    }
}

/// What a command of the surface does in a Cargo checkout with no `subrosa.toml` (first-use spec, "A clear boundary").
enum Class {
    /// It runs as a trial, it reads only the Cargo files, or it removes the output directory of the trial.
    Trial,
    /// It gives its own answer, which the tests of `sr init` and of `sr import` hold.
    Own,
    /// It needs no project. The words run it.
    Free(&'static [&'static str]),
    /// It needs no project, and it replaces the `sr` that runs. So no test runs it on the `sr` of the tests.
    Replaces,
    /// It needs native manifests. The words run it.
    Refused(&'static [&'static str]),
    /// It needs native manifests, and it answers as Cargo does. The words run it.
    Cargo(&'static [&'static str]),
}

/// Contract (first-use spec, "A clear boundary"): in a Cargo checkout with no `subrosa.toml`, each command that needs
/// native manifests exits with code 1 and gives SR1010 before any effect. The checkout keeps each entry and each byte,
/// the command makes no store, and the help of the error names `sr import`. A query of `sr cargo` writes the error as
/// Cargo does: text on stderr and exit code 101, also after `--format json`. With `--offline` and an empty source cache, `sr
/// fix` gives SR1010, not an error of the fetch of its dependency. `sr new` refuses because its package joins the
/// project above it, and `sr editor` refuses at the project of its path. Each command that needs
/// no project gives the exit code and the output that it gives outside a project. The help of an offline trial names no
/// command that the checkout refuses, such as `sr fetch`. Catches a refusal after the store
/// operation of a session, after a fetch, or after the write of a new package. Catches a command that needs no project
/// but stops with SR1010, and a command of the surface with no class. Oracle: the table below, by hand from the
/// first-use spec and the summary of each command, against each command that `sr debug surface` lists. The text of
/// SR1010 is that of discovery, which names `sr import`.
#[test]
fn each_project_command_of_a_cargo_checkout_stops_before_any_effect() {
    let scratch = scratch::Scratch::new("boundary").unwrap();
    let (ws, outside) = (scratch.join("ws"), scratch.join("outside"));
    let (store, free) = (scratch.join("store"), scratch.join("free"));
    // A dependency of the registry, which a fetch would need first.
    let manifest =
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ncfg-if = \"1\"\n";
    write_files(&ws, &[("Cargo.toml", manifest), ("src/main.rs", "fn main() {}\n")]);
    fs::create_dir_all(&outside).unwrap();
    fs::write(scratch.join("hashed"), "hashed\n").unwrap();
    // No variable names a home, so no Cargo home holds a source.
    let sr = |dir: &Path, store: &Path, words: &[&str]| {
        let output = crate::support::sr(dir)
            .args([
                "--offline",
                "--format",
                "json",
                "--set",
                &format!("store={}", store.display()),
            ])
            .args(words)
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (output.status.code(), text(output.stdout), text(output.stderr))
    };
    let table = [
        ("init", Class::Own),
        ("new", Class::Refused(&["new", "tool"])),
        ("import", Class::Own),
        ("export", Class::Refused(&["export"])),
        ("build", Class::Trial),
        ("check", Class::Trial),
        ("run", Class::Trial),
        ("test", Class::Trial),
        ("bench", Class::Refused(&["bench"])),
        ("fuzz", Class::Refused(&["fuzz"])),
        ("doc", Class::Trial),
        ("fmt", Class::Trial),
        ("fix", Class::Refused(&["fix"])),
        ("audit", Class::Trial),
        ("ci", Class::Trial),
        ("ci", Class::Refused(&["ci", "--plan"])),
        (
            "ci",
            Class::Refused(&["ci", "--partition", "1/2", "--plan-file", "../plan"]),
        ),
        ("ci verify", Class::Free(&["ci", "verify", "../plan"])),
        (
            "preinstantiate",
            Class::Refused(&["preinstantiate", "src/main.rs", "run"]),
        ),
        ("install", Class::Refused(&["install"])),
        ("install", Class::Free(&["install", "formatter", "--plan"])),
        ("uninstall", Class::Free(&["uninstall", "formatter", "--plan"])),
        ("tool", Class::Free(&["tool"])),
        ("tool list", Class::Free(&["tool", "list"])),
        ("tool update", Class::Free(&["tool", "update", "formatter", "--plan"])),
        (
            "tool rollback",
            Class::Free(&["tool", "rollback", "formatter", "--plan"]),
        ),
        (
            "toolchain default",
            Class::Free(&["toolchain", "default", "stable", "--plan"]),
        ),
        (
            "toolchain update",
            Class::Free(&["toolchain", "update", "--user", "--plan"]),
        ),
        ("tool install", Class::Refused(&["tool", "install"])),
        ("tool run", Class::Refused(&["tool", "run", "formatter"])),
        ("toolchain", Class::Free(&["toolchain"])),
        ("toolchain list", Class::Free(&["toolchain", "list"])),
        ("toolchain install", Class::Trial),
        ("toolchain install", Class::Free(&["toolchain", "install", "stable"])),
        ("toolchain pin", Class::Refused(&["toolchain", "pin", "stable"])),
        ("toolchain update", Class::Refused(&["toolchain", "update"])),
        ("toolchain run", Class::Trial),
        ("toolchain keep", Class::Free(&["toolchain", "keep", "missing"])),
        (
            "toolchain remove",
            Class::Free(&["toolchain", "remove", "--unused", "--plan"]),
        ),
        ("self", Class::Free(&["self"])),
        ("self update", Class::Replaces),
        ("self rollback", Class::Replaces),
        ("skill", Class::Free(&["skill"])),
        ("skill install", Class::Free(&["skill", "install"])),
        ("query", Class::Refused(&["query"])),
        ("query evidence", Class::Refused(&["query", "evidence"])),
        ("query invariants", Class::Refused(&["query", "invariants"])),
        ("query config", Class::Free(&["query", "config"])),
        ("query toolchain", Class::Refused(&["query", "toolchain"])),
        ("query inventory", Class::Refused(&["query", "inventory", "spdx"])),
        ("query timings", Class::Trial),
        ("why", Class::Free(&["why"])),
        ("why feature", Class::Refused(&["why", "feature", "default"])),
        ("why lock", Class::Refused(&["why", "lock"])),
        ("why package", Class::Refused(&["why", "package", "cfg-if"])),
        ("why rebuild", Class::Trial),
        ("why reuse", Class::Trial),
        ("editor", Class::Free(&["editor"])),
        ("editor project", Class::Refused(&["editor", "project"])),
        ("editor check", Class::Refused(&["editor", "check"])),
        ("lock", Class::Refused(&["lock"])),
        ("update", Class::Refused(&["update"])),
        ("add", Class::Refused(&["add", "log"])),
        ("remove", Class::Refused(&["remove", "cfg-if"])),
        ("fetch", Class::Refused(&["fetch"])),
        ("vendor", Class::Refused(&["vendor"])),
        ("package", Class::Refused(&["package"])),
        ("publish", Class::Refused(&["publish"])),
        ("yank", Class::Free(&["yank", "app@0.1.0"])),
        ("help", Class::Free(&["help"])),
        ("explain", Class::Free(&["explain", "SR1010"])),
        ("report", Class::Free(&["report", "SR1010"])),
        ("completions", Class::Free(&["completions", "bash"])),
        ("clean", Class::Trial),
        ("store", Class::Free(&["store"])),
        ("store gc", Class::Free(&["store", "gc"])),
        ("store publish", Class::Free(&["store", "publish"])),
        ("store stats", Class::Free(&["store", "stats"])),
        ("store verify", Class::Free(&["store", "verify"])),
        ("debug", Class::Free(&["debug"])),
        ("debug hash", Class::Free(&["debug", "hash", "../hashed"])),
        ("debug reference", Class::Free(&["debug", "reference", "codes"])),
        ("debug schema", Class::Free(&["debug", "schema"])),
        ("debug surface", Class::Free(&["debug", "surface"])),
        // The words after `sr cargo` are a Cargo command line. Its queries need native manifests, and its builds run
        // as a trial.
        ("cargo", Class::Free(&["cargo"])),
        (
            "cargo metadata",
            Class::Cargo(&["cargo", "metadata", "--format-version", "1"]),
        ),
        ("cargo locate-project", Class::Cargo(&["cargo", "locate-project"])),
        ("cargo version", Class::Cargo(&["cargo", "version"])),
        ("cargo build", Class::Trial),
        ("cargo rustc", Class::Trial),
    ];
    let (_, surface, _) = sr(&outside, &free, &["debug", "surface"]);
    let mut listed = Vec::new();
    paths(json::Json::parse(&surface).get("commands").items(), "", &mut listed);
    let mut classified: Vec<String> = table.iter().map(|(path, _)| (*path).to_owned()).collect();
    listed.sort();
    classified.sort();
    classified.dedup();
    assert_eq!(classified, listed);
    let refused = "` is a Cargo project with no `subrosa.toml`";
    let help = "run `sr import` to write native manifests beside the Cargo files";
    for (path, class) in table {
        match class {
            Class::Refused(words) => {
                let before = tree(&ws);
                let (code, stdout, _) = sr(&ws, &store, words);
                let record = json::Json::parse(stdout.lines().next().unwrap_or("null"));
                let dir = (record.get("message").text().strip_prefix('`')).and_then(|text| text.strip_suffix(refused));
                assert_eq!(
                    (
                        code,
                        stdout.lines().count(),
                        record.get("code").text(),
                        record.get("help").texts(),
                        dir.and_then(|dir| fs::canonicalize(dir).ok())
                    ),
                    (Some(1), 1, "SR1010", vec![help], Some(fs::canonicalize(&ws).unwrap())),
                    "{words:?}: {stdout}"
                );
                assert_eq!((tree(&ws), store.exists()), (before, false), "{words:?}");
            }
            Class::Cargo(words) => {
                let before = tree(&ws);
                let (code, stdout, stderr) = sr(&ws, &store, words);
                assert_eq!((code, stdout.as_str()), (Some(101), ""), "{words:?}: {stderr}");
                assert!(
                    stderr.starts_with("error[SR1010]: ") && stderr.contains(help),
                    "{words:?}: {stderr}"
                );
                assert_eq!((tree(&ws), store.exists()), (before, false), "{words:?}");
            }
            Class::Free(words) => {
                // Each run starts with no store, so a command of the store sees the same store in both directories.
                // Other processes change the free bytes of the file system, which `sr store stats` gives.
                let fresh = |dir: &Path| {
                    if free.exists() {
                        subrosa::sys::fs::remove_protected(&free).unwrap();
                    }
                    let (code, stdout, _) = sr(dir, &free, words);
                    let steady = match stdout.split_once(r#","free":"#) {
                        Some((head, tail)) => {
                            format!("{head}{}", tail.trim_start_matches(|c: char| c.is_ascii_digit()))
                        }
                        None => stdout,
                    };
                    (code, steady)
                };
                assert_eq!(fresh(&ws), fresh(&outside), "{path}");
            }
            Class::Trial | Class::Own | Class::Replaces => {}
        }
    }
    let (code, stdout, _) = sr(&ws, &free, &["build"]);
    let record = json::Json::parse(stdout.lines().next().unwrap_or("null"));
    let help = "run the command once with the network, then run it offline";
    assert_eq!(
        (code, record.get("code").text(), record.get("help").texts()),
        (Some(1), "SR7007", vec![help]),
        "{stdout}"
    );
}

/// Adds the path of each command of `commands`, a list of the surface record, and of each of its subcommands to `into`.
/// `above` is the path of the command above them, with a space after it.
fn paths(commands: &[json::Json], above: &str, into: &mut Vec<String>) {
    for command in commands {
        let path = format!("{above}{}", command.get("name").text());
        paths(command.get("subcommands").items(), &format!("{path} "), into);
        into.push(path);
    }
}

/// Contract (first-use spec, "Try without a change" and "The build of the import"; overview §3.3, "Trial"): in a Cargo
/// checkout with no `subrosa.toml`, `sr build` lowers the Cargo files as `sr import` does into the native files of its
/// output directory, `target/.subrosa/<name of the root>-<12 hex digits>`, builds there, and names that directory. It
/// changes no other file of the checkout. A second trial compiles nothing. After `sr import`, `sr build` compiles nothing
/// too. `sr clean` of a trial removes its output directory alone. The status counts the classes of the import report,
/// and `--format json` gives each line. The trial changes no file of the Cargo home either, and a registry of that home
/// that the checkout does not use gives no line. Catches a trial that writes a native file into the checkout or into the
/// Cargo home, a final file in `target/debug` of Cargo, a status that names no output directory or no report, a line of
/// an unused registry, a trial that builds other units than the import, and a clean that removes `target/` of Cargo.
/// A plan of this Cargo checkout must contain its application before the first compile. The program needs a feature with
/// a Unicode name, so an import that loses or refuses that name does not build.
/// Oracle: the files of the fixture and of its Cargo home, the layout of the output directory in overview §3.3, the
/// default `publish` of Cargo, and the counts of the build by hand.
#[test]
fn a_trial_builds_a_cargo_checkout_in_its_own_output_directory() {
    let scratch = scratch::Scratch::new("trial").unwrap();
    let ws = scratch.join("app");
    // The Cargo home of the test, so that no configuration of the host changes the report.
    let cargo_home = scratch.join("cargo");
    fs::create_dir_all(&cargo_home).unwrap();
    let unused = "[registries.unused]\nindex = \"sparse+https://unused.test/index/\"\n";
    fs::write(cargo_home.join("config.toml"), unused).unwrap();
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
                    [features]\ndefault = [\"with_é_support\"]\n\"with_é_support\" = []\n";
    let files = [
        ("Cargo.toml", manifest),
        (
            "src/main.rs",
            "#[cfg(feature = \"with_é_support\")]\nfn main() {\n    println!(\"hi\");\n}\n",
        ),
        // A file of the target directory of Cargo, which no trial changes.
        ("target/debug/app", "cargo\n"),
    ];
    write_files(&ws, &files);
    // No dist and no rustup home: the machine key `toolchains.stable` names the toolchain of the trial and the import.
    let sr = |words: &[&str]| {
        let output = trial_command(&scratch, &ws, None, words)
            .env("CARGO_HOME", &cargo_home)
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(0), "{words:?}: {stderr}");
        if !output.stdout.is_empty() {
            return String::from_utf8(output.stdout).unwrap();
        }
        let mut lines = stderr.lines();
        let mut status = lines.find_map(support::build_outcome).unwrap_or_default();
        for line in lines {
            status.push('\n');
            status.push_str(line);
        }
        status
    };
    // The Cargo home has no directory to skip.
    let outside = || {
        [
            files_outside(&ws, &ws.join("target/.subrosa")),
            files_outside(&cargo_home, &cargo_home),
        ]
    };
    let before = outside();
    let plan = sr(&["--format", "json", "build", "--plan"]);
    let units: Vec<_> = plan
        .lines()
        .map(json::Json::parse)
        .filter(|row| row.get("type").text() == "unit")
        .map(|row| row.get("crate").text().to_owned())
        .collect();
    assert_eq!(units, ["app"]);
    let built = sr(&["build"]);
    assert_eq!(
        sr(&["why", "rebuild", "app", "--format", "json"]),
        "{\"type\":\"rebuild\",\"crate\":\"app\",\"action\":0,\"end\":\"ran\",\"reason\":\"new\"}\n"
    );
    let timings = sr(&["query", "timings", "--format", "json"]);
    assert!(
        timings.lines().any(|line| line.contains("\"crate\":\"app\"")),
        "{timings}"
    );
    let trial: Vec<String> = (trial_dirs(&ws).iter())
        .map(|dir| dir.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let [name] = &trial[..] else {
        panic!("one output directory: {trial:?}");
    };
    let digits = name.strip_prefix("app-").unwrap_or_default();
    assert_eq!(
        (digits.len(), digits.bytes().all(|digit| digit.is_ascii_hexdigit())),
        (12, true),
        "{name}"
    );
    let named = format!("Trial outputs in `target/.subrosa/{name}`. Run `sr import` to keep the project.");
    // The fixture takes nothing that the native model lacks and nothing outside the project, so its report holds
    // only facilities from the environment.
    let records = sr(&["--format", "json", "build"]);
    let facilities: Vec<String> = (records.lines().map(json::Json::parse))
        .filter(|record| ["SR3004", "SR3008", "SR4018"].contains(&record.get("code").text()))
        .map(|record| record.get("message").text().to_owned())
        .collect();
    assert!(facilities.iter().all(|line| !line.contains("`publish`")), "{records}");
    let facilities = match facilities.len() {
        1 => "1 native facility".to_owned(),
        count => format!("{count} native facilities"),
    };
    let counted = format!(
        "Import report: 0 unsupported above, 0 at a boundary, {facilities}. `sr import --check` gives each line."
    );
    assert_eq!(built, format!("profile=dev · 1 compiled, 0 reused\n{named}\n{counted}"));
    let out = ws.join("target/.subrosa").join(name);
    assert!(
        out.join("debug")
            .join(format!("app{}", std::env::consts::EXE_SUFFIX))
            .is_file()
    );
    assert!(out.join(".manifests/subrosa.toml").is_file());
    assert_eq!(outside(), before);
    assert_eq!(
        sr(&["build"]),
        format!("profile=dev · 0 compiled, 1 reused\n{named}\n{counted}")
    );
    // `sr clean` removes the output directory of the trial, and the files of Cargo stay.
    sr(&["clean"]);
    assert_eq!((out.exists(), outside()), (false, before));
    sr(&["build"]);
    sr(&["import"]);
    assert_eq!(sr(&["build"]), "profile=dev · 0 compiled, 1 reused");
}

/// Cargo sets target variables in `[env]` for child processes. A trial must report the source and use Cargo's output
/// directory. Lowering either variable into the native manifest used to stop the trial with SR1005.
#[test]
fn a_trial_distinguishes_the_cargo_target_directory_from_the_child_environment() {
    let scratch = scratch::Scratch::new("trial-target").unwrap();
    let ws = scratch.join("app");
    let manifest = "[package]\nname = 'app'\nversion = '1.0.0'\nedition = '2021'\n";
    let config = "build.target-dir = 'configured'\n[env]\nKEEP = 'yes'\nCARGO_BUILD_TARGET_DIR = 'child'\n\
                  CARGO_TARGET_DIR = { value = 'guest/target', relative = true, force = true }\n";
    write_files(
        &ws,
        &[
            ("Cargo.toml", manifest),
            ("src/main.rs", r#"fn main() { print!("{}", env!("KEEP")); }"#),
            (".cargo/config.toml", "build.target-dir = 'ignored'\n"),
            (".cargo/config", config),
        ],
    );
    let shell = [("CARGO_BUILD_TARGET_DIR", "alias"), ("CARGO_TARGET_DIR", "shell")];
    for (count, target) in ["configured", "alias", "shell"].into_iter().enumerate() {
        let output = trial_command(&scratch, &ws, None, &["--format", "json", "build"])
            .env("CARGO_HOME", scratch.join("cargo"))
            .envs(shell[..count].iter().copied())
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        let records: Vec<_> = stdout.lines().map(json::Json::parse).collect();
        let warnings: Vec<_> = records
            .iter()
            .filter(|row| row.get("message").text().starts_with(".cargo/config: `env."))
            .map(|row| (row.get("code").text(), row.get("message").text()))
            .collect();
        let expected = shell.map(|(name, _)| format!(".cargo/config: `env.{name}` is not imported as written"));
        assert_eq!(
            warnings,
            expected.each_ref().map(|message| ("SR3002", message.as_str()))
        );
        let artifact = records.iter().find(|row| row.get("type").text() == "artifact").unwrap();
        let path = Path::new(artifact.get("path").text()).canonicalize().unwrap();
        assert!(
            path.starts_with(ws.join(target).join(".subrosa").canonicalize().unwrap()),
            "{stdout}"
        );
        assert_eq!(Command::new(path).output().unwrap().stdout, b"yes");
    }
}

/// A direct manifest read sees the checkout in a trial and the generated file after import.
/// A hit on the unchanged source file alone can give the native program the trial's build identifier.
#[test]
fn import_checks_which_manifest_a_script_will_read() {
    let scratch = scratch::Scratch::new("trial-read").unwrap();
    let ws = scratch.join("ws");
    let manifest = "# source\n[package]\nname = 'app'\nversion = '1.0.0'\nedition = '2024'\n";
    let script = r##"fn main() {
    let text = std::fs::read_to_string("Cargo.toml").unwrap();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=SOURCE={}", text.starts_with("# source"));
}
"##;
    write_files(
        &ws,
        &[
            ("Cargo.toml", manifest),
            ("build.rs", script),
            ("src/main.rs", r#"fn main() { println!("{}", env!("SOURCE")); }"#),
        ],
    );
    let run = |command: &str| {
        let output = trial_command(&scratch, &ws, None, &[command, "--offline"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(run("run").trim(), "true");
    run("import");
    fs::write(ws.join("Cargo.toml"), manifest).unwrap();
    assert_eq!(run("run").trim(), "false");
}

/// A trial serves the root Cargo workspace and explains a changed script variable.
/// Including a separate fuzz workspace adds a false member or loses the answer and build history offline.
/// Redirecting a direct manifest read to the generated view changes build identifiers and defeats reuse.
#[test]
fn a_workspace_trial_serves_metadata_and_explains_a_rebuild() {
    let scratch = scratch::Scratch::new("trial-metadata").unwrap();
    let ws = scratch.join("ws");
    let script = r##"fn main() {
    let path = std::path::Path::new("Cargo.toml");
    assert!(path.is_file());
    assert!(std::fs::read_to_string(path).unwrap().starts_with("# source\n"));
    assert!(!std::path::Path::new("../Cargo.lock").exists());
    let output = std::process::Command::new(std::env::var_os("CARGO").unwrap())
        .args(["metadata", "--format-version=1", "--no-deps"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains(r#""metadata":{"fixture":{"level":1}}"#), "{}", text);
    assert!(text.contains(r#""name":"app""#) && !text.contains(r#""name":"parser-fuzz""#), "{}", text);
    println!("cargo:rerun-if-changed=revision");
    println!("cargo:rustc-env=BUILD_ID={}", std::fs::read_to_string("revision").unwrap());
}
"##;
    write_files(
        &ws,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = ['app']\n[workspace.metadata.fixture]\nlevel = 1\n",
            ),
            (
                "app/Cargo.toml",
                "# source\n[package]\nname = 'app'\nversion = '1.0.0'\nedition = '2024'\n",
            ),
            ("app/build.rs", script),
            ("app/src/lib.rs", "pub const ID: &str = env!(\"BUILD_ID\");\n"),
            ("fuzz/fuzz_targets/parse.rs", "#![no_main]\n"),
        ],
    );
    let run = |args: &[&str]| {
        let output = trial_command(&scratch, &ws, None, args)
            .args(["--offline", "--format", "json"])
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stdout}");
        stdout
    };
    let fuzz = "[package]\nname = 'parser-fuzz'\nversion = '0.0.1'\nedition = '2024'\npublish = false\n\
                [package.metadata]\ncargo-fuzz = true\n[workspace]\nmembers = ['.']\n\
                [[bin]]\nname = 'parse'\npath = 'fuzz_targets/parse.rs'\ntest = false\ndoc = false\n";
    for (revision, deps) in [("first", "[dependencies]\nlibfuzzer-sys = '0.4'\n"), ("second", "")] {
        fs::write(ws.join("fuzz/Cargo.toml"), format!("{fuzz}{deps}")).unwrap();
        fs::write(ws.join("app/revision"), revision).unwrap();
        run(&["build"]);
    }
    let why = json::Json::parse(&run(&["why", "rebuild", "app"]));
    assert_eq!(
        (why.get("reason").text(), why.get("input").text()),
        ("variable", "BUILD_ID")
    );
}

/// Cargo lists only the selected workspace with `--no-deps`. A separate fuzz lock must not block this query.
/// A corrupt lock must still stop a full graph request. The declarations give the two member lists.
#[test]
fn cargo_metadata_without_dependencies_keeps_workspaces_separate() {
    let scratch = scratch::Scratch::new("declared-cargo").unwrap();
    let root = scratch.join("ws");
    write_files(
        &root,
        &[
            (
                "subrosa.toml",
                "[workspace]\nmembers = ['lib', 'fuzz']\n[domains.fuzz]\nroot = 'fuzz'\nmembers = ['fuzz']\n",
            ),
            ("lib/subrosa.toml", "[package]\nname = 'member'\n"),
            ("lib/src/lib.rs", ""),
            (
                "fuzz/subrosa.toml",
                "[package]\nname = 'member-fuzz'\n[package.metadata]\ncargo-fuzz = true\n[deps]\nlibfuzzer-sys = '0.4'\n",
            ),
            ("fuzz/src/lib.rs", ""),
            ("subrosa.lock", "invalid lock"),
        ],
    );
    let home = scratch.join("home");
    let config = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        home.clone()
    };
    let pin = format!("[toolchains]\nstable = '{}'\n", pinned::sysroot());
    write_files(&config, &[("subrosa/config.toml", pin)]);
    let metadata = |args: &[&str]| {
        let mut command = Command::new(crate::support::executable());
        host(&mut command);
        command
            .current_dir(&root)
            .env("HOME", &home)
            .env("APPDATA", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("SUBROSA_STORE", scratch.join("store"))
            .args(["cargo", "metadata", "--format-version=1", "--offline"])
            .args(args)
            .output()
            .unwrap()
    };
    for (manifest, name) in [("Cargo.toml", "member"), ("fuzz/Cargo.toml", "member-fuzz")] {
        let output = metadata(&["--no-deps", "--manifest-path", manifest]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        let view = json::Json::parse(&text);
        let packages: Vec<_> = view
            .get("packages")
            .items()
            .iter()
            .map(|package| package.get("name").text())
            .collect();
        assert_eq!(packages, [name], "{text}");
        let id = view.get("packages").items()[0].get("id").text();
        assert_eq!(view.get("workspace_members").texts(), [id], "{text}");
        assert_eq!(view.get("workspace_default_members").texts(), [id], "{text}");
        assert!(text.contains("\"resolve\":null"), "{text}");
    }
    let full = metadata(&[]);
    assert_eq!((full.status.code(), full.stdout), (Some(101), Vec::new()));
    let error = String::from_utf8(full.stderr).unwrap();
    assert!(error.contains("SR6007"), "{error}");
}

/// Clippy reads the native manifests in the output directory of a Cargo trial.
/// A lookup in the checkout or resolution of the separate fuzz lock loses the facts file offline.
/// Only the private empty configuration maps to the crate root. A real configuration keeps its location.
/// The pinned driver denies `no-std`. A second check reuses the finding. A feature rename clears it.
/// Replacing the original Cargo manifest with generated declarations hides equal lint priorities.
#[test]
fn a_trial_serves_workspace_metadata_to_clippy() {
    let scratch = scratch::Scratch::new("trial-clippy").unwrap();
    let ws = scratch.join("ws");
    let workspace = "[workspace]\nmembers = [\"lib\"]\n[workspace.lints.clippy]\nnegative_feature_names = \"deny\"\n";
    let member = "[package]\nname = \"member\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lints]\nworkspace = true\n";
    let fuzz = "[workspace]\n[package]\nname = 'member-fuzz'\nversion = '0.0.0'\nedition = '2021'\n\
                [package.metadata]\ncargo-fuzz = true\n[dependencies]\nlibfuzzer-sys = '0.4'\n\
                [[bin]]\nname = 'parse'\npath = 'fuzz_targets/parse.rs'\ntest = false\ndoc = false\nbench = false\n";
    write_files(
        &ws,
        &[
            ("Cargo.toml", workspace),
            ("lib/src/lib.rs", ""),
            ("fuzz/Cargo.toml", fuzz),
            ("fuzz/fuzz_targets/parse.rs", ""),
        ],
    );
    let feature = |name: &str| {
        fs::write(ws.join("lib/Cargo.toml"), format!("{member}[features]\n{name} = []\n")).unwrap();
    };
    let check = |expected: &[&str], reused, configured| {
        let output = trial_command(&scratch, &ws, None, &["check", "--offline", "--format", "json"])
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(i32::from(!expected.is_empty())), "{text}");
        let rows: Vec<_> = text.lines().map(json::Json::parse).collect();
        let findings: Vec<_> = rows
            .iter()
            .filter(|row| row.get("reason").text() == "compiler-message")
            .map(|row| row.get("message").get("message").text())
            .collect();
        assert_eq!(findings, expected, "{text}");
        for row in rows.iter().filter(|row| row.get("reason").text() == "compiler-message") {
            let message = row.get("message");
            let [span] = message.get("spans").items() else {
                panic!("{text}")
            };
            let file = if configured {
                // Clippy reports the canonical path of the real configuration, including the Windows prefix.
                ws.join("clippy.toml").canonicalize().unwrap()
            } else {
                Path::new(row.get("target").get("src_path").text()).to_owned()
            };
            assert_eq!(Path::new(span.get("file_name").text()), file, "{text}");
            assert_eq!(span.get("is_primary"), &json::Json::Bool(true));
            for field in ["byte_start", "byte_end"] {
                assert_eq!(span.get(field), &json::Json::Number(0), "{field}: {text}");
            }
            for field in ["line_start", "line_end", "column_start", "column_end"] {
                assert_eq!(span.get(field), &json::Json::Number(1), "{field}: {text}");
            }
            assert_eq!(span.get("suggested_replacement"), &json::Json::Null);
        }
        let build = rows.iter().find(|row| row.get("type").text() == "build").unwrap();
        assert_eq!(build.get("compiled"), &json::Json::Number(1 - reused), "{text}");
        assert_eq!(build.get("reused"), &json::Json::Number(reused), "{text}");
    };
    let negative = r#"the "no-" prefix in the feature name "no-std" is negative"#;
    feature("no-std");
    check(&[negative], 0, false);
    check(&[negative], 1, false);
    fs::write(ws.join("clippy.toml"), "# Project configuration\n").unwrap();
    check(&[negative], 0, true);
    feature("std");
    check(&[], 0, true);

    // Clippy still declares the manifest when no lint reads its tables. Reuse must check those bytes.
    fs::write(ws.join("lib/src/lib.rs"), "#![allow(clippy::all)]\n").unwrap();
    check(&[], 0, true);
    check(&[], 1, true);
    // Only the source enables this graph query. The separate fuzz workspace must stay out.
    fs::write(ws.join("lib/src/lib.rs"), "#![warn(clippy::multiple_crate_versions)]\n").unwrap();
    check(&[], 0, true);
    check(&[], 1, true);

    // Moving just the table changes the diagnostic location. Never replay the previous offset.
    for prefix in ["", "# Δ\n"] {
        let manifest = format!("{prefix}{workspace}complexity = \"warn\"\n");
        let start = manifest.find("complexity").unwrap();
        fs::write(ws.join("Cargo.toml"), manifest).unwrap();
        let output = trial_command(&scratch, &ws, None, &["check", "--offline", "--format", "json"])
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(1), "{text}");
        let rows: Vec<_> = text.lines().map(json::Json::parse).collect();
        let mut messages = rows.iter().filter(|row| row.get("reason").text() == "compiler-message");
        let message = messages.next().expect("lint group priority").get("message");
        assert!(messages.next().is_none(), "{text}");
        assert_eq!(message.get("code").get("code").text(), "clippy::lint_groups_priority");
        let span = message
            .get("spans")
            .items()
            .iter()
            .find(|s| s.get("is_primary") == &json::Json::Bool(true))
            .unwrap();
        assert!(Path::new(span.get("file_name").text()).ends_with("Cargo.toml"));
        assert_eq!(span.get("byte_start"), &json::Json::Number(start.try_into().unwrap()));
        assert_eq!(
            span.get("byte_end"),
            &json::Json::Number((start + "complexity".len()).try_into().unwrap())
        );
    }
}

/// Contract: a project that runs `cargo clippy` keeps that check after the import, also when no manifest names a lint of
/// Clippy. The import writes the default level of `correctness`, so `sr check` stops for the same error, and each other lint
/// keeps its level. A project that names a lint keeps its table, and one that never runs Clippy gets none. Catches an
/// import after which `sr check` passes code that the CI of the project refused. Oracle: the list of lints of Clippy, which
/// denies `eq_op` and warns of `needless_return`.
#[test]
fn an_import_keeps_the_clippy_that_a_project_runs() {
    let dir = scratch::Scratch::new("import-clippy").unwrap();
    let package = "[package]\nname='app'\nversion='1.0.0'\nedition='2024'\n";
    let library = "pub fn same(x: u32) -> bool {\n    x == x\n}\npub fn one() -> u32 {\n    return 1;\n}\n";
    for (at, lints, (file, text), written) in [
        (
            "workflow",
            "",
            (".github/workflows/ci.yml", "run: cargo clippy\n"),
            true,
        ),
        ("config", "", ("clippy.toml", ""), true),
        (
            "named",
            "[lints.clippy]\neq_op='warn'\n",
            ("justfile", "lint:\n  cargo clippy\n"),
            false,
        ),
        ("never", "", ("justfile", "test:\n  cargo test\n"), false),
    ] {
        let manifest = format!("{package}{lints}");
        write_files(
            &dir.join(at),
            &[("Cargo.toml", &*manifest), ("src/lib.rs", library), (file, text)],
        );
        let (code, out, err) = native_in(&dir, at, &["import"]);
        assert_eq!(code, Some(0), "{out} {err}");
        let native = fs::read_to_string(dir.join(at).join("subrosa.toml")).unwrap();
        let table = native.contains("[lints.clippy]\ncorrectness = \"deny\"\n");
        assert_eq!(table, written, "{at}: {native}");
    }
    let pin = format!("toolchains.stable={}", pinned::sysroot());
    let (code, out, err) = native_in(&dir, "workflow", &["--set", &pin, "check", "--offline"]);
    assert_eq!(code, Some(1), "{out} {err}");
    for message in [
        "error: equal expressions as operands to `==`",
        "warning: unneeded `return` statement",
    ] {
        assert!(err.contains(message), "{err}");
    }
    let (code, out, err) = native_in(&dir, "workflow", &["export", "--check"]);
    assert_eq!(code, Some(0), "{out} {err}");
}

/// Contract: `required-features = ["dep/feature"]` has the meaning of Cargo after the import. The crate builds only where
/// the dependency has the feature, from any cause, and the export gives the line back. Catches an import that drops the
/// feature, so that a build compiles a crate that Cargo skips. Oracle: Cargo on the fixture, by hand: `cargo build -p app`
/// skips `extra`, and each of the two other commands builds it.
#[test]
fn a_required_feature_of_a_dependency_keeps_its_meaning() {
    let dir = scratch::Scratch::new("import-required").unwrap();
    let package = |name: &str, rest: &str| format!("[package]\nname='{name}'\nversion='1.0.0'\nedition='2024'\n{rest}");
    let extra = "[[bin]]\nname='extra'\npath='src/extra.rs'\nrequired-features=['dep/more']\n";
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nresolver='3'\nmembers=['app','dep','other']\n".to_owned(),
        ),
        (
            "app/Cargo.toml",
            package("app", &format!("[dependencies]\ndep={{path='../dep'}}\n{extra}")),
        ),
        ("app/src/extra.rs", "fn main() {\n    dep::more();\n}\n".to_owned()),
        ("dep/Cargo.toml", package("dep", "[features]\nmore=[]\n")),
        (
            "dep/src/lib.rs",
            "#[cfg(feature = \"more\")]\npub fn more() {}\n".to_owned(),
        ),
        (
            "other/Cargo.toml",
            package("other", "[dependencies]\ndep={path='../dep',features=['more']}\n"),
        ),
        ("other/src/lib.rs", String::new()),
    ];
    write_files(&dir.join("ws"), &files);
    let pin = format!("toolchains.stable={}", pinned::sysroot());
    let run = |args: &[&str]| {
        let (code, out, err) = native_in(&dir, "ws", &[&["--set", &pin], args].concat());
        assert_eq!(code, Some(0), "{args:?}: {out} {err}");
        out + &err
    };
    run(&["import"]);
    let program = dir
        .join("ws/target/debug")
        .join(format!("extra{}", std::env::consts::EXE_SUFFIX));
    for (args, built) in [
        (&["build", "-p", "app"][..], false),
        (&["build", "-p", "app", "--features", "dep/more"], true),
        (&["build", "--workspace"], true),
    ] {
        if program.exists() {
            fs::remove_file(&program).unwrap();
        }
        let said = run(args);
        assert_eq!(program.exists(), built, "{args:?}: {said}");
    }
    run(&["export"]);
    let cargo = fs::read_to_string(dir.join("ws/app/Cargo.toml")).unwrap();
    assert!(cargo.contains("required-features = [\"dep/more\"]"), "{cargo}");
}

/// Contract (overview §3.3, "Trial"): with no `Cargo.lock`, a trial resolves as `sr import`
/// does, and its output directory keeps the solution. A later trial takes it as a lock, so a newer release of the
/// registry does not move it. Catches a trial that resolves again at each run. Oracle: the fixture index, and the
/// release that `^1` takes by hand: `1.1.0`, also after `1.2.0` joins the index.
#[test]
fn a_trial_with_no_cargo_lock_keeps_its_first_solution() {
    let scratch = scratch::Scratch::new("trial-lock").unwrap();
    let ws = scratch.join("app");
    let manifest =
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nalpha = \"1\"\n";
    let fixture = crate::support::scratch::root().join("tests/fixtures/registry");
    let index = scratch.join("registry");
    for (path, text) in [
        (ws.join("Cargo.toml"), manifest.to_owned()),
        (ws.join("src/lib.rs"), String::new()),
        (
            index.join("config.json"),
            fs::read_to_string(fixture.join("config.json")).unwrap(),
        ),
        (
            index.join("al/ph/alpha"),
            fs::read_to_string(fixture.join("al/ph/alpha")).unwrap(),
        ),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let trial = || {
        let mut command = Command::new(crate::support::executable());
        let keys = [
            format!("index={}", index.display()),
            "dist=".to_owned(),
            format!("store={}", scratch.join("store").display()),
            format!("toolchains.stable={}", pinned::sysroot()),
        ];
        for key in &keys {
            command.args(["--set", key]);
        }
        // The fixture index names no archive that a fetch can take, so the build stops after its lock.
        command.args(["--offline", "check"]).current_dir(&ws);
        host(&mut command);
        command.env("RUSTUP_HOME", scratch.join("rustup")).output().unwrap();
        let dirs = trial_dirs(&ws);
        let [out] = &dirs[..] else {
            panic!("one output directory: {dirs:?}");
        };
        fs::read_to_string(out.join(".manifests/subrosa.lock")).unwrap()
    };
    let first = trial();
    assert!(first.contains("\"1.1.0\""), "{first}");
    let newer = r#"{"name":"alpha","vers":"1.2.0","deps":[],"cksum":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa4","features":{},"yanked":false,"pubtime":"2026-01-04T00:00:00Z"}"#;
    let held = fs::read_to_string(index.join("al/ph/alpha")).unwrap();
    fs::write(index.join("al/ph/alpha"), format!("{held}{newer}\n")).unwrap();
    assert_eq!(trial(), first);
}

/// A trial must reject two owners of a native library before any action starts.
/// A proof for the old path manifest and a plan without a proof both missed this conflict.
#[test]
fn a_trial_checks_native_owners_after_a_path_edit() {
    let scratch = scratch::Scratch::new("trial-links").unwrap();
    let ws = scratch.join("ws");
    let lock = "version = 4\n[[package]]\nname = 'app'\nversion = '1.0.0'\ndependencies = ['left', 'right']\n\
                [[package]]\nname = 'left'\nversion = '1.0.0'\n[[package]]\nname = 'right'\nversion = '1.0.0'\n";
    write_files(
        &ws,
        &[
            ("Cargo.lock", lock),
            (
                "Cargo.toml",
                "[package]\nname = 'app'\nversion = '1.0.0'\nedition = '2024'\n\
              [dependencies]\nleft = { path = 'left' }\nright = { path = 'right' }\n",
            ),
            ("src/lib.rs", ""),
        ],
    );
    let package = |name: &str, links: &str| {
        let manifest = format!("[package]\nname = '{name}'\nversion = '1.0.0'\nedition = '2024'\n{links}");
        write_files(
            &ws.join(name),
            &[
                ("Cargo.toml", manifest.as_str()),
                ("build.rs", "fn main() {}"),
                ("src/lib.rs", ""),
            ],
        );
    };
    package("left", "links = 'native'\n");
    let build = |store: &Path, root: &Path, plan: bool| {
        let mut command = trial_command(
            store,
            root,
            None,
            &["build", "--offline", "--locked", "--format", "json"],
        );
        if plan {
            command.arg("--plan");
        }
        let result = command.output().unwrap();
        (result.status.code(), String::from_utf8(result.stdout).unwrap())
    };
    let valid = |links: &str| {
        package("right", links);
        let (code, stdout) = build(&scratch, &ws, true);
        assert_eq!(code, Some(0), "{stdout}");
        assert!(stdout.contains(r#""type":"action""#), "{stdout}");
    };
    valid("links = 'original'\n");
    let saved = trial_dirs(&ws)[0].join(".manifests/subrosa.lock");
    let original = fs::read(&saved).unwrap();
    valid("links = 'other'\n");
    valid("");
    package("right", "links = 'native'\n");
    let fresh = scratch.join("fresh");
    copy(&ws, &fresh);
    for (store, root) in [
        (&*scratch, &ws),
        (&scratch.join("empty"), &ws),
        (&scratch.join("clean"), &fresh),
    ] {
        let (code, stdout) = build(store, root, false);
        let rows: Vec<_> = stdout.lines().map(json::Json::parse).collect();
        let events: Vec<_> = rows
            .iter()
            .map(|row| (row.get("type").text(), row.get("code").text()))
            .collect();
        assert_eq!((code, events), (Some(1), vec![("diagnostic", "SR6010")]), "{stdout}");
        assert!(stdout.contains("both link `native`"), "{stdout}");
    }
    valid("links = 'repaired'\n");
    assert_eq!(fs::read(saved).unwrap(), original);
    assert_eq!(fs::read_to_string(ws.join("Cargo.lock")).unwrap(), lock);
}

/// Contract (overview §3.3, "Trial"; owner, 2026-12-02 and 2026-12-03): in a trial, `--locked` has the meaning of
/// Cargo: `Cargo.lock` must exist and must not change. On a fresh checkout, the trial completes its own lock with each
/// version of `Cargo.lock` and with the record of the build toolchain from the dist. A later change of a manifest alone
/// keeps that lock, so the trial reads no index. A manifest that `Cargo.lock` does not meet stops the trial with SR6008,
/// which names `Cargo.lock` and the move, and the lock of the trial stays. With no `Cargo.lock`, SR6008 names its path,
/// also after the trial completed its own lock. The lock of a cargo-fuzz package beside the workspace can be absent or old,
/// because Cargo does not read it. Catches a trial that refuses to complete its own lock under `--locked`, one that refuses
/// a repository for its `fuzz/Cargo.lock`, one that writes the translation of `Cargo.lock` over its completed lock when a
/// manifest changes, and one that builds under `--locked` with no `Cargo.lock`. Oracle: the
/// fixture index, dist, and `Cargo.lock`, by hand: `alpha = "1"` keeps the 1.0.0 of `Cargo.lock`, `alpha = "1.1"` needs
/// 1.1.0, and the dist names stable 1.99.1. A locked CI run must detect the same move after an unlocked check.
#[test]
fn a_locked_trial_keeps_cargo_lock_and_completes_its_own_lock() {
    let scratch = scratch::Scratch::new("trial-locked").unwrap();
    let ws = scratch.join("app");
    let fixture = crate::support::scratch::root().join("tests/fixtures/registry");
    let index = scratch.join("registry");
    let dist = crate::support::scratch::root().join("tests/fixtures/dist");
    // The optional dependency is in each lock, and the check fetches nothing.
    let manifest = |head: &str, requirement: &str| {
        format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{head}\n[dependencies]\n\
             alpha = {{ version = \"{requirement}\", optional = true }}\n"
        )
    };
    let cargo_lock = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\n\
                      version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"1.0.0\"\n\
                      source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\
                      checksum = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1\"\n\n\
                      [[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"alpha\",\n]\n";
    for (path, text) in [
        (ws.join("Cargo.toml"), manifest("", "1")),
        (ws.join("Cargo.lock"), cargo_lock.to_owned()),
        (ws.join("src/lib.rs"), String::new()),
        (
            index.join("config.json"),
            fs::read_to_string(fixture.join("config.json")).unwrap(),
        ),
        (
            index.join("al/ph/alpha"),
            fs::read_to_string(fixture.join("al/ph/alpha")).unwrap(),
        ),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    // The exit code of a trial `sr check --locked`, each error with its notes, and the lock of the trial.
    let trial = |args: &[&str]| {
        let mut command = Command::new(crate::support::executable());
        // No local toolchain serves `stable`, so the lock takes the record of the dist. The toolchain of the tests
        // serves that record.
        let keys = [
            format!("index={}", index.display()),
            format!("dist={}", dist.display()),
            format!("store={}", scratch.join("store").display()),
            format!("toolchains.1.99.1={}", pinned::sysroot()),
        ];
        for key in &keys {
            command.args(["--set", key]);
        }
        command
            .args(["--offline", "--format", "json"])
            .args(args)
            .current_dir(&ws);
        host(&mut command);
        let output = command.env("RUSTUP_HOME", scratch.join("rustup")).output().unwrap();
        let errors: Vec<(String, Vec<String>)> = (String::from_utf8(output.stdout).unwrap().lines())
            .map(json::Json::parse)
            .filter(|record| record.get("severity").text() == "error")
            .map(|record| {
                let error = format!("{}: {}", record.get("code").text(), record.get("message").text());
                (
                    error,
                    record.get("notes").texts().into_iter().map(str::to_owned).collect(),
                )
            })
            .collect();
        let dirs = trial_dirs(&ws);
        let [out] = &dirs[..] else {
            panic!("one output directory: {dirs:?}");
        };
        let lock = fs::read_to_string(out.join(".manifests/subrosa.lock")).unwrap();
        (output.status.code(), errors, lock)
    };
    let locked = ["check", "--locked"];
    let (code, errors, completed) = trial(&locked);
    assert_eq!((code, errors), (Some(0), Vec::new()), "{completed}");
    let records = [
        "[toolchain.build]\nchannel = \"stable\"\nrelease = \"1.99.1\"\n",
        "[package.\"alpha 1\"]\nversion = \"1.0.0\"\n",
    ];
    assert!(records.iter().all(|record| completed.contains(record)), "{completed}");
    // Translation drops a stale member. Check its version and edges even after an unlocked trial.
    for (changed, reason) in [
        (
            manifest("", "1").replace("0.1.0", "0.2.0"),
            "missing workspace member `app` 0.2.0",
        ),
        (
            manifest("", "1").split("[dependencies]").next().unwrap().to_owned(),
            "the dependencies of workspace member `app` changed",
        ),
    ] {
        fs::write(ws.join("Cargo.toml"), changed).unwrap();
        let refused = (
            "SR6008: `Cargo.lock` needs a change, and `--locked` forbids it".to_owned(),
            vec![reason.to_owned()],
        );
        let (code, errors, _) = trial(&["test", "--locked"]);
        assert_eq!((code, errors), (Some(1), vec![refused.clone()]));
        let (code, errors, held) = trial(&["check"]);
        assert_eq!((code, errors), (Some(0), Vec::new()));
        assert_eq!(trial(&locked), (Some(1), vec![refused], held));
        assert_eq!(fs::read_to_string(ws.join("Cargo.lock")).unwrap(), cargo_lock);
    }
    fs::write(ws.join("Cargo.toml"), manifest("", "1")).unwrap();
    assert_eq!(trial(&locked), (Some(0), Vec::new(), completed.clone()));
    // A change of a manifest alone: the completed lock replays, with no index.
    fs::rename(&index, scratch.join("away")).unwrap();
    fs::write(ws.join("Cargo.toml"), manifest("description = \"a trial\"\n", "1")).unwrap();
    assert_eq!(trial(&locked), (Some(0), Vec::new(), completed.clone()));
    fs::rename(scratch.join("away"), &index).unwrap();
    fs::write(ws.join("Cargo.toml"), manifest("", "1.1")).unwrap();
    let refused = (
        "SR6008: `Cargo.lock` needs a change, and `--locked` forbids it".to_owned(),
        vec!["moved `alpha 1` 1.0.0 to 1.1.0".to_owned()],
    );
    assert_eq!(trial(&locked), (Some(1), vec![refused.clone()], completed.clone()));
    let (code, errors, moved) = trial(&["check"]);
    assert_eq!((code, errors), (Some(0), Vec::new()));
    assert!(
        moved.contains("[package.\"alpha 1\"]\nversion = \"1.1.0\"\n"),
        "{moved}"
    );
    let (code, errors, _) = trial(&["ci", "--locked"]);
    assert_eq!(code, Some(1));
    assert!(errors.contains(&refused), "{errors:?}");
    assert_eq!(fs::read_to_string(ws.join("Cargo.lock")).unwrap(), cargo_lock);
    fs::write(ws.join("Cargo.toml"), manifest("", "1")).unwrap();
    assert_eq!(trial(&locked), (Some(0), Vec::new(), completed.clone()));
    fs::create_dir(ws.join("fuzz")).unwrap();
    fs::write(ws.join("fuzz/parse.rs"), "fn main() {}\n").unwrap();
    // First with no lock, then with one that the manifest does not meet.
    for requirement in ["1", "1.1"] {
        let fuzz = manifest(
            "[package.metadata]\ncargo-fuzz = true\n[workspace]\n[[bin]]\nname = \"parse\"\npath = \"parse.rs\"\n",
            requirement,
        );
        fs::write(ws.join("fuzz/Cargo.toml"), fuzz.replace("\"app\"", "\"app-fuzz\"")).unwrap();
        let (code, errors, _) = trial(&["check", "--workspace", "--locked"]);
        assert_eq!((code, errors), (Some(0), Vec::new()), "alpha {requirement}");
        fs::write(
            ws.join("fuzz/Cargo.lock"),
            cargo_lock.replace("\"app\"", "\"app-fuzz\""),
        )
        .unwrap();
    }
    fs::remove_dir_all(ws.join("fuzz")).unwrap();
    // With no `Cargo.lock`, the completed lock of the trial does not serve under `--locked`.
    fs::remove_file(ws.join("Cargo.lock")).unwrap();
    let (code, errors, held) = trial(&locked);
    let [(error, notes)] = &errors[..] else {
        panic!("{errors:?}");
    };
    let named = (error.strip_prefix("SR6008: `"))
        .and_then(|error| error.strip_suffix("` does not exist, and `--locked` forbids its creation"))
        .map(Path::new);
    assert_eq!(
        (
            code,
            notes.len(),
            named.and_then(Path::file_name),
            named.and_then(Path::parent).and_then(|dir| fs::canonicalize(dir).ok()),
            held
        ),
        (
            Some(1),
            0,
            Some(std::ffi::OsStr::new("Cargo.lock")),
            Some(fs::canonicalize(&ws).unwrap()),
            completed
        ),
        "{error}"
    );
}

/// An offline checkout reuses a verified Cargo resolution and explains each unused record.
/// New index bytes with a different checksum for alpha 1.0.0 must produce SR6011 for the original Cargo lock.
#[test]
fn a_fresh_locked_checkout_checks_the_inputs_of_a_shared_resolution() {
    let scratch = scratch::Scratch::new("shared-trial-lock").unwrap();
    let fixture = scratch.join("registry");
    fs::create_dir_all(&fixture).unwrap();
    copy(
        &crate::support::scratch::root().join("tests/fixtures/registry"),
        &fixture,
    );
    let alpha = fixture.join("al/ph/alpha");
    let (index, _) = support::origin::origin(move |ask| match ask.path.as_str() {
        "/config.json" | "/al/ph/alpha" | "/be/ta/beta" => (
            200,
            vec![("etag".to_owned(), "\"fixture\"".to_owned())],
            fs::read(fixture.join(ask.path.trim_start_matches('/'))).unwrap(),
        ),
        _ => (404, Vec::new(), Vec::new()),
    });
    let seed = scratch.join("seed");
    fs::create_dir_all(seed.join("src")).unwrap();
    fs::write(seed.join("src/lib.rs"), "").unwrap();
    fs::write(
        seed.join("Cargo.toml"),
        "[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n[dependencies]\nalpha={version='1',optional=true}\n",
    )
    .unwrap();
    let checksum = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1";
    let cargo = format!(
        "version = 4\n[[package]]\nname='app'\nversion='0.1.0'\ndependencies=['alpha']\n\
        [[package]]\nname='alpha'\nversion='1.0.0'\nsource='registry+https://github.com/rust-lang/crates.io-index'\nchecksum='{checksum}'\n"
    );
    let cargo = format!(
        "{cargo}[[package]]\nname='beta'\nversion='0.3.0'\nsource='registry+https://github.com/rust-lang/crates.io-index'\n\
        checksum='aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa4'\ndependencies=['alpha']\n"
    );
    fs::write(seed.join("Cargo.lock"), &cargo).unwrap();
    let run = |dir: &Path, args: &[&str]| {
        trial_command(&scratch, dir, Some(Path::new(&index)), args)
            .output()
            .unwrap()
    };
    let trial = scratch.join("trial");
    let changed = scratch.join("changed");
    let refresh = scratch.join("refresh");
    for dir in [&trial, &changed, &refresh] {
        fs::create_dir_all(dir).unwrap();
        copy(&seed, dir);
    }
    let imported = run(&seed, &["import"]);
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    let trace = scratch.join("trial.json");
    let checked = run(
        &trial,
        &[
            "--format",
            "json",
            "--offline",
            "--trace",
            trace.to_str().unwrap(),
            "check",
            "--locked",
            "--plan",
        ],
    );
    assert!(checked.status.success(), "{}", String::from_utf8_lossy(&checked.stderr));
    let output = String::from_utf8(checked.stdout).unwrap();
    let moves: Vec<_> = output
        .lines()
        .map(json::Json::parse)
        .filter(|row| row.get("type").text() == "move")
        .collect();
    assert_eq!(
        moves
            .iter()
            .map(|row| (row.get("identity").text(), row.get("cause").texts()))
            .collect::<Vec<_>>(),
        [("beta 0.3", vec!["no requirement or edge of the solution binds it"])],
        "{output}"
    );
    use subrosa::format::json::{Event, Reader};
    let bytes = fs::read(trace).unwrap();
    let mut reader = Reader::new(&bytes).unwrap();
    assert_eq!(reader.next_event().unwrap(), Some(Event::ArrayStart));
    let mut replayed = false;
    while reader.next_event().unwrap() == Some(Event::ObjectStart) {
        while let Some(Event::Key(key)) = reader.next_event().unwrap() {
            match key.decode().as_ref() {
                "name" => replayed |= reader.next_string::<String>().unwrap() == "Replayed",
                "cat" => assert_ne!(reader.next_string::<String>().unwrap(), "metadata wait"),
                _ => reader.skip_value().unwrap(),
            }
        }
    }
    assert!(replayed);
    assert_eq!(fs::read_to_string(trial.join("Cargo.lock")).unwrap(), cargo);
    let different = "b".repeat(64);
    fs::write(
        &alpha,
        fs::read_to_string(&alpha).unwrap().replace(checksum, &different),
    )
    .unwrap();
    fs::write(refresh.join("Cargo.lock"), cargo.replace(checksum, &different)).unwrap();
    let updated = run(&refresh, &["import"]);
    assert!(updated.status.success(), "{}", String::from_utf8_lossy(&updated.stderr));
    let refused = run(
        &changed,
        &["--format", "json", "--offline", "check", "--locked", "--plan"],
    );
    assert_eq!(refused.status.code(), Some(1));
    let output = String::from_utf8(refused.stdout).unwrap();
    let errors: Vec<_> = output
        .lines()
        .map(json::Json::parse)
        .filter(|row| row.get("severity").text() == "error")
        .collect();
    assert_eq!(
        errors.iter().map(|row| row.get("code").text()).collect::<Vec<_>>(),
        ["SR6011"],
        "{output}"
    );
}

/// Contract (overview §3.3, "Trial"; disk spec D7): past its budget, a sweep demotes an idle trial in its own output
/// directory alone. `deps/` there empties, and each file of the layout of Cargo below the root stays. A trial where a
/// command runs keeps its files. Catches a demotion that empties `target/debug/deps/` of the root, where Cargo keeps
/// its files. Also catches a state of a trial that holds a kind of query that a load does not know: the sweep then reads
/// no state, holds each item of the store, and demotes no root. Oracle: the fixture, by hand: the test of each library places its binary in `deps/` of its trial, and
/// the two libraries differ, so no item of one serves the other.
#[test]
fn a_sweep_demotes_a_trial_in_its_own_output_directory() {
    let scratch = scratch::Scratch::new("trial-demote").unwrap();
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let cargo = scratch.join("idle/target/debug/deps/libapp-0123456789abcdef.rlib");
    for (path, text) in [
        (scratch.join("idle/Cargo.toml"), manifest),
        (scratch.join("idle/src/lib.rs"), "#[test]\nfn passes() {}\n"),
        (cargo.clone(), "cargo\n"),
        (scratch.join("live/Cargo.toml"), manifest),
        (scratch.join("live/src/lib.rs"), "#[test]\nfn holds() {}\n"),
        (scratch.join("outside/.keep"), ""),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let store = scratch.join("store");
    let sr = |dir: &str, words: &[&str]| {
        let output = trial_command(&scratch, &scratch.join(dir), None, words)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{words:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    sr("idle", &["test"]);
    sr("live", &["test"]);
    let deps = |dir: &str| {
        let dirs = trial_dirs(&scratch.join(dir));
        let [out] = &dirs[..] else {
            panic!("one output directory: {dirs:?}");
        };
        fs::read_dir(out.join("debug/deps")).map_or(0, |entries| entries.count())
    };
    assert_eq!((deps("idle") > 0, deps("live") > 0), (true, true));
    // A command holds the activity lock of the state of `live`, as the store tests hold it.
    let states = fs::read_dir(store.join("state"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path());
    let held: Vec<fs::File> = states
        .filter(|state| fs::read_to_string(state.join("root")).is_ok_and(|root| root.ends_with("live")))
        .map(|state| {
            let mut options = fs::File::options();
            options.read(true).write(true).create(true).truncate(false);
            let lock = options.open(state.join("active.lock")).unwrap();
            lock.lock_shared().unwrap();
            lock
        })
        .collect();
    assert_eq!(held.len(), 1);
    sr("outside", &["store", "gc", "--set", "store-size=0"]);
    assert_eq!(
        (deps("idle"), deps("live") > 0, fs::read_to_string(&cargo).unwrap()),
        (0, true, "cargo\n".to_owned())
    );
}

/// Contract (first-use spec, "Cargo keeps its state"): a `cargo build` and a trial `sr
/// build` that start together on one checkout both succeed, and the next `cargo build` compiles nothing. With no
/// `Cargo.lock`, Cargo writes one while the trial runs: an input of the lowering of the trial changes, and the trial
/// lowers again from it once. With a `Cargo.lock`, Cargo leaves it as it is. Catches a trial that writes into the
/// layout of Cargo, that takes a lock that Cargo waits for or fails on, or that fails on the lock that Cargo writes.
/// Oracle: the fixture, and the status of Cargo, which names each compile that it runs.
#[test]
fn a_cargo_build_beside_a_trial_keeps_the_state_of_cargo() {
    let scratch = scratch::Scratch::new("trial-cargo").unwrap();
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    // The `Cargo.lock` that Cargo writes for the package.
    let lock = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n\
                [[package]]\nname = \"app\"\nversion = \"0.1.0\"\n";
    for (name, held) in [("unlocked", None), ("locked", Some(lock))] {
        let ws = scratch.join(name);
        let files = [
            ("Cargo.toml", manifest),
            ("src/main.rs", "fn main() {\n    println!(\"hi\");\n}\n"),
        ];
        for (path, text) in files.into_iter().chain(held.map(|lock| ("Cargo.lock", lock))) {
            fs::create_dir_all(ws.join(path).parent().unwrap()).unwrap();
            fs::write(ws.join(path), text).unwrap();
        }
        let home = scratch.join("cargo-home");
        let mut trial = Command::new(crate::support::executable());
        let keys = [
            "index=".to_owned(),
            "dist=".to_owned(),
            format!("store={}", scratch.join("store").display()),
            format!("toolchains.stable={}", pinned::sysroot()),
        ];
        for key in &keys {
            trial.args(["--set", key]);
        }
        trial.arg("build").current_dir(&ws);
        host(&mut trial);
        trial.env("RUSTUP_HOME", scratch.join("rustup"));
        let cargo = cargo::consumer(&ws, &home)
            .args(["build", "--offline"])
            .spawn()
            .unwrap();
        let trial = trial.spawn().unwrap();
        let (cargo, trial) = (cargo.wait_with_output().unwrap(), trial.wait_with_output().unwrap());
        assert_eq!(
            (cargo.status.code(), trial.status.code()),
            (Some(0), Some(0)),
            "{name}: {}{}",
            String::from_utf8_lossy(&cargo.stderr),
            String::from_utf8_lossy(&trial.stderr)
        );
        assert_eq!(fs::read_to_string(ws.join("Cargo.lock")).unwrap(), lock, "{name}");
        let again = cargo::consumer(&ws, &home)
            .args(["build", "--offline"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&again.stderr);
        assert_eq!(
            (again.status.code(), stderr.contains("Compiling")),
            (Some(0), false),
            "{name}: {stderr}"
        );
    }
}

/// Contract (overview §3.3, "Trial"): an interrupt stops a trial with exit code 130 at each
/// moment of its lowering and of its build. It changes no file outside the output directory of the trial, and the next
/// trial succeeds. Catches a trial that leaves a part of a native file or of a lock that the next trial cannot read,
/// and a trial that an interrupt makes write outside its directory. Oracle: the exit code of an interrupt of the CLI
/// spec, and the files of the fixture.
#[cfg(unix)]
#[test]
fn an_interrupted_trial_changes_nothing_outside_its_directory() {
    let scratch = scratch::Scratch::new("trial-interrupt").unwrap();
    let ws = scratch.join("app");
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    for (path, text) in [
        ("Cargo.toml", manifest),
        ("src/main.rs", "fn main() {\n    println!(\"hi\");\n}\n"),
    ] {
        fs::create_dir_all(ws.join(path).parent().unwrap()).unwrap();
        fs::write(ws.join(path), text).unwrap();
    }
    let trial = || trial_command(&scratch, &ws, None, &["build"]);
    let outside = || files_outside(&ws, &ws.join("target"));
    let before = outside();
    // Each delay meets the trial at another moment: its lowering, its plan, or its compile. A new store each time
    // keeps the compile ahead.
    let mut stopped = 0;
    for delay in [0, 10, 40, 150, 400] {
        drop(fs::remove_dir_all(ws.join("target")));
        drop(fs::remove_dir_all(scratch.join("store")));
        let child = crate::spawn_interruptible(
            trial()
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null()),
        );
        std::thread::sleep(std::time::Duration::from_millis(delay));
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap();
        // A signal before subrosa takes interrupts ends it as the default action does, which a shell shows as 130.
        let status = child.wait_with_output().unwrap().status;
        let code = status
            .code()
            .or_else(|| (std::os::unix::process::ExitStatusExt::signal(&status) == Some(2)).then_some(130));
        assert!(matches!(code, Some(0 | 130)), "{delay} ms: {status:?}");
        stopped += usize::from(code == Some(130));
        assert_eq!(outside(), before, "{delay} ms");
        let next = trial().output().unwrap();
        assert_eq!(
            next.status.code(),
            Some(0),
            "{delay} ms: {}",
            String::from_utf8_lossy(&next.stderr)
        );
        assert_eq!(outside(), before, "{delay} ms");
    }
    assert_ne!(stopped, 0);
}

/// Each output directory of a trial in the checkout `ws`: each entry of `target/.subrosa/` but `links`, where a build on
/// macOS and Windows keeps the link of each link output (overview §3.3, "Trial").
fn trial_dirs(ws: &Path) -> Vec<std::path::PathBuf> {
    (fs::read_dir(ws.join("target/.subrosa")).unwrap().flatten())
        .map(|entry| entry.path())
        .filter(|path| path.file_name().is_some_and(|name| name != "links"))
        .collect()
}

/// Each file below the checkout `ws` with its bytes, but those below the directory `skip`: the files that a trial must
/// leave as they are.
fn files_outside(ws: &Path, skip: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let (mut held, mut dirs) = (Vec::new(), vec![ws.to_path_buf()]);
    while let Some(dir) = dirs.pop() {
        for path in fs::read_dir(dir).unwrap().flatten().map(|entry| entry.path()) {
            match path.is_dir() {
                true if path != skip => dirs.push(path),
                true => {}
                false => held.push((path.clone(), fs::read(&path).unwrap())),
            }
        }
    }
    held.sort();
    held
}

/// Contract (overview §3.3, "Trial"): the native files of a trial serve with no Cargo file beside them, as a stage of a
/// container copies them alone. With its Cargo files, a trial lowers again when its native files are not those of its
/// last lowering, and a manifest that the lowering does not give goes. Catches a trial that needs `Cargo.toml` once it
/// lowered, and a skeleton manifest that stays and joins the workspace. Oracle: the fixture, and the counts of the build
/// by hand: the store holds each output of the first build.
#[test]
fn the_native_files_of_a_trial_serve_alone_and_a_skeleton_goes() {
    let scratch = scratch::Scratch::new("trial-skeleton").unwrap();
    let ws = scratch.join("app");
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    for (path, text) in [
        ("Cargo.toml", manifest),
        ("src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n"),
    ] {
        fs::create_dir_all(ws.join(path).parent().unwrap()).unwrap();
        fs::write(ws.join(path), text).unwrap();
    }
    let sr = || {
        let output = trial_command(&scratch, &ws, None, &["build"]).output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        stderr.lines().find_map(support::build_outcome)
    };
    assert_eq!(sr().as_deref(), Some("profile=dev · 1 compiled, 0 reused"));
    let dirs = trial_dirs(&ws);
    let [out] = &dirs[..] else {
        panic!("one output directory: {dirs:?}");
    };
    let native = out.join(".manifests");
    let held = fs::read(native.join("subrosa.toml")).unwrap();
    // No Cargo file: the native files of the trial serve as they are.
    // The manifest waits in a directory that is no ancestor of the root.
    let away = scratch.join("away");
    fs::create_dir_all(&away).unwrap();
    fs::rename(ws.join("Cargo.toml"), away.join("Cargo.toml")).unwrap();
    assert_eq!(sr().as_deref(), Some("profile=dev · 0 compiled, 1 reused"));
    assert_eq!(fs::read(native.join("subrosa.toml")).unwrap(), held);
    // A skeleton manifest beside them, and no stamp of their lowering: the trial lowers again, and the skeleton goes.
    fs::rename(away.join("Cargo.toml"), ws.join("Cargo.toml")).unwrap();
    fs::create_dir_all(native.join("extra")).unwrap();
    fs::write(native.join("extra/subrosa.toml"), "[package]\nname = \"extra\"\n").unwrap();
    fs::remove_file(native.join(".lowered")).unwrap();
    assert_eq!(sr().as_deref(), Some("profile=dev · 0 compiled, 1 reused"));
    assert_eq!(
        (
            native.join("extra/subrosa.toml").exists(),
            fs::read(native.join("subrosa.toml")).unwrap()
        ),
        (false, held)
    );
}

/// Contract: in a trial, `sr query --view skeleton` writes the native files of the
/// lowering of the Cargo checkout, at their place below the output directory of the trial. It reads no index. The
/// skeleton holds each lock as the lowering gives it. Its stamp of the lowering names only the files that it holds as
/// they are. A stage that holds only the skeleton builds the third-party units with `sr build --deps --locked` as a
/// trial, and completes the lock of the trial. The next stage copies the Cargo files over it, as `COPY . .` does. It
/// lowers again, keeps the completed lock, reads no index, and compiles only the first-party unit. `--out` is the only
/// write outside the output directory. Catches a skeleton at the root, whose stripped manifests would serve the final
/// build, and a stamp line of a stripped manifest, so the trial does not lower again. Also catches a query that
/// resolves a lock against the index in each image build. Also catches a lowering that writes the translation of
/// `Cargo.lock` over the completed lock, so each build stage reads the index again (7.3 MB, measured).
/// Oracle: the fixture, by hand. The index is away for the query and for the final build. The deps build compiles the
/// build script of `leaf`, runs it, and compiles `leaf` and `mid`: 4 actions. The final build compiles `app` and reuses
/// the 4.
#[test]
fn a_trial_writes_a_skeleton_that_builds_its_dependencies_alone() {
    let scratch = scratch::Scratch::new("trial-deps").unwrap();
    let write = |path: &Path, text: &str| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let line = |name: &str, deps: &str, digit: char| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"1.0.0\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            digit.to_string().repeat(64)
        )
    };
    let leaf = r#"{"name":"leaf","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    let registry = scratch.join("registry");
    write(
        &registry.join("config.json"),
        "{\"dl\":\"https://static.crates.io/crates\"}",
    );
    write(&registry.join("le/af/leaf"), &line("leaf", "", '1'));
    write(&registry.join("3/m/mid"), &line("mid", leaf, '2'));
    let tree =
        |name: &str, digit: char| scratch.join(format!("store/src-v1/{name}-1.0.0-{}", digit.to_string().repeat(32)));
    let leaf = tree("leaf", '1');
    write(
        &leaf.join("Cargo.toml"),
        "[package]\nname = \"leaf\"\nversion = \"1.0.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n",
    );
    write(
        &leaf.join("build.rs"),
        "fn main() {\n    println!(\"cargo::rustc-check-cfg=cfg(built)\");\n    println!(\"cargo::rustc-cfg=built\");\n}\n",
    );
    write(&leaf.join("src/lib.rs"), "pub const BUILT: bool = cfg!(built);\n");
    let mid = tree("mid", '2');
    write(
        &mid.join("Cargo.toml"),
        "[package]\nname = \"mid\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[dependencies]\nleaf = \"1\"\n",
    );
    write(&mid.join("src/lib.rs"), "pub const BUILT: bool = leaf::BUILT;\n");
    let ws = scratch.join("app");
    write(
        &ws.join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nmid = \"1\"\n",
    );
    let registry_package = |name: &str, digit: char, deps: &str| {
        format!(
            "\n[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\n\
             source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{}\"\n{deps}",
            digit.to_string().repeat(64)
        )
    };
    write(
        &ws.join("Cargo.lock"),
        &format!(
            "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n\
             [[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"mid\",\n]\n{}{}",
            registry_package("leaf", '1', ""),
            registry_package("mid", '2', "dependencies = [\n \"leaf\",\n]\n")
        ),
    );
    write(
        &ws.join("src/main.rs"),
        "fn main() {\n    println!(\"{}\", mid::BUILT);\n}\n",
    );
    let sr = |args: &[&str]| {
        let output = trial_command(&scratch, &ws, Some(&registry), args).output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
        stderr.lines().find_map(support::build_outcome)
    };
    // The index is there only for the stage of the dependencies.
    let away = scratch.join("away");
    let out = scratch.join("skeleton");
    fs::rename(&registry, &away).unwrap();
    sr(&["query", "--view", "skeleton", "--out", &out.display().to_string()]);
    let mut entries: Vec<_> = fs::read_dir(&ws)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    entries.sort();
    assert_eq!(entries, ["Cargo.lock", "Cargo.toml", "src", "target"]);
    let native = fs::read_dir(out.join("target/.subrosa"))
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path()
        .join(".manifests");
    assert!(native.join("subrosa.toml").is_file() && native.join("subrosa.lock").is_file());
    let stamp = fs::read_to_string(native.join(".lowered")).unwrap();
    let named: Vec<&str> = (stamp.lines().filter_map(|line| line.split_once(' ')))
        .map(|(_, path)| path)
        .collect();
    assert_eq!(named, ["subrosa.lock"]);
    // Copies each file below `from` to its place below the root, but the directory `skip`, as `COPY . .` does.
    let copy = |from: &Path, skip: Option<&str>| {
        let mut dirs = vec![from.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                match entry.file_type().unwrap().is_dir() {
                    true if skip.is_some_and(|skip| path == from.join(skip)) => {}
                    true => dirs.push(path),
                    false => write(
                        &ws.join(path.strip_prefix(from).unwrap()),
                        &fs::read_to_string(&path).unwrap(),
                    ),
                }
            }
        }
    };
    // The stage of the dependencies holds the skeleton alone, at the path of the root.
    let checkout = scratch.join("checkout");
    fs::rename(&ws, &checkout).unwrap();
    copy(&out, None);
    fs::rename(&away, &registry).unwrap();
    assert_eq!(
        sr(&["build", "--deps", "--locked"]).as_deref(),
        Some("profile=dev · 4 compiled, 0 reused")
    );
    // The build stage copies the checkout over the stage of the dependencies, with no `target/`.
    copy(&checkout, Some("target"));
    fs::rename(&registry, &away).unwrap();
    assert_eq!(
        sr(&["build", "--locked"]).as_deref(),
        Some("profile=dev · 1 compiled, 4 reused")
    );
}

fn with_advisories(ws: &Path) -> String {
    fs::write(ws.join("fixed.gz"), include_bytes!("fixtures/advisory/fixed.tar.gz")).unwrap();
    let manifest = fs::read_to_string(ws.join("subrosa.toml")).unwrap();
    manifest
        + "\n[policy.supply-chain.snapshot]\nsource='fixed.gz'\nsha256='653a1fbe972c470ab548843fe86a77eff5af5ddfa4630e4ef7dd8e2ceeb5503f'\n"
}

/// Import must keep the license refusal for a locked optional dependency that the default build skips.
#[test]
fn import_keeps_the_full_lock_audit_without_a_cargo_policy() {
    let dir = imported_codec();
    let ws = dir.join("ws");
    fs::write(ws.join("subrosa.toml"), with_advisories(&ws)).unwrap();
    let (code, _, err) = native(&dir, &["audit", "--offline", "--deny-exit-code"]);
    assert_eq!(code, Some(4), "{err}");
    assert!(err.contains("package `other 1.0.0` violates `license`"), "{err}");
    assert!(err.contains("2 packages · full lock · audit only"), "{err}");
}

/// Contract: a finding of the full lock names the shortest path that ships, with the feature that adds an optional
/// package, and `sr why package` shows that path too. A member that nobody can publish needs no license. Catches a path
/// of the tests alone, which the license rule does not count, and the refusal of a fuzz crate after an import.
/// Oracle: cargo-deny 0.22.3 passes `ident` for the default features, and refuses it with `--all-features`.
#[test]
fn an_audit_names_the_path_that_counts() {
    let dir = scratch::Scratch::new("audit-path").unwrap();
    let ws = dir.join("ws");
    let package = |name: &str, rest: &str| format!("[package]\nname='{name}'\nversion='1.0.0'\nedition='2024'\n{rest}");
    write_files(
        &ws,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers=['glob','fuzz']\nexclude=['vendor']\nresolver='3'\n",
            ),
            (
                "rust-toolchain.toml",
                &format!("[toolchain]\nchannel='{}'\n", pinned::channel()),
            ),
            (
                "Cargo.lock",
                "version=4\n[[package]]\nname='fuzz'\nversion='1.0.0'\ndependencies=['glob']\n\
                 [[package]]\nname='glob'\nversion='1.0.0'\ndependencies=['ident','sample']\n\
                 [[package]]\nname='ident'\nversion='1.0.0'\n\
                 [[package]]\nname='sample'\nversion='1.0.0'\ndependencies=['ident']\n",
            ),
            (
                "glob/Cargo.toml",
                &package(
                    "glob",
                    "license='MIT'\n[dependencies]\nsample={path='../vendor/sample',optional=true}\n\
                     [dev-dependencies]\nident.path='../vendor/ident'\n[features]\nrandom=['dep:sample']\n",
                ),
            ),
            ("glob/src/lib.rs", ""),
            (
                "fuzz/Cargo.toml",
                &package("fuzz", "publish=false\n[dependencies]\nglob.path='../glob'\n"),
            ),
            ("fuzz/src/lib.rs", ""),
            (
                "vendor/sample/Cargo.toml",
                &package("sample", "license='MIT'\n[dependencies]\nident.path='../ident'\n"),
            ),
            ("vendor/sample/src/lib.rs", ""),
            ("vendor/ident/Cargo.toml", &package("ident", "license='Unicode-3.0'\n")),
            ("vendor/ident/src/lib.rs", ""),
            ("deny.toml", "[licenses]\nallow=['MIT']\n"),
        ],
    );
    let (code, _, err) = native(&dir, &["import", "--offline"]);
    assert_eq!(code, Some(0), "{err}");
    fs::write(ws.join("subrosa.toml"), with_advisories(&ws)).unwrap();
    let (code, _, err) = native(&dir, &["audit", "--offline"]);
    let errors: Vec<_> = err.lines().filter(|line| line.starts_with("error")).collect();
    let refused = "error[SR6020]: package `ident 1.0.0` violates `license`";
    assert_eq!((code, errors), (Some(1), vec![refused]), "{err}");
    let path = "required by full lock (glob/random → sample → ident, glob → ident)";
    assert!(err.contains(path), "{err}");
    let (code, out, err) = native(&dir, &["why", "package", "ident", "--offline"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("path: glob → sample 1.0.0 → ident 1.0.0\n"), "{out}");
}

/// Contract: an imported policy judges the graph that cargo-deny judges. `kit` names `bond` below `cfg(any())`, and also as
/// an optional dependency whose feature is off, as `zerocopy` names its derive crate. It names `spare` only as
/// `spare?/std`. Only the tests and the Windows code of `app` use `leaf` without `kit`. Catches the refusal of a package
/// that no build has, and of one through a parent that the graph does not hold.
/// Oracle: cargo-deny 0.22.3 passes the first policy, and refuses `leaf` alone for the other two.
#[test]
fn an_imported_policy_judges_the_graph_of_cargo_deny() {
    let package = |name: &str, license: &str, rest: &str| {
        format!("[package]\nname='{name}'\nversion='1.0.0'\nedition='2024'\nlicense='{license}'\n{rest}")
    };
    let locked =
        |name: &str, deps: &str| format!("[[package]]\nname='{name}'\nversion='1.0.0'\ndependencies=[{deps}]\n");
    let lock = [
        ("app", "'kit','leaf'"),
        ("bond", ""),
        ("kit", "'bond','leaf','spare'"),
        ("leaf", ""),
        ("spare", ""),
    ]
    .map(|(name, deps)| locked(name, deps));
    let linux = "targets=['x86_64-unknown-linux-gnu']\n";
    for (name, targets, wrapper, refused) in [
        ("judged-linux", linux, "kit", false),
        ("judged-wrapper", linux, "other", true),
        ("judged-each", "", "kit", true),
    ] {
        let dir = scratch::Scratch::new(name).unwrap();
        let ws = dir.join("ws");
        write_files(
            &ws,
            &[
                (
                    "Cargo.toml",
                    "[workspace]\nmembers=['app']\nexclude=['vendor']\nresolver='3'\n",
                ),
                (
                    "rust-toolchain.toml",
                    &format!("[toolchain]\nchannel='{}'\n", pinned::channel()),
                ),
                ("Cargo.lock", &format!("version=4\n{}", lock.concat())),
                (
                    "app/Cargo.toml",
                    &package(
                        "app",
                        "MIT",
                        "[dependencies]\nkit={path='../vendor/kit',features=['std']}\n\
                         [dev-dependencies]\nleaf.path='../vendor/leaf'\n\
                         [target.'cfg(windows)'.dependencies]\nleaf.path='../vendor/leaf'\n",
                    ),
                ),
                ("app/src/lib.rs", ""),
                (
                    "vendor/kit/Cargo.toml",
                    &package(
                        "kit",
                        "MIT",
                        "[dependencies]\nbond={path='../bond',optional=true}\nleaf.path='../leaf'\n\
                         spare={path='../spare',optional=true}\n[target.'cfg(any())'.dependencies]\nbond.path='../bond'\n\
                         [features]\nderive=['dep:bond']\nstd=['spare?/std']\n",
                    ),
                ),
                ("vendor/kit/src/lib.rs", ""),
                ("vendor/bond/Cargo.toml", &package("bond", "ISC", "")),
                ("vendor/bond/src/lib.rs", ""),
                ("vendor/leaf/Cargo.toml", &package("leaf", "MIT", "")),
                ("vendor/leaf/src/lib.rs", ""),
                (
                    "vendor/spare/Cargo.toml",
                    &package("spare", "ISC", "[features]\nstd=[]\n"),
                ),
                ("vendor/spare/src/lib.rs", ""),
                (
                    "deny.toml",
                    &format!(
                        "[graph]\n{targets}exclude-dev=true\n[licenses]\nallow=['MIT']\n\
                         [bans]\ndeny=['bond','spare',{{crate='leaf',wrappers=['{wrapper}']}}]\n"
                    ),
                ),
            ],
        );
        let (code, _, err) = native(&dir, &["import", "--offline"]);
        assert_eq!(code, Some(0), "{err}");
        fs::write(ws.join("subrosa.toml"), with_advisories(&ws)).unwrap();
        let (code, _, err) = native(&dir, &["audit", "--offline"]);
        let errors: Vec<_> = err.lines().filter(|line| line.starts_with("error")).collect();
        let leaf = "error[SR6020]: package `leaf 1.0.0` violates `denied-package`";
        let expected = if refused { vec![leaf] } else { Vec::new() };
        assert_eq!((code, errors), (Some(i32::from(refused)), expected), "{name}: {err}");
    }
}

/// Import preserves each package license, wrapper restriction, and feature rule. Unsupported settings name each leaf.
#[test]
fn importing_supply_policy_preserves_requirements_and_reports_each_leaf() {
    let scratch = scratch::Scratch::new("import-supply-policy").unwrap();
    let root = scratch.join("workspace");
    let deny = include_str!("../deny.toml")
        .replace(
            "[bans.std-replacements]",
            "[bans.std-replacements]\nrust-version='1.69'\nignore-rust-version='transitive'\nignore=[{crate='once_cell@1.21.4',reason='keep the fallible API'}]",
        )
        .replace(
            "[graph]",
            "[graph]\nfeatures=['example/extra']\nexclude-dev=true\nexclude-unpublished=true\nexclude=['other@1.0.0']",
        )
        .replace(
            "[sources]",
            "[sources]\nrequired-git-spec='tag'\nunused-allowed-org='deny'\nprivate=['https://example.org/team']",
        )
        .replace(
            "[licenses]",
            "[licenses]\nclarify=[{crate='legacy@1.2.0', expression='MIT', license-files=[{path='LICENSE',hash=1},{path='NOTICE',hash=2}]}]\nprivate={ignore=true,ignore-sources=['https://example.org/private']}",
        )
        .replace(
            "[advisories]",
            "[advisories]\nmaximum-db-staleness='PT129600.25S'\ndisable-yank-checking=true\nignore-expiry='2027-12-31'\nignore=[{id='RUSTSEC-2026-0013',reason='timed',expiry='P30D'},{id='RUSTSEC-2026-0010',reason='unreachable',expiry='2028-02-29'},{id='RUSTSEC-2026-0011',reason='disabled'},{id='RUSTSEC-2026-0012',expiry='2029-01-01'},'legacy@1.0.1']",
        )
        .replace(
            "[bans]",
            "[bans]\nallow=['example@1.0.0']\nallow-workspace=true\nworkspace-default-features='warn'\nexternal-default-features='deny'",
        )
        .replace("crate = \"rscrypto\"", "crate = 'rscrypto:>=0.1'")
        .replace("crate = \"cmake\"", "crate = 'cmake', use-instead='native'")
        .replace("allow-git = [", "allow-git = [\"file:///local/policy-fixture\", ")
        .replace("deny = [", "deny = [\"legacy@1.2.3\", {crate=\"older:>=1.1, <2\"}, ");
    write_files(
        &root,
        &[
            (
                "Cargo.toml",
                "[package]\nname='native'\nversion='1.0.0'\nedition='2024'\nlicense.workspace=true\n[workspace]\nmembers=['example']\n[workspace.package]\nlicense='MIT'\n",
            ),
            (
                "example/Cargo.toml",
                "[package]\nname='example'\nversion='1.0.0'\nedition='2024'\n",
            ),
            ("example/src/lib.rs", ""),
            ("src/lib.rs", "pub const VALUE:u8=1;\n"),
            (".cargo/deny.toml", &deny),
            (
                ".cargo/audit.toml",
                "[advisories]\nignore=['RUSTSEC-2026-9999']\n[database]\noptions={one=1,two=2}\n",
            ),
        ],
    );
    let output = crate::support::sr(&root)
        .args(["--set", "dist=", "import", "--format", "json"])
        .output()
        .unwrap();
    let report = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(0), "{report}");
    let native = fs::read_to_string(root.join("subrosa.toml")).unwrap();
    assert!(!native.contains("file:///local/policy-fixture"));
    assert!(!native.contains("required ="), "{native}");
    let example = fs::read_to_string(root.join("example/Cargo.toml")).unwrap();
    assert!(!example.lines().any(|line| line.starts_with("license")), "{example}");
    assert!(native.contains("license = \"MIT\""));
    let day = review_day();
    for expected in [
        "exclude-dev = true",
        "exclude-unpublished = true",
        "graph-exclude = [\"other@1.0.0\"]",
        "audit-full-lock = true",
        "license-exclude-dev = true",
        "duplicates-exclude-dev = true",
        "scope = \"full-lock\"",
        "version = \"=1.2.3\"",
        "version = \">=1.1, <2\"",
        "via = [\"libfuzzer-sys\"]",
        "via = [\"jobserver\"]",
        "package = \"rscrypto\"",
        "graph-features = [\"example/extra\"]",
        "required-git-spec = \"tag\"",
        "unused-allowed-org = \"deny\"",
        "private-sources = [\"https://example.org/team\"]",
        "private-license-sources = [\"https://example.org/private\"]",
        "workspace-default-features = \"warn\"",
        "external-default-features = \"deny\"",
        "package = \"legacy\", version = \"=1.2.0\", file = \"LICENSE\", xxh32 = 1",
        "package = \"legacy\", version = \"=1.2.0\", file = \"NOTICE\", xxh32 = 2",
        r#"max-snapshot-age = "PT129600.25S""#,
        "yanked = \"allow\"",
        r#"rule = "RUSTSEC-2026-0013", reason = "timed", expires = "P30D""#,
        "rule = \"RUSTSEC-2026-0011\", reason = \"disabled\", expires = 2028-01-01",
        "rule = \"RUSTSEC-2026-0012\", reason = \"imported from .cargo/deny.toml\", expires = 2029-01-02",
        "rule = \"RUSTSEC-2026-0010\", reason = \"unreachable\", expires = 2028-03-01",
        "package = \"legacy\", version = \"=1.0.1\", rule = \"yanked\"",
        "allow-workspace = true",
        "allow = [{ package = \"example\", version = \"=1.0.0\" }]",
        "package = \"rscrypto\", version = \">=0.1\"",
        "Use `native` instead",
        "package = \"unicode-ident\", version = \"=1.0.27\", rule = \"license:Unicode-3.0\"",
        "exact = true",
        "wildcards = \"deny\"",
        "license-confidence = 0.93",
        "std-replacements = \"warn\"",
        "std-scope = \"workspace\"",
        "std-rust-version = \"1.69\"",
        "std-ignore-rust-version = \"transitive\"",
        "package = \"once_cell\", version = \"=1.21.4\", rule = \"std-replacements\", reason = \"keep the fallible API\"",
        &format!("rule = \"RUSTSEC-2026-9999\", reason = \"imported from .cargo/audit.toml\", expires = {day}"),
    ] {
        assert!(native.contains(expected), "{expected}: {native}");
    }
    assert!(report.contains(".cargo/deny.toml"));
    for path in [
        "sources.allow-git[0]",
        "database.options.one",
        "database.options.two",
        "licenses.exceptions[0]",
        "advisories.ignore",
    ] {
        assert!(report.contains(path), "{path}: {report}");
    }
}

/// A Cargo workspace check diagnoses every selected package. Missing member manifests stop the check.
/// A type error identifies the selected member for bracket, recursive, hidden, and literal paths.
/// The refusal of a member outside the directory of the workspace names the way out, as for the `dev-bins` of agave.
#[test]
fn workspace_check_reports_errors_in_every_cargo_member_pattern() {
    let dir = scratch::Scratch::new("workspace-patterns").unwrap();
    let ws = dir.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(
        ws.join("rust-toolchain.toml"),
        format!("[toolchain]\nchannel='{}'\n", pinned::channel()),
    )
    .unwrap();
    fs::write(ws.join("src/lib.rs"), "").unwrap();
    let package = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2024\"\n");
    for (path, name) in [
        ("crates/b", "bracket"),
        ("hidden/.unit", "hidden"),
        ("nested/deep/unit", "deep"),
        ("..tool", "tool"),
    ] {
        let member = ws.join(path);
        fs::create_dir_all(member.join("src")).unwrap();
        fs::write(member.join("Cargo.toml"), package(name)).unwrap();
        fs::write(member.join("src/lib.rs"), "pub const BROKEN: u32 = \"seven\";\n").unwrap();
    }
    fs::create_dir(ws.join("empty")).unwrap();
    for (pattern, expected) in [
        ("crates/[ab]", "E0308"),
        ("hidden/*", "E0308"),
        ("nested/**/unit", "E0308"),
        ("..tool", "E0308"),
        ("absent", "SR1011"),
        ("empt?", "Cargo.toml"),
        ("../beside", "build this workspace with Cargo"),
    ] {
        fs::write(
            ws.join("Cargo.toml"),
            format!(
                "{}[workspace]\nresolver = \"3\"\nmembers = [\"{pattern}\"]\n",
                package("top")
            ),
        )
        .unwrap();
        let (code, output, errors) = native(&dir, &["--offline", "check", "--workspace"]);
        assert_eq!(code, Some(1), "{pattern}: {output} {errors}");
        assert!(
            errors.contains(expected) || output.contains(expected),
            "{pattern}: {output} {errors}"
        );
    }
}

/// A read-only Cargo audit must name each gap once, including the implicit executable scan. An empty store
/// exposes an attempted fetch. The complete tree catches generated manifests under target or beside Cargo.toml.
/// The URL of the RustSec database is no gap, because each audit reads that database.
#[test]
fn audit_refuses_unconverted_rules_without_changing_the_checkout() {
    let scratch = scratch::Scratch::new("audit-policy").unwrap();
    let ws = scratch.join("project");
    write_files(
        &ws,
        &[
            (
                "Cargo.toml",
                "[package]\nname='review'\nversion='0.1.0'\nedition='2021'\nlicense='MIT'\n",
            ),
            ("Cargo.lock", "version=4\n[[package]]\nname='review'\nversion='0.1.0'\n"),
            ("src/lib.rs", ""),
            (
                "build.rs",
                "compile_error!(\"the audit must never compile this script\");\n",
            ),
            (
                "deny.toml",
                "[graph]\nexclude-dev=true\n[advisories]\ndb-urls=['https://example.org/team','https://secret@example.org/untrusted','https://github.com/RustSec/advisory-db.git']\n[bans.build]\ninterpreted='deny'\ninclude-dependencies=true\nbypass=[{crate='review',build-script-hash='invalid'}]\n",
            ),
            (
                ".cargo/audit.toml",
                "[database]\nstale=true\nurl='https://example.org/other'\n[output]\ndeny=['yanked']\n",
            ),
        ],
    );
    let before = tree(&ws);
    let output = support::sr(&ws)
        .args([
            "audit",
            "--offline",
            "--format",
            "json",
            "--set",
            &format!("store={}", scratch.join("store").display()),
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("https://example.org/team") && stdout.contains("https://example.org/other"));
    assert!(!stdout.contains("secret@"));
    let mut messages: Vec<_> = stdout
        .lines()
        .map(|line| {
            let record = json::Json::parse(line);
            assert_eq!(record.get("code").text(), "SR3003", "{stdout}");
            assert_eq!(record.get("severity").text(), "error");
            record.get("message").text().to_owned()
        })
        .collect();
    messages.sort();
    assert_eq!(
        messages,
        [
            ".cargo/audit.toml: database.stale is not imported as written",
            ".cargo/audit.toml: database.url is not imported as written",
            ".cargo/audit.toml: output.quiet is not imported as written",
            "deny.toml: advisories.db-urls[0] is not imported as written",
            "deny.toml: advisories.db-urls[1] is not imported as written",
            "deny.toml: bans.build.bypass[0].build-script-hash is not imported as written",
        ]
    );
    assert_eq!(tree(&ws), before);
}

/// The translation makes a workspace for the fuzz crate of a package. The first audit must read that shape, and not
/// refuse a table that the user did not write. Offline with an empty store, it then stops at the RustSec snapshot.
#[test]
fn a_first_audit_reads_the_workspace_of_a_fuzz_crate() {
    let dir = scratch::Scratch::new("audit-fuzz").unwrap();
    write_files(
        &dir.join("ws"),
        &[
            ("Cargo.toml", "[package]\nname='app'\nversion='1.0.0'\nedition='2024'\n"),
            ("Cargo.lock", "version=4\n[[package]]\nname='app'\nversion='1.0.0'\n"),
            ("src/lib.rs", ""),
            (
                "fuzz/Cargo.toml",
                "[package]\nname='app-fuzz'\nversion='0.0.0'\nedition='2024'\n[package.metadata]\ncargo-fuzz=true\n\
                 [[bin]]\nname='one'\npath='fuzz_targets/one.rs'\n",
            ),
            ("fuzz/fuzz_targets/one.rs", "fn main() {}\n"),
        ],
    );
    let (code, out, err) = native(&dir, &["audit", "--offline", "--format", "json"]);
    assert_eq!(code, Some(1), "{out} {err}");
    let record = json::Json::parse(out.trim_end());
    assert_eq!(record.get("code").text(), "SR6019", "{out}");
    let message = record.get("message").text();
    assert!(
        message.starts_with("the supply-chain check needs RustSec snapshot "),
        "{out}"
    );
}

/// The day that is 90 days after today: an import of today ends an exception with no date there.
fn review_day() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let today = i64::try_from(now.unwrap().as_secs() / 86_400).unwrap();
    let day = subrosa::format::toml::Date::from_unix_days(today + 90);
    format!("{:04}-{:02}-{:02}", day.year, day.month, day.day)
}

/// An ignore with no date must not drop the other Cargo Audit settings, and the export accepts it until its last day.
#[test]
fn an_ignored_advisory_gets_a_date_and_preserves_the_yank_policy() {
    let dir = scratch::Scratch::new("pending-advisory").unwrap();
    let ws = dir.join("ws");
    write_files(
        &ws,
        &[
            ("Cargo.toml", "[package]\nname='app'\nversion='1.0.0'\nedition='2024'\n"),
            ("src/lib.rs", ""),
            (
                ".cargo/audit.toml",
                "[advisories]\nignore=['RUSTSEC-2026-9997']\n[yanked]\nenabled=false\n",
            ),
        ],
    );
    let (code, out, err) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{out} {err}");
    let day = review_day();
    for expected in [
        ".cargo/audit.toml: advisories.ignore[0]",
        &format!(r#"exception for "RUSTSEC-2026-9997" has no date, so it ends on {day}"#),
        "policy.supply-chain.exceptions[0]",
    ] {
        assert!(err.contains(expected), "{err}");
    }
    let text = fs::read_to_string(ws.join("subrosa.toml")).unwrap();
    let row = format!(r#"rule = "RUSTSEC-2026-9997", reason = "imported from .cargo/audit.toml", expires = {day}"#);
    assert!(text.contains(&row), "{text}");
    assert!(
        text.contains(
            r#"".cargo/audit.toml" = "[advisories]\nignore=['RUSTSEC-2026-9997']\n[yanked]\nenabled=false\n""#
        ),
        "{text}"
    );
    let (code, out, err) = native(&dir, &["export", "--check"]);
    assert_eq!(code, Some(0), "{out} {err}");
}

/// Export must restore both imported policies exactly. A shadow file or an edit on either side must stop export.
#[test]
fn cargo_policy_round_trip_refuses_drift() {
    let dir = scratch::Scratch::new("cargo-policy-export").unwrap();
    let ws = dir.join("ws");
    let policies = [
        (
            ".cargo/deny.toml",
            "# reviewed\r\n[advisories]\r\ndb-path='/tmp/team'\r\ngit-fetch-with-cli=true\r\n[licenses]\r\nallow=['MIT']\r\n[bans]\r\nwildcards='deny'\r\n",
        ),
        (".cargo/audit.toml", "[advisories]\nignore=[] # no exceptions\n"),
    ];
    write_files(
        &ws,
        &[
            (
                "Cargo.toml",
                "[package]\nname='example'\nversion='1.0.0'\nedition='2024'\nlicense='MIT'\n",
            ),
            ("src/lib.rs", ""),
        ],
    );
    write_files(&ws, &policies);
    let run = |args: &[&str], status| {
        let (code, out, err) = native(&dir, args);
        assert_eq!(code, Some(status), "{out} {err}");
        if status == 1 {
            assert!(err.contains("SR3014"), "{err}");
        }
    };
    run(&["import"], 0);
    for (path, text) in policies {
        assert_eq!(fs::read(ws.join(path)).unwrap(), text.as_bytes());
        fs::remove_file(ws.join(path)).unwrap();
    }
    run(&["export", "--check"], 1);
    run(&["export"], 0);
    for (path, text) in policies {
        assert_eq!(fs::read(ws.join(path)).unwrap(), text.as_bytes());
    }
    fs::write(ws.join("deny.toml"), "[licenses]\nallow=[]\n").unwrap();
    run(&["export", "--check"], 1);
    fs::remove_file(ws.join("deny.toml")).unwrap();
    let edited = "[advisories]\nignore=['RUSTSEC-2026-9999']\n";
    fs::write(ws.join(policies[1].0), edited).unwrap();
    run(&["export"], 1);
    assert_eq!(fs::read_to_string(ws.join(policies[1].0)).unwrap(), edited);
    write_files(&ws, &policies);
    let manifest = ws.join("subrosa.toml");
    let changed = fs::read_to_string(&manifest)
        .unwrap()
        .replace("wildcards = \"deny\"", "wildcards = \"allow\"");
    fs::write(manifest, changed).unwrap();
    run(&["export", "--check"], 1);
}

/// A license exception holds from the import on, also after a review. Each license keeps its scope and the original Cargo bytes.
#[test]
fn license_review_survives_export_without_granting_a_different_exception() {
    let dir = scratch::Scratch::new("license-review").unwrap();
    let ws = dir.join("ws");
    let policy = "# owner\r\n[licenses]\r\nallow=['MIT']\r\nexceptions=[{crate='app',allow=['ISC','Zlib']}]\r\n";
    write_files(
        &ws,
        &[
            (
                "Cargo.toml",
                "[package]\nname='app'\nversion='1.0.0'\nedition='2024'\nlicense='ISC'\n",
            ),
            ("src/lib.rs", ""),
            ("deny.toml", policy),
        ],
    );
    let run = |args: &[&str], error: Option<&str>| {
        let (code, out, err) = native(&dir, args);
        assert_eq!(code, Some(i32::from(error.is_some())), "{out} {err}");
        if let Some(why) = error {
            assert!(err.contains(why), "{err}");
        }
    };
    let (code, out, err) = native(&dir, &["import", "--format", "json"]);
    assert_eq!(code, Some(0), "{out} {err}");
    for (rule, index) in [("license:ISC", 0), ("license:Zlib", 1)] {
        assert!(
            out.lines()
                .any(|line| line.contains("deny.toml: licenses.exceptions[0]")
                    && line.contains(rule)
                    && line.contains(r#"on \"app\""#)
                    && line.contains(&format!("policy.supply-chain.exceptions[{index}]"))),
            "{out}"
        );
    }
    run(&["export", "--check"], None);
    let manifest = ws.join("subrosa.toml");
    let reviewed = (fs::read_to_string(&manifest).unwrap())
        .replace("imported from deny.toml", "Reviewed the license of app")
        .replace(&review_day(), "2999-01-01");
    fs::write(&manifest, &reviewed).unwrap();
    run(&["export", "--check"], None);
    fs::remove_file(ws.join("deny.toml")).unwrap();
    run(&["export"], None);
    assert_eq!(fs::read(ws.join("deny.toml")).unwrap(), policy.as_bytes());
    assert_eq!(fs::read_to_string(&manifest).unwrap(), reviewed);
    fs::write(
        &manifest,
        reviewed.replacen("package = \"app\"", "package = \"other\"", 1),
    )
    .unwrap();
    run(&["export"], Some("SR3014"));
    fs::write(&manifest, reviewed.replacen("2999-01-01", "2000-01-01", 1)).unwrap();
    run(&["export", "--check"], Some("expired"));
    run(&["export"], Some("expired"));
    assert_eq!(fs::read(ws.join("deny.toml")).unwrap(), policy.as_bytes());
}

/// Contract: an exception that `cargo deny` accepts with no reason and no date holds for 90 days after the import. A build
/// that enforces the policy passes, and from the last day it stops until a person reviews the exception. Catches an
/// import that turns the exception off, so that the first check of the team fails, and an exception that never ends.
/// Oracle: cargo-deny accepts the policy of the fixture, and the owner set the 90 days.
#[test]
fn a_build_accepts_an_imported_exception_until_its_last_day() {
    let dir = scratch::Scratch::new("dated-exception").unwrap();
    let ws = dir.join("ws");
    write_files(
        &ws,
        &[
            (
                "Cargo.toml",
                "[package]\nname='app'\nversion='1.0.0'\nedition='2024'\nlicense='ISC'\n",
            ),
            ("src/lib.rs", ""),
            ("deny.toml", "[licenses]\nexceptions=[{crate='app',allow=['ISC']}]\n"),
        ],
    );
    let (code, out, err) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{out} {err}");
    let pin = format!("toolchains.stable={}", pinned::sysroot());
    let build = ["--set", &pin, "build", "--offline", "--locked"];
    let required =
        with_advisories(&ws).replace("[policy]\n", "[policy]\nrequired = ['check', 'test', 'supply-chain']\n");
    fs::write(ws.join("subrosa.toml"), &required).unwrap();
    let (code, out, err) = native(&dir, &build);
    assert_eq!(code, Some(0), "{out} {err}");
    let ended = required.replace(&review_day(), "2026-01-01");
    assert_ne!(ended, required);
    fs::write(ws.join("subrosa.toml"), ended).unwrap();
    let (code, out, err) = native(&dir, &build);
    assert_eq!(code, Some(1), "{out} {err}");
    assert!(err.contains("expired-exception"), "{err}");
}

/// Export must retain a supplied reason and the inclusive last day of a Cargo ignore when the reviewer fills the gap.
#[test]
fn advisory_review_preserves_the_supplied_fields() {
    let dir = scratch::Scratch::new("review-advisory").unwrap();
    let ws = dir.join("ws");
    let policy = "[advisories]\nignore=[{id='RUSTSEC-2026-9999',reason='No parser'},{id='RUSTSEC-2026-9998',expiry='2998-12-31'},'legacy@1.0.1']\n[bans.std-replacements]\nignore=[{crate='once_cell@1.21.4',reason='Fallible API'}]\n";
    write_files(
        &ws,
        &[
            ("Cargo.toml", "[package]\nname='app'\nversion='1.0.0'\nedition='2024'\n"),
            ("src/lib.rs", ""),
            ("deny.toml", policy),
        ],
    );
    let (code, out, err) = native(&dir, &["import"]);
    assert_eq!(code, Some(0), "{out} {err}");
    let day = review_day();
    for (exception, index) in [
        (r#""RUSTSEC-2026-9999""#, 0),
        (r#""yanked" on "legacy" (=1.0.1)"#, 2),
        (r#""std-replacements" on "once_cell" (=1.21.4)"#, 3),
    ] {
        let dated = format!("the exception for {exception} has no date, so it ends on {day}");
        assert!(err.contains(&dated), "{err}");
        assert!(err.contains(&format!("exceptions[{index}]")), "{err}");
    }
    assert!(!err.contains("RUSTSEC-2026-9998"), "{err}");
    let manifest = ws.join("subrosa.toml");
    let reviewed = (fs::read_to_string(&manifest).unwrap())
        .replace("imported from deny.toml", "Feature disabled")
        .replace(&day, "2999-01-01");
    fs::write(&manifest, &reviewed).unwrap();
    let (code, out, err) = native(&dir, &["export", "--check"]);
    assert_eq!(code, Some(0), "{out} {err}");
    for change in [
        reviewed.replace("reason = \"No parser\"", "reason = \"Other\""),
        reviewed.replace(
            "Feature disabled\", expires = 2999-01-01",
            "Feature disabled\", expires = 2999-01-02",
        ),
    ] {
        fs::write(&manifest, change).unwrap();
        let (code, out, err) = native(&dir, &["export"]);
        assert_eq!(code, Some(1), "{out} {err}");
        assert!(err.contains("SR3014"), "{err}");
    }
    // The fixture dates the advisory on 2026-01-01. One day after publication has passed.
    fs::write(
        ws.join("affected.gz"),
        include_bytes!("fixtures/advisory/affected.tar.gz"),
    )
    .unwrap();
    let snapshot = "[policy.supply-chain.snapshot]\nsource='affected.gz'\nsha256='e9f1a49561884c9027bf77ac9ca7268b844d91dc5e4ed6df36cf07cd795d71ad'";
    let relative = reviewed.replacen("2999-01-01", "\"P1D\"", 1);
    fs::write(&manifest, format!("{relative}\n{snapshot}\n")).unwrap();
    let (code, out, err) = native(&dir, &["export", "--check", "--offline"]);
    assert_eq!(code, Some(1), "{out} {err}");
    assert!(err.contains("RUSTSEC-2026-9999` expired"), "{err}");
    assert_eq!(fs::read_to_string(ws.join("deny.toml")).unwrap(), policy);
}
