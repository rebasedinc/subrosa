//! APFS can share the blocks of identical compiler objects before publication.

use std::{
    ffi::{CStr, CString, OsString},
    fs::{self, File},
    io::Seek as _,
    os::{
        fd::AsRawFd,
        macos::fs::{FileTimesExt as _, MetadataExt as _},
        unix::fs::{MetadataExt as _, OpenOptionsExt as _},
    },
    path::Path,
};

use super::{Operation, Store};
use crate::sys::{fs::object, rt::Budget};

/// Examine one sealed predecessor. Cap its directory entries and the bytes read from both sides.
const ENTRIES: usize = 1024;
const READ_BYTES: u64 = 64 * 1024 * 1024;
const MIN_OBJECT: u64 = 4096;

/// Shares top-level object files. Each comparison uses a private snapshot of the preceding file.
pub(super) fn share(
    operation: &Operation,
    store: &Store,
    dir: &Path,
    files: &[(OsString, fs::FileType)],
    budget: &Budget,
) -> Option<u64> {
    let (base, ordinal) = dir.file_name()?.to_str()?.rsplit_once('-')?;
    let previous = match ordinal.parse::<u32>().ok()?.checked_sub(1)? {
        0 => dir.with_file_name(base),
        n => dir.with_file_name(format!("{base}-{n}")),
    };
    let mut objects_here = files
        .iter()
        .take(ENTRIES)
        .filter(|(name, kind)| kind.is_file() && object(Path::new(name)))
        .peekable();
    objects_here.peek()?;
    // A collector cannot remove the predecessor while this output takes its blocks.
    let _guard = store.snapshot_guard().ok()?;
    let stat = fs::symlink_metadata(&previous).ok()?;
    if !stat.is_dir() || stat.modified().ok()? != crate::sys::fs::settled_time() {
        return None;
    }
    let mut objects = budget.empty();
    let mut names = budget.reserve(0).ok()?;
    for (index, item) in fs::read_dir(&previous).ok()?.enumerate() {
        if index == ENTRIES {
            return None;
        }
        let Ok(item) = item else { continue };
        let name = item.file_name();
        if object(Path::new(&name))
            && let Ok(stat) = item.metadata()
            && stat.is_file()
            && stat.len() >= MIN_OBJECT
        {
            names.grow(name.capacity()).ok()?;
            objects.try_reserve(1).ok()?;
            objects.push((stat.len(), name));
        }
    }
    if objects.is_empty() {
        return Some(0);
    }
    objects.sort_unstable();
    let mut remaining = READ_BYTES;
    let mut saved = 0u64;
    for (name, _) in objects_here {
        let path = dir.join(name);
        let Some((mut fresh, stat)) = plain(&path) else {
            continue;
        };
        if stat.nlink() != 1 || stat.st_flags() != 0 || stat.len() < MIN_OBJECT || stat.len() > remaining / 2 {
            continue;
        }
        let first = objects.partition_point(|(length, _)| *length < stat.len());
        // Trying more than two same-size objects can spend the budget comparing unrelated bytes.
        for (_, candidate) in objects[first..]
            .iter()
            .take_while(|(length, _)| *length == stat.len())
            .take(2)
        {
            if let Some(bytes) = replace(
                operation,
                (&path, &mut fresh, &stat),
                &previous.join(candidate),
                &mut remaining,
            ) {
                saved = saved.saturating_add(bytes);
                break;
            }
        }
    }
    Some(saved)
}

/// A collected predecessor may disappear or change names between listing and opening.
fn plain(path: &Path) -> Option<(File, fs::Metadata)> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let stat = file.metadata().ok()?;
    stat.is_file().then_some((file, stat))
}

/// A failed comparison leaves the compiler's object in place. Readers of the preceding object keep its inode.
fn replace(
    operation: &Operation,
    (path, fresh, stat): (&Path, &mut File, &fs::Metadata),
    previous: &Path,
    remaining: &mut u64,
) -> Option<u64> {
    let (older, before) = plain(previous)?;
    // A clone inherits native flags. An immutable clone would prevent cleanup of this operation.
    if before.st_flags() != 0 || before.len() != stat.len() || before.dev() != stat.dev() {
        return None;
    }
    let (group, extra, _) = attributes(fresh)?;
    // Bound the metadata that Darwin can copy with the data fork.
    let (source_group, source_extra, _) = attributes(&older)?;
    if source_group == group || source_extra != extra {
        return None;
    }
    let temporary = operation.file("object");
    let name = CString::new(temporary.as_os_str().as_encoded_bytes()).ok()?;
    #[expect(unsafe_code, reason = "Darwin snapshots the open source before comparison")]
    // SAFETY: the open source is a regular file. The destination name lives throughout the call.
    if unsafe { libc::fclonefileat(older.as_raw_fd(), libc::AT_FDCWD, name.as_ptr(), 0) } != 0 {
        return None;
    }
    let placed = (|| {
        let (clone, copied) = plain(&temporary)?;
        let (other, cloned_extra, data) = attributes(&clone)?;
        if other != source_group
            || cloned_extra != extra
            || copied.len() != stat.len()
            || copied.mode() != stat.mode()
            || copied.uid() != stat.uid()
            || copied.gid() != stat.gid()
            || copied.st_flags() != stat.st_flags()
        {
            return None;
        }
        *remaining = remaining.checked_sub(2 * (stat.len() + 1))?;
        fresh.rewind().ok()?;
        if !crate::sys::fs::equal_bytes(fresh, &clone, stat.len()).ok()? {
            return None;
        }
        let times = fs::FileTimes::new()
            .set_accessed(stat.accessed().ok()?)
            .set_modified(stat.modified().ok()?)
            .set_created(stat.created().ok()?);
        clone.set_times(times).ok()?;
        let current = fs::symlink_metadata(path).ok()?;
        if current.ino() != stat.ino()
            || current.nlink() != 1
            || current.ctime() != stat.ctime()
            || current.ctime_nsec() != stat.ctime_nsec()
        {
            return None;
        }
        fs::rename(&temporary, path).ok()?;
        // The predecessor supplies the data fork. Charge any allocation outside that fork to the new output.
        let extra = copied.blocks().saturating_mul(512).saturating_sub(data);
        Some(stat.blocks().saturating_mul(512).saturating_sub(extra))
    })();
    if placed.is_none() {
        // The operation also removes its temporary directory if this unlink fails.
        drop(fs::remove_file(&temporary));
    }
    placed
}

/// Read the clone group and one small extended attribute. Skip files with an ACL or more metadata.
#[expect(
    unsafe_code,
    reason = "Darwin reads file attributes into the bounded buffers supplied"
)]
fn attributes(file: &File) -> Option<(u64, [u8; 128], u64)> {
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_EXTENDED_SECURITY,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_DATAALLOCSIZE,
        forkattr: libc::ATTR_CMNEXT_CLONEID,
    };
    #[repr(C)]
    #[derive(Default)]
    struct Native {
        length: u32,
        returned: [u32; 5],
        security: [u32; 2],
        data: u64,
        group: u64,
    }
    let mut result = Native::default();
    let flags = libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_PACK_INVAL_ATTRS;
    let fd = file.as_raw_fd();
    // SAFETY: the buffer matches Darwin's packed fields, including an empty reference for an absent ACL.
    if unsafe {
        libc::fgetattrlist(
            fd,
            (&raw mut request).cast(),
            (&raw mut result).cast(),
            size_of::<Native>(),
            flags,
        )
    } != 0
        || result.length as usize != size_of::<Native>()
        || result.returned[0] & libc::ATTR_CMN_EXTENDED_SECURITY != 0
        || result.returned[3] & libc::ATTR_FILE_DATAALLOCSIZE == 0
        || result.returned[4] & libc::ATTR_CMNEXT_CLONEID == 0
        || result.group == 0
    {
        return None;
    }
    let mut bytes = [0; 128];
    let (names, value) = bytes.split_at_mut(64);
    // SAFETY: the descriptor is open. The kernel receives the exact buffer capacity.
    let len = unsafe { libc::flistxattr(fd, names.as_mut_ptr().cast(), names.len(), 0) };
    let names = names.get(..usize::try_from(len).ok()?)?;
    if !names.is_empty() {
        let name = CStr::from_bytes_with_nul(names).ok()?;
        // A resource fork permits short reads. Compare its full size before reading any bytes.
        // SAFETY: the NUL-terminated name is valid. A zero buffer size requests the full attribute size.
        let size = unsafe { libc::fgetxattr(fd, name.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
        let length = u8::try_from(size).ok()?;
        let (stored_length, bytes) = value.split_first_mut()?;
        let data = bytes.get_mut(..usize::from(length))?;
        // SAFETY: the value fits in the exact slice passed to Darwin.
        if unsafe { libc::fgetxattr(fd, name.as_ptr(), data.as_mut_ptr().cast(), data.len(), 0, 0) } != size {
            return None;
        }
        *stored_length = length;
    }
    Some((result.group, bytes, result.data))
}
