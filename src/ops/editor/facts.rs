//! The compiler facts of saved code for an editor and for `sr query code`: the definition, the references and the hover
//! of a name, and the symbols of a project. They come from the results of the saved check (`evidence::collected`), so
//! no answer starts a compile. Before each answer, one engine verifies the inputs of those results again. The editor
//! keeps that engine and the decoded results between requests, and decodes only a new result.
//! In a document whose bytes differ from its saved file, the alignment of rsc maps each position to its saved name, and
//! the facts decline a name that an edit of an open document can change ([`edit`]). The type engine then gives its
//! definition and its hover ([`drafts`]). A rename gives its edit after a compiler check of it ([`rename`]).

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use rsc_analysis::LocalKind;
use rsc_syntax::{Element, Kind, NodeKind};

use super::api;
use crate::{
    diagnostic::Diagnostic,
    engine::{Engine, Failure, Query, Value, inputs::FileDigest},
    evidence::{
        self, Coverage, Known,
        collected::{self, Collected, Definition, Place, Target},
    },
    exec::Retained,
    model::{BitSet, Id, hash::FastMap},
    ops::query::{Request, machine_of},
    plan::{self, Lowered, Plan},
    project::{self, Edition, config},
    store::Store,
    sys::{fs::EntryKind, rt},
    toolchain::{Find, Lowering, Mode, Toolchain, collector, no_dist},
};

mod calls;
mod drafts;
mod edit;
mod hints;
mod impls;
mod names;
mod proof;
mod rename;
mod runs;
mod signature;
mod uses;

pub(crate) use calls::Call;
pub(crate) use hints::{Hint, Hinted};
pub(crate) use rename::Rename;
pub(crate) use runs::Run;
pub(crate) use signature::Signature;

use edit::{Change, Edit, Position, Reach};
use names::rank;

/// A symbol search gives at most this number of definitions, as rust-analyzer does.
const SYMBOLS: usize = 128;
/// The most bytes of the fields or variants that a hover shows. A longer list shows the head alone.
const FIELDS: usize = 4096;
/// A hover shows at most this number of lines of documentation.
const DOCS: usize = 256;
/// An engine with this number of computed facts starts again, as the engine of the syntax requests does.
const COMPUTED: usize = 65_536;
/// What a request asks of the name at a position.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Asked {
    /// The place of its definition.
    Definition,
    /// The definition of each type and trait that its type names, the outer one first.
    Type,
    /// Each impl of a trait or of a type, and each item that implements an item of a trait.
    Implementations,
    /// Each place that names it, and the place of its definition when `true`.
    References(bool),
    /// Each place in its file that names it, and how the code there uses it.
    Highlights,
    /// Its signature or type, and its documentation.
    Hover,
    /// Itself, as the item of a call hierarchy.
    Item,
    /// Each function, constant or static whose code names it.
    Callers,
    /// Each definition that its code calls.
    Callees,
}

/// How the code at a place uses a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    /// It names an item.
    Name,
    /// It takes the value of a local or of a field.
    Read,
    /// It gives a local or a field its value.
    Write,
}

/// An open document: its path, the number of its text among the texts of its connection, and that text.
pub(crate) type Open<'a> = (&'a Path, u64, &'a str);

/// A range of bytes of a file on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Located {
    /// The absolute path of the file.
    pub(crate) file: PathBuf,
    /// The bytes.
    pub(crate) range: Range<usize>,
    /// The line, and the column in bytes and in UTF-16 units, of the start and of the end.
    pub(crate) points: [(usize, usize, usize); 2],
}

impl Located {
    /// The place at `range` of `file`, whose text has the lines `lines`.
    fn of(file: PathBuf, range: Range<usize>, lines: &collected::File<'_>) -> Option<Self> {
        let point = |at: usize| Some(lines.point(u32::try_from(at).ok()?));
        Some(Self {
            points: [point(range.start)?, point(range.end)?],
            range,
            file,
        })
    }
}

/// A local definition that a symbol search finds.
#[derive(Debug)]
pub(crate) struct Symbol {
    pub(crate) name: String,
    /// One of the kind names of the collector.
    pub(crate) kind: &'static str,
    /// The place of its name.
    pub(crate) place: Located,
    /// The path of the module or type that holds it.
    pub(crate) container: String,
}

impl Symbol {
    /// `definition` with its name at `place`.
    fn of(definition: Definition<'_>, place: Located) -> Self {
        Self {
            name: definition.name.to_owned(),
            kind: definition.kind,
            place,
            container: (definition.path.rsplit_once("::")).map_or_else(String::new, |(parent, _)| parent.to_owned()),
        }
    }
}

/// An answer of the facts.
#[derive(Debug)]
pub(crate) enum Answer {
    /// Places, in the order of their files and starts.
    Places(Vec<Located>),
    /// The places of a name in its file, in their order.
    Highlights(Vec<(Located, Access)>),
    /// The name at the position and Markdown about it, or `None` when no name of the facts holds the position.
    Hover(Option<(Located, String)>),
    /// The definitions of a symbol search, the best match first.
    Symbols(Vec<Symbol>),
    /// The names that complete a name, in their order, and whether the list misses names.
    Completions(Vec<Completion>, bool),
    /// The items of a call hierarchy that a request asks for, in the order of their files and starts.
    Calls(Asked, Vec<Call>),
    /// The signature of the call whose arguments hold a position, or `None` when no call with a signature does.
    Signature(Option<Signature>),
    /// The inlay hints of a range, in the order of their places.
    Hints(Vec<Hint>),
    /// The root of the project, and what `sr` can run there of a document, in the order of the places.
    Runs(PathBuf, Vec<Run>),
}

impl Answer {
    /// Whether the answer has the most symbols of a search, so the facts can hold more.
    pub(crate) fn full(&self) -> bool {
        matches!(self, Self::Symbols(symbols) if symbols.len() == SYMBOLS)
    }

    /// The file of each item and place of the facts, for an answer that can name another file.
    fn files(&self) -> Vec<&Path> {
        match self {
            Self::Places(places) => places.iter().map(|place| place.file.as_path()).collect(),
            Self::Hover(hover) => hover.iter().map(|(place, _)| place.file.as_path()).collect(),
            Self::Symbols(symbols) => symbols.iter().map(|symbol| symbol.place.file.as_path()).collect(),
            Self::Calls(_, calls) => calls.iter().map(|call| call.symbol.place.file.as_path()).collect(),
            Self::Highlights(_) | Self::Completions(..) | Self::Signature(_) | Self::Hints(_) | Self::Runs(..) => {
                Vec::new()
            }
        }
    }
}

/// A name that completes a name.
#[derive(Debug)]
pub(crate) struct Completion {
    pub(crate) name: String,
    /// The name is a keyword, so the text needs `r#` before it.
    pub(crate) raw: bool,
    /// One of the kind names of the collector, or `local`, `builtin` or `keyword`.
    pub(crate) kind: &'static str,
    /// The path of the definition that the name names, the type of a local, or empty.
    pub(crate) detail: String,
    /// The import that brings the name into scope.
    pub(crate) import: Option<Import>,
}

/// The import of an item: its path, and each insertion that adds it to the open text, in the order of their places. A
/// place is a line with the column in bytes and in UTF-16 units.
#[derive(Debug)]
pub(crate) struct Import {
    pub(crate) path: String,
    pub(crate) edits: Vec<((usize, usize, usize), String)>,
}

/// The missing public names of one plan. A later save can use the same files.
pub(crate) struct Names {
    jobs: Vec<(usize, api::Job)>,
    compilers: Vec<(Value<Toolchain>, Option<PathBuf>)>,
}

impl Names {
    /// Each directory identifies the collector and the exact metadata that it reads.
    pub(crate) async fn collect(self, runtime: &rt::Context, env: &FastMap<String, String>) -> BTreeSet<PathBuf> {
        let dirs = self.jobs.iter().map(|(_, job)| job.dir().to_owned()).collect();
        let jobs = self.jobs.into_iter().filter_map(|(compiler, job)| {
            let (toolchain, collector) = &self.compilers[compiler];
            Some(((&*toolchain.rustc, collector.as_deref()?), job))
        });
        api::run(runtime, env, jobs).await;
        dirs
    }
}

/// The facts of the saved check of one project, and the engine that verifies their inputs.
pub(crate) struct Facts {
    engine: Engine,
    /// The configuration file. The engine holds its settings, so a change of it starts a new engine.
    config: Option<PathBuf>,
    store: PathBuf,
    /// The root, as the request names it.
    root: PathBuf,
    /// The directory of the file and the directories of the open documents, which select the plan.
    plan: (PathBuf, Vec<PathBuf>),
    /// The packages that [`Self::widen`] added to the plan, until a saved file changes, a check ends, or a document opens
    /// or closes. Each one has here each member that can name its items.
    wide: Vec<PathBuf>,
    /// A unit that the open documents need has no result, so only a check can give the facts of a file that has none. A
    /// unit of `wide` does not count.
    waiting: bool,
    known: Vec<Known>,
    /// Whether each unit of `known` is of a member, so a complete check gives its facts.
    members: Vec<bool>,
    /// Each file of the facts that this host has, by its absolute path, with each result that holds it and the index of
    /// the file there. A place in another file is no answer.
    files: BTreeMap<PathBuf, Vec<(usize, u32)>>,
    /// The tree in the store of each package of the store or of git, by the `<name>-<version>` that rustc gives its files.
    /// Two trees with one such name give `None`, so no answer names a file of the wrong tree.
    packages: BTreeMap<String, Option<PathBuf>>,
    /// The public names from the compiler, by file. A field or method rename can add libraries to this set.
    api: Decoded,
    /// The crates that each unit of the plan can name: each extern name with its library, then each crate of the sysroot.
    externs: Externs,
    /// Each compile of public names whose file the store lacks, with the index of its compiler.
    jobs: Vec<(usize, api::Job)>,
    /// The toolchain of each compiler of the plan, and the fact collector that its checks load, while the store holds it.
    compilers: Vec<(Value<Toolchain>, Option<PathBuf>)>,
    /// The index in `compilers` of the compiler of the package of `plan`.
    own: usize,
    /// A saved check ended, so a unit can have a new result in the store.
    checked: bool,
    /// The directory and the edition of each package of the project.
    editions: Vec<(PathBuf, Edition)>,
    /// The key of the results of `known`, while no later revision can change them.
    key: Option<<Retained as Query>::Key>,
    /// The charge of the decoded facts to the buffers of the runtime.
    charge: rt::Reservation,
    /// What the edits of each open document of `files` can change in the other documents, with the number of its text.
    /// The engine verifies the saved file of each one, so they hold until the next read of the results. They hold at
    /// most the names of the open documents of one connection.
    reach: BTreeMap<PathBuf, (u64, Reach)>,
    /// All inputs of the crates that compile the last queried file. A new plan invalidates the unit IDs.
    inputs: Option<(PathBuf, BitSet<plan::Unit>)>,
    /// Removed names depend on the complete set of definitions in this plan.
    removed: Option<names::Removed>,
    /// The type engine for the open text.
    thread: Option<drafts::Thread>,
    /// The answer to [`Facts::ahead`], which [`Facts::complete`] takes.
    ahead: Option<tokio::sync::oneshot::Receiver<names::Listed>>,
}

/// The answer when no name holds the position.
fn empty(asked: Asked) -> Answer {
    match asked {
        Asked::Hover => Answer::Hover(None),
        Asked::Definition | Asked::Type | Asked::Implementations | Asked::References(_) => Answer::Places(Vec::new()),
        Asked::Highlights => Answer::Highlights(Vec::new()),
        Asked::Item | Asked::Callers | Asked::Callees => Answer::Calls(asked, Vec::new()),
    }
}

/// `places` in the order of their files and starts, each one time: the lib and the test compile of a crate give each one.
fn ordered(mut places: Vec<Located>) -> Vec<Located> {
    places.sort_by(|a, b| (&a.file, a.range.start, a.range.end).cmp(&(&b.file, b.range.start, b.range.end)));
    places.dedup();
    places
}

/// `marks` in the order of their places in `text`, each one time. A read before an assignment operator is a write.
fn highlighted(text: &str, mut marks: Vec<(Located, Access)>) -> Answer {
    const OPERATORS: [&str; 11] = ["", "+", "-", "*", "/", "%", "&", "|", "^", "<<", ">>"];
    for (place, used) in &mut marks {
        let after = text.get(place.range.end..).unwrap_or_default().trim_start();
        let value = (OPERATORS.iter()).find_map(|operator| after.strip_prefix(operator)?.strip_prefix('='));
        if *used == Access::Read && value.is_some_and(|value| !value.starts_with(['=', '>'])) {
            *used = Access::Write;
        }
    }
    marks.sort_by_key(|(place, _)| place.range.start);
    marks.dedup_by(|(a, _), (b, _)| a == b);
    Answer::Highlights(marks)
}

/// The text of the document `file` of `open`.
fn opened<'a>(open: &[Open<'a>], file: &Path) -> &'a str {
    (open.iter())
        .find(|(path, ..)| *path == file)
        .map_or("", |&(.., text)| text)
}

/// A document borrows the open revision or retains the charged read for the life of the answer.
pub(crate) enum Text<'a> {
    Open(&'a str),
    Saved(rt::Bytes),
}

impl Text<'_> {
    pub(crate) fn utf8(&self) -> Option<&str> {
        match self {
            Self::Open(text) => Some(text),
            Self::Saved(bytes) => str::from_utf8(bytes).ok(),
        }
    }
}

pub(crate) async fn text<'a>(runtime: &rt::Context, open: &[Open<'a>], file: &Path) -> Option<Text<'a>> {
    if let Some(&(.., text)) = open.iter().find(|(path, ..)| *path == file) {
        return Some(Text::Open(text));
    }
    Some(Text::Saved(runtime.read(file.to_owned()).await.1.ok()?.1?))
}

/// SR5001 for a machine with no store.
pub(super) fn storeless() -> Diagnostic {
    Diagnostic::error("SR5001", "no store is configured, so nothing can read compiler facts")
        .help("set the `store` key to a directory, or remove its empty value")
}

fn declined(reason: &str) -> Diagnostic {
    Diagnostic::error("SR8302", reason)
}

/// `failure` of a read in the project at `root`. With no lock there, or with no toolchain in the store, no check ran: a
/// read has no dist, because it installs nothing.
async fn unchecked(runtime: &rt::Context, root: &Path, failure: Failure) -> Failure {
    let lock = root.join(crate::LOCK);
    match runtime.blocking(0, move || lock.exists()).await && failure != [no_dist()] {
        true => failure,
        false => vec![declined("no current check result holds this file").help("save the file, or run `sr check`")],
    }
}

impl Facts {
    /// The facts for `file`, with the directories `others` of the open documents of an editor, from the results of the
    /// plan of their saved check ([`super::saved`]). The engine of `held` verifies its inputs again, and each result
    /// that it decoded serves again. It reads the store again only after a saved check, for the plan of other packages,
    /// or for a file that no result holds while a unit has no result. No read starts a compile, a download or a write
    /// of a lock.
    ///
    /// # Errors
    ///
    /// SR5001 without a store, SR8302 when the decoded facts exceed the buffers of the runtime, and the errors of the
    /// project and of its plan.
    pub(crate) async fn read(
        held: &mut Option<Self>,
        runtime: &rt::Context,
        request: &Request<'_>,
        (file, others): (&Path, &[PathBuf]),
    ) -> Result<Self, Failure> {
        let start = (file.parent()).ok_or_else(|| vec![Diagnostic::error("SR0004", "give a Rust file path")])?;
        let plan = (start.to_owned(), others.to_vec());
        let mut facts = match held.as_mut() {
            Some(facts) if facts.engine.work().computed.len() < COMPUTED => {
                // Keep the last complete plan during metadata reads. Take it before verification can change a record.
                let check = facts.engine.recheck(runtime, false).await;
                let mut facts = held.take().expect("the checked facts are still present");
                // Only a check can give a result to a unit that has none. A unit with a result gives no new file
                // while its inputs hold.
                let held = facts.files.contains_key(file) || !facts.waiting;
                match facts.engine.moved(runtime, check).await? {
                    None if facts.plan == plan && !facts.checked && held => return Ok(facts),
                    // Only a check gives a unit a new result, so the revision of the reads plans other documents.
                    None if !facts.checked && held => facts,
                    None => {
                        facts.engine.next_revision();
                        Self { key: None, ..facts }
                    }
                    Some(path) if Some(&path) != facts.config.as_ref() => Self { key: None, ..facts },
                    Some(_) => Self::open(runtime, request, Some(facts)).await?,
                }
            }
            _ => Self::open(runtime, request, held.take()).await?,
        };
        if facts.key.is_none() || facts.plan.1 != others {
            facts.wide.clear();
        }
        facts.plan = plan;
        facts.planned(runtime, false).await?;
        Ok(facts)
    }

    /// Adds the package of `file` to the plan, and each member that can name its items. The results of a member that no
    /// check covered since its last change stay out.
    ///
    /// # Errors
    ///
    /// Those of [`Self::read`].
    async fn widen(&mut self, runtime: &rt::Context, file: &Path, proof: bool) -> Result<(), Failure> {
        let package = self.package(file).filter(|_| !file.starts_with(&self.store));
        let new = package
            .filter(|(dir, _)| !self.wide.contains(dir))
            .map(|(dir, _)| dir.clone());
        let Some((dir, root)) = new.zip(self.key.as_ref().map(|key| key.0.clone())) else {
            return if proof {
                self.planned(runtime, true).await
            } else {
                Ok(())
            };
        };
        let mut new = super::dependents(runtime, &mut self.engine, &root, &dir).await?;
        new.retain(|dir| !self.wide.contains(dir));
        self.wide.push(dir);
        self.wide.append(&mut new);
        // The saved files are the same, so the changes of the open documents hold.
        let reach = std::mem::take(&mut self.reach);
        self.planned(runtime, proof).await?;
        self.reach = reach;
        Ok(())
    }

    /// [`Self::widen`] for an answer. A plan that fails, such as one whose facts exceed the memory of the editor, leaves
    /// that of the open documents.
    async fn reaching(&mut self, runtime: &rt::Context, file: &Path) -> Result<(), Diagnostic> {
        if self.widen(runtime, file, false).await.is_err() {
            self.wide.clear();
            let narrow = self.planned(runtime, false).await;
            narrow.map_err(|errors| (errors.into_iter().next()).unwrap_or_else(|| declined("the plan failed")))?;
        }
        Ok(())
    }

    /// Reads the results of a new plan. Only the proof of a rename needs compiler names for immutable dependencies.
    ///
    /// # Errors
    ///
    /// Those of [`Self::read`].
    async fn planned(&mut self, runtime: &rt::Context, proof: bool) -> Result<(), Failure> {
        let root = project::find(runtime, &mut self.engine, &self.plan.0).await?;
        let (start, others) = (&self.plan.0, [self.plan.1.as_slice(), &self.wide].concat());
        let (planned, dir, editions) = match super::request(runtime, &mut self.engine, &root, start, &others).await {
            Ok(planned) => planned,
            Err(failure) => return Err(unchecked(runtime, &root.dir, failure).await),
        };
        self.editions = editions;
        let key = ((*root).clone(), planned, (Mode::Check, self.store.clone(), true));
        // After a failure below, these facts are those of no plan.
        let held = self.key.take();
        let records = match self.engine.get::<Retained>(runtime, &key).await {
            Ok(records) => records,
            Err(failure) => return Err(unchecked(runtime, &root.dir, failure).await),
        };
        // The query of the records planned and lowered the request, so these reads compute nothing.
        let units = self
            .engine
            .get::<Plan>(runtime, &Plan::key(&key.0, &key.1, Mode::Check))
            .await?;
        let lowering = (self.engine)
            .get::<Lowered>(runtime, &(key.0.clone(), key.1.clone(), Mode::Check))
            .await?;
        {
            let names = self.engine.names().read();
            let mut roots = units.roots.iter().map(|root| &units.units[root.index()]);
            let own = roots.find(|unit| Path::new(names.text(unit.dir)) == dir);
            self.own = own.map_or(0, |unit| lowering.compiler_at(unit));
        }
        let deferred = || {
            self.externs
                .iter()
                .flatten()
                .any(|(_, source)| matches!(source, Library::Record))
        };
        if held.as_ref() == Some(&key) && !(proof && deferred()) {
            self.key = held;
            return Ok(());
        }
        let records = (*records).clone();
        self.packages = packages((&units, &lowering), &self.engine.names().read(), &self.store);
        let (store, held) = (Store::new(self.store.clone()), std::mem::take(&mut self.known));
        self.known = runtime
            .blocking(0, move || Retained::facts(&store, records, Some(&held)))
            .await;
        if self.wide.is_empty() {
            self.waiting = self.known.iter().any(|known| known.record.producer.is_none());
        }
        let linked = Linked::of(&units, &lowering, &self.engine.names().read(), proof);
        self.members.clone_from(&linked.members);
        let producers: Vec<_> = (self.known.iter())
            .map(|known| known.record.producer.as_ref().map(|producer| producer.action))
            .collect();
        let (store, held) = (Store::new(self.store.clone()), std::mem::take(&mut self.api));
        self.compilers.clear();
        for compiler in &lowering.compilers {
            // The query of the records found this toolchain.
            let toolchain = self.engine.get::<Find>(runtime, &compiler.selection).await?;
            let library = compiler.collector.map(|key| store.toolchains(&collected::file(&key)));
            self.compilers.push((toolchain, library));
        }
        let collectors: Vec<_> = lowering.compilers.iter().map(|compiler| compiler.collector).collect();
        (self.externs, self.api, self.jobs) = runtime
            .blocking(0, move || public(&store, &collectors, (&linked, &producers), held))
            .await;
        self.root = root.dir.to_path_buf();
        self.files.clear();
        self.reach.clear();
        self.inputs = None;
        self.removed = None;
        if let Some(thread) = &mut self.thread {
            thread.unit = None;
        }
        for (unit, known) in self.known.iter().enumerate() {
            let Some(collected) = known.collected() else { continue };
            for (index, file) in (0..).zip(collected.files()) {
                (self
                    .files
                    .entry(path(&self.root, &self.packages, file.name))
                    .or_default())
                .push((unit, index));
            }
        }
        let mut paths = self.files.keys().cloned().collect::<Vec<_>>().into_iter();
        loop {
            let stats = runtime.metadata_many(&mut paths).await;
            if stats.is_empty() {
                break;
            }
            for (path, stat) in stats {
                if !stat.is_ok_and(|stat| stat.kind == EntryKind::File) {
                    self.files.remove(&path);
                }
            }
        }
        let bytes = (self.collected().chain(self.api.values().map(|api| &**api)))
            .map(Collected::private)
            .sum();
        (self.charge.resize(bytes))
            .map_err(|_| vec![declined("the compiler facts exceed the memory of the editor")])?;
        (self.checked, self.key) = (false, Some(key));
        Ok(())
    }

    /// A new engine with the settings of `request`, and the decoded results and the type engine of `held`.
    async fn open(runtime: &rt::Context, request: &Request<'_>, held: Option<Self>) -> Result<Self, Failure> {
        let (known, thread) = held.map(|facts| (facts.known, facts.thread)).unwrap_or_default();
        let mut engine = Engine::new(runtime, request.env.without_tokens());
        let config = config::file(&request.env.vars);
        if let Some(settings) = &config {
            engine.get::<FileDigest>(runtime, settings).await?;
        }
        let mut machine = machine_of(runtime, request).await?;
        let store = machine.store.clone().ok_or_else(|| vec![storeless()])?;
        engine.share(store.clone());
        // A read of facts installs no toolchain and writes no lock.
        machine.settings.retain(|setting| setting.key != "dist");
        machine.lend(&mut engine, request.env);
        engine.lend(crate::resolve::Report {
            locked: Some("--locked"),
            now: crate::resolve::instant(),
            ..crate::resolve::Report::default()
        });
        let charge = (runtime.buffers().reserve(0)).map_err(|error| vec![declined(&error.to_string())])?;
        Ok(Self {
            engine,
            config,
            store,
            root: PathBuf::new(),
            plan: (PathBuf::new(), Vec::new()),
            wide: Vec::new(),
            waiting: false,
            known,
            members: Vec::new(),
            files: BTreeMap::new(),
            packages: BTreeMap::new(),
            api: BTreeMap::new(),
            externs: Vec::new(),
            jobs: Vec::new(),
            compilers: Vec::new(),
            own: 0,
            checked: false,
            editions: Vec::new(),
            key: None,
            charge,
            reach: BTreeMap::new(),
            inputs: None,
            removed: None,
            thread,
            ahead: None,
        })
    }

    /// The work that a save can run beside later checks, or that a rename needs before its proof.
    pub(crate) fn missing_names(&self) -> Option<Names> {
        (!self.jobs.is_empty()).then(|| Names {
            jobs: self.jobs.clone(),
            compilers: self.compilers.clone(),
        })
    }

    /// Keep only the results that the current plan still needs. A file that exceeds the buffers stays out.
    pub(crate) async fn publish(&mut self, runtime: &rt::Context, file: &Path, ready: &BTreeSet<PathBuf>) {
        if !ready.is_empty() {
            let dirs: Vec<_> = self
                .jobs
                .extract_if(.., |(_, job)| ready.contains(job.dir()))
                .map(|(_, job)| job.dir().to_owned())
                .collect();
            let read = move || {
                let opened = (dirs.into_iter()).filter_map(|dir| Some((Arc::new(api::open(&dir)?), dir)));
                opened.collect::<Vec<_>>()
            };
            for (names, dir) in runtime.blocking(0, read).await {
                let bytes = names.private();
                if bytes == 0 || self.charge.grow(bytes).is_ok() {
                    self.api.insert(dir, names);
                }
            }
        }
        if self.jobs.is_empty() {
            self.thread(runtime, file, false).await;
        }
    }

    /// The toolchain of the package of the file, when its checks load no fact collector and [`super::collect`] can give
    /// it.
    pub(crate) fn lacking(&self) -> Option<&Value<Toolchain>> {
        let (toolchain, library) = self.compilers.get(self.own)?;
        (library.is_none() && collector::supports(&toolchain.release)).then_some(toolchain)
    }

    /// Takes the end of a saved check: the next read takes the results of the store again.
    pub(crate) fn checked(&mut self) {
        self.checked = true;
    }

    /// Whether a result is of a check that failed, so the items of the project are partial.
    fn partial(&self) -> bool {
        (self.known.iter()).any(|known| known.coverage(evidence::Kind::Items) == Coverage::Partial)
    }

    /// The packages of the plan, by name, and whether the project has no other package. No answer reads another one.
    pub(crate) fn searched(&self) -> (Vec<String>, bool) {
        let members = (self.known.iter().zip(&self.members)).filter(|(_, member)| **member);
        let read: BTreeSet<&String> = members.map(|(known, _)| &known.record.package).collect();
        let whole = read.len() == self.editions.len();
        (read.into_iter().cloned().collect(), whole)
    }

    /// The units that `answer`, for a request about `file`, needs as its evidence: each unit that holds the file or a
    /// file of the answer, and each unit of a member that lacks complete items, which can hold more.
    pub(crate) fn sources(&self, file: &Path, answer: &Answer) -> impl Iterator<Item = &Known> {
        let files = answer.files().into_iter().chain([file]);
        let holders: BTreeSet<usize> = (files.filter_map(|file| self.files.get(file)).flatten())
            .map(|&(unit, _)| unit)
            .collect();
        (self.known.iter().zip(&self.members).enumerate())
            .filter(move |&(unit, (known, member))| {
                holders.contains(&unit) || *member && known.coverage(evidence::Kind::Items) != Coverage::Complete
            })
            .map(|(_, (known, _))| known)
    }

    /// The facts of each result.
    fn collected(&self) -> impl Iterator<Item = &Collected> {
        self.known.iter().filter_map(|known| Some(&**known.collected()?))
    }

    fn located(&self, collected: &Collected, place: Place) -> Located {
        let file = collected.files().at(place.file);
        Located {
            file: path(&self.root, &self.packages, file.name),
            range: place.start as usize..place.end as usize,
            points: [file.point(place.start), file.point(place.end)],
        }
    }

    /// The complete token at a library offset. A replacement can keep the old name as a prefix.
    fn library_token(&self, file: &Path, text: &str, at: usize) -> Option<Range<usize>> {
        let edition = project::syntax(self.edition(file));
        let token = rsc_syntax::lex(text.as_bytes(), edition).find(|token| token.range.end > at)?;
        (token.range.start == at).then_some(token.range)
    }

    /// The current location of a compiler definition. A store sweep can remove a source after the plan indexed it.
    async fn definition_place(&self, runtime: &rt::Context, collected: &Collected, index: u32) -> Option<Located> {
        let (holder, definition) = self.best(collected, collected.definitions().at(index));
        let place = self.located(holder, definition.name_place?);
        if place.file.starts_with(&self.store) {
            let saved = text(runtime, &[], &place.file).await?;
            let source = saved.utf8()?;
            let range = self.library_token(&place.file, source, place.range.start)?;
            if source.get(range.clone())?.trim_start_matches("r#") != definition.name {
                return None;
            }
            return Located::of(place.file, range, &collected::File::of(source)?);
        }
        if !self.files.contains_key(&place.file) {
            // A member can use a type whose name never occurs in its sources.
            let stat = runtime.metadata(place.file.clone()).await.1.ok()?;
            if stat.kind != EntryKind::File {
                return None;
            }
        }
        Some(place)
    }

    /// The answer of `asked` for the name that holds byte `at` of `file`, among the documents `open`: that of the facts
    /// ([`Self::proved`]). The type engine gives a definition and a hover that the facts do not have ([`drafts`]).
    ///
    /// # Errors
    ///
    /// Those of [`Self::proved`], for a name that the type engine does not know.
    pub(crate) async fn answer(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, at): (&Path, usize),
        asked: Asked,
    ) -> Result<Answer, Diagnostic> {
        let answer = self.proved(runtime, open, (file, at), asked).await;
        let lacks = match (asked, &answer) {
            (Asked::Definition, Ok(Answer::Places(places))) => places.is_empty(),
            (Asked::Hover, Ok(Answer::Hover(hover))) => hover.is_none(),
            (Asked::Definition | Asked::Hover, Err(_)) => true,
            _ => false,
        };
        let named = match lacks {
            true => self.named(runtime, open, (file, at), asked).await,
            false => None,
        };
        named.map_or(answer, Ok)
    }

    /// The answer of the facts to `asked` for the name that holds byte `at` of `file`, among the documents `open`. An edit
    /// inside one function body keeps each answer outside that body, and rsc answers the local names of that function
    /// ([`Edit`]). References, implementations and callers come from each member that can name the item.
    ///
    /// # Errors
    ///
    /// SR8302 declines a name that an edit of an open document can change, and a file that no current result holds.
    async fn proved(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, at): (&Path, usize),
        asked: Asked,
    ) -> Result<Answer, Diagnostic> {
        // The item of a call hierarchy can be in a package that no open document needs.
        if !self.files.contains_key(file) && open.iter().all(|&(path, ..)| path != file) {
            self.reaching(runtime, file).await?;
        }
        let text = opened(open, file);
        if matches!(asked, Asked::Type) {
            return Ok(Answer::Places(
                self.type_definitions(runtime, open, (file, text), at).await?,
            ));
        }
        let mut changes = Changes::new();
        let position = self.position(runtime, open, (file, at), asked, &mut changes).await?;
        let edit = edit_of(&changes, file);
        let (at, inside) = match (position, edit) {
            (Position::Saved { at, inside }, _) => (at, inside),
            (Position::Local { function, local }, Some(edit)) => {
                let edited = (file, text, edit);
                let answer = self.local(runtime, edited, (function, local), at, asked, (open, &changes));
                return answer.await;
            }
            (Position::Local { .. } | Position::Nothing, _) => return Ok(empty(asked)),
        };
        if matches!(asked, Asked::References(_) | Asked::Implementations | Asked::Callers)
            && let Some(definition) = self.defining(file, at)
        {
            self.reaching(runtime, &definition).await?;
        }
        // The hover shows the text of an item in its open document.
        if matches!(asked, Asked::Hover) {
            self.drafts(runtime, open, &mut changes).await;
        }
        let answer = (self.saved(runtime, (file, text, at), asked, inside, (open, &changes))).await?;
        Ok(self.edited(runtime, open, changes, answer).await)
    }

    /// The file that defines the item whose name holds byte `at` of the saved `file`. A local and a generic parameter
    /// have none, because no other item can name them.
    fn defining(&self, file: &Path, at: usize) -> Option<PathBuf> {
        let found = self.found(file, u32::try_from(at).ok()?, false);
        let &(collected, _, Target::Definition(index)) = found.first()? else {
            return None;
        };
        let (holder, definition) = self.best(collected, collected.definitions().at(index));
        let place = definition
            .name_place
            .filter(|_| !definition.kind.ends_with("-parameter"))?;
        Some(self.located(holder, place).file)
    }

    /// Gives `changes` the change of `file` and of each document of `open` with a new text, so [`Self::others`] knows
    /// what the edits of each document can change.
    async fn refresh(&mut self, runtime: &rt::Context, open: &[Open<'_>], file: &Path, changes: &mut Changes) {
        (self.reach).retain(|path, _| open.iter().any(|&(held, ..)| held == path));
        let new: Vec<&Path> = (open.iter())
            .filter(|(path, number, _)| self.reach.get(*path).is_none_or(|(held, _)| held != number))
            .map(|&(path, ..)| path)
            .chain([file])
            .collect();
        self.changes(runtime, open, &new, changes).await;
        // The saved results already needed this plan. If it is unavailable, keep every edit in scope.
        if self.inputs.as_ref().is_none_or(|(path, _)| path != file)
            && self
                .reach
                .iter()
                .any(|(path, (_, reach))| path != file && !matches!(reach, Reach::Same | Reach::Bodies))
            && let Some((root, request, _)) = &self.key
            && let Ok(plan) = self
                .engine
                .get::<Plan>(runtime, &Plan::key(root, request, Mode::Check))
                .await
        {
            let inputs = plan.needed(self.owners(file).filter_map(Id::from_index));
            self.inputs = Some((file.to_owned(), inputs));
        }
    }

    /// How the name that holds byte `at` of `file` answers, among the documents `open`. Gives `changes` the changes of
    /// [`Self::refresh`].
    ///
    /// # Errors
    ///
    /// SR8302 for a name that an edit of an open document can change.
    async fn position(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, at): (&Path, usize),
        asked: Asked,
        changes: &mut Changes,
    ) -> Result<Position, Diagnostic> {
        self.refresh(runtime, open, file, changes).await;
        let text = opened(open, file);
        let position = match changes.get(file) {
            None | Some(Change::Same) => Position::Saved { at, inside: false },
            Some(Change::Edited(edit)) => edit.request(text, at)?,
            Some(Change::Other(reason)) => return Err(declined(reason).help("save it, then ask again")),
        };
        let outside = |reach: &Reach| !matches!(reach, Reach::Same | Reach::Bodies);
        if (self.reach.iter()).any(|(path, (_, reach))| path != file && outside(reach)) {
            let (name, dotted) = edit::named(text, at, project::syntax(self.edition(file))).unzip();
            let path = segments(text, at);
            let names: Vec<&[u8]> = (name.into_iter())
                .chain(path.iter().map(|segment| segment.as_bytes()))
                .collect();
            self.others((file, text), asked, dotted == Some(true), &names)?;
        }
        Ok(position)
    }

    /// The other open documents whose edits can change a name of `file`, whose open text is `text`: a name with a spelling
    /// of `names`, and with `typed` each name that can take its meaning from a type.
    fn changing(
        &self,
        (file, text): (&Path, &str),
        asked: Asked,
        typed: bool,
        names: &[&[u8]],
    ) -> impl Iterator<Item = &Path> {
        let edition = project::syntax(self.edition(file));
        let holds = move |added: &BTreeSet<Vec<u8>>| {
            rsc_syntax::lex(text.as_bytes(), edition)
                .any(|token| (text.as_bytes().get(token.range)).is_some_and(|word| added.contains(word)))
        };
        let reaches = move |reach: &Reach| match reach {
            Reach::Same | Reach::Bodies => false,
            Reach::Added(added) => names.iter().any(|name| added.contains(*name)) || typed && holds(added),
            Reach::Names(changed) => typed || names.iter().any(|name| changed.contains(*name)),
            Reach::All => true,
        };
        // A consumer cannot change the definition or type in a library. It can change references and callers.
        // Missing evidence for either file keeps the edit in scope.
        let inputs = self.inputs.as_ref().filter(|(path, inputs)| {
            matches!(
                asked,
                Asked::Definition | Asked::Type | Asked::Hover | Asked::Highlights
            ) && path == file
                && !inputs.is_empty()
        });
        let relevant = move |path: &Path| {
            let Some((_, inputs)) = inputs else { return true };
            self.files.get(path).is_none_or(|holders| {
                holders
                    .iter()
                    .any(|&(unit, _)| Id::from_index(unit).is_none_or(|id| inputs.contains(id)))
            })
        };
        let others =
            (self.reach.iter()).filter(move |(path, (_, reach))| *path != file && relevant(path) && reaches(reach));
        others.map(|(path, _)| path.as_path())
    }

    /// Declines a name of `document` that the edits of another open document can change ([`Self::changing`]).
    fn others(&self, document: (&Path, &str), asked: Asked, typed: bool, names: &[&[u8]]) -> Result<(), Diagnostic> {
        match self.changing(document, asked, typed, names).next() {
            Some(path) => {
                let shown = path.strip_prefix(&self.root).unwrap_or(path).display();
                Err(declined(&format!("an edit of {shown} can change this name"))
                    .help("save that document, then ask again"))
            }
            None => Ok(()),
        }
    }

    /// The answer of `asked` from the facts, for the name at byte `at` of the saved `file` with the open text `text`, in
    /// the saved files, with the checks of [`Self::target`]. `drafts` holds the open documents with their changes.
    async fn saved(
        &self,
        runtime: &rt::Context,
        (file, text, at): (&Path, &str, usize),
        asked: Asked,
        inside: bool,
        drafts: (&[Open<'_>], &Changes),
    ) -> Result<Answer, Diagnostic> {
        let edit = edit_of(drafts.1, file);
        let found = self.target((file, text, at), asked, inside, edit)?;
        let Some(&(collected, place, target)) = found.first() else {
            return Ok(empty(asked));
        };
        let mut answer = match (asked, target) {
            (Asked::Type, _) => empty(asked),
            (Asked::Hover, _) => Answer::Hover(Some((
                self.located(collected, place),
                self.hover(runtime, drafts, collected, target).await?,
            ))),
            (Asked::Definition, Target::Binding(binding)) => {
                Answer::Places(vec![self.located(collected, collected.bindings().at(binding).place)])
            }
            (Asked::Definition, Target::Definition(index)) => {
                let place = self.definition_place(runtime, collected, index).await;
                Answer::Places(place.into_iter().collect())
            }
            (Asked::References(declaration), _) => Answer::Places(self.references(&found, declaration)),
            (Asked::Highlights, _) => {
                let marks = self.marks(&found).into_iter();
                let marks = marks.filter_map(|(place, used)| Some((placed(drafts.1, place)?, used)));
                highlighted(text, marks.collect())
            }
            (Asked::Implementations, Target::Definition(index)) => {
                Answer::Places(self.implementations(runtime, collected, index).await)
            }
            (Asked::Implementations | Asked::Item | Asked::Callers | Asked::Callees, Target::Binding(_)) => {
                empty(asked)
            }
            (Asked::Item | Asked::Callers | Asked::Callees, Target::Definition(index)) => {
                Answer::Calls(asked, self.calls(collected, index, asked))
            }
        };
        if let Answer::Places(places) = &mut answer {
            places.retain(|place| self.files.contains_key(&place.file));
        }
        Ok(answer)
    }

    /// What the name at byte `at` of the saved `file` names, for the request `asked`: each result that holds the file,
    /// with the place and the target of that name there. A local of the facts declines `inside` an edited function, where
    /// rsc has no local for it. `edit` of the open `text` and the edits of the other open documents decline a target that
    /// they can change.
    fn target(
        &self,
        (file, text, at): (&Path, &str, usize),
        asked: Asked,
        inside: bool,
        edit: Option<&Edit>,
    ) -> Result<Vec<(&Collected, Place, Target)>, Diagnostic> {
        let at = u32::try_from(at).map_err(|_| declined("the file is larger than its facts"))?;
        // The type of a local is part of its hover.
        let hover = matches!(asked, Asked::Hover | Asked::Type);
        // The code of an item of the impl of a trait is its own. Each other request asks for the item of the trait.
        let own = hover || matches!(asked, Asked::Item | Asked::Callees);
        let found = self.found(file, at, own);
        if !self.files.contains_key(file) {
            // A failed check gives no result to a unit that needs it.
            let blocked = |known: &Known| known.record.missing.as_deref() == Some("dependency");
            return Err(if self.partial() && self.known.iter().any(blocked) {
                declined("a crate that this file needs has errors, so no check covers this file")
                    .help("fix those errors, then save")
            } else {
                self.factless()
            });
        }
        let Some(&(collected, _, target)) = found.first() else {
            return Ok(found);
        };
        if inside && matches!(target, Target::Binding(_)) {
            return Err(
                declined("this local name has no scope in the edited function").help("save the file, then ask again")
            );
        }
        if let Some(edit) = edit {
            match target {
                Target::Binding(_) => edit.target(None, true, hover)?,
                Target::Definition(index) => {
                    edit.target(Some(collected.definitions().at(index).name), false, hover)?;
                }
            }
        }
        // A signature of another open document can change the type of a local.
        let name = match target {
            Target::Binding(_) => None,
            Target::Definition(index) => Some(collected.definitions().at(index).name.as_bytes()),
        };
        self.others((file, text), asked, hover && name.is_none(), name.as_slice())?;
        Ok(found)
    }

    /// Each result that holds `file`, with the name at byte `at` in it and the target of that name ([`Collected::at`]).
    fn found(&self, file: &Path, at: u32, own: bool) -> Vec<(&Collected, Place, Target)> {
        let holders = self.files.get(file).map_or(&[][..], Vec::as_slice);
        (holders.iter())
            .filter_map(|&(unit, index)| {
                let collected = &**self.known.get(unit)?.collected()?;
                let (place, target) = collected.at(index, at, own)?;
                Some((collected, place, target))
            })
            .collect()
    }

    /// Why no facts hold a file. No check of a compiler before Rust 1.100 gives them.
    fn factless(&self) -> Diagnostic {
        match self.compilers.get(self.own) {
            Some((toolchain, _)) if !collector::supports(&toolchain.release) => declined(&format!(
                "compiler facts need rustc 1.100 or later, and this package uses {}",
                toolchain.release
            )),
            _ if self.waiting => {
                declined("no current check result holds this file").help("save the file, or run `sr check`")
            }
            Some((_, None)) => {
                declined("the store has no fact collector for this toolchain").help("save the file, and `sr` builds it")
            }
            _ => declined("the check of this file gave no compiler facts"),
        }
    }

    /// The answer of `asked` for local number `local` of the edited function of `file`, whose name holds byte `at` of
    /// the edited text. A generic parameter is in the signature, before the change, so the facts give its hover.
    async fn local(
        &mut self,
        runtime: &rt::Context,
        (file, text, edit): (&Path, &str, &Edit),
        (function, local): (usize, usize),
        at: usize,
        asked: Asked,
        drafts: (&[Open<'_>], &Changes),
    ) -> Result<Answer, Diagnostic> {
        let Some(locals) = edit.function(function).map(|function| &function.locals) else {
            return Ok(Answer::Places(Vec::new()));
        };
        let Some(declared) = locals.get(local) else {
            return Ok(Answer::Places(Vec::new()));
        };
        let place = |range: Range<usize>| edit.located(range, file.to_owned());
        let named = (locals.names(local)).find(|name| name.start <= at && at <= name.end);
        Ok(match asked {
            Asked::Definition => Answer::Places(place(declared.name.clone()).into_iter().collect()),
            Asked::References(declaration) => Answer::Places(
                (locals.names(local))
                    .filter(|name| declaration || *name != declared.name)
                    .filter_map(place)
                    .collect(),
            ),
            Asked::Highlights => {
                let used = |name: &Range<usize>| match declared.kind {
                    LocalKind::Generic | LocalKind::Label => Access::Name,
                    _ if *name == declared.name => Access::Write,
                    _ => Access::Read,
                };
                let marks = locals.names(local).filter_map(|name| {
                    let used = used(&name);
                    Some((place(name)?, used))
                });
                highlighted(text, marks.collect())
            }
            Asked::Hover if declared.kind == LocalKind::Generic => {
                let Some(saved) = edit.saved(declared.name.start) else {
                    return Ok(empty(asked));
                };
                match self.saved(runtime, (file, text, saved), asked, false, drafts).await? {
                    Answer::Hover(Some((_, text))) => Answer::Hover(named.and_then(place).map(|place| (place, text))),
                    answer => answer,
                }
            }
            // The type engine gives that type.
            Asked::Hover => {
                let unknown = declined("the type of this local is not known before a save");
                return Err(unknown.help("save the file, then ask again"));
            }
            Asked::Type | Asked::Implementations | Asked::Item | Asked::Callers | Asked::Callees => empty(asked),
        })
    }

    /// How each document of `open` that `named` holds differs from its saved file, for each one that `changes` lacks and
    /// that a result holds. Keeps what its edits can change in the other documents, so a text that equals its saved
    /// file reads that file one time.
    async fn changes(&mut self, runtime: &rt::Context, open: &[Open<'_>], named: &[&Path], changes: &mut Changes) {
        for &(path, number, text) in open {
            if !named.contains(&path) || changes.contains_key(path) || !self.files.contains_key(path) {
                continue;
            }
            let same = matches!(self.reach.get(path), Some(&(held, Reach::Same)) if held == number);
            let change = if same {
                Change::Same
            } else {
                let (_, read) = runtime.read(path.to_owned()).await;
                let change = match read.ok().and_then(|(_, bytes)| bytes) {
                    Some(saved) if *saved == *text.as_bytes() => Change::Same,
                    Some(saved) => Edit::of(&saved, text, project::syntax(self.edition(path))),
                    None => Change::Other("the document has no saved file"),
                };
                self.reach.insert(path.to_owned(), (number, change.reach()));
                change
            };
            changes.insert(path.to_owned(), change);
        }
    }

    /// [`Self::changes`] for each document of `open`.
    async fn drafts(&mut self, runtime: &rt::Context, open: &[Open<'_>], changes: &mut Changes) {
        let files: Vec<&Path> = open.iter().map(|&(path, ..)| path).collect();
        self.changes(runtime, open, &files, changes).await;
    }

    /// The directory and the edition of the package of the file `path`.
    fn package(&self, path: &Path) -> Option<&(PathBuf, Edition)> {
        (self.editions.iter())
            .filter(|(dir, _)| path.starts_with(dir))
            .max_by_key(|(dir, _)| dir.as_os_str().len())
    }

    /// The edition of the package of the file `path`.
    fn edition(&self, path: &Path) -> Edition {
        self.package(path).map_or(Edition::E2024, |&(_, edition)| edition)
    }

    /// `answer` in the bytes of the open documents: each place in an edited document moves to its edited bytes, and a
    /// place that an edit can change goes.
    async fn edited(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        mut changes: Changes,
        answer: Answer,
    ) -> Answer {
        self.changes(runtime, open, &answer.files(), &mut changes).await;
        let edited = |place: Located| placed(&changes, place);
        let named = |symbol: Symbol| {
            Some(Symbol {
                place: edited(symbol.place)?,
                ..symbol
            })
        };
        match answer {
            Answer::Places(places) => Answer::Places(places.into_iter().filter_map(edited).collect()),
            Answer::Hover(hover) => Answer::Hover(hover.and_then(|(place, text)| Some((edited(place)?, text)))),
            Answer::Symbols(symbols) => Answer::Symbols(symbols.into_iter().filter_map(named).collect()),
            Answer::Calls(asked, calls) => {
                let kept = calls.into_iter().filter_map(|call| {
                    let unplaced = call.places.is_empty();
                    let places: Vec<_> = call.places.into_iter().filter_map(edited).collect();
                    // A caller goes with its last call.
                    let symbol = named(call.symbol).filter(|_| unplaced || !places.is_empty())?;
                    Some(Call::of(symbol, places))
                });
                let mut kept: Vec<_> = kept.collect();
                self.whole(runtime, open, &mut kept).await;
                Answer::Calls(asked, kept)
            }
            current @ (Answer::Highlights(_)
            | Answer::Completions(..)
            | Answer::Signature(_)
            | Answer::Hints(_)
            | Answer::Runs(..)) => current,
        }
    }

    /// The index of each definition in each result that is `definition` of `collected`: each one with the same place of
    /// its name, which the lib and the test compile of a crate share, else each one with the same `DefPathHash`, which
    /// differs between those compiles.
    fn same(&self, collected: &Collected, definition: Definition<'_>) -> Vec<(&Collected, Vec<u32>)> {
        let place = definition.name_place.map(|place| self.located(collected, place));
        let same = |other: &Collected, candidate: Definition<'_>| match (&place, candidate.name_place) {
            (Some(place), Some(at)) => {
                candidate.name == definition.name
                    && place.range == (at.start as usize..at.end as usize)
                    && path(&self.root, &self.packages, other.files().at(at.file).name) == place.file
            }
            (None, None) => candidate.id == definition.id,
            _ => false,
        };
        (self.collected())
            .map(|other| {
                let indices = (0..)
                    .zip(other.definitions())
                    .filter(|&(_, candidate)| same(other, candidate));
                (other, indices.map(|(index, _)| index).collect())
            })
            .collect()
    }

    /// The facts of `definition` of `collected` with the most places: a local definition first.
    fn best<'a>(&'a self, collected: &'a Collected, definition: Definition<'a>) -> (&'a Collected, Definition<'a>) {
        (self.same(collected, definition).into_iter())
            .flat_map(|(other, indices)| {
                indices
                    .into_iter()
                    .map(move |index| (other, other.definitions().at(index)))
            })
            .min_by_key(|(_, definition)| (!definition.local, definition.head.is_none()))
            .unwrap_or((collected, definition))
    }

    /// Each place in the file of `found` that names its target, and the place of its definition there. The definition of a
    /// local gives it its value.
    fn marks(&self, found: &[(&Collected, Place, Target)]) -> Vec<(Located, Access)> {
        let mut marks = Vec::new();
        for &(collected, at, target) in found {
            let (own, used) = match target {
                Target::Binding(binding) => {
                    let place = collected.bindings().at(binding).place;
                    (Some((place, Access::Write)), Access::Read)
                }
                Target::Definition(index) => {
                    let definition = collected.definitions().at(index);
                    let used = if definition.kind == "field" {
                        Access::Read
                    } else {
                        Access::Name
                    };
                    let own = definition.name_place.filter(|own| own.file == at.file);
                    (own.map(|own| (own, Access::Name)), used)
                }
            };
            let references = collected.references();
            let named = (references.after(references.partition_point(|named| named.place.file < at.file)))
                .take_while(|named| named.place.file == at.file)
                .filter(|named| named.target == target);
            let places = own.into_iter().chain(named.map(|named| (named.place, used)));
            marks.extend(places.map(|(place, used)| (self.located(collected, place), used)));
        }
        marks
    }

    /// Each place that names the target of `found`, in each result, and its definition with `declaration`. A binding is
    /// local to the results in `found`, and each of them has its own index of it.
    fn references(&self, found: &[(&Collected, Place, Target)], declaration: bool) -> Vec<Located> {
        let mut places = Vec::new();
        match found.first() {
            None => {}
            Some(&(first, _, Target::Definition(index))) => {
                let definition = first.definitions().at(index);
                for (collected, targets) in self.same(first, definition) {
                    let named = (collected.references()).filter(
                        |reference| matches!(reference.target, Target::Definition(index) if targets.contains(&index)),
                    );
                    places.extend(named.map(|reference| self.located(collected, reference.place)));
                }
                let (holder, definition) = self.best(first, definition);
                let place = definition.name_place.filter(|_| declaration);
                places.extend(place.map(|place| self.located(holder, place)));
            }
            Some((_, _, Target::Binding(_))) => {
                for &(collected, _, target) in found {
                    let Target::Binding(binding) = target else { continue };
                    let named = (collected.references()).filter(|reference| reference.target == target);
                    places.extend(named.map(|reference| self.located(collected, reference.place)));
                    if declaration {
                        places.push(self.located(collected, collected.bindings().at(binding).place));
                    }
                }
            }
        }
        ordered(places)
    }

    /// Markdown for `target` of `collected`, as rust-analyzer shows it: the type of a binding, or the parent path, the
    /// head and the documentation of a definition, in the text that the documents `open` give with their `changes`. A
    /// module shows its name, because its head is the whole module.
    ///
    /// # Errors
    ///
    /// SR8302 when an edit changes the head of the definition.
    async fn hover(
        &self,
        runtime: &rt::Context,
        (open, changes): (&[Open<'_>], &Changes),
        collected: &Collected,
        target: Target,
    ) -> Result<String, Diagnostic> {
        let definition = match target {
            Target::Binding(index) => {
                let binding = collected.bindings().at(index);
                let place = self.located(collected, binding.place);
                let name = (self::text(runtime, &[], &place.file).await)
                    .and_then(|text| Some(text.utf8()?.get(place.range)?.to_owned()));
                return Ok(self::binding(&name.unwrap_or_default(), binding.ty));
            }
            Target::Definition(index) => collected.definitions().at(index),
        };
        let (holder, definition) = self.best(collected, definition);
        let item = (definition.kind, definition.path);
        if let Some(head) = definition.head.filter(|_| definition.kind != "module") {
            let place = self.located(holder, head);
            let Range { start, end } = place.range;
            let [first, last] = [start..start + 1, end.saturating_sub(1)..end].map(|range| {
                let range = Located { range, ..place.clone() };
                placed(changes, range).map(|place| place.range)
            });
            let (Some(Range { start, .. }), Some(Range { end, .. })) = (first, last) else {
                return Err(declined("the edit changes this definition").help("save the file, then ask again"));
            };
            let text = self::text(runtime, open, &place.file).await;
            let source = text.as_ref().and_then(Text::utf8).map(|text| (text, start..end));
            return Ok(shown(item, source, self.edition(&place.file)));
        }
        Ok(shown(item, None, Edition::E2024))
    }

    /// The local definitions whose names hold the letters of `query` in order, in any case: an equal name first, then a
    /// name that starts with it, then the others, each group by name. Each place of a name comes once. The places are in
    /// the bytes of the documents `open`.
    pub(crate) async fn symbols(&mut self, runtime: &rt::Context, open: &[Open<'_>], query: &str) -> Answer {
        let query = query.to_lowercase();
        let mut found = Vec::new();
        for collected in self.collected() {
            for definition in collected.definitions() {
                let listed = !matches!(
                    definition.kind,
                    "type-parameter" | "const-parameter" | "crate" | "other"
                );
                if let (true, true, Some(place), Some(rank)) = (
                    definition.local,
                    listed,
                    definition.name_place,
                    rank(&query, definition.name),
                ) {
                    let place = self.located(collected, place);
                    if self.files.contains_key(&place.file) {
                        found.push((rank, definition, place));
                    }
                }
            }
        }
        // The lib and the test compile of a crate give one definition at one place.
        found.sort_by(|a, b| {
            let (a, b) = (
                (a.0, a.1.name, &a.2.file, a.2.range.start),
                (b.0, b.1.name, &b.2.file, b.2.range.start),
            );
            a.cmp(&b)
        });
        found.dedup_by(|a, b| a.2 == b.2);
        let symbols = (found.into_iter().take(SYMBOLS)).map(|(_, definition, place)| Symbol::of(definition, place));
        let symbols = Answer::Symbols(symbols.collect());
        self.edited(runtime, open, Changes::new(), symbols).await
    }
}

/// What tells the names of a crate that a unit links.
#[derive(Clone, Debug)]
enum Library {
    /// The directory of its public names ([`api::open`]).
    Names(PathBuf),
    /// Its record gives definitions. Only the proof of a field or method needs the names from the compiler.
    Record,
    /// The facts of the member with this unit, which hold each name of each module.
    Member(usize),
}

/// The crates that each unit of a plan can name, by their extern names.
type Externs = Vec<Vec<(String, Library)>>;
/// The decoded public names of each file.
type Decoded = BTreeMap<PathBuf, Arc<Collected>>;

/// What the public names of a plan need: the extern name and the library unit of each library that each member links,
/// the library units that each unit links, the crate name of each unit, whether it is a member, and the index of its
/// compiler.
struct Linked {
    /// A record without a metadata request keeps its extern name for the proof of a rename in a module.
    externs: Vec<Vec<(String, Option<usize>)>>,
    links: Vec<Vec<usize>>,
    crates: Vec<String>,
    members: Vec<bool>,
    compilers: Vec<usize>,
}

impl Linked {
    fn of(units: &plan::Units, lowering: &Lowering, names: &crate::model::Interner, proof: bool) -> Self {
        fn linked(unit: &plan::Unit) -> impl Iterator<Item = (crate::model::Sym, usize)> + '_ {
            (unit.inputs.iter()).filter_map(|input| match *input {
                plan::Input::Link { name, unit: library } => Some((name, library.index())),
                _ => None,
            })
        }
        let externs = (units.units.iter())
            .map(|unit| match unit.member() {
                true => (linked(unit))
                    .map(|(name, library)| {
                        let mutable = matches!(units.units[library].place, plan::Place::Member | plan::Place::Path);
                        (
                            names.text(name).replace('-', "_"),
                            (proof || mutable).then_some(library),
                        )
                    })
                    .collect(),
                false => Vec::new(),
            })
            .collect();
        Self {
            externs,
            members: units.units.iter().map(plan::Unit::member).collect(),
            compilers: units.units.iter().map(|unit| lowering.compiler_at(unit)).collect(),
            links: (units.units.iter())
                .map(|unit| linked(unit).map(|(_, library)| library).collect())
                .collect(),
            // rustc takes no `-` in the name of a crate.
            crates: (units.units.iter())
                .map(|unit| names.text(unit.krate).replace('-', "_"))
                .collect(),
        }
    }
}

/// The crates that each unit can name, the public names in each directory that the store holds, and the compile of each
/// one that it lacks, with the index of its compiler. A library that is no member takes the directory of its `.rmeta` in
/// the result of its producer of `producers`. A unit whose compiler has no collector of `collectors` names none. `held`
/// gives the names that an earlier read opened, because the store never changes them.
fn public(
    store: &Store,
    collectors: &[Option<crate::digest::B3>],
    (linked, producers): (&Linked, &[Option<crate::digest::B3>]),
    mut held: Decoded,
) -> (Externs, Decoded, Vec<(usize, api::Job)>) {
    if collectors.iter().all(Option::is_none) {
        return (vec![Vec::new(); linked.externs.len()], BTreeMap::new(), Vec::new());
    }
    // The output directory of the result of each unit, and its `.rmeta`. A proc macro has none.
    let libraries = linked.externs.iter().flatten().filter_map(|&(_, library)| library);
    let mut libraries = libraries.filter(|&library| !linked.members[library]).peekable();
    let producers = if libraries.peek().is_some() { producers } else { &[] };
    let results: Vec<_> = (producers.iter())
        .map(|producer| {
            let result = store.read_result(producer.as_ref()?).ok()??;
            Some((store.path(&result.dir), api::rmeta(&result.artifacts).cloned()))
        })
        .collect();
    let place = |compiler: usize, rmeta| {
        let collector = collectors[compiler].as_ref()?;
        Some(store.toolchains(&collected::names(collector, rmeta)))
    };
    let dir = |library: usize| {
        let (_, digest) = results.get(library)?.as_ref()?.1.as_ref()?;
        place(linked.compilers[library], Some(digest))
    };
    let externs: Externs = (linked.externs.iter().zip(&linked.compilers))
        .map(|(externs, &compiler)| {
            let Some(sysroot) = place(compiler, None) else {
                return Vec::new();
            };
            let libraries = externs.iter().filter_map(|(name, library)| {
                let source = match *library {
                    None => Library::Record,
                    Some(unit) if linked.members[unit] => Library::Member(unit),
                    Some(unit) => Library::Names(dir(unit)?),
                };
                Some((name.clone(), source))
            });
            let sysroot = |name: &str| (name.to_owned(), Library::Names(sysroot.clone()));
            libraries
                .chain(["alloc", "core", "proc_macro", "std"].map(sysroot))
                .collect()
        })
        .collect();
    let mut api = BTreeMap::new();
    let mut jobs = Vec::new();
    let sysroots = (0..collectors.len()).map(|compiler| (compiler, None));
    let libraries = libraries.map(|library| (linked.compilers[library], Some(library)));
    for (compiler, library) in sysroots.chain(libraries) {
        let Some(names) = library.map_or_else(|| place(compiler, None), dir) else {
            continue;
        };
        if api.contains_key(&names) || jobs.iter().any(|(_, job): &(usize, api::Job)| job.dir() == names) {
            continue;
        }
        match held.remove(&names).or_else(|| api::open(&names).map(Arc::new)) {
            Some(opened) => drop(api.insert(names, opened)),
            None if api::failed(&names).exists() => {}
            None => jobs.extend(Some(compiler).zip(match library {
                None => Some(api::Job::sysroot(names)),
                Some(library) => results[library].as_ref().and_then(|(dir, rmeta)| {
                    let (name, _) = rmeta.as_ref()?;
                    // The metadata names each crate that the library links, which the compile then loads.
                    let (mut next, mut seen) = (vec![library], vec![library]);
                    while let Some(unit) = next.pop() {
                        for &linked in &linked.links[unit] {
                            if !seen.contains(&linked) {
                                seen.push(linked);
                                next.push(linked);
                            }
                        }
                    }
                    let dirs = seen
                        .into_iter()
                        .skip(1)
                        .filter_map(|unit| Some(results.get(unit)?.as_ref()?.0.clone()));
                    Some(api::Job::library(
                        names,
                        (&linked.crates[library], &dir.join(name)),
                        dirs,
                    ))
                }),
            })),
        }
    }
    (externs, api, jobs)
}

/// The hover of a local. A check with an error gives no type for a local whose type holds the error.
fn binding(name: &str, ty: &str) -> String {
    let colon = if ty.is_empty() { "" } else { ": " };
    format!("```rust\nlet {name}{colon}{ty}\n```")
}

/// The hover of the item `path` of `kind`: its parent path, then its head and its documentation from the text with that
/// head of `source`. Without it, and for a module, the name stands for the head.
fn shown((kind, path): (&str, &str), source: Option<(&str, Range<usize>)>, edition: Edition) -> String {
    let headed = source
        .filter(|_| kind != "module")
        .and_then(|(text, Range { start, end })| {
            // A struct, an enum, a union or a variant shows its fields or variants, as rust-analyzer does.
            let end = (matches!(kind, "struct" | "enum" | "union" | "variant"))
                .then(|| fields(text, end, kind, edition))
                .flatten()
                .unwrap_or(end);
            // The fields of a tuple variant have attributes in the standard library, which its signature leaves out.
            let variant = (kind == "variant")
                .then(|| Signature::of(text, (start, start..end), (kind, ""), edition))
                .flatten();
            let head = match variant {
                Some(variant) => variant.label.trim_start_matches("enum ::").to_owned(),
                None => text.get(start..end)?.replace("\r\n", "\n"),
            };
            let docs = docs(text, start);
            let docs = if docs.is_empty() {
                docs
            } else {
                format!("\n\n---\n\n{docs}")
            };
            Some(format!("```rust\n{head}\n```{docs}"))
        });
    let (parent, name) = path.rsplit_once("::").unwrap_or(("", path));
    let headed = headed.unwrap_or_else(|| {
        let kind = if kind == "module" { "mod" } else { kind };
        format!("```rust\n{kind} {name}\n```")
    });
    if parent.is_empty() {
        headed
    } else {
        format!("```rust\n{parent}\n```\n\n{headed}")
    }
}

/// The names of the path before the name at byte `at` of `text`.
fn segments(text: &str, at: usize) -> Vec<&str> {
    let mut start = name_start(text.as_bytes(), at.min(text.len()));
    let mut found = Vec::new();
    while let Some(before) = text.get(..start).and_then(|before| before.strip_suffix("::")) {
        start = name_start(before.as_bytes(), before.len());
        match before.get(start..) {
            Some(name) if !name.is_empty() => found.push(name),
            _ => break,
        }
    }
    found.reverse();
    found
}

/// A byte of an identifier.
fn identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

/// The start of the identifier that ends at byte `end` of `bytes`.
fn name_start(bytes: &[u8], end: usize) -> usize {
    (0..end).rev().find(|&at| !identifier(bytes[at])).map_or(0, |at| at + 1)
}

/// The tree in the store of each package of the store or of git of the plan `units` with its lowering, by the
/// `<name>-<version>` that rustc gives its files. Two trees with one such name give `None`.
fn packages(
    (units, lowering): (&plan::Units, &Lowering),
    names: &crate::model::Interner,
    store: &Path,
) -> BTreeMap<String, Option<PathBuf>> {
    let mut packages = BTreeMap::new();
    for (unit, u) in units.units.iter().enumerate() {
        if matches!(u.place, plan::Place::Store { .. } | plan::Place::Git { .. }) {
            let name = format!("{}-{}", names.text(u.package), lowering.version(unit));
            let tree = (names.text(u.dir).split('/')).fold(store.to_path_buf(), |path, part| path.join(part));
            (packages.entry(name))
                .and_modify(|held: &mut Option<PathBuf>| *held = held.take().filter(|held| *held == tree))
                .or_insert(Some(tree));
        }
    }
    packages
}

/// The path of the file that the facts name `name`, in the project at `root`, with no `..` of a `#[path]` attribute.
/// rustc names each file of a package of the store `<name>-<version>/<path>` (`toolchain::lower`), which `packages`
/// maps back to its tree. Each file below the root has a name that starts with `./`, so it never takes the name of a
/// package.
fn path(root: &Path, packages: &BTreeMap<String, Option<PathBuf>>, name: &str) -> PathBuf {
    let tree =
        (name.split_once(['/', '\\'])).and_then(|(package, rest)| Some((packages.get(package)?.as_ref()?, rest)));
    crate::sys::fs::normal(&match tree {
        Some((tree, rest)) => (rest.split(['/', '\\'])).fold(tree.clone(), |path, part| path.join(part)),
        None => root.join(name),
    })
}

/// The change of each open document that an answer names.
type Changes = BTreeMap<PathBuf, Change>;
/// The edit of the document `file` among `changes`.
fn edit_of<'c>(changes: &'c Changes, file: &Path) -> Option<&'c Edit> {
    match changes.get(file)? {
        Change::Edited(edit) => Some(edit),
        Change::Same | Change::Other(_) => None,
    }
}

/// `place` of a saved file in the current text of its document. `None` for a place that an edit can change.
fn placed(changes: &Changes, place: Located) -> Option<Located> {
    match changes.get(&place.file) {
        None | Some(Change::Same) => Some(place),
        Some(Change::Edited(edit)) => edit.place(place),
        Some(Change::Other(_)) => None,
    }
}

/// Each item of `tree` that has a body block, such as a function, with that block.
fn bodies<'t>(
    tree: &'t rsc_syntax::SyntaxTree<'_>,
) -> impl Iterator<Item = (rsc_syntax::SyntaxNode<'t>, rsc_syntax::SyntaxNode<'t>)> {
    (tree.root().descendants())
        .filter(|node| node.kind() == NodeKind::Item)
        .filter_map(|item| {
            item.children().find_map(|child| match child {
                Element::Node(node) if node.kind() == NodeKind::Block => Some((item, node)),
                Element::Node(_) | Element::Token(..) => None,
            })
        })
}

/// The end of the fields or variants after the head of an item of `kind` that ends at byte `end` of `text`: the `}` that
/// closes them, the `;` of a tuple or unit struct, or the last byte before the `,` or the `}` after a variant. `None`
/// when they need more than [`FIELDS`] bytes.
fn fields(text: &str, end: usize, kind: &str, edition: Edition) -> Option<usize> {
    let rest = text.as_bytes().get(end..)?;
    let (mut depth, mut last) = (0_usize, end);
    for token in rsc_syntax::lex(rest.get(..FIELDS).unwrap_or(rest), project::syntax(edition)) {
        match token.kind {
            Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_) => continue,
            Kind::Punct(b',' | b'}') if depth == 0 && kind == "variant" => return Some(last),
            Kind::Punct(b'{' | b'(') => depth += 1,
            Kind::Punct(b'}') if depth == 1 => return Some(end + token.range.end),
            Kind::Punct(b'}' | b')') => depth = depth.checked_sub(1)?,
            Kind::Punct(b';') if depth == 0 => return Some(end + token.range.end),
            _ => {}
        }
        last = end + token.range.end;
    }
    None
}

/// The outer documentation comments (`///`) above the line of byte `start` of `text`, over plain comments and over
/// attributes of one line.
fn docs(text: &str, start: usize) -> String {
    let line = text
        .get(..start)
        .map_or(0, |before| before.rfind('\n').map_or(0, |at| at + 1));
    let mut lines = Vec::new();
    for above in text.get(..line).unwrap_or_default().lines().rev().take(DOCS) {
        let above = above.trim_start();
        match above.strip_prefix("///") {
            Some(doc) if !doc.starts_with('/') => lines.push(doc.strip_prefix(' ').unwrap_or(doc)),
            _ if above.starts_with("//") || above.starts_with("#[") && above.trim_end().ends_with(']') => {}
            _ => break,
        }
    }
    lines.reverse();
    lines.join("\n")
}
