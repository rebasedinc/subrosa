//! Fixed text, and the record of an image, which the tracer hosts share.

use core::{
    cell::UnsafeCell,
    fmt::NumBuffer,
    mem::MaybeUninit,
    ptr,
    sync::atomic::{
        AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release},
    },
};

#[cfg(unix)]
use core::ffi::c_char;

/// The most bytes of a path, with its NUL byte.
pub(crate) const PATH: usize = 4096;
/// The most bytes of a token, with its NUL byte.
pub(crate) const TOKEN: usize = 256;
/// The most parts of one event.
pub(crate) const PARTS: usize = 8;

/// Static data that one thread writes while no other thread reads it: as the image starts, and in the child of a fork.
pub(crate) struct Shared<T>(pub(crate) UnsafeCell<T>);

// SAFETY: each write happens while one thread runs (see `Shared`).
unsafe impl<T> Sync for Shared<T> {}

/// A fixed buffer of text that ends with a NUL byte. The bytes after the NUL byte hold no value, so a new text writes
/// one byte, not `N`. Each read stops at the NUL byte.
pub(crate) struct Text<const N: usize> {
    bytes: [MaybeUninit<u8>; N],
    /// The bytes of the text. Each of them and the NUL byte after them hold a value.
    len: usize,
}

impl<const N: usize> Text<N> {
    pub(crate) const fn new() -> Self {
        let mut bytes = [MaybeUninit::uninit(); N];
        bytes[0] = MaybeUninit::new(0);
        Self { bytes, len: 0 }
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// Adds `bytes`. Returns `false`, and adds nothing, when they do not fit with the NUL byte.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> bool {
        let Some(end) = self.len.checked_add(bytes.len()).filter(|&end| end < N) else {
            return false;
        };
        self.bytes[self.len..end].write_copy_of_slice(bytes);
        self.bytes[end].write(0);
        self.len = end;
        true
    }

    /// Adds `value` in decimal.
    pub(crate) fn number(&mut self, value: u64) -> bool {
        self.push(value.format_into(&mut NumBuffer::new()).as_bytes())
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        self.len = len.min(self.len);
        self.bytes[self.len].write(0);
    }

    /// The whole buffer, for a writer that then sets the length ([`Text::set_len`]).
    #[cfg(unix)]
    pub(crate) fn buffer(&mut self) -> &mut [MaybeUninit<u8>; N] {
        &mut self.bytes
    }

    /// Takes the first `len` bytes of the buffer as the text, and ends it with a NUL byte.
    ///
    /// # Safety
    ///
    /// Each of the first `len` bytes holds a value.
    #[cfg(unix)]
    pub(crate) unsafe fn set_len(&mut self, len: usize) {
        self.bytes[len].write(0);
        self.len = len;
    }

    /// Takes the text up to the first NUL byte, which a C function wrote into the buffer.
    ///
    /// # Safety
    ///
    /// Each byte up to the first NUL byte holds a value, and a NUL byte is in the buffer.
    #[cfg(unix)]
    pub(crate) unsafe fn written(&mut self) {
        // SAFETY: the search reads each byte up to the first NUL byte, which hold values (the contract).
        let len = (self.bytes.iter()).position(|byte| unsafe { byte.assume_init() } == 0);
        // SAFETY: each byte before the NUL byte holds a value.
        unsafe { self.set_len(len.unwrap_or(0)) };
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        // SAFETY: each byte of the text holds a value (`len`).
        unsafe { self.bytes[..self.len].assume_init_ref() }
    }

    #[cfg(windows)]
    pub(crate) fn as_bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: each byte of the text holds a value (`len`).
        unsafe { self.bytes[..self.len].assume_init_mut() }
    }

    /// The text with its NUL byte.
    pub(crate) fn event(&self) -> &[u8] {
        // SAFETY: the text and its NUL byte hold values (`len`).
        unsafe { self.bytes[..=self.len].assume_init_ref() }
    }

    #[cfg(unix)]
    pub(crate) fn as_ptr(&self) -> *const c_char {
        self.bytes.as_ptr().cast()
    }
}

/// The most bytes of a name that each filesystem of subrosa holds.
const NAME: usize = 255;

/// Whether `path` names a file directly below the served directory in the root/newline/directory setting.
pub(crate) fn served_path(setting: &[u8], path: &[u8]) -> bool {
    let Some(newline) = setting.iter().position(|&byte| byte == b'\n') else {
        return false;
    };
    let dir = &setting[newline + 1..];
    #[cfg(windows)]
    let rest = crate::case::strip_prefix(path, dir);
    #[cfg(unix)]
    let rest = path.strip_prefix(dir);
    let separator = |byte: u8| byte == b'/' || cfg!(windows) && byte == b'\\';
    !dir.is_empty()
        && rest.is_some_and(|rest| {
            matches!(rest.split_first(), Some((&first, name)) if separator(first) && !name.is_empty()
            && name.len() <= NAME && name != b"." && name != b".." && !name.iter().copied().any(separator))
        })
}

/// Adds to `out` the name of the file that subrosa serves for `rest`, a path under the root. The name is each
/// component, with each `.` and `..` resolved by name, and `%2F` between two components. Each `%` becomes `%25`.
/// Returns `false` for a path above the root, and for a name of more than 255 bytes, which subrosa serves as no file.
pub(crate) fn served<const N: usize>(rest: &[u8], out: &mut Text<N>) -> bool {
    let start = out.len;
    for part in rest.split(|&byte| byte == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                let name = &out.as_bytes()[start..];
                if name.is_empty() {
                    return false;
                }
                let parent = name.windows(3).rposition(|window| window == b"%2F").unwrap_or(0);
                out.truncate(start + parent);
            }
            part => {
                if out.len > start && !out.push(b"%2F") {
                    return false;
                }
                for byte in part {
                    if !out.push(if *byte == b'%' {
                        b"%25"
                    } else {
                        core::slice::from_ref(byte)
                    }) {
                        return false;
                    }
                }
            }
        }
    }
    out.len - start <= NAME
}

// The record of an image.
//
// A record is a file that the image maps into its memory, so each event is in the file once its store is done. A kill
// loses no such event: the page of a mapping stays in the file cache when its process ends. Each field is
// little-endian, as each host of the tracer is.
//
// | Bytes | Field |
// | --- | --- |
// | 0..4 | [`MAGIC`] |
// | 4..8 | The length: the end of the bytes that the events reserved, at most the size of the file |
// | 8..12 | The flags: [`GAP`], [`CLOCK`], [`ENTROPY`] |
// | 12..16 | The ID of the process that made the record |
// | 16..24 | The start time of that process, in the units of its host |
//
// Each event follows in a frame of its own, at an offset that is a multiple of 4: a word, then the event, then zeros up
// to the next multiple of 4. The writer of an event claims its frame through its word, which holds the bytes of the
// event with [`PENDING`], and [`BEFORE`] for a call that has its event before it. Then it copies the event, and stores
// the bytes alone in the word last. So a kill or an exit at each point leaves a frame that the reader can go past.

const _: () = assert!(cfg!(target_endian = "little"));

const MAGIC: [u8; 4] = *b"SRT1";
const HEADER: u32 = 24;
const LENGTH: usize = 4;
const FLAGS: usize = 8;
const PROCESS: usize = 12;
const START: usize = 16;
/// The flag of a record that misses an event: subrosa keeps no result of the run.
const GAP: u32 = 1;
/// The flag of a record whose image read the realtime clock. A test run with it is not reused.
pub(crate) const CLOCK: u32 = 1 << 1;
/// The flag of a record whose image requested system entropy that it did not serve from the stream of its test run
/// (`entropy.rs`).
pub(crate) const ENTROPY: u32 = 1 << 2;
/// The process received native metadata that the validator cannot reproduce.
pub(crate) const UNVERIFIED: u32 = 1 << 3;
/// The image changed an entry of a directory at a time when the tracer could take no sample of the directory.
pub(crate) const UNSAMPLED: u32 = 1 << 4;
/// The image read its whole environment, which holds the paths of its worktree. Linux gives the environment in the
/// variable `environ`, which no hook sees, so subrosa takes it as set there. A subrosa that runs under the trace gives it
/// for the processes of its runs ([`sr_observe`]).
pub(crate) const ENVIRON: u32 = 1 << 5;
/// Code that the image loaded after its start, as a proc macro of rustc, read its whole environment, or asked for its
/// place, or can read the environment with no call that the tracer sees. A read of one variable is an event.
pub(crate) const LOADED: u32 = 1 << 6;
/// Code that the image loaded after its start can have received a native metadata reply that no event marks
/// ([`crate::metadata::LATER`]): one that the validator cannot reproduce, or one through a library of the start, as a
/// proc macro with `-C prefer-dynamic` calls the standard library of rustc.
pub(crate) const UNATTRIBUTED: u32 = 1 << 7;
/// The image learned where its checkout is, or named a path there by its absolute name. A test that did so can give
/// another result in another checkout.
pub(crate) const PLACE: u32 = 1 << 8;
/// The bit of the word of a frame whose writer has not ended its event.
const PENDING: u32 = 1 << 31;
/// The bit of the word of a frame that holds the event of a call before the call ([`intent`]). Its call can have its
/// effect while the frame is pending.
const BEFORE: u32 = 1 << 30;
/// The bytes of one window. A record on a volume with no sparse files has one window, so it takes no more disk.
pub(crate) const WINDOW: u32 = 4 << 20;
/// The most bytes of a record on a volume with sparse files: 64 windows. A sparse file takes only the pages that the
/// events wrote.
pub(crate) const BOUND: u32 = 64 * WINDOW;

/// The most bytes that one allocation of the disk of a record adds past what it had (Linux).
#[cfg(target_os = "linux")]
const CHUNK: u32 = 64 << 10;

/// A record in the memory of the image: its first byte, and its bytes. On Linux also the path of its file, which
/// allocates the disk of the record ahead of its frames.
#[derive(Clone, Copy)]
pub(crate) struct View {
    pub(crate) base: *mut u8,
    pub(crate) size: usize,
    #[cfg(target_os = "linux")]
    pub(crate) path: *const core::ffi::c_char,
}

/// The record of the image, which [`begin`] sets: the first byte of its view, the bytes of the view, and the number of
/// the record, which each new record of the image raises. No record until then.
static BASE: AtomicPtr<u8> = AtomicPtr::new(ptr::null_mut());
static SIZE: AtomicUsize = AtomicUsize::new(0);
static NUMBER: AtomicUsize = AtomicUsize::new(0);
/// The path of the record of the image, and the bytes of it that have their disk (Linux).
#[cfg(target_os = "linux")]
static PATH_OF: AtomicPtr<core::ffi::c_char> = AtomicPtr::new(ptr::null_mut());
#[cfg(target_os = "linux")]
static ALLOCATED: AtomicU32 = AtomicU32::new(0);

impl View {
    /// The record of another image, which `base` maps with `size` bytes. `None` until its image wrote its header.
    ///
    /// # Safety
    ///
    /// `base` maps `size` bytes of a file, writable and shared, which stay mapped while the view is in use.
    #[cfg(unix)]
    pub(crate) unsafe fn other(
        base: *mut u8,
        size: usize,
        #[cfg(target_os = "linux")] path: *const core::ffi::c_char,
    ) -> Option<Self> {
        if size < HEADER as usize {
            return None;
        }
        let view = Self {
            base,
            size,
            #[cfg(target_os = "linux")]
            path,
        };
        let length = view.word(LENGTH).load(Acquire) as usize;
        // SAFETY: the view holds the header, which the image wrote before its length.
        let magic = unsafe { *base.cast::<[u8; 4]>() };
        (magic == MAGIC && (HEADER as usize..=size).contains(&length)).then_some(view)
    }

    /// The word at `at`, a multiple of 4 below the size of the view.
    fn word(self, at: usize) -> &'static AtomicU32 {
        // SAFETY: the view maps `at`, which is aligned for a word. Each writer of the word uses an atomic operation.
        unsafe { AtomicU32::from_ptr(self.base.add(at).cast()) }
    }

    /// Claims the frame of an event of `len` bytes, and returns its offset. The claim writes the word of the frame: `len`,
    /// with [`PENDING`] and `flags`. A writer that finds the word of another frame goes past it by its bytes, so the
    /// frames follow each other with no space. At the bound of the view, the record misses the event.
    fn reserve(self, len: u32, flags: u32) -> Option<usize> {
        let stride = |len: u32| len.checked_add(4)?.checked_next_multiple_of(4);
        let length = self.word(LENGTH);
        let mut at = length.load(Relaxed);
        loop {
            let end = (stride(len).and_then(|stride| at.checked_add(stride)))
                .filter(|&end| at >= HEADER && at.is_multiple_of(4) && len < BEFORE && end as usize <= self.size);
            let Some(end) = end else {
                self.gap();
                return None;
            };
            // The word of the frame is the first byte that a writer writes, so it needs its disk first.
            if !self.allocated(at, end) {
                return None;
            }
            let word = self.word(at as usize);
            match word.compare_exchange(0, len | PENDING | flags, Relaxed, Relaxed) {
                Ok(_) => {
                    // `copy` writes the frame through a raw pointer, and the reader steps over each frame by its length.
                    assert!((1..BEFORE).contains(&len), "a claimed word holds the bytes of an event");
                    assert!(
                        at >= HEADER && at.is_multiple_of(4) && end as usize <= self.size,
                        "a frame is inside the view"
                    );
                    length.fetch_max(end, Relaxed);
                    return Some(at as usize);
                }
                Err(word) => match stride(word & (BEFORE - 1)).and_then(|stride| at.checked_add(stride)) {
                    Some(next) => at = next,
                    None => {
                        self.gap();
                        return None;
                    }
                },
            }
        }
    }

    /// Whether the bytes `at..end` of the record have their disk. Linux takes the disk of a page of a shared mapping
    /// when a process first writes it, and with a full disk or a quota that write ends the process (`SIGBUS`). So the
    /// pages of each frame take their disk through the file first, and a failed allocation is a gap. Each allocation
    /// doubles what the record has, by at most [`CHUNK`] bytes, so the disk holds at most twice the events, or 64 KiB
    /// more. macOS and Windows take the disk at the write-back: a page that a full disk loses reads as zeros, so its
    /// frame has no length.
    #[cfg(target_os = "linux")]
    fn allocated(self, at: u32, end: u32) -> bool {
        let reserved = (self.base == BASE.load(Acquire)).then(|| ALLOCATED.load(Acquire));
        if reserved.is_some_and(|limit| end <= limit) {
            return true;
        }
        let page = super::unix::page();
        let from = reserved.unwrap_or_else(|| at - at % page);
        let grown = from.saturating_add(from.clamp(page, CHUNK));
        let upto = (end.next_multiple_of(page).max(grown)).min(u32::try_from(self.size).unwrap_or(u32::MAX));
        if !super::unix::allocate(self.path, from, upto) {
            self.gap();
            return false;
        }
        if reserved.is_some() {
            ALLOCATED.fetch_max(upto, Release);
        }
        true
    }

    #[cfg(not(target_os = "linux"))]
    fn allocated(self, _: u32, _: u32) -> bool {
        true
    }

    /// Copies `parts` into the frame at `at`, after its word, one after another.
    fn copy(self, at: usize, parts: &[&[u8]]) {
        let mut to = at + 4;
        for part in parts {
            // SAFETY: the frame at `at` belongs to this writer alone, and holds each byte of the parts.
            unsafe { ptr::copy_nonoverlapping(part.as_ptr(), self.base.add(to), part.len()) };
            to += part.len();
        }
    }

    /// Adds one event to the record. Its bytes are `parts` in order, so no caller copies them first. A writer adds the
    /// event of a call after the call, or before a call that it then makes. So when a kill or an exit cuts it, the
    /// process got no answer of the call, and the event is no input.
    pub(crate) fn push<const N: usize>(self, parts: [&[u8]; N]) {
        if let Some((at, len)) = self.frame(parts, 0) {
            self.end(at, len);
        }
    }

    /// Ends the frame at `at`, which this writer claimed for an event of `len` bytes: its word holds the bytes alone.
    fn end(self, at: usize, len: u32) {
        let word = self.word(at);
        assert!(
            word.load(Relaxed) & !BEFORE == len | PENDING,
            "a commit keeps the length of its claim"
        );
        // Release: the bytes of the event are in place before its word.
        word.store(len, Release);
    }

    /// Claims the frame of the event of `parts` with `flags` ([`View::reserve`]) and copies the event, and returns the
    /// offset and the bytes of the frame. An event of no byte has no frame, and an event past the bound of the view is
    /// a gap.
    fn frame<const N: usize>(self, parts: [&[u8]; N], flags: u32) -> Option<(usize, u32)> {
        const { assert!(N <= PARTS) };
        let len = parts.iter().map(|part| part.len()).sum::<usize>();
        let Ok(len) = u32::try_from(len) else {
            self.gap();
            return None;
        };
        let at = (len > 0).then(|| self.reserve(len, flags)).flatten()?;
        self.copy(at, &parts);
        Some((at, len))
    }

    fn gap(self) {
        self.mark(GAP);
    }

    /// Sets `flag` in the flags of the header. Only the first call of each flag writes the word, so a loop of calls costs
    /// one load each, and writes no line of the cache that another thread reads.
    fn mark(self, flag: u32) {
        let flags = self.word(FLAGS);
        if flags.load(Relaxed) & flag != flag {
            flags.fetch_or(flag, Release);
        }
    }
}

fn record() -> Option<View> {
    let base = BASE.load(Acquire);
    (!base.is_null()).then(|| View {
        base,
        size: SIZE.load(Relaxed),
        #[cfg(target_os = "linux")]
        path: PATH_OF.load(Relaxed),
    })
}

/// Makes `view` the record of the image, and writes its header: the record of the process `process`, which started at
/// `start`. One thread runs: as the image starts, or in the child of a fork. On Linux, the first page of the view has
/// its disk.
///
/// # Safety
///
/// `view` maps a new file, writable and shared, which stays mapped while the image runs.
pub(crate) unsafe fn begin(view: View, process: u32, start: u64) {
    // SAFETY: the view holds the header, and no other writer knows the file yet.
    unsafe {
        view.base.cast::<[u8; 4]>().write(MAGIC);
        view.base.add(PROCESS).cast::<[u8; 4]>().write(process.to_le_bytes());
        view.base.add(START).cast::<[u8; 8]>().write(start.to_le_bytes());
    }
    // Release: another image that finds the length finds the header too.
    view.word(LENGTH).store(HEADER, Release);
    NUMBER.fetch_add(1, Relaxed);
    #[cfg(target_os = "linux")]
    {
        PATH_OF.store(view.path.cast_mut(), Relaxed);
        ALLOCATED.store(super::unix::page(), Relaxed);
    }
    SIZE.store(view.size, Relaxed);
    BASE.store(view.base, Release);
}

/// The image drops its record. The child of a fork drops the record of its parent, which it shares: the image writes a
/// record of its own. An image that leaves the trace (`sr_handoff`) drops its own record after its end. Returns that
/// record, which the caller unmaps. One thread runs.
#[cfg(unix)]
pub(crate) fn forget() -> Option<View> {
    let old = record();
    BASE.store(ptr::null_mut(), Release);
    NUMBER.fetch_add(1, Relaxed);
    old
}

/// Adds one event to the record of the image (see [`View::push`]).
pub(crate) fn push<const N: usize>(parts: [&[u8]; N]) {
    if let Some(record) = record() {
        record.push(parts);
    }
}

/// Records the fields that the native call returned, or the exact native error. The path includes its closing NUL.
///
/// # Safety
///
/// On success, `buffer` points to the initialized result of `call` on this host.
pub(crate) unsafe fn metadata(
    call: Option<crate::metadata::Call>,
    (validation, later): (crate::metadata::Validation, bool),
    path: &[u8],
    buffer: *const u8,
    error: i32,
) {
    let mut fields = [0; 188];
    // SAFETY: the caller supplies the successful result of this call.
    match call.and_then(|call| Some((call, unsafe { packed(call, buffer, error, &mut fields) }?))) {
        Some((call, value)) => reply(call, (validation, later), value, path),
        None => unverified(later),
    }
}

/// Gives `fill` one frame for a native directory page. A malformed page publishes a discarded frame.
/// Returns `None` when the recorder cannot reserve the frame.
#[cfg(windows)]
pub(crate) fn directory_page(
    call: crate::metadata::Call,
    later: bool,
    path: &[u8],
    len: usize,
    fill: impl FnOnce(&mut [u8]) -> bool,
) -> Option<bool> {
    if !(82..=crate::metadata::DIRECTORY_BYTES).contains(&len) {
        return None;
    }
    let view = record()?;
    let total = u32::try_from((6 + len).checked_add(path.len())?).ok()?;
    let at = view.reserve(total, 0)?;
    // SAFETY: this writer owns all bytes after the reserved frame word until publication.
    let bytes = unsafe { core::slice::from_raw_parts_mut(view.base.add(at + 4), total as usize) };
    let (head, body) = bytes.split_at_mut(6);
    head[1] = call as u8 | if later { crate::metadata::LATER } else { 0 };
    head[2..].copy_from_slice(
        &u32::try_from(len)
            .expect("a directory page fits in 64 KiB")
            .to_le_bytes(),
    );
    let (page, name) = body.split_at_mut(len);
    name.copy_from_slice(path);
    page.fill(0);
    let valid = fill(page);
    head[0] = if valid { b'm' } else { b'-' };
    view.end(at, total);
    Some(valid)
}

/// Code that the image loaded after its start listed its environment, or can list it with no call that the tracer sees.
/// A variable with an empty name stands for each one.
pub(crate) fn listed() {
    mark(LOADED);
    push([b"e\0"]);
}

/// The image received native metadata that the validator cannot reproduce ([`UNVERIFIED`]), in code that it loaded
/// after its start when `later` holds ([`UNATTRIBUTED`]).
pub(crate) fn unverified(later: bool) {
    mark(if later { UNVERIFIED | UNATTRIBUTED } else { UNVERIFIED });
}

/// Records the first Windows metadata refusal in this image. Each refusal still sets its attribution flags.
#[cfg(windows)]
pub(crate) fn unverified_query(later: bool, query: crate::metadata::FileQuery, path: &[u8]) {
    static EXPLAINED: AtomicBool = AtomicBool::new(false);
    if OWN.load(Relaxed) {
        return;
    }
    let Some(view) = record() else { return };
    view.mark(if later { UNVERIFIED | UNATTRIBUTED } else { UNVERIFIED });
    if !EXPLAINED.swap(true, Relaxed) {
        view.push([
            &[b'g', query.api as u8],
            &query.class.to_le_bytes(),
            &query.status.to_le_bytes(),
            &query.capacity.to_le_bytes(),
            &query.flags.to_le_bytes(),
            path,
            b"\0",
        ]);
    }
}

/// The value of one native reply in `fields`: its initialized fields, or its error in four bytes.
///
/// # Safety
///
/// On success, `buffer` points to the initialized result of `call` on this host.
pub(crate) unsafe fn packed(
    call: crate::metadata::Call,
    buffer: *const u8,
    error: i32,
    fields: &mut [u8; 188],
) -> Option<&[u8]> {
    if error == 0 {
        // SAFETY: the caller supplies the successful result of this call.
        return unsafe { call.copy(buffer, fields) }.map(|value| &*value);
    }
    fields[..4].copy_from_slice(&error.to_le_bytes());
    Some(&fields[..4])
}

/// Adds the metadata event of `value` ([`packed`]) for `path`, which includes its closing NUL. `later` holds for a reply
/// that code which the image loaded after its start received ([`crate::metadata::LATER`]).
pub(crate) fn reply(
    call: crate::metadata::Call,
    (validation, later): (crate::metadata::Validation, bool),
    value: &[u8],
    path: &[u8],
) {
    let len = u8::try_from(value.len()).expect("each native metadata result fits in 188 bytes");
    let operation = call as u8 | if later { crate::metadata::LATER } else { 0 };
    push([&[validation as u8, operation, len], value, path]);
}

/// Records the digest of the reply `text` to `call` for `path` ([`digested`](crate::metadata::digested)).
pub(crate) fn told<const N: usize>(call: crate::metadata::Call, path: &Text<N>, text: &[u8], later: bool) {
    let mut hash = crate::hash::Hasher::new();
    crate::metadata::digested(call, path.as_bytes(), text, |part| hash.update(part));
    let validation = (crate::metadata::Validation::Repeat, later);
    reply(call, validation, &hash.finish(), path.event());
}

/// The record misses an event, so subrosa keeps no result of the run.
pub(crate) fn gap() {
    if let Some(record) = record() {
        record.gap();
    }
}

/// The image read the realtime clock ([`CLOCK`]) or requested system entropy ([`ENTROPY`]): the flag holds for each
/// later reader of the record. A flag needs no event, so the record keeps its bytes however often the image calls. An
/// image of subrosa ([`sr_own`]) sets neither flag.
pub(crate) fn mark(flag: u32) {
    if OWN.load(Relaxed) {
        return;
    }
    if let Some(record) = record() {
        record.mark(flag);
    }
}

/// Whether the image is subrosa, which said so through [`sr_own`].
pub(crate) static OWN: AtomicBool = AtomicBool::new(false);

/// The entry point that a subrosa that this library traces calls first. The realtime clock and the system entropy of
/// subrosa name its records and time its work, and no result of it holds them, so the record of this image takes no
/// [`CLOCK`] and no [`ENTROPY`] from its calls. A child that it starts gets its own flags, and a subrosa gives those of
/// its test cases (`sr_observe`). Risk, which the owner accepted on 2026-11-19: a test whose pass depends only on the
/// timing that subrosa prints can be reused while its inputs do not change. subrosa names each path by its absolute name,
/// so a test that runs it has the mark [`PLACE`]. `version` is the version of observation of that subrosa: another version
/// returns 1 and changes nothing, so each flag stays. Else it returns 0.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn sr_own(version: u64) -> u32 {
    if !same(version) {
        return 1;
    }
    mark(PLACE);
    OWN.store(true, Relaxed);
    0
}

/// Ends the record: each socket of the image that is still open closes ([`super::socket::close_each`]), and the image
/// ends.
pub(crate) fn end() {
    super::socket::close_each();
    push([b"Z"]);
}

/// The version of observation of the subrosa that traces this image, from its settings (`SUBROSA_TRACE_VERSION`). It is
/// 0 before the trace starts.
pub(crate) static VERSION: AtomicU64 = AtomicU64::new(0);

/// Takes the version of the settings from its decimal digits. Returns `false` for another text.
pub(crate) fn versioned(digits: &[u8]) -> bool {
    let version = core::str::from_utf8(digits).ok().and_then(|text| text.parse().ok());
    version.map(|version| VERSION.store(version, Relaxed)).is_some()
}

/// Whether the subrosa of version `version` observes as the one that traces this image.
pub(crate) fn same(version: u64) -> bool {
    version == VERSION.load(Relaxed)
}

/// The tags of the events that a nested subrosa gives ([`observe`]), and those of them that name a path.
const OBSERVED: &[u8] = b"RLSADUWyVKEQ";
// A refused write can name an excluded path. Keep the refusal for the enclosing editor check.
const PATHS: &[u8] = b"RLSADUWyK";

/// A generated Cargo file of a nested run. A different view cannot supply the input of this run.
fn cargo_file(path: &[u8]) -> bool {
    let mut parts = path.rsplit(|&byte| byte == b'/' || cfg!(windows) && byte == b'\\');
    let (Some(file), Some(b"cargo"), Some(view), Some(b"views-v1")) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    !file.is_empty() && view.len() == 32 && view.iter().all(u8::is_ascii_hexdigit)
}

/// The image starts a child under the trace of another subrosa, whose records have the prefix `prefix`: the event `G`.
/// The record misses what the child does until that subrosa gives it, so a prefix that does not fit is a gap.
pub(crate) fn opened(prefix: &[u8]) {
    match prefix.is_empty() || prefix.len() >= PATH || prefix.contains(&0) {
        true => gap(),
        false => push([b"G", prefix, b"\0"]),
    }
}

/// Adds to the record of the image the observations of a child that a subrosa of this image started under its own trace,
/// then the event `O` of the prefix of that trace, which closes its `G` ([`opened`]). `events` is a sequence of events in
/// the form of a record: each a tag of [`OBSERVED`], then one field that ends with a NUL byte. `flags` holds [`CLOCK`]
/// and [`ENTROPY`]. An unverified child passes its metadata replies and write refusals through. Its gap stays open.
/// A path that `skips` leaves out stays out. Else the event takes the form that `skips` gives it, for a call that
/// follows a link at the end of the path, or not. Returns 0 when it added them, 2 for a prefix, events, or flags that a
/// record does not hold, and 3 when the image has no record. It adds nothing unless it returns 0.
fn observe(
    prefix: &[u8],
    events: &[u8],
    flags: u32,
    skips: impl Fn(&mut Text<PATH>, bool) -> bool,
    serves: impl Fn(&[u8]) -> bool,
) -> u32 {
    use crate::metadata::Call;
    /// Gives `take` the tag and the field of each event of `rest`. `false` at the first byte that is no such event.
    fn each(mut rest: &[u8], mut take: impl FnMut(&[u8], Option<&[u8]>)) -> bool {
        while let Some((&tag, after)) = rest.split_first() {
            let metadata = crate::metadata::Validation::of(tag).is_some();
            let after = if metadata {
                let Some((_, _, _, path)) = crate::metadata::Call::split(after) else {
                    return false;
                };
                path
            } else if OBSERVED.contains(&tag) {
                after
            } else {
                return false;
            };
            let Some(end) = after.iter().position(|&byte| byte == 0) else {
                return false;
            };
            if end == 0 || end >= PATH {
                return false;
            }
            take(
                &rest[..rest.len() - after.len() + end + 1],
                (metadata || PATHS.contains(&tag)).then_some(&after[..end]),
            );
            rest = &after[end + 1..];
        }
        true
    }
    let whole = !prefix.is_empty() && prefix.len() < PATH && !prefix.contains(&0);
    let places = ENVIRON | LOADED;
    if !whole || flags & !(CLOCK | ENTROPY | UNVERIFIED | UNSAMPLED | places) != 0 || !each(events, |_, _| {}) {
        return 2;
    }
    let Some(record) = record() else {
        return 3;
    };
    each(events, |event, path| {
        let metadata = crate::metadata::Validation::of(event[0]).is_some();
        if flags & UNVERIFIED != 0 && !metadata && event[0] != b'V' {
            return;
        }
        if (metadata || matches!(event[0], b'R' | b'S'))
            && let Some(file) = path.filter(|file| cargo_file(file))
        {
            if serves(file) {
                record.push([event]);
            } else {
                record.gap();
            }
        } else if let Some(path) = path {
            let call = metadata
                .then(|| Call::split(&event[1..]).map(|(call, ..)| call))
                .flatten();
            let link = matches!(call, Some(Call::Lstat | Call::Lstatx | Call::Reparse | Call::Link));
            let mut place = Text::new();
            if place.push(path) && !skips(&mut place, !link && event[0] != b'y') {
                record.push([&event[..event.len() - path.len() - 1], place.event()]);
            }
        } else {
            record.push([event]);
        }
    });
    // What the processes of the run learned of where they run holds for this image too, also from a partial trace.
    if flags & (UNSAMPLED | places) != 0 {
        record.mark(flags & (UNSAMPLED | places));
    }
    if flags & UNVERIFIED != 0 {
        // A partial trace supplies witnessed replies and leaves its G open.
        return 0;
    }
    for flag in [CLOCK, ENTROPY] {
        if flags & flag != 0 {
            record.mark(flag);
        }
    }
    record.push([b"O", prefix, b"\0"]);
    0
}

/// The entry point of a nested subrosa that this library traces: [`observe`] for the child under the trace of the
/// prefix of `prefix_len` bytes at `prefix`, with the `events_len` bytes at `events`, and `flags`. `version` is the
/// version of observation of that subrosa: another version returns 1 and adds nothing, so the gap of the child stays.
/// Each integer is of the host, little-endian on each host of the tracer.
///
/// # Safety
///
/// `prefix` and `events` each point to that many readable bytes, or are null with a length of 0.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn sr_observe(
    version: u64,
    prefix: *const u8,
    prefix_len: u64,
    events: *const u8,
    events_len: u64,
    flags: u32,
) -> u32 {
    if !same(version) {
        return 1;
    }
    let bytes = |at: *const u8, len: u64| -> Option<&[u8]> {
        let len = usize::try_from(len).ok()?;
        match len {
            0 => Some(&[]),
            // SAFETY: the caller gives `len` readable bytes at `at`.
            _ => (!at.is_null()).then(|| unsafe { core::slice::from_raw_parts(at, len) }),
        }
    };
    let (Some(prefix), Some(events)) = (bytes(prefix, prefix_len), bytes(events, events_len)) else {
        return 2;
    };
    #[cfg(unix)]
    let (skips, serves) = (super::unix::skips, super::unix::serves);
    #[cfg(windows)]
    let (skips, serves) = (super::windows::skips, super::windows::serves);
    observe(prefix, events, flags, skips, serves)
}

/// The event of a call that can write a path, or start a process: its frame holds the event before the call, and its
/// tag and its word come after it. So a kill or an exit inside the call leaves a frame with [`PENDING`] and [`BEFORE`].
/// subrosa counts such a write (`W`) as done, and keeps no result of the run for each other tag.
#[must_use]
pub(crate) struct Intent {
    record: View,
    number: usize,
    at: usize,
    len: u32,
}

/// Reserves the frame of the event of `parts`, whose first byte is a tag that [`Intent::commit`] replaces, and copies
/// the event. `None` with no record, or at its bound.
pub(crate) fn intent<const N: usize>(parts: [&[u8]; N]) -> Option<Intent> {
    let record = record()?;
    let (at, len) = record.frame(parts, BEFORE)?;
    Some(Intent {
        record,
        number: NUMBER.load(Relaxed),
        at,
        len,
    })
}

impl Intent {
    /// The bytes of the event after its tag, which the caller can write again before it commits.
    pub(crate) fn body(&mut self) -> &mut [u8] {
        // SAFETY: the frame belongs to this intent alone, and holds `len` bytes after its word.
        unsafe { core::slice::from_raw_parts_mut(self.record.base.add(self.at + 5), self.len as usize - 1) }
    }

    /// Ends the event with the tag `tag`. `-` is no event: the call changed nothing. In the child of a fork, the image
    /// has a record of its own, so the event of the parent stays with the parent.
    pub(crate) fn commit(self, tag: u8) {
        if NUMBER.load(Relaxed) != self.number {
            return;
        }
        self.record.copy(self.at, &[&[tag]]);
        self.record.end(self.at, self.len);
    }
}
