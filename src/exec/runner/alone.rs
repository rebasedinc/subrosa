//! The cases that run alone: each case of a libtest binary in its own process, with its own grant and its own trace.

use super::{
    Alone, Blob, Case, CaseMemory, Differed, Draft, Entropy, Fresh, Grant, LaunchResult, PaidCase, Places, Ready, Room,
    Slots, TestAdmission, Tested, Verified, blobs, executed, gave, observed, outcome, outcomes, timed_out, unmarked,
    unstarted, without_threads,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    exec::{
        Ended, Feed,
        action::Stop,
        reuse::{self, Origin},
        trace,
    },
    project::{CaseSettings, TestSettings},
    store::{Observed, Operation, Store},
    sys::{
        process::{self, ProcessSpec, Status, same_variable},
        rt::{self, Token},
    },
};
use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    collections::VecDeque,
    ffi::OsString,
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
    pub(super) named: Vec<String>,
    pub(super) exact: bool,
    pub(super) settings: &'s TestSettings,
    pub(super) root: CaseSettings,
    pub(super) cases: Vec<CaseSettings>,
    /// The microseconds and the peak of each case in the history of the run, by its place, each `None` with no record.
    pub(super) records: Vec<(Option<u64>, Option<u64>)>,
    pub(super) room: &'s Room,
    pub(super) shown: bool,
    pub(super) halt: Option<Arc<AtomicBool>>,
    pub(super) feed: Option<Arc<Feed>>,
    pub(super) places: &'s Places,
    pub(super) ready: (&'s RefCell<Vec<Ready>>, usize),
    pub(super) jobs: usize,
    /// The first key of each case of the run whose pass can stand for a later run, by its place, with whether it runs
    /// traced, and the tracer of such runs.
    pub(super) firsts: Vec<Option<(B3, bool)>>,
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
        let peak = self.records.get(at).and_then(|&(_, peak)| peak);
        let seed = self.seeds.get(at).copied().flatten();
        let verified = self.verified.get(at).and_then(Option::as_ref);
        (name, unit, self.of(at), peak, first, seed, verified)
    }

    /// Whether no case may start: after the first failure under `--fail-fast`, or after a process that subrosa stopped.
    fn halted(&self, stopped: &Cell<bool>) -> bool {
        stopped.get() || self.halt.as_ref().is_some_and(|halt| halt.load(Ordering::Relaxed))
    }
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
    let (groups, mut own): (Vec<usize>, Vec<usize>) = chosen.into_iter().partition(|&at| lone.of(at).grouped());
    // The own cases start longest first, by their times in the history of the run, so that a long case does not end
    // the run alone. A case with no time sorts last, and the sort keeps the order of the list among equal keys.
    own.sort_by_key(|&at| Reverse(lone.records.get(at).and_then(|&(micros, _)| micros)));
    let queue: super::dispatch::Queue = Rc::new(RefCell::new(
        own.into_iter()
            .map(|at| (at, lone.admission.key(&cases[at].0)))
            .collect(),
    ));
    let mut choosing: Option<Choice<'_>> = None;
    let (mut ran, mut unstarted, stopped) = (Vec::new(), Vec::new(), Cell::new(false));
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
                    let done = (at, done);
                    if matches!(done.1.status, Ok(Status::Cancelled | Status::CaptureFailed)) {
                        stopped.set(true);
                    }
                    if let Some(halt) = lone.halt.as_ref().filter(|_| done.1.case == Case::Failed) {
                        halt.store(true, Ordering::Relaxed);
                    }
                    if let Some(feed) = &lone.feed {
                        feed.ended(Ended {
                            suite: suite.clone(),
                            name: cases[done.0].0.clone(),
                            outcome: outcome(done.1.case, done.1.flaky.is_some()),
                            micros: Some(crate::sys::rt::micros(done.1.duration)),
                        });
                    }
                    ran.push(done);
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
    ran.sort_unstable_by_key(|(at, _)| *at);
    for (at, ran) in ran {
        tested.cases[at].1 = ran.case;
        let settings = lone.of(at);
        if let Some(attempt) = ran.flaky {
            // A verification can run a case once more than its settings allow.
            let total = settings.retries.saturating_add(1).max(attempt);
            tested.flaky.push((tested.cases[at].0.clone(), attempt, total));
        }
        let slow = (settings.slow)
            .filter(|&(slow, _)| ran.slowest > Duration::from_secs(slow.into()))
            .map(|(slow, group)| (slow, lone.settings.table(group), ran.slowest));
        let [stdout, stderr] = ran.output;
        if let Some((origin, differed)) = ran.verified {
            tested.verified.push(Verified {
                case: at,
                origin,
                differed,
            });
        }
        tested.alone.push(Alone {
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
        });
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
    Option<(B3, bool)>,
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
    entropy: Option<Entropy>,
    status: Result<Status, Diagnostic>,
    duration: Duration,
    slowest: Duration,
    peak: Option<u64>,
    oom: Option<u64>,
    output: [Option<Blob>; 2],
    verified: Option<(Origin, Option<Differed>)>,
}

impl Ran {
    fn new(status: Result<Status, Diagnostic>) -> Self {
        Self {
            case: Case::Failed,
            flaky: None,
            leaked: false,
            key: None,
            entropy: None,
            status,
            duration: Duration::ZERO,
            slowest: Duration::ZERO,
            peak: None,
            oom: None,
            output: [None, None],
            verified: None,
        }
    }
}

/// The variables that name the temporary directory of a process, as `std::env::temp_dir` reads them on this host.
const TEMPORARY: &[&str] = if cfg!(windows) { &["TMP", "TEMP"] } else { &["TMPDIR"] };

/// Makes a new private temporary directory of a case process: `sr-<process>-<count>` in
/// the temporary directory of subrosa, or `<count>` in the short root of macOS (`rt::short_temporary`). The path
/// stays short, because the path of a Unix socket holds at most 104 bytes on macOS, and a test binds sockets in its
/// temporary directory. A name that a directory of an earlier process, or of another process of the short root,
/// holds takes the next count, up to 4096 names. The error names the directory.
pub(super) fn private_temporary() -> Result<PathBuf, (PathBuf, std::io::Error)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    #[cfg(target_os = "macos")]
    let short = rt::short_temporary()?;
    #[cfg(not(target_os = "macos"))]
    let short: Option<PathBuf> = None;
    let mut remaining = 4096;
    loop {
        remaining -= 1;
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let temporary = match &short {
            Some(root) => root.join(format!("{next:x}")),
            None => std::env::temp_dir().join(format!("sr-{:x}-{next:x}", std::process::id())),
        };
        match std::fs::create_dir(&temporary) {
            Ok(()) => return Ok(temporary),
            Err(error) if remaining > 0 && error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err((temporary, error)),
        }
    }
}

/// Runs the case `name` of `lone` alone ([`alone_args`]) with its `settings` and its recorded `peak`. A case that fails
/// runs again, up to `retries` times, unless subrosa stopped its process. The output of the last process becomes blobs
/// of the store when the case failed or the output shows. Each case runs with a private temporary directory, which goes
/// when the case ends. Under `cargo test` all tests of a binary share one process, so a test that names its files by a
/// count of its process, as ripgrep does, then meets no file of another case.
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
    let ran = attempts_alone((runtime, stop, token), lone, case, (memory, first), (blobs, &temporary)).await;
    runtime
        .blocking(0, move || drop(std::fs::remove_dir_all(&temporary)))
        .await;
    ran
}

/// The arguments that select the case `name` alone, after the arguments of its run: `--exact` unless `exact` holds,
/// the name, then `--skip` with each other case of `named`, the cases that a word of the arguments names.
pub(super) fn alone_args((exact, named): (bool, &[String]), name: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = (!exact).then(|| "--exact".into()).into_iter().collect();
    args.push(name.into());
    for other in named.iter().filter(|other| *other != name) {
        args.extend(["--skip".into(), other.into()]);
    }
    args
}

/// The attempts of the case `name` of [`alone`], with `temporary` as its temporary directory. The case holds the units
/// of its bytes for each attempt. A tree that the kernel killed for memory runs once more,
/// alone, before any retry. A second such end fails the case with SR5069. Each attempt of a traced case runs as
/// [`traced_spec`] gives it, with the seed that the case is given, and the trace of its last attempt gives its full key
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
    spec.args.extend(alone_args((lone.exact, &lone.named), name));
    let traced = (lone.traced.as_ref()).zip(first.filter(|&(_, traced)| traced));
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
        let run = traced.map(|(traced, _)| traced_spec(traced, spec.clone(), temporary, (given, &unit)));
        let (process, seed) = run.as_ref().map_or((&spec, None), |(run, _, seed)| (run, *seed));
        let (begun, started) = (Instant::now(), crate::sys::fs::changes_from());
        let result = executed((runtime, stop, &child.0), process, (true, lone.draft)).await;
        drop(child);
        let elapsed = begun.elapsed();
        ran.duration += elapsed;
        ran.slowest = ran.slowest.max(elapsed);
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                ran.status = Err(unstarted(&spec.program, &error));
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
                Err(timed_out(&unit, timeout, &lone.settings.table(group), stopped))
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
        if let (Some((traced, (first, _))), Some((_, prefix, _)), false) = (traced, &run, stopped) {
            let passed = ran.case == Case::Passed && ran.flaky.is_none() && matches!(ran.status, Ok(Status::Exited(0)));
            let micros = crate::sys::rt::micros(ran.duration);
            let (keyed, host) = keyed(
                (runtime, &store, &lone.spec.env),
                (traced, first, prefix),
                (passed, micros, ran.leaked),
                (started, temporary),
            )
            .await;
            ran.key = keyed.as_ref().ok().map(|(key, _)| *key);
            fresh = Some(keyed.map(|(_, observed)| observed));
            ran.entropy = seed.map(|seed| Entropy { seed, failed, host });
        }
        if let Some((origin, was)) = verified.filter(|_| !stopped) {
            let differed = differed.then(|| Differed {
                outcome: if ran.case == Case::Passed {
                    Fresh::Flaky
                } else {
                    Fresh::Failed
                },
                inputs: (fresh.unwrap_or_else(|| Err("its fresh run took no trace".to_owned())))
                    .map(|now| reuse::differences(was, &now)),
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
            ran.verified = Some((*origin, differed));
        }
        return ran;
    }
}

/// `spec` with `temporary` as its temporary directory, in place of that of subrosa, and with an empty
/// `RUSTC_WRAPPER`. A Cargo that the process starts then runs no wrapper of rustc that its configuration names. The
/// server of such a wrapper (`sccache`) outlives the process and keeps `temporary`, which subrosa removes, and each
/// later compile of the user through that server then fails.
fn with_temporary(spec: &mut ProcessSpec, temporary: &Path) {
    spec.env.retain(|(key, _)| {
        key.to_str()
            .is_none_or(|key| !TEMPORARY.iter().any(|name| same_variable(key, name)))
    });
    spec.env.extend(
        TEMPORARY
            .iter()
            .map(|name| (OsString::from(name), temporary.as_os_str().to_owned())),
    );
    spec.env.push(("RUSTC_WRAPPER".into(), OsString::new()));
}

/// The process `spec` under the trace of `traced`, with `temporary` as its temporary directory ([`with_temporary`]),
/// and its records under a new prefix of the operation. It takes the seed `given`, else a new seed from the entropy of
/// the host. A host that gives none leaves the process with no seed, so the entropy of the host serves it and marks its
/// trace. Gives the process, the prefix of its records, and its seed.
fn traced_spec(
    traced: &reuse::Traced,
    mut spec: ProcessSpec,
    temporary: &Path,
    (given, unit): (Option<u64>, &str),
) -> (ProcessSpec, PathBuf, Option<u64>) {
    let prefix = traced.operation.report("");
    let mut bytes = [0; 8];
    let seed = given.or_else(|| crate::sys::entropy::fill(&mut bytes).then(|| u64::from_le_bytes(bytes)));
    let entropy = seed.map(|seed| trace::Seed { seed, case: unit });
    spec.observe(traced.tracer.library(), &prefix);
    let env = traced.tracer.env(temporary, (None, Some(temporary)), entropy);
    // The tracer gives the process the temporary directory of its run, as the run does with no tracer.
    spec.env.extend(
        env.into_iter()
            .filter(|(name, _)| name.to_str().is_none_or(|name| !trace::temporary(name))),
    );
    (spec, prefix, seed)
}

/// The traced process tree of a run of one process: its tracer, its first key, its private temporary
/// directory, the seed that it is given, and its name in a sentence, which keys its entropy. It keeps the prefix of
/// the records, the seed, and the start of its last process.
pub(super) struct Tree {
    pub(super) traced: reuse::Traced,
    pub(super) first: B3,
    pub(super) temporary: Option<PathBuf>,
    pub(super) given: Option<u64>,
    pub(super) unit: String,
    pub(super) last: Option<(PathBuf, Option<u64>, i64)>,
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
    pub(super) async fn end(self, runtime: &rt::Context, fresh: Result<Observed, String>, tested: &mut Tested) {
        let Self {
            origin,
            observed,
            passes,
            blobs: (store, _),
            earlier,
            ended,
        } = self;
        let inputs = fresh.map(|now| reuse::differences(&observed, &now));
        // The status of the last process decides before a failed keep of the first output takes its place.
        let clean = matches!(tested.status, Ok(Status::Exited(0)));
        let first = earlier.unwrap_or_else(|error| {
            tested.status = Err(error);
            [None, None]
        });
        for name in passes {
            let found = (tested.cases.iter()).position(|(case, _)| unmarked(case) == unmarked(&name));
            let at = found.unwrap_or_else(|| {
                tested.cases.push((name, Case::Failed));
                tested.cases.len() - 1
            });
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
            tested.verified.push(Verified {
                case: at,
                origin,
                differed,
            });
        }
        tested.verified.sort_unstable_by_key(|verified| verified.case);
        if tested.verified.iter().any(|verified| verified.differed.is_some()) {
            runtime.blocking(0, move || store.forget(&origin.key)).await;
        }
    }
}

impl Tree {
    /// The full key of the tree from the trace of its last process ([`keyed`]), when that process `ended`, and the
    /// entropy of that process. `ran` is whether the run passed clean in one process, the microseconds of that process,
    /// and whether a process of the run ran after its end. Also the inputs that the trace of that process observed, or
    /// why it keys none. Its temporary directory goes.
    pub(super) async fn end(
        self,
        (runtime, store, env): (&rt::Context, &Store, &[(OsString, OsString)]),
        ran: (bool, u64, bool),
        ended: bool,
    ) -> (Option<B3>, Option<Entropy>, Result<Observed, String>) {
        let found = match (&self.last, &self.temporary, ended) {
            (Some((prefix, seed, started)), Some(temporary), true) => {
                let held = (&self.traced, self.first, prefix.as_path());
                let (keyed, host) = keyed((runtime, store, env), held, ran, (*started, temporary)).await;
                let entropy = seed.map(|seed| Entropy {
                    seed,
                    failed: None,
                    host,
                });
                let key = keyed.as_ref().ok().map(|(key, _)| *key);
                (key, entropy, keyed.map(|(_, observed)| observed))
            }
            _ => (None, None, Err("its fresh run took no trace".to_owned())),
        };
        // A temporary directory that does not go costs only its disk, as that of a case of a libtest binary does.
        if let Some(temporary) = self.temporary {
            runtime
                .blocking(0, move || drop(std::fs::remove_dir_all(&temporary)))
                .await;
        }
        found
    }
}

/// Runs `spec` with `token` until `stop`, under the trace of `tree` when it holds one: with its private temporary
/// directory, as [`traced_spec`] gives it. Then `tree` keeps what keys the process.
pub(super) async fn start(
    (runtime, stop, token): (&rt::Context, &Stop, &Token),
    (spec, draft): (&ProcessSpec, Option<&Draft>),
    tree: Option<&mut Tree>,
) -> LaunchResult<process::ProcessResult> {
    let failed = |error| Err(unstarted(&spec.program, &error));
    let Some(tree) = tree else {
        return executed((runtime, stop, token), spec, (true, draft))
            .await
            .map_err(failed);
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
    with_temporary(&mut run, temporary);
    let (run, prefix, seed) = traced_spec(&tree.traced, run, temporary, (tree.given, &tree.unit));
    let started = crate::sys::fs::changes_from();
    let result = executed((runtime, stop, token), &run, (true, draft))
        .await
        .map_err(failed);
    tree.last = Some((prefix, seed, started));
    result
}

/// The full key of the run of the first key `first`, whose last process ran under `traced`: the trace of a clean run
/// gives its observed inputs ([`reuse::Inputs::record`]). `passed` is whether the run passed clean on its first attempt
/// in `micros` microseconds, and `leaked` whether a process of it ran after its end. A pass whose trace cannot key it
/// marks its first key, so its later runs take no trace while the key stays, and no run of it is reused. No time of a
/// run marks it, because the time of one run on a loaded host is noise. Gives the full key with the observed inputs,
/// else why the trace keys no pass, and whether an image of the run requested entropy that the tracer did not serve
/// (`ENTROPY`).
async fn keyed(
    (runtime, store, env): (&rt::Context, &Store, &[(OsString, OsString)]),
    (traced, first, prefix): (&reuse::Traced, B3, &Path),
    (passed, micros, leaked): (bool, u64, bool),
    (started, temporary): (i64, &Path),
) -> (Result<(B3, Observed), String>, bool) {
    let (tracer, prefix) = (Arc::clone(&traced.tracer), prefix.to_path_buf());
    let (root, top, temporary) = (traced.root.clone(), traced.top.clone(), temporary.to_path_buf());
    let read = move || {
        trace::read(
            &tracer,
            &prefix,
            (&root, top.as_deref()),
            &[],
            (None, Some(&temporary), None),
            trace::Scope::Test,
        )
    };
    let trace = runtime.blocking(0, read).await;
    let host = trace.entropy;
    if let Some(reason) = reuse::reason(&trace, leaked) {
        if !passed {
            return (Err(reason), host);
        }
        let (store, operation) = (store.clone(), Arc::clone(&traced.operation));
        let mark = move || (reuse::untraced(&store, &operation, &first, &reason), reason);
        // A mark that the store cannot write costs a trace of the next run.
        let (_, reason) = runtime.blocking(0, mark).await;
        return (Err(reason), host);
    }
    let inputs = reuse::Inputs {
        root: &traced.root,
        workspace: &traced.workspace,
        env,
    };
    let held = (runtime, store, &traced.operation);
    let key = inputs.record(held, (first, trace), (started, micros, passed)).await;
    (key, host)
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

/// Each case of `failed`, by its place in the cases of `tested`, that passes when each case of the binary of `spec`
/// runs in one process, as `cargo test` runs it. The process runs on a grant of its own, as the test `test` of `ready`,
/// and on the room of a start of no record. Its deadline is the time of the processes of the cases of `tested`,
/// together, and 10 s more. A process that does not end gives no case.
pub(super) async fn shared_passes(
    (runtime, stop, ready, test, room, jobs, admission): (
        &rt::Context,
        &Stop,
        &RefCell<Vec<Ready>>,
        usize,
        &Room,
        usize,
        TestAdmission<'_>,
    ),
    (spec, draft): (&ProcessSpec, Option<&Draft>),
    tested: &Tested,
    failed: Vec<usize>,
) -> Vec<usize> {
    let (send, mut receive) = rt::channel();
    ready.borrow_mut().push(Ready {
        test,
        slots: Slots::Cases {
            most: Some(tested.cases.len()),
            whole: false,
        },
        token: None,
        send,
    });
    let Some(held) = receive.next().await else {
        return Vec::new();
    };
    let memory = admission.room(room, None, (held.tokens.len(), jobs));
    let Ok(child) = memory
        .process((runtime, stop, &held.tokens[0]), "", &spec.program, false)
        .await
    else {
        return Vec::new();
    };
    let mut one = spec.clone();
    one.args = without_threads(&spec.args);
    one.args.push(format!("--test-threads={}", held.tokens.len()).into());
    let micros = tested.alone.iter().map(|alone| alone.duration).sum::<u64>();
    one.deadline = Some(Duration::from_micros(micros) + Duration::from_secs(10));
    let Ok(result) = start((runtime, stop, &child.0), (&one, draft), None).await else {
        return Vec::new();
    };
    let unrun = (tested.cases.iter())
        .map(|(name, _)| (name.clone(), Case::Filtered))
        .collect();
    let gave = gave(true, &tested.krate, unrun, &result);
    (failed.into_iter())
        .filter(|&at| gave.get(at).is_some_and(|(_, case)| *case == Case::Passed))
        .collect()
}
