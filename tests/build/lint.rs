//! Offline structural policy on a checkout that cannot type check.

use super::{Scratch, json::Json, records};
use std::collections::BTreeMap;

/// The policy must report each authored match once. A type error, a comment and a macro body cannot change the ranges.
#[test]
fn native_lint_checks_unbuilt_source() {
    let scratch = Scratch::new("native-lint");
    scratch.write(
        "subrosa.toml",
        "[package]\nname='fixture'\n[lints]\n'workspace::a'='deny'\n",
    );
    scratch.write(
        "src/lib.rs",
        "#[allow(dead_code)]\nfn a() {}\n#[expect(dead_code)]\nfn b() { missing(); }\n// #[allow(dead_code)]\nmacro_rules! m { () => { #[allow(dead_code)] fn f() {} }; }\n",
    );
    scratch.write(
        "subrosa.rules",
        "v1 workspace::a attribute allow => Use an expectation.\nv1 workspace::b attribute expect without(reason) => Give a reason.\n",
    );
    let args = ["lint", "--offline", "--format", "json"];
    let (code, out) = scratch.sr_in("native", &args);
    assert_eq!(code, Some(1), "{out}");
    let lines = records(&out, "lint");
    let [line] = lines.as_slice() else { panic!("{out}") };
    let result = Json::parse(line);
    let [file] = result.get("files").items() else {
        panic!("{out}")
    };
    assert_eq!(file.get("path").text(), "src/lib.rs");
    assert_eq!(
        file.get("findings"),
        &Json::parse(
            r#"[{"rule":"workspace::a","level":"deny","start":0,"end":19},{"rule":"workspace::b","level":"warn","start":30,"end":50}]"#
        )
    );
    assert_eq!(scratch.sr_in("native", &args), (code, out));
    let (code, out) = scratch.sr_in(
        "native",
        &[
            "lint",
            "src/lib.rs",
            "--example",
            "workspace::a",
            "--expect",
            "0..19",
            "--offline",
            "--format",
            "json",
        ],
    );
    assert_eq!(code, Some(0), "{out}");
    let (code, out) = scratch.sr_in(
        "native",
        &[
            "lint",
            "src/lib.rs",
            "--example",
            "workspace::a",
            "--offline",
            "--format",
            "json",
        ],
    );
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("SR8104"), "{out}");
}

/// An expectation on a module must consume only the child's match. A child edit must invalidate the parent report.
#[test]
fn native_lint_links_module_expectations() {
    let scratch = Scratch::new("lint-links");
    scratch.write("subrosa.toml", "[package]\nname='fixture'\n");
    scratch.write(
        "subrosa.rules",
        "v1 workspace::a attribute allow => Use an expectation.\n",
    );
    scratch.write(
        "src/lib.rs",
        "#[cfg_attr(any(), expect(workspace::a, reason = \"case\"))]\nmod child;\n",
    );
    scratch.write("src/child.rs", "#[allow(unused)] fn f() {}");
    let args = ["lint", "--offline", "--format", "json"];
    let (code, out) = scratch.sr_in("native", &args);
    assert_eq!(code, Some(0), "{out}");
    let result = Json::parse(&out);
    let [child, parent] = result.get("files").items() else {
        panic!("{out}")
    };
    assert_eq!(child.get("path").text(), "src/child.rs");
    assert_eq!(parent.get("path").text(), "src/lib.rs");
    assert!(
        child.get("findings").items().is_empty() && parent.get("findings").items().is_empty(),
        "{out}"
    );
    scratch.write("src/child.rs", "fn f() {}");
    let (code, out) = scratch.sr_in("native", &args);
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(
        Json::parse(&out).get("files").items()[1].get("findings"),
        &Json::parse(
            r#"[{"rule":"sr::unfulfilled_expectation","level":"warn","start":0,"end":57,"expected":"workspace::a"}]"#
        )
    );
}

/// A file check must follow parent edits. Missing the inherited expectation makes a valid child fail a denial.
#[test]
fn native_lint_inherits_parent_scope_on_selection() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-selection").unwrap());
    scratch.write(
        "subrosa.toml",
        "[package]\nname='fixture'\n[lints]\n'workspace::a'='deny'\n",
    );
    scratch.write(
        "subrosa.rules",
        "v1 workspace::a attribute allow => Use an expectation.\n",
    );
    let marker = "#[cfg_attr(any(), expect(workspace::a, reason = \"case\"))]";
    scratch.write("src/other.rs", &format!("{marker} mod missing;"));
    scratch.write("src/lib.rs", "mod parent;");
    scratch.write("src/parent.rs", "#[path = \"chosen.rs\"] mod child;");
    scratch.write("src/chosen.rs", "#[allow(dead_code)] fn f() {}");
    let args = ["lint", "src/chosen.rs", "--offline", "--format", "json"];
    let denied = scratch.sr_in("native", &args);
    assert_eq!(denied.0, Some(1), "{}", denied.1);
    assert_eq!(
        Json::parse(&denied.1).get("files").items()[0].get("findings"),
        &Json::parse(r#"[{"rule":"workspace::a","level":"deny","start":0,"end":19}]"#)
    );
    scratch.write("src/lib.rs", &format!("{marker} mod parent;"));
    let (code, out) = scratch.sr_in("native", &args);
    assert_eq!(code, Some(0), "{out}");
    let result = Json::parse(&out);
    let [child] = result.get("files").items() else {
        panic!("{out}")
    };
    assert_eq!(child.get("path").text(), "src/chosen.rs");
    assert!(child.get("findings").items().is_empty(), "{out}");
    assert_eq!(scratch.sr_in("clean", &args), (code, out));
    scratch.write("src/lib.rs", "mod parent;");
    assert_eq!(scratch.sr_in("native", &args), denied);
}

/// A path edit moves the expectation to the selected file. The old file must regain its finding on a warm check.
#[test]
fn native_lint_follows_module_path_edits() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-path").unwrap());
    scratch.write("subrosa.toml", "[package]\nname='fixture'\n");
    scratch.write(
        "subrosa.rules",
        "v1 workspace::a attribute allow => Use an expectation.\n",
    );
    scratch.write(
        "src/lib.rs",
        "#[cfg_attr(any(), expect(workspace::a, reason = \"case\"))]\nmod parent;\n",
    );
    for name in ["left", "right"] {
        scratch.write(&format!("src/parts/{name}.rs"), "#[allow(dead_code)] fn f() {}");
    }
    let args = ["lint", "--offline", "--format", "json"];
    for (name, visible) in [("left", "src/parts/right.rs"), ("right", "src/parts/left.rs")] {
        scratch.write(
            "src/parent.rs",
            &format!(
                "#[path = \"parts\"] mod inline {{ #[path /* source */ = r#\"{name}.rs\"#] pub(crate) mod r#type; }}"
            ),
        );
        let (code, out) = scratch.sr_in("native", &args);
        assert_eq!(code, Some(0), "{out}");
        let result = Json::parse(&out);
        let findings: Vec<_> = result
            .get("files")
            .items()
            .iter()
            .filter(|file| !file.get("findings").items().is_empty())
            .map(|file| (file.get("path").text(), file.get("findings")))
            .collect();
        assert_eq!(
            findings,
            [(
                visible,
                &Json::parse(r#"[{"rule":"workspace::a","level":"warn","start":0,"end":19}]"#)
            )],
            "{out}"
        );
    }
    assert_eq!(scratch.sr_in("native", &args), scratch.sr_in("clean", &args));
    scratch.write("src/parent.rs", "#[path = \"missing.rs\"] mod child;");
    scratch.write("src/parent/child.rs", "#[allow(dead_code)] fn f() {}");
    let (code, out) = scratch.sr_in("native", &args);
    assert_eq!(code, Some(1), "{out}");
    let errors = records(&out, "diagnostic");
    let [error] = errors.as_slice() else { panic!("{out}") };
    let error = Json::parse(error);
    assert_eq!(error.get("code").text(), "SR8102");
    assert_eq!(
        error.get("message").text(),
        "cannot check `src/parent.rs` (`src/missing.rs` is not a package source)"
    );
}

/// An inline module in a flat source adds two directories. A new sibling file makes the child ambiguous.
#[test]
fn native_lint_tracks_both_inline_module_paths() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-inline").unwrap());
    scratch.write("subrosa.toml", "[package]\nname='fixture'\n");
    scratch.write(
        "subrosa.rules",
        "v1 workspace::path attribute allow => Use an expectation.\n",
    );
    scratch.write("src/lib.rs", "mod parent;");
    scratch.write(
        "src/parent.rs",
        "mod inline { #[cfg_attr(any(), expect(workspace::path, reason = \"case\"))] mod child; }",
    );
    scratch.write("src/parent/inline/child/mod.rs", "#[allow(dead_code)] fn f() {}");
    let args = ["lint", "--offline", "--format", "json"];
    let (code, out) = scratch.sr_in("native", &args);
    assert_eq!(code, Some(0), "{out}");
    let result = Json::parse(&out);
    let files: Vec<_> = result
        .get("files")
        .items()
        .iter()
        .map(|file| {
            assert_eq!(file.get("findings"), &Json::Array(vec![]), "{out}");
            file.get("path").text()
        })
        .collect();
    assert_eq!(files, ["src/lib.rs", "src/parent/inline/child/mod.rs", "src/parent.rs"]);
    scratch.write("src/parent/inline/child.rs", "fn other() {}");
    let (code, out) = scratch.sr_in("native", &args);
    assert_eq!(code, Some(1), "{out}");
    let errors = records(&out, "diagnostic");
    let [error] = errors.as_slice() else { panic!("{out}") };
    let error = Json::parse(error);
    assert_eq!(error.get("code").text(), "SR8102");
    assert_eq!(
        error.get("message").text(),
        "cannot check `src/parent.rs` (expected exactly one of `src/parent/inline/child.rs` and `src/parent/inline/child/mod.rs`)"
    );
}

/// Cargo trials must check source without probing rustc. A second process must reuse the completed check.
#[test]
fn native_lint_trial_never_selects_a_build_toolchain() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-trial").unwrap());
    scratch.write(
        "Cargo.toml",
        "[package]\nname='sample'\nversion='1.0.0'\nedition='2024'\n",
    );
    scratch.write("src/lib.rs", "pub fn f() { missing(); }\n");
    let trace = scratch.0.parent().unwrap().join("lint-trace.json");
    let check = || {
        let (code, out) = scratch.sr_in(
            "native",
            &[
                "lint",
                "--format",
                "json",
                "--offline",
                "--trace",
                trace.to_str().unwrap(),
            ],
        );
        assert_eq!(code, Some(0), "{out}");
        let log = std::fs::read_to_string(&trace).unwrap();
        assert!(!log.contains(r#""cat":"process""#), "{log}");
        (out, log.contains(r#""name":"NativeLint","cat":"query""#))
    };
    let (out, ran) = check();
    let result = Json::parse(&out);
    assert_eq!(result.get("complete"), &Json::Bool(true));
    assert_eq!(result.get("files").items()[0].get("path").text(), "src/lib.rs");
    assert!(ran);
    assert_eq!(check(), (out, false));
}

/// A return expression from an included file is valid Rust. Removing the call must invalidate that grammar choice.
#[test]
fn native_lint_uses_the_expression_at_an_include_site() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-expression").unwrap());
    scratch.write(
        "Cargo.toml",
        "[package]\nname='sample'\nversion='1.0.0'\nedition='2024'\n",
    );
    scratch.write("src/lib.rs", "fn value() -> Option<u8> { include!(\"value.rs\") }");
    scratch.write("src/value.rs", "Some(1)");
    let args = ["lint", "--format", "json", "--offline"];
    let (code, out) = scratch.sr_in("native", &args);
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(
        Json::parse(&out).get("files").items()[1].get("path").text(),
        "src/value.rs"
    );
    scratch.write("src/lib.rs", "// include!(\"value.rs\")\nfn value() {}");
    let (code, out) = scratch.sr_in("native", &args);
    assert_eq!(code, Some(1), "{out}");
    let diagnostics = records(&out, "diagnostic");
    let [line] = diagnostics.as_slice() else {
        panic!("{out}")
    };
    assert_eq!(
        Json::parse(line).get("message").text(),
        "src/value.rs at 0..4 — expected item"
    );
}

/// Discovery must keep a disabled definition and one owner for a rule that also belongs to a group.
/// An individual setting can override the group. A policy edit must change the answer without reading source.
#[test]
fn native_lint_catalog_tracks_policy() {
    let scratch = Scratch::new("lint-catalog");
    let project = "[package]\nname='fixture'\n[lints]\n'workspace::a'='allow'\n[lints.clippy]\ncargo={level='deny',priority=-1}\n";
    scratch.write("subrosa.toml", &format!("{project}negative_feature_names='warn'\n"));
    scratch.write("subrosa.rules", "v1 workspace::a attribute allow => Give a reason.\n");
    scratch.write("src/lib.rs", "fn incomplete(");
    let args = ["lint", "--list", "--offline", "--format", "json"];
    let catalog = || {
        let (code, out) = scratch.sr_in("native", &args);
        assert_eq!(code, Some(0), "{code:?} {}", out.lines().next().unwrap_or_default());
        let lines = records(&out, "lint-catalog");
        let [line] = lines.as_slice() else {
            panic!("expected a single catalog")
        };
        Json::parse(line)
    };
    let result = catalog();
    assert_eq!(result.get("scope").text(), ".");
    let rows = result.get("rules").items();
    let find = |name: &str| {
        let matches = rows
            .iter()
            .filter(|row| row.get("name").text() == name)
            .collect::<Vec<_>>();
        let [row] = matches.as_slice() else {
            panic!("expected one {name}")
        };
        *row
    };
    assert_eq!(
        find("workspace::a"),
        &Json::parse(
            r#"{"name":"workspace::a","provider":"native","description":"Give a reason.","groups":[],"aliases":[],"default":"warn","level":"allow","setting":"workspace::a","origin":"subrosa.toml"}"#
        )
    );
    let name = "clippy::negative_feature_names";
    assert_eq!(
        find(name),
        &Json::parse(
            r#"{"name":"clippy::negative_feature_names","provider":"clippy","description":"usage of a negative feature name","groups":["clippy::cargo"],"aliases":[],"default":"allow","level":"warn","setting":"clippy::negative_feature_names","origin":"subrosa.toml"}"#
        )
    );
    scratch.write("subrosa.toml", project);
    let edited = catalog();
    let row = edited
        .get("rules")
        .items()
        .iter()
        .find(|row| row.get("name").text() == name)
        .unwrap();
    assert_eq!(
        (row.get("level").text(), row.get("setting").text()),
        ("deny", "clippy::cargo")
    );
}

/// A retired selector must preserve the driver's warning without creating a rule or hiding a typo.
/// The same manifest can also contain an active alias, a rustc move and a real feature finding.
#[test]
fn native_lint_catalog_reports_historical_settings() {
    let scratch = Scratch::new("lint-history");
    let manifest = "[package]\nname='fixture'\nversion='1.0.0'\n[features]\nno_std=[]\n";
    let removed = "from_iter_instead_of_collect='deny'\n";
    let clippy = "[lints.clippy]\nnegative_feature_names='warn'\n";
    let old = format!("{clippy}{removed}blacklisted_name='deny'\ndouble_neg='warn'\n");
    let write = |settings: &str| scratch.write("subrosa.toml", &format!("{manifest}{settings}"));
    scratch.write("src/lib.rs", "");
    write(&old);
    let list = ["lint", "--list", "--offline", "--format", "json"];
    let compare = [
        "lint",
        "--compare",
        "clippy::negative_feature_names",
        "--offline",
        "--format",
        "json",
    ];
    let removed_message = "lint `clippy::from_iter_instead_of_collect` has been removed: lint has proved problematic";
    for args in [list.as_slice(), compare.as_slice()] {
        let (code, out) = scratch.sr_in("history", args);
        assert_eq!(code, Some(0), "{code:?}");
        let warnings = records(&out, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 3);
        for message in [
            removed_message,
            "lint `clippy::blacklisted_name` has been renamed to `clippy::disallowed_names`",
            "lint `clippy::double_neg` has been renamed to `double_negations`",
        ] {
            let warning = warnings.iter().find(|d| d.get("message").text() == message).unwrap();
            assert_eq!(warning.get("severity").text(), "warning");
            assert!(warning.get("notes").items()[0].text().contains("subrosa.toml"));
        }
        if args == list {
            let result = Json::parse(records(&out, "lint-catalog")[0]);
            let rows = result.get("rules").items();
            assert!(!rows.iter().any(|r| matches!(
                r.get("name").text(),
                "clippy::from_iter_instead_of_collect" | "clippy::double_neg"
            )));
            let rule = rows
                .iter()
                .find(|r| r.get("name").text() == "clippy::disallowed_names")
                .unwrap();
            assert_eq!(rule.get("setting").text(), "clippy::blacklisted_name");
            assert_eq!(rule.get("level").text(), "deny");
        } else {
            let reports = records(&out, "lint-comparison");
            assert_eq!(reports.len(), 1);
            assert_eq!(Json::parse(reports[0]).get("outcome").text(), "warning");
        }
    }
    // A command-line migration depends on the levels that precede it. Reuse the same store after edits.
    for (policy, status, severity) in [
        ("[lints]\nrenamed_and_removed_lints='allow'\n", 0, None),
        ("[lints]\ncap-lints={level='allow',priority=1}\n", 0, None),
        ("[lints]\nwarnings='deny'\ncap-lints='warn'\n", 0, Some("warning")),
        (
            "[lints]\nrenamed_and_removed_lints='force-warn'\ncap-lints='allow'\n",
            0,
            Some("warning"),
        ),
        ("[lints]\nwarnings='deny'\n", 1, Some("error")),
        ("[lints]\nwarnings={level='deny',priority=1}\n", 0, Some("warning")),
        ("[lints]\nwarnings={level='allow',priority=1}\n", 0, None),
        ("", 0, Some("warning")),
    ] {
        write(&format!("{policy}{clippy}{removed}"));
        let (code, out) = scratch.sr_in("history", &compare);
        assert_eq!(code, Some(status), "{out}");
        let notices = records(&out, "diagnostic");
        assert_eq!(notices.len(), usize::from(severity.is_some()), "{out}");
        if let Some(expected) = severity {
            let notice = Json::parse(notices[0]);
            assert_eq!(notice.get("message").text(), removed_message);
            assert_eq!(notice.get("severity").text(), expected);
        }
        assert_eq!(records(&out, "lint-comparison").len(), usize::from(status == 0));
    }
    write(&format!("{old}from_iter_instead_of_collec='warn'\n"));
    for args in [list.as_slice(), compare.as_slice()] {
        let (code, out) = scratch.sr_in("history", args);
        assert_eq!(code, Some(1));
        assert_eq!(records(&out, "diagnostic").len(), 1);
        assert!(out.contains("unknown lint or group `clippy::from_iter_instead_of_collec`"));
        assert!(records(&out, "lint-catalog").is_empty() && records(&out, "lint-comparison").is_empty());
    }
}

/// Cargo members opt into workspace levels. A later allow cannot lower a forbidden group in an inheriting member.
#[test]
fn native_lint_catalog_keeps_forbidden_groups() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-group").unwrap());
    scratch.write(
        "Cargo.toml",
        "[workspace]\nmembers=['a','b']\nresolver='3'\n[workspace.lints.clippy]\ncargo={level='forbid',priority=-1}\nnegative_feature_names='allow'\n",
    );
    for (dir, policy) in [
        ("a", "[lints]\nworkspace=true\n"),
        ("b", "[lints.clippy]\nnegative_feature_names='warn'\n"),
    ] {
        scratch.write(
            &format!("{dir}/Cargo.toml"),
            &format!("[package]\nname='{dir}'\nversion='1.0.0'\nedition='2024'\n{policy}"),
        );
        scratch.write(&format!("{dir}/src/lib.rs"), "");
    }
    let (code, out) = scratch.sr_in("native", &["lint", "--list", "--offline", "--format", "json"]);
    assert_eq!(code, Some(0), "{}", out.lines().next().unwrap_or_default());
    let answers = records(&out, "lint-catalog")
        .into_iter()
        .map(Json::parse)
        .collect::<Vec<_>>();
    let levels = answers
        .iter()
        .map(|answer| {
            let row = answer
                .get("rules")
                .items()
                .iter()
                .find(|rule| rule.get("name").text() == "clippy::negative_feature_names")
                .unwrap();
            (
                answer.get("scope").text(),
                row.get("level").text(),
                row.get("setting").text(),
                row.get("origin").text(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        levels,
        [
            ("a", "forbid", "clippy::cargo", "Cargo.toml"),
            ("b", "warn", "clippy::negative_feature_names", "b/Cargo.toml")
        ]
    );
}

const COMPARE: [&str; 6] = [
    "lint",
    "--compare",
    "clippy::negative_feature_names",
    "--offline",
    "--format",
    "json",
];

/// Only the driver can diagnose a forbidden group override. Losing the project selector rejects a valid source allowance.
#[test]
fn native_lint_comparison_distinguishes_a_forbidden_group_from_a_rule() {
    let scratch = Scratch::new("lint-group-override");
    let manifest = "[package]\nname='fixture'\n[features]\nno-std=[]\n[lints.clippy]\n";
    scratch.write("src/lib.rs", "#![allow(clippy::negative_feature_names)]");
    scratch.write("subrosa.toml", &format!("{manifest}cargo='forbid'\n"));
    let (code, out) = scratch.sr_in("native", &COMPARE);
    assert_eq!(code, Some(0), "{out}");
    let report = Json::parse(records(&out, "lint-comparison")[0]);
    assert_eq!(report.get("setting").text(), "clippy::cargo");
    assert_eq!(report.get("project").text(), "forbid");
    assert_eq!(report.get("effective").text(), "allow");
    assert_eq!(report.get("outcome").text(), "allowed");
    assert_eq!(
        report.get("directive"),
        &Json::parse(r#"{"path":"src/lib.rs","start":9,"end":39}"#)
    );
    scratch.write("subrosa.toml", &format!("{manifest}negative_feature_names='forbid'\n"));
    let (code, out) = scratch.sr_in("native", &COMPARE);
    assert_eq!(code, Some(1), "{out}");
    assert!(out.contains("SR8102"), "{out}");
    assert!(records(&out, "lint-comparison").is_empty(), "{out}");
}

/// Trial levels follow root Cargo flags. A cached manifest alone misses caps and forced warnings.
#[test]
fn native_lint_comparison_reads_cargo_flags() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-trial-flags").unwrap());
    scratch.write(
        "Cargo.toml",
        "[package]\nname='fixture'\nversion='1.0.0'\nedition='2024'\n[features]\nno-std=[]\n[lints.clippy]\nnegative_feature_names='warn'\n",
    );
    scratch.write("src/lib.rs", "");
    let config = ".cargo/config.toml";
    let check = |outcome: &str, origin: &str| {
        let (code, out) = scratch.sr_in("native", &COMPARE);
        assert_eq!(code, Some(0), "{out}");
        let lines = records(&out, "lint-comparison");
        let [line] = lines.as_slice() else { panic!("{out}") };
        let result = Json::parse(line);
        assert_eq!(result.get("origin").text(), origin);
        assert_eq!(result.get("outcome").text(), outcome);
    };
    check("warning", "Cargo.toml");
    scratch.write(config, "[build]\nrustflags=['-Aclippy::negative-feature-names']");
    check("allowed", config);
    // Equal manifest priorities sort by name. Flags must keep their order after the manifest.
    scratch.write(
        config,
        "[build]\nrustflags=['-Wclippy::cargo','-Aclippy::negative_feature_names']",
    );
    check("allowed", config);
    scratch.write(
        config,
        "[build]\nrustflags=['-Aclippy::negative_feature_names','-Wclippy::cargo']",
    );
    check("warning", config);
    scratch.write(config, "[build]\nrustflags=['--cap-lints=allow']");
    check("allowed", config);
    scratch.write("src/lib.rs", "#![allow(clippy::negative_feature_names)]");
    scratch.write(
        config,
        "[build]\nrustflags=['--force-warn=clippy::negative_feature_names','--cap-lints=allow']",
    );
    check("warning", config);
    scratch.write("src/lib.rs", "");
    for (table, flag) in [
        ("build", "--force-warn=warnings"),
        ("build", "--cap-lints=invalid"),
        ("target.'cfg(unix)'", "-Dclippy::cargo"),
    ] {
        scratch.write(config, &format!("[{table}]\nrustflags=['{flag}']"));
        let (code, out) = scratch.sr_in("native", &COMPARE);
        assert_eq!(code, Some(1), "{out}");
        assert!(
            out.contains("SR8102") && out.contains(flag) && records(&out, "lint-comparison").is_empty(),
            "{out}"
        );
    }
    // Cargo selects the extensionless file when both exist. Removing its flag restores the manifest.
    scratch.write(
        ".cargo/config",
        "[build]\nrustflags=['--deny', 'clippy::negative_feature_names']",
    );
    check("denied", ".cargo/config");
    scratch.write(".cargo/config", "");
    check("warning", "Cargo.toml");
    // An earlier forbid survives the same flag's later allow. Keep its original file.
    scratch.write(
        "Cargo.toml",
        "[package]\nname='fixture'\nversion='1.0.0'\nedition='2024'\n[features]\nno-std=[]\n[lints.clippy]\nnegative_feature_names='forbid'\n",
    );
    scratch.write(
        ".cargo/config",
        "[build]\nrustflags=['-Aclippy::negative_feature_names']",
    );
    check("denied", "Cargo.toml");
    // Cargo treats this key as the lint `cap_lints`. Only a compiler option can set a cap.
    scratch.write(".cargo/config", "");
    let manifest = "[package]\nname='fixture'\nversion='1.0.0'\nedition='2024'\n[features]\nno-std=[]\n[lints.rust]\ncap-lints='allow'\n[lints.clippy]\nnegative_feature_names=";
    scratch.write("Cargo.toml", &format!("{manifest}'warn'\n"));
    check("warning", "Cargo.toml");
    for invalid in ["'force-warn'", "{level='force-warn'}"] {
        scratch.write("Cargo.toml", &format!("{manifest}{invalid}\n"));
        let (code, out) = scratch.sr_in("native", &COMPARE);
        assert_eq!(code, Some(1), "{out}");
        assert!(
            out.contains("SR1003") && records(&out, "lint-comparison").is_empty(),
            "{out}"
        );
    }
}

/// A source warning activates the project warnings group. Losing either origin attributes the denial to an allowance.
/// A cap changes the winning flag but must preserve the source range.
#[test]
fn native_lint_comparison_keeps_the_source_that_enables_warnings() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-warning-origin").unwrap());
    scratch.write(
        "Cargo.toml",
        "[package]\nname='fixture'\nversion='1.0.0'\nedition='2024'\n[features]\nno-std=[]\n[lints.clippy]\nnegative_feature_names='allow'\n",
    );
    scratch.write("src/lib.rs", "#![warn(clippy::negative_feature_names)]");
    for (flags, setting, level, outcome) in [
        ("'-Dwarnings'", "warnings", "deny", "denied"),
        ("'-Dwarnings','--cap-lints=warn'", "cap-lints", "warn", "warning"),
        ("'-Awarnings'", "warnings", "allow", "allowed"),
    ] {
        scratch.write(".cargo/config.toml", &format!("[build]\nrustflags=[{flags}]\n"));
        let (code, out) = scratch.sr_in("shared", &COMPARE);
        assert_eq!(code, Some(0), "{out}");
        let lines = records(&out, "lint-comparison");
        let [line] = lines.as_slice() else { panic!("{out}") };
        let report = Json::parse(line);
        assert_eq!(report.get("project").text(), "allow");
        assert_eq!(report.get("setting").text(), setting);
        assert_eq!(report.get("origin").text(), ".cargo/config.toml");
        assert_eq!(report.get("effective").text(), level);
        assert_eq!(report.get("outcome").text(), outcome);
        let directive = report.get("directive");
        assert_eq!(directive.get("path").text(), "src/lib.rs");
        assert_eq!(directive.get("start"), &Json::Number(8));
        assert_eq!(directive.get("end"), &Json::Number(38));
    }
}

/// A cap must survive a source denial. A forced warning must survive both a suppression and a cap.
/// Compare the native manifest with the driver. Reuse one store so stale policy and severity replay fail the test.
#[test]
fn native_lint_comparison_reports_the_controlling_limit() {
    let scratch = Scratch::new("lint-limits");
    let rule = "clippy::negative_feature_names";
    let package = format!(
        "[package]\nname='fixture'\nversion='1.0.0'\nedition='2024'\n[toolchain]\nchannel='{}'\n[features]\nno-std=[]\n",
        super::pinned::channel()
    );
    for (cap, project, source, setting) in [
        ("warn", "allow", "#![deny(clippy::negative_feature_names)]", "cap-lints"),
        ("allow", "force-warn", "#![allow(clippy::negative_feature_names)]", rule),
        ("allow", "force-warn", "#![cfg_attr(test, allow(clippy::cargo))]", rule),
    ] {
        scratch.write(
            "subrosa.toml",
            &format!("{package}[lints]\ncap-lints='{cap}'\n[lints.clippy]\nnegative_feature_names='{project}'\n"),
        );
        scratch.write("src/lib.rs", source);
        let (code, out) = scratch.sr_in("limits", &COMPARE);
        assert_eq!(code, Some(0), "{out}");
        let reports = records(&out, "lint-comparison");
        let [report] = reports.as_slice() else { panic!("{out}") };
        let report = Json::parse(report);
        assert_eq!(report.get("setting").text(), setting);
        assert_eq!(report.get("origin").text(), "subrosa.toml");
        assert_eq!(report.get("project").text(), project);
        assert_eq!(report.get("effective").text(), "warn");
        assert_eq!(report.get("outcome").text(), "warning");
        if setting == "cap-lints" {
            assert_eq!(report.get("directive").get("start"), &Json::Number(8));
            assert_eq!(report.get("directive").get("end"), &Json::Number(38));
        }
        let (code, out) = scratch.sr_in("limits", &["check", "--offline", "--format", "json"]);
        assert_eq!(code, Some(0), "{out}");
        let diagnostics = records(&out, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .collect::<Vec<_>>();
        let mut messages = diagnostics
            .iter()
            .filter(|d| d.get("reason").text() == "compiler-message" && d.get("repeat") != &Json::Bool(true))
            .map(|d| d.get("message"))
            .filter(|m| m.get("code").get("code").text() == rule);
        let message = messages.next().unwrap_or_else(|| panic!("{out}"));
        assert_eq!(message.get("level").text(), "warning");
        assert_eq!(message.get("message"), report.get("findings").items()[0].get("message"));
        assert!(messages.next().is_none());
    }
    for bad in ["warnings", "cap-lints", "'workspace::sample'"] {
        scratch.write("subrosa.toml", &format!("{package}[lints]\n{bad}='force-warn'\n"));
        let (code, out) = scratch.sr_in("limits", &COMPARE);
        assert_eq!(code, Some(1), "{out}");
        assert!(
            out.contains("SR1003") && records(&out, "lint-comparison").is_empty(),
            "{out}"
        );
    }
}

/// A Unicode key can trigger both rules. A policy change or a clean edit must invalidate the old decision.
/// A false crate condition removes later directives. It cannot silence the manifest check itself.
/// Comments, line breaks and trailing commas in a constant Rust predicate must not require compiler facts.
/// The private comparison never fails a project or offers a rename, even when the driver denies the feature.
#[test]
fn native_lint_comparison_tracks_feature_policy() {
    let scratch = Scratch::new("lint-feature-policy");
    let negative = "clippy::negative_feature_names";
    let redundant = "clippy::redundant_feature_names";
    let compare = [
        "lint",
        "--offline",
        "--format",
        "json",
        "--compare",
        negative,
        "--compare",
        redundant,
    ];
    let check = ["check", "--offline", "--format", "json"];
    let manifest = "[package]\nname='fixture'\nversion='1.0.0'\nedition='2024'\n[features]\n'no_é-support'=[]\n[lints.clippy]\nnegative_feature_names='warn'\nredundant_feature_names='warn'\n";
    let manifest = format!("{manifest}\n[toolchain]\nchannel='{}'\n", super::pinned::channel());
    let messages = [
        r#"the "no_" prefix in the feature name "no_é-support" is negative"#,
        r#"the "-support" suffix in the feature name "no_é-support" is redundant"#,
    ];
    for (store, key, source, outcomes) in [
        ("shared", "no_é-support", "", ["warning", "warning"]),
        (
            "shared",
            "no_é-support",
            "#![cfg(any())]\n#![allow(clippy::negative_feature_names)]",
            ["warning", "warning"],
        ),
        (
            "shared",
            "no_é-support",
            "#![allow(clippy::negative_feature_names)]\n#![cfg(any())]",
            ["allowed", "warning"],
        ),
        (
            "shared",
            "no_é-support",
            "#![cfg_attr(any(), no_std, feature(doc_cfg))]\n#![cfg_attr(all(), doc = \"fixture\")]",
            ["warning", "warning"],
        ),
        (
            "shared",
            "no_é-support",
            "#![cfg_attr(test, deny(unused_variables))]\n#![cfg_attr(\n    any(), deny(clippy::cargo))]\n#![cfg_attr(all(\t), cfg_attr(not(\n    any()\n), allow(clippy::negative_feature_names)))]",
            ["allowed", "warning"],
        ),
        (
            "shared",
            "no_é-support",
            "#![cfg_attr(not(// C:\\src\n    any(/* outer /* r#type */ */),), allow(clippy::redundant_feature_names))]",
            ["warning", "allowed"],
        ),
        (
            "shared",
            "no_é-support",
            "#![deny(clippy::negative_feature_names)]",
            ["denied", "warning"],
        ),
        (
            "shared",
            "no_é-support",
            "#![allow(clippy::cargo)]",
            ["allowed", "allowed"],
        ),
        ("shared", "é", "", ["clean", "clean"]),
        ("shared", "no_é-support", "", ["warning", "warning"]),
        ("fresh", "no_é-support", "", ["warning", "warning"]),
    ] {
        scratch.write("subrosa.toml", &manifest.replace("no_é-support", key));
        scratch.write("src/lib.rs", source);
        let (code, candidate) = scratch.sr_in(store, &compare);
        assert_eq!(code, Some(0), "{candidate}");
        let reports = records(&candidate, "lint-comparison")
            .into_iter()
            .map(Json::parse)
            .collect::<Vec<_>>();
        let (code, reference) = scratch.sr_in(store, &check);
        assert_eq!(code, Some(i32::from(outcomes.contains(&"denied"))), "{reference}");
        let diagnostics = records(&reference, "diagnostic")
            .into_iter()
            .map(Json::parse)
            .collect::<Vec<_>>();
        let mut driver = diagnostics
            .iter()
            .filter(|d| d.get("reason").text() == "compiler-message" && d.get("repeat") != &Json::Bool(true))
            .map(|d| d.get("message"))
            .filter(|m| [negative, redundant].contains(&m.get("code").get("code").text()));
        assert_eq!(reports.len(), 2, "{candidate}");
        for (i, name) in [negative, redundant].into_iter().enumerate() {
            let report = &reports[i];
            assert_eq!(report.get("rule").text(), name);
            assert_eq!(report.get("outcome").text(), outcomes[i]);
            let hits = report.get("findings").items();
            if matches!(outcomes[i], "allowed" | "clean") {
                assert_eq!(report.get("findings"), &Json::Array(Vec::new()));
                continue;
            }
            let [hit] = hits else { panic!("{candidate}") };
            let diagnostic = driver.next().unwrap_or_else(|| panic!("{reference}"));
            let level = if outcomes[i] == "denied" { "error" } else { "warning" };
            assert_eq!(diagnostic.get("code").get("code").text(), name);
            assert_eq!(diagnostic.get("level").text(), level);
            assert_eq!(diagnostic.get("message").text(), messages[i]);
            assert_eq!(hit.get("message").text(), messages[i]);
            assert_eq!(hit.get("feature").text(), key);
            let [span] = diagnostic.get("spans").items() else {
                panic!("{reference}")
            };
            assert!(std::path::Path::new(span.get("file_name").text()).ends_with("src/lib.rs"));
            assert_eq!(span.get("is_primary"), &Json::Bool(true));
            assert_eq!(span.get("byte_start"), &Json::Number(0));
            assert_eq!(span.get("byte_end"), &Json::Number(0));
            let link = hit.get("manifest");
            assert_eq!(link.get("path").text(), "subrosa.toml");
            let start = u64::try_from(manifest.find("'no_é-support'").unwrap()).unwrap();
            assert_eq!(link.get("start"), &Json::Number(start));
            assert_eq!(link.get("end"), &Json::Number(start + 15));
            assert_eq!(
                hit.get("primary"),
                &Json::parse(r#"{"path":"src/lib.rs","start":0,"end":0}"#)
            );
            assert!(
                diagnostic
                    .get("children")
                    .items()
                    .iter()
                    .any(|d| d.get("level").text() == "help" && d.get("message") == hit.get("help"))
            );
        }
        assert_eq!(driver.next(), None, "{reference}");
    }
    for invalid in ["\u{301}name", "no_😀"] {
        scratch.write("subrosa.toml", &manifest.replace("no_é-support", invalid));
        let (code, out) = scratch.sr_in("shared", &compare);
        assert_eq!(code, Some(1), "{out}");
        assert!(
            out.contains("SR1005") && records(&out, "lint-comparison").is_empty(),
            "{out}"
        );
    }
}

/// A workspace warning at the private Clippy file belongs to each invoking root.
/// Deduplication by the original file loses the binary. A digest lookup by that file loses both edit bases.
/// The two literal digests come from `b3sum` on the exact source bytes.
#[test]
fn native_lint_replay_keeps_each_invoking_root() {
    let scratch = Scratch::new("lint-invoking-roots");
    let pin = super::pinned::channel();
    scratch.write(
        "subrosa.toml",
        &format!(
            "[package]\nname='fixture'\nedition='2024'\n[toolchain]\nchannel='{pin}'\n[features]\nno_std=[]\n[lints.clippy]\nnegative_feature_names='warn'\n"
        ),
    );
    scratch.write("src/lib.rs", "pub fn value() -> u8 { 42 }\n");
    scratch.write("src/main.rs", "fn main() {}\n");
    let check = ["check", "--offline", "--kind", "lib", "--kind", "bin", "--kind", "test"];
    let human = scratch.sr(&check);
    let stderr = String::from_utf8(human.stderr).unwrap();
    assert_eq!(human.status.code(), Some(0), "{stderr}");
    let json = scratch.sr(&[&check[..], &["--format", "json"]].concat());
    let stdout = String::from_utf8(json.stdout).unwrap();
    assert_eq!(json.status.code(), Some(0), "{stdout}");
    // The editor keeps the path of its caller. Give it the same root as the build, even under an 8.3 TEMP.
    let file = super::sources::real(&scratch.0.join("src/lib.rs"));
    let editor = scratch.sr(&[
        "editor",
        "check",
        "--offline",
        "--format",
        "json",
        file.to_str().unwrap(),
    ]);
    let saved = String::from_utf8(editor.stdout).unwrap();
    assert_eq!(editor.status.code(), Some(0), "{saved}");
    let messages = records(&saved, "rustc")
        .into_iter()
        .map(Json::parse)
        .collect::<Vec<_>>();
    let reports = records(&stdout, "diagnostic")
        .into_iter()
        .map(Json::parse)
        .collect::<Vec<_>>();
    let warning = r#"the "no_" prefix in the feature name "no_std" is negative"#;
    assert_eq!(stderr.matches(warning).count(), 2, "{stderr}");
    assert_eq!(reports.len(), 4, "{stdout}");
    assert_eq!(messages.len(), 2, "{saved}");
    for (root, digest) in [
        (
            "lib.rs",
            "b3:3942e2e0b8948fe31ef2b6b12b12a29b83d4bc2a8d65a0aeeeaf99766f394e19",
        ),
        (
            "main.rs",
            "b3:2d1ebfa706ba230165250f744796a92accba5e1b6fa357983b65319da33f8e93",
        ),
    ] {
        assert_eq!(stderr.matches(&format!("{root}:1:1")).count(), 1, "{stderr}");
        let path = scratch.0.join("src").join(root).canonicalize().unwrap();
        let mut actions = Vec::new();
        for report in &reports {
            let source = report.get("target").get("src_path").text();
            if std::path::Path::new(source).canonicalize().unwrap() != path {
                continue;
            }
            actions.push(report.get("action"));
            assert_eq!(report.get("reused"), &Json::Bool(true));
            let message = report.get("message");
            assert_eq!(message.get("message").text(), warning);
            assert_eq!(message.get("spans").items()[0].get("file_name").text(), source);
            assert!(messages.iter().any(|entry| entry.get("message") == message), "{saved}");
            let [base] = report.get("sources").items() else {
                panic!("{stdout}")
            };
            assert_eq!(base.get("file").text(), source);
            assert_eq!(base.get("digest").text(), digest);
        }
        let [first, second] = actions.as_slice() else {
            panic!("{stdout}")
        };
        assert_ne!(first, second);
    }
}

/// Check the root policy before comparison. A member file can hide an invalid root setting during a local search.
#[test]
fn native_lint_comparison_checks_the_root_clippy_configuration() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-root-config").unwrap());
    scratch.write("Cargo.toml", "[workspace]\nmembers=['a']\nresolver='3'\n");
    scratch.write(
        "a/Cargo.toml",
        "[package]\nname='a'\nversion='1.0.0'\nedition='2024'\n[features]\nno-std=[]\n[lints.clippy]\nnegative_feature_names='warn'\n",
    );
    scratch.write("a/src/lib.rs", "");
    scratch.write("a/clippy.toml", "disallowed-names=['foo']\n");
    for config in ["clippy.toml", ".clippy.toml"] {
        scratch.write(config, "# minimum\n\"msrv\" = \"1.83\"\n");
        let (code, out) = scratch.sr_in("native", &COMPARE);
        assert_eq!(code, Some(1), "{out}");
        assert!(records(&out, "lint-comparison").is_empty(), "{out}");
        let errors = records(&out, "diagnostic");
        let [line] = errors.as_slice() else { panic!("{out}") };
        let error = Json::parse(line);
        assert_eq!(error.get("code").text(), "SR1021");
        assert_eq!(error.get("source").text(), config);
        let label = &error.get("labels").items()[0];
        assert_eq!(label.get("start"), &Json::Number(10));
        assert_eq!(label.get("end"), &Json::Number(16));
    }
    scratch.write(".clippy.toml", "");
    let (code, out) = scratch.sr_in("native", &COMPARE);
    assert_eq!(code, Some(0), "{out}");
    let report = Json::parse(records(&out, "lint-comparison")[0]);
    let finding = &report.get("findings").items()[0];
    assert_eq!(finding.get("primary").get("path").text(), "a/clippy.toml");
}

/// A candidate denial must keep the command successful. The manifest key cannot replace the primary range or become an edit.
/// An unresolved condition must identify the rule and the root without publishing a partial result.
#[test]
fn native_lint_comparison_keeps_the_reference_location() {
    let scratch = Scratch::new("lint-compare");
    let manifest = "[package]\nname='fixture'\n[features]\n'no-std'=[]\n[lints.clippy]\ncargo='deny'\n";
    scratch.write("subrosa.toml", manifest);
    scratch.write("src/lib.rs", "#[allow(clippy::cargo)] pub fn first() {}");
    let read = || {
        let (code, out) = scratch.sr_in("native", &COMPARE);
        assert_eq!(code, Some(0), "{out}");
        let lines = records(&out, "lint-comparison");
        let [line] = lines.as_slice() else { panic!("{out}") };
        Json::parse(line)
    };
    let first = read();
    assert_eq!(
        first,
        Json::parse(
            r#"{"type":"lint-comparison","scope":".","toolchain":"nightly-2026-12-05","rule":"clippy::negative_feature_names","source":"src/lib.rs","project":"deny","setting":"clippy::cargo","origin":"subrosa.toml","effective":"deny","directive":null,"outcome":"denied","findings":[{"feature":"no-std","message":"the \"no-\" prefix in the feature name \"no-std\" is negative","help":"consider renaming the feature to \"std\", but make sure the feature adds functionality","primary":{"path":"src/lib.rs","start":0,"end":0},"manifest":{"path":"subrosa.toml","start":36,"end":44}}]}"#
        )
    );
    scratch.write("clippy.toml", "disallowed-names = ['foo']\n");
    let configured = read();
    assert_eq!(
        configured.get("findings").items()[0].get("primary"),
        &Json::parse(r#"{"path":"clippy.toml","start":0,"end":0}"#)
    );
    scratch.write("src/lib.rs", "#![allow(clippy::negative_feature_names)]");
    let allowed = read();
    assert_eq!(allowed.get("outcome").text(), "allowed");
    assert_eq!(
        allowed.get("directive"),
        &Json::parse(r#"{"path":"src/lib.rs","start":9,"end":39}"#)
    );
    assert_eq!(allowed.get("findings"), &Json::parse("[]"));
    scratch.write("src/lib.rs", "#![expect(clippy::negative_feature_names)]");
    assert_eq!(read().get("outcome").text(), "matched");
    scratch.write("subrosa.toml", &manifest.replace("no-std", "std"));
    assert_eq!(read().get("outcome").text(), "unmatched");
    scratch.write("src/lib.rs", "#![cfg_attr(test, no_std, allow(clippy::cargo))]");
    let (code, out) = scratch.sr_in("native", &COMPARE);
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains("SR8102")
            && out.contains("clippy::negative_feature_names")
            && out.contains("src/lib.rs")
            && records(&out, "lint-comparison").is_empty(),
        "{out}"
    );
    // Test builds change the warnings group. An explicit denial does not use that group.
    scratch.write("subrosa.toml", manifest);
    scratch.write("src/lib.rs", "#![cfg_attr(test, deny(warnings))]");
    let denied = read();
    assert_eq!(denied.get("outcome").text(), "denied");
    assert_eq!(denied.get("directive"), &Json::Null);
    scratch.write("subrosa.toml", &manifest.replace("deny", "warn"));
    let (code, out) = scratch.sr_in("native", &COMPARE);
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains("SR8102") && records(&out, "lint-comparison").is_empty(),
        "{out}"
    );
}

/// A workspace comparison uses each invoking crate's policy. Duplicate keys must keep the first link.
/// An implicit feature disappears as soon as a `dep:` entry hides it.
#[test]
fn native_lint_comparison_uses_resolved_keys() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-keys").unwrap());
    scratch.write("Cargo.toml", "[workspace]\nmembers=['a','b']\nresolver='3'\n");
    let app = "[package]\nname='a'\nversion='1.0.0'\nedition='2024'\n[lints.clippy]\ncargo='warn'\n[dependencies]\nno-heap={path='../b',optional=true}\n[features]\nno-std=[]\n";
    scratch.write("a/Cargo.toml", app);
    scratch.write("a/src/lib.rs", "#![deny(warnings)]");
    scratch.write(
        "b/Cargo.toml",
        "[package]\nname='no-heap'\nversion='1.0.0'\nedition='2024'\n[features]\nnot_b=[]\nno-std=[]\n",
    );
    scratch.write("b/src/lib.rs", "");
    let read = || {
        let (code, out) = scratch.sr_in("native", &COMPARE);
        assert_eq!(code, Some(0), "{out}");
        let reports = records(&out, "lint-comparison")
            .into_iter()
            .map(Json::parse)
            .collect::<Vec<_>>();
        let [a, b] = reports.as_slice() else { panic!("{out}") };
        assert_eq!(
            (
                a.get("scope").text(),
                a.get("project").text(),
                a.get("effective").text()
            ),
            ("a", "warn", "deny")
        );
        assert_eq!((b.get("scope").text(), b.get("outcome").text()), ("b", "allowed"));
        assert_eq!(b.get("findings"), &Json::parse("[]"));
        a.get("findings")
            .items()
            .iter()
            .map(|hit| {
                format!(
                    "{} {}",
                    hit.get("feature").text(),
                    hit.get("manifest").get("path").text()
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        read(),
        ["no-heap a/Cargo.toml", "no-std a/Cargo.toml", "not_b b/Cargo.toml"]
    );
    scratch.write("a/Cargo.toml", &format!("{app}alloc=['dep:no-heap']\n"));
    assert_eq!(read(), ["no-std a/Cargo.toml", "not_b b/Cargo.toml"]);
}

/// Cargo visits a path dependency before the next listed member. The root package follows the listed members.
/// Sorting directories gives a shared feature the wrong link and changes the order of the warnings.
#[test]
fn native_lint_comparison_visits_features_in_cargo_order() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-member-order").unwrap());
    let root = "[workspace]\nmembers=['z','a']\nresolver='2'\n";
    let package = |name: &str| {
        format!(
            "[package]\nname='pkg_{name}'\nversion='1.0.0'\nedition='2021'\n[features]\nno-{name}=[]\nno-shared=[]\n[lints.clippy]\nnegative_feature_names='warn'\n"
        )
    };
    scratch.write("Cargo.toml", &format!("{root}{}", package("root")));
    scratch.write("src/lib.rs", "");
    for member in ["z", "a", "m", "x"] {
        let mut text = package(member);
        if member == "z" {
            // Cargo sorts by the original target key. Formatting it first would visit x before m.
            text.push_str(
                "[target.'cfg( windows )'.dependencies]\npkg_m={path='../m'}\n[target.'cfg(unix)'.dependencies]\npkg_x={path='../x'}\n",
            );
        }
        scratch.write(&format!("{member}/Cargo.toml"), &text);
        scratch.write(&format!("{member}/src/lib.rs"), "");
    }
    let check = |file: &str, expected: [&str; 6]| {
        let (code, out) = scratch.sr_in("trial", &COMPARE);
        assert_eq!(code, Some(0), "{out}");
        let reports = records(&out, "lint-comparison");
        assert_eq!(reports.len(), 5, "{out}");
        for line in reports {
            let report = Json::parse(line);
            let findings = report.get("findings").items();
            let keys: Vec<_> = findings.iter().map(|hit| hit.get("feature").text()).collect();
            assert_eq!(keys, expected);
            assert_eq!(findings[0].get("manifest").get("path").text(), format!("z/{file}"));
        }
    };
    check("Cargo.toml", ["no-shared", "no-z", "no-m", "no-x", "no-a", "no-root"]);
    // The root marker moves the root without selecting a second package. Import and export must retain that order.
    scratch.write(
        "Cargo.toml",
        &format!("{}{}", root.replace("'z','a'", "'z','.','a'"), package("root")),
    );
    scratch.write(
        "rust-toolchain.toml",
        &format!("[toolchain]\nchannel='{}'\n", super::pinned::channel()),
    );
    let expected = ["no-shared", "no-z", "no-m", "no-x", "no-root", "no-a"];
    check("Cargo.toml", expected);
    let (code, out) = scratch.sr_in("trial", &["import", "--offline"]);
    assert_eq!(code, Some(0), "{out}");
    check("subrosa.toml", expected);
    let exported = std::fs::read_to_string(scratch.0.join("z/Cargo.toml")).unwrap();
    assert!(exported.contains("cfg( windows )"), "{exported}");
    for file in ["subrosa.toml", "Cargo.toml"] {
        let text = std::fs::read_to_string(scratch.0.join(file)).unwrap();
        assert!(
            text.lines()
                .any(|line| line == r#"members = ["z", "m", "x", ".", "a"]"#),
            "{text}"
        );
    }
}

/// A cargo-fuzz package can own a separate Cargo workspace. A shared feature set reports the other workspace's keys.
/// A compiler lookup at the root also gives the inner package the outer package's warning.
#[test]
fn native_lint_comparison_keeps_separate_cargo_workspaces() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-apart").unwrap());
    scratch.write(
        "rust-toolchain.toml",
        &format!("[toolchain]\nchannel='{}'\n", super::pinned::channel()),
    );
    for (dir, name, extra) in [
        ("", "outside", ""),
        ("fuzz/", "inside", "[package.metadata]\ncargo-fuzz=true\n[workspace]\n"),
    ] {
        scratch.write(
            &format!("{dir}Cargo.toml"),
            &format!(
                "[package]\nname='{name}'\nversion='1.0.0'\nedition='2021'\npublish=false\n{extra}\
                 [features]\nno-{name}=[]\n[lints.clippy]\nnegative_feature_names='warn'\n"
            ),
        );
        scratch.write(&format!("{dir}src/lib.rs"), "");
    }
    for file in ["Cargo.toml", "subrosa.toml"] {
        if file == "subrosa.toml" {
            let (code, out) = scratch.sr_in("apart", &["import", "--offline"]);
            assert_eq!(code, Some(0), "{out}");
        }
        let (code, out) = scratch.sr_in("apart", &COMPARE);
        assert_eq!(code, Some(0), "{out}");
        let mut keys = Vec::new();
        for line in records(&out, "lint-comparison") {
            let report = Json::parse(line);
            let [hit] = report.get("findings").items() else {
                panic!("{out}")
            };
            keys.push(format!(
                "{} {}",
                hit.get("feature").text(),
                hit.get("manifest").get("path").text()
            ));
        }
        keys.sort();
        assert_eq!(keys, [format!("no-inside fuzz/{file}"), format!("no-outside {file}")]);
        let (code, out) = scratch.sr_in("apart", &["check", "--workspace", "--offline", "--format", "json"]);
        assert_eq!(code, Some(0), "{out}");
        let mut warnings = Vec::new();
        for line in records(&out, "diagnostic")
            .into_iter()
            .filter(|line| line.contains("compiler-message"))
        {
            let report = Json::parse(line);
            let name = report.get("target").get("name").text();
            let message = report.get("message");
            assert_eq!(message.get("code").get("code").text(), COMPARE[2]);
            assert_eq!(
                message.get("message").text(),
                format!("the \"no-\" prefix in the feature name \"no-{name}\" is negative")
            );
            warnings.push(name.to_owned());
        }
        warnings.sort();
        assert_eq!(warnings, ["inside", "outside"]);
    }
}

/// Each selected rule keeps the crate policy. Two affixes on one key must keep both links to its first definition.
#[test]
fn native_lint_comparison_shares_feature_links() {
    let scratch = Scratch(super::scratch::Scratch::new("lint-affixes").unwrap());
    scratch.write("Cargo.toml", "[workspace]\nmembers=['a','b']\nresolver='3'\n");
    let app = "[package]\nname='a'\nversion='1.0.0'\nedition='2024'\n[features]\nno-std-support=[]\nwith-x-support=[]\n[lints.clippy]\nnegative_feature_names='deny'\nredundant_feature_names='warn'\n";
    scratch.write("a/Cargo.toml", app);
    scratch.write("a/src/lib.rs", "");
    scratch.write(
        "b/Cargo.toml",
        "[package]\nname='b'\nversion='1.0.0'\nedition='2024'\n[features]\nwith-x-support=[]\n",
    );
    scratch.write("b/src/lib.rs", "#![expect(clippy::cargo)]");
    let negative = "clippy::negative_feature_names";
    let redundant = "clippy::redundant_feature_names";
    let trace = scratch.0.parent().unwrap().join("compare-trace.json");
    let run = |last| {
        scratch.sr_in(
            "native",
            &[
                "lint",
                "--compare",
                redundant,
                "--compare",
                negative,
                "--compare",
                last,
                "--offline",
                "--format",
                "json",
                "--trace",
                trace.to_str().unwrap(),
            ],
        )
    };
    let check = |roots, workspaces| {
        let (code, out) = run(negative);
        assert_eq!(code, Some(0), "{out}");
        let log = std::fs::read_to_string(&trace).unwrap();
        assert!(!log.contains(r#""cat":"process""#), "{log}");
        assert_eq!(
            log.matches(r#""name":"LintRootLevels","cat":"query""#).count(),
            roots,
            "{log}"
        );
        assert_eq!(
            log.matches(r#""name":"LintWorkspaceFeatures","cat":"query""#).count(),
            workspaces,
            "{log}"
        );
        out
    };
    let out = check(2, 1);
    let reports = records(&out, "lint-comparison")
        .into_iter()
        .map(Json::parse)
        .collect::<Vec<_>>();
    let order = reports
        .iter()
        .map(|r| (r.get("scope").text(), r.get("rule").text(), r.get("outcome").text()))
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            ("a", negative, "denied"),
            ("a", redundant, "warning"),
            ("b", negative, "matched"),
            ("b", redundant, "matched")
        ]
    );
    let [prefix] = reports[0].get("findings").items() else {
        panic!("{out}")
    };
    let [suffix, first, last] = reports[1].get("findings").items() else {
        panic!("{out}")
    };
    let link = |key: &str| {
        let start = app.find(key).unwrap();
        Json::parse(&format!(
            r#"{{"path":"a/Cargo.toml","start":{start},"end":{}}}"#,
            start + key.len()
        ))
    };
    for finding in [prefix, suffix] {
        assert_eq!(finding.get("manifest"), &link("no-std-support"));
    }
    for finding in [first, last] {
        assert_eq!(finding.get("manifest"), &link("with-x-support"));
    }
    assert_eq!(
        first.get("help").text(),
        r#"consider renaming the feature to "x-support""#
    );
    assert_eq!(last.get("help").text(), r#"consider renaming the feature to "with-x""#);
    // Reuse both facts until their own inputs change. An edit to one root must never reparse the other.
    assert_eq!(check(0, 0), out);
    scratch.write("a/src/lib.rs", "#![allow(clippy::cargo)]");
    let edited = check(1, 0);
    assert_eq!(
        Json::parse(records(&edited, "lint-comparison")[0])
            .get("outcome")
            .text(),
        "allowed"
    );
    scratch.write("a/src/lib.rs", "");
    assert_eq!(check(1, 0), out);
    scratch.write("a/Cargo.toml", &app.replace("no-std-support", "no-alloc-support"));
    let renamed = check(0, 1);
    assert!(
        renamed.contains("no-alloc-support") && !renamed.contains("no-std-support"),
        "{renamed}"
    );
    scratch.write("a/Cargo.toml", &app.replace("'deny'", "'warn'"));
    let changed = check(1, 1);
    assert_eq!(
        Json::parse(records(&changed, "lint-comparison")[0])
            .get("outcome")
            .text(),
        "warning"
    );
    let (code, out) = run("clippy::unknown");
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains("SR8101") && records(&out, "lint-comparison").is_empty(),
        "{out}"
    );
}

/// Contract: `sr lint` checks the build script and the code that a crate includes from the script and the package.
/// A crate that links the library knows this code too.
/// Catches an omitted script, an unknown type and a stale finding after an edit of an included file.
/// Oracle: the pinned Clippy through the comparison, and the documentation of `clone_on_copy`, which needs the type of
/// its receiver: `u32` is `Copy`, and `String` is not.
#[test]
fn native_lint_types_the_code_that_a_crate_includes() {
    let scratch = Scratch::new("lint-include");
    scratch.root(&["util", "app"], "\n[lints.clippy]\nclone_on_copy = \"warn\"\n");
    scratch.write("util/subrosa.toml", "[package]\nname = \"util\"\n");
    scratch.write("app/subrosa.toml", "[package]\nname = \"app\"\n\n[deps]\nutil = true\n");
    scratch.write(
        "util/build.rs",
        "fn main() {\n    let _ = 1u32.clone();\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
         std::fs::write(out + \"/made.rs\", \"pub fn made() -> u32 { 1 }\").unwrap();\n}\n",
    );
    scratch.write(
        "util/src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/made.rs\"));\ninclude!(\"kept.in\");\n\npub fn f() {\n    \
         let _ = made().clone();\n    let _ = kept().clone();\n}\n",
    );
    scratch.write("util/src/kept.in", "pub fn kept() -> u32 { 2 }\n");
    scratch.write(
        "app/src/main.rs",
        "fn main() {\n    util::f();\n    let _ = util::made().clone();\n    let _ = util::kept().clone();\n}\n",
    );
    scratch.collects();
    // The code of each finding, and each difference from Clippy.
    let run = |args: &[&str]| -> Vec<String> {
        let stdout = String::from_utf8(scratch.sr(args).stdout).unwrap();
        let mut found = Vec::new();
        for krate in records(&stdout, "lint-crate").into_iter().map(Json::parse) {
            for file in krate.get("files").items() {
                let text = std::fs::read_to_string(scratch.0.join(file.get("path").text())).unwrap();
                for finding in file.get("findings").items() {
                    let [start, end] = ["start", "end"].map(|key| match finding.get(key) {
                        Json::Number(at) => usize::try_from(*at).unwrap(),
                        _ => panic!("{finding:?}"),
                    });
                    found.push(text.get(start..end).unwrap().to_owned());
                }
            }
            let other = ["native", "compiler"].map(|side| krate.get("comparison").get(side).items());
            found.extend(other.into_iter().flatten().map(|other| format!("{other:?}")));
        }
        found.sort();
        found
    };
    assert_eq!(
        run(&["lint", "--check", "--format", "json"]),
        [
            "1u32.clone()",
            "kept().clone()",
            "made().clone()",
            "util::kept().clone()",
            "util::made().clone()"
        ]
    );
    scratch.write("util/src/kept.in", "pub fn kept() -> String { String::new() }\n");
    assert_eq!(
        run(&["lint", "--format", "json"]),
        ["1u32.clone()", "made().clone()", "util::made().clone()"]
    );
}

/// Contract: a check with Clippy compiles each first-party crate once. The facts of a crate that passed and the
/// provisional result of rsc for each crate then need no process. The levels come from `[lints]` and the source, the
/// thresholds and the disallowed items from `clippy.toml`, the format macros from the libraries, and the code from the
/// features of the check. An attribute also sets the level of `unreachable_pub`, a lint of rustc. The compiler decides:
/// `--check` names each finding on which the two differ, such as a call of a disallowed function of the crate itself. A
/// denied finding does not fail that comparison, and a compile that did not reach its lints does.
/// Catches a second compile for the facts or for rsc, and a finding in inactive code, under an `allow` or after an
/// error in `clippy.toml`. Also a level, a range or a safe edit that differs from the compiler, a result that an edit
/// leaves behind in its own file or in another one, an edit that lints each other crate again, a changed `[toolchain]`
/// that makes `sr lint` start or fetch a compiler, an error in one crate that takes the comparison from a crate that
/// does not need it, and a library that the code does not find because its name has a hyphen.
/// Oracle: the pinned Clippy and rustc through the comparison, and each byte range counted by hand in the source.
#[test]
fn native_lint_shares_one_result_for_each_checked_crate() {
    fn findings(crates: &[Json]) -> BTreeMap<&str, &Json> {
        let files = crates.iter().flat_map(|krate| krate.get("files").items());
        files
            .map(|file| (file.get("path").text(), file.get("findings")))
            .collect()
    }
    fn compared(crates: &[Json]) -> BTreeMap<&str, (&Json, &Json)> {
        let each = crates.iter();
        each.map(|krate| {
            let answer = (krate.get("partial"), krate.get("comparison"));
            (krate.get("source").text(), answer)
        })
        .collect()
    }
    let scratch = Scratch::new("lint-crate");
    let lints = "\n[lints]\nunreachable_pub = \"warn\"\n\n[lints.clippy]\nuninlined_format_args = \"warn\"\nunreadable_literal = \"warn\"\n";
    scratch.root(&["util", "app", "free"], lints);
    scratch.write(
        "clippy.toml",
        "disallowed-methods = [\"my_util::inner::hidden\", \"std::process::exit\"]\ndisallowed-names = [\"bar\"]\n\
         too-many-arguments-threshold = 0\n",
    );
    scratch.write("free/subrosa.toml", "[package]\nname = \"free\"\n");
    scratch.write(
        "free/src/lib.rs",
        "mod inner {\n    #[allow(unreachable_pub)]\n    pub fn kept() {}\n}\n",
    );
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"my-util\"\n\n[features]\nextra = []\n",
    );
    scratch.write(
        "app/subrosa.toml",
        "[package]\nname = \"app\"\n\n[deps]\nmy-util = true\n",
    );
    let library = "mod inner;\n\npub const LIMIT: i32 = 1000000;\n\npub fn f(bar: i32) -> i32 {\n    inner::hidden();\n    \
                   return bar;\n}\n\n#[cfg(feature = \"extra\")]\npub fn g(bar: i32) -> i32 {\n    return bar;\n}\n\n\
                   #[macro_export]\n#[clippy::format_args]\nmacro_rules! say {\n    ($($arg:tt)+) => { println!($($arg)+) };\n}\n";
    scratch.write("util/src/lib.rs", library);
    let inner = "fn hidden() {}\n";
    scratch.write("util/src/inner.rs", &format!("pub {inner}"));
    scratch.write(
        "app/src/main.rs",
        "#![deny(clippy::needless_return)]\n\nfn main() {\n    let code = code();\n    my_util::say!(\"{}\", code);\n    \
         std::process::exit(code);\n}\n\nfn code() -> i32 {\n    return my_util::f(1);\n}\n",
    );
    scratch.collects();
    let trace = scratch.0.parent().unwrap().join("lint-crate.json");
    // The crates of the output, then how many of them rsc read, how often the driver ran, and how many processes ran.
    let run = |args: &[&str]| {
        let output = scratch.sr(&[args, &["--trace", trace.to_str().unwrap()]].concat());
        let stdout = String::from_utf8(output.stdout).unwrap();
        let log = std::fs::read_to_string(&trace).unwrap();
        let driver = format!(
            "\"name\":\"clippy-driver{}\",\"cat\":\"process\"",
            std::env::consts::EXE_SUFFIX
        );
        let spans = [
            "\"name\":\"LintCrate\",\"cat\":\"query\"",
            &driver,
            "\"cat\":\"process\"",
        ];
        let crates: Vec<Json> = records(&stdout, "lint-crate").into_iter().map(Json::parse).collect();
        let work = spans.map(|span| log.matches(span).count());
        ((output.status.code(), work), crates, stdout)
    };
    let (lint, check) = (["lint", "--format", "json"], ["lint", "--check", "--format", "json"]);
    let (work, crates, _) = run(&lint);
    assert_eq!((work, crates), ((Some(0), [0, 0, 0]), Vec::new()));

    let ((code, [read, drivers, _]), checked, _) = run(&check);
    assert_eq!((code, read, drivers), (Some(0), 3, 3));
    let hidden = Json::parse(
        r#"[{"rule":"unreachable_pub","level":"warn","message":"unreachable `pub` item","start":0,"end":15,"edits":[{"start":0,"end":3,"applicability":"MachineApplicable","replacement":"pub(crate)"}]}]"#,
    );
    let others = r#"{"rule":"clippy::unreadable_literal","level":"warn","message":"long literal lacking separators","start":35,"end":42,"edits":[{"start":35,"end":42,"applicability":"MaybeIncorrect","replacement":"1_000_000"}]},{"rule":"clippy::too_many_arguments","level":"warn","message":"this function has too many arguments (1/0)","start":45,"end":70,"edits":[]},{"rule":"clippy::disallowed_names","level":"warn","message":"use of a disallowed/placeholder name `bar`","start":54,"end":57,"edits":[]}"#;
    let returned = r#",{"rule":"clippy::needless_return","level":"warn","message":"unneeded `return` statement","start":98,"end":108,"edits":[{"start":98,"end":108,"applicability":"MachineApplicable","replacement":"bar"},{"start":108,"end":109,"applicability":"MachineApplicable","replacement":""}]}"#;
    let [shown, bare] = [returned, ""].map(|last| Json::parse(&format!("[{others}{last}]")));
    let denied = Json::parse(
        r#"[{"rule":"clippy::uninlined_format_args","level":"warn","message":"variables can be used directly in the `format!` string","start":74,"end":99,"edits":[{"start":90,"end":90,"applicability":"MachineApplicable","replacement":"code"},{"start":92,"end":98,"applicability":"MachineApplicable","replacement":""}]},{"rule":"clippy::disallowed_methods","level":"warn","message":"use of a disallowed method `std::process::exit`","start":105,"end":123,"edits":[]},{"rule":"clippy::needless_return","level":"deny","message":"unneeded `return` statement","start":157,"end":177,"edits":[{"start":157,"end":177,"applicability":"MachineApplicable","replacement":"my_util::f(1)"},{"start":177,"end":178,"applicability":"MachineApplicable","replacement":""}]}]"#,
    );
    let none = Json::Array(Vec::new());
    let (inside, outside) = ("util/src/inner.rs", "util/src/lib.rs");
    let (program, free) = ("app/src/main.rs", "free/src/lib.rs");
    let changed = |inner, outer| BTreeMap::from([(inside, inner), (outside, outer), (program, &denied), (free, &none)]);
    let all = |inner| changed(inner, &shown);
    assert_eq!(findings(&checked), all(&hidden));
    let lacks = r#"{"path":"util/src/lib.rs","rule":"clippy::disallowed_methods","level":"warn","message":"use of a disallowed method `my_util::inner::hidden`","start":77,"end":90,"edits":[]}"#;
    let [util, app, clean] = [(5, lacks), (3, ""), (0, "")].map(|(agreed, compiler)| {
        Json::parse(&format!(r#"{{"agreed":{agreed},"native":[],"compiler":[{compiler}]}}"#))
    });
    let each = |[util, app]: [_; 2]| {
        let whole = &Json::Null;
        BTreeMap::from([
            (outside, (whole, util)),
            (program, (whole, app)),
            (free, (whole, &clean)),
        ])
    };
    assert_eq!(compared(&checked), each([&util, &app]));

    // The next command reads the same result, and the facts of the same compile give the definition of `hidden`.
    let (work, crates, _) = run(&lint);
    assert_eq!((work, findings(&crates)), ((Some(0), [0, 0, 0]), all(&hidden)));
    let library = scratch.0.join(outside);
    let definition = [
        "query",
        "code",
        "--operation",
        "definition",
        "--position",
        "5,12",
        library.to_str().unwrap(),
    ];
    let (work, _, stdout) = run(&definition);
    assert_eq!(work, (Some(0), [0, 0, 0]));
    let found = Json::parse(stdout.trim_end());
    assert!(
        found.get("result").items()[0].get("uri").text().ends_with(inside),
        "{stdout}"
    );

    // An edit in a function body changes the findings of its own file alone.
    let text = std::fs::read_to_string(&library).unwrap();
    scratch.write(outside, &text.replacen("    return bar;", "    bar", 1));
    let (work, crates, _) = run(&lint);
    assert_eq!(
        (work, findings(&crates)),
        ((Some(0), [1, 0, 0]), changed(&hidden, &bare))
    );
    // An export changes the findings of another file, and the types that `app` can name.
    scratch.write(outside, &format!("{text}\npub use inner::hidden;\n"));
    let (work, crates, _) = run(&lint);
    assert_eq!((work, findings(&crates)), ((Some(0), [2, 0, 0]), all(&none)));
    scratch.write(outside, &text);

    // An edit reads its own crate again. Another toolchain waits for the next check.
    scratch.write(inside, &format!("pub(crate) {inner}"));
    let manifest = std::fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &manifest.replace(super::pinned::channel(), "1.0.0"));
    let (work, crates, _) = run(&lint);
    assert_eq!((work, findings(&crates)), ((Some(0), [1, 0, 0]), all(&none)));

    // A type error stops its crate and the crate that needs it before their lints.
    scratch.write("subrosa.toml", &manifest);
    scratch.write(outside, "pub fn f(bar: i32) -> i32 {\n    \"text\"\n}\n");
    let ((code, _), crates, stdout) = run(&check);
    assert_eq!((code, compared(&crates)), (Some(1), each([&Json::Null; 2])));
    let messages: Vec<Json> = records(&stdout, "diagnostic").into_iter().map(Json::parse).collect();
    let mut messages: Vec<&str> = messages.iter().map(|record| record.get("message").text()).collect();
    messages.sort_unstable();
    let unreached = [program, outside].map(|source| format!("the check did not reach the lints of `{source}`"));
    assert_eq!(messages, unreached);

    // The driver runs no lint after an error in `clippy.toml`. rsc then gives no finding, and it names that error.
    scratch.write(
        "clippy.toml",
        "disallowed-methods = [{ path = \"util::f\", reasn = \"old\" }]\n",
    );
    let (work, crates, _) = run(&lint);
    let sources = [outside, program, free];
    let empty = BTreeMap::from(sources.map(|path| (path, &none)));
    assert_eq!((work, findings(&crates)), ((Some(0), [3, 0, 0]), empty));
    let error = Json::Text("clippy.toml at 42..47 — unknown key".to_owned());
    let stopped = sources.map(|source| (source, (&error, &Json::Null)));
    assert_eq!(compared(&crates), BTreeMap::from(stopped));
}
