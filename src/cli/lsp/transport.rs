//! One input thread and one output thread belong to the command. Neither holds a compute slot.
//! The runtime drops both channels at shutdown, including after a stalled pipe.

use std::{
    borrow::Cow,
    collections::{BTreeSet, VecDeque},
    io::{self, Write},
    path::PathBuf,
    time::Instant,
};
use tokio::sync::{mpsc, oneshot};

use super::{
    Call, Client, EXIT_FAILED, Encoding, Environment, Failed, Fault, Format, LIMIT, MESSAGE_BYTES, Parsed, Request,
    Saved, Session, Toolchain, Value, inputs, message, rt,
};
use crate::{
    diagnostic::Diagnostic,
    format::json::{self, Writer},
    ops::editor::{self, facts::Names},
};

type Incoming = Result<Call, Fault>;
type Output = (String, oneshot::Sender<io::Result<()>>);

struct Inbox {
    reader: mpsc::Receiver<io::Result<Incoming>>,
    queued: VecDeque<Incoming>,
}

fn pipes() -> io::Result<(Inbox, mpsc::Sender<Output>)> {
    let (tx, reader) = mpsc::channel(2);
    let (writer, mut rx) = mpsc::channel::<Output>(1);
    rt::io_thread().name("sr-lsp-in".into()).spawn(move || {
        let mut input = io::stdin().lock();
        while !tx.is_closed() {
            let packet = match json::frame(&mut input, MESSAGE_BYTES) {
                Ok(None) => break,
                Ok(Some(body)) => Ok(Call::read(&body)),
                Err(error) => Err(error),
            };
            let failed = packet.is_err();
            if tx.blocking_send(packet).is_err() || failed {
                break;
            }
        }
    })?;
    rt::io_thread().name("sr-lsp-out".into()).spawn(move || {
        while let Some((text, ack)) = rx.blocking_recv() {
            let mut out = io::stdout().lock();
            let result = write!(out, "Content-Length: {}\r\n\r\n{text}", text.len()).and_then(|()| out.flush());
            if ack.send(result).is_err() {
                break;
            }
        }
    })?;
    Ok((
        Inbox {
            reader,
            queued: VecDeque::new(),
        },
        writer,
    ))
}

async fn send(writer: &mpsc::Sender<Output>, text: String) -> io::Result<()> {
    rt::until(rt::sleep(LIMIT), async {
        let (ack, answer) = oneshot::channel();
        writer.send((text, ack)).await.map_err(|_| io::ErrorKind::BrokenPipe)?;
        answer.await.map_err(|_| io::ErrorKind::BrokenPipe)?
    })
    .await
    .map_err(|()| io::ErrorKind::TimedOut)?
}

fn interrupts(next: &Call, current: &Call) -> Option<Fault> {
    if next.id.is_none() && next.method == "$/cancelRequest" && next.canceled() == current.id {
        return Some(Fault::CANCELED);
    }
    if matches!(
        next.method.as_str(),
        "textDocument/didChange" | "textDocument/didClose" | "textDocument/didOpen"
    ) && next.id.is_none()
        && next.uri() == current.uri()
    {
        return Some(Fault::STALE);
    }
    None
}

impl Inbox {
    async fn next(&mut self) -> io::Result<Option<Incoming>> {
        if let Some(next) = self.queued.pop_front() {
            return Ok(Some(next));
        }
        rt::until(rt::sleep(rt::coordinator::LIMIT), self.reader.recv())
            .await
            .map_err(|()| io::ErrorKind::TimedOut)?
            .transpose()
    }

    /// Preserve notification order. A waiting request can see a later cancellation or change before dispatch.
    async fn answer(&mut self, client: &mut Client<'_>, call: &Call) -> io::Result<Result<String, Fault>> {
        for other in self.queued.iter().flatten() {
            if let Some(error) = interrupts(other, call) {
                return Ok(Err(error));
            }
        }
        let mut bytes: usize = self.queued.iter().flatten().map(|item| item.params.len()).sum();
        let Some(remaining) = call.deadline.checked_duration_since(Instant::now()) else {
            return Ok(Err(Fault::CANCELED));
        };
        let action = client.answer(call, call.deadline);
        let mut action = std::pin::pin!(action);
        let work = async {
            while self.queued.len() < 32 && bytes < 2 * MESSAGE_BYTES {
                let item = match rt::until(self.reader.recv(), action.as_mut()).await {
                    Ok(result) => return Ok(result),
                    Err(None) => break,
                    Err(Some(packet)) => packet?,
                };
                let stopped = item.as_ref().ok().and_then(|other| interrupts(other, call));
                if let Ok(incoming) = &item {
                    bytes += incoming.params.len();
                }
                self.queued.push_back(item);
                if let Some(error) = stopped {
                    return Ok(Err(error));
                }
            }
            Ok(action.await)
        };
        rt::until(rt::sleep(remaining), work)
            .await
            .unwrap_or(Ok(Err(Fault::CANCELED)))
    }
}

/// The reply to `initialize`. Only a client that takes `versioned` document edits gets renames, and only one that `runs`
/// the command [`super::render::RUN`] gets the tests and the programs of a document.
fn initialize(encoding: Encoding, versioned: bool, runs: bool) -> String {
    let mut out = Writer::new();
    out.object_start();
    out.key("capabilities");
    out.object_start();
    out.key("positionEncoding");
    out.string(encoding.name());
    out.key("textDocumentSync");
    out.raw(r#"{"openClose":true,"change":2,"save":true}"#);
    out.key("diagnosticProvider");
    out.raw(r#"{"interFileDependencies":true,"workspaceDiagnostics":false}"#);
    out.key("codeActionProvider");
    out.raw(r#"{"codeActionKinds":["quickfix"]}"#);
    out.key("completionProvider");
    out.raw(r#"{"triggerCharacters":[":","."]}"#);
    out.key("signatureHelpProvider");
    out.raw(r#"{"triggerCharacters":["(",","]}"#);
    for name in [
        "callHierarchyProvider",
        "definitionProvider",
        "documentFormattingProvider",
        "documentHighlightProvider",
        "documentRangeFormattingProvider",
        "documentSymbolProvider",
        "foldingRangeProvider",
        "hoverProvider",
        "implementationProvider",
        "inlayHintProvider",
        "referencesProvider",
        "selectionRangeProvider",
        "typeDefinitionProvider",
        "workspaceSymbolProvider",
    ] {
        out.key(name);
        out.bool(true);
    }
    if runs {
        out.key("codeLensProvider");
        out.raw("{}");
    }
    if versioned {
        out.key("renameProvider");
        out.raw(r#"{"prepareProvider":true}"#);
    }
    out.key("semanticTokensProvider");
    out.raw(
        r#"{"legend":{"tokenTypes":["keyword","comment","string","number","typeParameter"],"tokenModifiers":[]},"full":true}"#,
    );
    out.key("workspace");
    out.raw(r#"{"workspaceFolders":{"supported":true,"changeNotifications":false}}"#);
    out.object_end();
    // The editor is a preview until its release checks pass (owner, 2026-12-20).
    out.key("serverInfo");
    out.object_start();
    out.key("name");
    out.string("sr");
    out.key("version");
    out.string(&format!("{} preview", crate::VERSION));
    out.object_end();
    out.object_end();
    out.finish()
}

/// The requests that the client asks for its inlay hints and for its code lenses again, by the name of the capability. The
/// protocol gives them no parameters.
const REFRESHES: [(&str, &str); 2] = [
    (
        "inlayHint",
        r#"{"jsonrpc":"2.0","id":"sr/hints","method":"workspace/inlayHint/refresh"}"#,
    ),
    (
        "codeLens",
        r#"{"jsonrpc":"2.0","id":"sr/runs","method":"workspace/codeLens/refresh"}"#,
    ),
];

/// The request for each change of a project file. The client sends the save of an open document as `didSave`.
fn watch() -> String {
    message::request("sr/watch", "client/registerCapability", |out| {
        out.key("registrations");
        out.raw(
            r#"[{"id":"sr/watch","method":"workspace/didChangeWatchedFiles","registerOptions":{"watchers":[{"globPattern":"**/{subrosa.toml,subrosa.lock,subrosa.rules,Cargo.toml,Cargo.lock}"}]}}]"#,
        );
    })
}

pub(super) fn log(reason: impl std::fmt::Display) -> String {
    message::notification("window/logMessage", |out| {
        out.key("type");
        out.u64(1);
        out.key("message");
        out.display(reason);
    })
}

/// The messages that begin or end progress `work` of `title`. Each progress has its own token.
fn progress(title: &str, work: u32, begin: bool) -> Vec<String> {
    let token = format!("{title}/{work}");
    let mut texts = Vec::new();
    if begin {
        texts.push(message::request(&token, "window/workDoneProgress/create", |out| {
            out.key("token");
            out.string(&token);
        }));
    }
    texts.push(message::notification("$/progress", |out| {
        out.key("token");
        out.string(&token);
        out.key("value");
        out.object_start();
        out.key("kind");
        out.string(if begin { "begin" } else { "end" });
        if begin {
            out.key("title");
            out.string(title);
        }
        out.object_end();
    }));
    texts
}

enum Phase {
    Start,
    Ready,
    Shutdown,
}

/// One connection can request one collector and one group of public names at a time.
enum Fetch {
    Collector(Value<Toolchain>, bool),
    Names(Names),
}

enum Fetched {
    Collector(Result<(), Vec<Diagnostic>>),
    Names(BTreeSet<PathBuf>),
}

/// Run beside the messages until the connection ends. Log each new reason for a failed collector once.
async fn fetches(
    (runtime, request): (&rt::Context, &Request<'_>),
    writer: mpsc::Sender<Output>,
    mut asked: rt::Receiver<Fetch>,
    ended: rt::Sender<Fetched>,
) {
    let (mut work, mut logged) = (0_u32, String::new());
    while let Some(fetch) = asked.next().await {
        let (toolchain, shows) = match fetch {
            Fetch::Collector(toolchain, shows) => (toolchain, shows),
            Fetch::Names(names) => {
                ended.send(Fetched::Names(names.collect(runtime, &request.env.vars).await));
                continue;
            }
        };
        work = work.wrapping_add(1);
        // A stalled client also stops the messages, which report it.
        let shown = async |begin| {
            for text in progress("sr build fact collector", work, begin)
                .into_iter()
                .filter(|_| shows)
            {
                drop(send(&writer, text).await);
            }
        };
        let end = Box::pin(editor::collect(runtime, request, &toolchain, shown)).await;
        let reason = end.as_ref().err().and_then(|errors| errors.first().map(super::logged));
        // A request that follows the log gets the same reason.
        ended.send(Fetched::Collector(end));
        if let Some(reason) = reason.filter(|reason| *reason != logged) {
            drop(send(&writer, log(&reason)).await);
            logged = reason;
        }
    }
}

async fn run(
    client: &mut Client<'_>,
    (mut inbox, writer): (Inbox, mpsc::Sender<Output>),
    (asks, mut ended): (rt::Sender<Fetch>, rt::Receiver<Fetched>),
) -> io::Result<()> {
    let mut phase = Phase::Start;
    let mut check: Option<Saved<'_>> = None;
    let mut indexing: Option<PathBuf> = None;
    // The progress of the saved checks: its number, and whether the client shows it now.
    let (mut work, mut shown) = (0_u32, false);
    // Whether the client watches the project files when the server asks.
    let mut watches = false;
    // A check gives new hints and tests once the public names of its plan are ready.
    let refresh = async |client: &Client<'_>| {
        for &text in &client.refreshes {
            send(&writer, text.to_owned()).await?;
        }
        Ok::<_, io::Error>(())
    };
    loop {
        // One progress covers each check that waits. Its end tells the client that the last result is complete.
        let busy = check.is_some() || indexing.is_some();
        if client.progress && shown != busy {
            shown = busy;
            work = work.wrapping_add(u32::from(shown));
            for text in progress("sr check", work, shown) {
                send(&writer, text).await?;
            }
        }
        // The compiler runs in other processes. Syntax requests keep their order and deadlines.
        let packet = match &mut check {
            None => match rt::until(ended.next(), inbox.next()).await {
                Ok(packet) => packet?,
                Err(Some(Fetched::Collector(end))) => {
                    client.fetched(end);
                    check = client.check();
                    continue;
                }
                Err(Some(Fetched::Names(ready))) => {
                    if let Some(file) = indexing.take()
                        && let Some(facts) = &mut client.facts
                    {
                        facts.publish(client.runtime, &file, &ready).await;
                        if let Some(names) = facts.missing_names() {
                            indexing = Some(file);
                            asks.send(Fetch::Names(names));
                            continue;
                        }
                        refresh(client).await?;
                    }
                    continue;
                }
                Err(None) => break,
            },
            Some(saved) => match rt::until(saved.next(), inbox.next()).await {
                Ok(packet) => packet?,
                Err(None) => {
                    for text in client.early(saved).await {
                        send(&writer, text).await?;
                    }
                    continue;
                }
                Err(Some(outcome)) => {
                    if let Some(facts) = &mut client.facts {
                        facts.checked();
                    }
                    // The progress of the check also covers the public names that completion reads.
                    if let Some(names) = client.publish(&saved.start, &mut indexing).await {
                        asks.send(Fetch::Names(names));
                    }
                    if let Some(toolchain) = client.lacking() {
                        asks.send(Fetch::Collector(toolchain, client.progress));
                    }
                    let texts = client.checked(outcome);
                    check = client.check();
                    for text in texts {
                        send(&writer, text).await?;
                    }
                    if indexing.is_none() {
                        refresh(client).await?;
                    }
                    continue;
                }
            },
        };
        let Some(packet) = packet else { break };
        let call = match packet {
            Ok(call) => call,
            Err(error) => {
                send(&writer, message::response(None, Err(error))).await?;
                continue;
            }
        };
        let Some(id) = &call.id else {
            match call.method.as_str() {
                "exit" => {
                    return match phase {
                        Phase::Shutdown => Ok(()),
                        _ => Err(io::Error::other("exit before shutdown")),
                    };
                }
                "initialized" if watches => {
                    watches = false;
                    send(&writer, watch()).await?;
                }
                "textDocument/didSave" | "workspace/didChangeWatchedFiles" if matches!(phase, Phase::Ready) => {
                    // A pending check of the same document already reads this version.
                    // Each other save changes the files of the pending check, so the check starts again.
                    if let Some(saved) = call.saved()
                        && let Some(uri) = client.reader(&saved)
                        && (uri != saved || client.saved.first() != Some(&uri))
                        && let Some(doc) = client.open.get(&uri)
                    {
                        // A new project policy can invalidate checked edits without changing the source.
                        for shown in client.shown.values_mut() {
                            if !shown.fixes.is_empty() && doc.path.starts_with(&shown.root) {
                                shown.fixes.clear();
                            }
                        }
                        if !client.saved.contains(&uri) {
                            client.saved.push(uri);
                        }
                        check = client.check();
                    }
                }
                "textDocument/didOpen" | "textDocument/didChange" | "textDocument/didClose"
                    if matches!(phase, Phase::Ready) =>
                {
                    // Retire just this reader. Another document can still need the pending check.
                    let uri = call.uri();
                    client.saved.retain(|saved| Some(saved.as_str()) != uri.as_deref());
                    check.take_if(|saved| !client.saving().any(|file| file.parent() == Some(&saved.start)));
                    let synchronized = client.synchronize(&call);
                    if let Err(error) = &synchronized {
                        send(&writer, log(format_args!("SR8301: {}", error.1))).await?;
                    }
                    for uri in client.retire(&call) {
                        send(&writer, client.published(&uri, None, "[]")).await?;
                    }
                    if check.is_none() {
                        check = client.check();
                    }
                    // A client that does not pull gets the syntax diagnostics of each version. A newer change of the
                    // document stops the pull of an older one.
                    if let Some(uri) = call.uri().filter(|_| !client.pulls && synchronized.is_ok())
                        && call.method != "textDocument/didClose"
                    {
                        let pull = Call::diagnostic(&uri);
                        let answer = match &mut check {
                            Some(saved) => saved.beside(inbox.answer(client, &pull)).await?,
                            None => inbox.answer(client, &pull).await?,
                        };
                        match answer {
                            Ok(result) => {
                                if let Some(text) = client.pushed(&uri, &result) {
                                    send(&writer, text).await?;
                                }
                            }
                            Err(Fault(code, _)) if [Fault::STALE.0, Fault::CANCELED.0].contains(&code) => {}
                            Err(Fault(_, reason)) => send(&writer, log(reason)).await?,
                        }
                    }
                }
                _ => {}
            }
            continue;
        };
        let answer = match (&phase, call.method.as_str()) {
            (Phase::Start, "initialize") => match call.encoding() {
                Some(encoding) => {
                    client.encoding = encoding;
                    client.progress = call.capability(&["window", "workDoneProgress"]) == Some("true");
                    client.pulls = call.capability(&["textDocument", "diagnostic"]).is_some();
                    watches =
                        call.capability(&["workspace", "didChangeWatchedFiles", "dynamicRegistration"]) == Some("true");
                    let operations = call.capability(&["workspace", "workspaceEdit", "resourceOperations"]);
                    client.moves = operations.is_some_and(|operations| operations.contains(r#""rename""#));
                    client.offsets = call.capability(&[
                        "textDocument",
                        "signatureHelp",
                        "signatureInformation",
                        "parameterInformation",
                        "labelOffsetSupport",
                    ]) == Some("true");
                    phase = Phase::Ready;
                    let refreshes = REFRESHES
                        .into_iter()
                        .filter(|(name, _)| call.capability(&["workspace", name, "refreshSupport"]) == Some("true"));
                    client.refreshes = refreshes.map(|(_, text)| text).collect();
                    let commands = call.capability(&["experimental", "commands", "commands"]);
                    let runs = commands.is_some_and(|commands| commands.contains(super::render::RUN));
                    let versioned = call.capability(&["workspace", "workspaceEdit", "documentChanges"]);
                    Ok(initialize(encoding, versioned == Some("true"), runs))
                }
                None => Err(Fault::PARAMS),
            },
            (Phase::Start, _) => Err(Fault(-32002, Cow::Borrowed("Server not initialized"))),
            (Phase::Shutdown, _) | (_, "initialize") => Err(Fault::REQUEST),
            (Phase::Ready, "shutdown") => {
                phase = Phase::Shutdown;
                check = None;
                indexing = None;
                client.saved.clear();
                client.shown.clear();
                client.open.clear();
                client.workspace = None;
                client.facts = None;
                Ok("null".to_owned())
            }
            (Phase::Ready, _) => match &mut check {
                Some(saved) => saved.beside(inbox.answer(client, &call)).await?,
                None => inbox.answer(client, &call).await?,
            },
        };
        let mut text = message::response(Some(id), answer);
        if text.len() > MESSAGE_BYTES {
            text = message::response(Some(id), Err(Fault::failed("SR8301: response exceeds 4 MiB")));
        }
        send(&writer, text).await?;
    }
    Ok(())
}

pub(in crate::cli) async fn serve(
    runtime: &rt::Context,
    parsed: &Parsed,
    _format: Format,
    _env: Environment,
    _output: (&mut impl Write, &mut String),
) -> Result<(), Failed> {
    let inputs = inputs(parsed)?;
    let session = Session::new(runtime);
    let request = inputs.request();
    let mut client = Client::new(runtime, &session, inputs.request(), Encoding::default());
    let work = async {
        let (inbox, writer) = pipes()?;
        let ((asks, asked), (ends, ended)) = (rt::channel(), rt::channel());
        let fetches = fetches((runtime, &request), writer.clone(), asked, ends);
        // The messages hold the sender of each question, so the fetches never end first.
        let messages = run(&mut client, (inbox, writer), (asks, ended));
        rt::until(fetches, messages).await.unwrap_or(Ok(()))
    };
    work.await
        .map_err(|error| crate::cli::fail(Diagnostic::error("SR8301", error.to_string()), EXIT_FAILED))
}
