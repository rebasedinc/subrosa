//! The comparison of a worktree, and the selection of `--since`.

use super::Scratch;
use super::age;
use super::diagnostics_of;
use super::git;
use super::json::Json;
use super::pinned;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::Command;

/// Contract: restored CLI state rechecks the private linker capability in an embedded caller.
/// Catches a reused CLI lowering or an ignored entry capability, which sends a private role to the test binary.
/// The public state codec re-encodes the CLI state for the consumer's executable identity.
/// Oracle: the state loads, only the binary links again, and the fixture program prints `hi`.
#[cfg(windows)]
#[test]
fn restored_msvc_state_rechecks_the_embedded_linker_capability() {
    use std::sync::Arc;
    use subrosa::{
        engine::{Counts, inputs::Variables},
        format::state,
        ops::query::{self, Request, State},
        plan,
        sys::rt::Runtime,
        toolchain::Mode,
    };

    if let Some(root) = std::env::var_os("SUBROSA_TEST_MSVC_ROOT") {
        let root = PathBuf::from(root);
        let sysroot = std::env::var("SUBROSA_TEST_MSVC_SYSROOT").unwrap();
        let mut set = vec![("store".into(), root.join("store").display().to_string())];
        set.extend(pinned::keys(pinned::channel(), &sysroot));
        let env = Variables::of_process();
        let counts = Arc::new(Counts::default());
        let request = Request {
            start: &root,
            env: &env,
            set: &set,
            explain: false,
            counts: &counts,
            locked: false,
            held: None,
            worker: Default::default(),
            verify_reuse: false,
        };
        let producer = fs::read(std::env::var_os("SUBROSA_TEST_MSVC_STATE").unwrap()).unwrap();
        let declared = || {
            Runtime::new()
                .unwrap()
                .run(async |runtime| query::declared(runtime, &request, None).await)
        };
        drop(declared().result.unwrap());
        let consumer = declared();
        drop(consumer.result.unwrap());
        let State::Loaded(path) = consumer.run.state else {
            panic!("the consumer state must load before the fixture replaces it");
        };
        let consumer = fs::read(&path).unwrap();
        let build = |bytes: &[u8]| {
            let mut decoder = state::Decoder::new(bytes);
            decoder.take(8)?;
            decoder.u32()?;
            decoder.str().map(str::to_owned)
        };
        let (mut header, body) = state::open(&producer, &build(&producer).unwrap()).unwrap();
        let (consumer, _) = state::open(&consumer, &build(&consumer).unwrap()).unwrap();
        header.build = consumer.build;
        let mut bytes = state::header(&header, Vec::new());
        let start = bytes.len();
        bytes.extend_from_slice(body);
        state::seal(&mut bytes, start);
        fs::write(path, bytes).unwrap();
        let answer = Runtime::new().unwrap().run(async |runtime| {
            query::execute(
                runtime,
                &request,
                (&plan::Request::default(), None),
                Mode::Build,
                false,
                None,
            )
            .await
        });
        assert!(matches!(&answer.run.state, State::Loaded(_)), "{:?}", answer.run.state);
        assert!(answer.warnings.is_empty(), "{:?}", answer.warnings);
        let built = answer.result.unwrap();
        drop(built.outcome.unwrap());
        // Each action that ran, with the input that changed since the build of the CLI.
        let log = &built.report.log;
        let ran: Vec<_> = (log.reasons.iter())
            .map(|(action, why)| (log.name(*action), why))
            .collect();
        assert_eq!(built.report.ran, 1, "{ran:?}");
        let output = Command::new(root.join("target/debug/app.exe")).output().unwrap();
        assert_eq!((output.status.code(), output.stdout), (Some(0), b"hi\n".to_vec()));
        return;
    }

    let scratch = Scratch::new("msvc-embedding");
    let cli = scratch.sr(&["build", "--format", "json"]);
    assert_eq!(cli.status.code(), Some(0));
    let state = scratch.sr(&["query", "--format", "json", "--explain"]);
    assert_eq!(state.status.code(), Some(0));
    let state = String::from_utf8(state.stdout).unwrap();
    let state = Json::parse(state.lines().last().unwrap());
    let state = state.get("state").text().strip_prefix("loaded ").unwrap();
    let template = scratch.command(&[]);
    let name = "since::restored_msvc_state_rechecks_the_embedded_linker_capability";
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .current_dir(&scratch.0)
        .env_clear()
        .envs(template.get_envs().filter_map(|(name, value)| Some((name, value?))))
        .env("SUBROSA_TEST_MSVC_ROOT", &*scratch.0)
        .env("SUBROSA_TEST_MSVC_STATE", state)
        .env("SUBROSA_TEST_MSVC_SYSROOT", pinned::sysroot())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let passed = format!("test {name} ... ok");
    assert!(
        output.status.success() && stdout.lines().any(|line| line == passed),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A repository for `--since`: `app` and `tool` link `util`, and `solo` includes `data/words.txt`, a file
/// of no package. Each one is a member. The store, `target/`, and `*.log` are ignored. Its one commit holds each file.
fn since_fixture(name: &str) -> Scratch {
    let scratch = Scratch::new(name);
    let pin = pinned::channel();
    let root =
        format!("[workspace]\nmembers = [\"util\", \"app\", \"tool\", \"solo\"]\n\n[toolchain]\nchannel = \"{pin}\"\n");
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "util/src/lib.rs",
        "mod parts;\n\npub fn greet() -> &'static str {\n    parts::word()\n}\n",
    );
    scratch.write(
        "util/src/parts/mod.rs",
        "mod extra;\n\npub fn word() -> &'static str {\n    extra::WORD\n}\n",
    );
    scratch.write("util/src/parts/extra.rs", "pub const WORD: &str = \"hi\";\n");
    scratch.write(
        "tool/subrosa.toml",
        "[package]\nname = \"tool\"\n\n[deps]\nutil = true\n",
    );
    scratch.write(
        "tool/src/main.rs",
        "fn main() {\n    println!(\"{}!\", util::greet());\n}\n",
    );
    scratch.write("solo/subrosa.toml", "[package]\nname = \"solo\"\n");
    scratch.write(
        "solo/src/lib.rs",
        "pub const WORDS: &str = include_str!(\"../../data/words.txt\");\n",
    );
    scratch.write("data/words.txt", "one two\n");
    scratch.write(".gitignore", "/store/\n/target/\n*.log\n");
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    scratch
}

/// The exit status of `sr check --all-contexts -p subject` with `args`, then the code and severity, the message, the
/// notes, and the help of each SR4016 or SR4017.
pub(super) fn unused_findings(scratch: &Scratch, args: &[&str]) -> (Option<i32>, Vec<[String; 4]>) {
    let command = ["check", "--all-contexts", "-p", "subject", "--format", "json"];
    let output = scratch.sr(&[&command[..], args].concat());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let findings = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .filter(|record| matches!(record.get("code").text(), "SR4016" | "SR4017"))
        .map(|record| {
            [
                format!("{} {}", record.get("code").text(), record.get("severity").text()),
                record.get("message").text().to_owned(),
                record.get("notes").texts().join("\n"),
                record.get("help").texts().join("\n"),
            ]
        })
        .collect();
    (output.status.code(), findings)
}

/// Each unit of `sr query evidence --fact unused-externs` with `args` as `<crate> <coverage> <unused aliases>`, sorted.
/// The query exits 0.
pub(super) fn unused_externs(scratch: &Scratch, args: &[&str]) -> Vec<String> {
    let command = ["query", "evidence", "--fact", "unused-externs", "--format", "json"];
    let output = scratch.sr(&[&command[..], args].concat());
    assert_eq!(output.status.code(), Some(0));
    let mut units: Vec<String> = (String::from_utf8(output.stdout).unwrap().lines().map(Json::parse))
        .map(|record| {
            let fact = &record.get("facts").items()[0];
            format!(
                "{} {} {:?}",
                record.get("crate").text(),
                fact.get("coverage").text(),
                fact.get("unused").texts()
            )
        })
        .collect();
    units.sort();
    units
}

/// The release and the sysroot of the old compiler that `OLD_RUSTC` in `xtask/src/toolchain.rs` pins. A host without
/// it fails with the command that installs it.
pub(super) fn old_rustc() -> (&'static str, String) {
    let release = (include_str!("../../xtask/src/toolchain.rs").lines())
        .find_map(|line| {
            line.strip_prefix("pub(crate) const OLD_RUSTC: &str = \"")?
                .strip_suffix("\";")
        })
        .unwrap();
    let output = Command::new("rustup")
        .args(["run", release, "rustc", "--print", "sysroot"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "rustc {release} is not installed: run `cargo xtask tools`\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (release, String::from_utf8(output.stdout).unwrap().trim_end().to_owned())
}

/// The records of the unused-dependency invariant of `sr query invariants -p subject` with `args`, one on each line. The
/// query exits 0.
pub(super) fn invariants(scratch: &Scratch, args: &[&str]) -> String {
    let command = ["query", "invariants", "-p", "subject", "--format", "json"];
    let output = scratch.sr(&[&command[..], args].concat());
    assert_eq!(output.status.code(), Some(0));
    unused(&String::from_utf8(output.stdout).unwrap()).join("\n")
}

/// The records of the unused-dependency invariant in the JSON Lines `stdout` of `sr query invariants`.
pub(super) fn unused(stdout: &str) -> Vec<&str> {
    let unused = records(stdout, "invariant").into_iter();
    unused
        .filter(|record| record.contains(r#""invariant":"unused-dependencies","#))
        .collect()
}

/// The records of type `kind` in the JSON Lines `stdout`.
pub(super) fn records<'s>(stdout: &'s str, kind: &str) -> Vec<&'s str> {
    let start = format!("{{\"type\":\"{kind}\",");
    stdout.lines().filter(|line| line.starts_with(&start)).collect()
}

/// Each `selection` record of `stdout` as `<crate> <kind> <selected or omitted> <reason> <cause>`, sorted. The kind of a
/// test harness is followed by `test`. The cause of a dependent is the crate of the unit that it needs.
pub(super) fn selections(stdout: &str) -> Vec<String> {
    let units: Vec<Json> = records(stdout, "selection").into_iter().map(Json::parse).collect();
    let crate_of = |id: &str| {
        (units.iter())
            .find(|unit| unit.get("unit").text() == id)
            .map_or_else(|| id.to_owned(), |unit| unit.get("crate").text().to_owned())
    };
    let mut lines: Vec<String> = (units.iter())
        .map(|unit| {
            let cause = match (unit.get("reason").text(), unit.get("cause")) {
                ("dependency", cause) => crate_of(cause.text()),
                (_, Json::Text(cause)) => cause.clone(),
                _ => "-".to_owned(),
            };
            let selected = match unit.get("selected") {
                Json::Bool(true) => "selected",
                _ => "omitted",
            };
            let kind = match unit.get("test") {
                Json::Bool(true) => format!("{} test", unit.get("kind").text()),
                _ => unit.get("kind").text().to_owned(),
            };
            let (krate, reason) = (unit.get("crate").text(), unit.get("reason").text());
            format!("{krate} {kind} {selected} {reason} {cause}")
        })
        .collect();
    lines.sort();
    lines
}

/// The crate of each action that started in the JSON Lines `stdout`, sorted.
pub(super) fn compiled(stdout: &str) -> Vec<String> {
    let mut crates: Vec<String> = (records(stdout, "event").into_iter().map(Json::parse))
        .filter(|event| event.get("event").text() == "start")
        .map(|event| event.get("crate").text().to_owned())
        .collect();
    crates.sort();
    crates
}

/// The bytes of each file and link below `dir`, by its path, but the store. A link gives its target.
fn snapshot(dir: &Path, below: &str, files: &mut Vec<(String, Vec<u8>)>) {
    for entry in fs::read_dir(dir.join(below)).unwrap().map(Result::unwrap) {
        let path = match below {
            "" => entry.file_name().to_string_lossy().into_owned(),
            below => format!("{below}/{}", entry.file_name().to_string_lossy()),
        };
        let kind = entry.file_type().unwrap();
        if path == "store" {
            continue;
        } else if kind.is_symlink() {
            files.push((
                path,
                fs::read_link(entry.path())
                    .unwrap()
                    .into_os_string()
                    .into_encoded_bytes(),
            ));
        } else if kind.is_dir() {
            snapshot(dir, &path, files);
        } else {
            files.push((path, fs::read(entry.path()).unwrap()));
        }
    }
}

/// Contract: `--since` compares the worktree with the exact commit that a branch names
/// now. The changes hold the commits since it, the index, unstaged edits, and untracked files and repositories, each
/// with its kind at both endpoints. A rename keeps both endpoints, as a deletion and an addition. An ignored file is
/// part of neither endpoint. The index and each file stay byte-exact, also with a stale stat in the index. Catches a
/// status that refreshes the index, a lost overlay or untracked repository, a rename that keeps one endpoint, a lost
/// mode or link, an ignored file counted as a change, and a base taken from `HEAD`. Oracle: the edits that the test
/// makes, and `git rev-parse` of the two commits.
#[test]
fn a_comparison_reads_each_change_of_the_worktree_and_writes_nothing() {
    let scratch = since_fixture("since-compare");
    for path in ["changed", "old", "moved", "script", "staged"] {
        scratch.write(&format!("notes/{path}.txt"), &format!("{path}\n"));
    }
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "notes"]);
    let base = git::run(&scratch.0, &["rev-parse", "HEAD"]);
    git::run(&scratch.0, &["branch", "base"]);
    scratch.write("notes/committed.txt", "committed\n");
    scratch.write("notes/changed.txt", "changed again\n");
    fs::remove_file(scratch.0.join("notes/old.txt")).unwrap();
    let target = scratch.0.parent().unwrap().join("link");
    fs::write(&target, "changed.txt").unwrap();
    let link = git::run(&scratch.0, &["hash-object", "-w", &target.display().to_string()]);
    git::run(&scratch.0, &["add", "-A"]);
    let cacheinfo = format!("120000,{link},notes/link");
    git::run(&scratch.0, &["update-index", "--add", "--cacheinfo", &cacheinfo]);
    git::run(&scratch.0, &["commit", "-q", "-m", "head"]);
    git::run(
        &scratch.0,
        &["restore", "--staged", "--source=base", "--", "notes/old.txt"],
    );
    git::run(&scratch.0, &["checkout", "--", "notes/link"]);
    let head = git::run(&scratch.0, &["rev-parse", "HEAD"]);
    git::run(&scratch.0, &["mv", "notes/moved.txt", "notes/renamed.txt"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(scratch.0.join("notes/script.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    git::run(&scratch.0, &["update-index", "--chmod=+x", "notes/script.txt"]);
    scratch.write("notes/staged.txt", "staged\n");
    git::run(&scratch.0, &["add", "notes/staged.txt"]);
    scratch.write("notes/staged.txt", "staged, then edited\n");
    scratch.write("notes/new.txt", "new\n");
    scratch.write("notes/scratch.log", "ignored\n");
    git::run(&scratch.0, &["init", "-q", "nested"]);
    // The index holds an older stat of an unchanged file, so a status that refreshes the index rewrites it.
    age(&scratch.0.join("util/src/lib.rs"));
    let mut before = Vec::new();
    snapshot(&scratch.0, "", &mut before);
    let output = scratch.sr(&["check", "--since", "base", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    // Two `rev-parse`, one `status`, one `diff --cached`, and one `cat-file` for the directories of the additions.
    let read = Json::parse(records(&stdout, "comparison")[0]);
    let read = match read.get("read") {
        Json::Number(read) => *read,
        _ => 0,
    };
    let comparison = records(&stdout, "comparison")
        .into_iter()
        .map(|line| line.replace(&format!(r#""read":{read}"#), r#""read":READ"#));
    assert_eq!(
        comparison.collect::<Vec<_>>(),
        [format!(
            r#"{{"type":"comparison","since":"base","base":"sha1:{base}","head":"sha1:{head}","staged":true,"unstaged":true,"untracked":true,"processes":5,"read":READ,"widened":"no-recorded-build","message":"the state holds no recorded build of this request"}}"#
        )]
    );
    let change = |path: &str, before: &str, after: &str| {
        format!(r#"{{"type":"change","path":"{path}","before":{before},"after":{after}}}"#)
    };
    assert_eq!(
        records(&stdout, "change"),
        [
            change("nested", "null", r#""gitlink""#),
            change("notes/changed.txt", r#""file""#, r#""file""#),
            change("notes/committed.txt", "null", r#""file""#),
            change("notes/link", "null", r#""symlink""#),
            change("notes/moved.txt", r#""file""#, "null"),
            change("notes/new.txt", "null", r#""file""#),
            change("notes/old.txt", r#""file""#, "null"),
            change("notes/renamed.txt", "null", r#""file""#),
            change("notes/script.txt", r#""file""#, r#""executable""#),
            change("notes/staged.txt", r#""file""#, r#""file""#),
        ]
    );
    let mut after = Vec::new();
    snapshot(&scratch.0, "", &mut after);
    let moved: Vec<&String> = (before.iter().chain(&after))
        .filter(|file| !before.contains(file) || !after.contains(file))
        .map(|(path, _)| path)
        .collect();
    assert_eq!(moved, Vec::<&String>::new(), "a comparison changed these files");
}

/// Contract: a change holds its path in the bytes of git, also a path that is
/// not UTF-8. The status, the diff of the index, and the stat of each untracked entry keep those bytes. Catches a path
/// read as text, which drops a change, merges two changes, or finds no entry to stat and so gives a plain file.
/// Oracle: three names that differ only in a byte that is not UTF-8, in byte order, with the kind that the test gives
/// each one. A `change` record writes its path as text, so each path shows U+FFFD. APFS refuses such a name with error
/// 92 (`EILSEQ`), so on macOS the case proves that refusal and ends. The Linux lanes run the whole case. Windows names
/// are UTF-16, so the case runs on Unix only.
#[cfg(unix)]
#[test]
fn a_change_keeps_the_bytes_of_a_path_that_is_not_utf8() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let scratch = since_fixture("since-bytes");
    let notes = scratch.0.join("notes");
    let name = |byte: u8| notes.join(std::ffi::OsStr::from_bytes(&[byte]));
    fs::create_dir_all(&notes).unwrap();
    let made = fs::write(name(0xfd), "old\n");
    if cfg!(target_os = "macos") {
        let refused = made.unwrap_err().raw_os_error();
        assert_eq!(refused, Some(92), "APFS refuses each name that is not UTF-8");
        return;
    }
    made.unwrap();
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "old"]);
    // The diff of the index gives the first name. The status gives the other two, and a stat gives their kinds.
    fs::remove_file(name(0xfd)).unwrap();
    git::run(&scratch.0, &["add", "-A"]);
    std::os::unix::fs::symlink("old", name(0xfe)).unwrap();
    fs::write(name(0xff), "new\n").unwrap();
    fs::set_permissions(name(0xff), fs::Permissions::from_mode(0o755)).unwrap();
    let output = scratch.sr(&["check", "--since", "HEAD", "--format", "json"]);
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let change = |before: &str, after: &str| {
        let path = format!("notes/{}", char::REPLACEMENT_CHARACTER);
        format!(r#"{{"type":"change","path":"{path}","before":{before},"after":{after}}}"#)
    };
    assert_eq!(
        records(&stdout, "change"),
        [
            change(r#""file""#, "null"),
            change("null", r#""symlink""#),
            change("null", r#""executable""#),
        ]
    );
}

/// Contract: a comparison that cannot hold names its
/// reason, and the selection keeps each unit. So does a base that does not plan. subrosa fetches no object, and takes no
/// file of the worktree for one that the base lacks. The `comparison` record counts each git process that started.
/// Catches a fallback to another base: a missing commit, a merge base of a shallow clone, one of two merge bases, a
/// directory with no repository, and a tree that the repository lacks (`incomplete-history`). Catches a base plan from
/// the head: a submodule, and a file of the base that the repository lacks (`base-unplanned`). Catches a count that
/// drops the processes of a comparison that cannot hold. Oracle: the history that the test makes, and the order of the
/// git processes of a comparison. `p` and `q` each merge the first commit of the other, so both commits are merge
/// bases. The test removes each lost object from `.git/objects`.
#[test]
fn an_unavailable_comparison_names_its_reason_and_selects_each_unit() {
    let scratch = since_fixture("since-unavailable");
    let commit = |name: &str| {
        scratch.write(&format!("notes/{name}.txt"), name);
        git::run(&scratch.0, &["add", "-A"]);
        git::run(&scratch.0, &["commit", "-q", "-m", name]);
        git::run(&scratch.0, &["rev-parse", "HEAD"])
    };
    git::run(&scratch.0, &["checkout", "-q", "-b", "p"]);
    let p = commit("p");
    git::run(&scratch.0, &["checkout", "-q", "-b", "q", "main"]);
    let q = commit("q");
    git::run(&scratch.0, &["merge", "-q", "--no-edit", &p]);
    git::run(&scratch.0, &["checkout", "-q", "p"]);
    git::run(&scratch.0, &["merge", "-q", "--no-edit", &q]);
    // Each run widens: it gives the reason and the message of its comparison, the reason of each unit, and the git
    // processes that its record counts.
    let widened = |dir: &Path, since: &str| {
        let output = (scratch
            .command(&["check", "--since", since, "--format", "json"])
            .current_dir(dir))
        .output()
        .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let comparison = Json::parse(records(&stdout, "comparison")[0]);
        let reason = comparison.get("widened").text().to_owned();
        let processes = match comparison.get("processes") {
            Json::Number(processes) => *processes,
            _ => u64::MAX,
        };
        (
            reason,
            comparison.get("message").text().to_owned(),
            selections(&stdout),
            processes,
        )
    };
    let each = [
        "app bin selected widened -",
        "solo lib selected widened -",
        "tool bin selected widened -",
        "util lib selected widened -",
    ]
    .map(str::to_owned)
    .to_vec();
    let (mut first, mut second) = (p.clone(), q);
    if first > second {
        std::mem::swap(&mut first, &mut second);
    }
    let message = format!("`HEAD` and the revision have 2 merge bases: sha1:{first}, sha1:{second}");
    assert_eq!(
        widened(&scratch.0, "q..."),
        ("ambiguous-merge-base".to_owned(), message, each.clone(), 3)
    );
    let message = "`nowhere` names no commit in this repository".to_owned();
    assert_eq!(
        widened(&scratch.0, "nowhere"),
        ("unknown-revision".to_owned(), message, each.clone(), 2)
    );
    let url = git::file_url(&scratch.0);
    let parent = scratch.0.parent().unwrap();
    git::run(parent, &["clone", "-q", "--depth", "1", &url, "shallow"]);
    let message = "the clone is shallow, so it cannot prove a merge base".to_owned();
    assert_eq!(
        widened(&parent.join("shallow"), "HEAD..."),
        ("shallow-history".to_owned(), message, each.clone(), 2)
    );
    let message = format!("`{p}` names no commit in this repository");
    assert_eq!(
        widened(&parent.join("shallow"), &p),
        ("unknown-revision".to_owned(), message, each.clone(), 2)
    );
    let plain = Scratch::new("since-plain");
    let (reason, message, units, processes) = widened(&plain.0, "HEAD");
    assert_eq!(
        (reason.as_str(), units, processes),
        (
            "no-vcs",
            vec![
                "app bin selected widened -".to_owned(),
                "util lib selected widened -".to_owned()
            ],
            1
        )
    );
    assert!(message.starts_with("no git repository is readable here: "), "{message}");
    // A base with a submodule does not plan: subrosa fetches no submodule, and none counts as absent.
    let gitlink = format!("160000,{p},sub");
    git::run(&scratch.0, &["update-index", "--add", "--cacheinfo", &gitlink]);
    git::run(&scratch.0, &["commit", "-q", "-m", "submodule"]);
    assert_eq!(scratch.sr(&["check"]).status.code(), Some(0));
    scratch.write(
        "tool/subrosa.toml",
        "[package]\nname = \"tool\"\n\n[deps]\nutil = true\n\n[features]\nloud = []\n",
    );
    let (reason, message, units, _) = widened(&scratch.0, "HEAD");
    assert_eq!((reason.as_str(), units), ("base-unplanned", each.clone()));
    assert!(message.contains("is a submodule"), "{message}");
    // A preview of an unavailable base must give the same reason and keep all four units.
    let planned = scratch.sr(&["check", "--plan", "--since", "HEAD", "--format", "json"]);
    assert_eq!(planned.status.code(), Some(0));
    let preview = String::from_utf8(planned.stdout).unwrap();
    assert_eq!(selections(&preview), each);
    assert_eq!(
        Json::parse(records(&preview, "comparison")[0]).get("widened").text(),
        "base-unplanned"
    );
    assert!(records(&preview, "build").is_empty());
    // The comparison reads no file of the base, so a lost file of the base stops only its plan. The worktree holds
    // another `tool/subrosa.toml`, which the plan of the base does not take.
    let lose = |object: &str| {
        let id = git::run(&scratch.0, &["rev-parse", object]);
        let (dir, file) = id.split_at(2);
        // git makes each object read-only, which Windows does not remove.
        subrosa::sys::fs::remove_protected(&scratch.0.join(".git/objects").join(dir).join(file)).unwrap();
    };
    lose("HEAD~1:tool/subrosa.toml");
    let (reason, message, units, _) = widened(&scratch.0, "HEAD~1");
    assert_eq!((reason.as_str(), units), ("base-unplanned", each.clone()));
    let unplanned = "the plan of the base commit is not available: `git cat-file` failed for `";
    assert!(message.starts_with(unplanned), "{message}");
    // A lost tree of the base stops the comparison. The words of git follow the reason.
    lose("HEAD~1^{tree}");
    let (reason, message, units, processes) = widened(&scratch.0, "HEAD~1");
    assert_eq!((reason.as_str(), units, processes), ("incomplete-history", each, 4));
    let incomplete = "git cannot compare the base with the worktree: ";
    assert!(
        message.starts_with(incomplete) && message.len() > incomplete.len(),
        "{message}"
    );
}

/// Contract: a read of `--since` after a change since the start of its revision
/// can see a later worktree than the comparison did. Where the comparison saw no change, subrosa compares again with the
/// same base, and a change there fails the command with SR5032. The next run selects by the change. Catches a
/// selection from two states of the worktree: the comparison reads `data/words.txt` as the base holds it, the engine
/// then reads it as the recorded build did, and `solo` stays omitted though the worktree changed it. Oracle: the git of
/// the test writes the file after the first `status` that the test arms, and `git status` shows the edit. The git of
/// the test is a shell script, so the case runs on Unix only: on Windows, subrosa runs the git of the exec path that the
/// first `git` on `PATH` names.
#[cfg(unix)]
#[test]
fn since_fails_when_the_worktree_changes_after_the_comparison() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = since_fixture("since-rapid");
    let outside = scratch.0.parent().unwrap();
    let (bin, armed, words) = (
        outside.join("bin"),
        outside.join("armed"),
        scratch.0.join("data/words.txt"),
    );
    let path = std::env::var_os("PATH").unwrap();
    let git = (std::env::split_paths(&path).map(|dir| dir.join("git")))
        .find(|git| git.is_file())
        .unwrap();
    fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\n'{}' \"$@\"\ncode=$?\ncase \" $* \" in\n*' status '*) if [ -e '{}' ]; then rm '{}'; \
         printf 'one two three\\n' > '{}'; fi ;;\nesac\nexit $code\n",
        git.display(),
        armed.display(),
        armed.display(),
        words.display()
    );
    fs::write(bin.join("git"), script).unwrap();
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    // Each run has the same `PATH`, so no variable that a recorded build read changes.
    let path = std::env::join_paths([bin].into_iter().chain(std::env::split_paths(&path))).unwrap();
    let checked = |args: &[&str]| {
        let output = scratch.command(args).env("PATH", &path).output().unwrap();
        (output.status.code(), String::from_utf8(output.stdout).unwrap())
    };
    assert_eq!(checked(&["check"]).0, Some(0));
    scratch.write("data/words.txt", "one two three\n");
    assert_eq!(checked(&["check"]).0, Some(0));
    git::run(&scratch.0, &["checkout", "--", "data/words.txt"]);
    fs::write(&armed, "").unwrap();
    let (code, stdout) = checked(&["check", "--since", "HEAD", "--format", "json"]);
    assert_eq!(
        (git::run(&scratch.0, &["status", "--porcelain"]), armed.exists()),
        ("M data/words.txt".to_owned(), false)
    );
    let stale: Vec<(String, String)> = (records(&stdout, "diagnostic").into_iter().map(Json::parse))
        .map(|record| {
            (
                record.get("code").text().to_owned(),
                record.get("message").text().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        (code, stale),
        (
            Some(1),
            vec![(
                "SR5032".to_owned(),
                "`data/words.txt` changed while subrosa used it".to_owned()
            )]
        )
    );
    let (code, stdout) = checked(&["check", "--since", "HEAD", "--format", "json"]);
    assert_eq!(
        (code, selections(&stdout)),
        (
            Some(0),
            [
                "app bin omitted unchanged -",
                "solo lib selected changed data/words.txt",
                "tool bin omitted unchanged -",
                "util lib omitted unchanged -",
            ]
            .map(str::to_owned)
            .to_vec()
        )
    );
}

/// Contract: `--since` selects each unit whose recorded input changed and each
/// dependent of it. The plan keeps the inputs of the selected roots, and the store reuses them. The plan of the base
/// decides a change of an input of the plan: a deleted edge or a removed member. A unit of the base that the plan of now
/// lacks is `removed`, with the changed path. A change of the root settings, such as a profile or `[policy]`, selects
/// each unit. A rename and a mode change keep both endpoints. Catches a unit mapped by its package directory, a
/// lost dependent, a deleted file or a file of no package that selects nothing, a manifest change that keeps a narrow
/// selection, a prerequisite reported as a requested root, a lost base identity, and a changed policy that selects nothing.
/// Oracle: the edits and the fixture graph. A whole check in another store compiles exactly what the selected check compiles.
#[test]
fn since_selects_the_readers_of_each_change_and_their_dependents() {
    let scratch = since_fixture("since-select");
    let whole = format!("store={}", scratch.0.parent().unwrap().join("whole").display());
    let checked = |args: &[&str]| {
        let output = scratch.sr(args);
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stdout).unwrap()
    };
    checked(&["check"]);
    checked(&["--set", &whole, "check"]);
    // Each case edits the base commit, checks the selection and its compiles against a whole check, then restores the
    // base and records its whole check again.
    let case = |edit: &dyn Fn(), expected: &[&str], compiles: &[&str]| -> String {
        edit();
        let stdout = checked(&["check", "--since", "HEAD", "--format", "json"]);
        assert_eq!(selections(&stdout), expected);
        assert_eq!(compiled(&stdout), compiles);
        let whole = checked(&["--set", &whole, "check", "--format", "json"]);
        assert_eq!(
            compiled(&whole),
            compiles,
            "a whole check compiles what the selection omits"
        );
        git::run(&scratch.0, &["checkout", "--", "."]);
        git::run(&scratch.0, &["clean", "-fdq"]);
        checked(&["check"]);
        stdout
    };
    case(
        &|| {
            scratch.write(
                "app/src/main.rs",
                "fn main() {\n    println!(\"{}?\", util::greet());\n}\n",
            );
            let preview = checked(&["check", "--since", "HEAD", "--plan", "--format", "json"]);
            let mut units: Vec<_> = records(&preview, "unit").into_iter().map(Json::parse).collect();
            units.sort_unstable_by(|a, b| a.get("crate").text().cmp(b.get("crate").text()));
            let roots: Vec<_> = units
                .iter()
                .map(|unit| (unit.get("crate").text(), unit.get("root")))
                .collect();
            assert_eq!(roots, [("app", &Json::Bool(true)), ("util", &Json::Bool(false))]);
            assert!(records(&preview, "build").is_empty());
        },
        &[
            "app bin selected changed app/src/main.rs",
            "solo lib omitted unchanged -",
            "tool bin omitted unchanged -",
            "util lib selected needed -",
        ],
        &["app"],
    );
    case(
        &|| {
            scratch.write(
                "util/src/lib.rs",
                "mod parts;\n\npub fn greet() -> &'static str {\n    parts::word()\n}\n\npub fn more() {}\n",
            )
        },
        &[
            "app bin selected dependency util",
            "solo lib omitted unchanged -",
            "tool bin selected dependency util",
            "util lib selected changed util/src/lib.rs",
        ],
        &["app", "tool", "util"],
    );
    let deleted = case(
        &|| {
            fs::remove_file(scratch.0.join("util/src/parts/extra.rs")).unwrap();
            scratch.write(
                "util/src/parts/mod.rs",
                "pub fn word() -> &'static str {\n    \"hi\"\n}\n",
            );
        },
        &[
            "app bin selected dependency util",
            "solo lib omitted unchanged -",
            "tool bin selected dependency util",
            "util lib selected changed util/src/parts/mod.rs",
        ],
        &["app", "tool", "util"],
    );
    assert_eq!(
        records(&deleted, "change"),
        [
            r#"{"type":"change","path":"util/src/parts/extra.rs","before":"file","after":null}"#,
            r#"{"type":"change","path":"util/src/parts/mod.rs","before":"file","after":"file"}"#,
        ]
    );
    case(
        &|| scratch.write("data/words.txt", "one two three\n"),
        &[
            "app bin omitted unchanged -",
            "solo lib selected changed data/words.txt",
            "tool bin omitted unchanged -",
            "util lib omitted unchanged -",
        ],
        &["solo"],
    );
    // A new file that no unit reads changes the listing of `util/src`, which the plan reads, and selects nothing. The
    // second run finds the tree of the base in the store: two git processes fewer, and the bytes of the tree less.
    let spare = |stdout: &str| {
        let comparison = Json::parse(records(stdout, "comparison")[0]);
        let count = |key: &str| match comparison.get(key) {
            Json::Number(count) => *count,
            _ => u64::MAX,
        };
        (count("processes"), count("read"))
    };
    scratch.write("util/src/spare.rs", "pub fn spare() {}\n");
    let mut before = Vec::new();
    snapshot(&scratch.0, "", &mut before);
    let first = checked(&["check", "--since", "HEAD", "--format", "json"]);
    let again = checked(&["check", "--since", "HEAD", "--format", "json"]);
    let mut after = Vec::new();
    snapshot(&scratch.0, "", &mut after);
    assert!(
        before == after,
        "the evaluation of the base changed the worktree or the git directory"
    );
    let each = [
        "app bin omitted unchanged -",
        "solo lib omitted unchanged -",
        "tool bin omitted unchanged -",
        "util lib omitted unchanged -",
    ];
    assert_eq!(
        (selections(&first), selections(&again)),
        (each.map(str::to_owned).to_vec(), each.map(str::to_owned).to_vec())
    );
    let sizes = git::run(&scratch.0, &["ls-tree", "-r", "-l", "HEAD"]);
    let tree: u64 = (sizes.lines())
        .map(|line| line.split_whitespace().nth(3).unwrap().parse::<u64>().unwrap())
        .sum();
    let ((processes, read), (held, reread)) = (spare(&first), spare(&again));
    assert_eq!((processes - held, read - reread), (2, tree));
    fs::remove_file(scratch.0.join("util/src/spare.rs")).unwrap();
    // The plan of the base decides the units of a change that the plan reads. Only `tool` declares the new feature.
    let manifest = case(
        &|| {
            scratch.write(
                "tool/subrosa.toml",
                "[package]\nname = \"tool\"\n\n[deps]\nutil = true\n\n[features]\nloud = []\n",
            )
        },
        &[
            "app bin omitted unchanged -",
            "solo lib omitted unchanged -",
            "tool bin selected context tool/subrosa.toml",
            "util lib selected needed -",
        ],
        // Each declared feature is a value of `--check-cfg` for its compile.
        &["tool"],
    );
    let comparison = Json::parse(records(&manifest, "comparison")[0]);
    assert_eq!(comparison.get("widened"), &Json::Null);
    // A new binary is a new unit, which the plan of the base has not.
    scratch.write("util/src/bin/extra.rs", "fn main() {}\n");
    let added = checked(&["check", "--since", "HEAD", "--format", "json"]);
    assert_eq!(
        selections(&added),
        [
            "app bin omitted unchanged -",
            "extra bin selected context util/src/bin",
            "solo lib omitted unchanged -",
            "tool bin omitted unchanged -",
            "util lib selected needed -",
        ]
    );
    fs::remove_dir_all(scratch.0.join("util/src/bin")).unwrap();
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    case(
        &|| {
            fs::rename(scratch.0.join("data/words.txt"), scratch.0.join("data/terms.txt")).unwrap();
            scratch.write(
                "solo/src/lib.rs",
                "pub const WORDS: &str = include_str!(\"../../data/terms.txt\");\n",
            );
        },
        &[
            "app bin omitted unchanged -",
            "solo lib selected changed solo/src/lib.rs",
            "tool bin omitted unchanged -",
            "util lib omitted unchanged -",
        ],
        &["solo"],
    );
    #[cfg(unix)]
    case(
        &|| {
            use std::os::unix::fs::PermissionsExt;
            let words = scratch.0.join("data/words.txt");
            fs::set_permissions(words, fs::Permissions::from_mode(0o755)).unwrap();
        },
        &[
            "app bin omitted unchanged -",
            "solo lib selected changed data/words.txt",
            "tool bin omitted unchanged -",
            "util lib omitted unchanged -",
        ],
        &[],
    );
    // A deleted edge: `tool` no longer needs `util`.
    case(
        &|| {
            scratch.write("tool/subrosa.toml", "[package]\nname = \"tool\"\n");
            scratch.write("tool/src/main.rs", "fn main() {\n    println!(\"hi!\");\n}\n");
        },
        &[
            "app bin omitted unchanged -",
            "solo lib omitted unchanged -",
            "tool bin omitted removed tool/subrosa.toml",
            "tool bin selected context tool/subrosa.toml",
            "util lib omitted unchanged -",
        ],
        &["tool"],
    );
    case(
        &|| scratch.write("subrosa.toml", &root.replace(", \"solo\"", "")),
        &[
            "app bin omitted unchanged -",
            "solo lib omitted removed subrosa.toml",
            "tool bin omitted unchanged -",
            "util lib omitted unchanged -",
        ],
        &[],
    );
    // A renamed member keeps its unit ID, and its old path selects it.
    case(
        &|| {
            fs::rename(scratch.0.join("tool"), scratch.0.join("tools")).unwrap();
            scratch.write("subrosa.toml", &root.replace("\"tool\"", "\"tools\""));
        },
        &[
            "app bin omitted unchanged -",
            "solo lib omitted unchanged -",
            "tool bin selected changed tool/src/main.rs",
            "util lib selected needed -",
        ],
        &["tool"],
    );
    // The root settings hold the profiles and the policy, and no invocation holds the policy.
    case(
        &|| scratch.write("subrosa.toml", &format!("{root}\n[profile.dev]\nopt-level = 1\n")),
        &[
            "app bin selected widened -",
            "solo lib selected widened -",
            "tool bin selected widened -",
            "util lib selected widened -",
        ],
        &["app", "solo", "tool", "util"],
    );
    let policy = case(
        &|| scratch.write("subrosa.toml", &format!("{root}\n[policy]\nrequired = [\"check\"]\n")),
        &[
            "app bin selected widened -",
            "solo lib selected widened -",
            "tool bin selected widened -",
            "util lib selected widened -",
        ],
        &[],
    );
    let comparison = Json::parse(records(&policy, "comparison")[0]);
    assert_eq!(comparison.get("widened").text(), "plan-input");
    // A build places the final files of the selected roots only.
    checked(&["build"]);
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}?\", util::greet());\n}\n",
    );
    let built = checked(&["build", "--since", "HEAD", "--format", "json"]);
    // The final files of `app`: its binary, and on MSVC its debug information too.
    let mut placed: Vec<String> = (records(&built, "artifact").into_iter().map(Json::parse))
        .map(|artifact| {
            let path = artifact.get("path").text().replace('\\', "/");
            let name = path.rsplit('/').next().unwrap_or_default().to_owned();
            format!("{} {name}", artifact.get("crate").text())
        })
        .collect();
    placed.sort();
    let mut finals = vec![format!("app app{}", std::env::consts::EXE_SUFFIX)];
    if cfg!(target_env = "msvc") {
        finals.push("app app.pdb".to_owned());
        finals.sort();
    }
    assert_eq!((compiled(&built), placed), (vec!["app".to_owned()], finals));
}

/// Contract: `sr check --all-contexts --since` and `sr check --msrv --since` compare the worktree once, then select the
/// units of each context of the policy. The same engine plans each context at the base with the request of that
/// context. A context that the base cannot plan, such as one of a new feature, selects each of its units with the
/// reason of the base. Catches SR0004 for the pair, a comparison for each context, a dependent that one context loses,
/// a base plan that takes a feature of the head, and an MSRV context planned with the compiler of the build. Oracle:
/// the edits, the graph, and the policy of the fixture, read by hand. The git processes of the trace are four for the
/// comparison and two for the tree of the base. rustc 1.78 takes no `--check-cfg`, so a new feature changes no
/// invocation of an MSRV context, and an edition does.
#[test]
fn since_selects_in_each_context_through_one_comparison() {
    let (release, sysroot) = old_rustc();
    let scratch = since_fixture("since-contexts");
    let local = format!("toolchains.{release}={sysroot}");
    let tool =
        "[package]\nname = \"tool\"\n\n[deps]\nutil = true\n\n[features]\nloud = []\n\n[policy]\nfeatures = \"each\"\n";
    scratch.write("tool/subrosa.toml", tool);
    let minimum = |name: &str, edition: &str| {
        let manifest = format!("[package]\nname = \"{name}\"\nedition = \"{edition}\"\nrust-version = \"1.78\"\n");
        scratch.write(&format!("{name}/subrosa.toml"), &manifest);
    };
    minimum("solo", "2021");
    minimum("util", "2021");
    let checked = |args: &[&str]| {
        let output = scratch.sr(&[&["--set", &local][..], args].concat());
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stdout).unwrap()
    };
    // The first MSRV check records the toolchain of its release in the lock.
    checked(&["check", "--msrv"]);
    git::run(&scratch.0, &["commit", "-q", "-a", "-m", "contexts"]);
    // Each context of the JSON Lines `stdout` as `<package> <policy>`, with the reason of its comparison and its
    // selections.
    let contexts = |stdout: &str| -> Vec<(String, String, Vec<String>)> {
        let mut found: Vec<(String, String)> = Vec::new();
        for line in stdout.lines() {
            if line.starts_with(r#"{"type":"context","#) {
                let context = Json::parse(line);
                let label = format!("{} {}", context.get("package").text(), context.get("policy").text());
                found.push((label, String::new()));
            } else if let Some((_, lines)) = found.last_mut() {
                lines.push_str(line);
                lines.push('\n');
            }
        }
        (found.into_iter())
            .map(|(label, lines)| {
                let comparison = Json::parse(records(&lines, "comparison")[0]);
                let widened = match comparison.get("message") {
                    Json::Text(message) => message.clone(),
                    _ => "-".to_owned(),
                };
                (label, widened, selections(&lines))
            })
            .collect()
    };
    let expect = |each: &[(&str, &str, &[&str])]| -> Vec<(String, String, Vec<String>)> {
        (each.iter())
            .map(|(label, widened, units)| {
                let units = units.iter().map(|&unit| unit.to_owned()).collect();
                ((*label).to_owned(), (*widened).to_owned(), units)
            })
            .collect()
    };
    checked(&["check", "--all-contexts"]);
    let lib = "mod parts;\n\npub fn greet() -> &'static str {\n    parts::word()\n}\n\npub fn more() {}\n";
    scratch.write("util/src/lib.rs", lib);
    let preview = checked(&[
        "check",
        "--all-contexts",
        "--since",
        "HEAD",
        "--plan",
        "--format",
        "json",
    ]);
    assert!(records(&preview, "build").is_empty());
    let edited = checked(&["check", "--all-contexts", "--since", "HEAD", "--format", "json"]);
    let changed = "util lib selected changed util/src/lib.rs";
    let dependents: &[&str] = &[
        "tool bin selected dependency util",
        "tool bin test selected dependency util",
        changed,
    ];
    let expected = expect(&[
        (
            "app default",
            "-",
            &[
                "app bin selected dependency util",
                "app bin test selected dependency util",
                changed,
            ],
        ),
        (
            "solo default",
            "-",
            &["solo lib omitted unchanged -", "solo lib test omitted unchanged -"],
        ),
        ("tool none", "-", dependents),
        ("tool feature:loud", "-", dependents),
        (
            "util default",
            "-",
            &[changed, "util lib test selected changed util/src/lib.rs"],
        ),
    ]);
    assert_eq!(contexts(&edited), expected);
    assert_eq!(contexts(&preview), expected);
    git::run(&scratch.0, &["checkout", "--", "."]);
    // A new feature is a new context. With its recorded check, the base cannot plan it, since the base lacks the
    // feature. The other contexts of `tool` take the feature in `--check-cfg`.
    scratch.write(
        "tool/subrosa.toml",
        &tool.replace("loud = []\n", "loud = []\nquiet = []\n"),
    );
    checked(&["check", "--all-contexts"]);
    let trace = scratch.0.with_extension("trace.json");
    let trace_arg = trace.to_str().unwrap();
    let featured = checked(&[
        "--trace",
        trace_arg,
        "check",
        "--all-contexts",
        "--since",
        "HEAD",
        "--format",
        "json",
    ]);
    let context: &[&str] = &[
        "tool bin selected context tool/subrosa.toml",
        "tool bin test selected context tool/subrosa.toml",
        "util lib selected needed -",
    ];
    let unplanned = "the plan of the base commit is not available: no root package declares the feature `quiet`";
    assert_eq!(
        contexts(&featured),
        expect(&[
            (
                "app default",
                "-",
                &[
                    "app bin omitted unchanged -",
                    "app bin test omitted unchanged -",
                    "util lib omitted unchanged -"
                ]
            ),
            (
                "solo default",
                "-",
                &["solo lib omitted unchanged -", "solo lib test omitted unchanged -"]
            ),
            ("tool none", "-", context),
            ("tool feature:loud", "-", context),
            (
                "tool feature:quiet",
                unplanned,
                &[
                    "tool bin selected widened -",
                    "tool bin test selected widened -",
                    "util lib selected widened -"
                ]
            ),
            (
                "util default",
                "-",
                &["util lib omitted unchanged -", "util lib test omitted unchanged -"]
            ),
        ])
    );
    // One comparison serves each context, and the first plan of the base streams its tree.
    let processes: Vec<u64> = (records(&featured, "comparison").into_iter().map(Json::parse))
        .map(|comparison| match comparison.get("processes") {
            Json::Number(count) => *count,
            _ => u64::MAX,
        })
        .collect();
    assert_eq!(
        (git::processes(&fs::read_to_string(&trace).unwrap()), processes),
        (6, vec![6, 4, 4, 4, 4, 4])
    );
    git::run(&scratch.0, &["checkout", "--", "."]);
    // Each MSRV context compiles with rustc 1.78 at both endpoints.
    checked(&["check", "--msrv"]);
    scratch.write("util/src/lib.rs", lib);
    minimum("solo", "2018");
    let minimums = checked(&["check", "--msrv", "--since", "HEAD", "--format", "json"]);
    assert_eq!(
        contexts(&minimums),
        expect(&[
            ("solo default", "-", &["solo lib selected context solo/subrosa.toml"]),
            ("util default", "-", &[changed]),
        ])
    );
}

/// Contract: the evaluation of the base agrees with a clean evaluation of the
/// same commit. A check of `--since` compiles exactly what a whole check compiles in a store that a fresh checkout of
/// the base filled, for a changed lockfile, generated input, manifest, and toolchain. An empty change compiles nothing.
/// A change of the toolchain of the root selects each unit (`plan-input`). A base whose toolchain no key binds does not
/// plan, as its fresh checkout does not: subrosa installs no toolchain for it and takes none of the head. The worktree and
/// the git directory stay byte-exact, and the trace of each check holds each git process that its `comparison` record
/// counts. Catches a base plan from the files, the lock, or the toolchain of the head, an omitted unit whose action
/// changed, a generated file that selects no reader, a toolchain change that widens for a variable, and a count of git
/// processes that misses one. Oracle: the clean checkout, the git processes of each trace, and the selections of each
/// edit by hand. A directory probe must distinguish edits to files or entries below the directory from its removal.
/// `stable` names the sysroot of the pin here, which each host has.
#[test]
fn since_agrees_with_a_clean_evaluation_of_the_base() {
    let scratch = since_fixture("since-clean");
    let outside = scratch.0.parent().unwrap().to_path_buf();
    // `alpha 1.0.0` and `alpha 1.1.0` of a local index, whose trees each store holds.
    let registry = outside.join("registry");
    let index = |version: &str, digit: char| {
        format!(
            "{{\"name\":\"alpha\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            digit.to_string().repeat(64)
        )
    };
    fs::create_dir_all(registry.join("al/ph")).unwrap();
    fs::write(
        registry.join("config.json"),
        "{\"dl\":\"https://static.crates.io/crates\"}",
    )
    .unwrap();
    fs::write(registry.join("al/ph/alpha"), index("1.0.0", '7') + &index("1.1.0", '8')).unwrap();
    let whole = outside.join("whole");
    for store in [scratch.0.join("store"), whole.clone()] {
        for (version, digit) in [("1.0.0", '7'), ("1.1.0", '8')] {
            let tree = store.join(format!("src-v1/alpha-{version}-{}", digit.to_string().repeat(32)));
            fs::create_dir_all(tree.join("src")).unwrap();
            let manifest = format!("[package]\nname = \"alpha\"\nversion = \"{version}\"\n");
            fs::write(tree.join("Cargo.toml"), manifest).unwrap();
            fs::write(tree.join("src/lib.rs"), "pub const V: u32 = 1;\n").unwrap();
        }
    }
    // `app` links `alpha`, and the build script of `tool` generates the file that `tool` includes.
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nutil = true\nalpha = \"1\"\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{} {}\", util::greet(), alpha::V);\n}\n",
    );
    scratch.write(
        "tool/build.rs",
        "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap() + \"/gen.txt\";\n    \
         if std::path::Path::new(\"src/bin\").is_dir() { std::fs::copy(\"gen.txt\", out).unwrap(); }\n    \
         else { std::fs::write(out, \"off\").unwrap(); }\n}\n",
    );
    scratch.write("tool/gen.txt", "gen\n");
    scratch.write("tool/src/bin/deep/value", "one\n");
    scratch.write(
        "tool/src/main.rs",
        "const GEN: &str = include_str!(concat!(env!(\"OUT_DIR\"), \"/gen.txt\"));\n\n\
         fn main() {\n    println!(\"{}! {}\", util::greet(), GEN);\n}\n",
    );
    let keys = [
        format!("index={}", registry.display()),
        format!("toolchains.stable={}", pinned::sysroot()),
    ];
    let keys = ["--set", &keys[0], "--set", &keys[1]];
    let run = |dir: &Path, args: &[&str]| {
        let output = scratch
            .command(&[&keys[..], args].concat())
            .current_dir(dir)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.code(), String::from_utf8(output.stdout).unwrap(), stderr)
    };
    let checked = |dir: &Path, args: &[&str]| {
        let (code, stdout, stderr) = run(dir, args);
        assert_eq!(code, Some(0), "{stderr}");
        stdout
    };
    checked(&scratch.0, &["update", "alpha", "--precise", "1.0.0"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "clean"]);
    let base = git::run(&scratch.0, &["rev-parse", "HEAD"]);
    // The clean evaluation: a fresh checkout of the base, checked whole in a store of its own.
    let url = git::file_url(&scratch.0);
    git::run(&outside, &["clone", "-q", &url, "clean"]);
    let whole = format!("store={}", whole.display());
    checked(&outside.join("clean"), &["--set", &whole, "check"]);
    let trace = outside.join("since.trace.json");
    let trace = trace.to_str().unwrap();
    // Why the selection widens, the git processes that the `comparison` record counts, and those of the trace.
    let since = |stdout: &str| -> (String, u64, u64) {
        let comparison = Json::parse(records(stdout, "comparison")[0]);
        let processes = match comparison.get("processes") {
            Json::Number(processes) => *processes,
            _ => u64::MAX,
        };
        let widened = match comparison.get("widened") {
            Json::Text(widened) => widened.clone(),
            _ => "-".to_owned(),
        };
        let traced = git::processes(&fs::read_to_string(trace).unwrap()) as u64;
        (widened, processes, traced)
    };
    // An empty change selects nothing. The trace includes one Git version probe before the four comparison commands.
    checked(&scratch.0, &["check"]);
    let empty = checked(
        &scratch.0,
        &["--trace", trace, "check", "--since", &base, "--format", "json"],
    );
    assert_eq!(
        (compiled(&empty), since(&empty)),
        (Vec::<String>::new(), ("-".to_owned(), 4, 5))
    );
    let case = |edit: &dyn Fn(), expected: &[&str], compiles: &[&str], (widened, processes): (&str, u64)| {
        // The build script of a member runs once in each worktree, and it keys the modification time of each file
        // that it opens, which the restore of the edit before moved. So each store takes the state before the edit.
        checked(&scratch.0, &["check"]);
        checked(&scratch.0, &["--set", &whole, "check"]);
        edit();
        let (mut before, mut after) = (Vec::new(), Vec::new());
        snapshot(&scratch.0, "", &mut before);
        let stdout = checked(
            &scratch.0,
            &["--trace", trace, "check", "--since", &base, "--format", "json"],
        );
        snapshot(&scratch.0, "", &mut after);
        assert!(before == after, "the check changed the worktree or the git directory");
        assert_eq!(
            (selections(&stdout), compiled(&stdout), since(&stdout)),
            (
                expected.iter().map(|&unit| unit.to_owned()).collect(),
                compiles.iter().map(|&unit| unit.to_owned()).collect(),
                (widened.to_owned(), processes, processes)
            )
        );
        let clean = checked(&scratch.0, &["--set", &whole, "check", "--format", "json"]);
        assert_eq!(
            compiled(&clean),
            compiles,
            "the clean evaluation compiles what the selection omits"
        );
        git::run(&scratch.0, &["checkout", "--", "."]);
    };
    // The first plan of the base streams its tree: one `ls-tree` and one `cat-file` more.
    case(
        &|| drop(checked(&scratch.0, &["update", "alpha", "--precise", "1.1.0"])),
        &[
            "alpha lib omitted removed subrosa.lock",
            "alpha lib selected context subrosa.lock",
            "app bin omitted removed subrosa.lock",
            "app bin selected context subrosa.lock",
            "build-script-build build omitted unchanged -",
            "solo lib omitted unchanged -",
            "tool bin omitted unchanged -",
            "util lib selected needed -",
        ],
        &["alpha", "app"],
        ("-", 6),
    );
    case(
        &|| {
            scratch.write("tool/src/bin/deep/value", "two\n");
            scratch.write("tool/src/bin/ignored.log", "ignored\n");
        },
        &[
            "alpha lib omitted unchanged -",
            "app bin omitted unchanged -",
            "build-script-build build omitted unchanged -",
            "solo lib omitted unchanged -",
            "tool bin omitted unchanged -",
            "util lib omitted unchanged -",
        ],
        &[],
        ("-", 4),
    );
    case(
        &|| fs::remove_dir_all(scratch.0.join("tool/src/bin")).unwrap(),
        &[
            "alpha lib omitted unchanged -",
            "app bin omitted unchanged -",
            "build-script-build build selected changed tool/src/bin/deep/value",
            "solo lib omitted unchanged -",
            "tool bin selected dependency build-script-build",
            "util lib selected needed -",
        ],
        &["build-script-build", "tool"],
        ("-", 4),
    );
    case(
        &|| scratch.write("tool/gen.txt", "gen again\n"),
        &[
            "alpha lib omitted unchanged -",
            "app bin omitted unchanged -",
            "build-script-build build selected changed tool/gen.txt",
            "solo lib omitted unchanged -",
            "tool bin selected dependency build-script-build",
            "util lib selected needed -",
        ],
        &["build-script-build", "tool"],
        ("-", 4),
    );
    case(
        &|| {
            scratch.write(
                "solo/subrosa.toml",
                "[package]\nname = \"solo\"\n\n[deps]\nutil = true\n",
            )
        },
        &[
            "alpha lib omitted unchanged -",
            "app bin omitted unchanged -",
            "build-script-build build omitted unchanged -",
            "solo lib omitted removed solo/subrosa.toml",
            "solo lib selected context solo/subrosa.toml",
            "tool bin omitted unchanged -",
            "util lib selected needed -",
        ],
        &["solo"],
        ("-", 4),
    );
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    let pin = pinned::channel();
    // The same compiler under another channel changes no invocation, so the clean evaluation compiles nothing.
    case(
        &|| scratch.write("subrosa.toml", &root.replace(pin, "stable")),
        &[
            "alpha lib selected widened -",
            "app bin selected widened -",
            "build-script-build build selected widened -",
            "solo lib selected widened -",
            "tool bin selected widened -",
            "util lib selected widened -",
        ],
        &[],
        ("plan-input", 4),
    );
    // A base whose toolchain no key binds does not plan, and neither does its fresh checkout.
    scratch.write("subrosa.toml", &root.replace(pin, "1.79.0"));
    git::run(&scratch.0, &["commit", "-q", "-a", "-m", "unbound"]);
    let unbound = git::run(&scratch.0, &["rev-parse", "HEAD"]);
    scratch.write("subrosa.toml", &root);
    checked(&scratch.0, &["check"]);
    let widened = checked(&scratch.0, &["check", "--since", &unbound, "--format", "json"]);
    let comparison = Json::parse(records(&widened, "comparison")[0]);
    git::run(&outside, &["clone", "-q", &url, "unbound"]);
    let (code, stdout, _) = run(&outside.join("unbound"), &["check", "--plan", "--format", "json"]);
    let diagnostic = Json::parse(records(&stdout, "diagnostic")[0]);
    assert_eq!(
        (
            comparison.get("widened").text(),
            comparison.get("message").text(),
            code,
            diagnostic.get("message").text()
        ),
        (
            "base-unplanned",
            "the plan of the base commit is not available: no toolchain for `1.79.0`",
            Some(1),
            "no toolchain for `1.79.0`"
        )
    );
}

/// Contract: `--since` selects each unit that read a changed
/// file of the repository above the root, where the workspace is in a subdirectory of its checkout. Its cause is the
/// path of the change from the top of the repository. Catches a name of an observed path above the root that no
/// change matches, so that its reader is omitted, and a changed link between the name and the file. Oracle: the edits
/// and the fixture, by hand. The library `util` and the binary `app` each include `shared.txt`, which is beside the root.
#[test]
fn since_selects_each_reader_of_a_change_above_the_root() {
    let scratch = Scratch::new("since-above");
    // The repository is the directory above the root.
    let top = scratch.0.parent().unwrap().to_path_buf();
    let root = scratch.0.file_name().unwrap().to_str().unwrap().to_owned();
    fs::write(top.join("shared.txt"), "one\n").unwrap();
    scratch.write(
        "util/src/lib.rs",
        "pub fn greet() -> &'static str {\n    include_str!(\"../../../shared.txt\")\n}\n",
    );
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    println!(\"{}{}\", util::greet(), include_str!(\"../../../shared.txt\"));\n}\n",
    );
    let ignored = format!("/{root}/store/\n/{root}/target/\n/traces/\n*.log\n");
    fs::write(top.join(".gitignore"), ignored).unwrap();
    assert_eq!(scratch.sr(&["lock"]).status.code(), Some(0));
    git::run(&top, &["init", "-q"]);
    git::run(&top, &["add", "-A"]);
    git::run(&top, &["commit", "-q", "-m", "base"]);
    let checked = |args: &[&str]| {
        let output = scratch.sr(args);
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stdout).unwrap()
    };
    checked(&["build"]);
    assert_eq!(
        selections(&checked(&["build", "--since", "HEAD", "--format", "json"])),
        ["app bin omitted unchanged -", "util lib omitted unchanged -"]
    );
    fs::write(top.join("shared.txt"), "two\n").unwrap();
    assert_eq!(
        selections(&checked(&["build", "--since", "HEAD", "--format", "json"])),
        [
            "app bin selected changed shared.txt",
            "util lib selected changed shared.txt"
        ]
    );
    // `shared.txt` leads to `way.txt`, whose change leads each reader to another file. The build after the change has
    // read that file, so only the comparison knows of it.
    #[cfg(unix)]
    {
        let lead = |link: &str, to: &str| {
            fs::remove_file(top.join(link)).unwrap();
            std::os::unix::fs::symlink(to, top.join(link)).unwrap();
        };
        for name in ["one.txt", "two.txt", "way.txt"] {
            fs::write(top.join(name), name).unwrap();
        }
        lead("shared.txt", "way.txt");
        lead("way.txt", "one.txt");
        git::run(&top, &["add", "-A"]);
        git::run(&top, &["commit", "-q", "-m", "links"]);
        lead("way.txt", "two.txt");
        checked(&["build"]);
        assert_eq!(
            selections(&checked(&["build", "--since", "HEAD", "--format", "json"])),
            ["app bin selected changed way.txt", "util lib selected changed way.txt"]
        );
    }
}

/// Contract: `--since` in a working directory that names the project through a junction
/// selects as at the real path. Windows keeps the spelling of a working directory, also an 8.3 name or a junction, and
/// a comparison names real paths. The GitHub Windows runner gives `TEMP` an 8.3 name, and a junction gives the same
/// condition on each Windows volume. Catches an input of the plan that keeps that spelling, so that no change matches
/// it: a manifest change then selects by invocation, and the base never plans. Oracle: the selections of the same
/// change at the real path, in `since_selects_the_readers_of_each_change_and_their_dependents`.
#[cfg(windows)]
#[test]
fn since_through_a_junction_selects_as_at_the_real_path() {
    let scratch = since_fixture("since-junction");
    let link = scratch.0.parent().unwrap().join("link");
    super::link_dir(&scratch.0, &link);
    let checked = |args: &[&str]| {
        let output = scratch.command(args).current_dir(&link).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    checked(&["check"]);
    scratch.write(
        "tool/subrosa.toml",
        "[package]\nname = \"tool\"\n\n[deps]\nutil = true\n\n[features]\nloud = []\n",
    );
    assert_eq!(
        selections(&checked(&["check", "--since", "HEAD", "--format", "json"])),
        [
            "app bin omitted unchanged -",
            "solo lib omitted unchanged -",
            "tool bin selected context tool/subrosa.toml",
            "util lib selected needed -",
        ]
    );
}

/// A Git comparison can miss a runtime input. Both cases must execute when their records lack coverage evidence.
/// The affected run, a full run, and stock Cargo must agree on the failing ordinary Rust test.
/// The ignored file and the tracked file each change one verdict. A renamed case cannot inherit a deleted case's pass.
#[test]
fn since_runs_cases_without_coverage_even_when_git_sees_no_change() {
    let scratch = since_fixture("since-test");
    scratch.write(
        "app/src/main.rs",
        r#"fn main() {}

#[test]
fn words() {
    assert_eq!(std::fs::read_to_string("../data/words.txt").unwrap(), "one two\n");
}

#[test]
fn settings() {
    assert_eq!(std::fs::read_to_string("../data/settings.log").unwrap(), "ready");
}
"#,
    );
    scratch.write("data/settings.log", "ready");
    let export = scratch.sr(&["export"]);
    assert!(export.status.success(), "{}", String::from_utf8_lossy(&export.stderr));
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-qm", "test"]);
    let run = |args: &[&str]| {
        let output = scratch.sr(&[&["test", "-p", "app", "--format", "json"], args].concat());
        (output.status.code(), String::from_utf8(output.stdout).unwrap())
    };
    let (status, base) = run(&[]);
    assert_eq!(status, Some(0), "{base}");
    assert_eq!(super::case_outcomes(&base), ["app settings passed", "app words passed"]);

    let affected = ["--since", "HEAD"];
    for (store, path, contents, expected) in [
        (
            "ignored-store",
            "data/settings.log",
            "changed",
            ["app settings failed", "app words passed"],
        ),
        (
            "tracked-store",
            "data/words.txt",
            "three\n",
            ["app settings passed", "app words failed"],
        ),
    ] {
        scratch.write("data/settings.log", "ready");
        scratch.write(path, contents);
        let (status, stdout) = run(&affected);
        let (full_status, full) = scratch.sr_in(store, &["test", "-p", "app", "--format", "json"]);
        assert_eq!(full_status, Some(1), "{full}");
        assert_eq!(super::case_outcomes(&full), expected);
        let target = scratch.0.join("target");
        let cargo = super::cargo::consumer(&scratch.0, &target.join("cargo-home"))
            .args([
                "test",
                "--offline",
                "--locked",
                "-p",
                "app",
                "--bin",
                "app",
                "--target-dir",
            ])
            .arg(target.join("cargo-oracle"))
            .output()
            .unwrap();
        assert_eq!(
            cargo.status.code(),
            Some(101),
            "{}",
            String::from_utf8_lossy(&cargo.stderr)
        );
        let cargo = String::from_utf8(cargo.stdout).unwrap();
        for case in expected {
            let (name, outcome) = case.strip_prefix("app ").unwrap().split_once(' ').unwrap();
            let verdict = if outcome == "passed" { "ok" } else { "FAILED" };
            assert!(
                cargo.lines().any(|line| line == format!("test {name} ... {verdict}")),
                "{cargo}"
            );
        }
        assert_eq!(status, full_status, "{stdout}");
        assert_eq!(super::case_outcomes(&stdout), expected);
        for case in records(&stdout, "case").into_iter().map(Json::parse) {
            assert_eq!(*case.get("reused"), Json::Null, "{stdout}");
        }
        let comparison = Json::parse(records(&stdout, "comparison")[0]);
        assert_eq!(comparison.get("widened").text(), "runtime");
    }

    let (status, filtered) = run(&["--since", "HEAD", "settings"]);
    assert_eq!(status, Some(0), "{filtered}");
    assert_eq!(
        super::case_outcomes(&filtered),
        ["app settings passed", "app words filtered"]
    );
    for word in ["nope", "package:nope"] {
        let (status, stdout) = run(&["--since", "HEAD", word]);
        assert_eq!(status, Some(1), "{stdout}");
        let codes: Vec<_> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
        assert_eq!(
            codes.iter().map(|record| record.get("code").text()).collect::<Vec<_>>(),
            ["SR5047"]
        );
    }

    // The new binary removes both old case names. Neither earlier pass can answer for the replacement.
    scratch.write(
        "app/src/main.rs",
        r#"fn main() {}
#[test]
fn glossary() {
    assert_eq!(std::fs::read_to_string("../data/words.txt").unwrap(), "new dictionary");
}
"#,
    );
    let fresh = format!("store={}", scratch.0.join("renamed-store").display());
    for args in [["--since", "HEAD"], ["--set", &fresh]] {
        let (status, stdout) = run(&args);
        assert_eq!(status, Some(1), "{stdout}");
        assert_eq!(super::case_outcomes(&stdout), ["app glossary failed"]);
        for case in records(&stdout, "case").into_iter().map(Json::parse) {
            assert_eq!(*case.get("reused"), Json::Null, "{stdout}");
        }
    }
}

/// Contract: a check of `--since` keeps its selection where it leaves out a crate for a nightly compiler.
/// `sr check --msrv --since` takes the roots that `--since` selects, without that crate, and gives the diagnostics of
/// the same check with no `--since`. Catches a check that loses the selection there, so that it takes each root again.
/// Also catches a check that keeps the crate, which rustc 1.78.0 refuses. Oracle: `sr check --msrv` of the same
/// worktree, and the fixture by hand. The MSRV context of `util` holds its library and the binaries `tool` and `left`,
/// and the base records its whole build. Then only `tool` changes: its crate prelude gets `#![feature(test)]`. So
/// `--since` selects the root `tool` alone, with the library that it links, and the check holds no unit.
#[test]
fn since_keeps_its_selection_where_a_check_leaves_out_a_crate_for_a_nightly_compiler() {
    let (release, sysroot) = old_rustc();
    let local = format!("toolchains.{release}={sysroot}");
    let scratch = Scratch::new("since-nightly");
    let mut util = "[package]\nname = \"util\"\nedition = \"2021\"\nrust-version = \"1.78\"\n".to_owned();
    for bin in ["tool", "left"] {
        writeln!(util, "\n[crates.{bin}]\nkind = \"bin\"\npath = \"src/{bin}.rs\"").unwrap();
        scratch.write(&format!("util/src/{bin}.rs"), "fn main() {}\n");
    }
    scratch.write("util/subrosa.toml", &util);
    scratch.write(".gitignore", "/store/\n/target/\n");
    // The exit code and the JSON Lines of `sr check --msrv <args>`.
    let check = |args: &[&str]| {
        let command = [&["--set", &local, "check", "--msrv", "--format", "json"][..], args].concat();
        let output = scratch.sr(&command);
        (output.status.code(), String::from_utf8(output.stdout).unwrap())
    };
    assert_eq!(check(&[]).0, Some(0));
    git::run(&scratch.0, &["init", "-q"]);
    git::run(&scratch.0, &["add", "-A"]);
    git::run(&scratch.0, &["commit", "-q", "-m", "base"]);
    scratch.write("util/src/tool.rs", "#![feature(test)]\nfn main() {}\n");
    let (code, since) = check(&["--since", "HEAD"]);
    let (whole_code, whole) = check(&[]);
    assert_eq!((code, diagnostics_of(&since)), (whole_code, diagnostics_of(&whole)));
    let warnings: Vec<String> = (diagnostics_of(&whole).iter())
        .map(|record| format!("{} {}", record.get("code").text(), record.get("message").text()))
        .collect();
    assert_eq!(
        (whole_code, warnings),
        (
            Some(0),
            vec![
                "SR4022 crate `tool` (bin) of package `util` needs a nightly compiler, so no required context checks it"
                    .to_owned()
            ]
        )
    );
    assert_eq!(
        selections(&since),
        [
            "left bin omitted unchanged -",
            "tool bin selected changed util/src/tool.rs",
            "util lib selected needed -",
        ]
    );
    // The check leaves out the one root that `--since` selects, so its build holds no action.
    let count = |record: &Json, key: &str| match record.get(key) {
        Json::Number(count) => *count,
        _ => u64::MAX,
    };
    let builds: Vec<(u64, u64)> = (records(&since, "build").into_iter().map(Json::parse))
        .map(|record| (count(&record, "compiled"), count(&record, "reused")))
        .collect();
    assert_eq!(builds, [(0, 0)]);
}
