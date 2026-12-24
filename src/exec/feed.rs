//! The events of a build on their way to rendering: the live line, or a stream of JSON records.
//! The reader also gets each diagnostic of rustc as it comes.
//!
//! The scheduler never waits for the reader. A full queue drops a wait or a start, so progress coalesces. An end always
//! enters, so the reader counts each end. The queue thus holds at most [`PROGRESS`] records and one end for each action.
//! A diagnostic always enters.
//!
//! A record wakes only a reader of each record, and only when it comes into an empty queue: the reader takes the whole
//! queue. The live line draws its records once in each frame, so only a diagnostic or the end wakes it.
//! A reader on the thread of the build waits with no thread of its own (`Feed::reported`).

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, OnceLock, PoisonError, atomic::AtomicUsize},
    time::Duration,
};

use tokio::sync::Notify;

use crate::{
    digest::{B3, Domain, Hashing},
    format::{
        events::{Event, Kind},
        rustc::Reported,
        state::{Decoder, Persist, Writer},
    },
    model::hash::FastMap,
    project::{CrateKind, CrateTypes, Edition},
    sys::rt::Mutex,
};

/// The most records in the queue before a wait or a start drops.
const PROGRESS: usize = 256;

/// Saved diagnostic tags for a target with an explicit list of output types.
const LIBRARY_TYPES: u8 = 0xfe;
const EXAMPLE_TYPES: u8 = 0xff;

/// The events of one build, from the scheduler to one reader.
#[derive(Debug, Default)]
pub struct Feed {
    /// What the reader needs to name the events. The scheduler sets it before the first event, and a warm no-op before
    /// the first diagnostic of a reader of JSON records.
    pub header: OnceLock<Header>,
    /// Whether the reader writes JSON records, which name the Cargo identity of the unit of each diagnostic, or GitHub
    /// annotations. Both name each file of a diagnostic below the root of the header.
    pub json: bool,
    /// The root that the header names in place of the root of the build: the workspace of a candidate, whose build runs
    /// in a copy.
    pub workspace: OnceLock<PathBuf>,
    /// Active operations that place the public documentation tree or publish its indexes.
    pub(crate) publishing_docs: AtomicUsize,
    /// The reused units that `--verify-reuse` of a build runs again, once the build ended.
    pub(crate) repeating: AtomicUsize,
    queue: Mutex<Queue>,
    /// What wakes a reader of each record: a record in an empty queue, a diagnostic, or the end.
    records: Condvar,
    /// What wakes a reader of diagnostics: a diagnostic, or the end.
    rendered: Condvar,
    /// What wakes the reader of `Feed::reported`: a diagnostic.
    arrived: Notify,
}

/// What the reader of a [`Feed`] needs to name its events.
#[derive(Debug)]
pub struct Header {
    /// The ID of the operation.
    pub operation: String,
    /// The generation of the operation.
    pub generation: u64,
    /// The crate of each action that the build runs, in plan order. A doc build runs only the actions that its steps
    /// need. A warm no-op runs no action, so its header names none.
    pub crates: Vec<String>,
    /// The weight of each action in microseconds, when the previous outcome recorded durations.
    pub weights: Option<Vec<u64>>,
    /// The real path of the root: the base of each relative path of a diagnostic, and of each path package.
    pub root: PathBuf,
    /// The root of the store: the base of each tree.
    pub store: PathBuf,
}

#[derive(Debug, Default)]
struct Queue {
    records: VecDeque<(u64, Event)>,
    /// The sequence of the next event.
    next: u64,
    /// No event comes after.
    ended: bool,
    candidate_ready: bool,
    /// Each diagnostic that the reader has not taken.
    rendered: Vec<Given>,
    /// JSON reports by plan position. An empty suite also releases the next position.
    suites: Vec<Option<(Arc<super::Tested>, bool)>>,
    next_suite: usize,
    /// The final cases of the run unit at `next_suite`, which can still run others: each one in a report of its own, in
    /// the order of its inventory. `streamed` counts them, so the report of the whole unit gives only the others.
    head: Vec<(Arc<super::Tested>, bool)>,
    streamed: usize,
    /// Only JSON and `--no-capture` need names. Ordinary progress needs a count.
    cases: bool,
    completed: usize,
    /// Each test that ended, which the reader has not taken.
    tests: Vec<Ended>,
    /// The last progress of each action that gave one since the reader took them.
    progress: FastMap<u32, String>,
}

/// A test that ended, on its way to one line of human output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    /// Its run unit as a suite of tests (`Tested::suite`).
    pub suite: String,
    /// Its name.
    pub name: String,
    /// Its outcome, as a `case` record names it, or `flaky`, or `reused` for a pass that the store holds.
    pub outcome: &'static str,
    /// The microseconds of its processes, when it ran in a process of its own.
    pub micros: Option<u64>,
}

/// A diagnostic of one action, on its way to rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Given {
    /// The action, in plan order.
    pub action: u32,
    /// What rustc reported, or a warning of a build script.
    pub reported: Reported,
    /// The Cargo identity of the unit of the action, for a reader of JSON records.
    pub named: Option<Arc<Named>>,
    /// Display the crate root for this primary span of the private Clippy configuration.
    /// The compiler record and all edits keep their original positions.
    pub(crate) clippy_root: Option<(usize, PathBuf)>,
    /// The sources of the action, for a reader of JSON records.
    pub sources: Option<Sources>,
    /// Whether it comes from the record of an earlier run.
    pub reused: bool,
    /// Whether the lint severity of the action denies it: a warning that renders as an error.
    pub denied: bool,
    /// Whether an earlier action gave the same diagnostic. Human output prints it once.
    pub repeat: bool,
}

impl Given {
    /// Two actions repeat a diagnostic only when the message, severity and displayed root agree.
    #[must_use]
    pub fn identity(&self) -> B3 {
        let mut e = Writer::into(Hashing::new(Domain::Fingerprint));
        e.str(self.reported.json());
        e.bool(self.denied);
        if let Some((_, root)) = &self.clippy_root {
            e.bytes(root.as_os_str().as_encoded_bytes());
        }
        e.finish().finish()
    }
}

/// Content digests of root-relative files read by an action, indexed by paths with `/`. Each digest identifies a
/// diagnostic edit base (path, base digest, new content). The digests of keying or the record of an earlier
/// run give it, so no file is hashed for it. A consumer compares the base with the file before it applies an edit, so
/// a file that changed while the action ran refuses the edit.
pub type Sources = Arc<[(String, B3)]>;

/// The action unit's Cargo identity, with relative paths. Used by Cargo's `compiler-message` format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    /// The name of the package.
    pub package: String,
    /// The version of the package.
    pub version: String,
    /// The Cargo source of a tree of the store. A path package has none.
    pub source: Option<String>,
    /// The directory of the package with `/`: relative to the store for a tree, else to the root.
    pub dir: String,
    /// The name of the crate.
    pub krate: String,
    /// The kind of the crate.
    pub kind: CrateKind,
    /// The Rust output types that the target declares.
    pub(crate) crate_types: CrateTypes,
    /// The root source file of the crate, relative to `dir`.
    pub path: String,
    /// The edition of the crate.
    pub edition: Edition,
}

impl Feed {
    /// A feed with no record, whose reader writes JSON records when `json` holds.
    pub fn new(json: bool) -> Self {
        Self {
            json,
            ..Self::default()
        }
    }

    /// The real path of the root of the build, once the header names it: the base of each relative file of a diagnostic.
    pub fn root(&self) -> Option<&Path> {
        self.header.get().map(|header| header.root.as_path())
    }

    /// Gives `event`, the next in sequence, to the reader.
    pub(crate) fn push(&self, event: Event) {
        let mut queue = self.queue.lock();
        let sequence = queue.next;
        queue.next += 1;
        if matches!(event.kind, Kind::End(..)) || queue.records.len() < PROGRESS {
            queue.records.push_back((sequence, event));
            if queue.records.len() == 1 {
                self.records.notify_one();
            }
        }
    }

    pub(crate) fn diagnostic(&self, given: Given) {
        self.queue.lock().rendered.push(given);
        self.records.notify_one();
        self.rendered.notify_one();
        self.arrived.notify_one();
    }

    /// Subscribe before the first run.
    pub(crate) fn stream_cases(&self) {
        self.queue.lock().cases = true;
    }

    pub(super) fn suite(&self, at: usize, tested: &Arc<super::Tested>, verifying: bool) {
        if self.json {
            let mut queue = self.queue.lock();
            if queue.cases {
                if at >= queue.suites.len() {
                    queue.suites.resize(at + 1, None);
                }
                queue.suites[at] = Some((Arc::clone(tested), verifying));
                if at == queue.next_suite {
                    self.records.notify_one();
                }
            }
        }
    }

    /// Whether the cases of the run unit at `at` come next in the JSON records, because each earlier unit ended.
    pub(super) fn heads(&self, at: usize) -> bool {
        self.json && {
            let queue = self.queue.lock();
            queue.cases && queue.next_suite == at
        }
    }

    /// Gives the next case of the run unit that heads the JSON records ([`Feed::heads`]), alone in its report.
    pub(super) fn case(&self, alone: super::Tested, verifying: bool) {
        let mut queue = self.queue.lock();
        queue.head.push((Arc::new(alone), verifying));
        queue.streamed += 1;
        self.records.notify_one();
    }

    /// Moves each report that comes next into `into`, with whether the run verifies its passes and the count of its
    /// first cases that came before it.
    pub(crate) fn suites(&self, into: &mut Vec<(Arc<super::Tested>, bool, usize)>) {
        let mut queue = self.queue.lock();
        if self.pending_candidate(&queue) {
            return;
        }
        into.extend(queue.head.drain(..).map(|(alone, verifying)| (alone, verifying, 0)));
        // A failed build can leave gaps. Only the end proves that a missing run will never start.
        while queue.next_suite < queue.suites.len() {
            let at = queue.next_suite;
            if let Some((suite, verifying)) = queue.suites[at].take() {
                into.push((suite, verifying, queue.streamed));
            } else if !queue.ended {
                break;
            }
            queue.next_suite += 1;
            queue.streamed = 0;
        }
    }

    /// Counts each completion for human output. Builds the line only for a reader that shows it.
    pub(crate) fn ended(&self, suite: impl FnOnce() -> String, name: &str, outcome: &'static str, micros: Option<u64>) {
        if self.json {
            return;
        }
        let mut queue = self.queue.lock();
        if matches!(outcome, "passed" | "failed" | "flaky" | "reused") {
            queue.completed += 1;
        }
        if queue.cases {
            queue.tests.push(Ended {
                suite: suite(),
                name: name.to_owned(),
                outcome,
                micros,
            });
            self.rendered.notify_one();
        }
    }

    /// Take each new line and the total count of completed tests.
    pub fn tests(&self, into: &mut Vec<Ended>) -> usize {
        let mut queue = self.queue.lock();
        if self.pending_candidate(&queue) {
            return 0;
        }
        into.append(&mut queue.tests);
        queue.completed
    }

    /// Gives `text`, the progress of the action `action` that runs, to the reader of human output: the last status
    /// line of a campaign of libFuzzer. It wakes no reader: the live line draws it in its next
    /// frame.
    pub(crate) fn progress(&self, action: u32, text: String) {
        self.queue.lock().progress.insert(action, text);
    }

    /// Moves the last progress of each action that gave one into `into`.
    pub fn progressed(&self, into: &mut FastMap<u32, String>) {
        into.extend(self.queue.lock().progress.drain());
    }

    /// Releases the candidate reports after its view and request inputs validate.
    pub(crate) fn release_candidate(&self, valid: bool) {
        let mut queue = self.queue.lock();
        if !valid {
            queue.rendered.clear();
            queue.tests.clear();
            queue.suites.clear();
            queue.head.clear();
            queue.completed = 0;
        }
        queue.candidate_ready = true;
        self.records.notify_one();
        self.rendered.notify_one();
        self.arrived.notify_one();
    }

    fn pending_candidate(&self, queue: &Queue) -> bool {
        self.workspace.get().is_some() && !queue.candidate_ready
    }

    /// Ends the feed: no event comes after.
    pub fn end(&self) {
        self.queue.lock().ended = true;
        self.records.notify_one();
        self.rendered.notify_one();
    }

    /// Moves each record in the queue into `into`, with its sequence. With `wait`, it first waits until a record or a
    /// diagnostic or the next case comes, or the feed ends. Returns whether the feed ended.
    pub fn take(&self, into: &mut Vec<(u64, Event)>, wait: bool) -> bool {
        let mut queue = self.queue.lock();
        while wait
            && queue.records.is_empty()
            && ((queue.rendered.is_empty()
                && queue.head.is_empty()
                && queue.suites.get(queue.next_suite).is_none_or(Option::is_none))
                || self.pending_candidate(&queue))
            && !queue.ended
        {
            queue = self.records.wait(queue).unwrap_or_else(PoisonError::into_inner);
        }
        into.extend(queue.records.drain(..));
        queue.ended
    }

    /// Waits at most `limit` until a diagnostic or a test that ended comes, or the feed ends. Then moves each diagnostic
    /// into `into`.
    pub fn diagnostics(&self, into: &mut Vec<Given>, limit: Duration) {
        let queue = self.queue.lock();
        let (mut queue, _) = (self.rendered)
            .wait_timeout_while(queue, limit, |queue| {
                ((queue.rendered.is_empty() && queue.tests.is_empty()) || self.pending_candidate(queue)) && !queue.ended
            })
            .unwrap_or_else(PoisonError::into_inner);
        if !self.pending_candidate(&queue) {
            into.append(&mut queue.rendered);
        }
    }

    /// Waits until a diagnostic comes, with no blocked thread. Then moves each diagnostic into `into`. The end of the
    /// feed does not wake this reader: it stops with the future of its build.
    #[cfg(feature = "editor")]
    pub(crate) async fn reported(&self, into: &mut Vec<Given>) {
        loop {
            self.diagnostics(into, Duration::ZERO);
            if !into.is_empty() {
                return;
            }
            // A diagnostic that came after the read left its permit, so this wait ends at once.
            self.arrived.notified().await;
        }
    }
}

/// The section of `named`: the Cargo identity of each action of an outcome whose record holds diagnostics, in plan
/// order. It holds each package once, then the action, the package, and the crate of each entry. No path in it is
/// absolute.
pub(crate) fn section(named: &[(u32, Arc<Named>)]) -> Box<[u8]> {
    if named.is_empty() {
        return Box::default();
    }
    let (mut packages, mut known) = (Vec::new(), FastMap::default());
    let of: Vec<usize> = (named.iter())
        .map(|(_, unit)| {
            let package = (&*unit.package, &*unit.version, unit.source.as_deref(), &*unit.dir);
            *known.entry(package).or_insert_with(|| {
                packages.push(package);
                packages.len() - 1
            })
        })
        .collect();
    let mut w = Writer::into(Vec::new());
    w.seq(&packages, |w, &(name, version, source, dir)| {
        w.str(name);
        w.str(version);
        w.option(source.as_ref(), |w, source| w.str(source));
        w.str(dir);
    });
    w.count(named.len());
    for ((action, unit), package) in named.iter().zip(of) {
        w.u32(*action);
        w.count(package);
        w.str(&unit.krate);
        if unit.crate_types.0.is_empty() {
            unit.kind.encode(&mut w);
        } else {
            let tag = if unit.kind == CrateKind::Example {
                EXAMPLE_TYPES
            } else {
                assert!(unit.kind == CrateKind::Lib && unit.crate_types.rust_only());
                LIBRARY_TYPES
            };
            w.tag(tag);
            unit.crate_types.encode(&mut w);
        }
        w.str(&unit.path);
        unit.edition.encode(&mut w);
    }
    w.finish().into_boxed_slice()
}

/// The Cargo identity of each action that [`section`] wrote, in plan order.
pub(crate) fn read_section(section: &[u8]) -> Option<Vec<(u32, Arc<Named>)>> {
    if section.is_empty() {
        return Some(Vec::new());
    }
    let mut d = Decoder::new(section);
    let packages = d.seq(|d| {
        let (name, version) = (d.str()?, d.str()?);
        Some((name, version, d.option(Decoder::str)?, d.str()?))
    })?;
    let named = d.seq(|d| {
        let action = d.u32()?;
        let &(package, version, source, dir) = packages.get(d.count()?)?;
        let krate = d.str()?.to_owned();
        let (kind, crate_types) = match d.u8()? {
            tag @ (LIBRARY_TYPES | EXAMPLE_TYPES) => {
                let types = CrateTypes::decode(d)?;
                if types.0.is_empty() || tag == LIBRARY_TYPES && !types.rust_only() {
                    return None;
                }
                let kind = if tag == LIBRARY_TYPES {
                    CrateKind::Lib
                } else {
                    CrateKind::Example
                };
                (kind, types)
            }
            tag => (*CrateKind::ALL.get(usize::from(tag))?, CrateTypes::default()),
        };
        let named = Named {
            package: package.to_owned(),
            version: version.to_owned(),
            source: source.map(str::to_owned),
            dir: dir.to_owned(),
            krate,
            kind,
            crate_types,
            path: d.str()?.to_owned(),
            edition: Persist::decode(d)?,
        };
        Some((action, Arc::new(named)))
    })?;
    d.rest().is_empty().then_some(named)
}
