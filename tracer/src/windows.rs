//! Native Windows effects. Import slots call the hooks. The tracer's own imports keep the original functions.

mod draft;
mod listing;

use core::{
    cell::UnsafeCell,
    ffi::c_void,
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
    sync::atomic::{
        AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{AcqRel, Acquire, Relaxed, Release},
    },
};

use crate::{
    case, entropy,
    inject::{self, Handle, Injection, Owned, Token},
    names,
    record::{self, Intent, PATH, Shared, TOKEN, Text, end, gap, push, served},
    socket::{self, ADDRESS, AF_INET, AF_INET6},
};

use crate::metadata::{
    Call, FileApi, FileQuery, Identity, Validation,
    nt::{
        ACCESS_DENIED, GET_REPARSE_POINT, NOT_A_REPARSE_POINT, NtQueryAttributesFile, NtQueryFullAttributesFile,
        Object, Unicode, looked,
    },
};

#[repr(C)]
struct IoStatus {
    status: usize,
    information: usize,
}

/// The start of the block of a process, and of its parameters up to the handle of its working directory.
#[repr(C)]
struct Block {
    _before: [usize; 4],
    parameters: *const Parameters,
}

#[repr(C)]
struct Parameters {
    _before: [usize; 9],
    directory: Handle,
}

#[repr(C)]
struct Loaded {
    flags: u32,
    full_name: *const Unicode,
    base_name: *const Unicode,
    base: *mut u8,
    size: u32,
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtCreateFile(
        file: *mut Handle,
        access: u32,
        object: *const Object,
        status: *mut IoStatus,
        size: *const i64,
        attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: Handle,
        ea_len: u32,
    ) -> i32;
    fn NtOpenFile(
        file: *mut Handle,
        access: u32,
        object: *const Object,
        status: *mut IoStatus,
        share: u32,
        options: u32,
    ) -> i32;
    fn NtQueryInformationFile(file: Handle, status: *mut IoStatus, info: Handle, length: u32, class: u32) -> i32;
    fn NtQueryInformationByName(
        object: *const Object,
        status: *mut IoStatus,
        info: Handle,
        length: u32,
        class: u32,
    ) -> i32;
    fn NtQueryDirectoryFile(
        file: Handle,
        event: Handle,
        apc: Handle,
        context: Handle,
        status: *mut IoStatus,
        info: Handle,
        len: u32,
        class: u32,
        single: u8,
        name: *const Unicode,
        restart: u8,
    ) -> i32;
    fn NtQueryDirectoryFileEx(
        file: Handle,
        event: Handle,
        apc: Handle,
        context: Handle,
        status: *mut IoStatus,
        info: Handle,
        len: u32,
        class: u32,
        flags: u32,
        name: *const Unicode,
    ) -> i32;
    fn NtSetInformationFile(file: Handle, status: *mut IoStatus, info: Handle, len: u32, class: u32) -> i32;
    fn NtFsControlFile(
        file: Handle,
        event: Handle,
        apc: Handle,
        context: Handle,
        status: *mut IoStatus,
        code: u32,
        input: Handle,
        input_len: u32,
        output: Handle,
        output_len: u32,
    ) -> i32;
    fn RtlGetCurrentPeb() -> *const Block;
    fn NtClose(handle: Handle) -> i32;
    fn NtQueryObject(file: Handle, class: u32, buffer: Handle, len: u32, returned: *mut u32) -> i32;
    fn NtTerminateProcess(process: Handle, status: u32) -> i32;
    fn NtDuplicateObject(
        source_process: Handle,
        source: Handle,
        target_process: Handle,
        target: *mut Handle,
        access: u32,
        attributes: u32,
        options: u32,
    ) -> i32;
    fn NtCreateUserProcess(
        process: *mut Handle,
        thread: *mut Handle,
        process_access: u32,
        thread_access: u32,
        process_object: *const Object,
        thread_object: *const Object,
        process_flags: u32,
        thread_flags: u32,
        parameters: Handle,
        info: Handle,
        attributes: Handle,
    ) -> i32;
    fn RtlQueryEnvironmentVariable_U(env: Handle, name: *const Unicode, value: *mut Unicode) -> i32;
    fn RtlQueryEnvironmentVariable(
        env: Handle,
        name: *const u16,
        len: usize,
        value: *mut u16,
        capacity: usize,
        returned: *mut usize,
    ) -> i32;
    fn LdrRegisterDllNotification(
        flags: u32,
        callback: unsafe extern "system" fn(u32, *const Loaded, Handle),
        context: Handle,
        cookie: *mut Handle,
    ) -> i32;
    fn NtProtectVirtualMemory(
        process: Handle,
        base: *mut Handle,
        size: *mut usize,
        protection: u32,
        old: *mut u32,
    ) -> i32;
    fn LdrLockLoaderLock(flags: u32, disposition: *mut u32, cookie: *mut Handle) -> i32;
    fn NtQuerySystemTime(time: *mut i64) -> i32;
    fn RtlGetSystemTimePrecise() -> i64;
    fn LdrUnlockLoaderLock(flags: u32, cookie: Handle) -> i32;
    fn LdrGetProcedureAddress(module: Handle, name: Handle, ordinal: u32, address: *mut Handle) -> i32;
    fn LdrGetProcedureAddressEx(module: Handle, name: Handle, ordinal: u32, address: *mut Handle, flags: u32) -> i32;
    fn LdrGetProcedureAddressForCaller(
        module: Handle,
        name: Handle,
        ordinal: u32,
        address: *mut Handle,
        flags: u32,
        caller: Handle,
    ) -> i32;
}

#[link(name = "ws2_32", kind = "raw-dylib")]
unsafe extern "system" {
    fn getaddrinfo(node: *const u8, service: *const u8, hints: Handle, result: *mut Handle) -> i32;
    fn GetAddrInfoW(node: *const u16, service: *const u16, hints: Handle, result: *mut Handle) -> i32;
    fn socket(family: i32, kind: i32, protocol: i32) -> usize;
    fn WSASocketW(family: i32, kind: i32, protocol: i32, info: Handle, group: u32, flags: u32) -> usize;
    fn WSASocketA(family: i32, kind: i32, protocol: i32, info: Handle, group: u32, flags: u32) -> usize;
    fn connect(socket: usize, address: *const u8, len: i32) -> i32;
    fn WSAConnect(
        socket: usize,
        address: *const u8,
        len: i32,
        caller: Handle,
        callee: Handle,
        quality: Handle,
        group: Handle,
    ) -> i32;
    fn listen(socket: usize, backlog: i32) -> i32;
    fn accept(socket: usize, address: *mut u8, len: *mut i32) -> usize;
    fn WSAAccept(socket: usize, address: *mut u8, len: *mut i32, condition: Handle, data: usize) -> usize;
    fn sendto(socket: usize, buffer: *const u8, len: i32, flags: i32, address: *const u8, address_len: i32) -> i32;
    fn WSASendTo(
        socket: usize,
        buffers: Handle,
        count: u32,
        sent: *mut u32,
        flags: u32,
        address: *const u8,
        address_len: i32,
        overlapped: Handle,
        routine: Handle,
    ) -> i32;
    fn closesocket(socket: usize) -> i32;
    fn getsockname(socket: usize, address: *mut u8, len: *mut i32) -> i32;
    fn getpeername(socket: usize, address: *mut u8, len: *mut i32) -> i32;
}

// LLVM emits these calls for fixed buffers. The system supplies them. The tracer links no C runtime.
#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "C" {
    fn memcpy(to: *mut c_void, from: *const c_void, len: usize) -> *mut c_void;
    fn memset(to: *mut c_void, value: i32, len: usize) -> *mut c_void;
    fn memcmp(left: *const c_void, right: *const c_void, len: usize) -> i32;
    fn memmove(to: *mut c_void, from: *const c_void, len: usize) -> *mut c_void;
    fn __chkstk();
}

#[used]
static MEMORY: [unsafe extern "C" fn(); 5] = [
    // SAFETY: these entries only keep linker references. No caller uses their erased types.
    unsafe {
        core::mem::transmute::<
            unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> *mut c_void,
            unsafe extern "C" fn(),
        >(memcpy)
    },
    // SAFETY: as for memcpy.
    unsafe {
        core::mem::transmute::<unsafe extern "C" fn(*mut c_void, i32, usize) -> *mut c_void, unsafe extern "C" fn()>(
            memset,
        )
    },
    // SAFETY: as for memcpy.
    unsafe {
        core::mem::transmute::<unsafe extern "C" fn(*const c_void, *const c_void, usize) -> i32, unsafe extern "C" fn()>(
            memcmp,
        )
    },
    // SAFETY: as for memcpy.
    unsafe {
        core::mem::transmute::<
            unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> *mut c_void,
            unsafe extern "C" fn(),
        >(memmove)
    },
    __chkstk,
];

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, process: u32) -> Handle;
    fn Module32FirstW(snapshot: Handle, entry: *mut ModuleEntry) -> i32;
    fn Module32NextW(snapshot: Handle, entry: *mut ModuleEntry) -> i32;
    fn GetLastError() -> u32;
    fn SetLastError(error: u32);
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn GetCurrentProcessId() -> u32;
    fn GetProcessId(process: Handle) -> u32;
    fn TerminateProcess(process: Handle, code: u32) -> i32;
    fn QueryInformationJobObject(job: Handle, class: i32, info: Handle, size: u32, returned: *mut u32) -> i32;
    fn ResumeThread(thread: Handle) -> u32;
    fn GetModuleHandleExW(flags: u32, name: *const u16, module: *mut Handle) -> i32;
    fn GetModuleFileNameW(module: Handle, path: *mut u16, size: u32) -> u32;
    fn GetSystemWindowsDirectoryW(path: *mut u16, size: u32) -> u32;
    fn DisableThreadLibraryCalls(module: Handle) -> i32;
    fn GetProcAddress(module: Handle, name: *const u8) -> Handle;
    fn GetFileInformationByHandle(file: Handle, info: Handle) -> i32;
    fn GetFileInformationByHandleEx(file: Handle, class: u32, info: Handle, length: u32) -> i32;
    fn FindFirstFileExW(name: *const u16, level: i32, data: Handle, search: i32, filter: Handle, flags: u32) -> Handle;
    fn FindFirstFileW(name: *const u16, data: Handle) -> Handle;
    fn FindNextFileW(find: Handle, data: Handle) -> i32;
    fn GetFileSizeEx(file: Handle, size: *mut i64) -> i32;
    fn GetFileAttributesW(name: *const u16) -> u32;
    fn GetFileAttributesExW(name: *const u16, level: i32, info: Handle) -> i32;
    fn FindFirstFileExA(name: *const u8, level: i32, data: Handle, search: i32, filter: Handle, flags: u32) -> Handle;
    fn FindFirstFileA(name: *const u8, data: Handle) -> Handle;
    fn FindNextFileA(find: Handle, data: Handle) -> i32;
    fn GetFileAttributesA(name: *const u8) -> u32;
    fn GetFileAttributesExA(name: *const u8, level: i32, info: Handle) -> i32;
    fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
    fn GetCompressedFileSizeA(name: *const u8, high: *mut u32) -> u32;
    fn GetFileTime(file: Handle, created: *mut u64, accessed: *mut u64, written: *mut u64) -> i32;
    fn GetSystemTimeAsFileTime(time: *mut u64);
    fn GetSystemTimePreciseAsFileTime(time: *mut u64);
    fn GetSystemTime(time: Handle);
    fn GetLocalTime(time: Handle);
    fn TlsAlloc() -> u32;
    fn TlsGetValue(index: u32) -> Handle;
    fn TlsSetValue(index: u32, value: Handle) -> i32;
    fn GetFinalPathNameByHandleW(file: Handle, path: *mut u16, capacity: u32, flags: u32) -> u32;
    fn GetFinalPathNameByHandleA(file: Handle, path: *mut u8, capacity: u32, flags: u32) -> u32;
    fn GetCurrentDirectoryA(size: u32, path: *mut u8) -> u32;
    fn GetFullPathNameW(name: *const u16, capacity: u32, path: *mut u16, part: *mut *mut u16) -> u32;
    fn GetFullPathNameA(name: *const u8, capacity: u32, path: *mut u8, part: *mut *mut u8) -> u32;
    fn GetEnvironmentStringsW() -> *mut u16;
    fn GetEnvironmentStrings() -> *mut u8;
    fn GetEnvironmentVariableW(name: *const u16, value: *mut u16, size: u32) -> u32;
    fn GetEnvironmentVariableA(name: *const u8, value: *mut u8, size: u32) -> u32;
    fn GetLogicalDrives() -> u32;
    fn QueryDosDeviceW(device: *const u16, target: *mut u16, capacity: u32) -> u32;
    fn GetFileType(file: Handle) -> u32;
    fn CreateFileW(
        path: *const u16,
        access: u32,
        share: u32,
        security: Handle,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn CloseHandle(handle: Handle) -> i32;
    fn DeviceIoControl(
        device: Handle,
        code: u32,
        input: Handle,
        input_len: u32,
        output: Handle,
        output_len: u32,
        returned: *mut u32,
        overlapped: Handle,
    ) -> i32;
    fn CreateFileMappingW(
        file: Handle,
        security: Handle,
        protection: u32,
        high: u32,
        low: u32,
        name: *const u16,
    ) -> Handle;
    fn MapViewOfFile(section: Handle, access: u32, high: u32, low: u32, len: usize) -> Handle;
}

struct State {
    module: Handle,
    tls: u32,
    library: [u16; PATH],
    prefix: Text<PATH>,
    skip: Text<{ PATH * 4 }>,
    /// The package of a run of a build script in the store, one prefix on each line, or nothing.
    source: Text<PATH>,
    /// `<root>\n<dir>`: the files that subrosa serves, or nothing.
    serve: Text<PATH>,
    /// The rule of a rename check, or nothing: the prefixes of the saved workspace, an empty line, and the prefixes of
    /// the directories that the action writes ([`refuses`]).
    keep: Text<{ PATH * 4 }>,
    /// The variables of the shell and of the root `[env]` that the run of a build script lacks, each with a line break, or
    /// nothing.
    lacked: Text<PATH>,
    /// The optional compiler result settings of a build script.
    programs: Text<PATH>,
    document: Option<Identity>,
    reader: Option<super::metadata::DraftReader>,
    token: Text<TOKEN>,
    /// The program of subrosa in the spelling of a record, or nothing. The tracer enters no process of it.
    own: Text<PATH>,
    /// The key of the entropy of a test run (`entropy.rs`), or nothing.
    entropy: Text<96>,
    /// The stream of the entropy of the image, or none: the image serves no request.
    stream: Option<entropy::Stream>,
    /// The directory of Windows in the spelling of a record, or nothing. Each library below it is one of the system
    /// ([`system_image`]).
    windows: Text<PATH>,
    /// The path of the program in the spelling of a record.
    program: Text<PATH>,
}

static STATE: Shared<State> = Shared(UnsafeCell::new(State {
    module: ptr::null_mut(),
    tls: u32::MAX,
    library: [0; PATH],
    prefix: Text::new(),
    skip: Text::new(),
    source: Text::new(),
    serve: Text::new(),
    keep: Text::new(),
    lacked: Text::new(),
    programs: Text::new(),
    document: None,
    reader: None,
    token: Text::new(),
    own: Text::new(),
    entropy: Text::new(),
    stream: None,
    windows: Text::new(),
    program: Text::new(),
}));
static ACTIVE: AtomicBool = AtomicBool::new(false);
static CHILD: AtomicU64 = AtomicU64::new(0);

/// Immutable after the initializer publishes ACTIVE. DllMain sets the module before that initializer starts.
fn state() -> &'static State {
    // SAFETY: hooks read only after ACTIVE. The initializer is the only writer.
    unsafe { &*STATE.0.get() }
}

/// Suppresses the tracer's own effects and restores the Win32 error of its caller.
struct Guard(u32, usize);

impl Guard {
    fn enter() -> Option<Self> {
        if !ACTIVE.load(Acquire) {
            return None;
        }
        // SAFETY: initialization allocated this TLS index. Preserve the error that TlsGetValue can replace.
        unsafe {
            let error = GetLastError();
            let old = TlsGetValue(state().tls) as usize;
            let nested = old & 1 != 0;
            let set = nested || TlsSetValue(state().tls, ptr::without_provenance_mut(old | 1)) != 0;
            SetLastError(error);
            if !set {
                gap();
            }
            (!nested && set).then_some(Self(error, old))
        }
    }

    /// Whether the thread is inside a Win32 process start ([`Starting`]).
    fn starts(&self) -> bool {
        self.1 & 2 != 0
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: this guard set the slot on this thread and owns its previous error.
        unsafe {
            TlsSetValue(state().tls, ptr::without_provenance_mut(self.1));
            SetLastError(self.0);
        }
    }
}

/// Writes UTF-16 `units` into `out` in the form of a name of a record (`crate::wtf8`), and returns the number of bytes.
/// A surrogate with no pair keeps its unit, never a replacement character. A NUL, or too little room, is a trace gap.
fn wtf8(units: &[u16], out: &mut [u8]) -> Option<usize> {
    let mut len = 0;
    crate::wtf8::encode(units.iter().copied(), |bytes| {
        let end = len + bytes.len();
        out.get_mut(len..end).filter(|_| bytes != [0])?.copy_from_slice(bytes);
        len = end;
        Some(())
    })?;
    Some(len)
}

/// Adds UTF-16 `units` to `out` in the form of `wtf8`. A NUL, or too little room, adds nothing and gives `false`.
fn text<const N: usize>(out: &mut Text<N>, units: &[u16]) -> bool {
    let start = out.len();
    let added = crate::wtf8::encode(units.iter().copied(), |bytes| {
        (bytes != [0] && out.push(bytes)).then_some(())
    });
    if added.is_none() {
        out.truncate(start);
    }
    added.is_some()
}

unsafe fn unicode<'a>(value: *const Unicode) -> Option<&'a [u16]> {
    // SAFETY: the caller forwards a valid counted string from the intercepted call.
    let value = unsafe { value.as_ref() }?;
    if value.len % 2 != 0 || (value.len != 0 && value.text.is_null()) {
        return None;
    }
    if value.len == 0 {
        return Some(&[]);
    }
    // SAFETY: the counted string holds `len` bytes of aligned UTF-16 units.
    Some(unsafe { core::slice::from_raw_parts(value.text, usize::from(value.len) / 2) })
}

/// Adds the UTF-16 path `units` to `out` in the record's spelling: a DOS path with `/`. Each NT and Win32 prefix of the
/// root of DOS names goes, so the name is the same file as its Win32 form: `\??\`, `\\?\`, and `\DosDevices\`, a link to
/// `\??\` (`WaitNamedPipeW` opens `\DosDevices\pipe\`, as MSBuild waits for the pipe of a worker node). After such a
/// prefix, `GLOBALROOT` names the root of the NT namespace, so another prefix or `\Device\` can follow it, and `UNC\`
/// names a share. NT compares these names without case, so each comparison follows the case rule (`case.rs`).
fn path(out: &mut Text<PATH>, units: &[u16]) -> bool {
    let start = out.len();
    if !text(out, units) {
        return false;
    }
    for byte in &mut out.as_bytes_mut()[start..] {
        if *byte == b'\\' {
            *byte = b'/';
        }
    }
    let name = &out.as_bytes()[start..];
    let mut rest = name;
    loop {
        let after = [b"/??/".as_slice(), b"//?/", b"/DosDevices/"]
            .into_iter()
            .find_map(|prefix| case::strip_prefix(rest, prefix))
            .or_else(|| {
                let root = case::strip_prefix(rest, b"GLOBALROOT").filter(|after| after.first() == Some(&b'/'));
                root.filter(|_| rest.len() < name.len())
            });
        match after {
            Some(after) => rest = after,
            None => break,
        }
    }
    let share = (rest.len() < name.len())
        .then(|| case::strip_prefix(rest, b"UNC/"))
        .flatten();
    let (lead, from) = match share {
        Some(share) => (b"//".as_slice(), out.len() - share.len()),
        None => (b"".as_slice(), out.len() - rest.len()),
    };
    let len = out.len() - from;
    let bytes = out.as_bytes_mut();
    bytes.copy_within(from.., start + lead.len());
    bytes[start..start + lead.len()].copy_from_slice(lead);
    out.truncate(start + lead.len() + len);
    true
}

/// Adds the path of the open `file` to `out`. A file that a hook opened keeps the path of its open, and the working
/// directory keeps the path that the process gave. Each other file has the path that Windows names ([`queried`]).
fn handle_path(file: Handle, out: &mut Text<PATH>) -> bool {
    recall(file, out) || working(file, out) || queried(file, out)
}

/// Adds the path of the working directory to `out` when `file` is its handle, which each relative Win32 open names. A
/// link in that path stays, so a later change of the link shows.
fn working(file: Handle, out: &mut Text<PATH>) -> bool {
    // SAFETY: the block and the parameters stay mapped while the process runs. Another thread can change the handle.
    let held = unsafe { ptr::read_volatile(&raw const (*(*RtlGetCurrentPeb()).parameters).directory) };
    held == file && current(out)
}

/// Adds the path of the working directory to `out`, as the process gave it.
fn current(out: &mut Text<PATH>) -> bool {
    // SAFETY: the buffer holds `capacity` units.
    win32_path(out, |units, capacity| unsafe { GetCurrentDirectoryW(capacity, units) })
}

/// Adds the path that Windows names for the open `file` now to `out`: an excluded path by its NT name, or its DOS name.
/// Only the first path on each volume takes that name from Windows, which asks the mount manager each time.
fn queried(file: Handle, out: &mut Text<PATH>) -> bool {
    // SAFETY: Windows checks the handle. Anonymous pipes have no filesystem path.
    if unsafe { GetFileType(file) } == 3 {
        return out.push(b"/Device/NamedPipe");
    }
    let mut nt = Text::new();
    // The NT name of the volume.
    if !final_path(file, AS_OPENED | 2, &mut nt) {
        return final_path(file, AS_OPENED, out);
    }
    let nt = nt.as_bytes();
    if skipped(nt) {
        return out.push(nt);
    }
    if let Some((device, dos)) = known(nt) {
        return out.push(dos) && out.push(&nt[device..]);
    }
    let start = out.len();
    // The DOS name of the volume.
    let named = final_path(file, AS_OPENED, out);
    if named {
        learn(nt, &out.as_bytes()[start..]);
    }
    named
}

/// FILE_NAME_OPENED: the name of a file as its open spelled it. Without it, Windows gives the long form of each name.
const AS_OPENED: u32 = 8;

/// Appends the name of the open file.
fn final_path(file: Handle, flags: u32, out: &mut Text<PATH>) -> bool {
    // SAFETY: Windows checks the handle. The buffer holds `capacity` units.
    win32_path(out, |units, capacity| unsafe {
        GetFinalPathNameByHandleW(file, units, capacity, flags)
    })
}

/// Appends the path that `call` writes into a buffer of the given capacity. Short paths fit on an application thread's
/// stack. Windows returns the required size, including the terminator, when the first buffer is too short.
fn win32_path(out: &mut Text<PATH>, call: impl Fn(*mut u16, u32) -> u32) -> bool {
    let read = |units: &mut [u16]| {
        u32::try_from(units.len()).map_or(0, |capacity| call(units.as_mut_ptr(), capacity) as usize)
    };
    let mut short = [0; 260];
    let len = read(&mut short);
    if len < short.len() {
        return len > 0 && path(out, &short[..len]);
    }
    if len > PATH {
        return false;
    }
    let Some(mut long) = Heap::new(PATH) else { return false };
    let len = read(&mut long);
    len > 0 && len < long.len() && path(out, &long[..len])
}

/// The most bytes of the NT or DOS name of a volume in a record.
const VOLUME: usize = 256;

/// A volume: its NT name and its DOS name in a record, as `/Device/HarddiskVolume3` and `C:`.
struct Volume {
    /// 0 while the slot is free, 1 while one thread writes it, and 2 once it is ready. Then it never changes.
    state: AtomicU8,
    names: UnsafeCell<(Text<VOLUME>, Text<VOLUME>)>,
}

// SAFETY: one thread writes the names of a slot after it takes the slot (state 0 to 1). Readers read them only after the
// state is 2, which that thread publishes after its write.
unsafe impl Sync for Volume {}

/// The volumes that a process named. A process uses few volumes, and a volume with no free slot keeps the DOS lookup.
static VOLUMES: [Volume; 4] = [const {
    Volume {
        state: AtomicU8::new(0),
        names: UnsafeCell::new((Text::new(), Text::new())),
    }
}; 4];

/// The length of the NT name of the known volume of the NT path `nt`, and the DOS name of that volume.
fn known(nt: &[u8]) -> Option<(usize, &'static [u8])> {
    VOLUMES.iter().find_map(|volume| {
        if volume.state.load(Acquire) != 2 {
            return None;
        }
        // SAFETY: a ready slot never changes again (see `Volume`).
        let (device, dos) = unsafe { &*volume.names.get() };
        // NT compares the name of a volume with no regard to case.
        let rest = case::strip_prefix(nt, device.as_bytes()).filter(|rest| rest.first() == Some(&b'/'))?;
        Some((nt.len() - rest.len(), dos.as_bytes()))
    })
}

/// Learns the volume of a file from its NT path `nt` and its DOS path `dos`. They share the part after the volume,
/// which starts with a separator.
fn learn(nt: &[u8], dos: &[u8]) {
    let shared = nt
        .iter()
        .rev()
        .zip(dos.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    // The shared part starts at its first separator.
    let Some(skip) = nt[nt.len() - shared..].iter().position(|&byte| byte == b'/') else {
        return;
    };
    let shared = shared - skip;
    if known(nt).is_none() {
        keep(&nt[..nt.len() - shared], &dos[..dos.len() - shared]);
    }
}

/// Adds the DOS name of `nt`, a path under the NT name of a volume, to `out`: `/Device/HarddiskVolume3/a` gives `C:/a`.
/// Git for Windows opens a path so. A volume that no slot holds comes from the drive letters first. `false` for a
/// volume with no drive letter.
fn dos(nt: &[u8], out: &mut Text<PATH>) -> bool {
    if known(nt).is_none() {
        drives();
    }
    known(nt).is_some_and(|(device, dos)| out.push(dos) && out.push(&nt[device..]))
}

/// Keeps the volume of each drive letter of the host that no slot holds, with the NT name that `QueryDosDeviceW` gives.
fn drives() {
    // SAFETY: the call has no precondition.
    let letters = unsafe { GetLogicalDrives() };
    for letter in (0..26u8).filter(|letter| letters & (1 << letter) != 0) {
        let drive = [u16::from(b'A' + letter), u16::from(b':'), 0];
        let mut units = [0; VOLUME];
        // SAFETY: the name ends with a NUL, and the buffer holds VOLUME units.
        let len =
            unsafe { QueryDosDeviceW(drive.as_ptr(), units.as_mut_ptr(), u32::try_from(VOLUME).unwrap_or(0)) } as usize;
        // The names of a drive each end with a NUL. The first is the name that it has now.
        let Some(end) = units
            .get(..len)
            .and_then(|units| units.iter().position(|&unit| unit == 0))
        else {
            continue;
        };
        let mut device = Text::new();
        // A slot holds the volume when it names a path under it.
        if path(&mut device, &units[..end]) && device.push(b"/") && known(device.as_bytes()).is_none() {
            keep(&device.as_bytes()[..device.len() - 1], &[b'A' + letter, b':']);
        }
    }
}

/// Keeps a volume in a free slot: its NT name `device` and its DOS name `name`, as `/Device/HarddiskVolume3` and `C:`.
/// A device that is no volume keeps nothing.
fn keep(device: &[u8], name: &[u8]) {
    if !device.starts_with(b"/Device/") || name.is_empty() {
        return;
    }
    let Some(volume) = (VOLUMES.iter()).find(|volume| volume.state.compare_exchange(0, 1, AcqRel, Relaxed).is_ok())
    else {
        return;
    };
    // SAFETY: this thread took the slot, and no reader reads it before the state is 2.
    let names = unsafe { &mut *volume.names.get() };
    let stored = names.0.push(device) && names.1.push(name);
    // A slot whose names do not fit stays taken and never ready.
    if stored {
        volume.state.store(2, Release);
    }
}

/// Adds the path that the object attributes of an intercepted call name to `out`.
unsafe fn object_path(object: *const Object, out: &mut Text<PATH>) -> bool {
    // SAFETY: the caller forwards the object attributes of the intercepted call.
    let Some(object) = (unsafe { object.as_ref() }) else {
        return false;
    };
    // SAFETY: the attributes carry a valid counted name.
    let Some(name) = (unsafe { unicode(object.name) }) else {
        return false;
    };
    // The path of a root keeps its separator, as `C:/`.
    (object.root.is_null() || (handle_path(object.root, out) && (out.as_bytes().ends_with(b"/") || out.push(b"/"))))
        && path(out, name)
}

/// Records the event `tag` of `value`, which holds at most `PATH` bytes.
fn event(tag: u8, value: &[u8]) {
    if value.len() > PATH {
        gap();
        return;
    }
    push([&[tag], value, b"\0"]);
}

fn skipped(bytes: &[u8]) -> bool {
    under(state().skip.as_bytes(), bytes)
}

/// Gives `path`, the absolute path of a call, the real path of its file when a link below a directory of the run leads
/// out of each prefix of `SUBROSA_TRACE_SKIP`. A run can make a symbolic link or a junction in a directory of its own, a
/// prefix before the empty line. The file that such a link names elsewhere is an input or an effect. `file` is the file
/// that the call opened. With none, the tracer looks for the path as the call does: with `follow`, the call follows a
/// link at the end of the path.
fn leads_out(path: &mut Text<PATH>, file: Option<Handle>, follow: bool) {
    let skip = state().skip.as_bytes();
    let own = &skip[..skip.windows(2).position(|pair| pair == b"\n\n").unwrap_or(0)];
    if under(own, path.as_bytes()) {
        leave(path, file, follow);
    }
}

/// The lookup of [`leads_out`]. A name that is not there stays below the real path of the first directory above it that
/// is. The texts take their stack only for a path of the run.
#[inline(never)]
fn leave(path: &mut Text<PATH>, file: Option<Handle>, follow: bool) {
    let mut real = Text::new();
    let text = path.as_bytes();
    let (mut end, mut options) = (text.len(), if follow { 0 } else { REPARSE });
    let mut found = file.is_some_and(|file| queried(file, &mut real));
    while !found {
        real.truncate(0);
        let look = |object: &Object| examined(object, options, |file| queried(file, &mut real));
        found = object(&text[..end], look) == Some(Ok(true));
        if !found {
            let Some(parent) = above(&text[..end]).filter(|&parent| parent < end) else {
                return;
            };
            (end, options) = (parent, 0);
        }
    }
    let rest = &text[end..];
    // A root keeps its separator, as `C:/`.
    let rest = (rest.strip_prefix(b"/").filter(|_| real.as_bytes().ends_with(b"/"))).unwrap_or(rest);
    if real.push(rest) && !skipped(real.as_bytes()) {
        *path = real;
    }
}

/// Whether `bytes` name a path below the package of the run of a build script in the store. A run that has no such
/// package has no prefix.
fn sourced(bytes: &[u8]) -> bool {
    under(state().source.as_bytes(), bytes)
}

/// Whether `bytes` name a path under a prefix of `prefixes`, which hold one prefix on each line. A program can name the
/// path in another case: MSBuild looks for its probe of TEMP in lower case.
fn under(prefixes: &[u8], bytes: &[u8]) -> bool {
    prefixes.split(|&byte| byte == b'\n').any(|prefix| {
        !prefix.is_empty()
            && (case::strip_prefix(bytes, prefix).is_some() || case::strip_prefix(prefix, bytes) == Some(b"/"))
    })
}

/// `STATUS_DIRECTORY_NOT_EMPTY`: a removal found entries in the directory.
const NOT_EMPTY: u32 = 0xc000_0101;

/// Whether `status` says that Windows refused a write: no access, a file that cannot be deleted, or a volume that
/// takes no write.
fn denied(status: i32) -> bool {
    matches!(status.cast_unsigned(), ACCESS_DENIED | 0xc000_0121 | 0xc000_00a2)
}

/// What the record holds for an event of a path.
enum Named {
    /// The path, in the buffer of [`named`].
    Path,
    /// A socket.
    Socket,
    /// No event: a path that the trace leaves out, a device with no path under it, a pipe, or the console.
    Nothing,
    /// A gap: a path that the hook could not name, or a lookup whose status no stat checks again.
    Gap,
}

/// Names the event `tag` of a path in the record, into `out`. `None` is a path that the hook could not name. A write
/// below the package of the run is in the record. The trace leaves out its path otherwise, because the package is in
/// the store. A write that Windows refused (`V`) is in the record too, also of the store.
fn named(tag: u8, path: Option<&[u8]>, out: &mut Text<PATH>) -> Named {
    let Some(bytes) = path else {
        return Named::Gap;
    };
    let ignored =
        |path: &[u8]| skipped(path) && tag != b'V' && !(tag == b'W' && sourced(path)) && !(tag == b'm' && serves(path));
    if ignored(bytes) {
        return Named::Nothing;
    }
    let absolute = |path: &[u8]| path.get(1) == Some(&b':') || path.starts_with(b"//");
    // NT compares the names of devices with no regard to case, as the prefixes of `path`.
    let under = |prefix: &[u8]| case::strip_prefix(bytes, prefix).is_some();
    // The name under `/Device/`, or a name of the DOS device namespace, as `PhysicalDrive0` or `Volume{…}/dir/file`.
    let device = case::strip_prefix(bytes, b"/Device/").unwrap_or(bytes);
    if under(b"/Device/Afd") {
        // An AFD open creates a socket, also before a connection succeeds.
        Named::Socket
    } else if absolute(bytes) {
        // A search of `PATH` in user space examines each candidate. subrosa keys a search from each that lies in `PATH`.
        match tag != b'?' && out.push(bytes) {
            true => Named::Path,
            false => Named::Gap,
        }
    } else if (!device.is_empty() && !device.contains(&b'/'))
        || [b"/Device/NamedPipe/".as_slice(), b"/Device/ConDrv/", b"pipe/"]
            .into_iter()
            .any(under)
    {
        // A device with no path under it carries no filesystem input, as /dev on Unix: `PhysicalDrive0`, `CONOUT$`,
        // or `/Device/Null`. Nor does a pipe or the console, whose names have a path under the device.
        Named::Nothing
    } else if under(b"/Device/") && dos(bytes, out) {
        let path = out.as_bytes();
        if ignored(path) {
            Named::Nothing
        } else if tag != b'?' && absolute(path) {
            Named::Path
        } else {
            Named::Gap
        }
    } else {
        Named::Gap
    }
}

/// Records the event `tag` of a path, after a call that wrote no path ([`named`]).
fn observed(tag: u8, path: Option<&[u8]>) {
    path_observation(tag, path, || None);
}

/// Records the read of the image at `path`, which the loader mapped, with the identity of its file ([`image`]), or as
/// [`observed`] does when the file gives none. A library of the system has its own tag (`i`), because only a test takes
/// it as an input. For each other library, records what is at each place where the loader looks before it searches
/// `PATH`: the directory of the program, and the working directory. A file that comes there takes the place of the
/// library at the next start. The reader keys the search of `PATH` itself.
fn loaded_image(path: Option<&[u8]>) {
    if path.is_some_and(system_image) {
        return observed(b'i', path);
    }
    path_observation(b'R', path, || path.and_then(image));
    let Some(path) = path.filter(|path| !skipped(path)) else {
        return;
    };
    let split = |path: &'_ [u8]| path.iter().rposition(|&byte| byte == b'/').unwrap_or(0);
    let (dir, name) = path.split_at(split(path));
    let program = state().program.as_bytes();
    let program = &program[..split(program)];
    if case::strip_prefix(dir, program).is_some_and(<[u8]>::is_empty) {
        return;
    }
    let mut places = [const { Text::<PATH>::new() }; 2];
    let named = places[0].push(program) && current(&mut places[1]);
    for place in &mut places {
        let there = (named && place.push(name))
            .then(|| object(place.as_bytes(), |object| examined(object, 0, |_| ())))
            .flatten();
        let tag = there.map_or(b'?', |found| found.map_or_else(looked, |()| b'S'));
        observed(tag, Some(place.as_bytes()));
    }
}

/// Samples the native file identity only after the trace accepts its path. An update (`u`) with no identity is a gap.
fn path_observation(tag: u8, path: Option<&[u8]>, identity: impl FnOnce() -> Option<[u8; 32]>) {
    let mut out = Text::new();
    match named(tag, path, &mut out) {
        Named::Path if out.as_bytes().len() > PATH => gap(),
        Named::Path => match identity() {
            Some(fields) => push([if tag == b'u' { b"u" } else { b"o" }, &fields, out.as_bytes(), b"\0"]),
            None if tag == b'u' => gap(),
            None => push([&[tag], out.as_bytes(), b"\0"]),
        },
        Named::Socket => event(b'N', b"socket"),
        Named::Nothing => {}
        Named::Gap => gap(),
    }
}

/// What the handle `file` of an open gives of its file for the event of a read: the file ID, the size, the change
/// time, and the time before the query, each in 8 little-endian bytes ([`stat`]). `None` when the query fails, as for
/// a handle of no file.
fn held(file: Handle) -> Option<[u8; 32]> {
    // SAFETY: the handle is live, and the buffer of `stat` holds the 72 bytes of FILE_STAT_INFORMATION.
    stat(|info, io| unsafe { NtQueryInformationFile(file, io, info, 72, 68) })
}

/// What the file at the record path `path` gives now for the event of a read, as [`held`] gives it for a handle. The
/// loader opens and maps an image itself, and gives the tracer no handle. A mapped image takes no write and no removal,
/// so this query after the map names the file that the image holds, unless a rename moved it in between. `None` when
/// no file is there.
fn image(path: &[u8]) -> Option<[u8; 32]> {
    object(path, |object| {
        // SAFETY: the object holds a counted name, and the buffer of `stat` holds the 72 bytes of
        // FILE_STAT_INFORMATION.
        stat(|info, io| unsafe { NtQueryInformationByName(object, io, info, 72, 68) })
    })
    .flatten()
}

/// The identity of a file for the event of a read, from `query`, which fills FILE_STAT_INFORMATION (class 68): the
/// file ID, the size, the change time, and the time before the query, each in 8 little-endian bytes. Both times count
/// nanoseconds since the Unix epoch. The clock gives the last system tick, as in `fs::changes_from`.
/// A change in the same tick cannot prove that the open followed the change.
fn stat(query: impl FnOnce(Handle, *mut IoStatus) -> i32) -> Option<[u8; 32]> {
    let unix = |time: i64| time.saturating_sub(116_444_736_000_000_000).saturating_mul(100);
    let mut now = 0;
    // SAFETY: the call writes one FILETIME into the eight bytes of `now`.
    unsafe { GetSystemTimeAsFileTime(&raw mut now) };
    // FILE_STAT_INFORMATION: FileId at byte 0, ChangeTime at byte 32, and EndOfFile at byte 48.
    let mut info = [0i64; 9];
    let mut io = IoStatus {
        status: 0,
        information: 0,
    };
    if query(info.as_mut_ptr().cast(), &raw mut io) < 0 {
        return None;
    }
    let mut held = [0; 32];
    held[..8].copy_from_slice(&info[0].to_le_bytes());
    held[8..16].copy_from_slice(&info[6].to_le_bytes());
    held[16..24].copy_from_slice(&unix(info[4]).to_le_bytes());
    held[24..].copy_from_slice(&unix(i64::try_from(now).ok()?).to_le_bytes());
    Some(held)
}

/// FILE_OPEN_BY_FILE_ID: the name of an open is the file ID or the object ID of a file on the volume of its root.
const BY_ID: u32 = 0x2000;

/// FILE_OPEN_REPARSE_POINT: an open of a link opens the link itself.
const REPARSE: u32 = 0x20_0000;

/// Records the read of `file`, which an open by file ID gave ([`BY_ID`]), at the path that Windows names for the file
/// now: the file ID there, which the validator looks up again, and the event `tag` of a read of a file. A file ID is
/// unique on its volume, so another file at that path, or none, runs the program again. A directory gives the program
/// nothing by the open: a listing or a query of its handle records its own event. Windows can name a path that holds
/// another file for such a handle, so a path keys the read only while it holds that file ID. Else the read is a gap.
// Keep the path buffers for a file ID off the stack of an ordinary open.
#[inline(never)]
fn by_id(tag: u8, file: Handle) {
    let mut id = Identity {
        volume: 0,
        file: [0; 16],
    };
    let mut attributes = [0u32; 2];
    // SAFETY: FileIdInfo (18) fills the 24 bytes of FILE_ID_INFO, and FileAttributeTagInfo (9) the 8 bytes of
    // FILE_ATTRIBUTE_TAG_INFO, on success.
    let ok = unsafe {
        GetFileInformationByHandleEx(file, 18, (&raw mut id).cast(), 24) != 0
            && GetFileInformationByHandleEx(file, 9, attributes.as_mut_ptr().cast(), 8) != 0
    };
    let (mut path, mut out) = (Text::new(), Text::new());
    if !ok || !queried(file, &mut path) {
        return gap();
    }
    match named(tag, Some(path.as_bytes()), &mut out) {
        Named::Nothing => {}
        Named::Path if identity(out.as_bytes()) == Some(id) => {
            // FILE_ATTRIBUTE_DIRECTORY.
            if tag == b'R' && attributes[0] & 0x10 == 0 {
                event(tag, out.as_bytes());
            }
            // SAFETY: the successful query initialized FILE_ID_INFO, which holds the fields of the lookup.
            unsafe {
                record::metadata(
                    Some(Call::FileId),
                    (Validation::Repeat, late()),
                    out.event(),
                    (&raw const id).cast(),
                    0,
                );
            }
        }
        _ => gap(),
    }
}

/// The file ID of the file at the record path `path` now, or none when no file is there.
fn identity(path: &[u8]) -> Option<Identity> {
    let query = |file| {
        let mut id = Identity {
            volume: 0,
            file: [0; 16],
        };
        // SAFETY: the handle is live. FileIdInfo (18) fills FILE_ID_INFO on success.
        let found = unsafe { GetFileInformationByHandleEx(file, 18, (&raw mut id).cast(), 24) };
        (found != 0).then_some(id)
    };
    object(path, |object| examined(object, 0, query).ok().flatten()).flatten()
}

/// Opens `object` with the options `options` to examine it, and gives `take` its handle. `Err` is the status of a failed
/// open.
fn examined<T>(object: &Object, options: u32, take: impl FnOnce(Handle) -> T) -> Result<T, i32> {
    let mut handle = ptr::null_mut();
    let mut status = IoStatus {
        status: 0,
        information: 0,
    };
    // FILE_READ_ATTRIBUTES and SYNCHRONIZE, each share, and FILE_OPEN_FOR_BACKUP_INTENT with
    // FILE_SYNCHRONOUS_IO_NONALERT, as the validator opens a directory too.
    // SAFETY: the object holds a counted name, and Windows writes the handle and the status.
    let opened = unsafe { NtOpenFile(&raw mut handle, 0x10_0080, object, &raw mut status, 7, 0x4020 | options) };
    if opened < 0 {
        return Err(opened);
    }
    let taken = take(handle);
    // SAFETY: the open gave the handle, which this call owns.
    unsafe { NtClose(handle) };
    Ok(taken)
}

/// The event of a write of a path before its call ([`record::Intent`]). A kill inside the call then keeps the write.
/// `None` with no such event: a socket, a pipe, or a path that the trace leaves out.
fn writing(path: Option<&[u8]>) -> Option<Intent> {
    let mut out = Text::new();
    match named(b'W', path, &mut out) {
        Named::Path => record::intent([b"W", out.event()]),
        Named::Gap => {
            gap();
            None
        }
        Named::Socket | Named::Nothing => None,
    }
}

/// Ends the event of a write before its call ([`writing`]): `status` is the status of the call. A write that Windows
/// refused is `V`, so subrosa can name its path in a failure. Each other write that failed changed nothing.
fn finished(intent: Intent, status: i32) {
    intent.commit(match () {
        () if status >= 0 => b'W',
        () if denied(status) => b'V',
        () => b'-',
    });
}

/// Records what a write of `path` that failed with `status` tells the image: what is there now, or the entries of a
/// directory that is not empty. Windows can refuse the write for the rights of the path ([`denied`]). With nothing at
/// the path, the directory above it can be the cause. Only a write with an event before its call ([`writing`]) has such
/// a path: a lookup of a pipe connects to it, in place of the next client.
#[cold]
#[inline(never)]
fn unwritten(path: &[u8], status: i32) {
    if skipped(path) {
        return;
    }
    let directory = above(path).map(|end| &path[..end]);
    for path in [Some(path), directory].into_iter().flatten() {
        let mut found = [0; 188];
        let len = object(path, |object| sample(Call::Basic, object, &mut found));
        // A lookup that fails holds its status in four bytes.
        let tag = match found.first_chunk() {
            Some(error) if len == Some(4) => looked(i32::from_le_bytes(*error)),
            _ if status.cast_unsigned() == NOT_EMPTY => b'L',
            _ if denied(status) => b'U',
            _ => b'S',
        };
        observed(tag, Some(path));
        if tag != b'A' {
            break;
        }
    }
}

/// The lookups of a path that the validator repeats. A sample of a directory takes each one.
const SAMPLED: [Call; 4] = [Call::File, Call::Reparse, Call::Basic, Call::Network];

/// What each lookup of [`SAMPLED`] gave for one directory: the bytes of its value, or none.
type Sample = [([u8; 188], u8); SAMPLED.len()];

/// The directory of a path that a call can write, and what each lookup of [`SAMPLED`] gave for it before the call.
/// A write of an entry changes its directory. So a later reply of the directory can differ from an earlier one, and
/// only these samples show that the image made the difference, and that no other writer did.
struct Around {
    /// The directory is a prefix of the path already held by the write.
    dir: usize,
    before: Sample,
}

impl Around {
    /// Samples the directory of the path of `intent` before its call ([`Around::of`]).
    fn before(intent: &mut Intent) -> Option<Self> {
        // The event after its tag is the path and its NUL byte.
        Self::of(intent.body().strip_suffix(b"\0")?)
    }

    /// Samples the directory of `path`, which a record names, before a call that writes the path. `None` for a
    /// directory that the trace leaves out. A directory that takes no sample marks the record
    /// ([`record::UNSAMPLED`]).
    fn of(path: &[u8]) -> Option<Self> {
        let dir = &path[..above(path)?];
        if skipped(dir) {
            return None;
        }
        let mut around = Self {
            dir: dir.len(),
            before: [([0; 188], 0); SAMPLED.len()],
        };
        if sampled(dir, &mut around.before).is_none() {
            record::mark(record::UNSAMPLED);
            return None;
        }
        Some(around)
    }

    /// Samples the directory again after the call wrote. Each lookup whose reply changed gives two events: the reply
    /// before the call (`b`), and the reply after it (`a`).
    fn after(&self, path: &[u8]) {
        let mut dir = Text::<PATH>::new();
        let mut after = [([0; 188], 0); SAMPLED.len()];
        if !path.get(..self.dir).is_some_and(|name| dir.push(name)) || sampled(dir.as_bytes(), &mut after).is_none() {
            return record::mark(record::UNSAMPLED);
        }
        for ((op, (before, was)), (after, now)) in SAMPLED.into_iter().zip(&self.before).zip(&after) {
            let (was, now) = (usize::from(*was), usize::from(*now));
            if was != 0 && now != 0 && before[..was] != after[..now] {
                record::reply(op, (Validation::Before, false), &before[..was], dir.event());
                record::reply(op, (Validation::After, false), &after[..now], dir.event());
            }
        }
    }
}

/// The bytes of `path`, which a record names, that name its directory. A root keeps its separator, as `C:/`.
fn above(path: &[u8]) -> Option<usize> {
    let parent = path.iter().rposition(|&byte| byte == b'/')?;
    Some(parent + usize::from(path[..parent].ends_with(b":")))
}

/// What each lookup of [`SAMPLED`] gives now for the directory `dir`, which a record names. `None` for a name that
/// no NT path holds.
fn sampled(dir: &[u8], out: &mut Sample) -> Option<()> {
    object(dir, |object| {
        for (op, (fields, len)) in SAMPLED.into_iter().zip(out) {
            *len = sample(op, object, fields);
        }
    })
}

/// Gives `take` the object of a lookup of `path`, which a record names, as the validator makes it. `None` for a name
/// that no NT path holds.
fn object<T>(path: &[u8], take: impl FnOnce(&Object) -> T) -> Option<T> {
    // The NT name of a DOS path, and of a share, as the validator spells it.
    let (lead, rest) = match path.strip_prefix(b"//") {
        Some(share) => ("\\??\\UNC\\", share),
        None => ("\\??\\", path),
    };
    let mut units = [0; PATH];
    let mut len = 0;
    for unit in lead
        .encode_utf16()
        .chain(core::str::from_utf8(rest).ok()?.encode_utf16())
    {
        *units.get_mut(len)? = if unit == u16::from(b'/') {
            u16::from(b'\\')
        } else {
            unit
        };
        len += 1;
    }
    let bytes = u16::try_from(len * 2).ok()?;
    let name = Unicode {
        len: bytes,
        capacity: bytes,
        text: units.as_ptr(),
    };
    let object = Object {
        len: u32::try_from(size_of::<Object>()).ok()?,
        root: ptr::null_mut(),
        name: &raw const name,
        attributes: 64,
        security: ptr::null_mut(),
        quality: ptr::null_mut(),
    };
    Some(take(&object))
}

/// What the lookup `op` gives for `object` now: the bytes of its value in `fields` ([`record::packed`]), or 0 with
/// none. A handle lookup with no open has no value, as for the validator.
fn sample(op: Call, object: &Object, fields: &mut [u8; 188]) -> u8 {
    let mut buffer = [0u64; 8];
    let info = buffer.as_mut_ptr().cast::<c_void>();
    let error = match op {
        // SAFETY: the object holds a counted name, and the aligned buffer holds each attribute result.
        Call::Basic => unsafe { NtQueryAttributesFile(object, info) },
        // SAFETY: as above.
        Call::Network => unsafe { NtQueryFullAttributesFile(object, info) },
        _ => {
            let options = if op == Call::Reparse { REPARSE } else { 0 };
            // SAFETY: the handle is live, and the aligned buffer holds the 52-byte result.
            let query = |file| unsafe { GetFileInformationByHandle(file, info) };
            if !examined(object, options, query).is_ok_and(|found| found != 0) {
                return 0;
            }
            0
        }
    };
    // A warning status supplies no fields, and no error that the validator repeats.
    if error > 0 {
        return 0;
    }
    // SAFETY: STATUS_SUCCESS initialized the result of this lookup, which the buffer holds.
    let value = unsafe { record::packed(op, buffer.as_ptr().cast(), error, fields) };
    value.map_or(0, |value| u8::try_from(value.len()).unwrap_or(0))
}

/// Whether an open with `access` and `options` writes: it asks to write, append, or delete, or to delete on close.
fn writes(access: u32, options: u32) -> bool {
    access & (0x4000_0000 | 0x1000_0000 | 0x10000 | 2 | 4) != 0 || options & 0x1000 != 0
}

/// A served file permits only read, execute, and synchronization rights. Windows can grant writes through MAXIMUM_ALLOWED.
fn read_only(access: u32, options: u32) -> bool {
    // GENERIC_READ, GENERIC_EXECUTE, SYNCHRONIZE, READ_CONTROL, FILE_READ_ATTRIBUTES, FILE_EXECUTE, FILE_READ_EA, FILE_READ_DATA.
    const READ: u32 = 0x8000_0000 | 0x2000_0000 | 0x10_0000 | 0x2_0000 | 0x80 | 0x20 | 8 | 1;
    access & !READ == 0 && options & 0x1000 == 0
}

/// The attributes of a file that subrosa serves: `name` holds `units`, and `object` names it. A value stays in
/// place while a call reads it.
struct Served {
    units: Option<Heap<u16>>,
    name: Unicode,
    object: Object,
}

impl Served {
    const fn new() -> Self {
        Self {
            units: None,
            name: Unicode {
                len: 0,
                capacity: 0,
                text: ptr::null(),
            },
            object: Object {
                len: 0,
                root: ptr::null_mut(),
                name: ptr::null(),
                attributes: 0,
                security: ptr::null_mut(),
                quality: ptr::null_mut(),
            },
        }
    }

    /// Attributes of the served replacement for `object`. The root/newline/directory setting maps root-relative paths
    /// ending in `Cargo.toml` or `Cargo.lock` to flat names in the served directory. `<name>` is the flat name of
    /// `<rest>` ([`served`]). `None` for each other file, and in a call of the tracer itself.
    unsafe fn serve(&mut self, object: *const Object) -> Option<Result<*const Object, i32>> {
        let serve = state().serve.as_bytes();
        let newline = serve.iter().position(|&byte| byte == b'\n')?;
        let (root, dir) = (&serve[..newline], &serve[newline + 1..]);
        // SAFETY: the caller forwards the attributes of the intercepted call.
        let attributes = unsafe { object.as_ref() }?;
        // SAFETY: the attributes carry a valid counted name.
        let name = unsafe { unicode(attributes.name) }?;
        let separator = |unit: &u16| *unit == u16::from(b'\\') || *unit == u16::from(b'/');
        let last = name.rsplit(separator).next()?;
        let named = |file: &[u8]| {
            last.len() == file.len()
                && (last.iter().zip(file))
                    .all(|(&unit, byte)| u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(byte)))
        };
        if !named(b"Cargo.toml") && !named(b"Cargo.lock") {
            return None;
        }
        let _guard = Guard::enter()?;
        let mut path = Text::<PATH>::new();
        // SAFETY: as above.
        if !unsafe { object_path(object, &mut path) } {
            return None;
        }
        let rest = case::strip_prefix(path.as_bytes(), root)?
            .strip_prefix(b"/")
            .filter(|rest| !rest.is_empty())?;
        let mut name = Text::<PATH>::new();
        if !(name.push(b"/") && served(rest, &mut name)) {
            return None;
        }
        let mut len = 0;
        let parts: [&[u8]; 3] = [b"\\??\\", dir, name.as_bytes()];
        // Only a mapped Cargo file needs this buffer. Its UTF-8 byte count bounds its UTF-16 unit count.
        let capacity = parts.iter().map(|part| part.len()).sum::<usize>().min(PATH);
        let Some(units) = Heap::new(capacity) else {
            return Some(Err(0xc000_0017u32.cast_signed())); // STATUS_NO_MEMORY
        };
        let units = self.units.insert(units);
        for unit in parts
            .iter()
            .flat_map(|part| core::str::from_utf8(part).ok())
            .flat_map(str::encode_utf16)
        {
            *units.get_mut(len)? = if unit == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                unit
            };
            len += 1;
        }
        let bytes = u16::try_from(len * 2).ok()?;
        self.name = Unicode {
            len: bytes,
            capacity: bytes,
            text: units.as_ptr(),
        };
        self.object = Object {
            len: u32::try_from(size_of::<Object>()).ok()?,
            root: ptr::null_mut(),
            name: &raw const self.name,
            attributes: attributes.attributes,
            security: attributes.security,
            quality: attributes.quality,
        };
        Some(Ok(&raw const self.object))
    }

    /// Calls the native operation on the generated file when it exists. Returns the object that supplied its reply.
    unsafe fn through(
        &mut self,
        object: *const Object,
        reads: bool,
        call: impl Fn(*const Object) -> i32,
    ) -> (i32, Option<&Object>) {
        // SAFETY: the caller forwards the attributes of the intercepted call.
        if reads && let Some(mapped) = unsafe { self.serve(object) } {
            let other = match mapped {
                Ok(other) => other,
                Err(status) => return (status, None),
            };
            let result = call(other);
            if looked(result) != b'A' {
                return (result, Some(&self.object));
            }
        }
        (call(object), None)
    }
}

/// Checks the file identity on the same handle that the process opened or queried.
fn document_handle(file: Handle) {
    let state = state();
    if state.document.is_none() && state.reader.is_none() {
        return;
    }
    // SAFETY: GetFileType accepts the live handle. A pipe or character device cannot be a protected regular file.
    if matches!(unsafe { GetFileType(file) }, 2 | 3) {
        return;
    }
    let mut id = Identity {
        volume: 0,
        file: [0; 16],
    };
    const _: () = assert!(size_of::<Identity>() == 24);
    // SAFETY: FileIdInfo (18) fills FILE_ID_INFO on success. A successful query identifies a file of unknown type.
    let ok = unsafe { GetFileInformationByHandleEx(file, 18, (&raw mut id).cast(), 24) };
    if ok == 0 && mount_manager(file) {
        return;
    }
    if ok == 0 || id.file == [0; 16] || state.document == Some(id) {
        gap();
    } else if !draft::active(file)
        && !draft::named(file)
        && state
            .reader
            .as_ref()
            .is_some_and(|reader| id == reader.source.saved || id == reader.source.private)
    {
        draft::reject();
    }
}

/// Whether the object manager names the open `file` as the mount manager (`MOUNTMGR_DEVICE_NAME`). That device answers
/// each query of the name of a volume, and it holds no file. So its handle gives no file identity, and it is no name of
/// a protected file. Windows opens it in `GetFinalPathNameByHandleW`, as rustc does for each canonical path.
fn mount_manager(file: Handle) -> bool {
    const NAME: &[u8] = b"\\Device\\MountPointManager";
    // A counted string, then its units.
    let mut name = [0u64; 16];
    let mut returned = 0;
    // SAFETY: ObjectNameInformation (1) writes a counted string and its units into the aligned buffer of 128 bytes.
    let status = unsafe { NtQueryObject(file, 1, name.as_mut_ptr().cast(), 128, &raw mut returned) };
    // SAFETY: a successful query wrote a valid counted string at the start of the buffer.
    status >= 0
        && unsafe { unicode(name.as_ptr().cast()) }.is_some_and(|units| {
            // NT compares the name of a device with no regard to case.
            units.len() == NAME.len()
                && (units.iter().zip(NAME))
                    .all(|(&unit, byte)| u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(byte)))
        })
}

/// Whether this process has the rule of a rename check ([`State::keep`]).
fn ruled() -> bool {
    state().keep.len() != 0
}

/// Whether the rule of a rename check refuses an open of `object` with `access` and `options`, which makes or replaces
/// the file as `disposition` says ([`refuses`]). An open that can change only the attributes or the rights counts too.
/// A name that the tracer cannot give counts as one that the rule keeps.
#[cold]
unsafe fn refused(object: *const Object, (access, options): (u32, u32), disposition: u32) -> bool {
    // FILE_WRITE_EA, FILE_DELETE_CHILD, FILE_WRITE_ATTRIBUTES, WRITE_DAC, WRITE_OWNER, and MAXIMUM_ALLOWED.
    let changes = disposition != 1 || writes(access, options) || access & 0x20c_0150 != 0;
    let Some(_guard) = changes.then(Guard::enter).flatten() else {
        return false;
    };
    let mut path = Text::new();
    // SAFETY: the caller forwards the attributes of the intercepted call.
    let named = options & BY_ID == 0 && unsafe { object_path(object, &mut path) };
    !named || refuses(path.as_bytes(), disposition, options)
}

/// Whether the rule of a rename check keeps the entry `path` from a call that can write it, as an open with `disposition`
/// and `options` does. The rule keeps the saved workspace, and each file with another name, which can be a saved file.
/// It keeps nothing below a directory that the action writes. The real path of the entry decides, or for a new entry the
/// real path of its directory. Windows has no rule for one action that keeps a directory and changes no rights in it. So
/// a program that calls the kernel itself passes this one.
#[cold]
fn refuses(path: &[u8], disposition: u32, options: u32) -> bool {
    let rule = state().keep.as_bytes();
    let end = (rule.windows(2).position(|pair| pair == b"\n\n")).unwrap_or(rule.len());
    let kept = |real: &[u8], linked: bool| (linked || under(&rule[..end], real)) && !under(&rule[end..], real);
    let (mut name, mut real) = (Text::new(), Text::new());
    match named(b'V', Some(path), &mut name) {
        Named::Path => {}
        // A pipe, the console, or a device holds no file.
        Named::Socket | Named::Nothing => return false,
        Named::Gap => return true,
    }
    let name = name.as_bytes();
    let name = (name.strip_suffix(b"/").filter(|name| !name.ends_with(b":"))).unwrap_or(name);
    let entry = object(name, |object| {
        examined(object, options & REPARSE, |file| {
            let mut info = [0u64; 3];
            // SAFETY: the handle is live. FileStandardInfo (1) fills the 24 bytes, with the count of names at byte 16.
            unsafe { GetFileInformationByHandleEx(file, 1, info.as_mut_ptr().cast(), 24) };
            final_path(file, 0, &mut real).then_some(info[2] & 0xffff_ffff > 1)
        })
    });
    match entry {
        // An open that only makes a new file fails when the file exists, and one that makes none fails without it.
        Some(Ok(_)) if disposition == 2 => false,
        Some(Err(status)) if looked(status) == b'A' && matches!(disposition, 1 | 4) => false,
        Some(Ok(Some(linked))) => kept(real.as_bytes(), linked),
        Some(Err(status)) if looked(status) == b'A' => {
            // The call makes the target of a link that names no file.
            let link = object(name, |object| examined(object, REPARSE, |_| ()));
            let (dir, last) = name.split_at(above(name).unwrap_or(0));
            let dir = object(dir, |object| examined(object, 0, |file| final_path(file, 0, &mut real)));
            match (link, dir) {
                (Some(Err(_)), Some(Ok(true))) => {
                    let last = last.strip_prefix(b"/").unwrap_or(last);
                    let placed = (real.as_bytes().ends_with(b"/") || real.push(b"/")) && real.push(last);
                    !placed || kept(real.as_bytes(), false)
                }
                // The call fails too when the directory of the entry does not exist.
                (Some(Err(_)), Some(Err(status))) if looked(status) == b'A' => false,
                _ => true,
            }
        }
        _ => kept(name, false),
    }
}

/// The start of an open of `object` with `access` and `options`, which asks to make or replace the file when `makes`
/// holds. An open that can write takes its event before the call ([`writing`]).
unsafe fn opening(
    object: *const Object,
    (access, options): (u32, u32),
    makes: bool,
) -> (Option<Intent>, Option<Around>) {
    if !(makes || writes(access, options)) {
        return (None, None);
    }
    let Some(_guard) = Guard::enter() else {
        return (None, None);
    };
    // A file ID names no path before the open, so a write by its ID has no event before its call.
    if options & BY_ID != 0 {
        gap();
        return (None, None);
    }
    let mut path = Text::new();
    // SAFETY: the caller forwards the attributes of the intercepted call.
    let named = unsafe { object_path(object, &mut path) };
    leads_out(&mut path, None, options & REPARSE == 0);
    let mut intent = writing(named.then(|| path.as_bytes()));
    // Only an open that can make the file changes its directory.
    let around = intent.as_mut().filter(|_| makes).and_then(Around::before);
    (intent, around)
}

/// Records the open of `object`, which gave `status`. `changed` holds for an open that made or replaced the file,
/// `makes` for one that asked to make or replace it, and `extended` for one with extended attributes. `intent` is the
/// event of a write before the call ([`opening`]).
unsafe fn opened(
    file: *const Handle,
    object: *const Object,
    (access, options): (u32, u32),
    (status, redirected): (i32, Option<&Object>),
    (changed, makes, extended): (bool, bool, bool),
    (mut intent, around): (Option<Intent>, Option<Around>),
) {
    let guard = Guard::enter();
    if guard.is_some() && status >= 0 && status != 0x103 {
        // SAFETY: the completed successful operation wrote the actual handle before returning it to its caller.
        document_handle(unsafe { *file });
        if let Some((around, intent)) = around.filter(|_| changed).zip(intent.as_mut()) {
            around.after(intent.body());
        }
        // FILE_DELETE_ON_CLOSE removes the entry at the close of the handle, which samples its directory.
        if intent.is_some() && options & 0x1000 != 0 {
            // SAFETY: the completed successful operation wrote the handle.
            removes(unsafe { *file });
        }
    }
    let tag = match () {
        () if guard.is_none() => None,
        () if status == 0x103 => {
            gap();
            None
        }
        // A write that failed changed nothing. One that Windows refused is `V`.
        () if status < 0 && (makes || writes(access, options)) => Some(if denied(status) { b'V' } else { b'-' }),
        // An open that asked for more than the attributes and that Windows denied can find a path whose attributes the
        // process may read. The stat of subrosa asks for the attributes alone, so they decide the class. When they show
        // the path, its own rights refused the open, and subrosa keys its rights by its change time, which a later
        // change of those rights moves (`sys::fs::change_time`).
        () if status.cast_unsigned() == ACCESS_DENIED => {
            let mut info = [0u64; 5];
            // SAFETY: the attributes stay valid through this call, and the buffer holds a `FILE_BASIC_INFORMATION`.
            let attributes = unsafe { NtQueryAttributesFile(object, info.as_mut_ptr().cast()) };
            Some(if attributes >= 0 { b'U' } else { looked(attributes) })
        }
        () if status < 0 => Some(looked(status)),
        () if changed || writes(access, options) => Some(b'W'),
        () if options & 1 == 0 && access & (0x8000_0000 | 1) != 0 => Some(b'R'),
        () => Some(b'S'),
    };
    let Some(tag) = tag else {
        if let Some(intent) = intent {
            intent.commit(b'-');
        }
        return;
    };
    // The name of an open by file ID is a number of its volume. Its file has a path only after the open.
    if options & BY_ID != 0 {
        match (status >= 0, tag) {
            // SAFETY: a successful open wrote the handle that its caller still owns.
            (true, b'R' | b'S') => by_id(tag, unsafe { *file }),
            // No path names the absence of a number. A write had its gap before its call ([`opening`]).
            _ => gap(),
        }
        return;
    }
    let mut path = Text::new();
    // Keep the actual opening path for later handle queries, including reads from the Cargo view.
    let object = redirected.map_or(object, ptr::from_ref);
    // SAFETY: the original and the redirected attributes remain live until the hook returns.
    let named = unsafe { object_path(object, &mut path) };
    // SAFETY: a successful open wrote the handle that its caller still owns.
    leads_out(
        &mut path,
        (status >= 0).then(|| unsafe { *file }),
        options & REPARSE == 0,
    );
    if named {
        draft::unqualified(path.as_bytes());
    }
    if named && status >= 0 {
        // SAFETY: a successful open wrote the handle that its caller still owns.
        let handle = unsafe { *file };
        // SAFETY: object_path read these attributes and their name. They remain live through this call.
        let object = unsafe { &*object };
        remember(
            handle,
            path.as_bytes(),
            (options & REPARSE != 0, ordinary(object)),
            object.attributes & 2 == 0,
            access & 0x0200_0000 == 0,
        );
    }
    if redirected.is_some() {
        if named && matches!(tag, b'R' | b'S') && serves(path.as_bytes()) {
            event(tag, path.as_bytes());
        } else {
            gap();
        }
        return;
    }
    if intent.is_some()
        && status == 0
        && !changed
        && access & (0x8000_0000 | 0x1000_0000 | 1) != 0
        && writes(access, options)
    {
        // The open can read the old bytes before it changes them. The identity of the file tells subrosa whether it has
        // bytes from before the run.
        // SAFETY: a successful open wrote the handle that its caller still owns.
        path_observation(b'u', named.then(|| path.as_bytes()), || held(unsafe { *file }));
    }
    let path = named.then(|| path.as_bytes());
    // AFD makes a socket from the extended attributes of an open. With none it makes a handle that only waits for other
    // sockets, as the poll handle of mio (`/Device/Afd/Mio`), so that open is no socket.
    if !extended && path.is_some_and(|path| case::strip_prefix(path, b"/Device/Afd").is_some()) {
        return;
    }
    let record = || {
        path_observation(tag, path, || {
            // SAFETY: a successful open wrote the handle that its caller still owns.
            (tag == b'R' && status >= 0).then(|| held(unsafe { *file })).flatten()
        });
    };
    match intent {
        Some(intent) if matches!(tag, b'W' | b'V' | b'-') => {
            finished(intent, status);
            if let (true, Some(path)) = (status < 0, path) {
                unwritten(path, status);
            }
        }
        Some(intent) => {
            intent.commit(b'-');
            record();
        }
        None if tag == b'-' => {}
        // A write with no event before its call names a path that the trace leaves out, such as one of the store. A
        // refusal of it is in the record all the same (`V`).
        None => record(),
    }
}

unsafe extern "system" fn create_file(
    file: *mut Handle,
    access: u32,
    object: *const Object,
    status: *mut IoStatus,
    size: *const i64,
    attributes: u32,
    share: u32,
    disposition: u32,
    options: u32,
    ea: Handle,
    ea_len: u32,
) -> i32 {
    // A file that subrosa serves opens in place of the file of the workspace, when the call opens and does not write it.
    // SAFETY: the caller supplies the native attributes through this open.
    if unsafe { object.as_ref() }.is_some_and(|object| draft::unsupported(object.root)) {
        return 0xc000_0022u32.cast_signed();
    }
    let reads = disposition == 1 && read_only(access, options);
    // SAFETY: the attributes remain valid through this call.
    let refused = ruled() && unsafe { refused(object, (access, options), disposition) };
    // SAFETY: as above.
    let around = unsafe { opening(object, (access, options), disposition != 1) };
    let mut served = Served::new();
    // SAFETY: forward the original ABI and arguments without changing their ownership. A served object holds a valid
    // counted name.
    let (result, redirected) = unsafe {
        served.through(object, reads, |object| {
            if refused {
                return ACCESS_DENIED.cast_signed();
            }
            NtCreateFile(
                file,
                access,
                object,
                status,
                size,
                attributes,
                share,
                disposition,
                options,
                ea,
                ea_len,
            )
        })
    };
    // SAFETY: a completed successful create fills the caller's status block.
    let changed = result >= 0 && result != 0x103 && unsafe { (*status).information != 1 };
    // SAFETY: the attributes remain valid through this call.
    unsafe {
        opened(
            file,
            object,
            (access, options),
            (result, redirected),
            (changed, disposition != 1, !ea.is_null() && ea_len > 0),
            around,
        )
    };
    result
}

unsafe extern "system" fn open_file(
    file: *mut Handle,
    access: u32,
    object: *const Object,
    status: *mut IoStatus,
    share: u32,
    options: u32,
) -> i32 {
    // SAFETY: the caller supplies the native attributes through this open.
    if unsafe { object.as_ref() }.is_some_and(|object| draft::unsupported(object.root)) {
        return 0xc000_0022u32.cast_signed();
    }
    // SAFETY: the attributes remain valid through this call.
    let refused = ruled() && unsafe { refused(object, (access, options), 1) };
    // SAFETY: as above.
    let around = unsafe { opening(object, (access, options), false) };
    let mut served = Served::new();
    // SAFETY: forward the original ABI and arguments. A served object holds a valid counted name.
    let (result, redirected) = unsafe {
        served.through(object, read_only(access, options), |object| match refused {
            true => ACCESS_DENIED.cast_signed(),
            false => NtOpenFile(file, access, object, status, share, options),
        })
    };
    // SAFETY: the attributes remain valid through this call.
    unsafe {
        opened(
            file,
            object,
            (access, options),
            (result, redirected),
            (false, false, false),
            around,
        )
    };
    result
}

/// A case-insensitive lookup of a name, as the validator repeats it from the absolute NT name of the path
/// (`sys::fs::observed`). Its quality of service is none, or [`Quality::WIN32`], as in the open of the validator. A
/// handle that a child inherits (`OBJ_INHERIT`, 2) names the same file. Windows gives each path below the current
/// directory to a lookup from the handle of that directory, and [`object_path`] names the path of such a lookup from
/// the path of the handle. Other object policies need their own validation.
fn ordinary(object: &Object) -> bool {
    object.attributes & !2 == 64
        && object.security.is_null()
        // SAFETY: the caller of the native call gives no quality of service, or one that Windows reads too.
        && (object.quality.is_null() || unsafe { object.quality.cast::<Quality>().read_unaligned() } == Quality::WIN32)
}

/// A `SECURITY_QUALITY_OF_SERVICE`: its length, the impersonation level, the tracking mode, and the effective-only
/// flag.
#[derive(PartialEq)]
#[repr(C)]
struct Quality(u32, u32, u8, u8);

impl Quality {
    /// What `CreateFileW` gives each open with no `SECURITY_SQOS_PRESENT`: impersonation (2), dynamic tracking, and the
    /// effective rights only.
    const WIN32: Self = Self(12, 2, 1, 1);
}

unsafe fn query_object(
    object: *const Object,
    info: Handle,
    call: Call,
    query: unsafe extern "system" fn(*const Object, Handle) -> i32,
) -> i32 {
    let mut served = Served::new();
    // SAFETY: the native function receives the original or a served object of the same ABI.
    let (result, redirected) = unsafe { served.through(object, true, |actual| query(actual, info)) };
    if let Some(_guard) = Guard::enter() {
        let mut path = Text::new();
        let mut out = Text::new();
        let object = redirected.map_or(object, ptr::from_ref);
        // SAFETY: the attributes remain valid through the call.
        let named_path = unsafe { object_path(object, &mut path) };
        if redirected.is_some() && !(named_path && serves(path.as_bytes())) {
            gap();
            return result;
        }
        // The lookup gives the attributes of a link itself.
        leads_out(&mut path, None, false);
        // SAFETY: the caller supplied the attributes to the native lookup.
        let attributes = unsafe { object.as_ref() };
        let known = attributes.is_some_and(ordinary);
        if result == 0 && redirected.is_none() && state().document.is_some() {
            // These path queries return attributes without a file ID. Only the returned object type can exclude the document.
            let at = if call == Call::Basic { 32 } else { 48 };
            // SAFETY: a successful native query filled FileAttributes at this offset of its result.
            let attributes = unsafe { info.cast::<u8>().add(at).cast::<u32>().read_unaligned() };
            if attributes & (0x10 | 0x400) == 0 {
                gap();
            }
        }
        let late = late();
        match named(b'm', named_path.then(|| path.as_bytes()), &mut out) {
            // SAFETY: STATUS_SUCCESS initializes the ABI of this call. Any other status supplies no fields.
            Named::Path if result <= 0 && known => unsafe {
                record::metadata(Some(call), (Validation::Repeat, late), out.event(), info.cast(), result);
            },
            // A pipe, the console, a device, or a path that the trace leaves out is no input.
            Named::Nothing => {}
            _ => {
                let basic = call == Call::Basic;
                let query = FileQuery {
                    api: if basic {
                        FileApi::NtQueryAttributesFile
                    } else {
                        FileApi::NtQueryFullAttributesFile
                    },
                    class: if basic { 4 } else { 34 },
                    status: result.cast_unsigned(),
                    capacity: if basic { 40 } else { 56 },
                    flags: attributes.map_or(0, |object| object.attributes),
                };
                record::unverified_query(late, query, if named_path { path.as_bytes() } else { &[] });
            }
        }
    }
    result
}

unsafe extern "system" fn query_attributes(object: *const Object, info: Handle) -> i32 {
    // SAFETY: the hook forwards its caller's ABI and buffer.
    unsafe { query_object(object, info, Call::Basic, NtQueryAttributesFile) }
}

unsafe extern "system" fn query_full_attributes(object: *const Object, info: Handle) -> i32 {
    // SAFETY: the hook forwards its caller's ABI and buffer.
    unsafe { query_object(object, info, Call::Network, NtQueryFullAttributesFile) }
}

unsafe extern "system" fn file_information(file: Handle, info: Handle) -> i32 {
    // SAFETY: the draft reader forwards this native call while holding its source handle.
    if let Some(result) = unsafe { draft::metadata(file, info) } {
        return result;
    }
    let opened = Reading::of(file);
    guarded_call(
        // SAFETY: forward the caller's handle and result buffer.
        || unsafe { GetFileInformationByHandle(file, info) },
        |ok| {
            let error = if ok == 0 {
                // SAFETY: failure sets the calling thread's last error. Read it before any trace operation.
                unsafe { GetLastError() }.cast_signed()
            } else {
                0
            };
            draft::only_names(file, false);
            if ok != 0 {
                document_handle(file);
            }
            let query = FileQuery {
                api: FileApi::GetFileInformationByHandle,
                class: 0,
                status: error.cast_unsigned(),
                capacity: 52,
                flags: 0,
            };
            if ok == 0 && error == 0 {
                return record::unverified_query(late(), query, &[]);
            }
            // Windows refuses the query for the rights of the handle (`ERROR_ACCESS_DENIED`), which the open of the
            // image chose. The reply holds no field of the file.
            if ok == 0 && error == 5 {
                return;
            }
            let Some((path, call, validation)) = opened.as_ref().and_then(Reading::name) else {
                // SAFETY: only success initialized the 52-byte result, which starts with the attributes of the file.
                let direct = ok != 0 && unsafe { info.cast::<u32>().read_unaligned() } & 0x400 == 0;
                return handle_metadata(file, direct.then_some(Call::File), &[], info.cast(), ok != 0, query);
            };
            let name = &path[..path.len() - 1];
            if !skipped(name) || serves(name) {
                // SAFETY: only success initialized the 52-byte result.
                unsafe { record::metadata(Some(call), (validation, late()), path, info.cast(), error) };
                if ok != 0 {
                    located(file, &mut Text::new());
                }
            }
        },
    )
}

unsafe extern "system" fn file_information_ex(file: Handle, class: u32, info: Handle, len: u32) -> i32 {
    // FileIdBothDirectoryInfo, FileFullDirectoryInfo, and FileIdExtdDirectoryInfo list a directory, each also with a
    // restart. The hook of the native query that Windows makes inside the call records the listing ([`listed`]).
    if matches!(class, 10 | 11 | 14 | 15 | 19 | 20) {
        // SAFETY: forward the caller's handle, information class, and result buffer.
        return unsafe { GetFileInformationByHandleEx(file, class, info, len) };
    }
    // SAFETY: forward the caller's handle, information class, and result buffer.
    guarded_call(
        || unsafe { GetFileInformationByHandleEx(file, class, info, len) },
        |ok| {
            // SAFETY: failure sets the calling thread's last error. Read it before any trace operation.
            let error = unsafe { GetLastError() };
            // The status of the query: success, the refusal of the handle (`ERROR_ACCESS_DENIED`), or a failure.
            let status = match ok {
                0 if error == 5 => ACCESS_DENIED.cast_signed(),
                0 => -1,
                _ => 0,
            };
            if ok != 0 {
                document_handle(file);
            }
            if draft::active(file) {
                draft::reject();
            }
            // FileNameInfo (2) gives the name alone.
            draft::only_names(file, class == 2);
            // The class of `NtQueryInformationFile` that fills FileBasicInfo, FileStandardInfo, FileNameInfo,
            // FileStreamInfo, FileAttributeTagInfo, FileRemoteProtocolInfo, or FileNormalizedNameInfo. Each other
            // class takes 0, which is no class of a file.
            let native = match class {
                0 => 4,
                1 => 5,
                2 => 9,
                7 => 22,
                9 => 35,
                13 => 55,
                18 => 59, // FileIdInfo returns FILE_ID_INFORMATION.
                24 => 48,
                _ => 0,
            };
            let query = FileQuery {
                api: FileApi::GetFileInformationByHandleEx,
                class,
                status: if ok == 0 { error } else { 0 },
                capacity: len,
                flags: 0,
            };
            handle_query(file, native, info.cast(), status, query);
        },
    )
}

/// Records the reply `info` of a query of the open `file` by the class `class` of `NtQueryInformationFile`, into a
/// buffer of `query.capacity` bytes, which gave `status`. The position of a handle (14) is state of the process, and no field of
/// a file. Windows refuses a query for the rights of the handle (`STATUS_ACCESS_DENIED`), which the open of the image
/// chose, so that reply holds no field of the file either. FileNameInformation (9), FileNormalizedNameInformation (48),
/// and FileVolumeNameInformation (58) name the file or its volume, so they tell where the path of the open leads.
/// FileBasicInformation (4) and FileNetworkOpenInformation (34) hold the fields of the attribute lookups of a path.
fn handle_query(file: Handle, class: u32, info: *const u8, status: i32, query: FileQuery) {
    if class == 14 || status.cast_unsigned() == ACCESS_DENIED {
        return;
    }
    if matches!(class, 9 | 48 | 58) {
        return leads(file, late());
    }
    let ok = status == 0;
    let call = match (class, query.capacity) {
        (4, 40..) => Some(Call::Basic),
        (34, 56..) => Some(Call::Network),
        (51, 1..) => Some(Call::RemoteDevice),
        (59, 24..) => Some(Call::FileId),
        _ => None,
    };
    handle_metadata(file, call, cover(class, ok), info, ok, query);
}

/// The lookups of a path whose fields move with each field of the reply to a query of an open file by `class`
/// (`NtQueryInformationFile`), which succeeded when `ok` holds. No lookup gives such a reply itself. None for a class
/// that no lookup covers.
///
/// - FileStandardInformation (5) holds the sizes and the kind, which `NtQueryFullAttributesFile` gives, and the count
///   of links, which `GetFileInformationByHandle` gives.
/// - FileEaInformation (7), FileStreamInformation (22), and FileAttributeTagInformation (35) hold the size of the
///   extended attributes, the streams, and the attributes with the tag of a reparse point. `NtQueryAttributesFile`
///   gives the attributes and the change time. Each change of an extended attribute, a stream, or a reparse point
///   moves the change time, which the stat of subrosa takes for each change of an entry (`sys::fs::Metadata`).
/// - FileRemoteProtocolInformation (55) fails for a file of a local volume, and `GetFileInformationByHandle` gives
///   the serial of the volume. Its reply for a remote file holds state of a connection, which no lookup gives.
fn cover(class: u32, ok: bool) -> &'static [Call] {
    match class {
        5 => &[Call::Network, Call::File],
        7 | 22 | 35 => &[Call::Basic],
        55 if !ok => &[Call::File],
        _ => &[],
    }
}

/// Records the reply `info` of a query of the open `file` by its handle, which succeeded when `ok` holds. `call` is
/// the lookup of a path that gives the same fields, when one does. The file takes the name that Windows gives it
/// now ([`located`]), and the validator repeats `call` there. With no such lookup, the tracer makes each lookup of
/// `cover` there ([`covered`]). A pipe, the console, a device, and a path that the trace leaves out are no input: the
/// run, or the process that started it, made the pipe for this execution, and no later run gets its fields again. Each
/// other reply stays unverified.
fn handle_metadata(file: Handle, call: Option<Call>, cover: &[Call], info: *const u8, ok: bool, query: FileQuery) {
    if fileless(file) {
        return;
    }
    let (mut path, mut out) = (Text::new(), Text::new());
    let located = located(file, &mut path);
    match located.then(|| named(b'm', Some(path.as_bytes()), &mut out)) {
        Some(Named::Nothing) => {}
        // SAFETY: the successful query initialized the fields of `call` in the buffer of its caller.
        Some(Named::Path) if ok && call.is_some() => unsafe {
            record::metadata(call, (Validation::Repeat, late()), out.event(), info, 0);
        },
        Some(Named::Path) if covered(cover, &out) => {}
        _ => record::unverified_query(late(), query, if located { path.as_bytes() } else { &[] }),
    }
}

/// Adds the path that Windows names for the open `file` now to `path`, and returns whether it names one. When the open
/// named another path, a link led from there, which is an input too ([`leads`]): the identity in a reply does not tell
/// it to a test, which ignores the identity of a file of its checkout.
fn located(file: Handle, path: &mut Text<PATH>) -> bool {
    let located = queried(file, path);
    let named_so =
        |(name, ..): (&[u8], _, _)| case::strip_prefix(path.as_bytes(), &name[..name.len() - 1]) == Some(b"");
    if located && Reading::of(file).is_some_and(|opened| !opened.name().is_none_or(named_so)) {
        leads(file, late());
    }
    located
}

/// Whether `file` is a pipe or a character device, which is no file of a volume.
fn fileless(file: Handle) -> bool {
    // SAFETY: Windows checks the handle.
    matches!(unsafe { GetFileType(file) }, 2 | 3)
}

/// Gives `take` the path of the open `file`, whose reply a caller got, unless the file is no input. A file with no path
/// leaves the reply unverified. `later` holds for a caller that the process loaded after its start.
fn recorded(file: Handle, later: bool, take: impl FnOnce(&mut Text<PATH>)) {
    if fileless(file) {
        return;
    }
    let (mut path, mut out) = (Text::new(), Text::new());
    match handle_path(file, &mut path).then(|| named(b'm', Some(path.as_bytes()), &mut out)) {
        Some(Named::Nothing) => {}
        Some(Named::Path) => take(&mut out),
        _ => record::unverified(later),
    }
}

/// Records where the path of the open `file` leads, because its caller got the real path, or a field of the file there.
/// An open of a link itself follows only the links of its directory, so its event names that directory. The frame holds
/// three paths, so it stays out of the frame of each other query.
#[inline(never)]
fn leads(file: Handle, later: bool) {
    let itself = Reading::of(file).is_some_and(|opened| matches!(opened.name(), Some((_, Call::Reparse, _))));
    recorded(file, later, |path| {
        let mut real = Text::new();
        if !final_path(file, 0, &mut real) {
            return record::unverified(later);
        }
        for name in [&mut *path, &mut real].into_iter().filter(|_| itself) {
            let end = name.as_bytes().iter().rposition(|&byte| byte == b'/');
            name.truncate(end.map_or(0, |end| end + 1));
        }
        record::told(Call::Real, path, real.as_bytes(), later);
    });
}

/// Records the text of a link that a program reads, or the status of that read. Each other control passes.
unsafe extern "system" fn control(
    file: Handle,
    event: Handle,
    apc: Handle,
    context: Handle,
    status: *mut IoStatus,
    code: u32,
    input: Handle,
    input_len: u32,
    output: Handle,
    output_len: u32,
) -> i32 {
    // SAFETY: forward the original ABI and arguments.
    let call = || unsafe {
        NtFsControlFile(
            file, event, apc, context, status, code, input, input_len, output, output_len,
        )
    };
    if code != GET_REPARSE_POINT {
        return call();
    }
    guarded_call(call, |result| {
        recorded(file, late(), |path| match result.cast_unsigned() {
            // SAFETY: success wrote this many bytes into the buffer of the caller.
            0 => record::told(
                Call::Link,
                path,
                unsafe { core::slice::from_raw_parts(output.cast(), (*status).information) },
                late(),
            ),
            NOT_A_REPARSE_POINT => record::told(Call::Link, path, &[], late()),
            _ => record::reply(
                Call::Link,
                (Validation::Repeat, late()),
                &result.to_le_bytes(),
                path.event(),
            ),
        });
    })
}

/// Makes each lookup of `cover` at `path` now, and records each reply as one that the validator repeats. The frame
/// holds the state at the lookup. A path that changes between the reply of the image and the lookup differs from the
/// frame at the check after the run. Returns `false` with no lookup, and for a lookup that gives no fields. The frame
/// of a lookup stays out of the frame of each other query, which a thread with a small stack makes too.
#[inline(never)]
fn covered(cover: &[Call], path: &Text<PATH>) -> bool {
    !cover.is_empty()
        && cover.iter().all(|&op| {
            let mut fields = [0; 188];
            let len = object(path.as_bytes(), |object| sample(op, object, &mut fields)).unwrap_or(0);
            // A lookup that fails holds its status in four bytes, and no field.
            if len > 4 {
                record::reply(
                    op,
                    (Validation::Repeat, late()),
                    &fields[..usize::from(len)],
                    path.event(),
                );
            }
            len > 4
        })
}

unsafe extern "system" fn query_information(
    file: Handle,
    status: *mut IoStatus,
    info: Handle,
    len: u32,
    class: u32,
) -> i32 {
    // SAFETY: forward the call. A direct NT query has its own class, status, and output length.
    guarded_call(
        || unsafe { NtQueryInformationFile(file, status, info, len, class) },
        |result| {
            if draft::active(file) {
                if class == 14 && result == 0 && !info.is_null() && len == 8 {
                    // SAFETY: the successful position query filled its signed 64-bit offset.
                    draft::offset(file, unsafe { info.cast::<i64>().read_unaligned() });
                } else {
                    draft::reject();
                }
                return;
            }
            // FileNameInformation (9) and FileNormalizedNameInformation (48) give the name alone.
            draft::only_names(file, matches!(class, 9 | 48));
            let fixed = class == 18
                && place(file).is_some_and(|opened| opened.explicit.load(Acquire))
                && len == crate::metadata::nt::ALL_BYTES
                && matches!(result.cast_unsigned(), 0 | 0x8000_0005)
                // SAFETY: each completed status supplies the caller's byte count and the corresponding output.
                && unsafe { crate::metadata::nt::all_fields(info.cast(), result, (*status).information) };
            if result == 0 || fixed {
                document_handle(file);
            }
            let query = FileQuery {
                api: FileApi::NtQueryInformationFile,
                class,
                status: result.cast_unsigned(),
                capacity: len,
                flags: 0,
            };
            if fixed {
                handle_metadata(file, Some(Call::All), &[], info.cast(), true, query);
            } else {
                handle_query(file, class, info.cast(), result, query);
            }
        },
    )
}

unsafe extern "system" fn directory(
    file: Handle,
    event: Handle,
    apc: Handle,
    context: Handle,
    status: *mut IoStatus,
    info: Handle,
    len: u32,
    class: u32,
    single: u8,
    name: *const Unicode,
    restart: u8,
) -> i32 {
    scanning(file, |first| {
        // SAFETY: forward the original ABI and arguments.
        let result = unsafe {
            NtQueryDirectoryFile(
                file, event, apc, context, status, info, len, class, single, name, restart,
            )
        };
        let flags = u32::from(restart != 0) | (u32::from(single != 0) << 1);
        let query = FileQuery {
            api: FileApi::NtQueryDirectoryFile,
            class,
            status: result.cast_unsigned(),
            capacity: len,
            flags,
        };
        // SAFETY: the counted name of the call, or null, stays valid through it, as its buffer and its status block do.
        unsafe { listed(file, query, name, (info.cast(), status), first) };
        result
    })
}

unsafe extern "system" fn directory_ex(
    file: Handle,
    event: Handle,
    apc: Handle,
    context: Handle,
    status: *mut IoStatus,
    info: Handle,
    len: u32,
    class: u32,
    flags: u32,
    name: *const Unicode,
) -> i32 {
    scanning(file, |first| {
        // SAFETY: forward the original ABI and arguments.
        let result =
            unsafe { NtQueryDirectoryFileEx(file, event, apc, context, status, info, len, class, flags, name) };
        let query = FileQuery {
            api: FileApi::NtQueryDirectoryFileEx,
            class,
            status: result.cast_unsigned(),
            capacity: len,
            flags,
        };
        // SAFETY: the counted name of the call, or null, stays valid through it, as its buffer and its status block do.
        unsafe { listed(file, query, name, (info.cast(), status), first) };
        result
    })
}

/// Records a query of the entries of `file`, with the search name `name` of its first call. Names without wildcards
/// inspect individual entries, like stat, and record paths rather than listings. Recording parent listings for
/// component lookups would key every ancestor directory. NTFS accepts a new filter on a restart. A query
/// that ends also gives the digest of the entries that it returned ([`listing`]). `reply` holds the buffer of the query
/// and its status block.
unsafe fn listed(
    file: Handle,
    query: FileQuery,
    name: *const Unicode,
    reply: (*const u8, *const IoStatus),
    first: bool,
) {
    let (result, class) = (query.status.cast_signed(), query.class);
    // Pending, partial, and empty listings all observe entries, also when a search pattern finds no file.
    if !(result >= 0 || matches!(result.cast_unsigned(), 0x8000_0005 | 0x8000_0006 | 0xc000_000f)) {
        listing::forget(file as usize);
        return;
    }
    let Some(guard) = Guard::enter() else {
        listing::forget(file as usize);
        return;
    };
    let mut path = Text::new();
    let mut named = handle_path(file, &mut path);
    let pattern = if first {
        // SAFETY: the caller forwards the counted name of the intercepted call, or null.
        unsafe { unicode(name) }
    } else {
        None
    };
    let exact = pattern.filter(|units| {
        !units.is_empty()
            && !units
                .iter()
                .any(|unit| matches!(unit, 0x22 | 0x2a | 0x3c | 0x3e | 0x3f))
    });
    if let Some(units) = exact {
        named = named && path.push(b"/") && text(&mut path, units);
    }
    let path = named.then(|| path.as_bytes());
    let handle = file as usize;
    // The event of the query comes before the frames of its entries, so a reader knows the listing of each of them.
    let seen = place(file).map(|opened| opened.listed.swap(true, AcqRel));
    if seen != Some(true) {
        match exact {
            None => {
                observed(b'L', path);
                // The digest of the query names the directory as its listing does. No search name selects each entry.
                let mut dir = Text::new();
                if seen.is_some() && first && matches!(self::named(b'L', path, &mut dir), Named::Path) {
                    let name = pattern.filter(|units| !units.is_empty()).unwrap_or(&[0x2a]);
                    listing::begin(handle, dir.as_bytes(), name);
                }
            }
            Some(_) if result == 0x103 => gap(),
            Some(_) => {
                let found = result >= 0 || result.cast_unsigned() == 0x8000_0005;
                observed(if found { b'S' } else { b'A' }, path);
            }
        }
    } else if !first && !name.is_null() && query.flags & !2 != 0 {
        // A named restart can select a different filter. Its returned names belong to the directory.
        observed(b'L', path);
    }
    // Class 12 exposes names alone. Windows also consumes some replies inside a process start.
    let exposed =
        class != 12 && (result >= 0 || query.status == 0x8000_0005) && !guard.starts() && !path.is_some_and(skipped);
    let repeatable = class != 78
        || query.flags & !3 == 0
            && (exact.is_some()
                || name.is_null()
                || pattern.is_some_and(|units| units.is_empty() || units == [u16::from(b'*')]));
    let later = late();
    let mut framed = false;
    listing::reply(handle, query.status, query.flags, later, |digest| {
        if result != 0 || (!exposed && digest.is_none()) || reply.0.is_null() || reply.1.is_null() {
            return false;
        }
        // SAFETY: a successful query initialized its status block.
        let len = unsafe { (*reply.1).information };
        if len > query.capacity as usize {
            return false;
        }
        let mut base = Text::new();
        let named = exposed && repeatable && matches!(self::named(b'm', path, &mut base), Named::Path);
        // SAFETY: the successful call filled the native fields within its reported byte count.
        let (recorded, hashed) = unsafe {
            entries(
                named.then_some(&base),
                exact.is_some(),
                class,
                (reply.0, len),
                digest,
                later,
            )
        };
        framed = recorded;
        hashed
    });
    if exposed && !framed {
        record::unverified_query(later, query, path.unwrap_or_default());
    }
}

/// The entries of listings that the record of the image holds a frame for.
static ENTRIES: AtomicU32 = AtomicU32::new(0);

/// The most entries of listings that one image gives a frame. A frame takes about 150 bytes of the record, and one
/// lookup in the image and in each later check. An image that lists more entries stays unverified.
const LISTING: u32 = 1 << 16;

/// Visits the entries once for both metadata and the listing digest. Each result has its own validity.
/// Class 78 supplies the native page. Other classes require a lookup for each file at its returned name.
///
/// # Safety
///
/// `info` points to `len` readable bytes. The successful native call initialized each header field and counted name.
#[inline(never)]
unsafe fn entries(
    base: Option<&Text<PATH>>,
    exact: bool,
    class: u32,
    (info, len): (*const u8, usize),
    mut digest: Option<&mut listing::Query>,
    later: bool,
) -> (bool, bool) {
    let mut hashing = digest.is_some();
    let mut out = [0; 513];
    let mut add = |header: &[u8], name: &[u8]| {
        let attributes = u32::from_le_bytes([header[56], header[57], header[58], header[59]]);
        digest
            .as_deref_mut()
            .is_some_and(|query| query.add(name, attributes, &mut out))
    };
    if class == 78
        && let Some(base) = base
    {
        let call = if exact { Call::Named64 } else { Call::Directory64 };
        let frame = record::directory_page(call, later, base.event(), len, |page| {
            // SAFETY: the native call initialized the fields and names. The visitor leaves the padding zero.
            unsafe {
                crate::metadata::directory_fields(info, len, |at, fields| {
                    page[at..at + fields.len()].copy_from_slice(fields);
                    if hashing {
                        hashing = add(fields, &fields[80..]);
                    }
                })
            }
        });
        if let Some(valid) = frame {
            return (valid, valid && hashing);
        }
    }
    let name_at = match class {
        1 => 64,
        2 => 68,
        3 => 94,
        37 => 104,
        38 | 78 => 80,
        60 => 88,
        63 => 114,
        _ => return (false, false),
    };
    let mut fields = base.filter(|_| class != 78);
    let mut at = 0;
    while (fields.is_some() || hashing) && len - at >= name_at {
        // SAFETY: all supported classes start with these 64 initialized bytes.
        let entry = unsafe { &*info.add(at).cast::<[u8; 64]>() };
        let word = |at: usize| u32::from_le_bytes([entry[at], entry[at + 1], entry[at + 2], entry[at + 3]]) as usize;
        let (next, size) = (word(0), word(60));
        if size > 510 || !size.is_multiple_of(2) || size > len - at - name_at {
            break;
        }
        // SAFETY: the counted name fits. The slice excludes native padding before and after the name.
        let name = unsafe { core::slice::from_raw_parts(info.add(at + name_at), size) };
        if hashing {
            hashing = add(entry, name);
        }
        fields = fields.filter(|base| {
            (!exact || next == 0) && (entry[56] & 0x10 != 0 || file_entry(base.as_bytes(), exact, entry, name, later))
        });
        if next == 0 {
            return (fields.is_some(), hashing);
        }
        if next < name_at + size || next > len - at {
            break;
        }
        at += next;
    }
    (false, false)
}

/// NTFS keeps a copy of the fields of a file in the directory entry of each of its names. Compare the lookup with the
/// returned fields. A read moves the access time. Two more fields can differ while the file stays the same. A link that
/// another name gains or loses moves the change time, and the entry of a compressed file holds no allocation.
/// `FindFirstFileW` gives a program neither field. The reply holds both from the file, so each change of the file counts.
/// The other fields must agree before the validator can repeat the lookup.
fn file_entry(base: &[u8], exact: bool, entry: &[u8; 64], name: &[u8], later: bool) -> bool {
    let mut target = Text::<PATH>::new();
    if ENTRIES.load(Relaxed) >= LISTING || !target.push(base) {
        return false;
    }
    if !exact {
        let mut units = [0; 255];
        let units = &mut units[..name.len() / 2];
        for (unit, pair) in units.iter_mut().zip(name.as_chunks().0) {
            *unit = u16::from_le_bytes(*pair);
        }
        if !(base.ends_with(b"/") || target.push(b"/")) || !text(&mut target, units) {
            return false;
        }
    }
    let mut looked = [0; 188];
    if object(target.as_bytes(), |object| sample(Call::Network, object, &mut looked)) != Some(52) {
        return false;
    }
    // The creation time, the write time, the size, and the attributes.
    if entry[8..16] != looked[..8]
        || entry[24..32] != looked[16..24]
        || entry[40..48] != looked[40..48]
        || entry[56..60] != looked[48..52]
        || ENTRIES.fetch_add(1, Relaxed) >= LISTING
    {
        return false;
    }
    record::reply(
        Call::Network,
        (Validation::Repeat, later),
        &looked[..52],
        target.event(),
    );
    true
}

/// Forgets a handle that a call is about to close, before Windows can give its number to another file. A socket has an
/// event for its close ([`socket::closing`]).
fn forget(handle: Handle) {
    socket::closing(handle as usize as u64);
    listing::close(handle as usize);
    if let Some(opened) = place(handle) {
        opened.named.store(false, Release);
        opened.listed.store(false, Release);
    }
    forget_private(handle);
}

/// What the hooks know of one handle. Zero bytes are a handle that no hook knows, so an unused entry takes no memory.
struct Opened {
    /// The threads that read `name`, or [`CHANGED`] while one thread changes it. No hook waits, because the end of a
    /// process stops its other threads at each point. A thread that would wait does without the name. This needs an
    /// image that closes a handle while another thread uses it.
    users: AtomicU32,
    /// Whether `name` is the name of the open handle. A close clears it at each time.
    named: AtomicBool,
    /// The open asked for explicit rights. MAXIMUM_ALLOWED can depend on the current access token.
    explicit: AtomicBool,
    /// No child inherits the new handle, and no call listed its directory or duplicated it.
    first: AtomicBool,
    /// A kernel query of the directory and its recording are in progress.
    querying: AtomicBool,
    /// The record holds the listing of the directory. A listing reads its entries in many calls on one handle, and the
    /// first call records the listing.
    listed: AtomicBool,
    /// The close removes the file: the handle has a delete disposition, or FILE_DELETE_ON_CLOSE. Windows removes the
    /// entry at that close, and not in the call that asks for the removal.
    removes: AtomicBool,
    name: UnsafeCell<Name>,
}

/// The original path of a file or directory that a hook opened, with a NUL byte, and how the hook opened it.
struct Name {
    path: Option<Heap<u8>>,
    /// The open stopped at a reparse point.
    reparse: bool,
    /// Another lookup of the path finds the same file ([`ordinary`]).
    ordinary: bool,
}

/// The value of `users` while one thread changes the name.
const CHANGED: u32 = u32::MAX;

// SAFETY: a thread writes `name` only while `users` is [`CHANGED`], and reads it only while `users` counts it.
unsafe impl Sync for Opened {}

/// The entry of each handle, by its number. The numbers are multiples of 4. Windows uses the number of a closed handle
/// again, so the numbers stay near the most handles that were open at one time.
static OPENED: [Opened; 1 << 14] = [const {
    Opened {
        users: AtomicU32::new(0),
        named: AtomicBool::new(false),
        explicit: AtomicBool::new(false),
        first: AtomicBool::new(false),
        querying: AtomicBool::new(false),
        listed: AtomicBool::new(false),
        removes: AtomicBool::new(false),
        name: UnsafeCell::new(Name {
            path: None,
            reparse: false,
            ordinary: false,
        }),
    }
}; 1 << 14];

/// The entry of `handle`. None for a null handle, a pseudohandle, and a handle above the table, which each take their
/// path from Windows.
fn place(handle: Handle) -> Option<&'static Opened> {
    OPENED.get((handle as usize >> 2).checked_sub(1)?)
}

/// One reader of the name of a handle. No open changes the name before the drop.
struct Reading(&'static Opened);

impl Reading {
    fn of(handle: Handle) -> Option<Self> {
        let opened = place(handle)?;
        let read = (opened.users).try_update(Acquire, Relaxed, |users| (users != CHANGED).then(|| users + 1));
        read.is_ok().then_some(Self(opened))
    }

    /// The path of the open with its NUL byte, and the lookup of the path that gives the fields of the file. None after
    /// a close, and for a handle that no hook opened.
    fn name(&self) -> Option<(&[u8], Call, Validation)> {
        // SAFETY: `users` counts this reader.
        let name = self.0.named.load(Acquire).then(|| unsafe { &*self.0.name.get() })?;
        let call = if name.reparse { Call::Reparse } else { Call::File };
        let validation = if name.ordinary {
            Validation::Repeat
        } else {
            Validation::Compare
        };
        Some((name.path.as_deref()?, call, validation))
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.users.fetch_sub(1, Release);
    }
}

/// A closed or shared handle no longer has private access rights or a private directory cursor.
fn forget_private(handle: Handle) {
    if let Some(opened) = place(handle) {
        opened.explicit.store(false, Release);
        opened.first.store(false, Release);
    }
}

/// A directory handle has one cursor. Concurrent calls can enter the kernel in a different order from their hooks.
fn scanning(file: Handle, call: impl FnOnce(bool) -> i32) -> i32 {
    let Some(opened) = place(file) else {
        return call(false);
    };
    if opened.querying.swap(true, AcqRel) {
        record::unverified(true);
        listing::forget(file as usize);
        return call(false);
    }
    let result = call(opened.first.swap(false, AcqRel));
    opened.querying.store(false, Release);
    result
}

/// Keeps the opening path of a file or directory, and how the open gave it (`reparse` and `ordinary` of [`Name`]).
/// A device, such as the directory of pipes, keeps the name that Windows gives it.
fn remember(handle: Handle, path: &[u8], (reparse, ordinary): (bool, bool), private: bool, explicit: bool) {
    let named = path.get(1) == Some(&b':') || path.starts_with(b"//");
    let Some(opened) =
        place(handle).filter(|opened| named && opened.users.compare_exchange(0, CHANGED, Acquire, Relaxed).is_ok())
    else {
        return;
    };
    // A root keeps its separator, as `C:/`.
    let path = path
        .strip_suffix(b"/")
        .filter(|path| !path.ends_with(b":"))
        .unwrap_or(path);
    let kept = Heap::new(path.len() + 1).map(|mut kept| {
        kept[..path.len()].copy_from_slice(path);
        kept
    });
    opened.explicit.store(private && explicit, Release);
    opened.first.store(private, Release);
    opened.named.store(kept.is_some(), Release);
    // SAFETY: this thread alone uses the name (`users`).
    unsafe {
        *opened.name.get() = Name {
            path: kept,
            reparse,
            ordinary,
        };
    }
    opened.users.store(0, Release);
}

/// Adds the path of the open of `handle` to `out` when a hook made the open.
fn recall(handle: Handle, out: &mut Text<PATH>) -> bool {
    Reading::of(handle).is_some_and(|opened| {
        opened
            .name()
            .is_some_and(|(path, ..)| out.push(&path[..path.len() - 1]))
    })
}

unsafe extern "system" fn close(handle: Handle) -> i32 {
    if removing(handle) {
        return removal(handle);
    }
    forget(handle);
    // SAFETY: forward the original ABI and argument.
    draft::closing(handle, || unsafe { NtClose(handle) }, |status| status == 0)
}

/// The open handles whose close removes their file ([`Opened::removes`]).
static REMOVING: AtomicU32 = AtomicU32::new(0);

/// Keeps `handle`, whose close removes its file, so the close samples the directory of the file ([`removal`]). A handle
/// with no entry leaves the removal with no sample, which marks the record ([`record::UNSAMPLED`]).
fn removes(handle: Handle) {
    match place(handle).map(|opened| opened.removes.swap(true, AcqRel)) {
        Some(true) => {}
        Some(false) => {
            REMOVING.fetch_add(1, AcqRel);
        }
        None => record::mark(record::UNSAMPLED),
    }
}

/// Whether the close of `handle` removes its file. The answer takes the handle out of [`REMOVING`].
fn removing(handle: Handle) -> bool {
    let found = place(handle).is_some_and(|opened| opened.removes.swap(false, AcqRel));
    if found {
        REMOVING.fetch_sub(1, AcqRel);
    }
    found
}

/// Ends the record of the image. A handle of [`REMOVING`] that is still open removes its file after the record, with
/// no sample.
fn ended() {
    listing::finish();
    if REMOVING.load(Acquire) != 0 {
        record::mark(record::UNSAMPLED);
    }
    end();
}

/// Closes `handle`, whose close removes its file. The tracer samples the directory of the file before the close and
/// after it. The two samples show that the image removed the entry, as the samples around each other write of an
/// entry do ([`Around`]).
///
/// A file that the tracer cannot name has no sample. A file that is still there after the close has another handle,
/// or its handle took the disposition back, and a later close removes it with no sample. Both mark the record
/// ([`record::UNSAMPLED`]).
///
/// The frame holds two paths and a sample. So it stays out of the frame of each other close, which a thread with a
/// small stack makes too.
#[inline(never)]
fn removal(handle: Handle) -> i32 {
    let (mut opened, mut path) = (Text::<PATH>::new(), Text::<PATH>::new());
    // The sample before the close, or none for a directory that the trace leaves out.
    let before = Guard::enter().and_then(|_guard| {
        let named =
            handle_path(handle, &mut opened) && matches!(named(b'W', Some(opened.as_bytes()), &mut path), Named::Path);
        named.then(|| Around::of(path.as_bytes()))
    });
    forget(handle);
    // SAFETY: forward the original ABI and argument.
    let status = draft::closing(handle, || unsafe { NtClose(handle) }, |status| status == 0);
    let gone = Guard::enter().zip(before).is_some_and(|(_guard, around)| {
        if let Some(around) = around {
            around.after(path.as_bytes());
        }
        let mut found = [0; 188];
        let len = object(path.as_bytes(), |object| sample(Call::Basic, object, &mut found));
        // A lookup that fails holds its status in four bytes.
        let gone =
            len == Some(4) && (found.first_chunk()).is_some_and(|status| looked(i32::from_le_bytes(*status)) == b'A');
        if gone {
            observed(b'A', Some(opened.as_bytes()));
        }
        gone
    });
    if !gone {
        record::mark(record::UNSAMPLED);
    }
    status
}

unsafe extern "system" fn duplicate(
    source_process: Handle,
    source: Handle,
    target_process: Handle,
    target: *mut Handle,
    access: u32,
    attributes: u32,
    options: u32,
) -> i32 {
    // DUPLICATE_CLOSE_SOURCE closes the source handle, also when the call fails.
    if draft::unsupported(source) {
        return 0xc000_0022u32.cast_signed();
    }
    listing::forget(source as usize);
    if options & 1 != 0 {
        forget(source);
        // The close of the source is inside the call, with no sample of a directory.
        if removing(source) {
            record::mark(record::UNSAMPLED);
        }
    } else {
        forget_private(source);
    }
    // SAFETY: forward the original ABI and arguments.
    let status = unsafe {
        NtDuplicateObject(
            source_process,
            source,
            target_process,
            target,
            access,
            attributes,
            options,
        )
    };
    // The second handle names its file by the path of the same open.
    if status == 0
        && !target.is_null()
        && [source_process, target_process]
            .iter()
            .all(|process| process.addr() == usize::MAX)
        && let Some(opened) = Reading::of(source)
        && let Some((path, call, validation)) = opened.name()
    {
        let how = (call == Call::Reparse, validation == Validation::Repeat);
        // SAFETY: a successful call wrote the handle.
        remember(unsafe { *target }, &path[..path.len() - 1], how, false, false);
    }
    status
}

unsafe extern "system" fn set_information(
    file: Handle,
    status: *mut IoStatus,
    info: Handle,
    len: u32,
    class: u32,
) -> i32 {
    if draft::active(file)
        && let Some(_guard) = Guard::enter()
    {
        if class != 14 || len != 8 || info.is_null() {
            draft::reject();
            return 0xc000_0022u32.cast_signed();
        }
        // SAFETY: the caller supplied the 64-bit FilePositionInformation for this synchronous handle.
        draft::offset(file, unsafe { info.cast::<i64>().read_unaligned() });
        // SAFETY: the narrowed native operation receives its exact original arguments.
        return unsafe { NtSetInformationFile(file, status, info, len, class) };
    }
    draft::only_names(file, false);
    let guard = matches!(class, 4 | 10 | 11 | 13 | 19 | 20 | 39 | 40 | 64 | 65 | 72)
        .then(Guard::enter)
        .flatten();
    // Each path that the call writes has its event before the call: the file, and the target of a rename or a link.
    let (mut source, mut target) = (Text::new(), Text::new());
    let named = guard.is_some().then(|| handle_path(file, &mut source));
    let renamed = (guard.is_some() && matches!(class, 10 | 11 | 65 | 72)).then(|| {
        // SAFETY: each read stays in the `len` bytes that the caller gave for `info`, which Windows reads too. The
        // counted name of a rename or hard-link buffer starts at byte 20 on x64, and its count is checked against
        // `len`.
        unsafe {
            let bytes = info.cast::<u8>();
            (len >= 20)
                .then(|| {
                    let count = bytes.add(16).cast::<u32>().read_unaligned();
                    let count = u16::try_from(count)
                        .ok()
                        .filter(|&count| u32::from(count) <= len - 20)?;
                    let name = Unicode {
                        len: count,
                        capacity: count,
                        text: bytes.add(20).cast(),
                    };
                    let object = Object {
                        len: u32::try_from(size_of::<Object>()).ok()?,
                        root: bytes.add(8).cast::<Handle>().read_unaligned(),
                        name: &raw const name,
                        attributes: 0,
                        security: ptr::null_mut(),
                        quality: ptr::null_mut(),
                    };
                    let named = object_path(&raw const object, &mut target);
                    leads_out(&mut target, None, false);
                    Some(named)
                })
                .flatten()
                .unwrap_or(false)
        }
    });
    let paths = [(named, &source), (renamed, &target)];
    let mut intents = paths.map(|(named, path)| named.and_then(|named| writing(named.then(|| path.as_bytes()))));
    // A rename and a hard link change a directory in the call. A removal changes it at the close of the handle.
    let around = intents.each_mut().map(|intent| {
        intent
            .as_mut()
            .filter(|_| matches!(class, 10 | 11 | 65 | 72))
            .and_then(Around::before)
    });
    // A handle needs no right to give its file another name, and the new name can replace a saved file.
    let kept =
        |(named, path): &(Option<bool>, &Text<PATH>)| *named != Some(true) || refuses(path.as_bytes(), 3, REPARSE);
    let result = match ruled() && renamed.is_some() && paths.iter().any(kept) {
        true => ACCESS_DENIED.cast_signed(),
        // SAFETY: forward the original ABI and arguments.
        false => unsafe { NtSetInformationFile(file, status, info, len, class) },
    };
    // A call that Windows refused counts too. Windows can refuse it before it reads the buffer. A path that the trace
    // leaves out has no event before the call, and a refusal of it comes after the call (`V`).
    for ((mut intent, (named, path)), around) in intents.into_iter().zip(paths).zip(around) {
        if result >= 0 && intent.is_some() && matches!(class, 13 | 64) {
            removes(file);
        }
        if let Some((around, intent)) = around.filter(|_| result >= 0).zip(intent.as_mut()) {
            around.after(intent.body());
        }
        match intent {
            Some(intent) => {
                finished(intent, result);
                if result < 0 {
                    unwritten(path.as_bytes(), result);
                }
            }
            None if named == Some(true) && denied(result) => observed(b'V', Some(path.as_bytes())),
            None => {}
        }
    }
    // A rename took the entry away from its first name.
    if result >= 0 && matches!(class, 10 | 65) && named == Some(true) {
        observed(b'A', Some(source.as_bytes()));
    }
    result
}

/// Records the read of the variable `name`. A program of a script that lacks the variable ends here. The script then
/// fails, and subrosa starts it again with the variable.
fn read_variable(name: Option<&[u16]>) {
    let mut out = Text::<PATH>::new();
    if name.is_some_and(|units| text(&mut out, units)) {
        event(if late() { b'e' } else { b'E' }, out.as_bytes());
        if lacks(out.as_bytes()) {
            terminate();
        }
    } else {
        gap();
    }
}

/// Whether the run of a script lacks the variable `name`.
fn lacks(name: &[u8]) -> bool {
    let mut lines = state().lacked.as_bytes().split_inclusive(|&byte| byte == b'\n');
    lines.any(|line| (line.strip_suffix(b"\n")).is_some_and(|line| line.eq_ignore_ascii_case(name)))
}

unsafe extern "system" fn variable_u(env: Handle, name: *const Unicode, value: *mut Unicode) -> i32 {
    if let Some(_guard) = Guard::enter() {
        // SAFETY: the intercepted function requires this counted name.
        read_variable(unsafe { unicode(name) });
    }
    // SAFETY: forward the original ABI and arguments.
    unsafe { RtlQueryEnvironmentVariable_U(env, name, value) }
}

unsafe extern "system" fn variable(
    env: Handle,
    name: *const u16,
    len: usize,
    value: *mut u16,
    capacity: usize,
    returned: *mut usize,
) -> i32 {
    if let Some(_guard) = Guard::enter() {
        let counted = !name.is_null() && len <= PATH;
        // SAFETY: the intercepted function requires these counted UTF-16 units.
        read_variable(counted.then(|| unsafe { core::slice::from_raw_parts(name, len) }));
    }
    // SAFETY: forward the original ABI and arguments.
    unsafe { RtlQueryEnvironmentVariable(env, name, len, value, capacity, returned) }
}

#[repr(C)]
struct Process {
    process: Handle,
    thread: Handle,
    id: u32,
    thread_id: u32,
}

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateProcessW(
        app: *const u16,
        command: *mut u16,
        process_security: Handle,
        thread_security: Handle,
        inherit: i32,
        flags: u32,
        env: Handle,
        dir: *const u16,
        startup: Handle,
        process: *mut Process,
    ) -> i32;
    fn CreateProcessA(
        app: *const u8,
        command: *mut u8,
        process_security: Handle,
        thread_security: Handle,
        inherit: i32,
        flags: u32,
        env: Handle,
        dir: *const u8,
        startup: Handle,
        process: *mut Process,
    ) -> i32;
    fn QueryFullProcessImageNameW(process: Handle, flags: u32, name: *mut u16, size: *mut u32) -> i32;
    fn GetCurrentDirectoryW(size: u32, path: *mut u16) -> u32;
    fn MultiByteToWideChar(page: u32, flags: u32, bytes: *const u8, len: i32, wide: *mut u16, capacity: i32) -> i32;
}

/// The Win32 wrappers finish process setup before injection. A native start outside them leaves a gap.
unsafe extern "system" fn create_native(
    process: *mut Handle,
    thread: *mut Handle,
    process_access: u32,
    thread_access: u32,
    process_object: *const Object,
    thread_object: *const Object,
    process_flags: u32,
    thread_flags: u32,
    parameters: Handle,
    info: Handle,
    attributes: Handle,
) -> i32 {
    // The rule of a rename check needs the tracer in each process.
    if ruled() && Guard::enter().is_some_and(|guard| !guard.starts()) {
        gap();
        return ACCESS_DENIED.cast_signed();
    }
    // SAFETY: forward the original ABI and arguments.
    let result = unsafe {
        NtCreateUserProcess(
            process,
            thread,
            process_access,
            thread_access,
            process_object,
            thread_object,
            process_flags,
            thread_flags,
            parameters,
            info,
            attributes,
        )
    };
    if result >= 0 && ACTIVE.load(Acquire) {
        // SAFETY: the initialized TLS index belongs to this process. Preserve last error.
        unsafe {
            let error = GetLastError();
            if TlsGetValue(state().tls) as usize & 2 == 0 {
                gap();
            }
            SetLastError(error);
        }
    }
    result
}

/// A Win32 process start. Its native start belongs to this wrapper, even while other effects remain visible.
struct Starting(usize);

impl Starting {
    fn enter() -> Option<Self> {
        if !ACTIVE.load(Acquire) {
            return None;
        }
        // SAFETY: the index is live. Bit 2 marks only process creation. Bit 1 still guards recorded effects.
        unsafe {
            let error = GetLastError();
            let old = TlsGetValue(state().tls) as usize;
            if old != 0 {
                SetLastError(error);
                return None;
            }
            let set = TlsSetValue(state().tls, ptr::without_provenance_mut(old | 2));
            SetLastError(error);
            if set == 0 {
                gap();
                return None;
            }
            Some(Self(old))
        }
    }

    /// A child that leaves the job can outlive its observer.
    fn of(flags: u32) -> Option<Self> {
        let starting = Self::enter()?;
        if flags & 0x0100_0000 != 0 {
            gap();
            return None;
        }
        Some(starting)
    }
}

/// The job of a tree lets a process leave it, for the helper of a nested subrosa. The runtime of MSYS and Cygwin asks for
/// this limit, then starts each child outside the job: with no trace, and past the end of the tree. So a program gets the
/// answer that the job of Cargo gives, which has no such limit.
unsafe extern "system" fn query_job(job: Handle, class: i32, info: Handle, size: u32, returned: *mut u32) -> i32 {
    // SAFETY: forward the original ABI and arguments.
    let result = unsafe { QueryInformationJobObject(job, class, info, size, returned) };
    // The basic (2) and the extended (9) limits begin with two times of 8 bytes. The flags of the limits follow.
    if result != 0 && job.is_null() && matches!(class, 2 | 9) {
        // SAFETY: the successful call filled the structure. The flags are 0x800 and 0x1000 (JOB_OBJECT_LIMIT_BREAKAWAY_OK
        // and JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK).
        unsafe { *info.cast::<u32>().add(4) &= !0x1800 };
    }
    result
}

/// The executor owns this thread's next CreateProcess. Library callers use the same protocol as sr.
/// A null prefix ends the call.
///
/// # Safety
///
/// A non-null pointer gives the prefix of the delegated observation for `len` bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn sr_delegate(version: u64, prefix: *const u8, len: usize) {
    if !record::same(version) || !ACTIVE.load(Acquire) {
        return;
    }
    if !prefix.is_null() {
        if state().document.is_some() {
            gap();
        }
        // SAFETY: the caller supplies this live slice.
        record::opened(unsafe { core::slice::from_raw_parts(prefix, len) });
    }
    // SAFETY: `sr` holds the marker only across the synchronous call on this thread.
    if unsafe {
        TlsSetValue(
            state().tls,
            ptr::without_provenance_mut(if prefix.is_null() { 0 } else { 2 }),
        )
    } == 0
    {
        gap();
    }
}

/// Whether the current Cargo view supplies this physical path.
pub(crate) fn serves(path: &[u8]) -> bool {
    record::served_path(state().serve.as_bytes(), path)
}

/// Whether the trace leaves out the path `path` of an event that a nested subrosa gives ([`record::sr_observe`]), which
/// else takes its form outside ([`leads_out`]).
pub(crate) fn skips(path: &mut Text<PATH>, follow: bool) -> bool {
    leads_out(path, None, follow);
    skipped(path.as_bytes())
}

impl Drop for Starting {
    fn drop(&mut self) {
        // SAFETY: this scope owns the previous TLS value on this thread.
        unsafe {
            let error = GetLastError();
            TlsSetValue(state().tls, ptr::without_provenance_mut(self.0));
            SetLastError(error);
        }
    }
}

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn GetProcessHeap() -> Handle;
    fn HeapAlloc(heap: Handle, flags: u32, bytes: usize) -> Handle;
    fn HeapFree(heap: Handle, flags: u32, memory: Handle) -> i32;
}

/// A unit of text. Zero bytes are a valid value.
trait Unit: Copy {}

impl Unit for u8 {}
impl Unit for u16 {}

/// Zeroed units on the process heap. A command line holds up to 32,767 UTF-16 units, too many for the stack of an
/// arbitrary thread. A process start allocates on this heap itself.
struct Heap<T: Unit> {
    at: NonNull<T>,
    len: usize,
}

impl<T: Unit> Heap<T> {
    /// `len` zeroed units, or `None` when the heap has no room.
    fn new(len: usize) -> Option<Self> {
        let bytes = len.checked_mul(size_of::<T>())?.max(1);
        // SAFETY: HEAP_ZERO_MEMORY zeroes the block, and its alignment of 16 suits each unit.
        let at = unsafe { HeapAlloc(GetProcessHeap(), 8, bytes) }.cast::<T>();
        NonNull::new(at).map(|at| Self { at, len })
    }

    fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }
}

impl<T: Unit> Deref for Heap<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        // SAFETY: the block holds at least `len` initialized units until drop.
        unsafe { core::slice::from_raw_parts(self.at.as_ptr(), self.len) }
    }
}

impl<T: Unit> DerefMut for Heap<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: this value owns the block, which holds at least `len` initialized units.
        unsafe { core::slice::from_raw_parts_mut(self.at.as_ptr(), self.len) }
    }
}

impl<T: Unit> Drop for Heap<T> {
    fn drop(&mut self) {
        // SAFETY: the block came from HeapAlloc on this heap, and nothing borrows it now.
        unsafe { HeapFree(GetProcessHeap(), 0, self.at.as_ptr().cast()) };
    }
}

/// The units of a NUL-terminated UTF-16 string of fewer than `limit` units. A null pointer is an empty string.
unsafe fn wide<'a>(value: *const u16, limit: usize) -> Option<&'a [u16]> {
    if value.is_null() {
        return Some(&[]);
    }
    for len in 0..limit {
        // SAFETY: the intercepted call requires a NUL-terminated string. Stop at its terminator.
        if unsafe { *value.add(len) } == 0 {
            // SAFETY: each of these units precedes that terminator.
            return Some(unsafe { core::slice::from_raw_parts(value, len) });
        }
    }
    None
}

/// The UTF-16 units of a NUL-terminated ANSI string, on the process heap. A null pointer is an empty string.
unsafe fn ansi(value: *const u8) -> Option<Heap<u16>> {
    if value.is_null() {
        return Heap::new(0);
    }
    // SAFETY: the intercepted ANSI function requires a NUL-terminated string. A null buffer asks for its length.
    let len = unsafe { MultiByteToWideChar(0, 8, value, -1, ptr::null_mut(), 0) };
    let mut units = Heap::new(usize::try_from(len).ok().filter(|&len| len > 0)?)?;
    // SAFETY: the buffer holds `len` units, the terminator too.
    if unsafe { MultiByteToWideChar(0, 8, value, -1, units.as_mut_ptr(), len) } != len {
        return None;
    }
    units.truncate(units.len() - 1);
    Some(units)
}

/// The most UTF-16 units of a command line, with its NUL.
const COMMAND: usize = 32768;

/// A copy of the command line `units` as WTF-8 ([`wtf8`]), on the process heap.
fn command_text(units: &[u16]) -> Option<Heap<u8>> {
    let mut out = Heap::new(units.len().checked_mul(3)?)?;
    let len = wtf8(units, &mut out)?;
    out.truncate(len);
    Some(out)
}

/// Records a process start, and starts the tracer in the new process. `command` copies the command line as WTF-8.
/// `dir` holds working-directory units, or none to inherit this process's directory.
unsafe fn created(process: *const Process, flags: u32, command: Option<&[u8]>, dir: Option<&[u16]>) {
    let Some(_guard) = Guard::enter() else {
        return;
    };
    // SAFETY: a successful CreateProcess fills this structure, which its caller still owns.
    let process = unsafe { &*process };
    let mut token: Text<TOKEN> = Text::new();
    let mut units = [0; PATH];
    let mut size = u32::try_from(PATH).unwrap_or(0);
    let mut program = Text::new();
    // SAFETY: the new process handle is live, and `size` gives the buffer's capacity.
    let named = unsafe { QueryFullProcessImageNameW(process.process, 0, units.as_mut_ptr(), &raw mut size) } != 0
        && path(&mut program, &units[..size as usize]);
    let mut directory = Text::new();
    let placed = dir.is_some_and(|dir| match dir {
        [] => current(&mut directory),
        dir => path(&mut directory, dir),
    });
    // No process writes into the memory of subrosa: subrosa loads this library itself, with the token that its ID
    // and creation time give. Defender quarantines a fresh subrosa that a traced process enters.
    let own = named
        && !state().own.as_bytes().is_empty()
        && case::strip_prefix(program.as_bytes(), state().own.as_bytes()).is_some_and(<[u8]>::is_empty);
    let tokened = match own {
        true => Token::of(process.process).is_some_and(|own| token.push(own.as_bytes())),
        false => token.push(state().token.as_bytes()) && token.push(b".") && token.number(CHILD.fetch_add(1, Relaxed)),
    };
    if !tokened || own && state().document.is_some() {
        // A nested subrosa selects its own trace configuration.
        gap();
    }
    if let (true, true, Some(command)) = (named, placed, command) {
        let first = if let Some(quoted) = command.strip_prefix(b"\"") {
            quoted.split(|&byte| byte == b'"').next().unwrap_or_default()
        } else {
            command
                .split(|byte| byte.is_ascii_whitespace())
                .next()
                .unwrap_or_default()
        };
        if !first.is_empty() && !first.iter().any(|byte| matches!(byte, b'/' | b'\\' | b':')) {
            let suffix: &[u8] = if first.contains(&b'.') { b"" } else { b".exe" };
            if first.len() + suffix.len() < PATH {
                push([b"Q", first, suffix, b"\0"]);
            } else {
                gap();
            }
        }
        // Windows supplies a command line, not an argv array. Preserve it as one field. A missing child is impure.
        push([
            b"P",
            token.event(),
            directory.event(),
            program.event(),
            b"1\0",
            command,
            b"\0",
        ]);
    } else {
        gap();
    }
    if !own {
        let len = state().library.iter().position(|&unit| unit == 0).unwrap_or(PATH - 1);
        let mut version = Text::<21>::new();
        version.number(record::VERSION.load(Relaxed));
        // The compiler must report reads and writes in the store. Its parent excludes the store.
        let programs = &state().programs;
        let mut skip = state().skip.event();
        if record::OWN.load(Relaxed)
            && compiler_dir(program.as_bytes()).is_some()
            && let Some(at) = programs.as_bytes().windows(2).position(|pair| pair == b"\n\n")
        {
            skip = &programs.event()[at + 2..];
        }
        let settings: [&[u8]; inject::FIELDS] = [
            state().prefix.event(),
            skip,
            state().source.event(),
            state().serve.event(),
            token.event(),
            state().own.event(),
            state().entropy.event(),
            state().keep.event(),
            state().lacked.event(),
            version.event(),
            programs.event(),
        ];
        let injected = Injection::new(
            process.process,
            process.thread,
            &state().library[..=len],
            &settings,
            state().document.as_ref(),
            None,
        )
        .and_then(|mut injection| {
            while injection.poll(100)?.is_some() {}
            Ok(())
        });
        if injected.is_err() {
            gap();
            // No rule holds in a program that the tracer cannot enter, so a rename check ends it before it runs.
            if ruled() {
                // SAFETY: the successful CreateProcess returned this handle, and its first thread is suspended.
                unsafe { TerminateProcess(process.process, 1) };
            }
        }
    }
    if flags & 4 == 0 {
        // SAFETY: the successful CreateProcess returned its suspended first thread. Preserve the caller's suspension.
        if unsafe { ResumeThread(process.thread) } == u32::MAX {
            gap();
        }
    }
}

/// The directory of the Microsoft compiler, including its last slash. A bare program name has an empty directory.
fn compiler_dir(program: &[u8]) -> Option<&[u8]> {
    let at = program.iter().rposition(|&b| b == b'/').map_or(0, |at| at + 1);
    let (dir, name) = program.split_at(at);
    name.eq_ignore_ascii_case(b"cl.exe").then_some(dir)
}

/// Send a direct MSVC object compile to the running Subrosa executable. Keep the original command line intact.
/// A missing application path, a long command or an unrecognized invocation keeps the ordinary launch.
fn compile(app: &[u16], line: &[u16], command: &[u8]) -> Option<(Heap<u16>, Heap<u16>)> {
    if record::OWN.load(Relaxed) || state().programs.as_bytes().is_empty() || state().own.as_bytes().is_empty() {
        return None;
    }
    let mut program = Text::new();
    if !path(&mut program, app) || program.as_bytes().get(1..3) != Some(b":/") {
        return None;
    }
    compiler_dir(program.as_bytes())?;
    if !command
        .split(u8::is_ascii_whitespace)
        .any(|word| matches!(word, b"/c" | b"-c"))
    {
        return None;
    }
    let sr = core::str::from_utf8(state().own.as_bytes()).ok()?;
    let mut image = Heap::new(sr.len() + 1)?;
    for (slot, unit) in image.iter_mut().zip(sr.encode_utf16()) {
        *slot = if unit == u16::from(b'/') {
            u16::from(b'\\')
        } else {
            unit
        };
    }
    let head = "sr --sr-program \""
        .encode_utf16()
        .chain(app.iter().copied())
        .chain("\" ".encode_utf16());
    let len = head.clone().count().checked_add(line.len() + 1)?;
    if len > COMMAND {
        return None;
    }
    let mut args = Heap::new(len)?;
    for (slot, unit) in args.iter_mut().zip(head.chain(line.iter().copied())) {
        *slot = unit;
    }
    Some((image, args))
}

unsafe extern "system" fn create_process_w(
    app: *const u16,
    command: *mut u16,
    process_security: Handle,
    thread_security: Handle,
    inherit: i32,
    flags: u32,
    env: Handle,
    dir: *const u16,
    startup: Handle,
    process: *mut Process,
) -> i32 {
    let starting = Starting::of(flags);
    // SAFETY: the original ABI requires the command line through the call. Copy it before CreateProcess can change it.
    let line = starting.as_ref().and_then(|_| unsafe { wide(command, COMMAND) });
    let saved = line.and_then(command_text);
    let mut route = saved.as_deref().and_then(|text| {
        // SAFETY: CreateProcessW requires a terminated application name when it supplies one.
        compile(unsafe { wide(app, PATH) }?, line?, text)
    });
    let (app, command) = match &mut route {
        Some((image, args)) => (image.as_ptr(), args.as_mut_ptr()),
        None => (app, command),
    };
    let suspended = if starting.is_some() { flags | 4 } else { flags };
    // SAFETY: the selected buffers stay live through the call. The remaining arguments retain their original ABI.
    let result = unsafe {
        CreateProcessW(
            app,
            command,
            process_security,
            thread_security,
            inherit,
            suspended,
            env,
            dir,
            startup,
            process,
        )
    };
    if result != 0 && starting.is_some() {
        // SAFETY: a successful start fills `process` and leaves its first thread suspended. Its caller still owns `dir`.
        unsafe { created(process, flags, saved.as_deref(), wide(dir, PATH)) };
    }
    result
}

unsafe extern "system" fn create_process_a(
    app: *const u8,
    command: *mut u8,
    process_security: Handle,
    thread_security: Handle,
    inherit: i32,
    flags: u32,
    env: Handle,
    dir: *const u8,
    startup: Handle,
    process: *mut Process,
) -> i32 {
    let starting = Starting::of(flags);
    let (saved, directory) = match starting {
        // SAFETY: the original ABI requires these ANSI strings through the call.
        Some(_) => unsafe { (ansi(command).and_then(|units| command_text(&units)), ansi(dir)) },
        None => (None, None),
    };
    let suspended = if starting.is_some() { flags | 4 } else { flags };
    // SAFETY: preserve each argument except the temporary suspension, which `created` restores.
    let result = unsafe {
        CreateProcessA(
            app,
            command,
            process_security,
            thread_security,
            inherit,
            suspended,
            env,
            dir,
            startup,
            process,
        )
    };
    if result != 0 && starting.is_some() {
        // SAFETY: a successful start fills `process` and leaves its first thread suspended.
        unsafe { created(process, flags, saved.as_deref(), directory.as_deref()) };
    }
    result
}

/// The real imported addresses and their replacements. Forwarded Win32 exports compare by their resolved addresses.
fn hooks() -> [(usize, usize); 43] {
    [
        (NtCreateFile as *const () as usize, create_file as *const () as usize),
        (NtOpenFile as *const () as usize, open_file as *const () as usize),
        (
            GetFileInformationByHandle as *const () as usize,
            file_information as *const () as usize,
        ),
        (
            GetFileInformationByHandleEx as *const () as usize,
            file_information_ex as *const () as usize,
        ),
        (
            NtQueryInformationFile as *const () as usize,
            query_information as *const () as usize,
        ),
        (
            NtQueryAttributesFile as *const () as usize,
            query_attributes as *const () as usize,
        ),
        (
            NtQueryFullAttributesFile as *const () as usize,
            query_full_attributes as *const () as usize,
        ),
        (
            NtQueryDirectoryFile as *const () as usize,
            directory as *const () as usize,
        ),
        (
            NtQueryDirectoryFileEx as *const () as usize,
            directory_ex as *const () as usize,
        ),
        (
            NtSetInformationFile as *const () as usize,
            set_information as *const () as usize,
        ),
        (NtFsControlFile as *const () as usize, control as *const () as usize),
        (NtClose as *const () as usize, close as *const () as usize),
        (NtDuplicateObject as *const () as usize, duplicate as *const () as usize),
        (
            RtlQueryEnvironmentVariable_U as *const () as usize,
            variable_u as *const () as usize,
        ),
        (
            RtlQueryEnvironmentVariable as *const () as usize,
            variable as *const () as usize,
        ),
        (
            NtCreateUserProcess as *const () as usize,
            create_native as *const () as usize,
        ),
        (
            TerminateProcess as *const () as usize,
            terminate_process as *const () as usize,
        ),
        (
            QueryInformationJobObject as *const () as usize,
            query_job as *const () as usize,
        ),
        (
            CreateProcessW as *const () as usize,
            create_process_w as *const () as usize,
        ),
        (
            CreateProcessA as *const () as usize,
            create_process_a as *const () as usize,
        ),
        (
            GetProcAddress as *const () as usize,
            procedure::<false> as *const () as usize,
        ),
        (
            LdrGetProcedureAddress as *const () as usize,
            procedure_native::<false> as *const () as usize,
        ),
        (
            LdrGetProcedureAddressEx as *const () as usize,
            procedure_ex::<false> as *const () as usize,
        ),
        (
            LdrGetProcedureAddressForCaller as *const () as usize,
            procedure_caller::<false> as *const () as usize,
        ),
        (getaddrinfo as *const () as usize, address_a as *const () as usize),
        (GetAddrInfoW as *const () as usize, address_w as *const () as usize),
        (socket as *const () as usize, socket_new as *const () as usize),
        (WSASocketW as *const () as usize, socket_w as *const () as usize),
        (WSASocketA as *const () as usize, socket_a as *const () as usize),
        (connect as *const () as usize, connect_hook as *const () as usize),
        (WSAConnect as *const () as usize, connect_wsa as *const () as usize),
        (listen as *const () as usize, listen_hook as *const () as usize),
        (accept as *const () as usize, accept_hook as *const () as usize),
        (WSAAccept as *const () as usize, accept_wsa as *const () as usize),
        (sendto as *const () as usize, send_to as *const () as usize),
        (WSASendTo as *const () as usize, send_to_wsa as *const () as usize),
        (closesocket as *const () as usize, close_socket as *const () as usize),
        (
            GetSystemTimeAsFileTime as *const () as usize,
            system_time_file as *const () as usize,
        ),
        (
            GetSystemTimePreciseAsFileTime as *const () as usize,
            system_time_precise as *const () as usize,
        ),
        (GetSystemTime as *const () as usize, system_time as *const () as usize),
        (GetLocalTime as *const () as usize, local_time as *const () as usize),
        (
            NtQuerySystemTime as *const () as usize,
            query_system_time as *const () as usize,
        ),
        (
            RtlGetSystemTimePrecise as *const () as usize,
            system_time_native as *const () as usize,
        ),
    ]
}

// The realtime clock. Each hook sets the flag of the clock in the record before its call, and
// writes no event, so a loop of reads adds no byte to the record. `Instant` reads `QueryPerformanceCounter`, which
// gets no hook.

unsafe extern "system" fn system_time_file(time: *mut u64) {
    record::mark(record::CLOCK);
    // SAFETY: forward the original ABI and arguments.
    unsafe { GetSystemTimeAsFileTime(time) }
}

unsafe extern "system" fn system_time_precise(time: *mut u64) {
    record::mark(record::CLOCK);
    // SAFETY: forward the original ABI and arguments.
    unsafe { GetSystemTimePreciseAsFileTime(time) }
}

// Where the image runs. A process can take the path of its worktree with no read of a file: from its working directory,
// from the full or final path of a name or of a handle, or from its whole environment. The import slots of an image that
// the process loaded after its start, as rustc loads a proc macro, take the hooks of `LATER`, which set `LOADED`. A
// library of the system takes the hooks of the start (`system_image`). rustc asks for its directory and its environment
// itself. subrosa binds a compile to its workspace only when a proc macro asks.

/// Code asked where the image runs. It came with an image that the process loaded after its start when `LATER` holds.
fn asked<const LATER: bool>() {
    if LATER {
        record::mark(record::LOADED);
    }
}

/// `CreateProcessW` of an image that loaded later. The program gets the directory of the image, and its environment with
/// no call for it.
unsafe extern "system" fn late_process_w(
    app: *const u16,
    command: *mut u16,
    process_security: Handle,
    thread_security: Handle,
    inherit: i32,
    flags: u32,
    env: Handle,
    dir: *const u16,
    startup: Handle,
    process: *mut Process,
) -> i32 {
    asked::<true>();
    // SAFETY: forward the original ABI and arguments.
    unsafe {
        create_process_w(
            app,
            command,
            process_security,
            thread_security,
            inherit,
            flags,
            env,
            dir,
            startup,
            process,
        )
    }
}

/// As [`late_process_w`], for `CreateProcessA`.
unsafe extern "system" fn late_process_a(
    app: *const u8,
    command: *mut u8,
    process_security: Handle,
    thread_security: Handle,
    inherit: i32,
    flags: u32,
    env: Handle,
    dir: *const u8,
    startup: Handle,
    process: *mut Process,
) -> i32 {
    asked::<true>();
    // SAFETY: forward the original ABI and arguments.
    unsafe {
        create_process_a(
            app,
            command,
            process_security,
            thread_security,
            inherit,
            flags,
            env,
            dir,
            startup,
            process,
        )
    }
}

unsafe extern "system" fn directory_w<const LATER: bool>(size: u32, path: *mut u16) -> u32 {
    asked::<LATER>();
    // SAFETY: forward the original ABI and arguments.
    unsafe { GetCurrentDirectoryW(size, path) }
}

unsafe extern "system" fn directory_a<const LATER: bool>(size: u32, path: *mut u8) -> u32 {
    asked::<LATER>();
    // SAFETY: forward the original ABI and arguments.
    unsafe { GetCurrentDirectoryA(size, path) }
}

unsafe extern "system" fn full_path_w<const LATER: bool>(
    name: *const u16,
    capacity: u32,
    path: *mut u16,
    part: *mut *mut u16,
) -> u32 {
    asked::<LATER>();
    // SAFETY: forward the original ABI and arguments.
    unsafe { GetFullPathNameW(name, capacity, path, part) }
}

unsafe extern "system" fn full_path_a<const LATER: bool>(
    name: *const u8,
    capacity: u32,
    path: *mut u8,
    part: *mut *mut u8,
) -> u32 {
    asked::<LATER>();
    // SAFETY: forward the original ABI and arguments.
    unsafe { GetFullPathNameA(name, capacity, path, part) }
}

unsafe extern "system" fn final_path_w<const LATER: bool>(
    file: Handle,
    path: *mut u16,
    capacity: u32,
    flags: u32,
) -> u32 {
    asked::<LATER>();
    draft::unsupported(file);
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { GetFinalPathNameByHandleW(file, path, capacity, flags) },
        |len| told_path::<LATER>(file, len, capacity),
    )
}

unsafe extern "system" fn final_path_a<const LATER: bool>(
    file: Handle,
    path: *mut u8,
    capacity: u32,
    flags: u32,
) -> u32 {
    asked::<LATER>();
    draft::unsupported(file);
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { GetFinalPathNameByHandleA(file, path, capacity, flags) },
        |len| told_path::<LATER>(file, len, capacity),
    )
}

/// The caller got the final path of `file` in `len` units, unless the call failed or needs a larger buffer.
fn told_path<const LATER: bool>(file: Handle, len: u32, capacity: u32) {
    if (1..capacity).contains(&len) {
        leads(file, LATER);
    }
}

/// As [`asked`], for each variable of the environment.
fn variables<const LATER: bool>() {
    record::mark(record::ENVIRON);
    if LATER {
        record::listed();
    }
}

unsafe extern "system" fn environment_w<const LATER: bool>() -> *mut u16 {
    variables::<LATER>();
    // SAFETY: the function has no precondition.
    unsafe { GetEnvironmentStringsW() }
}

unsafe extern "system" fn environment_a<const LATER: bool>() -> *mut u8 {
    variables::<LATER>();
    // SAFETY: the function has no precondition.
    unsafe { GetEnvironmentStrings() }
}

/// Windows can answer an ANSI query inside its own libraries. A directory entry can also return a short name.
/// Compressed size reports allocated bytes. The validator cannot reproduce these replies.
macro_rules! unverified {
    ($($name:ident => $target:ident($($argument:ident: $type:ty),*) -> $result:ty;)*) => {$(
        unsafe extern "system" fn $name<const LATER: bool>($($argument: $type),*) -> $result {
            record::unverified(LATER);
            // SAFETY: forward the original ABI and arguments. Recording the flag uses only atomics.
            unsafe { $target($($argument),*) }
        }
    )*};
}

unverified! {
    find_first_ex_a => FindFirstFileExA(name: *const u8, level: i32, data: Handle, search: i32, filter: Handle, flags: u32) -> Handle;
    find_first_a => FindFirstFileA(name: *const u8, data: Handle) -> Handle;
    find_next_a => FindNextFileA(find: Handle, data: Handle) -> i32;
    attributes_a => GetFileAttributesA(name: *const u8) -> u32;
    attributes_ex_a => GetFileAttributesExA(name: *const u8, level: i32, info: Handle) -> i32;
    compressed_w => GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
    compressed_a => GetCompressedFileSizeA(name: *const u8, high: *mut u32) -> u32;
}

/// The queries whose interpretation depends on the caller. Each pair holds the hook for initial and later images.
fn places() -> [(usize, [usize; 2]); 15] {
    macro_rules! place {
        ($original:ident, $hook:ident) => {
            (
                $original as *const () as usize,
                [
                    $hook::<false> as *const () as usize,
                    $hook::<true> as *const () as usize,
                ],
            )
        };
    }
    [
        place!(FindFirstFileExA, find_first_ex_a),
        place!(FindFirstFileA, find_first_a),
        place!(FindNextFileA, find_next_a),
        place!(GetFileAttributesA, attributes_a),
        place!(GetFileAttributesExA, attributes_ex_a),
        place!(GetCompressedFileSizeW, compressed_w),
        place!(GetCompressedFileSizeA, compressed_a),
        place!(GetCurrentDirectoryW, directory_w),
        place!(GetCurrentDirectoryA, directory_a),
        place!(GetFullPathNameW, full_path_w),
        place!(GetFullPathNameA, full_path_a),
        place!(GetFinalPathNameByHandleW, final_path_w),
        place!(GetFinalPathNameByHandleA, final_path_a),
        place!(GetEnvironmentStringsW, environment_w),
        place!(GetEnvironmentStrings, environment_a),
    ]
}

// The metadata of later code. An image that the process loaded after its start, as rustc loads a proc macro, gets a hook
// of `lates` in each import slot of a query of metadata or of a variable. The hook runs the query with `LATE` on its
// thread, and the hooks of the native calls mark each reply of the query (`late`). This holds also when a library of the
// system makes the native call, as `FindFirstFileExW` does.
//
// rustc stats each path itself, and a compile keys only the kind of its replies. A proc macro gets each field of its
// replies, and its compile keys them. The same rule applies to a lookup by export address.

/// The bit of the slot of a thread while it runs a query of an image that the process loaded after its start.
const LATE: usize = 4;

/// Whether the thread runs a query of an image that the process loaded after its start ([`LATE`]).
fn late() -> bool {
    // SAFETY: initialization allocated this TLS index. Keep the error that TlsGetValue can replace.
    unsafe {
        let error = GetLastError();
        let late = TlsGetValue(state().tls) as usize & LATE != 0;
        SetLastError(error);
        late
    }
}

/// Runs `call`, a query of an image that the process loaded after its start, with [`LATE`] on the thread. The caller
/// gets the error of the call.
fn as_late<R>(call: impl FnOnce() -> R) -> R {
    if !ACTIVE.load(Acquire) {
        return call();
    }
    // SAFETY: initialization allocated this TLS index. Keep the error of the caller for the call.
    let old = unsafe {
        let error = GetLastError();
        let old = TlsGetValue(state().tls) as usize;
        if TlsSetValue(state().tls, ptr::without_provenance_mut(old | LATE)) == 0 {
            gap();
        }
        SetLastError(error);
        old
    };
    let result = call();
    // SAFETY: as above. Keep the error of the call for the caller.
    unsafe {
        let error = GetLastError();
        TlsSetValue(state().tls, ptr::without_provenance_mut(old));
        SetLastError(error);
    }
    result
}

/// Each hook `$name` of [`lates`], which runs `$target` with its arguments ([`as_late`]).
macro_rules! late {
    ($($name:ident => $target:ident($($argument:ident: $type:ty),*) -> $result:ty;)*) => {$(
        unsafe extern "system" fn $name($($argument: $type),*) -> $result {
            // SAFETY: forward the original ABI and arguments.
            as_late(|| unsafe { $target($($argument),*) })
        }
    )*};
}

late! {
    late_file_information => file_information(file: Handle, info: Handle) -> i32;
    late_file_information_ex => file_information_ex(file: Handle, class: u32, info: Handle, len: u32) -> i32;
    late_query_information => query_information(
        file: Handle, status: *mut IoStatus, info: Handle, len: u32, class: u32
    ) -> i32;
    late_query_attributes => query_attributes(object: *const Object, info: Handle) -> i32;
    late_query_full_attributes => query_full_attributes(object: *const Object, info: Handle) -> i32;
    late_directory => directory(
        file: Handle, event: Handle, apc: Handle, context: Handle, status: *mut IoStatus, info: Handle, len: u32,
        class: u32, single: u8, name: *const Unicode, restart: u8
    ) -> i32;
    late_directory_ex => directory_ex(
        file: Handle, event: Handle, apc: Handle, context: Handle, status: *mut IoStatus, info: Handle, len: u32,
        class: u32, flags: u32, name: *const Unicode
    ) -> i32;
    late_find_first_ex => FindFirstFileExW(
        name: *const u16, level: i32, data: Handle, search: i32, filter: Handle, flags: u32
    ) -> Handle;
    late_find_first => FindFirstFileW(name: *const u16, data: Handle) -> Handle;
    late_find_next => FindNextFileW(find: Handle, data: Handle) -> i32;
    late_size => GetFileSizeEx(file: Handle, size: *mut i64) -> i32;
    late_attributes => GetFileAttributesW(name: *const u16) -> u32;
    late_attributes_ex => GetFileAttributesExW(name: *const u16, level: i32, info: Handle) -> i32;
    late_times => GetFileTime(file: Handle, created: *mut u64, accessed: *mut u64, written: *mut u64) -> i32;
    late_control => control(
        file: Handle, event: Handle, apc: Handle, context: Handle, status: *mut IoStatus, code: u32, input: Handle,
        input_len: u32, output: Handle, output_len: u32
    ) -> i32;
    late_device => DeviceIoControl(
        device: Handle, code: u32, input: Handle, input_len: u32, output: Handle, output_len: u32, returned: *mut u32,
        overlapped: Handle
    ) -> i32;
    late_variable_w => GetEnvironmentVariableW(name: *const u16, value: *mut u16, size: u32) -> u32;
    late_variable_a => GetEnvironmentVariableA(name: *const u8, value: *mut u8, size: u32) -> u32;
}

/// Each function that gives native metadata or a variable to its caller, or that starts a program, with its hook for the
/// import slot of an image that the process loaded after its start.
fn lates() -> [(usize, usize); 24] {
    macro_rules! slot {
        ($original:ident, $hook:ident) => {
            ($original as *const () as usize, $hook as *const () as usize)
        };
    }
    [
        (
            GetProcAddress as *const () as usize,
            procedure::<true> as *const () as usize,
        ),
        (
            LdrGetProcedureAddress as *const () as usize,
            procedure_native::<true> as *const () as usize,
        ),
        (
            LdrGetProcedureAddressEx as *const () as usize,
            procedure_ex::<true> as *const () as usize,
        ),
        (
            LdrGetProcedureAddressForCaller as *const () as usize,
            procedure_caller::<true> as *const () as usize,
        ),
        slot!(GetFileInformationByHandle, late_file_information),
        slot!(GetFileInformationByHandleEx, late_file_information_ex),
        slot!(NtQueryInformationFile, late_query_information),
        slot!(NtQueryAttributesFile, late_query_attributes),
        slot!(NtQueryFullAttributesFile, late_query_full_attributes),
        slot!(NtQueryDirectoryFile, late_directory),
        slot!(NtQueryDirectoryFileEx, late_directory_ex),
        slot!(FindFirstFileExW, late_find_first_ex),
        slot!(FindFirstFileW, late_find_first),
        slot!(FindNextFileW, late_find_next),
        slot!(GetFileSizeEx, late_size),
        slot!(GetFileAttributesW, late_attributes),
        slot!(GetFileAttributesExW, late_attributes_ex),
        slot!(GetFileTime, late_times),
        slot!(NtFsControlFile, late_control),
        slot!(DeviceIoControl, late_device),
        slot!(GetEnvironmentVariableW, late_variable_w),
        slot!(GetEnvironmentVariableA, late_variable_a),
        slot!(CreateProcessW, late_process_w),
        slot!(CreateProcessA, late_process_a),
    ]
}

/// Whether the library that an import descriptor names, `name`, is a library of the system or of the C runtime, whose
/// code reads no worktree path for a caller with no call that a hook of its image sees. An image that loads later and
/// imports another library, as a proc macro with `-C prefer-dynamic` imports the standard library of rustc, can reach
/// such a call through code of the start, whose hooks set no `LOADED`.
fn system(name: &[u8]) -> bool {
    const LIBRARIES: [&[u8]; 18] = [
        b"kernel32.dll",
        b"kernelbase.dll",
        b"ntdll.dll",
        b"ucrtbase.dll",
        b"vcruntime140.dll",
        b"vcruntime140_1.dll",
        b"msvcp140.dll",
        b"advapi32.dll",
        b"bcrypt.dll",
        b"bcryptprimitives.dll",
        b"ws2_32.dll",
        b"userenv.dll",
        b"secur32.dll",
        b"synchronization.dll",
        b"ole32.dll",
        b"oleaut32.dll",
        b"dbghelp.dll",
        b"psapi.dll",
    ];
    let lower = |prefix: &[u8]| name.len() >= prefix.len() && name[..prefix.len()].eq_ignore_ascii_case(prefix);
    lower(b"api-ms-win-") || lower(b"ext-ms-win-") || LIBRARIES.iter().any(|library| name.eq_ignore_ascii_case(library))
}

unsafe extern "system" fn system_time(time: Handle) {
    record::mark(record::CLOCK);
    // SAFETY: forward the original ABI and arguments.
    unsafe { GetSystemTime(time) }
}

unsafe extern "system" fn local_time(time: Handle) {
    record::mark(record::CLOCK);
    // SAFETY: forward the original ABI and arguments.
    unsafe { GetLocalTime(time) }
}

unsafe extern "system" fn query_system_time(time: *mut i64) -> i32 {
    record::mark(record::CLOCK);
    // SAFETY: forward the original ABI and arguments.
    unsafe { NtQuerySystemTime(time) }
}

unsafe extern "system" fn system_time_native() -> i64 {
    record::mark(record::CLOCK);
    // SAFETY: the function has no precondition.
    unsafe { RtlGetSystemTimePrecise() }
}

// System entropy. The tracer imports none of these functions, so a process that does not use
// one maps no more libraries. Each address comes from the library that exports it, once the process has that library:
// from its exports when it loads (`keep_random`), or from the import slot of a module that names it (`named`).

/// A function of system entropy: the libraries whose imports name it, its name, and the original of its hook.
struct Random {
    libraries: &'static [&'static [u8]],
    name: &'static [u8],
    original: AtomicUsize,
}

/// `ProcessPrng`, which std calls for each request, also for the seeds of each `HashMap`, then `BCryptGenRandom`, and
/// `SystemFunction036` (`RtlGenRandom`), which `rand_s` of the C runtime calls. advapi32 forwards it to cryptbase.
static RANDOM: [Random; 3] = [
    Random {
        libraries: &[b"bcryptprimitives.dll"],
        name: b"ProcessPrng",
        original: AtomicUsize::new(0),
    },
    Random {
        libraries: &[b"bcrypt.dll"],
        name: b"BCryptGenRandom",
        original: AtomicUsize::new(0),
    },
    Random {
        libraries: &[b"cryptbase.dll", b"advapi32.dll"],
        name: b"SystemFunction036",
        original: AtomicUsize::new(0),
    },
];

/// The hook of each function of [`RANDOM`], in its order.
fn randoms() -> [usize; 3] {
    [
        process_prng as *const () as usize,
        generate_random as *const () as usize,
        generate_random_rtl as *const () as usize,
    ]
}

/// The original of the function `at` of [`RANDOM`], of the type `F`. A hook runs only after a patch found it.
///
/// # Safety
///
/// `F` is the type of the function `at`.
unsafe fn original<F: Copy>(at: usize) -> F {
    let address = RANDOM[at].original.load(Acquire);
    assert!(address != 0, "a hook of entropy runs after its patch");
    // SAFETY: the caller gives the type, and a function pointer has the size of `usize`.
    unsafe { core::mem::transmute_copy::<usize, F>(&address) }
}

/// The host gave the `len` bytes at `data` for a request of system entropy. A test run writes the bytes of the stream of
/// its image over them (`entropy.rs`), so each error and each count stays that of the host. Else the record marks the
/// request.
fn given(data: *mut u8, len: usize) {
    if len == 0 {
        return;
    }
    let stream = ACTIVE.load(Acquire).then(|| state().stream.as_ref()).flatten();
    // The first bytes of the stream make the seed an input of the run, as a read of the variable of its key.
    static DRAWN: AtomicBool = AtomicBool::new(false);
    // SAFETY: the host wrote `len` bytes at `data`, which its caller owns and no other reference holds.
    if !entropy::serve(stream, unsafe { core::slice::from_raw_parts_mut(data.cast(), len) }) {
        record::mark(record::ENTROPY);
    } else if !DRAWN.swap(true, Relaxed) {
        event(b'E', b"SUBROSA_TRACE_ENTROPY");
    }
}

unsafe extern "system" fn process_prng(data: *mut u8, len: usize) -> i32 {
    // SAFETY: the type is that of `ProcessPrng`. Forward the original ABI and arguments.
    let done = unsafe { original::<unsafe extern "system" fn(*mut u8, usize) -> i32>(0)(data, len) };
    if done != 0 {
        given(data, len);
    }
    done
}

unsafe extern "system" fn generate_random(algorithm: Handle, data: *mut u8, len: u32, flags: u32) -> i32 {
    // SAFETY: the type is that of `BCryptGenRandom`. Forward the original ABI and arguments.
    let status = unsafe {
        original::<unsafe extern "system" fn(Handle, *mut u8, u32, u32) -> i32>(1)(algorithm, data, len, flags)
    };
    // A status of success is not negative.
    if status >= 0 {
        given(data, len as usize);
    }
    status
}

unsafe extern "system" fn generate_random_rtl(data: *mut u8, len: u32) -> u8 {
    // SAFETY: the type is that of `SystemFunction036`. Forward the original ABI and arguments.
    let done = unsafe { original::<unsafe extern "system" fn(*mut u8, u32) -> u8>(2)(data, len) };
    if done != 0 {
        given(data, len as usize);
    }
    done
}

/// Keeps the address of each function of [`RANDOM`] that the library `name` at `image` exports, from its table of
/// exports. A forwarded export stays to the library that it names.
fn keep_random(name: &[u16], image: Image) {
    let named = |library: &[u8]| {
        name.len() == library.len()
            && (name.iter().zip(library))
                .all(|(&unit, byte)| u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(byte)))
    };
    for random in &RANDOM {
        if random.libraries.iter().any(|library| named(library))
            && let Some(address) = image.export(random.name)
        {
            random.original.store(address, Release);
        }
    }
}

/// An image that the loader validated: its first byte and its bytes.
#[derive(Clone, Copy)]
struct Image {
    base: *mut u8,
    size: usize,
}

impl Image {
    /// # Safety
    ///
    /// `base` maps the `size` bytes of an image that the loader validated, which stay mapped while the image is in use.
    unsafe fn new(base: *mut u8, size: usize) -> Self {
        Self { base, size }
    }

    /// The 32 bits at `at`, or `None` past the end.
    fn word(self, at: usize) -> Option<u32> {
        if at.checked_add(4)? > self.size {
            return None;
        }
        // SAFETY: the image holds the field (`Image::new`), which can be unaligned.
        Some(unsafe { ptr::read_unaligned(self.base.add(at).cast::<u32>()) })
    }

    /// The `len` bytes at `at`, when a NUL byte follows them.
    fn text(&self, at: usize, len: usize) -> Option<&[u8]> {
        if at.checked_add(len)? >= self.size {
            return None;
        }
        // SAFETY: the image holds the bytes (`Image::new`), as the check above bounds them.
        let bytes = unsafe { core::slice::from_raw_parts(self.base.add(at), len + 1) };
        (bytes[len] == 0).then(|| &bytes[..len])
    }

    /// The address of the export `name`, or `None` for no such export or a forwarded one.
    fn export(self, name: &[u8]) -> Option<usize> {
        let read = |at: usize| self.word(at).map(|value| value as usize);
        let pe = read(0x3c)?;
        // IMAGE_OPTIONAL_HEADER64: the export directory is the first data directory, at byte 112.
        let (directory, len) = (read(pe + 24 + 112)?, read(pe + 24 + 116)?);
        let (count, functions, names, ordinals) = (
            read(directory + 24)?,
            read(directory + 28)?,
            read(directory + 32)?,
            read(directory + 36)?,
        );
        let at =
            (0..count).find(|&at| read(names + 4 * at).and_then(|text| self.text(text, name.len())) == Some(name))?;
        let ordinal = read(ordinals + 2 * at)? & 0xffff;
        let function = read(functions + 4 * ordinal)?;
        // An export whose address lies in the export directory names another library.
        (function != 0 && !(directory..directory + len).contains(&function)).then(|| self.base as usize + function)
    }
}

/// LLVM tools, rust-lld too, end their own process with TerminateProcess, which skips DLL detach. That end first ends
/// each other thread, as ExitProcess does, so no event comes after it. Then the record ends as at detach. A process
/// that ends through NtTerminateProcess, or a crash, still leaves its record incomplete.
unsafe extern "system" fn terminate_process(process: Handle, code: u32) -> i32 {
    // SAFETY: Windows checks the handle, and the pseudo handle of this process names it too.
    if unsafe { GetProcessId(process) == GetCurrentProcessId() } && ACTIVE.swap(false, Acquire) {
        // SAFETY: a null process handle ends each thread of this process but the caller.
        unsafe { NtTerminateProcess(ptr::null_mut(), code) };
        ended();
    }
    // SAFETY: forward the original ABI and arguments.
    unsafe { TerminateProcess(process, code) }
}

/// The error of a connect of a socket that does not wait: it began to connect.
const WOULD_BLOCK: u32 = 10035;
/// The socket that no socket call gives.
const INVALID: usize = usize::MAX;

/// Runs a native call with its internal effects outside the record. An open of AFD
/// inside `WSASocketW` makes no socket event of its own. Then `record` writes the events of the call, with the error that
/// the call left, which its caller then gets. With no trace, or inside another hook, `record` does not run.
fn guarded_call<R: Copy>(call: impl FnOnce() -> R, record: impl FnOnce(R)) -> R {
    let guard = Guard::enter();
    let result = call();
    if let Some(mut guard) = guard {
        // SAFETY: `GetLastError` has no precondition.
        guard.0 = unsafe { GetLastError() };
        record(result);
    }
    result
}

/// The time of the monotonic clock of the host (`QueryPerformanceCounter`), in its ticks, which each process of the host
/// reads alike.
pub(crate) fn now() -> u64 {
    let mut time = 0i64;
    // SAFETY: the call writes one count. It never fails on Windows XP and later.
    unsafe { QueryPerformanceCounter(&raw mut time) };
    time.cast_unsigned()
}

/// The address that `call` (`getsockname` or `getpeername`) gives for the socket `socket`, into `out`. Gives its bytes,
/// or 0 when the call fails.
fn name_of(
    socket: usize,
    call: unsafe extern "system" fn(usize, *mut u8, *mut i32) -> i32,
    out: &mut [u8; ADDRESS],
) -> i32 {
    let given = i32::try_from(out.len()).unwrap_or(0);
    let mut len = given;
    // SAFETY: `out` holds `len` bytes, which the call writes.
    match unsafe { call(socket, out.as_mut_ptr(), &raw mut len) } {
        0 => len.min(given),
        _ => 0,
    }
}

/// Writes the event `tag` (`J` or `T`) of the socket `socket` of the internet ([`socket::joined`]), with `remote`, the
/// address of a connect and its bytes, or with none the address of the peer.
fn joined(tag: u8, socket: usize, remote: Option<(*const u8, i32)>) -> bool {
    let remote = remote.map(|(address, len)| match usize::try_from(len) {
        // SAFETY: the caller of the hooked call gives `len` bytes at `address`, which stay for the hook.
        Ok(len) if !address.is_null() => unsafe { core::slice::from_raw_parts(address, len.min(ADDRESS)) },
        _ => &[],
    });
    socket::joined(tag, socket as u64, remote, |peer, out| {
        usize::try_from(name_of(socket, if peer { getpeername } else { getsockname }, out)).unwrap_or(0)
    })
}

/// The socket `socket` of the family `family`, the type `kind`, and the protocol `protocol` that a call made: the event
/// `I` of a socket of TCP or of UDP ([`socket::transport`]), whose close gets the event `B` ([`socket::track`]). Each
/// other socket, also one of Unix, and a socket of the internet past the bound of the sockets whose close has an event,
/// is the event `N`: it can reach past the tree.
fn made((family, kind, protocol): (i32, i32, i32), socket: usize) {
    if socket == INVALID {
        return;
    }
    match u16::try_from(family) {
        Ok(AF_INET | AF_INET6) if socket::transport(kind, protocol) && socket::track(socket as u64) => {
            push([b"I", &(socket as u64).to_le_bytes()]);
        }
        _ => event(b'N', b"socket"),
    }
}

/// The connect of the socket `socket` to the address `address` of `len` bytes, which gave `result`: the event `J` of a
/// socket of the internet that connected, or began to. Each other connect is the event `N`: a failed connect depends on
/// what holds the address.
fn connected(socket: usize, address: *const u8, len: i32, result: i32) {
    // SAFETY: `GetLastError` has no precondition.
    let started = result == 0 || unsafe { GetLastError() } == WOULD_BLOCK;
    if !(started && joined(b'J', socket, Some((address, len)))) {
        event(b'N', b"inet");
    }
}

/// The socket `socket` that an accept gave: the event `T` of a socket of the internet, and else the event `N`.
fn accepted(socket: usize) {
    if socket != INVALID && !joined(b'T', socket, None) {
        event(b'N', b"socket");
    }
}

/// A send to the address `address` of `len` bytes: the event `N`. A send of a connected socket names no address, and its
/// peer has the events of its connect.
fn sent_to(address: *const u8, len: i32) {
    if !address.is_null() && len > 0 {
        event(b'N', b"inet");
    }
}

unsafe extern "system" fn socket_new(family: i32, kind: i32, protocol: i32) -> usize {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { socket(family, kind, protocol) },
        |made_socket| made((family, kind, protocol), made_socket),
    )
}

unsafe extern "system" fn socket_w(
    family: i32,
    kind: i32,
    protocol: i32,
    info: Handle,
    group: u32,
    flags: u32,
) -> usize {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { WSASocketW(family, kind, protocol, info, group, flags) },
        |made_socket| made((family, kind, protocol), made_socket),
    )
}

unsafe extern "system" fn socket_a(
    family: i32,
    kind: i32,
    protocol: i32,
    info: Handle,
    group: u32,
    flags: u32,
) -> usize {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { WSASocketA(family, kind, protocol, info, group, flags) },
        |made_socket| made((family, kind, protocol), made_socket),
    )
}

unsafe extern "system" fn connect_hook(socket: usize, address: *const u8, len: i32) -> i32 {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { connect(socket, address, len) },
        |result| connected(socket, address, len, result),
    )
}

unsafe extern "system" fn connect_wsa(
    socket: usize,
    address: *const u8,
    len: i32,
    caller: Handle,
    callee: Handle,
    quality: Handle,
    group: Handle,
) -> i32 {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { WSAConnect(socket, address, len, caller, callee, quality, group) },
        |result| connected(socket, address, len, result),
    )
}

/// `listen`: the event `Y` of a socket of the internet. A listener exchanges no data: each socket that it accepts has
/// its own events.
unsafe extern "system" fn listen_hook(socket: usize, backlog: i32) -> i32 {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { listen(socket, backlog) },
        |result| {
            if result == 0 && socket::tracked(socket as u64) {
                push([b"Y", &(socket as u64).to_le_bytes()]);
            }
        },
    )
}

unsafe extern "system" fn accept_hook(socket: usize, address: *mut u8, len: *mut i32) -> usize {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { accept(socket, address, len) },
        accepted,
    )
}

unsafe extern "system" fn accept_wsa(
    socket: usize,
    address: *mut u8,
    len: *mut i32,
    condition: Handle,
    data: usize,
) -> usize {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { WSAAccept(socket, address, len, condition, data) },
        accepted,
    )
}

unsafe extern "system" fn send_to(
    socket: usize,
    buffer: *const u8,
    len: i32,
    flags: i32,
    address: *const u8,
    address_len: i32,
) -> i32 {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe { sendto(socket, buffer, len, flags, address, address_len) },
        |_| sent_to(address, address_len),
    )
}

unsafe extern "system" fn send_to_wsa(
    socket: usize,
    buffers: Handle,
    count: u32,
    sent: *mut u32,
    flags: u32,
    address: *const u8,
    address_len: i32,
    overlapped: Handle,
    routine: Handle,
) -> i32 {
    guarded_call(
        // SAFETY: forward the original ABI and arguments.
        || unsafe {
            WSASendTo(
                socket,
                buffers,
                count,
                sent,
                flags,
                address,
                address_len,
                overlapped,
                routine,
            )
        },
        |_| sent_to(address, address_len),
    )
}

/// `closesocket`: the event `B` of a socket of the internet before the call ([`socket::closing`]).
unsafe extern "system" fn close_socket(socket: usize) -> i32 {
    socket::closing(socket as u64);
    // SAFETY: forward the original ABI and argument. No hook call follows, so the Winsock error stays intact.
    unsafe { closesocket(socket) }
}

unsafe extern "system" fn address_a(node: *const u8, service: *const u8, hints: Handle, result: *mut Handle) -> i32 {
    if let Some(_guard) = Guard::enter() {
        let mut out = Text::<PATH>::new();
        // SAFETY: the original function requires a terminated node name, or null.
        if unsafe { ansi(node) }.is_some_and(|units| text(&mut out, &units)) {
            event(b'N', out.as_bytes());
        } else {
            gap();
        }
    }
    // SAFETY: forward the original ABI and arguments.
    unsafe { getaddrinfo(node, service, hints, result) }
}

unsafe extern "system" fn address_w(node: *const u16, service: *const u16, hints: Handle, result: *mut Handle) -> i32 {
    if let Some(_guard) = Guard::enter() {
        let mut out = Text::<PATH>::new();
        // SAFETY: the original function requires a terminated node name, or null.
        if unsafe { wide(node, PATH) }.is_some_and(|units| text(&mut out, units)) {
            event(b'N', out.as_bytes());
        } else {
            gap();
        }
    }
    // SAFETY: forward the original ABI and arguments.
    unsafe { GetAddrInfoW(node, service, hints, result) }
}

/// Maps an exported function just as an import slot of its caller would. An inner loader call can already have
/// returned the initial hook when the outer caller needs the hook of a later image.
fn replacement<const LATER: bool>(address: usize) -> usize {
    if address == 0 {
        return 0;
    }
    let hooks = hooks();
    let queries = places();
    let mut original = address;
    if LATER {
        original = hooks
            .iter()
            .copied()
            .chain(queries.iter().map(|&(api, hooks)| (api, hooks[0])))
            .find_map(|(api, hook)| (hook == address).then_some(api))
            .unwrap_or(address);
        if let Some((_, hook)) = lates().into_iter().find(|&(api, _)| api == original) {
            return hook;
        }
    }
    let queries = queries.into_iter().map(|(api, hooks)| (api, hooks[usize::from(LATER)]));
    let randoms = RANDOM
        .iter()
        .zip(randoms())
        .map(|(random, hook)| (random.original.load(Acquire), hook));
    hooks
        .into_iter()
        .chain(queries)
        .chain(draft::hooks())
        .chain(randoms)
        .find_map(|(api, hook)| (original == api).then_some(hook))
        .unwrap_or(address)
}

unsafe extern "system" fn procedure<const LATER: bool>(module: Handle, name: *const u8) -> Handle {
    // SAFETY: forward the caller's module and export name or ordinal.
    let address = unsafe { GetProcAddress(module, name) };
    ptr::with_exposed_provenance_mut(replacement::<LATER>(address as usize))
}

unsafe fn resolved<const LATER: bool>(status: i32, address: *mut Handle) {
    if status >= 0 {
        // SAFETY: success fills this caller-owned pointer with an export address.
        unsafe { *address = ptr::with_exposed_provenance_mut(replacement::<LATER>(*address as usize)) };
    }
}

unsafe extern "system" fn procedure_native<const LATER: bool>(
    module: Handle,
    name: Handle,
    ordinal: u32,
    address: *mut Handle,
) -> i32 {
    // SAFETY: forward the original ABI and arguments.
    let result = unsafe { LdrGetProcedureAddress(module, name, ordinal, address) };
    // SAFETY: success fills the output pointer.
    unsafe { resolved::<LATER>(result, address) };
    result
}

unsafe extern "system" fn procedure_ex<const LATER: bool>(
    module: Handle,
    name: Handle,
    ordinal: u32,
    address: *mut Handle,
    flags: u32,
) -> i32 {
    // SAFETY: forward the original ABI and arguments.
    let result = unsafe { LdrGetProcedureAddressEx(module, name, ordinal, address, flags) };
    // SAFETY: success fills the output pointer.
    unsafe { resolved::<LATER>(result, address) };
    result
}

unsafe extern "system" fn procedure_caller<const LATER: bool>(
    module: Handle,
    name: Handle,
    ordinal: u32,
    address: *mut Handle,
    flags: u32,
    caller: Handle,
) -> i32 {
    // SAFETY: forward the original ABI and arguments.
    let result = unsafe { LdrGetProcedureAddressForCaller(module, name, ordinal, address, flags, caller) };
    // SAFETY: success fills the output pointer.
    unsafe { resolved::<LATER>(result, address) };
    result
}

/// Patches each new image before its initializer. No allocation or module walk runs here, and the one Win32 call gives the
/// working directory ([`loaded_image`]). A library of the system ([`system_image`]) takes the hooks of the start.
unsafe extern "system" fn loaded(reason: u32, data: *const Loaded, _context: Handle) {
    if reason != 1 {
        return;
    }
    // SAFETY: the loader supplies this live image and keeps it mapped until the callback returns.
    let data = unsafe { &*data };
    // SAFETY: the notification carries a live counted name.
    if let Some(name) = unsafe { unicode(data.base_name) } {
        // SAFETY: as above, the loader keeps the image mapped.
        keep_random(name, unsafe { Image::new(data.base, data.size as usize) });
    }
    let mut out = Text::new();
    // SAFETY: the notification carries a live counted path.
    let named = unsafe { unicode(data.full_name) }.is_some_and(|units| path(&mut out, units));
    let later = !(named && (system_image(out.as_bytes()) || compiler_pass(out.as_bytes())));
    // SAFETY: the loader owns the image. The patch uses only ntdll's leaf memory-protection system call.
    match unsafe { patch_image(data.base, data.size as usize, later) } {
        Some(true) if named => event(b'j', out.as_bytes()),
        Some(true) => record::mark(record::UNATTRIBUTED),
        Some(false) => {}
        None => gap(),
    }
    // A full event buffer uses only NtWriteFile.
    loaded_image(named.then(|| out.as_bytes()));
}

/// MSVC loads its front end, database support, back end and disassembler on demand. Their imports belong to the compiler.
/// `loaded_image` still records each pass as an input. A plugin or a pass from another directory keeps the late hooks.
fn compiler_pass(path: &[u8]) -> bool {
    if state().programs.as_bytes().is_empty() {
        return false;
    }
    let Some(dir) = compiler_dir(state().program.as_bytes()).filter(|dir| !dir.is_empty()) else {
        return false;
    };
    let passes: &[&[u8]] = &[b"c1.dll", b"c1xx.dll", b"c2.dll", b"mspdbcore.dll", b"msvcdis140.dll"];
    case::strip_prefix(path, dir).is_some_and(|name| passes.iter().any(|pass| name.eq_ignore_ascii_case(pass)))
}

/// Whether the library at `path` is one of the system: it lies below the directory of Windows, or it is the setup
/// configuration of Visual Studio. Such a library makes its calls for its caller, as kernel32 does, also when the
/// process loads it after its start. Its own start can ask where the process runs, which no proc macro learns.
///
/// rustc looks for the MSVC linker in each compile that links. COM then loads the setup configuration from the data of
/// the Visual Studio installer. That library imports shell32 and shlwapi, which [`system`] leaves out. As a later
/// image, it would make the compile key each field of each metadata reply of rustc. A proc
/// macro has the name of its crate, which holds no `.`. So no proc macro has the name of that library.
fn system_image(path: &[u8]) -> bool {
    let windows = state().windows.as_bytes();
    let setup = (path.rsplit(|&byte| byte == b'/').next())
        .is_some_and(|name| name.eq_ignore_ascii_case(b"Microsoft.VisualStudio.Setup.Configuration.Native.dll"));
    setup || !windows.is_empty() && case::strip_prefix(path, windows).is_some_and(|rest| rest.first() == Some(&b'/'))
}

/// The layout of MODULEENTRY32W on the native host.
#[repr(C)]
struct ModuleEntry {
    size: u32,
    id: u32,
    process: u32,
    global_uses: u32,
    process_uses: u32,
    base: *mut u8,
    bytes: u32,
    module: Handle,
    name: [u16; 256],
    path: [u16; 260],
}

/// A snapshot of the native modules of one process.
struct Modules {
    snapshot: Owned,
    first: bool,
}

impl Modules {
    fn new() -> Result<Self, u32> {
        // A module load can invalidate a snapshot while Windows creates it.
        for _ in 0..8 {
            // SAFETY: TH32CS_SNAPMODULE takes a process id, including zero for this process.
            let handle = unsafe { CreateToolhelp32Snapshot(8, 0) };
            if handle as isize != -1 {
                return Ok(Self {
                    snapshot: Owned(handle),
                    first: true,
                });
            }
            // SAFETY: this thread made the failed call.
            let error = unsafe { GetLastError() };
            if error != 24 {
                return Err(error);
            }
        }
        Err(24)
    }

    fn next(&mut self) -> Result<Option<ModuleEntry>, u32> {
        // SAFETY: zero is valid for each field. The API fills them after it reads `size`.
        let mut entry: ModuleEntry = unsafe { core::mem::zeroed() };
        entry.size = u32::try_from(size_of::<ModuleEntry>()).map_err(|_| 87u32)?;
        // SAFETY: the snapshot is live and `entry` has the required size.
        let found = unsafe {
            if core::mem::replace(&mut self.first, false) {
                Module32FirstW(self.snapshot.0, &raw mut entry)
            } else {
                Module32NextW(self.snapshot.0, &raw mut entry)
            }
        };
        if found != 0 {
            return Ok(Some(entry));
        }
        // SAFETY: this thread made the call.
        match unsafe { GetLastError() } {
            18 => Ok(None),
            error => Err(error),
        }
    }
}

/// Replaces import pointers in loaded images. Windows validates these PE images before it loads them.
fn patch() -> Option<()> {
    let mut cookie = ptr::null_mut();
    // SAFETY: keep the module list and each image live until the walk ends. No callback runs under this lock.
    if unsafe { LdrLockLoaderLock(0, ptr::null_mut(), &raw mut cookie) } < 0 {
        return None;
    }
    let patched = (|| {
        let mut modules = Modules::new().ok()?;
        while let Some(module) = modules.next().ok()? {
            if module.base.cast::<c_void>() == state().module {
                continue;
            }
            let mut units = [0; PATH];
            // SAFETY: the loader lock keeps the module live. The buffer holds PATH units.
            let len =
                unsafe { GetModuleFileNameW(module.base.cast(), units.as_mut_ptr(), u32::try_from(PATH).unwrap_or(0)) }
                    as usize;
            let mut out = Text::new();
            let named = len > 0 && len < PATH && path(&mut out, &units[..len]);
            leads_out(&mut out, None, true);
            loaded_image(named.then(|| out.as_bytes()));
            let name = module
                .name
                .iter()
                .position(|&unit| unit == 0)
                .map_or(&module.name[..], |end| &module.name[..end]);
            // SAFETY: the loader lock keeps this validated image alive through the walk.
            keep_random(name, unsafe { Image::new(module.base, module.bytes as usize) });
            // SAFETY: the loader lock keeps this validated image alive through the walk.
            unsafe { patch_image(module.base, module.bytes as usize, false) }?;
        }
        Some(())
    })();
    // SAFETY: this thread releases exactly the lock that it acquired above, also when the walk fails.
    if unsafe { LdrUnlockLoaderLock(0, cookie) } < 0 {
        return None;
    }
    patched
}

/// Replaces the import pointers of the image at `base`. An image that the process loaded after its start (`later`) takes
/// the hooks of [`places`] that set `LOADED`, and those of [`lates`]. A library of the system takes those of the start
/// ([`loaded`]).
/// Returns whether a later image imports a library outside the system. The reader checks its path against the compiler backend.
unsafe fn patch_image(base: *mut u8, size: usize, later: bool) -> Option<bool> {
    // SAFETY: the caller pins a loader-validated image.
    let image = unsafe { Image::new(base, size) };
    let read = |at: usize| image.word(at);
    if read(0)? & 0xffff != 0x5a4d {
        return None;
    }
    let pe = read(0x3c)? as usize;
    if read(pe)? != 0x4550 || read(pe + 24)? & 0xffff != 0x20b {
        return None;
    }
    if read(pe + 24 + 108)? < 2 {
        return Some(false);
    }
    // IMAGE_OPTIONAL_HEADER64: the import directory is the second data directory, at byte 120.
    let mut descriptor = read(pe + 24 + 120)? as usize;
    if descriptor == 0 {
        return Some(false);
    }
    let (hooks, reader, randoms) = (hooks(), draft::hooks(), randoms());
    // An import slot of a later image takes the hook of `lates` before each other hook of its function.
    let lates = lates().map(|(original, hook)| (original, if later { hook } else { 0 }));
    let places = places().map(|(original, hooks)| (original, hooks[usize::from(later)]));
    // The import slots of one image lie together, so a patch changes the protection of each page once.
    let mut outside = false;
    let mut writable: Option<Writable> = None;
    loop {
        let mut at = read(descriptor + 16)? as usize;
        if at == 0 {
            break;
        }
        let (first, lookup, library) = (at, read(descriptor)? as usize, read(descriptor + 12)? as usize);
        // The name of the library ends with a NUL byte within its first `PATH` bytes.
        let named = (0..PATH).find_map(|len| image.text(library, len));
        outside |= later && !named.is_some_and(system);
        // Each function of entropy that the library of this descriptor exports, whose address no image gave yet.
        let wanted = RANDOM.each_ref().map(|random| {
            random.original.load(Acquire) == 0
                && (random.libraries.iter()).any(|name| {
                    image
                        .text(library, name.len())
                        .is_some_and(|text| text.eq_ignore_ascii_case(name))
                })
        });
        loop {
            if at.checked_add(size_of::<usize>())? > size {
                return None;
            }
            // GNU ld can put a slot on 4 bytes, as in the runtime of MSYS2. x64 reads and writes it with one instruction.
            // SAFETY: the checked slot belongs to the pinned image, which holds each import slot in readable memory.
            #[expect(clippy::cast_ptr_alignment, reason = "each access of the slot is unaligned")]
            let slot = unsafe { base.add(at) }.cast::<usize>();
            // SAFETY: as above.
            let current = unsafe { slot.read_unaligned() };
            if current == 0 {
                break;
            }
            // Unbound imports hold image offsets or flagged ordinals. They cannot prove coverage before initialization.
            if current <= size || current & (1usize << 63) != 0 {
                return None;
            }
            // A slot of a function of entropy whose library loaded after this image gets its address from its name.
            if lookup != 0 && wanted.contains(&true) {
                let entry = lookup + (at - first);
                let name = (read(entry + 4)? & 1 << 31 == 0).then_some(read(entry)? as usize + 2);
                for (random, _) in (RANDOM.iter().zip(wanted)).filter(|(_, wanted)| *wanted) {
                    // The loader lock holds each patch, so no other thread writes the address meanwhile.
                    if name.and_then(|name| image.text(name, random.name.len())) == Some(random.name) {
                        random.original.store(current, Release);
                    }
                }
            }
            let mut found = (lates.iter().copied().filter(|&(_, hook)| hook != 0))
                .chain(hooks.iter().copied())
                .chain(places.iter().copied())
                .chain(reader.clone())
                .chain(
                    RANDOM
                        .iter()
                        .zip(randoms)
                        .map(|(random, hook)| (random.original.load(Acquire), hook)),
                );
            if let Some((_, hook)) = found.find(|(original, _)| *original == current) {
                if !writable.as_ref().is_some_and(|page| page.holds(slot.cast())) {
                    // The pages of two slots can overlap, so the earlier ones get their protection back first.
                    drop(writable.take());
                    writable = Some(Writable::new(slot.cast())?);
                }
                // SAFETY: the page of the slot is writable now.
                unsafe { slot.write_unaligned(hook) };
            }
            at += size_of::<usize>();
        }
        descriptor = descriptor.checked_add(20)?;
    }
    Some(outside)
}

/// An import page that a patch made writable. Its drop gives the page its earlier protection back.
struct Writable {
    address: Handle,
    old: u32,
}

impl Writable {
    /// Makes each page of the import slot `address` writable.
    fn new(address: Handle) -> Option<Self> {
        let (mut start, mut bytes, mut old) = (address, size_of::<usize>(), 0);
        // NtProtectVirtualMemory rounds these in/out arguments to whole pages.
        // SAFETY: the slot lies in a live image. Change only its page protection, never executable bytes.
        let changed =
            unsafe { NtProtectVirtualMemory(-1isize as Handle, &raw mut start, &raw mut bytes, 4, &raw mut old) };
        (changed >= 0).then_some(Self { address, old })
    }

    /// Whether the first and the last byte of the slot `address` lie on the page of 4 KiB of this one.
    fn holds(&self, address: Handle) -> bool {
        ([0, size_of::<usize>() - 1].iter()).all(|byte| (address as usize + byte) >> 12 == self.address as usize >> 12)
    }
}

impl Drop for Writable {
    fn drop(&mut self) {
        let (mut start, mut bytes, mut ignored) = (self.address, size_of::<usize>(), 0);
        // SAFETY: restore the protection returned for this same page.
        if unsafe {
            NtProtectVirtualMemory(
                -1isize as Handle,
                &raw mut start,
                &raw mut bytes,
                self.old,
                &raw mut ignored,
            )
        } < 0
        {
            gap();
        }
    }
}

/// Copies one field from the injector's settings. Its allocation contains each terminated field of these bounds.
unsafe fn field<const N: usize>(source: &mut *const u8) -> Option<Text<N>> {
    let mut out = Text::new();
    for _ in 0..N {
        // SAFETY: the injector supplies the complete terminated field. No read follows its terminator.
        let byte = unsafe { **source };
        // SAFETY: the next byte is either in this field or the next field of the settings.
        *source = unsafe { source.add(1) };
        if byte == 0 {
            return Some(out);
        }
        if !out.push(&[byte]) {
            return None;
        }
    }
    None
}

/// Runs outside the loader lock. Its result confirms initialization to the injector. subrosa also calls it in its own
/// process, which no process enters.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "system" fn sr_trace(settings: *mut c_void) -> u32 {
    // SAFETY: this initializer receives the original terminated fields.
    unsafe { initialize(settings, None, None) }
}

/// Starts a draft tracer with the captured native identity before the original fields.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "system" fn sr_trace_document_v1(settings: *mut c_void) -> u32 {
    if settings.is_null() {
        return 87;
    }
    // SAFETY: the injector initialized the complete native structure before its fields.
    let id = unsafe { settings.cast::<Identity>().read_unaligned() };
    if id.file == [0; 16] {
        return 87;
    }
    // SAFETY: the original fields follow the native input by value.
    unsafe { initialize(settings.cast::<Identity>().add(1).cast(), Some(id), None) }
}

/// Starts the trace of one stock compiler with its saved document and its unchanged source.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "system" fn sr_trace_reader_v1(settings: *mut c_void) -> u32 {
    use super::metadata::DraftReader;
    if settings.is_null() {
        return 87;
    }
    // SAFETY: the parent supplied one native identity and a complete DraftReader before the original settings.
    let (document, reader, fields) = unsafe {
        let argument = settings.cast::<Identity>().add(1).cast::<DraftReader>();
        (
            settings.cast::<Identity>().read_unaligned(),
            argument.read_unaligned(),
            argument.add(1).cast(),
        )
    };
    if reader.source.saved.file == [0; 16]
        || reader.source.private.file == [0; 16]
        || reader.source.saved == reader.source.private
        || reader.source.saved == document
        || reader.source.private == document
        || !matches!(reader.logical.first(), Some(1..))
        || !matches!(reader.saved.first(), Some(1..))
        || reader.logical.last() != Some(&0)
        || reader.saved.last() != Some(&0)
    {
        return 87;
    }
    // SAFETY: the unchanged fields follow both native arguments and remain live until initialization returns.
    unsafe { initialize(fields, (document.file != [0; 16]).then_some(document), Some(reader)) }
}

unsafe fn initialize(
    settings: *mut c_void,
    document: Option<Identity>,
    reader: Option<super::metadata::DraftReader>,
) -> u32 {
    // A copy of sr can already have the trace that its parent started. Its own startup must
    // leave that record in place. No hook may read STATE while another initializer replaces it.
    if ACTIVE.load(Acquire) {
        return 0;
    }
    let init = || -> Option<()> {
        let mut source = settings.cast_const().cast::<u8>();
        // SAFETY: the injector supplies these terminated UTF-8 fields and keeps them live through this call.
        let (prefix, skip, package, serve, token, own, entropy, keep, lacked, version, programs) = unsafe {
            (
                field(&mut source)?,
                field(&mut source)?,
                field(&mut source)?,
                field(&mut source)?,
                field(&mut source)?,
                field(&mut source)?,
                field(&mut source)?,
                field(&mut source)?,
                field(&mut source)?,
                field::<21>(&mut source)?,
                field(&mut source)?,
            )
        };
        if !record::versioned(version.as_bytes()) {
            return None;
        }
        // SAFETY: the first thread remains suspended, or it is the caller in subrosa. No hook reads STATE until ACTIVE is
        // published below.
        let state = unsafe { &mut *STATE.0.get() };
        state.prefix = prefix;
        state.skip = skip;
        state.source = package;
        state.serve = serve;
        state.keep = keep;
        state.lacked = lacked;
        state.programs = programs;
        state.document = document;
        state.reader = reader;
        if state.reader.is_some() {
            draft::enable();
        }
        state.stream = entropy::Stream::of(entropy.as_bytes(), token.as_bytes());
        state.token = token;
        state.own = own;
        state.entropy = entropy;
        // SAFETY: the live module writes at most PATH UTF-16 units. TLS allocation has no precondition.
        let len = unsafe {
            GetModuleFileNameW(
                state.module,
                state.library.as_mut_ptr(),
                u32::try_from(PATH).unwrap_or(0),
            )
        };
        // SAFETY: TLS allocation has no precondition.
        state.tls = unsafe { TlsAlloc() };
        if len == 0 || len as usize >= PATH || state.tls == u32::MAX {
            return None;
        }
        let mut windows = [0; PATH];
        // SAFETY: the buffer holds PATH units.
        let len =
            unsafe { GetSystemWindowsDirectoryW(windows.as_mut_ptr(), u32::try_from(PATH).unwrap_or(0)) } as usize;
        // With no directory of Windows, each library that the process loads later is code that came later.
        if !(0 < len && len < PATH && path(&mut state.windows, &windows[..len])) {
            state.windows.truncate(0);
        }
        let mut pinned = ptr::null_mut();
        // SAFETY: PIN | FROM_ADDRESS keeps this tracer loaded until process exit, also after a caller frees its module.
        if unsafe { GetModuleHandleExW(5, state.module.cast(), &raw mut pinned) } == 0 {
            return None;
        }
        let mut filename: Text<{ PATH + TOKEN }> = Text::new();
        if !filename.push(state.prefix.as_bytes()) || !filename.push(state.token.as_bytes()) {
            return None;
        }
        let filename = core::str::from_utf8(filename.as_bytes()).ok()?;
        let mut wide = [0; PATH + TOKEN];
        for (at, unit) in filename.encode_utf16().enumerate() {
            *wide.get_mut(at)? = unit;
        }
        mapped(&wide)?;
        let mut units = [0; PATH];
        // SAFETY: a null module names the main executable. The buffer holds PATH units.
        let len = unsafe { GetModuleFileNameW(ptr::null_mut(), units.as_mut_ptr(), u32::try_from(PATH).unwrap_or(0)) }
            as usize;
        if len == 0 || len >= PATH || !path(&mut state.program, &units[..len]) {
            return None;
        }
        // rustc asks for variables of its own, and its question is none of the script.
        if state.program.as_bytes().ends_with(b"/rustc.exe") {
            state.lacked.truncate(0);
        }
        push([b"H", state.token.event(), state.program.event()]);
        ACTIVE.store(true, Release);
        let _guard = Guard::enter()?;
        let state = self::state();
        let table = names::TABLE.as_bytes();
        if state.token.as_bytes() != b"0" && lacks(table) && !names::names_variables(state.program.as_bytes()) {
            event(b'E', table);
            terminate();
        }
        let mut cookie = ptr::null_mut();
        // SAFETY: the pinned tracer owns this callback until process exit. Registration runs outside the loader lock.
        if unsafe { LdrRegisterDllNotification(0, loaded, ptr::null_mut(), &raw mut cookie) } < 0 {
            return None;
        }
        patch()?;
        Some(())
    };
    if init().is_none() {
        gap();
        return 0;
    }
    1
}

/// Makes the record at the terminated path `wide` and maps it as the record of the image: a sparse file of the bound,
/// or one window on a volume with no sparse files (`record::BOUND`). A temporary file stays in the cache: subrosa reads
/// the record after the run and removes it with the operation.
fn mapped(wide: &[u16]) -> Option<()> {
    const GENERIC_READ_WRITE: u32 = 0xC000_0000;
    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    const PAGE_READWRITE: u32 = 4;
    const FILE_MAP_WRITE: u32 = 2;
    // SAFETY: the terminated path names a new private file. No inherited handles or template apply.
    let file = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ_WRITE,
            7,
            ptr::null_mut(),
            1,
            0x100,
            ptr::null_mut(),
        )
    };
    if file as isize == -1 {
        return None;
    }
    let mut returned = 0;
    // SAFETY: the handle is open for write, and the code takes no buffer: it marks the file sparse.
    let sparse = unsafe {
        DeviceIoControl(
            file,
            FSCTL_SET_SPARSE,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            0,
            &raw mut returned,
            ptr::null_mut(),
        )
    } != 0;
    let size = if sparse { record::BOUND } else { record::WINDOW };
    // SAFETY: the section makes the file `size` bytes long, and the view maps each byte. The view keeps the section and
    // the file open after their handles close.
    let base = unsafe {
        let section = CreateFileMappingW(file, ptr::null_mut(), PAGE_READWRITE, 0, size, ptr::null());
        let base = (!section.is_null())
            .then(|| MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, size as usize))
            .filter(|base| !base.is_null());
        if !section.is_null() {
            CloseHandle(section);
        }
        CloseHandle(file);
        base
    }?;
    // SAFETY: the pseudo handle names this process. The view maps the new record, which stays mapped while the image
    // runs.
    unsafe {
        let created = inject::created(GetCurrentProcess()).unwrap_or(0);
        let view = record::View {
            base: base.cast(),
            size: size as usize,
        };
        record::begin(view, GetCurrentProcessId(), created);
    }
    Some(())
}

/// The loader entry point only remembers its handle and ends the record after the other threads have stopped.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "system" fn _DllMainCRTStartup(module: Handle, reason: u32, _reserved: Handle) -> i32 {
    if reason == 1 {
        // SAFETY: the loader calls attach once before the injector starts sr_trace.
        unsafe {
            (*STATE.0.get()).module = module;
            DisableThreadLibraryCalls(module);
        }
    } else if reason == 0 && ACTIVE.swap(false, Acquire) {
        ended();
    }
    1
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    terminate()
}

/// Precompiled core has unwind tables. The tracer never unwinds, including through a foreign exception.
#[unsafe(export_name = "__CxxFrameHandler3")]
extern "C" fn exception(_record: Handle, _frame: Handle, _context: Handle, _dispatcher: Handle) -> ! {
    terminate()
}

/// Precompiled core names this mark of floating-point code, which the C runtime defines. The tracer links no C runtime
/// and no library of MSVC, so a link needs no Windows host.
#[unsafe(export_name = "_fltused")]
static FLOAT: i32 = 0;

fn terminate() -> ! {
    // SAFETY: terminate this process. It leaves an incomplete trace, so no result can be reused.
    unsafe { TerminateProcess(GetCurrentProcess(), 1) };
    loop {
        core::hint::spin_loop();
    }
}
