//! Private incremental slots and their compiler state.

use std::{
    ffi::OsString,
    fs,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use super::{Budgets, Operation, SPLITS, Store, gc::Charge, read_frame, this_boot, within};
use crate::{
    digest::{B3, Domain, Encoder, Hashing, LEAF},
    format::{
        native,
        slot::{ENTRIES, MAX, STAT_MAX, Settled, Snapshot, Stats},
    },
    model::hash::FastMap,
    sys::{
        fs::{At, Metadata, Tuple, change_now, lock_file, relink, write_whole},
        rt::Tokens,
    },
};

pub(super) const AREA: &str = "incr-v1";

/// Each verified snapshot pins its split debug files by digest and original name.
const DEBUG_NAMES: &str = ".subrosa-dwo";

/// An incremental slot: the private directory of rustc for one worktree, unit, and mode, held through its
/// crash-released lock.
#[derive(Debug)]
pub(crate) struct Slot {
    /// The published snapshot. Its lock also protects the adjacent compiler links.
    pub(crate) dir: PathBuf,
    /// The writable `-C incremental` directory. Only this attempt receives its path.
    pub(crate) state: PathBuf,
    disk: Budgets,
    /// The store whose disk budget pays for the slot.
    pub(crate) store: Store,
    paid: Option<Charge>,
    published: AtomicBool,
    /// The link beside the slot that names the output directory of the compile, when the compile writes through it.
    pub(crate) out: Option<PathBuf>,
    /// The last output of this slot supplies blocks for the next executable on APFS.
    #[cfg(target_os = "macos")]
    pub(super) previous: Option<PathBuf>,
    /// The directory beside the slot with a hard link of each library that the compile links, when it reads them there.
    pub(crate) libraries: Option<PathBuf>,
    /// The directory of the store that keeps each split debug file of the compiles of its unit ([`SPLITS`]), when the
    /// objects of the compile name their files there.
    pub(crate) split: Option<PathBuf>,
    /// Whether a verified snapshot supplies debug names across worktrees.
    seeded: bool,
    /// Each file that the take settled ([`Known`]).
    settled: Vec<Settled>,
    lock: crate::sys::fs::Lock,
}

/// Only a take gives the compiler write access. Only a seal follows a compile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WalkKind {
    #[default]
    Read,
    Take,
    Seal,
}

/// What a walk of a slot knows of its files before it reads them ([`contents`]). A walk settles a file when the
/// change time of the file is before `floor`: each later change then moves the stat tuple, because no process sets a
/// change time. A later walk takes the digest of a settled file from its tuple, and reads no byte of it.
///
/// - The seal writes each file that it settles to the stat record beside the slot, `<slot>.stat` ([`Stats`]). The
///   next take reads only a file whose tuple moved, or that the seal did not settle. A copy of a slot holds other
///   files, so its take reads each one.
/// - The take keeps each file that it settles for its seal. rustc links each file that it keeps into a new session
///   directory, which moves the change time and not the bytes. So the seal knows a file of the take by its length and
///   modification time, and reads only the files that the compile wrote.
///
/// A seed and a verify know nothing, and read each byte. So does the take of a slot with no stat record of its seal.
///
/// A take thus trusts the tuple of a file, not its bytes (owner, 2026-11-29). A change that moves no field of the
/// tuple stays until `sr store verify` reads the slot: a damaged block, a write through a shared mapping whose page
/// is dirty, and a write of Windows through a handle that stays open. At the seal the same holds for a write in
/// place of a file of the take that sets the modification time back.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Known<'a> {
    /// Each file that an earlier walk settled.
    files: &'a [Settled],
    kind: WalkKind,
    /// A split snapshot keeps immutable debug links outside the writable compiler state.
    pins: bool,
    /// The change time that the volume gave a change before this walk ([`change_now`]). A walk with none settles no
    /// file, and a later walk then reads each one.
    floor: Option<i64>,
    /// The tokens of a seal or of a seed, on whose spare tokens it reads the files of a directory at once
    /// ([`Walk::ahead`]).
    tokens: Option<&'a Tokens>,
}

impl Store {
    /// Whether a completed operation can supply a private copy of an incremental slot.
    fn seed_ready(&self, id: &str) -> bool {
        let mark = self.root.join("tmp").join(id);
        match fs::symlink_metadata(&mark) {
            Err(error) => error.kind() == io::ErrorKind::NotFound,
            Ok(meta) => {
                meta.is_dir()
                    && this_boot(id)
                    && (mark.join(crate::sys::fs::ENDED).is_file()
                        || fs::symlink_metadata(mark.join("operation.lock"))
                            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound))
            }
        }
    }

    /// Clears the seals of an interrupted operation before GC removes its mark.
    /// The dead writer can create no new seal. A busy reader defers removal of a matching mark.
    #[cfg(not(windows))]
    pub(super) fn retire_slots(&self, operation: &str) -> io::Result<()> {
        let area = self.root.join(AREA);
        let workspaces = match fs::read_dir(&area) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            listed => listed?,
        };
        let mut frame = [0; MAX + 1];
        let mut mine = |file: &fs::File| -> io::Result<bool> {
            Ok(Snapshot::read(read_frame(file, &mut frame)?).is_some_and(|s| s.operation == operation))
        };
        for workspace in workspaces {
            for entry in fs::read_dir(workspace?.path())? {
                let path = entry?.path();
                if path.extension().is_some_and(|ext| ext == "lock") && mine(&fs::File::open(&path)?)? {
                    let held = lock_file(&path)?;
                    if mine(&held)? {
                        held.set_len(0)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl Operation {
    /// Takes a slot without waiting. Its stable name holds the last published snapshot.
    /// A writer takes exclusive ownership of its verified snapshot by rename. A different worktree gets a private copy.
    /// Both paths verify the compiler files before starting rustc. The copy reads each byte, on the spare tokens of
    /// `tokens` too. The writer reads each file that the stat record of the seal does not settle ([`Known`]). A failed
    /// restore starts cold.
    pub(crate) fn slot(
        &self,
        store: Store,
        (unit, mode, seeded): (&Path, &str, bool),
        (out, splits): (Option<&str>, bool),
        libraries: &[PathBuf],
        disk: Budgets,
        tokens: Option<&Tokens>,
    ) -> io::Result<Slot> {
        // The slots of a workspace are in one directory, so a new unit makes no directory of its own.
        let unit = store.root.join(AREA).join(unit);
        let (Some(parent), Some(name)) = (unit.parent(), unit.file_name()) else {
            return Err(io::Error::other("a slot names no unit"));
        };
        let mut base = std::ffi::OsString::with_capacity(name.len() + 1 + mode.len());
        base.push(name);
        base.push("-");
        base.push(mode);
        for suffix in 0..=u32::MAX {
            let mut dir = parent.join(&base);
            if suffix > 0 {
                dir.as_mut_os_string().push(format!("-{suffix}"));
            }
            let held = dir.with_extension("lock");
            let lock = match within(parent, || lock_file(&held).at(&held)) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                taken => taken?,
            };
            let mut frame = [0; MAX + 1];
            let bytes = read_frame(&lock, &mut frame).at(&held)?;
            let state = self.file("incr");
            let eligible = |id: &str| (this_boot(id) || !cfg!(windows)) && (id == self.id || store.seed_ready(id));
            let saved = Snapshot::read(bytes);
            let mut paid = None;
            let mut settled = Vec::new();
            // A collection can take priority. The compile still gets its private directory.
            if let Ok(_guard) = store.snapshot_guard()
                && let Ok(old) = store.sealed_charge(&dir, saved)
                && saved
                    .filter(|s| eligible(s.operation))
                    .is_none_or(|s| store.snapshot_room(disk, old.bytes()).is_ok_and(|room| s.bytes <= room))
            {
                if !bytes.is_empty() {
                    lock.set_len(0).at(&held)?;
                }
                let fresh = Charge {
                    generation: old.generation,
                    ..Charge::default()
                };
                paid = Some(fresh);
                let restored = if let Some(saved) = saved.filter(|s| eligible(s.operation))
                    && (!splits || !seeded || dir.join(DEBUG_NAMES).is_dir())
                    && fs::rename(&dir, &state).is_ok()
                {
                    let owner = dir.file_name().unwrap_or(name);
                    let known = Known {
                        files: &stats(&dir, saved.digest),
                        kind: WalkKind::Take,
                        pins: splits && seeded,
                        floor: change_now(&lock).ok(),
                        tokens: None,
                    };
                    match contents(&state, owner, saved.bytes, None, None, known) {
                        Ok((digest, bytes, files)) if (digest, bytes) == (saved.digest, saved.bytes) => {
                            settled = files;
                            paid = Some(old);
                            true
                        }
                        _ => {
                            discard(&state)?;
                            store.refund_snapshot(old)?;
                            false
                        }
                    }
                } else {
                    if discard(&dir)? {
                        store.refund_snapshot(old)?;
                    }
                    false
                };
                if seeded && !restored {
                    match seed(&dir, &state, eligible, (&store, disk), splits, tokens) {
                        Ok(Some(copy)) => paid = Some(copy),
                        Ok(None) => {}
                        Err(_) => {
                            discard(&state)?;
                        }
                    }
                }
            }
            let mut slot = Slot {
                state,
                dir,
                store,
                disk,
                paid,
                published: AtomicBool::new(false),
                lock,
                out: None,
                #[cfg(target_os = "macos")]
                previous: None,
                libraries: None,
                split: None,
                seeded,
                settled,
            };
            // The Windows token names the slot by its stable path, so the state keeps its ACE from one take to the
            // next, and the grant changes no DACL after the first take.
            #[cfg(windows)]
            fs::create_dir_all(&slot.state)
                .and_then(|()| crate::sys::fs::grant_as(&slot.state, &slot.dir))
                .at(&slot.state)?;
            // rustc makes the directory of its state. A failed attempt can leave a link beside an empty lock.
            let links = || fs::hard_link(&held, self.dir.join("links")).is_ok();
            slot.split = (splits && *self.links.get_or_init(links)).then(|| slot.store.root.join(SPLITS).join(&base));
            if seeded && splits {
                let names = slot.state.join(DEBUG_NAMES);
                match fs::rename(&names, slot.state.with_extension("dwo")) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).at(&names),
                }
            }
            slot.out = out.filter(|_| !splits || slot.split.is_some()).and_then(|out| {
                let link = slot.dir.with_extension("out");
                #[cfg(target_os = "macos")]
                if mode == "build" {
                    slot.previous = fs::read_link(&link)
                        .ok()
                        .filter(|path| path.parent() == Some(slot.store.root().join("out").as_path()));
                }
                relink(&slot.store.path(out), &link, false).ok().map(|()| link)
            });
            slot.libraries = match libraries {
                [] => None,
                files => link_libraries(&slot.dir, files).ok(),
            };
            return Ok(slot);
        }
        Err(io::Error::other("no incremental slot is free"))
    }

    /// Publishes the verified state of this attempt. The directory moves before its record becomes readable. The seal
    /// reads the files of the compile on the spare tokens of `tokens` too.
    pub(crate) fn complete_slot(&self, slot: &Slot, tokens: Option<&Tokens>) -> io::Result<()> {
        if slot.state.parent() != Some(&self.dir) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let name = slot.dir.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let paid = slot.paid.ok_or(io::ErrorKind::StorageFull)?;
        let current = slot.store.snapshot_charge(&slot.state, paid)?;
        let limit = slot.store.snapshot_room(slot.disk, current.bytes())?;
        let mut physical = 0;
        let sealed = change_now(&slot.lock).ok();
        let known = Known {
            files: &slot.settled,
            kind: WalkKind::Seal,
            pins: false,
            floor: sealed,
            tokens,
        };
        let (digest, bytes, files) = contents(&slot.state, name, limit, None, Some(&mut physical), known)?;
        slot.store
            .retain_snapshot(slot.disk, Some(paid), bytes, physical, &slot.state, |next| {
                let stat = slot.dir.with_extension("stat");
                let record = sealed.and_then(|sealed| {
                    let stats = Stats {
                        tree: digest,
                        sealed,
                        files,
                    };
                    stats.write()
                });
                if let (Some(parent), Some(name), Some(record)) =
                    (stat.parent(), stat.file_name().and_then(|name| name.to_str()), record)
                {
                    // A slot with no stat record of its seal costs the next take a read of each file.
                    drop(write_whole(parent, name, &record));
                }
                let mut frame = [0; MAX];
                let seal = Snapshot {
                    operation: &self.id,
                    digest,
                    bytes,
                    generation: next.generation,
                    physical: next.physical,
                    written: next.written,
                };
                let record = seal.write(&mut frame).ok_or(io::ErrorKind::InvalidData)?;
                let mut file = &*slot.lock;
                file.rewind()
                    .and_then(|()| file.write_all(record))
                    .at(&slot.dir.with_extension("lock"))?;
                if let Err(error) = fs::rename(&slot.state, &slot.dir) {
                    file.set_len(0)?;
                    return Err(error).at(&slot.dir);
                }
                slot.published.store(true, Ordering::Relaxed);
                self.slots.lock().push(slot.dir.clone());
                Ok(())
            })
            .map(|_| ())
    }
}

impl Slot {
    /// Restores the debug name embedded in each reused object. Each retained name also goes into the next snapshot.
    pub(super) fn keep_split(&self, out: &Path, files: &[(String, B3)], written: &mut Vec<PathBuf>) -> io::Result<()> {
        let Some(split) = &self.split else { return Ok(()) };
        if !self.seeded || !self.state.is_dir() {
            written.extend(super::keep_split(split, out)?);
            return Ok(());
        }
        let previous = self.state.with_extension("dwo");
        let names = self.state.join(DEBUG_NAMES);
        fs::create_dir(&names).at(&names)?;
        for (name, digest) in files.iter().filter(|(name, _)| name.ends_with(".dwo")) {
            let hex = digest.hex();
            let bucket = hex.digits(64);
            let file = out.join(name);
            let unit = super::codegen_unit(name.as_ref());
            let mut original = None;
            match fs::read_dir(previous.join(bucket)) {
                Ok(entries) => {
                    for entry in entries {
                        let known = entry?.file_name();
                        if super::codegen_unit(&known) == unit {
                            original = Some(known);
                            break;
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            if let Some(original) = &original {
                // The snapshot verified the pin. Recheck its bytes before changing the sealed output's inode.
                let pin = previous.join(bucket).join(original);
                if !crate::sys::fs::same(&file, &pin) {
                    if B3::read(&mut fs::File::open(&pin)?)? != *digest {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    #[cfg(windows)]
                    crate::sys::fs::replace_readonly(&pin, &file).at(&file)?;
                    #[cfg(unix)]
                    fs::rename(&pin, &file).at(&file)?;
                }
            }
            let original = original.as_deref().unwrap_or_else(|| name.as_ref());
            super::link_split(split, &file, split.join(original), written)?;
            let group = names.join(bucket);
            within(&group, || fs::hard_link(&file, group.join(original)))?;
        }
        Ok(())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(paid) = self.paid
            && !*self.published.get_mut()
            && let Ok(_guard) = self.store.snapshot_guard()
            && let Ok(charge) = self.store.snapshot_charge(&self.state, paid)
            && matches!(discard(&self.state), Ok(true))
        {
            // A failed refund leaves a conservative charge until the next collection.
            drop(self.store.refund_snapshot(charge));
        }
    }
}

/// Discards a refused snapshot. A partial copy must never reach the compiler.
fn discard(path: &Path) -> io::Result<bool> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        // Some Windows volumes require the read-only attribute to be cleared on a file with one name.
        #[cfg(windows)]
        Err(e)
            if e.kind() == io::ErrorKind::PermissionDenied && fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) =>
        {
            crate::sys::fs::remove_protected(path).map(|()| true).at(path)
        }
        removed => removed.map(|()| true).at(path),
    }
}

/// Fills the new slot `dir` with a copy of the newest slot of its unit and mode in another workspace, by the time of
/// its lock, with no writer and a last operation that `ready` accepts. The copy holds the shared lock, so no writer
/// changes the source. It copies and reads the files of a directory at once on the spare tokens of `tokens`. With no
/// such slot, `dir` stays absent.
fn seed(
    dir: &Path,
    state: &Path,
    ready: impl Fn(&str) -> bool,
    (store, disk): (&Store, Budgets),
    split: bool,
    tokens: Option<&Tokens>,
) -> io::Result<Option<Charge>> {
    let (Some(workspace), Some(name)) = (dir.parent(), dir.file_name()) else {
        return Ok(None);
    };
    let Some(slots) = workspace.parent() else {
        return Ok(None);
    };
    let mut best: Option<(_, _, _, _, _)> = None;
    let mut frame = [0; MAX + 1];
    for entry in fs::read_dir(slots).at(slots)? {
        let parent = entry.at(slots)?.path();
        if parent == workspace {
            continue;
        }
        let source = parent.join(name);
        let lock = source.with_extension("lock");
        let Ok(taken) = fs::metadata(&lock).and_then(|f| f.modified()) else {
            continue;
        };
        if best.as_ref().is_some_and(|(newest, ..)| taken <= *newest) {
            continue;
        }
        if let Ok(held) = crate::sys::fs::Lock::shared(&lock)
            && let Ok(body) = read_frame(&held, &mut frame)
            && let Some(saved) = Snapshot::read(body)
            && ready(saved.operation)
            && source.is_dir()
            && (!split || source.join(DEBUG_NAMES).is_dir())
        {
            best = Some((taken, source, held, saved.digest, saved.bytes));
        }
    }
    let Some((_, source, _held, digest, bytes)) = best else {
        return Ok(None);
    };
    store
        .retain_snapshot(disk, None, bytes, 0, state, |_| {
            let known = Known {
                pins: split,
                tokens,
                ..Known::default()
            };
            match contents(&source, name, bytes, Some(state), None, known)? {
                (found, length, _) if (found, length) == (digest, bytes) => Ok(()),
                _ => Err(io::ErrorKind::InvalidData.into()),
            }
        })
        .map(Some)
}

/// Keeps stable paths for the libraries that rustc links. A new set replaces the directory under the slot lock.
fn link_libraries(slot: &Path, files: &[PathBuf]) -> io::Result<PathBuf> {
    let dir = slot.with_extension("libraries");
    if metadata(&dir).is_ok_and(|meta| meta.is_dir())
        && let Ok(mut entries) = fs::read_dir(&dir)
    {
        let mut wanted: FastMap<_, _> = files
            .iter()
            .filter_map(|file| Some((file.file_name()?, file)))
            .collect();
        if wanted.len() == files.len()
            && entries.all(|entry| {
                entry.is_ok_and(|entry| {
                    wanted.remove(entry.file_name().as_os_str()).is_some_and(|file| {
                        if file.extension().is_some_and(|ext| ext == "rmeta") {
                            fs::read_link(entry.path()).is_ok_and(|target| target == *file)
                        } else {
                            entry.file_type().is_ok_and(|kind| kind.is_file())
                                && crate::sys::fs::same(file, &entry.path())
                        }
                    })
                })
            })
            && wanted.is_empty()
        {
            return Ok(dir);
        }
    }
    discard(&dir)?;
    fs::create_dir(&dir)?;
    for file in files {
        if let Some(name) = file.file_name() {
            let to = dir.join(name);
            // A hard link would change the inode time of metadata that rustc keeps in the producer's incremental slot.
            if file.extension().is_some_and(|ext| ext == "rmeta") {
                #[cfg(unix)]
                std::os::unix::fs::symlink(file, to)?;
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(file, to)?;
            } else {
                fs::hard_link(file, to)?;
            }
        }
    }
    Ok(dir)
}

/// The files that the seal of the tree `tree` of the slot `dir` settled, or none.
fn stats(dir: &Path, tree: B3) -> Vec<Settled> {
    let mut record = Vec::new();
    let read = fs::File::open(dir.with_extension("stat"))
        .and_then(|file| file.take(STAT_MAX as u64 + 1).read_to_end(&mut record));
    match read.ok().and_then(|_| Stats::read(&record)) {
        Some(stats) if stats.tree == tree => stats.files,
        _ => Vec::new(),
    }
}

/// Computes the digest of the actual compiler files, with their logical bytes and each file that the walk settled.
/// Copies into a private tree when `to` names one, and then measures no allocated bytes. With no copy, a file that
/// `known` holds takes its digest from there ([`Known`]). The byte limit bounds file reads and copies. The nesting and
/// entry limits bound the directory walk.
pub(super) fn contents(
    dir: &Path,
    name: &std::ffi::OsStr,
    limit: u64,
    to: Option<&Path>,
    physical: Option<&mut u64>,
    known: Known<'_>,
) -> io::Result<(B3, u64, Vec<Settled>)> {
    let mut hash = Encoder::new(Domain::Fingerprint);
    hash.str("rustc-slot-v1");
    hash.bytes(&native::bytes(name));
    let mut walk = Walk {
        hash,
        remaining: limit,
        entries: ENTRIES,
        physical,
        known: (known.files.iter())
            .map(|&(tuple, digest)| ((tuple.0, tuple.1), (tuple, digest)))
            .collect(),
        kind: known.kind,
        pins: known.pins.then(|| dir.join(DEBUG_NAMES)),
        floor: known.floor,
        tokens: known.tokens,
        settled: Vec::new(),
    };
    walk.dir(dir, to, 16)?;
    Ok((walk.hash.finish(), limit - walk.remaining, walk.settled))
}

struct Walk<'a> {
    hash: Encoder<Hashing>,
    /// The bytes that the files can still hold.
    remaining: u64,
    /// The entries that the directories can still hold.
    entries: usize,
    /// The allocated bytes of the files, when the caller measures them.
    physical: Option<&'a mut u64>,
    /// The files of [`Known`], by device and file number, with its other fields.
    known: FastMap<(u64, u64), Settled>,
    kind: WalkKind,
    pins: Option<PathBuf>,
    floor: Option<i64>,
    tokens: Option<&'a Tokens>,
    settled: Vec<Settled>,
}

/// One file that [`Walk::ahead`] reads: its place among the entries of its directory, and the place of its copy with
/// whether the copy is a pinned debug name.
struct Ahead {
    at: usize,
    source: PathBuf,
    metadata: fs::Metadata,
    copy: Option<(PathBuf, bool)>,
}

impl Walk<'_> {
    /// Adds the directory `dir`, at most `depth` levels deep, and copies it to `to`.
    fn dir(&mut self, dir: &Path, to: Option<&Path>, depth: u8) -> io::Result<()> {
        if depth == 0 || !metadata(dir)?.is_dir() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(dir)? {
            self.entries = self.entries.checked_sub(1).ok_or(io::ErrorKind::InvalidData)?;
            names.push(entry?.file_name());
        }
        names.sort_unstable();
        self.hash.count(names.len());
        if let Some(target) = to {
            fs::create_dir(target)?;
        }
        if names.is_empty() {
            return Ok(());
        }
        let mut source = dir.to_owned();
        let mut target = to.map(Path::to_owned);
        let mut entries = Vec::with_capacity(names.len());
        for name in names {
            source.push(&name);
            entries.push((metadata(&source)?, name));
            source.pop();
        }
        let mut ahead = self.ahead(dir, to, &entries)?.into_iter();
        for (metadata, name) in entries {
            let read = ahead.next().flatten();
            self.hash.bytes(&native::bytes(&name));
            source.push(&name);
            if let Some(copy) = &mut target {
                copy.push(&name);
            }
            if metadata.is_dir() {
                self.hash.tag(1);
                self.dir(&source, target.as_deref(), depth - 1)?;
            } else if metadata.is_file() {
                let size = metadata.len();
                self.remaining = self.remaining.checked_sub(size).ok_or(io::ErrorKind::StorageFull)?;
                self.hash.tag(0);
                self.hash.bool(super::executable(&metadata));
                self.hash.u64(size);
                let digest = self.file(&source, target.as_deref(), &metadata, read)?;
                self.hash.digest(&digest);
            } else {
                return Err(io::ErrorKind::InvalidData.into());
            }
            source.pop();
            if let Some(copy) = &mut target {
                copy.pop();
            }
        }
        Ok(())
    }

    /// The digest of the file `source`, whose copy goes to `target` when the walk copies ([`copied`]). With no copy, a
    /// known file takes its digest from its tuple ([`Known`]). A file that [`Walk::ahead`] read or copied takes its
    /// tuple and digest from `read`.
    fn file(
        &mut self,
        source: &Path,
        target: Option<&Path>,
        metadata: &fs::Metadata,
        read: Option<(Tuple, B3)>,
    ) -> io::Result<B3> {
        let pinned = self.pinned(source);
        // A copy stays in no place that a later walk meets, so it settles nothing.
        if let Some(target) = target {
            return match read {
                Some((_, digest)) => Ok(digest),
                None => copied(source, target, metadata, pinned),
            };
        }
        // Windows reads the device, the file number, and the change time of a file from its open handle. The stat of
        // the walk holds them on Unix, so a known file there costs no open.
        let file = cfg!(windows).then(|| fs::File::open(source)).transpose()?;
        if let Some(total) = &mut self.physical {
            let allocated = match &file {
                Some(file) => crate::sys::fs::allocated(file, metadata)?,
                None => crate::sys::fs::physical(source, metadata).0,
            };
            **total = total.saturating_add(allocated);
        }
        let (tuple, links) = match &file {
            Some(file) => {
                let (stat, links) = Metadata::with_links(file)?;
                (stat.tuple, links)
            }
            None => (Metadata::of(metadata).tuple, crate::sys::fs::links(source, metadata)?),
        };
        // On Windows, rustc can link already released metadata into its cache. The seal gives that name a writable
        // copy (`sys::fs::separate_names`). Before that seal, the name shares the read-only attribute and the access
        // rule of the output directory. It keeps both when the output goes first. A new file inherits the slot's rule.
        let detach =
            !pinned && self.kind == WalkKind::Take && (links > 1 || cfg!(windows) && metadata.permissions().readonly());
        if let Some((read, digest)) = read {
            self.settle(read, digest);
            return Ok(digest);
        }
        if !detach && let Some(digest) = self.known(tuple, metadata.len()) {
            self.settle(tuple, digest);
            return Ok(digest);
        }
        let file = match file {
            Some(file) => file,
            None => fs::File::open(source)?,
        };
        let mut output = None;
        if detach {
            // Remove only the private name. The open handle supplies its bytes.
            fs::remove_file(source)?;
            output = Some(fs::File::create_new(source)?);
        }
        let mut input = file.take(metadata.len());
        let mut hash = crate::digest::B3Stream::default();
        crate::digest::absorb(&mut input, |bytes| {
            if let Some(file) = &mut output {
                file.write_all(bytes)?;
            }
            hash.update(bytes);
            Ok(())
        })?;
        // The digest is of the file that the read opened, so it takes the tuple of that file after the read.
        let read = Metadata::of_file(input.get_ref())?.tuple;
        if input.limit() != 0 || read.2 != metadata.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if let Some(output) = output {
            output.set_times(fs::FileTimes::new().set_modified(metadata.modified()?))?;
            output.set_permissions(crate::sys::fs::writable(metadata.permissions()))?;
        }
        let digest = hash.digest();
        if !detach {
            self.settle(read, digest);
        }
        Ok(digest)
    }

    /// The digest of the file of `tuple` and `len` bytes that an earlier walk settled ([`Known`]). A seal knows a file
    /// of its take by its length and modification time.
    fn known(&self, tuple: Tuple, len: u64) -> Option<B3> {
        let &(known, digest) = self.known.get(&(tuple.0, tuple.1))?;
        ((known == tuple || self.kind == WalkKind::Seal && (known.2, known.3) == (tuple.2, tuple.3)) && tuple.2 == len)
            .then_some(digest)
    }

    /// Whether the file `source` is a pinned debug name, which a copy takes as a hard link.
    fn pinned(&self, source: &Path) -> bool {
        self.pins.as_ref().is_some_and(|dir| source.starts_with(dir))
    }

    /// Reads each file of `entries` of `dir` that no earlier walk settled, on the spare tokens of [`Known::tokens`] at
    /// once. A walk that copies places the copy of each file in `to` there too ([`copied`]). Gives the tuple and the
    /// digest of each such file, in the order of `entries`, or nothing. The tuple is that after the read, or that of
    /// the source of a copy, which settles nothing. A walk in place reads ahead only on Unix: the stat of its walk
    /// gives the tuple of a known file there, and Windows takes that tuple from an open handle.
    fn ahead(
        &self,
        dir: &Path,
        to: Option<&Path>,
        entries: &[(fs::Metadata, OsString)],
    ) -> io::Result<Vec<Option<(Tuple, B3)>>> {
        let Some(tokens) = (self.tokens).filter(|_| (cfg!(unix) || to.is_some()) && entries.len() > 1) else {
            return Ok(Vec::new());
        };
        let reads: Vec<Ahead> = (entries.iter().enumerate())
            .filter(|(_, (metadata, _))| {
                metadata.is_file()
                    && (to.is_some() || self.known(Metadata::of(metadata).tuple, metadata.len()).is_none())
            })
            .map(|(at, (metadata, name))| {
                let source = dir.join(name);
                let copy = to.map(|to| (to.join(name), self.pinned(&source)));
                Ahead {
                    at,
                    source,
                    metadata: metadata.clone(),
                    copy,
                }
            })
            .collect();
        // A tree past the byte limit fails in the walk, before it reads a byte.
        let bytes = (reads.iter().map(|read| read.metadata.len())).fold(0, u64::saturating_add);
        if bytes > self.remaining {
            return Ok(Vec::new());
        }
        let parts = usize::try_from(bytes.div_ceil(LEAF)).map_or(reads.len(), |parts| parts.min(reads.len()));
        if parts < 2 {
            return Ok(Vec::new());
        }
        let shared = Arc::new((reads, AtomicUsize::new(0)));
        let runs = tokens.spread(parts, move || {
            let (reads, next) = &*shared;
            let mut done = Vec::new();
            while let Some(file) = reads.get(next.fetch_add(1, Ordering::Relaxed)) {
                let read = match &file.copy {
                    Some((target, pinned)) => copied(&file.source, target, &file.metadata, *pinned)
                        .map(|digest| (Metadata::of(&file.metadata).tuple, digest)),
                    None => read(&file.source, file.metadata.len()),
                };
                done.push((file.at, read));
            }
            done
        });
        let mut ahead = vec![None; entries.len()];
        for (at, read) in runs.into_iter().flatten() {
            ahead[at] = Some(read?);
        }
        Ok(ahead)
    }

    /// Keeps the file of `tuple` and `digest` for a later walk, when its change time is before the floor.
    fn settle(&mut self, tuple: Tuple, digest: B3) {
        if self.floor.is_some_and(|floor| tuple.4 < floor) {
            self.settled.push((tuple, digest));
        }
    }
}

/// Places the private copy of the file `source` at `target`, and gives the digest of its bytes: a hard link for a
/// pinned debug name, a clone where the volume makes one, which the digest then reads, else one bounded read that
/// fills the copy and its digest.
fn copied(source: &Path, target: &Path, metadata: &fs::Metadata, pinned: bool) -> io::Result<B3> {
    let mut output = None;
    let path = if pinned {
        fs::hard_link(source, target)?;
        target
    } else if crate::sys::fs::cloned(source, target)? {
        // FICLONE preserves the new inode's permissions. APFS clones the permissions with the file.
        #[cfg(target_os = "linux")]
        fs::set_permissions(target, metadata.permissions())?;
        target
    } else {
        output = Some(fs::File::create_new(target)?);
        source
    };
    let mut input = fs::File::open(path)?.take(metadata.len());
    let mut hash = crate::digest::B3Stream::default();
    crate::digest::absorb(&mut input, |bytes| {
        if let Some(file) = &mut output {
            file.write_all(bytes)?;
        }
        hash.update(bytes);
        Ok(())
    })?;
    if input.limit() != 0 || Metadata::of_file(input.get_ref())?.tuple.2 != metadata.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if let Some(output) = output {
        let permissions = metadata.permissions();
        output.set_permissions(if cfg!(windows) {
            crate::sys::fs::writable(permissions)
        } else {
            permissions
        })?;
    }
    Ok(hash.digest())
}

/// The tuple after the read and the digest of the file at `path`, as [`Walk::file`] reads a file with no copy.
fn read(path: &Path, len: u64) -> io::Result<(Tuple, B3)> {
    let mut input = fs::File::open(path)?.take(len);
    let digest = B3::read(&mut input)?;
    let read = Metadata::of_file(input.get_ref())?.tuple;
    if input.limit() != 0 || read.2 != len {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((read, digest))
}

/// Refuses Windows reparse points, including directory junctions, before descending or copying.
fn metadata(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&metadata)
        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
        != 0
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(metadata)
}
