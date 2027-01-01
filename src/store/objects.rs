//! APFS shares compiler objects and compresses private compiler outputs before publication.

use std::{
    ffi::{CStr, CString, OsString},
    fs::{self, File},
    io::{Read as _, Seek as _},
    os::{
        fd::AsRawFd,
        macos::fs::{FileTimesExt as _, MetadataExt as _},
        unix::fs::{FileExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    },
    path::Path,
};

use super::{Operation, Slot, Store};
use crate::format::archive;
use crate::sys::{
    fs::{Metadata, object},
    rt::Budget,
};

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
    contents: &[(String, crate::digest::B3)],
    previous: Option<&Path>,
    budget: &Budget,
) -> Option<u64> {
    let ordinal = || {
        let (base, suffix) = dir.file_name()?.to_str()?.rsplit_once('-')?;
        Some(match suffix.parse::<u32>().ok()?.checked_sub(1)? {
            0 => dir.with_file_name(base),
            n => dir.with_file_name(format!("{base}-{n}")),
        })
    };
    let adjacent = ordinal();
    let previous = adjacent.as_deref().or(previous)?;
    let files = &files[..files.len().min(ENTRIES)];
    let is_object = |(name, kind): &(OsString, fs::FileType)| kind.is_file() && object(Path::new(name));
    let has_objects = files.iter().any(is_object);
    if !has_objects
        && !files
            .iter()
            .any(|(name, kind)| kind.is_file() && Path::new(name).extension().is_none())
    {
        return None;
    }
    let _guard = hold(store, previous)?;
    let mut objects = budget.empty();
    let mut names = budget.reserve(0).ok()?;
    if has_objects {
        for (index, item) in fs::read_dir(previous).ok()?.enumerate() {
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
                objects.push((stat.len(), name, None));
            }
        }
    }
    objects.sort_unstable();
    let mut remaining = READ_BYTES;
    let mut saved = 0u64;
    let mut contents = contents.iter();
    for (name, kind) in files {
        if !kind.is_file() {
            continue;
        }
        // The seal records regular files in listing order. Keep byte comparisons for a name without a digest.
        let digest = contents
            .next()
            .and_then(|(file, digest)| (name == file.as_str()).then_some(digest));
        let filename = Path::new(name);
        let linked = filename.extension().is_none();
        if !linked && (!object(filename) || objects.is_empty()) {
            continue;
        }
        let path = dir.join(name);
        let Some((mut fresh, stat)) = plain(&path) else {
            continue;
        };
        if stat.nlink() != 1 || stat.st_flags() != 0 || stat.len() < MIN_OBJECT || stat.len() > remaining / 2 {
            continue;
        }
        if linked {
            if stat.mode() & 0o111 != 0
                && let Some(bytes) = replace(
                    operation,
                    (&path, &mut fresh, &stat),
                    &previous.join(name),
                    &mut remaining,
                )
            {
                saved = saved.saturating_add(bytes);
            }
            continue;
        }
        let first = objects.partition_point(|(length, ..)| *length < stat.len());
        // Check at most the first two names. A prior byte match can rule one out without another clone.
        for (_, candidate, matched) in objects[first..]
            .iter_mut()
            .take_while(|(length, ..)| *length == stat.len())
            .take(2)
            .filter(|(_, _, known)| known.is_none() || digest.is_none() || *known == digest)
        {
            if let Some(bytes) = replace(
                operation,
                (&path, &mut fresh, &stat),
                &previous.join(candidate.as_os_str()),
                &mut remaining,
            ) {
                *matched = digest;
                saved = saved.saturating_add(bytes);
                break;
            }
        }
    }
    Some(saved)
}

/// Keep the collector out while opening files of a settled predecessor.
fn hold(store: &Store, previous: &Path) -> Option<crate::sys::fs::Lock> {
    let run = store.clean_lock().ok()?;
    run.try_lock_shared().ok()?;
    let stat = fs::symlink_metadata(previous).ok()?;
    (stat.is_dir() && stat.modified().ok()? == crate::sys::fs::settled_time()).then(|| run.into())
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

/// Clone the open file so a change of its name cannot select a different input.
fn clone_file(source: &File, target: &Path) -> Option<()> {
    let name = CString::new(target.as_os_str().as_encoded_bytes()).ok()?;
    #[expect(unsafe_code, reason = "Darwin snapshots the open source before comparison")]
    // SAFETY: the open source is a regular file. The destination name lives throughout the call.
    let result = unsafe { libc::fclonefileat(source.as_raw_fd(), libc::AT_FDCWD, name.as_ptr(), 0) };
    (result == 0).then_some(())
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
    if before.st_flags() != 0
        || before.len() != stat.len()
        || before.dev() != stat.dev()
        || before.mode() != stat.mode()
    {
        return None;
    }
    let (group, extra, _, _) = attributes(fresh)?;
    // Bound the metadata that Darwin can copy with the data fork.
    let (source_group, source_extra, _, _) = attributes(&older)?;
    if source_group == group || source_extra != extra {
        return None;
    }
    let temporary = operation.file("object");
    clone_file(&older, &temporary)?;
    let placed = (|| {
        let (clone, copied) = plain(&temporary)?;
        let (other, cloned_extra, data, _) = attributes(&clone)?;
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
        let private = if object(path) {
            if !crate::sys::fs::equal_bytes(fresh, &clone, stat.len()).ok()? {
                return None;
            }
            0
        } else {
            clone
                .set_permissions(fs::Permissions::from_mode(copied.mode() | 0o200))
                .ok()?;
            let writer = File::options()
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&temporary)
                .ok()?;
            patch(fresh, &clone, &writer, stat.len())?;
            writer.set_permissions(copied.permissions()).ok()?;
            let (_, patched_extra, _, private) = attributes(&clone)?;
            if patched_extra != extra || private >= data {
                return None;
            }
            private
        };
        install(path, stat, &temporary, &clone)?;
        // The predecessor supplies the data fork. Charge any allocation outside that fork to the new output.
        let extra = copied.blocks().saturating_mul(512).saturating_sub(data);
        Some(
            stat.blocks()
                .saturating_mul(512)
                .saturating_sub(extra.saturating_add(private)),
        )
    })();
    if placed.is_none() {
        // The operation also removes its temporary directory if this unlink fails.
        drop(fs::remove_file(&temporary));
    }
    placed
}

/// Preserves the compiler timestamps and replaces only the private inode that supplied the data.
fn install(path: &Path, stat: &fs::Metadata, temporary: &Path, file: &File) -> Option<()> {
    let times = fs::FileTimes::new()
        .set_accessed(stat.accessed().ok()?)
        .set_modified(stat.modified().ok()?)
        .set_created(stat.created().ok()?);
    file.set_times(times).ok()?;
    let current = fs::symlink_metadata(path).ok()?;
    if !unchanged(stat, &current) {
        return None;
    }
    fs::rename(temporary, path).ok()?;
    Some(())
}

/// The open inode still has its original name, private link, and change time.
fn unchanged(original: &fs::Metadata, current: &fs::Metadata) -> bool {
    current.dev() == original.dev()
        && current.ino() == original.ino()
        && current.nlink() == 1
        && current.ctime() == original.ctime()
        && current.ctime_nsec() == original.ctime_nsec()
}

/// Copies differing 4 KiB pages to a private clone. A change to more than one eighth keeps the fresh file.
fn patch(mut fresh: &File, mut clone: &File, writer: &File, length: u64) -> Option<()> {
    const PAGE: usize = 4096;
    let (mut new, mut old) = ([0; 4 * PAGE], [0; 4 * PAGE]);
    let mut changed = 0;
    let mut offset = 0;
    while offset < length {
        let count = usize::try_from((length - offset).min(new.len() as u64)).ok()?;
        fresh.read_exact(&mut new[..count]).ok()?;
        clone.read_exact(&mut old[..count]).ok()?;
        for (index, (new, old)) in new[..count].chunks(PAGE).zip(old[..count].chunks(PAGE)).enumerate() {
            if new != old {
                changed += new.len() as u64;
                if changed > length / 8 {
                    return None;
                }
                writer.write_all_at(new, offset + (index * PAGE) as u64).ok()?;
            }
        }
        offset += count as u64;
    }
    Some(())
}

/// Read the clone group and one small extended attribute. Skip files with an ACL or more metadata.
#[expect(
    unsafe_code,
    reason = "Darwin reads file attributes into the bounded buffers supplied"
)]
fn attributes(file: &File) -> Option<(u64, [u8; 128], u64, u64)> {
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_EXTENDED_SECURITY,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_DATAALLOCSIZE,
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE | libc::ATTR_CMNEXT_CLONEID,
    };
    #[repr(C)]
    #[derive(Default)]
    struct Native {
        length: u32,
        returned: [u32; 5],
        security: [u32; 2],
        data: u64,
        private: u64,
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
        || result.returned[4] & request.forkattr != request.forkattr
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
    Some((result.group, bytes, result.data, result.private))
}

/// Protects a compressed compiler output and returns its verified content digest before its first reader.
/// A shared extent or an extra hard link keeps the compiler's original file.
pub(crate) fn compact(
    operation: &Operation,
    path: &Path,
    metadata: &fs::Metadata,
    budget: &Budget,
    slot: Option<&Slot>,
) -> Option<(fs::Metadata, crate::digest::B3)> {
    compress(operation, path, metadata, budget, slot, &[])
}

impl Slot {
    /// Apply stable names to the encoded bytes. An unavailable encoding leaves the original file for in-place edits.
    pub(crate) fn stabilize(
        &self,
        operation: &Operation,
        path: &Path,
        file: &mut File,
        budget: &Budget,
    ) -> std::io::Result<()> {
        let mut changes = archive::patches(file)?;
        if changes.is_empty() {
            return Ok(());
        }
        changes.sort_unstable_by_key(|change| change.0);
        if changes.windows(2).all(|pair| pair[0].0 + pair[0].1.len() <= pair[1].0)
            && let Some((installed, digest)) =
                compress(operation, path, &file.metadata()?, budget, Some(self), &changes)
        {
            // Only one completed compile can supply the digest. Another stamp forces a full read by the seal.
            self.archive.get_or_init(|| (Metadata::of(&installed).tuple, digest));
            return Ok(());
        }
        archive::apply(file, &changes)
    }
}

fn compress(
    operation: &Operation,
    path: &Path,
    metadata: &fs::Metadata,
    budget: &Budget,
    slot: Option<&Slot>,
    changes: &[(usize, Vec<u8>)],
) -> Option<(fs::Metadata, crate::digest::B3)> {
    let selected = matches!(path.extension().and_then(|name| name.to_str()), Some("rlib" | "rmeta"))
        || path.file_name().is_some_and(|name| name == "build_script_build");
    if !selected
        || metadata.nlink() != 1
        || metadata.st_flags() != 0
        || !(MIN_OBJECT..=READ_BYTES).contains(&metadata.len())
    {
        return None;
    }
    let (mut source, original) = plain(path)?;
    let (_, extra, allocated, private) = attributes(&source)?;
    if !unchanged(metadata, &original) || original.len() != metadata.len() || allocated == 0 || private != allocated {
        return None;
    }
    let temporary = operation.file("compressed");
    let installed = (|| {
        let previous = slot.and_then(|slot| {
            let dir = slot.previous.as_deref()?;
            if original.len() <= compression::BLOCK as u64 {
                return None;
            }
            // An open descriptor keeps the old inode alive after the collector takes its name.
            let _guard = hold(&slot.store, dir)?;
            let (file, old) = plain(&dir.join(path.file_name()?))?;
            (old.st_flags() == libc::UF_COMPRESSED
                && old.len() == original.len()
                && old.permissions().readonly()
                && attributes(&file)?.1 == extra)
                .then_some(file)
        });
        let mut buffer = compression::write(&mut source, &temporary, original.len(), budget, previous, changes)?;
        let (copy, stat) = plain(&temporary)?;
        if stat.st_flags() != libc::UF_COMPRESSED
            || stat.blocks() >= original.blocks()
            || stat.len() != original.len()
            || (stat.uid(), stat.gid()) != (original.uid(), original.gid())
            || attributes(&copy)?.1 != extra
        {
            return None;
        }
        let digest = compression::verify(&source, &copy, original.len(), &mut buffer, changes)?;
        let mut permissions = original.permissions();
        permissions.set_readonly(true);
        copy.set_permissions(permissions).ok()?;
        let installed = copy.metadata().ok()?;
        install(path, &original, &temporary, &copy)?;
        // Rename can change the inode time. A stale stamp only causes another digest read.
        let installed = copy.metadata().unwrap_or(installed);
        Some((installed, digest))
    })();
    if installed.is_none() {
        // The operation removes a temporary file that this unlink cannot remove.
        drop(fs::remove_file(&temporary));
    }
    installed
}

mod compression;
