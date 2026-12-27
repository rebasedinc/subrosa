//! The contract suite of the VCS seam: each operation against repositories that each test
//! makes through `file://`, which a user may write. No test uses the network. Each subrosa git process uses a test home,
//! so tests never read user configuration. Hostile test configuration proves the overrides.

use std::{
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use super::{
    Author, Batch, Entry, Fed, Git, Kind, Listed, Origin, Reference, Revision, expand, fetch, github, listing, modules,
    resolve, tree,
};
use crate::{
    diagnostic::Diagnostic,
    sys::{
        net::client::{Config, Net},
        rt::{Context, Runtime},
    },
};

/// The git of the machine of the test: the first `git` on `PATH`.
pub(crate) fn program() -> PathBuf {
    crate::sys::process::found("git").expect("a git on PATH")
}

/// A directory under the system temp directory, removed on drop, with a home whose configuration the test writes.
pub(crate) struct Scratch(pub(crate) crate::scratch::Scratch);

impl Scratch {
    pub(crate) fn new() -> Self {
        let dir = crate::scratch::Scratch::new("vcs").unwrap();
        fs::create_dir_all(dir.join("home")).unwrap();
        Self(dir)
    }

    /// Process environments use test variables without git variables and the scratch home. Prevents user or system
    /// configuration reads.
    pub(crate) fn env(&self) -> Vec<(OsString, OsString)> {
        let home = self.0.join("home");
        let mut env: Vec<(OsString, OsString)> = (std::env::vars_os())
            .filter(|(name, _)| !name.to_string_lossy().to_ascii_uppercase().starts_with("GIT_"))
            .filter(|(name, _)| !matches!(name.to_str(), Some("HOME" | "USERPROFILE" | "XDG_CONFIG_HOME")))
            .collect();
        env.extend([
            ("HOME".into(), home.clone().into()),
            ("USERPROFILE".into(), home.clone().into()),
            ("XDG_CONFIG_HOME".into(), home.join(".config").into()),
            ("GIT_CONFIG_GLOBAL".into(), home.join(".gitconfig").into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ]);
        env
    }

    /// The git of subrosa, with the environment of the scratch.
    pub(crate) fn git(&self) -> Git {
        let version = Command::new(program()).arg("--version").output().unwrap();
        Git::new(program(), &String::from_utf8_lossy(&version.stdout), self.env()).unwrap()
    }

    /// Runs test git in `dir` with stdin `input` for a test repository. Uses no user configuration or subrosa overrides.
    /// Its standard output, trimmed.
    pub(crate) fn run(&self, dir: &Path, args: &[&str], input: &[u8]) -> String {
        let mut child = Command::new(program())
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .env_clear()
            .envs(self.env())
            // git before 2.32 reads no `GIT_CONFIG_GLOBAL`, so a home with no configuration hides that of the user.
            .env("GIT_CONFIG_GLOBAL", self.0.join("none"))
            .env("HOME", self.0.join("none"))
            .env("XDG_CONFIG_HOME", self.0.join("none"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        // Git answers while it reads, so a long input needs a reader at the same time.
        let out = std::thread::scope(|scope| {
            scope.spawn(move || stdin.write_all(input).unwrap());
            child.wait_with_output().unwrap()
        });
        assert!(out.status.success(), "git {args:?} failed");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// Test repository `name` with one commit. `files` supplies paths and bytes. `extra` supplies paths, modes, and
    /// blob bytes or gitlink revisions. Each path of `executable` takes the mode `100755`. Its revision.
    pub(crate) fn repository(
        &self,
        name: &str,
        files: &[(&str, &[u8])],
        executable: &[&str],
        extra: &[(&str, &str, &[u8])],
    ) -> String {
        let dir = self.0.join(name);
        fs::create_dir_all(&dir).unwrap();
        if !dir.join(".git").exists() {
            self.run(&dir, &["init", "-q"], b"");
        }
        for (path, bytes) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        self.run(&dir, &["add", "-A"], b"");
        for path in executable {
            self.run(&dir, &["update-index", "--chmod=+x", path], b"");
        }
        for (path, mode, bytes) in extra {
            let object = match *mode {
                "160000" => String::from_utf8(bytes.to_vec()).unwrap(),
                _ => self.run(&dir, &["hash-object", "-w", "--stdin"], bytes),
            };
            self.run(
                &dir,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("{mode},{object},{path}"),
                ],
                b"",
            );
        }
        self.run(&dir, &["commit", "-q", "--allow-empty", "-m", name], b"");
        self.run(&dir, &["rev-parse", "HEAD"], b"")
    }

    /// The `file://` origin of the repository `name`.
    pub(crate) fn origin(&self, name: &str) -> Origin {
        let path = self.0.join(name).display().to_string().replace('\\', "/");
        let path = if path.starts_with('/') {
            path
        } else {
            format!("/{path}")
        };
        Origin::parse(&format!("file://{path}"), Author::User).unwrap()
    }

    /// The cache `name` of the store of the scratch.
    pub(crate) fn cache(&self, name: &str) -> PathBuf {
        self.0.join("store").join("git-v1").join(name)
    }
}

/// Runs `work` on a runtime with a trace, and gives its value and the name of each process that it started.
pub(crate) fn traced<T: Send>(scratch: &Scratch, work: impl AsyncFnOnce(&Context) -> T + Send) -> (T, Vec<String>) {
    let trace = scratch.0.join("trace.json");
    let value = Runtime::new().unwrap().run(async |context| {
        context.start_trace(&trace).unwrap();
        let value = work(context).await;
        assert!(context.end_trace().is_none());
        value
    });
    let events = crate::sys::rt::tests::spans(&fs::read(&trace).unwrap());
    let processes = (events.into_iter().filter(|event| event.category == "process"))
        .map(|event| event.name)
        .collect();
    (value, processes)
}

/// The code of a failed operation.
fn code<T: std::fmt::Debug>(result: Result<T, Diagnostic>) -> &'static str {
    result.unwrap_err().code
}

/// The entries that a sink of the test keeps: a path, a kind, and bytes.
type Kept = Vec<(String, &'static str, Vec<u8>)>;

/// The sink of the test: each entry as `(path, kind, bytes)`, with the bytes of a file appended as they come.
fn keep(kept: &mut Kept, entry: Entry<'_>) -> Result<(), ()> {
    let text = |path: &[u8]| String::from_utf8_lossy(path).into_owned();
    match entry {
        Entry::File { path, executable, .. } => {
            kept.push((text(path), if executable { "exec" } else { "file" }, Vec::new()))
        }
        Entry::Data(bytes) => kept.last_mut().unwrap().2.extend_from_slice(bytes),
        Entry::Symlink { path, target } => kept.push((text(path), "link", target.to_vec())),
        Entry::Gitlink { path, revision } => kept.push((text(path), "gitlink", revision.hex().into_bytes())),
    }
    Ok(())
}

/// Contract: cold sources fetch shallowly and stream entries in tree order with
/// exact modes and bytes. Uses at most four git processes, regardless of file count. A gitlink keeps its revision,
/// and `.gitmodules` names it. An LFS pointer stays a pointer. No hook, no fsmonitor, and no filter of the
/// configuration of the user runs. Catches full-history fetches, lost executable bits, links written as files, and
/// truncation at 64 KiB chunks. Catches incorrect entry order, lost gitlinks or submodules, and per-file processes.
/// Catches filters replacing pointers with objects. Catches missing `core.hooksPath` overrides that run user
/// `reference-transaction` hooks during `init` and `fetch`. Oracle: the bytes that the test commits, `git rev-parse
/// HEAD` of the repository, and the order of `git ls-tree`, which sorts by path. Each marker is a file that a program
/// of the configuration writes when it runs.
#[test]
fn a_cold_source_streams_its_tree_with_no_program_of_the_user() {
    let scratch = Scratch::new();
    let home = scratch.0.join("home");
    let markers = scratch.0.join("markers");
    fs::create_dir_all(home.join("hooks")).unwrap();
    fs::create_dir_all(&markers).unwrap();
    let mark = |name: &str| format!("#!/bin/sh\ntouch '{}'\ncat >/dev/null\n", markers.join(name).display());
    for (file, text) in [
        ("hooks/reference-transaction", mark("hook")),
        ("fsmonitor", mark("fsmonitor")),
        ("smudge", mark("smudge")),
    ] {
        fs::write(home.join(file), text).unwrap();
        #[cfg(unix)]
        fs::set_permissions(home.join(file), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    let config = format!(
        "[core]\n\thooksPath = {}\n\tfsmonitor = {}\n[filter \"x\"]\n\tsmudge = {}\n\tclean = cat\n\
         [protocol]\n\tallow = always\n",
        home.join("hooks").display(),
        home.join("fsmonitor").display(),
        home.join("smudge").display()
    );
    fs::write(home.join(".gitconfig"), config.replace('\\', "/")).unwrap();
    let pointer = b"version https://git-lfs.github.com/spec/v1\noid sha256:4d7a\nsize 12345\n";
    let large: Vec<u8> = (0..(1 << 20) + 17).map(|at: u32| (at % 253) as u8).collect();
    let submodule = "0123456789abcdef0123456789abcdef01234567";
    let modules = b"[submodule \"s\"]\n\tpath = sub\n\turl = ../sub.git\n";
    // A parent commit, which a fetch of depth 1 leaves out.
    scratch.repository("up", &[("a.txt", b"first\n")], &[], &[]);
    let revision = scratch.repository(
        "up",
        &[
            ("a.txt", b"alpha\n"),
            ("bin/run.sh", b"#!/bin/sh\n"),
            ("big.bin", pointer),
            ("large.dat", &large),
            (".gitattributes", b"*.bin filter=x\n"),
            (".gitmodules", modules),
        ],
        &["bin/run.sh"],
        &[("link", "120000", b"a.txt"), ("sub", "160000", submodule.as_bytes())],
    );
    let revision = Revision::of_hex(&revision).unwrap();
    let (origin, cache, git) = (scratch.origin("up"), scratch.cache("up"), scratch.git());
    let (streamed, processes) = traced(&scratch, async |context| {
        let fetched = fetch(context, &git, &cache, &origin, &Reference::Revision(revision))
            .await
            .unwrap();
        tree(context, &git, &cache, &origin, &fetched, Kept::new(), keep)
            .await
            .unwrap()
    });
    assert_eq!(streamed.revision, revision);
    let expected: Kept = vec![
        (".gitattributes".into(), "file", b"*.bin filter=x\n".to_vec()),
        (".gitmodules".into(), "file", modules.to_vec()),
        ("a.txt".into(), "file", b"alpha\n".to_vec()),
        ("big.bin".into(), "file", pointer.to_vec()),
        ("bin/run.sh".into(), "exec", b"#!/bin/sh\n".to_vec()),
        ("large.dat".into(), "file", large),
        ("link".into(), "link", b"a.txt".to_vec()),
        ("sub".into(), "gitlink", submodule.as_bytes().to_vec()),
    ];
    assert_eq!(streamed.writer, expected);
    let submodules: Vec<(String, String, String)> = (streamed.submodules.iter())
        .map(|module| (module.path.clone(), module.url.clone(), module.revision.hex()))
        .collect();
    assert_eq!(
        submodules,
        [("sub".to_owned(), "../sub.git".to_owned(), submodule.to_owned())]
    );
    let git_processes = processes.iter().filter(|name| name.starts_with("git")).count();
    assert_eq!(git_processes, 4, "init, fetch, ls-tree, and cat-file: {processes:?}");
    let ran: Vec<_> = fs::read_dir(&markers)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(ran.is_empty(), "programs of the user ran: {ran:?}");
    let depth = scratch.run(&cache, &["--git-dir=.", "rev-list", "--count", &revision.hex()], b"");
    assert_eq!(depth, "1", "a fetch of depth 1");
}

/// Contract: `ls-remote` and reference fetches resolve every reference kind to its
/// commit. Covers branches, annotated and lightweight tags, `HEAD`, `refs/` names, and full revisions. A missing
/// branch is SR8006 for both. A short revision that only a tag object starts with is SR8006. A new cache of a SHA-256
/// origin takes its format, and an existing SHA-1 cache does not. Another failure is SR8005 with the lines of git.
/// Catches tag objects treated as targets, refs read from other lines, overwritten cached refs, and missing branches
/// reported as git failures. Catches a peeled commit taken for a short tag object, a lost SHA-256 remake, a removed
/// cache, and dropped lines of git. Oracle: `git rev-parse <reference>^{commit}` of the repository, and the path
/// that git names for a missing repository.
#[test]
fn each_reference_gives_its_commit() {
    let scratch = Scratch::new();
    let first = scratch.repository("up", &[("a", b"1")], &[], &[]);
    let dir = scratch.0.join("up");
    scratch.run(&dir, &["tag", "-a", "-m", "annotated", "v1"], b"");
    scratch.run(&dir, &["branch", "old"], b"");
    let second = scratch.repository("up", &[("a", b"2")], &[], &[]);
    scratch.run(&dir, &["tag", "light"], b"");
    scratch.run(&dir, &["update-ref", "refs/pull/1/head", &first], b"");
    let references = [
        (Reference::Branch("old".into()), &first),
        (Reference::Branch("main".into()), &second),
        (Reference::Tag("v1".into()), &first),
        (Reference::Tag("light".into()), &second),
        (Reference::Head, &second),
        (Reference::Named("refs/pull/1/head".into()), &first),
        (Reference::Revision(Revision::of_hex(&first).unwrap()), &first),
    ];
    let tag = scratch.run(&dir, &["rev-parse", "v1"], b"");
    fs::create_dir_all(scratch.0.join("up256")).unwrap();
    scratch.run(&scratch.0.join("up256"), &["init", "-q", "--object-format=sha256"], b"");
    let sha256 = scratch.repository("up256", &[("a", b"3")], &[], &[]);
    let (origin, cache, git) = (scratch.origin("up"), scratch.cache("up"), scratch.git());
    let (up256, gone) = (scratch.origin("up256"), scratch.origin("no-such-repository"));
    let net = Net::new(Config::default());
    let ((resolved, fetched, missing, others), _) = traced(&scratch, async |context| {
        let (mut resolved, mut fetched) = (Vec::new(), Vec::new());
        for (reference, _) in &references {
            resolved.push(
                resolve(context, (&git, &net), &cache, &origin, reference)
                    .await
                    .unwrap()
                    .hex(),
            );
            let object = fetch(context, &git, &cache, &origin, reference).await.unwrap();
            let streamed = tree(context, &git, &cache, &origin, &object, Kept::new(), keep)
                .await
                .unwrap();
            fetched.push(streamed.revision.hex());
        }
        let missing = Reference::Branch("missing".into());
        let missing = (
            code(resolve(context, (&git, &net), &cache, &origin, &missing).await),
            code(fetch(context, &git, &cache, &origin, &missing).await),
        );
        // The prefix of a tag object names no commit that starts with it. A new cache takes the format of a SHA-256
        // origin, and the SHA-1 cache of `up` keeps its own. A fetch from no repository names the lines of git.
        let others = (
            code(expand(context, (&git, &net), &cache, &origin, tag.get(..12).unwrap()).await),
            fetch(context, &git, &scratch.cache("up256"), &up256, &Reference::Head)
                .await
                .map(|revision| revision.hex()),
            code(fetch(context, &git, &cache, &up256, &Reference::Head).await),
            fetch(context, &git, &scratch.cache("gone"), &gone, &Reference::Head)
                .await
                .unwrap_err(),
        );
        (resolved, fetched, missing, others)
    });
    let expected: Vec<String> = references.iter().map(|(_, revision)| (*revision).clone()).collect();
    assert_eq!(resolved, expected, "through ls-remote");
    assert_eq!(fetched, expected, "through a fetch of the reference");
    assert_eq!(missing, ("SR8006", "SR8006"));
    let (expanded, made, kept, failed) = others;
    assert_eq!(
        (expanded, made.unwrap(), kept, failed.code),
        ("SR8006", sha256, "SR8005", "SR8005")
    );
    let named = |note: &String| note.starts_with("git: ") && note.contains("no-such-repository");
    assert!(failed.notes.iter().any(named), "{:?}", failed.notes);
}

/// Contract: a second revision shares its origin's cache with the first. Missing revisions cause
/// SR8006 after fetching all branches and tags. Existing caches require three processes. Catches second fetches
/// replacing caches, lost revision refs, missing fallbacks, and missing revisions reported as git failures. Oracle:
/// `git show-ref` of the cache, and a revision of 40 hex digits that no repository of the test holds.
#[test]
fn a_cache_keeps_each_revision_and_a_missing_one_is_not_found() {
    let scratch = Scratch::new();
    let first = scratch.repository("up", &[("a", b"1")], &[], &[]);
    let second = scratch.repository("up", &[("a", b"2")], &[], &[]);
    let (origin, cache, git) = (scratch.origin("up"), scratch.cache("up"), scratch.git());
    let missing = Revision::of_hex("0123456789abcdef0123456789abcdef01234567").unwrap();
    let ((first_tree, second_tree), _) = traced(&scratch, async |context| {
        let mut trees = Vec::new();
        for revision in [&first, &second] {
            let revision = Revision::of_hex(revision).unwrap();
            fetch(context, &git, &cache, &origin, &Reference::Revision(revision))
                .await
                .unwrap();
            trees.push(
                tree(context, &git, &cache, &origin, &revision, Kept::new(), keep)
                    .await
                    .unwrap()
                    .writer,
            );
        }
        (trees.remove(0), trees.remove(0))
    });
    assert_eq!(first_tree, [("a".to_owned(), "file", b"1".to_vec())]);
    assert_eq!(second_tree, [("a".to_owned(), "file", b"2".to_vec())]);
    let refs = scratch.run(&cache, &["--git-dir=.", "show-ref"], b"");
    let mut expected = [format!("{first} refs/sr/{first}"), format!("{second} refs/sr/{second}")];
    expected.sort();
    assert_eq!(refs, expected.join("\n"), "show-ref sorts by name");
    let (absent, processes) = traced(&scratch, async |context| {
        let fetched = fetch(context, &git, &cache, &origin, &Reference::Revision(missing))
            .await
            .unwrap();
        tree(context, &git, &cache, &origin, &fetched, Kept::new(), keep)
            .await
            .map(|tree| tree.writer)
    });
    match absent {
        Err(super::Failed::Git(diagnostic)) => assert_eq!(diagnostic.code, "SR8006"),
        other => panic!("a missing revision gave {other:?}"),
    }
    assert_eq!(
        processes.len(),
        3,
        "a fetch by revision, a fetch of each branch and tag, and ls-tree: {processes:?}"
    );
}

/// Contract: `https` and `ssh` from anyone, and `file` from the user. A plain `http` or
/// `git` URL, a credential, and the scp form from the user are SR8003 with the form that subrosa fetches. Each other
/// transport is SR8004, also a `file` URL from a repository, and an `ssh` URL with no host or no repository path. A
/// relative submodule URL climbs at most to the root of the path of its origin, so it keeps the host. A configuration
/// of the user that rewrites an `https` URL to `ext::` runs no program, because each process allows only the protocols
/// of its origin. A failed fetch of a revision whose error does not name it is SR8005, also at GitHub. Catches
/// forbidden transports, plain HTTP fetches, credentials entering locks, and `insteadOf` rewrites escaping protocol
/// restrictions. Catches a refused `ssh` path of one byte after its slash, and a submodule that climbs into the host
/// of its origin. Catches each failure of a revision at GitHub reported as a missing revision (SR8006). Oracle: the URL policy of git sources, and RFC 3986, Section 5.2.4, for each `..`
/// segment of a path. The marker is a file that the `ext::` program writes when it runs.
#[test]
fn only_the_transports_of_the_policy_run() {
    let refused = |url: &str, author| match Origin::parse(url, author) {
        Ok(origin) => panic!("`{url}` gave {origin:?}"),
        Err(error) => (error.code, error.help.first().cloned().unwrap_or_default()),
    };
    assert_eq!(
        refused("http://example.com/a.git", Author::User),
        ("SR8003", "write `https://example.com/a.git`".into())
    );
    assert_eq!(
        refused("git://example.com/a", Author::Repository),
        ("SR8003", "write `https://example.com/a`".into())
    );
    assert_eq!(refused("https://user:token@example.com/a", Author::User).0, "SR8003");
    assert_eq!(
        refused("git@github.com:org/a.git", Author::User),
        ("SR8003", "write `ssh://git@github.com/org/a.git`".into())
    );
    for url in [
        "ext::sh -c touch% x",
        "fd::3",
        "ftp://example.com/a",
        "ssh://-oProxyCommand=x/a",
        "file:///etc",
        "folder/sub:repo",
        "https://example.com/a?x=1",
        "ssh://git@example.com/a#branch",
        "ssh:///a",
        "ssh://h/",
    ] {
        assert_eq!(refused(url, Author::Repository).0, "SR8004", "{url}");
    }
    assert_eq!(refused("ext::sh -c touch% x", Author::User).0, "SR8004");
    let scp = Origin::parse("git@github.com:Org/A.git", Author::Repository).unwrap();
    assert_eq!(
        (scp.url(), scp.canonical()),
        ("ssh://git@github.com/Org/A.git", "ssh://git@github.com/org/a")
    );
    let https = Origin::parse("HTTPS://Example.com:443/Org/a.git/", Author::User).unwrap();
    assert_eq!(https.canonical(), "https://example.com/Org/a");
    let github = Origin::parse("https://github.com/Zed-Industries/Notify.git", Author::User).unwrap();
    assert_eq!(github.canonical(), "https://github.com/zed-industries/notify");
    let short = Origin::parse("ssh://h/a", Author::Repository).unwrap();
    assert_eq!((short.url(), short.canonical()), ("ssh://h/a", "ssh://h/a"));
    let joined = |base: &str, url: &str| {
        Origin::parse(base, Author::User)
            .unwrap()
            .submodule(url)
            .map(|o| o.url().to_owned())
    };
    assert_eq!(
        joined("https://github.com/a/b", "../c.git").unwrap(),
        "https://github.com/a/c.git"
    );
    assert_eq!(
        joined("https://github.com/a/b.git", "./c").unwrap(),
        "https://github.com/a/b.git/c"
    );
    assert_eq!(joined("ssh://git@h/a/b", "../c").unwrap(), "ssh://git@h/a/c");
    assert_eq!(joined("ssh://h/a/b", "../../../c").unwrap(), "ssh://h/c");
    assert_eq!(joined("file:///srv/a/b", "../c").unwrap(), "file:///srv/a/c");
    assert_eq!(joined("https://h/a/b", "file:///etc").unwrap_err().code, "SR8004");
    let scratch = Scratch::new();
    scratch.repository("up", &[("a", b"1")], &[], &[]);
    let marker = scratch.0.join("ext-ran");
    // A rewrite of GitHub to `file` fails at the policy too, with no word of the revision.
    let config = format!(
        "[protocol]\n\tallow = always\n[url \"ext::sh -c touch% {}% \"]\n\tinsteadOf = https://evil.example/\n\
         [url \"file:///no-such-repository/\"]\n\tinsteadOf = https://github.com/\n",
        marker.display()
    );
    fs::write(scratch.0.join("home/.gitconfig"), config).unwrap();
    let (origin, cache, git) = (
        Origin::parse("https://evil.example/r", Author::User).unwrap(),
        scratch.cache("evil"),
        scratch.git(),
    );
    let github = Origin::parse("https://github.com/o/r", Author::User).unwrap();
    let revision = Reference::Revision(Revision::of_hex(&"a".repeat(40)).unwrap());
    let (failed, _) = traced(&scratch, async |context| {
        (
            code(fetch(context, &git, &cache, &origin, &Reference::Head).await),
            code(fetch(context, &git, &scratch.cache("github"), &github, &revision).await),
        )
    });
    assert_eq!(failed, ("SR8005", "SR8005"));
    assert!(!marker.exists(), "the program of an ext:: rewrite ran");
}

/// Contract: accepts git 2.30 and newer in all host `git --version` forms. Older
/// versions cause SR8002 naming both versions. Each variable of git goes but those that choose the transport, the
/// credentials, and the configuration files of the user, and prompts are off. Catches accepted git 2.29, Apple or
/// Windows versions rejected as old, and leaked `GIT_DIR` or `GIT_CONFIG_PARAMETERS`. Also catches lost user
/// `GIT_SSH_COMMAND` or `GIT_CONFIG_GLOBAL`. Oracle: the minimum git version, and the output of `git --version` of
/// Homebrew, Apple Git, and Git for Windows.
#[test]
fn git_two_thirty_runs_and_keeps_only_the_variables_of_the_user() {
    let git = |version: &str| Git::new(PathBuf::from("/bin/git"), version, Vec::new());
    for version in [
        "git version 2.30.0",
        "git version 2.54.0 (Apple Git-157)",
        "git version 2.47.1.windows.1\n",
    ] {
        assert!(git(version).is_ok(), "{version}");
    }
    for version in ["git version 2.29.2", "git version 1.9.5", "nonsense"] {
        let error = git(version).unwrap_err();
        assert_eq!(error.code, "SR8002");
        assert!(error.message.contains("older than 2.30"), "{}", error.message);
    }
    let environment = [
        ("GIT_DIR", "x"),
        ("GIT_CONFIG_PARAMETERS", "'core.x=1'"),
        ("git_exec_path", "x"),
        ("GIT_SSH_COMMAND", "ssh -i k"),
        ("GIT_CONFIG_GLOBAL", "g"),
        ("PATH", "/bin"),
    ];
    let git = Git::new(
        PathBuf::from("/bin/git"),
        "git version 2.56.0",
        environment.map(|(name, value)| (name.into(), value.into())),
    )
    .unwrap();
    let names: Vec<String> = git
        .env("https:ssh")
        .iter()
        .map(|(name, value)| format!("{}={}", name.to_string_lossy(), value.to_string_lossy()))
        .collect();
    assert_eq!(
        names,
        [
            "GIT_SSH_COMMAND=ssh -i k",
            "GIT_CONFIG_GLOBAL=g",
            "PATH=/bin",
            "GIT_TERMINAL_PROMPT=0",
            "GIT_ALLOW_PROTOCOL=https:ssh"
        ]
    );
}

/// Contract: subrosa runs the first `git` on `PATH`. On macOS, `/usr/bin/git` is a shim of
/// `xcrun`, so subrosa runs the git of the selected developer directory in its place. Catches the shim kept, a git other
/// than the first on `PATH`, and a developer directory that names no git. Oracle: `xcrun --find git`, which the shim
/// runs, and the first `git` on `PATH`.
#[cfg(target_os = "macos")]
#[test]
fn on_macos_sr_runs_the_git_of_the_developer_directory() {
    use std::path::{Path, PathBuf};
    let xcrun = std::process::Command::new("xcrun")
        .args(["--find", "git"])
        .output()
        .unwrap();
    let selected = PathBuf::from(String::from_utf8(xcrun.stdout).unwrap().trim());
    assert_eq!(super::developer(), Some(selected.clone()));
    let first = crate::sys::process::found("git").unwrap();
    let expected = match first == Path::new("/usr/bin/git") {
        true => selected,
        false => first,
    };
    assert_eq!(super::located().map(|(program, _)| program), Some(expected));
}

/// Contract (`vcs::listing`): each entry of `ls-tree -r -z`, with its kind from its mode, and the rule that each broken
/// entry breaks.
/// Catches a mode read as another kind, a path cut at a space or a tab, and a broken entry taken as an entry.
/// Oracle: the format of `git ls-tree` (`<mode> SP <type> SP <object> TAB <path>`, each entry ended by a zero byte).
#[test]
fn a_listing_reads_each_entry_of_ls_tree() {
    let object = "0123456789abcdef0123456789abcdef01234567";
    let output = format!(
        "100644 blob {object}\ta b\tc\x00100755 blob {object}\tx\x00120000 blob {object}\tl\x00160000 commit {object}\ts\x00"
    );
    let entry = |kind, path: &str| Listed {
        kind,
        object: object.to_owned(),
        path: path.as_bytes().to_vec(),
    };
    assert_eq!(
        listing(output.as_bytes()).unwrap(),
        [
            entry(Kind::File(false), "a b\tc"),
            entry(Kind::File(true), "x"),
            entry(Kind::Symlink, "l"),
            entry(Kind::Gitlink, "s")
        ]
    );
    for broken in [
        format!("100644 blob {object}"),
        format!("040000 tree {object}\td"),
        format!("100644 commit {object}\tf"),
        "100644 blob 0123\tf".to_owned(),
        format!("100644 blob {object} extra\tf"),
        format!("100644 blob {object}\t"),
    ] {
        assert!(listing(broken.as_bytes()).is_err(), "{broken:?}");
    }
}

/// Contract (`vcs::Batch`): `cat-file --batch` output yields equal entries across arbitrary chunk boundaries. Commit
/// comes first. Gitlinks retain listing positions. Invalid output identifies its violated rule. Catches split headers
/// or bodies, unchecked body-ending newlines, misplaced gitlinks, objects assigned to later entries, and truncated
/// objects. Catches a header with a field more, and each side of the bounds of a header, a link target, and
/// `.gitmodules`. Oracle: the format of `cat-file --batch` (`<object> <type> <size>`, a newline, the bytes, a newline),
/// and the bounds of `vcs::git`: 256 bytes for a header, and 1 MiB for a target or a `.gitmodules`.
#[test]
fn a_batch_gives_the_same_entries_in_any_cut() {
    let (a, b, s) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    let commit = "d".repeat(40);
    let listed = vec![
        Listed {
            kind: Kind::File(true),
            object: a.clone(),
            path: b".gitmodules".to_vec(),
        },
        Listed {
            kind: Kind::Gitlink,
            object: s.clone(),
            path: b"y".to_vec(),
        },
        Listed {
            kind: Kind::Symlink,
            object: b.clone(),
            path: b"z".to_vec(),
        },
    ];
    let output = format!("{commit} commit 3\nabc\n{a} blob 5\nhello\n{b} blob 1\nx\n").into_bytes();
    let read = |cut: usize| {
        let mut kept = Kept::new();
        let mut batch = Batch::new(listed.clone());
        for chunk in output.chunks(cut) {
            batch.feed(chunk, &mut |entry| keep(&mut kept, entry)).unwrap();
        }
        let outcome = batch.finish(&mut |entry| keep(&mut kept, entry)).unwrap();
        (kept, outcome.revision.map(|revision| revision.hex()), outcome.gitlinks)
    };
    let whole = read(output.len());
    assert_eq!(
        whole.0,
        [
            (".gitmodules".to_owned(), "exec", b"hello".to_vec()),
            ("y".to_owned(), "gitlink", s.clone().into_bytes()),
            ("z".to_owned(), "link", b"x".to_vec())
        ]
    );
    assert_eq!(whole.1, Some(commit.clone()));
    assert_eq!(whole.2, [("y".to_owned(), Revision::of_hex(&s).unwrap())]);
    for cut in 1..output.len() {
        assert_eq!(read(cut), whole, "chunks of {cut} bytes");
    }
    let broken = |output: String| {
        let mut batch = Batch::new(listed.clone());
        let fed = batch.feed(output.as_bytes(), &mut |_| Ok::<(), ()>(()));
        fed.and_then(|()| batch.finish(&mut |_| Ok(())).map(drop))
    };
    let (inside, no_commit) = (
        "the output of cat-file ends inside an object",
        "the revision names no commit",
    );
    let head = format!("{commit} commit 3\nabc\n");
    for (output, rule) in [
        (
            format!("{commit} commit 3\nabcX{a} blob 5\nhello\n{b} blob 1\nx\n"),
            "an object of cat-file has no newline after its bytes",
        ),
        (
            format!("{head}{b} blob 5\nhello\n"),
            "a header of cat-file names another object than the listing",
        ),
        (format!("{head}{a} blob 5\nhel"), inside),
        (format!("{commit} tree 3\nabc\n"), no_commit),
        (format!("{commit} commit 3 x\nabc\n"), no_commit),
        (
            format!("{head}{a} blob 5\nhello\n"),
            "the output of cat-file ends before its last object",
        ),
        // A header of 256 bytes reads, and one of 257 does not.
        (format!("{}\n", "x".repeat(256)), no_commit),
        (
            format!("{}\n", "x".repeat(257)),
            "a header of cat-file is longer than 256 bytes",
        ),
        // A target of a link, and a `.gitmodules`, of 1 MiB read, and those of 1 byte more do not.
        (format!("{head}{a} blob 5\nhello\n{b} blob 1048576\n"), inside),
        (
            format!("{head}{a} blob 5\nhello\n{b} blob 1048577\n"),
            "a symbolic link has a target of more than 1 MiB",
        ),
        (format!("{head}{a} blob 1048576\n"), inside),
        (
            format!("{head}{a} blob 1048577\n"),
            "`.gitmodules` holds more than 1 MiB",
        ),
    ] {
        assert_eq!(broken(output.clone()), Err(Fed::Rule(rule)), "{output:?}");
    }
}

/// Contract (`vcs::modules::read`): fixtures in `tests/fixtures/gitmodules/` match `git config --file`. Retains each
/// submodule's last `path`, `url`, and `update`. Rejects text where git does. Catches missing case folding, lost
/// subsection escapes, and differing quote, escape, comment, or continuation rules. Catches retained carriage
/// returns, BOMs read as keys, earlier values winning, and accepted invalid text. Catches a lost `\b` escape, more than
/// one blank before a subsection, a key that starts with a digit, and a `_` in a section name. Oracle: `git config
/// --file <case> --null --list` of git 2.56.0 (`tests/fixtures/gitmodules/make.py`).
#[test]
fn gitmodules_read_as_git_reads_them() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gitmodules");
    let mut cases = 0;
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "gitmodules") {
            continue;
        }
        cases += 1;
        let read = modules::read(&fs::read(&path).unwrap());
        let list = path.with_extension("list");
        if !list.exists() {
            assert!(read.is_err(), "{} reads, and git refuses it", path.display());
            continue;
        }
        // The last value of each key of each submodule, as `git config --get` takes it.
        let mut expected: Vec<(String, String, Option<String>)> = Vec::new();
        for item in fs::read(&list)
            .unwrap()
            .split(|&byte| byte == 0)
            .filter(|item| !item.is_empty())
        {
            let item = String::from_utf8(item.to_vec()).unwrap();
            let (key, value) = match item.split_once('\n') {
                Some((key, value)) => (key.to_owned(), Some(value.to_owned())),
                None => (item, None),
            };
            let Some(rest) = key.strip_prefix("submodule.") else {
                continue;
            };
            let (name, field) = rest.rsplit_once('.').unwrap();
            if !matches!(field, "path" | "url" | "update") {
                continue;
            }
            expected.retain(|(other, kind, _)| !(other == name && kind == field));
            expected.push((name.to_owned(), field.to_owned(), value));
        }
        let mut found: Vec<(String, String, Option<String>)> = Vec::new();
        for module in read.unwrap() {
            for (field, value) in [("path", module.path), ("url", module.url), ("update", module.update)] {
                if value.is_some()
                    || expected
                        .iter()
                        .any(|(name, kind, _)| *name == module.name && kind == field)
                {
                    found.push((module.name.clone(), field.to_owned(), value));
                }
            }
        }
        expected.sort();
        found.sort();
        assert_eq!(found, expected, "{}", path.display());
    }
    assert_eq!(cases, 20, "the cases of make.py");
}

/// Contract (`vcs::Revision`): a revision reads only in its one spelling, and prints in the form of the lock. Its
/// `Debug` form is the same, because the query span of a trace names the key of `sr update --precise` with it.
/// Catches a SHA-1 revision read as SHA-256, a format name that does not match its length, upper case taken, and an
/// empty `Debug` form. Oracle: the lock record of a git source.
#[test]
fn a_revision_reads_in_one_spelling() {
    let sha1 = "5aad7164bfc2a58977b103c8ef8fdd7302ed2e9f";
    let revision = Revision::of_hex(sha1).unwrap();
    assert_eq!(
        (revision.format(), revision.to_string(), format!("{revision:?}")),
        (super::Format::Sha1, format!("sha1:{sha1}"), format!("sha1:{sha1}"))
    );
    assert_eq!(Revision::parse(&format!("sha1:{sha1}")), Some(revision));
    let sha256 = "ab".repeat(32);
    assert_eq!(
        Revision::parse(&format!("sha256:{sha256}")).map(|revision| revision.hex()),
        Some(sha256.clone())
    );
    for text in [
        format!("sha256:{sha1}"),
        format!("sha1:{sha256}"),
        sha1.to_uppercase(),
        format!("sha1:{}", sha1.trim_start_matches('5')),
    ] {
        assert_eq!(Revision::parse(&text), None, "{text}");
    }
}

/// Contract (`vcs::github`): one request of the Git protocol gives the commit of `HEAD`. Catches a request that a server
/// refuses, and a revision from an error or from a part of an answer. Oracle: `git upload-pack`, the server of git.
#[test]
fn the_git_protocol_gives_the_head_of_a_repository() {
    let scratch = Scratch::new();
    let revision = scratch.repository("origin", &[("a", b"a")], &[], &[]);
    let server = "alias.serve=!GIT_PROTOCOL=version=2 git upload-pack --stateless-rpc .";
    let answer = scratch.run(&scratch.0.join("origin"), &["-c", server, "serve"], github::LS_HEAD);
    assert_eq!(github::listed(200, answer.as_bytes()), Revision::of_hex(&revision));
    let part = answer.strip_suffix("0000").unwrap();
    for (status, body) in [(403, answer.as_str()), (200, part), (200, "0000")] {
        assert_eq!(github::listed(status, body.as_bytes()), None, "{status} {body}");
    }
}

/// Contract (`vcs::github`): commit API paths identify reference kinds and percent-encode names. Returns revisions
/// only for 200 responses whose bodies contain commit hex digits. Each other answer falls back to `ls-remote`.
/// Catches branches requested as tags, retained `refs/` prefixes, and branch `#` or `%` characters truncating URLs.
/// Catches incorrect GitHub origin recognition and revisions sent to its API. Also catches accepted 304, rate-limit
/// 403, and non-revision bodies. Oracle: the REST API of GitHub, `GET /repos/{owner}/{repo}/commits/{ref}` with
/// `application/vnd.github.sha`.
#[test]
fn the_github_api_names_each_reference_and_takes_only_a_revision() {
    let origin = |url: &str| Origin::parse(url, Author::User).unwrap();
    let base = "https://api.github.com/repos/zed-industries/notify/commits";
    let github = origin("https://github.com/Zed-Industries/Notify.git");
    let revision = Revision::of_hex(&"a".repeat(40)).unwrap();
    for (reference, path) in [
        (Reference::Head, "HEAD"),
        (Reference::Branch("feature/a#b%c".into()), "heads/feature/a%23b%25c"),
        (Reference::Tag("v1.0".into()), "tags/v1.0"),
        (Reference::Named("refs/pull/1/head".into()), "pull/1/head"),
    ] {
        assert_eq!(
            github::url(&github, &reference),
            Some(format!("{base}/{path}")),
            "{reference:?}"
        );
    }
    let ssh = origin("ssh://git@github.com/Zed-Industries/Notify");
    assert_eq!(github::url(&ssh, &Reference::Head), Some(format!("{base}/HEAD")));
    assert_eq!(github::url(&github, &Reference::Revision(revision)), None);
    for other in ["https://gitlab.com/a/b", "https://github.com/a/b/c", "file:///srv/a"] {
        assert_eq!(github::url(&origin(other), &Reference::Head), None, "{other}");
    }
    let hex = "5aad7164bfc2a58977b103c8ef8fdd7302ed2e9f";
    assert_eq!(github::answer(200, hex.as_bytes()), Revision::of_hex(hex));
    assert_eq!(
        github::answer(200, format!("{hex}\n").as_bytes()),
        Revision::of_hex(hex)
    );
    for (status, body) in [
        (304, hex),
        (403, hex),
        (429, ""),
        (404, "{}"),
        (200, "{\"sha\": 1}"),
        (200, hex.trim_end_matches('f')),
    ] {
        assert_eq!(github::answer(status, body.as_bytes()), None, "{status} {body}");
    }
}
