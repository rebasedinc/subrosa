//! Owned byte buffers shared by the engine and its readers.

use std::{
    alloc::{AllocError, Allocator, Global, Layout, handle_alloc_error},
    io::{self, Read},
    ops::{Deref, DerefMut},
    ptr::NonNull,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

/// One root's byte account: an aggregate ceiling over its class budgets.
///
/// Each root runs one operation, so the root account is also the operation account.
#[derive(Debug)]
pub(super) struct Account {
    bytes: usize,
    free: AtomicUsize,
    /// Free bytes that optional classes leave to required classes.
    reserve: usize,
    machine: OnceLock<Arc<super::machine::Credits>>,
}

impl Account {
    pub(super) fn new(bytes: usize, reserve: usize) -> Arc<Self> {
        Arc::new(Self {
            bytes,
            free: AtomicUsize::new(bytes),
            reserve,
            machine: OnceLock::new(),
        })
    }
}

/// One class of a root account. Admission never waits while retaining bytes.
#[derive(Clone, Debug)]
pub struct Budget(Arc<Limit>);

#[derive(Debug)]
struct Limit {
    name: &'static str,
    bytes: usize,
    free: AtomicUsize,
    /// Optional classes cannot take the account's reserve.
    optional: bool,
    account: Arc<Account>,
}

impl Budget {
    /// Binds the root before concurrent work starts. Existing retained bytes enter the machine account once.
    pub(super) fn machine(&self, credits: Arc<super::machine::Credits>) -> io::Result<()> {
        let account = &self.0.account;
        let held = account.bytes - account.free.load(Ordering::Acquire);
        if !credits.charge(held) {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "retained runtime bytes do not fit the machine budget",
            ));
        }
        if account.machine.set(Arc::clone(&credits)).is_err() {
            credits.refund(held);
            return Err(io::Error::other("the runtime already has a machine byte account"));
        }
        Ok(())
    }
    /// The budget of a process that only reads the records of one run.
    #[cfg(target_os = "linux")]
    pub(crate) fn records() -> Self {
        const BYTES: usize = 256 << 20;
        Self::class(&Account::new(BYTES, 0), BYTES, "trace", false)
    }

    /// A class with its own sublimit inside `account`.
    pub(super) fn class(account: &Arc<Account>, bytes: usize, name: &'static str, optional: bool) -> Self {
        Self(Arc::new(Limit {
            name,
            bytes,
            free: AtomicUsize::new(bytes),
            optional,
            account: Arc::clone(account),
        }))
    }

    /// Reads to EOF. A size hint never truncates growing input.
    pub(crate) fn read(&self, mut source: impl Read, size: u64) -> io::Result<Bytes> {
        let mut filling = self.filling(size)?;
        filling.fill(&mut source, usize::MAX)?;
        Ok(filling.bytes())
    }

    /// An empty read into a charged buffer of `size` bytes, the size hint of its source.
    pub(crate) fn filling(&self, size: u64) -> io::Result<Filling> {
        let size = usize::try_from(size).map_err(|_| self.exhausted())?;
        let mut data = self.vec(size)?;
        data.resize(size, 0);
        Ok(Filling { data, len: 0 })
    }

    /// Starts an encoding. The sink retains its first allocation failure.
    pub(crate) fn writer(&self, size: usize) -> io::Result<Buffer> {
        self.vec(size).map(|data| Buffer(Ok(Bytes(data))))
    }

    /// An empty vector with `capacity` charged to this budget.
    pub(crate) fn vec<T>(&self, capacity: usize) -> io::Result<Vec<T, Charge>> {
        let mut items = self.empty();
        items.try_reserve_exact(capacity).map_err(|_| self.exhausted())?;
        Ok(items)
    }

    /// An empty vector that charges each growth to this budget. It allocates nothing.
    pub(crate) fn empty<T>(&self) -> Vec<T, Charge> {
        Vec::new_in(Charge(self.clone()))
    }

    pub(crate) fn reserve(&self, bytes: usize) -> io::Result<Reservation> {
        self.acquire(bytes)?;
        Ok(Reservation {
            budget: self.clone(),
            bytes,
        })
    }

    /// Charges the class, then the account. A failed account charge refunds the class.
    fn acquire(&self, bytes: usize) -> io::Result<()> {
        let limit = &self.0;
        limit
            .free
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |free| free.checked_sub(bytes))
            .map_err(|_| self.exhausted())?;
        let keep = if limit.optional { limit.account.reserve } else { 0 };
        let account = limit
            .account
            .free
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |free| {
                free.checked_sub(bytes).filter(|left| *left >= keep)
            });
        if account.is_err() {
            limit.free.fetch_add(bytes, Ordering::Relaxed);
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                format!("runtime byte limit exceeded ({} bytes)", limit.account.bytes),
            ));
        }
        if let Some(machine) = limit.account.machine.get()
            && !machine.charge(bytes)
        {
            limit.account.free.fetch_add(bytes, Ordering::Relaxed);
            limit.free.fetch_add(bytes, Ordering::Relaxed);
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "the machine memory budget has no free byte credits",
            ));
        }
        Ok(())
    }

    fn release(&self, bytes: usize) {
        if let Some(machine) = self.0.account.machine.get() {
            machine.refund(bytes);
        }
        self.0.free.fetch_add(bytes, Ordering::Relaxed);
        self.0.account.free.fetch_add(bytes, Ordering::Relaxed);
    }

    fn exhausted(&self) -> io::Error {
        if self.0.account.machine.get().is_some() {
            return io::Error::new(
                io::ErrorKind::OutOfMemory,
                format!(
                    "cannot admit {} buffer storage (class limit {} bytes)",
                    self.0.name, self.0.bytes
                ),
            );
        }
        io::Error::new(
            io::ErrorKind::OutOfMemory,
            format!("{} buffer limit exceeded ({} bytes)", self.0.name, self.0.bytes),
        )
    }
}

/// The bytes of a read to the end of its source. A read can stop past a bound and go on later, also on another thread,
/// from the same source into the same charged buffer.
#[derive(Debug)]
pub(crate) struct Filling {
    data: Vec<u8, Charge>,
    len: usize,
}

impl Filling {
    /// Reads from `source` until its end, or until it holds more than `bound` bytes. True at the end. A size hint never
    /// truncates growing input.
    pub(crate) fn fill(&mut self, source: &mut impl Read, bound: usize) -> io::Result<bool> {
        let Self { data, len } = self;
        while *len <= bound {
            if *len == data.len() {
                let mut next = [0];
                if read(source, &mut next)? == 0 {
                    return Ok(true);
                }
                Charge::grow(data, 1)?;
                data.push(next[0]);
                *len += 1;
                data.resize(data.capacity(), 0);
            } else {
                let read = read(source, &mut data[*len..])?;
                if read == 0 {
                    return Ok(true);
                }
                *len += read;
            }
        }
        Ok(false)
    }

    pub(crate) fn bytes(mut self) -> Bytes {
        self.data.truncate(self.len);
        Bytes(self.data)
    }
}

/// Retries interrupted reads without changing the buffer or its charge.
fn read(source: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match source.read(buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// Allocates through `Global` and charges each block to one budget until the block is freed.
///
/// The default growth allocates the replacement before it frees the old block, so both stay charged.
/// A failed growth keeps the old block and its charge. An error always means an exhausted budget.
/// A host allocation failure aborts, as it does in std.
#[derive(Clone, Debug)]
pub(crate) struct Charge(Budget);

impl Charge {
    pub(crate) fn grow<T>(items: &mut Vec<T, Self>, additional: usize) -> io::Result<()> {
        items
            .try_reserve(additional)
            .map_err(|_| items.allocator().0.exhausted())
    }

    /// Reserves the least capacity for `additional` more items under its budget, with no room for later growth.
    pub(crate) fn grow_exact<T>(items: &mut Vec<T, Self>, additional: usize) -> io::Result<()> {
        items
            .try_reserve_exact(additional)
            .map_err(|_| items.allocator().0.exhausted())
    }
}

// SAFETY: both methods pass the block and layout unchanged to `Global`, which meets the allocator contract.
// The default `grow` and `shrink` use only these two methods. The charge changes only the budget's counter.
#[expect(unsafe_code, reason = "the allocator trait is unsafe to implement")]
unsafe impl Allocator for Charge {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.0.acquire(layout.size()).map_err(|_| AllocError)?;
        Ok(Global.allocate(layout).unwrap_or_else(|_| handle_alloc_error(layout)))
    }

    unsafe fn deallocate(&self, block: NonNull<u8>, layout: Layout) {
        // SAFETY: the caller gives a live block of this allocator, with its layout. `Global` allocated it.
        unsafe { Global.deallocate(block, layout) };
        self.0.release(layout.size());
    }
}

/// Owned contents. Sharing the buffer does not copy its bytes or its charge.
#[derive(Debug)]
pub struct Bytes(Vec<u8, Charge>);

impl Bytes {
    /// Appends `bytes`. Only growth past the capacity charges the budget, so a sized buffer never does.
    #[inline]
    fn extend(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.0.capacity() - self.0.len() < bytes.len() {
            Charge::grow(&mut self.0, bytes.len())?;
        }
        self.0.extend_from_slice(bytes);
        Ok(())
    }
}

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

/// A bounded encoding sink. A failed encoding releases its incomplete buffer.
#[derive(Debug)]
pub(crate) struct Buffer(io::Result<Bytes>);

impl Buffer {
    pub(crate) fn finish(self) -> io::Result<Bytes> {
        self.0
    }

    /// Appends `bytes` past the capacity, or keeps the first failure.
    #[cold]
    #[inline(never)]
    fn grow(&mut self, bytes: &[u8]) {
        if let Ok(buffer) = &mut self.0
            && let Err(error) = buffer.extend(bytes)
        {
            self.0 = Err(error);
        }
    }
}

impl crate::digest::Sink for Buffer {
    /// Appends inline while the capacity holds `bytes`, so a sized buffer never leaves this path.
    #[inline]
    fn put(&mut self, bytes: &[u8]) {
        match &mut self.0 {
            Ok(Bytes(data)) if data.capacity() - data.len() >= bytes.len() => data.extend_from_slice(bytes),
            _ => self.grow(bytes),
        }
    }

    #[inline]
    fn byte(&mut self, byte: u8) {
        match &mut self.0 {
            Ok(Bytes(data)) if data.len() < data.capacity() => data.push(byte),
            _ => self.grow(&[byte]),
        }
    }
}

impl Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl DerefMut for Bytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

/// Capacity held until its owner releases the allocation.
#[derive(Debug)]
pub(crate) struct Reservation {
    budget: Budget,
    bytes: usize,
}

impl Reservation {
    /// Admits additional storage before its allocation.
    pub(crate) fn grow(&mut self, bytes: usize) -> io::Result<()> {
        self.budget.acquire(bytes)?;
        self.bytes += bytes;
        Ok(())
    }

    /// Sets the charge after storage reaches its retained size.
    pub(crate) fn resize(&mut self, bytes: usize) -> io::Result<()> {
        if bytes > self.bytes {
            self.grow(bytes - self.bytes)
        } else {
            self.release(self.bytes - bytes);
            Ok(())
        }
    }

    /// Releases storage after its allocation drops.
    pub(crate) fn release(&mut self, bytes: usize) {
        self.bytes -= bytes;
        self.budget.release(bytes);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}
