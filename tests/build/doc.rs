//! `sr doc`.

use super::Scratch;
use super::assert_doc_crates;
use super::await_until;
use super::doc_edit;
use super::doc_fixture;
use super::doc_run;
use super::doc_started;
use super::doc_tree;
use super::ends;
#[cfg(unix)]
use super::exit_of;
use super::file_identity;
use super::json::Json;
use super::live;
use super::pinned;
use super::reaped;
use super::records;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;

/// A changed macro generates a different public item. The rebuild report must attribute the rustdoc run to changed inputs.
/// The two macro bodies supply two distinct item names. A stale rustdoc result or a missing input reason
/// changes the observed result.
#[test]
fn a_changed_documentation_macro_explains_the_new_compiler_input() {
    let scratch = Scratch::new("doc-input");
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n[crates.util]\nkind = \"proc-macro\"\n",
    );
    scratch.write("app/src/main.rs", "#[cfg(doc)]\nutil::sampled!();\nfn main() {}\n");
    for item in ["FirstItem", "SecondItem"] {
        scratch.write(
            "util/src/lib.rs",
            &format!(
                r#"use proc_macro::TokenStream;
#[proc_macro]
pub fn sampled(_: TokenStream) -> TokenStream {{ "pub struct {item};".parse().unwrap() }}
"#
            ),
        );
        let output = scratch.sr(&["doc", "-p", "app", "--no-deps"]);
        assert_eq!(output.status.code(), Some(0));
        assert!(scratch.0.join(format!("target/doc/app/struct.{item}.html")).is_file());
    }
    let why = scratch.sr(&["why", "rebuild", "app", "--format", "json"]);
    let rows: Vec<_> = records(&String::from_utf8(why.stdout).unwrap(), "rebuild")
        .into_iter()
        .map(Json::parse)
        .collect();
    let reasons: Vec<_> = rows
        .iter()
        .map(|row| (row.get("end").text(), row.get("reason").text()))
        .collect();
    assert_eq!(
        (why.status.code(), reasons.as_slice()),
        (Some(0), &[("ran", "inputs")][..]),
        "{rows:?}"
    );
}

/// Shared documentation keys both the contents and the metadata that its macro reads.
/// Changing only the modification time must give the same public page as a clean store.
#[test]
fn shared_documentation_keeps_file_contents_and_metadata() {
    let fixture = |name| grouped(name, &["one"], &[("p", &["g"], "#[cfg(doc)]\ng::page!();\n")], &["p"]);
    let warm = fixture("doc-observed");
    let input = fs::canonicalize(&*warm.0).unwrap().join("observed.txt");
    fs::write(&input, "sample").unwrap();
    let stamp = |seconds| {
        fs::File::options()
            .write(true)
            .open(&input)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    };
    let source = format!(
        r##"use proc_macro::TokenStream;
#[proc_macro]
pub fn page(_: TokenStream) -> TokenStream {{
    let path = {input:?};
    let bytes = std::fs::read_to_string(path).unwrap();
    let modified = std::fs::metadata(path).unwrap().modified().unwrap();
    let seconds = modified.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    format!("#[doc = {{:?}}] pub struct Fact;", format!("{{bytes}} {{seconds}}")).parse().unwrap()
}}
"##
    );
    let macro_source = format!("{}/src/lib.rs", super::sources::registry_tree("g", '3'));
    let page = |scratch: &Scratch| {
        let (output, _) = doc_run(scratch, "one", &["doc"]);
        assert_eq!(output.status.code(), Some(0));
        fs::read_to_string(scratch.0.join("one/target/doc/p/struct.Fact.html")).unwrap()
    };
    warm.write(&macro_source, &source);
    stamp(1_700_000_000);
    assert!(page(&warm).contains("sample 1700000000"));
    let state = fs::read_to_string(warm.0.join("one/target/doc/.subrosa/state")).unwrap();
    assert_ne!(state.lines().nth(1), Some("-"), "{state}");
    stamp(1_700_000_001);
    let edited = page(&warm);
    let clean = fixture("doc-observed-clean");
    clean.write(&macro_source, &source);
    let fresh = page(&clean);
    assert!(fresh.contains("sample 1700000001"));
    assert_eq!(edited, fresh);
}

/// Contract (and Keys and records). `sr doc` documents each member and
/// each library that a member links, one step for each crate. It names the page of the first root crate. The page of `b`
/// links to `a` and to `mid`, and `crates.js` lists each crate once. The group of the shared crates is a result of the
/// store, with no `help.html` and no `settings.html`. The JSON stream announces each compile and each step that the docs
/// need, and no other compile. It ends each one once, in a cold run and in a second worktree on
/// the warm store alike. Each step starts after the end of each node that it needs. A warm `sr doc` starts no process,
/// and neither does `sr doc -p a` after it, whose stream announces the steps of the doc state and ends each as reused. `--document-private-items` documents a private item, which the other runs
/// leave out. Catches a stream that announces the compiles of `b` and `c`, which no step needs, and ends neither.
/// Catches a step that starts before the step of a name or before a compile that it needs. Catches a page with no link
/// to a dependency, and a group that holds the files of the last crate. Catches a warm run that runs again, a group for
/// each request, and a private item that the option leaves out. Oracle: the hrefs and the list that rustdoc 1.99.1
/// writes for the fixture, derived by hand from its output format.
#[test]
fn sr_doc_documents_each_crate_and_a_warm_run_starts_nothing() {
    let scratch = doc_fixture("doc-cold", &["one", "two"]);
    let (cold, _) = doc_run(&scratch, "one", &["--format", "json", "doc"]);
    assert_eq!(cold.status.code(), Some(0));
    let (second, _) = doc_run(&scratch, "two", &["--format", "json", "doc"]);
    assert_eq!(second.status.code(), Some(0));
    // The compiles that the steps need: the build script of `leaf`, its run, then `leaf`, `mid`, and `a`. Then the steps
    // of the group, `leaf` and `mid`, and the local steps of `a`, `b`, and `c`, which follow the compiles in the log.
    let (crates, events) = doc_events(&cold.stdout);
    let mut started: Vec<&str> = (events.iter())
        .filter(|(event, _)| event == "start")
        .map(|&(_, node)| crates[node].as_str())
        .collect();
    started.sort_unstable();
    let mut expected = [
        "a",
        "build-script-build",
        "build-script-build",
        "leaf",
        "mid",
        "a",
        "b",
        "c",
        "leaf",
        "mid",
    ];
    expected.sort_unstable();
    assert_eq!(started, expected);
    // Each announced node and its one end, in name order.
    let ended = |stdout: &[u8]| {
        let (crates, ends) = ends(&String::from_utf8_lossy(stdout));
        let mut ended: Vec<String> = (crates.iter().zip(ends))
            .map(|(krate, ends)| format!("{krate} {}", ends.join(" ")))
            .collect();
        ended.sort_unstable();
        ended
    };
    assert_eq!(ended(&cold.stdout), expected.map(|krate| format!("{krate} ran")));
    // The second worktree takes each compile and the group from the store, and runs each local step.
    let warm = [
        "a ran",
        "a reused",
        "b ran",
        "build-script-build reused",
        "build-script-build reused",
        "c ran",
        "leaf reused",
        "leaf reused",
        "mid reused",
        "mid reused",
    ];
    assert_eq!(ended(&second.stdout), warm);
    let steps = crates.len() - 5;
    let step = |name: &str| steps + crates[steps..].iter().position(|known| known == name).unwrap();
    let compile = |name: &str| crates[..steps].iter().position(|known| known == name).unwrap();
    let run = crates[..steps]
        .iter()
        .rposition(|known| known == "build-script-build")
        .unwrap();
    let at = |kind: &str, node: usize| {
        let at = (events.iter()).position(|(event, action)| event == kind && *action == node);
        at.unwrap_or_else(|| panic!("no {kind} of node {node}: {events:?}"))
    };
    // Each step waits for the compiles that its check needs, and for the step of each name of its closure. Each local
    // step waits for the group.
    let group = [step("leaf"), step("mid")];
    let needs = [
        ("leaf", vec![run]),
        ("mid", vec![compile("leaf"), step("leaf")]),
        ("a", [&[compile("mid"), step("mid")][..], &group].concat()),
        (
            "b",
            [&[compile("a"), compile("mid"), step("a"), step("mid")][..], &group].concat(),
        ),
        ("c", group.to_vec()),
    ];
    for (name, needs) in needs {
        for need in needs {
            assert!(at("end", need) < at("start", step(name)), "{name} {need}: {events:?}");
        }
    }
    let doc = scratch.0.join("one/target/doc");
    assert_doc_crates(&doc, &["a", "b", "c", "leaf", "mid"]);
    let make = fs::read_to_string(doc.join("b/fn.make.html")).unwrap();
    assert!(make.contains(r#"href="../a/struct.A.html""#), "{make}");
    let leaf = fs::read_to_string(doc.join("b/fn.leaf.html")).unwrap();
    assert!(leaf.contains(r#"href="../mid/struct.Leaf.html""#), "{leaf}");
    let groups: Vec<PathBuf> = (scratch.outputs().into_iter())
        .filter(|dir| dir.join("mid/index.html").exists())
        .collect();
    assert_eq!(groups.len(), 1, "{groups:?}");
    assert!(groups[0].join("leaf/index.html").exists());
    assert!(!groups[0].join("help.html").exists() && !groups[0].join("settings.html").exists());
    assert!(!doc.join("c/fn.hidden.html").exists());
    let tree = doc_tree(&doc);
    let (warm, processes) = doc_run(&scratch, "one", &["doc"]);
    assert_eq!((warm.status.code(), processes), (Some(0), 0));
    assert_eq!(doc_tree(&doc), tree);
    let stderr = String::from_utf8_lossy(&warm.stderr);
    assert!(stderr.contains("Generated `target/doc/a/index.html`\n"), "{stderr}");
    // The state holds `b` and `c`, which a rebuild runs too. So `sr doc -p a` announces their steps and their needs, and
    // ends each one as reused.
    let (some, processes) = doc_run(&scratch, "one", &["--format", "json", "doc", "-p", "a"]);
    assert_eq!((some.status.code(), processes), (Some(0), 0));
    assert_eq!(ended(&some.stdout), expected.map(|krate| format!("{krate} reused")));
    let (private, _) = doc_run(&scratch, "one", &["doc", "--document-private-items"]);
    assert_eq!(private.status.code(), Some(0));
    assert!(doc.join("c/fn.hidden.html").exists());
}

/// Contract: a second worktree keeps the key of each
/// local step. Its first `sr doc` runs each local step on the record of the first worktree, with no SR5012. A second
/// `sr doc` there with no edit starts no process. Catches a trace that keys the kind of the doc directory. The first
/// run of a worktree keys each step before the doc directory exists, so it finds no record. Its steps then see the doc
/// directory change, warn SR5012, and keep no key, so the next run starts each step again. Oracle: the rule of the
/// doc directory: a warm `sr doc` starts no process.
#[test]
fn a_second_worktree_keeps_the_key_of_each_step() {
    let scratch = doc_fixture("doc-second", &["one", "two"]);
    for project in ["one", "two"] {
        let (output, _) = doc_run(&scratch, project, &["doc"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        assert!(!stderr.contains("SR5012"), "{stderr}");
    }
    let (warm, processes) = doc_run(&scratch, "two", &["doc"]);
    assert_eq!((warm.status.code(), processes), (Some(0), 0));
}

/// Contract: the group and each local step are results of the store.
/// `sr store verify` takes their records. `sr store gc` keeps each record and directory that the outcome of a live
/// workspace roots, so a warm `sr doc` after the sweep starts no process. The test holds the activity lock of the
/// workspace, as a command that runs there. Catches a record of the group that verify refuses, and a group or a
/// step that GC removes while the outcome needs it. Oracle: the rules above.
#[test]
fn sr_store_verify_and_gc_keep_the_results_of_sr_doc() {
    let scratch = doc_fixture("doc-store", &["one"]);
    let (cold, _) = doc_run(&scratch, "one", &["doc"]);
    assert_eq!(cold.status.code(), Some(0));
    let verify = scratch.sr(&["store", "verify"]);
    assert_eq!(verify.status.code(), Some(0));
    let _live = live(&scratch, &scratch.0.join("one"));
    let swept = scratch.sr(&["store", "gc", "--set", "store-size=0"]);
    assert_eq!(swept.status.code(), Some(0));
    let (warm, processes) = doc_run(&scratch, "one", &["doc"]);
    assert_eq!((warm.status.code(), processes), (Some(0), 0));
}

/// For one crate, rustdoc links its help and settings pages to that crate. A separate merge loses the name.
/// A later workspace build must still give every page and index of a fresh workspace build.
#[test]
fn one_crate_keeps_its_rustdoc_links_before_a_workspace_build() {
    let scratch = doc_fixture("doc-single", &["one", "two"]);
    let args = ["doc", "-p", "c", "--no-deps"];
    let dir = scratch.0.join("one/target/doc");
    assert_eq!(doc_run(&scratch, "one", &args).0.status.code(), Some(0));
    for page in ["help.html", "settings.html"] {
        let html = fs::read_to_string(dir.join(page)).unwrap();
        assert!(html.contains(r#"data-current-crate="c""#), "{page}");
    }
    let (warm, processes) = doc_run(&scratch, "one", &args);
    assert_eq!((warm.status.code(), processes), (Some(0), 0));
    for project in ["one", "two"] {
        assert_eq!(doc_run(&scratch, project, &["doc"]).0.status.code(), Some(0));
    }
    assert_eq!(doc_tree(&dir), doc_tree(&scratch.0.join("two/target/doc")));
}

/// Contract. `--no-deps` documents only the root crates. Its rebuild takes the tree of
/// the group that the state names, so the docs of each dependency stay, and each page keeps its links to them. A warm
/// `sr doc -p c` keys each step again on each path set. It starts no process, and gives each warning of the record of
/// `c` again. Catches a rebuild that removes the docs of each dependency. Catches a step whose key a second worktree
/// moves off the newest path set. Oracle: Cargo keeps the docs of the dependencies with `--no-deps`. The fixture, by
/// hand: `c` warns of a broken link, and `two` gives `a` one more module.
#[test]
fn sr_doc_no_deps_keeps_the_docs_of_the_dependencies() {
    let scratch = doc_fixture("doc-no-deps", &["one", "two"]);
    scratch.write("one/c/src/lib.rs", "/// Nothing, as [`Missing`] says.\npub fn c() {}\n");
    scratch.write("two/a/src/extra.rs", "/// More.\npub struct More;\n");
    let lib = fs::read_to_string(scratch.0.join("two/a/src/lib.rs")).unwrap();
    scratch.write("two/a/src/lib.rs", &format!("{lib}\npub mod extra;\n"));
    let (cold, _) = doc_run(&scratch, "one", &["doc"]);
    assert_eq!(cold.status.code(), Some(0));
    assert_eq!(doc_run(&scratch, "two", &["doc"]).0.status.code(), Some(0));
    // The invocation record of `a` now holds the set of `two` first.
    let (again, processes) = doc_run(&scratch, "one", &["doc", "-p", "c"]);
    let stderr = String::from_utf8_lossy(&again.stderr);
    assert_eq!((again.status.code(), processes), (Some(0), 0), "{stderr}");
    assert!(stderr.contains("unresolved link to `Missing`"), "{stderr}");
    let path = scratch.0.join("one/b/src/lib.rs");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("/// Makes an `A`.", "/// Makes one `A`.")).unwrap();
    let (edited, _) = doc_run(&scratch, "one", &["doc", "--no-deps"]);
    assert_eq!(edited.status.code(), Some(0));
    let doc = scratch.0.join("one/target/doc");
    assert!(doc.join("mid/index.html").exists());
    let leaf = fs::read_to_string(doc.join("b/fn.leaf.html")).unwrap();
    assert!(leaf.contains(r#"href="../mid/struct.Leaf.html""#), "{leaf}");
}

/// The first edit of the only final crate updates its pages and indexes without documenting its dependencies again.
/// A fresh build in another worktree supplies the exact bytes after removal of a public item.
#[test]
fn the_first_edit_of_the_final_doc_crate_keeps_its_dependencies() {
    let scratch = doc_fixture("doc-final-edit", &["one", "two"]);
    doc_edit(&scratch, "subrosa.toml", "[\"a\", \"b\", \"c\"]", "[\"a\", \"b\"]");
    assert_eq!(doc_started(&scratch, "one", &[]), ["a", "b", "leaf", "mid"]);
    doc_edit(&scratch, "b/src/lib.rs", "pub fn leaf()", "fn leaf()");
    assert_eq!(doc_started(&scratch, "one", &[]), ["b"]);
    // The source page changes. The index fragment still describes the same public items and source files.
    for project in ["one", "two"] {
        let path = format!("{project}/b/src/lib.rs");
        let text = fs::read_to_string(scratch.0.join(&path)).unwrap();
        scratch.write(&path, &format!("{text}\n// A source-only edit.\n"));
    }
    let (edited, processes) = doc_run(&scratch, "one", &["doc"]);
    assert_eq!((edited.status.code(), processes), (Some(0), 1));
    assert_eq!(doc_started(&scratch, "two", &[]), ["a", "b"]);
    assert_eq!(
        doc_tree(&scratch.0.join("one/target/doc")),
        doc_tree(&scratch.0.join("two/target/doc"))
    );
}

/// Contract: an edit that keeps the index record of its crate starts one process, also as the first edit after a
/// cold `sr doc`. Rustdoc writes into each record the crates that `crates.js` of the doc directory names when it
/// runs. That list grows between the cold run and the first edit, and the merged indexes stay equal. Catches the
/// comparison of the whole record, which merged and published each index again at the first edit: 4.5 s more on
/// Windows for ripgrep (2026-12-08). Oracle: by hand, one rustdoc for the one crate whose source changed, and the
/// tree of a fresh build in another worktree.
#[test]
fn the_first_edit_that_keeps_its_index_record_merges_no_index() {
    let scratch = doc_fixture("doc-first-edit", &["one", "two"]);
    assert_eq!(doc_started(&scratch, "one", &[]), ["a", "b", "c", "leaf", "mid"]);
    for project in ["one", "two"] {
        let path = format!("{project}/b/src/lib.rs");
        let text = fs::read_to_string(scratch.0.join(&path)).unwrap();
        scratch.write(&path, &format!("{text}\n// A source-only edit.\n"));
    }
    let (edited, processes) = doc_run(&scratch, "one", &["doc"]);
    assert_eq!((edited.status.code(), processes), (Some(0), 1));
    assert_eq!(doc_started(&scratch, "two", &[]), ["a", "b", "c"]);
    assert_eq!(
        doc_tree(&scratch.0.join("one/target/doc")),
        doc_tree(&scratch.0.join("two/target/doc"))
    );
}

/// Editing a crate named `src` must retain the source pages of the other crates.
/// Rustdoc places those pages inside the page directory of this crate.
#[test]
fn editing_a_crate_named_src_preserves_dependency_source_pages() {
    let scratch = doc_fixture("doc-src-name", &["one"]);
    scratch.write("one/c/subrosa.toml", "[package]\nname = \"src\"\n");
    let (cold, _) = doc_run(&scratch, "one", &["doc"]);
    assert_eq!(cold.status.code(), Some(0), "{}", String::from_utf8_lossy(&cold.stderr));
    let source = scratch.0.join("one/target/doc/src/b/lib.rs.html");
    let expected = fs::read(&source).unwrap();
    scratch.write("one/c/src/lib.rs", "/// Changed.\npub struct Changed;\n");
    let (edited, _) = doc_run(&scratch, "one", &["doc"]);
    assert_eq!(
        edited.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&edited.stderr)
    );
    assert_eq!(fs::read(source).unwrap(), expected);
}

/// A successful documentation edit keeps unchanged pages and produces the exact public tree of a fresh build.
/// Removing an item, implementation, or crate must remove its old links, source pages, and search results.
/// An edit to a dependency also updates the pages of its documented consumers outside the request.
#[test]
fn sr_doc_gives_the_fresh_tree_after_each_edit() {
    let scratch = doc_fixture("doc-fresh", &["one", "two"]);
    let doc = |project: &str, args: &[&str]| doc_started(&scratch, project, args);
    let edit = |file: &str, from: &str, to: &str| doc_edit(&scratch, file, from, to);
    let members = |members: &str| {
        let root = format!(
            "[workspace]\nmembers = [{members}]\n\n[toolchain]\nchannel = \"{}\"\n",
            pinned::channel()
        );
        for project in ["one", "two"] {
            fs::write(scratch.0.join(project).join("subrosa.toml"), &root).unwrap();
        }
    };
    let (one, two) = (scratch.0.join("one/target/doc"), scratch.0.join("two/target/doc"));
    // The second worktree gives the fresh tree after a rebuild with no state.
    let fresh = |members: &[&str]| {
        if two.exists() {
            fs::remove_dir_all(&two).unwrap();
        }
        assert_eq!(doc("two", &[]), members);
        assert_eq!(doc_tree(&one), doc_tree(&two));
    };
    let identity = |path: &Path| file_identity(&fs::metadata(path).unwrap());
    assert_eq!(doc("one", &[]), ["a", "b", "c", "leaf", "mid"]);
    edit("a/src/lib.rs", "/// A thing.\n", "/// One thing.\n");
    assert_eq!(doc("one", &[]), ["a", "b"]);
    fresh(&["a", "b", "c"]);
    let page = identity(&one.join("mid/index.html"));
    let help = fs::File::open(one.join("help.html")).unwrap();
    edit(
        "a/src/lib.rs",
        "/// A thing that an edit removes.\npub struct Gone;\n\n",
        "",
    );
    edit("a/src/lib.rs", "\nimpl mid::Named for Gone {}\n", "");
    assert_eq!(doc("one", &[]), ["a", "b"]);
    assert_eq!(identity(&one.join("mid/index.html")), page);
    assert_eq!(
        identity(&one.join("help.html")),
        file_identity(&help.metadata().unwrap())
    );
    let tree = doc_tree(&one);
    let named: Vec<&str> = (tree.iter())
        .filter(|(_, bytes)| bytes.windows(4).any(|window| window == b"Gone"))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(named, Vec::<&str>::new());
    let implementors = fs::read_to_string(one.join("trait.impl/mid/trait.Named.js")).unwrap();
    assert!(implementors.contains("struct.A.html"), "{implementors}");
    fresh(&["a", "b", "c"]);
    for project in ["one", "two"] {
        scratch.write(&format!("{project}/d/subrosa.toml"), "[package]\nname = \"d\"\n");
        scratch.write(&format!("{project}/d/src/lib.rs"), "/// A new member.\npub fn d() {}\n");
    }
    members("\"a\", \"b\", \"c\", \"d\"");
    assert_eq!(doc("one", &[]), ["d"]);
    fresh(&["a", "b", "c", "d"]);
    edit("a/src/lib.rs", "/// One thing.\n", "/// The one thing.\n");
    assert_eq!(doc("one", &["-p", "a"]), ["a", "b"]);
    fresh(&["a", "b", "c", "d"]);
    edit("d/src/lib.rs", "/// A new member.", "/// An edited member.");
    assert_eq!(doc("one", &[]), ["d"]);
    doc("two", &[]);
    members("\"a\", \"c\", \"d\"");
    assert_eq!(doc("one", &[]), Vec::<String>::new());
    assert!(!one.join("b").exists() && !one.join("src/b").exists());
    assert_eq!(doc("two", &[]), Vec::<String>::new());
    assert_eq!(doc_tree(&one), doc_tree(&two));
    edit("c/src/lib.rs", "/// Nothing.\n", "/// Nothing at all.\n");
    assert_eq!(doc("one", &[]), ["c"]);
    fresh(&["a", "c", "d"]);
}

/// A request with `--no-deps` keeps the dependency pages and index fragments from its previous group.
/// The second worktree loses its fragments and rebuilds that group. Both public trees must match.
#[test]
fn a_no_deps_restore_keeps_the_pages_of_each_crate_of_the_group() {
    let scratch = doc_fixture("doc-no-deps-restore", &["one", "two"]);
    for project in ["one", "two"] {
        scratch.write(
            &format!("{project}/b/subrosa.toml"),
            "[package]\nname = \"b\"\n\n[deps]\na = true\n",
        );
        scratch.write(
            &format!("{project}/b/src/lib.rs"),
            "/// Makes an `A`.\npub fn make() -> a::A {\n    a::A\n}\n",
        );
        scratch.write(
            &format!("{project}/c/subrosa.toml"),
            "[package]\nname = \"c\"\n\n[deps]\nleaf = \"1\"\n",
        );
        scratch.write(
            &format!("{project}/c/src/lib.rs"),
            "/// Whether the build script of `leaf` ran.\npub const BUILT: bool = leaf::BUILT;\n",
        );
    }
    let doc = |project: &str, args: &[&str]| doc_started(&scratch, project, args);
    assert_eq!(doc("one", &[]), ["a", "b", "c", "leaf", "mid"]);
    doc_edit(&scratch, "a/src/lib.rs", "/// A thing.\n", "/// One thing.\n");
    assert_eq!(doc("one", &[]), ["a", "b"]);
    assert_eq!(doc("two", &[]), ["a", "b", "c"]);
    doc_edit(&scratch, "a/subrosa.toml", "\n[deps]\nmid = \"1\"\n", "\n");
    doc_edit(
        &scratch,
        "a/src/lib.rs",
        "\nimpl mid::Named for A {}\n\nimpl mid::Named for Gone {}\n",
        "",
    );
    assert_eq!(doc("one", &["--no-deps"]), ["a", "b"]);
    let (one, two) = (scratch.0.join("one/target/doc"), scratch.0.join("two/target/doc"));
    fs::remove_file(two.join(".subrosa/parts/mid.json")).unwrap();
    assert_eq!(doc("two", &["--no-deps"]), ["a", "b", "c"]);
    assert!(one.join("mid/index.html").exists());
    assert_eq!(doc_tree(&one), doc_tree(&two));
}

/// Contract: with no feature on the command line, `sr doc` builds each page with the features that the
/// `[package.metadata.docs.rs]` of its package selects, and with the default features when it selects none. A feature on
/// the command line replaces them. Of an exclusive group, `all-features` takes the first feature.
/// Catches a local page without the items of the public page, and a table for another purpose that changes the features.
/// Oracle: the keys of docs.rs (<https://docs.rs/about/metadata>), applied by hand. Each feature gives one function.
#[test]
fn a_page_has_the_features_of_the_page_on_docs_rs() {
    let scratch = Scratch::new("doc-features");
    scratch.root(&["util"], "");
    let function = |name: &str| format!("#[cfg(feature = \"{name}\")]\npub fn {name}() {{}}\n");
    let names = ["base", "one", "two"];
    scratch.write("util/src/lib.rs", &names.map(function).concat());
    let pages = |table: &str, args: &[&str]| {
        let features = "[features]\ndefault = [\"base\"]\nbase = []\none = []\ntwo = []\n";
        scratch.write(
            "util/subrosa.toml",
            &format!("[package]\nname = \"util\"\n\n{features}\n{table}"),
        );
        let output = scratch.sr(&[&["doc"], args].concat());
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let page = |name: &&str| scratch.0.join(format!("target/doc/util/fn.{name}.html")).exists();
        names.into_iter().filter(page).collect::<Vec<_>>().join(" ")
    };
    let table = |keys: &str| format!("[package.metadata.docs.rs]\n{keys}\n");
    let args = "rustdoc-args = [\"--cfg\", \"docsrs\"]";
    for (keys, expected) in [
        (table(args), "base"),
        (table("features = [\"one\"]"), "base one"),
        (table("no-default-features = true\nfeatures = [\"two\"]"), "two"),
        (table(&format!("all-features = true\n{args}")), "base one two"),
        (
            table("all-features = true") + "\n[feature-groups]\nback = [\"two\", \"one\"]\n",
            "base two",
        ),
    ] {
        assert_eq!(pages(&keys, &[]), expected, "{keys}");
    }
    assert_eq!(pages(&table("all-features = true"), &["--features", "default"]), "base");
}

/// A denied rustdoc lint fails a fresh build, a warm hit and a restore after deletion of the site.
/// A restore used to report the cached warning and the new warning for the same broken link.
#[test]
fn a_denied_lint_of_rustdoc_fails_sr_doc_also_warm() {
    let scratch = doc_fixture("doc-lint", &["one"]);
    let pin = pinned::channel();
    scratch.write(
        "one/subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n\n[toolchain]\nchannel = \"{pin}\"\n\n\
             [lints.rustdoc]\nbroken_intra_doc_links = \"deny\"\n"
        ),
    );
    scratch.write("one/c/src/lib.rs", "/// Nothing, as [`Missing`] says.\npub fn c() {}\n");
    for warm in [false, true] {
        let (failed, processes) = doc_run(&scratch, "one", &["doc"]);
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert_eq!(failed.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("SR5003"), "{stderr}");
        assert_eq!(processes == 0, warm, "{stderr}");
        assert_eq!(stderr.matches("unresolved link to `Missing`").count(), 1, "{stderr}");
    }
    fs::remove_dir_all(scratch.0.join("one/target/doc")).unwrap();
    let (restored, _) = doc_run(&scratch, "one", &["--format", "json", "doc"]);
    let stdout = String::from_utf8(restored.stdout).unwrap();
    assert_eq!(restored.status.code(), Some(1), "{stdout}");
    let mut reports = records(&stdout, "diagnostic")
        .into_iter()
        .map(Json::parse)
        .filter(|row| row.get("reason").text() == "compiler-message");
    let warning = reports.next().unwrap();
    assert_eq!(
        warning.get("message").get("message").text(),
        "unresolved link to `Missing`"
    );
    assert_eq!(warning.get("reused"), &Json::Bool(false));
    assert_eq!(reports.next(), None);
}

/// Contract: a step that rustdoc fails fails `sr doc` with
/// SR5003. Each other local step still runs, and with `--fail-fast` no other step starts, as for a failed compile.
/// Catches a failure that stops each later step, and a `--fail-fast` that starts the next step. Oracle: the fixture:
/// `b` and `c` each deny a broken link in their crate. With one job, `b` runs first, in plan order.
#[test]
fn a_failed_step_fails_sr_doc_and_fail_fast_starts_no_other_step() {
    let scratch = doc_fixture("doc-fail", &["one"]);
    for krate in ["b", "c"] {
        let path = scratch.0.join(format!("one/{krate}/src/lib.rs"));
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            format!("//! See [`Missing`].\n#![deny(rustdoc::broken_intra_doc_links)]\n\n{text}"),
        )
        .unwrap();
    }
    let failed = |args: &[&str]| {
        let (output, _) = doc_run(&scratch, "one", args);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("SR5003"), "{stderr}");
        stderr.matches("unresolved link to `Missing`").count()
    };
    assert_eq!(failed(&["doc", "--set", "jobs=1"]), 2);
    assert_eq!(failed(&["doc", "--set", "jobs=1", "--fail-fast"]), 1);
}

/// Contract: the seal of the group of the shared steps waits for the decision, and a decision that fails does not
/// skip the seal. Here the compile of the member `a` fails, so the decision fails, and `sr doc` fails. After a fix of
/// `a`, `sr doc` takes the group from the store, so the steps of `leaf` and `mid` end as reused. Catches a seal that
/// waits for a decision that never decides, which loses the docs of each dependency. Oracle: the rule of the group, by
/// hand: the group records its runs once each shared step ended.
#[test]
fn a_failed_decision_keeps_the_group_of_the_dependencies() {
    let scratch = doc_fixture("doc-failed-decision", &["one"]);
    let source = scratch.0.join("one/a/src/lib.rs");
    let text = fs::read_to_string(&source).unwrap();
    fs::write(&source, format!("{text}\npub fn broken() -> u8 {{\n    \"x\"\n}}\n")).unwrap();
    let (failed, _) = doc_run(&scratch, "one", &["doc"]);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert_eq!(failed.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("E0308"), "{stderr}");
    fs::write(&source, text).unwrap();
    let (fixed, _) = doc_run(&scratch, "one", &["--format", "json", "doc"]);
    assert_eq!(fixed.status.code(), Some(0));
    let (crates, ends) = ends(&String::from_utf8_lossy(&fixed.stdout));
    let steps = crates.len() - 5;
    let ended: Vec<String> = (crates[steps..].iter().zip(&ends[steps..]))
        .map(|(krate, ends)| format!("{krate} {}", ends.join(" ")))
        .collect();
    assert_eq!(ended, ["leaf reused", "mid reused", "a ran", "b ran", "c ran"]);
}

/// Contract: after a success, `sr doc --open` gives the page of its first root crate to the program of `BROWSER`, as
/// its one argument. That program takes the terminal of `sr`, and `sr` waits for it. It starts outside the job of `sr`,
/// so a process that it starts outlives `sr`. A `BROWSER` that does not start gives the warning SR5004, and a request
/// that documents no root crate gives SR4028. In both, the exit code stays 0. Here the browser is a program of the
/// pinned rustc, so the test runs on each host. Catches a wrong page, a page of a package that `-p` does not name, a
/// relative path, a second argument, a browser with no terminal, a `sr` that ends before its browser, a browser whose
/// process dies with `sr` (Windows), a lossy `BROWSER` (Linux), and a run that fails when no browser opens. The
/// platform opener has no test, because it opens a real browser. Oracle: `cargo doc --open` of Cargo 0.100.0, by hand:
/// it sorts its root units by package (`unit_generator.rs`). So the binary of `app` comes first, and `-p util` opens
/// `util`, not the member `base` that `util` links.
#[test]
fn sr_doc_open_gives_the_page_to_the_browser() {
    let scratch = Scratch::new("doc-open");
    let root = format!(
        "[workspace]\nmembers = [\"util\", \"app\", \"base\", \"hidden\"]\n\n[toolchain]\nchannel = \"{}\"\n",
        pinned::channel()
    );
    scratch.write("subrosa.toml", &root);
    scratch.write(
        "util/subrosa.toml",
        "[package]\nname = \"util\"\n\n[deps]\nbase = true\n",
    );
    scratch.write("util/src/lib.rs", "pub use base::greet;\n");
    scratch.write("base/subrosa.toml", "[package]\nname = \"base\"\n");
    scratch.write("base/src/lib.rs", "pub fn greet() -> &'static str {\n    \"hi\"\n}\n");
    scratch.write(
        "hidden/subrosa.toml",
        "[package]\nname = \"hidden\"\n\n[crates.hidden]\ndoc = false\n",
    );
    scratch.write("hidden/src/lib.rs", "");
    let (source, browser) = (scratch.0.with_extension("rs"), scratch.0.with_extension("browser"));
    fs::write(
        &source,
        r#"use std::{env, fs, io::Read, process::{Command, Stdio}, thread, time::{Duration, Instant}};
fn main() {
    let exe = env::current_exe().unwrap();
    if env::var_os("OUTLIVE").is_some() {
        let start = Instant::now();
        while !exe.with_extension("ended").exists() {
            if start.elapsed() > Duration::from_secs(300) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        fs::write(exe.with_extension("outlived"), "").unwrap();
        return;
    }
    let args: Vec<String> = env::args_os().skip(1).map(|arg| arg.into_string().unwrap()).collect();
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let null = || Stdio::null();
    Command::new(&exe).env("OUTLIVE", "1").stdin(null()).stdout(null()).stderr(null()).spawn().unwrap();
    fs::write(exe.with_extension("tmp"), format!("{input}\n{}", args.join("\n"))).unwrap();
    fs::rename(exe.with_extension("tmp"), exe.with_extension("page")).unwrap();
}
"#,
    )
    .unwrap();
    let rustc = Path::new(pinned::sysroot()).join(format!("bin/rustc{}", std::env::consts::EXE_SUFFIX));
    let built = Command::new(rustc)
        .arg(&source)
        .arg("-o")
        .arg(&browser)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // The exit code and the stderr of `sr <args>` with the browser `program`, which takes `terminal` as its input. The
    // files of `sr` take its output, because the process of the browser can hold a pipe of `sr` open.
    let run = |program: &Path, args: &[&str]| {
        let (out, err) = (program.with_extension("out"), program.with_extension("err"));
        let mut sr = scratch.command(args);
        sr.env("BROWSER", program).stdin(Stdio::piped());
        sr.stdout(fs::File::create(&out).unwrap())
            .stderr(fs::File::create(&err).unwrap());
        let mut sr = reaped::Reaped(Some(sr.spawn().unwrap()));
        let mut stdin = sr.0.as_mut().unwrap().stdin.take().unwrap();
        std::io::Write::write_all(&mut stdin, b"terminal").unwrap();
        drop(stdin);
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(status) = sr.0.as_mut().unwrap().try_wait().unwrap() {
                break status;
            }
            assert!(start.elapsed().as_secs() < 300, "`sr doc --open` does not end");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        sr.0 = None;
        (status.code(), fs::read_to_string(err).unwrap().replace("\r\n", "\n"))
    };
    // The page that `program` takes from `sr <args>`. `sr` waited for it, so its record is there when `sr` ends.
    let opened = |program: &Path, args: &[&str]| {
        let page = program.with_extension("page");
        drop(fs::remove_file(&page));
        let (code, stderr) = run(program, args);
        assert_eq!(code, Some(0), "{stderr}");
        let record = fs::read_to_string(&page).unwrap_or_else(|error| panic!("{error}: {stderr}"));
        let (input, given) = record.split_once('\n').unwrap();
        assert_eq!(input, "terminal");
        let given = PathBuf::from(given);
        assert!(given.is_absolute(), "{given:?}");
        fs::canonicalize(given).unwrap()
    };
    let page = |krate: &str| fs::canonicalize(scratch.0.join(format!("target/doc/{krate}/index.html"))).unwrap();
    // The cold run starts processes, so on Windows `sr` holds its job when it starts the browser.
    assert_eq!(opened(&browser, &["doc", "--open"]), page("app"));
    fs::write(browser.with_extension("ended"), "").unwrap();
    let start = std::time::Instant::now();
    while !browser.with_extension("outlived").exists() {
        assert!(
            start.elapsed().as_secs() < 300,
            "the process of the browser died with `sr`"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // The order of `-p` changes no page, as in Cargo, and a member that a named package links gives no page.
    assert_eq!(
        opened(&browser, &["doc", "--open", "-p", "util", "-p", "app"]),
        page("app")
    );
    assert_eq!(opened(&browser, &["doc", "--open", "-p", "util"]), page("util"));
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut name = scratch.0.file_name().unwrap().to_owned();
        name.push(std::ffi::OsStr::from_bytes(b"-\xff.browser"));
        let lossy = scratch.0.with_file_name(name);
        fs::copy(&browser, &lossy).unwrap();
        fs::write(lossy.with_extension("ended"), "").unwrap();
        assert_eq!(opened(&lossy, &["doc", "--open", "-p", "util"]), page("util"));
    }
    let missing = scratch.0.with_extension("missing");
    let (code, stderr) = run(&missing, &["doc", "--open"]);
    assert_eq!(code, Some(0), "{stderr}");
    let warning = format!(
        "warning[SR5004]: cannot start `{}` to open the docs: ",
        missing.display()
    );
    assert!(stderr.contains(&warning), "{stderr}");
    let (code, stderr) = run(&browser, &["doc", "--open", "-p", "hidden"]);
    assert_eq!(code, Some(0), "{stderr}");
    let warning = "warning[SR4028]: no page to open: the request documents no root crate\n";
    assert!(stderr.contains(warning), "{stderr}");
}

/// The crate root of `c` of [`gate_fixture`]: its rustdoc marks `started`, then waits for `go`.
const GATED: &str = "m::mark!(\"started\");\nm::wait!(\"go\");\n";

/// A workspace for `sr doc` with members `a`, `b`, `c`, and the proc macro `m` ([`GATES`]). `b` uses `a`. Nothing links
/// `c`, so only its step expands the macros.
fn gate_fixture(name: &str) -> Scratch {
    let b = "/// Makes an `A`.\npub fn make() -> a::A {\n    a::A\n}\n";
    gated(
        name,
        &[
            ("a", "", "/// A thing.\npub struct A;\n"),
            ("b", "a = true\n", b),
            ("c", "m = true\n", GATED),
        ],
    )
}

/// Starts `sr <args>` in `scratch` with its standard error in `log`.
pub(super) fn doc_child(scratch: &Scratch, args: &[&str], log: &Path) -> std::process::Child {
    let mut command = scratch.command(args);
    command.stderr(fs::File::create(log).unwrap());
    command.spawn().unwrap()
}

/// Contract. A step whose input changes while rustdoc runs
/// keeps no key in the doc state. So the next `sr doc` runs it again on the new bytes. Here the user saves the crate
/// root of `c` while rustdoc documents `c`. SR5012 names the rustdoc of `c`. Catches pages of the old bytes that the
/// next run takes as current. Oracle: the fixture, by hand: the second run documents `Late`.
#[test]
fn a_step_whose_input_changes_while_it_runs_runs_again() {
    let scratch = gate_fixture("doc-drift");
    let log = scratch.0.with_extension("drift.log");
    let mut child = doc_child(&scratch, &["doc"], &log);
    await_mark(&scratch, "started", &mut child, &log);
    scratch.write("c/src/lib.rs", &format!("{GATED}\n/// Late.\npub struct Late;\n"));
    scratch.write("store/gate/go", "");
    child.wait().unwrap();
    let stderr = fs::read_to_string(&log).unwrap();
    assert!(stderr.contains("changed while rustdoc of `c` ran"), "{stderr}");
    assert!(!scratch.0.join("target/doc/c/struct.Late.html").exists());
    let second = scratch.sr(&["doc"]);
    assert_eq!(second.status.code(), Some(0));
    assert!(scratch.0.join("target/doc/c/struct.Late.html").exists());
}

/// Contract. In a rebuild, a step whose key has a record runs again into the doc directory and makes no output
/// directory. An interrupt of `sr doc` while rustdoc runs leaves no record of that step, so the next `sr doc` runs it
/// again. Here an edit of `c` rebuilds the doc directory, and the rustdoc of `c` waits at its gate. The test counts the
/// directories of the store after the end of each other step. The directory of `c` can stay for GC after the interrupt,
/// when the cleanup of its process takes more than one second, so the test does not count after the interrupt. Catches
/// a directory for each step that kept its record, and an interrupted step that the next run takes as done. Oracle: the
/// store before the run, and the fixture by hand: only the step of `c` has no record.
#[cfg(unix)]
#[test]
fn own_machine_an_interrupted_rebuild_makes_a_directory_only_for_a_step_with_no_record() {
    let scratch = gate_fixture("doc-interrupt");
    scratch.write("store/gate/go", "");
    assert_eq!(scratch.sr(&["doc"]).status.code(), Some(0));
    let kept = scratch.outputs();
    // A mark of its own: the mark of the first run can still be there.
    let more = "m::mark!(\"again\");\nm::wait!(\"go\");\n\n/// More.\npub fn more() {}\n";
    scratch.write("c/src/lib.rs", more);
    fs::remove_file(scratch.0.join("store/gate/go")).unwrap();
    let (out, log) = doc_files(&scratch, "interrupt");
    let mut command = scratch.command(&["--format", "json", "doc"]);
    command.stdout(fs::File::create(&out).unwrap());
    let mut child = command.stderr(fs::File::create(&log).unwrap()).spawn().unwrap();
    // The crate of each step that ended so far. The four steps are the last nodes of the log.
    let ended = || {
        // The record that the run writes now has no line feed yet.
        let mut text = fs::read(&out).unwrap_or_default();
        text.truncate(text.iter().rposition(|&byte| byte == b'\n').map_or(0, |end| end + 1));
        let (crates, events) = doc_events(&text);
        let first = crates.len().saturating_sub(4);
        let mut ended: Vec<String> = (events.into_iter())
            .filter(|(event, node)| event == "end" && *node >= first)
            .map(|(_, node)| crates[node].clone())
            .collect();
        ended.sort_unstable();
        ended
    };
    await_until(|| ended() == ["a", "b", "m"], &mut child, &log);
    await_mark(&scratch, "again", &mut child, &log);
    let new: Vec<PathBuf> = (scratch.outputs().into_iter())
        .filter(|dir| !kept.contains(dir))
        .collect();
    assert_eq!(new.len(), 1, "{new:#?}");
    super::signal(child.id(), "INT");
    let status = exit_of(child, "`sr doc` after SIGINT");
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    assert_eq!(signal, Some(libc::SIGINT), "{}", fs::read_to_string(&log).unwrap());
    scratch.write("store/gate/go", "");
    assert_eq!(scratch.sr(&["doc"]).status.code(), Some(0));
    assert!(scratch.0.join("target/doc/c/fn.more.html").exists());
}

/// Contract: two `sr doc` in one worktree take turns. The second one waits for the
/// claim of the doc directory before it builds, and says so (SR5065). Then it reads the state that the first one wrote,
/// and builds the needs of each crate of it. Catches a second run that builds for the state before the claim, and whose
/// step of `b` then has no metadata of `a`. Oracle: the fixture, by hand: `-p a` builds no compile of `a`, which only `b`
/// needs.
#[test]
fn two_sr_doc_in_one_worktree_take_turns() {
    let scratch = gate_fixture("doc-turns");
    let (one, two) = (scratch.0.with_extension("one.log"), scratch.0.with_extension("two.log"));
    let mut first = doc_child(&scratch, &["doc"], &one);
    await_mark(&scratch, "started", &mut first, &one);
    let mut second = doc_child(&scratch, &["doc", "-p", "a", "--document-private-items"], &two);
    await_until(
        || fs::read_to_string(&two).unwrap_or_default().contains("SR5065"),
        &mut second,
        &two,
    );
    scratch.write("store/gate/go", "");
    assert_eq!(
        first.wait().unwrap().code(),
        Some(0),
        "{}",
        fs::read_to_string(&one).unwrap()
    );
    assert_eq!(
        second.wait().unwrap().code(),
        Some(0),
        "{}",
        fs::read_to_string(&two).unwrap()
    );
}

/// The source of the proc macro of the gates of the tests of `sr doc`. The files of a test are in `gate/` of the store,
/// and `mark!("name")` writes the file `name` in the temporary directory, which each compile and each step of one `sr`
/// shares. No trace holds either directory. `wait!("name")` waits until one of them holds the file `name`, and panics
/// after 300 s, so a run that never comes fails the test and ends. `fail!("name")` panics when one of them holds the
/// file, so a step fails with no change of its key.
const GATES: &str = "//! The gates of the tests of `sr doc`.\n\nuse proc_macro::TokenStream;\n\n\
     /// The files that the string literal `input` names: the mark, and the gate of the test.\n\
     fn files(input: TokenStream) -> [std::path::PathBuf; 2] {\n    \
     let mut dir = std::path::PathBuf::from(std::env::var(\"CARGO_MANIFEST_DIR\").unwrap());\n    \
     while !dir.join(\"store\").is_dir() {\n        assert!(dir.pop());\n    }\n    \
     let store = std::fs::canonicalize(dir.join(\"store\")).unwrap();\n    \
     [std::env::temp_dir(), store.join(\"gate\")].map(|dir| dir.join(input.to_string().trim_matches('\"')))\n}\n\n\
     /// Writes the mark `input`.\n#[proc_macro]\npub fn mark(input: TokenStream) -> TokenStream {\n    \
     std::fs::write(&files(input)[0], \"\").unwrap();\n    TokenStream::new()\n}\n\n\
     /// Waits until a file of `input` is there, for at most 300 s.\n#[proc_macro]\n\
     pub fn wait(input: TokenStream) -> TokenStream {\n    \
     let (files, start) = (files(input), std::time::Instant::now());\n    \
     while !files.iter().any(|file| file.exists()) {\n        \
     assert!(start.elapsed().as_secs() < 300, \"no {files:?}\");\n        \
     std::thread::sleep(std::time::Duration::from_millis(10));\n    }\n    TokenStream::new()\n}\n\n\
     /// Panics when a file of `input` is there.\n#[proc_macro]\npub fn fail(input: TokenStream) -> TokenStream {\n    \
     assert!(!files(input).iter().any(|file| file.exists()), \"the gate fails the crate\");\n    \
     TokenStream::new()\n}\n";

/// Whether a compile or a step of a running `sr` wrote the mark `name` ([`GATES`]).
fn marked(scratch: &Scratch, name: &str) -> bool {
    (fs::read_dir(scratch.0.join("store/tmp"))
        .into_iter()
        .flatten()
        .flatten())
    .any(|operation| operation.path().join("tmp").join(name).exists())
}

/// Waits for the mark `name` while `child` runs ([`await_until`]).
pub(super) fn await_mark(scratch: &Scratch, name: &str, child: &mut std::process::Child, log: &Path) {
    await_until(|| marked(scratch, name), child, log);
}

/// A workspace of the members `members`, each with its dependencies and its crate root, beside the member `m`, the proc
/// macro of the gates ([`GATES`]).
pub(super) fn gated(name: &str, members: &[(&str, &str, &str)]) -> Scratch {
    let scratch = Scratch::new(name);
    let names: Vec<String> = (members.iter().map(|(member, ..)| format!("\"{member}\""))).collect();
    scratch.write(
        "subrosa.toml",
        &format!(
            "[workspace]\nmembers = [{}, \"m\"]\n\n[toolchain]\nchannel = \"{}\"\n",
            names.join(", "),
            pinned::channel()
        ),
    );
    for (member, deps, root) in members {
        scratch.write(
            &format!("{member}/subrosa.toml"),
            &format!("[package]\nname = \"{member}\"\n\n[deps]\n{deps}"),
        );
        let kind = if root.contains("fn main()") { "main" } else { "lib" };
        scratch.write(&format!("{member}/src/{kind}.rs"), root);
    }
    scratch.write(
        "m/subrosa.toml",
        "[package]\nname = \"m\"\n\n[crates.m]\nkind = \"proc-macro\"\n",
    );
    scratch.write("m/src/lib.rs", GATES);
    scratch
}

/// The crate of each node that the event log of the JSON records `stdout` names, then each event in order: its kind and
/// its node.
pub(super) fn doc_events(stdout: &[u8]) -> (Vec<String>, Vec<(String, usize)>) {
    let records: Vec<Json> = (String::from_utf8_lossy(stdout).lines()).map(Json::parse).collect();
    let actions = records.iter().find(|record| record.get("type").text() == "actions");
    let crates = actions.map_or_else(Vec::new, |actions| {
        (actions.get("crates").texts().into_iter()).map(str::to_owned).collect()
    });
    let events = (records.iter())
        .filter(|record| record.get("type").text() == "event")
        .filter_map(|record| {
            let Json::Number(node) = record.get("action") else {
                return None;
            };
            Some((record.get("event").text().to_owned(), usize::try_from(*node).ok()?))
        })
        .collect();
    (crates, events)
}

/// Contract: the steps of `sr doc` are nodes of the scheduler, so steps that wait for no
/// other step run at once. Here the step of `x` writes its mark and waits for the mark of `y`, and the step of `y` does
/// the reverse. Catches steps that run one at a time: the first one then waits for a step that never starts. Oracle:
/// the fixture, by hand: the steps meet only when both run.
/// The two steps need two CPU slots at one time. Its own machine keeps both slots available.
#[test]
fn own_machine_the_steps_of_sr_doc_run_at_once() {
    let scratch = gated(
        "doc-at-once",
        &[
            (
                "x",
                "m = true\n",
                "m::mark!(\"x\");\nm::wait!(\"y\");\n\n/// X.\npub struct X;\n",
            ),
            (
                "y",
                "m = true\n",
                "m::mark!(\"y\");\nm::wait!(\"x\");\n\n/// Y.\npub struct Y;\n",
            ),
        ],
    );
    assert_eq!(scratch.sr(&["doc", "--set", "jobs=2"]).status.code(), Some(0));
    assert!(scratch.0.join("target/doc/x/struct.X.html").exists());
    assert!(scratch.0.join("target/doc/y/struct.Y.html").exists());
}

/// Contract: under a parallel run, a step waits for the step of each name that its closure holds. So its links do not
/// depend on timing. The step of `a` waits for the gate `go`, which the test opens once the step of `c`, which waits
/// for no step, started. The step of `b`, which links `a`, starts only after the step of `a` ends, and its page links
/// to `a`. Catches a step that runs before the step of a name of its closure: it starts before the step of `c`, and its
/// page has no link to `a`. Oracle: the fixture, by hand, and the href that rustdoc 1.99.1 writes for it.
/// The step of `a` holds one CPU slot at its gate, and the step of `c` needs another. Its own machine keeps both
/// slots available.
#[test]
fn own_machine_name_order_holds_while_steps_run_at_once() {
    let scratch = gated(
        "doc-name-order",
        &[
            (
                "a",
                "m = true\n",
                "#[cfg(doc)]\nm::wait!(\"go\");\n\n/// A thing.\npub struct A;\n",
            ),
            (
                "b",
                "a = true\n",
                "/// Makes an `A`.\npub fn make() -> a::A {\n    a::A\n}\n",
            ),
            ("c", "m = true\n", "m::mark!(\"c\");\n\n/// Nothing.\npub fn c() {}\n"),
        ],
    );
    let (crates, events) = gated_events(&scratch, "order", &[]);
    let (a, b) = (doc_step(&crates, "a"), doc_step(&crates, "b"));
    assert!(
        doc_event(&events, "end", a) < doc_event(&events, "start", b),
        "{events:?}"
    );
    let make = fs::read_to_string(scratch.0.join("target/doc/b/fn.make.html")).unwrap();
    assert!(make.contains(r#"href="../a/struct.A.html""#), "{make}");
}

/// Selects the supported compiler that writes shared indexes directly. Its fixture crates use Rust 2021.
fn legacy_indexes(scratch: &Scratch, members: &[&str]) -> String {
    let (release, sysroot) = super::old_rustc();
    let root = fs::read_to_string(scratch.0.join("subrosa.toml")).unwrap();
    scratch.write("subrosa.toml", &root.replace(pinned::channel(), release));
    for name in members {
        let file = format!("{name}/subrosa.toml");
        let manifest = fs::read_to_string(scratch.0.join(&file)).unwrap();
        scratch.write(&file, &manifest.replace("[package]", "[package]\nedition = \"2021\""));
    }
    format!("toolchains.{release}={sysroot}")
}

/// The documentation events after crate `c` reaches the gate.
fn gated_events(scratch: &Scratch, name: &str, args: &[&str]) -> (Vec<String>, Vec<(String, usize)>) {
    let (out, log) = doc_files(scratch, name);
    let mut command = scratch.command(&["--format", "json", "doc", "--set", "jobs=4"]);
    command.args(args);
    command
        .stdout(fs::File::create(&out).unwrap())
        .stderr(fs::File::create(&log).unwrap());
    let mut child = command.spawn().unwrap();
    await_mark(scratch, "c", &mut child, &log);
    scratch.write("store/gate/go", "");
    assert_eq!(
        child.wait().unwrap().code(),
        Some(0),
        "{}",
        fs::read_to_string(&log).unwrap()
    );
    doc_events(&fs::read(out).unwrap())
}

/// The node of the step of the crate `name` in the event log of `crates` ([`doc_events`]): the last node of the
/// crate, because the steps follow the compiles.
pub(super) fn doc_step(crates: &[String], name: &str) -> usize {
    (crates.iter().rposition(|known| known == name)).unwrap_or_else(|| panic!("no step of {name}: {crates:?}"))
}

/// The place of the first event `kind` of the node `node` in `events` ([`doc_events`]).
fn doc_event(events: &[(String, usize)], kind: &str, node: usize) -> usize {
    let at = (events.iter()).position(|(event, action)| event == kind && *action == node);
    at.unwrap_or_else(|| panic!("no {kind} of node {node}: {events:?}"))
}

/// The layer of each crate of the doc state of `scratch`, in the order of their names.
fn doc_layers(scratch: &Scratch, project: &str) -> Vec<(String, String)> {
    let state = fs::read_to_string(scratch.0.join(project).join("target/doc/.subrosa/state")).unwrap();
    (state.lines().skip(2))
        .map(|line| {
            let parts: Vec<&str> = line.split(' ').collect();
            (parts[0].to_owned(), parts[2].to_owned())
        })
        .collect()
}

/// Contract (and The doc directory): in a rebuild, a hot step starts once each cold step
/// ended and the base holds the shared entries. So the base holds no entry of a hot crate. The edit of `a` makes it
/// hot. The cold step of `c` waits at the gate `go`, which the test opens once that step started. Catches a hot step
/// that starts at the decision: it starts while `c` waits, and the base can then name `a` in `crates.js`. Oracle: the
/// fixture, by hand: `a` and `c` wait for no step of each other.
#[test]
fn a_hot_step_of_a_rebuild_starts_after_the_base() {
    let c = "#[cfg(doc)]\nm::mark!(\"c\");\n#[cfg(doc)]\nm::wait!(\"go\");\n\n/// Nothing.\npub fn c() {}\n";
    let scratch = gated(
        "doc-hold",
        &[
            ("a", "m = true\n", "/// A thing.\npub struct A;\n"),
            ("c", "m = true\n", c),
        ],
    );
    let local = legacy_indexes(&scratch, &["a", "c", "m"]);
    scratch.write("store/gate/go", "");
    assert_eq!(scratch.sr(&["doc", "--set", &local]).status.code(), Some(0));
    fs::remove_file(scratch.0.join("store/gate/go")).unwrap();
    scratch.write(
        "a/src/lib.rs",
        "/// A thing.\npub struct A;\n\n/// More.\npub struct More;\n",
    );
    let (crates, events) = gated_events(&scratch, "hold", &["--set", &local]);
    let (a, c) = (doc_step(&crates, "a"), doc_step(&crates, "c"));
    assert!(
        doc_event(&events, "end", c) < doc_event(&events, "start", a),
        "{events:?}"
    );
    assert_doc_crates(&scratch.0.join("target/doc/.subrosa/base"), &["c", "m"]);
    let layers = [("a", "hot"), ("c", "cold"), ("m", "cold")].map(|(name, layer)| (name.to_owned(), layer.to_owned()));
    assert_eq!(doc_layers(&scratch, "."), layers);
}

/// Contract: a cold step that fails in a rebuild gives no
/// base. Then each hot step that waits for the base starts, and `sr doc` fails and leaves no state. With `--fail-fast`,
/// no hot step starts. Each run ends, with no internal error SR9001. The gate `fail` fails the step of `c` with no
/// change of its key, so `c` stays cold, and the edit of `a` makes `a` hot. Catches a hot step that waits for a base
/// that never comes: the build ends with SR9001, or it does not end. Catches a hot step that starts after a stop.
/// Oracle: the rules of `--fail-fast` above, and the fixture, by hand.
#[test]
fn a_failed_cold_step_lets_each_hot_step_go() {
    let c = "#[cfg(doc)]\nm::fail!(\"fail\");\n\n/// Nothing.\npub fn c() {}\n";
    let scratch = gated(
        "doc-hold-fail",
        &[
            ("a", "m = true\n", "/// A thing.\npub struct A;\n"),
            ("c", "m = true\n", c),
        ],
    );
    let local = legacy_indexes(&scratch, &["a", "c", "m"]);
    let fail = scratch.0.join("store/gate/fail");
    for (edit, fail_fast) in [(1, true), (2, false)] {
        assert_eq!(scratch.sr(&["doc", "--set", &local]).status.code(), Some(0));
        scratch.write("store/gate/fail", "");
        scratch.write(
            "a/src/lib.rs",
            &format!("/// A thing.\npub struct A;\n\n/// An edit.\npub struct Edit{edit};\n"),
        );
        let args = [
            &["--format", "json", "doc", "--set", "jobs=4", "--set", &local][..],
            &["--fail-fast"][..usize::from(fail_fast)],
        ];
        let output = scratch.sr(&args.concat());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(1), "{stdout}");
        assert!(stdout.contains("SR5003") && !stdout.contains("SR9001"), "{stdout}");
        assert!(!scratch.0.join("target/doc/.subrosa/state").exists());
        let (crates, events) = doc_events(&output.stdout);
        let (a, c) = (doc_step(&crates, "a"), doc_step(&crates, "c"));
        let started = events.iter().any(|(event, node)| event == "start" && *node == a);
        assert_eq!(started, !fail_fast, "{events:?}");
        if !fail_fast {
            assert!(
                doc_event(&events, "end", c) < doc_event(&events, "start", a),
                "{events:?}"
            );
        }
        fs::remove_file(&fail).unwrap();
    }
}

/// A failed base copy reports SR5013 and leaves no documentation state. Each stored record still names its output directory.
/// Two independent writers wait before the snapshot. A file blocks its destination before either writer finishes.
/// This catches publication of the last writer's record before the copy succeeds.
/// The two writers hold two CPU slots at their gates. Its own machine keeps both slots available.
#[test]
fn own_machine_a_base_that_cannot_be_copied_fails_sr_doc_and_keeps_each_record() {
    let [c, d] = ["c", "d"].map(|name| {
        format!(
            "#[cfg(doc)]\nm::mark!(\"{name}\");\n#[cfg(doc)]\nm::wait!(\"go\");\n\n/// Nothing.\npub fn item() {{}}\n"
        )
    });
    let scratch = gated("doc-base-fails", &[("c", "m = true\n", &c), ("d", "m = true\n", &d)]);
    let local = legacy_indexes(&scratch, &["c", "d", "m"]);
    let log = scratch.0.with_extension("base.log");
    let mut command = scratch.command(&["doc", "--set", "jobs=4", "--set", &local]);
    command
        .stdout(std::process::Stdio::null())
        .stderr(fs::File::create(&log).unwrap());
    let mut child = command.spawn().unwrap();
    for name in ["c", "d"] {
        await_mark(&scratch, name, &mut child, &log);
    }
    scratch.write("target/doc/.subrosa/base", "");
    scratch.write("store/gate/go", "");
    let status = child.wait().unwrap();
    let stderr = fs::read_to_string(&log).unwrap();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("SR5013"), "{stderr}");
    assert!(!scratch.0.join("target/doc/.subrosa/state").exists());
    let verify = scratch.sr(&["store", "verify"]);
    assert_eq!(verify.status.code(), Some(0));
}

/// Contract: a crate of the state with no key leaves the doc directory of a request
/// that does not document it. Here the source of `x` changes while rustdoc of `x` waits at its gate. So the step warns
/// SR5012, keeps no record, and holds `-` in the state, and its pages hold the old source. The build fails, because a
/// writer other than the build changed an input. `sr doc -p o` then does not run `x`, and removes its pages. Catches a decision that keeps the pages: the state then names `x`, whose pages are
/// not those of its source. Catches a request that runs a crate that it does not name. Oracle by hand: the fresh tree
/// of the new state holds `m` and `o`, and no page of `x`.
#[test]
fn a_crate_with_no_key_leaves_the_docs_of_a_request_that_does_not_name_it() {
    let x = "#[cfg(doc)]\nm::mark!(\"x\");\n#[cfg(doc)]\nm::wait!(\"go\");\n\n/// The first text.\npub fn x() {}\n";
    let scratch = gated(
        "doc-no-key",
        &[
            ("o", "m = true\n", "/// A thing.\npub struct O;\n"),
            ("x", "m = true\n", x),
        ],
    );
    let log = scratch.0.with_extension("no-key.log");
    let mut command = scratch.command(&["doc"]);
    command
        .stdout(std::process::Stdio::null())
        .stderr(fs::File::create(&log).unwrap());
    let mut child = command.spawn().unwrap();
    await_mark(&scratch, "x", &mut child, &log);
    scratch.write("x/src/lib.rs", &x.replace("The first text", "The second text"));
    scratch.write("store/gate/go", "");
    let status = child.wait().unwrap();
    let stderr = fs::read_to_string(&log).unwrap();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("SR5012"), "{stderr}");
    let doc = scratch.0.join("target/doc");
    let state = fs::read_to_string(doc.join(".subrosa/state")).unwrap();
    assert!(state.lines().any(|line| line == "x - cold"), "{state}");
    let output = scratch.sr(&["--format", "json", "doc", "-p", "o"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let (crates, _) = doc_events(&output.stdout);
    assert!(!crates.iter().any(|name| name == "x"), "{crates:?}");
    assert!(!doc.join("x").exists() && !doc.join("src/x").exists());
    assert_doc_crates(&doc, &["m", "o"]);
    let layers = [("m", "cold"), ("o", "cold")].map(|(name, layer)| (name.to_owned(), layer.to_owned()));
    assert_eq!(doc_layers(&scratch, "."), layers);
}

/// A workspace for the group of `sr doc` in each of `projects`, beside the store and a registry. The registry holds the
/// proc macro of the gates `g` ([`GATES`]), and each crate of `crates`. Each one has its name, the crates that it uses,
/// and its crate root. Member `a` uses each crate that `uses` names.
fn grouped(name: &str, projects: &[&str], crates: &[(&str, &[&str], &str)], uses: &[&str]) -> Scratch {
    let channel = pinned::channel();
    let scratch = Scratch::new(name);
    fs::remove_file(scratch.0.join("subrosa.toml")).unwrap();
    let deps: String = uses.iter().map(|dep| format!("{dep} = \"1\"\n")).collect();
    let reexports: String = uses.iter().map(|dep| format!("pub use {dep};\n")).collect();
    for project in projects {
        scratch.write(
            &format!("{project}/subrosa.toml"),
            &format!("[workspace]\nmembers = [\"a\"]\n\n[toolchain]\nchannel = \"{channel}\"\n"),
        );
        scratch.write(
            &format!("{project}/a/subrosa.toml"),
            &format!("[package]\nname = \"a\"\n\n[deps]\n{deps}"),
        );
        scratch.write(
            &format!("{project}/a/src/lib.rs"),
            &format!("//! The member `a`.\n\n{reexports}"),
        );
    }
    scratch.write("registry/config.json", "{\"dl\":\"https://static.crates.io/crates\"}");
    let gate: (&str, &[&str], &str) = ("g", &[], GATES);
    for (at, &(name, deps, root)) in std::iter::once(&gate).chain(crates).enumerate() {
        let digit = char::from(b'3' + u8::try_from(at).unwrap());
        // The path of the crate in the index of a registry, as crates.io names it.
        let index = match (name.len(), name.get(..1), name.get(..2), name.get(2..4)) {
            (1 | 2, ..) => format!("{}/{name}", name.len()),
            (3, Some(first), ..) => format!("3/{first}/{name}"),
            (_, _, Some(head), Some(next)) => format!("{head}/{next}/{name}"),
            _ => panic!("no index path of `{name}`"),
        };
        let lines: Vec<String> = (deps.iter())
            .map(|dep| {
                format!(
                    r#"{{"name":"{dep}","req":"^1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}}"#
                )
            })
            .collect();
        scratch.write(
            &format!("registry/{index}"),
            &super::sources::registry_line(name, &lines.join(","), digit),
        );
        let tree = super::sources::registry_tree(name, digit);
        let manifest: String = deps.iter().map(|dep| format!("{dep} = \"1\"\n")).collect();
        let (kind, text) = match at {
            0 => ("\n[lib]\nproc-macro = true\n", root.to_owned()),
            _ => ("", format!("//! The crate `{name}`.\n\n{root}")),
        };
        scratch.write(
            &format!("{tree}/Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2021\"\n{kind}\n[dependencies]\n{manifest}"
            ),
        );
        scratch.write(&format!("{tree}/src/lib.rs"), &text);
    }
    scratch
}

/// Each output directory of the store that holds `file`.
fn outputs_with(scratch: &Scratch, file: &str) -> Vec<PathBuf> {
    (scratch.outputs().into_iter())
        .filter(|dir| dir.join(file).exists())
        .collect()
}

/// Starts `sr --format json <args>` in `project` of `scratch` with the index of its registry. Its records go to `out`,
/// and its standard error to `log`.
fn doc_spawn(scratch: &Scratch, project: &str, args: &[&str], (out, log): (&Path, &Path)) -> std::process::Child {
    let index = format!("index={}", scratch.0.join("registry").display());
    let mut command = scratch.command(&[&["--format", "json", "--set", &index][..], args].concat());
    command
        .current_dir(scratch.0.join(project))
        .stdout(fs::File::create(out).unwrap())
        .stderr(fs::File::create(log).unwrap());
    command.spawn().unwrap()
}

/// The crate of each step of `sr doc` that starts in the JSON records `stdout`, in order. The steps are the last `steps`
/// nodes of the log.
fn started_steps(stdout: &[u8], steps: usize) -> Vec<String> {
    let (crates, events) = doc_events(stdout);
    let first = crates.len() - steps;
    (events.into_iter())
        .filter(|(event, node)| event == "start" && *node >= first)
        .map(|(_, node)| crates[node].clone())
        .collect()
}

/// The JSON records and the standard error of the run `name` of `scratch`.
fn doc_files(scratch: &Scratch, name: &str) -> (PathBuf, PathBuf) {
    (
        scratch.0.with_extension(format!("{name}.json")),
        scratch.0.with_extension(format!("{name}.log")),
    )
}

/// A local writer needs its own inputs. Waiting for the consumer's metadata would deadlock this build.
/// Its own machine lets rustdoc finish while the compiler holds a slot. Only the complete tree can go public.
#[test]
fn own_machine_local_docs_overlap_the_metadata_needed_by_a_consumer() {
    let scratch = gated(
        "doc-local-inputs",
        &[
            ("a", "m = true\n", "#[cfg(not(doc))] m::wait!(\"go\");\npub struct A;\n"),
            ("b", "a = true\n", "pub fn make() -> a::A { a::A }\n"),
        ],
    );
    let (out, log) = doc_files(&scratch, "local");
    let mut child = doc_spawn(
        &scratch,
        ".",
        &["doc", "--no-deps", "-p", "a", "-p", "b", "-j", "3"],
        (&out, &log),
    );
    let ready = || {
        fs::read_to_string(&out).unwrap_or_default().lines().any(|line| {
            line.contains(r#""event":"end""#) && line.contains(r#""crate":"a""#) && line.contains(r#""reason":"ran""#)
        })
    };
    await_until(ready, &mut child, &log);
    let public = scratch.0.join("target/doc");
    assert!(!public.join("a/index.html").exists());
    scratch.write("store/gate/go", "");
    assert_eq!(
        child.wait().unwrap().code(),
        Some(0),
        "{}",
        fs::read_to_string(out).unwrap()
    );
    let page = fs::read_to_string(public.join("b/fn.make.html")).unwrap();
    assert!(page.contains(r#"href="../a/struct.A.html""#), "{page}");
}

/// A ready dependency writes documentation while another dependency still compiles.
/// The public tree appears only after all shared steps succeed.
/// The fixture holds one dependency before it finishes. Serial scheduling would prevent the ready dependency
/// from starting.
/// The compile of `slow` holds one CPU slot at its gate, and the step of `ready` needs another. Its own machine keeps
/// both slots available.
#[test]
fn own_machine_cold_documentation_starts_before_unrelated_compiler_inputs_finish() {
    let ready = "#[cfg(doc)] g::mark!(\"ready\");\npub struct Ready;";
    let slow = "#[cfg(not(doc))] g::wait!(\"go\");\npub struct Slow;";
    let crates: [(&str, &[&str], &str); 3] = [
        ("ready", &["g"], ready),
        ("slow", &["g"], slow),
        ("consumer", &["slow"], "pub use slow::Slow;"),
    ];
    let scratch = grouped("doc-ready-input", &["one"], &crates, &["ready", "consumer"]);
    let (out, log) = doc_files(&scratch, "one");
    let mut child = doc_spawn(&scratch, "one", &["doc", "--set", "jobs=4"], (&out, &log));
    await_mark(&scratch, "ready", &mut child, &log);
    let public = scratch.0.join("one/target/doc");
    assert!(!public.join("ready/index.html").exists());
    scratch.write("store/gate/go", "");
    assert_eq!(
        child.wait().unwrap().code(),
        Some(0),
        "{}",
        fs::read_to_string(out).unwrap()
    );
    for name in ["ready", "slow", "consumer"] {
        assert!(public.join(name).join("index.html").is_file(), "{name}");
    }
}

/// Contract: the key of the group takes its claim before a shared step starts. So two cold worktrees at one time document each dependency once. The key of the
/// second waits for the claim (SR5066), and then takes the record of the first. Here the first run has one job, so it
/// holds one claim of a compile at a time. The compiles of `p` and `q` each wait for the gate `go`. So each run compiles
/// one of them, which its key needs. Catches a shared step that starts before its key:
/// each run then documents `g`. Oracle: the fixture, by hand: over both runs, the steps of `g`, `p`, `q`, and `r` start
/// once each.
/// The compiles of `p` and `q` hold two CPU slots at the gate. Its own machine keeps both slots available.
#[test]
fn own_machine_two_cold_worktrees_document_each_dependency_once() {
    let thing = "#[cfg(not(doc))]\ng::wait!(\"go\");\n\n/// A thing.\npub struct Thing;\n";
    let crates: [(&str, &[&str], &str); 3] = [
        ("p", &["g"], thing),
        ("q", &["g"], thing),
        ("r", &["p", "q"], "/// The things.\npub use p::Thing;\n"),
    ];
    let scratch = grouped("doc-claim", &["one", "two"], &crates, &["r"]);
    let (one, two) = (doc_files(&scratch, "one"), doc_files(&scratch, "two"));
    // The compiles of `p` and `q` whose start the whole records at `out` hold. A compile of the store writes no mark.
    let compiling = |out: &Path| -> Vec<String> {
        let bytes = fs::read(out).unwrap_or_default();
        let whole = bytes
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(&[][..], |end| &bytes[..=end]);
        let (crates, events) = doc_events(whole);
        let compiles = crates.len().saturating_sub(5);
        (events.into_iter())
            .filter(|(event, node)| {
                event == "start" && *node < compiles && ["p", "q"].contains(&crates[*node].as_str())
            })
            .map(|(_, node)| crates[node].clone())
            .collect()
    };
    let mut first = doc_spawn(&scratch, "one", &["doc", "--set", "jobs=1"], (&one.0, &one.1));
    await_until(|| !compiling(&one.0).is_empty(), &mut first, &one.1);
    let mut second = doc_spawn(&scratch, "two", &["doc", "--set", "jobs=2"], (&two.0, &two.1));
    await_until(
        || {
            let both = [compiling(&one.0), compiling(&two.0)].concat();
            both.iter().any(|name| name == "p") && both.iter().any(|name| name == "q")
        },
        &mut second,
        &two.1,
    );
    scratch.write("store/gate/go", "");
    for (mut child, (_, log)) in [(first, &one), (second, &two)] {
        assert_eq!(
            child.wait().unwrap().code(),
            Some(0),
            "{}",
            fs::read_to_string(log).unwrap()
        );
    }
    let mut started: Vec<String> = ([&one, &two].into_iter())
        .flat_map(|(out, _)| started_steps(&fs::read(out).unwrap(), 5))
        .filter(|krate| krate != "a")
        .collect();
    started.sort();
    assert_eq!(started, ["g", "p", "q", "r"]);
    assert_eq!(outputs_with(&scratch, "r/index.html").len(), 1);
}

/// Contract (and SR5066): a key that waits for the claim of another
/// `sr doc` keys again when that run ends. When that run ends with no record, as an interrupt ends it, the key has no
/// record, and this run documents each dependency. Here the first run holds the claim while the rustdoc of `t` waits
/// for the gate `go`. The test interrupts it once the second run waits. Catches a key that does not key again after
/// its wait, and a second run that fails or waits on. Oracle: the fixture, by hand: the second run warns once and
/// documents `g` and `t` once, and the store holds one group.
/// The rustdoc of `t` holds one CPU slot at its gate, and the second run needs another. Its own machine keeps both
/// slots available.
#[cfg(unix)]
#[test]
fn own_machine_a_key_that_waited_for_an_interrupted_run_documents_the_dependencies() {
    let t = "#[cfg(doc)]\ng::mark!(\"t\");\n#[cfg(doc)]\ng::wait!(\"go\");\n\n/// A thing.\npub struct Thing;\n";
    let scratch = grouped("doc-claim-interrupted", &["one", "two"], &[("t", &["g"], t)], &["t"]);
    let (one, two) = (doc_files(&scratch, "one"), doc_files(&scratch, "two"));
    let mut first = doc_spawn(&scratch, "one", &["doc"], (&one.0, &one.1));
    await_mark(&scratch, "t", &mut first, &one.1);
    let mut second = doc_spawn(&scratch, "two", &["doc"], (&two.0, &two.1));
    let waits = || {
        let stream = fs::read_to_string(&two.0).unwrap();
        records(&stream, "waiting")
            .into_iter()
            .filter(|line| line.contains(r#""code":"SR5066""#))
            .count()
    };
    await_until(|| waits() > 0, &mut second, &two.1);
    super::signal(first.id(), "INT");
    let status = exit_of(first, "the first `sr doc` after SIGINT");
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    assert_eq!(signal, Some(libc::SIGINT), "{}", fs::read_to_string(&one.1).unwrap());
    scratch.write("store/gate/go", "");
    let stderr = || fs::read_to_string(&two.1).unwrap();
    assert_eq!(second.wait().unwrap().code(), Some(0), "{}", stderr());
    assert_eq!(waits(), 1, "{}", stderr());
    let started: Vec<String> = (started_steps(&fs::read(&two.0).unwrap(), 3).into_iter())
        .filter(|krate| krate != "a")
        .collect();
    assert_eq!(started, ["g", "t"]);
    assert_eq!(outputs_with(&scratch, "t/index.html").len(), 1);
}

/// The text of a build script that first writes the mark `mark` when it is not empty, then waits for the mark or the gate
/// `wait` for at most 300 s, then ends with `code`. Its files are those of [`GATES`].
fn gate_script(mark: &str, wait: &str, code: i32) -> String {
    format!(
        "fn main() {{\n    let mut dir = std::path::PathBuf::from(std::env::var(\"CARGO_MANIFEST_DIR\").unwrap());\n    \
         while !dir.join(\"store\").is_dir() {{\n        assert!(dir.pop());\n    }}\n    \
         let (marks, start) = (std::env::temp_dir(), std::time::Instant::now());\n    \
         if !{mark:?}.is_empty() {{\n        std::fs::write(marks.join({mark:?}), \"\").unwrap();\n    }}\n    \
         while ![&marks, &dir.join(\"store/gate\")].iter().any(|dir| dir.join({wait:?}).exists()) {{\n        \
         assert!(start.elapsed().as_secs() < 300);\n        std::thread::sleep(std::time::Duration::from_millis(10));\n    \
         }}\n    std::process::exit({code});\n}}\n"
    )
}

/// A failed documentation group releases its claim while an independent build script still runs.
/// The first rustdoc and build script occupy two slots. Its own machine keeps both slots available.
/// The second command must document both dependencies and finish before the test releases the build script.
#[test]
fn own_machine_a_failed_group_lets_the_claim_of_its_key_go_at_once() {
    let t = "#[cfg(doc)]\ng::mark!(\"t\");\n#[cfg(doc)]\ng::wait!(\"go\");\n#[cfg(doc)]\ncompile_error!(\"no docs of `t`\");\n\n\
             /// A thing.\npub struct Thing;\n";
    let scratch = grouped("doc-claim-failed", &["one", "two"], &[("t", &["g"], t)], &["t"]);
    scratch.write(
        "one/subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"a\", \"s\"]\n\n[toolchain]\nchannel = \"{}\"\n",
            pinned::channel()
        ),
    );
    scratch.write("one/s/subrosa.toml", "[package]\nname = \"s\"\n");
    scratch.write("one/s/src/lib.rs", "//! The member `s`.\n");
    scratch.write("one/s/build.rs", &gate_script("s", "two", 0));
    let (one, two) = (doc_files(&scratch, "one"), doc_files(&scratch, "two"));
    let mut first = doc_spawn(&scratch, "one", &["doc"], (&one.0, &one.1));
    await_mark(&scratch, "t", &mut first, &one.0);
    await_mark(&scratch, "s", &mut first, &one.0);
    let mut second = doc_spawn(&scratch, "two", &["doc"], (&two.0, &two.1));
    let text = |path: &Path| fs::read_to_string(path).unwrap_or_default();
    scratch.write("store/gate/go", "");
    // The first run still waits for the gate `two`. So the stream of the second run completes before the first run ends.
    await_until(|| !records(&text(&two.0), "build").is_empty(), &mut first, &two.0);
    assert_eq!(second.wait().unwrap().code(), Some(1), "{}", text(&two.1));
    scratch.write("store/gate/two", "");
    assert_eq!(first.wait().unwrap().code(), Some(1), "{}", text(&one.1));
    assert_eq!(started_steps(text(&two.0).as_bytes(), 3), ["g", "t"]);
}

/// Contract: after a stop, the decision of the doc directory
/// does not start. So the doc directory and its state stay as they were before the run. Here `sr doc -p a --fail-fast`
/// runs after `sr doc`, with a new build script of `a` and of `s`. The script of `a` marks its gate and waits for `go`.
/// The script of `s`, a crate of the doc state, fails after that mark. The test writes `go` after the failure, so the
/// decision becomes ready after the stop. Catches a decision that rebuilds after the stop: it removes the state and
/// each page, and no local step runs. Oracle: the doc directory before the run.
/// The script of `a` holds one CPU slot at its gate, and the script of `s` needs another. Its own machine keeps both
/// slots available.
#[test]
fn own_machine_a_stop_before_the_decision_keeps_the_doc_directory() {
    let scratch = grouped("doc-stop-decision", &["one"], &[], &[]);
    scratch.write(
        "one/subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"a\", \"s\"]\n\n[toolchain]\nchannel = \"{}\"\n",
            pinned::channel()
        ),
    );
    scratch.write("one/s/subrosa.toml", "[package]\nname = \"s\"\n");
    scratch.write("one/s/src/lib.rs", "//! The member `s`.\n");
    let (done, _) = doc_run(&scratch, "one", &["doc"]);
    assert_eq!(done.status.code(), Some(0));
    let doc = scratch.0.join("one/target/doc");
    let (tree, state) = (doc_tree(&doc), fs::read(doc.join(".subrosa/state")).unwrap());
    scratch.write("one/a/src/lib.rs", "//! The member `a`, edited.\n");
    scratch.write("one/a/build.rs", &gate_script("a", "go", 0));
    scratch.write("one/s/build.rs", &gate_script("", "a", 1));
    let (out, log) = doc_files(&scratch, "one");
    let mut child = doc_spawn(&scratch, "one", &["doc", "-p", "a", "--fail-fast"], (&out, &log));
    let failed = || {
        fs::read_to_string(&out)
            .unwrap_or_default()
            .contains("\"reason\":\"failed\"")
    };
    await_until(failed, &mut child, &log);
    scratch.write("store/gate/go", "");
    assert_eq!(
        child.wait().unwrap().code(),
        Some(1),
        "{}",
        fs::read_to_string(&log).unwrap()
    );
    assert_eq!(fs::read(doc.join(".subrosa/state")).unwrap(), state);
    assert_eq!(doc_tree(&doc), tree);
}

/// Contract: the seal of the group needs the key and each shared step,
/// and no local step. So a member that does not compile leaves the records of the group. The next `sr doc` then starts
/// no shared step while the member still does not compile. Catches records of the group that wait for the compiles of
/// the members. The group then goes with each failed build, and each next run documents each dependency again. Oracle:
/// the fixture, by hand: `a` does not compile, and `b` links it.
#[test]
fn a_member_that_does_not_compile_keeps_the_records_of_the_group() {
    let scratch = doc_fixture("doc-seal", &["one"]);
    scratch.write(
        "one/a/src/lib.rs",
        "/// A thing.\npub struct A;\n\nimpl mid::Named for A {}\n\n/// No number.\npub const N: u32 = \"no\";\n",
    );
    let mut started = Vec::new();
    for _ in 0..2 {
        let (failed, _) = doc_run(&scratch, "one", &["--format", "json", "doc"]);
        assert_eq!(failed.status.code(), Some(1));
        started.push(started_steps(&failed.stdout, 5));
    }
    assert_eq!(started, [vec!["leaf", "mid"], vec![]]);
}

/// Contract: an interrupt of `sr doc` while two shared
/// steps write the directory of the group leaves no record of the group. So the next `sr doc` documents each dependency
/// again, and its tree is the fresh tree. Here the rustdoc of `x` and of `y` each marks its gate, then waits for `go`.
/// The directory of the group can stay for GC when the cleanup of a process takes more than one second,
/// so the test does not count the directories. Catches a group that keeps the record of an interrupted run, and a
/// group that takes a file of the interrupted run. Oracle: the fixture, by hand, and the tree of one run on a new store.
/// The two rustdoc steps hold two CPU slots at their gates. Its own machine keeps both slots available.
#[cfg(unix)]
#[test]
fn own_machine_an_interrupt_of_two_shared_steps_leaves_no_record_of_the_group() {
    let root = |name: &str| {
        format!(
            "#[cfg(doc)]\ng::mark!(\"{name}\");\n#[cfg(doc)]\ng::wait!(\"go\");\n\n/// A thing.\npub struct Thing;\n"
        )
    };
    let (x, y) = (root("x"), root("y"));
    let crates: [(&str, &[&str], &str); 2] = [("x", &["g"], &x), ("y", &["g"], &y)];
    let scratch = grouped("doc-interrupt-group", &["one"], &crates, &["x", "y"]);
    let (out, log) = doc_files(&scratch, "one");
    let mut child = doc_spawn(&scratch, "one", &["doc", "--set", "jobs=4"], (&out, &log));
    await_until(
        || ["x", "y"].iter().all(|name| marked(&scratch, name)),
        &mut child,
        &log,
    );
    super::signal(child.id(), "INT");
    let status = exit_of(child, "`sr doc` after SIGINT");
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    assert_eq!(signal, Some(libc::SIGINT), "{}", fs::read_to_string(&log).unwrap());
    scratch.write("store/gate/go", "");
    let (again, _) = doc_run(&scratch, "one", &["--format", "json", "doc"]);
    assert_eq!(again.status.code(), Some(0));
    let mut started = started_steps(&again.stdout, 4);
    started.sort_unstable();
    assert_eq!(started, ["a", "g", "x", "y"]);
    let fresh = grouped("doc-interrupt-fresh", &["one"], &crates, &["x", "y"]);
    fresh.write("store/gate/go", "");
    assert_eq!(doc_run(&fresh, "one", &["doc"]).0.status.code(), Some(0));
    let tree = |scratch: &Scratch| doc_tree(&scratch.0.join("one/target/doc"));
    assert_eq!(tree(&scratch), tree(&fresh));
}

/// Concurrent rustdoc writers must produce the same tree as serial writers.
/// Each writer waits for its peers. Its own machine reserves up to three CPU slots for those writers.
/// The serial run uses the same crates and starts with every gate open.
#[test]
fn own_machine_shared_steps_at_once_give_the_tree_of_one_at_a_time() {
    let slots = std::thread::available_parallelism().unwrap().get().min(3);
    assert!(slots >= 2, "concurrent rustdoc writers require two CPU slots");
    let names = &["x", "y", "z"][..slots];
    let sources: Vec<_> = names
        .iter()
        .map(|name| {
            let mut source = format!("#[cfg(doc)] g::mark!(\"{name}\");\n");
            for peer in names.iter().filter(|peer| *peer != name) {
                writeln!(source, "#[cfg(doc)] g::wait!(\"{peer}\");").unwrap();
            }
            writeln!(source, "/// A thing of `{name}`.\npub struct Thing;").unwrap();
            source
        })
        .collect();
    let crates: Vec<_> = names
        .iter()
        .zip(&sources)
        .map(|(&name, source)| (name, &["g"][..], source.as_str()))
        .collect();
    let tree = |name: &str, jobs: &str| {
        let scratch = grouped(name, &["one"], &crates, names);
        if jobs == "1" {
            for mark in names {
                scratch.write(&format!("store/gate/{mark}"), "");
            }
        }
        let (output, _) = doc_run(&scratch, "one", &["doc", "--set", &format!("jobs={jobs}")]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        doc_tree(&scratch.0.join("one/target/doc"))
    };
    let (parallel, serial) = (tree("doc-parallel", "4"), tree("doc-serial", "1"));
    let differ: Vec<&str> = (parallel.iter().chain(&serial))
        .filter(|file| !(parallel.contains(file) && serial.contains(file)))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(differ, Vec::<&str>::new());
    assert!(serial.iter().any(|(name, _)| name == "y/struct.Thing.html"));
}

/// A failed compiler input skips its dependent documentation and prevents publication of the group.
/// A ready sibling can finish before the failure. The event stream ends each visible node exactly once.
/// The fixture supplies the failed input and dependent crate. Its end event must say skipped and the public
/// state must stay absent.
#[test]
fn a_failed_documentation_input_ends_each_step_once() {
    let scratch = doc_fixture("doc-key-failed", &["one"]);
    let leaf = format!("store/src-v1/leaf-1.0.0-{}/src/lib.rs", "1".repeat(32));
    scratch.write(&leaf, "#[cfg(not(doc))]\ncompile_error!(\"no compile of `leaf`\");\n");
    for _ in 0..2 {
        let (failed, _) = doc_run(&scratch, "one", &["--format", "json", "doc"]);
        assert_eq!(failed.status.code(), Some(1));
        let stdout = String::from_utf8(failed.stdout).unwrap();
        assert_eq!(records(&stdout, "build").len(), 1, "the stream completed");
        let ((crates, ended), (_, events)) = (ends(&stdout), doc_events(stdout.as_bytes()));
        for &(_, node) in &events {
            assert_eq!(ended[node].len(), 1, "{}: {stdout}", crates[node]);
        }
        let steps = crates.len() - 5..crates.len();
        let mid = steps.clone().find(|&node| crates[node] == "mid").unwrap();
        let leaf = steps.into_iter().find(|&node| crates[node] == "leaf").unwrap();
        assert_eq!(ended[mid], ["skipped"]);
        assert!(ended[leaf] == ["ran"] || ended[leaf] == ["skipped"], "{stdout}");
        assert!(!scratch.0.join("one/target/doc/.subrosa/state").exists());
    }
}

/// Contract: a shared step that fails fails the group, also with no `--fail-fast`. Each other
/// shared step stops, and no further step starts. No record names the group, so the next run documents each dependency
/// again. Here the rustdoc of `slow` marks its gate and waits for `go`, which comes only before the second run. The
/// rustdoc of `bad` waits for that mark, then fails. Catches a group that lets its other steps run on: the rustdoc of
/// `slow` then fails after 300 s. Catches a record of a group that failed. Oracle: the fixture, by hand.
/// The rustdoc of `slow` holds one CPU slot at its gate, and the rustdoc of `bad` needs another. Its own machine
/// keeps both slots available.
#[test]
fn own_machine_a_failed_shared_step_stops_each_other_shared_step() {
    let slow = "#[cfg(doc)]\ng::mark!(\"slow\");\n#[cfg(doc)]\ng::wait!(\"go\");\n\n/// A thing.\npub struct Thing;\n";
    let bad = "#[cfg(doc)]\ng::wait!(\"slow\");\n#[cfg(doc)]\ncompile_error!(\"no docs of `bad`\");\n\n/// A thing.\npub struct Thing;\n";
    let crates: [(&str, &[&str], &str); 2] = [("slow", &["g"], slow), ("bad", &["g"], bad)];
    let scratch = grouped("doc-group-failed", &["one"], &crates, &["slow", "bad"]);
    let (failed, _) = doc_run(&scratch, "one", &["--format", "json", "doc", "--set", "jobs=4"]);
    let stdout = String::from_utf8(failed.stdout).unwrap();
    assert_eq!(failed.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("no docs of `bad`"), "{stdout}");
    let (crates, ended) = ends(&stdout);
    let mut steps: Vec<String> = (crates.len() - 4..crates.len())
        .map(|node| format!("{} {}", crates[node], ended[node].join(" ")))
        .collect();
    steps.sort_unstable();
    assert_eq!(steps, ["a skipped", "bad failed", "g ran", "slow skipped"], "{stdout}");
    let mut started = started_steps(stdout.as_bytes(), 4);
    started.sort_unstable();
    assert_eq!(started, ["bad", "g", "slow"]);
    // The rustdoc of `bad` again waits for the mark of `slow`, so both start.
    scratch.write("store/gate/go", "");
    let (again, _) = doc_run(&scratch, "one", &["--format", "json", "doc"]);
    assert_eq!(again.status.code(), Some(1));
    let mut started = started_steps(&again.stdout, 4);
    started.sort_unstable();
    assert_eq!(started, ["bad", "g", "slow"]);
}

/// Contract: the directory of a group that fails goes once its last step ends. Here `bad` links `ok`, so the rustdoc of
/// `bad` waits for the step of `ok` in name order, and then fails. So no process holds the directory when the failure
/// comes, and native cleanup keeps none of it for GC. Catches a directory of a failed group that stays in the store
/// until GC. Oracle: the fixture, by hand: only the directory of the group holds the pages of `ok`.
#[test]
fn the_directory_of_a_failed_group_goes() {
    let ok = "/// A thing.\npub struct Thing;\n";
    let bad = "#[cfg(doc)]\ncompile_error!(\"no docs of `bad`\");\n\n/// A thing.\npub use ok::Thing;\n";
    let crates: [(&str, &[&str], &str); 2] = [("ok", &[], ok), ("bad", &["ok"], bad)];
    let scratch = grouped("doc-group-gone", &["one"], &crates, &["bad"]);
    let (failed, _) = doc_run(&scratch, "one", &["doc"]);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert_eq!(failed.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("no docs of `bad`"), "{stderr}");
    assert_eq!(outputs_with(&scratch, "ok/index.html"), Vec::<PathBuf>::new());
}

/// Contract: after a stop of `--fail-fast`, no step of
/// `sr doc` starts, also a step that becomes ready after the stop. Here the build script of the member `s` fails once
/// the rustdoc of `leaf` runs, and that rustdoc waits for the gate `go`. The test opens the gate once the stream ends
/// the run as failed. A failed build script names no crate in the report, so the stop comes once. The step of `mid`
/// waits for the step of `leaf` in name order. Catches a step that starts after the stop: the step of `mid`. Oracle:
/// the fixture, by hand.
/// The rustdoc of `leaf` holds one CPU slot at its gate, and the build script of `s` needs another. Its own machine
/// keeps both slots available.
#[test]
fn own_machine_a_step_that_becomes_ready_after_a_stop_does_not_start() {
    let leaf = "#[cfg(doc)]\ng::mark!(\"leaf\");\n#[cfg(doc)]\ng::wait!(\"go\");\n\n/// A leaf.\npub struct Leaf;\n";
    let crates: [(&str, &[&str], &str); 2] = [("leaf", &["g"], leaf), ("mid", &["leaf"], "pub use leaf::Leaf;\n")];
    let scratch = grouped("doc-fail-fast-later", &["one"], &crates, &["mid"]);
    scratch.write(
        "one/subrosa.toml",
        &format!(
            "[workspace]\nmembers = [\"a\", \"s\"]\n\n[toolchain]\nchannel = \"{}\"\n",
            pinned::channel()
        ),
    );
    scratch.write("one/s/subrosa.toml", "[package]\nname = \"s\"\n");
    scratch.write("one/s/src/lib.rs", "//! The member `s`.\n");
    scratch.write("one/s/build.rs", &gate_script("", "leaf", 1));
    let (out, log) = doc_files(&scratch, "one");
    let mut child = doc_spawn(
        &scratch,
        "one",
        &["doc", "--fail-fast", "--set", "jobs=4"],
        (&out, &log),
    );
    let failed = || {
        fs::read_to_string(&out)
            .unwrap_or_default()
            .contains("\"reason\":\"failed\"")
    };
    await_until(failed, &mut child, &log);
    scratch.write("store/gate/go", "");
    let records = || fs::read_to_string(&out).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1), "{}", records());
    assert!(records().contains("SR5009"), "{}", records());
    assert_eq!(started_steps(records().as_bytes(), 5), ["g", "leaf"]);
}

/// Contract: `sr doc --plan --format json` gives a `step` record
/// for each step that the request documents: its unit, its class, its invocation, and the steps that it waits for.
/// `after` names only steps that the plan lists, as the scheduler waits only for steps that run. Catches a JSON plan
/// with no step, and a step whose output is not that of its class. Catches an `after` of `--no-deps` that names the
/// step of a dependency. Oracle: the fixture, by hand. `leaf` and `mid` are shared and write `{out}`, and the members
/// write `{doc}`. Each step waits for the step of each crate of its closure. With `--no-deps`, only `b` waits, for `a`.
#[test]
fn the_json_plan_of_sr_doc_lists_each_step() {
    let scratch = doc_fixture("doc-plan", &["one"]);
    let plan = |args: &[&str]| {
        let (planned, _) = doc_run(
            &scratch,
            "one",
            &[&["--format", "json", "doc", "--plan"][..], args].concat(),
        );
        assert_eq!(planned.status.code(), Some(0));
        steps(&planned.stdout)
    };
    assert_eq!(
        plan(&[]),
        [
            "leaf shared [] {rustdoc} {out}",
            "mid shared [0] {rustdoc} {out}",
            "a local [0, 1] {rustdoc} {doc}",
            "b local [0, 1, 2] {rustdoc} {doc}",
            "c local [] {rustdoc} {doc}",
        ]
    );
    assert_eq!(
        plan(&["--no-deps"]),
        [
            "a local [] {rustdoc} {doc}",
            "b local [2] {rustdoc} {doc}",
            "c local [] {rustdoc} {doc}",
        ]
    );
}

/// Each `step` record of the JSON plan `stdout`, as a line. It holds the crate of its unit, its class, the index of each
/// step that it waits for, its program, and its output.
fn steps(stdout: &[u8]) -> Vec<String> {
    let records: Vec<Json> = (String::from_utf8_lossy(stdout).lines()).map(Json::parse).collect();
    let of = |kind: &'static str| (records.iter()).filter(move |record| record.get("type").text() == kind);
    of("step")
        .map(|step| {
            let unit = of("unit").find(|unit| unit.get("index") == step.get("unit")).unwrap();
            let after: Vec<u64> = (step.get("after").items().iter())
                .map(|at| match at {
                    Json::Number(at) => *at,
                    _ => u64::MAX,
                })
                .collect();
            let args = step.get("args").texts();
            let out = args.iter().position(|&arg| arg == "-o").map_or("", |at| args[at + 1]);
            let class = if step.get("shared") == &Json::Bool(true) {
                "shared"
            } else {
                "local"
            };
            let (krate, program) = (unit.get("crate").text(), step.get("program").text());
            format!("{krate} {class} {after:?} {program} {out}")
        })
        .collect()
}
