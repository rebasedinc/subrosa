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
    hash::Hasher,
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
