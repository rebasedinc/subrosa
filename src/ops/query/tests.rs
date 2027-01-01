//! Queries through the library entry: edits recompute exactly the
//! facts they should, and unusable state files recover to correct answers.
//! Expected sets are derived by hand from the query graph in
//! `project/mod.rs` and `project/discover.rs`, never from a run.

use std::{fs, io};

#[cfg(unix)]
use std::path::PathBuf;

use super::*;
use crate::engine::inputs::Variables;
use crate::toolchain::Origin;
#[cfg(unix)]
use crate::toolchain::{Arg, Basis, Mode, Sink};

fn declared(request: &Request<'_>) -> Answer<Declared> {
    rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::declared(runtime, request, None).await)
}

/// A scratch workspace and the state directory its runs use.
struct Scratch {
    root: crate::scratch::Scratch,
    env: Variables,
    set: Vec<(String, String)>,
    counts: std::sync::Arc<crate::engine::Counts>,
}

impl Scratch {
    fn new(files: &[(&str, &str)]) -> Self {
        let root = crate::scratch::Scratch::new("query").unwrap();
        // No dist: a test names each toolchain that it needs.
        let scratch = Self {
            set: vec![
                ("store".to_owned(), root.join("store").display().to_string()),
                ("dist".to_owned(), String::new()),
            ],
            env: Variables::default(),
            root,
            counts: std::sync::Arc::default(),
        };
        for (path, text) in files {
            scratch.write(path, text);
        }
        scratch
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn request(&self) -> Request<'_> {
        Request {
            start: &self.root,
            env: &self.env,
            set: &self.set,
            explain: true,
            counts: &self.counts,
            locked: false,
            held: None,
            worker: Default::default(),
            verify_reuse: false,
        }
    }

    /// The derived facts a declared query recomputes, as `Kind(key)` with
    /// the root written `R`, sorted.
    fn recomputed(&self) -> Vec<String> {
        let answer = declared(&self.request());
        answer.result.unwrap();
        self.normalize(answer.run.recomputed)
    }

    fn normalize(&self, descriptions: Vec<String>) -> Vec<String> {
        let root = format!("{:?}", self.root).replace("\\\\", "/");
        let root = root.trim_matches('"');
        let mut found: Vec<String> = descriptions
            .into_iter()
            .map(|description| {
                description
                    .replace("\\\\", "/")
                    .replace(
                        &format!("Root {{ dir: \"{root}\", workspace: true, trial: None, deps: false }}"),
                        "R",
                    )
                    .replace(root, "R")
                    .replace('"', "")
            })
            .collect();
        found.sort();
        found
    }

    fn package_names(&self) -> Vec<String> {
        let declared = declared(&self.request()).result.unwrap();
        let packages: Vec<_> = (declared.project.packages.iter())
            .map(|package| package.decode().unwrap())
            .collect();
        let names = declared.project.names.read();
        packages
            .iter()
            .map(|package| names.text(package.name).to_owned())
            .collect()
    }
}

/// Waits past the tick in which the last write came. A run takes its start from the clock of file changes, up to one
/// tick behind, so a read of a write in that tick is late, and the run checks its inputs again.
fn tick() {
    std::thread::sleep(std::time::Duration::from_millis(32));
}

fn sorted(expected: &[&str]) -> Vec<String> {
    let mut expected: Vec<String> = expected.iter().map(|&text| text.to_owned()).collect();
    expected.sort();
    expected
}

const ROOT: &str = "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.deps]\nserde = \"1\"\nrand = \"0.9\"\n";
const A: &str = "[package]\nname = \"a\"\n\n[deps]\nb = [\"fast\"]\nserde = true\n";
const B: &str = "[package]\nname = \"b\"\n\n[deps]\nrand = true\n\n[features]\nfast = []\n";
const C: &str = "[package]\nname = \"c\"\n";

/// Contract: policy requests select literal feature sets without loading a compiler or resolving.
/// Catches implicit defaults, feature combinations, list merging, and missing publishable-only isolation.
/// Oracle: each policy's requests below, derived from the feature context rules without the planner.
#[test]
fn feature_policies_name_exact_requests_without_compiler_work() {
    let scratch = Scratch::new(&[("src/lib.rs", "")]);
    type Expected = (&'static str, &'static [&'static str], bool, bool);
    let cases: &[(&str, &[Expected])] = &[
        ("none", &[("none", &[], false, false)]),
        ("default", &[("default", &[], false, true)]),
        ("all", &[("all", &[], true, false)]),
        (
            "each",
            &[
                ("none", &[], false, false),
                ("default", &[], false, true),
                ("feature:fast", &["fast"], false, false),
                ("feature:small", &["small"], false, false),
            ],
        ),
        (
            "[\"small\", \"fast\"]",
            &[
                ("feature:small", &["small"], false, false),
                ("feature:fast", &["fast"], false, false),
            ],
        ),
        ("[]", &[]),
    ];
    for publish in [false, true] {
        for &(policy, expected) in cases {
            let policy = if policy.starts_with('[') {
                policy.to_owned()
            } else {
                format!("\"{policy}\"")
            };
            let publication = if publish {
                "version = \"0.1.0\"\npublish = [\"crates-io\"]\nlicense = \"MIT\"\ndescription = \"Policy fixture\"\n"
            } else {
                ""
            };
            scratch.write(
                "subrosa.toml",
                &format!(
                    "[package]\nname = \"a\"\n{publication}\n[features]\nfast = []\nsmall = []\ndefault = [\"fast\"]\n\n[policy]\nfeatures = {policy}\n"
                ),
            );
            let loaded = declared(&scratch.request());
            let loaded = loaded.result.unwrap();
            let contexts = crate::plan::contexts(&loaded.project, Some("thumbv7em-none-eabi")).unwrap();
            let actual: Vec<_> = contexts
                .iter()
                .map(|context| {
                    let request = &context.request;
                    assert_eq!(request.packages, ["a"]);
                    assert_eq!(request.target.as_deref(), Some("thumbv7em-none-eabi"));
                    // A required context takes each root crate kind.
                    use crate::project::CrateKind;
                    let kinds = [
                        CrateKind::Lib,
                        CrateKind::Bin,
                        CrateKind::Test,
                        CrateKind::Bench,
                        CrateKind::Example,
                        CrateKind::Cdylib,
                        CrateKind::Staticlib,
                    ];
                    assert_eq!(request.kinds, kinds);
                    (
                        context.name.as_str(),
                        context.features().iter().map(String::as_str).collect::<Vec<_>>(),
                        request.all_features,
                        request.default_features,
                        request.isolated,
                    )
                })
                .collect();
            let expected: Vec<_> = if publish { vec![true, false] } else { vec![false] }
                .into_iter()
                .flat_map(|isolated| {
                    expected
                        .iter()
                        .map(move |&(name, features, all, defaults)| (name, features.to_vec(), all, defaults, isolated))
                })
                .collect();
            assert_eq!(actual, expected, "{publish}: {policy}");
        }
    }
}

/// Contract: each kind of edit computes again exactly the
/// facts that read what changed, and early cutoff stops the rest:
/// - A member edit touches that member, and (cut off) what it offers its
///   dependents.
/// - A workspace default touches every member.
/// - A shared requirement touches only the members that name it.
/// - Adding, removing, or renaming a member touches the name index and its
///   lookups.
/// - A source edit touches nothing.
///
/// Catches a fact that depends on more than it reads, such as the whole
/// manifest of a member instead of its name or offers. Also catches a missing
/// projection and a cutoff that does not stop. Oracle: the query graph, traced
/// by hand for this workspace. `a` names `b` with a feature, and `serde`. `b`
/// names `rand`, then `serde` too. `c` names nothing.
#[test]
fn edits_recompute_exactly_the_affected_facts() {
    let scratch = Scratch::new(&[
        ("subrosa.toml", ROOT),
        ("crates/a/subrosa.toml", A),
        ("crates/a/src/lib.rs", ""),
        ("crates/b/subrosa.toml", B),
        ("crates/b/src/lib.rs", ""),
        ("crates/c/subrosa.toml", C),
        ("crates/c/src/lib.rs", ""),
    ]);
    scratch.recomputed();
    assert_eq!(
        scratch.recomputed(),
        Vec::<String>::new(),
        "a warm run recomputes nothing"
    );

    // `a` depends on `b`, but reads only what `b` offers (features, cfgs).
    scratch.write(
        "crates/b/subrosa.toml",
        &B.replace("rand = true", "rand = true\nserde = true"),
    );
    assert_eq!(
        scratch.recomputed(),
        sorted(&[
            "Manifest((R, crates/b, Member))",
            "PackageName((R, crates/b))",
            "Offers((R, crates/b))",
            "Resolve((R, crates/b))",
            "Load(R)",
            "Identity(R)",
        ]),
        "one member's manifest"
    );

    scratch.write(
        "subrosa.toml",
        &ROOT.replace("[workspace.deps]", "edition = \"2021\"\n\n[workspace.deps]"),
    );
    let root_read = [
        "Shape(R)",
        "Discover(R)",
        "Manifest((R, , Workspace))",
        "Members(R)",
        "PackageName((R, ))",
        "Defaults(R)",
        "DomainOf((R, crates/a))",
        "DomainOf((R, crates/b))",
        "DomainOf((R, crates/c))",
        "Shared((R, 0, b))",
        "Shared((R, 0, serde))",
        "Shared((R, 0, rand))",
        "Load(R)",
        "Identity(R)",
    ];
    let every_member = [
        "Resolve((R, crates/a))",
        "Resolve((R, crates/b))",
        "Resolve((R, crates/c))",
    ];
    assert_eq!(
        scratch.recomputed(),
        sorted(&[&root_read[..], &every_member].concat()),
        "a workspace default"
    );

    scratch.write("subrosa.toml", &ROOT.replace("serde = \"1\"", "serde = \"1.0.200\""));
    assert_eq!(
        scratch.recomputed(),
        sorted(&[&root_read[..], &every_member].concat()),
        "removing the default recomputes every member again"
    );
    scratch.write("subrosa.toml", &ROOT.replace("serde = \"1\"", "serde = \"1.0.201\""));
    assert_eq!(
        scratch.recomputed(),
        sorted(&[&root_read[..], &every_member[..2]].concat()),
        "a shared requirement recomputes only the members that name it"
    );

    scratch.write("crates/d/subrosa.toml", "[package]\nname = \"d\"\n");
    scratch.write("crates/d/src/lib.rs", "");
    let lookups = [
        "MemberIndex(R)",
        "MemberDir((R, b))",
        "MemberDir((R, serde))",
        "MemberDir((R, rand))",
    ];
    assert_eq!(
        scratch.recomputed(),
        sorted(
            &[
                &lookups[..],
                &[
                    "Members(R)",
                    "Manifest((R, crates/d, Member))",
                    "PackageName((R, crates/d))",
                    "DomainOf((R, crates/d))",
                    "Layout((R/crates/d, d, (None, false)))",
                    "Resolve((R, crates/d))",
                    "Load(R)",
                    "Identity(R)",
                ],
            ]
            .concat()
        ),
        "adding a member"
    );
    assert_eq!(scratch.package_names(), ["a", "b", "c", "d"]);

    fs::remove_dir_all(scratch.root.join("crates/c")).unwrap();
    assert_eq!(
        scratch.recomputed(),
        sorted(&[&lookups[..], &["Members(R)", "Load(R)", "Identity(R)"]].concat()),
        "removing a member"
    );

    scratch.write("crates/d/subrosa.toml", "[package]\nname = \"e\"\n");
    assert_eq!(
        scratch.recomputed(),
        sorted(
            &[
                &lookups[..],
                &[
                    "Manifest((R, crates/d, Member))",
                    "PackageName((R, crates/d))",
                    "Layout((R/crates/d, e, (None, false)))",
                    "Resolve((R, crates/d))",
                    "Load(R)",
                    "Identity(R)",
                ],
            ]
            .concat()
        ),
        "renaming a member"
    );
    assert_eq!(scratch.package_names(), ["a", "b", "e"]);

    scratch.write("crates/a/src/lib.rs", "pub fn edited() {}\n");
    assert_eq!(scratch.recomputed(), Vec::<String>::new(), "a source edit");
}

/// Contract: a config file is an engine input: editing
/// it recomputes the configuration and no project fact. Catches config
/// read outside the engine and project facts that depend on it. Oracle:
/// the query graph (only `Config` reads the config file).
/// A pre-read that exceeds input capacity reports SR0012 before parsing. Catches ignored admission failures. A warm
/// run takes each setting and its origin from the state file and recomputes nothing. Catches settings whose state
/// encoding does not decode.
#[test]
fn a_config_edit_recomputes_only_the_configuration() {
    let mut scratch = Scratch::new(&[("subrosa.toml", C), ("src/lib.rs", "")]);
    let home = scratch.root.join("home").display().to_string();
    for var in ["HOME", "XDG_CONFIG_HOME", "APPDATA", "LOCALAPPDATA", "XDG_CACHE_HOME"] {
        scratch.env.vars.insert(var.to_owned(), home.clone());
    }
    let file = config::file(&scratch.env.vars).unwrap();
    let store = scratch.root.join("store").display().to_string();
    scratch.set.clear();
    scratch.write(
        file.strip_prefix(&scratch.root).unwrap().to_str().unwrap(),
        &format!("store = {store:?}\n"),
    );
    let config = |scratch: &Scratch| {
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::config(runtime, &scratch.request()).await);
        let settings = answer.result.unwrap();
        (settings, scratch.normalize(answer.run.recomputed))
    };
    let (cold, _) = config(&scratch);
    assert_eq!(config(&scratch), (cold, Vec::new()), "a warm run");
    scratch.recomputed();
    std::fs::write(&file, format!("# edited\nstore = {store:?}\n")).unwrap();
    assert_eq!(scratch.recomputed(), Vec::<String>::new(), "project facts");
    let (settings, recomputed) = config(&scratch);
    assert_eq!(recomputed.len(), 1, "{recomputed:?}");
    assert!(recomputed[0].starts_with("Config("), "{recomputed:?}");
    assert_eq!(settings[0].value, store);
    assert_eq!(settings[0].origin, config::Origin::File(file.clone()));
    fs::File::create(&file).unwrap().set_len(512 * 1024 * 1024 + 1).unwrap();
    assert_eq!(
        declared(&scratch.request()).result.unwrap_err(),
        [Diagnostic::error(
            "SR0012",
            format!(
                "cannot read `{}`: file buffer limit exceeded (536870912 bytes)",
                file.display()
            ),
        )]
    );
    fs::write(&file, format!("store = {store:?}\n")).unwrap();
    assert_eq!(config(&scratch).0, settings);
}

/// Contract: the reader discards corrupt, truncated,
/// incompatible, foreign, or oversized state files with reasons. It also discards earlier-boot files while an
/// earlier-boot store operation has an unfinished flush. The run answers exactly as a run without a state file. The
/// next run loads the new file. Catches trust in damaged files or records naming crash-lost outputs. Also catches
/// query failure instead of recovery and failure to replace invalid files. Oracle: the identity from a run with no
/// state file.
#[test]
fn unusable_state_files_recover_to_correct_answers() {
    let scratch = Scratch::new(&[
        ("subrosa.toml", ROOT),
        ("crates/a/subrosa.toml", A),
        ("crates/a/src/lib.rs", ""),
        ("crates/b/subrosa.toml", B),
        ("crates/b/src/lib.rs", ""),
    ]);
    let clean = declared(&scratch.request()).result.unwrap().identity;
    let workspace = fs::read_dir(scratch.root.join("store/state")).unwrap().next().unwrap();
    let path = (fs::read_dir(workspace.unwrap().path()).unwrap())
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_none() && path.file_name().unwrap().to_str().unwrap().starts_with("state-"))
        .unwrap();
    let good = fs::read(&path).unwrap();
    let mut flipped = good.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 1;
    let mut version = good.clone();
    version[8] = u8::try_from(state::VERSION + 1).unwrap();
    let other = format!("format version {}, not {}", state::VERSION + 1, state::VERSION);
    let damaged: [(&[u8], &str); 4] = [
        (&flipped, "truncated or corrupt"),
        (&good[..good.len() / 2], "truncated or corrupt"),
        (&version, &other),
        (b"not a state file", "not a subrosa state file"),
    ];
    for (bytes, reason) in damaged {
        fs::write(&path, bytes).unwrap();
        let answer = declared(&scratch.request());
        assert_eq!(answer.run.state, State::Discarded(path.clone(), reason.to_owned()));
        assert_eq!(answer.result.unwrap().identity, clean, "{reason}");
        let next = declared(&scratch.request());
        assert_eq!(next.run.state, State::Loaded(path.clone()), "{reason}");
        assert_eq!(next.result.unwrap().identity, clean);
    }
    // The boot is in the header, outside the checksum. A host with no boot ID flushes before it saves.
    if let Some(boot) = crate::sys::fs::boot() {
        let earlier = format!(
            "{}{}",
            if boot.starts_with('0') { '1' } else { '0' },
            boot.get(1..).unwrap()
        );
        let mut before = good.clone();
        let at = before
            .windows(boot.len())
            .position(|window| window == boot.as_bytes())
            .unwrap();
        before[at..at + boot.len()].copy_from_slice(earlier.as_bytes());
        fs::write(&path, &before).unwrap();
        assert_eq!(declared(&scratch.request()).run.state, State::Loaded(path.clone()));
        fs::create_dir_all(scratch.root.join("store/tmp").join(format!("{earlier}-1-2-3"))).unwrap();
        fs::write(&path, &before).unwrap();
        let answer = declared(&scratch.request());
        let reason = state::Discard::Boot.to_string();
        assert_eq!(answer.run.state, State::Discarded(path.clone(), reason));
        assert_eq!(answer.result.unwrap().identity, clean);
        assert_eq!(declared(&scratch.request()).run.state, State::Loaded(path.clone()));
    }
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(512 * 1024 * 1024 + 1)
        .unwrap();
    let answer = declared(&scratch.request());
    assert_eq!(
        answer.run.state,
        State::Discarded(path.clone(), "state buffer limit exceeded (536870912 bytes)".to_owned())
    );
    assert_eq!(answer.result.unwrap().identity, clean);
    let next = declared(&scratch.request());
    assert_eq!(next.run.state, State::Loaded(path));
    assert_eq!(next.result.unwrap().identity, clean);
}

/// Contract: reads and stamp checks on worker threads match each file. With
/// 257 members, both cross two full batches and a partial batch. A cold run finds each member under its
/// own name. After one manifest edit, a warm run reads that manifest alone
/// and trusts every other one by its stamp. Catches a read or a stamp
/// matched to the wrong file. Oracle: the names and the edit, written by
/// hand.
#[test]
fn reads_on_worker_threads_match_each_file() {
    let names: Vec<String> = (0..257).map(|index| format!("p{index:03}")).collect();
    let manifests: Vec<(String, String)> = names
        .iter()
        .map(|name| {
            (
                format!("crates/{name}/subrosa.toml"),
                format!("[package]\nname = \"{name}\"\n"),
            )
        })
        .collect();
    let mut files = vec![("subrosa.toml", "[workspace]\nmembers = [\"crates/*\"]\n")];
    files.extend(manifests.iter().map(|(path, text)| (path.as_str(), text.as_str())));
    let scratch = Scratch::new(&files);
    // An hour old, so no manifest's stamp is racy.
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    for (path, _) in &files {
        let file = fs::File::options().write(true).open(scratch.root.join(path)).unwrap();
        file.set_modified(old).unwrap();
    }
    assert_eq!(scratch.package_names(), names);

    scratch.write(
        "crates/p037/subrosa.toml",
        "[package]\nname = \"p037\"\nedition = \"2021\"\n",
    );
    // The check of a late read reads the edit again, so the run starts a tick after the edit.
    tick();
    let answer = declared(&scratch.request());
    assert_eq!(
        answer.result.unwrap().project.packages[37].decode().unwrap().edition,
        crate::project::Edition::E2021
    );
    let files_read: Vec<String> = scratch
        .normalize(answer.run.reread)
        .into_iter()
        .filter(|input| input.starts_with("FileDigest"))
        .collect();
    assert_eq!(files_read, ["FileDigest(R/crates/p037/subrosa.toml)"]);
}

/// The worker can open a large revision with space for exactly one copy. A second read discards
/// the state under pressure. The charge must outlive loading and end with the last reader.
#[test]
fn a_worker_uses_one_state_buffer() {
    let lint = format!(
        "#![allow(unused_crate_dependencies, reason = \"{}\")]",
        "x".repeat(65536)
    );
    let scratch = Scratch::new(&[("subrosa.toml", "[package]\nname = \"app\"\n"), ("src/lib.rs", &lint)]);
    let file = (scratch.root.join("src/lib.rs"), project::Edition::E2024);
    rt::Runtime::new().unwrap().run(async |runtime| {
        let mut first = Engine::new(runtime, Variables::default());
        first.get::<project::CratePrelude>(runtime, &file).await.unwrap();
        let build = crate::store::build();
        let state = first.save(runtime, &build, 0, project::QUERIES).await.unwrap();
        let size = state.len();
        let moved = Moved::new(state, first.started());
        drop(first);
        let budget = runtime.state_buffers();
        let _held = rt::tests::leave(budget, 0);
        let request = Request {
            worker: Worker::Continues(&moved),
            ..scratch.request()
        };
        let (mut session, _) = Session::start(runtime, &request).await.unwrap();
        let path = state_path(&scratch.root.join("store/state"), &scratch.root, &build);
        let prelude = session
            .engine
            .get::<project::CratePrelude>(runtime, &file)
            .await
            .unwrap();
        assert_eq!(budget.reserve(1).unwrap_err().kind(), io::ErrorKind::OutOfMemory);
        let (run, warnings, ended) = session.close(runtime, None, false).await;
        ended.unwrap();
        assert_eq!(run.state, State::Loaded(path));
        assert!(warnings.is_empty());
        assert_eq!(*prelude, (vec![lint], None));
        drop(budget.reserve(size).unwrap());
    });
}

/// When two clients read a crate root, only the winner encodes the workspace state.
/// Catch a second allocation and checksum after another command already saved the same revision.
#[test]
fn a_second_reader_keeps_the_answer_without_encoding_a_stale_state() {
    // A state larger than 64 KiB allocates its buffer and computes its checksum on the compute worker.
    let lint = format!(
        "#![allow(unused_crate_dependencies, reason = \"{}\")]",
        "x".repeat(65536)
    );
    let scratch = Scratch::new(&[("subrosa.toml", "[package]\nname = \"app\"\n"), ("src/lib.rs", &lint)]);
    let file = (scratch.root.join("src/lib.rs"), project::Edition::E2024);
    let trace = scratch.root.join("close.json");
    rt::Runtime::new().unwrap().run(async |runtime| {
        let held = Held::default();
        for hold in [Some(&held), None] {
            let request = Request {
                held: hold,
                ..scratch.request()
            };
            let answer = Session::found(runtime, &request, async |session, _| {
                let value = session.engine.get::<project::CratePrelude>(runtime, &file).await?;
                Ok((*value).clone())
            })
            .await;
            assert_eq!(answer.result.unwrap(), (vec![lint.clone()], None));
            assert_eq!(answer.run.state, State::Fresh);
            assert!(answer.warnings.is_empty());
        }
        let state = state_path(&scratch.root.join("store/state"), &scratch.root, &crate::store::build());
        let saved = fs::read(&state).unwrap();
        assert!(saved.len() > 65536);
        runtime.start_trace(&trace).unwrap();
        let (warnings, result) = held.close(runtime).await;
        result.unwrap();
        assert!(warnings.is_empty());
        assert!(runtime.end_trace().is_none());
        assert_eq!(fs::read(state).unwrap(), saved);
    });
    let spans = rt::tests::spans(&fs::read(trace).unwrap());
    assert!(
        !spans
            .iter()
            .any(|span| span.category == "job" && span.name == "compute")
    );
}

/// A conditional state commit rejects busy and stale writers without changing the file. A stale writer saw another save
/// at its start: no file, or a file that a later save replaced, also when the new file takes the same generation again.
/// The lock holder replaces an orphaned temporary file and removes a failed write. Catches a skipped lock, an
/// unconditional replacement, a check of the generation alone, and missing cleanup. Oracle: the conditional-save
/// contract and the literal bodies below, whose checksums differ.
#[test]
fn conditional_state_commits_preserve_the_winner_and_clean_failed_writes() {
    let scratch = Scratch::new(&[]);
    let path = scratch.root.join("cache.state");
    let bytes = |generation, body: &[u8]| {
        let header = state::Header {
            build: "test".to_owned(),
            boot: String::new(),
            generation,
            revision: 1,
        };
        let mut file = state::header(&header, Vec::new());
        let start = file.len();
        file.extend_from_slice(body);
        state::seal(&mut file, start);
        file
    };
    let (first, second, other) = (bytes(1, b"first"), bytes(2, b"second"), bytes(1, b"other"));
    let writer = |seen| StateWriter::take(path.clone(), seen);
    writer(None).unwrap().unwrap().replace(&first).unwrap();
    let seen = state::saved(&first);
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, b"orphan").unwrap();

    let held = crate::sys::fs::lock(&path).unwrap();
    let error = writer(seen).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(fs::read(&path).unwrap(), first);
    assert_eq!(fs::read(&temporary).unwrap(), b"orphan");
    drop(held);

    assert!(writer(None).unwrap().is_none());
    assert_eq!(fs::read(&path).unwrap(), first);
    // A sweep removes the file, and a new state takes generation 1 again.
    fs::remove_file(&path).unwrap();
    writer(None).unwrap().unwrap().replace(&other).unwrap();
    assert!(writer(seen).unwrap().is_none());
    assert_eq!(fs::read(&path).unwrap(), other);
    writer(state::saved(&other)).unwrap().unwrap().replace(&second).unwrap();
    assert_eq!(fs::read(&path).unwrap(), second);
    assert!(!temporary.exists());

    // A directory at the destination makes replacement fail on each supported host.
    let blocked = scratch.root.join("blocked.state");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("kept"), b"kept").unwrap();
    StateWriter::take(blocked.clone(), None)
        .unwrap()
        .unwrap()
        .replace(&first)
        .expect_err("cannot replace a directory with a file");
    assert_eq!(fs::read(blocked.join("kept")).unwrap(), b"kept");
    assert!(!blocked.with_extension("tmp").exists());
}

/// Contract: a trace is one JSON array of complete and metadata events. A query span records
/// each query that runs, and no query that only verifies. A small job runs on the query lane while the turn of the
/// root lasts (the `sys::rt` tests prove the turn). Large work runs on worker threads named `sr-worker`: the state
/// read of this workspace is larger than 64 KiB. Each job is named by its operation. The cold trace passes its 1 MiB
/// buffer, so flushes split it. Durations keep their nanosecond fractions. A loaded state stats the stamped inputs of
/// each query ahead of their verification, in batches. Catches malformed traces, whole-microsecond truncation, lost or
/// duplicate buffer flushes, and traced verification. Also catches large state reads on the root, jobs named by slot
/// instead of operation, and verification that stats each input itself. Oracle: the workspace has 1001 manifests and
/// 1001 directories to read, and the engine names each query that it runs. Each run has a state session and a report.
/// A loaded state adds a state read and stamps. Each input that a run reads again adds a read or a list. A batch of
/// stats has a job of at most 4096 paths for each of the four file workers. The search for
/// the root reads one stamped input, the root manifest, so its pass stats it alone. The other 2001 stamps take one
/// batch of four jobs.
#[test]
fn traces_record_each_query_that_runs_and_the_lane_of_each_job() {
    let manifests: Vec<(String, String)> = (0..1000)
        .map(|index| {
            let name = format!("p{index:03}");
            (
                format!("crates/{name}/subrosa.toml"),
                format!("[package]\nname = \"{name}\"\n"),
            )
        })
        .collect();
    let mut files = vec![("subrosa.toml", "[workspace]\nmembers = [\"crates/*\"]\n")];
    files.extend(manifests.iter().map(|(path, text)| (path.as_str(), text.as_str())));
    let scratch = Scratch::new(&files);
    tick();
    let traced = |name: &str| {
        let path = scratch.root.join(name);
        let answer = rt::Runtime::new().unwrap().run(async |runtime| {
            runtime.start_trace(&path).unwrap();
            let answer = super::declared(runtime, &scratch.request(), None).await;
            assert!(runtime.end_trace().is_none());
            answer
        });
        let trace = fs::read(&path).unwrap();
        (trace.len(), answer.run, crate::sys::rt::tests::spans(&trace))
    };
    for name in ["cold.json", "warm.json"] {
        let (size, run, spans) = traced(name);
        let reread = |kind: &str| run.reread.iter().any(|input| input.starts_with(kind));
        let mut operations = vec!["compute", "state"];
        if matches!(run.state, State::Loaded(_)) {
            operations.extend(["stat", "state read"]);
        }
        operations.extend(reread("FileDigest").then_some("read"));
        operations.extend(reread("DirEntries").then_some("list"));
        operations.sort_unstable();
        let queries: Vec<_> = spans.iter().filter(|span| span.category == "query").collect();
        assert_eq!(queries.len(), run.recomputed.len() + run.reread.len(), "{name}");
        assert!(queries.iter().any(|span| span.duration.fract() > 0.0), "{name}");
        let lanes: crate::model::hash::FastSet<u64> = queries.iter().map(|span| span.lane).collect();
        let jobs: Vec<_> = spans.iter().filter(|span| span.category == "job").collect();
        let names: std::collections::BTreeSet<&str> = jobs.iter().map(|job| job.name.as_str()).collect();
        assert_eq!(names.into_iter().collect::<Vec<_>>(), operations, "{name}");
        let stats = jobs.iter().filter(|job| job.name == "stat").count();
        assert_eq!(
            stats,
            if matches!(run.state, State::Loaded(_)) { 5 } else { 0 },
            "{name}"
        );
        let (inline, offloaded): (Vec<_>, Vec<_>) = jobs.into_iter().partition(|job| lanes.contains(&job.lane));
        assert!(inline.iter().all(|job| job.name != "state read"), "{name}");
        assert!(!offloaded.is_empty(), "{name}");
        for job in offloaded {
            let named = |event: &&crate::sys::rt::tests::Span| event.name == "thread_name" && event.lane == job.lane;
            assert_eq!(spans.iter().find(named).unwrap().args[0].1, "sr-worker", "{name}");
        }
        if name == "cold.json" {
            assert!(size > 1024 * 1024, "{size}");
            let count = |kind: &str| queries.iter().filter(|span| span.name == kind).count();
            assert_eq!((count("FileDigest"), count("DirEntries"), lanes.len()), (1001, 1001, 1));
        }
    }
}

fn toolchain(scratch: &Scratch) -> Answer<Toolchain> {
    rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::toolchain(runtime, &scratch.request()).await)
}

/// The commit of each fake toolchain.
#[cfg(unix)]
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// The `rustc -vV` output of a fake toolchain of `release`.
#[cfg(unix)]
fn verbose(release: &str) -> String {
    format!(
        "rustc {release} (0123456 2026-09-29)\nbinary: rustc\ncommit-hash: {COMMIT}\ncommit-date: 2026-09-29\n\
         host: x86_64-unknown-test\nrelease: {release}\nLLVM version: 23.1.1\n"
    )
}

#[cfg(unix)]
impl Scratch {
    /// Makes each file and directory of the scratch an hour old, so that no stamp of a warm run is racy. The walk follows
    /// no link, so it never ages a file of the store or of the toolchain through one.
    fn age(&self) {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let mut dirs = vec![self.root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_symlink() {
                    continue;
                }
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path.clone());
                }
                fs::File::open(&path).unwrap().set_modified(old).unwrap();
            }
            fs::File::open(&dir).unwrap().set_modified(old).unwrap();
        }
    }

    /// An executable shell script at `path`, an hour old so that its stamp is not racy.
    fn script(&self, path: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        self.write(path, &format!("#!/bin/sh\n{body}\n"));
        let path = self.root.join(path);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
            .unwrap();
        path
    }

    /// A fake toolchain in `dir`. Its rustc logs calls to `bin/rustc.runs` and reports `release` through `-vV`.
    /// `lib/rustlib` contains a distribution manifest, `components`, and the library of the host. `--print cfg --target <t>`
    /// prints the file `bin/rustc.<t>`.
    fn toolchain(&self, dir: &str, release: &str, components: &str) -> PathBuf {
        self.write(&format!("{dir}/lib/rustlib/multirust-channel-manifest.toml"), dir);
        let library = "lib/rustlib/x86_64-unknown-test/lib/libcore-fixture.rlib";
        self.write(&format!("{dir}/{library}"), "");
        self.write(&format!("{dir}/lib/rustlib/components"), components);
        let printed = verbose(release).replace('\n', "\\n");
        let facts = "while IFS= read -r line; do printf '%s\\n' \"$line\"; done < \"$0.$4\"; printf '___\\noff\\npacked\\nunpacked\\n'";
        self.script(&format!("{dir}/bin/clippy-driver"), "exit 1");
        self.script(
            &format!("{dir}/bin/rustc"),
            &format!("echo run >> \"$0.runs\"\nif [ \"$1\" = -vV ]; then printf '{printed}'; else {facts}; fi"),
        )
    }
}

/// How often the fake `rustc` ran.
#[cfg(unix)]
fn runs(rustc: &std::path::Path) -> usize {
    fs::read_to_string(rustc.with_extension("runs")).map_or(0, |log| log.lines().count())
}

/// Contract: a cold query probes the toolchain once, and a warm query probes nothing.
/// A replaced `rustc` has a new stamp, so the next query probes it once and reports its new release. The machine key
/// `toolchains.<channel>` names the toolchain. Catches a probe that runs on each query, and an identity that outlives
/// its binary. Oracle: the run log of the script.
#[cfg(unix)]
#[test]
fn a_warm_query_probes_nothing_and_a_replaced_rustc_probes_once() {
    let channel = "[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"1.90.0\"\n";
    let mut scratch = Scratch::new(&[("subrosa.toml", channel), ("src/lib.rs", "")]);
    let dir = "opt/1.90.0";
    let rustc = scratch.toolchain(dir, "1.90.0", "");
    let sysroot = scratch.root.join(dir).display().to_string();
    scratch.set.push(("toolchains.1.90.0".to_owned(), sysroot));
    let release = |scratch: &Scratch| (toolchain(scratch).result.unwrap().release.to_string(), runs(&rustc));
    assert_eq!(release(&scratch), ("1.90.0".to_owned(), 1), "cold");
    assert_eq!(release(&scratch), ("1.90.0".to_owned(), 1), "warm");
    scratch.toolchain(dir, "1.91.0", "");
    assert_eq!(release(&scratch), ("1.91.0".to_owned(), 2), "replaced");
}

/// Contract: missing build-toolchain records and machine keys
/// `toolchains.<name>` produce SR2001. The error names the channel and toolchain keys. Discovery uses neither rustup
/// nor `PATH`. A probe that exits with an error is SR2002, with the first line of its error output. A probe gets no
/// variable of the run, and keeps at most 64 KiB of output: more is SR2002. Catches discovery through rustup or
/// `PATH`, ignored exit status, run variables passed to probes, and missing or incorrect output limits. Oracle:
/// the toolchain rules and the toolchain install.
#[cfg(unix)]
#[test]
fn missing_toolchains_and_failed_probes_are_coded() {
    let channel = "[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"1.90.0\"\n";
    let mut scratch = Scratch::new(&[("subrosa.toml", channel), ("src/lib.rs", "")]);
    // A rustup that holds the channel as its default, with its `rustc` on `PATH`: subrosa reads neither.
    let installed = "rustup/toolchains/1.90.0-x86_64-unknown-test";
    scratch.write(
        "rustup/settings.toml",
        "default_toolchain = \"1.90.0-x86_64-unknown-test\"\n",
    );
    scratch.toolchain(installed, "1.90.0", "");
    let rustup = scratch.root.join("rustup").display().to_string();
    scratch.env.vars.insert("RUSTUP_HOME".to_owned(), rustup);
    let bin = scratch.root.join(installed).join("bin").display().to_string();
    scratch.env.vars.insert("PATH".to_owned(), bin);
    assert_eq!(
        toolchain(&scratch).result.unwrap_err(),
        [Diagnostic::error("SR2001", "no toolchain for `1.90.0`")
            .note("`subrosa.lock` records no build toolchain, and no machine key names a local toolchain")
            .help("set the machine key `dist`, or name a sysroot with the machine key `toolchains.1.90.0`")]
    );
    scratch.env.vars.clear();
    scratch
        .env
        .vars
        .insert("SystemRoot".to_owned(), r"C:\Windows".to_owned());
    let body = "echo \"error: no driver$SystemRoot\" >&2\necho more >&2\nexit 1";
    let broken = scratch.script("broken/bin/rustc", body);
    scratch.write("broken/lib/rustlib/components", "");
    let sysroot = scratch.root.join("broken").display().to_string();
    scratch.set.push(("toolchains.1.90.0".to_owned(), sysroot));
    let failed = |reason: &str| format!("cannot probe `{} -vV`: {reason}", broken.display());
    let error = |reason| vec![Diagnostic::error("SR2002", failed(reason))];
    assert_eq!(
        toolchain(&scratch).result.unwrap_err(),
        error("it exited with code 1: error: no driver")
    );
    let printed = verbose("1.90.0");
    let padded = |bytes: usize| {
        let pad = bytes - printed.len();
        let body = format!("printf '{}%{pad}s' ''", printed.replace('\n', "\\n"));
        scratch.script("broken/bin/rustc", &body);
        toolchain(&scratch).result.map(|found| found.release.to_string())
    };
    assert_eq!(padded(1024 * 1024), Ok("1.90.0".to_owned()));
    assert_eq!(padded(1024 * 1024 + 1), Err(error("it wrote more than 1048576 bytes")));
}

/// Contract: on Unix, a command makes a missing store root with mode
/// 0700, and changes the mode of no root that exists. It refuses a root of another user that is not user 0 with
/// SR5051, also a root that it cannot open, and changes nothing there. A root of user 0 passes, and user 0 passes with
/// each root. Catches a new root with the mode of each other new directory, and a changed mode of an existing root,
/// which closes a shared directory. Also catches a refusal of a link, of a root of user 0, or for user 0, and a command
/// that goes on in the root of another user. Oracle: the modes and the diagnostic of the design, by hand, with the
/// owner that the test reads from each directory before the call. The user of the test decides its paths. A user that
/// is not user 0 runs the pass of a root of user 0, with `/etc`, and the refusal: the local gate and each CI lane. The
/// refusal needs a directory of another user that is not user 0 on the host, as `/var/spool/uucp` on macOS and
/// `/var/cache/man` on Debian. Where the host has one of mode 0700, the refusal of a root that does not open runs
/// too. User 0 runs its own pass, with a directory that the test gives to user 1: a session as root.
#[cfg(unix)]
#[test]
fn a_unix_store_root_is_private_to_its_user() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut scratch = Scratch::new(&[("subrosa.toml", C), ("src/lib.rs", "")]);
    // The owner and the mode of a directory.
    let stat = |path: &std::path::Path| {
        let metadata = fs::metadata(path).unwrap();
        (metadata.uid(), metadata.mode() & 0o7777)
    };
    let store = |scratch: &mut Scratch, path: &std::path::Path| {
        scratch.set[0].1 = path.display().to_string();
        declared(&scratch.request()).result.map(|_| ())
    };
    // A missing root, below a missing directory.
    let new = scratch.root.join("new/store");
    assert_eq!(store(&mut scratch, &new), Ok(()));
    assert_eq!(stat(&new).1, 0o700);
    // A root of this user that each user can change, behind a link: it passes, and it keeps its mode.
    let (earlier, link) = (scratch.root.join("earlier"), scratch.root.join("link"));
    fs::create_dir(&earlier).unwrap();
    fs::set_permissions(&earlier, fs::Permissions::from_mode(0o777)).unwrap();
    std::os::unix::fs::symlink(&earlier, &link).unwrap();
    let user = stat(&earlier).0;
    assert_eq!(store(&mut scratch, &link), Ok(()));
    assert_eq!(stat(&earlier), (user, 0o777));
    if user == 0 {
        // User 0 passes with the root of another user.
        let other = scratch.root.join("other");
        fs::create_dir(&other).unwrap();
        std::os::unix::fs::chown(&other, Some(1), None).unwrap();
        let before = stat(&other);
        assert_eq!(before.0, 1);
        assert_eq!(store(&mut scratch, &other), Ok(()));
        assert_eq!(stat(&other), before);
        return;
    }
    // A root of user 0 in which this user can make nothing. With `/`, each run leaves a directory in `/tmp`.
    let top = std::path::Path::new("/etc");
    let before = stat(top);
    assert_eq!(before.0, 0);
    assert_eq!(store(&mut scratch, top), Ok(()));
    assert_eq!(stat(top), before);
    // Each directory of this host that belongs to another user that is not user 0.
    let places = [
        "/var/spool",
        "/var/spool/postfix",
        "/var/db",
        "/var/lib",
        "/var/lib/apt/lists",
        "/var/cache",
        "/var/log",
        "/run/systemd",
    ];
    let others: Vec<PathBuf> = (places.iter())
        .flat_map(|place| fs::read_dir(place).into_iter().flatten().flatten())
        .map(|entry| entry.path())
        .filter(|path| fs::metadata(path).is_ok_and(|other| other.is_dir() && other.uid() != 0 && other.uid() != user))
        .collect();
    // One that opens for this user, and one that does not.
    let opens = |path: &PathBuf| fs::read_dir(path).is_ok();
    let chosen: Vec<&PathBuf> = ([true, false].iter())
        .filter_map(|open| others.iter().find(|path| opens(path) == *open))
        .collect();
    assert!(
        !chosen.is_empty(),
        "no directory of another user that is not user 0: {places:?}"
    );
    for other in chosen {
        let before = stat(other);
        let refused = Diagnostic::error(
            "SR5051",
            format!("the store `{}` belongs to another user", other.display()),
        )
        .note(format!(
            "its owner has the user ID {}, and this command runs with the user ID {user}",
            before.0
        ))
        .help("set the `store` key to a directory of your own on a local filesystem");
        assert_eq!(store(&mut scratch, other), Err(vec![refused]), "{}", other.display());
        assert_eq!(stat(other), before);
    }
}

/// Contract: `toolchains.<name>` identifies a local sysroot. The
/// locked toolchain name takes precedence over the channel. It takes the place of the record with no check, and a
/// toolchain with no distribution manifest has a local identity. A new value of the key reaches the next run, and a
/// key that names a directory with no toolchain is SR2001. Catches keys selected only by channel and channel keys
/// taking precedence over record keys. Also catches stale warm values and directories without toolchains accepted as
/// toolchains. Oracle: the layout below, traced by hand.
#[cfg(unix)]
#[test]
fn a_machine_key_names_a_local_toolchain() {
    let channel = "[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"1.94\"\n";
    let lock = format!(
        "version = \"1.0\"\n\n[toolchain.build]\nchannel = \"1.94\"\nrelease = \"1.94.1\"\ndate = \"2026-03-26\"\n\
         commit = \"{COMMIT}\"\nmanifest = \"sha256:{}\"\n",
        "c".repeat(64)
    );
    let mut scratch = Scratch::new(&[("subrosa.toml", channel), ("src/lib.rs", ""), ("subrosa.lock", &lock)]);
    let other = scratch.toolchain("opt/other", "1.94.0", "");
    let build = scratch.toolchain("opt/build", "1.95.0-dev", "");
    fs::remove_file(
        scratch
            .root
            .join("opt/build/lib/rustlib/multirust-channel-manifest.toml"),
    )
    .unwrap();
    fs::create_dir_all(scratch.root.join("opt/none")).unwrap();
    let dir = |name: &str| scratch.root.join(name).display().to_string();
    let found = |scratch: &Scratch| {
        let found = toolchain(scratch).result.unwrap();
        (
            found.origin,
            found.rustc,
            found.release.to_string(),
            matches!(found.identity.basis, Basis::Local { manifest: None, .. }),
        )
    };
    scratch.set.push(("toolchains.1.94".to_owned(), dir("opt/other")));
    let channel_key = (Origin::Local("1.94".to_owned()), other, "1.94.0".to_owned(), false);
    assert_eq!(found(&scratch), channel_key);
    scratch.set.push(("toolchains.1.94.1".to_owned(), dir("opt/build")));
    let record_key = (Origin::Local("1.94.1".to_owned()), build, "1.95.0-dev".to_owned(), true);
    assert_eq!(found(&scratch), record_key);
    scratch.set.pop();
    assert_eq!(found(&scratch), channel_key);
    scratch.set.pop();
    scratch.set.push(("toolchains.1.94".to_owned(), dir("opt/none")));
    assert_eq!(
        toolchain(&scratch).result.unwrap_err(),
        [
            Diagnostic::error("SR2001", "the machine key `toolchains.1.94` names no toolchain")
                .note(format!("`{}` has no `lib/rustlib`", dir("opt/none")))
        ]
    );
}

/// Contract: each lane sets `toolchains.<pin>` to the test toolchain's rustup-installed sysroot. The
/// real compiler answers the probe. A probe gets no variable of the run, also on Windows. Catches a host file name
/// (`rustc.exe`), probe environment, or path form that only one host gets wrong. Oracle: rust-toolchain.toml, rustup
/// directory names, and the post-1.89 nightly capabilities of the toolchain rules. Includes each host rustc component's
/// lld wrappers.
#[test]
fn the_pinned_toolchain_resolves_on_each_host() {
    let pin = crate::pinned::channel();
    let channel = format!("[package]\nname = \"c\"\n\n[toolchain]\nchannel = \"{pin}\"\n");
    let mut scratch = Scratch::new(&[("subrosa.toml", &channel), ("src/lib.rs", "")]);
    scratch.set.extend(crate::pinned::keys(pin, crate::pinned::sysroot()));
    let pinned = toolchain(&scratch).result.unwrap();
    let dir = pinned.sysroot.file_name().unwrap().to_str().unwrap();
    assert_eq!(pinned.origin, Origin::Local(pin.to_owned()));
    assert_eq!(dir.strip_prefix(&format!("{pin}-")), Some(pinned.host.as_str()));
    let rustc = format!("rustc{}", std::env::consts::EXE_SUFFIX);
    assert_eq!(pinned.rustc, pinned.sysroot.join("bin").join(&rustc));
    assert_eq!(pinned.release.pre.as_str(), "nightly");
    let derived: Vec<&str> = (pinned.capabilities.each())
        .filter(|&(name, has)| has && name != "cranelift" && name != "rustc-dev")
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        derived,
        [
            "json-artifacts",
            "check-cfg",
            "unused-externs",
            "threads",
            "private-deps",
            "hint-mostly-unused",
            "debuginfo-compression",
            "target-modifiers",
            "lld",
            "lld-link",
            "unused-externs-silent",
            "test-runtool",
            "remap-cwd-prefix",
            "embed-metadata"
        ]
    );
}

/// Contract: `sr query --target` retains dependencies whose conditions can hold. Build
/// dependencies use the toolchain host. Others use the target. A custom cfg is unknown without a build context, so a
/// condition that it decides stays. Catches target-based filtering of build dependencies, custom cfgs treated as
/// false, and target names compared with the host. Oracle: the facts of the fake toolchain, evaluated by hand.
#[cfg(unix)]
#[test]
fn a_target_view_keeps_each_dependency_that_can_apply() {
    let manifest = "[package]\nname = \"app\"\n\n[cfg]\nfast = []\n\n[deps]\n\
                    nix = { version = \"1\", when = \"cfg(unix)\" }\n\
                    web = { version = \"1\", when = 'cfg(target_family = \"wasm\")' }\n\
                    quick = { version = \"1\", when = \"cfg(any(fast, unix))\" }\n\
                    exact = { version = \"1\", when = \"wasm32-unknown-unknown\" }\nplain = \"1\"\n\n[build-deps]\n\
                    gen = { version = \"1\", when = \"cfg(unix)\" }\n\
                    never = { version = \"1\", when = 'cfg(target_family = \"wasm\")' }\n";
    let mut scratch = Scratch::new(&[("subrosa.toml", manifest), ("src/lib.rs", "")]);
    scratch.toolchain("opt/rust", "1.90.0", "");
    scratch.write(
        "opt/rust/bin/rustc.x86_64-unknown-test",
        "target_family=\"unix\"\nunix\n",
    );
    scratch.write("opt/rust/bin/rustc.wasm32-unknown-unknown", "target_family=\"wasm\"\n");
    let sysroot = scratch.root.join("opt/rust").display().to_string();
    scratch.set.push(("toolchains.stable".to_owned(), sysroot));
    let declared = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::declared(runtime, &scratch.request(), Some("wasm32-unknown-unknown")).await)
        .result
        .unwrap();
    let platforms = declared.platforms.as_ref().unwrap();
    let package = declared.project.packages[0].decode().unwrap();
    let names = declared.project.names.read();
    let kept: Vec<&str> = (package.deps.iter())
        .filter(|dep| platforms.admits(dep))
        .map(|dep| names.text(dep.name))
        .collect();
    assert_eq!(kept, ["web", "quick", "exact", "plain", "gen"]);
}

/// Artifact paths use the compiler's target file name and require that target's installed standard library, or the
/// sources of it, because the manifest of the fixture lists none. Catches a host suffix or library used for a foreign
/// artifact, and a missing capability hidden by cached facts. Also catches malformed file names, unrelated files
/// accepted as the standard library, and a bare-metal target refused for its missing `std`. Oracle: the fixture
/// compiler names `___.wasm`. Its target library directory starts empty, gains `core`, then loses it.
#[cfg(unix)]
#[test]
fn artifact_files_require_the_selected_targets_libraries() {
    let mut scratch = Scratch::new(&[
        (
            "subrosa.toml",
            "[package]\nname = \"app\"\n\n[crates.web]\nkind = \"cdylib\"\npath = \"web.rs\"\n\n[crates.app.deps]\nweb = { artifact = \"cdylib\", target = \"wasm32-unknown-unknown\" }\n",
        ),
        ("src/main.rs", ""),
        ("web.rs", ""),
    ]);
    let rustc = scratch.toolchain("opt/rust", "1.90.0", "");
    scratch.write(
        "opt/rust/bin/rustc.x86_64-unknown-test",
        "target_family=\"unix\"\nunix\n",
    );
    scratch.write("opt/rust/bin/rustc.wasm32-unknown-unknown", "target_family=\"wasm\"\n");
    let library = "opt/rust/lib/rustlib/wasm32-unknown-unknown/lib";
    let dir = scratch.root.join(library);
    let sysroot = rustc.parent().unwrap().parent().unwrap().display().to_string();
    scratch.set.push(("toolchains.stable".to_owned(), sysroot));
    let script = fs::read_to_string(&rustc).unwrap();
    let named = |file: &str| {
        let named = format!("if [ \"$1\" = - ]; then printf '%s' '{file}'; exit; fi\n{script}");
        scratch.script("opt/rust/bin/rustc", &named);
    };
    named("___.wasm\n");
    let request = crate::plan::Request {
        kinds: vec![crate::project::CrateKind::Bin],
        ..crate::plan::Request::default()
    };
    let failure = || {
        rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::plan(runtime, &scratch.request(), &request, Mode::Check).await)
            .result
            .unwrap_err()
    };
    let missing = [Diagnostic::error(
        "SR2003",
        "the toolchain `stable` has no standard library for `wasm32-unknown-unknown`",
    )
    .help("run `rustup component add rust-src --toolchain rust`, and subrosa builds the library")];
    assert_eq!(failure(), missing);
    for name in ["libcore-fixture.so", "libother-fixture.rlib"] {
        scratch.write(&format!("{library}/{name}"), "");
    }
    assert_eq!(failure(), missing);
    scratch.write(&format!("{library}/libcore-fixture.rlib"), "");
    let (invocations, _, _) = lowered(&scratch, &request, Mode::Check);
    let variable = "CARGO_CDYLIB_FILE_WEB=<web Cdylib>/web.wasm";
    assert!(
        invocations.iter().any(|invocation| invocation.contains(variable)),
        "{invocations:?}"
    );
    fs::remove_file(dir.join("libcore-fixture.rlib")).unwrap();
    assert_eq!(failure(), missing);
    for file in ["web.wasm\n", "../___.wasm\n", "___.wasm\nextra\n"] {
        named(file);
        let invalid = "rustc prints an invalid artifact file name";
        assert_eq!(failure(), [Diagnostic::error("SR2002", invalid)]);
    }
}

/// Contract: a `cdylib` crate is the library of its package only when the
/// package has no lib crate, one crate name alone has a library kind, and no artifact entry of the package names it.
/// The default request of `sr check`, of `sr build`, and of `sr test` takes no other `cdylib` crate. `test = false`
/// keeps the unit tests of a library that is only a `cdylib` out. Catches a crate that an artifact entry builds for
/// wasm as a host root of each default command, a `cdylib` of two names taken as a library, and the harness of a
/// library with `test = false`. Oracle: the fixture, read by hand. Cargo has one `[lib]`, and its artifact
/// dependency builds the `cdylib` for its target alone.
#[cfg(unix)]
#[test]
fn a_cdylib_that_is_not_the_library_is_a_root_only_on_request() {
    use crate::{plan::Request as Plan, project::CrateKind};
    let web = "[package]\nname = \"app\"\n\n[crates.web]\nkind = \"cdylib\"\npath = \"web.rs\"\n\n[crates.app.deps]\n\
               web = { artifact = \"cdylib\", target = \"wasm32-unknown-unknown\" }\n";
    let pair = "[package]\nname = \"pair\"\n\n[crates.a]\nkind = \"cdylib\"\npath = \"a.rs\"\n\n\
                [crates.b]\nkind = \"cdylib\"\npath = \"b.rs\"\n";
    let scratch = planning(&[
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"app\", \"pair\", \"quiet\"]\n",
        ),
        ("app/subrosa.toml", web),
        ("app/src/main.rs", ""),
        ("app/web.rs", ""),
        ("pair/subrosa.toml", pair),
        ("pair/a.rs", ""),
        ("pair/b.rs", ""),
        (
            "quiet/subrosa.toml",
            "[package]\nname = \"quiet\"\n\n[crates.quiet]\nkind = \"cdylib\"\ntest = false\n",
        ),
        ("quiet/src/lib.rs", ""),
    ]);
    scratch.write("opt/rust/bin/rustc.wasm32-unknown-unknown", "target_family=\"wasm\"\n");
    suffixed(&scratch, ".wasm");
    let artifact = "app/web Cdylib Target wasm32-unknown-unknown [] <- []";
    let built = [
        "app/app Bin Target x86_64-unknown-test [] <- [file web=web]",
        artifact,
        "quiet/quiet Cdylib Target x86_64-unknown-test [] <- []",
    ];
    assert_eq!(described(&scratch, &Plan::default()), built);
    let build = Plan {
        each_kind: true,
        ..Plan::default()
    };
    assert_eq!(described(&scratch, &build), built);
    let test = Plan {
        kinds: vec![CrateKind::Test, CrateKind::Example],
        tests: true,
        profile: "test".to_owned(),
        ..Plan::default()
    };
    let tested = [
        "app/app Bin Target x86_64-unknown-test test [] <- [file web=web]",
        artifact,
    ];
    assert_eq!(described(&scratch, &test), tested);
}

/// Sorted plan units with IDs and codegen settings. Unit form: `package/crate Kind Role triple [test] [features with
/// causes] [cfg] <- [inputs]`. Settings form: `package/crate Kind Role [test]: opt-level debug lto units panic`.
/// Appends set values of `strip`, `overflow`, `assert`, and `frames`, then flags. Fails unless each unit comes after
/// its inputs.
#[cfg(unix)]
fn plan(scratch: &Scratch, plan: &crate::plan::Request) -> Vec<(String, B3, String)> {
    use crate::plan::{Cause, Input};
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::plan(runtime, &scratch.request(), plan, Mode::Build).await);
    let planned = answer.result.unwrap();
    let names = planned.names.read();
    let units = &planned.units.units;
    let mut described: Vec<(String, B3, String)> = (units.iter().enumerate())
        .map(|(index, unit)| {
            assert!(
                unit.inputs.iter().all(|input| input.unit().index() < index),
                "inputs come first"
            );
            let text = |sym| names.text(sym);
            let features: Vec<String> = (unit.features.iter())
                .map(|&(feature, cause)| match cause {
                    Cause::Request => text(feature).to_owned(),
                    Cause::Feature(by) => format!("{} by {}", text(feature), text(by)),
                    Cause::Entry { from, dep, by } => {
                        let by = by.map(|by| format!(" by {}", text(by))).unwrap_or_default();
                        format!("{} from {}.{}{by}", text(feature), text(from), text(dep))
                    }
                    Cause::Domain { from, dep } => format!("{} domain {}.{}", text(feature), text(from), text(dep)),
                })
                .collect();
            let cfg: Vec<&str> = unit.cfg.iter().map(|&cfg| text(cfg)).collect();
            let cfg = if cfg.is_empty() {
                String::new()
            } else {
                format!(" cfg[{}]", cfg.join(", "))
            };
            let inputs: Vec<String> = (unit.inputs.iter())
                .map(|input| match *input {
                    Input::Link { name, unit } => format!("{}={}", text(name), text(units[unit.index()].krate)),
                    Input::Run(_) => "run".to_owned(),
                    Input::Exe(unit) => format!("exe {}", text(units[unit.index()].krate)),
                    Input::File { name, unit } => format!("file {}={}", text(name), text(units[unit.index()].krate)),
                })
                .collect();
            let set = |on: bool, name: &str| if on { format!(" {name}") } else { String::new() };
            let c = &planned.units.codegen[unit.codegen.index()];
            let flags: Vec<&str> = c.rustflags.iter().map(|&flag| text(flag)).collect();
            let codegen = format!(
                "{}/{} {:?} {:?}{}: {} {} {} {} {}{}{}{}{} [{}]",
                text(unit.package),
                text(unit.krate),
                unit.kind,
                unit.role,
                set(unit.harness, "test"),
                c.opt_level,
                c.debug,
                c.lto,
                if c.codegen_units == 0 {
                    "auto".to_owned()
                } else {
                    c.codegen_units.to_string()
                },
                c.panic.unwrap(),
                set(c.strip, "strip"),
                set(c.overflow_checks, "overflow"),
                set(c.debug_assertions, "assert"),
                set(c.frame_pointers, "frames"),
                flags.join(", ")
            );
            let harness = if unit.harness { "test " } else { "" };
            let description = format!(
                "{}/{} {:?} {:?} {} {harness}[{}]{cfg} <- [{}]",
                text(unit.package),
                text(unit.krate),
                unit.kind,
                unit.role,
                text(unit.triple),
                features.join(", "),
                inputs.join(", ")
            );
            (description, unit.id, codegen)
        })
        .collect();
    described.sort();
    described
}

/// The roots of `plan`, as `package/crate Kind`, with `test` for a test harness.
#[cfg(unix)]
fn roots(scratch: &Scratch, plan: &crate::plan::Request) -> Vec<String> {
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::plan(runtime, &scratch.request(), plan, Mode::Build).await);
    let planned = answer.result.unwrap();
    let names = planned.names.read();
    (planned.units.roots.iter())
        .map(|root| {
            let unit = &planned.units.units[root.index()];
            let harness = if unit.harness { " test" } else { "" };
            format!(
                "{}/{} {:?}{harness}",
                names.text(unit.package),
                names.text(unit.krate),
                unit.kind
            )
        })
        .collect()
}

/// The descriptions of `plan`, without IDs.
#[cfg(unix)]
fn described(scratch: &Scratch, request: &crate::plan::Request) -> Vec<String> {
    plan(scratch, request)
        .into_iter()
        .map(|(description, _, _)| description)
        .collect()
}

/// The ID of the unit whose description starts with `start`.
#[cfg(unix)]
fn unit_id(scratch: &Scratch, request: &crate::plan::Request, start: &str) -> B3 {
    let units = plan(scratch, request);
    let found: Vec<B3> = (units.iter())
        .filter(|(description, _, _)| description.starts_with(start))
        .map(|&(_, id, _)| id)
        .collect();
    assert_eq!(found.len(), 1, "{start} in {units:?}");
    found[0]
}

/// The coded errors of `plan`, sorted.
#[cfg(unix)]
fn errors(scratch: &Scratch, plan: &crate::plan::Request) -> Vec<(&'static str, String)> {
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::plan(runtime, &scratch.request(), plan, Mode::Build).await);
    let mut errors: Vec<_> = (answer.result.unwrap_err().iter())
        .map(|error| (error.code, error.message.clone()))
        .collect();
    errors.sort();
    errors
}

/// A Cargo package for a vendored dependency at `dir`: its name, its features, and what else its manifest holds.
#[cfg(unix)]
fn vendored(scratch: &Scratch, dir: &str, name: &str, features: &str, rest: &str) {
    scratch.write(
        &format!("{dir}/Cargo.toml"),
        &format!(
            "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2021\"\n\n[features]\n{features}{rest}"
        ),
    );
    scratch.write(&format!("{dir}/src/lib.rs"), "");
}

/// A scratch project with a fake toolchain on `PATH`, whose host `x86_64-unknown-test` is a Unix target and whose
/// `thumbv7em-none-eabi` is not. The toolchain holds the library of each target that a test names.
#[cfg(unix)]
fn planning(files: &[(&str, &str)]) -> Scratch {
    let mut scratch = Scratch::new(files);
    scratch.toolchain("opt/rust", "1.90.0", "");
    for target in [
        "aarch64-apple-darwin",
        "aarch64-apple-ios",
        "aarch64-unknown-linux-gnu",
        "thumbv7em-none-eabi",
        "wasm32-unknown-unknown",
        "x86_64-pc-windows-msvc",
        "x86_64-unknown-linux-gnu",
    ] {
        scratch.write(&format!("opt/rust/lib/rustlib/{target}/lib/libcore-fixture.rlib"), "");
    }
    scratch.write(
        "opt/rust/bin/rustc.x86_64-unknown-test",
        "target_family=\"unix\"\nunix\n",
    );
    scratch.write("opt/rust/bin/rustc.thumbv7em-none-eabi", "target_os=\"none\"\n");
    let sysroot = scratch.root.join("opt/rust").display().to_string();
    scratch.set.push(("toolchains.stable".to_owned(), sysroot));
    scratch
}

/// Makes the toolchain of [`planning`] name each artifact file `___<suffix>`.
#[cfg(unix)]
fn suffixed(scratch: &Scratch, suffix: &str) {
    suffixed_in(scratch, "opt/rust", suffix);
}

/// Makes the fake toolchain in `dir` name each artifact file `___<suffix>`.
#[cfg(unix)]
fn suffixed_in(scratch: &Scratch, dir: &str, suffix: &str) {
    let rustc = format!("{dir}/bin/rustc");
    let script = fs::read_to_string(scratch.root.join(&rustc)).unwrap();
    let named = format!("if [ \"$1\" = - ]; then printf '___{suffix}\\n'; exit; fi\n");
    scratch.script(&rustc, &format!("{named}{script}"));
}

/// Adds the toolchain `vendor` of `release` to the scratch, which knows the target `thumbv7em-none-eabi`.
#[cfg(unix)]
fn vendor_toolchain(scratch: &mut Scratch, release: &str) {
    let target = "thumbv7em-none-eabi";
    scratch.toolchain("opt/vendor", release, "");
    scratch.write("opt/vendor/bin/rustc.x86_64-unknown-test", "unix\n");
    scratch.write(&format!("opt/vendor/bin/rustc.{target}"), "target_os=\"none\"\n");
    scratch.write(&format!("opt/vendor/lib/rustlib/{target}/lib/libcore-fixture.rlib"), "");
    suffixed_in(scratch, "opt/vendor", "");
    let vendor = scratch.root.join("opt/vendor").display().to_string();
    scratch.set.push(("toolchains.vendor".to_owned(), vendor));
}

/// Planning and stable context selection share one read. A feature edit must leave the compiler arguments alone.
/// Catch a second read, a missed lint after a feature and a plan that depends on the whole prelude.
#[cfg(unix)]
#[test]
fn planning_and_context_selection_share_the_crate_prelude() {
    let lint = "#![allow(unused_crate_dependencies)]";
    let feature = "#![feature(test)]";
    let scratch = planning(&[
        ("subrosa.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", &format!("{feature}\n{lint}\n")),
    ]);
    let request = scratch.request();
    let plan = crate::plan::Request::default();
    let check = || {
        let answer = rt::Runtime::new().unwrap().run(async |runtime| {
            Session::found(runtime, &request, async |session, root| {
                let planned = session
                    .planned(runtime, &request, root, (&plan, Mode::Check), None)
                    .await?;
                let before = request.counts.read();
                let features = unstable(&mut session.engine, runtime, root, (&planned.units, false)).await?;
                let extra = request.counts.read() - before;
                Ok((planned.actions.unused_externs.clone(), features, extra))
            })
            .await
        });
        let lowered = answer.run.recomputed.iter().any(|query| query.starts_with("Lowered("));
        let (records, features, extra) = answer.result.unwrap();
        (records, features, extra, lowered)
    };
    assert_eq!(check(), (vec![false], vec![Some(feature.to_owned())], 0, true));
    scratch.write("src/lib.rs", lint);
    assert_eq!(check(), (vec![false], vec![None], 0, false));
    scratch.write("src/lib.rs", "");
    assert_eq!(check(), (vec![true], vec![None], 0, true));
}

/// Settles the lock of each domain of `scratch`, so the next run finds the root as the lock leaves it.
#[cfg(unix)]
fn settle(scratch: &Scratch) {
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::lock(runtime, &scratch.request()).await);
    answer.result.unwrap();
}

/// The workspace of the domain fixtures, with the members in `dir` (`""` or `"crates/"`). Member `a` uses `num`
/// without features. Its tests enable `test-util` and `probe`. `probe` reaches member `c` through a path that leaves
/// and reenters the root. Member `b` takes `num` with `big`. Member `c`, the last, takes `num` with no features.
#[cfg(unix)]
fn domain_fixture(dir: &str) -> Scratch {
    let up = if dir.is_empty() { "../vendor" } else { "../../vendor" };
    let member = |name: &str| format!("{dir}{name}");
    let a = format!(
        "[package]\nname = \"a\"\n\n[deps]\nnum = {{ path = \"{up}/num\", default-features = false }}\n\n\
         [test-deps]\nnum = {{ path = \"{up}/num\", default-features = false, features = [\"test-util\"] }}\n\
         probe = {{ path = \"{up}/probe\" }}\n\n[crates.custom]\nkind = \"test\"\npath = \"tests/custom.rs\"\nharness = false\n"
    );
    let b = format!(
        "[package]\nname = \"b\"\n\n[deps]\n\
         num = {{ path = \"{up}/num\", default-features = false, features = [\"big\"] }}\n\n[test-deps]\n\
         num = {{ path = \"{up}/num\", default-features = false, features = [\"std\"] }}\n"
    );
    let c = format!("[package]\nname = \"c\"\n\n[deps]\nnum = {{ path = \"{up}/num\", default-features = false }}\n");
    let root = format!("[workspace]\nmembers = [\"{dir}a\", \"{dir}b\", \"{dir}c\"]\n");
    let files: Vec<(String, String)> = vec![
        ("subrosa.toml".to_owned(), root),
        (member("a/subrosa.toml"), a),
        (member("a/src/lib.rs"), String::new()),
        (member("a/src/main.rs"), String::new()),
        (member("a/tests/main.rs"), String::new()),
        (member("a/tests/custom.rs"), String::new()),
        (member("b/subrosa.toml"), b),
        (member("b/src/lib.rs"), String::new()),
        (member("c/subrosa.toml"), c),
        (member("c/src/lib.rs"), String::new()),
    ];
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let scratch = planning(&files);
    vendored(
        &scratch,
        "vendor/num",
        "num",
        "default = [\"std\"]\nstd = []\nbig = []\ntest-util = []\n",
        "",
    );
    // The path leaves the root and comes back into it by its name.
    let root = scratch.root.file_name().unwrap().to_string_lossy().into_owned();
    let c = format!("\n[dependencies]\nc = {{ path = \"../../../{root}/{dir}c\" }}\n");
    vendored(&scratch, "vendor/probe", "probe", "", &c);
    scratch.age();
    scratch
}

/// Contract: a publishable policy context disables domain borrowing through the existing planner request.
/// Catches context derivation that names isolation but leaves its planner flag off. The literal graph is the oracle.
#[cfg(unix)]
#[test]
fn policy_contexts_keep_domain_causes_and_isolate_publishable_checks() {
    let scratch = domain_fixture("");
    let manifest = fs::read_to_string(scratch.root.join("a/subrosa.toml")).unwrap();
    scratch.write(
        "a/subrosa.toml",
        &manifest.replace(
            "name = \"a\"",
            "name = \"a\"\nversion = \"0.1.0\"\npublish = [\"crates-io\"]\nlicense = \"MIT\"\ndescription = \"Policy fixture\"",
        ),
    );
    let loaded = declared(&scratch.request()).result.unwrap();
    let contexts = crate::plan::contexts(&loaded.project, None).unwrap();
    let for_a: Vec<_> = contexts
        .iter()
        .filter(|context| context.request.packages == ["a"])
        .collect();
    assert_eq!(
        for_a
            .iter()
            .map(|context| (context.name.as_str(), context.request.isolated))
            .collect::<Vec<_>>(),
        [("default", true), ("default", false)]
    );
    // Each context takes each crate kind. The library and the binary roots suffice for domain causes.
    let roots = |request: &crate::plan::Request| crate::plan::Request {
        kinds: vec![crate::project::CrateKind::Lib, crate::project::CrateKind::Bin],
        ..request.clone()
    };
    assert_eq!(
        described(&scratch, &roots(&for_a[0].request)),
        [
            "a/a Bin Target x86_64-unknown-test [] <- [a=a, num=num]",
            "a/a Lib Target x86_64-unknown-test [] <- [num=num]",
            "num/num Lib Target x86_64-unknown-test [] <- []",
        ]
    );
    assert_eq!(
        described(&scratch, &roots(&for_a[1].request)),
        [
            "a/a Bin Target x86_64-unknown-test [] <- [a=a, num=num]",
            "a/a Lib Target x86_64-unknown-test [] <- [num=num]",
            "num/num Lib Target x86_64-unknown-test [big domain b.num] <- []",
        ]
    );
}

/// Contract: grouped `all` selects one member, and conflicts follow actual feature closure.
/// Catches all-feature expansion across groups, missing transitive causes, and conflicts in unselected members.
/// Oracle: literal requests and the enabling causes in this fixture. No compiler action runs.
#[cfg(unix)]
#[test]
fn feature_group_contexts_and_conflicts_follow_required_units() {
    let scratch = planning(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
        (
            "a/subrosa.toml",
            "[package]\nname = \"a\"\n\n[features]\nfast = []\nsmall = []\nextra = []\n\n[feature-groups]\nbackend = [\"small\", \"fast\"]\n\n[policy]\nfeatures = \"all\"\n",
        ),
        ("a/src/lib.rs", ""),
        ("b/subrosa.toml", "[package]\nname = \"b\"\n"),
        ("b/src/lib.rs", ""),
    ]);
    let loaded = declared(&scratch.request()).result.unwrap();
    let contexts = crate::plan::contexts(&loaded.project, None).unwrap();
    let a = contexts
        .iter()
        .find(|context| context.request.packages == ["a"])
        .unwrap();
    assert_eq!(
        (a.features(), a.request.all_features, a.request.default_features),
        (["small".to_owned(), "extra".to_owned()].as_slice(), false, false)
    );
    // The context takes each crate kind, so the test harness of the library joins it.
    assert_eq!(
        described(&scratch, &a.request),
        [
            "a/a Lib Target x86_64-unknown-test [extra, small] <- []",
            "a/a Lib Target x86_64-unknown-test test [extra, small] <- []"
        ]
    );
    let manifest = fs::read_to_string(scratch.root.join("a/subrosa.toml")).unwrap();
    scratch.write(
        "a/subrosa.toml",
        &manifest.replace("[feature-groups]", "combo = [\"fast\", \"small\"]\n\n[feature-groups]"),
    );
    let single = crate::plan::Request {
        packages: vec!["a".to_owned()],
        features: crate::plan::Listed::new(vec!["small".to_owned()]),
        default_features: false,
        ..crate::plan::Request::default()
    };
    assert_eq!(
        described(&scratch, &single),
        ["a/a Lib Target x86_64-unknown-test [small] <- []"]
    );
    let transitive = crate::plan::Request {
        features: crate::plan::Listed::new(vec!["combo".to_owned()]),
        ..single
    };
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::plan(runtime, &scratch.request(), &transitive, Mode::Check).await);
    let errors = answer.result.unwrap_err();
    assert_eq!(
        errors
            .iter()
            .map(|error| (error.code, error.message.as_str(), error.notes.as_slice()))
            .collect::<Vec<_>>(),
        [(
            "SR4015",
            "package `a` enables mutually exclusive features in group `backend`: `small`, `fast`",
            [
                "Target context `x86_64-unknown-test`".to_owned(),
                "`small`: feature `combo` enables it".to_owned(),
                "`fast`: feature `combo` enables it".to_owned()
            ]
            .as_slice()
        )]
    );
    scratch.write(
        "a/subrosa.toml",
        "[package]\nname = \"a\"\n\n[features]\nfast = []\nsmall = []\ndefault = [\"fast\", \"small\"]\n\n[feature-groups]\nbackend = [\"fast\", \"small\"]\n",
    );
    let b = crate::plan::Request {
        packages: vec!["b".to_owned()],
        ..crate::plan::Request::default()
    };
    assert_eq!(described(&scratch, &b), ["b/b Lib Target x86_64-unknown-test [] <- []"]);
}

/// Contract: third-party packages use domain sets formed from every member's defaults.
/// Single-member and whole-domain requests therefore give them equal units. Each crate that the request names is one
/// root. A cause from the request replaces a domain cause. Test features and dependencies apply only within test-root
/// closures. Roots include test crates and library/binary test harnesses. Their units are distinct. Their domain sets
/// come from every member's test roots. Integration tests receive their package's binaries without test dependencies.
/// Binary contents do not enter test IDs. An isolated request and a `unify-exempt` package take only what the request
/// enables. A path of a dependency package to the directory of a member names that member, also one that leaves the
/// root and comes back. Catches third-party sets depending on selected roots, test features or crates in normal
/// builds, and missing test harnesses. Catches integration tests without package binaries and test rebuilds caused
/// only by binary changes. Also catches domain sets applied to isolated/exempt requests, members reloaded as
/// dependencies, and test units using another scope's domain set. Oracle: the unit rules, applied by hand
/// to the fixture.
#[cfg(unix)]
#[test]
fn third_party_units_unify_for_each_domain_and_test_features_stay_in_tests() {
    use crate::plan::Request;
    let scratch = domain_fixture("");
    let host = "Target x86_64-unknown-test";
    let one = Request {
        packages: vec!["a".to_owned()],
        ..Request::default()
    };
    assert_eq!(
        described(&scratch, &one),
        [
            format!("a/a Bin {host} [] <- [a=a, num=num]"),
            format!("a/a Lib {host} [] <- [num=num]"),
            format!("num/num Lib {host} [big domain b.num] <- []"),
        ]
    );
    assert_eq!(
        described(&scratch, &Request::default()),
        [
            format!("a/a Bin {host} [] <- [a=a, num=num]"),
            format!("a/a Lib {host} [] <- [num=num]"),
            format!("b/b Lib {host} [] <- [num=num]"),
            format!("c/c Lib {host} [] <- [num=num]"),
            format!("num/num Lib {host} [big from b.num] <- []"),
        ]
    );
    let twice = Request {
        packages: vec!["a".to_owned(), "a".to_owned()],
        ..Request::default()
    };
    assert_eq!(roots(&scratch, &twice), ["a/a Lib", "a/a Bin"]);
    let num = unit_id(&scratch, &one, "num/num");
    assert_eq!(unit_id(&scratch, &Request::default(), "num/num"), num);
    let tests = Request {
        kinds: vec![crate::project::CrateKind::Test],
        ..one.clone()
    };
    assert_eq!(
        described(&scratch, &tests),
        [
            format!("a/a Bin {host} [] <- [a=a, num=num]"),
            format!("a/a Bin {host} test [] <- [a=a, num=num, probe=probe]"),
            format!("a/a Lib {host} [] <- [num=num]"),
            format!("a/a Lib {host} test [] <- [num=num, probe=probe]"),
            format!("a/a Test {host} test [] <- [a=a, num=num, probe=probe, exe a]"),
            format!("a/custom Test {host} [] <- [a=a, num=num, probe=probe, exe a]"),
            format!("c/c Lib {host} [] <- [num=num]"),
            format!("num/num Lib {host} [big domain b.num, std domain b.num, test-util from a.num] <- []"),
            format!("probe/probe Lib {host} [] <- [c=c]"),
        ]
    );
    // The binary takes a dependency of its own: its ID changes, and the test that runs it keeps its ID.
    let bin = format!("a/a Bin {host} []");
    let (test, binary) = (unit_id(&scratch, &tests, "a/a Test"), unit_id(&scratch, &tests, &bin));
    let manifest = fs::read_to_string(scratch.root.join("a/subrosa.toml")).unwrap();
    let own =
        "\n[crates.a]\nkind = \"bin\"\npath = \"src/main.rs\"\ndeps = { probe = { path = \"../vendor/probe\" } }\n";
    scratch.write("a/subrosa.toml", &format!("{manifest}{own}"));
    assert_ne!(unit_id(&scratch, &tests, &bin), binary);
    assert_eq!(unit_id(&scratch, &tests, "a/a Test"), test);
    scratch.write("a/subrosa.toml", &manifest);
    let built = unit_id(&scratch, &one, "a/a Lib");
    assert_ne!(unit_id(&scratch, &tests, &format!("a/a Lib {host} []")), built);
    let isolated = Request {
        isolated: true,
        ..one.clone()
    };
    let alone = unit_id(&scratch, &isolated, &format!("num/num Lib {host} [] <- []"));
    assert_ne!(alone, num);
    scratch.write(
        "subrosa.toml",
        "[workspace]\nmembers = [\"a\", \"b\", \"c\"]\n\n[policy]\nunify-exempt = [\"num\"]\n",
    );
    assert_eq!(unit_id(&scratch, &one, &format!("num/num Lib {host} [] <- []")), alone);
}

/// Role-fixture package `app`. Includes a build script, proc macro, optional and Unix-only dependencies, `cdylib`,
/// `staticlib`, and a feature-required binary. `fastmath` names its library `fast_math`.
#[cfg(unix)]
fn roles_fixture() -> Scratch {
    let manifest = "[package]\nname = \"app\"\n\n[deps]\n\
                    core2 = { path = \"vendor/core2\", default-features = false, features = [\"alloc\"], \
                    cfg = [\"simd\"] }\n\
                    sys = { path = \"vendor/sys\", when = \"cfg(unix)\" }\n\
                    extra = { path = \"vendor/extra\", optional = true }\n\
                    derive = { path = \"vendor/derive\", features = [\"traits\"] }\n\n\
                    [build-deps]\ncore2 = { path = \"vendor/core2\" }\nderive = { path = \"vendor/derive\" }\n\n\
                    [features]\ndefault = [\"fast\"]\nfast = [\"extra/big\"]\nfull = [\"dep:extra\", \"fast\"]\n\n\
                    [crates.app]\nkind = [\"lib\", \"cdylib\", \"staticlib\"]\n\n\
                    [crates.tool]\nkind = \"bin\"\npath = \"src/tool.rs\"\nrequires = [\"full\"]\n\
                    deps = { clap = { path = \"vendor/clap\" } }\n";
    let scratch = planning(&[
        ("subrosa.toml", manifest),
        ("src/lib.rs", ""),
        ("src/main.rs", ""),
        ("src/tool.rs", ""),
        ("build.rs", ""),
    ]);
    let simd = "\n[target.'cfg(simd)'.dependencies]\nfastmath = { path = \"../fastmath\" }\n";
    vendored(
        &scratch,
        "vendor/core2",
        "core2",
        "default = [\"std\"]\nstd = []\nalloc = []\n",
        simd,
    );
    vendored(
        &scratch,
        "vendor/fastmath",
        "fastmath",
        "",
        "\n[lib]\nname = \"fast_math\"\n",
    );
    vendored(&scratch, "vendor/sys", "sys", "", "");
    vendored(&scratch, "vendor/extra", "extra", "default = []\nbig = []\n", "");
    vendored(&scratch, "vendor/clap", "clap", "", "");
    vendored(
        &scratch,
        "vendor/derive",
        "derive",
        "traits = []\n",
        "\n[lib]\nproc-macro = true\n",
    );
    // The store is in the package directory, so the listing of the package holds it from the start.
    fs::create_dir_all(scratch.root.join("store")).unwrap();
    scratch.age();
    scratch
}

/// Contract (and Roles): build scripts, proc macros, and their inputs use host units.
/// Target units remain distinct even on equal triples. Equal IDs identify one unit. A proc macro has one feature set
/// for all its uses. A test of a proc-macro package runs on the target and loads the macro from the host, as in Cargo.
/// so the host takes `std` while a `no_std` target does not. A condition holds on the facts of the role, with the cfg
/// that dependents pass. An optional dependency needs `dep:`, and `x/f` alone never enables it. The own `deps` of a
/// crate serve that crate. `cdylib` and `staticlib` crates do not link the library. A request with no `each_kind` takes
/// the library one time, so they are roots only on request. A crate with `requires` is a root only on request too. A
/// dependency with no rename links by the name of the library of its package. Catches target-role build dependencies or
/// proc macros and host-role proc-macro tests. Catches conditions using incorrect facts or missing passed cfgs, and
/// weak features enabling dependencies. Also catches crate dependencies on other crates, unrequested crates, duplicate
/// unit IDs, and package-name links when library names differ (`md-5`/`md5`). Oracle: the unit rules and Cargo's
/// extern-name rule, applied by hand. The rename wins, otherwise the library name. An unselected library adds no
/// features to the dependencies of a selected artifact.
#[cfg(unix)]
#[test]
fn roles_platforms_and_optional_features_select_the_edges_that_apply() {
    use crate::{plan::Request, project::CrateKind};
    let scratch = roles_fixture();
    let (host, target) = ("x86_64-unknown-test", "thumbv7em-none-eabi");
    let build = "app/build-script-build Build Host x86_64-unknown-test";
    let shared = |target: &str| {
        [
            format!("core2/core2 Lib Host {host} [default from app.core2, std by default] <- []"),
            format!("core2/core2 Lib Target {target} [alloc from app.core2] cfg[simd] <- [fast_math=fast_math]"),
            format!("derive/derive ProcMacro Host {host} [traits from app.derive] <- []"),
        ]
    };
    let fastmath = |target: &str| format!("fastmath/fast_math Lib Target {target} [] <- []");
    let embedded = Request {
        target: Some(target.to_owned()),
        ..Request::default()
    };
    let features = "[default, fast by default]";
    let [core_host, core_target, derive] = shared(target);
    assert_eq!(
        described(&scratch, &embedded),
        [
            format!("app/app Bin Target {target} {features} <- [run, app=app, core2=core2, derive=derive]"),
            format!("app/app Lib Target {target} {features} <- [run, core2=core2, derive=derive]"),
            format!("{build} {features} <- [core2=core2, derive=derive]"),
            core_host.clone(),
            core_target.clone(),
            derive.clone(),
            fastmath(target),
        ]
    );
    let alone = Request {
        kinds: vec![CrateKind::Cdylib],
        ..embedded.clone()
    };
    assert_eq!(
        described(&scratch, &alone),
        [
            format!("app/app Cdylib Target {target} {features} <- [run, core2=core2, derive=derive]"),
            format!("{build} {features} <- [core2=core2, derive=derive]"),
            core_host.clone(),
            core_target.clone(),
            derive.clone(),
            fastmath(target),
        ]
    );
    let alone = Request {
        kinds: vec![CrateKind::Staticlib],
        ..embedded.clone()
    };
    assert_eq!(
        described(&scratch, &alone),
        [
            format!("app/app Staticlib Target {target} {features} <- [run, core2=core2, derive=derive]"),
            format!("{build} {features} <- [core2=core2, derive=derive]"),
            core_host.clone(),
            core_target.clone(),
            derive.clone(),
            fastmath(target),
        ]
    );
    let tested = Request {
        kinds: vec![CrateKind::Lib, CrateKind::Test],
        ..embedded.clone()
    };
    assert_eq!(
        described(&scratch, &tested),
        [
            format!("app/app Bin Target {target} test {features} <- [run, app=app, core2=core2, derive=derive]"),
            format!("app/app Lib Target {target} {features} <- [run, core2=core2, derive=derive]"),
            format!("app/app Lib Target {target} test {features} <- [run, core2=core2, derive=derive]"),
            format!("{build} {features} <- [core2=core2, derive=derive]"),
            core_host.clone(),
            core_target.clone(),
            derive.clone(),
            fastmath(target),
        ]
    );
    let full = Request {
        kinds: vec![CrateKind::Lib, CrateKind::Bin, CrateKind::Cdylib],
        features: crate::plan::Listed::new(vec!["app/full".to_owned()]),
        ..embedded
    };
    let features = "[default, fast by default, full]";
    let links = "core2=core2, derive=derive, extra=extra";
    assert_eq!(
        described(&scratch, &full),
        [
            format!("app/app Bin Target {target} {features} <- [run, app=app, {links}]"),
            format!("app/app Cdylib Target {target} {features} <- [run, {links}]"),
            format!("app/app Lib Target {target} {features} <- [run, {links}]"),
            format!("{build} {features} <- [core2=core2, derive=derive]"),
            format!("app/tool Bin Target {target} {features} <- [run, app=app, clap=clap, {links}]"),
            format!("clap/clap Lib Target {target} [] <- []"),
            core_host,
            core_target,
            derive,
            format!("extra/extra Lib Target {target} [big from app.extra by fast, default from app.extra] <- []"),
            fastmath(target),
        ]
    );
    let features = "[default, fast by default]";
    let [core_host, core_target, derive] = shared(host);
    assert_eq!(
        described(&scratch, &Request::default()),
        [
            format!("app/app Bin Target {host} {features} <- [run, app=app, core2=core2, derive=derive, sys=sys]"),
            format!("app/app Lib Target {host} {features} <- [run, core2=core2, derive=derive, sys=sys]"),
            format!("{build} {features} <- [core2=core2, derive=derive]"),
            core_host,
            core_target,
            derive,
            fastmath(host),
            format!("sys/sys Lib Target {host} [] <- []"),
        ]
    );
    // A proc-macro package: its library and the test harness of it run on the host. Its integration test runs on the
    // target and loads the library from the host, as in Cargo.
    let mac = planning(&[
        (
            "subrosa.toml",
            "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
        ),
        ("src/lib.rs", ""),
        ("tests/main.rs", ""),
    ]);
    mac.age();
    let tested = Request {
        kinds: vec![CrateKind::Lib, CrateKind::Test],
        target: Some(target.to_owned()),
        ..Request::default()
    };
    assert_eq!(
        described(&mac, &tested),
        [
            format!("mac/mac ProcMacro Host {host} [] <- []"),
            format!("mac/mac ProcMacro Host {host} test [] <- []"),
            format!("mac/mac Test Target {target} test [] <- [mac=mac]"),
        ]
    );
    scratch.write(
        "subrosa.toml",
        "[package]\nname = \"app\"\ndiscover = []\n\n[deps]\ncore2 = { path = \"vendor/core2\", default-features = false }\n\n[crates.app]\nkind = \"lib\"\npath = \"src/lib.rs\"\ndeps = { extra = { path = \"vendor/core2\", default-features = false, features = [\"std\"] } }\n\n[crates.file]\nkind = \"cdylib\"\npath = \"src/lib.rs\"\n",
    );
    let file = Request {
        kinds: vec![CrateKind::Cdylib],
        isolated: true,
        ..Request::default()
    };
    assert_eq!(
        described(&scratch, &file),
        [
            format!("app/file Cdylib Target {host} [] <- [core2=core2]"),
            format!("core2/core2 Lib Target {host} [] <- []"),
        ]
    );
}

/// Contract: one build can hold several products of one package. Each takes its own target, features, flags, and
/// settings, and links a library and runs a build script of its own features. A proc macro serves each from the host. A
/// request for the native library plans no unit of the guest, and a condition ends the chain of a package that takes its
/// own program. Catches a feature or a flag of the native product in a `no_std` guest, whose compile then fails, one
/// build script for both products, and a guest that each request builds. Oracle: the fixture, by hand.
#[cfg(unix)]
#[test]
fn each_product_of_a_package_takes_its_own_context() {
    use crate::{plan::Request, project::CrateKind};
    let scratch = planning(&[
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"kit\", \"mac\", \"app\", \"nested\"]\n\n[profile.dev.packages.kit]\nopt-level = 2\n\n\
             [target.thumbv7em-none-eabi]\nrustflags = [\"-Crelro-level=off\"]\n",
        ),
        (
            "kit/subrosa.toml",
            "[package]\nname = \"kit\"\n\n[features]\nguest = []\nhost = []\n\n[deps]\nmac = true\n\n\
             [crates.guest]\nkind = \"bin\"\npath = \"src/guest.rs\"\n",
        ),
        ("kit/build.rs", ""),
        ("kit/src/lib.rs", ""),
        ("kit/src/guest.rs", ""),
        (
            "mac/subrosa.toml",
            "[package]\nname = \"mac\"\n\n[crates.mac]\nkind = \"proc-macro\"\n",
        ),
        ("mac/src/lib.rs", ""),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nkit = { features = [\"host\"] }\n\
             program = { package = \"kit\", artifact = \"bin:guest\", target = \"thumbv7em-none-eabi\", features = [\"guest\"] }\n",
        ),
        ("app/src/main.rs", ""),
        (
            "nested/subrosa.toml",
            "[package]\nname = \"nested\"\n\n[deps]\n\
             inner = { artifact = \"bin\", target = \"thumbv7em-none-eabi\", when = \"cfg(unix)\" }\n\n\
             [crates.inner]\nkind = \"bin\"\npath = \"src/inner.rs\"\n",
        ),
        ("nested/src/lib.rs", ""),
        ("nested/src/inner.rs", ""),
    ]);
    let (host, guest) = ("x86_64-unknown-test", "thumbv7em-none-eabi");
    suffixed(&scratch, "");
    let request = |package: &str, kind: CrateKind| Request {
        packages: vec![package.to_owned()],
        kinds: vec![kind],
        ..Request::default()
    };
    let app = request("app", CrateKind::Bin);
    let script = "kit/build-script-build Build Host";
    let mac = format!("mac/mac ProcMacro Host {host} [] <- []");
    assert_eq!(
        described(&scratch, &app),
        [
            format!("app/app Bin Target {host} [] <- [kit=kit, file program=guest]"),
            format!("{script} {host} [guest from app.program] <- []"),
            format!("{script} {host} [host from app.kit] <- []"),
            format!("kit/guest Bin Target {guest} [guest from app.program] <- [run, kit=kit, mac=mac]"),
            format!("kit/kit Lib Target {guest} [guest from app.program] <- [run, mac=mac]"),
            format!("kit/kit Lib Target {host} [host from app.kit] <- [run, mac=mac]"),
            mac.clone(),
        ]
    );
    assert_eq!(
        codegen(&scratch, &app),
        [
            "app/app Bin Target: 0 full off auto unwind overflow assert []",
            "kit/build-script-build Build Host: 2 none off auto unwind overflow assert []",
            "kit/build-script-build Build Host: 2 none off auto unwind overflow assert []",
            "kit/guest Bin Target: 2 full off auto unwind overflow assert [-Crelro-level=off]",
            "kit/kit Lib Target: 2 full off auto unwind overflow assert [-Crelro-level=off]",
            "kit/kit Lib Target: 2 full off auto unwind overflow assert []",
            "mac/mac ProcMacro Host: 0 none off auto unwind overflow assert []",
        ]
    );
    assert_eq!(
        described(&scratch, &request("kit", CrateKind::Lib)),
        [
            format!("{script} {host} [] <- []"),
            format!("kit/kit Lib Target {host} [] <- [run, mac=mac]"),
            mac,
        ]
    );
    assert_eq!(
        described(&scratch, &request("nested", CrateKind::Lib)),
        [
            format!("nested/inner Bin Target {guest} [] <- [nested=nested]"),
            format!("nested/nested Lib Target {guest} [] <- []"),
            format!("nested/nested Lib Target {host} [] <- [file inner=inner]"),
        ]
    );
}

/// Contract: a test reads the file that a build with the same features and settings makes. `[test-deps]` of the package
/// adds no feature to it, and neither does a package of the tests that depends on the package of the file. Catches a
/// test of a program that nobody ships: with a test feature of a dependency, or with no entry point, which a client of
/// the program turns off. Oracle: the fixture, by hand.
#[cfg(unix)]
#[test]
fn a_test_reads_the_file_that_a_build_makes() {
    use crate::{plan::Request, project::CrateKind};
    let scratch = planning(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"client\", \"program\"]\n"),
        (
            "client/subrosa.toml",
            "[package]\nname = \"client\"\n\n[deps]\nprogram = { features = [\"no-entrypoint\"] }\n",
        ),
        ("client/src/lib.rs", ""),
        (
            "program/subrosa.toml",
            "[package]\nname = \"program\"\n\n[features]\nno-entrypoint = []\n\n\
             [deps]\nmath = { path = \"../vendor/math\" }\n\n\
             [test-deps]\nclient = true\nmath = { path = \"../vendor/math\", features = [\"check\"] }\n\
             program = { artifact = \"cdylib\", target = \"thumbv7em-none-eabi\" }\n\n\
             [crates.program]\nkind = [\"cdylib\", \"lib\"]\n",
        ),
        ("program/src/lib.rs", ""),
    ]);
    vendored(&scratch, "vendor/math", "math", "check = []\n", "");
    suffixed(&scratch, "");
    let (host, target) = ("x86_64-unknown-test", "thumbv7em-none-eabi");
    let tested = Request {
        packages: vec!["program".to_owned()],
        kinds: vec![CrateKind::Test],
        tests: true,
        ..Request::default()
    };
    let library = "[no-entrypoint from client.program] <- [";
    assert_eq!(
        described(&scratch, &tested),
        [
            format!("client/client Lib Target {host} [] <- [program=program]"),
            format!("math/math Lib Target {target} [] <- []"),
            format!("math/math Lib Target {host} [check from program.math] <- []"),
            format!("program/program Cdylib Target {target} [] <- [math=math]"),
            format!("program/program Lib Target {host} {library}math=math]"),
            format!("program/program Lib Target {host} test {library}client=client, math=math, file program=program]"),
        ]
    );
    let built = Request {
        packages: vec!["program".to_owned()],
        kinds: vec![CrateKind::Cdylib],
        target: Some(target.to_owned()),
        ..Request::default()
    };
    let program = "program/program Cdylib";
    assert_eq!(unit_id(&scratch, &tested, program), unit_id(&scratch, &built, program));
}

/// Contract: a `[target]` entry names the toolchain and the profile of each crate for its triple, in each command. The
/// program of a test takes them with the versions of the lock of the project, and only its own features. A build for
/// the target makes the same program, and its files go below the name of that profile, also with no toolchain and for
/// the host. The compiler of the project builds each other crate, and never sees the target, also not for a view of the
/// dependencies or for the judgement of the shell. Catches SR2002 of that compiler for the target, a vendor compiler for
/// the tests, the compiler of the project for the program, a program that a debug command makes slow, optimized files in
/// `debug`, two programs from two commands, a feature of another package in the program, and a second set of versions.
/// Oracle: the fixture, by hand.
#[cfg(unix)]
#[test]
fn a_target_names_its_compiler_and_its_profile() {
    use crate::{plan::Request, project::CrateKind};
    let (host, target) = ("x86_64-unknown-test", "thumbv7em-none-eabi");
    let manifest = |triple: &str, toolchain: &str| {
        format!(
            "[workspace]\nmembers = [\"other\", \"program\"]\n\n\
             [toolchain]\ntargets = [\"{host}\"]\n\n[toolchains.vendor]\nrelease = \"1.80\"\n\n\
             [profile.small]\ninherits = \"release\"\nopt-level = \"s\"\n\n\
             [target.{triple}]\n{toolchain}profile = \"small\"\n"
        )
    };
    let mut scratch = planning(&[
        ("subrosa.toml", &manifest(target, "toolchain = \"vendor\"\n")),
        (
            "other/subrosa.toml",
            "[package]\nname = \"other\"\n\n[deps]\nmath = { path = \"../vendor/math\", features = [\"wide\"] }\n",
        ),
        ("other/src/lib.rs", ""),
        (
            "program/subrosa.toml",
            "[package]\nname = \"program\"\n\n[deps]\nmath = { path = \"../vendor/math\" }\n\n\
             [test-deps]\nprogram = { artifact = \"cdylib\", target = \"thumbv7em-none-eabi\" }\n\n\
             [crates.program]\nkind = [\"cdylib\", \"lib\"]\n",
        ),
        ("program/src/lib.rs", ""),
    ]);
    vendored(&scratch, "vendor/math", "math", "wide = []\n", "");
    // Only the compiler of the vendor knows the target.
    let rustc = "opt/rust/bin/rustc";
    let script = fs::read_to_string(scratch.root.join(rustc)).unwrap();
    scratch.script(rustc, &format!("case \"$*\" in *{target}*) exit 1;; esac\n{script}"));
    vendor_toolchain(&mut scratch, "1.80.0");
    let request = |kind: CrateKind, target: Option<&str>, profile: &str| Request {
        packages: vec!["program".to_owned()],
        kinds: vec![kind],
        tests: kind == CrateKind::Test,
        target: target.map(str::to_owned),
        profile: profile.to_owned(),
        ..Request::default()
    };
    // Each unit with the channel of its compiler and its `opt-level`, and the profile of the plan.
    let compiled = |request: &Request| {
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::plan(runtime, &scratch.request(), request, Mode::Build).await);
        let planned = answer.result.unwrap();
        let names = planned.names.read();
        let units = &planned.units;
        let mut lines: Vec<String> = (units.units.iter())
            .map(|unit| {
                let of = |compiler: &&crate::toolchain::lower::Compiler| compiler.name == unit.compiler;
                let compiler = planned.actions.compilers.iter().find(of).unwrap();
                let channel = compiler.selection.channel.as_deref().unwrap_or("stable");
                let level = &units.codegen[unit.codegen.index()].opt_level;
                format!(
                    "{} {} {channel} {level}",
                    names.text(unit.krate),
                    names.text(unit.triple)
                )
            })
            .collect();
        lines.sort();
        (lines, names.text(units.profile).to_owned())
    };
    let program = [format!("math {target} vendor s"), format!("program {target} vendor s")];
    // A `dev` build optimizes a package that is no member. The doctests of the program need its library.
    for (profile, package, member) in [("dev", 1, 0), ("release", 3, 3)] {
        let (lines, named) = compiled(&request(CrateKind::Test, None, profile));
        let crates = [("math", package), ("program", member), ("program", member)];
        let mut expected = program.to_vec();
        expected.extend(crates.map(|(krate, level)| format!("{krate} {host} stable {level}")));
        expected.sort();
        assert_eq!((lines, named.as_str()), (expected, profile));
        let built = compiled(&request(CrateKind::Cdylib, Some(target), profile));
        assert_eq!(built, (program.to_vec(), "small".to_owned()));
    }
    let (tested, built) = (
        request(CrateKind::Test, None, "dev"),
        request(CrateKind::Cdylib, Some(target), "dev"),
    );
    assert_eq!(
        described(&scratch, &tested),
        [
            format!("math/math Lib Target {target} [] <- []"),
            format!("math/math Lib Target {host} [wide domain other.math] <- []"),
            format!("program/program Cdylib Target {target} [] <- [math=math]"),
            format!("program/program Lib Target {host} [] <- [math=math]"),
            format!("program/program Lib Target {host} test [] <- [math=math, file program=program]"),
        ]
    );
    let program = "program/program Cdylib";
    assert_eq!(unit_id(&scratch, &tested, program), unit_id(&scratch, &built, program));
    let viewed = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::declared(runtime, &scratch.request(), Some(target)).await);
    let platforms = viewed.result.unwrap().platforms.unwrap();
    let facts = [&platforms.host, &platforms.target].map(|facts| facts.has("target_os", Some("none")));
    assert_eq!(facts, [false, true]);
    scratch.write("subrosa.toml", &manifest(host, ""));
    let own = vec![format!("math {host} stable s"), format!("program {host} stable s")];
    for asked in [None, Some(host)] {
        let built = compiled(&request(CrateKind::Cdylib, asked, "dev"));
        assert_eq!(built, (own.clone(), "small".to_owned()));
    }
}

/// Contract: unit IDs contain neither absolute paths nor member directories.
/// Workspace copies with moved members therefore have equal IDs. Unchanged warm plans recompute nothing, start no
/// process, and leave state unchanged. Loaded units retain host/target roles, causes, build-script runs,
/// test-required binaries, and codegen settings. Changed input values (`PATH`) or stamps (a retimed manifest) cause
/// one state write. The next run neither writes state nor rereads inputs. A lock that moved in time runs again only
/// what reads it. A manifest whose time is in the future is racy, so each run reads it again, and none writes the
/// state for it. Catches IDs containing machine or member paths, unnecessary warm probes or derivations, and warm
/// state writes caused by old input values. Also catches lost values or stamps, saved racy stamps, and incomplete
/// encodings. Oracle: the cold plan and its state file.
#[cfg(unix)]
#[test]
fn unit_ids_hold_no_path_and_a_warm_plan_does_nothing() {
    use crate::{plan::Request, project::CrateKind};
    let (first, second) = (domain_fixture(""), domain_fixture("crates/"));
    let ids = |scratch: &Scratch| {
        let mut ids: Vec<B3> = plan(scratch, &Request::default())
            .into_iter()
            .map(|(_, id, _)| id)
            .collect();
        ids.sort_by_key(|id| *id.as_bytes());
        ids
    };
    assert_eq!(ids(&first), ids(&second));
    let one = Request {
        packages: vec!["a".to_owned()],
        kinds: vec![CrateKind::Lib, CrateKind::Bin, CrateKind::Test],
        ..Request::default()
    };
    let full = Request {
        kinds: vec![CrateKind::Lib, CrateKind::Bin],
        features: crate::plan::Listed::new(vec!["app/full".to_owned()]),
        target: Some("thumbv7em-none-eabi".to_owned()),
        ..Request::default()
    };
    let state = |scratch: &Scratch| -> Vec<(PathBuf, Vec<u8>)> {
        let mut files: Vec<PathBuf> = (fs::read_dir(scratch.root.join("store/state")).unwrap())
            .flat_map(|workspace| fs::read_dir(workspace.unwrap().path()).unwrap())
            .map(|entry| entry.unwrap().path())
            .collect();
        files.sort();
        files
            .into_iter()
            .map(|file| (file.clone(), fs::read(file).unwrap()))
            .collect()
    };
    let machine = "Machine(toolchains.stable)";
    let set = "Overrides(R)";
    let lock = "Written(R/subrosa.lock)";
    for (mut scratch, request, unstamped) in [
        (first, one, vec![machine, set, lock]),
        (
            roles_fixture(),
            full,
            vec!["Machine(generated-paths)", machine, set, lock],
        ),
    ] {
        settle(&scratch);
        // The lock write leaves the listing of the root racy for one run, so its time moves back, as for `subrosa.toml`.
        let older = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        fs::File::open(&scratch.root).unwrap().set_modified(older).unwrap();
        let cold = plan(&scratch, &request);
        let rustc = scratch.root.join("opt/rust/bin/rustc");
        let (before, saved) = (runs(&rustc), state(&scratch));
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::plan(runtime, &scratch.request(), &request, Mode::Build).await);
        answer.result.unwrap();
        assert_eq!((answer.run.recomputed, runs(&rustc)), (Vec::<String>::new(), before));
        assert_eq!(
            state(&scratch),
            saved,
            "a warm plan that changed nothing wrote the state"
        );
        // A warm lock reads `Locked` from the state, so nothing computes again.
        let locked = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::lock(runtime, &scratch.request()).await);
        assert_eq!(locked.run.recomputed, Vec::<String>::new());
        assert_eq!(plan(&scratch, &request), cold);
        // An input that gives a new value is kept: the machine key names the same sysroot with a `/` at its end.
        let toolchain = (scratch.set.iter_mut()).find(|(key, _)| key == "toolchains.stable");
        toolchain.unwrap().1.push('/');
        assert_eq!(plan(&scratch, &request), cold);
        let kept = state(&scratch);
        assert_ne!(kept, saved, "a run that changed the machine key kept no state");
        assert_eq!(plan(&scratch, &request), cold);
        assert_eq!(
            state(&scratch),
            kept,
            "a run after the kept machine key wrote the state"
        );
        // A manifest that moved in time with its bytes is read once, and its new stamp is kept.
        let manifest = fs::File::open(scratch.root.join("subrosa.toml")).unwrap();
        let older = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
        manifest.set_modified(older).unwrap();
        tick();
        let reread = |scratch: &Scratch| {
            let answer = rt::Runtime::new()
                .unwrap()
                .run(async |runtime| super::plan(runtime, &scratch.request(), &request, Mode::Build).await);
            scratch.normalize(answer.run.reread)
        };
        // The toolchain, the generated source policy, the keys of `--set`, and the lock stat have no stamp.
        let mut changed = vec!["FileDigest(R/subrosa.toml)"];
        changed.extend_from_slice(&unstamped);
        assert_eq!(reread(&scratch), changed);
        assert_eq!(reread(&scratch), unstamped, "a run read a kept stamp again");
        // Changed lock bytes and timestamps rerun readers `Selected` and `Replayed`. The latter replays using the
        // stored request.
        fs::File::open(scratch.root.join("subrosa.lock"))
            .unwrap()
            .set_modified(older)
            .unwrap();
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::plan(runtime, &scratch.request(), &request, Mode::Build).await);
        let kinds: Vec<String> = (scratch.normalize(answer.run.recomputed).iter())
            .map(|query| query.split('(').next().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(kinds, ["Replayed", "Selected"]);
        // A manifest whose time is in the future is racy in each run, which reads it again and saves no state for it.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        manifest.set_modified(later).unwrap();
        tick();
        let kept = state(&scratch);
        for _ in 0..2 {
            assert_eq!(reread(&scratch), changed);
        }
        assert_eq!(state(&scratch), kept, "a run saved a stamp that is still racy");
    }
}

/// Contract: a lock holds the decision of each requirement of a member. A requirement that matches two buckets keeps
/// the bucket that the lock binds for it, also when a later resolve brings a higher bucket of its package for another
/// edge. `sr update` of the package frees the requirement, which then takes the bucket that the solution holds. Catches
/// a resolve that reads the versions of the lock alone: it moves the requirement to the new bucket with no `sr update`,
/// so the member builds with another major version. Also catches an `sr update` that keeps the edge. The file names a
/// binding of a member only where its requirement matches two records. Oracle: the requirements below, by hand:
/// `leaf 1.0.0` is the one version at the first resolve, and `mid` then needs `leaf 2`.
#[cfg(unix)]
#[test]
fn a_requirement_of_a_member_keeps_its_bucket() {
    let manifest = |deps: &str| format!("[package]\nname = \"app\"\n\n[deps]\nleaf = \">=1, <3\"\n{deps}");
    let mut scratch = Scratch::new(&[("subrosa.toml", &manifest("")), ("src/lib.rs", "")]);
    let line = |name: &str, version: &str, deps: &str, digit: char| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            digit.to_string().repeat(64)
        )
    };
    let leaf = r#"{"name":"leaf","req":"^2","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    scratch.write("index/config.json", "{}");
    scratch.write("index/le/af/leaf", &line("leaf", "1.0.0", "", '1'));
    let index = scratch.root.join("index").display().to_string();
    scratch.set.push(("index".to_owned(), index));
    // Each record of the lock with its edges, then the records that the member binds.
    let locked = |scratch: &Scratch| {
        let bytes = fs::read(scratch.root.join("subrosa.lock")).unwrap();
        let Ok(crate::format::lock::Read::One(lock)) = crate::format::lock::read(&bytes) else {
            panic!("the lock does not read");
        };
        let records: Vec<String> = (lock.packages.iter())
            .map(|package| format!("{} {} [{}]", package.identity, package.version, package.deps.join(", ")))
            .collect();
        (records, lock.members[0].deps.clone())
    };
    settle(&scratch);
    assert_eq!(locked(&scratch), (vec!["leaf 1 1.0.0 []".to_owned()], Vec::new()));
    scratch.write(
        "index/le/af/leaf",
        &(line("leaf", "1.0.0", "", '1') + &line("leaf", "2.0.0", "", '2')),
    );
    scratch.write("index/3/m/mid", &line("mid", "1.0.0", leaf, '3'));
    scratch.write("subrosa.toml", &manifest("mid = \"1\"\n"));
    settle(&scratch);
    let both = ["leaf 1 1.0.0 []", "leaf 2 2.0.0 []", "mid 1 1.0.0 [leaf 2]"].map(str::to_owned);
    assert_eq!(locked(&scratch), (both.to_vec(), vec!["leaf 1".to_owned()]));
    let update = crate::resolve::Update {
        tool: false,
        names: vec!["leaf".to_owned()],
        precise: None,
    };
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::update(runtime, &scratch.request(), &update).await);
    answer.result.unwrap();
    let one = ["leaf 2 2.0.0 []", "mid 1 1.0.0 [leaf 2]"].map(str::to_owned);
    assert_eq!(locked(&scratch), (one.to_vec(), Vec::new()));
}

/// Contract: records list applicable targets when they cover only part of the declared target
/// set. Every reaching requirement and edge contributes targets. An edge condition never narrows them, because an
/// index states no crate kinds. A requirement whose condition holds on no declared target is an input
/// and binds nothing. Catches target-only records without `targets`, lines truncated at the first edge, unions
/// retaining one path, and narrowing edge conditions. Oracle: the fixture, traced by hand.
#[cfg(unix)]
#[test]
fn a_record_lists_the_declared_targets_where_it_applies() {
    let manifest = concat!(
        "[package]\nname = \"app\"\n\n[toolchain]\ntargets = [\"thumbv7em-none-eabi\", \"x86_64-unknown-test\"]\n\n",
        "[deps]\nalpha = \"1\"\nbeta = { version = \"1\", when = \"cfg(unix)\" }\n",
        "zeta = { version = \"1\", when = \"cfg(windows)\" }\n",
    );
    let mut scratch = planning(&[("subrosa.toml", manifest), ("src/lib.rs", "")]);
    // Each version is 1.0.0 with the checksum `a…a<digit>`, and each edge takes `^1`.
    let line = |name: &str, deps: &[(&str, &str)], digit: char| {
        let edge = |(dep, target): &(&str, &str)| {
            format!(
                "{{\"name\":\"{dep}\",\"req\":\"^1\",\"features\":[],\"optional\":false,\"default_features\":true,\
                 \"target\":{target},\"kind\":\"normal\"}}"
            )
        };
        let deps: Vec<String> = deps.iter().map(edge).collect();
        let checksum = format!("{}{digit}", "a".repeat(63));
        let deps = deps.join(",");
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"1.0.0\",\"deps\":[{deps}],\"cksum\":\"{checksum}\",\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n"
        )
    };
    let windows = "\"cfg(windows)\"";
    scratch.write("index/config.json", "{}");
    scratch.write("index/al/ph/alpha", &line("alpha", &[("gamma", windows)], '1'));
    scratch.write(
        "index/be/ta/beta",
        &line("beta", &[("delta", "null"), ("gamma", "null")], '2'),
    );
    scratch.write("index/de/lt/delta", &line("delta", &[("epsilon", "null")], '3'));
    scratch.write("index/ep/si/epsilon", &line("epsilon", &[], '4'));
    scratch.write("index/ga/mm/gamma", &line("gamma", &[], '5'));
    scratch.write("index/ze/ta/zeta", &line("zeta", &[], '6'));
    let index = scratch.root.join("index").display().to_string();
    scratch.set.push(("index".to_owned(), index));
    settle(&scratch);
    let record = |name: &str, digit: char, rest: &str| {
        let checksum = format!("{}{digit}", "a".repeat(63));
        format!("\n[package.\"{name} 1\"]\nversion = \"1.0.0\"\nsha256 = \"{checksum}\"\n{rest}")
    };
    let unix = "targets = [\n \"x86_64-unknown-test\",\n]\n";
    let expected = [
        concat!(
            "version = \"1.0\"\n\n[options]\nduplicates = \"deny-public\"\nmin-publish-age = \"1 week\"\n",
            "targets = [\"thumbv7em-none-eabi\", \"x86_64-unknown-test\"]\n\n[member.app]\ndir = \"\"\nrequires.deps = [\n",
            " { key = \"deps.alpha\", version = \"^1\" },\n",
            " { key = \"deps.beta\", version = \"^1\", when = \"cfg(unix)\" },\n",
            " { key = \"deps.zeta\", version = \"^1\", when = \"cfg(windows)\" },\n",
            "]\n",
        )
        .to_owned(),
        record("alpha", '1', "deps = [\n \"gamma\",\n]\n"),
        record("beta", '2', &format!("{unix}deps = [\n \"delta\",\n \"gamma\",\n]\n")),
        record("delta", '3', &format!("{unix}deps = [\n \"epsilon\",\n]\n")),
        record("epsilon", '4', unix),
        record("gamma", '5', ""),
    ];
    assert_eq!(
        fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap(),
        expected.concat()
    );
}

/// A package of an index fixture: its name, and each version, oldest first, with each edge as a name and a requirement.
#[cfg(unix)]
type Published = (&'static str, Vec<(&'static str, Vec<(&'static str, &'static str)>)>);

/// The order/update fixture project. Requires `web`, `json`, and `cli`, with an `index` key and index
/// packages.
#[cfg(unix)]
fn properties() -> (Scratch, Vec<Published>) {
    let manifest = "[package]\nname = \"app\"\n\n[deps]\nweb = \"1\"\njson = \"1\"\ncli = \"2\"\n";
    let mut scratch = Scratch::new(&[
        ("subrosa.toml", manifest),
        ("src/lib.rs", ""),
        ("index/config.json", "{}"),
    ]);
    let index = scratch.root.join("index").display().to_string();
    scratch.set.push(("index".to_owned(), index));
    let packages = vec![
        (
            "web",
            vec![
                ("1.0.0", vec![("json", "^1"), ("log", "^0.4"), ("util", "^1")]),
                (
                    "1.1.0",
                    vec![("json", "^1.1"), ("log", "^0.4"), ("util", "^1"), ("mime", "^0.3")],
                ),
            ],
        ),
        (
            "json",
            vec![
                ("1.0.0", vec![("util", "^1")]),
                ("1.1.0", vec![("util", "^1")]),
                ("1.2.0", vec![("util", "^1.1"), ("log", "^0.4")]),
            ],
        ),
        ("log", vec![("0.4.0", vec![]), ("0.4.1", vec![])]),
        ("util", vec![("1.0.0", vec![]), ("1.1.0", vec![])]),
        ("mime", vec![("0.3.0", vec![("log", "^0.4")])]),
        (
            "cli",
            vec![("2.0.0", vec![("util", "^1"), ("json", "^1"), ("log", "^0.4")])],
        ),
    ];
    (scratch, packages)
}

/// Writes package indexes in `scratch`. `mix` determines line order and each line's edge order.
#[cfg(unix)]
fn publish(scratch: &Scratch, packages: &[Published], mix: &mut crate::resolve::tests::Mix) {
    for (name, versions) in packages {
        let mut lines: Vec<String> = (versions.iter())
            .map(|(version, edges)| {
                let mut edges: Vec<String> = (edges.iter())
                    .map(|(dep, req)| {
                        format!(
                            "{{\"name\":\"{dep}\",\"req\":\"{req}\",\"features\":[],\"optional\":false,\
                             \"default_features\":true,\"target\":null,\"kind\":\"normal\"}}"
                        )
                    })
                    .collect();
                for at in (1..edges.len()).rev() {
                    edges.swap(at, mix.below(at + 1));
                }
                // Each version has a checksum of its own: its digits, padded.
                format!(
                    "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[{}],\"cksum\":\"{:0>64}\",\
                     \"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
                    edges.join(","),
                    version.replace('.', "")
                )
            })
            .collect();
        for at in (1..lines.len()).rev() {
            lines.swap(at, mix.below(at + 1));
        }
        scratch.write(&format!("index/{}", crate::format::index::path(name)), &lines.concat());
    }
}

/// Contract: index order does not change lock bytes. Each of 100 seeded line/edge orders
/// produces the same subrosa.lock from a fresh store. Catches a record, an edge list, or a binding written in the order of
/// a response. Oracle: the property itself, as in the metamorphic properties of the resolver.
#[cfg(unix)]
#[test]
fn lock_bytes_hold_under_each_order_of_the_index() {
    let (scratch, packages) = properties();
    let mut first: Option<String> = None;
    for order in 0..100 {
        publish(&scratch, &packages, &mut crate::resolve::tests::Mix(order));
        fs::remove_file(scratch.root.join("subrosa.lock")).unwrap_or_default();
        fs::remove_dir_all(scratch.root.join("store")).unwrap_or_default();
        settle(&scratch);
        let bytes = fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap();
        match &first {
            None => first = Some(bytes),
            Some(first) => assert_eq!(&bytes, first, "order {order}"),
        }
    }
    assert!(first.is_some_and(|lock| lock.contains("[package.\"web 1\"]\nversion = \"1.1.0\"")));
}

/// Contract: `sr update X` moves only `X` and its forced consequences. For each package of the
/// lock, a new patch release with the edges of its newest version moves that package alone. A new `web` whose edge
/// needs a newer `json` moves `web` and `json`, and keeps `util`, whose newer release nothing needs. Catches an update
/// that drops the preferences of another package, and one that keeps a version that the new edge forbids. Oracle: the
/// fixture, traced by hand.
#[cfg(unix)]
#[test]
fn an_update_moves_only_its_package_and_forced_versions() {
    let (scratch, base) = properties();
    let mix = || crate::resolve::tests::Mix(0);
    publish(&scratch, &base, &mut mix());
    settle(&scratch);
    let locked = fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap();
    let update = |packages: &[Published], name: &str| -> Vec<String> {
        publish(&scratch, packages, &mut mix());
        scratch.write("subrosa.lock", &locked);
        let update = crate::resolve::Update {
            tool: false,
            names: vec![name.to_owned()],
            precise: None,
        };
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::update(runtime, &scratch.request(), &update).await);
        let locks = answer.result.unwrap();
        (locks.report.resolved.iter().flat_map(|resolved| &resolved.moves))
            .map(|moved| {
                let version = |version: &Option<crate::format::semver::Version>| {
                    version.as_ref().map_or_else(String::new, ToString::to_string)
                };
                format!("{} {} {}", moved.identity, version(&moved.from), version(&moved.to))
            })
            .collect()
    };
    let next = [
        ("web", "1.1.1"),
        ("json", "1.2.1"),
        ("log", "0.4.2"),
        ("util", "1.1.1"),
        ("mime", "0.3.1"),
        ("cli", "2.0.1"),
    ];
    for (at, (name, version)) in next.into_iter().enumerate() {
        let mut packages = base.clone();
        let (newest, edges) = packages[at].1.last().cloned().unwrap();
        packages[at].1.push((version, edges));
        let bucket = crate::format::semver::Version::parse(version).unwrap().compat_bucket();
        assert_eq!(update(&packages, name), [format!("{name} {bucket} {newest} {version}")]);
    }
    let mut packages = base.clone();
    let web = vec![("json", "^1.3"), ("log", "^0.4"), ("util", "^1"), ("mime", "^0.3")];
    packages[0].1.push(("1.2.0", web));
    packages[1].1.push(("1.3.0", vec![("util", "^1.1"), ("log", "^0.4")]));
    packages[3].1.push(("1.2.0", vec![]));
    assert_eq!(update(&packages, "web"), ["json 1 1.2.0 1.3.0", "web 1 1.1.0 1.2.0"]);
}

/// Contract: separate record bumps merge without conflicts, including adjacent records. The merged
/// lock contains both bumps. Catches a lock line that holds a version of another record, and a header line that
/// changes with a value. Oracle: `git merge-file`, an independent merge.
#[cfg(unix)]
#[test]
fn locks_of_two_branches_merge_with_git() {
    let (scratch, mut packages) = properties();
    publish(&scratch, &packages, &mut crate::resolve::tests::Mix(0));
    settle(&scratch);
    let base = fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap();
    // `json 1` and `log 0.4` are adjacent records, and each takes a newer version.
    let json = packages[1].1.last().cloned().unwrap().1;
    packages[1].1.push(("1.2.1", json));
    packages[2].1.push(("0.4.2", vec![]));
    publish(&scratch, &packages, &mut crate::resolve::tests::Mix(0));
    let update = |from: &str, name: &str| {
        scratch.write("subrosa.lock", from);
        let update = crate::resolve::Update {
            tool: false,
            names: vec![name.to_owned()],
            precise: None,
        };
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::update(runtime, &scratch.request(), &update).await);
        answer.result.unwrap();
        fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap()
    };
    let (ours, theirs) = (update(&base, "json"), update(&base, "log"));
    let both = update(&ours, "log");
    assert!(
        ours != base && theirs != base && both != ours,
        "each update moves its record"
    );
    for (name, text) in [("ours", &ours), ("base", &base), ("theirs", &theirs)] {
        scratch.write(&format!("merge/{name}"), text);
    }
    let merged = std::process::Command::new("git")
        .args(["merge-file", "-p", "ours", "base", "theirs"])
        .current_dir(scratch.root.join("merge"))
        .output()
        .unwrap();
    assert_eq!(
        (merged.status.code(), String::from_utf8(merged.stdout).unwrap()),
        (Some(0), both)
    );
}

/// Contract: git can merge two locks cleanly into records that no resolve
/// chose together, while the inputs still equal the manifests. One branch moves `json` to 1.2.0, which requires `util
/// ^1.1`, and the other moves `util` to 1.0.0, which `json` 1.1.0 takes, and `log` to 0.4.0. The store has not checked
/// the merged bytes, so a resolve with their versions first runs. Under `--locked` it fails with SR6016, which names
/// the edge of the record of the lock. The `util 1.1.0` of the resolve requires `log ^0.4.1`, and the lock holds no
/// such record, so no note names it. Without `--locked`, the lock resolves, and `--locked` holds on a store that has
/// checked no lock. Catches a merged lock that replays with no check, a check that fails a lock whose records solve
/// together, and a note of a record that the lock does not hold. Oracle: the fixture, whose edges are written above,
/// and `git merge-file`.
#[cfg(unix)]
#[test]
fn a_clean_merge_into_records_that_no_resolve_chose_resolves() {
    let (scratch, mut packages) = properties();
    let util = packages.iter_mut().find(|(name, _)| *name == "util").unwrap();
    util.1[1].1.push(("log", "^0.4.1"));
    publish(&scratch, &packages, &mut crate::resolve::tests::Mix(0));
    let update = |from: &str, name: &str, precise: Option<&str>| {
        scratch.write("subrosa.lock", from);
        let update = crate::resolve::Update {
            tool: false,
            names: vec![name.to_owned()],
            precise: precise.map(|version| {
                crate::resolve::Precise::Version(crate::format::semver::Version::parse(version).unwrap())
            }),
        };
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::update(runtime, &scratch.request(), &update).await);
        answer.result.unwrap();
        fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap()
    };
    settle(&scratch);
    let locked = fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap();
    let base = update(&locked, "json", Some("1.1.0"));
    let theirs = update(&update(&base, "util", Some("1.0.0")), "log", Some("0.4.0"));
    let ours = update(&base, "json", None);
    for (name, text) in [("ours", &ours), ("base", &base), ("theirs", &theirs)] {
        scratch.write(&format!("merge/{name}"), text);
    }
    let merged = std::process::Command::new("git")
        .args(["merge-file", "-p", "ours", "base", "theirs"])
        .current_dir(scratch.root.join("merge"))
        .output()
        .unwrap();
    assert_eq!(merged.status.code(), Some(0));
    scratch.write("subrosa.lock", &String::from_utf8(merged.stdout).unwrap());
    // A second store has checked no lock and keeps no state.
    let mut other = scratch.set.clone();
    other[0].1 = scratch.root.join("other").display().to_string();
    let lock = |locked: bool, set: &[(String, String)]| {
        let request = Request {
            locked,
            set,
            ..scratch.request()
        };
        rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::lock(runtime, &request).await)
            .result
    };
    let refused = lock(true, &scratch.set).unwrap_err();
    let edge = "`json 1.2.0` requires `util ^1.1`, and `subrosa.lock` holds `util 1.0.0`";
    assert_eq!(
        (refused.len(), refused[0].code, refused[0].notes.as_slice()),
        (1, "SR6016", [edge.to_owned()].as_slice())
    );
    lock(false, &scratch.set).unwrap();
    lock(true, &other).unwrap();
}

/// Contract: one workspace's stored record serves another with the same answer as parsing. Different name-interning
/// orders do not change it. The optional edges of a version sort by the symbols of their names, and the symbols differ
/// in each run. Catches stored optional edges retaining the writer's symbol order, which can select other dependencies
/// or no edges. Also catches two-byte names read from incorrect paths. Oracle: the fixture and the sparse layout of the
/// fixture registry, traced by hand.
#[cfg(unix)]
#[test]
fn an_index_record_serves_a_run_that_interns_in_another_order() {
    let edge = |dep: &str| {
        format!(
            "{{\"name\":\"{dep}\",\"req\":\"^1\",\"features\":[],\"optional\":true,\"default_features\":true,\
             \"target\":null,\"kind\":\"normal\"}}"
        )
    };
    let line = |name: &str, deps: &[String], features: &str| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"1.0.0\",\"deps\":[{}],\"features\":{features},\"cksum\":\"{}\",\
             \"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            deps.join(","),
            "a".repeat(64)
        )
    };
    // `web` turns on its optional `b` alone. The first workspace reads `web` first, so `a` takes the lower symbol.
    let web = "web = { version = \"1\", features = [\"use-b\"] }\n";
    let manifest = |name: &str, deps: &str| format!("[package]\nname = \"{name}\"\n\n[deps]\n{deps}");
    let mut first = Scratch::new(&[("subrosa.toml", &manifest("one", web)), ("src/lib.rs", "")]);
    first.write("index/config.json", "{}");
    first.write(
        "index/3/w/web",
        &line("web", &[edge("a"), edge("b")], "{\"use-b\":[\"dep:b\"]}"),
    );
    first.write("index/1/a", &line("a", &[], "{}"));
    first.write("index/1/b", &line("b", &[], "{}"));
    first.write("index/2/ot", &line("ot", &[edge("b")], "{}"));
    let index = ("index".to_owned(), first.root.join("index").display().to_string());
    first.set.push(index.clone());
    settle(&first);
    // The second workspace reads `ot` first, so `b` takes the lower symbol before the record of `web` decodes. A name of
    // two bytes is at `2/<name>`.
    let mut second = Scratch::new(&[
        ("subrosa.toml", &manifest("two", &format!("ot = \"1\"\n{web}"))),
        ("src/lib.rs", ""),
    ]);
    second.set[0] = first.set[0].clone();
    second.set.push(index);
    settle(&second);
    let lock = fs::read_to_string(second.root.join("subrosa.lock")).unwrap();
    let records: Vec<&str> = lock.lines().filter(|line| line.starts_with("[package.")).collect();
    assert_eq!(
        records,
        ["[package.\"b 1\"]", "[package.\"ot 1\"]", "[package.\"web 1\"]"]
    );
}

/// Contract: after domain resolution, missing registry trees report SR4001
/// once per dependency. Multiple reaching contexts do not duplicate reports. Errors use locked names
/// and versions. Third-party domain-context errors join request errors. A cycle of units is SR4002, with each crate
/// on it. An unknown member or profile, a feature that no root package declares, and a member with no library to link
/// are SR4003. A feature that a dependency does not declare fails the resolve first. Passing an
/// undeclared cfg to an external package without a build script reports SR1014. A package with a build script waits
/// for its run. Catches accepted problems, repeated or omitted lines, incorrect diagnostic codes, reported declared
/// cfgs, and build scripts unable to declare cfgs. Oracle: the fixtures, read by hand.
#[cfg(unix)]
#[test]
fn planning_errors_are_coded() {
    use crate::{plan::Request, project::CrateKind};
    let scratch = planning(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"x\", \"w\", \"z\"]\n"),
        (
            "x/subrosa.toml",
            "[package]\nname = \"x\"\n\n[deps]\nw = true\nreg = \"1\"\n\
             n = { path = \"../vendor/n\", cfg = [\"slow\", \"fast\"] }\n\
             s = { path = \"../vendor/s\", cfg = [\"slow\"] }\n",
        ),
        ("x/src/lib.rs", ""),
        ("w/subrosa.toml", "[package]\nname = \"w\"\n"),
        ("w/src/main.rs", ""),
        ("z/subrosa.toml", "[package]\nname = \"z\"\n\n[deps]\nother = \"2\"\n"),
        ("z/src/lib.rs", ""),
    ]);
    vendored(
        &scratch,
        "vendor/n",
        "n",
        "real = []\n",
        "\n[lints.rust]\nunexpected_cfgs = { level = \"warn\", check-cfg = ['cfg(fast)'] }\n",
    );
    vendored(&scratch, "vendor/s", "s", "", "");
    scratch.write("vendor/s/build.rs", "fn main() {}\n");
    // The lock of the domain resolves first, so the registry requirements have an index.
    let line = |name: &str, version: &str| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            "a".repeat(64)
        )
    };
    scratch.write("index/config.json", "{}");
    scratch.write("index/3/r/reg", &line("reg", "1.0.0"));
    scratch.write("index/ot/he/other", &line("other", "2.0.0"));
    let mut scratch = scratch;
    scratch
        .set
        .push(("index".to_owned(), scratch.root.join("index").display().to_string()));
    let request = Request {
        packages: vec!["x".to_owned(), "zz".to_owned()],
        kinds: vec![CrateKind::Lib, CrateKind::Test],
        features: crate::plan::Listed::new(vec!["nope2".to_owned()]),
        ..Request::default()
    };
    let missing = |package: &str| ("SR4001", format!("the source of `{package}` is not in the store"));
    assert_eq!(
        errors(&scratch, &request),
        [
            ("SR1014", "`n` declares no cfg `slow`".to_owned()),
            missing("other 2.0.0"),
            missing("reg 1.0.0"),
            ("SR4003", "`w` has no library to link".to_owned()),
            ("SR4003", "no member is named `zz`".to_owned()),
            ("SR4003", "no root package declares the feature `nope2`".to_owned()),
        ]
    );
    let cycle = planning(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"p\", \"q\"]\n"),
        ("p/subrosa.toml", "[package]\nname = \"p\"\n\n[deps]\nq = true\n"),
        ("p/src/lib.rs", ""),
        ("q/subrosa.toml", "[package]\nname = \"q\"\n\n[deps]\np = true\n"),
        ("q/src/lib.rs", ""),
    ]);
    assert_eq!(
        errors(&cycle, &Request::default()),
        [("SR4002", "the inputs of units form a cycle: `p` → `q`".to_owned())]
    );
    let mixed = planning(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"p\", \"q\"]\n"),
        (
            "p/subrosa.toml",
            "[package]\nname = \"p\"\n\n[deps]\nq = { artifact = \"cdylib\", target = \"host\" }\n",
        ),
        ("p/src/main.rs", ""),
        (
            "q/subrosa.toml",
            "[package]\nname = \"q\"\n\n[crates.q]\nkind = \"cdylib\"\n\n\
             [deps]\np = { artifact = \"bin\", target = \"thumbv7em-none-eabi\" }\n",
        ),
        ("q/src/lib.rs", ""),
    ]);
    let units = "`q` for `x86_64-unknown-test` → `p` for `thumbv7em-none-eabi`";
    assert_eq!(
        errors(&mixed, &Request::default()),
        [("SR4002", format!("the inputs of units form a cycle: {units}"))]
    );
    let unknown = Request {
        profile: "fast".to_owned(),
        ..Request::default()
    };
    assert_eq!(
        errors(&cycle, &unknown),
        [("SR4003", "no profile is named `fast`".to_owned())]
    );
}

/// Contract: targets outside `[toolchain] targets` report SR4005 with the key and target.
/// Includes default host targets and artifact-entry targets. A declared target plans, and the host role stays open.
/// `target = "target"` of a build dependency of a `Cargo.toml` names the target of the build. Its
/// artifact builds for that target, and the set holds it. Catches a plan for an undeclared target, whose lock can
/// lack its requirements, and an artifact entry that escapes the set. Catches `target = "target"` read as a target
/// name, or as the host. Oracle: the fixture, read by hand.
#[cfg(unix)]
#[test]
fn a_plan_for_an_undeclared_target_is_ts4005() {
    use crate::plan::Request as Plan;
    let manifest = "[package]\nname = \"app\"\n\n[deps]\nmid = { path = \"vendor/mid\" }\n\n\
                    [toolchain]\ntargets = [\"thumbv7em-none-eabi\"]\n";
    let scratch = planning(&[("subrosa.toml", manifest), ("src/lib.rs", "")]);
    let artifact = "\n[build-dependencies]\ngen = { path = \"../gen\", artifact = \"bin\", target = \"target\" }\n";
    vendored(&scratch, "vendor/mid", "mid", "", artifact);
    scratch.write("vendor/mid/build.rs", "");
    let package = "[package]\nname = \"gen\"\nversion = \"1.0.0\"\nedition = \"2021\"\n";
    scratch.write("vendor/gen/Cargo.toml", package);
    scratch.write("vendor/gen/src/main.rs", "");
    suffixed(&scratch, "");
    let undeclared = |target: &str| ("SR4005", format!("`{target}` is not in `[toolchain] targets`"));
    assert_eq!(errors(&scratch, &Plan::default()), [undeclared("x86_64-unknown-test")]);
    let thumb = Plan {
        target: Some("thumbv7em-none-eabi".to_owned()),
        ..Plan::default()
    };
    let target = "thumbv7em-none-eabi";
    assert_eq!(
        described(&scratch, &thumb),
        [
            format!("app/app Lib Target {target} [] <- [mid=mid]"),
            format!("gen/gen Bin Target {target} [] <- []"),
            "mid/build-script-build Build Host x86_64-unknown-test [] <- [file gen=gen]".to_owned(),
            format!("mid/mid Lib Target {target} [] <- [run]"),
        ]
    );
    scratch.write(
        "subrosa.toml",
        &format!(
            "{manifest}\n[crates.web]\nkind = \"cdylib\"\npath = \"web.rs\"\n\n[crates.app.deps]\n\
             web = {{ artifact = \"cdylib\", target = \"x86_64-unknown-test\" }}\n"
        ),
    );
    scratch.write("web.rs", "");
    assert_eq!(errors(&scratch, &thumb), [undeclared("x86_64-unknown-test")]);
}

/// Contract: plans check read lock edges against stored manifests. They read no
/// index. Each edge must bind an accepted record. Packages must have distinct `links` values. Trees cannot require
/// Rust newer than the build toolchain, and the release of that toolchain is no contradiction. Over new bytes, the
/// duplicate policy holds over the records. Under `--locked`
/// a broken lock is SR6016, which names each fact. Otherwise, resolution and planning repeat. Equal returned lock
/// records produce SR4007 because the manifest and index disagree. Catches plans trusting merged locks, checks
/// reading indexes, and relocks retaining stale run locks because renew stales only direct readers. Also catches
/// looping or accepted disagreements. Catches a tree refused for the release of the build toolchain. A warm plan
/// computes nothing, and a plan of another request computes only its own queries. Catches units or domain sets of
/// trees whose state encoding does not decode. A prerelease that `--precise` pins takes an edge that takes its
/// release, and the prerelease takes no such edge without its pin. An edge binds the newest record that it takes.
/// Catches a lost pin, a prerelease taken with no pin, and an edge bound to an older record than the solver chose.
/// The toolchain of a `[target]` entry does not bound the lock, so a tree that needs a newer Rust is SR4020. Catches a
/// compile error in its place, and a lock that resolves again for it.
/// Oracle, calculated from the fixture: `mid 1.1.0` requires `leaf ^2`. Only `leaf 2.0.0` satisfies it. The walk
/// reads `app` edges before `mid` edges. SemVer gives `^2` no prerelease.
#[cfg(unix)]
#[test]
fn a_plan_checks_each_edge_that_it_reads() {
    use crate::plan::Request as Plan;
    let lock = |commit: &str| {
        format!(
            "version = \"1.0\"\n\n[toolchain.build]\nchannel = \"1.94\"\nrelease = \"1.94.1\"\ndate = \"2026-03-26\"\n\
             commit = \"{commit}\"\nmanifest = \"sha256:{}\"\n",
            "c".repeat(64)
        )
    };
    let root = "[package]\nname = \"app\"\n\n[deps]\nmid = \"1\"\nside = \"1\"\n\n[policy]\nduplicates = \"deny\"\n\n\
                [toolchain]\nchannel = \"1.94\"\n";
    let mut scratch = Scratch::new(&[
        ("subrosa.toml", root),
        ("src/lib.rs", ""),
        ("subrosa.lock", &lock(COMMIT)),
    ]);
    let toolchain = "opt/1.94.1";
    scratch.toolchain(toolchain, "1.94.1", "");
    let local = scratch.root.join(toolchain).display().to_string();
    scratch.set.push(("toolchains.1.94.1".to_owned(), local));
    scratch.write(
        &format!("{toolchain}/bin/rustc.x86_64-unknown-test"),
        "target_family=\"unix\"\nunix\n",
    );
    let line = |name: &str, version: &str, deps: &str, digit: char| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            digit.to_string().repeat(64)
        )
    };
    let leaf = r#"{"name":"leaf","req":"^2","features":[],"optional":false,"default_features":true,"target":null,"kind":"normal"}"#;
    scratch.write("index/config.json", "{}");
    scratch.write(
        "index/le/af/leaf",
        &(line("leaf", "1.0.0", "", '1') + &line("leaf", "2.0.0", "", '2')),
    );
    scratch.write("index/3/m/mid", &line("mid", "1.1.0", leaf, '3'));
    scratch.write("index/si/de/side", &line("side", "1.0.0", "", '4'));
    scratch
        .set
        .push(("index".to_owned(), scratch.root.join("index").display().to_string()));
    let tree = |name: &str, version: &str, digit: char, manifest: &str| {
        let dir = format!("store/src-v1/{name}-{version}-{}", digit.to_string().repeat(32));
        let head = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n");
        scratch.write(&format!("{dir}/Cargo.toml"), &(head + manifest));
        scratch.write(&format!("{dir}/src/lib.rs"), "");
    };
    tree("leaf", "2.0.0", '2', "");
    tree("mid", "1.1.0", '3', "\n[dependencies]\nleaf = \"2\"\n");
    tree("side", "1.0.0", '4', "");
    settle(&scratch);
    let clean = fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap();
    let plan = |scratch: &Scratch, locked: bool| {
        let request = Request {
            locked,
            ..scratch.request()
        };
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::plan(runtime, &request, &Plan::default(), Mode::Build).await);
        answer.result.map(drop).map_err(|errors| {
            let error = |error: &Diagnostic| (error.code, error.message.clone(), error.notes.clone());
            errors.iter().map(error).collect::<Vec<_>>()
        })
    };
    plan(&scratch, true).unwrap();
    // A warm plan takes its units, which name trees of the store, from the state file. A plan of another request takes
    // the domain sets of those trees from there, so only the queries of that request compute.
    let computed = |plan: &Plan| {
        let request = Request {
            locked: true,
            ..scratch.request()
        };
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::plan(runtime, &request, plan, Mode::Build).await);
        answer.result.unwrap();
        let mut kinds: Vec<String> = (answer.run.recomputed.iter())
            .map(|query| query.split('(').next().unwrap_or_default().to_owned())
            .collect();
        kinds.sort();
        kinds
    };
    assert_eq!(computed(&Plan::default()), Vec::<String>::new());
    let library = Plan {
        kinds: vec![crate::project::CrateKind::Lib],
        ..Plan::default()
    };
    assert_eq!(computed(&library), ["Lowered", "Plan"]);
    // A merge that joins `mid 1.1.0` and `leaf 1.0.0`, which no resolve chose.
    let merged = clean
        .replace(
            "[package.\"leaf 2\"]\nversion = \"2.0.0\"",
            "[package.\"leaf 1\"]\nversion = \"1.0.0\"",
        )
        .replace(&"2".repeat(64), &"1".repeat(64));
    scratch.write("subrosa.lock", &merged);
    let unsolved = |notes: &[&str]| {
        let message = "`subrosa.lock` holds records that do not solve together, and `--locked` forbids a change";
        Err(vec![(
            "SR6016",
            message.to_owned(),
            notes.iter().map(|note| (*note).to_owned()).collect(),
        )])
    };
    let edge = "`mid 1.1.0` requires `leaf ^2`, and `subrosa.lock` binds no record of `leaf` that it takes";
    assert_eq!(plan(&scratch, true), unsolved(&[edge]));
    plan(&scratch, false).unwrap();
    assert_eq!(fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap(), merged);
    settle(&scratch);
    assert_eq!(fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap(), clean);
    // Manifests in the store that the index does not state: a `links` value of two packages, and a newer Rust. The
    // Rust of the build toolchain itself is no contradiction.
    tree("leaf", "2.0.0", '2', "links = \"z\"\n");
    tree("side", "1.0.0", '4', "links = \"z\"\nrust-version = \"1.94.1\"\n");
    tree(
        "mid",
        "1.1.0",
        '3',
        "rust-version = \"1.95\"\n\n[dependencies]\nleaf = \"2\"\n",
    );
    let notes = [
        "`mid 1.1.0` needs Rust 1.95.0, and the build toolchain is 1.94.1",
        "`leaf 2.0.0` and `side 1.0.0` have `links = \"z\"`",
    ];
    assert_eq!(plan(&scratch, true), unsolved(&notes));
    let message = "a manifest in the store disagrees with the index record of its version";
    let resolved = "the lock resolved again against the index, and it holds the same records";
    let disagrees = (notes.iter().chain([&resolved]))
        .map(|note| (*note).to_owned())
        .collect();
    assert_eq!(
        plan(&scratch, false),
        Err(vec![("SR4007", message.to_owned(), disagrees)])
    );
    // New bytes with two buckets of `leaf`, which the policy denies. An edge then names its bucket.
    let one = format!(
        "[package.\"leaf 1\"]\nversion = \"1.0.0\"\nsha256 = \"{}\"\n\n",
        "1".repeat(64)
    );
    let doubled = (clean.replace("[package.\"leaf 2\"]", &(one + "[package.\"leaf 2\"]")))
        .replace(" \"leaf\",\n", " \"leaf 2\",\n");
    scratch.write("subrosa.lock", &doubled);
    let forbids = "`subrosa.lock` holds `leaf 1` and `leaf 2`, which the duplicate policy forbids";
    assert_eq!(plan(&scratch, true), unsolved(&[forbids]));
    // A prerelease that `sr update --precise` pins takes each edge that takes its release. Without the pin it takes
    // none, as SemVer gives no prerelease to `^2`.
    tree("leaf", "2.0.0", '2', "");
    tree("side", "1.0.0", '4', "");
    tree("mid", "1.1.0", '3', "\n[dependencies]\nleaf = \"2\"\n");
    tree("leaf", "2.1.0-beta.1", '5', "");
    let leaves = line("leaf", "1.0.0", "", '1') + &line("leaf", "2.0.0", "", '2');
    scratch.write("index/le/af/leaf", &(leaves + &line("leaf", "2.1.0-beta.1", "", '5')));
    scratch.write("subrosa.lock", &clean);
    let update = crate::resolve::Update {
        tool: false,
        names: vec!["leaf".to_owned()],
        precise: Some(crate::resolve::Precise::Version(
            crate::format::semver::Version::parse("2.1.0-beta.1").unwrap(),
        )),
    };
    let updated = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::update(runtime, &scratch.request(), &update).await);
    updated.result.unwrap();
    let pinned = fs::read_to_string(scratch.root.join("subrosa.lock")).unwrap();
    assert!(
        pinned.contains("version = \"2.1.0-beta.1\"\npinned = true\n"),
        "{pinned}"
    );
    plan(&scratch, true).unwrap();
    scratch.write("subrosa.lock", &pinned.replace("pinned = true\n", ""));
    assert_eq!(plan(&scratch, true), unsolved(&[edge]));
    // An edge binds the newest record that it takes, as the solver chose it: `leaf >=1` takes `leaf 1.0.0`, which `old`
    // needs, and `leaf 2.0.0`.
    scratch.write(
        "subrosa.toml",
        &root
            .replace(
                "side = \"1\"\n",
                "side = \"1\"\nleaf = \">=1\"\nold = { package = \"leaf\", version = \"1\" }\n",
            )
            .replace("\n[policy]\nduplicates = \"deny\"\n", ""),
    );
    tree("leaf", "1.0.0", '1', "");
    scratch.write("subrosa.lock", &clean);
    settle(&scratch);
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::plan(runtime, &scratch.request(), &Plan::default(), Mode::Build).await);
    let planned = answer.result.unwrap();
    let (names, units) = (planned.names.read(), &planned.units.units);
    let app = units.iter().find(|unit| names.text(unit.krate) == "app").unwrap();
    // The version of the tree of each input of `leaf`, by the name of its edge.
    let version =
        |dir: &str| (["1.0.0", "2.0.0"].into_iter()).find(|version| dir.contains(&format!("leaf-{version}-")));
    let mut bound: Vec<(&str, Option<&str>)> = (app.inputs.iter())
        .filter_map(|input| match *input {
            crate::plan::Input::Link { name, unit } => Some((names.text(name), names.text(units[unit.index()].dir))),
            _ => None,
        })
        .filter(|(name, _)| ["leaf", "old"].contains(name))
        .map(|(name, dir)| (name, version(dir)))
        .collect();
    bound.sort_unstable();
    assert_eq!(bound, [("leaf", Some("2.0.0")), ("old", Some("1.0.0"))]);
    let newer = "rust-version = \"1.93\"\n\n[dependencies]\nleaf = \"2\"\n";
    tree("mid", "1.1.0", '3', newer);
    vendor_toolchain(&mut scratch, "1.90.0");
    let entry = "\n[toolchains.vendor]\nrelease = \"1.90\"\n\n[target.thumbv7em-none-eabi]\ntoolchain = \"vendor\"\n";
    scratch.write("subrosa.toml", &format!("{root}{entry}"));
    scratch.write("subrosa.lock", &clean);
    let request = Plan {
        target: Some("thumbv7em-none-eabi".to_owned()),
        ..Plan::default()
    };
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::plan(runtime, &scratch.request(), &request, Mode::Build).await);
    let errors = answer.result.err().unwrap();
    let found: Vec<_> = errors.iter().map(|error| (error.code, &*error.message)).collect();
    let message = "`mid 1.1.0` needs Rust 1.93.0, and `vendor` (rustc 1.90.0) compiles it";
    assert_eq!(found, [("SR4020", message)]);
}

/// The codegen settings of each unit of `plan`, sorted.
#[cfg(unix)]
fn codegen(scratch: &Scratch, request: &crate::plan::Request) -> Vec<String> {
    let mut lines: Vec<String> = plan(scratch, request).into_iter().map(|(_, _, line)| line).collect();
    lines.sort();
    lines
}

/// Contract: each unit takes the settings of its class: first-party, dependency, or host. Each class key takes its
/// first available value. Precedence: chained class tables, built-in class default, chained `[profile.<name>]` tables,
/// then built-in profile. Flags add up in the reverse order. Host units unwind and take no LTO. In a profile that
/// aborts, a test, a bench, a test harness, and each crate that they link unwind. A binary that a test runs links no
/// harness, so it aborts, as in Cargo. A unit ID holds the settings, not the profile name, so `release` and `bench`
/// share each unit. The built-in `profiling` is `release` with line tables and frame pointers in each class. Catches
/// incorrect classes or layer order, missing inheritance, and flags replacing rather than adding. Catches aborting
/// host/test units and unwinding test-required binaries. Also catches profile names in IDs and omitted settings.
/// On a target that aborts by default, each target unit aborts, a test and a profile with `panic = "unwind"` too.
/// Catches a test for WebAssembly that no prebuilt library links.
/// Oracle: the built-in table and the precedence of profiles, applied by hand to the fixture. For WebAssembly, `cargo
/// test --no-run -v` with `panic = "unwind"` gives no `-C panic`, and `rustc --print cfg` names `panic="abort"`.
#[cfg(unix)]
#[test]
fn each_unit_takes_the_settings_of_its_class() {
    use crate::{plan::Request, project::CrateKind};
    let manifest = "[package]\nname = \"app\"\n\n[deps]\nnum = { path = \"vendor/num\" }\n\n\
                    [build-deps]\nnum = { path = \"vendor/num\" }\n\n\
                    [profile.dev]\ndebug-assertions = false\nrustflags = [\"-Zshare-generics\"]\n\n\
                    [profile.dev.deps]\nopt-level = 3\n\n[profile.dev.host]\nopt-level = 1\nrustflags = [\"-Zthreads=2\"]\n\n\
                    [profile.fast]\ninherits = \"release\"\npanic = \"abort\"\ncodegen-units = 8\n\n\
                    [profile.web]\ninherits = \"release\"\npanic = \"unwind\"\n\n\
                    [profile.faster]\ninherits = \"fast\"\ncodegen-units = 4\n\n[profile.faster.deps]\ndebug = \"line-tables\"\n";
    let scratch = planning(&[
        ("subrosa.toml", manifest),
        ("src/lib.rs", ""),
        ("src/main.rs", ""),
        ("build.rs", ""),
        ("tests/main.rs", ""),
    ]);
    vendored(&scratch, "vendor/num", "num", "", "");
    let profile = |name: &str, kinds: &[CrateKind]| Request {
        profile: name.to_owned(),
        kinds: kinds.to_vec(),
        ..Request::default()
    };
    let lib = [CrateKind::Lib];
    assert_eq!(
        codegen(&scratch, &profile("test", &lib)),
        [
            "app/app Lib Target: 0 full off auto unwind overflow assert []",
            "app/build-script-build Build Host: 0 none off auto unwind overflow assert []",
            "num/num Lib Host: 0 none off auto unwind overflow assert []",
            "num/num Lib Target: 1 line-tables off auto unwind overflow assert []",
        ]
    );
    assert_eq!(
        codegen(&scratch, &profile("dist", &lib)),
        [
            "app/app Lib Target: 3 none fat 1 unwind strip []",
            "app/build-script-build Build Host: 0 none off auto unwind []",
            "num/num Lib Host: 0 none off auto unwind []",
            "num/num Lib Target: 3 none fat 1 unwind strip []",
        ]
    );
    assert_eq!(
        codegen(&scratch, &profile("profiling", &lib)),
        [
            "app/app Lib Target: 3 line-tables off auto unwind frames []",
            "app/build-script-build Build Host: 0 none off auto unwind frames []",
            "num/num Lib Host: 0 none off auto unwind frames []",
            "num/num Lib Target: 3 line-tables off auto unwind frames []",
        ]
    );
    let host = "1 none off auto unwind overflow [-Zshare-generics, -Zthreads=2]";
    assert_eq!(
        codegen(&scratch, &profile("dev", &lib)),
        [
            "app/app Lib Target: 0 full off auto unwind overflow [-Zshare-generics]".to_owned(),
            format!("app/build-script-build Build Host: {host}"),
            format!("num/num Lib Host: {host}"),
            "num/num Lib Target: 3 line-tables off auto unwind overflow [-Zshare-generics]".to_owned(),
        ]
    );
    assert_eq!(
        codegen(&scratch, &profile("faster", &[CrateKind::Lib, CrateKind::Test])),
        [
            "app/app Bin Target test: 3 none off 4 unwind []",
            "app/app Bin Target: 3 none off 4 abort []",
            "app/app Lib Target test: 3 none off 4 unwind []",
            "app/app Lib Target: 3 none off 4 abort []",
            "app/app Lib Target: 3 none off 4 unwind []",
            "app/app Test Target test: 3 none off 4 unwind []",
            "app/build-script-build Build Host: 0 none off auto unwind []",
            "num/num Lib Host: 0 none off auto unwind []",
            "num/num Lib Target: 3 line-tables off 4 abort []",
            "num/num Lib Target: 3 line-tables off 4 unwind []",
        ]
    );
    scratch.write(
        "opt/rust/bin/rustc.wasm32-unknown-unknown",
        "panic=\"abort\"\ntarget_family=\"wasm\"\n",
    );
    let web = Request {
        target: Some("wasm32-unknown-unknown".to_owned()),
        ..profile("web", &[CrateKind::Lib, CrateKind::Test])
    };
    assert_eq!(
        codegen(&scratch, &web),
        [
            "app/app Bin Target test: 3 none off auto abort []",
            "app/app Bin Target: 3 none off auto abort []",
            "app/app Lib Target test: 3 none off auto abort []",
            "app/app Lib Target: 3 none off auto abort []",
            "app/app Test Target test: 3 none off auto abort []",
            "app/build-script-build Build Host: 0 none off auto unwind []",
            "num/num Lib Host: 0 none off auto unwind []",
            "num/num Lib Target: 3 none off auto abort []",
        ]
    );
    let ids = |name: &str| {
        let mut ids: Vec<B3> = (plan(&scratch, &profile(name, &lib)).into_iter())
            .map(|(_, id, _)| id)
            .collect();
        ids.sort_by_key(|id| *id.as_bytes());
        ids
    };
    assert_eq!(ids("release"), ids("bench"));
    let (dev, test) = (ids("dev"), ids("test"));
    assert!(dev.iter().all(|id| !test.contains(id)), "{dev:?} {test:?}");
}

/// Contract: each member of a lock domain with a `target` and a `profile` builds with both in each command, with each crate
/// that it links, also for a build script that reads it. A program of a third party that its own build script runs stays on
/// the host. A library of the domain that a crate of another domain links takes those of that crate, and one compiler
/// builds both, so no edge is SR4033. A build of each member, as `sr ci` makes it, thus holds the units of the application
/// and no other one. Catches a program for a bare machine that `sr ci` or a build script builds for the host, a generator
/// that this host cannot start, a guest program that a debug build makes slow, two programs from two commands, and a
/// program with the flags of the fuzzer. Oracle: the built-in table of the profiles, by hand.
#[cfg(unix)]
#[test]
fn the_members_of_a_domain_take_its_target_and_its_profile() {
    let scratch = planning(&[
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"app\", \"codec\", \"guest\"]\n\n\
             [domains.guest]\nmembers = [\"codec\", \"guest\"]\ntarget = \"thumbv7em-none-eabi\"\nprofile = \"release\"\n",
        ),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\ncodec = true\nguest = { artifact = \"bin\" }\n",
        ),
        ("app/src/lib.rs", ""),
        ("codec/subrosa.toml", "[package]\nname = \"codec\"\n"),
        ("codec/src/lib.rs", ""),
        (
            "guest/subrosa.toml",
            "[package]\nname = \"guest\"\n\n[deps]\ncodec = true\n",
        ),
        ("guest/src/main.rs", ""),
    ]);
    suffixed(&scratch, "");
    let built = |packages: &[&str], profile: &str| {
        let request = crate::plan::Request {
            packages: packages.iter().map(|&name| name.to_owned()).collect(),
            profile: profile.to_owned(),
            ..crate::plan::Request::default()
        };
        // The triple is the fourth word of a unit.
        let line =
            |(unit, _, settings): (String, B3, String)| format!("{} {settings}", unit.split(' ').nth(3).unwrap());
        let mut lines: Vec<String> = plan(&scratch, &request).into_iter().map(line).collect();
        lines.sort();
        lines
    };
    let release = "3 none off auto unwind []";
    let guest = [
        format!("thumbv7em-none-eabi codec/codec Lib Target: {release}"),
        format!("thumbv7em-none-eabi guest/guest Bin Target: {release}"),
    ];
    let dev = "0 full off auto unwind overflow assert []";
    let app = ["app/app", "codec/codec"].map(|krate| format!("x86_64-unknown-test {krate} Lib Target: {dev}"));
    assert_eq!(built(&["app"], "dev"), [&guest[..], &app].concat());
    assert_eq!(built(&[], "dev"), [&guest[..], &app].concat());
    // The fuzzer instruments the application alone.
    let fuzzed = built(&["app"], "fuzz");
    assert!(guest.iter().all(|line| fuzzed.contains(line)), "{fuzzed:?}");
    let script = "[package]\nname = \"app\"\n\n[build-deps]\nguest = { artifact = \"bin\" }\n";
    scratch.write("app/subrosa.toml", script);
    scratch.write("app/build.rs", "");
    // The build script of the guest runs a generator, which is no member of the domain.
    let runs = "[package]\nname = \"guest\"\n\n[deps]\ncodec = true\n\n\
                [build-deps]\ngen = { path = \"../vendor/gen\", artifact = \"bin\" }\n";
    scratch.write("guest/subrosa.toml", runs);
    scratch.write("guest/build.rs", "");
    let generator = "[package]\nname = \"gen\"\nversion = \"1.0.0\"\nedition = \"2021\"\n";
    scratch.write("vendor/gen/Cargo.toml", generator);
    scratch.write("vendor/gen/src/main.rs", "");
    let read = built(&["app"], "dev");
    assert!(guest.iter().all(|line| read.contains(line)), "{read:?}");
    let generator = "x86_64-unknown-test gen/gen Bin Host: 0 none off auto unwind []";
    assert!(read.iter().any(|line| line == generator), "{read:?}");
}

/// Contract: each native `debug` level lowers to the `-C debuginfo` value that Cargo gives for its Cargo form. Catches
/// a level that lowers to `full`. Oracle: `cargo build -v` of the pinned Cargo (1.101.0-nightly, 2026-11-22), by hand:
/// `1` for `limited`, `2` for `full`, and `line-directives-only` for its name. Cargo gives no `-C debuginfo` for `0`,
/// which rustc reads as `0`.
#[cfg(unix)]
#[test]
fn each_debug_level_lowers_to_the_value_of_cargo() {
    use crate::plan::Request;
    let levels = ["none", "line-directives", "line-tables", "limited", "full"];
    let profiles: String = (levels.iter())
        .map(|level| format!("\n[profile.d-{level}]\ninherits = \"dev\"\ndebug = \"{level}\"\n"))
        .collect();
    let scratch = planning(&[
        ("subrosa.toml", &format!("[package]\nname = \"app\"\n{profiles}")),
        ("src/lib.rs", ""),
    ]);
    let lowered: Vec<String> = (levels.iter())
        .map(|level| {
            let request = Request {
                profile: format!("d-{level}"),
                ..Request::default()
            };
            let built = lowered(&scratch, &request, Mode::Build).0;
            let lib = built.iter().find(|action| action.starts_with("<app Lib>:"));
            let flag = lib.and_then(|lib| lib.split(' ').find_map(|arg| arg.strip_prefix("debuginfo=")));
            flag.unwrap_or_default().to_owned()
        })
        .collect();
    assert_eq!(lowered, ["0", "line-directives-only", "line-tables-only", "1", "2"]);
}

/// Contract: a table of `[profile.<name>.packages]` gives its settings to each unit of its
/// package, in each class, over the class table, and a profile that inherits takes it, under its own table of the
/// package. Each other unit keeps the settings of its class. Catches settings of a package that its host units leave
/// out, that a class table overrides, that an inheriting profile loses, or that reach another package (zed sets
/// `opt-level = 3` for its proc macros and for `syn`). Oracle: the precedence of profiles, by hand, which orders the
/// table of a package as Cargo orders `[profile.<name>.package.<name>]` over `build-override` (profiles.md of Cargo
/// 3960fa69b). No host table sets `debug`, so the host library of `num` takes the `debug` of its target library, also
/// when the request names the triple of the host. Catches a host library with no debug information under
/// `--target <host>`: Cargo 1.102 then gives each host library the `debuginfo` of its profile (`anyhow` and `log` of
/// widestring 1.2.1, 2026-12-08).
#[cfg(unix)]
#[test]
fn a_table_of_a_package_tunes_each_unit_of_that_package() {
    use crate::{plan::Request, project::CrateKind};
    let manifest = "[package]\nname = \"app\"\n\n[deps]\nnum = { path = \"vendor/num\" }\n\n\
                    [build-deps]\nnum = { path = \"vendor/num\" }\n\n[profile.dev.host]\nopt-level = 1\n\n\
                    [profile.dev.packages.num]\nopt-level = 3\ncodegen-units = 2\n\n\
                    [profile.fast]\ninherits = \"dev\"\n\n[profile.fast.packages.num]\ncodegen-units = 4\n";
    let scratch = planning(&[("subrosa.toml", manifest), ("src/lib.rs", ""), ("build.rs", "")]);
    vendored(&scratch, "vendor/num", "num", "", "");
    let profile = |name: &str| Request {
        profile: name.to_owned(),
        kinds: vec![CrateKind::Lib],
        ..Request::default()
    };
    let settings = |units: &str| {
        [
            "app/app Lib Target: 0 full off auto unwind overflow assert []".to_owned(),
            "app/build-script-build Build Host: 1 none off auto unwind overflow assert []".to_owned(),
            format!("num/num Lib Host: 3 line-tables off {units} unwind overflow assert []"),
            format!("num/num Lib Target: 3 line-tables off {units} unwind overflow assert []"),
        ]
    };
    assert_eq!(codegen(&scratch, &profile("dev")), settings("2"));
    assert_eq!(codegen(&scratch, &profile("fast")), settings("4"));
    let host = Request {
        target: Some("x86_64-unknown-test".to_owned()),
        ..profile("dev")
    };
    assert_eq!(codegen(&scratch, &host), settings("2"));
}

/// Lowering-fixture package `app`. Includes version, description, license, feature, declared cfg, lints, build
/// script, binary, and declared integration test. It takes `core2` with the cfg `simd`, which links the native
/// library `z` from its build script and takes `fastmath`, and the proc macro `derive`. Its dependencies take two
/// flags. The host is a Linux target.
#[cfg(unix)]
fn lowering_fixture() -> Scratch {
    let manifest = "[package]\nname = \"app\"\nversion = \"1.2.3-beta.1\"\ndescription = \"An app\"\nlicense = \"MIT\"\nhomepage = \"https://app.test\"\nlicense-file = \"LICENSE\"\n\n\
                    [deps]\ncore2 = { path = \"vendor/core2\", cfg = [\"simd\"] }\nderive = { path = \"vendor/derive\" }\n\n\
                    [features]\nfast = []\ndefault = [\"fast\"]\n\n[cfg]\nnightly = []\nmode = [\"a\", \"b\"]\n\n\
                    [lints]\nunsafe_code = \"deny\"\ndead_code = \"allow\"\n\n[lints.clippy]\nall = { level = \"warn\", priority = -1 }\n\n\
                    [profile.dev.deps]\nrustflags = [\"-Zshare-generics\", \"-Zthreads=2\"]\n\n\
                    [crates.it]\nkind = \"test\"\npath = \"tests/it.rs\"\n";
    let scratch = planning(&[
        ("subrosa.toml", manifest),
        ("src/lib.rs", ""),
        ("src/main.rs", ""),
        ("build.rs", ""),
        ("tests/it.rs", ""),
    ]);
    scratch.write(
        "opt/rust/bin/rustc.x86_64-unknown-test",
        "target_family=\"unix\"\ntarget_os=\"linux\"\ntarget_feature=\"sse\"\ntarget_feature=\"sse2\"\nunix\n",
    );
    vendored(
        &scratch,
        "vendor/core2",
        "core2",
        "default = [\"libm/fast\"]\n",
        "\n[dependencies]\nfast-math = { path = \"../fastmath\", package = \"fastmath\" }\n\n\
         [target.'cfg(unix)'.dependencies]\nlibm = { path = \"../libm\", optional = true }\n\n\
         [lints.rust]\nunexpected_cfgs = { level = \"warn\", check-cfg = ['cfg(simd)'] }\n",
    );
    let core2 = fs::read_to_string(scratch.root.join("vendor/core2/Cargo.toml")).unwrap();
    scratch.write(
        "vendor/core2/Cargo.toml",
        &core2.replace("edition = \"2021\"\n", "edition = \"2021\"\nlinks = \"z\"\n"),
    );
    scratch.write("vendor/core2/build.rs", "");
    vendored(&scratch, "vendor/fastmath", "fastmath", "", "");
    vendored(&scratch, "vendor/libm", "libm", "fast = []\n", "");
    vendored(&scratch, "vendor/derive", "derive", "", "\n[lib]\nproc-macro = true\n");
    fs::create_dir_all(scratch.root.join("store")).unwrap();
    scratch.age();
    scratch
}

/// Contract: host Linux GNU links use toolchain lld through the C driver when its
/// wrapper exists. Flags are `-B <sysroot>/lib/rustlib/<host>/bin/gcc-ld` and `-fuse-ld=lld`. A compile that does not
/// link, a link for another target, and a toolchain with no wrapper take neither. Catches GNU ld, target wrappers,
/// flags on library or cross links, and flags without wrappers. A selected direct ELF linker rejects both driver flags.
/// The command must preserve its arguments and a project's choice of a different linker through its C driver.
#[cfg(unix)]
#[test]
fn a_link_for_linux_gnu_on_the_host_takes_the_lld_of_the_toolchain() {
    use crate::{plan::Request, project::CrateKind};
    let scratch = planning(&[
        ("subrosa.toml", "[package]\nname = \"app\"\n"),
        ("src/lib.rs", ""),
        ("src/main.rs", ""),
    ]);
    let gnu = "target_family=\"unix\"\ntarget_os=\"linux\"\ntarget_env=\"gnu\"\nunix\n";
    scratch.write("opt/rust/bin/rustc.x86_64-unknown-test", gnu);
    scratch.write("opt/rust/bin/rustc.aarch64-unknown-linux-gnu", gnu);
    let all = Request {
        kinds: vec![CrateKind::Lib, CrateKind::Bin],
        ..Request::default()
    };
    let cross = Request {
        target: Some("aarch64-unknown-linux-gnu".to_owned()),
        ..all.clone()
    };
    let lld = "-C link-arg=-B<sysroot>/lib/rustlib/x86_64-unknown-test/bin/gcc-ld -C link-arg=-fuse-ld=lld";
    let links = |request: &Request| -> Vec<(String, bool)> {
        let (actions, _, _) = lowered(&scratch, request, Mode::Build);
        (actions.iter())
            .map(|action| (action.split(':').next().unwrap().to_owned(), action.contains(lld)))
            .collect()
    };
    let expected = |bin: bool| vec![("<app Bin>".to_owned(), bin), ("<app Lib>".to_owned(), false)];
    assert_eq!(links(&all), expected(false));
    scratch.write("opt/rust/lib/rustlib/x86_64-unknown-test/bin/gcc-ld/ld.lld", "");
    assert_eq!((links(&all), links(&cross)), (expected(true), expected(false)));
    for (settings, selected, uses_default) in [
        (
            r#"["--codegen", "linker=rust-lld", "-Clinker-flavor=ld.lld"]"#,
            "--codegen linker=rust-lld -Clinker-flavor=ld.lld",
            false,
        ),
        (r#"["-Clink-arg=-fuse-ld=bfd"]"#, "-Clink-arg=-fuse-ld=bfd", false),
        (r#"["-Csplit-debuginfo=packed"]"#, "-Csplit-debuginfo=packed", true),
    ] {
        scratch.write(
            "subrosa.toml",
            &format!("[package]\nname = \"app\"\n[profile.dev]\nrustflags = {settings}\n"),
        );
        let (actions, _, _) = lowered(&scratch, &all, Mode::Build);
        let bin = actions.iter().find(|action| action.starts_with("<app Bin>:")).unwrap();
        assert!(bin.contains(selected), "{bin}");
        assert_eq!(bin.contains("link-arg=-B<sysroot>"), uses_default, "{bin}");
        assert_eq!(bin.contains("link-arg=-fuse-ld=lld"), uses_default, "{bin}");
    }
}

/// Rustc selects `link.exe` for the explicit MSVC interface. Forcing bundled LLD silently replaces the project's linker.
/// The explicit MSVC flag supplies the expected command. The default alone selects the managed linker.
#[cfg(unix)]
#[test]
fn an_explicit_msvc_flavor_keeps_the_native_linker() {
    use crate::plan::Request;
    let manifest = "[package]\nname = \"app\"\n";
    let scratch = planning(&[("subrosa.toml", manifest), ("src/main.rs", "")]);
    scratch.write(
        "opt/rust/bin/rustc.x86_64-unknown-test",
        "target_family=\"windows\"\ntarget_os=\"windows\"\ntarget_env=\"msvc\"\nwindows\n",
    );
    scratch.write("opt/rust/lib/rustlib/x86_64-unknown-test/bin/gcc-ld/lld-link.exe", "");
    let plan = || {
        let (actions, _, _) = lowered(&scratch, &Request::default(), Mode::Build);
        actions
            .into_iter()
            .find(|action| action.starts_with("<app Bin>:"))
            .unwrap()
    };
    let managed = "linker=<sysroot>/lib/rustlib/x86_64-unknown-test/bin/rust-lld.exe";
    let default = plan();
    assert!(default.contains(managed), "{default}");
    scratch.write(
        "subrosa.toml",
        &format!("{manifest}\n[profile.dev]\nrustflags = [\"--codegen\", \"linker_flavor=msvc\"]\n"),
    );
    let selected = plan();
    assert!(selected.contains("--codegen linker_flavor=msvc"), "{selected}");
    assert!(!selected.contains(managed), "{selected}");
}

/// Contract: a fuzz crate builds as cargo-fuzz builds each of its binaries. Its
/// link takes `-C link-arg=/include:main` on an MSVC target, so the linker takes the `main` of the static library of
/// libFuzzer. A link for another target, a check, and another crate take no such flag. Its compile takes
/// `CARGO_BIN_NAME`, as Cargo gives it to each binary. Catches a fuzz binary with no `main` on Windows, the flag
/// elsewhere, and a fuzz target that reads `env!("CARGO_BIN_NAME")` and does not compile. Oracle: the flags of
/// `cargo fuzz build` 0.13.2 for `x86_64-pc-windows-msvc` (its option `--no-include-main-msvc`), and the variables of a
/// `[[bin]]` crate under Cargo.
#[cfg(unix)]
#[test]
fn a_fuzz_crate_builds_as_cargo_fuzz_builds_it() {
    use crate::{plan::Request, project::CrateKind};
    let manifest = "[package]\nname = \"app\"\n\n[crates.parse]\nkind = \"fuzz\"\npath = \"fuzz/parse.rs\"\n";
    let scratch = planning(&[("subrosa.toml", manifest), ("src/lib.rs", ""), ("fuzz/parse.rs", "")]);
    let msvc = "target_family=\"windows\"\ntarget_os=\"windows\"\ntarget_env=\"msvc\"\nwindows\n";
    scratch.write("opt/rust/bin/rustc.x86_64-pc-windows-msvc", msvc);
    // The label of each action, whether it links with `/include:main`, and whether it takes `CARGO_BIN_NAME`.
    let named = |target: Option<&str>, mode: Mode| -> Vec<(String, bool, bool)> {
        let request = Request {
            kinds: vec![CrateKind::Fuzz],
            target: target.map(str::to_owned),
            ..Request::default()
        };
        let (actions, _, _) = lowered(&scratch, &request, mode);
        let mut named: Vec<(String, bool, bool)> = (actions.iter())
            .map(|action| {
                let label = action.split(':').next().unwrap().to_owned();
                let main = action.contains("-C link-arg=/include:main");
                (label, main, action.contains("CARGO_BIN_NAME=parse"))
            })
            .collect();
        named.sort();
        named
    };
    let expected = |main: bool| {
        vec![
            ("<app Lib>".to_owned(), false, false),
            ("<parse Fuzz>".to_owned(), main, true),
        ]
    };
    assert_eq!(named(Some("x86_64-pc-windows-msvc"), Mode::Build), expected(true));
    assert_eq!(named(None, Mode::Build), expected(false));
    assert_eq!(named(Some("x86_64-pc-windows-msvc"), Mode::Check), expected(false));
}

/// Contract: the built-in profile `fuzz` gives each target unit the settings and the
/// flags of `cargo fuzz build` 0.13.2. A first-party unit and a dependency compile at `opt-level=3`, with line tables,
/// one codegen unit, debug assertions, and overflow checks, and no member compiles incrementally. After the flags of the
/// profile, they take the seven flags of cargo-fuzz in its order, and on a triple that holds `-linux-` the flag of the
/// stack depth. A build-script run gets them in `CARGO_ENCODED_RUSTFLAGS`, as `RUSTFLAGS` gives them under cargo-fuzz,
/// and `PROFILE=release`. A build script compiles as in the profile `test`. A custom profile that inherits `fuzz` takes
/// the same flags after its own, and its build script takes only its own. Catches a flag in a host unit, another order,
/// a lost flag of a custom profile, the automatic codegen units, the stack depth on another target, and the incremental
/// compile and `PROFILE=debug` of a profile of `dev`. Oracle: `FuzzProject::cargo` in `src/project.rs` of cargo-fuzz
/// 0.13.2, with `--release` and `profile.release.debug="line-tables-only"`, applied by hand.
#[cfg(unix)]
#[test]
fn the_profile_fuzz_gives_target_units_its_flags() {
    use crate::{plan::Request, project::CrateKind};
    let manifest = "[package]\nname = \"app\"\n\n[deps]\ndep = { path = \"vendor/dep\" }\n\n[crates.parse]\n\
                    kind = \"fuzz\"\npath = \"fuzz/parse.rs\"\n\n[profile.deep]\ninherits = \"fuzz\"\n\
                    rustflags = [\"-Ctarget-cpu=x86-64-v2\"]\n";
    let scratch = planning(&[("subrosa.toml", manifest), ("src/lib.rs", ""), ("fuzz/parse.rs", "")]);
    vendored(&scratch, "vendor/dep", "dep", "", "");
    scratch.write("vendor/dep/build.rs", "fn main() {}\n");
    scratch.write(
        "opt/rust/bin/rustc.x86_64-unknown-linux-gnu",
        "target_os=\"linux\"\nunix\n",
    );
    let fuzz = [
        "-Cpasses=sancov-module",
        "-Cllvm-args=-sanitizer-coverage-level=4",
        "-Cllvm-args=-sanitizer-coverage-inline-8bit-counters",
        "-Cllvm-args=-sanitizer-coverage-pc-table",
        "-Cllvm-args=-sanitizer-coverage-trace-compares",
        "--cfg",
        "fuzzing",
        "-Cllvm-args=-simplifycfg-branch-fold-threshold=0",
    ];
    let deep = "-Cllvm-args=-sanitizer-coverage-stack-depth";
    let settings = "-C opt-level=3 -C debuginfo=line-tables-only -C codegen-units=1 -C panic=unwind \
                    -C debug-assertions=on -C overflow-checks=on";
    // The arguments and the environment of each action of `profile` on `target`, by its label.
    let actions = |profile: &str, target: Option<&str>| -> Vec<(String, String, String)> {
        let request = Request {
            kinds: vec![CrateKind::Fuzz],
            target: target.map(str::to_owned),
            profile: profile.to_owned(),
            ..Request::default()
        };
        let (actions, _, _) = lowered(&scratch, &request, Mode::Build);
        (actions.iter())
            .map(|action| {
                let lines: Vec<&str> = action.lines().collect();
                let label = lines[0].split(':').next().unwrap().to_owned();
                (label, lines[1].to_owned(), lines[2].to_owned())
            })
            .collect()
    };
    for (profile, own, target, linux) in [
        ("fuzz", &[][..], None, false),
        ("fuzz", &[][..], Some("x86_64-unknown-linux-gnu"), true),
        ("deep", &["-Ctarget-cpu=x86-64-v2"][..], None, false),
    ] {
        let flags: Vec<&str> = (own.iter().chain(&fuzz).copied())
            .chain(linux.then_some(deep))
            .collect();
        let tested = actions("test", target);
        for (label, args, env) in actions(profile, target) {
            match label.as_str() {
                // A release profile compiles no member incrementally, as `cargo fuzz build --release` does.
                "<app Lib>" | "<dep Lib>" | "<parse Fuzz>" => {
                    let flagged = format!(" {} ", flags.join(" "));
                    assert!(
                        args.contains(settings)
                            && format!("{args} ").contains(&flagged)
                            && !args.contains("incremental"),
                        "{profile} {label}: {args}"
                    );
                    assert_eq!(args.contains(deep), linux, "{profile} {label}: {args}");
                }
                // The host class takes the flags of the profile, and none of cargo-fuzz.
                "<dep Build>" => {
                    let test = &tested.iter().find(|(held, ..)| *held == label).unwrap().1;
                    let expected = match own {
                        [] => test.clone(),
                        own => test.replacen(" --check-cfg", &format!(" {} --check-cfg", own.join(" ")), 1),
                    };
                    assert_eq!(args, expected, "{profile} {label}");
                }
                "<run dep>" => {
                    let encoded = format!("CARGO_ENCODED_RUSTFLAGS={}", flags.join("\u{1f}"));
                    let vars: Vec<&str> = env.split(' ').collect();
                    assert!(
                        vars.contains(&encoded.as_str()) && vars.contains(&"PROFILE=release"),
                        "{profile} {label}: {env}"
                    );
                }
                other => panic!("{profile}: an action {other}"),
            }
        }
    }
}

/// Contract: an incremental compile writes through the stable output link of its slot for a
/// Linux target, for an Apple library, and, on a Mac host, for a Mac link of the default output policy. That Mac link
/// also takes the private entry `<slot>.link` as its linker. Explicit link options, another Apple target, and another
/// target keep real output paths. A compile that is not incremental takes neither. Catches a Mac link through the slot
/// on another host or with explicit link options, a lost Mac entry, and an entry for a library or for a compile that is
/// not incremental. Oracle: the rules of incremental slots and of Mac incremental objects, by hand.
#[cfg(unix)]
#[test]
fn only_a_mac_link_of_the_default_output_policy_takes_the_private_linker() {
    use crate::{plan::Request, project::CrateKind};
    let manifest = "[package]\nname = \"app\"\n\n[profile.release]\ndebug = \"full\"\n";
    let scratch = planning(&[("subrosa.toml", manifest), ("src/lib.rs", ""), ("src/main.rs", "")]);
    for (target, facts) in [
        ("x86_64-unknown-test", "target_os=\"linux\"\n"),
        ("aarch64-apple-darwin", "target_os=\"macos\"\ntarget_vendor=\"apple\"\n"),
        ("aarch64-apple-ios", "target_os=\"ios\"\ntarget_vendor=\"apple\"\n"),
        ("wasm32-unknown-unknown", "target_os=\"unknown\"\n"),
    ] {
        scratch.write(&format!("opt/rust/bin/rustc.{target}"), facts);
    }
    // Each action: its label, whether it writes through the output link of its slot, and whether it takes the entry.
    let links = |target: &str, profile: &str| -> Vec<(String, Option<bool>, bool)> {
        let request = Request {
            kinds: vec![CrateKind::Lib, CrateKind::Bin],
            target: Some(target.to_owned()),
            profile: profile.to_owned(),
            ..Request::default()
        };
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::plan(runtime, &scratch.request(), &request, Mode::Build).await);
        let planned = answer.result.unwrap();
        let names = planned.names.read();
        let mut through: Vec<(String, Option<bool>)> = (0..planned.actions.len())
            .map(|index| {
                let unit = &planned.units.units[planned.actions.unit(index).0];
                let label = format!("<{} {:?}>", names.text(unit.krate), unit.kind);
                let slot = planned.actions.slot(&planned.units, &names, index);
                (label, slot.map(|slot| slot.through))
            })
            .collect();
        through.sort();
        let (mut actions, _, _) = lowered(&scratch, &request, Mode::Build);
        actions.sort();
        (through.into_iter().zip(actions))
            .map(|((label, through), action)| {
                assert!(action.starts_with(&label), "{action}");
                (label, through, action.contains(" -C linker=<slot-linker>"))
            })
            .collect()
    };
    let expected = |bin: (Option<bool>, bool), lib: Option<bool>| {
        vec![
            ("<app Bin>".to_owned(), bin.0, bin.1),
            ("<app Lib>".to_owned(), lib, false),
        ]
    };
    let mac = cfg!(target_os = "macos");
    assert_eq!(
        links("x86_64-unknown-test", "dev"),
        expected((Some(true), false), Some(true))
    );
    assert_eq!(
        links("aarch64-apple-darwin", "dev"),
        expected((Some(mac), mac), Some(true))
    );
    assert_eq!(links("aarch64-apple-darwin", "release"), expected((None, false), None));
    assert_eq!(
        links("aarch64-apple-ios", "dev"),
        expected((Some(false), false), Some(true))
    );
    assert_eq!(
        links("wasm32-unknown-unknown", "dev"),
        expected((Some(false), false), Some(false))
    );
    scratch.write(
        "subrosa.toml",
        &format!("{manifest}\n[profile.dev]\nrustflags = [\"-C\", \"link-arg=-Wl,-x\"]\n"),
    );
    assert_eq!(
        links("aarch64-apple-darwin", "dev"),
        expected((Some(false), false), Some(true))
    );
}

/// The rendered unit IDs and their crate labels.
#[cfg(unix)]
fn unit_labels(units: &[crate::plan::Unit], names: &crate::model::Interner) -> Vec<(String, String)> {
    units
        .iter()
        .map(|unit| {
            (
                unit.id.hex().digits(16).to_owned(),
                format!("#{}", names.text(unit.krate)),
            )
        })
        .collect()
}

/// The text of each part of an invocation.
#[cfg(unix)]
struct Texts<'f> {
    text: &'f dyn Fn(Arg<'_>) -> String,
    program: String,
    dir: String,
    args: Vec<String>,
    env: Vec<String>,
}
#[cfg(unix)]
impl Sink for Texts<'_> {
    fn program(&mut self, program: Arg<'_>) {
        self.program = (self.text)(program);
    }
    fn dir(&mut self, dir: Arg<'_>) {
        self.dir = (self.text)(dir);
    }
    fn arg(&mut self, arg: Arg<'_>) {
        self.args.push((self.text)(arg));
    }
    fn var(&mut self, name: &str, value: Arg<'_>) {
        self.env.push(format!("{name}={}", (self.text)(value)));
    }
}
#[cfg(unix)]
impl<'f> Texts<'f> {
    fn new(text: &'f dyn Fn(Arg<'_>) -> String) -> Self {
        Self {
            text,
            program: String::new(),
            dir: String::new(),
            args: Vec::new(),
            env: Vec::new(),
        }
    }
}

/// Each action of `plan` in `mode` as text: the label, the program, and the directory, then each argument, then each
/// variable. Symbols render as `<name>`. Compile outputs use `<crate Kind>`, or `<package Build>` for build scripts.
/// Run outputs use `<run package>`. `#crate` shows the unit ID's first eight bytes in hexadecimal. Also SR4004 when
/// `RUSTFLAGS` is set, and how many facts the run computed.
#[cfg(unix)]
fn lowered(scratch: &Scratch, plan: &crate::plan::Request, mode: Mode) -> (Vec<String>, Option<Diagnostic>, usize) {
    use crate::toolchain::Symbol;
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::plan(runtime, &scratch.request(), plan, mode).await);
    let planned = answer.result.unwrap();
    let names = planned.names.read();
    let units = &planned.units.units;
    let actions = &planned.actions;
    let label = |action: usize| {
        let (unit, run) = actions.unit(action);
        let u = &units[unit];
        let harness = if u.harness { " test" } else { "" };
        if run {
            format!("<run {}>", names.text(u.package))
        } else if u.kind == crate::project::CrateKind::Build {
            format!("<{} Build>", names.text(u.package))
        } else {
            format!("<{} {:?}{harness}>", names.text(u.krate), u.kind)
        }
    };
    let hexes = unit_labels(units, &names);
    let text = |arg: Arg<'_>| {
        let text = match arg {
            Arg::Text(text) => text.to_owned(),
            Arg::At { before, at, after } => {
                let at = match at {
                    Symbol::Output(action) | Symbol::Link(action) | Symbol::Taken(action) => label(action as usize),
                    Symbol::Exe(unit) => format!("<exe {}>", names.text(units[unit.index()].krate)),
                    symbol => format!("<{}>", symbol.name()),
                };
                format!("{before}{at}{after}")
            }
        };
        (hexes.iter()).fold(text, |text, (hex, name)| text.replace(hex, name))
    };
    let mut rendered: Vec<String> = (0..actions.len())
        .map(|index| {
            let mut texts = Texts::new(&text);
            actions.lower(&planned.units, &names, index, &mut texts);
            format!(
                "{}: {} in {}\n{}\n{}",
                label(index),
                texts.program,
                texts.dir,
                texts.args.join(" "),
                texts.env.join(" ")
            )
        })
        .collect();
    rendered.sort();
    (rendered, planned.ignored, answer.run.recomputed.len())
}

#[cfg(unix)]
mod build_abi {
    use super::*;
    use crate::{plan::Request, project::CrateKind};

    fn all() -> Request {
        Request {
            kinds: vec![CrateKind::Lib, CrateKind::Bin, CrateKind::Test],
            ..Request::default()
        }
    }

    fn release() -> Request {
        Request {
            profile: "release".to_owned(),
            ..Request::default()
        }
    }

    fn action<'a>(actions: &'a [String], label: &str) -> &'a str {
        let mut found = actions
            .iter()
            .filter(|action| action.strip_prefix(label).is_some_and(|rest| rest.starts_with(':')));
        let only = found
            .next()
            .unwrap_or_else(|| panic!("missing {label} in {actions:#?}"));
        assert!(found.next().is_none(), "duplicate {label} in {actions:#?}");
        only
    }

    const JSON: &str = "--error-format=json --json=diagnostic-rendered-ansi,artifacts,future-incompat";
    const MEMBER: &str = "--error-format=json --json=diagnostic-rendered-ansi,artifacts,future-incompat,unused-externs-silent \
                  --force-warn unused_crate_dependencies";
    const DEBUG: &str = "-C opt-level=0 -C debuginfo=2 -C panic=unwind -C debug-assertions=on \
                 -C overflow-checks=on -C embed-bitcode=no";
    const HOST: &str = "-C opt-level=0 -C debuginfo=0 -C panic=unwind -C debug-assertions=on \
                -C overflow-checks=on -C embed-bitcode=no -C strip=debuginfo";
    const FEATURES: &str = "--cfg feature=\"default\" --cfg feature=\"fast\"";
    const CHECKS: &str = "--check-cfg cfg(docsrs,test) --check-cfg cfg(feature, values(\"default\", \"fast\")) \
                  --check-cfg cfg(nightly) --check-cfg cfg(mode, values(\"a\", \"b\"))";
    // rustc ignores the lint of Clippy that the fixture sets, so no compile gets it.
    const LINTS: &str = "--allow=dead_code --warn=unsafe_code --remap-path-prefix=<root>=.";
    const EXTERNS: &str = "-L dependency=<closure>";
    const DERIVE: &str = "--extern derive=<derive ProcMacro>/libderive-#derive.so";
    const PACKAGE: &str = "CARGO_MANIFEST_DIR=<root> CARGO_MANIFEST_PATH=<root>/subrosa.toml CARGO_PKG_AUTHORS= \
                   CARGO_PKG_DESCRIPTION=An app CARGO_PKG_HOMEPAGE=https://app.test CARGO_PKG_LICENSE=MIT \
                   CARGO_PKG_LICENSE_FILE=LICENSE \
                   CARGO_PKG_NAME=app CARGO_PKG_README= CARGO_PKG_REPOSITORY= CARGO_PKG_RUST_VERSION= \
                   CARGO_PKG_VERSION=1.2.3-beta.1 CARGO_PKG_VERSION_MAJOR=1 CARGO_PKG_VERSION_MINOR=2 \
                   CARGO_PKG_VERSION_PATCH=3 CARGO_PKG_VERSION_PRE=beta.1";
    const TRIM: &str = "CARGO_TRIM_PATHS_REMAP=<store>/= CARGO_TRIM_PATHS_SCOPE=object";
    const LINUX: &str =
        "CARGO_CFG_TARGET_FAMILY=unix CARGO_CFG_TARGET_FEATURE=sse,sse2 CARGO_CFG_TARGET_OS=linux CARGO_CFG_UNIX=";
    const DEV: &str = "DEBUG=true HOST=x86_64-unknown-test NUM_JOBS=<jobs> OPT_LEVEL=0 \
               OUT_DIR=<out>/debug/build/app-#build-script-build/out PROFILE=debug";
    const PROGRAM: &str = "<run app>: <app Build>/build_script_build in <root>\n";

    fn vendored(name: &str) -> String {
        format!(
            "CARGO_MANIFEST_DIR=<root>/vendor/{name} CARGO_MANIFEST_PATH=<root>/vendor/{name}/Cargo.toml \
             CARGO_PKG_AUTHORS= CARGO_PKG_DESCRIPTION= CARGO_PKG_HOMEPAGE= CARGO_PKG_LICENSE= CARGO_PKG_LICENSE_FILE= \
             CARGO_PKG_NAME={name} CARGO_PKG_README= CARGO_PKG_REPOSITORY= CARGO_PKG_RUST_VERSION= \
             CARGO_PKG_VERSION=1.0.0 CARGO_PKG_VERSION_MAJOR=1 CARGO_PKG_VERSION_MINOR=0 CARGO_PKG_VERSION_PATCH=0 \
             CARGO_PKG_VERSION_PRE="
        )
    }

    fn run(cfg: &str, settings: &str, target: &str) -> String {
        line(&[
            "CARGO=<cargo>",
            cfg,
            "CARGO_ENCODED_RUSTFLAGS= CARGO_FEATURE_DEFAULT=1 CARGO_FEATURE_FAST=1",
            PACKAGE,
            TRIM,
            settings,
            &format!("RUSTC=<rustc> RUSTDOC=<rustdoc> RUSTFMT=<rustfmt> RUSTUP_TOOLCHAIN=<sysroot> TARGET={target}"),
        ])
    }

    fn line(parts: &[&str]) -> String {
        parts.join(" ")
    }

    fn app_lib(diagnostics: &str, features: &str, split: &str) -> String {
        line(&[
            "--crate-name app --edition=2024 src/lib.rs",
            diagnostics,
            "--crate-type lib --emit=dep-info,metadata,link",
            DEBUG,
            &format!("-C split-debuginfo={split}"),
            features,
            "-C metadata=#app -C extra-filename=-#app --out-dir <out> -C incremental=<incremental>",
            "--target x86_64-unknown-test",
            EXTERNS,
            "--extern core2=<core2 Lib>/libcore2-#core2.rmeta",
            DERIVE,
            LINTS,
            "--remap-path-prefix=<store>/out=sr-generated",
            "--remap-path-prefix=<split>",
        ])
    }

    fn app_env() -> String {
        line(&[
            "CARGO=<cargo> CARGO_CRATE_NAME=app",
            PACKAGE,
            "CARGO_PRIMARY_PACKAGE=1 OUT_DIR=<run app>/debug/build/app-#build-script-build/out",
        ])
    }

    /// Member, proc macro, and test commands preserve Cargo flags, feature ordering, and extern paths. Warm plans reuse each invocation.
    /// The fixture and Cargo command conventions supply the handwritten invocations. Lost externs or feature
    /// flags change those commands.
    #[test]
    fn member_and_dependency_compiles_follow_the_cargo_abi() {
        let scratch = lowering_fixture();
        settle(&scratch);
        let (built, ignored, _) = lowered(&scratch, &all(), Mode::Build);
        assert_eq!(ignored, None);
        let (warm, _, computed) = lowered(&scratch, &all(), Mode::Build);
        assert_eq!((&warm, computed), (&built, 0));
        let lib = app_lib(MEMBER, &format!("{FEATURES} {CHECKS}"), "unpacked");
        let env = app_env();
        assert_eq!(
            action(&built, "<app Lib>"),
            ["<app Lib>: <rustc> in <root>", &lib, &env].join("\n")
        );
        let emit = "--crate-type lib --emit=dep-info,metadata,link";
        let harness = lib
            .replace(emit, "--test --emit=dep-info,link")
            .replace(".rmeta", ".rlib");
        assert_eq!(
            action(&built, "<app Lib test>"),
            ["<app Lib test>: <rustc> in <root>", &harness, &env].join("\n")
        );
        let proc_macro = line(&[
            "--crate-name derive --edition=2021 vendor/derive/src/lib.rs",
            JSON,
            "--crate-type proc-macro --emit=dep-info,link",
            HOST,
            "--check-cfg cfg(docsrs,test) --check-cfg cfg(feature, values())",
            "-C metadata=#derive -C extra-filename=-#derive --out-dir <out> --target x86_64-unknown-test",
            "--extern proc_macro --cap-lints allow --remap-path-prefix=<root>=.",
        ]);
        let env = line(&["CARGO=<cargo> CARGO_CRATE_NAME=derive", &vendored("derive")]);
        assert_eq!(
            action(&built, "<derive ProcMacro>"),
            ["<derive ProcMacro>: <rustc> in <root>", &proc_macro, &env].join("\n")
        );
        let test = line(&[
            "--crate-name it --edition=2024 tests/it.rs",
            MEMBER,
            "--test --emit=dep-info,link",
            DEBUG,
            "-C split-debuginfo=unpacked",
            FEATURES,
            CHECKS,
            "-C metadata=#it -C extra-filename=-#it --out-dir <out> -C incremental=<incremental>",
            "--target x86_64-unknown-test",
            EXTERNS,
            "--extern app=<app Lib>/libapp-#app.rlib",
            "--extern core2=<core2 Lib>/libcore2-#core2.rlib",
            DERIVE,
            LINTS,
            "--remap-path-prefix=<store>/out=sr-generated",
            "--remap-path-prefix=<split>",
        ]);
        let env = line(&[
            "CARGO=<cargo> CARGO_BIN_EXE_app=<exe app> CARGO_CRATE_NAME=it",
            PACKAGE,
            "CARGO_TARGET_TMPDIR=<scratch> CARGO_PRIMARY_PACKAGE=1 OUT_DIR=<run app>/debug/build/app-#build-script-build/out",
        ]);
        assert_eq!(
            action(&built, "<it Test test>"),
            ["<it Test test>: <rustc> in <root>", &test, &env].join("\n")
        );
    }

    /// Build scripts receive Cargo package metadata, target facts, and profile settings. Release builds use the release flags.
    /// The fixture supplies the fields and profile values. Giving release scripts debug variables changes their
    /// build environment.
    #[test]
    fn build_scripts_receive_the_requested_profile() {
        let scratch = lowering_fixture();
        let (built, _, _) = lowered(&scratch, &all(), Mode::Build);
        assert_eq!(
            action(&built, "<run app>"),
            format!("{PROGRAM}\n{}", run(LINUX, DEV, "x86_64-unknown-test"))
        );
        let core2 = line(&[
            "CARGO=<cargo> CARGO_CFG_SIMD= CARGO_CFG_TARGET_FAMILY=unix CARGO_CFG_TARGET_FEATURE=sse,sse2 CARGO_CFG_TARGET_OS=linux",
            "CARGO_CFG_UNIX= CARGO_ENCODED_RUSTFLAGS=-Zshare-generics\u{1f}-Zthreads=2",
            "CARGO_FEATURE_DEFAULT=1 CARGO_FEATURE_LIBM=1",
            &vendored("core2").replace(" CARGO_MANIFEST_PATH", " CARGO_MANIFEST_LINKS=z CARGO_MANIFEST_PATH"),
            TRIM,
            "DEBUG=true HOST=x86_64-unknown-test NUM_JOBS=<jobs> OPT_LEVEL=1 \
         OUT_DIR=<out>/debug/build/core2-#build-script-build/out PROFILE=debug",
            "RUSTC=<rustc> RUSTDOC=<rustdoc> RUSTFMT=<rustfmt> RUSTUP_TOOLCHAIN=<sysroot> TARGET=x86_64-unknown-test",
        ]);
        assert_eq!(
            action(&built, "<run core2>"),
            format!("<run core2>: <core2 Build>/build_script_build in <root>/vendor/core2\n\n{core2}")
        );
        let released = lowered(&scratch, &release(), Mode::Build).0;
        let optimized = "DEBUG=false HOST=x86_64-unknown-test NUM_JOBS=<jobs> OPT_LEVEL=3 \
                     OUT_DIR=<out>/release/build/app-#build-script-build/out PROFILE=release";
        assert_eq!(
            action(&released, "<run app>"),
            format!("{PROGRAM}\n{}", run(LINUX, optimized, "x86_64-unknown-test"))
        );
        let optimized = "-C opt-level=3 -C debuginfo=0 -C panic=unwind -C debug-assertions=off \
                     -C overflow-checks=off -C embed-bitcode=no -C strip=debuginfo";
        let lib = (action(&built, "<app Lib>").replace(&format!("{DEBUG} -C split-debuginfo=unpacked"), optimized))
            .replace(" -C incremental=<incremental>", "")
            .replace(
                "--remap-path-prefix=<store>/out=sr-generated",
                "--remap-path-prefix=<run app>=target",
            )
            .replace(" --remap-path-prefix=<split>", "")
            .replace("OUT_DIR=<run app>/debug/", "OUT_DIR=<run app>/release/");
        assert_eq!(action(&released, "<app Lib>"), lib);
    }

    /// A cross check builds its host tools and emits target metadata. The script receives the target platform.
    /// The fixture names the host proc macro and Thumb target. Mixing their target facts prevents the host tool
    /// from linking or tells the script the wrong target.
    #[test]
    fn cross_checks_build_host_tools_and_check_target_libraries() {
        let scratch = lowering_fixture();
        settle(&scratch);
        let cross = Request {
            target: Some("thumbv7em-none-eabi".to_owned()),
            ..Request::default()
        };
        let (checked, _, _) = lowered(&scratch, &cross, Mode::Check);
        let (warm, _, computed) = lowered(&scratch, &cross, Mode::Check);
        assert_eq!((&warm, computed), (&checked, 0));
        let core2 = line(&[
            "--crate-name core2 --edition=2021 vendor/core2/src/lib.rs",
            JSON,
            "--crate-type lib --emit=dep-info,metadata",
            "-C opt-level=1 -C debuginfo=line-tables-only -C panic=unwind -C debug-assertions=on",
            "-C overflow-checks=on -C embed-bitcode=no -Zshare-generics -Zthreads=2",
            "--cfg feature=\"default\" --cfg simd",
            "--check-cfg cfg(docsrs,test) --check-cfg cfg(feature, values(\"default\", \"libm\"))",
            "-C metadata=#core2 -C extra-filename=-#core2 --out-dir <out> --target thumbv7em-none-eabi",
            "-L dependency=<closure> --extern fast_math=<fastmath Lib>/libfastmath-#fastmath.rmeta",
            "--cap-lints allow --remap-path-prefix=<root>=. --remap-path-prefix=<run core2>=target",
        ]);
        let env = line(&[
            "CARGO=<cargo> CARGO_CRATE_NAME=core2",
            &vendored("core2"),
            "OUT_DIR=<run core2>/debug/build/core2-#build-script-build/out",
        ]);
        assert_eq!(
            action(&checked, "<core2 Lib>"),
            ["<core2 Lib>: <rustc> in <root>", &core2, &env].join("\n")
        );
        assert!(action(&checked, "<derive ProcMacro>").contains("--emit=dep-info,link"));
        // The root `[lints.clippy]` gives a member the empty configuration of the store, which names no worktree.
        let app = action(&checked, "<app Lib>");
        assert!(app.ends_with(" CLIPPY_CONF_DIR=<store>/empty-v1"), "{app}");
        assert_eq!(
            action(&checked, "<run app>"),
            format!(
                "{PROGRAM}\n{}",
                run("CARGO_CFG_TARGET_OS=none", DEV, "thumbv7em-none-eabi")
            )
        );
    }

    /// Contract: a check with facts names no worktree in its arguments, also on a stable toolchain. So the check of a
    /// rename and the first check of a new worktree continue from its incremental state.
    /// Catches the remap of the root on a stable toolchain, whose incremental state serves one worktree alone.
    /// Oracle: `RUSTC_BOOTSTRAP` lets a stable rustc take each `-Z` option for the crate that it names.
    #[cfg(feature = "editor")]
    #[test]
    fn a_check_with_facts_on_a_stable_toolchain_names_no_worktree() {
        use crate::evidence::collected;

        let scratch = lowering_fixture();
        let request = scratch.request();
        let planned = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::super::plan(runtime, &request, &Request::default(), Mode::Check).await);
        let key = collected::key(&planned.result.unwrap().actions.compilers[0].identity);
        scratch.write(&format!("store/toolchains-v1/{}", collected::file(&key)), "");
        let (checked, _, _) = lowered(&scratch, &Request::default(), Mode::Check);
        let app = action(&checked, "<app Lib>");
        assert!(
            app.contains(" -Zallow-features= -D stable_features -Zremap-cwd-prefix=."),
            "{app}"
        );
        assert!(app.contains("\nRUSTC_BOOTSTRAP=app "), "{app}");
    }

    /// Relocation preserves the plan. Rust 1.78 omits later compiler flags and keeps Linux debug data inside objects.
    /// Catches absolute paths in a plan and flags the older compiler rejects.
    /// Oracle: the handwritten member command, with the diagnostic and cfg flags of Rust 1.78.
    #[test]
    fn older_compilers_omit_unsupported_flags() {
        let scratch = lowering_fixture();
        let (built, _, _) = lowered(&scratch, &all(), Mode::Build);
        let copy = lowering_fixture();
        assert_eq!(lowered(&copy, &all(), Mode::Build).0, built);
        copy.toolchain("opt/rust", "1.78.0", "");
        assert_eq!(
            action(&lowered(&copy, &all(), Mode::Build).0, "<app Lib>"),
            [
                "<app Lib>: <rustc> in <root>",
                &app_lib(JSON, FEATURES, "off"),
                &app_env()
            ]
            .join("\n")
        );
    }

    /// A test with its own harness builds as a normal executable.
    /// The manifest disables the harness. An emitted `--test` flag replaces the test's own entry point.
    #[test]
    fn a_raw_test_uses_no_rustc_harness() {
        // A test without a harness takes no crate type, as in Cargo.
        let raw = lowering_fixture();
        let manifest = fs::read_to_string(raw.root.join("subrosa.toml")).unwrap();
        raw.write("subrosa.toml", &format!("{manifest}harness = false\n"));
        let built = lowered(&raw, &all(), Mode::Build).0;
        let it = action(&built, "<it Test>");
        assert!(
            it.contains("tests/it.rs") && !it.contains("--crate-type") && !it.contains("--test"),
            "{it}"
        );
    }

    /// The judgement of `vars` for the plan of all crates of `scratch`.
    fn judged(scratch: &mut Scratch, vars: &[(&str, &str)]) -> Result<Option<Diagnostic>, Vec<Diagnostic>> {
        scratch.env.vars.clear();
        (scratch.env.vars).extend(
            vars.iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        );
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::super::plan(runtime, &scratch.request(), &all(), Mode::Build).await);
        answer.result.map(|planned| planned.ignored)
    }

    /// Contract: a variable of Cargo that asks for a check which the run does not make stops the run with SR4037. The
    /// check is a denied lint, a cfg, a target, a target feature, the panic strategy, an overflow check, a sanitizer, or
    /// another toolchain. The error gives the form for this run and the form for the root manifest, and a form of a list
    /// keeps the items of the profile. Of two variables that set one key, the one that Cargo takes counts. Catches a run
    /// that passes without the check, and a form that drops a flag of the project. Oracle: the Cargo
    /// reference for each variable, and the keys of the manifest, by hand.
    #[test]
    fn a_shell_value_that_asks_for_a_check_stops_the_run() {
        let mut scratch = lowering_fixture();
        let manifest = fs::read_to_string(scratch.root.join("subrosa.toml")).unwrap();
        let flags = "\n[profile.dev]\nrustflags = [\"-Zthreads=2\"]\n";
        scratch.write("subrosa.toml", &format!("{manifest}{flags}"));
        let pinned = "`inherits = \"dev\"` and `cfg = [\"loom\"]` in `[profile.loom]`, and pass `--profile loom`";
        let deny = ("--set 'lints.warnings=\"deny\"'", "`warnings = \"deny\"` in `[lints]`");
        let feature = "\"-Zthreads=2\", \"-C\", \"target-feature=+avx2\"";
        let feature = (
            &*format!("--set 'profile.dev.rustflags=[{feature}]'"),
            &*format!("`rustflags = [{feature}]` in `[profile.dev]`"),
        );
        for (vars, variable, what, run, root) in [
            (
                &[("RUSTFLAGS", "-D warnings")][..],
                "RUSTFLAGS",
                "`-D warnings`",
                deny.0,
                deny.1,
            ),
            (
                &[("CARGO_BUILD_WARNINGS", "deny")],
                "CARGO_BUILD_WARNINGS",
                "`warnings = \"deny\"`",
                deny.0,
                deny.1,
            ),
            (
                &[("CARGO_BUILD_RUSTFLAGS", "-Dclippy::dbg-macro")],
                "CARGO_BUILD_RUSTFLAGS",
                "`-Dclippy::dbg-macro`",
                "--set 'lints.clippy.dbg_macro=\"deny\"'",
                "`dbg_macro = \"deny\"` in `[lints.clippy]`",
            ),
            (
                &[
                    ("RUSTFLAGS", "-D warnings"),
                    ("CARGO_ENCODED_RUSTFLAGS", "--cfg\u{1f}loom"),
                ],
                "CARGO_ENCODED_RUSTFLAGS",
                "`--cfg loom`",
                "--set 'profile.dev.cfg=[\"loom\"]'",
                pinned,
            ),
            (
                &[("CARGO_BUILD_TARGET", "wasm32-unknown-unknown")],
                "CARGO_BUILD_TARGET",
                "the target `wasm32-unknown-unknown`",
                "--target wasm32-unknown-unknown",
                "`default-target = \"wasm32-unknown-unknown\"`",
            ),
            (
                &[("CARGO_PROFILE_DEV_PANIC", "abort")],
                "CARGO_PROFILE_DEV_PANIC",
                "`panic = \"abort\"`",
                "--set 'profile.dev.panic=\"abort\"'",
                "`panic = \"abort\"` in `[profile.dev]`",
            ),
            (
                &[("CARGO_PROFILE_DEV_OVERFLOW_CHECKS", "false")],
                "CARGO_PROFILE_DEV_OVERFLOW_CHECKS",
                "`overflow-checks = false`",
                "--set 'profile.dev.overflow-checks=false'",
                "`overflow-checks = false` in `[profile.dev]`",
            ),
            (
                &[("CARGO_TARGET_X86_64_UNKNOWN_TEST_RUSTFLAGS", "-C target-feature=+avx2")],
                "CARGO_TARGET_X86_64_UNKNOWN_TEST_RUSTFLAGS",
                "`-C target-feature=+avx2`",
                feature.0,
                feature.1,
            ),
            (
                &[("RUSTFLAGS", "-Zsanitizer=address")],
                "RUSTFLAGS",
                "`-Zsanitizer=address`",
                "--sanitize address",
                "",
            ),
            (
                &[("RUSTUP_TOOLCHAIN", "beta")],
                "RUSTUP_TOOLCHAIN",
                "the toolchain `beta`",
                "",
                "`channel = \"beta\"` in `[toolchain]`",
            ),
        ] {
            let message = format!("`{variable}` asks for {what}, which this run does not take");
            let mut error = Diagnostic::error("SR4037", message).note(
                "a run of Cargo takes it and subrosa does not read the variable, so this run could pass where Cargo fails",
            );
            if !run.is_empty() {
                error = error.help(format!("for this run, pass `{run}`"));
            }
            if !root.is_empty() {
                error = error.help(format!("in the root `subrosa.toml`, write {root}"));
            }
            if variable == "RUSTUP_TOOLCHAIN" {
                error = error.help("to compile with the toolchain of the project, unset the variable");
            }
            assert_eq!(judged(&mut scratch, vars), Err(vec![error]), "{vars:?}");
        }
    }

    /// Contract: a value that the run makes already gives no message, so one CI file serves Cargo and subrosa. A variable
    /// that Cargo or a proxy of rustup sets for its child gives none either. Catches a migrated project that its own CI
    /// file stops, a build script of Cargo that cannot run subrosa, and an editor whose rust-analyzer comes from rustup.
    /// Oracle: the manifest of the fixture, the Cargo reference for the variables of a build script, and
    /// `rustup run nightly env` of rustup 1.29.4, which prints `RUST_RECURSION_COUNT` and `RUSTUP_TOOLCHAIN`.
    #[test]
    fn a_shell_value_that_the_run_makes_gives_no_message() {
        let mut scratch = lowering_fixture();
        let manifest = fs::read_to_string(scratch.root.join("subrosa.toml")).unwrap();
        let more = "\n[profile.dev]\ncfg = [\"loom\"]\nrustflags = [\"-Ctarget-feature=+avx2\"]\n";
        scratch.write("subrosa.toml", &format!("{manifest}{more}"));
        for vars in [
            &[("RUSTFLAGS", " \t")][..],
            &[(
                "RUSTFLAGS",
                "-D unsafe-code --cfg loom -C target_feature=+avx2 -C panic=unwind",
            )],
            &[
                ("CARGO_BUILD_TARGET", "x86_64-unknown-test"),
                ("CARGO_PROFILE_DEV_DEBUG_ASSERTIONS", "true"),
            ],
            &[
                ("CARGO", "/bin/cargo"),
                ("CARGO_ENCODED_RUSTFLAGS", "-Dwarnings"),
                ("RUSTC", "/bin/rustc"),
                ("RUSTUP_TOOLCHAIN", "beta"),
            ],
            &[("RUST_RECURSION_COUNT", "1"), ("RUSTUP_TOOLCHAIN", "beta")],
        ] {
            assert_eq!(judged(&mut scratch, vars), Ok(None), "{vars:?}");
        }
    }

    /// Contract: all variables that change only the speed or the output of a build share one warning, SR4004, and the plan
    /// stays intact. The warning gives the home of each flag. Catches a flag that reaches the invocation, one warning for
    /// each variable, an optimization that stops a run, and a home that gives the linker script of a chip to each build
    /// script. Oracle: the plan with no variable, and the Cargo reference for each one.
    #[test]
    fn ambient_rustflags_preserve_the_build_plan() {
        let scratch = lowering_fixture();
        let (built, _, _) = lowered(&scratch, &all(), Mode::Build);
        let mut flags = lowering_fixture();
        for (name, value) in [
            ("RUSTFLAGS", "-C opt-level=3 -C link-arg=-s"),
            ("CARGO_INCREMENTAL", "0"),
            ("CARGO_PROFILE_DEV_DEBUG", "0"),
            ("CARGO_TARGET_X86_64_UNKNOWN_TEST_LINKER", "clang"),
            ("CARGO_TERM_COLOR", "always"),
            ("RUSTC_WRAPPER", "sccache"),
        ] {
            flags.env.vars.insert(name.to_owned(), value.to_owned());
        }
        let (unchanged, ignored, _) = lowered(&flags, &all(), Mode::Build);
        assert_eq!(unchanged, built);
        let message = "this run ignores `RUSTFLAGS`, `CARGO_PROFILE_DEV_DEBUG`, \
                       `CARGO_TARGET_X86_64_UNKNOWN_TEST_LINKER`, `CARGO_INCREMENTAL`, `CARGO_TERM_COLOR`, `RUSTC_WRAPPER`";
        assert_eq!(
            ignored,
            Some(
                Diagnostic::warning("SR4004", message)
                    .note("none of them adds a check to a run of Cargo")
                    .note("the home of `-C opt-level` is the profile key `opt-level`")
                    .note("the home of `-C link-arg=-s` is the `rustflags` of a profile")
            )
        );
        let target = Some("x86_64-unknown-test".to_owned());
        let (_, ignored, _) = lowered(&flags, &Request { target, ..all() }, Mode::Build);
        let home = "the home of `-C link-arg=-s` is the `rustflags` of `[target.x86_64-unknown-test]`";
        assert_eq!(ignored.unwrap().notes.last().unwrap(), home);
    }

    /// Apple host tools avoid a separate strip process while the target library strips its debug information.
    /// The fixture declares an Apple host. Only the target library should receive `-C strip=debuginfo`.
    #[test]
    fn apple_host_tools_skip_separate_stripping() {
        let apple = lowering_fixture();
        apple.write(
            "opt/rust/bin/rustc.x86_64-unknown-test",
            "target_family=\"unix\"\ntarget_vendor=\"apple\"\nunix\n",
        );
        let released = lowered(&apple, &release(), Mode::Build).0;
        let strips = |label: &str| action(&released, label).contains("-C strip=debuginfo");
        assert_eq!(
            (strips("<derive ProcMacro>"), strips("<app Build>"), strips("<app Lib>")),
            (false, false, true)
        );
    }

    /// Member, dependency, and host compiles use their explicit codegen counts.
    /// The manifest assigns 16 units to members, 8 to dependencies, and 256 to host tools. A class mix-up
    /// changes these flags.
    #[test]
    fn each_profile_class_supplies_its_codegen_units() {
        let scratch = lowering_fixture();
        let manifest = fs::read_to_string(scratch.root.join("subrosa.toml")).unwrap();
        let manifest = manifest.replace("[profile.dev.deps]\n", "[profile.dev.deps]\ncodegen-units = 8\n");
        scratch.write(
            "subrosa.toml",
            &format!("{manifest}\n[profile.dev]\ncodegen-units = 16\n\n[profile.dev.host]\ncodegen-units = 256\n"),
        );
        let explicit = lowered(&scratch, &all(), Mode::Build).0;
        for (label, count) in [("<app Lib>", "16"), ("<core2 Lib>", "8"), ("<app Build>", "256")] {
            let args = action(&explicit, label).lines().nth(1).unwrap();
            let units: Vec<_> = args
                .split_whitespace()
                .filter_map(|arg| arg.strip_prefix("codegen-units="))
                .collect();
            assert_eq!(units, [count], "{label}");
        }
    }
}

/// Contract: a unit with no debug information takes `-C strip=debuginfo` only when no unit that it reaches through its
/// inputs has debug information, as Cargo decides it (`deps_have_debuginfo`). The walk passes through libraries. A proc
/// macro and the run of a build script link apart, so the walk neither counts nor passes them. The dev profile sets
/// `lto`, which a host unit of Cargo keeps, so the host copy of `mid` takes the line tables of its target copy. Catches
/// a strip that reads only the direct inputs: a build script lost the line tables of a library of its build dependency.
/// The rule made 41 more of the top 1,000 crates build as under Cargo (compat, 2026-12-03). Also catches a release
/// binary that loses the debug information that a package table gives a library behind another one. Also catches a unit
/// that keeps the debug information of the standard library because its proc macro has debug information. Also catches
/// a host library with no debug information under `lto` (tinyvec 1.13.3). Oracle: `cargo build -v` and
/// `cargo build -v --release` of nightly-2026-11-25 with no `--target`, on the Cargo project of [`debug_fixture`]
/// (host-strip, 2026-12-03). In dev, `top` and the build script of `tool` get no `-C strip`, and
/// `derive` gets `-C strip=debuginfo`. In release, `app` and `derive` get no `-C strip`, and `tool` gets
/// `-C strip=debuginfo`.
#[cfg(unix)]
#[test]
fn a_unit_strips_its_debug_information_only_when_no_unit_that_it_reaches_has_any() {
    let scratch = debug_fixture();
    let strips = |profile: &str, labels: [&str; 3]| {
        let actions = debug_actions(&scratch, profile);
        labels.map(|label| {
            let found: Vec<&String> = (actions.iter())
                .filter(|action| action.starts_with(&format!("{label}:")))
                .collect();
            assert_eq!(found.len(), 1, "{label} in {actions:#?}");
            found[0].contains("-C strip=debuginfo")
        })
    };
    assert_eq!(
        [
            strips("dev", ["<top Lib>", "<tool Build>", "<derive ProcMacro>"]),
            strips("release", ["<app Bin>", "<derive ProcMacro>", "<tool Lib>"])
        ],
        [[false, false, true], [false, false, true]]
    );
}

/// Contract: with no `--target`, or with the triple of the host, a host library and the target library with the same
/// settings, features, and inputs compile once, also when the profile sets `lto`. That compile emits object code and
/// bitcode, so the link of the host and the LTO of the target both read it, as Cargo compiles one unit for both.
/// Catches two compiles of each such library under `lto`: one with `-C linker-plugin-lto` for the target, and one
/// with `-C embed-bitcode=no` for the host. Catches a second compile of each such library when the request names the
/// triple of the host.
/// Oracle: `cargo build -v` of nightly-2026-11-25 with no `--target`, on the Cargo project of [`debug_fixture`], gives
/// `mid` and `leaf` one compile each, with neither flag (host-strip, 2026-12-03). With `--target <host>`, the two
/// units of each library have one triple and equal settings, so one invocation gives both (owner, 2026-12-08).
#[cfg(unix)]
#[test]
fn a_host_library_and_its_target_copy_compile_once_under_lto() {
    use crate::{plan::Request, project::CrateKind};
    let scratch = debug_fixture();
    for target in [None, Some("x86_64-unknown-test".to_owned())] {
        let request = Request {
            kinds: vec![CrateKind::Lib, CrateKind::Bin],
            profile: "dev".to_owned(),
            target,
            ..Request::default()
        };
        let actions = lowered(&scratch, &request, Mode::Build).0;
        let compiles = ["<mid Lib>", "<leaf Lib>"].map(|label| {
            let found: Vec<&String> = (actions.iter())
                .filter(|action| action.starts_with(&format!("{label}:")))
                .collect();
            let lto =
                |action: &&String| action.contains("-C linker-plugin-lto") || action.contains("-C embed-bitcode=no");
            (
                found.len(),
                found.windows(2).all(|pair| pair[0] == pair[1]),
                found.iter().any(lto),
            )
        });
        assert_eq!(compiles, [(2, true, false); 2], "{actions:#?}");
    }
}

/// The imported form of a Cargo project, whose `cargo build -v` is the oracle of the debug information of its units:
/// `app` links `mid`, which links `leaf`. `tool` links the proc macro `derive`, and its build script links `top`, which
/// links `mid`. The dev profile sets `lto = "thin"`. In release, the host takes full debug information, and `leaf`
/// takes line tables.
#[cfg(unix)]
fn debug_fixture() -> Scratch {
    let manifest = "[workspace]\nmembers = [\"app\", \"tool\"]\n\n\
                    [profile.dev]\ndebug = \"line-tables\"\nlto = \"thin\"\n\n\
                    [profile.dev.deps]\nopt-level = 0\ndebug = \"line-tables\"\n\n\
                    [profile.release.host]\ndebug = \"full\"\n\n\
                    [profile.release.packages.leaf]\ndebug = \"line-tables\"\n";
    let tool = "[package]\nname = \"tool\"\n\n[deps]\nderive = { path = \"../vendor/derive\" }\n\n\
                [build-deps]\ntop = { path = \"../vendor/top\" }\n";
    let scratch = planning(&[
        ("subrosa.toml", manifest),
        (
            "app/subrosa.toml",
            "[package]\nname = \"app\"\n\n[deps]\nmid = { path = \"../vendor/mid\" }\n",
        ),
        ("app/src/main.rs", ""),
        ("tool/subrosa.toml", tool),
        ("tool/src/lib.rs", ""),
        ("tool/build.rs", ""),
    ]);
    vendored(&scratch, "vendor/leaf", "leaf", "", "");
    vendored(
        &scratch,
        "vendor/mid",
        "mid",
        "",
        "\n[dependencies]\nleaf = { path = \"../leaf\" }\n",
    );
    vendored(
        &scratch,
        "vendor/top",
        "top",
        "",
        "\n[dependencies]\nmid = { path = \"../mid\" }\n",
    );
    vendored(&scratch, "vendor/derive", "derive", "", "\n[lib]\nproc-macro = true\n");
    fs::create_dir_all(scratch.root.join("store")).unwrap();
    scratch.age();
    settle(&scratch);
    scratch
}

/// The actions of a build of the libraries and binaries of `scratch` in `profile`, as [`lowered`] labels them.
#[cfg(unix)]
fn debug_actions(scratch: &Scratch, profile: &str) -> Vec<String> {
    use crate::{plan::Request, project::CrateKind};
    let request = Request {
        kinds: vec![CrateKind::Lib, CrateKind::Bin],
        profile: profile.to_owned(),
        ..Request::default()
    };
    lowered(scratch, &request, Mode::Build).0
}

/// Contract: a build for CI holds the debug data of each compile with code (owner, 2026-12-02). A check keeps the
/// layout of a developer build. An explicit `split-debuginfo` of the profile keeps its own layout, and its link takes no
/// strip. Catches a check of `sr check --all-contexts` on Linux that misses the result of `sr check`, and a Mac binary for
/// CI whose strip deletes the debug map of its explicit `unpacked` layout, its only debug data. Oracle: the layouts of
/// the owner decision, and rustc, whose `-C strip=debuginfo` deletes the debug map of a Mac link.
#[cfg(unix)]
#[test]
fn a_build_for_ci_holds_its_debug_data_unless_it_checks_or_names_a_layout() {
    use crate::{plan::Request, project::CrateKind};
    let scratch = lowering_fixture();
    let dev = Request {
        kinds: vec![CrateKind::Lib, CrateKind::Bin],
        ..Request::default()
    };
    let ci = Request {
        once: true,
        ..dev.clone()
    };
    let action = |actions: Vec<String>, label: &str| -> String {
        let prefix = format!("{label}:");
        actions.into_iter().find(|action| action.starts_with(&prefix)).unwrap()
    };
    let check = |request: &Request| action(lowered(&scratch, request, Mode::Check).0, "<core2 Lib>");
    let checked = check(&ci);
    assert!(checked.contains(" -C split-debuginfo=unpacked "), "{checked}");
    assert_eq!(checked, check(&dev));
    // The toolchain probe of a store stays, so the Mac facts take a fixture of their own.
    let mac = lowering_fixture();
    mac.write(
        "opt/rust/bin/rustc.x86_64-unknown-test",
        "target_family=\"unix\"\ntarget_vendor=\"apple\"\nunix\n",
    );
    let link = || action(lowered(&mac, &ci, Mode::Build).0, "<app Bin>");
    let packed = link();
    assert!(
        packed.contains(" -C split-debuginfo=packed -C strip=debuginfo "),
        "{packed}"
    );
    let manifest = fs::read_to_string(mac.root.join("subrosa.toml")).unwrap();
    mac.write(
        "subrosa.toml",
        &format!("{manifest}\n[profile.dev]\nrustflags = [\"-Csplit-debuginfo=unpacked\"]\n"),
    );
    let explicit = link();
    assert!(explicit.contains(" -Csplit-debuginfo=unpacked"), "{explicit}");
    assert!(!explicit.contains("strip="), "{explicit}");
}

/// Values by the label of their action, as in [`lowered`].
#[cfg(unix)]
type Labeled = Vec<(String, B3)>;

/// The action graph of `plan` in `mode`. Each row starts `label: needs [label Artifact, …]`. Adds `final` for keyed
/// actions, `processes` for process starters, and reasons for uncached actions. Also the key of each final action, by
/// label, and the unit ID of each unit, by label. Labels as in [`lowered`].
#[cfg(unix)]
fn graph(scratch: &Scratch, plan: &crate::plan::Request, mode: Mode) -> (Vec<String>, Labeled, Labeled) {
    use std::fmt::Write as _;
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::plan(runtime, &scratch.request(), plan, mode).await);
    let planned = answer.result.unwrap();
    let names = planned.names.read();
    let (units, actions) = (&planned.units, &planned.actions);
    let label = |action: usize| {
        let (unit, run) = actions.unit(action);
        let u = &units.units[unit];
        let harness = if u.harness { " test" } else { "" };
        if run {
            format!("<run {}>", names.text(u.package))
        } else if u.kind == crate::project::CrateKind::Build {
            format!("<{} Build>", names.text(u.package))
        } else {
            format!("<{} {:?}{harness}>", names.text(u.krate), u.kind)
        }
    };
    let mut graph = Vec::new();
    let mut keys = Vec::new();
    for index in 0..actions.len() {
        let edges = actions.needs(units, index);
        let mut key = actions.key(units, &names, index, &edges);
        actions.lower(units, &names, index, &mut key);
        let digest = key.map(crate::plan::Key::finish);
        let needs: Vec<String> = (edges.iter())
            .map(|need| format!("{} {:?}", label(need.action as usize), need.artifact))
            .collect();
        let contract = actions.contract(units, &names, index);
        let mut line = format!("{}: needs [{}]", label(index), needs.join(", "));
        if digest.is_some() {
            line.push_str(" final");
        }
        if contract.processes {
            line.push_str(" processes");
        }
        if let Some(reason) = contract.uncached {
            write!(line, " uncached: {reason}").unwrap();
        }
        graph.push(line);
        keys.extend(digest.map(|digest| (label(index), digest)));
    }
    graph.sort();
    keys.sort();
    let mut ids: Labeled = (0..units.units.len())
        .map(|unit| (label(unit), units.units[unit].id))
        .collect();
    ids.sort();
    (graph, keys, ids)
}

/// Contract: each action needs the artifacts of others before it starts. A library and each target unit
/// in `check` read the metadata of the libraries that they link, and a linked crate their libraries. A proc macro is
/// always a library. Compiles need their build-script runs. Runs need their compiled scripts and linked packages'
/// runs with `links`. A test needs no binary to compile. Actions without dependencies have keys containing no machine
/// paths. Host-unit keys match in `check` and `build`. Profile settings change target keys. Compiler changes affect
/// all keys. A link starts the linker, and on these hosts its linker lists its inputs, so it is not uncached. A lint
/// level changes no unit ID and no invocation. A `cfg` that a member passes to one dependency changes the IDs of the
/// units of that dependency and of their dependents only. Catches incorrect artifact waits, lost edges, keys before
/// inputs are known, machine paths in keys, omitted settings, and contracts hiding processes. Oracle: the action graph
/// and the unit rules for IDs, applied by hand to the fixture.
#[cfg(unix)]
#[test]
fn actions_need_artifacts_and_final_actions_have_keys() {
    use crate::{plan::Request, project::CrateKind};
    let scratch = lowering_fixture();
    let all = Request {
        kinds: vec![CrateKind::Lib, CrateKind::Bin, CrateKind::Test],
        ..Request::default()
    };
    let (built, keys, ids) = graph(&scratch, &all, Mode::Build);
    let link = "processes";
    let incremental = "uncached: an incremental compile reads the private state of its slot";
    let linked = "<run app> Run, <app Lib> Library, <core2 Lib> Library, <derive ProcMacro> Library";
    assert_eq!(
        built,
        [
            format!("<app Bin test>: needs [{linked}] {link} {incremental}"),
            format!("<app Bin>: needs [{linked}] {link} {incremental}"),
            format!("<app Build>: needs [] final {link}"),
            format!(
                "<app Lib test>: needs [<run app> Run, <core2 Lib> Library, <derive ProcMacro> Library] {link} \
                 {incremental}"
            ),
            format!(
                "<app Lib>: needs [<run app> Run, <core2 Lib> Metadata, <derive ProcMacro> Library] processes {incremental}"
            ),
            format!("<core2 Build>: needs [] final {link}"),
            "<core2 Lib>: needs [<run core2> Run, <fastmath Lib> Metadata, <libm Lib> Metadata]".to_owned(),
            format!("<derive ProcMacro>: needs [] final {link}"),
            "<fastmath Lib>: needs [] final".to_owned(),
            format!("<it Test test>: needs [{linked}] {link} {incremental}"),
            "<libm Lib>: needs [] final".to_owned(),
            "<run app>: needs [<app Build> Executable, <run core2> Run] processes".to_owned(),
            "<run core2>: needs [<core2 Build> Executable] processes".to_owned(),
        ]
    );
    let finals: Vec<&str> = keys.iter().map(|(label, _)| label.as_str()).collect();
    assert_eq!(
        finals,
        [
            "<app Build>",
            "<core2 Build>",
            "<derive ProcMacro>",
            "<fastmath Lib>",
            "<libm Lib>"
        ]
    );
    let (checked, check_keys, _) = graph(&scratch, &all, Mode::Check);
    let read = "<run app> Run, <app Lib> Metadata, <core2 Lib> Metadata, <derive ProcMacro> Library";
    assert_eq!(checked[1], format!("<app Bin>: needs [{read}] processes {incremental}"));
    let host = |key| check_keys.contains(key);
    assert!(
        keys[..3].iter().all(host),
        "a host unit has one key in check and build: {check_keys:?}"
    );
    assert!(!check_keys.contains(&keys[3]), "a target unit checks");
    assert_eq!(graph(&lowering_fixture(), &all, Mode::Build).1, keys);
    let release = Request {
        profile: "release".to_owned(),
        ..all.clone()
    };
    assert_ne!(graph(&scratch, &release, Mode::Build).1[3], keys[3]);
    let compiler = lowering_fixture();
    compiler.toolchain("opt/rust", "1.91.0", "");
    let rebuilt = graph(&compiler, &all, Mode::Build).1;
    assert!(
        rebuilt
            .iter()
            .zip(&keys)
            .all(|(after, before)| after.0 == before.0 && after.1 != before.1)
    );
    let manifest = fs::read_to_string(scratch.root.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &manifest.replace("unsafe_code = \"deny\"", "unsafe_code = \"warn\""),
    );
    assert_eq!(graph(&scratch, &all, Mode::Build).2, ids);
    let lowering = lowered(&scratch, &all, Mode::Build).0;
    scratch.write("subrosa.toml", &manifest);
    assert_eq!(lowering, lowered(&scratch, &all, Mode::Build).0);
    scratch.write("subrosa.toml", &manifest.replace(", cfg = [\"simd\"]", ""));
    let after = graph(&scratch, &all, Mode::Build).2;
    let changed: Vec<&str> = (after.iter().zip(&ids))
        .filter(|(after, before)| after.1 != before.1)
        .map(|(after, _)| after.0.as_str())
        .collect();
    assert_eq!(
        changed,
        [
            "<app Bin test>",
            "<app Bin>",
            "<app Lib test>",
            "<app Lib>",
            "<core2 Build>",
            "<core2 Lib>",
            "<it Test test>"
        ]
    );
}

/// Contract: a plan, build, and its tests finish while another job interns names.
/// Catches a second name read while the planner, an invocation, or a run holds the read lock.
/// Oracle: the fixture has one passing unit test and one passing doctest, each with the literal answer 42.
#[test]
fn a_build_and_its_tests_finish_while_names_are_interned() {
    use crate::exec::Case;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let flags = vec!["\"-Zthreads=1\""; 256].join(", ");
        let deps: String = (0..64)
            .map(|index| format!("util{index} = {{ package = \"util\", path = \"util\", when = \"cfg(all())\" }}\n"))
            .collect();
        let manifest = format!(
            "[workspace]\nmembers = [\"util\"]\n\n[package]\nname = \"app\"\n\n[deps]\n{deps}\n[toolchain]\nchannel = \"{}\"\n\n[profile.dev]\nrustflags = [{flags}]\n",
            crate::pinned::channel()
        );
        let mut scratch = Scratch::new(&[
            ("subrosa.toml", &manifest),
            (
                "src/lib.rs",
                "/// ```\n/// assert_eq!(app::answer(), 42);\n/// ```\npub fn answer() -> u8 { util0::answer() }\n#[test]\nfn answer_is_42() { assert_eq!(answer(), 42); }\n",
            ),
            (
                "util/subrosa.toml",
                "[package]\nname = \"util\"\n\n[crates.util]\nkind = \"lib\"\ntest = false\ndoctest = false\n",
            ),
            ("util/src/lib.rs", "pub fn answer() -> u8 { 42 }\n"),
        ]);
        scratch.set.push((
            format!("toolchains.{}", crate::pinned::channel()),
            std::path::PathBuf::from(crate::pinned::sysroot()).display().to_string(),
        ));
        scratch.env = Variables::of_process();
        let tests = crate::exec::Tests {
            env: scratch
                .env
                .vars
                .iter()
                .map(|(name, value)| (name.clone(), value.into()))
                .collect(),
            ..Default::default()
        };
        let stopped = Arc::new(AtomicBool::new(false));
        let mut writer = None;
        let answer = rt::Runtime::new().unwrap().run(async |runtime| {
            built(
                runtime,
                &scratch.request(),
                (
                    async |session: &mut Session, _: &Root| {
                        let names = Arc::clone(session.engine.names());
                        let stopped = Arc::clone(&stopped);
                        writer = Some(std::thread::spawn(move || {
                            while !stopped.load(Ordering::Relaxed) {
                                names.intern("concurrent-name").unwrap();
                                std::thread::yield_now();
                            }
                        }));
                        Ok((
                            crate::plan::Request {
                                kinds: vec![project::CrateKind::Test],
                                tests: true,
                                ..Default::default()
                            },
                            None,
                        ))
                    },
                    crate::toolchain::Mode::Build,
                    false,
                ),
                (false, None, Some(tests)),
            )
            .await
        });
        stopped.store(true, Ordering::Relaxed);
        if let Some(writer) = writer {
            writer.join().unwrap();
        }
        let build = answer.result.unwrap();
        build.outcome.unwrap();
        let mut cases: Vec<_> = build
            .report
            .tests
            .unwrap()
            .ran
            .iter()
            .flat_map(|(_, run)| {
                run.cases
                    .iter()
                    .map(move |(name, case)| (run.package.clone(), name.replace('\\', "/"), *case))
            })
            .collect();
        cases.sort_by(|left, right| left.1.cmp(&right.1));
        send.send(cases).unwrap();
    });
    assert_eq!(
        receive
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the build or its tests block a name writer"),
        [
            ("app".to_owned(), "answer_is_42".to_owned(), Case::Passed),
            (
                "app".to_owned(),
                "src/lib.rs - answer (line 1)".to_owned(),
                Case::Passed
            ),
        ]
    );
}

/// The steps of the doc request `plan` that the request documents, in plan order, and the warnings of the plan.
/// A step is its crate, the version of its package, its kind, its role, its class, and the crates of the
/// steps that it waits for. Then its program and directory, its arguments, and its variables in name order. Symbols
/// render as in `lowered`, and `#crate` shows the first eight bytes of a unit ID in hexadecimal. A warning is its code,
/// its message, its notes, and its help.
#[cfg(unix)]
fn documented(scratch: &Scratch, plan: &crate::plan::Request) -> (Vec<String>, Vec<String>) {
    use crate::toolchain::Symbol;
    let answer = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| super::plan(runtime, &scratch.request(), plan, Mode::Check).await);
    let planned = answer.result.unwrap();
    let names = planned.names.read();
    let (units, actions) = (&planned.units.units, &planned.actions);
    let hexes = unit_labels(units, &names);
    let text = |arg: Arg<'_>| {
        let text = match arg {
            Arg::Text(text) => text.to_owned(),
            Arg::At { before, at, after } => {
                let at = match at {
                    Symbol::Output(action) | Symbol::Link(action) => {
                        let (unit, run) = actions.unit(action as usize);
                        let u = &units[unit];
                        match run {
                            true => format!("<run {}>", names.text(u.package)),
                            false => format!("<{} {:?}>", names.text(u.krate), u.kind),
                        }
                    }
                    symbol => format!("<{}>", symbol.name()),
                };
                format!("{before}{at}{after}")
            }
        };
        (hexes.iter()).fold(text, |text, (hex, name)| text.replace(hex, name))
    };
    let steps = (actions.steps.iter().enumerate())
        .filter(|(_, step)| step.requested)
        .map(|(index, step)| {
            let u = &units[step.unit.index()];
            let mut texts = Texts::new(&text);
            actions.doc(&planned.units, &names, index, &mut texts);
            texts.env.sort();
            let after: Vec<&str> = (step.after.iter())
                .map(|&other| names.text(units[actions.steps[other as usize].unit.index()].krate))
                .collect();
            format!(
                "{} {} {:?} {:?} {} after [{}]: {} in {}\n{}\n{}",
                names.text(u.krate),
                actions.version(step.unit.index()),
                u.kind,
                u.role,
                if step.shared { "shared" } else { "local" },
                after.join(", "),
                texts.program,
                texts.dir,
                texts.args.join(" "),
                texts.env.join(" ")
            )
        })
        .collect();
    let warnings = (planned.warnings.iter())
        .map(|warning| {
            let parts = [warning.code.to_owned(), warning.message.clone()].into_iter();
            let parts = parts.chain(warning.notes.iter().cloned());
            let parts = parts.chain(warning.help.iter().map(|help| format!("help: {help}")));
            parts.collect::<Vec<_>>().join("; ")
        })
        .collect();
    (steps, warnings)
}

/// The first line of each step of `documented`: its crate, version, kind, role, class, and the steps that it waits for.
#[cfg(unix)]
fn labels(steps: &[String]) -> Vec<&str> {
    (steps.iter())
        .map(|step| step.split(": ").next().unwrap_or_default())
        .collect()
}

/// Contract: each step runs rustdoc as Cargo runs it for its crate. A member
/// library takes its crate root from the root, the metadata of each library that it links, its features and cfgs, and
/// its lints of rustc and of rustdoc as its compile takes them: a deny as a warn, and no lint of Clippy. A dependency
/// caps its lints. Each local step writes the doc directory, with the version of its package. Its environment is that
/// of the compile of its unit, with the `OUT_DIR` of its build script and no `CARGO_PRIMARY_PACKAGE`, which Cargo sets in
/// `prepare_rustc` alone. A binary with the crate name of its library is
/// no root. Catches a program other than rustdoc, an `.rlib` extern, and an extern of the crate itself. Catches a
/// missing lint of rustdoc, a lint of Clippy, and a missing cap. Catches a missing version, a missing variable, and a
/// documented binary of the name of its library. Oracle: `prepare_rustdoc` and `rustdoc_process` of Cargo 0.100.0, the rules of `sr doc`, and the compile
/// environment of the lowering (`build_abi`), applied by hand to the fixture.
#[cfg(unix)]
#[test]
fn each_step_lowers_to_the_rustdoc_of_cargo() {
    let scratch = lowering_fixture();
    let manifest = fs::read_to_string(scratch.root.join("subrosa.toml")).unwrap();
    scratch.write(
        "subrosa.toml",
        &manifest.replace(
            "[lints.clippy]",
            "[lints.rustdoc]\nbroken_intra_doc_links = \"deny\"\n\n[lints.clippy]",
        ),
    );
    scratch.age();
    settle(&scratch);
    let (steps, warnings) = documented(&scratch, &crate::plan::Request::default().documented(true, false));
    assert!(warnings.is_empty(), "{warnings:?}");
    let line = |parts: &[&str]| parts.join(" ");
    let common = "--error-format=json --json=diagnostic-rendered-ansi -o <doc>";
    let checks = "--check-cfg cfg(docsrs,test) --check-cfg cfg(feature, values(";
    let vendored = |name: &str| {
        format!(
            "CARGO=<cargo> CARGO_CRATE_NAME={name} CARGO_MANIFEST_DIR=<root>/vendor/{name} \
             CARGO_MANIFEST_PATH=<root>/vendor/{name}/Cargo.toml CARGO_PKG_AUTHORS= CARGO_PKG_DESCRIPTION= \
             CARGO_PKG_HOMEPAGE= CARGO_PKG_LICENSE= CARGO_PKG_LICENSE_FILE= CARGO_PKG_NAME={name} CARGO_PKG_README= \
             CARGO_PKG_REPOSITORY= CARGO_PKG_RUST_VERSION= CARGO_PKG_VERSION=1.0.0 CARGO_PKG_VERSION_MAJOR=1 \
             CARGO_PKG_VERSION_MINOR=0 CARGO_PKG_VERSION_PATCH=0 CARGO_PKG_VERSION_PRE="
        )
    };
    let fastmath = line(&[
        "vendor/fastmath/src/lib.rs --crate-name fastmath --edition=2021 --crate-type lib",
        "--target x86_64-unknown-test",
        &format!("{checks})) {common} -C metadata=#fastmath --cap-lints allow --crate-version 1.0.0"),
    ]);
    let libm = line(&[
        "vendor/libm/src/lib.rs --crate-name libm --edition=2021 --crate-type lib --target x86_64-unknown-test",
        &format!("--cfg feature=\"fast\" {checks}\"fast\")) {common} -C metadata=#libm --cap-lints allow"),
        "--crate-version 1.0.0",
    ]);
    let core2 = line(&[
        "vendor/core2/src/lib.rs --crate-name core2 --edition=2021 --crate-type lib --target x86_64-unknown-test",
        "--cfg feature=\"default\" --cfg feature=\"libm\" --cfg simd",
        &format!("{checks}\"default\", \"libm\"))"),
        "-L dependency=<fastmath Lib> -L dependency=<libm Lib>",
        "--extern fast_math=<fastmath Lib>/libfastmath-#fastmath.rmeta --extern libm=<libm Lib>/liblibm-#libm.rmeta",
        &format!("{common} -C metadata=#core2 --cap-lints allow --crate-version 1.0.0"),
    ]);
    let derive = line(&[
        "vendor/derive/src/lib.rs --crate-name derive --edition=2021 --crate-type proc-macro",
        &format!("--target x86_64-unknown-test {checks})) --extern proc_macro {common} -C metadata=#derive"),
        "--cap-lints allow --crate-version 1.0.0",
    ]);
    let app = line(&[
        "src/lib.rs --crate-name app --edition=2024 --crate-type lib --target x86_64-unknown-test",
        &format!("--cfg feature=\"default\" --cfg feature=\"fast\" {checks}\"default\", \"fast\"))"),
        "--check-cfg cfg(nightly) --check-cfg cfg(mode, values(\"a\", \"b\"))",
        "-L dependency=<fastmath Lib> -L dependency=<libm Lib> -L dependency=<core2 Lib>",
        "-L dependency=<derive ProcMacro> --extern core2=<core2 Lib>/libcore2-#core2.rmeta",
        &format!("--extern derive=<derive ProcMacro>/libderive-#derive.so {common} -C metadata=#app"),
        "--warn=rustdoc::broken_intra_doc_links --allow=dead_code --warn=unsafe_code --crate-version 1.2.3-beta.1",
    ]);
    let app_env = line(&[
        "CARGO=<cargo> CARGO_CRATE_NAME=app CARGO_MANIFEST_DIR=<root> CARGO_MANIFEST_PATH=<root>/subrosa.toml",
        "CARGO_PKG_AUTHORS= CARGO_PKG_DESCRIPTION=An app CARGO_PKG_HOMEPAGE=https://app.test CARGO_PKG_LICENSE=MIT",
        "CARGO_PKG_LICENSE_FILE=LICENSE CARGO_PKG_NAME=app CARGO_PKG_README= CARGO_PKG_REPOSITORY=",
        "CARGO_PKG_RUST_VERSION= CARGO_PKG_VERSION=1.2.3-beta.1 CARGO_PKG_VERSION_MAJOR=1 CARGO_PKG_VERSION_MINOR=2",
        "CARGO_PKG_VERSION_PATCH=3 CARGO_PKG_VERSION_PRE=beta.1",
        "OUT_DIR=<run app>/debug/build/app-#build-script-build/out",
    ]);
    let core2_env = vendored("core2") + " OUT_DIR=<run core2>/debug/build/core2-#build-script-build/out";
    let step = |label: &str, args: &str, env: &str| format!("{label}: <rustdoc> in <root>\n{args}\n{env}");
    assert_eq!(
        steps,
        [
            step(
                "fastmath 1.0.0 Lib Target local after []",
                &fastmath,
                &vendored("fastmath")
            ),
            step("libm 1.0.0 Lib Target local after []", &libm, &vendored("libm")),
            step(
                "core2 1.0.0 Lib Target local after [fastmath, libm]",
                &core2,
                &core2_env
            ),
            step(
                "derive 1.0.0 ProcMacro Host local after []",
                &derive,
                &vendored("derive")
            ),
            step(
                "app 1.2.3-beta.1 Lib Target local after [fastmath, libm, core2, derive]",
                &app,
                &app_env
            ),
        ]
    );
}

/// Contract (and The context): the docs hold one crate of each crate name, as
/// `remove_duplicate_doc` of Cargo 0.100.0 keeps it. A unit of the host role goes beside one of the target, and two
/// units of the host role leave their name with no docs. Of the crates that stay, the crate of a member stays over
/// another crate, else the first crate in plan order. SR4027 names each crate that the docs leave out, and its help
/// comes only for a crate of a member. A binary with the crate name of its library is no root, and each other root
/// binary documents its private items. `-p a` runs the local steps of the crates that `a` reaches, and the choice of
/// each name stays. With `--no-deps`, only the root crates run. Catches a crate that the doc directory holds twice, a
/// host unit that stays, a member that another crate replaces, a removed crate that a step waits for, a help that
/// names a crate that the user cannot rename, and a choice that `-p` changes. Oracle: the rules of
/// `remove_duplicate_doc`, read from its source, and the rules of `sr doc`, applied by hand to the fixture. Plan order
/// puts each unit after its inputs, and the members in their order.
#[cfg(unix)]
#[test]
fn the_docs_hold_one_crate_of_each_name() {
    let member = |name: &str, rest: &str| {
        (
            format!("{name}/subrosa.toml"),
            format!("[package]\nname = \"{name}\"\n{rest}"),
        )
    };
    let tool = "\n[crates.tool]\nkind = \"bin\"\npath = \"src/tool.rs\"\n";
    let (a, b, m, twin) = (
        member(
            "a",
            "\n[deps]\nshared = { path = \"../vendor/shared\" }\ndup-one = { path = \"../vendor/dup-one\" }\n\
             x = { path = \"../vendor/x\" }\n",
        ),
        member(
            "b",
            &format!("\n[deps]\ndup-two = {{ path = \"../vendor/dup-two\" }}\n{tool}"),
        ),
        member(
            "m",
            "\n[deps]\nshared = { path = \"../vendor/shared\" }\none = { path = \"../vendor/host-one\" }\n\
             two = { path = \"../vendor/host-two\" }\n\n[crates.m]\nkind = \"proc-macro\"\n",
        ),
        member("twin", tool),
    );
    let scratch = planning(&[
        (
            "subrosa.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"m\", \"twin\"]\n",
        ),
        (&a.0, &a.1),
        (&b.0, &b.1),
        (&m.0, &m.1),
        (&twin.0, &twin.1),
        ("a/src/lib.rs", ""),
        ("b/src/lib.rs", ""),
        ("b/src/main.rs", ""),
        ("b/src/tool.rs", ""),
        ("m/src/lib.rs", ""),
        ("twin/src/lib.rs", ""),
        ("twin/src/tool.rs", ""),
    ]);
    vendored(&scratch, "vendor/shared", "shared", "", "");
    vendored(&scratch, "vendor/dup-one", "dup-one", "", "\n[lib]\nname = \"dup\"\n");
    vendored(&scratch, "vendor/dup-two", "dup-two", "", "\n[lib]\nname = \"dup\"\n");
    vendored(&scratch, "vendor/x", "x", "", "\n[lib]\nname = \"twin\"\n");
    vendored(
        &scratch,
        "vendor/host-one",
        "host-one",
        "",
        "\n[lib]\nname = \"host\"\n",
    );
    vendored(
        &scratch,
        "vendor/host-two",
        "host-two",
        "",
        "\n[lib]\nname = \"host\"\n",
    );
    scratch.age();
    settle(&scratch);
    let documented = |request: crate::plan::Request| documented(&scratch, &request);
    let (all, warnings) = documented(crate::plan::Request::default().documented(true, false));
    assert_eq!(
        labels(&all),
        [
            "shared 1.0.0 Lib Target local after []",
            "dup 1.0.0 Lib Target local after []",
            "a 0.0.0 Lib Target local after [shared, dup]",
            "b 0.0.0 Lib Target local after [dup]",
            "tool 0.0.0 Bin Target local after [dup, b]",
            "m 0.0.0 ProcMacro Host local after [shared]",
            "twin 0.0.0 Lib Target local after [a]",
        ]
    );
    let note = |krate: &str, package: &str| {
        format!(
            "the crate `{krate}` of `{package}` has the same crate name, and the doc directory holds one crate of each name"
        )
    };
    assert_eq!(
        warnings,
        [
            format!(
                "SR4027; the docs leave out the crate `twin` of `x 1.0.0`; {}",
                note("twin", "twin 0.0.0")
            ),
            format!(
                "SR4027; the docs leave out the crate `dup` of `dup-two 1.0.0`; {}",
                note("dup", "dup-one 1.0.0")
            ),
            format!(
                "SR4027; the docs leave out the crate `tool` of `twin 0.0.0`; {}; help: rename one of the two crates, or give one of them `doc = false`",
                note("tool", "b 0.0.0")
            ),
        ]
    );
    // A root binary documents its private items, as in Cargo, and a root library does so only on request.
    let args = |steps: &[String], at: usize| steps[at].lines().nth(1).unwrap_or_default().to_owned();
    assert!(
        args(&all, 4).ends_with(" --crate-version 0.0.0 --document-private-items -A rustdoc::private-intra-doc-links")
    );
    assert!(args(&all, 2).ends_with(" -C metadata=#a --crate-version 0.0.0"));
    let (private, _) = documented(crate::plan::Request::default().documented(true, true));
    assert!(args(&private, 2).ends_with(" --crate-version 0.0.0 --document-private-items"));
    let package = |name: &str| crate::plan::Request {
        packages: vec![name.to_owned()],
        ..crate::plan::Request::default()
    };
    let (some, some_warnings) = documented(package("a").documented(true, false));
    assert_eq!(labels(&some), labels(&all)[..3]);
    assert_eq!(some_warnings, warnings);
    let (alone, _) = documented(package("b").documented(false, false));
    assert_eq!(labels(&alone), labels(&all)[3..5]);
}

/// Contract: a crate with `doc = false` has no step, in a native manifest and in the
/// `[lib]` of a Cargo manifest of a dependency. The walk goes through documented crates only, so a library that only
/// such a crate links has no step either, and no step waits for it. Catches a key that the plan does not read, and a
/// walk that goes on through a left-out library. Oracle: `compute_deps_doc` of Cargo 0.100.0, by hand: `deep` is
/// linked only by `hidden`, whose `[lib]` has `doc = false`.
#[cfg(unix)]
#[test]
fn doc_false_keeps_a_crate_and_its_links_out_of_the_docs() {
    let a = "[package]\nname = \"a\"\n\n[deps]\nseen = { path = \"../vendor/seen\" }\n\
             hidden = { path = \"../vendor/hidden\" }\n\n[crates.run]\nkind = \"bin\"\npath = \"src/run.rs\"\n\n\
             [crates.tool]\nkind = \"bin\"\npath = \"src/tool.rs\"\ndoc = false\n";
    let scratch = planning(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"a\"]\n"),
        ("a/subrosa.toml", a),
        ("a/src/lib.rs", ""),
        ("a/src/run.rs", ""),
        ("a/src/tool.rs", ""),
    ]);
    vendored(&scratch, "vendor/seen", "seen", "", "");
    let hidden = "\n[lib]\ndoc = false\n\n[dependencies]\ndeep = { path = \"../deep\" }\n";
    vendored(&scratch, "vendor/hidden", "hidden", "", hidden);
    vendored(&scratch, "vendor/deep", "deep", "", "");
    scratch.age();
    settle(&scratch);
    let (all, _) = documented(&scratch, &crate::plan::Request::default().documented(true, false));
    assert_eq!(
        labels(&all),
        [
            "seen 1.0.0 Lib Target local after []",
            "a 0.0.0 Lib Target local after [seen]",
            "run 0.0.0 Bin Target local after [seen, a]",
        ]
    );
}

/// Contract (and Name order): of two versions of one package of one
/// registry, only the newest is documented, as `remove_duplicate_doc` of Cargo 0.100.0 keeps it. A crate of the store
/// whose inputs are all of the store gives a shared step. It runs in its package directory with a relative crate root,
/// and writes the output directory of the group. `foo 2` links `bar 1` and `bar 2` links `foo 1`, so the closure of
/// each documented crate holds the name of the other. `a` names `foo` first, so `foo 2` comes first in plan order, and
/// `bar 2`, the later of the two, waits for it. So the order has no cycle. `-p b` documents the shared steps of the whole context, and `--no-deps` documents none.
/// Catches an older version that stays, two steps that wait for each other, a path of the store in the crate root, a
/// shared step that writes the doc directory, and a group that `-p` changes. Oracle: `remove_duplicate_doc` and
/// `prepare_rustdoc` of Cargo 0.100.0 and the rules of `sr doc`, applied by hand to the fixture. Plan order puts each
/// unit after its inputs.
#[cfg(unix)]
#[test]
fn a_crate_of_the_store_documents_its_newest_version_in_a_shared_step() {
    let mut scratch = planning(&[
        ("subrosa.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
        (
            "a/subrosa.toml",
            "[package]\nname = \"a\"\n\n[deps]\nfoo = \"2\"\nbar = \"2\"\n",
        ),
        ("a/src/lib.rs", ""),
        ("b/subrosa.toml", "[package]\nname = \"b\"\n"),
        ("b/src/lib.rs", ""),
        ("index/config.json", "{}"),
    ]);
    let edge = |name: &str| {
        format!(
            "{{\"name\":\"{name}\",\"req\":\"^1\",\"features\":[],\"optional\":false,\"default_features\":true,\
             \"target\":null,\"kind\":\"normal\"}}"
        )
    };
    let line = |name: &str, version: &str, deps: &str, digit: char| {
        format!(
            "{{\"name\":\"{name}\",\"vers\":\"{version}\",\"deps\":[{deps}],\"cksum\":\"{}\",\"features\":{{}},\
             \"yanked\":false,\"pubtime\":\"2026-01-01T00:00:00Z\"}}\n",
            digit.to_string().repeat(64)
        )
    };
    let tree = |name: &str, version: &str, digit: char, manifest: &str| {
        let dir = format!("store/src-v1/{name}-{version}-{}", digit.to_string().repeat(32));
        let head = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n");
        scratch.write(&format!("{dir}/Cargo.toml"), &(head + manifest));
        scratch.write(&format!("{dir}/src/lib.rs"), "");
    };
    let (foo, bar) = (crate::format::index::path("foo"), crate::format::index::path("bar"));
    scratch.write(
        &format!("index/{foo}"),
        &(line("foo", "1.0.0", "", '1') + &line("foo", "2.0.0", &edge("bar"), '2')),
    );
    scratch.write(
        &format!("index/{bar}"),
        &(line("bar", "1.0.0", "", '3') + &line("bar", "2.0.0", &edge("foo"), '4')),
    );
    tree("foo", "1.0.0", '1', "");
    tree("foo", "2.0.0", '2', "\n[dependencies]\nbar = \"1\"\n");
    tree("bar", "1.0.0", '3', "");
    tree("bar", "2.0.0", '4', "\n[dependencies]\nfoo = \"1\"\n");
    let index = scratch.root.join("index").display().to_string();
    scratch.set.push(("index".to_owned(), index));
    scratch.age();
    settle(&scratch);
    let documented = |request: crate::plan::Request| documented(&scratch, &request);
    let (all, warnings) = documented(crate::plan::Request::default().documented(true, false));
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        labels(&all),
        [
            "foo 2.0.0 Lib Target shared after []",
            "bar 2.0.0 Lib Target shared after [foo]",
            "a 0.0.0 Lib Target local after [foo, bar]",
            "b 0.0.0 Lib Target local after []",
        ]
    );
    let tree = format!("<store>/src-v1/bar-2.0.0-{}", "4".repeat(32));
    let env = [
        "CARGO=<cargo> CARGO_CRATE_NAME=bar",
        &format!("CARGO_MANIFEST_DIR={tree} CARGO_MANIFEST_PATH={tree}/Cargo.toml"),
        "CARGO_PKG_AUTHORS= CARGO_PKG_DESCRIPTION= CARGO_PKG_HOMEPAGE= CARGO_PKG_LICENSE= CARGO_PKG_LICENSE_FILE=",
        "CARGO_PKG_NAME=bar CARGO_PKG_README= CARGO_PKG_REPOSITORY= CARGO_PKG_RUST_VERSION= CARGO_PKG_VERSION=2.0.0",
        "CARGO_PKG_VERSION_MAJOR=2 CARGO_PKG_VERSION_MINOR=0 CARGO_PKG_VERSION_PATCH=0 CARGO_PKG_VERSION_PRE=",
    ];
    let args = [
        "src/lib.rs --crate-name bar --edition=2021 --crate-type lib --target x86_64-unknown-test",
        "--check-cfg cfg(docsrs,test) --check-cfg cfg(feature, values()) -L dependency=<foo Lib>",
        "--extern foo=<foo Lib>/libfoo-#foo.rmeta --error-format=json --json=diagnostic-rendered-ansi -o <out>",
        "-C metadata=#bar --cap-lints allow --crate-version 2.0.0",
    ];
    assert_eq!(
        all[1],
        format!(
            "{}: <rustdoc> in {tree}\n{}\n{}",
            labels(&all)[1],
            args.join(" "),
            env.join(" ")
        )
    );
    let package = crate::plan::Request {
        packages: vec!["b".to_owned()],
        ..crate::plan::Request::default()
    };
    let (some, _) = documented(package.clone().documented(true, false));
    assert_eq!(labels(&some), [labels(&all)[0], labels(&all)[1], labels(&all)[3]]);
    let (alone, _) = documented(package.documented(false, false));
    assert_eq!(labels(&alone), [labels(&all)[3]]);
}

/// Contract: a doc request reads the plan of the same request with no docs, so a doc plan
/// after the plan of `sr check` plans nothing again, and lowers its steps. Catches the docs in the key of the plan,
/// which would plan each project twice. Oracle: the engine names each query that it computes.
#[cfg(unix)]
#[test]
fn a_doc_plan_reads_the_plan_of_its_check() {
    let scratch = lowering_fixture();
    settle(&scratch);
    let run = |request: &crate::plan::Request| {
        let answer = rt::Runtime::new()
            .unwrap()
            .run(async |runtime| super::plan(runtime, &scratch.request(), request, Mode::Check).await);
        answer.result.unwrap();
        answer.run.recomputed
    };
    let check = crate::plan::Request::default();
    assert!(run(&check).iter().any(|query| query.starts_with("Plan(")));
    let doc = run(&check.documented(true, false));
    assert!(doc.iter().all(|query| !query.starts_with("Plan(")), "{doc:?}");
    assert!(doc.iter().any(|query| query.starts_with("Lowered(")), "{doc:?}");
}

/// Contract (overview §3.3, "Trial"): two commands can lower one Cargo project at the same time, as an editor and a
/// terminal do in a new checkout. A command that finds the project first, and the files of the other command after that,
/// reads those files. Catches a first build that fails with SR1001 for a `subrosa.toml`, which the other command wrote.
/// Oracle: the one package of the `Cargo.toml`.
#[test]
fn a_command_reads_the_trial_that_another_command_lowers() {
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    let scratch = Scratch::new(&[("Cargo.toml", manifest), ("src/lib.rs", "")]);
    rt::Runtime::new().unwrap().run(async |runtime| {
        let request = scratch.request();
        let (mut session, start) = Session::start(runtime, &request).await.unwrap();
        let found = project::find(runtime, &mut session.engine, &start).await.unwrap();
        let (mut other, _) = Session::start(runtime, &request).await.unwrap();
        let mode = (crate::toolchain::Mode::Check, false);
        other.build_root(runtime, &start, mode).await.unwrap();
        let root = session.lower(runtime, (&start, false), found).await.unwrap();
        let (project, _) = project::load_in(runtime, &mut session.engine, &root).await.unwrap();
        let names: Vec<_> = (project.packages.iter())
            .map(|package| project.names.read().text(package.decode().unwrap().name).to_owned())
            .collect();
        assert_eq!(names, ["app"]);
    });
}

/// Contract (overview §3.3, "Trial"): a member of a Cargo workspace reads only `[workspace]` and `[patch]` of the root
/// manifest. An edit of another table there lowers no member again. The next command reads these two tables from the state
/// file. Catches a member that parses the root itself, so a check of bevy parsed 5,000 rows once for each member. Catches a
/// table that the state file loses, because `a` then has no version and no `b`. Oracle: the manifests, read by hand.
#[test]
fn an_edit_of_a_cargo_root_lowers_only_the_members_that_read_it() {
    let root = concat!(
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.package]\nversion = \"0.2.0\"\npublish = false\n\n",
        "[workspace.dependencies]\nb = { path = \"b\" }\n",
    );
    let a = concat!(
        "[package]\nname = \"a\"\nversion.workspace = true\npublish.workspace = true\n\n",
        "[dependencies]\nb.workspace = true\n",
    );
    let scratch = Scratch::new(&[
        ("Cargo.toml", root),
        ("a/Cargo.toml", a),
        ("a/src/lib.rs", ""),
        ("b/Cargo.toml", "[package]\nname = \"b\"\n"),
        ("b/src/lib.rs", ""),
    ]);
    let lowered = || {
        let check = async |runtime: &_| super::fmt(runtime, &scratch.request(), true).await;
        let answer = rt::Runtime::new().unwrap().run(check);
        answer.result.unwrap();
        let mut queries = scratch.normalize(answer.run.recomputed);
        queries.retain(|query| query.starts_with("CargoMember("));
        queries
    };
    assert_eq!(lowered(), ["CargoMember((R, a, None))", "CargoMember((R, b, None))"]);
    scratch.write("Cargo.toml", &format!("{root}\n[profile.dev]\ndebug = false\n"));
    assert_eq!(lowered(), [""; 0], "a profile of the root");
    scratch.write("a/Cargo.toml", &a.replace("\n\n", "\nedition = \"2024\"\n\n"));
    assert_eq!(lowered(), ["CargoMember((R, a, None))"], "a member");
}

/// Contract (overview §12.5, Configuration): a relative `store` of the machine config file names a directory below the
/// directory of that file, also when a command runs in another directory. Catches a relative store of the file that
/// each command takes below its own working directory, so each project gets another store, and a build fails with
/// SR5002. Oracle: the path of the file, by hand.
#[test]
fn a_relative_store_of_the_config_file_is_below_the_file() {
    let dir = crate::scratch::Scratch::new("config-store").unwrap();
    let mut env = Variables::default();
    // The directory of the user that holds the config file on each host.
    for name in ["HOME", "XDG_CONFIG_HOME", "APPDATA"] {
        env.vars.insert(name.to_owned(), dir.display().to_string());
    }
    let file = config::file(&env.vars).unwrap();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "store = \"cache\"\n").unwrap();
    let machine = rt::Runtime::new()
        .unwrap()
        .run(async |runtime| machine(&env, &[], runtime.buffers()))
        .unwrap();
    fs::remove_dir_all(&dir).unwrap_or_default();
    assert_eq!(machine.store, Some(file.parent().unwrap().join("cache")));
}

/// Contract: a pass of the evictor beside a build keeps the compiler state of a live workspace, until a build below the
/// floor asks for room. Only a pass that a build asked for answers that build. Catches a pass that takes the state while
/// the volume has room, so the next edit compiles from nothing. Also catches the answer of a pass that began before the
/// question, or that did not run beside another sweep: it freed nothing, so the build stops with SR5020 although a pass
/// can free room. Oracle: the state is all that a pass can remove. A budget of one byte starts the first pass, which the
/// lock of the growth record holds until the build asks. Then the test holds the lock of a sweep over the next pass.
#[test]
fn only_a_pass_that_a_build_asked_for_takes_its_compiler_state() {
    use crate::store::{Budgets, Store, activity, footprint, workspace};
    use std::time::Duration;

    let scratch = Scratch::new(&[(crate::MANIFEST, "[package]\nname = \"a\"\n")]);
    let store = Store::new(scratch.root.join("store"));
    let id = workspace(&scratch.root);
    let state = store.root().join("state").join(&id);
    let _live = activity(&state).unwrap();
    fs::write(state.join("root"), scratch.root.to_str().unwrap()).unwrap();
    let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let unit = Path::new(&id).join("unit");
    let slot = operation.slot(
        store.clone(),
        (&unit, "check", crate::store::SlotStart::Local),
        (None, false),
        &[],
        Budgets::default(),
        None,
    );
    let slot = slot.unwrap();
    fs::create_dir_all(&slot.state).unwrap();
    fs::write(slot.state.join("cache"), [7; 65536]).unwrap();
    operation.complete_slot(&slot, None).unwrap();
    let dir = slot.dir.clone();
    drop(slot);
    let size = footprint(&[&dir, &dir.with_extension("stat")]).unwrap().allocated;
    let (room, request) = (crate::exec::Room::default(), scratch.request());
    let budget = Budgets {
        size: Some(1),
        free: Some(0),
    };
    let growth = crate::sys::fs::lock_file(&store.gc("written.lock")).unwrap();
    let evicted = rt::Runtime::new().unwrap().run(async |runtime| {
        let build = async {
            while !crate::sys::fs::held(&store.gc("run")) {
                rt::sleep(Duration::from_millis(5)).await;
            }
            // Each file worker is free during the pass, so a batch that takes all of them ends.
            let mut paths = std::iter::repeat_n(scratch.root.clone(), rt::STAT_INPUT_BATCH);
            assert_eq!(runtime.metadata_many(&mut paths).await.len(), rt::STAT_INPUT_BATCH);
            let asked = room.ask();
            drop(growth);
            let held = store.clone();
            let sweep = runtime.blocking(0, move || held.run_lock()).await.unwrap();
            // The evictor looks each 250 ms, so its next pass starts and finds the sweep.
            rt::sleep(Duration::from_millis(600)).await;
            drop(sweep);
            room.after(asked).await
        };
        crate::ops::store::beside(runtime, (&store, budget, &request), &room, build).await
    });
    assert_eq!((evicted.map(|pass| pass.removed), dir.exists()), (Some(size), false));
}
