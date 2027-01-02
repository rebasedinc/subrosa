//! Execution. Each plan action runs in the store or reuses a result with the same key. The
//! query `Built` keeps the outcome of each action, so a warm no-op verifies the inputs of the outcome and runs
//! nothing.

mod action;
mod bundle;
mod cases;
mod coverage;
mod doc;
mod editor;
mod feed;
mod fmt;
mod home;
mod layout;
mod library;
mod link;
pub(crate) mod team;
pub(crate) use link::LinkerEntry;
pub(crate) use link::MSVC_ROLE;
#[cfg(target_os = "macos")]
pub use link::linker_entry as mac_link;
#[cfg(any(target_os = "macos", windows))]
pub use link::linker_entry;
mod materialize;
pub mod programs;
mod retained;
pub(crate) mod reuse;
mod run;
mod runner;
mod schedule;
mod shell;
mod trace;
mod verify;
mod why;

pub(crate) use action::Recall;
pub(crate) use retained::Retained;

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use action::{Compiler, Exec};
pub use bundle::{Bundle, Files, Held, Runnable, not_intact, write};
pub(crate) use bundle::{Bundled, Unbundled, ended as unbundled};
pub use cases::Blessed;
pub(crate) use cases::{CASE_CRATE, CASE_ROOT, PROJECT};
pub use coverage::{Counts, Coverage, Merged};
pub(crate) use doc::page;
pub(crate) use editor::Editor;
pub use feed::{Ended, Feed, Given, Header, Named, Sources};
pub(crate) use fmt::{Configured, Formatted, holder, rewrite, text};
pub use fmt::{Format, Formats};
pub(crate) use layout::{CARGO_TESTS, Notice, TestLayout};
pub(crate) use library::{Sourced, library};
pub use materialize::{Materialized, Placed, Program, Run, libraries};
pub(crate) use materialize::{Packed, SLICES, UNIVERSAL, universal};
pub use runner::{
    Alone, Blob, Campaign, Case, Class, Entropy, Fresh, Fuzz, Harness, History, Minimized, Panic, Skipped, Tested,
    Tests, panicked,
};
pub(crate) use runner::{CaseProcess, CaseReport};
pub(crate) use runner::{Runs, chosen, histories, last_runs, programs};
pub(crate) use trace::{TRACED, probing};
pub(crate) use verify::Repeated;
pub use verify::{Verdict, Verified};
pub(crate) use why::{lines, plan_lines};

use crate::{
    diagnostic::Diagnostic,
    digest::{self, B3},
    engine::{
        Cx, Engine, Failure, Query,
        inputs::{DirEntries, Drift, EnvOs, Home, PathKind, Probe, RealPath, Rewritten},
    },
    format::{
        events::{End, Kind, Log},
        rustc::Reported,
        state::{Decoder, Persist, Writer},
    },
    model::hash::{FastMap, FastSet},
    plan::{KeptIds, Lowered, Place, Plan, Request, Units},
    project::{self, Root},
    store::{self, Store},
    sys::{rt, rt::Mutex},
    toolchain::{Found, Lowering, Mode, lower::Lints},
};

/// The outcome of the actions of a plan in one mode, with the root of the store that holds their results.
#[derive(Debug)]
pub(crate) struct Built;

/// The private check whose inputs the saved workspace must validate during acceptance.
pub(crate) struct Accepted(pub(crate) crate::engine::Value<Outcome>);

/// How the work of one root unit of a build ended, for the coverage of a shard of `sr ci`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Covered {
    /// The unit ID.
    pub unit: B3,
    /// `Ran` when one of its actions or its test run ran, `Reused` when each action took an earlier result, `Failed`
    /// when one failed, and `None` when one did not end.
    pub end: Option<End>,
    /// The result key of each action of the unit, when the build gave its outcome.
    pub keys: Vec<B3>,
    /// The recorded microseconds of the actions of the unit, when the build gave its outcome, and of its test run from
    /// its grant, as its history note holds them. A plan of `sr ci` weighs the item of the unit so.
    pub micros: u64,
}

/// How the work of each root unit of `units` ended in a build of `lowering` that reported `report`, with `outcome` when
/// it succeeded. An action ends as its last end event says. With no event, an action whose result is in
/// `outcome` took it, as each action of a warm no-op does, and another one did not end. A test run of the unit that
/// failed, or that did not run in a run of the tests, fails or ends the unit, and its time counts with the recorded
/// time of the actions of the unit.
pub(crate) fn covered(units: &Units, lowering: &Lowering, report: &Report, outcome: Option<&Outcome>) -> Vec<Covered> {
    let mut ends = vec![None; lowering.len()];
    for event in &report.log.events {
        if let (Kind::End(end, _), Some(slot)) = (event.kind, ends.get_mut(event.action as usize)) {
            *slot = Some(end);
        }
    }
    let runs = report.tests.as_ref().map(|tests| (runner::units(units), &tests.ran));
    let durations = outcome.map(Outcome::durations).unwrap_or_default();
    (units.roots.iter())
        .map(|&root| {
            let unit = units.units[root.index()].id;
            let actions = (0..lowering.len()).filter(|&index| lowering.unit(index).0 == root.index());
            let mut each: Vec<Option<End>> = actions
                .clone()
                .map(|index| ends[index].or_else(|| outcome.map(|_| End::Reused)))
                .collect();
            let mut micros = durations.get(&unit).copied().unwrap_or_default();
            if let Some((runs, ran)) = &runs
                && let Some(at) = runs.iter().position(|run| run.unit() == root.index())
            {
                let tested = ran.iter().find(|(test, _)| *test == at).map(|(_, tested)| tested);
                micros += tested.map_or(0, |tested| tested.granted);
                each.push(match tested {
                    Some(tested) if tested.failed() => Some(End::Failed),
                    Some(_) => Some(End::Ran),
                    None => None,
                });
            }
            let end = if each.contains(&Some(End::Failed)) {
                Some(End::Failed)
            } else if each.iter().any(|end| matches!(end, None | Some(End::Skipped))) {
                None
            } else if each.contains(&Some(End::Ran)) {
                Some(End::Ran)
            } else {
                Some(End::Reused)
            };
            let keys = (outcome.iter())
                .flat_map(|outcome| actions.clone().filter_map(|index| outcome.actions.get(index)?.as_ref()))
                .map(|done| store::key(&done.invocation, &done.observed))
                .collect();
            Covered {
                unit,
                end,
                keys,
                micros,
            }
        })
        .collect()
}

/// What each action of a plan left in the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// One entry for each action, in plan order: its result, or `None` for an action whose result the build does not
    /// need.
    pub(crate) actions: Vec<Option<Done>>,
    /// One entry for each step of a doc request: the result of the group at its first shared step, the
    /// result of each local crate that the doc directory holds, and `None` for each other step.
    pub(crate) docs: Vec<Option<Done>>,
    /// The Cargo identity of each action whose record holds diagnostics, with each path relative.
    /// Only a warm no-op for a reader of JSON records decodes it.
    pub(crate) named: Box<[u8]>,
}

impl Outcome {
    /// The recorded microseconds of the actions of each unit, by its ID: the weight of the unit in a plan of `sr ci`.
    pub(crate) fn durations(&self) -> FastMap<B3, u64> {
        let mut durations: FastMap<B3, u64> = FastMap::default();
        for done in self.done() {
            *durations.entry(done.unit).or_default() += done.duration;
        }
        durations
    }

    /// What the run `run` of a build script discovered, and its output directory.
    #[cfg(feature = "toolchain")]
    pub(crate) fn script(&self, run: u32) -> Option<project::lint::record::Run> {
        let done = self.actions.get(run as usize)?.as_ref()?;
        Some((done.found.clone()?, done.dir.clone()))
    }

    /// The result of each action that has one, in plan order.
    pub(crate) fn done(&self) -> impl Iterator<Item = &Done> {
        self.actions.iter().flatten()
    }
}

/// The result of one action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Done {
    /// The digest of its invocation, with the digest of each output that it reads.
    pub(crate) invocation: B3,
    /// The digest of the inputs that its run observed.
    pub(crate) observed: B3,
    /// Each credential of the shell that its code asked for and did not get, with the package that asked (SR5086).
    withheld: Vec<(String, String)>,
    /// The ID of its unit, and whether it runs the build script of the unit: what an edit leaves alone.
    pub(crate) unit: B3,
    pub(crate) run: bool,
    /// Its place across contexts, which features and flags leave alone (`Exec::place`).
    pub(crate) place: u64,
    /// Its output directory, relative to the store.
    pub(crate) dir: String,
    /// Each artifact that rustc reported, by its name in `dir`, with its digest.
    pub(crate) artifacts: Vec<(String, B3)>,
    /// Each file of `dir` that a path in `target/` can share, by its name, with its stat at the seal.
    pub(crate) shared: Vec<(String, crate::sys::fs::Stat)>,
    /// Whether its record holds diagnostics.
    pub(crate) diagnostics: bool,
    /// A failed check can replay its diagnostics. It can never supply an artifact or enter a successful outcome.
    rejected: bool,
    /// What it discovered, when it runs a build script.
    pub(crate) found: Option<Arc<Found>>,
    /// The microseconds that its process ran, in the run that created its record, and those before the metadata of its
    /// compile was ready, or 0.
    pub(crate) duration: u64,
    pub(crate) front: u64,
    /// Why its run was not tracked, when it ran in this build and was not.
    pub(crate) impure: Option<String>,
}

/// What a build did in this run, beyond its outcome. The operation lends it to the engine (`Engine::lend`), with the
/// options of the run that change no outcome.
#[derive(Debug, Default)]
pub struct Report {
    /// The offer of a worker, which a build takes when it must start a build script whose result another command can
    /// take. The session then drops the build.
    pub(crate) offer: Option<crate::sys::rt::Sender<()>>,
    /// `--fail-fast`: no action starts after the first failure.
    pub fail_fast: bool,
    /// The most tokens of the build: actions and the threads of their tools at once (the machine key `jobs`).
    pub jobs: usize,
    /// Whether this run computed the outcome. A warm no-op verifies it and runs nothing.
    pub fresh: bool,
    /// The number of actions that ran.
    pub ran: usize,
    /// Failed checks replayed from the store. Their terminal events record the failure.
    pub reused_failures: usize,
    /// Results restored from the team store during this command.
    pub remote: store::team::Measurement,
    /// The first optional team store outage in this command.
    pub remote_error: Option<Diagnostic>,
    /// The units that a producer cannot share, by the reason.
    pub left_out: Option<Diagnostic>,
    /// Each diagnostic of the actions that ran or took an earlier result, with no repeat, in the order that it came. The
    /// store keeps what rustc reported, also for a warning that the lint severity denies.
    pub rendered: Vec<Given>,
    /// Replacement evidence for each compilation in this report.
    #[cfg(feature = "toolchain")]
    pub(crate) checked_edits: project::lint::edits::Checked,
    /// The digest of each diagnostic in `rendered`, with whether it is denied.
    pub(crate) seen: FastSet<B3>,
    /// The lint severity of each compile that denies a warning or leaves its lints to Clippy, by action.
    pub(crate) severity: Vec<(u32, Lints)>,
    /// The number of warnings in `rendered` that the lint severity denies.
    pub denied: usize,
    /// Crates with compiler errors or denied lints for SR5003. A script reports its own failure.
    pub failed: Vec<String>,
    /// For each failed compile of a dependency package, where the package is in the build.
    pub dependencies: Vec<String>,
    /// What each failed compile says outside its error diagnostics, which no diagnostic shows: how it ended, and each
    /// line that rustc wrote outside its JSON messages.
    pub unsaid: Vec<String>,
    /// Each action whose key already had another tree: the action, and the tree digests of the record and of the run.
    pub findings: Vec<(usize, B3, B3)>,
    /// What the second run of each reused action shows, in plan order, and the time of those runs (`--verify-reuse`).
    pub verified: Option<(Vec<Verified>, std::time::Duration)>,
    /// The warnings of the run itself: SR5012 for each action whose input changed while it ran, SR5078 one time in
    /// a command for the code of others that started with no write rule, and SR5086 for each credential of the shell that
    /// a package asked for and did not get.
    pub warnings: Vec<Diagnostic>,
    /// The first of those inputs that another writer than the build moved, not one that only its times name.
    pub changed: Option<PathBuf>,
    /// The coded errors of the actions of a run that keeps what the others gave: the project file of an editor.
    pub failures: Vec<Diagnostic>,
    /// The event log of the run: the crate and the needs of each action, and each change of its state.
    pub log: Log,
    /// The reader of the events of the run, when the operation renders them.
    pub feed: Option<Arc<Feed>>,
    /// Whether the client checks an unsaved document.
    pub(crate) editor_buffer: bool,
    /// When the build started: the origin of the times of its log.
    pub started: Option<Instant>,
    /// The store operation of the command, which the write of the tracer shares.
    pub(crate) operation: Option<Arc<Shared>>,
    /// The budgets of the store of the command. The build checks the floor of the filesystem of the store before it
    /// starts each action. None for a build that no command session lends.
    pub(crate) budget: Option<crate::store::Budgets>,
    /// The room in the store that the evictor of the command frees beside the build. A build that would cross the
    /// floor waits for it. None for a build with no evictor.
    pub(crate) room: Option<Arc<Room>>,
    /// What `sr test` asks of the run units, and what each one gave.
    pub tests: Option<Tests>,
    /// Whether the command reads the file of each test program, also when each case has a pass to reuse.
    pub(crate) programs: bool,
    /// The directory of the event logs of the workspace, when the command writes the log of the build.
    pub logs: Option<PathBuf>,
    /// The mark of the build in `logs`, which the scheduler takes when it runs, and the command ends at its log.
    pub mark: Option<std::io::Result<Mark>>,
    /// Each question that an action that ran asked Cargo, and that subrosa answered, in the order of the runs.
    pub(crate) asked: Vec<Asked>,
}

/// Room in the store for the writes of the builds of a command. Its evictor frees space
/// beside them (`ops::store::evict`), and a build that would cross the floor of the filesystem asks for room, then waits
/// for the next pass of the evictor.
#[derive(Debug, Default)]
pub(crate) struct Room {
    /// Whether a build waits for room.
    asked: std::sync::atomic::AtomicBool,
    /// The count of the passes that a build asked for and that ended, and what the last one did: `None` when it failed.
    passes: Mutex<(u64, Option<store::Evicted>)>,
}

impl Room {
    /// The longest wait of a build for a pass of the evictor.
    const WAIT: std::time::Duration = std::time::Duration::from_secs(600);

    /// Asks the evictor for room. Gives the count of the passes that ended before the ask.
    pub(crate) fn ask(&self) -> u64 {
        self.asked.store(true, std::sync::atomic::Ordering::Relaxed);
        self.passes.lock().0
    }

    /// Whether a build asked for room since the last pass.
    pub(crate) fn asked(&self) -> bool {
        self.asked.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Ends a pass that a build asked for, which did `evicted`.
    pub(crate) fn ended(&self, evicted: Option<store::Evicted>) {
        let mut passes = self.passes.lock();
        self.asked.store(false, std::sync::atomic::Ordering::Relaxed);
        *passes = (passes.0 + 1, evicted);
    }

    /// What the first pass that ends after the first `after` passes did, or `None` when none ends within
    /// [`Room::WAIT`].
    pub(crate) async fn after(&self, after: u64) -> Option<store::Evicted> {
        let deadline = Instant::now() + Self::WAIT;
        while Instant::now() < deadline {
            let (count, evicted) = *self.passes.lock();
            if count > after {
                return evicted;
            }
            rt::sleep(std::time::Duration::from_millis(50)).await;
        }
        None
    }
}

/// A question that the build-time code of an action asked Cargo, and that subrosa answered.
#[derive(Debug)]
pub(crate) struct Asked {
    pub(crate) package: String,
    pub(crate) version: String,
    /// Whether the action runs a build script. Else it compiles.
    pub(crate) run: bool,
    /// The canonical form of a query that subrosa answered, or the path of a Cargo file that it served, relative to the
    /// root.
    pub(crate) question: String,
    /// Whether subrosa served a file.
    pub(crate) served: bool,
}

/// The store operation of a command that builds. The session holds its lock before it reads the store.
/// Child processes share the temporary directories. The session flushes the operation after it saves its state.
#[derive(Debug)]
pub(crate) struct Shared {
    store: Store,
    id: String,
    /// The operation and whether its child processes can use the temporary and report directories.
    begun: Mutex<Option<(Arc<store::Operation>, bool)>>,
    /// Each file that the operation wrote, for the flush.
    written: Mutex<Vec<PathBuf>>,
}

impl Shared {
    /// The operation of a command on `store`, which no use has begun.
    pub(crate) fn new(store: Store) -> Self {
        Self {
            store,
            id: crate::sys::fs::operation_id(),
            begun: Mutex::default(),
            written: Mutex::default(),
        }
    }

    /// Holds the store lock. Prepares the private directories when a caller needs to run a child process.
    fn open(&self, runs: bool) -> std::io::Result<Arc<store::Operation>> {
        let mut begun = self.begun.lock();
        let (operation, ready) = match &mut *begun {
            Some(entry) => entry,
            None => begun.insert((Arc::new(self.store.begin(&self.id)?), false)),
        };
        if runs && !*ready {
            operation.prepare_runs()?;
            *ready = true;
        }
        Ok(Arc::clone(operation))
    }

    /// The operation with its directories for child processes. It blocks.
    pub(crate) fn operation(&self) -> std::io::Result<Arc<store::Operation>> {
        self.open(true)
    }

    /// The private directory of the operation, which the first call begins in the store. It blocks.
    pub(crate) fn dir(&self) -> std::io::Result<PathBuf> {
        self.open(false).map(|operation| operation.dir().to_path_buf())
    }

    /// Begins the operation now, so that each sweep lists it before the command reads the store.
    /// It blocks.
    pub(crate) fn begin(&self) -> std::io::Result<()> {
        self.open(false).map(drop)
    }

    /// Keeps `written`, files that the operation wrote, for the flush at its end.
    pub(crate) fn keep(&self, mut written: Vec<PathBuf>) {
        (self.written.lock()).append(&mut written);
    }

    /// Ends a started operation when no use holds it. Flushes `written` and the files of the tracer to make them durable.
    /// Returns whether a sweep can run in the background. On Windows a query releases its store before returning.
    /// It blocks. SR5002 when the store fails.
    pub(crate) fn end(&self, mut written: Vec<PathBuf>) -> Result<bool, Diagnostic> {
        let begun = self.begun.lock().take();
        let Some((operation, runs)) = begun else {
            return Ok(!cfg!(windows));
        };
        let Some(operation) = Arc::into_inner(operation) else {
            return Err(store_error(&std::io::Error::other(
                "a client still holds the store operation",
            )));
        };
        let background = !cfg!(windows) || runs;
        written.append(&mut self.written.lock());
        operation
            .end(&self.store, written, background)
            .map_err(|error| store_error(&error))?;
        Ok(background)
    }
}

/// The job limit that a build script gets as `NUM_JOBS`. A build with no scripts only uses it for scheduling.
#[derive(Debug)]
pub(crate) struct Jobs;

fn jobs(cx: &mut Cx<'_>) -> usize {
    (cx.lent::<Report>().map(|report| report.jobs)).unwrap_or_else(|| cx.runtime().tokens().count())
}

impl Query for Jobs {
    const NAME: &'static str = "Jobs";
    const INPUT: bool = true;
    type Key = ();
    type Value = usize;

    async fn compute(cx: &mut Cx<'_>, (): &()) -> Result<usize, Failure> {
        Ok(jobs(cx))
    }
}

/// What the last build of a request read when it failed ([`Cx::leave`]), so a sweep keeps each output that it used or
/// made. A build that passes clears it.
#[derive(Debug)]
pub(crate) struct Attempt;

impl Query for Attempt {
    const NAME: &'static str = "Attempt";
    const INPUT: bool = true;
    type Key = <Built as Query>::Key;
    type Value = ();

    async fn compute(_: &mut Cx<'_>, _: &Self::Key) -> Result<(), Failure> {
        Ok(())
    }
}

impl Query for Built {
    const NAME: &'static str = "Built";
    type Key = (Root, Request, (Mode, PathBuf));
    type Value = Outcome;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<Outcome, Failure> {
        let (root, request, (mode, store)) = key;
        report(cx, |report| report.fresh = true);
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let mut exec = executor(cx, (root, request, store), (&units, &lowering)).await?;
        let previous = cx.previous::<Self>().await;
        for done in previous.iter().flat_map(|outcome| outcome.done()) {
            let digests = (done.invocation, done.observed);
            exec.before.insert((done.unit, done.run), digests);
            exec.places.insert(done.place, digests);
            if let Some(reason) = &done.impure {
                exec.impure.insert((done.unit, done.run), reason.clone());
            }
        }
        exec.predict_tests(cx.runtime()).await;
        let offer = cx.lent::<Report>().and_then(|report| report.offer.take());
        if let Some(offer) = offer
            && !exec.saved_scripts(cx).await
        {
            offer.send(());
            std::future::pending::<()>().await;
        }
        let weights = weights(cx.runtime(), &exec, previous.as_deref()).await;
        let weights = (&weights.0[..], &weights.1[..], &weights.2[..]);
        // A doc request builds only the actions that its steps need.
        let wanted = match lowering.steps.is_empty() {
            true => None,
            false => Some(doc::wanted(cx, &mut exec, previous.as_deref()).await?),
        };
        if wanted.is_none() {
            exec.probe = program_probe(cx, &exec, key, previous.as_deref()).await?;
        }
        let errors = execute(cx, &mut exec, weights, (previous.is_some(), wanted.as_deref())).await?;
        if let Some(team) = &exec.team {
            report(cx, |report| {
                report.remote += std::mem::take(&mut *team.remote.passes.lock())
            });
        }
        // A doc request ends with its doc state, and needs no action that its steps do not need.
        let docs = match lowering.steps.is_empty() {
            true => (!exec.done.iter().any(Option::is_none)).then(Vec::new),
            false => exec.docs.take().and_then(doc::Docs::ended),
        };
        let Some(docs) = docs.filter(|_| errors.is_empty()) else {
            // With no memory for it, only a sweep of CI can cost the work of this build.
            drop(cx.leave::<Attempt>(key).await);
            return Err(errors);
        };
        cx.get::<Attempt>(key).await?;
        receipts(cx, &exec, previous.as_deref()).await;
        let named: Vec<(u32, Arc<Named>)> = (exec.done.iter().chain(&docs).enumerate())
            .filter(|(_, done)| done.as_ref().is_some_and(|done| done.diagnostics))
            .map(|(index, _)| (u32::try_from(index).unwrap_or(u32::MAX), exec.named(index)))
            .collect();
        Ok(Outcome {
            docs,
            actions: exec.done,
            named: feed::section(&named),
        })
    }
}

/// The request of each build of a selection that shares a root with a newer build of its request: no later read uses
/// such a build. A request goes only when each of its builds goes.
pub(crate) async fn superseded(engine: &mut Engine, runtime: &rt::Context) -> Vec<(Root, Request)> {
    // The roots that the newer builds of each whole request hold, the last verified first. `None` holds each root.
    let mut held: Vec<(<Built as Query>::Key, Option<FastSet<B3>>)> = Vec::new();
    let (mut gone, mut kept) = (Vec::new(), Vec::new());
    for (root, request, built) in engine.keys::<Built>() {
        let group = (root.clone(), request.whole(), built);
        let at = match held.iter().position(|(key, _)| *key == group) {
            Some(at) => at,
            None => {
                held.push((group, Some(FastSet::default())));
                held.len() - 1
            }
        };
        if request.selected.is_none() {
            held[at].1 = None;
            continue;
        }
        let selection = (root, request);
        // The state holds the IDs of each selection that it holds a build of. A selection whose IDs do not read now
        // stays, and a later save decides.
        let Some(selected) = engine.saved::<KeptIds>(runtime, &selection).await else {
            continue;
        };
        let shares = match &mut held[at].1 {
            None => true,
            Some(roots) => {
                let shares = selected.iter().any(|id| roots.contains(id));
                roots.extend(selected.iter().copied());
                shares
            }
        };
        match shares {
            true => gone.push(selection),
            false => kept.push(selection),
        }
    }
    gone.retain(|request| !kept.contains(request));
    gone
}

/// An incremental library can test the complete keys of its last programs. Require every consumer to be a
/// final link. No reader of provisional metadata can use this path. Check the saved programs before taking
/// the slot. A missing program needs a compiler even when the library archive stays equal.
async fn program_probe(
    cx: &mut Cx<'_>,
    exec: &Exec<'_>,
    key: &<Built as Query>::Key,
    previous: Option<&Outcome>,
) -> Result<Option<(usize, B3)>, Failure> {
    let count = exec.lowering.len();
    if count < 2
        || exec.nodes() != count
        || key.2.0 != Mode::Build
        || exec.team.is_some()
        || exec.candidate.is_some()
        || !exec.again.is_empty()
        || exec.lowering.tests
    {
        return Ok(None);
    }
    let program = |index| {
        let (unit, run) = exec.lowering.unit(index);
        !run && exec.units.units[unit].kind == project::CrateKind::Bin && exec.lowering.final_link(exec.units, index)
    };
    let Some(lib) = (0..count)
        .filter(|&index| program(index))
        .flat_map(|index| exec.dependencies.get(index))
        .filter(|need| need.artifact == crate::plan::Artifact::Library)
        .map(|need| need.action as usize)
        .find(|&index| {
            let (unit, run) = exec.lowering.unit(index);
            let producer = &exec.units.units[unit];
            !run && !producer.harness
                && producer.kind == project::CrateKind::Lib
                && !exec.lowering.checks(unit)
                && producer.crate_types.0.len() <= 1
                && exec.lowering.slot_unit(exec.units, &exec.names.read(), index).is_some()
        })
    else {
        return Ok(None);
    };
    // A run and a build can select the same program with different request keys. Use only the
    // latest matching plan as a hint. The scheduler must still verify every action.
    let other;
    let previous = match previous {
        Some(previous) => previous,
        None => {
            let Some(prior) = cx.keys::<Built>().into_iter().find(|(root, request, built)| {
                *root == key.0 && *built == key.2 && request.profile == key.1.profile && request.target == key.1.target
            }) else {
                return Ok(None);
            };
            other = cx.saved::<Built>(&prior).await;
            let Some(outcome) = other.as_deref() else {
                return Ok(None);
            };
            outcome
        }
    };
    if previous.actions.len() != count {
        return Ok(None);
    }
    for (index, last) in previous.actions.iter().enumerate() {
        if index != lib && !exec.reads(index, lib) {
            continue;
        }
        if index != lib
            && (!program(index)
                || exec
                    .dependencies
                    .get(index)
                    .iter()
                    .any(|need| need.action as usize == lib && need.artifact != crate::plan::Artifact::Library))
        {
            return Ok(None);
        }
        let Some(last) = last else { return Ok(None) };
        if (last.unit, last.run) != exec.identity(index)
            || last.diagnostics
            || last.impure.is_some()
            || last.dir.is_empty()
            || last.rejected
        {
            return Ok(None);
        }
        let key = (last.invocation, last.observed);
        let (store, workspace) = (exec.store.clone(), exec.workspace.clone());
        let Some(saved) = cx
            .runtime()
            .blocking(0, move || recorded(&store, key, &workspace))
            .await
        else {
            return Ok(None);
        };
        // Only an accepted lookup can keep these paths alive in a sweep.
        let dir = exec.store.path(&saved.dir);
        if saved.publication_key(&last.invocation, &exec.workspace).is_none()
            || cx.prepare::<DirEntries>(&dir).await?.is_none()
        {
            return Ok(None);
        }
        for run in &saved.runs {
            if cx.prepare::<DirEntries>(&exec.store.path(run)).await?.is_none() {
                return Ok(None);
            }
        }
        for (name, sealed) in &saved.shared {
            if *cx.prepare::<Rewritten>(&(dir.join(name), *sealed)).await? {
                return Ok(None);
            }
        }
        if index != lib && exec.now(cx, index, &saved.observed.path_set()).await?.digest() != last.observed {
            return Ok(None);
        }
    }
    Ok(previous.actions[lib].as_ref().map(|last| (lib, last.invocation)))
}

/// Runs each action of `exec` that `wanted` holds, each action when `None`, as `schedule::run` does. Then it ends the
/// store operation, and makes the outcome of each run whose input changed, or that is not tracked, read `Drift`. Gives
/// the coded errors of the run.
///
/// # Errors
///
/// The failure of a `Drift` input.
async fn execute(
    cx: &mut Cx<'_>,
    exec: &mut Exec<'_>,
    weights: Weights<'_>,
    (recorded, wanted): (bool, Option<&[bool]>),
) -> Result<Vec<Diagnostic>, Failure> {
    let from = runner::ran(cx);
    let mut errors = schedule::run(exec, cx, weights, (recorded, wanted)).await;
    if let Some((producer, _)) = exec.probe.take() {
        if exec.refresh && errors.is_empty() {
            // No program process started. Drop provisional diagnostics before starting the verified producer.
            exec.refresh = false;
            for index in 0..exec.lowering.len() {
                if index == producer || exec.reads(index, producer) {
                    exec.deferred.borrow_mut().remove(&index);
                    exec.done[index] = None;
                } else {
                    exec.flush_diagnostics(cx, index);
                }
            }
            exec.closures.borrow_mut().fill([None; 2]);
            exec.sizes.borrow_mut().fill([None; 2]);
            errors = schedule::run(exec, cx, weights, (recorded, wanted)).await;
        } else {
            // An accepted hit or a failed producer is final. Report each diagnostic exactly once.
            for index in 0..exec.lowering.len() {
                exec.flush_diagnostics(cx, index);
            }
        }
    }
    // A case needs a program that a sweep removed. The build links it, then starts its run unit again.
    let whole = exec.done.iter().all(Option::is_some);
    let needed = exec.spared.iter().filter(|(_, digest)| digest.is_none());
    let needed: Vec<usize> = needed.map(|(&unit, _)| unit).collect();
    for &unit in &needed {
        exec.done[unit] = None;
    }
    let stopped = cx.lent::<Report>().is_some_and(|report| {
        let mut ran = report.tests.iter().flat_map(|tests| &tests.ran);
        report.fail_fast && ran.any(|(_, tested)| tested.failed())
    });
    if !needed.is_empty() && whole && errors.is_empty() && !stopped {
        errors = schedule::run(exec, cx, weights, (recorded, wanted)).await;
    }
    errors.extend(runner::refused(cx, from));
    // The doc state follows the last local step, in the same operation.
    if exec.docs.is_some()
        && let Err(failed) = doc::finish(cx, exec, errors.is_empty()).await
    {
        errors.extend(failed);
    }
    runner::note_sets(cx, exec, from).await;
    // The tracer is an input of the outcome, so the state holds it against a sweep.
    if let trace::Tracing::Ready(Some(tracer)) = &exec.tracer {
        cx.get::<PathKind>(&tracer.library().to_path_buf()).await?;
    }
    errors.extend(exec.end(cx.runtime()).await);
    // The outcome of a run whose input changed holds only in this run, so the next build keys each action again. A
    // source that another writer than the build moved fails it. Times that cannot show that an input stayed
    // fail nothing: a file system with whole seconds gives them to a file written in the 2 s before the run.
    for (index, path, moved) in std::mem::take(&mut exec.drift) {
        cx.get::<Drift>(&path).await?;
        let warning = exec.drift(index, &path);
        let other = moved && cx.foreign(&path);
        report(cx, |report| {
            report.warnings.push(warning);
            if other {
                report.changed.get_or_insert(path);
            }
        });
    }
    // A command tells one time that the code of others ran with no write rule, also when it builds again.
    static TOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if exec.unruled.get() && !TOLD.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let warning = Diagnostic::warning("SR5078", "this host keeps no write rule for the code of a dependency")
            .note("a build script of a dependency and a proc macro can write each path that you can")
            .help("use a Linux kernel with Landlock of ABI 2 or later (5.19), and a sandbox that permits it");
        report(cx, |report| report.warnings.push(warning));
    }
    let steps = exec.docs.iter().flat_map(doc::Docs::results);
    let done = (exec.done.iter().chain(steps).flatten()).flat_map(|done| &done.withheld);
    let withheld = exec.withheld.take();
    let warnings = shell::warnings(withheld.iter().chain(done), cx.environment(), &exec.project);
    report(cx, |report| report.warnings.extend(warnings));
    // An ordinary build can open the same directory later. It must validate its own source view.
    if exec.candidate.is_some() {
        cx.get::<Drift>(&exec.root).await?;
    }
    // So does the outcome of a run that is not tracked, by the output directory of the run.
    for done in exec.done.iter().flatten().filter(|done| done.impure.is_some()) {
        cx.get::<Drift>(&exec.store.path(&done.dir)).await?;
    }
    Ok(errors)
}

/// Writes each plan path-package receipt (overview §9.4) from the observed digests of the outcome, with no walk of a
/// directory. A receipt that cannot be written leaves none. A package whose actions observed the same inputs as in
/// `previous` keeps its receipt.
async fn receipts(cx: &mut Cx<'_>, exec: &Exec<'_>, previous: Option<&Outcome>) {
    let identity = |done: &Option<Done>| done.as_ref().map(|done| (done.unit, done.run));
    let before = previous.filter(|previous| {
        previous.actions.len() == exec.done.len()
            && (previous.actions.iter().zip(&exec.done)).all(|(was, now)| identity(was) == identity(now))
    });
    let mut packages: FastMap<crate::model::Sym, Vec<(B3, bool, B3)>> = FastMap::default();
    let mut changed = FastSet::default();
    for (index, done) in exec.done.iter().enumerate() {
        let unit = &exec.units.units[exec.lowering.unit(index).0];
        if let Some(done) = done
            && unit.place == Place::Path
        {
            let actions = packages.entry(unit.dir).or_default();
            actions.push((done.unit, done.run, done.observed));
            let was = before.and_then(|before| before.actions[index].as_ref());
            if was.is_none_or(|was| was.observed != done.observed) {
                changed.insert(unit.dir);
            }
        }
    }
    packages.retain(|dir, _| changed.contains(dir));
    if packages.is_empty() {
        return;
    }
    let receipts: Vec<_> = {
        let names = exec.names.read();
        (packages.into_iter())
            .map(|(dir, mut actions)| {
                actions.sort_unstable();
                (names.text(dir).to_owned(), actions)
            })
            .collect()
    };
    let (store, workspace) = (exec.store.clone(), exec.workspace.clone());
    let write = move || {
        for (dir, actions) in &receipts {
            drop(store.path_receipt(&workspace, dir, actions));
        }
    };
    cx.runtime().blocking(0, write).await;
}

/// The `rustc` and the sysroot of `toolchain`, the compiler at `at` of the actions `lowering` of the project at `root`:
/// the view of an installed toolchain holds the standard library of each target. That of the request also holds each
/// standard library and component that the root `[toolchain]` declares.
async fn view(
    cx: &mut Cx<'_>,
    (root, request): (&Root, &Request),
    (units, lowering): (&Units, &Lowering),
    (at, toolchain): (usize, &crate::toolchain::Toolchain),
) -> Result<(PathBuf, PathBuf), Failure> {
    let compiler = &lowering.compilers[at];
    let outline = cx.get::<project::Load>(root).await?;
    let settings = outline.settings.toolchain.as_ref().filter(|_| at == 0);
    let mut mingw = None;
    let requested = match request.target.as_deref() {
        Some(name) => Some((name, cx.intern(crate::toolchain::portable::split(name)?.0)?)),
        None => None,
    };
    // An embedded program for another target links nothing for the target of the request.
    let link = if let Some((name, triple)) = requested
        && let Some((_, u)) = units.units.iter().enumerate().find(|(i, u)| {
            (u.role, u.triple) == (crate::plan::Role::Target, triple)
                && u.compiler == compiler.name
                && !lowering.checks(*i)
                && (u.harness
                    || u.crate_types
                        .of(u.kind)
                        .any(|kind| !matches!(kind, "lib" | "rlib" | "staticlib")))
        }) {
        let code = &units.codegen[u.codegen.index()];
        if code.linker.is_none() && !project::selects_linker(code.flags(&cx.names().read())) {
            crate::toolchain::portable::prerequisite(name, &toolchain.host)?;
        }
        if crate::toolchain::portable::mingw(name)
            && code
                .flags(&cx.names().read())
                .any(|flag| flag == crate::toolchain::portable::SELF_CONTAINED)
        {
            mingw = Some(name);
        }
        Some(name)
    } else {
        None
    };
    let tools = crate::toolchain::declared(cx, (&compiler.selection, toolchain), settings, mingw).await?;
    let targets = compiler.facts.iter().map(|(_, facts)| facts);
    let (rustc, sysroot) = crate::toolchain::paths(cx, toolchain, targets, &tools).await?;
    if let Some(name) = link {
        crate::toolchain::portable::prepare(cx, toolchain, &rustc, name).await?;
    }
    Ok((rustc, sysroot))
}

/// The executor of the plan `units` and its actions `lowering`, for `request` in the project at `root`, with its results
/// in the store at `store`. It holds no result yet. SR5050 for a root whose path is not UTF-8 ([`utf8`]).
async fn executor<'p>(
    cx: &mut Cx<'_>,
    (root, request, store): (&Root, &Request, &Path),
    (units, lowering): (&'p Units, &'p Lowering),
) -> Result<Exec<'p>, Failure> {
    utf8(&project::real(cx, root).await?)?;
    if lowering.clippy.as_ref().is_some_and(|clippy| !clippy.config) {
        let dir = Path::new(store).join(crate::store::EMPTY);
        let empty = move || -> std::io::Result<()> {
            std::fs::create_dir_all(&dir)?;
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(dir.join("clippy.toml"))
            {
                Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error),
                _ => Ok(()),
            }
        };
        (cx.runtime().blocking(0, empty).await).map_err(|error| vec![store_error(&error)])?;
    }
    // A coverage run needs an instrumented unit, and that unit links the profile runtime of the standard library of its
    // target. A campaign needs the coverage of libFuzzer, which a profile based on `fuzz` gives.
    let instrumented = units.codegen.iter().any(|codegen| codegen.coverage);
    let tests = cx.lent::<Report>().and_then(|report| report.tests.as_ref());
    let (asked, fuzzed) = tests.map_or((false, false), |tests| {
        (!tests.coverage.is_empty(), tests.fuzz.is_some())
    });
    let outline = cx.get::<project::Load>(root).await?;
    // A lock domain or a `[target]` entry can name the profile of its crates in place of the command.
    let mut contexts = (units.roots.iter()).map(|root| units.units[root.index()].compiler);
    let named = |context: usize| outline.named(context).1;
    let fuzzes = |context: usize| {
        let profile = named(context).unwrap_or(&request.profile);
        let chain = crate::plan::profile::chain(&outline.settings.profiles, profile);
        chain.is_some_and(|(base, ..)| base == "fuzz")
    };
    let refused = match (asked && !instrumented, fuzzed) {
        (true, _) => Some((contexts.next(), "coverage", "sr test --coverage <format>", "coverage")),
        (_, true) => {
            (contexts.find(|&context| !fuzzes(context))).map(|context| (Some(context), "fuzzing", "sr fuzz", "fuzz"))
        }
        _ => None,
    };
    if let Some((context, what, command, builtin)) = refused {
        let own = context.and_then(|context| Some((outline.table(context), named(context)?)));
        let profile = own.as_ref().map_or(&request.profile, |(_, profile)| profile);
        let message = format!("the profile `{profile}` instruments no unit for {what}");
        let help = match own {
            Some((table, _)) => format!("`{table}` names this profile, in place of that of the command"),
            None => format!("run `{command}` with no `--profile`, or name a profile that inherits `{builtin}`"),
        };
        return Err(vec![Diagnostic::error("SR4026", message).help(help)]);
    }
    let (mut compilers, mut toolchains) = (Vec::new(), Vec::new());
    for (at, lowered) in lowering.compilers.iter().enumerate() {
        let toolchain = cx.get::<crate::toolchain::Find>(&lowered.selection).await?;
        let paths = view(cx, (root, request), (units, lowering), (at, &toolchain)).await?;
        let mut compiler = Compiler::of(&toolchain, paths);
        if lowered.collector.is_some() {
            compiler.collector = toolchain.collector(cx).await?.map(|(_, library)| library);
        }
        compilers.push(compiler);
        toolchains.push(toolchain);
    }
    // The coverage of a request is that of one compiler, and so are its pages.
    let covered = |unit: &&crate::plan::Unit| units.codegen[unit.codegen.index()].coverage;
    if let Some(unit) = units.units.iter().find(covered) {
        coverage::runtime(cx, (units, &compilers[lowering.compiler_at(unit)].sysroot)).await?;
    }
    let documented = (lowering.steps.first()).map_or(0, |step| lowering.compiler_at(&units.units[step.unit.index()]));
    let toolchain = &toolchains[documented];
    let team = team::policy(cx, &toolchains, &compilers, (root, request), (units, lowering)).await?;
    let mut exec = scope(cx, (root, request, store), (units, lowering), compilers).await?;
    exec.team = team;
    if let Some(warning) = exec.left_out() {
        report(cx, |report| report.left_out = Some(warning));
    }
    // rust-lang/rust#159415 added the metadata flags on 2026-07-17, during the 1.99 release cycle.
    exec.doc_parts = toolchain.nightly()
        && toolchain
            .identity
            .field("commit-date")
            .is_some_and(|date| date > "2026-07-17");
    exec.native_doc_index = !toolchain.nightly() && (toolchain.release.major, toolchain.release.minor) == (1, 100);
    // A native test can write even while it lists cases. UI cases only compare compiler diagnostics. A host that keeps
    // the saved workspace read-only to each process of a test runs the test under that rule (`runner::Draft`). The
    // rule keeps a path, so it keeps no saved file that has another name.
    if let Some(view) = &exec.candidate
        && exec.tests.iter().any(|test| test.harness(units) != runner::Harness::Ui)
    {
        let refused = match crate::sys::process::protects_saved_files() {
            true => view.other_name(),
            false => Some(
                Diagnostic::error("SR5038", "the draft test runner cannot protect the saved workspace")
                    .help("apply the edits in a separate worktree and run `sr test` there"),
            ),
        };
        if let Some(refused) = refused {
            return Err(vec![refused]);
        }
    }
    let doctests = (toolchains.iter())
        .all(|toolchain| (toolchain.capabilities.each()).any(|(name, has)| has && name == "test-runtool"));
    exec.runners = runner::runners(lowering, &outline.settings.targets, doctests);
    exec.corpora = runner::corpora(cx, root, (units, &exec.tests)).await?;
    // One input runs in one fuzz crate. A name that the crates of two root packages hold is
    // SR0004, before any build.
    let input = cx
        .lent::<Report>()
        .and_then(|report| report.tests.as_ref()?.fuzz.as_ref());
    if let Some(Fuzz::Input(_)) = input {
        let names = exec.names.read();
        let mut held: Vec<(&str, &str)> = (exec.tests.iter())
            .map(|test| &units.units[test.unit()])
            .map(|unit| (names.text(unit.krate), names.text(unit.package)))
            .collect();
        held.sort_unstable();
        if let [(krate, first), (_, second), ..] = held.as_slice() {
            let message =
                format!("`--input` runs one fuzz crate, and `{krate}` names one in `{first}` and one in `{second}`");
            let help = format!("name the package with `-p`, as in `sr fuzz {krate} -p {first} --input <file>`");
            return Err(vec![Diagnostic::error("SR0004", message).help(help)]);
        }
    }
    Ok(exec)
}

/// The state of the execution of `lowering`, with what the host gives its actions.
async fn scope<'p>(
    cx: &mut Cx<'_>,
    (root, request, store): (&Root, &Request, &Path),
    (units, lowering): (&'p Units, &'p Lowering),
    compilers: Vec<Compiler>,
) -> Result<Exec<'p>, Failure> {
    let real = project::real(cx, root).await?;
    // The output directory holds the outputs of builds and the scratch files of their runs, which are no sources.
    cx.outputs([root.out_of(&real), root.out()]);
    let paths: Vec<PathBuf> = {
        let names = cx.names().read();
        let paths = units.units.iter().filter(|unit| unit.place == Place::Path);
        paths.map(|unit| real.join(names.text(unit.dir))).collect()
    };
    cx.sources((compilers.iter().map(|compiler| compiler.sysroot.clone())).chain(paths));
    // Each action gets the exact value of each variable of the host, as under Cargo.
    let mut host = Vec::new();
    for name in HOST {
        let value = cx.get::<EnvOs>(&(*name).to_owned()).await?;
        if let Some(value) = &*value {
            host.push((OsString::from(name), value.clone()));
        }
    }
    // A nested `cargo +nightly` finds its toolchain in these homes, which an image can keep elsewhere. rustup gives
    // Cargo both, also at their defaults. So a build from a shell and one below Cargo agree.
    for (name, dir) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
        let home = (*cx.get::<Home>(&(name.to_owned(), dir.to_owned())).await?).clone();
        host.extend(home.map(|home| (OsString::from(name), home.into_os_string())));
    }
    let outline = cx.get::<project::Load>(root).await?;
    #[cfg(windows)]
    for (name, default) in MSBUILD_ENV {
        if !outline
            .settings
            .env
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case(name))
        {
            host.push((OsString::from(name), OsString::from(default)));
        }
    }
    let (mut entries, mut revisions) = (Vec::new(), Vec::new());
    for (name, value) in &outline.settings.env {
        match value {
            project::EnvValue::Text(text) => entries.push((OsString::from(name), OsString::from(text))),
            project::EnvValue::Path(path) => entries.push((OsString::from(name), real.join(path).into_os_string())),
            project::EnvValue::Revision => {
                let head = cx.get::<crate::vcs::Head>(&real).await?;
                revisions.push((name.clone(), head.as_deref().map(OsString::from)));
            }
        }
    }
    let profile = cx.names().read().text(units.profile).to_owned();
    let mut xcode = crate::toolchain::xcode(cx).await?;
    // The `cc` crate takes a tool from the first of these variables that is set.
    let mut named = [false; 3];
    if xcode.is_some() || request.target.as_deref() == Some("aarch64-linux-android") {
        let triples: Vec<String> = (lowering.targets())
            .map(|(triple, _)| cx.names().read().text(*triple).to_owned())
            .collect();
        for (named, tool) in named.iter_mut().zip(["CC", "CXX", "AR"]) {
            let mut names = vec![tool.to_owned(), format!("HOST_{tool}"), format!("TARGET_{tool}")];
            for triple in &triples {
                names.extend([
                    format!("{tool}_{triple}"),
                    format!("{tool}_{}", triple.replace('-', "_")),
                ]);
            }
            for name in names {
                if entries.iter().any(|(key, _)| key == name.as_str()) {
                    *named = true;
                    continue;
                }
                let value = cx.get::<EnvOs>(&name).await?;
                if let Some(value) = &*value {
                    *named = true;
                    host.push((name.into(), value.clone()));
                }
            }
        }
    }
    if let Some(tools) = &mut xcode {
        for name in ["SDKROOT", "CPATH", "LIBRARY_PATH"] {
            let value = match entries.iter().find(|(key, _)| key == name) {
                Some((_, value)) => Some(value.clone()),
                None => {
                    let value = (*cx.get::<EnvOs>(&name.to_owned()).await?).clone();
                    if let Some(value) = &value {
                        host.push((name.into(), value.clone()));
                    }
                    value
                }
            };
            if name == "SDKROOT"
                && let Some(value) = value
            {
                tools.sdk = value.into();
            }
        }
    }
    let store = Store::new(store.to_path_buf());
    let lent = cx.lent::<Report>().and_then(|report| report.operation.clone());
    let mut dylibs: Vec<_> = units
        .units
        .iter()
        .enumerate()
        .filter(|(_, u)| u.kind == project::CrateKind::Lib && !u.harness && u.crate_types.has(u.kind, "dylib"))
        .filter_map(|(at, _)| crate::model::Id::from_index(at))
        .collect();
    dylibs.sort_unstable_by_key(|id| units.units[id.index()].id);
    let mut exec = Exec {
        units,
        tool: request
            .tool
            .as_ref()
            .and_then(|_| units.roots.first().map(|unit| unit.index())),
        dylibs,
        team: None,
        lowering,
        dependencies: crate::plan::Dependencies::new(lowering, units),
        names: Arc::clone(cx.names()),
        store: store.clone(),
        result_index: Arc::default(),
        target: target_dir(&root.out_of(&real), request.target.as_deref(), &profile),
        root: real,
        project: root.clone(),
        candidate: cx.candidate().cloned(),
        sr: std::env::current_exe().unwrap_or_default(),
        workspace_view: None,
        facts: false,
        served: None,
        compilers,
        doc_parts: false,
        native_doc_index: false,
        foreign: None,
        xcode,
        reading_linker: Default::default(),
        named,
        jobs: if lowering.runs.is_empty() {
            jobs(cx)
        } else {
            *cx.get::<Jobs>(&()).await?
        },
        host,
        entries,
        revisions,
        runners: Vec::new(),
        done: (0..lowering.len()).map(|_| None).collect(),
        sparing: request.tests && cx.lent::<Report>().is_some_and(|report| !report.programs),
        spared: FastMap::default(),
        tests: Vec::new(),
        scheduled: Vec::new(),
        bundled: Vec::new(),
        corpora: FastMap::default(),
        built: false,
        released: (0..lowering.len()).map(|_| None).collect(),
        test_metadata: FastMap::default(),
        speculative: vec![0; lowering.len()],
        deferred: std::cell::RefCell::default(),
        closures: std::cell::RefCell::new(vec![[None; 2]; lowering.len()]),
        sizes: std::cell::RefCell::new(vec![[None; 2]; lowering.len()]),
        probe: None,
        refresh: false,
        before: FastMap::default(),
        places: FastMap::default(),
        ends: lent.is_none(),
        shared: lent.unwrap_or_else(|| Arc::new(Shared::new(store))),
        workspace: store::workspace(&root.dir).into(),
        test_workspace: std::cell::OnceCell::new(),
        test_cpu: std::cell::OnceCell::new(),
        operation: None,
        written: Vec::new(),
        notes: Arc::default(),
        group_places: Arc::new(runner::places(cx)),
        room: Arc::new(runner::room(cx)),
        drift: Vec::new(),
        checkout: std::cell::OnceCell::new(),
        writable: std::cell::OnceCell::new(),
        unruled: std::cell::Cell::new(false),
        wanted: Default::default(),
        homes: Default::default(),
        spent: FastMap::default(),
        withheld: Default::default(),
        complete: Default::default(),
        tracer: trace::Tracing::Unneeded,
        impure: FastMap::default(),
        again: FastMap::default(),
        scripts: Default::default(),
        own: Default::default(),
        identities: std::cell::RefCell::default(),
        bases: FastMap::default(),
        rejected: FastSet::default(),
        cases: FastMap::default(),
        docs: None,
    };
    if let Some(tests) = cx.lent::<Report>().and_then(|report| report.tests.as_ref()) {
        exec.tests = runner::units(units);
        exec.scheduled = runner::scheduled(&exec, tests)?;
        // The key of a test names its paths from the top of the checkout.
        exec.checkout(cx).await;
    }
    Ok(exec)
}

/// Apply project denials after a rustc or rustdoc run. Clippy enforces its own levels during the check.
#[derive(Debug)]
pub(crate) struct Severity;

impl Query for Severity {
    const NAME: &'static str = "Severity";
    type Key = (Root, Request, Mode);
    type Value = Vec<(u32, Lints)>;

    async fn compute(cx: &mut Cx<'_>, (root, request, mode): &Self::Key) -> Result<Vec<(u32, Lints)>, Failure> {
        let units = cx.get::<Plan>(&Plan::key(root, request, *mode)).await?;
        let lowering = cx.get::<Lowered>(&(root.clone(), request.clone(), *mode)).await?;
        let mut groups = vec![String::new(); lowering.compilers.len()];
        let denies = lowering.denies_lints();
        for (compiler, groups) in (lowering.compilers.iter().zip(&mut groups)).filter(|_| denies) {
            let toolchain = cx.get::<crate::toolchain::Find>(&compiler.selection).await?;
            let mut programs = vec![toolchain.rustc.clone()];
            if !lowering.steps.is_empty() {
                programs.push(
                    toolchain
                        .sysroot
                        .join("bin")
                        .join(format!("rustdoc{}", std::env::consts::EXE_SUFFIX)),
                );
            }
            for program in programs {
                let help = cx.get::<Probe>(&(program, vec!["-W".into(), "help".into()])).await?;
                // The groups of rustc, then those of a driver, after its own lints.
                for heading in ["Lint groups provided by rustc:", "Lint groups loaded by this crate:"] {
                    if let Some((_, table)) = help.split_once(heading) {
                        groups.push_str(
                            table
                                .split("Lint checks loaded by this crate:")
                                .next()
                                .unwrap_or_default(),
                        );
                    }
                }
            }
        }
        Ok(lowering.severity(&units, &cx.names().read(), &groups))
    }
}

/// The variable that names an action's report. subrosa as `$CARGO` writes each question that it answers there.
pub(crate) const CARGO_REPORT: &str = "SUBROSA_CARGO_REPORT";

/// The variable that names the Cargo of the toolchain of an action. It takes each command that subrosa as `$CARGO` does
/// not answer. A script can change `RUSTUP_TOOLCHAIN` and `PATH`, which choose no other `$CARGO` under Cargo either.
pub(crate) const TOOLCHAIN_CARGO: &str = "SUBROSA_TOOLCHAIN_CARGO";

/// The variable that names the facts of an action for its build-time code: a JSON file.
/// The name names no tool, so any build tool can serve it.
pub(crate) const BUILD_FACTS: &str = "RUST_BUILD_FACTS";

/// Host variables supplied to build tools, as Cargo supplies each one. A native program can enumerate their names and
/// values. The home of the user is one: a tool such as a builder of a guest toolchain finds its files there.
#[cfg(unix)]
const HOST: &[&str] = &[
    "HOME",
    "PATH",
    "TMPDIR",
    // The loader must find linked libraries before a build script can ask for a variable.
    #[cfg(target_os = "linux")]
    "LD_LIBRARY_PATH",
    #[cfg(target_os = "macos")]
    "DYLD_LIBRARY_PATH",
    #[cfg(target_os = "macos")]
    "DYLD_FALLBACK_LIBRARY_PATH",
];

#[cfg(windows)]
const HOST: &[&str] = &[
    "PATH",
    "SystemRoot",
    "SystemDrive",
    "TEMP",
    "TMP",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "LOCALAPPDATA",
    "PSModuleAnalysisCachePath",
    "USERPROFILE",
    // The C++ targets of MSBuild take the host architecture of their tools from it. With none, they take the 32-bit
    // tools.
    "PROCESSOR_ARCHITECTURE",
    // The file tracker of MSBuild does not start a 32-bit tool without it (TRK0002).
    "windir",
];

/// The kernel's reason for a terminal action failure after memory admission tried the action alone.
fn exhausted(memory: crate::sys::process::Memory) -> Option<String> {
    memory.oom.then(|| {
        format!(
            "the kernel killed it for memory at a peak of {} MiB, with no more room alone",
            memory.peak.div_ceil(1024 * 1024)
        )
    })
}

/// MSBuild workers must exit with their action. MSBuild telemetry reads a shared queue that other processes can change
/// during the build. The project can override each default in its root `[env]`.
#[cfg(windows)]
const MSBUILD_ENV: [(&str, &str); 2] = [("MSBUILDDISABLENODEREUSE", "1"), ("MSBUILD_TELEMETRY_OPTOUT", "1")];

/// Gives `report` each diagnostic in `outcome`, in plan order. A warm no-op at `root` replays
/// these from `store`. A reader of JSON records also gets the header of the run, and the Cargo identity of each
/// action from the section of the outcome. Human output needs that section only for a Clippy location.
///
/// # Errors
///
/// The failure of the real path of the root.
pub(crate) async fn replay(
    engine: &mut Engine,
    runtime: &rt::Context,
    (root, _request, (_mode, store)): &<Built as Query>::Key,
    outcome: &Outcome,
    report: &mut Report,
) -> Result<(), Failure> {
    let withheld = outcome.done().flat_map(|done| &done.withheld);
    report
        .warnings
        .extend(shell::warnings(withheld, engine.environment(), root));
    // A step follows the actions.
    let runs: Vec<(usize, (B3, B3))> = (outcome.actions.iter().chain(&outcome.docs).enumerate())
        .filter_map(|(index, done)| Some((index, done.as_ref().filter(|done| done.diagnostics)?)))
        .map(|(index, done)| (index, (done.invocation, done.observed)))
        .collect();
    if runs.is_empty() {
        return Ok(());
    }
    // A result that this workspace holds alone, such as the run of a build script, is at the key of the workspace.
    let (held, workspace) = (Store::new(store.clone()), store::workspace(&root.dir));
    let replayed: Vec<(usize, store::Recorded)> = runtime
        .blocking(0, move || {
            (runs.into_iter())
                .filter_map(|(index, run)| Some((index, recorded(&held, run, &workspace)?)))
                .collect()
        })
        .await;
    let (mut named, json) = (Vec::new(), report.json());
    if let Some(feed) = report.feed.as_ref().filter(|_| json && !replayed.is_empty()) {
        let manifest = engine.get::<RealPath>(runtime, &root.anchor()).await?;
        let operation = report.operation.as_ref().map(|shared| shared.id.clone());
        // An operation that is no watch has one generation.
        feed.header.get_or_init(|| Header {
            operation: operation.unwrap_or_default(),
            generation: 1,
            crates: Vec::new(),
            weights: None,
            root: (feed.workspace.get().cloned()).unwrap_or_else(|| project::real_of(root, (*manifest).as_deref())),
            store: store.clone(),
        });
    }
    if json
        || replayed
            .iter()
            .any(|(_, record)| record.diagnostics.iter().any(private_config))
    {
        named = feed::read_section(&outcome.named).unwrap_or_default();
    }
    for (index, recorded) in replayed {
        let at = named.binary_search_by_key(&index, |&(action, _)| action as usize);
        let unit = at.ok().map(|at| Arc::clone(&named[at].1));
        #[cfg(feature = "toolchain")]
        if let Some(Some(done)) = outcome.actions.get(index)
            && recorded.diagnostics.iter().any(project::lint::edits::required)
        {
            let units = engine.get::<Plan>(runtime, &Plan::key(root, _request, *_mode)).await?;
            let key = (root.clone(), _request.clone(), *_mode);
            let lowering = engine.get::<Lowered>(runtime, &key).await?;
            let checked = project::lint::edits::check(
                &mut crate::engine::At { runtime, engine },
                root,
                (&units, &lowering),
                store,
                (index, done.unit, done.invocation),
                |run| outcome.script(run),
            )
            .await;
            report.checked_edits.insert(index, checked);
        }
        let sources = report.needs_sources().then(|| sources(&recorded.observed)).flatten();
        for reported in recorded.diagnostics {
            report.diagnostic(&root.dir, index, reported, (unit.clone(), sources.clone()), true);
        }
    }
    Ok(())
}

/// The content digest of each file below the root that `observed` holds ([`Sources`]), or `None` when it holds none.
fn sources(observed: &store::Observed) -> Option<Sources> {
    // A diagnostic of rustc names a source as text, so a name that is not UTF-8 is no source of one.
    let sources: Vec<(String, B3)> = (observed.paths.iter())
        .filter(|(name, look, _)| *look == store::Look::Content && !Path::new(name).is_absolute())
        .filter_map(|(name, _, digest)| Some((name.to_str()?.to_owned(), (*digest)?)))
        .collect();
    (!sources.is_empty()).then(|| sources.into())
}

/// The result record of the run of `invocation` that observed `observed` in `store`, or its local result in the
/// workspace `workspace`. `None` when the store holds neither.
pub(crate) fn recorded(store: &Store, (invocation, observed): (B3, B3), workspace: &str) -> Option<store::Recorded> {
    let key = store::key(&invocation, &observed);
    store
        .result(&key)
        .or_else(|| store.result(&store::local(&key, workspace)))
}

/// What the run of each action of `outcome` observed, with the ID of its unit. `None` for a run that was
/// not tracked, and for one whose record the store does not hold. It blocks.
pub(crate) fn observed(store: &Store, outcome: &Outcome, workspace: &str) -> Vec<(B3, Option<store::Observed>)> {
    (outcome.done())
        .map(|done| {
            let tracked = done.impure.is_none();
            let recorded = tracked.then(|| recorded(store, (done.invocation, done.observed), workspace));
            (done.unit, recorded.flatten().map(|recorded| recorded.observed))
        })
        .collect()
}

/// What the scheduler takes from earlier runs ([`weights`]): the weight of each action and run unit in microseconds,
/// the part of each weight before the metadata of its compile, and whether each run unit failed last.
type Weights<'w> = (&'w [u64], &'w [u64], &'w [bool]);

/// Each action's weight in microseconds: its previous duration, or 1 ms per KiB of root source, at least 1 ms. With no
/// history, a build-script run adds the weights of its linked library roots. Then the part of each weight before the
/// metadata of its compile was ready, which is the whole weight when the previous outcome has none. Each run unit
/// follows, with the microseconds of the longest own case of its last recorded run, else of that run, else 1 ms. Then
/// whether a case of that run failed, for each run unit.
async fn weights(
    runtime: &rt::Context,
    exec: &Exec<'_>,
    previous: Option<&Outcome>,
) -> (Vec<u64>, Vec<u64>, Vec<bool>) {
    let runs = exec.run_weights(runtime).await;
    let recorded: FastMap<(B3, bool), (u64, u64)> = (previous.iter())
        .flat_map(|outcome| {
            outcome
                .done()
                .map(|done| ((done.unit, done.run), (done.duration, done.front)))
        })
        .collect();
    let mut weights = vec![1000; exec.lowering.len()];
    let mut fronts = vec![0; exec.lowering.len()];
    let mut missing = Vec::new();
    for (index, (weight, front)) in weights.iter_mut().zip(&mut fronts).enumerate() {
        match recorded.get(&exec.identity(index)) {
            Some(&(duration, before)) => (*weight, *front) = (duration, before),
            _ => missing.push(index),
        }
    }
    let mut sources = missing.iter().map(|&index| exec.source(index));
    let mut indices = missing.iter();
    loop {
        let stats = runtime.metadata_many(&mut sources).await;
        if stats.is_empty() {
            // A cold build script runs the code of its linked libraries. Each library adds its source weight once.
            if recorded.is_empty() {
                let (compiles, scripts) = weights.split_at_mut(exec.units.units.len());
                for (weight, &(unit, _)) in scripts.iter_mut().zip(&exec.lowering.runs) {
                    let linked = exec.units.libraries(unit.index());
                    *weight = linked
                        .iter()
                        .map(|library| library.index())
                        .filter(|&library| exec.units.units[library].kind != project::CrateKind::ProcMacro)
                        .fold(compiles[unit.index()], |total, library| {
                            total.saturating_add(compiles[library])
                        });
                }
            }
            for (front, &weight) in fronts.iter_mut().zip(&weights) {
                if *front == 0 {
                    *front = weight;
                }
            }
            for run in &runs {
                let weight = run.map_or(1000, |(micros, _)| micros);
                weights.push(weight);
                fronts.push(weight);
            }
            // Each node of a doc request weighs 1 ms.
            weights.resize(exec.nodes(), 1000);
            fronts.resize(exec.nodes(), 1000);
            let failed = runs.iter().map(|run| run.is_some_and(|(_, failed)| failed)).collect();
            return (weights, fronts, failed);
        }
        for ((_, metadata), &index) in stats.into_iter().zip(indices.by_ref()) {
            if let Ok(metadata) = metadata {
                weights[index] = (metadata.tuple.2 * 1000 / 1024).max(1000);
            }
        }
    }
}

/// Diagnostics that wait for the decision to keep their result.
struct Deferred {
    reported: Vec<Reported>,
    named: Option<Arc<Named>>,
    sources: Option<Sources>,
    reused: bool,
}

impl Exec<'_> {
    /// Whether the action needs an output of this producer.
    fn reads(&self, index: usize, producer: usize) -> bool {
        self.dependencies
            .get(index)
            .iter()
            .any(|need| need.action as usize == producer)
    }

    /// Read the root through the same engine as the compiler. Check at most once for this action.
    #[cfg(feature = "toolchain")]
    async fn check_edits(&self, cx: &mut Cx<'_>, index: usize, diagnostics: &[Reported]) {
        if !diagnostics.iter().any(project::lint::edits::required)
            || index >= self.lowering.len()
            || self.identity(index).1
            || cx.lent::<Report>().is_none_or(|r| r.checked_edits.contains_key(&index))
        {
            return;
        }
        let checked = project::lint::edits::check(
            cx,
            &self.project,
            (self.units, self.lowering),
            self.store.root(),
            (index, self.identity(index).0, self.invocation(index)),
            |run| Some((self.found(run)?, self.dir(run as usize)?.to_owned())),
        )
        .await;
        report(cx, |r| {
            r.checked_edits.insert(index, checked);
        });
    }

    /// Gives the diagnostics of action `index` to the report. `recorded` is the observed set of the record of an
    /// earlier run, when they come from one. The diagnostics of a compile-fail case are its outcome, so the report gets
    /// none of them.
    fn rendered(&self, cx: &mut Cx<'_>, index: usize, diagnostics: &[Reported], recorded: Option<&store::Observed>) {
        if diagnostics.is_empty() || self.ui(index) {
            return;
        }
        report(cx, |report| {
            let json = report.json();
            let named = (json || diagnostics.iter().any(private_config)).then(|| self.named(index));
            let sources = match recorded {
                Some(observed) => report.needs_sources().then(|| sources(observed)).flatten(),
                None => self.bases.get(&index).cloned(),
            };
            // A compile that shares the `OUT_DIR` of its script, or that lacks an entry of the root `[env]`, can start
            // again, and then says the same again.
            let again = recorded.is_none()
                && index < self.lowering.len()
                && (self.shares_out_dir(index) || !self.unasked(index).is_empty());
            if self.probe.is_some() || again || self.provisional(index) || recorded.is_some() && self.local_doc(index) {
                self.deferred.borrow_mut().entry(index).or_default().push(Deferred {
                    reported: diagnostics.to_vec(),
                    named,
                    sources,
                    reused: recorded.is_some(),
                });
                return;
            }
            for diagnostic in diagnostics.iter().filter(|diagnostic| diagnostic.renders()) {
                let unit = (named.clone(), sources.clone());
                report.diagnostic(&self.root, index, diagnostic.clone(), unit, recorded.is_some());
            }
        });
    }

    fn provisional(&self, index: usize) -> bool {
        self.speculative.get(index).is_some_and(|&count| count != 0) || self.test_metadata.contains_key(&index)
    }

    /// Reports the saved diagnostics once the result is final.
    fn flush_diagnostics(&self, cx: &mut Cx<'_>, index: usize) {
        if self.probe.is_none() {
            self.deliver_diagnostics(cx, index);
        }
    }

    /// A failed producer is final before the scheduler discards its output.
    fn deliver_diagnostics(&self, cx: &mut Cx<'_>, index: usize) {
        if self.speculative.get(index).is_some_and(|&count| count != 0) {
            return;
        }
        let Some(pending) = self.deferred.borrow_mut().remove(&index) else {
            return;
        };
        report(cx, |report| {
            for deferred in pending {
                for diagnostic in deferred.reported {
                    let unit = (deferred.named.clone(), deferred.sources.clone());
                    report.diagnostic(&self.root, index, diagnostic, unit, deferred.reused);
                }
            }
        });
    }

    /// The Cargo identity of the unit of action `index`, with each path relative. Each action makes it once.
    fn named(&self, index: usize) -> Arc<Named> {
        let mut known = self.identities.borrow_mut();
        let named = known.entry(index).or_insert_with(|| {
            let unit = self.lowering.unit(index).0;
            let (u, names) = (&self.units.units[unit], self.names.read());
            Arc::new(Named::of(u, &names, self.lowering.version(unit)))
        });
        Arc::clone(named)
    }

    /// Lets go of the store operation, whose each job has returned. The command ends it, and its flush covers what this
    /// run wrote. An executor with no command ends it here.
    async fn end(&mut self, runtime: &rt::Context) -> Option<Diagnostic> {
        drop(self.operation.take());
        self.shared.keep(std::mem::take(&mut self.written));
        if !self.ends {
            return None;
        }
        let shared = Arc::clone(&self.shared);
        runtime.blocking(0, move || shared.end(Vec::new())).await.err()
    }
}

impl Named {
    /// The Cargo identity of a planned unit.
    pub(crate) fn of(u: &crate::plan::Unit, names: &crate::model::Interner, version: String) -> Self {
        Self {
            package: names.text(u.package).to_owned(),
            version,
            source: crate::toolchain::lower::source(names, u).map(Into::into),
            dir: names.text(u.dir).to_owned(),
            krate: names.text(u.krate).to_owned(),
            kind: u.kind,
            crate_types: u.crate_types.clone(),
            path: names.text(u.path).to_owned(),
            edition: u.edition,
        }
    }
}

/// Only these diagnostics can need a crate identity for human output.
fn private_config(reported: &Reported) -> bool {
    reported.code().is_some_and(|code| code.starts_with("clippy::")) && reported.json().contains(store::EMPTY)
}

/// Clippy puts a workspace diagnostic at line zero of our empty configuration.
/// Compare the complete path because a project can have its own empty configuration.
fn clippy_root(reported: &Reported, unit: &Named, root: &Path, store: &Store) -> Option<(usize, PathBuf)> {
    if !private_config(reported) || unit.source.is_some() {
        return None;
    }
    let (offset, span) = reported.primary_at()?;
    let start = (span.start, span.line, span.column);
    let end = (span.end, span.end_line, span.end_column);
    if start != (0, 0, 1) || end != start {
        return None;
    }
    // A store below the workspace can give Clippy a root-relative path.
    let file = crate::sys::fs::plain(root.join(span.file));
    let empty = store.path(store::EMPTY).join("clippy.toml");
    if file != empty && crate::sys::fs::real(&empty).ok().as_ref() != Some(&file) {
        return None;
    }
    Some((offset, crate::sys::fs::normal(&Path::new(&unit.dir).join(&unit.path))))
}

impl Report {
    /// Orders the failed crate names after parallel builds and cached diagnostic replay.
    pub(crate) fn ordered(mut self) -> Self {
        self.failed.sort_unstable();
        self
    }

    /// Whether a reader of JSON records takes the feed of the build.
    fn json(&self) -> bool {
        self.feed.as_ref().is_some_and(|feed| feed.json)
    }

    /// JSON event readers and unsaved document checks use the source digests of diagnostics.
    fn needs_sources(&self) -> bool {
        self.editor_buffer || self.json()
    }

    /// Takes diagnostic `reported` of action `index`, with its unit's Cargo identity `named` and `sources`. Uses an
    /// earlier run's record when `reused` holds. A warning that the severity of the action denies renders as an
    /// error, and the crate fails. A diagnostic that came before from another action is a repeat. The feed gets each
    /// one at once, and `rendered` each one that is no repeat.
    pub(crate) fn diagnostic(
        &mut self,
        root: &Path,
        index: usize,
        reported: Reported,
        (named, sources): (Option<Arc<Named>>, Option<Sources>),
        reused: bool,
    ) {
        // A record of unused externs is a fact for evidence. It renders nothing.
        if !reported.renders() {
            return;
        }
        let action = u32::try_from(index).unwrap_or(u32::MAX);
        let lints = (self.severity.binary_search_by_key(&action, |&(action, _)| action).ok())
            .map(|at| &self.severity[at].1)
            .filter(|_| reported.is_warning());
        // A linker message has no place in the source, so only the compile that links gives it.
        if lints.is_some_and(|lints| lints.elsewhere) && reported.primary().is_some() {
            return;
        }
        let lints = lints.filter(|lints| lints.denies(reported.code()));
        let denied = lints.is_some();
        if let Some(lints) = lints
            && !self.failed.contains(&lints.krate)
        {
            self.failed.push(lints.krate.clone());
        }
        #[cfg(feature = "toolchain")]
        let reported = {
            let mut reported = reported;
            if let Some(Some(checked)) = self.checked_edits.get(&index) {
                reported.qualify(checked);
            }
            reported
        };
        let clippy_root = named
            .as_ref()
            .zip(self.operation.as_ref())
            .and_then(|(unit, shared)| clippy_root(&reported, unit, root, &shared.store));
        let mut given = Given {
            clippy_root,
            action,
            reported,
            named,
            sources,
            reused,
            denied,
            repeat: false,
        };
        given.repeat = !self.seen.insert(given.identity());
        if !given.repeat {
            self.denied += usize::from(denied);
        }
        match &self.feed {
            Some(feed) => {
                if !given.repeat {
                    self.rendered.push(given.clone());
                }
                feed.diagnostic(given);
            }
            None if !given.repeat => self.rendered.push(given),
            None => {}
        }
    }
}

/// Writes into the report that the operation lent, when it lent one.
fn report(cx: &mut Cx<'_>, write: impl FnOnce(&mut Report)) {
    if let Some(report) = cx.lent::<Report>() {
        write(report);
    }
}

/// The mark of a build that runs work, in the directory of the event logs of its workspace:
/// the file `<operation>.lock`, whose crash-released lock the build holds from its first run of the scheduler until its
/// command reaches its log. A build that a kill, an interrupt, or a crash ends keeps its mark with a released lock, so
/// a reader of the logs knows that the newest build left no log. A warm no-op runs no scheduler, so it takes no mark.
/// The command writes its log through the file `<operation>.tmp`. The next log removes each mark that no process holds,
/// and the temporary file of its log, which a kill inside the write of that log leaves.
#[derive(Debug)]
pub struct Mark {
    path: PathBuf,
    _lock: crate::sys::fs::Lock,
}

impl Mark {
    /// Publishes the mark in `dir` after the build holds its lock.
    fn start(dir: &Path, shared: &Shared) -> std::io::Result<Self> {
        let operation = shared.open(false)?;
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{}.lock", operation.id()));
        let staging = path.with_extension("tmp");
        let lock = crate::sys::fs::lock_file(&staging)?;
        // The store operation protects the temporary name before the build takes its file lock.
        // Readers see the mark only after the build holds that lock.
        let linked = std::fs::hard_link(&staging, &path);
        let removed = std::fs::remove_file(&staging);
        linked?;
        removed?;
        Ok(Self { path, _lock: lock })
    }

    /// Removes the mark after the build writes its log.
    ///
    /// # Errors
    ///
    /// The filesystem refuses to remove the mark.
    pub fn end(self) -> std::io::Result<()> {
        std::fs::remove_file(&self.path)
    }
}

/// The mark of each build in `dir` that ended before it reached its log: its lock file exists, and no process holds it.
pub fn unended(dir: &Path) -> impl Iterator<Item = PathBuf> {
    (std::fs::read_dir(dir).into_iter().flatten().flatten())
        .filter_map(|entry| Some(dir.join(entry.file_name().to_str()?.strip_suffix(".lock")?)))
        .filter(|mark| std::fs::File::open(mark.with_extension("lock")).is_ok_and(|file| !crate::sys::fs::owned(file)))
}

/// SR5020: the filesystem of the `what` at `path`, the store or the workspace, has `left` free bytes, below the floor
/// `floor`.
pub(crate) fn full((what, path): (&str, &std::path::Path), left: u64, floor: u64) -> Diagnostic {
    let message = format!(
        "the filesystem of the {what} `{}` has {} free, below its floor of {}",
        path.display(),
        crate::diagnostic::bytes(left),
        crate::diagnostic::bytes(floor)
    );
    Diagnostic::error("SR5020", message).help("free space on the filesystem, or lower `store-free`")
}

/// SR5020 `error` of a build, with the live set that the last pass of the evictor found, `evicted`: the bytes that the
/// running commands hold or wrote, and the bytes that wait for operations of other processes.
pub(crate) fn live(error: Diagnostic, evicted: Option<store::Evicted>) -> Diagnostic {
    let Some(evicted) = evicted else {
        return error;
    };
    let error = error.note(format!(
        "the running commands hold or wrote {}, which no eviction removes",
        crate::diagnostic::bytes(evicted.live)
    ));
    match evicted.left {
        0 => error,
        left => error.note(format!(
            "{} wait for operations that run",
            crate::diagnostic::bytes(left)
        )),
    }
}

/// SR5050 when `root`, the real path of a project root, is not UTF-8. Each rustc refuses an argument that is not UTF-8,
/// and the compile of each member names the root, so each compile below such a root fails. The refusal does not wait
/// for the first compile: a root with a warm store would pass until its first edit.
fn utf8(root: &Path) -> Result<(), Failure> {
    let Some(dir) = project::not_utf8_dir(root) else {
        return Ok(());
    };
    let message = format!("the path of the project root `{}` is not UTF-8", root.display());
    Err(vec![
        Diagnostic::error("SR5050", message)
            .note("rustc takes no argument that is not UTF-8, and each compile of a member names the root")
            .note(format!("the name of the directory `{}` is not UTF-8", dir.display()))
            .help("rename that directory, or move the project below a path that is UTF-8"),
    ])
}

/// SR0012 for exhausted view input capacity, or SR5002 for a failed store effect.
pub(crate) fn store_error(error: &std::io::Error) -> Diagnostic {
    match error.kind() {
        std::io::ErrorKind::OutOfMemory => Diagnostic::error("SR0012", format!("cannot read the view input: {error}")),
        _ => Diagnostic::error("SR5002", format!("the store failed: {error}")),
    }
}

/// `target`, when this host is of another target.
fn foreign(target: &str) -> Option<String> {
    (crate::toolchain::host().as_deref() != Some(target)).then(|| target.to_owned())
}

/// The request's final-artifact directory in the output directory `out` ([`crate::project::Root::out`]). Uses
/// `debug` for `dev` and `test`, `release` for `release` and `bench`, and other profile names unchanged. A cross target
/// adds its triple.
fn target_dir(out: &Path, target: Option<&str>, profile: &str) -> PathBuf {
    let dir = match profile {
        "dev" | "test" => "debug",
        "release" | "bench" => "release",
        other => other,
    };
    match target {
        Some(triple) => out.join(triple).join(dir),
        None => out.join(dir),
    }
}

impl Persist for Outcome {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        e.allocation((self.actions.capacity() + self.docs.capacity()) * size_of::<Option<Done>>());
        e.seq(&self.actions, |e, done| {
            e.option(done.as_ref(), |e, done| done.encode(e))
        });
        e.seq(&self.docs, |e, done| e.option(done.as_ref(), |e, done| done.encode(e)));
        e.allocation(self.named.len());
        e.bytes(&self.named);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let actions = d.seq(|d| d.option(Done::decode))?;
        let docs = d.seq(|d| d.option(Done::decode))?;
        // The section stays encoded: only a warm no-op for a reader of JSON records decodes it.
        let named = d.bytes()?;
        d.allocation(named.len())?;
        Some(Self {
            actions,
            docs,
            named: named.into(),
        })
    }
}

impl Persist for Done {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        assert!(!self.rejected);
        e.digest(&self.invocation);
        e.digest(&self.observed);
        self.withheld.encode(e);
        e.digest(&self.unit);
        e.bool(self.run);
        e.u64(self.place);
        self.dir.encode(e);
        e.seq(&self.artifacts, |e, (name, digest)| {
            name.encode(e);
            e.digest(digest);
        });
        self.shared.encode(e);
        e.bool(self.diagnostics);
        e.option(self.found.as_deref(), |e, found| found.encode(e));
        e.u64(self.duration);
        e.u64(self.front);
        e.option(self.impure.as_ref(), |e, reason| reason.encode(e));
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            invocation: d.digest()?,
            observed: d.digest()?,
            withheld: Persist::decode(d)?,
            unit: d.digest()?,
            run: d.bool()?,
            place: d.u64()?,
            dir: String::decode(d)?,
            artifacts: d.seq(|d| Some((String::decode(d)?, d.digest()?)))?,
            shared: Persist::decode(d)?,
            diagnostics: d.bool()?,
            rejected: false,
            found: d.option(Found::decode)?.map(Arc::new),
            duration: d.u64()?,
            front: d.u64()?,
            impure: d.option(String::decode)?,
        })
    }
}

#[cfg(test)]
mod tests;
