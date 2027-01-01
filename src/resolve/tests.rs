//! The request of a domain and the filters of a resolve. Expected values are derived by hand from the
//! design page.

use std::{fmt::Write as _, fs, path::PathBuf, sync::Arc};

use super::{Candidate, Exclusion, Filter, Request, ResolveRequest};
use crate::{
    diagnostic::Diagnostic,
    engine::{Engine, inputs::Variables},
    format::semver::Version,
    model::{Interner, Joining, Names},
    project::{
        self, Source,
        config::{Origin, Setting, Settings},
    },
    sys::rt::Runtime,
};

use crate::graph;

struct Scratch(crate::scratch::Scratch);

impl Scratch {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = crate::scratch::Scratch::new("resolve").unwrap();
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self(dir)
    }

    /// The request of each domain in `domains`, with the machine keys that name the pinned toolchain, and the names of
    /// the engine.
    fn requests(&self, domains: &[usize]) -> Result<(Vec<ResolveRequest>, Arc<Names>), Vec<Diagnostic>> {
        let keys = crate::pinned::keys(crate::pinned::channel(), crate::pinned::sysroot());
        let settings = keys.map(|(key, value)| Setting {
            key,
            value,
            origin: Origin::Set,
        });
        Runtime::new().unwrap().run(async |runtime| {
            let mut engine = Engine::new(runtime, Variables::default());
            engine.lend(Settings(settings.to_vec()));
            let root = project::find(runtime, &mut engine, &self.0).await?;
            let mut requests = Vec::new();
            for &domain in domains {
                let request = engine.get::<Request>(runtime, &((*root).clone(), domain)).await?;
                requests.push((*request).clone());
            }
            Ok((requests, Arc::clone(engine.names())))
        })
    }
}

/// Each requirement of `request` as its manifest, its key path, and where it applies, sorted.
fn keyed(request: &ResolveRequest, removed: bool) -> Vec<(String, String, Option<Vec<u32>>)> {
    let list = if removed {
        &request.removed
    } else {
        &request.requirements
    };
    let mut keyed: Vec<_> = (list.iter())
        .map(|requirement| {
            (
                requirement.id.manifest.clone(),
                requirement.id.path.clone(),
                requirement.targets.clone(),
            )
        })
        .collect();
    keyed.sort();
    keyed
}

/// Contract: a domain requests each member with each
/// table and crate. A requirement names the key that wrote its version: the shared key of its domain, or its own
/// entry. With declared targets, a target-role requirement applies where its condition holds or is unknown, such as a
/// custom cfg. Removes requirements applying to no target. A build dependency, a proc-macro package, and a member
/// that a build dependency reaches resolve over the open set. Each member holds its own `rust-version`, `1.80` read
/// as `1.80.0`. The policy defaults to `deny-public` and 7 days. An open set probes no toolchain. Catches shared
/// requirements keyed at uses and crate entries keyed at package tables. Catches Windows entries retained for Linux
/// and unknown conditions treated as false. Also catches host entries removed by target sets and build-reached
/// members retaining target roles. Catches misplaced `rust-version`, lost defaults, and probes in open sets. Oracle:
/// the resolution scope and the facts of `x86_64-unknown-linux-gnu` (`unix`, no `windows`), applied by hand.
#[test]
fn a_domain_requests_each_member_over_its_target_set() {
    let root = format!(
        "[workspace]\nmembers = [\"app\", \"gen\", \"macros\", \"tool\"]\n\n[workspace.deps]\nserde = \"1\"\n\n\
         [domains.tools]\nmembers = [\"tool\"]\ndeps = {{ clap = \"4\" }}\n\n\
         [toolchain]\nchannel = \"{}\"\ntargets = [\"x86_64-unknown-linux-gnu\"]\n",
        crate::pinned::channel()
    );
    let scratch = Scratch::new(&[
        ("subrosa.toml", &root),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\nrust-version = \"1.80\"\n\n[deps]\nserde = true\nmacros = true\n\
             winapi = { version = \"0.3\", when = \"cfg(windows)\" }\n\
             libc = { version = \"0.2\", when = \"cfg(unix)\" }\n\
             simd = { version = \"1\", when = \"cfg(fast)\" }\n\n[cfg]\nfast = []\n\n\
             [build-deps]\ngen = true\ncc = { version = \"1\", when = \"cfg(windows)\" }\n\n\
             [test-deps]\nproptest = \"1\"\n\n\
             [crates.extra]\nkind = \"bin\"\npath = \"extra.rs\"\ndeps = { anyhow = \"1\" }\n",
        ),
        ("app/src/lib.rs", ""),
        (
            "gen/subrosa.toml",
            "[package]\nname = \"gen\"\n\n[deps]\nquote = { version = \"1\", when = \"cfg(windows)\" }\n",
        ),
        ("gen/src/lib.rs", ""),
        (
            "macros/subrosa.toml",
            "[package]\nname = \"macros\"\nrust-version = \"1.75\"\n\n[crates.derive]\nkind = \"proc-macro\"\n\
             path = \"derive.rs\"\n\n[deps]\nsyn = { version = \"2\", when = \"cfg(windows)\" }\n",
        ),
        (
            "tool/subrosa.toml",
            "[package]\nname = \"tool\"\nrust-version = \"1.85.1\"\n\n[deps]\nclap = true\n",
        ),
        ("tool/src/main.rs", ""),
    ]);
    let (requests, names) = scratch.requests(&[0, 1]).unwrap();
    let names = names.read();
    let [default, tools] = &requests[..] else {
        panic!("two requests");
    };
    let roots: Vec<&str> = default.roots.iter().map(|member| names.text(member.name)).collect();
    assert_eq!(roots, ["app", "gen", "macros"]);
    let linux = Some(vec![0]);
    let entry = |manifest: &str, path: &str, targets: &Option<Vec<u32>>| {
        (manifest.to_owned(), path.to_owned(), targets.clone())
    };
    assert_eq!(
        keyed(default, false),
        [
            entry("app/subrosa.toml", "build-deps.cc", &None),
            entry("app/subrosa.toml", "crates.extra.deps.anyhow", &linux),
            entry("app/subrosa.toml", "deps.libc", &linux),
            entry("app/subrosa.toml", "deps.simd", &linux),
            entry("app/subrosa.toml", "test-deps.proptest", &linux),
            entry("gen/subrosa.toml", "deps.quote", &None),
            entry("macros/subrosa.toml", "deps.syn", &None),
            entry("subrosa.toml", "workspace.deps.serde", &linux),
        ]
    );
    assert_eq!(
        keyed(default, true),
        [entry("app/subrosa.toml", "deps.winapi", &Some(Vec::new()))]
    );
    let bounds = |request: &ResolveRequest| -> Vec<Option<Version>> {
        request.roots.iter().map(|member| member.rust_version.clone()).collect()
    };
    let (app, macros) = (Version::new(1, 80, 0), Version::new(1, 75, 0));
    assert_eq!(bounds(default), [Some(app), None, Some(macros)]);
    assert_eq!(
        (default.policy.duplicates, default.policy.min_publish_age),
        ("deny-public", 7 * 86_400)
    );
    assert_eq!(default.targets, ["x86_64-unknown-linux-gnu"]);
    assert_eq!(
        keyed(tools, false),
        [entry("subrosa.toml", "domains.tools.deps.clap", &linux)]
    );
    assert_eq!(bounds(tools), [Some(Version::new(1, 85, 1))]);

    // An open set probes nothing, so a toolchain that does not exist is never found.
    let open = Scratch::new(&[
        (
            "subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nwinapi = { version = \"0.3\", when = \"cfg(windows)\" }\n\n\
             [toolchain]\nchannel = \"1.0.0\"\n",
        ),
        ("src/lib.rs", ""),
    ]);
    let (requests, _) = open.requests(&[0]).unwrap();
    assert_eq!(
        keyed(&requests[0], false),
        [entry("subrosa.toml", "deps.winapi", &None)]
    );
    assert!(requests[0].targets.is_empty() && requests[0].removed.is_empty());
}

/// Contract: a table has no order, and a list of features is a set. So a reorder of the
/// entries of a manifest keeps the request of its domain, and no solver runs again. Catches requirements in the order
/// of their entries, features in the order of their list, and patches in the order of their table. Oracle: the
/// resolution scope.
#[test]
fn a_reorder_of_entries_keeps_the_request() {
    let first = "zeta = \"1\"\nalpha = { version = \"1\", features = [\"b\", \"a\"] }\n\n[build-deps]\nalpha = \"1\"\n\n\
                 [features]\nx = [\"alpha/c\"]\n";
    let second = "alpha = { version = \"1\", features = [\"a\", \"b\"] }\nzeta = \"1\"\n\n[features]\nx = [\"alpha/c\"]\n\n\
                  [build-deps]\nalpha = \"1\"\n";
    let patches = [
        "zeta = { registry = \"corp\", version = \"1\" }",
        "alpha = { registry = \"corp\", version = \"1\" }",
    ];
    // The request as text, so two engines with other symbols compare.
    let text = |deps: &str, patches: [&str; 2]| {
        let (request, names) = ask(deps, &format!("\n[patch]\n{}\n{}\n", patches[0], patches[1]));
        let names = names.read();
        let requirements: Vec<String> = (request.requirements.iter())
            .map(|requirement| {
                let features: Vec<&str> = requirement
                    .dep
                    .spec()
                    .features
                    .iter()
                    .map(|&name| names.text(name))
                    .collect();
                format!("{} {:?} {features:?}", requirement.id.path, requirement.dep.class)
            })
            .collect();
        let patched: Vec<String> = request.patches.iter().map(|patch| patch.name.clone()).collect();
        (requirements, patched)
    };
    let expected = (
        vec![
            "build-deps.alpha Build [\"c\"]".to_owned(),
            "deps.alpha Normal [\"a\", \"b\", \"c\"]".to_owned(),
            "deps.zeta Normal []".to_owned(),
        ],
        vec!["alpha".to_owned(), "zeta".to_owned()],
    );
    assert_eq!(text(first, patches), expected);
    assert_eq!(text(second, [patches[1], patches[0]]), expected);
}

/// Contract: an entry on a member, by its name or by its path, meets the version of that member, as in Cargo. The error
/// names the entry. An import writes `*` beside `member` for a Cargo entry with no version, which takes each version.
/// Catches a wrong version that builds here, although Cargo refuses the exported manifest, and a refused workspace whose
/// member has a pre-release version. Oracle: the rules of Cargo, by hand.
#[test]
fn a_member_meets_the_version_of_each_entry() {
    for (source, version, member, meets) in [
        ("path = \"../base\"", "1", "1.0.0", true),
        ("path = \"../base\"", "2", "1.0.0", false),
        ("member = \"base\"", "=1.0.0", "1.0.0", true),
        ("member = \"base\"", "2", "1.0.0", false),
        ("member = \"base\"", "*", "4.0.0-dev", true),
    ] {
        let app = format!("[package]\nname = \"app\"\n\n[deps]\nbase = {{ {source}, version = \"{version}\" }}\n");
        let base = format!("[package]\nname = \"base\"\nversion = \"{member}\"\n");
        let scratch = Scratch::new(&[
            ("subrosa.toml", "[workspace]\nmembers = [\"app\", \"base\"]\n"),
            ("app/subrosa.toml", &app),
            ("app/src/lib.rs", ""),
            ("base/subrosa.toml", &base),
            ("base/src/lib.rs", ""),
        ]);
        let found = match scratch.requests(&[0]) {
            Ok((requests, _)) => Ok(keyed(&requests[0], false)),
            Err(errors) => Err(errors
                .iter()
                .map(|error| (error.code, error.message.clone()))
                .collect::<Vec<_>>()),
        };
        let message = "`deps.base` in `app/subrosa.toml` needs version `^2`, and the member has version 1.0.0";
        let expected = if meets {
            Ok(Vec::new())
        } else {
            Err(vec![("SR1007", message.to_owned())])
        };
        assert_eq!(found, expected, "{app}");
    }
}

/// A candidate of `name` from crates.io.
fn candidate(names: &mut Interner, name: &str, version: &str) -> Candidate {
    Candidate {
        name: names.intern_str(name).unwrap(),
        version: Version::parse(version).unwrap(),
        source: Source::Registry("crates-io".into()),
        deps: Vec::new(),
        features: Vec::new(),
        links: None,
        rust_version: None,
        yanked: false,
        checksum: None,
        published: Some(0),
        unsupported: None,
        log: super::Logged::Unchecked,
        pinned: None,
    }
}

/// The newest locked version sets the trusted publisher, in each lock read order.
/// Catches an older version that replaces the newest publisher or prevents its insertion.
/// Oracle: version 2.0.0 is newer than versions 1.0.0 and 1.5.0.
#[test]
fn the_newest_locked_version_sets_the_trusted_publisher() {
    let mut names = Interner::new(&graph());
    let name = names.intern_str("sample").unwrap();
    let source = Source::Registry("crates-io".into());
    let held = [
        (Version::new(1, 0, 0), "old"),
        (Version::new(2, 0, 0), "new"),
        (Version::new(1, 5, 0), "middle"),
    ];
    for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
        let mut prefer = super::Prefer::default();
        for index in order {
            let (version, publisher) = &held[index];
            prefer.published(source.clone(), name, version.clone(), (*publisher).to_owned());
        }
        assert_eq!(
            prefer.publisher(&source, name),
            Some(&(Version::new(2, 0, 0), "new".to_owned()))
        );
    }
}

/// Contract: `unsupported` removes a candidate in each case. Locked versions bypass `yanked`
/// and `publish-age`. Locked yanked versions warn (SR6002). They never bypass `msrv` or `toolchain`: a lock builds
/// with its solution's toolchain. `rust-version` `1.85` bounds at `1.85.0`, and so does the release of a `build`
/// toolchain. A version newer than `min-publish-age` at the instant, or with no publish time beside timed ones, is
/// held back. A version published exactly the span ago is old enough. A first-party `=` requirement exempts the
/// version that it matches, and `*`, which has no `=`, exempts none. An entry of `[policy.allow] publish-age` exempts
/// its package before its `expires` date, and not at it, after which it warns (SR6003). A path package has no age. A
/// file with no publish time fails (SR6001). A version that `sr update --precise` pins is the one version of its
/// bucket, and is exempt. Catches incorrect locked-version filtering, bounds interpreted as
/// `1.85.x`, ages compared with `>=`, and unknown times treated as old. Catches exact exemptions reaching other
/// versions, wildcard exemptions, expired entries, entries that do not hold before they expire, and accepted
/// registries without times. Also catches pins retaining another bucket version or a locked version. Oracle: the
/// resolution scope, with instants from Python's `datetime`.
#[test]
fn filters_remove_what_the_policy_forbids() {
    let scratch = Scratch::new(&[
        (
            "subrosa.toml",
            "[package]\nname = \"app\"\nrust-version = \"1.85\"\n\n[deps]\npinned = \"=1.0.0\"\nfresh = \"1\"\nany = \"*\"\n\n\
             [[policy.allow.publish-age]]\npackage = \"trusted\"\nreason = \"r\"\n\n\
             [[policy.allow.publish-age]]\nregistry = \"corp\"\nreason = \"r\"\n\n\
             [[policy.allow.publish-age]]\npackage = \"old\"\nreason = \"r\"\nexpires = 2026-01-01\n\n\
             [[policy.allow.publish-age]]\npackage = \"later\"\nreason = \"r\"\nexpires = 2027-01-01\n\n\
             [[policy.allow.publish-age]]\npackage = \"today\"\nreason = \"r\"\nexpires = 2026-10-17\n",
        ),
        ("src/lib.rs", ""),
    ]);
    let (mut requests, names) = scratch.requests(&[0]).unwrap();
    let mut names = names.write();
    // The bound of the `msrv` solution of `app`, which a resolve sets.
    requests[0].policy.msrv = Some((Version::new(1, 85, 0), 0));
    let request = &requests[0];
    // 2026-10-17 00:00 UTC, and the span of 7 days.
    let (now, day) = (1_792_195_200, 86_400);
    let at = |mut candidate: Candidate, published: Option<i64>| {
        candidate.published = published;
        candidate
    };
    let mut fresh = ["1.0.0", "1.1.0", "1.2.0", "1.2.1", "1.3.0", "1.3.1", "1.4.0", "1.5.0"]
        .map(|version| at(candidate(&mut names, "fresh", version), Some(now - 30 * day)));
    fresh[1].yanked = true;
    fresh[2].rust_version = Some(Version::new(1, 85, 1));
    fresh[3].rust_version = Some(Version::new(1, 85, 0));
    fresh[4].published = Some(now - 6 * day);
    fresh[5].published = Some(now - 7 * day);
    fresh[6].published = None;
    fresh[7].unsupported = Some("an artifact dependency".to_owned());
    let excluded = |filtered: &super::Filtered| -> Vec<(usize, Filter)> {
        (filtered.excluded.iter())
            .map(|&Exclusion { index, filter }| (index, filter))
            .collect()
    };
    let none = super::Prefer::default();
    let filtered = request.filter(&names, &fresh, now, &none).unwrap();
    assert_eq!(
        excluded(&filtered),
        [
            (1, Filter::Yanked),
            (2, Filter::Msrv),
            (4, Filter::PublishAge),
            (6, Filter::PublishAge),
            (7, Filter::Unsupported)
        ]
    );
    assert_eq!(filtered.kept, [true, false, false, true, false, true, false, false]);
    assert!(filtered.warnings.is_empty());
    let mut locked = super::Prefer::default();
    for version in ["1.1.0", "1.2.0", "1.3.0", "1.5.0"] {
        locked.insert(fresh[0].source.clone(), fresh[0].name, Version::parse(version).unwrap());
    }
    let filtered = request.filter(&names, &fresh, now, &locked).unwrap();
    let held = [(2, Filter::Msrv), (6, Filter::PublishAge), (7, Filter::Unsupported)];
    assert_eq!(excluded(&filtered), held);
    let mut built = request.clone();
    (built.policy.msrv, built.policy.toolchain) = (None, Some(Version::new(1, 85, 0)));
    let filtered = built.filter(&names, &fresh, now, &locked).unwrap();
    assert_eq!(excluded(&filtered)[0], (2, Filter::Toolchain));
    let warnings: Vec<_> = (filtered.warnings.iter())
        .map(|warning| (warning.code, warning.message.as_str()))
        .collect();
    assert_eq!(
        warnings,
        [(
            "SR6002",
            "`fresh 1.1.0` is yanked, and it stays because the lock holds it"
        )]
    );
    // A pin of the young `1.3.0` keeps it alone in bucket 1, also over the locked versions.
    locked.pin(fresh[0].source.clone(), fresh[0].name, Version::parse("1.3.0").unwrap());
    let filtered = request.filter(&names, &fresh, now, &locked).unwrap();
    assert_eq!(filtered.kept, [false, false, false, false, true, false, false, false]);
    let precise = [0, 1, 2, 3, 5, 6].map(|index| (index, Filter::Precise));
    assert_eq!(
        excluded(&filtered),
        [&precise[..], &[(7, Filter::Unsupported)]].concat()
    );

    let young = |names: &mut Interner, name: &str, version: &str| at(candidate(names, name, version), Some(now - day));
    let mut path = young(&mut names, "local", "0.1.0");
    (path.source, path.published) = (Source::Path("../local".to_owned()), None);
    let mut corp = young(&mut names, "company", "1.0.0");
    corp.source = Source::Registry("corp".into());
    let others = [
        young(&mut names, "pinned", "1.0.0"),
        young(&mut names, "pinned", "1.0.1"),
        young(&mut names, "any", "1.0.0"),
        young(&mut names, "trusted", "2.0.0"),
        young(&mut names, "old", "3.0.0"),
        young(&mut names, "later", "4.0.0"),
        young(&mut names, "today", "5.0.0"),
        path,
        corp,
    ];
    let kept = [true, false, false, true, false, true, false, true, true];
    for (candidate, kept) in others.iter().zip(kept) {
        let filtered = request
            .filter(&names, std::slice::from_ref(candidate), now, &none)
            .unwrap();
        assert_eq!(filtered.kept, [kept], "{}", candidate.version);
    }
    let expired: Vec<_> = (request.policy.expired(now).into_iter())
        .map(|warning| (warning.code, warning.message.clone()))
        .collect();
    let entry = |name: &str| {
        let message =
            format!("the entry of `{name}` in `[policy.allow] publish-age` expired, so it applies to nothing");
        ("SR6003", message)
    };
    assert_eq!(expired, [entry("old"), entry("today")]);
    // 2026-01-01 00:00 UTC: the entry holds before it, and not at it.
    assert!(request.policy.expired(1_767_225_599).is_empty());
    assert_eq!(request.policy.expired(1_767_225_600).len(), 1);

    let untimed = [at(candidate(&mut names, "bare", "1.0.0"), None)];
    let error = request.filter(&names, &untimed, now, &none).unwrap_err();
    assert_eq!(
        (error.code, error.message.as_str()),
        (
            "SR6001",
            "registry `crates-io` serves no publish time for `bare`, so `min-publish-age` cannot hold back its new \
             versions"
        )
    );
}

/// Test package versions from lines: `name[@registry] version [links=x] [yanked] [rust=1.90] [{f=e e; g=}] [|
/// dep[=package] req [?] [+f] [-default] [!build] [!dev], …]`. An edge `dep=package` names `package` as `dep`. `?`
/// makes an edge optional, `+f` asks for a feature, `-default` turns `default` off, and `!build` and `!dev` move it
/// to that table. A package without `@registry`, and each edge, is from crates.io. Each file is shared, as the frozen
/// responses of an operation are.
struct Fixture(crate::model::hash::FastMap<(Source, crate::model::Sym), Arc<super::Versions>>);

impl Fixture {
    fn new(names: &mut Interner, lines: &[&str]) -> Self {
        let registry = Source::Registry("crates-io".into());
        let candidates = (lines.iter()).map(|line| {
            let (head, deps) = line.split_once(" | ").unwrap_or((line, ""));
            let (head, features) = head.split_once(" {").unwrap_or((head, ""));
            let mut words = head.split(' ');
            let named = words.next().unwrap();
            let (name, from) = named.split_once('@').unwrap_or((named, "crates-io"));
            let mut candidate = candidate(names, name, words.next().unwrap());
            candidate.source = Source::Registry(from.into());
            for word in words {
                match word.split_once('=') {
                    Some(("links", links)) => candidate.links = Some(names.intern_str(links).unwrap()),
                    Some(("rust", rust)) => candidate.rust_version = super::release(rust),
                    Some(("published", at)) => candidate.published = at.parse().ok(),
                    None if word == "unsupported" => candidate.unsupported = Some("an artifact dependency".to_owned()),
                    _ => candidate.yanked = word == "yanked" || panic!("`{word}` is no mark of a version"),
                }
            }
            for feature in features
                .trim_end_matches('}')
                .split("; ")
                .filter(|text| !text.is_empty())
            {
                let (name, entries) = feature.split_once('=').unwrap();
                candidate.features.push(project::Feature {
                    name: names.intern_str(name).unwrap(),
                    enables: entries
                        .split_whitespace()
                        .map(|entry| names.intern_str(entry).unwrap())
                        .collect(),
                });
            }
            for dep in deps.split(", ").filter(|text| !text.is_empty()) {
                let mut words = dep.split(' ');
                let named = words.next().unwrap();
                let (name, package) = named.split_once('=').unwrap_or((named, named));
                let version = Some(crate::format::semver::VersionReq::parse(words.next().unwrap()).unwrap());
                let mut spec = project::DepSpec::default();
                let mut class = project::DepClass::Normal;
                for flag in words {
                    match flag {
                        "?" => spec.optional = true,
                        "-default" => spec.default_features = false,
                        "!build" => class = project::DepClass::Build,
                        "!dev" => class = project::DepClass::Test,
                        _ => spec
                            .features
                            .push(names.intern_str(flag.strip_prefix('+').unwrap()).unwrap()),
                    }
                }
                let written = project::Requirement {
                    name: names.intern_str(package).unwrap(),
                    version,
                    source: registry.clone(),
                    shared: false,
                    features: Vec::new(),
                    default_features: None,
                };
                candidate.deps.push(project::Dep {
                    name: names.intern_str(name).unwrap(),
                    class,
                    krate: None,
                    target: project::Target::External(Box::new(written)),
                    spec: Some(Box::new(spec)),
                });
            }
            candidate
        });
        let mut files = crate::model::hash::FastMap::<_, Vec<Candidate>>::default();
        for candidate in candidates {
            files
                .entry((candidate.source.clone(), candidate.name))
                .or_default()
                .push(candidate);
        }
        Self(
            files
                .into_iter()
                .map(|(key, file)| (key, Arc::new(super::Versions::new(file))))
                .collect(),
        )
    }
}

impl super::Index for Fixture {
    fn versions(&mut self, source: &Source, name: crate::model::Sym) -> Result<Arc<super::Versions>, Diagnostic> {
        let file = self.0.get(&(source.clone(), name));
        Ok(file.map_or_else(|| Arc::new(super::Versions::new(Vec::new())), Arc::clone))
    }
}

/// A lone package's request and engine names. Uses entries `deps`, root lines `policy` after `[policy]`, and no
/// publish age.
fn ask(deps: &str, policy: &str) -> (ResolveRequest, Arc<Names>) {
    let manifest = format!("[package]\nname = \"root\"\n\n[deps]\n{deps}\n[policy]\nmin-publish-age = \"0\"\n{policy}");
    let scratch = Scratch::new(&[("subrosa.toml", &manifest), ("src/lib.rs", "")]);
    let (mut requests, names) = scratch.requests(&[0]).unwrap();
    (requests.remove(0), names)
}

/// Resolves `request` against the registry `lines` at 2026-10-17 00:00 UTC.
fn resolution(request: &ResolveRequest, names: &crate::model::Names, lines: &[&str]) -> super::Resolution {
    let fixture = Fixture::new(&mut names.write(), lines);
    super::resolve(request, names, fixture, 1_792_195_200, &super::Prefer::default()).unwrap()
}

/// Each version that `outcome` holds, as `name version`, or `conflict`.
fn rendered(names: &crate::model::Names, outcome: &Result<super::Solution, super::Conflict>) -> Vec<String> {
    let names = names.read();
    match outcome {
        Ok(solution) => (solution.records().iter())
            .map(|record| format!("{} {}", names.text(record.candidate().name), record.candidate().version))
            .collect(),
        Err(_) => vec!["conflict".to_owned()],
    }
}

/// The answer to the request that [`ask`] makes of `deps` and `policy`, against the registry `lines`, [`rendered`].
fn solve(deps: &str, policy: &str, lines: &[&str]) -> Vec<String> {
    let (request, names) = ask(deps, policy);
    rendered(&names, &resolution(&request, &names, lines).outcome)
}

/// Contract: the solver finds the solution of each worked example of the PubGrub paper (N.
/// Weizenbaum, "PubGrub: Next-Generation Version Solving", 2018), and proves the two that have none. Under
/// `duplicates = "deny"`, a solution holds one version of each name, as in the paper, so the paper is the oracle.
/// Catches missed forced assignments, decisions ignoring facts, incorrect learned incompatibilities, and incorrect
/// backjump levels from partial satisfiers. Also catches failures reported as solutions.
#[test]
fn the_examples_of_pubgrub_resolve_as_the_paper_says() {
    let deny = "duplicates = \"deny\"\n";
    let cases: &[(&str, &[&str], &[&str])] = &[
        // No conflicts.
        (
            "foo = \"^1.0.0\"\n",
            &["foo 1.0.0 | bar ^1.0.0", "bar 1.0.0", "bar 2.0.0"],
            &["bar 1.0.0", "foo 1.0.0"],
        ),
        // Avoiding a conflict during decision making.
        (
            "foo = \"^1.0.0\"\nbar = \"^1.0.0\"\n",
            &[
                "foo 1.1.0 | bar ^2.0.0",
                "foo 1.0.0",
                "bar 1.0.0",
                "bar 1.1.0",
                "bar 2.0.0",
            ],
            &["bar 1.1.0", "foo 1.0.0"],
        ),
        // Performing conflict resolution.
        (
            ">=1.0.0",
            &["foo 2.0.0 | bar ^1.0.0", "foo 1.0.0", "bar 1.0.0 | foo ^1.0.0"],
            &["foo 1.0.0"],
        ),
        // Conflict resolution with a partial satisfier.
        (
            "foo = \"^1.0.0\"\ntarget = \"^2.0.0\"\n",
            &[
                "foo 1.1.0 | left ^1.0.0, right ^1.0.0",
                "foo 1.0.0",
                "left 1.0.0 | shared >=1.0.0",
                "right 1.0.0 | shared <2.0.0",
                "shared 2.0.0",
                "shared 1.0.0 | target ^1.0.0",
                "target 2.0.0",
                "target 1.0.0",
            ],
            &["foo 1.0.0", "target 2.0.0"],
        ),
        // The same, scaled into one bucket of each package, so that two derivations narrow one variable.
        (
            "foo = \"^1.0.0\"\ntarget = \">=1.2.0\"\n",
            &[
                "foo 1.1.0 | left ^1.0.0, right ^1.0.0",
                "foo 1.0.0",
                "left 1.0.0 | shared >=1.1.0",
                "right 1.0.0 | shared <1.2.0",
                "shared 1.2.0",
                "shared 1.1.0 | target <1.2.0",
                "target 1.2.0",
                "target 1.1.0",
            ],
            &["foo 1.0.0", "target 1.2.0"],
        ),
        // Linear error reporting.
        (
            "foo = \"^1.0.0\"\nbaz = \"^1.0.0\"\n",
            &[
                "foo 1.0.0 | bar ^2.0.0",
                "bar 2.0.0 | baz ^3.0.0",
                "baz 1.0.0",
                "baz 3.0.0",
            ],
            &["conflict"],
        ),
        // Branching error reporting.
        (
            "foo = \"^1.0.0\"\n",
            &[
                "foo 1.0.0 | a ^1.0.0, b ^1.0.0",
                "foo 1.1.0 | x ^1.0.0, y ^1.0.0",
                "a 1.0.0 | b ^2.0.0",
                "b 1.0.0",
                "b 2.0.0",
                "x 1.0.0 | y ^2.0.0",
                "y 1.0.0",
                "y 2.0.0",
            ],
            &["conflict"],
        ),
    ];
    for (deps, lines, expected) in cases {
        let deps = if deps.starts_with('>') {
            format!("foo = \"{deps}\"\n")
        } else {
            (*deps).to_owned()
        };
        assert_eq!(solve(&deps, deny, lines), *expected, "{deps}");
    }
}

/// Contract: each package with two records in a lock is a duplicate of its distinct
/// buckets, which `sr import` allows. Two git sources of one bucket give that bucket once, as an entry lists it.
/// Catches a bucket listed twice, which the next load of the manifest refuses with SR1003. Oracle: the `Cargo.lock`
/// below, by hand.
#[test]
fn a_duplicate_names_each_bucket_once() {
    let git = |rev: char| {
        format!(
            "git+https://example.com/side?rev={0}#{1}",
            rev.to_string().repeat(7),
            rev.to_string().repeat(40)
        )
    };
    let package = |name: &str, version: &str, source: &str| {
        format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\nsource = \"{source}\"\n")
    };
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let lock = [
        "version = 4\n".to_owned(),
        package("side", "0.1.0", &git('a')),
        package("side", "0.1.1", &git('b')),
        package("syn", "1.0.109", registry) + &format!("checksum = \"{}\"\n", "1".repeat(64)),
        package("syn", "2.0.1", registry) + &format!("checksum = \"{}\"\n", "2".repeat(64)),
    ]
    .join("\n");
    let translated = super::translate(lock.as_bytes(), [], [], &[]).unwrap();
    assert_eq!(
        super::duplicates(&translated),
        [
            ("side".to_owned(), vec![crate::format::semver::Bucket::Minor(1)]),
            (
                "syn".to_owned(),
                vec![
                    crate::format::semver::Bucket::Major(1),
                    crate::format::semver::Bucket::Major(2)
                ]
            )
        ]
    );
}

/// Contract: the translation of a `Cargo.lock` keeps each edge that Cargo bound. A dependency
/// is `name`, `name version`, or `name version (source)`, as much as Cargo needs to name one package. Each package with
/// no source gives a member with its edges. Catches a translation that keeps versions alone, so the next resolve
/// decides each edge again and can move one (clap, 2026-11-21: `bindgen` moved from `itertools 0.12.1` to `0.11.0`).
/// Also catches an edge to the first package of a name, an edge of a member that is lost, and an edge to a package of
/// the workspace. An external path can have the same name as a member. Only the member supplies its edges. Catches a
/// lost edge to a Git package beside a registry package of its version: a dependency names no commit.
/// Oracle: the `Cargo.lock` below and the identity `<name> <bucket>` of a record, by hand.
#[test]
fn a_translation_keeps_each_edge_of_cargo() {
    let registry = "registry+https://github.com/rust-lang/crates.io-index";
    let other = "sparse+https://other.test/index/";
    let package = |name: &str, version: &str, source: Option<&str>, dependencies: &[&str]| {
        let mut text = format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n");
        if let Some(source) = source {
            writeln!(text, "source = \"{source}\"\nchecksum = \"{}\"", "1".repeat(64)).unwrap();
        }
        if !dependencies.is_empty() {
            let listed: Vec<String> = dependencies.iter().map(|dep| format!(" \"{dep}\",\n")).collect();
            writeln!(text, "dependencies = [\n{}]", listed.concat()).unwrap();
        }
        text
    };
    let both = format!("wide 1.0.0 ({registry})");
    let fork = "git+https://other.test/wide?branch=next";
    let forked = format!("wide 1.0.0 ({fork})");
    let lock = [
        "version = 4\n".to_owned(),
        package(
            "app",
            "0.1.0",
            None,
            &["base 1.0.0", "helper", "narrow", &both, &forked],
        ),
        package("base", "1.0.0", Some(registry), &[]),
        package("base", "2.0.0", Some(registry), &[]),
        package("helper", "1.0.0", None, &["base 2.0.0"]),
        package("helper", "0.1.0", None, &[]),
        package("narrow", "0.3.1", Some(registry), &["base 2.0.0"]),
        // `wide 1.0.0` has three sources, so only its source names one package. Each identity must survive.
        package("wide", "1.0.0", Some(registry), &["narrow"]),
        package("wide", "1.0.0", Some(other), &[]),
        format!(
            "[[package]]\nname = \"wide\"\nversion = \"1.0.0\"\nsource = \"{fork}#{}\"\n",
            "2".repeat(40)
        ),
    ]
    .join("\n");
    let translated = super::translate(
        lock.as_bytes(),
        [("app", &Version::new(0, 1, 0)), ("helper", &Version::new(0, 1, 0))],
        [],
        &[("corp".into(), "https://other.test/index".into())],
    )
    .unwrap();
    let edges = |deps: &[String]| deps.join(", ");
    let records: Vec<(String, String)> = (translated.packages.iter())
        .map(|package| (package.identity.clone(), edges(&package.deps)))
        .collect();
    let members: Vec<(String, String)> = (translated.members.iter())
        .map(|member| (member.name.clone(), edges(&member.deps)))
        .collect();
    let pairs = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, deps)| ((*name).to_owned(), (*deps).to_owned()))
            .collect()
    };
    assert_eq!(
        (records, members),
        (
            pairs(&[
                ("base 1", ""),
                ("base 2", ""),
                ("narrow 0.3", "base 2"),
                ("wide 1", "narrow 0.3"),
                ("wide 1 (registry corp)", ""),
                ("wide 1 (git https://other.test/wide branch next)", ""),
            ]),
            pairs(&[
                (
                    "app",
                    "base 1, narrow 0.3, wide 1, wide 1 (git https://other.test/wide branch next)",
                ),
                ("helper", ""),
            ]),
        )
    );
}

/// Contract: an edge whose requirement matches two buckets or more binds the newest of them that the solution holds,
/// as Cargo binds the newest (owner, 2026-12-08). It brings no bucket for that. Catches the edge that kept an older
/// bucket because another edge brought the newer one after its decision: 42 edges of 165 sampled roots of crates.io
/// bound another bucket than Cargo and saved no package. Oracle: by hand. `a` holds `p 1`. `c` matches three buckets
/// of `q` with none held, so it takes `q 3`, which holds `p 2`. `s` matches both `p`, so it binds `p 2`.
#[test]
fn an_edge_that_matches_two_held_buckets_binds_the_newer() {
    let lines = [
        "p 1.0.0",
        "p 2.0.0",
        "q 1.0.0",
        "q 2.0.0",
        "q 3.0.0 | p ^2",
        "a 1.0.0 | p ^1",
        "s 1.0.0 | p *",
        "c 1.0.0 | q >=1,<4",
    ];
    let (request, names) = ask("a = \"1\"\ns = \"1\"\nc = \"1\"\n", "");
    assert_eq!(
        recorded(&names, &resolution(&request, &names, &lines).outcome),
        [
            "a 1.0.0 > p p 1.0.0",
            "c 1.0.0 > q q 3.0.0",
            "p 1.0.0 > ",
            "p 2.0.0 > ",
            "q 3.0.0 > p p 2.0.0",
            "s 1.0.0 > p p 2.0.0",
        ]
    );
}

/// Contract: an edge takes no held bucket that leads back to its dependent, because Cargo refuses a lock whose packages
/// form a cycle. Catches an export that Cargo refuses: `errno 0.2.8` leads through `cc` to `signal-hook-registry`, which
/// also accepts `errno 0.3`. Oracle: by hand.
#[test]
fn an_edge_takes_no_held_bucket_that_closes_a_cycle() {
    let lines = [
        "errno 0.2.8 | cc ^1",
        "errno 0.3.0",
        "cc 1.0.0 | signal ^1",
        "signal 1.0.0 | errno >=0.2,<0.4",
    ];
    let (request, names) = ask("errno = \"0.2\"\nsignal = \"1\"\n", "");
    assert_eq!(
        recorded(&names, &resolution(&request, &names, &lines).outcome),
        [
            "cc 1.0.0 > signal signal 1.0.0",
            "errno 0.2.8 > cc cc 1.0.0",
            "errno 0.3.0 > ",
            "signal 1.0.0 > errno errno 0.3.0",
        ]
    );
}

/// Contract: a lock holds the decision of each edge. An edge whose requirement matches two
/// buckets keeps the bucket that the read lock binds for it, in both directions: the higher bucket where the solution
/// holds a lower one, and the lower bucket where the solution holds a higher one. So does a requirement of a member,
/// by its requirement. With no edge of a lock, each takes a bucket that the solution holds. Catches a resolve that
/// decides each edge again from the versions of the lock alone, and one that only prefers the newest bucket. Oracle:
/// the edge of the lock, by hand.
#[test]
fn an_edge_keeps_the_bucket_that_the_lock_binds() {
    let crates_io = Source::Registry("crates-io".into());
    let bucket = crate::format::semver::Bucket::Major;
    let solved = |deps: &str, lines: &[&str], bind: &dyn Fn(&Names, &mut super::Prefer)| {
        let (request, names) = ask(deps, "");
        let fixture = Fixture::new(&mut names.write(), lines);
        let mut prefer = super::Prefer::default();
        bind(&names, &mut prefer);
        let resolution = super::resolve(&request, &names, fixture, 1_792_195_200, &prefer).unwrap();
        rendered(&names, &resolution.outcome)
    };
    // The edge of the record `q` to `p`, which the lock binds to the bucket `major`.
    let record = |major: u64| {
        let crates_io = crates_io.clone();
        move |names: &Names, prefer: &mut super::Prefer| {
            let (p, q) = (names.intern("p").unwrap(), names.intern("q").unwrap());
            let from = (crates_io.clone(), q, bucket(1));
            prefer.bind(Some(from), (crates_io.clone(), p, bucket(major)), None);
        }
    };
    let none = |_: &Names, _: &mut super::Prefer| {};
    let lines: &[&str] = &["p 2.0.0", "p 1.0.0", "q 1.0.0 | p >=1.0.0"];
    // The root holds `p 1`, and the lock binds the edge of `q` to `p 2`, as Cargo binds the newest.
    let low = "p = \"1\"\nq = \"1\"\n";
    assert_eq!(solved(low, lines, &none), ["p 1.0.0", "q 1.0.0"]);
    assert_eq!(solved(low, lines, &record(2)), ["p 1.0.0", "p 2.0.0", "q 1.0.0"]);
    // The root holds `p 2`, and the lock binds the edge of `q` to `p 1`.
    let high = "p = \"2\"\nq = \"1\"\n";
    assert_eq!(solved(high, lines, &none), ["p 2.0.0", "q 1.0.0"]);
    assert_eq!(solved(high, lines, &record(1)), ["p 1.0.0", "p 2.0.0", "q 1.0.0"]);
    // The requirement `>=1.0.0` of the member, which the lock binds to `p 1`, where `q` holds `p 2`. Another
    // requirement of the member keeps no bucket of it.
    let member = |requirement: &'static str| {
        let crates_io = crates_io.clone();
        move |names: &Names, prefer: &mut super::Prefer| {
            let requirement = crate::format::semver::VersionReq::parse(requirement).unwrap();
            let p = names.intern("p").unwrap();
            prefer.bind(None, (crates_io.clone(), p, bucket(1)), Some(requirement));
        }
    };
    let lines: &[&str] = &["p 2.0.0", "p 1.0.0", "q 1.0.0 | p ^2.0.0"];
    let wide = "p = \">=1.0.0\"\nq = \"1\"\n";
    assert_eq!(solved(wide, lines, &none), ["p 2.0.0", "q 1.0.0"]);
    assert_eq!(
        solved(wide, lines, &member(">=1.0.0")),
        ["p 1.0.0", "p 2.0.0", "q 1.0.0"]
    );
    assert_eq!(solved(wide, lines, &member(">=1.5.0")), ["p 2.0.0", "q 1.0.0"]);
}

/// Contract: a resolve that proves the requirements of a package takes the lowest version of each package that it names
/// which each requirement permits, and the lowest of two buckets. Every other package keeps the version of the lock.
/// Catches a lowest version decided before a locked package that needs a higher one, which then moves, a version of the
/// lock that stays for a named package, and a bucket that another package holds. Oracle: the rule, by hand.
#[test]
fn a_proof_takes_the_lowest_version_that_the_other_packages_permit() {
    let crates_io = Source::Registry("crates-io".into());
    let solved = |deps: &str, lines: &[&str], lowest: &[&str]| {
        let (request, names) = ask(deps, "");
        let fixture = Fixture::new(&mut names.write(), lines);
        let mut prefer = super::Prefer::default();
        for (name, version) in [("p", Version::new(1, 4, 0)), ("q", Version::new(1, 1, 0))] {
            prefer.insert(crates_io.clone(), names.intern(name).unwrap(), version);
        }
        for name in lowest {
            prefer.lowest(crates_io.clone(), names.intern(name).unwrap());
        }
        let resolution = super::resolve(&request, &names, fixture, 1_792_195_200, &prefer).unwrap();
        rendered(&names, &resolution.outcome)
    };
    let lines = [
        "p 1.4.0",
        "p 1.2.0",
        "p 1.0.0",
        "q 1.2.0 | p ^1.0.0",
        "q 1.1.0 | p ^1.2.0",
    ];
    let both = "p = \"1\"\nq = \"1\"\n";
    assert_eq!(solved(both, &lines, &[]), ["p 1.4.0", "q 1.1.0"]);
    // The locked `q` needs 1.2.0.
    assert_eq!(solved(both, &lines, &["p"]), ["p 1.2.0", "q 1.1.0"]);
    assert_eq!(solved("p = \"1\"\n", &lines, &["p"]), ["p 1.0.0"]);
    let lines = ["p 2.0.0", "p 1.4.0", "p 1.0.0", "q 1.1.0 | p ^2.0.0"];
    let wide = "p = \">=1, <3\"\nq = \"1\"\n";
    assert_eq!(solved(wide, &lines, &["p"]), ["p 1.0.0", "p 2.0.0", "q 1.1.0"]);
}

/// Contract (rule 9): in one package, an entry binds the newest version that the package binds and that the entry
/// matches. The lock records no choice, and the plan derives each one by this rule, so the solver must hold it. Thus
/// the edge of `q` that matches two buckets leaves the bucket that the read lock binds for it, when another edge of `q`
/// binds a newer one. An optional edge does the same, and so do two requirements of one member. Entries that no one
/// version satisfies take a version each. An entry that needs the older bucket for a feature that the newer one does
/// not declare takes the older one, as Cargo does, and so does an entry whose dependent asks that feature through its
/// name (`x/f`). Catches the lock of `ahash` 0.8.14 that kept `getrandom` 0.3.4 beside 0.4.3 after an update from
/// 0.8.12, where no build compiled 0.3.4, and the conflict that a feature of the older bucket gave (2026-12-04).
/// Oracle: the two `getrandom` entries of `ahash` 0.8.14, cut down, and the lock that Cargo writes for them with no
/// earlier lock: one version. Cargo backtracks from a version that lacks a feature of a dependency to an older one.
#[test]
fn the_entries_of_a_package_share_the_newest_version_that_each_matches() {
    let crates_io = Source::Registry("crates-io".into());
    let bucket = crate::format::semver::Bucket::Major;
    // The lock of the earlier version of the dependent bound its wide entry to `p 1`.
    let solved = |deps: &str, lines: &[&str]| {
        let (request, names) = ask(deps, "");
        let fixture = Fixture::new(&mut names.write(), lines);
        let (p, q) = (names.intern("p").unwrap(), names.intern("q").unwrap());
        let wide = crate::format::semver::VersionReq::parse(">=1.0.0").unwrap();
        let mut prefer = super::Prefer::default();
        prefer.bind(
            Some((crates_io.clone(), q, bucket(1))),
            (crates_io.clone(), p, bucket(1)),
            None,
        );
        prefer.bind(None, (crates_io.clone(), p, bucket(1)), Some(wide));
        let resolution = super::resolve(&request, &names, fixture, 1_792_195_200, &prefer).unwrap();
        rendered(&names, &resolution.outcome)
    };
    let q = "q = \"1\"\n";
    let both = ["p 2.0.0", "q 1.0.0"];
    assert_eq!(
        solved(q, &["p 2.0.0", "p 1.0.0", "q 1.0.0 | p >=1.0.0, p ^2.0.0"]),
        both
    );
    let optional = ["p 2.0.0", "p 1.0.0", "q 1.0.0 {default=dep:p} | p >=1.0.0 ?, p ^2.0.0"];
    assert_eq!(solved(q, &optional), both);
    let member = "p = [{ version = \">=1.0.0\" }, { version = \"2\", when = \"cfg(unix)\" }]\n";
    assert_eq!(solved(member, &["p 2.0.0", "p 1.0.0"]), ["p 2.0.0"]);
    assert_eq!(
        solved(q, &["p 2.0.0", "p 1.0.0", "q 1.0.0 | p ^1.0.0, p ^2.0.0"]),
        ["p 1.0.0", "p 2.0.0", "q 1.0.0"]
    );
    let three = ["p 1.0.0", "p 2.0.0", "q 1.0.0"];
    let feature = ["p 2.0.0", "p 1.0.0 {old=}", "q 1.0.0 | p >=1.0.0 +old, p ^2.0.0"];
    assert_eq!(solved(q, &feature), three);
    let weak = [
        "p 2.0.0",
        "p 1.0.0 {old=}",
        "q 1.0.0 {default=p1/old} | p1=p >=1.0.0, p ^2.0.0",
    ];
    assert_eq!(solved(q, &weak), three);
}

/// Contract (rule 10): two requirements of one member that one crate links under one name, and that apply together,
/// take one version: so the build links one package under the name, never two (SR4029). They apply together on a
/// declared target that holds each, or on each target with one condition, as two tables that a test crate links. So
/// `>=1` and `>=1, <3` share `p 2`, where the newest version of each choice gives `p 3` and `p 2`. Entries of two
/// conditions in an open set, and a build dependency beside a dependency, take a version each, also when no version
/// serves both. Entries that apply together with no common version, or with no common version that has the features
/// of each, are a conflict at the lock, which names the entries and the target. Catches the plan that stopped at SR4029
/// for entries that one version serves, and a lock that a build of a declared target cannot link (2026-12-04). Only a
/// test crate links an entry of `[deps]` and one of `[test-deps]` together, so `^1` beside a test `^2` takes a version
/// each, as Cargo locks them. Catches a lock conflict for a package that Cargo builds (2026-12-08). Oracle:
/// the rule, applied by hand to the fixtures, with `x86_64-unknown-linux-gnu` holding `unix` and `target_os = "linux"`.
#[test]
fn the_entries_that_apply_together_share_one_version() {
    let lines = ["p 1.0.0", "p 2.0.0", "p 3.0.0"];
    let entries = |(one, first): (&str, &str), (two, second): (&str, &str)| {
        format!("p = [{{ version = \"{one}\", when = \"{first}\" }}, {{ version = \"{two}\", when = \"{second}\" }}]\n")
    };
    let unix = "cfg(unix)";
    assert_eq!(
        solve(&entries((">=1", unix), (">=1, <3", unix)), "", &lines),
        ["p 2.0.0"]
    );
    let tested = "p = \">=1\"\n\n[test-deps]\np = \">=1, <3\"\n";
    assert_eq!(solve(tested, "", &lines), ["p 2.0.0"]);
    let split = "p = \"^1\"\n\n[test-deps]\np = \"^2\"\n";
    assert_eq!(solve(split, "", &lines), ["p 1.0.0", "p 2.0.0"]);
    // Different packages can use one local name. Only a crate that links both has an ambiguous input.
    let renamed =
        "shared = { package = \"p\", version = \"1\" }\n[test-deps]\nshared = { package = \"q\", version = \"1\" }\n";
    assert_eq!(solve(renamed, "", &["p 1.0.0", "q 1.0.0"]), ["p 1.0.0", "q 1.0.0"]);
    assert_eq!(solve(&entries(("^1", unix), ("^2", unix)), "", &lines), ["conflict"]);
    let apart = entries(("^1", unix), ("^2", "cfg(windows)"));
    assert_eq!(solve(&apart, "", &lines), ["p 1.0.0", "p 2.0.0"]);
    let build = "p = \"^2\"\n\n[build-deps]\np = \"^1\"\n";
    assert_eq!(solve(build, "", &lines), ["p 1.0.0", "p 2.0.0"]);
    let old = "p = [{ version = \">=1\", features = [\"old\"], when = \"cfg(unix)\" }, \
               { version = \"^2\", when = \"cfg(unix)\" }]\n";
    assert_eq!(solve(old, "", &["p 1.0.0 {old=}", "p 2.0.0"]), ["conflict"]);
    let declared = |one: &str, two: &str| {
        let linux = "cfg(target_os = \\\"linux\\\")";
        format!(
            "{}\n[toolchain]\nchannel = \"{}\"\ntargets = [\"x86_64-unknown-linux-gnu\"]\n",
            entries((one, unix), (two, linux)),
            crate::pinned::channel()
        )
    };
    assert_eq!(solve(&declared(">=1", ">=1, <3"), "", &lines), ["p 2.0.0"]);
    let (request, names) = ask(&declared("^1", "^2"), "");
    let because = "Because `subrosa.toml` requires `p ^1` where `cfg(unix)` at `deps.p` and `p ^2` where \
                   `cfg(target_os = \"linux\")` at `deps.p`, and one crate links both as `p` on `x86_64-unknown-linux-gnu`, \
                   the requirements have no solution.";
    let fixes = [
        "fix: require `p 2.0.0` at `deps.p` in `subrosa.toml`",
        "fix: require `p 1.0.0` at `deps.p` in `subrosa.toml`",
    ];
    assert_eq!(explained(&request, &names, &lines), [because, fixes[0], fixes[1]]);
}

/// Contract: two buckets of one package coexist unless
/// duplicate policy forbids them. `deny` forbids each pair. `deny-public` forbids pairs behind public edges. A
/// `[policy.allow] duplicates` entry permits only its named buckets. An edge that matches two buckets takes a bucket
/// that the solution holds, then the newest. Catches merged bucket variables and policy checks that omit required
/// restrictions or apply without public edges. Catches ignored allowlist entries and allowance of unnamed buckets.
/// Catches choices adding unrequired buckets. Oracle: the rules of the resolution scope and the solver, applied by
/// hand. A direct package takes its newest version before a transitive package with fewer candidates. A package with
/// one candidate left goes before a direct one.
#[test]
fn buckets_coexist_unless_the_policy_denies_them() {
    let lines: &[&str] = &["foo 2.0.0 | bar ^1.0.0", "foo 1.0.0", "bar 1.0.0 | foo ^1.0.0"];
    let both = ["bar 1.0.0", "foo 1.0.0", "foo 2.0.0"];
    assert_eq!(solve("foo = \">=1.0.0\"\n", "", lines), both);
    assert_eq!(
        solve("foo = { version = \">=1.0.0\", public = true }\n", "", lines),
        ["foo 1.0.0"]
    );
    let allowed = "duplicates = \"deny\"\n\n\
                   [[policy.allow.duplicates]]\npackage = \"foo\"\nbuckets = [\"1\", \"2\"]\nreason = \"r\"\n";
    assert_eq!(solve("foo = \">=1.0.0\"\n", allowed, lines), both);
    assert_eq!(
        solve("foo = \">=1.0.0\"\n", &allowed.replace("\"2\"", "\"3\""), lines),
        ["foo 1.0.0"]
    );
    let held: &[&str] = &["p 2.0.0", "p 1.5.0", "p 1.0.0", "q 1.0.0 | p ^1.0.0"];
    assert_eq!(
        solve("p = \">=1.0.0, <3.0.0\"\nq = \"1\"\n", "", held),
        ["p 1.5.0", "q 1.0.0"]
    );
    let direct = [
        "a 1.0.0 | b =1.0.0",
        "a 1.1.0 | b =1.1.0",
        "a 1.2.0 | b =1.0.0",
        "b 1.0.0",
        "b 1.1.0",
        "z 1.0.0 | b ^1.0.0",
    ];
    assert_eq!(
        solve("a = \"1\"\nz = \"1\"\n", "", &direct),
        ["a 1.2.0", "b 1.0.0", "z 1.0.0"]
    );
    // `x` has one candidate, so it decides before the direct `a`, and its edge makes `y` before `z`.
    let single = [
        "a 1.0.0",
        "a 1.1.0 | z ^1.0.0",
        "b 1.0.0 | x ^1.0.0",
        "x 1.0.0 | y ^1.0.0",
        "y 1.0.0",
        "y 1.1.0 | z =1.0.0",
        "z 1.0.0",
        "z 1.1.0 | y =1.0.0",
    ];
    assert_eq!(
        solve("a = \"1\"\nb = \"1\"\n", "", &single),
        ["a 1.1.0", "b 1.0.0", "x 1.0.0", "y 1.1.0", "z 1.0.0"]
    );
}

/// The message of SR9001 for a broken rule `detail`, or `ok` for an accepted answer (test support).
fn verdict<T>(checked: Result<T, super::Stop>) -> String {
    match checked {
        Ok(_) => "ok".to_owned(),
        Err(super::Stop::Failed(diagnostic)) => (diagnostic
            .message
            .strip_prefix("internal error: the answer of the solver breaks a rule: "))
        .unwrap_or(&diagnostic.message)
        .to_owned(),
        Err(super::Stop::Interrupted) => "interrupted".to_owned(),
    }
}

/// Contract (the validator): only solutions that obey every rule pass. The resulting solution binds each
/// requirement and each applicable record edge. Each other answer below breaks one rule. Catches a rule that the
/// validator does not check, and a record bound to the wrong record. Oracle: the rules of the validator in
/// `validate.rs`, applied by hand to each answer. An optional edge must apply the weak and implied entries that wait
/// for it, and no entry of another edge.
#[test]
fn the_validator_rejects_each_solution_that_breaks_a_rule() {
    use super::validate::Subject;
    use crate::format::semver::{Bucket, VersionReq};
    let lines: &[&str] = &[
        "a 1.0.0 {std=b/std; extra=dep:c; bad=dep:q} | b ^1.0.0, c ^1.0.0 ?",
        "b 1.0.0 {std=}",
        "b 1.1.0",
        "c 1.0.0 links=z",
        "d 1.0.0 links=z",
        "e 1.0.0",
        "e 2.0.0",
    ];
    let std = "a = { version = \"1\", features = [\"std\"] }\n";
    let both = "e = \"1\"\ne2 = { package = \"e\", version = \"2\" }\n";
    // Entries, policy, package versions as name/major/value triples, the first requirement's choice value, and
    // verdict.
    type Case<'a> = (&'a str, &'a str, &'a [(&'a str, u64, u32)], Option<u32>, &'a str);
    let cases: &[Case<'_>] = &[
        (
            std,
            "",
            &[("a", 1, 0), ("b", 1, 1)],
            None,
            "a feature that its version does not declare",
        ),
        (
            std,
            "",
            &[("a", 1, 0)],
            None,
            "an edge that binds a bucket that the solution does not hold",
        ),
        (
            std,
            "",
            &[("a", 1, 0), ("b", 1, 0), ("d", 1, 0)],
            None,
            "a version that no requirement or edge binds",
        ),
        (
            std,
            "",
            &[("a", 1, 0), ("b", 1, 0), ("b", 1, 1)],
            None,
            "two versions of one bucket",
        ),
        (std, "", &[("a", 1, 0), ("b", 1, 7)], None, "a value of no version"),
        (
            "a = { version = \"1\", features = [\"extra\"] }\nd = \"1\"\n",
            "",
            &[("a", 1, 0), ("b", 1, 0), ("c", 1, 0), ("d", 1, 0)],
            None,
            "two packages with one `links` value",
        ),
        (
            "a = { version = \"1\", features = [\"bad\"] }\n",
            "",
            &[("a", 1, 0), ("b", 1, 0)],
            None,
            "`dep:` of no optional dependency",
        ),
        (
            both,
            "duplicates = \"deny\"\n",
            &[("e", 1, 0), ("e", 2, 0)],
            None,
            "two buckets that the duplicate policy forbids",
        ),
        (both, "", &[("e", 1, 0), ("e", 2, 0)], None, "ok"),
        (
            "e = \">=1\"\n",
            "",
            &[("e", 2, 0)],
            None,
            "an edge of more than one bucket that takes none",
        ),
        ("e = \">=1\"\n", "", &[("e", 2, 0)], Some(5), "a choice of no bucket"),
        ("e = \">=1\"\n", "", &[("e", 2, 0)], Some(1), "ok"),
        (
            "e = \">=1\"\n",
            "",
            &[("e", 1, 0)],
            Some(1),
            "an edge that binds a bucket that the solution does not hold",
        ),
        (
            "b = \"^1.1\"\n",
            "",
            &[("b", 1, 0)],
            None,
            "an edge that binds a version that it does not match",
        ),
        ("e = \"3\"\n", "", &[], None, "an edge that no kept version matches"),
        (
            "e = \">=1\"\ne2 = { package = \"e\", version = \"2\" }\n",
            "",
            &[("e", 1, 0), ("e", 2, 0)],
            Some(0),
            "an edge that binds an older version than one that its package binds and that it matches",
        ),
        (
            "e = [{ version = \"1\", when = \"cfg(unix)\" }, { version = \"2\", when = \"cfg(unix)\" }]\n",
            "",
            &[("e", 1, 0), ("e", 2, 0)],
            None,
            "two requirements that apply together, which bind two versions",
        ),
    ];
    let crates_io = Source::Registry("crates-io".into());
    let answer = |names: &crate::model::Names, packages: &[(&str, u64, u32)], choice: Option<u32>| {
        let mut decided: Vec<(Subject, u32)> = (packages.iter())
            .map(|&(name, major, value)| {
                let package = (crates_io.clone(), names.intern(name).unwrap(), Bucket::Major(major));
                (Subject::Package(package), value)
            })
            .collect();
        let wanted = Some(VersionReq::parse(">=1").unwrap());
        let subject = Subject::Choice(None, crates_io.clone(), names.intern("e").unwrap(), wanted);
        decided.extend(choice.map(|value| (subject, value)));
        decided
    };
    for &(deps, policy, packages, choice, expected) in cases {
        let (request, names) = ask(deps, policy);
        let fixture = Fixture::new(&mut names.write(), lines);
        let prefer = super::Prefer::default();
        let validator = super::validate::Validator::new(&request, &names, fixture, 0, &prefer);
        let checked = validator.solution(&answer(&names, packages, choice));
        assert_eq!(verdict(checked), expected, "{deps} {packages:?}");
    }

    // A member with the `links` value of a package.
    let (mut request, names) = ask("c = \"1\"\n", "");
    request.roots[0].links = Some(names.intern("z").unwrap());
    let fixture = Fixture::new(&mut names.write(), lines);
    let checked = super::validate::Validator::new(&request, &names, fixture, 0, &super::Prefer::default())
        .solution(&answer(&names, &[("c", 1, 0)], None));
    assert_eq!(verdict(checked), "two packages with one `links` value");

    // The accepted solution binds the requirement to `a`, and the edge `b` of `a` to `b`.
    let (request, names) = ask(std, "");
    let fixture = Fixture::new(&mut names.write(), lines);
    let prefer = super::Prefer::default();
    let validator = super::validate::Validator::new(&request, &names, fixture, 0, &prefer);
    let solution = validator
        .solution(&answer(&names, &[("b", 1, 0), ("a", 1, 0)], None))
        .unwrap();
    let records: Vec<(String, &[(u32, u32)])> = (solution.records().iter())
        .map(|record| (format!("{}", record.candidate().version), record.edges()))
        .collect();
    assert_eq!(
        records,
        [("1.0.0".to_owned(), &[(0, 1)][..]), ("1.0.0".to_owned(), &[][..])]
    );
    assert_eq!(rendered(&names, &Ok(solution.clone())), ["a 1.0.0", "b 1.0.0"]);
    assert_eq!(solution.requirements(), [Some(0)]);

    let lines = &[
        "p 1.0.0 {on=enable wait; off=other wait; weak=enable waits; enable=dep:q; other=dep:s; wait=q/h q?; waits=q/h; q=dep:r} | q 1 ?, r 1 ?, s 1 ?",
        "q 1.0.0 {h=}",
        "q 1.1.0",
        "r 1.0.0",
        "s 1.0.0",
    ];
    for (feature, packages, expected) in [
        (
            "weak",
            &[("p", 1, 0), ("q", 1, 1)][..],
            "a feature that its version does not declare",
        ),
        (
            "on",
            &[("p", 1, 0), ("q", 1, 0)][..],
            "an edge that binds a bucket that the solution does not hold",
        ),
    ] {
        let deps = format!("p = {{ version = \"1\", features = [\"{feature}\"] }}\n");
        let (request, names) = ask(&deps, "");
        let fixture = Fixture::new(&mut names.write(), lines);
        let checked = super::validate::Validator::new(&request, &names, fixture, 0, &super::Prefer::default())
            .solution(&answer(&names, packages, None));
        assert_eq!(verdict(checked), expected);
    }
    let (request, names) = ask("p = { version = \"1\", features = [\"off\"] }\n", "");
    let fixture = Fixture::new(&mut names.write(), lines);
    let solution = super::validate::Validator::new(&request, &names, fixture, 0, &super::Prefer::default())
        .solution(&answer(&names, &[("p", 1, 0), ("s", 1, 0)], None))
        .unwrap();
    assert_eq!(solution.records()[0].edges(), [(2, 1)]);
    assert_eq!(rendered(&names, &Ok(solution)), ["p 1.0.0", "s 1.0.0"]);
}

fn kind(fact: &super::encode::Fact, first: &super::validate::Subject) -> &'static str {
    use super::{encode::Fact, validate::Subject};
    match (fact, first) {
        (Fact::Root, _) => "root",
        (Fact::Requirement(_), _) => "requirement",
        (Fact::Edge(..), Subject::Dep(..)) => "optional edge",
        (Fact::Edge(..), _) => "edge",
        (Fact::Tie, _) => "tie",
        (Fact::Entry(_), _) => "entry",
        (Fact::Default, _) => "default",
        (Fact::Missing, Subject::Dep(..)) => "missing dependency",
        (Fact::Missing, _) => "missing feature",
        (Fact::Links(_), _) => "links",
        (Fact::Duplicate(_), _) => "duplicate",
        (Fact::Newest(_), _) => "newest",
        (Fact::Together(..), _) => "together",
        (Fact::FeaturePolicy, _) => "feature policy",
        (Fact::Cycle(_), _) => "active cycle",
    }
}

/// Contract (the validator): a conflict passes only when each step of its derivation tree holds. In each
/// conflict below, a tree fact with an all-values term claims more than its rule permits. The validator rejects that
/// tree. The conflicts hold each kind of fact, with one more step: the end of the tree resolved with the fact of the
/// root. The validator also rejects derived conflicts without terms, causes after their results, and trees ending in
/// satisfiable incompatibilities. It rejects out-of-domain terms and duplicate-policy facts when policy permits the
/// pair. Catches a fact or a step that the validator accepts without its rule. Oracle: the rules of the validator in
/// `validate.rs`, applied by hand.
#[test]
fn the_validator_rejects_each_step_that_does_not_hold() {
    use super::{
        Conflict,
        encode::Fact,
        solve::{Cause, Incompatibility, Set, Term},
        validate::Subject,
    };
    use crate::format::semver::{Bucket, VersionReq};
    let go = "a = { version = \"1\", features = [\"go\"] }\n";
    let linear: (&str, &str, &[&str]) = (
        "foo = \"^1.0.0\"\nbaz = \"^1.0.0\"\n",
        "duplicates = \"deny\"\n",
        &[
            "foo 1.0.0 | bar ^2.0.0",
            "foo 1.1.0 | bar ^3.0.0",
            "bar 2.0.0 | baz ^3.0.0",
            "baz 1.0.0",
            "baz 3.0.0",
        ],
    );
    let cases: &[(&str, &str, &[&str])] = &[
        linear,
        (
            "x-sys = \"1\"\ny-sys = \"~1.0\"\n",
            "",
            &["x-sys 1.0.0 links=ssl", "y-sys 1.0.0 links=ssl", "y-sys 1.1.0"],
        ),
        (
            "serde = { version = \"1\", features = [\"derive\"] }\n\
             old = { package = \"serde\", version = \"=1.0.0\" }\n",
            "",
            &["serde 1.0.0", "serde 1.1.0 {derive=}"],
        ),
        ("c = \"=1.0.0\"\n", "", &["c 1.0.0 {default=extra}", "c 1.1.0"]),
        (
            go,
            "",
            &[
                "a 1.0.0",
                "a 1.1.0 {go=dep:b} | b ^2.0.0 ?",
                "a 1.2.0 {go=dep:b} | b ^2.0.0 ?",
                "b 1.0.0",
            ],
        ),
        (go, "", &["a 1.0.0 {go=dep:q}", "a 1.1.0 | q ^1.0.0 ?"]),
        (
            go,
            "",
            &[
                "a 1.0.0 {go=dep:b b?} | b ^1.0.0 ?",
                "a 1.1.0 {go=dep:b b?} | b ^1.0.0 ?",
                "b 1.0.0",
            ],
        ),
        (go, "", &["a 1.0.0 {go=dep:b b/std} | b ^1.0.0 ?", "b 1.0.0"]),
        (
            "e = { version = \">=1\", features = [\"x\"] }\n\
             e2 = { package = \"e\", version = \"*\", default-features = false }\n",
            "",
            &["e 1.0.0", "e 2.0.0"],
        ),
        (go, "", &["a 1.0.0 {go=b/std} | b 1, c 1", "b 1.0.0", "c 1.0.0 {std=}"]),
        (
            "q = \"1\"\n",
            "",
            &[
                "p 2.0.0 {old=dep:nope}",
                "p 1.0.0 {old=}",
                "q 1.0.0 | p >=1.0.0 +old, p ^2.0.0",
            ],
        ),
        (
            "e = [{ version = \"1\", when = \"cfg(unix)\" }, { version = \"2\", when = \"cfg(unix)\" }]\n",
            "",
            &["e 1.0.0", "e 2.0.0"],
        ),
    ];
    // The conflict of a case, with the step that resolves its end with the fact of the root, incompatibility 0.
    let proved = |(deps, policy, lines): (&str, &str, &[&str])| {
        let (request, names) = ask(deps, policy);
        let Err(mut conflict) = resolution(&request, &names, lines).outcome else {
            panic!("{deps} has a solution");
        };
        conflict.incompatibilities.push(Incompatibility {
            terms: Vec::new(),
            cause: Cause::Derived(conflict.root, 0),
        });
        conflict.root = u32::try_from(conflict.incompatibilities.len() - 1).unwrap();
        (request, names, conflict)
    };
    let check = |request: &ResolveRequest, names: &crate::model::Names, lines: &[&str], conflict: &Conflict| {
        let fixture = Fixture::new(&mut names.write(), lines);
        verdict(
            super::validate::Validator::new(request, names, fixture, 0, &super::Prefer::default()).conflict(conflict),
        )
    };
    let mut kinds = Vec::new();
    for &case in cases {
        let (request, names, conflict) = proved(case);
        assert_eq!(check(&request, &names, case.2, &conflict), "ok", "{}", case.0);
        let mut tree = vec![conflict.root];
        let mut at = 0;
        while at < tree.len() {
            if let Cause::Derived(left, right) = conflict.incompatibilities[tree[at] as usize].cause {
                for cause in [left, right] {
                    if !tree.contains(&cause) {
                        tree.push(cause);
                    }
                }
            }
            at += 1;
        }
        for &step in &tree {
            let incompatibility = &conflict.incompatibilities[step as usize];
            let Some(first) = incompatibility.terms.first() else {
                continue;
            };
            if let Cause::Fact(fact) = incompatibility.cause {
                kinds.push(kind(
                    &conflict.facts[fact as usize],
                    &conflict.subjects[first.var as usize],
                ));
            }
            // Each value in each term, or one more value but absent in the first.
            let id = |index: usize| crate::model::Id::<super::solve::Value>::from_index(index).unwrap();
            let more = (0..first.set.domain() - 1)
                .map(id)
                .find(|&value| !first.set.contains(value));
            let mut mutations: Vec<_> = (0..incompatibility.terms.len())
                .map(|position| (position, None))
                .collect();
            mutations.extend(more.map(|value| (0, Some(value))));
            for (position, value) in mutations {
                let (request, names, mut mutated) = proved(case);
                let term = &mut mutated.incompatibilities[step as usize].terms[position];
                match value {
                    Some(value) => {
                        term.set.insert(value);
                    }
                    None => term.set = Set::new(term.set.domain()).complement(),
                }
                let expected = format!(
                    "incompatibility {step} does not follow from {:?}",
                    incompatibility.cause
                );
                assert_eq!(check(&request, &names, case.2, &mutated), expected, "{}", case.0);
            }
        }
    }
    kinds.sort_unstable();
    kinds.dedup();
    assert_eq!(
        kinds,
        [
            "default",
            "duplicate",
            "edge",
            "entry",
            "links",
            "missing dependency",
            "missing feature",
            "newest",
            "optional edge",
            "requirement",
            "root",
            "tie",
            "together"
        ]
    );

    // A fact transferred to a package version where it does not hold. `serde 1.1.0` declares `derive`. `c 1.1.0`
    // lacks `default`. `a 1.1.0` has optional `q`.
    for (case, moved) in [(2, "missing feature"), (3, "default"), (5, "missing dependency")] {
        let (request, names, mut mutated) = proved(cases[case]);
        let step = (0..mutated.incompatibilities.len())
            .find(|&step| {
                let incompatibility = &mutated.incompatibilities[step];
                let first = &mutated.subjects[incompatibility.terms.first().map_or(0, |term| term.var) as usize];
                matches!(incompatibility.cause, Cause::Fact(fact) if kind(&mutated.facts[fact as usize], first) == moved)
            })
            .unwrap();
        for term in &mut mutated.incompatibilities[step].terms {
            let [old, new] = [0, 1].map(|index| crate::model::Id::from_index(index).unwrap());
            if term.set.contains(old) != term.set.contains(new) {
                let (gone, added) = if term.set.contains(old) { (old, new) } else { (new, old) };
                term.set.remove(gone);
                term.set.insert(added);
            }
        }
        let verdict = check(&request, &names, cases[case].2, &mutated);
        assert!(
            verdict.starts_with(&format!("incompatibility {step} does not follow from Fact")),
            "{verdict}"
        );
    }

    // Steps of the tree of the first case that do not hold.
    // A change of the tree, and the verdict that names it.
    type Mutation = (fn(&mut Conflict), &'static str);
    let mutations: [Mutation; 6] = [
        (
            |conflict| {
                let derived = (conflict.incompatibilities.iter_mut())
                    .find(|step| matches!(step.cause, Cause::Derived(..)) && !step.terms.is_empty());
                derived.unwrap().terms.clear();
            },
            "does not follow from Derived",
        ),
        (
            |conflict| conflict.incompatibilities[conflict.root as usize].cause = Cause::Derived(conflict.root, 0),
            "a cause of the tree is missing or comes after its result",
        ),
        (
            |conflict| conflict.root = 1,
            "the tree ends in an incompatibility that can hold",
        ),
        (
            |conflict| conflict.root = 0,
            "the tree ends in an incompatibility that can hold",
        ),
        (
            |conflict| {
                let at = conflict.incompatibilities.iter().position(|step| {
                    matches!(step.cause, Cause::Fact(fact) if matches!(conflict.facts[fact as usize], super::encode::Fact::Duplicate(_)))
                });
                conflict.root = u32::try_from(at.unwrap()).unwrap();
            },
            "the tree ends in an incompatibility that can hold",
        ),
        (
            |conflict| {
                let term = &mut conflict.incompatibilities[0].terms[0];
                term.set = Set::new(term.set.domain() + 1);
            },
            "a term that does not fit its subject",
        ),
    ];
    for (mutate, expected) in mutations {
        let (request, names, mut mutated) = proved(linear);
        mutate(&mut mutated);
        let verdict = check(&request, &names, linear.2, &mutated);
        assert!(verdict.contains(expected), "{verdict}");
    }
    // The pair of the duplicate fact is allowed under `deny-public` with no public edge.
    let (_, names, conflict) = proved(linear);
    let (allowed, _) = ask(linear.0, "");
    assert!(check(&allowed, &names, linear.2, &conflict).contains("does not follow from Fact"));

    // A weak entry applies to its named edge, not each edge of the package.
    let (request, names, conflict) = proved(cases[9]);
    let lines = &["a 1.0.0 {go=c/std} | b 1, c 1", "b 1.0.0", "c 1.0.0 {std=}"];
    assert_eq!(solve(go, "", lines), ["a 1.0.0", "b 1.0.0", "c 1.0.0"]);
    let found = check(&request, &names, lines, &conflict);
    assert!(found.contains("does not follow from Fact"), "{found}");

    // A single-package links fact needs a member with that links value.
    let lines = &["linked 1.0.0 links=ssl"];
    let (mut request, names) = ask("linked = \"1\"\n", "");
    request.roots[0].links = Some(names.intern("ssl").unwrap());
    let Err(conflict) = resolution(&request, &names, lines).outcome else {
        panic!("the member and its dependency share a links value");
    };
    request.roots[0].links = None;
    let found = check(&request, &names, lines, &conflict);
    assert!(found.contains("does not follow from Fact"), "{found}");

    // A requirement cannot force a feature or default activation that it does not ask for.
    for case in [2, 3] {
        let (mut request, names, conflict) = proved(cases[case]);
        for requirement in &mut request.requirements {
            let spec = requirement.dep.spec.get_or_insert_with(Box::default);
            spec.features.clear();
            if case == 3 {
                spec.default_features = false;
            }
        }
        let found = check(&request, &names, cases[case].2, &conflict);
        assert!(found.contains("does not follow from Fact"), "{found}");
    }

    // The second root choice is present, but it does not carry the first root's feature request.
    let (request, names, mut conflict) = proved(cases[8]);
    let registry = Source::Registry("crates-io".into());
    let first = Subject::Choice(
        None,
        registry.clone(),
        names.intern("e").unwrap(),
        Some(VersionReq::parse(">=1").unwrap()),
    );
    let choice = conflict.subjects.iter().position(|subject| *subject == first).unwrap();
    let Subject::Choice(_, _, _, requirement) = &mut conflict.subjects[choice] else {
        panic!("the first root has a choice subject");
    };
    *requirement = Some(VersionReq::parse("*").unwrap());
    let second = request
        .requirements
        .iter()
        .position(|requirement| requirement.dep.name == names.intern("e2").unwrap());
    let fact = u32::try_from(conflict.facts.len()).unwrap();
    conflict
        .facts
        .push(Fact::Requirement(u32::try_from(second.unwrap()).unwrap()));
    let presence = conflict
        .incompatibilities
        .iter_mut()
        .find(|step| matches!(&step.terms[..], [root, term] if root.var == 0 && term.var as usize == choice));
    presence.unwrap().cause = Cause::Fact(fact);
    let found = check(&request, &names, cases[8].2, &conflict);
    assert!(found.contains("does not follow from Fact"), "{found}");

    // Resolving on y intersects the x guards: {0, 1} and {1, 2} forbid x=1 only.
    // Their union would falsely forbid all three x versions and prove this satisfiable request impossible.
    let lines = &[
        "x 1.0.0 | a=y =1.0.0",
        "x 1.1.0 | a=y =1.0.0, b=y =1.1.0",
        "x 1.2.0 | b=y =1.1.0",
        "y 1.0.0",
        "y 1.1.0",
    ];
    let (request, names) = ask("x = \"1\"\n", "");
    assert_eq!(
        rendered(&names, &resolution(&request, &names, lines).outcome),
        ["x 1.2.0", "y 1.1.0"]
    );
    let term = |var: u32, members: &[usize]| {
        let mut set = Set::new([2, 4, 3][var as usize]);
        for &member in members {
            set.insert(crate::model::Id::from_index(member).unwrap());
        }
        Term { var, set }
    };
    let steps = [
        (vec![term(0, &[1])], Cause::Fact(0)),
        (vec![term(0, &[0]), term(1, &[3])], Cause::Fact(1)),
        (vec![term(1, &[0, 1]), term(2, &[1, 2])], Cause::Fact(2)),
        (vec![term(1, &[1, 2]), term(2, &[0, 2])], Cause::Fact(3)),
        (vec![term(1, &[0, 1, 2])], Cause::Derived(2, 3)),
        (vec![term(0, &[0])], Cause::Derived(1, 4)),
        (vec![], Cause::Derived(0, 5)),
    ];
    let conflict = Conflict {
        root: 6,
        subjects: vec![
            Subject::Root,
            Subject::Package((registry.clone(), names.intern("x").unwrap(), Bucket::Major(1))),
            Subject::Package((registry, names.intern("y").unwrap(), Bucket::Major(1))),
        ],
        incompatibilities: steps
            .into_iter()
            .map(|(terms, cause)| Incompatibility { terms, cause })
            .collect(),
        facts: vec![
            Fact::Root,
            Fact::Requirement(0),
            Fact::Edge(Version::new(1, 0, 0), 0),
            Fact::Edge(Version::new(1, 1, 0), 1),
        ],
    };
    assert_eq!(
        check(&request, &names, lines, &conflict),
        "incompatibility 4 does not follow from Derived(2, 3)"
    );
}

/// Contract: allowed duplicates warn (SR6004) under `warn`, and under `deny-public` without
/// public edges. Warnings name each key requiring that package. An entry of `[policy.allow] duplicates` that names
/// both buckets silences it, also under `deny`. An expired entry applies to nothing, and warns (SR6003). Catches silent
/// duplicates, unsilenced warnings, and expired allowances. Oracle: the resolution scope, applied by hand.
#[test]
fn the_duplicate_policy_reports_each_duplicate() {
    let lines: &[&str] = &["e 1.0.0", "e 2.0.0"];
    let both = "e = \"1\"\ne2 = { package = \"e\", version = \"2\" }\n";
    let allow = |buckets: &str, rest: &str| {
        format!("{rest}\n[[policy.allow.duplicates]]\npackage = \"e\"\nbuckets = [{buckets}]\nreason = \"r\"\n")
    };
    let reports = |deps: &str, policy: &str| {
        let (request, names) = ask(deps, policy);
        let resolution = resolution(&request, &names, lines);
        let reports: Vec<(&str, String)> = (resolution.diagnostics.iter())
            .map(|diagnostic| (diagnostic.code, diagnostic.message.clone()))
            .collect();
        (reports, resolution.diagnostics)
    };
    let warning = ("SR6004", "`e` has 2 packages in the solution: 1.0.0, 2.0.0".to_owned());
    assert_eq!(reports("e = \"1\"\n", "").0, []);
    let (found, diagnostics) = reports(both, "");
    assert_eq!(found, std::slice::from_ref(&warning));
    assert_eq!(
        diagnostics[0].notes,
        [
            "`subrosa.toml` writes a requirement at `deps.e`",
            "`subrosa.toml` writes a requirement at `deps.e2`"
        ]
    );
    assert_eq!(
        reports(both, "duplicates = \"warn\"\n").0,
        std::slice::from_ref(&warning)
    );
    assert_eq!(reports(both, &allow("\"1\", \"2\"", "")).0, []);
    assert_eq!(reports(both, &allow("\"1\", \"2\"", "duplicates = \"deny\"\n")).0, []);
    let expired = "the entry of `e` in `[policy.allow] duplicates` expired, so it applies to nothing";
    assert_eq!(
        reports(both, &format!("{}expires = 2026-10-17\n", allow("\"1\", \"2\"", ""))).0,
        [("SR6003", expired.to_owned()), warning]
    );
    assert_eq!(
        reports(both, &format!("{}expires = 2027-01-01\n", allow("\"1\", \"2\"", ""))).0,
        []
    );
}

/// Contract: a line of an index lowers into a candidate as a `Cargo.toml` of a dependency
/// package lowers. An optional dependency that no `dep:` names gets its implicit feature, `x/f` on an optional `x`
/// also enables `dep:x` and `x?`, and `x?/f` is `x/f`. A rename names its package, a target its condition, and a kind
/// its table. An edge drops the feature `""`, which old entries of crates.io ask for, as Cargo does. Each field that
/// subrosa cannot state makes the candidate unsupported, with its reason. So does each rule of `Summary::new` of Cargo, so
/// a version that Cargo cannot use is no candidate. A dependency that names its registry by the URL of its index
/// names crates.io for an index of crates.io, else that URL. A line of schema 3 gives the artifact needs of an edge,
/// as Cargo with `-Z bindeps` reads them. A line that does not read gives none. Catches Cargo feature
/// semantics reaching the solver, lost implicit features, and renames targeting incorrect packages. Catches lost
/// conditions or kinds and reasons naming incorrect fields. Catches Cargo-invalid artifact kinds and artifact needs
/// losing kinds, target, or `lib`. Catches `bin` taken beside `bin:<name>`, which Cargo refuses. Catches `lib` without
/// `artifact` treated as an artifact need. Catches selectable
/// versions that Cargo rejects. It also catches rejection of a valid schema-2 or schema-3 candidate, and of a third
/// registry. Oracle: the Cargo manifest mapping and pinned Cargo's `build_feature_map`, `registry_dependency_into_dep`,
/// and `Artifact::parse` rules, applied by hand. Python's `datetime` supplies `pubtime`.
#[test]
fn an_index_line_lowers_as_a_cargo_manifest() {
    let names = crate::model::Names::new(&graph());
    let cksum = "0123456789abcdef".repeat(4);
    let line = format!(
        "{{\"name\":\"app\",\"vers\":\"1.2.3\",\"v\":2,\"cksum\":\"{cksum}\",\"links\":\"ssl\",\"rust_version\":\"1.70\",\
         \"pubtime\":\"2026-07-18T23:05:13Z\",\"features\":{{\"a\":[\"x/f\"],\"c\":[\"dep:z\",\"z/h\"],\"default\":[\"a\",\"y\"]}},\
         \"features2\":{{\"b\":[\"y?/g\"]}},\"deps\":[\
         {{\"name\":\"x\",\"req\":\"^1\",\"optional\":true}},{{\"name\":\"y\",\"req\":\"^1\",\"optional\":true}},\
         {{\"name\":\"z\",\"req\":\"^1\",\"optional\":true,\"features\":[\"\",\"h\"],\"default_features\":false}},\
         {{\"name\":\"w\",\"req\":\"0.2\",\"package\":\"w-pkg\"}},\
         {{\"name\":\"cc\",\"req\":\"1\",\"kind\":\"build\",\"target\":\"cfg(unix)\"}},\
         {{\"name\":\"tk\",\"req\":\"*\",\"kind\":\"dev\"}}]}}"
    );
    let candidate = super::Candidate::read(&Joining::new(&names), "crates-io", line.as_bytes())
        .unwrap()
        .unwrap();
    let text = |sym| names.read().text(sym).to_owned();
    let deps: Vec<String> = (candidate.deps.iter())
        .map(|dep| {
            let project::Target::External(written) = &dep.target else {
                panic!("an edge outside the workspace");
            };
            let spec = dep.spec();
            let features: Vec<String> = spec.features.iter().map(|&feature| text(feature)).collect();
            format!(
                "{}={} {} {:?} optional={} default={} {features:?} {:?}",
                text(dep.name),
                text(written.name),
                written.version.as_ref().unwrap(),
                dep.class,
                spec.optional,
                spec.default_features,
                spec.condition().map(ToString::to_string),
            )
        })
        .collect();
    assert_eq!(
        deps,
        [
            "x=x ^1 Normal optional=true default=true [] None",
            "y=y ^1 Normal optional=true default=true [] None",
            "z=z ^1 Normal optional=true default=false [\"h\"] None",
            "w=w-pkg ^0.2 Normal optional=false default=true [] None",
            "cc=cc ^1 Build optional=false default=true [] Some(\"cfg(unix)\")",
            "tk=tk * Test optional=false default=true [] None",
        ]
    );
    let features: Vec<String> = (candidate.features.iter())
        .map(|feature| {
            let entries: Vec<String> = feature.enables.iter().map(|&entry| text(entry)).collect();
            format!("{}={}", text(feature.name), entries.join(" "))
        })
        .collect();
    assert_eq!(
        features,
        [
            "a=dep:x x/f x?",
            "b=y/g",
            "c=dep:z z/h",
            "default=a y",
            "x=dep:x",
            "y=dep:y"
        ]
    );
    assert_eq!(
        (
            text(candidate.name),
            candidate.version.to_string(),
            candidate.links.map(text),
            candidate.rust_version.map(|version| version.to_string()),
            candidate.published,
            candidate.checksum.map(|checksum| checksum.to_string()),
            candidate.unsupported,
        ),
        (
            "app".to_owned(),
            "1.2.3".to_owned(),
            Some("ssl".to_owned()),
            Some("1.70.0".to_owned()),
            Some(1_784_415_913),
            Some(format!("sha256:{cksum}")),
            None
        )
    );

    // Each field that subrosa cannot state, and the reason that names it.
    let line = |deps: &str, rest: &str| {
        format!("{{\"name\":\"a\",\"vers\":\"1.0.0\",\"cksum\":\"{cksum}\",\"deps\":[{deps}]{rest}}}")
    };
    let cases = [
        (
            line("{\"name\":\"b\",\"req\":\"1\",\"artifact\":[\"rlib\"]}", ""),
            "the artifact `rlib` of `b`",
        ),
        (
            line("{\"name\":\"b\",\"req\":\"1\",\"artifact\":[\"bin\",\"bin:gen\"]}", ""),
            "the artifacts `bin` and `bin:<name>` together of `b`",
        ),
        (
            line("{\"name\":\"b\",\"req\":\"1\",\"kind\":\"test\"}", ""),
            "the dependency kind `test` of `b`",
        ),
        (
            line("{\"name\":\"b\",\"req\":\"1.0.0.0\"}", ""),
            "the requirement `1.0.0.0` of `b`",
        ),
        (
            line("{\"name\":\"b\",\"req\":\"1\",\"target\":\"cfg(\"}", ""),
            "the target `cfg(` of `b`",
        ),
        (line("", ",\"v\":4"), "the schema version 4"),
        (line("", "").replace(&cksum, "00"), "the `cksum` `00`"),
    ];
    // Each rule of `Summary::new` and `build_feature_map` of Cargo, which makes no summary of the line.
    let optional = "{\"name\":\"b\",\"req\":\"1\",\"optional\":true}";
    let plain = "{\"name\":\"b\",\"req\":\"1\"}";
    let cargo = [
        (
            line("{\"name\":\"b\",\"req\":\"1\",\"optional\":true,\"kind\":\"dev\"}", ""),
            "the optional dev dependency `b`",
        ),
        (line("", ",\"features\":{\"a/b\":[]}"), "the feature name `a/b`"),
        (
            line("", ",\"features\":{\"f\":[\"none\"]}"),
            "the entry `none` of the feature `f`",
        ),
        (
            line(plain, ",\"features\":{\"f\":[\"b\"]}"),
            "the entry `b` of the feature `f`",
        ),
        (
            line(optional, ",\"features\":{\"f\":[\"b\"],\"g\":[\"dep:b\"]}"),
            "the entry `b` of the feature `f`",
        ),
        (
            line(plain, ",\"features\":{\"f\":[\"dep:b\"]}"),
            "the entry `dep:b` of the feature `f`",
        ),
        (
            line(plain, ",\"features\":{\"f\":[\"c/g\"]}"),
            "the entry `c/g` of the feature `f`",
        ),
        (
            line(plain, ",\"features\":{\"f\":[\"b?/g\"]}"),
            "the entry `b?/g` of the feature `f`",
        ),
        (
            line(optional, ",\"features\":{\"f\":[\"dep:b/g\"]}"),
            "the entry `dep:b/g` of the feature `f`",
        ),
        (
            line(plain, ",\"features\":{\"f\":[\"b/g/h\"]}"),
            "the entry `b/g/h` of the feature `f`",
        ),
        (
            line(optional, ",\"features\":{\"b\":[]}"),
            "the optional dependency `b`, which no feature names",
        ),
    ];
    let cases = cases.into_iter().chain(cargo);
    for (line, reason) in cases {
        let candidate = super::Candidate::read(&Joining::new(&names), "crates-io", line.as_bytes())
            .unwrap()
            .unwrap();
        assert_eq!(candidate.unsupported.as_deref(), Some(reason), "{line}");
    }
    // Schema 3: an artifact dependency gives its kinds, its target, and `lib`, which Cargo reads only with `artifact`.
    let artifacts = line(
        concat!(
            r#"{"name":"b","req":"1","kind":"build","artifact":["bin:gen","cdylib","staticlib"],"bindep_target":"target","lib":true},"#,
            r#"{"name":"c","req":"1","lib":true,"bindep_target":"wasm32-unknown-unknown"}"#
        ),
        ",\"v\":3",
    );
    let candidate = super::Candidate::read(&Joining::new(&names), "crates-io", artifacts.as_bytes())
        .unwrap()
        .unwrap();
    let needs: Vec<_> = (candidate.deps.iter())
        .map(|dep| {
            let artifact = dep.spec().artifact.as_deref()?;
            let kinds = (artifact.kinds.iter())
                .map(|&(kind, name)| (kind, name.map(text)))
                .collect();
            Some((kinds, artifact.target.map(text), artifact.lib))
        })
        .collect();
    assert_eq!(
        (candidate.unsupported, needs),
        (
            None,
            vec![
                Some((
                    vec![
                        (project::CrateKind::Bin, Some("gen".to_owned())),
                        (project::CrateKind::Cdylib, None),
                        (project::CrateKind::Staticlib, None)
                    ],
                    Some("target".to_owned()),
                    true
                )),
                None
            ]
        )
    );
    // Index dependencies naming registries by index URLs. Covers crates.io git and sparse URLs, plus a third registry
    // URL in `[registries]` form mapped by resolution.
    for (url, source) in [
        ("https://github.com/rust-lang/crates.io-index", "crates-io"),
        ("sparse+https://index.crates.io/", "crates-io"),
        ("sparse+https://side.example/index/", "https://side.example/index"),
    ] {
        let other = line(&format!("{{\"name\":\"b\",\"req\":\"1\",\"registry\":\"{url}\"}}"), "");
        let candidate = super::Candidate::read(&Joining::new(&names), "corp", other.as_bytes())
            .unwrap()
            .unwrap();
        let project::Target::External(written) = &candidate.deps[0].target else {
            panic!("an edge outside the workspace");
        };
        assert_eq!(
            (&written.source, &candidate.source, &candidate.unsupported),
            (
                &Source::Registry(source.into()),
                &Source::Registry("corp".into()),
                &None
            ),
            "{url}"
        );
    }
    assert!(
        super::Candidate::read(&Joining::new(&names), "crates-io", b"{\"name\":\"a\"}")
            .unwrap()
            .is_none()
    );
}

/// Contract: patch entries replace registry sources of same-name edges
/// when a version there satisfies the edge. Only versions matching the patch entry's `version` remain. Catches a
/// patch that is ignored, a patch that takes the newest version of its registry, and a patch that filters another
/// package there. Oracle: the native manifest, applied by hand.
#[test]
fn a_patch_replaces_the_versions_of_its_package() {
    let lines: &[&str] = &["foo 1.2.0", "foo@corp 1.1.0", "foo@corp 1.3.0", "bar@corp 1.3.0"];
    let patch = "\n[patch]\nfoo = { registry = \"corp\", version = \"~1.1\" }\n";
    assert_eq!(
        solve(
            "foo = \"1\"\nbar = { registry = \"corp\", version = \"1\" }\n",
            patch,
            lines
        ),
        ["bar 1.3.0", "foo 1.1.0"]
    );
}

/// Test support: the [`rendered`] answer and decision count for requirement `root` of lone package `root` against
/// registry `lines`.
fn decided(lines: &[impl AsRef<str>], (name, wanted): (&str, &str)) -> (Vec<String>, u32) {
    let (names, resolution) = generated(lines, &[(name.to_owned(), wanted.to_owned())], false);
    (rendered(&names, &resolution.outcome), resolution.stats.decisions)
}

/// The names and the resolution of the requirements `roots` of a lone package `root`, as [`direct`] makes them, against
/// the registry `lines` (test support).
fn generated(
    lines: &[impl AsRef<str>],
    roots: &[(String, String)],
    deny: bool,
) -> (crate::model::Names, super::Resolution) {
    let names = crate::model::Names::new(&graph());
    let request = direct(&mut names.write(), roots, deny);
    let lines: Vec<&str> = lines.iter().map(AsRef::as_ref).collect();
    let fixture = Fixture::new(&mut names.write(), &lines);
    let resolution = super::resolve(&request, &names, fixture, 0, &super::Prefer::default()).unwrap();
    (names, resolution)
}

/// Contract (the named regressions of Cargo's `crates/resolver-tests`): each case resolves as the satisfiability
/// oracle of Cargo says, within a bound of decisions. Registries come from Cargo's `resolve.rs`, `validated.rs`, and
/// `pubgrub.rs`, including `pubgrub-crates-benchmark` RON-index cases. Each version's features use native semantics
/// through the Cargo manifest mapping. `incomplete_information_skipping` 1 to 3 also resolve with the version that
/// their answer does not hold removed. Prefer a compatible version that avoids a required dependency cycle.
/// Only planning rejects a cycle of active units. An optional or dev edge cannot force a downgrade. The versions of
/// each answer are derived by hand: the newest first, and a bucket that the solution holds before a new one. Catches
/// searches skipping solutions on incomplete information and features applied at incorrect versions or buckets.
/// Catches weak entries enabling edges, dev edges applying, lost implicit features, and searches exceeding bounds.
/// Catches a refuted version taken as a decision, and a feature that takes the newest version of its package. The
/// bounds are the decisions of this solver with some margin.
#[test]
fn the_named_regressions_of_cargo_resolve_as_its_oracle_says() {
    let check = |name: &str, lines: &[&str], root: (&str, &str), expected: &[&str], bound: u32| {
        let (answer, decisions) = decided(lines, root);
        assert_eq!(answer, expected, "{name}");
        assert!(decisions <= bound, "{name}: {decisions} decisions");
    };
    let conflict: &[&str] = &["conflict"];
    let lowered = "^1.0.0 +default -default";

    // resolve.rs
    let skipping = [
        "a 1.0.0",
        "a 1.1.0",
        "b 1.0.0 | a *",
        "c 1.0.0",
        "c 1.1.0",
        "d 1.0.0 | c =1.0",
        "e 1.0.0",
        "e 1.1.0 | c ^1.1",
        "to_yank 1.0.0",
        "f 1.0.0 | to_yank *, d *",
        "f 1.1.0 | d *",
        "g 1.0.0 | b *, e *, f *",
    ];
    let answer = [
        "a 1.1.0", "b 1.0.0", "c 1.0.0", "d 1.0.0", "e 1.0.0", "f 1.1.0", "g 1.0.0",
    ];
    check("incomplete_information_skipping", &skipping, ("g", "*"), &answer, 30);
    let without: Vec<&str> = skipping.into_iter().filter(|line| *line != "to_yank 1.0.0").collect();
    check("… without to_yank", &without, ("g", "*"), &answer, 30);
    let skipping = [
        "b 3.8.10",
        "b 8.7.4",
        "b 9.4.6",
        "c 1.8.8",
        "c 10.2.5",
        "d 4.1.2 | bad =6.10.9",
        "d 5.5.6",
        "d 5.6.10",
        "to_yank 8.0.1",
        "to_yank 8.8.1",
        "e 4.7.8 | d >=5.5.6,<=5.6.10, to_yank =8.0.1",
        "e 7.4.9 | bad =4.7.5",
        "f 1.0.0 | d >=4.1.2,<=5.5.6",
        "g 1.0.0 | bad *",
        "h 3.8.3 | g *",
        "h 6.8.3 | f *",
        "h 8.1.9 | to_yank =8.8.1",
        "i 1.0.0 | b *, c *, e *, h *",
    ];
    let answer = [
        "b 9.4.6",
        "c 10.2.5",
        "d 5.5.6",
        "e 4.7.8",
        "f 1.0.0",
        "h 6.8.3",
        "i 1.0.0",
        "to_yank 8.0.1",
    ];
    check("incomplete_information_skipping_2", &skipping, ("i", "*"), &answer, 100);
    let without: Vec<&str> = skipping.into_iter().filter(|line| *line != "to_yank 8.8.1").collect();
    check("… without to_yank 8.8.1", &without, ("i", "*"), &answer, 100);
    let skipping = [
        "to_yank 3.0.3",
        "to_yank 3.3.0",
        "to_yank 3.3.1",
        "a 3.3.0 | to_yank =3.0.3",
        "a 3.3.2 | to_yank <=3.3.0",
        "b 0.1.3 | a =3.3.0",
        "b 2.0.2 | to_yank ^3.3.0, a *",
        "b 2.3.3 | to_yank ^3.3.0, a =3.3.0",
    ];
    let answer = ["a 3.3.2", "b 2.0.2", "to_yank 3.3.0"];
    check("incomplete_information_skipping_3", &skipping, ("b", "*"), &answer, 20);
    let without: Vec<&str> = skipping.into_iter().filter(|line| *line != "to_yank 3.0.3").collect();
    check("… without to_yank 3.0.3", &without, ("b", "*"), &answer, 20);
    // 50 versions of `last`, one with `f`, and 55 versions of three intermediate packages, the last of which asks for
    // `f`.
    let mut slow = vec![
        "last 1.0.0 {f=}".to_owned(),
        "dep 1.0.0 | last *, intermediate-1 ^1.0.0".to_owned(),
    ];
    slow.extend((1..50).map(|patch| format!("last 1.0.{patch}")));
    for patch in 0..55 {
        slow.extend((1..3).map(|at| format!("intermediate-{at} 1.0.{patch} | intermediate-{} ^1.0.{patch}", at + 1)));
        slow.push(format!("intermediate-3 1.0.{patch} | last ^1.0.0 +f -default"));
    }
    let slow: Vec<&str> = slow.iter().map(String::as_str).collect();
    let answer = [
        "dep 1.0.0",
        "intermediate-1 1.0.54",
        "intermediate-2 1.0.54",
        "intermediate-3 1.0.54",
        "last 1.0.0",
    ];
    check("resolving_slow_case_missing_feature", &slow, ("dep", "*"), &answer, 150);

    // validated.rs
    let majors = [
        "a 0.2.0 {default=}",
        "a 0.3.0",
        "a 0.4.0 {default=}",
        "dep1 1.0.0 | a >=0.2,<0.4, a2=a ^0.2 -default",
        "dep2 1.0.0 | a >=0.2,<0.4, a2=a ^0.3 -default",
        "dep3 1.0.0 | a >=0.2,<0.4, a1=a ^0.2 -default, a2=a ^0.3 -default",
        "dep4 1.0.0 | a >=0.2,<0.4",
        "dep5 1.0.0 | a >=0.3,<0.5",
    ];
    let name = "default_feature_multiple_major_versions";
    check(name, &majors, ("dep1", "*"), &["a 0.2.0", "dep1 1.0.0"], 20);
    check(name, &majors, ("dep2", "*"), &["a 0.3.0", "dep2 1.0.0"], 20);
    check(name, &majors, ("dep3", "*"), &["a 0.2.0", "a 0.3.0", "dep3 1.0.0"], 20);
    check(name, &majors, ("dep4", "*"), &["a 0.3.0", "dep4 1.0.0"], 20);
    check(name, &majors, ("dep5", "*"), &["a 0.4.0", "dep5 1.0.0"], 20);

    // pubgrub.rs
    let a = [
        "a 1.0.0 {default=b_package; b_package=dep:b_package} | b_package=b ^1.0.0 ?",
        "b 1.0.0",
    ];
    check(
        "test_01_renamed_package",
        &a,
        ("a", lowered),
        &["a 1.0.0", "b 1.0.0"],
        20,
    );
    let wasmi = [
        "url 1.0.0",
        "wasmi 1.0.0 | wasmparser=wasmparser-nostd ^1.0.0",
        "wasmparser 1.0.0 | url ^1.0.0",
    ];
    check(
        "test_02_renamed_package_no_shadowing",
        &wasmi,
        ("wasmi", "*"),
        conflict,
        20,
    );
    let tokio = [
        "parking_lot_core 1.0.0 | smallvec ^1.6.1",
        "smallvec 2.0.0-alpha.3",
        "tokio 1.35.1 {default=parking_lot_core; parking_lot_core=dep:parking_lot_core} | parking_lot_core ^1.0.0 ?",
    ];
    check("test_03_prerelease_semver", &tokio, ("tokio", lowered), conflict, 20);
    let windows = ["windows 1.0.0 {Win32=Win32_Foundation; Win32_Foundation=Win32}"];
    let root = ("windows", "^1.0.0 +Win32_Foundation -default");
    check("test_04_cyclic_features", &windows, root, &["windows 1.0.0"], 20);
    let cycle = [
        "async-global-executor 1.0.0 {io-lifetimes=dep:io-lifetimes} | io-lifetimes ^1.0.0 ?",
        "io-lifetimes 1.0.0 | test ^1.0.0 +async-global-executor -default",
        "test 1.0.0 {async-global-executor=dep:async-global-executor} | \
         async-global-executor ^1.0.0 ? +io-lifetimes -default",
    ];
    check(
        "test_05_cyclic_optional_dependencies",
        &cycle,
        ("test", "*"),
        &["test 1.0.0"],
        20,
    );
    let cycle = ["a 1.0.0", "a 1.0.1 | dep *", "dep 1.0.0 | a *"];
    check(
        "test_06_cyclic_dependencies",
        &cycle,
        ("dep", "*"),
        &["a 1.0.0", "dep 1.0.0"],
        20,
    );
    for edge in ["dep * !dev", "dep * ?"] {
        check(
            "an inactive edge does not force an older version",
            &["a 1.0.0", &format!("a 1.0.1 | {edge}"), "dep 1.0.0 | a *"],
            ("dep", "*"),
            &["a 1.0.1", "dep 1.0.0"],
            20,
        );
    }
    // This cycle crosses an intermediate package. Only the cyclic candidate needs the fourth index.
    let (names, answer) = generated(
        &[
            "a 1.0.0",
            "a 1.0.1 | dep *, extra *",
            "dep 1.0.0 | mid *",
            "mid 1.0.0 | a *",
            "extra 1.0.0",
        ],
        &[("dep".to_owned(), "*".to_owned())],
        false,
    );
    assert_eq!(rendered(&names, &answer.outcome), ["a 1.0.0", "dep 1.0.0", "mid 1.0.0"]);
    assert_eq!(answer.stats.requests, 3);
    check(
        "test_07_self_dependency",
        &["dep 1.0.0 | dep *"],
        ("dep", "*"),
        &["dep 1.0.0"],
        20,
    );
    let own = ["a 1.0.0 {a=dep:a} | a ^1.0.0 ?"];
    check(
        "test_08_activated_optional_self_dependency",
        &own,
        ("a", "^1.0.0 +a -default"),
        &["a 1.0.0"],
        20,
    );
    let regex = [
        "memchr 1.0.0",
        "regex 1.4.6 {default=memchr; memchr=dep:memchr} | memchr ^1.0.0 ?",
        "sv-parser 1.0.0 | regex ^1.0.0 +default -default",
        "svlint 1.0.0 | regex ^1.5, regex ^1 !build, sv-parser *",
    ];
    check(
        "test_09_build_dependency_with_same_name",
        &regex,
        ("svlint", "*"),
        conflict,
        20,
    );
    let root = ["root 1.0.1"];
    check(
        "test_10_root_dev_dependency_with_same_name",
        &root,
        ("root", "=1.0.1"),
        &["root 1.0.1"],
        20,
    );
    let burn = ["burn-core 1.0.0 {default=burn-ndarray/std} | burn-ndarray * !dev"];
    check(
        "test_11_dev_dependency",
        &burn,
        ("burn-core", lowered),
        &["burn-core 1.0.0"],
        20,
    );
    let borsh = [
        "borsh 1.0.0 {std=; borsh-derive=dep:borsh-derive} | borsh-derive ^1.0.0 ?",
        "rust_decimal 1.0.0 {default=borsh/std; borsh=dep:borsh} | borsh ^1.0.0 ? +borsh-derive -default",
    ];
    check(
        "test_12_weak_dependencies",
        &borsh,
        ("rust_decimal", lowered),
        &["rust_decimal 1.0.0"],
        20,
    );
    let winnow = [
        "memchr 1.0.0 {std=dep:std} | std ^1.0.0 ?",
        "winnow 1.0.0 {default=memchr/std; simd=dep:memchr} | memchr ^1.0.0 ?",
    ];
    check(
        "test_13_weak_dependencies",
        &winnow,
        ("winnow", lowered),
        &["winnow 1.0.0"],
        20,
    );
    let perf = [
        "a 1.0.0 | bad *",
        "b 1.0.0 {perf-literal=dep:a} | a ^1.0.0 ?",
        "c 1.0.0 {perf-literal=b/perf-literal; perf-literal-multisubstring=dep:b} | b ^1.0.0 ?",
        "dep 1.0.0 {default=c/perf-literal} | c *",
    ];
    check(
        "test_14_weak_dependencies",
        &perf,
        ("dep", lowered),
        &["c 1.0.0", "dep 1.0.0"],
        20,
    );
    let js = ["js 1.0.0 links=js", "dep 1.0.0 links=js | js *"];
    check("test_15_duplicate_sys_crate", &js, ("dep", "*"), conflict, 20);
    let missing = ["b 1.0.0 {c=dep:c} | c ^1.0.0 ?", "dep 1.0.0 {d=b/c} | b *"];
    check(
        "test_16_missing_optional_dependency",
        &missing,
        ("dep", "^1.0.0 +d -default"),
        conflict,
        20,
    );
    let rustix = ["rustix 1.0.0 {alloc=; default=alloc; rustc-dep-of-std=dep:alloc} | alloc ^1.0.0 ?"];
    let name = "test_17_feature_shadowing_missing_optional_dependency";
    check(name, &rustix, ("rustix", lowered), &["rustix 1.0.0"], 20);
    let rustix = [
        "alloc 1.0.0 | bad *",
        "rustix 1.0.0 {alloc=; default=dep:alloc; rustc-dep-of-std=alloc} | alloc ^1.0.0 ?",
    ];
    let name = "test_18_feature_shadowing_activated_optional_dependency";
    check(name, &rustix, ("rustix", lowered), conflict, 20);
    let iced = [
        "iced 1.0.0 {default=iced_wgpu; iced_wgpu=dep:iced_wgpu} | iced_wgpu ^1.0.0 ?, iced_wgpu ^1.0.0 ? +webgl -default",
        "iced_wgpu 1.0.0 {webgl=}",
    ];
    let answer = ["iced 1.0.0", "iced_wgpu 1.0.0"];
    check(
        "test_19_same_dep_twice_feature_unification",
        &iced,
        ("iced", lowered),
        &answer,
        20,
    );
    let cookies = "^1.0.0 +cookies -default";
    let ureq = [
        "c 1.0.0",
        "ureq 1.0.0 {cookies=dep:c} | c ^1.0.0 ?",
        "dep 1.0.0 {cookies=ureq/c} | ureq *",
    ];
    check("test_20_no_implicit_feature", &ureq, ("dep", cookies), conflict, 20);
    let ureq = [
        "c 1.0.0",
        "ureq 1.0.0 {c=dep:c} | c ^1.0.0 ?",
        "dep 1.0.0 {cookies=ureq/c} | ureq *",
    ];
    check(
        "test_21_implicit_feature",
        &ureq,
        ("dep", cookies),
        &["c 1.0.0", "dep 1.0.0", "ureq 1.0.0"],
        20,
    );
    let fuel = "fuel-tx 1.0.0 {default=serde/default; serde=serde_json; serde_json=dep:serde_json} | \
                serde *, serde_json ^1.0.0 ?";
    check(
        "test_22_missing_explicit_default_feature",
        &[fuel, "serde 1.0.0"],
        ("fuel-tx", lowered),
        conflict,
        20,
    );
    let std = ["a 1.0.0", "b 1.0.0 {default=std; std=} | a ^1.0.0"];
    let name = "test_23_no_need_for_explicit_default_feature";
    check(name, &std, ("b", lowered), &["a 1.0.0", "b 1.0.0"], 20);
    let syn = [
        "proc-macro2 1.0.0 {proc-macro=}",
        "syn 1.0.0 {proc-macro=proc-macro2/proc-macro} | proc-macro2 *",
        "serde_derive 1.0.0 | syn ^1.0.0 +proc-macro -default",
    ];
    let answer = ["proc-macro2 1.0.0", "serde_derive 1.0.0", "syn 1.0.0"];
    check("test_24_dep_feature", &syn, ("serde_derive", "*"), &answer, 20);
    let root = ("syn", "^1.0.0 +proc-macro -default");
    check(
        "test_25_dep_feature",
        &syn[..2],
        root,
        &["proc-macro2 1.0.0", "syn 1.0.0"],
        20,
    );
    let quote = [
        "quote 1.0.0 {proc-macro=}",
        "syn 1.0.0 {default=quote dep:quote quote/proc-macro quote?; quote=dep:quote} | quote ^1.0.0 ?",
    ];
    let name = "test_26_implicit_feature_with_dep_feature";
    check(name, &quote, ("syn", lowered), &["quote 1.0.0", "syn 1.0.0"], 20);
    let shadow = [
        "a 1.0.0 {b=x; default=dep:b b/native b?; x=dep:x} | b ^1.0.0 ?, x ^1.0.0 ?",
        "b 1.0.0 {native=}",
    ];
    check(
        "test_27_dep_feature_activating_shadowing_feature",
        &shadow,
        ("a", lowered),
        conflict,
        20,
    );
    let name = "test_28_dep_feature_not_activating_shadowing_feature";
    check(
        name,
        &[fuel, "serde 1.0.0 {default=}"],
        ("fuel-tx", lowered),
        &["fuel-tx 1.0.0", "serde 1.0.0"],
        20,
    );
}

/// SplitMix64 (test support): the generator of the domains below, so each seed gives one domain on each host.
pub(crate) struct Mix(pub(crate) u64);

impl Mix {
    pub(crate) fn below(&mut self, bound: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        usize::try_from((mixed ^ (mixed >> 31)) % bound as u64).unwrap_or(0)
    }
}

/// A generated domain (test support): four packages, each with versions in the buckets `0.1`, `1`, and `2`. Edges
/// have each kind of requirement, and some are optional, ask for `f`, or turn `default` off. Versions have `f`, `g`,
/// and `default` features with each entry kind, plus `links` values. Filter marks include `yanked` and `rust-version`
/// above or below 1.80. Its lines are those of [`Fixture`], and its root requirements are pairs of a package and a
/// requirement with the flags of an edge.
fn domain(mix: &mut Mix) -> (Vec<String>, Vec<(String, String)>) {
    const VERSIONS: [&str; 5] = ["0.1.0", "1.0.0", "1.1.0", "1.2.0", "2.0.0"];
    const OPS: [&str; 5] = ["^", ">=", "<", "=", "~"];
    const MARKS: [&str; 10] = [
        "",
        "",
        "",
        "",
        "",
        " links=a",
        " links=b",
        " yanked",
        " rust=1.90",
        " rust=1.70",
    ];
    let requirement = |mix: &mut Mix| match mix.below(6) {
        5 => "*".to_owned(),
        op => format!("{}{}", OPS[op], VERSIONS[mix.below(5)]),
    };
    let flags = |mix: &mut Mix| {
        let feature = if mix.below(4) == 0 { " +f" } else { "" };
        let default = if mix.below(4) == 0 { " -default" } else { "" };
        format!("{feature}{default}")
    };
    let mut lines = Vec::new();
    for package in 0..4 {
        let mut versions: Vec<&str> = VERSIONS.iter().copied().filter(|_| mix.below(2) == 0).collect();
        if versions.is_empty() {
            versions.push(VERSIONS[mix.below(5)]);
        }
        for version in versions {
            let mark = MARKS[mix.below(MARKS.len())];
            let mut targets: Vec<usize> = (0..mix.below(3)).map(|_| (package + 1 + mix.below(3)) % 4).collect();
            targets.sort_unstable();
            targets.dedup();
            let edges: Vec<String> = (targets.iter())
                .map(|to| {
                    let optional = if mix.below(3) == 0 { " ?" } else { "" };
                    format!("p{to} {}{optional}{}", requirement(mix), flags(mix))
                })
                .collect();
            // Each entry names an edge, or `p9`, which no edge has.
            let entry = |mix: &mut Mix| {
                let dep = targets
                    .get(mix.below(targets.len() + 1))
                    .map_or_else(|| "p9".to_owned(), |to| format!("p{to}"));
                match mix.below(5) {
                    0 => "g".to_owned(),
                    1 => "f".to_owned(),
                    2 => format!("dep:{dep}"),
                    3 => format!("{dep}/f"),
                    _ => format!("{dep}?"),
                }
            };
            let mut features = Vec::new();
            for (name, chance) in [("f", 2), ("g", 3), ("default", 3)] {
                if mix.below(chance) == 0 {
                    let entries: Vec<String> = (0..mix.below(3)).map(|_| entry(mix)).collect();
                    features.push(format!("{name}={}", entries.join(" ")));
                }
            }
            let features = match features.is_empty() {
                true => String::new(),
                false => format!(" {{{}}}", features.join("; ")),
            };
            lines.push(format!("p{package} {version}{mark}{features} | {}", edges.join(", ")));
        }
    }
    let roots = (0..1 + mix.below(2))
        .map(|root| (format!("p{root}"), format!("{}{}", requirement(mix), flags(mix))))
        .collect();
    (lines, roots)
}

/// An edge or a root requirement, as the oracle reads it: `name requirement [?] [+f] [-default]`.
struct Want {
    name: String,
    requirement: crate::format::semver::VersionReq,
    optional: bool,
    features: Vec<String>,
    default: bool,
}

impl Want {
    fn read(text: &str) -> Self {
        let mut words = text.split(' ');
        let mut want = Self {
            name: words.next().unwrap().to_owned(),
            requirement: crate::format::semver::VersionReq::parse(words.next().unwrap()).unwrap(),
            optional: false,
            features: Vec::new(),
            default: true,
        };
        for flag in words {
            match flag {
                "?" => want.optional = true,
                "-default" => want.default = false,
                _ => want.features.push(flag.strip_prefix('+').unwrap().to_owned()),
            }
        }
        want
    }
}

/// One version of a generated domain, as the oracle reads its line.
struct Line {
    name: String,
    version: Version,
    links: Option<String>,
    /// Whether a filter removes it: it is yanked, or its `rust-version` is above 1.80.
    removed: bool,
    features: Vec<(String, Vec<String>)>,
    edges: Vec<Want>,
}

impl Line {
    fn read(line: &str) -> Self {
        let (head, edges) = line.split_once(" | ").unwrap_or((line, ""));
        let (head, features) = head.split_once(" {").unwrap_or((head, ""));
        let mut words = head.split(' ');
        let mut read = Self {
            name: words.next().unwrap().to_owned(),
            version: Version::parse(words.next().unwrap()).unwrap(),
            links: None,
            removed: false,
            features: (features
                .trim_end_matches('}')
                .split("; ")
                .filter(|text| !text.is_empty()))
            .map(|feature| {
                let (name, entries) = feature.split_once('=').unwrap();
                (name.to_owned(), entries.split_whitespace().map(str::to_owned).collect())
            })
            .collect(),
            edges: (edges.split(", ").filter(|edge| !edge.is_empty()))
                .map(Want::read)
                .collect(),
        };
        for word in words {
            match word {
                "yanked" | "rust=1.90" => read.removed = true,
                "rust=1.70" => {}
                _ => read.links = Some(word.strip_prefix("links=").unwrap().to_owned()),
            }
        }
        read
    }
}

/// Oracle: independently checks whether some choice of at most one version per bucket obeys every rule. Under `deny`,
/// allows at most one bucket per package. A filter removes each yanked version and each version above the bound. No
/// two chosen versions share a `links` value. Each requirement, and each edge of a chosen version that applies, takes
/// a chosen version of its package that it matches. Where it matches two, each choice is tried.
fn satisfiable(lines: &[String], roots: &[(String, String)], deny: bool) -> bool {
    let lines: Vec<Line> = lines.iter().map(|line| Line::read(line)).collect();
    let roots: Vec<Want> = (roots.iter())
        .map(|(name, requirement)| Want::read(&format!("{name} {requirement}")))
        .collect();
    // Each bucket of each package, with the index of each version that the filters keep.
    let mut buckets: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, line) in lines.iter().enumerate().filter(|(_, line)| !line.removed) {
        let key = format!("{} {}", line.name, line.version.compat_bucket());
        match buckets.iter_mut().find(|(other, _)| *other == key) {
            Some((_, members)) => members.push(index),
            None => buckets.push((key, vec![index])),
        }
    }
    let mut choice = vec![0; buckets.len()];
    loop {
        let chosen: Vec<usize> = (choice.iter().zip(&buckets))
            .filter(|(pick, _)| **pick > 0)
            .map(|(pick, (_, members))| members[pick - 1])
            .collect();
        let pairs = || (chosen.iter().enumerate()).flat_map(|(at, &a)| chosen[at + 1..].iter().map(move |&b| (a, b)));
        let single = !deny || pairs().all(|(a, b)| lines[a].name != lines[b].name);
        let linked = pairs().all(|(a, b)| lines[a].links.is_none() || lines[a].links != lines[b].links);
        if single && linked && bound(&lines, &roots, &chosen) {
            return true;
        }
        // The next choice, as a number whose digit for each bucket counts its versions and absent.
        let Some(digit) = (0..buckets.len()).find(|&digit| choice[digit] < buckets[digit].1.len()) else {
            return false;
        };
        choice[digit] += 1;
        choice[..digit].fill(0);
    }
}

/// Whether some choice of a version for each requirement and edge that matches two chosen versions makes `chosen`
/// keep each rule of [`closes`].
fn bound(lines: &[Line], roots: &[Want], chosen: &[usize]) -> bool {
    let matching = |want: &Want| -> Vec<usize> {
        (chosen.iter().copied())
            .filter(|&at| lines[at].name == want.name && want.requirement.matches(&lines[at].version))
            .collect()
    };
    // Each requirement or edge of two or more matches: its dependent (`None` for the root), name, and requirement, and
    // the versions that it matches.
    type Wide<'a> = ((Option<usize>, &'a str, String), Vec<usize>);
    let mut wide: Vec<Wide<'_>> = Vec::new();
    let wants = (roots.iter().map(|root| (None, root))).chain(
        chosen
            .iter()
            .flat_map(|&at| lines[at].edges.iter().map(move |edge| (Some(at), edge))),
    );
    for (dependent, want) in wants {
        let key = (dependent, want.name.as_str(), want.requirement.to_string());
        let found = matching(want);
        if found.len() > 1 && !wide.iter().any(|(other, _)| *other == key) {
            wide.push((key, found));
        }
    }
    let mut pick = vec![0; wide.len()];
    loop {
        let take = |dependent: Option<usize>, want: &Want| -> Option<usize> {
            let found = matching(want);
            match found[..] {
                [] => None,
                [only] => Some(only),
                _ => {
                    let key = (dependent, want.name.as_str(), want.requirement.to_string());
                    let at = wide.iter().position(|(other, _)| *other == key)?;
                    Some(wide[at].1[pick[at]])
                }
            }
        };
        if closes(lines, roots, chosen, take) {
            return true;
        }
        let Some(digit) = (0..wide.len()).find(|&digit| pick[digit] + 1 < wide[digit].1.len()) else {
            return false;
        };
        pick[digit] += 1;
        pick[..digit].fill(0);
    }
}

/// Whether `chosen` obeys each rule when `take` supplies the version selected by each requirement or edge. Computes
/// enabled features and optional edges to their fixed point. A feature is declared where it is on. Entry `g` enables
/// `g`. `dep:x` enables optional edge `x`, which must exist. `x/f` enables `f` wherever edge `x` applies. `x?`
/// enables feature `x` wherever optional edge `x` is enabled. A requirement or an edge that applies takes a version,
/// with its features, and `default` where that version declares it: the newest version, among those that its
/// dependent takes, that it accepts (rule 9). It accepts a version that it matches, which declares each of its own
/// features, and each `f` of an entry `x/f` of a feature of its dependent, where `x` is its name.
fn closes(
    lines: &[Line],
    roots: &[Want],
    chosen: &[usize],
    take: impl Fn(Option<usize>, &Want) -> Option<usize>,
) -> bool {
    let mut on: std::collections::BTreeSet<(usize, String)> = std::collections::BTreeSet::new();
    let mut optional: std::collections::BTreeSet<(usize, String)> = std::collections::BTreeSet::new();
    loop {
        let size = (on.len(), optional.len());
        // Each requirement and edge that applies, with the features that it asks for, and `default`.
        let mut asks: Vec<(Option<usize>, &Want, Vec<String>, bool)> = (roots.iter())
            .map(|root| (None, root, root.features.clone(), root.default))
            .collect();
        for &at in chosen {
            for edge in &lines[at].edges {
                if !edge.optional || optional.contains(&(at, edge.name.clone())) {
                    asks.push((Some(at), edge, edge.features.clone(), edge.default));
                }
            }
        }
        for (at, feature) in on.clone() {
            let Some((_, entries)) = lines[at].features.iter().find(|(name, _)| *name == feature) else {
                return false;
            };
            for entry in entries {
                if let Some(dep) = entry.strip_prefix("dep:") {
                    if !(lines[at].edges.iter()).any(|edge| edge.name == dep && edge.optional) {
                        return false;
                    }
                    optional.insert((at, dep.to_owned()));
                } else if let Some((dep, wanted)) = entry.split_once('/') {
                    let on = |edge: &&Want| !edge.optional || optional.contains(&(at, dep.to_owned()));
                    for edge in lines[at].edges.iter().filter(|edge| edge.name == dep).filter(on) {
                        asks.push((Some(at), edge, vec![wanted.to_owned()], false));
                    }
                } else if let Some(dep) = entry.strip_suffix('?') {
                    if optional.contains(&(at, dep.to_owned())) {
                        on.insert((at, dep.to_owned()));
                    }
                } else {
                    on.insert((at, entry.clone()));
                }
            }
        }
        let mut taken = Vec::with_capacity(asks.len());
        for (dependent, want, features, default) in asks {
            let Some(to) = take(dependent, want) else {
                return false;
            };
            taken.push((dependent, want, to));
            on.extend(features.into_iter().map(|feature| (to, feature)));
            if default && lines[to].features.iter().any(|(name, _)| name == "default") {
                on.insert((to, "default".to_owned()));
            }
        }
        if (on.len(), optional.len()) == size {
            let accepts = |dependent: Option<usize>, want: &Want, at: usize| {
                let weak = (dependent.into_iter().flat_map(|from| &lines[from].features))
                    .flat_map(|(_, entries)| entries)
                    .filter_map(|entry| entry.split_once('/'))
                    .filter(|(name, _)| *name == want.name)
                    .map(|(_, feature)| feature.to_owned());
                want.requirement.matches(&lines[at].version)
                    && (want.features.iter().cloned().chain(weak))
                        .all(|feature| lines[at].features.iter().any(|(name, _)| *name == feature))
            };
            return taken.iter().all(|&(dependent, want, to)| {
                taken.iter().all(|&(other, _, newer)| {
                    other != dependent
                        || lines[newer].name != want.name
                        || lines[newer].version <= lines[to].version
                        || !accepts(dependent, want, newer)
                })
            });
        }
    }
}

/// Test request for lone package `root` with crates.io requirements `roots` and their edge flags. Uses no publish
/// age, MSRV 1.80, and `deny` or `deny-public`. Generated domains need no manifest.
fn direct(names: &mut Interner, roots: &[(String, String)], deny: bool) -> ResolveRequest {
    let registry = Source::Registry("crates-io".into());
    let requirements = (roots.iter())
        .map(|(name, requirement)| {
            let mut words = requirement.split(' ');
            let name = names.intern_str(name).unwrap();
            let version = Some(crate::format::semver::VersionReq::parse(words.next().unwrap()).unwrap());
            let mut spec = project::DepSpec::default();
            for flag in words {
                match flag {
                    "-default" => spec.default_features = false,
                    _ => spec
                        .features
                        .push(names.intern_str(flag.strip_prefix('+').unwrap()).unwrap()),
                }
            }
            let written = project::Requirement {
                name,
                version,
                source: registry.clone(),
                shared: false,
                features: Vec::new(),
                default_features: None,
            };
            super::Requirement {
                id: super::Key {
                    manifest: "subrosa.toml".to_owned(),
                    path: format!("deps.{}", names.text(name)),
                },
                entry: format!("deps.{}", names.text(name)),
                member: 0,
                dep: project::Dep {
                    name,
                    class: project::DepClass::Normal,
                    krate: None,
                    target: project::Target::External(Box::new(written)),
                    spec: Some(Box::new(spec)),
                },
                targets: None,
            }
        })
        .collect();
    ResolveRequest {
        roots: vec![super::Member {
            name: names.intern_str("root").unwrap(),
            dir: PathBuf::new(),
            links: None,
            rust_version: None,
            version: None,
        }],
        requirements,
        removed: Vec::new(),
        patches: Vec::new(),
        policy: super::Policy {
            denied: Vec::new(),
            features: Vec::new(),
            duplicates: if deny { "deny" } else { "deny-public" },
            min_publish_age: 0,
            allow: Vec::new(),
            msrv: Some((Version::new(1, 80, 0), 0)),
            toolchain: None,
            judged: Vec::new(),
        },
        targets: Vec::new(),
        registries: Vec::new(),
        indexes: Vec::new(),
    }
}

/// Contract: generated domains include features, optional edges, `default`,
/// `links`, and filters. Under `deny` and `deny-public`, the solver succeeds exactly when a solution exists. The
/// validator checks each answer that it gives. The oracle enumerates version choices, including each edge version
/// where two match. It implements rules without solver, encoding, or validator code. It computes feature fixed points
/// independently. Catches learned incompatibilities stronger than their causes that prune solutions, including lost
/// partial satisfiers and backjumps to incorrect levels. Catches shared encoding and validator defects in feature
/// grammar and filters. Seeds 0 to 499 and 1420 give equal domains on each host. Seed 1420 catches a missing first
/// version tie after a bucket retry.
#[test]
fn the_solver_agrees_with_an_exhaustive_oracle() {
    for seed in (0..500).chain([1420]) {
        let (lines, roots) = domain(&mut Mix(seed));
        for deny in [true, false] {
            let (names, resolution) = generated(&lines, &roots, deny);
            let answer = rendered(&names, &resolution.outcome);
            let expected = satisfiable(&lines, &roots, deny);
            assert_eq!(
                answer != ["conflict"],
                expected,
                "seed {seed}, deny {deny}: {lines:?} {roots:?} gave {answer:?}"
            );
            if let Err(conflict) = &resolution.outcome {
                reads_whole(&names, &lines, (&roots, deny), conflict);
            }
        }
    }
}

/// Contract: each conflict report concludes. References use numbers assigned by earlier lines. Lines
/// never repeat, even for repeated tree statements. The dense `deny` registry below proves `p3 2.2.0` impossible
/// twice. Each line opens with `Because` or `And because`, and an empty line opens a new branch. Catches incomplete
/// reports, references to later or missing numbers, repeated steps, and lines outside the report grammar. Oracle: the
/// grammar of the explanations.
fn reads_whole(
    names: &crate::model::Names,
    lines: &[String],
    (roots, deny): (&[(String, String)], bool),
    conflict: &super::Conflict,
) {
    let request = direct(&mut names.write(), roots, deny);
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let fixture = Fixture::new(&mut names.write(), &lines);
    let explanation = super::explain(&request, names, fixture, 0, &super::Prefer::default(), conflict).unwrap();
    let report = &explanation.lines;
    assert!(
        report
            .last()
            .is_some_and(|last| last.ends_with("the requirements have no solution.")),
        "{report:#?}"
    );
    let mut given = 0;
    for (at, line) in report.iter().enumerate() {
        let body = line
            .strip_suffix(&format!(" ({})", given + 1))
            .inspect(|_| given += 1)
            .unwrap_or(line);
        let named = body
            .split(" (")
            .skip(1)
            .filter_map(|rest| rest.split_once(')')?.0.parse::<usize>().ok());
        for number in named {
            assert!(
                number <= given && !line.ends_with(&format!(" ({number})")),
                "{at}: {report:#?}"
            );
        }
        assert!(
            !line.contains("(#") && (line.is_empty() || !report[..at].contains(line)),
            "{at}: {report:#?}"
        );
        let next = report.get(at + 1).map_or("", String::as_str);
        assert!(
            if line.is_empty() {
                next.starts_with("Because ")
            } else {
                line.starts_with("Because ") || line.starts_with("And because ")
            },
            "{at}: {report:#?}"
        );
    }
}

/// The report of a conflict whose tree proves one statement twice reads whole (see [`reads_whole`]).
#[test]
fn a_statement_proved_twice_renders_once() {
    let mut mix = Mix(10);
    let mut lines = Vec::new();
    for package in 0..8 {
        for (major, minor) in (0..3).flat_map(|major| (0..4).map(move |minor| (major, minor))) {
            let version = if major == 0 {
                format!("0.9.{minor}")
            } else {
                format!("{major}.{minor}.0")
            };
            let edges: Vec<String> = (0..3)
                .filter(|_| package + 1 < 8)
                .map(|_| {
                    format!(
                        "p{} ^{}.{}.0",
                        package + 1 + mix.below(7 - package),
                        1 + mix.below(2),
                        mix.below(4)
                    )
                })
                .collect();
            lines.push(format!("p{package} {version} | {}", edges.join(", ")));
        }
    }
    let roots: Vec<(String, String)> = (0..3).map(|root| (format!("p{root}"), "^1.0.0".to_owned())).collect();
    let (names, resolution) = generated(&lines, &roots, true);
    let Err(conflict) = &resolution.outcome else {
        panic!("the dense registry resolves");
    };
    reads_whole(&names, &lines, (&roots, true), conflict);
}

/// Each record of `outcome` as text: its version, and the version that each of its edges binds, or `conflict`.
fn recorded(names: &crate::model::Names, outcome: &Result<super::Solution, super::Conflict>) -> Vec<String> {
    let Ok(solution) = outcome else {
        return vec!["conflict".to_owned()];
    };
    let names = names.read();
    let text =
        |record: &super::Record| format!("{} {}", names.text(record.candidate().name), record.candidate().version);
    (solution.records().iter())
        .map(|record| {
            let edges: Vec<String> = (record.edges().iter())
                .map(|&(edge, to)| {
                    let dep = names.text(record.candidate().deps[edge as usize].name);
                    format!("{dep} {}", text(&solution.records()[to as usize]))
                })
                .collect();
            format!("{} > {}", text(record), edges.join(", "))
        })
        .collect()
}

/// Test support: lines and requirements named by `conflict`'s derivation tree. Includes fact requirements, edge-fact
/// edges at each term version, and each `x` edge from `x/f`.
fn named(
    names: &crate::model::Names,
    lines: &[String],
    roots: &[(String, String)],
    conflict: &super::Conflict,
) -> (Vec<String>, Vec<(String, String)>) {
    use super::{encode::Fact, solve::Cause, validate::Subject};
    let read: Vec<Line> = lines.iter().map(|line| Line::read(line)).collect();
    let edges = |line: &str| -> Vec<String> {
        let edges = line.split_once(" | ").map_or("", |(_, edges)| edges);
        edges
            .split(", ")
            .filter(|edge| !edge.is_empty())
            .map(str::to_owned)
            .collect()
    };
    // The line of each value of a package: the kept versions of its bucket, oldest first.
    let values = |name: &str, bucket| -> Vec<usize> {
        let mut found: Vec<usize> = (0..read.len())
            .filter(|&at| read[at].name == name && read[at].version.compat_bucket() == bucket && !read[at].removed)
            .collect();
        found.sort_by(|&a, &b| read[a].version.cmp(&read[b].version));
        found
    };
    let line_of = |name: &str, version: &Version| {
        (0..read.len()).find(|&at| read[at].name == name && read[at].version == *version)
    };
    let mut tree = vec![conflict.root];
    let mut at = 0;
    while at < tree.len() {
        if let Cause::Derived(left, right) = conflict.incompatibilities[tree[at] as usize].cause {
            tree.extend(
                [left, right]
                    .into_iter()
                    .filter(|cause| !tree.contains(cause))
                    .collect::<Vec<_>>(),
            );
        }
        at += 1;
    }
    let mut kept_roots = vec![false; roots.len()];
    let mut kept: Vec<Vec<bool>> = lines.iter().map(|line| vec![false; edges(line).len()]).collect();
    for step in tree {
        let incompatibility = &conflict.incompatibilities[step as usize];
        let Cause::Fact(fact) = incompatibility.cause else {
            continue;
        };
        let first = incompatibility
            .terms
            .first()
            .map(|term| (&conflict.subjects[term.var as usize], &term.set));
        match (&conflict.facts[fact as usize], first) {
            (Fact::Requirement(index), _) => kept_roots[*index as usize] = true,
            (Fact::Edge(version, edge), Some((Subject::Package((_, name, bucket)), set))) => {
                let name = names.read().text(*name).to_owned();
                let shown = line_of(&name, version).map(|at| edges(&lines[at])[*edge as usize].clone());
                let versions = values(&name, *bucket);
                for value in set
                    .iter()
                    .map(crate::model::Id::index)
                    .filter(|&value| value < versions.len())
                {
                    let at = versions[value];
                    for (index, text) in edges(&lines[at]).iter().enumerate() {
                        kept[at][index] |= Some(text) == shown.as_ref();
                    }
                }
            }
            (Fact::Edge(version, edge), Some((Subject::Dep((_, name, _), _), _))) => {
                let at = line_of(names.read().text(*name), version).unwrap();
                kept[at][*edge as usize] = true;
            }
            (Fact::Entry(entry), Some((Subject::Feature((_, name, bucket), feature), set))) => {
                let name = names.read().text(*name).to_owned();
                let at = values(&name, *bucket)[set.iter().next().unwrap().index()];
                let feature = names.read().text(*feature).to_owned();
                let entries = &read[at]
                    .features
                    .iter()
                    .find(|(declared, _)| *declared == feature)
                    .unwrap()
                    .1;
                if let Some((dep, _)) = entries[*entry as usize].split_once('/') {
                    for (index, text) in edges(&lines[at]).iter().enumerate() {
                        kept[at][index] |= text.split(' ').next() == Some(dep);
                    }
                }
            }
            _ => {}
        }
    }
    let lines = (lines.iter().zip(&kept))
        .map(|(line, kept)| {
            let head = line.split_once(" | ").map_or(line.as_str(), |(head, _)| head);
            let edges: Vec<String> = edges(line)
                .into_iter()
                .zip(kept)
                .filter(|(_, kept)| **kept)
                .map(|(edge, _)| edge)
                .collect();
            format!("{head} | {}", edges.join(", "))
        })
        .collect();
    let roots = roots
        .iter()
        .zip(kept_roots)
        .filter(|(_, kept)| *kept)
        .map(|(root, _)| root.clone())
        .collect();
    (lines, roots)
}

/// Contract: the resolver binds each registry answer to its request, independent of delivery order.
/// Catches a result stored under the wrong key or a waiter that misses its answer.
/// Oracle: both edges accept only `b 1.0.0`. Without that version, the edge from `a` is impossible.
#[test]
fn the_answers_of_the_bridge_in_any_order_keep_the_outcome() {
    use crate::source::{Answer, Ask, Asking, Key};
    let roots = [("a".to_owned(), "1".to_owned()), ("c".to_owned(), "1".to_owned())];
    let cases: &[(&[&str], &[&str])] = &[
        (
            &["a 1.0.0 | b 1", "b 1.0.0", "b 2.0.0", "c 1.0.0 | b 1"],
            &["a 1.0.0 > b b 1.0.0", "b 1.0.0 > ", "c 1.0.0 > b b 1.0.0"],
        ),
        (&["a 1.0.0 | b 1", "b 2.0.0", "c 1.0.0 | b 2"], &["conflict"]),
    ];
    for (lines, expected) in cases {
        for deny in [true, false] {
            let names = Arc::new(crate::model::Names::new(&graph()));
            let request = Arc::new(direct(&mut names.write(), &roots, deny));
            for order in 0..10 {
                let mut fixture = Fixture::new(&mut names.write(), lines);
                let (names, request) = (Arc::clone(&names), Arc::clone(&request));
                let work = move |asker: &mut crate::sys::rt::Asker<Ask, (Key, Answer)>| {
                    let resolution = super::resolve(&request, &names, Asking::new(asker), 0, &super::Prefer::default());
                    recorded(&names, &resolution.unwrap().outcome)
                };
                let serve = async move |mut asks: crate::sys::rt::Receiver<Ask>,
                                        answers: crate::sys::rt::Sender<(Key, Answer)>| {
                    let (mut mix, mut pending) = (Mix(order), Vec::new());
                    loop {
                        if pending.is_empty() {
                            let Some((key, ..)) = asks.next().await else { return };
                            pending.push(key);
                        }
                        while let Some((key, ..)) = asks.ready() {
                            pending.push(key);
                        }
                        for _ in 0..=mix.below(pending.len()) {
                            let key: Key = pending.swap_remove(mix.below(pending.len()));
                            let answer = super::Index::versions(&mut fixture, &key.0, key.1);
                            answers.send((key, answer));
                        }
                        crate::sys::rt::yield_now().await;
                    }
                };
                let outcome = crate::sys::rt::Runtime::new()
                    .unwrap()
                    .run(async |context| context.ask(work, serve).await);
                assert_eq!(&outcome, expected, "deny {deny}, order {order}: {lines:?}");
            }
        }
    }
}

/// Contract (metamorphic properties): on the first 300 generated domains of the oracle, under `deny` and
/// `deny-public`, a removed requirement, or a removed edge that no feature
/// entry of its version names, keeps a solution. So does a removed version that the solution does not hold, and a
/// removed version never gives a conflict a solution. The requirements and edges that the facts of a derivation tree
/// name still conflict alone. For the first 20 solvable domains, 100 seeded index-line orders also produce equal
/// records. These permutations change file and symbol order. Catches index-order or hash-order-dependent answers,
/// learned incompatibilities broader than their causes, and facts relying on unnamed edges. Oracle: each property
/// follows from the rules, applied by hand.
#[test]
fn resolution_keeps_its_metamorphic_properties() {
    let solved = |lines: &[String], roots: &[(String, String)], deny: bool| {
        let (names, resolution) = generated(lines, roots, deny);
        recorded(&names, &resolution.outcome) != ["conflict"]
    };
    let mut shuffled = 0;
    for seed in 0..300 {
        let (lines, roots) = domain(&mut Mix(seed));
        for deny in [true, false] {
            let (names, resolution) = generated(&lines, &roots, deny);
            let records = recorded(&names, &resolution.outcome);
            assert_eq!(
                resolution.outcome.is_ok(),
                satisfiable(&lines, &roots, deny),
                "seed {seed}"
            );
            let without = |at: usize| -> Vec<String> {
                lines
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != at)
                    .map(|(_, line)| line.clone())
                    .collect()
            };
            let Err(conflict) = &resolution.outcome else {
                for at in 0..roots.len() {
                    let fewer: Vec<(String, String)> = (roots.iter().enumerate())
                        .filter(|(other, _)| *other != at)
                        .map(|(_, root)| root.clone())
                        .collect();
                    assert!(solved(&lines, &fewer, deny), "seed {seed}: without root {at}");
                }
                for (at, line) in lines.iter().enumerate() {
                    let (head, edges) = line.split_once(" | ").unwrap();
                    let edges: Vec<&str> = edges.split(", ").filter(|edge| !edge.is_empty()).collect();
                    for (index, edge) in edges.iter().enumerate() {
                        let dep = edge.split(' ').next().unwrap();
                        if [format!("dep:{dep}"), format!("{dep}/"), format!("{dep}?")]
                            .iter()
                            .any(|named| head.contains(named.as_str()))
                        {
                            continue;
                        }
                        let mut changed = lines.clone();
                        let rest: Vec<&str> = edges
                            .iter()
                            .enumerate()
                            .filter(|(other, _)| *other != index)
                            .map(|(_, edge)| *edge)
                            .collect();
                        changed[at] = format!("{head} | {}", rest.join(", "));
                        assert!(
                            solved(&changed, &roots, deny),
                            "seed {seed}: without edge {index} of {line}"
                        );
                    }
                    let version = head.split(' ').take(2).collect::<Vec<_>>().join(" ");
                    if !records.iter().any(|record| record.starts_with(&format!("{version} >"))) {
                        assert!(solved(&without(at), &roots, deny), "seed {seed}: without {version}");
                    }
                }
                // Seeded orders of the lines, for the first 20 domains with a solution.
                if shuffled < 20 {
                    shuffled += 1;
                    for order in 0..100 {
                        let mut mix = Mix(order);
                        let mut lines = lines.clone();
                        for at in (1..lines.len()).rev() {
                            lines.swap(at, mix.below(at + 1));
                        }
                        let (names, resolution) = generated(&lines, &roots, deny);
                        assert_eq!(
                            recorded(&names, &resolution.outcome),
                            records,
                            "seed {seed}, order {order}"
                        );
                    }
                }
                continue;
            };
            for at in 0..lines.len() {
                assert!(
                    !solved(&without(at), &roots, deny),
                    "seed {seed}: a conflict without line {at}"
                );
            }
            let (lines, roots) = named(&names, &lines, &roots, conflict);
            assert!(
                !solved(&lines, &roots, deny),
                "seed {seed}: the tree alone {lines:?} {roots:?}"
            );
        }
    }
    assert_eq!(shuffled, 20);
}

/// Contract: a conflict that the solver proves once is never searched again. Shared version edges
/// form one fact. Cargo's `resolving_with_deep_traps` has 200 levels of 99 versions, with the last level missing. It
/// fails in one decision per level and root. Learned incompatibilities remain facts. A generated domain made
/// unsatisfiable by `deny` must fail within a bound: seed 7, 40 packages, each edge on one major. A version refuted
/// by its own facts is no decision. Thus, `top` versions pinning a missing package leave at their refutation level.
/// A feature uses its package's version. Edge facts appear when a version with that edge is first decided. Versions
/// never selected by a decision read no index files. Optional edges also share facts. A root pin forces the oldest of
/// 65 SDK versions. Catches per-version facts that search every version at each level. Catches propagation forgetting
/// learned incompatibilities and repeating conflicts. Catches refuted decisions backjumping past later levels. Catches
/// features walking newer package versions. Catches reading every version's edges at the first decision, and separate
/// facts for equal optional edges. The bounds are the decisions and the peak of this solver with some margin, so a
/// search that grows past them is the defect.
#[test]
fn the_solver_proves_each_conflict_once_and_reads_what_it_decides() {
    let mut traps = Vec::new();
    for level in 0..200 {
        for patch in 1..100 {
            traps.push(format!("level{level} 1.0.{patch} | level{} *", level + 1));
        }
    }
    let mut mix = Mix(7);
    let mut deny = Vec::new();
    for package in 0..40 {
        for (major, minor) in (0..3).flat_map(|major| (0..8).map(move |minor| (major, minor))) {
            let version = if major == 0 {
                format!("0.9.{minor}")
            } else {
                format!("{major}.{minor}.0")
            };
            let edges: Vec<String> = (0..3)
                .filter(|_| package + 1 < 40)
                .map(|_| {
                    let to = package + 1 + mix.below((40 - package - 1).min(20));
                    format!("p{to} ^{}.{}.0", 1 + mix.below(2), mix.below(4))
                })
                .collect();
            deny.push(format!("p{package} {version} | {}", edges.join(", ")));
        }
    }
    let roots: Vec<(String, String)> = (0..10).map(|root| (format!("p{root}"), "^1.0.0".to_owned())).collect();
    let cases = [
        (traps, vec![("level0".to_owned(), "*".to_owned())], false, 401),
        (deny, roots, true, 7_000),
    ];
    for (lines, roots, deny, bound) in cases {
        let names = crate::model::Names::new(&graph());
        let request = direct(&mut names.write(), &roots, deny);
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        let fixture = Fixture::new(&mut names.write(), &lines);
        let resolution = super::resolve(&request, &names, fixture, 0, &super::Prefer::default()).unwrap();
        assert!(
            resolution.outcome.is_err() && resolution.stats.decisions <= bound,
            "{:?}",
            resolution.stats
        );
    }
    // The first of 50 levels of two versions requires `top`, whose versions but the oldest each pin a version of `gone`,
    // which has none. The level after them asks for a feature of `web`, which a root holds at its oldest version.
    let mut lines = Vec::new();
    for level in 0..50 {
        let top = if level == 0 { ", top ^1" } else { "" };
        for version in ["1.0.0", "1.0.1"] {
            lines.push(format!("level{level} {version} | level{} *{top}", level + 1));
        }
    }
    lines.extend(["level50 1.0.0 | web ^1 +f".to_owned(), "top 1.0.0".to_owned()]);
    for patch in 1..100 {
        lines.push(format!("top 1.0.{patch} | gone =1.0.{patch}"));
    }
    lines.extend((0..100).map(|patch| format!("web 1.0.{patch} {{f=}}")));
    let roots = [("level0", "*"), ("web", "=1.0.0")].map(|(name, wanted)| (name.to_owned(), wanted.to_owned()));
    let (names, resolution) = generated(&lines, &roots, false);
    let answer = rendered(&names, &resolution.outcome);
    let found: Vec<&str> = (answer.iter())
        .map(String::as_str)
        .filter(|version| version.starts_with("top") || version.starts_with("web") || version.starts_with("level0"))
        .collect();
    assert_eq!(found, ["level0 1.0.1", "top 1.0.0", "web 1.0.0"]);
    assert!(
        resolution.stats.decisions <= 150 && resolution.stats.peak <= 8_000,
        "{:?}",
        resolution.stats
    );
    let mut lines = vec!["probe-leaf 1.0.0".to_owned(), "probe-leaf 1.0.1".to_owned()];
    for patch in 0..65 {
        let leaf = u32::from(patch != 0);
        lines.push(format!(
            "probe-sdk 1.0.{patch} {{default=full; full=dep:probe-leaf}} | probe-leaf =1.0.{leaf} ?"
        ));
    }
    let roots =
        [("probe-leaf", "=1.0.0"), ("probe-sdk", "^1.0.0")].map(|(name, wanted)| (name.to_owned(), wanted.to_owned()));
    let (names, resolution) = generated(&lines, &roots, false);
    assert_eq!(
        rendered(&names, &resolution.outcome),
        ["probe-leaf 1.0.0", "probe-sdk 1.0.0"]
    );
    assert!(resolution.stats.decisions <= 620, "{:?}", resolution.stats);
    // A version that no decision takes reads no index file for its edges.
    let names = crate::model::Names::new(&graph());
    let request = direct(&mut names.write(), &[("foo".to_owned(), "^1.0.0".to_owned())], false);
    let fixture = Fixture::new(
        &mut names.write(),
        &["foo 1.1.0", "foo 1.0.0 | old ^1.0.0", "old 1.0.0"],
    );
    let resolution = super::resolve(&request, &names, fixture, 0, &super::Prefer::default()).unwrap();
    assert_eq!(
        (
            resolution.outcome.map(|solution| solution.records().len()).ok(),
            resolution.stats.requests
        ),
        (Some(1), 1)
    );
    // A feature takes the version that its package holds, so the entry `x/g` of a newer version reads nothing.
    let roots = [("foo", "^1.0.0 +f"), ("bar", "^1.0.0")].map(|(name, wanted)| (name.to_owned(), wanted.to_owned()));
    let (names, resolution) = generated(
        &[
            "foo 1.0.0 {f=}",
            "foo 1.1.0 {f=x/g} | x ^1.0.0",
            "bar 1.0.0 | foo =1.0.0",
            "x 1.0.0 {g=}",
        ],
        &roots,
        false,
    );
    assert_eq!(
        (rendered(&names, &resolution.outcome), resolution.stats.requests),
        (vec!["bar 1.0.0".to_owned(), "foo 1.0.0".to_owned()], 2)
    );
}

/// Contract: each reader validates a record. A record decodes only when each edge of
/// each version names an edge of that version and a group of the record. Catches valid records rejected and
/// incompatible layouts accepted. Incompatible layouts let edges index past solve dependencies or groups. Oracle:
/// `Persist for Versions` layout. The final version's edges appear last as edge index, group, and required-edge
/// count. Each uses one varint byte below 128.
#[test]
fn an_index_record_decodes_only_with_its_edges_in_range() {
    use crate::format::state::{Decoder, Persist, Writer};
    let mut names = Interner::new(&graph());
    let fixture = Fixture::new(&mut names, &["beta 0.3.1 | alpha ^1"]);
    let mut w = Writer::into(Vec::new()).with_names(&names);
    fixture.0.values().next().unwrap().encode(&mut w);
    let body = w.finish();
    let decodes = |from_end: usize, value: u8| {
        let mut body = body.clone();
        let at = body.len() - from_end;
        body[at] = value;
        Runtime::new().unwrap().run(async |runtime| {
            let mut names = Interner::new(runtime.graph());
            let mut d = Decoder::with_budget(&body, runtime.buffers(), &mut names);
            super::Versions::decode(&mut d).is_some()
        })
    };
    // The record as written, edge 1 of a version with one edge, and group 1 of a record with one group.
    assert_eq!([decodes(3, 0), decodes(3, 1), decodes(2, 1)], [true, false, false]);
}

/// The conflict explanation for `request` against registry `lines` at 2026-10-17 00:00 UTC, or `solved`. Includes
/// lines, fixes, and unread versions.
fn explained(request: &ResolveRequest, names: &crate::model::Names, lines: &[&str]) -> Vec<String> {
    let mut fixture = Fixture::new(&mut names.write(), lines);
    let now = 1_792_195_200;
    let resolution = super::resolve(request, names, &mut fixture, now, &super::Prefer::default()).unwrap();
    let Err(conflict) = &resolution.outcome else {
        return vec!["solved".to_owned()];
    };
    let explanation = super::explain(request, names, fixture, now, &super::Prefer::default(), conflict).unwrap();
    (explanation.lines.into_iter())
        .chain(explanation.fixes.into_iter().map(|fix| format!("fix: {fix}")))
        .chain(
            explanation
                .unsupported
                .into_iter()
                .map(|version| format!("unread: {version}")),
        )
        .collect()
}

/// Contract: each checked derivation step renders as one line in PubGrub form. Uses "Because A and B,
/// C." or "And because B, C." Statements referenced later receive numbers in line order. A term renders against the
/// versions of its bucket, and a requirement names its key. If no retained version matches a requirement, lists
/// removed matching versions by reason. Otherwise, names the newest nearby release, never a prerelease. A missing
/// feature names the nearest declared one. A solve proves each fix. Tries requirement widening to the bucket, then
/// any release. Also tries feature removal, duplicate allowance, and the lowest solving `rust-version`. A version
/// that subrosa cannot read is named apart (SR6015). Catches lost or reordered lines, missing numbers, incorrect term
/// sets, and ineffective fixes. Also catches fixes selecting prereleases or excessive bounds and lost reasons. Also
/// catches dropped terms and `both` applied to three terms. Catches version runs split into single versions, lost
/// registries, and unexplained edges to nothing. Catches lost entries or `default` and incorrect feature or reason
/// counts. Catches toolchain fixes above the lowest release and nearest versions outside the bucket. Catches runs
/// spanning excluded versions and lost age fixes. Catches toolchain fixes from the last version read. Catches
/// requirement fixes proved only by `*`, which bypasses age restrictions. Oracle: the two error examples of the
/// PubGrub paper (N. Weizenbaum, 2018). subrosa proves each tree with one extra fact: `deny` permits one version per name.
/// The grammar of the explanations applies by hand to the registries below.
/// A widened requirement can bind a patched member. Its fix names the member version.
/// Catches fixes indexing absent records or suggesting a registry version in place of the member.
#[test]
fn a_conflict_explains_each_step_and_proves_each_fix() {
    let (mut request, names) = ask("alpha = \"3\"\n", "");
    request.roots.push(super::Member {
        name: names.intern("alpha").unwrap(),
        dir: PathBuf::from("alpha"),
        links: None,
        rust_version: None,
        version: Some(Version::parse("1.5.0").unwrap()),
    });
    request.patches.push(project::Patch {
        alias: None,
        domain: None,
        from: None,
        name: "alpha".to_owned(),
        source: Source::Path("alpha".to_owned()),
        version: None,
    });
    let explanation = explained(&request, &names, &["alpha 1.0.0"]);
    assert_eq!(
        explanation.last().map(String::as_str),
        Some("fix: require `alpha 1.5.0` at `deps.alpha` in `subrosa.toml`"),
        "{explanation:?}"
    );
    let case = |deps: &str, policy: &str, lines: &[&str]| {
        let (request, names) = ask(deps, policy);
        explained(&request, &names, lines)
    };
    let deny = "duplicates = \"deny\"\n";
    let linear = [
        "Because `foo 1.x` depends on `bar ^2.0.0` and `bar 2.x` depends on `baz ^3.0.0`, `foo 1.x` requires `baz 3.x`.",
        "And because `[policy] duplicates = \"deny\"` forbids `baz 3.x` and `baz 1.x` together, `foo 1.x` and `baz 1.x` \
         cannot both hold.",
        "And because `subrosa.toml` requires `baz ^1.0.0` at `deps.baz`, `foo 1.x` is impossible.",
        "And because `subrosa.toml` requires `foo ^1.0.0` at `deps.foo`, the requirements have no solution.",
        "fix: allow it with `{ package = \"baz\", buckets = [\"1\", \"3\"], reason = \"…\" }` in `[policy.allow] \
         duplicates`",
        "fix: require `baz 3.0.0` at `deps.baz` in `subrosa.toml`",
    ];
    assert_eq!(
        case(
            "foo = \"^1.0.0\"\nbaz = \"^1.0.0\"\n",
            deny,
            &[
                "foo 1.0.0 | bar ^2.0.0",
                "bar 2.0.0 | baz ^3.0.0",
                "baz 1.0.0",
                "baz 3.0.0"
            ]
        ),
        linear
    );
    let branching = [
        "Because `a 1.x` depends on `b ^2.0.0` and `[policy] duplicates = \"deny\"` forbids `b 2.x` and `b 1.x` together, \
         `a 1.x` and `b 1.x` cannot both hold.",
        "And because `foo 1.0.0` depends on `a ^1.0.0`, `b 1.x` and `foo 1.0.0` cannot both hold.",
        "And because `foo 1.0.0` depends on `b ^1.0.0`, `foo 1.0.0` is impossible. (1)",
        "",
        "Because `x 1.x` depends on `y ^2.0.0` and `[policy] duplicates = \"deny\"` forbids `y 2.x` and `y 1.x` together, \
         `x 1.x` and `y 1.x` cannot both hold.",
        "And because `foo 1.1.0` depends on `x ^1.0.0`, `y 1.x` and `foo 1.1.0` cannot both hold.",
        "And because `foo 1.1.0` depends on `y ^1.0.0`, `foo 1.1.0` is impossible.",
        "And because `foo 1.0.0` is impossible (1), `foo 1.x` is impossible.",
        "And because `subrosa.toml` requires `foo ^1.0.0` at `deps.foo`, the requirements have no solution.",
        "fix: allow it with `{ package = \"b\", buckets = [\"1\", \"2\"], reason = \"…\" }` in `[policy.allow] \
         duplicates`",
        "fix: allow it with `{ package = \"y\", buckets = [\"1\", \"2\"], reason = \"…\" }` in `[policy.allow] \
         duplicates`",
    ];
    let lines = [
        "foo 1.0.0 | a ^1.0.0, b ^1.0.0",
        "foo 1.1.0 | x ^1.0.0, y ^1.0.0",
        "a 1.0.0 | b ^2.0.0",
        "b 1.0.0",
        "b 2.0.0",
        "x 1.0.0 | y ^2.0.0",
        "y 1.0.0",
        "y 2.0.0",
    ];
    assert_eq!(case("foo = \"^1.0.0\"\n", deny, &lines), branching);
    // `x` takes `w 1` or `w 2` through its choice, and `deny` forbids each beside `w 3`.
    let choice = case(
        "w = \"^3.0.0\"\nx = \"^1.0.0\"\n",
        deny,
        &["x 1.0.0 | w <3.0.0", "w 1.0.0", "w 2.0.0", "w 3.0.0"],
    );
    let held = [
        "Because `[policy] duplicates = \"deny\"` forbids `w 1.x` and `w 3.x` together and `x 1.x` depends on \
         `w <3.0.0`, `w 3.x`, `x 1.x`, and `w <3.0.0` of `x` in w 1.x cannot all hold.",
        "And because `x 1.x` depends on `w <3.0.0`, `w 3.x` and `x 1.x` together require `w <3.0.0` of `x` in w 2.x.",
        "And because `x 1.x` depends on `w <3.0.0`, `w 3.x` and `x 1.x` together require `w 2.x`.",
        "And because `[policy] duplicates = \"deny\"` forbids `w 2.x` and `w 3.x` together, `w 3.x` and `x 1.x` cannot \
         both hold.",
        "And because `subrosa.toml` requires `w ^3.0.0` at `deps.w`, `x 1.x` is impossible.",
        "And because `subrosa.toml` requires `x ^1.0.0` at `deps.x`, the requirements have no solution.",
        "fix: allow it with `{ package = \"w\", buckets = [\"1\", \"3\"], reason = \"…\" }` in `[policy.allow] \
         duplicates`",
        "fix: allow it with `{ package = \"w\", buckets = [\"2\", \"3\"], reason = \"…\" }` in `[policy.allow] \
         duplicates`",
        "fix: require `w 2.0.0` at `deps.w` in `subrosa.toml`",
    ];
    assert_eq!(choice, held);
    // A term names its registry and each run of its versions, and a gap splits two runs. An edge that no version
    // matches says why.
    let runs = case(
        "foo = { registry = \"corp\", version = \"^1.0.0\" }\n",
        "",
        &[
            "foo@corp 1.0.0 | bar ^2.0.0",
            "foo@corp 1.1.0 | bar ^2.0.0",
            "foo@corp 1.2.0 | bar ^3.0.0",
            "foo@corp 1.3.0 | bar ^2.0.0",
        ],
    );
    let edges = [
        "Because `foo (registry corp) 1.2.0` depends on `bar ^3.0.0`, and no version of `bar` matches `^3.0.0` (the \
         index has no version of it) and `foo (registry corp) 1.0.0–1.1.0 (2 versions), 1.3.0` depends on \
         `bar ^2.0.0`, and no version of `bar` matches `^2.0.0` (the index has no version of it), \
         `foo (registry corp) 1.x` is impossible.",
        "And because `subrosa.toml` requires `foo ^1.0.0` at `deps.foo`, the requirements have no solution.",
    ];
    assert_eq!(runs, edges);
    // `default` enables an optional dependency that the version does not have.
    let default = case("foo = \"^1.0.0\"\n", "", &["foo 1.0.0 {default=dep:bar}"]);
    let entry = [
        "Because `subrosa.toml` requires `foo ^1.0.0` with its default features at `deps.foo` and `foo 1.x` with its \
         default features enables feature `default`, the project requires `foo 1.x` with feature `default`.",
        "And because `foo 1.x` with feature `default` enables `dep:bar`, the project requires `foo 1.x` with optional \
         dependency `bar`.",
        "And because `foo 1.x` has no optional dependency `bar`, the requirements have no solution.",
    ];
    assert_eq!(default, entry);
    // With no near name, a missing feature names each declared one, 12 at most, then a count.
    for (features, declared) in [
        ("std=; alloc=", "`alloc`, `std`"),
        (
            "a=; b=; c=; d=; e=; f=; g=; h=; i=; j=; k=; l=; m=",
            "`a`, `b`, `c`, `d`, `e`, `f`, `g`, `h`, `i`, `j`, `k`, `l`, and 1 more",
        ),
    ] {
        let line = format!("foo 1.0.0 {{{features}}}");
        let expected = [
            format!(
                "Because `subrosa.toml` requires `foo ^1` with feature `serde` at `deps.foo` and `foo 1.x` has no feature \
                 `serde` (it declares {declared}), the requirements have no solution."
            ),
            "fix: remove feature `serde` from `deps.foo` in `subrosa.toml`".to_owned(),
        ];
        assert_eq!(
            case(
                "foo = { version = \"1\", features = [\"serde\"] }\n",
                "",
                &[line.as_str()]
            ),
            expected
        );
    }
    let feature = case(
        "tokio = { version = \"1\", features = [\"rt-multi-threaded\"] }\n",
        "",
        &["tokio 1.0.0 {rt-multi-thread=; net=}", "tokio 1.1.0 {rt-multi-thread=}"],
    );
    let missing = [
        "Because `subrosa.toml` requires `tokio ^1` with feature `rt-multi-threaded` at `deps.tokio` and `tokio 1.x` has no \
         feature `rt-multi-threaded` (the nearest is `rt-multi-thread`), the requirements have no solution.",
        "fix: remove feature `rt-multi-threaded` from `deps.tokio` in `subrosa.toml`",
    ];
    assert_eq!(feature, missing);
    let pinned = case(
        "rustls = \"=0.23.46\"\n",
        "",
        &[
            "rustls 0.23.44",
            "rustls 0.23.45",
            "rustls 0.24.0-dev.1",
            "rustls 0.24.0",
        ],
    );
    let none = [
        "Because no version of `rustls` matches `=0.23.46` (the newest near it is `0.23.45`), the requirements have no \
         solution.",
        "fix: require `rustls =0.23.45` at `deps.rustls` in `subrosa.toml`",
    ];
    assert_eq!(pinned, none);
    let removed = case(
        "foo = \"^1.5\"\n",
        "",
        &[
            "foo 1.4.0",
            "foo 1.5.0 yanked",
            "foo 1.6.0 unsupported",
            "foo 1.7.0 yanked",
            "foo 1.8.0 unsupported",
            "foo 2.0.0",
        ],
    );
    let reasons = [
        "Because no version of `foo` matches `^1.5` (`1.8.0` holds what subrosa cannot read (an artifact dependency); `1.7.0` \
         is yanked; `1.6.0` holds what subrosa cannot read (an artifact dependency); and 1 more), the requirements have no \
         solution.",
        "fix: require `foo 1.4.0` at `deps.foo` in `subrosa.toml`",
        "unread: `foo 1.8.0`: an artifact dependency",
        "unread: `foo 1.6.0`: an artifact dependency",
    ];
    assert_eq!(removed, reasons);
    // The `msrv` solution of `root`, bound at 1.60: two groups of versions need a newer rustc, and 1.65 is the lowest
    // bound that solves.
    let (mut request, names) = ask("foo = \"^1.2\"\n", "");
    request.policy.msrv = Some((Version::new(1, 60, 0), 0));
    let rust = |version: &str, rust: &str| format!("foo {version} rust={rust}");
    let lines: Vec<String> = [
        ("1.1.0", "1.50"),
        ("1.2.0", "1.65"),
        ("1.2.1", "1.65"),
        ("1.3.0", "1.80"),
        ("1.3.1", "1.80"),
    ]
    .map(|(version, needs)| rust(version, needs))
    .into();
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let bounded = [
        "Because no version of `foo` matches `^1.2` (`1.3.0`–`1.3.1` (2 versions), each needs rustc 1.80.0, above \
         `rust-version` 1.60.0; `1.2.0`–`1.2.1` (2 versions), each needs rustc 1.65.0, above `rust-version` 1.60.0), the \
         requirements have no solution.",
        "fix: require `foo 1.1.0` at `deps.foo` in `subrosa.toml`",
        "fix: raise `rust-version` of `root` to 1.65.0",
    ];
    assert_eq!(explained(&request, &names, &lines), bounded);
    // The build toolchain removes the same versions: the fix names the lowest release that they need.
    let (mut request, names) = ask("foo = \"^1.2\"\n", "");
    request.policy.toolchain = Some(Version::new(1, 60, 0));
    let toolchain = [
        "Because no version of `foo` matches `^1.2` (`1.3.0`–`1.3.1` (2 versions), each needs rustc 1.80.0, above the \
         build toolchain 1.60.0; `1.2.0`–`1.2.1` (2 versions), each needs rustc 1.65.0, above the build toolchain \
         1.60.0), the requirements have no solution.",
        "fix: require `foo 1.1.0` at `deps.foo` in `subrosa.toml`",
        "fix: run `sr update` to take the newest build toolchain, or set `[toolchain] channel` to 1.65.0 or newer",
    ];
    assert_eq!(explained(&request, &names, &lines), toolchain);
    // Newer versions can require older Rust releases, while age policy withholds other versions. Fixes exempt package
    // age and name the lowest required release, not the last-read version's requirement.
    let (mut request, names) = ask("foo = \"^1\"\n", "");
    (request.policy.toolchain, request.policy.min_publish_age) = (Some(Version::new(1, 60, 0)), 7 * 86_400);
    let lines = [
        "foo 1.1.0 published=1792108800",
        "foo 1.2.0 rust=1.80",
        "foo 1.3.0 rust=1.65",
    ];
    let lowest = [
        "Because no version of `foo` matches `^1` (`1.3.0` needs rustc 1.65.0, above the build toolchain 1.60.0; \
         `1.2.0` needs rustc 1.80.0, above the build toolchain 1.60.0; `1.1.0` was published 1 day ago, and the \
         minimum age is 1 week), the requirements have no solution.",
        "fix: exempt `foo` from the minimum age with `{ package = \"foo\", reason = \"…\" }` in `[policy.allow] \
         publish-age`",
        "fix: run `sr update` to take the newest build toolchain, or set `[toolchain] channel` to 1.65.0 or newer",
    ];
    assert_eq!(explained(&request, &names, &lines), lowest);
}

/// Contract: a `Cargo.lock` translates into the records of crates.io and of git, with
/// no inputs. A git record keeps its reference: a tag, a branch, and a `rev` that names a ref. A short `rev` takes the
/// full revision of its record, and a git source with no reference takes `branch = "HEAD"`. A path package and a
/// package of another registry give no record. Catches a tag or a `rev` read as a branch, the `rev` of a ref replaced
/// by its revision, and records of other sources taken as crates.io. Oracle: the source forms of Cargo 3960fa69b
/// (`SourceId::as_url`) and the identity grammar of the lock, by hand.
#[test]
fn a_cargo_lock_translates_into_the_records_of_crates_io_and_git() {
    let full = "58cf8f9c35b355199727627d07ae34a4e2846d67";
    let hex = |digit: char| digit.to_string().repeat(40);
    let package = |name: &str, source: &str| format!("[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\n{source}\n");
    let lock = [
        "version = 4\n\n".to_owned(),
        package("app", ""),
        package("corp-util", "source = \"sparse+https://corp.example/index/\"\n"),
        package(
            "dev",
            &format!("source = \"git+https://example.com/dev?branch=dev#{}\"\n", hex('d')),
        ),
        package(
            "fork",
            &format!("source = \"git+https://example.com/fork?tag=v1#{}\"\n", hex('f')),
        ),
        package(
            "head",
            &format!("source = \"git+https://example.com/head#{}\"\n", hex('e')),
        ),
        package(
            "log",
            &format!(
                "source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{}\"\n",
                "c".repeat(64)
            ),
        ),
        package(
            "pull",
            &format!(
                "source = \"git+https://example.com/pull?rev=refs/pull/7/head#{}\"\n",
                hex('b')
            ),
        ),
        package(
            "short",
            &format!("source = \"git+https://example.com/short?rev=58cf8f9#{full}\"\n"),
        ),
    ]
    .concat();
    let translated = super::translate(lock.as_bytes(), [("app", &Version::new(1, 0, 0))], [], &[]).unwrap();
    let records: Vec<(&str, Option<&str>)> = (translated.packages.iter())
        .map(|package| (package.identity.as_str(), package.revision.as_deref()))
        .collect();
    let (d, f, e, b) = (hex('d'), hex('f'), hex('e'), hex('b'));
    let revision = |hex: &str| format!("sha1:{hex}");
    assert_eq!(
        records,
        [
            ("dev 1 (git https://example.com/dev branch dev)", Some(&*revision(&d))),
            ("fork 1 (git https://example.com/fork tag v1)", Some(&*revision(&f))),
            (
                "head 1 (git https://example.com/head branch HEAD)",
                Some(&*revision(&e))
            ),
            ("log 1", None),
            (
                "pull 1 (git https://example.com/pull rev refs/pull/7/head)",
                Some(&*revision(&b))
            ),
            (
                &*format!("short 1 (git https://example.com/short rev {full})"),
                Some(&*revision(full))
            ),
        ]
    );
}
