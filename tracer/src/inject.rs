//! Loads and starts the tracer in a suspended Windows process. Shared by subrosa and the tracer.

#![expect(unsafe_code, reason = "remote memory and Windows process handles")]

use super::metadata::{DraftReader, Identity};
use core::{ffi::c_void, fmt::NumBuffer, mem, ptr};

pub(crate) type Handle = *mut c_void;
const PATH: usize = 4096;
/// Each sender supplies one NUL-terminated value for each field that `sr_trace` reads.
pub(crate) const FIELDS: usize = 11;

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn CloseHandle(handle: Handle) -> i32;
    fn GetLastError() -> u32;
    fn GetCurrentProcess() -> Handle;
    fn DuplicateHandle(
        source: Handle,
        handle: Handle,
        target: Handle,
        copy: *mut Handle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn GetExitCodeThread(thread: Handle, code: *mut u32) -> i32;
    fn GetProcessId(process: Handle) -> u32;
    fn GetProcessTimes(process: Handle, creation: *mut u64, exit: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetTickCount64() -> u64;
    fn CreateEventW(attributes: *const c_void, manual: i32, set: i32, name: *const u16) -> Handle;
    fn SetEvent(event: Handle) -> i32;
    fn SuspendThread(thread: Handle) -> u32;
    fn ResumeThread(thread: Handle) -> u32;
    fn WaitForSingleObject(handle: Handle, timeout: u32) -> u32;
    fn VirtualAllocEx(process: Handle, address: Handle, size: usize, kind: u32, protect: u32) -> Handle;
    fn VirtualFreeEx(process: Handle, address: Handle, size: usize, kind: u32) -> i32;
    fn WriteProcessMemory(
        process: Handle,
        address: Handle,
        bytes: *const c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
    fn CreateRemoteThread(
        process: Handle,
        attributes: *const c_void,
        stack: usize,
        start: Option<unsafe extern "system" fn(Handle) -> u32>,
        data: Handle,
        flags: u32,
        id: *mut u32,
    ) -> Handle;
    fn LoadLibraryW(path: *const u16) -> Handle;
    fn LoadLibraryExW(path: *const u16, file: Handle, flags: u32) -> Handle;
    fn FreeLibrary(module: Handle) -> i32;
    fn GetProcAddress(module: Handle, name: *const u8) -> *mut c_void;
    fn GetModuleHandleExW(flags: u32, name: *const u16, module: *mut Handle) -> i32;
    fn CompareStringOrdinal(
        left: *const u16,
        left_len: i32,
        right: *const u16,
        right_len: i32,
        ignore_case: i32,
    ) -> i32;
    fn VirtualQueryEx(process: Handle, address: *const c_void, info: *mut Region, size: usize) -> usize;
    fn K32GetMappedFileNameW(process: Handle, address: Handle, path: *mut u16, size: u32) -> u32;
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtYieldExecution() -> i32;
    fn NtResumeThread(thread: Handle, count: *mut u32) -> i32;
    fn NtWaitForSingleObject(object: Handle, alertable: u8, timeout: *const i64) -> i32;
    fn NtQueueApcThread(thread: Handle, routine: usize, first: Handle, second: Handle, third: Handle) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

/// MEMORY_BASIC_INFORMATION on the native 64-bit host.
#[repr(C)]
struct Region {
    base: Handle,
    allocation: Handle,
    allocation_protection: u32,
    partition: u16,
    size: usize,
    state: u32,
    protection: u32,
    kind: u32,
}

/// A kernel handle with one owner.
pub(crate) struct Owned(pub(crate) Handle);

// SAFETY: a kernel handle can be used and closed on any thread. Its owner moves with it.
unsafe impl Send for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: each `Owned` holds one live handle.
        unsafe { CloseHandle(self.0) };
    }
}

/// A module reference. It keeps local function addresses live until injection ends.
struct Library(Handle);

// SAFETY: the loader's module reference count is process-wide.
unsafe impl Send for Library {}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this is a reference from LoadLibraryExW or GetModuleHandleExW.
        unsafe { FreeLibrary(self.0) };
    }
}

/// Before loader initialization, the PEB has no module list. Its mapped ntdll image still has a full file name.
/// Windows maps a system DLL at one base in each process of a boot, and most other images at the base of their image
/// section. So the search checks the local base first, by the same full file name, and walks the address space after.
fn mapped(process: Handle, local: Handle) -> Result<Handle, u32> {
    let mut path = [0; PATH];
    let capacity = u32::try_from(PATH).map_err(|_| 87u32)?;
    // SAFETY: the local module is live. The function writes at most PATH units.
    let len = unsafe { K32GetMappedFileNameW(GetCurrentProcess(), local, path.as_mut_ptr(), capacity) };
    if len == 0 || len >= capacity {
        return Err(126);
    }
    let length = i32::try_from(len).map_err(|_| 87u32)?;
    // The start of a remote image whose file name is that of the local module.
    let found = |region: &Region| {
        if region.kind != 0x100_0000 || region.base != region.allocation {
            return false;
        }
        let mut candidate = [0; PATH];
        // SAFETY: Windows checks the mapped image address and the output capacity.
        let count = unsafe { K32GetMappedFileNameW(process, region.base, candidate.as_mut_ptr(), capacity) };
        // SAFETY: both lengths fit their buffers and i32.
        count == len && unsafe { CompareStringOrdinal(path.as_ptr(), length, candidate.as_ptr(), length, 1) } == 2
    };
    if let Some(region) = query(process, local as usize)
        && found(&region)
    {
        return Ok(region.base);
    }
    let mut at = 0usize;
    loop {
        let region = query(process, at).ok_or(126u32)?;
        if found(&region) {
            return Ok(region.base);
        }
        at = (region.base as usize)
            .checked_add(region.size)
            .filter(|&next| next > at)
            .ok_or(126u32)?;
    }
}

fn query(process: Handle, address: usize) -> Option<Region> {
    // SAFETY: zero is valid for each field, and VirtualQueryEx fills the whole structure.
    let mut region: Region = unsafe { mem::zeroed() };
    // SAFETY: Windows checks the remote address. The writable buffer has the specified size.
    let size = unsafe {
        VirtualQueryEx(
            process,
            ptr::with_exposed_provenance(address),
            &raw mut region,
            size_of::<Region>(),
        )
    };
    (size != 0).then_some(region)
}

/// Rebase an imported function against its owning remote image, including forwarded Win32 exports.
fn function(process: Handle, address: *const ()) -> Result<usize, u32> {
    let mut module = ptr::null_mut();
    // SAFETY: FROM_ADDRESS resolves the live imported function and retains its owning module.
    if unsafe { GetModuleHandleExW(4, address.cast(), &raw mut module) } == 0 {
        // SAFETY: this thread made the failed call.
        return Err(unsafe { GetLastError() });
    }
    let module = Library(module);
    let offset = (address as usize).checked_sub(module.0 as usize).ok_or(127u32)?;
    (mapped(process, module.0)? as usize).checked_add(offset).ok_or(127u32)
}

/// The token of a process of subrosa that a traced process starts: `p<ID>-<creation time>`.
/// The creation time keeps a reused process ID apart. Holds at most 32 bytes.
pub(crate) struct Token {
    bytes: [u8; 32],
    len: usize,
}

/// The creation time of `process`, in units of 100 ns since 1601, or `None` when Windows gives none.
pub(crate) fn created(process: Handle) -> Option<u64> {
    let (mut creation, mut exit, mut kernel, mut user) = (0, 0, 0, 0);
    // SAFETY: Windows checks the handle and writes four FILETIME values, which have the layout of a u64.
    let timed = unsafe {
        GetProcessTimes(
            process,
            &raw mut creation,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    };
    (timed != 0).then_some(creation)
}

impl Token {
    pub(crate) fn of(process: Handle) -> Option<Self> {
        let creation = created(process)?;
        // SAFETY: Windows checks the handle.
        let id = unsafe { GetProcessId(process) };
        if id == 0 {
            return None;
        }
        let mut token = Self { bytes: [0; 32], len: 0 };
        token.push(b"p");
        token.push(id.format_into(&mut NumBuffer::new()).as_bytes());
        token.push(b"-");
        token.push(creation.format_into(&mut NumBuffer::new()).as_bytes());
        Some(token)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// Adds `bytes`. The 32 bytes hold `p`, the 10 digits of a u32, `-`, and the 20 digits of a u64.
    fn push(&mut self, bytes: &[u8]) {
        let end = self.len + bytes.len();
        self.bytes[self.len..end].copy_from_slice(bytes);
        self.len = end;
    }
}

/// A remote thread and the allocation that it reads. The caller bounds each poll's wait.
pub(crate) struct Injection {
    process: Owned,
    /// The first thread of the process. It waits for `ready` before the entry point of the program.
    first: Owned,
    ready: Owned,
    thread: Owned,
    library: Library,
    allocation: Handle,
    data: usize,
    start: usize,
    loading: bool,
    bootstrap: bool,
    since: u64,
}

// SAFETY: the handles and allocation have one owner. Only the remote thread reads the allocation.
unsafe impl Send for Injection {}

impl Injection {
    /// Copies the DLL path and the parts of the settings, then starts the loader.
    /// `first` is the suspended first thread of `process`. It initializes the process,
    /// because a runtime can keep the thread that does so as the main thread: `fork` of MSYS hangs without that thread.
    /// The program does not start before the caller resumes `first` after the drop of this value.
    pub(crate) fn new(
        process: Handle,
        first: Handle,
        path: &[u16],
        settings: &[&[u8]],
        document: Option<&Identity>,
        reader: Option<&DraftReader>,
    ) -> Result<Self, u32> {
        let terminators = (settings.iter().flat_map(|part| part.iter()))
            .filter(|&&byte| byte == 0)
            .count();
        if path.last() != Some(&0)
            || path.len() > PATH
            || settings.last().and_then(|part| part.last()) != Some(&0)
            || terminators != FIELDS
        {
            return Err(87);
        }
        // SAFETY: the pseudo handle of this process is always live.
        let own = unsafe { GetCurrentProcess() };
        let (process, first) = (Owned(copy(process, own)?), Owned(copy(first, own)?));
        // SAFETY: an unnamed event that stays set needs no pointer.
        let ready = Owned(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) });
        if ready.0.is_null() {
            // SAFETY: this thread made the failed call.
            return Err(unsafe { GetLastError() });
        }
        // SAFETY: the path ends in NUL. DONT_RESOLVE_DLL_REFERENCES maps without running the DLL in subrosa.
        let local = unsafe { LoadLibraryExW(path.as_ptr(), ptr::null_mut(), 1) };
        if local.is_null() {
            // SAFETY: this thread made the failed call.
            return Err(unsafe { GetLastError() });
        }
        let library = Library(local);
        let initializer = if reader.is_some() {
            c"sr_trace_reader_v1"
        } else if document.is_some() {
            c"sr_trace_document_v1"
        } else {
            c"sr_trace"
        };
        // SAFETY: the mapped module exports this function. We use only its offset, and never call it locally.
        let start = unsafe { GetProcAddress(local, initializer.as_ptr().cast()) };
        if start.is_null() {
            return Err(127);
        }
        let start = (start as usize).checked_sub(local as usize).ok_or(127u32)?;
        let address = function(process.0, NtYieldExecution as *const ())?;
        let data = size_of_val(path);
        let absent = Identity {
            volume: 0,
            file: [0; 16],
        };
        let document = document.or_else(|| reader.map(|_| &absent));
        let identity = document.map_or(0, size_of_val);
        let native = identity + reader.map_or(0, size_of_val);
        let size = (settings.iter().map(|part| part.len()))
            .try_fold(data.checked_add(native).ok_or(87u32)?, usize::checked_add)
            .ok_or(87u32)?;
        // SAFETY: reserve and commit a private read/write region in the suspended child.
        let allocation = unsafe { VirtualAllocEx(process.0, ptr::null_mut(), size, 0x3000, 4) };
        if allocation.is_null() {
            // SAFETY: this thread made the failed call.
            return Err(unsafe { GetLastError() });
        }
        let started = (|| {
            write(process.0, allocation, path.as_ptr().cast(), data)?;
            let mut at = data;
            if let Some(document) = document {
                // SAFETY: the allocation holds the native identity and the fields after the library path.
                let target = unsafe { allocation.cast::<u8>().add(at).cast() };
                write(process.0, target, ptr::from_ref(document).cast(), identity)?;
                at += identity;
            }
            if let Some(reader) = reader {
                // SAFETY: the allocation includes the complete native reader arguments immediately after the document ID.
                let target = unsafe { allocation.cast::<u8>().add(at).cast() };
                write(process.0, target, ptr::from_ref(reader).cast(), size_of_val(reader))?;
                at += size_of_val(reader);
            }
            for part in settings {
                // SAFETY: the allocation holds `data` bytes for the path followed by each part of the settings.
                let target = unsafe { allocation.cast::<u8>().add(at).cast() };
                write(process.0, target, part.as_ptr().cast(), part.len())?;
                at += part.len();
            }
            let bootstrap = thread(process.0, address, allocation, 4)?;
            // The first thread runs these calls between the initialization of the process and its entry point. No call
            // closes the two handles: a traced subrosa has the address of a hook in place of `NtClose`.
            for (call, object) in [
                (NtResumeThread as *const (), bootstrap.0),
                (NtWaitForSingleObject as *const (), ready.0),
            ] {
                let handle = copy(object, process.0)?;
                let call = function(process.0, call)?;
                // SAFETY: each call takes a handle that the process owns. Null is no output, no alert and no deadline.
                let status = unsafe { NtQueueApcThread(first.0, call, handle, ptr::null_mut(), ptr::null_mut()) };
                if status < 0 {
                    // SAFETY: the function maps this NT status to a Win32 error code.
                    return Err(unsafe { RtlNtStatusToDosError(status) });
                }
            }
            // SAFETY: the caller suspended this thread, and it stops again before the entry point.
            match unsafe { ResumeThread(first.0) } {
                // SAFETY: this thread made the failed call.
                u32::MAX => Err(unsafe { GetLastError() }),
                _ => Ok(bootstrap),
            }
        })();
        let thread = match started {
            Ok(thread) => thread,
            Err(error) => {
                // SAFETY: no remote thread reads the allocation. A first thread that has the wait must not stop in it.
                unsafe {
                    SetEvent(ready.0);
                    VirtualFreeEx(process.0, allocation, 0, 0x8000);
                }
                return Err(error);
            }
        };
        Ok(Self {
            process,
            first,
            ready,
            thread,
            library,
            allocation,
            data,
            start,
            loading: true,
            bootstrap: true,
            // SAFETY: this call has no precondition.
            since: unsafe { GetTickCount64() },
        })
    }

    /// The remote thread to wait for, or `None` when the tracer has initialized. A failed or stalled initializer is an
    /// error. The handle stays live until the next poll.
    pub(crate) fn poll(&mut self, timeout: u32) -> Result<Option<Handle>, u32> {
        // SAFETY: the thread handle stays live. A zero timeout only examines its state.
        match unsafe { WaitForSingleObject(self.thread.0, timeout) } {
            0 => {}
            258 => {
                // SAFETY: this call has no precondition.
                return if unsafe { GetTickCount64() }.wrapping_sub(self.since) < 30_000 {
                    Ok(Some(self.thread.0))
                } else {
                    Err(1460)
                };
            }
            _ => {
                // SAFETY: this thread made the failed call.
                return Err(unsafe { GetLastError() });
            }
        }
        if self.bootstrap {
            let address = function(self.process.0, LoadLibraryW as *const ())?;
            self.thread = thread(self.process.0, address, self.allocation, 0)?;
            self.bootstrap = false;
            return Ok(Some(self.thread.0));
        }
        if self.loading {
            // A remote thread's exit code is only 32 bits. Resolve the full module base from its path instead.
            let base = mapped(self.process.0, self.library.0)?;
            let address = (base as usize).checked_add(self.start).ok_or(127u32)?;
            // SAFETY: the allocation holds the settings at this offset.
            let data = unsafe { self.allocation.cast::<u8>().add(self.data).cast() };
            self.thread = thread(self.process.0, address, data, 0)?;
            self.loading = false;
            Ok(Some(self.thread.0))
        } else {
            let mut code = 0;
            // SAFETY: the completed thread writes one exit code into `code`.
            if unsafe { GetExitCodeThread(self.thread.0, &raw mut code) } == 0 || code != 1 {
                return Err(1114);
            }
            Ok(None)
        }
    }
}

impl Drop for Injection {
    fn drop(&mut self) {
        // SAFETY: the first thread is suspended again before its wait ends, as the caller gave it. Free only after the
        // last remote thread stops reading. Otherwise process exit frees the allocation.
        unsafe {
            SuspendThread(self.first.0);
            SetEvent(self.ready.0);
            if WaitForSingleObject(self.thread.0, 0) == 0 {
                VirtualFreeEx(self.process.0, self.allocation, 0, 0x8000);
            }
        }
    }
}

/// A copy of the live handle `handle` of this process, with its access rights, in the process `target`.
fn copy(handle: Handle, target: Handle) -> Result<Handle, u32> {
    let mut copy = ptr::null_mut();
    // SAFETY: Windows checks both handles and writes one handle.
    match unsafe { DuplicateHandle(GetCurrentProcess(), handle, target, &raw mut copy, 0, 0, 2) } {
        // SAFETY: this thread made the failed call.
        0 => Err(unsafe { GetLastError() }),
        _ => Ok(copy),
    }
}

fn write(process: Handle, address: Handle, bytes: *const c_void, size: usize) -> Result<(), u32> {
    let mut written = 0;
    // SAFETY: the caller supplies an allocation of this size and a source valid for these bytes.
    if unsafe { WriteProcessMemory(process, address, bytes, size, &raw mut written) } == 0 || written != size {
        // SAFETY: this thread made the failed call.
        Err(unsafe { GetLastError() })
    } else {
        Ok(())
    }
}

/// Starts a remote thread with the creation flags `flags`. The flag 4 leaves it suspended.
fn thread(process: Handle, address: usize, data: Handle, flags: u32) -> Result<Owned, u32> {
    // SAFETY: the address is a remote NtYieldExecution, LoadLibraryW, or sr_trace export. Each returns a 32-bit value on x64. NtYieldExecution ignores the extra argument.
    let start = unsafe { mem::transmute::<usize, unsafe extern "system" fn(Handle) -> u32>(address) };
    // SAFETY: the remote allocation stays live until the thread ends. The caller owns the process handle.
    let handle = unsafe { CreateRemoteThread(process, ptr::null(), 0, Some(start), data, flags, ptr::null_mut()) };
    if handle.is_null() {
        // SAFETY: this thread made the failed call.
        Err(unsafe { GetLastError() })
    } else {
        Ok(Owned(handle))
    }
}
