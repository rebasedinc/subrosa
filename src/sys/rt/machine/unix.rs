//! Private Unix machine state, control sockets, mapped counters, and kernel wakes.

use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    ptr::NonNull,
    sync::Arc,
};

use crate::digest::B3;

/// One shared native control stream. Readers and writers retain one descriptor.
#[derive(Debug)]
pub(super) struct Stream(Arc<UnixStream>);

impl Read for Stream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(bytes)
    }
}

impl Write for Stream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (&*self.0).write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self.0).flush()
    }
}

/// One user's short, private namespace for each boot and wire version ([`super::namespace`]). Neither HOME nor TMPDIR
/// chooses it: its root is `/tmp/sr-admission-v1-<uid>`, or the root that `SUBROSA_ADMISSION` names ([`super::ROOT`]).
#[derive(Clone, Debug)]
pub(super) struct Namespace {
    pub(super) dir: PathBuf,
    /// The root that `SUBROSA_ADMISSION` names, or `None` for the root of the user.
    pub(super) chosen: Option<PathBuf>,
    uid: libc::uid_t,
}

/// The bytes of the longest name of an endpoint: `c-`, 24 hex digits, and `.sock` ([`Namespace::endpoint`]).
const ENDPOINT: usize = 31;

impl Namespace {
    pub(super) fn open() -> io::Result<Self> {
        let chosen = super::chosen()?;
        let uid = user();
        let root = chosen
            .clone()
            .unwrap_or_else(|| PathBuf::from(format!("/tmp/sr-admission-v1-{uid}")));
        let dir = root.join(super::namespace());
        // The address of a socket holds the path of its endpoint and a NUL. Each connect to a longer path fails, as
        // a connect to a service that does not listen yet does, so a command would wait for that service in vain.
        let most = size_of::<libc::sockaddr_un>() - std::mem::offset_of!(libc::sockaddr_un, sun_path);
        let longest = dir.as_os_str().len() + 1 + ENDPOINT;
        if longest >= most {
            let fits = root.as_os_str().len().saturating_sub(longest + 1 - most);
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "`{}` names a directory too long for a socket of this host, which takes at most {fits} bytes: `{}`",
                    super::ROOT,
                    root.display()
                ),
            ));
        }
        private_dir(&root, uid)?;
        private_dir(&dir, uid)?;
        Ok(Self { dir, chosen, uid })
    }

    /// Private machine files retain their inode. The namespace never unlinks a live lock file.
    pub(super) fn file(&self, name: &str) -> io::Result<File> {
        let path = self.dir.join(name);
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.uid() != self.uid || metadata.mode() & 0o022 != 0 || metadata.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "machine state is not a private regular file",
            ));
        }
        Ok(file)
    }

    pub(super) fn connect(&self, endpoint: &str) -> io::Result<Stream> {
        #[cfg(target_os = "macos")]
        let _start = crate::sys::process::exclude_start();
        UnixStream::connect(self.endpoint(endpoint)).map(|stream| Stream(Arc::new(stream)))
    }

    /// The control path stays compatible. Private endpoints fit the native socket-path limit.
    fn endpoint(&self, endpoint: &str) -> PathBuf {
        let name = if endpoint == "control" {
            "control.sock".to_owned()
        } else {
            format!("c-{}.sock", B3::of(endpoint.as_bytes()).hex().digits(24))
        };
        self.dir.join(name)
    }

    pub(super) fn remove_endpoint(&self, endpoint: &str) -> io::Result<()> {
        std::fs::remove_file(self.endpoint(endpoint))
    }

    /// Creates the listener only while the caller holds the service lock.
    pub(super) fn listen(&self, endpoint: &str) -> io::Result<(Listener, Stop)> {
        #[cfg(target_os = "macos")]
        let _start = crate::sys::process::exclude_start();
        let path = self.endpoint(endpoint);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == self.uid => fs::remove_file(&path)?,
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the machine endpoint is not a private socket",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let socket = UnixListener::bind(path)?;
        socket.set_nonblocking(true)?;
        let (reader, writer) = io::pipe()?;
        let listener = Listener {
            socket,
            stop: reader,
            removal: None,
        };
        Ok((listener, Stop { _writer: writer }))
    }

    pub(super) fn wake(&self) -> io::Result<Wake> {
        let name = format!("/tsm-{}", B3::of(self.dir.as_os_str().as_bytes()).hex().digits(24));
        let name = CString::new(name).map_err(io::Error::other)?;
        // SAFETY: the name ends with NUL. The variadic mode and count have the C promoted integer types.
        #[expect(unsafe_code, reason = "a named semaphore for cross-process capacity refunds")]
        let semaphore =
            unsafe { libc::sem_open(name.as_ptr(), libc::O_CREAT, 0o600 as libc::c_int, 0 as libc::c_uint) };
        if semaphore == libc::SEM_FAILED {
            return Err(io::Error::last_os_error());
        }
        let semaphore = NonNull::new(semaphore).ok_or_else(io::Error::last_os_error)?;
        Ok(Wake(Arc::new(Semaphore(semaphore))))
    }
}

/// Opens the directory at `path` with the open flags `flags`. A missing directory takes mode 0700 first. Gives the
/// directory with its metadata from that handle. So a check of its owner or its mode reads the directory that is open,
/// not a later entry of the same name.
fn open_dir(path: &Path, flags: libc::c_int) -> io::Result<(File, fs::Metadata)> {
    let open = || {
        File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | flags)
            .open(path)
    };
    let directory = match open() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match fs::DirBuilder::new().mode(0o700).create(path) {
                // Another process made it first.
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
                _ => open()?,
            }
        }
        opened => opened?,
    };
    let metadata = directory.metadata()?;
    Ok((directory, metadata))
}

/// The effective user of this process.
fn user() -> libc::uid_t {
    // SAFETY: `geteuid` takes no pointer and returns this process's effective user ID.
    #[expect(unsafe_code, reason = "the native user identity")]
    unsafe {
        libc::geteuid()
    }
}

/// Admits the store root at `path` for this user. A missing root takes mode
/// 0700, and an existing root keeps its mode. The owner comes from the opened directory, also when the path names it
/// through a link. So the check reads the directory that is open, not a later entry of the same name: a later open of
/// the path has no such guard. A root of this user passes, a root of user 0 passes, and user 0 passes with each root.
/// Gives the owner and this user for each other root: its owner can put a result there that this user then runs. A
/// root that refuses the open gives its owner from a `stat` of the path, which only names the owner in the error.
pub(crate) fn private_root(path: &Path) -> io::Result<Option<(u32, u32)>> {
    let opened = match open_dir(path, 0) {
        // A directory above the root is missing. It takes the mode of each other new directory.
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path.parent().unwrap_or(path))?;
            open_dir(path, 0)
        }
        opened => opened,
    };
    let user = user();
    // User 0 can write each file, so a refusal of its root, or for it, protects nothing.
    let other = |owner: u32| (user != 0 && owner != user && owner != 0).then_some((owner, user));
    match opened {
        Ok((_, metadata)) => Ok(other(metadata.uid())),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            let owner = fs::metadata(path).ok().and_then(|metadata| other(metadata.uid()));
            owner.map(Some).ok_or(error)
        }
        Err(error) => Err(error),
    }
}

fn private_dir(path: &Path, uid: libc::uid_t) -> io::Result<()> {
    let (_, metadata) = open_dir(path, libc::O_NOFOLLOW)?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the machine directory is not private to this user",
        ));
    }
    Ok(())
}

/// Returns the private root of this user in the memory filesystem of the host.
///
/// # Errors
///
/// The host has no such filesystem, or another user owns the root.
#[cfg(target_os = "linux")]
pub(crate) fn memory_root() -> io::Result<PathBuf> {
    let uid = user();
    let root = PathBuf::from(format!("/dev/shm/sr-{uid}"));
    private_dir(&root, uid)?;
    Ok(root)
}

/// The temporary directory that macOS gives the user, which no `TMPDIR` changes.
#[cfg(target_os = "macos")]
pub(crate) fn user_temporary() -> Option<PathBuf> {
    let mut default = [0_u8; libc::PATH_MAX as usize];
    // SAFETY: `confstr` writes at most `default.len()` bytes into the buffer, with the terminating NUL.
    #[expect(unsafe_code, reason = "the default temporary directory of the user")]
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            default.as_mut_ptr().cast(),
            default.len(),
        )
    };
    // A length of 0 is an error, and a length above the buffer is a truncated value: neither is the default.
    (1..=default.len())
        .contains(&length)
        .then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&default[..length - 1])))
}

/// Returns a short, private root on the default macOS temporary volume for paths that hold Unix sockets.
/// An explicit `TMPDIR` at another path gives `None`.
///
/// # Errors
///
/// Returns the path and the error if the process cannot open or create the private root.
#[cfg(target_os = "macos")]
pub fn short_temporary() -> Result<Option<PathBuf>, (PathBuf, io::Error)> {
    if user_temporary() != Some(std::env::temp_dir()) {
        return Ok(None);
    }
    let uid = user();
    let root = PathBuf::from(format!("/tmp/sr-{uid}"));
    match private_dir(&root, uid) {
        Ok(()) => Ok(Some(root)),
        Err(error) => Err((root, error)),
    }
}

#[derive(Debug)]
pub(super) struct Stop {
    _writer: io::PipeWriter,
}

#[derive(Debug)]
pub(super) struct Listener {
    socket: UnixListener,
    stop: io::PipeReader,
    removal: Option<Removal>,
}

impl Listener {
    /// Ends each later accept with `NotFound` once the directory of `namespace` goes, so a service that outlives its
    /// clients does not outlive its namespace. A host can refuse the watch, as Linux does past the inotify instances of
    /// the user. The service then exits at the end of its idle period, so the error is dropped.
    pub(super) fn watch(&mut self, namespace: &Namespace) {
        self.removal = Removal::new(&namespace.dir).ok();
    }

    pub(super) fn accept(&self) -> io::Result<Stream> {
        let watched = self.removal.as_ref().map_or(-1, |removal| removal.events.as_raw_fd());
        let mut polled = [self.socket.as_raw_fd(), self.stop.as_raw_fd(), watched].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        let count = if self.removal.is_some() { 3 } else { 2 };
        loop {
            // SAFETY: the array has `count` live descriptors and writable poll records for this call.
            #[expect(unsafe_code, reason = "wait for a connection, a shutdown, or a namespace removal")]
            let ready = unsafe { libc::poll(polled.as_mut_ptr(), count, -1) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if polled[1].revents != 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if let Some(removal) = &self.removal
                && polled[2].revents != 0
            {
                // The watch is empty before the check, so a removal after the check wakes the next poll.
                removal.drain();
                if removal.gone() {
                    return Err(io::ErrorKind::NotFound.into());
                }
            }
            if polled[0].revents != 0 {
                match self.socket.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false)?;
                        return Ok(Stream(Arc::new(stream)));
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }
}

/// A kernel watch of the root above a namespace directory, and the identity of that directory. The watch wakes a
/// listener when an entry of the root goes or moves, or the root itself goes or moves. Linux reports the removal of a
/// directory itself only when its last reference ends. The service runs in its namespace directory and holds its files,
/// so that report would come only at the exit of the service.
#[derive(Debug)]
struct Removal {
    /// The descriptor of the watch: an inotify instance on Linux, a kqueue on macOS.
    events: File,
    /// The open root, which the kqueue watches.
    #[cfg(target_os = "macos")]
    _root: File,
    dir: PathBuf,
    identity: (u64, u64),
}

impl Removal {
    /// Watches the root above `dir`, then reads the identity of `dir`. So a removal after the read wakes the listener.
    #[expect(unsafe_code, reason = "a kernel watch of the admission root")]
    fn new(dir: &Path) -> io::Result<Self> {
        let root = dir
            .parent()
            .ok_or_else(|| io::Error::other("the namespace has no root"))?;
        // SAFETY: the call takes flags or nothing. A valid result is a new descriptor that this owner closes.
        #[cfg(target_os = "linux")]
        let events = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        // SAFETY: as above. A kqueue is not inherited by a child.
        #[cfg(target_os = "macos")]
        let events = unsafe { libc::kqueue() };
        if events < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor is new, and nothing else owns it.
        let events = File::from(unsafe { OwnedFd::from_raw_fd(events) });
        #[cfg(target_os = "linux")]
        {
            let path = CString::new(root.as_os_str().as_bytes()).map_err(io::Error::other)?;
            let mask = libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;
            // SAFETY: the descriptor is live, and the path ends with NUL.
            if unsafe { libc::inotify_add_watch(events.as_raw_fd(), path.as_ptr(), mask | libc::IN_ONLYDIR) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        #[cfg(target_os = "macos")]
        let root = {
            let root = File::options()
                .read(true)
                .custom_flags(libc::O_EVTONLY | libc::O_DIRECTORY)
                .open(root)?;
            let change = libc::kevent {
                ident: usize::try_from(root.as_raw_fd()).map_err(io::Error::other)?,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            // SAFETY: both descriptors are live. The change list has one record, and the call takes no event.
            let added = unsafe {
                libc::kevent(
                    events.as_raw_fd(),
                    &raw const change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if added < 0 {
                return Err(io::Error::last_os_error());
            }
            root
        };
        let metadata = fs::symlink_metadata(dir)?;
        Ok(Self {
            events,
            #[cfg(target_os = "macos")]
            _root: root,
            dir: dir.to_owned(),
            identity: (metadata.dev(), metadata.ino()),
        })
    }

    /// Whether the path of the namespace names no directory, or another one. A path that cannot be read names none.
    fn gone(&self) -> bool {
        !fs::symlink_metadata(&self.dir).is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == self.identity)
    }

    /// Takes each queued event, so the next poll waits for a new one.
    fn drain(&self) {
        // The buffer holds an event with the longest name, as a read of inotify requires. The descriptor does not
        // block, so a read of the empty queue fails, and the kernel bounds the queue.
        #[cfg(target_os = "linux")]
        while (&self.events).read(&mut [0; 4096]).is_ok_and(|read| read > 0) {}
        // The one watch queues at most one event, and its clear flag resets it once taken.
        #[cfg(target_os = "macos")]
        {
            let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
            let now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: the descriptor is live, and the call writes at most one event into `event`. The event is not
            // read, so a failed call needs no handling: the next poll then wakes at once and drains again.
            #[expect(unsafe_code, reason = "takes the event of the kernel watch")]
            unsafe {
                libc::kevent(
                    self.events.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    event.as_mut_ptr(),
                    1,
                    &raw const now,
                );
            }
        }
    }
}

pub(super) fn copy(stream: &Stream) -> io::Result<Stream> {
    Ok(Stream(Arc::clone(&stream.0)))
}

pub(super) fn close(stream: &Stream) {
    drop(stream.0.shutdown(Shutdown::Both));
}

/// Checks native peer closure without waiting for its reader thread to report EOF.
pub(super) fn closed(stream: &Stream) -> bool {
    let mut state = libc::pollfd {
        fd: stream.0.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: the stream keeps the descriptor live. A zero timeout only reads native readiness.
    #[expect(unsafe_code, reason = "check native custody peer closure")]
    unsafe {
        libc::poll(&raw mut state, 1, 0) < 0 || state.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
    }
}

/// One shared mapping. Only aligned atomic counters are accessed through its pointer.
#[derive(Debug)]
pub(super) struct Mapping {
    address: NonNull<u8>,
    bytes: usize,
    _file: File,
}

// SAFETY: the mapping stays live through its owner. Its readers use aligned atomics, never mutable Rust references.
#[expect(unsafe_code, reason = "shared native counters have atomic access")]
unsafe impl Send for Mapping {}
// SAFETY: as above. Mapping drop requires its last owner, after every atomic reference ends.
#[expect(unsafe_code, reason = "shared native counters have atomic access")]
unsafe impl Sync for Mapping {}

impl Mapping {
    pub(super) fn open(file: File, bytes: usize) -> io::Result<Self> {
        if file.metadata()?.len() != u64::try_from(bytes).map_err(io::Error::other)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the machine mapping has the wrong size",
            ));
        }
        // SAFETY: the file has exactly `bytes` bytes. The page-aligned shared mapping stays live until munmap.
        #[expect(unsafe_code, reason = "the shared admission ledger")]
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let address = NonNull::new(address.cast()).expect("a successful non-fixed mapping has an address");
        Ok(Self {
            address,
            bytes,
            _file: file,
        })
    }

    pub(super) const fn address(&self) -> NonNull<u8> {
        self.address
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: this owner has the exact address and length of the live mapping.
        #[expect(unsafe_code, reason = "release the shared admission ledger")]
        unsafe {
            libc::munmap(self.address.as_ptr().cast(), self.bytes);
        }
    }
}

#[derive(Debug)]
struct Semaphore(NonNull<libc::sem_t>);

// SAFETY: POSIX semaphore operations synchronize access and permit concurrent calls from threads and processes.
#[expect(unsafe_code, reason = "a native semaphore handle")]
unsafe impl Send for Semaphore {}
// SAFETY: as above. Arc keeps its sem_close after the last call.
#[expect(unsafe_code, reason = "a native semaphore handle")]
unsafe impl Sync for Semaphore {}

impl Drop for Semaphore {
    fn drop(&mut self) {
        // SAFETY: sem_open returns this live reference, which is closed once. The persistent name is never unlinked.
        #[expect(unsafe_code, reason = "release one process's semaphore reference")]
        unsafe {
            libc::sem_close(self.0.as_ptr());
        }
    }
}

/// A kernel wake shared by this user's clients, including values that outlive a runtime.
#[derive(Clone, Debug)]
pub(super) struct Wake(Arc<Semaphore>);

impl Wake {
    pub(super) fn post(&self) {
        // SAFETY: Arc keeps the semaphore live. An already full wake count needs no further wake.
        #[expect(unsafe_code, reason = "notify the service that capacity returns")]
        unsafe {
            libc::sem_post(self.0.0.as_ptr());
        }
    }

    pub(super) fn wait(&self) -> io::Result<()> {
        loop {
            // SAFETY: Arc keeps the semaphore live through the wait.
            #[expect(unsafe_code, reason = "a kernel wait for a cross-process refund")]
            if unsafe { libc::sem_wait(self.0.0.as_ptr()) } == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn memory() -> io::Result<super::Memory> {
    // SAFETY: sysinfo writes one initialized native record into the supplied storage.
    #[expect(unsafe_code, reason = "native memory capacity")]
    let info = unsafe {
        let mut info: libc::sysinfo = std::mem::zeroed();
        if libc::sysinfo(&raw mut info) != 0 {
            return Err(io::Error::last_os_error());
        }
        info
    };
    let text = fs::read("/proc/meminfo")?;
    let available = crate::format::admission::available(&text)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "MemAvailable is not a valid byte count"))?;
    let total = info.totalram.saturating_mul(u64::from(info.mem_unit));
    let (limits, free) = crate::sys::process::limits()?;
    Ok(super::Memory {
        total,
        limit: limits.iter().map(|limit| limit.bytes).min().map(|limit| (limit, free)),
        available: Some(available),
        pressure: available < total / 16,
    })
}

#[cfg(target_os = "macos")]
pub(super) fn memory() -> io::Result<super::Memory> {
    let total = u64::from_ne_bytes(sysctl(c"hw.memsize")?);
    // The kernel's warn level can stay set for minutes with a third of memory free. Its free percentage follows the
    // Linux rule instead: pressure below a sixteenth.
    let free = u32::from_ne_bytes(sysctl(c"kern.memorystatus_level")?);
    Ok(super::Memory {
        total,
        limit: None,
        available: None,
        pressure: free.saturating_mul(16) < 100,
    })
}

#[cfg(target_os = "macos")]
fn sysctl<const N: usize>(name: &std::ffi::CStr) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    let mut size = N;
    // SAFETY: the name ends with NUL. The call can write at most N bytes and updates the supplied size.
    #[expect(unsafe_code, reason = "native memory capacity and pressure")]
    if unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            bytes.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if size != N {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the memory sysctl has the wrong size",
        ));
    }
    Ok(bytes)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    /// Contract: macOS withholds new grants only while less than a sixteenth of memory is free, as Linux
    /// does. Catches the kernel's warn level used as pressure. That level stays set for minutes with a third of memory
    /// free, and every admission request then waits with no grant. Oracle: the free percentage that `sysctl` prints
    /// before and after the read.
    #[test]
    fn macos_pressure_follows_free_memory() {
        let free = || {
            let output = std::process::Command::new("/usr/sbin/sysctl")
                .args(["-n", "kern.memorystatus_level"])
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap().trim().parse::<u32>().unwrap()
        };
        let before = free();
        let pressure = super::memory().unwrap().pressure;
        let after = free();
        assert!(
            [before, after].iter().any(|&free| (free * 16 < 100) == pressure),
            "{before}% and {after}% free, pressure {pressure}"
        );
    }
}
