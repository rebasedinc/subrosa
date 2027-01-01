//! Input queries and the file ledger (overview §4.2).
//!
//! The [`Stamp`] of an input is its ledger entry: the stat tuple from before its content read.
//! Inputs that permit stamp verification trust a matching stamp without a second read.
//! Stamp verification follows the racy-index rule of git.
//! If timestamp granularity can hide an edit, verification reads the content again.
//! The next command on this boot and the compiler input checks can verify a direct save against the file clock.
//! [`RealPath`] verifies its canonical name instead. Metadata cannot prove that name.
//! Paths are native byte strings. Lookups follow symlinks. The mode is part of the stamp.

use std::{
    ffi::{OsStr, OsString},
    future, io,
    io::Read as _,
    iter::Peekable,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
    vec::IntoIter,
};

use super::{Counts, Cx, Engine, Failure, Kind, Moment, NodeId, Query, Reads, Value, resource};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder, Sink},
    format::{
        credential, native,
        state::{Decoder, Persist, Writer},
        trace::Held,
    },
    model::hash::{FastMap, FastSet},
    sys::{
        fs::{self, Entries, Entry, EntryKind, Metadata, RACY_NS, Tuple, Unsorted, nanos},
        process::{self, ProcessSpec, Status},
        rt::{self, Bytes, Listing, Read},
    },
};

/// One file system observation and the time of the lookup.
#[derive(Clone, Copy, Debug)]
pub struct Stamp {
    observed: Observation,
    /// When the stamp was taken (ns since the Unix epoch).
    taken: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Observation {
    Stat {
        device: u64,
        inode: u64,
        size: u64,
        modified: i64,
        changed: i64,
        mode: u32,
    },
    Kind(EntryKind),
    Absent,
    Nameless,
    Denied,
}

impl Observation {
    const fn stat((device, inode, size, modified, changed, mode): Tuple) -> Self {
        Self::Stat {
            device,
            inode,
            size,
            modified,
            changed,
            mode,
        }
    }
}

/// The size from which the digest of a file has a note in the store: a read and a hash cost more than the note.
pub(crate) const NOTED: u64 = 256 * 1024;

impl Stamp {
    const fn new(observed: Observation) -> Self {
        Self { observed, taken: 0 }
    }

    pub(super) const fn of(metadata: &Metadata) -> Self {
        Self::new(Observation::stat(metadata.tuple))
    }

    /// Whether the current lookup gives the recorded observation.
    pub(super) fn matches(&self, observed: &io::Result<Metadata>) -> bool {
        match (self.observed, observed) {
            (stat @ Observation::Stat { .. }, Ok(metadata)) => stat == Observation::stat(metadata.tuple),
            (Observation::Kind(kind), Ok(metadata)) => kind == metadata.kind,
            (Observation::Absent, Err(error)) => absent(error),
            (Observation::Nameless, Err(error)) => nameless(error),
            (Observation::Denied, Err(error)) => denied(error),
            _ => false,
        }
    }

    /// Whether the open that gave `opened` found the entry as this stamp shows it.
    fn shows(&self, opened: &Held) -> bool {
        matches!(self.observed, Observation::Stat { inode, size, changed, .. }
            if (inode, size, changed) == (opened.index, opened.size, opened.changed))
    }

    /// Ignores the change time of a file that this run linked.
    pub(super) const fn unlinked(mut self) -> Self {
        if let Observation::Stat { modified, changed, .. } = &mut self.observed {
            *changed = *modified;
        }
        self
    }

    /// This stamp, taken at `taken` (ns since the Unix epoch).
    pub(super) const fn at(self, taken: i64) -> Self {
        Self { taken, ..self }
    }

    /// Whether the entry changed too close to the stamp for its times to
    /// show a later edit.
    #[must_use]
    pub const fn racy(&self) -> bool {
        matches!(self.observed, Observation::Stat { modified, .. } if self.taken.saturating_sub(modified) < RACY_NS)
    }

    /// Whether the new stat `observed` shows that the entry did not change: it matches this stamp, and this stamp is
    /// not racy.
    pub(super) fn unchanged(&self, observed: &io::Result<Metadata>) -> bool {
        !self.racy() && self.matches(observed)
    }

    /// A direct save can give both file times the same tick. If that tick precedes the read, a later write must change it.
    fn direct_save(&self) -> bool {
        matches!(self.observed, Observation::Stat { modified, changed, .. }
            if modified == changed && before(changed, self.taken))
    }

    /// Verify the previous read against this revision's file clock and stat.
    pub(super) fn saved_file(&self, start: i64, observed: &io::Result<Metadata>) -> bool {
        self.taken <= start
            && self.direct_save()
            && observed.as_ref().is_ok_and(|stat| stat.kind == EntryKind::File)
            && self.matches(observed)
    }

    /// Keep the usual stamp rule for an earlier revision or a restored time.
    fn unchanged_since_read(&self, stat: Metadata, start: i64) -> bool {
        self.matches(&Ok(stat)) && (!self.racy() || (self.taken == start && self.direct_save()))
    }

    /// Whether the revision that started at `start` took this stamp, and its entry changed at or after `start`.
    /// The read then cannot show the value that the entry held at `start`. An absence and a kind have no time,
    /// so they count as held since before `start`.
    pub(super) fn late(&self, start: i64) -> bool {
        matches!(self.observed, Observation::Stat { changed, .. } if self.taken == start && !before(changed, start))
    }
}

/// The stat tuple `tuple` of a file that a process of the run linked, as the late-read check takes it:
/// its change time is its modification time. A hard link moves the change time and the link count of
/// its file, which the run reads, and no stat tuple holds the link count. Each other change of the file, as a replace
/// or a write of another writer, moves its identity, its size, or its modification time.
const fn unlinked((device, inode, size, modified, _, mode): Tuple) -> Tuple {
    (device, inode, size, modified, modified, mode)
}

/// Stamps match when their stat tuples do, whenever they were taken.
impl PartialEq for Stamp {
    fn eq(&self, other: &Self) -> bool {
        self.observed == other.observed
    }
}

impl Eq for Stamp {}

/// The time now, in ns since the Unix epoch, by the clock that stamps a change of a file. A change
/// after this time never has an earlier stamp.
pub(super) fn now() -> i64 {
    fs::changes_from()
}

/// Whether the new stat `metadata` shows the file or the directory that a process opened as `opened`, with no change
/// since that open: the file index, the size, and the change time are those of the open, and that change time comes
/// before the open. Each change after the open has a stamp at or after the time of the open, so the stat would show it.
fn held(opened: &Held, metadata: &io::Result<Metadata>) -> bool {
    metadata.as_ref().is_ok_and(|stat| Stamp::of(stat).shows(opened)) && before(opened.changed, opened.at)
}

/// Whether a change at `changed` came before `start` (ns since the Unix epoch), which the clock of file changes gave.
/// Whole-second timestamps can come from filesystems with one-second resolution, or two-second
/// resolution on FAT. They must precede `start` by more than [`RACY_NS`].
fn before(changed: i64, start: i64) -> bool {
    let bound = if changed % 1_000_000_000 == 0 { RACY_NS } else { 0 };
    changed.saturating_add(bound) < start
}

impl Persist for Stamp {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        // The existing ledger reserves six modes for observations without a stat.
        let (dev, ino, size, modified, changed, mode) = match self.observed {
            Observation::Stat {
                device,
                inode,
                size,
                modified,
                changed,
                mode,
            } => (device, inode, size, modified, changed, mode),
            Observation::Absent => (0, 0, 0, 0, 0, u32::MAX),
            Observation::Kind(kind) => (0, 0, 0, 0, 0, u32::MAX - 1 - kind_value(kind)),
            Observation::Nameless => (0, 0, 0, 0, 0, u32::MAX - 4),
            Observation::Denied => (0, 0, 0, 0, 0, u32::MAX - 5),
        };
        e.u64(dev);
        e.u64(ino);
        e.u64(size);
        e.i64(modified);
        e.i64(changed);
        e.u32(mode);
        e.i64(self.taken);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let tuple = (d.u64()?, d.u64()?, d.u64()?, d.i64()?, d.i64()?, d.u32()?);
        let observed = match (tuple, u32::MAX - tuple.5) {
            ((0, 0, 0, 0, 0, _), 0) => Observation::Absent,
            ((0, 0, 0, 0, 0, _), 1) => Observation::Kind(EntryKind::File),
            ((0, 0, 0, 0, 0, _), 2) => Observation::Kind(EntryKind::Dir),
            ((0, 0, 0, 0, 0, _), 3) => Observation::Kind(EntryKind::Other),
            ((0, 0, 0, 0, 0, _), 4) => Observation::Nameless,
            ((0, 0, 0, 0, 0, _), 5) => Observation::Denied,
            (_, 0..=5) => return None,
            _ => Observation::stat(tuple),
        };
        Some(Self {
            observed,
            taken: d.i64()?,
        })
    }
}

/// What an edit that the run published left at a path ([`Engine::published`]): the stat tuple of the entry after the
/// edit, `None` for no entry, with the digest of a file or the entries of a directory.
#[derive(Clone)]
pub(super) enum Left {
    File(Option<Tuple>, Option<B3>),
    Dir(Option<Tuple>, Value<Option<Entries>>),
}

/// The content digest of a file. `None` when it does not exist or is not a
/// file.
#[derive(Debug)]
pub struct FileDigest;

impl Query for FileDigest {
    const NAME: &'static str = "FileDigest";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<Option<B3>, Failure> {
        if let Some(bytes) = cx.proposed(path) {
            return Ok(Some(B3::of(&bytes)));
        }
        let (owned, (stamp, read)) = match cx.engine.ahead_files.remove_entry(path.as_path()) {
            Some(entry) => entry,
            None => {
                let path = Value::new(path.clone(), cx.runtime.graph(), path.as_os_str().len()).map_err(resource)?;
                let (path, read) = cx.runtime.read(path).await;
                (path, cx.hashed(read).await)
            }
        };
        cx.stamp = stamp;
        Counts::add(&cx.engine.work.counts.statted, 1);
        match read {
            Ok(Some((digest, bytes))) => {
                Counts::add(&cx.engine.work.counts.read, 1);
                cx.engine.files.insert(
                    owned,
                    FileBytes {
                        bytes: Arc::new(bytes),
                        hashed: true,
                    },
                );
                Ok(Some(digest))
            }
            Ok(None) => Ok(None),
            Err(error) => Err(unreadable(path, &error)),
        }
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        Some(path)
    }
}

/// The entries of a directory, sorted by name. `None` when it does not exist or
/// is not a directory.
#[derive(Debug)]
pub struct DirEntries;

/// Each entry is its name as bytes, then a tag for its kind. The input class charges both buffers.
impl Persist for Entries {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.count(self.len());
        for entry in self {
            e.bytes(&native::bytes(entry.name));
            e.tag(match entry.kind {
                EntryKind::File => 0,
                EntryKind::Dir => 1,
                EntryKind::Other => 2,
            });
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let count = d.count()?;
        let mut entries = Unsorted::with_capacity(d.budget()?, count).ok()?;
        for _ in 0..count {
            let name = d.bytes()?;
            let kind = match d.u8()? {
                0 => EntryKind::File,
                1 => EntryKind::Dir,
                2 => EntryKind::Other,
                _ => return None,
            };
            entries.push(name, kind).ok()?;
        }
        entries.sort().ok()
    }
}

impl Query for DirEntries {
    const NAME: &'static str = "DirEntries";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = Option<Entries>;

    async fn compute(cx: &mut Cx<'_>, dir: &PathBuf) -> Result<Option<Entries>, Failure> {
        let (stamp, listed) = match cx.engine.ahead_dirs.remove(dir.as_path()) {
            Some(listed) => listed,
            None => {
                let dir = Value::new(dir.clone(), cx.runtime.graph(), dir.as_os_str().len()).map_err(resource)?;
                let (_, listed) = cx.runtime.list(dir).await;
                cx.sorted(listed).await
            }
        };
        cx.stamp = stamp;
        Counts::add(&cx.engine.work.counts.statted, 1);
        let entries = listed.map_err(|error| unreadable(dir, &error))?;
        if entries.is_some() {
            Counts::add(&cx.engine.work.counts.read, 1);
        }
        Ok(entries)
    }

    fn watched(dir: PathBuf) -> Option<PathBuf> {
        Some(dir)
    }
}

/// What reading a file found: its stamp, then its digest and contents, or
/// `None` when it is not a file.
pub(super) type FileRead = (Option<Stamp>, io::Result<Option<(B3, Bytes)>>);

/// Bytes retained for another reader. A package can use its recorded digest when the digest query hashed these bytes.
#[derive(Clone)]
pub(super) struct FileBytes {
    bytes: Arc<Bytes>,
    hashed: bool,
}

/// What listing a directory found: its stamp, then its entries sorted by
/// name, or `None` when it is not a directory.
pub(super) type DirRead = (Option<Stamp>, io::Result<Option<Entries>>);

/// What a process of the run wrote: each file and directory that it left, by its names and by its identity, which a link
/// and a `..` to it share.
#[derive(Debug, Default)]
pub(crate) struct Writes {
    names: FastSet<PathBuf>,
    files: FastSet<(u64, u64)>,
    /// Whether the process can have written more, which no record names.
    pub(crate) hidden: bool,
}

impl Writes {
    /// Adds the entry with `names`, whose stat is `stat`. The index is 0 when the host gives no identity.
    pub(crate) fn insert(&mut self, names: [PathBuf; 3], stat: &Metadata) {
        self.names.extend(names);
        self.files
            .extend((stat.tuple.1 != 0).then_some((stat.tuple.0, stat.tuple.1)));
    }

    /// Whether the process wrote the entry at `path`, whose new stat is `stat`.
    fn holds(&self, path: &Path, stat: &io::Result<Metadata>) -> bool {
        let same = |stat: &Metadata| self.files.contains(&(stat.tuple.0, stat.tuple.1));
        self.names.contains(path) || stat.as_ref().is_ok_and(same)
    }
}

impl Cx<'_> {
    /// Keeps the walk's `listing` for the next read of `dir` entries in this run. Keeps existing entries if the
    /// engine already holds them. A seal reads each output directory, so the outcome of a build lists it no more. A
    /// listing that the graph cannot admit stays out, and the read lists the directory.
    pub(crate) async fn listed(&mut self, dir: PathBuf, listing: Listing) {
        if !self.engine.unread::<DirEntries>(&dir) {
            return;
        }
        let len = dir.as_os_str().len();
        let Ok(key) = Value::new(dir, self.runtime.graph(), len) else {
            return;
        };
        let listed = self.sorted(listing).await;
        self.engine.ahead_dirs.insert(key, listed);
    }

    /// Compare a process's writes together. A concurrent compile can have read an earlier file through another name.
    /// Renew those digests in the comparison so one walk invalidates all readers of changed files.
    pub(crate) async fn compare_written(&mut self, left: &Writes, declared: &[PathBuf]) -> Result<(), Failure> {
        let mut files = Vec::new();
        if !left.names.is_empty() {
            let mut held = self.keys::<Digest>().into_iter();
            while !held.as_slice().is_empty() {
                for (path, stat) in self.runtime.metadata_many(&mut held).await {
                    // A hard link shares the identity of its source. The process did not write the source.
                    if left.holds(&path, &stat) && !self.engine.linked.contains(&path) {
                        self.wrote(&path)?;
                        files.push((self.dependency::<Digest>(&path)?, path));
                    }
                }
            }
        }
        self.engine
            .compare_written(self.runtime, left.hidden, declared, &files)
            .await?;
        // An older input can still need its first read of this revision.
        for (id, path) in files {
            self.engine.fetch::<Digest>(self.runtime, id, &path).await?;
        }
        Ok(())
    }

    /// The first input of `Q` values at `keys` that changes while a process runs since `start`, or that cannot show that
    /// it did not. With its path comes whether it moved: its value or its stat is another one now, or its time comes at
    /// or after the start. An input that cannot show it comes after each one that moved. Its time is in whole seconds, or
    /// its change time moved alone. The new stats run in batches, and the values of this run stay.
    ///
    /// The run holds an input when it read the value before the start and found no write of it since. The run also holds
    /// each entry of `left`, which the process itself wrote. An input that the run holds must read the same value again,
    /// and a file must also show that the process read that value: no write moved it, or the process opened it as the
    /// run holds it. Another program can write a second text and then restore the first one, as `git stash` and
    /// `git stash pop` do.
    ///
    /// Each other input must match its stamp, and show no change since the start. An entry that holds what an edit of
    /// the run left there shows none. The kind of a path is the same when a new stat gives that kind.
    ///
    /// A key can come with what its open by the process gave ([`Held`]). When the new stat is that of the open, with a
    /// change time before the open ([`held`]), the process read what the entry holds now.
    pub(crate) async fn changed<'k, Q: Query>(
        &mut self,
        keys: impl IntoIterator<Item = (&'k Q::Key, Option<Held>)>,
        (start, left): (Moment, &Writes),
    ) -> Result<Option<(PathBuf, bool)>, Failure> {
        // Each stamped input under the keys, once: its path, then its stamp, kind, and whether the run read it before.
        let (mut paths, mut inputs, mut pending, mut seen) = (Vec::new(), Vec::new(), Vec::new(), FastSet::default());
        for (key, opened) in keys {
            pending.push(self.engine.node::<Q>(self.runtime, key)?);
            while let Some(id) = pending.pop() {
                if !seen.insert(id) {
                    continue;
                }
                let record = &self.engine.records[id];
                pending.extend_from_slice(&self.engine.deps[record.deps.range()]);
                let kind = self.engine.kinds[usize::from(record.kind)];
                let Some(path) = (kind.watched)(self.engine.keys.resolve(record.key)) else {
                    continue;
                };
                // An input with no stamp was not read in this run, so it shows nothing.
                let Some(row) = record.stamp else {
                    return Ok(Some((path, false)));
                };
                paths.push(path);
                inputs.push((self.engine.stamps[row], kind, record.order <= start.order, opened));
            }
        }
        let (mut paths, mut inputs) = (paths.into_iter(), inputs.into_iter());
        let mut unsure = None;
        loop {
            let stats = self.runtime.metadata_many(&mut paths).await;
            if stats.is_empty() {
                return Ok(unsure.map(|path| (path, false)));
            }
            Counts::add(&self.engine.work.counts.statted, stats.len() as u64);
            for ((path, metadata), (stamp, kind, before, opened)) in stats.into_iter().zip(inputs.by_ref()) {
                let linked = self.engine.linked.contains(&path);
                let known = before || !linked && left.holds(&path, &metadata);
                // Another text can have come and gone in a file since the run read it, so the process must show which one
                // it opened. A tree needs no such proof, because each file that the process read has a key of its own.
                let file = known && Q::NAME == Digest::NAME;
                let (stamp, metadata) = match linked {
                    true => (
                        stamp.unlinked(),
                        metadata.map(|stat| Metadata {
                            tuple: unlinked(stat.tuple),
                            ..stat
                        }),
                    ),
                    false => (stamp, metadata),
                };
                let moved = match known {
                    // A kind, or an absence, is the same while a stat gives it: the time of its directory moves with
                    // each other entry. The value of rights comes from the stat alone, so no read shows more.
                    _ if kind.name == PathKind::NAME || kind.name == Rights::NAME => !stamp.matches(&metadata),
                    true => !stamp.unchanged(&metadata) && !self.reads_same(kind, &path, &metadata).await?,
                    false => !stamp.matches(&metadata),
                };
                if moved {
                    return Ok(Some((path, true)));
                }
                let shown = known && (!file || stamp.matches(&metadata))
                    || opened.is_some_and(|opened| held(&opened, &metadata) || known && stamp.shows(&opened));
                if shown || kind.name == PathKind::NAME {
                    continue;
                }
                // A link and an attribute move the change time alone. So does a swap that restores the other times.
                let same = |stat: &Metadata| Stamp::of(stat).unlinked() == stamp.unlinked();
                let alone = file && opened.is_none() && metadata.as_ref().is_ok_and(same);
                match self.unsettled(&path, &metadata, start.time).await? {
                    Some(true) if !alone => return Ok(Some((path, true))),
                    Some(_) if unsure.is_none() => unsure = Some(path),
                    _ => {}
                }
            }
        }
    }

    /// Whether the input of `kind` at `path`, whose new stat is `metadata`, reads its value of this run again. Only a
    /// file and a directory listing read again.
    async fn reads_same(
        &mut self,
        kind: Kind,
        path: &PathBuf,
        metadata: &io::Result<Metadata>,
    ) -> Result<bool, Failure> {
        Ok(match kind.name {
            Digest::NAME => {
                let fresh = self.input_digest(path, metadata.as_ref().ok()).await?;
                *self.get::<Digest>(path).await? == fresh
            }
            DirEntries::NAME => {
                let old = self.get::<DirEntries>(path).await?;
                self.lists(path, (*old).as_ref()).await?
            }
            _ => false,
        })
    }

    /// Whether the directory at `path` lists `entries` again. `None` is no directory.
    async fn lists(&self, path: &Path, entries: Option<&Entries>) -> Result<bool, Failure> {
        let (_, listed) = self.runtime.list(path.to_path_buf()).await;
        let fresh = self.sorted(listed).await.1.map_err(|error| unreadable(path, &error))?;
        Ok(match (entries, &fresh) {
            (Some(old), Some(fresh)) => old.into_iter().eq(fresh),
            (old, fresh) => old.is_none() && fresh.is_none(),
        })
    }

    /// What the entry at `path`, whose new stat is `metadata`, shows of a change since `start`: `None` when it shows no
    /// change, `Some(true)` when its time comes at or after `start`, and `Some(false)` when only the bound of a time in
    /// whole seconds keeps it from showing none. An entry that came and went changed its directory, so a
    /// missing entry takes the time of the nearest directory that exists. An entry that holds what an edit of the run
    /// left there shows no change: the edit gave its time, and the run publishes no edit while a run goes on.
    async fn unsettled(
        &self,
        path: &Path,
        metadata: &io::Result<Metadata>,
        start: i64,
    ) -> Result<Option<bool>, Failure> {
        let Some((at, stat)) = self.runtime.nearest(path, metadata.as_ref().ok().copied()).await else {
            return Ok(None);
        };
        let changed = stat.changed();
        if before(changed, start) {
            return Ok(None);
        }
        Ok((!self.left(at, Some(&stat)).await?).then_some(changed >= start))
    }

    /// Whether the entry at `path`, whose new stat is `stat`, holds what an edit of the run left there
    /// ([`Engine::published`]): its stat after the edit, and the bytes of a file or the entries of a directory. A later
    /// write changes the stat, or in the tick of a coarse clock, at least the bytes or the entries.
    async fn left(&self, path: &Path, stat: Option<&Metadata>) -> Result<bool, Failure> {
        let tuple = stat.map(|stat| stat.tuple);
        match self.engine.left.get(path) {
            Some(Left::File(held, digest)) if *held == tuple => Ok(self.file_digest(path, stat).await? == *digest),
            Some(Left::Dir(held, entries)) if *held == tuple => self.lists(path, (**entries).as_ref()).await,
            _ => Ok(false),
        }
    }

    /// Adds to `ahead` each of `names` that this run's listing of `dir` holds as a directory. It records no
    /// dependency, so only the choice of what to read ahead may use it. A reader records its own through [`Cx::get`].
    pub fn dirs_ahead<'n>(
        &mut self,
        dir: &PathBuf,
        names: impl IntoIterator<Item = &'n str>,
        ahead: &mut Vec<PathBuf>,
    ) {
        let Some((Some(entries), _)) = self.engine.current::<DirEntries>(dir) else {
            return;
        };
        for name in names {
            if entries
                .into_iter()
                .any(|entry| entry.kind == EntryKind::Dir && entry.name == name)
            {
                ahead.push(dir.join(name));
            }
        }
    }

    /// Stamps and hashes what [`rt::Context::read`](crate::sys::rt::Context) found.
    /// Large files hash on the compute worker.
    pub(super) async fn hashed(&self, read: Read) -> FileRead {
        match read {
            Ok((metadata, Some(bytes))) => {
                let stamp = Some(Stamp::of(&metadata));
                let (digest, bytes) = self.compute(bytes.len(), move || (B3::of(&bytes), bytes)).await;
                (stamp, Ok(Some((digest, bytes))))
            }
            Ok((metadata, None)) => (Some(Stamp::of(&metadata)), Ok(None)),
            Err(error) if absent(&error) => (Some(Stamp::new(Observation::Absent)), Ok(None)),
            Err(error) => (None, Err(error)),
        }
    }

    /// Stamps and sorts what [`rt::Context::list`](crate::sys::rt::Context) found.
    /// Large directories sort on the compute worker.
    pub(super) async fn sorted(&self, listed: Listing) -> DirRead {
        match listed {
            Ok((metadata, Some(entries))) => {
                let stamp = Some(Stamp::of(&metadata));
                let bytes = entries.len().saturating_mul(size_of::<(u32, u32, EntryKind)>());
                let entries = self.compute(bytes, move || entries.sort()).await;
                (stamp, entries.map(Some))
            }
            Ok((metadata, None)) => (Some(Stamp::of(&metadata)), Ok(None)),
            Err(error) if absent(&error) => (Some(Stamp::new(Observation::Absent)), Ok(None)),
            Err(error) => (None, Err(error)),
        }
    }
}

/// The environment that `Env` inputs read.
#[derive(Clone, Debug, Default)]
pub struct Variables {
    /// Each variable whose name and value are valid UTF-8.
    pub vars: FastMap<String, String>,
    /// Each variable whose value is not valid UTF-8, with that value. [`Env`] refuses it, and [`EnvOs`] gives it.
    pub unreadable: Vec<(String, OsString)>,
    /// Each variable of Cargo that holds a token, with its value. Only the credentials of a
    /// registry read them. No `Env` input reads them, so no key, no state, and no child of a build or a test holds
    /// them.
    pub tokens: Vec<(String, String)>,
}

impl Variables {
    /// The environment of this process. A variable whose name is not valid UTF-8 is one that subrosa never reads. A token
    /// variable of Cargo goes to [`Variables::tokens`] alone, and one that is not valid UTF-8 goes nowhere.
    #[must_use]
    pub fn of_process() -> Self {
        let mut env = Self::default();
        for (name, value) in std::env::vars_os() {
            let Ok(name) = name.into_string() else {
                continue;
            };
            match value.into_string() {
                Ok(value) if credential::secret(&name) => env.tokens.push((name, value)),
                Ok(value) => drop(env.vars.insert(name, value)),
                Err(_) if credential::secret(&name) => {}
                Err(value) => env.unreadable.push((name, value)),
            }
        }
        env
    }

    /// A copy for an engine, with the name of each token variable and no token: only the credentials read one, so no engine
    /// holds one.
    #[must_use]
    pub fn without_tokens(&self) -> Self {
        Self {
            vars: self.vars.clone(),
            unreadable: self.unreadable.clone(),
            tokens: self
                .tokens
                .iter()
                .map(|(name, _)| (name.clone(), String::new()))
                .collect(),
        }
    }

    /// The exact value of the variable `name`, also one that is not valid UTF-8 ([`EnvOs`]). A variable of Cargo that
    /// holds a token reads as unset.
    pub(crate) fn exact(&self, name: &str) -> Option<OsString> {
        let text = || var(&self.vars, name).map(OsString::from);
        self.refused(name).map(OsStr::to_owned).or_else(text)
    }

    /// The value of the variable `name` when it is not valid UTF-8, so that [`Env`] refuses the variable. Its exact name
    /// comes before a text value. Windows compares names without case. There, another spelling counts when no text
    /// value has the name, and lexical order breaks ties.
    fn refused(&self, name: &str) -> Option<&OsStr> {
        let exact = (self.unreadable.iter()).find(|(other, _)| other == name);
        let other = || {
            (self.unreadable.iter())
                .filter(|(other, _)| crate::sys::process::same_variable(other, name))
                .min_by(|(a, _), (b, _)| a.cmp(b))
        };
        let spelled = || (cfg!(windows) && var(&self.vars, name).is_none()).then(other).flatten();
        exact.or_else(spelled).map(|(_, value)| value.as_os_str())
    }
}

impl From<FastMap<String, String>> for Variables {
    fn from(vars: FastMap<String, String>) -> Self {
        Self {
            vars,
            ..Self::default()
        }
    }
}

impl Cx<'_> {
    /// The variables of the shell, with no input. A caller that lets a value reach a result reads its [`Shell`] too.
    pub(crate) fn environment(&self) -> &Variables {
        &self.engine.env
    }
}

/// An environment variable's value, from the environment the engine was
/// given. SR0016 when its value is not valid UTF-8.
#[derive(Debug)]
pub struct Env;

impl Query for Env {
    const NAME: &'static str = "Env";
    const INPUT: bool = true;
    type Key = String;
    type Value = Option<String>;

    async fn compute(cx: &mut Cx<'_>, name: &String) -> Result<Option<String>, Failure> {
        let env = &cx.engine.env;
        match env.refused(name) {
            Some(_) => Err(not_utf8(name)),
            None => Ok(var(&env.vars, name).cloned()),
        }
    }
}

/// The exact value of a variable in the environment of the engine, also a value that is not valid UTF-8, which [`Env`]
/// refuses. Each action gets such a value, and an observed set keys it. A variable of Cargo that
/// holds a token reads as unset here: only [`Variables::tokens`] holds it.
#[derive(Debug)]
pub struct EnvOs;

impl Query for EnvOs {
    const NAME: &'static str = "EnvOs";
    const INPUT: bool = true;
    type Key = String;
    type Value = Option<OsString>;

    async fn compute(cx: &mut Cx<'_>, name: &String) -> Result<Option<OsString>, Failure> {
        Ok(cx.engine.env.exact(name))
    }
}

/// The digest of the exact value of a shell variable that the code of a build asks for by its name. The value can be a
/// secret, so no saved state holds it: `Cx::environment` gives it to the process that asks.
#[derive(Debug)]
pub struct Shell;

impl Query for Shell {
    const NAME: &'static str = "Shell";
    const INPUT: bool = true;
    type Key = String;
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, name: &String) -> Result<Option<B3>, Failure> {
        Ok(cx.environment().exact(name).as_deref().map(crate::store::variable))
    }
}

/// The names of the variables of the environment of the engine that start with the key, sorted, also of each one whose
/// value is not valid UTF-8. The walk of an import reads each such name that Cargo reads.
#[derive(Debug)]
pub struct EnvNames;

impl Query for EnvNames {
    const NAME: &'static str = "EnvNames";
    const INPUT: bool = true;
    type Key = String;
    type Value = Vec<String>;

    async fn compute(cx: &mut Cx<'_>, prefix: &String) -> Result<Vec<String>, Failure> {
        let env = &cx.engine.env;
        let mut names: Vec<String> = (env.vars.keys().chain(env.unreadable.iter().map(|(name, _)| name)))
            .filter(|name| name.starts_with(prefix.as_str()))
            .cloned()
            .collect();
        names.sort_unstable();
        names.dedup();
        Ok(names)
    }
}

pub(crate) const USER_HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// The home of a tool such as Cargo or rustup, as the tool finds it, keyed by its variable and its directory in the
/// home of the user: the value of the variable, else that directory in the home of the user. An empty value reads as
/// unset. `None` when neither is set.
#[derive(Debug)]
pub struct Home;

impl Query for Home {
    const NAME: &'static str = "Home";
    type Key = (String, String);
    type Value = Option<PathBuf>;

    async fn compute(cx: &mut Cx<'_>, (name, dir): &(String, String)) -> Result<Option<PathBuf>, Failure> {
        let own = (*cx.get::<EnvOs>(name).await?).clone();
        let user = (*cx.get::<EnvOs>(&USER_HOME.to_owned()).await?).clone();
        Ok(home((own, user), dir))
    }
}

/// The home of a tool from the values of its variable, `own`, and of [`USER_HOME`], `user`: `own`, else `dir` in
/// `user`. An empty value reads as unset. `None` when neither is set.
pub(crate) fn home((own, user): (Option<OsString>, Option<OsString>), dir: &str) -> Option<PathBuf> {
    let set = |value: Option<OsString>| value.filter(|value| !value.is_empty()).map(PathBuf::from);
    set(own).or_else(|| set(user).map(|user| user.join(dir)))
}

/// SR0016: the value of the variable `name` is not valid UTF-8.
pub(crate) fn not_utf8(name: &str) -> Failure {
    vec![
        Diagnostic::error("SR0016", format!("the value of `{name}` is not valid UTF-8"))
            .help(format!("set `{name}` to UTF-8 text, or unset it")),
    ]
}

/// The value of the variable `name` in `env`. Windows compares names without case, so `Path` is `PATH`. When
/// environment names differ only by case, an exact spelling wins. Otherwise, lexical order breaks ties. Hash-map
/// order never decides.
pub(crate) fn var<'e>(env: &'e FastMap<String, String>, name: &str) -> Option<&'e String> {
    if cfg!(windows) && !env.contains_key(name) {
        return (env.iter())
            .filter(|(key, _)| crate::sys::process::same_variable(key, name))
            .min_by(|(a, _), (b, _)| a.cmp(b))
            .map(|(_, value)| value);
    }
    env.get(name)
}

/// The real path of an entry: absolute, with each symlink resolved, as rustc resolves its own path to find its
/// sysroot. `None` when nothing is there.
#[derive(Debug)]
pub struct RealPath;

impl Query for RealPath {
    const NAME: &'static str = "RealPath";
    const INPUT: bool = true;
    const VERIFY_VALUE: bool = true;
    type Key = PathBuf;
    type Value = Option<PathBuf>;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<Option<PathBuf>, Failure> {
        match cx.runtime.real_path(path.clone()).await {
            Ok(real) => Ok(Some(real)),
            Err(error) if absent(&error) => Ok(None),
            Err(error) => Err(unreadable(path, &error)),
        }
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        Some(path)
    }
}

/// The kind of the entry at a path, after following symlinks: a file (0), a directory (1), another entry (2), or a
/// path that the host does not let subrosa reach (`DENIED`). `None` when nothing is there. A run that only examined a
/// path keys its kind, so a change of its bytes changes nothing that reads it. A lookup that failed keys
/// the class of its failure, which the stat gives again at the next build: no entry, or no access.
#[derive(Debug)]
pub struct PathKind;

impl Query for PathKind {
    const NAME: &'static str = "PathKind";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = Option<u32>;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<Option<u32>, Failure> {
        let found = cx
            .looked(path, |metadata| Stamp::new(Observation::Kind(metadata.kind)))
            .await?;
        Ok(found.map(|metadata| metadata.map_or(DENIED, |metadata| kind_value(metadata.kind))))
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        Some(path)
    }
}

/// When the content of the file at a path changed last, in nanoseconds since the Unix epoch. `None` when no file is
/// there.
#[derive(Debug)]
pub struct Modified;

impl Query for Modified {
    const NAME: &'static str = "Modified";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = Option<i64>;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<Option<i64>, Failure> {
        let found = cx.stat(path).await?.filter(|found| found.kind == EntryKind::File);
        Ok(found.map(|found| found.tuple.3))
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        Some(path)
    }
}

/// The kind of `entry` of the directory at `dir`, after following links. The target of a link is an input of its own.
pub(crate) async fn followed(r: &mut impl Reads, dir: &Path, entry: Entry<'_>) -> Result<EntryKind, Failure> {
    if entry.kind != EntryKind::Other {
        return Ok(entry.kind);
    }
    let target = *r.get::<PathKind>(&dir.join(entry.name)).await?;
    let mut known = [EntryKind::File, EntryKind::Dir].into_iter();
    Ok(known
        .find(|&kind| target == Some(kind_value(kind)))
        .unwrap_or(EntryKind::Other))
}

/// Whether the directory at `dir`, with the listing `entries`, holds `name` of `kind`, after following links.
pub(crate) async fn has_entry(
    r: &mut impl Reads,
    (dir, entries): (&Path, &Option<Entries>),
    name: &str,
    kind: EntryKind,
) -> Result<bool, Failure> {
    match entries.iter().flatten().find(|entry| entry.name == name) {
        Some(entry) => Ok(followed(r, dir, entry).await? == kind),
        None => Ok(false),
    }
}

/// The exact native result of a file metadata call. The ordinary file stamp omits several returned fields.
/// Verification repeats the call of each such input ahead, in batches on the file workers. `compute` takes a reply that
/// differs.
#[derive(Debug)]
pub struct NativeMetadata;

/// The saved workspace of a private candidate. A draft also names its real private root and its edited path below that root.
#[derive(Debug)]
pub(crate) struct Candidate {
    pub(crate) saved: PathBuf,
    /// Each path below the workspace whose file the candidate changes, adds, or removes.
    pub(crate) edits: Vec<PathBuf>,
    /// The workspace ID of `saved`, for the check of a rename. That check runs what the next save runs, and shares its
    /// results. So it can start build-time code on each host that keeps the contents of the saved files (owner,
    /// 2026-12-22).
    pub(crate) rename: Option<String>,
    pub(crate) document: Option<(PathBuf, PathBuf)>,
    /// The saved document at capture. A new document has no saved identity.
    pub(crate) original: Option<(crate::format::trace::Identity, i64)>,
    /// The first saved file of the copy that has another name ([`fs::DraftSources::linked`]).
    pub(crate) linked: Option<PathBuf>,
    #[cfg(windows)]
    pub(crate) sources: fs::DraftSources,
}

impl Candidate {
    /// Captures the saved document. An absent document can enter the private revision. `sources` is what the copy
    /// of the workspace captured.
    pub(crate) fn editor(
        saved: PathBuf,
        private: &Path,
        relative: &Path,
        mut sources: fs::DraftSources,
    ) -> io::Result<Self> {
        let original = Self::capture(&saved.join(relative))?;
        Ok(Self {
            saved,
            edits: vec![relative.to_owned()],
            rename: None,
            document: Some((private.to_owned(), relative.to_owned())),
            original,
            linked: sources.linked.take(),
            #[cfg(windows)]
            sources,
        })
    }

    /// SR5038 when a saved file has another name. A host protects a saved file by its path, so a process can write
    /// the file through that name. A draft with such a file starts no native test and no build-time code of its
    /// user. The copy does not read `.git`, `target/`, or the store.
    pub(crate) fn other_name(&self) -> Option<Diagnostic> {
        let path = self.linked.as_ref()?;
        let message = format!(
            "the draft cannot protect the saved file `{}`, which has another name",
            path.display()
        );
        Some(
            Diagnostic::error("SR5038", message)
                .help("remove the other name of the file, or check the saved workspace"),
        )
    }

    fn capture(path: &Path) -> io::Result<Option<(crate::format::trace::Identity, i64)>> {
        match fs::document(path, true) {
            Ok(original) => Ok(Some(original)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The document whose bytes a traced process must never read through another name.
    pub(crate) fn source_identity(&self) -> Option<crate::format::trace::Identity> {
        self.original.map(|(id, _)| id)
    }

    /// Selects an unchanged crate root that the workspace copy captured by its saved and private file IDs.
    #[cfg(windows)]
    pub(crate) fn project(&self, path: &Path) -> Option<Arc<process::DraftSource>> {
        let (private, document) = self.document.as_ref()?;
        let relative = path.strip_prefix(private).ok()?;
        let source = self.sources.get(relative)?;
        if relative == document || self.source_identity() == Some(source.saved) {
            return None;
        }
        process::DraftSource::new(&self.saved, path, relative, source)
    }

    /// Checks the original name before the editor releases the verdict, including when the editor creates a new file.
    pub(crate) fn saved_changed(&self) -> bool {
        self.document
            .as_ref()
            .is_some_and(|(_, relative)| Self::capture(&self.saved.join(relative)).ok() != Some(self.original))
    }

    /// A private copy can stay unchanged after a save in another editor.
    /// Compare the inputs of this revision with their saved values before delivery, including failed lookups.
    /// The saved queries share the engine's stamps. A digest checks file contents without retaining a second copy.
    /// Only the discovery query `Q` can accept a different listing when its result stays the same.
    pub(crate) async fn check_inputs<Q: Query>(
        &self,
        engine: &mut Engine,
        runtime: &rt::Context,
        unchanged: impl AsyncFn(&Self, &mut Engine, &rt::Context, Q::Key) -> Result<bool, Failure>,
    ) -> Result<(), Failure> {
        let Some((private, document)) = &self.document else {
            return Ok(());
        };
        // Check specific files before their directories. A missing include can change both.
        let mut listings = runtime.graph().empty();
        // Bound the walk before adding saved inputs. Each reader checks its own private revision, even on reuse.
        for id in NodeId::range(engine.nodes()) {
            let record = &engine.records[id];
            if record.verified_at != engine.revision || !record.stamped() {
                continue;
            }
            let Some(path) = engine.path_of(record) else {
                continue;
            };
            let Ok(relative) = path.strip_prefix(private) else {
                continue;
            };
            let kind = engine.kinds[usize::from(record.kind)].name;
            if (kind != DirEntries::NAME && document.starts_with(relative)) || engine.own(&path) {
                continue;
            }
            let saved = self.saved.join(relative);
            let source = match kind {
                FileDigest::NAME | Digest::NAME => engine.node::<Digest>(runtime, &saved)?,
                PathKind::NAME => engine.node::<PathKind>(runtime, &saved)?,
                DirEntries::NAME => engine.node::<DirEntries>(runtime, &saved)?,
                Rights::NAME => engine.node::<Rights>(runtime, &saved)?,
                Executable::NAME => engine.node::<Executable>(runtime, &saved)?,
                _ => continue,
            };
            engine.verify(runtime, source, None).await?;
            if engine.fingerprint_of(runtime, id).await == engine.fingerprint_of(runtime, source).await {
                continue;
            }
            if kind == DirEntries::NAME {
                // A new document can add its name and parent directories. The copy omits the target and store.
                // Compare the remaining names and kinds, including siblings of the document.
                let added = document.strip_prefix(relative).ok().and_then(|tail| tail.iter().next());
                let added = added.filter(|_| self.original.is_none());
                let copy = engine.get::<DirEntries>(runtime, &path).await?;
                let current = engine.get::<DirEntries>(runtime, &saved).await?;
                let visible = |entry: &Entry<'_>| {
                    Some(entry.name) != added
                        && !(saved == self.saved && entry.name == "target")
                        && !engine
                            .ownership()
                            .0
                            .iter()
                            .any(|dir| dir.parent() == Some(&saved) && dir.file_name() == Some(entry.name))
                };
                // The copy of a link to a file is a file on Windows.
                let shown = |entry: Entry<'_>| (entry.name.to_owned(), entry.kind == EntryKind::Dir);
                let same = match (&*copy, &*current, added) {
                    (Some(before), Some(now), _) => {
                        (before.into_iter().filter(visible).map(shown)).eq(now.into_iter().filter(visible).map(shown))
                    }
                    (Some(before), None, Some(name)) => before.into_iter().map(|entry| entry.name).eq([name]),
                    _ => false,
                };
                if !same {
                    rt::Charge::grow(&mut listings, 1).map_err(resource)?;
                    listings.push((id, false));
                }
                continue;
            }
            return Err(vec![stale(&saved, Some(&self.saved))]);
        }
        if listings.is_empty() {
            return Ok(());
        }
        self.check_listings::<Q>(engine, runtime, private, &mut listings, unchanged)
            .await
    }

    /// Check each changed listing against all its readers in this revision, including failed actions.
    /// Only discovery can use the same targets and skipped names from a different listing.
    async fn check_listings<Q: Query>(
        &self,
        engine: &mut Engine,
        runtime: &rt::Context,
        private: &Path,
        listings: &mut [(NodeId, bool)],
        unchanged: impl AsyncFn(&Self, &mut Engine, &rt::Context, Q::Key) -> Result<bool, Failure>,
    ) -> Result<(), Failure> {
        let changed = |engine: &Engine, id| {
            let path = engine
                .path_of(&engine.records[id])
                .expect("a listing watches its directory");
            vec![stale(&path, Some(private))]
        };
        for reader in NodeId::range(engine.nodes()) {
            super::cooperate(&mut engine.turn).await;
            let record = &engine.records[reader];
            if record.verified_at != engine.revision {
                continue;
            }
            // The input walk gives listings in node order. Check each reader once, even for several changes.
            let mut affected = None;
            for input in &engine.deps[record.deps.range()] {
                if let Ok(at) = listings.binary_search_by_key(input, |entry| entry.0) {
                    listings[at].1 = true;
                    affected = Some(*input);
                }
            }
            let Some(id) = affected else { continue };
            if engine.kinds[usize::from(record.kind)].name == Q::NAME
                && record.valued()
                && let Some(key) = super::decode_key::<Q>(engine.keys.resolve(record.key))
                && unchanged(self, engine, runtime, key).await?
            {
                continue;
            }
            return Err(changed(engine, id));
        }
        // A listing without a recorded reader has no proof that its new entries are irrelevant.
        if let Some(&(id, _)) = listings.iter().find(|(_, read)| !read) {
            return Err(changed(engine, id));
        }
        Ok(())
    }

    /// Reports a read of a saved path that the candidate changes, or of an alias of the saved document. Each other saved
    /// path, such as a file of the linked `.git`, gives the bytes of its copy. A native no-follow call examines the link
    /// itself.
    pub(crate) fn alias(&self, private: &Path, name: &OsStr, look: crate::store::Look) -> Option<Diagnostic> {
        let path = private.join(name);
        self.saved_alias(&path, look).then(|| {
            Diagnostic::error(
                "SR5038",
                format!("the candidate read `{}` outside its private view", path.display()),
            )
            .help("use a path relative to the project or check the saved workspace")
        })
    }

    fn saved_alias(&self, path: &Path, look: crate::store::Look) -> bool {
        use crate::{format::trace::Call, store::Look};
        if matches!(look, Look::Search | Look::Served | Look::Answer | Look::Sdk) {
            return false;
        }
        // The last part of the path of an attribute is its name.
        let path = match look {
            Look::Metadata(call) if call.attribute() => path.parent().unwrap_or(path),
            _ => path,
        };
        let lists = match look {
            Look::Tree | Look::Entries => true,
            Look::Metadata(call) => call == Call::Listing || call.directory_page(),
            _ => false,
        };
        let saved = |path: &Path| {
            path.strip_prefix(&self.saved)
                .is_ok_and(|below| (self.edits.iter()).any(|edit| edit == below || lists && edit.starts_with(below)))
        };
        if saved(&fs::normal(path)) {
            return true;
        }
        let follow = !matches!(
            look,
            Look::Metadata(Call::Lstat | Call::Lstatx | Call::Reparse | Call::Link | Call::LinkAttribute)
        );
        let resolved = match (follow, path.parent(), path.file_name()) {
            (false, Some(parent), Some(file)) => fs::real(parent).map(|dir| dir.join(file)),
            _ => fs::real(path),
        };
        resolved.is_ok_and(|named| saved(&named))
            || self
                .source_identity()
                .is_some_and(|document| fs::document(path, follow).is_ok_and(|(id, _)| id == document))
    }

    fn unchanged(&self, path: &Path) -> Option<PathBuf> {
        let (private, document) = self.document.as_ref()?;
        let relative = path.strip_prefix(private).ok()?;
        // Only an attribute of the document has a path below it.
        (!document.starts_with(relative) && !relative.starts_with(document)).then(|| self.saved.join(relative))
    }

    /// Gives a saved input that the process read directly or whose native reply the private file cannot reproduce.
    pub(crate) fn mismatch(
        &self,
        path: &Path,
        call: crate::format::trace::Call,
        digest: Option<B3>,
    ) -> Option<PathBuf> {
        self.document.as_ref()?;
        if self.saved_alias(path, crate::store::Look::Metadata(call)) {
            return Some(path.to_path_buf());
        }
        let saved = self.unchanged(path)?;
        (digest.is_none() || fs::observed(&saved, call) != digest).then_some(saved)
    }
}

pub(super) type NativeReply = (<NativeMetadata as Query>::Key, Option<B3>);

/// The native replies for one read of an ordered path set. Dropping the batch releases unused replies and their capacity.
#[derive(Debug)]
pub(crate) struct NativeBatch {
    replies: Peekable<IntoIter<(usize, NativeReply)>>,
    _space: rt::Reservation,
}

impl NativeBatch {
    /// Queue only unread inputs. Without graph capacity, each reader performs its own lookup.
    pub(crate) async fn read(
        cx: &mut Cx<'_>,
        lookups: impl Iterator<Item = (usize, <NativeMetadata as Query>::Key)>,
    ) -> Option<Self> {
        let mut unread = lookups
            .take(rt::STAT_INPUT_BATCH)
            .filter(|(_, key)| cx.engine.unread::<NativeMetadata>(key))
            .peekable();
        unread.peek()?;
        let mut keys = cx.runtime.graph().empty();
        let mut space = cx.runtime.graph().reserve(0).ok()?;
        // Only unread paths need space. Admit the whole batch before any lookup so a refusal repeats no work.
        for (at, key) in unread {
            let bytes = key.0.capacity().checked_add(3 * size_of::<(usize, NativeReply)>())?;
            space.grow(bytes).ok()?;
            rt::Charge::grow(&mut keys, 1).ok()?;
            keys.push((at, key));
        }
        let replies = cx
            .runtime
            .start_lookups("native", &mut keys.into_iter(), |(at, (path, call))| {
                let reply = fs::observed(&path, call);
                (at, ((path, call), reply))
            })
            .await;
        Some(Self {
            replies: replies.finish().await.into_iter().peekable(),
            _space: space,
        })
    }

    /// Take the reply at this position as the caller reads the set in order.
    pub(crate) fn take(&mut self, position: usize) -> Option<NativeReply> {
        self.replies.next_if(|(at, _)| *at == position).map(|(_, reply)| reply)
    }
}

impl NativeMetadata {
    /// Takes a validated native result into an unread input. An input already read keeps the value of this revision.
    pub(crate) async fn observed(
        cx: &mut Cx<'_>,
        key: (PathBuf, crate::format::trace::Call),
        captured: Option<Option<B3>>,
    ) -> Result<Option<B3>, Failure> {
        if let Some(value) = captured
            && cx.engine.unread::<Self>(&key)
        {
            let since = cx.mark();
            let reply = Self::in_view(cx, &key, value).await?;
            cx.remember::<Self>(&key, reply, since).await?;
            return Ok(reply);
        }
        let id = cx.dependency::<Self>(&key)?;
        cx.engine.verify(cx.runtime, id, Some(&key)).await?;
        if let Some(reply) = cx.engine.native_value(id) {
            return Ok(reply);
        }
        Ok(*cx.engine.fetch::<Self>(cx.runtime, id, &key).await?)
    }

    /// An unchanged file's saved reply is an input of the draft. A mismatch cannot match a retained native reply.
    async fn in_view(
        cx: &mut Cx<'_>,
        (path, call): &(PathBuf, crate::format::trace::Call),
        reply: Option<B3>,
    ) -> Result<Option<B3>, Failure> {
        if let Some(saved) = cx.engine.candidate.as_ref().and_then(|view| view.unchanged(path))
            && *cx.get::<Self>(&(saved, *call)).await? != reply
        {
            return Ok(None);
        }
        Ok(reply)
    }
}

impl Query for NativeMetadata {
    const NAME: &'static str = "NativeMetadata";
    const INPUT: bool = true;
    const VERIFY_VALUE: bool = true;
    type Key = (PathBuf, crate::format::trace::Call);
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, key: &Self::Key) -> Result<Option<B3>, Failure> {
        let reply = match cx.native_ahead() {
            Some(reply) => reply,
            None => {
                let (path, call) = key.clone();
                cx.runtime.blocking(0, move || fs::observed(&path, call)).await
            }
        };
        Self::in_view(cx, key, reply).await
    }

    fn watched((path, _): Self::Key) -> Option<PathBuf> {
        Some(path)
    }
}

/// The digest of the entries that a Windows directory query returns: the directory and the search name of the path of
/// its key ([`crate::format::trace::Call::Listing`]). Its stamp is the stat of the directory, taken before the query.
/// So a later run stats the directory, and repeats the query only when the directory moved. An entry that came and went
/// gives the same digest, and each result that the digest keys stands.
#[derive(Debug)]
pub struct Queried;

impl Query for Queried {
    const NAME: &'static str = "Queried";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<Option<B3>, Failure> {
        if let Some(dir) = path.parent() {
            cx.stat(dir).await?;
        }
        let path = path.clone();
        Ok((cx.runtime)
            .blocking(0, move || fs::observed(&path, crate::format::trace::Call::Listing))
            .await)
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        path.parent().map(Path::to_path_buf)
    }
}

/// The kind, the mode, and the change time of the entry at a path, after following symlinks, as one digest. A run keys
/// it for a path whose own rights refused a process. A change of those rights (`chmod`, `chown`,
/// or an ACL) moves the change time ([`Metadata::changed`]), and a `chmod` changes the mode. So the stamp of the path
/// shows each change of its rights. A path that the host does not let subrosa reach has the kind `DENIED` alone.
/// `None` when nothing is there.
#[derive(Debug)]
pub struct Rights;

/// The digest of the rights of a path ([`Rights`]) with the metadata `metadata`, or of a path that the host does not
/// let subrosa reach.
pub(crate) fn rights(metadata: Option<&Metadata>) -> B3 {
    let mut e = Encoder::new(Domain::Fingerprint);
    match metadata {
        Some(metadata) => {
            e.u32(kind_value(metadata.kind));
            e.u32(metadata.tuple.5);
            e.i64(metadata.changed());
        }
        None => e.u32(DENIED),
    }
    e.finish()
}

impl Query for Rights {
    const NAME: &'static str = "Rights";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<Option<B3>, Failure> {
        let found = cx.looked(path, Stamp::of).await?;
        Ok(found.map(|metadata| rights(metadata.as_ref())))
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        Some(path)
    }
}

/// Whether the file at a path is one that its owner can execute: the bit 0o100 of its mode on Unix, and no file on
/// Windows. `false` when nothing is there, and for each other kind of entry. Its stamp holds the mode.
#[derive(Debug)]
pub struct Executable;

impl Query for Executable {
    const NAME: &'static str = "Executable";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = bool;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<bool, Failure> {
        let metadata = cx.stat(path).await?;
        Ok(cfg!(unix)
            && metadata.is_some_and(|metadata| metadata.kind == EntryKind::File && metadata.tuple.5 & 0o100 != 0))
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        Some(path)
    }
}

/// The value of [`PathKind`] for a path that the host does not let subrosa reach: a parent gives no search right, or
/// Windows denies the attributes.
pub(crate) const DENIED: u32 = 3;

pub(crate) const fn kind_value(kind: EntryKind) -> u32 {
    match kind {
        EntryKind::File => 0,
        EntryKind::Dir => 1,
        EntryKind::Other => 2,
    }
}

/// The content digest of a file. Reuse a verified source digest or stream the file without keeping its bytes.
/// Return `None` when the path does not exist or does not name a file.
#[derive(Debug)]
pub struct Digest;

impl Query for Digest {
    const NAME: &'static str = "Digest";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<Option<B3>, Failure> {
        let metadata = cx.stat(path).await?;
        cx.input_digest(path, metadata.as_ref()).await
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        Some(path)
    }
}

/// The stat of a file that a writer replaces whole, with the boot of the host, as one digest. Such a file is a final
/// artifact or a lock of subrosa outside the store, or the index of git. Each run takes the
/// stat again and reads no byte. A trusted stamp of a file just written is racy, so the next run would read the file
/// and save the state again. Its stamp shows only when the file changed, for [`Engine::late`]. A crash can lose bytes of the
/// file and keep its stat, so a new boot gives a new value. `None` when nothing is there.
/// For a directory, include each member's stat so a nested edit invalidates the whole product.
#[derive(Debug)]
pub struct Written<const DIRECTORY: bool = false>;

impl<const DIRECTORY: bool> Query for Written<DIRECTORY> {
    const NAME: &'static str = if DIRECTORY { "WrittenDirectory" } else { "Written" };
    const INPUT: bool = true;
    const VERIFY_VALUE: bool = true;
    type Key = PathBuf;
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, path: &PathBuf) -> Result<Option<B3>, Failure> {
        let Some(metadata) = cx.stat(path).await? else {
            return Ok(None);
        };
        if DIRECTORY && metadata.kind != EntryKind::Dir {
            return Ok(None);
        }
        let (dev, ino, size, modified, changed, mode) = metadata.tuple;
        let mut e = Encoder::new(Domain::Fingerprint);
        e.str(crate::sys::fs::boot().unwrap_or_default());
        for value in [dev, ino, size] {
            e.u64(value);
        }
        e.i64(modified);
        e.i64(changed);
        e.u32(mode);
        if DIRECTORY {
            // A nested write can leave every ancestor's stat unchanged.
            let directory = path.clone();
            let stamp = cx.runtime().blocking(0, move || fs::stamp(&directory)).await;
            e.digest(&stamp.map_err(|error| unreadable(path, &error))?);
        }
        Ok(Some(e.finish()))
    }

    fn watched(path: PathBuf) -> Option<PathBuf> {
        Some(path)
    }
}

/// Whether a file in the store changed after subrosa sealed its output directory: its stat is not the one that it kept
/// from the seal of its key. A write through a hard link in `target/` can change a stored final file. Each run takes
/// the stat again and reads no byte. A missing file changed.
#[derive(Debug)]
pub struct Rewritten;

impl Query for Rewritten {
    const NAME: &'static str = "Rewritten";
    const INPUT: bool = true;
    const VERIFY_VALUE: bool = true;
    type Key = (PathBuf, crate::sys::fs::Stat);
    type Value = bool;

    async fn compute(cx: &mut Cx<'_>, (path, sealed): &Self::Key) -> Result<bool, Failure> {
        Ok(cx.stat(path).await?.is_none_or(|file| file.stat() != fs::even(*sealed)))
    }

    fn watched((path, _): Self::Key) -> Option<PathBuf> {
        Some(path)
    }
}

/// An input of an action that changed while the action ran, by its path. Its value is the time of
/// the run, and it has no stamp, so each run computes it again. An outcome that reads it thus holds only in its run.
#[derive(Debug)]
pub struct Drift;

impl Query for Drift {
    const NAME: &'static str = "Drift";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = i64;

    async fn compute(_: &mut Cx<'_>, _: &PathBuf) -> Result<i64, Failure> {
        Ok(now())
    }
}

/// The entries of a source directory that its [`Tree`] holds: each one but a dot-prefixed name and, at the top, `target`.
/// `None` below the top when `entries` hold a `subrosa.toml` or a `Cargo.toml`, because such a directory is another
/// package.
pub(crate) fn sources(entries: &Entries, top: bool) -> Option<impl Iterator<Item = Entry<'_>>> {
    let manifest = |entry: Entry<'_>| {
        entry.kind != EntryKind::Dir && [crate::MANIFEST, "Cargo.toml"].map(OsStr::new).contains(&entry.name)
    };
    if !top && entries.into_iter().any(manifest) {
        return None;
    }
    let kept =
        move |entry: &Entry<'_>| !entry.name.as_encoded_bytes().starts_with(b".") && !(top && entry.name == "target");
    Some(entries.into_iter().filter(kept))
}

/// A source directory digest. Includes each entry that `sources` keeps, by name, each file's
/// content digest, and each directory's tree digest. The key is the directory, and whether it is the top. `None` when
/// it is not a directory, or is another package.
#[derive(Debug)]
pub struct Tree;

impl Query for Tree {
    const NAME: &'static str = "Tree";
    type Key = (PathBuf, bool);
    type Value = Option<B3>;

    async fn compute(cx: &mut Cx<'_>, (dir, top): &(PathBuf, bool)) -> Result<Option<B3>, Failure> {
        let entries = cx.get::<DirEntries>(dir).await?;
        let Some(sources) = (*entries).as_ref().and_then(|entries| sources(entries, *top)) else {
            return Ok(None);
        };
        let mut e = Encoder::new(Domain::Sources);
        for entry in sources {
            let path = dir.join(entry.name);
            let (tag, digest) = match followed(cx, dir, entry).await? {
                EntryKind::Dir => (1, *cx.get::<Self>(&(path, false)).await?),
                _ => (0, *cx.get::<Digest>(&path).await?),
            };
            if let Some(digest) = digest {
                e.bytes(&native::bytes(entry.name));
                e.tag(tag);
                e.digest(&digest);
            }
        }
        Ok(Some(e.finish()))
    }
}

/// The most standard output that a probe keeps.
const PROBE_OUTPUT: u64 = 1024 * 1024;
/// How long a probe may run.
const PROBE_DEADLINE: Duration = Duration::from_secs(30);

/// The standard output of a program, run with these arguments. The program runs in its own directory
/// with an empty environment, also on Windows. Its output thus depends only on the program and arguments. The stored
/// note serves each workspace while the program's stat stays equal. A probe of
/// `/usr/bin/env` runs another program, which the stat does not cover, so it has no note.
#[derive(Debug)]
pub struct Probe;

impl Query for Probe {
    const NAME: &'static str = "Probe";
    const INPUT: bool = true;
    type Key = (PathBuf, Vec<OsString>);
    type Value = String;

    async fn compute(cx: &mut Cx<'_>, key: &(PathBuf, Vec<OsString>)) -> Result<String, Failure> {
        let (program, args) = key;
        // The note of a probe in the store stands in for its run.
        let noted = (cx.stat(program).await?)
            .zip(cx.engine.shared.as_ref())
            .filter(|_| program != Path::new("/usr/bin/env"))
            .map(|(metadata, store)| (store.clone(), metadata.tuple));
        probe(cx.runtime, program, args, noted).await
    }

    fn watched((program, _): (PathBuf, Vec<OsString>)) -> Option<PathBuf> {
        Some(program)
    }
}

/// The standard output of `program`, run with `args` in its directory and an empty environment. With `noted`, the
/// root of a store and the stat of the program, reuses the note in that store for equal program, arguments, and stat.
/// A run that succeeds is noted there. SR2002 when the program fails. A command that finds no note claims the probe.
/// So when commands start at once, one of them runs it, and each other one reads its note.
pub(crate) async fn probe(
    runtime: &rt::Context,
    program: &Path,
    args: &[OsString],
    noted: Option<(PathBuf, Tuple)>,
) -> Result<String, Failure> {
    let mut claim = None;
    if let Some((store, tuple)) = &noted {
        let read = || {
            let (notes, program, args, tuple) = (
                store.join(fs::PROBE_NOTES),
                program.to_path_buf(),
                args.to_vec(),
                *tuple,
            );
            runtime.blocking(0, move || fs::probed(&notes, &program, &args, tuple))
        };
        if let Some(output) = read().await {
            return Ok(output);
        }
        claim = probing(runtime, store, (program, args)).await;
        if let Some(output) = read().await {
            return Ok(output);
        }
    }
    let noted = noted.map(|(store, tuple)| (store.join(fs::PROBE_NOTES), tuple));
    let taken = nanos(std::time::SystemTime::now());
    let failed = |reason: String| {
        let probe = format!("{} {}", program.display(), args.join(OsStr::new(" ")).display());
        vec![Diagnostic::error("SR2002", format!("cannot probe `{probe}`: {reason}"))]
    };
    let token = runtime
        .tokens()
        .acquire()
        .await
        .map_err(|error| failed(error.to_string()))?;
    // Under the tracer of an outer run, the probe runs under a trace of its own (`exec::probing`). A probe that gets no
    // token leaves no directory of that trace.
    let traced = crate::exec::probing(runtime.buffers());
    let dir = program.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut spec = ProcessSpec {
        deadline: Some(PROBE_DEADLINE),
        ..ProcessSpec::new(program.to_path_buf(), args.to_vec(), Vec::new(), dir)
    };
    if let Some(probe) = &traced {
        probe.configure(&mut spec);
    }
    let result = process::run(runtime, &spec, &token, future::pending(), |_| {}).await;
    if let Some(traced) = traced {
        runtime.read_trace(move || traced.give()).await;
    }
    let result = result.map_err(|error| failed(error.to_string()))?;
    let reason = match result.status {
        Status::Exited(0) if result.stdout.bytes() > PROBE_OUTPUT => {
            format!("it wrote more than {PROBE_OUTPUT} bytes")
        }
        Status::Exited(0) => {
            let mut output = String::new();
            match result
                .stdout
                .reader()
                .and_then(|mut reader| reader.read_to_string(&mut output))
            {
                Ok(_) => {
                    if let Some((notes, tuple)) = noted {
                        let (program, args) = (program.to_path_buf(), args.to_vec());
                        output = runtime
                            .blocking(output.len(), move || {
                                fs::note_probe(&notes, (&program, &args), tuple, taken, &output);
                                output
                            })
                            .await;
                    }
                    // Each command that waits for the claim reads the note from here.
                    drop(claim);
                    return Ok(output);
                }
                Err(error) => format!("its output is not readable text: {error}"),
            }
        }
        status => status.ended(Some(PROBE_DEADLINE)),
    };
    // The first line of standard error says why, as rustc reports.
    let mut error = Vec::new();
    let read = result
        .stderr
        .reader()
        .and_then(|reader| reader.take(4096).read_to_end(&mut error));
    match String::from_utf8_lossy(&error).lines().next() {
        Some(cause) if read.is_ok() => Err(failed(format!("{reason}: {cause}"))),
        _ => Err(failed(reason)),
    }
}

/// Claims the probe of `program` with `args` in the store at `store` ([`Store::open_claim`]). The claim waits while
/// another command runs the probe, at most the deadline of a probe. `None` when the claim fails or meets the deadline:
/// the probe then runs with no claim.
///
/// [`Store::open_claim`]: crate::store::Store::open_claim
async fn probing(runtime: &rt::Context, store: &Path, (program, args): (&Path, &[OsString])) -> Option<rt::Claim> {
    let mut named = native::bytes(program.as_os_str()).into_owned();
    for arg in args {
        named.push(0);
        named.extend_from_slice(&native::bytes(arg));
    }
    let (store, key) = (crate::store::Store::new(store.to_path_buf()), B3::of(&named));
    let claims = rt::Claims::new(1);
    // A claim that fails or meets the deadline leaves the probe to run with no claim.
    let open = move || store.open_claim(&key);
    claims.take(runtime, open, rt::sleep(PROBE_DEADLINE))?.await.ok()
}

impl Cx<'_> {
    /// Reads at once each of `files` that this run did not read, for the reader that takes their digests in order.
    pub(crate) async fn digest_ahead(&mut self, files: impl Iterator<Item = PathBuf>) {
        let notes = (self.engine.shared.as_ref()).map(|store| store.join(fs::DIGEST_NOTES));
        let unread = files
            .filter(|path| self.engine.unread::<Digest>(path) && self.engine.current::<FileDigest>(path).is_none());
        self.runtime.digest_ahead(unread, (notes, NOTED)).await;
    }

    /// Prepare missing stamps for one batch of saved paths. The reader still records each input in order.
    pub(crate) async fn stat_observed(
        &mut self,
        paths: &[(OsString, crate::store::Look)],
        resolve: impl Fn(&OsStr) -> PathBuf,
    ) {
        use crate::store::Look;

        // A new checkout has no saved state, so no source has a stamp.
        if self.engine.stored.is_none() {
            let sources =
                (paths.iter()).filter(|(name, look)| *look == Look::Content && !Path::new(name).is_absolute());
            self.digest_ahead(sources.map(|(name, _)| resolve(name))).await;
        }
        if self.engine.revision == 1 || paths.len() <= rt::BATCH {
            return;
        }
        let Ok(mut jobs) = self.runtime.graph().vec(paths.len()) else {
            return;
        };
        for (name, look) in paths {
            let id = match look {
                Look::Content | Look::Loader => self.engine.find::<Digest>(&resolve(name)),
                Look::Kind => self.engine.find::<PathKind>(&resolve(name)),
                _ => continue,
            };
            if let Some(id) = id
                && self.engine.needs_stat(id)
            {
                jobs.push(id);
            }
        }
        self.engine.stat_batch(self.runtime, jobs).await;
    }

    /// Checks a file that this request can acquire later. A successful prefetch supplies the content input.
    /// A missing file contributes only its kind, so a later acquisition can read the new bytes.
    pub(crate) async fn available_file(&mut self, path: &PathBuf) -> Result<bool, Failure> {
        if matches!(self.engine.ahead_files.get(path.as_path()), Some((_, Ok(Some(_)))))
            || matches!(self.engine.current::<FileDigest>(path), Some((Some(_), _)))
        {
            return Ok(self.get::<FileDigest>(path).await?.is_some());
        }
        self.engine.ahead_files.remove(path.as_path());
        Ok(self.get::<PathKind>(path).await?.is_some())
    }

    /// Stamps the computing input with a stat of `path` that keys the class of a lookup that failed:
    /// the entry, with `stamp` of its stat, or `None` in it when the host does not let subrosa reach the path.
    /// `None` when the path names no entry.
    async fn looked(
        &mut self,
        path: &Path,
        stamp: fn(&Metadata) -> Stamp,
    ) -> Result<Option<Option<Metadata>>, Failure> {
        Counts::add(&self.engine.work.counts.statted, 1);
        let (stamp, found) = match self.runtime.metadata(path.to_path_buf()).await.1 {
            Ok(metadata) => (stamp(&metadata), Some(Some(metadata))),
            Err(error) if nameless(&error) => (Stamp::new(Observation::Nameless), None),
            Err(error) if denied(&error) => (Stamp::new(Observation::Denied), Some(None)),
            Err(error) => return Err(unreadable(path, &error)),
        };
        self.stamp = Some(stamp);
        Ok(found)
    }

    /// Stamps the computing input with a stat of `path`, taken before it reads. `None` when nothing is there.
    async fn stat(&mut self, path: &Path) -> Result<Option<Metadata>, Failure> {
        Counts::add(&self.engine.work.counts.statted, 1);
        match self.runtime.metadata(path.to_path_buf()).await.1 {
            Ok(metadata) => {
                self.stamp = Some(Stamp::of(&metadata));
                Ok(Some(metadata))
            }
            Err(error) if absent(&error) => {
                self.stamp = Some(Stamp::new(Observation::Absent));
                Ok(None)
            }
            Err(error) => Err(unreadable(path, &error)),
        }
    }

    /// Check a compiler input against the source that planning read, both before and after execution.
    /// A hard link of this run can mask the original change time in the second check.
    async fn input_digest(&mut self, path: &PathBuf, metadata: Option<&Metadata>) -> Result<Option<B3>, Failure> {
        if let Some(&stat) = metadata
            && stat.kind == EntryKind::File
            && let Some((&Some(digest), Some(stamp))) = self.engine.current::<FileDigest>(path)
            && stamp.unchanged_since_read(stat, self.engine.started)
            && !self.engine.linked.contains(path)
            && !self.engine.own(path)
        {
            return Ok(Some(digest));
        }
        self.file_digest(path, metadata).await
    }

    /// The digest of the file at `path`, whose stat is `metadata`. `None` when it does not exist or is not a file.
    async fn file_digest(&self, path: &Path, metadata: Option<&Metadata>) -> Result<Option<B3>, Failure> {
        let Some(metadata) = metadata.filter(|metadata| metadata.kind == EntryKind::File) else {
            return Ok(None);
        };
        // The note of a large file in the store stands in for its read, in each workspace.
        let noted = (self.engine.shared.as_ref())
            .filter(|_| metadata.tuple.2 >= NOTED)
            .map(|store| store.join(fs::DIGEST_NOTES));
        match self
            .runtime
            .digest(path.to_path_buf(), Some(metadata.tuple), noted)
            .await
        {
            Ok(digest) => {
                Counts::add(&self.engine.work.counts.read, 1);
                Ok(Some(digest))
            }
            Err(error) if absent(&error) => Ok(None),
            Err(error) => Err(unreadable(path, &error)),
        }
    }

    /// The contents of the file at `path`, read once in each run, and recorded
    /// as a dependency on its [`FileDigest`]. `None` when it is not a file.
    /// Later readers in the run share the bytes.
    ///
    /// # Errors
    ///
    /// SR0012 when it exists but cannot be read.
    pub async fn read(&mut self, path: &Path) -> Result<Option<Arc<Bytes>>, Failure> {
        Ok(self.contents(path, true).await?.map(|(_, file)| file.bytes))
    }

    /// As [`Cx::read`], for the last reader of the file in a run. The engine keeps no bytes for later readers.
    ///
    /// # Errors
    ///
    /// SR0012 when it exists but cannot be read.
    pub async fn take(&mut self, path: &Path) -> Result<Option<Arc<Bytes>>, Failure> {
        Ok(self.contents(path, false).await?.map(|(_, file)| file.bytes))
    }

    /// Takes the file for a package receipt. SR5032 when later bytes differ from the recorded digest.
    pub(crate) async fn take_hashed(&mut self, path: &Path) -> Result<Option<(B3, Arc<Bytes>)>, Failure> {
        let Some((digest, FileBytes { bytes, hashed })) = self.contents(path, false).await? else {
            return Ok(None);
        };
        if hashed {
            return Ok(Some((digest, bytes)));
        }
        let (found, bytes) = self.compute(bytes.len(), move || (B3::of(&bytes), bytes)).await;
        if found != digest {
            return Err(vec![stale(path, self.engine.roots.first().map(PathBuf::as_path))]);
        }
        Ok(Some((digest, bytes)))
    }

    /// Whether this revision validates a proposed file set before publication.
    pub(crate) fn proposing(&self) -> bool {
        self.engine.proposed.is_some()
    }

    /// A proposed input for this revision.
    pub(crate) fn proposed(&self, path: &Path) -> Option<Arc<Bytes>> {
        self.engine.proposed.as_ref()?.get(path).cloned()
    }

    async fn contents(&mut self, path: &Path, keep: bool) -> Result<Option<(B3, FileBytes)>, Failure> {
        let path = path.to_path_buf();
        let Some(digest) = *self.get::<FileDigest>(&path).await? else {
            return Ok(None);
        };
        Ok(self
            .engine
            .contents(self.runtime, path, keep)
            .await?
            .map(|file| (digest, file)))
    }
}

impl Engine {
    /// Supply the proposed files before the first query. The original ledger checks the actual files.
    pub(crate) fn propose(&mut self, runtime: &rt::Context, edits: &[fs::Edit]) -> Result<(), Failure> {
        let mut files = FastMap::default();
        for edit in edits {
            if let Some(bytes) = &edit.bytes {
                let data = runtime
                    .buffers()
                    .read(&bytes[..], bytes.len() as u64)
                    .map_err(resource)?;
                files.insert(edit.path.clone(), Arc::new(data));
            }
        }
        self.proposed = Some(Box::new(files));
        Ok(())
    }

    /// The contents of the file at `path`, as [`Cx::read`] gives them to a query, for an operation outside the queries.
    /// Its [`FileDigest`] joins the ledger, so [`Engine::drifted`] checks it. `None` when it is not a file.
    ///
    /// # Errors
    ///
    /// SR0012 when it exists but cannot be read.
    pub async fn read(&mut self, runtime: &rt::Context, path: &Path) -> Result<Option<Arc<Bytes>>, Failure> {
        let path = path.to_path_buf();
        if self.get::<FileDigest>(runtime, &path).await?.is_none() {
            return Ok(None);
        }
        Ok(self.contents(runtime, path, true).await?.map(|file| file.bytes))
    }

    /// The contents of the file at `path`, whose [`FileDigest`] this run verified. With `keep`, later readers in the run
    /// share the bytes.
    async fn contents(
        &mut self,
        runtime: &rt::Context,
        path: PathBuf,
        keep: bool,
    ) -> Result<Option<FileBytes>, Failure> {
        if let Some(bytes) = self.proposed.as_ref().and_then(|files| files.get(&path)) {
            return Ok(Some(FileBytes {
                bytes: Arc::clone(bytes),
                hashed: true,
            }));
        }
        let read = if keep {
            self.files.get(path.as_path()).cloned()
        } else {
            self.files.remove(path.as_path())
        };
        if let Some(bytes) = read {
            return Ok(Some(bytes));
        }
        // A verified stamp, an earlier take, or a traced write can leave no bytes for this path.
        let length = path.as_os_str().len();
        let (path, read) = runtime
            .read(Value::new(path, runtime.graph(), length).map_err(resource)?)
            .await;
        let bytes = match read {
            Ok((_, Some(bytes))) => Arc::new(bytes),
            Ok((_, None)) => return Ok(None),
            Err(error) if absent(&error) => return Ok(None),
            Err(error) => return Err(unreadable(&path, &error)),
        };
        Counts::add(&self.work.counts.read, 1);
        let file = FileBytes { bytes, hashed: false };
        if keep {
            self.files.insert(path, file.clone());
        }
        Ok(Some(file))
    }
}

/// An error of a lookup that the host refused: no search right of a parent on Unix, no access on Windows. The kind of a
/// path that a run only examined keys it, as the tracer records it (`D`).
pub(crate) fn denied(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
}

/// Errors that mean nothing is there to read.
fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::IsADirectory
    )
}

/// Errors of a lookup that names no entry: those of [`absent`], a name that is too long, and a loop of symlinks
/// (ELOOP). The kind of a path that a run only examined keys such a lookup as absent, as the tracer records it. A read,
/// a digest, and a final file take each other error as one that fails.
pub(crate) fn nameless(error: &io::Error) -> bool {
    #[cfg(unix)]
    let looped = error.raw_os_error() == Some(libc::ELOOP);
    #[cfg(not(unix))]
    let looped = false;
    looped || absent(error) || error.kind() == io::ErrorKind::InvalidFilename
}

/// SR5032 when another writer changes an input during the command. Each path below either spelling of the workspace
/// root appears relative to that root.
pub(crate) fn stale(path: &Path, root: Option<&Path>) -> Diagnostic {
    let below = root.and_then(|root| {
        let real = crate::sys::fs::real(root).unwrap_or_else(|_| root.to_path_buf());
        crate::sys::fs::below(root, &real, path).map(crate::sys::fs::slashed)
    });
    let path = below.unwrap_or_else(|| path.display().to_string());
    let path = if path.is_empty() { "." } else { &path };
    Diagnostic::error("SR5032", format!("`{path}` changed while subrosa used it"))
        .note("the result could mix two states of the inputs, so subrosa publishes no part of it")
        .help("run the command again")
}

/// SR0012: the file at `path` exists but cannot be read.
pub(crate) fn unreadable(path: &Path, error: &io::Error) -> Failure {
    vec![Diagnostic::error(
        "SR0012",
        format!("cannot read `{}`: {error}", path.display()),
    )]
}
