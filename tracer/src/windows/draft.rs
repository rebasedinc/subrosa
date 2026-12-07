//! The stock Windows compiler opens one unchanged crate root for synchronous reads.
//! The supervisor holds its filter lock. This reader compares the bytes that the compiler actually receives.

use super::{
    Call, CloseHandle, CreateFileW, GetFileInformationByHandle, GetFileInformationByHandleEx, GetFileType,
    GetFinalPathNameByHandleW, GetLastError, GetProcAddress, Guard, Handle, Identity, IoStatus, NtClose,
    NtQueryInformationFile, NtQueryObject, Object, Owned, PATH, Text, Validation, event, gap, path, record, state,
    wide,
};
use core::{
    cell::UnsafeCell,
    mem::ManuallyDrop,
    ptr,
    sync::atomic::{
        AtomicBool, AtomicUsize,
        Ordering::{AcqRel, Acquire, Release},
    },
};

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtReadFile(
        file: Handle,
        event: Handle,
        apc: Handle,
        context: Handle,
        status: *mut IoStatus,
        buffer: Handle,
        length: u32,
        offset: *const i64,
        key: *const u32,
    ) -> i32;
    fn NtReadFileScatter(
        file: Handle,
        event: Handle,
        apc: Handle,
        context: Handle,
        status: *mut IoStatus,
        segments: Handle,
        length: u32,
        offset: *const i64,
        key: *const u32,
    ) -> i32;
    fn NtCreateSection(
        result: *mut Handle,
        access: u32,
        object: *const Object,
        size: *const i64,
        protection: u32,
        attributes: u32,
        file: Handle,
    ) -> i32;
}

#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn ReOpenFile(file: Handle, access: u32, share: u32, flags: u32) -> Handle;
    fn ReadFile(file: Handle, buffer: Handle, len: u32, count: *mut u32, overlapped: Handle) -> i32;
    fn GetModuleHandleW(name: *const u16) -> Handle;
}

struct Read {
    private: Owned,
    offset: i64,
    end: bool,
    receipt: record::Intent,
}

struct Slot(UnsafeCell<Option<Read>>);
// SAFETY: only the thread that owns BUSY can access the slot.
unsafe impl Sync for Slot {}
static SLOT: Slot = Slot(UnsafeCell::new(None));
static BUSY: AtomicBool = AtomicBool::new(false);
static HANDLE: AtomicUsize = AtomicUsize::new(0);
/// The handle that gives the stock compiler only the name of its unchanged source, or 0 ([`named`]).
static NAMED: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
static SECTION_EX: AtomicUsize = AtomicUsize::new(0);

/// No trace hook waits for another hook. An overlapping use of this source invalidates the draft.
struct Held;
impl Held {
    fn take() -> Option<Self> {
        if BUSY.swap(true, Acquire) {
            reject();
            None
        } else {
            Some(Self)
        }
    }
    fn slot(&mut self) -> &mut Option<Read> {
        // SAFETY: this guard owns BUSY until it drops.
        unsafe { &mut *SLOT.0.get() }
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        BUSY.store(false, Release);
    }
}

pub(super) fn enable() {
    // SAFETY: the static UTF-16 name ends in zero. Ntdll is loaded for the lifetime of every native process.
    let ntdll = unsafe { GetModuleHandleW([110, 116, 100, 108, 108, 46, 100, 108, 108, 0].as_ptr()) };
    if !ntdll.is_null() {
        // SAFETY: the module owns this optional export if the installed Windows version supplies it.
        let address = unsafe { GetProcAddress(ntdll, c"NtCreateSectionEx".as_ptr().cast()) };
        SECTION_EX.store(address as usize, Release);
    }
    ENABLED.store(true, Release);
}

/// Ordinary compiles keep their existing import table. Only the supervised stock compiler receives these hooks.
pub(super) fn hooks() -> impl Iterator<Item = (usize, usize)> + Clone {
    let active = ENABLED.load(Acquire);
    [
        (CreateFileW as *const () as usize, open as *const () as usize),
        (NtReadFile as *const () as usize, read as *const () as usize),
        (NtReadFileScatter as *const () as usize, scatter as *const () as usize),
        (NtCreateSection as *const () as usize, section as *const () as usize),
        (SECTION_EX.load(Acquire), section_ex as *const () as usize),
        (NtQueryObject as *const () as usize, query_object as *const () as usize),
        (
            GetFinalPathNameByHandleW as *const () as usize,
            final_name as *const () as usize,
        ),
        (ReOpenFile as *const () as usize, reopen as *const () as usize),
        (CloseHandle as *const () as usize, close as *const () as usize),
    ]
    .into_iter()
    .filter(move |&(original, _)| active && original != 0)
}

pub(super) fn reject() {
    FAILED.store(true, Release);
    gap();
}

pub(super) fn active(file: Handle) -> bool {
    !file.is_null() && HANDLE.load(Acquire) == file as usize
}

/// Whether `file` is the handle of the private copy that [`open`] gave for the name of the unchanged source. The
/// stock compiler asks for the canonical path of its crate root after it reads it. That path is the name of the
/// private copy, and it holds no value of the saved file.
pub(super) fn named(file: Handle) -> bool {
    !file.is_null() && NAMED.load(Acquire) == file as usize
}

/// A query of the handle of [`named`] that gives more than its name (`name` is false) leaves the draft incomplete:
/// the private copy cannot give the native values of the saved file.
pub(super) fn only_names(file: Handle, name: bool) {
    if !name && named(file) {
        reject();
    }
}

fn logical() -> Option<&'static [u8]> {
    let reader = state().reader.as_ref()?;
    let end = reader.logical.iter().position(|&byte| byte == 0)?;
    Some(&reader.logical[..end])
}

pub(super) fn names(name: &[u8]) -> bool {
    logical() == Some(name)
}

/// Another open of this name cannot borrow the completed receipt of a different handle.
pub(super) fn unqualified(name: &[u8]) {
    if ENABLED.load(Acquire) && names(name) {
        reject();
    }
}

fn stamp(file: Handle) -> Option<(Identity, i64)> {
    let mut id = Identity {
        volume: 0,
        file: [0; 16],
    };
    let mut basic = [0i64; 5];
    // SAFETY: the live file supplies FILE_ID_INFO and FILE_BASIC_INFO into their full, aligned native buffers.
    if unsafe {
        GetFileType(file) != 1
            || GetFileInformationByHandleEx(file, 18, (&raw mut id).cast(), 24) == 0
            || GetFileInformationByHandleEx(file, 0, basic.as_mut_ptr().cast(), 40) == 0
    } || id.file == [0; 16]
        || basic[4] & (0x10 | 0x400) != 0
    {
        return None;
    }
    Some((id, basic[3]))
}

fn owned(file: Handle) -> Option<Owned> {
    (file != ptr::without_provenance_mut(usize::MAX) && !file.is_null()).then(|| Owned(file))
}

/// Keeps the named private open as the access check. ReOpenFile follows the verified file object through a directory replacement.
fn project(private: Handle, name: &[u8], receipt: record::Intent) -> Option<Handle> {
    let reader = state().reader.as_ref()?;
    let source = reader.source;
    let mut held = Held::take()?;
    if held.slot().is_some() || stamp(private)? != (source.private, source.changed) {
        return None;
    }
    // SAFETY: the private handle is live. Only the private copy excludes writers and replacement while the reader compares it.
    let shadow = owned(unsafe { ReOpenFile(private, 0x8000_0000, 1, 0) })?;
    if stamp(shadow.0)? != (source.private, source.changed) {
        return None;
    }
    // SAFETY: the parent supplied the terminated saved path. This short named open requests only attributes, with full sharing.
    let named = owned(unsafe {
        CreateFileW(
            reader.saved.as_ptr(),
            0x80,
            7,
            ptr::null_mut(),
            3,
            0x20_0000,
            ptr::null_mut(),
        )
    })?;
    if stamp(named.0)? != (source.saved, source.changed) {
        return None;
    }
    // SAFETY: this reopens the same verified object with the stock compiler's original access, sharing and flags.
    let data = owned(unsafe { ReOpenFile(named.0, 0x8000_0000, 7, 0) })?;
    if stamp(data.0)? != (source.saved, source.changed) {
        return None;
    }
    // SAFETY: the eligible named open returned this temporary private handle. The shadow now owns its comparison stream.
    if unsafe { NtClose(private) } < 0 {
        return None;
    }
    let data = ManuallyDrop::new(data).0;
    *held.slot() = Some(Read {
        private: shadow,
        offset: 0,
        end: false,
        receipt,
    });
    HANDLE.store(data as usize, Release);
    event(b'R', name);
    Some(data)
}

unsafe extern "system" fn open(
    file: *const u16,
    access: u32,
    share: u32,
    security: Handle,
    disposition: u32,
    flags: u32,
    template: Handle,
) -> Handle {
    // SAFETY: the caller supplies the original Win32 arguments, including the terminated name.
    let call = || unsafe { CreateFileW(file, access, share, security, disposition, flags, template) };
    let mut name = Text::new();
    // SAFETY: the caller supplies a terminated UTF-16 path. The scan has the trace path bound.
    if !unsafe { wide(file, PATH) }.is_some_and(|units| path(&mut name, units)) || !names(name.as_bytes()) {
        return call();
    }
    let Some(mut guard) = Guard::enter() else { return call() };
    let source = state().reader.as_ref().expect("the selected name has a reader").source;
    let plain = share == 7 && security.is_null() && disposition == 3 && template.is_null();
    // The open of `fs::canonicalize`: no access, with FILE_FLAG_BACKUP_SEMANTICS. Its handle reads no byte.
    let names = plain && access == 0 && flags == 0x0200_0000;
    // Only a read has a receipt: an event before a call that no commit ends leaves the record incomplete.
    let receipt = match names {
        true => None,
        false => record::intent([
            b"r".as_slice(),
            &source.saved.volume.to_le_bytes(),
            &source.saved.file,
            &source.changed.to_le_bytes(),
            name.event(),
        ]),
    };
    let private = call();
    // SAFETY: preserve the named call's last error across the private observations.
    guard.0 = unsafe { GetLastError() };
    let opened = private != ptr::without_provenance_mut(usize::MAX);
    if plain
        && access == 0x8000_0000
        && flags == 0
        && opened
        && let Some(data) = receipt.and_then(|receipt| project(private, name.as_bytes(), receipt))
    {
        return data;
    }
    // The handle of the private copy gives its name alone ([`named`]). One such handle is open at a time.
    if names
        && opened
        && stamp(private) == Some((source.private, source.changed))
        && NAMED.compare_exchange(0, private as usize, AcqRel, Acquire).is_ok()
    {
        return private;
    }
    reject();
    private
}

fn position(file: Handle) -> Option<i64> {
    let mut current = 0i64;
    let mut status = IoStatus {
        status: 0,
        information: 0,
    };
    // SAFETY: the file opened for synchronous I/O. FilePositionInformation writes an eight-byte offset.
    let result = unsafe { NtQueryInformationFile(file, &raw mut status, (&raw mut current).cast(), 8, 14) };
    (result == 0 && status.information == 8).then_some(current)
}

impl Read {
    fn equal(&self, bytes: &[u8]) -> bool {
        let mut scratch = [0u8; 8192];
        for part in bytes.chunks(scratch.len()) {
            let Ok(len) = u32::try_from(part.len()) else {
                return false;
            };
            let mut got = 0;
            // SAFETY: the private stream is synchronous. ReadFile cannot retain this buffer after it returns.
            if unsafe {
                ReadFile(
                    self.private.0,
                    scratch.as_mut_ptr().cast(),
                    len,
                    &raw mut got,
                    ptr::null_mut(),
                )
            } == 0
                || got != len
                || scratch[..part.len()] != *part
            {
                return false;
            }
        }
        true
    }

    fn eof(&self) -> bool {
        let mut byte = 0u8;
        let mut got = 0;
        // SAFETY: this synchronous, positive-length read checks EOF on the private stream.
        unsafe {
            (ReadFile(self.private.0, (&raw mut byte).cast(), 1, &raw mut got, ptr::null_mut()) != 0
                || GetLastError() == 38)
                && got == 0
        }
    }
}

unsafe extern "system" fn read(
    file: Handle,
    signal: Handle,
    apc: Handle,
    context: Handle,
    status: *mut IoStatus,
    buffer: Handle,
    len: u32,
    offset: *const i64,
    key: *const u32,
) -> i32 {
    // SAFETY: the intercepted call owns the original arguments and output buffer.
    let call = || unsafe { NtReadFile(file, signal, apc, context, status, buffer, len, offset, key) };
    if !active(file) {
        return call();
    }
    let Some(mut guard) = Guard::enter() else { return call() };
    let Some(mut held) = Held::take() else { return call() };
    let Some(current) = held.slot().as_mut().filter(|_| active(file)) else {
        reject();
        return call();
    };
    let before = position(file);
    let result = call();
    // SAFETY: the tracing operations must preserve the caller's last error.
    guard.0 = unsafe { GetLastError() };
    if !signal.is_null()
        || !apc.is_null()
        || !context.is_null()
        || !offset.is_null()
        || !key.is_null()
        || before != Some(current.offset)
        || status.is_null()
    {
        reject();
        return result;
    }
    let n = if result == 0 {
        // SAFETY: only a completed success initialized Information and that many bytes in the caller's buffer.
        unsafe { (*status).information }
    } else {
        0
    };
    if result == 0
        && n > 0
        && !current.end
        && !buffer.is_null()
        && n <= len as usize
        && let Some(after) = i64::try_from(n).ok().and_then(|n| current.offset.checked_add(n))
        && position(file) == Some(after)
    {
        // SAFETY: the completed synchronous read returned n initialized bytes within the caller's buffer.
        if current.equal(unsafe { core::slice::from_raw_parts(buffer.cast::<u8>(), n) }) {
            current.offset = after;
            return result;
        }
    } else if len > 0
        && (result == 0 && n == 0 || result.cast_unsigned() == 0xc000_0011)
        && position(file) == Some(current.offset)
        && current.eof()
    {
        current.end = true;
        return result;
    } else if result == 0 && len == 0 && n == 0 {
        return result;
    }
    reject();
    result
}

/// A comparison-only reply comes directly from GetFileInformationByHandle on the same file that supplied the bytes.
pub(super) unsafe fn metadata(file: Handle, info: Handle) -> Option<i32> {
    if !active(file) {
        return None;
    }
    let mut guard = Guard::enter()?;
    let mut held = Held::take();
    let known = held.as_mut().is_some_and(|held| held.slot().is_some()) && active(file);
    // SAFETY: the compiler supplies the live data handle and its BY_HANDLE_FILE_INFORMATION output.
    let ok = unsafe { GetFileInformationByHandle(file, info) };
    // SAFETY: preserve the native result while inspecting the handle and recording its fields.
    guard.0 = unsafe { GetLastError() };
    let Some(reader) = state().reader.as_ref() else {
        reject();
        return Some(ok);
    };
    let Some(name) = logical() else {
        reject();
        return Some(ok);
    };
    if !known || ok == 0 || stamp(file) != Some((reader.source.saved, reader.source.changed)) {
        reject();
        return Some(ok);
    }
    // SAFETY: the caller supplied its successful BY_HANDLE_FILE_INFORMATION and the private name ends in zero.
    unsafe {
        record::metadata(
            Some(Call::File),
            (Validation::Compare, super::late()),
            &reader.logical[..=name.len()],
            info.cast(),
            0,
        )
    };
    Some(ok)
}

/// Both the Win32 and NT close entry points consume a receipt only after the actual close succeeds.
pub(super) fn closing<T: Copy>(file: Handle, call: impl FnOnce() -> T, success: impl FnOnce(T) -> bool) -> T {
    // The handle of [`named`] ends here, before Windows can give its value to another file.
    if named(file) {
        NAMED.store(0, Release);
    }
    if !active(file) {
        return call();
    }
    let Some(mut guard) = Guard::enter() else { return call() };
    let Some(mut held) = Held::take() else { return call() };
    let read = held.slot().take();
    let same = state()
        .reader
        .as_ref()
        .zip(read.as_ref())
        .is_some_and(|(reader, read)| {
            let source = reader.source;
            stamp(file) == Some((source.saved, source.changed))
                && stamp(read.private.0) == Some((source.private, source.changed))
        });
    HANDLE.store(0, Release);
    let result = call();
    // SAFETY: preserve the native close result while committing the receipt.
    guard.0 = unsafe { GetLastError() };
    if success(result)
        && same
        && !FAILED.load(Acquire)
        && let Some(read) = read
        && read.end
    {
        read.receipt.commit(b'r');
    } else {
        reject();
    }
    result
}

unsafe extern "system" fn close(file: Handle) -> i32 {
    // SAFETY: this forwards the exact handle to its original Win32 close.
    closing(file, || unsafe { CloseHandle(file) }, |ok| ok != 0)
}

pub(super) fn unsupported(file: Handle) -> bool {
    if active(file)
        && let Some(_guard) = Guard::enter()
    {
        reject();
        return true;
    }
    false
}

pub(super) fn offset(file: Handle, value: i64) {
    if !active(file) {
        return;
    }
    let Some(mut held) = Held::take() else { return };
    if held.slot().as_ref().is_none_or(|read| read.offset != value) {
        reject();
    }
}

unsafe extern "system" fn scatter(
    file: Handle,
    signal: Handle,
    apc: Handle,
    context: Handle,
    status: *mut IoStatus,
    segments: Handle,
    len: u32,
    offset: *const i64,
    key: *const u32,
) -> i32 {
    unsupported(file);
    // SAFETY: the original caller owns its scatter buffers.
    unsafe { NtReadFileScatter(file, signal, apc, context, status, segments, len, offset, key) }
}

unsafe extern "system" fn section(
    out: *mut Handle,
    access: u32,
    object: *const Object,
    size: *const i64,
    protection: u32,
    attributes: u32,
    file: Handle,
) -> i32 {
    if unsupported(file) {
        return 0xc000_0022u32.cast_signed();
    }
    // SAFETY: the ordinary section call receives its original arguments.
    unsafe { NtCreateSection(out, access, object, size, protection, attributes, file) }
}

type SectionEx =
    unsafe extern "system" fn(*mut Handle, u32, *const Object, *const i64, u32, u32, Handle, Handle, u32) -> i32;
unsafe extern "system" fn section_ex(
    out: *mut Handle,
    access: u32,
    object: *const Object,
    size: *const i64,
    protection: u32,
    attributes: u32,
    file: Handle,
    extra: Handle,
    count: u32,
) -> i32 {
    if unsupported(file) {
        return 0xc000_0022u32.cast_signed();
    }
    // SAFETY: only the installed NtCreateSectionEx export can select this hook. This is its native ABI.
    let original = unsafe { core::mem::transmute::<usize, SectionEx>(SECTION_EX.load(Acquire)) };
    // SAFETY: ordinary files retain their original arguments and results.
    unsafe { original(out, access, object, size, protection, attributes, file, extra, count) }
}

unsafe extern "system" fn query_object(file: Handle, class: u32, buffer: Handle, len: u32, returned: *mut u32) -> i32 {
    unsupported(file);
    // SAFETY: this forwards the exact native object query.
    unsafe { NtQueryObject(file, class, buffer, len, returned) }
}

unsafe extern "system" fn final_name(file: Handle, buffer: *mut u16, len: u32, flags: u32) -> u32 {
    unsupported(file);
    // SAFETY: the caller owns the buffer and receives the original result.
    unsafe { GetFinalPathNameByHandleW(file, buffer, len, flags) }
}

unsafe extern "system" fn reopen(file: Handle, access: u32, share: u32, flags: u32) -> Handle {
    if unsupported(file) {
        // SAFETY: the projected handle cannot grant a new data handle to the caller.
        unsafe { super::SetLastError(5) };
        return ptr::without_provenance_mut(usize::MAX);
    }
    // SAFETY: the original Win32 call receives the caller's file.
    unsafe { ReOpenFile(file, access, share, flags) }
}
