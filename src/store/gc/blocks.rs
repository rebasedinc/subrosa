//! APFS data forks can share some or all of their physical extents across distinct inodes.

use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{File, Metadata},
    io,
    ops::Range,
    os::{
        fd::AsRawFd as _,
        macos::fs::MetadataExt as _,
        unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    },
    path::Path,
};

use crate::{
    model::hash::{FastMap, FastSet},
    sys::fs::FileId,
};

/// A scan asks Darwin for at most this many contiguous extents. A single fragmented file cannot use the whole budget.
const SCAN_EXTENTS: usize = 262_144;
const FILE_EXTENTS: usize = 1024;
const MAY_SHARE_BLOCKS: u64 = 1;

/// Charge each physical extent to the item that stays longest. The scan never reads file contents.
#[derive(Debug, Default)]
pub(super) struct Blocks {
    requests: usize,
    names: FastMap<usize, Vec<FileId>>,
    files: FastMap<FileId, Backing>,
}

#[derive(Debug, Default)]
struct Backing {
    extra: u64,
    private: u64,
    ranges: Vec<Range<u64>>,
}

impl Backing {
    /// The bytes of the file that `ranges`, the extents of its device that a count holds, do not hold. The count
    /// then holds each one.
    fn count(&self, ranges: &mut BTreeMap<u64, u64>) -> u64 {
        (self.ranges.iter()).fold(self.extra, |bytes, range| {
            bytes.saturating_add(insert(ranges, range.clone()))
        })
    }
}

/// Files outside a removable item stay in the store.
pub(super) const PERMANENT: usize = usize::MAX;

impl Blocks {
    /// Returns the immediate store charge and the charge eligible for a tree refund.
    pub(super) fn measure(
        &mut self,
        owner: usize,
        path: &Path,
        metadata: &Metadata,
        allocated: u64,
        first: bool,
    ) -> io::Result<(u64, u64)> {
        let whole = if first { allocated } else { 0 };
        if allocated == 0 || !metadata.is_file() {
            return Ok((whole, allocated));
        }
        let id = (metadata.dev(), metadata.ino());
        if let Some(file) = self.files.get(&id) {
            self.names.entry(owner).or_default().push(id);
            return Ok((0, file.private));
        }
        // A volume without APFS extended attributes supplies its allocation by inode, and so does a file that changes
        // during its scan ([`unchanged`]).
        let disk = attributes(path, metadata)?.unwrap_or_else(|| Disk {
            private: allocated,
            ..Disk::default()
        });
        let refundable = disk.private.min(allocated);
        if !first {
            return Ok((0, refundable));
        }
        let shares = disk.flags & MAY_SHARE_BLOCKS != 0 && disk.private < allocated;
        if !shares && metadata.nlink() == 1 {
            return Ok((allocated, refundable));
        }
        let whole = || Backing {
            extra: allocated,
            private: refundable,
            ranges: Vec::new(),
        };
        let mut backing = whole();
        // A file that changes during the map of its extents charges its whole allocation as its own.
        if shares && !self.forks(path, metadata, &disk, &mut backing)? {
            backing = whole();
        }
        self.files.insert(id, backing);
        self.names.entry(owner).or_default().push(id);
        Ok((0, refundable))
    }

    /// Maps the extents of each fork of the file at `path` into `backing`. Gives false when the file changes during the
    /// map ([`unchanged`]).
    fn forks(&mut self, path: &Path, metadata: &Metadata, disk: &Disk, backing: &mut Backing) -> io::Result<bool> {
        let file = reader(path)?;
        let same = |file: &File| {
            let after = file.metadata()?;
            unchanged(
                metadata,
                (after.dev(), after.ino(), [after.ctime(), after.ctime_nsec()]),
                path,
            )
        };
        if !same(&file)? {
            return Ok(false);
        }
        let allocated = backing.extra;
        let compressed = metadata.st_flags() & libc::UF_COMPRESSED != 0;
        let forks = disk
            .data
            .checked_add(disk.resource)
            .filter(|&bytes| bytes <= allocated)
            .ok_or(io::ErrorKind::InvalidData)?;
        let (mut remaining, mut tail) = (FILE_EXTENTS, 0);
        if !compressed && disk.data != 0 {
            tail = self.map(&mut backing.ranges, &file, metadata.len(), disk.data, &mut remaining)?;
        }
        // For compressed data Darwin reports the compressed resource fork as the data allocation.
        let resource = if compressed { forks } else { disk.resource };
        if resource != 0 {
            let fork = reader(&path.join("..namedfork/rsrc"))?;
            let info = fork.metadata()?;
            if metadata.dev() != info.dev() || metadata.ino() != info.ino() {
                return Ok(false);
            }
            tail += self.map(&mut backing.ranges, &fork, info.len(), resource, &mut remaining)?;
        }
        if !same(&file)? {
            return Ok(false);
        }
        // Only private allocations may remain outside the two fork maps.
        let extra = allocated - forks;
        if extra > disk.private {
            return Err(io::Error::other("shared allocation outside the measured file forks"));
        }
        backing.extra = extra.saturating_add(tail);
        Ok(true)
    }

    /// Adds the physical extents of the fork `file` of `length` bytes, which holds `bytes` of allocation, to `spans`. Gives
    /// the bytes of the fork that no offset maps: Darwin maps no offset past the end of a fork, and APFS can keep blocks
    /// there after a write. The scan charges them to this file alone.
    fn map(
        &mut self,
        spans: &mut Vec<Range<u64>>,
        file: &File,
        length: u64,
        bytes: u64,
        remaining: &mut usize,
    ) -> io::Result<u64> {
        let mut mapped = 0u64;
        let mut offset = 0i64;
        while mapped < bytes && offset.cast_unsigned() < length {
            if self.requests == SCAN_EXTENTS || *remaining == 0 {
                return Err(io::Error::other("physical extent scan reached its request limit"));
            }
            self.requests += 1;
            *remaining -= 1;
            let (next, blocks) = extent(file, offset)?;
            offset = next;
            if let Some(range) = blocks {
                mapped = mapped
                    .checked_add(range.end - range.start)
                    .ok_or(io::ErrorKind::InvalidData)?;
                spans.push(range);
            }
        }
        bytes
            .checked_sub(mapped)
            .ok_or_else(|| io::Error::other("physical extents exceed the fork allocation"))
    }

    /// The bytes of the files that `owners` name, with each allocation once. [`Blocks::assign`] takes each file, so
    /// this count comes before it.
    pub(super) fn held(&self, owners: impl Iterator<Item = usize>) -> u64 {
        let mut devices: FastMap<u64, BTreeMap<u64, u64>> = FastMap::default();
        let mut counted = FastSet::default();
        let mut bytes = 0u64;
        for id in owners.filter_map(|owner| self.names.get(&owner)).flatten() {
            if let Some(file) = self.files.get(id).filter(|_| counted.insert(*id)) {
                bytes = bytes.saturating_add(file.count(devices.entry(id.0).or_default()));
            }
        }
        bytes
    }

    /// Adds each extent to the first owner in retention order. The permanent store entries come first.
    pub(super) fn assign(
        &mut self,
        items: &mut [super::Item],
        order: impl Iterator<Item = usize>,
        index_bytes: &mut u64,
    ) -> u64 {
        let mut devices: FastMap<u64, BTreeMap<u64, u64>> = FastMap::default();
        let mut total = 0u64;
        for owner in std::iter::once(PERMANENT).chain(order).chain([super::INDEX_OWNER]) {
            let Some(names) = self.names.remove(&owner) else {
                continue;
            };
            let mut bytes = 0u64;
            for id in names {
                let Some(file) = self.files.remove(&id) else { continue };
                bytes = bytes.saturating_add(file.count(devices.entry(id.0).or_default()));
            }
            if let Some(item) = items.get_mut(owner) {
                item.bytes = item.bytes.saturating_add(bytes);
            } else if owner == super::INDEX_OWNER {
                *index_bytes = index_bytes.saturating_add(bytes);
            }
            total = total.saturating_add(bytes);
        }
        total
    }
}

/// Inserts a physical range. Each overlapping interval leaves the ordered map once.
fn insert(ranges: &mut BTreeMap<u64, u64>, mut range: Range<u64>) -> u64 {
    let mut new = range.end - range.start;
    if let Some((&start, &end)) = ranges.range(..=range.start).next_back()
        && end >= range.start
    {
        new -= end.min(range.end) - range.start;
        range.start = start;
        range.end = range.end.max(end);
        ranges.remove(&start);
    }
    while let Some((&start, &end)) = ranges.range(range.start..=range.end).next() {
        new -= range.end.min(end) - start;
        range.end = range.end.max(end);
        ranges.remove(&start);
    }
    ranges.insert(range.start, range.end);
    new
}

/// Whether the file whose metadata the walk read (`before`) left `path` during the scan: the path names no file now, or
/// another file. The flush of an ended operation removes its private files while a scan of another process walks them.
/// A call that resolved the path before the removal still answers, with the change time of the removal, as `open` and
/// `getattrlist` do. The scan counts such a file as removed.
pub(super) fn left(path: &Path, before: &Metadata) -> bool {
    std::fs::symlink_metadata(path).map_or_else(
        |error| error.kind() == io::ErrorKind::NotFound,
        |now| now.dev() != before.dev() || now.ino() != before.ino(),
    )
}

/// Whether the device, the inode, and the change time of a file are those that the walk read (`before`). A file that
/// left its path ([`left`]) is `NotFound`, which the walk counts as removed. A file that changed in place gives false:
/// another command writes its private files, and a placement or a demotion adds or removes a link of a stored file. So
/// the scan charges its whole allocation to it, and fails no command for it.
fn unchanged(before: &Metadata, (dev, ino, changed): (u64, u64, [i64; 2]), path: &Path) -> io::Result<bool> {
    if (dev, ino, changed) == (before.dev(), before.ino(), [before.ctime(), before.ctime_nsec()]) {
        return Ok(true);
    }
    match left(path, before) {
        true => Err(io::ErrorKind::NotFound.into()),
        false => Ok(false),
    }
}

#[derive(Default)]
#[repr(C)]
struct Disk {
    length: u32,
    returned: [u32; 5],
    changed: [i64; 2],
    inode: u64,
    data: u64,
    resource: u64,
    private: u64,
    flags: u64,
}

fn reader(path: &Path) -> io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

#[expect(unsafe_code, reason = "Darwin supplies the named attributes without following links")]
fn attributes(path: &Path, metadata: &Metadata) -> io::Result<Option<Disk>> {
    let name = CString::new(path.as_os_str().as_encoded_bytes())?;
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_CHGTIME | libc::ATTR_CMN_FILEID,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_DATAALLOCSIZE | libc::ATTR_FILE_RSRCALLOCSIZE,
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE | libc::ATTR_CMNEXT_EXT_FLAGS,
    };
    let mut disk = Disk::default();
    let options = libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_PACK_INVAL_ATTRS | libc::FSOPT_NOFOLLOW;
    // SAFETY: the terminated name and both buffers live through the call. Disk follows Darwin's attribute order.
    let status = unsafe {
        libc::getattrlist(
            name.as_ptr(),
            (&raw mut request).cast(),
            (&raw mut disk).cast(),
            size_of::<Disk>(),
            options,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    if disk.returned[4] & libc::ATTR_CMNEXT_EXT_FLAGS == 0 {
        return Ok(None);
    }
    if disk.length as usize != size_of::<Disk>()
        || disk.returned[0] & request.commonattr != request.commonattr
        || disk.returned[3] & request.fileattr != request.fileattr
        || disk.returned[4] & request.forkattr != request.forkattr
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(unchanged(metadata, (metadata.dev(), disk.inode, disk.changed), path)?.then_some(disk))
}

#[expect(
    unsafe_code,
    reason = "Darwin writes the contiguous physical range into its native record"
)]
fn extent(file: &File, offset: i64) -> io::Result<(i64, Option<Range<u64>>)> {
    let mut blocks = libc::log2phys {
        l2p_flags: 0,
        l2p_contigbytes: i64::MAX - offset,
        l2p_devoffset: offset,
    };
    // SAFETY: the descriptor stays open and the writable record has the layout required by F_LOG2PHYS_EXT.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_LOG2PHYS_EXT, &raw mut blocks) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if blocks.l2p_contigbytes <= 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let next = offset
        .checked_add(blocks.l2p_contigbytes)
        .ok_or(io::ErrorKind::InvalidData)?;
    let range = match blocks.l2p_devoffset {
        -1 => None,
        start => {
            let start = u64::try_from(start).map_err(|_| io::ErrorKind::InvalidData)?;
            Some(
                start
                    ..start
                        .checked_add(blocks.l2p_contigbytes.cast_unsigned())
                        .ok_or(io::ErrorKind::InvalidData)?,
            )
        }
    };
    Ok((next, range))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::ErrorKind,
        os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    };

    use super::Blocks;

    /// Contract: the block scan of macOS counts a file that left its path during the scan as removed (`NotFound`), and
    /// charges a file that changed in place its whole allocation, with no error. The flush of an ended operation removes
    /// its private files while `sr store stats` walks them: `getattrlist` resolved the path, then read the change time of
    /// the removal. A running command writes its private files while `sr store gc` walks them (F1 of the soak,
    /// 2026-12-02). A rename over the path and a change of mode give the same two answers with no race. Catches SR5002
    /// "file changed during its allocation scan", which failed `sr store stats` and `sr store gc`. Oracle: the walked
    /// inode, the path, and the allocation that the walk read.
    #[test]
    fn a_file_that_leaves_or_changes_during_the_scan_fails_no_scan() {
        let scratch = crate::scratch::Scratch::new("left-path").unwrap();
        let (walked, other) = (scratch.join("walked"), scratch.join("other"));
        fs::write(&walked, vec![7; 65_536]).unwrap();
        let before = fs::symlink_metadata(&walked).unwrap();
        let allocated = before.blocks() * 512;
        fs::write(&other, b"another file").unwrap();
        fs::rename(&other, &walked).unwrap();
        let left = Blocks::default()
            .measure(0, &walked, &before, allocated, true)
            .unwrap_err();
        assert_eq!(left.kind(), ErrorKind::NotFound, "{left}");
        let before = fs::symlink_metadata(&walked).unwrap();
        let allocated = before.blocks() * 512;
        fs::set_permissions(&walked, fs::Permissions::from_mode(0o400)).unwrap();
        let changed = Blocks::default().measure(0, &walked, &before, allocated, true);
        assert_eq!(changed.unwrap(), (allocated, allocated));
    }
}
