//! Private editor sessions and saved agent reads use the same library entry points.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{Duration, Instant},
};

use rsc_fmt::{Options, StyleEdition};
use rsc_lint::Level;
use subrosa::{
    digest::B3,
    engine::{Engine, inputs::Variables},
    ops::editor::syntax::{Action, Error, Findings, Inputs, Report, ResultKind, Session, Snapshot},
    project::Edition,
    sys::rt,
};

use super::Scratch;

const SAVED: &str = "/*🦀*/ fn f() {}\n";
const DRAFT: &str = "/*🦀*/ #[allow(dead_code)] fn f() {}\n";
const RULE: &str = "workspace::handwritten_allow";
const POLICY: &str = "v1 workspace::handwritten_allow attribute allow => Explain the exception.\n";
const OPTIONS: Options = Options::new(StyleEdition::E2024);

fn snapshot(version: i32, bytes: &[u8]) -> Snapshot<'_> {
    Snapshot {
        version,
        bytes,
        edition: Edition::E2024,
        expression: false,
        project: B3::of(b"native lib"),
    }
}

fn editor() -> Instant {
    Instant::now() + Duration::from_millis(200)
}

fn agent() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn lint(levels: &BTreeMap<String, Level>) -> Action<'_> {
    Action::Lint {
        definitions: POLICY.as_bytes(),
        levels,
    }
}

fn full(report: Report<'_>) -> &Findings {
    let ResultKind::Lint(findings) = report.result else {
        panic!("{report:?}")
    };
    findings
}

/// The editor contract fixes the bytes, columns, deadlines and two edits. Shared path keys can leak the draft.
/// A version-only result identifier can suppress a removal or authorize an edit after a reconnect.
#[test]
fn one_edit_and_ten_agents() {
    let scratch = Scratch::new("editor-syntax");
    let file = "src/lib.rs";
    scratch.write(
        "subrosa.toml",
        &format!(
            "[package]\nname='fixture'\nedition='2024'\n[toolchain]\nchannel='{}'\n",
            super::pinned::channel()
        ),
    );
    scratch.write("subrosa.rules", POLICY);
    scratch.write(file, SAVED);
    let path = scratch.0.join(file);
    let trace = scratch.0.join("session.json");
    rt::Runtime::new().unwrap().run(async |runtime| {
        runtime.start_trace(&trace).unwrap();
        let session = Session::new(runtime);
        let mut engine = Engine::new(runtime, Variables::of_process());
        let policy = engine
            .read(runtime, &scratch.0.join("subrosa.rules"))
            .await
            .unwrap()
            .unwrap();
        let mut inputs = Inputs::new(&mut engine, B3::of(b"native lib"));
        let enabled = BTreeMap::from([(RULE.to_owned(), Level::Warn)]);
        let disabled = BTreeMap::from([(RULE.to_owned(), Level::Allow)]);
        let a = Action::Lint {
            definitions: &policy,
            levels: &enabled,
        };
        let b = lint(&disabled);
        let mut person = session.open(&path).unwrap();
        let seven = snapshot(7, DRAFT.as_bytes());
        person.update(seven).unwrap();
        let warning = person.request(a, editor()).await.unwrap();
        assert_eq!(person.update(snapshot(7, SAVED.as_bytes())), Err(Error::Version));
        let report = person.read(&warning, &mut inputs, seven, a, None).await.unwrap();
        assert_eq!(
            (report.path, report.version, report.digest),
            (path.as_path(), 7, B3::of(DRAFT.as_bytes()))
        );
        let syntax = person.request(Action::Syntax, agent()).await.unwrap();
        let parsed = person
            .read(&syntax, &mut inputs, seven, Action::Syntax, None)
            .await
            .unwrap();
        assert!(std::ptr::eq(report.tree.source(), parsed.tree.source()));
        let old = report.id.clone();
        let findings = full(report);
        let [(index, range, None)] = findings.hits.as_slice() else {
            panic!("{findings:?}")
        };
        let (name, level, message) = &findings.rules[*index];
        assert_eq!(
            (name.as_str(), level.as_str(), message.as_str()),
            (RULE, "warn", "Explain the exception.")
        );
        assert_eq!(*range, 9..28);
        let utf16 = |offset| DRAFT.get(..offset).unwrap().encode_utf16().count();
        assert_eq!(utf16(range.start)..utf16(range.end), 7..26);

        let saved = fs::read(&path).unwrap();
        assert_eq!(saved, SAVED.as_bytes());
        let disk = snapshot(7, &saved);
        let readers: [_; 10] = std::array::from_fn(|_| {
            let mut reader = session.open(&path).unwrap();
            reader.update(disk).unwrap();
            reader
        });
        let first = readers[0].request(a, agent());
        let pulls = readers[1..].iter().map(|r| r.request(a, agent())).collect();
        // Relinquish the first reader immediately after dispatch. The others must keep the same job.
        let mut first = Box::pin(first);
        std::future::poll_fn(|cx| {
            if let std::task::Poll::Ready(done) = first.as_mut().poll(cx) {
                drop(done.unwrap());
            }
            std::task::Poll::Ready(())
        })
        .await;
        drop(first);
        let results = rt::all(pulls).await;
        let first = readers[0].request(a, agent()).await.unwrap();
        let saved_report = readers[0].read(&first, &mut inputs, disk, a, None).await.unwrap();
        let saved_id = saved_report.id.clone();
        let clean = full(saved_report);
        assert!(clean.hits.is_empty());
        for (reader, result) in readers[1..].iter().zip(results) {
            let reply = result.unwrap();
            let report = reader.read(&reply, &mut inputs, disk, a, None).await.unwrap();
            assert_eq!(report.tree.source(), SAVED.as_bytes());
            assert!(std::ptr::eq(clean, full(report)));
        }
        let quiet = person.request(b, editor()).await.unwrap();
        assert!(
            full(person.read(&quiet, &mut inputs, seven, b, Some(&old)).await.unwrap())
                .hits
                .is_empty()
        );
        assert!(std::ptr::eq(
            findings,
            full(person.read(&warning, &mut inputs, seven, a, None).await.unwrap())
        ));
        assert_eq!(
            person.read(&warning, &mut inputs, seven, b, None).await.unwrap_err(),
            Error::Stale
        );
        let format = Action::Format(OPTIONS);
        let edits = person.request(format, editor()).await.unwrap();
        let result = person.read(&edits, &mut inputs, seven, format, None).await.unwrap();
        let ResultKind::Format(changes) = result.result else {
            panic!("{result:?}")
        };
        assert_eq!(
            changes.edits().collect::<Vec<_>>(),
            [(8..9, b"\n".as_slice()), (28..29, b"\n")]
        );
        assert_eq!(
            person.apply(&edits, &mut inputs, seven, OPTIONS).await.unwrap(),
            "/*🦀*/\n#[allow(dead_code)]\nfn f() {}\n".as_bytes()
        );
        assert_eq!(
            person.apply(&edits, &mut inputs, disk, OPTIONS).await,
            Err(Error::Stale)
        );
        let eight = snapshot(8, &saved);
        person.update(eight).unwrap();
        assert_eq!(
            person.read(&warning, &mut inputs, seven, a, None).await.unwrap_err(),
            Error::Stale
        );
        assert_eq!(
            person.apply(&edits, &mut inputs, seven, OPTIONS).await,
            Err(Error::Stale)
        );
        let cleared = person.request(a, editor()).await.unwrap();
        let clear = person.read(&cleared, &mut inputs, eight, a, Some(&old)).await.unwrap();
        assert_eq!(clear.version, 8);
        let current = clear.id.clone();
        let different_version = person
            .read(&cleared, &mut inputs, eight, a, Some(&saved_id))
            .await
            .unwrap();
        assert!(std::ptr::eq(clean, full(different_version)));
        assert!(std::ptr::eq(clean, full(clear)));
        fs::write(&path, eight.bytes).unwrap();
        drop(person);
        let mut next = session.open(&path).unwrap();
        next.update(eight).unwrap();
        assert_eq!(
            next.read(&cleared, &mut inputs, eight, a, None).await.unwrap_err(),
            Error::Stale
        );
        let pull = next.request(a, editor()).await.unwrap();
        assert!(matches!(
            next.read(&pull, &mut inputs, eight, a, Some(&current))
                .await
                .unwrap()
                .result,
            ResultKind::Unchanged
        ));
        assert!(
            full(next.read(&pull, &mut inputs, eight, a, None).await.unwrap())
                .hits
                .is_empty()
        );
        drop((next, readers));
        let mut reopened = session.open(&path).unwrap();
        reopened.update(eight).unwrap();
        let reply = reopened.request(a, editor()).await.unwrap();
        assert!(
            full(
                reopened
                    .read(&reply, &mut inputs, eight, a, Some(&current))
                    .await
                    .unwrap()
            )
            .hits
            .is_empty()
        );
        scratch.write("subrosa.rules", "v1 workspace::new attribute allow => New policy.\n");
        assert_eq!(
            reopened.read(&reply, &mut inputs, eight, a, None).await.unwrap_err(),
            Error::Stale
        );
        assert!(runtime.end_trace().is_none());
    });
    // Draft A, saved A, draft B, formatting, then a new saved read after the last close.
    let jobs = fs::read_to_string(trace).unwrap();
    assert_eq!(jobs.matches(r#""name":"compute","cat":"job""#).count(), 5, "{jobs}");
    scratch.write("subrosa.rules", POLICY);
    let (status, report) = scratch.sr_in("lint", &["lint", file, "--offline", "--format", "json"]);
    assert_eq!(status, Some(0), "{report}");
    let report = super::json::Json::parse(&report);
    let [saved] = report.get("files").items() else {
        panic!("{report:?}")
    };
    assert_eq!(saved.get("path").text(), file);
    assert_eq!(saved.get("findings"), &super::json::Json::Array(Vec::new()));
    let checked = scratch.sr(&["editor", "check", r#"{"path":"src/lib.rs"}"#]);
    assert_eq!(checked.status.code(), Some(0));
    assert_eq!(fs::read(path).unwrap(), SAVED.as_bytes());
}

/// Two equal invalid drafts need one source error. Repairing only one must leave the other readable.
/// A different project observation or grammar must never authorize a cached answer or a stale edit.
#[test]
fn invalid_drafts_repair_and_context_changes() {
    let dir = super::scratch::Scratch::new("draft-repair").unwrap();
    let file = dir.join("src/lib.rs");
    let trace = dir.join("trace");
    rt::Runtime::new().unwrap().run(async |runtime| {
        runtime.start_trace(&trace).unwrap();
        let session = Session::new(runtime);
        let mut engine = Engine::new(runtime, Variables::of_process());
        let generated = dir.join("generated.rs");
        fs::write(&generated, b"1").unwrap();
        assert_eq!(
            engine
                .read(runtime, &generated)
                .await
                .unwrap()
                .unwrap()
                .as_ref()
                .as_ref(),
            b"1"
        );
        let mut inputs = Inputs::new(&mut engine, B3::of(b"native lib"));
        let mut left = session.open(&file).unwrap();
        let mut right = session.open(&file).unwrap();
        let bad = snapshot(1, b"fn bad() {\n");
        left.update(bad).unwrap();
        right.update(bad).unwrap();
        let levels = BTreeMap::new();
        let action = lint(&levels);
        let (a, b) = rt::both(left.request(action, agent()), right.request(action, agent())).await;
        let (a, b) = (a.unwrap(), b.unwrap());
        let report = left.read(&a, &mut inputs, bad, action, None).await.unwrap();
        let other = right.read(&b, &mut inputs, bad, action, None).await.unwrap();
        let (ResultKind::Incomplete(first), ResultKind::Incomplete(second)) = (report.result, other.result) else {
            panic!("invalid Rust must not produce clean findings")
        };
        assert_eq!(first[0].code, "SR8102");
        assert!(std::ptr::eq(first, second));
        assert!(std::ptr::eq(report.tree.diagnostics(), other.tree.diagnostics()));
        assert_eq!(report.tree, rsc_syntax::parse(bad.bytes, rsc_syntax::Edition::E2024));
        assert_eq!(
            right.read(&a, &mut inputs, bad, action, None).await.unwrap_err(),
            Error::Stale
        );
        let repaired = snapshot(2, b"fn bad() { let a = 1; }\n");
        let mut prior = report.id.clone();
        for view in [
            repaired,
            snapshot(3, b"fn bad() { let a = 2; }\n"),
            snapshot(4, b"fn bad() { let a = ; }\n"),
        ] {
            left.update(view).unwrap();
            let answer = left.request(action, agent()).await.unwrap();
            let current = left
                .read(&answer, &mut inputs, view, action, Some(&prior))
                .await
                .unwrap();
            let fresh = rsc_syntax::parse(view.bytes, rsc_syntax::Edition::E2024);
            assert_eq!(current.tree, fresh);
            prior = current.id.clone();
            if view.version == 4 {
                assert!(matches!(current.result, ResultKind::Incomplete(errors) if errors[0].code == "SR8102"));
            } else {
                assert!(full(current).hits.is_empty());
            }
        }
        assert_eq!(
            left.read(&a, &mut inputs, bad, action, None).await.unwrap_err(),
            Error::Stale
        );
        assert!(matches!(
            right.read(&b, &mut inputs, bad, action, None).await.unwrap().result,
            ResultKind::Incomplete(_)
        ));
        let changed = Snapshot {
            project: B3::of(b"other target, features, compiler or generated input"),
            ..bad
        };
        assert_eq!(
            right.read(&b, &mut inputs, changed, action, None).await.unwrap_err(),
            Error::Stale
        );
        let file = snapshot(5, b"1 + 2");
        left.update(file).unwrap();
        let item = left.request(Action::Syntax, agent()).await.unwrap();
        let item = left.read(&item, &mut inputs, file, Action::Syntax, None).await.unwrap();
        assert!(
            item.tree
                .diagnostics()
                .iter()
                .any(rsc_syntax::ParseDiagnostic::rejects_parse)
        );
        let expression = Snapshot {
            expression: true,
            ..file
        };
        left.update(expression).unwrap();
        let expr = left.request(Action::Syntax, agent()).await.unwrap();
        assert_eq!(
            left.read(&expr, &mut inputs, expression, Action::Syntax, None)
                .await
                .unwrap()
                .tree,
            rsc_syntax::parse_expression(file.bytes, rsc_syntax::Edition::E2024)
        );
        let old = Snapshot {
            edition: Edition::E2021,
            ..snapshot(6, b"fn gen() {}")
        };
        left.update(old).unwrap();
        let accepted = left.request(Action::Syntax, agent()).await.unwrap();
        assert!(
            left.read(&accepted, &mut inputs, old, Action::Syntax, None)
                .await
                .unwrap()
                .tree
                .diagnostics()
                .is_empty()
        );
        let new = Snapshot {
            edition: Edition::E2024,
            ..old
        };
        left.update(new).unwrap();
        let rejected = left.request(Action::Syntax, agent()).await.unwrap();
        assert!(
            !left
                .read(&rejected, &mut inputs, new, Action::Syntax, None)
                .await
                .unwrap()
                .tree
                .diagnostics()
                .is_empty()
        );
        let edit = snapshot(7, DRAFT.as_bytes());
        let format = Action::Format(OPTIONS);
        left.update(Snapshot {
            project: changed.project,
            ..edit
        })
        .unwrap();
        let obsolete = left.request(format, agent()).await.unwrap();
        left.update(edit).unwrap();
        assert_eq!(
            left.apply(&obsolete, &mut inputs, edit, OPTIONS).await,
            Err(Error::Stale)
        );
        let formatted = left.request(format, editor()).await.unwrap();
        let result = left.read(&formatted, &mut inputs, edit, format, None).await.unwrap();
        assert!(matches!(result.result, ResultKind::Format(_)));
        assert_eq!(
            left.apply(&formatted, &mut inputs, edit, OPTIONS).await.unwrap(),
            "/*🦀*/\n#[allow(dead_code)]\nfn f() {}\n".as_bytes()
        );
        fs::write(&generated, b"2").unwrap();
        assert_eq!(
            left.apply(&formatted, &mut inputs, edit, OPTIONS).await,
            Err(Error::Stale)
        );
        assert_eq!(
            right.read(&b, &mut inputs, bad, action, None).await.unwrap_err(),
            Error::Stale
        );
        assert!(runtime.end_trace().is_none());
    });
    // One invalid check, three edits, two grammars, two editions and one layout across both projects.
    let jobs = fs::read_to_string(trace).unwrap();
    assert_eq!(jobs.matches(r#""name":"compute","cat":"job""#).count(), 9, "{jobs}");
}

/// A full queue must not displace an existing reader. Timeouts, edits and closes must release the queue.
/// Hold the actual compute slot until both readers wait. Canceled work must not run behind the surviving request.
#[test]
fn machine_lease_syntax_admission_and_cancellation() {
    let dir = super::scratch::Scratch::new("syntax-queue").unwrap();
    let trace = dir.join("trace");
    rt::Runtime::new().unwrap().run(async |runtime| {
        runtime.start_trace(&trace).unwrap();
        let session = Session::new(runtime);
        let mut engine = Engine::new(runtime, Variables::of_process());
        let mut inputs = Inputs::new(&mut engine, B3::of(b"native lib"));
        let file = Path::new("src/lib.rs");
        let mut owner = session.open(file).unwrap();
        let mut reader = session.open(file).unwrap();
        let draft = snapshot(1, DRAFT.as_bytes());
        owner.update(draft).unwrap();
        reader.update(draft).unwrap();
        let pending: Vec<_> = (0..64).map(|_| reader.request(Action::Syntax, agent())).collect();
        assert_eq!(
            owner.request(Action::Syntax, agent()).await.unwrap_err(),
            Error::Limit("pending requests")
        );
        drop(pending);
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let held = runtime.compute(move || receive.recv_timeout(Duration::from_secs(5)).unwrap());
        let pending = async {
            let first = owner.request(Action::Syntax, agent());
            let waiting = reader.request(Action::Syntax, agent());
            let canceled = reader.request(Action::Syntax, agent());
            let expire = reader.request(Action::Syntax, Instant::now() + Duration::from_millis(10));
            let done = async {
                assert_eq!(expire.await.unwrap_err(), Error::Deadline);
                owner.update(snapshot(2, SAVED.as_bytes())).unwrap();
            };
            let stop = async {
                let (result, ()) = rt::both(first, done).await;
                assert_eq!(result.unwrap_err(), Error::Stale);
            };
            let release = async {
                rt::until(stop, canceled).await.unwrap_err();
                send.send(()).unwrap();
            };
            let ((), result) = rt::both(release, waiting).await;
            let reply = result.unwrap();
            assert_eq!(
                reader
                    .read(&reply, &mut inputs, draft, Action::Syntax, None)
                    .await
                    .unwrap()
                    .tree
                    .source(),
                DRAFT.as_bytes()
            );
            let late = owner.request(Action::Syntax, agent());
            drop(owner);
            assert_eq!(late.await.unwrap_err(), Error::Stale);
            let large = vec![b' '; 512 * 1024 + 1];
            assert_eq!(reader.update(snapshot(2, &large)), Err(Error::Limit("source bytes")));
            assert_eq!(
                reader
                    .read(&reply, &mut inputs, draft, Action::Syntax, None)
                    .await
                    .unwrap_err(),
                Error::Stale
            );
        };
        rt::both(held, pending).await;
        assert!(runtime.end_trace().is_none());
    });
    let jobs = fs::read_to_string(trace).unwrap();
    assert_eq!(jobs.matches(r#""name":"compute","cat":"job""#).count(), 2, "{jobs}");
}

/// A module takes the engine and line endings of its crate. A settings change must change its revision.
#[test]
fn module_layout_uses_crate_settings() {
    let root = Scratch::new("module-settings");
    let pin = super::pinned::channel();
    let manifest = format!("[package]\nname='fixture'\nedition='2024'\n[toolchain]\nchannel='{pin}'\n");
    root.write("subrosa.toml", &format!("{manifest}{}", super::NATIVE));
    root.write("src/lib.rs", "mod nested;\n");
    root.write("src/nested/rustfmt.toml", "newline_style='Unix'\n");
    let module = "src/nested/mod.rs";
    root.write(module, "pub fn answer() -> u8 { 7 }\n");
    let layout = |config: &str, expected: &str| {
        root.write("src/rustfmt.toml", config);
        let args = [
            "query",
            "syntax",
            module,
            "--operation",
            "format",
            "--offline",
            "--format",
            "json",
        ];
        let (status, output) = root.sr_in("query", &args);
        assert_eq!(status, Some(0), "{output}");
        let report = super::json::Json::parse(&output);
        let [edit] = report.get("result").items() else {
            panic!("{report:?}")
        };
        assert_eq!(edit.get("newText").text(), expected);
        report.get("revision").text().to_owned()
    };
    let unix = layout("newline_style='Unix'", "pub fn answer() -> u8 {\n    7\n}\n");
    let windows = layout("newline_style='Windows'", "pub fn answer() -> u8 {\r\n    7\r\n}\r\n");
    let tabs = layout(
        "newline_style='Unix'\nhard_tabs=true",
        "pub fn answer() -> u8 {\n\t7\n}\n",
    );
    assert_ne!(unix, windows);
    assert_ne!(unix, tabs);
    // The native formatter takes no other `brace_style`, so a root with no `engine` runs rustfmt.
    root.write("subrosa.toml", &manifest);
    layout(
        "brace_style='AlwaysNextLine'\nnewline_style='Unix'",
        "pub fn answer() -> u8\n{\n    7\n}\n",
    );
}
