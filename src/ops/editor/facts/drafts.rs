//! The answers that need the types of the open text, from the type engine of rsc: the members of a type, and the
//! definitions of the type of a name. One thread has the definitions of the crate of the last document that asked. It
//! reads each file without the code of its functions, so most edits change no definition, and a question gives new types
//! only to the item around its cursor.

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    fs,
    hash::BuildHasher,
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use rsc_analysis::{
    draft::{self, Defined, Draft, Drafts},
    outline,
    store::Kind as Of,
};
use rsc_syntax::{Kind, SyntaxTree};

use super::{
    Answer, Asked, COMPLETIONS, Changes, Completion, Definition, Facts, Located, Open, Sources, Target, distant, edit,
    edit_of,
    imports::{Importable, Offer},
    name_start, placed, rank, raw,
    uses::Uses,
};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::At,
    evidence::collected::{Collected, File as Lines},
    model::hash::{FastMap, FastState},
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
/// The thread makes its definitions again after this number of questions, because each question adds types to them.
const QUESTIONS: usize = 4096;

/// The number of times that each name follows a `.` or a `::`, and that of each `Type::name`, by the hash of the text.
#[derive(Default)]
struct Counts(FastMap<u64, u32>);

/// What a question asks. It gets the definitions, the draft, and the uses of a text in the other files of the crate.
type Ask = Box<dyn FnOnce(&mut Drafts<'_>, &Draft, &dyn Fn(&str) -> u32) + Send>;

/// What the thread takes.
#[derive(Default)]
struct Question {
    /// The new text of each other open document. `None` for one that closed.
    texts: Vec<(PathBuf, Option<String>)>,
    /// A saved file can have new bytes.
    saved: bool,
    /// The file of a draft, its text, the bytes of the name at the cursor there, and what to ask.
    draft: Option<(PathBuf, String, Range<usize>, Ask)>,
}

/// The thread with the definitions of one crate. It ends when its host drops the sender.
pub(super) struct Thread {
    /// The unit of the crate, until another plan or another check gives the facts.
    pub(super) unit: Option<usize>,
    code: Code,
    /// The root of the project and the store. Two checkouts of one project have the same `code`.
    place: (PathBuf, PathBuf),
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
}

impl Counts {
    /// The uses in `tree`, without the name that starts at byte `cursor`.
    fn of(tree: &SyntaxTree<'_>, cursor: Option<usize>) -> Self {
        let (mut uses, mut last, mut follows) = (FastMap::default(), 0..0, false);
        for (kind, range) in tree.root().tokens() {
            match kind {
                Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_) => continue,
                Kind::Ident | Kind::Keyword => {
                    if follows && Some(range.start) != cursor {
                        let whole = (last.end + 2 == range.start).then_some(last.start..range.end);
                        for text in [Some(range.clone()), whole].into_iter().flatten() {
                            let text = tree.source().get(text).unwrap_or_default();
                            *uses.entry(Self::key(text)).or_default() += 1;
                        }
                    }
                    last = range;
                }
                _ => {}
            }
            follows = matches!(kind, Kind::Punct(b'.' | b':'));
        }
        Self(uses)
    }

    fn count(&self, text: &str) -> u32 {
        self.0.get(&Self::key(text.as_bytes())).copied().unwrap_or_default()
    }

    fn key(text: &[u8]) -> u64 {
        FastState::default().hash_one(text)
    }
}

/// The byte of the file `tree` that its outline has at byte `at`.
fn unfolded(tree: &SyntaxTree<'_>, at: usize) -> usize {
    let hidden = draft::code(tree).into_iter();
    hidden.fold(at, |at, part| if part.start <= at { at + part.len() } else { at })
}

impl Files {
    /// The outline of the file at `path`.
    fn load(&mut self, path: PathBuf) -> Option<Arc<Vec<u8>>> {
        if !self.read.contains_key(&path) {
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
        let held = self.read.get(path).and_then(Option::as_ref);
        if digest.is_some() && held.is_some_and(|held| held.digest == digest) {
            return false;
        }
        let new = text.map(|text| {
            let tree = rsc_syntax::parse(&text, self.edition);
            let file = File {
                digest,
                outline: Arc::new(outline(&text, &draft::code(&tree))),
                uses: Counts::of(&tree, None),
            };
            (file, draft::whole(&tree))
        });
        let kept = match (held, &new) {
            (Some(held), Some((new, whole))) => !whole || held.outline == new.outline,
            (held, new) => held.is_none() && new.is_none(),
        };
        if !kept {
            self.read.insert(path.to_owned(), new.map(|(file, _)| file));
        }
        !kept
    }

    /// Takes the changes that come with `question`, whose draft is `draft`. True when the crate has other definitions.
    fn changed(&mut self, question: &mut Question, draft: Option<&Draft>) -> bool {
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
        let mut changed = false;
        for path in paths {
            changed |= self.take(&path);
        }
        if let Some((path, text, ..)) = &question.draft
            && let Some(outline) = draft.and_then(Draft::outline)
            && let Some(Some(held)) = self.read.get_mut(path)
            && *held.outline != outline
        {
            *held = File {
                digest: None,
                outline: Arc::new(outline.to_vec()),
                uses: Counts::of(&rsc_syntax::parse(text.as_bytes(), self.edition), None),
            };
            changed = true;
        }
        changed
    }
}

/// Answers the questions about the crate `code` of the project at `root`. It reads the crate before the first one.
fn serve(code: &Code, (root, store): (&Path, &Path), questions: &mpsc::Receiver<Question>) {
    let (types, _) = code.linked(store);
    let edition = code.syntax();
    let files = RefCell::new(Files {
        edition,
        open: BTreeMap::new(),
        read: BTreeMap::new(),
    });
    let mut next = Some(Question::default());
    while next.is_some() {
        let load = |path: &Path| files.borrow_mut().load(normal(&root.join(path)));
        code.read(load, |krate, source| {
            let files = &mut *files.borrow_mut();
            let names = krate.files().map(|(name, _)| (code.file(root, name), name));
            let names: BTreeMap<PathBuf, &str> = names.collect();
            let mut all = Counts::default();
            for (name, count) in files.read.values().flatten().flat_map(|file| &file.uses.0) {
                *all.0.entry(*name).or_default() += count;
            }
            let set = |name: &str, value: Option<&str>| code.holds(name, value);
            let mut drafts = Drafts::new(source, types.clone(), &set);
            for _ in 0..QUESTIONS {
                let Some(mut question) = next.take() else { return };
                let draft = question.draft.as_ref().and_then(|(file, text, cursor, _)| {
                    // The crate has no such file.
                    Draft::new(names.get(file)?, text, cursor.clone(), edition)
                });
                if files.changed(&mut question, draft.as_ref()) {
                    next = Some(question);
                    return;
                }
                if let (Some(draft), Some((file, .., ask))) = (draft, question.draft) {
                    let own = files.read.get(&file).and_then(Option::as_ref);
                    let others = |text: &str| all.count(text) - own.map_or(0, |own| own.uses.count(text));
                    ask(&mut drafts, &draft, &others);
                }
                next = questions.recv().ok();
            }
        });
    }
}

impl Facts {
    /// The units whose crate has a module in `file`. The facts of a crate also name files of other crates.
    fn owners(&self, file: &Path) -> impl Iterator<Item = usize> {
        let holders = self.files.get(file).into_iter().flatten();
        let own = holders.filter(|&&holder| self.module(&[holder], 0).is_some());
        own.map(|&(unit, _)| unit)
    }

    /// Whether no edit of a document of another crate can change a type in `document`. The types of that crate come from
    /// its last check.
    fn exact(&self, document: (&Path, &str)) -> bool {
        let own = |unit| self.owners(document.0).any(|own| own == unit);
        let mut others = self.changing(document, true, &[]);
        others.all(|path| self.owners(path).any(own))
    }

    /// The thread with the definitions of the crate that holds `file`, which this call starts when another crate has it.
    /// `None` for a file of no unit, and without the record of the standard library of the toolchain.
    pub(super) async fn thread(&mut self, runtime: &rt::Context, file: &Path) -> Option<&mut Thread> {
        let held = self.thread.as_ref().is_some_and(|thread| {
            let answered = || thread.sent.get(file) == Some(&0);
            thread
                .unit
                .is_some_and(|held| answered() || self.owners(file).any(|unit| unit == held))
        });
        if !held {
            let units: Vec<usize> = self.owners(file).collect();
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
                known.get(unit)?.record.found.clone().map(Arc::new)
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
                Some(&thread.code) == code.as_ref() && thread.place == place && thread.questions.send(saved).is_ok()
            });
            self.thread = match (kept, code) {
                (Some(thread), _) => Some(Thread {
                    unit: Some(unit),
                    ..thread
                }),
                (None, Some(code)) => Thread::start(unit, code, place),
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
        (file, text): (&Path, &str),
        cursor: Range<usize>,
        ask: impl FnOnce(&mut Drafts<'_>, &Draft, &dyn Fn(&str) -> u32) -> Option<T> + Send + 'static,
    ) -> Option<T> {
        let thread = self.thread(runtime, file).await?;
        let mut texts = Vec::new();
        thread.sent.retain(|path, _| {
            let held = open.iter().any(|(open, ..)| open == path);
            texts.extend((!held).then(|| (path.clone(), None)));
            held
        });
        for &(path, number, text) in open.iter().filter(|(path, ..)| *path != file) {
            if thread.sent.insert(path.to_owned(), number) != Some(number) {
                texts.push((path.to_owned(), Some(text.to_owned())));
            }
        }
        thread.sent.insert(file.to_owned(), 0);
        let (sent, mut answer) = rt::channel();
        let ask: Ask = Box::new(move |drafts, draft, uses| {
            if let Some(answer) = ask(drafts, draft, uses) {
                sent.send(answer);
            }
        });
        let question = Question {
            texts,
            saved: false,
            draft: Some((file.to_owned(), text.to_owned(), cursor, ask)),
        };
        if thread.questions.send(question).is_err() {
            self.thread = None;
        }
        answer.next().await
    }
}

impl Thread {
    /// The path in the facts of the definition that has the path `path` in the engine.
    fn path(&self, path: &str) -> String {
        match path.strip_prefix("crate") {
            Some(rest) if rest.is_empty() || rest.starts_with("::") => self.code.name.clone() + rest,
            _ => path.to_owned(),
        }
    }

    fn start(unit: usize, code: Code, place: (PathBuf, PathBuf)) -> Option<Self> {
        let (questions, next) = mpsc::channel();
        let (own, (root, store)) = (code.clone(), place.clone());
        let thread = std::thread::Builder::new()
            .name("sr-types".to_owned())
            .stack_size(STACK);
        // Without a thread, the lists have no types.
        thread.spawn(move || serve(&own, (&root, &store), &next)).ok()?;
        Some(Self {
            unit: Some(unit),
            code,
            place,
            questions,
            sent: BTreeMap::new(),
        })
    }
}

/// The kind name of the collector for a member.
fn kind(kind: Of) -> &'static str {
    match kind {
        Of::Field => "field",
        Of::Fn => "method",
        Of::Const => "constant",
        Of::Type => "type",
        Of::Variant => "variant",
        _ => "other",
    }
}

/// Whether a `(` stands after the rest of the name at the start of `after`.
fn called(after: &str) -> bool {
    let rest = after.trim_start_matches(|letter: char| letter.is_alphanumeric() || letter == '_');
    rest.starts_with('(')
}

/// The end of the name that holds byte `at` of `text`.
fn name_end(text: &str, at: usize) -> usize {
    let rest = text.as_bytes().get(at..).unwrap_or_default();
    at + rest.iter().take_while(|&&byte| super::identifier(byte)).count()
}

impl Facts {
    /// The names that complete the one at `range` of `file` after a `.` or after the `::` of a type, among the documents
    /// `open`. The better match of the typed letters comes first, then the name that fits the place. Then the crate decides:
    /// the name that it uses most after this type, one that is no method, and the one with more uses. A method of a trait
    /// out of scope comes with the import of that trait, except those of `Borrow` and `BorrowMut`, which each type has.
    /// `None` when nothing tells the type before the name.
    pub(super) async fn members(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text): (&Path, &str),
        range: Range<usize>,
        tree: &SyntaxTree<'_>,
    ) -> Option<Answer> {
        let (start, typed) = (range.start, text.get(range.clone())?);
        let (query, call) = (typed.to_lowercase(), called(text.get(range.end..)?));
        let of = text.get(..start)?.strip_suffix("::").unwrap_or_default();
        let of = of.get(name_start(of.as_bytes(), of.len())..)?.to_owned();
        let texts = move |name: &str| [format!("{of}::{name}"), name.to_owned()];
        let (letters, asked) = (query.clone(), texts.clone());
        let list = move |drafts: &mut Drafts<'_>, draft: &Draft, uses: &dyn Fn(&str) -> u32| {
            let wanted = |name: &str| rank(&letters, name).is_some();
            let offers = drafts.members(draft, &wanted, !letters.is_empty())?.into_iter();
            let used = |offer: draft::Offer| (asked(&offer.name).map(|text| uses(&text)), offer);
            Some(offers.map(used).collect::<Vec<_>>())
        };
        let mut offers = self.drafted(runtime, open, (file, text), range, list).await?;
        let own = Counts::of(tree, Some(start));
        offers.sort_by_cached_key(|([of_type, all], offer)| {
            let [own_of_type, own] = texts(&offer.name).map(|text| own.count(&text));
            (
                rank(&query, &offer.name),
                offer.import.is_some(),
                // `F` gives `File` before `from`.
                !offer.name.starts_with(typed),
                call && offer.kind == Of::Field,
                (!offer.named, !offer.fits, offer.kind != Of::Field),
                Reverse(of_type + own_of_type),
                offer.method,
                // Many types have `from` and `default`, so the uses of such a name tell less about this type.
                Reverse((all + own) * if offer.of_trait { 1 } else { 16 }),
                offer.steps,
                offer.name.clone(),
            )
        });
        let thread = self.thread.as_ref()?;
        let traits = offers
            .iter()
            .filter_map(|(_, offer)| Some(thread.path(offer.import.as_ref()?)));
        let mut traits: BTreeSet<String> = traits.collect();
        traits.retain(|path| !matches!(path.as_str(), "core::borrow::Borrow" | "core::borrow::BorrowMut"));
        let mut changes = Changes::new();
        if !traits.is_empty() {
            self.drafts(runtime, open, &mut changes).await;
        }
        let imports = self.importing((runtime, &changes), (file, tree, start), &traits).await;
        let (lines, uses, cut) = (Lines::of(text)?, Uses::of(tree, text, start), Cell::new(false));
        let thread = self.thread.as_ref()?;
        let completion = |offer: draft::Offer| match &offer.import {
            None => Some(Completion {
                raw: raw(&offer.name, tree.edition()),
                ..Completion::named(&offer.name, kind(offer.kind), &thread.path(&offer.path))
            }),
            Some(of) => {
                distant((typed, &query), &offer.name, &cut)?;
                let import = imports.get(thread.path(of).as_str())?;
                Some(import.completes((&offer.name, "method"), &uses, &lines))
            }
        };
        let mut found = offers.into_iter().filter_map(|(_, offer)| completion(offer));
        let list: Vec<Completion> = found.by_ref().take(COMPLETIONS).collect();
        let more = found.next().is_some();
        Some(Answer::Completions(list, more || cut.get()))
    }

    /// The imports of the traits that give the method at byte `at` of the open text `text` of `file` to its receiver, when
    /// no member in scope has its name. An import can bind the trait without its name.
    pub(super) async fn method_offers(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text): (&Path, &str),
        tree: &SyntaxTree<'_>,
        at: usize,
    ) -> Vec<Offer> {
        let mut tokens = tree.root().tokens();
        let name = tokens
            .find(|(kind, name)| matches!(kind, Kind::Ident | Kind::RawIdent) && name.start <= at && at <= name.end);
        let method = |name: Range<usize>| {
            let method = text.get(name.clone())?.trim_start_matches("r#").to_owned();
            called(text.get(name.end..)?).then_some((name, method))
        };
        let Some((name, method)) = name.and_then(|(_, name)| method(name)) else {
            return Vec::new();
        };
        let list = move |drafts: &mut Drafts<'_>, draft: &Draft, _: &dyn Fn(&str) -> u32| {
            drafts.members(draft, &|name| name == method, true)
        };
        let found = self.drafted(runtime, open, (file, text), name, list).await;
        let found = found.unwrap_or_default().into_iter().map(|offer| offer.import);
        // A member in scope needs no import.
        let (Some(traits), Some(thread)) = (found.collect::<Option<Vec<_>>>(), &self.thread) else {
            return Vec::new();
        };
        let traits = traits.iter().map(|path| thread.path(path)).collect();
        let mut changes = Changes::new();
        self.drafts(runtime, open, &mut changes).await;
        let imports = self.importing((runtime, &changes), (file, tree, at), &traits).await;
        let mut imports: Vec<_> = imports.into_values().collect();
        imports.sort_by(|a, b| (a.order, a.path.len(), &a.path).cmp(&(b.order, b.path.len(), &b.path)));
        let uses = Uses::of(tree, text, at);
        let mut offers = Vec::new();
        for import in imports {
            let mut hidden = import.path.clone();
            let last = format!("{} as _", import.name);
            hidden.splice(hidden.len() - 1.., [last.as_str()]);
            offers.extend([&import.path, &hidden].map(|path| (path.join("::"), uses.add(path))));
        }
        offers
    }

    /// The import of each trait with a path of `traits` for byte `at` of `tree`, the open text of `file`, by that path. One
    /// trait can have more than one name, and the first one is enough.
    async fn importing(
        &self,
        sources: Sources<'_>,
        (file, tree, at): (&Path, &SyntaxTree<'_>, usize),
        traits: &BTreeSet<String>,
    ) -> BTreeMap<&str, Importable<'_>> {
        let mut imports = BTreeMap::new();
        if traits.is_empty() {
            return imports;
        }
        let holders = self.files.get(file).map_or(&[][..], Vec::as_slice);
        let (module, _) = self.cursor(sources.0, holders, (file, tree), at).await;
        let (std, _) = self.prelude(holders, self.edition(file));
        let wanted = |_: &str, of: Definition<'_>| (of.kind == "trait" && traits.contains(of.path)).then_some(());
        let (found, _) = self.imports(sources, (holders, std), module, wanted).await;
        for ((), import) in found {
            imports.entry(import.definition.path).or_insert(import);
        }
        imports
    }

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
        let locals = |drafts: &mut Drafts<'_>, draft: &Draft, _: &dyn Fn(&str) -> u32| drafts.locals(draft);
        let found = self.drafted(runtime, open, document, at..at, locals).await;
        found.unwrap_or_default()
    }

    /// The place of the name of `defined` in the open or saved text of its file, with that text. `None` for a definition of
    /// another crate or of a macro.
    pub(super) async fn written<'t>(
        &self,
        runtime: &rt::Context,
        open: &[Open<'t>],
        defined: &Defined,
    ) -> Option<(Cow<'t, str>, Located)> {
        let (file, at) = defined.place.as_ref()?;
        let file = self.thread.as_ref()?.code.file(&self.root, file);
        let text = super::text(runtime, open, &file).await?;
        let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(self.edition(&file)));
        let start = unfolded(&tree, *at);
        let (_, range) = tree.root().tokens().find(|(_, range)| range.start == start)?;
        let name = text.get(range.clone())?.trim_start_matches("r#");
        // The file can have new bytes since the thread read it.
        let same = defined.path.rsplit("::").next() == Some(name);
        let place = Located::of(file, range, &Lines::of(&text)?).filter(|_| same)?;
        Some((text, place))
    }

    /// The definition that has the path `path` in the engine and a kind of `kinds`, in the public names or in the facts.
    pub(super) fn known(&self, path: &str, kinds: &[&str]) -> Option<(&Collected, u32)> {
        let path = self.thread.as_ref()?.path(path);
        let mut sources = self.api.values().map(|api| &**api).chain(self.collected());
        sources.find_map(|source| {
            let named = |held: Definition<'_>| held.path == path && kinds.contains(&held.kind);
            let index = (0..).zip(source.definitions()).find(|(_, held)| named(*held))?.0;
            Some((source, index))
        })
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
        let types = |drafts: &mut Drafts<'_>, draft: &Draft, _: &dyn Fn(&str) -> u32| drafts.types(draft);
        let found = match self.exact((file, text)) {
            true => self.drafted(runtime, open, (file, text), end..end, types).await,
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
            let place = match self.written(runtime, open, defined).await {
                Some((_, place)) => Some(place),
                None => {
                    let known = self.known(&defined.path, TYPES);
                    let best = known.map(|(collected, index)| self.best(collected, collected.definitions().at(index)));
                    let place = best.and_then(|(holder, held)| Some(self.located(holder, held.name_place?)));
                    place.and_then(|place| placed(&changes, place))
                }
            };
            // The code of a member can hold a value of a type without its name, so no member has the file of that type.
            if let Some(place) = place.filter(|place| !places.contains(place))
                && (self.files.contains_key(&place.file) || runtime.metadata(place.file.clone()).await.1.is_ok())
            {
                places.push(place);
            }
        }
        Ok(places)
    }
}
