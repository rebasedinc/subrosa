//! The acquisition of git trees through its production entry point, `Sources::acquire`, against
//! repositories that each test makes through `file://`. No test uses the network.

use std::{fs, sync::Arc};

use super::Sources;
use crate::{
    store::Store,
    sys::net::client::{Config, Net},
    vcs::{
        Reference, Revision,
        tests::{Scratch, traced},
    },
};

/// The sources of the store of `scratch`, whose git processes take the environment of the scratch.
fn sources(scratch: &Scratch) -> Sources {
    Sources::new(
        Arc::new(Net::new(Config::default())),
        scratch.0.join("store"),
        scratch.env(),
    )
}

/// The count of git processes of `processes`.
fn git(processes: &[String]) -> usize {
    processes.iter().filter(|name| name.starts_with("git")).count()
}

/// Contract (and A package in a subdirectory): a cold source publishes its
/// revision tree. The submodule appears under its gitlink path. The receipt holds a package index and each
/// directory's digest. The index takes the walk of Cargo: no virtual manifest, no directory whose name starts with
/// `.`, and no `target` beside a manifest. A `target` with no manifest beside it holds packages. A file at the top
/// other than `Cargo.toml` is no manifest. Cold acquisition uses at most four git processes for the source and four
/// for its submodule. Probes `git --version` once, and `git --exec-path` once on Windows. Its revision then starts no
/// process. A branch or an annotated tag on a cache that exists starts one `ls-remote`. Catches empty submodules and
/// relative `.gitmodules` URLs resolved against incorrect origins. Catches virtual manifests, hidden directories,
/// `target` beside a manifest, and other top files in package indexes. Catches each `target` left out of the index.
/// Also catches directory digests that disagree with their files, receipts without indexes, and git processes for
/// stored trees. Catches a tag fetched in place of its resolve, which takes the tag object for a revision that the
/// store lacks. Oracle: committed fixture bytes, `Store::tree` walks of each published directory, and trace spans in
/// category `process`.
#[test]
fn a_cold_source_publishes_its_tree_with_its_submodule_and_its_index() {
    let scratch = Scratch::new();
    let sub = scratch.repository("sub", &[("lib.c", b"int x;\n")], &[], &[]);
    let modules = b"[submodule \"vendor/sub\"]\n\tpath = vendor/sub\n\turl = ../sub\n";
    let up = scratch.repository(
        "up",
        &[
            ("Cargo.toml", b"[workspace]\nmembers = [\"crates/*\"]\n"),
            ("Cargo.toml.orig", b"[package]\nname = \"orig\"\n"),
            ("crates/a/Cargo.toml", b"[package]\nname = \"a\"\nversion = \"0.1.0\"\n"),
            ("crates/a/src/lib.rs", b"pub fn a() {}\n"),
            ("crates/a/target/d/Cargo.toml", b"[package]\nname = \"d\"\n"),
            ("crates/b/Cargo.toml", b"[package]\nname = \"b\"\nversion = \"0.2.0\"\n"),
            (
                "crates/target/e/Cargo.toml",
                b"[package]\nname = \"e\"\nversion = \"0.3.0\"\n",
            ),
            (".hidden/c/Cargo.toml", b"[package]\nname = \"c\"\n"),
            (".gitmodules", modules),
        ],
        &[],
        &[("vendor/sub", "160000", sub.as_bytes())],
    );
    let revision = Revision::of_hex(&up).unwrap();
    let sources = sources(&scratch);
    let origin = scratch.origin("up");
    let (acquired, processes) = traced(&scratch, async |context| {
        sources
            .acquire(context, &origin, &Reference::Branch("main".into()))
            .await
            .unwrap()
    });
    assert_eq!(acquired.revision, revision);
    // The probe of `git --version`, and on Windows the probe of `git --exec-path`, which names the git behind the
    // launcher of Git for Windows.
    let probes = if cfg!(windows) { 2 } else { 1 };
    assert_eq!(
        git(&processes),
        8 + probes,
        "4 for the source, 4 for its submodule, and the probes: {processes:?}"
    );
    let store = Store::new(scratch.0.join("store"));
    let tree = store.path(&acquired.dir);
    assert_eq!(fs::read(tree.join("crates/a/src/lib.rs")).unwrap(), b"pub fn a() {}\n");
    assert_eq!(fs::read(tree.join("vendor/sub/lib.c")).unwrap(), b"int x;\n");
    let index: Vec<(&str, &str)> = (acquired.receipt.packages.iter())
        .map(|(name, dir, _)| (name.as_str(), dir.as_str()))
        .collect();
    assert_eq!(index, [("a", "crates/a"), ("b", "crates/b"), ("e", "crates/target/e")]);
    let walked = |dir: &str| store.tree(&format!("{}/{dir}", acquired.dir)).unwrap();
    assert_eq!(acquired.receipt.tree, store.tree(&acquired.dir).unwrap());
    for (_, dir, digest) in &acquired.receipt.packages {
        assert_eq!(*digest, walked(dir), "{dir}");
    }
    let sub_origin = scratch.origin("sub");
    assert_eq!(
        acquired.receipt.submodules,
        [(
            "vendor/sub".to_owned(),
            (sub_origin.canonical().to_owned(), format!("sha1:{sub}")),
            walked("vendor/sub")
        )]
    );
    assert_eq!(store.read_git_receipt(&acquired.dir).as_ref(), Some(&acquired.receipt));
    let (again, processes) = traced(&scratch, async |context| {
        let pinned = sources
            .acquire(context, &origin, &Reference::Revision(revision))
            .await
            .unwrap();
        let branch = sources
            .acquire(context, &origin, &Reference::Branch("main".into()))
            .await
            .unwrap();
        (pinned.receipt, branch.dir)
    });
    assert_eq!(again, (acquired.receipt.clone(), acquired.dir.clone()));
    assert_eq!(git(&processes), 1, "one ls-remote for the branch: {processes:?}");
    // An annotated tag names a tag object, which the resolve peels to the commit of the stored tree.
    scratch.run(&scratch.0.join("up"), &["tag", "-a", "v1", "-m", "v1"], b"");
    let (tagged, processes) = traced(&scratch, async |context| {
        sources
            .acquire(context, &origin, &Reference::Tag("v1".into()))
            .await
            .unwrap()
    });
    assert_eq!(tagged.revision, revision);
    assert_eq!(git(&processes), 1, "one ls-remote for the tag: {processes:?}");
}

/// Contract: a component naming
/// `.git` on any host causes SR8008. A `.gitmodules` submodule with a `file` URL causes SR8004 before fetching.
/// Exhausted input capacity causes SR0012. None publishes a tree. Catches accepted `.GIT` or HFS+ forms of `.git`
/// that git checkout refuses. Catches repository-specified `file` submodules that could read local repositories, and
/// exhaustion reported as a failed write. Oracle: the rules of `verify_path` of git (`is_ntfs_dotgit`,
/// `is_hfs_dotgit`), the URL policy of git sources, and the input-class limit.
#[test]
fn a_tree_that_names_git_or_a_file_submodule_publishes_nothing() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("up");
    let plain = scratch.repository("up", &[("a", b"1")], &[], &[]);
    let object = scratch.run(&dir, &["hash-object", "-w", "--stdin"], b"[core]\n");
    let mut revisions = Vec::new();
    for name in [".GIT", ".g\u{200c}it", "GIT~1"] {
        let inner = scratch.run(&dir, &["mktree"], format!("100644 blob {object}\tconfig\n").as_bytes());
        let tree = scratch.run(&dir, &["mktree"], format!("040000 tree {inner}\t{name}\n").as_bytes());
        revisions.push(scratch.run(&dir, &["commit-tree", &tree, "-m", name], b""));
    }
    let sub = scratch.repository("sub", &[("x", b"1")], &[], &[]);
    let modules = b"[submodule \"s\"]\n\tpath = s\n\turl = file:///etc\n";
    let with_file = scratch.repository(
        "up",
        &[(".gitmodules", modules)],
        &[],
        &[("s", "160000", sub.as_bytes())],
    );
    let sources = sources(&scratch);
    let origin = scratch.origin("up");
    let (codes, _) = traced(&scratch, async |context| {
        let mut codes = Vec::new();
        let want = |revision: &str| Reference::Revision(Revision::of_hex(revision).unwrap());
        for revision in revisions.iter().chain([&with_file]) {
            codes.push(
                sources
                    .acquire(context, &origin, &want(revision))
                    .await
                    .unwrap_err()
                    .code,
            );
        }
        // The writer of a tree takes more than the 32 KiB that the input class has left.
        let _pressure = context.buffers().reserve((512 << 20) - (32 << 10)).unwrap();
        codes.push(sources.acquire(context, &origin, &want(&plain)).await.unwrap_err().code);
        codes
    });
    assert_eq!(codes, ["SR8008", "SR8008", "SR8008", "SR8004", "SR0012"]);
    let trees = (fs::read_dir(scratch.0.join("store/src-v1")).unwrap().flatten())
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .count();
    assert_eq!(trees, 0, "no tree and no temporary directory stays");
}

/// Contract: offline acquisition returns stored revision trees with receipts without git
/// processes. Other acquisitions make no requests or git processes. They return SR7007, including branches unpinned
/// by a lock, and the error names the origin and the reference that the store lacks. Catches an offline run that
/// starts git, which reaches the network, and an offline run that refuses a tree that the store holds. Catches an
/// error that names no reference. Oracle: the spans of the category `process` of the trace, the store that a run with
/// the network filled, and the references of the test.
#[test]
fn offline_a_held_revision_is_its_tree_and_each_other_source_is_sr7007() {
    let scratch = Scratch::new();
    let held = scratch.repository("up", &[("a", b"1")], &[], &[]);
    let other = scratch.repository("up", &[("a", b"2")], &[], &[]);
    let origin = scratch.origin("up");
    let revision = |hex: &str| Reference::Revision(Revision::of_hex(hex).unwrap());
    let online = sources(&scratch);
    traced(&scratch, async |context| {
        online.acquire(context, &origin, &revision(&held)).await.unwrap()
    });
    let offline = Config {
        offline: true,
        ..Config::default()
    };
    let offline = Sources::new(Arc::new(Net::new(offline)), scratch.0.join("store"), scratch.env());
    let ((tree, codes), processes) = traced(&scratch, async |context| {
        let tree = offline.acquire(context, &origin, &revision(&held)).await.unwrap();
        let mut codes = Vec::new();
        for want in [revision(&other), Reference::Branch("main".into())] {
            let error = offline.acquire(context, &origin, &want).await.unwrap_err();
            codes.push((error.code, error.message.clone()));
        }
        (tree, codes)
    });
    assert_eq!(tree.revision, Revision::of_hex(&held).unwrap());
    let lacks = |reference: &str| {
        let message = format!(
            "the git source `{}` at {reference} is not in the store, and subrosa runs offline",
            origin.url()
        );
        ("SR7007", message)
    };
    assert_eq!(
        codes,
        [lacks(&format!("the revision `{other}`")), lacks("the branch `main`")]
    );
    assert_eq!(git(&processes), 0, "{processes:?}");
}

/// Contract: a `rev` under `refs/` is a name, and a branch other than `HEAD` is itself, never the
/// default branch. Catches a `refs/` name read as a short revision (SR1003), and a branch read as the default branch.
/// Oracle: the reference forms of git sources, by hand.
#[test]
fn a_named_rev_and_a_branch_keep_their_kind() {
    use crate::project::GitRef;
    let cases = [
        (
            GitRef::Rev("refs/pull/1/head".into()),
            Reference::Named("refs/pull/1/head".into()),
        ),
        (GitRef::Branch("next".into()), Reference::Branch("next".into())),
    ];
    for (reference, expected) in cases {
        assert_eq!(super::reference(&reference).ok(), Some(expected), "{reference:?}");
    }
}

/// Contract: the cache of an origin is the one of its object format. A SHA-256
/// revision fetches into the cache of SHA-256, and its tree publishes. Catches a SHA-256 revision that takes the cache
/// of SHA-1, which an `ls-remote` or a short revision can make in the SHA-1 format. Oracle: the cache name of a
/// git source, which the object format and the canonical origin give.
#[test]
fn a_sha256_revision_takes_the_cache_of_its_format() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("up");
    fs::create_dir_all(&dir).unwrap();
    scratch.run(&dir, &["init", "-q", "--object-format=sha256"], b"");
    let hex = scratch.repository("up", &[("a", b"1")], &[], &[]);
    let revision = Revision::of_hex(&hex).unwrap();
    let origin = scratch.origin("up");
    let sources = sources(&scratch);
    let (tree, _) = traced(&scratch, async |context| {
        sources
            .acquire(context, &origin, &Reference::Revision(revision))
            .await
            .unwrap()
    });
    let store = Store::new(scratch.0.join("store"));
    assert_eq!(fs::read(store.path(&tree.dir).join("a")).unwrap(), b"1");
    let cache = |format: &str| store.git_cache(format, origin.canonical());
    assert_eq!(
        (cache("sha256").join("HEAD").is_file(), cache("sha1").exists()),
        (true, false)
    );
}

/// Contract: an acquisition checks the store again once it holds the lock of the
/// cache. A tree that another process published during the wait starts no fetch. Catches a fetch before that check,
/// which starts git for a tree that the store holds. Oracle: the spans of the category `process` of the trace, and the
/// receipt that the other process wrote.
#[test]
fn a_tree_published_during_the_wait_for_the_cache_starts_no_fetch() {
    use crate::sys::rt::Runtime;

    let scratch = Scratch::new();
    let hex = scratch.repository("up", &[("a", b"1")], &[], &[]);
    let revision = Revision::of_hex(&hex).unwrap();
    let origin = scratch.origin("up");
    let store = Store::new(scratch.0.join("store"));
    let cache = store.git_cache("sha1", origin.canonical());
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let lock = crate::sys::fs::lock_file(std::path::Path::new(&format!("{}.lock", cache.display()))).unwrap();
    let copy = scratch.0.join("copy");
    fs::create_dir_all(&copy).unwrap();
    fs::write(copy.join("a"), b"1").unwrap();
    let sources = sources(&scratch);
    let ((tree, published), processes) = traced(&scratch, async |context| {
        // Another process holds the lock of the cache, publishes the tree from a copy of its files, then lets go.
        let (held, from, at) = (store.clone(), copy.clone(), origin.clone());
        let other = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let published = Runtime::new()
                .unwrap()
                .run(async |context| super::copied(context, &held, &from, (&at, revision)).await.unwrap());
            drop(lock);
            published
        });
        let tree = sources
            .acquire(context, &origin, &Reference::Revision(revision))
            .await
            .unwrap();
        (tree, other.join().unwrap())
    });
    assert_eq!(tree.receipt, published.receipt);
    let probes = if cfg!(windows) { 2 } else { 1 };
    assert_eq!(git(&processes), probes, "the probes alone: {processes:?}");
}

/// Contract: a vendored git tree goes into the store through the writer of each git tree, which
/// takes no name and no link target that is not UTF-8, so the tree is SR8008, which names the entry. Catches the lossy
/// name of a file, which names no file and fails with SR5002, and a link whose lossy target names another file.
/// Oracle: the rules of the writer, by hand. APFS takes a link target that is not UTF-8 and refuses such a name with
/// error 92 (`EILSEQ`), so macOS runs the link alone. Windows makes no link without a privilege, so it runs the name
/// alone, which the Windows lane proves.
#[test]
fn a_vendored_tree_with_a_name_that_is_not_utf8_is_sr8008() {
    use crate::sys::rt::Runtime;

    #[cfg(unix)]
    let odd: std::ffi::OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);
    #[cfg(windows)]
    let odd: std::ffi::OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0xd800]);
    let scratch = Scratch::new();
    let (origin, revision) = (scratch.origin("up"), Revision::of_hex(&"1".repeat(40)).unwrap());
    let store = Store::new(scratch.0.join("store"));
    let refused = |from: &std::path::Path| {
        let copied = Runtime::new()
            .unwrap()
            .run(async |context| super::copied(context, &store, from, (&origin, revision)).await);
        let refused = copied.map(drop).unwrap_err();
        (refused.code, refused.message.clone())
    };
    let message = |entry: &str| {
        let (url, hex) = (origin.url(), revision.hex());
        (
            "SR8008",
            format!("the tree of `{url}` at `{hex}` is refused: the entry {entry}"),
        )
    };
    #[cfg(unix)]
    {
        let linked = scratch.0.join("linked");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(&odd, linked.join("l")).unwrap();
        assert_eq!(refused(&linked), message("`l` links to a name that is not UTF-8"));
    }
    let named = scratch.0.join("named");
    fs::create_dir_all(&named).unwrap();
    let made = fs::write(named.join(&odd), b"1");
    if cfg!(target_os = "macos") {
        assert_eq!(
            made.unwrap_err().raw_os_error(),
            Some(92),
            "APFS refuses each name that is not UTF-8"
        );
        return;
    }
    made.unwrap();
    assert_eq!(refused(&named), message("`\u{FFFD}` has a name that is not UTF-8"));
}
