//! One runtime's control connection. Fixed native helpers wait independently of file workers and CPU work.

use std::{
    future::Future,
    io::{self, Write},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
};

use tokio::sync::{Notify, mpsc as replies};

use crate::{
    format::admission::{CHOICES, Choice, Class, Decision, Demand, Ledger, Message, Sample, Unit, Wait},
    model::hash::FastMap,
    sys::{fs, rt::Mutex},
};

use super::{
    CLIENTS,
    bank::{Bank, Credits},
    connect, custody, host, reached, receive, send,
};

#[derive(Debug)]
enum Command {
    Send(Message),
    /// The control connection of the service that took over, for the writer.
    Resume(host::Stream),
    Quiesce(tokio::sync::oneshot::Sender<io::Result<()>>),
    Stop,
}

#[derive(Debug)]
enum Reply {
    Unavailable,
    Granted(Lease, Option<Choice>),
    MoreChoices,
    Waiting(Decision),
    Failed(io::Error),
}

#[derive(Debug)]
struct Pending {
    reply: replies::UnboundedSender<Reply>,
    demand: Demand,
    /// The decreasing estimates retained by the service and the one frame it is examining.
    alternatives: Vec<Choice>,
    offering: Vec<Choice>,
    /// An optional request (`Try`), which never waits in the machine queue.
    optional: bool,
    /// The writer sent the request. A service that takes over gets it again.
    sent: bool,
}

#[derive(Debug)]
struct Core {
    namespace: host::Namespace,
    custody: Mutex<Option<Arc<custody::Client>>>,
    credits: Arc<Credits>,
    commands: mpsc::Sender<Command>,
    pending: Mutex<FastMap<u64, Pending>>,
    stopped: AtomicBool,
    lost: Notify,
    next: AtomicU64,
    ledger: Ledger,
    row: u32,
    interactive: bool,
    trace: Option<Arc<crate::sys::rt::Trace>>,
    listeners: Mutex<Vec<Weak<Spares>>>,
    /// The control connection. A stop closes it, so the reader ends.
    control: Mutex<Option<host::Stream>>,
}

/// Events for one child jobserver. A recall lasts until the service has spare slots again.
#[derive(Debug, Default)]
pub(in crate::sys::rt) struct Spares {
    pub(in crate::sys::rt) available: AtomicBool,
    pub(in crate::sys::rt) recall: AtomicBool,
    pub(in crate::sys::rt) wake: Notify,
}

/// One configured runtime. Drop joins both helpers. Retained values keep only the memory lifetime connection.
#[derive(Debug)]
pub(in crate::sys::rt) struct Client {
    core: Arc<Core>,
    helpers: Mutex<Helpers>,
}

/// The first control request starts the helpers. A memory-only root keeps its queue unopened.
#[derive(Debug)]
enum Helpers {
    Idle(mpsc::Receiver<Command>),
    Running(JoinHandle<()>),
    Stopped,
}

/// An admitted action. Custody returns its native locks before the service hears its return.
#[derive(Debug)]
pub(in crate::sys::rt) struct Lease {
    core: Arc<Core>,
    request: u64,
    cores: usize,
    /// The slot whose row of the ledger holds the memory of the grant: its first one.
    slot: usize,
    pub(in crate::sys::rt) memory: u64,
    pub(in crate::sys::rt) unit: Option<Unit>,
}

impl Lease {
    pub(in crate::sys::rt) fn cores(&self) -> usize {
        self.cores
    }

    /// The tree of the grant holds `bytes` now. The ledger counts the grant by them once they pass its estimate.
    pub(in crate::sys::rt) fn grow(&self, bytes: u64) {
        self.core.credits.observe(self.slot, bytes);
    }

    pub(in crate::sys::rt) fn observe(&self, memory: crate::sys::process::Memory) {
        if let Some(unit) = self.unit {
            self.core.send(Message::Observed(Sample {
                unit,
                peak: memory.peak,
                measure: memory.measure,
            }));
        }
    }

    pub(in crate::sys::rt) fn lost(&self) -> impl Future<Output = ()> + '_ {
        self.core.lost()
    }

    pub(in crate::sys::rt) fn alive(&self) -> bool {
        self.core.alive()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.core.send(Message::Returned(self.request));
    }
}

impl Core {
    /// Connects on first use. Starting the custody service can copy its executable. Use a full stack for that work.
    fn custody(&self) -> io::Result<Arc<custody::Client>> {
        let mut custody = self.custody.lock();
        if custody.is_none() {
            let namespace = &self.namespace;
            let connected = std::thread::scope(|scope| {
                let started = std::thread::Builder::new()
                    .name("sr-admission-custody".to_owned())
                    .spawn_scoped(scope, || custody::Client::connect(namespace))?;
                started.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })?;
            *custody = Some(connected);
        }
        Ok(Arc::clone(custody.as_ref().expect("native custody is initialized")))
    }

    fn alive(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
    }

    fn send(&self, message: Message) {
        if self.commands.send(Command::Send(message)).is_err() {
            self.fail();
        }
    }

    fn fail(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = std::mem::take(&mut *self.pending.lock());
        for (_, pending) in pending {
            // The caller can drop its request before the connection fails. It then has no receiver.
            drop(pending.reply.send(Reply::Failed(lost())));
        }
        self.lost.notify_waiters();
    }

    async fn lost(&self) {
        let mut notified = std::pin::pin!(self.lost.notified());
        notified.as_mut().enable();
        if self.stopped.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }

    /// Marks the request of `message` as sent, before the writer sends it.
    fn sending(&self, message: &Message) {
        if let Message::Ask(request, _) | Message::Try(request, _) = message
            && let Some(pending) = (self.pending.lock()).get_mut(request)
        {
            pending.sent = true;
        }
    }

    /// Each sent request that has no answer, in the order of the requests, and a subscription when a listener lives:
    /// what the service that takes over must get again.
    fn unanswered(&self) -> Vec<Message> {
        let pending = self.pending.lock();
        let mut sent: Vec<(&u64, &Pending)> = pending.iter().filter(|(_, pending)| pending.sent).collect();
        sent.sort_unstable_by_key(|(request, _)| **request);
        let mut asked = Vec::new();
        for (&request, pending) in sent {
            asked.push(match pending.optional {
                true => Message::Try(request, pending.demand.clone()),
                false => Message::Ask(request, pending.demand.clone()),
            });
            asked.extend(
                pending
                    .alternatives
                    .chunks(CHOICES)
                    .map(|part| Message::Offer(request, part.to_vec())),
            );
            if !pending.offering.is_empty() {
                asked.push(Message::Offer(request, pending.offering.clone()));
            }
        }
        drop(pending);
        let listeners = self.listeners.lock();
        if listeners.iter().any(|listener| listener.strong_count() > 0) {
            asked.push(Message::Listen);
        }
        asked
    }
}

/// Cancels only an unfinished request. A reply racing cancellation drops its native grant.
struct Waiting {
    core: Arc<Core>,
    request: u64,
    done: bool,
    reason: Option<Wait>,
    at: u64,
}

impl Waiting {
    fn reason(&mut self, decision: Option<Decision>) {
        let reason = decision.map(|decision| decision.reason);
        if self.reason == reason {
            return;
        }
        let key = (Arc::as_ptr(&self.core).addr(), self.request);
        super::WAITING
            .lock()
            .change(key, self.reason, decision, std::time::Instant::now());
        if let Some(old) = self.reason
            && let Some(trace) = &self.core.trace
        {
            trace.span_alone("admission", old.name(), self.at, |writer| {
                writer.key("request");
                writer.u64(self.request);
            });
        }
        self.reason = reason;
        if reason.is_some() {
            self.at = self.core.trace.as_ref().map_or(0, |trace| trace.now());
        }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.reason(None);
        if !self.done {
            let pending = self.core.pending.lock().remove(&self.request);
            if pending.is_some() {
                self.core.send(Message::Cancelled(self.request));
            }
        }
    }
}

impl Client {
    pub(in crate::sys::rt) fn alive(&self) -> bool {
        self.core.alive()
    }

    pub(in crate::sys::rt) async fn lost(&self) {
        self.core.lost().await;
    }

    /// Creates private action files below the already checked user namespace.
    pub(in crate::sys::rt) fn scope(&self) -> io::Result<std::path::PathBuf> {
        let dir = self.scope_path();
        std::fs::create_dir(&dir)?;
        Ok(dir)
    }

    pub(in crate::sys::rt) fn scope_path(&self) -> std::path::PathBuf {
        self.directory().join(format!("jobserver-{}", fs::operation_id()))
    }

    pub(in crate::sys::rt) fn directory(&self) -> &std::path::Path {
        &self.core.namespace.dir
    }

    /// Subscribes once for this action. The service reports changes without a polling timer.
    pub(in crate::sys::rt) fn listen(&self) -> io::Result<Arc<Spares>> {
        self.start()?;
        let listener = Arc::new(Spares::default());
        self.core.listeners.lock().push(Arc::downgrade(&listener));
        self.core.send(Message::Listen);
        Ok(listener)
    }

    /// Optional work never waits in the machine queue. A lost connection remains an admission error.
    pub(in crate::sys::rt) async fn optional(&self, demand: Demand) -> io::Result<Option<Lease>> {
        let (mut waiting, mut receive) = self.request(demand.clone(), true)?;
        self.core.send(Message::Try(waiting.request, demand));
        let result = match receive.recv().await {
            Some(Reply::Granted(lease, _)) => Ok(Some(lease)),
            Some(Reply::Unavailable) => Ok(None),
            Some(Reply::Failed(error)) => Err(error),
            Some(Reply::Waiting(_) | Reply::MoreChoices) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "an optional grant waits in the machine queue",
            )),
            None => Err(lost()),
        };
        waiting.done = true;
        result
    }

    /// Stops new flushes, then waits for the active flush. The benchmark holds its CPU slots already. A flush needs no
    /// grant, so this wait ends. A benchmark that still waits for its CPU slots stops no flush.
    pub(in crate::sys::rt) async fn exclusive(
        &self,
        runtime: &crate::sys::rt::Context,
    ) -> io::Result<custody::Exclusive> {
        let claims = crate::sys::rt::Claims::new(1);
        let core = Arc::clone(&self.core);
        let work = claims
            .work(
                runtime,
                move || {
                    Ok(crate::sys::rt::Acquisition::Wait(move |cancel: &AtomicBool| {
                        core.custody()?.exclusive(cancel)
                    }))
                },
                self.core.lost(),
            )
            .expect("the machine reservation has one native wait");
        Ok(work.await?.into_inner())
    }

    pub(in crate::sys::rt) fn custody_endpoint(&self) -> io::Result<String> {
        Ok(self.core.custody()?.endpoint().to_owned())
    }

    pub(in crate::sys::rt) async fn quiesce(&self) -> io::Result<()> {
        self.start()?;
        let (done, result) = tokio::sync::oneshot::channel();
        if self.core.commands.send(Command::Quiesce(done)).is_err() {
            return Err(lost());
        }
        result.await.map_err(|_| lost())?
    }

    /// Registers memory before it starts control helpers. The caller runs this startup on a file worker. The row takes
    /// the holder record of the root ([`super::record`]), so a command that waits names this one (SR5029).
    pub(in crate::sys::rt) fn connect(
        interactive: bool,
        trace: Option<Arc<crate::sys::rt::Trace>>,
    ) -> io::Result<Arc<Self>> {
        let started = trace.as_ref().map(|trace| trace.now());
        let namespace = host::Namespace::open()?;
        // The service makes the ledger, so a reach comes before the ledger opens.
        let first = connect(&namespace)?;
        let bank = Bank::open(namespace.file("ledger")?)?;
        let header = bank.header()?;
        let (row, lease) = root(&namespace, &bank)?;
        // A record that cannot be written names nothing: the old record of the row goes first.
        if let Ok(file) = namespace.file(&format!("root-{row:04}.holder")) {
            drop(file.set_len(0).and_then(|()| (&file).write_all(super::record())));
        }
        let index = u32::try_from(row).map_err(io::Error::other)?;
        // A service that ends before a welcome, as at its idle exit, leaves the row to the next service. A next service
        // watches the lease of each held row from its start, so a lifetime connection to a service that ended is no
        // gap, as after a takeover.
        let (lifetime, process) = registered(&namespace, (index, header), true, Some(first))?;
        let wake = namespace.wake()?;
        #[cfg(target_os = "linux")]
        let limit = crate::sys::process::limits()?.0;
        #[cfg(target_os = "macos")]
        let limit = Vec::new();
        #[cfg(windows)]
        let limit: Vec<_> = host::limit()
            .map(|bytes| crate::format::admission::Limit { id: 0, bytes })
            .into_iter()
            .collect();
        let credits = Arc::new(Credits::new(bank, row, lease, Some(lifetime), wake, &limit)?);
        let (commands, queued) = mpsc::channel();
        let core = Arc::new(Core {
            namespace,
            custody: Mutex::default(),
            credits,
            commands,
            pending: Mutex::default(),
            stopped: AtomicBool::new(false),
            lost: Notify::new(),
            next: AtomicU64::new(1),
            ledger: header,
            row: index,
            interactive,
            trace,
            listeners: Mutex::default(),
            control: Mutex::default(),
        });
        if let (Some(trace), Some(started)) = (&core.trace, started) {
            trace.span_alone("admission", "register", started, |writer| {
                writer.key("service");
                writer.u64(u64::from(process));
                writer.key("cores");
                writer.u64(u64::from(header.cores));
                writer.key("memory_ceiling");
                writer.u64(header.memory);
                if let Some(limit) = limit.iter().map(|scope| scope.bytes).min() {
                    writer.key("enforced_limit");
                    writer.u64(limit);
                }
            });
        }
        Ok(Arc::new(Self {
            core,
            helpers: Mutex::new(Helpers::Idle(queued)),
        }))
    }

    /// Starts the control connection on its writer. Registration can restart the service and needs a full stack.
    fn start(&self) -> io::Result<()> {
        let mut helpers = self.helpers.lock();
        let queued = match std::mem::replace(&mut *helpers, Helpers::Stopped) {
            Helpers::Idle(queued) => queued,
            running @ Helpers::Running(_) => {
                *helpers = running;
                return Ok(());
            }
            Helpers::Stopped => return Err(lost()),
        };
        let core = Arc::clone(&self.core);
        let started = std::thread::Builder::new()
            .name("sr-admission-write".to_owned())
            .spawn(move || {
                // A failed connection ends each pending request and wakes each holder.
                if Self::serve(&core, queued).is_err() {
                    core.fail();
                }
            });
        match started {
            Ok(writer) => {
                *helpers = Helpers::Running(writer);
                Ok(())
            }
            Err(error) => {
                self.core.fail();
                Err(error)
            }
        }
    }

    fn serve(core: &Arc<Core>, queued: mpsc::Receiver<Command>) -> io::Result<()> {
        let (control, process) = registered(&core.namespace, (core.row, core.ledger), false, None)?;
        let mut writer = host::copy(&control)?;
        let mut reader = host::copy(&control)?;
        {
            let mut current = core.control.lock();
            if !core.alive() {
                return Ok(());
            }
            *current = Some(control);
        }
        let reading = Arc::clone(core);
        let reader = crate::sys::rt::io_thread()
            .name("sr-admission-read".to_owned())
            .spawn(move || {
                let mut service = process;
                while !reading.stopped.load(Ordering::Acquire) {
                    match receive(&mut reader).map(|message| answer(&reading, message)) {
                        Ok(true) => continue,
                        Ok(false) => break,
                        Err(_) if reading.stopped.load(Ordering::Acquire) => break,
                        Err(_) => {}
                    }
                    // The service ended. Its slot locks stay with their holders, so the next service counts them.
                    let Some((next, control)) = takeover(&reading, service) else {
                        break;
                    };
                    service = next;
                    reader = control;
                }
                reading.fail();
                host::close(&reader);
            })?;
        // An invalid message fails the client. A lost connection leaves the loss to the reader, which takes
        // over admission.
        let write = |writer: &mut host::Stream, message: &Message| {
            if send(writer, message).is_err_and(|error| error.kind() == io::ErrorKind::InvalidInput) {
                core.fail();
            }
        };
        for command in queued {
            match command {
                Command::Send(Message::Returned(request)) => {
                    if core.custody().and_then(|custody| custody.returned(request)).is_err() {
                        core.fail();
                        break;
                    }
                    write(&mut writer, &Message::Returned(request));
                }
                Command::Send(message) => {
                    core.sending(&message);
                    write(&mut writer, &message);
                }
                Command::Resume(control) => {
                    writer = control;
                    for message in core.unanswered() {
                        write(&mut writer, &message);
                    }
                }
                Command::Quiesce(done) => {
                    // A cancelled caller has no receiver for the quiesce result.
                    drop(done.send(core.custody().and_then(|custody| custody.quiesce())));
                }
                Command::Stop => break,
            }
        }
        core.fail();
        host::close(&writer);
        // Closing the writer stops the reader. A helper panic ends this connection.
        reader.join().map_err(|_| lost())
    }

    pub(in crate::sys::rt) fn credits(&self) -> Arc<Credits> {
        Arc::clone(&self.core.credits)
    }

    pub(in crate::sys::rt) fn class(&self) -> Class {
        if self.core.interactive {
            Class::Interactive
        } else {
            Class::Ordinary
        }
    }

    pub(in crate::sys::rt) async fn acquire(&self, demand: Demand, wait: impl FnMut(Wait)) -> io::Result<Lease> {
        self.choose(demand, |_| Vec::new(), None, wait)
            .await
            .map(|(lease, _)| lease)
    }

    /// Offers alternatives only when the preferred unit waits. The service grants at most one unit.
    pub(in crate::sys::rt) async fn choose(
        &self,
        demand: Demand,
        mut alternatives: impl FnMut(usize) -> Vec<Choice>,
        changed: Option<&tokio::sync::Notify>,
        mut wait: impl FnMut(Wait),
    ) -> io::Result<(Lease, Option<Choice>)> {
        let (mut offset, mut offered, mut ready) = (0, false, false);
        let (mut waiting, mut receive) = self.request(demand.clone(), false)?;
        self.core.send(Message::Ask(waiting.request, demand));
        loop {
            if ready {
                let choices = alternatives(offset);
                if !choices.is_empty() {
                    offset += choices.len();
                    if let Some(pending) = self.core.pending.lock().get_mut(&waiting.request) {
                        pending.offering.clone_from(&choices);
                    }
                    self.core.send(Message::Offer(waiting.request, choices));
                    ready = false;
                }
            }
            let reply = if let Some(changed) = changed.filter(|_| ready) {
                match super::super::until(receive.recv(), changed.notified()).await {
                    Ok(()) => continue,
                    Err(reply) => reply,
                }
            } else {
                receive.recv().await
            };
            match reply.ok_or_else(lost)? {
                Reply::Granted(lease, choice) => {
                    waiting.done = true;
                    return Ok((lease, choice));
                }
                Reply::Waiting(reason) => {
                    waiting.reason(Some(reason));
                    wait(reason.reason);
                    if !offered && matches!(reason.reason, Wait::Memory | Wait::Exclusive) {
                        offered = true;
                        ready = true;
                    }
                }
                Reply::MoreChoices => ready = true,
                Reply::Failed(error) => {
                    waiting.done = true;
                    return Err(error);
                }
                Reply::Unavailable => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "a required machine request becomes optional",
                    ));
                }
            }
        }
    }

    fn request(&self, demand: Demand, optional: bool) -> io::Result<(Waiting, replies::UnboundedReceiver<Reply>)> {
        self.start()?;
        let mut pending = self.core.pending.lock();
        if !self.core.alive() {
            return Err(lost());
        }
        let request = self.core.next.fetch_add(1, Ordering::Relaxed);
        let (reply, receive) = replies::unbounded_channel();
        pending.insert(
            request,
            Pending {
                reply,
                demand,
                alternatives: Vec::new(),
                offering: Vec::new(),
                optional,
                sent: false,
            },
        );
        Ok((
            Waiting {
                reason: None,
                at: 0,
                core: Arc::clone(&self.core),
                request,
                done: false,
            },
            receive,
        ))
    }

    pub(in crate::sys::rt) fn stop(&self) {
        self.core.fail();
        // A closed queue means the writer has already stopped.
        drop(self.core.commands.send(Command::Stop));
        if let Some(control) = self.core.control.lock().as_ref() {
            host::close(control);
        }
        let helpers = std::mem::replace(&mut *self.helpers.lock(), Helpers::Stopped);
        if let Helpers::Running(writer) = helpers {
            // Drop has no caller for a panic from the writer.
            drop(writer.join());
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Takes over admission for `core` after the service with the process ID `ended` ends. Reaches a service that another
/// client started, or starts one, on a helper with a full stack, and registers the row of `core` there ([`registered`]).
/// A welcome from `ended` is no takeover: that service runs and dropped this client. Gives the ID of the new service and
/// the copy of its connection for the reader. The writer gets its copy, and asks again for each request that the old
/// service did not answer.
fn takeover(core: &Arc<Core>, ended: u32) -> Option<(u32, host::Stream)> {
    let reached = || registered(&core.namespace, (core.row, core.ledger), false, None);
    let (control, service) = std::thread::scope(|scope| {
        let started = std::thread::Builder::new()
            .name("sr-admission-takeover".to_owned())
            .spawn_scoped(scope, reached);
        started.ok()?.join().ok()?.ok()
    })
    .filter(|&(_, service)| service != ended)?;
    let copies = (host::copy(&control), host::copy(&control));
    let mut current = core.control.lock();
    let (Ok(reader), Ok(writer), true) = (copies.0, copies.1, core.alive()) else {
        host::close(&control);
        return None;
    };
    *current = Some(control);
    drop(current);
    core.commands.send(Command::Resume(writer)).ok()?;
    Some((service, reader))
}

/// Reaches a service that another client started, or starts one ([`connect`]), and registers the row `row` there, with
/// the ledger `ledger`. The connection is the lifetime connection of the row when `lifetime` holds, else its control
/// connection. The first reach takes the connection `first` when it is given. A live service welcomes each registered
/// row, so a connection that ends before its welcome reaches the next one ([`reached`]). Gives the connection and the
/// process ID of its service.
fn registered(
    namespace: &host::Namespace,
    (row, ledger): (u32, Ledger),
    lifetime: bool,
    mut first: Option<host::Stream>,
) -> io::Result<(host::Stream, u32)> {
    reached(|| {
        let mut stream = match first.take() {
            Some(stream) => stream,
            None => connect(namespace)?,
        };
        send(&mut stream, &Message::Hello(std::process::id(), row, lifetime))?;
        let service = welcome(&mut stream, ledger)?;
        Ok((stream, service))
    })
}

fn root(namespace: &host::Namespace, bank: &Bank) -> io::Result<(usize, fs::Lock)> {
    for row in 0..CLIENTS - 1 {
        let file = namespace.file(&format!("root-{row:04}.lock"))?;
        match fs::try_lock(&file) {
            Ok(()) => {
                bank.reclaim(row);
                return Ok((row, file.into()));
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("the machine has no free request row"))
}

fn welcome(stream: &mut host::Stream, ledger: crate::format::admission::Ledger) -> io::Result<u32> {
    match receive(stream)? {
        Message::Welcome(cores, memory, process) if cores == ledger.cores && memory == ledger.memory => Ok(process),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the service and ledger configurations differ",
        )),
    }
}

fn answer(core: &Arc<Core>, message: Message) -> bool {
    let (message, selected) = match message {
        Message::Selected(id, slot, memory, choice) => (Message::Granted(id, vec![slot], memory), Some(choice)),
        other => (other, None),
    };
    match message {
        Message::Spare | Message::Recall => {
            let recall = matches!(message, Message::Recall);
            core.listeners.lock().retain(|weak| {
                let Some(listener) = weak.upgrade() else { return false };
                listener.recall.store(recall, Ordering::Release);
                if !recall {
                    listener.available.store(true, Ordering::Release);
                }
                // The lender can wait at two places: for an event, and for a token that a child gives back.
                listener.wake.notify_waiters();
                true
            });
        }
        Message::Offered(request, last, keep) => {
            if let Some(pending) = core.pending.lock().get_mut(&request)
                && pending.offering.last() == Some(&last)
            {
                if keep
                    .iter()
                    .any(|key| !pending.alternatives.contains(key) && !pending.offering.contains(key))
                {
                    return false;
                }
                pending.alternatives = keep;
                pending.offering.clear();
                // A cancelled request needs no remaining candidates.
                drop(pending.reply.send(Reply::MoreChoices));
            }
        }
        Message::Waiting(request, wait) => {
            if let Some(pending) = core.pending.lock().get(&request) {
                // A cancelled request needs no waiting notice.
                drop(pending.reply.send(Reply::Waiting(wait)));
            }
        }
        Message::Granted(request, slots, memory) => {
            let pending = core.pending.lock().remove(&request);
            let Some(pending) = pending else {
                core.send(Message::Returned(request));
                return true;
            };
            let mut demand = pending.demand;
            let expected = if demand.class == Class::Exclusive {
                core.ledger.cores
            } else {
                demand.cores
            };
            let held = (|| {
                if let Some(choice) = selected {
                    if memory < choice.memory
                        || !pending.alternatives.contains(&choice) && !pending.offering.contains(&choice)
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "the service selected an unoffered or underfunded unit",
                        ));
                    }
                    demand.unit = Some(choice.unit);
                }
                if slots.len() != usize::from(expected.max(1)) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the service gives an invalid native lease count",
                    ));
                }
                let slot = usize::from(slots[0]);
                core.custody()?.grant(request, slots)?;
                Ok((usize::from(expected), slot))
            })();
            match held {
                Ok((cores, slot)) => {
                    let lease = Lease {
                        unit: demand.unit,
                        core: Arc::clone(core),
                        request,
                        cores,
                        slot,
                        memory,
                    };
                    // A cancelled request drops the grant, which returns the lease.
                    drop(pending.reply.send(Reply::Granted(lease, selected)));
                }
                Err(error) => {
                    core.send(Message::Returned(request));
                    // A cancelled request needs no error after the lease returns.
                    drop(pending.reply.send(Reply::Failed(error)));
                }
            }
        }
        Message::Failed(request, error) => {
            let pending = core.pending.lock().remove(&request);
            if let Some(pending) = pending {
                drop(
                    pending
                        .reply
                        .send(Reply::Failed(io::Error::new(io::ErrorKind::OutOfMemory, error))),
                );
            }
        }
        Message::Unavailable(request) => {
            let pending = core.pending.lock().remove(&request);
            if let Some(pending) = pending {
                // A cancelled request needs no unavailable reply.
                drop(pending.reply.send(Reply::Unavailable));
            }
        }
        _ => return false,
    }
    true
}

fn lost() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the machine admission connection closes")
}
