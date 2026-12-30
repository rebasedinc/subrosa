//! Windows process trees: one Job Object for each child. The child starts suspended, so each descendant starts in
//! the job. Only a descendant that asks to leave it (`CREATE_BREAKAWAY_FROM_JOB`) leaves it.

mod draft;
mod pipe;
pub(crate) use draft::{DraftSource, Prepared};
pub(in crate::sys) use pipe::Pipe;

use std::{
    ffi::{OsString, c_void},
    fs::{self, File},
    io::{self, Read as _, Write as _},
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    task::Poll,
    time::Duration,
};

use tokio::sync::Notify;

use crate::format::trace::metadata;

#[path = "../../../tracer/src/inject.rs"]
mod inject;

use windows_sys::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
            JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_SUSPENDED, DETACHED_PROCESS, GetCurrentProcess, INFINITE, OpenProcess, PROCESS_DUP_HANDLE,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, RegisterWaitForSingleObject, ResumeThread,
            THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME, UnregisterWaitEx, WT_EXECUTEINWAITTHREAD, WT_EXECUTEONLYONCE,
            WaitForSingleObject,
        },
    },
};

/// A process can leave the job. Check the PID even when the job is empty.
#[expect(unsafe_code, reason = "open a process for an immediate wait")]
pub(crate) fn gone(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
    // SAFETY: OpenProcess takes a numeric ID. A non-null result gives ownership of the handle.
    let mut process = unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER.cast_signed());
        }
        OwnedHandle::from_raw_handle(handle)
    };
    matches!(super::running(&mut process), Ok(false))
}

/// Starts subrosa again in a process of its own, with the environment of subrosa and `variables` in place of those of
/// their names. The process gets no handle of subrosa and no console, and leaves a job of the caller of subrosa where
/// the job lets it. It runs the copy of this build that `rt::helper_program` gives, in the directory of that copy, so
/// it keeps no program and no directory of the user or of a store in use: Windows cannot remove the working directory
/// of a process, and the process can outlive the tree that started it.
pub(crate) fn start_sr(
    args: &[&std::ffi::OsStr],
    variables: &[(&std::ffi::OsStr, &std::ffi::OsStr)],
) -> io::Result<OwnedHandle> {
    let program = crate::sys::rt::helper_program()?;
    let dir = (program.parent()).ok_or_else(|| io::Error::other("the helper program has no directory"))?;
    super::detach_program(&program, args, variables, dir)
}

/// The variable that names the endpoint of the PDB server of `cl.exe` (`mspdbsrv.exe`). Each tree gets one of its own
/// ([`Tree::spawn`]). Its value names the tree, not an input, so no trace keys it.
pub(crate) const PDB_ENDPOINT: &str = "_MSPDBSRV_ENDPOINT_";

/// The argument of the process of subrosa that opens a file with the shell ([`opened`]).
pub const OPEN: &str = "--sr-open";

/// Opens `path` with the verb `open` of the shell: the program that the user chose for its type.
/// `ShellExecuteW` starts that program from the process that calls it, and a process in the job of subrosa
/// dies with subrosa. So a process of subrosa outside the job calls it, and subrosa waits for that process. Its exit
/// code is the error of the shell. The shell returns when it gave the file to the program, and does not wait for it.
pub(super) fn open(path: &std::path::Path) -> io::Result<()> {
    let status = super::attached(
        &std::env::current_exe()?,
        &[std::ffi::OsStr::new(OPEN), path.as_os_str()],
    )?;
    match status.code() {
        Some(0) => Ok(()),
        Some(code) => Err(io::Error::from_raw_os_error(code)),
        None => Err(io::Error::other(format!(
            "the process that opens the file ends with {status}"
        ))),
    }
}

/// The process that `open` of this module starts: opens `path` with the verb `open` of the shell, and exits with 0 or the
/// error of the shell.
#[expect(
    unsafe_code,
    reason = "a foreign call that opens a file with the program of its type"
)]
pub fn opened(path: &std::path::Path) -> ! {
    use windows_sys::Win32::{
        Foundation::{HINSTANCE, HWND},
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        UI::WindowsAndMessaging::SW_SHOWNORMAL,
    };
    type ShellExecute =
        unsafe extern "system" fn(HWND, *const u16, *const u16, *const u16, *const u16, i32) -> HINSTANCE;
    // SAFETY: the helper loads the desktop shell from System32 and keeps it until the helper exits.
    let shell = unsafe {
        LoadLibraryExW(
            windows_sys::w!("shell32.dll"),
            ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    let address = (!shell.is_null()).then(|| {
        // SAFETY: the module is loaded. The name ends in NUL.
        unsafe { GetProcAddress(shell, c"ShellExecuteW".as_ptr().cast()) }
    });
    let Some(Some(address)) = address else {
        std::process::exit(io::Error::last_os_error().raw_os_error().unwrap_or(1));
    };
    let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: ShellExecute is the native signature of ShellExecuteW. Both strings live through the call.
    let opened = unsafe {
        let execute = std::mem::transmute::<unsafe extern "system" fn() -> isize, ShellExecute>(address);
        execute(
            ptr::null_mut(),
            windows_sys::w!("open"),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // A value above 32 is a success. Else the value is the error when the shell sets no error of the thread.
    let code = match opened.addr() > 32 {
        true => 0,
        false => (io::Error::last_os_error().raw_os_error().filter(|&code| code != 0))
            .unwrap_or_else(|| i32::try_from(opened.addr()).map_or(1, |code| code.max(1))),
    };
    std::process::exit(code)
}

/// Starts `exe` with the native settings used by [`start_sr`]. The process leaves the job of its tree where the job
/// lets it, so it is no part of a traced run: it gets no variable of the trace (`SUBROSA_TRACE*`), and a subrosa helper
/// then loads no tracer. Else it would keep the tracer library of a store in use after the run, and Windows cannot
/// remove a library that a process runs.
#[expect(unsafe_code, reason = "foreign calls that start a process with no handle of subrosa")]
pub(super) fn detach_program(
    exe: &std::path::Path,
    args: &[&std::ffi::OsStr],
    variables: &[(&std::ffi::OsStr, &std::ffi::OsStr)],
    dir: &std::path::Path,
) -> io::Result<OwnedHandle> {
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, PROCESS_INFORMATION,
        STARTUPINFOW,
    };
    let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
    let mut environment: Vec<u16> = Vec::new();
    let given = variables
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()));
    let traced = |name: &std::ffi::OsStr| {
        (name.to_str()).is_some_and(|name| {
            name.get(..13)
                .is_some_and(|head| head.eq_ignore_ascii_case("SUBROSA_TRACE"))
        })
    };
    let inherited =
        std::env::vars_os().filter(|(name, _)| !traced(name) && !variables.iter().any(|(other, _)| name == other));
    for (name, value) in inherited.chain(given) {
        environment.extend(
            name.encode_wide()
                .chain([u16::from(b'=')])
                .chain(value.encode_wide())
                .chain([0]),
        );
    }
    if environment.is_empty() {
        environment.push(0);
    }
    environment.push(0);
    let program = wide(exe.as_os_str());
    let mut line = crate::format::response::quote_windows(exe.as_os_str().encode_wide());
    for arg in args {
        line.push(u16::from(b' '));
        line.extend(crate::format::response::quote_windows(arg.encode_wide()));
    }
    line.push(0);
    let dir = wide(dir.as_os_str());
    let startup = STARTUPINFOW {
        cb: u32::try_from(size_of::<STARTUPINFOW>()).unwrap_or(u32::MAX),
        ..STARTUPINFOW::default()
    };
    let mut started = PROCESS_INFORMATION::default();
    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT;
    // No handle of subrosa goes to the process, so no pipe of the caller of subrosa stays open.
    let mut start = |flags| {
        // SAFETY: each string ends with a NUL, the environment with two, and each pointer outlives the call.
        unsafe {
            CreateProcessW(
                program.as_ptr(),
                line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                flags,
                environment.as_ptr().cast(),
                dir.as_ptr(),
                &raw const startup,
                &raw mut started,
            )
        }
    };
    outside(|breakaway| match start(flags | breakaway) {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    })?;
    // SAFETY: `CreateProcessW` gave two new handles that nothing else owns.
    let (process, _) = unsafe {
        (
            OwnedHandle::from_raw_handle(started.hProcess),
            OwnedHandle::from_raw_handle(started.hThread),
        )
    };
    Ok(process)
}

/// Starts a process outside the job of subrosa, so that it outlives subrosa: `start` takes the creation flag that
/// leaves the job. A job of the caller of subrosa can forbid that. Then the process starts in that job, but not when
/// subrosa holds its own job, because the end of subrosa kills each process of that job.
pub(super) fn outside<T>(mut start: impl FnMut(u32) -> io::Result<T>) -> io::Result<T> {
    use windows_sys::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;
    start(CREATE_BREAKAWAY_FROM_JOB).or_else(|error| match ROOT.get() {
        Some(_) => Err(error),
        None => start(0),
    })
}

/// Whether environment names match under the Windows uppercase table.
pub(crate) fn same_variable(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        return left.eq_ignore_ascii_case(right);
    }
    let left: Vec<u16> = left.encode_utf16().collect();
    let right: Vec<u16> = right.encode_utf16().collect();
    let (Ok(left_len), Ok(right_len)) = (i32::try_from(left.len()), i32::try_from(right.len())) else {
        return false;
    };
    // SAFETY: both slices hold the stated number of UTF-16 code units. The call retains neither pointer.
    #[expect(unsafe_code, reason = "the Windows environment-name comparison")]
    unsafe {
        CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1) == CSTR_EQUAL
    }
}

/// One child's Job Object. Closing its last handle kills each member, also when `sr` dies.
#[derive(Debug)]
pub(super) struct Tree {
    job: OwnedHandle,
    filter: Option<draft::Filter>,
    /// The job owns the startup settings until its last descendant exits.
    _observer: Option<File>,
    /// The job was seen empty.
    gone: bool,
}

/// The parent holds this job through its process lifetime. Children enter it during creation.
static ROOT: OnceLock<Result<OwnedHandle, i32>> = OnceLock::new();

#[expect(unsafe_code, reason = "put the parent in its native lifetime job")]
fn root_job() -> io::Result<&'static OwnedHandle> {
    match ROOT.get_or_init(|| {
        let create = || -> io::Result<OwnedHandle> {
            let root = job(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK)?;
            // SAFETY: the job is live and the current-process pseudo handle is valid.
            if unsafe { AssignProcessToJobObject(root.as_raw_handle(), GetCurrentProcess()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(root)
        };
        create().map_err(|error| error.raw_os_error().unwrap_or(31))
    }) {
        Ok(job) => Ok(job),
        Err(error) => Err(io::Error::from_raw_os_error(*error)),
    }
}

/// The keeper duplicates this job before it can expose a native CPU permit.
pub(crate) fn completion_info() -> io::Result<(u64, String)> {
    let handle = root_job()?.as_raw_handle().addr();
    Ok((u64::try_from(handle).map_err(io::Error::other)?, String::new()))
}

/// The live ancestors of this process, nearest first, at most 32. Each tree of an action is a job that a descendant
/// leaves only on request, and such a process is no part of the tree. So a process outside any job has none to read.
/// Windows keeps the ID of a parent that ended, and a later process can take that ID. So the chain ends at a parent
/// that ended or that started after its child. It also ends at a parent that this user cannot open, because such a
/// process holds no reservation of this user.
#[expect(unsafe_code, reason = "Windows calls")]
pub(crate) fn trees() -> io::Result<Vec<u32>> {
    use windows_sys::Win32::{
        Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER},
        System::{
            JobObjects::IsProcessInJob,
            Threading::{GetProcessTimes, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process: HANDLE,
            class: u32,
            information: *mut c_void,
            length: u32,
            returned: *mut u32,
        ) -> i32;
    }
    /// `PROCESS_BASIC_INFORMATION`, the information class 0.
    #[repr(C)]
    #[derive(Default)]
    struct Basic {
        status: i32,
        peb: usize,
        affinity: usize,
        priority: i32,
        process: usize,
        parent: usize,
    }
    // The ID of the parent and the creation time of a live process, in units of 100 ns.
    let read = |process: HANDLE| -> io::Result<(usize, u64)> {
        let mut basic = Basic::default();
        let length = u32::try_from(size_of::<Basic>()).map_err(io::Error::other)?;
        // SAFETY: the handle is live, and the buffer has the stated length of this information class.
        let status = unsafe { NtQueryInformationProcess(process, 0, (&raw mut basic).cast(), length, ptr::null_mut()) };
        if status < 0 {
            return Err(io::Error::other(format!(
                "the process query fails with status {status:#x}"
            )));
        }
        let (mut creation, mut exit, mut kernel, mut user) = Default::default();
        // SAFETY: the handle is live, and each pointer names a local FILETIME.
        if unsafe {
            GetProcessTimes(
                process,
                &raw mut creation,
                &raw mut exit,
                &raw mut kernel,
                &raw mut user,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let windows_sys::Win32::Foundation::FILETIME {
            dwLowDateTime: low,
            dwHighDateTime: high,
        } = creation;
        Ok((basic.parent, u64::from(high) << 32 | u64::from(low)))
    };
    let mut in_job = 0;
    // SAFETY: the pseudo handle of this process needs no close, and a null job asks about any job.
    if unsafe { IsProcessInJob(GetCurrentProcess(), ptr::null_mut(), &raw mut in_job) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut ancestors = Vec::new();
    if in_job == 0 {
        return Ok(ancestors);
    }
    // SAFETY: the pseudo handle of this process needs no close.
    let (mut parent, mut born) = read(unsafe { GetCurrentProcess() })?;
    while let Ok(id) = u32::try_from(parent)
        && id != 0
        && ancestors.len() < 32
        && !ancestors.contains(&id)
    {
        // SAFETY: OpenProcess takes no borrowed pointer. A returned handle has one owner here.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            let ends = [ERROR_INVALID_PARAMETER, ERROR_ACCESS_DENIED].map(|code| Some(code.cast_signed()));
            if ends.contains(&error.raw_os_error()) {
                break;
            }
            return Err(error);
        }
        // SAFETY: OpenProcess returns this new owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let (next, started) = read(handle.as_raw_handle())?;
        if started > born {
            break;
        }
        ancestors.push(id);
        (parent, born) = (next, started);
    }
    Ok(ancestors)
}

/// A native parent handle and the whole-root job. No process ID is reused through these handles.
#[derive(Debug)]
pub(crate) struct Completion {
    parent: OwnedHandle,
    job: OwnedHandle,
}

impl Completion {
    #[expect(unsafe_code, reason = "duplicate the native root job from its live parent")]
    pub(crate) fn open(process: u32, handle: u64, name: &str) -> io::Result<Self> {
        if handle == 0 || !name.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid process completion"));
        }
        // SAFETY: OpenProcess takes no borrowed pointers. The returned handle has one owner here.
        let parent = unsafe { OpenProcess(PROCESS_DUP_HANDLE | PROCESS_SYNCHRONIZE, 0, process) };
        if parent.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcess returns this new owned handle.
        let parent = unsafe { OwnedHandle::from_raw_handle(parent) };
        let raw = usize::try_from(handle).map_err(io::Error::other)?;
        let mut copied = ptr::null_mut();
        // SAFETY: the source process stays open and the value names its job handle. DuplicateHandle validates it.
        if unsafe {
            DuplicateHandle(
                parent.as_raw_handle(),
                ptr::with_exposed_provenance_mut(raw),
                GetCurrentProcess(),
                &raw mut copied,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: DuplicateHandle returns this new owned handle.
        let job = unsafe { OwnedHandle::from_raw_handle(copied) };
        if accounting(&job).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "process completion is not a job",
            ));
        }
        Ok(Self { parent, job })
    }

    /// Waits for parent exit. Termination gets one request and one second for native confirmation.
    #[expect(unsafe_code, reason = "wait for the native parent handle")]
    pub(crate) fn wait(&mut self) -> io::Result<()> {
        // SAFETY: the parent handle has synchronize access and stays open through the wait.
        if unsafe { WaitForSingleObject(self.parent.as_raw_handle(), INFINITE) } != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        if self.empty()? {
            return Ok(());
        }
        // SAFETY: the keeper owns this job handle and the parent has exited.
        if unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let deadline = std::time::Instant::now() + super::GRACE;
        while !self.empty()? {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "native job cleanup timed out"));
            }
            std::thread::sleep(left.min(Duration::from_millis(10)));
        }
        Ok(())
    }

    fn empty(&self) -> io::Result<bool> {
        accounting(&self.job)
            .map(|info| info.ActiveProcesses == 0)
            .ok_or_else(io::Error::last_os_error)
    }

    /// The original parent must have exited before an empty job can release its capacity.
    pub(crate) fn confirmed(&self) -> bool {
        // SAFETY: the parent handle has synchronize access. A zero timeout samples its state.
        #[expect(unsafe_code, reason = "sample the retained native parent handle")]
        let parent = unsafe { WaitForSingleObject(self.parent.as_raw_handle(), 0) };
        parent == WAIT_OBJECT_0 && self.empty().unwrap_or(false)
    }
}

impl Tree {
    /// Grants the source filter before the compiler starts. An unsupported source stays in its private view.
    pub(super) fn protect(&mut self, prepared: Prepared) -> Option<Arc<DraftSource>> {
        assert!(self.filter.is_none(), "a suspended compiler acquires one source filter");
        self.filter = draft::Filter::request(prepared).ok();
        self.filter.as_mut().and_then(draft::Filter::source)
    }

    pub(super) fn sample(&mut self, _: &super::Context) {
        if self.filter.as_mut().is_some_and(draft::Filter::changed) {
            self.kill();
        }
    }

    /// The peak of the committed bytes of the job up to now.
    pub(super) fn footprint(&self) -> u64 {
        self.memory(super::Status::Exited(0)).peak
    }

    pub(super) fn memory(&self, status: super::Status) -> super::Memory {
        job_memory(&self.job, status)
    }

    /// Starts `command` suspended and puts it in a new job. The supervised start resumes it. With no `terminal`, the
    /// child has no console. A sharing violation waits through the file policy without blocking the root.
    ///
    /// A process of the tree can leave the job with `CREATE_BREAKAWAY_FROM_JOB`, as a Unix process leaves the group
    /// of its tree with a session of its own: the detached helper of a nested subrosa outlives the tree so. The tree
    /// also gets a PDB server endpoint of its own (`_MSPDBSRV_ENDPOINT_`). `cl.exe` starts that server in the job, so
    /// the end of the job kills it, and a compile of another tree on the same endpoint then fails with C1090.
    #[expect(unsafe_code, reason = "Windows calls")]
    pub(super) async fn spawn(
        mut command: tokio::process::Command,
        spec: &super::ProcessSpec,
        environment: &[(OsString, OsString)],
        context: &super::Context,
        token: &super::Token,
        workload: Option<&super::Workload>,
    ) -> io::Result<(Self, tokio::process::Child)> {
        static TREES: AtomicU64 = AtomicU64::new(0);
        root_job()?;
        let job = job(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK)?;
        let endpoint = format!(
            "subrosa-{}-{}",
            std::process::id(),
            TREES.fetch_add(1, Ordering::Relaxed)
        );
        let observer = if let Some(observer) = &spec.observation
            && let Some((_, dir)) = environment
                .iter()
                .find(|(name, _)| name == crate::format::trace::JOBSERVER_VARIABLE)
            && observer.settings.iter().any(|(name, _)| name == "SUBROSA_TRACE_OWN")
        {
            let mut file = File::options()
                .write(true)
                .create_new(true)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
                .open(std::path::Path::new(dir).join(&endpoint))?;
            file.write_all(&observer.block())?;
            Some(file)
        } else {
            None
        };
        command.env(PDB_ENDPOINT, endpoint);
        command.creation_flags(if spec.terminal {
            CREATE_SUSPENDED
        } else {
            CREATE_SUSPENDED | DETACHED_PROCESS
        });
        let prefix = spec
            .observation
            .as_ref()
            .map(|observer| observer.prefix.as_os_str().as_encoded_bytes())
            .or_else(|| spec.read_policy.as_ref().map(|_| b"".as_slice()));
        let mut child = unheld(|| crate::sys::tracer::delegated(prefix, || command.spawn())).await?;
        let assigned = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("a new child has no handle"))
            .and_then(|process| {
                if let Some(job) = workload.and_then(|workload| workload.job.as_ref()) {
                    // SAFETY: the job and suspended process stay live until assignment completes.
                    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                // SAFETY: both handles are live.
                match unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } {
                    0 => Err(io::Error::last_os_error()),
                    _ => Ok(()),
                }
            });
        if let Err(error) = assigned {
            // A failed kill leaves the child suspended. Retirement retries until it confirms exit.
            drop(child.start_kill());
            // The child stays suspended until it joins the job.
            super::RetiredProcess::keep(context, token, None, move || {
                if child.try_wait().is_ok_and(|status| status.is_some()) {
                    return true;
                }
                // A failed kill keeps the child and its token in retirement.
                drop(child.start_kill());
                false
            });
            return Err(error);
        }
        Ok((
            Self {
                job,
                filter: None,
                _observer: observer,
                gone: false,
            },
            child,
        ))
    }

    /// Windows has no polite stop for a whole job, so this kills it.
    pub(super) fn terminate(&self) {
        self.kill();
    }

    #[expect(unsafe_code, reason = "a Windows call")]
    pub(super) fn kill(&self) {
        if !self.gone {
            // SAFETY: the job handle is live until `self` drops.
            unsafe {
                TerminateJobObject(self.job.as_raw_handle(), 1);
            }
        }
    }

    /// The ID and the creation time of each process of the job, at most 4096. A process that ends
    /// meanwhile is gone.
    #[expect(unsafe_code, reason = "Windows calls")]
    pub(super) fn members(&mut self) -> Vec<(u32, u64)> {
        const MOST: usize = 4096;
        if self.gone {
            return Vec::new();
        }
        // `JOBOBJECT_BASIC_PROCESS_ID_LIST`: two counts, then the ID of each process.
        let mut list = vec![0usize; 1 + MOST];
        // SAFETY: the buffer holds the counts and `MOST` IDs, and the call writes at most its stated byte length. A
        // list with more processes fails, and fills what fits.
        unsafe {
            QueryInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectBasicProcessIdList,
                list.as_mut_ptr().cast(),
                u32::try_from(size_of_val(list.as_slice())).unwrap_or(0),
                ptr::null_mut(),
            );
        }
        let listed = (list[0] >> 32).min(MOST);
        (list[1..=listed].iter())
            .filter_map(|&id| {
                let id = u32::try_from(id).ok()?;
                // SAFETY: the process handle is new, and its owner closes it.
                let process = unsafe {
                    let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
                    (!process.is_null()).then(|| OwnedHandle::from_raw_handle(process))
                }?;
                Some((id, inject::created(process.as_raw_handle())?))
            })
            .collect()
    }

    /// Confirms an empty job once. A completed job is never signaled again.
    pub(super) fn empty(&mut self) -> bool {
        if self.gone
            || self.accounting().is_some_and(|info| info.ActiveProcesses == 0)
                && self.filter.as_mut().is_none_or(draft::Filter::drained)
        {
            self.filter = None;
            self.gone = true;
            true
        } else {
            false
        }
    }

    /// Polls the exit of the child with `poll`. The job keeps the CPU time of each member, so the poll records none.
    pub(super) fn reap<T>(&mut self, poll: impl FnOnce() -> Poll<T>) -> Poll<T> {
        poll()
    }

    /// The user and kernel time of each process of the job. The job counts it in units of 100 ns.
    pub(super) fn cpu(&self) -> Option<Duration> {
        job_cpu(&self.job)
    }

    fn accounting(&self) -> Option<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
        accounting(&self.job)
    }
}

#[expect(unsafe_code, reason = "reads the whole-job committed-byte peak")]
pub(super) fn job_memory(job: &OwnedHandle, status: super::Status) -> super::Memory {
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: the live job writes exactly the information record that this class specifies.
    let read = unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw mut info).cast(),
            u32::try_from(size_of_val(&info)).expect("a native record fits u32"),
            ptr::null_mut(),
        )
    };
    if read == 0 {
        return super::Memory::default();
    }
    super::Memory {
        peak: info.PeakJobMemoryUsed as u64,
        measure: crate::format::admission::Measure::CommittedKernel,
        oom: matches!(status, super::Status::Exited(code) if [0xc000_0017u32, 0xc000_012d].contains(&code.cast_unsigned())),
        limited: false,
    }
}

/// Transfer counts include all processes in the job. They need not reach a physical device.
#[expect(unsafe_code, reason = "reads workload job transfer counters")]
pub(super) fn job_io(job: &OwnedHandle) -> Option<[u64; 2]> {
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION, JobObjectBasicAndIoAccountingInformation,
    };
    let mut info = JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION::default();
    // SAFETY: the live job writes the accounting record of this class into a buffer of that exact size.
    let read = unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicAndIoAccountingInformation,
            (&raw mut info).cast(),
            u32::try_from(size_of_val(&info)).ok()?,
            ptr::null_mut(),
        )
    };
    (read != 0).then_some([info.IoInfo.ReadTransferCount, info.IoInfo.WriteTransferCount])
}

pub(super) fn job_cpu(job: &OwnedHandle) -> Option<Duration> {
    let info = accounting(job)?;
    let ticks = info.TotalUserTime.saturating_add(info.TotalKernelTime);
    Some(Duration::from_nanos(
        u64::try_from(ticks).unwrap_or(0).saturating_mul(100),
    ))
}

#[expect(unsafe_code, reason = "a Windows call")]
fn accounting(job: &OwnedHandle) -> Option<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // SAFETY: the buffer is the size that this information class writes.
    let read = unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicAccountingInformation,
            (&raw mut info).cast(),
            u32::try_from(size_of_val(&info)).ok()?,
            ptr::null_mut(),
        )
    };
    (read != 0).then_some(info)
}

/// Runs a file operation through the bounded sharing wait, without blocking the root.
async fn unheld<T>(mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut sharing = None;
    loop {
        match open() {
            Ok(opened) => return Ok(opened),
            Err(error) => {
                let sharing = sharing.get_or_insert_with(crate::sys::fs::Sharing::default);
                let Some(wait) = sharing.wait(&error) else {
                    return Err(error);
                };
                tokio::time::sleep(wait).await;
            }
        }
    }
}

/// Gives the child the write rule of `writes` ([`super::ProcessSpec::writes`], [`contain`]) and loads the tracer, before
/// the program starts. The process supervisor polls this future with its stop and deadline.
pub(super) async fn start(
    child: &mut tokio::process::Child,
    env: &[(OsString, OsString)],
    spec: &super::ProcessSpec,
    draft: Option<&DraftSource>,
) -> io::Result<()> {
    let process = child
        .raw_handle()
        .ok_or_else(|| io::Error::other("a new child has no handle"))?;
    let thread = main_thread(process)?;
    if let Some(source) = draft
        && let Some(identity) = child.id().zip(inject::created(process))
    {
        assert!(
            source.process.set(identity).is_ok(),
            "one source observation names one compiler"
        );
    }
    if !spec.writes.is_empty() || spec.read_policy.is_some() {
        let flags = env
            .iter()
            .find(|(name, _)| name == "MAKEFLAGS")
            .and_then(|(_, value)| value.to_str());
        contain(process, spec, flags).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot apply the file access rule of a child: {error}"),
            )
        })?;
    }
    if let Some(observation) = &spec.observation {
        let library: Vec<u16> = observation.library.as_os_str().encode_wide().chain([0]).collect();
        let variable = |name: &str| match name {
            "SUBROSA_TRACE" => Some(observation.prefix.as_os_str().to_owned()),
            _ => observation
                .settings
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone()),
        };
        let settings = settings(variable, b"0")?;
        let error = |code| io::Error::from_raw_os_error(i32::from_ne_bytes(u32::to_ne_bytes(code)));
        let document = variable("SUBROSA_TRACE_DOCUMENT")
            .map(|value| {
                value
                    .to_str()
                    .and_then(|text| text.parse().ok())
                    .ok_or_else(|| io::Error::other("invalid saved document identity"))
            })
            .transpose()?;
        let mut injection = unheld(|| {
            inject::Injection::new(
                process,
                thread.as_raw_handle(),
                &library,
                &[&settings],
                document.as_ref(),
                draft.map(|source| &source.reader),
            )
            .map_err(error)
        })
        .await?;
        loop {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            match injection.poll(0) {
                Ok(None) => break,
                // Each second the poll checks the stall limit of the injector again.
                Ok(Some(thread)) => {
                    let ended = Signal::new(thread)?;
                    tokio::time::timeout(Duration::from_secs(1), ended.notify.notified())
                        .await
                        .unwrap_or(());
                }
                Err(code) => {
                    if child.try_wait()?.is_some() {
                        return Ok(());
                    }
                    return Err(error(code));
                }
            }
        }
    }
    // SAFETY: the handle names the first thread, retained before the loader can start other threads.
    #[expect(unsafe_code, reason = "resume the suspended first thread after tracing starts")]
    let resumed = unsafe { ResumeThread(thread.as_raw_handle()) };
    if resumed == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The settings of the tracer for the image `token`, from the variables of the trace that `variable` gives: each field
/// that `sr_trace` reads, with its NUL byte.
fn settings(variable: impl Fn(&str) -> Option<OsString>, token: &[u8]) -> io::Result<Vec<u8>> {
    let text = |name: &str, required: bool| {
        let value = match variable(name) {
            Some(value) => value.into_string().ok(),
            None => (!required).then(String::new),
        };
        value.ok_or_else(|| io::Error::other("the tracer settings are not UTF-8"))
    };
    let encode = |fields: [&[u8]; inject::FIELDS]| {
        let size = fields.iter().map(|field| field.len() + 1).sum();
        let mut settings = Vec::with_capacity(size);
        for field in fields {
            settings.extend_from_slice(field);
            settings.push(0);
        }
        settings
    };
    Ok(encode([
        text("SUBROSA_TRACE", true)?.as_bytes(),
        text("SUBROSA_TRACE_SKIP", true)?.as_bytes(),
        text("SUBROSA_TRACE_SOURCE", false)?.as_bytes(),
        text("SUBROSA_TRACE_SERVE", false)?.as_bytes(),
        token,
        text("SUBROSA_TRACE_OWN", false)?.as_bytes(),
        text("SUBROSA_TRACE_ENTROPY", false)?.as_bytes(),
        text("SUBROSA_TRACE_KEEP", false)?.as_bytes(),
        text("SUBROSA_TRACE_LACKED", false)?.as_bytes(),
        text("SUBROSA_TRACE_VERSION", true)?.as_bytes(),
        text("SUBROSA_TRACE_PROGRAMS", false)?.as_bytes(),
    ]))
}

/// Loads the tracer into this process when a traced process started subrosa. That process wrote the start of
/// subrosa under the token of `inject::Token` and entered no process of subrosa, so no process writes into the memory of subrosa:
/// Defender quarantines a fresh subrosa that a traced process enters. A failure loads nothing. Then subrosa writes
/// no record, and the run that started it keeps no result.
/// A compiler supervisor also gets the script settings, observer library, record prefix and first child token.
#[expect(unsafe_code, reason = "load the tracer into this process and start it")]
pub fn trace_self() -> Option<[OsString; 4]> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    // An ordinary program receives the settings directly through Injection. A nested sr can find
    // them only inside the private scope of its tree. A cleared scope leaves a missing record.
    let (Some(dir), Ok(endpoint)) = (
        std::env::var_os(crate::format::trace::JOBSERVER_VARIABLE),
        std::env::var(PDB_ENDPOINT),
    ) else {
        return None;
    };
    if !endpoint.starts_with("subrosa-") || !endpoint.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let Ok(file) = File::open(std::path::Path::new(&dir).join(endpoint)) else {
        return None;
    };
    let mut block = String::new();
    const LIMIT: u64 = 1 << 16;
    if !matches!(file.take(LIMIT).read_to_string(&mut block), Ok(n) if (n as u64) < LIMIT && block.ends_with('\0')) {
        return None;
    }
    let variable = |name: &str| {
        block
            .split('\0')
            .find_map(|entry| entry.strip_prefix(name)?.strip_prefix('=').map(OsString::from))
    };
    let library = variable(crate::sys::tracer::PRELOAD)?;
    // A project can set both variables. Only load the observer built into this executable.
    let observer = include_bytes!(concat!(env!("OUT_DIR"), "/tracer"));
    let Ok(held) = File::options().read(true).share_mode(FILE_SHARE_READ).open(&library) else {
        return None;
    };
    let mut bytes = Vec::new();
    if (&held).take(observer.len() as u64 + 1).read_to_end(&mut bytes).is_err() || bytes != observer {
        return None;
    }
    // SAFETY: the pseudo handle names this process.
    let token = inject::Token::of(unsafe { GetCurrentProcess() })?;
    let mut settings = settings(variable, token.as_bytes()).ok()?;
    let path: Vec<u16> = library.encode_wide().chain([0]).collect();
    // SAFETY: the path ends with NUL. The tracer's DllMain only keeps its module handle.
    let module = unsafe { LoadLibraryW(path.as_ptr()) };
    // SAFETY: the module is live, and the name ends with NUL.
    let start = (!module.is_null())
        .then(|| unsafe { GetProcAddress(module, c"sr_trace".as_ptr().cast()) })
        .flatten()?;
    // SAFETY: the tracer exports `sr_trace` with this ABI (tracer/src/windows.rs).
    let start = unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(*mut c_void) -> u32>(
            start,
        )
    };
    // SAFETY: the settings hold the terminated fields that `sr_trace` reads, and stay live through the call.
    if unsafe { start(settings.as_mut_ptr().cast()) } != 1 {
        return None;
    }
    // The first child of the compiler supervisor has sequence number zero. Check its PID before reuse.
    Some([
        variable("SUBROSA_TRACE_PROGRAMS")?,
        library,
        variable("SUBROSA_TRACE")?,
        format!("{}.0", std::str::from_utf8(token.as_bytes()).ok()?).into(),
    ])
}

/// A wait of the Windows thread pool for one handle. Its callback wakes the task at once, and no thread of subrosa waits.
/// A sleep of subrosa would last a whole tick of the Windows timer, about 15.6 ms.
struct Signal {
    wait: HANDLE,
    notify: Arc<Notify>,
}

impl Signal {
    /// Starts the wait for `handle`, which stays live until the drop of the signal.
    #[expect(unsafe_code, reason = "a Windows call")]
    fn new(handle: HANDLE) -> io::Result<Self> {
        /// Wakes the task of the signal.
        ///
        /// # Safety
        ///
        /// `context` is the `Notify` of a live signal.
        unsafe extern "system" fn wake(context: *mut c_void, _: bool) {
            // SAFETY: the context is the `Notify` of the signal, which outlives its wait (see `drop`).
            unsafe { &*context.cast::<Notify>() }.notify_one();
        }
        let notify = Arc::new(Notify::new());
        let mut wait = ptr::null_mut();
        let flags = WT_EXECUTEONLYONCE | WT_EXECUTEINWAITTHREAD;
        let context = Arc::as_ptr(&notify).cast();
        // SAFETY: the handle is live, and `notify` outlives the wait.
        if unsafe { RegisterWaitForSingleObject(&raw mut wait, handle, Some(wake), context, INFINITE, flags) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { wait, notify })
    }
}

impl Drop for Signal {
    #[expect(unsafe_code, reason = "a Windows call")]
    fn drop(&mut self) {
        // SAFETY: INVALID_HANDLE_VALUE waits until a running callback returns, so `notify` outlives each callback.
        unsafe { UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE) };
    }
}

/// A dropped tree is killed at once. Its handle also closes, which kills what remains.
impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A new job with the given lifetime and breakaway limits.
#[expect(unsafe_code, reason = "Windows calls")]
pub(super) fn job(flags: u32) -> io::Result<OwnedHandle> {
    // SAFETY: null attributes and a null name are allowed.
    let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is new, valid, and owned here.
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = flags;
    // SAFETY: the buffer is the size that this information class reads.
    let set = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            u32::try_from(size_of_val(&limits)).map_err(io::Error::other)?,
        )
    };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

/// Gives the suspended `process` the file rule of `spec`, before its first thread runs: a restricted copy of the token
/// of subrosa, with no privilege. Windows lets an access pass only when it passes for the SIDs of the token and also for
/// the restricting SIDs. Ordinary actions retain the user and enabled groups. A team compiler keeps only the logon
/// group, Restricted Code, and the explicit grants for this compile.
/// Each directory of the store denies [`crate::sys::fs::store_sid`] each write ([`crate::sys::fs::keep`]), and a
/// directory of the store allows the SID of its path ([`crate::sys::fs::dir_sid`]) each write when `writes` names it
/// ([`crate::sys::fs::grant`]). A team compiler also gets read grants for its inputs. Each process that the
/// child starts takes the rule with its token. Do not use `WRITE_RESTRICTED`: it checks the restricting SIDs only for
/// the rights of `GENERIC_WRITE`, so a process could still remove, move, or change the rights of each entry of the
/// store.
#[expect(unsafe_code, reason = "Windows calls")]
fn contain(process: HANDLE, spec: &super::ProcessSpec, flags: Option<&str>) -> io::Result<()> {
    use windows_sys::Win32::{
        Security::{
            CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, GetTokenInformation, SID_AND_ATTRIBUTES,
            TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_GROUPS, TOKEN_QUERY, TOKEN_USER, TokenGroups, TokenUser,
        },
        Storage::FileSystem::{READ_CONTROL, WRITE_DAC},
        System::Threading::OpenProcessToken,
    };
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtSetInformationProcess(process: HANDLE, class: u32, information: *const c_void, length: u32) -> i32;
        fn RtlNtStatusToDosError(status: i32) -> u32;
    }
    /// `ProcessAccessToken`, whose information is `PROCESS_ACCESS_TOKEN`: the token, then a thread handle that Windows
    /// ignores.
    const ACCESS_TOKEN: u32 = 9;
    /// `SE_GROUP_ENABLED`, `SE_GROUP_USE_FOR_DENY_ONLY`, and `SE_GROUP_INTEGRITY` of the Windows SDK.
    const ENABLED: u32 = 4;
    const DENY_ONLY: u32 = 16;
    const INTEGRITY: u32 = 32;
    // SE_GROUP_LOGON_ID. A restricted compiler needs its logon session for named synchronization objects.
    const LOGON: u32 = 0xc000_0000;
    let compiler = spec.read_policy.as_ref().map(|_| crate::sys::fs::compiler_sid());
    let mut rights = TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY;
    if compiler.is_some() {
        // CreateRestrictedToken gives the new handle the same rights. Only the new token needs a grant.
        rights |= READ_CONTROL | WRITE_DAC;
    }
    let mut own = ptr::null_mut();
    // SAFETY: the pseudo-handle names this process, and the call writes a new handle of its token.
    if unsafe { OpenProcessToken(GetCurrentProcess(), rights, &raw mut own) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call gave a new handle that nothing else owns.
    let own = unsafe { OwnedHandle::from_raw_handle(own) };
    // The information of `class`, in words, so each SID in it is aligned. A call with no room gives the length.
    let information = |class| -> io::Result<Vec<u64>> {
        let mut length = 0;
        // SAFETY: a call with no buffer writes only the length.
        unsafe { GetTokenInformation(own.as_raw_handle(), class, ptr::null_mut(), 0, &raw mut length) };
        let mut words = vec![0u64; usize::try_from(length).map_err(io::Error::other)?.div_ceil(8)];
        // SAFETY: the buffer holds `length` bytes.
        match unsafe {
            GetTokenInformation(
                own.as_raw_handle(),
                class,
                words.as_mut_ptr().cast(),
                length,
                &raw mut length,
            )
        } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(words),
        }
    };
    let (user, groups) = (information(TokenUser)?, information(TokenGroups)?);
    // SAFETY: the buffers hold a `TOKEN_USER` and a `TOKEN_GROUPS` with each of its groups, aligned as words. Their
    // SIDs point into the same buffers, which live to the end of this call.
    let (user, groups) = unsafe {
        let groups = groups.as_ptr().cast::<TOKEN_GROUPS>();
        let count = usize::try_from((*groups).GroupCount).map_err(io::Error::other)?;
        let first = (&raw const (*groups).Groups).cast::<SID_AND_ATTRIBUTES>();
        (
            user.as_ptr().cast::<TOKEN_USER>().read().User,
            std::slice::from_raw_parts(first, count),
        )
    };
    let mut rule: Vec<Vec<u8>> = std::iter::once(crate::sys::fs::store_sid())
        .chain(spec.writes.iter().map(|dir| crate::sys::fs::dir_sid(dir)))
        .collect();
    // The second access check for a team compiler must find an explicit input or output grant.
    if let Some(inputs) = &spec.read_policy {
        // Restricted Code (S-1-5-12) can open the system DLL sections.
        rule.push(vec![1, 1, 0, 0, 0, 0, 0, 5, 12, 0, 0, 0]);
        for path in inputs {
            rule.push(crate::sys::fs::grant_read(path)?);
        }
    }
    let sids: Vec<SID_AND_ATTRIBUTES> = std::iter::once(user.Sid)
        .filter(|_| compiler.is_none())
        .chain(
            (groups.iter())
                .filter(|group| group.Attributes & ENABLED != 0 && group.Attributes & (DENY_ONLY | INTEGRITY) == 0)
                .filter(|group| compiler.is_none() || group.Attributes & LOGON == LOGON)
                .map(|group| group.Sid),
        )
        .chain(rule.iter().chain(&compiler).map(|sid| sid.as_ptr().cast_mut().cast()))
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid,
            Attributes: 0,
        })
        .collect();
    let count = u32::try_from(sids.len()).map_err(io::Error::other)?;
    let mut token = ptr::null_mut();
    // SAFETY: each SID lives through the call, which writes a new handle of the new token.
    let made = unsafe {
        CreateRestrictedToken(
            own.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            0,
            ptr::null(),
            0,
            ptr::null(),
            count,
            sids.as_ptr(),
            &raw mut token,
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call gave a new handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    if let Some(sid) = compiler {
        crate::sys::fs::grant_compiler(&sid, &token, flags)?;
    }
    let access = [token.as_raw_handle(), ptr::null_mut()];
    // SAFETY: the process has not run, and its token is a restricted copy of the token of this process, which it may
    // take with no privilege. The information is the size of `PROCESS_ACCESS_TOKEN`.
    let status = unsafe {
        NtSetInformationProcess(
            process,
            ACCESS_TOKEN,
            access.as_ptr().cast(),
            u32::try_from(size_of_val(&access)).map_err(io::Error::other)?,
        )
    };
    if status < 0 {
        // SAFETY: the function maps this NT status to a Win32 error code.
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(code.cast_signed()));
    }
    Ok(())
}

/// Keeps the first thread before any loader or injector thread starts.
#[expect(unsafe_code, reason = "Windows calls")]
fn main_thread(process: HANDLE) -> io::Result<OwnedHandle> {
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtGetNextThread(
            process: HANDLE,
            previous: HANDLE,
            access: u32,
            attributes: u32,
            flags: u32,
            thread: *mut HANDLE,
        ) -> i32;
        fn RtlNtStatusToDosError(status: i32) -> u32;
    }
    let access = THREAD_SUSPEND_RESUME | THREAD_SET_CONTEXT;
    let mut thread = ptr::null_mut();
    // SAFETY: this fresh suspended process has only its first thread. The call returns an owned handle.
    let status = unsafe { NtGetNextThread(process, ptr::null_mut(), access, 0, 0, &raw mut thread) };
    if status < 0 {
        // SAFETY: the function maps this NT status to a Win32 error code.
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(code.cast_signed()));
    }
    // SAFETY: the successful call returns one new handle owned here.
    Ok(unsafe { OwnedHandle::from_raw_handle(thread) })
}

/// An anonymous file for spooled output. Windows deletes it when its last handle closes, also after a crash.
pub(super) fn spool() -> io::Result<File> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "sr-spool-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
}
