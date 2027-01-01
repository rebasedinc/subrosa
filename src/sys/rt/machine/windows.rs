//! User-restricted Windows machine state, named pipes, mapped counters, and kernel wakes.

use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr::{self, NonNull},
    sync::Arc,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_ALL,
        GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0,
    },
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_REVISION, AddAccessAllowedAce,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetLengthSid, GetTokenInformation, InitializeAcl,
        InitializeSecurityDescriptor, OWNER_SECURITY_INFORMATION, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR, SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ,
        FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
        OPEN_ALWAYS, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        JobObjects::{
            JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectExtendedLimitInformation, QueryInformationJobObject,
        },
        Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READWRITE, UnmapViewOfFile,
        },
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, PeekNamedPipe,
            WaitNamedPipeW,
        },
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{CreateEventW, GetCurrentProcess, INFINITE, OpenProcessToken, SetEvent, WaitForMultipleObjects},
    },
    UI::Shell::GetUserProfileDirectoryW,
};

use crate::{
    digest::B3,
    sys::{fs, rt::Mutex},
};

#[expect(unsafe_code, reason = "takes ownership of one new Windows handle")]
fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: each caller passes one new, non-inherited handle. This owner closes it once.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn sid_pointer(sid: &[usize]) -> *mut std::ffi::c_void {
    sid.as_ptr().cast_mut().cast()
}

/// One explicit user-only DACL. Aligned storage keeps its ACL pointer valid through each native call.
struct Access {
    descriptor: SECURITY_DESCRIPTOR,
    acl: Vec<usize>,
}

impl Access {
    #[expect(unsafe_code, reason = "builds a user-only Windows security descriptor")]
    fn new(sid: &[usize]) -> io::Result<Self> {
        // SAFETY: the SID comes from TokenUser. The vectors have native alignment and sufficient storage.
        unsafe {
            let bytes = size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>()
                + usize::try_from(GetLengthSid(sid_pointer(sid))).map_err(io::Error::other)?;
            let mut access = Self {
                descriptor: SECURITY_DESCRIPTOR::default(),
                acl: vec![0; bytes.div_ceil(size_of::<usize>())],
            };
            let acl = access.acl.as_mut_ptr().cast();
            if InitializeAcl(acl, u32::try_from(bytes).map_err(io::Error::other)?, ACL_REVISION) == 0
                || AddAccessAllowedAce(acl, ACL_REVISION, GENERIC_ALL, sid_pointer(sid)) == 0
                || InitializeSecurityDescriptor((&raw mut access.descriptor).cast(), 1) == 0
                || SetSecurityDescriptorOwner((&raw mut access.descriptor).cast(), sid_pointer(sid), 0) == 0
                || SetSecurityDescriptorDacl((&raw mut access.descriptor).cast(), 1, acl, 0) == 0
                || SetSecurityDescriptorControl(
                    (&raw mut access.descriptor).cast(),
                    SE_DACL_PROTECTED,
                    SE_DACL_PROTECTED,
                ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(access)
        }
    }

    fn attributes(&mut self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).expect("a native record fits u32"),
            lpSecurityDescriptor: (&raw mut self.descriptor).cast(),
            bInheritHandle: 0,
        }
    }
}

/// The process token selects both profile and SID. Environment variables select neither.
#[derive(Clone, Debug)]
pub(super) struct Namespace {
    pub(super) dir: PathBuf,
    /// The root that `SUBROSA_ADMISSION` names, or `None` for the root of the user.
    pub(super) chosen: Option<PathBuf>,
    sid: Arc<Vec<usize>>,
    name: String,
}

/// The program of each detached helper of subrosa on Windows: the admission service, custody, a sweep, and a flush.
/// Windows deletes no program that a process runs, and the service can run for hours under an
/// editor. So a helper runs a copy of this build, and the user can replace or delete the program of each command.
///
/// The copy is in the parent of the namespace directory, which each boot of the host shares. Its name holds a digest of
/// the build (`store::build`), which the copy keeps, as a copy keeps the time of its file. One process at a time writes
/// a copy, through a temporary file and a rename, and each other writer waits for it. Then it removes each other copy
/// that no process runs or holds. A copy that stays goes at a later write.
pub(crate) fn helper_program() -> io::Result<PathBuf> {
    /// The copy, and a handle that prevents its removal until this process ends.
    static PROGRAM: Mutex<Option<(PathBuf, File)>> = Mutex::new(None);
    let mut program = PROGRAM.lock();
    if let Some((program, _)) = &*program {
        return Ok(program.clone());
    }
    let namespace = Namespace::open()?;
    let dir = (namespace.dir.parent()).ok_or_else(|| io::Error::other("the user namespace has no parent directory"))?;
    let name = format!("sr-{}.exe", B3::of(crate::store::build().as_bytes()).hex().digits(24));
    let copy = dir.join(&name);
    let hold = || File::options().read(true).share_mode(FILE_SHARE_READ).open(&copy);
    let mut held = hold();
    if held.is_err() {
        let writing = fs::Lock::from(fs::open_lock(&dir.join("program.lock"))?);
        fs::wait_lock(&writing)?;
        held = hold();
        if held.is_err() {
            let temporary = dir.join(format!("{name}.new"));
            std::fs::copy(std::env::current_exe()?, &temporary)?;
            std::fs::rename(&temporary, &copy)?;
            held = hold();
            for entry in std::fs::read_dir(dir)?.flatten() {
                let other = entry.file_name();
                if other != *name && other.to_str().is_some_and(|other| other.starts_with("sr-")) {
                    // A running service can still hold its old executable. A later installation can remove it.
                    drop(std::fs::remove_file(entry.path()));
                }
            }
        }
    }
    *program = Some((copy.clone(), held?));
    Ok(copy)
}

impl Namespace {
    #[expect(unsafe_code, reason = "reads the native token user and profile")]
    pub(super) fn open() -> io::Result<Self> {
        let chosen = super::chosen()?;
        // SAFETY: each output has native alignment. The returned SID is copied before its token buffer drops.
        unsafe {
            let mut token = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = owned(token)?;
            let mut bytes = 0;
            GetTokenInformation(token.as_raw_handle(), TokenUser, ptr::null_mut(), 0, &raw mut bytes);
            let mut user = vec![
                0usize;
                usize::try_from(bytes)
                    .map_err(io::Error::other)?
                    .div_ceil(size_of::<usize>())
            ];
            if GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                user.as_mut_ptr().cast(),
                bytes,
                &raw mut bytes,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let source = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            let bytes = usize::try_from(GetLengthSid(source)).map_err(io::Error::other)?;
            let mut sid = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            ptr::copy_nonoverlapping(source.cast::<u8>(), sid.as_mut_ptr().cast::<u8>(), bytes);
            let mut units = 0;
            GetUserProfileDirectoryW(token.as_raw_handle(), ptr::null_mut(), &raw mut units);
            let mut profile = vec![0u16; usize::try_from(units).map_err(io::Error::other)?];
            if GetUserProfileDirectoryW(token.as_raw_handle(), profile.as_mut_ptr(), &raw mut units) == 0 {
                return Err(io::Error::last_os_error());
            }
            profile.truncate(profile.iter().position(|&unit| unit == 0).unwrap_or(profile.len()));
            let root = chosen.clone().unwrap_or_else(|| {
                (PathBuf::from(OsString::from_wide(&profile)))
                    .join("AppData")
                    .join("Local")
                    .join("sr-admission-v1")
            });
            let namespace = super::namespace();
            let dir = root.join(&namespace);
            let mut access = Access::new(&sid)?;
            let attributes = access.attributes();
            for part in [&root, &dir] {
                let path: Vec<_> = part.as_os_str().encode_wide().chain([0]).collect();
                if CreateDirectoryW(path.as_ptr(), &raw const attributes) == 0
                    && io::Error::last_os_error().raw_os_error() != Some(ERROR_ALREADY_EXISTS.cast_signed())
                {
                    return Err(io::Error::last_os_error());
                }
                let handle = owned(CreateFileW(
                    path.as_ptr(),
                    FILE_GENERIC_READ,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                    ptr::null_mut(),
                ))?;
                private(&handle, &sid)?;
            }
            let key = std::slice::from_raw_parts(sid.as_ptr().cast::<u8>(), bytes);
            // The pipes and the objects of a chosen root name it by the digest of its UTF-16 text.
            let chosen_name = chosen.as_ref().map_or_else(String::new, |root| {
                let text: Vec<u8> = root.as_os_str().encode_wide().flat_map(u16::to_le_bytes).collect();
                format!("-{}", B3::of(&text).hex().digits(24))
            });
            let name = format!("tsm-{}{chosen_name}-{namespace}", B3::of(key).hex().digits(24));
            Ok(Self {
                dir,
                chosen,
                sid: Arc::new(sid),
                name,
            })
        }
    }

    #[expect(unsafe_code, reason = "opens and validates private machine state")]
    pub(super) fn file(&self, name: &str) -> io::Result<File> {
        let path: Vec<_> = self.dir.join(name).as_os_str().encode_wide().chain([0]).collect();
        let mut access = Access::new(&self.sid)?;
        let attributes = access.attributes();
        // SAFETY: the path ends with NUL. The security descriptor lives through this call.
        let handle = owned(unsafe {
            CreateFileW(
                path.as_ptr(),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &raw const attributes,
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                ptr::null_mut(),
            )
        })?;
        private(&handle, &self.sid)?;
        Ok(File::from(handle))
    }

    fn pipe(&self, endpoint: &str) -> Vec<u16> {
        let name = if endpoint == "control" {
            self.name.clone()
        } else {
            format!("{}-{endpoint}", self.name)
        };
        format!(r"\\.\pipe\{name}").encode_utf16().chain([0]).collect()
    }

    pub(super) fn remove_endpoint(&self, _endpoint: &str) -> io::Result<()> {
        Ok(())
    }

    #[expect(unsafe_code, reason = "connects to the private admission pipe")]
    pub(super) fn connect(&self, endpoint: &str) -> io::Result<Stream> {
        let pipe = self.pipe(endpoint);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // SAFETY: the path ends with NUL. The pipe handle cannot be inherited.
            let handle = unsafe {
                CreateFileW(
                    pipe.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
                return Stream::new(owned(handle)?);
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_PIPE_BUSY.cast_signed()) {
                return Err(error);
            }
            let millis = u32::try_from(deadline.saturating_duration_since(Instant::now()).as_millis())
                .expect("the pipe wait has a ten-second bound");
            if millis == 0 {
                return Err(io::ErrorKind::TimedOut.into());
            }
            // SAFETY: the path stays live. The kernel wakes when an instance accepts another client.
            if unsafe { WaitNamedPipeW(pipe.as_ptr(), millis) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }

    pub(super) fn listen(&self, endpoint: &str) -> io::Result<(Listener, Stop)> {
        let stop = Arc::new(event(true)?);
        Ok((
            Listener {
                namespace: self.clone(),
                endpoint: endpoint.to_owned(),
                stop: Arc::clone(&stop),
            },
            Stop(stop),
        ))
    }

    #[expect(unsafe_code, reason = "opens the user's native capacity wake")]
    pub(super) fn wake(&self) -> io::Result<Wake> {
        let name: Vec<_> = format!("Global\\{}", self.name).encode_utf16().chain([0]).collect();
        let mut access = Access::new(&self.sid)?;
        let attributes = access.attributes();
        // SAFETY: the name and descriptor live through this call. Auto-reset preserves one pending wake.
        Ok(Wake(Arc::new(owned(unsafe {
            CreateEventW(&raw const attributes, 0, 0, name.as_ptr())
        })?)))
    }
}

#[expect(unsafe_code, reason = "validates an opened private Windows object")]
fn private(handle: &OwnedHandle, sid: &[usize]) -> io::Result<()> {
    // SAFETY: the returned descriptor owns its SID and ACL. It stays live until the checks end.
    unsafe {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if GetFileInformationByHandle(handle.as_raw_handle(), &raw mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 || info.nNumberOfLinks > 1 {
            return Err(privacy());
        }
        let mut owner = ptr::null_mut();
        let mut acl = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        let error = GetSecurityInfo(
            handle.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner,
            ptr::null_mut(),
            &raw mut acl,
            ptr::null_mut(),
            &raw mut descriptor,
        );
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error.cast_signed()));
        }
        let check = || {
            if owner.is_null() || acl.is_null() || EqualSid(owner, sid_pointer(sid)) == 0 || (*acl).AceCount == 0 {
                return false;
            }
            let bytes = usize::try_from(GetLengthSid(sid_pointer(sid))).expect("a native SID length fits usize");
            let expected = std::slice::from_raw_parts(sid.as_ptr().cast::<u8>(), bytes);
            for index in 0..u32::from((*acl).AceCount) {
                let mut ace = ptr::null_mut();
                if GetAce(acl, index, &raw mut ace) == 0 {
                    return false;
                }
                let header = &*ace.cast::<ACE_HEADER>();
                let offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
                if header.AceType != 0 || usize::from(header.AceSize) < offset + bytes {
                    return false;
                }
                let actual = std::slice::from_raw_parts(ace.cast::<u8>().add(offset), bytes);
                if actual != expected {
                    return false;
                }
            }
            true
        };
        let valid = check();
        LocalFree(descriptor);
        if valid { Ok(()) } else { Err(privacy()) }
    }
}

fn privacy() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "machine state is not private to the token user",
    )
}

#[expect(unsafe_code, reason = "creates a non-inherited local event")]
fn event(manual: bool) -> io::Result<OwnedHandle> {
    // SAFETY: this unnamed event has default process security and no inheritable handle.
    owned(unsafe { CreateEventW(ptr::null(), i32::from(manual), 0, ptr::null()) })
}

#[derive(Debug)]
pub(super) struct Stop(Arc<OwnedHandle>);

impl Drop for Stop {
    #[expect(unsafe_code, reason = "wakes the native listener before join")]
    fn drop(&mut self) {
        // SAFETY: this owner retains the live native handle or mapping until the call ends.
        unsafe {
            SetEvent(self.0.as_raw_handle());
        }
    }
}

#[derive(Debug)]
pub(super) struct Listener {
    namespace: Namespace,
    endpoint: String,
    stop: Arc<OwnedHandle>,
}

impl Listener {
    /// Windows removes no namespace whose service runs: the service maps its ledger, and runs from a copy in the root.
    /// So the listener needs no watch of its namespace.
    pub(super) const fn watch(&mut self, _namespace: &Namespace) {}

    #[expect(unsafe_code, reason = "waits for a pipe connection, a refund or service shutdown")]
    pub(super) fn accept(&self, refunds: Option<(&Wake, &dyn Fn())>) -> io::Result<Stream> {
        let mut access = Access::new(&self.namespace.sid)?;
        let attributes = access.attributes();
        // SAFETY: the buffers and OVERLAPPED stay live until completion, including after cancellation.
        unsafe {
            let handle = owned(CreateNamedPipeW(
                self.namespace.pipe(&self.endpoint).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &raw const attributes,
            ))?;
            let done = event(true)?;
            let mut operation = OVERLAPPED {
                hEvent: done.as_raw_handle(),
                ..OVERLAPPED::default()
            };
            if ConnectNamedPipe(handle.as_raw_handle(), &raw mut operation) == 0 {
                match io::Error::last_os_error()
                    .raw_os_error()
                    .map(|error| error.cast_unsigned())
                {
                    // The client connected before this call. With no data it also closed, so its stream ends at the first
                    // read, as that of each client that dies.
                    Some(ERROR_PIPE_CONNECTED | ERROR_NO_DATA) => {}
                    Some(ERROR_IO_PENDING) => {
                        let event = refunds.map_or(std::ptr::null_mut(), |(wake, _)| wake.0.as_raw_handle());
                        let handles = [self.stop.as_raw_handle(), done.as_raw_handle(), event];
                        let count = if refunds.is_some() { 3 } else { 2 };
                        // A refund leaves the same overlapped connection pending.
                        let woke = loop {
                            let reason = WaitForMultipleObjects(count, handles.as_ptr(), 0, INFINITE);
                            if let Some((_, notify)) = refunds
                                && reason == WAIT_OBJECT_0 + 2
                            {
                                notify();
                            } else {
                                break reason;
                            }
                        };
                        let mut bytes = 0;
                        if woke != WAIT_OBJECT_0 + 1 {
                            CancelIoEx(handle.as_raw_handle(), &raw const operation);
                            GetOverlappedResult(handle.as_raw_handle(), &raw const operation, &raw mut bytes, 1);
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        if GetOverlappedResult(handle.as_raw_handle(), &raw const operation, &raw mut bytes, 0) == 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    _ => return Err(io::Error::last_os_error()),
                }
            }
            Stream::new(handle)
        }
    }
}

#[derive(Debug)]
struct Pipe {
    handle: OwnedHandle,
    closed: Mutex<bool>,
}

enum Buffer<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

/// Each reader or writer has its own completion event. Closing serializes with operation submission.
#[derive(Debug)]
pub(super) struct Stream {
    pipe: Arc<Pipe>,
    done: OwnedHandle,
}

impl Stream {
    fn new(handle: OwnedHandle) -> io::Result<Self> {
        Ok(Self {
            pipe: Arc::new(Pipe {
                handle,
                closed: Mutex::new(false),
            }),
            done: event(true)?,
        })
    }

    #[expect(unsafe_code, reason = "waits for a bounded native pipe transfer")]
    fn transfer(&mut self, bytes: Buffer<'_>) -> io::Result<usize> {
        let closed = self.pipe.closed.lock();
        if *closed {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let count = match &bytes {
            Buffer::Read(bytes) => bytes.len(),
            Buffer::Write(bytes) => bytes.len(),
        };
        let count = u32::try_from(count.min(u32::MAX as usize)).expect("the transfer length fits u32");
        let mut operation = OVERLAPPED {
            hEvent: self.done.as_raw_handle(),
            ..OVERLAPPED::default()
        };
        let mut transferred = 0;
        // SAFETY: Read/Write retain the borrowed buffer and operation until GetOverlappedResult returns.
        unsafe {
            let issued = match bytes {
                Buffer::Read(bytes) => ReadFile(
                    self.pipe.handle.as_raw_handle(),
                    bytes.as_mut_ptr(),
                    count,
                    &raw mut transferred,
                    &raw mut operation,
                ),
                Buffer::Write(bytes) => WriteFile(
                    self.pipe.handle.as_raw_handle(),
                    bytes.as_ptr(),
                    count,
                    &raw mut transferred,
                    &raw mut operation,
                ),
            };
            let pending =
                issued == 0 && io::Error::last_os_error().raw_os_error() == Some(ERROR_IO_PENDING.cast_signed());
            if issued == 0 && !pending {
                return Err(io::Error::last_os_error());
            }
            drop(closed);
            if pending
                && GetOverlappedResult(
                    self.pipe.handle.as_raw_handle(),
                    &raw const operation,
                    &raw mut transferred,
                    1,
                ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(transferred as usize)
    }
}

impl Read for Stream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.transfer(Buffer::Read(bytes))
    }
}
impl Write for Stream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.transfer(Buffer::Write(bytes))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn copy(stream: &Stream) -> io::Result<Stream> {
    Ok(Stream {
        pipe: Arc::clone(&stream.pipe),
        done: event(true)?,
    })
}

#[expect(unsafe_code, reason = "cancels native pipe transfers before their helpers join")]
pub(super) fn close(stream: &Stream) {
    let mut closed = stream.pipe.closed.lock();
    *closed = true;
    // SAFETY: the handle remains live until all copies end. A transfer cannot start after this cancellation.
    unsafe {
        CancelIoEx(stream.pipe.handle.as_raw_handle(), ptr::null());
    }
}

/// Checks native peer closure before it can permit reservation return.
pub(super) fn closed(stream: &Stream) -> bool {
    // SAFETY: the stream keeps the pipe live. PeekNamedPipe changes no read position.
    #[expect(unsafe_code, reason = "check native custody peer closure")]
    unsafe {
        PeekNamedPipe(
            stream.pipe.handle.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) == 0
    }
}

#[derive(Debug)]
pub(super) struct Mapping {
    address: NonNull<u8>,
    _mapping: OwnedHandle,
    _file: File,
}

// SAFETY: all shared words have aligned atomic access. The last owner unmaps after every borrow ends.
#[expect(unsafe_code, reason = "shared atomic machine counters")]
unsafe impl Send for Mapping {}
// SAFETY: as above. The mapping has no mutable Rust view.
#[expect(unsafe_code, reason = "shared atomic machine counters")]
unsafe impl Sync for Mapping {}

impl Mapping {
    #[expect(unsafe_code, reason = "maps the fixed shared machine ledger")]
    pub(super) fn open(file: File, bytes: usize) -> io::Result<Self> {
        if file.metadata()?.len() != bytes as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the machine mapping has the wrong size",
            ));
        }
        // SAFETY: the file has the exact mapping length. The owned mapping outlives its view.
        unsafe {
            let mapping = owned(CreateFileMappingW(
                file.as_raw_handle(),
                ptr::null(),
                PAGE_READWRITE,
                0,
                0,
                ptr::null(),
            ))?;
            let view = MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, bytes);
            let address = NonNull::new(view.Value.cast()).ok_or_else(io::Error::last_os_error)?;
            Ok(Self {
                address,
                _mapping: mapping,
                _file: file,
            })
        }
    }
    pub(super) const fn address(&self) -> NonNull<u8> {
        self.address
    }
}
impl Drop for Mapping {
    #[expect(unsafe_code, reason = "unmaps the owned machine ledger")]
    fn drop(&mut self) {
        // SAFETY: this owner retains the live native handle or mapping until the call ends.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.address.as_ptr().cast(),
            });
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Wake(Arc<OwnedHandle>);
impl Wake {
    #[expect(unsafe_code, reason = "notifies the machine capacity driver")]
    pub(super) fn post(&self) {
        // SAFETY: Arc keeps the event live during this notification.
        unsafe {
            SetEvent(self.0.as_raw_handle());
        }
    }
}

/// The memory facts of the host. Windows charges each committed byte to the commit limit: physical memory and the page
/// files. A host with no page file runs out of commit while physical memory is free, and then each allocation fails. So
/// the available bytes are the smaller of the free physical memory and the commit that this process can still make.
#[expect(
    unsafe_code,
    reason = "reads physical memory, the remaining commit, and live pressure"
)]
pub(super) fn memory() -> io::Result<super::Memory> {
    let mut info = MEMORYSTATUSEX {
        dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).expect("a native record fits u32"),
        ..MEMORYSTATUSEX::default()
    };
    // SAFETY: the record has the size that GlobalMemoryStatusEx requires.
    if unsafe { GlobalMemoryStatusEx(&raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(super::Memory {
        total: info.ullTotalPhys,
        limit: limit().map(|limit| (limit, None)),
        available: Some(info.ullAvailPhys.min(info.ullAvailPageFile)),
        pressure: info.dwMemoryLoad >= 95,
    })
}

/// The job or process memory ceiling of this root.
#[expect(unsafe_code, reason = "reads the native job memory limit")]
pub(super) fn limit() -> Option<u64> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: the call receives the record and its size for JobObjectExtendedLimitInformation.
    unsafe {
        let mut limit: Option<u64> = None;
        if QueryInformationJobObject(
            ptr::null_mut(),
            JobObjectExtendedLimitInformation,
            (&raw mut limits).cast(),
            u32::try_from(size_of_val(&limits)).expect("a native record fits u32"),
            ptr::null_mut(),
        ) != 0
        {
            if limits.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_JOB_MEMORY != 0 {
                limit = Some(limits.JobMemoryLimit as u64);
            }
            if limits.BasicLimitInformation.LimitFlags & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0 {
                let bytes = limits.ProcessMemoryLimit as u64;
                limit = Some(limit.map_or(bytes, |old| old.min(bytes)));
            }
        }
        limit
    }
}
