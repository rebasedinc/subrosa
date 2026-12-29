//! The runtime adapter. Domain code uses standard futures and owned values.

mod bytes;
mod claims;
mod files;
mod interrupt;
mod machine;
mod mutex;
#[cfg(target_os = "linux")]
pub(crate) use machine::action_limit;
#[cfg(windows)]
pub(crate) use machine::helper_program;
#[cfg(target_os = "linux")]
pub(crate) use machine::memory_root;
#[cfg(unix)]
pub(crate) use machine::private_root;
pub use machine::process_namespace;
#[cfg(target_os = "macos")]
pub use machine::short_temporary;
#[cfg(target_os = "macos")]
pub(crate) use machine::user_temporary;
pub(crate) use machine::{
    Holder, ROOT as ADMISSION_ROOT, capacity, chosen_root, flush, holders, installed, memory, record, waiting,
};
pub(crate) use machine::{coordinator, independent};
mod tokens;
mod trace;

use bytes::Account;
pub use bytes::{Budget, Bytes};
pub(crate) use bytes::{Buffer, Charge, Filling, Reservation};
pub(crate) use claims::{Acquisition, Claim, Claims, Lease};
pub(crate) use files::{Listing, Read};
#[cfg(unix)]
pub(crate) use interrupt::ProgramSignals;
#[cfg(unix)]
pub(crate) use interrupt::defaults as default_interrupts;
#[cfg(windows)]
pub(crate) use interrupt::pass as pass_interrupts;
pub(crate) use interrupt::{arrived as interrupted, ended as end_interrupted};
pub(crate) use mutex::Mutex;
#[cfg(unix)]
pub(crate) use tokens::start_case;
pub(crate) use tokens::{CaseStart, Owner, Paid};
pub use tokens::{MOST_TOKENS, Serving, Token, Tokens};

pub(crate) use trace::Trace;

use std::{
    any::Any,
    fmt,
    future::Future,
    io,
    pin::{Pin, pin},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};

use tokio::{
    runtime,
    sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinHandle,
};

/// Microseconds in a duration, up to the largest value a timing record holds.
#[must_use]
pub fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// Microseconds since the start of an operation.
#[must_use]
pub fn elapsed(start: Instant) -> u64 {
    micros(start.elapsed())
}

/// Builds a thread for blocking host I/O. Windows filesystem observers also run on the calling thread's stack.
pub(crate) fn io_thread() -> std::thread::Builder {
    let thread = std::thread::Builder::new();
    #[cfg(unix)]
    let thread = thread.stack_size(64 * 1024);
    thread
}

/// Runs one blocking operation for a command that owns its process. A runtime job would
/// hold shutdown open if the peer stopped responding. Cancellation drops the receiver.
pub(crate) async fn request_io<T: Send + 'static>(
    name: &'static str,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let (sent, mut pending) = channel();
    io_thread().name(name.to_owned()).spawn(move || {
        sent.send(work());
    })?;
    pending.next().await.ok_or(io::ErrorKind::BrokenPipe)?
}

/// The worker count for file work. Four threads of an M1 Pro look up 10,688 paths of APFS in 4.7 ms, two in 8.7 ms, and
/// eight in 7.0 ms, because the lookups of one volume share kernel locks.
const WORKERS: usize = 4;
/// Heavy computations cannot occupy the file workers.
const COMPUTE_WORKERS: usize = 1;
/// The stack of the root thread and of each worker, the same on each host. The main thread of Windows has 1 MiB, which a
/// debug subrosa passes (the nix oracle). The stack of the root does not grow with the depth of a graph.
const ROOT_STACK: usize = 8 * 1024 * 1024;
/// Maximum inputs in one worker job.
pub(crate) const BATCH: usize = 64;
/// Maximum inputs in one admitted batch.
pub const INPUT_BATCH: usize = WORKERS * BATCH;
/// Maximum stats in one worker job. A stat holds no buffer, and one job round trip costs more than 64 stats.
const STAT_BATCH: usize = 4096;
/// Maximum stats in one admitted batch.
pub const STAT_INPUT_BATCH: usize = WORKERS * STAT_BATCH;
/// Small file effects run on the root while their accumulated turn time stays below this limit. A turn spans one root
/// park to the next. A small project then starts no worker thread, and a large one waits about one turn for its
/// workers. A build parks while its processes run, so the small effects of each action run on the root and wake no
/// worker.
const INLINE: Duration = Duration::from_millis(1);
/// A file effect over at most this many bytes is small.
const INLINE_BYTES: usize = 64 * 1024;
/// Each buffer class shares this capacity across workers and retained engine reads.
const BUFFER_BYTES: usize = 512 * 1024 * 1024;
const GRAPH_BYTES: usize = 4 * 1024 * 1024 * 1024;
/// The aggregate ceiling of one root account. Optional classes leave `BUFFER_BYTES` of it to required classes.
const ACCOUNT_BYTES: usize = 4 * 1024 * 1024 * 1024;
/// Captured child output kept in memory, across all children of a root.
const CAPTURE_BYTES: usize = 64 * 1024 * 1024;
/// Spooled child output on disk, outside the memory account.
const SPOOL_BYTES: usize = 1024 * 1024 * 1024;

/// One local executor and its blocking workers.
///
/// Workers start on demand and stay until the runtime ends. Tokio panics on the root thread only when a worker cannot
/// start and no worker lives, because it then keeps the job queued with no thread to run it. So once one worker runs,
/// a host that refuses a thread, as a full process limit of a container does, delays a job and does not end the run.
/// The first worker that cannot start is a host failure.
#[derive(Debug)]
pub struct Runtime {
    inner: runtime::Runtime,
    context: Context,
}

/// Keeps a nested command's counted implicit slot through its final program.
#[derive(Debug)]
pub struct RetainedDelegation {
    _parent: Option<Arc<machine::Inherited>>,
}

/// The Cargo answer path runs under the same counted implicit slot as its caller.
pub(crate) fn cargo_reservation() -> io::Result<impl std::fmt::Debug> {
    machine::Inherited::load()
}

impl Runtime {
    /// Retains the inherited slot after root work ends. `exec` selects a final program that replaces this process.
    ///
    /// # Errors
    /// Returns a native descriptor error before that program starts.
    pub fn retain_delegation(&self, exec: bool) -> io::Result<RetainedDelegation> {
        let parent = self.context.tokens.inherited().cloned();
        if exec && let Some(parent) = &parent {
            parent.for_exec()?;
        }
        Ok(RetainedDelegation { _parent: parent })
    }

    /// Creates a runtime for this user's machine budget. Admission starts after command parsing, before work starts.
    /// The program handles [`admission_role`] before it creates this runtime.
    pub fn for_machine() -> io::Result<Self> {
        let runtime = Self::new()?;
        runtime.context.tokens.enable_machine();
        Ok(runtime)
    }
    /// Creates a root runtime without starting worker threads.
    pub fn new() -> io::Result<Self> {
        crate::model::hash::FastState::try_new()?;
        #[cfg(target_os = "macos")]
        crate::sys::process::prepare_fork();
        #[cfg(target_os = "linux")]
        reserve_descriptors();
        let inline = Arc::new(AtomicU64::new(0));
        let turn = Arc::clone(&inline);
        let mut builder = runtime::Builder::new_current_thread();
        builder
            .max_blocking_threads(WORKERS + COMPUTE_WORKERS + 1)
            // Tokio stops a worker after 10 s with no job, and a build waits longer than that for rustc.
            .thread_keep_alive(Duration::MAX)
            .thread_name("sr-worker")
            .thread_stack_size(ROOT_STACK)
            .on_thread_park(move || turn.store(0, Ordering::Relaxed));
        // Unix signals and child processes need the I/O driver. Deadlines need the timer.
        #[cfg(unix)]
        builder.enable_io();
        builder.enable_time();
        let inner = builder.build()?;
        let account = Account::new(ACCOUNT_BYTES, BUFFER_BYTES);
        let jobs = Arc::<Jobs>::default();
        let context = Context {
            handle: inner.handle().clone(),
            slots: Arc::new(Semaphore::new(WORKERS)),
            #[cfg(target_os = "linux")]
            exits: Arc::default(),
            compute: Arc::new(Semaphore::new(COMPUTE_WORKERS)),
            evictor: Arc::new(Semaphore::new(1)),
            buffers: Budget::class(&account, BUFFER_BYTES, "file", false),
            state: Budget::class(&account, BUFFER_BYTES, "state", true),
            graph: Budget::class(&account, GRAPH_BYTES, "graph", false),
            capture: Budget::class(&account, CAPTURE_BYTES, "capture", false),
            spool: Budget::class(&Account::new(SPOOL_BYTES, 0), SPOOL_BYTES, "spool", false),
            tokens: Tokens::new(
                std::thread::available_parallelism().map_or(1, std::num::NonZero::get),
                Arc::clone(&jobs),
                inner.handle().clone(),
            ),
            jobs,
            tracing: Budget::class(&account, trace::BUFFER, "trace", true),
            trace: Arc::new(OnceLock::new()),
            notices: Notices::default(),
            inline,
            digests: files::Digests::default(),
        };
        Ok(Self { inner, context })
    }

    /// Runs a root future. Do not call from another runtime.
    ///
    /// The bootstrap is `Send`, so an adapter can start the root on another thread. It can borrow `Sync` data,
    /// because `run` returns only after the root completes. The root future and its engine stay on one thread. Then
    /// `run` waits for every job. Includes dropped waiters, jobs releasing slots while waiting for answers, and
    /// token-helper jobs. Drop also waits.
    ///
    /// The root runs on a thread of its own with `ROOT_STACK`, so its stack is the same on each host. A root thread
    /// that cannot start is a host failure, as a worker is.
    pub fn run<T: Send>(&self, bootstrap: impl AsyncFnOnce(&Context) -> T + Send) -> T {
        let root = || {
            self.inner.block_on(async {
                let value = bootstrap(&self.context).await;
                self.context.wait_for_jobs().await;
                value
            })
        };
        std::thread::scope(|scope| {
            let thread = std::thread::Builder::new()
                .name(crate::PROGRAM.to_owned())
                .stack_size(ROOT_STACK);
            let thread = thread
                .spawn_scoped(scope, root)
                .expect("the root thread of subrosa starts");
            thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }
}

impl Drop for Runtime {
    /// Ends the token helpers: each one waits for a run with no end.
    fn drop(&mut self) {
        self.context.tokens.stop();
    }
}

/// The sending side of a channel to a future of the root. It sends from any thread with no wait.
#[derive(Debug)]
pub struct Sender<T>(mpsc::UnboundedSender<T>);

/// The receiving side of a channel, which a future of the root polls.
#[derive(Debug)]
pub struct Receiver<T>(mpsc::UnboundedReceiver<T>);

/// A channel to a future of the root. It has no bound of its own: each sender bounds what it sends, as an ask bounds
/// its questions.
#[must_use]
pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (Sender(sender), Receiver(receiver))
}

impl<T> Sender<T> {
    /// Sends `value`, and does not wait. False once the receiver dropped.
    pub fn send(&self, value: T) -> bool {
        self.0.send(value).is_ok()
    }
}

impl<T> Receiver<T> {
    /// The next value. `None` once each sender dropped.
    pub async fn next(&mut self) -> Option<T> {
        self.0.recv().await
    }

    /// A value that came already, with no wait.
    pub fn ready(&mut self) -> Option<T> {
        self.0.try_recv().ok()
    }

    /// Polls for the next value. `None` once each sender dropped.
    pub fn poll_next(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<T>> {
        self.0.poll_recv(cx)
    }
}

/// The worker side of [`Context::ask`]: it sends questions to the root without waiting, and waits only for an answer.
#[derive(Debug)]
pub struct Asker<Q, A> {
    questions: Sender<Q>,
    answers: mpsc::UnboundedReceiver<A>,
    permit: Option<OwnedSemaphorePermit>,
    compute: Arc<Semaphore>,
    handle: runtime::Handle,
}

impl<Q, A> Asker<Q, A> {
    /// Sends `question` to the root, and does not wait. False when the root no longer answers.
    pub fn ask(&self, question: Q) -> bool {
        self.questions.send(question)
    }

    /// The next answer of the root, in the order that they arrive. While it waits, it gives the compute slot back and
    /// blocks off the executor, so the root can use the slot. Then it takes the slot again. `None` when the root no
    /// longer answers: the caller dropped the future of [`Context::ask`], as an interrupt does.
    pub fn answer(&mut self) -> Option<A> {
        if let Ok(answer) = self.answers.try_recv() {
            return Some(answer);
        }
        drop(self.permit.take());
        let answer = self.answers.blocking_recv();
        self.permit = Some(self.handle.block_on(Arc::clone(&self.compute).acquire_owned()).ok()?);
        answer
    }
}

/// The root's offload capacity. Query futures remain on their calling thread.
///
/// Overload is a FIFO wait for a worker slot, never a rejection. Only root futures wait for slots.
/// A job never waits for capacity, so each slot holder finishes. Byte admission never waits.
/// A dropped waiter removes interest only: the root retains its job and slot until the job returns.
/// A worker panic resumes on the root thread, so inline and offloaded work fail the same way.
#[derive(Clone, Debug)]
pub struct Context {
    handle: runtime::Handle,
    slots: Arc<Semaphore>,
    #[cfg(target_os = "linux")]
    pub(super) exits: Arc<Mutex<super::process::Exits>>,
    compute: Arc<Semaphore>,
    /// The one pass of the evictor. It can take seconds, and a batch waits for each file worker.
    evictor: Arc<Semaphore>,
    buffers: Budget,
    state: Budget,
    graph: Budget,
    capture: Budget,
    spool: Budget,
    tokens: Tokens,
    tracing: Budget,
    trace: Arc<OnceLock<Arc<Trace>>>,
    notices: Notices,
    /// Nanoseconds that the root has spent on inline file effects in its turn.
    inline: Arc<AtomicU64>,
    jobs: Arc<Jobs>,
    digests: files::Digests,
}

/// The writer of the notices of a root: each diagnostic of a wait that the command line renders at once, while the wait
/// runs (SR5048). With no writer, a notice goes nowhere.
#[derive(Clone, Default)]
pub(crate) struct Notices(Arc<OnceLock<Box<WriteNotice>>>);

type WriteNotice = dyn Fn(&crate::diagnostic::Diagnostic) + Send + Sync;

impl std::fmt::Debug for Notices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Notices")
    }
}

impl Notices {
    /// Writes `notice` at once.
    pub(crate) fn write(&self, notice: &crate::diagnostic::Diagnostic) {
        if let Some(write) = self.0.get() {
            write(notice);
        }
    }
}

impl Context {
    /// Sets the writer of each notice of the root ([`Notices`]). The first writer stays.
    pub(crate) fn notify(&self, write: impl Fn(&crate::diagnostic::Diagnostic) + Send + Sync + 'static) {
        drop(self.notices.0.set(Box::new(write)));
    }

    /// The writer of the notices of the root, for a wait off the root.
    pub(crate) fn notices(&self) -> Notices {
        self.notices.clone()
    }

    /// The native cleanup helper polls the token's existing completion future off the root.
    pub(crate) fn finish_process_blocking(&self, token: &Token) -> io::Result<()> {
        self.handle.block_on(token.finish_process())
    }

    /// The benchmark's machine reservation. Local embedded runtimes retain their local token contract.
    pub(crate) async fn exclusive(&self) -> io::Result<Option<machine::Exclusive>> {
        if let Some(parent) = self.tokens.inherited() {
            return if parent.exclusive {
                Ok(None)
            } else {
                Err(io::Error::other(
                    "a nested benchmark needs an inherited exclusive reservation",
                ))
            };
        }
        match self.tokens.machine() {
            Some(client) => client.exclusive(self).await.map(Some),
            None => Ok(None),
        }
    }

    /// Registers the root before queries allocate retained data or start CPU work. `command`, such as `sr build`, names
    /// the root to a command that waits for the machine (SR5029).
    pub(crate) async fn admit(&self, interactive: bool, command: &str) -> io::Result<()> {
        machine::name(command);
        if !self.tokens.machine_enabled() || self.tokens.machine().is_some() {
            return Ok(());
        }
        let trace = self.trace().cloned();
        let client = self
            .blocking(usize::MAX, move || machine::Client::connect(interactive, trace))
            .await?;
        self.tokens.inherit(machine::Inherited::enter(self, &client).await?)?;
        self.buffers.machine(client.credits())?;
        self.tokens.set_machine(client)
    }
    /// The root's file buffer admission. Clone it into each worker that reads files.
    pub(crate) const fn buffers(&self) -> &Budget {
        &self.buffers
    }

    /// Optional state bytes cannot consume required input capacity.
    pub(crate) const fn state_buffers(&self) -> &Budget {
        &self.state
    }

    /// Required graph data has capacity separate from optional state.
    pub const fn graph(&self) -> &Budget {
        &self.graph
    }

    pub(crate) const fn capture_buffers(&self) -> &Budget {
        &self.capture
    }

    pub(crate) const fn spool(&self) -> &Budget {
        &self.spool
    }

    /// The CPU tokens of the root.
    pub const fn tokens(&self) -> &Tokens {
        &self.tokens
    }

    /// Runs owned file work that moves about `bytes` bytes, after admission. Work of at most [`INLINE_BYTES`] can run
    /// inline (see [`INLINE`]).
    ///
    /// Drop does not stop a running job or release its capacity. The root owns it until completion.
    pub(crate) async fn blocking<T: Send + 'static>(
        &self,
        bytes: usize,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        self.submit(&self.slots, "state", bytes <= INLINE_BYTES, work).await
    }

    /// A Linux test start waits for exec. Share the file workers so the root can keep draining other children.
    #[cfg(target_os = "linux")]
    pub(crate) async fn launch<T: Send + 'static>(&self, start: impl FnOnce() -> T + Send + 'static) -> T {
        self.submit(&self.slots, "launch", false, start).await
    }

    /// Runs a pass of the evictor on its own thread, so no other job waits for it.
    pub(crate) async fn evict<T: Send + 'static>(&self, pass: impl FnOnce() -> T + Send + 'static) -> T {
        self.submit(&self.evictor, "evict", false, pass).await
    }

    /// Runs `work` on a worker without waiting for it. The root waits for it before it exits.
    pub(crate) fn detach(&self, work: impl FnOnce() + Send + 'static) {
        drop(self.spawn(work));
    }

    /// Schedules `value` for disposal on a file worker without waiting. Avoids freeing a large value's
    /// blocks individually on the root. The root waits for the job before it exits.
    pub(crate) async fn release<T: Send + 'static>(&self, value: T) {
        let permit = Arc::clone(&self.slots)
            .acquire_owned()
            .await
            .expect("admission stays open");
        drop(self.spawn(move || drop((value, permit))));
    }

    /// Runs owned compute work with separate admission from blocking I/O. It never runs inline: callers keep small
    /// computations on the root themselves.
    ///
    /// At most one compute job runs. Drop retains its capacity until completion.
    pub async fn compute<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> T {
        self.submit(&self.compute, "compute", false, work).await
    }

    /// Runs `work` on a compute worker. Its [`Asker`] sends metadata questions to `serve` on the root.
    /// `serve` takes each question and sends each answer, in any order. When `work` returns, `serve` stops, and the
    /// result is the result of `work`. `serve` runs first, until it waits, so the reads that it starts with no question
    /// start before `work` can end.
    pub async fn ask<Q, A, T>(
        &self,
        work: impl FnOnce(&mut Asker<Q, A>) -> T + Send + 'static,
        serve: impl AsyncFnOnce(Receiver<Q>, Sender<A>),
    ) -> T
    where
        Q: Send + 'static,
        A: Send + 'static,
        T: Send + 'static,
    {
        use std::{future::Future, pin::pin, task::Poll};
        if interrupt::arrived() {
            yield_now().await;
        }
        let (questions, asked) = channel();
        let (answers, answered) = mpsc::unbounded_channel();
        let mut serve = pin!(serve(asked, Sender(answers)));
        let mut serving = std::future::poll_fn(|context| Poll::Ready(serve.as_mut().poll(context).is_pending())).await;
        let (compute, trace) = (Arc::clone(&self.compute), self.trace().cloned());
        let permit = Arc::clone(&compute)
            .acquire_owned()
            .await
            .expect("admission stays open");
        let mut asker = Asker {
            questions,
            answers: answered,
            permit: Some(permit),
            compute,
            handle: self.handle.clone(),
        };
        let work: Job = Box::new(move || Box::new(work(&mut asker)));
        let job = self.spawn(move || trace::job(trace.as_deref(), "ask", work));
        let mut job = pin!(join(job));
        let value = std::future::poll_fn(|context| {
            if let Poll::Ready(value) = job.as_mut().poll(context) {
                return Poll::Ready(value);
            }
            if serving && serve.as_mut().poll(context).is_ready() {
                serving = false;
            }
            Poll::Pending
        })
        .await;
        *value.downcast().expect("a job returns the type of its work")
    }

    /// Runs `work` inline when it is `small` and the root's inline turn lasts. Otherwise it waits for a slot in
    /// `slots` and runs on a worker. After an interrupt, it first yields, so no new work starts in a stopped operation.
    async fn submit<T: Send + 'static>(
        &self,
        slots: &Arc<Semaphore>,
        name: &'static str,
        small: bool,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        if interrupt::arrived() {
            yield_now().await;
        }
        if small && self.inline_lasts() {
            return self.inline(name, work);
        }
        let work: Job = Box::new(move || Box::new(work()));
        let permit = Arc::clone(slots).acquire_owned().await.expect("admission stays open");
        let trace = self.trace().cloned();
        let job = move || {
            let value = trace::job(trace.as_deref(), name, work);
            drop(permit);
            value
        };
        let value = join(self.spawn(job)).await;
        *value.downcast().expect("a job returns the type of its work")
    }

    /// Whether the root has spent less than [`INLINE`] on inline file effects in its turn.
    fn inline_lasts(&self) -> bool {
        Duration::from_nanos(self.inline.load(Ordering::Relaxed)) < INLINE
    }

    /// Runs `work` on the root thread, and counts its time against the inline turn.
    fn inline<T>(&self, name: &'static str, work: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let value = trace::job(self.trace().map(AsRef::as_ref), name, work);
        let spent = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.inline.fetch_add(spent, Ordering::Relaxed);
        value
    }

    /// Admits and starts at most one batch of `per_job` inputs per worker, as [`Context::start_parts`] does. Here,
    /// each input's entire `work` is its inline part.
    pub(crate) async fn start_batch<I: Send + 'static, T: Send + 'static>(
        &self,
        name: &'static str,
        per_job: usize,
        items: &mut impl Iterator<Item = I>,
        work: impl Fn(I) -> T + Clone + Send + 'static,
    ) -> Batch<T> {
        let inline = work.clone();
        let rest = move |Part::Whole(input)| work(input);
        let inline = move |input| Ok::<T, !>(inline(input));
        self.start_parts(name, per_job, items, inline, rest).await
    }

    /// Admits and starts at most one input batch of `per_job` inputs for each worker.
    /// Within batches of at most [`BATCH`] inputs, runs `inline` on the root while the inline turn lasts. Processes
    /// one input at a time. An input whose inline part leaves work, and each input after it, runs `work` on a worker.
    /// Its values arrive in input order through [`Batch::finish`], so the caller can work while the jobs run. The
    /// caller retains the remaining inputs. `name` names its jobs in a trace.
    async fn start_parts<I: Send + 'static, R: Send + 'static, T: Send + 'static>(
        &self,
        name: &'static str,
        per_job: usize,
        items: &mut impl Iterator<Item = I>,
        inline: impl Fn(I) -> Result<T, R>,
        work: impl Fn(Part<I, R>) -> T + Clone + Send + 'static,
    ) -> Batch<T> {
        if interrupt::arrived() {
            yield_now().await;
        }
        let mut done = Vec::new();
        let mut left = None;
        if items.size_hint().1.is_some_and(|most| most <= BATCH) {
            while left.is_none()
                && self.inline_lasts()
                && let Some(item) = items.next()
            {
                match self.inline(name, || inline(item)) {
                    Ok(value) => done.push(value),
                    Err(rest) => left = Some(Part::Rest(rest)),
                }
            }
        }
        let mut items = left.into_iter().chain(items.by_ref().map(Part::Whole));
        let chunked = |inputs: usize| inputs.min(WORKERS * per_job).div_ceil(per_job);
        if items.size_hint().1.is_some_and(|most| chunked(most) == 0) {
            return Batch { done, jobs: Vec::new() };
        }
        // The chunks that the size hint promises take their workers together: partial admission can deadlock two
        // batches. A filter promises none, so its first chunk takes one worker.
        let promised = chunked(items.size_hint().0).max(1);
        let mut permits = Arc::clone(&self.slots)
            .acquire_many_owned(u32::try_from(promised).expect("a batch promises at most `WORKERS` jobs"))
            .await
            .expect("admission stays open");
        // Each job holds the worker of its chunk alone. A chunk past the promise takes a free worker at once, or else
        // joins the last job, so a batch never waits while it holds a worker.
        let mut chunks: Vec<(Vec<Part<I, R>>, OwnedSemaphorePermit)> = Vec::with_capacity(WORKERS);
        for _ in 0..WORKERS {
            let chunk: Vec<Part<I, R>> = items.by_ref().take(per_job).collect();
            if chunk.is_empty() {
                break;
            }
            match permits
                .split(1)
                .or_else(|| Arc::clone(&self.slots).try_acquire_owned().ok())
            {
                Some(worker) => chunks.push((chunk, worker)),
                None => (chunks.last_mut().expect("the first chunk takes a promised worker").0).extend(chunk),
            }
        }
        // Each promised worker that no chunk takes goes back now.
        drop(permits);
        let jobs = (chunks.into_iter())
            .map(|(chunk, worker)| {
                let work = work.clone();
                let trace = self.trace().cloned();
                let work: Job = Box::new(move || Box::new(chunk.into_iter().map(work).collect::<Vec<T>>()));
                self.spawn(move || {
                    let values = trace::job(trace.as_deref(), name, work);
                    drop(worker);
                    values
                })
            })
            .collect();
        Batch { done, jobs }
    }

    /// Starts `job` on a worker. It is a job of the root until it returns.
    fn spawn<T: Send + 'static>(&self, job: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
        let running = self.jobs.start();
        self.handle.spawn_blocking(move || (job(), drop(running)).0)
    }

    /// Waits until each job of the root returns.
    async fn wait_for_jobs(&self) {
        loop {
            let mut ended = pin!(self.jobs.ended.notified());
            ended.as_mut().enable();
            if self.jobs.running.load(Ordering::Acquire) == 0 {
                return;
            }
            ended.await;
        }
    }
}

/// Check the process key before a command or a private helper can use a table.
/// Return the exit status for a startup error or a completed admission helper.
pub fn admission_role(args: &[std::ffi::OsString]) -> Option<std::process::ExitCode> {
    if let Err(error) = crate::model::hash::FastState::try_new() {
        let diagnostic = crate::diagnostic::Diagnostic::error("SR0021", error.to_string());
        return Some(crate::cli::error(args, &diagnostic));
    }
    machine::enter(args)
}

/// The jobs of a root that run off it. Jobs count from start to return, including waits that release
/// their slots. Token-helper jobs also count despite holding no slots. `run` waits until none runs.
#[derive(Debug, Default)]
struct Jobs {
    running: AtomicUsize,
    ended: Notify,
}

/// One job that runs. Dropping it ends the job.
#[derive(Debug)]
struct Running(Arc<Jobs>);

impl Jobs {
    fn start(self: &Arc<Self>) -> Running {
        self.running.fetch_add(1, Ordering::Relaxed);
        Running(Arc::clone(self))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // AcqRel: each effect of the job comes before the root sees that no job runs.
        if self.0.running.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.ended.notify_waiters();
        }
    }
}

/// The work of one input of a batch on a worker: the whole of it, or the rest of an inline part.
pub(crate) enum Part<I, R> {
    Whole(I),
    Rest(R),
}

/// The jobs of one input batch. Dropping it removes interest only: the jobs finish and release their slots.
pub(crate) struct Batch<T> {
    /// Values of a batch that ran inline.
    done: Vec<T>,
    jobs: Vec<JoinHandle<Box<dyn Any + Send>>>,
}

impl<T> Default for Batch<T> {
    fn default() -> Self {
        Self {
            done: Vec::new(),
            jobs: Vec::new(),
        }
    }
}

impl<T> fmt::Debug for Batch<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Batch")
            .field("jobs", &self.jobs.len())
            .finish_non_exhaustive()
    }
}

impl<T: 'static> Batch<T> {
    /// The values of the batch, in input order.
    pub(crate) async fn finish(self) -> Vec<T> {
        let mut values = self.done;
        for job in self.jobs {
            let completed = *join(job)
                .await
                .downcast::<Vec<T>>()
                .expect("a job returns the type of its work");
            if values.is_empty() {
                values = completed;
            } else {
                values.extend(completed);
            }
        }
        values
    }
}

/// A job erased to one type, so every job shares one Tokio harness. It returns its value boxed.
type Job = Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>;

/// No caller can abort this handle. A join failure propagates the worker's panic.
async fn join<T>(job: JoinHandle<T>) -> T {
    job.await
        .unwrap_or_else(|failure| std::panic::resume_unwind(failure.into_panic()))
}

/// Lets another ready future progress on this thread.
pub async fn yield_now() {
    tokio::task::yield_now().await;
}

/// Waits for `duration`, and lets the futures of the root progress meanwhile.
pub async fn sleep(duration: Duration) {
    tokio::time::sleep(duration).await;
}

/// The descriptors that [`reserve_descriptors`] makes room for, where the limit of the process allows them: more than
/// a build of 256 jobs holds.
#[cfg(target_os = "linux")]
const DESCRIPTORS: u64 = 4096;

/// Makes room in the descriptor table of the process for [`DESCRIPTORS`] descriptors, or for its limit. Linux starts
/// the table with 64 slots, and in a process with more than one thread each growth waits for an RCU grace period. So a
/// runtime calls this before its first thread starts. A host that refuses the call keeps its table, which then grows
/// later.
#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "a foreign call")]
fn reserve_descriptors() {
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    let Ok(limit) = crate::sys::fs::descriptor_limit() else {
        return;
    };
    let Ok(last) = libc::c_int::try_from(DESCRIPTORS.min(limit).saturating_sub(1)) else {
        return;
    };
    let Ok(null) = std::fs::File::open("/dev/null") else {
        return;
    };
    // SAFETY: the call gives a new descriptor of an open file, at `last` or above, or -1.
    let high = unsafe { libc::fcntl(null.as_raw_fd(), libc::F_DUPFD_CLOEXEC, last) };
    if high >= 0 {
        // SAFETY: the descriptor is new, open, and owned here, which closes it.
        drop(unsafe { OwnedFd::from_raw_fd(high) });
    }
}

/// The output of `operation`, or the output of `stop` when it is ready first. `stop` is polled before `operation`, so the
/// operation takes no step once its stop is ready. Then the operation drops, which is its cancellation.
pub async fn until<T, S>(stop: impl Future<Output = S>, operation: impl Future<Output = T>) -> Result<T, S> {
    let (mut stop, mut operation) = (pin!(stop), pin!(operation));
    std::future::poll_fn(|context| {
        if let Poll::Ready(stopped) = stop.as_mut().poll(context) {
            return Poll::Ready(Err(stopped));
        }
        operation.as_mut().poll(context).map(Ok)
    })
    .await
}

/// The outputs of `first` and `second`, which progress at once on this thread.
pub async fn both<A: Future, B: Future>(first: A, second: B) -> (A::Output, B::Output) {
    let (mut first, mut second) = (pin!(first), pin!(second));
    let (mut a, mut b) = (None, None);
    std::future::poll_fn(|context| {
        if a.is_none()
            && let Poll::Ready(output) = first.as_mut().poll(context)
        {
            a = Some(output);
        }
        if b.is_none()
            && let Poll::Ready(output) = second.as_mut().poll(context)
        {
            b = Some(output);
        }
        match (a.take(), b.take()) {
            (Some(a), Some(b)) => Poll::Ready((a, b)),
            (held, other) => {
                (a, b) = (held, other);
                Poll::Pending
            }
        }
    })
    .await
}

/// The future of `make` in a box of its own. An unoptimized build gives each awaited future of a function a place in its
/// frame, also a future of an arm that does not run. Those places overflowed the root stack on Windows. Here the place
/// goes before the first poll, so the caller holds one pointer. Use it where a function awaits one of several commands.
pub fn boxed<F: Future>(make: impl FnOnce() -> F) -> Pin<Box<F>> {
    Box::pin(make())
}

/// The output of each of `futures`, in their order, which progress at once on this thread.
pub async fn all<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut futures: Vec<_> = futures.into_iter().map(Box::pin).collect();
    let mut outputs: Vec<Option<F::Output>> = futures.iter().map(|_| None).collect();
    std::future::poll_fn(|context| {
        for (future, output) in futures.iter_mut().zip(&mut outputs) {
            if output.is_none()
                && let Poll::Ready(ready) = future.as_mut().poll(context)
            {
                *output = Some(ready);
            }
        }
        match outputs.iter().all(Option::is_some) {
            true => Poll::Ready(outputs.iter_mut().filter_map(Option::take).collect()),
            false => Poll::Pending,
        }
    })
    .await
}

#[cfg(test)]
pub(crate) mod tests;
