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

/// A scan asks Darwin for at most this many contiguous extents, and for one file at most a quarter of them. It charges
/// each later file that shares blocks its whole allocation. So a store of each size has a count, and a cleanup.
const SCAN_EXTENTS: u64 = 262_144;
const MAY_SHARE_BLOCKS: u64 = 0x1;
const SHARES_ALL_BLOCKS: u64 = 0x40;

/// Charge each physical extent to the item that stays longest. The scan never reads file contents.
#[derive(Debug, Default)]
pub(super) struct Blocks {
    requests: u64,
    names: FastMap<usize, Vec<FileId>>,
    files: FastMap<FileId, Backing>,
    /// The first file that the scan found of each clone ID. It stands for its exact clones in `names` and `files`.
    clones: FastMap<FileId, FileId>,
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
        let mut id = (metadata.dev(), metadata.ino());
        if let Some(private) = self.counted(owner, id) {
            return Ok((0, private));
        }
        // A volume without APFS extended attributes supplies its allocation by inode, and so does a file that changes
        // during its scan ([`unchanged`]).
        let disk = attributes(path, metadata)?.unwrap_or_else(|| Disk {
            private: allocated,
            ..Disk::default()
        });
        // Exact clones hold one allocation, as the names of one inode do.
        if disk.flags & SHARES_ALL_BLOCKS != 0 && disk.private == 0 {
            id = *self.clones.entry((id.0, disk.clone)).or_insert(id);
            if let Some(private) = self.counted(owner, id) {
                return Ok((0, private));
            }
        }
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
        // A file with no map of its extents charges its whole allocation as its own.
        if shares && !self.forks(path, metadata, &disk, &mut backing)? {
            backing = whole();
        }
        self.files.insert(id, backing);
        self.names.entry(owner).or_default().push(id);
        Ok((0, refundable))
    }

    /// Adds the file `id` to the files of `owner` when the scan counted it already. Gives its private bytes.
    fn counted(&mut self, owner: usize, id: FileId) -> Option<u64> {
        let private = self.files.get(&id)?.private;
        self.names.entry(owner).or_default().push(id);
        Some(private)
    }

    /// Maps the extents of each fork of the file at `path` into `backing`. Gives false for a file with no complete map: it
    /// changes during the map ([`unchanged`]), it holds shared blocks outside its forks, as inline compressed bytes are,
    /// or the requests of the scan or of the file end ([`SCAN_EXTENTS`]).
    fn forks(&mut self, path: &Path, metadata: &Metadata, disk: &Disk, backing: &mut Backing) -> io::Result<bool> {
        let forks = disk.data.saturating_add(disk.resource);
        let extra = (backing.extra.checked_sub(forks)).filter(|&extra| extra <= disk.private);
        let mut left = (SCAN_EXTENTS - self.requests).min(SCAN_EXTENTS / 4);
        let (Some(extra), 1..) = (extra, left) else {
            return Ok(false);
        };
        backing.extra = extra;
        let file = reader(path)?;
        let same = || {
            let after = file.metadata()?;
            unchanged(
                metadata,
                (after.dev(), after.ino(), [after.ctime(), after.ctime_nsec()]),
                path,
            )
        };
        if !same()? {
            return Ok(false);
        }
        // For compressed data Darwin reports the compressed resource fork as the data allocation.
        let (data, resource) = match metadata.st_flags() & libc::UF_COMPRESSED {
            0 => (disk.data, disk.resource),
            _ => (0, forks),
        };
        if data != 0 && !self.map(backing, &file, metadata.len(), data, &mut left)? {
            return Ok(false);
        }
        if resource != 0 {
            let fork = reader(&path.join("..namedfork/rsrc"))?;
            let info = fork.metadata()?;
            if (metadata.dev(), metadata.ino()) != (info.dev(), info.ino())
                || !self.map(backing, &fork, info.len(), resource, &mut left)?
            {
                return Ok(false);
            }
        }
        same()
    }

    /// Adds the physical extents of the fork `file` of `length` bytes, which holds `bytes` of allocation, to `backing`.
    /// Darwin maps no offset past the end of a fork, and APFS can keep blocks there after a write. The scan charges them
    /// to this file alone. Gives false after `left` requests, and for a fork that holds more than `bytes` now.
    fn map(&mut self, backing: &mut Backing, file: &File, length: u64, bytes: u64, left: &mut u64) -> io::Result<bool> {
        let mut mapped = 0u64;
        let mut offset = 0i64;
        while mapped < bytes && offset.cast_unsigned() < length {
            if *left == 0 {
                return Ok(false);
            }
            self.requests += 1;
            *left -= 1;
            let (next, blocks) = extent(file, offset)?;
            offset = next;
            if let Some(range) = blocks {
                mapped = mapped.saturating_add(range.end - range.start);
                backing.ranges.push(range);
            }
        }
        backing.extra = backing.extra.saturating_add(bytes.saturating_sub(mapped));
        Ok(mapped <= bytes)
    }

    /// A clone can reserve blocks past the end of its data fork. The store charges the reservation.
    /// At unlink Darwin credits only mapped blocks and private bytes outside those maps.
    pub(super) fn for_removal(&mut self) {
        for file in self.files.values_mut() {
            if !file.ranges.is_empty() {
                file.extra = file.extra.min(file.private);
            }
        }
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
    clone: u64,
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
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE | libc::ATTR_CMNEXT_CLONEID | libc::ATTR_CMNEXT_EXT_FLAGS,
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

    /// Editing alternating pages of a cloned output must not exhaust the scan or charge unchanged pages twice.
    #[test]
    fn a_fragmented_clone_charges_only_its_private_pages() {
        use std::os::unix::fs::FileExt as _;

        const PAGE: usize = 16 * 1024;
        let scratch = crate::scratch::Scratch::new("edited-clone").unwrap();
        let (first, second) = (scratch.join("a.rlib"), scratch.join("b.rlib"));
        fs::write(&first, vec![1; 1200 * PAGE]).unwrap();
        fs::copy(&first, &second).unwrap();
        let file = fs::File::options().write(true).open(&second).unwrap();
        for page in (0..1200u64).step_by(2) {
            file.write_all_at(&[2; PAGE], page * PAGE as u64).unwrap();
        }
        drop(file);
        let size = crate::store::footprint(&[&first, &second]).unwrap();
        let mut freed = 0;
        crate::sys::fs::reclaim::remove(&second, &mut freed).unwrap();
        assert_eq!(size.physical, fs::metadata(&first).unwrap().blocks() * 512 + freed);
    }

    /// Contract: an exact clone needs no request, so a large store of clones has an exact count. A scan with no request
    /// left still counts: exact clones hold their allocation once, and an edited clone holds its whole allocation.
    /// Catches SR5002 for a store with more extents than one scan maps, which then grew with no cleanup (issue 11).
    /// Oracle: files of 4 pages, by hand.
    #[test]
    fn a_scan_with_no_request_left_counts_exact_clones_once() {
        const PAGE: usize = 16 * 1024;
        let scratch = crate::scratch::Scratch::new("no-request-left").unwrap();
        let files = ["first", "clone", "edited"].map(|name| scratch.join(name));
        fs::write(&files[0], vec![1; 4 * PAGE]).unwrap();
        assert!(
            files[1..]
                .iter()
                .all(|file| crate::sys::fs::cloned(&files[0], file).unwrap())
        );
        let mut edited = fs::File::options().write(true).open(&files[2]).unwrap();
        std::io::Write::write_all(&mut edited, &[2; PAGE]).unwrap();
        let measure = |blocks: &mut Blocks, owner: usize| {
            let metadata = fs::symlink_metadata(&files[owner]).unwrap();
            let size = blocks.measure(owner, &files[owner], &metadata, metadata.blocks() * 512, true);
            assert_eq!(size.unwrap().0, 0);
            blocks.requests
        };
        let mut blocks = Blocks::default();
        assert_eq!(measure(&mut blocks, 0), measure(&mut blocks, 1));
        let mut blocks = Blocks {
            requests: super::SCAN_EXTENTS,
            ..Blocks::default()
        };
        for owner in 0..files.len() {
            assert_eq!(measure(&mut blocks, owner), super::SCAN_EXTENTS);
        }
        let held = [0..1, 1..2, 0..2, 0..3].map(|owners| blocks.held(owners));
        assert_eq!(held, [4, 4, 4, 8].map(|pages| pages * PAGE as u64));
    }

    /// Contract: a compressed file can store its bytes in an attribute. Its clone shares them, so a scan charges them once,
    /// and the missing fork fails no scan. Oracle: on a volume of its own, each of 4000 such clones took 391 bytes, which
    /// is less than a block (2026-12-24).
    #[test]
    fn inline_compressed_clones_count_once() {
        use crate::store::{Store, compact, footprint};

        let scratch = crate::scratch::Scratch::new("inline-clone").unwrap();
        let store = Store::new(scratch.join("store"));
        let operation = store.begin("compress").unwrap();
        let (first, second) = (scratch.join("a.rmeta"), scratch.join("b.rmeta"));
        fs::write(&first, (0..=255u8).cycle().take(8192).collect::<Vec<_>>()).unwrap();
        let (compressed, _) = crate::sys::rt::Runtime::new()
            .unwrap()
            .run(async |cx| compact(&operation, &first, &fs::metadata(&first).unwrap(), cx.buffers(), None).unwrap());
        operation.end(&store, Vec::new(), false).unwrap();
        fs::copy(&first, &second).unwrap();
        assert_eq!(footprint(&[first, second]).unwrap().physical, compressed.blocks() * 512);
    }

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
