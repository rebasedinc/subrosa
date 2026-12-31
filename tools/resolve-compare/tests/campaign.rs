//! The campaign rejects invalid worker counts, selects its roots, and compares the graph of each tool.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::{Value, json};

/// A new directory with the index of `lines`.
fn index(name: &str, lines: &[Value]) -> PathBuf {
    let root = std::env::temp_dir().join(format!("sr-campaign-{name}-{}", std::process::id()));
    let mut files: BTreeMap<_, String> = BTreeMap::new();
    for line in lines {
        *files.entry(line["name"].as_str().unwrap()).or_default() += &format!("{line}\n");
    }
    fs::create_dir_all(root.join("index")).unwrap();
    for (name, text) in files {
        fs::write(root.join("index").join(name), text).unwrap();
    }
    root
}

/// The index line of a crate with normal dependencies.
fn package(name: &str, version: &str, deps: &[(&str, &str)]) -> Value {
    let dep = |&(name, req): &(&str, &str)| {
        json!({"name": name, "req": req, "features": [], "optional": false, "default_features": true, "target": null,
               "kind": "normal"})
    };
    json!({"name": name, "vers": version, "deps": deps.iter().map(dep).collect::<Vec<_>>(), "features": {},
           "cksum": "0".repeat(64), "yanked": false})
}

fn campaign(root: &Path, flags: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_resolve-compare"));
    command.arg("campaign").args([root.join("index"), root.join("report")]);
    command.args(flags).output().unwrap()
}

/// The rows of a campaign, by root.
fn rows(root: &Path, flags: &[&str]) -> BTreeMap<String, Value> {
    let run = campaign(root, flags);
    assert_eq!(run.status.code(), Some(0), "{}", String::from_utf8_lossy(&run.stderr));
    let rows = fs::read_to_string(root.join("report/roots.jsonl")).unwrap();
    let rows = rows.lines().map(|line| serde_json::from_str::<Value>(line).unwrap());
    rows.map(|row| (row["root"].as_str().unwrap().to_owned(), row))
        .collect()
}

/// A campaign needs at least one worker. Its slots must fit in a Rust slice.
/// Zero workers used to report success. An oversized count could erase a previous report before failing.
#[test]
fn invalid_worker_counts_fail_before_a_worker_starts() {
    let root = index("layout", &[package("app", "1.0.0", &[])]);
    let report = root.join("report");
    fs::create_dir(&report).unwrap();
    fs::write(report.join("roots.jsonl"), b"previous report\n").unwrap();
    for (length, reason) in [
        (0, "a campaign needs at least one worker"),
        (isize::MAX as usize / 32 + 1, "shared mapping exceeds the address space"),
        (usize::MAX / 32 + 2, "shared mapping exceeds the address space"),
    ] {
        let run = campaign(&root, &["--threads", &length.to_string()]);
        assert_eq!(run.status.code(), Some(1));
        assert_eq!(
            String::from_utf8(run.stderr).unwrap().trim_end(),
            format!("resolve-compare: {reason}")
        );
        assert_eq!(fs::read(report.join("roots.jsonl")).unwrap(), b"previous report\n");
        assert!(!report.join("summary.json").exists());
    }
    fs::remove_dir_all(root).unwrap();
}

/// Contract (`main.rs`): a run takes the last version of each crate that is not yanked, and a list can name an older one.
/// Catches a count over all versions, a yanked root, a listed root without its renamed development dependency, and a list
/// that reads an unrelated line.
#[test]
fn a_run_takes_the_last_version_of_each_crate_or_the_listed_ones() {
    let mut yanked = package("app", "1.0.2", &[]);
    yanked["yanked"] = json!(true);
    let mut old = package("app", "1.0.0", &[("alias", "=1.0.1")]);
    old["deps"][0]["kind"] = json!("dev");
    old["deps"][0]["package"] = json!("dep");
    let root = index(
        "roots",
        &[
            package("dep", "1.0.1", &[]),
            old,
            // The last line is not the highest version.
            package("app", "2.0.0", &[]),
            package("app", "1.0.1", &[]),
            yanked,
        ],
    );
    assert_eq!(rows(&root, &[]).keys().collect::<Vec<_>>(), ["app 1.0.1", "dep 1.0.1"]);
    fs::write(root.join("index/unrelated"), "invalid\n").unwrap();
    let list = root.join("list");
    fs::write(&list, "app 1.0.0\n").unwrap();
    let rows = rows(&root, &["--roots", list.to_str().unwrap()]);
    assert_eq!(rows.keys().collect::<Vec<_>>(), ["app 1.0.0"]);
    assert_eq!(rows["app 1.0.0"]["sr"]["packages"], 1);
    let summary = fs::read_to_string(root.join("report/summary.json")).unwrap();
    let summary: Value = serde_json::from_str(&summary).unwrap();
    assert_eq!((&summary["selected"], &summary["index"]), (&json!(1), &json!([])));
    fs::write(&list, "app 1.0.2\n").unwrap();
    let run = campaign(&root, &["--roots", list.to_str().unwrap()]);
    let reason = "resolve-compare: expected 1 roots, index has 0 eligible, subrosa read 0\n";
    assert_eq!(
        (run.status.code(), String::from_utf8(run.stderr).unwrap().as_str()),
        (Some(1), reason)
    );
    fs::remove_dir_all(root).unwrap();
}

/// Contract (`campaign.rs`): a row gives the graph of each tool and what differs. subrosa has an answer only when Cargo
/// accepts its graph. Catches a wrong group, a hidden older line, a lost unused package, a graph that no tool can build, and a
/// correct graph that Cargo refuses only for a package that no build uses, for an edge that a lock holds, or for an optional
/// dependency that only a weak feature names.
#[test]
fn a_row_compares_the_graph_of_each_tool() {
    let mut lazy = package("lazy", "1.0.0", &[("rare", "^1.1")]);
    lazy["deps"][0]["optional"] = json!(true);
    lazy["features"] = json!({"default": ["rare?/extra"]});
    // Its feature `rare` does not turn the dependency `rare` on, so only the weak feature names that dependency.
    let mut hidden = lazy.clone();
    hidden["name"] = json!("hidden");
    hidden["features"]["rare"] = json!([]);
    let mut rare = package("rare", "1.1.0", &[("dep", "^2")]);
    rare["features"] = json!({"extra": []});
    let mut pair = package("pair", "1.0.0", &[("dep", ">=1"), ("dep", "^1"), ("two", "^1")]);
    pair["deps"][1]["kind"] = json!("dev");
    let root = index(
        "groups",
        &[
            package("rare", "1.0.0", &[]),
            rare,
            package("dep", "1.0.0", &[]),
            package("dep", "2.0.0", &[]),
            package("one", "1.0.0", &[("dep", "^1")]),
            package("wide", "1.0.0", &[("dep", ">=1, <3")]),
            package("app", "1.0.0", &[("one", "^1"), ("wide", "^1"), ("lazy", "^1")]),
            lazy,
            hidden,
            package("idle", "1.0.0", &[("lazy", "^1")]),
            package("held", "1.0.0", &[("lazy", "^1"), ("hidden", "^1"), ("rare", "=1.0.0")]),
            package("left", "1.0.0", &[("right", "^1")]),
            package("right", "1.0.0", &[("left", "^1")]),
            package("ring", "1.0.0", &[("left", "^1")]),
            package("lost", "1.0.0", &[("dep", "^3")]),
            package("two", "1.0.0", &[("dep", "^2")]),
            pair,
        ],
    );
    let mut rows = rows(&root, &[]);
    for row in rows.values_mut() {
        for tool in ["sr", "cargo", "buck2"] {
            row[tool].as_object_mut().unwrap().remove("us").unwrap();
        }
    }
    // Cargo gives `wide` the newest line, so it holds two versions of `dep`. subrosa uses the line that `one` needs.
    // `rare?/extra` turns no dependency on, but the lock of Cargo holds `rare`.
    let other = json!({"packages": 5, "copies": 1, "unused": 1, "group": "fewerCopies", "older": 1});
    let with = |tool: &str| {
        let mut row = other.clone();
        row["only"] = json!({"sr": [], tool: ["dep 2.0.0"]});
        row
    };
    let app = json!({"root": "app 1.0.0", "native": "graphs", "sr": {"packages": 4, "copies": 0, "unused": 0},
                     "cargo": with("cargo"), "buck2": with("buck2")});
    assert_eq!(rows["app 1.0.0"], app);
    assert_eq!(
        rows["idle 1.0.0"]["sr"],
        json!({"packages": 1, "copies": 0, "unused": 0})
    );
    assert_eq!(
        rows["idle 1.0.0"]["cargo"],
        json!({"packages": 1, "copies": 0, "unused": 2, "group": "same"})
    );
    // Only Cargo needs `rare ^1.1` here, and its lock holds one version of a line.
    assert_eq!(
        rows["held 1.0.0"]["sr"],
        json!({"packages": 3, "copies": 0, "unused": 0})
    );
    assert_eq!(rows["held 1.0.0"]["cargo"]["group"], "onlySr");
    // A test of `pair` links both of its entries, so subrosa binds them to one version of `dep`. Cargo binds two.
    assert_eq!(rows["pair 1.0.0"]["cargo"]["group"], "otherVersions");
    // Cargo rejects a cycle after the native solver returns a graph. A missing version is a native conflict.
    assert_eq!(rows["ring 1.0.0"]["native"], "graphs");
    assert_eq!(rows["lost 1.0.0"]["native"], "conflicts");
    for (root, reason) in [
        ("ring 1.0.0", "Cargo refuses the graph. cyclic package dependency: "),
        ("lost 1.0.0", "no version of `dep` matches `^3`"),
    ] {
        let row = &rows[root];
        assert!(row["sr"]["error"].as_str().unwrap().contains(reason), "{row}");
        assert_eq!(
            (&row["cargo"]["group"], &row["buck2"]["group"]),
            (&json!("neither"), &json!("neither"))
        );
    }
    fs::remove_dir_all(root).unwrap();
}

/// Contract (`reindeer.rs`): Buck2 gets the newest line of a range with an upper bound, and a range without one needs a rule.
/// The requirement of a project stays. Catches a rule that keeps, cuts or refuses the wrong requirement. The unit tests of
/// Reindeer (`semver_ext.rs` at 12195be7) name the requirements that it keeps and those with more than one line.
#[test]
fn buck2_takes_one_line_or_needs_a_rule() {
    let cases = [
        // One line, so Reindeer keeps the requirement.
        ("^1", Some("1.5.0")),
        ("^0.14.6", Some("0.14.7")),
        ("~1.4", Some("1.4.2")),
        ("~0.1.0", Some("0.1.5")),
        (">=1.0.100, <1.0.200", Some("1.0.150")),
        ("=1", Some("1.5.0")),
        ("=0.1", Some("0.1.5")),
        ("=0.0.1", Some("0.0.1")),
        // The newest line below the upper bound. No version of line 4 exists, and Cargo alone takes 3.0.0.
        (">=1, <3", Some("2.0.0")),
        (">=0.1, <0.3", Some("0.2.5")),
        ("<=2", Some("2.0.0")),
        (">=1, <5", None),
        // No upper bound, or the bound of `0`, which has no newest line.
        ("*", None),
        (">=1", None),
        ("~0", None),
        ("^0", None),
        ("^0.0", None),
        ("=0", None),
        ("=0.0", None),
        ("<1", None),
    ];
    let versions = [
        "0.0.1", "0.0.2", "0.1.5", "0.2.5", "0.14.7", "1.0.150", "1.4.2", "1.5.0", "2.0.0", "3.0.0",
    ];
    let mut lines: Vec<_> = versions.iter().map(|version| package("dep", version, &[])).collect();
    for (at, (req, _)) in cases.iter().enumerate() {
        lines.push(package(&format!("user{at}"), "1.0.0", &[("dep", req)]));
        lines.push(package(&format!("app{at}"), "1.0.0", &[(&format!("user{at}"), "^1")]));
    }
    let root = index("rule", &lines);
    let rows = rows(&root, &["--graphs"]);
    for (at, (req, expected)) in cases.iter().enumerate() {
        let app = &rows[&format!("app{at} 1.0.0")];
        let records = app["buck2"]["graph"]["records"].as_object();
        let found = records.and_then(|records| records.keys().find_map(|id| id.strip_prefix("dep ")));
        assert_eq!(found, *expected, "{req}: {}", app["buck2"]);
        assert_eq!(rows[&format!("user{at} 1.0.0")]["buck2"]["group"], "same", "{req}");
    }
    fs::remove_dir_all(root).unwrap();
}
