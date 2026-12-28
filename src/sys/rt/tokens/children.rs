//! The machine-backed child jobservers of a root. The actions of a root share one pool of spare machine slots, as the
//! children of Cargo share its jobserver ([`Lender`]). A child takes a slot only when it needs one, so no idle
//! action keeps a slot from a child that waits. An action with counted cores, and each action of a nested root, keeps
//! a pool of its own.

use std::{
    borrow::Cow,
    ffi::OsString,
    io,
    mem::DropGuard,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use super::{Backing, Held, Mutex, Token, host};
use crate::sys::rt::{Acquisition, Claims, Context, machine, until};

/// The lender of a root while an action uses it, and the count of those actions.
pub(super) type Shared = Arc<Mutex<Option<(Arc<Lender>, usize)>>>;

#[derive(Debug)]
enum Jobserver {
    Pool(
        #[cfg_attr(
            windows,
            expect(dead_code, reason = "the open handle keeps the semaphore for the children")
        )]
        host::Pool,
        String,
    ),
    #[cfg(target_os = "macos")]
    Helper,
    #[cfg(unix)]
    Pipe(std::io::PipeReader, std::io::PipeWriter, String),
}

impl Jobserver {
    fn flags(&self) -> Option<&str> {
        match self {
            Self::Pool(_, flags) => Some(flags),
            #[cfg(unix)]
            Self::Pipe(_, _, flags) => Some(flags),
            #[cfg(target_os = "macos")]
            Self::Helper => None,
        }
    }
}

/// The child jobserver of one action: its custody scope, and the pool that its children take tokens from.
#[derive(Debug)]
pub(super) struct Children {
    jobserver: Jobserver,
    scope: machine::Scope,
    _parent: Backing,
    /// The lender whose pool this is, with its place in the root.
    lender: Option<(Arc<Lender>, Shared)>,
    /// Whether the action left the lender.
    left: AtomicBool,
}

impl Children {
    fn new(
        context: &Context,
        parent: Backing,
        exclusive: bool,
        count: usize,
        start: super::CaseStart,
    ) -> io::Result<Arc<Self>> {
        let client = context
            .tokens
            .machine()
            .cloned()
            .ok_or_else(|| io::Error::other("machine admission is not initialized"))?;
        let count = count.max(1);
        let fixed = match &parent {
            Backing::Machine(lease) => lease.cores().saturating_sub(1).min(count - 1),
            Backing::Inherited(..) => 0,
        };
        let scope = machine::Scope::new(&client, exclusive, start != super::CaseStart::Ordinary)?;
        let private = match &parent {
            Backing::Machine(lease) => lease.cores() == 0 || fixed > 0,
            Backing::Inherited(..) => true,
        };
        let (jobserver, lender) = match start {
            #[cfg(target_os = "macos")]
            super::CaseStart::Helper => (Jobserver::Helper, None),
            #[cfg(unix)]
            super::CaseStart::Direct => {
                use std::os::fd::AsRawFd;
                let (read, write) = std::io::pipe()?;
                let flags = host::flags([read.as_raw_fd(), write.as_raw_fd()]);
                (Jobserver::Pipe(read, write, flags), None)
            }
            super::CaseStart::Ordinary if private => {
                let (pool, flags) = host::Pool::child(&scope.dir, scope.name(), (fixed, count))?;
                (Jobserver::Pool(pool, flags), None)
            }
            super::CaseStart::Ordinary => {
                let shared = Arc::clone(&context.tokens.lender);
                let (lender, pool, flags) = Lender::join(context, &client, &shared, count)?;
                (Jobserver::Pool(pool, flags), Some((lender, shared)))
            }
        };
        Ok(Arc::new(Self {
            jobserver,
            scope,
            _parent: parent,
            lender,
            left: AtomicBool::new(false),
        }))
    }

    /// Ends the account. The last action of a lender stops it, which gives each of its slots back. Returns that
    /// lender, whose end the caller can wait for.
    pub(super) fn stop(&self) -> Option<Arc<Lender>> {
        let (lender, shared) = self.lender.as_ref()?;
        if self.left.swap(true, Ordering::AcqRel) {
            return None;
        }
        let mut shared = shared.lock();
        let (_, users) = shared
            .as_mut()
            .expect("a lender stays in its root while an action uses it");
        *users -= 1;
        (*users == 0).then(|| {
            *shared = None;
            lender.stop();
            Arc::clone(lender)
        })
    }
}

/// The pool of spare machine slots that the actions of one root lend to their children. It borrows each slot that is
/// spare, and the child that needs a token takes it. While a request waits for a slot, the lender takes each token back as
/// it returns. A child that dies with a token keeps its slot until the last action leaves the lender, which then gives each
/// slot back.
#[derive(Debug)]
pub(super) struct Lender {
    pool: host::Pool,
    dir: std::path::PathBuf,
    stopped: AtomicBool,
    events: Arc<machine::Spares>,
    /// Local requests that still wait for quota.
    waiters: AtomicUsize,
    finished: AtomicBool,
    done: tokio::sync::Notify,
}

impl Lender {
    /// Takes a place in the lender of `shared` for one action, and starts it for the first one. Gives the pool and the
    /// value of `MAKEFLAGS` for the children of that action.
    fn join(
        context: &Context,
        client: &Arc<machine::Client>,
        shared: &Shared,
        count: usize,
    ) -> io::Result<(Arc<Self>, host::Pool, String)> {
        let mut shared = shared.lock();
        if let Some((lender, users)) = shared.as_mut() {
            let (pool, flags) = lender.pool.share()?;
            *users += 1;
            return Ok((Arc::clone(lender), pool, flags));
        }
        let events = client.listen()?;
        let dir = client.scope()?;
        let name = dir.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let (pool, flags) = host::Pool::child(&dir, name, (0, count))?;
        let lender = Arc::new(Self {
            pool: pool.clone(),
            dir,
            stopped: AtomicBool::new(false),
            events,
            waiters: AtomicUsize::new(0),
            finished: AtomicBool::new(false),
            done: tokio::sync::Notify::new(),
        });
        *shared = Some((Arc::clone(&lender), 1));
        drop(shared);
        let (serving, runtime, client) = (Arc::clone(&lender), context.clone(), Arc::clone(client));
        let running = runtime.jobs.start();
        drop(context.handle.spawn(async move {
            serving.serve(&runtime, &client).await;
            drop(running);
        }));
        Ok((lender, pool, flags))
    }

    pub(super) fn available(&self) {
        self.events.available.store(true, Ordering::Release);
        self.events.wake.notify_one();
    }

    /// Recalls loans while this request waits. Completion and cancellation both end the recall.
    pub(super) fn waiter(self: &Arc<Self>) -> impl Drop + use<> {
        self.waiters.fetch_add(1, Ordering::AcqRel);
        self.events.wake.notify_one();
        DropGuard::new(Arc::clone(self), |lender| {
            if lender.waiters.fetch_sub(1, Ordering::AcqRel) == 1 {
                lender.events.available.store(true, Ordering::Release);
                lender.events.wake.notify_waiters();
            }
        })
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        // An unwinding runtime polls no wait, so the stop ends the Windows wait itself.
        #[cfg(windows)]
        self.pool.cancel();
        self.events.wake.notify_waiters();
    }

    async fn joined(&self) {
        let mut done = std::pin::pin!(self.done.notified());
        done.as_mut().enable();
        if !self.finished.load(Ordering::Acquire) {
            done.await;
        }
    }

    /// Whether a request of this root or of the machine waits for a slot that the lender holds.
    fn recalled(&self) -> bool {
        self.events.recall.load(Ordering::Acquire) || self.waiters.load(Ordering::Acquire) > 0
    }

    /// Waits until the lender stops. With `recall`, the wait also ends when no request waits for a loan.
    async fn stopping(&self, recall: bool) {
        loop {
            let mut wake = std::pin::pin!(self.events.wake.notified());
            wake.as_mut().enable();
            if self.stopped.load(Ordering::Acquire) || recall && !self.recalled() {
                return;
            }
            wake.await;
        }
    }

    /// Waits until a child gives a token back, or until no request waits for one. The children of `cc` take each token
    /// again at once, so a wait for each loan lasts until their script ends.
    async fn returned(&self, runtime: &Context) -> io::Result<()> {
        #[cfg(windows)]
        self.pool.reset()?;
        let pool = self.pool.clone();
        let waits = Claims::new(1);
        let work = waits
            .work(
                runtime,
                move || {
                    // Cancellation returns a byte that the native wait already took.
                    let taken = |pool| DropGuard::new(pool, |pool: host::Pool| pool.give());
                    Ok(if pool.take_idle() {
                        Acquisition::Ready(taken(pool))
                    } else {
                        Acquisition::Wait(move |cancel: &AtomicBool| {
                            pool.wait(cancel)?;
                            Ok(taken(pool))
                        })
                    })
                },
                async {
                    self.stopping(true).await;
                    // The Windows semaphore waits on this event. Unix interrupts the read in its native helper.
                    #[cfg(windows)]
                    self.pool.cancel();
                },
            )
            .expect("one child pool has one return wait");
        work.await.map(|claim| drop(DropGuard::dismiss(claim.into_inner())))
    }

    async fn serve(self: Arc<Self>, runtime: &Context, client: &machine::Client) {
        let mut loans = Vec::new();
        loop {
            let mut wake = std::pin::pin!(self.events.wake.notified());
            wake.as_mut().enable();
            if self.stopped.load(Ordering::Acquire) {
                break;
            }
            while !loans.is_empty() && self.recalled() {
                match self.returned(runtime).await {
                    Ok(()) => drop(loans.pop()),
                    Err(error) => {
                        if error.kind() != io::ErrorKind::Interrupted {
                            client.stop();
                        }
                        break;
                    }
                }
            }
            if self.events.available.swap(false, Ordering::AcqRel) {
                while !self.stopped.load(Ordering::Acquire) && !self.recalled() {
                    // The last action stops the lender. The stop drops the request, and the drop cancels it. So the
                    // end waits for no answer of the service.
                    match until(self.stopping(false), runtime.tokens.optional()).await {
                        Ok(Ok(Some(token))) => {
                            if self.stopped.load(Ordering::Acquire) || self.recalled() {
                                drop(token);
                                break;
                            }
                            loans.push(token);
                            self.pool.give();
                        }
                        Ok(Ok(None)) | Err(()) => break,
                        Ok(Err(_)) => {
                            client.stop();
                            break;
                        }
                    }
                }
            }
            if self.stopped.load(Ordering::Acquire) {
                break;
            }
            wake.await;
        }
        // The process owner of the last action stops the lender only after its tree cleanup, or while unwinding.
        drop(loans);
        self.pool.remove();
        // A directory that stays holds no pool.
        drop(std::fs::remove_dir_all(&self.dir));
        self.finished.store(true, Ordering::Release);
        self.done.notify_waiters();
    }
}

impl Token {
    /// Once the last process that the owner pays for ends, stops its child account, waits for the lender that the stop
    /// ended, and waits for custody quiescence. A process of a grant that ends beside others of its grant leaves both to
    /// the last one.
    pub(crate) async fn finish_process(&self) -> io::Result<()> {
        let child = {
            let mut paying = self.owner.paying.lock();
            paying.processes = paying.processes.saturating_sub(1);
            if paying.processes > 0 {
                return Ok(());
            }
            paying.account.take()
        };
        if let Some(lender) = child.and_then(|child| child.stop()) {
            lender.joined().await;
        }
        if let Some(client) = self.owner.root.machine() {
            client.quiesce().await?;
        }
        Ok(())
    }

    /// Machine admission supplies these variables to each child. A local runtime passes them through.
    pub(crate) fn jobserver_variable(name: &str) -> bool {
        [
            "MAKEFLAGS",
            "CARGO_MAKEFLAGS",
            crate::format::trace::JOBSERVER_VARIABLE,
            machine::ROOT,
        ]
        .iter()
        .any(|key| crate::sys::process::same_variable(name, key))
    }

    pub(crate) fn environment<'e>(
        &self,
        context: &Context,
        environment: &'e [(OsString, OsString)],
        start: super::CaseStart,
    ) -> io::Result<Cow<'e, [(OsString, OsString)]>> {
        let mut paying = self.owner.paying.lock();
        paying.processes += 1;
        let Some(parent) = &self.owner.admission else {
            return Ok(Cow::Borrowed(environment));
        };
        if paying.account.is_none() {
            let count = match &paying.held {
                Held::Served(server) | Held::LocalGrant { server, .. } => server.count,
                Held::Grant(tokens) => tokens.len(),
                Held::Permit(..) => self.owner.root.count(),
                Held::Case(_) => 1,
            };
            let exclusive =
                self.owner.reservation.is_some() || matches!(parent, Backing::Inherited(parent, _) if parent.exclusive);
            let child = Children::new(context, parent.clone(), exclusive, count, start)?;
            paying.account = Some(child);
        }
        let child = paying.account.as_ref().expect("the child account is initialized");
        let variable = crate::format::trace::JOBSERVER_VARIABLE;
        let mut result = Vec::with_capacity(environment.len() + 4);
        result.extend(
            environment
                .iter()
                .filter(|(key, _)| key.to_str().is_none_or(|name| !Self::jobserver_variable(name)))
                .cloned(),
        );
        if let Some(flags) = child.jobserver.flags() {
            result.push(("MAKEFLAGS".into(), flags.into()));
            // As in Cargo, only rustc and build scripts get `CARGO_MAKEFLAGS`. A client reads it first, and `make` does not
            // replace it. So the children of a `make` that a test starts would wait for a token of this jobserver.
            if environment.iter().any(|(name, _)| name == "CARGO_MAKEFLAGS") {
                result.push(("CARGO_MAKEFLAGS".into(), flags.into()));
            }
        }
        result.push((variable.into(), child.scope.dir.clone().into_os_string()));
        // A nested subrosa joins the admission root of its caller, where its scope is.
        if let Some(root) = machine::chosen_root() {
            result.push((machine::ROOT.into(), root.into_os_string()));
        }
        // The trace already excludes the whole admission namespace (exec::trace::prefixes).
        Ok(Cow::Owned(result))
    }

    /// The named FIFO whose inherited write descriptor rustc checks with fstat.
    #[cfg(target_os = "macos")]
    pub(crate) fn jobserver_fifo(&self) -> Option<std::path::PathBuf> {
        if let Some(child) = &self.owner.paying.lock().account {
            return match &child.jobserver {
                Jobserver::Pool(pool, _) => Some(pool.path().to_owned()),
                Jobserver::Helper | Jobserver::Pipe(..) => None,
            };
        }
        self.owner
            .root
            .served
            .lock()
            .as_ref()
            .map(|served| served.host.path().to_owned())
    }

    /// Prepares the jobserver descriptors and the scope name of the child. Its hook allocates nothing.
    #[cfg(unix)]
    pub(crate) fn inherit(&self) -> Option<impl FnMut() -> io::Result<()> + use<>> {
        let held = self.owner.paying.lock();
        let child = held.account.as_ref()?;
        let descriptors = match &child.jobserver {
            Jobserver::Pool(pool, _) => pool.descriptors(),
            #[cfg(unix)]
            Jobserver::Pipe(read, write, _) => {
                use std::os::fd::AsRawFd;
                [read.as_raw_fd(), write.as_raw_fd()]
            }
            #[cfg(target_os = "macos")]
            Jobserver::Helper => return None,
        };
        let mut name = machine::Scope::name_child(&child.scope.dir);
        Some(move || {
            host::inherit(descriptors)?;
            name()
        })
    }

    /// Records the process `id` of a child that runs under the child scope of this token.
    pub(crate) fn started(&self, id: u32) -> io::Result<()> {
        match &self.owner.paying.lock().account {
            Some(child) => child.scope.started(id),
            None => Ok(()),
        }
    }
}
