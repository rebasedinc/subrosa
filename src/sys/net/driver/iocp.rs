//! The IOCP backend of the driver on Windows. Each socket joins one completion port, and each operation (`ConnectEx`,
//! `WSASend`, and `WSARecv`) is overlapped, so its completion comes through the port in a wait. The port runs no
//! thread of its own, so each completion runs on the thread of the driver.
//!
//! The kernel reads or writes the buffer and the `OVERLAPPED` of an operation until its completion, so both leave the
//! driver only with its completion. A closed socket cancels its operations with `CancelIoEx`, and its slot frees after
//! their completions. A drop cancels each operation and waits for each completion before a buffer frees.

use std::{
    collections::VecDeque,
    fmt, io, mem,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    os::windows::io::{AsRawHandle, AsRawSocket, FromRawHandle, FromRawSocket, OwnedHandle, OwnedSocket},
    ptr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use windows_sys::{
    Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
        Networking::WinSock::{
            AF_INET, AF_INET6, IN_ADDR, IN_ADDR_0, IN6_ADDR, IN6_ADDR_0, INVALID_SOCKET, IPPROTO_TCP, LPFN_CONNECTEX,
            SIO_GET_EXTENSION_FUNCTION_POINTER, SO_UPDATE_CONNECT_CONTEXT, SOCK_STREAM, SOCKADDR_IN, SOCKADDR_IN6,
            SOCKADDR_IN6_0, SOCKADDR_STORAGE, SOCKET, SOCKET_ERROR, SOL_SOCKET, TCP_NODELAY,
            WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSA_IO_PENDING, WSABUF, WSADATA, WSAGetLastError,
            WSAGetOverlappedResult, WSAID_CONNECTEX, WSAIoctl, WSARecv, WSASend, WSASocketW, WSAStartup, bind,
            setsockopt,
        },
        System::IO::{
            CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatusEx, OVERLAPPED, OVERLAPPED_ENTRY,
            PostQueuedCompletionStatus,
        },
    },
    core::GUID,
};

use super::{Completion, Token, Waker};

/// The completion key of a wake. Each socket takes its token as its key.
const WAKE: usize = usize::MAX;

/// The kinds of operation. Each is the index of its `OVERLAPPED` in a slot.
const CONNECT: usize = 0;
const SEND: usize = 1;
const RECEIVE: usize = 2;

/// The completions that one call of the port takes at most.
const ENTRIES: usize = 64;

/// The time that a drop waits for the completions of the operations that it cancels.
const DROP_WAIT: Duration = Duration::from_secs(1);

/// The completion port, which each waker shares.
#[derive(Debug)]
pub(super) struct Port {
    handle: OwnedHandle,
    /// Whether the port holds a wake that no wait took yet, so a burst of wakes posts one.
    posted: AtomicBool,
}

impl Port {
    pub(super) fn wake(&self) {
        if self.posted.swap(true, Ordering::SeqCst) {
            return;
        }
        // SAFETY: the port is open, and a wake carries no `OVERLAPPED`.
        #[expect(unsafe_code, reason = "a foreign call")]
        let posted = unsafe { PostQueuedCompletionStatus(self.handle.as_raw_handle(), 0, WAKE, ptr::null()) };
        if posted == 0 {
            // The port holds no wake, so the next wake posts again.
            self.posted.store(false, Ordering::SeqCst);
        }
    }
}

/// One socket and its operations in flight. The kernel accesses each `OVERLAPPED`, address, and buffer until
/// operation completion. Each therefore remains in its slot box until completion.
struct Slot {
    socket: OwnedSocket,
    /// The `OVERLAPPED` of the connect, the send, and the receive.
    overlapped: [OVERLAPPED; 3],
    /// The address of the connect.
    address: SOCKADDR_STORAGE,
    /// Whether a connect is in flight.
    connecting: bool,
    /// A send in flight: its buffer, and the count of bytes sent.
    send: Option<(Vec<u8>, usize)>,
    /// A receive in flight, into the free capacity of its buffer.
    receive: Option<Vec<u8>>,
    /// Whether the caller closed the socket. Its operations end with no completion.
    closed: bool,
}

impl Slot {
    fn idle(&self) -> bool {
        !self.connecting && self.send.is_none() && self.receive.is_none()
    }

    fn raw(&self) -> SOCKET {
        usize::try_from(self.socket.as_raw_socket()).unwrap_or(INVALID_SOCKET)
    }

    /// Starts the connect of the socket to its address of `length` bytes, through the `ConnectEx` of its provider.
    fn connect(&mut self, length: i32) -> io::Result<()> {
        let (mut function, mut size): (LPFN_CONNECTEX, u32) = (None, 0);
        let guid = WSAID_CONNECTEX;
        // SAFETY: `guid`, `function`, and `size` live across the call with their sizes, and the call does not overlap.
        #[expect(unsafe_code, reason = "a foreign call")]
        checked(unsafe {
            WSAIoctl(
                self.raw(),
                SIO_GET_EXTENSION_FUNCTION_POINTER,
                (&raw const guid).cast(),
                length_of::<GUID>(),
                (&raw mut function).cast(),
                length_of::<LPFN_CONNECTEX>(),
                &raw mut size,
                ptr::null_mut(),
                None,
            )
        })?;
        let Some(connect) = function else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the provider of the socket has no ConnectEx",
            ));
        };
        // SAFETY: the address and the `OVERLAPPED` stay in the box of the slot until the completion, and the connect
        // sends no bytes.
        #[expect(unsafe_code, reason = "a foreign call")]
        let done = unsafe {
            connect(
                self.raw(),
                (&raw const self.address).cast(),
                length,
                ptr::null(),
                0,
                ptr::null_mut(),
                &raw mut self.overlapped[CONNECT],
            )
        };
        started(done != 0)
    }

    /// The outcome of the operation `kind`, whose completion came: the count of bytes, or its error.
    fn outcome(&self, kind: usize) -> io::Result<usize> {
        let (mut count, mut flags) = (0, 0);
        // SAFETY: the operation completed, so the kernel no longer writes its `OVERLAPPED`, and the call reads it.
        #[expect(unsafe_code, reason = "a foreign call")]
        let done = unsafe {
            WSAGetOverlappedResult(
                self.raw(),
                &raw const self.overlapped[kind],
                &raw mut count,
                0,
                &raw mut flags,
            )
        };
        match done {
            0 => Err(last()),
            _ => Ok(count as usize),
        }
    }

    /// Lets the calls of a connected socket see its connection, which `ConnectEx` does not record.
    fn connected(&self) -> io::Result<()> {
        // SAFETY: the socket is open, and the option takes no value.
        #[expect(unsafe_code, reason = "a foreign call")]
        checked(unsafe { setsockopt(self.raw(), SOL_SOCKET, SO_UPDATE_CONNECT_CONTEXT, ptr::null(), 0) })
    }

    /// Cancels each operation of the socket. Each one ends with its completion.
    fn cancel(&self) {
        // A cancel that finds no operation leaves the completions that the port holds.
        // SAFETY: the socket is open, and the call cancels its operations.
        #[expect(unsafe_code, reason = "a foreign call")]
        let _ = unsafe { CancelIoEx(ptr::without_provenance_mut(self.raw()), ptr::null()) };
    }
}

/// The IOCP backend.
pub(super) struct Iocp {
    port: Arc<Port>,
    slots: Vec<Option<Box<Slot>>>,
    done: VecDeque<Completion>,
    /// The count of operations whose completion has not come.
    flight: usize,
}

impl fmt::Debug for Iocp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Iocp")
            .field("sockets", &self.slots.iter().flatten().count())
            .field("flight", &self.flight)
            .finish_non_exhaustive()
    }
}

impl Iocp {
    pub(super) fn new() -> io::Result<Self> {
        start()?;
        // SAFETY: a new port with no handle, for the one thread of the driver.
        #[expect(unsafe_code, reason = "a foreign call")]
        let handle = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 1) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call returned a new handle that nothing else owns.
        #[expect(unsafe_code, reason = "a handle from a foreign call")]
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        Ok(Self {
            port: Arc::new(Port {
                handle,
                posted: AtomicBool::new(false),
            }),
            slots: Vec::new(),
            done: VecDeque::new(),
            flight: 0,
        })
    }

    pub(super) fn waker(&self) -> Waker {
        Waker {
            port: Arc::clone(&self.port),
        }
    }

    pub(super) fn connect(&mut self, address: SocketAddr) -> io::Result<Token> {
        let socket = socket(address)?;
        let token = self.slots.iter().position(Option::is_none).unwrap_or(self.slots.len());
        let raw: HANDLE =
            ptr::without_provenance_mut(usize::try_from(socket.as_raw_socket()).unwrap_or(INVALID_SOCKET));
        // SAFETY: the socket and the port are open, and the key of each completion of the socket is its token.
        #[expect(unsafe_code, reason = "a foreign call")]
        let joined = unsafe { CreateIoCompletionPort(raw, self.port.handle.as_raw_handle(), token, 0) };
        if joined.is_null() {
            return Err(io::Error::last_os_error());
        }
        let (address, length) = sockaddr(address);
        let mut slot = Box::new(Slot {
            socket,
            overlapped: [OVERLAPPED::default(); 3],
            address,
            connecting: false,
            send: None,
            receive: None,
            closed: false,
        });
        match slot.connect(length) {
            Ok(()) => {
                slot.connecting = true;
                self.flight += 1;
            }
            Err(error) => self.done.push_back(Completion::Connected {
                token,
                result: Err(error),
            }),
        }
        match self.slots.get_mut(token) {
            Some(free) => *free = Some(slot),
            None => self.slots.push(Some(slot)),
        }
        Ok(token)
    }

    pub(super) fn send(&mut self, token: Token, buffer: Vec<u8>) {
        let Some(slot) = self.open(token) else {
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
        self.transfer(token, SEND);
    }

    pub(super) fn receive(&mut self, token: Token, buffer: Vec<u8>) {
        let Some(slot) = self.open(token) else {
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
        self.transfer(token, RECEIVE);
    }

    pub(super) fn close(&mut self, token: Token) {
        let Some(slot) = self.open(token) else {
            return;
        };
        if slot.idle() {
            self.slots[token] = None;
            return;
        }
        slot.closed = true;
        slot.cancel();
    }

    pub(super) fn wait(&mut self, until: Option<Instant>, out: &mut Vec<Completion>) -> io::Result<()> {
        if self.done.is_empty() {
            self.take(until)?;
        }
        out.extend(self.done.drain(..));
        Ok(())
    }

    fn open(&mut self, token: Token) -> Option<&mut Slot> {
        self.slots
            .get_mut(token)
            .and_then(Option::as_deref_mut)
            .filter(|slot| !slot.closed)
    }

    /// Starts the send or the receive of a slot, from the bytes that it holds. One that cannot start completes with its
    /// error.
    fn transfer(&mut self, token: Token, kind: usize) {
        let Some(slot) = self.slots.get_mut(token).and_then(Option::as_deref_mut) else {
            return;
        };
        slot.overlapped[kind] = OVERLAPPED::default();
        let (socket, overlapped) = (slot.raw(), &raw mut slot.overlapped[kind]);
        let result = match (kind, &slot.send, &mut slot.receive) {
            (SEND, Some((buffer, sent)), _) => {
                let rest = buffer.get(*sent..).unwrap_or_default();
                let chunk = WSABUF {
                    len: u32::try_from(rest.len()).unwrap_or(u32::MAX),
                    buf: rest.as_ptr().cast_mut(),
                };
                // SAFETY: the bytes and the `OVERLAPPED` stay in the slot until the completion, and the call copies
                // `chunk`. The kernel only reads the bytes.
                #[expect(unsafe_code, reason = "a foreign call")]
                unsafe {
                    WSASend(socket, &raw const chunk, 1, ptr::null_mut(), 0, overlapped, None)
                }
            }
            (RECEIVE, _, Some(buffer)) => {
                let free = buffer.spare_capacity_mut();
                let chunk = WSABUF {
                    len: u32::try_from(free.len()).unwrap_or(u32::MAX),
                    buf: free.as_mut_ptr().cast(),
                };
                let mut flags = 0;
                // SAFETY: the free capacity and the `OVERLAPPED` stay in the slot until the completion, and the call
                // copies `chunk` and `flags`.
                #[expect(unsafe_code, reason = "a foreign call")]
                unsafe {
                    WSARecv(
                        socket,
                        &raw const chunk,
                        1,
                        ptr::null_mut(),
                        &raw mut flags,
                        overlapped,
                        None,
                    )
                }
            }
            _ => return,
        };
        match started(result == 0) {
            Ok(()) => self.flight += 1,
            Err(error) => {
                let completion = if kind == SEND {
                    slot.send = None;
                    Completion::Sent {
                        token,
                        result: Err(error),
                    }
                } else {
                    slot.receive = None;
                    Completion::Received {
                        token,
                        result: Err(error),
                    }
                };
                self.done.push_back(completion);
            }
        }
    }

    /// Waits until the port gives completions or `until` passes, and takes each one.
    fn take(&mut self, until: Option<Instant>) -> io::Result<()> {
        // A timeout rounds up to whole milliseconds, so a wait never ends before its deadline. `u32::MAX` waits with no
        // end.
        let millis = until.map_or(u32::MAX, |until| {
            let left = until
                .saturating_duration_since(Instant::now())
                .as_nanos()
                .div_ceil(1_000_000);
            u32::try_from(left).unwrap_or(u32::MAX).min(u32::MAX - 1)
        });
        let mut entries = [OVERLAPPED_ENTRY::default(); ENTRIES];
        let mut count = 0;
        // SAFETY: `entries` and `count` live across the call, and `entries` holds `ENTRIES` entries.
        #[expect(unsafe_code, reason = "a foreign call")]
        let taken = unsafe {
            GetQueuedCompletionStatusEx(
                self.port.handle.as_raw_handle(),
                entries.as_mut_ptr(),
                u32::try_from(ENTRIES).unwrap_or(0),
                &raw mut count,
                millis,
                0,
            )
        };
        if taken == 0 {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() == i32::try_from(WAIT_TIMEOUT).ok() {
                true => Ok(()),
                false => Err(error),
            };
        }
        for entry in entries.iter().take(count as usize) {
            self.complete(entry);
        }
        Ok(())
    }

    fn complete(&mut self, entry: &OVERLAPPED_ENTRY) {
        if entry.lpCompletionKey == WAKE {
            self.port.posted.swap(false, Ordering::SeqCst);
            self.done.push_back(Completion::Woken);
            return;
        }
        let token = entry.lpCompletionKey;
        let Some(slot) = self.slots.get_mut(token).and_then(Option::as_deref_mut) else {
            return;
        };
        let Some(kind) = (slot.overlapped.iter()).position(|overlapped| ptr::eq(overlapped, entry.lpOverlapped)) else {
            return;
        };
        self.flight -= 1;
        let result = slot.outcome(kind);
        let completion = match kind {
            CONNECT => {
                slot.connecting = false;
                Completion::Connected {
                    token,
                    result: result.and_then(|_| slot.connected()),
                }
            }
            SEND => {
                let Some((mut buffer, sent)) = slot.send.take() else {
                    return;
                };
                match result {
                    Ok(count) if sent + count < buffer.len() && !slot.closed => {
                        // A short send goes on from where it stopped.
                        slot.send = Some((buffer, sent + count));
                        return self.transfer(token, SEND);
                    }
                    Ok(_) => {
                        buffer.clear();
                        Completion::Sent {
                            token,
                            result: Ok(buffer),
                        }
                    }
                    Err(error) => Completion::Sent {
                        token,
                        result: Err(error),
                    },
                }
            }
            _ => {
                let Some(mut buffer) = slot.receive.take() else {
                    return;
                };
                match result {
                    Ok(count) => {
                        // SAFETY: the kernel wrote `count` bytes, at most the free capacity, after the length.
                        #[expect(unsafe_code, reason = "bytes that the kernel wrote")]
                        unsafe {
                            buffer.set_len(buffer.len() + count);
                        }
                        Completion::Received {
                            token,
                            result: Ok(buffer),
                        }
                    }
                    Err(error) => Completion::Received {
                        token,
                        result: Err(error),
                    },
                }
            }
        };
        if !slot.closed {
            self.done.push_back(completion);
        } else if slot.idle() {
            self.slots[token] = None;
        }
    }
}

impl Drop for Iocp {
    fn drop(&mut self) {
        if self.flight == 0 {
            return;
        }
        for slot in self.slots.iter_mut().flatten() {
            if !slot.idle() {
                slot.closed = true;
                slot.cancel();
            }
        }
        let deadline = Instant::now() + DROP_WAIT;
        while self.flight > 0 && Instant::now() < deadline {
            if self.take(Some(deadline)).is_err() {
                break;
            }
        }
        if self.flight > 0 {
            // An operation that did not end can still write its buffer, so each buffer stays allocated.
            Vec::leak(mem::take(&mut self.slots));
        }
    }
}

/// Starts Winsock for the process, once. Each start of subrosa ends it at exit.
fn start() -> io::Result<()> {
    static STARTED: OnceLock<i32> = OnceLock::new();
    let code = *STARTED.get_or_init(|| {
        let mut data = mem::MaybeUninit::<WSADATA>::uninit();
        // SAFETY: `data` lives across the call, which writes it.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            WSAStartup(0x202, data.as_mut_ptr())
        }
    });
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// A TCP socket for `address`, overlapped, which no child of subrosa inherits, with `TCP_NODELAY`. It is bound to the
/// unspecified address of its family, as `ConnectEx` needs.
fn socket(address: SocketAddr) -> io::Result<OwnedSocket> {
    let family = match address {
        SocketAddr::V4(_) => AF_INET,
        SocketAddr::V6(_) => AF_INET6,
    };
    // SAFETY: a call with constant arguments and no protocol information.
    #[expect(unsafe_code, reason = "a foreign call")]
    let raw = unsafe {
        WSASocketW(
            i32::from(family),
            SOCK_STREAM,
            IPPROTO_TCP,
            ptr::null(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
    };
    if raw == INVALID_SOCKET {
        return Err(last());
    }
    // SAFETY: the call returned a new socket that nothing else owns.
    #[expect(unsafe_code, reason = "a socket from a foreign call")]
    let socket = unsafe { OwnedSocket::from_raw_socket(raw as u64) };
    let on: u32 = 1;
    // SAFETY: `on` lives across the call, and the length is its size.
    #[expect(unsafe_code, reason = "a foreign call")]
    checked(unsafe { setsockopt(raw, IPPROTO_TCP, TCP_NODELAY, (&raw const on).cast(), length::<u32>()) })?;
    let unspecified = match address {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
    };
    let (storage, length) = sockaddr(unspecified);
    // SAFETY: `storage` holds an address of `length` bytes and lives across the call.
    #[expect(unsafe_code, reason = "a foreign call")]
    checked(unsafe { bind(raw, (&raw const storage).cast(), length) })?;
    Ok(socket)
}

/// The C form of `address`, and its length.
fn sockaddr(address: SocketAddr) -> (SOCKADDR_STORAGE, i32) {
    let mut storage = SOCKADDR_STORAGE::default();
    let length = match address {
        SocketAddr::V4(v4) => {
            let ip = SOCKADDR_IN {
                sin_family: AF_INET,
                sin_port: v4.port().to_be(),
                sin_addr: IN_ADDR {
                    S_un: IN_ADDR_0 {
                        S_addr: u32::from_ne_bytes(v4.ip().octets()),
                    },
                },
                sin_zero: [0; 8],
            };
            // SAFETY: `SOCKADDR_STORAGE` is larger than and aligned for `SOCKADDR_IN`.
            #[expect(unsafe_code, reason = "a write of a plain C struct")]
            unsafe {
                (&raw mut storage).cast::<SOCKADDR_IN>().write(ip);
            }
            length::<SOCKADDR_IN>()
        }
        SocketAddr::V6(v6) => {
            let ip = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_port: v6.port().to_be(),
                sin6_flowinfo: v6.flowinfo(),
                sin6_addr: IN6_ADDR {
                    u: IN6_ADDR_0 { Byte: v6.ip().octets() },
                },
                Anonymous: SOCKADDR_IN6_0 {
                    sin6_scope_id: v6.scope_id(),
                },
            };
            // SAFETY: `SOCKADDR_STORAGE` is larger than and aligned for `SOCKADDR_IN6`.
            #[expect(unsafe_code, reason = "a write of a plain C struct")]
            unsafe {
                (&raw mut storage).cast::<SOCKADDR_IN6>().write(ip);
            }
            length::<SOCKADDR_IN6>()
        }
    };
    (storage, length)
}

/// The size of `T` as the length of an argument of Winsock.
fn length<T>() -> i32 {
    i32::try_from(mem::size_of::<T>()).unwrap_or(0)
}

/// The size of `T` as the length of a buffer of `WSAIoctl`.
fn length_of<T>() -> u32 {
    u32::try_from(mem::size_of::<T>()).unwrap_or(0)
}

/// Whether an overlapped call started: it ended at once (`done`), and its completion comes through the port all the
/// same, or it waits (`WSA_IO_PENDING`). Else its error.
fn started(done: bool) -> io::Result<()> {
    if done {
        return Ok(());
    }
    // SAFETY: a call with no arguments.
    #[expect(unsafe_code, reason = "a foreign call")]
    match unsafe { WSAGetLastError() } {
        WSA_IO_PENDING => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// The result of a call of Winsock that returns `SOCKET_ERROR` on failure.
fn checked(result: i32) -> io::Result<()> {
    match result {
        SOCKET_ERROR => Err(last()),
        _ => Ok(()),
    }
}

/// The error of the last call of Winsock on this thread.
fn last() -> io::Error {
    // SAFETY: a call with no arguments.
    #[expect(unsafe_code, reason = "a foreign call")]
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

#[cfg(test)]
mod tests {
    use std::{
        net::TcpListener,
        time::{Duration, Instant},
    };

    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapValidate};

    use super::*;
    use crate::sys::net::driver::Driver;

    /// A drop drains cancelled operations before freeing their buffers, or retains the buffers through completion.
    /// Catches the early return when operations remain. Oracle: HeapValidate rejects a freed heap block.
    /// A cancelled overlapped operation posts its completion, as the closesocket contract requires.
    #[test]
    fn a_drop_keeps_receive_storage_until_completion() {
        if !crate::alone::alone("sys::net::driver::iocp::tests::a_drop_keeps_receive_storage_until_completion") {
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut driver = Driver::new().unwrap();
        let token = driver.connect(listener.local_addr().unwrap()).unwrap();
        let mut done = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while done.is_empty() && Instant::now() < deadline {
            driver.wait(Some(deadline), &mut done).unwrap();
        }
        assert!(
            matches!(done.as_slice(), [Completion::Connected { token: connected, result: Ok(()) }] if *connected == token)
        );
        done.clear();
        let (peer, _) = listener.accept().unwrap();
        let buffer = Vec::<u8>::with_capacity(65_536);
        let address = buffer.as_ptr();
        // SAFETY: the process heap is live, and the vector owns this allocated block on Windows.
        #[expect(unsafe_code, reason = "observes the lifetime of the overlapped buffer")]
        let heap = unsafe {
            let heap = GetProcessHeap();
            assert_ne!(HeapValidate(heap, 0, address.cast()), 0);
            heap
        };
        driver.receive(token, buffer);
        driver.wait(Some(Instant::now()), &mut done).unwrap();
        assert!(done.is_empty(), "the silent peer completes no receive: {done:?}");
        let waker = driver.waker();
        drop(driver);
        // SAFETY: HeapValidate accepts a freed block pointer and returns zero for it. No allocation reuses it here.
        #[expect(unsafe_code, reason = "observes whether drop retains the overlapped buffer")]
        let retained = unsafe { HeapValidate(heap, 0, address.cast()) } != 0;
        if !retained {
            let mut entry = OVERLAPPED_ENTRY::default();
            let mut count = 0;
            // SAFETY: the waker keeps the port open. The call writes at most one live entry and the live count.
            #[expect(unsafe_code, reason = "observes a completion after the driver frees its storage")]
            let ready = unsafe {
                GetQueuedCompletionStatusEx(
                    waker.port.handle.as_raw_handle(),
                    &raw mut entry,
                    1,
                    &raw mut count,
                    10_000,
                    0,
                )
            };
            assert_eq!(ready, 0, "a completion outlives its freed storage");
            assert_eq!(
                io::Error::last_os_error().raw_os_error(),
                i32::try_from(WAIT_TIMEOUT).ok()
            );
            assert_eq!(count, 0);
        }
        drop((peer, waker));
    }
}
