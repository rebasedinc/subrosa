//! Retained byte credits and process memory reservations in one native shared mapping.

use std::{
    fs::File,
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::{format::admission, sys::rt::MOST_TOKENS};

use super::{CLIENTS, QUANTUM, Resource, host};
use admission::Limit;

const ROW: usize = 64;
const HEADER: usize = admission::LEDGER_HEADER;
const COUNTERS: usize = HEADER + (CLIENTS + MOST_TOKENS) * ROW;
// Two controller records fit in each credit row. Additional Linux ancestors occupy sparse file pages.
// A component needs at least one name byte and one slash in the path opened under /sys/fs/cgroup.
#[cfg(target_os = "linux")]
const LEVELS: usize = libc::PATH_MAX as usize / 2;
#[cfg(not(target_os = "linux"))]
const LEVELS: usize = 2;
const BYTES: usize = COUNTERS + CLIENTS * (LEVELS - 2) * 16;

/// One user and boot's ledger. The service writes the estimate and the holder of each slot row. The root that holds a
/// slot writes the footprint that it observes for its grant ([`Credits::observe`]).
#[derive(Debug)]
pub(super) struct Bank {
    mapping: host::Mapping,
}

impl Bank {
    /// Initializes a ledger before the service listens. Changed limits reset counters only with no live native lease.
    pub(super) fn initialize(file: File, cores: usize, memory: u64, idle: bool) -> io::Result<Arc<Self>> {
        if file.metadata()?.len() == 0 {
            file.set_len(u64::try_from(BYTES).map_err(io::Error::other)?)?;
        }
        let mapping = host::Mapping::open(file, BYTES)?;
        let bank = Self { mapping };
        let changed =
            bank.at(8).load(Ordering::Acquire) != memory || bank.at(16).load(Ordering::Acquire) != cores as u64;
        if bank.at(0).load(Ordering::Acquire) == 0 || idle && changed {
            for offset in (HEADER..COUNTERS).step_by(8) {
                bank.at(offset).store(0, Ordering::SeqCst);
            }
            bank.at(24).store(0, Ordering::Relaxed);
            bank.at(32).store(0, Ordering::Relaxed);
            bank.at(8).store(memory, Ordering::Relaxed);
            bank.at(16)
                .store(u64::try_from(cores).map_err(io::Error::other)?, Ordering::Relaxed);
            bank.at(0).store(admission::LEDGER_MAGIC, Ordering::Release);
        }
        let header = bank.header()?;
        if !idle && (usize::from(header.cores) > cores || header.memory > memory) {
            return Err(io::Error::other(
                "live machine leases retain limits above this host's current capacity",
            ));
        }
        Ok(Arc::new(bank))
    }

    pub(super) fn open(file: File) -> io::Result<Arc<Self>> {
        let mapping = host::Mapping::open(file, BYTES)?;
        let bank = Self { mapping };
        bank.header()?;
        Ok(Arc::new(bank))
    }

    pub(super) fn header(&self) -> io::Result<admission::Ledger> {
        let mut bytes = [0; HEADER];
        for (index, chunk) in bytes.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            chunk.copy_from_slice(&self.at(index * 8).load(Ordering::Acquire).to_le_bytes());
        }
        admission::ledger(&bytes)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the machine ledger header is invalid"))
    }

    fn at(&self, offset: usize) -> &AtomicU64 {
        assert!(
            offset < BYTES && offset.is_multiple_of(8),
            "a counter has an aligned ledger offset"
        );
        // SAFETY: native mappings are page-aligned and have BYTES bytes. Each offset names one aligned atomic word.
        // Initialization and every later reader use only atomic access. The returned reference borrows the mapping.
        #[expect(unsafe_code, reason = "aligned shared admission counters")]
        unsafe {
            AtomicU64::from_ptr(self.mapping.address().as_ptr().add(offset).cast())
        }
    }

    /// The service allocates the lowest free row. Readers visit only rows the service has published.
    fn slots(&self) -> std::ops::Range<usize> {
        let rows = self.at(24).load(Ordering::SeqCst);
        0..usize::try_from(rows.min(MOST_TOKENS as u64)).expect("a bounded row fits usize")
    }

    /// A root publishes its row before its first charge ([`Self::register`]). The service has the last row.
    fn roots(&self) -> impl Iterator<Item = usize> {
        let rows = self.at(32).load(Ordering::SeqCst).min(CLIENTS as u64 - 1);
        (0..usize::try_from(rows).expect("a bounded row fits usize")).chain([CLIENTS - 1])
    }

    fn root(&self, row: usize, word: usize) -> &AtomicU64 {
        assert!(row < CLIENTS && word < 8, "a registered root has one credit row");
        self.at(HEADER + row * ROW + word * 8)
    }

    fn slot(&self, slot: usize) -> &AtomicU64 {
        assert!(slot < MOST_TOKENS, "a native grant names an existing lease row");
        self.at(HEADER + (CLIENTS + slot) * ROW)
    }

    /// The root row that holds `slot`, plus one, or 0 for no named holder. A service before this word writes 0.
    fn holder(&self, slot: usize) -> &AtomicU64 {
        assert!(slot < MOST_TOKENS, "a native grant names an existing lease row");
        self.at(HEADER + (CLIENTS + slot) * ROW + 8)
    }

    /// The footprint that the holder of `slot` observed for its grant.
    fn observed(&self, slot: usize) -> &AtomicU64 {
        assert!(slot < MOST_TOKENS, "a native grant names an existing lease row");
        self.at(HEADER + (CLIENTS + slot) * ROW + 16)
    }

    /// Byte 24 identifies the resource while the native lock lives, including after service takeover.
    pub(super) fn resource(&self, slot: usize) -> io::Result<Resource> {
        match self.at(HEADER + (CLIENTS + slot) * ROW + 24).load(Ordering::Acquire) {
            0 => Ok(Resource::Cpu),
            1 => Ok(Resource::TestMemory),
            2 => Ok(Resource::Exclusive),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid resource in a machine lease",
            )),
        }
    }

    /// The bytes that the grant of `slot` holds: its estimate, or its observed footprint when that is more. So the
    /// ledger follows a run that grows past its estimate, and an estimate needs no margin for the heaviest unit.
    fn granted(&self, slot: usize) -> u64 {
        let estimate = self.slot(slot).load(Ordering::SeqCst);
        estimate.max(self.observed(slot).load(Ordering::SeqCst))
    }

    /// Published credits include a provisional increase until that increase commits or rolls back.
    fn reserved(&self) -> u64 {
        let roots = self.roots().map(|row| self.root(row, 0).load(Ordering::SeqCst));
        let slots = self.slots().map(|slot| self.granted(slot));
        roots.chain(slots).fold(0, u64::saturating_add)
    }

    /// The ceiling of the host, which the service takes.
    pub(super) fn ceiling(&self) -> u64 {
        self.at(8).load(Ordering::Acquire)
    }

    /// The offset of a controller record. Each record holds two little-endian u64 words, identity then ceiling.
    fn controller(row: usize, level: usize) -> usize {
        assert!(
            row < CLIENTS && level < LEVELS,
            "a controller fits the registered hierarchy"
        );
        if level < 2 {
            HEADER + row * ROW + 32 + level * 16
        } else {
            COUNTERS + (row * (LEVELS - 2) + level - 2) * 16
        }
    }

    /// Publishes the complete chain before a client takes its first credit or requests a slot.
    fn register(&self, row: usize, limits: &[Limit]) -> io::Result<()> {
        if limits.len() > LEVELS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the controller chain exceeds the ledger row",
            ));
        }
        if row < CLIENTS - 1 {
            self.at(32).fetch_max(row as u64 + 1, Ordering::SeqCst);
        }
        for (level, limit) in limits.iter().enumerate() {
            let at = Self::controller(row, level);
            self.at(at).store(limit.id, Ordering::SeqCst);
            self.at(at + 8).store(limit.bytes, Ordering::SeqCst);
        }
        self.root(row, 3).store(limits.len() as u64, Ordering::SeqCst);
        Ok(())
    }

    pub(super) fn limits(&self, row: usize) -> io::Result<impl ExactSizeIterator<Item = Limit> + Clone + '_> {
        let count = self.root(row, 3).load(Ordering::SeqCst);
        let count = usize::try_from(count).ok().filter(|&n| n <= LEVELS).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid controller count in the machine ledger",
            )
        })?;
        Ok((0..count).map(move |level| {
            let at = Self::controller(row, level);
            Limit {
                id: self.at(at).load(Ordering::SeqCst),
                bytes: self.at(at + 8).load(Ordering::SeqCst),
            }
        }))
    }

    /// The total host charge and the charge under each live controller. Each root counts once in each ancestor.
    fn usage(&self) -> io::Result<(u64, Vec<(Limit, u64)>)> {
        let mut total = 0u64;
        let mut slots = std::collections::BTreeMap::<u64, u64>::new();
        for slot in self.slots() {
            let bytes = self.granted(slot);
            total = total.saturating_add(bytes);
            if bytes > 0 {
                let held = slots.entry(self.holder(slot).load(Ordering::SeqCst)).or_default();
                *held = held.saturating_add(bytes);
            }
        }
        let unnamed = slots.remove(&0).unwrap_or(0);
        let mut limits = std::collections::BTreeMap::new();
        for row in self.roots() {
            let credits = self.root(row, 0).load(Ordering::SeqCst);
            total = total.saturating_add(credits);
            let chain = self.limits(row)?;
            if chain.len() == 0 {
                continue;
            }
            let held = credits.saturating_add(slots.get(&(row as u64 + 1)).copied().unwrap_or(0));
            for limit in chain {
                let key = (limit.id, if limit.id == 0 { limit.bytes } else { 0 });
                let (scope, bytes) = limits.entry(key).or_insert((limit, 0u64));
                scope.bytes = scope.bytes.min(limit.bytes);
                *bytes = bytes.saturating_add(held);
            }
        }
        let mut unidentified = unnamed;
        let held = limits
            .into_values()
            .map(|(limit, bytes)| {
                let held = if limit.id == 0 {
                    unidentified = unidentified.saturating_add(bytes);
                    unidentified
                } else {
                    unnamed.saturating_add(bytes)
                };
                (limit, held)
            })
            .collect();
        Ok((total, held))
    }

    /// The free bytes under the host ceiling and each live controller.
    pub(super) fn free(&self) -> io::Result<(u64, Vec<(Limit, u64)>)> {
        let (total, held) = self.usage()?;
        let limits = held
            .into_iter()
            .map(|(scope, used)| (scope, scope.bytes.saturating_sub(used)))
            .collect();
        Ok((self.ceiling().saturating_sub(total), limits))
    }

    /// Whether the host and each controller of this root admit the published charges.
    fn fits(&self, row: Option<usize>) -> io::Result<bool> {
        let limits = row.map(|row| self.limits(row)).transpose()?;
        let Some(limits) = limits.filter(|chain| chain.len() > 0) else {
            return Ok(self.reserved() <= self.ceiling());
        };
        let (total, held) = self.usage()?;
        Ok(total <= self.ceiling()
            && held
                .into_iter()
                .all(|(scope, bytes)| bytes <= scope.bytes || !limits.clone().any(|limit| scope.covers(limit))))
    }

    /// A proposed charge commits only if the host and each controller of this root have room.
    fn reserve(&self, counter: &AtomicU64, bytes: u64, row: Option<usize>) -> bool {
        if bytes == 0 {
            return true;
        }
        if counter
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |held| held.checked_add(bytes))
            .is_err()
        {
            return false;
        }
        // An invalid record authorizes no credit. The service reports the error when it reads the ledger.
        let fits = self.fits(row).unwrap_or(false);
        if !fits {
            counter.fetch_sub(bytes, Ordering::SeqCst);
        }
        fits
    }

    /// The driver calls this before it sends a grant, after it names the holder of `slot` ([`Self::hold`]), so the grant
    /// counts under the limit of that root. A client never writes the estimate of a slot.
    pub(super) fn take(&self, slot: usize, bytes: u64) -> bool {
        let row = (self.holder(slot).load(Ordering::SeqCst).checked_sub(1))
            .and_then(|row| usize::try_from(row).ok())
            .filter(|&row| row < CLIENTS);
        self.reserve(self.slot(slot), bytes, row)
    }

    /// Names the root row `row` as the holder of `slot` while its grant runs, for a command that waits (SR5029).
    pub(super) fn hold(&self, slot: usize, row: Option<usize>, resource: Resource) {
        self.at(24).fetch_max(slot as u64 + 1, Ordering::SeqCst);
        self.at(HEADER + (CLIENTS + slot) * ROW + 24)
            .store(resource as u64, Ordering::Release);
        self.holder(slot)
            .store(row.map_or(0, |row| row as u64 + 1), Ordering::SeqCst);
    }

    /// The service clears a slot only after its current grant ends and its native lock releases.
    pub(super) fn release(&self, slot: usize) {
        self.holder(slot).store(0, Ordering::SeqCst);
        self.slot(slot).store(0, Ordering::SeqCst);
        self.observed(slot).store(0, Ordering::SeqCst);
    }

    /// Each holder reports its machine CPU slots and the sum of its native memory grants and runtime credits.
    pub(super) fn holders(&self) -> io::Result<Vec<(usize, u16, u64)>> {
        let mut holders: Vec<(usize, u16, u64)> = Vec::new();
        for slot in self.slots() {
            let Some(row) = (self.holder(slot).load(Ordering::SeqCst).checked_sub(1))
                .and_then(|row| usize::try_from(row).ok())
                .filter(|&row| row < CLIENTS)
            else {
                continue;
            };
            let memory = self.granted(slot);
            let cpu = u16::from(self.resource(slot)? != Resource::TestMemory);
            match holders.iter_mut().find(|(held, ..)| *held == row) {
                Some((_, slots, bytes)) => (*slots, *bytes) = (*slots + cpu, bytes.saturating_add(memory)),
                None => holders.push((
                    row,
                    cpu,
                    memory.saturating_add(self.root(row, 0).load(Ordering::SeqCst)),
                )),
            }
        }
        Ok(holders)
    }

    /// A root row is reclaimed only after its native lifetime lock releases.
    pub(super) fn reclaim(&self, row: usize) {
        // Native custody can outlive the client. Charge those trees to every controller until their locks release.
        let owner = row as u64 + 1;
        for slot in self.slots() {
            let holder = self.holder(slot);
            if holder.load(Ordering::Acquire) == owner {
                holder.update(Ordering::SeqCst, Ordering::Acquire, |current| {
                    if current == owner { 0 } else { current }
                });
            }
        }
        for word in 0..4 {
            self.root(row, word).store(0, Ordering::SeqCst);
        }
    }
}

/// One root's confirmed free credits. A proposed shared credit is never visible in this local pool.
#[derive(Debug)]
pub(in crate::sys::rt) struct Credits {
    bank: Arc<Bank>,
    row: usize,
    free: AtomicU64,
    wake: host::Wake,
    /// The native lease and its lifetime connection remain until the final allocation owner ends.
    _lease: crate::sys::fs::Lock,
    _lifetime: Option<host::Stream>,
}

impl Credits {
    pub(super) fn new(
        bank: Arc<Bank>,
        row: usize,
        lease: crate::sys::fs::Lock,
        lifetime: Option<host::Stream>,
        wake: host::Wake,
        limits: &[Limit],
    ) -> io::Result<Self> {
        bank.register(row, limits)?;
        Ok(Self {
            bank,
            row,
            free: AtomicU64::new(0),
            wake,
            _lease: lease,
            _lifetime: lifetime,
        })
    }

    /// Charges bytes with no capacity wait. A failed proposal refunds its whole quantum.
    pub(in crate::sys::rt) fn charge(&self, bytes: usize) -> bool {
        let bytes = u64::try_from(bytes).expect("supported hosts have at most 64-bit byte counts");
        loop {
            if self
                .free
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |free| free.checked_sub(bytes))
                .is_ok()
            {
                self.bank.root(self.row, 2).fetch_add(bytes, Ordering::SeqCst);
                return true;
            }
            let quantum = bytes.div_ceil(QUANTUM).max(1).saturating_mul(QUANTUM);
            if !(self.bank).reserve(self.bank.root(self.row, 0), quantum, Some(self.row)) {
                return false;
            }
            self.bank.root(self.row, 1).fetch_add(quantum, Ordering::SeqCst);
            self.free.fetch_add(quantum, Ordering::SeqCst);
        }
    }

    /// Raises the footprint of the grant of `slot`, which this root holds, to `bytes`. The service counts the grant
    /// by it once it passes the estimate, and clears it when the grant returns.
    pub(super) fn observe(&self, slot: usize, bytes: u64) {
        self.bank.observed(slot).fetch_max(bytes, Ordering::SeqCst);
    }

    pub(in crate::sys::rt) fn refund(&self, bytes: usize) {
        let bytes = u64::try_from(bytes).expect("supported hosts have at most 64-bit byte counts");
        self.bank.root(self.row, 2).fetch_sub(bytes, Ordering::SeqCst);
        self.free.fetch_add(bytes, Ordering::SeqCst);
        while self
            .free
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |free| free.checked_sub(QUANTUM))
            .is_ok()
        {
            self.bank.root(self.row, 1).fetch_sub(QUANTUM, Ordering::SeqCst);
            self.bank.root(self.row, 0).fetch_sub(QUANTUM, Ordering::SeqCst);
            self.wake.post();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::rt::{Account, Budget};
    use std::sync::{Barrier, atomic::AtomicUsize};

    /// Two sibling cgroups with a 2 GiB limit each can reserve 1100 MiB each on an 8 GiB host.
    /// Another 900 MiB fits one sibling but exceeds their shared 3 GiB parent.
    #[test]
    fn two_sibling_memory_limits_of_equal_size_have_separate_budgets() {
        let scratch = crate::scratch::Scratch::new("machine-siblings").unwrap();
        let ledger = File::create_new(scratch.join("ledger")).unwrap();
        let bank = Bank::initialize(ledger, 2, 8 << 30, true).unwrap();
        let wake = host::Namespace::open().unwrap().wake().unwrap();
        let roots = [0, 1].map(|row| {
            let lease = File::create_new(scratch.join(format!("root-{row}"))).unwrap();
            crate::sys::fs::try_lock(&lease).unwrap();
            Credits::new(
                Arc::clone(&bank),
                row,
                lease.into(),
                None,
                wake.clone(),
                &[
                    Limit {
                        id: row as u64 + 1,
                        bytes: 2 << 30,
                    },
                    // Linux also tests the shared parent in the sparse part of the row.
                    #[cfg(target_os = "linux")]
                    Limit {
                        id: row as u64 + 4,
                        bytes: 2500 << 20,
                    },
                    Limit { id: 3, bytes: 3 << 30 },
                ],
            )
            .unwrap()
        });
        bank.hold(0, Some(0), Resource::Cpu);
        bank.hold(1, Some(1), Resource::Cpu);
        assert!(bank.take(0, 1100 << 20));
        assert!(
            bank.take(1, 1100 << 20),
            "the first sibling consumed the second sibling's allowance"
        );
        assert!(
            !roots[0].charge(900 << 20),
            "both siblings count against their 3 GiB parent"
        );
    }

    /// Contract: native mappings share one ceiling for CPU estimates and retained payload credits.
    /// Concurrent credit proposals can refuse work but cannot exceed that ceiling. Refunds return the exact quanta.
    /// Catches local-only counters, provisional credits used before commit, and lost rollback or refund.
    /// Oracle: two 8 MiB quanta, with one held before eight simultaneous proposals.
    #[test]
    fn retained_bytes_and_cpu_estimates_share_one_native_ceiling() {
        let scratch = crate::scratch::Scratch::new("machine-bytes").unwrap();
        let path = scratch.join("ledger");
        let file = || {
            File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .unwrap()
        };
        let bank = Bank::initialize(file(), 1, 2 * QUANTUM, true).unwrap();
        let mapped = Bank::open(file()).unwrap();
        let wake = host::Namespace::open().unwrap().wake().unwrap();
        let mut budgets = Vec::new();
        for row in 0..9 {
            let lease = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(scratch.join(format!("root-{row}")))
                .unwrap();
            crate::sys::fs::try_lock(&lease).unwrap();
            let credits =
                Arc::new(Credits::new(Arc::clone(&mapped), row, lease.into(), None, wake.clone(), &[]).unwrap());
            let budget = Budget::class(
                &Account::new(32 * usize::try_from(QUANTUM).unwrap(), 0),
                32 * usize::try_from(QUANTUM).unwrap(),
                "test",
                false,
            );
            budget.machine(credits).unwrap();
            budgets.push(budget);
        }
        let first = budgets[0].reserve(usize::try_from(QUANTUM).unwrap()).unwrap();
        let entered = Barrier::new(9);
        let release = Barrier::new(9);
        let accepted = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for budget in &budgets[1..] {
                scope.spawn(|| {
                    let held = budget.reserve(usize::try_from(QUANTUM).unwrap());
                    match &held {
                        Ok(_) => {
                            accepted.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(error) => assert_eq!(error.kind(), io::ErrorKind::OutOfMemory),
                    }
                    entered.wait();
                    release.wait();
                    drop(held);
                });
            }
            entered.wait();
            let accepted = accepted.load(Ordering::SeqCst);
            let free = bank.free().unwrap().0;
            release.wait();
            assert!(accepted <= 1, "{accepted} proposals exceed one free quantum");
            assert_eq!(free, QUANTUM * (1 - accepted as u64));
        });
        assert_eq!(bank.free().unwrap().0, QUANTUM);
        bank.hold(0, None, Resource::Cpu);
        assert!(bank.take(0, QUANTUM));
        assert_eq!(budgets[1].reserve(1).unwrap_err().kind(), io::ErrorKind::OutOfMemory);
        bank.release(0);
        let last = budgets[1].reserve(1).unwrap();
        assert_eq!(bank.free().unwrap().0, 0);
        drop(last);
        assert_eq!(bank.free().unwrap().0, QUANTUM);
        drop(first);
        assert_eq!(mapped.free().unwrap().0, 2 * QUANTUM);
    }

    /// Contract: the grant of a slot holds its estimate, or the footprint that its holder observes when that is more
    /// ([`Credits::observe`]), in each mapping of the ledger. A smaller observation lowers nothing, and the release of
    /// the slot clears both. Catches a ledger that keeps the estimate of a run that grew past it, so that the service
    /// starts more work than the memory holds: a compile of Bevy with an estimate of 640 MiB reached 5 GiB. Catches a
    /// footprint that stays for the next grant of its slot. Oracle: a ceiling of 100 quanta, an estimate of 10, and
    /// footprints of 4, 30, and 20, by hand.
    #[test]
    fn the_grant_of_a_slot_follows_the_footprint_that_its_holder_observes() {
        let scratch = crate::scratch::Scratch::new("machine-footprint").unwrap();
        let path = scratch.join("ledger");
        let file = || {
            File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .unwrap()
        };
        let bank = Bank::initialize(file(), 2, 100 * QUANTUM, true).unwrap();
        let lease = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(scratch.join("root-0"))
            .unwrap();
        crate::sys::fs::try_lock(&lease).unwrap();
        let wake = host::Namespace::open().unwrap().wake().unwrap();
        let holder = Credits::new(Bank::open(file()).unwrap(), 0, lease.into(), None, wake, &[]).unwrap();
        bank.hold(0, Some(0), Resource::Cpu);
        assert!(bank.take(0, 10 * QUANTUM));
        let free = |footprint: u64| {
            holder.observe(0, footprint * QUANTUM);
            bank.free().unwrap().0 / QUANTUM
        };
        assert_eq!([free(4), free(30), free(20)], [90, 70, 70]);
        assert_eq!(bank.holders().unwrap(), [(0, 1, 30 * QUANTUM)]);
        bank.release(0);
        assert_eq!(bank.free().unwrap().0, 100 * QUANTUM);
        assert!(bank.take(0, 10 * QUANTUM));
        assert_eq!(bank.free().unwrap().0, 90 * QUANTUM);
    }

    /// Contract: a root takes bytes under the host ceiling and under its own limit, never under the limit
    /// of another root. The parent controller accounts for the grants of both its own root and its child. Catches a service that gives each root the smallest limit of any root,
    /// and a nested root whose bytes its outer limit does not count. Oracle: a ceiling of 16 quanta, a root
    /// with no limit, a root of 4 quanta, and a root of 2 quanta in its cgroup, by hand.
    #[test]
    fn a_root_takes_the_bytes_of_its_own_limit_and_not_of_another() {
        let scratch = crate::scratch::Scratch::new("machine-limits").unwrap();
        let open = |name: &str| {
            File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(scratch.join(name))
                .unwrap()
        };
        let bank = Bank::initialize(open("ledger"), 2, 16 * QUANTUM, true).unwrap();
        let wake = host::Namespace::open().unwrap().wake().unwrap();
        let root = |row: usize, limit: &[Limit]| {
            let lease = open(&format!("root-{row}"));
            crate::sys::fs::try_lock(&lease).unwrap();
            Credits::new(Arc::clone(&bank), row, lease.into(), None, wake.clone(), limit).unwrap()
        };
        let parent = Limit {
            id: 51,
            bytes: 4 * QUANTUM,
        };
        let child = Limit {
            id: 52,
            bytes: 2 * QUANTUM,
        };
        let (outside, outer, inner) = (root(0, &[]), root(1, &[parent]), root(2, &[child, parent]));
        let quanta = |count: usize| count * usize::try_from(QUANTUM).unwrap();
        bank.hold(0, Some(0), Resource::Cpu);
        bank.hold(1, Some(2), Resource::Cpu);
        let taken = [bank.take(0, 10 * QUANTUM), bank.take(1, 2 * QUANTUM)];
        let charged = [
            outer.charge(quanta(2)),
            outer.charge(quanta(1)),
            outside.charge(quanta(2)),
            outside.charge(quanta(1)),
            inner.charge(quanta(1)),
        ];
        assert_eq!((taken, charged), ([true; 2], [true, false, true, false, false]));
    }
}
