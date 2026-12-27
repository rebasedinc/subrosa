use std::path::{Path, PathBuf};

use super::{Ask, HeldLock, Published, answer, file, line, needs, publish_metadata, published, served, untested};
use crate::{
    format::{
        lock::{Lock, Package},
        semver::Version,
    },
    view::read::{read, shared},
};

/// Contract: alternative-registry packages use Cargo source IDs. Combines
/// `sparse+` with the index URL and trailing `/`. The tree, the dependency of a member, its `registry`, and the
/// record of the served `Cargo.lock` each name it. The resolve binds the dependency to the record that the `binds` of
/// its member name. A binary keeps the `-` of its name. subrosa serves the manifest of no tree. Catches crates.io
/// sources for all trees, missing sources for alternative-registry dependencies, and missing trailing URL `/` rejected
/// by Cargo. Catches registry lookup under incorrect names. Catches a tree that takes the source of another record of
/// its version. Catches a dependency bound through another member, another record of the domain, or the first binding
/// of the member. Catches a build script named `build-script-build` whatever its file. Oracle: Cargo 3960fa69b by hand: `SourceId::as_url` (`sparse+https://my-crates.io/`),
/// the `/` that `http_remote.rs` requires, the `registry` of `SerializedDependency`, and the package ID
/// `<source>#<name>@<version>`. Also the target names of a binary and of a build script `builder/main.rs`
/// (`build-script-main`) in `workspace/parser/targets.rs`.
#[test]
fn a_package_of_another_registry_has_the_source_that_cargo_gives_it() {
    let view = concat!(
        r#"{"type":"view","root":"/r","store":"/s"}"#,
        "\n",
        r#"{"type":"registry","name":"other","index":"https://other.test/index"}"#,
        "\n",
        r#"{"type":"registry","name":"corp","index":"https://corp.test/index"}"#,
        "\n",
        r#"{"type":"package","name":"app","dir":"","domain":"default","version":"0.1.0","publish":[],"#,
        r#""edition":"2024","crates":[{"name":"my-app","kind":"bin","path":"src/main.rs","edition":"2024"},"#,
        r#"{"name":"build-script-main","kind":"build","path":"builder/main.rs","edition":"2024"}],"#,
        r#""deps":[{"name":"internal","class":"normal","#,
        r#""target":{"external":{"name":"internal","version":"^1","source":{"registry":"corp"}}}}]}"#,
        "\n",
        r#"{"type":"package","name":"first","dir":"src-v1/first-1.0.0-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","#,
        r#""domain":null,"version":"1.0.0","edition":"2021","tree":true,"metadata":null}"#,
        "\n",
        r#"{"type":"package","name":"internal","dir":"src-v1/internal-1.0.0-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","#,
        r#""domain":null,"version":"1.0.0","edition":"2021","tree":true,"metadata":null}"#,
        "\n",
        r#"{"type":"member","domain":"default","name":"app","deps":["first 1","internal 1 (registry corp)"],"#,
        r#""binds":[{"record":"internal 1 (registry corp)"}]}"#,
        "\n",
        // A record of crates.io of the same version comes first, and the binding of the member to it first.
        r#"{"type":"record","domain":"default","id":"first 1","name":"first","version":"1.0.0","#,
        r#""source":{"registry":"crates-io"},"#,
        r#""checksum":"sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","deps":[]}"#,
        "\n",
        r#"{"type":"record","domain":"default","id":"internal 1 (registry corp)","name":"internal","version":"1.0.0","#,
        r#""source":{"registry":"corp"},"#,
        r#""checksum":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","deps":[]}"#,
        "\n",
    );
    let view = read(view).unwrap();
    let corp = "sparse+https://corp.test/index/";
    let ask = Ask::Metadata {
        selection: Default::default(),
        deps: true,
        at: String::new(),
    };
    let metadata = answer(&view, &ask, Path::new("/r")).unwrap();
    let package = format!(r#"{{"name":"internal","version":"1.0.0","id":"{corp}#internal@1.0.0","#);
    let source = format!(r#""description":null,"source":"{corp}","dependencies":[]"#);
    let dependency =
        format!(r#"{{"name":"internal","source":"{corp}","req":"^1","kind":null,"rename":null,"optional":false,"#);
    let registry = format!(r#""features":[],"target":null,"registry":"{corp}"}}"#);
    let node = format!(r#"{{"id":"path+file:///r#app@0.1.0","dependencies":["{corp}#internal@1.0.0"],"#);
    let binary = r#""crate_types":["bin"],"name":"my-app","src_path""#.to_owned();
    let script = r#""kind":["custom-build"],"crate_types":["bin"],"name":"build-script-main","src_path""#.to_owned();
    for part in [&package, &source, &dependency, &registry, &node, &binary, &script] {
        assert!(metadata.contains(part.as_str()), "{part}\n{metadata}");
    }
    let lock = super::lock(&view, &HeldLock::default());
    let record = format!(
        "[[package]]\nname = \"internal\"\nversion = \"1.0.0\"\nsource = \"{corp}\"\nchecksum = \"{}\"\n",
        "a".repeat(64)
    );
    assert!(lock.contains(&record), "{lock}");
    let names: Vec<String> = served(&view, Some(lock)).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["Cargo.toml", "Cargo.lock"]);
    let tree = "src-v1/internal-1.0.0-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/Cargo.toml";
    assert_eq!(file(&view, tree), None);
}

/// Contract: the root `[workspace.metadata]` goes as written into the
/// served root `Cargo.toml`, after the keys of `[workspace]`, and into the `metadata` of the answer of `cargo metadata`.
/// A lone root package gets `[workspace]` for the table. Catches a table that the view drops, also beside a lone root
/// package, and a `metadata` of `null`, in which a tool finds no table. Oracle: Cargo 3960fa69b gives the
/// `[workspace.metadata]` of the root as the `metadata` of `cargo metadata` (`ExportInfo`), and the TOML form of the JSON
/// by hand. `cargo metadata --no-deps --offline` of the pinned Cargo takes the served root of the lone package and gives
/// the table as its `metadata`, by hand.
#[test]
fn the_workspace_metadata_goes_to_the_served_root_and_to_cargo_metadata() {
    let view = concat!(
        r#"{"type":"view","root":"/r","store":"/s"}"#,
        "\n",
        r#"{"type":"workspace","members":["app"],"exclude":[],"unexcluded":[],"#,
        r#""metadata":{"release":{"tag":true},"level":1}}"#,
        "\n",
        r#"{"type":"package","name":"app","dir":"app","domain":"default","version":"0.1.0","edition":"2024"}"#,
        "\n",
    );
    let view = read(view).unwrap();
    assert_eq!(
        file(&view, "Cargo.toml").unwrap(),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n\n[workspace.metadata]\nlevel = 1\n\n\
         [workspace.metadata.release]\ntag = true\n"
    );
    let ask = Ask::Metadata {
        selection: Default::default(),
        deps: false,
        at: String::new(),
    };
    let metadata = answer(&view, &ask, Path::new("/r")).unwrap();
    let table = concat!(r#","metadata":{"release":{"tag":true},"level":1}}"#, "\n");
    assert!(metadata.ends_with(table), "{metadata}");
    // A lone root package holds the table too, as cargo-dist writes `[workspace.metadata.dist]` into such a project.
    let lone = concat!(
        r#"{"type":"view","root":"/r","store":"/s"}"#,
        "\n",
        r#"{"type":"workspace","members":[],"exclude":[],"unexcluded":[],"metadata":{"dist":{"ci":"github"}}}"#,
        "\n",
        r#"{"type":"package","name":"app","dir":"","domain":"default","version":"0.1.0","edition":"2024","#,
        r#""crates":[{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2024","test":true,"doctest":true,"doc":true}]}"#,
        "\n",
    );
    let package = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = false\npublish = true\n\
                   autolib = false\nautobins = false\nautoexamples = false\nautotests = false\nautobenches = false\n\n\
                   [lib]\nname = \"app\"\npath = \"src/lib.rs\"\ncrate-type = [\"lib\"]\nbench = false\n";
    assert_eq!(
        file(&read(lone).unwrap(), "Cargo.toml").unwrap(),
        format!("{package}[workspace]\nmembers = []\nresolver = \"3\"\n\n[workspace.metadata.dist]\nci = \"github\"\n")
    );
}

/// Contract: `--manifest-path` names a tree or a member, and `metadata` of a tree takes `--no-deps`.
/// The run of a build script goes on the private copy of its package below an output directory, and that copy answers
/// as its tree. With dependencies, each reachable registry record needs its tree, which a member of the same name and
/// version is not. Catches a path in the store that is no tree taken as a tree, a tree answered with dependencies, and
/// a member taken as the tree of a record. Also catches a private copy, or the directory of the program of a build
/// script, taken as no place of the project (SR5011), and the question of a tree that reads back as one of the root.
/// `proc-macro-crate` asks for the workspace of the crate that it expands. Catches the root as the workspace of a crate of
/// a registry or of git: the derives of `borsh` then read another manifest than under Cargo, and each checkout compiles
/// their crates again. Catches a crate of git as its own workspace, whose manifest lacks the names of
/// `[workspace.dependencies]`. Oracle: the rules of `cargo::Ask::parse` and
/// `cargo::answer`, by hand, the path of that run: `out/<directory>/source/<tree>/Cargo.toml` below the store, and
/// `cargo locate-project` of Cargo 1.101. With `--workspace`, it names the manifest of a registry crate itself, and the
/// top of the checkout for a member of a workspace of git.
#[test]
fn a_question_names_a_tree_or_a_member_of_its_view() {
    let view = concat!(
        r#"{"type":"view","root":"/r","store":"/s"}"#,
        "\n",
        r#"{"type":"package","name":"app","dir":"","domain":"default","version":"1.0.0","edition":"2024"}"#,
        "\n",
        r#"{"type":"package","name":"alpha","dir":"src-v1/alpha-1.0.0-cccccccccccccccccccccccccccccccc","#,
        r#""domain":null,"version":"1.0.0","edition":"2021","tree":true,"metadata":null}"#,
        "\n",
        r#"{"type":"package","name":"beta","dir":"src-v1/git-dddddddddddddddddddddddddddddddddddddddd/beta","#,
        r#""domain":null,"version":"1.0.0","edition":"2021","tree":true,"#,
        r#""workspace":"src-v1/git-dddddddddddddddddddddddddddddddddddddddd","metadata":null}"#,
        "\n",
    );
    let places = read(view).unwrap();
    let asked = Ask::parse(
        &["metadata", "--manifest-path", "/s/src-v1/other/Cargo.toml"],
        Path::new("/r"),
        &places,
    );
    assert_eq!(
        asked,
        Err("`/s/src-v1/other` is no package of the project at `/r`".to_owned())
    );
    let tree = "src-v1/alpha-1.0.0-cccccccccccccccccccccccccccccccc";
    let own = |manifest: &str| {
        let args = [
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
            manifest,
        ];
        Ask::parse(&args, Path::new("/r"), &places)
    };
    let alone = || Ask::Metadata {
        selection: Default::default(),
        deps: false,
        at: format!("{{store}}/{tree}"),
    };
    assert_eq!(own(&format!("/s/{tree}/Cargo.toml")), Ok(alone()));
    let copy = "/s/out/0e744fb2d9d978c94d559c7121c1a5be/source/alpha-1.0.0-cccccccccccccccccccccccccccccccc";
    assert_eq!(own(&format!("{copy}/Cargo.toml")), Ok(alone()));
    let here = |dir: &str| Ask::parse(&["metadata", "--no-deps"], Path::new(dir), &places);
    assert_eq!(here(copy), Ok(alone()));
    assert_eq!(Ask::of(&alone().text(), &places), Some(alone()));
    // The located manifest, whether the question names the checkout, and whether its text reads back.
    let locate = |flags: &[&str]| {
        let args = [&["locate-project", "--message-format=plain"], flags].concat();
        let ask = Ask::parse(&args, Path::new("/r"), &places).unwrap();
        let located = PathBuf::from(answer(&places, &ask, Path::new("/r")).unwrap().trim_end());
        let text = ask.text();
        (
            located,
            Ask::names_checkout(&text),
            Ask::of(&text, &places) == Some(ask),
        )
    };
    let manifest = format!("/s/{tree}/Cargo.toml");
    let git = "/s/src-v1/git-dddddddddddddddddddddddddddddddddddddddd/beta/Cargo.toml";
    let top = "/s/src-v1/git-dddddddddddddddddddddddddddddddddddddddd/Cargo.toml";
    for (flags, located, names_checkout) in [
        (&["--workspace", "--manifest-path", &manifest][..], &*manifest, false),
        (&["--workspace", "--manifest-path", git], top, false),
        (&["--manifest-path", git], git, false),
        (&["--workspace"], "/r/Cargo.toml", true),
    ] {
        assert_eq!(locate(flags), (located.into(), names_checkout, true));
    }
    // Cargo runs a build script from `target/debug/build/<name>`, which is below the root.
    let root = Ask::Metadata {
        selection: Default::default(),
        deps: false,
        at: String::new(),
    };
    assert_eq!(here("/s/out/0e744fb2d9d978c94d559c7121c1a5be"), Ok(root));
    let outside = "the current directory `/s/src-v1` is outside the project at `/r`";
    assert_eq!(here("/s/src-v1"), Err(outside.to_owned()));
    let ask = Ask::Metadata {
        selection: Default::default(),
        deps: true,
        at: format!("{{store}}/{tree}"),
    };
    let refused = format!("`cargo metadata` of the tree `{tree}` takes `--no-deps`");
    assert_eq!(answer(&places, &ask, Path::new("/r")), Err(refused));
    // The reachable registry record has the name and version of a member. Only its own source tree can answer.
    let dependency = r#"{"name":"registry-app","class":"normal","target":{"external":{"name":"app","version":"1","source":{"registry":"crates-io"}}}}"#;
    let view = view.replace(
        r#""edition":"2024""#,
        &format!(r#""edition":"2024","deps":[{dependency}]"#),
    );
    let record = concat!(
        r#"{"type":"member","domain":"default","name":"app","deps":["app 1"],"binds":[{"record":"app 1"}]}"#,
        "\n",
        r#"{"type":"record","domain":"default","id":"app 1","name":"app","version":"1.0.0","#,
        r#""source":{"registry":"crates-io"},"checksum":null,"deps":[]}"#,
    );
    let full = read(&format!("{view}{record}\n")).unwrap();
    let ask = Ask::Metadata {
        selection: Default::default(),
        deps: true,
        at: String::new(),
    };
    let lacked = "the view holds no package for `registry-app` of `app`. Run `sr fetch` to acquire its sources";
    assert_eq!(answer(&full, &ask, Path::new("/r")), Err(lacked.to_owned()));
}

/// Contract: a shared view is the view of its text. A text with another `view` record reads again.
/// Catches the last view given for a new text. Oracle: the `root` of the `view` record of each text.
#[test]
fn a_shared_view_is_the_view_of_its_text() {
    let text = |root: &str| format!(r#"{{"type":"view","root":"{root}","store":"/s"}}"#);
    for root in ["/a", "/b", "/a"] {
        assert_eq!(shared(&text(root)).unwrap().root, Path::new(root));
    }
}

/// Contract: served `Cargo.lock` dependencies use Cargo disambiguation. Uses
/// names alone when unique, adds versions for duplicate names, and registry sources for duplicate name-version pairs.
/// A path package has no source. Each registry record has its checksum. Catches over- or under-specified
/// dependencies, unreadable path-package `()` suffixes, and lost checksums. Oracle: `encodable_package_id` and
/// `encode_source` of Cargo (`core/resolver/encode.rs`), applied by hand, and format 4 of `Cargo.lock`.
#[test]
fn a_served_lock_names_each_dependency_as_cargo_does() {
    let view = concat!(
        r#"{"type":"package","name":"app","dir":"","domain":"default","version":"0.1.0"}"#,
        "\n",
        r#"{"type":"member","domain":"default","name":"app","deps":["alpha 1","alpha 2","alpha 2 (path vendor/alpha)"]}"#,
        "\n",
        r#"{"type":"record","domain":"default","id":"alpha 1","name":"alpha","version":"1.0.0","#,
        r#""source":{"registry":"crates-io"},"#,
        r#""checksum":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa1","deps":[]}"#,
        "\n",
        r#"{"type":"record","domain":"default","id":"alpha 2","name":"alpha","version":"2.0.0","#,
        r#""source":{"registry":"crates-io"},"#,
        r#""checksum":"sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa2","deps":[]}"#,
        "\n",
        r#"{"type":"record","domain":"default","id":"alpha 2 (path vendor/alpha)","name":"alpha","version":"2.0.0","#,
        r#""source":{"path":"vendor/alpha"},"checksum":null,"deps":[]}"#,
        "\n",
    );
    let (crates_io, sum) = ("registry+https://github.com/rust-lang/crates.io-index", "a".repeat(63));
    assert_eq!(
        super::lock(&read(view).unwrap(), &HeldLock::default()),
        format!(
            "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\
             \n[[package]]\nname = \"alpha\"\nversion = \"1.0.0\"\nsource = \"{crates_io}\"\nchecksum = \"{sum}1\"\n\
             \n[[package]]\nname = \"alpha\"\nversion = \"2.0.0\"\n\
             \n[[package]]\nname = \"alpha\"\nversion = \"2.0.0\"\nsource = \"{crates_io}\"\nchecksum = \"{sum}2\"\n\
             \n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"alpha 1.0.0\",\n \"alpha 2.0.0\",\n \
             \"alpha 2.0.0 ({crates_io})\",\n]\n"
        )
    );
}

/// Contract: served member `Cargo.toml` files retain declared registry names for
/// dependencies outside crates.io. A root `[patch]` gives such a dependency a path package, so a view holds it before
/// subrosa reads another registry. Catches the dependency served as one of crates.io. Oracle: the `registry` key of the
/// Cargo manifest format, applied by hand.
#[test]
fn a_served_manifest_names_the_registry_of_a_dependency() {
    let view = concat!(
        r#"{"type":"package","name":"app","dir":"","domain":"default","version":"0.1.0","publish":[],"#,
        r#""edition":"2024","deps":[{"name":"internal","class":"normal","#,
        r#""target":{"external":{"name":"internal","version":"^1","source":{"registry":"corp"}}}}]}"#,
        "\n",
    );
    assert_eq!(
        file(&read(view).unwrap(), "Cargo.toml").unwrap(),
        concat!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = false\npublish = false\n",
            "autolib = false\nautobins = false\nautoexamples = false\nautotests = false\nautobenches = false\n",
            "\n[dependencies]\ninternal = { version = \"^1\", registry = \"corp\" }\n",
        )
    );
}

/// Contract: the served and the published `Cargo.toml` list each target that Cargo
/// builds, and no case of a `ui` crate. Cargo has no such target. A fail case is a crate of kind `ui`, which Cargo would
/// take as a test, and a pass case is a test crate with no harness. Catches each case as a `[[test]]` of its path, so
/// `cargo test` of a published package compiles each compile-fail case and fails. Catches a test crate of the package
/// left out with the cases. Oracle: the targets of the Cargo manifest format, written by hand for a library, its test
/// crate `compile_fail`, and the set `macros-ui` with one fail case and one pass case.
#[test]
fn a_ui_case_is_no_target_of_cargo() {
    let view = concat!(
        r#"{"type":"package","name":"macros","dir":"","domain":"default","version":"0.1.0","publish":["crates-io"],"#,
        r#""edition":"2021","crates":["#,
        r#"{"name":"macros","kind":"lib","path":"src/lib.rs","edition":"2021","test":true,"doctest":true,"doc":true,"set":null},"#,
        r#"{"name":"compile_fail","kind":"test","path":"tests/compile_fail.rs","edition":"2021","harness":true,"#,
        r#""test":true,"set":null},"#,
        r#"{"name":"tests/fail/x.rs","kind":"ui","path":"tests/fail/x.rs","edition":"2021","test":true,"#,
        r#""set":"macros-ui"},"#,
        r#"{"name":"tests/pass/y.rs","kind":"test","path":"tests/pass/y.rs","edition":"2021","harness":false,"#,
        r#""test":true,"set":"macros-ui"}]}"#,
        "\n",
    );
    let view = read(view).unwrap();
    let manifest = concat!(
        "[package]\nname = \"macros\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = false\n",
        "publish = [\"crates-io\"]\nautolib = false\nautobins = false\nautoexamples = false\nautotests = false\n",
        "autobenches = false\n",
        "\n[lib]\nname = \"macros\"\npath = \"src/lib.rs\"\ncrate-type = [\"lib\"]\nbench = false\n",
        "\n[[test]]\nname = \"compile_fail\"\npath = \"tests/compile_fail.rs\"\n",
    );
    assert_eq!(file(&view, "Cargo.toml").unwrap(), manifest);
    let files = [
        "src/lib.rs",
        "tests/compile_fail.rs",
        "tests/fail/x.rs",
        "tests/pass/y.rs",
    ];
    let Published {
        manifest: published,
        lock,
    } = published(
        &view,
        &Lock::default(),
        ("macros", "crates-io", ("subrosa.toml", "")),
        (|path| files.contains(&path), None, None),
        (&[], |_: &[&str]| panic!("a library publishes no profile")),
    )
    .unwrap();
    assert_eq!(published, manifest);
    assert_eq!(lock, None);
}

/// Contract: the served `Cargo.toml` of a library of the kinds `cdylib` and `lib` takes `test`
/// and `doctest` from its lib crate, which `sr test` tests. The export and the published manifest write the same text.
/// Catches the flags of the first crate of the name, the `cdylib`, which has no doctests: `doctest = false` and
/// `test = false`, so `cargo test` of an export or of a published crate leaves out the tests that `sr test` runs.
/// Oracle: Cargo by hand: a `[lib]` of `crate-type = ["cdylib", "rlib"]`, as `sr import` reads it, with no `test` or
/// `doctest` key, tests and doctests the library.
#[test]
fn a_library_of_several_kinds_takes_its_flags_from_its_lib_crate() {
    let view = concat!(
        r#"{"type":"package","name":"both","dir":"","domain":"default","publish":[],"edition":"2021","crates":["#,
        r#"{"name":"both","kind":"cdylib","path":"src/lib.rs","edition":"2021","test":false,"doctest":false,"doc":true},"#,
        r#"{"name":"both","kind":"lib","path":"src/lib.rs","edition":"2021","test":true,"doctest":true,"doc":true}]}"#,
        "\n",
    );
    let manifest = concat!(
        "[package]\nname = \"both\"\nedition = \"2021\"\nbuild = false\npublish = false\nautolib = false\n",
        "autobins = false\nautoexamples = false\nautotests = false\nautobenches = false\n",
        "\n[lib]\nname = \"both\"\npath = \"src/lib.rs\"\ncrate-type = [\"cdylib\", \"lib\"]\nbench = false\n",
    );
    assert_eq!(file(&read(view).unwrap(), "Cargo.toml").unwrap(), manifest);
}

/// Contract: a git package has the source that Cargo gives it. Its source ID names the
/// reference in its query, with none for the default branch, and the revision of its tree after `#`. Package IDs omit
/// source revisions. Member dependencies name only references. Served `Cargo.lock` records use source IDs without
/// checksums. The served manifest names the default branch by no key, so Cargo reads it as the default branch. Catches
/// git trees excluding package views, crates.io sources for git trees, and revisions in package IDs. Catches
/// default-branch `?branch=HEAD`, missing git sources in `Cargo.lock`, and `branch = "HEAD"` in the manifest, which
/// Cargo reads as a branch named `HEAD` and cannot find. Oracle: Cargo 3960fa69b by hand:
/// `SourceId::as_url` with its precise revision, the `GitReference::DefaultBranch` that writes no query and that a
/// manifest gives with no key, and the package ID `<source>#<name>@<version>`.
#[test]
fn a_git_package_has_the_source_that_cargo_gives_it() {
    let (url, hex) = ("https://github.com/o/pet", "5aad7164bfc2a58977b103c8ef8fdd7302ed2e9f");
    let data = [
        r#"{"type":"view","root":"/r","store":"/s"}"#.to_owned(),
        concat!(
            r#"{"type":"package","name":"app","dir":"","domain":"default","version":"0.1.0","publish":[],"#,
            r#""edition":"2024","deps":[{"name":"pet","class":"normal","#,
            r#""target":{"external":{"name":"pet","version":null,"source":{"git":"https://github.com/o/pet","#,
            r#""branch":"HEAD"}}}}]}"#
        )
        .to_owned(),
        format!(
            r#"{{"type":"package","name":"pet","dir":"src-v1/git-{}/crates/pet","domain":null,"version":"0.1.0","edition":"2021","tree":true,"metadata":null}}"#,
            hex.get(..32).unwrap()
        ),
        format!(
            r#"{{"type":"member","domain":"default","name":"app","deps":["pet 0.1 (git {url} branch HEAD)"],"binds":[{{"record":"pet 0.1 (git {url} branch HEAD)"}}]}}"#
        ),
        format!(
            r#"{{"type":"record","domain":"default","id":"pet 0.1 (git {url} branch HEAD)","name":"pet","version":"0.1.0","source":{{"git":"{url}","branch":"HEAD"}},"checksum":null,"revision":"sha1:{hex}","deps":[]}}"#
        ),
    ]
    .join("\n");
    let view = read(&data).unwrap();
    let ask = Ask::Metadata {
        selection: Default::default(),
        deps: true,
        at: String::new(),
    };
    let metadata = answer(&view, &ask, Path::new("/r")).unwrap();
    let source = format!("git+{url}#{hex}");
    for part in [
        format!(r#"{{"name":"pet","version":"0.1.0","id":"git+{url}#pet@0.1.0","#),
        format!(r#""source":"{source}","dependencies":[]"#),
        format!(r#"{{"name":"pet","source":"git+{url}","req":"*","#),
    ] {
        assert!(metadata.contains(part.as_str()), "{part}\n{metadata}");
    }
    let lock = super::lock(&view, &HeldLock::default());
    let record = format!("[[package]]\nname = \"pet\"\nversion = \"0.1.0\"\nsource = \"{source}\"\n");
    assert!(lock.ends_with(&record), "{lock}");
    let manifest = file(&view, "Cargo.toml").unwrap();
    let edge = format!("[dependencies]\npet = {{ git = \"{url}\" }}\n");
    assert!(manifest.contains(&edge), "{manifest}");
    // Cargo 1.97.1 encodes the HelixDB binding generator tag in package IDs and format 4 locks.
    let tagged = data
        .replace(r#""branch":"HEAD""#, r#""tag":"v0.7.1+v0.31.0""#)
        .replace("branch HEAD", "tag v0.7.1+v0.31.0");
    let view = read(&tagged).unwrap();
    let metadata = answer(&view, &ask, Path::new("/r")).unwrap();
    let escaped = format!("git+{url}?tag=v0.7.1%2Bv0.31.0");
    assert!(
        metadata.contains(&format!(r#""id":"{escaped}#pet@0.1.0""#)),
        "{metadata}"
    );
    assert!(
        metadata.contains(&format!(r#""source":"git+{url}?tag=v0.7.1+v0.31.0#{hex}""#)),
        "{metadata}"
    );
    let lock = super::lock(&view, &HeldLock::default());
    assert!(lock.contains(&format!("source = \"{escaped}#{hex}\"")), "{lock}");
}

/// Contract: the entry of a dependency on built files has an `artifact` in `cargo metadata`, as with a nightly Cargo.
/// Catches a need that the metadata drops, so that a tool takes the package for a linked library. Oracle: the output of
/// the pinned Cargo with `-Z bindeps` for these entries.
#[test]
fn the_metadata_names_each_built_file_that_a_dependency_needs() {
    let deps = [
        r#"{"name":"kit","class":"normal","target":{"member":"kit"},"artifact":{"kinds":["bin"],"target":"wasm32-unknown-unknown","lib":true}}"#,
        r#"{"name":"native","class":"test","target":{"member":"native"},"artifact":{"kinds":["bin:native","staticlib"],"target":null,"lib":false}}"#,
        r#"{"name":"My-Tool","class":"build","target":{"member":"tool"},"artifact":{"kinds":["bin:Un-Pack"],"target":"target","lib":false}}"#,
    ];
    let view = format!(
        r#"{{"type":"package","name":"app","dir":"app","domain":"default","version":"0.1.0","deps":[{}]}}"#,
        deps.join(",")
    );
    let ask = Ask::Metadata {
        selection: Default::default(),
        deps: false,
        at: String::new(),
    };
    let view = [r#"{"type":"view","root":"/r","store":"/s"}"#, &view].join("\n");
    let metadata = answer(&read(&view).unwrap(), &ask, Path::new("/r")).unwrap();
    for part in [
        r#""artifact":{"kinds":["bin"],"lib":true,"target":"wasm32-unknown-unknown"},"target":null"#,
        r#""artifact":{"kinds":["bin:native","staticlib"],"lib":false,"target":null},"target":null"#,
        r#""artifact":{"kinds":["bin:Un-Pack"],"lib":false,"target":"target"},"target":null"#,
    ] {
        assert!(metadata.contains(part), "{part}\n{metadata}");
    }
}

/// Contract: the published form of a member is the Cargo
/// view of its facts for its registry. A registry edge takes its requirement raised to the lowest version that a
/// solution binds to it: of `default`, and of the `msrv` solution of its `rust-version`. An edge to a member takes the
/// version of the member. An edge to another registry names the index of that registry. A weak feature of an optional
/// edge is `x?/f`. A test edge to a member that publishes stays, as to `fixtures`, unless the member needs the package,
/// as `cycle` does: then the two could never publish one after the other, so the edge goes, with SR4014. A test edge to
/// the private `helper` goes too. The members of the published form are `util` and `fixtures`. The `Cargo.lock` holds
/// the package, each record that `default` binds, and each member as a record of the registry with the checksum of its
/// archive, in format 3 for a `rust-version` below 1.78. The index line of the package names
/// the registry of an edge to another registry as its `Cargo.toml` does, with `sparse+`. The publication keys go into
/// the manifest and into the metadata of a publish: the readme and the license file by their places in the archive,
/// and `[package.metadata]` as TOML, each key that holds no table first, a datetime as a datetime, and no header for a
/// table of tables alone. Catches the written requirement, the `default` record as the bound, `x/f` as written, a
/// registry name, format 4, a test edge left out with no cycle, a test edge kept in a cycle, a cycle with no warning, a
/// need of built files that leaves a test with no word, or that stops a package with no line of its manifest, an
/// index line whose registry no reader of an index knows, a readme by its path in the workspace, and metadata that is
/// dropped or that does not read back. Oracle: the packaging rules and the manifest and lock formats of Cargo,
/// by hand: `1` and 1.2.3 give `1.2.3`, `1` and 1.0.0 stay `1`, `~1` and 1.4.0 give `~1, >=1.4.0`, and an `msrv` record
/// 1.1.0 below a `default` record 1.2.0 gives `1.1.0`. The fields of the metadata of a publish are those of the web API
/// of Cargo.
#[test]
fn the_published_manifest_is_the_cargo_view_of_the_package() {
    let external = |name: &str, requirement: &str, registry: &str| {
        format!(
            r#"{{"name":"{name}","class":"normal","target":{{"external":{{"name":"{name}","version":"{requirement}","source":{{"registry":"{registry}"}}}}}}}}"#
        )
    };
    let optional =
        external("x", "1", "crates-io").replace(r#""class":"normal","#, r#""class":"normal","optional":true,"#);
    let deps = [
        external("one", "1", "crates-io"),
        external("tilde", "~1", "crates-io"),
        external("low", "1", "crates-io"),
        external("internal", "1", "corp"),
        optional,
        r#"{"name":"util","class":"normal","target":{"member":"util"}}"#.to_owned(),
        r#"{"name":"helper","class":"test","target":{"member":"helper"}}"#.to_owned(),
        r#"{"name":"fixtures","class":"test","target":{"member":"fixtures"}}"#.to_owned(),
        r#"{"name":"cycle","class":"test","target":{"member":"cycle"}}"#.to_owned(),
        r#"{"name":"tool","class":"test","target":{"member":"util"},"artifact":{"kinds":["bin"],"target":null,"lib":true}}"#
            .to_owned(),
    ];
    let record = |id: &str, name: &str, version: &str, registry: &str, sum: char| {
        format!(
            r#"{{"type":"record","domain":"default","id":"{id}","name":"{name}","version":"{version}","source":{{"registry":"{registry}"}},"checksum":"sha256:{}","deps":[]}}"#,
            sum.to_string().repeat(64)
        )
    };
    let view = [
        r#"{"type":"view","root":"/r","store":"/s"}"#.to_owned(),
        r#"{"type":"registry","name":"corp","index":"https://corp.test/index"}"#.to_owned(),
        format!(
            r#"{{"type":"package","name":"app","dir":"app","domain":"default","version":"0.1.0","publish":["crates-io"],"edition":"2021","rust-version":"1.70","license":"MIT","description":"An app.","homepage":"https://app.test","documentation":"https://docs.rs/app","keywords":["cli","tool"],"categories":["command-line-utilities"],"readme":"../README.md","license-file":"../LICENSE","metadata":{{"docs":{{"rs":{{"all-features":true,"rustdoc-args":["--cfg","docsrs"]}}}},"release":{{"date":{{"$__toml_private_datetime":"1979-05-27T07:32:00Z"}},"notes":[{{"title":"a"}}],"quote":"say \"hi\""}},"flag":true}},"crates":[{{"name":"app","kind":"lib","path":"src/lib.rs","edition":"2021","test":true,"doctest":true,"doc":true}},{{"name":"app","kind":"bin","path":"src/main.rs","edition":"2021","test":true,"doc":true}},{{"name":"demo","kind":"example","path":"examples/demo.rs","edition":"2021"}}],"deps":[{}],"features":[{{"name":"fast","enables":["x/f"]}}]}}"#,
            deps.join(",")
        ),
        r#"{"type":"package","name":"util","dir":"util","domain":"default","version":"0.3.1","publish":["crates-io"],"edition":"2021"}"#
            .to_owned(),
        r#"{"type":"package","name":"helper","dir":"helper","domain":"default","version":"0.1.0","publish":[],"edition":"2021"}"#
            .to_owned(),
        r#"{"type":"package","name":"fixtures","dir":"fixtures","domain":"default","version":"0.2.0","publish":["crates-io"],"edition":"2021"}"#
            .to_owned(),
        r#"{"type":"package","name":"cycle","dir":"cycle","domain":"default","version":"0.4.0","publish":["crates-io"],"edition":"2021","deps":[{"name":"app","class":"normal","target":{"member":"app"}}]}"#
            .to_owned(),
        concat!(
            r#"{"type":"member","domain":"default","name":"app","deps":["internal 1 (registry corp)","low 1","one 1","#,
            r#""tilde 1","x 1"],"binds":[{"record":"one 1"},{"record":"tilde 1"},{"record":"low 1"},"#,
            r#"{"record":"internal 1 (registry corp)"},{"record":"x 1"},null,null,null,null]}"#
        )
        .to_owned(),
        record("internal 1 (registry corp)", "internal", "1.0.0", "corp", 'a'),
        record("low 1", "low", "1.2.0", "crates-io", 'b'),
        record("one 1", "one", "1.2.3", "crates-io", 'c'),
        record("tilde 1", "tilde", "1.4.0", "crates-io", 'd'),
        record("x 1", "x", "1.0.0", "crates-io", 'e'),
    ];
    let text = view.join("\n") + "\n";
    let view = read(&text).unwrap();
    let package = |identity: &str, version: &str| Package {
        identity: identity.to_owned(),
        version: Version::parse(version).unwrap(),
        pinned: false,
        revision: None,
        dir: None,
        checksum: None,
        publisher: None,
        targets: Vec::new(),
        requires: Vec::new(),
        deps: Vec::new(),
        binds: Vec::new(),
    };
    let lock = Lock {
        packages: vec![
            package("internal 1 (registry corp)", "1.0.0"),
            package("low 1", "1.2.0"),
            package("one 1", "1.2.3"),
            package("tilde 1", "1.4.0"),
            package("x 1", "1.0.0"),
        ],
        solutions: vec![("msrv 1.70.0".to_owned(), vec![package("low 1", "1.1.0")])],
        ..Lock::default()
    };
    let indexed = line(&view, &lock, ("app", "crates-io"), &"0".repeat(64));
    let internal = r#"{"name":"internal","req":"1","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal","registry":"sparse+https://corp.test/index/","package":null}"#;
    assert!(indexed.contains(internal), "{indexed}");
    let metadata = publish_metadata(
        &view,
        &lock,
        ("app", "crates-io"),
        (Some(("README.md", "# App\n")), Some("LICENSE")),
    );
    let listing = concat!(
        r#""authors":[],"description":"An app.","documentation":"https://docs.rs/app","homepage":"https://app.test","#,
        r##""readme":"# App\n","readme_file":"README.md","keywords":["cli","tool"],"##,
        r#""categories":["command-line-utilities"],"license":"MIT","license_file":"LICENSE","repository":null,"#,
    );
    assert!(metadata.contains(listing), "{metadata}");
    let files = ["src/lib.rs", "src/main.rs", "README.md"];
    assert_eq!(needs(&view, "app", "crates-io"), ["util", "fixtures"]);
    let untested: Vec<(&str, String)> = (untested(&view, "app", "crates-io").iter())
        .map(|warning| (warning.code, warning.message.clone()))
        .collect();
    assert_eq!(
        untested,
        [
            ("SR4014", "`app` publishes with no test dependency `cycle`".to_owned()),
            ("SR4011", "`app` publishes with no test dependency `tool`".to_owned()),
        ]
    );
    // The same need of a normal edge stops the package, at the entry of its manifest.
    let native = "[deps]\ntool = { member = \"util\", artifact = \"bin\", lib = true }\n";
    let needed = text.replace(r#""name":"tool","class":"test""#, r#""name":"tool","class":"normal""#);
    let form = ("app", "crates-io", ("app/subrosa.toml", native));
    let none = |_: &[&str]| Ok(String::new());
    let errors = published(
        &read(&needed).unwrap(),
        &lock,
        form,
        (|_| true, None, None),
        (&[], none),
    )
    .unwrap_err();
    let refused: Vec<_> = (errors.iter())
        .map(|error| {
            (
                error.code,
                error.message.as_str(),
                native.get(error.located().unwrap().span.clone()).unwrap(),
            )
        })
        .collect();
    assert_eq!(
        refused,
        [(
            "SR4011",
            "`app` cannot publish its dependency `tool`: it needs built files of its package",
            "{ member = \"util\", artifact = \"bin\", lib = true }"
        )]
    );
    let staged = [
        ("util".to_owned(), "0.3.1".to_owned(), "f".repeat(64)),
        ("fixtures".to_owned(), "0.2.0".to_owned(), "9".repeat(64)),
    ];
    let Published { manifest, lock } = published(
        &view,
        &lock,
        ("app", "crates-io", ("app/subrosa.toml", native)),
        (|path| files.contains(&path), Some("README.md"), Some("LICENSE")),
        (&staged, |locked: &[&str]| {
            let mut locked = locked.to_vec();
            locked.sort_unstable();
            Ok(format!("\n[profile.release]\nlto = true\n# {}\n", locked.join(" ")))
        }),
    )
    .unwrap();
    assert_eq!(
        manifest,
        concat!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\nrust-version = \"1.70\"\n",
            "license = \"MIT\"\ndescription = \"An app.\"\nhomepage = \"https://app.test\"\n",
            "documentation = \"https://docs.rs/app\"\nreadme = \"README.md\"\nlicense-file = \"LICENSE\"\nbuild = false\n",
            "publish = [\"crates-io\"]\nautolib = false\nautobins = false\nautoexamples = false\nautotests = false\n",
            "autobenches = false\nkeywords = [\"cli\", \"tool\"]\ncategories = [\"command-line-utilities\"]\n",
            "\n[package.metadata]\nflag = true\n",
            "\n[package.metadata.docs.rs]\nall-features = true\nrustdoc-args = [\"--cfg\", \"docsrs\"]\n",
            "\n[package.metadata.release]\ndate = 1979-05-27T07:32:00Z\nnotes = [{ title = \"a\" }]\nquote = \"say \\\"hi\\\"\"\n",
            "\n[lib]\nname = \"app\"\npath = \"src/lib.rs\"\ncrate-type = [\"lib\"]\nbench = false\n",
            "\n[[bin]]\nname = \"app\"\npath = \"src/main.rs\"\nbench = false\n",
            "\n[features]\nfast = [\"x?/f\"]\n",
            "\n[dependencies]\n",
            "internal = { version = \"1\", registry-index = \"sparse+https://corp.test/index/\" }\n",
            "low = { version = \"1.1.0\" }\none = { version = \"1.2.3\" }\ntilde = { version = \"~1, >=1.4.0\" }\n",
            "util = { version = \"0.3.1\" }\nx = { version = \"1\", optional = true }\n",
            "\n[dev-dependencies]\nfixtures = { version = \"0.2.0\" }\n",
            "\n[profile.release]\nlto = true\n# app fixtures internal low one tilde util x\n",
        )
    );
    let crates_io = "registry+https://github.com/rust-lang/crates.io-index";
    let entry = |name: &str, version: &str, source: &str, sum: char| {
        format!(
            "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{source}\"\nchecksum = \"{}\"\n",
            sum.to_string().repeat(64)
        )
    };
    assert_eq!(
        lock.unwrap(),
        [
            "# This file is automatically @generated by subrosa.\n# It is not intended for manual editing.\nversion = 3\n"
                .to_owned(),
            "\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"fixtures\",\n \"internal\",\n \
             \"low\",\n \"one\",\n \"tilde\",\n \"util\",\n \"x\",\n]\n"
                .to_owned(),
            entry("fixtures", "0.2.0", crates_io, '9'),
            entry("internal", "1.0.0", "sparse+https://corp.test/index/", 'a'),
            entry("low", "1.2.0", crates_io, 'b'),
            entry("one", "1.2.3", crates_io, 'c'),
            entry("tilde", "1.4.0", crates_io, 'd'),
            entry("util", "0.3.1", crates_io, 'f'),
            entry("x", "1.0.0", crates_io, 'e'),
        ]
        .concat()
    );
}
