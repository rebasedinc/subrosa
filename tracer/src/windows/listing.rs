//! The digest of each complete directory query ([`Call::Listing`]). The entries that the query returned are its input:
//! a search name such as `<.dll`, which `FindFirstFileW` makes of `*.dll`, selects some of them, and the name `*` each
//! one. An entry that came and went at another time is no input. The first call of a query names the directory and
//! the search name. Each call hashes the returned entries with [`listed_entry`]. The call
//! that ends the query records the digest, and the validator repeats the query after the run. A program can stop a
//! query early: it closes the handle before the query ends, as the loader of the CLR does in a directory of native
//! images. Such a query records the digest of the entries that it returned, at its path with `|` and their count. The
//! validator then takes that many entries, because the program saw no later one. A query that ends in another way
//! records no digest, and its listing (`L`) keys each entry of the directory by its times.

use super::{PATH, Text, text};
use crate::{
    blake3::{CHUNK_END, CHUNK_START, IV, PARENT, ROOT, compress},
    metadata::{Call, LISTING_ENTRIES, Validation, listed_entry},
    record,
};
use core::{
    cell::UnsafeCell,
    sync::atomic::{
        AtomicBool, AtomicUsize,
        Ordering::{AcqRel, Acquire, Relaxed, Release},
    },
};

/// A query that has not ended: its handle, or 0, and its state, which one thread at a time holds (`busy`).
struct Slot {
    handle: AtomicUsize,
    busy: AtomicBool,
    query: UnsafeCell<Query>,
}

// SAFETY: a thread reads or writes `query` only while it holds `busy`.
unsafe impl Sync for Slot {}

/// The queries that can be in progress at once. A query that finds no free slot records no digest.
static SLOTS: [Slot; 8] = [const {
    Slot {
        handle: AtomicUsize::new(0),
        busy: AtomicBool::new(false),
        query: UnsafeCell::new(Query {
            path: Text::new(),
            hash: Hasher::new(),
            entries: 0,
            started: false,
            later: false,
        }),
    }
}; 8];

/// A query: the path of its record (the directory, `/`, and the search name), the hash of its entries, their count,
/// whether a call of the query returned, and whether code that the image loaded after its start made a call of it.
pub(super) struct Query {
    path: Text<PATH>,
    hash: Hasher,
    entries: u32,
    started: bool,
    later: bool,
}

/// Starts the digest of the query on `handle`, whose first call names the directory `dir` and the search name `name`.
pub(super) fn begin(handle: usize, dir: &[u8], name: &[u16]) {
    close(handle);
    for slot in &SLOTS {
        if slot.busy.swap(true, Acquire) {
            continue;
        }
        if slot.handle.compare_exchange(0, handle, AcqRel, Relaxed).is_ok() {
            // SAFETY: this thread holds `busy`.
            let query = unsafe { &mut *slot.query.get() };
            query.path.truncate(0);
            query.hash = Hasher::new();
            (query.entries, query.started, query.later) = (0, false, false);
            let named = query.path.push(dir) && query.path.push(b"/") && text(&mut query.path, name);
            if !named {
                slot.handle.store(0, Release);
            }
            slot.busy.store(false, Release);
            return;
        }
        slot.busy.store(false, Release);
    }
}

/// Gives the page visitor the active digest for a successful sequential query.
/// The visitor also records metadata when the query has no digest.
pub(super) fn reply(
    handle: usize,
    status: u32,
    flags: u32,
    later: bool,
    page: impl FnOnce(Option<&mut Query>) -> bool,
) {
    let Some(slot) = SLOTS.iter().find(|slot| slot.handle.load(Acquire) == handle) else {
        page(None);
        return;
    };
    if slot.busy.swap(true, Acquire) {
        // Another thread can receive entries on the same handle.
        forget(handle);
        page(None);
        return;
    }
    if slot.handle.load(Acquire) != handle {
        slot.busy.store(false, Release);
        page(None);
        return;
    }
    // SAFETY: this thread holds `busy`.
    let query = unsafe { &mut *slot.query.get() };
    // Only the first call can restart the scan. Each other flag can change which entries the query returns.
    let plain = flags & !3 == 0 && (!query.started || flags & 1 == 0);
    let sequential = status == 0 && plain;
    let ended = plain && (status == 0xc000_000f || (query.started && status == 0x8000_0006));
    let complete = page(sequential.then_some(&mut *query));
    query.started = true;
    query.later |= later;
    if slot.handle.load(Acquire) == handle {
        if ended {
            record::reply(
                Call::Listing,
                (Validation::Repeat, query.later),
                &query.hash.finish(),
                query.path.event(),
            );
        } else if !sequential || !complete {
            query.prefix();
        }
    }
    // No other thread claims the slot while this thread holds `busy`.
    if !sequential || !complete {
        slot.handle.store(0, Release);
    }
    slot.busy.store(false, Release);
}

/// Ends the query on `handle`, which a call is about to close. A query that returned entries, and that its program
/// did not end, records the digest of those entries at its path with `|` and their count. A second thread in the
/// query ends it with no record.
pub(super) fn close(handle: usize) {
    let Some(slot) = SLOTS.iter().find(|slot| slot.handle.load(Acquire) == handle) else {
        return;
    };
    if slot.busy.swap(true, Acquire) {
        forget(handle);
        return;
    }
    // SAFETY: this thread holds `busy`.
    let query = unsafe { &mut *slot.query.get() };
    if slot.handle.load(Acquire) == handle {
        query.prefix();
    }
    // No other thread claims the slot while this thread holds `busy`.
    slot.handle.store(0, Release);
    slot.busy.store(false, Release);
}

/// Ends the query on `handle`, which failed, or which another thread also holds, with no record.
pub(super) fn forget(handle: usize) {
    // One slot at most holds the handle.
    if (SLOTS.iter()).any(|slot| slot.handle.compare_exchange(handle, 0, AcqRel, Relaxed).is_ok()) {
        // Concurrent or interrupted calls cannot certify the order of the entries.
        record::unverified(true);
    }
}

impl Query {
    /// Records the entries observed before an early close or a change of query.
    fn prefix(&mut self) {
        if self.entries == 0 {
            return;
        }
        if self.path.push(b"|") && self.path.number(u64::from(self.entries)) {
            record::reply(
                Call::Listing,
                (Validation::Repeat, self.later),
                &self.hash.finish(),
                self.path.event(),
            );
        } else {
            record::unverified(self.later);
        }
    }

    /// Adds the name and kind in enumeration order. A query beyond the entry limit loses its digest.
    pub(super) fn add(&mut self, name: &[u8], attributes: u32, out: &mut [u8; 513]) -> bool {
        let Some(bytes) = listed_entry(name, attributes, out) else {
            return false;
        };
        if self.entries == LISTING_ENTRIES {
            return false;
        }
        self.hash.update(bytes);
        self.entries += 1;
        true
    }
}

/// Publishes prefixes from open directory handles when the image exits.
pub(super) fn finish() {
    for slot in &SLOTS {
        let handle = slot.handle.load(Acquire);
        if handle != 0 {
            close(handle);
        }
    }
}

/// The BLAKE3 hash of a stream of bytes, as rscrypto gives it: chunks of 1024 bytes, the leaves of a binary tree whose
/// each node is one compression ([`compress`]).
struct Hasher {
    /// The chaining value of the current chunk, the blocks of the chunk that a compression took, and its counter.
    chunk: [u32; 8],
    blocks: u32,
    counter: u64,
    /// The next block, and the bytes of it that hold input. A full block waits for more input: the last block of the
    /// input takes other flags.
    block: [u8; 64],
    len: usize,
    /// The chaining value of each complete subtree on the left of the current chunk, one for each bit of `counter`.
    stack: [[u32; 8]; 54],
    depth: usize,
}

impl Hasher {
    const fn new() -> Self {
        Self {
            chunk: IV,
            blocks: 0,
            counter: 0,
            block: [0; 64],
            len: 0,
            stack: [[0; 8]; 54],
            depth: 0,
        }
    }

    /// The flag of the first block of a chunk.
    const fn start(&self) -> u32 {
        if self.blocks == 0 { CHUNK_START } else { 0 }
    }

    fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            if self.len == 64 {
                // The 16th block ends its chunk of 1024 bytes.
                let end = if self.blocks == 15 { CHUNK_END } else { 0 };
                let value = chaining(compress(&self.chunk, &self.block, self.counter, 64, self.start() | end));
                if end == 0 {
                    (self.chunk, self.blocks) = (value, self.blocks + 1);
                } else {
                    self.merge(value);
                }
                self.len = 0;
            }
            let take = (64 - self.len).min(input.len());
            self.block[self.len..self.len + take].copy_from_slice(&input[..take]);
            self.len += take;
            input = &input[take..];
        }
    }

    /// Adds the chaining value `value` of the complete current chunk. Each pair of complete subtrees of equal size
    /// becomes their parent, as the bits of the count of chunks carry.
    fn merge(&mut self, mut value: [u32; 8]) {
        self.counter += 1;
        let mut total = self.counter;
        while total & 1 == 0 {
            self.depth -= 1;
            value = chaining(compress(&IV, &node(&self.stack[self.depth], &value), 0, 64, PARENT));
            total >>= 1;
        }
        self.stack[self.depth] = value;
        self.depth += 1;
        (self.chunk, self.blocks) = (IV, 0);
    }

    /// The digest: the root of the tree, whose right edge holds the current chunk.
    #[expect(clippy::cast_possible_truncation, reason = "a block holds at most 64 bytes")]
    fn finish(&self) -> [u8; 32] {
        let mut block = [0; 64];
        block[..self.len].copy_from_slice(&self.block[..self.len]);
        let (mut value, mut counter, mut len, mut flags) =
            (self.chunk, self.counter, self.len as u32, self.start() | CHUNK_END);
        for left in self.stack[..self.depth].iter().rev() {
            let right = chaining(compress(&value, &block, counter, len, flags));
            block = node(left, &right);
            (value, counter, len, flags) = (IV, 0, 64, PARENT);
        }
        let words = compress(&value, &block, 0, len, flags | ROOT);
        let mut digest = [0; 32];
        for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *bytes = word.to_le_bytes();
        }
        digest
    }
}

/// The chaining value of a compression: its first eight words.
const fn chaining(words: [u32; 16]) -> [u32; 8] {
    let [a, b, c, d, e, f, g, h, ..] = words;
    [a, b, c, d, e, f, g, h]
}

/// The block of a parent node: the chaining values of its two children, little-endian.
fn node(left: &[u32; 8], right: &[u32; 8]) -> [u8; 64] {
    let mut block = [0; 64];
    for (bytes, word) in block.as_chunks_mut::<4>().0.iter_mut().zip(left.iter().chain(right)) {
        *bytes = word.to_le_bytes();
    }
    block
}
