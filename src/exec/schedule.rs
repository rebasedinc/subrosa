//! The scheduler: the phase of each action, its priority, and the loop that starts ready actions under
//! tokens. The engine lane takes one step at a time, while each process and each publication runs beside it.

use std::{
    borrow::Cow,
    cell::RefCell,
    cmp::Reverse,
    collections::{BTreeSet, BinaryHeap, VecDeque},
    future::{Future, poll_fn},
    io,
    ops::ControlFlow,
    path::{Path, PathBuf},
    pin::{Pin, pin},
    sync::{Arc, Weak},
    task::{Context, Poll, Wake, Waker},
    time::Instant,
};

use super::{
    Asked, Done, Feed, Header, Report, Weights,
    action::{Exec, Failed, Heard, InvocationClaim, Miss, Pending, Publication, Ran, Released, Stage, Stop, dep_info},
    doc, report, reuse,
    runner::{self, Class, Slots, Tested, Tests},
    store_error,
    trace::{TRACED, Tracing},
    verify::Verdict,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::Cx,
    format::{
        admission::{CHOICES, Choice},
        depinfo::DepInfo,
        events::{Action, End, Event, Kind, Log, Wait, Why},
        rustc::{Message, Reported},
    },
    model::{Id, Interner, hash::FastMap},
    plan::{Artifact, Need, Unit},
    project::CrateKind,
    store::{self, Look, Recorded, Store},
    sys::{
        fs::At,
        process::{self, ProcessResult, Status},
        rt::{self, Listing, Mutex, Paid, Token},
    },
    toolchain::{lower::artifact_variables, portable},
};

/// Where an action is, with what it holds there. A failure stops its process or removes its output directory through
/// this phase.
#[derive(Debug)]
enum Phase {
    /// It waits for this many needs.
    Waiting(u32),
    /// It waits for the engine lane, which keys it.
    Keying,
    /// It waits for claim capacity, then for the invocation lock.
    Unclaimed(B3),
    /// A native helper takes its invocation lock.
    Claiming(B3),
    /// A file worker validates a shared copy of offered metadata.
    Inspecting,
    /// It waits for its full-result claim, after metadata inspection.
    Completing(B3),
    /// A native helper takes its full-result claim.
    Checking(B3),
    /// Its old work ends before it retries against validated producer metadata.
    Resetting,
    /// It must run, and waits for a token.
    Queued(Box<Miss>),
    /// A run unit that waits for a token.
    Due,
    /// Its process runs, since `started`. It holds the diagnostics and the artifacts that rustc reports.
    Running {
        started: Option<Instant>,
        emitted: Emitted,
    },
    /// The engine lane reads what its run observed.
    Observing,
    /// Its output directory is sealed beside the lane, and a producer that released it has not published.
    Sealing,
    /// It waits for the producers that released it to publish, with what it kept.
    Parked(Parked),
    /// Its records are created beside the lane, then the lane takes the record that won.
    Publishing,
    Done,
    /// It failed, an action that it needs failed, or `--fail-fast` stopped it.
    Failed,
}

impl Phase {
    /// A process that runs since `started`, and has reported nothing yet.
    fn running(started: Option<Instant>) -> Self {
        Self::Running {
            started,
            emitted: Emitted::default(),
        }
    }
}

/// Compiler output retained until its action validates and publishes.
#[derive(Debug, Default)]
pub(super) struct Emitted {
    pub(super) rendered: Vec<Reported>,
    artifacts: Vec<PathBuf>,
    /// The dep-info, its first artifact.
    info: Option<Result<DepInfo, Failed>>,
    /// A nested compile that discovers a missing variable must finish its trace before it runs again.
    finish_trace: bool,
    /// The metadata worker can use the previous output before the compile finishes.
    #[cfg(target_os = "macos")]
    slot: Option<Arc<store::Slot>>,
    /// Each line that rustc wrote outside its JSON messages, within [`SAID`] bytes, and the bytes of the lines past them.
    said: (String, usize),
}

/// The most bytes of the lines that one compile writes outside its JSON messages, which its failure shows.
const SAID: usize = 16 * 1024;

impl Emitted {
    // Only a complete trace may publish a failed check. Keep crashes, compiler errors and other output out.
    fn lint_failure(&self) -> bool {
        if !self.said.0.is_empty() || self.said.1 != 0 {
            return false;
        }
        let mut denied = false;
        for error in self.rendered.iter().filter(|d| d.is_error()) {
            if !error.code().is_some_and(|code| code.starts_with("clippy::")) {
                return false;
            }
            denied = true;
        }
        denied
    }

    pub(super) fn say(&mut self, line: &str) {
        let (said, past) = &mut self.said;
        if *past == 0 && said.len() + line.len() < SAID {
            said.push_str(line);
            said.push('\n');
        } else {
            *past += line.len() + 1;
        }
    }

    /// What a compile that failed as `status` says outside its error diagnostics, for the note of SR5003: how it ended,
    /// and each line that rustc wrote outside its JSON messages. `None` when it wrote no such line and gave an error
    /// diagnostic. A panic of rustc, an internal compiler error, or a signal can fail a compile with no JSON error.
    pub(super) fn unsaid(self, status: Status) -> Option<String> {
        let (said, past) = self.said;
        let said = said.trim_matches('\n');
        if said.is_empty() && self.rendered.iter().any(Reported::is_error) {
            return None;
        }
        let ended = status.ended(None);
        Some(match (said.is_empty(), past) {
            (true, _) => format!("failed with no error diagnostic: {ended}"),
            (false, 0) => format!("failed: {ended}. rustc wrote this outside its diagnostics:\n{said}"),
            (false, past) => {
                format!("failed: {ended}. rustc wrote this outside its diagnostics:\n{said}\n(and {past} bytes more)")
            }
        })
    }
}

/// A source error can precede publication of a dependency. Keep its claim and release the CPU token while it waits.
#[derive(Debug)]
struct Rejection {
    miss: Miss,
    observed: store::Observed,
    diagnostics: Vec<Reported>,
    duration: u64,
}

/// A step of the engine lane, for one action.
enum Step {
    /// Key an action: take an earlier result, or prepare its run.
    Prepare(usize, Option<(B3, InvocationClaim)>),
    /// Read the run's observations. Publish beside the lane with its token, diagnostics, artifacts, process duration,
    /// time before metadata, and process output.
    Observe(usize, Box<Miss>, (Emitted, (u64, u64)), (ProcessResult, Token)),
    Reject(usize, Box<Rejection>),
    /// Take the record that wins the published run's key, with the run's invocation and observed digests. Read its
    /// output directory for each consumer.
    Adopt(usize, (B3, B3), Box<Recorded>, Option<Box<Listing>>),
    /// Read the output of a failed build script, each path that its write rule refused ([`Ran::refused`]), and each
    /// variable that it asked for ([`Ran::missing`]). It starts again or fails.
    Failed(usize, Box<Miss>, (ProcessResult, Vec<PathBuf>, Vec<(String, bool)>)),
    /// Take up a node of a doc request.
    Doc(usize, doc::Work),
    /// Give a run unit the tracer of its cases.
    Tracer(usize, rt::Sender<Option<reuse::Traced>>),
}

impl Step {
    const fn action(&self) -> usize {
        match self {
            Self::Prepare(index, ..)
            | Self::Observe(index, ..)
            | Self::Reject(index, _)
            | Self::Adopt(index, ..)
            | Self::Failed(index, ..)
            | Self::Doc(index, _)
            | Self::Tracer(index, _) => *index,
        }
    }
}

/// What a step of the lane gives.
enum Stepped<'r> {
    /// The action takes its invocation claim before it reads earlier results.
    Unclaimed(usize, B3),
    /// The action has a result: an earlier one, or that of its run.
    Done(usize, Done, End),
    /// The action must run, for this reason.
    Miss(usize, Box<Miss>, Why),
    /// The publication of the run of the action, beside the lane.
    Publish(usize, Beside<'r>),
    Reject(usize, Box<Rejection>),
    /// The action starts again ([`Turn::again`]).
    Again(usize),
    Failed(usize, Failed),
    /// What a node of a doc request does next.
    Doc(usize, doc::Next),
    /// A run unit has the tracer of its cases.
    Given,
}

/// Work beside the lane that has ended.
enum Finished {
    /// An invocation claim, or why its wait ended.
    Claimed(usize, std::io::Result<InvocationClaim>),
    /// The operation and its shared copy of provisional metadata, if one validates.
    Offered(usize, B3, std::io::Result<(Arc<store::Operation>, Option<Released>)>),
    /// An action that has its token, readied to start ([`Exec::ready`]), or why it is not.
    Ready(usize, Miss, Token, std::io::Result<()>),
    Ran(usize, Miss, Ran),
    /// The protected metadata of a running library.
    Metadata(usize, std::io::Result<Released>),
    /// A publication, with the invocation and observed digests of the run.
    Published(usize, B3, B3, std::io::Result<Stage>),
    /// The output directory of a second run, and its comparison with the saved result.
    Compared(usize, (String, std::io::Result<(Verdict, u64)>)),
    /// Cleanup, a script watch or the save of a compiler state ended.
    Removed,
    Tested(usize, Tested),
    /// The process of a step of a doc request ended, with each message of rustdoc.
    Documented(usize, Miss, Ran, Vec<Message>),
    /// The pass of the evictor that a build waited for ended, with what it did ([`super::Room`]).
    Room(Option<store::Evicted>),
}

impl Finished {
    /// The action that owns this work. Store cleanup belongs to the operation.
    const fn action(&self) -> Option<usize> {
        match self {
            Self::Claimed(index, _)
            | Self::Offered(index, ..)
            | Self::Ready(index, ..)
            | Self::Ran(index, ..)
            | Self::Metadata(index, ..)
            | Self::Published(index, ..)
            | Self::Compared(index, _)
            | Self::Tested(index, _)
            | Self::Documented(index, ..) => Some(*index),
            Self::Removed | Self::Room(_) => None,
        }
    }
}

/// An action keeps its result or failure until each producer that released it publishes.
#[derive(Debug)]
enum Parked {
    Reject(Box<Rejection>),
    Reused(Done),
    Sealed(Box<Publication>),
    Failed(PendingFailure),
}

/// A failure whose provisional producer can still change its inputs.
#[derive(Debug)]
struct PendingFailure {
    errors: Failed,
    process: bool,
    /// What a failed compile says outside its error diagnostics ([`Emitted::unsaid`]), and the paths that its write rule
    /// refused ([`Exec::refusal`]): each a note that follows the name of its crate.
    unsaid: Vec<String>,
}

/// Each variable of `env!` that an error of `rendered` names, in the form of [`Ran::missing`]. rustc reads it itself, so no
/// trace tells it from a variable of rustc.
pub(super) fn undefined(rendered: &[Reported]) -> impl Iterator<Item = (String, bool)> {
    rendered.iter().filter_map(|error| {
        let message = error.message();
        let (name, rest) = (message.strip_prefix("environment variable `")?).split_once('`')?;
        rest.starts_with(" not defined").then(|| (name.to_owned(), false))
    })
}

/// The names of the artifact variables that the crate of compile `index` gets, after rustc found no variable with another
/// name of their form. The help of rustc names `std::env::var`, which finds them only in a build script. The note follows
/// the name of the crate.
fn artifact_names(exec: &Exec<'_>, index: usize, emitted: &Emitted) -> Option<String> {
    let unit = &exec.units.units[exec.lowering.unit(index).0];
    let wrong = |error: &Reported| {
        let message = error.message();
        message.starts_with("environment variable `CARGO_") && (message.contains("_FILE_") || message.contains("_DIR_"))
    };
    if unit.kind == CrateKind::Build || !emitted.rendered.iter().any(wrong) {
        return None;
    }
    let names: Vec<_> = artifact_variables(exec.units, &exec.names.read(), unit)
        .into_iter()
        .map(|(name, ..)| format!("`{name}`"))
        .collect();
    (!names.is_empty()).then(|| format!("gets these artifact variables: {}", names.join(", ")))
}

/// What a crate can do that needs `std` on a target with none. The help of rustc names a flag of Cargo. The note
/// follows the name of the crate.
fn no_std(exec: &Exec<'_>, index: usize, emitted: &Emitted) -> Option<String> {
    let unit = &exec.units.units[exec.lowering.unit(index).0];
    let target = &exec.lowering.target_facts(unit)?.target;
    let lacks = |error: &Reported| error.message() == "can't find crate for `std`";
    emitted.rendered.iter().any(lacks).then(|| {
        format!(
            "needs `std`, and the library of the toolchain for `{target}` holds `core` and `alloc` only. Select \
             features that need no `std`, or a target that has one"
        )
    })
}

/// Why no link of a Rust program takes the static library of another compiler: each standard library defines
/// `rust_eh_personality`, and no compiler mangles that name. The plan takes such a library, because a C program links it, and
/// so does the linker of macOS. The note follows the name of the crate.
fn two_standard_libraries(exec: &Exec<'_>, index: usize, emitted: &Emitted) -> Option<String> {
    let twice = |error: &Reported| error.is_error() && error.rendered().contains("rust_eh_personality");
    if !emitted.rendered.iter().any(twice) {
        return None;
    }
    let own = &exec.units.units[exec.lowering.unit(index).0];
    let library = (exec.units.units.iter())
        .find(|unit| unit.kind == CrateKind::Staticlib && !exec.lowering.one_compiler(unit, own))?;
    Some(format!(
        "links the static library `{}`, which another compiler builds, so the program holds two standard libraries of \
         Rust. Take `artifact = \"cdylib\"` or `artifact = \"bin\"`",
        exec.names.read().text(library.krate)
    ))
}

/// The longest remaining path from each action. A metadata edge takes only the time before the producer releases its metadata.
/// Visit each consumer before its producers. A chain can cross any number of build-script runs.
fn priorities(weights: &[u64], fronts: &[u64], dependents: &[Vec<(usize, bool)>]) -> Result<Vec<u64>, Vec<usize>> {
    let order = crate::plan::dependency_order(dependents.len(), |at| &dependents[at], |&(next, _)| next)?;
    let mut priority = weights.to_vec();
    for index in order {
        let paths = dependents[index].iter().map(|&(next, metadata)| {
            let own = if metadata { fronts[index] } else { weights[index] };
            own.saturating_add(priority[next])
        });
        priority[index] = paths.fold(weights[index], u64::max);
    }
    Ok(priority)
}

/// A piece of work beside the lane.
type Beside<'r> = Pin<Box<dyn Future<Output = Finished> + 'r>>;

/// A run that returned its token and waits for a process or case grant.
struct Waiting {
    index: usize,
    slots: Slots,
    send: rt::Sender<runner::Grant>,
}

/// The work beside the lane. Each piece has a waker of its own, so a wake polls only the pieces that woke.
#[derive(Default)]
struct Work<'r> {
    /// Each piece, by its place. A place whose piece ended holds `None` until a new piece takes it.
    pieces: Vec<Option<(Option<usize>, Beside<'r>)>>,
    wakers: Vec<Waker>,
    free: Vec<usize>,
    woken: Arc<Mutex<Woken>>,
    /// The places that a poll takes from `woken`.
    polled: Vec<usize>,
}

/// The places whose piece woke, and the waker of the task that polls the work.
#[derive(Default)]
struct Woken {
    places: Vec<usize>,
    queued: Vec<bool>,
    task: Option<Waker>,
}

impl Woken {
    /// Keep the first wake order. Each place needs at most one poll per batch.
    fn push(&mut self, at: usize) {
        if !std::mem::replace(&mut self.queued[at], true) {
            self.places.push(at);
        }
    }
}

/// The waker of one place of the work.
struct Place {
    at: usize,
    woken: Arc<Mutex<Woken>>,
}

impl Wake for Place {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let mut woken = self.woken.lock();
        woken.push(self.at);
        // One wake covers the batch. Never call the task while holding the queue lock.
        if let Some(task) = woken.task.take() {
            drop(woken);
            task.wake();
        }
    }
}

impl<'r> Work<'r> {
    /// Adds `piece`, which the next poll polls once.
    fn push(&mut self, action: Option<usize>, piece: Beside<'r>) {
        let mut queue = self.woken.lock();
        let at = self.free.pop().unwrap_or_else(|| {
            let at = self.pieces.len();
            let woken = Arc::clone(&self.woken);
            queue.queued.push(false);
            self.pieces.push(None);
            self.wakers.push(Waker::from(Arc::new(Place { at, woken })));
            at
        });
        self.pieces[at] = Some((action, piece));
        queue.push(at);
    }

    fn is_empty(&self) -> bool {
        self.free.len() == self.pieces.len()
    }

    /// Whether work from the current attempt of `action` still runs.
    fn pending(&self, action: usize) -> bool {
        self.pieces.iter().flatten().any(|(owner, _)| *owner == Some(action))
    }

    /// Polls each piece that woke since the last poll, and keeps `waker` for the next wake. Each piece that ended moves
    /// into `finished`.
    fn poll(&mut self, waker: &Waker, finished: &mut Vec<Finished>) {
        {
            let mut woken = self.woken.lock();
            if !woken.task.as_ref().is_some_and(|task| task.will_wake(waker)) {
                woken.task = Some(waker.clone());
            }
            std::mem::swap(&mut self.polled, &mut woken.places);
            // A wake during a poll must reach the next batch.
            for &at in &self.polled {
                woken.queued[at] = false;
            }
        }
        for at in self.polled.drain(..) {
            let Some((action, piece)) = &mut self.pieces[at] else {
                continue;
            };
            if let Poll::Ready(done) = piece.as_mut().poll(&mut Context::from_waker(&self.wakers[at])) {
                assert_eq!(*action, done.action());
                finished.push(done);
                self.pieces[at] = None;
                self.free.push(at);
            }
        }
    }
}

impl<'r> Extend<Beside<'r>> for Work<'r> {
    fn extend<I: IntoIterator<Item = Beside<'r>>>(&mut self, pieces: I) {
        for piece in pieces {
            self.push(None, piece);
        }
    }
}

/// What a node of the schedule runs: an action of the plan, or a run unit, which follows the actions.
/// The nodes of a doc request follow the actions too, as a doc request has no run unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Runs {
    Action,
    /// The run unit at this place among the run units.
    Test(usize),
    /// A node of a doc request: a step, the key or the seal of the group, or the decision of the doc directory.
    Doc(doc::Node),
}

/// One action of the schedule.
struct Node {
    runs: Runs,
    phase: Phase,
    /// The actions that need it, and whether each one needs only its metadata.
    dependents: Vec<(usize, bool)>,
    /// Whether its metadata released the actions that need only it, before its end.
    released: bool,
    /// The producers that released it and have not published. It publishes after them.
    ahead: u32,
    /// The peer metadata that released its consumers before this action validates its full result.
    borrowed: Option<(String, B3)>,
    /// A retry waits for full peer results instead of speculating again.
    offer: bool,
    /// The publisher lives only while its run owns the native claim.
    publisher: Weak<store::claim::Publisher>,
    /// Whether this action contributes to the compiled-action count.
    ran: bool,
    /// The weight of the longest path of dependents from it, itself included.
    priority: u64,
    /// Whether the request names its crate.
    root: bool,
    /// How long its process ran.
    duration: u64,
    /// How long its process ran before its metadata was ready, or 0.
    front: u64,
    /// A confirmed OOM raises the next admission weight once. Other process endings leave it unchanged.
    memory: u64,
    oom_retried: bool,
    wait: Option<Wait>,
}

impl Node {
    /// The action that waits for a token.
    fn miss(&self) -> Option<&Miss> {
        match &self.phase {
            Phase::Queued(miss) => Some(miss),
            _ => None,
        }
    }
}

/// One build script owns its package directory until its active run ends.
struct ScriptGroup {
    active: usize,
    waiting: VecDeque<usize>,
}

/// Longest remaining path first, then requested crates, then plan order.
type Rank = (u64, bool, Reverse<usize>);

/// The phases of the actions and run units, and their queues for the lane and tokens.
struct Schedule<'p> {
    nodes: Vec<Node>,
    /// The number of actions of the plan: the index of the first run unit.
    actions: usize,
    /// Whether each run unit starts once its binary links. Else it waits for the next run of the scheduler.
    starts: Vec<bool>,
    /// Whether each run unit lists first: a case of its last recorded run failed.
    first: Vec<bool>,
    /// The actions whose last producer published, with what they kept.
    resumed: Vec<(usize, Parked)>,
    /// Each action that a failure ends after it starts, with the phase that it leaves.
    /// The loop stops its process or removes its output.
    doomed: Vec<(usize, Phase)>,
    lane: VecDeque<Step>,
    /// Only preparation can overlap a new claim or launch. Keep its order without scanning the lane on each turn.
    preparing: BTreeSet<Rank>,
    /// Each action that must run, by priority, then roots first, then plan order.
    queue: BinaryHeap<Rank>,
    /// Each run unit that waits for the preceding list to assign its threads: each one that failed last, then by
    /// priority, then plan order.
    lists: BinaryHeap<(bool, u64, Reverse<usize>)>,
    /// The run unit that lists its cases.
    listing: Option<usize>,
    /// Each action that needs a claim, in the same priority order as the CPU queue.
    claims: BinaryHeap<Rank>,
    /// Full-result checks follow metadata readiness, so upstream checks precede dependent checks.
    completions: VecDeque<usize>,
    /// Actions whose old work must end before they restart.
    retries: Vec<usize>,
    /// Each hot step of a doc rebuild that waits until the base of the doc directory is copied.
    held_docs: Vec<usize>,
    /// The seal of the group of a doc request, while it waits for the end of the decision. So the decision copies the
    /// tree of the group before the seal protects it, and a stop that skips the decision does not skip the seal.
    held_seal: Option<usize>,
    /// The script and target of each run, borrowed from the plan after its compile actions.
    runs: &'p [(Id<Unit>, Id<Unit>)],
    /// Each script with a run in admission, execution, or publication.
    scripts: FastMap<Id<Unit>, ScriptGroup>,
    /// `--fail-fast` saw a failure, so no other action starts.
    stopped: bool,
    /// The node of each shared step of a doc request, in plan order. A failure of one fails the others.
    group: Vec<usize>,
    clock: Instant,
    log: Log,
    /// The place in the log of each node that the log names ([`Exec::logged`]).
    logged: Vec<Option<u32>>,
    feed: Option<Arc<Feed>>,
}

impl<'p> Schedule<'p> {
    /// The production needs of an action or run unit. Exclusive run units also wait for the previous run unit.
    fn needs<'a>(exec: &'a Exec<'_>, index: usize, exclusive: bool) -> Cow<'a, [Need]> {
        match exec.runs(index) {
            Runs::Test(test) => {
                let mut needs = Cow::Borrowed(exec.scheduled[test].needs.as_slice());
                if test > 0 && exclusive {
                    let action = u32::try_from(index - 1).unwrap_or(u32::MAX);
                    needs.to_mut().push(Need {
                        action,
                        artifact: Artifact::Run,
                    });
                }
                needs
            }
            Runs::Action => {
                let mut needs = Cow::Borrowed(exec.dependencies.get(index));
                if let Some(library) = exec.test_library(index) {
                    for need in needs.to_mut() {
                        if need.action as usize == library && need.artifact == Artifact::Library {
                            need.artifact = Artifact::Metadata;
                        }
                    }
                }
                needs
            }
            Runs::Doc(node) => Cow::Owned(doc::needs(exec, node)),
        }
    }

    /// The schedule of `exec`, with the weights of `weights`, recorded when `recorded` holds. An action that has a
    /// result is done, an action that `wanted` does not hold never starts, and a run unit starts only where `starts`
    /// holds. `earlier` is the log of an earlier run of the scheduler in this operation, which this run goes on.
    fn new(
        (exec, cx): (&Exec<'p>, &mut Cx<'_>),
        ((weights, fronts, failed), recorded): (Weights<'_>, bool),
        (feed, earlier): (Option<Arc<Feed>>, Option<(Log, Instant)>),
        (starts, exclusive, wanted): (Vec<bool>, bool, Option<&[bool]>),
        logged: Vec<Option<u32>>,
    ) -> Result<Self, Diagnostic> {
        let actions = exec.lowering.len();
        let count = exec.nodes();
        let mut dependents = vec![Vec::new(); count];
        let mut waiting = Vec::with_capacity(count);
        let (mut log, clock) = earlier.unwrap_or_else(|| {
            let log = Log {
                operation: exec.shared.id.clone(),
                generation: 1,
                tokens: u32::try_from(exec.jobs).unwrap_or(u32::MAX),
                tests: u32::try_from(exec.scheduled.len()).unwrap_or(u32::MAX),
                ..Log::default()
            };
            (log, Instant::now())
        });
        let goes_on = !log.actions.is_empty();
        let names = exec.names.read();
        let mut named: FastMap<String, u32> = (log.names.iter().enumerate())
            .filter(|_| !goes_on)
            .map(|(at, name)| (name.clone(), u32::try_from(at).unwrap_or(u32::MAX)))
            .collect();
        let mut entries: Vec<(&str, Vec<u32>)> = Vec::new();
        for index in 0..count {
            let needs = Self::needs(exec, index, exclusive);
            let mut open = 0;
            for need in needs.iter() {
                if exec.done.get(need.action as usize).is_none_or(Option::is_none) {
                    open += 1;
                    // No producer wakes an action that does not run.
                    if wants(wanted, index) {
                        dependents[need.action as usize].push((index, need.artifact == Artifact::Metadata));
                    }
                }
            }
            waiting.push(open);
            if !goes_on
                && logged[index].is_some()
                && let Some(krate) = krate(exec, &names, index)
            {
                let needs = needs.iter().filter_map(|need| logged[need.action as usize]);
                entries.push((krate, needs.collect()));
            }
        }
        for (krate, needs) in entries {
            let name = *named.entry(krate.to_owned()).or_insert_with(|| {
                log.names.push(krate.to_owned());
                u32::try_from(log.names.len() - 1).unwrap_or(u32::MAX)
            });
            log.actions.push(Action { name, needs });
        }
        drop(names);
        if let Some(feed) = &feed {
            feed.header.get_or_init(|| Header {
                operation: log.operation.clone(),
                generation: log.generation,
                crates: (log.actions.iter())
                    .map(|action| log.names[action.name as usize].clone())
                    .collect(),
                weights: recorded.then(|| {
                    (weights.iter().zip(&logged))
                        .filter_map(|(&weight, place)| place.map(|_| weight))
                        .collect()
                }),
                root: feed.workspace.get().cloned().unwrap_or_else(|| exec.root.clone()),
                store: exec.store.root().to_path_buf(),
            });
        }
        let mut priority = priorities(weights, fronts, &dependents).map_err(|cycle| {
            let names = exec.names.read();
            let crates: Vec<_> = cycle
                .into_iter()
                .map(|i| krate(exec, &names, i).unwrap_or("rustdoc"))
                .collect();
            Diagnostic::error("SR4002", format!("the actions of {} form a cycle", crates.join(" → ")))
        })?;
        // Keep ready fixture work ahead of independent compiles when a test needs it.
        if !exec.built && exec.scheduled.iter().any(|run| !run.fixtures.is_empty()) {
            let fixtures = exec.units.needed(
                exec.scheduled
                    .iter()
                    .flat_map(|run| run.fixtures.iter().map(|(_, file)| file.unit)),
            );
            let longest = priority.iter().copied().max().unwrap_or_default();
            for (index, score) in priority[..actions].iter_mut().enumerate() {
                if Id::from_index(exec.lowering.unit(index).0).is_some_and(|unit| fixtures.contains(unit)) {
                    *score = score.saturating_add(longest);
                }
            }
        }
        let roots = exec.units.root_set();
        let nodes = (dependents.into_iter().zip(waiting).zip(priority).enumerate())
            .map(|(index, ((dependents, needs), priority))| {
                let runs = exec.runs(index);
                let root = match runs {
                    Runs::Test(_) => true,
                    Runs::Action => {
                        let (unit, run) = exec.lowering.unit(index);
                        !run && Id::from_index(unit).is_some_and(|unit| roots.contains(unit))
                    }
                    Runs::Doc(_) => false,
                };
                let done = runs == Runs::Action && exec.done[index].is_some() && !exec.again.contains_key(&index);
                Node {
                    runs,
                    phase: if done { Phase::Done } else { Phase::Waiting(needs) },
                    dependents,
                    released: false,
                    ahead: 0,
                    borrowed: None,
                    offer: true,
                    publisher: Weak::new(),
                    ran: false,
                    priority,
                    root,
                    duration: 0,
                    front: 0,
                    memory: 0,
                    oom_retried: false,
                    wait: None,
                }
            })
            .collect();
        let mut schedule = Self {
            nodes,
            actions,
            starts,
            first: failed.to_vec(),
            resumed: Vec::new(),
            doomed: Vec::new(),
            lane: VecDeque::new(),
            preparing: BTreeSet::new(),
            queue: BinaryHeap::new(),
            lists: BinaryHeap::new(),
            listing: None,
            claims: BinaryHeap::new(),
            completions: VecDeque::new(),
            retries: Vec::new(),
            held_docs: Vec::new(),
            held_seal: None,
            runs: &exec.lowering.runs,
            scripts: FastMap::default(),
            stopped: false,
            group: (exec.docs.as_ref())
                .map_or_else(Vec::new, |docs| docs.shared().iter().map(|&at| actions + at).collect()),
            clock,
            log,
            logged,
            feed,
        };
        // The log announces each action, so each action that took its result before the build ends now. The
        // log of an earlier run already ends each of its actions.
        for index in (0..actions).filter(|&index| !goes_on && exec.done[index].is_some()) {
            exec.flush_diagnostics(cx, index);
            schedule.event(index, Kind::End(End::Reused, 0));
        }
        for index in 0..count {
            if matches!(schedule.nodes[index].phase, Phase::Waiting(0)) && wants(wanted, index) {
                schedule.start(index);
            }
        }
        Ok(schedule)
    }

    /// Makes `index` ready: an action waits for the lane, which keys it, and a run unit waits for a token. A run unit
    /// that this run does not start waits.
    fn start(&mut self, index: usize) {
        let step = match self.nodes[index].runs {
            Runs::Test(test) => {
                if self.starts[test] {
                    self.nodes[index].phase = Phase::Due;
                    self.enqueue(index);
                }
                return;
            }
            Runs::Action => Step::Prepare(index, None),
            Runs::Doc(node) => Step::Doc(index, doc::Work::Ready(node)),
        };
        self.prepare(step);
    }

    fn rank(&self, index: usize) -> Rank {
        let node = &self.nodes[index];
        (node.priority, node.root, Reverse(index))
    }

    fn prepare(&mut self, step: Step) {
        let index = step.action();
        if matches!(step, Step::Prepare(..)) {
            self.preparing.insert(self.rank(index));
        }
        self.nodes[index].phase = Phase::Keying;
        self.event(index, Kind::Wait(Wait::Lane));
        self.lane.push_back(step);
    }

    fn next_step(&mut self) -> Option<Step> {
        let step = self.lane.pop_front()?;
        if let Step::Prepare(index, _) = step {
            self.preparing.remove(&self.rank(index));
        }
        Some(step)
    }

    /// A step that can publish, reject or cancel work must run first. An action being keyed competes by rank.
    fn precedes_lane(&self, index: usize) -> bool {
        self.preparing.len() == self.lane.len() && self.preparing.last().is_none_or(|key| self.rank(index) > *key)
    }

    /// Records the event `kind` of node `index`. A node that the log does not name has no event.
    fn event(&mut self, index: usize, kind: Kind) {
        let Some(action) = self.logged[index] else {
            return;
        };
        match kind {
            Kind::Wait(reason) => {
                if self.nodes[index].wait == Some(reason) {
                    return;
                }
                self.nodes[index].wait = Some(reason);
            }
            Kind::Start | Kind::End(..) => self.nodes[index].wait = None,
            Kind::Metadata => {}
        }
        let event = Event {
            at: rt::elapsed(self.clock),
            action,
            kind,
        };
        self.log.events.push(event);
        if let Some(feed) = &self.feed {
            feed.push(event);
        }
    }

    /// `full`, with the crate of each action that a stop now skips: each whose process has not started, as it waits for
    /// its needs, its lane, a claim, or a token. A run unit that this run does not start is not one of them.
    fn skipped(&self, full: Diagnostic) -> Diagnostic {
        let mut crates: Vec<&str> = Vec::new();
        for (node, &place) in self.nodes.iter().zip(&self.logged) {
            let Some(place) = place else {
                continue;
            };
            let runs = matches!(
                node.phase,
                Phase::Running { .. }
                    | Phase::Observing
                    | Phase::Sealing
                    | Phase::Parked(_)
                    | Phase::Publishing
                    | Phase::Done
                    | Phase::Failed
                    | Phase::Resetting
            );
            let unstarted = matches!(node.runs, Runs::Test(test) if !self.starts[test]);
            let name = self.log.name(place);
            if !runs && !unstarted && !crates.contains(&name) {
                crates.push(name);
            }
        }
        let skipped = crate::cli::term::count(crates.len(), "crate");
        full.note(format!(
            "the build starts no more actions · it skips {skipped} ({})",
            crates.join(", ")
        ))
    }

    /// Whether `index` started and has no result yet.
    fn started(&self, index: usize) -> bool {
        !matches!(
            self.nodes[index].phase,
            Phase::Waiting(_) | Phase::Done | Phase::Failed | Phase::Resetting
        )
    }

    fn failed(&self, index: usize) -> bool {
        matches!(self.nodes[index].phase, Phase::Failed)
    }

    /// Whether `index` is a run unit.
    fn tests(&self, index: usize) -> bool {
        matches!(self.nodes[index].runs, Runs::Test(_))
    }

    /// Whether the current attempt has no further result to keep.
    fn aborted(&self, index: usize) -> bool {
        matches!(self.nodes[index].phase, Phase::Failed | Phase::Resetting)
    }

    /// Queues the run of `index`, which waits for a token. Runs of one build script wait for earlier runs. Each can
    /// write its package directory, so they never overlap. A `cc` compile of MSVC writes its object there.
    fn enqueue(&mut self, index: usize) {
        let wait = if matches!(self.nodes[index].phase, Phase::Unclaimed(_)) {
            Wait::Claim
        } else {
            Wait::Token
        };
        self.event(index, Kind::Wait(wait));
        if let Some(script) = self.script(index) {
            let group = self.scripts.entry(script).or_insert_with(|| ScriptGroup {
                active: index,
                waiting: VecDeque::new(),
            });
            if group.active != index {
                group.waiting.push_back(index);
                return;
            }
        }
        self.ready(index);
    }

    /// Queues `index` for its next admission: a claim or a CPU token.
    fn ready(&mut self, index: usize) {
        let node = &self.nodes[index];
        let key = self.rank(index);
        match (&node.phase, node.runs) {
            (Phase::Unclaimed(_), _) => self.claims.push(key),
            (Phase::Due, Runs::Test(test)) => self.lists.push((self.first[test], node.priority, Reverse(index))),
            _ => self.queue.push(key),
        }
    }

    /// The next run unit that lists its cases, once the lane is empty, so that each run unit that the lane makes ready
    /// competes for it. One run unit lists at a time.
    fn next_list(&mut self) -> Option<usize> {
        if self.listing.is_none() && self.lane.is_empty() {
            self.listing = self.lists.pop().map(|(.., Reverse(index))| index);
            return self.listing;
        }
        None
    }

    /// Starts the process clock once. An entirely reused run reaches this point when its input checks finish.
    fn test_start(&mut self, index: usize) {
        if let Phase::Running { started, .. } = &mut self.nodes[index].phase
            && started.is_none()
        {
            *started = Some(Instant::now());
            self.event(index, Kind::Start);
        }
    }

    /// Releases the next list after `index` assigns its threads or fails to list.
    fn listed(&mut self, index: usize) {
        self.listing.take_if(|listing| *listing == index);
    }

    fn script(&self, index: usize) -> Option<Id<Unit>> {
        let run = index.checked_sub(self.actions - self.runs.len())?;
        self.runs.get(run).map(|&(script, _)| script)
    }

    /// Transfers ownership to the first live waiter. A cancelled waiter leaves with its place in the queue.
    fn follow(&mut self, index: usize) {
        let Some(script) = self.script(index) else { return };
        let Some(group) = self.scripts.get_mut(&script) else {
            return;
        };
        if group.active != index {
            return;
        }
        while let Some(next) = group.waiting.pop_front() {
            if matches!(self.nodes[next].phase, Phase::Unclaimed(_) | Phase::Queued(_)) {
                group.active = next;
                self.ready(next);
                return;
            }
        }
        self.scripts.remove(&script);
    }

    /// Queues a keyed action. An action that needs a trace fails when the build has no tracer for it
    /// ([`Tracing::Failed`]).
    fn queue_action(&mut self, exec: &Exec<'_>, index: usize) {
        match (&exec.tracer, exec.needs_trace(index)) {
            (Tracing::Failed, true) => self.fail(index, End::Failed),
            _ => self.enqueue(index),
        }
    }

    /// Takes the run of the queued action `index`, whose process runs from now.
    fn run(&mut self, index: usize) -> Option<Miss> {
        let phase = &mut self.nodes[index].phase;
        match std::mem::replace(phase, Phase::running(Some(Instant::now()))) {
            Phase::Queued(miss) => Some(*miss),
            other => {
                *phase = other;
                None
            }
        }
    }

    /// Takes the duration and front-end time, diagnostics, and artifacts of the process of `index` when it ends.
    /// The action then observes its run.
    fn ended(&mut self, index: usize) -> ((u64, u64), Emitted) {
        let node = &mut self.nodes[index];
        match std::mem::replace(&mut node.phase, Phase::Observing) {
            Phase::Running { started, emitted } => {
                node.duration = started.map_or(0, rt::elapsed);
                ((node.duration, node.front), emitted)
            }
            other => {
                node.phase = other;
                ((node.duration, node.front), Emitted::default())
            }
        }
    }

    /// Checks provisional metadata against the full result before any consumer can publish.
    fn validate(&mut self, exec: &mut Exec<'_>, index: usize, done: &Done) {
        let Some(expected) = self.nodes[index].borrowed.take() else {
            return;
        };
        exec.closures.borrow_mut()[index] = [None; 2];
        exec.sizes.borrow_mut()[index] = [None; 2];
        let descendants = self.descendants(index);
        for &after in descendants.iter().skip(1) {
            if let Some(count) = exec.speculative.get_mut(after) {
                *count = count.saturating_sub(1);
            }
        }
        let metadata = done.artifacts.iter().find(|(name, _)| name.ends_with(".rmeta"));
        exec.released[index] = metadata.map(|(name, digest)| Released {
            dir: done.dir.clone(),
            name: name.clone(),
            digest: *digest,
        });
        if metadata == Some(&expected) {
            return;
        }
        self.reset(descendants.into_iter().skip(1));
    }

    /// Ends unpublished work before its subgraph restarts. Each caller selects the nodes whose inputs no longer hold.
    fn reset(&mut self, actions: impl Iterator<Item = usize>) {
        for after in actions {
            if matches!(self.nodes[after].phase, Phase::Done | Phase::Failed | Phase::Resetting) {
                continue;
            }
            let started = self.started(after);
            let left = std::mem::replace(&mut self.nodes[after].phase, Phase::Resetting);
            if started {
                self.doomed.push((after, left));
            }
            self.retries.push(after);
        }
        self.retries.sort_unstable();
        self.lane
            .retain(|step| self.retries.binary_search(&step.action()).is_err());
        self.resumed
            .retain(|(after, _)| self.retries.binary_search(after).is_err());
    }

    /// Restarts a changed metadata subgraph only after each piece of its old work ends.
    fn restart(
        &mut self,
        exec: &mut Exec<'_>,
        work: &Work<'_>,
        stops: &[Stop],
        exclusive: bool,
        wanted: Option<&[bool]>,
    ) -> Vec<usize> {
        if self.retries.is_empty() || self.retries.iter().any(|&index| work.pending(index)) {
            return Vec::new();
        }
        let mut retries = std::mem::take(&mut self.retries);
        retries.retain(|&index| matches!(self.nodes[index].phase, Phase::Resetting));
        for group in self.scripts.values_mut() {
            group
                .waiting
                .retain(|&index| !matches!(self.nodes[index].phase, Phase::Resetting | Phase::Failed));
        }
        for node in &mut self.nodes {
            node.dependents
                .retain(|(after, _)| retries.binary_search(after).is_err());
        }
        for &index in &retries {
            if !matches!(self.nodes[index].phase, Phase::Resetting) {
                continue;
            }
            self.follow(index);
            stops[index].reset();
            let node = &mut self.nodes[index];
            node.phase = Phase::Waiting(0);
            node.released = false;
            node.ahead = 0;
            node.borrowed = None;
            node.offer = false;
            node.publisher = Weak::new();
            node.duration = 0;
            node.front = 0;
            // The saved result of a second run stays the input of each consumer.
            if node.runs == Runs::Action && !exec.again.contains_key(&index) {
                exec.done[index] = None;
                exec.released[index] = None;
                exec.closures.borrow_mut()[index] = [None; 2];
                exec.sizes.borrow_mut()[index] = [None; 2];
                exec.test_metadata.remove(&index);
                exec.bases.remove(&index);
                exec.rejected.remove(&index);
                exec.deferred.borrow_mut().remove(&index);
                let identity = exec.identity(index);
                exec.impure.remove(&identity);
            }
        }
        let mut failed = Vec::new();
        for &index in &retries {
            if !matches!(self.nodes[index].phase, Phase::Waiting(_)) {
                continue;
            }
            let mut waiting = 0;
            let mut ahead = 0;
            for need in Self::needs(exec, index, exclusive).iter() {
                let producer = need.action as usize;
                if matches!(self.nodes[producer].phase, Phase::Done) {
                    continue;
                }
                if self.failed(producer) {
                    failed.push(index);
                    continue;
                }
                let metadata = need.artifact == Artifact::Metadata;
                if metadata && self.nodes[producer].released && exec.released[producer].is_some() {
                    ahead += 1;
                } else {
                    waiting += 1;
                }
                self.nodes[producer].dependents.push((index, metadata));
            }
            self.nodes[index].ahead = ahead;
            self.nodes[index].phase = Phase::Waiting(waiting);
        }
        exec.speculative.fill(0);
        for index in 0..self.actions {
            if self.nodes[index].borrowed.is_some() {
                for after in self.descendants(index).into_iter().skip(1) {
                    if let Some(count) = exec.speculative.get_mut(after) {
                        *count += 1;
                    }
                }
            }
        }
        for index in failed {
            self.fail(index, End::Skipped);
        }
        for &index in &retries {
            if matches!(self.nodes[index].phase, Phase::Waiting(0)) && wants(wanted, index) {
                self.start(index);
            }
        }
        retries
    }

    /// Keeps a speculative failure until its producers validate. Other failures commit in the same owner.
    fn failure(&mut self, index: usize, failure: PendingFailure, speculative: bool) {
        if speculative && self.nodes[index].ahead != 0 {
            self.park(index, Parked::Failed(failure));
        } else {
            self.resumed.push((index, Parked::Failed(failure)));
        }
    }

    /// Starts each action that needs only the metadata of `index`, which released it.
    /// Each one publishes after `index`.
    fn release(&mut self, index: usize) {
        self.nodes[index].released = true;
        for at in 0..self.nodes[index].dependents.len() {
            let (next, metadata) = self.nodes[index].dependents[at];
            let node = &mut self.nodes[next];
            if metadata && let Phase::Waiting(needs) = &mut node.phase {
                *needs -= 1;
                node.ahead += 1;
                if *needs == 0 {
                    self.start(next);
                }
            }
        }
    }

    /// Records the result of `index` (`end`), and starts each dependent that needs nothing more. A dependent that
    /// `index` released and that waits for nothing else now takes what it kept.
    fn done(&mut self, index: usize, end: End) {
        self.event(index, Kind::End(end, self.nodes[index].duration));
        self.nodes[index].phase = Phase::Done;
        self.follow(index);
        let released = self.nodes[index].released;
        for (next, metadata) in std::mem::take(&mut self.nodes[index].dependents) {
            let node = &mut self.nodes[next];
            if matches!(node.phase, Phase::Failed) {
                continue;
            }
            if metadata && released {
                node.ahead -= 1;
                if node.ahead == 0
                    && let Phase::Parked(_) = node.phase
                    && let Phase::Parked(parked) = std::mem::replace(&mut node.phase, Phase::Publishing)
                {
                    self.resumed.push((next, parked));
                }
            } else if let Phase::Waiting(needs) = &mut node.phase {
                *needs -= 1;
                if *needs == 0 {
                    self.start(next);
                }
            }
        }
    }

    /// Waits for the producers that released `index`, with what it keeps.
    fn park(&mut self, index: usize, parked: Parked) {
        self.event(index, Kind::Wait(Wait::Producer));
        self.nodes[index].phase = Phase::Parked(parked);
    }

    /// Each node reached from `index`, with each node once.
    fn descendants(&self, index: usize) -> Vec<usize> {
        let mut reached = vec![false; self.nodes.len()];
        let mut pending = vec![index];
        let mut nodes = Vec::new();
        while let Some(index) = pending.pop() {
            if std::mem::replace(&mut reached[index], true) {
                continue;
            }
            nodes.push(index);
            pending.extend(self.nodes[index].dependents.iter().map(|&(after, _)| after));
        }
        nodes
    }

    /// Fails `index` (`end`), and skips each action that needs it, through each path. A shared step of a doc request
    /// that fails fails its group, and each other shared step that has not ended. Each started action leaves its phase
    /// to the loop, which stops its process or removes its output.
    fn fail(&mut self, index: usize, end: End) {
        let mut failed = self.descendants(index);
        if failed.iter().any(|next| self.group.binary_search(next).is_ok()) {
            let rest: Vec<usize> = (self.group.iter().copied())
                .filter(|step| !failed.contains(step))
                .filter(|&step| !matches!(self.nodes[step].phase, Phase::Done | Phase::Failed))
                .collect();
            for step in rest {
                failed.extend(self.descendants(step));
            }
        }
        for next in failed {
            let end = if next == index { end } else { End::Skipped };
            if self.failed(next) {
                continue;
            }
            let started = self.started(next);
            self.event(next, Kind::End(end, self.nodes[next].duration));
            let left = std::mem::replace(&mut self.nodes[next].phase, Phase::Failed);
            if started {
                self.doomed.push((next, left));
            }
            self.nodes[next].dependents.clear();
        }
    }

    /// Fails each queued action, each that waits behind a run of its build script, and each hot doc step that waits
    /// for the base, for `--fail-fast`.
    fn stop(&mut self) {
        self.stopped = true;
        while let Some(index) = self
            .queue
            .pop()
            .or_else(|| self.claims.pop())
            .map(|(_, _, Reverse(index))| index)
        {
            self.fail(index, End::Skipped);
        }
        for index in std::mem::take(&mut self.held_docs) {
            self.fail(index, End::Skipped);
        }
        while let Some(index) = self.completions.pop_front() {
            self.fail(index, End::Skipped);
        }
        let claiming: Vec<usize> = self
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| {
                matches!(
                    node.phase,
                    Phase::Unclaimed(_)
                        | Phase::Queued(_)
                        | Phase::Claiming(_)
                        | Phase::Checking(_)
                        | Phase::Inspecting
                )
                .then_some(index)
            })
            .collect();
        for index in claiming {
            self.fail(index, End::Skipped);
        }
    }
}

/// The output directory of each node that has one, until the job that records it takes it ([`Unpublished::keep`]), and
/// the paying owner of each run. Each entry names one node that writes its directory. When a build drops before its end,
/// each directory goes after native cleanup of each run that writes it.
pub(super) struct Unpublished {
    store: Store,
    dirs: Vec<Option<String>>,
    paid: Vec<Option<Paid>>,
    /// The root, which waits for the removals that start when the scheduler drops.
    runtime: rt::Context,
}

impl Unpublished {
    /// Keeps the directory `dir`, whichever nodes hold it. A record can name it, or an unconfirmed process can write it.
    pub(super) fn keep(&mut self, dir: &str) {
        for held in &mut self.dirs {
            held.take_if(|held| held == dir);
        }
    }

    /// Removes the output directory of node `index`, when it has one that did not publish, and no other node holds it.
    /// So a directory that several nodes write goes with the last of them.
    fn discard<'r>(&mut self, runtime: &'r rt::Context, index: usize) -> Option<Beside<'r>> {
        let dir = self.dirs[index].take()?;
        if self.dirs.iter().any(|held| held.as_ref() == Some(&dir)) {
            return None;
        }
        let store = self.store.clone();
        Some(Box::pin(async move {
            runtime.blocking(0, move || store.remove_out(&dir)).await;
            Finished::Removed
        }))
    }

    /// As [`Unpublished::discard`], once the token of the run of node `index` went. While unconfirmed native cleanup
    /// retains its paying owner, the directory stays for each node that holds it, so no successor reuses its name. Store
    /// GC removes it later.
    fn release<'r>(&mut self, runtime: &'r rt::Context, index: usize) -> Option<Beside<'r>> {
        if self.paid[index].as_ref().is_some_and(Paid::retained) {
            let dir = self.dirs[index].take()?;
            self.keep(&dir);
        }
        self.discard(runtime, index)
    }
}

impl Drop for Unpublished {
    /// Removes each directory once native cleanup releases each owner that paid for a run that writes it. Each entry of
    /// a directory names one such run. A directory whose cleanup stays unconfirmed for one second stays for store GC.
    fn drop(&mut self) {
        let mut left: FastMap<String, Vec<Paid>> = FastMap::default();
        for (dir, paid) in self.dirs.iter_mut().zip(&mut self.paid) {
            if let Some(dir) = dir.take() {
                left.entry(dir).or_default().extend(paid.take());
            }
        }
        if left.is_empty() {
            return;
        }
        let store = self.store.clone();
        self.runtime.detach(move || {
            for _ in 0..100 {
                left.retain(|dir, owners| {
                    let kept = owners.iter().any(Paid::retained);
                    if !kept {
                        store.remove_out(dir);
                    }
                    kept
                });
                if left.is_empty() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
    }
}

/// SR5020 when the filesystem of `store` has fewer free bytes than its floor, a quarter of `store-free` of `budget`.
fn short(store: &store::Store, budget: crate::store::Budgets) -> Option<Diagnostic> {
    let (filesystem, left) = crate::sys::fs::free(store.root()).ok()?;
    let floor = budget.free(filesystem) / 4;
    (left < floor).then(|| super::full(("store", store.root()), left, floor))
}

/// Runs each action of `exec` that `wanted` holds, each action when `None`, with the weights of `weights`. `wanted`
/// holds each action that an action of it needs. Returns the coded errors. A failed compile names its crate in the
/// `Report`, and each action without a result keeps `None`.
///
/// The loop awaits only through [`drive`] and [`wait`], which poll each piece of work beside the lane that woke.
/// Unpolled work can hold a slot granted by a fair semaphore. A step that waits for that slot would then wait
/// forever.
pub(super) async fn run(
    exec: &mut Exec<'_>,
    cx: &mut Cx<'_>,
    weights: Weights<'_>,
    (recorded, wanted): (bool, Option<&[bool]>),
) -> Vec<Diagnostic> {
    let runtime = cx.runtime();
    // The build runs work, so it marks itself once, until its command writes its log.
    let logs = cx
        .lent::<Report>()
        .and_then(|report| report.logs.clone().filter(|_| report.mark.is_none()));
    if let Some(dir) = logs {
        let operation = Arc::clone(&exec.shared);
        let mark = runtime.blocking(0, move || super::Mark::start(&dir, &operation)).await;
        if let Some(report) = cx.lent::<Report>() {
            report.mark = Some(mark);
        }
    }
    let fail_fast = cx.lent::<Report>().is_some_and(|report| report.fail_fast);
    let floor = Floor {
        budget: cx.lent::<Report>().and_then(|report| report.budget),
        room: cx.lent::<Report>().and_then(|report| report.room.clone()),
        floored: false,
        waiting: false,
        spent: false,
        asked: None,
    };
    let feed = cx.lent::<Report>().and_then(|report| report.feed.clone());
    // A run of the scheduler after another in the operation goes on with its log, which names the same nodes.
    let (count, logged) = (exec.nodes(), exec.logged(wanted));
    let logs = logged.iter().flatten().count();
    let earlier = cx.lent::<Report>().and_then(|report| {
        let started = report.started.filter(|_| report.log.actions.len() == logs)?;
        Some((std::mem::take(&mut report.log), started))
    });
    // A run unit starts once its binary and each binary that its tests run link. One that ran
    // in the build does not run again. One of the exclusive class runs only after the build.
    let tests = cx.lent::<Report>().and_then(|report| report.tests.as_ref());
    let ran = |test: usize| tests.is_some_and(|tests| tests.ran.iter().any(|&(unit, _)| unit == test));
    let exclusive = tests.is_some_and(|tests| tests.class == Class::Exclusive);
    let starts: Vec<bool> = (0..exec.scheduled.len())
        .map(|test| {
            // The affected comparison needs the original linked binary before it can admit its replacement.
            let compare = tests.is_some_and(|tests| !tests.case_files.is_empty())
                && exec.tests[test].harness(exec.units) == runner::Harness::Ui;
            !ran(test) && (exec.built || (!exclusive && !compare))
        })
        .collect();
    let starting = starts.contains(&true);
    // A run unit places its binary in the output directory, so it can make that directory, which is a write of the run.
    if starting {
        for target in [exec.project.out_of(&exec.root), exec.project.out()] {
            if let Err(errors) = cx.wrote(&target) {
                return errors;
            }
        }
    }
    // A run unit writes its output into the operation, which no action may begin.
    if starting && exec.operation.is_none() {
        let shared = Arc::clone(&exec.shared);
        match runtime.blocking(0, move || shared.operation()).await {
            Ok(operation) => exec.operation = Some(operation),
            Err(error) => return vec![store_error(&error)],
        }
    }
    let schedule = match Schedule::new(
        (exec, cx),
        (weights, recorded),
        (feed, earlier),
        (starts, exclusive, wanted),
        logged,
    ) {
        Ok(schedule) => schedule,
        Err(error) => return vec![error],
    };
    // Whether an action of the plan needs a trace (`Exec::traced`). A run unit that starts takes the tracer for the
    // reuse of its cases, also when no action needs it. With no tracer, its cases run with no trace.
    let needed = exec.candidate.is_some()
        || !exec.lowering.steps.is_empty()
        || (0..exec.lowering.len()).any(|index| exec.lowering.processes(exec.units, &exec.names.read(), index));
    let tracing = needed || starting || crate::sys::tracer::traced();
    let unpublished = Unpublished {
        store: exec.store.clone(),
        dirs: vec![None; count],
        paid: vec![None; count],
        runtime: runtime.clone(),
    };
    let mut errors = Vec::new();
    // A build that traces takes its tracer before its first action: the library in the store, or else its write. So
    // no action waits for it. A build with no tracer reports why once, and each action that needs a trace fails.
    if tracing && matches!(exec.tracer, Tracing::Unneeded) {
        exec.tracer = match TRACED {
            true => match exec.take_tracer(runtime).await {
                Ok(tracer) => Tracing::Ready(Some(Arc::new(tracer))),
                Err(failure) if needed => {
                    errors.extend(failure);
                    Tracing::Failed
                }
                // Only the outer run asks for the trace. Its tracer enters each process of the build itself, or keeps a
                // gap for a process that it cannot enter. The build runs each action as with no outer run, so the
                // failure is no error of the build.
                Err(_) => Tracing::Ready(None),
            },
            false => Tracing::Ready(None),
        };
    }
    let shared = Shared {
        heard: Heard::default(),
        dispatch: runtime.tokens().owns_test_quota().then(runner::Dispatch::default),
        admission: RefCell::new(Vec::new()),
        alternatives: RefCell::default(),
        offered: tokio::sync::Notify::new(),
        listed: RefCell::default(),
        requests: reuse::Requests::default(),
        stops: (0..count).map(|_| Stop::default()).collect(),
        claims: rt::Claims::new(exec.jobs),
        completions: rt::Claims::new(1),
        cap: runner::cap(cx, exec.jobs),
    };
    let turn = Turn {
        serving: None,
        token_for: None,
        granted: None,
        token: None,
        finished: Vec::new(),
        preparing_metadata: FastMap::default(),
        script_environment: None,
        beside: Work::default(),
        grants: VecDeque::new(),
        errors,
        unpublished,
        schedule,
        exec,
        cx,
        runtime,
        shared: &shared,
        floor,
        memory_wait: false,
        backfilled: false,
        fail_fast,
        exclusive,
        wanted,
    };
    turn.run().await
}

/// What the work beside the lane of [`run`] borrows. It outlives each piece of that work.
struct Shared {
    heard: Heard,
    dispatch: Option<runner::Dispatch>,
    /// Why each admission request waits.
    admission: RefCell<Vec<(usize, Option<crate::format::admission::Wait>)>>,
    /// Alternatives for the current CPU place, in the order of the ready queue.
    alternatives: RefCell<Vec<(usize, Choice)>>,
    offered: tokio::sync::Notify,
    /// Each run unit that listed its cases and asks for the tokens of their run.
    listed: RefCell<Vec<runner::Ready>>,
    /// Each request of a run unit for the tracer of its cases, which the build took before its first action.
    requests: reuse::Requests,
    /// Whether the process of each action must stop, because an action that it needs failed.
    stops: Vec<Stop>,
    /// The helpers of the claim waits and of the completion waits.
    claims: rt::Claims,
    completions: rt::Claims,
    /// `--test-threads` or `RUST_TEST_THREADS` caps the tokens of the test runs.
    cap: Option<(usize, Arc<tokio::sync::Semaphore>)>,
}

/// The floor of the filesystem of the store. Below it, the build waits while the evictor frees room, and else starts no
/// more actions.
struct Floor {
    budget: Option<crate::store::Budgets>,
    room: Option<Arc<super::Room>>,
    /// Whether the floor stopped the build.
    floored: bool,
    /// Whether the build waits for a pass of the evictor.
    waiting: bool,
    /// Whether a pass freed nothing, and either nothing is left or the wait passed its bound.
    spent: bool,
    /// When the build first asked for room since the filesystem last had it, and what the last pass did.
    asked: Option<(Instant, Option<store::Evicted>)>,
}

/// The state of the loop of [`run`]. Each turn takes a step of the lane, then each class of event in order. Fields drop
/// in order, so the work beside the lane, which kills each process tree, drops before the output directories that it
/// writes.
struct Turn<'x, 'e, 'c, 'r> {
    /// The jobserver of the operation, which the first run serves.
    serving: Option<rt::Serving<'r>>,
    /// The node of the admission request, the request, and its grant.
    token_for: Option<usize>,
    granted: Option<io::Result<Acquired>>,
    token: Option<Admission<'r>>,
    finished: Vec<Finished>,
    /// The file worker protects each announced metadata file before its producer can seal the output directory.
    preparing_metadata: FastMap<usize, Option<(Miss, Ran)>>,
    /// All script claims in one schedule use the same inherited environment.
    script_environment: Option<B3>,
    beside: Work<'r>,
    /// Each listed run unit that waits for the tokens of its cases, in the order of its request.
    grants: VecDeque<Waiting>,
    errors: Vec<Diagnostic>,
    unpublished: Unpublished,
    schedule: Schedule<'e>,
    exec: &'x mut Exec<'e>,
    cx: &'x mut Cx<'c>,
    runtime: &'r rt::Context,
    shared: &'r Shared,
    floor: Floor,
    /// Whether the admission request of the head waits for memory, and whether other ready actions joined it.
    memory_wait: bool,
    backfilled: bool,
    fail_fast: bool,
    exclusive: bool,
    wanted: Option<&'x [bool]>,
}

impl<'r> Turn<'_, '_, '_, 'r> {
    /// Runs turns until no work is left. Returns the coded errors.
    async fn run(mut self) -> Vec<Diagnostic> {
        loop {
            if let Some(step) = self.schedule.next_step()
                && self.step(step).await.is_break()
            {
                continue;
            }
            self.heard().await;
            if !self.schedule.stopped && process::detached() {
                self.schedule.stop();
                for (index, node) in self.schedule.nodes.iter().enumerate() {
                    if matches!(node.phase, Phase::Running { .. }) && self.schedule.script(index).is_none() {
                        self.shared.stops[index].set();
                    }
                }
            }
            if self.fail_fast && self.cx.lent::<Report>().is_some_and(|report| !report.failed.is_empty()) {
                self.schedule.stop();
            }
            self.requested();
            let mut finished = std::mem::take(&mut self.finished);
            for work in finished.drain(..) {
                self.finished(work).await;
            }
            self.finished = finished;
            self.resumed();
            self.doomed();
            self.claim();
            self.notices();
            if self.granted().is_break() || self.serve().is_break() || self.list().is_break() {
                continue;
            }
            self.request();
            self.backfill();
            self.held_docs();
            if let Some(seal) = self.schedule.held_seal
                && self.decided()
            {
                self.schedule.held_seal = None;
                self.schedule.start(seal);
            }
            if !self.schedule.lane.is_empty() || self.granted.is_some() {
                continue;
            }
            if self.beside.is_empty() && self.token.is_none() {
                if process::detached() {
                    // The last script left. Let the caller monitor drop this command before it saves local state.
                    rt::yield_now().await;
                }
                return self.end();
            }
            wait(self.schedule.stopped, self.side()).await;
        }
    }

    /// What [`drive`] and [`wait`] poll.
    fn side(&mut self) -> Side<'_, 'r> {
        Side {
            beside: &mut self.beside,
            finished: &mut self.finished,
            shared: self.shared,
            token: &mut self.token,
            granted: &mut self.granted,
        }
    }

    /// Fails node `index` with `errors`, and stops the build on `--fail-fast`.
    fn fail(&mut self, index: usize, errors: impl IntoIterator<Item = Diagnostic>) {
        self.errors.extend(errors);
        self.schedule.fail(index, End::Failed);
        if self.fail_fast {
            self.schedule.stop();
        }
    }

    /// Removes the output directory of node `index` beside the lane ([`Unpublished::discard`]).
    fn discard(&mut self, index: usize) {
        self.beside.extend(self.unpublished.discard(self.runtime, index));
    }

    /// Creates the records of the sealed run `publication` of node `index`, whose producers published. It holds no
    /// token: the records are small writes. `digests` are its invocation and observed digests. The seal of the group of a
    /// doc request also seals its tree here first, with the spare tokens.
    fn publish(&mut self, index: usize, publication: Box<Publication>, (invocation, observed): (B3, B3)) {
        self.schedule.nodes[index].phase = Phase::Publishing;
        let work = (self.exec).publish(self.runtime, publication, None, Some(&mut self.unpublished));
        let work = Box::pin(async move { Finished::Published(index, invocation, observed, work.await) });
        self.beside.push(Some(index), work);
    }

    /// As [`Turn::discard`], once the token of the run of node `index` went ([`Unpublished::release`]).
    fn release(&mut self, index: usize) {
        self.beside.extend(self.unpublished.release(self.runtime, index));
    }

    /// A script whose native cleanup still holds its token cannot share its package directory with a later run.
    fn retire(&mut self, index: usize, token: Token) {
        drop(token);
        if let Some(script) = self.schedule.script(index)
            && self.unpublished.paid[index].as_ref().is_some_and(Paid::retained)
        {
            let first = self.schedule.actions - self.schedule.runs.len();
            for (at, &(other, _)) in self.schedule.runs.iter().enumerate() {
                let next = first + at;
                if other == script
                    && next != index
                    && !matches!(self.schedule.nodes[next].phase, Phase::Done | Phase::Failed)
                {
                    self.schedule.fail(next, End::Skipped);
                }
            }
        }
        self.release(index);
    }

    /// Takes a step of the lane. Breaks when the turn ends at once.
    async fn step(&mut self, step: Step) -> ControlFlow<()> {
        // After a stop, the decision of a doc request does not start. So the doc directory and its state stay as they
        // were before the run.
        if let Step::Doc(index, doc::Work::Ready(doc::Node::Decision)) = step
            && self.schedule.stopped
        {
            self.schedule.fail(index, End::Skipped);
            return ControlFlow::Break(());
        }
        if let Step::Doc(index, doc::Work::Ready(doc::Node::Seal)) = step
            && !self.decided()
        {
            self.schedule.held_seal = Some(index);
            return ControlFlow::Continue(());
        }
        // A run whose producers have not all published stops at its seal.
        let record = self.schedule.nodes[step.action()].ahead == 0;
        let step = (self.exec).step(self.runtime, self.cx, &mut self.unpublished, step, record);
        let side = Side {
            beside: &mut self.beside,
            finished: &mut self.finished,
            shared: self.shared,
            token: &mut self.token,
            granted: &mut self.granted,
        };
        match drive(step, side).await {
            Stepped::Unclaimed(index, _) if self.schedule.stopped => self.schedule.fail(index, End::Skipped),
            Stepped::Unclaimed(index, _)
                if self.exec.probe.is_some_and(|(producer, _)| {
                    self.exec.reads(index, producer)
                        && self.exec.done[producer]
                            .as_ref()
                            .is_none_or(|done| done.invocation != self.exec.invocation(producer))
                }) =>
            {
                // No claim or compiler start may consume a speculative library on a miss.
                self.exec.refresh = true;
                self.schedule.fail(index, End::Skipped);
            }
            Stepped::Unclaimed(index, invocation) => {
                self.schedule.nodes[index].phase = Phase::Unclaimed(invocation);
                self.schedule.queue_action(self.exec, index);
            }
            Stepped::Done(index, done, _) if done.rejected => {
                // A diagnostic record fails this node before any dependent can consume its outputs.
                let failure = PendingFailure {
                    errors: Vec::new(),
                    process: true,
                    unsaid: Vec::new(),
                };
                self.schedule.failure(index, failure, self.exec.provisional(index));
            }
            Stepped::Done(index, done, end) => {
                self.schedule.validate(self.exec, index, &done);
                if end == End::Reused && self.schedule.nodes[index].ahead > 0 {
                    self.schedule.park(index, Parked::Reused(done));
                } else {
                    self.exec.flush_diagnostics(self.cx, index);
                    self.exec.done[index] = Some(done);
                    self.schedule.done(index, end);
                }
            }
            Stepped::Miss(index, miss, _) if self.schedule.stopped => {
                self.unpublished.dirs[index] = Some(miss.dir);
                self.schedule.fail(index, End::Skipped);
                self.discard(index);
            }
            Stepped::Miss(index, miss, why) => {
                let reason = self.schedule.logged[index].map(|place| (place, why));
                self.schedule.log.reasons.extend(reason);
                self.unpublished.dirs[index] = Some(miss.dir.clone());
                self.schedule.nodes[index].phase = Phase::Queued(miss);
                self.schedule.queue_action(self.exec, index);
            }
            Stepped::Reject(index, rejection) => {
                if record {
                    self.schedule.lane.push_front(Step::Reject(index, rejection));
                } else {
                    self.schedule.park(index, Parked::Reject(rejection));
                }
            }
            Stepped::Publish(index, work) => {
                self.schedule.nodes[index].phase = if record { Phase::Publishing } else { Phase::Sealing };
                self.beside.push(Some(index), work);
            }
            Stepped::Again(index) => self.again(index),
            Stepped::Given => {}
            Stepped::Doc(index, next) => self.doc(index, next),
            Stepped::Failed(index, mut failure) => {
                // A build script that fails in a second run gives another result, which is no error of the build.
                if let Some(again) = self.exec.again.get_mut(&index)
                    && self.unpublished.dirs[index].is_some()
                    && let Some(error) = failure.pop_if(|error| error.code == "SR5009")
                {
                    let mut shown = vec![format!("the second run failed: {}", error.message)];
                    shown.extend(error.notes.iter().cloned());
                    again.failed(&mut self.unpublished.dirs[index], shown);
                }
                let failure = PendingFailure {
                    process: self.exec.rejected.remove(&index),
                    errors: failure,
                    unsaid: Vec::new(),
                };
                self.schedule.failure(index, failure, self.exec.provisional(index));
                self.discard(index);
            }
        }
        ControlFlow::Continue(())
    }

    /// Takes what a node of a doc request does next.
    fn doc(&mut self, index: usize, next: doc::Next) {
        match next {
            doc::Next::End(end) => {
                self.release(index);
                self.schedule.done(index, end);
            }
            doc::Next::Again => self.again(index),
            // After a stop of `--fail-fast`, no doc node starts work, as no action does.
            doc::Next::Run { miss, holds, .. } if self.schedule.stopped => {
                if holds {
                    self.unpublished.dirs[index] = Some(miss.dir);
                }
                self.schedule.fail(index, End::Skipped);
                self.discard(index);
            }
            doc::Next::Seal(publication, invocation, observed) => {
                self.publish(index, publication, (invocation, observed));
            }
            doc::Next::Claim(_) | doc::Next::Hold if self.schedule.stopped => self.schedule.fail(index, End::Skipped),
            doc::Next::Hold => self.schedule.held_docs.push(index),
            doc::Next::Run { miss, holds, why } => {
                self.schedule.log.reasons.extend(self.schedule.logged[index].zip(why));
                if holds {
                    self.unpublished.dirs[index] = Some(miss.dir.clone());
                }
                self.schedule.nodes[index].phase = Phase::Queued(miss);
                self.schedule.queue_action(self.exec, index);
            }
            doc::Next::Claim(invocation) => {
                self.schedule.nodes[index].phase = Phase::Unclaimed(invocation);
                self.schedule.ready(index);
            }
            doc::Next::Miss(dir) => {
                // The seal of the group holds its directory until its records, or until the group fails.
                self.unpublished.dirs[self.exec.node(doc::Node::Seal)] = Some(dir);
                self.schedule.done(index, End::Ran);
            }
            doc::Next::Failed(failed) => {
                self.fail(index, failed);
                self.release(index);
            }
        }
    }

    /// Takes the messages of each run. They come before its end, which the same poll can give.
    async fn heard(&mut self) {
        for (index, message) in self.shared.heard.take() {
            if self.schedule.aborted(index) {
                continue;
            }
            let node = &mut self.schedule.nodes[index];
            let running = match &mut node.phase {
                Phase::Running { started, emitted } => Some((*started, emitted)),
                _ => None,
            };
            let mut ready = false;
            match message {
                Message::Diagnostic(text) => {
                    // Rustc reports imports before linking. Stop a wrong prediction as soon as it needs the archive.
                    // A reset removes the prediction, so the next compile waits for the complete library.
                    if !text.renders()
                        && let Some((_, alias)) = self.exec.test_metadata.get(&index)
                        && text.unused_externs().is_none_or(|unused| !unused.contains(alias))
                    {
                        self.schedule.reset(std::iter::once(index));
                        continue;
                    }
                    #[cfg(feature = "toolchain")]
                    self.exec.check_edits(self.cx, index, std::slice::from_ref(&text)).await;
                    if let Some((_, emitted)) = running {
                        // Before its dep-info, a compile can start again ([`Turn::again`]), and then says the same again.
                        if !emitted.artifacts.is_empty() {
                            self.exec.rendered(self.cx, index, std::slice::from_ref(&text), None);
                        }
                        emitted.rendered.push(text);
                    }
                }
                Message::Text(line) => {
                    if let Some((_, emitted)) = running {
                        emitted.say(&line);
                    }
                }
                Message::Artifact(path) => {
                    // rustc names each artifact through the link of its slot, which a later compile points elsewhere. The
                    // output directory names it for good.
                    let path = match (&self.unpublished.dirs[index], Path::new(&path).file_name()) {
                        (Some(dir), Some(name)) => self.exec.artifact(index, dir).join(name),
                        _ => PathBuf::from(&path),
                    };
                    let metadata = path.extension().is_some_and(|extension| extension == "rmeta");
                    if let Some((started, emitted)) = running {
                        // The dep-info comes before each check of the crate. It names each `env!` and `option_env!`.
                        if emitted.artifacts.is_empty() {
                            let info = dep_info(&path);
                            let unset = (info.iter().flat_map(|info| &info.env)).filter(|(_, value)| value.is_none());
                            if self.exec.lacks(self.cx, index, unset.map(|(name, _)| (name, false))) {
                                emitted.finish_trace = crate::sys::tracer::traced();
                                self.again(index);
                                continue;
                            }
                            emitted.info = Some(info);
                            self.exec.rendered(self.cx, index, &emitted.rendered, None);
                        }
                        // The front end of rustc ended. Its time weighs the edges that need only metadata.
                        if metadata {
                            node.front = started.map_or(0, rt::elapsed);
                            ready = true;
                        }
                        // Another build can wait on the same claim. Keep the metadata private until the seal
                        // tells us whether the compiler retained a previous work product.
                        if ready
                            && self.exec.probe.is_none_or(|(producer, _)| producer != index)
                            && self.exec.released[index].is_none()
                            && (node.dependents.iter().any(|&(_, metadata)| metadata)
                                || node.publisher.strong_count() != 0)
                            && let Some(dir) = &self.unpublished.dirs[index]
                            && let std::collections::hash_map::Entry::Vacant(pending) =
                                self.preparing_metadata.entry(index)
                        {
                            pending.insert(None);
                            let work = digest(
                                self.runtime,
                                index,
                                path.clone(),
                                dir.clone(),
                                node.publisher.clone(),
                                #[cfg(target_os = "macos")]
                                self.exec.operation.clone(),
                                #[cfg(target_os = "macos")]
                                emitted.slot.take(),
                            );
                            self.beside.push(Some(index), work);
                        }
                        emitted.artifacts.push(path);
                    }
                }
            }
            if ready {
                self.schedule.event(index, Kind::Metadata);
            }
        }
    }

    /// Takes each request of a run unit: for the tracer of its cases, which takes its turn in the lane, and for the
    /// tokens of its cases, which waits in the order in which it came.
    fn requested(&mut self) {
        for (test, send) in self.shared.requests.take() {
            self.schedule
                .lane
                .push_back(Step::Tracer(self.schedule.actions + test, send));
        }
        for ready in self.shared.listed.take() {
            let index = self.schedule.actions + ready.test;
            drop(ready.token);
            // A request of no token gives back the list token of its run, and its answer comes at once.
            if matches!(ready.slots, Slots::Cases { most: Some(0), .. }) {
                ready.send.send(runner::Grant {
                    tokens: Vec::new(),
                    cap: None,
                    count: 0,
                });
                self.schedule.listed(index);
                continue;
            }
            let waiting = Waiting {
                index,
                slots: ready.slots,
                send: ready.send,
            };
            // A list process takes milliseconds, and its cases can then start beside each compile that waits.
            match waiting.slots {
                Slots::Process => self.grants.push_front(waiting),
                Slots::Cases { .. } => self.grants.push_back(waiting),
            }
        }
    }

    /// Takes a piece of work beside the lane that ended.
    async fn finished(&mut self, work: Finished) {
        match work {
            Finished::Claimed(index, _) | Finished::Offered(index, ..) if self.schedule.aborted(index) => {}
            Finished::Claimed(index, Err(error)) => self.fail(index, [store_error(&error)]),
            Finished::Claimed(index, Ok(claim)) => self.claimed(index, claim),
            Finished::Offered(index, invocation, Ok((operation, metadata))) => {
                self.exec.operation.get_or_insert(operation);
                if let Some(metadata) = metadata {
                    for after in self.schedule.descendants(index).into_iter().skip(1) {
                        if let Some(count) = self.exec.speculative.get_mut(after) {
                            *count += 1;
                        }
                    }
                    self.schedule.nodes[index].borrowed = Some((metadata.name.clone(), metadata.digest));
                    self.exec.released[index] = Some(metadata);
                    self.schedule.event(index, Kind::Metadata);
                    self.schedule.release(index);
                }
                self.schedule.nodes[index].phase = Phase::Completing(invocation);
                self.schedule.completions.push_back(index);
            }
            Finished::Offered(index, _, Err(error)) => self.fail(index, [store_error(&error)]),
            Finished::Ready(index, ..) if self.schedule.aborted(index) => {
                self.schedule.follow(index);
                self.discard(index);
            }
            Finished::Ready(index, _, _, Err(error)) => {
                self.fail(index, [store_error(&error)]);
                self.discard(index);
            }
            Finished::Ready(index, miss, token, Ok(())) => self.ready(index, miss, token),
            Finished::Ran(index, miss, ran) => self.ran(index, miss, ran).await,
            Finished::Documented(index, miss, ran, messages) => {
                // A step that a failure skipped gives nothing.
                if self.schedule.aborted(index) {
                    self.retire(index, ran.token);
                    return;
                }
                let ((duration, _), _) = self.schedule.ended(index);
                if self.owns(index, &ran.refused) {
                    return;
                }
                let work = doc::Work::Ended(Box::new(miss), Box::new(ran), messages, duration);
                self.schedule.lane.push_back(Step::Doc(index, work));
            }
            Finished::Tested(index, tested) => {
                let failed = tested.failed();
                let test = index - self.schedule.actions;
                runner::keep(self.cx, test, self.exec.ended(test, tested));
                if self.schedule.started(index) {
                    self.schedule.test_start(index);
                    self.schedule.ended(index);
                    self.schedule.done(index, if failed { End::Failed } else { End::Ran });
                }
                if failed && self.fail_fast {
                    self.schedule.stop();
                }
                self.schedule.listed(index);
            }
            Finished::Metadata(index, result) => {
                if self.schedule.started(index)
                    && let Ok(metadata) = result
                    && self.unpublished.dirs[index].as_ref() == Some(&metadata.dir)
                {
                    self.exec.released[index] = Some(metadata);
                    if !self.schedule.nodes[index].released {
                        self.schedule.release(index);
                    }
                }
                // A failed early read leaves the consumers waiting for the complete result.
                if let Some(Some((miss, ran))) = self.preparing_metadata.remove(&index) {
                    self.ran(index, miss, ran).await;
                }
            }
            Finished::Removed => {}
            // A pass that freed nothing ends the wait when nothing is left, or when items wait for operations of other
            // processes past the bound of the wait.
            Finished::Room(evicted) => {
                let floor = &mut self.floor;
                floor.waiting = false;
                let first = floor.asked.map_or_else(Instant::now, |(first, _)| first);
                floor.asked = Some((first, evicted));
                floor.spent = evicted.is_none_or(|evicted| {
                    evicted.removed == 0 && (evicted.left == 0 || first.elapsed() > super::Room::WAIT)
                });
            }
            // The seal of the group of a doc request takes the end of its publication on the lane.
            Finished::Published(index, invocation, observed, stage)
                if matches!(self.schedule.nodes[index].runs, Runs::Doc(_)) =>
            {
                if self.schedule.aborted(index) {
                    return;
                }
                self.schedule.nodes[index].phase = Phase::Keying;
                let work = doc::Work::Sealed(Box::new((invocation, observed, stage)));
                self.schedule.lane.push_back(Step::Doc(index, work));
            }
            Finished::Published(index, _, _, Ok(Stage::Sealed(_))) if self.schedule.aborted(index) => {
                self.discard(index)
            }
            Finished::Published(index, invocation, observed, Ok(Stage::Sealed(publication))) => {
                if self.schedule.nodes[index].ahead == 0 {
                    self.publish(index, publication, (invocation, observed));
                } else {
                    self.schedule.park(index, Parked::Sealed(publication));
                }
            }
            Finished::Published(
                index,
                _,
                observed,
                Ok(Stage::Recorded(winner, tree, written, listing, claim, state, invocation)),
            ) => {
                self.recorded(index, (invocation, observed), (winner, tree, written), listing);
                drop(claim);
                self.beside.extend(state.map(|state| save(self.runtime, state)));
            }
            Finished::Published(index, _, _, Err(error)) => self.fail(index, [store_error(&error)]),
            Finished::Compared(index, compared) => {
                // The report names the directory of a result that differs.
                if matches!(compared.1, Ok((Verdict::Differed(_), _))) {
                    self.unpublished.dirs[index] = None;
                }
                self.discard(index);
                if let Some(again) = self.exec.again.get_mut(&index) {
                    again.compared = Some(compared);
                }
                self.schedule.done(index, End::Ran);
            }
        }
    }

    /// Takes the invocation claim of node `index`: an offer of the metadata that another process provisionally released,
    /// or the claim, after which the node is keyed.
    fn claimed(&mut self, index: usize, claim: InvocationClaim) {
        let invocation = match self.schedule.nodes[index].phase {
            Phase::Claiming(invocation) | Phase::Checking(invocation) => Some(invocation),
            _ => None,
        }
        .expect("a native result belongs to its pending claim");
        if matches!(claim.held(), store::claim::Acquired::Offered(_)) {
            let file = match claim.into_inner() {
                store::claim::Acquired::Offered(file) => Some(file),
                store::claim::Acquired::Held(_) => None,
            }
            .expect("an offered claim owns its metadata gate");
            self.schedule.nodes[index].phase = Phase::Inspecting;
            let work = offered(self.runtime, self.exec, index, invocation, file);
            self.beside.push(Some(index), work);
        } else {
            self.schedule.nodes[index].publisher = claim.held().publisher();
            let step = match self.schedule.nodes[index].runs {
                Runs::Doc(_) => Step::Doc(index, doc::Work::Claimed(claim)),
                Runs::Action | Runs::Test(_) => Step::Prepare(index, Some((invocation, claim))),
            };
            self.schedule.prepare(step);
        }
    }

    /// Starts the process of node `index`, which its token readied, under the jobserver.
    fn ready(&mut self, index: usize, mut miss: Miss, mut token: Token) {
        let Some(serving) = &self.serving else {
            return;
        };
        // Preparation can reject the local state or restore a verified copy from another worktree.
        if let Some(slot) = &miss.slot {
            // Even a library with no local reader can have a peer waiting for current metadata.
            if !slot.metadata.is_empty() {
                self.schedule.nodes[index].publisher = Weak::new();
            }
            token.sample_as(
                &mut self.unpublished.paid[index],
                self.exec.memory_key(index, slot.reused),
            );
        }
        let (runtime, shared) = (self.runtime, self.shared);
        miss.started = self.cx.moment();
        let work: Beside<'r> = match self.schedule.nodes[index].runs {
            Runs::Doc(_) => {
                let work = self
                    .exec
                    .start_step((runtime, &shared.stops[index]), index, (&mut miss, token));
                Box::pin(async move {
                    let (ran, messages) = work.await;
                    Finished::Documented(index, miss, ran, messages)
                })
            }
            Runs::Action | Runs::Test(_) => {
                #[cfg(target_os = "macos")]
                if let Phase::Running { emitted, .. } = &mut self.schedule.nodes[index].phase {
                    emitted.slot.clone_from(&miss.slot);
                }
                let work = self.exec.start(
                    (runtime, &shared.heard, &shared.stops[index]),
                    index,
                    &mut miss,
                    token,
                    serving.makeflags(),
                );
                Box::pin(async move { Finished::Ran(index, miss, work.await) })
            }
        };
        self.beside.push(Some(index), work);
    }

    /// Whether the compile or the doc step `index` starts again, because the write rule refused it a write into the
    /// `OUT_DIR` that its build script left (`refused`). It then runs on its own copy ([`Exec::own`]).
    fn owns(&mut self, index: usize, refused: &[PathBuf]) -> bool {
        let own = !refused.is_empty() && self.exec.writes_out_dir(index, refused) && self.exec.own.insert(index);
        if own {
            self.again(index);
        }
        own
    }

    /// Starts node `index` again from its key, with each node that waits for it.
    fn again(&mut self, index: usize) {
        let affected = self.schedule.descendants(index);
        self.schedule.reset(affected.into_iter());
    }

    /// A retry drops its output, but the outer build still observed this attempt. Only a complete trace closes it.
    async fn discarded(&mut self, index: usize, mut miss: Miss) {
        if miss.trace.is_some()
            && crate::sys::tracer::traced()
            && let Err(errors) = self.exec.trace(self.cx, index, &mut miss, &[]).await
        {
            self.fail(index, errors);
        }
    }

    async fn ran(&mut self, index: usize, miss: Miss, ran: Ran) {
        if let Some(pending) = self.preparing_metadata.get_mut(&index) {
            *pending = Some((miss, ran));
            return;
        }
        let Ran {
            ended,
            token,
            refused,
            mut missing,
        } = ran;
        if self.schedule.aborted(index) {
            if let Err(error) = ended {
                self.fail(index, [error]);
            }
            self.discarded(index, miss).await;
            self.retire(index, token);
            self.schedule.follow(index);
            return;
        }
        let (timing, emitted) = self.schedule.ended(index);
        // A tree that reached its share of the action capacity beside other work, or that an ancestor limit or the host
        // killed, runs once more, alone: its demand is the action capacity. A tree that reached its own limit with all of
        // the capacity gets no more room alone, so it fails.
        let killed = ended
            .as_ref()
            .is_ok_and(|result| result.memory.oom && !result.memory.limited);
        if killed && !self.schedule.nodes[index].oom_retried {
            let peak = ended.as_ref().map_or(0, |result| result.memory.peak);
            let estimate = token.memory_estimate().unwrap_or(512 * 1024 * 1024);
            self.schedule.nodes[index].memory = rt::capacity().unwrap_or_else(|| estimate.max(peak).saturating_mul(2));
            self.schedule.nodes[index].oom_retried = true;
            self.again(index);
            drop((token, emitted));
            self.discarded(index, miss).await;
            return;
        }
        if self.owns(index, &refused) {
            self.discarded(index, miss).await;
            return;
        }
        // The directives of a script name more variables, so the lane decides for a script ([`Exec::failed_run`]).
        let (unit, run) = self.exec.lowering.unit(index);
        if run {
            *self.exec.spent.entry(index).or_default() += timing.0;
        }
        missing.extend(undefined(&emitted.rendered));
        // A program that a macro starts can fail without an entry of the root `[env]`, and no record tells why. So a
        // compile fails only after a start with each entry.
        let failed = matches!(&ended, Ok(result) if matches!(result.status, Status::Exited(code) if code != 0));
        let table = failed.then(|| (super::trace::TABLE.to_owned(), false));
        let lacks = |names: &[(String, bool)]| {
            let names = names.iter().map(|(name, late)| (name, *late));
            self.exec.lacks(self.cx, index, names)
        };
        if !run && (lacks(&missing) || lacks(table.as_slice())) {
            self.again(index);
            self.discarded(index, miss).await;
            return;
        }
        // A successful compile without an unused dependency report cannot confirm the prediction.
        if self.exec.test_metadata.contains_key(&index)
            && let Ok(result) = &ended
            && result.status == Status::Exited(0)
            && !result.memory.oom
            && result.cleaned
            && !result.leaked
            && result.stderr.complete()
            && emitted.rendered.iter().all(Reported::renders)
        {
            self.schedule.reset(std::iter::once(index));
            self.discarded(index, miss).await;
            return;
        }
        if emitted.artifacts.is_empty() {
            self.exec.rendered(self.cx, index, &emitted.rendered, None);
        }
        if !std::mem::replace(&mut self.schedule.nodes[index].ran, true) {
            report(self.cx, |report| report.ran += 1);
        }
        if let (Ok(result), Some(again)) = (&ended, self.exec.again.get_mut(&index)) {
            again.ended(result, &miss.dir);
        }
        // A failed check can supply diagnostics only for the kind of check that ran.
        let rejected = |result: &ProcessResult| {
            if result.status != Status::Exited(1)
                || run
                || result.memory.oom
                || !result.stderr.complete()
                || !refused.is_empty()
                || self.exec.again.contains_key(&index)
            {
                return false;
            }
            if self.exec.records_errors(index) && !emitted.lint_failure() {
                return result.cleaned
                    && !result.leaked
                    && emitted.said.0.is_empty()
                    && emitted.said.1 == 0
                    && emitted.rendered.iter().any(Reported::is_error);
            }
            self.exec.lowering.checks(unit)
                && self.exec.lowering.runs_clippy(unit)
                && self.exec.needs_trace(index)
                && emitted.lint_failure()
        };
        let failure = match ended {
            Ok(result) if self.exec.gives(index, result.status) || rejected(&result) => {
                if result.status == Status::Exited(1) && self.exec.records_errors(index) && !emitted.lint_failure() {
                    self.exec.rejected.insert(index);
                }
                let heard = (emitted, timing);
                let step = Step::Observe(index, Box::new(miss), heard, (result, token));
                self.schedule.lane.push_back(step);
                return;
            }
            Ok(result) if run => {
                let step = Step::Failed(index, Box::new(miss), (result, refused, missing));
                self.schedule.lane.push_back(step);
                return;
            }
            Err(error) => PendingFailure {
                errors: vec![error],
                process: false,
                unsaid: Vec::new(),
            },
            Ok(result) => {
                let error = emitted.rendered.iter().find(|given| given.is_error());
                let error = error.map(|error| format!("failed: {}", error.message()));
                let names = artifact_names(self.exec, index, &emitted)
                    .or_else(|| no_std(self.exec, index, &emitted))
                    .or_else(|| two_standard_libraries(self.exec, index, &emitted));
                let unsaid: Vec<_> = super::exhausted(result.memory)
                    .or_else(|| emitted.unsaid(result.status))
                    .into_iter()
                    .chain(names)
                    .chain(self.exec.refusal(index, &refused))
                    .collect();
                if let Some(again) = self.exec.again.get_mut(&index) {
                    let shown = error
                        .iter()
                        .chain(&unsaid)
                        .map(|shown| format!("the second run {shown}"));
                    again.failed(&mut self.unpublished.dirs[index], shown.collect());
                }
                PendingFailure {
                    errors: Vec::new(),
                    process: true,
                    unsaid,
                }
            }
        };
        self.schedule.failure(index, failure, self.exec.provisional(index));
        self.retire(index, token);
    }

    /// Takes the records of the publication of node `index`: the directory of the winner, the tree of this run, and the
    /// files that it wrote. A finding is a tree that differs from the tree of the winner, with no cause of the build.
    fn recorded(
        &mut self,
        index: usize,
        (invocation, observed): (B3, B3),
        (winner, tree, written): (Recorded, B3, Vec<PathBuf>),
        listing: Option<Listing>,
    ) {
        self.exec.written.extend(written);
        // Incremental compiles depend on slot state, and rustc renames objects on every run, so different trees for
        // equal keys are no findings. An output that names its directory is another tree in another directory, so a run
        // again after its invocation record went is no finding.
        if winner.tree != tree
            && !self.exec.own.contains(&index)
            && !(self.exec.lowering).names_its_directory(self.exec.units, &self.exec.names.read(), index)
            && (self.exec.lowering)
                .slot_unit(self.exec.units, &self.exec.names.read(), index)
                .is_none()
        {
            report(self.cx, |report| report.findings.push((index, winner.tree, tree)));
        }
        if let Some(trace) = self.runtime.trace() {
            let key = winner
                .publication_key(&invocation, &self.exec.workspace)
                .map(|key| key.hex());
            trace.span("execution", "executed", trace.now(), |args| {
                args.key("action");
                args.u64(u64::try_from(index).unwrap_or(u64::MAX));
                args.key("invocation");
                args.string(invocation.hex().digits(64));
                args.key("key");
                args.string(key.as_ref().map_or("", |key| key.digits(64)));
                args.key("directory");
                args.string(&winner.dir);
            });
        }
        // Publication belongs to the readers. Only a live command needs a local result or its dependents.
        if process::detached() {
            return;
        }
        self.schedule.lane.push_back(Step::Adopt(
            index,
            (invocation, observed),
            Box::new(winner),
            listing.map(Box::new),
        ));
    }

    /// Resumes each action whose last producer published: it takes what it kept. Its result can resume others.
    fn resumed(&mut self) {
        while let Some((index, parked)) = self.schedule.resumed.pop() {
            match parked {
                Parked::Reject(rejection) => self.schedule.lane.push_back(Step::Reject(index, rejection)),
                Parked::Reused(done) => {
                    self.exec.flush_diagnostics(self.cx, index);
                    self.exec.done[index] = Some(done);
                    self.schedule.done(index, End::Reused);
                }
                Parked::Failed(failure) => {
                    self.exec.deliver_diagnostics(self.cx, index);
                    if failure.process {
                        let exec = &*self.exec;
                        let unit = exec.lowering.unit(index).0;
                        let name = exec.names.read().text(exec.units.units[unit].krate).to_owned();
                        let path =
                            (!exec.units.units[unit].member()).then(|| exec.units.path(&exec.names.read(), unit));
                        let unsaid: Vec<String> = (failure.unsaid.iter())
                            .map(|unsaid| format!("`{name}` {unsaid}"))
                            .collect();
                        report(self.cx, |report| {
                            report.reused_failures += usize::from(!self.schedule.nodes[index].ran);
                            report.failed.push(name);
                            report.dependencies.extend(path);
                            report.unsaid.extend(unsaid);
                        });
                    }
                    self.fail(index, failure.errors);
                    self.discard(index);
                }
                Parked::Sealed(publication) => {
                    let digests = (publication.miss.invocation, publication.observed.digest());
                    self.publish(index, publication, digests);
                }
            }
        }
    }

    /// Stops each node that a failure skips: its process at once, and each output that waits. Work on its way, such as
    /// a seal, removes its output when it ends.
    fn doomed(&mut self) {
        if self.backfilled && !self.schedule.doomed.is_empty() {
            // A replaced claim needs a new admission request, including when the head stays ready.
            (self.token, self.granted, self.token_for) = (None, None, None);
        }
        for (index, left) in std::mem::take(&mut self.schedule.doomed) {
            self.grants.retain(|grant| grant.index != index);
            self.exec.deferred.borrow_mut().remove(&index);
            self.exec.rejected.remove(&index);
            let schedule = &mut self.schedule;
            // A cancelled process keeps its script until the native work returns.
            if !matches!(left, Phase::Running { .. })
                || (schedule.script(index).is_some() && !self.beside.pending(index))
            {
                schedule.follow(index);
            }
            match left {
                // A consumer of invalid metadata can wait for cancellation. Stop it even under a tracer.
                Phase::Running { emitted, .. }
                    if emitted.finish_trace && matches!(schedule.nodes[index].phase, Phase::Resetting) => {}
                Phase::Running { .. } | Phase::Claiming(_) | Phase::Checking(_) => self.shared.stops[index].set(),
                Phase::Completing(_) => schedule.completions.retain(|&queued| queued != index),
                Phase::Inspecting | Phase::Resetting => {}
                Phase::Unclaimed(_) => schedule.claims.retain(|&(_, _, Reverse(queued))| queued != index),
                Phase::Keying | Phase::Observing => {
                    schedule.lane.retain(|step| step.action() != index);
                    schedule.preparing.remove(&schedule.rank(index));
                    self.discard(index);
                }
                Phase::Queued(_) => {
                    schedule.queue.retain(|&(_, _, Reverse(queued))| queued != index);
                    self.discard(index);
                }
                Phase::Due => {
                    schedule.queue.retain(|&(_, _, Reverse(queued))| queued != index);
                    schedule.lists.retain(|&(_, _, Reverse(queued))| queued != index);
                }
                Phase::Parked(_) => self.discard(index),
                Phase::Sealing | Phase::Publishing | Phase::Waiting(_) | Phase::Done | Phase::Failed => {}
            }
        }
        // A group of a doc request that failed lets the claim of its key go at once, with its unit of claim capacity.
        // Its directory goes when its last step ends.
        if let Some(seal) = self.exec.docs.is_some().then(|| self.exec.node(doc::Node::Seal))
            && matches!(self.schedule.nodes[seal].phase, Phase::Failed)
        {
            self.exec.docs_mut().failed();
            self.discard(seal);
        }
        let restarted =
            (self.schedule).restart(self.exec, &self.beside, &self.shared.stops, self.exclusive, self.wanted);
        for index in restarted {
            self.discard(index);
        }
    }

    /// Starts the claim waits and the completion waits.
    fn claim(&mut self) {
        let (runtime, shared) = (self.runtime, self.shared);
        // Claim waits hold neither a CPU token nor a file-worker slot.
        while let Some(&(_, _, Reverse(index))) = self.schedule.claims.peek()
            && self.schedule.precedes_lane(index)
        {
            let node = &self.schedule.nodes[index];
            let Phase::Unclaimed(invocation) = node.phase else {
                self.schedule.claims.pop();
                continue;
            };
            let store = self.exec.store.clone();
            let metadata = node.offer && node.dependents.iter().any(|&(_, metadata)| metadata);
            // The key of the group of a doc request says when it waits for another `sr doc`.
            let key = node.runs == Runs::Doc(doc::Node::Key);
            let busy = key.then(|| (runtime.notices(), doc::waits()));
            let script = (self.schedule.script(index).is_some() && self.exec.candidate.is_none()).then(|| {
                // A script can read its whole environment. Never retain a different workspace or environment.
                let mut key = crate::digest::Encoder::new(crate::digest::Domain::Fingerprint);
                key.str("script readers");
                key.str(&self.exec.workspace);
                key.u64(self.exec.jobs as u64);
                key.digest(&invocation);
                key.digest(self.script_environment.get_or_insert_with(|| {
                    let environment = self.exec.host.iter().chain(&self.exec.entries);
                    reuse::block(environment.map(|(name, value)| (name.as_os_str(), value.as_os_str())))
                }));
                key.finish()
            });
            let open = move || {
                let acquisition = store.pipeline_claim(&invocation, metadata, script)?;
                if let (rt::Acquisition::Wait(_), Some((notices, warning))) = (&acquisition, &busy) {
                    notices.write(warning);
                }
                Ok(acquisition)
            };
            let Some(wait) = shared.claims.work(runtime, open, shared.stops[index].wait()) else {
                break;
            };
            self.schedule.claims.pop();
            self.schedule.nodes[index].phase = Phase::Claiming(invocation);
            self.beside.push(
                Some(index),
                Box::pin(async move { Finished::Claimed(index, wait.await) }),
            );
        }
        // Completion waits use one separate helper. They cannot retain admission needed by metadata consumers.
        while let Some(&index) = self.schedule.completions.front() {
            let Phase::Completing(invocation) = self.schedule.nodes[index].phase else {
                self.schedule.completions.pop_front();
                continue;
            };
            let store = self.exec.store.clone();
            let Some(wait) = shared.completions.work(
                runtime,
                move || store.pipeline_claim(&invocation, false, None),
                shared.stops[index].wait(),
            ) else {
                break;
            };
            self.schedule.completions.pop_front();
            self.schedule.nodes[index].phase = Phase::Checking(invocation);
            self.beside.push(
                Some(index),
                Box::pin(async move { Finished::Claimed(index, wait.await) }),
            );
        }
    }

    /// Logs why each admission request waits.
    fn notices(&mut self) {
        for (index, reason) in self.shared.admission.borrow_mut().drain(..) {
            let Some(reason) = reason else {
                self.schedule.test_start(index);
                continue;
            };
            let node = &self.schedule.nodes[index];
            // Once any process runs, a sibling memory wait does not stop the whole action's clock.
            let test = matches!(
                (&node.runs, &node.phase),
                (Runs::Test(_), Phase::Running { started: None, .. })
            );
            if self.token_for != Some(index) && !test && !matches!(node.phase, Phase::Queued(_)) {
                continue;
            }
            let reason = match reason {
                crate::format::admission::Wait::Cpu => Wait::Cpu,
                crate::format::admission::Wait::Memory => Wait::Memory,
                crate::format::admission::Wait::Pressure => Wait::Pressure,
                crate::format::admission::Wait::Exclusive => Wait::Exclusive,
            };
            self.schedule.event(index, Kind::Wait(reason));
            if self.token_for == Some(index) {
                self.memory_wait = reason == Wait::Memory;
                for &(offered, _) in self.shared.alternatives.borrow().iter() {
                    self.schedule.event(offered, Kind::Wait(reason));
                }
            }
        }
    }

    /// The node that the next admission request is for: the run unit whose list needs a process, else the head of the
    /// queue, else the first listed run unit that waits for its tokens.
    fn head(&self) -> Option<usize> {
        let waiting = self.grants.front();
        let queued = self.schedule.queue.peek().map(|&(_, _, Reverse(index))| index);
        queued
            .filter(|_| !waiting.is_some_and(|grant| matches!(grant.slots, Slots::Process)))
            .or_else(|| waiting.map(|grant| grant.index))
    }

    /// Takes the grant of the admission request. Breaks when the turn ends at once.
    fn granted(&mut self) -> ControlFlow<()> {
        if self.token_for != self.head() {
            self.memory_wait = false;
            self.token = None;
            self.granted = None;
            self.token_for = None;
        }
        if let Some(Err(error)) = self.granted.take_if(|result| result.is_err()) {
            self.errors
                .push(Diagnostic::error("SR5023", format!("cannot admit work: {error}")));
            if let Some(index) = self.token_for.take() {
                self.schedule.fail(index, End::Failed);
            }
            self.schedule.stop();
            return ControlFlow::Break(());
        }
        if let Some(Ok(Acquired::Threads(held))) =
            (self.granted).take_if(|result| matches!(result, Ok(Acquired::Threads(_))))
        {
            self.token_for = None;
            if let Some(grant) = self.grants.pop_front() {
                match grant.slots {
                    Slots::Process => self.schedule.test_start(grant.index),
                    Slots::Cases { .. } => self.schedule.listed(grant.index),
                }
                grant.send.send(held);
            }
        }
        // Check the selected action. A smaller action can have the grant while the head waits for memory.
        if self.serving.is_some()
            && let Some(Ok(Acquired::Action(index, acquired))) = self
                .granted
                .take_if(|grant| matches!(grant, Ok(Acquired::Action(index, _)) if self.schedule.precedes_lane(*index)))
        {
            self.token_for = None;
            let node = &self.schedule.nodes[index];
            let key = self.schedule.rank(index);
            if self.schedule.queue.peek() == Some(&key) {
                self.schedule.queue.pop();
            } else if matches!(node.phase, Phase::Queued(_)) {
                self.schedule.queue.retain(|entry| *entry != key);
            } else {
                // A failed prerequisite can cancel an action while the machine grants it.
                return ControlFlow::Break(());
            }
            return self.start(index, Some(acquired));
        }
        ControlFlow::Continue(())
    }

    /// Starts the next run unit that lists its cases. One of the shared class reads its inventory and its saved passes
    /// with no CPU token, and each of its processes asks for one. One of the exclusive class takes its token first.
    /// Breaks when the turn ends at once.
    fn list(&mut self) -> ControlFlow<()> {
        if self.serving.is_none() || self.floor.waiting {
            return ControlFlow::Continue(());
        }
        let Some(index) = self.schedule.next_list() else {
            return ControlFlow::Continue(());
        };
        if self.exclusive {
            self.schedule.queue.push(self.schedule.rank(index));
            return ControlFlow::Continue(());
        }
        self.start(index, None)
    }

    /// Starts node `index`, on its token `acquired` when it needs one, when the filesystem of the store has room. Breaks
    /// when the turn ends at once.
    fn start(&mut self, index: usize, acquired: Option<Token>) -> ControlFlow<()> {
        let key = self.schedule.rank(index);
        // After the floor stopped the build, a run unit can still reach the queue, from a list or from a binary that
        // linked since. It does not start. A stop of `--fail-fast` lets it start, so it lists its cases.
        if self.floor.floored {
            self.schedule.fail(index, End::Skipped);
            self.schedule.listed(index);
            return ControlFlow::Break(());
        }
        if let Some(error) = self.floor.budget.and_then(|budget| short(&self.exec.store, budget)) {
            match acquired {
                Some(_) => self.schedule.queue.push(key),
                None => {
                    self.schedule.listed(index);
                    self.schedule.ready(index);
                }
            }
            match self.floor.room.clone().filter(|_| !self.floor.spent) {
                Some(room) => {
                    let after = room.ask();
                    self.floor.waiting = true;
                    self.floor.asked.get_or_insert_with(|| (Instant::now(), None));
                    self.beside
                        .push(None, Box::pin(async move { Finished::Room(room.after(after).await) }));
                }
                None => {
                    let evicted = self.floor.asked.and_then(|(_, evicted)| evicted);
                    self.errors.push(self.schedule.skipped(super::live(error, evicted)));
                    self.schedule.stop();
                    self.floor.floored = true;
                }
            }
            return ControlFlow::Break(());
        }
        // The filesystem has room again.
        self.floor.asked = None;
        let (runtime, shared) = (self.runtime, self.shared);
        if let Runs::Test(test) = self.schedule.nodes[index].runs {
            self.schedule.nodes[index].phase = Phase::running(None);
            if self.exclusive {
                self.schedule.test_start(index);
            } else {
                self.schedule.event(index, Kind::Wait(Wait::Lane));
            }
            let empty = Tests::default();
            let tests = (self.cx.lent::<Report>().and_then(|report| report.tests.as_ref())).unwrap_or(&empty);
            // A test that ends gives its line or its record to the output, and a campaign its progress under its action.
            let feed = self.schedule.feed.clone().zip(self.schedule.logged[index]);
            let work = self.exec.test(
                (runtime, &shared.stops[index], &shared.listed, &shared.requests),
                (test, acquired),
                (tests, feed),
                runner::TestAdmission {
                    dispatch: shared
                        .dispatch
                        .as_ref()
                        .map(|dispatch| (dispatch, shared.cap.as_ref().map(|(_, cap)| cap))),
                    unit: self.exec.scheduled[test].admission,
                    index,
                    priority: key.0,
                    waits: &shared.admission,
                },
            );
            self.beside.push(
                Some(index),
                Box::pin(async move { Finished::Tested(index, work.await) }),
            );
        } else if let Some((miss, acquired)) = self.schedule.run(index).zip(acquired) {
            if let Some(watch) = miss.claim.as_ref().and_then(|claim| claim.held().watch(runtime)) {
                let stop = &shared.stops[index];
                self.beside.push(
                    None,
                    Box::pin(async move {
                        if watch.await {
                            stop.set();
                        }
                        Finished::Removed
                    }),
                );
            }
            self.schedule.event(index, Kind::Start);
            let acquired = acquired.with_invocation(miss.claim.as_ref().and_then(|claim| claim.held().lease()));
            self.unpublished.paid[index] = Some(acquired.paid());
            let ready = self
                .exec
                .ready(runtime, index, miss, &acquired, self.floor.budget.unwrap_or_default());
            self.beside.push(
                Some(index),
                Box::pin(async move {
                    let (miss, readied) = ready.await;
                    Finished::Ready(index, miss, acquired, readied)
                }),
            );
        }
        ControlFlow::Continue(())
    }

    /// Serves the pool as the jobserver of the operation, which is in its private directory, once an action or a run
    /// unit is queued. Breaks when the turn ends at once.
    fn serve(&mut self) -> ControlFlow<()> {
        if self.serving.is_none()
            && !(self.schedule.queue.is_empty() && self.schedule.lists.is_empty())
            && let Some(operation) = self.exec.operation.clone()
        {
            match (self.runtime.serve(operation.dir(), operation.id(), self.exec.jobs)).at(operation.dir()) {
                Ok(served) => self.serving = Some(served),
                Err(error) => {
                    self.errors.push(store_error(&error));
                    self.schedule.stop();
                    return ControlFlow::Break(());
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Asks for the admission of the head, when no request is open.
    fn request(&mut self) {
        let Some(index) = self.head() else {
            return;
        };
        if self.token.is_some() || self.granted.is_some() || self.serving.is_none() || self.floor.waiting {
            return;
        }
        if matches!(self.schedule.nodes[index].runs, Runs::Action) && !self.schedule.precedes_lane(index) {
            return;
        }
        let (runtime, shared) = (self.runtime, self.shared);
        let slots = self
            .grants
            .front()
            .filter(|grant| grant.index == index)
            .map(|grant| grant.slots);
        let mut demand = runtime.tokens().demand(self.schedule.nodes[index].memory);
        // The initial shared test slot reads the inventory and pass records. Only a child needs its process estimate.
        if slots.is_some() || self.exclusive || !self.schedule.tests(index) {
            self.exec
                .admission(index, self.schedule.nodes[index].miss(), &mut demand);
        }
        demand.priority = self.schedule.nodes[index].priority;
        if self.exclusive && self.schedule.tests(index) {
            demand.class = crate::format::admission::Class::Exclusive;
        }
        let jobs = self.exec.jobs;
        let threads = match slots {
            Some(Slots::Cases { most, whole }) => {
                let count = most.unwrap_or(jobs).min(jobs);
                Some((shared.cap.as_ref().map_or(count, |(limit, _)| count.min(*limit)), whole))
            }
            _ => None,
        };
        let cap = shared
            .cap
            .as_ref()
            .filter(|_| threads.is_some())
            .map(|(_, cap)| Arc::clone(cap));
        let admission = &shared.admission;
        shared.alternatives.borrow_mut().clear();
        self.token_for = Some(index);
        (self.memory_wait, self.backfilled) = (false, false);
        self.token = Some(Box::pin(async move {
            let exclusive = demand.class == crate::format::admission::Class::Exclusive;
            if exclusive {
                admission
                    .borrow_mut()
                    .push((index, Some(crate::format::admission::Wait::Exclusive)));
            }
            // An exclusive run takes its CPU slots first, and then the machine reservation, which stops flushes. So a
            // run that waits for the machine stops no flush.
            let reservation = async {
                match exclusive {
                    true => runtime.exclusive().await,
                    false => Ok(None),
                }
            };
            let wait = move |reason| admission.borrow_mut().push((index, Some(reason)));
            match threads {
                // A grant of a test run waits for the cap first, then for its tokens. So no wait for the cap holds a
                // token.
                Some((count, whole)) => {
                    let mut cap = match cap {
                        Some(cap) => {
                            let units = u32::try_from(count).map_err(io::Error::other)?;
                            let first = if whole || exclusive { units } else { 1 };
                            let mut held = Arc::clone(&cap)
                                .acquire_many_owned(first)
                                .await
                                .map_err(io::Error::other)?;
                            let extra = (count - held.num_permits()).min(cap.available_permits());
                            if extra > 0
                                && let Ok(free) =
                                    cap.try_acquire_many_owned(u32::try_from(extra).map_err(io::Error::other)?)
                            {
                                held.merge(free);
                            }
                            Some(held)
                        }
                        None => None,
                    };
                    let mut tokens = (runtime.tokens())
                        .grant((count, whole), demand, wait, reservation)
                        .await?;
                    if let Some(held) = &mut cap {
                        // A running test thread needs both a token and a place under the thread cap.
                        for token in tokens.drain(held.num_permits().min(tokens.len())..) {
                            token.give_back();
                        }
                        drop(held.split(held.num_permits() - tokens.len()));
                    }
                    Ok(Acquired::Threads(runner::Grant { tokens, cap, count }))
                }
                None => {
                    let offers = |offset| {
                        shared
                            .alternatives
                            .borrow()
                            .iter()
                            .skip(offset)
                            .take(CHOICES)
                            .map(|&(_, choice)| choice)
                            .collect()
                    };
                    let (token, selected) = runtime
                        .tokens()
                        .choose(demand, offers, Some(&shared.offered), wait)
                        .await?;
                    let index = selected.map_or(index, |selected| {
                        shared
                            .alternatives
                            .borrow()
                            .iter()
                            .find(|&&(_, choice)| choice == selected)
                            .expect("the client accepts only an offered choice")
                            .0
                    });
                    let token = token.with_reservation(reservation.await?);
                    Ok(match slots {
                        Some(Slots::Process) => Acquired::Threads(runner::Grant {
                            tokens: vec![token],
                            cap: None,
                            count: 1,
                        }),
                        _ => Acquired::Action(index, token),
                    })
                }
            }
        }));
    }

    /// Offer smaller actions on the same CPU place. A later link must leave room for a waiting link.
    fn backfill(&mut self) {
        if !self.memory_wait || self.backfilled || self.token.is_none() {
            return;
        }
        let Some(head) = self.token_for else {
            return;
        };
        if !matches!(self.schedule.nodes[head].runs, Runs::Action) || self.schedule.queue.len() <= 1 {
            return;
        }
        let exec = &*self.exec;
        let link_waits = exec.lowering.listing(exec.units, head).is_some();
        let nodes = &self.schedule.nodes;
        let mut ready: Vec<_> = (self.schedule.queue.iter().copied())
            .filter(|&(_, _, Reverse(at))| {
                at != head
                    && matches!(nodes[at].runs, Runs::Action)
                    && matches!(nodes[at].phase, Phase::Queued(_))
                    && (!link_waits || exec.lowering.listing(exec.units, at).is_none())
            })
            .collect();
        ready.sort_unstable_by(|a, b| b.cmp(a));
        let mut alternatives = self.shared.alternatives.borrow_mut();
        for (priority, _, Reverse(index)) in ready {
            let mut demand = self.runtime.tokens().demand(nodes[index].memory);
            exec.admission(index, nodes[index].miss(), &mut demand);
            let choice = Choice {
                unit: demand.unit.expect("each action has a unit"),
                memory: demand.memory,
                priority,
            };
            alternatives.push((index, choice));
        }
        if !alternatives.is_empty() {
            self.shared.offered.notify_one();
        }
        self.backfilled = true;
    }

    /// Whether the decision of the doc request ended, as done or failed.
    fn decided(&self) -> bool {
        let decision = self.exec.node(doc::Node::Decision);
        matches!(self.schedule.nodes[decision].phase, Phase::Done | Phase::Failed)
    }

    /// Starts each held step of a doc rebuild once: a hot step once the base is copied, or once each cold step ended
    /// with no base.
    fn held_docs(&mut self) {
        let first = self.exec.lowering.len();
        let nodes = &self.schedule.nodes;
        if !self.schedule.held_docs.is_empty()
            && (self.exec.docs_mut()).released(|at| matches!(nodes[first + at].phase, Phase::Done | Phase::Failed))
        {
            for index in std::mem::take(&mut self.schedule.held_docs) {
                if !matches!(self.schedule.nodes[index].phase, Phase::Failed) {
                    self.schedule.start(index);
                }
            }
        }
    }

    /// The end of the run, once no work is left: its errors, and its log in the report.
    fn end(mut self) -> Vec<Diagnostic> {
        // No step can end a hold now.
        if !self.schedule.held_docs.is_empty() {
            self.errors.extend(doc::waits_at_the_end());
        }
        self.unpublished.dirs.clear();
        let (log, started) = (std::mem::take(&mut self.schedule.log), self.schedule.clock);
        report(self.cx, |report| {
            report.log = log;
            report.started = Some(started);
        });
        std::mem::take(&mut self.errors)
    }
}

/// Whether the node `index` runs: each node when `wanted` is `None`, and each run unit, which follows the actions.
fn wants(wanted: Option<&[bool]>, index: usize) -> bool {
    wanted.is_none_or(|wanted| wanted.get(index).is_none_or(|&wanted| wanted))
}

/// A complete admission grant for an action or the threads of one test body.
enum Acquired {
    Action(usize, Token),
    Threads(runner::Grant),
}

/// A pending request for action or test admission.
type Admission<'r> = Pin<Box<dyn Future<Output = io::Result<Acquired>> + 'r>>;

/// Work beside the lane: running and completed work, process messages, and the token wait with its granted token.
struct Side<'s, 'r> {
    beside: &'s mut Work<'r>,
    finished: &'s mut Vec<Finished>,
    shared: &'s Shared,
    token: &'s mut Option<Admission<'r>>,
    granted: &'s mut Option<io::Result<Acquired>>,
}

impl Side<'_, '_> {
    /// Polls each piece of work that woke, and the token wait. Each piece that ended moves into `finished`.
    fn poll(&mut self, waker: &mut Context<'_>) {
        self.beside.poll(waker.waker(), self.finished);
        if let Some(acquire) = self.token
            && let Poll::Ready(acquired) = acquire.as_mut().poll(waker)
        {
            *self.granted = Some(acquired);
            *self.token = None;
        }
    }

    /// Whether a piece of work ended, a process gave a message, or a token came.
    fn woke(&self) -> bool {
        !self.finished.is_empty()
            || !self.shared.heard.borrow().is_empty()
            || !self.shared.admission.borrow().is_empty()
            || self.granted.is_some()
            || !self.shared.listed.borrow().is_empty()
            || !self.shared.requests.borrow().is_empty()
    }
}

/// The crate of node `index` of the schedule of `exec`, which the log names. That is the crate of the unit of its
/// action, of its run unit, or of its step. The key, the seal, and the decision of a doc request have none.
fn krate<'e>(exec: &'e Exec<'_>, names: &'e Interner, index: usize) -> Option<&'e str> {
    let unit = match exec.runs(index) {
        Runs::Test(test) => return Some(&exec.scheduled[test].krate),
        Runs::Action => exec.lowering.unit(index).0,
        Runs::Doc(doc::Node::Step(at)) => exec.lowering.steps[at].unit.index(),
        Runs::Doc(doc::Node::Key | doc::Node::Seal | doc::Node::Decision) => return None,
    };
    Some(names.text(exec.units.units[unit].krate))
}

/// Polls `step` and what waits beside the lane, until `step` ends.
async fn drive<T>(step: impl Future<Output = T>, mut side: Side<'_, '_>) -> T {
    let mut step = pin!(step);
    poll_fn(|waker| {
        side.poll(waker);
        step.as_mut().poll(waker)
    })
    .await
}

/// Polls what waits beside the lane, until a piece of work ends, a process gives a message, or a token comes.
async fn wait(stopped: bool, mut side: Side<'_, '_>) {
    poll_fn(|waker| {
        side.poll(waker);
        if side.woke() || !stopped && process::detached() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
}

/// Protects the metadata at `path` before any consumer can use its name or digest.
fn digest(
    runtime: &rt::Context,
    index: usize,
    path: PathBuf,
    dir: String,
    publisher: Weak<store::claim::Publisher>,
    #[cfg(target_os = "macos")] operation: Option<Arc<store::Operation>>,
    #[cfg(target_os = "macos")] slot: Option<Arc<store::Slot>>,
) -> Beside<'_> {
    Box::pin(async move {
        #[cfg(target_os = "macos")]
        let budget = runtime.buffers().clone();
        let result = runtime
            .blocking(usize::MAX, move || {
                let metadata = std::fs::metadata(&path)?;
                #[cfg(target_os = "macos")]
                let verified = operation
                    .as_deref()
                    .and_then(|op| store::compact(op, &path, &metadata, &budget, slot.as_deref()))
                    .map(|(_, digest)| digest);
                #[cfg(not(target_os = "macos"))]
                let verified = None;
                let digest = match verified {
                    Some(digest) => digest,
                    None => {
                        crate::sys::fs::protect(&path, &metadata, false)?;
                        crate::sys::fs::digest(&path)?
                    }
                };
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let metadata = crate::format::claim::Metadata { dir, name, digest };
                if let Some(publisher) = publisher.upgrade() {
                    publisher.publish(&metadata)?;
                }
                Ok(Released {
                    dir: metadata.dir,
                    name: metadata.name,
                    digest,
                })
            })
            .await;
        Finished::Metadata(index, result)
    })
}

/// Validates a peer's shared metadata copy. The operation pins it through consumer completion.
fn offered<'r>(
    runtime: &'r rt::Context,
    exec: &Exec<'_>,
    index: usize,
    invocation: B3,
    file: crate::sys::fs::Lock,
) -> Beside<'r> {
    let (store, shared) = (exec.store.clone(), Arc::clone(&exec.shared));
    Box::pin(async move {
        let result = runtime
            .blocking(usize::MAX, move || {
                let operation = shared.operation()?;
                let metadata = store::claim::accept(&store, &operation, file)?.map(|(dir, metadata)| Released {
                    dir,
                    name: metadata.name,
                    digest: metadata.digest,
                });
                Ok((operation, metadata))
            })
            .await;
        Finished::Offered(index, invocation, result)
    })
}

/// Saves the compiler state of a published action beside its consumers. The build ends after it.
fn save(runtime: &rt::Context, (operation, slot): (Arc<store::Operation>, Arc<store::Slot>)) -> Beside<'_> {
    let tokens = runtime.tokens().clone();
    Box::pin(async move {
        // A slot that cannot retain its record is optional. The completed output still holds.
        let work = move || drop(operation.complete_slot(&slot, Some(&tokens)));
        runtime.blocking(usize::MAX, work).await;
        Finished::Removed
    })
}

impl<'p> Exec<'p> {
    /// What node `index` of the schedule runs: an action, else a node of a doc request when the request has steps,
    /// else a run unit.
    pub(super) fn runs(&self, index: usize) -> Runs {
        match index.checked_sub(self.lowering.len()) {
            None => Runs::Action,
            Some(at) if !self.lowering.steps.is_empty() => Runs::Doc(doc::Node::at(at, self.lowering.steps.len())),
            Some(test) => Runs::Test(test),
        }
    }

    /// The place in the log of each node, in plan order. The log names each action, run unit, and
    /// step of a doc request that `wanted` holds. An action that no step of a doc request needs is no action of the
    /// build, so the log does not name it. Neither does it name a node with no crate: the key, the seal, and the
    /// decision of a doc request.
    fn logged(&self, wanted: Option<&[bool]>) -> Vec<Option<u32>> {
        let mut places = 0;
        let names = self.names.read();
        (0..self.nodes())
            .map(|index| {
                if !wants(wanted, index) || krate(self, &names, index).is_none() {
                    return None;
                }
                places += 1;
                u32::try_from(places - 1).ok()
            })
            .collect()
    }

    /// The number of nodes of the schedule: each action and each run unit of the plan, then each step, the key, the seal,
    /// and the decision of a doc request.
    pub(super) fn nodes(&self) -> usize {
        self.lowering.len() + self.scheduled.len() + doc::nodes(self.lowering.steps.len())
    }

    /// Takes one step of the engine lane. A publication creates its records only when `record` holds, and then takes its
    /// directory from `unpublished`.
    async fn step<'r>(
        &mut self,
        runtime: &'r rt::Context,
        cx: &mut Cx<'_>,
        unpublished: &mut Unpublished,
        step: Step,
        record: bool,
    ) -> Stepped<'r> {
        match step {
            Step::Prepare(index, claim) => match self.prepare(cx, index, claim).await {
                Ok(Ok(done)) => Stepped::Done(index, done, End::Reused),
                Ok(Err(Pending::Claim(key))) => Stepped::Unclaimed(index, key),
                Ok(Err(Pending::Run(miss, why))) => Stepped::Miss(index, miss, why),
                Err(failure) => Stepped::Failed(index, failure),
            },
            Step::Observe(index, mut miss, (emitted, timing), (result, token)) => {
                let rejected =
                    result.status == Status::Exited(1) && self.records_errors(index) && !emitted.lint_failure();
                let (rendered, artifacts, info) = (emitted.rendered, emitted.artifacts, emitted.info);
                let unit = &self.units.units[self.lowering.unit(index).0];
                if result.status == Status::Exited(0)
                    && self.lowering.final_link(self.units, index)
                    && let Err(failure) = portable::loads(runtime, &self.names, unit, &artifacts).await
                {
                    return Stepped::Failed(index, failure);
                }
                let observed = match self.lowering.unit(index).1 {
                    true => match self.ran(cx, index, &mut miss, result).await {
                        Ok(Some((observed, said))) => {
                            self.rendered(cx, index, &said.warnings, None);
                            Ok((observed, said.warnings, Some(said.found)))
                        }
                        Ok(None) => {
                            self.restart_programs(cx, index, &miss).await;
                            return Stepped::Again(index);
                        }
                        Err(failure) => Err(failure),
                    },
                    false => {
                        let failed = result.status != Status::Exited(0);
                        let process = (info, &rendered[..], failed);
                        match self.observe(cx, index, &mut miss, process, Some(&result)).await {
                            Ok(Some(observed)) => Ok((observed, rendered, None)),
                            Ok(None) => return Stepped::Again(index),
                            Err(failure) => Err(failure),
                        }
                    }
                };
                let observed = match observed {
                    // A process that found another entry than a stat finds now saw it move.
                    Ok(((observed, purity, (traced, opens)), rendered, found)) => {
                        (self.drifted(cx, &miss, &observed, &opens).await).map(|drifted| {
                            (
                                (observed, purity),
                                rendered,
                                found,
                                traced.map(|path| (path, true)).or(drifted),
                            )
                        })
                    }
                    Err(failure) => Err(failure),
                };
                match observed {
                    Ok((observed, rendered, found, drifted)) => {
                        self.asked(cx, index, &observed.0);
                        let verified = drifted.is_none();
                        // A hidden write of the run can have moved it, so it shows no other writer.
                        let shown = !miss.left.hidden;
                        self.drift
                            .extend(drifted.map(|(path, moved)| (index, path, moved && shown)));
                        if rejected {
                            if !verified || observed.1 != store::Purity::Tracked {
                                return Stepped::Failed(index, Vec::new());
                            }
                            let rejection = Rejection {
                                miss: *miss,
                                observed: observed.0,
                                diagnostics: rendered,
                                duration: timing.0,
                            };
                            return Stepped::Reject(index, Box::new(rejection));
                        }
                        let (invocation, digest) = (miss.invocation, observed.0.digest());
                        if verified && let Some(notes) = miss.programs.take() {
                            let keep = move || super::programs::keep(notes, (invocation, digest));
                            // A busy publisher or a lost note costs a compile. The script result still stands.
                            drop(runtime.blocking(0, keep).await);
                        }
                        let released = (self.released[index].as_ref())
                            .filter(|released| released.dir == miss.dir)
                            .map(|released| (released.name.clone(), released.digest));
                        // Tools and team records verify the executable bytes, including files larger than one leaf.
                        let named = (self.tool != Some(index)
                            && miss.team.is_none()
                            && self.lowering.final_link(self.units, index)
                            && !matches!(observed.1, store::Purity::Impure(_)))
                        .then(|| store::key(&invocation, &digest));
                        let publication = Publication::new(
                            *miss,
                            observed,
                            (artifacts, rendered, timing),
                            found,
                            (verified, released, named, self.shares(index)),
                        );
                        if let Some(again) = self.again.get(&index) {
                            let (store, saved) = (self.store.clone(), Arc::clone(&again.saved));
                            let compare = move || (publication.miss.dir.clone(), publication.compare(&store, &saved));
                            let work = async move {
                                let _token = token;
                                Finished::Compared(index, runtime.blocking(usize::MAX, compare).await)
                            };
                            return Stepped::Publish(index, Box::pin(work));
                        }
                        let work = self.publish(runtime, publication, Some(token), record.then_some(unpublished));
                        Stepped::Publish(
                            index,
                            Box::pin(async move { Finished::Published(index, invocation, digest, work.await) }),
                        )
                    }
                    Err(failure) => Stepped::Failed(index, failure),
                }
            }
            Step::Reject(index, rejection) => {
                let Rejection {
                    miss,
                    observed,
                    diagnostics,
                    duration,
                } = *rejection;
                let saved = self
                    .record_errors(runtime, index, miss, observed, diagnostics, duration)
                    .await;
                Stepped::Failed(index, saved.err().unwrap_or_default())
            }
            Step::Failed(index, miss, (result, refused, missing)) => {
                match self.failed_run(cx, index, &miss, result, (&refused, &missing)).await {
                    Ok(None) => {
                        self.restart_programs(cx, index, &miss).await;
                        Stepped::Again(index)
                    }
                    Ok(Some(failed)) => Stepped::Failed(index, vec![failed]),
                    Err(failure) => Stepped::Failed(index, failure),
                }
            }
            Step::Doc(index, work) => Stepped::Doc(index, doc::step(self, cx, unpublished, index, work).await),
            Step::Tracer(_, send) => {
                send.send(self.traced_cases(cx).await);
                Stepped::Given
            }
            Step::Adopt(index, (invocation, observed), winner, listing) => {
                let winner = *winner;
                // A concurrent source rejection can never supply a consumer with compiler output.
                if winner.dir.is_empty() {
                    self.rendered(cx, index, &winner.diagnostics, Some(&winner.observed));
                    self.rejected.insert(index);
                    return Stepped::Failed(index, Vec::new());
                }
                let since = cx.mark();
                // The seal listed the output directory, so the outcome takes that listing and lists it no more.
                if let Some(listing) = listing {
                    cx.listed(self.store.path(&winner.dir), *listing).await;
                }
                // A warm build must check each shared file even when the first build linked it from scratch.
                if let Err(failure) = self.rewritten(cx, &winner, true).await {
                    return Stepped::Failed(index, failure);
                }
                let (key, tree) = (winner.publication_key(&invocation, &self.workspace), winner.tree);
                let record = key.unwrap_or_else(|| store::key(&invocation, &observed));
                if let Err(failure) = self.kept(cx, &record, &winner, true).await {
                    return Stepped::Failed(index, failure);
                }
                let set = winner.observed.path_set();
                let done = self.done(index, (invocation, observed), winner);
                match self
                    .remember_run(cx, index, (&done, key, tree), (&set, observed), since)
                    .await
                {
                    Ok(()) => Stepped::Done(index, done, End::Ran),
                    Err(failure) => Stepped::Failed(index, failure),
                }
            }
        }
    }
}

impl Exec<'_> {
    /// Keeps each question of the observed set `observed` of action `index` in the report of the build: each query that
    /// subrosa answered, and each Cargo file that it served.
    fn asked(&self, cx: &mut Cx<'_>, index: usize, observed: &store::Observed) {
        let mut questions = (observed.paths.iter())
            .filter(|(_, look, value)| *look == Look::Answer || *look == Look::Served && value.is_some())
            .peekable();
        if questions.peek().is_none() {
            return;
        }
        let (named, run) = (self.named(index), self.lowering.unit(index).1);
        let asked = questions.map(|(question, look, _)| Asked {
            package: named.package.clone(),
            version: named.version.clone(),
            run,
            question: question.to_string_lossy().into_owned(),
            served: *look == Look::Served,
        });
        report(cx, |report| report.asked.extend(asked));
    }
}

#[cfg(test)]
mod tests {
    /// A worker publishes independent metadata before a consumer opens it.
    /// The next compiler session replaces the slot name, as rustc does with a new file and a rename, and the published
    /// bytes and digest stay.
    /// The original file bytes supply the digest. The trace must name the file worker so a slow hash cannot
    /// block the root.
    #[test]
    fn metadata_hashing_runs_on_a_file_worker() {
        use std::{fs, sync::Weak};

        use crate::{digest::B3, sys::rt};

        let scratch = crate::scratch::Scratch::new("metadata-worker").unwrap();
        let path = scratch.join("lib.rmeta");
        let slot = scratch.join("metadata.rmeta");
        let trace = scratch.join("trace");
        let bytes = vec![b'm'; 128 * 1024];
        fs::write(&path, &bytes).unwrap();
        fs::hard_link(&path, &slot).unwrap();
        let (index, metadata) = rt::Runtime::new().unwrap().run(async |runtime| {
            runtime.start_trace(&trace).unwrap();
            let finished = super::digest(
                runtime,
                7,
                path.clone(),
                "out/1".into(),
                Weak::new(),
                #[cfg(target_os = "macos")]
                Some(std::sync::Arc::new(
                    crate::store::Store::new(scratch.join("store")).begin("worker").unwrap(),
                )),
                #[cfg(target_os = "macos")]
                None,
            )
            .await;
            assert!(runtime.end_trace().is_none());
            let super::Finished::Metadata(index, result) = finished else {
                panic!("metadata hashing returns its digest");
            };
            (index, result.unwrap())
        });
        let digest = B3::of(&bytes);
        assert_eq!(
            (index, metadata.dir.as_str(), metadata.name.as_str(), metadata.digest),
            (7, "out/1", "lib.rmeta", digest)
        );
        let next = scratch.join("metadata.rmeta.next");
        fs::write(&next, b"next compiler session").unwrap();
        fs::rename(&next, &slot).unwrap();
        assert_eq!(crate::sys::fs::digest(&path).unwrap(), digest);
        assert!(fs::metadata(&path).unwrap().permissions().readonly());
        let spans = rt::tests::spans(&fs::read(trace).unwrap());
        let jobs: Vec<_> = spans.iter().filter(|span| span.category == "job").collect();
        assert_eq!(
            jobs.iter().map(|span| span.name.as_str()).collect::<Vec<_>>(),
            ["state"]
        );
        let lane = jobs[0].lane;
        let thread = spans
            .iter()
            .find(|span| span.name == "thread_name" && span.lane == lane)
            .unwrap();
        assert_eq!(thread.args, [("name".to_owned(), "sr-worker".to_owned())]);
    }

    /// Contract: a metadata edge uses the producer's time before metadata. A full edge uses its whole duration. Catches
    /// whole-duration weights on metadata edges, which start code-generation-heavy libraries too early. Oracle
    /// (by hand, in seconds): `a` runs for 30 and produces metadata at 5. A chain of 20 needs only that
    /// metadata, so the path is 30. `b` runs 10, and a binary of 40 links it, so its path is 50.
    #[test]
    fn a_path_through_metadata_takes_the_time_before_the_metadata() {
        let dependents = [vec![(1, true)], vec![], vec![(3, false)], vec![]];
        let priorities = super::priorities(&[30, 20, 10, 40], &[5, 20, 10, 40], &dependents).unwrap();
        assert_eq!(priorities, [30, 20, 50, 40]);
    }
}
