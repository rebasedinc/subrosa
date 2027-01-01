//! The launch of a run unit: what it runs, its process, and its list and run of cases.

use super::{
    Case, Class, Described, Draft, Entropy, FinalFile, Fixture, Fuzzing, Grant, Harness, History, Lone, Notes, Owned,
    Places, Ready, Recorded, Replay, Room, RunUnit, Slots, TestAdmission, Tested, Tests, Tree, Verifying, alone_args,
    attempts, cancelled, compare, corpus, doctest_words, each, ended, exactly, executed, fuzzed, identity_of, kept,
    launched, lines, list_note, listed_cases, noted, noted_cases, of_case, program, recorded, remember, replayed,
    runner_identity, through, unmarked, unnamed, unstarted, without_threads,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    exec::{
        Feed, Run,
        action::{Exec, Stop},
        cases::CaseRun,
        materialize,
        reuse::{self, Check, Decision, Origin, Reason, Verdict},
    },
    format::json::Writer,
    model::{
        Id, Interner,
        hash::{FastMap, FastSet},
    },
    plan::Unit,
    project::{CaseSettings, CrateKind, Selector, TestSettings},
    store::{Observed, Operation, Store},
    sys::{
        fs::Holder,
        process::{ProcessSpec, Status, same_variable},
        rt::{self, Token},
    },
};
use std::{
    cell::RefCell,
    ffi::OsString,
    future::Future,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use tokio::sync::OwnedSemaphorePermit;

impl Tested {
    /// The empty outcome of a run unit before its cases have a decision.
    pub(super) fn new(
        (package, krate, kind, set, harness): (String, String, CrateKind, Option<String>, Harness),
        class: Class,
    ) -> Self {
        Self {
            package,
            krate,
            kind,
            set,
            harness,
            status: Ok(Status::Exited(0)),
            class,
            duration: 0,
            peak: None,
            cpu: None,
            granted: 0,
            cases: Vec::new(),
            ui_coverage: None,
            stdout: None,
            stderr: None,
            slow: None,
            flaky: Vec::new(),
            unrecorded: false,
            inputless: false,
            leaked: false,
            alone: Vec::new(),
            shared_process: false,
            comparison: None,
            decision: Decision::forced(Reason::Mode),
            decisions: Vec::new(),
            reused: Vec::new(),
            verified: Vec::new(),
            tree: (None, None),
            kept: None,
            blessed: None,
            campaign: None,
            input: None,
            minimized: None,
            refused: None,
            unlinked: false,
        }
    }
}

impl FinalFile {
    /// The program `name` of the result `done` at `path`, and each file that its linker can write beside it.
    fn of(done: &crate::exec::Done, name: &str, path: PathBuf, holder: Holder) -> [Self; 4] {
        let file = |name: &str, path: PathBuf| Self {
            source: format!("{}/{name}", done.dir),
            path,
            program: false,
            // The PDB of a test binary stays a copy.
            held: materialize::held(done, name, holder).filter(|_| holder == Holder::User),
        };
        let pdb = materialize::pdb(name);
        [
            Self {
                program: true,
                held: materialize::held(done, name, holder),
                ..file(name, path.clone())
            },
            file(&pdb, path.with_file_name(&pdb)),
            file(&format!("{name}.dSYM"), path.with_added_extension("dSYM")),
            file(&format!("{name}.dwp"), path.with_added_extension("dwp")),
        ]
    }

    /// Gives the path that received the file, or `None` when the linker made no such file beside the program.
    /// SR5073 when a write through a hard link changed the file in `store`.
    pub(in crate::exec) fn place(self, store: &Store) -> Result<Option<PathBuf>, Diagnostic> {
        let Self { source, path, .. } = &self;
        let unplaced =
            |error| crate::exec::bundle::unwritten(path, &error).note(format!("the stored artifact is `{source}`"));
        if let Some(held) = self.held {
            return match store.share(source, path, held).map_err(unplaced)? {
                true => Ok(Some(self.path)),
                false => Err(materialize::changed(path)),
            };
        }
        let placed = match std::fs::symlink_metadata(store.path(source)) {
            Err(error) if !self.program && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(entry) if entry.is_dir() => store.materialize_directory(source, path),
            _ => store.materialize(source, path),
        };
        placed.map_err(unplaced)?;
        Ok(Some(self.path))
    }
}

impl Exec<'_> {
    /// The run of the run unit `test`: the [`Launch::run`] of what it runs ([`Exec::describe`]), or of what the run
    /// unit of a bundle runs on this host ([`Exec::unbundled`]).
    pub(in crate::exec) fn test<'r>(
        &self,
        io: (&'r rt::Context, &'r Stop, &'r RefCell<Vec<Ready>>, &'r reuse::Requests),
        (test, token): (usize, Option<Token>),
        (tests, feed): (&Tests, Option<(Arc<Feed>, u32)>),
        admission: TestAdmission<'r>,
    ) -> impl Future<Output = Tested> + use<'r> {
        let described = match self.bundled.get(test) {
            Some(bundled) => self.unbundled(bundled),
            None => self.describe(test),
        };
        Launch::new(self, io, (test, described), (tests, feed), admission).run(token)
    }

    /// The file that starts the tests of the runner whose program the manifest names `word`. A name that `PATH` lacks
    /// stays as it is, so the start gives the error.
    pub(in crate::exec) fn starter(&self, word: &str) -> PathBuf {
        let program = program(&self.root, word);
        crate::sys::process::found(&program).unwrap_or(program)
    }

    /// What the run unit `test` runs, once its binary and each binary that its tests run have linked.
    pub(in crate::exec) fn describe(&self, test: usize) -> Described {
        let run_unit = self.tests[test];
        let u = &self.units.units[run_unit.unit()];
        let harness = run_unit.harness(self.units);
        let removed = self.removed_program(run_unit.unit());
        let declared = self.runners.iter().find(|runner| runner.triple == u.triple);
        let runner = declared.map(|runner| (self.starter(&runner.program), runner.args.clone()));
        let (spec, places, binary) = match run_unit {
            RunUnit::Binary(unit) => {
                let names = self.names.read();
                // The first artifact of a link is its binary.
                let main = |unit: usize| {
                    let done = self.done[unit].as_ref()?;
                    let (name, _) = done.artifacts.first()?;
                    Some((done, name.as_str()))
                };
                let binary = main(unit).map(|(_, name)| self.placed(u, name)).unwrap_or_default();
                // The binary runs from its place in `target/`, and the final file of each binary that its tests run is
                // there before it starts. The debug files of each binary go beside it.
                let finals = (u.exes()).filter_map(|bin| {
                    let (done, name) = main(bin.index())?;
                    Some((done, name, self.exe(&names, bin), Holder::User))
                });
                let own = main(unit).filter(|_| removed.is_none());
                let own = own.map(|(done, name)| (done, name, binary.clone(), Holder::Subrosa));
                let places: Vec<FinalFile> = (own.into_iter().chain(finals))
                    .flat_map(|(done, name, path, holder)| FinalFile::of(done, name, path, holder))
                    .chain(self.artifacts(unit))
                    .collect();
                let (program, args) = through(runner.as_ref(), &binary);
                // A test runs in the session of subrosa, as `cargo test` runs it. A session leader takes a terminal
                // that it opens as its own, and gets SIGHUP when that terminal closes. A pass case runs in the project
                // of trybuild, as `cargo run` of trybuild runs it.
                let dir = match u.set {
                    Some(_) => self.project(&names, unit).0,
                    None => self.root.join(names.text(u.dir)),
                };
                // Each process of an instrumented binary adds its counters to the pool of its binary.
                let instrumented = self.units.codegen[u.codegen.index()].coverage;
                let env = match &self.operation {
                    Some(operation) if instrumented => vec![crate::exec::coverage::variable(operation.dir())],
                    _ => Vec::new(),
                };
                (ProcessSpec::new(program, args, env, dir), places, Some(binary))
            }
            RunUnit::Doctests { at, .. } => {
                let mut spec = self.doctest(at);
                // rustdoc starts each doctest through the runner of its target, when it takes one.
                if let Some((program, args)) = runner
                    .as_ref()
                    .filter(|_| declared.is_some_and(|runner| runner.doctests))
                {
                    spec.args.extend(["--test-runtool".into(), program.into()]);
                    for arg in args {
                        spec.args.extend(["--test-runtool-arg".into(), arg.into()]);
                    }
                }
                (spec, Vec::new(), None)
            }
        };
        // A test of a libtest binary that a `ui` crate replaces starts no process, and its outcome stays `filtered`.
        let replaced: Vec<String> = (self.units.replaced.iter())
            .filter(|&&((package, _), krate, _)| {
                harness == Harness::Libtest && (package, krate) == (u.package, (u.krate, u.kind))
            })
            .map(|(.., test)| test.clone())
            .collect();
        let doctest = match run_unit {
            RunUnit::Binary(_) => None,
            RunUnit::Doctests { at, .. } => Some(self.units.doctests[at].1.as_slice()),
        };
        let (env, libraries) = self.program(run_unit.unit(), doctest);
        let run = Run {
            path: spec.program.clone(),
            env,
            libraries,
            tools: Some(self.compiler(run_unit.unit()).tools()),
            runner,
        };
        let names = self.names.read();
        // The identities of the run unit, whose own name each case gives. The words and the
        // groups of `[test]` take a case by them, so a case of a `ui` crate is also the test that its crate replaces.
        let identities: Vec<Owned> = (run_unit.identities(self.units, &names))
            .into_iter()
            .map(|((package, krate, kind), name)| {
                let krate = (package.to_owned(), krate.to_owned(), kind.to_owned());
                (krate, name.map(str::to_owned))
            })
            .collect();
        let unit = run_unit.unit();
        Described {
            harness,
            package: names.text(u.package).to_owned(),
            krate: names.text(u.krate).to_owned(),
            kind: u.kind,
            set: u.set.map(|set| names.text(set).to_owned()),
            spec,
            run,
            places,
            fingerprint: (binary.as_ref()).and_then(|binary| self.fingerprint(&names, unit, binary)),
            binary,
            removed,
            replaced,
            one: run_unit.name(self.units, &names).map(str::to_owned),
            identities,
            case: (harness == Harness::Ui).then(|| (names.text(u.path).to_owned(), self.case(&names, unit))),
            corpus: self.corpora.get(&unit).cloned(),
            committed: corpus(&self.root, names.text(u.dir), names.text(u.krate)),
            // The project of trybuild, where a pass case runs, can be missing where its compile came from the store.
            project: u.set.is_some().then(|| self.project(&names, unit)),
            scratch: matches!(u.kind, CrateKind::Test | CrateKind::Bench).then(|| self.scratch()),
        }
    }

    /// Each artifact file that the test crate `unit` takes, and each file beside it, in the private directory of its
    /// producer.
    pub(in crate::exec) fn artifacts(&self, unit: usize) -> Vec<FinalFile> {
        let u = &self.units.units[unit];
        let files = u.files().filter(|_| u.test_binary()).filter_map(|file| {
            let done = self.done[file.index()].as_ref()?;
            let (name, _) = done.artifacts.first()?;
            Some(FinalFile::of(
                done,
                name,
                self.private(file).join(name),
                Holder::Subrosa,
            ))
        });
        files.flatten().collect()
    }

    /// The file of the fixture `fixture` in its private directory.
    fn fixture_file(&self, fixture: &Fixture) -> Option<FinalFile> {
        let names = self.names.read();
        let u = &self.units.units[fixture.unit.index()];
        let done = self.done[fixture.unit.index()].as_ref()?;
        let (name, _) = done.artifacts.first()?;
        Some(FinalFile {
            source: format!("{}/{name}", done.dir),
            path: (self.private(fixture.unit)).join(crate::toolchain::lower::final_name(&names, u, name, true)),
            program: true,
            held: crate::exec::materialize::held(done, name, Holder::Subrosa),
        })
    }

    /// Where the binary `name` of `u` runs: in `target/<profile>/deps/`, or `examples/` for an example, by its name in
    /// the store, which holds the first 16 hex digits of the unit ID, as Cargo names a test binary.
    fn placed(&self, u: &Unit, name: &str) -> PathBuf {
        let dir = match u.kind {
            CrateKind::Example => "examples",
            _ => "deps",
        };
        self.target.join(dir).join(name)
    }

    /// The file that trybuild reads for the features of the test binary at `program` of `unit`, when the binary links
    /// trybuild: the fingerprint `.fingerprint/<binary>/test.json` of Cargo beside the directory of the binary, with
    /// the features of its package. Its directory, then its text.
    fn fingerprint(&self, names: &Interner, unit: usize, program: &std::path::Path) -> Option<(PathBuf, String)> {
        let u = &self.units.units[unit];
        let trybuild = |library: Id<Unit>| names.text(self.units.units[library.index()].package) == "trybuild";
        if !self.units.libraries(unit).iter().any(trybuild) {
            return None;
        }
        let dir = (program.parent()?.parent()?)
            .join(".fingerprint")
            .join(program.file_stem()?);
        let mut features = Writer::new();
        features.array_start();
        for &(feature, _) in &u.features {
            features.string(names.text(feature));
        }
        features.array_end();
        let mut text = Writer::new();
        text.object_start();
        text.key("features");
        text.string(&features.finish());
        text.object_end();
        Some((dir, text.finish()))
    }

    /// The weight of each run unit by its last recorded run ([`History::weight`]), and whether a case of that run
    /// failed. `None` for a run unit with no record.
    pub(in crate::exec) async fn run_weights(&self, runtime: &rt::Context) -> Vec<Option<(u64, bool)>> {
        let keys: Vec<String> = self
            .scheduled
            .iter()
            .map(|scheduled| scheduled.history.clone())
            .collect();
        let store = self.store.clone();
        runtime
            .blocking(0, move || recorded(&store, &keys, History::weight))
            .await
    }
}

/// The environment of the process of a run: the variables of `tests`, with each variable of `run` and of `spec` over
/// them by name. A nightly `rustc` reads the time of day at its start unless `RUSTC_ICE` is `0`. That read keeps the
/// pass of each test that starts `rustc` from reuse, also of a doctest. So a run gets `RUSTC_ICE=0` when no variable of
/// the run sets it.
fn environment(tests: &Tests, run: &Run, spec: &mut ProcessSpec) -> Vec<(OsString, OsString)> {
    let user = |name: &str| {
        (tests.env.iter())
            .find(|(key, _)| same_variable(key, name))
            .map(|(_, value)| value.clone())
    };
    let mut env: Vec<(OsString, OsString)> = (tests.env.iter())
        .map(|(name, value)| (name.into(), value.clone()))
        .collect();
    for (name, value) in run.vars(user).into_iter().chain(std::mem::take(&mut spec.env)) {
        let set = |(key, _): &&mut (OsString, OsString)| {
            key.to_str()
                .zip(name.to_str())
                .is_some_and(|(key, name)| same_variable(key, name))
        };
        match env.iter_mut().find(set) {
            Some((_, old)) => *old = value,
            None => env.push((name, value)),
        }
    }
    let ice = |(name, _): &(OsString, OsString)| name.to_str().is_some_and(|name| same_variable(name, "RUSTC_ICE"));
    if !env.iter().any(ice) {
        env.push(("RUSTC_ICE".into(), "0".into()));
    }
    // Order the final names. An overlay has the same position whether it replaced an inherited value or added one.
    env.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    env
}

/// The arguments that libtest takes from `args`: each one after `--test-args` for doctests, which rustdoc runs.
fn libtest_args(doctest: bool, args: &[OsString]) -> Vec<OsString> {
    let wrap = |arg: &OsString| (doctest.then(|| OsString::from("--test-args")).into_iter()).chain([arg.clone()]);
    args.iter().flat_map(wrap).collect()
}

/// The report of a run of a run unit is complete, so the run ends before its last phase.
struct Done;

/// The binary whose contents identify the cases, and its optional runner.
type Identified = (PathBuf, Option<(PathBuf, Vec<String>)>);

/// The traced tree of a run of one process ([`Launch::tree`]): its tracer, its first key, and the seed that it is given.
type TracedTree = (reuse::Traced, B3, Option<u64>);

/// A run of a run unit, prepared from its description ([`Launch::new`]). It owns its data, and each method takes one
/// phase of [`Launch::run`].
struct Launch<'r> {
    admission: TestAdmission<'r>,
    runtime: &'r rt::Context,
    stop: &'r Stop,
    ready: &'r RefCell<Vec<Ready>>,
    requests: &'r reuse::Requests,
    test: usize,
    harness: Harness,
    doctest: bool,
    class: Class,
    /// The process of the run, and the arguments of the run that follow its own.
    spec: ProcessSpec,
    args: Vec<OsString>,
    draft: Option<Draft>,
    /// The arguments that list the cases of the binary.
    listing: Vec<OsString>,
    /// Whether the arguments hold `--exact`, and each of them as a word.
    exact: bool,
    words: Vec<String>,
    settings: TestSettings,
    group_places: Arc<Places>,
    room: Arc<Room>,
    jobs: usize,
    /// The files whose contents identify the list and the cases.
    identified: Option<Identified>,
    /// The key of the history note of a run of the shared class. Then the launch of its cases, whose note holds the
    /// passes of each worktree, and whether the run took one from there ([`Launch::adopt`]).
    history: Option<String>,
    launch: Option<B3>,
    adopted: bool,
    /// Whether a pass that the store holds can stand for the run of a case, and whether such a pass runs fresh in place
    /// of its reuse (`--verify-reuse`).
    reusing: bool,
    verifying: bool,
    /// An ordinary pass record does not establish observation coverage for an affected test run.
    affected: bool,
    /// The directory of the profile in `target/`, which keeps the output of each verification that differed.
    target: PathBuf,
    /// The launch inputs shared by the cases of this run unit.
    context: B3,
    environment: reuse::Environment,
    /// The inputs of the corpus of a fuzz crate, which are its cases, and the campaign of `sr fuzz`.
    inputs: Option<Result<Vec<String>, String>>,
    campaign: Option<Fuzzing>,
    bless: bool,
    notes: Arc<Notes>,
    blobs: (Store, Option<Arc<Operation>>),
    store: Store,
    /// `--failed`, whether the arguments select cases, `--no-capture`, and `--seed`.
    probe_shared: bool,
    failed_only: bool,
    selects: bool,
    shown: bool,
    seed: Option<u64>,
    halt: Option<Arc<AtomicBool>>,
    selector: Option<Selector>,
    /// The feed of the output, and the action of the run unit, which names its progress in the live line.
    feed: Option<Arc<Feed>>,
    action: Option<u32>,
    /// The case of a `ui` crate, with its path.
    case: Option<(String, CaseRun)>,
    /// What the run places before it starts ([`Launch::place`]).
    places: Vec<FinalFile>,
    fixtures: Vec<(Arc<Fixture>, FinalFile)>,
    binary: Option<PathBuf>,
    /// The digest of the content of a binary that a sweep removed. Only a run that reuses each case can do without it.
    removed: Option<B3>,
    project: Option<(PathBuf, String)>,
    fingerprint: Option<(PathBuf, String)>,
    scratch: Option<PathBuf>,
    replaced: Vec<String>,
    one: Option<String>,
    identities: Vec<Owned>,
    /// What the run reports, which each phase fills.
    tested: Tested,
}

/// The CPU slot of the list. The first process needs the full memory reservation of this test unit.
struct TestSlot {
    held: Option<Token>,
    process: bool,
}

/// What the list of a run unit gave.
struct Listed {
    /// The key of the note of the list of a libtest binary: its identity.
    note: Option<String>,
    /// Whether the run unit lists its cases, and whether a run of doctests lists none.
    listed: bool,
    unlisted: bool,
    /// The groups of `[test]` that can take a case of the run unit.
    candidates: Vec<usize>,
}

/// The cases that a run of a run unit chose, and how it runs them.
struct Chosen {
    /// Whether the run is of the shared class, and whether it runs each case in a process of its own.
    shared: bool,
    alone: bool,
    /// The place in the list of each chosen case.
    chosen: Vec<usize>,
    /// The settings of the root `[test]`, and of each case of a run of case processes when a group can take one.
    root: CaseSettings,
    cases: Vec<CaseSettings>,
    /// Each case that a word of the arguments names.
    named: Vec<String>,
}

/// What the check of the cases of a run of case processes gave ([`Launch::checked`]).
#[derive(Default)]
struct Checked<'h> {
    records: Vec<Option<&'h Recorded>>,
    /// The launch key of each case that needs tracing.
    firsts: Vec<Option<B3>>,
    traced: Option<reuse::Traced>,
    /// Whether the run chose each case of its binary.
    whole: bool,
    /// The seed of each case.
    seeds: Vec<Option<u64>>,
    /// The record of each case whose reused pass runs fresh (`--verify-reuse`), with the inputs that its trace observed.
    verified: Vec<Option<(Origin, Observed)>>,
}

impl<'r> Launch<'r> {
    /// The run of `described`, the run unit `test`, for [`Exec::test`].
    fn new(
        exec: &Exec<'_>,
        (runtime, stop, ready, requests): (&'r rt::Context, &'r Stop, &'r RefCell<Vec<Ready>>, &'r reuse::Requests),
        (test, described): (usize, Described),
        (tests, feed): (&Tests, Option<(Arc<Feed>, u32)>),
        admission: TestAdmission<'r>,
    ) -> Self {
        let (feed, action) = feed.unzip();
        let Described {
            harness,
            package,
            krate,
            kind,
            set,
            mut spec,
            run,
            places,
            binary,
            removed,
            replaced,
            one,
            identities,
            case,
            corpus,
            committed,
            fingerprint,
            project,
            scratch,
        } = described;
        let settings = tests.settings.clone();
        // The identity of a binary: its digest, its harness, and its runner. It keys the note of the list of a libtest
        // binary, and the first key of each case and each run of one process of `sr test`.
        let unit = harness == Harness::Custom && tests.class == Class::Shared;
        let identified = binary
            .as_ref()
            .filter(|_| harness == Harness::Libtest || unit)
            .map(|binary| {
                let source = places.iter().find(|file| &file.path == binary);
                let path = source.map_or_else(|| binary.clone(), |file| exec.store.path(&file.source));
                (path, run.runner.clone())
            });
        spec.deadline = settings.timeout.map(|seconds| Duration::from_secs(seconds.into()));
        let doctest = harness == Harness::Doctest;
        spec.rounds = (doctest && settings.timeout.is_some()).then_some(super::list::round);
        // Rustdoc reports each case when it runs the library. Only a selector that can exclude a case needs its list.
        let selector = tests
            .selector
            .as_ref()
            .filter(|selector| !doctest || selector.names_tests() || !selector.takes(&of_case(&identities, None)));
        let mut fixtures = Vec::new();
        for (variable, program) in &exec.scheduled[test].fixtures {
            if let Some(file) = exec.fixture_file(program) {
                spec.env.push((variable.into(), file.path.clone().into_os_string()));
                fixtures.push((Arc::clone(program), file));
            }
        }
        spec.env = environment(tests, &run, &mut spec);
        if runtime.tokens().machine_enabled() {
            // The token replaces these inputs even when a project removes or sets the inherited names.
            spec.env
                .retain(|(name, _)| name.to_str().is_none_or(|name| !Token::jobserver_variable(name)));
            if let Some(root) = rt::chosen_root() {
                spec.env.push((rt::ADMISSION_ROOT.into(), root.into_os_string()));
            }
        }
        #[cfg(windows)]
        spec.env.retain(|(name, _)| {
            name.to_str()
                .is_none_or(|name| !same_variable(name, crate::sys::process::PDB_ENDPOINT))
        });
        let holds = |flags: &[&str]| (tests.args.iter()).any(|arg| flags.iter().any(|flag| arg == *flag));
        let (exact, captured) = (holds(&["--exact"]), holds(&["--nocapture", "--no-capture"]));
        let words: Vec<String> = (tests.args.iter().filter_map(|arg| arg.to_str()))
            .map(str::to_owned)
            .collect();
        // The run gives the doctests of a library the count of their threads. So a `--test-threads` of the arguments
        // gives way to it. The count stays within that cap.
        let class = tests.class;
        let mut args = match doctest && class == Class::Shared {
            true => libtest_args(doctest, &without_threads(&tests.args)),
            false => libtest_args(doctest, &tests.args),
        };
        if tests.no_capture && !matches!(harness, Harness::Custom | Harness::Fuzz) && !captured {
            args.extend(libtest_args(doctest, &[OsString::from("--nocapture")]));
        }
        // A pass that the store holds for the inputs of a case can stand for its run, unless
        // `[test]` turns reuse off, the output of each case is the product (`--no-capture`), or each process adds its
        // counters to a coverage run. A draft runs each case, because only a process shows a write that the host
        // refuses it.
        let cpu = exec.test_cpu.get_or_init(reuse::processor).as_ref();
        let forced = if !tests.settings.reuse {
            Some(Reason::Disabled)
        } else if tests.no_capture || captured {
            Some(Reason::Capture)
        } else if !tests.coverage.is_empty() {
            Some(Reason::Coverage)
        } else if exec.candidate.is_some() {
            Some(Reason::Draft)
        } else if cpu.is_none() {
            Some(Reason::Observation)
        } else {
            None
        };
        let reusing = forced.is_none();
        let compiler = (exec.tests.get(test)).map_or(&exec.lowering.compilers[0], |test| {
            exec.lowering.compiler(&exec.units.units[test.unit()])
        });
        let share = reusing && tests.seed.is_none() && (identified.is_some() || doctest) && run.runner.is_none();
        let unit = exec.tests.get(test).filter(|_| share).copied();
        let environment = reuse::Environment::new(exec, unit);
        if identified.is_some() && run.runner.is_none() {
            spec.name = environment.argument(&spec);
        }
        let context = environment.context((&compiler.identity, cpu), &spec, doctest);
        // A campaign of `sr fuzz`, or its one input, runs in place of the replay. A campaign reads the
        // committed corpus when that directory holds an entry. The scratch corpus of `--seconds` is below `target/`,
        // and that of `--runs` is below the directory of the operation, as its found inputs are.
        let (held, inputs) = corpus.unzip();
        let fuzz = tests.fuzz.clone().filter(|_| harness == Harness::Fuzz);
        let campaign = fuzz.map(|fuzz| Fuzzing {
            fuzz,
            shown: tests.no_capture,
            names: (package.clone(), krate.clone()),
            target: exec.target.clone(),
            corpus: held.unwrap_or_default().then(|| format!("corpus/{krate}")),
            committed,
        });
        let mut tested = Tested::new((package, krate, kind, set, harness), class);
        if fixtures.len() != exec.scheduled[test].fixtures.len() {
            tested.status = Err(Diagnostic::error("SR9001", "a fixture link supplied no executable"));
        }
        if let Some(reason) = forced {
            tested.decision = Decision::forced(reason);
        }
        let draft = (exec.candidate.as_ref()).map(|view| Draft::new((exec, view), &mut spec, tested.named()));
        Self {
            admission,
            runtime,
            stop,
            ready,
            requests,
            test,
            harness,
            doctest,
            class,
            spec,
            args,
            draft,
            listing: libtest_args(doctest, &["--list", "--format", "terse"].map(OsString::from)),
            exact,
            words,
            settings,
            group_places: Arc::clone(&exec.group_places),
            room: Arc::clone(&exec.room),
            jobs: exec.jobs,
            identified,
            history: (tests.class == Class::Shared).then(|| exec.scheduled[test].history.clone()),
            launch: None,
            adopted: false,
            reusing,
            verifying: tests.verify_reuse,
            affected: tests.affected,
            target: exec.target.clone(),
            context,
            environment,
            inputs,
            campaign,
            bless: tests.bless,
            notes: Arc::clone(&exec.notes),
            blobs: (exec.store.clone(), exec.operation.clone()),
            store: exec.store.clone(),
            probe_shared: tests.probe_shared && reusing && !tests.affected && !tests.verify_reuse,
            failed_only: tests.failed,
            selects: !tests.args.is_empty(),
            shown: tests.no_capture,
            seed: tests.seed,
            halt: tests.fail_fast.clone(),
            selector: selector.cloned(),
            feed,
            action,
            case,
            places,
            fixtures,
            binary,
            removed,
            project,
            fingerprint,
            scratch,
            replaced,
            one,
            identities,
            tested,
        }
    }

    /// Runs the run unit and gives what it reported. It owns its data, so the scheduler polls it beside the lane. Only an
    /// exclusive run holds a `token` from its start.
    ///
    /// A libtest binary lists its cases first, and so do the doctests of a library when a name can select one. A run
    /// of the shared class asks for its complete thread budget, which the scheduler bounds by the cap of the test
    /// runs. A case of a group with `threads` or `cores` runs on a grant of its own. A list returns its token before
    /// its body waits. An exclusive run asks for each idle token.
    async fn run(mut self, token: Option<Token>) -> Tested {
        if self.tested.status.is_err() {
            return self.tested;
        }
        let started = Instant::now();
        let slot = TestSlot {
            process: token.is_some(),
            held: token,
        };
        if let Some((path, case)) = self.case.take() {
            return self.ui(path, case, started).await;
        }
        if let Err(error) = self.place().await {
            self.tested.status = Err(error);
            self.tested.duration = rt::elapsed(started);
            return self.tested;
        }
        if let Some(campaign) = self.campaign.take() {
            return self.campaign(campaign, slot.held, started).await;
        }
        match self.cases(slot, started).await {
            Ok(()) | Err(Done) => {
                self.tested.refused = self.draft.and_then(Draft::refused);
                self.tested
            }
        }
    }

    /// Runs the case `path` of a `ui` crate. `--failed` compares a case only when its last outcome failed. The run of the
    /// build writes the note of each `ui` crate once its cases end ([`note_sets`](super::note_sets)).
    async fn ui(mut self, path: String, case: CaseRun, started: Instant) -> Tested {
        if let Some(key) = self.history.filter(|_| self.failed_only) {
            let note = noted(self.runtime, (&self.store, &self.notes), &key).await;
            let last = (note.as_deref().and_then(History::read))
                .and_then(|history| history.cases.into_iter().find(|case| case.name == path));
            if last.is_some_and(|case| case.outcome != Case::Failed) {
                self.tested.cases = vec![(path, Case::Filtered)];
                self.tested.duration = rt::elapsed(started);
                return self.tested;
            }
        }
        let mut tested = case.tested(self.runtime, self.tested, self.blobs, self.bless).await;
        tested.duration = rt::elapsed(started);
        if let Some(feed) = &self.feed {
            lines(feed, &tested);
        }
        tested
    }

    /// Places the binary at its place in `target/`, from where it runs, as Cargo runs it, so a test finds the binaries
    /// of its package beside it. Each binary that its tests run (`CARGO_BIN_EXE_<name>`) goes to its final file first.
    /// A test that links trybuild finds its features beside it too. The scratch directory of a test or a bench crate
    /// exists before it runs, as Cargo creates it.
    async fn place(&mut self) -> Result<(), Diagnostic> {
        if self.places.is_empty() && self.fixtures.is_empty() && self.scratch.is_none() {
            return Ok(());
        }
        let (store, places) = (self.store.clone(), std::mem::take(&mut self.places));
        let (binary, project, fingerprint, scratch) = (
            self.binary.take().unwrap_or_default(),
            self.project.take(),
            self.fingerprint.take(),
            self.scratch.take(),
        );
        let fixtures = std::mem::take(&mut self.fixtures);
        let place = move || {
            for (program, file) in fixtures {
                program.placed.get_or_init(|| file.place(&store).map(drop)).clone()?;
            }
            places.into_iter().try_for_each(|file| file.place(&store).map(drop))?;
            let prepare = || {
                if let Some(project) = project {
                    crate::exec::cases::create(&project)?;
                }
                if let Some(scratch) = scratch {
                    std::fs::create_dir_all(scratch)?;
                }
                fingerprint.map_or(Ok(()), |(dir, text)| {
                    std::fs::create_dir_all(&dir)?;
                    crate::sys::fs::write_whole(&dir, "test.json", text.as_bytes())
                })
            };
            prepare().map_err(|error| unstarted(&binary, &error))
        };
        self.runtime.blocking(usize::MAX, place).await
    }

    /// Runs a campaign of `sr fuzz` on one thread. Its request returns the process token so the next run can list.
    async fn campaign(mut self, campaign: Fuzzing, token: Option<Token>, started: Instant) -> Tested {
        let (send, mut receive) = rt::channel();
        self.ready.borrow_mut().push(Ready {
            test: self.test,
            slots: Slots::Cases {
                most: Some(1),
                whole: true,
            },
            token,
            send,
        });
        let Some(held) = receive.next().await else {
            cancelled(&mut self.tested, false, started);
            return self.tested;
        };
        // A campaign keeps no history, so its bytes are the share of its token.
        let memory = self.admission.room(&self.room, None, (1, self.jobs));
        let ran = (self.runtime, self.stop, &held.tokens[0], memory);
        let live = self.feed.as_deref().zip(self.action);
        let halt = self.halt.as_deref();
        let mut tested = fuzzed(ran, (self.spec, campaign), self.tested, self.blobs, (halt, live)).await;
        drop(held);
        tested.duration = rt::elapsed(started);
        if let Some(feed) = &self.feed {
            lines(feed, &tested);
        }
        tested
    }

    /// Lists and selects cases. A valid saved pass starts no process and takes no slot.
    async fn cases(&mut self, mut slot: TestSlot, started: Instant) -> Result<(), Done> {
        let runner = self.identified.as_ref().is_some_and(|(_, runner)| runner.is_some());
        let identity = self.identity(started).await?;
        let listed = self.list(&mut slot, identity.as_deref(), runner, started).await?;
        let earlier = self.earlier().await;
        let missing = earlier.as_ref().err().copied().unwrap_or(Reason::History);
        let earlier = earlier.ok();
        let selection = self.selection(earlier.as_ref(), listed.listed, started)?;
        let mut chosen = (self.choose(&mut slot, (&listed, earlier.as_ref()), selection.as_deref(), started)).await?;
        // A run of one process of a libtest binary that chose some of its cases runs them by their exact names, and
        // its tree takes them in its key, so a pass of each case in one process stands for no run of fewer.
        let subset =
            match self.tested.shared_process && selection.is_none() && chosen.chosen.len() < self.tested.cases.len() {
                true => {
                    let picked = (self.tested.cases.iter().enumerate())
                        .map(|(at, (name, _))| (name, chosen.chosen.contains(&at)));
                    libtest_args(self.doctest, &exactly(picked, (self.exact, &self.words)))
                }
                false => Vec::new(),
            };
        // A case runs with its name, so its launch differs from that of a run of one process.
        let inventory = identity.as_deref().unwrap_or(self.harness.as_str());
        let launch = if chosen.alone {
            reuse::first(
                &self.context,
                inventory,
                &self.args,
                alone_args((self.exact, &chosen.named), ""),
            )
        } else {
            reuse::first(
                &self.context,
                inventory,
                &self.args,
                subset.iter().map(OsString::as_os_str),
            )
        };
        let earlier = self.adopt(launch, earlier, &chosen).await;
        let checked = (self.checked((&listed, earlier.as_ref(), missing), &mut chosen, started)).await?;
        let run = self.run_settings(&chosen, &listed);
        let tree = (self.tree(
            launch,
            (&listed, earlier.as_ref(), missing),
            (&mut chosen, run),
            started,
        ))
        .await?;
        let (held, place) = (self.grant(slot.held, (&listed, &chosen, run), earlier.as_ref(), started)).await?;
        // The history of a run counts its time from its grant, so a wait for the grant takes no token from it.
        let granted = Instant::now();
        self.spec.args.extend(std::mem::take(&mut self.args));
        // libtest takes the count of its threads once, at its start, and starts no more of them than it has tests. A
        // thread can wait for a process or a timer. So the threads of a run of one process are the jobs, and its tokens
        // are only the CPU time that it uses. A group with `threads` bounds them by its places, and a cap of the threads
        // or the `cores` of a group by the tokens.
        if chosen.shared && (self.doctest || self.tested.shared_process) {
            let bounded = held.cap.is_some() || run.cores.is_some();
            let most = if bounded { held.tokens.len() } else { self.jobs };
            let count = place.as_ref().map_or(most, |(_, places)| most.min(*places));
            let threads = libtest_args(self.doctest, &[format!("--test-threads={count}").into()]);
            self.spec.args.extend(threads);
        }
        let alone = chosen.alone;
        match alone {
            true => self.alone((held, chosen, checked), started).await,
            false => {
                let (given, cases) = ((listed.listed, selection.as_deref()), (chosen.chosen, subset));
                self.one((held, place), (run, tree), given, cases, earlier.as_ref(), started)
                    .await?;
            }
        }
        self.tested.granted = rt::elapsed(granted);
        kept(self.runtime, &self.target, &mut self.tested).await;
        // A run of one process gives the line of each case that it ran at its end.
        if let Some(feed) = self.feed.as_ref().filter(|_| !alone) {
            lines(feed, &self.tested);
        }
        self.remember(earlier.as_ref()).await;
        Ok(())
    }

    async fn remember(&mut self, earlier: Option<&History>) {
        let keys = (&self.store, self.history.take(), self.launch);
        remember(self.runtime, keys, &mut self.tested, earlier).await;
    }

    /// The history `earlier` with each pass of `launch` that it lacks for a chosen case, from the last runs of the
    /// launch in any worktree. A run that can reuse no pass takes none.
    async fn adopt(&mut self, launch: B3, earlier: Option<History>, chosen: &Chosen) -> Option<History> {
        if !self.reusing || self.history.is_none() {
            return earlier;
        }
        self.launch = Some(launch);
        let stands = |own: &History| match chosen.alone {
            true => {
                let standing = own.standing(launch);
                (chosen.chosen.iter()).all(|&at| standing.contains(unmarked(&self.tested.cases[at].0)))
            }
            false => own.step_stands(launch),
        };
        if earlier.as_ref().is_some_and(stands) {
            return earlier;
        }
        let store = self.store.clone();
        let Some(passes) = self.runtime.blocking(0, move || launched(&store, launch)).await else {
            return earlier;
        };
        let mut own = earlier.unwrap_or_else(|| History {
            launch: Some(launch),
            ..History::default()
        });
        self.adopted = own.adopt(launch, passes);
        Some(own)
    }

    /// The end of a run whose saved passes stand for each of its cases. No process starts. The history of this worktree
    /// changes only when it took a pass of another run.
    async fn reused(&mut self, earlier: Option<&History>, started: Instant) -> Done {
        self.tested.duration = rt::elapsed(started);
        if self.adopted {
            self.remember(earlier).await;
        }
        Done
    }

    /// The identity of the binary, with the content of its runner.
    async fn identity(&mut self, started: Instant) -> Result<Option<String>, Done> {
        let Some((binary, runner)) = self.identified.take() else {
            return Ok(None);
        };
        let binary = match self.removed {
            Some(digest) => digest,
            None => self.program_digest(binary, started).await?,
        };
        let runner = match runner {
            Some((program, args)) => Some(runner_identity(self.program_digest(program, started).await?, &args)),
            None => None,
        };
        Ok(Some(identity_of(&binary, self.harness, runner)))
    }

    /// Reads the program that supplies the identity. The file worker can reuse a digest from an unchanged file.
    async fn program_digest(&mut self, program: PathBuf, started: Instant) -> Result<B3, Done> {
        let (program, stat) = self.runtime.metadata(program).await;
        let stat = stat.ok().map(|metadata| metadata.tuple);
        let notes = self.store.root().join(crate::sys::fs::DIGEST_NOTES);
        match self.runtime.digest(program.clone(), stat, Some(notes)).await {
            Ok(digest) => Ok(digest),
            // The user can start a runner with no right to read it, such as the `sudo` of macOS. Its metadata names it.
            Err(error) if stat.is_some() && error.kind() == std::io::ErrorKind::PermissionDenied => {
                Ok(B3::of(format!("{stat:?}").as_bytes()))
            }
            Err(error) => {
                self.tested.status = Err(unstarted(&program, &error));
                self.tested.duration = rt::elapsed(started);
                Err(Done)
            }
        }
    }

    /// Ends the run of a binary that a sweep removed, before its first process ([`Tested::unlinked`]).
    fn linked(&mut self) -> Result<(), Done> {
        self.tested.unlinked = self.removed.is_some();
        if self.tested.unlinked { Err(Done) } else { Ok(()) }
    }

    /// Takes a machine grant before a list or a body can start its first process.
    async fn admit(&mut self, slot: &mut TestSlot, listed: bool, started: Instant) -> Result<(), Done> {
        self.linked()?;
        if !slot.process {
            let (send, mut receive) = rt::channel();
            self.ready.borrow_mut().push(Ready {
                test: self.test,
                slots: Slots::Process,
                token: slot.held.take(),
                send,
            });
            let Some(mut grant) = receive.next().await else {
                cancelled(&mut self.tested, listed, started);
                return Err(Done);
            };
            slot.held = Some(grant.tokens.pop().expect("a process grant has one token"));
            slot.process = true;
        }
        Ok(())
    }

    /// Runs the harness to list its cases. A launch error ends the run before it can report any cases.
    async fn list_process(
        &mut self,
        slot: &mut TestSlot,
        spec: &ProcessSpec,
        tree: Option<&mut Tree>,
        started: Instant,
    ) -> Result<crate::sys::process::ProcessResult, Done> {
        self.admit(slot, true, started).await?;
        let token = slot.held.as_ref().expect("the harness list has one process slot");
        let context = (self.runtime, self.stop, token);
        match tree {
            Some(tree) => super::start(context, (spec, self.draft.as_ref()), Some(tree)).await,
            None => executed(context, spec, (false, self.draft.as_ref())).await,
        }
        .map_err(|status| {
            self.tested.status = status;
            self.tested.duration = rt::elapsed(started);
            Done
        })
    }

    /// A binary has a content identity. Rustdoc expands source, so its list also requires the inputs of that expansion.
    async fn inventory(&self, key: String, docs: Option<B3>) -> Option<Vec<(String, Case)>> {
        let store = self.store.clone();
        let bytes = self
            .runtime
            .blocking(0, move || store.note(crate::store::Notes::List, &key))
            .await?;
        let Some(first) = docs else { return noted_cases(&bytes) };
        let (key, names) = bytes.split_first_chunk::<32>()?;
        let check = Check {
            first,
            history: Ok(reuse::Key::Saved(B3::from_bytes(*key))),
            explain: false,
            timeout: None,
        };
        let (_, verdict) = self
            .inputs()
            .check(self.runtime, &self.store, vec![check], (false, false, false))
            .await
            .pop()?;
        if !matches!(verdict, Verdict::Reuse(..)) {
            return None;
        }
        noted_cases(names)
    }

    /// Gets cases from a saved harness list, from the fuzz corpus, or by running the harness.
    async fn list(
        &mut self,
        slot: &mut TestSlot,
        identity: Option<&str>,
        runner: bool,
        started: Instant,
    ) -> Result<Listed, Done> {
        let note = identity.map(str::to_owned).filter(|_| self.harness == Harness::Libtest);
        let listed = self.harness != Harness::Custom;
        // Each case takes its settings from the groups of `[test]`. A run unit that no group can take checks no name of
        // a case.
        let candidates = self.settings.candidates(&of_case(&self.identities, None));
        // A list of doctests costs rustdoc the parse and the expansion of the whole library, as their run does, and the
        // run names each doctest that it runs. So a run of doctests lists none when no word, argument, `--failed`,
        // `--no-capture`, or group takes a doctest by its name.
        let unlisted = self.doctest
            && self.selector.is_none()
            && !(self.failed_only || self.selects || self.shown)
            && candidates.is_empty();
        let docs = (self.doctest && !unlisted && self.reusing)
            .then(|| reuse::first(&self.context, "rustdoc --list", &self.listing, std::iter::empty()));
        // A runner can filter the list. Its untraced listing inherits even the values that a private test replaces.
        // Keep that environment out of the case identity. Each pass checks its own observations.
        let inventory = match &note {
            Some(binary) if runner => {
                let env = reuse::block(self.spec.env.iter().map(|(k, v)| (k.as_os_str(), v.as_os_str())));
                Some(format!("{binary} {} {env}", self.context))
            }
            _ => note.clone().or_else(|| docs.map(|first| format!("rustdoc {first}"))),
        };
        let noted = match &inventory {
            Some(key) => self.inventory(key.clone(), docs).await,
            None => None,
        };
        if let Some(cases) = noted {
            self.tested.cases = cases;
        } else if let Some(inputs) = self.inputs.take() {
            // The inputs of the corpus of a fuzz crate are its cases, which no process lists. A corpus with no input
            // gives the empty input (SR5063). One with a name that is no UTF-8 starts no process (SR5064).
            let mut inputs = inputs.map_err(|name| {
                self.tested.status = Err(unnamed(&self.tested.named(), &name));
                self.tested.duration = rt::elapsed(started);
                Done
            })?;
            self.tested.inputless = inputs.is_empty();
            inputs.extend(self.tested.inputless.then(|| "empty input".to_owned()));
            self.tested.cases = inputs.into_iter().map(|name| (name, Case::Filtered)).collect();
        } else if listed && !unlisted {
            let mut list = self.spec.clone();
            list.args.extend_from_slice(&self.listing);
            let mut tree = match docs {
                Some(first) => self
                    .tracer(true, started)
                    .await?
                    .map(|traced| Tree::new(Some((traced, first, None)), self.tested.named())),
                None => None,
            };
            let began = Instant::now();
            let result = self.list_process(slot, &list, tree.as_mut(), started).await;
            let mut observation = None;
            if let Some(tree) = tree {
                let complete = result
                    .as_ref()
                    .is_ok_and(|r| r.status == Status::Exited(0) && r.stdout.complete() && !r.leaked);
                let ran = (complete, rt::elapsed(began), false, None);
                let ended = complete.then_some(Status::Exited(0));
                let ((key, _), (reason, _), ..) =
                    tree.end((self.runtime, &self.store, self.inputs()), ran, ended).await;
                if reason == Reason::Eligible {
                    observation = key;
                }
            }
            let result = result?;
            match listed_cases(&result.stdout, self.doctest) {
                Some(cases) if result.status == Status::Exited(0) => {
                    if let Some(key) = inventory.filter(|_| docs.is_none() || observation.is_some()) {
                        let payload = list_note(&cases, observation);
                        let store = self.store.clone();
                        self.runtime
                            .blocking(payload.len(), move || {
                                store.write_note(crate::store::Notes::List, &key, &payload)
                            })
                            .await;
                    }
                    self.tested.cases = cases;
                }
                cases => {
                    // A list that is not one of libtest fails the run, as a list that fails does.
                    if cases.is_none() {
                        self.tested.cases = vec![(self.tested.krate.clone(), Case::Failed)];
                    }
                    self.tested.duration = rt::elapsed(started);
                    let timeout = self
                        .settings
                        .timeout
                        .map(|seconds| (seconds, self.settings.table(None)));
                    ended(self.runtime, &mut self.tested, result, self.blobs.clone(), timeout).await;
                    return Err(Done);
                }
            }
        }
        Ok(Listed {
            note,
            listed,
            unlisted,
            candidates,
        })
    }

    /// The history of the run unit. A replaced test keeps no outcome, so `--failed` does not select it, and the record
    /// drops it.
    async fn earlier(&self) -> Result<History, Reason> {
        let key = self.history.clone().ok_or(Reason::History)?;
        let store = self.store.clone();
        let mut history = self
            .runtime
            .blocking(0, move || {
                let bytes =
                    store
                        .read_note(crate::store::Notes::History, &key)
                        .map_err(|error| match error.kind() {
                            std::io::ErrorKind::NotFound => Reason::History,
                            std::io::ErrorKind::InvalidData => Reason::BadHistory,
                            _ => Reason::Storage,
                        })?;
                History::read(&bytes).ok_or(Reason::BadHistory)
            })
            .await?;
        history
            .cases
            .retain(|case| !self.replaced.iter().any(|test| test == unmarked(&case.name)));
        Ok(history)
    }

    /// The cases of `--failed`: each case of the list of the run unit, or of its one test when it lists none, failed
    /// when its last recorded outcome in `earlier` failed. A run unit with no failed case runs no process.
    fn selection(
        &mut self,
        earlier: Option<&History>,
        listed: bool,
        started: Instant,
    ) -> Result<Option<Vec<(String, Case)>>, Done> {
        match (earlier, self.failed_only) {
            (Some(earlier), true) => {
                let cases = match listed {
                    true => self.tested.cases.clone(),
                    false => vec![(self.tested.krate.clone(), Case::Filtered)],
                };
                let failed: FastSet<&str> = (earlier.cases.iter())
                    .filter(|case| case.outcome == Case::Failed)
                    .map(|case| unmarked(&case.name))
                    .collect();
                let marked: Vec<(String, Case)> = (cases.into_iter())
                    .map(|(name, _)| match failed.contains(name.as_str()) {
                        true => (name, Case::Failed),
                        false => (name, Case::Filtered),
                    })
                    .collect();
                if !marked.iter().any(|(_, case)| *case == Case::Failed) {
                    self.tested.cases = marked;
                    self.tested.duration = rt::elapsed(started);
                    return Err(Done);
                }
                Ok(Some(marked))
            }
            (None, true) => {
                self.tested.unrecorded = true;
                Ok(None)
            }
            (_, false) => Ok(None),
        }
    }

    /// Selects cases from an earlier selection, a filtered harness list, or the full list.
    /// The words of `sr test` then select by name. A replaced test runs no case.
    async fn choose(
        &mut self,
        slot: &mut TestSlot,
        (listed, earlier): (&Listed, Option<&History>),
        selection: Option<&[(String, Case)]>,
        started: Instant,
    ) -> Result<Chosen, Done> {
        let shared = self.class == Class::Shared;
        // A libtest binary of `sr test` runs each case in a process of its own, with `--exact`, unless a group with
        // `process = "shared"` takes it. With arguments, its list with them names the cases that they select.
        self.tested.shared_process =
            self.harness == Harness::Libtest && shared && self.settings.shared(&listed.candidates);
        let alone = self.harness == Harness::Libtest && shared && !self.tested.shared_process;
        // The run gives the cases of one process the count of their threads, as it does for doctests.
        if self.tested.shared_process {
            self.args = without_threads(&self.args);
        }
        let chosen: Vec<usize> = match (selection, alone && self.selects) {
            (Some(selection), _) => (selection.iter().enumerate())
                .filter(|(_, (_, case))| *case == Case::Failed)
                .map(|(at, _)| at)
                .collect(),
            (None, true) => {
                let mut list = self.spec.clone();
                list.args.extend(self.args.iter().chain(&self.listing).cloned());
                let result = self.list_process(slot, &list, None, started).await?;
                let Some(selected) = (result.status == Status::Exited(0))
                    .then(|| listed_cases(&result.stdout, false))
                    .flatten()
                else {
                    self.tested.duration = rt::elapsed(started);
                    let timeout = self
                        .settings
                        .timeout
                        .map(|seconds| (seconds, self.settings.table(None)));
                    ended(self.runtime, &mut self.tested, result, self.blobs.clone(), timeout).await;
                    return Err(Done);
                };
                (self.tested.cases.iter().enumerate())
                    .filter(|(_, (name, _))| selected.iter().any(|(known, _)| known == name))
                    .map(|(at, _)| at)
                    .collect()
            }
            (None, false) => (0..self.tested.cases.len()).collect(),
        };
        // The words of `sr test` select the cases of a list by their names.
        let mut chosen: Vec<usize> = match &self.selector {
            Some(selector) if listed.listed => (chosen.into_iter())
                .filter(|&at| selector.takes(&of_case(&self.identities, Some(self.tested.cases[at].0.as_str()))))
                .collect(),
            _ => chosen,
        };
        // Only a libtest binary has replaced tests, and each of its chosen cases is a place in its list. A custom harness
        // has no list: under `--failed`, its chosen case is a place in its selection.
        if !self.replaced.is_empty() {
            chosen.retain(|&at| !self.replaced.contains(&self.tested.cases[at].0));
        }
        // A run unit whose arguments, words, and replaced tests leave no case starts no process, and its record keeps
        // each earlier outcome.
        if (alone || (self.selector.is_some() && listed.listed)) && chosen.is_empty() {
            self.tested.duration = rt::elapsed(started);
            // An empty inventory records a known zero cost and no failures. A filtered run keeps the prior cases.
            if self.tested.cases.is_empty() && earlier.is_none_or(|last| !last.cases.is_empty()) {
                self.remember(earlier).await;
            }
            return Err(Done);
        }
        // rustdoc runs the doctests that the words take, by a word of each name, as `cargo test <word>` gives its word to
        // rustdoc. With `--exact`, or with names whose words other names hold, each doctest runs.
        if self.selector.is_some() && self.harness == Harness::Doctest && chosen.len() < self.tested.cases.len() {
            let names: Vec<&str> = self.tested.cases.iter().map(|(name, _)| name.as_str()).collect();
            match doctest_words(&names, &chosen).filter(|_| !self.exact) {
                Some(words) => {
                    let words: Vec<OsString> = words.into_iter().map(OsString::from).collect();
                    self.args.extend(libtest_args(self.doctest, &words));
                }
                None => chosen = (0..self.tested.cases.len()).collect(),
            }
        }
        // A run of one process takes the settings of its chosen cases.
        let root = self.settings.case(&[], &[]);
        let mut cases = Vec::new();
        if alone && !listed.candidates.is_empty() {
            cases = vec![root; self.tested.cases.len()];
            for &at in &chosen {
                let case = of_case(&self.identities, Some(self.tested.cases[at].0.as_str()));
                cases[at] = self.settings.case(&listed.candidates, &[case]);
            }
        }
        let named: Vec<String> = (self.tested.cases.iter())
            .filter(|(name, _)| alone && self.words.contains(name))
            .map(|(name, _)| name.clone())
            .collect();
        Ok(Chosen {
            shared,
            alone,
            chosen,
            root,
            cases,
            named,
        })
    }

    /// Request a tracer only for a process that needs new evidence.
    async fn tracer(&mut self, listed: bool, started: Instant) -> Result<Option<reuse::Traced>, Done> {
        self.linked()?;
        let (send, mut receive) = rt::channel();
        self.requests.borrow_mut().push((self.test, send));
        let mut tracer = receive.next().await.ok_or_else(|| {
            cancelled(&mut self.tested, listed, started);
            Done
        })?;
        if let Some(traced) = &mut tracer {
            traced.doctest = self.doctest;
            traced.forced = (!self.reusing).then_some(self.tested.decision.execution);
        } else {
            self.tested.decision.end(reuse::untraced());
        }
        Ok(tracer)
    }

    fn inputs(&self) -> reuse::Inputs<'_> {
        self.environment.inputs(&self.spec)
    }

    /// Match the selected cases to their history once. A complete hit starts no process.
    async fn checked<'h>(
        &mut self,
        (listed, earlier, missing): (&Listed, Option<&'h History>, Reason),
        chosen: &mut Chosen,
        started: Instant,
    ) -> Result<Checked<'h>, Done> {
        let mut checked = Checked::default();
        if !chosen.alone {
            return Ok(checked);
        }
        let cases = &self.tested.cases;
        checked.whole = chosen.chosen.len() == cases.len();
        let lines: FastMap<_, _> = earlier
            .iter()
            .flat_map(|history| &history.cases)
            .map(|line| (line.name.as_str(), line))
            .collect();
        checked.records = cases
            .iter()
            .map(|(name, _)| lines.get(name.as_str()).copied())
            .collect();
        drop(lines);
        if self.seed.is_some() || self.failed_only || self.verifying {
            checked.seeds = checked
                .records
                .iter()
                .map(|&line| {
                    self.seed.or_else(|| {
                        line.filter(|line| self.failed_only && line.outcome == Case::Failed)?
                            .seed
                    })
                })
                .collect();
        }
        let tracing = self.reusing || checked.seeds.iter().any(Option::is_some);
        let Some(inventory) = listed.note.as_deref().filter(|_| tracing) else {
            return Ok(checked);
        };
        let mut keys = Vec::with_capacity(chosen.chosen.len());
        let checks = chosen
            .chosen
            .iter()
            .map(|&at| {
                let args = alone_args((self.exact, &chosen.named), &cases[at].0);
                let first = reuse::first(&self.context, inventory, &self.args, args);
                keys.push(first);
                let history = if self.reusing {
                    checked.records[at]
                        .ok_or(missing)
                        .and_then(|line| line.candidate(self.seed, true))
                } else {
                    Err(self.tested.decision.execution)
                };
                let timeout = chosen
                    .cases
                    .get(at)
                    .copied()
                    .unwrap_or(chosen.root)
                    .timeout
                    .map(|(seconds, _)| Duration::from_secs(seconds.into()));
                Check {
                    first,
                    history,
                    explain: true,
                    timeout,
                }
            })
            .collect();
        let mode = (self.verifying, self.affected, self.seed.is_some());
        let verdicts = self
            .inputs()
            .candidates(self.runtime, &self.store, checks, mode)
            .await
            .map_err(|error| {
                self.tested.status = Err(Diagnostic::error("SR5080", error.to_string()));
                Done
            })?;
        self.tested.decisions = vec![self.tested.decision.clone(); cases.len()];
        if self.verifying {
            checked.verified = vec![None; cases.len()];
        }
        // A run that starts again gives the line of each reused case then.
        if (verdicts.iter()).any(|(_, verdict)| !matches!(verdict, Verdict::Reuse(..))) {
            self.linked()?;
        }
        let mut running = Vec::new();
        for ((at, first), (decision, verdict)) in std::mem::take(&mut chosen.chosen).into_iter().zip(keys).zip(verdicts)
        {
            if self.reusing {
                self.tested.decisions[at] = decision;
            }
            let seed = checked.records[at].and_then(|line| line.seed);
            match verdict {
                Verdict::Reuse(origin, _) => {
                    self.adopted |= origin.team && checked.records[at].is_none_or(|line| !line.serves());
                    self.tested.cases[at].1 = Case::Passed;
                    self.tested.reused.push((at, origin, seed));
                    if let Some(feed) = &self.feed {
                        feed.ended(|| self.tested.suite(), &self.tested.cases[at].0, "reused", None);
                    }
                    continue;
                }
                Verdict::Verify(origin, observed) => {
                    checked.seeds[at] = seed.or(checked.seeds[at]);
                    checked.verified[at] = Some((origin, observed));
                }
                Verdict::Run => {
                    running.push(at);
                    continue;
                }
                Verdict::Trace => {}
            }
            if checked.firsts.is_empty() {
                checked.firsts = vec![None; self.tested.cases.len()];
            }
            checked.firsts[at] = Some(first);
            running.push(at);
        }
        chosen.chosen = running;
        if chosen.chosen.is_empty() {
            return Err(self.reused(earlier, started).await);
        }
        if !checked.firsts.is_empty() {
            checked.traced = self.tracer(listed.listed, started).await?;
            if checked.traced.is_none() {
                for &at in &chosen.chosen {
                    if checked.firsts[at].is_some() {
                        self.tested.decisions[at].end(reuse::untraced());
                    }
                }
            }
        }
        Ok(checked)
    }

    /// The settings of a run of one process: the groups of its chosen cases, or of the one test that the plan names. So
    /// a group of test names takes no custom harness, and a run with no chosen case takes no group.
    fn run_settings(&self, chosen: &Chosen, listed: &Listed) -> CaseSettings {
        match (chosen.alone, listed.listed) {
            (true, _) => chosen.root,
            (false, true) => {
                let cases: Vec<_> = (chosen.chosen.iter())
                    .map(|&at| of_case(&self.identities, Some(self.tested.cases[at].0.as_str())))
                    .collect();
                self.settings.case(&listed.candidates, &cases)
            }
            (false, false) => {
                let one: Vec<_> = (self.one.iter())
                    .map(|name| of_case(&self.identities, Some(name.as_str())))
                    .collect();
                self.settings.case(&listed.candidates, &one)
            }
        }
    }

    /// The tree of a run of one process, of doctests, of a custom harness, or of a libtest binary of a group with
    /// `process = "shared"`, which is one unit of reuse: its process tree. Its `first` key is that of a case, with the
    /// arguments of its process before its grant: those of rustdoc or of the runner, then those of the run, then those
    /// that name its cases. The tree takes the rules of a case ([`Launch::checked`]). When the store holds a pass of
    /// the tree for its inputs of now, and the line of history of each of its cases is that pass, it starts no process.
    /// A tree of no case, such as the doctests of a library with none, takes the step of the history in place of the
    /// lines. Its cases are its chosen cases, or the cases of its last run when only a run names them. A replay of a
    /// fuzz crate takes no trace: libFuzzer reads `system_clock` inside the image of the target, so no trace of a
    /// replay can give a reuse (owner, 2026-11-20).
    async fn tree(
        &mut self,
        first: B3,
        (listed, earlier, missing): (&Listed, Option<&History>, Reason),
        (chosen, run): (&mut Chosen, CaseSettings),
        started: Instant,
    ) -> Result<(Option<TracedTree>, Option<Verifying>), Done> {
        let harness = self.harness;
        if !chosen.shared || chosen.alone || !matches!(harness, Harness::Doctest | Harness::Custom | Harness::Libtest) {
            return Ok((None, None));
        }
        let lines: FastMap<&str, &Recorded> = (earlier.iter())
            .flat_map(|earlier| &earlier.cases)
            .map(|line| (unmarked(&line.name), line))
            .collect();
        let names: Vec<String> = match self.tested.cases.is_empty() {
            true => (earlier.iter().flat_map(|earlier| &earlier.cases))
                .map(|line| line.name.clone())
                .collect(),
            false => (chosen.chosen.iter())
                .map(|&at| self.tested.cases[at].0.clone())
                .collect(),
        };
        // Under `--failed`, the tree takes the seed of its failed run, so its failure repeats.
        let failed_only = self.failed_only;
        let failed =
            |name: &String| (lines.get(unmarked(name))).filter(|line| failed_only && line.outcome == Case::Failed);
        let given = self.seed.or_else(|| names.iter().find_map(|name| failed(name)?.seed));
        if given.is_none() && !self.reusing {
            return Ok((None, None));
        }
        let step = earlier.and_then(|history| history.step.as_ref());
        let history = if self.reusing {
            step.ok_or_else(|| match earlier {
                None => missing,
                Some(_) if lines.values().any(|line| line.ran_alone()) => Reason::Shared,
                Some(_) => Reason::NoResult,
            })
            .and_then(|step| step.candidate(self.seed))
            .and_then(|key| {
                for name in &names {
                    let line = lines.get(unmarked(name)).ok_or(Reason::History)?;
                    if line.candidate(self.seed, false)? != key {
                        return Err(Reason::Shared);
                    }
                }
                Ok(key)
            })
        } else {
            Err(self.tested.decision.execution)
        };
        // The time of a run of doctests holds that of their compile, which has no limit.
        let limit = run.timeout.filter(|_| !self.doctest);
        let check = Check {
            first,
            history,
            explain: true,
            timeout: limit.map(|(seconds, _)| each_of(names.len(), seconds)),
        };
        let mode = (self.verifying, self.affected, given.is_some());
        let mut inputs = self.inputs();
        inputs.cases = Some(&self.tested.cases);
        let (decision, verdict) = inputs
            .candidates(self.runtime, &self.store, vec![check], mode)
            .await
            .map_err(|error| {
                self.tested.status = Err(Diagnostic::error("SR5080", error.to_string()));
                Done
            })?
            .pop()
            .expect("one decision for one process");
        if self.reusing {
            self.tested.decision = decision;
        }
        // A trace that requested system entropy keys no pass ([`reuse::why`]).
        let entropy = |seed: Option<u64>| {
            seed.map(|seed| Entropy {
                seed,
                failed: None,
                host: false,
                drawn: true,
            })
        };
        match verdict {
            Verdict::Verify(origin, observed) => {
                let answer = self.tracer(listed.listed, started).await?;
                let passes: Vec<String> = (names.iter())
                    .filter(|name| {
                        lines
                            .get(unmarked(name))
                            .is_some_and(|line| line.outcome == Case::Passed)
                    })
                    .cloned()
                    .collect();
                let seed = (names.iter().find_map(|name| lines.get(unmarked(name))?.seed))
                    .or_else(|| step.and_then(|step| step.seed));
                let verifying = Verifying {
                    origin,
                    observed,
                    passes,
                    blobs: self.blobs.clone(),
                    earlier: Ok([None, None]),
                    ended: None,
                };
                Ok((answer.map(|traced| (traced, first, given.or(seed))), Some(verifying)))
            }
            Verdict::Reuse(origin, inventory) => {
                let imported = inventory.is_some();
                if let Some(cases) = inventory {
                    let signed = cases.iter().map(|(name, _)| unmarked(name));
                    if !listed.unlisted && !signed.eq(names.iter().map(|name| unmarked(name))) {
                        self.tested.status = Err(Diagnostic::error(
                            "SR5080",
                            "the signed test inventory differs from the selected cases",
                        ));
                        return Err(Done);
                    }
                    self.tested.cases = cases
                        .into_iter()
                        .map(|(name, ignored)| (name, if ignored { Case::Ignored } else { Case::Passed }))
                        .collect();
                    chosen.chosen = (0..self.tested.cases.len()).collect();
                    self.adopted = true;
                } else if self.tested.cases.is_empty() {
                    self.tested.cases = names.into_iter().map(|name| (name, Case::Filtered)).collect();
                    chosen.chosen = (0..self.tested.cases.len()).collect();
                }
                self.tested.tree = (
                    Some(origin.key),
                    if imported {
                        None
                    } else {
                        entropy(step.and_then(|step| step.seed))
                    },
                );
                for &at in &chosen.chosen {
                    let seed = if imported {
                        None
                    } else {
                        let Some(line) = lines.get(unmarked(&self.tested.cases[at].0)) else {
                            continue;
                        };
                        self.tested.cases[at] = (line.name.clone(), line.outcome);
                        line.seed
                    };
                    self.tested.tree = (Some(origin.key), entropy(seed));
                    let (name, outcome) = &self.tested.cases[at];
                    let status = if *outcome == Case::Passed {
                        self.tested.reused.push((at, origin, seed));
                        "reused"
                    } else {
                        outcome.as_str()
                    };
                    if let Some(feed) = &self.feed {
                        feed.ended(|| self.tested.suite(), name, status, None);
                    }
                }
                Err(self.reused(earlier, started).await)
            }
            Verdict::Trace => {
                let answer = self.tracer(listed.listed, started).await?;
                Ok((answer.map(|traced| (traced, first, given)), None))
            }
            Verdict::Run => Ok((None, None)),
        }
    }

    /// Returns the inventory token before the body requests its places. A shared root lets the command select each ungrouped case.
    /// A nested run can grow its inherited grant. A run of one process takes all its tokens before launch: those that its
    /// last run used, which is its CPU time over the time from its grant to its end, rounded up, and at most one for each
    /// case. A replay of libFuzzer runs one input at a time. A run of doctests that lists none has the cases of its last
    /// run. With no history it takes the tokens that are free, up to the cap, and waits for no more: a wait for each
    /// token can wait behind a build script that waits for a test.
    async fn grant(
        &mut self,
        mut token: Option<Token>,
        (listed, chosen, run): (&Listed, &Chosen, CaseSettings),
        earlier: Option<&History>,
        started: Instant,
    ) -> Result<(Grant, Option<(OwnedSemaphorePermit, usize)>), Done> {
        self.linked()?;
        let cases = match self.harness {
            Harness::Fuzz => Some(1),
            _ if listed.unlisted => earlier.map(|earlier| earlier.cases.len()),
            _ => Some(chosen.chosen.len()),
        };
        let width = cases.unwrap_or(usize::MAX);
        let used = earlier
            .and_then(|earlier| usize::try_from(earlier.cpu?.div_ceil(earlier.micros.max(1))).ok())
            .unwrap_or(usize::MAX);
        let mut place = None;
        if let (false, Some((group, threads))) = (chosen.alone, run.threads)
            && let Some(places) = self.group_places[group].clone()
        {
            let (send, mut receive) = rt::channel();
            self.ready.borrow_mut().push(Ready {
                test: self.test,
                slots: Slots::Cases {
                    most: Some(0),
                    whole: true,
                },
                token: token.take(),
                send,
            });
            if receive.next().await.is_none() {
                cancelled(&mut self.tested, listed.listed, started);
                return Err(Done);
            }
            let count = width.clamp(1, usize::try_from(threads).unwrap_or(usize::MAX));
            let taken = places.acquire_many_owned(u32::try_from(count).unwrap_or(threads)).await;
            place = taken.ok().map(|taken| (taken, count));
        }
        let own = (chosen.chosen.iter())
            .filter(|&&at| chosen.cases.get(at).is_none_or(|case| !case.grouped()))
            .count();
        let most = chosen.shared.then(|| {
            if chosen.alone && self.admission.dispatch.is_some() {
                return 0;
            }
            match chosen.alone {
                true => own,
                false => match (run.cores, &place) {
                    (Some(_), _) => run.tokens(),
                    (None, Some((_, count))) => used.min(*count),
                    (None, None) if listed.listed => used.min(width),
                    (None, None) => 1,
                },
            }
            .max(1)
        });
        let (send, mut receive) = rt::channel();
        self.ready.borrow_mut().push(Ready {
            test: self.test,
            slots: Slots::Cases {
                most,
                whole: !chosen.alone && cases.is_some(),
            },
            token,
            send,
        });
        let Some(held) = receive.next().await else {
            cancelled(&mut self.tested, listed.listed, started);
            return Err(Done);
        };
        Ok((held, place))
    }

    /// Runs each chosen case in a process of its own, on `held`.
    async fn alone(&mut self, (held, chosen, checked): (Grant, Chosen, Checked<'_>), started: Instant) {
        // Remove the overwritten values once, before each case clones the launch.
        self.spec.env.retain(|(name, _)| !reuse::private_variable(name));
        let lone = Lone {
            admission: self.admission,
            spec: &self.spec,
            inputs: self.environment.inputs(&self.spec),
            named: chosen.named,
            exact: self.exact,
            settings: &self.settings,
            root: chosen.root,
            cases: chosen.cases,
            records: checked.records,
            shown: self.shown,
            halt: self.halt.clone(),
            feed: self.feed.clone(),
            verifying: self.verifying,
            places: &self.group_places,
            room: &self.room,
            ready: (self.ready, self.test),
            jobs: self.jobs,
            firsts: checked.firsts,
            traced: checked.traced,
            seeds: checked.seeds,
            verified: checked.verified,
            draft: self.draft.as_ref(),
        };
        let running = chosen.chosen.len();
        each(
            (self.runtime, self.stop, held),
            &lone,
            &mut self.tested,
            chosen.chosen,
            self.blobs.clone(),
        )
        .await;
        let tested = &mut self.tested;
        tested.duration = rt::elapsed(started);
        let complete =
            tested.alone.len() == running && !matches!(tested.status, Ok(Status::Cancelled | Status::CaptureFailed));
        if self.probe_shared && checked.whole && complete && matches!(tested.status, Ok(Status::Exited(101))) {
            tested.comparison = compare(self.runtime, self.stop, &lone, tested).await;
            tested.duration = rt::elapsed(started);
        }
    }

    /// Runs the chosen cases in one process, on `held` and the `place` of its group, with the settings `run` and the
    /// trace of `tree`. A retry runs only the cases that failed, by their exact names, with the other arguments of the
    /// run. With `--exact`, a word of the arguments that names a case selects it too, so `--skip` keeps out each such
    /// case that did not fail. rustdoc splits each test argument at white space, and the name of each doctest holds a
    /// space, so no argument names one doctest: a retry runs each doctest again.
    async fn one(
        &mut self,
        (held, place): (Grant, Option<(OwnedSemaphorePermit, usize)>),
        (run, (tree, mut verifying)): (CaseSettings, (Option<TracedTree>, Option<Verifying>)),
        (listed, selection): (bool, Option<&[(String, Case)]>),
        (chosen, subset): (Vec<usize>, Vec<OsString>),
        earlier: Option<&History>,
        started: Instant,
    ) -> Result<(), Done> {
        let first = self.spec.args.clone();
        let (doctest, exact, words) = (self.doctest, self.exact, &self.words);
        let again = |cases: &[(String, Case)]| -> Vec<OsString> {
            let mut args = first.clone();
            if listed && !doctest {
                let failed = cases.iter().map(|(name, case)| (name, *case == Case::Failed));
                args.extend(libtest_args(doctest, &exactly(failed, (exact, words))));
            }
            args
        };
        // rustdoc gives the count of its doctests when they start ([`super::list::round`]).
        let tests = if doctest { 1 } else { chosen.len() };
        self.spec.deadline = run.timeout.map(|(seconds, _)| each_of(tests, seconds));
        self.spec.rounds = (doctest && (run.timeout.is_some() || run.slow.is_some())).then_some(super::list::round);
        let timeout = run
            .timeout
            .map(|(seconds, group)| (seconds, self.settings.table(group)));
        // A run of one process is one start, of the recorded peak of its run.
        let peak = earlier.and_then(|earlier| earlier.peak);
        let memory = self.admission.room(&self.room, peak, (held.tokens.len(), self.jobs));
        // An untraced execution must keep the same private environment.
        let launch = tree.as_ref().map(|(_, first, _)| *first);
        let mut tree = (tree.is_some() || self.tested.decision.execution == Reason::Untraced)
            .then(|| Tree::new(tree, self.tested.named()));
        let process_context = (self.runtime, self.stop, &held.tokens[0], memory);
        let (ran, longest, slowest) = match self.harness {
            Harness::Fuzz => {
                let replay = Replay {
                    spec: &self.spec,
                    draft: self.draft.as_ref(),
                    retries: run.retries,
                    timeout: timeout.clone(),
                    shown: self.shown,
                    halt: self.halt.as_deref(),
                    blobs: self.blobs.clone(),
                };
                let (ran, slowest) = replayed(process_context, &replay, &mut self.tested, chosen).await;
                (ran.map(|()| None), slowest, slowest)
            }
            _ => {
                match selection {
                    Some(selection) => self.spec.args = again(selection),
                    None => self.spec.args.extend_from_slice(&subset),
                }
                // A fresh run of a reused pass runs a case that fails once more, so a pass then names it flaky.
                let retries = if verifying.is_some() {
                    run.retries.max(1)
                } else {
                    run.retries
                };
                let (ran, retried) = ((&mut self.tested, tree.as_mut(), verifying.as_mut()), (retries, again));
                let process = (&mut self.spec, self.listing.as_slice(), self.draft.as_ref());
                let (ran, longest, slowest) = attempts(process_context, process, ran, retried).await;
                (ran.map(Some), longest, slowest)
            }
        };
        drop((held, place));
        // The trace of the last process keys the tree. A clean pass of each of its chosen cases in one process records its
        // pass, and a failure keeps its seed. A run that ended compares with the pass that it verifies, traced or not.
        let status = ran.as_ref().ok().and_then(Option::as_ref).map(|result| result.status);
        let finished = status.filter(|status| !matches!(status, Status::Cancelled | Status::CaptureFailed));
        let mut fresh = None;
        if let Some(tree) = tree {
            // A verification whose first process ended with another status than 0 ran again, so its run keys no pass.
            let passed = finished == Some(Status::Exited(0))
                && self.tested.flaky.is_empty()
                && verifying.as_ref().is_none_or(|verifying| verifying.ended.is_none())
                && (self.tested.cases.iter()).all(|(_, case)| !matches!(case, Case::Failed | Case::Unstarted));
            let micros = crate::sys::rt::micros(longest);
            let ran = (
                passed,
                micros,
                self.tested.leaked,
                verifying.as_ref().map(|check| check.origin.key),
            );
            let mut inputs = self.inputs();
            inputs.cases = Some(&self.tested.cases);
            let (tree, why, observed, kept) = tree.end((self.runtime, &self.store, inputs), ran, finished).await;
            if passed && tree.0.is_none() {
                self.tested.decision.launch = launch;
            }
            self.tested.decision.end(if !self.tested.flaky.is_empty() {
                (Reason::Flaky, None)
            } else if !passed && why.0 == Reason::Eligible {
                (Reason::Shared, None)
            } else {
                why
            });
            (self.tested.tree, self.tested.kept, fresh) = (tree, kept, Some(observed));
        }
        let compared = verifying.take().filter(|_| finished.is_some());
        self.tested.duration = rt::elapsed(started);
        self.tested.slow = (run.slow)
            .filter(|&(slow, _)| slowest > each_of(self.tested.ran(), slow))
            .map(|(slow, group)| (slow, self.settings.table(group), slowest));
        match ran {
            Ok(Some(result)) => ended(self.runtime, &mut self.tested, result, self.blobs.clone(), timeout).await,
            Ok(None) => {}
            Err(status) => {
                self.tested.status = status;
                return Err(Done);
            }
        }
        if let Some(verifying) = compared {
            let fresh = fresh.unwrap_or(Err((Reason::Untraced, None)));
            verifying.end(self.runtime, fresh, &mut self.tested).await;
        }
        Ok(())
    }
}

/// The time of one process of `tests` tests, each of which can take `seconds`.
fn each_of(tests: usize, seconds: u32) -> Duration {
    Duration::from_secs(seconds.into()).saturating_mul(u32::try_from(tests).unwrap_or(u32::MAX).max(1))
}
