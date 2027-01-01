//! Native reservation custody. Process owners confirm cleanup before custody returns their locks.

use std::{
    ffi::OsStr,
    io,
    sync::{Arc, Condvar, PoisonError, mpsc},
    time::{Duration, Instant},
};

use crate::{
    format::admission::Message,
    model::hash::FastMap,
    sys::{fs, process, rt::Mutex},
};

use super::{connect_endpoint, host, receive, send};

pub(super) const START: &str = "--sr-custody-start";
pub(super) const SERVE: &str = "--sr-custody-serve";

/// The process keeps its registration until exit. Runtime connections share that registration.
#[derive(Debug)]
struct Registration {
    endpoint: String,
    _control: host::Stream,
}

#[derive(Debug)]
pub(super) struct Client {
    namespace: host::Namespace,
    root: Arc<Registration>,
    stream: Mutex<host::Stream>,
}

impl Client {
    pub(super) fn connect(namespace: &host::Namespace) -> io::Result<Arc<Self>> {
        static ROOT: Mutex<Option<Arc<Registration>>> = Mutex::new(None);
        let mut root = ROOT.lock();
        if root.is_none() {
            let (job, completion) = process::completion_info()?;
            let (endpoint, mut control) = match super::delegation::endpoint()? {
                Some(endpoint) => {
                    let control = namespace.connect(&endpoint)?;
                    (endpoint, control)
                }
                None => {
                    let endpoint = format!("jobserver-{}", fs::operation_id());
                    let control = connect_endpoint(namespace, &endpoint, &[OsStr::new(START), OsStr::new(&endpoint)])?;
                    (endpoint, control)
                }
            };
            exchange(&mut control, Message::Custody(std::process::id(), job, completion), 0)?;
            *root = Some(Arc::new(Registration {
                endpoint,
                _control: control,
            }));
        }
        let root = Arc::clone(root.as_ref().expect("the native root is registered"));
        let mut stream = namespace.connect(&root.endpoint)?;
        exchange(&mut stream, Message::Hello(std::process::id(), 0, false), 0)?;
        Ok(Arc::new(Self {
            namespace: namespace.clone(),
            root,
            stream: Mutex::new(stream),
        }))
    }

    pub(super) fn endpoint(&self) -> &str {
        &self.root.endpoint
    }

    pub(super) fn grant(&self, request: u64, slots: Vec<u16>) -> io::Result<()> {
        let mut stream = self.stream.lock();
        exchange(&mut stream, Message::Granted(request, slots, 0), request)
    }

    pub(super) fn returned(&self, request: u64) -> io::Result<()> {
        let mut stream = self.stream.lock();
        exchange(&mut stream, Message::Returned(request), request)
    }

    pub(super) fn quiesce(&self) -> io::Result<()> {
        let mut stream = self.stream.lock();
        exchange(&mut stream, Message::Quiesce(0), 0)
    }

    /// A separate connection lets CPU returns proceed while an exclusive reservation waits.
    pub(super) fn exclusive(&self, cancel: &std::sync::atomic::AtomicBool) -> io::Result<Exclusive> {
        let mut stream = self.namespace.connect(&self.root.endpoint)?;
        exchange(&mut stream, Message::Hello(std::process::id(), 0, false), 0)?;
        loop {
            send(&mut stream, &Message::CustodyExclusive(0))?;
            match receive(&mut stream)? {
                Message::Adopted(0) => return Ok(Exclusive { _stream: stream }),
                Message::Unavailable(0) => {
                    let turn = fs::wait_lock_until(self.namespace.file("turnstile.lock")?.into(), cancel)?;
                    let machine = fs::wait_lock_until(self.namespace.file("machine.lock")?.into(), cancel)?;
                    drop((machine, turn));
                }
                Message::Failed(0, error) => return Err(io::Error::other(error)),
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid native custody acknowledgement",
                    ));
                }
            }
        }
    }
}

/// Closing this connection returns the exclusive reservation after custody checks closing roots.
#[derive(Debug)]
pub(crate) struct Exclusive {
    _stream: host::Stream,
}

fn exchange(stream: &mut host::Stream, message: Message, request: u64) -> io::Result<()> {
    send(stream, &message)?;
    match receive(stream)? {
        Message::Adopted(id) if id == request => Ok(()),
        Message::Failed(id, error) if id == request => Err(io::Error::other(error)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid native custody acknowledgement",
        )),
    }
}

pub(super) fn start(endpoint: &str) -> io::Result<()> {
    #[cfg(unix)]
    return process::bootstrap(&super::helper(&[OsStr::new(SERVE), OsStr::new(endpoint)]));
    #[cfg(windows)]
    serve(endpoint)
}

struct Root {
    control: host::Stream,
    cleanup: Cleanup,
}

enum Cleanup {
    Waiting,
    Failed(process::Completion, String),
    Complete,
}

#[derive(Default)]
struct State {
    roots: FastMap<u32, Root>,
    held: FastMap<(u64, u64), Vec<fs::Lock>>,
    owners: FastMap<u64, u32>,
}

impl State {
    fn owned(&self, connection: u64) -> io::Result<()> {
        match self
            .owners
            .get(&connection)
            .and_then(|pid| self.roots.get(pid))
            .map(|root| &root.cleanup)
        {
            Some(Cleanup::Waiting) => Ok(()),
            Some(Cleanup::Failed(_, error)) => Err(io::Error::other(error.clone())),
            _ => Err(io::Error::other("the native custody root is no longer owned")),
        }
    }

    /// A closing root keeps all delegated capacity until its native tree ends.
    fn ready(&mut self) -> io::Result<bool> {
        let mut ready = true;
        for root in self.roots.values_mut() {
            match &root.cleanup {
                Cleanup::Waiting => ready &= !host::closed(&root.control),
                Cleanup::Failed(native, error) => {
                    if !native.confirmed() {
                        return Err(io::Error::other(error.clone()));
                    }
                    root.cleanup = Cleanup::Complete;
                }
                Cleanup::Complete => {}
            }
        }
        Ok(ready)
    }

    /// Removes completed roots and the reservations of disconnected peers after native confirmation.
    fn collect(&mut self) {
        self.roots.retain(|_, root| !matches!(root.cleanup, Cleanup::Complete));
        self.owners.retain(|_, root| self.roots.contains_key(root));
        self.held.retain(|(peer, _), _| self.owners.contains_key(peer));
    }
}

#[derive(Default)]
struct Keeper {
    state: Mutex<State>,
    changed: Condvar,
}

impl Keeper {
    /// Read native closure before each return. Reader-thread event order cannot release a closing root's capacity.
    fn quiescent(&self) -> io::Result<std::sync::MutexGuard<'_, State>> {
        // After control closes, allow five seconds for the OS to confirm cleanup.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut state = self.state.lock();
        while !state.ready()? {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "native process cleanup timed out",
                ));
            }
            (state, _) = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.collect();
        Ok(state)
    }

    /// Rechecks failed native handles once per service wake. An error leaves the locks with the keeper.
    fn collect(&self) {
        let mut state = self.state.lock();
        if state.ready().unwrap_or(false) {
            state.collect();
        }
        self.changed.notify_all();
    }
}

enum Event {
    Connected(host::Stream, mpsc::SyncSender<Self>),
    Finished(u64),
}

pub(super) fn serve(endpoint: &str) -> io::Result<()> {
    if !crate::format::admission::delegation_name(endpoint) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid native custody endpoint",
        ));
    }
    let namespace = host::Namespace::open()?;
    let leader = namespace.file(&format!("{endpoint}.lock"))?;
    fs::try_lock(&leader)?;
    let leader = fs::Lock::from(leader);
    let (listener, stop) = namespace.listen(endpoint)?;
    let keeper = Arc::new(Keeper::default());
    let (events, incoming) = mpsc::sync_channel(0);
    let accept = crate::sys::rt::io_thread()
        .name("sr-custody-accept".to_owned())
        .spawn(move || {
            while let Ok(stream) = listener.accept(None) {
                if events.send(Event::Connected(stream, events.clone())).is_err() {
                    break;
                }
            }
        })?;
    let mut next = 0u64;
    let mut threads = FastMap::default();
    loop {
        match incoming.recv_timeout(Duration::from_secs(2)) {
            Ok(Event::Connected(stream, events)) => {
                next += 1;
                let keeper = Arc::clone(&keeper);
                let namespace = namespace.clone();
                let connection = next;
                let thread = crate::sys::rt::io_thread()
                    .name("sr-custody-peer".to_owned())
                    .spawn(move || {
                        let _done = std::mem::DropGuard::new(events, |events| {
                            // The listener can close before this peer ends.
                            drop(events.send(Event::Finished(connection)));
                        });
                        // A broken connection ends this peer alone.
                        drop(peer(&keeper, &namespace, connection, stream));
                    })?;
                threads.insert(connection, thread);
                continue;
            }
            Ok(Event::Finished(connection)) => {
                // Each peer sends its last event before exit. Join it before testing for an empty service.
                let thread = threads.remove(&connection).expect("a finished peer has a thread");
                drop(thread.join());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            // A service can start without a client. A failed native cleanup can still need confirmation.
            Err(mpsc::RecvTimeoutError::Timeout) => keeper.collect(),
        }
        if threads.is_empty() {
            let state = keeper.state.lock();
            if state.roots.is_empty() && state.owners.is_empty() {
                break;
            }
        }
    }
    drop(incoming);
    drop(stop);
    drop(accept.join());
    for thread in threads.into_values() {
        drop(thread.join());
    }
    drop(leader);
    namespace.remove_endpoint(endpoint)?;
    for name in [format!("{endpoint}.lock"), format!("{endpoint}-start.lock")] {
        match std::fs::remove_file(namespace.dir.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn peer(keeper: &Keeper, namespace: &host::Namespace, connection: u64, mut stream: host::Stream) -> io::Result<()> {
    let process = match receive(&mut stream)? {
        Message::Custody(process, job, completion) => {
            let mut completion = process::Completion::open(process, job, &completion)?;
            let control = host::copy(&stream)?;
            {
                let mut state = keeper.state.lock();
                if state.roots.contains_key(&process) {
                    return Err(io::Error::other("the native root is already registered"));
                }
                state.roots.insert(
                    process,
                    Root {
                        control,
                        cleanup: Cleanup::Waiting,
                    },
                );
            }
            let acknowledged = send(&mut stream, &Message::Adopted(0));
            // The native owner confirms cleanup even if a control reader has not observed EOF yet.
            let cleanup = match completion.wait() {
                Ok(()) => Cleanup::Complete,
                Err(error) => Cleanup::Failed(
                    completion,
                    format!("native cleanup of process {process} failed: {error}"),
                ),
            };
            if let Some(root) = keeper.state.lock().roots.get_mut(&process) {
                root.cleanup = cleanup;
            }
            keeper.collect();
            return acknowledged;
        }
        Message::Hello(process, 0, false) => process,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native custody needs a registered root",
            ));
        }
    };
    {
        let mut state = keeper.state.lock();
        if !state
            .roots
            .get(&process)
            .is_some_and(|root| matches!(root.cleanup, Cleanup::Waiting) && !host::closed(&root.control))
        {
            return Err(io::Error::other("the native custody root is no longer owned"));
        }
        state.owners.insert(connection, process);
    }
    let result =
        send(&mut stream, &Message::Adopted(0)).and_then(|()| requests(keeper, namespace, connection, &mut stream));
    keeper.state.lock().owners.remove(&connection);
    keeper.collect();
    result
}

fn requests(
    keeper: &Keeper,
    namespace: &host::Namespace,
    connection: u64,
    stream: &mut host::Stream,
) -> io::Result<()> {
    loop {
        let message = receive(stream)?;
        let (request, result) = match message {
            Message::Granted(request, slots, 0) => (
                request,
                (|| {
                    {
                        let state = keeper.state.lock();
                        state.owned(connection)?;
                        if state.held.contains_key(&(connection, request)) {
                            return Err(io::Error::other("the native custody grant already exists"));
                        }
                    }
                    let mut held = Vec::with_capacity(slots.len());
                    for slot in slots {
                        let file = namespace.file(&format!("cpu-{slot:04}.lock"))?;
                        fs::wait_lock(&file)?;
                        held.push(fs::Lock::from(file));
                    }
                    let mut state = keeper.state.lock();
                    state.owned(connection)?;
                    state.held.insert((connection, request), held);
                    Ok(())
                })(),
            ),
            Message::CustodyExclusive(request) => (
                request,
                (|| {
                    let mut state = keeper.state.lock();
                    state.owned(connection)?;
                    let turn = namespace.file("turnstile.lock")?;
                    fs::try_lock(&turn)?;
                    let machine = namespace.file("machine.lock")?;
                    fs::try_lock(&machine)?;
                    state
                        .held
                        .insert((connection, request), vec![turn.into(), machine.into()]);
                    Ok(())
                })(),
            ),
            Message::Returned(request) => (
                request,
                keeper.quiescent().map(|mut state| {
                    state.held.remove(&(connection, request));
                }),
            ),
            Message::Quiesce(request) => (request, keeper.quiescent().map(drop)),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid native custody request",
                ));
            }
        };
        let reply = match result {
            Ok(()) => Message::Adopted(request),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Message::Unavailable(request),
            Err(error) => {
                let mut text = error.to_string();
                text.truncate(text.floor_char_boundary(4096));
                Message::Failed(request, text)
            }
        };
        send(stream, &reply)?;
    }
}
