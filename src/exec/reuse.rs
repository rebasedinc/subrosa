//! The reuse of the pass of a test case: a case of a libtest binary runs under the tracer, and
//! a later run takes its pass while each input that its trace observed keeps its value. The first key of a case is
//! what is known before it runs. The invocation record of that key holds the path sets of its clean passes, and the
//! full key of each set with its values now finds the result record of a pass. The digest of an observed path takes no
//! query of the engine: the inputs of a case are no inputs of the command, so a test that changes a file
//! that another test read fails no command.

use std::{
    borrow::Cow,
    collections::hash_map::Entry,
    ffi::{OsStr, OsString},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{action::Exec, trace};
use crate::{
    digest::{B3, Domain, Encoder},
    engine::{
        Cx,
        inputs::{DENIED, NOTED, kind_value, rights},
    },
    format::native,
    model::hash::FastMap,
    store::{self, Look, Observed, Operation, PathSet, Purity, Recorded, Store},
    sys::{
        fs::{EntryKind, Metadata, Tuple},
        process::{ProcessSpec, same_variable},
        rt,
    },
};

/// The launch inputs common to the cases of a run unit: the observation version, the toolchain, and the program, the
/// directory, and the arguments of the process. A case keys each variable that it read, and its whole environment when
/// an image of it read that ([`Inputs::values`]).
pub(super) fn context(toolchain: &B3, spec: &ProcessSpec) -> B3 {
    let mut e = Encoder::new(Domain::Case);
    // A pass recorded under another version of the key can describe another run.
    e.u32(2);
    e.u32(crate::format::trace::OBSERVATION);
    e.digest(toolchain);
    e.bytes(&native::bytes(spec.program.as_os_str()));
    e.bytes(&native::bytes(spec.dir.as_os_str()));
    e.seq(&spec.args, |e, arg| e.bytes(&native::bytes(arg)));
    e.finish()
}

/// The name that an observed set gives the whole environment of a case. No variable has an empty name.
const ENVIRONMENT: &str = "";

/// Keys the launch context, the binary with its harness and runner, and each argument that the test can read.
pub(super) fn first(context: &B3, inventory: &str, args: &[OsString]) -> B3 {
    let mut e = Encoder::new(Domain::Case);
    e.digest(context);
    e.str(inventory);
    e.seq(args, |e, arg| e.bytes(&native::bytes(arg)));
    e.finish()
}

/// Each request of the run units for the tracer of their cases, with the run unit that asks, in the order that it came.
/// The scheduler answers each in its lane.
pub(super) type Requests = std::cell::RefCell<Vec<(usize, rt::Sender<Option<Traced>>)>>;

/// What a traced case needs: the tracer, the operation whose directory holds its records and whose records it writes,
/// and the root and the top of its checkout, which name each path of a trace (`trace::name`).
#[derive(Clone)]
pub(super) struct Traced {
    pub(super) tracer: Arc<trace::Tracer>,
    pub(super) operation: Arc<Operation>,
    pub(super) root: PathBuf,
    pub(super) top: Option<PathBuf>,
    pub(super) workspace: Arc<str>,
}

/// What the store holds for the first key of a case.
#[derive(Clone, Debug)]
pub(super) enum Verdict {
    /// The record of a pass whose inputs have their values now, with the inputs that its trace observed. The case is
    /// reused when its history agrees.
    Passed(Origin, Observed),
    /// No record of a pass with the inputs of now: the case runs traced.
    Traced,
    /// The last traced run of the key could not be reused, so the case runs with no trace while the key stays: the
    /// tracer costs each binary once.
    Untraced,
}

/// Where a reused pass comes from: a run on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Origin {
    /// The full key of the pass: its first key and each observed input with its value.
    pub key: B3,
    /// The seconds since the Unix epoch at which the operation of the run that passed began.
    pub time: u64,
    /// The microseconds of the processes of that run.
    pub micros: u64,
}

/// Why the traced run whose trace is `trace` cannot be reused, or `None` when it can: its
/// trace is tracked, no image read the realtime clock or requested system entropy, and no process stayed after its end
/// (`leaked`). A tool-bound run is not reused: a program with no record, such as `/bin/sh` on macOS, reads what no key
/// holds, and a test case keys no tree of its package in its place.
pub(super) fn reason(trace: &trace::Trace, leaked: bool) -> Option<String> {
    match &trace.purity {
        Purity::Local(reason) | Purity::Impure(reason) => Some(reason.clone()),
        Purity::ToolBound => Some("a program that it started wrote no record".to_owned()),
        Purity::Tracked if trace.clock => Some("it read the realtime clock".to_owned()),
        Purity::Tracked if trace.entropy => Some("it requested system entropy".to_owned()),
        Purity::Tracked if leaked => Some("a process of it ran after its end".to_owned()),
        Purity::Tracked => None,
    }
}

/// The inputs of the cases of one run unit: the root that names each path, and the environment of its case processes,
/// which gives each value of a variable and the `PATH` of a search.
pub(super) struct Inputs<'i> {
    pub(super) root: &'i Path,
    pub(super) workspace: &'i str,
    pub(super) env: &'i [(OsString, OsString)],
}

impl Inputs<'_> {
    /// The value of the variable `name`, or `None` when it is unset. The whole environment ([`ENVIRONMENT`]) has the
    /// hex digest of each variable with its value, but those that no trace keys (`trace::keyed`): subrosa sets each
    /// of them for each process, so the value that its own parent gave it is no input. The endpoint of the PDB server
    /// of Windows has another value in each command of a subrosa that starts this one. `PATH` stays, because an
    /// image that reads its whole environment sees it.
    fn value(&self, name: &str) -> Option<Cow<'_, OsStr>> {
        if name == ENVIRONMENT {
            let seen = (self.env.iter()).filter(|(key, _)| {
                key.to_str()
                    .is_none_or(|key| trace::keyed(key) || same_variable(key, "PATH"))
            });
            return Some(Cow::Owned(super::environment_key(seen).hex().digits(64).into()));
        }
        (self.env.iter())
            .find(|(key, _)| key.to_str().is_some_and(|key| same_variable(key, name)))
            .map(|(_, value)| Cow::Borrowed(value.as_os_str()))
    }

    /// Each variable that the images of `trace` read and that a trace keys (`trace::keyed`), with its value, sorted by
    /// name. An image that read its whole environment keys that too ([`ENVIRONMENT`]).
    pub(super) fn values(&self, trace: &trace::Trace) -> Vec<(String, Option<OsString>)> {
        let whole = trace.asked.environ.then_some(ENVIRONMENT);
        let mut values: Vec<(String, Option<OsString>)> = (trace.variables.iter().map(String::as_str))
            .filter(|name| trace::keyed(name))
            .chain(whole)
            .map(|name| (name.to_owned(), self.value(name).map(Cow::into_owned)))
            .collect();
        values.sort();
        values
    }

    /// Reads the state now of each path of `paths` that `known` does not hold, once. The file workers read the paths
    /// at once ([`each_read`]): the cases of a run unit share most of their paths, and each path costs a call of the
    /// host. The content of a file takes the digest that the command holds, or the note of a large file in `store`
    /// ([`rt::Context::digest`]). So the cases that each start one program that the same command linked read it once.
    /// `None` is a path that does not read.
    async fn observe<'p>(
        &self,
        (runtime, store): (&rt::Context, &Store),
        paths: impl Iterator<Item = &'p (OsString, Look)>,
        known: &mut FastMap<(OsString, Look), Option<Option<B3>>>,
    ) {
        let mut wanted = Vec::new();
        for path in paths {
            if let Entry::Vacant(entry) = known.entry(path.clone()) {
                entry.insert(None);
                wanted.push(path.clone());
            }
        }
        let reader = Reader {
            root: self.root.to_path_buf(),
            dirs: self.value("PATH").unwrap_or_default().into_owned(),
        };
        let read = move |(name, look): (OsString, Look)| reader.state(&name, look).ok();
        let read = each_read((runtime, "observed inputs"), wanted.clone(), read).await;
        let notes = store.root().join(crate::sys::fs::DIGEST_NOTES);
        for (path, state) in wanted.into_iter().zip(read) {
            let digest = match state {
                Some(State::Digest(digest)) => Some(digest),
                Some(State::File(file, tuple)) => {
                    let noted = (tuple.2 >= NOTED).then(|| notes.clone());
                    runtime.digest(file, Some(tuple), noted).await.ok().map(Some)
                }
                None => None,
            };
            known.insert(path, digest);
        }
    }

    /// Hashes one set in record order from the state of each path in `known` ([`Inputs::observe`]). `None` when a
    /// path did not read.
    fn now(&self, set: &PathSet, known: &FastMap<(OsString, Look), Option<Option<B3>>>) -> Option<B3> {
        let mut e = Encoder::new(Domain::ObservedInputs);
        e.count(set.paths.len());
        for path in &set.paths {
            Observed::encode_path(&mut e, &path.0, path.1, (*known.get(path)?)?.as_ref());
        }
        e.seq(&set.env, |e, name| {
            Observed::encode_variable(e, name, self.value(name).as_deref())
        });
        Some(e.finish())
    }

    /// A pass is local to the workspace, which the environment of a case can name even when the case opens no file.
    fn pass_key(&self, first: &B3, observed: &B3) -> B3 {
        store::local(&store::key(first, observed), self.workspace)
    }

    /// The verdict of each first key of `firsts`. The invocation record of a key gives its path sets, newest first. The
    /// full key of a set with the digests and the values of now finds the result record of a pass. A record whose text
    /// holds a reason gives [`Verdict::Untraced`]. A digest that does not read proves no input, so its case runs, and
    /// its run reports the cause. A key whose newest set has no pass tries each older set in turn.
    pub(super) async fn check(&self, runtime: &rt::Context, store: &Store, firsts: &[B3]) -> Vec<Verdict> {
        let held = store.clone();
        let records = each_read((runtime, "records"), firsts.to_vec(), move |first| {
            held.invocation(&first)
        })
        .await;
        let mut verdicts = Vec::with_capacity(firsts.len());
        // The place of each key that has a path set, with the key, its newest set, and the older sets.
        let mut sets = Vec::new();
        for (&first, record) in firsts.iter().zip(records) {
            let mut held = match record {
                Some((text, _)) if !text.is_empty() => {
                    verdicts.push(Verdict::Untraced);
                    continue;
                }
                Some((_, sets)) => sets.into_iter(),
                None => Vec::new().into_iter(),
            };
            if let Some(set) = held.next() {
                sets.push((verdicts.len(), first, set, held));
            }
            verdicts.push(Verdict::Traced);
        }
        let mut known = FastMap::default();
        let paths = sets.iter().flat_map(|(_, _, set, _)| &set.paths);
        self.observe((runtime, store), paths, &mut known).await;
        // Each key whose newest set has its digests, with the full key of that set.
        let newest: Vec<_> = (sets.into_iter())
            .filter_map(|(at, first, set, older)| {
                Some((at, first, self.pass_key(&first, &self.now(&set, &known)?), older))
            })
            .collect();
        let (held, keys) = (store.clone(), newest.iter().map(|(_, _, key, _)| *key).collect());
        let results = each_read((runtime, "records"), keys, move |key| held.result(&key)).await;
        for ((at, first, key, older), recorded) in newest.into_iter().zip(results) {
            verdicts[at] = match passed(key, recorded) {
                Some((origin, observed)) => Verdict::Passed(origin, observed),
                None => self.older(runtime, store, (first, older), &mut known).await,
            };
        }
        verdicts
    }

    /// The verdict of the first key `first` with the older path `sets` of its invocation record: the first set whose
    /// full key has the result record of a pass, else [`Verdict::Traced`].
    async fn older(
        &self,
        runtime: &rt::Context,
        store: &Store,
        (first, sets): (B3, impl Iterator<Item = PathSet>),
        known: &mut FastMap<(OsString, Look), Option<Option<B3>>>,
    ) -> Verdict {
        for set in sets {
            self.observe((runtime, store), set.paths.iter(), known).await;
            let Some(now) = self.now(&set, known) else {
                return Verdict::Traced;
            };
            let held = store.clone();
            let key = self.pass_key(&first, &now);
            if let Some((origin, observed)) = passed(key, runtime.blocking(0, move || held.result(&key)).await) {
                return Verdict::Passed(origin, observed);
            }
        }
        Verdict::Traced
    }

    /// The full key of the clean traced run of the case `first`, with the observed inputs, from its `trace` and its
    /// start `started` in ns since the Unix epoch. `Err` names why the trace keys no pass: an input changed at or after
    /// that start, or a digest does not read. A missing input that is no lookup takes the time of the nearest directory
    /// that exists, as in [`crate::engine::Cx::changed`]. With `passed`, a pass on its first attempt, it writes the
    /// result record of the key and adds its path set to the invocation record of `first`. Each other run removes the
    /// result record of the key, so no later run takes a pass of it.
    pub(super) async fn record(
        &self,
        (runtime, store, operation): (&rt::Context, &Store, &Arc<Operation>),
        (first, mut trace): (B3, trace::Trace),
        (started, micros, passed): (i64, u64, bool),
    ) -> Result<(B3, Observed), String> {
        let unread = || "subrosa could not read an input that it observed".to_owned();
        let changed = || "an input changed during its run".to_owned();
        let mut observed = Observed {
            paths: Vec::with_capacity(trace.paths.len()),
            env: self.values(&trace),
        };
        let paths = std::mem::take(&mut trace.paths);
        let mut known = FastMap::default();
        let read = paths.iter().filter(|(_, look)| !matches!(look, Look::Metadata(_)));
        self.observe((runtime, store), read, &mut known).await;
        for path in paths {
            let digest = match path.1 {
                Look::Metadata(call) => Some(trace.metadata(&path.0, call).ok_or_else(unread)?),
                _ => known.get(&path).copied().flatten().ok_or_else(unread)?,
            };
            observed.paths.push((path.0, path.1, digest));
        }
        if trace.drifted(&observed.paths).is_some() {
            return Err(changed());
        }
        // A path that changed at or after the start may hold another state than the case read. An entry that came and
        // went changed its directory. The time of a directory moves with each other entry, so a lookup keeps its own
        // stat. A search reads `PATH`. The reader of the trace compared each metadata reply with the state after the
        // run, so its path takes no time here: the directory of a path that is absent can gain an entry of another
        // process.
        let timed = |look: &Look| !matches!(look, Look::Search | Look::Metadata(_));
        let paths: Vec<(PathBuf, Look)> = (observed.paths.iter().filter(|(_, look, _)| timed(look)))
            .map(|(name, look, _)| (super::trace::path(self.root, name), *look))
            .collect();
        let late = move |(path, look): (PathBuf, Look)| {
            let stat = crate::sys::fs::metadata(&path).ok();
            let stat = match look {
                Look::Kind => stat,
                _ => stat.or_else(|| {
                    path.ancestors()
                        .skip(1)
                        .find_map(|dir| crate::sys::fs::metadata(dir).ok())
                }),
            };
            stat.is_some_and(|stat| stat.changed() >= started)
        };
        if each_read((runtime, "observed inputs"), paths, late)
            .await
            .contains(&true)
        {
            return Err(changed());
        }
        let key = self.pass_key(&first, &observed.digest());
        let (store, operation) = (store.clone(), Arc::clone(operation));
        if !passed {
            runtime.blocking(0, move || store.forget(&key)).await;
            return Ok((key, observed));
        }
        let write = move || -> io::Result<Observed> {
            let set = observed.path_set();
            let record = || Recorded {
                dir: String::new(),
                tree: B3::from_bytes([0; 32]),
                artifacts: Vec::new(),
                shared: Vec::new(),
                consumed: Vec::new(),
                runs: Vec::new(),
                observed,
                diagnostics: Vec::new(),
                found: None,
                duration: micros,
                front: 0,
                purity: Purity::Tracked.in_workspace(),
                operation: operation.id().to_owned(),
            };
            let observed = match self::passed(key, store.result(&key)) {
                Some((_, saved)) => saved,
                None => operation.record(&store, (&key, &first), record())?.0.observed,
            };
            let sets = store.sets(&first);
            operation.observe(&store, &first, (sets, set), &[])?;
            Ok(observed)
        };
        // A record that cannot be written costs one run of the case, and no reuse.
        let observed =
            (runtime.blocking(0, write).await).map_err(|error| format!("its record was not written: {error}"))?;
        Ok((key, observed))
    }
}

/// The pass of the full key `key`, with the inputs that its trace observed, when `recorded`, its result record, is that
/// of a pass: it has no output directory.
fn passed(key: B3, recorded: Option<Recorded>) -> Option<(Origin, Observed)> {
    let recorded = recorded.filter(|recorded| recorded.dir.is_empty())?;
    let time = (store::began(&recorded.operation)).and_then(|ns| u64::try_from(ns / 1_000_000_000).ok());
    let origin = Origin {
        key,
        time: time.unwrap_or_default(),
        micros: recorded.duration,
    };
    Some((origin, recorded.observed))
}

/// Each input that both traces `was` and `now` observed, with another value in each: each path in the order of `was`,
/// then each variable. An input that one trace alone observed is no difference of value: a fresh run that failed reads
/// what its failure reads, such as `RUST_BACKTRACE`. A path shows by its name, with `/` after a directory, and a
/// variable by its name.
pub(super) fn differences(was: &Observed, now: &Observed) -> Vec<String> {
    let paths: FastMap<(&OsStr, Look), Option<B3>> = (now.paths.iter())
        .map(|(name, look, digest)| ((name.as_os_str(), *look), *digest))
        .collect();
    let variables: FastMap<&str, Option<&OsStr>> = (now.env.iter())
        .map(|(name, value)| (name.as_str(), value.as_deref()))
        .collect();
    let changed = (was.paths.iter()).filter_map(|(name, look, digest)| {
        let now = paths.get(&(name.as_os_str(), *look))?;
        let name = name.to_string_lossy();
        (now != digest).then(|| match look {
            Look::Tree | Look::Entries => format!("`{name}/`"),
            Look::Search => format!("`{name}` on `PATH`"),
            _ => format!("`{name}`"),
        })
    });
    let set = (was.env.iter()).filter_map(|(name, value)| {
        let now = variables.get(name.as_str())?;
        (*now != value.as_deref()).then(|| match name.as_str() {
            ENVIRONMENT => "the environment".to_owned(),
            name => format!("the variable `{name}`"),
        })
    });
    let mut shown: Vec<String> = Vec::new();
    for text in changed.chain(set) {
        if !shown.contains(&text) {
            shown.push(text);
        }
    }
    shown
}

/// What reads the state of the paths of the cases of a run unit on a file worker: the root that names each path, and
/// the `PATH` of a search.
#[derive(Clone)]
struct Reader {
    root: PathBuf,
    dirs: OsString,
}

/// What a file worker reads of one observed path: its digest now, or the file whose content the root digests
/// ([`Inputs::observe`]). A digest of `None` is a path with nothing there.
enum State {
    Digest(Option<B3>),
    File(PathBuf, Tuple),
}

impl Reader {
    /// The state now of the path `name`, which a case observed as `look`: the file of a content, the entries of a
    /// directory with their kinds, the kind of a path, its kind, mode, and change time for `Rights`, or the first file
    /// of its name in an absolute directory of `PATH`. A path that the host does not let subrosa reach has the kind
    /// `DENIED`.
    fn state(&self, name: &OsStr, look: Look) -> io::Result<State> {
        use crate::sys::fs;

        if look == Look::Search {
            let found = (std::env::split_paths(&self.dirs).filter(|dir| dir.is_absolute()))
                .map(|dir| dir.join(name))
                .find(|candidate| fs::metadata(candidate).is_ok_and(|metadata| metadata.kind == EntryKind::File));
            return Ok(State::Digest(
                found.map(|candidate| B3::of(&native::bytes(candidate.as_os_str()))),
            ));
        }
        let path = super::trace::path(&self.root, name);
        if let Look::Metadata(call) = look {
            return Ok(State::Digest(fs::observed(&path, call)));
        }
        let kind = |metadata: &Metadata| B3::of(&kind_value(metadata.kind).to_le_bytes());
        let found = match fs::metadata(&path) {
            Ok(metadata) => Some(metadata),
            Err(error) if absent(&error) => None,
            // The queries of the kind and of the rights give these digests of a path that the host does not let
            // subrosa reach.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied && matches!(look, Look::Kind) => {
                return Ok(State::Digest(Some(B3::of(&DENIED.to_le_bytes()))));
            }
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied && matches!(look, Look::Rights) => {
                return Ok(State::Digest(Some(rights(None))));
            }
            Err(error) => return Err(error),
        };
        Ok(match (look, found) {
            (Look::Content | Look::Loader, Some(metadata)) if metadata.kind == EntryKind::File => {
                State::File(path, metadata.tuple)
            }
            (Look::Entries, Some(metadata)) if metadata.kind == EntryKind::Dir => State::Digest(Some(entries(&path)?)),
            (Look::Kind, Some(metadata)) => State::Digest(Some(kind(&metadata))),
            (Look::Rights, Some(metadata)) => State::Digest(Some(rights(Some(&metadata)))),
            _ => State::Digest(None),
        })
    }
}

/// The most records that one job of [`each_read`] reads.
const READS: usize = 64;

/// What `read` gives of each item of `items`, in order. The root reads a few while its turn lasts, and the file
/// workers read the rest at once, in jobs of at most [`READS`] items ([`rt::Context::start_batch`]). `name` names
/// the jobs in a trace.
async fn each_read<I: Send + 'static, T: Send + 'static>(
    (runtime, name): (&rt::Context, &'static str),
    items: Vec<I>,
    read: impl Fn(I) -> T + Clone + Send + 'static,
) -> Vec<T> {
    let (mut items, mut values) = (items.into_iter(), Vec::new());
    while !items.as_slice().is_empty() {
        let batch = runtime.start_batch(name, READS, &mut items, read.clone()).await;
        values.extend(batch.finish().await);
    }
    values
}

/// Writes the invocation record of the first key `first` of a case whose last traced run could not be reused, for
/// `reason`: its text is the reason, so each later run of the key runs with no trace ([`Verdict::Untraced`]).
pub(super) fn untraced(store: &Store, operation: &Operation, first: &B3, reason: &str) -> io::Result<()> {
    operation
        .observe(store, first, (Vec::new(), PathSet::default()), &[reason.to_owned()])
        .map(drop)
}

/// The digest of the entries of the directory `dir`: each name with the kind of its entry after following symlinks,
/// sorted by name, as the query of the entries of a directory gives them (`action::observed_digest`).
fn entries(dir: &Path) -> io::Result<B3> {
    let mut entries: Vec<(Vec<u8>, EntryKind)> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = crate::sys::fs::metadata(&entry.path()).map_or(EntryKind::Other, |metadata| metadata.kind);
        entries.push((native::bytes(&entry.file_name()).into_owned(), kind));
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(listing(entries))
}

/// The digest of the entries `entries` of a directory, each a name with its kind, in the order of their names.
pub(super) fn listing<N: AsRef<[u8]>>(entries: impl IntoIterator<Item = (N, EntryKind)>) -> B3 {
    let mut e = Encoder::new(Domain::Fingerprint);
    for (name, kind) in entries {
        e.bytes(name.as_ref());
        e.u8(kind as u8);
    }
    e.finish()
}

/// Whether `error` says that nothing is at a path.
fn absent(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

impl Exec<'_> {
    /// All test pass keys use the identity of their working root, including its earlier cached passes.
    pub(super) fn test_workspace(&self) -> Arc<str> {
        let id = if self.root == self.project.dir.as_ref() {
            &self.workspace
        } else {
            self.test_workspace.get_or_init(|| store::workspace(&self.root).into())
        };
        Arc::clone(id)
    }

    /// The tracer of the cases of a run unit, which the build took before its first action, with the operation whose
    /// directory holds their records. `None` when the build has no tracer. With no operation, a case runs with no
    /// trace, and the next command that writes the store reports why it cannot.
    pub(super) async fn traced_cases(&mut self, cx: &mut Cx<'_>) -> Option<Traced> {
        let trace::Tracing::Ready(Some(tracer)) = &self.tracer else {
            return None;
        };
        let tracer = Arc::clone(tracer);
        let operation = self.begun(cx).await.ok()?;
        Some(Traced {
            tracer,
            operation,
            root: self.root.clone(),
            top: self.checkout(cx).await,
            workspace: self.test_workspace(),
        })
    }
}
