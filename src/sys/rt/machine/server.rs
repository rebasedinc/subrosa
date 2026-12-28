//! Native drivers around the machine queue. The queue itself has no I/O or clock.

mod flush;

use std::{
    future::{Future, poll_fn},
    io::{self, Read, Write},
    ops::ControlFlow,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    task::Poll,
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::{
    format::admission::{self, Message, Wait},
    model::hash::FastMap,
    sys::{
        fs,
        rt::{self, Acquisition, Claims, Context, Runtime},
    },
};

use super::{
    CLIENTS,
    bank::{Bank, Credits},
    coordinator, host,
    policy::{Key, Policy, Room},
    receive, send,
};

#[derive(Debug)]
enum Event {
    Connected(usize, host::Stream),
    Message(usize, Message),
    Gone(usize),
    Wake,
    Slot(u16),
    Root,
    Tick,
    Flushed(Vec<flush::Journal>, io::Result<()>),
    /// The listener ended: the service stops, its namespace directory went, or an accept failed.
    Closed,
}

/// The period of the memory sample while the service has a peer or a flush.
const TICK: Duration = Duration::from_millis(100);
/// The time that a service with no peer and no flush waits for its next connection before it exits. A command that
/// finds the service live registers in less than a millisecond, and a command that starts it takes 9 to 14 ms. An idle
/// service has no other timer.
const IDLE: Duration = Duration::from_secs(600);
/// The most replies that wait for the writer of one client. A client that asks and cancels many times in a moment, as
/// for its index files, gets its replies later on a busy host. Only a client that reads nothing reaches this bound.
const REPLIES: usize = 1 << 16;

#[derive(Debug)]
struct Peer {
    control: host::Stream,
    replies: Option<mpsc::Sender<Message>>,
    /// The replies that the writer did not take yet.
    queued: Arc<AtomicUsize>,
    threads: Vec<JoinHandle<()>>,
    root: Option<usize>,
    lifetime: bool,
    listening: bool,
    waits: FastMap<u64, Wait>,
}

impl Peer {
    fn new(
        control: host::Stream,
        client: usize,
        events: Arc<rt::Sender<Event>>,
        requests: Arc<rt::Mutex<coordinator::State>>,
    ) -> io::Result<Self> {
        let mut reader = host::copy(&control)?;
        let thread = rt::io_thread().name("sr-admission-peer".to_owned()).spawn(move || {
            let mut first = true;
            while let Ok(message) = receive(&mut reader) {
                if first && matches!(message, Message::Caller(_) | Message::Worker(_)) {
                    // EOF and malformed frames both end only this connection.
                    drop(coordinator::peer(&requests, &mut reader, &message));
                    break;
                }
                first = false;
                if !events.send(Event::Message(client, message)) {
                    break;
                }
            }
            events.send(Event::Gone(client));
        })?;
        Ok(Self {
            control,
            replies: None,
            queued: Arc::default(),
            threads: vec![thread],
            root: None,
            lifetime: false,
            listening: false,
            waits: FastMap::default(),
        })
    }

    /// A fresh connection has room for its small welcome. Later replies wait for a writer, at most [`REPLIES`] of them.
    fn hello(&mut self, welcome: &Message, client: usize, events: Arc<rt::Sender<Event>>) -> io::Result<()> {
        send(&mut self.control, welcome)?;
        if self.lifetime {
            return Ok(());
        }
        let mut writer = host::copy(&self.control)?;
        let (replies, waiting) = mpsc::channel();
        let queued = Arc::clone(&self.queued);
        let thread = rt::io_thread().name("sr-admission-reply".to_owned()).spawn(move || {
            for message in waiting {
                queued.fetch_sub(1, Ordering::Relaxed);
                if send(&mut writer, &message).is_err() {
                    break;
                }
            }
            host::close(&writer);
            events.send(Event::Gone(client));
        })?;
        self.replies = Some(replies);
        self.threads.push(thread);
        Ok(())
    }

    fn send(&self, message: Message) -> bool {
        self.queued.fetch_add(1, Ordering::Relaxed) < REPLIES
            && (self.replies.as_ref()).is_some_and(|replies| replies.send(message).is_ok())
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.replies.take();
        host::close(&self.control);
        for thread in self.threads.drain(..) {
            drop(thread.join());
        }
    }
}

/// Joins the listener and wake driver after it closes their native stop handles.
#[derive(Debug)]
struct Drivers {
    stop: Option<host::Stop>,
    wake: host::Wake,
    ended: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for Drivers {
    fn drop(&mut self) {
        self.stop.take();
        self.ended.store(true, Ordering::Release);
        self.wake.post();
        for thread in self.threads.drain(..) {
            drop(thread.join());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Watched {
    Slot(u16),
    Root(usize),
}

struct Watching<'a> {
    lease: Watched,
    work: Pin<Box<dyn Future<Output = Event> + 'a>>,
}

pub(super) fn serve() -> io::Result<()> {
    let namespace = host::Namespace::open()?;
    let leader = fs::Lock::from(namespace.file("service.lock")?);
    fs::try_lock(&leader)?;
    let memory = host::memory()?;
    let cores = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(rt::MOST_TOKENS);
    let mut idle = true;
    for entry in std::fs::read_dir(&namespace.dir)? {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.ends_with(".lock") && (name.starts_with("root-") || name.starts_with("cpu-")) {
            match fs::try_lock(&fs::Lock::from(namespace.file(name)?)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    idle = false;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
    }
    let bank = Bank::initialize(namespace.file("ledger")?, cores, memory.host(), idle)?;
    let (mut listener, stop) = namespace.listen("control")?;
    listener.watch(&namespace);
    let wake = namespace.wake()?;
    let service_row = CLIENTS - 1;
    let service_lease = fs::Lock::from(namespace.file(&format!("root-{service_row:04}.lock"))?);
    fs::try_lock(&service_lease)?;
    bank.reclaim(service_row);
    let credits = Arc::new(Credits::new(
        Arc::clone(&bank),
        service_row,
        service_lease,
        None,
        wake.clone(),
        &[],
    )?);
    let (events, mut incoming) = rt::channel();
    let events = Arc::new(events);
    let accepted = Arc::clone(&events);
    let accept = rt::io_thread().name("sr-admission-accept".to_owned()).spawn(move || {
        let mut next = 1usize;
        while let Ok(stream) = listener.accept() {
            if !accepted.send(Event::Connected(next, stream)) {
                break;
            }
            next = next.saturating_add(1);
        }
        // A service that takes no connection ends, so each client reaches the next one.
        accepted.send(Event::Closed);
    })?;
    let mut drivers = Drivers {
        stop: Some(stop),
        wake: wake.clone(),
        ended: Arc::new(AtomicBool::new(false)),
        threads: vec![accept],
    };
    let ended = Arc::clone(&drivers.ended);
    let refunded = Arc::clone(&events);
    let notified = wake;
    drivers
        .threads
        .push(rt::io_thread().name("sr-admission-wake".to_owned()).spawn(move || {
            while notified.wait().is_ok() {
                if ended.load(Ordering::Acquire) || !refunded.send(Event::Wake) {
                    break;
                }
            }
        })?);
    let runtime = Runtime::new()?;
    let result = runtime.run(async |context| {
        context.buffers.machine(credits)?;
        run(context, &namespace, bank, events, &mut incoming).await
    });
    drop(drivers);
    drop(leader);
    result
}

async fn run(
    runtime: &Context,
    namespace: &host::Namespace,
    bank: Arc<Bank>,
    events: Arc<rt::Sender<Event>>,
    incoming: &mut rt::Receiver<Event>,
) -> io::Result<()> {
    let mut service = Service::new(runtime, namespace, bank, events)?;
    // The next tick while the service has a peer or a flush, and else the end of its idle period.
    let mut timer = Box::pin(tokio::time::sleep(TICK));
    let mut idle = false;
    loop {
        let watching = &mut service.watching;
        let event = poll_fn(|cx| {
            for index in (0..watching.len()).rev() {
                if let Poll::Ready(event) = watching[index].work.as_mut().poll(cx) {
                    drop(watching.swap_remove(index));
                    return Poll::Ready(Some(event));
                }
            }
            if timer.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Some(Event::Tick));
            }
            incoming.poll_next(cx)
        })
        .await;
        let event = match event {
            None | Some(Event::Closed) => break,
            Some(Event::Tick) if idle => break,
            Some(event) => event,
        };
        let ticked = matches!(event, Event::Tick);
        let ControlFlow::Continue((trial, listener)) = service.take(event).await? else {
            continue;
        };
        let free = service.grant(trial)?;
        service.notify(&free, listener);
        service.flushes.start()?;
        let now = service.peers.is_empty() && service.flushes.idle();
        if ticked || now != idle {
            // A service that leaves its idle period ticks at once, so its first grant reads a new sample of memory.
            let wait = match (idle, now) {
                (_, true) => IDLE,
                (true, false) => Duration::ZERO,
                (false, false) => TICK,
            };
            timer.as_mut().reset(tokio::time::Instant::now() + wait);
        }
        idle = now;
        service.save().await?;
    }
    Ok(())
}

/// The admission service while it runs. Each method takes one class of event. Fields drop in order, so each peer goes
/// before the flushes, and each watch before its claims.
struct Service<'r> {
    peers: FastMap<usize, Peer>,
    requests: Arc<rt::Mutex<coordinator::State>>,
    policy: Policy,
    flushes: flush::Flushes,
    /// The lease of each slot and each root that another process holds, which the service watches.
    watching: Vec<Watching<'r>>,
    claims: Claims,
    runtime: &'r Context,
    namespace: &'r host::Namespace,
    header: admission::Ledger,
    bank: Arc<Bank>,
    events: Arc<rt::Sender<Event>>,
    memory: super::Memory,
    /// When the service last saved the history, and whether the history changed since.
    saved: Instant,
    dirty: bool,
    /// The spare slots of the last notice, and whether the last notice recalled them.
    spare: usize,
    recalling: bool,
}

impl<'r> Service<'r> {
    /// The service of `namespace`: its ledger in `bank`, a watch of each slot and root that another process holds, its
    /// history, and the flushes that a crash left.
    fn new(
        runtime: &'r Context,
        namespace: &'r host::Namespace,
        bank: Arc<Bank>,
        events: Arc<rt::Sender<Event>>,
    ) -> io::Result<Self> {
        let header = bank.header()?;
        let cores = usize::from(header.cores);
        let claims = Claims::new(CLIENTS + rt::MOST_TOKENS);
        let mut watching = Vec::new();
        let reserve = super::reserve(header.memory);
        let mut policy = Policy::new(cores, history(namespace)?, header.memory.saturating_sub(reserve));
        for slot in 0..header.rows {
            let file = fs::Lock::from(namespace.file(&format!("cpu-{slot:04}.lock"))?);
            match fs::try_lock(&file) {
                Ok(()) => bank.release(usize::from(slot)),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    policy.hold(slot, bank.resource(usize::from(slot))?);
                    watch(
                        runtime,
                        &claims,
                        &mut watching,
                        file,
                        Arc::clone(&bank),
                        Watched::Slot(slot),
                    );
                }
                Err(error) => return Err(error),
            }
        }
        for entry in std::fs::read_dir(&namespace.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(row) = name
                .strip_prefix("root-")
                .and_then(|name| name.strip_suffix(".lock"))
                .and_then(|row| row.parse::<usize>().ok())
            else {
                continue;
            };
            if row >= CLIENTS - 1 || name != format!("root-{row:04}.lock") {
                continue;
            }
            let file = fs::Lock::from(namespace.file(name)?);
            match fs::try_lock(&file) {
                Ok(()) => bank.reclaim(row),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => watch(
                    runtime,
                    &claims,
                    &mut watching,
                    file,
                    Arc::clone(&bank),
                    Watched::Root(row),
                ),
                Err(error) => return Err(error),
            }
        }
        let mut flushes = flush::Flushes::new(namespace, Arc::clone(&events))?;
        flushes.recover(namespace, runtime.graph())?;
        Ok(Self {
            peers: FastMap::default(),
            requests: Arc::new(rt::Mutex::new(coordinator::State::default())),
            policy,
            flushes,
            watching,
            claims,
            runtime,
            namespace,
            header,
            bank,
            events,
            memory: host::memory()?,
            saved: Instant::now(),
            dirty: false,
            spare: 0,
            recalling: false,
        })
    }

    /// Releases the grant or the request of `key` ([`release`]).
    fn release(&mut self, key: Key) -> io::Result<()> {
        release(
            self.runtime,
            self.namespace,
            &self.bank,
            &self.claims,
            &mut self.watching,
            &mut self.policy,
            key,
        )
    }

    /// Takes `event`. Breaks when the turn ends at once, and else gives the key of a trial request, and whether a peer
    /// began to listen.
    async fn take(&mut self, event: Event) -> io::Result<ControlFlow<(), (Option<Key>, bool)>> {
        let (mut trial, mut listener) = (None, false);
        match event {
            Event::Connected(client, stream) => {
                if self.peers.len() < CLIENTS * 2 {
                    let peer = Peer::new(stream, client, Arc::clone(&self.events), Arc::clone(&self.requests))?;
                    self.peers.insert(client, peer);
                }
            }
            Event::Message(client, Message::Hello(_, row, lifetime)) => {
                let row = usize::try_from(row).map_err(io::Error::other)?;
                let valid = row < CLIENTS - 1 && self.peers.get(&client).is_some_and(|peer| peer.root.is_none());
                if !valid {
                    self.events.send(Event::Gone(client));
                    return Ok(ControlFlow::Break(()));
                }
                let file = fs::Lock::from(self.namespace.file(&format!("root-{row:04}.lock"))?);
                match fs::try_lock(&file) {
                    Ok(()) => {
                        self.events.send(Event::Gone(client));
                        return Ok(ControlFlow::Break(()));
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error),
                }
                let peer = self.peers.get_mut(&client).expect("a validated hello has its peer");
                peer.root = Some(row);
                peer.lifetime = lifetime;
                let welcome = Message::Welcome(self.header.cores, self.header.memory, std::process::id());
                if peer.hello(&welcome, client, Arc::clone(&self.events)).is_err() {
                    // A client can leave before its welcome. Close its connection and keep serving the other clients.
                    self.events.send(Event::Gone(client));
                }
            }
            Event::Message(client, Message::Offer(request, cases)) => {
                if let Some(keep) = self.policy.offer(Key { client, request }, &cases)
                    && let Some(&last) = cases.last()
                    && !self
                        .peers
                        .get(&client)
                        .is_some_and(|peer| peer.send(Message::Offered(request, last, keep)))
                {
                    self.events.send(Event::Gone(client));
                }
            }
            Event::Message(client, Message::Ask(request, demand)) => {
                let key = Key { client, request };
                let root = self
                    .peers
                    .get(&client)
                    .filter(|peer| !peer.lifetime)
                    .and_then(|peer| peer.root);
                let Some(row) = root else {
                    self.events.send(Event::Gone(client));
                    return Ok(ControlFlow::Break(()));
                };
                let limit = self.bank.limits(row)?.collect();
                if let Err(error) = self.policy.ask(key, demand, limit)
                    && !self
                        .peers
                        .get(&client)
                        .is_some_and(|peer| peer.send(Message::Failed(request, error.to_owned())))
                {
                    self.events.send(Event::Gone(client));
                }
            }
            Event::Message(client, Message::Try(request, mut demand)) => {
                let key = Key { client, request };
                let root = self
                    .peers
                    .get(&client)
                    .filter(|peer| !peer.lifetime)
                    .and_then(|peer| peer.root);
                let Some(row) = root else {
                    self.events.send(Event::Gone(client));
                    return Ok(ControlFlow::Break(()));
                };
                if self.memory.pressure || self.policy.spare(&room(&self.bank, self.memory)?) == 0 {
                    if !self
                        .peers
                        .get(&client)
                        .is_some_and(|peer| peer.send(Message::Unavailable(request)))
                    {
                        self.events.send(Event::Gone(client));
                    }
                    return Ok(ControlFlow::Break(()));
                }
                demand.class = admission::Class::Ordinary;
                demand.priority = 0;
                demand.unit = None;
                demand.memory = 0;
                let limit = self.bank.limits(row)?.collect();
                if self.policy.ask(key, demand, limit).is_err() {
                    self.events.send(Event::Gone(client));
                    return Ok(ControlFlow::Break(()));
                }
                trial = Some(key);
            }
            Event::Message(client, Message::Listen) => match self.peers.get_mut(&client) {
                Some(peer) if peer.root.is_some() && !peer.lifetime => {
                    peer.listening = true;
                    listener = true;
                }
                _ => {
                    self.events.send(Event::Gone(client));
                }
            },
            Event::Message(client, Message::Returned(request) | Message::Cancelled(request)) => {
                self.release(Key { client, request })?;
                if let Some(peer) = self.peers.get_mut(&client) {
                    peer.waits.remove(&request);
                }
            }
            Event::Message(client, Message::Observed(sample)) => {
                if self
                    .peers
                    .get(&client)
                    .is_some_and(|peer| peer.root.is_some() && !peer.lifetime)
                {
                    self.policy.observe(sample);
                    self.dirty = true;
                }
            }
            Event::Message(client, Message::Flush(request, bytes, filesystem)) => {
                // A handoff that this service holds, or whose mark is gone, needs no second journal.
                let result = if self.flushes.holds(self.namespace, &bytes) {
                    Ok(None)
                } else {
                    let owned = self.namespace.clone();
                    let budget = self.runtime.graph().clone();
                    self.runtime
                        .blocking(usize::MAX, move || {
                            flush::Journal::open(&owned, bytes, filesystem, budget)
                        })
                        .await
                };
                let answer = match result {
                    Ok(journal) => {
                        if let Some(journal) = journal {
                            self.flushes.push(journal);
                        }
                        Message::Adopted(request)
                    }
                    Err(error) => {
                        let mut text = error.to_string();
                        text.truncate(text.floor_char_boundary(4096));
                        Message::Failed(request, text)
                    }
                };
                if !self
                    .peers
                    .get_mut(&client)
                    .is_some_and(|peer| send(&mut peer.control, &answer).is_ok())
                {
                    self.events.send(Event::Gone(client));
                }
            }
            Event::Message(client, _) | Event::Gone(client) => {
                for key in self.policy.keys(client) {
                    self.release(key)?;
                }
                if let Some(peer) = self.peers.remove(&client)
                    && peer.lifetime
                    && let Some(row) = peer.root
                {
                    let file = fs::Lock::from(self.namespace.file(&format!("root-{row:04}.lock"))?);
                    match fs::try_lock(&file) {
                        Ok(()) => self.bank.reclaim(row),
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => watch(
                            self.runtime,
                            &self.claims,
                            &mut self.watching,
                            file,
                            Arc::clone(&self.bank),
                            Watched::Root(row),
                        ),
                        Err(error) => return Err(error),
                    }
                }
            }
            Event::Slot(slot) => self.policy.freed(slot),
            // The loop of the service ends at `Closed` before it takes the event.
            Event::Root | Event::Wake | Event::Closed => {}
            Event::Tick => {
                self.requests.lock().expire();
                self.memory = self.runtime.blocking(usize::MAX, host::memory).await?;
            }
            Event::Flushed(batch, result) => self.runtime.release(self.flushes.ended(batch, &result)).await,
        }
        Ok(ControlFlow::Continue((trial, listener)))
    }

    /// Grants each request that the policy admits, in its free room, and refuses the request `trial` when it still
    /// waits. Gives the free room that is left.
    fn grant(&mut self, trial: Option<Key>) -> io::Result<Room> {
        let mut free = room(&self.bank, self.memory)?;
        while let Some(grant) = self.policy.next(&free, self.memory.pressure) {
            let Some(&slot) = grant.slots.first() else { break };
            let peer = self.peers.get(&grant.key.client);
            let holder = peer.and_then(|peer| peer.root);
            for &slot in &grant.slots {
                self.bank.hold(usize::from(slot), holder, grant.resource);
            }
            if !self.bank.take(usize::from(slot), grant.memory) {
                grant
                    .slots
                    .iter()
                    .for_each(|&slot| self.bank.release(usize::from(slot)));
                // Another root charged the ledger after selection. Report the room at the refused grant.
                free = room(&self.bank, self.memory)?;
                break;
            }
            self.policy.start(&grant);
            let sent = peer.is_some_and(|peer| {
                peer.send(match grant.case {
                    Some(case) => Message::CaseGrant(grant.key.request, slot, grant.memory, case),
                    None => Message::Granted(grant.key.request, grant.slots.clone(), grant.memory),
                })
            });
            if !sent {
                self.events.send(Event::Gone(grant.key.client));
                self.release(grant.key)?;
            }
            free.take(&grant.limits, grant.memory);
        }
        if let Some(key) = trial
            && self.policy.waiting(key)
        {
            self.policy.release(key);
            if !self
                .peers
                .get(&key.client)
                .is_some_and(|peer| peer.send(Message::Unavailable(key.request)))
            {
                self.events.send(Event::Gone(key.client));
            }
        }
        Ok(free)
    }

    /// Tells each peer that listens that slots are spare, or that the service recalls them, and each request why it
    /// waits. `listener` holds when a peer began to listen in this turn.
    fn notify(&mut self, free: &Room, listener: bool) {
        // Optional work gives its permits back only while a queued request waits for a CPU slot.
        let available = if self.memory.pressure {
            0
        } else {
            self.policy.spare(free)
        };
        let recall = self.memory.pressure || self.policy.contended(free);
        let notification = if recall && (!self.recalling || listener) {
            Some(Message::Recall)
        } else if available > 0 && (available > self.spare || listener) {
            Some(Message::Spare)
        } else {
            None
        };
        if let Some(notification) = notification {
            for (&client, peer) in &self.peers {
                if peer.listening && !peer.send(notification.clone()) {
                    self.events.send(Event::Gone(client));
                }
            }
        }
        self.spare = available;
        self.recalling = recall;
        let mut gone = Vec::new();
        for (key, decision) in self.policy.waits(free, self.memory.pressure) {
            if let Some(peer) = self.peers.get_mut(&key.client)
                && peer.waits.get(&key.request) != Some(&decision.reason)
            {
                peer.waits.insert(key.request, decision.reason);
                if !peer.send(Message::Waiting(key.request, decision)) {
                    gone.push(key.client);
                }
            }
        }
        for client in gone {
            self.events.send(Event::Gone(client));
        }
    }

    /// Saves the history once it changed, at most once each second while a peer is connected.
    async fn save(&mut self) -> io::Result<()> {
        if self.dirty && (self.saved.elapsed() >= Duration::from_secs(1) || self.peers.is_empty()) {
            let file = self.namespace.file("history")?;
            let bytes = admission::write(&Message::History(self.policy.history().to_vec()))
                .expect("the bounded history has a valid encoding");
            self.runtime
                .blocking(usize::MAX, move || -> io::Result<()> {
                    file.set_len(0)?;
                    (&file).write_all(&bytes)
                })
                .await?;
            self.saved = Instant::now();
            self.dirty = false;
        }
        Ok(())
    }
}

/// The bytes that new action grants can take: the free bytes of the ledger under the host ceiling, also available on
/// the host, and under each live enforced limit of a root, each less its runtime reserve.
fn room(bank: &Bank, memory: super::Memory) -> io::Result<Room> {
    let (free, limits) = bank.free()?;
    let free = memory.available.map_or(free, |available| free.min(available));
    let limits = limits
        .into_iter()
        .map(|(limit, free)| (limit, free.saturating_sub(super::reserve(limit.bytes))));
    Ok(Room {
        host: free.saturating_sub(super::reserve(bank.ceiling())),
        limits: limits.collect(),
    })
}

fn history(namespace: &host::Namespace) -> io::Result<Vec<admission::Sample>> {
    let mut bytes = Vec::new();
    namespace
        .file("history")?
        .take(admission::MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(match admission::read(&bytes) {
        Some(Message::History(samples)) => samples,
        _ => Vec::new(),
    })
}

fn watch<'a>(
    runtime: &'a Context,
    claims: &Claims,
    watching: &mut Vec<Watching<'a>>,
    file: fs::Lock,
    bank: Arc<Bank>,
    lease: Watched,
) {
    if watching.iter().any(|watch| watch.lease == lease) {
        return;
    }
    let wait = claims
        .work(
            runtime,
            move || {
                Ok(Acquisition::Wait(move |cancel: &AtomicBool| {
                    let held = fs::wait_lock_until(file, cancel)?;
                    let event = match lease {
                        Watched::Slot(slot) => {
                            bank.release(usize::from(slot));
                            Event::Slot(slot)
                        }
                        Watched::Root(row) => {
                            bank.reclaim(row);
                            Event::Root
                        }
                    };
                    Ok((held, event))
                }))
            },
            std::future::pending(),
        )
        .expect("foreign waits have one bounded slot per ledger lease");
    watching.push(Watching {
        lease,
        work: Box::pin(async move {
            match wait.await {
                Ok(claim) => {
                    let (held, event) = claim.into_inner();
                    drop(held);
                    event
                }
                Err(_) => Event::Wake,
            }
        }),
    });
}

fn release<'a>(
    runtime: &'a Context,
    namespace: &host::Namespace,
    bank: &Arc<Bank>,
    claims: &Claims,
    watching: &mut Vec<Watching<'a>>,
    policy: &mut Policy,
    key: Key,
) -> io::Result<()> {
    for slot in policy.release(key) {
        let file = fs::Lock::from(namespace.file(&format!("cpu-{slot:04}.lock"))?);
        match fs::try_lock(&file) {
            Ok(()) => bank.release(usize::from(slot)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                policy.hold(slot, bank.resource(usize::from(slot))?);
                watch(runtime, claims, watching, file, Arc::clone(bank), Watched::Slot(slot));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
