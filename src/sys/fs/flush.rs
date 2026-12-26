//! The flush of written files to the disk, in this process or behind it.

use super::At;
#[cfg(unix)]
use super::detach;
use super::{Lock, Paths};
#[cfg(windows)]
use super::{TRY_EXCLUSIVE, lock_byte, unheld};
use crate::sys::rt::Budget;
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

/// Makes `files` durable. Linux flushes each file and each directory up to `root` ([`holders`]), and no other file of
/// the filesystem. macOS sends each file and each parent directory to the drive, then empties the drive cache once.
/// Windows flushes each file.
#[cfg(target_os = "linux")]
pub(crate) fn flush(root: &Path, files: &[PathBuf]) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // The writeback of each file starts first, in the order of `files`, so the disk takes the bytes in few large
    // writes. A file that does not open here fails its flush below, which also gives each error of a write.
    for file in files {
        if let Ok(open) = fs::File::open(file) {
            // SAFETY: `sync_file_range` takes an open descriptor, which `open` owns until the call returns.
            #[expect(unsafe_code, reason = "a foreign call")]
            unsafe {
                libc::sync_file_range(open.as_raw_fd(), 0, 0, libc::SYNC_FILE_RANGE_WRITE);
            }
        }
    }
    let paths = files.iter().map(PathBuf::as_path).chain(holders(root, files));
    // The mark of the operation goes after the flush, so the order of the calls does not matter.
    at_once(paths, AT_ONCE, |path| {
        (fs::File::open(path).and_then(|file| file.sync_all())).at(path)
    })
}

/// Each directory that holds an entry of `files`, or of a directory of this list, up to `root`. When `files` is sorted,
/// each directory comes once.
#[cfg(target_os = "linux")]
fn holders<'p>(root: &'p Path, files: &'p [PathBuf]) -> impl Iterator<Item = &'p Path> {
    let lasts = std::iter::once(None).chain(files.iter().map(Some));
    (files.iter().zip(lasts)).flat_map(move |(file, last)| {
        (file.ancestors().skip(1))
            .take_while(move |dir| dir.starts_with(root))
            // The walk of the last file took each directory above it in `root`.
            .take_while(move |dir| last.is_none_or(|last| !last.starts_with(dir)))
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn flush(root: &Path, files: &[PathBuf]) -> io::Result<()> {
    for path in files.iter().chain(&parents(files.iter().map(PathBuf::as_path))) {
        sent(path)?;
    }
    // std uses `F_FULLFSYNC` on macOS, which also empties the drive cache.
    fs::File::open(root).and_then(|store| store.sync_all()).at(root)
}

/// Sends the bytes of the file at `path`, or the entries of the directory, to the drive, and gives the open file. The
/// bytes can wait in the cache of the drive (macOS `fsync`).
#[cfg(target_os = "macos")]
fn sent(path: &Path) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    let file = fs::File::open(path).at(path)?;
    // SAFETY: `fsync` takes an open descriptor, which `file` owns until the call returns.
    #[expect(unsafe_code, reason = "a foreign call")]
    if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error()).at(path);
    }
    Ok(file)
}

/// Writes the bytes of `files` and the entries of `dirs` to the disk before each later write of this process to the
/// filesystem of `later`, but need not wait for the disk to hold them. Linux has no barrier, so each path becomes
/// durable. macOS sends each path to its drive, then sets one barrier in the queue of the drive (`F_BARRIERFSYNC`). A
/// barrier orders the writes of one device only, so when a path or `later` is on another device, or a volume has no
/// barrier, each device of a path empties its cache (`F_FULLFSYNC`). Windows flushes each file. NTFS logs each change
/// of an entry in order, so a directory takes no flush.
#[cfg(target_os = "linux")]
pub(crate) fn order(files: &[PathBuf], dirs: &[PathBuf], _later: &Path) -> io::Result<()> {
    let paths =
        (files.iter().map(|path| (path.as_path(), true))).chain(dirs.iter().map(|path| (path.as_path(), false)));
    at_once(paths, AT_ONCE, |(path, bytes)| {
        let file = fs::File::open(path).at(path)?;
        (if bytes { file.sync_data() } else { file.sync_all() }).at(path)
    })
}

/// The thread limit for a flush by path, including the calling thread. Each thread waits for the disk in its call, so more
/// calls at once let the filesystem join more of them into one commit.
#[cfg(any(target_os = "linux", windows))]
const AT_ONCE: usize = 64;

/// Runs `call` for each of `items` on at most `limit` threads, including this thread. A thread stops at its first
/// error, and the others take the rest of the calls. A thread that does not start leaves its calls to the others.
#[cfg(any(target_os = "linux", windows))]
fn at_once<T: Send>(
    items: impl Iterator<Item = T> + Send,
    limit: usize,
    call: impl Fn(T) -> io::Result<()> + Sync,
) -> io::Result<()> {
    // Each Linux worker opens one path. Leave half the free descriptors for clients and other filesystem work.
    // Without a descriptor listing, one worker reports the actual open error if it cannot proceed.
    #[cfg(target_os = "linux")]
    let limit = {
        let ceiling = super::descriptor_limit()?;
        let open = fs::read_dir("/proc/self/fd").map_or(ceiling, |files| files.count() as u64);
        let room = usize::try_from(ceiling.saturating_sub(open) / 2).unwrap_or(usize::MAX);
        limit.min(room.max(1))
    };
    let threads = items.size_hint().0.clamp(1, limit);
    let items = crate::sys::rt::Mutex::new(items);
    let work = || loop {
        let next = items.lock().next();
        match next {
            Some(item) => call(item)?,
            None => return Ok(()),
        }
    };
    let work = &work;
    std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..threads)
            .map_while(|_| crate::sys::rt::io_thread().spawn_scoped(scope, work).ok())
            .collect();
        let own = work();
        (helpers.into_iter())
            .map(|helper| helper.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .fold(own, Result::and)
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn order(files: &[PathBuf], dirs: &[PathBuf], later: &Path) -> io::Result<()> {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let later = fs::metadata(later).at(later)?.dev();
    // One open path on each device.
    let mut devices: Vec<(u64, fs::File, &Path)> = Vec::new();
    for path in files.iter().chain(dirs) {
        let file = sent(path)?;
        let device = file.metadata().at(path)?.dev();
        if devices.iter().all(|(seen, ..)| *seen != device) {
            devices.push((device, file, path));
        }
    }
    let barrier = matches!(devices.as_slice(), [(device, ..)] if *device == later);
    for (_, file, path) in devices {
        // SAFETY: `fcntl` takes an open descriptor, which `file` owns until each call returns.
        #[expect(unsafe_code, reason = "a foreign call")]
        let ordered = (barrier && unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } != -1)
            || unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } != -1;
        if !ordered {
            return Err(io::Error::last_os_error()).at(path);
        }
    }
    Ok(())
}

pub(crate) fn parents<'p>(files: impl IntoIterator<Item = &'p Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = (files.into_iter().filter_map(Path::parent))
        .map(Path::to_path_buf)
        .collect();
    dirs.sort_unstable();
    dirs.dedup();
    dirs
}

#[cfg(windows)]
pub(crate) fn flush(_root: &Path, files: &[PathBuf]) -> io::Result<()> {
    for path in files {
        flush_file(path)?;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn order(files: &[PathBuf], _dirs: &[PathBuf], _later: &Path) -> io::Result<()> {
    at_once(files.iter().map(PathBuf::as_path), AT_ONCE, flush_file)
}

/// Flushes and closes the original handles of private files before the writer publishes their tree.
#[cfg(windows)]
pub(crate) fn flush_open(files: &mut Vec<fs::File>) -> io::Result<()> {
    at_once(files.drain(..), 8, |file| file.sync_all())
}

/// Flushes the files published by one command. A concurrent collection can remove a superseded file.
#[cfg(windows)]
pub(crate) fn flush_published(files: &[PathBuf]) -> io::Result<()> {
    at_once(files.iter().map(PathBuf::as_path), AT_ONCE, |path| {
        match flush_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    })
}

/// Flushes one Windows file through its write handle, with the read-only attribute restored.
#[cfg(windows)]
pub(super) fn flush_file(path: &Path) -> io::Result<()> {
    let open = || unheld(|| fs::File::options().write(true).open(path)).at(path);
    let file = match open() {
        Err(error)
            if error.kind() == io::ErrorKind::PermissionDenied
                && fs::metadata(path).at(path)?.permissions().readonly() =>
        {
            let mut permissions = fs::metadata(path).at(path)?.permissions();
            fs::set_permissions(path, super::writable(permissions.clone())).at(path)?;
            let file = open();
            permissions.set_readonly(true);
            fs::set_permissions(path, permissions).at(path)?;
            file?
        }
        file => file?,
    };
    file.sync_all().at(path)?;
    Ok(())
}

/// The file of a mark whose operation ended, so only its flush holds its lock. A sweep waits for no such operation,
/// because a flush reads no item of the store.
pub(crate) const ENDED: &str = "ended";

/// The files of a mark: its lock, its manifest, and [`ENDED`]. Each other file there is private to the operation.
pub(crate) const MARK: [&str; 3] = ["operation.lock", "flush", ENDED];

/// Removes the private files of the operation of the mark `mark`: each entry but those of [`MARK`]. The iterative walk
/// keeps the stack use independent of the directory depth.
fn clear(mark: &Path) -> io::Result<()> {
    let kept = MARK.map(OsStr::new);
    let absent = |result: io::Result<()>| match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    };
    // Each directory goes after a second read finds it empty.
    let mut dirs = vec![mark.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let mut below = Vec::new();
        let entries = match fs::read_dir(&dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            entries => Some(entries.at(&dir)?),
        };
        for entry in entries.into_iter().flatten() {
            let entry = entry.at(&dir)?;
            let (path, kind) = (entry.path(), entry.file_type().at(&dir)?);
            // A link to a directory on Windows, also a junction, goes as a directory goes.
            #[cfg(windows)]
            let link = std::os::windows::fs::FileTypeExt::is_symlink_dir(&kind);
            #[cfg(not(windows))]
            let link = false;
            if kind.is_dir() {
                below.push(path);
            } else if link {
                absent(fs::remove_dir(&path)).at(&path)?;
            } else if dir != mark || !kept.contains(&entry.file_name().as_os_str()) {
                absent(fs::remove_file(&path)).at(&path)?;
            }
        }
        if !below.is_empty() {
            dirs.push(dir);
            dirs.append(&mut below);
        } else if dir != mark {
            absent(fs::remove_dir(&dir)).at(&dir)?;
        }
    }
    Ok(())
}

/// One store filesystem. Project paths and store paths do not split its flush queue.
#[cfg(unix)]
pub(crate) fn filesystem(path: &Path) -> io::Result<[u64; 2]> {
    use std::os::unix::fs::MetadataExt;
    Ok([fs::metadata(path)?.dev(), 0])
}

/// See the Unix form. A volume GUID remains equal across drive letters and directory mount points.
#[cfg(windows)]
pub(crate) fn filesystem(path: &Path) -> io::Result<[u64; 2]> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeNameForVolumeMountPointW, GetVolumePathNameW};
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut mount = [0u16; 32768];
    let mut volume = [0u16; 64];
    // SAFETY: each NUL-terminated input and writable output has its declared length.
    #[expect(unsafe_code, reason = "the native filesystem identity")]
    unsafe {
        if GetVolumePathNameW(path.as_ptr(), mount.as_mut_ptr(), 32768) == 0
            || GetVolumeNameForVolumeMountPointW(mount.as_ptr(), volume.as_mut_ptr(), 64) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    let mut bytes = Vec::new();
    for &unit in volume.iter().take_while(|&&unit| unit != 0) {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let hash = crate::digest::B3::of(&bytes);
    let word = |start| u64::from_le_bytes(hash.as_bytes()[start..start + 8].try_into().expect("one digest word"));
    Ok([word(0), word(8)])
}

/// A flush manifest and its held operation lock. Only a successful batch removes its mark.
#[derive(Debug)]
pub(crate) struct PendingFlush {
    mark: PathBuf,
    root: PathBuf,
    files: Paths,
    _lock: Lock,
    _memory: crate::sys::rt::Reservation,
    budget: Budget,
}

impl PendingFlush {
    /// Adopts the same operation-lock inode before the service acknowledges the handoff.
    pub(crate) fn open(mark: PathBuf, expected: [u64; 2], budget: Budget) -> io::Result<Self> {
        use std::io::Read;
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .open(mark.join("operation.lock"))?;
        #[cfg(unix)]
        lock.try_lock_shared()?;
        #[cfg(windows)]
        lock_byte(&lock, 1, TRY_EXCLUSIVE)?;
        let file = fs::File::open(mark.join("flush"))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > crate::format::admission::MAX_FLUSH_BYTES as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the flush manifest exceeds its byte bound",
            ));
        }
        let bytes = budget.read(
            file.take(crate::format::admission::MAX_FLUSH_BYTES as u64 + 1),
            metadata.len(),
        )?;
        // The native path decoder can grow its byte and offset vectors. Charge their bound before decoding.
        let bound = bytes
            .len()
            .checked_mul(16)
            .and_then(|bytes| bytes.checked_add(64))
            .ok_or_else(|| io::Error::new(io::ErrorKind::OutOfMemory, "the flush path capacity overflows"))?;
        let mut memory = budget.reserve(bound)?;
        let (root, files) = crate::format::admission::flush_read(&bytes)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the flush manifest is invalid"))?;
        // An operation that wrote nothing hands off nothing (`store::Operation::end`).
        if files.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the flush manifest lists no file",
            ));
        }
        if !mark.is_absolute()
            || mark.parent().and_then(Path::parent) != Some(root.as_path())
            || filesystem(&root)? != expected
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the flush manifest names another filesystem",
            ));
        }
        memory.resize(root.capacity() + files.capacity() + mark.capacity())?;
        Ok(Self {
            mark,
            root,
            files,
            _lock: lock.into(),
            _memory: memory,
            budget,
        })
    }

    /// Flushes one captured batch once. Operations added later belong to a later batch. The lock goes before its mark.
    /// So a process that waits for the lock can remove the store, with the rest of the mark, before this batch ends. A
    /// mark that is gone needs no flush and no removal, and it fails no other mark of its batch, also when it retries.
    pub(crate) fn batch<'a>(marks: impl Iterator<Item = &'a Self> + Clone) -> io::Result<()> {
        let marks = marks.filter(|mark| !matches!(mark.mark.try_exists(), Ok(false)));
        let Some(first) = marks.clone().next() else {
            return Ok(());
        };
        let bytes: usize = marks
            .clone()
            .flat_map(|mark| mark.files.iter())
            .map(|path| path.as_os_str().as_encoded_bytes().len() + 8 + size_of::<PathBuf>())
            .sum();
        let _memory = first.budget.reserve(bytes)?;
        // GC or the owner of a store can remove a file before or while this batch flushes it. A file that is gone needs
        // no flush, so the flush runs again without it.
        let gone = |files: &mut Vec<PathBuf>| {
            let listed = files.len();
            files.retain(|path| !matches!(path.try_exists(), Ok(false)));
            files.len() < listed
        };
        // The flush of each store takes the directories up to its own root.
        let mut roots: Vec<&Path> = marks.clone().map(|mark| mark.root.as_path()).collect();
        roots.sort_unstable();
        roots.dedup();
        for root in roots {
            let of_root = marks.clone().filter(|mark| mark.root == root);
            let mut files = Vec::with_capacity(of_root.clone().map(|mark| mark.files.len()).sum());
            for mark in of_root {
                files.extend(mark.files.iter().map(Path::to_path_buf));
            }
            files.sort_unstable();
            files.dedup();
            gone(&mut files);
            while let Err(error) = flush(root, &files) {
                if error.kind() != io::ErrorKind::NotFound || !gone(&mut files) {
                    return Err(error);
                }
            }
        }
        let removed = |result: io::Result<()>| match result {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed,
        };
        // The private files of each operation go before its lock. So a mark that a crash cuts here stays whole, and
        // the next service flushes it again.
        for mark in marks {
            clear(&mark.mark)?;
            removed(fs::remove_file(mark.mark.join("operation.lock")))?;
            removed(fs::remove_file(mark.mark.join("flush")))?;
            removed(fs::remove_file(mark.mark.join(ENDED)))?;
            removed(fs::remove_dir(&mark.mark))?;
        }
        Ok(())
    }
}

/// Hands the flush of an operation of `sr` to the machine service, or gives `false` for another program.
fn machine_flush(files: &[PathBuf], mark: &Path) -> io::Result<bool> {
    if !crate::sys::process::own() {
        return Ok(false);
    }
    #[cfg(windows)]
    if mark.to_str().is_none() || files.iter().any(|file| file.to_str().is_none()) {
        return Ok(false);
    }
    let root = mark
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("a flush mark has no store root"))?;
    let mut paths = Paths::default();
    for file in files {
        paths.push(file);
    }
    let bytes = crate::format::admission::flush_write(root, &paths)
        .ok_or_else(|| io::Error::new(io::ErrorKind::OutOfMemory, "the flush manifest exceeds its byte bound"))?;
    fs::write(mark.join("flush"), bytes)?;
    fs::File::create(mark.join(ENDED))?;
    crate::sys::rt::flush(mark, filesystem(root)?)?;
    Ok(true)
}

/// Makes `files` durable as [`flush`] does, in a process that subrosa does not wait for: the machine service for `sr`
/// ([`PendingFlush::batch`]), else a detached process. That process then removes `lock` and its directory `mark`, the
/// pending mark of the operation, with its private files. It holds the lock of the operation until it ends, so a
/// process that waits for the lock waits for the flush. subrosa takes that lock for it before it gives back `held`. A
/// process that dies first leaves the mark, which holds [`ENDED`] from the start.
#[cfg(unix)]
pub(crate) fn flush_behind(held: Lock, files: &[PathBuf], lock: &Path, mark: &Path) -> io::Result<()> {
    if machine_flush(files, mark)? {
        return Ok(());
    }
    // The flush process allocates nothing, so it cannot walk a tree.
    clear(mark)?;
    use std::{
        ffi::CString,
        os::{fd::AsRawFd, unix::ffi::OsStrExt},
    };
    let c = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other);
    // Each file, then each directory that `flush` takes.
    #[cfg(target_os = "macos")]
    let dirs = parents(files.iter().map(PathBuf::as_path));
    #[cfg(target_os = "linux")]
    let dirs: Vec<&Path> = holders(mark.parent().and_then(Path::parent).unwrap_or(mark), files).collect();
    let listed = (files.iter().map(|file| c(file)))
        .chain(dirs.iter().map(|dir| c(dir)))
        .collect::<io::Result<Vec<CString>>>()?;
    let ended = mark.join(ENDED);
    fs::File::create(&ended).at(&ended)?;
    // The drop of `held` gives back its lock for each handle of its open file. So the flush process takes the lock
    // through an open file of its own.
    let taken = super::open_lock(lock).at(lock)?;
    taken.try_lock_shared().map_err(io::Error::from).at(lock)?;
    let (lock, ended, mark) = (c(lock)?, c(&ended)?, c(mark)?);
    // The lock is on the filesystem of the store, so its descriptor serves `F_FULLFSYNC` too.
    let store = taken.as_raw_fd();
    // SAFETY: the detached process makes only async-signal-safe calls, on memory that subrosa prepared, and exits. Nothing
    // allocates.
    #[expect(unsafe_code, reason = "a detached process, and its foreign calls")]
    if unsafe { detach([store])? } {
        // SAFETY: as above.
        unsafe {
            libc::setsid();
            for path in &listed {
                let file = libc::open(path.as_ptr(), libc::O_RDONLY);
                if file >= 0 {
                    libc::fsync(file);
                    libc::close(file);
                }
            }
            #[cfg(target_os = "macos")]
            libc::fcntl(store, libc::F_FULLFSYNC);
            libc::unlink(lock.as_ptr());
            libc::unlink(ended.as_ptr());
            libc::rmdir(mark.as_ptr());
            libc::_exit(0)
        }
    }
    drop(held);
    Ok(())
}

/// See the Unix form. Windows has no `fork`, so a process that the machine service does not serve flushes and removes
/// the mark itself: a program other than subrosa (tests), or a path that is not text.
#[cfg(windows)]
pub(crate) fn flush_behind(held: Lock, files: &[PathBuf], lock: &Path, mark: &Path) -> io::Result<()> {
    if machine_flush(files, mark)? {
        return Ok(());
    }
    let _ = lock;
    flush(Path::new(""), files)?;
    drop(held);
    fs::remove_dir_all(mark).at(mark)
}
