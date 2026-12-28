//! Loading native projects. Expected values are derived by
//! hand from the design page, never from the code under test.

use std::fs;

use super::{Allowance, CrateKind, DepClass, Edition, Patch, Project, Requirement, Scope, Source, Target, Toolchain};
use crate::format::semver::Bucket;

fn load(start: &std::path::Path) -> Result<Project, Vec<crate::diagnostic::Diagnostic>> {
    crate::sys::rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::load(runtime, start).await)
}

/// A directory tree under the system temp directory, removed on drop.
struct Scratch(crate::scratch::Scratch);

impl Scratch {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = crate::scratch::Scratch::new("project").unwrap();
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self(dir)
    }

    fn load(&self, start: &str) -> Result<Project, Vec<(&'static str, String)>> {
        load(&self.0.join(start)).map_err(|errors| {
            errors
                .into_iter()
                .map(|error| (error.code, error.message.clone()))
                .collect()
        })
    }
}

/// Every package of `project`, decoded before any names guard is taken.
fn decoded(project: &Project) -> Vec<crate::engine::Value<super::Package>> {
    project
        .packages
        .iter()
        .map(|package| package.decode().unwrap())
        .collect()
}

/// Contract: groups contain distinct declared features and have disjoint membership.
/// Catches undeclared members, repeated membership, singleton groups, and invalid names accepted as constraints.
/// Oracle: the literal manifest errors below. A valid group retains its declared order.
#[test]
fn feature_groups_retain_order_and_reject_invalid_membership() {
    let source = |groups: &str| {
        format!(
            "[package]\nname = \"a\"\n\n[features]\nfast = []\nsmall = []\nother = []\n\n[feature-groups]\n{groups}\n"
        )
    };
    let scratch = Scratch::new(&[
        ("subrosa.toml", &source("backend = [\"small\", \"fast\"]")),
        ("src/lib.rs", ""),
    ]);
    let project = scratch.load("").unwrap();
    let packages = decoded(&project);
    let names = project.names.read();
    let groups: Vec<_> = packages[0]
        .feature_groups
        .iter()
        .map(|(name, features)| {
            (
                names.text(*name),
                features.iter().map(|feature| names.text(*feature)).collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(groups, [("backend", vec!["small", "fast"])]);
    drop(names);
    for (groups, expected) in [
        (
            "backend = [\"fast\"]",
            vec![(
                "SR1003",
                "feature group `backend` requires at least two features".to_owned(),
            )],
        ),
        (
            "backend = [\"fast\", \"missing\"]",
            vec![(
                "SR1013",
                "feature group `backend` names `missing`, which is not a feature of this package".to_owned(),
            )],
        ),
        (
            "backend = [\"fast\", \"fast\"]",
            vec![("SR1003", "`fast` is listed twice in `feature group`".to_owned())],
        ),
        (
            "backend = [\"fast\", \"small\"]\nother = [\"small\", \"other\"]",
            vec![(
                "SR1013",
                "feature `small` belongs to both `backend` and `other`".to_owned(),
            )],
        ),
        (
            "\"bad/name\" = [\"fast\", \"small\"]",
            vec![("SR1005", "invalid feature group name `bad/name`".to_owned())],
        ),
    ] {
        fs::write(scratch.0.join("subrosa.toml"), source(groups)).unwrap();
        assert_eq!(scratch.load("").unwrap_err(), expected, "{groups}");
    }
}

fn package(project: &Project, name: &str) -> crate::engine::Value<super::Package> {
    let packages = decoded(project);
    let names = project.names.read();
    packages
        .into_iter()
        .find(|package| names.text(package.name) == name)
        .unwrap()
}

/// Contract: in a workspace, a bare dependency name resolves to a member, a crate of the
/// same package, or a shared requirement. A `package` key resolves in place of the name. A dependency written with a
/// requirement keeps its own. A name resolves to a library crate only, so an example named like a requirement,
/// written or shared, leaves the name to it. A `path` is relative to the manifest that writes it, and the records
/// hold it relative to the root. An entry for a platform can take the shared requirement beside one that writes the
/// same requirement (zed). Workspace fields are defaults that a member overrides. The directory conventions declare
/// crates. Catches a wrong lookup order, an ignored `package` key, and a written requirement resolved to the shared
/// one. Also catches a member's path kept as written, a shared path moved under the member, and a lost leading `..`.
/// Also catches missing defaults and defaults that override member values. Catches missed conventional crates and
/// `tests/` files other than `main.rs` treated as crates instead of modules. Catches requirements rejected or made
/// ambiguous by example names (tracing). Catches shared entries or repeated member entries counted as second sources.
/// An inactive alias still needs its lock entry. Rejecting it prevents the import of semver.
#[test]
fn workspace_names_resolve_to_members_crates_and_requirements() {
    let scratch = Scratch::new(&[
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nedition = \"2021\"\n\n\
             [workspace.deps]\nserde = \"1.0.219\"\nrand = \"0.9\"\nvendored = { path = \"vendor/x\" }\n",
        ),
        (
            "crates/core/subrosa.toml",
            "[package]\nname = \"core\"\nedition = \"2024\"\n",
        ),
        ("crates/core/src/lib.rs", ""),
        (
            "crates/engine/subrosa.toml",
            "[package]\nname = \"engine\"\n\n\
             [deps]\ncore = true\nserde = [\"derive\"]\nrand = \"0.8\"\nitoa = { version = \"1\", public = true }\n\
             vendored = true\nown = { path = \"./../../../vendor/x\" }\n\n\
             [build-deps]\nrandom = { package = \"rand\", public = true }\n\n\
             [test-deps]\nserde = [{ version = \"1.0.219\", when = \"cfg(unix)\" }, { when = \"cfg(windows)\" }]\n\
             data = [{ version = \"1\", package = \"serde_core\" }, \
                     { version = \"1\", package = \"serde\", when = \"cfg(any())\" }]\n\
             core = [{ when = \"cfg(unix)\" }, { when = \"cfg(windows)\" }]\n",
        ),
        ("crates/engine/src/lib.rs", ""),
        ("crates/engine/src/main.rs", ""),
        ("crates/engine/build.rs", ""),
        ("crates/engine/tests/main.rs", ""),
        ("crates/engine/tests/smoke.rs", ""),
        ("crates/engine/examples/rand.rs", ""),
        ("crates/engine/src/main/ignored.rs", ""),
    ]);
    let project = scratch.load("crates/engine/src").unwrap();
    assert_eq!(project.root, std::path::absolute(&scratch.0).unwrap());
    assert_eq!(package(&project, "core").edition, Edition::E2024);
    let engine = package(&project, "engine");
    let packages = decoded(&project);
    let n = project.names.read();
    let names: Vec<&str> = packages.iter().map(|package| n.text(package.name)).collect();
    assert_eq!(names, ["core", "engine"]);
    assert_eq!(engine.edition, Edition::E2021);
    let crates: Vec<(&str, CrateKind, &str)> = engine
        .crates
        .iter()
        .map(|krate| (n.text(krate.name), krate.kind, n.text(krate.path)))
        .collect();
    assert_eq!(
        crates,
        [
            ("engine", CrateKind::Lib, "src/lib.rs"),
            ("engine", CrateKind::Bin, "src/main.rs"),
            ("build-script-build", CrateKind::Build, "build.rs"),
            ("engine", CrateKind::Test, "tests/main.rs"),
            ("rand", CrateKind::Example, "examples/rand.rs"),
        ]
    );
    let requirement = |requirement: &Requirement| match &requirement.version {
        Some(version) => format!("{} {version}", n.text(requirement.name)),
        None => format!("{} {:?}", n.text(requirement.name), requirement.source),
    };
    let deps: Vec<(&str, DepClass, String)> = engine
        .deps
        .iter()
        .map(|dep| {
            let target = match &dep.target {
                Target::Member(name) => format!("member {}", n.text(*name)),
                Target::External(external) => requirement(external),
                Target::Crate(index) => format!("crate {index}"),
            };
            (n.text(dep.name), dep.class, target)
        })
        .collect();
    let expected = [
        ("core", DepClass::Normal, "member core"),
        ("serde", DepClass::Normal, "serde ^1.0.219"),
        ("rand", DepClass::Normal, "rand ^0.8"),
        ("itoa", DepClass::Normal, "itoa ^1"),
        ("vendored", DepClass::Normal, r#"vendored Path("vendor/x")"#),
        ("own", DepClass::Normal, r#"own Path("../vendor/x")"#),
        ("random", DepClass::Build, "rand ^0.9"),
        ("serde", DepClass::Test, "serde ^1.0.219"),
        ("serde", DepClass::Test, "serde ^1.0.219"),
        ("data", DepClass::Test, "serde_core ^1"),
        ("data", DepClass::Test, "serde ^1"),
        ("core", DepClass::Test, "member core"),
        ("core", DepClass::Test, "member core"),
    ];
    assert_eq!(
        deps,
        expected.map(|(name, class, target)| (name, class, target.to_owned()))
    );
    let shared: Vec<String> = project.domains[0].requirements.iter().map(requirement).collect();
    assert_eq!(shared, ["serde ^1.0.219", "rand ^0.9", r#"vendored Path("vendor/x")"#]);
    assert_eq!(engine.deps[1].spec().features, [n.get(b"derive").unwrap()]);
    assert!(engine.deps[3].spec().public && engine.deps[6].spec().public);
}

/// Contract: a lone package writes its requirements in its own deps tables,
/// also those of its crates. `rust-version`, `[toolchain]` (`channel`, here a release with no patch as
/// rustup takes it, `targets`, `std`, and `components`), `[profile]`, `[patch]`, and `[policy]` are in the records. An
/// omitted edition is 2024. A `[crates.*]` entry with `kind` and `path`
/// declares a crate whose deps are its own. Catches lone requirements lost,
/// crate-scoped dependencies attached to the package, and a legacy edition
/// default. Also catches a root setting that is dropped, read as another key,
/// or given another value. `[policy]` holds `min-publish-age` in seconds, and
/// each `[policy.allow]` entry with its buckets in version order and its
/// `expires` date at 00:00 UTC. A target name can hold a dot. `[vendor] dir` names a directory below
/// the root.
/// Catches a unit read with the wrong factor, unsorted buckets, an expiry off by
/// a day, and a dotted target name rejected.
#[test]
fn lone_package_writes_its_own_requirements() {
    let scratch = Scratch::new(&[
        (
            "subrosa.toml",
            "[package]\nname = \"tool\"\nrust-version = \"1.88\"\n\n\
             [deps]\nserde = { version = \"1\", features = [\"derive\"] }\n\n\
             [crates.tool-macros]\nkind = \"proc-macro\"\npath = \"macros/lib.rs\"\ndeps = { syn = \"2\" }\n\n\
             [toolchain]\nchannel = \"1.94\"\ntargets = [\"wasm32-unknown-unknown\", \"thumbv8m.main-none-eabi\"]\n\
             std = [\"wasm32-wasip1\"]\ncomponents = [\"rust-src\"]\n\n\
             [profile.dev]\nopt-level = \"s\"\nframe-pointers = true\n\n[patch]\nserde = { path = \"vendor/serde\" }\n\n\
             [policy]\nduplicates = \"deny\"\nrequired = [\"check\", \"msrv\"]\nmin-publish-age = \"2 weeks\"\n\n\
             [[policy.allow.duplicates]]\npackage = \"syn\"\nbuckets = [\"2\", \"0.15\", \"1\"]\nreason = \"imported\"\n\n\
             [[policy.allow.publish-age]]\nregistry = \"corp\"\nreason = \"reviewed\"\nexpires = 2026-11-01\n\n\
             [[policy.allow.unused-dependencies]]\npackage = \"tool\"\naliases = [\"serde\"]\nreason = \"kept\"\n\n\
             [vendor]\ndir = \"third_party/rust\"\n",
        ),
        ("src/main.rs", ""),
    ]);
    let project = scratch.load(".").unwrap();
    let packages = decoded(&project);
    let n = project.names.read();
    let tool = &packages[0];
    assert_eq!(tool.edition, Edition::E2024);
    assert_eq!(tool.rust_version.as_deref(), Some("1.88"));
    assert_eq!(
        project.settings.toolchain,
        Some(Toolchain {
            channel: Some("1.94".to_owned()),
            targets: vec![
                "wasm32-unknown-unknown".to_owned(),
                "thumbv8m.main-none-eabi".to_owned()
            ],
            std: vec!["wasm32-wasip1".to_owned()],
            components: vec!["rust-src".to_owned()],
            nightly: None,
        })
    );
    let settings = &project.settings;
    let dev = &settings.profiles[0].own;
    assert_eq!((dev.opt_level, dev.frame_pointers), (Some("s"), Some(true)));
    let patch = Patch {
        alias: None,
        domain: None,
        from: None,
        name: "serde".to_owned(),
        source: Source::Path("vendor/serde".to_owned()),
        version: None,
    };
    assert_eq!(settings.patches, [patch]);
    assert_eq!(
        (settings.duplicates, &*settings.required),
        (Some("deny"), &["check", "msrv"][..])
    );
    assert_eq!(settings.min_publish_age, Some(14 * 86_400));
    assert_eq!(settings.vendor.as_deref(), Some("third_party/rust"));
    let allow = [
        Allowance {
            rule: "duplicates",
            scope: Scope::Package("syn".to_owned()),
            buckets: vec![Bucket::Minor(15), Bucket::Major(1), Bucket::Major(2)],
            aliases: Vec::new(),
            reason: "imported".to_owned(),
            expires: None,
        },
        Allowance {
            rule: "publish-age",
            scope: Scope::Registry("corp".to_owned()),
            buckets: Vec::new(),
            aliases: Vec::new(),
            reason: "reviewed".to_owned(),
            // 2026-11-01 is day 20,758 after 1970-01-01 (Python `datetime.date`).
            expires: Some(20_758 * 86_400),
        },
        Allowance {
            rule: "unused-dependencies",
            scope: Scope::Package("tool".to_owned()),
            buckets: Vec::new(),
            aliases: vec!["serde".to_owned()],
            reason: "kept".to_owned(),
            expires: None,
        },
    ];
    assert_eq!(settings.allow, allow);
    let requirements: Vec<(&str, String, &Source)> = (tool.deps.iter())
        .map(|dep| match &dep.target {
            Target::External(requirement) => (
                n.text(requirement.name),
                requirement.version.as_ref().unwrap().to_string(),
                &requirement.source,
            ),
            other => panic!("{other:?} is not external"),
        })
        .collect();
    let registry = Source::Registry("crates-io".into());
    assert_eq!(
        requirements,
        [
            ("serde", "^1".to_owned(), &registry),
            ("syn", "^2".to_owned(), &registry)
        ]
    );
    assert!(project.domains[0].requirements.is_empty());
    assert_eq!(n.text(tool.crates[1].name), "tool-macros");
    assert_eq!(tool.crates[1].kind, CrateKind::ProcMacro);
    assert!(!tool.crates[1].discovered);
    assert_eq!(tool.deps[0].krate, None);
    assert_eq!(tool.deps[0].spec().features, [n.get(b"derive").unwrap()]);
    assert_eq!(tool.deps[1].krate, Some(1));
}

/// Contract: each rule of the native manifest is reported with its code and a message naming the offending item. An
/// `inherits` names a profile and reaches a built-in profile without cycles. A profile that only leads
/// into another cycle is not reported. A class table has no `panic` or `lto`. A `[toolchain] channel` is a release,
/// `stable`, `beta`, or a nightly with a full date, as rustup reads it. The `[policy]` and `[policy.allow]` rules
/// hold. Require a span within `i64` seconds, at least one bucket, each once, a reason, a date, and one
/// scope. Each rule has one entry per scope. `[vendor] dir` names a directory below the root, which `sr vendor`
/// replaces. `[target]` is root-only, its key is a condition of platform facts alone, its keys are `rustflags`
/// and `runner`, and its flags follow the rules of a profile, but a `--cfg` of a bare custom name is the legacy form.
/// A `runner` names a program by its path. An entry of `[env]` names no variable that
/// subrosa controls, in any case, also not `CLIPPY_ARGS`, and a path below the root. `[test]` is
/// root-only, and its keys hold whole seconds above 0 and a count. A group of `[test]` needs a selector
/// and a setting, and its keys hold selectors, counts, and `"all"`. A
/// publication key holds a pattern of the file selection, and a readme that is a path or `false`. The
/// key `nightly` of `[toolchain]` names a nightly, and a nightly `channel` makes it void. A custom toolchain takes no name of
/// a channel. It needs its release, and each archive needs a URL and a whole SHA-256. Only a domain selects it. The
/// `profile` of a domain exists.
/// Catches a rule silently accepted, reported
/// under the wrong code, or reported with a second error. Also catches a walk that never ends, and a cycle reported on
/// a profile outside it.
#[test]
fn rule_violations_are_coded() {
    let workspace = "[workspace]\nmembers = [\"m\", \"n\"]\n\n[workspace.deps]\nrand = \"0.9\"\n";
    let cases: &[(&str, &str, &str)] = &[
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = { artifact = [] }\n",
            "SR1003",
            "`artifact` needs at least one kind",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = { artifact = \"rlib\" }\n",
            "SR1003",
            "invalid artifact kind `rlib`",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = { artifact = \"cdylib:7tool\" }\n",
            "SR1005",
            "invalid crate name `7tool`: use ASCII letters, digits, `-`, and `_`, starting with a letter or `_`",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = { artifact = [\"bin\", \"bin\"] }\n",
            "SR1003",
            "`bin` is listed twice in `artifact`",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = { target = \"host\" }\n",
            "SR1003",
            "`target` requires `artifact`",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = { lib = false }\n",
            "SR1003",
            "`lib` requires `artifact`",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = { artifact = \"bin\", target = \"\" }\n",
            "SR1003",
            "`target` must be `host` or a target name",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = { artifact = \"bin\", target = \"custom.json\" }\n",
            "SR1003",
            "`target` must be `host` or a target name",
        ),
        (
            "[package]\nname = \"m\"\nedtion = \"2021\"\n",
            "SR1002",
            "unknown key `edtion` in [package]",
        ),
        (
            "[package]\nname = \"m\"\ninclude = [\"./src\"]\n",
            "SR1003",
            "`./src` in `include` is no pattern of a `.gitignore`: it is blank or a comment, or has an empty name, `.`, \
             or `..`, so it matches no path",
        ),
        (
            "[package]\nname = \"m\"\nexclude = [\"src/[ab\"]\n",
            "SR1003",
            "`src/[ab` in `exclude` is no pattern of a `.gitignore`: a `[` has no `]`, or names no class of characters",
        ),
        (
            "[package]\nname = \"m\"\nreadme = true\n",
            "SR1003",
            "`readme` must be a path or `false`, found a boolean",
        ),
        (
            "[package]\nname = \"m\"\nrust = \"1.88\"\n",
            "SR1002",
            "unknown key `rust` in [package]",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = { featurs = [\"a\"] }\n",
            "SR1002",
            "unknown key `featurs` in dependency `n`",
        ),
        (
            "[package]\nname = \"m\"\n\n[patch]\n",
            "SR1002",
            "`[patch]` is only allowed in the root manifest",
        ),
        (
            "[package]\nname = \"m\"\nedition = \"2027\"\n",
            "SR1003",
            "`edition` must be one of `2015`, `2018`, `2021`, `2024`, found `2027`",
        ),
        (
            "[package]\nname = \"m\"\nrust-version = \"1.x\"\n",
            "SR1003",
            "`rust-version` is a Rust release such as \"1.85\", found `1.x`",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nn = \"1\"\n",
            "SR1007",
            "`n` is part of this workspace, so it takes no version",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nx = \"1\"\n\n[crates.x]\nkind = \"proc-macro\"\npath = \"x.rs\"\n",
            "SR1007",
            "`x` is part of this workspace, so it takes no version",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nx = [{ version = \"1\", package = \"y\" }, { when = \"cfg(unix)\" }]\n",
            "SR1003",
            "the entries of `x` name more than one source",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nx = [{ version = \"1\" }, { git = \"https://example.com/x\", rev = \"abc123\", when = \"cfg(unix)\" }]\n",
            "SR1003",
            "the entries of `x` name more than one source",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nx = { version = \"1\", rev = \"abc123\" }\n",
            "SR1003",
            "`x` needs exactly one source: `version` (with an optional `registry`), `git` with \
             one of `rev`, `tag`, or `branch`, or `path`",
        ),
        (
            "[package]\nname = \"m\"\n\n[crates.1x]\nkind = \"lib\"\npath = \"x.rs\"\n",
            "SR1005",
            "invalid crate name `1x`: use ASCII letters, digits, `-`, and `_`, starting with a letter or `_`",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nserde = true\n",
            "SR1006",
            "no crate, member, or shared requirement is named `serde`",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\ntool = true\n\n[crates.tool]\nkind = \"bin\"\npath = \"tool.rs\"\n",
            "SR1006",
            "no crate, member, or shared requirement is named `tool`",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\n\"acme/x\" = true\n",
            "SR1005",
            "`acme/x`: `/` is reserved for registry namespaces",
        ),
        (
            "[package]\nname = \"m\"\n\n[deps]\nx = { version = \"1\", package = \"acme/x\" }\n",
            "SR1005",
            "`acme/x`: `/` is reserved for registry namespaces",
        ),
        (
            "[package]\nname = \"m\"\n\n[lints]\nx = { level = \"loud\" }\n",
            "SR1003",
            "`level` must be one of `allow`, `warn`, `deny`, `forbid`, `force-warn`, found `loud`",
        ),
        (
            "[package]\nname = \"m\"\n\n[lints]\nworkspace = true\n",
            "SR1003",
            "`workspace` of `[lints]` takes only `false`",
        ),
        (
            "[package]\nname = \"m\"\n\n[crates.m]\nkind = [\"lib\", \"bin\"]\npath = \"src/lib.rs\"\n",
            "SR1003",
            "a `kind` list holds only `lib`, `cdylib`, and `staticlib`, found `bin`",
        ),
        (
            "[package]\nname = \"m\"\n\n[crates.m]\nkind = [\"lib\", \"lib\"]\npath = \"src/lib.rs\"\n",
            "SR1003",
            "`lib` is listed twice in `kind`",
        ),
        (
            "[package]\nname = \"m\"\ndiscover = [\"lib\", \"cdylib\"]\n",
            "SR1003",
            "`discover` must be one of `lib`, `bin`, `test`, `bench`, `example`, `build`, found `cdylib`",
        ),
        (
            "[package]\nname = \"m\"\ndefault-run = \"tool\"\n\n[crates.tool]\nkind = \"example\"\npath = \"tool.rs\"\n",
            "SR1003",
            "`default-run` names `tool`, which is no binary of `m`",
        ),
        (
            "[package]\nname = \"m\"\n\n[target.\"cfg(unix)\"]\nrustflags = []\n",
            "SR1002",
            "`[target]` is only allowed in the root manifest",
        ),
        (
            "[package]\nname = \"m\"\n\n[test]\nretries = 1\n",
            "SR1002",
            "`[test]` is only allowed in the root manifest",
        ),
        (
            "[package]\nname = \"m\"\n\n[format]\nengine = \"rustfmt\"\n",
            "SR1002",
            "`[format]` is only allowed in the root manifest",
        ),
    ];
    for (member, code, message) in cases {
        let scratch = Scratch::new(&[
            ("subrosa.toml", workspace),
            ("m/subrosa.toml", member),
            ("n/subrosa.toml", "[package]\nname = \"n\"\n"),
        ]);
        let errors = scratch.load("m").unwrap_err();
        assert_eq!(errors, [(*code, (*message).to_owned())], "{member}");
    }
    let roots: &[(&str, &str, &str)] = &[
        ("[test]\nretry = 1\n", "SR1002", "unknown key `retry` in [test]"),
        (
            "[format]\nengine = \"rsc\"\n",
            "SR1003",
            "`engine` must be one of `native`, `rustfmt`, found `rsc`",
        ),
        (
            "[lints]\nworkspace = false\n",
            "SR1003",
            "the root `[lints]` take no `workspace`",
        ),
        (
            "[test.groups.db]\nthreads = 1\n",
            "SR1004",
            "`[test.groups.db]` takes no test: give `tests` at least one selector",
        ),
        (
            "[test.groups.db]\ntests = [\"crate:x\"]\n",
            "SR1004",
            "`[test.groups.db]` sets nothing: give it `threads`, `cores`, `timeout`, `slow`, `retries`, `fixtures`, or `process`",
        ),
        (
            "[test.groups.db]\ntests = [\"test:one\"]\nfixtures = [\"SERVER=m/server\"]\n",
            "SR1003",
            "the selector `test:one` of `[test.groups.db]` must select whole binaries for `fixtures`",
        ),
        (
            "[test.groups.db]\ntests = [\"crate:x\"]\nfixtures = [\"PATH=m/server\"]\n",
            "SR1003",
            "a fixture needs `NAME=PACKAGE/BIN` with a free variable name",
        ),
        (
            "[test.groups.db]\ntests = [\"crate:x\"]\nprocess = \"one\"\n",
            "SR1003",
            "`process` must be `\"each\"` or `\"shared\"`",
        ),
        (
            "[test.groups.db]\ntests = [\"crate:x\", \"crate:y !slow\", \"test:a\"]\nprocess = \"shared\"\n",
            "SR1003",
            "the selector `crate:y !slow` of `[test.groups.db]` names a test, and `process` sets how each case of a test \
             binary runs\nthe selector `test:a` of `[test.groups.db]` names a test, and `process` sets how each case of \
             a test binary runs",
        ),
        (
            "[test.groups.db]\ntests = [\"crate:x\"]\nthreads = 1\nlimit = 1\n",
            "SR1002",
            "unknown key `limit` in [test.groups.db]",
        ),
        (
            "[test.groups.\"two words\"]\ntests = [\"kind:nope\", \" \"]\nthreads = 1\n",
            "SR1003",
            "a selector of `tests` of `[test.groups.\"two words\"]`: `nope` is no kind of a test: write one of lib, bin, \
             proc-macro, cdylib, staticlib, test, bench, example, ui, fuzz, doctest\n\
             a selector of `tests` of `[test.groups.\"two words\"]` is empty",
        ),
        (
            "[test.groups.db]\ntests = [\"crate:x\", \"kind:nope\"]\nthreads = 0\ncores = \"some\"\nslow = 0\n",
            "SR1003",
            "a selector of `tests` of `[test.groups.db]`: `nope` is no kind of a test: write one of lib, bin, proc-macro, \
             cdylib, staticlib, test, bench, example, ui, fuzz, doctest\n`threads` must be a count above 0, found 0\n\
             `cores` must be a count above 0, or `\"all\"`\n`slow` must be a whole number of seconds above 0, found 0",
        ),
        (
            "[test]\ntimeout = 0\nslow = 4294967296\nretries = -1\n",
            "SR1003",
            "`timeout` must be a whole number of seconds above 0, found 0\n`slow` must be a whole number of seconds \
             above 0, found 4294967296\n`retries` must be a count of 0 or more, found -1",
        ),
        (
            "[test]\nselect = [\"!package:lab\", \"test:\"]\n",
            "SR1003",
            "`select` of `[test]`: the term `test:` names no pattern",
        ),
        (
            "[env]\nOUT_DIR = \"x\"\ncargo_home = \"y\"\nCLIPPY_ARGS = \"--no-deps\"\n",
            "SR1005",
            "`OUT_DIR` is a variable that subrosa controls, or that no host can hold\n`cargo_home` is a variable that subrosa \
             controls, or that no host can hold\n`CLIPPY_ARGS` is a variable that subrosa controls, or that no host \
             can hold",
        ),
        (
            "[env]\nDATA = { path = \"../shared\" }\n",
            "SR1003",
            "`DATA` must name the root or a path below it, found `../shared`",
        ),
        (
            "[toolchain]\nchannel = \"nightly-2026-1-5\"\n",
            "SR1003",
            "`nightly-2026-1-5` is not a release (\"1.92.0\" or \"1.92\"), `stable`, `beta`, `nightly`, or `nightly-YYYY-MM-DD`",
        ),
        (
            "[toolchain]\nnightly = \"nightly-2026-1-5\"\n",
            "SR1003",
            "`nightly-2026-1-5` is not `nightly` or `nightly-YYYY-MM-DD`",
        ),
        (
            "[toolchain]\nchannel = \"nightly-2026-10-15\"\nnightly = \"nightly\"\n",
            "SR1003",
            "a nightly `channel` serves the `nightly` role, so `nightly` has no effect",
        ),
        (
            "[profile.fast]\ninherits = \"quick\"\n",
            "SR1003",
            "profile `quick` does not exist",
        ),
        (
            "[profile.a]\ninherits = \"b\"\n\n[profile.b]\ninherits = \"c\"\n\n[profile.c]\ninherits = \"b\"\n\n\
             [profile.d]\ninherits = \"d\"\n",
            "SR1003",
            "profile `b` inherits itself\nprofile `c` inherits itself\nprofile `d` inherits itself",
        ),
        (
            "[profile.dev.host]\npanic = \"abort\"\n",
            "SR1002",
            "unknown key `panic` in [profile.dev.host]",
        ),
        (
            "[toolchain]\ntargets = [\"x86_64-unknown-linux-gnu\", \"my.json\", \"x86_64-unknown-linux-gnu\"]\n",
            "SR1003",
            "`my.json` is not the name of a target\n`x86_64-unknown-linux-gnu` is listed twice in `targets`",
        ),
        (
            "[policy]\nmin-publish-age = \"7days\"\n",
            "SR1003",
            "`min-publish-age` must be \"0\" or a number and `minutes`, `hours`, `days`, or `weeks`, found `7days`",
        ),
        (
            "[policy]\nmin-publish-age = \"1 month\"\n",
            "SR1003",
            "`min-publish-age` must be \"0\" or a number and `minutes`, `hours`, `days`, or `weeks`, found `1 month`",
        ),
        (
            "[policy]\nmin-publish-age = \"-1 days\"\n",
            "SR1003",
            "`min-publish-age` must be \"0\" or a number and `minutes`, `hours`, `days`, or `weeks`, found `-1 days`",
        ),
        (
            "[policy]\nmin-publish-age = \"15250284452472 weeks\"\n",
            "SR1003",
            "`min-publish-age` must be \"0\" or a number and `minutes`, `hours`, `days`, or `weeks`, found \
             `15250284452472 weeks`",
        ),
        (
            "[policy.allow]\nduplicate = []\n",
            "SR1002",
            "unknown key `duplicate` in [policy.allow]",
        ),
        (
            "[[policy.allow.duplicates]]\npackage = \"syn\"\nbuckets = [\"1\", \"01\", \"1\"]\nreason = \"\"\n",
            "SR1003",
            "invalid bucket `01`: write a bucket such as `1`, `0.9`, or `0.0.3`\n`1` is listed twice in `buckets`\n\
             `reason` must say why the entry holds",
        ),
        (
            "[[policy.allow.duplicates]]\npackage = \"syn\"\nbuckets = []\nreason = \"r\"\n",
            "SR1003",
            "`buckets` names at least one bucket of the duplicate",
        ),
        (
            "[[policy.allow.duplicates]]\npackage = \"syn\"\nregistry = \"corp\"\nbuckets = [\"1\", \"2\"]\nreason = \"r\"\n",
            "SR1002",
            "unknown key `registry` in an entry of `policy.allow.duplicates`",
        ),
        (
            "[[policy.allow.duplicates]]\nbuckets = [\"1\", \"2\"]\n",
            "SR1004",
            "an entry of `policy.allow.duplicates` needs `package`\nan entry of `policy.allow.duplicates` needs a `reason`",
        ),
        (
            "[[policy.allow.unused-dependencies]]\npackage = \"a\"\naliases = [\"x\", \"x\"]\nreason = \"r\"\n",
            "SR1003",
            "`x` is listed twice in `aliases`",
        ),
        (
            "[[policy.allow.unused-dependencies]]\npackage = \"a\"\naliases = [\"x\"]\nreason = \"r\"\nexpires = 2026-11-01\n",
            "SR1002",
            "unknown key `expires` in an entry of `policy.allow.unused-dependencies`",
        ),
        (
            "[[policy.allow.unused-dependencies]]\npackage = \"a\"\nregistry = \"corp\"\naliases = [\"x\"]\nreason = \"r\"\n",
            "SR1002",
            "unknown key `registry` in an entry of `policy.allow.unused-dependencies`",
        ),
        (
            "[[policy.allow.unused-dependencies]]\npackage = \"a\"\nreason = \"r\"\n",
            "SR1004",
            "an entry of `policy.allow.unused-dependencies` needs `aliases`",
        ),
        (
            "[[policy.allow.publish-age]]\npackage = \"a\"\nreason = \"r\"\nexpires = 2026-11-01T00:00:00Z\n",
            "SR1003",
            "`expires` must be a date such as 2026-11-01",
        ),
        (
            "[[policy.allow.publish-age]]\npackage = \"a\"\nregistry = \"b\"\nreason = \"r\"\n",
            "SR1003",
            "an entry of `policy.allow.publish-age` takes `package` or `registry`, not both",
        ),
        (
            "[[policy.allow.publish-age]]\npackage = \"a\"\nreason = \"r\"\n\n\
             [[policy.allow.publish-age]]\npackage = \"a\"\nreason = \"s\"\n",
            "SR1003",
            "`a` has two entries in `[policy.allow] publish-age`",
        ),
        (
            "[vendor]\ndir = \"../shared\"\n",
            "SR1003",
            "`dir` must name a directory below the root, not `../shared`",
        ),
        (
            "[toolchains.stable]\nrelease = \"1.97\"\n",
            "SR1005",
            "`stable` is a channel of Rust, and no custom toolchain takes its name",
        ),
        (
            "[toolchains.vendor]\n",
            "SR1004",
            "`[toolchains.vendor]` needs `release`",
        ),
        (
            "[toolchains.vendor]\nrelease = \"1.97.0-dev\"\n",
            "SR1003",
            "`release` is a Rust release such as \"1.85\", found `1.97.0-dev`",
        ),
        (
            "[toolchains.vendor]\nrelease = \"1.97\"\n\n[toolchains.vendor.archives.x86_64-unknown-linux-gnu]\nurl = \"a.tar.gz\"\nsha256 = \"85070d82\"\n",
            "SR1003",
            "`url` of `[toolchains.vendor.archives.x86_64-unknown-linux-gnu]` takes a URL with `https://`\n\
             `sha256` of `[toolchains.vendor.archives.x86_64-unknown-linux-gnu]` takes a SHA-256 of 64 lowercase hex digits",
        ),
        (
            "[toolchains.vendor]\nrelease = \"1.97\"\n\n[toolchains.vendor.archives.x86_64-unknown-linux-gnu]\nurl = \"https://a.example/a.tar.gz\"\n",
            "SR1004",
            "`[toolchains.vendor.archives.x86_64-unknown-linux-gnu]` needs `sha256`",
        ),
        (
            "[toolchain]\nchannel = \"vendor\"\n\n[toolchains.vendor]\nrelease = \"1.97\"\n",
            "SR1003",
            "`vendor` is not a release (\"1.92.0\" or \"1.92\"), `stable`, `beta`, `nightly`, or `nightly-YYYY-MM-DD`",
        ),
        (
            "[domains.guest]\nmembers = [\"m\"]\nprofile = \"fast\"\n",
            "SR1003",
            "profile `fast` does not exist",
        ),
        (
            "[target.sbpfv3-solana-solana]\ntoolchain = \"nightly\"\nprofile = \"fast\"\n",
            "SR1003",
            "`[toolchains]` has no toolchain `nightly`\nprofile `fast` does not exist",
        ),
        (
            "[target.\"cfg(unix)\"]\ntoolchain = \"vendor\"\nprofile = \"release\"\n\n[toolchains.vendor]\nrelease = \"1.97\"\n",
            "SR1003",
            "`toolchain` of `[target.\"cfg(unix)\"]` needs the triple of one target, not a condition\n\
             `profile` of `[target.\"cfg(unix)\"]` needs the triple of one target, not a condition",
        ),
        (
            "[vendor]\n",
            "SR1004",
            "`[vendor]` needs `dir`, the directory of the sources of each lock",
        ),
        (
            "[target.\"cfg(any(debug_assertions, tokio_unstable, unix))\"]\nrustflags = []\n",
            "SR1014",
            "`debug_assertions` describes a build, not a platform\n`tokio_unstable` is no fact of a target",
        ),
        (
            "[target.\"cfg(unix\"]\nrustflags = []\n",
            "SR1003",
            "`cfg(unix` is not a platform condition: a cfg expression starts with `cfg(` and ends with `)`",
        ),
        (
            "[target.x86_64-pc-windows-msvc]\nlinker = \"\"\n",
            "SR1003",
            "`linker` must name a program",
        ),
        (
            "[target.\"cfg(unix)\"]\nrunner = [\"\"]\n\n[target.\"cfg(windows)\"]\nrunner = []\n",
            "SR1003",
            "`runner` must name a program\n`runner` must name a program",
        ),
        (
            "[target.\"cfg(windows)\"]\nrustflags = [\"-C\", \"target-feature=+crt-static\", \"-Copt-level=3\"]\n",
            "SR1015",
            "`-C opt-level` has a typed home: the profile key `opt-level`",
        ),
        (
            "[target.\"cfg(unix)\"]\nrustflags = [\"--cfg\", \"tokio_unstable\", \"--cfg\", \"backend=\\\"wasm\\\"\", \
             \"--cfg=unix\"]\n",
            "SR1015",
            "`--cfg` has a typed home: the `cfg` of a profile or of a dependency",
        ),
    ];
    for (root, code, messages) in roots {
        let scratch = Scratch::new(&[
            ("subrosa.toml", &format!("{workspace}\n{root}")),
            ("m/subrosa.toml", "[package]\nname = \"m\"\n"),
            ("n/subrosa.toml", "[package]\nname = \"n\"\n"),
        ]);
        let errors = scratch.load("m").unwrap_err();
        let expected: Vec<_> = messages.lines().map(|message| (*code, message.to_owned())).collect();
        assert_eq!(errors, expected, "{root}");
    }
}

/// Contract: the root key `subrosa-version` names the oldest subrosa that reads the project. subrosa reads it before the
/// strict parse, so a root that needs a newer subrosa is SR1024 alone: no unknown key of that subrosa, and no member read. A
/// release at or below this subrosa keeps each rule. The value is a release, and a member cannot take the key. Catches a
/// strict parse that runs first, a member read before the check, a check that refuses this subrosa itself, and the key
/// taken in a member. Oracle: the version of this package, and `99.1` read by hand as the release `99.1.0`.
#[test]
fn a_root_names_the_oldest_sr_that_reads_it() {
    let required = format!(
        "`subrosa.toml` requires subrosa 99.1.0, and this is subrosa {}",
        crate::VERSION
    );
    let newer = Scratch::new(&[
        (
            "subrosa.toml",
            "subrosa-version = \"99.1\"\n\n[workspace]\nmembers = [\"m\"]\nfuture = true\n\n[future]\n",
        ),
        ("m/subrosa.toml", "[package]\nname = \"m\"\nfuture = true\n"),
    ]);
    assert_eq!(newer.load("m").unwrap_err(), [("SR1024", required.clone())]);
    let lone = Scratch::new(&[(
        "subrosa.toml",
        "subrosa-version = \"99.1.0\"\n\n[package]\nname = \"m\"\nfuture = true\n",
    )]);
    assert_eq!(lone.load("").unwrap_err(), [("SR1024", required)]);
    let cases = [
        (
            format!("subrosa-version = \"{}\"\n\n[future]\n", crate::VERSION),
            "SR1002",
            "unknown key `future` in the manifest",
        ),
        (
            "subrosa-version = \"next\"\n".to_owned(),
            "SR1003",
            "`subrosa-version` is a release of subrosa such as \"0.2\", found `next`",
        ),
    ];
    for (root, code, message) in cases {
        let scratch = Scratch::new(&[("subrosa.toml", &format!("{root}\n[package]\nname = \"m\"\n"))]);
        assert_eq!(scratch.load("").unwrap_err(), [(code, message.to_owned())], "{root}");
    }
    let member = Scratch::new(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"m\"]\n"),
        (
            "m/subrosa.toml",
            "subrosa-version = \"0.1\"\n\n[package]\nname = \"m\"\n",
        ),
    ]);
    let refused = "`subrosa-version` is only allowed in the root manifest".to_owned();
    assert_eq!(member.load("m").unwrap_err(), [("SR1002", refused)]);
}

/// Contract: the `rustflags` of a profile are read as rustc reads
/// its command line. An option with a typed home is SR1015, which names the
/// home. An option that subrosa sets for every invocation is SR1015.
/// `target-cpu=native` is SR1008. This applies in each spelling that rustc
/// accepts:
/// - clustered short options
/// - a value inline, or in the next argument whatever it starts with
/// - `--long=value`
/// - `--` that ends the options
/// - `_` for `-` in codegen keys
///
/// Options with no home yet pass. Catches a spelling that gets through, a value read as an option, and coverage or a
/// sanitizer in `rustflags`, which would reach each class.
#[test]
fn rustflags_options_with_another_home_are_rejected() {
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            r#""-gO""#,
            &[
                ("SR1015", "`-g` has a typed home: the profile key `debug`"),
                ("SR1015", "`-O` has a typed home: the profile key `opt-level`"),
            ],
        ),
        (
            r#""-OCpanic=abort""#,
            &[
                ("SR1015", "`-O` has a typed home: the profile key `opt-level`"),
                ("SR1015", "`-C panic` has a typed home: the profile key `panic`"),
            ],
        ),
        (
            r#""-C", "codegen_units=4", "--codegen=force_frame_pointers=yes""#,
            &[
                (
                    "SR1015",
                    "`-C codegen-units` has a typed home: the profile key `codegen-units`",
                ),
                (
                    "SR1015",
                    "`--codegen force-frame-pointers` has a typed home: the profile key `frame-pointers`",
                ),
            ],
        ),
        (
            r#""--cfg", "tokio_unstable", "--check-cfg=cfg(x)", "--edition=2021""#,
            &[
                (
                    "SR1015",
                    "`--cfg` has a typed home: the `cfg` of a profile or of a dependency",
                ),
                ("SR1015", "`--check-cfg` has a typed home: `[cfg]`"),
                ("SR1015", "`--edition` has a typed home: `edition`"),
            ],
        ),
        (
            r#""-Dwarnings", "--cap-lints", "warn", "--force-warn=clippy::cargo", "-gW", "unused""#,
            &[
                ("SR1015", "`-D` has a typed home: `[lints]`"),
                ("SR1015", "`--cap-lints` has a typed home: `[lints]`"),
                ("SR1015", "`--force-warn` has a typed home: `[lints]`"),
                ("SR1015", "`-g` has a typed home: the profile key `debug`"),
                ("SR1015", "`-W` has a typed home: `[lints]`"),
            ],
        ),
        (
            r#""--crate-name", "-O", "-C", "metadata=abc""#,
            &[
                ("SR1015", "`--crate-name` is set by subrosa for every invocation"),
                ("SR1015", "`-C metadata` is set by subrosa for every invocation"),
            ],
        ),
        (
            r#""-Cinstrument_coverage""#,
            &[(
                "SR1015",
                "`-C instrument-coverage` has a typed home: the built-in profile `coverage` (`sr test --coverage`)",
            )],
        ),
        (
            r#""-Zsanitizer=address", "-Z", "sanitizer=leak""#,
            &[
                ("SR1015", "`-Z sanitizer` has a typed home: the option `--sanitize`"),
                ("SR1015", "`-Z sanitizer` has a typed home: the option `--sanitize`"),
            ],
        ),
        (
            r#""-Ctarget_cpu=native""#,
            &[(
                "SR1008",
                "`target-cpu=native` is machine-local and cannot be a project flag",
            )],
        ),
        (
            r#""-C", "-O", "-l", "-g", "-Zshare-generics=y", "-Ctarget-cpu=x86-64-v3", "--", "-O""#,
            &[],
        ),
    ];
    for &(flags, expected) in cases {
        let root = format!("[workspace]\nmembers = [\"m\"]\n\n[profile.dev]\nrustflags = [{flags}]\n");
        let scratch = Scratch::new(&[("subrosa.toml", &root), ("m/subrosa.toml", "[package]\nname = \"m\"\n")]);
        let found = scratch.load(".").err().unwrap_or_default();
        let expected: Vec<(&str, String)> = expected
            .iter()
            .map(|&(code, message)| (code, message.to_owned()))
            .collect();
        assert_eq!(found, expected, "{flags}");
    }
}

/// Contract: explicit link and split-debug flags keep the user's output policy, on a Mac and with the MSVC linker. The
/// entry of the MSVC linker serves an argument with no path in it, because it starts the linker in another directory.
/// Catches a codegen spelling that bypasses the fallback, an option value mistaken for a codegen option, and a map file
/// that the linker writes into another directory. Oracle: rustc's option rules, with literal link and split-debug keys
/// in each accepted spelling, and the link options in the documentation of MSVC.
#[test]
fn explicit_link_flags_keep_the_existing_output_policy() {
    let cases: &[(&[&str], [bool; 2])] = &[
        (&["-Clinker=clang"], [true, true]),
        (&["-C", "linker_flavor=darwin"], [true, true]),
        (&["--codegen=link-arg=-dead_strip"], [true, true]),
        (&["--codegen", "split-debuginfo=packed"], [true, true]),
        (&["-Csplit_debuginfo=off"], [true, true]),
        (
            &[
                "-Clink-args=/DELAYLOAD:userenv.dll delayimp.lib",
                "-Clink_arg=-stack:8000000",
            ],
            [true, false],
        ),
        (&["-Clink-args=/STACK:8000000 /MAP:out.map"], [true, true]),
        (&["-Clink-arg=/DEFAULTLIB:libs/one.lib"], [true, true]),
        (&["-Clink-arg=@link.rsp"], [true, true]),
        (&["-Ctarget-cpu=generic"], [false, false]),
        (&["-L", "-Clinker=clang"], [false, false]),
        (&["--", "-Clinker=clang"], [false, false]),
        (&["-Z", "linker=clang"], [false, false]),
    ];
    for &(flags, expected) in cases {
        let flag = || flags.iter().copied();
        assert_eq!(
            [super::custom_link(flag()), super::custom_msvc_link(flag())],
            expected,
            "{flags:?}"
        );
    }
}

/// Contract: discovery walks up to the root. A package inside a workspace that does not list it is SR1009. A nearest
/// `Cargo.toml` with no `subrosa.toml` is the root of a trial (overview §3.3, "Trial"), and its load before a trial
/// lowers it is SR1010. Catches a package outside the member list treated as a lone package, a Cargo project loaded as
/// empty, and the load of a trial that names a missing `subrosa.toml` (SR1001) in place of `sr import`.
#[test]
fn discovery_rejects_strangers_and_cargo_projects() {
    let scratch = Scratch::new(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
        ("crates/a/subrosa.toml", "[package]\nname = \"a\"\n"),
        ("tools/x/subrosa.toml", "[package]\nname = \"x\"\n"),
        ("legacy/Cargo.toml", "[package]\nname = \"legacy\"\n"),
    ]);
    let project = scratch.load("crates/a").unwrap();
    let a = project.packages[0].decode().unwrap();
    assert_eq!(project.names.read().text(a.name), "a");
    let stranger = scratch.load("tools/x").unwrap_err();
    assert_eq!(stranger[0].0, "SR1009");
    let cargo = scratch.load("legacy").unwrap_err();
    assert_eq!(cargo[0].0, "SR1010");
}

/// Contract: the members are the directories that the patterns match, each once,
/// in path order, whatever the order of the patterns. Catches a member that two patterns match loaded twice
/// (a false SR1011), and packages in the order of the patterns.
#[test]
fn members_are_unique_and_in_path_order() {
    let scratch = Scratch::new(&[
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"b\", \"crates/*\", \"a\", \"crates/x\"]\n",
        ),
        ("a/subrosa.toml", "[package]\nname = \"a\"\n"),
        ("b/subrosa.toml", "[package]\nname = \"b\"\n"),
        ("crates/x/subrosa.toml", "[package]\nname = \"x\"\n"),
        ("crates/y/subrosa.toml", "[package]\nname = \"y\"\n"),
    ]);
    let project = scratch.load(".").unwrap();
    let packages = decoded(&project);
    let names = project.names.read();
    let names: Vec<&str> = packages.iter().map(|package| names.text(package.name)).collect();
    assert_eq!(names, ["a", "b", "x", "y"]);
}

/// A dot can position a root package only in `workspace.members`.
/// Changing the path grammar would also accept a virtual root, a domain member or a nested path.
#[test]
fn a_root_position_requires_a_workspace_package() {
    for (package, members, extra) in [
        ("", "'a','.'", ""),
        ("[package]\nname='root'\n", "'a'", "[domains.other]\nmembers=['.']\n"),
        ("[package]\nname='root'\n", "'a','!.'", ""),
        ("[package]\nname='root'\n", "'./a'", ""),
    ] {
        let root = format!("{package}[workspace]\nmembers=[{members}]\n{extra}");
        let scratch = Scratch::new(&[("subrosa.toml", &root), ("a/subrosa.toml", "[package]\nname='a'\n")]);
        let errors = scratch.load(".").expect_err("invalid root position");
        assert_eq!(errors.iter().map(|e| e.0).collect::<Vec<_>>(), ["SR1011"], "{root}");
    }
}

/// Contract: a `!` entry of `members` names a directory that holds no member. No pattern
/// takes it or a directory below it, also with a name after a `*`. Each package below it is a root of its own, as Cargo
/// takes a package below an `exclude` entry. A `!` entry is a path of names, and a domain takes none (SR1011). A literal
/// pattern below a `!` entry is SR1011. Discovery takes only the entries that the lowering takes, so a start in a member
/// gives the error of the root. Catches a glob that takes the directory, a false SR1009 in it, and a name after a `*`
/// that escapes the entry. Also catches a member that a `!` entry drops with no error. Also catches an entry that only discovery
/// trusts. Oracle: the manifests below, by hand.
#[test]
fn a_bang_entry_of_members_holds_no_member() {
    let members = |entries: &str| format!("[workspace]\nmembers = [{entries}]\n");
    let fixture = [
        ("crates/a/subrosa.toml", "[package]\nname = \"a\"\n"),
        ("crates/b/subrosa.toml", "[package]\nname = \"b\"\n"),
        ("crates/fixture/subrosa.toml", "[package]\nname = \"fixture\"\n"),
        ("crates/fixture/inner/subrosa.toml", "[package]\nname = \"inner\"\n"),
        ("packages/foo/rust/subrosa.toml", "[package]\nname = \"foo\"\n"),
        ("packages/bar/rust/subrosa.toml", "[package]\nname = \"bar\"\n"),
    ];
    let root = members("\"crates/*\", \"packages/*/rust\", \"!crates/fixture\", \"!packages/foo/rust\"");
    let scratch = Scratch::new(&[[("subrosa.toml", root.as_str())].as_slice(), &fixture].concat());
    // The root of the project at `start`, relative to the scratch directory, and the name of each of its packages.
    let loaded = |start: &str| {
        let project = scratch.load(start).unwrap();
        let names = project.names.read();
        let packages: Vec<String> = (decoded(&project).iter())
            .map(|package| names.text(package.name).to_owned())
            .collect();
        let real = fs::canonicalize(&*scratch.0).unwrap();
        let dir = fs::canonicalize(&project.root).unwrap();
        (
            dir.strip_prefix(real).unwrap().to_string_lossy().replace('\\', "/"),
            packages,
        )
    };
    let own = |dir: &str, packages: &[&str]| (dir.to_owned(), packages.iter().map(|name| (*name).to_owned()).collect());
    assert_eq!(loaded("."), own("", &["a", "b", "bar"]));
    for (dir, name) in [
        ("crates/fixture", "fixture"),
        ("crates/fixture/inner", "inner"),
        ("packages/foo/rust", "foo"),
    ] {
        assert_eq!(loaded(dir), own(dir, &[name]), "{dir}");
    }
    for (entries, message) in [
        (
            members("\"crates/*\", \"!crates/*\""),
            "`!crates/*` is not a `!` entry: a relative path of names, with no `*`",
        ),
        (
            members("\"crates/*\", \"!\""),
            "`!` is not a `!` entry: a relative path of names, with no `*`",
        ),
        (
            members("\"crates/*\", \"!crates/fixture/\""),
            "`!crates/fixture/` is not a `!` entry: a relative path of names, with no `*`",
        ),
        (
            members("\"crates/*\", \"!crates\\\\fixture\""),
            "`!crates\\fixture` is not a `!` entry: a relative path of names, with no `*`",
        ),
        (
            members("\"crates/a\", \"crates/fixture/inner\", \"!crates/fixture\""),
            "`members` names `crates/fixture/inner`, and the `!` entry `!crates/fixture` names it or a directory above it",
        ),
        (
            members("\"crates/*\"") + "\n[domains.edge]\nmembers = [\"!crates/a\"]\n",
            "`!crates/a` is no pattern of a domain: a `!` entry belongs in `[workspace] members`",
        ),
    ] {
        let scratch = Scratch::new(&[[("subrosa.toml", entries.as_str())].as_slice(), &fixture].concat());
        for start in [".", "crates/a"] {
            assert_eq!(
                scratch.load(start).unwrap_err(),
                [("SR1011", message.to_owned())],
                "{entries} {start}"
            );
        }
    }
}

/// Contract: the features, cfgs, and name lists of a package follow the native manifest
/// within one file:
/// - `x/f` is always weak, so the `x?/f` of Cargo is SR1013.
/// - `dep:x` names an optional dependency, and some `dep:` enables each
///   optional dependency.
/// - `x/f` can forward a feature to a test dependency. `dep:x` cannot activate a test dependency.
/// - Plain entries and the lists of the policy name features of this package. An entry of a list is a feature, a mode,
///   or a set of features, and `[policy.targets]` gives one list to each target.
/// - A feature can reach itself, as in Cargo: a feature that is on stays on.
/// - `feature` is a reserved cfg, and a bare cfg of rustc needs no declaration (SR1014).
/// - A platform condition parses (SR1003). It names platform facts of rustc and the cfgs that the package
///   declares, with their declared values (SR1014).
/// - A test dependency is never optional (SR1002).
/// - No list repeats an entry (SR1003).
///
/// A manifest that uses each form correctly loads. Catches a rule that is not
/// enforced, a false positive on a valid form, and a cycle of features refused (rustls `aws_lc_rs`).
#[test]
fn feature_and_cfg_declarations_are_checked() {
    let package = "[package]\nname = \"p\"\n\n";
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "[deps]\nserde = { version = \"1\", optional = true }\nlog = \"0.4\"\n\n[test-deps]\nproptest = \"1\"\n\n\
             [features]\ndefault = [\"json\"]\njson = [\"dep:serde\", \"serde/derive\", \"log/std\"]\n\n\
             [cfg]\nbackend = [\"gl\", \"vk\"]\n\n[policy]\nfeatures = [\"json\"]\n",
            &[],
        ),
        (
            "[deps]\nserde = { version = \"1\", optional = true }\n\n\
             [features]\njson = [\"dep:serde\", \"serde?/derive\"]\n",
            &[(
                "SR1013",
                "`serde?/derive` is the weak form of Cargo, and `serde/derive` is always weak",
            )],
        ),
        (
            "[deps]\nserde = \"1\"\n\n[features]\njson = [\"dep:serde\"]\n",
            &[("SR1013", "`serde` is not optional, so `dep:serde` cannot enable it")],
        ),
        (
            "[deps]\nserde = { version = \"1\", optional = true }\n",
            &[("SR1013", "`serde` is optional, but no feature enables it")],
        ),
        (
            "[deps]\nserde = \"1\"\n\n[test-deps]\nproptest = \"1\"\n\n\
             [features]\nx = [\"serd/derive\", \"proptest/std\", \"dep:proptest\"]\n",
            &[
                ("SR1013", "no dependency of this package is named `serd`"),
                (
                    "SR1013",
                    "`proptest` is not optional, so `dep:proptest` cannot enable it",
                ),
            ],
        ),
        (
            "[features]\na = [\"b\"]\nb = [\"c\"]\nc = [\"b\"]\nd = [\"d\"]\ne = [\"nope\"]\n",
            &[(
                "SR1013",
                "feature `e` enables `nope`, which is not a feature of this package",
            )],
        ),
        (
            "[features]\na = []\n\n[policy]\nfeatures = [\"a\", \"b\"]\n",
            &[(
                "SR1013",
                "`[policy] features` names `b`, which is not a feature of this package",
            )],
        ),
        (
            "[features]\na = []\n\n[policy]\ntest-features = [\"a\", \"mode:all\", \"b\"]\n",
            &[(
                "SR1013",
                "`[policy] test-features` names `b`, which is not a feature of this package",
            )],
        ),
        (
            "[features]\na = []\nb = []\n\n[policy]\nfeatures = [\"mode:each\", [\"a\", \"b\"], \"a\"]\n\n\
             [policy.targets]\nwasm32v1-none = \"none\"\naarch64-apple-ios = [\"a\"]\n\"*\" = []\n",
            &[],
        ),
        (
            "[features]\na = []\n\n[policy]\nfeatures = [[\"a\", \"b\"], [], [\"mode:all\"], 1, \"mode:x\", \"a\", \"a\"]\n\n\
             [policy.targets]\n\"wasm 32\" = [[\"a\", \"c\"]]\nwasm32v1-none = \"every\"\n",
            &[
                ("SR1003", "a set of `features` names no feature"),
                ("SR1005", "invalid name `mode:all` in `features`"),
                (
                    "SR1003",
                    "`features` must be a feature, a mode, or an array of features, found an integer",
                ),
                ("SR1005", "invalid name `mode:x` in `features`"),
                ("SR1003", "`a` is listed twice in `features`"),
                ("SR1003", "`wasm 32` is not the name of a target"),
                (
                    "SR1003",
                    "`targets` must be one of `none`, `default`, `each`, `all`, found `every`",
                ),
                (
                    "SR1013",
                    "`[policy] features` names `b`, which is not a feature of this package",
                ),
                (
                    "SR1013",
                    "`[policy] targets` names `c`, which is not a feature of this package",
                ),
            ],
        ),
        (
            "[cfg]\nfeature = []\nbackend = [\"gl\", \"gl\"]\n\
             os = [\"a\", \"b\", \"c\", \"d\", \"e\", \"f\", \"g\", \"h\", \"b\"]\n",
            &[
                (
                    "SR1014",
                    "`feature` is reserved: subrosa declares `cfg(feature)` from `[features]`",
                ),
                ("SR1003", "`gl` is listed twice in cfg `backend`"),
                ("SR1003", "`b` is listed twice in cfg `os`"),
            ],
        ),
        (
            "[deps]\nserde = { version = \"1\", features = [\"derive\", \"derive\"] }\n\n\
             [test-deps]\nproptest = { version = \"1\", optional = true }\n\n[features]\na = []\nb = [\"a\", \"a\"]\n",
            &[
                ("SR1003", "`derive` is listed twice in `features`"),
                ("SR1002", "test dependency `proptest` cannot be optional"),
                ("SR1003", "`a` is listed twice in feature `b`"),
            ],
        ),
    ];
    // Platform conditions. `unix` is a cfg of rustc, so each body reports it first.
    let conditions = "[cfg]\nfast = []\nbackend = [\"gl\"]\nunix = []\n\n[deps]\n";
    let valid = format!(
        "{conditions}a = {{ version = \"1\", when = 'cfg(all(unix, target_os = \"linux\", fast, backend = \"gl\"))' }}\n\
         b = {{ version = \"1\", when = 'x86_64-pc-windows-gnu' }}\n"
    );
    let invalid = format!(
        "{conditions}a = {{ version = \"1\", when = 'cfg(any(debug_assertions, slow, fast = \"x\"))' }}\n\
         b = {{ version = \"1\", when = 'cfg(backend)' }}\nc = {{ version = \"1\", when = 'cfg(backend = \"vk\")' }}\n\
         d = {{ version = \"1\", when = 'cfg(unix' }}\ne = {{ version = \"1\", when = '' }}\n"
    );
    let declared = ("SR1014", "`unix` is a cfg of rustc, so a package cannot declare it");
    let invalid_found = [
        declared,
        (
            "SR1003",
            "`cfg(unix` is not a platform condition: a cfg expression starts with `cfg(` and ends with `)`",
        ),
        ("SR1003", "an empty condition names no target"),
        ("SR1014", "`debug_assertions` describes a build, not a platform"),
        ("SR1014", "this package declares no cfg `slow`"),
        ("SR1014", "cfg `fast` takes no value"),
        ("SR1014", "cfg `backend` takes a value"),
        ("SR1014", "`vk` is not a declared value of cfg `backend`"),
    ];
    let valid_found = [declared];
    let cases = (cases.iter().copied()).chain([
        (valid.as_str(), &valid_found[..]),
        (invalid.as_str(), &invalid_found[..]),
    ]);
    for (body, expected) in cases {
        let manifest = format!("{package}{body}");
        let scratch = Scratch::new(&[("subrosa.toml", &manifest)]);
        let found = scratch.load(".").err().unwrap_or_default();
        let expected: Vec<(&str, String)> = expected
            .iter()
            .map(|&(code, message)| (code, message.to_owned()))
            .collect();
        assert_eq!(found, expected, "{body}");
    }
}

/// Contract: a native manifest and a Cargo manifest take the feature names that Cargo takes, and refuse each other name
/// (SR1005). Catches a project that a trial builds and that its import refuses, and a name that Cargo cannot read back
/// from an export. Oracle: `cargo metadata` of Cargo 1.100.1 for a package with each name.
#[test]
fn a_feature_name_is_valid_in_each_project_form_or_in_none() {
    let taken = ["with_é_support", "1é", "_é", "9-+.x"].map(|name| (name, true));
    let refused = ["no_😀", "\u{301}x", "٣x", "-x", "a/b"].map(|name| (name, false));
    for (name, valid) in taken.into_iter().chain(refused) {
        let manifest = format!("[package]\nname = \"p\"\n\n[features]\n\"{name}\" = []\n");
        let native = load(&Scratch::new(&[("subrosa.toml", &manifest)]).0).err();
        let cargo = super::cargo::read("".as_ref(), manifest.as_bytes()).err();
        let expected = (!valid).then(|| vec![("SR1005", format!("invalid feature name `{name}`"))]);
        for errors in [native, cargo] {
            let found = errors.map(|errors| {
                let errors = errors.into_iter();
                errors
                    .map(|error| (error.code, error.message.clone()))
                    .collect::<Vec<_>>()
            });
            assert_eq!(found, expected, "{name}");
        }
    }
}

/// Contract: what a package requests of its targets matches what
/// they declare. A member has each feature that a dependency requests of it,
/// through its features or through `x/f`. A crate of the same package has no
/// features, but a test dependency on it takes the features of the package. The
/// package of the target declares each `cfg` of a dependency, with its value.
/// Registry targets wait for resolution. Catches a request
/// checked against the wrong package, a valued cfg passed as bare or with another value, and a
/// registry dependency rejected because facts are missing.
#[test]
fn requests_match_what_targets_declare() {
    let root = "[workspace]\nmembers = [\"core\", \"app\"]\n\n[workspace.deps]\nserde = \"1\"\n";
    let core = "[package]\nname = \"core\"\n\n[features]\nstd = []\n\n[cfg]\nfast = []\nbackend = [\"gl\"]\n";
    let app = "[package]\nname = \"app\"\n\n[crates.app-macros]\nkind = \"proc-macro\"\npath = \"m.rs\"\n\n\
               [cfg]\ntrace = []\n\n";
    let cases: &[(&str, &[(&str, &str)])] = &[
        (
            "[deps]\ncore = { features = [\"std\"], cfg = [\"fast\", 'backend=\"gl\"'] }\n\
             app-macros = { cfg = [\"trace\"] }\n\
             serde = { features = [\"derive\"], cfg = [\"serde_unstable\"] }\n\n[features]\nx = [\"core/std\"]\n",
            &[],
        ),
        (
            "[deps]\ncore = [\"stdd\"]\n\n[features]\nx = [\"core/nope\"]\n",
            &[
                ("SR1013", "member `core` has no feature `stdd`"),
                ("SR1013", "member `core` has no feature `nope`"),
            ],
        ),
        (
            "[deps]\napp-macros = { features = [\"x\"] }\n\n[features]\ny = [\"app-macros/z\"]\n",
            &[
                (
                    "SR1013",
                    "`app-macros` is a crate of this package, which has no features of its own",
                ),
                (
                    "SR1013",
                    "`app-macros` is a crate of this package, which has no features of its own",
                ),
            ],
        ),
        (
            "[test-deps]\napp-macros = [\"on\"]\n\n[features]\non = [\"app-macros/off\", \"app-macros/z\"]\noff = []\n",
            &[("SR1013", "member `app` has no feature `z`")],
        ),
        (
            "[deps]\ncore = { cfg = [\"slow\", \"backend\", 'backend=\"vk\"', 'fast=\"x\"'] }\n\
             app-macros = { cfg = [\"untraced\"] }\n",
            &[
                ("SR1014", "`core` declares no cfg `slow`"),
                (
                    "SR1014",
                    "cfg `backend` of `core` takes a value, such as `backend=\"gl\"`",
                ),
                ("SR1014", "cfg `backend` of `core` declares no value `vk`"),
                ("SR1014", "cfg `fast` of `core` takes no value"),
                ("SR1014", "`app` declares no cfg `untraced`"),
            ],
        ),
    ];
    for &(deps, expected) in cases {
        let app = format!("{app}{deps}");
        let scratch = Scratch::new(&[
            ("subrosa.toml", root),
            ("core/subrosa.toml", core),
            ("app/subrosa.toml", &app),
        ]);
        let found = scratch.load(".").err().unwrap_or_default();
        let expected: Vec<(&str, String)> = expected
            .iter()
            .map(|&(code, message)| (code, message.to_owned()))
            .collect();
        assert_eq!(found, expected, "{deps}");
    }
}

/// Contract: an entry of `[workspace.deps]` can hold `features` and `default-features`.
/// Each use takes the features of the entry, then its own, and its own `default-features`, else that of the entry,
/// else `true`. Catches lost entry features and use features that replace or repeat them. Catches uses that cannot
/// raise an entry's `default-features`. Catches uses that cannot lower the default when an entry omits it. Catches
/// use keys copied into an entry that omits them. Oracle: the manifests below, traced by hand.
#[test]
fn a_use_of_a_shared_requirement_takes_its_features() {
    let member = |name: &str, deps: &str| format!("[package]\nname = \"{name}\"\n\n[deps]\n{deps}");
    let (a, b, c) = (
        member("a", "x = true\n"),
        member("b", "x = [\"g\", \"f\"]\n"),
        member(
            "c",
            "x = { default-features = true }\ny = { default-features = false }\nz = [\"h\"]\n",
        ),
    );
    let scratch = Scratch::new(&[
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n\n[workspace.deps]\n\
             x = { version = \"1\", features = [\"f\"], default-features = false }\ny = \"1\"\nz = \"1\"\n",
        ),
        ("a/subrosa.toml", &a),
        ("a/src/lib.rs", ""),
        ("b/subrosa.toml", &b),
        ("b/src/lib.rs", ""),
        ("c/subrosa.toml", &c),
        ("c/src/lib.rs", ""),
    ]);
    let project = scratch.load(".").unwrap();
    let n = project.names.read();
    let uses = |name: &str| -> Vec<(String, Vec<String>, bool)> {
        (package(&project, name).deps.iter())
            .map(|dep| {
                let features = dep
                    .spec()
                    .features
                    .iter()
                    .map(|&feature| n.text(feature).to_owned())
                    .collect();
                (n.text(dep.name).to_owned(), features, dep.spec().default_features)
            })
            .collect()
    };
    let used = |name: &str, features: &[&str], defaults: bool| {
        (
            name.to_owned(),
            features.iter().map(|feature| (*feature).to_owned()).collect(),
            defaults,
        )
    };
    assert_eq!(uses("a"), [used("x", &["f"], false)]);
    assert_eq!(uses("b"), [used("x", &["f", "g"], false)]);
    assert_eq!(
        uses("c"),
        [used("x", &["f"], true), used("y", &[], false), used("z", &["h"], true)]
    );
}

/// Contract: test crates link the libtest harness, and benches do not unless `harness = true`. This applies to
/// discovered and declared crates. `requires` records the features that the crate needs and must name declared
/// features. A crate that always builds takes neither key. A declaration with a kind configures the crate of its kind,
/// also with its own `deps`, when a library and a binary share the name. Without a kind, it configures each crate of
/// its name (here a test and an example, in the test layout of Cargo). Catches benches that default to libtest and
/// discovered crates that ignore overrides. Catches `harness` or `requires` accepted without meaning. Catches
/// declaration keys applied to the library of that name. Catches editions applied to only one crate with that name.
#[test]
fn test_and_bench_crates_take_harness_and_requires() {
    let files = |manifest: &'static str| {
        Scratch::new(&[
            ("subrosa.toml", manifest),
            ("src/lib.rs", ""),
            ("tests/it.rs", ""),
            ("benches/speed.rs", ""),
            ("benches/micro.rs", ""),
        ])
    };
    let scratch = files(
        "[package]\nname = \"p\"\ntest-layout = \"cargo\"\n\n[features]\nfast = []\n\n\
         [crates.micro]\nharness = true\n\n[crates.it]\nrequires = [\"fast\"]\nedition = \"2018\"\n",
    );
    fs::create_dir_all(scratch.0.join("examples")).unwrap();
    fs::write(scratch.0.join("examples/it.rs"), "").unwrap();
    let project = scratch.load(".").unwrap();
    let package = project.packages[0].decode().unwrap();
    let n = project.names.read();
    let crates: Vec<(&str, CrateKind, bool, Vec<&str>, Edition)> = package
        .crates
        .iter()
        .map(|krate| {
            let requires = krate.requires.iter().map(|&feature| n.text(feature)).collect();
            (n.text(krate.name), krate.kind, krate.harness, requires, krate.edition)
        })
        .collect();
    assert_eq!(
        crates,
        [
            ("p", CrateKind::Lib, false, vec![], Edition::E2024),
            ("it", CrateKind::Test, true, vec!["fast"], Edition::E2018),
            ("micro", CrateKind::Bench, true, vec![], Edition::E2024),
            ("speed", CrateKind::Bench, false, vec![], Edition::E2024),
            ("it", CrateKind::Example, false, vec!["fast"], Edition::E2018),
        ]
    );
    let scratch = files("[package]\nname = \"p\"\ntest-layout = \"cargo\"\n\n[crates.it]\nrequires = [\"slow\"]\n");
    assert_eq!(
        scratch.load(".").unwrap_err(),
        [(
            "SR1013",
            "crate `it` requires `slow`, which is not a feature of this package".to_owned()
        )]
    );
    let scratch = files(
        "[package]\nname = \"p\"\n\n[features]\nfast = []\n\n[crates.p]\nharness = false\nrequires = [\"fast\"]\n",
    );
    assert_eq!(
        scratch.load(".").unwrap_err(),
        [
            (
                "SR1003",
                "crate `p` is not a test or bench, so it has no harness".to_owned()
            ),
            (
                "SR1003",
                "crate `p` always builds, so it cannot require features".to_owned()
            ),
        ]
    );
    let manifest = "[package]\nname = \"p\"\n\n[features]\ncli = []\n\n\
                    [crates.p]\nkind = \"bin\"\nrequires = [\"cli\"]\ndeps = { log = \"0.4\" }\n";
    let scratch = Scratch::new(&[("subrosa.toml", manifest), ("src/lib.rs", ""), ("src/main.rs", "")]);
    let project = scratch.load(".").unwrap();
    let package = project.packages[0].decode().unwrap();
    let n = project.names.read();
    let crates: Vec<(CrateKind, Vec<&str>)> = (package.crates.iter())
        .map(|krate| {
            (
                krate.kind,
                krate.requires.iter().map(|&feature| n.text(feature)).collect(),
            )
        })
        .collect();
    assert_eq!(crates, [(CrateKind::Lib, vec![]), (CrateKind::Bin, vec!["cli"])]);
    assert_eq!(package.deps[0].krate, Some(1));
}

/// Contract: `sr test` runs the unit tests of a library and a binary, each test
/// crate, and the doctests of a library, unless the crate says `test = false` or `doctest = false`. A bench or an
/// example runs only with `test = true`, as in Cargo. A build script and a fuzz crate take no `test`, and
/// only a library takes `doctest`. Catches keys that change nothing, defaults that keep a crate out or bring one in, a
/// `test = true` that a bench refuses, and keys accepted on a crate where they mean nothing. Oracle: the crate
/// rules of the native manifest and of fuzzing, written by hand.
#[test]
fn test_and_doctest_keep_crates_out_of_sr_test() {
    let files = |manifest: &'static str| {
        Scratch::new(&[
            ("subrosa.toml", manifest),
            ("src/lib.rs", ""),
            ("src/main.rs", ""),
            ("tests/main.rs", ""),
            ("benches/speed.rs", ""),
            ("examples/demo.rs", ""),
            ("build.rs", ""),
            ("fuzz/parse.rs", ""),
        ])
    };
    let manifest = "[package]\nname = \"p\"\n\n[crates.p]\nkind = \"lib\"\ntest = false\ndoctest = false\n\n\
                    [crates.speed]\ntest = true\n";
    let project = files(manifest).load(".").unwrap();
    let package = project.packages[0].decode().unwrap();
    let mut crates: Vec<(CrateKind, bool, bool)> = (package.crates.iter())
        .map(|krate| (krate.kind, krate.test, krate.doctest))
        .collect();
    crates.sort_by_key(|(kind, ..)| kind.as_str());
    assert_eq!(
        crates,
        [
            (CrateKind::Bench, true, false),
            (CrateKind::Bin, true, false),
            (CrateKind::Build, false, false),
            (CrateKind::Example, false, false),
            (CrateKind::Lib, false, false),
            (CrateKind::Test, true, false),
        ]
    );
    let scratch = files(
        "[package]\nname = \"p\"\n\n[crates.build-script-build]\ntest = true\n\n[crates.p]\nkind = \"bin\"\n\
         doctest = true\n\n[crates.parse]\nkind = \"fuzz\"\npath = \"fuzz/parse.rs\"\ntest = true\n",
    );
    assert_eq!(
        scratch.load(".").unwrap_err(),
        [
            ("SR1003", "crate `p` is not a library, so it has no doctests".to_owned()),
            (
                "SR1003",
                "`sr test` runs no build crate, so `build-script-build` takes no `test`".to_owned()
            ),
            (
                "SR1003",
                "only a word such as `kind:fuzz` runs a fuzz crate, so `parse` takes no `test`".to_owned()
            ),
        ]
    );
}

/// Contract: `sr doc` documents a library of each library kind and a binary, unless the crate says `doc = false`. Each
/// other kind takes no `doc`, because `sr doc` documents no such crate. Catches a key that changes nothing, a default
/// that keeps a library or a binary out, and a `doc` accepted on a crate where it means nothing. Also catches a library
/// that is only a `cdylib` with `doc = false` by default and with no way to take `doc`, so that its Cargo view and its
/// export say `doc = false` for a `[lib]` that `cargo doc` documents. Oracle: what `sr doc` documents, by hand, and
/// Cargo, which documents a `[lib]` of each crate type.
#[test]
fn doc_keeps_a_crate_out_of_sr_doc() {
    let files = |manifest: &'static str| {
        Scratch::new(&[
            ("subrosa.toml", manifest),
            ("src/lib.rs", ""),
            ("src/main.rs", ""),
            ("examples/demo.rs", ""),
        ])
    };
    let manifest = "[package]\nname = \"p\"\n\n[crates.p]\nkind = \"bin\"\ndoc = false\n";
    let project = files(manifest).load(".").unwrap();
    let package = project.packages[0].decode().unwrap();
    let mut crates: Vec<(CrateKind, bool)> = (package.crates.iter()).map(|krate| (krate.kind, krate.doc)).collect();
    crates.sort_by_key(|(kind, _)| kind.as_str());
    assert_eq!(
        crates,
        [
            (CrateKind::Bin, false),
            (CrateKind::Example, false),
            (CrateKind::Lib, true)
        ]
    );
    let kinds = |manifest: &'static str| {
        let package = files(manifest).load(".").unwrap().packages[0].decode().unwrap();
        (package.crates.iter())
            .map(|krate| (krate.kind, krate.doc))
            .find(|(kind, _)| *kind == CrateKind::Cdylib)
    };
    let cdylib = "[package]\nname = \"p\"\n\n[crates.p]\nkind = \"cdylib\"\npath = \"src/lib.rs\"\n";
    assert_eq!(kinds(cdylib), Some((CrateKind::Cdylib, true)));
    let undocumented = "[package]\nname = \"p\"\n\n[crates.p]\nkind = \"cdylib\"\npath = \"src/lib.rs\"\ndoc = false\n";
    assert_eq!(kinds(undocumented), Some((CrateKind::Cdylib, false)));
    let scratch = files("[package]\nname = \"p\"\n\n[crates.demo]\ndoc = false\n");
    assert_eq!(
        scratch.load(".").unwrap_err(),
        [(
            "SR1003",
            "`sr doc` documents no example crate, so `demo` takes no `doc`".to_owned()
        )]
    );
}

/// Contract: each file of a `fail` pattern of a `ui` crate is a crate of kind `ui`, and each
/// file of a `pass` pattern a test with no harness. Each takes the path of its file as its name, so two files of one
/// stem, and a file of the stem of another crate, are two cases. Each takes the `requires` and the edition of its set,
/// and its set. A `ui` crate takes no `path`, `deps`, `harness`, `test`, or `doctest`, and another crate takes no
/// `fail` or `pass`. A pattern takes `*` in a name and a name `**` for each directory below, none included, as trybuild
/// takes one. A path with no `*` names a file, and a pattern with `*` that names none holds no case. An entry is a
/// pattern, or a table of a `path` and a `when`, a `cfg(…)` as the `when` and the `ignore` of a set are, where a
/// predicate of rustversion is one that subrosa reads. As in trybuild, `*` takes a hidden name too. A file of two
/// patterns of one set is one case, and a file of two sets is SR1003. A set has a pattern. Catches a case that the
/// defaults of a test configure, another file that a pattern takes, a hidden file that it misses, a `**` that misses a
/// directory or the directory of the pattern, two cases of one stem that clash, a key that means nothing, a condition
/// of a target name or of a predicate that subrosa does not evaluate, and a file that two sets take. Oracle: the
/// declaration of compile-fail cases, and the patterns of trybuild 1.0.122 (serde `tests/ui/**/*.rs` at 0db9b3b5), by
/// hand.
#[test]
fn a_ui_crate_declares_a_crate_for_each_case() {
    let manifest = "[package]\nname = \"p\"\n\n[features]\nfull = []\n\n[crates.ui]\nkind = \"ui\"\n\
                    fail = [\"tests/ui/**/*.rs\", \"tests/ui/a.rs\"]\npass = [\"tests/pass/*.rs\"]\n\
                    requires = [\"full\"]\nedition = \"2021\"\n";
    let files = [
        ("src/lib.rs", ""),
        ("tests/ui/b.rs", ""),
        ("tests/ui/a.rs", ""),
        ("tests/ui/a.stderr", ""),
        ("tests/ui/.a.rs", ""),
        ("tests/ui/x/y/a.rs", ""),
        ("tests/ui/.x/c.rs", ""),
        ("tests/pass/p.rs", ""),
    ];
    let project = Scratch::new(&[&[("subrosa.toml", manifest)], &files[..]].concat())
        .load(".")
        .unwrap();
    let package = project.packages[0].decode().unwrap();
    let n = project.names.read();
    // Each crate: its name, kind, and file, then its harness, `test`, and `doctest`, its `requires`, its edition, and its
    // set.
    let crates: Vec<String> = (package.crates.iter())
        .map(|krate| {
            let requires: Vec<&str> = krate.requires.iter().map(|&feature| n.text(feature)).collect();
            let runs = (krate.harness, krate.test, krate.doctest);
            let (name, kind, path) = (n.text(krate.name), krate.kind.as_str(), n.text(krate.path));
            let set = krate.set.map(|set| n.text(set));
            format!("{name} {kind} {path} {runs:?} {requires:?} {:?} {set:?}", krate.edition)
        })
        .collect();
    assert_eq!(
        crates,
        [
            "p lib src/lib.rs (false, true, true) [] E2024 None",
            "tests/ui/.a.rs ui tests/ui/.a.rs (false, true, false) [\"full\"] E2021 Some(\"ui\")",
            "tests/ui/.x/c.rs ui tests/ui/.x/c.rs (false, true, false) [\"full\"] E2021 Some(\"ui\")",
            "tests/ui/a.rs ui tests/ui/a.rs (false, true, false) [\"full\"] E2021 Some(\"ui\")",
            "tests/ui/b.rs ui tests/ui/b.rs (false, true, false) [\"full\"] E2021 Some(\"ui\")",
            "tests/ui/x/y/a.rs ui tests/ui/x/y/a.rs (false, true, false) [\"full\"] E2021 Some(\"ui\")",
            "tests/pass/p.rs test tests/pass/p.rs (false, true, false) [\"full\"] E2021 Some(\"ui\")",
        ]
    );
    let manifest = "[package]\nname = \"p\"\n\n[crates.ui]\nkind = \"ui\"\npath = \"tests/ui/a.rs\"\n\
                    deps = { log = \"0.4\" }\nharness = false\nfail = [\"tests/ui/**\", { when = \"cfg(unix)\" }, \
                    { path = \"tests/ui/a.rs\", when = \"x86_64-unknown-linux-gnu\" }]\n\
                    ignore = 'cfg(rustversion = \"nightly(2026-13-01)\")'\n\n\
                    [crates.p]\nkind = \"lib\"\npass = [\"tests/pass/*.rs\"]\nwhen = \"cfg(unix)\"\n";
    let scratch = Scratch::new(&[&[("subrosa.toml", manifest)], &files[..]].concat());
    let invalid = |message: &str| ("SR1003", message.to_owned());
    assert_eq!(
        scratch.load(".").unwrap_err(),
        [
            invalid(
                "a pattern of `fail` names files below the package, with `*` in a name and `**` for each directory \
                 below, found `tests/ui/**`"
            ),
            ("SR1004", "an entry of `fail` needs `path`".to_owned()),
            invalid("the `when` of a crate of kind `ui` is a `cfg(…)`, found `x86_64-unknown-linux-gnu`"),
            invalid("crate `ui` of kind `ui` takes no `path`"),
            invalid("crate `ui` of kind `ui` takes no `deps`"),
            invalid("crate `ui` of kind `ui` takes no `harness`"),
            invalid("only a crate of kind `ui` takes `pass`, and `p` is not one"),
            invalid("only a crate of kind `ui` takes `when`, and `p` is not one"),
            (
                "SR1014",
                "`nightly(2026-13-01)` is not a predicate of rustversion that subrosa reads".to_owned()
            ),
        ]
    );
    let manifest = "[package]\nname = \"p\"\n\n[crates.ui]\nkind = \"ui\"\nfail = [\"tests/ui/*.rs\", \"tests/ui/*.txt\", \"tests/ui/x.rs\"]\n\
                    pass = [\"tests/pass/*.rs\"]\n\n[crates.two]\nkind = \"ui\"\nfail = [\"tests/ui/p.rs\"]\n\n\
                    [crates.none]\nkind = \"ui\"\n";
    let files = [
        ("subrosa.toml", manifest),
        ("src/lib.rs", ""),
        ("tests/ui/a.b.rs", ""),
        ("tests/ui/p.rs", ""),
        ("tests/pass/a.rs", ""),
    ];
    assert_eq!(
        Scratch::new(&files).load(".").unwrap_err(),
        [
            invalid("the pattern `tests/ui/x.rs` of `fail` of crate `ui` names no file"),
            invalid("the file `tests/ui/p.rs` is a case of crate `two` and of crate `ui`"),
            ("SR1004", "crate `none` of kind `ui` needs `fail` or `pass`".to_owned()),
        ]
    );
}

/// Contract: `replaces` of a `ui` crate gives `crate` and `test`, and only
/// a `ui` crate takes it. The crate is a library, a binary, or a test crate with the libtest harness of the package, and
/// one `ui` crate replaces one test. Catches a `replaces` that names a crate that runs no test of libtest, two sets that
/// replace one test and so hide a case, a missing key that passes, and a key on another crate that means nothing.
/// Oracle: the declaration of compile-fail cases, by hand.
#[test]
fn replaces_names_a_test_of_libtest_that_one_ui_crate_replaces() {
    let files = |manifest: &'static str| {
        [
            ("subrosa.toml", manifest),
            ("src/lib.rs", ""),
            ("benches/b.rs", ""),
            ("tests/pass/a.rs", ""),
            ("tests/pass/b.rs", ""),
            ("tests/pass/c.rs", ""),
        ]
    };
    let manifest = "[package]\nname = \"p\"\n\n[crates.four]\nkind = \"ui\"\npass = [\"tests/pass/a.rs\"]\n\
                    replaces = { test = \"ui\" }\n\n[crates.p]\nreplaces = { crate = \"p\", test = \"other\" }\n";
    assert_eq!(
        Scratch::new(&files(manifest)).load(".").unwrap_err(),
        [
            ("SR1004", "`replaces` of crate `four` needs `crate`".to_owned()),
            (
                "SR1003",
                "only a crate of kind `ui` takes `replaces`, and `p` is not one".to_owned()
            ),
        ]
    );
    // An error of a manifest stops the load before its package, so the checks of the package take a manifest that reads.
    let manifest = "[package]\nname = \"p\"\n\n[crates.bench]\nkind = \"bench\"\npath = \"benches/b.rs\"\n\n\
                    [crates.one]\nkind = \"ui\"\npass = [\"tests/pass/a.rs\"]\nreplaces = { crate = \"p\", test = \"ui\" }\n\n\
                    [crates.two]\nkind = \"ui\"\npass = [\"tests/pass/b.rs\"]\nreplaces = { crate = \"p\", test = \"ui\" }\n\n\
                    [crates.three]\nkind = \"ui\"\npass = [\"tests/pass/c.rs\"]\n\
                    replaces = { crate = \"bench\", test = \"ui\" }\n";
    assert_eq!(
        Scratch::new(&files(manifest)).load(".").unwrap_err(),
        [
            (
                "SR1003",
                "crate `one` and crate `two` of kind `ui` replace one test: `ui` of crate `p`".to_owned()
            ),
            (
                "SR1003",
                "`replaces` of crate `three` names `bench`, which is no library, binary, or test crate with the libtest \
                 harness of the package"
                    .to_owned()
            ),
        ]
    );
}

/// Contract: the set of a replaced test must equal the set of its `ui` crate. The first
/// difference is the cause of SR1034: an entry with no call, a call with no entry, the `requires`, the `when`, or the
/// `ignore`. Catches a comparison that never differs in one of them, so cases run where the test does not exist, or
/// a test runs no case of its set. Oracle: the rules of replaced tests, and the messages, by hand. The test calls
/// `pass("tests/a.rs")` under `#[cfg(unix)]`, has `#[ignore]`, and its crate requires the feature `full`.
#[test]
fn the_first_difference_of_a_set_from_its_test_is_the_cause() {
    use crate::format::cfg::{Condition, Predicate};
    let source = "#[test]\n#[ignore]\nfn ui() {\n    let t = trybuild::TestCases::new();\n    #[cfg(unix)]\n    \
                  t.pass(\"tests/a.rs\");\n}\n";
    let read = crate::format::rustc::test_source(source, crate::project::Edition::E2024).unwrap();
    let cfg = |text: &str| match Condition::parse(&format!("cfg({text})")) {
        Ok(Condition::Cfg(predicate)) => predicate,
        other => panic!("{other:?}"),
    };
    let set = super::CaseSet {
        fail: Vec::new(),
        pass: vec![("tests/a.rs".to_owned(), Some(cfg("unix")))],
        requires: vec!["full".to_owned()],
        when: None,
        ignore: Some(Predicate::Literal(true)),
    };
    let difference = |set: &super::CaseSet| {
        super::trybuild::difference(set, (&read.inner, &["full".to_owned()]), &read.tests[0], "tests/ui.rs")
    };
    assert_eq!(difference(&set), None);
    let cases = [
        (
            super::CaseSet {
                fail: vec![("tests/b.rs".to_owned(), None)],
                ..set.clone()
            },
            "the entry `tests/b.rs` of `fail` has no call in the test `ui`",
        ),
        (
            super::CaseSet {
                pass: vec![("tests/a.rs".to_owned(), None)],
                ..set.clone()
            },
            "tests/ui.rs:5: the call `pass(\"tests/a.rs\")` where `cfg(unix)` holds has no entry in `pass`",
        ),
        (
            super::CaseSet {
                requires: Vec::new(),
                ..set.clone()
            },
            "the test gives `requires = [\"full\"]`, and the set gives no `requires`",
        ),
        (
            super::CaseSet {
                when: Some(cfg("unix")),
                ..set.clone()
            },
            "the test gives no `when`, and the set gives `when = \"cfg(unix)\"`",
        ),
        (
            super::CaseSet { ignore: None, ..set },
            "the test gives `ignore = \"cfg(true)\"`, and the set gives no `ignore`",
        ),
    ];
    for (declared, cause) in cases {
        assert_eq!(difference(&declared).as_deref(), Some(cause), "{declared:?}");
    }
}

/// Contract: a manifest that is not valid TOML is
/// SR1001, which names the file. The diagnostic has the full text and one
/// primary label over the span of the parser. A duplicate key also has a secondary label over its first definition.
/// This is true when discovery reads the file and when loading reads it. Catches a conversion that drops the
/// source, so nothing points at the text. Also catches a span moved on
/// non-ASCII text, a lost empty span at the end of the input, and a duplicate key that hides its first definition.
/// Oracle: the spans, counted by hand in bytes: `é` takes two, so the keys `a` are at 5 and 11.
#[test]
fn invalid_toml_points_into_the_manifest_text() {
    let root = "# é\na = 1\na = 2\n";
    let scratch = Scratch::new(&[("subrosa.toml", root)]);
    let file = scratch.0.join("subrosa.toml").display().to_string();
    let member = "[package]\nname = \"m\"\nx = ";
    let workspace = Scratch::new(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"m\"]\n"),
        ("m/subrosa.toml", member),
    ]);
    let cases = [
        (
            load(&scratch.0),
            file.as_str(),
            root,
            "duplicate key",
            &[(11..12, true), (5..6, false)][..],
        ),
        (
            load(&workspace.0),
            "m/subrosa.toml",
            member,
            "the document ended unexpectedly",
            &[(25..25, true)],
        ),
    ];
    for (loaded, file, text, cause, spans) in cases {
        let errors = loaded.unwrap_err();
        let [error] = errors.as_slice() else {
            panic!("one diagnostic, found {errors:?}");
        };
        assert_eq!(
            (error.code, error.message.as_str()),
            ("SR1001", format!("`{file}` is not valid TOML: {cause}").as_str())
        );
        let source = error.source.as_ref().unwrap();
        assert_eq!((source.name.as_str(), source.text.as_str()), (file, text));
        let labels: Vec<_> = error
            .labels
            .iter()
            .map(|label| (label.span.clone(), label.primary))
            .collect();
        assert_eq!(labels, spans);
        assert!(error.notes.is_empty() && error.help.is_empty());
    }
}

/// Contract: the help of a diagnostic names the fix. An unknown dependency name suggests
/// the closest crate, member, or shared requirement. A misplaced `--cfg` or lint level shows its typed spelling, and
/// a tool lint shows under the table of its tool. `target-cpu=native` shows a CPU that the target shares. `lto` or
/// `panic` in a class table names the profile table, and another unknown key suggests the closest key. Of equally close
/// names, the first in source order. Catches suggestions from incorrect names and ties resolved by hash map order.
/// Catches help that drops or misplaces values and profile tables named for incorrect keys.
#[test]
fn help_names_the_fix() {
    let workspace = Scratch::new(&[
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"m\"]\n\n[workspace.deps]\nserde = \"1\"\n",
        ),
        (
            "m/subrosa.toml",
            "[package]\nname = \"m\"\n\n[deps]\nserd = [\"derive\"]\n",
        ),
    ]);
    let lone = Scratch::new(&[(
        "subrosa.toml",
        "[package]\nname = \"p\"\n\n[profile.dev]\nrustflags = [\"--cfg\", \"tokio_unstable\", '--cfg=simd=\"avx2\"', \"-Dclippy::all\", \"--allow=dead-code\"]\n\n\
         [profile.dev.host]\npanic = \"abort\"\ndebg = \"full\"\n",
    )]);
    let help = |scratch: &Scratch| -> Vec<String> {
        load(&scratch.0)
            .unwrap_err()
            .iter()
            .flat_map(|error| error.help.clone())
            .collect()
    };
    assert_eq!(help(&workspace), ["did you mean `serde`?"]);
    // The words of the import for the same flag, in `committed_rustflags_take_their_typed_homes`.
    let native = Scratch::new(&[(
        "subrosa.toml",
        "[package]\nname = \"p\"\n\n[target.x86_64-unknown-linux-gnu]\nrustflags = [\"-Ctarget-cpu=native\"]\n",
    )]);
    assert_eq!(
        help(&native),
        [
            "write `rustflags = [\"-C\", \"target-cpu=x86-64-v3\"]` in `[target.x86_64-unknown-linux-gnu]`, or leave it \
          out: each x86-64 machine with AVX2 runs that code"
        ]
    );
    // Two declared features are equally close to each unknown entry, so the help names the first in source order.
    // Hash-map order varies with the seed of each process, so 24 pairs catch it in all but one of 2^24 runs.
    let words = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india", "juliett", "kilo", "lima",
        "mike", "november", "oscar", "papa", "quebec", "romeo", "sierra", "tango", "uniform", "victor", "whiskey",
        "xray",
    ];
    let declared: String = words
        .iter()
        .map(|word| format!("{word}1 = []\n{word}2 = []\n"))
        .collect();
    let unknown: Vec<String> = words.iter().map(|word| format!("\"{word}3\"")).collect();
    let manifest = format!(
        "[package]\nname = \"p\"\n\n[features]\n{declared}all = [{}]\n",
        unknown.join(", ")
    );
    let tied = Scratch::new(&[("subrosa.toml", manifest.as_str())]);
    let first: Vec<String> = words.iter().map(|word| format!("did you mean `{word}1`?")).collect();
    assert_eq!(help(&tied), first);
    assert_eq!(
        help(&lone),
        [
            "write `cfg = [\"tokio_unstable\"]` in the profile for each crate, or pass it to the crate that reads it, \
             `<dependency> = { cfg = [\"tokio_unstable\"] }`, and declare `tokio_unstable = []` in that package's `[cfg]`",
            "write `cfg = [\"simd=\\\"avx2\\\"\"]` in the profile for each crate, or pass it to the crate that reads it, \
             `<dependency> = { cfg = [\"simd=\\\"avx2\\\"\"] }`, and declare `simd = [\"avx2\"]` in that package's `[cfg]`",
            "write `all = \"deny\"` in `[lints.clippy]`",
            "write `dead_code = \"allow\"` in `[lints]`",
            "set `panic` in the profile table, because it applies to each unit of a target",
            "did you mean `debug`?",
        ]
    );
}

/// Contract: a domain owns each member that its patterns select, and those members
/// resolve shared names against its `deps`. The other members are in the default domain. Catches a member placed
/// in another domain, and a shared requirement taken from the wrong domain. Oracle: the manifests below, read by
/// hand.
#[test]
fn domains_own_their_members_and_their_requirements() {
    let scratch = Scratch::new(&[
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"crates/*\", \"tools/*\"]\n\n[workspace.deps]\nserde = \"1\"\n\n\
             [domains.tooling]\nmembers = [\"tools/*\"]\n\n[domains.tooling.deps]\nserde = \"2\"\n",
        ),
        (
            "crates/a/subrosa.toml",
            "[package]\nname = \"a\"\n\n[deps]\nserde = true\n",
        ),
        (
            "tools/t/subrosa.toml",
            "[package]\nname = \"t\"\n\n[deps]\nserde = true\n",
        ),
    ]);
    let project = scratch.load(".").unwrap();
    let packages = decoded(&project);
    let names = project.names.read();
    let found: Vec<(&str, &str, String)> = (packages.iter().zip(&project.package_domains))
        .map(|(package, &domain)| {
            let Target::External(serde) = &package.deps[0].target else {
                panic!("`serde` resolves to {:?}", package.deps[0].target);
            };
            let version = serde.version.as_ref().unwrap().to_string();
            (names.text(package.name), project.domains[domain].name.as_str(), version)
        })
        .collect();
    assert_eq!(
        found,
        [("a", "default", "^1".to_owned()), ("t", "tooling", "^2".to_owned())]
    );
}

/// Contract: a crate declared with a `path` takes over the file that discovery found there, so
/// no file builds as two crates. A crate declared at the file of a crate that another declaration configures is
/// SR1003, in each order of the declarations. A declaration that configures a discovered crate keeps it discovered,
/// and each further kind of its list is declared. A crate name may start with `_`, and one that is not a library with
/// a digit, as rustc and Cargo accept. Catches files built as two crates, declaration-order-dependent results, and
/// added kinds copying discovery flags. Also catches rejected Cargo-layout `tests/_support.rs` or clap's
/// `examples/01_quick.rs`, and a hidden entry that is a crate (SR1005), such as the file `tests/._all.rs` that a copy
/// from macOS leaves. Oracle: the files below, traced by hand. Cargo skips each hidden entry.
#[test]
fn declared_crates_take_over_discovered_files() {
    let scratch = Scratch::new(&[
        (
            "subrosa.toml",
            "[package]\nname = \"p\"\ntest-layout = \"cargo\"\n\n[crates.p]\nkind = [\"lib\", \"cdylib\"]\n\n\
             [crates.integration]\nkind = \"test\"\npath = \"tests/all.rs\"\n",
        ),
        ("src/lib.rs", ""),
        ("tests/all.rs", ""),
        ("tests/_support.rs", ""),
        ("tests/._all.rs", "\u{0}\u{5}\u{16}\u{7}"),
        ("examples/01_quick.rs", ""),
        ("examples/.hidden/main.rs", ""),
    ]);
    let project = scratch.load(".").unwrap();
    let package = project.packages[0].decode().unwrap();
    let n = project.names.read();
    let crates: Vec<(&str, CrateKind, &str, bool)> = (package.crates.iter())
        .map(|krate| (n.text(krate.name), krate.kind, n.text(krate.path), krate.discovered))
        .collect();
    assert_eq!(
        crates,
        [
            ("p", CrateKind::Lib, "src/lib.rs", true),
            ("_support", CrateKind::Test, "tests/_support.rs", true),
            ("01_quick", CrateKind::Example, "examples/01_quick.rs", true),
            ("p", CrateKind::Cdylib, "src/lib.rs", false),
            ("integration", CrateKind::Test, "tests/all.rs", false),
        ]
    );
    let configures = "[crates.p]\nkind = [\"lib\", \"cdylib\"]\n";
    let takes = "[crates.q]\nkind = \"lib\"\npath = \"src/lib.rs\"\n";
    for (first, second) in [(configures, takes), (takes, configures)] {
        let manifest = format!("[package]\nname = \"p\"\n\n{first}\n{second}");
        let scratch = Scratch::new(&[("subrosa.toml", &manifest), ("src/lib.rs", "")]);
        let message = "crate `q` takes over `src/lib.rs`, which crate `p` configures".to_owned();
        assert_eq!(scratch.load(".").unwrap_err(), [("SR1003", message)], "{manifest}");
    }
}

/// Contract: a pattern takes the whole name, and each `*` stands for any text, also an empty
/// one. A word that is no term takes each test whose name holds it, also a path with `::`. A term with `!` keeps out
/// what it takes. With no name, a selector takes a crate when a test of it can meet the terms. Catches a pattern that
/// takes a prefix or a part, a `*` that takes no empty text, a part of a pattern that matches twice over the same text,
/// a path that reads as a key, and an exclusion of a name that keeps out a whole crate. Oracle: each row, by hand.
#[test]
fn a_selector_takes_the_tests_that_its_terms_take() {
    let krate = ("app", "main", "test");
    let rows: [(&str, Option<&str>, bool); 20] = [
        ("test:parse", Some("parse"), true),
        ("test:parse", Some("parse_one"), false),
        ("test:parse test:read* !test:read_old", Some("parse"), true),
        ("test:parse test:read* !test:read_old", Some("read_new"), true),
        ("test:parse test:read* !test:read_old", Some("read_old"), false),
        ("test:*one", Some("parse_one"), true),
        ("test:a*b", Some("ab"), true),
        ("test:ab*b", Some("ab"), false),
        ("test:*ab*ab", Some("abab"), true),
        ("test:a*a*a", Some("aaa"), true),
        ("test:a*a*a", Some("aa"), false),
        ("tests::parse", Some("tests::parse_one"), true),
        ("test::parse", Some("test::parse"), true),
        ("pars", Some("tests::parse_one"), true),
        ("crate:ma* kind:test kind:bench", None, true),
        ("kind:t*", None, true),
        ("crate:main package:other", None, false),
        ("!test:render", None, true),
        ("!test:render", Some("render"), false),
        ("!crate:main", None, false),
    ];
    for (text, name, taken) in rows {
        let selector = super::Selector::parse(text).unwrap();
        assert_eq!(selector.takes(&[(krate, name)]), taken, "{text} {name:?}");
    }
    for (text, why) in [
        ("!", "`!` names no term"),
        ("kind:", "the term `kind:` names no pattern"),
        (
            "kind:build",
            "`build` is no kind of a test: write one of lib, bin, proc-macro, cdylib, staticlib, test, bench, example, ui, fuzz, doctest",
        ),
    ] {
        assert_eq!(super::Selector::parse(text), Err(why.to_owned()), "{text}");
    }
}

/// Existing cached manifests keep their registry restrictions when a newer build reads an unrestricted setting.
/// The first two tags come from the optional registry list. The third tag means any registry.
#[test]
fn cached_publication_keeps_each_registry_restriction() {
    use super::cargo::{Field, Publish};
    use crate::format::state::{Decoder, Persist, Writer};

    for (bytes, policy) in [
        (&[0][..], Field::Inherited),
        (&[1, 0], Field::Own(Publish::To(Vec::new()))),
        (
            &[1, 1, 3, b'o', b'r', b'g'],
            Field::Own(Publish::To(vec!["org".to_owned()])),
        ),
        (&[2], Field::Own(Publish::On)),
    ] {
        let mut decoder = Decoder::new(bytes);
        assert_eq!(Field::decode(&mut decoder), Some(policy.clone()));
        assert!(decoder.rest().is_empty());
        let mut writer = Writer::default();
        policy.encode(&mut writer);
        assert_eq!(writer.finish(), bytes);
    }
}
