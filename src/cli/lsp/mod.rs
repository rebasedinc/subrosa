//! Private LSP 3.17 and direct agent adapters. The project owner chooses all language settings.
//! Only the connection owns the editable document, the prior diagnostic report and one saved project check.
//! The result of that check replaces the compiler diagnostics that the client shows for its project.
//! Before that result, a file shows its errors when rustc reports them. A client with work progress sees when the
//! saved checks start and when the last result is complete. A crate whose compile did not reach its lints shows what rsc
//! finds in it, as notes.
//! The first check without compiler facts starts the build of the fact collector of its toolchain, beside the messages.
//! A client that does not pull diagnostics gets one list for each open document: its compiler diagnostics, then the
//! syntax diagnostics of its version. A change of a watched project file starts the saved check, as a save does.

mod message;
mod render;
mod text;
mod transport;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    io::{self, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    pin::{Pin, pin},
    sync::{Arc, OnceLock},
    task::Poll,
    time::{Duration, Instant},
};

use super::{EXIT_FAILED, EXIT_USAGE, Environment, Failed, Format, args::Parsed, editor, query::inputs};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::Value,
    evidence::{Coverage, Kind},
    exec::{Feed, Given},
    format::json::Writer,
    format::rustc::Span,
    ops::{
        editor::{
            Saves, check, collect,
            facts::{self, Asked, Facts},
            syntax::{Action, Document, Error, ResultId, ResultKind, SOURCE_BYTES, Session},
            workspace::{Formatter, Workspace},
        },
        query::{Build, Request},
    },
    project,
    sys::{fs, rt},
    toolchain::Toolchain,
};
use message::{Call, Fault, object, string};
use text::{Encoding, Index};

pub(super) use transport::serve;

const MESSAGE_BYTES: usize = 4 * 1024 * 1024;
/// One check reads at most this number of files that its diagnostics name.
const FILES: usize = 64;
/// One check shows at most this number of rustc diagnostics before its end.
const EARLY: usize = 64;
/// One document keeps at most this number of checked edit groups.
const FIXES: usize = 256;
const LIMIT: Duration = Duration::from_secs(5);

fn failed(errors: &[Diagnostic]) -> Fault {
    match errors.first() {
        Some(error) => Fault::failed(format!("{}: {}", error.code, error.message)),
        None => Fault::failed("SR8301: the project observation failed"),
    }
}

/// The text of `error` in the log of the client: its code and message, then each note and help on its own line, as
/// `sr check` prints them. A failed build script or a crash of rustc says its cause only in a note.
fn logged(error: &Diagnostic) -> String {
    let mut text = [error.code, ": ", &error.message].concat();
    let notes = (error.notes.iter().map(|note| ("note", note))).chain(error.help.iter().map(|help| ("help", help)));
    for (kind, line) in notes {
        text.extend(["\n  = ", kind, ": ", line]);
    }
    text
}

impl From<Error> for Fault {
    fn from(error: Error) -> Self {
        match error {
            Error::Deadline => Self::CANCELED,
            Error::Stale | Error::Version => Self::STALE,
            Error::Limit(name) => Self::failed(format!("SR8301: limit for {name}")),
            Error::Observation => Self::failed("SR8301: cannot verify project inputs"),
            Error::NoEdit => Self::failed("SR8201: no verified edit"),
        }
    }
}

/// The range of a request: the line and the column of its start and of its end.
type Points = [(usize, usize); 2];

/// The points of the `range` of a request.
fn points(call: &Call) -> Result<Points, Fault> {
    let range = object(&call.params, ["range"]).and_then(|p| text::points(p[0]?));
    range.ok_or(Fault::PARAMS)
}

enum Method {
    Diagnostics,
    /// The edits that format the code of a range, or the complete text.
    Format(Option<Points>),
    Folds,
    Symbols,
    Selection(Vec<(usize, usize)>),
    Tokens,
}

impl Method {
    fn of(call: &Call) -> Result<Self, Fault> {
        Ok(match call.method.as_str() {
            "textDocument/diagnostic" => Self::Diagnostics,
            "textDocument/formatting" => Self::Format(None),
            "textDocument/rangeFormatting" => Self::Format(Some(points(call)?)),
            "textDocument/foldingRange" => Self::Folds,
            "textDocument/documentSymbol" => Self::Symbols,
            "textDocument/semanticTokens/full" => Self::Tokens,
            "textDocument/selectionRange" => Self::Selection(
                object(&call.params, ["positions"])
                    .and_then(|p| p[0])
                    .and_then(text::positions)
                    .ok_or(Fault::PARAMS)?,
            ),
            _ => return Err(Fault(-32601, Cow::Borrowed("Method not found"))),
        })
    }
}

/// A request for the compiler facts of the name at a position, for the names that complete a path, for the signature of
/// the call at a position, for the inlay hints between two positions, for the tests and the programs of a document, for the
/// symbols of a project, or for the calls of an item of a call hierarchy, by its name and the position of that name.
enum Coded {
    At(Asked, (usize, usize)),
    Complete((usize, usize)),
    Signature((usize, usize)),
    Hints(Points),
    Runs,
    Symbols(String),
    Calls(Asked, String, (usize, usize)),
}

impl Coded {
    fn of(call: &Call) -> Result<Option<Self>, Fault> {
        let position = || {
            let position = object(&call.params, ["position"]).and_then(|p| p[0]);
            position.and_then(text::position).ok_or(Fault::PARAMS)
        };
        let at = |asked| Ok(Some(Self::At(asked, position()?)));
        let calls = |asked| {
            let item = object(&call.params, ["item"]).and_then(|p| object(p[0]?, ["name", "selectionRange"]));
            let [name, selected] = item.ok_or(Fault::PARAMS)?;
            let start = selected.and_then(|range| text::position(object(range, ["start"])?[0]?));
            let (name, start) = name.and_then(string).zip(start).ok_or(Fault::PARAMS)?;
            Ok(Some(Self::Calls(asked, name.into_owned(), start)))
        };
        match call.method.as_str() {
            "callHierarchy/incomingCalls" => calls(Asked::Callers),
            "callHierarchy/outgoingCalls" => calls(Asked::Callees),
            "textDocument/codeLens" => Ok(Some(Self::Runs)),
            "textDocument/completion" => Ok(Some(Self::Complete(position()?))),
            "textDocument/definition" => at(Asked::Definition),
            "textDocument/documentHighlight" => at(Asked::Highlights),
            "textDocument/hover" => at(Asked::Hover),
            "textDocument/implementation" => at(Asked::Implementations),
            "textDocument/inlayHint" => Ok(Some(Self::Hints(points(call)?))),
            "textDocument/prepareCallHierarchy" => at(Asked::Item),
            "textDocument/signatureHelp" => Ok(Some(Self::Signature(position()?))),
            "textDocument/typeDefinition" => at(Asked::Type),
            "textDocument/references" => {
                let context = object(&call.params, ["context"]).and_then(|c| c[0]);
                let declaration = context.and_then(|c| object(c, ["includeDeclaration"])?[0]);
                at(Asked::References(declaration == Some("true")))
            }
            "workspace/symbol" => {
                let query = object(&call.params, ["query"]).and_then(|q| q[0]).and_then(string);
                Ok(Some(Self::Symbols(query.ok_or(Fault::PARAMS)?.into_owned())))
            }
            _ => Ok(None),
        }
    }

    /// The answer of `facts` for the document `file` with the text `text`, among the documents `open`.
    async fn answer(
        self,
        runtime: &rt::Context,
        facts: &mut Facts,
        open: &[facts::Open<'_>],
        (file, text, document): (&Path, &str, Option<&Document<'_>>),
        index: &Index,
    ) -> Result<facts::Answer, Diagnostic> {
        let outside = || Diagnostic::error("SR0004", "the position is outside the file");
        let lines = || {
            index
                .lines(text)
                .map_err(|_| Diagnostic::error("SR8301", "limit for editor bytes"))
        };
        let offset = |(line, column)| lines()?.offset(line, column).ok_or_else(outside);
        match self {
            Self::Symbols(query) => Ok(facts.symbols(runtime, open, &query).await),
            Self::At(asked, position) => facts.answer(runtime, open, (file, offset(position)?), asked).await,
            Self::Complete(position) => {
                let at = offset(position)?;
                facts.complete(runtime, open, (file, text), at, document).await
            }
            Self::Signature(position) => {
                let at = offset(position)?;
                facts.signature(runtime, open, (file, text, document), at).await
            }
            Self::Hints(points) => {
                let range = lines()?.bytes(points).ok_or_else(outside)?;
                Ok(facts.hints(runtime, open, (file, text), range, document).await)
            }
            Self::Runs => facts.runs(runtime, open, file).await,
            Self::Calls(asked, name, position) => {
                let at = offset(position)?;
                // An edit after the reply that gave the item can put another name at its position.
                let held = text.get(at..).map(|text| text.strip_prefix("r#").unwrap_or(text));
                if !held.is_some_and(|text| text.starts_with(&name)) {
                    let error = Diagnostic::error("SR8302", "an edit moved this item of the call hierarchy");
                    return Err(error.help("ask for the call hierarchy again"));
                }
                facts.answer(runtime, open, (file, at), asked).await
            }
        }
    }
}

/// The directory of each open document, once: the packages of a saved check.
fn dirs(open: &BTreeMap<String, Buffer<'_>>) -> Vec<PathBuf> {
    let dirs: BTreeSet<_> = open.values().filter_map(|doc| doc.path.parent()).collect();
    dirs.into_iter().map(Path::to_owned).collect()
}

struct Buffer<'s> {
    path: PathBuf,
    text: String,
    index: Index,
    version: i32,
    /// The number of the text among the texts of the connection. A document that opens again can give other bytes to
    /// a version.
    number: u64,
    document: Document<'s>,
    prior: Option<(String, ResultId)>,
    /// One charged rustfmt output. A policy change invalidates delivery but can keep this layout.
    layout: Option<(B3, rt::Bytes)>,
    /// The client has the syntax diagnostics of this version, and rsc rejects its bytes.
    rejected: bool,
    /// The syntax diagnostics of this version that the server pushes to a client that does not pull.
    pushed: Option<String>,
    charge: rt::Reservation,
}

/// The root, the saves that the check covers, the build or its errors, the saved bytes and the notes.
/// The root is empty when the request fails before its discovery.
type Checked = (
    PathBuf,
    BTreeSet<PathBuf>,
    Result<Build, Vec<Diagnostic>>,
    BTreeMap<PathBuf, rt::Bytes>,
    Notes,
);

/// A finding of rsc for which the compiler gave no verdict: its range, its rule and its message.
type Note = (Range<usize>, String, String);
/// The notes of each file, with the digest of the bytes that they read.
type Notes = BTreeMap<PathBuf, (B3, Vec<Note>)>;

/// What rsc finds in each crate below `root` whose compile did not reach its lints in `build`, for example after a type
/// error. The compiler decides each other crate, so a build that passed has no note.
#[cfg(feature = "toolchain")]
async fn notes(runtime: &rt::Context, request: &Request<'_>, root: &Path, build: &Build) -> Notes {
    let mut notes = Notes::new();
    if build.passed() {
        return notes;
    }
    let found = crate::ops::lint::crates(runtime, request, Some(build)).await.result;
    // The check itself reports a project that does not load.
    for (found, compared) in found.unwrap_or_default() {
        for file in (found.report.files.iter()).filter(|file| compared.is_none() && !file.findings.is_empty()) {
            let hits = file.findings.iter();
            let hits = hits.map(|hit| (hit.range.0..hit.range.1, hit.rule.clone(), hit.message.clone()));
            notes.insert(root.join(&file.path), (file.digest, hits.collect()));
        }
    }
    notes
}

/// The diagnostics of one file: those that rustc located in it, and the coded errors of the project.
type Listed<'b> = (Vec<(Span, &'b Given)>, Vec<&'b Diagnostic>);

/// The coded errors of a check: those of its request, or those of its build.
fn coded(build: &Result<Build, Vec<Diagnostic>>) -> &[Diagnostic] {
    match build {
        Ok(build) => build.outcome.as_ref().err().map_or(&[], Vec::as_slice),
        Err(errors) => errors,
    }
}

/// A fresh check serves the pending saves of the open packages of one project.
struct Saved<'s> {
    start: PathBuf,
    work: Pin<Box<dyn Future<Output = Checked> + 's>>,
    done: Option<Checked>,
    /// The root of the project, as the editor names it, from the discovery of the check.
    root: Arc<OnceLock<PathBuf>>,
    /// Each diagnostic of rustc, when its action reports it.
    feed: Arc<Feed>,
    /// The first diagnostics that the check gave, at most [`EARLY`].
    given: Vec<Given>,
    /// The saved bytes of each file that shows a list before the end of the check, at most [`FILES`].
    files: BTreeMap<PathBuf, rt::Bytes>,
}

/// The compiler diagnostics that the client shows for one file: its URI and project, the digest of the file bytes,
/// the array of the diagnostics, and the checked edits of an open document.
struct Shown {
    uri: String,
    root: PathBuf,
    bytes: B3,
    items: String,
    fixes: Vec<Fix>,
}

/// One complete group of checked edits for the compiler diagnostic at `at`. Each range is in bytes of one document.
struct Fix {
    at: Range<usize>,
    title: String,
    edits: Vec<(Range<usize>, String)>,
}

/// The edit groups that `Reported::suggestions` qualifies for the diagnostics of the file `name`.
/// A group with an edit in another file is not complete in one document.
fn fixes(name: &str, spans: &[(Span, &Given)]) -> Vec<Fix> {
    let mut fixes = Vec::new();
    for (span, given) in spans {
        for group in given.reported.suggestions() {
            let bytes = |span: &Span| Some(usize::try_from(span.start).ok()?..usize::try_from(span.end).ok()?);
            let edits = (group.into_iter())
                .map(|edit| Some((bytes(&edit.span).filter(|_| edit.span.file == name)?, edit.replacement)))
                .collect::<Option<Vec<_>>>();
            if let (Some(at), Some(edits), true) = (bytes(span), edits, fixes.len() < FIXES) {
                let title = given.reported.message();
                fixes.push(Fix { at, title, edits });
            }
        }
    }
    fixes
}

impl Saved<'_> {
    /// Advances the check while a request runs. Neither can wait for a permit that the other holds.
    async fn beside<T>(&mut self, request: impl Future<Output = T>) -> T {
        let mut request = pin!(request);
        std::future::poll_fn(|context| {
            if self.done.is_none()
                && let Poll::Ready(outcome) = self.work.as_mut().poll(context)
            {
                self.done = Some(outcome);
            }
            request.as_mut().poll(context)
        })
        .await
    }

    /// The result, one time. Before it, `None` each time `given` takes a diagnostic that rustc reported.
    async fn next(&mut self) -> Option<Checked> {
        if let Some(outcome) = self.done.take() {
            return Some(outcome);
        }
        loop {
            let (mut fresh, held) = (Vec::new(), self.given.len());
            match rt::until(self.feed.reported(&mut fresh), self.work.as_mut()).await {
                Ok(outcome) => return Some(outcome),
                // A second action repeats the diagnostics of a file that it shares. A list has each one time.
                Err(()) => fresh.retain(|given| !given.repeat),
            }
            self.given.extend(fresh.into_iter().take(EARLY - held));
            if self.given.len() > held {
                return None;
            }
        }
    }
}

struct Client<'s> {
    runtime: &'s rt::Context,
    session: &'s Session<'s>,
    request: Request<'s>,
    encoding: Encoding,
    /// Whether the client shows the progress of the saved checks.
    progress: bool,
    /// Whether the client pulls the syntax diagnostics. The server pushes them to another client.
    pulls: bool,
    /// Whether the client applies an edit that moves a file.
    moves: bool,
    /// Whether the client takes the place of a parameter in its signature. Another client takes its text.
    offsets: bool,
    /// The requests that tell the client to ask for its inlay hints and its code lenses again.
    refreshes: Vec<&'static str>,
    workspace: Option<Workspace>,
    open: BTreeMap<String, Buffer<'s>>,
    /// The open documents that wait for the result of a save, in the order of their saves.
    saved: Vec<String>,
    shown: BTreeMap<PathBuf, Shown>,
    /// The compiler facts of the last request for them.
    facts: Option<Facts>,
    /// The fetch of the fact collector that the checks lack: the saved document that started it, or why it failed.
    fetch: Option<Result<String, Vec<Diagnostic>>>,
    /// The number of texts that the documents of the connection had.
    texts: u64,
}

impl<'s> Client<'s> {
    fn new(runtime: &'s rt::Context, session: &'s Session<'s>, request: Request<'s>, encoding: Encoding) -> Self {
        Self {
            runtime,
            session,
            request,
            encoding,
            progress: false,
            pulls: true,
            moves: false,
            offsets: false,
            refreshes: Vec::new(),
            workspace: None,
            open: BTreeMap::new(),
            saved: Vec::new(),
            shown: BTreeMap::new(),
            facts: None,
            fetch: None,
            texts: 0,
        }
    }

    fn buffer(&self, path: PathBuf, version: i32, text: String) -> Result<Buffer<'s>, Fault> {
        if text.len() > SOURCE_BYTES {
            return Err(Error::Limit("source bytes").into());
        }
        let document = self.session.open(&path)?;
        let bytes = self
            .runtime
            .buffers()
            .reserve(text.capacity())
            .map_err(|_| Error::Limit("editor bytes"))?;
        Ok(Buffer {
            path,
            text,
            index: Index::new(self.encoding, self.runtime.buffers()),
            version,
            number: 0,
            document,
            prior: None,
            layout: None,
            rejected: false,
            pushed: None,
            charge: bytes,
        })
    }

    /// The list of `uri` with the compiler diagnostics `items`. A client that does not pull gets the syntax diagnostics
    /// of an open document in the same list.
    fn published(&self, uri: &str, version: Option<i32>, items: &str) -> String {
        match self.open.get(uri).and_then(|doc| doc.pushed.as_deref()) {
            Some(syntax) => render::published(uri, version, &render::joined(items, syntax)),
            None => render::published(uri, version, items),
        }
    }

    /// Keeps the syntax diagnostics of the pull `result` for the open document `uri`. Gives its list with the compiler
    /// diagnostics that the client shows for it.
    fn pushed(&mut self, uri: &str, result: &str) -> Option<String> {
        let items = object(result, ["items"])?[0]?;
        let doc = self.open.get_mut(uri)?;
        doc.pushed = Some(items.to_owned());
        let (path, version) = (doc.path.clone(), doc.version);
        let shown = self.shown.get(&path).filter(|shown| shown.uri == uri);
        Some(self.published(uri, Some(version), shown.map_or("[]", |shown| &shown.items)))
    }

    /// A save replaces the running check. Only a change or close can remove a reader before delivery.
    fn saving(&self) -> impl Iterator<Item = &Path> {
        self.saved
            .iter()
            .filter_map(|uri| self.open.get(uri))
            .map(|doc| doc.path.as_path())
    }

    /// Keep one compile of public names in flight. A new save replaces only its reader.
    async fn publish(&mut self, start: &Path, pending: &mut Option<PathBuf>) -> Option<facts::Names> {
        let mut held = self.facts.take();
        let file = self.saving().find(|file| file.parent() == Some(start))?;
        let others = dirs(&self.open);
        let mut facts = Facts::read(&mut held, self.runtime, &self.request, (file, &others))
            .await
            .ok()?;
        let names = if pending.is_none() { facts.missing_names() } else { None };
        if names.is_some() || pending.is_some() {
            *pending = Some(file.to_owned());
        } else {
            facts.publish(self.runtime, file, &BTreeSet::new()).await;
        }
        self.facts = Some(facts);
        names
    }

    /// The toolchain whose fact collector a fetch must give after a check without it. `None` while a fetch runs.
    fn lacking(&mut self) -> Option<Value<Toolchain>> {
        let toolchain = self.facts.as_ref()?.lacking()?.clone();
        if matches!(self.fetch, Some(Ok(_))) {
            return None;
        }
        self.fetch = Some(Ok(self.saved.first()?.clone()));
        Some(toolchain)
    }

    /// Takes the end of a fetch. With the collector, the document that started it waits for one more check.
    fn fetched(&mut self, end: Result<(), Vec<Diagnostic>>) {
        let started = self.fetch.take().and_then(Result::ok);
        if let Err(errors) = end {
            self.fetch = Some(Err(errors));
            return;
        }
        if let Some(facts) = &mut self.facts {
            facts.checked();
        }
        let reader = started.and_then(|uri| self.reader(&uri));
        self.saved.extend(reader);
    }

    /// The fault of a declined request for facts. While the checks lack their fact collector, its fetch gives the reason.
    fn declined(&self, error: Diagnostic) -> Fault {
        let lacking = self.facts.as_ref().is_some_and(|facts| facts.lacking().is_some());
        match self.fetch.as_ref().filter(|_| lacking) {
            Some(Ok(_)) => Fault::failed(
                "SR8302: `sr` builds the fact collector of this toolchain, and the check after it gives the compiler facts",
            ),
            Some(Err(errors)) => failed(errors),
            None => failed(&[error]),
        }
    }

    /// Starts `sr check` for the packages of the open documents, from the first saved document.
    /// The connection advances it beside its requests.
    fn check(&self) -> Option<Saved<'s>> {
        let start = self.saving().next()?.parent()?;
        let mut paths: BTreeSet<_> = self.saving().map(Path::to_owned).collect();
        let others = dirs(&self.open);
        let runtime = self.runtime;
        let request = Request {
            start: self.request.start,
            ..self.request
        };
        let (root, feed) = (Arc::new(OnceLock::new()), Arc::new(Feed::new(false)));
        let early = (Arc::clone(&root), Arc::clone(&feed));
        let directory = start.to_owned();
        let work = async move {
            let request = Request {
                start: &directory,
                ..request
            };
            let saves = Saves {
                files: &mut paths,
                root: &early.0,
                feed: early.1,
            };
            let (root, answer) = crate::ops::editor::saved(runtime, &request, &others, saves).await;
            // A changed input gives no verdict.
            let build = answer.result.and_then(|mut build| match build.stale.take() {
                Some(stale) => Err(vec![stale]),
                None => Ok(build),
            });
            if build.is_err() {
                paths.retain(|file| file.parent() == Some(&directory));
            }
            let located = (build.iter().flat_map(|build| &build.report.rendered))
                .filter_map(|given| Some(root.join(given.reported.primary()?.file)));
            let sources = (coded(&build).iter()).filter_map(|error| Some(root.join(&error.source.as_ref()?.name)));
            let mut notes = Notes::new();
            #[cfg(feature = "toolchain")]
            if let Ok(build) = &build {
                notes = self::notes(runtime, &request, &root, build).await;
            }
            let mut named: BTreeSet<PathBuf> = located.chain(sources).chain(notes.keys().cloned()).collect();
            named.retain(|file| !paths.contains(file));
            let mut files = BTreeMap::new();
            for file in paths.iter().cloned().chain(named.into_iter().take(FILES)) {
                // A name with no root is no file of the project.
                if !file.is_absolute() {
                    continue;
                }
                let (file, read) = runtime.read(file).await;
                if let Ok((_, Some(bytes))) = read
                    && bytes.len() <= SOURCE_BYTES
                {
                    files.insert(file, bytes);
                }
            }
            notes.retain(|file, (digest, _)| files.get(file).is_some_and(|bytes| B3::of(bytes) == *digest));
            (root, paths, build, files, notes)
        };
        Some(Saved {
            start: start.to_owned(),
            work: Box::pin(work),
            done: None,
            root,
            feed,
            given: Vec::new(),
            files: BTreeMap::new(),
        })
    }

    /// The messages of a pending check: each file in which rustc located an error gets the diagnostics that it has
    /// until now. A file with no error waits for the result, so no such list removes the last error of a file. The
    /// lists are true for the saved bytes, and they hold no checked edit and no verdict: the result replaces them.
    async fn early(&mut self, saved: &mut Saved<'s>) -> Vec<String> {
        let mut out = Vec::new();
        let Some(root) = saved.root.get() else {
            return out;
        };
        let (named, _) = self.located(root, &saved.given);
        for (file, (spans, _)) in &named {
            if !spans.iter().any(|(_, given)| given.denied || given.reported.is_error()) {
                continue;
            }
            if !saved.files.contains_key(file) && saved.files.len() < FILES {
                let (file, read) = self.runtime.read(file.clone()).await;
                if let Ok((_, Some(bytes))) = read
                    && bytes.len() <= SOURCE_BYTES
                {
                    saved.files.insert(file, bytes);
                }
            }
            self.show(root, (file, saved.files.get(file)), (spans, &[], &[]), false, &mut out);
        }
        out
    }

    /// Each rustc diagnostic of `given` by the file that it names below `root`, and whether rsc shows one of them.
    /// The client shows the syntax errors of a document that rsc rejects. rustc repeats them with no code.
    fn located<'b>(
        &self,
        root: &Path,
        given: impl IntoIterator<Item = &'b Given>,
    ) -> (BTreeMap<PathBuf, Listed<'b>>, bool) {
        let rejected: BTreeSet<&Path> = (self.open.values().filter(|doc| doc.rejected))
            .map(|doc| doc.path.as_path())
            .collect();
        let (mut named, mut shown) = (BTreeMap::<_, Listed<'b>>::new(), false);
        for given in given {
            if let Some(span) = given.reported.primary() {
                let file = root.join(&span.file);
                if given.reported.code().is_none() && given.reported.is_error() && rejected.contains(file.as_path()) {
                    shown = true;
                } else {
                    named.entry(file).or_default().0.push((span, given));
                }
            }
        }
        (named, shown)
    }

    /// Gives `file` the list of its diagnostics, when that list is new, and keeps what the client shows for it.
    /// `saved` holds the bytes of the file. A document with other bytes than the saved file gets no list, and a
    /// coded error of other bytes gives none. Only a result that is `complete` gives checked edits.
    fn show(
        &mut self,
        root: &Path,
        (file, saved): (&Path, Option<&rt::Bytes>),
        (spans, errors, notes): (&[(Span, &Given)], &[&Diagnostic], &[Note]),
        complete: bool,
        out: &mut Vec<String>,
    ) -> bool {
        let open = self.open.iter().find(|(_, doc)| doc.path == *file);
        let list = || {
            let saved = std::str::from_utf8(saved?).ok()?;
            let text = Some(saved).filter(|text| open.is_none_or(|(_, doc)| doc.text == *text))?;
            // The owner of a coded error names its file for people. Only equal bytes prove which file it is.
            let read = |error: &&Diagnostic| error.source.as_ref().is_some_and(|source| source.text == text);
            errors.iter().all(read).then_some(())?;
            let (uri, version) = match open {
                Some((uri, doc)) => (uri.clone(), Some(doc.version)),
                None => (message::uri(file)?, None),
            };
            let bytes = B3::of(text.as_bytes());
            let saved = Index::new(self.encoding, self.runtime.buffers());
            let lines = open.map_or(&saved, |(_, doc)| &doc.index).lines(text).ok()?;
            let items = render::listed(&lines, (file, version, bytes), (spans, errors, notes)).ok()?;
            Some((uri, version, bytes, items))
        };
        let Some((uri, version, bytes, items)) = list() else {
            return false;
        };
        if self.shown.get(file).is_none_or(|shown| shown.items != items) {
            out.push(self.published(&uri, version, &items));
        }
        // Only a version can refuse an edit of older bytes.
        let fixes = match (version, spans.first()) {
            (Some(_), Some((span, _))) if complete => fixes(&span.file, spans),
            _ => Vec::new(),
        };
        let (root, file) = (root.to_owned(), file.to_owned());
        self.shown.insert(
            file,
            Shown {
                uri,
                root,
                bytes,
                items,
                fixes,
            },
        );
        true
    }

    /// The messages of a finished check. Each file that a diagnostic names gets its list:
    /// the diagnostics of rustc, the coded errors of the project with their ranges, and the notes.
    /// The lists replace the earlier result of the project. A document with other bytes than the saved file gets no
    /// list, and a failed check gives no clean result.
    fn checked(&mut self, (root, covered, build, files, notes): Checked) -> Vec<String> {
        let (mut named, mut failure) = self.located(&root, build.iter().flat_map(|build| &build.report.rendered));
        for file in notes.keys() {
            named.entry(file.clone()).or_default();
        }
        // The first coded error that no file lists gives the reason of a failure.
        let mut unlisted = None;
        for error in coded(&build) {
            match error.source.as_ref().filter(|_| error.located().is_some()) {
                Some(source) => named.entry(root.join(&source.name)).or_default().1.push(error),
                None => unlisted = unlisted.or(Some(error)),
            }
        }
        // No file lists a hidden error.
        let (mut out, mut listed, mut hidden) = (Vec::new(), BTreeSet::new(), false);
        for (file, (spans, errors)) in &named {
            let error =
                !errors.is_empty() || (spans.iter()).any(|(_, given)| given.denied || given.reported.is_error());
            let notes = notes.get(file).map_or(&[][..], |(_, notes)| notes);
            if self.show(&root, (file, files.get(file)), (spans, errors, notes), true, &mut out) {
                failure |= error;
                listed.insert(file.as_path());
            } else {
                hidden |= error;
                unlisted = unlisted.or_else(|| errors.first().copied());
            }
        }
        let mut reason = None;
        for uri in std::mem::take(&mut self.saved) {
            let Some(doc) = self.open.get(&uri) else { continue };
            if !covered.contains(&doc.path) {
                self.saved.push(uri);
                continue;
            }
            let Ok(build) = &build else { continue };
            if files.get(&doc.path).is_none_or(|bytes| **bytes != *doc.text.as_bytes()) {
                reason = Some(Cow::Borrowed("SR5038: the saved file differs from the open document"));
            } else if build.outcome.is_ok() && !named.contains_key(&doc.path) {
                self.shown.remove(&doc.path);
                out.push(self.published(&uri, Some(doc.version), "[]"));
            }
        }
        // A result with no known project goes at the next check, because no later check can name its project.
        let unknown = |root: &PathBuf| root.as_os_str().is_empty();
        let mut cleared = Vec::new();
        self.shown.retain(|file, shown| {
            let kept =
                listed.contains(file.as_path()) || !(unknown(&root) || unknown(&shown.root) || shown.root == root);
            if !kept {
                cleared.push(std::mem::take(&mut shown.uri));
            }
            kept
        });
        out.extend(cleared.iter().map(|uri| self.published(uri, None, "[]")));
        let passed = build.as_ref().is_ok_and(|build| build.outcome.is_ok());
        if reason.is_none() && !passed {
            reason = match (unlisted, &build) {
                (Some(error), _) => Some(Cow::Owned(logged(error))),
                // The crates with errors, and what rustc wrote outside its diagnostics, as `sr check` gives them.
                (None, Ok(build)) if hidden || !failure => {
                    let mut error =
                        Diagnostic::error("SR5003", "the build failed with an error that no current file shows");
                    if let Some(failed) = super::plan::failed_crates(&build.report) {
                        error.notes = std::iter::once(failed.message.clone())
                            .chain(failed.notes.clone())
                            .collect();
                    }
                    Some(Cow::Owned(logged(&error)))
                }
                _ => None,
            };
        }
        out.extend(reason.map(transport::log));
        out
    }

    /// The checked edits of the compiler diagnostics that touch a range of an open document, then the imports of the name
    /// at its start. Only the bytes of the result take its edits, and each edit names their version.
    async fn fixes(&mut self, call: &Call) -> Result<String, Fault> {
        let uri = call.uri().ok_or(Fault::PARAMS)?;
        let buffer = self.open.get(uri.as_ref()).ok_or(Fault::STALE)?;
        let lines = buffer.index.lines(&buffer.text)?;
        let range = lines.bytes(points(call)?).ok_or(Fault::PARAMS)?;
        let context = object(&call.params, ["context"]).ok_or(Fault::PARAMS)?[0];
        // A client can ask for other kinds only, such as those that it applies at each save. The empty kind is each kind.
        let only = context.and_then(|context| object(context, ["only"])?[0]);
        let fix = |kinds: &str| [r#""quickfix""#, "\"\""].iter().any(|kind| kinds.contains(kind));
        if only.is_some_and(|kinds| kinds.starts_with('[') && !fix(kinds)) {
            return Ok("[]".to_owned());
        }
        let others = dirs(&self.open);
        let read = Facts::read(&mut self.facts, self.runtime, &self.request, (&buffer.path, &others)).await;
        let mut imports = Vec::new();
        // A project with no current facts has no import, and still has its checked edits.
        if let Ok(facts) = read {
            let facts = self.facts.insert(facts);
            let open: Vec<_> = (self.open.values())
                .map(|buffer| (buffer.path.as_path(), buffer.number, buffer.text.as_str()))
                .collect();
            let (document, items) = ((buffer.path.as_path(), buffer.text.as_str()), Some(&buffer.document));
            let offers = facts.offers(self.runtime, &open, document, range.start, items).await;
            imports.extend(offers.into_iter().map(|(path, edits)| Fix {
                at: range.clone(),
                title: format!("Import `{path}`"),
                edits: edits.into_iter().map(|(at, text)| (at..at, text)).collect(),
            }));
        }
        let current = |shown: &&Shown| shown.bytes == B3::of(buffer.text.as_bytes());
        let fixes = self
            .shown
            .get(&buffer.path)
            .filter(current)
            .map_or(&[][..], |shown| &shown.fixes);
        let touched = fixes
            .iter()
            .filter(|fix| fix.at.start <= range.end && range.start <= fix.at.end);
        render::actions(&lines, &uri, buffer.version, touched.chain(&imports))
    }

    /// The open document whose check reads a saved file: that document, or a document beside or below another file.
    /// With no such document, the first open document reads the project.
    fn reader(&self, uri: &str) -> Option<String> {
        if self.open.contains_key(uri) {
            return Some(uri.to_owned());
        }
        let file = message::file(uri)?;
        let dir = file.parent()?;
        let below = self.open.iter().find(|(_, doc)| doc.path.starts_with(dir));
        below.or_else(|| self.open.iter().next()).map(|(uri, _)| uri.clone())
    }

    /// Forgets the compiler diagnostics of a document after its change or close, and gives each URI to clear.
    /// A document that opens with the bytes and the URI of the result keeps them. No later save can replace the
    /// result of a project after its last document closes, so that result goes too.
    fn retire(&mut self, call: &Call) -> Vec<String> {
        let mut cleared = Vec::new();
        if let Some(uri) = call.uri()
            && let Some(path) = message::path(&uri)
            && let Some(shown) = self.shown.get(&path)
            && !(call.method == "textDocument/didOpen"
                && shown.uri == uri
                && (self.open.get(uri.as_ref())).is_some_and(|doc| B3::of(doc.text.as_bytes()) == shown.bytes))
        {
            cleared.extend(self.shown.remove(&path).map(|shown| shown.uri));
        }
        if call.method == "textDocument/didClose" {
            // A client that does not pull keeps the syntax diagnostics of a closed document until a list clears them.
            if !self.pulls
                && let Some(uri) = call.uri()
                && !cleared.iter().any(|shown| *shown == uri)
            {
                cleared.push(uri.into_owned());
            }
            self.shown.retain(|_, shown| {
                let kept = (self.open.values()).any(|doc| doc.path.starts_with(&shown.root));
                if !kept {
                    cleared.push(std::mem::take(&mut shown.uri));
                }
                kept
            });
        }
        cleared
    }

    fn synchronize(&mut self, call: &Call) -> Result<(), Fault> {
        let [uri, version, contents] =
            object(call.document().ok_or(Fault::PARAMS)?, ["uri", "version", "text"]).ok_or(Fault::PARAMS)?;
        let uri = uri.and_then(string).ok_or(Fault::PARAMS)?;
        // Take the previous state before validating an update. A broken change must retire the old bytes.
        let previous = self.open.remove(uri.as_ref());
        if call.method == "textDocument/didClose" {
            if self.open.is_empty() {
                self.facts = None;
            }
            self.workspace
                .take_if(|w| !self.open.values().any(|doc| doc.path.starts_with(&w.source.root)));
            return Ok(());
        }
        let version: i32 = version.and_then(|v| v.parse().ok()).ok_or(Fault::PARAMS)?;
        let mut next = if call.method == "textDocument/didOpen" {
            drop(previous);
            let path = message::path(&uri).ok_or(Fault::PARAMS)?;
            let text = contents.and_then(string).ok_or(Fault::PARAMS)?;
            self.buffer(path, version, text.into_owned())?
        } else {
            let mut buffer = previous.ok_or(Fault::STALE)?;
            if version <= buffer.version {
                self.open.insert(uri.into_owned(), buffer);
                return Err(Fault::STALE);
            }
            let changes = object(&call.params, ["contentChanges"])
                .and_then(|v| v[0])
                .ok_or(Fault::PARAMS)?;
            text::change(&mut buffer.text, &mut buffer.index, changes)?;
            buffer
                .charge
                .resize(buffer.text.capacity())
                .map_err(|_| Error::Limit("editor bytes"))?;
            buffer.version = version;
            buffer.prior = None;
            buffer.rejected = false;
            buffer.pushed = None;
            buffer
        };
        self.texts += 1;
        next.number = self.texts;
        self.open.insert(uri.into_owned(), next);
        Ok(())
    }

    /// The answer of a request for compiler facts, from the saved check of the project of its document. A symbol
    /// search reads the project of the first open document.
    async fn coded(&mut self, call: &Call, coded: Coded) -> Result<String, Fault> {
        // An item of a call hierarchy can be in a file that is not open. An open document then reads the project.
        let uri = call.uri();
        let item = (uri.as_deref()).filter(|uri| matches!(coded, Coded::Calls(..)) && !self.open.contains_key(*uri));
        let reader = item.and_then(|uri| self.reader(uri));
        let buffer = match uri.as_deref().filter(|_| item.is_none()) {
            Some(uri) => self.open.get(uri).ok_or(Fault::STALE)?,
            None => (reader.and_then(|uri| self.open.get(&uri)))
                .or_else(|| self.open.values().next())
                .ok_or_else(|| Fault::failed("SR8302: open a Rust file of the project"))?,
        };
        let others = dirs(&self.open);
        let open: Vec<_> = (self.open.values())
            .map(|buffer| (buffer.path.as_path(), buffer.number, buffer.text.as_str()))
            .collect();
        if let (Coded::Complete(at), Some(facts)) = (&coded, &mut self.facts)
            && let Some(at) = buffer.index.lines(&buffer.text)?.offset(at.0, at.1)
        {
            facts
                .ahead(&open, (&buffer.path, &buffer.text, Some(&buffer.document)), at)
                .await;
        }
        let read = Facts::read(&mut self.facts, self.runtime, &self.request, (&buffer.path, &others)).await;
        let facts = self.facts.insert(read.map_err(|errors| failed(&errors))?);
        let mut document = (buffer.path.as_path(), buffer.text.as_str(), Some(&buffer.document));
        let (file, saved);
        if let Some(uri) = item {
            file = message::path(uri).ok_or(Fault::PARAMS)?;
            saved = facts::text(self.runtime, &open, &file).await;
            document = (
                &file,
                saved.as_ref().and_then(facts::Text::utf8).ok_or(Fault::STALE)?,
                None,
            );
        }
        let other = Index::new(self.encoding, self.runtime.buffers());
        let index = if item.is_some() { &other } else { &buffer.index };
        let answer = coded.answer(self.runtime, facts, &open, document, index).await;
        let answer = answer.map_err(|error| self.declined(error))?;
        render::coded(&answer, self.encoding, self.offsets)
    }

    /// `textDocument/prepareRename`: the range of the name that a rename can change. `textDocument/rename`: the edit
    /// that gives that name its new spelling, after the compiler checked the edit in a copy of the project. Each edit
    /// names the version of its open document, so the client declines the edit of a document that changed.
    async fn rename(&mut self, call: &Call) -> Result<String, Fault> {
        let uri = call.uri().ok_or(Fault::PARAMS)?;
        let buffer = self.open.get(uri.as_ref()).ok_or(Fault::STALE)?;
        let [position, new] = object(&call.params, ["position", "newName"]).ok_or(Fault::PARAMS)?;
        let (line, column) = position.and_then(text::position).ok_or(Fault::PARAMS)?;
        let at = buffer.index.lines(&buffer.text)?.offset(line, column);
        let document = (buffer.path.as_path(), at.ok_or(Fault::PARAMS)?);
        // The result of a pending check replaces the facts, and a rename reads the facts of the saved bytes.
        if !self.saved.is_empty() {
            return Err(Fault::failed("SR8302: a saved check runs, so rename after its result"));
        }
        let others = dirs(&self.open);
        let open: Vec<_> = (self.open.values())
            .map(|buffer| (buffer.path.as_path(), buffer.number, buffer.text.as_str()))
            .collect();
        let read = Facts::read(&mut self.facts, self.runtime, &self.request, (&buffer.path, &others)).await;
        let facts = self.facts.insert(read.map_err(|errors| failed(&errors))?);
        let target = facts.renamable(self.runtime, &open, document).await;
        let mut target = target.map_err(|error| self.declined(error))?;
        if call.method == "textDocument/prepareRename" {
            return Ok(render::renamable(&target.name, self.encoding));
        }
        let new = new.and_then(string).ok_or(Fault::PARAMS)?;
        // An item needs the facts of each crate that can name it.
        if !target.local
            && let Some(held) = self.facts.take()
        {
            let plan = (buffer.path.as_path(), others.as_slice());
            let wide = held.widened(self.runtime, &self.request, plan, &target).await;
            let facts = self.facts.insert(wide.map_err(|errors| failed(&errors))?);
            let wide = facts.renamable(self.runtime, &open, document).await;
            target = wide.map_err(|error| self.declined(error))?;
        }
        let facts = self.facts.as_ref().ok_or(Fault::STALE)?;
        let edit = facts
            .rename(self.runtime, &self.request, target, (&new, self.moves))
            .await;
        let edit = edit.map_err(|error| self.declined(error))?;
        let version = |file: &Path| (self.open.values().find(|doc| doc.path == file)).map(|doc| doc.version);
        render::renamed(&edit, self.encoding, version)
    }

    async fn answer(&mut self, call: &Call, deadline: Instant) -> Result<String, Fault> {
        if call.method == "textDocument/codeAction" {
            return self.fixes(call).await;
        }
        if matches!(
            call.method.as_str(),
            "textDocument/prepareRename" | "textDocument/rename"
        ) {
            // A rename reads the facts up to three times. Its future stays out of the future of each other request.
            return Box::pin(self.rename(call)).await;
        }
        if let Some(coded) = Coded::of(call)? {
            // An editor asks for highlights at each move of the cursor, and without an answer it marks the equal words. It
            // asks for the tests at each edit, and without an answer it can keep those that it shows.
            let quiet = matches!(coded, Coded::At(Asked::Highlights, _) | Coded::Runs);
            let reply = self.coded(call, coded).await;
            return if quiet {
                reply.or_else(|_| Ok("null".to_owned()))
            } else {
                reply
            };
        }
        let method = Method::of(call)?;
        let uri = call.uri().ok_or(Fault::PARAMS)?;
        let prior = object(&call.params, ["previousResultId"]).ok_or(Fault::PARAMS)?[0].and_then(string);
        let buffer = self.open.get_mut(uri.as_ref()).ok_or(Fault::STALE)?;
        // A project input can change during a read: the check of a save writes the lock of a new project.
        // A new observation then answers with the current inputs, until the deadline.
        loop {
            // A repeat verifies once at delivery. Another file needs a verified engine before discovery.
            let old = self
                .workspace
                .take()
                .filter(|old| old.engine.work().computed.len() < 65_536);
            let mut workspace = match old {
                Some(old) if old.file == buffer.path => old,
                old => Workspace::open(self.runtime, &self.request, &buffer.path, old.map(|old| old.engine))
                    .await
                    .map_err(|e| failed(&e))?,
            };
            let output = buffer
                .read(
                    (self.runtime, &mut workspace),
                    self.encoding,
                    &method,
                    prior.as_deref(),
                    deadline,
                    false,
                )
                .await;
            if output.is_ok() {
                self.workspace = Some(workspace);
                return output;
            }
            // A settings error can precede delivery. A changed project invalidates that error too.
            if Instant::now() >= deadline
                || (!matches!(output, Err(Fault(-32801, _)))
                    && workspace
                        .engine
                        .drifted(self.runtime)
                        .await
                        .map_err(|e| failed(&e))?
                        .is_none())
            {
                return output;
            }
        }
    }
}

impl Buffer<'_> {
    async fn read(
        &mut self,
        (runtime, workspace): (&rt::Context, &mut Workspace),
        encoding: Encoding,
        method: &Method,
        prior: Option<&str>,
        deadline: Instant,
        direct: bool,
    ) -> Result<String, Fault> {
        let (source, mut inputs) = workspace.parts();
        let snapshot = source.snapshot(self.version, self.text.as_bytes());
        self.document.update(snapshot)?;
        let mut reference = None;
        let action = match method {
            Method::Diagnostics => source.lint(),
            Method::Format(_) => match source.formatter.as_ref().map_err(|errors| failed(errors))? {
                Formatter::Native(options) => Action::Format(*options),
                Formatter::Rustfmt(tool) => {
                    reference = Some(tool);
                    Action::Syntax
                }
            },
            _ => Action::Syntax,
        };
        let reply = self.document.request(action, deadline).await?;
        let previous = self.prior.as_ref().filter(|(id, _)| Some(id.as_str()) == prior);
        let mut report = self
            .document
            .read(&reply, &mut inputs, snapshot, action, previous.map(|(_, id)| id))
            .await?;
        if let Some(tool) = reference {
            let key = tool.key(&report.digest);
            if self.layout.as_ref().is_none_or(|(id, _)| *id != key) {
                let bytes = tool.format(runtime, snapshot.bytes).await.map_err(|errors| {
                    // The error gives the reason of a syntax error only in a note, which a reply does not hold.
                    match report.tree.diagnostics().iter().find(|found| found.rejects_parse()) {
                        Some(found) => {
                            let reason = project::syntax_reason(found.reason);
                            Fault::failed(format!("SR5019: rustfmt cannot format the file: {reason}"))
                        }
                        None => failed(&errors),
                    }
                })?;
                inputs.verify(runtime, source.project, deadline).await?;
                self.layout = Some((key, bytes));
            }
            let (_, bytes) = self.layout.as_ref().expect("a completed format has output");
            report.revision = tool.key(&report.revision);
            report.result = ResultKind::Format(bytes);
        }
        let id = match (&report.result, previous) {
            (ResultKind::Unchanged, Some((id, _))) => id.clone(),
            _ if !direct && matches!(method, Method::Diagnostics) => fs::operation_id(),
            _ => String::new(),
        };
        let lines = match &report.result {
            ResultKind::Unchanged => text::Lines::empty(),
            ResultKind::Lint(findings) if findings.hits.is_empty() && report.tree.diagnostics().is_empty() => {
                text::Lines::empty()
            }
            _ => self.index.lines(&self.text)?,
        };
        let result = render::result(method, &lines, source, &report, &id)?;
        if Instant::now() >= deadline {
            return Err(Fault::CANCELED);
        }
        if !direct {
            if matches!(method, Method::Diagnostics) {
                self.prior = Some((id, report.id.clone()));
                self.rejected = report.tree.diagnostics().iter().any(|found| found.rejects_parse());
            }
            return Ok(result);
        }
        let mut out = Writer::new();
        out.object_start();
        out.key("type");
        out.string("syntax");
        render::identity(&mut out, source, &report);
        out.key("root");
        out.display(source.root.display());
        out.key("member");
        out.display(source.member.display());
        out.key("trial");
        out.bool(source.trial);
        out.key("edition");
        out.string(source.edition.as_str());
        out.key("grammar");
        out.string(if source.expression { "expression" } else { "items" });
        out.key("channel");
        out.string(&source.channel);
        out.key("positionEncoding");
        out.string(encoding.name());
        out.key("result");
        out.raw(&result);
        out.object_end();
        render::fits(&out)?;
        Ok(out.finish())
    }
}

/// The column encoding of a query, UTF-16 unless `--encoding` selects UTF-8.
fn encoding(parsed: &Parsed) -> Encoding {
    match parsed.value("encoding") {
        Some("utf-8") => Encoding::Utf8,
        _ => Encoding::Utf16,
    }
}

/// The zero-based line and column of `--position`.
fn position(parsed: &Parsed) -> Option<(usize, usize)> {
    let (line, column) = parsed.value("position")?.split_once(',')?;
    Some((line.parse().ok()?, column.parse().ok()?))
}

/// The bytes of a draft on standard input, at most one more than [`SOURCE_BYTES`].
async fn drafted() -> Result<Vec<u8>, Fault> {
    rt::request_io("sr-query-draft", || {
        let mut bytes = Vec::new();
        io::stdin()
            .lock()
            .take(SOURCE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    })
    .await
    .map_err(|err| Fault::failed(err.to_string()))
}

/// `sr query code`: the answer of the editor for the name at a position, or for a symbol search, from the saved check.
/// A one-shot agent reads the saved bytes unless the editor argument supplies a version. The first query for a toolchain
/// builds its fact collector, and checks the project again with it.
pub(super) async fn code(
    runtime: &rt::Context,
    parsed: &Parsed,
    _format: Format,
    _env: Environment,
    (stdout, _): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let (path, draft) = editor::argument(parsed, true)?;
    let inputs = inputs(parsed)?;
    let encoding = encoding(parsed);
    let operation = parsed.value("operation").unwrap_or_default();
    let coded = match (operation, position(parsed)) {
        ("callees", Some(at)) => Coded::At(Asked::Callees, at),
        ("callers", Some(at)) => Coded::At(Asked::Callers, at),
        ("definition", Some(at)) => Coded::At(Asked::Definition, at),
        ("references", Some(at)) => Coded::At(Asked::References(true), at),
        ("implementations", Some(at)) => Coded::At(Asked::Implementations, at),
        ("type-definition", Some(at)) => Coded::At(Asked::Type, at),
        ("hover", Some(at)) => Coded::At(Asked::Hover, at),
        ("symbols", None) => Coded::Symbols(parsed.value("query").unwrap_or_default().to_owned()),
        _ => {
            let error = Diagnostic::error(
                "SR0004",
                "give `--operation symbols`, or another operation and `--position`",
            );
            return Err(super::fail(error, EXIT_USAGE));
        }
    };
    // A name at a position needs a reference, and the references of the facts are partial.
    let kind = if operation == "symbols" {
        Kind::Items
    } else {
        Kind::References
    };
    let request = inputs.request();
    let work = async {
        let (supplied, saved);
        let bytes: &[u8] = if draft.is_some() {
            supplied = drafted()
                .await
                .map_err(|error| vec![Diagnostic::error("SR0012", error.1)])?;
            &supplied
        } else {
            let (_, read) = runtime.read(path.clone()).await;
            saved = read
                .ok()
                .and_then(|(_, bytes)| bytes)
                .ok_or_else(|| vec![Diagnostic::error("SR0012", "cannot read the Rust file")])?;
            &saved
        };
        let text = str::from_utf8(bytes).map_err(|_| vec![Diagnostic::error("SR8301", "Rust source must be UTF-8")])?;
        let mut facts = Facts::read(&mut None, runtime, &request, (&path, &[])).await?;
        if let Some(toolchain) = facts.lacking() {
            let shown = async |begin| {
                if begin {
                    super::emit_line(
                        &mut io::stderr(),
                        format_args!(
                            "Building the fact collector of Rust {} · one time for each toolchain",
                            toolchain.release
                        ),
                    );
                }
            };
            collect(runtime, &request, toolchain, shown).await?;
            let start = path.parent().unwrap_or(&path);
            // A crate with errors gives facts too, so the verdict of the check does not end the query.
            check(runtime, &Request { start, ..request }).await.result?;
            facts = Facts::read(&mut None, runtime, &request, (&path, &[])).await?;
        }
        let answer = coded
            .answer(
                runtime,
                &mut facts,
                &[(&path, 0, text)],
                (&path, text, None),
                &Index::new(encoding, runtime.buffers()),
            )
            .await
            .map_err(|error| vec![error])?;
        let rendered =
            render::coded(&answer, encoding, true).map_err(|error| vec![Diagnostic::error("SR8301", error.1)])?;
        let (packages, whole) = facts.searched();
        let (mut units, mut complete) = (Writer::new(), whole && !answer.full());
        units.array_start();
        for known in facts.sources(&path, &answer) {
            known.write_source(&mut units, kind);
            complete &= known.coverage(kind) == Coverage::Complete;
        }
        units.array_end();
        Ok((rendered, packages, units.finish(), complete))
    };
    let result = rt::until(rt::sleep(rt::coordinator::LIMIT), work)
        .await
        .unwrap_or_else(|()| Err(vec![Diagnostic::error("SR8301", "the request outlasted its limit")]))
        .map_err(|errors| (errors, EXIT_FAILED))?;
    let mut out = Writer::new();
    out.object_start();
    out.key("type");
    out.string("code");
    out.key("path");
    out.display(path.display());
    out.key("operation");
    out.string(operation);
    let (result, packages, units, complete) = result;
    out.key("coverage");
    out.string(if complete { "complete" } else { "partial" });
    out.key("packages");
    out.strings(&packages);
    out.key("units");
    out.raw(&units);
    out.key("positionEncoding");
    out.string(encoding.name());
    out.key("result");
    out.raw(&result);
    out.object_end();
    writeln!(stdout, "{}", out.finish())
        .map_err(|err| super::fail(Diagnostic::error("SR0012", err.to_string()), EXIT_FAILED))
}

/// A one-shot agent reads saved bytes unless the existing editor argument supplies a version.
pub(super) async fn query(
    runtime: &rt::Context,
    parsed: &Parsed,
    _format: Format,
    _env: Environment,
    (stdout, _): (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let (path, draft) = editor::argument(parsed, true)?;
    let inputs = inputs(parsed)?;
    let encoding = encoding(parsed);
    let position = position(parsed);
    let method = match (parsed.value("operation"), parsed.value("position").is_some()) {
        (Some("diagnostics") | None, false) => Method::Diagnostics,
        (Some("format"), false) => Method::Format(None),
        (Some("tokens"), false) => Method::Tokens,
        (Some("folds"), false) => Method::Folds,
        (Some("symbols"), false) => Method::Symbols,
        (Some("selection"), true) if let Some(point) = position => Method::Selection(vec![point]),
        _ => {
            return Err(super::fail(
                Diagnostic::error(
                    "SR0004",
                    "use `--position line,column` only with `--operation selection`",
                ),
                EXIT_USAGE,
            ));
        }
    };
    let session = Session::new(runtime);
    let client = Client::new(runtime, &session, inputs.request(), encoding);
    let limit = match &draft {
        Some(draft) if parsed.value("timeout-ms").is_some() => draft.timeout,
        _ => LIMIT,
    };
    let deadline = Instant::now() + limit;
    let work = async {
        let mut workspace = Workspace::open(runtime, &client.request, &path, None)
            .await
            .map_err(|e| failed(&e))?;
        let (version, bytes) = if let Some(draft) = draft {
            (draft.version, drafted().await?)
        } else {
            let raw = workspace
                .engine
                .read(runtime, &path)
                .await
                .map_err(|e| failed(&e))?
                .ok_or_else(|| Fault::failed("SR0012: cannot read the Rust file"))?;
            if raw.len() > SOURCE_BYTES {
                return Err(Error::Limit("source bytes").into());
            }
            (0, raw.to_vec())
        };
        let text = String::from_utf8(bytes).map_err(|_| Fault::failed("SR8301: Rust source must be UTF-8"))?;
        let mut buffer = client.buffer(path, version, text)?;
        buffer
            .read((runtime, &mut workspace), encoding, &method, None, deadline, true)
            .await
    };
    let output = rt::until(rt::sleep(limit), work)
        .await
        .unwrap_or(Err(Fault::CANCELED))
        .map_err(|error| super::fail(Diagnostic::error("SR8301", error.1), EXIT_FAILED))?;
    writeln!(stdout, "{output}").map_err(|err| super::fail(Diagnostic::error("SR0012", err.to_string()), EXIT_FAILED))
}
