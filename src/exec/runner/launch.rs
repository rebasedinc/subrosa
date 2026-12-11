//! The launch of a run unit: what it runs, its process, and its list and run of cases.

use super::{
    Case, Class, Described, Draft, Entropy, FinalFile, Fuzzing, Grant, Harness, History, Lone, Notes, Owned, Places,
    Ready, Recorded, Replay, Room, RunUnit, Slots, TestAdmission, Tested, Tests, Tree, Verifying, alone_args, attempts,
    cancelled, corpus, doctest_words, each, ended, exactly, executed, fuzzed, identity_of, kept, lines, list_note,
    listed_cases, noted, noted_cases, of_case, recorded, remember, replayed, runner_identity, shared_passes, unmarked,
    unnamed, unstarted, within, without_threads,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    exec::{
        Ended, Feed, Run,
        action::{Exec, Stop},
        cases::CaseRun,
        reuse::{self, Origin},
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
        probe_shared: bool,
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
            grant: None,
            cases: Vec::new(),
            ui_coverage: None,
            stdout: None,
            stderr: None,
            slow: None,
            flaky: Vec::new(),
            unrecorded: false,
            leaked: false,
            alone: Vec::new(),
            shared_process: false,
            shared_passes: Vec::new(),
            probe_shared,
            reused: Vec::new(),
            verified: Vec::new(),
            tree: (None, None),
            blessed: None,
            campaign: None,
            input: None,
            minimized: None,
            refused: None,
        }
    }
}

impl Exec<'_> {
    /// The run of the run unit `test`: the [`Launch::run`] of what it runs ([`Exec::describe`]), or of what the run
    /// unit of a bundle runs on this host ([`Exec::unbundled`]).
    pub(in crate::exec) fn test<'r>(
        &self,
        io: (&'r rt::Context, &'r Stop, &'r RefCell<Vec<Ready>>, &'r reuse::Requests),
        test: usize,
        (tests, token, feed): (&Tests, Token, Option<(Arc<Feed>, u32)>),
        admission: TestAdmission<'r>,
    ) -> impl Future<Output = Tested> + use<'r> {
        let described = match self.bundled.get(test) {
            Some(bundled) => self.unbundled(bundled),
            None => self.describe(test),
        };
        Launch::new(self, io, (test, described), (tests, feed), admission).run(token)
    }

    /// What the run unit `test` runs, once its binary and each binary that its tests run have linked.
    pub(in crate::exec) fn describe(&self, test: usize) -> Described {
        let run_unit = self.tests[test];
        let u = &self.units.units[run_unit.unit()];
        let harness = run_unit.harness(self.units);
        let runner = self.runners.iter().find(|runner| runner.triple == u.triple);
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
                let own = main(unit).map(|(done, name)| (done, name, binary.clone(), Holder::Subrosa));
                let places: Vec<FinalFile> = (own.into_iter().chain(finals))
                    .flat_map(|(done, name, path, holder)| {
                        let pdb = crate::exec::materialize::pdb(name);
                        let beside = path.with_file_name(&pdb);
                        let bundle = path.with_added_extension("dSYM");
                        let dwarf = format!("{name}.dwp");
                        let debug = path.with_added_extension("dwp");
                        let held = |name: &str| crate::exec::materialize::held(done, name, holder);
                        [
                            FinalFile {
                                source: format!("{}/{name}", done.dir),
                                path,
                                program: true,
                                held: held(name),
                            },
                            // The PDB of a test binary stays a copy.
                            FinalFile {
                                source: format!("{}/{pdb}", done.dir),
                                path: beside,
                                program: false,
                                held: held(&pdb).filter(|_| holder == Holder::User),
                            },
                            FinalFile {
                                source: format!("{}/{name}.dSYM", done.dir),
                                path: bundle,
                                program: false,
                                held: None,
                            },
                            FinalFile {
                                source: format!("{}/{dwarf}", done.dir),
                                path: debug,
                                program: false,
                                held: held(&dwarf).filter(|_| holder == Holder::User),
                            },
                        ]
                    })
                    .collect();
                // The runner of its target starts the binary, after the arguments of the runner.
                let (program, args) = match runner {
                    Some(runner) => (runner.program.clone(), runner.args(binary.clone().into_os_string())),
                    None => (binary.clone(), Vec::new()),
                };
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
                if let Some(runner) = runner.filter(|runner| runner.doctests) {
                    spec.args
                        .extend(["--test-runtool".into(), runner.program.clone().into_os_string()]);
                    for arg in &runner.args {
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
        let runner = runner.map(|runner| (runner.program.clone(), runner.args.clone()));
        let doctest = match run_unit {
            RunUnit::Binary(_) => None,
            RunUnit::Doctests { at, .. } => Some(self.units.doctests[at].1.as_slice()),
        };
        let (env, libraries) = self.program(run_unit.unit(), doctest);
        let run = Run {
            path: spec.program.clone(),
            env,
            libraries,
            tools: Some(self.tools()),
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
        text.string(features.text());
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
/// them by name. A nightly `rustc`, which compiles each doctest, reads the time of day at its start unless `RUSTC_ICE`
/// is `0`. That read keeps each run of the doctests from reuse, so they run with `RUSTC_ICE=0` when no variable of the
/// run sets it.
fn environment(tests: &Tests, run: &Run, spec: &mut ProcessSpec, doctest: bool) -> Vec<(OsString, OsString)> {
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
    if doctest && !env.iter().any(ice) {
        env.push(("RUSTC_ICE".into(), "0".into()));
    }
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
    /// The key of the history note of a run of the shared class.
    history: Option<String>,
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
    real: PathBuf,
    workspace: Arc<str>,
    /// The inputs of the corpus of a fuzz crate, which are its cases, and the campaign of `sr fuzz`.
    inputs: Option<Result<Vec<String>, String>>,
    campaign: Option<Fuzzing>,
    bless: bool,
    notes: Arc<Notes>,
    blobs: (Store, Option<Arc<Operation>>),
    store: Store,
    /// `--failed`, whether the arguments select cases, `--no-capture`, and `--seed`.
    failed_only: bool,
    selects: bool,
    shown: bool,
    seed: Option<u64>,
    halt: Option<Arc<AtomicBool>>,
    selector: Option<Selector>,
    /// The feed of human output, and the action of the run unit, which names its progress in the live line.
    feed: Option<Arc<Feed>>,
    action: Option<u32>,
    /// The case of a `ui` crate, with its path.
    case: Option<(String, CaseRun)>,
    /// What the run places before it starts ([`Launch::place`]).
    places: Vec<FinalFile>,
    binary: Option<PathBuf>,
    project: Option<(PathBuf, String)>,
    fingerprint: Option<(PathBuf, String)>,
    scratch: Option<PathBuf>,
    replaced: Vec<String>,
    one: Option<String>,
    identities: Vec<Owned>,
    /// What the run reports, which each phase fills.
    tested: Tested,
}

/// The initial CPU slot. The first process needs the full memory reservation of this test unit.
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
    /// Whether the list marks a binary whose cases never supplied a reusable pass.
    marked: bool,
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
struct Checked {
    /// The first key of each case that runs, with whether it runs traced.
    firsts: Vec<Option<(B3, bool)>>,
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
        // Rustdoc reports each case when it runs the library. Only a selector that can exclude a case needs its list.
        let selector = tests
            .selector
            .as_ref()
            .filter(|selector| !doctest || selector.names_tests() || !selector.takes(&of_case(&identities, None)));
        spec.env = environment(tests, &run, &mut spec, doctest);
        let holds = |flags: &[&str]| (tests.args.iter()).any(|arg| flags.iter().any(|flag| arg == *flag));
        let (exact, captured) = (holds(&["--exact"]), holds(&["--nocapture", "--no-capture"]));
        let words: Vec<String> = (tests.args.iter().filter_map(|arg| arg.to_str()))
            .map(str::to_owned)
            .collect();
        // The doctests of a library run on the threads of their grant. So a
        // `--test-threads` of the arguments gives way to the count of the run, which stays within the cap.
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
        let reusing =
            tests.settings.reuse && !tests.no_capture && tests.coverage.is_empty() && exec.candidate.is_none();
        let context = reuse::context(&exec.lowering.toolchain, &spec);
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
        let tested = Tested::new((package, krate, kind, set, harness), class, tests.probe_shared);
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
            reusing,
            verifying: tests.verify_reuse,
            affected: tests.affected,
            target: exec.target.clone(),
            context,
            real: exec.root.clone(),
            workspace: exec.test_workspace(),
            inputs,
            campaign,
            bless: tests.bless,
            notes: Arc::clone(&exec.notes),
            blobs: (exec.store.clone(), exec.operation.clone()),
            store: exec.store.clone(),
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
            binary,
            project,
            fingerprint,
            scratch,
            replaced,
            one,
            identities,
            tested,
        }
    }

    /// Runs the run unit on `token`, its list token, and gives what it reported. It owns its data, so the scheduler
    /// polls it beside the lane.
    ///
    /// A libtest binary lists its cases first, and so do the doctests of a library when a name can select one. A run
    /// of the shared class asks for its complete thread budget, which the scheduler bounds by the cap of the test
    /// runs. A case of a group with `threads` or `cores` runs on a grant of its own. A list returns its token before
    /// its body waits. An exclusive run asks for each idle token.
    async fn run(mut self, token: Token) -> Tested {
        let started = Instant::now();
        let slot = TestSlot {
            held: Some(token),
            process: self.class == Class::Exclusive,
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
        if self.places.is_empty() && self.scratch.is_none() {
            return Ok(());
        }
        let (store, places) = (self.store.clone(), std::mem::take(&mut self.places));
        let (binary, project, fingerprint, scratch) = (
            self.binary.take().unwrap_or_default(),
            self.project.take(),
            self.fingerprint.take(),
            self.scratch.take(),
        );
        let place = move || {
            for FinalFile {
                source,
                path,
                program,
                held,
            } in &places
            {
                let unplaced = |error| {
                    crate::exec::bundle::unwritten(path, &error).note(format!("the stored test artifact is `{source}`"))
                };
                match held {
                    Some(held) if !store.share(source, path, *held).map_err(unplaced)? => {
                        return Err(crate::exec::materialize::changed(path));
                    }
                    Some(_) => {}
                    None if *program => store.materialize(source, path).map_err(unplaced)?,
                    None => match std::fs::symlink_metadata(store.path(source)) {
                        Ok(entry) if entry.is_dir() => store.materialize_directory(source, path).map_err(unplaced)?,
                        Ok(_) => store.materialize(source, path).map_err(unplaced)?,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(unplaced(error)),
                    },
                }
            }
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

    /// Lists and selects cases. A valid saved pass releases the slot without starting a process.
    async fn cases(&mut self, mut slot: TestSlot, started: Instant) -> Result<(), Done> {
        let identity = self.identity(started).await?;
        let listed = self.list(&mut slot, identity.as_deref(), started).await?;
        let earlier = self.earlier().await;
        let selection = self.selection(earlier.as_ref(), listed.listed, started)?;
        let mut chosen = (self.choose(&mut slot, (&listed, earlier.as_ref()), selection.as_deref(), started)).await?;
        let checked = (self.checked((&listed, earlier.as_ref()), &mut chosen, started)).await?;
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
        let run = self.run_settings(&chosen, &listed);
        let tree = (self.tree(
            identity.as_deref(),
            (&listed, earlier.as_ref()),
            (&mut chosen, &subset, run),
            started,
        ))
        .await?;
        let (width, known) = self.width(listed.unlisted, earlier.as_ref(), chosen.chosen.len());
        let (held, place) = (self.grant(slot.held, (&listed, &chosen, run), (width, known), started)).await?;
        // The history of a run counts its time from its grant, so a wait for the grant takes no token from it.
        let (granted, tokens) = (Instant::now(), u64::try_from(held.tokens.len()).unwrap_or(u64::MAX));
        self.spec.args.extend(std::mem::take(&mut self.args));
        // libtest runs at most one doctest, or one case of a run of one process, for each token of the grant, and for
        // each place of the group.
        if chosen.shared && (self.doctest || self.tested.shared_process) {
            let count = (place.as_ref()).map_or(held.tokens.len(), |(_, count)| held.tokens.len().min(*count));
            let threads = libtest_args(self.doctest, &[format!("--test-threads={count}").into()]);
            self.spec.args.extend(threads);
        }
        let alone = chosen.alone;
        match alone {
            true => {
                self.alone((held, chosen, checked), (listed.note, earlier.as_ref()), started)
                    .await
            }
            false => {
                let (given, cases) = ((listed.listed, selection.as_deref()), (chosen.chosen, subset));
                self.one((held, place), (run, tree), given, cases, earlier.as_ref(), started)
                    .await?;
            }
        }
        (self.tested.granted, self.tested.grant) = (rt::elapsed(granted), (!alone).then_some(tokens));
        kept(self.runtime, &self.target, &mut self.tested).await;
        // A run of one process gives the line of each case that it ran at its end.
        if let Some(feed) = self.feed.as_ref().filter(|_| !alone) {
            lines(feed, &self.tested);
        }
        remember(
            self.runtime,
            (&self.store, self.history.take()),
            &self.tested,
            earlier.as_ref(),
        )
        .await;
        Ok(())
    }

    /// The identity of the binary, with the content of its runner.
    async fn identity(&mut self, started: Instant) -> Result<Option<String>, Done> {
        let Some((binary, runner)) = self.identified.take() else {
            return Ok(None);
        };
        let binary = self.program_digest(binary, started).await?;
        let runner = match runner {
            Some((program, args)) => Some(runner_identity(self.program_digest(program, started).await?, &args)),
            None => None,
        };
        Ok(Some(identity_of(&binary, self.harness, runner)))
    }

    /// Reads the program that supplies the identity. The file worker can reuse a digest from an unchanged file.
    async fn program_digest(&mut self, program: PathBuf, started: Instant) -> Result<B3, Done> {
        let (program, stat) = self.runtime.metadata(program).await;
        let notes = self.store.root().join(crate::sys::fs::DIGEST_NOTES);
        self.runtime
            .digest(program.clone(), stat.ok().map(|metadata| metadata.tuple), Some(notes))
            .await
            .map_err(|error| {
                self.tested.status = Err(unstarted(&program, &error));
                self.tested.duration = rt::elapsed(started);
                Done
            })
    }

    /// Exchanges the inspection slot for a machine grant before a list or a body can start a process.
    async fn admit(&mut self, slot: &mut TestSlot, listed: bool, started: Instant) -> Result<(), Done> {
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
        started: Instant,
    ) -> Result<crate::sys::process::ProcessResult, Done> {
        self.admit(slot, true, started).await?;
        let token = slot.held.as_ref().expect("the harness list has one process slot");
        executed((self.runtime, self.stop, token), spec, (false, self.draft.as_ref()))
            .await
            .map_err(|status| {
                self.tested.status = status;
                self.tested.duration = rt::elapsed(started);
                Done
            })
    }

    /// Gets cases from a saved harness list, from the fuzz corpus, or by running the harness.
    async fn list(&mut self, slot: &mut TestSlot, identity: Option<&str>, started: Instant) -> Result<Listed, Done> {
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
        // The note of an earlier list of the same libtest binary stands in for its list. A note that is gone or does not
        // validate costs one list.
        let noted = match note.clone() {
            Some(key) => {
                let store = self.store.clone();
                (self.runtime)
                    .blocking(0, move || store.note(crate::store::Notes::List, &key))
                    .await
                    .and_then(noted_cases)
            }
            None => None,
        };
        let marked = noted.as_ref().is_some_and(|(_, marked)| *marked);
        if let Some((cases, _)) = noted {
            self.tested.cases = cases;
        } else if let Some(inputs) = self.inputs.take() {
            // The inputs of the corpus of a fuzz crate are its cases, which no process lists. A corpus with no input
            // starts no process (SR5063), and neither does one with a name that is no UTF-8 (SR5064).
            let inputs = inputs.unwrap_or_else(|name| {
                self.tested.status = Err(unnamed(&self.tested.named(), &name));
                Vec::new()
            });
            if inputs.is_empty() {
                self.tested.duration = rt::elapsed(started);
                return Err(Done);
            }
            self.tested.cases = inputs.into_iter().map(|name| (name, Case::Filtered)).collect();
        } else if listed && !unlisted {
            let mut list = self.spec.clone();
            list.args.extend_from_slice(&self.listing);
            let result = self.list_process(slot, &list, started).await?;
            match listed_cases(&result.stdout, self.doctest) {
                Some(cases) if result.status == Status::Exited(0) => {
                    if let Some(key) = note.clone() {
                        let payload = list_note(&cases, false);
                        let store = self.store.clone();
                        (self.runtime)
                            .blocking(0, move || {
                                store.write_note(crate::store::Notes::List, &key, payload.as_bytes())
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
            marked,
        })
    }

    /// The history of the run unit. A replaced test keeps no outcome, so `--failed` does not select it, and the record
    /// drops it.
    async fn earlier(&self) -> Option<History> {
        let key = self.history.clone()?;
        let store = self.store.clone();
        let note = (self.runtime)
            .blocking(0, move || store.note(crate::store::Notes::History, &key))
            .await;
        let mut history = note.as_deref().and_then(History::read);
        if let Some(history) = &mut history {
            (history.cases).retain(|case| !self.replaced.iter().any(|test| test == unmarked(&case.name)));
        }
        history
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
        // The cases of one process run on the threads of their grant, as doctests do.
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
                let result = self.list_process(slot, &list, started).await?;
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
            remember(self.runtime, (&self.store, self.history.take()), &self.tested, earlier).await;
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

    /// Checks each chosen case of a run of case processes against the store. Each chosen case whose pass the store holds
    /// for its inputs of now, and whose last line of history is that pass with no flaky mark, starts no process and
    /// shows as reused. Under `--verify-reuse`, such a case runs traced in place of its reuse, with the seed of its pass
    /// and the record of the pass to compare. Each other eligible case runs traced, unless the last
    /// traced run of its first key could not be reused. A case runs traced with the seed that it is given: that of
    /// `--seed`, else under `--failed` that of its failed run, so its failure repeats. With `--seed`, a pass is reused
    /// only when its run had that seed.
    async fn checked(
        &mut self,
        (listed, earlier): (&Listed, Option<&History>),
        chosen: &mut Chosen,
        started: Instant,
    ) -> Result<Checked, Done> {
        let (mut firsts, mut traced, mut whole) = (Vec::new(), None, false);
        let recorded: FastMap<&str, u64> = (earlier.iter().flat_map(|earlier| &earlier.cases))
            .filter(|line| self.failed_only && line.outcome == Case::Failed)
            .filter_map(|line| Some((line.name.as_str(), line.seed?)))
            .collect();
        let mut seeds: Vec<Option<u64>> = (self.tested.cases.iter())
            .map(|(name, _)| (self.seed.or_else(|| recorded.get(name.as_str()).copied())).filter(|_| chosen.alone))
            .collect();
        let mut verified = Vec::new();
        let seeded = seeds.iter().any(Option::is_some);
        let checked = seeded || (self.reusing && !listed.marked);
        if let (true, true, Some(inventory)) = (chosen.alone, checked, listed.note.as_deref()) {
            whole = chosen.chosen.len() == self.tested.cases.len();
            let keys: Vec<B3> = (chosen.chosen.iter())
                .map(|&at| {
                    let case: Vec<OsString> = (self.args.iter().cloned())
                        .chain(alone_args((self.exact, &chosen.named), &self.tested.cases[at].0))
                        .collect();
                    reuse::first(&self.context, inventory, &case)
                })
                .collect();
            let (send, mut receive) = rt::channel();
            self.requests.borrow_mut().push((self.test, send));
            let Some(answer) = receive.next().await else {
                cancelled(&mut self.tested, listed.listed, started);
                return Err(Done);
            };
            traced = answer;
            let inputs = reuse::Inputs {
                root: &self.real,
                workspace: &self.workspace,
                env: &self.spec.env,
            };
            let verdicts = inputs.check(self.runtime, &self.store, &keys).await;
            let lines: FastMap<&str, &Recorded> = (earlier.iter())
                .flat_map(|earlier| &earlier.cases)
                .map(|line| (line.name.as_str(), line))
                .collect();
            firsts = vec![None; self.tested.cases.len()];
            verified = vec![None; self.tested.cases.len()];
            let mut running = Vec::with_capacity(chosen.chosen.len());
            for ((at, first), verdict) in std::mem::take(&mut chosen.chosen).into_iter().zip(keys).zip(verdicts) {
                let line = lines.get(self.tested.cases[at].0.as_str());
                let timeout = chosen.cases.get(at).copied().unwrap_or(chosen.root).timeout;
                let stands = |origin: &Origin| {
                    self.reusing
                        && within(origin, timeout)
                        && line.is_some_and(|line| line.outcome == Case::Passed && line.is(origin, self.seed))
                };
                match verdict {
                    reuse::Verdict::Passed(origin, observed) if self.verifying && stands(&origin) => {
                        seeds[at] = line.and_then(|line| line.seed).or(seeds[at]);
                        verified[at] = Some((origin, observed));
                        firsts[at] = Some((first, true));
                        running.push(at);
                    }
                    reuse::Verdict::Passed(origin, _) if !self.affected && stands(&origin) => {
                        self.tested.cases[at].1 = Case::Passed;
                        self.tested.reused.push((at, origin, line.and_then(|line| line.seed)));
                        if let Some(feed) = &self.feed {
                            feed.ended(Ended {
                                suite: self.tested.suite(),
                                name: self.tested.cases[at].0.clone(),
                                outcome: "reused",
                                micros: None,
                            });
                        }
                    }
                    verdict => {
                        let traced = seeds[at].is_some() || !matches!(verdict, reuse::Verdict::Untraced);
                        firsts[at] = Some((first, traced));
                        running.push(at);
                    }
                }
            }
            chosen.chosen = running;
            if chosen.chosen.is_empty() {
                self.tested.duration = rt::elapsed(started);
                remember(self.runtime, (&self.store, self.history.take()), &self.tested, earlier).await;
                return Err(Done);
            }
        }
        Ok(Checked {
            firsts,
            traced,
            whole,
            seeds,
            verified,
        })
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
    /// `process = "shared"`, which is one unit of reuse: its process tree. Its first key is that of a case, with the
    /// arguments of its process before its grant: those of rustdoc or of the runner, then those of the run, then
    /// `subset`. The tree takes the rules of a case ([`Launch::checked`]). When the store holds a pass of the tree for
    /// its inputs of now, and the line of history of each of its cases is that pass, it starts no process. A tree of no
    /// case, such as the doctests of a library with none, takes the step of the history in place of the lines. Its
    /// cases are its chosen cases, or the cases of its last run when only a run names them. A replay of a fuzz crate
    /// takes no trace: libFuzzer reads `system_clock` inside the image of the target, so no trace of a replay can give
    /// a reuse (owner, 2026-11-20).
    async fn tree(
        &mut self,
        identity: Option<&str>,
        (listed, earlier): (&Listed, Option<&History>),
        (chosen, subset, run): (&mut Chosen, &[OsString], CaseSettings),
        started: Instant,
    ) -> Result<(Option<TracedTree>, Option<Verifying>), Done> {
        let harness = self.harness;
        if !chosen.shared || chosen.alone || !matches!(harness, Harness::Doctest | Harness::Custom | Harness::Libtest) {
            return Ok((None, None));
        }
        let process: Vec<OsString> = self.args.iter().chain(subset).cloned().collect();
        let identity = identity.unwrap_or(harness.as_str());
        let first = reuse::first(&self.context, identity, &process);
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
        let (send, mut receive) = rt::channel();
        self.requests.borrow_mut().push((self.test, send));
        let Some(answer) = receive.next().await else {
            cancelled(&mut self.tested, listed.listed, started);
            return Err(Done);
        };
        let inputs = reuse::Inputs {
            root: &self.real,
            workspace: &self.workspace,
            env: &self.spec.env,
        };
        let verdict = inputs.check(self.runtime, &self.store, &[first]).await.pop();
        let (seed, step) = (self.seed, earlier.and_then(|earlier| earlier.step));
        let stands = |origin: &Origin| match names.is_empty() {
            true => step.is_some_and(|step| step.is(origin, seed)),
            false => {
                let holds =
                    |line: &&Recorded| matches!(line.outcome, Case::Passed | Case::Ignored) && line.is(origin, seed);
                (names.iter()).all(|name| lines.get(unmarked(name)).is_some_and(holds))
            }
        };
        // A trace that requested system entropy keys no pass ([`reuse::reason`]).
        let entropy = |seed: Option<u64>| {
            seed.map(|seed| Entropy {
                seed,
                failed: None,
                host: false,
            })
        };
        let stood = |origin: &Origin| self.reusing && within(origin, run.timeout) && stands(origin);
        match verdict {
            Some(reuse::Verdict::Passed(origin, observed)) if self.verifying && stood(&origin) => {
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
            Some(reuse::Verdict::Passed(origin, _)) if !self.affected && stood(&origin) => {
                if self.tested.cases.is_empty() {
                    self.tested.cases = names.into_iter().map(|name| (name, Case::Filtered)).collect();
                    chosen.chosen = (0..self.tested.cases.len()).collect();
                }
                self.tested.tree = (Some(origin.key), entropy(step.and_then(|step| step.seed)));
                for &at in &chosen.chosen {
                    let Some(line) = lines.get(unmarked(&self.tested.cases[at].0)) else {
                        continue;
                    };
                    self.tested.cases[at] = (line.name.clone(), line.outcome);
                    self.tested.tree = (Some(origin.key), entropy(line.seed));
                    if line.outcome == Case::Passed {
                        self.tested.reused.push((at, origin, line.seed));
                    }
                    if let Some(feed) = &self.feed {
                        feed.ended(Ended {
                            suite: self.tested.suite(),
                            name: self.tested.cases[at].0.clone(),
                            outcome: match line.outcome {
                                Case::Passed => "reused",
                                outcome => outcome.as_str(),
                            },
                            micros: None,
                        });
                    }
                }
                self.tested.duration = rt::elapsed(started);
                remember(self.runtime, (&self.store, self.history.take()), &self.tested, earlier).await;
                Err(Done)
            }
            verdict => {
                let traced = given.is_some() || !matches!(verdict, Some(reuse::Verdict::Untraced));
                Ok((answer.filter(|_| traced).map(|traced| (traced, first, given)), None))
            }
        }
    }

    /// The threads of a run of one process, and whether the run knows their count: one for each of its `chosen` cases,
    /// and one for a replay of libFuzzer, which runs one input at a time. A run of doctests that lists none takes one
    /// for each case of its last run. With no history it knows no count, so it takes the tokens that are free, up to
    /// the cap, and waits for no more: a wait for each token can wait behind a build script that waits for a test. A
    /// run with history asks for the tokens that its last run used: its CPU time over the time from its grant to its
    /// end, rounded up. A run that used each token of its grant can use more, so it asks for twice its grant.
    fn width(&self, unlisted: bool, earlier: Option<&History>, chosen: usize) -> (usize, bool) {
        let (width, known) = match self.harness {
            Harness::Fuzz => (1, true),
            _ if unlisted => earlier.map_or((usize::MAX, false), |earlier| (earlier.cases.len(), true)),
            _ => (chosen, true),
        };
        let width = match earlier.and_then(|earlier| Some((earlier.cpu?, earlier.micros, earlier.grant))) {
            Some((cpu, micros, grant)) => {
                let used = usize::try_from(cpu.div_ceil(micros.max(1))).unwrap_or(usize::MAX);
                match grant.and_then(|grant| usize::try_from(grant).ok()) {
                    Some(grant) if used >= grant => width.min(grant.saturating_mul(2)),
                    _ => width.min(used),
                }
                .max(1)
            }
            None => width,
        };
        (width, known)
    }

    /// Returns the inventory token before the body requests its places. A shared root lets the command select each ungrouped case.
    /// A nested run can grow its inherited grant. A run in one process takes all its threads before launch.
    async fn grant(
        &mut self,
        mut token: Option<Token>,
        (listed, chosen, run): (&Listed, &Chosen, CaseSettings),
        (width, known): (usize, bool),
        started: Instant,
    ) -> Result<(Grant, Option<(OwnedSemaphorePermit, usize)>), Done> {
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
                    (None, Some((_, count))) => *count,
                    (None, None) if listed.listed => width,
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
                whole: !chosen.alone && known,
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
    async fn alone(
        &mut self,
        (held, chosen, checked): (Grant, Chosen, Checked),
        (note, earlier): (Option<String>, Option<&History>),
        started: Instant,
    ) {
        let lone = Lone {
            admission: self.admission,
            spec: &self.spec,
            named: chosen.named,
            exact: self.exact,
            settings: &self.settings,
            root: chosen.root,
            cases: chosen.cases,
            records: (earlier.iter())
                .flat_map(|earlier| earlier.records(&self.tested.cases))
                .collect(),
            shown: self.shown,
            halt: self.halt.clone(),
            feed: self.feed.clone(),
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
        // A run that checked each case of its binary and ran each one that it did not reuse, but reused none, recorded no
        // pass, and traced no failure, wins nothing: the note of its list marks the binary. A traced failure wins its
        // seed, which repeats it.
        let complete =
            tested.alone.len() == running && !matches!(tested.status, Ok(Status::Cancelled | Status::CaptureFailed));
        let won = !tested.reused.is_empty()
            || (tested.alone.iter()).any(|alone| match tested.cases[alone.case].1 {
                Case::Passed => alone.key.is_some(),
                Case::Failed => alone.entropy.is_some(),
                _ => false,
            });
        if let (true, true, false, Some(key)) = (checked.whole, complete, won, note) {
            let (store, payload) = (self.store.clone(), list_note(&tested.cases, true));
            (self.runtime)
                .blocking(0, move || {
                    store.write_note(crate::store::Notes::List, &key, payload.as_bytes())
                })
                .await;
        }
        // A case can fail in a process of its own and pass beside the other cases of its binary, as under `cargo test`,
        // when another case leaves state in the process that it needs. One run of the binary in one process finds each
        // such case, which stays failed, on a full run alone ([`Tests::probe_shared`]). Only a case whose own process
        // ended with a failure counts: a timeout or a stop says nothing of the state of a process, and one process has no
        // timeout for each case.
        let failed: Vec<usize> = (tested.alone.iter())
            .filter(|alone| tested.cases[alone.case].1 == Case::Failed)
            .filter(|alone| {
                matches!(alone.status, Ok(Status::Exited(code)) if code != 0)
                    || matches!(alone.status, Ok(Status::Signaled(_)))
            })
            .map(|alone| alone.case)
            .collect();
        let ended = !matches!(tested.status, Ok(Status::Cancelled | Status::CaptureFailed));
        if !failed.is_empty() && ended && self.tested.probe_shared {
            let ran = (
                self.runtime,
                self.stop,
                self.ready,
                self.test,
                &*self.room,
                self.jobs,
                self.admission,
            );
            let process = (&self.spec, self.draft.as_ref());
            self.tested.shared_passes = shared_passes(ran, process, &self.tested, failed).await;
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
        self.spec.deadline = run.timeout.map(|(seconds, _)| Duration::from_secs(seconds.into()));
        let timeout = run
            .timeout
            .map(|(seconds, group)| (seconds, self.settings.table(group)));
        // A run of one process is one start, of the recorded peak of its run.
        let peak = earlier.and_then(|earlier| earlier.peak);
        let memory = self.admission.room(&self.room, peak, (held.tokens.len(), self.jobs));
        // A traced tree runs with a private temporary directory, which the trace leaves out.
        let mut tree = tree.map(|(traced, first, given)| Tree {
            traced,
            first,
            temporary: None,
            given,
            unit: self.tested.named(),
            last: None,
        });
        let process_context = (self.runtime, self.stop, &held.tokens[0], memory);
        let (ran, slowest) = match self.harness {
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
                (ran.map(|()| None), slowest)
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
                let (ran, slowest) = attempts(process_context, process, ran, retried).await;
                (ran.map(Some), slowest)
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
            let micros = crate::sys::rt::micros(slowest);
            let ran = (passed, micros, self.tested.leaked);
            let (key, entropy, observed) =
                (tree.end((self.runtime, &self.store, &self.spec.env), ran, finished.is_some())).await;
            (self.tested.tree, fresh) = ((key, entropy), Some(observed));
        }
        let compared = verifying.take().filter(|_| finished.is_some());
        self.tested.duration = rt::elapsed(started);
        self.tested.slow = (run.slow)
            .filter(|&(slow, _)| slowest > Duration::from_secs(slow.into()))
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
            let fresh = fresh.unwrap_or_else(|| Err("its fresh run took no trace".to_owned()));
            verifying.end(self.runtime, fresh, &mut self.tested).await;
        }
        Ok(())
    }
}
