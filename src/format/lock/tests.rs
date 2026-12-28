use super::{Bind, Lock, Member, Options, Package, Read, Tool, Toolchain, read, write};
use crate::format::semver::Version;

/// A lock with each key of the grammar, in the canonical form of the lock.
const CANONICAL: &str = r#"version = "1.3"

[options]
duplicates = "deny"
min-publish-age = "3 days"
targets = ["aarch64-apple-darwin", "x86_64-unknown-linux-gnu"]
allow = [
 { rule = "duplicates", package = "rand", buckets = ["0.7", "0.8"], expires = 2027-01-01 },
]
registries.corp = "https://index.corp.example"

[patch]
serde = { path = "vendor/serde" }

[patch-use]
serde = "app selects serde from vendor/serde"

[toolchain.build]
channel = "stable"
release = "1.99.1"
date = "2026-10-15"
commit = "58cf8f9c35b355199727627d07ae34a4e2846d67"
manifest = "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"

[toolchain.nightly]
channel = "nightly-2026-10-15"
release = "1.101.0-nightly"
date = "2026-10-15"
commit = "7df81381d027710708209f36b98d11b1c88f8d2e"
manifest = "sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"

[msrv."1.85.0"]
channel = "1.85.0"
release = "1.85.0"
date = "2025-02-20"
commit = "4d91de4e48198da2e33413efdcd9cd2cc0c46688"
manifest = "sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"

[shared]
requires = [
 { key = "workspace.deps.tokio", version = "^1.40" },
]

[member.app]
dir = "crates/app"
links = "z"
rust-version = "1.85.0"
requires.deps = [
 { key = "deps.serde", version = "^1.0.200", features = ["derive"] },
]
requires.test-deps = [
 { key = "test-deps.tokio", features = ["rt"] },
]
deps = [
 "serde",
]

[package."libc 0.2"]
version = "0.2.170"

[package."libc 1"]
version = "1.0.0"

[package."pet-core 0.1 (git https://github.com/zed-industries/python-environment-tools.git rev 5aad7164bfc2a58977b103c8ef8fdd7302ed2e9f)"]
version = "0.1.0"
revision = "sha1:5aad7164bfc2a58977b103c8ef8fdd7302ed2e9f"
dir = "crates/pet-core"

[package."serde 1"]
version = "1.1.0-beta.2"
pinned = true
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab"
targets = [
 "x86_64-unknown-linux-gnu",
]
deps = [
 "serde_derive 1",
]

[package."vendored 0.3 (path vendor/vendored)"]
version = "0.3.1+build.7"
requires = [
 { key = "deps.libc", version = "^0.2", when = "cfg(unix)" },
]
deps = [
 "libc 0.2",
]

[solution."msrv 1.85.0"]

[solution."msrv 1.85.0"."serde 1"]
version = "1.0.200"
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaac"
deps = [
 "serde_derive 1",
]

[bindings."msrv 1.85.0"]
app = [
 "serde",
]
tool = []
"#;

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// A record with a version alone.
fn record(identity: &str, version: &str) -> Package {
    Package {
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
    }
}

/// Contract: each key maps to its field, input inline tables retain their text, and the writer reproduces canonical
/// text byte for byte. Edges use package names when lock identities are unique, also in named solutions, else full
/// identities. Catches omitted or misread fields, keys in wrong tables, changes to order, quoting, or line layout,
/// shared lists between tables, short edges beside other buckets, edges that resolve to no record, and git records that
/// lose `revision` or `dir`. Oracle: the grammars of the lock, of git sources, and of MSRV contexts, by hand.
#[test]
fn a_lock_reads_its_canonical_text_and_writes_it_back() {
    let expected = Lock {
        options: Options {
            duplicates: "deny".to_owned(),
            min_publish_age: "3 days".to_owned(),
            targets: Some(strings(&["aarch64-apple-darwin", "x86_64-unknown-linux-gnu"])),
            allow: strings(&[
                r#"{ rule = "duplicates", package = "rand", buckets = ["0.7", "0.8"], expires = 2027-01-01 }"#,
            ]),
            registries: vec![("corp".to_owned(), "https://index.corp.example".to_owned())],
        },
        patch: vec![("serde".to_owned(), r#"{ path = "vendor/serde" }"#.to_owned())],
        patch_use: vec![("serde".to_owned(), "app selects serde from vendor/serde".to_owned())],
        build: Some(Box::new(Toolchain {
            channel: "stable".to_owned(),
            release: Version::parse("1.99.1").unwrap(),
            date: "2026-10-15".to_owned(),
            commit: "58cf8f9c35b355199727627d07ae34a4e2846d67".to_owned(),
            manifest: format!("sha256:{}", "c".repeat(64)).parse().unwrap(),
        })),
        nightly: Some(Box::new(Toolchain {
            channel: "nightly-2026-10-15".to_owned(),
            release: Version::parse("1.101.0-nightly").unwrap(),
            date: "2026-10-15".to_owned(),
            commit: "7df81381d027710708209f36b98d11b1c88f8d2e".to_owned(),
            manifest: format!("sha256:{}", "e".repeat(64)).parse().unwrap(),
        })),
        msrv: vec![Toolchain {
            channel: "1.85.0".to_owned(),
            release: Version::parse("1.85.0").unwrap(),
            date: "2025-02-20".to_owned(),
            commit: "4d91de4e48198da2e33413efdcd9cd2cc0c46688".to_owned(),
            manifest: format!("sha256:{}", "d".repeat(64)).parse().unwrap(),
        }],
        shared: strings(&[r#"{ key = "workspace.deps.tokio", version = "^1.40" }"#]),
        members: vec![Member {
            name: "app".to_owned(),
            dir: "crates/app".to_owned(),
            links: Some("z".to_owned()),
            rust_version: Some("1.85.0".to_owned()),
            requires: vec![
                (
                    "deps".to_owned(),
                    strings(&[r#"{ key = "deps.serde", version = "^1.0.200", features = ["derive"] }"#]),
                ),
                (
                    "test-deps".to_owned(),
                    strings(&[r#"{ key = "test-deps.tokio", features = ["rt"] }"#]),
                ),
            ],
            deps: strings(&["serde 1"]),
            binds: Vec::new(),
        }],
        packages: vec![
            record("libc 0.2", "0.2.170"),
            record("libc 1", "1.0.0"),
            Package {
                revision: Some("sha1:5aad7164bfc2a58977b103c8ef8fdd7302ed2e9f".to_owned()),
                dir: Some("crates/pet-core".to_owned()),
                ..record(
                    "pet-core 0.1 (git https://github.com/zed-industries/python-environment-tools.git rev 5aad7164bfc2a58977b103c8ef8fdd7302ed2e9f)",
                    "0.1.0",
                )
            },
            Package {
                identity: "serde 1".to_owned(),
                version: Version::parse("1.1.0-beta.2").unwrap(),
                pinned: true,
                revision: None,
                dir: None,
                checksum: Some(format!("sha256:{}b", "a".repeat(63)).parse().unwrap()),
                publisher: None,
                targets: strings(&["x86_64-unknown-linux-gnu"]),
                requires: Vec::new(),
                deps: strings(&["serde_derive 1"]),
                binds: Vec::new(),
            },
            Package {
                identity: "vendored 0.3 (path vendor/vendored)".to_owned(),
                version: Version::parse("0.3.1+build.7").unwrap(),
                pinned: false,
                revision: None,
                dir: None,
                checksum: None,
                publisher: None,
                targets: Vec::new(),
                requires: strings(&[r#"{ key = "deps.libc", version = "^0.2", when = "cfg(unix)" }"#]),
                deps: strings(&["libc 0.2"]),
                binds: Vec::new(),
            },
        ],
        solutions: vec![(
            "msrv 1.85.0".to_owned(),
            vec![Package {
                identity: "serde 1".to_owned(),
                version: Version::parse("1.0.200").unwrap(),
                pinned: false,
                revision: None,
                dir: None,
                checksum: Some(format!("sha256:{}c", "a".repeat(63)).parse().unwrap()),
                publisher: None,
                targets: Vec::new(),
                requires: Vec::new(),
                deps: strings(&["serde_derive 1"]),
                binds: Vec::new(),
            }],
        )],
        bindings: vec![(
            "msrv 1.85.0".to_owned(),
            vec![
                ("app".to_owned(), strings(&["serde 1"])),
                ("tool".to_owned(), Vec::new()),
            ],
        )],
        binds: Vec::new(),
        tools: Vec::new(),
    };
    assert_eq!(read(CANONICAL.as_bytes()), Ok(Read::One(expected.clone())));
    assert_eq!(write(&expected), CANONICAL);
}

/// Updating a tool cannot change how the application or another tool names its dependencies.
/// A second major version of `common` exposes abbreviation that depends on unrelated solutions.
#[test]
fn tool_dependencies_keep_their_names_within_their_solution() {
    let application = r#"[package."app-dep 1"]
version = "1.0.0"
deps = [
 "common",
]

[package."common 1"]
version = "1.0.0"
"#;
    let other_tool = r#"[tool.lint]
requirement = "1"
root = "lint 1"

[tool.lint.package."common 1"]
version = "1.0.0"

[tool.lint.package."lint 1"]
version = "1.0.0"
deps = [
 "common",
]
"#;
    let depends = |mut package: Package, dependency: &str| {
        package.deps = strings(&[dependency]);
        package
    };
    let mut lock = Lock {
        options: Options {
            duplicates: "deny-public".to_owned(),
            min_publish_age: "1 week".to_owned(),
            ..Options::default()
        },
        packages: vec![
            depends(record("app-dep 1", "1.0.0"), "common 1"),
            record("common 1", "1.0.0"),
        ],
        tools: vec![
            Tool {
                name: "fmt".into(),
                requirement: "1".into(),
                root: "fmt 1".into(),
                packages: Vec::new(),
            },
            Tool {
                name: "lint".into(),
                requirement: "1".into(),
                root: "lint 1".into(),
                packages: vec![
                    record("common 1", "1.0.0"),
                    depends(record("lint 1", "1.0.0"), "common 1"),
                ],
            },
        ],
        ..Lock::default()
    };
    for (major, version) in [("1", "1.0.0"), ("2", "2.0.0")] {
        let common = format!("common {major}");
        lock.tools[0].packages = vec![record(&common, version), depends(record("fmt 1", "1.0.0"), &common)];
        let text = write(&lock);
        assert!(text.starts_with("version = \"1.2\"\n"), "{text}");
        assert!(text.contains(application), "{text}");
        let dangling = text.replacen("root = \"fmt 1\"", "root = \"app-dep 1\"", 1);
        assert_eq!(
            read(dangling.as_bytes()).unwrap_err().message,
            "tool `fmt` names missing package `app-dep 1`"
        );
        assert!(text.contains(other_tool), "{text}");
        assert_eq!(read(text.as_bytes()), Ok(Read::One(lock.clone())));
    }
}

/// A lock with each place of `binds`: a member, a record, and a member of a named solution.
const BOUND: &str = r#"version = "1.1"

[options]
duplicates = "deny-public"
min-publish-age = "1 week"

[member.app]
dir = ""
deps = [
 "p 1",
 "p 2",
]
binds = [
 { version = ">=1.0.0", record = "p 1" },
]

[package."p 1"]
version = "1.0.0"

[package."p 2"]
version = "2.0.0"

[package."q 1"]
version = "1.0.0"
deps = [
 "p 1",
 "p 2",
]
binds = [
 { version = "*", record = "p 1" },
]

[bindings."msrv 1.85.0"]
app = [
 "p 1",
 "p 2",
]

[binds."msrv 1.85.0"]
app = [
 { version = ">=1.0.0", record = "p 1" },
]
"#;

/// Contract (revision 1): `binds` gives the record of each entry that rule 9 of the resolver does not derive, in a
/// member, a record, and a member of a named solution. A lock that holds one writes revision 1, and one that holds none
/// stays at revision 0, so no other lock changes. An entry of `binds` names a record that its owner binds, and its
/// requirement reads. Catches a lost or misplaced entry, a revision that every lock takes, and an entry that names a
/// record of no edge of its owner, which the plan would link. Oracle: the grammar of `binds`, by hand.
#[test]
fn a_lock_holds_the_record_of_each_entry_that_rule_9_does_not_derive() {
    let bind = |version: &str| Bind {
        version: version.to_owned(),
        record: "p 1".to_owned(),
    };
    let both = strings(&["p 1", "p 2"]);
    let expected = Lock {
        options: Options {
            duplicates: "deny-public".to_owned(),
            min_publish_age: "1 week".to_owned(),
            ..Options::default()
        },
        members: vec![Member {
            name: "app".to_owned(),
            deps: both.clone(),
            binds: vec![bind(">=1.0.0")],
            ..Member::default()
        }],
        packages: vec![
            record("p 1", "1.0.0"),
            record("p 2", "2.0.0"),
            Package {
                deps: both.clone(),
                binds: vec![bind("*")],
                ..record("q 1", "1.0.0")
            },
        ],
        bindings: vec![("msrv 1.85.0".to_owned(), vec![("app".to_owned(), both)])],
        binds: vec![(
            "msrv 1.85.0".to_owned(),
            vec![("app".to_owned(), vec![bind(">=1.0.0")])],
        )],
        ..Lock::default()
    };
    assert_eq!(read(BOUND.as_bytes()), Ok(Read::One(expected.clone())));
    assert_eq!(write(&expected), BOUND);
    let unbound = BOUND.replace(
        "{ version = \"*\", record = \"p 1\" }",
        "{ version = \"*\", record = \"p 3\" }",
    );
    let unread = BOUND.replace(
        "{ version = \"*\", record = \"p 1\" }",
        "{ version = \"1 or 2\", record = \"p 1\" }",
    );
    for (text, version, record) in [(unbound, "*", "p 3"), (unread, "1 or 2", "p 1")] {
        let message = format!("`q 1` binds `{version}` to `{record}`, which is no record that it binds");
        assert_eq!(read(text.as_bytes()).map_err(|error| error.message), Err(message));
    }
}

/// Contract (`format::state::Persist`): lock encodings report every owned allocation, which the engine charges. Catches
/// a field that encodes with no report. Oracle: the capacity of each string, list, and box of the fixture, summed here
/// from the types of the fields.
#[test]
fn the_state_encoding_of_a_lock_reports_each_allocation() {
    let Ok(Read::One(lock)) = read(CANONICAL.as_bytes()) else {
        panic!("the fixture reads");
    };
    let text = |text: &Option<String>| text.as_ref().map_or(0, String::capacity);
    let list =
        |list: &Vec<String>| list.capacity() * size_of::<String>() + list.iter().map(String::capacity).sum::<usize>();
    let pairs = |pairs: &Vec<(String, String)>| {
        pairs.capacity() * size_of::<(String, String)>()
            + pairs.iter().map(|(a, b)| a.capacity() + b.capacity()).sum::<usize>()
    };
    // A prerelease and build metadata are boxed text.
    let version = |version: &Version| version.pre.as_str().len() + version.build.as_str().len();
    let packages = |packages: &Vec<Package>| {
        let each = |package: &Package| {
            package.identity.capacity()
                + version(&package.version)
                + text(&package.revision)
                + text(&package.dir)
                + text(&package.publisher)
                + list(&package.targets)
                + list(&package.requires)
                + list(&package.deps)
        };
        packages.capacity() * size_of::<Package>() + packages.iter().map(each).sum::<usize>()
    };
    let lists = |lists: &Vec<(String, Vec<String>)>| {
        lists.capacity() * size_of::<(String, Vec<String>)>()
            + lists
                .iter()
                .map(|(name, lines)| name.capacity() + list(lines))
                .sum::<usize>()
    };
    let member = |member: &Member| {
        member.name.capacity()
            + member.dir.capacity()
            + text(&member.links)
            + text(&member.rust_version)
            + lists(&member.requires)
            + list(&member.deps)
    };
    let toolchain = |record: &Toolchain| {
        record.channel.capacity() + version(&record.release) + record.date.capacity() + record.commit.capacity()
    };
    let (options, build, nightly) = (
        &lock.options,
        lock.build.as_deref().unwrap(),
        lock.nightly.as_deref().unwrap(),
    );
    let heap = options.duplicates.capacity()
        + options.min_publish_age.capacity()
        + options.targets.as_ref().map_or(0, list)
        + list(&options.allow)
        + pairs(&options.registries)
        + pairs(&lock.patch)
        + pairs(&lock.patch_use)
        + 2 * size_of::<Toolchain>()
        + toolchain(build)
        + toolchain(nightly)
        + lock.msrv.capacity() * size_of::<Toolchain>()
        + lock.msrv.iter().map(toolchain).sum::<usize>()
        + list(&lock.shared)
        + lock.members.capacity() * size_of::<Member>()
        + lock.members.iter().map(member).sum::<usize>()
        + packages(&lock.packages)
        + lock.solutions.capacity() * size_of::<(String, Vec<Package>)>()
        + lock
            .solutions
            .iter()
            .map(|(name, records)| name.capacity() + packages(records))
            .sum::<usize>()
        + lock.bindings.capacity() * size_of::<(String, Vec<(String, Vec<String>)>)>()
        + (lock.bindings.iter())
            .map(|(name, members)| name.capacity() + lists(members))
            .sum::<usize>();
    let (_, allocated) = crate::format::state::measure(&lock, usize::MAX, None).unwrap();
    assert_eq!(allocated, heap);
}

/// Contract: readers reject unsupported formats and unknown keys in their own revision, and skip unknown keys of a
/// later revision. A text with merge markers reads as its two sides, each with the common lines, and drops a diff3
/// base. A short edge of a side that names no one record stays short, and in a whole lock it is an error. A side that
/// defines a table twice keeps the last definition. Catches accepted future formats, rejected later revisions, a role
/// of a later revision read as a known one, retained base sides, rejected duplicate records or CRLF markers, rejected
/// sides whose common lines give a short edge two buckets, accepted broken conflicts or records, and wrong marker
/// spans. Oracle: the lock rules, read by hand.
#[test]
fn a_lock_rejects_what_its_revision_does_not_know_and_splits_a_merge() {
    let message = |text: &str| read(text.as_bytes()).map_err(|error| error.message);
    assert_eq!(
        message("version = \"2.0\"\n"),
        Err("the lock format 2 is not the format 1 of this subrosa".to_owned())
    );
    assert_eq!(
        message("version = \"1.0\"\nnew-key = 1\n"),
        Err("unknown key `new-key`".to_owned())
    );
    assert_eq!(
        message("version = \"1.1\"\nnew-key = 1\n"),
        Err("unknown key `new-key`".to_owned())
    );
    assert_eq!(
        message("version = \"1.4\"\nnew-key = 1\n"),
        Ok(Read::One(Lock::default()))
    );
    let side = |version: &str| Lock {
        packages: vec![Package {
            identity: "alpha 1".to_owned(),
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
        }],
        ..Lock::default()
    };
    let merge = "version = \"1.0\"\n\n[package.\"alpha 1\"]\n<<<<<<< ours\nversion = \"1.0.0\"\n||||||| base\n\
                 version = \"0.9.0\"\n=======\nversion = \"1.1.0\"\n>>>>>>> theirs\n";
    assert_eq!(message(merge), Ok(Read::Merge(side("1.0.0"), side("1.1.0"))));
    // git writes each marker with the line ending of the file.
    assert_eq!(
        message(&merge.replace('\n', "\r\n")),
        Ok(Read::Merge(side("1.0.0"), side("1.1.0")))
    );
    let twice = "version = \"1.0\"\n\n[package.\"alpha 1\"]\nversion = \"1.1.0\"\n<<<<<<< ours\n\n[package.\"alpha 1\"]\n\
                 version = \"1.0.0\"\n=======\n>>>>>>> theirs\n";
    assert_eq!(message(twice), Ok(Read::Merge(side("1.0.0"), side("1.1.0"))));
    // A short edge names the one record of its name. In a side of a merge, the common lines can give it two, and the
    // edge stays short. In a whole lock, it is an error.
    let short = "version = \"1.0\"\n\n[package.\"alpha 1\"]\nversion = \"1.0.0\"\ndeps = [\n \"syn\",\n]\n\n\
                 [package.\"syn 1\"]\nversion = \"1.0.0\"\n<<<<<<< ours\n\n[package.\"syn 2\"]\nversion = \"2.0.0\"\n\
                 =======\n>>>>>>> theirs\n";
    let record = |identity: &str, version: &str, deps: &[&str]| Package {
        deps: strings(deps),
        ..super::tests::record(identity, version)
    };
    let sides = |edge: &str, more: bool| Lock {
        packages: [
            vec![record("alpha 1", "1.0.0", &[edge]), record("syn 1", "1.0.0", &[])],
            more.then(|| record("syn 2", "2.0.0", &[])).into_iter().collect(),
        ]
        .concat(),
        ..Lock::default()
    };
    assert_eq!(
        message(short),
        Ok(Read::Merge(sides("syn", true), sides("syn 1", false)))
    );
    let whole: String = short
        .lines()
        .filter(|line| !line.starts_with(['<', '=', '>']))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_eq!(
        message(&whole),
        Err("the edge `syn` names no one record of the lock".to_owned())
    );
    // The span is the marker: it starts after the 16 bytes of the first line and holds 7.
    assert_eq!(
        read(b"version = \"1.0\"\n=======\n").map_err(|error| (error.message, error.span)),
        Err(("a merge marker out of order".to_owned(), 16..23))
    );
    assert_eq!(
        message("version = \"1.0\"\n<<<<<<< ours\n"),
        Err("a merge conflict with no end marker".to_owned())
    );
    assert_eq!(
        message("version = \"1.0\"\n\n[package.\"alpha 1\"]\nversion = \"1.0.0\"\nsha256 = \"00\"\n"),
        Err("`alpha 1` has no valid `sha256`".to_owned())
    );
    assert_eq!(
        message("version = \"1.0\"\n\n[package.\"alpha 1\"]\nversion = \"1.0.0\"\nrevision = \"sha256:00\"\n"),
        Err("`alpha 1` has no valid `revision`".to_owned())
    );
    let git = "alpha 1 (git file:///alpha branch main)";
    for table in ["package", "solution.\"msrv 1.85.0\""] {
        assert_eq!(
            message(&format!("version = \"1.0\"\n[{table}.{git:?}]\nversion = \"1.0.0\"\n")),
            Err(format!("`{git}` has no valid `revision`"))
        );
    }
    let toolchain = |role: &str, date: &str, commit: &str| {
        let record = format!(
            "version = \"1.0\"\n\n[toolchain.{role}]\nchannel = \"stable\"\nrelease = \"1.99.1\"\ndate = \"{date}\"\n\
             commit = \"{commit}\"\nmanifest = \"sha256:{}\"\n",
            "c".repeat(64)
        );
        message(&record)
    };
    let commit = "58cf8f9c35b355199727627d07ae34a4e2846d67";
    assert_eq!(
        toolchain("msrv", "2026-10-15", commit),
        Err("unknown key `msrv`".to_owned())
    );
    assert_eq!(
        toolchain("build", "2026-10-15T00:00:00Z", commit),
        Err("`toolchain.build` has no valid `date`".to_owned())
    );
    // A later revision can add a role, which this revision skips.
    assert_eq!(
        message("version = \"1.4\"\n\n[toolchain.later]\nchannel = \"stable\"\n"),
        Ok(Read::One(Lock::default()))
    );
    assert_eq!(
        toolchain("build", "2026-10-15", &commit.to_uppercase()),
        Err("`toolchain.build` has no valid `commit`".to_owned())
    );
    // The key, the channel, and the release of an MSRV toolchain name one full stable version.
    let minimum = |key: &str, channel: &str, release: &str| {
        let record = format!(
            "version = \"1.0\"\n\n[msrv.\"{key}\"]\nchannel = \"{channel}\"\nrelease = \"{release}\"\n\
             date = \"2024-05-02\"\ncommit = \"{commit}\"\nmanifest = \"sha256:{}\"\n",
            "c".repeat(64)
        );
        message(&record).map(|_| ())
    };
    assert_eq!(minimum("1.78.0", "1.78.0", "1.78.0"), Ok(()));
    for (key, channel, release) in [
        ("1.78", "1.78", "1.78.0"),
        ("1.78.0", "stable", "1.78.0"),
        ("1.78.0", "1.78.0", "1.78.1"),
        ("1.78.0-beta.1", "1.78.0-beta.1", "1.78.0-beta.1"),
    ] {
        let error = format!("`msrv.\"{key}\"` takes the channel and the release of that full stable version");
        assert_eq!(minimum(key, channel, release), Err(error), "{key} {channel} {release}");
    }
}

/// Contract: Cargo.lock formats 1 to 4 retain each package's name, version, source, checksum,
/// and dependencies. Format 1 reads checksums from `[metadata]`. `<none>` means no checksum. A format newer than 4,
/// and a checksum that is no SHA-256, do not read. Catches lost format-1 checksums, sources leaking between packages,
/// newer formats treated as older ones, and invalid checksums treated as absent. Oracle: the formats that Cargo
/// writes (`cargo/src/cargo/core/resolver/encode.rs`), written by hand.
#[test]
fn a_cargo_lock_of_each_format_reads_its_packages() {
    use super::cargo::{Locked, read};
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let hex = "f4473e8506b213730ff2061073b48fa51dcc66349219e2e7c5608f0296a1d95a";
    let locked = |name: &str, version: &str, source: Option<&str>, checksum: bool, dependencies: &[&str]| Locked {
        name: name.to_owned(),
        version: Version::parse(version).unwrap(),
        source: source.map(str::to_owned),
        checksum: checksum.then(|| format!("sha256:{hex}").parse().unwrap()),
        dependencies: strings(dependencies),
    };
    let one = format!(
        "[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"serde 1.0.100 ({registry})\",\n]\n\n\
         [[package]]\nname = \"serde\"\nversion = \"1.0.100\"\nsource = \"{registry}\"\n\n\
         [[package]]\nname = \"local\"\nversion = \"0.2.0\"\nsource = \"{registry}\"\n\n\
         [metadata]\n\"checksum serde 1.0.100 ({registry})\" = \"{hex}\"\n\
         \"checksum local 0.2.0 ({registry})\" = \"<none>\"\n"
    );
    assert_eq!(
        read(one.as_bytes()),
        Ok(vec![
            locked("app", "0.1.0", None, false, &[&format!("serde 1.0.100 ({registry})")]),
            locked("serde", "1.0.100", Some(registry), true, &[]),
            locked("local", "0.2.0", Some(registry), false, &[]),
        ])
    );
    let git = "git+https://github.com/a/b?branch=main#0123456789abcdef0123456789abcdef01234567";
    for format in [3, 4] {
        let text = format!(
            "# This file is automatically @generated by Cargo.\nversion = {format}\n\n\
             [[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\n \"b\",\n \"serde\",\n]\n\n\
             [[package]]\nname = \"b\"\nversion = \"0.1.0\"\nsource = \"{git}\"\n\n\
             [[package]]\nname = \"serde\"\nversion = \"1.0.100\"\nsource = \"{registry}\"\nchecksum = \"{hex}\"\n"
        );
        assert_eq!(
            read(text.as_bytes()),
            Ok(vec![
                locked("app", "0.1.0", None, false, &["b", "serde"]),
                locked("b", "0.1.0", Some(git), false, &[]),
                locked("serde", "1.0.100", Some(registry), true, &[]),
            ]),
            "format {format}"
        );
    }
    let message = |text: &str| read(text.as_bytes()).map_err(|error| error.message);
    assert_eq!(
        message("version = 5\n"),
        Err("`Cargo.lock` format 5 is newer than the format 4 that subrosa reads".to_owned())
    );
    assert_eq!(
        message("[[package]]\nname = \"a\"\nversion = \"1.0.0\"\nchecksum = \"zz\"\n"),
        Err("`Cargo.lock` has no valid `checksum`".to_owned())
    );
}
