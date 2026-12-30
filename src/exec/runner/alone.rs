//! The cases that run alone: each case of a libtest binary in its own process, with its own grant and its own trace.

use super::{
    Alone, Blob, Case, CaseMemory, Differed, Draft, Entropy, Fresh, Grant, LaunchResult, PaidCase, Places, Ready,
    Recorded, Room, Slots, Streamed, TestAdmission, Tested, Verified, blobs, executed, history, observed, outcome,
    outcomes, timed_out, unmarked, unstarted,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    exec::{
        Feed,
        action::Stop,
        reuse::{self, Decision, Origin, Reason, Why},
        trace,
    },
    model::hash::FastSet,
    project::{CaseSettings, TestSettings},
    store::{Observed, Operation, Records, Store},
    sys::{
        process::{self, ProcessSpec, Status},
        rt::{self, Token},
    },
};
use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    collections::VecDeque,
    ffi::{OsStr, OsString},
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};

/// How [`each`] runs each case of a libtest binary alone. `spec` is the spec of the run, with the arguments of the run.
/// `named` holds each case that a word of those arguments names, and `exact` is whether they hold `--exact`. `settings`
/// is the root `[test]`. `root` holds the settings of the root, and `cases` the settings of each case when a group can
/// take one. `shown` is whether the output of each case shows (`--no-capture`). A case of a group takes a place of
/// `places`. Then it asks for a grant of its own through the queue of `ready`, as the run unit at its index. `jobs` is
/// the most cases of a group with no `threads` that start at once.
pub(super) struct Lone<'s> {
    pub(super) admission: TestAdmission<'s>,
    pub(super) spec: &'s ProcessSpec,
    pub(super) inputs: reuse::Inputs<'s>,
    pub(super) named: Vec<String>,
    pub(super) exact: bool,
    pub(super) settings: &'s TestSettings,
    pub(super) root: CaseSettings,
    pub(super) cases: Vec<CaseSettings>,
    /// One previous result per inventory position, absent when the history has no match.
    pub(super) records: Vec<Option<&'s Recorded>>,
    pub(super) room: &'s Room,
    pub(super) shown: bool,
    pub(super) halt: Option<Arc<AtomicBool>>,
    pub(super) feed: Option<Arc<Feed>>,
    /// Whether the run verifies the passes that it could reuse, which each JSON record of a case names.
    pub(super) verifying: bool,
    pub(super) places: &'s Places,
    pub(super) ready: (&'s RefCell<Vec<Ready>>, usize),
    pub(super) jobs: usize,
    /// The launch key of each case that needs tracing.
    pub(super) firsts: Vec<Option<B3>>,
    pub(super) traced: Option<reuse::Traced>,
    /// The seed that each case of the run is given, by its place: that of `--seed`, of its failed run under
    /// `--failed`, or of its reused pass under `--verify-reuse`. A traced case with none draws a new seed for each of its
    /// processes.
    pub(super) seeds: Vec<Option<u64>>,
    /// The record of each case whose reused pass runs fresh under `--verify-reuse`, by its place, with the inputs that
    /// its trace observed.
    pub(super) verified: Vec<Option<(Origin, Observed)>>,
    pub(super) draft: Option<&'s Draft>,
}

impl Lone<'_> {
    fn of(&self, at: usize) -> CaseSettings {
        self.cases.get(at).copied().unwrap_or(self.root)
    }

    /// The case at `at` as [`alone`] runs it ([`Lonely`]).
    fn case<'n>(&'n self, name: &'n str, at: usize, named: &str) -> Lonely<'n> {
        let unit = format!("`{name}` of {named}");
        let first = self.firsts.get(at).copied().flatten();
        let peak = self.records[at].and_then(|record| record.peak);
        let seed = self.seeds.get(at).copied().flatten();
        let verified = self.verified.get(at).and_then(Option::as_ref);
        (name, unit, self.of(at), peak, first, seed, verified)
    }

    /// The final result of the case at `at`, whose decision before its run was `decision`.
    fn ended(&self, at: usize, ran: Ran, decision: Option<&Decision>) -> One {
        let settings = self.of(at);
        let decision = decision.cloned().map(|mut decision| {
            if let Some(why) = ran.why.filter(|_| ran.flaky.is_none()) {
                decision.end(why);
                if ran.key.is_none() && ran.case == Case::Passed && matches!(ran.status, Ok(Status::Exited(0))) {
                    decision.launch = self.firsts[at];
                }
            }
            let left = history::left(ran.key, ran.case, &decision, self.records[at]);
            let unsteady = |before: &Recorded| ran.case == Case::Passed && before.unsteady(left.as_ref(), ran.case);
            if ran.flaky.is_some() || self.records[at].is_some_and(unsteady) {
                decision.end((Reason::Flaky, None));
            }
            decision
        });
        let slow = (settings.slow)
            .filter(|&(slow, _)| ran.slowest > Duration::from_secs(slow.into()))
            .map(|(slow, group)| (slow, self.settings.table(group), ran.slowest));
        let [stdout, stderr] = ran.output;
        One {
            outcome: ran.case,
            decision,
            // A verification can run a case once more than its settings allow.
            flaky: (ran.flaky).map(|attempt| (attempt, settings.retries.saturating_add(1).max(attempt))),
            verified: ran.verified.map(|(origin, differed)| Verified {
                case: at,
                origin,
                differed,
            }),
            alone: Alone {
                case: at,
                status: ran.status,
                duration: crate::sys::rt::micros(ran.duration),
                peak: ran.peak,
                own: !settings.grouped(),
                oom: ran.oom,
                slow,
                leaked: ran.leaked,
                key: ran.key,
                entropy: ran.entropy,
                stdout,
                stderr,
                kept: ran.kept,
            },
        }
    }

    /// Whether no case may start: after the first failure under `--fail-fast`, or after a process that subrosa stopped.
    fn halted(&self, stopped: &Cell<bool>) -> bool {
        stopped.get() || self.halt.as_ref().is_some_and(|halt| halt.load(Ordering::Relaxed))
    }
}

/// The final result of one case that ran alone. Its `decision` replaces the one before its run, and `flaky` holds the
/// attempt that passed and the attempts that its settings allow.
struct One {
    outcome: Case,
    decision: Option<Decision>,
    flaky: Option<(u32, u32)>,
    verified: Option<Verified>,
    alone: Alone,
}

/// Runs the case `name` of a group on a grant of its own. It waits for a place of the group of
/// its `threads`, then asks for a grant of its `cores`, else of one token. So it holds no token while it waits. It
/// returns its grant, then its place. `None` when no case may start by then, or when the scheduler gives no grant.
async fn grouped(
    (runtime, stop, stopped): (&rt::Context, &Stop, &Cell<bool>),
    lone: &Lone<'_>,
    case: Lonely<'_>,
    blobs: (Store, Option<Arc<Operation>>),
) -> Option<Ran> {
    let settings = case.2;
    let places = settings.threads.and_then(|(group, _)| lone.places[group].clone());
    let place = match places {
        Some(places) => Some(places.acquire_owned().await.ok()?),
        None => None,
    };
    if lone.halted(stopped) {
        return None;
    }
    let (send, mut receive) = rt::channel();
    let (ready, test) = lone.ready;
    ready.borrow_mut().push(Ready {
        test,
        slots: Slots::Cases {
            most: Some(settings.tokens()),
            whole: true,
        },
        token: None,
        send,
    });
    let grant = receive.next().await?;
    if lone.halted(stopped) {
        return None;
    }
    let first = lone
        .admission
        .process(&grant.tokens[0], stop, case.0, &lone.spec.program)
        .await;
    let ran = alone((runtime, stop, &grant.tokens[0]), lone, case, first, blobs).await;
    drop((grant, place));
    Some(ran)
}

/// Runs each selected libtest case in its own process. A shared root selects ungrouped cases across its ready binaries.
/// A nested command uses the tokens of its inherited grant. It returns each idle token and its thread place.
/// Each case of a group runs on a grant of its own ([`grouped`]). The cases of a group start in the order of the list,
/// at most as many at once as their group has places, or `jobs` for a group with no `threads`.
/// The run takes the status of the first case that subrosa stopped, else that of the first case that failed. After a
/// process that subrosa stopped, no process starts, and each chosen case that did not run fails.
pub(super) async fn each(
    (runtime, stop, mut held): (&rt::Context, &Stop, Grant),
    lone: &Lone<'_>,
    tested: &mut Tested,
    chosen: Vec<usize>,
    blobs: (Store, Option<Arc<Operation>>),
) {
    let (named, suite) = (tested.named(), tested.suite());
    let cases = &tested.cases;
    let mut results: Vec<Option<One>> = cases.iter().map(|_| None).collect();
    // The JSON records take the cases in inventory order, so each case goes out once each earlier one is final.
    let mut due = vec![false; cases.len()];
    for &at in &chosen {
        due[at] = true;
    }
    let mut next = 0;
    let unit = std::cell::LazyCell::new(|| Arc::new((tested.package.clone(), tested.shown().to_owned(), tested.kind)));
    let mut stream = |results: &[Option<One>]| {
        let Some(feed) = &lone.feed else { return };
        let end = (next + feed.room(lone.ready.1)).min(due.len());
        while next < end && (!due[next] || results[next].is_some()) {
            let (name, outcome) = &tested.cases[next];
            let one = results[next].as_ref();
            let outcome = one.map_or(*outcome, |one| one.outcome);
            let decision = one
                .and_then(|one| one.decision.as_ref())
                .or_else(|| tested.decisions.get(next))
                .unwrap_or(&tested.decision);
            let pass = tested
                .reused
                .binary_search_by_key(&next, |(case, ..)| *case)
                .ok()
                .map(|i| tested.reused[i]);
            let alone = one.map(|one| &one.alone);
            feed.case(Streamed {
                unit: Arc::clone(&unit),
                verifying: lone.verifying,
                name: name.clone(),
                outcome,
                alone: alone.map(Into::into),
                origin: pass.map(|(_, origin, _)| origin),
                differed: one
                    .and_then(|one| one.verified.as_ref())
                    .map(|check| check.differed.is_some()),
                decision: decision.clone(),
                seed: tested.case_seed(outcome, alone, pass.and_then(|(_, _, seed)| seed)),
            });
            next += 1;
        }
    };
    let (groups, mut own): (Vec<usize>, Vec<usize>) = chosen.into_iter().partition(|&at| lone.of(at).grouped());
    // Give the first places to previous failures and then to cases with a changed input.
    // Start the longest remaining work first. Equal keys keep inventory order.
    own.sort_by_key(|&at| {
        let record = lone.records[at];
        let failed = record.is_some_and(|line| line.outcome == Case::Failed);
        let changed = tested
            .decisions
            .get(at)
            .is_some_and(|decision| decision.input.is_some());
        Reverse((failed, changed, record.and_then(|line| line.micros)))
    });
    let queue: super::dispatch::Queue = Rc::new(RefCell::new(
        own.into_iter()
            .map(|at| (at, lone.admission.key(&cases[at].0)))
            .collect(),
    ));
    let mut choosing: Option<Choice<'_>> = None;
    let (mut unstarted, stopped) = (Vec::new(), Cell::new(false));
    let mut running: Vec<Piece<'_>> = Vec::new();
    let mut queues: Vec<Queued> = Vec::new();
    for at in groups {
        let (group, most) = match lone.of(at).threads {
            Some((group, threads)) => (Some(group), usize::try_from(threads).unwrap_or(usize::MAX)),
            None => (None, lone.jobs),
        };
        match queues.iter_mut().find(|queued| queued.group == group) {
            Some(queued) => queued.cases.push_back(at),
            None => queues.push(Queued {
                group,
                most,
                started: 0,
                cases: VecDeque::from([at]),
            }),
        }
    }
    let mut busy = 0;
    let mut more: Option<Growth> = None;
    std::future::poll_fn(|cx| {
        loop {
            for queued in &mut queues {
                while !lone.halted(&stopped)
                    && queued.started < queued.most
                    && let Some(at) = queued.cases.pop_front()
                {
                    let case = grouped(
                        (runtime, stop, &stopped),
                        lone,
                        lone.case(&cases[at].0, at, &named),
                        blobs.clone(),
                    );
                    running.push(Box::pin(async move { (at, case.await, false) }));
                    queued.started += 1;
                }
            }
            // An own case waits, and each token of the grant runs a case: the grant takes one more token as one comes free,
            // up to its count, behind each older waiter.
            if !queue.borrow().is_empty()
                && !lone.halted(&stopped)
                && busy == held.tokens.len()
                && held.tokens.len() < held.count
            {
                let growth = more.get_or_insert_with(|| {
                    let first = held.tokens[0].retained();
                    let cap = held.cap.as_ref().map(|permit| Arc::clone(permit.semaphore()));
                    Box::pin(async move {
                        let place = match cap {
                            Some(cap) => Some(cap.acquire_owned().await.map_err(std::io::Error::other)?),
                            None => None,
                        };
                        Ok(first.more().await?.map(|token| (token, place)))
                    })
                });
                if let Poll::Ready(grown) = growth.as_mut().poll(cx) {
                    more = None;
                    match grown {
                        Ok(Some((token, place))) => {
                            if let Some(place) = place {
                                held.cap
                                    .as_mut()
                                    .expect("growth belongs to the same thread cap")
                                    .merge(place);
                            }
                            held.tokens.push(token);
                        }
                        // A grant that takes no token runs its cases on the tokens that it holds.
                        Ok(None) | Err(_) => held.count = held.tokens.len(),
                    }
                }
            } else {
                more = None;
            }
            let places = if lone.admission.dispatch.is_some() {
                lone.jobs
            } else {
                held.tokens.len()
            };
            while !lone.halted(&stopped) && busy < places && !queue.borrow().is_empty() {
                let choice = choosing.get_or_insert_with(|| {
                    Box::pin(select(
                        runtime,
                        lone,
                        stop,
                        held.tokens.first().map(Token::retained),
                        &queue,
                    ))
                });
                let Poll::Ready((at, place)) = choice.as_mut().poll(cx) else {
                    break;
                };
                choosing = None;
                let (case, blobs) = (lone.case(&cases[at].0, at, &named), blobs.clone());
                running.push(Box::pin(async move {
                    let ran = match place {
                        Ok((cpu, child)) => alone((runtime, stop, &cpu), lone, case, Ok(child), blobs).await,
                        Err(status) => Ran::new(status),
                    };
                    (at, Some(ran), true)
                }));
                busy += 1;
            }
            let before = running.len();
            running.retain_mut(|piece| match piece.as_mut().poll(cx) {
                Poll::Ready((at, done, own)) => {
                    busy -= usize::from(own);
                    let group = lone.of(at).threads.map(|(group, _)| group);
                    if let Some(queued) = queues.iter_mut().find(|queued| !own && queued.group == group) {
                        queued.started -= 1;
                    }
                    let Some(done) = done else {
                        unstarted.push(at);
                        return false;
                    };
                    let done = lone.ended(at, done, tested.decisions.get(at));
                    if matches!(done.alone.status, Ok(Status::Cancelled | Status::CaptureFailed)) {
                        stopped.set(true);
                    }
                    if let Some(halt) = lone.halt.as_ref().filter(|_| done.outcome == Case::Failed) {
                        halt.store(true, Ordering::Relaxed);
                    }
                    if let Some(feed) = &lone.feed {
                        let outcome = outcome(done.outcome, done.flaky.is_some());
                        feed.ended(|| suite.clone(), &cases[at].0, outcome, Some(done.alone.duration));
                    }
                    results[at] = Some(done);
                    false
                }
                Poll::Pending => true,
            });
            // Each token above the running own cases goes back, so a process in cleanup keeps only its own token.
            if queue.borrow().is_empty() || lone.halted(&stopped) {
                choosing = None;
                while held.tokens.len() > busy
                    && let Some(token) = held.tokens.pop()
                {
                    token.give_back();
                }
                if let Some(cap) = held.cap.as_mut().filter(|cap| cap.num_permits() > busy) {
                    drop(cap.split(cap.num_permits() - busy));
                }
            }
            if running.len() == before {
                break;
            }
        }
        stream(&results);
        if running.is_empty() && choosing.is_none() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    drop(choosing);
    drop(running);
    // A case that did not start after a stop fails. After a failure under `--fail-fast`, it did not start.
    let queued = queues.into_iter().flat_map(|queued| queued.cases);
    for at in queue
        .borrow_mut()
        .drain(..)
        .map(|(at, _)| at)
        .chain(unstarted)
        .chain(queued)
    {
        tested.cases[at].1 = if stopped.get() { Case::Failed } else { Case::Unstarted };
    }
    for (at, one) in results.into_iter().enumerate().filter_map(|(at, one)| Some((at, one?))) {
        tested.cases[at].1 = one.outcome;
        if let Some((decision, now)) = tested.decisions.get_mut(at).zip(one.decision) {
            *decision = now;
        }
        let name = &tested.cases[at].0;
        (tested.flaky).extend(one.flaky.map(|(attempt, total)| (name.clone(), attempt, total)));
        tested.verified.extend(one.verified);
        tested.alone.push(one.alone);
    }
    let stopped =
        (tested.alone.iter()).find(|alone| matches!(alone.status, Ok(Status::Cancelled | Status::CaptureFailed)));
    let failed = (tested.alone.iter()).find(|alone| tested.cases[alone.case].1 == Case::Failed);
    tested.status = stopped
        .or(failed)
        .map_or(Ok(Status::Exited(0)), |alone| alone.status.clone());
}

/// One free local place has at most one outstanding memory request. Only its selected case leaves the queue.
async fn select(
    runtime: &rt::Context,
    lone: &Lone<'_>,
    stop: &Stop,
    token: Option<Token>,
    queue: &super::dispatch::Queue,
) -> (usize, LaunchResult<super::dispatch::Place>) {
    let preferred = queue.borrow()[0].1;
    let result = if let Some((dispatch, cap)) = lone.admission.dispatch {
        rt::until(stop.wait(), dispatch.select(runtime, lone.admission, cap, queue))
            .await
            .map_err(|()| Ok(Status::Cancelled))
            .and_then(|chosen| chosen.map_err(|error| Err(unstarted(&lone.spec.program, &error))))
    } else {
        let token = token.expect("the binary holds its own grant");
        lone.admission
            .process_key(&token, stop, preferred, &lone.spec.program)
            .await
            .map(|child| (preferred, (token, child)))
    };
    let mut queue = queue.borrow_mut();
    let index = match &result {
        Ok((key, _)) if *key != preferred => queue
            .iter()
            .position(|&(_, case)| case == *key)
            .expect("the selected case belongs to this binary"),
        _ => 0,
    };
    let (at, _) = queue.remove(index).expect("a selected case is queued");
    (at, result.map(|(_, place)| place))
}

type Choice<'r> = Pin<Box<dyn Future<Output = (usize, LaunchResult<super::dispatch::Place>)> + 'r>>;

/// A case of [`Lone`] as [`alone`] runs it: its name, its sentence, its settings, its recorded peak, its first key with
/// whether it runs traced, the seed that it is given, and the record of the pass that it verifies.
type Lonely<'n> = (
    &'n str,
    String,
    CaseSettings,
    Option<u64>,
    Option<B3>,
    Option<u64>,
    Option<&'n (Origin, Observed)>,
);

/// The cases of a group of [`each`] that wait to start, by the group of their places (`None` for a group with no
/// `threads`). At most `most` of them start at once, and `started` of them run or wait for their grant.
struct Queued {
    group: Option<usize>,
    most: usize,
    started: usize,
    cases: VecDeque<usize>,
}

/// The run of one case of [`each`], with the index of its case, and whether it ran on the grant of the run. `None` for
/// a case of a group that did not start.
type Piece<'r> = Pin<Box<dyn Future<Output = (usize, Option<Ran>, bool)> + 'r>>;

/// The request of a grant of [`each`] for one more token ([`Token::more`]).
type Growth = Pin<Box<dyn Future<Output = std::io::Result<Option<ExtraThread>>>>>;
type ExtraThread = (Token, Option<tokio::sync::OwnedSemaphorePermit>);

/// What the processes of one case gave: its outcome, the attempt that passed after a failure, the key and the entropy of
/// its last run, how its last process ended, the time of its processes and of the longest one, their highest peak
/// footprint, the peak of a tree that the kernel killed for memory before the case ran once more alone, and the output
/// of its last process. A case that verifies a reused pass also gives the record of that pass, and how its run differed
/// from it.
pub(super) struct Ran {
    case: Case,
    flaky: Option<u32>,
    leaked: bool,
    /// The full key of its last run, when that run was traced and its trace can key it.
    key: Option<B3>,
    why: Option<Why>,
    entropy: Option<Entropy>,
    status: Result<Status, Diagnostic>,
    duration: Duration,
    slowest: Duration,
    peak: Option<u64>,
    oom: Option<u64>,
    output: [Option<Blob>; 2],
    verified: Option<(Origin, Option<Differed>)>,
    kept: Option<PathBuf>,
}

impl Ran {
    fn new(status: Result<Status, Diagnostic>) -> Self {
        Self {
            case: Case::Failed,
            flaky: None,
            leaked: false,
            key: None,
            why: None,
            entropy: None,
            status,
            duration: Duration::ZERO,
            slowest: Duration::ZERO,
            peak: None,
            oom: None,
            output: [None, None],
            verified: None,
            kept: None,
        }
    }
}

/// Limit the extra length of a Unix socket path to a slash and six hex digits.
/// Start adjacent processes 4096 names apart. Only an exclusive create claims a name.
pub(super) fn private_temporary() -> Result<PathBuf, (PathBuf, std::io::Error)> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    #[cfg(target_os = "macos")]
    let root = rt::short_temporary()?.unwrap_or_else(std::env::temp_dir);
    #[cfg(not(target_os = "macos"))]
    let root = std::env::temp_dir();
    #[cfg(unix)]
    use std::os::unix::fs::DirBuilderExt;
    let builder = &mut std::fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    let start = std::process::id() << 12;
    let mut remaining = 4096;
    loop {
        remaining -= 1;
        let id = start.wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed)) & 0xff_ffff;
        let temporary = root.join(format!("{id:06x}"));
        match builder.create(&temporary) {
            Ok(()) => return Ok(temporary),
            Err(error) if remaining > 0 && error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err((temporary, error)),
        }
    }
}

/// Removes `temporary`, the private directory of a test process. When the test `failed` and left a file there, the
/// directory stays for its reader, as the files of each test stay under Cargo. Then this gives its path.
async fn cleared(runtime: &rt::Context, temporary: PathBuf, failed: bool) -> Option<PathBuf> {
    let clear = move || match std::fs::remove_dir(&temporary) {
        Ok(()) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) if failed => Some(temporary),
        Err(_) => {
            // Keep the test result if cleanup leaves files on disk.
            drop(std::fs::remove_dir_all(temporary));
            None
        }
    };
    runtime.blocking(0, clear).await
}

/// Runs the case `name` of `lone` alone ([`alone_args`]) with its `settings` and its recorded `peak`. A case that fails
/// runs again, up to `retries` times, unless subrosa stopped its process. The output of the last process becomes blobs
/// of the store when the case failed or the output shows. Each case runs with a private temporary directory, which goes
/// when the case ends ([`cleared`]). Under `cargo test` all tests of a binary share one process, so a test that names
/// its files by a count of its process, as ripgrep does, then meets no file of another case.
async fn alone(
    (runtime, stop, token): (&rt::Context, &Stop, &Token),
    lone: &Lone<'_>,
    case: Lonely<'_>,
    first: LaunchResult<Token>,
    blobs: (Store, Option<Arc<Operation>>),
) -> Ran {
    let tokens = if case.2.grouped() { case.2.tokens() } else { 1 };
    let memory = lone.admission.room(lone.room, case.3, (tokens, lone.jobs));
    let paid = match first {
        Ok(child) => memory.place(runtime, stop, child, false).await,
        Err(status) => Err(status),
    };
    let first = match paid {
        Ok(child) => child,
        Err(status) => return Ran::new(status),
    };
    let temporary = match runtime.blocking(0, private_temporary).await {
        Ok(temporary) => temporary,
        Err((temporary, error)) => {
            return Ran::new(Err(unstarted(&temporary, &error)));
        }
    };
    let mut ran = attempts_alone((runtime, stop, token), lone, case, (memory, first), (blobs, &temporary)).await;
    let failed = ran.case == Case::Failed && !matches!(ran.status, Ok(Status::Cancelled | Status::CaptureFailed));
    ran.kept = cleared(runtime, temporary, failed).await;
    ran
}

/// The arguments that select the case `name` alone, after the arguments of its run: `--exact` unless `exact` holds,
/// the name, then `--skip` with each other case of `named`, the cases that a word of the arguments names.
pub(super) fn alone_args<'a>(
    (exact, named): (bool, &'a [String]),
    name: &'a str,
) -> impl Iterator<Item = &'a OsStr> + Clone {
    let skipped = named.iter().filter(move |other| *other != name);
    (!exact)
        .then_some(OsStr::new("--exact"))
        .into_iter()
        .chain([OsStr::new(name)])
        .chain(skipped.flat_map(|other| [OsStr::new("--skip"), OsStr::new(other)]))
}

/// The attempts of the case `name` of [`alone`], with `temporary` as its temporary directory. The case holds the units
/// of its bytes for each attempt. A tree that the kernel killed for memory runs once more,
/// alone, before any retry. A second such end fails the case with SR5069. Each attempt of a traced case runs as
/// [`trace_case`] gives it, with the seed that the case is given, and the trace of its last attempt gives its full key
/// ([`keyed`]). A case that verifies the reused pass `verified` runs fresh. When its first process does not pass, it
/// runs at least once more, so that a pass then names it flaky. Then the output of each process stays, the trace of the
/// last one compares with that of the record, and the record goes, so that it grants no later reuse.
async fn attempts_alone(
    (runtime, stop, token): (&rt::Context, &Stop, &Token),
    lone: &Lone<'_>,
    (name, unit, settings, _, first, given, verified): Lonely<'_>,
    (memory, child): (CaseMemory<'_>, PaidCase),
    (blobs, temporary): ((Store, Option<Arc<Operation>>), &Path),
) -> Ran {
    let (mut spec, store) = (lone.spec.clone(), blobs.0.clone());
    with_temporary(&mut spec, temporary);
    spec.args
        .extend(alone_args((lone.exact, &lone.named), name).map(OsStr::to_owned));
    let traced = (lone.traced.as_ref()).zip(first);
    let mut ran = Ran::new(Ok(Status::Exited(0)));
    let mut first_child = Some(child);
    spec.deadline = settings.timeout.map(|(seconds, _)| Duration::from_secs(seconds.into()));
    let least = if verified.is_some() { 2 } else { 1 };
    let total = settings.retries.saturating_add(1).max(least);
    let (mut attempt, mut failed, mut earlier) = (1, None, Ok([None, None]));
    loop {
        let child = match first_child.take() {
            Some(child) => child,
            None => match memory
                .process((runtime, stop, token), name, &spec.program, ran.oom.is_some())
                .await
            {
                Ok(child) => child,
                Err(status) => {
                    ran.status = status;
                    return ran;
                }
            },
        };
        let run = match traced {
            Some((traced, _)) => match trace_case(runtime, traced, &mut spec, temporary, (given, &unit)).await {
                Ok(run) => Some(run),
                Err(status) => {
                    ran.status = status;
                    return ran;
                }
            },
            None => None,
        };
        let seed = run.as_ref().and_then(|(_, seed)| *seed);
        let (begun, started) = (Instant::now(), crate::sys::fs::changes_from());
        let result = executed((runtime, stop, &child.0), &spec, (true, lone.draft)).await;
        drop(child);
        let elapsed = begun.elapsed();
        ran.duration += elapsed;
        ran.slowest = ran.slowest.max(elapsed);
        let result = match result {
            Ok(result) => result,
            Err(status) => {
                ran.status = status;
                return ran;
            }
        };
        (ran.leaked, ran.peak) = (ran.leaked | result.leaked, ran.peak.max(observed(&result)));
        // The units of each other start go first, so the case waits for each unit with none of its own.
        if result.memory.oom && !result.memory.limited && ran.oom.is_none() {
            ran.oom = Some(result.memory.peak);
            continue;
        }
        let mut cases = [(name.to_owned(), Case::Filtered)];
        outcomes(&mut cases, &result);
        let stopped = matches!(result.status, Status::Cancelled | Status::CaptureFailed);
        if cases[0].1 == Case::Failed && attempt < total && !stopped {
            if verified.is_some() && attempt == 1 {
                earlier = self::blobs(runtime, result, blobs.clone()).await;
            }
            attempt += 1;
            ran.flaky = Some(attempt);
            failed = seed;
            continue;
        }
        ran.case = cases[0].1;
        ran.flaky = ran.flaky.filter(|_| ran.case == Case::Passed);
        let differed = verified.is_some() && !stopped && (ran.case != Case::Passed || ran.flaky.is_some());
        ran.status = match (result.status, settings.timeout) {
            _ if result.memory.oom => Err(out_of_memory(&unit, result.memory.peak)),
            (Status::Deadline, Some((timeout, group))) => {
                let stopped = "subrosa stopped it, and each test that had not ended failed";
                Err(timed_out(&unit, (timeout, ""), &lone.settings.table(group), stopped))
            }
            (status, _) => Ok(status),
        };
        if ran.case == Case::Failed || lone.shown || differed {
            match self::blobs(runtime, result, blobs).await {
                Ok(output) => ran.output = output,
                Err(error) => ran.status = Err(error),
            }
        }
        let mut fresh = None;
        if let (Some((traced, first)), Some((records, _)), false) = (traced, run, stopped) {
            let passed = ran.case == Case::Passed && ran.flaky.is_none() && matches!(ran.status, Ok(Status::Exited(0)));
            let micros = crate::sys::rt::micros(ran.duration);
            let (keyed, entropy, why) = keyed(
                (runtime, &store, lone.inputs),
                (traced, first, records),
                (passed, micros, ran.leaked, verified.map(|(origin, _)| origin.key)),
                (started, temporary, seed),
            )
            .await;
            ran.why = Some(why);
            ran.key = keyed.as_ref().ok().map(|(key, _)| *key);
            fresh = Some(keyed.map(|(_, observed)| observed));
            ran.entropy = entropy.map(|entropy| Entropy { failed, ..entropy });
        }
        if let Some((origin, was)) = verified.filter(|_| !stopped) {
            let differed = differed.then(|| Differed {
                outcome: if ran.case == Case::Passed {
                    Fresh::Flaky
                } else {
                    Fresh::Failed
                },
                inputs: fresh
                    .unwrap_or(Err((Reason::Untraced, None)))
                    .map(|now| reuse::differences(was, &now))
                    .map_err(reuse::said),
                first: earlier.unwrap_or_else(|error| {
                    ran.status = Err(error);
                    [None, None]
                }),
                outputs: Vec::new(),
            });
            if differed.is_some() {
                let (store, key) = (store.clone(), origin.key);
                runtime.blocking(0, move || store.forget(&key)).await;
            }
            if differed.is_some() || ran.key == Some(origin.key) {
                ran.verified = Some((*origin, differed));
            }
        }
        return ran;
    }
}

/// `spec` with `temporary` as its temporary directory, in place of that of subrosa, and with an empty
/// `RUSTC_WRAPPER`. A Cargo that the process starts then runs no wrapper of rustc that its configuration names. The
/// server of such a wrapper (`sccache`) outlives the process and keeps `temporary`, which subrosa removes, and each
/// later compile of the user through that server then fails.
fn with_temporary(spec: &mut ProcessSpec, temporary: &Path) {
    spec.env.extend(
        reuse::TEMPORARY
            .iter()
            .map(|name| (OsString::from(name), temporary.as_os_str().to_owned())),
    );
    spec.env.push(("RUSTC_WRAPPER".into(), OsString::new()));
}

/// The process `spec` under the trace of `traced`, with `temporary` as its temporary directory ([`with_temporary`]),
/// and its records in a new directory of the operation. It takes the seed `given`, else a new seed from the entropy of
/// the host. A host that gives none leaves the process with no seed, so the entropy of the host serves it and marks its
/// trace. Gives the directory of its records, and its seed.
async fn trace_case(
    runtime: &rt::Context,
    traced: &reuse::Traced,
    spec: &mut ProcessSpec,
    temporary: &Path,
    (given, unit): (Option<u64>, &str),
) -> LaunchResult<(Records, Option<u64>)> {
    let operation = Arc::clone(&traced.operation);
    let records = (runtime.blocking(0, move || operation.records()).await)
        .map_err(|error| Err(unstarted(&traced.operation.reports(), &error)))?;
    let mut bytes = [0; 8];
    let seed = given.or_else(|| crate::sys::entropy::fill(&mut bytes).then(|| u64::from_le_bytes(bytes)));
    let entropy = seed.map(|seed| trace::Seed { seed, case: unit });
    let test = Some((temporary, traced.top.as_deref().unwrap_or(&traced.root)));
    spec.observation = Some((traced.tracer).observation(&records.prefix(), (None, None, test), entropy));
    Ok((records, seed))
}

/// A shared process keeps its private environment when a saved exclusion omits the trace.
/// Its tree holds the optional tracer, the first key, the private temporary
/// directory, the seed that it is given, and its name in a sentence, which keys its entropy. It keeps the directory of
/// the records, the seed, and the start of its last process.
pub(super) struct Tree {
    trace: Option<(reuse::Traced, B3, Option<u64>)>,
    temporary: Option<PathBuf>,
    unit: String,
    last: Option<(Records, Option<u64>, i64)>,
}

/// The reused pass that a run of one process runs fresh (`--verify-reuse`), traced or not: its record, the inputs that
/// its trace observed, the name of each case that it passed, and the store and the operation that keep the output of
/// the first fresh process. Then what the first process gave: its output, once a second process runs, and its status
/// when it ended with another status than 0 while no case of it failed.
pub(super) struct Verifying {
    pub(super) origin: Origin,
    pub(super) observed: Observed,
    pub(super) passes: Vec<String>,
    pub(super) blobs: (Store, Option<Arc<Operation>>),
    pub(super) earlier: Result<[Option<Blob>; 2], Diagnostic>,
    pub(super) ended: Option<Status>,
}

impl Verifying {
    /// Compares each case of the pass with what the fresh run of `tested` gave it, with the trace `fresh` of its last
    /// process. A case that passed with no retry agrees. A case that failed, or that passed on a retry, differed. So
    /// does each case of a first process that ended with another status than 0 while no case failed: the pass of the
    /// record ended with 0. A case with no line of the fresh run differed too, and fails. Then the record goes, so that
    /// it grants no later reuse.
    pub(super) async fn end(self, runtime: &rt::Context, fresh: Result<Observed, Why>, tested: &mut Tested) {
        let Self {
            origin,
            observed,
            passes,
            blobs: (store, _),
            earlier,
            ended,
        } = self;
        let inputs = (fresh.map(|now| reuse::differences(&observed, &now))).map_err(reuse::said);
        // The status of the last process decides before a failed keep of the first output takes its place.
        let clean = matches!(tested.status, Ok(Status::Exited(0)));
        let first = earlier.unwrap_or_else(|error| {
            tested.status = Err(error);
            [None, None]
        });
        // Two cases can have one name ([`outcomes`]), and each pass is one of them.
        let mut places = FastSet::default();
        for name in passes {
            let found = (tested.cases.iter().enumerate())
                .position(|(at, (case, _))| unmarked(case) == unmarked(&name) && !places.contains(&at));
            let at = found.unwrap_or_else(|| {
                tested.cases.push((name, Case::Failed));
                tested.cases.len() - 1
            });
            places.insert(at);
            let flaky = (tested.flaky.iter()).any(|(case, ..)| *case == tested.cases[at].0);
            let outcome = match (found, tested.cases[at].1) {
                (Some(_), Case::Passed) if flaky => Some(Fresh::Flaky),
                (Some(_), Case::Passed) => ended.map(|first| Fresh::Ended { first, flaky: clean }),
                (Some(_), Case::Failed) => Some(Fresh::Failed),
                _ => {
                    tested.cases[at].1 = Case::Failed;
                    Some(Fresh::Absent)
                }
            };
            let differed = outcome.map(|outcome| Differed {
                outcome,
                inputs: inputs.clone(),
                first: first.clone(),
                outputs: Vec::new(),
            });
            if differed.is_some() || tested.tree.0 == Some(origin.key) || !clean || !tested.flaky.is_empty() {
                tested.verified.push(Verified {
                    case: at,
                    origin,
                    differed,
                });
            }
        }
        tested.verified.sort_unstable_by_key(|verified| verified.case);
        if tested.verified.iter().any(|verified| verified.differed.is_some()) {
            runtime.blocking(0, move || store.forget(&origin.key)).await;
        }
    }
}

impl Tree {
    pub(super) fn new(trace: Option<(reuse::Traced, B3, Option<u64>)>, unit: String) -> Self {
        Self {
            trace,
            unit,
            temporary: None,
            last: None,
        }
    }

    /// The full key of the tree from the trace of its last process ([`keyed`]), when that process `ended`, and the
    /// entropy of that process. `ran` is whether the run passed clean in one process, the microseconds of that process,
    /// and whether a process of the run ran after its end. Also the inputs that the trace of that process observed, or
    /// why it keys none. Then its temporary directory, when it stays ([`cleared`]).
    pub(super) async fn end(
        self,
        (runtime, store, inputs): (&rt::Context, &Store, reuse::Inputs<'_>),
        ran: (bool, u64, bool, Option<B3>),
        ended: Option<Status>,
    ) -> (
        (Option<B3>, Option<Entropy>),
        Why,
        Result<Observed, Why>,
        Option<PathBuf>,
    ) {
        let (tree, why, observed) = match (&self.trace, self.last, &self.temporary, ended) {
            (Some((traced, first, _)), Some((records, seed, started)), Some(temporary), Some(_)) => {
                let held = (traced, *first, records);
                let (keyed, entropy, why) =
                    keyed((runtime, store, inputs), held, ran, (started, temporary, seed)).await;
                let key = keyed.as_ref().ok().map(|(key, _)| *key);
                ((key, entropy), why, keyed.map(|(_, observed)| observed))
            }
            _ => ((None, None), (Reason::Untraced, None), Err((Reason::Untraced, None))),
        };
        let kept = match self.temporary {
            Some(temporary) => {
                let failed = ended.is_some_and(|status| status != Status::Exited(0));
                cleared(runtime, temporary, failed).await
            }
            None => None,
        };
        (tree, why, observed, kept)
    }
}

/// Runs `spec` with `token` until `stop`, under the trace of `tree` when it holds one: with its private temporary
/// directory, as [`trace_case`] gives it. Then `tree` keeps what keys the process.
pub(super) async fn start(
    (runtime, stop, token): (&rt::Context, &Stop, &Token),
    (spec, draft): (&ProcessSpec, Option<&Draft>),
    tree: Option<&mut Tree>,
) -> LaunchResult<process::ProcessResult> {
    let Some(tree) = tree else {
        return executed((runtime, stop, token), spec, (true, draft)).await;
    };
    let temporary = match &tree.temporary {
        Some(temporary) => temporary,
        None => {
            let made = runtime
                .blocking(0, private_temporary)
                .await
                .map_err(|(path, error)| Err(unstarted(&path, &error)))?;
            tree.temporary.insert(made)
        }
    };
    let mut run = spec.clone();
    run.env.retain(|(name, _)| !reuse::private_variable(name));
    with_temporary(&mut run, temporary);
    let Some((traced, _, given)) = &tree.trace else {
        return executed((runtime, stop, token), &run, (true, draft)).await;
    };
    let (records, seed) = trace_case(runtime, traced, &mut run, temporary, (*given, &tree.unit)).await?;
    let started = crate::sys::fs::changes_from();
    let result = executed((runtime, stop, token), &run, (true, draft)).await;
    tree.last = result.as_ref().ok().map(|_| (records, seed, started));
    result
}

/// Only a result with complete input evidence can enter the result store. Else this says why. Also gives the entropy of
/// the run.
async fn keyed(
    (runtime, store, inputs): (&rt::Context, &Store, reuse::Inputs<'_>),
    (traced, first, records): (&reuse::Traced, B3, Records),
    (passed, micros, leaked, verifying): (bool, u64, bool, Option<B3>),
    (started, temporary, seed): (i64, &Path, Option<u64>),
) -> (Result<(B3, Observed), Why>, Option<Entropy>, Why) {
    let mut trace = observed_tree(runtime, traced, records, (started, temporary)).await;
    let drawn = trace.variables.remove(trace::ENTROPY);
    let entropy = seed.map(|seed| Entropy {
        seed,
        failed: None,
        host: trace.entropy,
        drawn,
    });
    let why = match traced.forced {
        Some(policy) => (policy, None),
        None => reuse::why(&trace, leaked).unwrap_or((Reason::Eligible, None)),
    };
    match why.0 {
        Reason::Eligible => {}
        Reason::Clock | Reason::Entropy if passed => {}
        _ => return (Err(why.clone()), entropy, why),
    }
    let held = (runtime, store, &traced.operation);
    let key = inputs
        .record(held, (first, trace, verifying), (started, micros, passed, why.0))
        .await;
    let why = key.as_ref().err().cloned().unwrap_or(why);
    (key, entropy, why)
}

/// SR5069: the case `unit` ran out of memory with no more room alone, at the peak `peak` in bytes: at the action
/// capacity, or once more while it ran alone.
fn out_of_memory(unit: &str, peak: u64) -> Diagnostic {
    Diagnostic::error(
        "SR5069",
        format!("{unit} ran out of memory, also with the machine to itself"),
    )
    .note(format!(
        "the kernel killed its tree for memory at a peak of {} MiB: at the memory capacity of the machine, or \
             while no other test ran beside it",
        peak.div_ceil(1024 * 1024)
    ))
    .help("lower the memory that the test uses, or run it on a host with more memory")
}

/// The same evidence applies to ordinary cases and isolation comparisons.
async fn observed_tree(
    runtime: &rt::Context,
    traced: &reuse::Traced,
    records: Records,
    (started, temporary): (i64, &Path),
) -> trace::Trace {
    let tracer = Arc::clone(&traced.tracer);
    let (root, top, temporary) = (traced.root.clone(), traced.top.clone(), temporary.to_path_buf());
    let scope = trace::Scope::Test(traced.doctest);
    let read = move || {
        trace::read(
            &tracer,
            &records.prefix(),
            (&root, top.as_deref()),
            &[],
            (None, Some(&temporary), None),
            (started, scope),
        )
    };
    runtime.read_trace(read).await
}

/// Compare at most one failure with its preceding runnable case. A comparison never publishes a result.
/// A pass in a pair needs a second isolated failure under the same serial harness settings.
pub(super) async fn compare(
    runtime: &rt::Context,
    stop: &Stop,
    lone: &Lone<'_>,
    tested: &Tested,
) -> Option<(usize, usize)> {
    let traced = lone.traced.as_ref()?;
    if !lone.spec.args.is_empty()
        || !lone.cases.is_empty()
        || lone.root.retries != 0
        || lone.root.timeout.is_some()
        || !tested.reused.is_empty()
        || !tested.flaky.is_empty()
    {
        return None;
    }
    let mut failed = tested
        .alone
        .iter()
        .filter(|run| tested.cases[run.case].1 == Case::Failed);
    let last = failed.next()?;
    if failed.next().is_some() {
        return None;
    }
    let first = tested
        .alone
        .iter()
        .rev()
        .find(|run| run.case < last.case && tested.cases[run.case].1 != Case::Ignored)?;
    if tested.cases[first.case].1 != Case::Passed
        || tested.decisions.get(first.case)?.result != Reason::Eligible
        || !matches!(first.status, Ok(Status::Exited(0)))
        || [first, last]
            .iter()
            .any(|run| run.key.is_none() || run.leaked || run.oom.is_some())
    {
        return None;
    }
    let seed = last.entropy?.seed;
    let unit = tested.case(last.case);
    let (ready, test) = lone.ready;
    let (send, mut receive) = rt::channel();
    ready.borrow_mut().push(Ready {
        test,
        slots: Slots::Cases {
            most: Some(1),
            whole: true,
        },
        token: None,
        send,
    });
    let held = receive.next().await?;
    let token = &held.tokens[0];
    let memory = lone
        .admission
        .room(lone.room, first.peak.max(last.peak), (1, lone.jobs));
    for pair in [true, false] {
        let child = memory
            .process((runtime, stop, token), "", &lone.spec.program, false)
            .await
            .ok()?;
        let mut spec = lone.spec.clone();
        spec.args.extend(["--exact".into(), "--test-threads=1".into()]);
        let mut cases = Vec::with_capacity(2);
        for at in [first.case, last.case]
            .into_iter()
            .filter(|&at| pair || at == last.case)
        {
            let name = &tested.cases[at].0;
            spec.args.push(name.into());
            cases.push((name.clone(), Case::Filtered));
        }
        let micros = first.duration.saturating_add(last.duration);
        spec.deadline = Some(Duration::from_micros(micros) + Duration::from_secs(10));
        let temporary = runtime.blocking(0, private_temporary).await.ok()?;
        with_temporary(&mut spec, &temporary);
        let (records, _) = trace_case(runtime, traced, &mut spec, &temporary, (Some(seed), &unit))
            .await
            .ok()?;
        let started = crate::sys::fs::changes_from();
        let result = executed((runtime, stop, &child.0), &spec, (true, lone.draft)).await;
        drop(child);
        let trace = observed_tree(runtime, traced, records, (started, &temporary)).await;
        cleared(runtime, temporary, false).await;
        let result = result.ok()?;
        let (status, expected) = if pair { (0, Case::Passed) } else { (101, Case::Failed) };
        if result.status != Status::Exited(status)
            || result.memory.oom
            || reuse::why(&trace, result.leaked).is_some()
            || !outcomes(&mut cases, &result)
            || cases.iter().any(|(_, outcome)| *outcome != expected)
        {
            return None;
        }
    }
    Some((first.case, last.case))
}
