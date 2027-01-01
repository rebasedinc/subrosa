//! The incremental engine (overview §4.1).
//!
//! Each derived fact is a [`Query`]: a pure function of other queries. The
//! engine keeps its value with these items:
//! - `changed_at`: the revision at which it last changed.
//! - `verified_at`: the revision at which it was last checked.
//! - A fingerprint: the BLAKE3 of its state encoding.
//! - The dependencies it read, in order.
//!
//! Input queries read the world. A stamp of what an input read
//! (`inputs::Stamp`) verifies it without a second read.
//!
//! To read a node at the current revision (red-green):
//!
//! 1. If it was verified at this revision, use it.
//! 2. If not, verify each dependency in the recorded order. If none changed
//!    after the node was verified, the node is green: mark it verified.
//! 3. If not, compute it again. If the new fingerprint equals the old one, keep
//!    `changed_at` (early cutoff), so nothing that read it computes again.
//!
//! A query that reads itself, directly or through others, fails with SR9002.
//!
//! A failure holds for its revision only. The node keeps its last value beside
//! the failure, and the next revision goes on from that value, in the same run
//! or from the saved state. So a build after a compile error still knows the
//! build before it. When a computation gives a value in spite of a failed read,
//! that read drops its last value. So both compute again.
//!
//! A computation can also remember a fact that it computed itself, with the
//! reads that gave it (`Cx::remember`). A later computation recalls the fact
//! while none of those reads changed (`Cx::recall`). So a build that computes
//! again keeps the result of each action whose inputs did not change.

pub mod inputs;
mod table;

use std::{
    any::Any,
    borrow::Borrow,
    cell::OnceCell,
    fmt,
    future::Future,
    hash::{Hash, Hasher},
    io,
    ops::{Deref, Range},
    path::{Component, Path, PathBuf},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use inputs::Stamp;
use table::Table;

use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Hashing, Sink},
    format::state::{self, Decoder, Discard, Header, Persist, Writer},
    model::{
        self, Id, Interner, Names, Sym,
        hash::{FastMap, FastSet},
    },
    sys::{fs::Metadata, rt},
};

/// State hashes through 64 KiB stay local. Larger buffers use compute admission.
const INLINE_STATE: usize = 64 * 1024;

/// The diagnostics a failed query reports.
pub type Failure = Vec<Diagnostic>;

/// A kind of fact the engine computes and keeps.
pub trait Query: 'static {
    /// The kind's name, fixed forever: the state file records it.
    const NAME: &'static str;
    /// Whether it reads the world rather than other queries.
    const INPUT: bool = false;
    /// Whether verification recomputes this input and compares its value instead of trusting a metadata stamp.
    const VERIFY_VALUE: bool = false;
    /// Whether a save keeps each record of it past [`WINDOW`], with each record that it reads.
    const KEPT: bool = false;
    /// What identifies one fact of this kind. A lookup takes the whole key, also when the engine holds the fact.
    type Key: Persist + fmt::Debug + Send + Sync + 'static;
    /// The fact.
    type Value: Persist + Send + Sync;

    /// Computes the fact, reading other queries through `cx`.
    ///
    /// # Errors
    ///
    /// The diagnostics that make it impossible.
    fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> impl Future<Output = Result<Self::Value, Failure>>;

    /// For an input, the path that `compute` reads. Drift reports this path.
    /// A matching trusted stamp verifies the input unless [`Self::VERIFY_VALUE`] requires recomputation.
    fn watched(_key: Self::Key) -> Option<PathBuf> {
        None
    }
}

/// An immutable query value shared by the engine, workers, and its readers.
pub struct Value<T>(Arc<Held<T>>);

struct Held<T> {
    value: T,
    // Release capacity after the payload drops.
    _reservation: rt::Reservation,
}

impl<T> Value<T> {
    /// The bytes of the allocation of the `Arc`. Its two counters come first, and the alignment of `Held<T>` pads them.
    const HELD: usize = (2 * size_of::<usize>()).next_multiple_of(align_of::<Held<T>>()) + size_of::<Held<T>>();

    fn new(value: T, budget: &rt::Budget, allocated: usize) -> io::Result<Self> {
        let reservation = budget.reserve(allocated.saturating_add(Self::HELD))?;
        Ok(Self::admitted(value, reservation))
    }

    fn admitted(value: T, reservation: rt::Reservation) -> Self {
        Self(Arc::new(Held {
            value,
            _reservation: reservation,
        }))
    }
}

impl<T> Clone for Value<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Deref for Value<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0.value
    }
}

impl<T> AsRef<T> for Value<T> {
    fn as_ref(&self) -> &T {
        &self.0.value
    }
}

impl<T: fmt::Debug> fmt::Debug for Value<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.value.fmt(f)
    }
}

impl Borrow<Path> for Value<PathBuf> {
    fn borrow(&self) -> &Path {
        self.0.value.as_path()
    }
}

impl<T: Hash> Hash for Value<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.value.hash(state);
    }
}

impl<T: PartialEq> PartialEq for Value<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0.value == other.0.value
    }
}

impl<T: Eq> Eq for Value<T> {}

/// A value as its reader receives it: decoded, or still its encoding in the loaded state file. Each
/// [`Encoded::decode`] of an encoding gives a new value, so a reader that streams holds one value at a time.
pub struct Encoded<T>(Form<T>);

enum Form<T> {
    Decoded(Value<T>),
    Stored(Arc<Source>, Range<usize>),
}

/// What decoding a stored value needs: the loaded state file, the engine's names, and the classes that admit it.
struct Source {
    file: Arc<rt::Bytes>,
    names: Arc<Names>,
    buffers: rt::Budget,
    graph: rt::Budget,
}

impl<T: Persist> Encoded<T> {
    /// The value, decoded on this thread when it is still an encoding.
    ///
    /// # Errors
    ///
    /// SR0013 when the graph class cannot admit the value. SR9001 when the encoding does not decode, which an intact
    /// state file of this build never causes.
    pub fn decode(&self) -> Result<Value<T>, Failure> {
        match &self.0 {
            Form::Decoded(value) => Ok(value.clone()),
            Form::Stored(source, range) => {
                let value = restore(
                    &source.file[range.clone()],
                    &source.buffers,
                    &source.graph,
                    &source.names,
                )
                .map_err(|error| {
                    error.map_or_else(|| internal("a stored value does not decode".to_owned()), resource)
                })?;
                Ok(value)
            }
        }
    }
}

impl<T> Clone for Encoded<T> {
    fn clone(&self) -> Self {
        Self(match &self.0 {
            Form::Decoded(value) => Form::Decoded(value.clone()),
            Form::Stored(source, range) => Form::Stored(Arc::clone(source), range.clone()),
        })
    }
}

impl<T: fmt::Debug> fmt::Debug for Encoded<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Form::Decoded(value) => value.fmt(f),
            Form::Stored(_, range) => write!(f, "Encoded({range:?})"),
        }
    }
}

/// The revisions in which a save keeps each record that a run verified.
pub const WINDOW: u32 = 256;

/// An erased query computation on the graph's thread.
type Execution<'e> = Pin<Box<dyn Future<Output = Result<(), Failure>> + 'e>>;

/// A query kind as the engine dispatches it.
#[derive(Clone, Copy)]
pub struct Kind {
    name: &'static str,
    execute: for<'e> fn(&'e mut Engine, &'e rt::Context, NodeId, Option<&'e dyn Any>) -> Execution<'e>,
    input: bool,
    verify_value: bool,
    kept: bool,
    watched: fn(&[u8]) -> Option<PathBuf>,
    describe: fn(&[u8]) -> String,
}

impl Kind {
    /// The kind of `Q`.
    #[must_use]
    pub const fn of<Q: Query>() -> Self {
        Self {
            name: Q::NAME,
            execute: execute::<Q>,
            input: Q::INPUT,
            verify_value: Q::INPUT && Q::VERIFY_VALUE,
            kept: Q::KEPT,
            watched: watched::<Q>,
            describe: describe::<Q>,
        }
    }
}

impl fmt::Debug for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

/// One fact.
#[derive(Debug)]
pub struct Node;

/// A node's index.
pub type NodeId = Id<Node>;

/// Where a node's value is.
enum Slot {
    /// Never computed.
    Empty,
    /// In the loaded state file, decoded on first use.
    Stored(Range<usize>),
    /// Encoded in a buffer of its own after a reader lowered it, decoded on next use.
    Lowered(rt::Bytes),
    /// In memory, with its encoding.
    Live(Arc<dyn Decoded>, Encoding),
    /// Its computation failed at `verified_at`. Beside the failure, the record as it held its last value.
    Failed(Value<Failure>, Option<Box<Record>>),
}

/// Where a value's encoding is.
enum Encoding {
    /// In the loaded state file.
    Stored(Range<usize>),
    /// Nowhere. A save encodes the value into this many bytes.
    Deferred(usize),
}

/// A value in its decoded form. Readers share it, and a save encodes it.
trait Decoded: Any + Send + Sync {
    /// Writes the state encoding of the value.
    fn encode(&self, e: &mut Writer<'_, rt::Buffer>);

    /// The fingerprint of the value: its state encoding, streamed into BLAKE3.
    fn fingerprint(&self, names: &Interner) -> B3;
}

impl<T: Persist + Send + Sync + 'static> Decoded for Held<T> {
    fn encode(&self, e: &mut Writer<'_, rt::Buffer>) {
        self.value.encode(e);
    }

    fn fingerprint(&self, names: &Interner) -> B3 {
        let mut e = Writer::into(Hashing::new(Domain::Fingerprint)).with_names(names);
        self.value.encode(&mut e);
        e.finish().finish()
    }
}

struct Record {
    /// The kind's name, then the key, in the state encoding. Its symbol in the
    /// key interner is the index of this record.
    key: Sym,
    kind: u16,
    changed_at: u32,
    verified_at: u32,
    /// How many values the engine had computed when it found this value, or found that its file was written
    /// ([`Moment`]). 0 for a value of the saved state.
    order: u32,
    /// Computed with the value when an earlier value needs the comparison.
    /// Otherwise hashed when first needed.
    fingerprint: Option<B3>,
    /// The row of an input's stamp in the stamps table.
    stamp: Option<Id<Stamp>>,
    deps: Deps,
    value: Slot,
    /// Being computed or verified: reaching it again is a cycle.
    busy: bool,
    /// Out of the next save, unless a kept record reads it ([`Engine::forget`]).
    forgotten: bool,
}

impl Record {
    const fn valued(&self) -> bool {
        matches!(self.value, Slot::Stored(_) | Slot::Lowered(_) | Slot::Live(..))
    }

    const fn stamped(&self) -> bool {
        self.stamp.is_some() && self.valued()
    }

    /// The record of the last value: this one, or the one beside a failure.
    fn last(&self) -> Option<&Self> {
        match &self.value {
            Slot::Empty => None,
            Slot::Failed(_, last) => last.as_deref(),
            Slot::Stored(_) | Slot::Lowered(_) | Slot::Live(..) => Some(self),
        }
    }

    /// Takes the failure of `revision`. The last value then holds until the revision before it.
    fn fail(&mut self, failure: Value<Failure>, revision: u32) {
        let last = match std::mem::replace(&mut self.value, Slot::Empty) {
            Slot::Empty | Slot::Failed(..) => None,
            value => Some(Box::new(Self {
                value,
                verified_at: self.verified_at.min(revision - 1),
                ..*self
            })),
        };
        self.value = Slot::Failed(failure, last);
    }

    /// Ends a failure: the record goes back to its last value, if any.
    fn recover(&mut self) {
        if let Slot::Failed(_, last) = &mut self.value
            && let Some(last) = last.take()
        {
            *self = Self {
                busy: self.busy,
                forgotten: self.forgotten,
                ..*last
            };
        }
    }
}

/// The dependencies of a record: a range of the dependency arena.
#[derive(Clone, Copy, Default)]
struct Deps {
    start: u32,
    len: u32,
}

impl Deps {
    fn range(self) -> Range<usize> {
        self.start as usize..self.start as usize + self.len as usize
    }
}

// Records are charged with their chunks, and keys with the allocations of their interner. Four slots per node cover
// table growth and load factors of the hash-table entries below. Traversal stacks mark nodes at insertion, so each holds
// at most one entry per node.
const NODE_BYTES: usize = 4
    * (size_of::<(Box<Path>, Arc<rt::Bytes>)>() + size_of::<Ahead>() + size_of::<Kind>() + 8 * size_of::<NodeId>() + 4);

/// Clears a node's in-progress mark when evaluation ends.
struct Evaluation<'e> {
    engine: &'e mut Engine,
    id: NodeId,
}

impl<'e> Evaluation<'e> {
    fn new(engine: &'e mut Engine, id: NodeId) -> Self {
        engine.records[id].busy = true;
        Self { engine, id }
    }
}

impl Drop for Evaluation<'_> {
    fn drop(&mut self) {
        self.engine.records[self.id].busy = false;
    }
}

/// An input that a value read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    /// The name of its query.
    pub query: &'static str,
    /// The path that it watches, if any.
    pub path: Option<PathBuf>,
    /// Whether it changed after the value was last verified.
    pub changed: bool,
}

/// What one run of the engine did, for `--explain`, progress, and measurement.
#[derive(Debug, Default)]
pub struct Work {
    /// Every node computed, in order: inputs that were read, and derived
    /// facts that were recomputed.
    pub computed: Vec<NodeId>,
    /// Whether a computation changed what the state keeps: a new node, a value, or a stamp.
    pub changed: bool,
    /// The running counts. A progress reader on another thread can share them.
    pub counts: Arc<Counts>,
}

impl Work {
    fn order(&self) -> u32 {
        u32::try_from(self.computed.len()).unwrap_or(u32::MAX)
    }
}

/// When a process of the run starts: the time by the clock that stamps a change of a file (ns since the Unix epoch),
/// and the number of values that the engine computed before it. The number orders two events in one tick of the clock.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Moment {
    pub(crate) time: i64,
    order: u32,
}

/// Counts of work so far. Readers want a recent value, not a synchronized one.
#[derive(Debug, Default)]
pub struct Counts {
    statted: AtomicU64,
    read: AtomicU64,
    parsed: AtomicU64,
    git: AtomicU64,
    /// Components this command started installing after it obtained their locks.
    pub(crate) installing: AtomicU64,
    /// Components this command verified and published.
    pub(crate) installed: AtomicU64,
}

impl Counts {
    /// Files and directories statted.
    #[must_use]
    pub fn statted(&self) -> u64 {
        self.statted.load(Ordering::Relaxed)
    }

    /// Files and directories read.
    #[must_use]
    pub fn read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    /// Bytes of manifests parsed.
    #[must_use]
    pub fn parsed(&self) -> u64 {
        self.parsed.load(Ordering::Relaxed)
    }

    /// Git processes that queries started.
    #[must_use]
    pub fn git(&self) -> u64 {
        self.git.load(Ordering::Relaxed)
    }

    fn add(counter: &AtomicU64, amount: u64) {
        counter.fetch_add(amount, Ordering::Relaxed);
    }
}

/// The engine: every node, and the revision being evaluated.
pub struct Engine {
    revision: u32,
    generation: u64,
    /// The boot of the host in which the loaded state file was saved, or empty.
    boot: String,
    /// When this revision started (ns since the Unix epoch), by the clock that stamps a change of a file. Every stamp
    /// taken in it records this time, which is never later than the stat. The revision captures the value that each
    /// input held at this time.
    started: i64,
    /// Each path that this run wrote itself (`true`), and the directory of each. A change of one is no change of
    /// another writer.
    written: FastMap<PathBuf, bool>,
    /// Each file that a process of this run linked ([`Engine::linked`]).
    linked: FastSet<PathBuf>,
    /// What each edit that this run published left at its path and at its directory, in each spelling of its root
    /// ([`Engine::published`]).
    left: FastMap<PathBuf, inputs::Left>,
    /// The computations of the run that the last check of its inputs found holding ([`Engine::drifted`]).
    held: usize,
    /// Each directory of outputs that a build names ([`Engine::outputs`]).
    outputs: Vec<PathBuf>,
    /// The root of each project that the run found, as the request names it ([`Engine::root`]).
    roots: Vec<PathBuf>,
    /// The path packages and the compilers of a build. `None` in a run with no build ([`Engine::sources`]).
    sources: Option<FastSet<PathBuf>>,
    records: Table<Node, Record>,
    /// The stamps of input records. Most records are not inputs.
    stamps: Table<Stamp, Stamp>,
    /// Each node key once.
    keys: Interner,
    /// The names that values hold as symbols.
    names: Arc<Names>,
    /// Each record's dependency list, one after another. A recomputed list moves to the end.
    deps: Vec<NodeId, rt::Charge>,
    kinds: Vec<Kind>,
    /// The loaded state file, which stored values point into.
    stored: Option<Arc<rt::Bytes>>,
    /// The buffer a key is encoded into to look it up.
    scratch: Vec<u8>,
    /// The environment `Env` inputs read.
    env: inputs::Variables,
    /// The native observations of unchanged inputs that an unsaved document must reproduce.
    pub(crate) candidate: Option<Arc<inputs::Candidate>>,
    /// File contents read this run, so a file is read once. Each key is the path that its read took.
    files: FastMap<Value<PathBuf>, inputs::FileBytes>,
    /// Private inputs of one import. Only a fresh, unsaved engine sees these files.
    proposed: Option<Box<FastMap<PathBuf, Arc<rt::Bytes>>>>,
    /// Files read ahead on worker threads, for `FileDigest` to take.
    ahead_files: FastMap<Value<PathBuf>, inputs::FileRead>,
    /// Directories listed ahead on worker threads, for `DirEntries` to take.
    ahead_dirs: FastMap<Value<PathBuf>, inputs::DirRead>,
    /// What stats taken ahead on worker threads found, for each stamp row of an input about to be verified.
    ahead: Vec<Ahead>,
    /// The stat of each path that this revision took ahead of its inputs, with the capacity that holds them. An input
    /// at a path that an earlier pass statted takes that stat, so a revision stats a path once ([`Engine::stat_ahead`]).
    /// A path that the run writes or links leaves it.
    taken: FastMap<PathBuf, io::Result<Metadata>>,
    /// The stats of the last pass, which enter `taken` when a later pass or a write of the run needs them.
    fresh: Vec<(PathBuf, io::Result<Metadata>)>,
    taken_capacity: Vec<rt::Reservation>,
    /// A node identifies the exact path bytes and call. `PathBuf` equality drops a trailing slash.
    native_same: model::BitSet<Node>,
    /// Only a reply that needs computation keeps its full value.
    natives: FastMap<NodeId, Option<B3>>,
    work: Work,
    /// What the operation of this run lends its computations: the report of a build. No value depends on it.
    lent: Vec<Box<dyn Any + Send>>,
    /// The share of the root thread that graph walks use before they yield.
    turn: Turn,
    // Drop graph storage before its metadata reservation.
    metadata: Option<rt::Reservation>,
    /// The store, whose notes each workspace shares.
    shared: Option<PathBuf>,
    /// What [`Engine::ownership`] found, until a root, the store, a directory of outputs, or the revision changes.
    owned: OnceCell<Ownership>,
    /// The inputs of the last check of [`Engine::moved`] that found no change, and those that it verified. Both hold
    /// for a check of the same kind, while the ownership of their revision holds and the run writes nothing.
    drift: Option<(bool, Vec<NodeId>, Vec<NodeId>)>,
}

type Ownership = (Vec<PathBuf>, Vec<(PathBuf, PathBuf)>, Option<Vec<PathBuf>>);

/// The complete input set for a check. File metadata is ready. No input record has changed yet.
#[must_use]
pub(crate) struct Recheck {
    before: (i64, Option<Ownership>),
    sources: bool,
    inputs: Vec<NodeId>,
    read: Vec<NodeId>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("revision", &self.revision)
            .field("nodes", &self.records.len())
            .finish_non_exhaustive()
    }
}

/// The reads of a computation that runs in a query or at the root of a run: each read joins the ledger of its engine.
/// So one computation, such as the lowering of an import, serves `sr import` and the query of a trial.
pub(crate) trait Reads {
    /// The value of the query `Q` for `key`.
    fn get<Q: Query>(&mut self, key: &Q::Key) -> impl Future<Output = Result<Value<Q::Value>, Failure>>;
    /// The contents of the file at `path`, or `None` when it is not a file.
    fn read(&mut self, path: &Path) -> impl Future<Output = Result<Option<Arc<rt::Bytes>>, Failure>>;
    /// The interner of the names of the engine.
    fn names(&self) -> &Arc<Names>;
    #[cfg(feature = "editor")]
    fn runtime(&self) -> &rt::Context;
}

impl Reads for Cx<'_> {
    async fn get<Q: Query>(&mut self, key: &Q::Key) -> Result<Value<Q::Value>, Failure> {
        Cx::get::<Q>(self, key).await
    }

    async fn read(&mut self, path: &Path) -> Result<Option<Arc<rt::Bytes>>, Failure> {
        Cx::read(self, path).await
    }

    fn names(&self) -> &Arc<Names> {
        Cx::names(self)
    }

    #[cfg(feature = "editor")]
    fn runtime(&self) -> &rt::Context {
        self.runtime
    }
}

/// The reads of a computation at the root of a run of `engine`.
pub(crate) struct At<'a> {
    pub(crate) runtime: &'a rt::Context,
    pub(crate) engine: &'a mut Engine,
}

impl Reads for At<'_> {
    async fn get<Q: Query>(&mut self, key: &Q::Key) -> Result<Value<Q::Value>, Failure> {
        self.engine.get::<Q>(self.runtime, key).await
    }

    async fn read(&mut self, path: &Path) -> Result<Option<Arc<rt::Bytes>>, Failure> {
        self.engine.read(self.runtime, path).await
    }

    fn names(&self) -> &Arc<Names> {
        &self.engine.names
    }

    #[cfg(feature = "editor")]
    fn runtime(&self) -> &rt::Context {
        self.runtime
    }
}

/// What a computing query reads through.
pub struct Cx<'e> {
    engine: &'e mut Engine,
    runtime: &'e rt::Context,
    /// Charged to the graph class through its allocator, so only growth touches the account.
    deps: Vec<NodeId, rt::Charge>,
    /// The dependencies that this computation lowers into its value.
    lowered: Vec<NodeId>,
    /// For an input, the stamp of what it read, taken before the read.
    stamp: Option<Stamp>,
    /// The node that this computation computes.
    node: NodeId,
}

/// The number of reads of a computation at one time ([`Cx::mark`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mark(usize);

impl<'e> Cx<'e> {
    /// The operation counters shared with the progress reader.
    pub(crate) fn counts(&self) -> &Counts {
        &self.engine.work.counts
    }

    pub(crate) const fn runtime(&self) -> &'e rt::Context {
        self.runtime
    }

    /// The moment for [`Cx::changed`] of a process that starts now.
    pub(crate) fn moment(&self) -> Moment {
        Moment {
            time: inputs::now(),
            order: self.engine.work.order(),
        }
    }

    /// An engine with no facts for a build of its own inside this computation, with the environment, the store, and the
    /// counts of this run. The computation takes each input of that build as a dependency.
    pub(crate) fn apart(&self) -> Engine {
        let mut engine = Engine::new(self.runtime, self.engine.env.clone());
        engine.shared.clone_from(&self.engine.shared);
        engine.count_into(Arc::clone(&self.engine.work.counts));
        engine
    }
}

impl fmt::Debug for Cx<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cx").field("deps", &self.deps).finish_non_exhaustive()
    }
}

impl Cx<'_> {
    fn dependency<Q: Query>(&mut self, key: &Q::Key) -> Result<NodeId, Failure> {
        let id = self.engine.node::<Q>(self.runtime, key)?;
        rt::Charge::grow(&mut self.deps, 1).map_err(resource)?;
        self.deps.push(id);
        Ok(id)
    }

    /// The value of `Q` at `key`, recorded as a dependency.
    ///
    /// # Errors
    ///
    /// The failure of that query.
    pub async fn get<Q: Query>(&mut self, key: &Q::Key) -> Result<Value<Q::Value>, Failure> {
        let id = self.dependency::<Q>(key)?;
        self.engine.fetch::<Q>(self.runtime, id, key).await
    }

    /// Prepares a value for possible readers. Each reader must record the answer it uses through [`Cx::get`].
    /// Keep a failed read as a dependency. Without the value, a reader can miss an answer.
    pub(crate) async fn prepare<Q: Query>(&mut self, key: &Q::Key) -> Result<Value<Q::Value>, Failure> {
        let value = self.get::<Q>(key).await?;
        self.deps.pop();
        Ok(value)
    }

    /// Gives the input `Q` at `key` each value that this computation read so far. A computation that fails saves no
    /// value of its own, so the state holds what it read through `Q`, until a later run reads `Q`.
    pub(crate) async fn leave<Q: Query<Value = ()>>(&mut self, key: &Q::Key) -> Result<(), Failure> {
        let id = self.engine.node::<Q>(self.runtime, key)?;
        let mut seen = model::BitSet::new(self.engine.records.len());
        let read: Vec<NodeId> = (self.deps.iter().copied())
            .filter(|&read| self.engine.records[read].valued() && seen.insert(read))
            .collect();
        publish(
            self.engine,
            self.runtime,
            id,
            Ok(()),
            (&read, Vec::new(), None),
            (false, None),
        )
        .await
    }

    /// The value of the input `Q` at `key`, read again now and recorded as a dependency: for an input that this
    /// computation changed. A value that this run read before the change is stale, and the next run must compare with
    /// the new one. The run wrote the path of the input itself, so a later change of it is no change of another writer.
    ///
    /// # Errors
    ///
    /// The failure of that query.
    pub async fn renew<Q: Query>(&mut self, key: &Q::Key) -> Result<Value<Q::Value>, Failure> {
        let id = self.dependency::<Q>(key)?;
        self.engine.renew_at::<Q>(self.runtime, id, key).await
    }

    /// The value of `Q` at `key`, recorded as a dependency, that this computation lowers into its own value.
    /// When this computation publishes, the value keeps only its encoding until a later reader decodes it.
    ///
    /// # Errors
    ///
    /// The failure of that query.
    pub async fn lower<Q: Query>(&mut self, key: &Q::Key) -> Result<Value<Q::Value>, Failure> {
        let id = self.dependency::<Q>(key)?;
        let value = self.engine.fetch::<Q>(self.runtime, id, key).await?;
        self.lowered.push(id);
        Ok(value)
    }

    /// Verifies `Q` at `key`, recorded as a dependency, without reading its
    /// value: for a fact whose success is all the reader needs.
    ///
    /// # Errors
    ///
    /// The failure of that query.
    pub async fn check<Q: Query>(&mut self, key: &Q::Key) -> Result<(), Failure> {
        let id = self.dependency::<Q>(key)?;
        self.engine.verify(self.runtime, id, Some(key)).await
    }

    /// The fingerprint of `Q` at `key`, recorded as a dependency: for a
    /// fact that identifies others without reading their values.
    ///
    /// # Errors
    ///
    /// The failure of that query.
    pub async fn fingerprint<Q: Query>(&mut self, key: &Q::Key) -> Result<B3, Failure> {
        let id = self.dependency::<Q>(key)?;
        self.engine.verify(self.runtime, id, Some(key)).await?;
        Ok(self.engine.fingerprint_of(self.runtime, id).await)
    }

    /// The place where the reads of a fact that this computation remembers start ([`Cx::remember`]).
    pub(crate) fn mark(&self) -> Mark {
        Mark(self.deps.len())
    }

    /// The value of `Q` at `key` that a computation remembered ([`Cx::remember`]), when none of its reads changed
    /// and `accept` takes it. The record then becomes a dependency of this computation. `None` records no dependency.
    /// `Q` computes no value: its `compute` reads nothing and fails with no diagnostic. So a record whose read changed
    /// gives no value until a computation remembers it again, and each reader of it is changed.
    ///
    /// # Errors
    ///
    /// SR0013 when the graph class cannot admit the dependency.
    pub(crate) async fn recall<Q: Query>(
        &mut self,
        key: &Q::Key,
        accept: impl FnOnce(&Q::Value) -> bool,
    ) -> Result<Option<Value<Q::Value>>, Failure> {
        let Some(id) = self.engine.find::<Q>(key) else {
            return Ok(None);
        };
        // A failure here is a record whose read changed.
        let Ok(value) = self.engine.fetch::<Q>(self.runtime, id, key).await else {
            return Ok(None);
        };
        if !accept(&value) {
            return Ok(None);
        }
        rt::Charge::grow(&mut self.deps, 1).map_err(resource)?;
        self.deps.push(id);
        Ok(Some(value))
    }

    /// Correct a fact that this revision already read. Only a correction invalidates earlier readers.
    /// Saving a result for another build context leaves the completed build valid.
    pub(crate) async fn replace<Q: Query>(
        &mut self,
        key: &Q::Key,
        value: Q::Value,
        since: Mark,
    ) -> Result<(), Failure> {
        self.remember::<Q>(key, value, since).await?;
        // `remember` replaces the reads at the mark with their single result.
        self.engine.unverify_readers(&[self.deps[since.0]]);
        Ok(())
    }

    /// Keeps `value` as the value of `Q` at `key`, which this computation computed from each read after `since`.
    /// Those reads become the dependencies of the record, and the record takes their place in the reads of this
    /// computation. A later computation recalls the value while none of those reads changes ([`Cx::recall`]). An equal
    /// value keeps the revision of its last change.
    ///
    /// # Errors
    ///
    /// SR0013 when the graph class cannot admit the record.
    pub(crate) async fn remember<Q: Query>(
        &mut self,
        key: &Q::Key,
        value: Q::Value,
        since: Mark,
    ) -> Result<(), Failure> {
        let id = self.engine.node::<Q>(self.runtime, key)?;
        let reads = self.deps.get(since.0..).unwrap_or_default();
        publish(
            self.engine,
            self.runtime,
            id,
            Ok(value),
            (reads, Vec::new(), None),
            (false, None),
        )
        .await?;
        self.deps.truncate(since.0);
        rt::Charge::grow(&mut self.deps, 1).map_err(resource)?;
        self.deps.push(id);
        Ok(())
    }

    /// Starts prefetching at most one batch of files and directories. Skips inputs with values. The jobs run while
    /// the caller computes, until [`Cx::finish_ahead`] keeps their results. Readers still record dependencies through
    /// [`Cx::get`].
    ///
    /// # Errors
    ///
    /// SR0013 when queued paths exceed graph capacity.
    pub async fn start_ahead(
        &mut self,
        files: impl Iterator<Item = PathBuf>,
        dirs: impl Iterator<Item = PathBuf>,
    ) -> Result<Prefetch, Failure> {
        let graph = self.runtime.graph().clone();
        let mut admitted = Ok(());
        let mut admit = |path: PathBuf| {
            let bytes = path.capacity();
            Value::new(path, &graph, bytes)
                .map_err(|error| admitted = Err(error))
                .ok()
        };
        let mut files = files
            .take(rt::INPUT_BATCH)
            .filter(|path| self.engine.unread::<inputs::FileDigest>(path))
            .map_while(&mut admit);
        let files = self.runtime.read_many(&mut files).await;
        let mut dirs = dirs
            .take(rt::INPUT_BATCH)
            .filter(|dir| self.engine.unread::<inputs::DirEntries>(dir))
            .map_while(&mut admit);
        let dirs = self.runtime.list_many(&mut dirs).await;
        admitted.map_err(resource)?;
        Ok(Prefetch { files, dirs })
    }

    /// The reply that a batch took ahead for the computing input, unless the run wrote its path since.
    pub(crate) fn native_ahead(&mut self) -> Option<Option<B3>> {
        let reply = self.engine.natives.remove(&self.node)?;
        (!self.engine.rewrote(self.node)).then_some(reply)
    }

    /// Keeps the results of `prefetch` for readers, and drops unconsumed results of earlier prefetches.
    ///
    /// # Errors
    ///
    /// SR0012 or SR0013 when hashing or sorting cannot admit its storage.
    pub async fn finish_ahead(&mut self, prefetch: Prefetch) -> Result<(), Failure> {
        self.engine.ahead_files.clear();
        self.engine.ahead_dirs.clear();
        for (path, read) in prefetch.files.finish().await {
            self.cooperate().await;
            let read = self.hashed(read).await;
            self.engine.ahead_files.insert(path, read);
        }
        for (path, listed) in prefetch.dirs.finish().await {
            self.cooperate().await;
            let listed = self.sorted(listed).await;
            self.engine.ahead_dirs.insert(path, listed);
        }
        Ok(())
    }

    /// Runs large owned work on the compute worker. Small work stays local.
    pub(crate) async fn compute<T: Send + 'static>(
        &self,
        bytes: usize,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        if bytes <= INLINE_STATE {
            work()
        } else {
            self.runtime.compute(work).await
        }
    }

    /// Shares the engine's turn with query-owned loops.
    #[inline]
    pub(crate) fn cooperate(&mut self) -> Cooperate {
        cooperate(&mut self.engine.turn)
    }

    /// The symbol of `name` in the engine's names.
    ///
    /// # Errors
    ///
    /// SR0013 when the names cannot take a new name.
    pub fn intern(&self, name: &str) -> Result<Sym, Failure> {
        self.engine.names.intern(name).map_err(resource)
    }

    /// The value that this computation gave in an earlier run, which the engine holds until the new one publishes. `Q`
    /// is the query of this computation. `None` for a first value, or when the earlier value does not decode.
    pub(crate) async fn previous<Q: Query>(&mut self) -> Option<Value<Q::Value>> {
        self.engine.held(self.runtime, self.node).await
    }

    /// A previous answer at another key, without verification. It can guide a lookup only.
    pub(crate) async fn saved<Q: Query>(&mut self, key: &Q::Key) -> Option<Value<Q::Value>> {
        self.engine.saved::<Q>(self.runtime, key).await
    }

    /// The report of type `T` that the operation lent.
    pub(crate) fn lent<T: 'static>(&mut self) -> Option<&mut T> {
        self.engine.lent_mut()
    }

    pub(crate) fn candidate(&self) -> Option<&Arc<inputs::Candidate>> {
        self.engine.candidate.as_ref()
    }

    /// The root of the store that the engine shares across workspaces, when one is configured.
    pub(crate) fn store(&self) -> Option<&Path> {
        self.engine.shared_store()
    }

    /// The engine's names, for work that interns or resolves many of them.
    pub fn names(&self) -> &Arc<Names> {
        &self.engine.names
    }

    /// Records that this run wrote `path` itself ([`Engine::wrote`]).
    ///
    /// # Errors
    ///
    /// SR0013 when the graph class cannot admit the path.
    pub(crate) fn wrote(&mut self, path: &Path) -> Result<(), Failure> {
        self.engine.wrote(path)
    }

    /// Each key at which the engine holds a value of `Q` ([`Engine::keys`]).
    pub(crate) fn keys<Q: Query>(&self) -> Vec<Q::Key> {
        self.engine.keys::<Q>()
    }

    /// Records that a process of this run linked the file `path` ([`Engine::linked`]).
    ///
    /// # Errors
    ///
    /// SR0013 when the graph class cannot admit the path.
    pub(crate) fn linked(&mut self, path: &Path) -> Result<(), Failure> {
        self.engine.linked(path)
    }

    /// Whether a change of `path` ends the command ([`Engine::foreign`]).
    pub(crate) fn foreign(&self, path: &Path) -> bool {
        self.engine.foreign(path)
    }

    /// Whether `path` is in the sources of the build ([`Engine::sources`]).
    pub(crate) fn sourced(&self, path: &Path) -> bool {
        self.engine.sourced(path)
    }

    /// Takes `dirs` as the path packages and the compilers of a build ([`Engine::sources`]).
    pub(crate) fn sources(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        self.engine.sources(dirs);
    }

    /// Takes each of `dirs` as a directory of outputs ([`Engine::outputs`]).
    pub(crate) fn outputs(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        self.engine.outputs(dirs);
    }

    /// Counts `bytes` of manifest text parsed.
    pub fn parsed(&mut self, bytes: usize) {
        Counts::add(&self.engine.work.counts.parsed, bytes as u64);
    }

    /// Counts `processes` git processes that this computation started.
    pub(crate) fn started_git(&mut self, processes: u32) {
        Counts::add(&self.engine.work.counts.git, processes.into());
    }
}

impl Engine {
    /// An engine with no facts, at revision 1. `env` is what `Env` inputs read.
    ///
    /// # Panics
    ///
    /// Never: an empty arena takes no capacity.
    #[must_use]
    pub fn new(runtime: &rt::Context, env: inputs::Variables) -> Self {
        Self {
            revision: 1,
            generation: 0,
            boot: String::new(),
            started: inputs::now(),
            written: FastMap::default(),
            linked: FastSet::default(),
            left: FastMap::default(),
            held: 0,
            outputs: Vec::new(),
            roots: Vec::new(),
            sources: None,
            records: Table::default(),
            stamps: Table::default(),
            keys: Interner::new(runtime.graph()),
            names: Arc::new(Names::new(runtime.graph())),
            deps: runtime.graph().empty(),
            kinds: Vec::new(),
            stored: None,
            scratch: Vec::new(),
            env,
            files: FastMap::default(),
            proposed: None,
            ahead_files: FastMap::default(),
            ahead_dirs: FastMap::default(),
            ahead: Vec::new(),
            taken: FastMap::default(),
            fresh: Vec::new(),
            taken_capacity: Vec::new(),
            native_same: model::BitSet::new(0),
            natives: FastMap::default(),
            work: Work::default(),
            lent: Vec::new(),
            turn: Turn::new(),
            metadata: None,
            shared: None,
            candidate: None,
            owned: OnceCell::new(),
            drift: None,
        }
    }

    /// The variables of this capture, also used when reading other workspace states during a store sweep.
    pub(crate) fn environment(&self) -> &inputs::Variables {
        &self.env
    }

    pub(crate) fn shared_store(&self) -> Option<&Path> {
        self.shared.as_deref()
    }

    /// Reads large-file digests and probe outputs from notes in `store`. Stores a note for each one it computes.
    pub fn share(&mut self, store: PathBuf) {
        self.shared = Some(store);
        self.owned.take();
    }

    /// Takes `dir` as the root of a project of this run, as the request names it. Windows keeps the spelling
    /// of a working directory, such as an 8.3 name or a junction. A path below the real path of `dir` names the same
    /// file, so a write of the run in one spelling is its own in each ([`Engine::own`]).
    pub(crate) fn root(&mut self, dir: &Path) {
        if !self.roots.iter().any(|root| root == dir) {
            self.roots.push(dir.to_path_buf());
            self.owned.take();
        }
    }

    /// The path of each input that a record of this state reads: the state roots each item of the store below one of
    /// them. An input that lost its reader roots nothing, such as the output of an earlier edit, which stays in the
    /// state for [`WINDOW`] revisions.
    pub fn watched(&self) -> Vec<PathBuf> {
        let mut read = model::BitSet::new(self.records.len());
        for record in self.records.iter().filter_map(Record::last) {
            for &input in &self.deps[record.deps.range()] {
                read.insert(input);
            }
        }
        (self.records.iter_enumerated())
            .filter(|&(id, _)| read.contains(id))
            .filter_map(|(_, record)| self.path_of(record))
            .collect()
    }

    /// Lends `report` to the computations of this run, until [`Engine::reclaim`], in place of a report of its type. A
    /// computation writes its effects there, which its value does not hold: what a build ran and what it printed.
    pub fn lend<T: Any + Send>(&mut self, report: T) {
        drop(self.reclaim::<T>());
        self.lent.push(Box::new(report));
    }

    /// The report of type `T` that [`Engine::lend`] lent.
    #[must_use]
    pub fn lent<T: Any>(&self) -> Option<&T> {
        self.lent.iter().find_map(|lent| lent.downcast_ref())
    }

    /// The report that records the effects of this operation.
    pub(crate) fn lent_mut<T: Any>(&mut self) -> Option<&mut T> {
        self.lent.iter_mut().find_map(|lent| lent.downcast_mut())
    }

    /// Takes back the report of type `T` that [`Engine::lend`] lent.
    pub fn reclaim<T: Any + Send>(&mut self) -> Option<T> {
        let at = self.lent.iter().position(|lent| lent.is::<T>())?;
        self.lent.swap_remove(at).downcast().ok().map(|report| *report)
    }

    /// Reads the state file from `source`, then advances to its next revision.
    /// `size` is a byte hint. Reads continue to EOF.
    /// `kinds` are the queries that may appear in it.
    ///
    /// # Errors
    ///
    /// Why the file cannot be used.
    pub async fn load(
        runtime: &rt::Context,
        source: impl std::io::Read + Send + 'static,
        size: u64,
        build: &str,
        kinds: &[Kind],
        env: inputs::Variables,
    ) -> Result<Self, Discard> {
        let bytes = runtime
            .read_state(source, size)
            .await
            .map_err(|error| Discard::Read(error.to_string()))?;
        Self::from_state(runtime, bytes, build, kinds, env).await
    }

    /// Check the admitted state and keep its buffer for deferred decoding.
    pub(crate) async fn from_state(
        runtime: &rt::Context,
        bytes: rt::Bytes,
        build: &str,
        kinds: &[Kind],
        env: inputs::Variables,
    ) -> Result<Self, Discard> {
        let size = bytes.len();
        let build = build.to_owned();
        let open = move || {
            let (header, body) = state::open(&bytes, &build)?;
            let start = bytes.len() - body.len();
            Ok::<_, Discard>((header, start, bytes))
        };
        let (header, start, bytes) = if size <= INLINE_STATE {
            open()
        } else {
            runtime.compute(open).await
        }?;
        let mut engine = Self::new(runtime, env);
        engine.revision = header.revision.checked_add(1).ok_or(Discard::Corrupt)?;
        engine.generation = header.generation;
        engine.boot = header.boot;
        engine.stored = Some(Arc::new(bytes));
        engine.read_body(runtime, start, kinds).await.ok_or(Discard::Corrupt)?;
        Ok(engine)
    }

    /// The names that the values of this engine hold as symbols.
    #[must_use]
    pub const fn names(&self) -> &Arc<Names> {
        &self.names
    }

    /// The generation of the state file this engine loaded, or 0.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The boot of the host in which the loaded state file was saved, or empty.
    #[must_use]
    pub fn boot(&self) -> &str {
        &self.boot
    }

    /// The value of `Q` at `key`, verified or computed at this revision.
    ///
    /// # Errors
    ///
    /// The failure of that query.
    pub async fn get<Q: Query>(&mut self, runtime: &rt::Context, key: &Q::Key) -> Result<Value<Q::Value>, Failure> {
        let id = self.reach::<Q>(runtime, key).await?;
        self.fetch::<Q>(runtime, id, key).await
    }

    /// Refresh an input that the command wrote after a query returned.
    pub(crate) async fn renew<Q: Query>(&mut self, runtime: &rt::Context, key: &Q::Key) -> Result<(), Failure> {
        let id = self.node::<Q>(runtime, key)?;
        self.renew_at::<Q>(runtime, id, key).await?;
        Ok(())
    }

    /// Refresh the input after a write. Any earlier reader must check its result again.
    async fn renew_at<Q: Query>(
        &mut self,
        runtime: &rt::Context,
        id: NodeId,
        key: &Q::Key,
    ) -> Result<Value<Q::Value>, Failure> {
        if let Some(path) = self.path_of(&self.records[id]) {
            self.wrote(&path)?;
        }
        if Q::INPUT && self.records[id].verified_at == self.revision {
            // A reply taken ahead of the change is stale.
            self.natives.remove(&id);
            // A first read defers its fingerprint. Compare it before a second writer renews the same output.
            let read = if self.records[id].valued() {
                Some(self.fingerprint_of(runtime, id).await)
            } else {
                None
            };
            execute::<Q>(self, runtime, id, Some(key)).await?;
            if read.is_none() || self.records[id].fingerprint != read {
                self.unverify_readers(&[id]);
            }
        }
        self.fetch::<Q>(runtime, id, key).await
    }

    /// Computes the query in this request. Its dependencies still use their usual validation.
    pub(crate) async fn recompute<Q: Query>(
        &mut self,
        runtime: &rt::Context,
        key: &Q::Key,
    ) -> Result<Value<Q::Value>, Failure> {
        let id = self.reach::<Q>(runtime, key).await?;
        execute::<Q>(self, runtime, id, Some(key)).await?;
        self.fetch::<Q>(runtime, id, key).await
    }

    /// The value of `Q` at `key`, as [`Engine::get`] gives it. A value that is still in the loaded state file stays
    /// there: its reader decodes it, and the engine keeps no decoded form.
    ///
    /// # Errors
    ///
    /// The failure of that query.
    pub async fn encoded<Q: Query>(
        &mut self,
        runtime: &rt::Context,
        key: &Q::Key,
    ) -> Result<Encoded<Q::Value>, Failure> {
        let id = self.reach::<Q>(runtime, key).await?;
        self.verify(runtime, id, Some(key)).await?;
        if let (Slot::Stored(range), Some(file)) = (&self.records[id].value, &self.stored) {
            let source = Source {
                file: Arc::clone(file),
                names: Arc::clone(&self.names),
                buffers: runtime.buffers().clone(),
                graph: runtime.graph().clone(),
            };
            return Ok(Encoded(Form::Stored(Arc::new(source), range.clone())));
        }
        self.fetch::<Q>(runtime, id, key)
            .await
            .map(|value| Encoded(Form::Decoded(value)))
    }

    /// The first input read in this run that changes afterward.
    /// A publication of results from those inputs uses this check first.
    /// The engine verifies each stamped input and each input that requires value verification in a new revision.
    /// A matching non-racy stamp or an equal value means no change. An absent file that appears changes its value.
    /// When nothing changed, the engine goes back to the revision of the reads, so later queries keep their values.
    /// A path that the run wrote itself, its directory, and a path in the store or in `target/` are not checked.
    ///
    /// # Errors
    ///
    /// The failure of an input that does not read now.
    pub async fn drifted(&mut self, runtime: &rt::Context) -> Result<Option<PathBuf>, Failure> {
        let check = self.recheck(runtime, false).await;
        self.moved(runtime, check).await
    }

    /// The first input of [`Engine::drifted`] whose change ends the command ([`Engine::foreign`]).
    ///
    /// # Errors
    ///
    /// The failure of an input that does not read now.
    pub(crate) async fn torn(&mut self, runtime: &rt::Context) -> Result<Option<PathBuf>, Failure> {
        let check = self.recheck(runtime, true).await;
        self.moved(runtime, check).await
    }

    /// Each input that this revision read and that a change of the host can move.
    fn inputs_read(&self) -> Vec<NodeId> {
        (self.records.iter_enumerated())
            .filter(|(_, record)| {
                record.verified_at == self.revision
                    && (record.stamped() || (self.kinds[usize::from(record.kind)].verify_value && record.valued()))
            })
            .map(|(id, _)| id)
            .collect()
    }

    /// Gather file metadata before verification. Cancellation here leaves the previous revision intact.
    /// Pass the result directly to [`Self::moved`] on this engine.
    pub(crate) async fn recheck(&mut self, runtime: &rt::Context, sources: bool) -> Recheck {
        let inputs = self.inputs_read();
        // Each path needs its ownership once. A repeated check of the same inputs takes the last answer.
        let read: Vec<NodeId> = match self.drift.take() {
            Some((kind, last, read)) if kind == sources && last == inputs && self.owned.get().is_some() => read,
            _ => (inputs.iter().copied())
                .filter(|&id| {
                    (self.path_of(&self.records[id])).is_none_or(|path| match sources {
                        true => self.foreign(&path),
                        false => !self.own(&path),
                    })
                })
                .collect(),
        };
        let before = self.look_again(runtime, &read).await;
        Recheck {
            before,
            sources,
            inputs,
            read,
        }
    }

    /// Verify the prepared inputs. A cancelled verification can leave partially updated records.
    pub(crate) async fn moved(&mut self, runtime: &rt::Context, check: Recheck) -> Result<Option<PathBuf>, Failure> {
        let Recheck {
            before,
            sources,
            inputs,
            read,
        } = check;
        for &id in &read {
            self.verify(runtime, id, None).await?;
            let record = &self.records[id];
            if record.changed_at == self.revision {
                return Ok(self.path_of(record));
            }
        }
        // Each input holds its value, so the reads keep their revision, and no later query of the run verifies again.
        self.go_back(before, &read);
        self.drift = Some((sources, inputs, read));
        self.held = self.work.computed.len();
        Ok(None)
    }

    /// Takes the next revision. Each query then verifies its inputs again, and an input with no stamp, such as
    /// [`inputs::Drift`], computes again. The revision captures its inputs from now. A command that changed
    /// inputs that it read itself takes it before it reads them again, as `sr fmt` does after its rewrite.
    pub fn next_revision(&mut self) {
        self.revision += 1;
        self.started = inputs::now();
        self.owned.take();
        self.drop_ahead();
    }

    /// Drops each reply that a pass took ahead, and each stat that it kept for a later pass.
    fn drop_ahead(&mut self) {
        self.ahead.clear();
        self.taken.clear();
        self.fresh.clear();
        self.taken_capacity.clear();
        self.native_same.clear();
        self.natives.clear();
    }

    /// Takes a revision of its own, in which the caller verifies each of `inputs`, which this revision read, against the
    /// host as it is now. Gives what [`Engine::go_back`] restores.
    async fn look_again(&mut self, runtime: &rt::Context, inputs: &[NodeId]) -> (i64, Option<Ownership>) {
        struct Looking<'a> {
            engine: &'a mut Engine,
            before: Option<(i64, Option<Ownership>)>,
        }

        impl Drop for Looking<'_> {
            fn drop(&mut self) {
                if let Some(before) = self.before.take() {
                    // Metadata reads only fill scratch space. The next request must repeat all of them.
                    self.engine.drop_ahead();
                    self.engine.go_back(before, &[]);
                }
            }
        }

        let before = (self.started, self.owned.take());
        self.next_revision();
        let mut looking = Looking {
            engine: self,
            before: Some(before),
        };
        looking.engine.stat_ahead(runtime, inputs).await;
        looking
            .before
            .take()
            .expect("only cancellation restores the previous revision")
    }

    /// Goes back to the revision before [`Engine::look_again`], which then holds the value of now of each of `inputs`.
    fn go_back(&mut self, (started, owned): (i64, Option<Ownership>), inputs: &[NodeId]) {
        self.revision -= 1;
        self.started = started;
        self.owned = owned.map_or_else(OnceCell::new, OnceCell::from);
        for &id in inputs {
            let record = &mut self.records[id];
            record.verified_at = self.revision;
            record.changed_at = record.changed_at.min(self.revision);
        }
    }

    /// Compares each of `inputs`, which this revision read, with the host again. A changed one takes its value of now, and
    /// each reader of it counts as verified one revision earlier, so its next read sees the change.
    async fn compare(
        &mut self,
        runtime: &rt::Context,
        inputs: &[NodeId],
        renew: &[(NodeId, PathBuf)],
    ) -> Result<(), Failure> {
        let current = self.revision;
        let before = self.look_again(runtime, inputs).await;
        // A written digest in this revision is one of the inputs below. Read it even if its stamp matches.
        // Verification takes that result and includes each affected reader in the same walk.
        let mut result = Ok(());
        for (id, path) in renew {
            if self.records[*id].verified_at == current {
                result = result.and(execute::<inputs::Digest>(self, runtime, *id, Some(path)).await);
            }
        }
        let mut changed = Vec::new();
        for &id in inputs {
            // The next reader of an input that does not read now gets its failure.
            let read = self.verify(runtime, id, None).await;
            if read.is_err() || self.records[id].changed_at == self.revision {
                changed.push(id);
            }
        }
        self.go_back(before, inputs);
        self.unverify_readers(&changed);
        result
    }

    /// Compares each input that a process of this run can have changed after its read ([`Engine::compare`]). The process
    /// can have changed each input at a path that it wrote, or beside one. With a `hidden` write, which no record names,
    /// it can have changed each input. A listing at or below a directory of `declared` stays as the process found it.
    async fn compare_written(
        &mut self,
        runtime: &rt::Context,
        hidden: bool,
        declared: &[PathBuf],
        renew: &[(NodeId, PathBuf)],
    ) -> Result<(), Failure> {
        let mut inputs = self.inputs_read();
        inputs.retain(|&id| {
            let record = &self.records[id];
            let listing = self.kinds[usize::from(record.kind)].name == inputs::DirEntries::NAME;
            let kept = |path: PathBuf| declared.iter().any(|dir| path.starts_with(dir));
            (hidden || self.rewrote(id)) && !(listing && self.path_of(record).is_some_and(kept))
        });
        self.compare(runtime, &inputs, renew).await
    }

    /// Compares each input in the store ([`Engine::compare`]), which a sweep can have removed after its read.
    pub(crate) async fn compare_stored(&mut self, runtime: &rt::Context) -> Result<(), Failure> {
        let mut inputs = self.inputs_read();
        let stored = |path: PathBuf| self.ownership().0.iter().any(|dir| path.starts_with(dir));
        inputs.retain(|&id| self.path_of(&self.records[id]).is_some_and(stored));
        self.compare(runtime, &inputs, &[]).await
    }

    /// When this revision started, for another process of the command that goes on with it ([`Engine::resume`]). `None`
    /// for a run that wrote an input itself, such as a lock: the other process would take that write for a change of
    /// another writer.
    pub(crate) fn started(&self) -> Option<i64> {
        self.written.is_empty().then_some(self.started)
    }

    /// Goes on from the loaded state of another process of this command. No file holds that state, so a save is due.
    /// With `started`, the start of its revision, this run goes on with that revision in place of the next one. A record
    /// that the other process verified in it holds, so this run reads no such input again. The state names its own boot
    /// also for an older record that it did not verify, so that boot vouches for none.
    pub(crate) fn resume(&mut self, started: Option<i64>) {
        self.work.changed = true;
        if let Some(started) = started {
            self.revision -= 1;
            self.started = started;
            self.boot.clear();
        }
    }

    /// Drops the stats that this revision took of `path` and of its directory, in each spelling of its root. So a later
    /// pass of the revision stats them again ([`Engine::taken`]).
    fn untake(&mut self, path: &Path) {
        self.taken.extend(self.fresh.drain(..));
        if self.taken.is_empty() {
            return;
        }
        let (normal, other) = spellings(path, &self.ownership().1);
        for at in [Some(path), Some(normal.as_path()), other.as_deref()]
            .into_iter()
            .flatten()
        {
            self.taken.remove(at);
            if let Some(dir) = at.parent() {
                self.taken.remove(dir);
            }
        }
    }

    /// Records that this run wrote `path` itself: an input that it reads again ([`Cx::renew`]). A later change of the
    /// file, or of the listing of its directory, is then no change of another writer.
    /// A later reader of the run reads the file again: the bytes that the run kept from a read before the write go,
    /// at `path` and in the other spelling of its root ([`spellings`]). A process names its write at the real path,
    /// and a reader at the spelling of the request, such as a short name of Windows (`ADMINI~1`).
    ///
    /// # Errors
    ///
    /// SR0013 when the graph class cannot admit the path.
    pub(crate) fn wrote(&mut self, path: &Path) -> Result<(), Failure> {
        self.untake(path);
        self.drift = None;
        if !self.files.is_empty() {
            let (normal, other) = spellings(path, &self.ownership().1);
            for at in [Some(normal), other].into_iter().flatten() {
                self.files.remove(at.as_path());
            }
            self.files.remove(path);
        }
        // Charge each name once. A directory can become a direct write after a child named it.
        let mut mark = |name: &Path, direct| -> Result<(), Failure> {
            if let Some(written) = self.written.get_mut(name) {
                *written |= direct;
            } else {
                if let Some(metadata) = &mut self.metadata {
                    metadata
                        .grow(name.as_os_str().len() + 2 * size_of::<PathBuf>())
                        .map_err(resource)?;
                }
                self.written.insert(name.to_path_buf(), direct);
            }
            Ok(())
        };
        if let Some(dir) = path.parent() {
            mark(dir, false)?;
        }
        mark(path, true)
    }

    /// Takes each of `dirs` as a directory of outputs, as the store is: no path below one is a source. Another build of
    /// the project can make such a directory at any time, with the directories above it. So a change of one above it, in
    /// the root, is no change of another writer ([`Engine::own`]). It is no write of the run, because each written path
    /// adds a search to the check of each input ([`Engine::rewrote`]).
    pub(crate) fn outputs(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        for dir in dirs {
            if !self.outputs.contains(&dir) {
                self.outputs.push(dir);
                self.owned.take();
            }
        }
    }

    /// Takes `dirs` as the path packages and the compilers of a build. With the root of each project and its checkout,
    /// they hold the sources of the build. A process of the build can look at each other path of the host too, as a
    /// search for a tool lists each directory above the project. Any program can change such a path at any time. The
    /// action that saw the change keeps no result, and the build goes on ([`Engine::foreign`]).
    pub(crate) fn sources(&mut self, dirs: impl IntoIterator<Item = PathBuf>) {
        self.sources.get_or_insert_default().extend(dirs);
        self.owned.take();
    }

    /// Records that a process of this run linked the file `path`, the input of the name that its trace gives.
    /// The link moved the change time of the file, so the late-read check takes its modification time in place of
    /// its change time (`inputs::unlinked`). A change of its identity, its size, or its modification time is still a
    /// change of another writer. The file stays an input, and the link writes no entry of its directory.
    ///
    /// # Errors
    ///
    /// SR0013 when the graph class cannot admit the path.
    pub(crate) fn linked(&mut self, path: &Path) -> Result<(), Failure> {
        self.untake(path);
        if self.linked.contains(path) {
            return Ok(());
        }
        let bytes = path.as_os_str().len() + size_of::<PathBuf>();
        (self.metadata.as_mut())
            .map_or(Ok(()), |metadata| metadata.grow(bytes))
            .map_err(resource)?;
        self.linked.insert(path.to_path_buf());
        Ok(())
    }

    /// Takes the revision after this run published `edits` itself, as [`Engine::drifted`]
    /// does, and keeps what each edit left: the stat of its file and the digest of its bytes, `None` for no file, and
    /// the stat and the entries of its directory. Then the time of such a file or directory at or after the start of a
    /// run shows no move while the entry holds what the edit left. So a run that starts in the
    /// tick of the edit takes the edit as a change from before its start, and a later write of another writer shows.
    ///
    /// # Errors
    ///
    /// The failure of an input that does not read now. SR0013 when the graph class cannot admit the paths.
    pub async fn published(
        &mut self,
        runtime: &rt::Context,
        edits: impl IntoIterator<Item = (PathBuf, Option<B3>)>,
    ) -> Result<Option<PathBuf>, Failure> {
        let drifted = self.drifted(runtime).await?;
        for (path, digest) in edits {
            let Some(dir) = path.parent().map(Path::to_path_buf) else {
                continue;
            };
            let stat = async |path: &Path| runtime.metadata(path.to_path_buf()).await.1.ok().map(|stat| stat.tuple);
            let file = inputs::Left::File(stat(&path).await, digest);
            // A change of the directory between its stat and its listing shows as a stat that differs.
            let held = stat(&dir).await;
            let entries = self.get::<inputs::DirEntries>(runtime, &dir).await?;
            // The file and its directory, each in two spellings.
            let bytes = 4 * (path.as_os_str().len() + size_of::<(PathBuf, inputs::Left)>());
            (self.metadata.as_mut())
                .map_or(Ok(()), |metadata| metadata.grow(bytes))
                .map_err(resource)?;
            for (at, left) in [(path, file), (dir, inputs::Left::Dir(held, entries))] {
                let (normal, other) = spellings(&at, &self.ownership().1);
                self.left.extend(other.map(|other| (other, left.clone())));
                self.left.insert(normal, left);
            }
        }
        Ok(drifted)
    }

    /// Each input that this revision read after a change at or after the start of the revision, from another writer
    /// than this run, in the order of the reads. A build gives only its sources. Another input can then hold a value from
    /// before that change, so the inputs of the revision can mix two states. [`Engine::drifted`] then shows whether each
    /// one still holds, and a read before a check that found each one holding counts no more. It gives no path when each
    /// other stamp of the revision shows a change before its start. It takes no stat.
    pub fn late(&self) -> impl Iterator<Item = PathBuf> {
        (self.work.computed[self.held..].iter()).filter_map(move |&id| {
            let record = &self.records[id];
            let stamp = self.stamps[record.stamp?];
            if !stamp.late(self.started) {
                return None;
            }
            let path = self.path_of(record)?;
            if self.linked.contains(&path) && !stamp.unlinked().late(self.started) {
                return None;
            }
            self.foreign(&path).then_some(path)
        })
    }

    fn path_of(&self, record: &Record) -> Option<PathBuf> {
        (self.kinds[usize::from(record.kind)].watched)(self.keys.resolve(record.key))
    }

    /// Each directory that holds no source, and the root of each project of the run with its real path
    /// ([`Engine::root`]). The root of the store, its real path, and each directory of outputs that a build names
    /// ([`Engine::outputs`]) hold no source. The store seals each output and source, and an output of a run is its own.
    /// The third value is each directory that holds sources of a build ([`Engine::sources`]), in both spellings.
    /// Each real path takes a call to the host, so the first use in a revision finds them, and later uses keep them.
    fn ownership(&self) -> &Ownership {
        self.owned.get_or_init(|| {
            let real = |dir: &PathBuf| crate::sys::fs::real(dir).ok();
            let stores = (self.shared.iter()).flat_map(|store| [Some(store.clone()), real(store)]);
            let roots: Vec<_> = (self.roots.iter())
                .filter_map(|root| Some((root.clone(), real(root)?)))
                .collect();
            let sources = self.sources.as_ref().map(|dirs| {
                let tops = (roots.iter()).filter_map(|(_, root)| crate::sys::fs::checkout(root).map(Path::to_path_buf));
                let dirs = (dirs.iter().chain(&self.roots)).flat_map(|dir| [Some(dir.clone()), real(dir)]);
                tops.chain(dirs.flatten()).collect()
            });
            let unsourced = stores.flatten().chain(self.outputs.iter().cloned()).collect();
            (unsourced, roots, sources)
        })
    }

    /// Whether a change of `path` ends the command: another writer than this run made it, and `path` is in the sources of
    /// the build.
    fn foreign(&self, path: &Path) -> bool {
        self.sourced(path) && !self.own(path)
    }

    /// Whether `path` is in the sources of the build ([`Engine::sources`]). A command with no build takes each path.
    fn sourced(&self, path: &Path) -> bool {
        self.ownership().2.as_ref().is_none_or(|sources| {
            let holds = |path: &Path| sources.iter().any(|dir| path.starts_with(dir));
            let plain = !path.components().any(|part| part == Component::ParentDir);
            plain && holds(path)
                || holds(&crate::sys::fs::real_name(path).unwrap_or_else(|| crate::sys::fs::normal(path)))
        })
    }

    /// Whether the run wrote `path` itself, or an entry of the directory `path` ([`Cx::wrote`]), or `path` is below a
    /// directory that holds no source ([`Engine::ownership`]), or in a root and above a directory of outputs
    /// ([`Engine::outputs`]). A change of such a path is no change of another writer.
    /// A path below a root counts in lexical normal form, in either spelling of the root. Each other path,
    /// such as `../.git` above the root, counts at its real path, as a traced write does.
    /// On Unix, `..` after a link names the parent of the target of the link, so the lexical form can name
    /// another file. A path with no real path, also through its directory, is no write of the run.
    fn own(&self, path: &Path) -> bool {
        let (unsourced, roots, _) = self.ownership();
        let (normal, other) = spellings(path, roots);
        if let Some(other) = other {
            return unsourced.iter().any(|dir| normal.starts_with(dir))
                || self.outputs.iter().any(|dir| dir.starts_with(&normal))
                || self.rewritten(&normal)
                || self.rewritten(&other);
        }
        // With no `..`, the text of a path below such a directory names a file there, with no call to the host.
        let parent = path.components().any(|part| part == Component::ParentDir);
        if !parent && unsourced.iter().any(|dir| path.starts_with(dir)) {
            return true;
        }
        crate::sys::fs::real_name(path)
            .is_some_and(|real| unsourced.iter().any(|dir| real.starts_with(dir)) || self.rewritten(&real))
    }

    /// Whether the run wrote `path` itself, or an entry of the directory `path`, or a directory that held `path`, which
    /// is gone. A run can move a directory into the place of another one, and no event names what the old one held.
    fn rewritten(&self, path: &Path) -> bool {
        self.written.contains_key(path)
            || path.ancestors().skip(1).any(|dir| self.written.get(dir) == Some(&true)) && !path.exists()
    }

    /// The value that the state holds for `Q` at `key`, with no verification. `None` when it holds none.
    pub async fn saved<Q: Query>(&mut self, runtime: &rt::Context, key: &Q::Key) -> Option<Value<Q::Value>> {
        let id = self.find::<Q>(key)?;
        self.held(runtime, id).await
    }

    /// The saved input of a query, if the query read it and the input has not changed in the state since that read.
    /// This starts no verification of either value.
    #[cfg(feature = "toolchain")]
    pub(crate) async fn saved_input<Q: Query, I: Query>(
        &mut self,
        runtime: &rt::Context,
        key: &Q::Key,
        input: &I::Key,
    ) -> Option<Value<I::Value>> {
        let reader = self.find::<Q>(key)?;
        let id = self.find::<I>(input)?;
        let record = &self.records[reader];
        if !record.valued()
            || self.records[id].changed_at > record.verified_at
            || !self.deps[record.deps.range()].contains(&id)
        {
            return None;
        }
        self.held(runtime, id).await
    }

    /// Each key at which the state holds a value of `Q`, the last verified first, with no verification. A
    /// plan of `sr ci` finds through them each build of a request with a selection, as a shard keys it.
    pub fn keys<Q: Query>(&self) -> Vec<Q::Key> {
        let Some(kind) = self.kinds.iter().position(|kind| kind.name == Q::NAME) else {
            return Vec::new();
        };
        let mut held: Vec<&Record> = (self.records.iter())
            .filter(|record| usize::from(record.kind) == kind && record.valued())
            .collect();
        held.sort_by_key(|record| std::cmp::Reverse(record.verified_at));
        (held.into_iter())
            .filter_map(|record| decode_key::<Q>(self.keys.resolve(record.key)))
            .collect()
    }

    /// Each input that the value of `Q` at `key` read, also through other records, verified now. Each
    /// one gives the name of its query, its watched path, and whether it changed after the value was last verified. An
    /// input that fails to read counts as changed. `None` when the state holds no value of `Q` at `key`.
    pub async fn inputs<Q: Query>(&mut self, runtime: &rt::Context, key: &Q::Key) -> Option<Vec<Read>> {
        let id = self.find::<Q>(key).filter(|&id| self.records[id].valued())?;
        let verified = self.records[id].verified_at;
        let reached = self.reached(id, false).await;
        let stamped: Vec<NodeId> = (reached.iter().copied())
            .filter(|&node| self.records[node].stamped())
            .collect();
        self.stat_ahead(runtime, &stamped).await;
        let mut inputs = Vec::with_capacity(reached.len());
        for node in reached {
            let failed = self.verify(runtime, node, None).await.is_err();
            let record = &self.records[node];
            let kind = &self.kinds[usize::from(record.kind)];
            inputs.push(Read {
                query: kind.name,
                path: (kind.watched)(self.keys.resolve(record.key)),
                changed: failed || record.changed_at > verified,
            });
        }
        Some(inputs)
    }

    /// The node for `Q` at `key`, when the engine has one.
    fn find<Q: Query>(&mut self, key: &Q::Key) -> Option<NodeId> {
        let bytes = key_bytes::<Q>(std::mem::take(&mut self.scratch), key).ok()?;
        let id = self.keys.get(&bytes).map(|key| NodeId::from_raw(key.raw()));
        self.scratch = bytes;
        id
    }

    /// The node for `Q` at `key`, with the stamps of its stored inputs taken ahead.
    async fn reach<Q: Query>(&mut self, runtime: &rt::Context, key: &Q::Key) -> Result<NodeId, Failure> {
        if self.metadata.is_none() {
            Self::admit_nodes(&mut self.metadata, &self.env, runtime, 0).map_err(resource)?;
        }
        let id = self.node::<Q>(runtime, key)?;
        self.stamp_ahead(runtime, id).await;
        Ok(id)
    }

    /// Takes the stamps of the stored inputs that `id` reads and that this
    /// revision has not verified, on worker threads. Then verification does not
    /// stat one file at a time.
    async fn stamp_ahead(&mut self, runtime: &rt::Context, id: NodeId) {
        if self.records[id].verified_at == self.revision {
            return;
        }
        let mut jobs = self.reached(id, true).await;
        jobs.retain(|&node| {
            let record = &self.records[node];
            record.stamped() || (self.kinds[usize::from(record.kind)].verify_value && record.valued())
        });
        self.stat_ahead(runtime, &jobs).await;
    }

    /// Each input that `id` reads, also through other records, once. With `unverified`, the walk stops at each record
    /// that this revision verified.
    async fn reached(&mut self, id: NodeId, unverified: bool) -> Vec<NodeId> {
        let mut seen = model::BitSet::new(self.records.len());
        let mut stack = vec![id];
        seen.insert(id);
        let mut inputs = Vec::new();
        while let Some(node) = stack.pop() {
            cooperate(&mut self.turn).await;
            let record = &self.records[node];
            if unverified && record.verified_at == self.revision {
                continue;
            }
            let kind = &self.kinds[usize::from(record.kind)];
            if !kind.input {
                for &dep in &self.deps[record.deps.range()] {
                    if seen.insert(dep) {
                        stack.push(dep);
                    }
                }
            } else {
                inputs.push(node);
            }
        }
        inputs
    }

    /// Takes the stamps of the stamped inputs `jobs` on worker threads, for their next verification. Inputs of more
    /// than one kind can watch one path, as the digest of a crate root for its plan and for its compile. One stat of a
    /// revision serves each of them ([`Engine::taken`]).
    async fn stat_ahead(&mut self, runtime: &rt::Context, jobs: &[NodeId]) {
        self.ahead.clear();
        self.natives.clear();
        self.native_same.clear();
        self.stat_inputs(runtime, jobs).await;
    }

    /// Prepare the requested inputs. Each node occurs once. The native lookups start first, so the root prepares the
    /// stats while the workers make them.
    async fn stat_inputs(&mut self, runtime: &rt::Context, jobs: &[NodeId]) {
        let (mut natives, mut stamped) = (Vec::new(), Vec::new());
        let mut path_bytes = 0_usize;
        for &node in jobs {
            let record = &self.records[node];
            let kind = &self.kinds[usize::from(record.kind)];
            if !kind.verify_value {
                path_bytes = path_bytes.saturating_add(self.keys.resolve(record.key).len());
                stamped.push(node);
            } else if kind.name == inputs::NativeMetadata::NAME {
                natives.push(node);
            }
        }
        if stamped.is_empty() && natives.is_empty() {
            return;
        }
        // A path moves from the index to a worker and back. Its encoded key bounds the allocation.
        // Two native batches can overlap. Each key buffer pays for its own bytes until the last worker drops it.
        let stats = stamped.len().min(rt::STAT_INPUT_BATCH);
        let native = natives.len().min(2 * rt::STAT_INPUT_BATCH);
        let Ok(_space) = runtime.graph().reserve(
            size_of_val(jobs)
                + stamped.len() * size_of::<Watch>()
                + stats * 3 * size_of::<(Watch, io::Result<Metadata>)>()
                + self.records.len().div_ceil(64) * size_of::<u64>()
                + natives.len() * 4 * size_of::<(NodeId, Option<B3>)>()
                + native * 3 * size_of::<(NodeId, Range<usize>, Option<Option<B3>>)>(),
        ) else {
            return;
        };
        let mut lookups = self.start_natives(runtime, &natives).await;
        let Some(mut paths_space) = runtime.graph().reserve(path_bytes).ok().filter(|_| !stamped.is_empty()) else {
            return self.take_natives(lookups).await;
        };
        self.ahead.resize(self.stamps.len(), Ahead::Unknown);
        self.taken.extend(self.fresh.drain(..));
        // Each stamp row occurs once. Link rows that watch the same path in the space for their pending replies.
        let mut paths = FastMap::default();
        let mut retained = 0_usize;
        for node in stamped {
            let record = &self.records[node];
            let watched = self.kinds[usize::from(record.kind)].watched;
            let (Some(path), Some(row)) = (watched(self.keys.resolve(record.key)), record.stamp) else {
                continue;
            };
            let bytes = path.capacity() + size_of::<(PathBuf, io::Result<Metadata>)>();
            if let Some(metadata) = self.taken.get(&path) {
                self.ahead[row.index()] = Ahead::of(self.stamps[row], metadata, self.started);
            } else if let Some(previous) = paths.insert(path, row) {
                self.ahead[row.index()] = Ahead::Next(previous);
            } else {
                retained = retained.saturating_add(bytes);
            }
        }
        // Keep only distinct paths and their replies. A failed growth still covers the paths until the jobs finish.
        let kept = retained != 0 && paths_space.resize(retained).is_ok();
        if kept {
            self.taken_capacity.push(paths_space);
        }
        let mut requests = paths.into_iter().map(|(path, row)| Watch { row, path });
        loop {
            let stats = runtime.start_lookups("stat", &mut requests, |watch| {
                let metadata = crate::sys::fs::metadata(&watch.path);
                (watch, metadata)
            });
            let stats = stats.await;
            self.take_natives(std::mem::take(&mut lookups)).await;
            let stats = stats.finish().await;
            if stats.is_empty() {
                return;
            }
            Counts::add(&self.work.counts.statted, stats.len() as u64);
            for (watch, metadata) in stats {
                let mut row = watch.row;
                loop {
                    let reply = Ahead::of(self.stamps[row], &metadata, self.started);
                    let Ahead::Next(next) = std::mem::replace(&mut self.ahead[row.index()], reply) else {
                        break;
                    };
                    row = next;
                }
                if kept {
                    self.fresh.push((watch.path, metadata));
                }
            }
        }
    }

    /// Starts the lookups of `nodes`, and takes the replies of each batch but the last one. A job decodes its keys and
    /// compares each reply with the known one, so the root allocates nothing for an input that did not change.
    async fn start_natives(&mut self, runtime: &rt::Context, nodes: &[NodeId]) -> rt::Batch<NativeReply> {
        if !nodes.is_empty() && self.native_same.domain() < self.records.len() {
            self.native_same = model::BitSet::new(self.records.len());
        }
        let mut running = rt::Batch::default();
        for nodes in nodes.chunks(rt::STAT_INPUT_BATCH) {
            let size = nodes
                .iter()
                .map(|&node| self.keys.resolve(self.records[node].key).len());
            let Ok(mut keys) = runtime.graph().vec(size.fold(0, usize::saturating_add)) else {
                break;
            };
            let mut inputs = (nodes.iter())
                .map(|&node| {
                    let record = &self.records[node];
                    let start = keys.len();
                    keys.extend_from_slice(self.keys.resolve(record.key));
                    // A draft can also read a saved path. Only its computation can check that dependency.
                    let alone = self.candidate.is_none() && record.deps.len == 0;
                    let known = alone.then(|| self.native_value(node)).flatten();
                    (node, start..keys.len(), known)
                })
                .collect::<Vec<_>>()
                .into_iter();
            let keys = Arc::new(keys);
            let next = runtime.start_lookups("native", &mut inputs, move |(node, key, known)| {
                let (path, call) = decode_key::<inputs::NativeMetadata>(&keys[key])?;
                let reply = crate::sys::fs::observed(&path, call);
                Some((node, (known != Some(reply)).then_some(reply)))
            });
            let next = next.await;
            self.take_natives(std::mem::replace(&mut running, next)).await;
        }
        running
    }

    async fn take_natives(&mut self, replies: rt::Batch<NativeReply>) {
        for (node, changed) in replies.finish().await.into_iter().flatten() {
            match changed {
                Some(reply) => _ = self.natives.insert(node, reply),
                None => _ = self.native_same.insert(node),
            }
        }
    }

    fn unread<Q: Query>(&mut self, key: &Q::Key) -> bool {
        let Ok(bytes) = key_bytes::<Q>(std::mem::take(&mut self.scratch), key) else {
            return false;
        };
        let unread = (self.keys.get(&bytes))
            .is_none_or(|key| matches!(self.records[NodeId::from_raw(key.raw())].value, Slot::Empty));
        self.scratch = bytes;
        unread
    }

    /// The decoded value and its optional stamp when this revision verified `Q` at `key`. This records no dependency.
    pub(crate) fn current<Q: Query>(&mut self, key: &Q::Key) -> Option<(&Q::Value, Option<Stamp>)> {
        let id = self.find::<Q>(key)?;
        let record = &self.records[id];
        match &record.value {
            Slot::Live(value, _) if record.verified_at == self.revision => (&**value as &dyn Any)
                .downcast_ref::<Held<Q::Value>>()
                .map(|held| (&held.value, record.stamp.map(|row| self.stamps[row]))),
            _ => None,
        }
    }

    /// A node's fingerprint: BLAKE3 of its value's encoding.
    async fn fingerprint_of(&mut self, runtime: &rt::Context, id: NodeId) -> B3 {
        if let Some(fingerprint) = self.records[id].fingerprint {
            return fingerprint;
        }
        if let Slot::Live(value, Encoding::Deferred(size)) = &self.records[id].value {
            let fingerprint = hash_live(runtime, &self.names, value, *size).await;
            self.records[id].fingerprint = Some(fingerprint);
            return fingerprint;
        }
        let source = match &self.records[id].value {
            Slot::Stored(range) | Slot::Live(_, Encoding::Stored(range)) if range.len() > INLINE_STATE => {
                Some(range.clone())
            }
            _ => None,
        };
        let fingerprint = if let Some(range) = source {
            let stored = Arc::clone(self.stored.as_ref().expect("stored values retain their file"));
            runtime
                .compute(move || B3::record(Domain::Fingerprint, &stored[range]))
                .await
        } else {
            B3::record(Domain::Fingerprint, self.value_bytes(&self.records[id].value))
        };
        self.records[id].fingerprint = Some(fingerprint);
        fingerprint
    }

    /// Counts this run's work into `counts`, which a progress reader also holds.
    pub fn count_into(&mut self, counts: Arc<Counts>) {
        self.work.counts = counts;
    }

    /// What this run did.
    #[must_use]
    pub const fn work(&self) -> &Work {
        &self.work
    }

    /// A node's kind and key, as `Kind(key)`.
    #[must_use]
    pub fn describe(&self, id: NodeId) -> String {
        let record = &self.records[id];
        let kind = &self.kinds[usize::from(record.kind)];
        format!("{}{}", kind.name, (kind.describe)(self.keys.resolve(record.key)))
    }

    /// The number of nodes.
    #[must_use]
    pub fn nodes(&self) -> usize {
        self.records.len()
    }

    /// Whether `id` is an input query.
    #[must_use]
    pub fn is_input(&self, id: NodeId) -> bool {
        self.kinds[usize::from(self.records[id].kind)].input
    }

    /// The state file holding every fact verified at this revision that
    /// can be kept, as generation `generation`. It holds only the facts of the kinds of `known`, the kinds that a load
    /// of it takes, and each fact that reads only such facts. So each kind that a saved state names is one that its load
    /// knows, also for a new query that no kind table names yet: that query computes its facts again in each run.
    ///
    /// # Errors
    ///
    /// The optional state buffers exceed available capacity or allocation fails.
    pub async fn save(
        &self,
        runtime: &rt::Context,
        build: &str,
        generation: u64,
        known: &[Kind],
    ) -> std::io::Result<rt::Bytes> {
        let mut turn = Turn::new();
        // The index of each kind of this engine in the kind table of the file, when `known` names it.
        let mut written = 0;
        let table: Vec<Option<u32>> = (self.kinds.iter())
            .map(|kind| {
                let index = known.iter().any(|known| known.name == kind.name).then_some(written);
                written += u32::from(index.is_some());
                index
            })
            .collect();
        let (renumbered, next) = self.kept(&mut turn, &table).await;
        let header = Header {
            build: build.to_owned(),
            boot: crate::sys::fs::boot().unwrap_or_default().to_owned(),
            generation,
            revision: self.revision,
        };
        let start = state::header(&header, state::Size(0)).0;
        let size = self
            .write_body(
                &mut turn,
                (&table, written),
                &renumbered,
                next,
                state::Size(start),
                async |mut e, _, size| {
                    e.skip(size);
                    e
                },
            )
            .await
            .0;
        let buffers = runtime.state_buffers().clone();
        let buffer = if size <= INLINE_STATE {
            buffers.writer(size)?
        } else {
            runtime.compute(move || buffers.writer(size)).await?
        };
        let mut file = self
            .write_body(
                &mut turn,
                (&table, written),
                &renumbered,
                next,
                state::header(&header, buffer),
                async |e, value, size| {
                    let names = Arc::clone(&self.names);
                    let encode = move |e: Writer<'static, rt::Buffer>, value: &dyn Decoded| {
                        let names = names.read();
                        let mut e = e.with_names(&names);
                        value.encode(&mut e);
                        e.without_names()
                    };
                    if size <= INLINE_STATE {
                        encode(e, &**value)
                    } else {
                        let value = Arc::clone(value);
                        runtime.compute(move || encode(e, &*value)).await
                    }
                },
            )
            .await
            .finish()?;
        if size <= INLINE_STATE {
            state::seal(&mut file, start);
            Ok(file)
        } else {
            Ok(runtime
                .compute(move || {
                    state::seal(&mut file, start);
                    file
                })
                .await)
        }
    }

    /// Emits the same body to its size counter and its admitted buffer, after what each holds.
    /// `deferred` writes each value that has no encoding yet, given the size of that encoding.
    async fn write_body<S: Sink>(
        &self,
        turn: &mut Turn,
        (table, written): (&[Option<u32>], u32),
        renumbered: &[u32],
        next: u32,
        sink: S,
        mut deferred: impl AsyncFnMut(Writer<'static, S>, &Arc<dyn Decoded>, usize) -> Writer<'static, S>,
    ) -> S {
        let mut e = Writer::into(sink);
        e.count(written as usize);
        for (kind, index) in self.kinds.iter().zip(table) {
            if index.is_some() {
                e.str(kind.name);
            }
        }
        e.count(next as usize);
        // Keys are written front-coded against the previous key of the same
        // kind, which shares its name and usually most of its paths.
        let mut last: Vec<&[u8]> = vec![&[]; self.kinds.len()];
        for (id, record) in self.records.iter_enumerated() {
            cooperate(turn).await;
            let Some(record) = record.last().filter(|_| renumbered[id.index()] != u32::MAX) else {
                continue;
            };
            let kind = usize::from(record.kind);
            let previous = last[kind];
            let key = self.keys.resolve(record.key);
            let shared = shared(previous, key);
            e.u32(table[kind].expect("a kept record is of a kind of the table"));
            e.count(shared);
            e.bytes(&key[shared..]);
            last[kind] = key;
            e.u32(record.changed_at);
            // The revisions since the record was verified: a record that this run did not verify keeps its revision.
            e.u32(self.revision - record.verified_at);
            record.stamp.map(|row| self.stamps[row]).encode(&mut e);
            let deps = &self.deps[record.deps.range()];
            e.count(deps.len());
            for dep in deps {
                e.u32(renumbered[dep.index()]);
            }
            if let Slot::Live(value, Encoding::Deferred(size)) = &record.value {
                e.count(*size);
                e = deferred(e, value, *size).await;
                continue;
            }
            let value = self.value_bytes(&record.value);
            e.count(value.len());
            for chunk in value.chunks(INLINE_STATE) {
                cooperate(turn).await;
                e.raw(chunk);
            }
        }
        e.finish()
    }

    /// Drops from the next save each record whose key, after the name of its query, starts with the encoding of one of
    /// `prefixes`: the records of a request that no later read can use. A record that another one reads stays. A record
    /// of a query that keeps its records goes only with `kept`. A key encoding is prefix-free in each part, so the
    /// prefix of a key tuple matches the keys that hold its parts first.
    pub(crate) fn forget(&mut self, prefixes: &[impl Persist], kept: bool) {
        if prefixes.is_empty() {
            return;
        }
        let prefixes: Vec<Vec<u8>> = (prefixes.iter())
            .map(|prefix| {
                let mut e = Writer::into(Vec::new());
                prefix.encode(&mut e);
                e.finish()
            })
            .collect();
        let forgotten: Vec<NodeId> = (self.records.iter_enumerated())
            .filter(|(_, record)| kept || !self.kinds[usize::from(record.kind)].kept)
            .filter(|(_, record)| {
                let mut d = Decoder::new(self.keys.resolve(record.key));
                d.str().is_some() && prefixes.iter().any(|prefix| d.rest().starts_with(prefix))
            })
            .map(|(id, _)| id)
            .collect();
        for id in forgotten {
            self.records[id].forgotten = true;
        }
    }

    /// Drops each value that no run verified in the last [`WINDOW`] revisions and that no newer value reads, also of a
    /// query that keeps its records.
    pub(crate) fn expire(&mut self) {
        let mut newer = model::BitSet::new(self.records.len());
        let mut reading: Vec<NodeId> = (self.records.iter_enumerated())
            .filter(|(_, record)| (record.last()).is_some_and(|last| self.revision - last.verified_at < WINDOW))
            .map(|(id, _)| id)
            .collect();
        while let Some(id) = reading.pop() {
            if newer.insert(id)
                && let Some(last) = self.records[id].last()
            {
                reading.extend_from_slice(&self.deps[last.deps.range()]);
            }
        }
        for id in Id::range(self.records.len()).filter(|&id| !newer.contains(id)) {
            self.records[id].value = Slot::Empty;
        }
    }

    /// The new IDs and count of saved records. An omitted ID is `u32::MAX`.
    /// A save keeps each record that [`Engine::forget`] did not mark, with a value that a run verified in the
    /// last [`WINDOW`] revisions or of a query that keeps its records. Then each record that a kept record reads, and
    /// only those whose dependencies it keeps. Each is of a kind that `table` writes. An unverified record keeps its last
    /// verified revision. A later run checks each change since that revision. Thus a build and a query of one workspace
    /// each keep the facts of the other, and a request that no run reads in the window leaves the state. A failed record
    /// counts as the record of its last value.
    async fn kept(&self, turn: &mut Turn, table: &[Option<u32>]) -> (Vec<u32>, u32) {
        let mut kept = Vec::with_capacity(self.records.len());
        let known = |record: &Record| table[usize::from(record.kind)].is_some();
        let reads = |record: &Record| record.last().map_or(&[][..], |last| &self.deps[last.deps.range()]);
        let mut count = 0;
        for (id, record) in self.records.iter_enumerated() {
            cooperate(turn).await;
            let keep = record.last().is_some_and(|last| {
                let recent = self.revision - last.verified_at < WINDOW || self.kinds[usize::from(record.kind)].kept;
                !record.forgotten && recent && known(record)
            });
            kept.push(if keep { id.raw() } else { u32::MAX });
            count += u32::from(keep);
        }
        // When every record stays, every ID stays too.
        if count as usize == kept.len() {
            return (kept, count);
        }
        let mut reading: Vec<NodeId> = Id::range(kept.len())
            .filter(|id| kept[id.index()] != u32::MAX)
            .collect();
        while let Some(id) = reading.pop() {
            cooperate(turn).await;
            for &dep in reads(&self.records[id]) {
                if kept[dep.index()] == u32::MAX && self.records[dep].last().is_some() && known(&self.records[dep]) {
                    kept[dep.index()] = dep.raw();
                    reading.push(dep);
                }
            }
        }
        loop {
            count = 0;
            let mut changed = false;
            for (id, record) in self.records.iter_enumerated() {
                cooperate(turn).await;
                if kept[id.index()] == u32::MAX {
                    continue;
                }
                if reads(record).iter().any(|dep| kept[dep.index()] == u32::MAX) {
                    kept[id.index()] = u32::MAX;
                    changed = true;
                } else {
                    kept[id.index()] = count;
                    count += 1;
                }
            }
            if !changed {
                return (kept, count);
            }
        }
    }

    /// Marks each record that this revision verified with one of `inputs` as a dependency, also through another such
    /// record, as verified one revision earlier. A renew changes the input after these records read it. Their next read
    /// compares against the new value. A plan thus sees a resolved lock again in the same run.
    fn unverify_readers(&mut self, inputs: &[NodeId]) {
        if inputs.is_empty() {
            return;
        }
        let revision = self.revision;
        let mut stale = model::BitSet::new(self.records.len());
        for &input in inputs {
            stale.insert(input);
        }
        loop {
            let readers: Vec<NodeId> = (self.records.iter_enumerated())
                .filter(|(_, record)| record.verified_at == revision)
                .filter(|(_, record)| self.deps[record.deps.range()].iter().any(|&dep| stale.contains(dep)))
                .map(|(id, _)| id)
                .collect();
            if readers.is_empty() {
                return;
            }
            for id in readers {
                self.records[id].verified_at -= 1;
                stale.insert(id);
            }
        }
    }

    fn value_bytes<'a>(&'a self, value: &'a Slot) -> &'a [u8] {
        match value {
            Slot::Stored(range) | Slot::Live(_, Encoding::Stored(range)) => self
                .stored
                .as_ref()
                .map_or(&[][..], |bytes| &***bytes)
                .get(range.clone())
                .unwrap_or_default(),
            Slot::Lowered(bytes) => bytes,
            Slot::Empty | Slot::Failed(..) | Slot::Live(_, Encoding::Deferred(_)) => &[],
        }
    }

    /// Rebuilds the records from the state file body that starts at `start`.
    async fn read_body(&mut self, runtime: &rt::Context, start: usize, kinds: &[Kind]) -> Option<()> {
        let stored = self.stored.take();
        let read = self
            .read_records(
                runtime,
                stored.as_ref().map_or(&[][..], |bytes| &***bytes),
                start,
                kinds,
            )
            .await;
        self.stored = stored;
        read
    }

    async fn read_records(&mut self, runtime: &rt::Context, stored: &[u8], start: usize, kinds: &[Kind]) -> Option<()> {
        let mut d = Decoder::new(stored.get(start..)?);
        if Decoder::new(d.rest()).count()? > kinds.len() {
            return None;
        }
        let names = d.seq(|d| d.str())?;
        for name in &names {
            cooperate(&mut self.turn).await;
            self.kinds.push(*kinds.iter().find(|kind| kind.name == *name)?);
        }
        // The last node of each kind, whose key the next one is front-coded against.
        let mut last: Vec<Option<NodeId>> = vec![None; names.len()];
        let count = d.count()?;
        // Each record has seven fields with at least one byte each.
        if count > d.rest().len() / 7 {
            return None;
        }
        Self::admit_nodes(&mut self.metadata, &self.env, runtime, count).ok()?;
        self.keys.reserve(count).ok()?;
        for _ in 0..count {
            cooperate(&mut self.turn).await;
            let kind = usize::try_from(d.u32()?).ok().filter(|&kind| kind < names.len())?;
            let previous: &[u8] = last[kind].map_or(&[], |id| self.keys.resolve(self.records[id].key));
            let shared = usize::try_from(d.u64()?)
                .ok()
                .filter(|&shared| shared <= previous.len())?;
            let rest = d.bytes()?;
            if shared.checked_add(rest.len()).is_none_or(|size| size > INLINE_STATE) {
                return None;
            }
            let mut key = std::mem::take(&mut self.scratch);
            key.clear();
            key.extend_from_slice(&previous[..shared]);
            key.extend_from_slice(rest);
            // The name is UTF-8, so bytes equal to it are too.
            if Decoder::new(&key).bytes()? != names[kind].as_bytes() {
                return None;
            }
            let changed_at = d.u32()?;
            let verified_at = (self.revision - 1).checked_sub(d.u32()?)?;
            let stamp = match Option::<Stamp>::decode(&mut d)? {
                Some(stamp) => {
                    self.stamps.room(runtime.graph()).ok()?;
                    Some(self.stamps.push(stamp))
                }
                None => None,
            };
            let count_deps = d.count()?;
            rt::Charge::grow(&mut self.deps, count_deps).ok()?;
            let deps = Deps {
                start: u32::try_from(self.deps.len()).ok()?,
                len: u32::try_from(count_deps).ok()?,
            };
            for _ in 0..count_deps {
                self.deps
                    .push(NodeId::from_raw(d.u32().filter(|&dep| (dep as usize) < count)?));
            }
            let value = d.bytes()?;
            let end = stored.len() - d.rest().len();
            self.records.room(runtime.graph()).ok()?;
            // A repeated key keeps its first symbol, which is not the next index.
            let symbol = self.keys.intern(&key).ok()?;
            self.scratch = key;
            if symbol.raw() as usize != self.records.len() {
                return None;
            }
            let record = Record {
                key: symbol,
                kind: u16::try_from(kind).ok()?,
                changed_at,
                verified_at,
                order: 0,
                fingerprint: None,
                stamp,
                deps,
                value: Slot::Stored(end - value.len()..end),
                busy: false,
                forgotten: false,
            };
            last[kind] = Some(self.records.push(record));
        }
        d.rest().is_empty().then_some(())
    }

    /// The node for `Q` at `key`, created empty if new.
    fn node<Q: Query>(&mut self, runtime: &rt::Context, key: &Q::Key) -> Result<NodeId, Failure> {
        let bytes = key_bytes::<Q>(std::mem::take(&mut self.scratch), key)?;
        // Each new symbol needs a record at the same index. Reserve its room before inserting the key.
        let key = self.keys.intern_with(&bytes, || {
            Self::admit_nodes(&mut self.metadata, &self.env, runtime, 1)?;
            self.records.room(runtime.graph())
        });
        self.scratch = bytes;
        let key = key.map_err(resource)?;
        if (key.raw() as usize) < self.records.len() {
            return Ok(NodeId::from_raw(key.raw()));
        }
        let kind = match self.kinds.iter().position(|kind| kind.name == Q::NAME) {
            Some(kind) => kind,
            None => {
                self.kinds.push(Kind::of::<Q>());
                self.kinds.len() - 1
            }
        };
        let kind = u16::try_from(kind).expect("fewer than 65536 query kinds");
        let record = Record {
            key,
            kind,
            changed_at: 0,
            verified_at: 0,
            order: 0,
            fingerprint: None,
            stamp: None,
            deps: Deps::default(),
            value: Slot::Empty,
            busy: false,
            forgotten: false,
        };
        Ok(self.records.push(record))
    }

    /// Reserves table capacity before insertion. Payloads and keys have their own owners.
    fn admit_nodes(
        metadata: &mut Option<rt::Reservation>,
        variables: &inputs::Variables,
        runtime: &rt::Context,
        count: usize,
    ) -> io::Result<()> {
        if metadata.is_none() {
            let env = (variables.vars.iter())
                .map(|(key, value)| key.capacity().saturating_add(value.capacity()))
                .chain(
                    (variables.unreadable.iter()).map(|(key, value)| key.capacity().saturating_add(value.capacity())),
                )
                .sum::<usize>();
            *metadata = Some(runtime.graph().reserve(
                2 * INLINE_STATE
                    + env
                    + 4 * variables.vars.capacity() * size_of::<(String, String)>()
                    + variables.unreadable.capacity() * size_of::<(String, std::ffi::OsString)>()
                    + 8 * rt::INPUT_BATCH
                        * (size_of::<(Value<PathBuf>, inputs::FileRead)>()
                            + size_of::<(Value<PathBuf>, inputs::DirRead)>()),
            )?);
        }
        metadata
            .as_mut()
            .expect("metadata is admitted")
            .grow(count.saturating_mul(NODE_BYTES))
    }

    /// The value that the record `id` holds, with no verification. `None` with no value, or one that does not decode.
    async fn held<T: Persist + Send + Sync + 'static>(&self, runtime: &rt::Context, id: NodeId) -> Option<Value<T>> {
        let (stored, range) = match &self.records[id].value {
            Slot::Live(value, _) => {
                return (Arc::clone(value) as Arc<dyn Any + Send + Sync>)
                    .downcast::<Held<T>>()
                    .ok()
                    .map(Value);
            }
            Slot::Stored(range) => (Arc::clone(self.stored.as_ref()?), range.clone()),
            Slot::Lowered(bytes) => return restore(bytes, runtime.buffers(), runtime.graph(), &self.names).ok(),
            Slot::Empty | Slot::Failed(..) => return None,
        };
        let (buffers, graph) = (runtime.buffers().clone(), runtime.graph().clone());
        let names = Arc::clone(&self.names);
        let small = range.len() <= INLINE_STATE;
        let decode = move || restore::<T>(&stored[range], &buffers, &graph, &names).ok();
        if small { decode() } else { runtime.compute(decode).await }
    }

    /// Brings `id` to the current revision, then reads its value.
    async fn fetch<Q: Query>(
        &mut self,
        runtime: &rt::Context,
        id: NodeId,
        key: &Q::Key,
    ) -> Result<Value<Q::Value>, Failure> {
        self.verify(runtime, id, Some(key)).await?;
        let restored = match &self.records[id].value {
            Slot::Stored(range) => {
                let range = range.clone();
                let stored = Arc::clone(self.stored.as_ref().expect("stored values retain their file"));
                let (buffers, graph) = (runtime.buffers().clone(), runtime.graph().clone());
                let names = Arc::clone(&self.names);
                let source = range.clone();
                let decode = move || restore::<Q::Value>(&stored[source], &buffers, &graph, &names);
                let value = if range.len() <= INLINE_STATE {
                    decode()
                } else {
                    runtime.compute(decode).await
                };
                Some(value.ok().map(|value| Slot::Live(value.0, Encoding::Stored(range))))
            }
            // A lowered encoding is at most 64 KiB, so it decodes here.
            Slot::Lowered(bytes) => Some(
                restore::<Q::Value>(bytes, runtime.buffers(), runtime.graph(), &self.names)
                    .ok()
                    .map(|value| Slot::Live(value.0, Encoding::Deferred(bytes.len()))),
            ),
            _ => None,
        };
        match restored {
            Some(Some(slot)) => self.records[id].value = slot,
            // Unreadable despite an intact encoding: compute it again.
            Some(None) => {
                self.records[id].value = Slot::Empty;
                self.records[id].verified_at = 0;
                execute::<Q>(self, runtime, id, Some(key)).await?;
            }
            None => {}
        }
        match &self.records[id].value {
            Slot::Live(value, _) => (Arc::clone(value) as Arc<dyn Any + Send + Sync>)
                .downcast::<Held<Q::Value>>()
                .map(Value)
                .map_err(|_| internal(format!("two query kinds are named `{}`", Q::NAME))),
            Slot::Failed(failure, _) => Err((**failure).clone()),
            Slot::Empty | Slot::Stored(_) | Slot::Lowered(_) => {
                Err(internal(format!("`{}` has no value", self.describe(id))))
            }
        }
    }

    /// Keeps only the encoding of a value that a reader lowered. A value with no encoding yet is encoded into a
    /// buffer of its own. A value larger than 64 KiB, or one whose buffer is refused, keeps its decoded form.
    fn lower(&mut self, graph: &rt::Budget, id: NodeId) {
        let slot = &mut self.records[id].value;
        *slot = match std::mem::replace(slot, Slot::Empty) {
            Slot::Live(_, Encoding::Stored(range)) => Slot::Stored(range),
            Slot::Live(value, Encoding::Deferred(size)) if size <= INLINE_STATE => {
                let names = self.names.read();
                let encoded = graph.writer(size).and_then(|buffer| {
                    let mut e = Writer::into(buffer).with_names(&names);
                    value.encode(&mut e);
                    e.finish().finish()
                });
                match encoded {
                    Ok(bytes) => Slot::Lowered(bytes),
                    Err(_) => Slot::Live(value, Encoding::Deferred(size)),
                }
            }
            slot => slot,
        };
    }

    /// Read an optional digest without allocating a shared value. An invalid encoding gives no reply.
    fn native_value(&self, id: NodeId) -> Option<Option<B3>> {
        if let Slot::Live(value, _) = &self.records[id].value {
            return (&**value as &dyn Any)
                .downcast_ref::<Held<Option<B3>>>()
                .map(|held| held.value);
        }
        let mut d = Decoder::new(self.value_bytes(&self.records[id].value));
        let reply = Option::<B3>::decode(&mut d)?;
        d.rest().is_empty().then_some(reply)
    }

    /// Whether this run wrote the path of the input `id`, or its directory. A reply that a batch took ahead can be older
    /// than that write, so it answers for no such input.
    fn rewrote(&self, id: NodeId) -> bool {
        !self.written.is_empty()
            && (self.path_of(&self.records[id])).is_some_and(|path| {
                path.parent().is_some_and(|dir| self.written.contains_key(dir)) || self.rewritten(&path)
            })
    }

    /// Check one stamp. Take the stat here when the batch did not supply it, or when the run wrote the path since.
    async fn verify_stamp(&mut self, runtime: &rt::Context, id: NodeId, row: Id<Stamp>) -> bool {
        let mut reply = self.ahead.get_mut(row.index()).map_or(Ahead::Unknown, std::mem::take);
        if matches!(reply, Ahead::Unknown | Ahead::Next(_)) || self.rewrote(id) {
            let Some(path) = self.path_of(&self.records[id]) else {
                return false;
            };
            Counts::add(&self.work.counts.statted, 1);
            let metadata = runtime.metadata(path).await.1;
            reply = Ahead::of(self.stamps[row], &metadata, self.started);
        }
        match reply {
            Ahead::Same => true,
            Ahead::Recent => self.verify_saved_file(runtime, id, row).await,
            _ => false,
        }
    }

    /// Only the previous revision can vouch for the boot of a recent file digest.
    /// A command can save older records from another boot without checking them.
    async fn verify_saved_file(&mut self, runtime: &rt::Context, id: NodeId, row: Id<Stamp>) -> bool {
        let record = &self.records[id];
        let Slot::Stored(range) = &record.value else {
            return false;
        };
        let kind = self.kinds[usize::from(record.kind)].name;
        if !matches!(kind, inputs::FileDigest::NAME | inputs::Digest::NAME)
            || record.verified_at.checked_add(1) != Some(self.revision)
            || self.candidate.is_some()
            || Some(self.boot()) != crate::sys::fs::boot()
        {
            return false;
        }
        let Some(path) = self.path_of(record) else {
            return false;
        };
        if self.linked.contains(&path) || self.own(&path) {
            return false;
        }
        // Planning shares its decoded digest with compiler checks. An unchanged module needs no allocation.
        if kind == inputs::FileDigest::NAME {
            let Some(digest) = self.held::<Option<B3>>(runtime, id).await else {
                return false;
            };
            self.records[id].value = Slot::Live(digest.0, Encoding::Stored(range.clone()));
        } else if !matches!(self.native_value(id), Some(Some(_))) {
            return false;
        }
        self.stamps[row] = self.stamps[row].at(self.started);
        true
    }

    /// Verifies `id` at the current revision, recomputing it if it is red. A reader that holds the typed key passes
    /// it, so the computation needs no decoded key.
    async fn verify(&mut self, runtime: &rt::Context, id: NodeId, key: Option<&dyn Any>) -> Result<(), Failure> {
        cooperate(&mut self.turn).await;
        let record = &mut self.records[id];
        if record.verified_at == self.revision {
            return match &record.value {
                Slot::Failed(failure, _) => Err((**failure).clone()),
                _ => Ok(()),
            };
        }
        if record.busy {
            return Err(vec![Diagnostic::error(
                "SR9002",
                format!("`{}` depends on itself", self.describe(id)),
            )]);
        }
        record.recover();
        let kind = self.kinds[usize::from(record.kind)];
        let green = match &record.value {
            Slot::Empty | Slot::Failed(..) => false,
            _ if kind.verify_value => self.native_same.contains(id) && !self.rewrote(id),
            _ if kind.input => match record.stamp {
                Some(row) => self.verify_stamp(runtime, id, row).await,
                None => false,
            },
            _ => Box::pin(self.deps_unchanged(runtime, id)).await,
        };
        if green {
            if kind.verify_value {
                self.native_same.remove(id);
                // The native lookup read this input. Keep it in the explanation even when its value stayed equal.
                self.work.computed.push(id);
            }
            self.records[id].verified_at = self.revision;
            Ok(())
        } else {
            (kind.execute)(self, runtime, id, key).await
        }
    }

    /// A new root can reach a saved action outside the initial walk. Its file inputs still need stats.
    fn needs_stat(&self, id: NodeId) -> bool {
        let record = &self.records[id];
        record.verified_at != self.revision
            && record
                .stamp
                .is_some_and(|row| matches!(self.ahead.get(row.index()), None | Some(Ahead::Unknown)))
            && !self.kinds[usize::from(record.kind)].verify_value
    }

    /// Take at most one batch of missing stats. Keep the replies of the outer walk.
    async fn stat_dependencies(&mut self, runtime: &rt::Context, range: Range<usize>) {
        let deps = &self.deps[range];
        if deps.len() > 1
            && let Ok(mut jobs) = runtime.graph().vec(deps.len())
        {
            jobs.extend(deps.iter().copied().filter(|&id| self.needs_stat(id)));
            self.stat_batch(runtime, jobs).await;
        }
    }

    /// A batch needs one reply per node even when the reader uses a node more than once.
    async fn stat_batch(&mut self, runtime: &rt::Context, mut jobs: Vec<NodeId, rt::Charge>) {
        jobs.sort_unstable();
        jobs.dedup();
        if jobs.len() > 1 {
            self.stat_inputs(runtime, &jobs).await;
        }
    }

    /// Whether no dependency of `id` changed after it was last verified,
    /// verifying them in recorded order and stopping at the first change.
    async fn deps_unchanged(&mut self, runtime: &rt::Context, id: NodeId) -> bool {
        let evaluation = Evaluation::new(self, id);
        let engine = &mut *evaluation.engine;
        let verified_at = engine.records[id].verified_at;
        let mut unchanged = true;
        let deps = engine.records[id].deps.range();
        let mut prepared = deps.start;
        for index in deps.clone() {
            let dep = engine.deps[index];
            if index >= prepared && engine.needs_stat(dep) {
                prepared = deps.end.min(index + rt::STAT_INPUT_BATCH);
                engine.stat_dependencies(runtime, index..prepared).await;
            }
            if engine.verify(runtime, dep, None).await.is_err() || engine.records[dep].changed_at > verified_at {
                unchanged = false;
                break;
            }
        }
        unchanged
    }
}

/// How long a walk keeps the root thread before it yields.
const TURN: Duration = Duration::from_millis(1);

/// The share of the root thread that a walk used since it last yielded. It reads the clock once in 128 steps.
struct Turn {
    steps: u8,
    started: Instant,
}

impl Turn {
    fn new() -> Self {
        Self {
            steps: 0,
            started: Instant::now(),
        }
    }
}

/// Gives other futures a turn during a walk that has no input waits. A walk checks once for each record, not for
/// each dependency: a dependency step is a few nanoseconds. The check is inline, and only the end of a turn makes a
/// future that waits.
#[inline]
fn cooperate(turn: &mut Turn) -> Cooperate {
    turn.steps = (turn.steps + 1) % 128;
    if turn.steps == 0 && turn.started.elapsed() >= TURN {
        turn.started = Instant::now();
        return Cooperate(Some(Box::pin(rt::yield_now())));
    }
    Cooperate(None)
}

/// The wait of [`cooperate`]: none, or one yield to the runtime when a turn ends.
pub(crate) struct Cooperate(Option<Pin<Box<dyn Future<Output = ()>>>>);

impl Future for Cooperate {
    type Output = ();

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<()> {
        match &mut self.0 {
            Some(wait) => wait.as_mut().poll(cx),
            None => std::task::Poll::Ready(()),
        }
    }
}

/// Computes `id` as a `Q` and records the result. Without the key of its reader, the key decodes from the node.
fn execute<'e, Q: Query>(
    engine: &'e mut Engine,
    runtime: &'e rt::Context,
    id: NodeId,
    key: Option<&'e dyn Any>,
) -> Execution<'e> {
    Box::pin(async move {
        let start = runtime.trace().map(|trace| trace.now());
        let decoded;
        let key = match key.and_then(<dyn Any>::downcast_ref::<Q::Key>) {
            Some(key) => key,
            None => {
                decoded = decode_key::<Q>(engine.keys.resolve(engine.records[id].key))
                    .ok_or_else(|| internal(format!("a `{}` key does not decode", Q::NAME)))?;
                &decoded
            }
        };
        let evaluation = Evaluation::new(engine, id);
        let engine = &mut *evaluation.engine;
        let mut cx = Cx {
            engine,
            runtime,
            deps: runtime.graph().vec(0).map_err(resource)?,
            lowered: Vec::new(),
            stamp: None,
            node: id,
        };
        let result = Q::compute(&mut cx, key).await;
        // A miss can read the same inputs before and after the publication lock.
        // Keep the first read in verification order when a bit per node fits within the cost of the list.
        let nodes = cx.engine.records.len();
        let bytes = nodes.div_ceil(64) * size_of::<u64>();
        if bytes <= size_of_val(cx.deps.as_slice())
            && let Ok(_held) = runtime.graph().reserve(bytes)
        {
            let mut seen = model::BitSet::new(nodes);
            cx.deps.retain(|&node| seen.insert(node));
        }
        // The list's charge lasts until the arena holds it.
        let (deps, lowered) = (cx.deps, cx.lowered);
        let stamp = cx.stamp.map(|stamp| stamp.at(engine.started));
        let traced = start.map(|start| (Q::NAME, start));
        publish(
            engine,
            runtime,
            id,
            result,
            (&deps, lowered, stamp),
            (Q::VERIFY_VALUE, traced),
        )
        .await
    })
}

/// Records `result` as the value of `id`. The value read `deps`, and it lowered `lowered`. An input gives the `stamp`
/// of what it read, which it trusts unless `verify_value` holds. An equal fingerprint keeps `changed_at` (early
/// cutoff). A failure keeps the last value beside it. With `traced`, the trace takes a span of the query of that name
/// from that start. Gives the failure of `result`, or SR0013 when the graph class cannot admit the record.
async fn publish<T: Persist + Send + Sync + 'static>(
    engine: &mut Engine,
    runtime: &rt::Context,
    id: NodeId,
    result: Result<T, Failure>,
    (deps, lowered, stamp): (&[NodeId], Vec<NodeId>, Option<Stamp>),
    (verify_value, traced): (bool, Option<(&'static str, u64)>),
) -> Result<(), Failure> {
    engine.records[id].recover();
    let old = match result.is_ok() && engine.records[id].valued() {
        true => Some(engine.fingerprint_of(runtime, id).await),
        false => None,
    };
    let (value, fingerprint, result) = match result {
        Ok(value) => {
            let graph = runtime.graph().clone();
            let names = Arc::clone(&engine.names);
            let measured = state::measure(&value, INLINE_STATE, Some(&names.read()));
            let admitted = move || admit(value, &graph, &names, measured);
            let (value, size) = if measured.is_some() {
                admitted()
            } else {
                runtime.compute(admitted).await
            }
            .map_err(resource)?;
            let value: Arc<dyn Decoded> = value.0;
            // Early cutoff compares with an earlier value now. A first value waits for a reader.
            let fingerprint = match old {
                Some(_) => Some(hash_live(runtime, &engine.names, &value, size).await),
                None => None,
            };
            (Ok(Slot::Live(value, Encoding::Deferred(size))), fingerprint, Ok(()))
        }
        Err(failure) => {
            let allocated =
                failure.capacity() * size_of::<Diagnostic>() + failure.iter().map(Diagnostic::allocated).sum::<usize>();
            let held = Value::new(failure.clone(), runtime.graph(), allocated).map_err(resource)?;
            (Err(held), None, Err(failure))
        }
    };
    // An input without a stamp runs on each run, and so does one that verifies its value. When it gives its old
    // value, the state keeps nothing new. A stamped input runs only when its stamp moved or was racy, and a derived
    // fact only after such an input. A new racy stamp alone does not justify writing the state.
    let trusted = stamp.is_some_and(|stamp| !verify_value && !stamp.racy());
    engine.work.changed |= old.is_none() || old != fingerprint || trusted;
    // A stamp takes its input's row, or a new row before publication. The last value beside a failure keeps its row: the
    // stamp of the failure does not vouch for that value.
    let mut written = false;
    let stamp = match (stamp, engine.records[id].stamp) {
        (Some(stamp), Some(row)) if value.is_ok() => {
            let kind = engine.kinds[usize::from(engine.records[id].kind)].name;
            written = kind == inputs::Digest::NAME && engine.stamps[row].unlinked() != stamp.unlinked();
            engine.stamps[row] = stamp;
            Some(row)
        }
        (Some(stamp), _) => {
            engine.stamps.room(runtime.graph()).map_err(resource)?;
            Some(engine.stamps.push(stamp))
        }
        (None, _) => None,
    };
    rt::Charge::grow(&mut engine.deps, deps.len()).map_err(resource)?;
    let list = Deps {
        start: u32::try_from(engine.deps.len()).map_err(|error| resource(io::Error::other(error)))?,
        len: u32::try_from(deps.len()).map_err(|error| resource(io::Error::other(error)))?,
    };
    // No await or failure follows publication. Cancellation keeps the previous complete record.
    engine.work.computed.push(id);
    let (revision, order) = (engine.revision, engine.work.order());
    engine.deps.extend_from_slice(deps);
    if value.is_ok() {
        // This value can come from the failure of a read. An equal value of that read later must count as a change.
        for &dep in deps {
            if let Slot::Failed(_, last) = &mut engine.records[dep].value {
                *last = None;
            }
        }
    }
    let record = &mut engine.records[id];
    match value {
        Ok(value) => record.value = value,
        Err(failure) => record.fail(failure, revision),
    }
    record.deps = list;
    record.verified_at = revision;
    record.stamp = stamp;
    if fingerprint.is_none() || old != fingerprint {
        (record.changed_at, written) = (revision, true);
    }
    if written {
        record.order = order;
    }
    record.fingerprint = fingerprint;
    for lowered in lowered {
        engine.lower(runtime.graph(), lowered);
    }
    if let (Some(trace), Some((name, start))) = (runtime.trace(), traced) {
        trace.span("query", name, start, |w| {
            w.key("query");
            w.string(&engine.describe(id));
        });
    }
    result
}

/// Decodes a value from its state encoding. Input buffers admit restored input values, and the graph class
/// admits each allocation before the value constructs it. The error is the graph admission that failed, or `None`
/// when the bytes do not decode.
fn restore<T: Persist>(
    bytes: &[u8],
    buffers: &rt::Budget,
    graph: &rt::Budget,
    names: &Names,
) -> Result<Value<T>, Option<io::Error>> {
    let mut names = names.write();
    let mut d = Decoder::with_budget(bytes, buffers, &mut names);
    let held = Value::<T>::HELD;
    d.graph = Some(graph.reserve(held).map_err(Some)?);
    let value = (T::decode(&mut d).filter(|_| d.rest().is_empty())).ok_or_else(|| d.exhausted.take())?;
    let mut reservation = d.graph.take().ok_or(None)?;
    let (_, allocated) = state::measure(&value, usize::MAX, Some(&names)).ok_or(None)?;
    reservation.resize(allocated.saturating_add(held)).map_err(Some)?;
    Ok(Value::admitted(value, reservation))
}

/// Admits a computed value. Also returns the size of its state encoding, which a save writes.
fn admit<T: Persist>(
    value: T,
    graph: &rt::Budget,
    names: &Names,
    measured: Option<(usize, usize)>,
) -> io::Result<(Value<T>, usize)> {
    let (size, allocated) = measured
        .or_else(|| state::measure(&value, usize::MAX, Some(&names.read())))
        .ok_or_else(|| io::Error::other("value size overflow"))?;
    Ok((Value::new(value, graph, allocated)?, size))
}

/// The fingerprint of a value with no encoding yet, whose encoding takes `size` bytes. A value larger than 64 KiB
/// hashes on the compute worker.
async fn hash_live(runtime: &rt::Context, names: &Arc<Names>, value: &Arc<dyn Decoded>, size: usize) -> B3 {
    let (value, names) = (Arc::clone(value), Arc::clone(names));
    let hash = move || value.fingerprint(&names.read());
    if size <= INLINE_STATE {
        hash()
    } else {
        runtime.compute(hash).await
    }
}

/// The length of the common prefix of `a` and `b`. Words of eight bytes compare before single bytes.
fn shared(a: &[u8], b: &[u8]) -> usize {
    let (a_words, b_words) = (a.as_chunks::<8>().0, b.as_chunks::<8>().0);
    let words = a_words.iter().zip(b_words).take_while(|(a, b)| a == b).count() * 8;
    words + a[words..].iter().zip(&b[words..]).take_while(|(a, b)| a == b).count()
}

fn watched<Q: Query>(key: &[u8]) -> Option<PathBuf> {
    Q::watched(decode_key::<Q>(key)?)
}

/// File reads and directory listings that run ahead of their readers ([`Cx::start_ahead`]).
#[derive(Debug)]
pub struct Prefetch {
    files: rt::Batch<(Value<PathBuf>, rt::Read)>,
    dirs: rt::Batch<(Value<PathBuf>, rt::Listing)>,
}

/// A stamp request for a path and the head of its list of stamp rows.
struct Watch {
    row: Id<Stamp>,
    path: PathBuf,
}

/// The node of a native lookup, with its reply when that is not the known one. `None` for a key that does not decode.
type NativeReply = Option<(NodeId, Option<Option<B3>>)>;

/// What a stat taken ahead found for one stamp row.
#[derive(Clone, Copy, Default)]
enum Ahead {
    /// No stat was taken ahead.
    #[default]
    Unknown,
    /// Another row needs the same stat. A cancelled batch leaves both rows without a reply.
    Next(Id<Stamp>),
    /// The stat matches the stamp, which is not racy.
    Same,
    /// The stat matches a direct save before both revisions. The engine still has to verify the source of the digest.
    Recent,
    /// The stat differs or failed, or the file clock cannot exclude a second edit.
    Changed,
}

impl Ahead {
    /// What the stat `metadata` shows of the input whose stamp is `stamp`.
    fn of(stamp: Stamp, metadata: &io::Result<Metadata>, start: i64) -> Self {
        if stamp.unchanged(metadata) {
            Self::Same
        } else if stamp.saved_file(start, metadata) {
            Self::Recent
        } else {
            Self::Changed
        }
    }
}

fn describe<Q: Query>(key: &[u8]) -> String {
    decode_key::<Q>(key).map_or_else(|| "(?)".to_owned(), |key| format!("({key:?})"))
}

/// `key` after the name of `Q` in the state encoding, written into `buffer` after clearing it, in one pass. Its bytes
/// and owned capacity stay under 64 KiB.
fn key_bytes<Q: Query>(mut buffer: Vec<u8>, key: &Q::Key) -> Result<Vec<u8>, Failure> {
    buffer.clear();
    state::bounded(buffer, INLINE_STATE, |e| {
        e.str(Q::NAME);
        key.encode(e);
    })
    .ok_or_else(|| resource(io::Error::other("query key exceeds 64 KiB")))
}

fn decode_key<Q: Query>(bytes: &[u8]) -> Option<Q::Key> {
    let mut d = Decoder::new(bytes);
    d.str()?;
    Q::Key::decode(&mut d).filter(|_| d.rest().is_empty())
}

/// SR0013 for a refusal of the graph class, or of a limit of a query key or a name.
pub(crate) fn exceeded(error: io::Error) -> Diagnostic {
    Diagnostic::error("SR0013", error.to_string())
}

/// [`exceeded`], as the failure of a query.
pub(crate) fn resource(error: io::Error) -> Failure {
    vec![exceeded(error)]
}

/// `path` in lexical normal form, and the same path in the other spelling of its root: `roots` holds each root with its
/// real path ([`Engine::ownership`]). `None` for a path below no root.
fn spellings(path: &Path, roots: &[(PathBuf, PathBuf)]) -> (PathBuf, Option<PathBuf>) {
    let normal = crate::sys::fs::normal(path);
    let other = roots.iter().find_map(|(root, real)| match normal.strip_prefix(root) {
        Ok(rest) => Some(real.join(rest)),
        Err(_) => normal.strip_prefix(real).ok().map(|rest| root.join(rest)),
    });
    (normal, other)
}

fn internal(message: String) -> Failure {
    vec![Diagnostic::error("SR9001", format!("internal error: {message}"))]
}

#[cfg(test)]
mod tests;
