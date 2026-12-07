//! The listing of a directory: its entries and their kinds.

use super::{EntryKind, Metadata, kind, metadata};
use crate::{
    format::native,
    sys::rt::{Budget, Charge},
};
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

/// The metadata of `dir`, then its entries in directory order when it is a directory.
pub(crate) fn list(dir: &Path, budget: &Budget) -> io::Result<(Metadata, Option<Unsorted>)> {
    let metadata = metadata(dir)?;
    if metadata.kind != EntryKind::Dir {
        return Ok((metadata, None));
    }
    let mut found = Unsorted::with_capacity(budget, 0)?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry_kind(entry.file_type()?, || entry.path());
        found.append(entry.file_name().as_encoded_bytes(), kind)?;
    }
    Ok((metadata, Some(found)))
}

/// What [`list`] gives for the directory `dir`, whose entries a walk read as `entries`: each name with the type that
/// the listing gave it. Only the metadata of `dir` is read again, so a walk that changed the times of `dir` gives the
/// stat that a later listing finds.
pub(crate) fn listing(
    dir: &Path,
    entries: &[(std::ffi::OsString, fs::FileType)],
    budget: &Budget,
) -> io::Result<(Metadata, Option<Unsorted>)> {
    let metadata = metadata(dir)?;
    let mut found = Unsorted::with_capacity(budget, entries.len())?;
    for (name, file_type) in entries {
        found.append(name.as_encoded_bytes(), entry_kind(*file_type, || dir.join(name)))?;
    }
    Ok((metadata, Some(found)))
}

/// A symlink takes the kind of its target, or `Other` with no target.
fn entry_kind(file_type: fs::FileType, path: impl FnOnce() -> PathBuf) -> EntryKind {
    match file_type.is_symlink() {
        true => fs::metadata(path()).map_or(EntryKind::Other, |target| kind(target.file_type())),
        false => kind(file_type),
    }
}

/// A directory's entries in listing order, before [`Unsorted::sort`] packs them.
#[derive(Debug)]
pub(crate) struct Unsorted {
    /// The encoded bytes of each name, one after another.
    names: Vec<u8, Charge>,
    /// The range of each name in `names`, and the entry's kind.
    entries: Vec<(u32, u32, EntryKind), Charge>,
}

impl Unsorted {
    pub(crate) fn with_capacity(budget: &Budget, capacity: usize) -> io::Result<Self> {
        Ok(Self {
            names: budget.vec(0)?,
            entries: budget.vec(capacity)?,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Appends an entry whose name was stored as `bytes` ([`native::name`]).
    pub(crate) fn push(&mut self, bytes: &[u8], kind: EntryKind) -> io::Result<()> {
        let name = native::name(bytes)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "a name that is not a native string"))?;
        self.append(name.as_encoded_bytes(), kind)
    }

    /// Appends a name, given whole as the encoded bytes of an `OsStr` of this process.
    fn append(&mut self, bytes: &[u8], kind: EntryKind) -> io::Result<()> {
        let start = u32::try_from(self.names.len()).map_err(|_| too_long())?;
        let end = u32::try_from(self.names.len() + bytes.len()).map_err(|_| too_long())?;
        Charge::grow(&mut self.names, bytes.len())?;
        Charge::grow(&mut self.entries, 1)?;
        self.names.extend_from_slice(bytes);
        self.entries.push((start, end, kind));
        Ok(())
    }

    /// The entries sorted by name, packed into one buffer of their exact size under the same budget.
    pub(crate) fn sort(mut self) -> io::Result<Entries> {
        let names = &self.names;
        let bytes = |&(start, end, _): &(u32, u32, EntryKind)| &names[start as usize..end as usize];
        self.entries.sort_unstable_by(|a, b| bytes(a).cmp(bytes(b)));
        let records = self.entries.len() * RECORD;
        let mut packed = Vec::new_in(self.names.allocator().clone());
        Charge::grow(&mut packed, records + self.names.len())?;
        packed.resize(records, 0);
        for (index, &(start, end, kind)) in self.entries.iter().enumerate() {
            let at = u32::try_from(packed.len() - records).map_err(|_| too_long())?;
            packed.extend_from_slice(&self.names[start as usize..end as usize]);
            let after = u32::try_from(packed.len() - records).map_err(|_| too_long())?;
            let record = &mut packed[index * RECORD..(index + 1) * RECORD];
            record[..4].copy_from_slice(&at.to_le_bytes());
            record[4..8].copy_from_slice(&after.to_le_bytes());
            record[8] = kind as u8;
        }
        Ok(Entries {
            bytes: packed,
            count: self.entries.len(),
        })
    }
}

fn too_long() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "a listing longer than 4 GiB")
}

/// The bytes of one entry's record: where its name starts and ends among the names, and its kind.
const RECORD: usize = 9;

/// A directory's entries, sorted by name, in one charged block: a record for each entry, then the names end to end.
#[derive(Debug)]
pub struct Entries {
    bytes: Vec<u8, Charge>,
    count: usize,
}

impl Entries {
    /// The number of entries.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Whether the directory is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The entry at `index`. [`Unsorted::sort`] is the only writer: each record covers one whole name.
    fn entry(&self, index: usize) -> Entry<'_> {
        let record = &self.bytes[index * RECORD..(index + 1) * RECORD];
        let offset = |at: usize| {
            let bytes = record[at..at + 4].try_into().expect("four bytes");
            self.count * RECORD + u32::from_le_bytes(bytes) as usize
        };
        Entry {
            name: os_str(&self.bytes[offset(0)..offset(4)]),
            kind: match record[8] {
                0 => EntryKind::File,
                1 => EntryKind::Dir,
                _ => EntryKind::Other,
            },
        }
    }
}

/// The `OsStr` whose encoded bytes are `bytes`. Callers pass the bytes of one whole `OsStr` of this process.
#[expect(unsafe_code, reason = "compact lists store native strings as their encoded bytes")]
fn os_str(bytes: &[u8]) -> &OsStr {
    // SAFETY: `Entries` and `Paths` are the only callers. Each passes one whole `OsStr` from `Unsorted` or `Paths`,
    // encoded by `OsStr::as_encoded_bytes` in this process: also each stored name, which `native::name` decodes first.
    unsafe { OsStr::from_encoded_bytes_unchecked(bytes) }
}

/// Native paths end to end in one buffer, so a list of many paths is two allocations.
/// It encodes as a sequence of paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Paths {
    /// The encoded bytes of each path, one after another.
    bytes: Vec<u8>,
    /// Where each path ends in `bytes`.
    ends: Vec<u32>,
}

impl Paths {
    /// Appends `path`.
    ///
    /// # Panics
    ///
    /// If the list would hold more than 4 GiB.
    pub fn push(&mut self, path: &Path) {
        self.bytes.extend_from_slice(path.as_os_str().as_encoded_bytes());
        self.ends
            .push(u32::try_from(self.bytes.len()).expect("a path list of at most 4 GiB"));
    }

    /// Appends a path stored as `bytes` ([`native::name`]). `None` for anything else.
    pub(crate) fn push_bytes(&mut self, bytes: &[u8]) -> Option<()> {
        self.bytes.extend_from_slice(native::name(bytes)?.as_encoded_bytes());
        self.ends.push(u32::try_from(self.bytes.len()).ok()?);
        Some(())
    }

    /// The number of paths.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    /// Whether the list is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// The path at `index`.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Path> {
        let end = *self.ends.get(index)? as usize;
        let start = index.checked_sub(1).map_or(0, |before| self.ends[before] as usize);
        Some(Path::new(os_str(&self.bytes[start..end])))
    }

    /// Each path in order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Path> {
        (0..self.len()).map(|index| self.get(index).expect("an index below the length"))
    }

    /// The heap bytes that the list holds.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.bytes.capacity() + self.ends.capacity() * size_of::<u32>()
    }
}

impl<'a> IntoIterator for &'a Entries {
    type Item = Entry<'a>;
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Iter<'a> {
        Iter { listing: self, next: 0 }
    }
}

/// The entries of a listing, in order.
#[derive(Debug)]
pub struct Iter<'a> {
    listing: &'a Entries,
    next: usize,
}

impl<'a> Iterator for Iter<'a> {
    type Item = Entry<'a>;

    fn next(&mut self) -> Option<Entry<'a>> {
        let entry = (self.next < self.listing.count).then(|| self.listing.entry(self.next))?;
        self.next += 1;
        Some(entry)
    }
}

/// One directory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    /// Its file name.
    pub name: &'a OsStr,
    /// What it is, after following symlinks.
    pub kind: EntryKind,
}
