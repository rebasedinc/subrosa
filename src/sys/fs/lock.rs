//! Crash-released locks: of a workspace, of an operation, and of a file beside a path.

use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

/// Takes the crash-released lock beside `path`: `path` with the extension `lock`.
pub(crate) fn lock(path: &Path) -> io::Result<Lock> {
    lock_file(&path.with_extension("lock"))
}

/// The file name of the lock of the state of a workspace, in its state directory. It is not the dependency lock
/// [`crate::LOCK`] beside the root manifest.
pub(crate) const WORKSPACE_LOCK: &str = "subrosa.lock";

/// The deadline for another command to finish publishing workspace edits.
pub(crate) const WORKSPACE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// A synchronous rollback has no async cancellation task. Use the same deadline as a workspace command.
pub(crate) fn wait_workspace(file: fs::File, holder: &[u8]) -> io::Result<Lock> {
    let deadline = std::time::Instant::now() + WORKSPACE_WAIT;
    let mut delay = std::time::Duration::from_millis(1);
    loop {
        match try_lock(&file) {
            Ok(()) => return Ok(file.into()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            let owner = crate::format::admission::holder_read(holder)
                .map(|(pid, command, _)| format!(" by process {pid} (`{command}`)"))
                .unwrap_or_default();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("workspace lock held{owner} for {} seconds", WORKSPACE_WAIT.as_secs()),
            ));
        }
        std::thread::sleep(delay.min(left));
        delay = (delay * 2).min(std::time::Duration::from_millis(100));
    }
}

/// Takes the crash-released lock of the workspace whose state is in `dir`, and makes `dir` when it is absent. While
/// another process holds the lock, `wait` gets the lock file and the record of that holder in `subrosa.holder`, and
/// gives back its lock. A holder keeps the lock only while it checks its inputs and publishes its files
/// ([`apply`](super::apply)), so the wait is short. The held lock then names this process in that record
/// ([`crate::sys::rt::record`]).
pub(crate) fn workspace_lock(dir: &Path, wait: impl FnOnce(fs::File, &[u8]) -> io::Result<Lock>) -> io::Result<Lock> {
    fs::create_dir_all(dir)?;
    let file = open_lock(&dir.join(WORKSPACE_LOCK))?;
    let holder = dir.join("subrosa.holder");
    let lock = match try_lock(&file) {
        Ok(()) => Lock(file),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            // A record that does not read names no holder.
            let mut record = Vec::new();
            let bound = crate::format::admission::MAX_HOLDER_BYTES as u64 + 1;
            drop(fs::File::open(&holder).and_then(|read| read.take(bound).read_to_end(&mut record)));
            wait(file, &record)?
        }
        Err(error) => return Err(error),
    };
    // A record that cannot be written names nothing: the record of the last holder goes first.
    drop(fs::write(&holder, crate::sys::rt::record()));
    Ok(lock)
}

/// A held crash-released lock of a lock file. The drop of this value releases the lock at once. The file can hold a
/// record of the holder. Each holder of a lock of a file keeps it as this value.
#[derive(Debug)]
pub struct Lock(fs::File);

impl From<fs::File> for Lock {
    /// The lock that its holder took on `file`.
    fn from(file: fs::File) -> Self {
        Self(file)
    }
}

impl Lock {
    /// Shares an existing file with other readers. An exclusive holder refuses the lock immediately.
    pub(crate) fn shared(path: &Path) -> io::Result<Self> {
        let file = fs::File::open(path)?;
        file.try_lock_shared()?;
        Ok(Self(file))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // On Unix, a close releases a lock only when no other handle shares its open file. A child that another thread
        // starts holds a copy of each handle until it runs its program. An unlock releases the lock at once. Windows
        // gives no child a handle of a lock. There, the close releases it.
        #[cfg(unix)]
        self.0.unlock().unwrap_or_default();
    }
}

impl std::ops::Deref for Lock {
    type Target = fs::File;

    fn deref(&self) -> &fs::File {
        &self.0
    }
}

/// Takes the crash-released lock of the file `path`, or fails with `WouldBlock` at once when another process holds it.
/// The drop of the [`Lock`] releases the lock.
pub fn lock_file(path: &Path) -> io::Result<Lock> {
    let mut lock = LockFile::at(path)?;
    lock.take(try_lock)?;
    Ok(lock.into_lock())
}

/// The most opens of one lock of a lock file at its path ([`LockFile::take`]).
const OPENS: u32 = 8;

/// An open lock file, which its owner locks through [`LockFile::take`]. One opened at its path keeps the path. The drop
/// releases a lock that it took ([`Lock`]).
#[derive(Debug)]
pub(crate) struct LockFile {
    file: Lock,
    path: Option<PathBuf>,
}

impl From<fs::File> for LockFile {
    /// A lock file that no sweep removes, such as the owner lock of a scope.
    fn from(file: fs::File) -> Self {
        Self {
            file: Lock(file),
            path: None,
        }
    }
}

impl LockFile {
    pub(crate) fn at(path: &Path) -> io::Result<Self> {
        Ok(Self {
            file: Lock(open_lock(path)?),
            path: Some(path.to_path_buf()),
        })
    }

    /// Takes the lock of the file with `take`, which can wait. A sweep removes each lock file that no process holds, so
    /// the path can lose its file between the open and the lock. After the lock, the path must still name the locked
    /// file ([`super::names`]). Else the lock opens the path again, at most [`OPENS`] opens in all.
    ///
    /// # Errors
    ///
    /// The error of `take` or of an open. `ResourceBusy` when the path names another file after each of the opens.
    pub(crate) fn take(&mut self, take: impl Fn(&fs::File) -> io::Result<()>) -> io::Result<()> {
        let Some(path) = &self.path else {
            return take(&self.file.0);
        };
        for _ in 1..OPENS {
            take(&self.file.0)?;
            if super::names(path, &self.file.0) {
                return Ok(());
            }
            self.file = Lock(open_lock(path)?);
        }
        take(&self.file.0)?;
        match super::names(path, &self.file.0) {
            true => Ok(()),
            false => Err(io::Error::new(
                io::ErrorKind::ResourceBusy,
                format!(
                    "the lock file `{}` lost its file to a sweep after each of {OPENS} opens",
                    path.display()
                ),
            )),
        }
    }

    pub(crate) fn into_lock(self) -> Lock {
        self.file
    }
}

pub(crate) fn open_lock(path: &Path) -> io::Result<fs::File> {
    fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

/// Creates one operation lock. Shared Unix ownership permits a second holder during flush handoff.
pub(crate) fn operation_lock(path: &Path) -> io::Result<Lock> {
    let file = fs::File::options().read(true).write(true).create_new(true).open(path)?;
    #[cfg(unix)]
    file.try_lock_shared()?;
    #[cfg(windows)]
    try_lock(&file)?;
    Ok(Lock(file))
}

pub(crate) fn try_lock(file: &fs::File) -> io::Result<()> {
    #[cfg(unix)]
    file.try_lock()?;
    #[cfg(windows)]
    lock_byte(file, 0, TRY_EXCLUSIVE)?;
    Ok(())
}

/// Waits for the exclusive lock of `file`. An interrupt can end the wait.
pub(crate) fn wait_lock(file: &fs::File) -> io::Result<()> {
    file.lock()
}

/// Reserves a non-restarting signal for native lock waits. A conflicting handler is an error. An ignored signal counts
/// as no handler, because a parent such as `perf record` leaves it ignored through its exec.
#[cfg(unix)]
pub(crate) fn lock_interrupts() -> io::Result<()> {
    static INSTALLED: std::sync::OnceLock<Result<(), i32>> = std::sync::OnceLock::new();
    extern "C" fn wake(_: libc::c_int) {}
    let installed = INSTALLED.get_or_init(|| {
        // SAFETY: both actions have valid storage. The empty handler lives for the process and uses no state.
        #[expect(unsafe_code, reason = "the signal that interrupts a native file-lock wait")]
        unsafe {
            let mut previous: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGUSR2, std::ptr::null(), &raw mut previous) != 0 {
                return Err(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL));
            }
            if ![libc::SIG_DFL, libc::SIG_IGN].contains(&previous.sa_sigaction) {
                return Err(libc::EBUSY);
            }
            let mut action: libc::sigaction = std::mem::zeroed();
            libc::sigemptyset(&raw mut action.sa_mask);
            action.sa_sigaction = (wake as extern "C" fn(libc::c_int) as *const ()).expose_provenance();
            if libc::sigaction(libc::SIGUSR2, &raw const action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL));
            }
            Ok(())
        }
    });
    match *installed {
        Ok(()) => Ok(()),
        Err(libc::EBUSY) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "SIGUSR2 has another handler",
        )),
        Err(error) => Err(io::Error::from_raw_os_error(error)),
    }
}

/// Waits for the lock of `lock` without polling. Cancellation ends an interrupted wait and closes its file.
pub(crate) fn wait_lock_until(lock: Lock, cancel: &std::sync::atomic::AtomicBool) -> io::Result<Lock> {
    waited(&lock, cancel, wait_lock).map(|()| lock)
}

/// Waits for one native file operation. Each interrupted wait checks cancellation before it retries.
pub(crate) fn wait_until(
    file: fs::File,
    cancel: &std::sync::atomic::AtomicBool,
    take: impl Fn(&fs::File) -> io::Result<()>,
) -> io::Result<fs::File> {
    waited(&file, cancel, take).map(|()| file)
}

/// Waits for one native file operation on `file`, as [`wait_until`] does. The caller closes the file of a cancelled wait.
pub(crate) fn waited(
    file: &fs::File,
    cancel: &std::sync::atomic::AtomicBool,
    take: impl Fn(&fs::File) -> io::Result<()>,
) -> io::Result<()> {
    #[cfg(unix)]
    {
        // SAFETY: the mask has valid storage. SIGUSR2 is valid, and only this helper changes its signal mask.
        #[expect(unsafe_code, reason = "the helper receives its lock-wait interrupt")]
        let error = unsafe {
            let mut mask: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut mask);
            libc::sigaddset(&raw mut mask, libc::SIGUSR2);
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const mask, std::ptr::null_mut())
        };
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error));
        }
    }
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match take(file) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// Interrupts a native lock helper. Its unjoined handle keeps its thread ID valid.
#[cfg(unix)]
pub(crate) fn interrupt_lock(thread: &std::thread::JoinHandle<()>) {
    use std::os::unix::thread::JoinHandleExt;
    let id = thread.as_pthread_t();
    // std gives the thread of musl as an integer, and the crate `libc` gives it as the pointer that musl uses.
    #[cfg(target_env = "musl")]
    let id = std::ptr::with_exposed_provenance_mut(usize::try_from(id).unwrap_or_default());
    // SAFETY: the caller retains the join handle. The handler interrupts the call without accessing thread state.
    #[expect(unsafe_code, reason = "an interrupt to the thread that owns a native file-lock wait")]
    unsafe {
        libc::pthread_kill(id, libc::SIGUSR2);
    }
}

/// Requests cancellation of the helper's synchronous lock. The completion, not this call, ends ownership.
#[cfg(windows)]
pub(crate) fn interrupt_lock(thread: &std::thread::JoinHandle<()>) {
    use std::os::windows::io::AsRawHandle;
    // SAFETY: std owns this live thread handle with THREAD_TERMINATE access. A completed wait needs no cancellation.
    #[expect(unsafe_code, reason = "cancellation of one thread's synchronous file-lock wait")]
    unsafe {
        windows_sys::Win32::System::IO::CancelSynchronousIo(thread.as_raw_handle());
    }
}

#[cfg(windows)]
pub(super) const TRY_EXCLUSIVE: u32 = {
    use windows_sys::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY};
    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY
};

/// Locks byte `at` of `file` with `flags`. subrosa holds byte 0, and the flush of the machine service holds byte 1
/// (`PendingFlush::open`). [`held`] finds the lock busy while either byte is held.
#[cfg(windows)]
pub(super) fn lock_byte(file: &fs::File, at: u32, flags: u32) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Foundation::ERROR_LOCK_VIOLATION, Storage::FileSystem::LockFileEx, System::IO::OVERLAPPED,
    };
    let mut overlapped = OVERLAPPED::default();
    overlapped.Anonymous.Anonymous.Offset = at;
    // SAFETY: the handle stays open for the call, and `overlapped` outlives it.
    #[expect(unsafe_code, reason = "a foreign call")]
    let locked = unsafe { LockFileEx(file.as_raw_handle(), flags, 0, 1, 0, &raw mut overlapped) };
    match io::Error::last_os_error() {
        _ if locked != 0 => Ok(()),
        error if error.raw_os_error() == i32::try_from(ERROR_LOCK_VIOLATION).ok() => {
            Err(io::ErrorKind::WouldBlock.into())
        }
        error => Err(error),
    }
}

/// Whether an owner holds the crash-released lock of `file`, which each owner takes alone. The question shares the lock,
/// so two questions at one time do not take each other for the owner.
pub(crate) fn owned(file: fs::File) -> bool {
    matches!(Lock(file).try_lock_shared(), Err(fs::TryLockError::WouldBlock))
}

/// Whether a process holds the crash-released lock of `path`. It makes no lock. The holders of some locks share them, so
/// the question asks for the lock alone, and another question at that time counts as a holder too.
pub(crate) fn held(path: &Path) -> bool {
    fs::File::open(path.with_extension("lock"))
        .is_ok_and(|file| matches!(Lock(file).try_lock(), Err(fs::TryLockError::WouldBlock)))
}
