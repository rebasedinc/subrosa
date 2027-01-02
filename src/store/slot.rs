//! Private incremental slots and their compiler state.

use std::{
    ffi::{OsStr, OsString},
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
        fs::{At, Metadata, Tuple, change_now, lock_file, relink, rename_unheld, write_whole},
        rt::Tokens,
    },
};

pub(super) const AREA: &str = "incr-v1";

/// Which previous compiler files this compile may read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SlotStart {
    Local,
    Seed,
    /// The child cannot write the source. Only its disposable compiler inputs may refer to that source.
    Borrow,
    Fresh,
}

/// Each verified snapshot pins its split debug files here, each by the name that its object holds.
const DEBUG_NAMES: &str = ".subrosa-names";

/// The walk and the publication use the same index. Keep all names when several pins share a file.
#[derive(Debug, Default)]
struct Pins {
    names: Vec<(OsString, Settled)>,
    files: FastMap<(u64, u64), usize>,
}

impl Pins {
    fn find(&self, file: &fs::Metadata) -> Option<(Tuple, Settled)> {
        if self.files.is_empty() {
            return None;
        }
        let tuple = Metadata::of(file).tuple;
        let &index = self.files.get(&(tuple.0, tuple.1))?;
        Some((tuple, self.names[index].1))
    }
}

/// An incremental slot: the private directory of rustc for one worktree, unit, and mode, held through its
/// crash-released lock. A collection removes no held slot, and its scan accepts files that move. So a compile takes,
/// seals, and returns its state beside a collection, which can then count this tree wrongly until the next one.
#[derive(Debug)]
pub(crate) struct Slot {
    /// The published snapshot. Its lock also protects the adjacent compiler links.
    pub(crate) dir: PathBuf,
    /// The writable `-C incremental` directory. Only this attempt receives its path.
    pub(crate) state: PathBuf,
    /// A verified compiler session starts this attempt. A snapshot held only for recovery does not count.
    pub(crate) reused: bool,
    /// The budgets of the first snapshot of the slot. One that replaces it needs no room.
    disk: Option<Budgets>,
    /// The store whose disk budget pays for the slot.
    pub(crate) store: Store,
    paid: Option<Charge>,
    published: AtomicBool,
    /// The link beside the slot that names the output directory of the compile, when the compile writes through it.
    pub(crate) out: Option<PathBuf>,
    /// The root and relative link that verification created. Keep it until the compiler releases its slot.
    pub(crate) temporary_link: Option<(PathBuf, PathBuf)>,
    /// The slot that supplied the session can also supply unchanged output blocks on APFS.
    #[cfg(target_os = "macos")]
    pub(super) previous: Option<PathBuf>,
    /// The seal can reuse the digest of the final archive while its file stamp still matches.
    #[cfg(target_os = "macos")]
    pub(super) archive: std::sync::OnceLock<Settled>,
    /// The child can remove a private link. Its target stays under the shared slot lock and the kernel write rule.
    pub(crate) inputs: Option<(PathBuf, crate::sys::fs::Lock)>,
    /// The directory beside the slot with a hard link of each library that the compile links, when it reads them there.
    pub(crate) libraries: Option<PathBuf>,
    /// The directory of the store that keeps each split debug file of the compiles of its unit ([`SPLITS`]), when the
    /// objects of the compile name their files there.
    pub(crate) split: Option<PathBuf>,
    /// Each file that the take or private copy settled ([`Known`]).
    settled: Vec<Settled>,
    /// Each debug file that the last snapshot pins.
    pins: Pins,
    /// Only a verified take by rename can return its previous snapshot.
    original: Option<Original>,
    /// Digests of metadata work products in the verified input sessions.
    pub(crate) metadata: Vec<B3>,
    /// A compile that needs current source information starts beside the last successful session.
    saved: bool,
    lock: crate::sys::fs::Lock,
}

/// Rustc adds a session directory and a lock beside the old session. Keep the names in directories
/// with subdirectories. The original digest still covers every name and byte, including the leaves.
type Branches = FastMap<PathBuf, Vec<OsString>>;

#[derive(Debug)]
struct Original {
    operation: String,
    digest: B3,
    bytes: u64,
    branches: Branches,
}

#[derive(Debug, Default)]
enum WalkKind<'a> {
    #[default]
    Read,
    Take(&'a mut Branches, &'a mut bool, &'a mut Vec<B3>),
    Seed(&'a mut Vec<B3>, SlotStart),
    /// The sorted walk visits the verified debug names before the compiler sessions.
    Seal(FastMap<(B3, bool), PathBuf>),
    Recover(&'a Branches),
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
/// A seed verifies every byte before the compile. A take detaches files that still share published outputs, except a
/// debug file that is the file of its pin ([`Walk::shares`]).
/// Both record the private file identity. A second clock check covers these new files before rustc starts.
/// A verify always reads every byte. So does the take of a slot with no stat record of its seal.
///
/// A take thus trusts the tuple of a file, not its bytes (owner, 2026-11-29). A change that moves no field of the
/// tuple stays until `sr store verify` reads the slot: a damaged block, a write through a shared mapping whose page
/// is dirty, and a write of Windows through a handle that stays open. At the seal the same holds for a write in
/// place of a file of the take that sets the modification time back.
#[derive(Debug, Default)]
pub(super) struct Known<'a> {
    /// Each file that an earlier walk settled.
    files: &'a [Settled],
    kind: WalkKind<'a>,
    /// A split snapshot keeps immutable debug links outside the writable compiler state. The walk adds each one.
    pins: Option<&'a mut Pins>,
    /// The change time that the volume gave a change before this walk ([`change_now`]). A walk with none settles no
    /// file, and a later walk then reads each one.
    floor: Option<i64>,
    /// The tokens of a seal or of a seed, on whose spare tokens it reads the files of a directory at once
    /// ([`Walk::ahead`]).
    tokens: Option<&'a Tokens>,
}

impl Store {
    /// Whether the slot of `unit` in `mode` holds the incremental state of an earlier compile.
    pub(crate) fn has_slot(&self, unit: &Path, mode: &str) -> bool {
        let mut dir = self.root.join(AREA).join(unit);
        dir.as_mut_os_string().push(format!("-{mode}"));
        dir.is_dir()
    }

    /// A live operation can supply a sealed slot for a private copy under the shared slot lock.
    /// Only a completed operation can supply another operation with a slot by rename.
    /// A free operation lock without an end mark means that the writer stopped before completion.
    fn seed_ready(&self, id: &str, copy: bool) -> bool {
        let mark = self.root.join("tmp").join(id);
        match fs::symlink_metadata(&mark) {
            Err(error) => error.kind() == io::ErrorKind::NotFound,
            Ok(meta) => {
                meta.is_dir()
                    && this_boot(id)
                    && (mark.join(crate::sys::fs::ENDED).is_file()
                        || fs::symlink_metadata(mark.join("operation.lock"))
                            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                        || (copy && crate::sys::fs::held(&mark.join("operation"))))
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
        (unit, mode, start): (&Path, &str, SlotStart),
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
            let links = || fs::hard_link(&held, self.dir.join("links")).is_ok();
            let split = (splits && *self.links.get_or_init(links)).then(|| store.root.join(SPLITS).join(&base));
            let eligible =
                |id: &str, copy| (!cfg!(windows) || this_boot(id)) && (id == self.id || store.seed_ready(id, copy));
            let saved = Snapshot::read(bytes);
            let restore = saved.filter(|s| eligible(s.operation, false));
            let mut paid = None;
            let (mut settled, mut pins) = (Vec::new(), Pins::default());
            let mut copied = false;
            let mut original = None;
            let mut donor = None;
            let mut metadata = Vec::new();
            if let Ok(old) = store.sealed_charge(&dir, saved) {
                if !bytes.is_empty() {
                    lock.set_len(0).at(&held)?;
                }
                let fresh = Charge {
                    generation: old.generation,
                    ..Charge::default()
                };
                paid = Some(fresh);
                let restored = if let Some(saved) = restore
                    // A snapshot without the original names cannot restore a reused object's debug file.
                    && (!splits || dir.join(DEBUG_NAMES).is_dir() == split.is_some())
                    && rename_unheld(&dir, &state).is_ok()
                {
                    let mut branches = Branches::default();
                    let known = Known {
                        files: &stats(&dir, saved.digest),
                        // A fresh compiler never reads this tree. Verify it for recovery without copying shared files.
                        kind: if start == SlotStart::Fresh {
                            WalkKind::Read
                        } else {
                            WalkKind::Take(&mut branches, &mut copied, &mut metadata)
                        },
                        pins: split.is_some().then_some(&mut pins),
                        floor: change_now(&lock).ok(),
                        tokens: None,
                    };
                    match contents(&state, &dir, saved.bytes, None, None, known) {
                        Ok((digest, bytes, files)) if (digest, bytes) == (saved.digest, saved.bytes) => {
                            original = Some(Original {
                                operation: saved.operation.to_owned(),
                                digest,
                                bytes,
                                branches,
                            });
                            settled = files;
                            paid = Some(old);
                            true
                        }
                        _ => {
                            discard(&state)?;
                            metadata.clear();
                            pins = Pins::default();
                            copied = false;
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
                if matches!(start, SlotStart::Seed | SlotStart::Borrow) && !restored && (!splits || split.is_some()) {
                    let known = Known {
                        kind: WalkKind::Seed(&mut metadata, start),
                        pins: splits.then_some(&mut pins),
                        tokens,
                        ..Known::default()
                    };
                    match seed(&dir, &state, |id| eligible(id, true), (&store, disk), known) {
                        Ok(Some(Seed { charge, files, source })) => {
                            donor = Some(source);
                            settled = files;
                            paid = Some(charge);
                        }
                        Ok(None) => {}
                        Err(_) => {
                            discard(&state)?;
                            metadata.clear();
                            pins = Pins::default();
                        }
                    }
                }
            }
            // A private file has no compiler writer yet. Its creation can follow the clock check of the take.
            let copied = copied || donor.is_some();
            if copied {
                let floor = change_now(&lock).ok();
                settled.retain(|(tuple, _)| floor.is_some_and(|floor| tuple.4 < floor));
            }
            let mut slot = Slot {
                state,
                reused: start != SlotStart::Fresh && (original.is_some() || copied),
                dir,
                store,
                disk: original.is_none().then_some(disk),
                paid,
                published: AtomicBool::new(false),
                lock,
                out: None,
                temporary_link: None,
                #[cfg(target_os = "macos")]
                previous: None,
                #[cfg(target_os = "macos")]
                archive: std::sync::OnceLock::new(),
                inputs: None,
                libraries: None,
                split,
                settled,
                pins,
                original,
                metadata,
                saved: false,
            };
            if slot.split.is_some() {
                let names = slot.state.join(DEBUG_NAMES);
                match fs::rename(&names, slot.state.with_extension("dwo")) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).at(&names),
                }
            }
            if start == SlotStart::Fresh && slot.original.is_some() {
                let saved = slot.state.with_extension("saved");
                rename_unheld(&slot.state, &saved).at(&saved)?;
                slot.saved = true;
            }
            // A seed grants access before it copies. A take keeps the grant of the stable slot name.
            #[cfg(windows)]
            if !copied || slot.original.is_some() {
                fs::create_dir_all(&slot.state)
                    .and_then(|()| crate::sys::fs::grant_as(&slot.state, &slot.dir))
                    .at(&slot.state)?;
            }
            slot.out = out.filter(|_| !splits || slot.split.is_some()).and_then(|out| {
                let link = slot.dir.with_extension("out");
                #[cfg(target_os = "macos")]
                {
                    // The output is a hint. The seal verifies its bytes against the new compiler file.
                    let prior = donor.as_ref().map(|(source, _)| source.with_extension("out"));
                    slot.previous = fs::read_link(prior.as_ref().unwrap_or(&link))
                        .ok()
                        .filter(|path| path.parent() == Some(slot.store.root().join("out").as_path()));
                }
                relink(&slot.store.path(out), &link, false).ok().map(|()| link)
            });
            if start == SlotStart::Borrow {
                slot.inputs = donor;
            }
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
        let paid = slot.paid.ok_or(io::ErrorKind::StorageFull)?;
        let current = slot.store.snapshot_charge(&slot.state, paid)?;
        let limit = slot.store.snapshot_room(slot.disk, current.bytes())?;
        let mut physical = 0;
        let sealed = change_now(&slot.lock).ok();
        let mut pins = Pins::default();
        let known = Known {
            files: &slot.settled,
            kind: WalkKind::Seal(FastMap::default()),
            pins: slot.split.is_some().then_some(&mut pins),
            floor: sealed,
            tokens,
        };
        let (digest, bytes, files) = contents(&slot.state, &slot.dir, limit, None, Some(&mut physical), known)?;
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
                slot.publish(&self.id, digest, bytes, next)?;
                self.slots.lock().push(slot.dir.clone());
                Ok(())
            })
            .map(|_| ())
    }
}

impl Slot {
    /// Installs the private directory and its record under the exclusive slot lock.
    fn publish(&self, operation: &str, digest: B3, bytes: u64, charge: Charge) -> io::Result<()> {
        let mut frame = [0; MAX];
        let seal = Snapshot {
            operation,
            digest,
            bytes,
            generation: charge.generation,
            physical: charge.physical,
            written: charge.written,
        };
        let record = seal.write(&mut frame).ok_or(io::ErrorKind::InvalidData)?;
        let mut file = &*self.lock;
        file.rewind()
            .and_then(|()| file.write_all(record))
            .at(&self.dir.with_extension("lock"))?;
        if let Err(error) = rename_unheld(&self.state, &self.dir) {
            file.set_len(0)?;
            return Err(error).at(&self.dir);
        }
        self.published.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// A failed attempt can return only the previous tree under its original producer.
    /// Check full file stamps. A successful seal alone can ignore the change time of a hard link.
    fn recover(&self, original: &Original) -> io::Result<()> {
        if self.saved {
            discard(&self.state)?;
            rename_unheld(&self.state.with_extension("saved"), &self.state)?;
        }
        if self.lock.metadata()?.len() != 0 || !metadata(&self.state)?.is_dir() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let debug = self.state.with_extension("dwo");
        if self.split.is_some() && debug.try_exists()? {
            fs::rename(debug, self.state.join(DEBUG_NAMES))?;
        }
        let known = Known {
            files: &self.settled,
            kind: WalkKind::Recover(&original.branches),
            ..Known::default()
        };
        let mut physical = 0;
        let (digest, bytes, _) = contents(&self.state, &self.dir, original.bytes, None, Some(&mut physical), known)?;
        if (digest, bytes) != (original.digest, original.bytes) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // The take can detach a hard link whose allocation the last collection charged to another owner.
        self.store
            .retain_snapshot(self.disk, self.paid, bytes, physical, &self.state, |next| {
                self.publish(&original.operation, digest, bytes, next)
            })
            .map(|_| ())
    }

    /// The digest of a verified archive or a pinned debug file of an unchanged unit.
    pub(super) fn known(&self, output: &fs::Metadata) -> Option<B3> {
        #[cfg(target_os = "macos")]
        if let Some((stamp, digest)) = self.archive.get()
            && *stamp == Metadata::of(output).tuple
        {
            return Some(*digest);
        }
        let (file, (pin, digest)) = self.pins.find(output)?;
        // A new hard link changes the inode time. Length and modification time must still match.
        ((pin.2, pin.3) == (file.2, file.3)).then_some(digest)
    }

    /// Restores the debug name embedded in each reused object. Each retained name also goes into the next snapshot.
    pub(super) fn keep_split(&self, out: &Path, files: &[(String, B3)], written: &mut Vec<PathBuf>) -> io::Result<()> {
        // `<crate>.<unit>` of `<crate>.<unit>.<session>.rcgu.dwo`. A compile names one file for each unit.
        fn unit(name: &str) -> &str {
            name.rsplitn(4, '.').nth(3).unwrap_or(name)
        }
        let Some(split) = &self.split else { return Ok(()) };
        let mut names = self.state.with_extension("dwo");
        let retained = self.state.is_dir();
        if retained {
            // The next snapshot starts with each pin of the last one.
            let next = self.state.join(DEBUG_NAMES);
            match fs::rename(&names, &next) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&next),
                moved => moved,
            }
            .at(&next)?;
            names = next;
        }
        let mut pins: FastMap<_, _> = (self.pins.names.iter())
            .filter_map(|(name, pin)| Some((unit(name.to_str()?), (name, pin))))
            .collect();
        for (name, digest) in files.iter().filter(|(name, _)| name.ends_with(".dwo")) {
            let file = out.join(name);
            let pin = (pins.get(unit(name)).copied()).filter(|(_, (_, bytes))| bytes == digest);
            let original = pin.map_or_else(|| OsStr::new(name), |(original, _)| original.as_os_str());
            let kept = names.join(original);
            let held = pin.is_some() && crate::sys::fs::same(&file, &kept);
            if pin.is_some() {
                pins.remove(unit(name));
                if !held {
                    // The snapshot verified the pin. Recheck its bytes before changing the sealed output's inode.
                    if B3::read(&mut fs::File::open(&kept)?)? != *digest {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    #[cfg(windows)]
                    crate::sys::fs::replace_readonly(&kept, &file).at(&file)?;
                    #[cfg(unix)]
                    fs::rename(&kept, &file).at(&file)?;
                }
            }
            if !held || !crate::sys::fs::same(&file, &split.join(original)) {
                super::keep_split(split, &file, original, written)?;
            }
            if retained && !held {
                fs::hard_link(&file, &kept).at(&kept)?;
            }
        }
        if retained {
            // No object of this compile holds these names.
            for (name, _) in pins.into_values() {
                fs::remove_file(names.join(name)).at(&names)?;
            }
        }
        Ok(())
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let (Some((root, link)), Some(out)) = (&self.temporary_link, &self.out)
            && let Some(parent) = link.parent()
            && crate::sys::fs::confined(root, root, parent).is_ok()
        {
            let path = root.join(link);
            if fs::read_link(&path).is_ok_and(|target| crate::sys::fs::plain(target) == *out) {
                // A failed removal leaves a private link. The next use checks its target again.
                #[cfg(unix)]
                drop(fs::remove_file(path));
                #[cfg(windows)]
                drop(fs::remove_dir(path));
            }
        }
        if let Some(paid) = self.paid
            && !*self.published.get_mut()
            && let Ok(charge) = self.store.snapshot_charge(&self.state, paid)
        {
            // The seal refunds what a collection charged for the files of the failed attempt. A failed recovery discards
            // the private state as usual.
            if let Some(original) = &self.original
                && self.recover(original).is_ok()
            {
                return;
            }
            if matches!(discard(&self.state), Ok(true)) {
                // A failed refund leaves a conservative charge until the next collection.
                drop(self.store.refund_snapshot(charge));
            }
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

/// A verified copy and the directory that supplied it.
struct Seed {
    charge: Charge,
    files: Vec<Settled>,
    source: (PathBuf, crate::sys::fs::Lock),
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
    known: Known<'_>,
) -> io::Result<Option<Seed>> {
    let lock = dir.with_extension("lock");
    let (Some(workspace), Some(name), Some(lock)) = (dir.parent(), dir.file_name(), lock.file_name()) else {
        return Ok(None);
    };
    let Some(slots) = workspace.parent() else {
        return Ok(None);
    };
    let mut best: Option<(_, _, _, _, _)> = None;
    let mut frame = [0; MAX + 1];
    for entry in fs::read_dir(slots).at(slots)? {
        let mut path = entry.at(slots)?.path();
        if path == workspace {
            continue;
        }
        path.push(lock);
        let Ok(taken) = fs::metadata(&path).and_then(|f| f.modified()) else {
            continue;
        };
        if best.as_ref().is_some_and(|(newest, ..)| taken <= *newest) {
            continue;
        }
        let Ok(held) = crate::sys::fs::Lock::shared(&path) else {
            continue;
        };
        path.set_file_name(name);
        if let Ok(body) = read_frame(&held, &mut frame)
            && let Some(saved) = Snapshot::read(body)
            && ready(saved.operation)
            && path.is_dir()
            && (known.pins.is_none() || path.join(DEBUG_NAMES).is_dir())
        {
            best = Some((taken, path, held, saved.digest, saved.bytes));
        }
    }
    let Some((_, source, held, digest, bytes)) = best else {
        return Ok(None);
    };
    let mut files = Vec::new();
    let charge = store.retain_snapshot(Some(disk), None, bytes, 0, state, |_| {
        let (found, length, copied) = contents(&source, dir, bytes, Some(state), None, known)?;
        if (found, length) != (digest, bytes) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        files = copied;
        Ok(())
    })?;
    Ok(Some(Seed {
        charge,
        files,
        source: (source, held),
    }))
}

/// Repair the library directory under the slot lock. Relinking an unchanged library invalidates its file stamp.
fn link_libraries(slot: &Path, files: &[PathBuf]) -> io::Result<PathBuf> {
    let dir = slot.with_extension("libraries");
    let mut needed: FastMap<_, _> = files
        .iter()
        .filter_map(|file| Some((file.file_name()?, file)))
        .collect();
    if needed.len() != files.len() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // A hard link would change the inode time of metadata in the producer's incremental slot.
    let symbolic = |file: &Path| file.extension().is_some_and(|ext| ext == "rmeta");
    if metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
        let mut stale = Vec::new();
        for (index, entry) in fs::read_dir(&dir)?.enumerate() {
            if index == ENTRIES {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let entry = entry?;
            let path = entry.path();
            if let Some((name, file)) = path.file_name().and_then(|name| needed.remove_entry(name)) {
                let correct = if symbolic(file) {
                    fs::read_link(&path).is_ok_and(|target| target == *file)
                } else {
                    entry.file_type()?.is_file() && crate::sys::fs::same(file, &path)
                };
                if correct {
                    continue;
                }
                needed.insert(name, file);
            }
            stale.push(path);
        }
        for path in stale {
            crate::sys::fs::remove_protected(&path)?;
        }
    } else {
        discard(&dir)?;
        fs::create_dir(&dir)?;
    }
    for (name, file) in needed {
        let to = dir.join(name);
        if symbolic(file) {
            #[cfg(unix)]
            std::os::unix::fs::symlink(file, to)?;
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(file, to)?;
        } else {
            fs::hard_link(file, to)?;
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

/// Computes the digest and logical size of the compiler files in `dir`, a state of the slot `slot`. Returns each file that
/// the walk settled. A seed copies them to the private directory `to`, and its caller checks the private stamps against
/// the volume clock. With no copy, a file in `known` takes its digest from there ([`Known`]).
/// The byte limit bounds reads and copies. The nesting and entry limits bound the directory walk.
pub(super) fn contents(
    dir: &Path,
    slot: &Path,
    limit: u64,
    to: Option<&Path>,
    physical: Option<&mut u64>,
    known: Known<'_>,
) -> io::Result<(B3, u64, Vec<Settled>)> {
    let name = slot.file_name().ok_or(io::ErrorKind::InvalidInput)?;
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
        #[cfg(windows)]
        slot,
        to,
        pins: known.pins.map(|pins| (dir.join(DEBUG_NAMES), pins)),
        floor: known.floor,
        tokens: known.tokens,
        settled: Vec::new(),
    };
    walk.dir(dir, to, 16, None)?;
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
    kind: WalkKind<'a>,
    /// The stable path of the slot, which the write rule of its compiles names.
    #[cfg(windows)]
    slot: &'a Path,
    /// The private directory that a seed fills.
    to: Option<&'a Path>,
    /// The directory of the pins, and each pin that the walk visited.
    pins: Option<(PathBuf, &'a mut Pins)>,
    floor: Option<i64>,
    tokens: Option<&'a Tokens>,
    settled: Vec<Settled>,
}

impl Walk<'_> {
    /// Adds the directory `dir`, at most `depth` levels deep, and copies it to `to`.
    fn dir(&mut self, dir: &Path, to: Option<&Path>, depth: u8, donor: Option<&Path>) -> io::Result<()> {
        if depth == 0 || !metadata(dir)?.is_dir() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(dir)? {
            self.entries = self.entries.checked_sub(1).ok_or(io::ErrorKind::InvalidData)?;
            names.push(entry?.file_name());
        }
        names.sort_unstable();
        if let WalkKind::Recover(branches) = &self.kind
            && let Some(saved) = branches.get(dir)
        {
            for name in names.extract_if(.., |name| saved.binary_search(name).is_err()) {
                let extra = dir.join(name);
                if metadata(&extra)?.is_dir() {
                    discard(&extra)?;
                } else {
                    fs::remove_file(extra)?;
                }
            }
        }
        let mut source = dir.to_owned();
        let mut target = to.map(Path::to_owned);
        let mut entries = Vec::with_capacity(names.len());
        for name in names {
            source.push(&name);
            let file = metadata(&source)?;
            // Inspect the private clone before replacing a disposable name. The digest reads the protected input.
            if let Some(donor) = donor
                && file.is_file()
                && cache_input(&source)
            {
                let input = donor.join(&name);
                let original = metadata(&input)?;
                if original.is_file() && crate::sys::fs::links(&input, &original)? == 1 {
                    relink(&input, &source, false)?;
                }
            }
            entries.push((file, name));
            source.pop();
        }
        if let Some(target) = to {
            // Clone a bounded session directory in one call. Verify the private directory from scratch.
            // A volume without directory clones still supports the file copy below.
            #[cfg(target_os = "macos")]
            if self.pins.is_none()
                && entries.len() > 1
                && entries.iter().all(|(file, _)| file.is_file())
                && entries
                    .iter()
                    .try_fold(self.remaining, |left, (file, _)| left.checked_sub(file.len()))
                    .is_some()
                && crate::sys::fs::clone_dir(dir, target).is_ok()
            {
                self.entries += entries.len();
                let donor = matches!(self.kind, WalkKind::Seed(_, SlotStart::Borrow)).then_some(dir);
                return self.dir(target, None, depth, donor);
            }
            fs::create_dir(target)?;
            // Let new files inherit the rule. A later grant rewrites the access list of each child.
            #[cfg(windows)]
            if self.to == Some(target) {
                crate::sys::fs::grant_as(target, self.slot)?;
            }
        }
        self.hash.count(entries.len());
        if let WalkKind::Take(branches, ..) = &mut self.kind
            && entries.iter().any(|(file, _)| file.is_dir())
        {
            branches.insert(dir.to_owned(), entries.iter().map(|(_, name)| name.clone()).collect());
        }
        let entries = Arc::new(entries);
        let mut ahead = self.ahead(dir, to, &entries)?.into_iter();
        for (metadata, name) in entries.iter() {
            let read = ahead.next().flatten();
            self.hash.bytes(&native::bytes(name));
            source.push(name);
            if let Some(copy) = &mut target {
                copy.push(name);
            }
            if metadata.is_dir() {
                self.hash.tag(1);
                self.dir(&source, target.as_deref(), depth - 1, None)?;
            } else if metadata.is_file() {
                let size = metadata.len();
                self.remaining = self.remaining.checked_sub(size).ok_or(io::ErrorKind::StorageFull)?;
                self.hash.tag(0);
                self.hash.bool(super::executable(metadata));
                self.hash.u64(size);
                let digest = self.file(&source, target.as_deref(), metadata, read)?;
                if name == "metadata.rmeta"
                    && let WalkKind::Take(_, _, prior) | WalkKind::Seed(prior, _) = &mut self.kind
                {
                    prior.push(digest);
                }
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
        if let Some(target) = target {
            let (tuple, digest) = match read {
                Some(file) => file,
                None => match self.shares(metadata) {
                    Some(digest) => {
                        fs::hard_link(source, target)?;
                        (Metadata::of(&fs::symlink_metadata(target)?).tuple, digest)
                    }
                    None => copied(
                        source,
                        target,
                        metadata,
                        pinned,
                        matches!(self.kind, WalkKind::Seed(_, SlotStart::Borrow)),
                    )?,
                },
            };
            if pinned {
                self.pin(source, tuple, digest);
            } else {
                self.settle(tuple, digest);
            }
            return Ok(digest);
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
        let shared = self.shares(metadata);
        let detach = !pinned && shared.is_none() && (links > 1 || cfg!(windows) && metadata.permissions().readonly());
        let open = || file.map_or_else(|| fs::File::open(source), Ok);
        if detach && let WalkKind::Take(_, copied, _) = &mut self.kind {
            // Remove only the private name. The open handle supplies its bytes.
            let input = open()?;
            fs::remove_file(source)?;
            let (tuple, digest) = write_copy(input, source, metadata, true)?;
            self.settled.push((tuple, digest));
            **copied = true;
            return Ok(digest);
        }
        let known = || shared.or_else(|| self.known(tuple, metadata.len()));
        let (tuple, digest) = match read.or_else(|| known().map(|digest| (tuple, digest))) {
            Some(known) => known,
            None => {
                // rustc links a new object from its output directory, so the object has the access rule of that
                // directory. The rule of the slot lets the next compile link it. Else rustc copies each object, and
                // Windows Defender scans each copy.
                #[cfg(windows)]
                if let WalkKind::Seal(_) = self.kind {
                    crate::sys::fs::grant_as(source, self.slot)?;
                }
                let input = open()?;
                if metadata.len() > LEAF && self.tokens.is_some() {
                    // Spare tokens also hash one large file, such as the dependency graph of rustc.
                    let digest = super::content(source, metadata.len(), self.tokens)?;
                    let read = Metadata::of_file(&input)?.tuple;
                    if read.2 != metadata.len() {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    (read, digest)
                } else {
                    hash_file(input, metadata.len(), None)?
                }
            }
        };
        // The output now holds the original file. Retire its private copy only after rustc exits.
        if cfg!(unix)
            && self.pins.is_some()
            && let WalkKind::Seal(names) = &mut self.kind
            && source.extension().is_some_and(|ext| ext == "dwo")
        {
            let key = (digest, super::executable(metadata));
            if pinned {
                names.insert(key, source.to_owned());
            } else if links == 1
                && let Some(pin) = names.get(&key)
            {
                fs::remove_file(source)?;
                fs::hard_link(pin, source)?;
                return Ok(digest);
            }
        }
        if pinned {
            self.pin(source, tuple, digest);
        }
        self.settle(tuple, digest);
        Ok(digest)
    }

    /// Keeps the pin `source` for its slot, and its file for the session file that shares it.
    fn pin(&mut self, source: &Path, tuple: Tuple, digest: B3) {
        if let Some((_, pins)) = &mut self.pins
            && let Some(name) = source.file_name()
        {
            if cfg!(unix) {
                pins.files.insert((tuple.0, tuple.1), pins.names.len());
            }
            pins.names.push((name.to_owned(), (tuple, digest)));
        }
    }

    /// The digest of a session file that is the file of a pin. The session keeps that file, and a seed links it: it is
    /// read-only, and rustc links it or replaces its name, and never writes in place. A copy would cost each edit a
    /// write of the debug file of each unit.
    fn shares(&self, file: &fs::Metadata) -> Option<B3> {
        let (tuple, (pin, digest)) = self.pins.as_ref()?.1.find(file)?;
        (pin == tuple).then_some(digest)
    }

    /// The digest of the file of `tuple` and `len` bytes that an earlier walk settled ([`Known`]). A seal knows a file
    /// of its take by its length and modification time.
    fn known(&self, tuple: Tuple, len: u64) -> Option<B3> {
        let &(known, digest) = self.known.get(&(tuple.0, tuple.1))?;
        ((known == tuple || matches!(self.kind, WalkKind::Seal(_)) && (known.2, known.3) == (tuple.2, tuple.3))
            && tuple.2 == len)
            .then_some(digest)
    }

    /// Whether the file `source` is a pinned debug name, which a copy takes as a hard link.
    fn pinned(&self, source: &Path) -> bool {
        (self.pins.as_ref()).is_some_and(|(dir, _)| source.starts_with(dir))
    }

    /// Reads each file of `entries` of `dir` that no earlier walk settled, on the spare tokens of [`Known::tokens`] at
    /// once. A walk that copies places the copy of each file in `to` there too ([`copied`]). Gives the tuple and the
    /// digest of each such file in entry order. A copy supplies the tuple of the destination.
    /// A walk in place reads ahead only on Unix. Windows needs an open handle for the tuple.
    fn ahead(
        &self,
        dir: &Path,
        to: Option<&Path>,
        entries: &Arc<Vec<(fs::Metadata, OsString)>>,
    ) -> io::Result<Vec<Option<Settled>>> {
        let Some(tokens) = self
            .tokens
            .filter(|t| (cfg!(unix) || to.is_some()) && t.can_spread(entries.len()))
        else {
            return Ok(Vec::new());
        };
        let mut bytes = 0_u64;
        let mut reads = Vec::new();
        for (at, (file, _)) in entries.iter().enumerate() {
            if file.is_file()
                && self.shares(file).is_none()
                && (to.is_some() || self.known(Metadata::of(file).tuple, file.len()).is_none())
            {
                bytes = bytes.saturating_add(file.len());
                reads.push(at);
            }
        }
        let parts = usize::try_from(bytes.div_ceil(LEAF)).map_or(reads.len(), |parts| parts.min(reads.len()));
        if bytes > self.remaining || !tokens.can_spread(parts) {
            return Ok(Vec::new());
        }
        let files = Arc::clone(entries);
        let pinned = self.pinned(dir);
        let borrow = matches!(self.kind, WalkKind::Seed(_, SlotStart::Borrow));
        let (dir, to) = (dir.to_owned(), to.map(Path::to_owned));
        let next = AtomicUsize::new(0);
        let runs = tokens.spread(parts, move || {
            let mut done = Vec::new();
            while let Some(&at) = reads.get(next.fetch_add(1, Ordering::Relaxed)) {
                let (file, name) = &files[at];
                let source = dir.join(name);
                let read = match &to {
                    Some(target) => copied(&source, &target.join(name), file, pinned, borrow),
                    None => fs::File::open(source).and_then(|input| hash_file(input, file.len(), None)),
                };
                done.push((at, read));
            }
            done
        });
        let mut ahead = vec![None; entries.len()];
        for (at, read) in runs.into_iter().flatten() {
            ahead[at] = Some(read?);
        }
        Ok(ahead)
    }

    /// A seed checks the clock after copying. Other walks use the floor from before the walk.
    fn settle(&mut self, tuple: Tuple, digest: B3) {
        if self.to.is_some() || self.floor.is_some_and(|floor| tuple.4 < floor) {
            self.settled.push((tuple, digest));
        }
    }
}

/// Rustc can discard these names. Objects and metadata can reach the next session by hard link.
fn cache_input(source: &Path) -> bool {
    matches!(
        source.file_name().and_then(OsStr::to_str),
        Some("dep-graph.bin" | "query-cache.bin" | "work-products.bin")
    )
}

/// Returns the destination stamp and the digest. Read a pinned debug link or a clone directly.
/// Otherwise fill the private file and hash its bytes in one pass.
fn copied(source: &Path, target: &Path, metadata: &fs::Metadata, pinned: bool, borrow: bool) -> io::Result<Settled> {
    if borrow && cfg!(target_os = "macos") && cache_input(source) && crate::sys::fs::links(source, metadata)? == 1 {
        relink(source, target, true)?;
        return hash_file(fs::File::open(target)?, metadata.len(), None);
    }
    if pinned {
        fs::hard_link(source, target)?;
        return hash_file(fs::File::open(target)?, metadata.len(), None);
    }
    #[cfg(target_os = "macos")]
    if crate::sys::fs::cloned(source, target)? {
        return hash_file(fs::File::open(target)?, metadata.len(), None);
    }
    write_copy(fs::File::open(source)?, target, metadata, false)
}

/// Finish the private file before recording its identity. A detached file keeps its modification time.
fn write_copy(input: fs::File, target: &Path, source: &fs::Metadata, detach: bool) -> io::Result<Settled> {
    let output = fs::File::create_new(target)?;
    // FICLONE leaves both file offsets at zero. A refusal can use the same files for the full copy.
    #[cfg(target_os = "linux")]
    if !detach && crate::sys::fs::clone_into(&input, &output) {
        output.set_permissions(source.permissions())?;
        return hash_file(output, source.len(), None);
    }
    let (_, digest) = hash_file(input, source.len(), Some(&output))?;
    if detach {
        output.set_modified(source.modified()?)?;
    }
    // Windows creates a writable file with the directory's access rule.
    #[cfg(unix)]
    output.set_permissions(if detach {
        crate::sys::fs::writable(source.permissions())
    } else {
        source.permissions()
    })?;
    let tuple = Metadata::of_file(&output)?.tuple;
    if tuple.2 != source.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((tuple, digest))
}

/// Hashes exactly `len` bytes and fills the optional copy in one pass.
/// Take the tuple from the open file after the read.
fn hash_file(file: fs::File, len: u64, mut output: Option<&fs::File>) -> io::Result<Settled> {
    let mut input = file.take(len);
    let mut hash = crate::digest::B3Stream::default();
    crate::digest::absorb(&mut input, |bytes| {
        if let Some(file) = &mut output {
            file.write_all(bytes)?;
        }
        hash.update(bytes);
        Ok(())
    })?;
    let read = Metadata::of_file(input.get_ref())?.tuple;
    if input.limit() != 0 || read.2 != len {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((read, hash.digest()))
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
