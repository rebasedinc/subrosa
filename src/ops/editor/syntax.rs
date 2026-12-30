//! Private editor and agent views of one trusted project. A session belongs to one user.
//! The project owner supplies a fresh observation before each read and edit.
//! Dropping the request cancels delivery. Dropping the document closes this connection.

mod analysis;
mod storage;

use std::{
    cell::RefCell,
    path::Path,
    sync::{Arc, Weak},
    time::Instant,
};

use tokio::sync::{Semaphore, SemaphorePermit, watch};

pub use analysis::{Action, Findings};
use analysis::{Key, Output};
use storage::Ledger;
pub(super) use storage::Revision;

use crate::{digest::B3, engine::Engine, project::Edition, sys::rt};

const DOCUMENTS: usize = 128;
const REQUESTS: usize = 64;
pub(crate) const SOURCE_BYTES: usize = 512 * 1024;
const PATH_BYTES: usize = 4096;

/// A refusal never constitutes a clean answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The caller must capture the current document and project again.
    Stale,
    /// This reader ran out of time.
    Deadline,
    /// Admission failed before the operation could complete.
    Limit(&'static str),
    /// Subrosa could not verify a project input.
    Observation,
    /// The version moves backward or assigns different bytes to an existing version.
    Version,
    /// This operation has no applicable edits.
    NoEdit,
}

/// The project owner's observed inputs for one analysis context.
/// Borrow the existing engine so a client cannot advance its input revision during verification.
#[derive(Debug)]
pub struct Inputs<'e> {
    engine: Option<&'e mut Engine>,
    project: B3,
}

impl<'e> Inputs<'e> {
    /// Bind the project fingerprint to the engine that observed its inputs.
    pub fn new(engine: &'e mut Engine, project: B3) -> Self {
        Self {
            engine: Some(engine),
            project,
        }
    }

    pub(crate) async fn verify(&mut self, runtime: &rt::Context, project: B3, deadline: Instant) -> Result<(), Error> {
        if project != self.project {
            return Err(Error::Stale);
        }
        // A changed or interrupted verification can leave the engine on a later revision.
        // Only a complete, unchanged check can certify this observation again.
        let engine = self.engine.take().ok_or(Error::Stale)?;
        let stop = rt::sleep(deadline.saturating_duration_since(Instant::now()));
        match rt::until(stop, engine.drifted(runtime)).await {
            Ok(Ok(None)) => {
                self.engine = Some(engine);
                Ok(())
            }
            Ok(Ok(Some(_))) => Err(Error::Stale),
            Ok(Err(_)) => Err(Error::Observation),
            Err(()) => Err(Error::Deadline),
        }
    }
}

/// A verified view of the document and its project at the point of use.
#[derive(Clone, Copy, Debug)]
pub struct Snapshot<'a> {
    /// The document version in this connection.
    pub version: i32,
    /// The current saved or private bytes.
    pub bytes: &'a [u8],
    /// The edition of the containing crate.
    pub edition: Edition,
    /// An expression include uses a different grammar.
    pub expression: bool,
    /// The current project, target, features, compiler and observed input fingerprint.
    pub project: B3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Source {
    digest: B3,
    edition: Edition,
    expression: bool,
}

/// Syntax sharing stops at this boundary. An idle connection starts no worker.
#[derive(Debug)]
pub struct Session<'r> {
    runtime: &'r rt::Context,
    documents: Semaphore,
    requests: Semaphore,
    live: RefCell<Vec<Weak<Revision>>>,
    ledger: Arc<rt::Mutex<Ledger>>,
}

impl<'r> Session<'r> {
    /// Use the root's compute slot and byte account.
    pub fn new(runtime: &'r rt::Context) -> Self {
        Self {
            runtime,
            documents: Semaphore::new(DOCUMENTS),
            requests: Semaphore::new(REQUESTS),
            live: RefCell::default(),
            ledger: Arc::default(),
        }
    }

    /// Open a private connection to one document. A reconnect always gets a new lifetime.
    pub fn open(&self, path: &Path) -> Result<Document<'_>, Error> {
        if path.as_os_str().len() > PATH_BYTES {
            return Err(Error::Limit("document path"));
        }
        Ok(Document {
            session: self,
            _slot: self
                .documents
                .try_acquire()
                .map_err(|_| Error::Limit("open documents"))?,
            path: Arc::from(path),
            version: None,
            project: None,
            revision: None,
            changed: watch::channel(()).0,
        })
    }
}

/// Only the owner can advance a document. Replies hold no source or analysis buffers.
#[derive(Debug)]
pub struct Document<'s> {
    session: &'s Session<'s>,
    _slot: SemaphorePermit<'s>,
    path: Arc<Path>,
    version: Option<i32>,
    project: Option<B3>,
    revision: Option<Arc<Revision>>,
    changed: watch::Sender<()>,
}

/// A prior result expires when the last reader releases the revision.
#[derive(Clone, Debug)]
pub struct ResultId {
    path: Arc<Path>,
    version: i32,
    project: B3,
    revision: Weak<Revision>,
    index: usize,
}

impl ResultId {
    fn matches(&self, other: &Self) -> bool {
        self.version == other.version
            && self.path == other.path
            && self.project == other.project
            && self.index == other.index
            && self.revision.ptr_eq(&other.revision)
    }
}

/// Delivery authority for one connection. Dropping it cancels the reply.
#[derive(Debug)]
pub struct Reply {
    connection: watch::Receiver<()>,
    deadline: Instant,
    id: ResultId,
}

/// A checked answer borrows the open document. No edit can advance it during delivery.
#[derive(Debug)]
pub struct Report<'a> {
    /// The path in this connection.
    pub path: &'a Path,
    /// The version that the client can clear or edit.
    pub version: i32,
    /// BLAKE3 of the exact source.
    pub digest: B3,
    /// Source, grammar, project, compiler context and effective operation settings.
    pub revision: B3,
    /// An identifier for a subsequent pull.
    pub id: &'a ResultId,
    /// The syntax owner supplies byte ranges on this source.
    pub tree: rsc_syntax::SyntaxTree<'a>,
    /// A full report includes empty findings on removal.
    pub result: ResultKind<'a>,
}

/// Syntax diagnostics belong to the tree even when another operation fails.
#[derive(Debug)]
pub enum ResultKind<'a> {
    /// The current tree contains the syntax answer.
    Syntax,
    /// A recognized prior result still applies.
    Unchanged,
    /// A complete structural check.
    Lint(&'a Findings),
    /// The layout of the exact source.
    Format(&'a [u8]),
    /// The operation could not produce a complete answer.
    Incomplete(&'a [crate::diagnostic::Diagnostic]),
}

impl<'s> Document<'s> {
    /// Invalidate delivery before admission. A refused update must also retire the old version.
    pub fn update(&mut self, snapshot: Snapshot<'_>) -> Result<(), Error> {
        if self.version.is_some_and(|v| snapshot.version < v) {
            return Err(Error::Version);
        }
        let same_version = self.version == Some(snapshot.version);
        if snapshot.bytes.len() > SOURCE_BYTES {
            self.changed.send_replace(());
            self.revision = None;
            self.version = Some(snapshot.version);
            return Err(Error::Limit("source bytes"));
        }
        let current = self.revision.as_ref().filter(|_| same_version);
        if let Some(revision) = current
            && let Some(tree) = revision.tree()
        {
            if tree.source() != snapshot.bytes {
                return Err(Error::Version);
            }
            if revision.source.edition == snapshot.edition && revision.source.expression == snapshot.expression {
                if self.project.replace(snapshot.project) != Some(snapshot.project) {
                    self.changed.send_replace(());
                }
                return Ok(());
            }
        }
        let key = Source {
            digest: B3::of(snapshot.bytes),
            edition: snapshot.edition,
            expression: snapshot.expression,
        };
        if current.is_some_and(|revision| revision.source.digest != key.digest) {
            return Err(Error::Version);
        }
        self.changed.send_replace(());
        self.version = Some(snapshot.version);
        self.project = Some(snapshot.project);
        let old = self.revision.take();
        self.revision = Some(self.session.revision(key, snapshot.bytes, old)?);
        Ok(())
    }

    /// Completion can borrow a finished item tree after checking its grammar and the exact open text.
    pub(crate) fn items(&self, bytes: &[u8], edition: Edition) -> Option<rsc_syntax::SyntaxTree<'_>> {
        self.held(&self.path, bytes, crate::project::syntax(edition))?.tree()
    }

    /// A draft keeps the owner and its memory charge until the worker finishes.
    pub(super) fn held(&self, path: &Path, bytes: &[u8], edition: rsc_syntax::Edition) -> Option<&Arc<Revision>> {
        let revision = self.revision.as_ref()?;
        if path != &*self.path
            || revision.source.expression
            || crate::project::syntax(revision.source.edition) != edition
        {
            return None;
        }
        (revision.tree()?.source() == bytes).then_some(revision)
    }

    /// Capture the connection before returning the future. Each reader has its own deadline.
    pub fn request<'a>(
        &self,
        action: Action<'a>,
        deadline: Instant,
    ) -> impl Future<Output = Result<Reply, Error>> + use<'s, 'a> {
        let session = self.session;
        let mut connection = self.changed.subscribe();
        let start = (|| {
            let now = Instant::now();
            if deadline <= now {
                return Err(Error::Deadline);
            }
            if deadline.duration_since(now) > rt::coordinator::LIMIT {
                return Err(Error::Limit("request duration"));
            }
            let revision = self.revision.as_ref().ok_or(Error::Stale)?;
            let slot = session
                .requests
                .try_acquire()
                .map_err(|_| Error::Limit("pending requests"))?;
            Ok((
                slot,
                Arc::downgrade(revision),
                Key::new(action)?,
                self.project.ok_or(Error::Stale)?,
                Arc::clone(&self.path),
                self.version.ok_or(Error::Stale)?,
            ))
        })();
        async move {
            let (_slot, weak, key, project, path, version) = start?;
            if Instant::now() >= deadline {
                return Err(Error::Deadline);
            }
            let revision = weak.upgrade().ok_or(Error::Stale)?;
            let stop = async {
                match rt::until(
                    connection.changed(),
                    rt::sleep(deadline.saturating_duration_since(Instant::now())),
                )
                .await
                {
                    Ok(()) => Error::Deadline,
                    Err(_) => Error::Stale,
                }
            };
            let index = rt::until(stop, revision.compute(session.runtime, key, action)).await??;
            let reply = Reply {
                connection,
                deadline,
                id: ResultId {
                    path,
                    version,
                    project,
                    revision: weak,
                    index,
                },
            };
            reply.current()?;
            Ok(reply)
        }
    }

    /// Check fresh project and source observations before exposing any diagnostics or edits.
    pub async fn read<'a>(
        &'a self,
        reply: &'a Reply,
        inputs: &mut Inputs<'_>,
        now: Snapshot<'_>,
        action: Action<'_>,
        previous: Option<&ResultId>,
    ) -> Result<Report<'a>, Error> {
        reply.current()?;
        let revision = self.revision.as_ref().ok_or(Error::Stale)?;
        let source = revision.source;
        if !self.changed.subscribe().same_channel(&reply.connection)
            || self.version != Some(now.version)
            || self.project != Some(now.project)
            || source.edition != now.edition
            || source.expression != now.expression
        {
            return Err(Error::Stale);
        }
        let tree = revision.tree().ok_or(Error::Stale)?;
        let answer = revision.answer(reply.id.index).ok_or(Error::Stale)?;
        if tree.source() != now.bytes || answer.key != Key::new(action)? {
            return Err(Error::Stale);
        }
        inputs.verify(self.session.runtime, now.project, reply.deadline).await?;
        let result = match &answer.output {
            Output::Incomplete(errors) => ResultKind::Incomplete(errors),
            Output::Format(None) => ResultKind::Format(tree.source()),
            Output::Format(Some(layout)) => ResultKind::Format(layout),
            _ if previous.is_some_and(|id| id.matches(&reply.id)) => ResultKind::Unchanged,
            Output::Lint(report) => ResultKind::Lint(report),
            Output::Syntax => ResultKind::Syntax,
        };
        reply.current()?;
        Ok(Report {
            path: &self.path,
            version: now.version,
            digest: source.digest,
            revision: answer.key.fingerprint(now.project, source),
            id: &reply.id,
            tree,
            result,
        })
    }

    /// Check the proposed formatting again against the exact bytes at application.
    pub async fn apply<'a>(
        &'a self,
        reply: &'a Reply,
        inputs: &mut Inputs<'_>,
        now: Snapshot<'_>,
        options: rsc_fmt::Options,
    ) -> Result<&'a [u8], Error> {
        match self
            .read(reply, inputs, now, Action::Format(options), None)
            .await?
            .result
        {
            ResultKind::Format(layout) => Ok(layout),
            _ => Err(Error::NoEdit),
        }
    }
}

impl Reply {
    fn current(&self) -> Result<(), Error> {
        if !matches!(self.connection.has_changed(), Ok(false)) {
            return Err(Error::Stale);
        }
        if Instant::now() >= self.deadline {
            return Err(Error::Deadline);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
