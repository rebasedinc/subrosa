//! The records of GC in the store: the sweep record with its batches, and the pins of the operations of
//! this process. A sweep writes a batch of names, then lists the operation locks that are held. It removes the items of
//! a batch only once each operation of its list has ended. An operation that began after a batch takes back each name
//! of it that it looks up ([`Store::hold`]).
//!
//! The evictor of a command frees space while the command works ([`Store::evict`]). Its
//! batch lists only the operations of other processes. An operation of its own process blocks the batch only through
//! its holds: the evictor keeps each item that such an operation took, and the operation takes back each name of the
//! batch that it looks up later, because the batch is a pin of its process.

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use super::Store;
#[cfg(target_os = "macos")]
mod blocks;
mod credits;
use crate::model::hash::{FastMap, FastSet};
use crate::{
    format::{
        record::{self, Kind},
        state::{Decoder, Writer},
    },
    sys::fs::At,
    sys::rt::Mutex,
};
pub(super) use credits::Charge;

const SWEEP: (Kind, u8) = (Kind::Sweep, 2);

const GROWTH: (Kind, u8) = (Kind::Growth, 2);

pub(crate) const GC: &str = "gc-v2";

/// The scan assigns shared blocks to every other store name before the credit index that it replaces.
const INDEX_OWNER: usize = usize::MAX - 1;

impl Roots {
    /// Adds the item `name`, which a root of the last use `used` holds. A `live` root keeps it live.
    pub(crate) fn hold(&mut self, name: String, used: i64, live: bool) {
        if live {
            self.live.insert(name.clone());
        }
        let newest = self.items.entry(name).or_insert(used);
        *newest = (*newest).max(used);
    }
}

/// What the last sweep of a store left.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Sweep {
    /// The nanoseconds since the epoch at the end of the sweep, or 0 when no sweep ran.
    pub(crate) time: u64,
    /// The physical bytes of the store after the sweep.
    pub(crate) physical: u64,
    /// The free bytes of the filesystem of the store after the sweep.
    pub(crate) free: u64,
    /// The working set of the store that the sweep measured.
    pub(crate) working: u64,
    /// The batches that wait for their operations.
    pub(crate) batches: Vec<Batch>,
    /// Each path that a removal left.
    pub(crate) left: Vec<String>,
}

/// Items that a sweep removes once each operation of its list has ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Batch {
    /// The nanoseconds since the epoch at the scan that found the items.
    pub(crate) scanned: u64,
    /// Each item by its path in the store, with `/`.
    pub(crate) names: Vec<String>,
    /// The ID of each operation whose lock was held once the batch was written.
    pub(crate) operations: Vec<String>,
}

/// The names of one batch that an operation read at its begin, with the time of the scan of the batch.
type Pinned = (u64, BTreeSet<String>);

/// The batches that each operation of this process read at its begin, and each batch of its own evictor, for each
/// store root.
static PINS: Mutex<Vec<(PathBuf, Vec<Pinned>)>> = Mutex::new(Vec::new());

/// Each item that an operation of this process took by name, for each store root ([`Store::hold_each`]). The evictor
/// of the process keeps each one, because the process can still read it ([`Store::evict`]). The lock of [`PINS`]
/// guards it.
static TAKEN: Mutex<Vec<(PathBuf, FastSet<String>)>> = Mutex::new(Vec::new());

impl Sweep {
    /// `None` for the initial record, which measured nothing.
    pub(crate) fn working_set(&self) -> Option<u64> {
        (self.time > 0).then_some(self.working)
    }

    fn encode(&self) -> Vec<u8> {
        let mut w = Writer::into(record::start(SWEEP));
        w.u64(self.time);
        w.u64(self.physical);
        w.u64(self.free);
        w.u64(self.working);
        w.seq(&self.batches, |w, batch| {
            w.u64(batch.scanned);
            w.seq(&batch.names, |w, name| w.str(name));
            w.seq(&batch.operations, |w, id| w.str(id));
        });
        w.seq(&self.left, |w, path| w.str(path));
        record::seal(w.finish())
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut d = Decoder::new(record::open(bytes, SWEEP)?);
        let text = |d: &mut Decoder<'_>| d.str().map(str::to_owned);
        let sweep = Self {
            time: d.u64()?,
            physical: d.u64()?,
            free: d.u64()?,
            working: d.u64()?,
            batches: d.seq(|d| {
                Some(Batch {
                    scanned: d.u64()?,
                    names: d.seq(text)?,
                    operations: d.seq(text)?,
                })
            })?,
            left: d.seq(text)?,
        };
        d.rest().is_empty().then_some(sweep)
    }
}

/// What operations wrote into a store since the last sweep: the record `gc-v2/written`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Growth {
    /// The nanoseconds since the epoch where the count starts: the end of the last sweep, or the first write.
    pub(crate) since: u64,
    /// The bytes that operations wrote since then.
    pub(crate) written: u64,
    /// The completed scan that owns the physical charges, or 0 before the first one.
    pub(crate) generation: u64,
    /// The measured bytes still charged after releases since that scan.
    pub(crate) physical: u64,
}

impl Growth {
    /// The account of a record that does not read: a damaged record, or one of another format. Its bytes are unknown,
    /// so it holds the most. Each check of space then acts as for a store past its budget: it allows no optional copy,
    /// the evictor of a build measures the store, and the close of a command starts a sweep. That measurement writes
    /// a sound record in its place. No format of the record needs a reader of an older one.
    pub(crate) const LOST: Self = Self {
        since: 0,
        written: u64::MAX,
        generation: 0,
        physical: 0,
    };

    fn encode(self) -> Vec<u8> {
        let mut w = Writer::into(record::start(GROWTH));
        w.u64(self.since);
        w.u64(self.written);
        w.u64(self.generation);
        w.u64(self.physical);
        record::seal(w.finish())
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut d = Decoder::new(record::open(bytes, GROWTH)?);
        let growth = Self {
            since: d.u64()?,
            written: d.u64()?,
            generation: d.u64()?,
            physical: d.u64()?,
        };
        d.rest().is_empty().then_some(growth)
    }

    pub(crate) fn used(self, last_scan: u64) -> u64 {
        let measured = if self.generation == 0 { last_scan } else { self.physical };
        measured.saturating_add(self.written)
    }
}

/// The bytes that this process wrote into each store, by class in the order of [`Class::ALL`], which the close of its
/// command takes.
static GROWN: Mutex<Vec<(PathBuf, [u64; Class::ALL.len()])>> = Mutex::new(Vec::new());

/// Adds the bytes that this process wrote into each store to its growth record, with no sweep: the end of a command
/// that an interrupt stops. A record that cannot change loses them.
pub(crate) fn keep_growth() {
    let grown = std::mem::take(&mut *GROWN.lock());
    let now = u64::try_from(crate::sys::fs::nanos(SystemTime::now())).unwrap_or_default();
    for (root, bytes) in grown {
        let written = bytes.iter().fold(0, |sum: u64, bytes| sum.saturating_add(*bytes));
        drop(Store::new(root).change_growth(now, |growth| growth.written = growth.written.saturating_add(written)));
    }
}

/// The budgets of a store: the machine keys `store-size` and `store-free`, when they are set.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Budgets {
    pub(crate) size: Option<u64>,
    pub(crate) free: Option<u64>,
}

impl Budgets {
    /// The most physical bytes of a store on a filesystem of `filesystem` bytes, with the working set `working` of its
    /// last sweep: `store-size`, else the larger of a quarter of the filesystem and the working set (owner,
    /// 2026-11-23).
    pub(crate) fn size(&self, filesystem: u64, working: Option<u64>) -> u64 {
        (self.size).unwrap_or_else(|| (filesystem / 4).max(working.unwrap_or_default()))
    }

    /// The budget of a store on a filesystem of `filesystem` bytes, with the working set `working` of its last sweep:
    /// the smaller of its most bytes ([`Budgets::size`]) and twice the working set. Before the first sweep, the most
    /// bytes.
    pub(crate) fn budget(&self, filesystem: u64, working: Option<u64>) -> u64 {
        let size = self.size(filesystem, working);
        working.map_or(size, |working| size.min(working.saturating_mul(2)))
    }

    /// The least free bytes of a filesystem of `filesystem` bytes that a command writes: `store-free`, else 2% of it,
    /// from 1 GiB to 4 GiB.
    pub(crate) fn free(&self, filesystem: u64) -> u64 {
        self.free.unwrap_or_else(|| (filesystem / 50).clamp(1 << 30, 4 << 30))
    }
}

/// The item of the store that holds `relative`, a path below its root, with `/`: its first two
/// components, three below `toolchains-v1/`, `state/`, and the area of the slots, and four below `toolchains-v1/files/`.
fn item(relative: &Path) -> String {
    let take = match relative.strip_prefix(super::TOOLCHAINS) {
        Ok(path) if path.starts_with("files") => 4,
        Ok(_) => 3,
        Err(_) if relative.starts_with("state") || relative.starts_with(super::slot::AREA) => 3,
        Err(_) => 2,
    };
    let mut names = [const { std::borrow::Cow::Borrowed("") }; 4];
    let mut count = 0;
    for (name, part) in names[..take].iter_mut().zip(relative.iter()) {
        *name = part.to_string_lossy();
        count += 1;
    }
    names[..count].join("/")
}

impl Store {
    /// Recovers each tree that a crash can have cut, once in each boot, before the first operation and before a
    /// sweep, which removes the marks. A mark of an earlier boot names an operation whose flush did not end. Each
    /// tree and view that changed at or after its start, less [`RACY_NS`](crate::sys::fs::RACY_NS), is checked. A tree
    /// that matches its receipt stays. Each other tree, and each such view, goes. Windows keeps no mode, so each such
    /// tree goes there.
    pub(crate) fn recover(&self) -> io::Result<()> {
        use std::io::{Read, Seek, Write};
        let Some(boot) = crate::sys::fs::boot() else {
            return Ok(());
        };
        let tmp = self.root.join("tmp");
        let cut = (entries(&tmp)?.into_iter())
            .filter(|id| self.cut(id))
            .filter_map(|id| began(&id))
            .min();
        let path = self.gc("recovered.lock");
        // After the recovery of this boot, no tree that it checks is cut.
        let Some(cut) = cut.filter(|_| !fs::read(&path).is_ok_and(|last| last == boot.as_bytes())) else {
            return Ok(());
        };
        let lock = super::within(&self.root.join(GC), || crate::sys::fs::open_lock(&path)).at(&path)?;
        crate::sys::fs::wait_lock(&lock).at(&path)?;
        let lock = crate::sys::fs::Lock::from(lock);
        let mut last = Vec::new();
        (&*lock).read_to_end(&mut last).at(&path)?;
        if last == boot.as_bytes() {
            return Ok(());
        }
        let (cut, receipts) = (cut - crate::sys::fs::RACY_NS, self.area("receipts", super::RECEIPT));
        for area in ["src-v1", super::VIEWS] {
            let dir = self.root.join(area);
            for entry in entries(&dir)?.into_iter().filter(|entry| !temporary(entry)) {
                let tree = dir.join(&entry);
                match crate::sys::fs::metadata(&tree) {
                    Ok(metadata) if metadata.kind == crate::sys::fs::EntryKind::Dir && metadata.changed() >= cut => {}
                    _ => continue,
                }
                let receipt = receipts.join(&entry);
                if area == "src-v1" {
                    let named = || {
                        fs::read(&receipt)
                            .ok()
                            .and_then(|bytes| Self::receipt_tree(&entry, &bytes))
                    };
                    let tree = || self.tree(&format!("{area}/{entry}")).ok();
                    if !cfg!(windows) && named().is_some_and(|named| tree() == Some(named)) {
                        continue;
                    }
                    match fs::remove_file(&receipt) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error).at(&receipt),
                        _ => {}
                    }
                }
                crate::sys::fs::remove_protected(&tree).at(&tree)?;
            }
        }
        lock.set_len(0).at(&path)?;
        (&*lock).rewind().at(&path)?;
        (&*lock).write_all(boot.as_bytes()).at(&path)
    }

    /// Takes the lock of a sweep, `gc-v2/run.lock`, and waits while another sweep holds it.
    pub(crate) fn run_lock(&self) -> io::Result<crate::sys::fs::Lock> {
        let path = self.gc("run.lock");
        let lock = self.run_file()?;
        crate::sys::fs::wait_lock(&lock).at(&path)?;
        Ok(lock.into())
    }

    /// Takes the sweep lock without waiting for another sweep.
    pub(crate) fn try_run_lock(&self) -> io::Result<crate::sys::fs::Lock> {
        let path = self.gc("run.lock");
        let lock = self.run_file()?;
        crate::sys::fs::try_lock(&lock).at(&path)?;
        Ok(lock.into())
    }

    /// Opens the collection lock of an existing store. Cleaning a local target does not create a store.
    pub(crate) fn clean_lock(&self) -> io::Result<fs::File> {
        fs::metadata(&self.root).at(&self.root)?;
        self.run_file()
    }

    fn run_file(&self) -> io::Result<fs::File> {
        let path = self.gc("run.lock");
        super::within(&self.root.join(GC), || crate::sys::fs::open_lock(&path)).at(&path)
    }

    pub(crate) fn gc(&self, name: &str) -> PathBuf {
        self.root.join(GC).join(name)
    }

    pub(crate) fn swept(&self) -> Option<Sweep> {
        Sweep::decode(&fs::read(self.gc("sweep")).ok()?)
    }

    /// Changes the sweep record under its lock, which it waits for. A store with no record starts from an empty one.
    pub(crate) fn change_sweep<T>(&self, change: impl FnOnce(&mut Sweep) -> T) -> io::Result<T> {
        let path = self.gc("sweep");
        let lock = super::within(&self.root.join(GC), || {
            fs::File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path.with_extension("lock"))
        })
        .at(&path)?;
        crate::sys::fs::wait_lock(&lock).at(&path)?;
        let _lock = crate::sys::fs::Lock::from(lock);
        let mut sweep = self.swept().unwrap_or_default();
        let changed = change(&mut sweep);
        crate::sys::fs::replace(&path, &sweep.encode())
            .map_err(|(error, _)| error)
            .at(&path)?;
        Ok(changed)
    }

    /// Whether a sweep is due at the close of a command: the bytes of the last sweep and of `growth` pass the budget
    /// and `growth` holds a fifth of it, `growth` holds bytes that are more than a day old, or a batch waits for no
    /// operation that runs. A store with no sweep record gets one with the time 0.
    pub(crate) fn due(
        &self,
        sweep: Option<&Sweep>,
        (budgets, filesystem): (Budgets, u64),
        free: u64,
        growth: Growth,
        now: u64,
    ) -> io::Result<bool> {
        let Some(sweep) = sweep else {
            // A concurrent sweep can finish before this writer acquires the record lock.
            self.change_sweep(|sweep| {
                if sweep.time == 0 && sweep.free == 0 {
                    sweep.free = free;
                }
            })?;
            return Ok(false);
        };
        let working = sweep.working_set();
        let (size, budget) = (budgets.size(filesystem, working), budgets.budget(filesystem, working));
        // A budget that the working set gives starts a sweep only after a write, so a store with no working set does
        // not sweep at each close.
        let wrote = growth.written > 0 || budget == size;
        if growth.used(sweep.physical) > budget && growth.written >= budget / 5 && wrote {
            return Ok(true);
        }
        if growth.written > 0 && now.saturating_sub(growth.since) > DAY.unsigned_abs() {
            return Ok(true);
        }
        if sweep.batches.is_empty() {
            return Ok(false);
        }
        let held = self.operations(false)?;
        Ok((sweep.batches.iter()).any(|batch| batch.operations.iter().all(|id| !held.contains(id))))
    }

    pub(crate) fn grew(&self, class: Class, bytes: u64) {
        let index = Class::ALL.iter().position(|each| *each == class).unwrap_or_default();
        let mut grown = GROWN.lock();
        let at = match grown.iter().position(|(root, _)| *root == self.root) {
            Some(at) => at,
            None => {
                grown.push((self.root.clone(), [0; Class::ALL.len()]));
                grown.len() - 1
            }
        };
        grown[at].1[index] = grown[at].1[index].saturating_add(bytes);
    }

    /// The bytes that this process wrote into the store since the last take ([`Store::grown`]), which it leaves.
    pub(crate) fn growing(&self) -> u64 {
        let grown = GROWN.lock();
        (grown.iter().filter(|(root, _)| *root == self.root))
            .flat_map(|(_, bytes)| bytes)
            .fold(0, |sum, bytes| sum.saturating_add(*bytes))
    }

    /// Takes the bytes that this process wrote into the store since the last take, by class in the order of
    /// [`Class::ALL`].
    pub(crate) fn grown(&self) -> [u64; Class::ALL.len()] {
        let mut grown = GROWN.lock();
        let at = grown.iter().position(|(root, _)| *root == self.root);
        at.map_or([0; Class::ALL.len()], |at| grown.swap_remove(at).1)
    }

    pub(crate) fn growth(&self) -> Option<Growth> {
        self.read_growth().ok()
    }

    /// The growth record. A store with none starts at zero, and a record that does not read is [`Growth::LOST`].
    fn read_growth(&self) -> io::Result<Growth> {
        let file = match fs::File::open(self.gc("written")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Growth::default()),
            opened => opened?,
        };
        // Four u64 varints take at most 40 bytes. One more byte detects an oversized frame.
        Ok(Growth::decode(super::read_frame(&file, &mut [0; 10 + 40 + 32 + 1])?).unwrap_or(Growth::LOST))
    }

    /// Changes the growth record under its lock, which it waits for, and gives what it wrote. A missing record starts
    /// a count at `now`. A crash leaves the old record or the new one.
    pub(crate) fn change_growth(&self, now: u64, change: impl FnOnce(&mut Growth)) -> io::Result<Growth> {
        let lock = self.growth_lock()?;
        crate::sys::fs::wait_lock(&lock)?;
        let mut growth = self.read_growth()?;
        if growth.since == 0 {
            growth.since = now;
        }
        change(&mut growth);
        self.write_growth(growth)?;
        Ok(growth)
    }

    /// The lock of the growth record, which its caller takes.
    fn growth_lock(&self) -> io::Result<crate::sys::fs::Lock> {
        let path = self.gc("written.lock");
        let file = super::within(&self.root.join(GC), || crate::sys::fs::open_lock(&path)).at(&path)?;
        Ok(file.into())
    }

    fn write_growth(&self, growth: Growth) -> io::Result<()> {
        let path = self.gc("written");
        crate::sys::fs::replace(&path, &growth.encode())
            .map_err(|(error, _)| error)
            .at(&path)
    }

    /// Commits the physical count and its per-tree index under the collection lock.
    fn account_scan(&self, scan: &mut Scan, counted: u64, end: Option<u64>) -> io::Result<u64> {
        let lock = self.growth_lock()?;
        crate::sys::fs::wait_lock(&lock)?;
        let previous = self.read_growth()?;
        // A generation is at least the time of its scan. So after a lost record, whose generation is 0, no generation
        // repeats one that the charge of a slot can hold.
        let now = crate::sys::fs::nanos(SystemTime::now()).unsigned_abs();
        let generation = (previous.generation.checked_add(1))
            .filter(|g| *g != u64::MAX)
            .ok_or(io::ErrorKind::InvalidData)?
            .max(now);
        let index = self.index_credits(generation, scan.credits.as_mut().ok_or(io::ErrorKind::InvalidData)?)?;
        let physical = scan
            .bytes
            .checked_sub(scan.index_bytes)
            .and_then(|kept| kept.checked_add(index))
            .ok_or(io::ErrorKind::InvalidData)?;
        self.write_growth(Growth {
            since: end.unwrap_or(previous.since),
            generation,
            physical,
            written: previous.written.saturating_sub(counted),
        })?;
        Ok(physical)
    }

    pub(super) fn sealed_charge(
        &self,
        path: &Path,
        seal: Option<crate::format::slot::Snapshot<'_>>,
    ) -> io::Result<Charge> {
        let growth = self.read_growth()?;
        match seal {
            Some(seal) => self.charge(path, Charge::sealed(seal), growth),
            None => Ok(Charge {
                generation: growth.generation,
                ..Charge::default()
            }),
        }
    }

    pub(super) fn snapshot_charge(&self, path: &Path, charge: Charge) -> io::Result<Charge> {
        self.charge(path, charge, self.read_growth()?)
    }

    pub(super) fn snapshot_room(&self, budgets: Option<Budgets>, replacing: u64) -> io::Result<u64> {
        self.snapshot_room_with(budgets, Some(replacing), self.read_growth()?)
    }

    /// The bytes that a snapshot can hold under `budgets`. One that replaces the snapshot of its slot has no budgets and
    /// no limit: rustc removed the old session, so a refusal loses the state of the unit. The evictor and the sweeps
    /// bound its growth.
    fn snapshot_room_with(&self, budgets: Option<Budgets>, paid: Option<u64>, growth: Growth) -> io::Result<u64> {
        let Some(budgets) = budgets else {
            return Ok(u64::MAX);
        };
        let (volume, free) = crate::sys::fs::free(&self.root)?;
        // A store with no sweep record starts at zero. A record that does not read cannot authorize an optional copy,
        // and a later close of a command writes a new one ([`Store::due`]).
        let sweep = match fs::read(self.gc("sweep")) {
            Ok(bytes) => Sweep::decode(&bytes).ok_or(io::ErrorKind::InvalidData)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Sweep::default(),
            Err(error) => return Err(error),
        };
        let used = growth.used(sweep.physical).saturating_add(self.growing());
        let room = budgets
            .budget(volume, sweep.working_set())
            .saturating_sub(used.saturating_sub(paid.unwrap_or(0)));
        // Below half of `store-free`, a build frees space.
        let free = free.saturating_sub(budgets.free(volume) / 2);
        Ok(match paid {
            // Other copies can have reservations whose writes have not reached the volume yet.
            None => room.min(free.saturating_sub(growth.written)),
            Some(_) if free == 0 => 0,
            Some(_) => room,
        })
    }

    /// Reserves net growth before publishing a snapshot. Each reservation takes the growth lock for one record change.
    /// A failed publication returns its reservation. A crash can overcount until the next sweep.
    pub(super) fn retain_snapshot(
        &self,
        budgets: Option<Budgets>,
        paid: Option<Charge>,
        bytes: u64,
        physical: u64,
        state: &Path,
        publish: impl FnOnce(Charge) -> io::Result<()>,
    ) -> io::Result<Charge> {
        let lock = self.growth_lock()?;
        crate::sys::fs::wait_lock(&lock)?;
        let mut before = self.read_growth()?;
        if before.since == 0 {
            before.since = crate::sys::fs::nanos(SystemTime::now()).unsigned_abs();
        }
        let old = match paid {
            Some(old) => self.charge(state, old, before)?,
            None => Charge {
                generation: before.generation,
                ..Charge::default()
            },
        };
        let retained = old.physical.min(physical);
        let written = if retained == 0 { bytes } else { physical - retained };
        let next = Charge {
            generation: before.generation,
            physical: retained,
            written,
        };
        let more = written.saturating_sub(old.written);
        if next.bytes() > self.snapshot_room_with(budgets, paid.map(|_| old.bytes()), before)? {
            return Err(io::ErrorKind::StorageFull.into());
        }
        if more > 0 {
            before.written = before.written.checked_add(more).ok_or(io::ErrorKind::StorageFull)?;
            self.write_growth(before)?;
        }
        drop(lock);
        if let Err(error) = publish(next) {
            self.refund_snapshot(Charge {
                generation: next.generation,
                physical: 0,
                written: more,
            })?;
            return Err(error);
        }
        self.refund_snapshot(Charge {
            generation: next.generation,
            physical: old.physical - retained,
            written: old.written.saturating_sub(written),
        })?;
        Ok(next)
    }

    /// Returns only the bytes this tree owns in the current collection. A charge of an earlier one owns none.
    pub(super) fn refund_snapshot(&self, charge: Charge) -> io::Result<()> {
        if charge.bytes() == 0 {
            return Ok(());
        }
        let lock = self.growth_lock()?;
        crate::sys::fs::wait_lock(&lock)?;
        let mut growth = self.read_growth()?;
        if charge.generation != growth.generation {
            return Ok(());
        }
        growth.physical = growth
            .physical
            .checked_sub(charge.physical)
            .ok_or(io::ErrorKind::InvalidData)?;
        growth.written = growth
            .written
            .checked_sub(charge.written)
            .ok_or(io::ErrorKind::InvalidData)?;
        self.write_growth(growth)
    }

    /// Keeps the names of each batch of the sweep record for the operations of this process.
    /// The operation that calls it holds its lock already, so each later batch lists it.
    pub(super) fn pin(&self) {
        let names = (self.swept().into_iter())
            .flat_map(|sweep| sweep.batches)
            .map(|batch| (batch.scanned, batch.names.into_iter().collect()))
            .collect();
        let mut pins = PINS.lock();
        pins.retain(|(root, _)| *root != self.root);
        pins.push((self.root.clone(), names));
    }

    /// Takes the item at `path`, absolute or relative to the store, back from each batch that an operation of this
    /// process read at its begin. A caller checks that the item exists after the call: then no sweep removes it while
    /// the operation lives. Else the caller makes it again.
    pub(crate) fn hold(&self, path: &Path) {
        self.hold_each([path]);
    }

    /// Whether an operation of this process read a batch of the store at its begin.
    pub(crate) fn pinned(&self) -> bool {
        let pins = PINS.lock();
        pins.iter()
            .any(|(root, batches)| *root == self.root && !batches.is_empty())
    }

    /// Does [`Store::hold`] for each item that the state of a command reaches with no lookup by name.
    pub(crate) fn hold_reached(&self, paths: &[PathBuf]) {
        let real = crate::sys::fs::real(&self.root).ok();
        self.hold_items(paths.iter().filter_map(|path| self.item_at(real.as_deref(), path)));
    }

    /// The item of the store, whose real path is `real`, that holds `path`, as the store names it or by its real path.
    /// `None` for a path outside the store.
    pub(crate) fn item_at(&self, real: Option<&Path>, path: &Path) -> Option<String> {
        let relative = (path.strip_prefix(&self.root).ok()).or_else(|| path.strip_prefix(real?).ok())?;
        Some(item(relative))
    }

    /// Does [`Store::hold`] for each of `paths` in one change of the sweep record. Each item joins [`TAKEN`].
    pub(crate) fn hold_each<'a>(&self, paths: impl IntoIterator<Item = &'a Path>) {
        self.hold_items(paths.into_iter().filter_map(|path| {
            let relative = path.strip_prefix(&self.root).unwrap_or(path);
            relative.is_relative().then(|| item(relative))
        }));
    }

    /// A read takes its containing item back from each pending batch, even when it names a file inside that item.
    fn hold_items(&self, items: impl Iterator<Item = String>) {
        let mut pins = PINS.lock();
        let mut taken_items = TAKEN.lock();
        let held = taken(&mut taken_items, &self.root);
        let Some((_, batches)) = pins
            .iter_mut()
            .find(|(root, batches)| *root == self.root && !batches.is_empty())
        else {
            held.extend(items);
            return;
        };
        // A hit takes back each name of its batch that the operation read, so an operation writes the record at most
        // once for each batch.
        let mut taken = Vec::new();
        for name in items {
            taken.extend(batches.extract_if(.., |(_, batch)| batch.contains(&name)));
            held.insert(name);
        }
        drop(taken_items);
        if !taken.is_empty() {
            // Each other hold waits for this change, so no caller uses an item that the record still names. A record that
            // cannot change also stops the sweep that would remove the names.
            drop(self.change_sweep(|sweep| {
                for batch in &mut sweep.batches {
                    for (_, names) in taken.iter().filter(|(scanned, _)| *scanned == batch.scanned) {
                        batch.names.retain(|batched| !names.contains(batched));
                    }
                }
                sweep.batches.retain(|batch| !batch.names.is_empty());
            }));
        }
        drop(pins);
    }
}

const DAY: i64 = 86_400 * 1_000_000_000;

/// How long a workspace that no command uses stays a root, in nanoseconds.
pub(crate) const IDLE: i64 = 7 * DAY;

/// The most items that one sweep puts in batches.
const BATCHED: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Outputs,
    Sources,
    Blobs,
    Logs,
    Incremental,
    Staging,
    Toolchains,
    Abandoned,
}

impl Class {
    /// Each class, in the order of the design.
    pub(crate) const ALL: [Self; 8] = [
        Self::Outputs,
        Self::Sources,
        Self::Blobs,
        Self::Logs,
        Self::Incremental,
        Self::Staging,
        Self::Toolchains,
        Self::Abandoned,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Outputs => "outputs",
            Self::Sources => "sources",
            Self::Blobs => "blobs",
            Self::Logs => "logs",
            Self::Incremental => "incremental",
            Self::Staging => "staging",
            Self::Toolchains => "toolchains",
            Self::Abandoned => "abandoned",
        }
    }

    /// The age past which a reclaimable item of the class goes, in nanoseconds.
    const fn age(self) -> i64 {
        match self {
            Self::Outputs | Self::Toolchains | Self::Abandoned => 30 * DAY,
            Self::Sources => 90 * DAY,
            Self::Blobs => 7 * DAY,
            Self::Incremental => 14 * DAY,
            Self::Staging | Self::Logs => DAY,
        }
    }
}

/// The items that the roots of the store hold. A live root keeps each of its items. An idle root only orders its items
/// for removal, by its last use (disk spec D7).
#[derive(Debug, Default)]
pub(crate) struct Roots {
    /// Each item by its path in the store, with `/`, with the newest last use of a root that holds it, in nanoseconds
    /// since the epoch.
    pub(crate) items: FastMap<String, i64>,
    /// Each item that a live root holds: a workspace whose activity lock a command holds.
    pub(crate) live: FastSet<String>,
    /// Each idle root, by its last use, oldest first. A removal of an item that one holds demotes it first.
    pub(crate) idle: Vec<Idle>,
    /// The ID of each workspace whose `root` file names a project that exists.
    pub(crate) workspaces: FastSet<String>,
    /// Whether the state of such a workspace did not read, or a sweep with `ci` cannot trust it. Then each item that a
    /// root can hold is live, until the workspace is [`IDLE`].
    pub(crate) unread: bool,
    /// Whether the slots of each live root are live too.
    pub(crate) slots: bool,
}

/// A workspace that no command uses: a root that a demotion can take.
#[derive(Debug)]
pub(crate) struct Idle {
    /// Its last use, in nanoseconds since the epoch.
    pub(crate) used: i64,
    /// Its state directory, which holds its activity lock.
    pub(crate) state: PathBuf,
    pub(crate) target: PathBuf,
}

/// What a sweep did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// The physical bytes of the items that it removed.
    pub removed: u64,
    /// The items that it removed.
    pub items: u64,
    /// The physical bytes of the store before the sweep.
    pub before: u64,
    /// The physical bytes of the store after the sweep.
    pub after: u64,
    /// The physical bytes of the items that wait in a batch for live operations.
    pub waiting: u64,
    /// Each path that a removal left.
    pub left: Vec<String>,
}

/// The sizes of a set of files. Each inode contributes its length and allocation only once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Footprint {
    /// The total length of the files.
    pub logical: u64,
    /// The allocated bytes that each file reports. Cloned files can report the same blocks.
    pub allocated: u64,
    /// The allocated bytes. On macOS each shared APFS extent counts once.
    pub physical: u64,
}

/// Measures files and trees without following links. Uses the store collector's block accounting.
pub fn footprint(paths: &[impl AsRef<Path>]) -> io::Result<Footprint> {
    let mut size = Footprint::default();
    let mut scan = Scan::default();
    for path in paths {
        visit_files(path.as_ref(), None, &mut |path, metadata| {
            let (bytes, id, _) = crate::sys::fs::physical(path, &metadata);
            if id.is_none_or(|id| scan.seen.insert(id)) {
                #[cfg(target_os = "macos")]
                let Some((unique, _)) = scan.measure(blocks::PERMANENT, path, &metadata, bytes, id, true)? else {
                    return Ok(());
                };
                #[cfg(not(target_os = "macos"))]
                let unique = bytes;
                size.logical = size.logical.saturating_add(metadata.len());
                size.allocated = size.allocated.saturating_add(bytes);
                size.physical = size.physical.saturating_add(unique);
            }
            Ok(())
        })?;
    }
    #[cfg(target_os = "macos")]
    {
        size.physical = size
            .physical
            .saturating_add(scan.blocks.held([blocks::PERMANENT].into_iter()));
    }
    Ok(size)
}

impl Store {
    /// Charge a component set only for the allocations that disappear with its last reference.
    pub(crate) fn reclaimable(sets: &[Vec<PathBuf>]) -> io::Result<Vec<u64>> {
        let mut scan = Scan::default();
        let mut owners = FastMap::default();
        for (index, paths) in sets.iter().enumerate() {
            for path in paths {
                owners
                    .entry(path)
                    .and_modify(|owner| *owner = sets.len())
                    .or_insert(index);
            }
        }
        #[cfg(target_os = "macos")]
        let mut bytes = vec![0u64; sets.len()];
        #[cfg(not(target_os = "macos"))]
        let mut allocations = Vec::from_iter((0..sets.len()).map(|_| credits::Allocation::default()));
        for (path, index) in owners {
            go_on()?;
            #[cfg(target_os = "macos")]
            let (_, size) = scan.walk_with(path, index, None, None);
            #[cfg(not(target_os = "macos"))]
            scan.walk_with(path, index, allocations.get_mut(index), None);
            if let Some(error) = scan.failed.take() {
                return Err(error);
            }
            #[cfg(target_os = "macos")]
            if let Some(total) = bytes.get_mut(index) {
                *total = total.saturating_add(size);
            }
        }
        #[cfg(target_os = "macos")]
        {
            scan.blocks.for_removal();
            let all = scan.blocks.held(0..=sets.len());
            for (index, size) in bytes.iter_mut().enumerate() {
                let kept = scan.blocks.held((0..=sets.len()).filter(|&other| other != index));
                *size = size.saturating_add(all.saturating_sub(kept));
            }
        }
        #[cfg(not(target_os = "macos"))]
        let bytes = allocations.into_iter().map(|allocation| allocation.bytes).collect();
        Ok(bytes)
    }

    /// A command that already runs can start to use any component before it releases its operation lock.
    pub(crate) fn busy(&self) -> io::Result<bool> {
        Ok(!self.operations(false)?.is_empty())
    }

    /// The caller holds the collection lock. Publish one batch so later readers can take it back.
    /// An earlier reader or a change to the inventory cancels the whole request.
    pub(crate) fn remove_rust(&self, views: &[PathBuf], paths: &[PathBuf]) -> io::Result<u64> {
        go_on()?;
        let changed = || {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "the store changed or is in use. Check the removal plan again",
            )
        };
        let names = paths
            .iter()
            .map(|path| {
                let name = self.item_at(None, path).ok_or_else(changed)?;
                if !name.starts_with(super::TOOLCHAINS) || self.root.join(&name) != *path {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                Ok(name)
            })
            .collect::<io::Result<Vec<_>>>()?;
        let scanned = crate::sys::fs::nanos(SystemTime::now()).unsigned_abs();
        self.change_sweep(|sweep| {
            if !sweep.batches.is_empty() || self.busy()? {
                return Err(changed());
            }
            sweep.batches.push(Batch {
                scanned,
                names: names.clone(),
                operations: Vec::new(),
            });
            Ok(())
        })??;
        let dir = self.toolchains("sysroots");
        let check = || {
            if self.busy()?
                || paths
                    .iter()
                    .any(|path| path.parent() == Some(dir.as_path()) && crate::toolchain::inventory::in_use(self, path))
                || entries(&dir)?
                    .into_iter()
                    .map(|name| dir.join(name))
                    .any(|view| view.is_dir() && !views.contains(&view))
            {
                return Err(changed());
            }
            Ok(())
        };
        self.change_sweep(|sweep| {
            let ready = check().and_then(|()| match sweep.batches.first() {
                Some(batch) if batch.names == names => Ok(()),
                _ => Err(changed()),
            });
            if ready.is_err() {
                sweep.batches.clear();
            }
            ready
        })??;
        let mut swept = Swept::default();
        self.complete(&Roots::default(), (None, false), &mut swept)?;
        if !swept.left.is_empty() || swept.items != names.len() as u64 {
            return Err(changed());
        }
        Ok(swept.removed)
    }
}

/// The bytes of one class of the store.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counted {
    /// The name of the class.
    pub name: &'static str,
    /// The length of each file.
    pub logical: u64,
    /// The blocks that this class holds after the scan counts each shared allocation once.
    pub physical: u64,
    /// The physical bytes of the items that a root, a held lock, or a recent change keeps.
    pub pinned: u64,
    /// The physical bytes of each other item.
    pub reclaimable: u64,
    /// The items of the class.
    pub items: u64,
}

/// What a scan of the store gives, which removes nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// The root of the store.
    pub path: PathBuf,
    /// Each class, in the order of the design.
    pub classes: Vec<Counted>,
    /// The length of each file of the store.
    pub logical: u64,
    /// The physical bytes of the store.
    pub physical: u64,
    /// The most physical bytes of the store: its budget.
    pub size: u64,
    /// Its working set.
    pub working: u64,
    /// The free bytes of the filesystem of the store.
    pub free: u64,
    /// The physical bytes of the items that wait in a batch for live operations.
    pub waiting: u64,
    /// Each path that a removal left.
    pub left: Vec<String>,
}

/// What `sr clean` removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    /// The root of the workspace.
    pub root: PathBuf,
    /// The physical bytes that it removed.
    pub removed: u64,
    /// The incremental slots that it removed.
    pub slots: u64,
    /// Each path that a removal left: a slot whose lock is held, or a file that cannot go.
    pub left: Vec<String>,
}

/// Counts allocations that the removal releases, including the last private blocks of a partial APFS clone.
#[cfg(target_os = "macos")]
use crate::sys::fs::reclaim::remove as remove_counted;

#[cfg(not(target_os = "macos"))]
fn remove_counted(path: &Path, removed: &mut u64) -> io::Result<()> {
    let mut allocation = credits::Allocation::default();
    visit_files(path, None, &mut |path, metadata| {
        let (bytes, identity, names) = crate::sys::fs::physical(path, &metadata);
        allocation.add(bytes, identity, names);
        Ok(())
    })?;
    crate::sys::fs::remove_protected(path)?;
    *removed = removed.saturating_add(allocation.bytes);
    Ok(())
}

/// The physical bytes of the items of `items` that a batch of `sweep` names.
fn waiting(sweep: &Sweep, items: &[Item]) -> u64 {
    let names: FastSet<&String> = (sweep.batches.iter()).flat_map(|batch| &batch.names).collect();
    (items.iter())
        .filter(|item| names.contains(&item.name))
        .map(|item| item.bytes)
        .fold(0, u64::saturating_add)
}

/// An item that a scan found.
#[derive(Debug)]
struct Item {
    /// Its path in the store, with `/`.
    name: String,
    class: Class,
    /// Whether an operation reaches it by name, so it goes in a batch.
    batched: bool,
    /// Its change time, in nanoseconds since the epoch. An invocation record takes that of its newest result.
    changed: i64,
    /// The physical bytes of its files that no item before it holds.
    bytes: u64,
    /// The length of each of its files.
    logical: u64,
    /// Whether a root, a held lock, or a recent change keeps it.
    live: bool,
    /// Whether it goes at any age: the data of a workspace that is gone, or of a dead operation of an earlier boot.
    gone: bool,
    /// Each output directory that a record names, whose newest root and last use the record takes.
    owners: Vec<String>,
}

impl Item {
    /// Whether a sweep takes the item also within the budget: no root holds it, and it is older than its class. With
    /// `ci` it goes at any age, because a restore gives each file of the store a new change time. Notes, slots, and git
    /// caches have no root, so each of them keeps its age.
    fn expired(&self, (roots, ci): (&Roots, bool), rooted: bool, now: i64) -> bool {
        let unused = ci
            && (self.batched || matches!(self.class, Class::Staging | Class::Abandoned))
            && !roots.unread
            && !roots.items.contains_key(&self.name);
        self.gone || unused || (!rooted && now.saturating_sub(self.changed) > self.class.age())
    }

    /// The newest last use of a root that holds the item, else its change time, and whether a root holds it. With
    /// `ci`, the budget takes a source or a blob first, so no root counts for it. An invocation record also serves each
    /// output that no root holds, so its change time counts too.
    fn used(&self, roots: &Roots, ci: bool) -> (i64, bool) {
        let free = ci && matches!(self.class, Class::Sources | Class::Blobs);
        let root = |name: &String| roots.items.get(name).copied().filter(|_| !free);
        match self.owners.iter().chain([&self.name]).filter_map(root).max() {
            Some(used) if self.owners.iter().all(|name| root(name).is_some()) => (used, true),
            Some(used) => (used.max(self.changed), true),
            None => (self.changed, false),
        }
    }
}

/// What a scan found.
#[derive(Debug, Default)]
struct Scan {
    items: Vec<Item>,
    /// Physical bytes attributed to each measured incremental tree, keyed by its store-relative path.
    credits: Option<Vec<(crate::digest::B3, u64)>>,
    /// The physical bytes of the store: each file once.
    bytes: u64,
    /// The measured blocks whose last store names go when the scan replaces its credit index.
    index_bytes: u64,
    /// The length of each file of the store that the walk counted.
    logical: u64,
    /// Each device and inode that the walk counted.
    seen: FastSet<crate::sys::fs::FileId>,
    #[cfg(target_os = "macos")]
    blocks: blocks::Blocks,
    failed: Option<io::Error>,
}

impl Scan {
    fn slot(&mut self, root: &Path, path: &Path) -> (u64, u64) {
        if self.credits.is_none() {
            return self.walk(path);
        }
        let mut allocation = credits::Allocation::default();
        let size = self.walk_with(path, self.items.len(), Some(&mut allocation), None);
        if allocation.bytes != 0
            && let Some(credits) = &mut self.credits
            && let Ok(relative) = path.strip_prefix(root)
        {
            credits.push((credits::key(relative), allocation.bytes));
        }
        size
    }
    /// The working set of the store at `now`: the most physical bytes that the items of one day hold, by their use,
    /// in the last 7 days. The measure must not change with the order of the items, so a shared allocation counts in
    /// each day whose items hold it, and the call comes before the charge of `Scan::assign`.
    fn working(&self, roots: &Roots, ci: bool, now: i64) -> u64 {
        let used: Vec<(i64, usize)> = (self.items.iter().enumerate())
            .filter(|(_, item)| !item.gone)
            .map(|(index, item)| (now.saturating_sub(item.used(roots, ci).0).max(0) / DAY, index))
            .collect();
        let days = (0..7).map(|day| {
            let items = || used.iter().filter(move |(of, _)| *of == day).map(|(_, index)| *index);
            let bytes = items().fold(0u64, |bytes, index| bytes.saturating_add(self.items[index].bytes));
            #[cfg(target_os = "macos")]
            let bytes = bytes.saturating_add(self.blocks.held(items()));
            bytes
        });
        days.max().unwrap_or_default()
    }

    fn add(&mut self, path: &Path, name: String, class: Class, (batched, live, gone): (bool, bool, bool)) {
        let mut changed = 0;
        let (logical, bytes) = self.walk_with(path, self.items.len(), None, Some(&mut changed));
        self.items.push(Item {
            name,
            class,
            batched,
            changed,
            bytes,
            logical,
            live,
            gone,
            owners: Vec::new(),
        });
    }

    /// The length and the physical bytes of each file at or below `path`, which the walk adds to the store. A file
    /// that the walk counted already has no physical bytes.
    fn walk(&mut self, path: &Path) -> (u64, u64) {
        self.walk_with(path, self.items.len(), None, None)
    }

    /// Entries outside a removable item still occupy store space.
    fn permanent(&mut self, path: &Path) {
        self.walk_with(path, usize::MAX, None, None);
    }

    /// The first item in this order goes first. Later items retain the blocks they share with it.
    fn order<K: Ord>(&self, priority: impl Fn(&Item) -> K) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by_cached_key(|&index| priority(&self.items[index]));
        order
    }

    #[cfg(target_os = "macos")]
    fn assign(&mut self, order: impl Iterator<Item = usize>) {
        self.bytes = self
            .bytes
            .saturating_add(self.blocks.assign(&mut self.items, order, &mut self.index_bytes));
    }

    fn entries(&mut self, dir: &Path) -> Vec<String> {
        if self.failed.is_some() {
            return Vec::new();
        }
        entries(dir).unwrap_or_else(|error| {
            self.failed = Some(error);
            Vec::new()
        })
    }

    /// A file that left its path contributes no bytes. Another link can still name its allocation.
    #[cfg(target_os = "macos")]
    fn measure(
        &mut self,
        owner: usize,
        path: &Path,
        metadata: &fs::Metadata,
        bytes: u64,
        identity: Option<crate::sys::fs::FileId>,
        first: bool,
    ) -> io::Result<Option<(u64, u64)>> {
        match self.blocks.measure(owner, path, metadata, bytes, first).at(path) {
            Ok(size) => Ok(Some(size)),
            Err(error) if error.kind() == io::ErrorKind::NotFound && blocks::left(path, metadata) => {
                if first && let Some(id) = identity {
                    self.seen.remove(&id);
                }
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn walk_with(
        &mut self,
        path: &Path,
        owner: usize,
        mut allocation: Option<&mut credits::Allocation>,
        changed: Option<&mut i64>,
    ) -> (u64, u64) {
        #[cfg(not(target_os = "macos"))]
        let _ = owner;
        let (mut logical, mut physical) = (0u64, 0u64);
        // After an interrupt, a scan measures no more items, and its caller removes nothing ([`go_on`]).
        if self.failed.is_some() || crate::sys::rt::interrupted() {
            return (0, 0);
        }
        let walked = visit_files(path, changed, &mut |path, metadata| {
            let (bytes, identity, names) = crate::sys::fs::physical(path, &metadata);
            let first = identity.is_none_or(|id| self.seen.insert(id));
            #[cfg(target_os = "macos")]
            let Some((unique, refundable)) = self.measure(owner, path, &metadata, bytes, identity, first)? else {
                return Ok(());
            };
            #[cfg(not(target_os = "macos"))]
            let (unique, refundable) = (if first { bytes } else { 0 }, bytes);
            if let Some(allocation) = &mut allocation {
                allocation.add(refundable, identity, names);
            }
            physical = physical.saturating_add(unique);
            logical = logical.saturating_add(metadata.len());
            Ok(())
        });
        self.failed = walked.err();
        self.bytes = self.bytes.saturating_add(physical);
        self.logical = self.logical.saturating_add(logical);
        (logical, physical)
    }
}

/// The file name of the activity lock of a workspace, in its state directory. Each command holds it shared from its
/// start to its close. A demotion of the workspace holds it exclusive while it removes files (disk spec D7).
const ACTIVITY: &str = "active.lock";

/// All stores that use a target share this lock. Demotion leaves it in place.
const TARGET_ACTIVITY: &str = ".subrosa-active.lock";

/// The longest wait of a command for a demotion of its workspace, which removes only files.
const DEMOTION: Duration = Duration::from_secs(60);

/// Takes the shared [`ACTIVITY`] lock of the workspace whose state is in `dir`. It waits for a demotion, at most
/// [`DEMOTION`].
///
/// # Errors
/// A file error, or `TimedOut` when a demotion holds the lock past the bound.
pub(crate) fn activity(dir: &Path) -> io::Result<crate::sys::fs::Lock> {
    shared_activity(dir, ACTIVITY, true)
}

/// Shares the target lock across stores. A build can create its target on its first run.
/// A store-only command can use a checkout without a writable output directory.
pub(crate) fn target_activity(target: &Path, create: bool) -> io::Result<Option<crate::sys::fs::Lock>> {
    match shared_activity(target, TARGET_ACTIVITY, create) {
        Err(error) if !create && error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            ) && !target.join(TARGET_ACTIVITY).try_exists()? =>
        {
            Ok(None)
        }
        result => result.map(Some),
    }
}

fn shared_activity(dir: &Path, name: &str, create: bool) -> io::Result<crate::sys::fs::Lock> {
    let path = dir.join(name);
    let deadline = Instant::now() + DEMOTION;
    let mut wait = Duration::from_millis(1);
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for `{}`", path.display()),
            ));
        }
        match crate::sys::fs::vanished(crate::sys::fs::Lock::shared(&path)) {
            Ok(lock) if crate::sys::fs::names(&path, &lock) => return Ok(lock),
            Ok(_) => {} // A clean removed the name before acquisition. Open its replacement.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if create {
                    fs::create_dir_all(dir)?;
                }
                match crate::sys::fs::vanished(crate::sys::fs::open_lock(&path)) {
                    Ok(_) => continue,
                    Err(error) if create && error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_millis(100));
    }
}

/// Whether a command holds the activity lock of the workspace whose state is in `dir`. It makes no lock.
pub(crate) fn active(dir: &Path) -> bool {
    crate::sys::fs::held(&dir.join(ACTIVITY))
}

/// Demotes each idle root of `roots` whose last use is not newer than `used`, from the index `next` on (disk spec D7).
/// A demotion takes the state and target locks without waiting. It removes only the files in each `deps/` directory.
fn demote(roots: &Roots, used: i64, next: &mut usize) {
    while let Some(idle) = roots.idle.get(*next).filter(|idle| idle.used <= used) {
        *next += 1;
        // A command that holds the lock keeps its workspace whole, and its operation takes back each item that it reads.
        // A lock that does not open leaves the placements, which then only keep their blocks.
        let Ok(_lock) = crate::sys::fs::lock_file(&idle.state.join(ACTIVITY)) else {
            continue;
        };
        let Ok(_target) = crate::sys::fs::lock_file(&idle.target.join(TARGET_ACTIVITY)) else {
            // A different store can hold the target. An absent or inaccessible target also stays untouched.
            continue;
        };
        // `target/<profile>/deps/` and `target/<target>/<profile>/deps/`. A directory that does not list gives no entry.
        let children = |dir: &Path| {
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
        };
        for first in children(&idle.target) {
            for dir in std::iter::once(first.clone()).chain(children(&first)) {
                // An entry that does not go only keeps its blocks, and the next demotion tries it again.
                for placed in children(&dir.join("deps")) {
                    drop(crate::sys::fs::remove_protected(&placed));
                }
            }
        }
    }
}

/// Visits each file without following links. One open directory per level bounds the stack by the host descriptor limit.
/// When a scan needs the age of the item, take it from the first lookup.
fn visit_files(
    path: &Path,
    mut changed: Option<&mut i64>,
    visit: &mut impl FnMut(&Path, fs::Metadata) -> io::Result<()>,
) -> io::Result<()> {
    let mut directories = Vec::new();
    let mut next = Some(path.to_owned());
    loop {
        if let Some(current) = next.take() {
            match crate::sys::fs::vanished(fs::symlink_metadata(&current)) {
                Ok(stat) => {
                    if let Some(changed) = changed.take() {
                        // A link takes the age of its target. On Windows the standard metadata lacks the change time.
                        *changed = if cfg!(unix) && !stat.is_symlink() {
                            crate::sys::fs::Metadata::of(&stat).changed()
                        } else {
                            crate::sys::fs::metadata(path).map_or(0, |metadata| metadata.changed())
                        };
                    }
                    if stat.is_dir() {
                        if let Some(reader) = read_directory(&current)? {
                            directories.push((current, reader));
                        }
                    } else {
                        visit(&current, stat)?;
                    }
                }
                // A concurrent publisher, collector, or flush can remove an entry between listing and stat.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).at(&current),
            }
        }
        let Some((dir, reader)) = directories.last_mut() else {
            return Ok(());
        };
        match reader.next() {
            Some(Ok(entry)) => next = Some(entry.path()),
            Some(Err(error)) if error.kind() == io::ErrorKind::NotFound => {}
            Some(Err(error)) => return Err(error).at(dir),
            None => {
                directories.pop();
            }
        }
    }
}

/// Optional areas and entries removed since the listing occupy no store space.
fn read_directory(path: &Path) -> io::Result<Option<fs::ReadDir>> {
    match crate::sys::fs::vanished(fs::read_dir(path)) {
        Ok(reader) => Ok(Some(reader)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).at(path),
    }
}

/// The nanoseconds since the epoch at which the operation `id` began, which its ID holds (`store::operation_id`).
pub(crate) fn began(id: &str) -> Option<i64> {
    i64::from_str_radix(id.split('-').nth(1)?, 16).ok()
}

fn mine(id: &str) -> bool {
    super::this_boot(id) && id.split('-').nth(2) == Some(format!("{:x}", std::process::id()).as_str())
}

fn taken<'t>(taken: &'t mut Vec<(PathBuf, FastSet<String>)>, root: &Path) -> &'t mut FastSet<String> {
    let at = match taken.iter().position(|(held, _)| held == root) {
        Some(at) => at,
        None => {
            taken.push((root.to_path_buf(), FastSet::default()));
            taken.len() - 1
        }
    };
    &mut taken[at].1
}

/// What an eviction did ([`Store::evict`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Evicted {
    /// The physical bytes of the items that it removed.
    pub(crate) removed: u64,
    /// The physical bytes of the store after it.
    pub(crate) after: u64,
    /// The live set: the physical bytes that the running commands hold or wrote.
    pub(crate) live: u64,
    /// The physical bytes of the items that it can still remove: past its target, or in a batch that waits for an
    /// operation of another process.
    pub(crate) left: u64,
}

/// Whether a sweep or a pass of the evictor starts no more removal: it is past `deadline`, or an interrupt asks the
/// command to stop. A stop leaves each item whole.
fn stops(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|deadline| Instant::now() >= deadline) || crate::sys::rt::interrupted()
}

/// Fails with `Interrupted` after an interrupt. A sweep or a pass of the evictor checks it between its phases, so a pass
/// that an interrupt stops acts on no scan that the interrupt cut, and writes no sweep record from one.
fn go_on() -> io::Result<()> {
    match crate::sys::rt::interrupted() {
        true => Err(io::ErrorKind::Interrupted.into()),
        false => Ok(()),
    }
}

fn entries(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    if let Some(reader) = read_directory(dir)? {
        for item in reader {
            match item {
                Ok(entry) => {
                    let name = entry
                        .file_name()
                        .into_string()
                        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "store item name is not valid UTF-8"))
                        .at(dir)?;
                    names.push(name);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).at(dir),
            }
        }
    }
    Ok(names)
}

/// Whether the entry `name` is the temporary file or directory of a writer: `.<name>.<pid>-<n>` or `<name>.tmp`.
fn temporary(name: &str) -> bool {
    name.starts_with('.') || name.ends_with(".tmp")
}

/// A scan of the store under way. Each method scans one part of the store.
struct Scanning<'s> {
    store: &'s Store,
    roots: &'s Roots,
    workspaces: std::borrow::Cow<'s, FastSet<String>>,
    now: i64,
    ci: bool,
    /// When the first live operation began.
    begun: Option<i64>,
    /// Each operation that a crash can have cut: of an earlier boot, with its mark and no process that holds it.
    dead: FastSet<String>,
    scan: Scan,
}

impl Scanning<'_> {
    fn rooted(&self, name: &str) -> bool {
        self.roots.unread || self.roots.live.contains(name)
    }

    /// Whether an item that changed at `changed` is live: it changed after a live operation began, which can still
    /// read what it wrote.
    fn fresh(&self, changed: i64) -> bool {
        self.begun.is_some_and(|begun| begun < changed)
    }

    /// Whether the temporary file or directory of a writer at `path` changed in the last day, so it stays.
    fn recent(&self, path: &Path) -> bool {
        crate::sys::fs::metadata(path).is_ok_and(|metadata| self.now - metadata.changed() <= DAY)
    }

    fn outputs(&mut self) {
        let results = self.store.area("results", super::RESULT);
        let listed = self.scan.entries(&results);
        let (mut cut, mut records) = (FastSet::default(), FastSet::default());
        // Only a dead operation cuts a record, so a scan with none reads no record here.
        for entry in listed.iter().filter(|_| !self.dead.is_empty()) {
            let decoded = fs::read(results.join(entry))
                .ok()
                .and_then(|bytes| super::decode_result(&bytes));
            if let Some((.., recorded)) = decoded.filter(|(.., recorded)| self.dead.contains(&recorded.operation)) {
                cut.insert(recorded.dir);
                records.insert(entry);
            }
        }
        let mut outputs = FastSet::default();
        let mut unrooted = Vec::new();
        let out = self.store.root.join("out");
        for entry in self.scan.entries(&out) {
            let (path, name) = (out.join(&entry), format!("out/{entry}"));
            let changed = crate::sys::fs::metadata(&path).map_or(0, |metadata| metadata.changed());
            let gone = cut.contains(&name);
            let live = (self.rooted(&name) || self.fresh(changed)) && !gone;
            if live {
                outputs.insert(name.clone());
            } else if !self.roots.items.contains_key(&name) {
                unrooted.push((path, name, gone));
                continue;
            }
            self.scan.add(&path, name, Class::Outputs, (true, live, gone));
        }
        // A rooted output keeps the blocks of a debug file that an unrooted output also links.
        for (path, name, gone) in unrooted {
            self.scan.add(&path, name, Class::Outputs, (true, false, gone));
        }
        // A record goes in the batch of the output directory that it names, and takes its root and its last use. A
        // record of a cut operation goes at once.
        let mut invocations = FastSet::default();
        let mut owners: FastMap<String, (Vec<String>, i64)> = FastMap::default();
        let mut passes = FastMap::default();
        for entry in &listed {
            let (path, name) = (results.join(entry), format!("{}/{entry}", area_name(&results)));
            let head = super::head(&path);
            let gone = records.contains(entry);
            let live = !gone && (self.rooted(&name) || head.as_ref().is_some_and(|(_, dir, _)| outputs.contains(dir)));
            let at = self.scan.items.len();
            self.scan.add(&path, name, Class::Outputs, (!gone, live, gone));
            if let (Some(item), Some((result, dir, invocation))) = (self.scan.items.last_mut(), head) {
                let key = invocation.hex().digits(super::NAME).to_owned();
                if live {
                    invocations.insert(key.clone());
                } else if self.ci && !gone && dir.is_empty() {
                    passes.insert(result, (at, key.clone()));
                }
                let (dirs, newest) = owners.entry(key).or_default();
                dirs.push(dir.clone());
                *newest = item.changed.max(*newest);
                item.owners.push(dir);
            }
        }
        // A pass has no output, so no state holds it. The note of its test holds the 32 bytes of its key.
        'search: for area in [super::HISTORY_NOTES, super::LIST_NOTES] {
            if passes.is_empty() {
                break;
            }
            let notes = self.store.root.join(area);
            for entry in self.scan.entries(&notes) {
                // A note that does not read gives its test no pass.
                for key in fs::read(notes.join(entry)).unwrap_or_default().array_windows() {
                    if let Some((at, invocation)) = passes.remove(&crate::digest::B3::from_bytes(*key)) {
                        self.scan.items[at].live = true;
                        invocations.insert(invocation);
                        if passes.is_empty() {
                            break 'search;
                        }
                    }
                }
            }
        }
        let invoked = self.store.area("invocations", super::INVOCATION);
        for entry in self.scan.entries(&invoked) {
            let (path, name) = (invoked.join(&entry), format!("{}/{entry}", area_name(&invoked)));
            // A saved build can name an invocation even when it has no result record.
            let live = invocations.contains(&entry) || self.rooted(&name);
            self.scan.add(&path, name, Class::Outputs, (true, live, false));
            // A lookup finds a result only through this record, so it goes after the newest one.
            if let (Some(item), Some((dirs, newest))) = (self.scan.items.last_mut(), owners.remove(&entry)) {
                item.changed = item.changed.max(newest);
                item.owners = dirs;
            }
        }
        // A format record holds its blob while it is younger than the age of its class.
        let mut named = FastSet::default();
        let formats = self.store.area("formats", super::FORMAT);
        for entry in self.scan.entries(&formats) {
            let path = formats.join(&entry);
            let young = crate::sys::fs::metadata(&path)
                .is_ok_and(|metadata| self.now - metadata.changed() <= Class::Outputs.age());
            if let (true, Some(Some(blob))) = (young || self.ci, super::drift(&path)) {
                named.insert(format!("{}/{}", super::BLOBS, blob.hex().digits(super::NAME)));
            }
            self.scan.add(
                &path,
                format!("{}/{entry}", area_name(&formats)),
                Class::Outputs,
                (false, self.ci, false),
            );
        }
        let blobs = self.store.root.join(super::BLOBS);
        for entry in self.scan.entries(&blobs) {
            let name = format!("{}/{entry}", super::BLOBS);
            let live = named.contains(&name) || (!self.ci && self.rooted(&name));
            self.scan
                .add(&blobs.join(&entry), name, Class::Blobs, (true, live, false));
        }
    }

    fn trees(&mut self, states: &[String]) {
        // The `.last` file of a workspace that is gone goes with it.
        let state = self.store.root.join("state");
        let gone: FastSet<String> = (states.iter())
            .filter(|id| !self.workspaces.contains(*id) && state.join(id).join("root").is_file())
            .map(|id| super::last_view(id))
            .collect();
        let receipts = self.store.area("receipts", super::RECEIPT);
        for (area, class) in [(super::VIEWS, Class::Outputs), ("src-v1", Class::Sources)] {
            let dir = self.store.root.join(area);
            for entry in self
                .scan
                .entries(&dir)
                .into_iter()
                .filter(|entry| !entry.ends_with(".lock"))
            {
                let (path, name) = (dir.join(&entry), format!("{area}/{entry}"));
                if temporary(&entry) {
                    let live = self.recent(&path);
                    self.scan.add(&path, name, Class::Staging, (false, live, false));
                    continue;
                }
                let live = (class == Class::Outputs || !self.ci) && self.rooted(&name);
                // A `.last` file names the view of its workspace, and goes when no workspace holds it.
                let (batched, gone) = (!entry.ends_with(".last"), gone.contains(&name));
                self.scan.add(&path, name, class, (batched, live, gone));
                // The receipt of a tree counts with its tree, and goes before it.
                if class == Class::Sources {
                    let (logical, bytes) =
                        self.scan
                            .walk_with(&receipts.join(&entry), self.scan.items.len() - 1, None, None);
                    if let Some(item) = self.scan.items.last_mut() {
                        item.logical = item.logical.saturating_add(logical);
                        item.bytes = item.bytes.saturating_add(bytes);
                    }
                }
            }
        }
    }

    fn notes(&mut self) {
        let receipts = self.store.area("receipts", super::RECEIPT);
        let index = area_name(&self.store.area("index", super::INDEX));
        for (area, class) in [
            (super::GIT, Class::Sources),
            (index.as_str(), Class::Sources),
            (super::FETCH_NOTES, Class::Sources),
            ("locks-v1", Class::Sources),
            (crate::sys::fs::DIGEST_NOTES, Class::Outputs),
            (crate::sys::fs::MATERIALIZED_NOTES, Class::Outputs),
            (crate::sys::fs::PROBE_NOTES, Class::Toolchains),
            (crate::sys::fs::TYPE_NOTES, Class::Outputs),
            (super::LIST_NOTES, Class::Outputs),
            (super::HISTORY_NOTES, Class::Outputs),
            (super::LAUNCH_NOTES, Class::Outputs),
            (super::ENVIRONMENT_NOTES, Class::Outputs),
            (super::PROGRAMS, Class::Outputs),
        ] {
            let dir = self.store.root.join(area);
            for entry in self.scan.entries(&dir) {
                let (path, name) = (dir.join(&entry), format!("{area}/{entry}"));
                match (area, entry.ends_with(".lock")) {
                    // A claim file is a lock, with the metadata that its last holder offered. One that no process
                    // holds is staging data: the next claim of its key makes it again. An incremental compile claims
                    // its prediction, so each edit of a unit takes a new file.
                    ("locks-v1", true) => {
                        let live = crate::sys::fs::held(&path.with_extension(""));
                        self.scan.add(&path, name, Class::Staging, (false, live, false));
                    }
                    (_, true) => {}
                    // The note of a launch serves another worktree. The own note of a run keeps its passes for the next
                    // job.
                    (super::LAUNCH_NOTES, false) => self.scan.add(&path, name, class, (true, false, false)),
                    (_, false) => {
                        let live = self.ci && class == Class::Outputs;
                        self.scan.add(&path, name, class, (false, live, false));
                    }
                }
            }
        }
        let paths = receipts.join("path");
        for entry in self.scan.entries(&paths) {
            let workspace = entry.split('-').next().unwrap_or_default();
            let live = self.workspaces.contains(workspace);
            let name = format!("{}/path/{entry}", area_name(&receipts));
            self.scan
                .add(&paths.join(&entry), name, Class::Sources, (false, live, !live));
        }
        // A receipt whose tree is gone counts in the bytes of the store only. Each package receipt stays, because audits
        // read it.
        let trees = self.store.root.join("src-v1");
        for entry in self
            .scan
            .entries(&receipts)
            .into_iter()
            .filter(|entry| entry != "path" && !trees.join(entry).exists())
        {
            match entry.as_str() {
                "package" => {
                    let name = format!("{}/package", area_name(&receipts));
                    self.scan
                        .add(&receipts.join(entry), name, Class::Logs, (false, true, false));
                }
                _ => self.scan.permanent(&receipts.join(entry)),
            }
        }
    }

    fn slots(&mut self) {
        let slots = self.store.root.join(super::slot::AREA);
        for workspace in self.scan.entries(&slots) {
            let dir = slots.join(&workspace);
            let name = format!("{}/{workspace}", super::slot::AREA);
            // The slots of a workspace that is gone go as one item, with their locks, once no lock is held.
            if !self.workspaces.contains(&workspace) {
                // The libraries of a slot are links, so they count no bytes.
                let (mut logical, mut bytes) = (0, 0);
                for entry in self
                    .scan
                    .entries(&dir)
                    .into_iter()
                    .filter(|entry| !entry.ends_with(".libraries"))
                {
                    let path = dir.join(&entry);
                    let (length, physical) = if path.is_dir() && !entry.contains('.') {
                        self.scan.slot(&self.store.root, &path)
                    } else {
                        self.scan.walk(&path)
                    };
                    (logical, bytes) = (logical + length, bytes + physical);
                }
                self.scan.items.push(Item {
                    changed: crate::sys::fs::metadata(&dir).map_or(0, |metadata| metadata.changed()),
                    name,
                    class: Class::Incremental,
                    batched: false,
                    bytes,
                    logical,
                    live: false,
                    gone: true,
                    owners: Vec::new(),
                });
                continue;
            }
            let live = self.roots.slots && !self.roots.idle.iter().any(|idle| idle.state.ends_with(&workspace));
            for entry in self
                .scan
                .entries(&dir)
                .into_iter()
                .filter(|entry| entry.ends_with(".lock"))
            {
                let slot = entry.trim_end_matches(".lock");
                // A slot takes the change time of its lock, which each compile writes.
                let changed = crate::sys::fs::metadata(&dir.join(&entry)).map_or(0, |metadata| metadata.changed());
                // The libraries of a slot are links, so they count no bytes.
                let (mut logical, mut bytes) = (0, 0);
                for part in [
                    entry.clone(),
                    slot.to_owned(),
                    format!("{slot}.out"),
                    format!("{slot}.link"),
                    format!("{slot}.stat"),
                ] {
                    let path = dir.join(&part);
                    let (length, physical) = if part == slot {
                        self.scan.slot(&self.store.root, &path)
                    } else {
                        self.scan.walk(&path)
                    };
                    (logical, bytes) = (logical + length, bytes + physical);
                }
                self.scan.items.push(Item {
                    name: format!("{name}/{slot}"),
                    class: Class::Incremental,
                    batched: false,
                    changed,
                    bytes,
                    logical,
                    live: live || crate::sys::fs::held(&dir.join(slot)),
                    gone: false,
                    owners: Vec::new(),
                });
            }
        }
    }

    fn marks(&mut self) {
        let tmp = self.store.root.join("tmp");
        // Crash recovery keeps the mark through this boot. No published record names a private file, so each one goes
        // once its operation is dead. The lock of a mark comes before its first file, so this reads it after the names.
        // Measure these items before the mark so each shared block gets the correct owner.
        for entry in self.scan.entries(&tmp) {
            let mark = tmp.join(&entry);
            let (mut logical, mut bytes) = (0, 0);
            let mut parts = self.scan.entries(&mark);
            let ended = !crate::sys::fs::held(&mark.join("operation"));
            for part in parts.extract_if(.., |part| ended && !crate::sys::fs::MARK.contains(&&**part)) {
                let name = format!("tmp/{entry}/{part}");
                self.scan
                    .add(&mark.join(part), name, Class::Staging, (true, false, true));
            }
            for part in parts {
                let (length, physical) = if part.ends_with(".incr") {
                    self.scan.slot(&self.store.root, &mark.join(part))
                } else {
                    self.scan.walk(&mark.join(part))
                };
                (logical, bytes) = (logical + length, bytes + physical);
            }
            let dead = self.dead.contains(&entry);
            self.scan.items.push(Item {
                name: format!("tmp/{entry}"),
                class: Class::Staging,
                batched: dead,
                changed: crate::sys::fs::metadata(&mark).map_or(0, |metadata| metadata.changed()),
                bytes,
                logical,
                live: !dead,
                gone: dead,
                owners: Vec::new(),
            });
        }
    }

    fn states(&mut self, states: &[String]) {
        let state = self.store.root.join("state");
        for workspace in states {
            let dir = state.join(workspace);
            if self.workspaces.contains(workspace) {
                for entry in self.scan.entries(&dir) {
                    let (path, name) = (dir.join(&entry), format!("state/{workspace}/{entry}"));
                    let held = self.roots.items.contains_key(name.trim_end_matches(".lock"));
                    // The state of another build of subrosa roots nothing. The mark of a lost state ends with the sweep
                    // of `--ci` that read it.
                    let (class, live) = match () {
                        () if temporary(&entry) => (Class::Staging, self.recent(&path)),
                        () if entry == super::UNSAVED => (Class::Staging, false),
                        () if entry.starts_with("state-") && !held => (Class::Abandoned, false),
                        () => (Class::Logs, true),
                    };
                    let gone = self.ci && entry == super::UNSAVED;
                    self.scan.add(&path, name, class, (false, live, gone));
                }
                continue;
            }
            // A workspace with a `root` file is gone. One with none goes by the age of its newest file.
            let gone = dir.join("root").is_file();
            let newest = (self.scan.entries(&dir).iter())
                .filter_map(|entry| crate::sys::fs::metadata(&dir.join(entry)).ok())
                .map(|metadata| metadata.changed())
                .max()
                .unwrap_or(0);
            let (logical, bytes) = self.scan.walk(&dir);
            self.scan.items.push(Item {
                name: format!("state/{workspace}"),
                class: Class::Abandoned,
                batched: false,
                changed: newest,
                bytes,
                logical,
                live: false,
                gone,
                owners: Vec::new(),
            });
        }
    }

    fn toolchains(&mut self) {
        // A view, a component, a file, or a channel manifest of a toolchain lives while a root holds it. Each goes in a
        // batch, because an operation looks it up by its name. The notes of rates stay.
        let toolchains = self.store.root.join(super::TOOLCHAINS);
        let files = toolchains.join("files");
        let parts = (self.scan.entries(&files).into_iter())
            .filter(|dir| !temporary(dir))
            .map(|dir| format!("files/{dir}"));
        for part in parts.chain(["sysroots", "borrowed", "components", "manifests", "drivers"].map(str::to_owned)) {
            let dir = toolchains.join(&part);
            for entry in self
                .scan
                .entries(&dir)
                .into_iter()
                .filter(|entry| !entry.ends_with(".lock"))
            {
                let (path, name) = (dir.join(&entry), format!("{}/{part}/{entry}", super::TOOLCHAINS));
                if temporary(&entry) {
                    self.scan
                        .add(&path, name, Class::Staging, (false, self.recent(&path), false));
                    continue;
                }
                let live = self.rooted(&name);
                if part != "sysroots" {
                    self.scan.add(&path, name, Class::Toolchains, (true, live, false));
                    continue;
                }
                // A view holds links or clones of the files of its components, so it counts no bytes.
                self.scan.items.push(Item {
                    changed: crate::sys::fs::metadata(&path).map_or(0, |metadata| metadata.changed()),
                    name,
                    class: Class::Toolchains,
                    batched: true,
                    bytes: 0,
                    logical: 0,
                    live,
                    gone: false,
                    owners: Vec::new(),
                });
            }
        }
        for entry in self.scan.entries(&files).into_iter().filter(|entry| temporary(entry)) {
            let path = files.join(&entry);
            let name = format!("{}/files/{entry}", super::TOOLCHAINS);
            self.scan
                .add(&path, name, Class::Staging, (false, self.recent(&path), false));
        }
        let rates = toolchains.join("rates");
        if rates.exists() {
            let name = format!("{}/rates", super::TOOLCHAINS);
            self.scan.add(&rates, name, Class::Toolchains, (false, true, false));
        }
    }

    fn others(&mut self) {
        let (results, invoked) = (
            self.store.area("results", super::RESULT),
            self.store.area("invocations", super::INVOCATION),
        );
        let (formats, receipts) = (
            self.store.area("formats", super::FORMAT),
            self.store.area("receipts", super::RECEIPT),
        );
        let index = self.store.area("index", super::INDEX);
        let scanned = [&results, &invoked, &formats, &receipts, &index].map(|dir| area_name(dir));
        let known = [
            "out",
            "tmp",
            "state",
            "src-v1",
            "locks-v1",
            super::VIEWS,
            super::GIT,
            super::FETCH_NOTES,
            super::BLOBS,
            super::TOOLCHAINS,
            super::slot::AREA,
            crate::sys::fs::DIGEST_NOTES,
            crate::sys::fs::MATERIALIZED_NOTES,
            crate::sys::fs::PROBE_NOTES,
            crate::sys::fs::TYPE_NOTES,
            super::LIST_NOTES,
            super::HISTORY_NOTES,
            super::LAUNCH_NOTES,
            super::ENVIRONMENT_NOTES,
            super::PROGRAMS,
        ];
        let kept = ["CACHEDIR.TAG", super::EMPTY, super::LOG_NOTES];
        let mut replaced = Vec::new();
        for entry in self.scan.entries(&self.store.root) {
            let path = self.store.root.join(&entry);
            match entry.as_str() {
                GC => {
                    // The trash of a sweep that stopped goes. The record and its locks stay, in the bytes of the store.
                    for name in self.scan.entries(&path) {
                        match name.as_str() {
                            name if self.scan.credits.is_some()
                                && (name == credits::INDEX || name.strip_suffix(".tmp") == Some(credits::INDEX)) =>
                            {
                                replaced.push(path.join(name));
                            }
                            "trash" => {
                                let name = format!("{GC}/trash");
                                self.scan
                                    .add(&path.join("trash"), name, Class::Staging, (false, false, true));
                            }
                            _ => self.scan.permanent(&path.join(name)),
                        }
                    }
                }
                _ if entry == super::LOG_NOTES => self.scan.add(&path, entry, Class::Logs, (false, true, false)),
                // An output directory or a slot holds each split debug file that an object names, and counted it. A
                // file with no other name counts here until the end of the sweep removes it.
                _ if entry == super::SPLITS => self.scan.permanent(&path),
                _ if kept.contains(&entry.as_str()) => self.scan.permanent(&path),
                _ if known.contains(&entry.as_str()) || scanned.contains(&entry) => {}
                // An area of another format version, or another entry, is abandoned.
                _ => self.scan.add(&path, entry, Class::Abandoned, (false, false, false)),
            }
        }
        // The old index and its interrupted replacement can share an inode or extents with another store name.
        for path in replaced {
            let (_, bytes) = self.scan.walk_with(&path, INDEX_OWNER, None, None);
            self.scan.index_bytes = self.scan.index_bytes.saturating_add(bytes);
        }
    }
}

impl Store {
    /// Runs one sweep: it removes the batches whose operations ended, then each item that no root holds and that is
    /// older than its class, then the items of the oldest use until the store is at most `target` bytes. Before an item
    /// that an idle root holds, each idle root of its use is demoted (disk spec D7). No live item goes. Records, notes,
    /// slots, git caches, staging, and abandoned data go at once. Each other item goes in a new batch. With `ci`, an item
    /// goes when no root holds it, at any age, and the target takes only sources and blobs. The caller holds the lock of
    /// the sweep, and no operation.
    pub(crate) fn sweep(
        &self,
        roots: &Roots,
        target: impl Fn(u64, u64) -> u64,
        ci: bool,
        deadline: Option<Instant>,
    ) -> io::Result<Swept> {
        // A sweep removes the marks that a recovery reads.
        self.recover()?;
        let mut swept = Swept::default();
        // The scan counts each byte that the growth record holds now, and the sweep takes those bytes out. A command
        // that wrote before the scan and closes after this read counts twice, so the next sweep can start early.
        let counted = self.growth().map_or(0, |growth| growth.written);
        self.complete(roots, (deadline, ci), &mut swept)?;
        let completed = swept.items;
        let now = crate::sys::fs::nanos(SystemTime::now());
        go_on()?;
        let mut scan = self.scan(roots, now, ci, true)?;
        go_on()?;
        let working = scan.working(roots, ci, now);
        let removal = |item: &Item| {
            let (used, rooted) = item.used(roots, ci);
            (item.live, !item.expired((roots, ci), rooted, now), used)
        };
        let order = scan.order(removal);
        #[cfg(target_os = "macos")]
        scan.assign(order.iter().rev().copied());
        swept.before = scan.bytes.saturating_add(swept.removed);
        let target = target(scan.bytes, working);
        let mut kept = scan.bytes;
        let (mut batch, mut demoted) = (Vec::new(), 0);
        for item in order
            .into_iter()
            .map(|index| &scan.items[index])
            .take_while(|item| !item.live)
        {
            if stops(deadline) {
                break;
            }
            if removal(item).1 && kept <= target {
                continue;
            }
            // An item that an idle root holds goes only past the target. The idle roots of its use go first.
            if let (used, true) = item.used(roots, ci) {
                demote(roots, used, &mut demoted);
            }
            if item.batched {
                if batch.len() < BATCHED {
                    kept = kept.saturating_sub(item.bytes);
                    batch.push(item.name.clone());
                }
                continue;
            }
            match self.remove(&item.name, false, &mut swept.removed) {
                Ok(true) => {
                    kept = kept.saturating_sub(item.bytes);
                    swept.items += 1;
                }
                Ok(false) => {}
                Err(_) => swept.left.push(item.name.clone()),
            }
        }
        go_on()?;
        if !batch.is_empty() {
            // A record goes before each output directory. A mark goes after each output directory, so a reader trusts
            // no record of a cut operation.
            let records = [("results", super::RESULT), ("invocations", super::INVOCATION)]
                .map(|(name, kind)| area_name(&self.area(name, kind)));
            batch.sort_by_key(|name| match () {
                () if records.iter().any(|records| name.starts_with(records)) => 0,
                () if name.starts_with("tmp/") => 2,
                () => 1,
            });
            self.add_batch(u64::try_from(now).unwrap_or_default(), batch, |_| true)?;
            self.complete(roots, (deadline, ci), &mut swept)?;
            go_on()?;
        }
        self.prune_splits(&mut swept)?;
        swept.waiting = waiting(&self.swept().unwrap_or_default(), &scan.items);
        // A reader, external clone, or snapshot can retain blocks after their last store name goes.
        if swept.items != completed || !swept.left.is_empty() {
            scan = self.scan(roots, now, ci, true)?;
            #[cfg(target_os = "macos")]
            scan.assign(0..scan.items.len());
        }
        go_on()?;
        let end = u64::try_from(crate::sys::fs::nanos(SystemTime::now())).unwrap_or_default();
        swept.after = self.account_scan(&mut scan, counted, Some(end))?;
        let free = crate::sys::fs::free(&self.root).map_or(0, |(_, free)| free);
        let (physical, left) = (swept.after, swept.left.clone());
        self.change_sweep(|sweep| {
            sweep.time = end;
            sweep.physical = physical;
            sweep.free = free;
            sweep.working = working;
            sweep.left = left;
        })?;
        Ok(swept)
    }

    /// Adds the batch `names`, which the scan at `scanned` found, to the sweep record. It waits for each operation that runs
    /// and that `waits` selects. An operation that begins before the batch is in the record does not read the batch. So
    /// the list is made again after that. The first list protects the names when this process ends between the two.
    fn add_batch(&self, scanned: u64, names: Vec<String>, waits: impl Fn(&String) -> bool) -> io::Result<()> {
        let running =
            || -> io::Result<Vec<String>> { Ok(self.operations(false)?.into_iter().filter(&waits).collect()) };
        let operations = running()?;
        self.change_sweep(|sweep| {
            sweep.batches.push(Batch {
                scanned,
                names,
                operations,
            });
        })?;
        let operations = running();
        self.change_sweep(|sweep| {
            let operations = match operations {
                Ok(held) => held,
                Err(error) => {
                    // An incomplete operation list cannot authorize removal of this batch.
                    sweep.batches.retain(|batch| batch.scanned != scanned);
                    return Err(error);
                }
            };
            if let Some(written) = sweep.batches.iter_mut().rfind(|written| written.scanned == scanned) {
                written.operations = operations;
            }
            Ok(())
        })?
    }

    /// Frees space while a command works: it removes items until the store is at most `target` bytes, the cheapest
    /// loss first: abandoned, staging, and temporary data, then free slots with outputs and records that no root holds,
    /// oldest use first, then outputs and records that only idle roots hold (disk spec D7). So the edits of each worktree
    /// lose the outputs of earlier edits before their slots. No live item goes, and no item in [`TAKEN`]. Its batch
    /// lists only the operations of other processes, and is a pin of this process. The caller holds the lock of the
    /// sweep.
    pub(crate) fn evict(&self, roots: &Roots, target: u64) -> io::Result<Evicted> {
        self.recover()?;
        let mut swept = Swept::default();
        let counted = self.growth().map_or(0, |growth| growth.written);
        self.complete(roots, (None, false), &mut swept)?;
        let completed = swept.items;
        let now = crate::sys::fs::nanos(SystemTime::now());
        go_on()?;
        let mut scan = self.scan(roots, now, false, true)?;
        go_on()?;
        let rank = |item: &Item| match item.class {
            Class::Abandoned | Class::Staging => Some(0),
            Class::Incremental | Class::Outputs => Some(1 + u8::from(item.used(roots, false).1)),
            _ => None,
        };
        // The live set: what a live operation wrote, a slot that a lock holds, and what this process took.
        let begun = self.operations(false)?.iter().filter_map(|id| began(id)).min();
        let mut pins = PINS.lock();
        let held = taken(&mut TAKEN.lock(), &self.root).clone();
        drop(pins);
        let eligible = |item: &Item| !item.live && !held.contains(&item.name) && rank(item).is_some();
        let order = scan.order(|item| (!eligible(item), rank(item), item.used(roots, false).0));
        #[cfg(target_os = "macos")]
        scan.assign(order.iter().rev().copied());
        let live = (scan.items.iter())
            .filter(|item| {
                let wrote = item.class != Class::Incremental && begun.is_some_and(|begun| begun < item.changed);
                held.contains(&item.name) || wrote || (item.class == Class::Incremental && item.live)
            })
            .map(|item| item.bytes)
            .fold(0, u64::saturating_add);
        let (mut kept, mut left, mut batch, mut demoted) = (scan.bytes, 0u64, Vec::new(), 0);
        for item in order
            .into_iter()
            .map(|index| &scan.items[index])
            .take_while(|item| eligible(item))
        {
            if stops(None) {
                break;
            }
            if kept <= target || (item.batched && batch.len() >= BATCHED) {
                left = left.saturating_add(item.bytes);
                continue;
            }
            // An output that an idle root holds: the idle roots of its use go first.
            if rank(item) == Some(2) {
                demote(roots, item.used(roots, false).0, &mut demoted);
            }
            if item.batched {
                kept = kept.saturating_sub(item.bytes);
                batch.push(item.name.clone());
                continue;
            }
            match self.remove(&item.name, false, &mut swept.removed) {
                Ok(true) => {
                    kept = kept.saturating_sub(item.bytes);
                    swept.items += 1;
                }
                Ok(false) => left = left.saturating_add(item.bytes),
                Err(_) => swept.left.push(item.name.clone()),
            }
        }
        // The batch and its pin go in under the lock of the pins, which each hold of this process takes first. So a
        // name that an operation took meanwhile stays, and each later look up takes its name back.
        pins = PINS.lock();
        {
            let mut active = TAKEN.lock();
            let held = taken(&mut active, &self.root);
            batch.retain(|name| !held.contains(name));
        }
        if !batch.is_empty() {
            let scanned = u64::try_from(now).unwrap_or_default();
            let names = batch.iter().cloned().collect();
            match pins.iter_mut().find(|(root, _)| *root == self.root) {
                Some((_, batches)) => batches.push((scanned, names)),
                None => pins.push((self.root.clone(), vec![(scanned, names)])),
            }
            self.add_batch(scanned, batch, |id| !mine(id))?;
        }
        drop(pins);
        self.complete(roots, (None, false), &mut swept)?;
        go_on()?;
        self.prune_splits(&mut swept)?;
        let waiting = waiting(&self.swept().unwrap_or_default(), &scan.items);
        if swept.items != completed || !swept.left.is_empty() {
            scan = self.scan(roots, now, false, true)?;
            #[cfg(target_os = "macos")]
            scan.assign(0..scan.items.len());
        }
        go_on()?;
        let after = self.account_scan(&mut scan, counted, None)?;
        let free = crate::sys::fs::free(&self.root).map_or(0, |(_, free)| free);
        self.change_sweep(|sweep| {
            sweep.physical = after;
            sweep.free = free;
        })?;
        Ok(Evicted {
            removed: swept.removed,
            after,
            live,
            left: left.saturating_add(waiting),
        })
    }

    /// The bytes of each class of the store, and of the store. It scans as a sweep does, and removes nothing.
    pub(crate) fn stats(&self, roots: &Roots, (budgets, filesystem): (Budgets, u64)) -> io::Result<Stats> {
        let now = crate::sys::fs::nanos(SystemTime::now());
        let scan = self.scan(roots, now, false, false)?;
        let working = scan.working(roots, false, now);
        #[cfg(target_os = "macos")]
        let scan = {
            let mut scan = scan;
            // A flush can retain a private clone after publication. The published item owns their shared extents.
            let order = scan.order(|item| {
                let (used, rooted) = item.used(roots, false);
                (
                    item.class != Class::Staging,
                    item.live || rooted,
                    !item.expired((roots, false), rooted, now),
                    used,
                )
            });
            scan.assign(order.into_iter().rev());
            scan
        };
        let sweep = self.swept().unwrap_or_default();
        let classes = Class::ALL.map(|class| {
            let mut counted = Counted {
                name: class.name(),
                ..Counted::default()
            };
            for item in scan.items.iter().filter(|item| item.class == class) {
                counted.logical = counted.logical.saturating_add(item.logical);
                counted.physical = counted.physical.saturating_add(item.bytes);
                let kept = if item.live || item.used(roots, false).1 {
                    &mut counted.pinned
                } else {
                    &mut counted.reclaimable
                };
                *kept = kept.saturating_add(item.bytes);
                counted.items += 1;
            }
            counted
        });
        Ok(Stats {
            path: self.root.clone(),
            classes: classes.to_vec(),
            logical: scan.logical,
            physical: scan.bytes,
            size: budgets.budget(filesystem, sweep.working_set()),
            working,
            free: crate::sys::fs::free(&self.root)?.1,
            waiting: waiting(&sweep, &scan.items),
            left: sweep.left,
        })
    }

    fn scan(&self, roots: &Roots, now: i64, ci: bool, credits: bool) -> io::Result<Scan> {
        let held = self.operations(false)?;
        // A mark of an earlier boot whose lock is free names an operation that a crash can have cut. Each record of it
        // goes at once, and each output directory that such a record names goes in a batch, before the mark.
        let dead = (entries(&self.root.join("tmp"))?.into_iter())
            .filter(|id| !super::this_boot(id) && !held.contains(id))
            .collect();
        let mut scan = Scan {
            credits: credits.then(Vec::new),
            ..Scan::default()
        };
        let state = self.root.join("state");
        let states = scan.entries(&state);
        let mut workspaces = std::borrow::Cow::Borrowed(&roots.workspaces);
        // A first build can publish its workspace after the root scan.
        for id in &states {
            if !workspaces.contains(id) {
                let dir = state.join(id);
                if active(&dir) || super::workspace_paths(&dir, id).is_some() {
                    workspaces.to_mut().insert(id.clone());
                }
            }
        }
        let mut scanning = Scanning {
            store: self,
            roots,
            workspaces,
            now,
            ci,
            begun: held.iter().filter_map(|id| began(id)).min(),
            dead,
            scan,
        };
        scanning.outputs();
        scanning.trees(&states);
        scanning.notes();
        scanning.slots();
        scanning.marks();
        scanning.states(&states);
        scanning.toolchains();
        scanning.others();
        // A slot keeps the rule of its lock.
        let mut scan = std::mem::take(&mut scanning.scan);
        if let Some(error) = scan.failed.take() {
            return Err(error);
        }
        let kept = |item: &Item| !item.gone && item.class != Class::Incremental && scanning.fresh(item.changed);
        for item in scan.items.iter_mut().filter(|item| kept(item)) {
            item.live = true;
        }
        Ok(scan)
    }

    /// The ID of each operation whose lock a process holds: those that run, or with `ended` those whose lock only their
    /// flush holds.
    pub(crate) fn operations(&self, ended: bool) -> io::Result<Vec<String>> {
        let tmp = self.root.join("tmp");
        Ok((entries(&tmp)?.into_iter())
            .filter(|id| tmp.join(id).join(crate::sys::fs::ENDED).exists() == ended)
            .filter(|id| crate::sys::fs::held(&tmp.join(id).join("operation")))
            .collect())
    }

    /// Removes each item of each batch whose operations all ended, but an item that `roots` hold now. Each item moves
    /// into the trash in one rename under the lock of the sweep record, the receipt of a tree before its tree. Then the
    /// trash goes. An item that does not move stays, and `swept` names it, so the next sweep tries it again.
    fn complete(&self, roots: &Roots, (deadline, ci): (Option<Instant>, bool), swept: &mut Swept) -> io::Result<()> {
        let (held, now) = (self.operations(false)?, crate::sys::fs::nanos(SystemTime::now()));
        let trash = self.gc("trash").join(now.to_string());
        let receipts = area_name(&self.area("receipts", super::RECEIPT));
        let [results, invocations] = [("results", super::RESULT), ("invocations", super::INVOCATION)]
            .map(|(name, kind)| area_name(&self.area(name, kind)));
        // A live root keeps the item. An idle one does not: the sweep chose it past the budget. With `ci`, no root holds
        // a source or a blob.
        let rooted = |name: &str| {
            let free = ci && (name.starts_with("src-v1/") || name.starts_with(super::BLOBS));
            !free && (roots.unread || roots.live.contains(name))
        };
        // The records of an output directory that a root keeps stay with it. The sweep reads their heads before the lock
        // of the sweep record, so no hold waits for them, and only when a batch that can go holds such a directory.
        let ready: Vec<String> = (self.swept().into_iter())
            .flat_map(|sweep| sweep.batches)
            .filter(|batch| !batch.operations.iter().any(|id| held.contains(id)))
            .flat_map(|batch| batch.names)
            .collect();
        let records: FastSet<String> = match ready.iter().any(|name| name.starts_with("out/") && rooted(name)) {
            false => FastSet::default(),
            true => (ready.iter())
                .filter(|name| name.starts_with(&results))
                .filter_map(|name| Some((name, super::head(&self.root.join(name))?)))
                .filter(|(_, (_, dir, _))| rooted(dir))
                .flat_map(|(name, (.., invocation))| {
                    [
                        name.clone(),
                        format!("{invocations}/{}", invocation.hex().digits(super::NAME)),
                    ]
                })
                .collect(),
        };
        let moved = self.change_sweep(|sweep| {
            let mut moved = 0usize;
            for batch in &mut sweep.batches {
                if batch.operations.iter().any(|id| held.contains(id)) {
                    continue;
                }
                for name in std::mem::take(&mut batch.names) {
                    // A sweep past its deadline, or after an interrupt, leaves the rest of the batch to the next one.
                    if stops(deadline) {
                        batch.names.push(name);
                        continue;
                    }
                    // An item that changed after the scan of its batch is not what the sweep found, such as an invocation
                    // record that a run wrote again.
                    let changed =
                        crate::sys::fs::metadata(&self.root.join(&name)).map_or(0, |metadata| metadata.changed());
                    let kept = rooted(&name) || records.contains(&name);
                    if kept || changed > i64::try_from(batch.scanned).unwrap_or(i64::MAX) {
                        continue;
                    }
                    // The missing mark endorses a prior-boot slot on Unix. First retire each seal that it excludes.
                    #[cfg(not(windows))]
                    if let Some(id) = name.strip_prefix("tmp/").filter(|id| !id.contains('/'))
                        && self.retire_slots(id).is_err()
                    {
                        batch.names.push(name);
                        continue;
                    }
                    let receipt = name.strip_prefix("src-v1/").map(|tree| format!("{receipts}/{tree}"));
                    for part in receipt.iter().chain(std::iter::once(&name)) {
                        let at = trash.join(moved.to_string());
                        match super::within(&trash, || crate::sys::fs::rename_unheld(&self.root.join(part), &at)) {
                            Ok(()) => moved += 1,
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                            Err(_) => swept.left.push(part.clone()),
                        }
                    }
                }
            }
            sweep.batches.retain(|batch| !batch.names.is_empty());
            moved
        })?;
        if moved > 0 {
            swept.items += u64::try_from(moved).unwrap_or(u64::MAX);
            if remove_counted(&trash, &mut swept.removed).is_err() {
                swept.left.push(crate::sys::fs::slashed(
                    trash.strip_prefix(&self.root).unwrap_or(&trash),
                ));
            }
        }
        Ok(())
    }

    /// Removes the roots of the workspace `workspace` from the store: its state, each free slot, its path receipts,
    /// and its `.last` file. Each output stays until a sweep finds no root that holds it.
    fn clean(&self, workspace: &str, cleaned: &mut Cleaned) {
        let mut listed = |dir: &Path| {
            entries(dir).unwrap_or_else(|_| {
                cleaned.left.push(dir.display().to_string());
                Vec::new()
            })
        };
        let (slots, receipts) = (self.root.join(super::slot::AREA), self.area("receipts", super::RECEIPT));
        let mut items = vec![format!("state/{workspace}"), super::last_view(workspace)];
        let receipts = (listed(&receipts.join("path")).into_iter())
            .filter(|entry| entry.split('-').next() == Some(workspace))
            .map(|entry| format!("{}/path/{entry}", area_name(&receipts)));
        items.extend(receipts);
        let dir = slots.join(workspace);
        let slots = (listed(&dir).into_iter())
            .filter_map(|entry| entry.strip_suffix(".lock").map(str::to_owned))
            .map(|slot| format!("{}/{workspace}/{slot}", super::slot::AREA));
        for (name, slot) in items
            .into_iter()
            .map(|name| (name, false))
            .chain(slots.map(|name| (name, true)))
        {
            let path = self.root.join(&name);
            match self.remove(&name, true, &mut cleaned.removed) {
                Ok(went) => cleaned.slots += u64::from(went && slot),
                Err(_) => cleaned.left.push(path.display().to_string()),
            }
        }
    }

    /// A clean can release workspace records and transfer shared blocks between the remaining slots.
    /// Measure them together before replacing the account and its credits. Other commands keep their concurrent growth.
    fn account_clean(&self) -> io::Result<()> {
        let previous = self.read_growth()?;
        if previous.generation == 0 {
            return Ok(());
        }
        let counted = previous.written;
        let mut scan = self.scan(&Roots::default(), crate::sys::fs::nanos(SystemTime::now()), false, true)?;
        #[cfg(target_os = "macos")]
        scan.assign(0..scan.items.len());
        self.account_scan(&mut scan, counted, None).map(|_| ())
    }

    /// Removes each split debug file whose last output directory or slot went ([`super::SPLITS`]).
    fn prune_splits(&self, swept: &mut Swept) -> io::Result<()> {
        let splits = self.root.join(super::SPLITS);
        for unit in entries(&splits)? {
            let name = format!("{}/{unit}", super::SPLITS);
            if let Err(error) = prune_split(&splits.join(unit), swept)
                && error.kind() != io::ErrorKind::NotFound
            {
                swept.left.push(name);
            }
        }
        Ok(())
    }

    /// Removes the item `name` at once, and gives whether it went. A slot goes only under its lock, and its lock stays.
    /// So does the lock of a git cache. The slots of a workspace that is gone go only when no lock of them is held.
    fn remove(&self, name: &str, clean: bool, removed: &mut u64) -> io::Result<bool> {
        let path = self.root.join(name);
        let slot = name.starts_with(super::slot::AREA);
        let parts = name.split('/').count();
        if let Some(id) = name.strip_prefix("state/").filter(|_| parts == 2) {
            let guard = match crate::sys::fs::lock_file(&path.join(ACTIVITY)) {
                Ok(guard) => guard,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(error) if !clean && error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) => return Err(error),
            };
            // A build can publish the root and close between the scan and this lock.
            if !clean && super::workspace_paths(&path, id).is_some() {
                return Ok(false);
            }
            return match remove_locked_dir(&path, ACTIVITY, Some(guard), removed) {
                // A new command owns the directory after the old lock goes.
                Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(true),
                result => result.map(|()| true),
            };
        }
        if slot && parts == 2 {
            let locks = entries(&path)?.into_iter().filter(|entry| entry.ends_with(".lock"));
            if locks
                .map(|lock| path.join(lock))
                .any(|lock| crate::sys::fs::held(&lock.with_extension("")))
            {
                return Ok(false);
            }
            return remove_counted(&path, removed).map(|()| true);
        }
        let locked = slot || name.starts_with(super::GIT);
        let refund = slot && clean;
        let lock = match locked {
            true => match crate::sys::fs::lock(&path) {
                Ok(lock) => Some(lock),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock && !clean => return Ok(false),
                Err(error) => return Err(error),
            },
            false => None,
        };
        let mut frame = [0; crate::format::slot::MAX + 1];
        let charge = if refund && let Some(lock) = &lock {
            let seal = crate::format::slot::Snapshot::read(super::read_frame(lock, &mut frame)?);
            Some(self.sealed_charge(&path, seal)?)
        } else {
            None
        };
        let besides: &[&str] = if slot {
            &["", ".out", ".link", ".libraries", ".stat"]
        } else {
            &[""]
        };
        let mut went = false;
        for beside in besides {
            let mut part = path.clone().into_os_string();
            part.push(beside);
            match remove_counted(Path::new(&part), removed) {
                Ok(()) => {
                    went = true;
                    if slot
                        && beside.is_empty()
                        && let Some(lock) = &lock
                    {
                        lock.set_len(0)?;
                        if let Some(charge) = charge {
                            self.refund_snapshot(charge)?;
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(went)
    }
}

/// An output or a compiler slot keeps a hard link to each split file that it needs.
fn prune_split(dir: &Path, swept: &mut Swept) -> io::Result<()> {
    let Some(entries) = read_directory(dir)? else {
        return Ok(());
    };
    for entry in entries {
        let path = entry.at(dir)?.path();
        let metadata = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            result => result.at(&path)?,
        };
        if crate::sys::fs::links(&path, &metadata).at(&path)? == 1 {
            match remove_counted(&path, &mut swept.removed) {
                Ok(()) => swept.items = swept.items.saturating_add(1),
                // Another removal can take the name between the metadata read and the unlink.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).at(&path),
            }
        }
    }
    match fs::remove_dir(dir) {
        Err(error) if matches!(error.kind(), io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound) => Ok(()),
        result => result.at(dir),
    }
}

/// Removes the roots of the workspace at `root` from `store` ([`Store::clean`]), and its output directory `target`, as
/// `cargo clean` removes `target/`. The output directory of a trial is its own. The caller holds the collection lock of a
/// configured store.
pub(crate) fn clean(store: Option<&Store>, (root, target): (&Path, &Path)) -> io::Result<Cleaned> {
    let mut cleaned = Cleaned {
        root: root.to_path_buf(),
        ..Cleaned::default()
    };
    let target_lock = target.join(TARGET_ACTIVITY);
    let target_kind = match crate::sys::fs::vanished(fs::symlink_metadata(target)) {
        Ok(entry) => Some(entry.file_type()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let directory = target_kind.is_some_and(|entry| entry.is_dir());
    let linked = target_kind.is_some_and(|entry| entry.is_symlink()) && target.is_dir();
    let guard = if directory || linked {
        match crate::sys::fs::lock_file(&target_lock) {
            Ok(guard) => Some(guard),
            // A busy or inaccessible target must stay whole.
            Err(_) => {
                cleaned.left.push(target.display().to_string());
                return Ok(cleaned);
            }
        }
    } else {
        None
    };
    if let Some(store) = store {
        store.clean(&super::workspace(root), &mut cleaned);
    }
    let remove = || {
        if directory {
            remove_locked_dir(target, TARGET_ACTIVITY, guard, &mut cleaned.removed)
        } else if target_kind.is_some() {
            // Unlink a target symlink without following it. Its shared directory keeps the lock file.
            let _guard = guard;
            remove_counted(target, &mut cleaned.removed)
        } else {
            Ok(())
        }
    };
    match remove() {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        // A program that runs on Windows holds its file.
        Err(_) => cleaned.left.push(target.display().to_string()),
    }
    if let Some(store) = store {
        // A repeated clean also repairs an accounting scan that failed after the files were removed.
        store.account_clean()?;
    }
    Ok(cleaned)
}

/// Removes the lock last. A new reader can claim the directory as soon as its name becomes free.
fn remove_locked_dir(dir: &Path, name: &str, guard: Option<crate::sys::fs::Lock>, removed: &mut u64) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() != name {
            remove_counted(&entry.path(), removed)?;
        }
    }
    fs::remove_file(dir.join(name))?;
    drop(guard);
    fs::remove_dir(dir)
}

fn area_name(dir: &Path) -> String {
    dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
}
