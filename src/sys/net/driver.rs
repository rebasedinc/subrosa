//! Network-thread driver (layer 2). TCP connect, send, and receive operations complete asynchronously,
//! as with io_uring or IOCP. Upper layers see one interface across hosts. The driver owns the buffer of an operation
//! until its completion. The backend is io_uring on Linux, or epoll where io_uring is not available or the caller
//! chooses it, kqueue on macOS, and IOCP on Windows.

use std::{io, marker::PhantomData, net::SocketAddr, sync::Arc, time::Instant};
#[cfg(unix)]
use std::{
    mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

#[cfg(windows)]
mod iocp;
#[cfg(unix)]
mod poll;
#[cfg(target_os = "linux")]
mod uring;

/// The name of a socket of a driver.
pub type Token = usize;

/// An operation that ended.
#[derive(Debug)]
pub enum Completion {
    /// A connect ended.
    Connected {
        /// The socket.
        token: Token,
        /// Whether the connection opened.
        result: io::Result<()>,
    },
    /// A send wrote each byte of its buffer, which comes back empty.
    Sent {
        /// The socket.
        token: Token,
        /// The buffer, or the error that stopped the send.
        result: io::Result<Vec<u8>>,
    },
    /// A receive read bytes into its buffer. An empty buffer means that the peer closed its side.
    Received {
        /// The socket.
        token: Token,
        /// The buffer with the bytes, or the error.
        result: io::Result<Vec<u8>>,
    },
    /// A [`Waker`] woke the driver.
    Woken,
}

/// The backend of a driver.
#[derive(Debug)]
pub enum Kind {
    /// io_uring.
    #[cfg(target_os = "linux")]
    IoUring,
    /// epoll, with the error that refused io_uring, or none where the caller chose epoll.
    #[cfg(target_os = "linux")]
    Epoll(Option<io::Error>),
    /// kqueue.
    #[cfg(target_os = "macos")]
    Kqueue,
    /// IOCP.
    #[cfg(windows)]
    Iocp,
}

impl Kind {
    /// The name of the backend: `io_uring`, `epoll`, `kqueue`, or `iocp`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            #[cfg(target_os = "linux")]
            Self::IoUring => "io_uring",
            #[cfg(target_os = "linux")]
            Self::Epoll(_) => "epoll",
            #[cfg(target_os = "macos")]
            Self::Kqueue => "kqueue",
            #[cfg(windows)]
            Self::Iocp => "iocp",
        }
    }

    /// The error that refused io_uring, where epoll took its place without the machine key `net-driver`.
    #[must_use]
    pub const fn refused(&self) -> Option<&io::Error> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Epoll(error) => error.as_ref(),
            #[cfg(target_os = "linux")]
            Self::IoUring => None,
            #[cfg(target_os = "macos")]
            Self::Kqueue => None,
            #[cfg(windows)]
            Self::Iocp => None,
        }
    }
}

/// The driver of one network thread. It stays on the thread that made it, because io_uring takes the submissions of
/// one thread.
#[derive(Debug)]
pub struct Driver {
    backend: Backend,
    kind: Kind,
    thread: PhantomData<*const ()>,
}

#[derive(Debug)]
enum Backend {
    #[cfg(target_os = "linux")]
    Ring(uring::Ring),
    #[cfg(unix)]
    Poll(poll::Poll),
    #[cfg(windows)]
    Iocp(iocp::Iocp),
}

/// Wakes a [`Driver`] from another thread.
#[derive(Clone, Debug)]
pub struct Waker {
    /// The kqueue of the driver on macOS, and its eventfd on Linux.
    #[cfg(unix)]
    fd: Arc<OwnedFd>,
    /// The completion port of the driver.
    #[cfg(windows)]
    port: Arc<iocp::Port>,
}

impl Driver {
    /// The driver of this host: io_uring on Linux, else epoll where the setup of io_uring fails, kqueue on macOS, and
    /// IOCP on Windows.
    ///
    /// # Errors
    ///
    /// The poll set, the port, or the waker cannot be made.
    pub fn new() -> io::Result<Self> {
        #[cfg(windows)]
        return Ok(Self::with(Backend::Iocp(iocp::Iocp::new()?), Kind::Iocp));
        #[cfg(target_os = "linux")]
        let refused = match uring::Ring::new() {
            Ok(ring) => return Ok(Self::with(Backend::Ring(ring), Kind::IoUring)),
            Err(error) => error,
        };
        #[cfg(unix)]
        let poll = Backend::Poll(poll::Poll::new()?);
        #[cfg(target_os = "linux")]
        return Ok(Self::with(poll, Kind::Epoll(Some(refused))));
        #[cfg(target_os = "macos")]
        Ok(Self::with(poll, Kind::Kqueue))
    }

    /// The driver of readiness: epoll on Linux, as the machine key `net-driver = "epoll"` chooses, and kqueue on macOS.
    ///
    /// # Errors
    ///
    /// The poll set or the waker cannot be made. Windows has no driver of readiness.
    pub fn readiness() -> io::Result<Self> {
        #[cfg(windows)]
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows has no driver of readiness",
        ));
        #[cfg(unix)]
        let poll = Backend::Poll(poll::Poll::new()?);
        #[cfg(target_os = "linux")]
        return Ok(Self::with(poll, Kind::Epoll(None)));
        #[cfg(target_os = "macos")]
        Ok(Self::with(poll, Kind::Kqueue))
    }

    fn with(backend: Backend, kind: Kind) -> Self {
        Self {
            backend,
            kind,
            thread: PhantomData,
        }
    }

    /// The backend of this driver.
    #[must_use]
    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    /// A waker of this driver.
    #[must_use]
    pub fn waker(&self) -> Waker {
        match &self.backend {
            #[cfg(target_os = "linux")]
            Backend::Ring(ring) => ring.waker(),
            #[cfg(unix)]
            Backend::Poll(poll) => poll.waker(),
            #[cfg(windows)]
            Backend::Iocp(iocp) => iocp.waker(),
        }
    }

    /// Starts a connect to `address`, with `TCP_NODELAY`. It ends with [`Completion::Connected`], also when it fails
    /// at once. The token names the socket until [`Driver::close`].
    ///
    /// # Errors
    ///
    /// The socket cannot be made or registered.
    pub fn connect(&mut self, address: SocketAddr) -> io::Result<Token> {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::Ring(ring) => ring.connect(address),
            #[cfg(unix)]
            Backend::Poll(poll) => poll.connect(address),
            #[cfg(windows)]
            Backend::Iocp(iocp) => iocp.connect(address),
        }
    }

    /// Starts a send of each byte of `buffer`. It ends with [`Completion::Sent`]. One send is in flight on a socket: a
    /// second one ends at once with `ResourceBusy`.
    pub fn send(&mut self, token: Token, buffer: Vec<u8>) {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::Ring(ring) => ring.send(token, buffer),
            #[cfg(unix)]
            Backend::Poll(poll) => poll.send(token, buffer),
            #[cfg(windows)]
            Backend::Iocp(iocp) => iocp.send(token, buffer),
        }
    }

    /// Starts a receive into the free capacity of `buffer`, which has some. It ends with [`Completion::Received`]. One
    /// receive is in flight on a socket: a second one ends at once with `ResourceBusy`.
    pub fn receive(&mut self, token: Token, buffer: Vec<u8>) {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::Ring(ring) => ring.receive(token, buffer),
            #[cfg(unix)]
            Backend::Poll(poll) => poll.receive(token, buffer),
            #[cfg(windows)]
            Backend::Iocp(iocp) => iocp.receive(token, buffer),
        }
    }

    /// Closes a socket. Its operations in flight end with no completion.
    pub fn close(&mut self, token: Token) {
        match &mut self.backend {
            #[cfg(target_os = "linux")]
            Backend::Ring(ring) => ring.close(token),
            #[cfg(unix)]
            Backend::Poll(poll) => poll.close(token),
            #[cfg(windows)]
            Backend::Iocp(iocp) => iocp.close(token),
        }
    }

    /// Waits until an operation ends, a waker wakes the driver, or `until` passes, and moves each completion to `out`.
    /// A signal or an event with no completion does not end the wait. A wait whose deadline passed takes each
    /// completion that is ready, with no block.
    ///
    /// # Errors
    ///
    /// The wait of the poll set or the port fails.
    pub fn wait(&mut self, until: Option<Instant>, out: &mut Vec<Completion>) -> io::Result<()> {
        let start = out.len();
        loop {
            match &mut self.backend {
                #[cfg(target_os = "linux")]
                Backend::Ring(ring) => ring.wait(until, out)?,
                #[cfg(unix)]
                Backend::Poll(poll) => poll.wait(until, out)?,
                #[cfg(windows)]
                Backend::Iocp(iocp) => iocp.wait(until, out)?,
            }
            if out.len() > start || until.is_some_and(|until| Instant::now() >= until) {
                return Ok(());
            }
        }
    }
}

impl Waker {
    /// Wakes the driver: its next wait, or the wait in progress, ends with [`Completion::Woken`].
    pub fn wake(&self) {
        #[cfg(target_os = "macos")]
        poll::trigger(&self.fd);
        #[cfg(target_os = "linux")]
        sys::signal(&self.fd);
        #[cfg(windows)]
        self.port.wake();
    }
}

/// The foreign calls that each backend of Unix shares.
#[cfg(unix)]
mod sys {
    use super::{AsRawFd, FromRawFd, OwnedFd, SocketAddr, io, mem};

    /// The result of a call that returns -1 and sets `errno` on failure.
    pub(super) fn checked(result: libc::c_int) -> io::Result<libc::c_int> {
        match result {
            -1 => Err(io::Error::last_os_error()),
            value => Ok(value),
        }
    }

    /// The size of `T` as a socket length.
    pub(super) fn length<T>() -> libc::socklen_t {
        libc::socklen_t::try_from(mem::size_of::<T>()).unwrap_or(0)
    }

    /// Takes ownership of a new descriptor.
    pub(super) fn owned(fd: libc::c_int) -> OwnedFd {
        // SAFETY: each caller passes a descriptor that a call returned just now and that nothing else owns.
        #[expect(unsafe_code, reason = "a descriptor from a foreign call")]
        unsafe {
            OwnedFd::from_raw_fd(fd)
        }
    }

    pub(super) fn zeroed() -> libc::sockaddr_storage {
        // SAFETY: each byte pattern is a valid `sockaddr_storage`, a plain C struct.
        #[expect(unsafe_code, reason = "a plain C struct")]
        unsafe {
            mem::zeroed()
        }
    }

    /// A TCP socket for `address`, closed on exec, with `TCP_NODELAY`.
    pub(super) fn socket(address: SocketAddr) -> io::Result<OwnedFd> {
        #[cfg(target_os = "macos")]
        let guard = crate::sys::process::exclude_start();
        let family = match address {
            SocketAddr::V4(_) => libc::AF_INET,
            SocketAddr::V6(_) => libc::AF_INET6,
        };
        #[cfg(target_os = "linux")]
        let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let kind = libc::SOCK_STREAM;
        // SAFETY: a call with constant arguments.
        #[expect(unsafe_code, reason = "a foreign call")]
        let fd = owned(checked(unsafe { libc::socket(family, kind, 0) })?);
        let raw = fd.as_raw_fd();
        // SAFETY: `raw` is open, and the call sets its descriptor flags.
        #[cfg(not(target_os = "linux"))]
        #[expect(unsafe_code, reason = "a foreign call")]
        checked(unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) })?;
        #[cfg(target_os = "macos")]
        drop(guard);
        let on: libc::c_int = 1;
        // SAFETY: `on` lives across the call, and the length is its size.
        #[expect(unsafe_code, reason = "a foreign call")]
        checked(unsafe {
            libc::setsockopt(
                raw,
                libc::IPPROTO_TCP,
                libc::TCP_NODELAY,
                (&raw const on).cast(),
                length::<libc::c_int>(),
            )
        })?;
        Ok(fd)
    }

    /// The C form of `address`, and its length.
    pub(super) fn sockaddr(address: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
        let mut storage = zeroed();
        let length = match address {
            SocketAddr::V4(v4) => {
                let ip = libc::sockaddr_in {
                    #[cfg(target_os = "macos")]
                    sin_len: u8::try_from(mem::size_of::<libc::sockaddr_in>()).unwrap_or(0),
                    sin_family: libc::sa_family_t::try_from(libc::AF_INET).unwrap_or(0),
                    sin_port: v4.port().to_be(),
                    sin_addr: libc::in_addr {
                        s_addr: u32::from_ne_bytes(v4.ip().octets()),
                    },
                    sin_zero: [0; 8],
                };
                // SAFETY: `sockaddr_storage` is larger than and aligned for `sockaddr_in`.
                #[expect(unsafe_code, reason = "a write of a plain C struct")]
                unsafe {
                    (&raw mut storage).cast::<libc::sockaddr_in>().write(ip);
                }
                length::<libc::sockaddr_in>()
            }
            SocketAddr::V6(v6) => {
                let ip = libc::sockaddr_in6 {
                    #[cfg(target_os = "macos")]
                    sin6_len: u8::try_from(mem::size_of::<libc::sockaddr_in6>()).unwrap_or(0),
                    sin6_family: libc::sa_family_t::try_from(libc::AF_INET6).unwrap_or(0),
                    sin6_port: v6.port().to_be(),
                    sin6_flowinfo: v6.flowinfo(),
                    sin6_addr: libc::in6_addr {
                        s6_addr: v6.ip().octets(),
                    },
                    sin6_scope_id: v6.scope_id(),
                };
                // SAFETY: `sockaddr_storage` is larger than and aligned for `sockaddr_in6`.
                #[expect(unsafe_code, reason = "a write of a plain C struct")]
                unsafe {
                    (&raw mut storage).cast::<libc::sockaddr_in6>().write(ip);
                }
                length::<libc::sockaddr_in6>()
            }
        };
        (storage, length)
    }

    /// Adds 1 to the count of an eventfd.
    #[cfg(target_os = "linux")]
    pub(super) fn signal(event: &OwnedFd) {
        let one: u64 = 1;
        // A write fails only when the count is at its maximum, so the driver is woken already.
        // SAFETY: `one` lives across the call and has 8 bytes, as an eventfd takes.
        #[expect(unsafe_code, reason = "a foreign call")]
        let _ = unsafe { libc::write(event.as_raw_fd(), (&raw const one).cast(), 8) };
    }
}

#[cfg(test)]
mod tests;
