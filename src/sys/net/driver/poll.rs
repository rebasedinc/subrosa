//! The readiness backend of the driver: TCP sockets that never block, under kqueue on macOS and epoll on Linux, each
//! registered once and edge-triggered. An operation moves as far as it goes at each edge of its socket.

use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    os::fd::{AsRawFd, OwnedFd, RawFd},
    sync::Arc,
    time::Instant,
};

use super::{Completion, Token, Waker, sys};

/// The token of the waker in the poll set.
const WAKE: usize = usize::MAX;

/// One socket and its operations in flight.
#[derive(Debug)]
struct Slot {
    stream: TcpStream,
    connecting: bool,
    /// A send in flight: its buffer, and the count of bytes written.
    send: Option<(Vec<u8>, usize)>,
    /// A receive in flight, with its buffer, whose capacity it fills at most.
    receive: Option<Vec<u8>>,
}

/// The readiness backend.
#[derive(Debug)]
pub(super) struct Poll {
    poll: Arc<OwnedFd>,
    /// The eventfd of the waker on Linux.
    #[cfg(target_os = "linux")]
    event: Arc<OwnedFd>,
    slots: Vec<Option<Slot>>,
    done: VecDeque<Completion>,
}

impl Poll {
    pub(super) fn new() -> io::Result<Self> {
        let poll = Arc::new(ready::poll()?);
        #[cfg(target_os = "linux")]
        let event = Arc::new(ready::eventfd(&poll)?);
        #[cfg(target_os = "macos")]
        ready::user(&poll)?;
        Ok(Self {
            poll,
            #[cfg(target_os = "linux")]
            event,
            slots: Vec::new(),
            done: VecDeque::new(),
        })
    }

    pub(super) fn waker(&self) -> Waker {
        Waker {
            #[cfg(target_os = "macos")]
            fd: Arc::clone(&self.poll),
            #[cfg(target_os = "linux")]
            fd: Arc::clone(&self.event),
        }
    }

    pub(super) fn connect(&mut self, address: SocketAddr) -> io::Result<Token> {
        let (fd, outcome) = connect(address)?;
        let token = self.slots.iter().position(Option::is_none).unwrap_or(self.slots.len());
        ready::register(&self.poll, fd.as_raw_fd(), token)?;
        let slot = Slot {
            stream: TcpStream::from(fd),
            connecting: matches!(outcome, Ok(false)),
            send: None,
            receive: None,
        };
        match self.slots.get_mut(token) {
            Some(free) => *free = Some(slot),
            None => self.slots.push(Some(slot)),
        }
        if !matches!(outcome, Ok(false)) {
            self.done.push_back(Completion::Connected {
                token,
                result: outcome.map(drop),
            });
        }
        Ok(token)
    }

    pub(super) fn send(&mut self, token: Token, buffer: Vec<u8>) {
        let Some(slot) = self.slot(token) else {
            return;
        };
        if slot.send.is_some() {
            self.done.push_back(Completion::Sent {
                token,
                result: Err(io::ErrorKind::ResourceBusy.into()),
            });
            return;
        }
        slot.send = Some((buffer, 0));
        self.progress(token);
    }

    pub(super) fn receive(&mut self, token: Token, buffer: Vec<u8>) {
        let Some(slot) = self.slot(token) else {
            return;
        };
        if slot.receive.is_some() {
            self.done.push_back(Completion::Received {
                token,
                result: Err(io::ErrorKind::ResourceBusy.into()),
            });
            return;
        }
        slot.receive = Some(buffer);
        self.progress(token);
    }

    pub(super) fn close(&mut self, token: Token) {
        if let Some(slot) = self.slots.get_mut(token) {
            *slot = None;
        }
    }

    pub(super) fn wait(&mut self, until: Option<Instant>, out: &mut Vec<Completion>) -> io::Result<()> {
        if self.done.is_empty() {
            let timeout = until.map(|until| until.saturating_duration_since(Instant::now()));
            let mut ready = Vec::new();
            ready::wait(&self.poll, timeout, &mut ready)?;
            for token in ready {
                if token == WAKE {
                    #[cfg(target_os = "linux")]
                    ready::drain(&self.event);
                    self.done.push_back(Completion::Woken);
                } else {
                    self.progress(token);
                }
            }
        }
        out.extend(self.done.drain(..));
        Ok(())
    }

    fn slot(&mut self, token: Token) -> Option<&mut Slot> {
        self.slots.get_mut(token).and_then(Option::as_mut)
    }

    /// Moves each operation of a socket as far as it goes without a block.
    fn progress(&mut self, token: Token) {
        let Some(slot) = self.slots.get_mut(token).and_then(Option::as_mut) else {
            return;
        };
        if slot.connecting {
            match connected(slot.stream.as_raw_fd()) {
                Ok(false) => return,
                Ok(true) => {
                    slot.connecting = false;
                    self.done.push_back(Completion::Connected { token, result: Ok(()) });
                }
                Err(error) => {
                    slot.connecting = false;
                    self.done.push_back(Completion::Connected {
                        token,
                        result: Err(error),
                    });
                    return;
                }
            }
        }
        while let Some((buffer, written)) = &mut slot.send {
            match slot.stream.write(&buffer[*written..]) {
                Ok(count) => {
                    *written += count;
                    if *written == buffer.len() {
                        let (mut buffer, _) = slot.send.take().unwrap_or_default();
                        buffer.clear();
                        self.done.push_back(Completion::Sent {
                            token,
                            result: Ok(buffer),
                        });
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    slot.send = None;
                    self.done.push_back(Completion::Sent {
                        token,
                        result: Err(error),
                    });
                }
            }
        }
        if let Some(buffer) = &mut slot.receive {
            let start = buffer.len();
            buffer.resize(buffer.capacity(), 0);
            let read = loop {
                match slot.stream.read(&mut buffer[start..]) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    other => break other,
                }
            };
            match read {
                Ok(count) => {
                    buffer.truncate(start + count);
                    let buffer = slot.receive.take().unwrap_or_default();
                    self.done.push_back(Completion::Received {
                        token,
                        result: Ok(buffer),
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => buffer.truncate(start),
                Err(error) => {
                    slot.receive = None;
                    self.done.push_back(Completion::Received {
                        token,
                        result: Err(error),
                    });
                }
            }
        }
    }
}

/// Starts a connect on a socket that never blocks. Also the outcome of the connect call: whether it connected at
/// once, or its error.
fn connect(address: SocketAddr) -> io::Result<(OwnedFd, io::Result<bool>)> {
    let fd = sys::socket(address)?;
    let raw = fd.as_raw_fd();
    // SAFETY: `raw` is open, and the calls read and set its flags.
    #[expect(unsafe_code, reason = "a foreign call")]
    unsafe {
        let flags = sys::checked(libc::fcntl(raw, libc::F_GETFL))?;
        sys::checked(libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK))?;
    }
    let (storage, length) = sys::sockaddr(address);
    // SAFETY: `storage` holds an address of `length` bytes and lives across the call.
    #[expect(unsafe_code, reason = "a foreign call")]
    let result = unsafe { libc::connect(raw, (&raw const storage).cast(), length) };
    let outcome = match sys::checked(result) {
        Ok(_) => Ok(true),
        Err(error) if error.raw_os_error() == Some(libc::EINPROGRESS) => Ok(false),
        Err(error) => Err(error),
    };
    Ok((fd, outcome))
}

/// Whether a connect in progress ended: `Ok(true)` once it opened, and its error once it failed.
fn connected(raw: RawFd) -> io::Result<bool> {
    let (mut error, mut size) = (0, sys::length::<libc::c_int>());
    // SAFETY: `error` and `size` live across the call, and `size` is the size of `error`.
    #[expect(unsafe_code, reason = "a foreign call")]
    sys::checked(unsafe {
        libc::getsockopt(
            raw,
            libc::SOL_SOCKET,
            libc::SO_ERROR,
            (&raw mut error).cast(),
            &raw mut size,
        )
    })?;
    match error {
        0 => {
            // A socket that is not yet connected has no peer.
            let (mut storage, mut size) = (sys::zeroed(), sys::length::<libc::sockaddr_storage>());
            // SAFETY: `storage` and `size` live across the call, and `size` is the size of `storage`.
            #[expect(unsafe_code, reason = "a foreign call")]
            let peer = unsafe { libc::getpeername(raw, (&raw mut storage).cast(), &raw mut size) };
            match sys::checked(peer) {
                Ok(_) => Ok(true),
                Err(error) if error.raw_os_error() == Some(libc::ENOTCONN) => Ok(false),
                Err(error) => Err(error),
            }
        }
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

#[cfg(target_os = "macos")]
pub(super) use self::kqueue::trigger;

#[cfg(target_os = "macos")]
use self::kqueue as ready;

#[cfg(target_os = "linux")]
use self::epoll as ready;

#[cfg(target_os = "macos")]
mod kqueue {
    use super::{AsRawFd, OwnedFd, RawFd, WAKE, io, sys};

    fn change(filter: i16, flags: u16, fflags: u32, ident: usize, token: usize) -> libc::kevent {
        libc::kevent {
            ident,
            filter,
            flags,
            fflags,
            data: 0,
            udata: std::ptr::without_provenance_mut(token),
        }
    }

    fn apply(poll: &OwnedFd, changes: &[libc::kevent]) -> io::Result<()> {
        // SAFETY: `changes` lives across the call and holds its count of events, and no event list is passed.
        #[expect(unsafe_code, reason = "a foreign call")]
        let result = unsafe {
            libc::kevent(
                poll.as_raw_fd(),
                changes.as_ptr(),
                libc::c_int::try_from(changes.len()).unwrap_or(0),
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        sys::checked(result).map(drop)
    }

    pub(super) fn poll() -> io::Result<OwnedFd> {
        // SAFETY: a call with no arguments.
        #[expect(unsafe_code, reason = "a foreign call")]
        let fd = sys::owned(sys::checked(unsafe { libc::kqueue() })?);
        // SAFETY: `fd` is open.
        #[expect(unsafe_code, reason = "a foreign call")]
        sys::checked(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
        Ok(fd)
    }

    /// Adds the user event that a waker triggers.
    pub(super) fn user(poll: &OwnedFd) -> io::Result<()> {
        apply(
            poll,
            &[change(libc::EVFILT_USER, libc::EV_ADD | libc::EV_CLEAR, 0, 0, WAKE)],
        )
    }

    pub(in super::super) fn trigger(poll: &OwnedFd) {
        drop(apply(
            poll,
            &[change(libc::EVFILT_USER, 0, libc::NOTE_TRIGGER, 0, WAKE)],
        ));
    }

    /// Registers a socket for reading and writing, each edge-triggered.
    pub(super) fn register(poll: &OwnedFd, fd: RawFd, token: usize) -> io::Result<()> {
        let ident = usize::try_from(fd).unwrap_or(usize::MAX);
        let flags = libc::EV_ADD | libc::EV_CLEAR;
        apply(
            poll,
            &[
                change(libc::EVFILT_READ, flags, 0, ident, token),
                change(libc::EVFILT_WRITE, flags, 0, ident, token),
            ],
        )
    }

    pub(super) fn wait(poll: &OwnedFd, timeout: Option<std::time::Duration>, ready: &mut Vec<usize>) -> io::Result<()> {
        let mut events = [change(0, 0, 0, 0, 0); 64];
        let time = timeout.map(|timeout| libc::timespec {
            tv_sec: libc::time_t::try_from(timeout.as_secs()).unwrap_or(libc::time_t::MAX),
            tv_nsec: libc::c_long::from(timeout.subsec_nanos()),
        });
        let pointer = time.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: `events` lives across the call and holds 64 events, and `pointer` is null or a live timespec.
        #[expect(unsafe_code, reason = "a foreign call")]
        let count = unsafe { libc::kevent(poll.as_raw_fd(), std::ptr::null(), 0, events.as_mut_ptr(), 64, pointer) };
        let count = match sys::checked(count) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => 0,
            other => other?,
        };
        let count = usize::try_from(count).unwrap_or(0);
        ready.extend(events.iter().take(count).map(|event| event.udata.addr()));
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod epoll {
    use super::{AsRawFd, OwnedFd, RawFd, WAKE, io, sys};

    pub(super) fn poll() -> io::Result<OwnedFd> {
        // SAFETY: a call with a constant argument.
        #[expect(unsafe_code, reason = "a foreign call")]
        Ok(sys::owned(sys::checked(unsafe {
            libc::epoll_create1(libc::EPOLL_CLOEXEC)
        })?))
    }

    fn add(poll: &OwnedFd, fd: RawFd, events: u32, token: usize) -> io::Result<()> {
        let mut event = libc::epoll_event {
            events,
            u64: u64::try_from(token).unwrap_or(u64::MAX),
        };
        // SAFETY: `event` lives across the call.
        #[expect(unsafe_code, reason = "a foreign call")]
        sys::checked(unsafe { libc::epoll_ctl(poll.as_raw_fd(), libc::EPOLL_CTL_ADD, fd, &raw mut event) }).map(drop)
    }

    /// The eventfd of the waker, in the poll set.
    pub(super) fn eventfd(poll: &OwnedFd) -> io::Result<OwnedFd> {
        // SAFETY: a call with constant arguments.
        #[expect(unsafe_code, reason = "a foreign call")]
        let fd = sys::owned(sys::checked(unsafe {
            libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK)
        })?);
        add(
            poll,
            fd.as_raw_fd(),
            (libc::EPOLLIN | libc::EPOLLET).cast_unsigned(),
            WAKE,
        )?;
        Ok(fd)
    }

    pub(super) fn drain(event: &OwnedFd) {
        let mut count: u64 = 0;
        // A read fails only when the count is 0, so nothing is left to drain.
        // SAFETY: `count` lives across the call and has 8 bytes, as an eventfd gives.
        #[expect(unsafe_code, reason = "a foreign call")]
        let _ = unsafe { libc::read(event.as_raw_fd(), (&raw mut count).cast(), 8) };
    }

    /// Registers a socket for reading and writing, edge-triggered.
    pub(super) fn register(poll: &OwnedFd, fd: RawFd, token: usize) -> io::Result<()> {
        let events = libc::EPOLLIN | libc::EPOLLOUT | libc::EPOLLRDHUP | libc::EPOLLET;
        add(poll, fd, events.cast_unsigned(), token)
    }

    pub(super) fn wait(poll: &OwnedFd, timeout: Option<std::time::Duration>, ready: &mut Vec<usize>) -> io::Result<()> {
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 64];
        // A timeout rounds up to whole milliseconds, so a wait never ends before its deadline.
        let millis = timeout.map_or(-1, |timeout| {
            libc::c_int::try_from(timeout.as_nanos().div_ceil(1_000_000)).unwrap_or(libc::c_int::MAX)
        });
        // SAFETY: `events` lives across the call and holds 64 events.
        #[expect(unsafe_code, reason = "a foreign call")]
        let count = unsafe { libc::epoll_wait(poll.as_raw_fd(), events.as_mut_ptr(), 64, millis) };
        let count = match sys::checked(count) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => 0,
            other => other?,
        };
        let count = usize::try_from(count).unwrap_or(0);
        ready.extend(
            events
                .iter()
                .take(count)
                .map(|event| usize::try_from(event.u64).unwrap_or(WAKE)),
        );
        Ok(())
    }
}
