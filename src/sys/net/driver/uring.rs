//! The io_uring backend of the driver on Linux. Each operation waits in the submission ring until the next wait,
//! which submits each one and waits in one call. The ring accepts one thread's submissions (`SINGLE_ISSUER`).
//! Completion work runs only during waits (`DEFER_TASKRUN`), so completions never interrupt the thread. A kernel
//! before 6.1 refuses this setup.
//!
//! The kernel can write the buffer of a receive until its completion, so a buffer leaves the driver only with its
//! completion. A closed socket cancels its operations, and its slot frees after their completions. A drop cancels each
//! operation and waits for each completion before a buffer frees.

use std::{
    collections::VecDeque,
    io, mem,
    net::SocketAddr,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use super::{Completion, Token, Waker, sys};

/// The size of the submission ring. The completion ring is twice as large.
const ENTRIES: u32 = 256;

/// The setup: an entry that fails stops no other (`SUBMIT_ALL`), one thread submits (`SINGLE_ISSUER`), and each
/// completion runs in a wait of that thread (`DEFER_TASKRUN`).
const SETUP: u32 = (1 << 7) | (1 << 12) | (1 << 13);

/// Required backend features: shared ring mapping, lossless completions, kernel polling for unready sockets, and a
/// timeout in every wait.
const FEATURES: u32 = 1 | (1 << 1) | (1 << 5) | (1 << 8);

/// A wait for completions (`IORING_ENTER_GETEVENTS`), with its arguments in a struct (`IORING_ENTER_EXT_ARG`).
const ENTER: u32 = 1 | (1 << 3);

/// The operations.
const OP_ASYNC_CANCEL: u8 = 14;
const OP_CONNECT: u8 = 16;
const OP_READ: u8 = 22;
const OP_SEND: u8 = 26;
const OP_RECV: u8 = 27;

/// The cancel of each operation (`IORING_ASYNC_CANCEL_ALL`): of one descriptor (`_FD`), or of the ring (`_ANY`).
const CANCEL_ALL: u32 = 1;
const CANCEL_FD: u32 = 1 << 1;
const CANCEL_ANY: u32 = 1 << 2;

/// The offset of the mapping of the submission entries.
const SQES: libc::off_t = 0x1000_0000;

/// The kind of an operation, in the low 3 bits of its user data. The bits above hold the token of its socket.
const CONNECT: u64 = 0;
const SEND: u64 = 1;
const RECEIVE: u64 = 2;
const WAKE: u64 = 3;
const CANCEL: u64 = 4;

/// The time that a drop waits for the completions of the operations that it cancels.
const DROP_WAIT: Duration = Duration::from_secs(1);

/// `struct io_uring_params`.
#[repr(C)]
#[derive(Default)]
struct Params {
    sq_entries: u32,
    cq_entries: u32,
    flags: u32,
    _sq_thread_cpu: u32,
    _sq_thread_idle: u32,
    features: u32,
    _wq_fd: u32,
    _resv: [u32; 3],
    sq_off: SubmissionOffsets,
    cq_off: CompletionOffsets,
}

/// `struct io_sqring_offsets`: where each field of the submission ring is in its mapping.
#[repr(C)]
#[derive(Default)]
struct SubmissionOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    _ring_entries: u32,
    _flags: u32,
    _dropped: u32,
    array: u32,
    _resv1: u32,
    _user_addr: u64,
}

/// `struct io_cqring_offsets`: where each field of the completion ring is in its mapping.
#[repr(C)]
#[derive(Default)]
struct CompletionOffsets {
    head: u32,
    tail: u32,
    ring_mask: u32,
    _ring_entries: u32,
    _overflow: u32,
    cqes: u32,
    _flags: u32,
    _resv1: u32,
    _user_addr: u64,
}

/// `struct io_uring_sqe`, one submission entry. The kernel reads its fields.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Entry {
    opcode: u8,
    _flags: u8,
    _ioprio: u16,
    fd: RawFd,
    /// The length of the address of a connect.
    off: u64,
    /// The buffer or the address.
    addr: u64,
    len: u32,
    /// The flags of a send or of a cancel.
    op_flags: u32,
    user_data: u64,
    _buf_index: u16,
    _personality: u16,
    _splice_fd_in: i32,
    _addr3: u64,
    _pad: u64,
}

/// `struct io_uring_cqe`, one completion entry.
#[repr(C)]
#[derive(Clone, Copy)]
struct Cqe {
    user_data: u64,
    res: i32,
    _flags: u32,
}

/// `struct io_uring_getevents_arg`, with no signal mask and no minimum wait.
#[repr(C)]
struct Arguments {
    _sigmask: u64,
    _sigmask_sz: u32,
    _min_wait_usec: u32,
    timespec: u64,
}

/// `struct __kernel_timespec`.
#[repr(C)]
struct Timespec {
    _seconds: i64,
    _nanoseconds: i64,
}

/// A shared mapping of the ring.
#[derive(Debug)]
struct Map {
    at: *mut libc::c_void,
    length: usize,
}

impl Map {
    fn new(ring: &OwnedFd, length: usize, offset: libc::off_t) -> io::Result<Self> {
        // SAFETY: a new shared mapping of the ring, at an address that the kernel chooses.
        #[expect(unsafe_code, reason = "a foreign call")]
        let at = unsafe {
            libc::mmap(
                ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_POPULATE,
                ring.as_raw_fd(),
                offset,
            )
        };
        if at == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { at, length })
    }

    /// The address `offset` bytes into the mapping.
    fn at<T>(&self, offset: u32) -> *mut T {
        self.at.cast::<u8>().wrapping_add(offset as usize).cast()
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: `at` and `length` name a mapping that this value made, and no pointer into it outlives the ring.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            libc::munmap(self.at, self.length);
        }
    }
}

/// One socket and its operations in flight. Each buffer and address stays here until the completion of its
/// operation, because the kernel reads or writes it until then.
#[derive(Debug)]
struct Slot {
    fd: OwnedFd,
    /// The address of a connect in flight.
    address: Option<Box<libc::sockaddr_storage>>,
    /// A send in flight: its buffer, and the count of bytes sent.
    send: Option<(Vec<u8>, usize)>,
    /// A receive in flight, into the free capacity of its buffer.
    receive: Option<Vec<u8>>,
    /// Whether the caller closed the socket. Its operations end with no completion.
    closed: bool,
}

impl Slot {
    fn idle(&self) -> bool {
        self.address.is_none() && self.send.is_none() && self.receive.is_none()
    }
}

/// The io_uring backend.
#[derive(Debug)]
pub(super) struct Ring {
    slots: Vec<Option<Slot>>,
    done: VecDeque<Completion>,
    /// The eventfd of the waker. It blocks, so that a read of it waits in the ring.
    event: Arc<OwnedFd>,
    /// The count that the read of the eventfd fills.
    count: Box<u64>,
    /// Whether a read of the eventfd is in flight.
    armed: bool,
    /// The count of operations whose completion has not come.
    flight: usize,
    /// The words of the rings that the kernel shares.
    sq_head: *const AtomicU32,
    sq_tail: *const AtomicU32,
    cq_head: *const AtomicU32,
    cq_tail: *const AtomicU32,
    sq_mask: u32,
    cq_mask: u32,
    sq_entries: u32,
    /// The tail of the submission ring after the last entry written.
    tail: u32,
    sqes: *mut Entry,
    cqes: *const Cqe,
    _entries: Map,
    _rings: Map,
    fd: OwnedFd,
}

/// The user data of an operation.
fn data(token: Token, kind: u64) -> u64 {
    ((token as u64) << 3) | kind
}

/// The result of a call that returns -1 and sets `errno` on failure.
fn checked(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

/// The address of a buffer, as the kernel reads it.
fn address<T>(pointer: *const T) -> u64 {
    pointer.expose_provenance() as u64
}

impl Ring {
    /// A ring with its waker, or the host's io_uring rejection. Causes include syscall filters,
    /// `kernel.io_uring_disabled`, and kernels before 6.1.
    pub(super) fn new() -> io::Result<Self> {
        let mut params = Params {
            flags: SETUP,
            ..Params::default()
        };
        // SAFETY: `params` lives across the call, and the kernel writes only within its size.
        #[expect(unsafe_code, reason = "a foreign call")]
        let fd =
            checked(unsafe { libc::syscall(libc::SYS_io_uring_setup, libc::c_long::from(ENTRIES), &raw mut params) })?;
        let fd = sys::owned(libc::c_int::try_from(fd).unwrap_or(-1));
        if params.features & FEATURES != FEATURES {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the kernel lacks a feature of io_uring",
            ));
        }
        let sq_length = params.sq_off.array as usize + params.sq_entries as usize * mem::size_of::<u32>();
        let cq_length = params.cq_off.cqes as usize + params.cq_entries as usize * mem::size_of::<Cqe>();
        let rings = Map::new(&fd, sq_length.max(cq_length), 0)?;
        let entries = Map::new(&fd, params.sq_entries as usize * mem::size_of::<Entry>(), SQES)?;
        // SAFETY: the kernel wrote each mask into the mapping, and no other word aliases it.
        #[expect(unsafe_code, reason = "a read of the mapping of the ring")]
        let (sq_mask, cq_mask) = unsafe {
            (
                rings.at::<u32>(params.sq_off.ring_mask).read(),
                rings.at::<u32>(params.cq_off.ring_mask).read(),
            )
        };
        let array = rings.at::<u32>(params.sq_off.array);
        for index in 0..params.sq_entries {
            // SAFETY: the array holds `sq_entries` words, and no submission reads it yet. Each slot of the array names
            // the entry of the same index, so each entry needs no write of the array.
            #[expect(unsafe_code, reason = "a write of the mapping of the ring")]
            unsafe {
                array.add(index as usize).write(index);
            }
        }
        // SAFETY: a call with constant arguments.
        #[expect(unsafe_code, reason = "a foreign call")]
        let event = sys::owned(sys::checked(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) })?);
        let mut ring = Self {
            slots: Vec::new(),
            done: VecDeque::new(),
            event: Arc::new(event),
            count: Box::new(0),
            armed: false,
            flight: 0,
            sq_head: rings.at(params.sq_off.head),
            sq_tail: rings.at(params.sq_off.tail),
            cq_head: rings.at(params.cq_off.head),
            cq_tail: rings.at(params.cq_off.tail),
            sq_mask,
            cq_mask,
            sq_entries: params.sq_entries,
            tail: 0,
            sqes: entries.at(0),
            cqes: rings.at(params.cq_off.cqes),
            _entries: entries,
            _rings: rings,
            fd,
        };
        ring.arm()?;
        Ok(ring)
    }

    pub(super) fn waker(&self) -> Waker {
        Waker {
            fd: Arc::clone(&self.event),
        }
    }

    pub(super) fn connect(&mut self, address: SocketAddr) -> io::Result<Token> {
        let fd = sys::socket(address)?;
        let (storage, length) = sys::sockaddr(address);
        let storage = Box::new(storage);
        let token = self.slots.iter().position(Option::is_none).unwrap_or(self.slots.len());
        self.push(Entry {
            opcode: OP_CONNECT,
            fd: fd.as_raw_fd(),
            addr: self::address(&raw const *storage),
            off: u64::from(length),
            user_data: data(token, CONNECT),
            ..Entry::default()
        })?;
        let slot = Slot {
            fd,
            address: Some(storage),
            send: None,
            receive: None,
            closed: false,
        };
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
        let entry = send(slot.fd.as_raw_fd(), &buffer, token);
        slot.send = Some((buffer, 0));
        self.submit(token, entry);
    }

    pub(super) fn receive(&mut self, token: Token, mut buffer: Vec<u8>) {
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
        let free = buffer.spare_capacity_mut();
        let entry = Entry {
            opcode: OP_RECV,
            fd: slot.fd.as_raw_fd(),
            addr: address(free.as_mut_ptr()),
            len: u32::try_from(free.len()).unwrap_or(u32::MAX),
            user_data: data(token, RECEIVE),
            ..Entry::default()
        };
        slot.receive = Some(buffer);
        self.submit(token, entry);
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
        let fd = slot.fd.as_raw_fd();
        // A cancel that cannot be queued leaves the operations to end on their own, and the slot frees then.
        drop(self.push(Entry {
            opcode: OP_ASYNC_CANCEL,
            fd,
            op_flags: CANCEL_FD | CANCEL_ALL,
            user_data: data(token, CANCEL),
            ..Entry::default()
        }));
    }

    pub(super) fn wait(&mut self, until: Option<Instant>, out: &mut Vec<Completion>) -> io::Result<()> {
        if !self.armed {
            self.arm()?;
        }
        let min = u32::from(self.done.is_empty());
        self.enter(min, until)?;
        out.extend(self.done.drain(..));
        Ok(())
    }

    fn open(&mut self, token: Token) -> Option<&mut Slot> {
        self.slots
            .get_mut(token)
            .and_then(Option::as_mut)
            .filter(|slot| !slot.closed)
    }

    /// Queues the send or the receive of a slot. One that cannot be queued completes with its error.
    fn submit(&mut self, token: Token, entry: Entry) {
        let Err(error) = self.push(entry) else {
            return;
        };
        let Some(slot) = self.slots.get_mut(token).and_then(Option::as_mut) else {
            return;
        };
        let completion = if entry.opcode == OP_SEND {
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

    /// Queues a read of the eventfd of the waker.
    fn arm(&mut self) -> io::Result<()> {
        let count = address(&raw const *self.count);
        self.push(Entry {
            opcode: OP_READ,
            fd: self.event.as_raw_fd(),
            addr: count,
            len: 8,
            user_data: data(0, WAKE),
            ..Entry::default()
        })?;
        self.armed = true;
        Ok(())
    }

    fn word(&self, word: *const AtomicU32) -> &AtomicU32 {
        // SAFETY: each word lies in the mapping, which lives as long as the ring. Kernel and ring access these words
        // only atomically.
        #[expect(unsafe_code, reason = "a word of the mapping of the ring")]
        unsafe {
            &*word
        }
    }

    /// Writes an entry at the tail of the submission ring. A full ring submits its entries first.
    fn push(&mut self, entry: Entry) -> io::Result<()> {
        let free =
            |ring: &Self| ring.sq_entries - ring.tail.wrapping_sub(ring.word(ring.sq_head).load(Ordering::Acquire));
        if free(self) == 0 {
            self.enter(0, None)?;
            if free(self) == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
        }
        let index = (self.tail & self.sq_mask) as usize;
        // SAFETY: the ring has `sq_entries` entries, and the kernel reads none from the tail on until the tail passes it.
        #[expect(unsafe_code, reason = "a write of the mapping of the ring")]
        unsafe {
            self.sqes.add(index).write(entry);
        }
        self.tail = self.tail.wrapping_add(1);
        self.word(self.sq_tail).store(self.tail, Ordering::Release);
        self.flight += 1;
        Ok(())
    }

    /// Submits each queued entry, waits for `min` completions or until `until`, and takes each completion.
    fn enter(&mut self, min: u32, until: Option<Instant>) -> io::Result<()> {
        let queued = self.tail.wrapping_sub(self.word(self.sq_head).load(Ordering::Acquire));
        let timespec = until.map(|until| {
            let left = until.saturating_duration_since(Instant::now());
            Timespec {
                _seconds: i64::try_from(left.as_secs()).unwrap_or(i64::MAX),
                _nanoseconds: i64::from(left.subsec_nanos()),
            }
        });
        let arguments = Arguments {
            _sigmask: 0,
            _sigmask_sz: 0,
            _min_wait_usec: 0,
            timespec: timespec.as_ref().map_or(0, |timespec| address(timespec)),
        };
        // SAFETY: `arguments` and the timespec that it names live across the call.
        #[expect(unsafe_code, reason = "a foreign call")]
        let result = checked(unsafe {
            libc::syscall(
                libc::SYS_io_uring_enter,
                self.fd.as_raw_fd(),
                queued,
                min,
                ENTER,
                &raw const arguments,
                mem::size_of::<Arguments>(),
            )
        });
        self.reap();
        match result {
            // The deadline passed, a signal came, or the kernel lacked memory for an entry for a moment.
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::ETIME | libc::EINTR | libc::EAGAIN | libc::EBUSY)
                ) =>
            {
                Ok(())
            }
            other => other.map(drop),
        }
    }

    /// Takes each completion of the completion ring.
    fn reap(&mut self) {
        loop {
            let head = self.word(self.cq_head).load(Ordering::Relaxed);
            if head == self.word(self.cq_tail).load(Ordering::Acquire) {
                return;
            }
            // SAFETY: the kernel wrote each entry before the tail, and writes none again until the head passes it.
            #[expect(unsafe_code, reason = "a read of the mapping of the ring")]
            let cqe = unsafe { self.cqes.add((head & self.cq_mask) as usize).read() };
            // The head moves before the completion runs, because a completion can submit, and a submission can reap.
            self.word(self.cq_head).store(head.wrapping_add(1), Ordering::Release);
            self.flight -= 1;
            self.complete(cqe);
        }
    }

    fn complete(&mut self, cqe: Cqe) {
        let token = usize::try_from(cqe.user_data >> 3).unwrap_or(usize::MAX);
        let result = match usize::try_from(cqe.res) {
            Ok(count) => Ok(count),
            Err(_) => Err(io::Error::from_raw_os_error(cqe.res.saturating_neg())),
        };
        match cqe.user_data & 7 {
            WAKE => {
                self.armed = false;
                if result.is_ok() {
                    self.done.push_back(Completion::Woken);
                }
            }
            CANCEL => {}
            kind => self.finish(token, kind, result),
        }
    }

    /// Ends an operation of a socket.
    fn finish(&mut self, token: Token, kind: u64, result: io::Result<usize>) {
        let Some(slot) = self.slots.get_mut(token).and_then(Option::as_mut) else {
            return;
        };
        let completion = match kind {
            CONNECT => {
                slot.address = None;
                Completion::Connected {
                    token,
                    result: result.map(drop),
                }
            }
            SEND => {
                let Some((mut buffer, sent)) = slot.send.take() else {
                    return;
                };
                match result {
                    Ok(count) if sent + count < buffer.len() && !slot.closed => {
                        // A short send goes on from where it stopped.
                        let sent = sent + count;
                        let entry = send(slot.fd.as_raw_fd(), &buffer[sent..], token);
                        slot.send = Some((buffer, sent));
                        self.submit(token, entry);
                        return;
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

/// The entry of a send of `bytes`. `MSG_WAITALL` makes the kernel send each byte before it completes, and
/// `MSG_NOSIGNAL` sends no `SIGPIPE` for a closed peer.
fn send(fd: RawFd, bytes: &[u8], token: Token) -> Entry {
    Entry {
        opcode: OP_SEND,
        fd,
        addr: address(bytes.as_ptr()),
        len: u32::try_from(bytes.len()).unwrap_or(u32::MAX),
        op_flags: (libc::MSG_WAITALL | libc::MSG_NOSIGNAL).cast_unsigned(),
        user_data: data(token, SEND),
        ..Entry::default()
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        if self.flight == 0 {
            return;
        }
        let deadline = Instant::now() + DROP_WAIT;
        let cancel = Entry {
            opcode: OP_ASYNC_CANCEL,
            fd: -1,
            op_flags: CANCEL_ANY | CANCEL_ALL,
            user_data: data(0, CANCEL),
            ..Entry::default()
        };
        let mut ended = self.push(cancel).is_ok();
        while ended && self.flight > 0 && Instant::now() < deadline {
            ended = self.enter(1, Some(deadline)).is_ok();
        }
        if self.flight > 0 {
            // An operation that did not end can still write its buffer, so each buffer stays allocated.
            Vec::leak(mem::take(&mut self.slots));
            Box::leak(mem::replace(&mut self.count, Box::new(0)));
        }
    }
}
