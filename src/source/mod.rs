//! Sources (overview §9): two products. The metadata of each package that a resolve reads, here, and the tree of each
//! registry version that a plan reads, in `tree.rs`. The metadata comes from the index of each registry
//! (`sparse.rs`), from the manifest of each path package, and from the package index of each git tree (`git.rs`).
//!
//! A resolve runs on a compute worker (`sys::rt::Context::ask`). Its `Asking` index asks the root for
//! each package that it reads or reads soon, and waits only for the one that it reads. The root serves through
//! `Metadata`. File workers read index files while resolution computes. It loads parsed store records, reads path
//! packages through the engine, and prefetches guesses. Each answer stays frozen for the operation, so no order of
//! answers changes a result.

use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, atomic::AtomicBool},
    task::Poll,
};

pub mod advisory;
pub mod archive;
mod credential;
mod git;
mod log;
mod package;
mod publish;
mod sparse;
mod tree;
mod vendor;

pub use credential::Credentials;
pub(crate) use git::{Sources, base_tree};
pub use log::Log;
pub use package::{Archive, Entry, Reason};
pub(crate) use package::{FORMAT, Files, Listings, Packaged, Unraised, cargo_lists, hidden, registry};
pub(crate) use publish::{Api, Home, Listed, Sent};
pub(crate) use sparse::{answered, send};
pub(crate) use tree::{Acquired, CargoHome, Tree, Trees};
pub(crate) use vendor::{DIR as VENDOR, Vendored};

use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder},
    engine::{Cx, Failure, exceeded},
    format::{
        record,
        semver::Version,
        state::{Decoder, Persist, Writer},
    },
    model::{
        Interner, Joining, Names, Sym,
        hash::{FastMap, FastSet},
    },
    project::{Dep, Dependency, Package, Root, Source, Target, names_member},
    resolve::{self, Asked, Candidate, Index, Prefer, Versions, Written},
    store::{self, Notes, Store},
    sys::{
        fs::Paths,
        net::client::{self as net, Net},
        rt::{self, Asker, Receiver, Sender},
    },
    vcs,
};
use sparse::{Fetched, Held, Rows};

/// The registry whose index the `index` key names.
pub(crate) const CRATES_IO: &str = "crates-io";

/// The URL of the sparse crates.io index, without a final slash.
pub(crate) const CRATES_IO_SPARSE: &str = "https://index.crates.io";

/// Where the sources of a run come from, which the operation lends to the engine for the run.
#[derive(Clone, Debug)]
pub struct Origins {
    /// The index of `crates-io`, from the machine key `index`.
    pub index: Option<Location>,
    /// The client of the network, which starts no thread until its first request.
    pub net: Arc<Net>,
    /// Machine-selected mirrors for `[registries]`. Each is a sparse index URL whose index and archives replace
    /// those of the named registry.
    pub mirrors: Vec<(String, String)>,
    /// The credential provider of each registry that the machine names, and each token that one gave in the run.
    pub credentials: Arc<Credentials>,
    /// The checksum log of each registry that the machine names.
    pub logs: Vec<(String, Arc<Log>)>,
    /// Each version that the operation stages, which a resolve and a plan take as its registry gives it.
    pub staged: Vec<Staged>,
    /// The registry and the name of each package that a resolve takes at its lowest permitted version, after it chose
    /// every other package: the proof of the requirements of a staged version.
    pub lowest: Vec<(String, String)>,
}

impl Origins {
    /// Where the registry `registry` reads its index: at the mirror that the machine names for it, else at its
    /// [`home`](Self::home). `registries` is the root `[registries]`.
    pub(crate) fn location(&self, registries: &[(String, String)], registry: &str) -> Option<Location> {
        match self.mirrors.iter().find(|(mirrored, _)| mirrored == registry) {
            Some((_, mirror)) => Some(Location::Url(mirror.clone())),
            None => self.home(registries, registry),
        }
    }

    /// The index that the registry `registry` serves itself: `crates-io` at the machine key `index`, each other one at
    /// its URL in `registries`, the root `[registries]`. A mirror is a copy that takes no publish, so a publish reads
    /// only this index.
    pub(crate) fn home(&self, registries: &[(String, String)], registry: &str) -> Option<Location> {
        match registry {
            CRATES_IO => self.index.clone(),
            name => (registries.iter())
                .find(|(other, _)| other == name)
                .map(|(_, url)| Location::Url(url.clone())),
        }
    }
}

/// A version that the operation stages: the archive of a package of `sr package`.
#[derive(Clone, Debug)]
pub struct Staged {
    /// The name of its registry.
    pub registry: String,
    /// The name of its package.
    pub name: String,
    /// Its version.
    pub version: Version,
    /// Its line in the index of its registry.
    pub line: String,
    /// The SHA-256 of its archive.
    pub checksum: crate::digest::Sha256,
    /// Its archive: a blob of the store.
    pub archive: PathBuf,
}

/// Where the index of a registry is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    /// A directory in the sparse layout of crates.io.
    Dir(PathBuf),
    /// The URL of a sparse index, with no `/` at its end.
    Url(String),
}

impl Location {
    /// The index or dist named by its key's value. Accepts `https` and `http` URLs, including Cargo's `sparse+`
    /// prefix, or directories.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let url = value.strip_prefix("sparse+").unwrap_or(value);
        match url.starts_with("https://") || url.starts_with("http://") {
            true => Self::Url(url.trim_end_matches('/').to_owned()),
            false => Self::Dir(PathBuf::from(value)),
        }
    }
}

impl Persist for Location {
    fn encode(&self, e: &mut Writer<'_, impl crate::digest::Sink>) {
        match self {
            Self::Dir(dir) => {
                e.tag(0);
                dir.encode(e);
            }
            Self::Url(url) => {
                e.tag(1);
                url.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Dir(PathBuf::decode(d)?)),
            1 => Some(Self::Url(String::decode(d)?)),
            _ => None,
        }
    }
}

/// The key of the metadata of one package: its source and its name.
pub(crate) type Key = (Source, Sym);

/// How soon a resolve reads a key. The service reads `Wait` keys first, then `Soon` keys, then its own
/// guesses, each class in arrival order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Class {
    /// The resolve waits for it now.
    Wait,
    /// The facts that the resolve states next name it.
    Soon,
    /// The service guesses that a resolve reads it.
    Guess,
}

/// One question of a resolve: a key, how soon it reads it, and the requirement that names it.
pub(crate) type Ask = (Key, Class, Option<Asked>);

/// The answer for one key: the versions of its package, or SR6006 for metadata that is not available.
pub(crate) type Answer = Result<Arc<Versions>, Diagnostic>;

/// An index record to write: its key and its body.
type Record = (B3, Vec<u8>);

/// Store updates from one read. Gives an index record if none exists and a fetched-file note keyed by URL.
type Kept = (Option<Record>, Option<(String, Vec<u8>)>);

/// The write of one batch of [`Kept`] on a file worker.
type Writing<'e> = Pin<Box<dyn Future<Output = ()> + 'e>>;

/// The most keys that the service reads as guesses ahead of the asks of the solves. A wrong guess costs
/// one read, and the budget bounds how many a wrong branch of the graph starts.
const GUESSES: usize = 256;

/// Stop starting guesses at 32 MiB of unused index tables. Reads in flight can finish.
/// The solver can ask for any key, including a guess that the budget deferred.
const GUESS_BYTES: usize = 32 << 20;

/// The most reads whose records and notes one write takes. A batch moves its owned
/// bytes to a file worker, so the root copies no record, and no read starts a write of its own.
const BATCH: usize = 64;

/// The most reads whose records and notes wait for a write. At this bound, the service starts no read until the write
/// in flight ends.
const RETAINED: usize = 4 * BATCH;

/// The index of a resolve on a worker: each answer that arrived, by key. It asks the root for each key
/// that it reads or wants, once for each class, and waits only for the key that it reads.
pub(crate) struct Asking<'a> {
    asker: &'a mut Asker<Ask, (Key, Answer)>,
    answers: FastMap<Key, Answer>,
    /// The soonest class of each key that it asked and holds no answer for.
    asked: FastMap<Key, (Class, Option<Asked>)>,
    /// The optional trace and its names. A disabled trace retains neither.
    trace: Option<(Arc<rt::Trace>, Arc<crate::model::Names>)>,
}

impl<'a> Asking<'a> {
    pub(crate) fn new(asker: &'a mut Asker<Ask, (Key, Answer)>) -> Self {
        Self {
            asker,
            answers: FastMap::default(),
            asked: FastMap::default(),
            trace: None,
        }
    }

    /// Starts a linked package lookup while other reads of its batch are in flight.
    pub(crate) fn request(&mut self, key: &Key) {
        self.ask(key, Class::Wait, None);
    }

    /// Records each metadata read on the solve worker, including its wait for an answer.
    pub(crate) fn traced(mut self, trace: Option<Arc<rt::Trace>>, names: &Arc<crate::model::Names>) -> Self {
        self.trace = trace.map(|trace| (trace, Arc::clone(names)));
        self
    }

    /// Sends a sooner ask or more requested features. An answer does not suppress new features.
    fn ask(&mut self, key: &Key, class: Class, asked: Option<Asked>) {
        if self.answers.contains_key(key) && asked.is_none() {
            return;
        }
        match self.asked.get_mut(key) {
            Some((held, wanted)) => {
                let mut changed = class < *held;
                *held = (*held).min(class);
                if let Some(asked) = &asked {
                    changed |= match wanted {
                        Some(wanted) => wanted.add(asked),
                        None => {
                            *wanted = Some(asked.clone());
                            true
                        }
                    };
                }
                if !changed {
                    return;
                }
            }
            None => drop(self.asked.insert(key.clone(), (class, asked.clone()))),
        }
        self.asker.ask((key.clone(), class, asked));
    }
}

impl Index for Asking<'_> {
    fn versions(&mut self, source: &Source, name: Sym) -> Result<Arc<Versions>, Diagnostic> {
        let start = self.trace.as_ref().map(|(trace, _)| trace.now());
        let key = (source.clone(), name);
        self.ask(&key, Class::Wait, None);
        loop {
            if let Some(answer) = self.answers.get(&key) {
                if let (Some((trace, names)), Some(start)) = (&self.trace, start) {
                    trace.span("metadata wait", names.read().text(name), start, |_| {});
                }
                return answer.clone();
            }
            let Some((arrived, answer)) = self.asker.answer() else {
                let stopped = "the operation stopped before the metadata of a package arrived";
                return Err(Diagnostic::error("SR6006", stopped));
            };
            self.asked.remove(&arrived);
            self.answers.insert(arrived, answer);
        }
    }

    fn want(&mut self, written: Written<'_>) {
        self.ask(&(written.0.clone(), written.1), Class::Soon, Some(Asked::of(written)));
    }
}

/// The keys that the service reads next: one queue for each class, each in arrival order.
#[derive(Default)]
struct Queue {
    keys: [VecDeque<Key>; 3],
    /// The class of each queued key. An entry of another class in a queue is stale: its key moved to a sooner one.
    class: FastMap<Key, Class>,
}

impl Queue {
    /// Queues `key` as `class`, or moves it to a sooner class.
    fn push(&mut self, key: &Key, class: Class) {
        if self.class.get(key).is_some_and(|&held| held <= class) {
            return;
        }
        self.class.insert(key.clone(), class);
        self.keys[class as usize].push_back(key.clone());
    }

    /// The next key to read and its class: the first key of the soonest class.
    fn pop(&mut self, guesses: bool) -> Option<(Key, Class)> {
        for (at, keys) in self.keys.iter_mut().enumerate() {
            if !guesses && at == Class::Guess as usize {
                return None;
            }
            while let Some(key) = keys.pop_front() {
                if self.class.get(&key).is_some_and(|&class| class as usize == at) {
                    let class = self.class.remove(&key)?;
                    return Some((key, class));
                }
            }
        }
        None
    }
}

/// An index-file read result: versions, a store record if none exists, and a fetched-file note keyed by URL.
#[derive(Debug)]
struct Read {
    versions: Versions,
    record: Option<Record>,
    note: Option<(String, Vec<u8>)>,
    /// The sparse file and the digest that supplied these versions.
    index: Option<(String, B3)>,
    /// The tree of a git source that the read acquired, which each key of the source waits for.
    tree: Option<Result<Arc<git::GitTree>, Diagnostic>>,
}

impl Read {
    const fn of(versions: Versions, record: Option<Record>) -> Self {
        Self {
            versions,
            record,
            note: None,
            index: None,
            tree: None,
        }
    }
}

/// A read of an index file: its key, and what it gives.
type Reading<'e> = Pin<Box<dyn Future<Output = (Key, Result<Read, Diagnostic>)> + 'e>>;

/// The read of an index file alone, before its lookup in the checksum log of its registry joins it.
type Indexing<'e> = Pin<Box<dyn Future<Output = Result<Read, Diagnostic>> + 'e>>;

/// The index of a registry: its name, where it is, and its checksum log.
pub(crate) type Indexed = (String, Location, Option<Arc<Log>>);

/// Whether the index of `crates-io` holds the `config.json` of a sparse index: not asked, asked now, held, or the
/// error. Every index answer waits for it. Otherwise, missing files in non-sparse indexes would appear as packages
/// without versions.
enum Configured<'e> {
    Unknown,
    Reading(Pin<Box<dyn Future<Output = Result<sparse::Token, Diagnostic>> + 'e>>),
    /// The index is sparse, with the token of its registry when it asks for one.
    Sparse(Option<Arc<str>>),
    Refused(Diagnostic),
}

/// Network reads use this bound or the job count, whichever is greater. The client fills its available HTTP/2
/// streams before it opens another connection. Queued reads keep their class order.
const REQUESTS: usize = 128;

/// The work on index files that waits for a CPU token ([`admitted`]). The reads in flight bound it.
type Waiting = rt::Mutex<VecDeque<Box<dyn FnOnce() + Send>>>;

/// Keep successful reads for another solve of this domain or its Cargo projection. A path can have
/// different member dependencies in each workspace. Never share answers across domains.
#[derive(Default)]
pub(crate) struct ImportReads(FastMap<usize, FastMap<Key, Answer>>);

impl ImportReads {
    pub(crate) fn keep(&mut self, domain: usize, metadata: &mut Metadata<'_>) {
        let mut reads = std::mem::take(&mut metadata.answered);
        reads.retain(|key, answer| answer.is_ok() && !metadata.guessed.contains_key(key));
        self.0.insert(domain, reads);
    }

    pub(crate) fn reuse(&mut self, domain: usize, metadata: &mut Metadata<'_>) {
        if let Some(reads) = self.0.remove(&domain) {
            metadata.answered = reads;
        }
    }
}

/// The root side of operation metadata, shared by its solves. Holds read locations, previous answers,
/// and guesses.
pub(crate) struct Metadata<'e> {
    root: Root,
    names: Arc<crate::model::Names>,
    /// The directory of each member, relative to the root.
    members: Paths,
    /// The index of each registry: `crates-io`, then each one of `[registries]`.
    registries: Vec<Registry<'e>>,
    /// The client of the network, for an index at a URL.
    net: Option<Arc<Net>>,
    credentials: Arc<Credentials>,
    store: Option<Store>,
    cargo: Option<CargoHome>,
    /// With a flag, an index file that this machine holds answers with no request when it has each locked version. Such
    /// an answer sets the flag.
    pub(crate) trusts: Option<Arc<AtomicBool>>,
    /// What each read gave the store since the last batch, in the order of the reads.
    kept: Vec<Kept>,
    /// The write of a batch in flight. One write runs at a time, beside the reads and the solves.
    writing: Option<Writing<'e>>,
    /// Each answer, frozen for the operation: the same key gets the same answer.
    answered: FastMap<Key, Answer>,
    /// The index bytes of a solve that a later run can reuse. A read from another source ends collection.
    pub(crate) indexes_read: Option<BTreeMap<String, B3>>,
    /// Each read that ended before the `config.json` of its index.
    held: Vec<(Key, Result<Read, Diagnostic>)>,
    /// Each guess that no solve asked for yet, with its table size when the answer arrived.
    guessed: FastMap<Key, usize>,
    ahead: usize,
    /// Guesses that wait for the budget, deduplicated through the same queue as reads.
    deferred: Queue,
    /// What the edges that name each key ask of its likely version.
    asked: FastMap<Key, Asked>,
    /// The reads that started as guesses.
    pub(crate) guesses: u32,
    /// Each read in flight, by key. A read outlives the solve that started it, so its answer and its record stay.
    reading: Vec<(Key, Reading<'e>)>,
    /// The most reads in flight: the tokens of the operation for a directory, else [`REQUESTS`].
    jobs: usize,
    waiting: Arc<Waiting>,
    /// The acquisitions of git sources, with the client of the network and a store.
    git: Option<Arc<git::Sources>>,
    /// The tree of each git source that the operation acquired, or why it did not.
    trees: FastMap<Source, Result<Arc<git::GitTree>, Diagnostic>>,
    /// Each git source whose tree a read acquires now.
    acquiring: FastSet<Source>,
    /// Each key that waits for the tree of its git source, with its class.
    parked: Vec<(Key, Class)>,
    /// Each version that the operation stages: its line answers the name of its package alone.
    staged: Vec<Staged>,
}

/// The index of one registry: its name, where it is, its checksum log, and whether it holds the `config.json` of a
/// sparse index.
struct Registry<'e> {
    name: Arc<str>,
    location: Location,
    log: Option<Arc<Log>>,
    configured: Configured<'e>,
    /// Keys waiting for registry `config.json` and provider tokens. Prevents requests without required credentials.
    parked: Vec<(Key, Class)>,
}

/// Work of the service that ended beside its solves: a read, the `config.json` of the index of a registry, or the write
/// of a batch.
enum Done {
    Read(usize, Box<(Key, Result<Read, Diagnostic>)>),
    Configured(usize, Result<sparse::Token, Diagnostic>),
    Written,
}

/// A solver request takes priority over starting more work.
enum Ready {
    Start(Key, Class),
    Done(Done),
    Ask(Option<Ask>),
}

impl<'e> Metadata<'e> {
    pub(crate) fn new(
        (root, names): (Root, Arc<crate::model::Names>),
        (members, staged): (Paths, Vec<Staged>),
        (indexes, store, cargo): (Vec<Indexed>, Option<PathBuf>, Option<CargoHome>),
        (net, credentials): (Option<Arc<Net>>, Arc<Credentials>),
        jobs: usize,
    ) -> Self {
        let online = net.as_ref().is_some_and(|net| !net.offline())
            && indexes
                .iter()
                .any(|(_, location, _)| matches!(location, Location::Url(_)));
        let jobs = jobs.max(if online { REQUESTS } else { 1 });
        let registries = (indexes.into_iter())
            .map(|(name, location, log)| Registry {
                name: name.into(),
                location,
                log,
                configured: Configured::Unknown,
                parked: Vec::new(),
            })
            .collect();
        let git = (net.clone().zip(store.clone()))
            .map(|(net, store)| Arc::new(git::Sources::new(net, store, std::env::vars_os().collect())));
        Self {
            root,
            names,
            members,
            registries,
            net,
            credentials,
            store: store.map(Store::new),
            cargo,
            trusts: None,
            kept: Vec::new(),
            writing: None,
            answered: FastMap::default(),
            indexes_read: None,
            held: Vec::new(),
            guessed: FastMap::default(),
            ahead: 0,
            deferred: Queue::default(),
            asked: FastMap::default(),
            guesses: 0,
            reading: Vec::new(),
            jobs,
            waiting: Arc::default(),
            git,
            trees: FastMap::default(),
            acquiring: FastSet::default(),
            parked: Vec::new(),
            staged,
        }
    }

    /// Verify current evidence before reusing a batch. On a miss, each admitted reader holds one
    /// decoded index at a time. Leave missing records to the registry service.
    pub(crate) async fn reuse_yanks(
        &self,
        cx: &mut Cx<'_>,
        selected: &Arc<[resolve::YankRequest]>,
        previous: Option<B3>,
        state: &mut [Option<resolve::Withdrawal>],
    ) -> Result<Option<B3>, Failure> {
        let Some(store) = self.store.clone().filter(|_| self.staged.is_empty()) else {
            return Ok(None);
        };
        let mut keys = Vec::new();
        let mut start = 0;
        for group in selected.chunk_by(|a, b| a.key == b.key) {
            let key = &group[0].key;
            let end = start + group.len();
            if let Some(entry) = self.registry(key)
                && entry.log.is_none()
            {
                keys.push((start..end, key.1, Arc::clone(&entry.name), entry.location.clone()));
            }
            start = end;
        }
        let runtime = cx.runtime();
        let names = Arc::clone(&self.names);
        let budget = runtime.buffers().clone();
        let count = selected.len();
        // Only confirmed flags travel between checkouts. Patch lists stay in the requesting checkout.
        let share = selected.iter().all(|request| !request.patches);
        let requests = Arc::clone(selected);
        let note = |digest: B3| format!("Locked withdrawals v1 {digest}");
        let (evidence, indexes, store, saved) = runtime
            .blocking(0, move || {
                let mut batch = Writer::into(crate::digest::Hashing::new(Domain::Fingerprint));
                batch.u8(store::INDEX.1);
                batch.count(keys.len());
                let indexes = keys
                    .into_iter()
                    .filter_map(|(range, name, registry, location)| {
                        batch.str(&registry);
                        location.encode(&mut batch);
                        let path = {
                            let names = names.read();
                            let name = names.text(name);
                            batch.str(name);
                            crate::format::index::path(name)
                        };
                        batch.seq(&requests[range.clone()], |writer, request| {
                            request.version.encode(writer);
                            writer.bool(request.patches);
                        });
                        let digest = match location {
                            Location::Dir(dir) => {
                                dir.join("config.json").is_file().then_some(())?;
                                let (_, bytes) = crate::sys::fs::read(&dir.join(path), &budget).ok()?;
                                B3::of(&bytes?)
                            }
                            Location::Url(url) => {
                                let note = store.note(Notes::Fetch, &format!("{url}/{path}"))?;
                                B3::from_bytes(*note.first_chunk()?)
                            }
                        };
                        batch.digest(&digest);
                        Some((range, registry, digest))
                    })
                    .collect::<Vec<_>>();
                let complete = indexes.iter().map(|(range, ..)| range.len()).sum::<usize>() == count;
                let evidence = complete.then(|| batch.finish().finish());
                let saved = evidence
                    .filter(|_| share && evidence != previous)
                    .and_then(|digest| store.note(Notes::CargoLock, &note(digest)))
                    .filter(|flags| flags.len() == count && flags.iter().all(|&flag| flag <= 1));
                (evidence, indexes, store, saved)
            })
            .await;
        if indexes.is_empty() || evidence.is_some() && evidence == previous {
            return Ok(evidence);
        }
        if let Some(flags) = saved {
            for (slot, flag) in state.iter_mut().zip(flags) {
                *slot = Some((Some(flag != 0), Vec::new()));
            }
            return Ok(evidence);
        }
        let jobs = cx.lent::<resolve::Report>().and_then(|report| report.jobs);
        let capacity = runtime.tokens().count();
        let readers = indexes.len().min(capacity).min(jobs.unwrap_or(capacity));
        let pending = Arc::new(rt::Mutex::new(indexes.into_iter()));
        let reads = (0..readers).map(|_| {
            let pending = Arc::clone(&pending);
            let selected = Arc::clone(selected);
            let store = store.clone();
            let budget = runtime.buffers().clone();
            let graph = runtime.graph().clone();
            runtime.tokens().run(move || {
                // No symbol leaves this reader. Keep historical dependency names out of the project.
                let mut names = Interner::new(&graph);
                let mut hits = Vec::new();
                for (range, registry, digest) in std::iter::from_fn(|| pending.lock().next()) {
                    let Some(body) = store.index(&record_key(&registry, &digest)) else {
                        continue;
                    };
                    // The registry service checks a miss again and reports any resource refusal.
                    let Ok(Some(records)) = decoded(Decoder::with_budget(&body, &budget, &mut names)) else {
                        continue;
                    };
                    for i in range {
                        hits.push((i, selected[i].read(&records)));
                    }
                }
                hits
            })
        });
        for read in rt::all(reads.collect()).await {
            let hits = read.map_err(|error| {
                vec![Diagnostic::error(
                    "SR6006",
                    format!("cannot admit the index read: {error}"),
                )]
            })?;
            for (i, status) in hits {
                state[i] = Some(status);
            }
        }
        if let Some(digest) = evidence.filter(|_| share)
            && let Some(flags) = state
                .iter()
                .map(|slot| slot.as_ref()?.0.map(u8::from))
                .collect::<Option<Vec<_>>>()
        {
            runtime
                .blocking(0, move || store.write_note(Notes::CargoLock, &note(digest), &flags))
                .await;
        }
        Ok(evidence.filter(|_| state.iter().all(Option::is_some)))
    }

    /// Ends the service. First each read that no solve asked stops, so each request
    /// in flight gives its capacity back to the client. Then the records and notes that wait are written, and the
    /// operation waits for each write. The answers drop on a worker, off the path of the root, with `beside`, which
    /// shares their versions, as a solution does.
    pub(crate) async fn end(mut self, runtime: &'e rt::Context, beside: impl Send + 'static) {
        drop(std::mem::take(&mut self.reading));
        drop(std::mem::take(&mut self.held));
        for registry in &mut self.registries {
            if let Configured::Reading(_) = registry.configured {
                registry.configured = Configured::Unknown;
            }
        }
        let start = runtime.trace().map(|trace| trace.now());
        loop {
            self.write(runtime, true);
            match self.writing.take() {
                Some(writing) => writing.await,
                None => break,
            }
        }
        if let (Some(trace), Some(start)) = (runtime.trace(), start) {
            trace.span("metadata", "join", start, |_| {});
        }
        runtime.release((self.answered, beside)).await;
    }

    /// The guesses read that no solve asked: each one that ended, and each one still in flight, which [`Self::end`]
    /// stops.
    pub(crate) fn wasted(&self) -> u32 {
        let read = self.guessed.keys().filter(|key| self.started(key));
        u32::try_from(read.count()).unwrap_or(u32::MAX)
    }

    /// Whether a read of `key` started: it ended, it is in flight, or it waits for the `config.json` of its index.
    fn started(&self, key: &Key) -> bool {
        self.answered.contains_key(key)
            || self.reading.iter().any(|(read, _)| read == key)
            || self.held.iter().any(|(read, _)| read == key)
    }

    /// Serves the asks of one solve until it ends. A frozen answer goes out at once. A key that a read
    /// in flight reads waits for that read, also one that an earlier solve started. Otherwise, the service reads the
    /// key from its registry index, with at most `jobs` concurrent reads. Path manifests use the engine. Each read of
    /// an index file guesses the packages that a solve likely reads next (`Versions::likely`), within [`GUESSES`].
    /// Answers go out in the order that they are ready. The records and notes of the reads are written in batches
    /// beside the solve.
    pub(crate) async fn serve(
        &mut self,
        cx: &mut Cx<'e>,
        prefer: &Prefer,
        mut asks: Receiver<Ask>,
        answers: Sender<(Key, Answer)>,
    ) {
        let (mut queue, mut wanted) = (Queue::default(), FastSet::default());
        // Start reads of locked packages before the solve (`rt::Context::ask`), within the same guess budget.
        for key in prefer.keys() {
            self.guess(key, &mut queue, &wanted);
        }
        let mut ended = Vec::new();
        loop {
            self.write(cx.runtime(), false);
            let ready = std::future::poll_fn(|context| {
                if let Poll::Ready(ask) = asks.poll_next(context) {
                    return Poll::Ready(Ready::Ask(ask));
                }
                if self.reading.len() < self.jobs
                    && self.kept.len() < RETAINED
                    && let Some((key, class)) = queue.pop(self.ahead < GUESS_BYTES)
                {
                    return Poll::Ready(Ready::Start(key, class));
                }
                self.poll_work(context).map(Ready::Done)
            })
            .await;
            match ready {
                Ready::Start(key, class) => {
                    if let Some(answer) = self.answered.get(&key).cloned() {
                        self.settle(key, answer, prefer, (&mut queue, &mut wanted), &answers);
                        continue;
                    }
                    // In-flight reads can retain runtime queue turns released only by polling. Reads and writes continue
                    // during startup waits, as plan downloads continue beside walks.
                    let (mut reading, mut writing) = (std::mem::take(&mut self.reading), self.writing.take());
                    let start = self.start(cx, &key, class, prefer);
                    let started = starting(start, (&mut reading, &mut writing), &mut ended).await;
                    (self.reading, self.writing) = (reading, writing);
                    match started {
                        Ok(Some(read)) => {
                            self.guesses += u32::from(class == Class::Guess);
                            self.reading.push((key, read));
                        }
                        Ok(None) => {}
                        Err(answer) => self.settle(key, Err(answer), prefer, (&mut queue, &mut wanted), &answers),
                    }
                    for (key, read) in ended.drain(..) {
                        self.ended(key, read, prefer, (&mut queue, &mut wanted), &answers);
                    }
                }
                Ready::Done(Done::Read(at, read)) => {
                    let (key, read) = *read;
                    drop(self.reading.swap_remove(at));
                    self.ended(key, read, prefer, (&mut queue, &mut wanted), &answers);
                }
                Ready::Done(Done::Configured(at, config)) => {
                    for (key, class) in std::mem::take(&mut self.registries[at].parked) {
                        queue.push(&key, class);
                    }
                    for (key, read) in self.configure(at, config) {
                        let answer = self.keep(key.clone(), read);
                        self.settle(key, answer, prefer, (&mut queue, &mut wanted), &answers);
                    }
                }
                Ready::Done(Done::Written) => {}
                Ready::Ask(Some((key, class, asked))) => {
                    let freed = self.guessed.remove(&key);
                    if let Some(asked) = asked {
                        self.named(&key, &asked, &mut queue, class);
                    }
                    if let Some(answer) = self.answered.get(&key) {
                        answers.send((key, answer.clone()));
                    } else {
                        let held = self.held.iter().any(|(read, _)| *read == key);
                        if !held && !self.reading.iter().any(|(read, _)| *read == key) {
                            queue.push(&key, class);
                        }
                        wanted.insert(key);
                    }
                    if let Some(bytes) = freed {
                        self.ahead -= bytes;
                        self.resume(&mut queue, &wanted);
                    }
                }
                // The solve ended.
                Ready::Ask(None) => return,
            }
        }
    }

    /// The output of `future` while service work continues between solves. Includes
    /// in-flight reads, `config.json` reads, and writes. A read that ends keeps its answer for a later solve and
    /// guesses nothing. No read starts.
    pub(crate) async fn beside<T>(&mut self, runtime: &'e rt::Context, future: impl Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        loop {
            self.write(runtime, true);
            let ready = std::future::poll_fn(|context| match future.as_mut().poll(context) {
                Poll::Ready(output) => Poll::Ready(Ok(output)),
                Poll::Pending => self.poll_work(context).map(Err),
            })
            .await;
            match ready {
                Ok(output) => return output,
                Err(Done::Read(at, read)) => {
                    let (key, read) = *read;
                    drop(self.reading.swap_remove(at));
                    drop(self.took(key, read, &mut Queue::default()));
                }
                Err(Done::Configured(at, config)) => {
                    // Each key that waited for the token asks again in the solve that reads it.
                    self.registries[at].parked.clear();
                    for (key, read) in self.configure(at, config) {
                        drop(self.keep(key, read));
                    }
                }
                Err(Done::Written) => {}
            }
        }
    }

    /// Polls the work that goes on beside the solves: each read in flight, each `config.json`, and the write in flight.
    /// Gives the first that ended.
    fn poll_work(&mut self, context: &mut std::task::Context<'_>) -> Poll<Done> {
        for (at, (_, read)) in self.reading.iter_mut().enumerate() {
            if let Poll::Ready(read) = read.as_mut().poll(context) {
                return Poll::Ready(Done::Read(at, Box::new(read)));
            }
        }
        for (at, registry) in self.registries.iter_mut().enumerate() {
            if let Configured::Reading(config) = &mut registry.configured
                && let Poll::Ready(config) = config.as_mut().poll(context)
            {
                return Poll::Ready(Done::Configured(at, config));
            }
        }
        if let Some(writing) = &mut self.writing
            && writing.as_mut().poll(context).is_ready()
        {
            self.writing = None;
            return Poll::Ready(Done::Written);
        }
        Poll::Pending
    }

    /// Starts the next store-write batch on a file worker unless a write is active. Starts at [`BATCH`] waiting
    /// reads, or flushes all waiting reads with `all`. A record or a note that cannot be written is no error: the
    /// next resolve parses its file again, or fetches it with no condition.
    fn write(&mut self, runtime: &'e rt::Context, all: bool) {
        if self.writing.is_some() || self.kept.is_empty() || (!all && self.kept.len() < BATCH) {
            return;
        }
        let Some(store) = self.store.clone() else {
            self.kept.clear();
            return;
        };
        let rest = self.kept.split_off(self.kept.len().min(BATCH));
        let batch = std::mem::replace(&mut self.kept, rest);
        self.writing = Some(Box::pin(runtime.blocking(usize::MAX, move || write(&store, batch))));
    }

    /// Takes the read of `key` that ended: it waits while the `config.json` of its index is read, else its answer is
    /// frozen and settled.
    fn ended(
        &mut self,
        key: Key,
        read: Result<Read, Diagnostic>,
        prefer: &Prefer,
        (queue, wanted): (&mut Queue, &mut FastSet<Key>),
        answers: &Sender<(Key, Answer)>,
    ) {
        if let Some(answer) = self.took(key.clone(), read, queue) {
            self.settle(key, answer, prefer, (queue, wanted), answers);
        }
    }

    /// Takes the read of `key` that ended, and gives its frozen answer. The tree of a git source gives none: each key
    /// that waited for it goes into `queue`. A read gives none while the `config.json` of its index is read.
    fn took(&mut self, key: Key, read: Result<Read, Diagnostic>, queue: &mut Queue) -> Option<Answer> {
        let read = match read {
            Ok(Read { tree: Some(tree), .. }) => {
                for (key, class) in self.acquired(key.0, tree) {
                    queue.push(&key, class);
                }
                return None;
            }
            read => read,
        };
        if self
            .registry(&key)
            .is_some_and(|registry| matches!(registry.configured, Configured::Reading(_)))
        {
            self.held.push((key, read));
            return None;
        }
        Some(self.keep(key, read))
    }

    /// Keeps the tree of the git source `source`, and gives back each key that waited for it.
    fn acquired(&mut self, source: Source, tree: Result<Arc<git::GitTree>, Diagnostic>) -> Vec<(Key, Class)> {
        self.acquiring.remove(&source);
        let (of, rest) = std::mem::take(&mut self.parked)
            .into_iter()
            .partition(|(key, _)| key.0 == source);
        self.parked = rest;
        self.trees.insert(source, tree);
        of
    }

    /// Starts one acquisition for `key`'s git tree at `url`, unless active. Uses the locked revision,
    /// or otherwise the source reference. The key waits for the tree as `class`.
    fn acquire(
        &mut self,
        runtime: &'e rt::Context,
        (key, class): (&Key, Class),
        prefer: &Prefer,
        (url, reference): (&str, &crate::project::GitRef),
    ) -> Result<Option<Reading<'e>>, Diagnostic> {
        let Some(sources) = self.git.clone() else {
            return Err(unavailable(&format!("the git repository `{url}`")));
        };
        let origin = vcs::Origin::parse(url, vcs::Author::User)?;
        let want = match prefer.revision_of(&key.0) {
            Some(revision) => vcs::Reference::Revision(revision),
            None => git::reference(reference)?,
        };
        self.parked.push((key.clone(), class));
        if !self.acquiring.insert(key.0.clone()) {
            return Ok(None);
        }
        let key = key.clone();
        Ok(Some(Box::pin(async move {
            let tree = sources.acquire(runtime, &origin, &want).await.map(Arc::new);
            let read = Read {
                tree: Some(tree),
                ..Read::of(Versions::new(Vec::new()), None)
            };
            (key, Ok(read))
        })))
    }

    fn registry(&self, key: &Key) -> Option<&Registry<'e>> {
        match &key.0 {
            Source::Registry(name) => self.registries.iter().find(|registry| registry.name == *name),
            Source::Path(_) | Source::Git { .. } => None,
        }
    }

    /// An age cutoff inside this hour can change the solver's answer while its index bytes stay the same.
    pub(crate) fn stable_age(&self, age: u64, hour: i64) -> bool {
        let span = i64::try_from(age).unwrap_or(i64::MAX);
        age == 0
            || self
                .answered
                .values()
                .filter_map(|answer| answer.as_ref().ok())
                .all(|versions| {
                    versions.candidates().iter().all(|candidate| {
                        candidate
                            .published
                            .is_none_or(|published| published.saturating_add(span).div_euclid(3600) != hour)
                    })
                })
    }

    /// Takes the outcome of the `config.json` of the index of the registry `at`, and gives back each read of that
    /// registry that waited for it.
    fn configure(
        &mut self,
        at: usize,
        config: Result<sparse::Token, Diagnostic>,
    ) -> Vec<(Key, Result<Read, Diagnostic>)> {
        let registry = &mut self.registries[at];
        registry.configured = match config {
            Ok(token) => Configured::Sparse(token.map(Arc::from)),
            Err(error) => Configured::Refused(error),
        };
        let name = Arc::clone(&registry.name);
        let (of, rest) = (std::mem::take(&mut self.held).into_iter())
            .partition(|(key, _)| matches!(&key.0, Source::Registry(held) if *held == name));
        self.held = rest;
        of
    }

    /// Freezes the answer of the read of `key`, and keeps its store record and its note. Returns the answer. An index
    /// with no `config.json` gives its error in place of each answer.
    fn keep(&mut self, key: Key, read: Result<Read, Diagnostic>) -> Answer {
        let read = match self.registry(&key).map(|registry| &registry.configured) {
            Some(Configured::Refused(error)) => Err(error.clone()),
            _ => read,
        };
        if let Some(indexes) = &mut self.indexes_read {
            if let Ok(Read {
                index: Some((url, digest)),
                ..
            }) = &read
            {
                indexes.insert(url.clone(), *digest);
            } else {
                self.indexes_read = None;
            }
        }
        let answer = read.map(|read| {
            if read.record.is_some() || read.note.is_some() {
                self.kept.push((read.record, read.note));
            }
            if let Some(bytes) = self.guessed.get_mut(&key) {
                *bytes = read.versions.table_bytes();
                self.ahead += *bytes;
            }
            Arc::new(read.versions)
        });
        self.answered.insert(key, answer.clone());
        answer
    }

    /// Sends the frozen `answer` of `key` when the solve asked for the key, and queues the guesses of its record.
    fn settle(
        &mut self,
        key: Key,
        answer: Answer,
        prefer: &Prefer,
        (queue, wanted): (&mut Queue, &mut FastSet<Key>),
        answers: &Sender<(Key, Answer)>,
    ) {
        if wanted.remove(&key) {
            answers.send((key.clone(), answer.clone()));
        }
        if let Ok(versions) = &answer {
            let none = Asked::default();
            let asked = self.asked.get(&key).unwrap_or(&none);
            // A refusal of the names drops only the guesses: they read ahead, and the solve reads what it needs.
            let likely = versions.likely(prefer.versions(&key.0, key.1), asked, &self.names);
            for (written, features) in likely.unwrap_or_default() {
                let guess = (written.0.clone(), written.1);
                self.named(&guess, &Asked::of(written).with(features), queue, Class::Guess);
                self.guess(&guess, queue, wanted);
            }
        }
        self.answered.entry(key).or_insert(answer);
    }

    /// Merges what an edge asks. New features expand a frozen answer through the existing read queue.
    fn named(&mut self, key: &Key, asked: &Asked, queue: &mut Queue, class: Class) {
        let changed = match self.asked.get_mut(key) {
            Some(held) => held.add(asked),
            None => {
                self.asked.insert(key.clone(), asked.clone());
                true
            }
        };
        if changed && self.answered.contains_key(key) {
            queue.push(key, class);
        }
    }

    /// Queues a new guess, or keeps it until a solve frees its budget slot.
    fn guess(&mut self, key: &Key, queue: &mut Queue, wanted: &FastSet<Key>) {
        if self.answered.contains_key(key) || wanted.contains(key) || self.guessed.contains_key(key) {
            return;
        }
        if self.guessed.len() >= GUESSES {
            self.deferred.push(key, Class::Guess);
            return;
        }
        self.guessed.insert(key.clone(), 0);
        queue.push(key, Class::Guess);
    }

    /// Queues deferred guesses in order while the budget has space.
    fn resume(&mut self, queue: &mut Queue, wanted: &FastSet<Key>) {
        while self.guessed.len() < GUESSES
            && let Some((key, _)) = self.deferred.pop(true)
        {
            self.guess(&key, queue, wanted);
        }
    }

    /// Starts reading `key`, available to a solve when `class` permits. Reads registry index files from directories
    /// on token helpers or from URLs. Reads the registry checksum lookup beside them. A path package is
    /// an engine query, and its answer is ready at once, as is SR6006 for metadata that this machine cannot read.
    async fn start(
        &mut self,
        cx: &mut Cx<'e>,
        key: &Key,
        class: Class,
        prefer: &Prefer,
    ) -> Result<Option<Reading<'e>>, Diagnostic> {
        let name = key.1;
        if let Some(read) = self.staged(key).map_err(exceeded)? {
            return Ok(Some(Box::pin(std::future::ready((key.clone(), Ok(read))))));
        }
        let at = match &key.0 {
            Source::Registry(registry) => match self.registries.iter().position(|known| known.name == *registry) {
                Some(at) => at,
                None if &**registry == CRATES_IO => {
                    let error = unavailable(&format!("the registry `{CRATES_IO}`"));
                    return Err(
                        error.help("set the `index` key to the URL of a sparse index, or to a directory in its layout")
                    );
                }
                None => {
                    let error = unavailable(&format!("the registry `{registry}`"));
                    return Err(error.help("name it and the URL of its sparse index in the root `[registries]` table"));
                }
            },
            Source::Git { url, reference } => {
                let tree = match self.trees.get(&key.0) {
                    Some(Ok(tree)) => Arc::clone(tree),
                    Some(Err(error)) => return Err(error.clone()),
                    None => return self.acquire(cx.runtime(), (key, class), prefer, (url, reference)),
                };
                let read = git_read(cx, key, &tree).await?;
                return Ok(Some(Box::pin(std::future::ready((key.clone(), Ok(read))))));
            }
            Source::Path(dir) => {
                let query = (self.root.dir.clone(), PathBuf::from(dir));
                let package = cx.get::<Dependency>(&query).await.map_err(one)?;
                let candidate = path_candidate(cx, &self.root, &self.members, &package, dir)
                    .await
                    .map_err(one)?;
                let versions = Versions::new(vec![candidate]);
                return Ok(Some(Box::pin(std::future::ready((
                    key.clone(),
                    Ok(Read::of(versions, None)),
                )))));
            }
        };
        let runtime = cx.runtime();
        let path = crate::format::index::path(self.names.read().text(name));
        let (names, store, budget) = (Arc::clone(&self.names), self.store.clone(), runtime.buffers().clone());
        let (key, waiting) = (key.clone(), Arc::clone(&self.waiting));
        let registry = Arc::clone(&self.registries[at].name);
        let (file, index): (String, Indexing<'e>) = match (self.registries[at].location.clone(), self.net.clone()) {
            (Location::Dir(index), _) => {
                self.sparse(runtime, at, &index).await?;
                let path = index.join(&path);
                let file = path.display().to_string();
                let (store, registry) = (store.clone(), Arc::clone(&registry));
                let read = Box::pin(async move {
                    let named = Arc::clone(&registry);
                    let read = move || read(&path, &named, &names, store.as_ref(), &budget);
                    let read = admitted(runtime, &waiting, read).await.and_then(std::convert::identity);
                    let read = read.map(|(versions, record)| Read::of(versions, record));
                    read.map_err(|error| {
                        let message = format!(
                            "cannot read the index of `{registry}` in `{}`: {error}",
                            index.display()
                        );
                        Diagnostic::error("SR6006", message)
                    })
                });
                (file, read)
            }
            (Location::Url(base), Some(net)) => {
                let credentials = Arc::clone(&self.credentials);
                // Offline, the held index files answer, so the registry needs no `config.json` and no token. crates.io is
                // known to have a sparse index with no token.
                if let (Configured::Unknown, true) = (
                    &self.registries[at].configured,
                    net.offline() || base == CRATES_IO_SPARSE,
                ) {
                    self.registries[at].configured = Configured::Sparse(None);
                }
                if let Configured::Unknown = self.registries[at].configured {
                    let (net, base, name) = (Arc::clone(&net), base.clone(), Arc::clone(&registry));
                    let config = async move {
                        let configured = sparse::configured(runtime, &net, &credentials, (&name, &base)).await;
                        configured.map(|(_, token)| token)
                    };
                    self.registries[at].configured = Configured::Reading(Box::pin(config));
                }
                let token = match &self.registries[at].configured {
                    Configured::Refused(error) => return Err(error.clone()),
                    Configured::Sparse(token) => token.clone(),
                    // A registry with a provider can need its token for each request, so its reads wait for it.
                    Configured::Reading(_) | Configured::Unknown if self.credentials.provides(&registry) => {
                        self.registries[at].parked.push((key.clone(), class));
                        return Ok(None);
                    }
                    Configured::Reading(_) | Configured::Unknown => None,
                };
                let url = format!("{base}/{path}");
                let locked = (self.trusts.clone().filter(|_| self.registries[at].log.is_none()))
                    .map(|answered| (answered, prefer.versions(&key.0, name).to_vec()))
                    .filter(|(_, locked)| !locked.is_empty());
                let (store, registry) = (store.clone(), Arc::clone(&registry));
                let (cargo, at) = (self.cargo.clone(), url.clone());
                let read = Box::pin(async move {
                    let to = (registry, names, store, budget);
                    fetch((runtime, &waiting), &net, (at, token), class, to, cargo, locked).await
                });
                (url, read)
            }
            (Location::Url(_), None) => return Err(unavailable(&format!("the registry `{registry}`"))),
        };
        let reading: Reading<'e> = match (self.registries[at].log.clone(), self.net.clone()) {
            (Some(log), Some(net)) => {
                let floor = prefer.publisher(&key.0, name).cloned();
                let package = self.names.read().text(name).to_owned();
                Box::pin(async move {
                    let lookup = log::lookup(runtime, &net, store.as_ref(), (&log, &path), urgency(class));
                    let (read, lookup) = rt::both(index, lookup).await;
                    let read = checked(
                        runtime,
                        &net,
                        store.as_ref(),
                        (read, lookup),
                        (&log, &file, (&package, name)),
                        floor.as_ref(),
                    );
                    (key, read.await)
                })
            }
            (Some(_), None) => return Err(unavailable(&format!("the checksum log of the registry `{registry}`"))),
            (None, _) => Box::pin(async move { (key, index.await) }),
        };
        Ok(Some(reading))
    }

    /// The answer of `key` from the lines of the versions that the operation stages for its package, with
    /// no read of its index. `None` when the operation stages no version of it.
    ///
    /// # Errors
    ///
    /// The names cannot take a name of a line.
    fn staged(&self, key: &Key) -> io::Result<Option<Read>> {
        let Source::Registry(registry) = &key.0 else {
            return Ok(None);
        };
        let names = self.names.read();
        let lines: Vec<&Staged> = (self.staged.iter())
            .filter(|staged| *staged.registry == **registry && staged.name == names.text(key.1))
            .collect();
        drop(names);
        if lines.is_empty() {
            return Ok(None);
        }
        let joining = Joining::new(&self.names);
        let candidates = (lines.iter())
            .filter_map(|staged| Candidate::read(&joining, registry, staged.line.as_bytes()).transpose())
            .map(|candidate| {
                candidate.map(|candidate| Candidate {
                    log: resolve::Logged::Staged,
                    ..candidate
                })
            })
            .collect::<io::Result<_>>()?;
        Ok(Some(Read::of(Versions::new(candidates), None)))
    }

    /// Checks once that the directory `index` of the registry `at` holds a `config.json`, as the index of a sparse
    /// registry does.
    async fn sparse(&mut self, runtime: &'e rt::Context, at: usize, index: &Path) -> Result<(), Diagnostic> {
        let registry = &mut self.registries[at];
        if let Configured::Unknown = registry.configured {
            let config = index.join("config.json");
            registry.configured = match runtime.blocking(0, move || config.is_file()).await {
                true => Configured::Sparse(None),
                false => {
                    let error = unavailable(&format!("the registry `{}`", registry.name));
                    let note = format!("`{}` holds no `config.json` of a sparse index", index.display());
                    Configured::Refused(error.note(note))
                }
            };
        }
        match &registry.configured {
            Configured::Refused(error) => Err(error.clone()),
            _ => Ok(()),
        }
    }

    /// The proof of each entry of `entries` against the checksum log of the registry of its source: each
    /// version that enters a lock. It borrows nothing of the service, so the service can go on beside it.
    ///
    /// # Errors
    ///
    /// SR7004 for a log that cannot answer, and SR7006 for a proof that fails.
    pub(crate) fn prove(
        &self,
        runtime: &'e rt::Context,
        entries: Vec<(Source, Arc<resolve::LogEntry>)>,
    ) -> impl Future<Output = Result<(), Diagnostic>> + 'e {
        let logs: Vec<(Arc<str>, Arc<Log>)> = (self.registries.iter())
            .filter_map(|registry| Some((Arc::clone(&registry.name), Arc::clone(registry.log.as_ref()?))))
            .collect();
        let (net, store) = (self.net.clone(), self.store.clone());
        async move {
            for (registry, log) in logs {
                let of: Vec<(u64, String)> = (entries.iter())
                    .filter(|(source, _)| matches!(source, Source::Registry(name) if *name == registry))
                    .map(|(_, entry)| (entry.leaf, entry.line.clone()))
                    .collect();
                if of.is_empty() {
                    continue;
                }
                let Some(net) = &net else {
                    return Err(unavailable(&format!("the checksum log of the registry `{registry}`")));
                };
                log::prove(runtime, net, store.as_ref(), &log, of).await?;
            }
            Ok(())
        }
    }

    /// Ends one solve. In-flight reads continue, so later solves requesting their
    /// keys wait only for those reads. Reads waiting for `config.json` keep waiting. Each guess that no read started
    /// drops: it is no guess. What the reads gave the store starts to write.
    pub(crate) fn flush(&mut self, runtime: &'e rt::Context) {
        // A key that waited for its tree is asked again by the next solve.
        self.parked.clear();
        // Here, not at the end of the asks: a solve can end before its service sees that end.
        let guessed = std::mem::take(&mut self.guessed);
        self.guessed = guessed.into_iter().filter(|(key, _)| self.started(key)).collect();
        self.write(runtime, true);
    }
}

/// Fetches the index file at `url` as soon as `class` says, and reads its record on a token helper. A response of 304
/// takes the record of the bytes of the note from the store. When the store has none, the file comes again with no
/// condition. With versions in `locked`, a held file that has each one answers with no request, and sets the flag.
async fn fetch(
    (runtime, waiting): (&rt::Context, &Arc<Waiting>),
    net: &Net,
    (url, token): (String, Option<Arc<str>>),
    class: Class,
    (registry, names, store, budget): (Arc<str>, Arc<crate::model::Names>, Option<Store>, rt::Budget),
    cargo: Option<CargoHome>,
    locked: Option<(Arc<AtomicBool>, Vec<Version>)>,
) -> Result<Read, Diagnostic> {
    let unadmitted = |error| Diagnostic::error("SR6006", format!("cannot admit the index read of `{url}`: {error}"));
    let urgency = urgency(class);
    let mut held = (locked.as_ref()).map_or(Held::Checked, |(answered, _)| Held::Answers(answered));
    let old = |held: Held<'_>, versions: &Versions| {
        let has = |version: &Version| versions.candidates().iter().any(|listed| listed.version == *version);
        matches!(held, Held::Answers(_)) && locked.iter().any(|(_, locked)| !locked.iter().all(has))
    };
    loop {
        let (registry, names, store, budget) =
            (Arc::clone(&registry), Arc::clone(&names), store.clone(), budget.clone());
        let start = runtime.trace().map(|trace| trace.now());
        let copies = store.as_ref().map(|store| (store, Notes::Fetch));
        let file = sparse::file(
            runtime,
            net,
            copies,
            cargo.as_ref().map(|home| (home, Rows::Cargo as fn(_, _) -> _)),
            (&url, token.as_deref()),
            (urgency, held),
        )
        .await?;
        if let (Some(trace), Some(start)) = (runtime.trace(), start) {
            trace.span_alone("metadata fetch", &url, start, |_| {});
        }
        match file {
            Fetched::Absent => {
                // An earlier response must not supply versions after a refresh removes the package.
                return Ok(Read {
                    note: Some((url, Vec::new())),
                    ..Read::of(Versions::new(Vec::new()), None)
                });
            }
            Fetched::Same(digest) => {
                let recorded = move || recorded(&registry, &digest, &names, store.as_ref(), &budget);
                let recorded = admitted(runtime, waiting, recorded)
                    .await
                    .map_err(unadmitted)?
                    .map_err(exceeded)?;
                match recorded {
                    Some(versions) if old(held, &versions) => held = Held::Checked,
                    Some(versions) => {
                        return Ok(Read {
                            index: Some((url, digest)),
                            ..Read::of(versions, None)
                        });
                    }
                    None => held = Held::Unused,
                }
            }
            Fetched::File(bytes, note) => {
                let digest = note.as_ref().map(|note| note.digest);
                let observed = runtime
                    .trace()
                    .map(|trace| (Arc::clone(trace), url.clone(), trace.now()));
                let parse = move || {
                    let start = observed.as_ref().map(|(trace, _, _)| trace.now());
                    let (parsed, digest, size) = match &bytes {
                        Rows::Http(body) => {
                            let digest = digest.unwrap_or_else(|| B3::of(body));
                            let lines = body.split(|&byte| byte == b'\n');
                            (
                                parsed(lines, digest, &registry, &names, store.as_ref(), &budget),
                                digest,
                                body.len(),
                            )
                        }
                        Rows::Cargo(cache, size) => {
                            let digest = digest.expect("a Cargo cache has a verified validator");
                            let lines = cache.rows().flat_map(|row| row.split(|&byte| byte == b'\n'));
                            (
                                parsed(lines, digest, &registry, &names, store.as_ref(), &budget),
                                digest,
                                *size,
                            )
                        }
                    };
                    if let (Some((trace, url, queued)), Some(start)) = (observed, start) {
                        trace.span("metadata parse", &url, start, |w| {
                            w.key("bytes");
                            w.u64(size as u64);
                            w.key("queue_ns");
                            w.u64(start.saturating_sub(queued));
                        });
                    }
                    parsed.map(|data| (data, digest))
                };
                let ((versions, record), hash) = admitted(runtime, waiting, parse)
                    .await
                    .map_err(unadmitted)?
                    .map_err(exceeded)?;
                if old(held, &versions) {
                    held = Held::Checked;
                    continue;
                }
                return Ok(Read {
                    versions,
                    record,
                    index: digest.map(|digest| (url.clone(), digest)),
                    // A registry without a validator still has a digest for offline and locked checks.
                    note: Some((url, note.map_or_else(|| hash.as_bytes().to_vec(), |note| note.bytes))),
                    tree: None,
                });
            }
        }
    }
}

/// Runs `work` on an index file with a CPU token, and with the same token all other work in `waiting`. A file takes about
/// a millisecond. So on a busy machine, the files that wait need one grant, not a place in the machine queue for each.
///
/// # Errors
///
/// The machine refuses the token.
async fn admitted<T: Send + 'static>(
    runtime: &rt::Context,
    waiting: &Arc<Waiting>,
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    let (done, mut result) = tokio::sync::oneshot::channel();
    waiting.lock().push_back(Box::new(move || {
        // A read that ended early needs no result.
        if !done.is_closed() {
            drop(done.send(work()));
        }
    }));
    let queue = Arc::clone(waiting);
    let run = runtime.tokens().run(move || {
        for work in std::iter::from_fn(|| queue.lock().pop_front()) {
            work();
        }
    });
    let ran = "each piece of work in the queue runs";
    match rt::until(&mut result, run).await {
        Err(result) => Ok(result.expect(ran)),
        Ok(admission) => {
            admission?;
            // The token of another read can still run this work.
            Ok(result.await.expect(ran))
        }
    }
}

/// The output of `start`, the start of a read, while each read of `reading` and the write `writing` go on. A read that
/// ends moves to `ended`.
async fn starting<T>(
    start: impl Future<Output = T>,
    (reading, writing): (&mut Vec<(Key, Reading<'_>)>, &mut Option<Writing<'_>>),
    ended: &mut Vec<(Key, Result<Read, Diagnostic>)>,
) -> T {
    let mut start = std::pin::pin!(start);
    std::future::poll_fn(|context| {
        let mut at = 0;
        while at < reading.len() {
            match reading[at].1.as_mut().poll(context) {
                Poll::Ready(read) => {
                    drop(reading.swap_remove(at));
                    ended.push(read);
                }
                Poll::Pending => at += 1,
            }
        }
        if writing
            .as_mut()
            .is_some_and(|write| write.as_mut().poll(context).is_ready())
        {
            *writing = None;
        }
        start.as_mut().poll(context)
    })
    .await
}

/// The class of a request of the network for a read of `class`.
const fn urgency(class: Class) -> net::Class {
    match class {
        Class::Wait => net::Class::Wait,
        Class::Soon => net::Class::Soon,
        Class::Guess => net::Class::Guess,
    }
}

/// The read of the index file `file` with the entries of its lookup in `log`, which each candidate takes.
/// A package with no lookup has no logged version. A checksum mismatch between index and log entry causes
/// SR6017 after proof of log inclusion. Otherwise, proof failure gives its own error.
async fn checked(
    runtime: &rt::Context,
    net: &Net,
    store: Option<&Store>,
    (read, lookup): (Result<Read, Diagnostic>, Result<Option<String>, Diagnostic>),
    (log, file, package): (&Log, &str, (&str, Sym)),
    floor: Option<&(Version, String)>,
) -> Result<Read, Diagnostic> {
    let mut read = read?;
    let text = lookup?.unwrap_or_default();
    let differs = log::attach(&mut read.versions, package, (&log.url, &text), floor)?;
    let Some((at, entry, logged)) = differs.into_iter().next() else {
        return Ok(read);
    };
    log::prove(runtime, net, store, log, vec![(entry.leaf, entry.line.clone())]).await?;
    let candidate = &read.versions.candidates()[at];
    let indexed = candidate
        .checksum
        .map(|checksum| checksum.hex().digits(64).to_owned())
        .unwrap_or_default();
    let message = format!(
        "the checksum of version {} differs between the index and the checksum log of its registry",
        candidate.version
    );
    Err(Diagnostic::error("SR6017", message)
        .note(format!("the index file `{file}` gives sha256 {indexed}"))
        .note(format!(
            "the log at `{}` gives sha256 {} at leaf {}",
            log.url,
            logged.hex().digits(64),
            entry.leaf
        ))
        .help(
            "the index, a CDN, or a mirror serves other bytes than the registry published: report it to the registry",
        ))
}

/// Creates each record of `batch` in `index/` of `store`, then notes each fetched file of `batch`. A record or a note
/// that cannot be written is a miss of the cache, and the others are still written.
fn write(store: &Store, batch: Vec<Kept>) {
    let mut notes = Vec::new();
    for (record, note) in batch {
        if let Some((key, body)) = record {
            // An index that cannot be cached costs a later request. The current request has its bytes.
            drop(store.write_index(&key, body));
        }
        notes.extend(note);
    }
    for (url, note) in notes {
        store.write_note(Notes::Fetch, &url, &note);
    }
}

/// The first of `errors`, with the message of each other one as a note.
fn one(errors: Vec<Diagnostic>) -> Diagnostic {
    let mut errors = errors.into_iter();
    let first = errors
        .next()
        .unwrap_or_else(|| Diagnostic::error("SR9001", "internal error: a failure with no error"));
    errors.fold(first, |first, other| {
        first.note(format!("{}: {}", other.code, other.message))
    })
}

/// SR7007: a run with no network needs what `message` names.
pub(crate) fn offline(message: String) -> Diagnostic {
    Diagnostic::error("SR7007", message).help("run the command once with the network, then run it offline")
}

/// SR6006: metadata that this machine cannot read. It is never an incompatibility.
fn unavailable(what: &str) -> Diagnostic {
    Diagnostic::error(
        "SR6006",
        format!("the metadata of {what} is not available on this machine"),
    )
}

/// The record of the index file at `path`, and the store record to write when the store had none: its key and body.
/// A missing file is a package with no version, as status 404 is in the sparse protocol.
fn read(
    path: &Path,
    registry: &str,
    names: &Names,
    store: Option<&Store>,
    budget: &rt::Budget,
) -> io::Result<(Versions, Option<Record>)> {
    let bytes = match crate::sys::fs::read(path, budget) {
        Ok((_, Some(bytes))) => bytes,
        Ok((_, None)) => return Ok((Versions::new(Vec::new()), None)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Versions::new(Vec::new()), None)),
        Err(error) => return Err(error),
    };
    parsed(
        bytes.split(|&byte| byte == b'\n'),
        B3::of(&bytes),
        registry,
        names,
        store,
        budget,
    )
}

/// The key of the store record of the index file of `registry` whose bytes have `digest`.
fn record_key(registry: &str, digest: &B3) -> B3 {
    let mut key = Encoder::new(Domain::Index);
    key.str(registry);
    key.digest(digest);
    key.finish()
}

/// The record of the index file of `registry` whose bytes have `digest`, from `store`. An error is a refusal of the
/// names.
fn recorded(
    registry: &str,
    digest: &B3,
    names: &Names,
    store: Option<&Store>,
    budget: &rt::Budget,
) -> io::Result<Option<Versions>> {
    let Some(body) = store.and_then(|store| store.index(&record_key(registry, digest))) else {
        return Ok(None);
    };
    // Reads run at once on token helpers, so each interns through its own `Joining`.
    let joining = Joining::new(names);
    decoded(Decoder::joining(&body, budget, &joining))
}

/// A record must decode in full. Report any refusal to intern a name.
fn decoded(mut d: Decoder<'_>) -> io::Result<Option<Versions>> {
    let versions = Versions::decode(&mut d).filter(|_| d.rest().is_empty());
    d.exhausted.map_or(Ok(versions), Err)
}

/// The record for index-file `lines`, retrieved from the store by byte digest. Otherwise, parses it and gives the
/// store record's key and body to write. An error is a refusal of the names.
fn parsed<'a>(
    lines: impl Iterator<Item = &'a [u8]>,
    digest: B3,
    registry: &str,
    names: &Names,
    store: Option<&Store>,
    budget: &rt::Budget,
) -> io::Result<(Versions, Option<Record>)> {
    if let Some(versions) = recorded(registry, &digest, names, store, budget)? {
        return Ok((versions, None));
    }
    let joining = Joining::new(names);
    let candidates = lines
        .filter_map(|line| Candidate::read(&joining, registry, line).transpose())
        .collect::<io::Result<_>>()?;
    let versions = Versions::new(candidates);
    let record = store.map(|_| {
        let interner = names.read();
        let mut w = Writer::into(record::start(store::INDEX)).with_names(&interner);
        versions.encode(&mut w);
        (record_key(registry, &digest), w.finish())
    });
    Ok((versions, record))
}

/// The one candidate of the path package `package` in `dir`, relative to the root. A
/// package with no version is `0.0.0`, as in Cargo. An edge whose path names a `members` entry binds that member. It
/// constrains no version and binds no record. Features still enable optional member edges.
pub(crate) async fn path_candidate(
    cx: &mut Cx<'_>,
    root: &Root,
    members: &Paths,
    package: &Package,
    dir: &str,
) -> Result<Candidate, Failure> {
    let mut deps = Vec::with_capacity(package.deps.len());
    for dep in &package.deps {
        deps.push(match &dep.target {
            Target::External(written) if names_member(cx, &root.dir, members, &written.source).await?.is_some() => {
                Dep {
                    target: Target::Member(written.name),
                    ..dep.clone()
                }
            }
            _ => dep.clone(),
        });
    }
    Ok(Candidate {
        name: package.name,
        version: package.version.as_deref().cloned().unwrap_or(Version::new(0, 0, 0)),
        source: Source::Path(dir.to_owned()),
        deps,
        features: package.features.clone(),
        links: package.links,
        rust_version: package.rust_version.as_deref().and_then(resolve::release),
        yanked: false,
        checksum: None,
        published: None,
        unsupported: None,
        log: resolve::Logged::Unchecked,
        pinned: None,
    })
}

/// The git `key` read from `tree`. Selects the first same-name package in the tree index and lowers it
/// through query `Acquired`. SR8007 when the tree holds no package of the name.
async fn git_read(cx: &mut Cx<'_>, key: &Key, tree: &git::GitTree) -> Result<Read, Diagnostic> {
    let name = cx.names().read().text(key.1).to_owned();
    let Some(dir) = tree.package(&name) else {
        let held: Vec<&str> = (tree.receipt.packages.iter()).map(|(name, ..)| name.as_str()).collect();
        let message = format!(
            "`{}` at `{}` holds no package `{name}`",
            tree.receipt.origin,
            tree.revision.hex()
        );
        let note = match held.is_empty() {
            true => "it holds no package".to_owned(),
            false => format!("it holds {}", held.join(", ")),
        };
        return Err(Diagnostic::error("SR8007", message).note(note));
    };
    let path = match dir {
        "" => tree.dir.clone(),
        dir => format!("{}/{dir}", tree.dir),
    };
    let package = cx.get::<Acquired>(&path).await.map_err(one)?;
    let candidate = git_candidate(&package, &key.0, tree, dir);
    Ok(Read::of(Versions::new(vec![candidate]), None))
}

/// The one candidate of the package `package` in the directory `dir` of the git tree `tree` of `source`.
/// A path dependency inside the tree takes the git source of the tree, so a resolve finds it in the package index.
fn git_candidate(package: &Package, source: &Source, tree: &git::GitTree, dir: &str) -> Candidate {
    let inside = |path: &str| Path::new(path).starts_with(&tree.dir);
    let edge = |dep: &Dep| match &dep.target {
        Target::External(written) if matches!(&written.source, Source::Path(path) if inside(path)) => Dep {
            target: Target::External(Box::new(crate::project::Requirement {
                source: source.clone(),
                ..(**written).clone()
            })),
            ..dep.clone()
        },
        _ => dep.clone(),
    };
    Candidate {
        name: package.name,
        version: package.version.as_deref().cloned().unwrap_or(Version::new(0, 0, 0)),
        source: source.clone(),
        deps: package.deps.iter().map(edge).collect(),
        features: package.features.clone(),
        links: package.links,
        rust_version: package.rust_version.as_deref().and_then(resolve::release),
        yanked: false,
        checksum: None,
        published: None,
        unsupported: None,
        log: resolve::Logged::Unchecked,
        pinned: Some(Arc::new(resolve::Pinned {
            revision: tree.revision,
            dir: dir.to_owned(),
        })),
    }
}

#[cfg(test)]
mod tests;
