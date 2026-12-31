//! The answers that need the types of the open text, from the type engine of rsc: the names that complete a name
//! ([`super::names`]), the definitions of the type of a name, and what a name names when the facts do not tell it. One
//! thread has the definitions of the crate of the last document that asked. It reads each file without the code of its
//! functions, so most edits change no definition, and a question gives new types only to the item around its cursor.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::BTreeMap,
    fs,
    hash::BuildHasher,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use rsc_analysis::{
    draft::{self, Defined, Draft, Drafts, Named, Spot, What},
    outline,
    store::Kind as Of,
};
use rsc_syntax::{Kind, SyntaxTree};
use tokio::sync::{Mutex, mpsc, oneshot};

use super::{
    Answer, Asked, Changes, Definition, Facts, Known, Located, Open, Target, binding, edit, edit_of, name_start,
    names::kind, opened, placed, shown, signature::head,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::At,
    evidence::collected::{Collected, File as Lines},
    model::hash::{FastMap, FastState},
    ops::editor::syntax::{Document, Revision},
    plan::{Lowered, Plan},
    project::{
        self,
        lint::record::{self, Code},
    },
    sys::{fs::normal, rt},
    toolchain::Mode,
};

/// The stack of the thread, as that of each other thread that reads source.
const STACK: usize = 8 * 1024 * 1024;
/// The thread rebuilds its definitions after this many iterations, including the first read, saves and retries.
const QUESTIONS: usize = 4096;

/// The number of times that each name follows a `.` or a `::`, and that of each `Type::name`, by the hash of the text.
#[derive(Default)]
pub(super) struct Counts(FastMap<u64, u32>);

/// A draft with the tree of its file, and the uses of a text in the other files of the crate.
pub(super) type Drawn<'a> = (&'a Draft<'a>, &'a SyntaxTree<'a>, &'a dyn Fn(&str) -> u32);
/// What a question asks. It tells whether it has its answer.
type Ask = Box<dyn FnMut(&mut Drafts<'_>, Drawn<'_>) -> bool + Send>;

/// What the thread takes.
#[derive(Default)]
struct Question {
    /// The new text of each other open document. `None` for one that closed.
    texts: Vec<(PathBuf, Option<String>)>,
    /// A saved file can have new bytes.
    saved: bool,
    /// The file of a draft, its text, the bytes of the name at the cursor there, and what to ask.
    draft: Option<(PathBuf, Input, Range<usize>, Ask)>,
}

enum Input {
    Text(String),
    Parsed(Arc<Revision>),
}

/// The thread with the definitions of one crate. It ends when its host drops the sender.
pub(super) struct Thread {
    /// The unit of the crate, until another plan or another check gives the facts.
    pub(super) unit: Option<usize>,
    code: Code,
    places: record::Places,
    /// The root of the project and the store. Two checkouts of one project have the same `code`.
    place: (PathBuf, PathBuf),
    /// One question can wait while the worker answers another.
    questions: mpsc::Sender<Question>,
    /// The number of the last text of each open document that the thread has, or 0 for the text of a draft.
    sent: BTreeMap<PathBuf, u64>,
}

/// A file of the crate, as the thread read it.
struct File {
    /// The digest of its saved bytes. The text of an open document has none.
    digest: Option<B3>,
    outline: Arc<Vec<u8>>,
    uses: Counts,
}

/// The files that the crate asks for, by their absolute paths. A file that does not exist is `None`.
struct Files {
    edition: rsc_syntax::Edition,
    /// The text of each open document but that of the draft.
    open: BTreeMap<PathBuf, String>,
    read: BTreeMap<PathBuf, Option<File>>,
    /// Uses in the current modules. An edit to a body can change these without changing any definition.
    all: Counts,
    /// Only paths that the next read requests can return to `read`. This includes missing module candidates.
    previous: BTreeMap<PathBuf, Option<File>>,
    /// The last file that no `mod` item of the crate named, and the files that got such an item for it.
    shown: (PathBuf, Vec<PathBuf>),
}

/// Gives `take` each name of a file, as `name` and as `Type::name`, with its first byte and whether a `.` or a `:` stands
/// before it.
pub(super) fn words(tree: &SyntaxTree<'_>, mut take: impl FnMut(&[u8], usize, bool)) {
    let (source, mut last, mut follows) = (tree.source(), 0..0, false);
    for (kind, range) in tree.root().tokens() {
        match kind {
            Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_) => continue,
            Kind::Ident | Kind::Keyword => {
                let path = source.get(last.end..range.start) == Some(b"::");
                let whole = path.then_some(last.start..range.end);
                for text in [Some(range.clone()), whole].into_iter().flatten() {
                    take(source.get(text).unwrap_or_default(), range.start, follows);
                }
                last = range;
            }
            _ => {}
        }
        follows = matches!(kind, Kind::Punct(b'.' | b':'));
    }
}

impl Counts {
    fn of(tree: &SyntaxTree<'_>) -> Self {
        let mut counts = Self::default();
        words(tree, |name, _, follows| {
            if follows {
                counts.add(name);
            }
        });
        counts
    }

    fn include(&mut self, file: &Self) {
        for (&name, &count) in &file.0 {
            *self.0.entry(name).or_default() += count;
        }
    }

    fn replace(&mut self, old: &mut Self, new: Self) {
        if old.0 != new.0 {
            self.include(&new);
            for (name, count) in std::mem::replace(old, new).0 {
                let total = self.0.get_mut(&name).expect("the crate includes the previous uses");
                *total -= count;
                if *total == 0 {
                    self.0.remove(&name);
                }
            }
        }
    }

    pub(super) fn add(&mut self, name: &[u8]) {
        *self.0.entry(Self::key(name)).or_default() += 1;
    }

    pub(super) fn count(&self, name: &str) -> u32 {
        self.0.get(&Self::key(name.as_bytes())).copied().unwrap_or_default()
    }

    pub(super) fn key(name: &[u8]) -> u64 {
        FastState::default().hash_one(name)
    }
}

/// The byte of the file `tree` that its outline has at byte `at`.
fn unfolded(tree: &SyntaxTree<'_>, at: usize) -> usize {
    let hidden = draft::code(tree).into_iter();
    hidden.fold(at, |at, part| if part.start <= at { at + part.len() } else { at })
}

/// The files that can have the `mod` item of `file` or of a module around it, the nearest first, each with the name in
/// that item.
fn parents(file: &Path) -> impl Iterator<Item = (PathBuf, &str)> {
    let modules = file.ancestors().skip(usize::from(file.ends_with("mod.rs")));
    let modules = modules.filter_map(|path| Some((path.parent()?, path.file_stem()?.to_str()?)));
    modules.flat_map(|(dir, module)| {
        let near = ["mod.rs", "lib.rs", "main.rs"].map(|name| dir.join(name));
        let files = [dir.with_extension("rs")].into_iter().chain(near);
        files.map(move |file| (file, module))
    })
}

impl Files {
    /// The outline of the file at `path`.
    fn load(&mut self, path: PathBuf) -> Option<Arc<Vec<u8>>> {
        if let Some(file) = self.previous.remove(&path) {
            self.read.insert(path.clone(), file);
        } else if !self.read.contains_key(&path) {
            self.read.insert(path.clone(), None);
            self.take(&path);
        }
        Some(Arc::clone(&self.read.get(&path)?.as_ref()?.outline))
    }

    /// Reads the file at `path` again. True when it has another outline. A file that is not whole keeps the outline
    /// before it.
    fn take(&mut self, path: &Path) -> bool {
        let (text, digest) = match self.open.get(path) {
            Some(text) => (Some(Cow::Borrowed(text.as_bytes())), None),
            None => {
                let text = fs::read(path).ok();
                let digest = text.as_deref().map(B3::of);
                (text.map(Cow::Owned), digest)
            }
        };
        let held = self.read.get_mut(path).and_then(Option::as_mut);
        if digest.is_some() && held.as_ref().is_some_and(|held| held.digest == digest) {
            return false;
        }
        let Some(text) = text else {
            return self.read.get_mut(path).is_some_and(|file| file.take().is_some());
        };
        let tree = rsc_syntax::parse(&text, self.edition);
        if held.is_some() && !draft::whole(&tree) {
            return false;
        }
        let outline = outline(&text, &draft::code(&tree));
        let uses = Counts::of(&tree);
        if let Some(held) = held
            && *held.outline == outline
        {
            held.digest = digest;
            self.all.replace(&mut held.uses, uses);
            return false;
        }
        let file = File {
            digest,
            outline: Arc::new(outline),
            uses,
        };
        self.read.insert(path.to_owned(), Some(file));
        true
    }

    /// Takes the changes of other files that come with `question`. True when the crate has other definitions.
    fn changed(&mut self, question: &mut Question) -> bool {
        let mut paths = Vec::new();
        for (path, text) in std::mem::take(&mut question.texts) {
            match text {
                Some(text) => drop(self.open.insert(path.clone(), text)),
                None => drop(self.open.remove(&path)),
            }
            paths.extend(self.read.contains_key(&path).then_some(path));
        }
        if std::mem::take(&mut question.saved) {
            let saved = |file: &Option<File>| file.as_ref().is_none_or(|file| file.digest.is_some());
            paths.extend((self.read.iter().filter(|(_, file)| saved(file))).map(|(path, _)| path.clone()));
        }
        // The `mod` items for the file of another draft go.
        if question.draft.as_ref().is_some_and(|draft| draft.0 != self.shown.0) {
            paths.append(&mut self.shown.1);
        }
        let mut changed = false;
        for path in paths {
            changed |= self.take(&path);
        }
        changed
    }

    /// Takes the outline of a draft of the file at `path` with the tree `tree`. True when it is another one.
    fn hold(&mut self, path: &Path, tree: &SyntaxTree<'_>, outline: &[u8]) -> bool {
        let Some(held) = self.read.get_mut(path).and_then(Option::as_mut) else {
            return false;
        };
        let new = *held.outline != outline;
        if new {
            *held = File {
                digest: None,
                outline: Arc::new(outline.to_vec()),
                uses: Counts::of(tree),
            };
        }
        new
    }

    /// Gives a file of the crate the `mod` item of `file`, which a `cfg` hides or nobody wrote yet, or that of a module
    /// around it. True when another file got one.
    fn show(&mut self, file: &Path) -> bool {
        file.clone_into(&mut self.shown.0);
        parents(file).any(|(path, module)| {
            let item = format!("\nmod {module};\n");
            let held = self.read.get_mut(&path).and_then(Option::as_mut);
            let held = held.filter(|held| !held.outline.ends_with(item.as_bytes()));
            // The name of a file can be no name of a module.
            let valid = || {
                rsc_syntax::parse(item.as_bytes(), self.edition)
                    .diagnostics()
                    .is_empty()
            };
            let Some(held) = held.filter(|_| valid()) else {
                return false;
            };
            held.digest = None;
            Arc::make_mut(&mut held.outline).extend_from_slice(item.as_bytes());
            // The same hidden module can need the same parent again after an edit of that parent.
            if !self.shown.1.contains(&path) {
                self.shown.1.push(path);
            }
            true
        })
    }
}

/// Answers the questions about the crate `code` of the project at `root`. It reads the crate before the first one, and again
/// for a question whose draft has other definitions. While the user writes one item, the definitions before it answer.
fn serve(code: &Code, (root, store): (&Path, &Path), questions: &mut mpsc::Receiver<Question>) {
    let (types, _) = code.linked(store);
    let edition = code.syntax();
    let mut files = RefCell::new(Files {
        edition,
        open: BTreeMap::new(),
        read: BTreeMap::new(),
        all: Counts::default(),
        previous: BTreeMap::new(),
        shown: (PathBuf::new(), Vec::new()),
    });
    let mut next = Some(Question::default());
    while next.is_some() && !questions.is_closed() {
        files.get_mut().previous = std::mem::take(&mut files.get_mut().read);
        let load = |path: &Path| files.borrow_mut().load(normal(&root.join(path)));
        code.read(store, types.clone(), load, |_, source, types| {
            let files = &mut *files.borrow_mut();
            files.previous.clear();
            let names = source.files().map(|name| (code.file(root, name), name));
            let names: BTreeMap<PathBuf, &str> = names.collect();
            files.all.0.clear();
            for file in files.read.values().flatten() {
                files.all.include(&file.uses);
            }
            let set = |name: &str, value: Option<&str>| code.holds(name, value);
            let mut drafts = Drafts::new(source, types, &set);
            for _ in 0..QUESTIONS {
                let Some(mut question) = next.take() else { return };
                let changed = files.changed(&mut question);
                let new = question.draft.as_mut().and_then(|(file, text, cursor, ask)| {
                    let Some(name) = names.get(file) else {
                        return Some(files.show(file));
                    };
                    let input = match text {
                        Input::Text(text) => draft::File::Text(text, edition),
                        Input::Parsed(revision) => draft::File::Revision(revision.parsed()?),
                    };
                    Draft::read(name, input, cursor.clone(), &set, |draft, tree| {
                        let held = files.read.get(file).and_then(Option::as_ref);
                        let held = held.filter(|held| !changed && draft.continues(&held.outline));
                        let answered = held.is_some_and(|held| {
                            let uses = |name: &str| files.all.count(name) - held.uses.count(name);
                            ask(&mut drafts, (draft, tree, &uses))
                        });
                        let outline = draft.outline().filter(|_| !answered);
                        outline.is_some_and(|outline| files.hold(file, tree, outline))
                    })
                });
                if changed || new == Some(true) {
                    next = Some(question);
                    return;
                }
                // The end of a question without an answer tells its host that nothing comes.
                drop(question);
                // The connection deadline drops the sender. Discard outstanding drafts on disconnect.
                next = questions.blocking_recv().filter(|_| !questions.is_closed());
            }
        });
    }
}

impl Facts {
    /// The units whose crate has a module in `file`. The facts of a crate also name files of other crates.
    fn owners(&self, file: &Path) -> impl Iterator<Item = usize> {
        let holders = self.files.get(file).into_iter().flatten();
        let own = holders.filter(|&&(unit, index)| {
            let module = |held: Definition<'_>| {
                held.local && held.kind == "module" && held.head.is_some_and(|head| head.file == index)
            };
            let facts = self.known.get(unit).and_then(Known::collected);
            facts.is_some_and(|facts| facts.definitions().any(module))
        });
        own.map(|&(unit, _)| unit)
    }

    /// The units whose crate has `file`, else those of the nearest file that can have its `mod` item. A `cfg` can hide that
    /// item, and a new file can have none yet.
    fn units(&self, file: &Path) -> Vec<usize> {
        let own: Vec<usize> = self.owners(file).collect();
        if !own.is_empty() {
            return own;
        }
        let known = parents(file).filter(|(path, _)| self.owners(path).next().is_some());
        let known: Vec<_> = known.collect();
        // A package can have a library and a program in one directory.
        let names = |(path, module): &&(PathBuf, &str)| {
            fs::read_to_string(path).is_ok_and(|text| text.contains(&format!("mod {module};")))
        };
        let parent = known.iter().find(names).or_else(|| known.first());
        parent.map_or_else(Vec::new, |(path, _)| self.owners(path).collect())
    }

    /// Whether no edit of a document of another crate can change a type in `document`. The types of that crate come from
    /// its last check.
    fn exact(&self, document: (&Path, &str)) -> bool {
        let own = |unit| self.owners(document.0).any(|own| own == unit);
        let mut others = self.changing(document, true, &[]);
        others.all(|path| self.owners(path).any(own))
    }

    /// The thread with the definitions of the crate that holds `file`, which this call starts when another crate has it.
    /// `None` when no unit can have that file, when the standard record is absent, or when a save cannot start a worker.
    pub(super) async fn thread(&mut self, runtime: &rt::Context, file: &Path, wait: bool) -> Option<&mut Thread> {
        let held = self
            .thread
            .as_ref()
            .is_some_and(|thread| thread.drew(file) || self.owners(file).any(|unit| Some(unit) == thread.unit));
        if !held {
            let units = self.units(file);
            let (root, request, _) = self.key.clone()?;
            let plan = Plan::key(&root, &request, Mode::Check);
            let plan = self.engine.get::<Plan>(runtime, &plan).await.ok()?;
            let lowering = (root.clone(), request, Mode::Check);
            let lowering = self.engine.get::<Lowered>(runtime, &lowering).await.ok()?;
            // The test compile of a crate also has the items of its tests.
            let unit = units.into_iter().max_by_key(|&unit| plan.units[unit].harness)?;
            let known = &self.known;
            let script = |run: u32| {
                let (unit, _) = lowering.unit(run as usize);
                let (found, dir) = known.get(unit)?.record.run.clone()?;
                Some((Arc::new(found), dir))
            };
            let cx = &mut At {
                runtime,
                engine: &mut self.engine,
            };
            let (plan, store) = ((&*plan, &*lowering), self.store.as_path());
            let records = record::records(cx, &root, plan, store, vec![unit], &script)
                .await
                .ok()?;
            let code = Code::of(&self.engine.names().read(), plan, &records, unit, &script);
            let code = code.filter(Code::typed).map(Code::tested);
            let place = (self.root.clone(), self.store.clone());
            // The same crate can have new files. A thread that ended takes no question.
            let saved = Question {
                saved: true,
                ..Question::default()
            };
            let kept = (self.thread.take()).filter(|thread| {
                Some(&thread.code) == code.as_ref() && thread.place == place && thread.questions.try_send(saved).is_ok()
            });
            self.thread = match (kept, code) {
                (Some(thread), _) => Some(Thread {
                    unit: Some(unit),
                    places: records.places,
                    ..thread
                }),
                (None, Some(code)) => Thread::start(unit, code, place, records.places, wait).await,
                (None, None) => None,
            };
        }
        self.thread.as_mut()
    }

    /// What `ask` gives for the text `text` of `file` with the name at `cursor`, among the documents `open`. `None` when
    /// no thread has the crate of `file`. The deadline of the request bounds the wait.
    pub(super) async fn drafted<T: Send + 'static>(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        document: (&Path, &str, Option<&Document<'_>>),
        cursor: Range<usize>,
        ask: impl FnMut(&mut Drafts<'_>, Drawn<'_>) -> Option<T> + Send + 'static,
    ) -> Option<T> {
        let thread = self.thread(runtime, document.0, true).await?;
        let answer = thread.ask(open, document, cursor, ask).await?;
        answer.await.ok()
    }
}

impl Thread {
    /// Whether the last draft was one of `file`, in the crate that the current facts have.
    pub(super) fn drew(&self, file: &Path) -> bool {
        self.unit.is_some() && self.sent.get(file) == Some(&0)
    }

    /// Sends the question of [`Facts::drafted`]. `None` when the thread ended, and the next question starts a new one.
    pub(super) async fn ask<T: Send + 'static>(
        &mut self,
        open: &[Open<'_>],
        (file, text, document): (&Path, &str, Option<&Document<'_>>),
        cursor: Range<usize>,
        mut ask: impl FnMut(&mut Drafts<'_>, Drawn<'_>) -> Option<T> + Send + 'static,
    ) -> Option<oneshot::Receiver<T>> {
        // Admission precedes the copies and every change to `sent`. A cancelled wait leaves the last revision intact.
        let Ok(slot) = self.questions.reserve().await else {
            self.unit = None;
            return None;
        };
        let mut texts = Vec::new();
        self.sent.retain(|path, _| {
            let held = open.iter().any(|(open, ..)| open == path);
            texts.extend((!held).then(|| (path.clone(), None)));
            held
        });
        for &(path, number, text) in open.iter().filter(|(path, ..)| *path != file) {
            if self.sent.insert(path.to_owned(), number) != Some(number) {
                texts.push((path.to_owned(), Some(text.to_owned())));
            }
        }
        self.sent.insert(file.to_owned(), 0);
        let (sent, answer) = oneshot::channel();
        let mut reply = Some(sent);
        let ask: Ask = Box::new(move |drafts, drawn| {
            if reply.as_ref().is_none_or(oneshot::Sender::is_closed) {
                return true;
            }
            let Some(value) = ask(drafts, drawn) else { return false };
            // Cancellation during analysis discards this answer.
            drop(reply.take().map(|sent| sent.send(value)));
            true
        });
        let input = document
            .and_then(|doc| doc.held(file, text.as_bytes(), self.code.syntax()))
            .map_or_else(|| Input::Text(text.to_owned()), |held| Input::Parsed(Arc::clone(held)));
        let question = Question {
            texts,
            saved: false,
            draft: Some((file.to_owned(), input, cursor, ask)),
        };
        slot.send(question);
        Some(answer)
    }

    /// The path in the facts of the definition that has the path `path` in the engine.
    pub(super) fn path(&self, path: &str) -> String {
        match path.strip_prefix("crate") {
            Some(rest) if rest.is_empty() || rest.starts_with("::") => self.code.name.clone() + rest,
            _ => path.to_owned(),
        }
    }

    async fn start(
        unit: usize,
        code: Code,
        place: (PathBuf, PathBuf),
        places: record::Places,
        wait: bool,
    ) -> Option<Self> {
        // Each server owns a process. A cancelled request can drop its facts while its worker still reads a crate.
        // Start the replacement only after that worker releases its records and any queued draft.
        static WORKER: Mutex<()> = Mutex::const_new(());
        // A save only prepares the next request. A request can wait up to its own deadline.
        let worker = if wait {
            WORKER.lock().await
        } else {
            WORKER.try_lock().ok()?
        };
        let (questions, mut next) = mpsc::channel(1);
        let (own, (root, store)) = (code.clone(), place.clone());
        let thread = std::thread::Builder::new()
            .name("sr-types".to_owned())
            .stack_size(STACK);
        // Without a thread, the lists have no types.
        thread
            .spawn(move || {
                serve(&own, (&root, &store), &mut next);
                drop((next, own, root, store, worker));
            })
            .ok()?;
        Some(Self {
            unit: Some(unit),
            code,
            place,
            places,
            questions,
            sent: BTreeMap::new(),
        })
    }
}

/// Whether a `(` stands after the rest of the name at the start of `after`.
pub(super) fn called(after: &str) -> bool {
    let rest = after.trim_start_matches(|letter: char| letter.is_alphanumeric() || letter == '_');
    rest.starts_with('(')
}

/// The end of the name that holds byte `at` of `text`.
fn name_end(text: &str, at: usize) -> usize {
    let rest = text.as_bytes().get(at..).unwrap_or_default();
    at + rest.iter().take_while(|&&byte| super::identifier(byte)).count()
}

impl Facts {
    /// The type of each local of the item around byte `at` of the open `document`, with the place of its name.
    pub(super) async fn locals(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        document: (&Path, &str),
        at: usize,
    ) -> Vec<(Range<usize>, String)> {
        if !self.exact(document) {
            return Vec::new();
        }
        let locals = |drafts: &mut Drafts<'_>, drawn: Drawn<'_>| drafts.locals(drawn.0);
        let found = self
            .drafted(runtime, open, (document.0, document.1, None), at..at, locals)
            .await;
        found.unwrap_or_default()
    }

    /// The place of the name of `defined` in the open or saved text of its file, with that text. `None` for a definition of
    /// a macro or a library without source locations.
    pub(super) async fn written<'t>(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'t>],
        defined: &Defined,
    ) -> Option<(super::Text<'t>, Located)> {
        let thread = self.thread.as_mut()?;
        let spot = defined.place.as_ref()?;
        let (file, at) = match spot {
            Spot::Crate(file, at) => (thread.code.file(&self.root, file), *at),
            Spot::Record(name, row) => thread.places.find(runtime, &self.store, name, *row).await?,
        };
        let source = super::text(runtime, open, &file).await?;
        let text = source.utf8()?;
        let range = match spot {
            Spot::Crate(..) => {
                let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(self.edition(&file)));
                let start = unfolded(&tree, at);
                tree.root().tokens().find(|(_, range)| range.start == start)?.1
            }
            // A record gives a byte in the saved source, before any edit of an open document.
            Spot::Record(..) => {
                if matches!(source, super::Text::Open(_)) && super::text(runtime, &[], &file).await?.utf8()? != text {
                    return None;
                }
                self.library_token(&file, text, at)?
            }
        };
        let name = text.get(range.clone())?.trim_start_matches("r#");
        // The file can have new bytes since the thread read it.
        let same = defined.path.rsplit("::").next() == Some(name);
        let place = Located::of(file, range, &Lines::of(text)?).filter(|_| same)?;
        Some((source, place))
    }

    /// The definition that has the path `path` in the engine and a kind of `kinds`, in the public names or in the facts.
    /// Two impls of a type can give a path two definitions, and then nothing tells which one it is.
    pub(super) fn known(&self, path: &str, kinds: &[&str]) -> Option<(&Collected, u32)> {
        let path = self.thread.as_ref()?.path(path);
        let mut sources = self.api.values().map(|api| &**api).chain(self.collected());
        sources.find_map(|source| {
            let named = |held: Definition<'_>| held.path == path && kinds.contains(&held.kind);
            let mut found = (0..).zip(source.definitions()).filter(|(_, held)| named(*held));
            let (index, first) = found.next()?;
            (found.all(|(_, other)| other.name_place == first.name_place)).then_some((source, index))
        })
    }

    /// The place of the name of `defined`, of a kind of `kinds`, in the open or saved text of its file. `None` when this
    /// host does not have that file, or when an edit can change the place.
    async fn place_of(
        &mut self,
        runtime: &rt::Context,
        (open, changes): (&[Open<'_>], &Changes),
        defined: &Defined,
        kinds: &[&str],
    ) -> Option<Located> {
        if let Some((_, place)) = self.written(runtime, open, defined).await {
            return Some(place);
        }
        let (collected, index) = self.known(&defined.path, kinds)?;
        placed(changes, self.definition_place(runtime, collected, index).await?)
    }

    /// The definition or the hover of the name at byte `at` of the open `file`, for a name that the facts do not tell.
    /// `None` when the engine does not know it.
    pub(super) async fn named(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, at): (&Path, usize),
        asked: Asked,
    ) -> Option<Answer> {
        let text = opened(open, file);
        let name = name_start(text.as_bytes(), at)..name_end(text, at);
        if name.is_empty() || !self.exact((file, text)) {
            return None;
        }
        let hover = matches!(asked, Asked::Hover);
        let ask = move |drafts: &mut Drafts<'_>, drawn: Drawn<'_>| drafts.named(drawn.0, hover);
        let named = self
            .drafted(runtime, open, (file, text, None), name.end..name.end, ask)
            .await?;
        let place = |range| Located::of(file.to_owned(), range, &Lines::of(text)?);
        let mut changes = Changes::new();
        self.drafts(runtime, open, &mut changes).await;
        let text = match named {
            Named::Local(local, _) if !hover => return Some(Answer::Places(vec![place(local)?])),
            Named::Local(local, ty) => binding(text.get(local)?, &ty?),
            Named::Item(defined, what) => {
                let kinds = [Of::Other, Of::Impl].map(|holder| kind(what, holder));
                if !hover {
                    let place = self.place_of(runtime, (open, &changes), &defined, &kinds).await;
                    return Some(Answer::Places(place.into_iter().collect()));
                }
                let own = self.written(runtime, open, &defined).await;
                if let Some((source, place)) = own.filter(|_| what != What::Generic) {
                    let text = source.utf8()?;
                    let edition = self.edition(&place.file);
                    let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(edition));
                    let head = head(&tree, &place.range)?.0;
                    let path = self.thread.as_ref()?.path(&defined.path);
                    shown((kinds[0], &path), Some((text, head)), edition)
                } else {
                    let (collected, index) = self.known(&defined.path, &kinds)?;
                    let item = Target::Definition(index);
                    self.hover(runtime, (open, &changes), collected, item).await.ok()?
                }
            }
        };
        Some(Answer::Hover(Some((place(name)?, text))))
    }

    /// The definition of each type and trait in the type of the name at byte `at` of the open text `text` of `file`, the
    /// outer one first. A marker, such as `Send`, is none of them. When nothing tells that type, the name of a type gives
    /// itself, and the name of a variant gives its enum.
    ///
    /// # Errors
    ///
    /// SR8302 for a name whose type is not known, and that an edit can change.
    pub(super) async fn type_definitions(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text): (&Path, &str),
        at: usize,
    ) -> Result<Vec<Located>, Diagnostic> {
        const TYPES: &[&str] = &["struct", "enum", "union", "trait", "type"];
        let end = name_end(text, at);
        let mut changes = Changes::new();
        self.refresh(runtime, open, file, &mut changes).await;
        let types = |drafts: &mut Drafts<'_>, drawn: Drawn<'_>| drafts.types(drawn.0);
        let found = match self.exact((file, text)) {
            true => self.drafted(runtime, open, (file, text, None), end..end, types).await,
            false => None,
        };
        let found = match found {
            Some(found) => found,
            None => {
                let position = self.position(runtime, open, (file, at), &mut changes).await?;
                let edit::Position::Saved { at, inside } = position else {
                    return Ok(Vec::new());
                };
                let named = self.target((file, text, at), Asked::Type, inside, edit_of(&changes, file))?;
                let Some(&(collected, _, Target::Definition(index))) = named.first() else {
                    return Ok(Vec::new());
                };
                let named = collected.definitions().at(index);
                let path = match named.kind {
                    "variant" => named.path.rsplit_once("::").map(|(of, _)| of),
                    _ => Some(named.path),
                };
                let defined = |path: &str| Defined {
                    path: path.to_owned(),
                    place: None,
                };
                path.map(defined).into_iter().collect()
            }
        };
        self.drafts(runtime, open, &mut changes).await;
        let mut places = Vec::new();
        for defined in found
            .iter()
            .filter(|defined| !defined.path.starts_with("core::marker::"))
        {
            let place = self.place_of(runtime, (open, &changes), defined, TYPES).await;
            places.extend(place.filter(|place| !places.contains(place)));
        }
        Ok(places)
    }
}
