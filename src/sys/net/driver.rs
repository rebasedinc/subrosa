//! Network-thread driver (layer 2) over the socket driver of rsasync. TCP connect, send, and receive operations
//! complete asynchronously, and upper layers see one interface across hosts. The driver owns the buffer of an
//! operation until its completion. The backend is io_uring on Linux, or epoll where io_uring is not available or the
//! caller chooses it, kqueue on macOS, and IOCP on Windows.

use std::io;

// rsasync drives the sockets of these processors only. A run-only build has another one, and it opens no connection.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod native;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "driver/none.rs"]
mod native;

pub use native::{Driver, Waker};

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
    /// A send wrote each byte of its buffer.
    Sent {
        /// The socket.
        token: Token,
        /// An empty buffer of the same capacity, or the error that stopped the send.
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

#[cfg(test)]
mod tests;
