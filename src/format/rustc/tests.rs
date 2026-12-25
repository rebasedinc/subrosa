use super::{
    Edit, Message, Span, TestFn, TestSource, TrybuildCall, crate_lines, crate_prelude, decode, encode, message,
    test_source,
};
use crate::{
    format::state::{Decoder, Writer},
    project::Edition::{E2018, E2021},
};

/// A span of `src/lib.rs`: bytes, then the line and column of the start and of the end.
fn span(start: u64, end: u64, (line, column): (u64, u64), (end_line, end_column): (u64, u64)) -> Span {
    Span {
        file: "src/lib.rs".to_owned(),
        start,
        end,
        line,
        column,
        end_line,
        end_column,
    }
}

/// Contract (module doc): diagnostics retain rustc objects byte for byte, also through the store, and diagnostics in
/// one record share one buffer. Each gives its code, its message, its level, each machine-applicable suggestion whole,
/// and each file of its spans once. An artifact notification gives its path. The count at the end of rustc is no
/// diagnostic, and a note that points to `rustc --explain` is one. Catches lost children, spans, labels, source lines,
/// codes, messages, or levels, shifted diagnostics in shared buffers, multipart suggestions cut to one edit, counts
/// read as errors, and a file named twice or from another key. Oracle: the output of the pinned rustc for four lines of
/// source (`tests/fixtures/rustc/messages.jsonl`), with offsets by hand: line 2 starts at byte 31, and `(` is its 24th
/// character.
#[test]
fn a_diagnostic_keeps_the_object_of_rustc_whole() {
    let lines: Vec<&str> = include_str!("../../../tests/fixtures/rustc/messages.jsonl")
        .lines()
        .collect();
    assert!(matches!(message(lines[0].as_bytes()), Some(Message::Artifact(path)) if path == "o/fx.d"));
    assert!(message(lines[5].as_bytes()).is_none());
    let read: Vec<_> = [1, 2, 3, 4, 6]
        .map(|at| match message(lines[at].as_bytes()) {
            Some(Message::Diagnostic(diagnostic)) => diagnostic,
            _ => panic!("no diagnostic in {}", lines[at]),
        })
        .into();
    let shown: Vec<(&str, Option<&str>, bool)> = (read.iter())
        .map(|diagnostic| (diagnostic.json(), diagnostic.code(), diagnostic.is_warning()))
        .collect();
    assert_eq!(
        shown,
        [
            (lines[1], Some("unused_imports"), true),
            (lines[2], Some("unused_parens"), true),
            (lines[3], Some("E0308"), false),
            (lines[4], Some("unused_variables"), true),
            (lines[6], None, false),
        ]
    );
    assert!(read[2].rendered().starts_with("\u{1b}[1m\u{1b}[91merror[E0308]"));
    let messages = read.iter().map(super::Reported::message);
    assert_eq!(
        messages.collect::<Vec<_>>(),
        [
            "unused import: `std::collections::HashMap`",
            "unnecessary parentheses around block return value",
            "mismatched types",
            "unused variable: `x`",
            "For more information about this error, try `rustc --explain E0308`.",
        ]
    );
    let files: Vec<_> = read.iter().map(super::Reported::files).collect();
    let lib = vec!["src/lib.rs"];
    assert_eq!(files, [lib.clone(), lib.clone(), lib.clone(), lib, vec![]]);
    let edit = |span, replacement: &str| Edit {
        span,
        replacement: replacement.to_owned(),
    };
    let parens = [span(54, 55, (2, 24), (2, 25)), span(56, 57, (2, 26), (2, 27))];
    let suggestions: Vec<Vec<Vec<Edit>>> = read.iter().map(super::Reported::suggestions).collect();
    assert_eq!(
        suggestions,
        [
            vec![vec![edit(span(0, 31, (1, 1), (2, 1)), "")]],
            vec![parens.iter().map(|span| edit(span.clone(), "")).collect()],
            vec![],
            vec![vec![edit(span(84, 85, (3, 25), (3, 26)), "_x")]],
            vec![],
        ]
    );
    let mut w = Writer::default();
    encode(&read, &mut w);
    let bytes = w.finish();
    let mut d = Decoder::new(&bytes);
    let stored = decode(&mut d).unwrap();
    assert!(d.rest().is_empty());
    let shown: Vec<(&str, Option<&str>)> = (stored.iter())
        .map(|diagnostic| (diagnostic.json(), diagnostic.code()))
        .collect();
    let read: Vec<(&str, Option<&str>)> = (read.iter())
        .map(|diagnostic| (diagnostic.json(), diagnostic.code()))
        .collect();
    assert_eq!(shown, read);
}

/// Contract (`edits`, `top`): a suggestion is an edit set only when each edit is machine-applicable, no edit is in the
/// code that a macro expands, and no two edits overlap or start at one byte. Two children give two suggestions. The
/// counts of rustc do not read. A line with more after its object, or with a `code` or `level` of another shape than in
/// rustc, reads as its text. Catches partial suggestions, a suggestion in the code of a macro, merged alternatives,
/// counts read as warnings, lines read beyond their objects, and a code or level of another shape read as a diagnostic.
/// Oracle: lines by hand in the shape of the pinned rustc, where the alternatives of one suggestion share one list of
/// spans.
#[test]
fn a_suggestion_applies_whole_or_not_at_all() {
    let edit = |start: u64, end: u64, replacement: &str, applicability: &str| {
        format!(
            r#"{{"file_name":"src/lib.rs","byte_start":{start},"byte_end":{end},"line_start":1,"line_end":1,"column_start":1,"column_end":1,"is_primary":true,"suggested_replacement":"{replacement}","suggestion_applicability":"{applicability}"}}"#
        )
    };
    let child = |spans: &[String]| {
        format!(
            r#"{{"message":"help","code":null,"level":"help","spans":[{}],"children":[],"rendered":null}}"#,
            spans.join(",")
        )
    };
    let line = |children: &[String], message: &str| {
        format!(
            r#"{{"$message_type":"diagnostic","message":"{message}","code":null,"level":"warning","spans":[],"children":[{}],"rendered":"warning: x\n"}}"#,
            children.join(",")
        )
    };
    let suggestions = |children: &[String]| match message(line(children, "x").as_bytes()) {
        Some(Message::Diagnostic(diagnostic)) => diagnostic
            .suggestions()
            .iter()
            .map(|edits| {
                edits
                    .iter()
                    .map(|edit| (edit.span.start, edit.replacement.clone()))
                    .collect()
            })
            .collect::<Vec<Vec<_>>>(),
        _ => panic!("no diagnostic"),
    };
    let machine = "MachineApplicable";
    let mixed = child(&[edit(1, 2, "a", machine), edit(4, 5, "b", "MaybeIncorrect")]);
    let alternatives = child(&[
        edit(u64::MAX, u64::MAX, "a", machine),
        edit(u64::MAX, u64::MAX, "b", machine),
    ]);
    let overlap = child(&[edit(1, 4, "a", machine), edit(3, 5, "b", machine)]);
    let expansion = r#","expansion":{"span":{"file_name":"src/lib.rs","byte_start":0,"byte_end":3},"macro_decl_name":"m!","def_site_span":null}}"#;
    let expanded = child(&[edit(1, 2, "a", machine).replacen('}', expansion, 1)]);
    assert_eq!(
        suggestions(&[mixed, alternatives, overlap, expanded]),
        Vec::<Vec<(u64, String)>>::new()
    );
    let unexpanded = child(&[edit(1, 2, "a", machine).replacen('}', r#","expansion":null}"#, 1)]);
    assert_eq!(suggestions(&[unexpanded]), [vec![(1, "a".to_owned())]]);
    let two = [
        child(&[edit(4, 5, "b", machine), edit(1, 2, "a", machine)]),
        child(&[edit(7, 7, "c", machine)]),
    ];
    assert_eq!(
        suggestions(&two),
        [
            vec![(1, "a".to_owned()), (4, "b".to_owned())],
            vec![(7, "c".to_owned())]
        ]
    );
    let plain = line(&[], "x");
    let counts = [
        line(&[], "1 warning emitted"),
        line(&[], "2 warnings emitted"),
        line(&[], "aborting due to 2 previous errors"),
    ];
    for text in counts {
        assert!(message(text.as_bytes()).is_none(), "{text}");
    }
    let foreign = [
        format!("{plain} {{}}"),
        plain.replacen(r#""code":null"#, r#""code":"E0308""#, 1),
        plain.replacen(r#""level":"warning""#, r#""level":1"#, 1),
    ];
    for text in foreign {
        assert!(
            matches!(message(text.as_bytes()), Some(Message::Text(read)) if read == text),
            "{text}"
        );
    }
}

/// Contract: the record of unused externs reads as a fact that renders nothing, with its aliases. It keeps
/// its object byte for byte through the store, and it gives complete `unused-externs` coverage. With no record, the
/// coverage is missing. Each unfulfilled expectation reads, also one of the owned lint, as under Cargo (owner decision of
/// 2026-11-04). Catches a lost or rendered record, a lost alias, an absent record that claims
/// coverage, and a dropped expectation. Oracle: the output of the pinned rustc for
/// `#![expect(unused_crate_dependencies, unused_imports)]` with one unused `--extern dep`
/// (`tests/fixtures/rustc/unused-externs.jsonl`).
#[test]
fn a_record_of_unused_externs_is_a_fact_and_each_expectation_reads() {
    let lines: Vec<&str> = include_str!("../../../tests/fixtures/rustc/unused-externs.jsonl")
        .lines()
        .collect();
    let read = |at: usize| match message(lines[at].as_bytes()) {
        Some(Message::Diagnostic(reported)) => Some(reported),
        _ => None,
    };
    let record = read(0).unwrap();
    assert_eq!(
        (record.renders(), record.unused_externs()),
        (false, Some(vec!["dep".to_owned()]))
    );
    // The expectation of the owned lint, then that of another lint.
    for at in [1, 2] {
        let other = read(at).unwrap();
        assert_eq!(
            (other.renders(), other.code(), other.unused_externs()),
            (true, Some("unfulfilled_lint_expectations"), None)
        );
    }
    let other = read(2).unwrap();
    let mut writer = Writer::default();
    encode(&[record.clone(), other], &mut writer);
    let bytes = writer.finish();
    let decoded = decode(&mut Decoder::new(&bytes)).unwrap();
    let kept: Vec<_> = decoded.iter().map(|one| (one.json(), one.renders())).collect();
    assert_eq!(kept, [(lines[0], false), (lines[2], true)]);
    let coverage = |diagnostics: &[super::Reported]| {
        let fact = &super::facts(diagnostics)[0];
        let unused = match &fact.data {
            crate::evidence::Data::Unused(unused) => unused.clone(),
            crate::evidence::Data::Diagnostics(_) | crate::evidence::Data::Collected(_) => Vec::new(),
        };
        (fact.kind.name(), fact.coverage.name(), unused)
    };
    assert_eq!(
        coverage(&[record]),
        ("unused-externs", "complete", vec!["dep".to_owned()])
    );
    assert_eq!(coverage(&[]), ("unused-externs", "missing", Vec::new()));
}

/// Contract (module `prelude`, the Rust Reference, "Crates and source files", "Comments", "Tokens", and "Attributes"):
/// the reader gives each inner attribute of the crate prelude that names `unused_crate_dependencies`, and the first
/// `#![feature(..)]`. Catches a name in a comment, a literal, or the path of a tool, an attribute that a `]` in a
/// literal cuts short, a missed `cfg_attr`, raw name, shebang, frontmatter, or byte order mark, an attribute after the
/// prelude or in a module, a delimiter that closes in another kind, and a feature taken from `cfg_attr`, after an item,
/// or from a comment. Oracle: each case by hand from those chapters of the Reference and from RFC 3503 (frontmatter).
#[test]
fn the_crate_prelude_gives_each_attribute_of_the_owned_lint() {
    let deny = "#![deny(unused_crate_dependencies)]";
    let cases: [(&str, &[&str]); 25] = [
        ("#![deny(unused_crate_dependencies)]\nfn f() {}\n", &[deny]),
        ("// c\n#![deny(unused_crate_dependencies)]\n", &[deny]),
        ("// #![deny(unused_crate_dependencies)]\n", &[]),
        (
            "/* a /* #![deny(unused_crate_dependencies)] */ b */ #![warn(unused_crate_dependencies)]",
            &["#![warn(unused_crate_dependencies)]"],
        ),
        (
            "//! Docs.\n/*! More. */\n/** */ #![allow(unused_crate_dependencies)]",
            &["#![allow(unused_crate_dependencies)]"],
        ),
        (
            "#![cfg_attr(test, expect(unused_crate_dependencies))]",
            &["#![cfg_attr(test, expect(unused_crate_dependencies))]"],
        ),
        (
            "#![deny(\n    unused_crate_dependencies,\n    // unused_imports\n)]",
            &["#![deny( unused_crate_dependencies, // unused_imports )]"],
        ),
        (
            "# ! [deny(unused_crate_dependencies)]",
            &["# ! [deny(unused_crate_dependencies)]"],
        ),
        ("#![doc = \"unused_crate_dependencies\"]", &[]),
        ("#![doc = \"]\\\"\"] #![deny(unused_crate_dependencies)]", &[deny]),
        (
            "#![doc = r#\"]\" unused_crate_dependencies\"#] #![deny(unused_crate_dependencies)]",
            &[deny],
        ),
        (
            "#![doc = br\"]\", doc = c\"]\", doc = b']'] #![deny(unused_crate_dependencies)]",
            &[deny],
        ),
        (
            "#![cfg_attr(any(), doc = ']', doc = '\\'')] #![deny(r#unused_crate_dependencies)]",
            &["#![deny(r#unused_crate_dependencies)]"],
        ),
        ("#![allow(clippy::unused_crate_dependencies)]", &[]),
        ("#!/usr/bin/env run\n#![deny(unused_crate_dependencies)]", &[deny]),
        (
            "#!/usr/bin/env cargo\n---\nedition = \"2024\"\n---\n#![deny(unused_crate_dependencies)]",
            &[deny],
        ),
        (
            "#! /* a shebang has no `[` */ [deny(unused_crate_dependencies)]",
            &["#! /* a shebang has no `[` */ [deny(unused_crate_dependencies)]"],
        ),
        ("\u{feff}#![deny(unused_crate_dependencies)]", &[deny]),
        ("use std::fmt;\n#![deny(unused_crate_dependencies)]", &[]),
        ("#[cfg(test)]\n#![deny(unused_crate_dependencies)]", &[]),
        ("mod m {\n    #![deny(unused_crate_dependencies)]\n}\n", &[]),
        ("/* no end\n#![deny(unused_crate_dependencies)]", &[]),
        ("#![deny(unused_crate_dependencies))", &[]),
        ("#![doc(x}] #![deny(unused_crate_dependencies)]", &[]),
        ("#![doc = {[()]}] #![deny(unused_crate_dependencies)]", &[deny]),
    ];
    for (source, expected) in cases {
        assert_eq!(crate_prelude(source, E2021).0, expected, "{source:?}");
    }
    let unstable: [(&str, Option<&str>); 5] = [
        ("#![feature(test)]\nextern crate test;\n", Some("#![feature(test)]")),
        (
            "//! Benches.\n#![allow(dead_code)]\n# ! [ feature ( test ) ]\n",
            Some("# ! [ feature ( test ) ]"),
        ),
        ("#![cfg_attr(nightly, feature(test))]\n", None),
        ("#![doc = \"feature\"]\nfn f() {}\n#![feature(test)]\n", None),
        ("// #![feature(test)]\n", None),
    ];
    for (source, expected) in unstable {
        assert_eq!(crate_prelude(source, E2021).1.as_deref(), expected, "{source:?}");
    }
}

/// Contract: a source can name a crate before `::`, after `extern crate`, and in a `use` declaration, also
/// in a group, as a raw name, and with a comment before `::`. The first such line of each name counts. A name in a
/// comment, a literal, a lifetime, a field, or a variable does not count, and neither does a name after `use<` or after
/// a string with no end. Catches a missed module path, group import, or `extern crate`, a name found in a comment or a
/// literal, a variable that keeps a dependency, a line count off by one, and the tokens of another edition, which end
/// the scan before a used crate. Oracle: each case by hand from the chapters "Paths", "Use declarations", "Extern crate
/// declarations", and "Tokens" of the Reference. Its rule "Reserved prefixes" starts with edition 2021.
#[test]
fn a_source_names_a_crate_where_a_path_or_an_import_can_hold_it() {
    let names = ["anyhow", "md5", "serde"].map(str::to_owned);
    let cases: [(&str, [Option<usize>; 3]); 18] = [
        ("use anyhow::Context;\n", [Some(1), None, None]),
        (
            "\n\n#[cfg(windows)]\nfn f() -> anyhow::Result<()> {\n    Ok(())\n}\n",
            [Some(4), None, None],
        ),
        ("let e = ::anyhow::anyhow!(\"x\");", [Some(1), None, None]),
        ("extern crate md5;", [None, Some(1), None]),
        ("#[macro_use]\nextern crate md5 as hash;", [None, Some(2), None]),
        ("use {anyhow, serde::Serialize};", [Some(1), None, Some(1)]),
        ("mod m {\n    pub(crate) use anyhow;\n}\n", [Some(2), None, None]),
        ("r#anyhow::bail!(\"x\");", [Some(1), None, None]),
        ("anyhow /* a */ :: Error", [Some(1), None, None]),
        ("anyhow::a();\nserde::b();\nanyhow::c();\n", [Some(1), None, Some(2)]),
        (
            "// anyhow::Result\n/* serde::Serialize */\n/// use md5;\n",
            [None, None, None],
        ),
        (
            "\"anyhow::x\"; r#\"serde::y\"#; b\"md5::z\"; c\"anyhow::\"; br\"serde::\";",
            [None, None, None],
        ),
        (
            "let anyhow = 1;\nanyhow.max(2);\nstruct S {\n    serde: u8,\n}\n",
            [None, None, None],
        ),
        (
            "fn f<'anyhow>(x: &'anyhow u8) -> u8 {\n    'md5: loop {\n        break 'md5 *x;\n    }\n}\n",
            [None, None, None],
        ),
        ("fn f() -> impl Sized + use<'a> {\n    anyhow\n}\n", [None, None, None]),
        ("let c = '\"'; anyhow::x();", [Some(1), None, None]),
        ("let s = \"open\nanyhow::x();", [None, None, None]),
        ("/* open\nanyhow::x();", [None, None, None]),
    ];
    for (source, expected) in cases {
        assert_eq!(crate_lines(source, E2021, &names), expected, "{source:?}");
    }
    let prefixed = "m!(z\"text\");\nanyhow::x();";
    assert_eq!(crate_lines(prefixed, E2018, &names), [Some(2), None, None]);
    assert_eq!(crate_lines(prefixed, E2021, &names), [None, None, None]);
}

/// Contract: `test_source` gives each inner attribute of the crate, and each `#[test]` function at the top level or in
/// an inline module, with the fields of `TestFn`. A module of another file, a macro call, and an item that is no test
/// with an attribute that can make one give the line of the first such item. The first item that is no test and names
/// `trybuild` gives its line too. A body with another statement, or a call with no string or with an escape, gives the
/// line of that statement. A delimiter that does not close in kind, and a module that does not close, give nothing.
/// Catches a call lost or read from the wrong statement, an attribute given to the wrong test or module, a test after a
/// module that keeps its path, a test in an inline module that counts as none, a line count off by one, a test of an
/// attribute macro that counts as none, and a use of trybuild outside a test that `sr import` misses. Oracle: by hand
/// from the test crates of the corpus at their pins: tokio `tests-build/tests/macros.rs` (75fef53d), tracing-attributes
/// `tests/ui.rs` (2d55f6fa), and sqlx `tests/ui-tests.rs` (75bc0487), each cut down, and the names that libtest lists
/// for a test in a module (`tests::ui`).
#[test]
fn a_test_source_gives_each_test_and_each_call_of_trybuild() {
    let test = |name: &str, line: usize, attributes: &[&str], calls: Result<Vec<TrybuildCall>, usize>| TestFn {
        name: name.to_owned(),
        line,
        modules: Vec::new(),
        attributes: attributes.iter().map(|attribute| (*attribute).to_owned()).collect(),
        trybuild: true,
        calls,
    };
    let call = |pass: bool, path: &str, attributes: &[&str], line: usize| TrybuildCall {
        pass,
        path: path.to_owned(),
        attributes: attributes.iter().map(|attribute| (*attribute).to_owned()).collect(),
        line,
    };
    let tokio = "#[test]\n#[cfg_attr(miri, ignore)]\nfn compile_fail_full() {\n    let t = trybuild::TestCases::new();\n\n    \
                 #[cfg(feature = \"full\")]\n    t.pass(\"tests/pass/forward_args_and_output.rs\");\n\n    \
                 #[cfg(all(feature = \"rt\", not(feature = \"full\")))]\n    \
                 t.compile_fail(\"tests/fail/macros_core_no_default.rs\");\n\n    drop(t);\n}\n";
    let tracing = "// Only test on stable\n\n#[rustversion::stable]\n#[test]\nfn pass() {\n    \
                   let t = trybuild::TestCases::new();\n    t.pass(\"tests/ui/pass/*.rs\");\n}\n\n\
                   #[rustversion::attr(not(nightly), ignore = \"requires nightly\")]\n#[test]\npub fn compile_fail() {\n    \
                   let t = ::trybuild::TestCases::new();\n    t.compile_fail(\"tests/ui/fail/*.rs\");\n}\n";
    let sqlx = "#![cfg(feature = \"any\")]\nuse std::path::Path;\n\n#[test]\n#[ignore]\nfn ui_tests() {\n    \
                let t = trybuild::TestCases::new();\n    if cfg!(feature = \"postgres\") {\n        \
                t.compile_fail(\"tests/ui/postgres/*.rs\");\n    }\n}\n";
    let read = |inner: &[&str], tests: Vec<TestFn>, more: Option<usize>| TestSource {
        inner: inner.iter().map(|attribute| (*attribute).to_owned()).collect(),
        tests,
        more,
        trybuild: None,
    };
    let cases = [
        (
            tokio.to_owned(),
            Some(read(
                &[],
                vec![test(
                    "compile_fail_full",
                    3,
                    &["#[cfg_attr(miri, ignore)]"],
                    Ok(vec![
                        call(
                            true,
                            "tests/pass/forward_args_and_output.rs",
                            &["#[cfg(feature = \"full\")]"],
                            6,
                        ),
                        call(
                            false,
                            "tests/fail/macros_core_no_default.rs",
                            &["#[cfg(all(feature = \"rt\", not(feature = \"full\")))]"],
                            9,
                        ),
                    ]),
                )],
                None,
            )),
        ),
        (
            tracing.to_owned(),
            Some(read(
                &[],
                vec![
                    test(
                        "pass",
                        5,
                        &["#[rustversion::stable]"],
                        Ok(vec![call(true, "tests/ui/pass/*.rs", &[], 7)]),
                    ),
                    test(
                        "compile_fail",
                        12,
                        &["#[rustversion::attr(not(nightly), ignore = \"requires nightly\")]"],
                        Ok(vec![call(false, "tests/ui/fail/*.rs", &[], 14)]),
                    ),
                ],
                None,
            )),
        ),
        (
            sqlx.to_owned(),
            Some(read(
                &["#![cfg(feature = \"any\")]"],
                vec![test("ui_tests", 6, &["#[ignore]"], Err(8))],
                None,
            )),
        ),
        (
            format!("{tracing}\nmod more {{\n    #[test]\n    fn other() {{}}\n}}\n\nfn helper() {{}}\n"),
            Some(read(
                &[],
                vec![
                    test(
                        "pass",
                        5,
                        &["#[rustversion::stable]"],
                        Ok(vec![call(true, "tests/ui/pass/*.rs", &[], 7)]),
                    ),
                    test(
                        "compile_fail",
                        12,
                        &["#[rustversion::attr(not(nightly), ignore = \"requires nightly\")]"],
                        Ok(vec![call(false, "tests/ui/fail/*.rs", &[], 14)]),
                    ),
                    TestFn {
                        trybuild: false,
                        ..test("more::other", 19, &[], Err(19))
                    },
                ],
                None,
            )),
        ),
        (
            "#![cfg(feature = \"ui\")]\n\n#[cfg(test)]\nmod tests {\n    #![allow(unused)]\n    use super::*;\n\n    \
             #[test]\n    fn ui() {\n        let t = trybuild::TestCases::new();\n        \
             t.compile_fail(\"tests/ui/*.rs\");\n    }\n\n    mod nested {\n        #[test]\n        fn deep() {}\n    \
             }\n}\n\nmod other;\n#[test]\nfn top() {}\n"
                .to_owned(),
            Some(read(
                &["#![cfg(feature = \"ui\")]"],
                vec![
                    TestFn {
                        modules: vec!["#[cfg(test)]".to_owned(), "#![allow(unused)]".to_owned()],
                        ..test("tests::ui", 9, &[], Ok(vec![call(false, "tests/ui/*.rs", &[], 11)]))
                    },
                    TestFn {
                        modules: vec!["#[cfg(test)]".to_owned(), "#![allow(unused)]".to_owned()],
                        trybuild: false,
                        ..test("tests::nested::deep", 16, &[], Err(16))
                    },
                    TestFn {
                        trybuild: false,
                        ..test("top", 22, &[], Err(22))
                    },
                ],
                Some(20),
            )),
        ),
        (
            "macro_rules! cases { () => {} }\ncases!();\n/* #[test] */\nconst S: &str = \"#[test] fn x() {}\";\n\
             #[test]\nfn plain() {\n    assert!(true);\n}\n#[test]\nfn escaped() {\n    \
             let t = trybuild::TestCases::new();\n    t.pass(\"tests\\\\x.rs\");\n}\n"
                .to_owned(),
            Some(read(
                &[],
                vec![
                    TestFn {
                        trybuild: false,
                        ..test("plain", 6, &[], Err(7))
                    },
                    test("escaped", 10, &[], Err(12)),
                ],
                Some(1),
            )),
        ),
        (
            "#[test]\nfn ui() {}\n\nmod helpers {\n    use trybuild as tb;\n}\n\n#[rustversion::attr(nightly, test)]\n\
             fn nightly() {\n    trybuild::TestCases::new().pass(\"tests/ui/*.rs\");\n}\n"
                .to_owned(),
            Some(TestSource {
                trybuild: Some(5),
                ..read(
                    &[],
                    vec![TestFn {
                        trybuild: false,
                        ..test("ui", 2, &[], Err(2))
                    }],
                    Some(8),
                )
            }),
        ),
        (
            "#[test]\nfn f() {\n    let t = trybuild::TestCases::new(];\n}\n".to_owned(),
            None,
        ),
        ("mod open {\n    #[test]\n    fn f() {}\n".to_owned(), None),
    ];
    // An item that is no test, with an attribute that can make a test, can hold one. A built-in attribute that applies
    // no macro, an attribute of a tool, and a gate of rustversion make none.
    let making = [
        "#[tokio::test]",
        "#[rstest]",
        "#[test_case(1)]",
        "#[cfg_attr(not(miri), test)]",
        "#[rustversion::attr(nightly, test)]",
        "#[rustversion::attr[nightly, test]]",
        "#[cfg_attr{not(miri), test}]",
    ]
    .map(|attribute| {
        let source = format!("#[test]\nfn ui() {{}}\n\n{attribute}\nfn runs() {{}}\n");
        let ui = TestFn {
            trybuild: false,
            ..test("ui", 2, &[], Err(2))
        };
        (source, Some(read(&[], vec![ui], Some(4))))
    });
    let inert = (
        "#[allow(dead_code)]\n#[cfg_attr(miri, ignore)]\n#[rustfmt::skip]\n#[doc = \"text\"]\nfn helper() {}\n\n\
         #[cfg(test)]\n#[rustversion::nightly]\nmod checks {\n    #[inline]\n    #[track_caller]\n    fn ok() {}\n}\n\n\
         #[some::wrap]\nmod wrapped {}\n"
            .to_owned(),
        Some(read(&[], Vec::new(), Some(15))),
    );
    for (source, expected) in cases.into_iter().chain(making).chain([inert]) {
        assert_eq!(test_source(&source, E2021), expected, "{source}");
    }
}
