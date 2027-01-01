//! Synchronous file calls for each host (overview §14). `sys::rt` runs them under admission.
//!
//! Errors keep their kind. A call of one path returns its error unchanged, and its caller names the path (`At`).

#[cfg(windows)]
mod acl;
mod edit;
mod flush;
mod listing;
mod lock;
mod materialize;
mod metadata;
mod observed;
#[cfg(target_os = "macos")]
pub(crate) mod reclaim;
#[cfg(target_os = "linux")]
pub(crate) use observed::sample;
pub(crate) use observed::{Change, Reply, observed, runs, seen};
mod notes;
mod sharing;
mod tree;
#[cfg(windows)]
pub(crate) use acl::{compiler_sid, dir_sid, grant, grant_as, grant_compiler, grant_read, keep, store_sid};
pub(crate) use edit::{Edit, Unreplaced, apply, apply_ordered, below, renew, replace, write_private};
pub use edit::{confined, write_below};
pub(crate) use flush::flush_behind;
#[cfg(windows)]
use flush::flush_file;
pub(crate) use flush::{ENDED, MARK, PendingFlush, parents};
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) use flush::{flush, order};
#[cfg(windows)]
pub(crate) use flush::{flush_open, flush_published};
pub use listing::{Entries, Entry, Iter, Paths};
pub(crate) use listing::{Unsorted, list, listing};
pub(crate) use lock::interrupt_lock;
#[cfg(unix)]
pub(crate) use lock::lock_interrupts;
#[cfg(unix)]
pub(crate) use lock::wait_until;
pub use lock::{Lock, lock_file};
pub(crate) use lock::{
    LockFile, WORKSPACE_LOCK, WORKSPACE_WAIT, held, lock, open_lock, operation_lock, owned, try_lock, wait_lock,
    wait_lock_until, wait_workspace, waited, workspace_lock,
};
#[cfg(windows)]
use lock::{TRY_EXCLUSIVE, lock_byte};
pub(crate) use materialize::{
    Holder, even, materialize, materialize_directory, publish_directory, recover_directory, seal, share,
};
use metadata::tuple;
pub use metadata::{EntryKind, Metadata, Stat, Tuple};
pub(crate) use metadata::{
    Partial, RACY_NS, Started, change_now, changes_from, digest, kind, metadata, nanos, read, start_read,
};
pub(crate) use notes::{
    DIGEST_NOTES, MATERIALIZED_NOTES, PROBE_NOTES, TYPE_NOTES, checked, fetched, keep_fetched, note_fetched, note_of,
    note_probe, noted, noted_this_boot, noting, probed, read_fetched,
};
use notes::{digest_note, note, write_note};
#[cfg(feature = "editor")]
pub(crate) use notes::{fetched_at, note_types, type_payload};
pub(crate) use sharing::rename_unheld;
#[cfg(windows)]
pub(crate) use sharing::{Sharing, replace_readonly, unheld};
#[cfg(target_os = "linux")]
pub(crate) use tree::clone_into;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) use tree::cloned;
pub(crate) use tree::rename_over;
use tree::write_new;
pub(crate) use tree::{
    DraftSources, OUTSIDE, WorkspaceCopy, checkout, collapse, copy, copy_candidate, copy_stored, copy_workspace,
    entries, equal_bytes, git_dir, link_entry, mirror, place, publish_indexes, relative, stamp,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tree::{NEW, SWAP, rename_flagged};
#[cfg(target_os = "macos")]
pub(crate) use tree::{clone_dir, separate};

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use crate::{
    digest::{self},
    format::native,
};

/// The path of a file effect in its error, so a diagnostic such as SR5002 names the file that failed.
pub(crate) trait At<T> {
    fn at(self, path: &Path) -> io::Result<T>;
}

impl<T> At<T> for io::Result<T> {
    fn at(self, path: &Path) -> io::Result<T> {
        self.map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
    }
}

/// Check presence without reading metadata. The tracer records the kind of lookup that the caller makes.
#[cfg(unix)]
pub(crate) fn access(path: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: the path ends with a NUL byte.
    #[expect(unsafe_code, reason = "check existence with F_OK")]
    if unsafe { libc::access(path.as_ptr(), libc::F_OK) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Opens a regular file once, with its metadata. A link or another file kind gives `None`.
pub(crate) fn open_regular(path: &Path) -> io::Result<Option<(fs::File, fs::Metadata)>> {
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // A named pipe that replaced the file must not wait for a writer.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
        // Open a directory too, so its type is checked on the same handle.
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
    }
    let file = match options.open(path) {
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Ok(None),
        file => file?,
    };
    let metadata = file.metadata()?;
    Ok(metadata.is_file().then_some((file, metadata)))
}

/// The cache directory tag (<https://bford.info/cachedir/>): backup tools skip each directory that holds it.
const CACHEDIR_TAG: &str = "CACHEDIR.TAG";
const TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55\n\
# This file is a cache directory tag created by subrosa.\n\
# For information about cache directory tags, see https://bford.info/cachedir/\n";

/// Adds a missing cache directory tag to `dir`.
pub(crate) fn tag(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir.join(CACHEDIR_TAG)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => write_whole(dir, CACHEDIR_TAG, TAG),
        found => found.map(drop),
    }
}

/// Writes the file `name` in `dir` through a [`unique`] temporary file and a rename, so a reader sees the old file or
/// the new one.
pub(crate) fn write_whole(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temporary = unique(&dir.join(name));
    let written = fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, dir.join(name)));
    if written.is_err() {
        fs::remove_file(&temporary).unwrap_or_default();
    }
    written
}

/// A temporary name beside `path` that no other writer takes.
pub(crate) fn unique(path: &Path) -> PathBuf {
    static NAMES: AtomicU64 = AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(
        ".{}.{}",
        std::process::id(),
        NAMES.fetch_add(1, Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

/// Whether `name` is a temporary name of [`unique`], which a killed writer leaves behind.
pub(crate) fn temporary(name: &str) -> bool {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let mut parts = name.rsplitn(3, '.');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(count), Some(process), Some(base)) => !base.is_empty() && number(process) && number(count),
        _ => false,
    }
}

pub(crate) fn real(path: &Path) -> io::Result<PathBuf> {
    Ok(plain(fs::canonicalize(path)?))
}

/// The real path of `path`. An entry that is gone takes the real path of its directory. `None` when that is gone too.
pub(crate) fn real_name(path: &Path) -> Option<PathBuf> {
    match real(path) {
        Ok(real) => Some(real),
        Err(_) => Some(real(path.parent()?).ok()?.join(path.file_name()?)),
    }
}

/// The form of the absolute path `path` outside the private places of a run, when a link or a `..` below a directory of
/// the run leads there. `own` holds for each path of those directories, and `private` for each path of those places. A
/// link at the end of `path` counts with `follow`. A later link on the form stays in it, because it is an input too.
/// `None` when the path stays private, and past 40 links, where Linux ends a lookup.
pub(crate) fn led(
    path: &Path,
    follow: bool,
    own: impl Fn(&Path) -> bool,
    private: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    use std::path::Component;
    let parts = |path: &Path| -> Vec<std::ffi::OsString> {
        (path.components().rev().filter(|part| *part != Component::CurDir))
            .map(|part| part.as_os_str().to_owned())
            .collect()
    };
    if !own(path) {
        return None;
    }
    // The place with no link, and the parts after it, the next one last.
    let (mut place, mut rest, mut links) = (PathBuf::new(), parts(path), 0);
    while let Some(part) = rest.pop() {
        let mut moved = part == "..";
        if moved {
            place.pop();
        } else {
            place.push(&part);
            if (follow || !rest.is_empty())
                && own(&place)
                && let Ok(link) = fs::read_link(&place)
            {
                links += 1;
                if links > 40 {
                    return None;
                }
                place.pop();
                rest.extend(parts(&plain(link)));
                moved = true;
            }
        }
        if moved && rest.last().is_none_or(|next| next != "..") {
            let form = rest.iter().rev().fold(place.clone(), |form, part| form.join(part));
            if !private(&form) {
                return Some(form);
            }
        }
    }
    None
}

/// The extended form `\\?\` of an absolute path, which keeps the trailing spaces and dots of a name.
#[cfg(windows)]
pub(crate) fn verbatim(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_owned();
    };
    if text.starts_with(r"\\?\") || text.starts_with(r"\\.\") {
        return path.to_owned();
    }
    let native = text.contains('/').then(|| text.replace('/', r"\"));
    let text = native.as_deref().unwrap_or(text);
    match text.strip_prefix(r"\\") {
        Some(rest) if rest.starts_with(['?', '.']) => PathBuf::from(text),
        Some(share) => PathBuf::from(format!(r"\\?\UNC\{share}")),
        None => PathBuf::from(format!(r"\\?\{text}")),
    }
}

/// `path` without the `\\?\` prefix of a Windows drive path, which `fs::canonicalize` adds.
pub(crate) fn plain(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    if let Some(drive) = path.as_os_str().as_encoded_bytes().strip_prefix(br"\\?\")
        && drive.get(1) == Some(&b':')
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let units: Vec<u16> = path.as_os_str().encode_wide().skip(4).collect();
        return PathBuf::from(std::ffi::OsString::from_wide(&units));
    }
    path
}

/// The opened path with its NT device name, for Windows trace exclusions.
#[cfg(windows)]
pub(crate) fn device_path(path: &Path) -> io::Result<PathBuf> {
    use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_OPENED, GetFinalPathNameByHandleW, VOLUME_NAME_NT,
    };
    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let mut units = [0; 4096];
    // SAFETY: the open file stays live, and the buffer holds the specified number of UTF-16 units.
    #[expect(unsafe_code, reason = "a foreign call")]
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            units.as_mut_ptr(),
            4096,
            FILE_NAME_OPENED | VOLUME_NAME_NT,
        )
    } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    if len >= units.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the native path is too long",
        ));
    }
    Ok(std::ffi::OsString::from_wide(&units[..len]).into())
}

/// `path` with the 8.3 short name of each part that has one, as `GetShortPathNameW` gives it. A tool can name a file
/// so, such as the feature probes of aws-lc-sys under `cl.exe`.
#[cfg(windows)]
pub(crate) fn short_path(path: &Path) -> io::Result<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut units = [0; 4096];
    // SAFETY: the name ends with a NUL, and the buffer holds the specified number of UTF-16 units.
    #[expect(unsafe_code, reason = "a foreign call")]
    let len = unsafe { GetShortPathNameW(wide.as_ptr(), units.as_mut_ptr(), 4096) } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    if len >= units.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the short path is too long"));
    }
    Ok(std::ffi::OsString::from_wide(&units[..len]).into())
}

/// `path` with each `.` and each `..` that follows a name removed.
pub(crate) fn normal(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if normal.file_name().is_some() => {
                normal.pop();
            }
            component => normal.push(component),
        }
    }
    normal
}

/// The bytes of `path` as a record of a trace spells them, with `/` for each separator on Windows.
pub(crate) fn slashed_bytes(path: &Path) -> std::borrow::Cow<'_, [u8]> {
    let bytes = native::bytes(path.as_os_str());
    #[cfg(windows)]
    let bytes = bytes
        .iter()
        .map(|&byte| if byte == b'\\' { b'/' } else { byte })
        .collect::<Vec<_>>()
        .into();
    bytes
}

/// A path with one separator between components. Windows uses `/` in this spelling.
pub(crate) fn slashed(dir: &Path) -> String {
    let path: PathBuf = dir.components().collect();
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// The size of the filesystem that holds `path`, and its bytes that a process with no privilege can still write.
pub fn free(path: &Path) -> io::Result<(u64, u64)> {
    let (size, left) = volume(path)?;
    #[cfg(test)]
    let left = match &*FREE.lock() {
        Some((at, free)) if at == path => *free,
        _ => left,
    };
    Ok((size, left))
}

/// The free bytes that [`free`] gives for one path in a unit test.
#[cfg(test)]
pub(crate) static FREE: super::rt::Mutex<Option<(PathBuf, u64)>> = super::rt::Mutex::new(None);

#[cfg(unix)]
fn volume(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path is a NUL-terminated string, and `stat` has room for the record that the call writes.
    #[expect(unsafe_code, reason = "a foreign call: the free space of a filesystem")]
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call returned 0, so it wrote the record.
    #[expect(unsafe_code, reason = "the record that the foreign call wrote")]
    let stat = unsafe { stat.assume_init() };
    // A field of the record is narrower than 64 bits on some hosts.
    fn wide(value: impl Into<u64>) -> u64 {
        value.into()
    }
    let fragment = wide(stat.f_frsize);
    Ok((
        wide(stat.f_blocks).saturating_mul(fragment),
        wide(stat.f_bavail).saturating_mul(fragment),
    ))
}

#[cfg(windows)]
fn volume(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let (mut available, mut total) = (0u64, 0u64);
    // SAFETY: `wide` is a NUL-terminated wide string, and both counts live across the call.
    #[expect(unsafe_code, reason = "a foreign call: the free space of a volume")]
    let done = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &raw mut available, &raw mut total, std::ptr::null_mut()) };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((total, available))
}

/// The native identity of one allocation on its volume.
#[cfg(unix)]
pub type FileId = (u64, u64);
/// The volume and file identifiers, including the 128-bit ID of a Dev Drive file.
#[cfg(windows)]
pub type FileId = (u32, u64, u64, [u8; 16]);

/// The allocated bytes, native identity, and number of links of this entry.
/// If a Windows filesystem cannot supply this information, its logical length is an estimate. It grants no refund.
pub fn physical(path: &Path, metadata: &fs::Metadata) -> (u64, Option<FileId>, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        (
            metadata.blocks().saturating_mul(512),
            Some((metadata.dev(), metadata.ino())),
            metadata.nlink(),
        )
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
        let measured = || {
            let (file, info) = information(path, FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).ok()?;
            let bytes = allocated(&file, metadata).ok()?;
            let id = file_identity(&file, &info).ok();
            Some((bytes, id, u64::from(info.nNumberOfLinks)))
        };
        measured().unwrap_or((metadata.len(), None, 0))
    }
}

pub(crate) fn allocated(file: &fs::File, metadata: &fs::Metadata) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = file;
        Ok(metadata.blocks().saturating_mul(512))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
        };
        let _ = metadata;
        let mut disk = FILE_STANDARD_INFO::default();
        let size = u32::try_from(size_of::<FILE_STANDARD_INFO>()).map_err(io::Error::other)?;
        // SAFETY: the file owns the handle. The output has the type and length of the requested class.
        #[expect(unsafe_code, reason = "Windows file allocation query")]
        if unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileStandardInfo, (&raw mut disk).cast(), size) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        u64::try_from(disk.AllocationSize).map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

/// Removes `path` and each entry below it, also a read-only file. A removal changes no other name of a file, though
/// on Windows the names of a file share its read-only attribute. On Windows a removal waits for a file that another
/// process holds for a moment, and an entry that another process removes during the walk counts as removed. The walk
/// names each entry in the form `\\?\`, so a name that the Win32 rules change, such as `sub `, names its own entry.
///
/// # Errors
/// The first file error of the removal, and `NotFound` when `path` is gone before the call.
pub fn remove_protected(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if let Ok(path) = std::path::absolute(path).map(|path| verbatim(&path))
        && let Ok(metadata) = fs::symlink_metadata(&path)
    {
        let path = path.as_path();
        // The link of a slot is a junction, which a removal of a directory removes.
        if metadata.is_symlink() {
            return gone(
                unheld(|| vanished(fs::remove_dir(path))).or_else(|_| unheld(|| vanished(fs::remove_file(path)))),
            );
        }
        if metadata.is_dir() {
            let entries = match vanished(fs::read_dir(path)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                entries => entries?,
            };
            for entry in entries {
                match entry {
                    Ok(entry) => gone(remove_protected(&entry.path()))?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            return gone(unheld(|| vanished(fs::remove_dir(path))));
        }
        // `fs::remove_file` removes a read-only file with no change to it, where the volume deletes with POSIX
        // semantics (NTFS). On another volume, the attribute goes first, only from a file that has no other name.
        return match unheld(|| vanished(fs::remove_file(path))) {
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    && information(path, 0).is_ok_and(|(_, info)| info.nNumberOfLinks == 1) =>
            {
                gone(fs::set_permissions(path, writable(metadata.permissions())))?;
                gone(unheld(|| vanished(fs::remove_file(path))))
            }
            removed => gone(removed),
        };
    }
    match vanished(fs::symlink_metadata(path)) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => vanished(fs::remove_file(path)),
        Err(error) => Err(error),
    }
}

/// `result` of a call on an entry that another process can remove at the same time, with such an entry `NotFound`.
/// Windows refuses each open of an entry whose removal began with `ERROR_ACCESS_DENIED` until its remover closes it
/// (`STATUS_DELETE_PENDING`). std can then look the name up again and find no entry. Each other refusal, such as that
/// of a DACL, stays. It reads the NT status of the last call of the thread, so it runs at once after the call.
pub(crate) fn vanished<T>(result: io::Result<T>) -> io::Result<T> {
    #[cfg(windows)]
    if let Err(error) = &result
        && error.kind() == io::ErrorKind::PermissionDenied
        && removing()
    {
        return Err(io::Error::new(io::ErrorKind::NotFound, error.to_string()));
    }
    result
}

/// Whether the last NT status of this thread names an entry whose removal began or ended ([`vanished`]).
#[cfg(windows)]
#[expect(unsafe_code, reason = "reads the last NT status of this thread")]
fn removing() -> bool {
    use windows_sys::Win32::Foundation::{
        STATUS_DELETE_PENDING, STATUS_NO_SUCH_FILE, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
    };
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn RtlGetLastNtStatus() -> i32;
    }
    // SAFETY: the call reads a field of the block of this thread.
    let status = unsafe { RtlGetLastNtStatus() };
    [
        STATUS_DELETE_PENDING,
        STATUS_OBJECT_NAME_NOT_FOUND,
        STATUS_OBJECT_PATH_NOT_FOUND,
        STATUS_NO_SUCH_FILE,
    ]
    .contains(&status)
}

#[cfg(windows)]
fn gone(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(crate) fn writable(mut permissions: fs::Permissions) -> fs::Permissions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    #[cfg(windows)]
    #[expect(
        clippy::permissions_set_readonly_false,
        reason = "Windows clears the read-only attribute only, and gives no write access to others"
    )]
    permissions.set_readonly(false);
    permissions
}

/// Creates `path` read-only, so no write reaches it after its publication. Its handle writes until it closes.
pub(crate) fn create_read_only(path: &Path, executable: bool) -> io::Result<fs::File> {
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if executable { 0o555 } else { 0o444 });
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _ = executable;
        options.attributes(windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY);
    }
    options.open(path)
}

pub(crate) fn object(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "o")
}

/// Makes an output read-only, and gives whether it flushed the file. A file with another name gets its own file, a
/// clone or a copy, when a later write can reach it through that name:
/// - The output of a build-script run (`run`) can be a hard link to a file of the user.
/// - On Windows, the names of a file share one DACL and one read-only attribute. The grant of a slot then gives write
///   access to a sealed output, or the protection of the output refuses rustc its slot file.
/// - rustc checks that each reused Mac object stays writable.
///
/// Each other file keeps its read-only hard link. Its other name is a work product of an incremental slot, which rustc
/// never writes in place. A copy would lose the name that the split debug directory keeps (`store::keep_split`).
/// Windows flushes the file here because a later reader can deny write sharing.
/// The seal never gives a released output a new file under its name: consumers read that name from the release on,
/// and on Windows a name in its rename gives no file to the check of rustc. The other name goes instead
/// (`separate_names`).
pub(crate) fn protect(path: &Path, metadata: &fs::Metadata, run: bool) -> io::Result<bool> {
    let copied = (run || cfg!(windows) || cfg!(target_os = "macos") && object(path)) && links(path, metadata)? > 1;
    if copied {
        // `copy` writes over a file that exists, so a taken temporary name is an error.
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".sr-{}", std::process::id()));
        let temporary = path.with_file_name(name);
        if fs::symlink_metadata(&temporary).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the temporary name of a file of its own names a file",
            ));
        }
        copy(path, &temporary)?;
        // A clone keeps the modification time, and so does a copy of Windows. A copy of Linux takes it here.
        #[cfg(unix)]
        fs::set_times(&temporary, fs::FileTimes::new().set_modified(metadata.modified()?))?;
        #[cfg(windows)]
        let replaced = if metadata.permissions().readonly() {
            sharing::replace_readonly(&temporary, path)
        } else {
            fs::rename(&temporary, path)
        };
        #[cfg(unix)]
        let replaced = fs::rename(&temporary, path);
        replaced?;
    }
    #[cfg(windows)]
    flush_file(path)?;
    let mut permissions = metadata.permissions();
    if copied || !permissions.readonly() {
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions)?;
    }
    Ok(cfg!(windows))
}

/// Gives each other name of the released output `path` a file of its own, a copy, and leaves `path` on its file.
/// rustc links a released `.rmeta` into its incremental slot after the release. That work product is the other name.
/// Only the compile of its unit reads it, and that compile ended before the seal. The copy is writable, as a take
/// makes a file of the slot (`store::slot`), and takes the access rules of the directory of the slot. So the next take
/// keeps it. NTFS gives a file at most 1,023 names, which bounds the list.
#[cfg(windows)]
#[expect(unsafe_code, reason = "lists the names of a file, which std has no call for")]
pub(crate) fn separate_names(path: &Path) -> io::Result<()> {
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_HANDLE_EOF, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{FindClose, FindFirstFileNameW, FindNextFileNameW, GetVolumePathNameW},
    };
    /// The UTF-16 units of a path, a name, or a volume of Windows, at most.
    const UNITS: u32 = 32_768;
    /// The names of one file on NTFS, at most.
    const NAMES: usize = 1_023;
    let own = fs::canonicalize(path)?;
    let wide: Vec<u16> = own.as_os_str().encode_wide().chain([0]).collect();
    let text = |units: &[u16]| OsString::from_wide(&units[..units.iter().position(|&unit| unit == 0).unwrap_or(0)]);
    let mut buffer = vec![0u16; UNITS as usize];
    // SAFETY: the input ends with a zero, and the output has the length that the call takes.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), buffer.as_mut_ptr(), UNITS) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let volume = PathBuf::from(text(&buffer));
    let mut names = Vec::new();
    let mut length = UNITS;
    // SAFETY: as above. Each name is a path below the root of the volume.
    let find = unsafe { FindFirstFileNameW(wide.as_ptr(), 0, &raw mut length, buffer.as_mut_ptr()) };
    if find == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let listed = loop {
        names.push(text(&buffer));
        if names.len() > NAMES {
            break Err(io::Error::other("a file has more names than NTFS gives one file"));
        }
        length = UNITS;
        // SAFETY: the search is open, and the output has the length that the call takes.
        if unsafe { FindNextFileNameW(find, &raw mut length, buffer.as_mut_ptr()) } == 0 {
            let error = io::Error::last_os_error();
            break match error.raw_os_error() == i32::try_from(ERROR_HANDLE_EOF).ok() {
                true => Ok(()),
                false => Err(error),
            };
        }
    };
    // SAFETY: the search is open, and nothing uses it after its close. A close that fails keeps one handle of this
    // process until its exit, and the list is whole, so its result counts for nothing.
    let _ = unsafe { FindClose(find) };
    listed?;
    for name in names {
        // The compile that made the slot name ended before the seal, so each name exists. A name that is not found
        // shows a wrong join of the volume and the name, and its error returns.
        let other = volume.join(Path::new(&name).strip_prefix("\\").unwrap_or_else(|_| Path::new(&name)));
        if fs::canonicalize(&other)? == own {
            continue;
        }
        let mut temporary = other.file_name().unwrap_or_default().to_owned();
        temporary.push(format!(".sr-{}", std::process::id()));
        let temporary = other.with_file_name(temporary);
        copy(path, &temporary)?;
        fs::set_permissions(&temporary, writable(fs::metadata(&temporary)?.permissions()))?;
        sharing::replace_readonly(&temporary, &other)?;
    }
    Ok(())
}

pub(crate) fn links(path: &Path, metadata: &fs::Metadata) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        Ok(metadata.nlink())
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        information(path, 0).map(|(_, info)| u64::from(info.nNumberOfLinks))
    }
}

/// Sets the modification time of `dir`, a directory or a file, to [`settled_time`], as the Nix store does, so a stamp
/// of it is never racy. Do not settle an output file: a debug map records the time of each object, and lldb ignores an
/// object whose time changed.
pub(crate) fn settle(dir: &Path) -> io::Result<()> {
    fs::set_times(dir, fs::FileTimes::new().set_modified(settled_time()))
}

pub(crate) fn settled_time() -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)
}

/// A file in `dir` with no name (`O_TMPFILE`), which takes its name only at [`link_unnamed`], so it needs no unlink.
/// `None` when the volume of `dir` makes no such file, or `/proc` gives no path to its descriptor.
#[cfg(target_os = "linux")]
pub(crate) fn unnamed(dir: &Path) -> io::Result<Option<fs::File>> {
    use std::os::unix::fs::OpenOptionsExt;
    static PROC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*PROC.get_or_init(|| Path::new("/proc/self/fd").is_dir()) {
        return Ok(None);
    }
    match fs::File::options().write(true).custom_flags(libc::O_TMPFILE).open(dir) {
        Ok(file) => Ok(Some(file)),
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::EOPNOTSUPP | libc::EISDIR | libc::EINVAL)
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Gives the file `file` of [`unnamed`] the name `path`, which must not exist.
#[cfg(target_os = "linux")]
pub(crate) fn link_unnamed(file: &fs::File, path: &Path) -> io::Result<()> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    let source = std::ffi::CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(io::Error::other)?;
    let target = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: both paths end with a NUL and live through the call.
    #[expect(unsafe_code, reason = "a foreign call")]
    let linked = unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::AT_SYMLINK_FOLLOW,
        )
    };
    match linked {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn settled(file: &fs::File) -> io::Result<()> {
    file.set_modified(settled_time())
}

/// Points `link` at `target`: a symbolic link on Unix, or a junction on Windows. A `new` link has no link to replace.
pub(crate) fn relink(target: &Path, link: &Path, new: bool) -> io::Result<()> {
    // A link that does not go makes the new link fail.
    #[cfg(unix)]
    if !new {
        fs::remove_file(link).unwrap_or_default();
    }
    #[cfg(windows)]
    if !new {
        fs::remove_dir(link).unwrap_or_default();
    }
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let linked = junction(target, link);
    linked
}

/// Makes `link` a junction to the directory `target`: a new directory with a mount-point reparse point. The point names
/// the target twice: as an NT path, `\??\<path>`, and as people write it.
#[cfg(windows)]
fn junction(target: &Path, link: &Path) -> io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};

    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
        System::IO::DeviceIoControl,
    };
    /// `IO_REPARSE_TAG_MOUNT_POINT` and `FSCTL_SET_REPARSE_POINT` of the Windows SDK.
    const MOUNT_POINT: u32 = 0xA000_0003;
    const SET_REPARSE_POINT: u32 = 0x0009_00A4;
    let wide: Vec<u16> = std::path::absolute(target)?.as_os_str().encode_wide().collect();
    let print = wide.strip_prefix(&[92, 92, 63, 92]).unwrap_or(&wide);
    let substitute: Vec<u16> = [92, 63, 63, 92].iter().chain(print).copied().collect();
    let long = || io::Error::other("the target of a junction is too long");
    let size = |units: usize| u16::try_from(units * 2).map_err(|_| long());
    let (named, printed) = (size(substitute.len())?, size(print.len())?);
    // The offsets and lengths of both names, then each name with its NUL.
    let data = u16::try_from(8 + usize::from(named) + usize::from(printed) + 4).map_err(|_| long())?;
    let mut buffer = Vec::with_capacity(8 + usize::from(data));
    buffer.extend_from_slice(&MOUNT_POINT.to_le_bytes());
    for value in [data, 0, 0, named, named + 2, printed] {
        buffer.extend_from_slice(&value.to_le_bytes());
    }
    for unit in substitute.iter().chain(&[0]).chain(print).chain(&[0]) {
        buffer.extend_from_slice(&unit.to_le_bytes());
    }
    let length = u32::try_from(buffer.len()).map_err(|_| long())?;
    fs::create_dir(link)?;
    let flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;
    let made = (fs::File::options().write(true).custom_flags(flags).open(link)).and_then(|dir| {
        let mut returned = 0;
        // SAFETY: `dir` owns an open directory handle through return. `buffer` holds `length` bytes of a complete
        // mount-point reparse buffer. The call only reads it. No output buffer is given.
        #[expect(unsafe_code, reason = "a foreign call")]
        let set = unsafe {
            DeviceIoControl(
                dir.as_raw_handle(),
                SET_REPARSE_POINT,
                buffer.as_ptr().cast(),
                length,
                std::ptr::null_mut(),
                0,
                &raw mut returned,
                std::ptr::null_mut(),
            )
        };
        if set == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    });
    if made.is_err() {
        fs::remove_dir(link).unwrap_or_default();
    }
    made
}

/// The ID of this boot of the host in 16 hex digits, or `None` when the host gives none. The page cache of a boot keeps
/// the written bytes after their writer dies, so a record of this boot needs no flush before a read.
#[must_use]
pub fn boot() -> Option<&'static str> {
    static BOOT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    BOOT.get_or_init(|| {
        let hex: String = (boot_text()?.chars())
            .filter(char::is_ascii_hexdigit)
            .take(16)
            .collect();
        (hex.len() == 16).then(|| hex.to_ascii_lowercase())
    })
    .as_deref()
}

/// A new operation ID, which names private files and their events.
pub(crate) fn operation_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{:x}-{:x}-{:x}",
        boot().unwrap_or("0"),
        nanos(std::time::SystemTime::now()),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(target_os = "linux")]
fn boot_text() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()
}

#[cfg(target_os = "macos")]
fn boot_text() -> Option<String> {
    let mut text = [0u8; 64];
    let mut len = text.len();
    // SAFETY: `sysctlbyname` writes at most `len` bytes into `text` and sets `len` to the bytes that it wrote.
    #[expect(unsafe_code, reason = "a foreign call")]
    let read = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            text.as_mut_ptr().cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (read == 0).then(|| String::from_utf8_lossy(&text[..len.min(text.len())]).into_owned())
}

/// The `BootId` of `KUSER_SHARED_DATA`, which the kernel maps read-only at `0x7FFE_0000` in each process. The loader
/// counts each boot in it since Windows 10. 0 is no count.
#[cfg(windows)]
fn boot_text() -> Option<String> {
    // SAFETY: the kernel maps the page for the life of each process, and `BootId` is an aligned `u32` at `0x2C4`.
    #[expect(unsafe_code, reason = "a read of the page that the kernel shares")]
    let id = unsafe { std::ptr::with_exposed_provenance::<u32>(0x7FFE_02C4).read_volatile() };
    (id != 0).then(|| format!("{id:016x}"))
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
const fn boot_text() -> Option<String> {
    None
}

/// Starts a process that subrosa does not wait for, and gives `true` in it and `false` in subrosa. The child closes
/// each descriptor but `kept`, forks, and exits, and subrosa reaps it. So a program that replaces subrosa (`sr run`)
/// inherits no child that its wait for any child would reap. When subrosa continues, no other process holds a
/// descriptor or a lock of subrosa. The child leaves the trace of an outer tracer before it forks
/// (`sys::tracer::Leave`), so the grandchild, which can outlive that trace, writes no record.
///
/// # Safety
///
/// The grandchild has one thread and a copy of the memory of subrosa. It makes only async-signal-safe calls, on memory that
/// subrosa prepared, allocates nothing, and ends with `_exit`.
#[cfg(unix)]
#[expect(unsafe_code, reason = "fork, and the foreign calls of each process")]
pub(crate) unsafe fn detach<const N: usize>(mut kept: [i32; N]) -> io::Result<bool> {
    kept.sort_unstable();
    let mut inherited = Inherited::new()?;
    let tracer = crate::sys::tracer::Leave::find();
    // SAFETY: the child makes only async-signal-safe calls, and exits or returns into the grandchild.
    let child = unsafe { libc::fork() };
    match child {
        -1 => Err(io::Error::last_os_error()),
        // SAFETY: as above. The exit status of the child tells subrosa whether the grandchild started.
        0 => unsafe {
            tracer.leave(None);
            inherited.close(&kept);
            match libc::fork() {
                0 => Ok(true),
                started => libc::_exit(i32::from(started == -1)),
            }
        },
        _ => {
            let mut status = 0;
            // SAFETY: `waitpid` writes the status of the child that it reaps into `status`.
            while unsafe { libc::waitpid(child, &raw mut status, 0) } == -1 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
            match libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
                true => Ok(false),
                false => Err(io::Error::other("the detached process did not start")),
            }
        }
    }
}

#[cfg(unix)]
#[expect(unsafe_code, reason = "a foreign call")]
pub(crate) fn descriptor_limit() -> io::Result<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes into the given struct.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(limit.rlim_cur)
}

/// The count of the descriptor slots of subrosa, at least its open descriptors, from the bytes of their list. 0 when the
/// host gives no list.
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "a foreign call")]
pub(crate) fn open_descriptors() -> usize {
    // SAFETY: with no buffer, `proc_pidinfo` gives the bytes that the list of open descriptors needs.
    let bytes = unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    usize::try_from(bytes).unwrap_or(0) / size_of::<libc::proc_fdinfo>()
}

/// What a child after `fork` needs to close each descriptor that it inherited. subrosa makes it before the fork, because the
/// child allocates nothing.
#[cfg(unix)]
struct Inherited {
    limit: i32,
    /// Room for the list of the open descriptors of the child, so it closes no number up to a limit that can be a
    /// million.
    #[cfg(target_os = "macos")]
    listed: Vec<libc::proc_fdinfo>,
}

#[cfg(unix)]
impl Inherited {
    fn new() -> io::Result<Self> {
        Ok(Self {
            limit: i32::try_from(descriptor_limit()?).unwrap_or(i32::MAX),
            // Room for 64 more descriptors, which other threads can open before the fork.
            #[cfg(target_os = "macos")]
            listed: Vec::with_capacity(open_descriptors() + 64),
        })
    }

    /// Closes each descriptor but `kept`, which is sorted. When `close_range` (Linux 5.9) or the list of macOS fails,
    /// it closes each number up to the limit.
    ///
    /// # Safety
    ///
    /// Only a child after `fork` calls it, because it closes descriptors that it does not own. It makes only
    /// async-signal-safe calls, and it allocates nothing.
    #[expect(
        unsafe_code,
        reason = "it closes descriptors that it does not own, through foreign calls"
    )]
    unsafe fn close(&mut self, kept: &[i32]) {
        // SAFETY: each call takes plain numbers or the room that `new` made, and the caller owns each descriptor of the
        // process. `proc_pidinfo` makes one system call.
        unsafe {
            #[cfg(target_os = "linux")]
            let closed = {
                let mut first = 0;
                let mut closed = true;
                for &descriptor in kept {
                    if first < descriptor && libc::syscall(libc::SYS_close_range, first, descriptor - 1, 0) != 0 {
                        closed = false;
                        break;
                    }
                    first = descriptor + 1;
                }
                closed && libc::syscall(libc::SYS_close_range, first, u32::MAX, 0) == 0
            };
            #[cfg(target_os = "macos")]
            let closed = {
                let room = self.listed.spare_capacity_mut();
                let bytes = i32::try_from(size_of_val(room)).unwrap_or(i32::MAX);
                let pid = libc::getpid();
                let given = libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, room.as_mut_ptr().cast(), bytes);
                // A list that fills its room can miss a descriptor.
                let complete = given > 0 && given < bytes;
                if complete {
                    let listed = usize::try_from(given).unwrap_or(0) / size_of::<libc::proc_fdinfo>();
                    for info in &room[..listed] {
                        let descriptor = info.assume_init_ref().proc_fd;
                        if !kept.contains(&descriptor) {
                            libc::close(descriptor);
                        }
                    }
                }
                complete
            };
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let closed = false;
            if !closed {
                for descriptor in (0..self.limit).filter(|descriptor| !kept.contains(descriptor)) {
                    libc::close(descriptor);
                }
            }
        }
    }
}

/// The bytes of `path` with each ASCII letter in lower case. APFS and NTFS ignore case by default, so two paths of one
/// fold can name one file. Each name that subrosa gives a final file holds ASCII letters only (a crate name).
pub(crate) fn folded(path: &Path) -> Vec<u8> {
    path.as_os_str().as_encoded_bytes().to_ascii_lowercase()
}

/// The native identity and change time of an editor input. A link lookup follows only its parent directories.
pub(crate) fn document(path: &Path, follow: bool) -> io::Result<(crate::format::trace::Identity, i64)> {
    #[cfg(unix)]
    {
        use crate::format::trace::Identity;
        let metadata = if follow {
            fs::metadata(path)?
        } else {
            fs::symlink_metadata(path)?
        };
        let (volume, inode, _, _, changed, _) = metadata::tuple(&metadata);
        if inode == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the filesystem supplied no inode",
            ));
        }
        Ok((Identity::unix(volume, inode), changed))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
        let flags = FILE_FLAG_BACKUP_SEMANTICS | if follow { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
        let (file, _) = information(path, flags)?;
        document_file(&file)
    }
}

#[cfg(windows)]
pub(crate) fn document_file(file: &fs::File) -> io::Result<(crate::format::trace::Identity, i64)> {
    let id = full_id(file)?;
    if id.FileId.Identifier == [0; 16] {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the filesystem supplied no full file ID",
        ));
    }
    Ok((
        crate::format::trace::Identity {
            volume: id.VolumeSerialNumber,
            file: id.FileId.Identifier,
        },
        metadata::basic(file)?.ChangeTime,
    ))
}

/// Whether `one` and `two` name one file. A path that does not open names no file.
pub(crate) fn same(one: &Path, two: &Path) -> bool {
    #[cfg(unix)]
    let identity = |path: &Path| {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).map(|metadata| (metadata.dev(), metadata.ino()))
    };
    #[cfg(windows)]
    let identity = |path: &Path| {
        let (file, info) = information(path, 0)?;
        file_identity(&file, &info)
    };
    identity(one).is_ok_and(|one| identity(two).is_ok_and(|two| one == two))
}

/// Whether `path` names the open `file`, by the identity of [`same`].
pub(crate) fn names(path: &Path, file: &fs::File) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let identity = |metadata: fs::Metadata| (metadata.dev(), metadata.ino());
        fs::metadata(path).is_ok_and(|named| file.metadata().is_ok_and(|held| identity(named) == identity(held)))
    }
    #[cfg(windows)]
    {
        let named = information(path, 0).and_then(|(named, info)| file_identity(&named, &info));
        let held = handle_information(file).and_then(|info| file_identity(file, &info));
        named.is_ok_and(|named| held.is_ok_and(|held| named == held))
    }
}

/// Identifies an open file on its volume, including the full file ID on ReFS.
#[cfg(windows)]
fn file_identity(
    file: &fs::File,
    info: &windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION,
) -> io::Result<FileId> {
    // FAT and some SMB servers give only the 64-bit index.
    let id = full_id(file).unwrap_or_default();
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if index == 0 && id.FileId.Identifier == [0; 16] {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the filesystem supplied no file identity",
        ));
    }
    Ok((
        info.dwVolumeSerialNumber,
        index,
        id.VolumeSerialNumber,
        id.FileId.Identifier,
    ))
}

#[cfg(windows)]
fn full_id(file: &fs::File) -> io::Result<windows_sys::Win32::Storage::FileSystem::FILE_ID_INFO> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx};
    let mut id = FILE_ID_INFO::default();
    let size = u32::try_from(size_of::<FILE_ID_INFO>()).map_err(io::Error::other)?;
    // SAFETY: the open file stays live, and `id` is a writable record of `size` bytes, of the type of the class.
    #[expect(unsafe_code, reason = "a foreign call")]
    let read = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileIdInfo, (&raw mut id).cast(), size) };
    if read == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(id)
    }
}

#[cfg(windows)]
fn information(
    path: &Path,
    flags: u32,
) -> io::Result<(
    fs::File,
    windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION,
)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(flags)
        .open(path)?;
    let info = handle_information(&file)?;
    Ok((file, info))
}

#[cfg(windows)]
fn handle_information(
    file: &fs::File,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the open file stays live, and `info` is a writable record of the type that the call fills.
    #[expect(unsafe_code, reason = "a foreign call")]
    let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) };
    match read {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(info),
    }
}

#[cfg(test)]
mod tests;
