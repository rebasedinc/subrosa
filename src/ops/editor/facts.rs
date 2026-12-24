//! The compiler facts of saved code for an editor and for `sr query code`: the definition, the references and the hover
//! of a name, and the symbols of a project. They come from the results of the saved check (`evidence::collected`), so
//! no answer starts a compile. Before each answer, one engine verifies the inputs of those results again. The editor
//! keeps that engine and the decoded results between requests, and decodes only a new result.
//! In a document whose bytes differ from its saved file, the alignment of rsc maps each position to its saved name, and
//! a name that an edit of an open document can change gets a declined answer ([`edit`]). A rename gives its edit after
//! a compiler check of it ([`rename`]).

use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use rsc_analysis::{INTEGERS, LocalKind, Locals};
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
    model::hash::FastMap,
    ops::query::{Request, machine_of},
    plan::{self, Lowered, Plan},
    project::{self, Edition, config},
    store::Store,
    sys::{fs::EntryKind, rt},
    toolchain::{Find, Mode, Toolchain, no_dist},
};

mod calls;
mod edit;
mod hints;
mod impls;
mod imports;
mod members;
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

/// A symbol search gives at most this number of definitions, as rust-analyzer does.
const SYMBOLS: usize = 128;
/// A completion list holds at most this number of names. A longer list is incomplete, so the client asks again.
const COMPLETIONS: usize = 256;
/// The most bytes of the fields or variants that a hover shows. A longer list shows the head alone.
const FIELDS: usize = 4096;
/// A hover shows at most this number of lines of documentation.
const DOCS: usize = 256;
/// One list takes the kind of at most this number of imports of the open text from the facts.
const IMPORTS: usize = 32;
/// An engine with this number of computed facts starts again, as the engine of the syntax requests does.
const COMPUTED: usize = 65_536;
/// The primitive types other than the integers (the Rust reference, Types).
const PRIMITIVES: [&str; 5] = ["bool", "char", "f32", "f64", "str"];
/// The keywords that start a name with no path in a function body, at the start of an item, and elsewhere.
const BODY: &[&str] = &[
    "async", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for", "if",
    "impl", "in", "let", "loop", "match", "mod", "move", "mut", "ref", "return", "self", "static", "struct", "super",
    "trait", "true", "type", "unsafe", "use", "while",
];
const ITEM: &[&str] = &[
    "async", "const", "crate", "enum", "extern", "fn", "impl", "mod", "pub", "self", "static", "struct", "super",
    "trait", "type", "unsafe", "use",
];
const OUTSIDE: &[&str] = &[
    "crate", "dyn", "fn", "for", "impl", "mut", "self", "super", "unsafe", "where",
];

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
    /// One of the kind names of the collector, or `local`, `builtin` or `keyword`.
    pub(crate) kind: &'static str,
    /// The path of the definition that the name names, the type that a local states, or empty.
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

/// A saved file: its bytes, a byte of them in the module of the cursor ([`enclosed`]), and the lengths of the equal ends of
/// the saved and the open text.
type Saved = (rt::Bytes, usize, (usize, usize));

/// A name in scope, with the `DefPathHash` of the definition that it names.
type Bound = (Completion, Option<[u8; 16]>);

/// How the open text changes the names that a module binds in the saved facts.
#[derive(Default)]
struct Rebound {
    /// Each name that the saved module lacks and each name of a block. An import with `as _` has the name `_`.
    new: Vec<Bound>,
    /// Each name that the module no longer binds.
    gone: BTreeSet<String>,
    /// The definition of each import with `as _` that the module no longer has.
    unnamed: Vec<[u8; 16]>,
}

impl Rebound {
    /// The definition that `name` has when the open text changes it. A new item has none in the facts, and neither has a
    /// name that the module no longer binds. `None` for a name that the saved facts still give.
    fn get(&self, name: &str) -> Option<Option<([u8; 16], String)>> {
        let new = self.new.iter().find(|(item, _)| item.name == name);
        let new = new.map(|(item, id)| id.map(|id| (id, item.detail.clone())));
        new.or_else(|| self.gone.contains(name).then_some(None))
    }
}

/// The names in scope at a place.
struct InScope<'f> {
    /// The names in the order of a completion list, without the keywords.
    names: Vec<Completion>,
    /// The definitions that these names give. The facts and the public names of a crate can have two paths for one item.
    items: BTreeSet<[u8; 16]>,
    /// Whether the list can miss names.
    missing: bool,
    /// The saved module that holds the place.
    module: Option<Definition<'f>>,
    /// Whether the crate has `std`.
    std: bool,
}

impl Completion {
    /// `name` with its kind and detail. A macro has its `!`.
    fn named(name: &str, kind: &'static str, detail: &str) -> Self {
        let name = if kind == "macro" {
            format!("{name}!")
        } else {
            name.to_owned()
        };
        Self {
            name,
            kind,
            detail: detail.to_owned(),
            import: None,
        }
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
    /// The public names of the sysroot and of each library that a member links (`exec::api`), by their file. A file
    /// that the store lacks gives none until a check writes it.
    api: Decoded,
    /// The crates that each unit of the plan can name: each extern name with its library, then each crate of the sysroot.
    externs: Externs,
    /// Each compile of public names whose file the store lacks.
    jobs: Vec<api::Job>,
    /// The toolchain of the plan, the path of its fact collector, and whether its checks load it.
    compiler: Option<(Value<Toolchain>, PathBuf, bool)>,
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

/// The text of `file`: that of its document of `open`, else that of the saved file.
pub(crate) async fn text<'a>(runtime: &rt::Context, open: &[Open<'a>], file: &Path) -> Option<Cow<'a, str>> {
    if let Some(&(.., text)) = open.iter().find(|(path, ..)| *path == file) {
        return Some(Cow::Borrowed(text));
    }
    let (_, read) = runtime.read(file.to_owned()).await;
    Some(Cow::Owned(String::from_utf8(read.ok()?.1?.to_vec()).ok()?))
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
        held: Option<Self>,
        runtime: &rt::Context,
        request: &Request<'_>,
        (file, others): (&Path, &[PathBuf]),
    ) -> Result<Self, Failure> {
        let start = (file.parent()).ok_or_else(|| vec![Diagnostic::error("SR0004", "give a Rust file path")])?;
        let plan = (start.to_owned(), others.to_vec());
        let mut facts = match held {
            Some(mut facts) if facts.engine.work().computed.len() < COMPUTED => {
                // Only a check can give a result to a unit that has none. A unit with a result gives no new file
                // while its inputs hold.
                let held = facts.files.contains_key(file) || !facts.waiting;
                match facts.engine.drifted(runtime).await? {
                    None if facts.plan == plan && !facts.checked && held => return Ok(facts),
                    // Only a check gives a unit a new result, so the revision of the reads plans other documents.
                    None if !facts.checked && held => facts,
                    None => {
                        facts.engine.next_revision();
                        Self { key: None, ..facts }
                    }
                    Some(path) if Some(&path) != facts.config.as_ref() => Self { key: None, ..facts },
                    Some(_) => Self::open(runtime, request, facts.known).await?,
                }
            }
            held => Self::open(runtime, request, held.map(|facts| facts.known).unwrap_or_default()).await?,
        };
        if facts.key.is_none() || facts.plan.1 != others {
            facts.wide.clear();
        }
        facts.plan = plan;
        facts.planned(runtime).await?;
        Ok(facts)
    }

    /// Adds the package of `file` to the plan, and each member that can name its items. The results of a member that no
    /// check covered since its last change stay out.
    ///
    /// # Errors
    ///
    /// Those of [`Self::read`].
    async fn widen(&mut self, runtime: &rt::Context, file: &Path) -> Result<(), Failure> {
        let package = self.package(file).filter(|_| !file.starts_with(&self.store));
        let new = package
            .filter(|(dir, _)| !self.wide.contains(dir))
            .map(|(dir, _)| dir.clone());
        let Some((dir, root)) = new.zip(self.key.as_ref().map(|key| key.0.clone())) else {
            return Ok(());
        };
        let mut new = super::dependents(runtime, &mut self.engine, &root, &dir).await?;
        new.retain(|dir| !self.wide.contains(dir));
        self.wide.push(dir);
        self.wide.append(&mut new);
        // The saved files are the same, so the changes of the open documents hold.
        let reach = std::mem::take(&mut self.reach);
        self.planned(runtime).await?;
        self.reach = reach;
        Ok(())
    }

    /// [`Self::widen`] for an answer. A plan that fails, such as one whose facts exceed the memory of the editor, leaves
    /// that of the open documents.
    async fn reaching(&mut self, runtime: &rt::Context, file: &Path) -> Result<(), Diagnostic> {
        if self.widen(runtime, file).await.is_err() {
            self.wide.clear();
            let narrow = self.planned(runtime).await;
            narrow.map_err(|errors| (errors.into_iter().next()).unwrap_or_else(|| declined("the plan failed")))?;
        }
        Ok(())
    }

    /// Reads the results of the plan, when these facts hold those of another one.
    ///
    /// # Errors
    ///
    /// Those of [`Self::read`].
    async fn planned(&mut self, runtime: &rt::Context) -> Result<(), Failure> {
        let root = project::find(runtime, &mut self.engine, &self.plan.0).await?;
        let (start, others) = (&self.plan.0, [self.plan.1.as_slice(), &self.wide].concat());
        let (planned, _, editions) = match super::request(runtime, &mut self.engine, &root, start, &others).await {
            Ok(planned) => planned,
            Err(failure) => return Err(unchecked(runtime, &root.dir, failure).await),
        };
        self.editions = editions;
        let key = ((*root).clone(), planned, (Mode::Check, self.store.clone(), true));
        if self.key.as_ref() == Some(&key) {
            return Ok(());
        }
        // After a failure below, these facts are those of no plan.
        self.key = None;
        let records = match self.engine.get::<Retained>(runtime, &key).await {
            Ok(records) => (*records).clone(),
            Err(failure) => return Err(unchecked(runtime, &root.dir, failure).await),
        };
        // The query of the records planned and lowered the request, so these reads compute nothing.
        let units = self.engine.get::<Plan>(runtime, &Plan::key(&key.0, &key.1)).await?;
        let lowering = (self.engine)
            .get::<Lowered>(runtime, &(key.0.clone(), key.1.clone(), Mode::Check))
            .await?;
        self.packages = packages((&units, &lowering), &self.engine.names().read(), &self.store);
        let (store, held) = (Store::new(self.store.clone()), std::mem::take(&mut self.known));
        self.known = runtime
            .blocking(0, move || Retained::facts(&store, records, Some(&held)))
            .await;
        if self.wide.is_empty() {
            self.waiting = self.known.iter().any(|known| known.record.producer.is_none());
        }
        let linked = Linked::of(&units, &self.engine.names().read());
        self.members.clone_from(&linked.members);
        let producers: Vec<_> = (self.known.iter())
            .map(|known| known.record.producer.as_ref().map(|producer| producer.action))
            .collect();
        // An editor request selects the toolchain of the project for the host, which the query of the records found.
        let selection = (*self.engine.get::<project::Selected>(runtime, &key.0).await?).clone();
        let toolchain = self.engine.get::<Find>(runtime, &selection).await?;
        let (store, held, collector) = (
            Store::new(self.store.clone()),
            std::mem::take(&mut self.api),
            lowering.collector,
        );
        let library = store.toolchains(&collected::file(&collected::key(&toolchain.identity.digest())));
        self.compiler = Some((toolchain, library, collector.is_some()));
        (self.externs, self.api, self.jobs) = runtime
            .blocking(0, move || {
                public(&store, collector.as_ref(), (&linked, &producers), held)
            })
            .await;
        self.root = root.dir.to_path_buf();
        self.files.clear();
        self.reach.clear();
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

    /// A new engine with the settings of `request`, and the decoded results `known` of an earlier engine.
    async fn open(runtime: &rt::Context, request: &Request<'_>, known: Vec<Known>) -> Result<Self, Failure> {
        let mut engine = Engine::new(runtime, request.env.without_tokens());
        let config = config::file(&request.env.vars);
        if let Some(settings) = &config {
            engine.get::<FileDigest>(runtime, settings).await?;
        }
        let mut machine = machine_of(runtime, request).await?;
        let store = machine.store.clone().ok_or_else(|| {
            let error = Diagnostic::error("SR5001", "no store is configured, so nothing can read compiler facts");
            vec![error.help("set the `store` key to a directory, or remove its empty value")]
        })?;
        engine.share(store.clone());
        // A read of facts installs no toolchain and writes no lock.
        machine.settings.retain(|setting| setting.key != "dist");
        machine.lend(&mut engine, request.env);
        engine.lend(crate::resolve::Report {
            locked: true,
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
            compiler: None,
            checked: false,
            editions: Vec::new(),
            key: None,
            charge,
            reach: BTreeMap::new(),
        })
    }

    /// Writes the public names whose files the store lacks, with the variables `env`, and opens each file that a
    /// compile wrote (task 14a, D2 step 2). The editor calls it after a saved check, so no read for an answer starts a
    /// compile. A file that exceeds the buffers of the runtime stays out.
    pub(crate) async fn publish(&mut self, runtime: &rt::Context, env: &FastMap<String, String>) {
        let jobs = std::mem::take(&mut self.jobs);
        if let Some((toolchain, collector, _)) = &self.compiler
            && !jobs.is_empty()
        {
            let dirs: Vec<PathBuf> = jobs.iter().map(|job| job.dir().to_owned()).collect();
            api::run(runtime, (&toolchain.rustc, collector, env), jobs).await;
            let read = move || {
                let opened = (dirs.into_iter()).filter_map(|dir| Some((Arc::new(api::open(&dir)?), dir)));
                opened.collect::<Vec<_>>()
            };
            for (names, dir) in runtime.blocking(0, read).await {
                let bytes = (self.collected().chain(self.api.values().map(|api| &**api)))
                    .map(Collected::private)
                    .sum::<usize>();
                if self.charge.resize(bytes + names.private()).is_ok() {
                    self.api.insert(dir, names);
                }
            }
        }
    }

    /// The toolchain of the checks, when they load no fact collector and [`super::collect`] can give it.
    pub(crate) fn lacking(&self) -> Option<&Value<Toolchain>> {
        let (toolchain, _, loaded) = self.compiler.as_ref()?;
        (!loaded && collected::supports(&toolchain.release)).then_some(toolchain)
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
    pub(crate) fn searched(&self) -> (&[String], bool) {
        let read = self.key.as_ref().map_or(&[][..], |key| &key.1.packages);
        (read, read.len() == self.editions.len())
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

    /// The answer of `asked` for the name that holds byte `at` of `file`, among the documents `open`. An edit inside one
    /// function body keeps each answer outside that body, and rsc answers the local names of that function ([`Edit`]).
    /// References, implementations and callers come from each member that can name the item.
    ///
    /// # Errors
    ///
    /// SR8302 declines a name that an edit of an open document can change, and a file that no current result holds.
    pub(crate) async fn answer(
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
        let mut changes = Changes::new();
        let position = self.position(runtime, open, (file, at), &mut changes).await?;
        let edit = edit_of(&changes, file);
        let text = opened(open, file);
        let (at, inside) = match (position, edit) {
            (Position::Saved { at, inside }, _) => (at, inside),
            (Position::Local { function, local }, Some(edit)) => {
                let answer = self.local(
                    runtime,
                    (file, text, edit),
                    (function, local),
                    at,
                    asked,
                    (open, &changes),
                );
                let answer = answer.await?;
                // The place of a type is in the saved bytes. Each other place is in the edited function.
                return Ok(match asked {
                    Asked::Type => self.edited(runtime, open, changes, answer).await,
                    _ => answer,
                });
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
            self.others((file, text), dotted == Some(true), &names)?;
        }
        Ok(position)
    }

    /// Declines a name of `file`, whose open text is `text`, that the edits of another open document can change: each
    /// name with a spelling of `names`, and with `typed` each name that can take its meaning from a type.
    fn others(&self, (file, text): (&Path, &str), typed: bool, names: &[&[u8]]) -> Result<(), Diagnostic> {
        let edition = project::syntax(self.edition(file));
        let holds = |added: &BTreeSet<Vec<u8>>| {
            rsc_syntax::lex(text.as_bytes(), edition)
                .any(|token| (text.as_bytes().get(token.range)).is_some_and(|word| added.contains(word)))
        };
        let reaches = |reach: &Reach| match reach {
            Reach::Same | Reach::Bodies => false,
            Reach::Added(added) => names.iter().any(|name| added.contains(*name)) || typed && holds(added),
            Reach::Names(changed) => typed || names.iter().any(|name| changed.contains(*name)),
            Reach::All => true,
        };
        match (self.reach.iter()).find(|(path, (_, reach))| *path != file && reaches(reach)) {
            Some((path, _)) => {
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
        let found = self.target(runtime, (file, text, at), asked, inside, edit).await?;
        let Some(&(collected, place, target)) = found.first() else {
            return Ok(empty(asked));
        };
        let mut answer = match (asked, target) {
            (Asked::Hover, _) => Answer::Hover(Some((
                self.located(collected, place),
                self.hover(runtime, drafts, collected, target).await?,
            ))),
            (Asked::Definition, Target::Binding(binding)) => {
                Answer::Places(vec![self.located(collected, collected.bindings().at(binding).place)])
            }
            (Asked::Definition, Target::Definition(index)) => {
                let (holder, definition) = self.best(collected, collected.definitions().at(index));
                let place = definition.name_place.map(|place| self.located(holder, place));
                Answer::Places(place.into_iter().collect())
            }
            (Asked::Type, _) => {
                let at = placed(drafts.1, self.located(collected, place)).map(|place| place.range.start);
                let types = self.type_definitions(runtime, (file, text, edit), at, Some((collected, target)));
                Answer::Places(types.await.unwrap_or_default())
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
        if let (Answer::Places(places), false) = (&mut answer, matches!(asked, Asked::Type)) {
            places.retain(|place| self.files.contains_key(&place.file));
        }
        Ok(answer)
    }

    /// What the name at byte `at` of the saved `file` names, for the request `asked`: each result that holds the file,
    /// with the place and the target of that name there. A local of the facts declines `inside` an edited function, where
    /// rsc has no local for it. `edit` of the open `text` and the edits of the other open documents decline a target that
    /// they can change.
    async fn target(
        &self,
        runtime: &rt::Context,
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
            } else if self.waiting {
                declined("no current check result holds this file").help("save the file, or run `sr check`")
            } else {
                self.factless(runtime).await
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
        self.others((file, text), hover && name.is_none(), name.as_slice())?;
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

    /// Why the check of a file gave no facts: the toolchain is too old for the collector, the collector did not build
    /// for it, or no editor has fetched the collector yet.
    async fn factless(&self, runtime: &rt::Context) -> Diagnostic {
        if let Some((toolchain, library, loaded)) = &self.compiler {
            if !collected::supports(&toolchain.release) {
                let release = &toolchain.release;
                return declined(&format!(
                    "compiler facts need rustc 1.100 or later, and this project uses {release}"
                ));
            }
            let library = library.clone();
            let unbuilt = runtime.blocking(0, move || collected::unbuilt(&library)).await;
            if let Some(unbuilt) = unbuilt {
                return unbuilt;
            }
            if !loaded {
                return declined("the store has no fact collector for this toolchain")
                    .help("save the file in an editor that uses `sr lsp`, which fetches the collector one time");
            }
        }
        declined("the check of this file gave no compiler facts")
    }

    /// The answer of `asked` for local number `local` of the edited function of `file`, whose name holds byte `at` of
    /// the edited text. A parameter or a generic parameter is in the signature, before the change, so the facts give
    /// its hover.
    async fn local(
        &self,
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
        let unsaved =
            || declined("the type of a local of an edited function needs a save").help("save the file, then ask again");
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
            Asked::Hover | Asked::Type if matches!(declared.kind, LocalKind::Parameter | LocalKind::Generic) => {
                let Some(saved) = edit.saved(declared.name.start) else {
                    return Ok(empty(asked));
                };
                match self.saved(runtime, (file, text, saved), asked, false, drafts).await? {
                    Answer::Hover(Some((_, text))) => Answer::Hover(named.and_then(place).map(|place| (place, text))),
                    answer => answer,
                }
            }
            Asked::Type => {
                let at = named.map(|name| name.start);
                let types = self.type_definitions(runtime, (file, text, Some(edit)), at, None).await;
                Answer::Places(types.ok_or_else(unsaved)?)
            }
            Asked::Hover => return Err(unsaved()),
            Asked::Implementations | Asked::Item | Asked::Callers | Asked::Callees => empty(asked),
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
                    .and_then(|text| Some(text.get(place.range)?.to_owned()));
                // A check with an error gives no type for a binding whose type holds the error.
                let ty = if binding.ty.is_empty() {
                    String::new()
                } else {
                    format!(": {}", binding.ty)
                };
                return Ok(format!("```rust\nlet {}{ty}\n```", name.unwrap_or_default()));
            }
            Target::Definition(index) => collected.definitions().at(index),
        };
        let (holder, definition) = self.best(collected, definition);
        let mut shown = None;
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
            shown = self::text(runtime, open, &place.file).await.and_then(|text| {
                // A struct, an enum, a union or a variant shows its fields or variants, as rust-analyzer does.
                let (kind, edition) = (definition.kind, self.edition(&place.file));
                let end = (matches!(kind, "struct" | "enum" | "union" | "variant"))
                    .then(|| fields(&text, end, kind, edition))
                    .flatten()
                    .unwrap_or(end);
                let head = start..end;
                // The fields of a tuple variant have attributes in the standard library, which its signature leaves out.
                let variant = (kind == "variant")
                    .then(|| Signature::of(&text, (head.start, head.clone()), (kind, ""), edition))
                    .flatten();
                let head = match variant {
                    Some(variant) => variant.label.trim_start_matches("enum ::").to_owned(),
                    None => text.get(head)?.replace("\r\n", "\n"),
                };
                let docs = docs(&text, start);
                let docs = if docs.is_empty() {
                    docs
                } else {
                    format!("\n\n---\n\n{docs}")
                };
                Some(format!("```rust\n{head}\n```{docs}"))
            });
        }
        let shown = shown.unwrap_or_else(|| {
            let kind = if definition.kind == "module" {
                "mod"
            } else {
                definition.kind
            };
            format!("```rust\n{kind} {}\n```", definition.name)
        });
        Ok(match definition.path.rsplit_once("::") {
            Some((parent, _)) => format!("```rust\n{parent}\n```\n\n{shown}"),
            None => shown,
        })
    }

    /// The names that complete the path before byte `at` of `file`, whose open text is `text`: the public names of a
    /// crate, a module, an enum, a trait or a type, or each name of a module of the crate of `file` after `crate::`. The
    /// path starts with `crate`, `self` or `super` (the module of the cursor or its parent), `Self` (the self type of the
    /// `impl` of the cursor), a crate that the file can name, or a name that the open text or the saved file resolves. A
    /// name after one `.`
    /// completes from the members of its receiver ([`Self::members`]), and a name with no path before it completes
    /// from its scope ([`Self::unqualified`]).
    ///
    /// # Errors
    ///
    /// SR8302 for a path in a file that no current result holds.
    pub(crate) async fn complete(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text): (&Path, &str),
        at: usize,
        document: Option<&super::syntax::Document<'_>>,
    ) -> Result<Answer, Diagnostic> {
        let bytes = text.as_bytes();
        let edition = self.edition(file);
        let tree = document
            .and_then(|doc| doc.items(bytes, edition))
            .unwrap_or_else(|| rsc_syntax::parse(bytes, project::syntax(edition)));
        let end = at.min(bytes.len());
        let start = name_start(bytes, end);
        let before = |back: usize| start.checked_sub(back).and_then(|at| bytes.get(at));
        if before(1) == Some(&b'.') && before(2) != Some(&b'.') {
            let mut changes = Changes::new();
            self.drafts(runtime, open, &mut changes).await;
            let document = (file, text, &changes);
            return Ok(self.members(runtime, document, start..end, edition, &tree).await);
        }
        let Some((segments, prefix)) = qualified(text, start..end) else {
            let mut changes = Changes::new();
            self.drafts(runtime, open, &mut changes).await;
            let document = (file, text, &changes);
            return Ok(self.unqualified(runtime, document, start..end, edition, &tree).await);
        };
        let holders = self.files.get(file).map_or(&[][..], Vec::as_slice);
        if holders.is_empty() {
            return Err(declined("no current check result holds this file").help("save the file, or run `sr check`"));
        }
        // The open text can bind the first name with an import, or bind it no more. Else the saved file resolves it.
        let (first, rest) = (segments.split_first()).ok_or_else(|| declined("the path has no name"))?;
        let place = (file, text, start);
        let (mut enclosing, saved) = self.cursor(runtime, holders, (file, &tree), start).await;
        let rebound = (self.rebound(runtime, holders, place, &tree, (enclosing, saved.as_ref()))).await;
        let (holder, missing) = match rebound.get(first) {
            Some(bound) => (bound, false),
            None => (self.first(runtime, holders, place, &tree, &mut enclosing, first)).await,
        };
        let found = self.descend(holder, rest);
        // A primitive type, such as `u32::`, is no definition.
        let primitive = match (*first, rest) {
            ("str", []) => Some(members::Ty::Str),
            (name, []) => (INTEGERS.iter().chain(&PRIMITIVES))
                .find(|primitive| **primitive == name)
                .copied()
                .map(members::Ty::Primitive),
            _ => None,
        };
        let (ty, children) = match (found, primitive) {
            (Some((id, path)), _) => {
                let kind = self.definition(&id).map(|definition| definition.kind);
                let ty = matches!(kind, Some("struct" | "enum" | "union")).then(|| members::Ty::Adt(id, Vec::new()));
                (ty, self.children(&id, &path))
            }
            (None, Some(primitive)) => (Some(primitive), Vec::new()),
            (None, None) => return Ok(Answer::Completions(Vec::new(), missing)),
        };
        // After a type: its variants and `new`, its other constructors, other functions and constants, then methods.
        // The items of the type come from its impls, which check visibility. After a module in a function body: its
        // functions first.
        let mut named = match &ty {
            Some(ty) => self.type_items(holders, edition, (enclosing, &rebound), ty),
            None => Vec::new(),
        };
        let body = bodies(&tree).any(|(_, block)| block.range().start < start && start < block.range().end);
        for (name, definition) in children {
            let group = match (definition.kind, &ty) {
                ("variant", Some(_)) => 0,
                ("method" | "function" | "constant", Some(_)) => continue,
                (_, Some(_)) => 3,
                ("function" | "macro", None) if body => 0,
                (_, None) => u8::from(body),
            };
            let completion = Completion {
                name: name.to_owned(),
                kind: definition.kind,
                detail: definition.path.to_owned(),
                import: None,
            };
            named.push((group, completion));
        }
        // An import with `as _` gives no name.
        let mut seen = BTreeSet::new();
        named.retain(|(_, item)| item.name != "_" && seen.insert((item.name.clone(), item.kind)));
        // A name that equals the `let` or the struct field that the path fills comes first.
        let path_start = text
            .get(..start)
            .and_then(|before| before.rfind(first))
            .unwrap_or(start);
        let before: Vec<(Kind, Range<usize>)> = (tree.root().tokens())
            .take_while(|(_, range)| range.end <= path_start)
            .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
            .collect();
        let expected = members::expected(text, &before, path_start, start);
        let prefix = prefix.to_lowercase();
        let mut found: Vec<((u8, bool, u8), Completion)> = (named.into_iter())
            .filter_map(|(group, completion)| {
                let other = expected.name.as_ref().is_some_and(|name| *name != completion.name);
                Some(((rank(&prefix, &completion.name)?, other, group), completion))
            })
            .collect();
        found.sort_by(|(a, x), (b, y)| (a, &x.name, x.kind).cmp(&(b, &y.name, y.kind)));
        let incomplete = missing || found.len() > COMPLETIONS;
        let found = found.into_iter().take(COMPLETIONS).map(|(_, completion)| completion);
        Ok(Answer::Completions(found.collect(), incomplete))
    }

    /// The definition that the first name `first` of a path names at byte `start` of `file`, whose open text is `text`:
    /// the root of the crate, the module of the cursor or its parent, the self type of the `impl` of the cursor, the
    /// root of a crate that the file can name, or a name that the saved file resolves. Also whether the store lacks the
    /// public names of that crate. `enclosing` keeps the module of the cursor after its first read.
    async fn first<'a>(
        &'a self,
        runtime: &rt::Context,
        holders: &[(usize, u32)],
        (file, text, start): (&Path, &str, usize),
        tree: &rsc_syntax::SyntaxTree<'_>,
        enclosing: &mut Option<Definition<'a>>,
        first: &str,
    ) -> (Option<([u8; 16], String)>, bool) {
        let Some(&(unit, index)) = holders.first() else {
            return (None, false);
        };
        // The lib and the test compile of a crate can hold one file. The test compile also links the dev-dependencies.
        let externs: Vec<_> = (holders.iter())
            .filter_map(|(unit, _)| self.externs.get(*unit))
            .flatten()
            .collect();
        let local = self
            .known
            .get(unit)
            .and_then(Known::collected)
            .map(|collected| &**collected);
        let mut missing = false;
        let named = |root: Definition<'_>| (root.id, root.path.to_owned());
        let holder = match first {
            "crate" => local.and_then(own).map(named),
            "self" | "super" => {
                if enclosing.is_none() {
                    (*enclosing, _) = self.cursor(runtime, holders, (file, tree), start).await;
                }
                let module = enclosing.and_then(|module| match first {
                    "self" => Some(module),
                    _ => self.parent(holders, module),
                });
                module.map(named)
            }
            // The name of the self type, which the head of the `impl` names in the saved file.
            "Self" => match members::implemented(tree, text, start) {
                Some(name) => self.resolved(runtime, local, (file, index), &name).await,
                None => None,
            },
            name => {
                let library = externs.iter().find(|(extern_name, _)| extern_name == name);
                let library = library.map(|(_, library)| library);
                let saved = match library {
                    // A module of the file can have the name of another member.
                    None | Some(Library::Member(_)) => self.resolved(runtime, local, (file, index), name).await,
                    Some(Library::Names(_)) => None,
                };
                let holder = saved.or_else(|| self.library(name, library?).map(|(_, root)| named(root)));
                missing = library.is_some() && holder.is_none();
                holder
            }
        };
        (holder, missing)
    }

    /// Complete the name at `start..end`. List locals first, then `Self`, module names and macros of ancestor modules.
    /// Next come the extern and edition preludes, primitive types and keywords. The first name in each namespace wins.
    /// [`Spot`] selects the names for this position. Missing saved facts or standard library names limit the list.
    /// The items and imports of the open text that the saved facts lack come before the module names ([`Self::rebound`]).
    async fn unqualified(
        &self,
        runtime: &rt::Context,
        (file, text, changes): (&Path, &str, &Changes),
        Range { start, end }: Range<usize>,
        edition: Edition,
        tree: &rsc_syntax::SyntaxTree<'_>,
    ) -> Answer {
        let function = bodies(tree)
            .filter(|(_, block)| block.range().start < start && end < block.range().end)
            .max_by_key(|(_, block)| block.range().start)
            .map(|(item, _)| item);
        let spot = spot(tree, (start, end), function.is_some());
        if spot == Spot::Nothing {
            return Answer::Completions(Vec::new(), false);
        }
        let scope = self
            .in_scope(runtime, (file, text), start..end, edition, tree, function)
            .await;
        let words = match spot {
            Spot::Body => BODY,
            Spot::Item => ITEM,
            Spot::Outside | Spot::Nothing => OUTSIDE,
        };
        let words = (words.iter()).filter(|&&word| edition != Edition::E2015 || word != "async");
        let keywords = words.map(|word| Completion::named(word, "keyword", ""));
        // The start of an item takes a keyword or a macro call.
        let wanted = |name: &Completion| spot != Spot::Item || matches!(name.kind, "macro" | "keyword");
        let typed = text.get(start..end).unwrap_or_default();
        let prefix = typed.to_lowercase();
        let holders = self.files.get(file).map_or(&[][..], Vec::as_slice);
        let place = ((runtime, changes), holders, text, start, tree);
        let (imports, cut) = self.importable(place, ((typed, &prefix), spot), &scope).await;
        let mut found: Vec<_> = (scope.names.into_iter().chain(keywords))
            .filter(wanted)
            .filter_map(|name| Some((rank(&prefix, &name.name)?, name)))
            .chain(imports)
            .collect();
        // A stable sort keeps the order of the names for each rank, with the imports after the names in scope.
        found.sort_by_key(|&(rank, _)| rank);
        let incomplete = scope.missing || cut || found.len() > COMPLETIONS;
        let found = found.into_iter().take(COMPLETIONS).map(|(_, name)| name);
        Answer::Completions(found.collect(), incomplete)
    }

    /// The items that complete the name at byte `start` of `text` after their import, with the rank of each ([`distant`]),
    /// and whether the list misses items. An item in scope needs no import. No item completes in a `use` item, an
    /// attribute or a visibility.
    async fn importable(
        &self,
        (sources, holders, text, start, tree): (Sources<'_>, &[(usize, u32)], &str, usize, &rsc_syntax::SyntaxTree<'_>),
        (query, spot): ((&str, &str), Spot),
        scope: &InScope<'_>,
    ) -> (Vec<(u8, Completion)>, bool) {
        let closed = query.0.is_empty() || imports::closed(tree, start);
        let Some(file) = collected::File::of(text).filter(|_| !closed) else {
            return (Vec::new(), false);
        };
        let cut = Cell::new(false);
        let wanted = |name: &str, definition: Definition<'_>| {
            let rank = distant(query, name, &cut)?;
            (!scope.items.contains(&definition.id) && (spot != Spot::Item || definition.kind == "macro"))
                .then(|| (rank, !name.to_lowercase().contains(query.1), name.len()))
        };
        let found = self.imports(sources, (holders, scope.std), scope.module, wanted).await;
        let uses = uses::Uses::of(tree, text, start);
        let imports = (found.0.into_iter()).map(|((rank, ..), import)| {
            (
                rank,
                import.completes((import.name, import.definition.kind), &uses, &file),
            )
        });
        (imports.collect(), found.1 || cut.get())
    }

    /// The names in scope at `start..end`. `function` is the innermost function whose body holds the place.
    async fn in_scope(
        &self,
        runtime: &rt::Context,
        (file, text): (&Path, &str),
        Range { start, end }: Range<usize>,
        edition: Edition,
        tree: &rsc_syntax::SyntaxTree<'_>,
        function: Option<rsc_syntax::SyntaxNode<'_>>,
    ) -> InScope<'_> {
        let named = |name: &str, kind, detail: &str| (Completion::named(name, kind, detail), None);
        let item = |(name, item): (&str, Definition<'_>)| (named(name, item.kind, item.path).0, Some(item.id));
        let sorted = |mut names: Vec<Bound>| {
            names.sort_by(|(a, _), (b, _)| a.name.cmp(&b.name));
            names
        };
        // Each group of names in the order of the list. The locals come innermost first.
        let mut groups: Vec<Vec<Bound>> = Vec::new();
        if let Some(item) = function {
            let locals = Locals::scope(item, start);
            let visible = (locals.visible().iter()).filter_map(|&index| {
                let local = locals.get(index)?;
                let kind = match local.kind {
                    LocalKind::Generic => "type-parameter",
                    LocalKind::Parameter | LocalKind::Binding | LocalKind::Label => "local",
                };
                let detail = local.ty.clone().and_then(|ty| text.get(ty)).unwrap_or_default();
                Some(named(text.get(local.name.clone())?, kind, detail))
            });
            groups.push(visible.collect());
        }
        // `Self` names the type of an `impl` or a `trait` that holds the name.
        let held = (tree.root().descendants())
            .filter(|node| node.kind() == NodeKind::Item && node.range().start < start && end < node.range().end)
            .flat_map(|item| item.children())
            .any(|child| match child {
                Element::Token(Kind::Keyword, range) => matches!(text.as_bytes().get(range), Some(b"impl" | b"trait")),
                Element::Node(_) | Element::Token(..) => false,
            });
        if held {
            groups.push(vec![named("Self", "keyword", "")]);
        }
        let holders = self.files.get(file).map_or(&[][..], Vec::as_slice);
        let holding =
            move || (holders.iter()).filter_map(move |&(unit, _)| Some(&**self.known.get(unit)?.collected()?));
        let mut missing = holders.is_empty();
        let (module, saved) = self.cursor(runtime, holders, (file, tree), start).await;
        let place = (file, text, start);
        let rebound = (self.rebound(runtime, holders, place, tree, (module, saved.as_ref()))).await;
        groups.push(rebound.new);
        if let Some(module) = module {
            let names =
                (self.children(&module.id, module.path).into_iter()).filter(|(name, _)| !rebound.gone.contains(*name));
            // A `macro_rules!` macro of an ancestor module is in scope below it.
            let ancestors = holding()
                .flat_map(|collected| collected.definitions())
                .filter(|definition| {
                    let parent = definition.path.rsplit_once("::").map(|(parent, _)| parent);
                    let below = parent.and_then(|parent| module.path.strip_prefix(parent));
                    definition.local && definition.kind == "macro" && below.is_some_and(|rest| rest.starts_with("::"))
                });
            let macros = ancestors.map(|definition| (definition.name, definition));
            groups.push(sorted(names.chain(macros).map(item).collect()));
        }
        let (std, prelude) = self.prelude(holders, edition);
        let crates = (holders.iter())
            .filter_map(|&(unit, _)| self.externs.get(unit))
            .flatten()
            .filter(|(name, _)| !matches!(name.as_str(), "alloc" | "proc_macro") && (std || name != "std"))
            .map(|(name, _)| named(name, "crate", ""));
        groups.push(sorted(crates.collect()));
        match prelude {
            Some((root, module)) => {
                let names = module.map(|(id, path)| self.children(&id, &path)).unwrap_or_default();
                // The `std` that rustc injects is `#[macro_use]`, so each macro of its root is in scope.
                let macros = (self.children(&root.id, root.path).into_iter())
                    .filter(|(_, definition)| definition.kind == "macro");
                groups.push(sorted(names.into_iter().chain(macros).map(item).collect()));
            }
            None => missing = true,
        }
        let primitives = INTEGERS
            .iter()
            .chain(&PRIMITIVES)
            .map(|name| named(name, "builtin", ""));
        groups.push(sorted(primitives.collect()));
        // The first name of each namespace wins. No list takes a macro that only an attribute calls, or an import with
        // `as _`.
        let mut seen = BTreeSet::new();
        let first = groups.into_iter().flatten().filter(|(name, _)| {
            let listed = name.kind != "attribute" && name.name != "_";
            listed && seen.insert((name.name.clone(), namespace(name.kind)))
        });
        let (names, items): (_, Vec<_>) = first.unzip();
        InScope {
            names,
            items: items.into_iter().flatten().collect(),
            missing,
            module,
            std,
        }
    }

    /// How the open text `text` of `file` changes the names that the saved facts give at its byte `start`. An import has the
    /// kind and the path of the definition that its path names, and a glob import gives each name below its path. `module`
    /// is the saved module of the cursor, and `saved` its saved file.
    async fn rebound<'a>(
        &'a self,
        runtime: &rt::Context,
        holders: &[(usize, u32)],
        place: (&Path, &str, usize),
        tree: &rsc_syntax::SyntaxTree<'_>,
        (mut module, saved): (Option<Definition<'a>>, Option<&Saved>),
    ) -> Rebound {
        let (_, text, start) = place;
        let mut rebound = Rebound::default();
        // Equal bytes change no name of the module.
        let older = (saved.filter(|(bytes, ..)| **bytes != *text.as_bytes()))
            .map(|(bytes, at, _)| (rsc_syntax::parse(bytes, tree.edition()), *at));
        let old = older.as_ref().map(|(tree, at)| bound(tree, *at)).unwrap_or_default();
        let now = bound(tree, start);
        let mut left = IMPORTS;
        for written in old.iter().filter(|written| !now.contains(written)) {
            if !matches!(written.name, "*" | "_") {
                rebound.gone.insert(written.name.to_owned());
                continue;
            }
            let named = self.imported(runtime, holders, place, tree, &mut module, (&written.path, &mut left));
            let Some((id, path)) = named.await else { continue };
            match written.name {
                "*" => {
                    let names = self.children(&id, &path).into_iter();
                    rebound.gone.extend(names.map(|(name, _)| name.to_owned()));
                }
                _ => rebound.unnamed.push(id),
            }
        }
        for written in &now {
            let new = written.block || saved.is_none() || older.is_some() && !old.contains(written);
            let glob = written.name == "*";
            // An item or an import that stays can bind a name that another one no longer binds.
            if !(new || rebound.gone.contains(written.name) || glob && !rebound.gone.is_empty()) {
                continue;
            }
            let kind = match written.keyword {
                "fn" => "function",
                "struct" => "struct",
                "enum" => "enum",
                "union" => "union",
                "trait" => "trait",
                "type" => "type",
                "const" => "constant",
                "static" => "static",
                "mod" => "module",
                "macro_rules" | "macro" => "macro",
                _ => "other",
            };
            let named = self.imported(runtime, holders, place, tree, &mut module, (&written.path, &mut left));
            match (named.await, glob) {
                (Some((id, path)), true) => {
                    let names = (self.children(&id, &path).into_iter())
                        .filter(|(name, _)| new || rebound.gone.contains(*name))
                        .map(|(name, item)| (Completion::named(name, item.kind, item.path), Some(item.id)));
                    rebound.new.extend(names);
                }
                (None, true) => {}
                (Some((id, path)), false) => {
                    let kind = self.definition(&id).map_or(kind, |definition| definition.kind);
                    (rebound.new).push((Completion::named(written.name, kind, &path), Some(id)));
                }
                (None, false) => {
                    let path = written.path.join("::");
                    rebound.new.push((Completion::named(written.name, kind, &path), None));
                }
            }
        }
        rebound
    }

    /// The definition that the path `path` of an import at `place` names, while `left` reads are left. Its first name can be
    /// that of another import of the text.
    async fn imported<'a>(
        &'a self,
        runtime: &rt::Context,
        holders: &[(usize, u32)],
        place: (&Path, &str, usize),
        tree: &rsc_syntax::SyntaxTree<'_>,
        module: &mut Option<Definition<'a>>,
        (path, left): (&[&str], &mut usize),
    ) -> Option<([u8; 16], String)> {
        *left = left.checked_sub(1)?;
        for path in [path, &members::expanded(tree, place.2, path)] {
            let (first, rest) = path.split_first()?;
            let (holder, _) = self.first(runtime, holders, place, tree, module, first).await;
            if let Some(found) = self.descend(holder, rest) {
                return Some(found);
            }
        }
        None
    }

    /// The saved module that holds byte `at` of `tree`, the open text of `file`, and its saved file.
    async fn cursor(
        &self,
        runtime: &rt::Context,
        holders: &[(usize, u32)],
        (file, tree): (&Path, &rsc_syntax::SyntaxTree<'_>),
        at: usize,
    ) -> (Option<Definition<'_>>, Option<Saved>) {
        if holders.is_empty() {
            return (None, None);
        }
        let (_, read) = runtime.read(file.to_owned()).await;
        let Some(saved) = read.ok().and_then(|(_, bytes)| bytes) else {
            return (None, None);
        };
        let at = match *saved == *tree.source() {
            true => enclosed(tree, tree, at),
            false => enclosed(&rsc_syntax::parse(&saved, tree.edition()), tree, at),
        };
        let ends = common(&saved, tree.source());
        (self.module(holders, at), Some((saved, at, ends)))
    }

    /// The definition with the `DefPathHash` `id`.
    fn definition(&self, id: &[u8; 16]) -> Option<Definition<'_>> {
        (self.api.values().map(|api| &**api).chain(self.collected()))
            .flat_map(|collected| collected.definitions())
            .find(|definition| definition.id == *id)
    }

    /// Whether the crate of the results `holders` has the `std` that rustc injects, and the root of that crate or of
    /// `core` with the prelude module of `edition`. A crate without that `std` is `no_std`. `None` when the store lacks
    /// the public names of the standard library.
    fn prelude(&self, holders: &[(usize, u32)], edition: Edition) -> (bool, Option<Prelude<'_>>) {
        let std = holders.is_empty()
            || (holders.iter())
                .filter_map(|&(unit, _)| self.known.get(unit)?.collected())
                .any(|collected| {
                    (collected.definitions())
                        .any(|definition| definition.local && definition.kind == "crate" && definition.name == "std")
                });
        let name = if std { "std" } else { "core" };
        let root = (self.externs.iter().flatten())
            .find(|(extern_name, _)| extern_name == name)
            .and_then(|(_, library)| Some(self.library(name, library)?.1));
        let year = match edition {
            Edition::E2015 => "rust_2015",
            Edition::E2018 => "rust_2018",
            Edition::E2021 => "rust_2021",
            Edition::E2024 => "rust_2024",
        };
        let prelude = root.map(|root| {
            (
                root,
                self.descend(Some((root.id, root.path.to_owned())), &["prelude", year]),
            )
        });
        (std, prelude)
    }

    /// The names of the crate `name` in `library`, with its root module. `None` when the store lacks them.
    fn library(&self, name: &str, library: &Library) -> Option<(&Collected, Definition<'_>)> {
        match library {
            Library::Names(dir) => {
                let api = self.api.get(dir)?;
                Some((api, root(api, name)?))
            }
            Library::Member(unit) => {
                let facts = self.known.get(*unit)?.collected()?;
                Some((facts, own(facts)?))
            }
        }
    }

    /// The module of the crate whose body holds byte `at` of the saved file that `holders` hold: the innermost one, else
    /// the outermost one in that file, as for a byte after the last token of a module file. The first result gives it, as
    /// it gives each local, because a definition has another `DefPathHash` in each compile of its crate.
    fn module(&self, holders: &[(usize, u32)], at: usize) -> Option<Definition<'_>> {
        let at = u32::try_from(at).ok()?;
        let modules: Vec<(Definition<'_>, Place)> = (holders.iter())
            .filter_map(|&(unit, index)| {
                let collected = self.known.get(unit)?.collected()?;
                let modules = (collected.definitions()).filter_map(move |definition| {
                    let head = definition.head.filter(|head| head.file == index)?;
                    (definition.local && definition.kind == "module").then_some((definition, head))
                });
                Some(modules)
            })
            .flatten()
            .collect();
        let size = |(_, head): &&(Definition<'_>, Place)| head.end - head.start;
        (modules.iter())
            .filter(|(_, head)| head.start <= at && at <= head.end)
            .min_by_key(size)
            .or_else(|| modules.iter().rev().max_by_key(size))
            .map(|&(definition, _)| definition)
    }

    /// The module that holds `module`, in the results `holders`.
    fn parent(&self, holders: &[(usize, u32)], module: Definition<'_>) -> Option<Definition<'_>> {
        let (parent, _) = module.path.rsplit_once("::")?;
        (holders.iter())
            .filter_map(|&(unit, _)| self.known.get(unit)?.collected())
            .flat_map(|collected| collected.definitions())
            .find(|definition| definition.local && definition.kind == "module" && definition.path == parent)
    }

    /// The definition that `name` names in the saved file of index `index` of `local`: the target of a reference with
    /// that name, such as the last name of a `use` item.
    async fn resolved(
        &self,
        runtime: &rt::Context,
        local: Option<&Collected>,
        (file, index): (&Path, u32),
        name: &str,
    ) -> Option<([u8; 16], String)> {
        let local = local?;
        let (_, read) = runtime.read(file.to_owned()).await;
        let saved = read.ok()?.1?;
        let named = (local.references()).find(|reference| {
            reference.place.file == index
                && saved.get(reference.place.start as usize..reference.place.end as usize) == Some(name.as_bytes())
        })?;
        let Target::Definition(target) = named.target else {
            return None;
        };
        let definition = local.definitions().at(target);
        Some((definition.id, definition.path.to_owned()))
    }

    /// The definition below `holder` that the names `segments` name in turn, as a path names it.
    fn descend(&self, mut holder: Option<([u8; 16], String)>, segments: &[&str]) -> Option<([u8; 16], String)> {
        for segment in segments {
            let (id, path) = holder?;
            let (_, definition) = (self.children(&id, &path).into_iter()).find(|(name, _)| name == segment)?;
            holder = Some((definition.id, definition.path.to_owned()));
        }
        holder
    }

    /// The names below the definition `id` with the path `path`: each export of it in the public names and in the facts,
    /// and each local definition whose path is `path` with one more name. A module of a member crate exports each name
    /// that it binds. An `extern crate` item, such as the `std` that rustc injects, is no such name.
    fn children(&self, id: &[u8; 16], path: &str) -> Vec<(&str, Definition<'_>)> {
        let mut found = Vec::new();
        for collected in self.api.values().map(|api| &**api).chain(self.collected()) {
            let holders: Vec<u32> = (0..)
                .zip(collected.definitions())
                .filter(|(_, definition)| definition.id == *id)
                .map(|(index, _)| index)
                .collect();
            if holders.is_empty() {
                continue;
            }
            let exports = (collected.exports()).filter(|export| holders.contains(&export.parent));
            found.extend(exports.map(|export| (export.name, collected.definitions().at(export.target))));
            let below = (collected.definitions()).filter(|definition| {
                definition.local
                    && !definition.name.is_empty()
                    && !matches!(
                        definition.kind,
                        "type-parameter" | "const-parameter" | "field" | "crate" | "other"
                    )
                    && (definition.path.strip_suffix(definition.name)).and_then(|parent| parent.strip_suffix("::"))
                        == Some(path)
            });
            found.extend(below.map(|definition| (definition.name, definition)));
        }
        found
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

/// Where a name with no path stands in an open document.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spot {
    /// No name completes: in a comment, a literal or a lifetime, after `.` or `::`, or where the name is new.
    Nothing,
    /// The start of an item outside a function body. A keyword or a macro completes.
    Item,
    /// Another place outside a function body, such as a type.
    Outside,
    /// A function body.
    Body,
}

/// Where the name from byte `start` to byte `at` of `tree` stands. A function body holds it when `body`.
fn spot(tree: &rsc_syntax::SyntaxTree<'_>, (start, at): (usize, usize), body: bool) -> Spot {
    let source = tree.source();
    // The two last tokens before the name, without white space and comments.
    let mut before: [Option<&[u8]>; 2] = [None, None];
    for (kind, range) in tree.root().tokens() {
        if range.start >= at {
            break;
        }
        let text = matches!(
            kind,
            Kind::LineComment(_) | Kind::BlockComment(_) | Kind::Literal(_) | Kind::Lifetime | Kind::RawLifetime
        );
        if text && at <= range.end {
            return Spot::Nothing;
        }
        if range.end <= start && !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)) {
            before = [before[1], source.get(range)];
        }
    }
    match before {
        [Some(b"let"), Some(b"mut")]
        | [
            _,
            Some(b"fn" | b"struct" | b"enum" | b"union" | b"trait" | b"type" | b"mod" | b"const" | b"static" | b"let"),
        ]
        | [Some(b":"), Some(b":")] => Spot::Nothing,
        // A member after `.` is not a range after `..`.
        [previous, Some(b".")] if !matches!(previous, Some(b".")) => Spot::Nothing,
        _ if body => Spot::Body,
        [_, None | Some(b";" | b"{" | b"}" | b"]" | b"pub")] => Spot::Item,
        _ => Spot::Outside,
    }
}

/// The namespace of a kind of name: a name hides each later name of its namespace.
fn namespace(kind: &str) -> u8 {
    match kind {
        "macro" => 2,
        "local" | "keyword" | "function" | "method" | "constant" | "static" | "variant" | "const-parameter" => 1,
        _ => 0,
    }
}

/// How `name` matches `query`, which is in lower case, when it holds the letters of `query` in order in any case: 0 for
/// an equal name, 1 for a name that starts with it, 2 for another.
fn rank(query: &str, name: &str) -> Option<u8> {
    let name = name.to_lowercase();
    let mut letters = name.chars();
    let ordered = query.chars().all(|letter| letters.any(|other| other == letter));
    ordered.then(|| u8::from(name != query) + u8::from(!name.starts_with(query)))
}

/// [`rank`] of the name `name` of an item that is not in scope, for the letters `typed`, which `query` has in lower case.
/// There are many such items. So each letter follows the letter before it or starts a word of the name, and fewer than
/// three letters match only the start of the name. With an upper-case letter in `typed`, each letter has its case. `cut`
/// tells that a name needs more letters.
fn distant((typed, query): (&str, &str), name: &str, cut: &Cell<bool>) -> Option<u8> {
    let rank = rank(query, name).filter(|_| !query.is_empty())?;
    let letters: Vec<char> = name.chars().collect();
    let cased = typed.contains(char::is_uppercase);
    let same = |at: usize, letter: char| {
        let own = letters.get(at);
        own.is_some_and(|&own| own == letter || !cased && own.to_lowercase().eq([letter]))
    };
    let upper = |at: usize| letters.get(at).is_some_and(|letter| letter.is_uppercase());
    // The last capital of `HTTPServer` starts its second word, and no other letter of `PATH` starts one.
    let starts = |&at: &usize| {
        let word = |at: usize| !upper(at - 1) || letters.get(at + 1).is_some_and(|next| next.is_lowercase());
        at == 0 || letters[at - 1] == '_' || upper(at) && word(at)
    };
    // The places after the last letter that matched.
    let mut ends = Vec::new();
    for (index, letter) in typed.chars().enumerate() {
        let first = ends.iter().min().copied().unwrap_or(0);
        let words = (first..letters.len()).filter(starts);
        let next: BTreeSet<usize> = (ends.iter().copied().filter(|_| index > 0).chain(words))
            .filter(|&at| same(at, letter))
            .map(|at| at + 1)
            .collect();
        if next.is_empty() {
            return None;
        }
        ends = next.into_iter().collect();
    }
    let short = rank == 2 && typed.chars().nth(2).is_none();
    cut.set(cut.get() || short);
    (!short).then_some(rank)
}

/// What tells the names of a crate that a unit links.
#[derive(Clone, Debug)]
enum Library {
    /// The directory of its public names ([`api::open`]).
    Names(PathBuf),
    /// The facts of the member with this unit, which hold each name of each module.
    Member(usize),
}

/// The crates that each unit of a plan can name, by their extern names.
type Externs = Vec<Vec<(String, Library)>>;
/// The root of a crate of the standard library, and the `DefPathHash` and path of its prelude module of an edition.
type Prelude<'f> = (Definition<'f>, Option<([u8; 16], String)>);
/// The decoded public names of each file.
type Decoded = BTreeMap<PathBuf, Arc<Collected>>;

/// What the public names of a plan need: the extern name and the library unit of each library that each member links,
/// the library units that each unit links, the crate name of each unit, and whether it is a member.
struct Linked {
    externs: Vec<Vec<(String, usize)>>,
    links: Vec<Vec<usize>>,
    crates: Vec<String>,
    members: Vec<bool>,
}

impl Linked {
    fn of(units: &plan::Units, names: &crate::model::Interner) -> Self {
        fn linked(unit: &plan::Unit) -> impl Iterator<Item = (crate::model::Sym, usize)> + '_ {
            (unit.inputs.iter()).filter_map(|input| match *input {
                plan::Input::Link { name, unit: library } => Some((name, library.index())),
                _ => None,
            })
        }
        let externs = (units.units.iter())
            .map(|unit| match unit.member() {
                true => (linked(unit))
                    .map(|(name, library)| (names.text(name).replace('-', "_"), library))
                    .collect(),
                false => Vec::new(),
            })
            .collect();
        Self {
            externs,
            members: units.units.iter().map(plan::Unit::member).collect(),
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
/// one that it lacks. A library that is no member takes the directory of its `.rmeta` in the result of its producer of
/// `producers`. `held` gives the names that an earlier read opened, because the store never changes them.
fn public(
    store: &Store,
    collector: Option<&crate::digest::B3>,
    (linked, producers): (&Linked, &[Option<crate::digest::B3>]),
    mut held: Decoded,
) -> (Externs, Decoded, Vec<api::Job>) {
    let Some(collector) = collector else {
        return (vec![Vec::new(); linked.externs.len()], BTreeMap::new(), Vec::new());
    };
    // The output directory of the result of each unit, and its `.rmeta`. A proc macro has none.
    let results: Vec<_> = (producers.iter())
        .map(|producer| {
            let result = store.read_result(producer.as_ref()?).ok()??;
            Some((store.path(&result.dir), api::rmeta(&result.artifacts).cloned()))
        })
        .collect();
    let sysroot = store.toolchains(&api::dir(collector, None));
    let dir = |library: usize| {
        let (_, digest) = results.get(library)?.as_ref()?.1.as_ref()?;
        Some(store.toolchains(&api::dir(collector, Some(digest))))
    };
    let externs: Externs = (linked.externs.iter())
        .map(|externs| {
            let libraries = externs.iter().filter_map(|(name, library)| {
                let member = linked.members[*library].then_some(Library::Member(*library));
                Some((name.clone(), member.or_else(|| dir(*library).map(Library::Names))?))
            });
            let sysroot = |name: &str| (name.to_owned(), Library::Names(sysroot.clone()));
            libraries
                .chain(["alloc", "core", "proc_macro", "std"].map(sysroot))
                .collect()
        })
        .collect();
    let mut api = BTreeMap::new();
    let mut jobs = Vec::new();
    let libraries = linked.externs.iter().flatten().map(|&(_, library)| library);
    let libraries = libraries.filter(|&library| !linked.members[library]).map(Some);
    for library in std::iter::once(None).chain(libraries) {
        let Some(names) = library.map_or_else(|| Some(sysroot.clone()), dir) else {
            continue;
        };
        if api.contains_key(&names) || jobs.iter().any(|job: &api::Job| job.dir() == names) {
            continue;
        }
        match held.remove(&names).or_else(|| api::open(&names).map(Arc::new)) {
            Some(opened) => drop(api.insert(names, opened)),
            None if api::failed(&names).exists() => {}
            None => jobs.extend(match library {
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
            }),
        }
    }
    (externs, api, jobs)
}

/// The root module of the crate of the facts `collected`.
fn own(collected: &Collected) -> Option<Definition<'_>> {
    (collected.definitions()).find(|definition| definition.local && !definition.path.contains("::"))
}

/// The root module of the crate `name` in the public names `api`: the only crate there, or the one with that name.
fn root<'a>(api: &'a Collected, name: &str) -> Option<Definition<'a>> {
    let mut roots =
        (api.definitions()).filter(|definition| definition.kind == "module" && !definition.path.contains("::"));
    let first = roots.next()?;
    match roots.next() {
        None => Some(first),
        Some(second) => [first, second].into_iter().chain(roots).find(|root| root.path == name),
    }
}

/// The names of the path before the name at byte `at` of `text`.
fn segments(text: &str, at: usize) -> Vec<&str> {
    let end = at.min(text.len());
    qualified(text, name_start(text.as_bytes(), end)..end).map_or_else(Vec::new, |(segments, _)| segments)
}

/// The path before the current name and its typed prefix, separated by `::`.
fn qualified(text: &str, Range { start, end }: Range<usize>) -> Option<(Vec<&str>, &str)> {
    let bytes = text.as_bytes();
    let mut segments = Vec::new();
    let mut cursor = start;
    while text.get(..cursor)?.ends_with("::") {
        let segment_end = cursor - 2;
        cursor = name_start(bytes, segment_end);
        if cursor == segment_end {
            break;
        }
        segments.push(text.get(cursor..segment_end)?);
    }
    segments.reverse();
    (!segments.is_empty())
        .then(|| Some((segments, text.get(start..end)?)))
        .flatten()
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
    (units, lowering): (&plan::Units, &crate::toolchain::Lowering),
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
/// What a search for imports reads: the saved files, and how each open document differs from its saved file.
type Sources<'s> = (&'s rt::Context, &'s Changes);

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

/// The length of the equal start and of the equal end of `saved` and `text`, which do not overlap.
fn common(saved: &[u8], text: &[u8]) -> (usize, usize) {
    let head = saved.iter().zip(text).take_while(|(a, b)| a == b).count();
    let tail = (saved[head..].iter().rev())
        .zip(text[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (head, tail)
}

/// The end of the module of `saved` that the names of the inline modules around byte `at` of `tree` name. A module that
/// `saved` lacks gives the module around it.
fn enclosed(saved: &rsc_syntax::SyntaxTree<'_>, tree: &rsc_syntax::SyntaxTree<'_>, at: usize) -> usize {
    let named = |node: rsc_syntax::SyntaxNode<'_>| match edit::head(node) {
        (b"mod", Some(name)) if node.kind() == NodeKind::Item => Some(name.to_vec()),
        _ => None,
    };
    let around = (tree.root().descendants()).filter(|node| node.range().start < at && at < node.range().end);
    let (mut module, mut end) = (saved.root(), saved.source().len());
    for name in around.filter_map(named) {
        // A module can be in a function body.
        let mut inner = module.child_nodes().chain(module.descendants().skip(1));
        let Some(same) = inner.find(|&node| named(node).as_ref() == Some(&name)) else {
            break;
        };
        (module, end) = (same, same.range().end - 1);
    }
    end
}

/// Each name that the text `tree` binds at byte `at`, and each import with `as _` of its module, with the name `_`.
fn bound<'t>(tree: &'t rsc_syntax::SyntaxTree<'_>, at: usize) -> Vec<rsc_analysis::Written<'t>> {
    let text = std::str::from_utf8(tree.source()).unwrap_or_default();
    let unnamed = uses::Uses::of(tree, text, at).unnamed().into_iter();
    let unnamed = unnamed.map(|path| rsc_analysis::Written {
        name: "_",
        keyword: "use",
        path,
        global: false,
        block: false,
    });
    rsc_analysis::written(tree.root(), at)
        .into_iter()
        .chain(unnamed)
        .collect()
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
