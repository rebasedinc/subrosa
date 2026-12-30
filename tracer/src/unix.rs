//! C library hooks for Linux and macOS.

use super::entropy;
#[cfg(target_os = "macos")]
use super::macho;
use super::names;
use super::record::{self, PATH, Shared, TOKEN, Text, gap, opened, push};
use super::socket::{self, ADDRESS, AF_INET, AF_INET6};

use core::{
    cell::UnsafeCell,
    ffi::{CStr, VaList, c_char, c_int, c_uint, c_void},
    ptr,
    sync::atomic::{
        AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{AcqRel, Acquire, Relaxed, Release},
        fence,
    },
};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    // SAFETY: `abort` has no precondition.
    unsafe { abort() }
}

// The unwind tables of the precompiled `core` name the unwind personality of Rust, which the C library of the host does
// not define. The tracer never unwinds (`panic=abort`), so a hidden name with no code satisfies each reference, and the
// loader of each process looks for none.
#[cfg(target_os = "linux")]
core::arch::global_asm!(
    ".globl rust_eh_personality",
    ".hidden rust_eh_personality",
    ".set rust_eh_personality, 0"
);

#[cfg(target_os = "linux")]
mod host {
    use core::ffi::c_int;

    pub(crate) const PRELOAD: &[u8] = b"LD_PRELOAD";
    pub(crate) const EINPROGRESS: c_int = 115;
    pub(crate) const MONOTONIC: c_int = 1;
    /// The clock that stamps a change of a file: `CLOCK_REALTIME_COARSE`.
    pub(crate) const STAMP: c_int = 5;
    pub(crate) const AT_FDCWD: c_int = -100;
    pub(crate) type Device = u64;
    pub(crate) const AT_EMPTY_PATH: c_int = 0x1000;
    pub(crate) const O_CREAT: c_int = 0o100;
    pub(crate) const O_EXCL: c_int = 0o200;
    pub(crate) const O_TRUNC: c_int = 0o1000;
    pub(crate) const O_CLOEXEC: c_int = 0o2_000_000;
    pub(crate) const O_DIRECTORY: c_int = if cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
        0o40_000
    } else {
        0o200_000
    };
    pub(crate) const MAP_PRIVATE_ANONYMOUS: c_int = 0x22;
    pub(crate) const ENOSYS: c_int = 38;
    pub(crate) const ENAMETOOLONG: c_int = 36;
    pub(crate) const ELOOP: c_int = 40;
    pub(crate) const RTLD_NOLOAD: c_int = 4;
    pub(crate) const GLOB_ALTDIRFUNC: c_int = 1 << 9;
    pub(crate) const GLOB_ABORTED: c_int = 2;
    /// The bytes of the headers and notes of a program that the route reads (see `supervised`).
    pub(crate) const ELF: usize = crate::elf::BYTES;

    /// Whether an open with `flags` takes a mode after them: one that creates a file, or one of an unnamed file
    /// (`__O_TMPFILE`), as `__OPEN_NEEDS_MODE` of glibc decides.
    pub(crate) const fn moded(flags: c_int) -> bool {
        const TMPFILE: c_int = 0o20_000_000;
        flags & O_CREAT != 0 || flags & TMPFILE == TMPFILE
    }

    /// Whether the clock `id` gives no time of day: a monotonic clock, a boot clock, or the CPU clock of a process or a
    /// thread. A negative ID names a CPU clock, unless its low bits are 3: then it names the clock of a descriptor, which
    /// can be a clock of the time of day. Each other ID can give the time of day.
    pub(crate) const fn steady(id: c_int) -> bool {
        match id {
            1..=4 | 6 | 7 | 9 => true,
            id if id < 0 => id & 7 != 3,
            _ => false,
        }
    }
}

#[cfg(target_os = "macos")]
mod host {
    use core::ffi::c_int;

    pub(crate) const PRELOAD: &[u8] = b"DYLD_INSERT_LIBRARIES";
    pub(crate) const EINPROGRESS: c_int = 36;
    pub(crate) const MONOTONIC: c_int = 6;
    /// The clock that stamps a change of a file: `CLOCK_REALTIME`.
    pub(crate) const STAMP: c_int = 0;
    pub(crate) const AT_FDCWD: c_int = -2;
    pub(crate) type Device = i32;
    pub(crate) const AT_EMPTY_PATH: c_int = 0x400;
    pub(crate) const O_CREAT: c_int = 0x200;
    pub(crate) const O_EXCL: c_int = 0x800;
    pub(crate) const O_TRUNC: c_int = 0x400;
    pub(crate) const O_CLOEXEC: c_int = 0x0100_0000;
    pub(crate) const O_DIRECTORY: c_int = 0x0010_0000;
    /// Opens a directory that the process can enter and cannot list.
    pub(crate) const O_SEARCH: c_int = 0x4000_0000 | O_DIRECTORY;
    pub(crate) const MAP_PRIVATE_ANONYMOUS: c_int = 0x1002;
    pub(crate) const ENOSYS: c_int = 78;
    pub(crate) const ENAMETOOLONG: c_int = 63;
    pub(crate) const ELOOP: c_int = 62;
    pub(crate) const RTLD_NOLOAD: c_int = 0x10;
    pub(crate) const GLOB_ALTDIRFUNC: c_int = 0x40;
    pub(crate) const GLOB_ABORTED: c_int = -2;
    pub(crate) const F_GETPATH: c_int = 50;
    pub(crate) const AT_REALDEV: c_int = 0x200;
    /// macOS routes no program (see `supervised`).
    pub(crate) const ELF: usize = 0;

    /// Whether an open with `flags` takes a mode after them: one that creates a file.
    pub(crate) const fn moded(flags: c_int) -> bool {
        flags & O_CREAT != 0
    }

    /// Whether the clock `id` gives no time of day: a monotonic clock, an uptime clock, or the CPU clock of a process or
    /// a thread. Each other ID can give the time of day.
    pub(crate) const fn steady(id: c_int) -> bool {
        matches!(id, 4 | 5 | 6 | 8 | 9 | 12 | 16)
    }
}

use crate::{
    metadata::{Call, NAMES, PROVENANCE, RIGHTS, Validation, part},
    record::told,
};

/// A hook `$name` that calls `$hook` with the arguments of the call and then the address that the call returns to,
/// which `$x86` or `$arm` holds: the argument register after the last argument of the function. The hook returns to
/// that address itself.
macro_rules! asking {
    ($(#[$attribute:meta])* $name:ident => $hook:ident, $x86:literal, $arm:literal) => {
        $(#[$attribute])*
        #[cfg(target_arch = "x86_64")]
        #[unsafe(naked)]
        unsafe extern "C" fn $name() {
            core::arch::naked_asm!(concat!("mov ", $x86, ", [rsp]"), "jmp {hook}", hook = sym $hook);
        }

        $(#[$attribute])*
        #[cfg(target_arch = "aarch64")]
        #[unsafe(naked)]
        unsafe extern "C" fn $name() {
            core::arch::naked_asm!(concat!("mov ", $arm, ", x30"), "b {hook}", hook = sym $hook);
        }
    };
}

/// Defines each hook that forwards its call one time and records the paths of the call. An entry gives the function of
/// the C library, the result of a call that succeeded, and the recorder with its paths ([`written`], [`made`] or
/// [`scanned`]).
macro_rules! hooks {
    ($(
        $(#[$attribute:meta])*
        $name:ident($($argument:ident: $type:ty),+) -> $ok:pat => $record:ident($paths:expr);
    )+) => {$(
        $(#[$attribute])*
        #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
        unsafe extern "C" fn $name($($argument: $type),+) -> c_int {
            type Next = unsafe extern "C" fn($($type),+) -> c_int;
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            const NAME: &CStr =
                // SAFETY: an identifier holds no NUL byte, and `concat!` adds one at the end.
                unsafe { CStr::from_bytes_with_nul_unchecked(concat!(stringify!($name), "\0").as_bytes()) };
            // SAFETY: the type is that of the function, and the caller keeps its contract.
            $record($paths, |result| matches!(result, $ok), || unsafe {
                call(&NEXT, NAME, -1, |next: Next| next($($argument),+))
            })
        }
    )+};
}

/// Defines each hook that reads an extended attribute into a buffer of its caller, and records the reply ([`attribute`]).
/// An entry gives the function of the C library with its buffer, the file, whether the call follows a link at the end of
/// its path, and the name of the attribute, which is null for the names of all attributes.
macro_rules! attributes {
    ($(
        $(#[$attribute:meta])*
        $name:ident($($argument:ident: $type:ty),+; $value:ident, $size:ident $(; $($option:ident: $of:ty),+)?)
            => $file:expr, $follow:expr, $key:expr;
    )+) => {$(
        $(#[$attribute])*
        #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
        unsafe extern "C" fn $name(
            $($argument: $type,)+ $value: *mut c_void, $size: usize $($(, $option: $of)+)?
        ) -> isize {
            type Next = unsafe extern "C" fn($($type,)+ *mut c_void, usize $($(, $of)+)?) -> isize;
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            const NAME: &CStr =
                // SAFETY: an identifier holds no NUL byte, and `concat!` adds one at the end.
                unsafe { CStr::from_bytes_with_nul_unchecked(concat!(stringify!($name), "\0").as_bytes()) };
            // SAFETY: the type is that of the function. The caller and the tracer each give a buffer of `$size` bytes.
            attribute($file, $follow, $key, ($value, $size), |$value, $size| unsafe {
                call(&NEXT, NAME, -1, |next: Next| next($($argument,)+ $value, $size $($(, $option)+)?))
            })
        }
    )+};
}

use host::{
    AT_EMPTY_PATH, AT_FDCWD, Device, EINPROGRESS, ELF, ELOOP, ENAMETOOLONG, ENOSYS, GLOB_ABORTED, GLOB_ALTDIRFUNC,
    MAP_PRIVATE_ANONYMOUS, O_CLOEXEC, O_CREAT, O_DIRECTORY, O_EXCL, O_TRUNC, PRELOAD, RTLD_NOLOAD, moded,
};

/// `AT_SYMLINK_NOFOLLOW`: the call takes a link at the end of its path, and not the file that the link names.
const NOFOLLOW: c_int = if cfg!(target_os = "macos") { 0x20 } else { 0x100 };
const EFAULT: c_int = 14;
const O_WRONLY: c_int = 1;
const O_RDWR: c_int = 2;
const RTLD_LAZY: c_int = 1;
const F_GETFL: c_int = 3;
const O_ACCMODE: c_int = 3;
const EPERM: c_int = 1;
const ENOENT: c_int = 2;
const EACCES: c_int = 13;
const EROFS: c_int = 30;
const ENOTDIR: c_int = 20;
const EEXIST: c_int = 17;
const EINVAL: c_int = 22;
const ERANGE: c_int = 34;
const ENOTEMPTY: c_int = if cfg!(target_os = "macos") { 66 } else { 39 };
const PROT_READ_WRITE: c_int = 3;
const F_OK: c_int = 0;
const X_OK: c_int = 1;
const AF_UNIX: u16 = 1;
/// The variable that names subrosa to the tracer. On Linux, the tracer starts subrosa in place of each program that loads no
/// tracer, and on macOS in place of a launcher of the developer tools.
const SUPERVISOR: &[u8] = b"SUBROSA_TRACE_SUPERVISOR";
/// The variable that names the AppArmor profiles that confine a program, one on each line (Linux).
#[cfg(target_os = "linux")]
const CONFINED: &[u8] = b"SUBROSA_TRACE_CONFINED";
const SERVE: &[u8] = b"SUBROSA_TRACE_SERVE";
const LOADER: &[u8] = b"SUBROSA_TRACE_LOADER";
/// The variable that names the package of a run of a build script in the store, one prefix on each line.
const SOURCE: &[u8] = b"SUBROSA_TRACE_SOURCE";
/// The private workspace of a draft build script.
const DRAFT: &[u8] = b"SUBROSA_TRACE_DRAFT";
/// The variable of the checkout of a test, one prefix on each line ([`inside`]).
const CHECKOUT: &[u8] = b"SUBROSA_TRACE_CHECKOUT";
const DOCUMENT: &[u8] = b"SUBROSA_TRACE_DOCUMENT";
/// The variable that names the variables of the shell and of the root `[env]` that the run of a build script lacks, each
/// with a line break.
const LACKED: &[u8] = b"SUBROSA_TRACE_LACKED";
/// The variable of the key of the entropy of a test run (`entropy.rs`).
const ENTROPY: &[u8] = b"SUBROSA_TRACE_ENTROPY";
/// The variable of the settings with which subrosa starts in the place of a compiler ([`compiles`]).
const PROGRAMS: &[u8] = b"SUBROSA_TRACE_PROGRAMS";

// The calls that this library makes and does not take the place of.
#[cfg_attr(target_os = "linux", link(name = "c"))]
#[cfg_attr(target_os = "macos", link(name = "System"))]
unsafe extern "C" {
    fn abort() -> !;
    fn kill(pid: c_int, signal: c_int) -> c_int;
    #[cfg(target_os = "macos")]
    fn dlclose(handle: *mut c_void) -> c_int;
    fn getpid() -> c_int;
    fn mmap(address: *mut c_void, len: usize, protection: c_int, flags: c_int, fd: c_int, offset: i64) -> *mut c_void;
    #[cfg(target_os = "linux")]
    fn madvise(address: *mut c_void, len: usize, advice: c_int) -> c_int;
    #[cfg(target_os = "linux")]
    fn flock(fd: c_int, operation: c_int) -> c_int;
    fn munmap(address: *mut c_void, len: usize) -> c_int;
    fn ftruncate(fd: c_int, len: i64) -> c_int;
    fn lseek(fd: c_int, offset: i64, whence: c_int) -> i64;
    fn getrlimit(resource: c_int, limit: *mut u64) -> c_int;
    fn read(fd: c_int, buffer: *mut c_void, count: usize) -> isize;
    #[cfg(target_os = "linux")]
    fn fallocate(fd: c_int, mode: c_int, offset: i64, len: i64) -> c_int;
    #[cfg(target_os = "macos")]
    fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buffer: *mut c_void, size: c_int) -> c_int;
    #[cfg(any(target_os = "macos", subrosa_musl))]
    fn pthread_atfork(
        prepare: Option<unsafe extern "C" fn()>,
        parent: Option<unsafe extern "C" fn()>,
        child: Option<unsafe extern "C" fn()>,
    ) -> c_int;
    /// The function behind `pthread_atfork` of glibc, which also takes the handle of the library of the handlers.
    /// Before glibc 2.34, no shared library exports `pthread_atfork`: `libc_nonshared.a` gives it as a call of this
    /// function.
    #[cfg(all(target_os = "linux", not(subrosa_musl)))]
    fn __register_atfork(
        prepare: Option<unsafe extern "C" fn()>,
        parent: Option<unsafe extern "C" fn()>,
        child: Option<unsafe extern "C" fn()>,
        library: *mut c_void,
    ) -> c_int;
    #[cfg(target_os = "linux")]
    fn __errno_location() -> *mut c_int;
    #[cfg(target_os = "linux")]
    fn getauxval(kind: core::ffi::c_ulong) -> core::ffi::c_ulong;
    #[cfg(target_os = "linux")]
    static mut environ: *const *const c_char;
    #[cfg(target_os = "macos")]
    fn __error() -> *mut c_int;
    #[cfg(target_os = "macos")]
    fn _NSGetEnviron() -> *mut *const *const c_char;
    #[cfg(target_os = "macos")]
    fn _NSGetExecutablePath(buffer: *mut c_char, size: *mut u32) -> c_int;
    #[cfg(target_os = "macos")]
    fn _dyld_image_count() -> u32;
    #[cfg(target_os = "macos")]
    fn _dyld_get_image_header(index: u32) -> *const c_void;
    #[cfg(target_os = "macos")]
    fn _dyld_get_image_name(index: u32) -> *const c_char;
    #[cfg(target_os = "macos")]
    fn _dyld_shared_cache_contains_path(path: *const c_char) -> bool;
    fn fcntl(fd: c_int, command: c_int, ...) -> c_int;
    fn fileno(stream: *mut c_void) -> c_int;
    fn dirfd(dir: *mut c_void) -> c_int;
    fn getsockname(fd: c_int, address: *mut c_void, len: *mut u32) -> c_int;
    fn getpeername(fd: c_int, address: *mut c_void, len: *mut u32) -> c_int;
    fn getsockopt(fd: c_int, level: c_int, option: c_int, value: *mut c_void, len: *mut u32) -> c_int;
    #[cfg(target_os = "macos")]
    fn atexit(function: unsafe extern "C" fn()) -> c_int;
}

/// What an image knows of its trace.
struct State {
    /// The record of the image: `<prefix><name>`.
    record: Text<PATH>,
    /// The token of the image: the name of its record.
    token: Text<TOKEN>,
    /// Private settings, loaded once per image.
    prefix: Text<PATH>,
    skip: Text<{ PATH * 4 }>,
    source: Text<PATH>,
    /// The saved document whose actual reads make the draft incomplete.
    document: Option<crate::metadata::Identity>,
    document_setting: Text<50>,
    draft: Text<PATH>,
    lacked: Text<PATH>,
    checkout: Text<PATH>,
    serve: Text<PATH>,
    preload: Text<PATH>,
    supervisor: Text<PATH>,
    #[cfg(target_os = "linux")]
    confined: Text<PATH>,
    script: bool,
    programs: Text<PATH>,
    entropy: Text<96>,
    /// The stream of the entropy of the image, or none: the image serves no request.
    stream: Option<entropy::Stream>,
    /// The hash of the package that the image builds ([`keys`]).
    package: u64,
    pid: c_int,
}

static STATE: Shared<State> = Shared(UnsafeCell::new(State {
    record: Text::new(),
    token: Text::new(),
    prefix: Text::new(),
    skip: Text::new(),
    source: Text::new(),
    draft: Text::new(),
    lacked: Text::new(),
    checkout: Text::new(),
    document: None,
    document_setting: Text::new(),
    serve: Text::new(),
    preload: Text::new(),
    supervisor: Text::new(),
    #[cfg(target_os = "linux")]
    confined: Text::new(),
    script: false,
    programs: Text::new(),
    entropy: Text::new(),
    stream: None,
    package: 0,
    pid: 0,
}));

/// Whether the image traces: [`UNSET`], [`STARTING`], [`TRACING`], or [`OFF`].
static STATUS: AtomicU8 = AtomicU8::new(UNSET);
const UNSET: u8 = 0;
const STARTING: u8 = 1;
const TRACING: u8 = 2;
const OFF: u8 = 3;

/// The number of the next child of the image.
static NEXT: AtomicU32 = AtomicU32::new(0);
/// The number of the child of the fork that runs.
static FORKED: AtomicU32 = AtomicU32::new(0);

/// The state of the image, once it traces. Calls before library initialization completes record nothing. The C
/// library calls some functions before it can support tracing.
fn tracing() -> Option<&'static State> {
    // SAFETY: the state does not change once the image traces (see `Shared`).
    (STATUS.load(Acquire) == TRACING).then(|| unsafe { &*STATE.0.get() })
}

/// Starts the trace as the library loads. Initializers run on one thread.
fn load(env: *const *const c_char) {
    if STATUS.compare_exchange(UNSET, STARTING, AcqRel, Acquire).is_ok() {
        // SAFETY: only this thread writes the code, and no hook reads it before the status changes.
        START.store(Code::start(unsafe { &mut *CODE.0.get() }), Release);
        // SAFETY: only this thread writes the state, and no thread reads it before the status changes.
        let traced = start(unsafe { &mut *STATE.0.get() }, env);
        STATUS.store(if traced { TRACING } else { OFF }, Release);
        libraries(env);
        MAPPED.store(true, Relaxed);
    }
}

/// Whether `path` is below a directory of the system that holds its libraries.
fn of_system(path: &[u8]) -> bool {
    const SYSTEM: &[&[u8]] = if cfg!(target_os = "macos") {
        &[b"/usr/lib/", b"/System/"]
    } else {
        &[b"/lib/", b"/lib64/", b"/usr/lib/", b"/usr/lib64/"]
    };
    SYSTEM.iter().any(|dir| path.starts_with(dir))
}

/// Records each library that the loader mapped for the program, as [`loading`] records that of a `dlopen`, then what it
/// looks for first ([`searched`]). The loader opened these files before the image traced. A library of the system has
/// its own tag (`i`), because only a test takes it as an input.
#[cfg(target_os = "linux")]
fn libraries(env: *const *const c_char) {
    elf::libraries(|name| {
        if let Some(path) = library(name) {
            path_event(if of_system(path) { b'i' } else { b'R' }, AT_FDCWD, name);
        }
    });
    searched(env);
}

/// The fourth word of a Mach-O header identifies the program (`MH_EXECUTE`). Inserted libraries can precede it.
#[cfg(target_os = "macos")]
fn main_image(header: *const c_void) -> bool {
    // SAFETY: dyld gave the header of a loaded image.
    unsafe { *header.cast::<u32>().add(3) == 2 }
}

/// Records each library that the loader mapped for the program, as [`loading`] records that of a `dlopen`, and each
/// place where the loader looks for it first. The loader opened these files before the image traced. A file that comes
/// to an earlier place takes the place of the library at the next start, and so does a new target of a link. One cache
/// holds the libraries of the system, so the version of the system stands for them (`i`).
#[cfg(target_os = "macos")]
fn libraries(env: *const *const c_char) {
    /// The load command of a directory of the run path: `LC_RPATH`.
    const RUN_PATH: [u32; 1] = [0x8000_001c];
    /// The most images outside the system. A program with more of them is a gap.
    const IMAGES: usize = 1024;
    fn parent(file: &[u8]) -> &[u8] {
        &file[..file.iter().rposition(|&byte| byte == b'/').unwrap_or(0)]
    }
    /// The directory that the token at the start of `path` names in `image`, and the rest of `path`.
    fn expanded<'p>(path: &'p [u8], image: &'p [u8], program: &'p [u8]) -> (&'p [u8], &'p [u8]) {
        let below = |token: &[u8], image| path.strip_prefix(token).map(|rest| (parent(image), rest));
        (below(b"@loader_path", image).or_else(|| below(b"@executable_path", program))).unwrap_or((b"", path))
    }
    push([b"i/System/Library/CoreServices/SystemVersion.plist\0"]);
    let mut own = [(b"".as_slice(), ptr::null()); IMAGES];
    let (mut len, mut program) = (0, b"".as_slice());
    // SAFETY: `_dyld_image_count` has no precondition.
    for index in 0..unsafe { _dyld_image_count() } {
        // SAFETY: no image unloads while the first initializers run, so the loader keeps each header and each name, which
        // ends with a NUL byte.
        let (name, header) = unsafe { (_dyld_get_image_name(index), _dyld_get_image_header(index)) };
        // SAFETY: as above.
        let path = unsafe { CStr::from_ptr(name) }.to_bytes();
        if of_system(path) {
            continue;
        }
        let Some(image) = own.get_mut(len) else {
            return gap();
        };
        *image = (path, header);
        len += 1;
        if main_image(header) {
            program = path;
        }
        path_event(b'R', AT_FDCWD, name);
    }
    let own = &own[..len];
    // Records what is at the path of `parts`. Returns whether the loader took that file: it gives an image its real path,
    // and passes over a file that is no image of the host.
    let taken = |parts: [&[u8]; 4]| {
        let mut path = Text::<PATH>::new();
        if !parts.iter().all(|part| path.push(part)) {
            gap();
            return false;
        }
        if of_system(path.as_bytes()) {
            // SAFETY: the path ends with a NUL byte.
            return unsafe { _dyld_shared_cache_contains_path(path.as_ptr()) };
        }
        let mut real = Text::<PATH>::new();
        // SAFETY: the path ends with a NUL byte, and this call alone owns the descriptor.
        unsafe {
            let file = real::open(path.as_ptr(), O_CLOEXEC, 0);
            if file < 0 {
                looked(AT_FDCWD, path.as_ptr(), false);
                return false;
            }
            dir_of(file, &mut real);
            real::close(file);
        }
        path_event(b'R', AT_FDCWD, path.as_ptr());
        own.iter().any(|&(image, _)| image == real.as_bytes())
    };
    let first = [b"DYLD_LIBRARY_PATH".as_slice(), b"DYLD_FRAMEWORK_PATH"].map(|name| find(env, name));
    let last = [
        find(env, b"DYLD_FALLBACK_LIBRARY_PATH").unwrap_or(b"/usr/local/lib"),
        find(env, b"DYLD_FALLBACK_FRAMEWORK_PATH").unwrap_or(b"/Library/Frameworks"),
    ];
    let search = |name: &[u8], image| {
        let file = name.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
        // The loader looks for a framework with the path below its directory: `Name.framework/Versions/A/Name`.
        let framework =
            (name.windows(file.len() + 11)).position(|part| part.strip_prefix(file) == Some(b".framework/"));
        let (kind, file) = framework.map_or((0, file), |at| (1, &name[at..]));
        let listed = |dirs: &[u8]| {
            (dirs.split(|&byte| byte == b':')).any(|dir| !dir.is_empty() && taken([dir, b"/", file, b""]))
        };
        if first[kind].is_some_and(listed) {
            return;
        }
        let mut found = false;
        if let Some(rest) = name.strip_prefix(b"@rpath/") {
            // The loader takes the run paths of the images that led to the library. No image names them.
            for &(image, header) in own {
                let each = |dir: &[u8]| {
                    let (base, dir) = expanded(dir, image, program);
                    found |= taken([base, dir, b"/", rest]);
                    false
                };
                // SAFETY: the loader gave the header of this image.
                unsafe { names(header, &RUN_PATH, each) };
            }
        } else {
            let (base, rest) = expanded(name, image, program);
            found = taken([base, rest, b"", b""]);
        }
        if !found {
            listed(last[kind]);
        }
    };
    for &(image, header) in own {
        let each = |name: &[u8]| {
            // The loader looks for a library of the system only in the directories of these variables.
            if first.iter().any(Option::is_some) || !of_system(name) {
                search(name, image);
            }
            false
        };
        // SAFETY: the loader gave the header of this image.
        if unsafe { names(header, &LIBRARIES, each) }.is_none() {
            gap();
        }
    }
}

/// The path of a library of the start, from the name that the loader gives it. The vDSO has a name with no directory, and
/// gives none. The library of a tracer gives none either, because its link has a new name in each run.
#[cfg(target_os = "linux")]
fn library(name: *const c_char) -> Option<&'static [u8]> {
    // SAFETY: the loader keeps the name of each object of the start, which ends with a NUL byte.
    let path = unsafe { CStr::from_ptr(name) }.to_bytes();
    (path.contains(&b'/') && bootstrap(path).is_none()).then_some(path)
}

/// Records what is at the name of each library of the start in each directory that the loader searches before its cache:
/// those of `LD_LIBRARY_PATH`, and of the run path of each object. A file that comes into an earlier directory takes the
/// place of a library at the next start. A directory with a token other than `$ORIGIN` is a gap.
#[cfg(target_os = "linux")]
fn searched(env: *const *const c_char) {
    let search = |origin: &[u8], dirs: &[u8]| {
        for dir in dirs.split(|&byte| matches!(byte, b':' | b';')) {
            // An empty name is the working directory.
            let (base, rest) = match dir.strip_prefix(b"$ORIGIN").or_else(|| dir.strip_prefix(b"${ORIGIN}")) {
                Some(rest) => (origin, rest),
                None if dir.is_empty() => (&b"."[..], dir),
                None => (&b""[..], dir),
            };
            let mut path = Text::<PATH>::new();
            if rest.contains(&b'$') || ![base, rest, b"/"].iter().all(|part| path.push(part)) {
                gap();
                continue;
            }
            // The store and the sysroot hold no input, so a run with no other directory costs no lookup.
            if tracing().is_none_or(|state| skipped(state, &mut path, true)) {
                continue;
            }
            let len = path.len();
            let mut look = |file: &[u8]| {
                path.truncate(len);
                match path.push(file) {
                    // SAFETY: the path ends with a NUL byte.
                    true => looked(
                        AT_FDCWD,
                        path.as_ptr(),
                        unsafe { real::access(path.as_ptr(), F_OK) } == 0,
                    ),
                    false => gap(),
                }
            };
            // glibc first looks there for a library of the features of the processor.
            look(b"glibc-hwcaps");
            elf::libraries(|name| {
                if let Some(path) = library(name) {
                    look(path.rsplit(|&byte| byte == b'/').next().unwrap_or_default());
                }
            });
        }
    };
    elf::run_paths(|object, dirs| {
        let mut path = Text::<PATH>::new();
        match object {
            b"" => target(c"/proc/self/exe".as_ptr(), &mut path),
            _ => path.push(object),
        };
        let dir = path.as_bytes().iter().rposition(|&byte| byte == b'/');
        search(&path.as_bytes()[..dir.unwrap_or(0)], dirs);
    });
    if let Some(dirs) = strings(env).find_map(|entry| entry.strip_prefix(b"LD_LIBRARY_PATH="))
        && !dirs.is_empty()
    {
        search(b"", dirs);
    }
}

// glibc passes its startup vector directly. Its libc may not yet have published environ.
#[cfg(all(target_os = "linux", not(subrosa_musl)))]
extern "C" fn initialize(_: c_int, _: *const *const c_char, env: *const *const c_char) {
    load(env);
}

#[cfg(all(target_os = "linux", not(subrosa_musl)))]
#[used]
#[unsafe(link_section = ".init_array")]
static LOAD: extern "C" fn(c_int, *const *const c_char, *const *const c_char) = initialize;

#[cfg(any(target_os = "macos", subrosa_musl))]
extern "C" fn initialize() {
    load(environment());
}

#[cfg(any(target_os = "macos", subrosa_musl))]
#[used]
#[cfg_attr(target_os = "macos", unsafe(link_section = "__DATA,__mod_init_func"))]
#[cfg_attr(subrosa_musl, unsafe(link_section = ".init_array"))]
static LOAD: extern "C" fn() = initialize;

#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".fini_array")]
static END: unsafe extern "C" fn() = end;

struct Loader<'a> {
    prefix: &'a [u8],
    token: &'a [u8],
    kept: Option<usize>,
}

/// The first library is a link named `<prefix>.sr-<token>`. A caller can supply its own list,
/// which follows the colon byte for byte. A plus sign marks an explicitly empty list.
/// A trailing colon would ask dyld to open a file with an empty name.
fn bootstrap(value: &[u8]) -> Option<Loader<'_>> {
    let mut parts = value.splitn(2, |&c| c == b':');
    let path = parts.next()?;
    let at = path.windows(4).rposition(|part| matches!(part, b".sr-" | b".sr+"))?;
    let token = &path[at + 4..];
    (token.starts_with(b"0") && token.iter().all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'~'))).then_some(
        Loader {
            prefix: &path[..at],
            token,
            kept: if path[at + 3] == b'+' {
                Some(0)
            } else {
                parts.next().map(<[u8]>::len)
            },
        },
    )
}

/// Restore the startup vector itself. An unsetenv call alone leaves the original bytes in
/// /proc/self/environ on Linux. The loader has consumed these entries before initializers run.
fn restore(env: *const *const c_char, index: usize, len: usize, kept: Option<usize>) {
    let env = env.cast_mut();
    // SAFETY: the loader gives this single startup thread writable strings and a null-terminated
    // vector. The retained suffix lies inside the original value. Moves can overlap.
    unsafe {
        let entry = (*env.add(index)).cast_mut();
        let used = if let Some(bytes) = kept {
            let head = PRELOAD.len() + 1;
            ptr::copy(entry.add(len - bytes), entry.add(head), bytes + 1);
            head + bytes + 1
        } else {
            let tail = env.add(index + 1);
            ptr::copy(tail, env.add(index), entries(tail).count() + 1);
            0
        };
        let gap = len + 1 - used;
        let end = entry.add(used);
        // KERN_PROCARGS2 readers stop at the first empty string. Close the gap in the startup
        // block. A pointer outside that block can belong to an earlier initializer.
        #[cfg(target_os = "macos")]
        let end = {
            let tail = env.add(index + usize::from(kept.is_some()));
            let src = entry.add(len + 1);
            let mut size = 0;
            for (i, next) in entries(tail).enumerate() {
                if next != src.wrapping_add(size) {
                    break;
                }
                *tail.add(i) = end.add(size);
                size += CStr::from_ptr(next).to_bytes_with_nul().len();
            }
            ptr::copy(src, end, size);
            end.add(size)
        };
        ptr::write_bytes(end, 0, gap);
    }
}

/// Consume the loader entry before reading any files, even if recording cannot start.
fn start(state: &mut State, env: *const *const c_char) -> bool {
    let Some((index, len, Loader { prefix, token, kept })) = strings(env).enumerate().find_map(|(i, entry)| {
        let value = entry.strip_prefix(PRELOAD)?.strip_prefix(b"=")?;
        Some((i, entry.len(), bootstrap(value)?))
    }) else {
        return false;
    };
    let mut path = Text::<PATH>::new();
    let named = path.push(prefix) && path.push(b".sr") && state.prefix.push(prefix) && state.token.push(token);
    restore(env, index, len, kept);
    if !named {
        return false;
    }
    // SAFETY: the path ends in NUL. This image alone owns the descriptor until close.
    let fd = unsafe { real::open(path.as_ptr(), O_CLOEXEC, 0) };
    if fd < 0 {
        return false;
    }
    let mut block = [0u8; 8 * PATH];
    // SAFETY: read fills at most the size of the array.
    let size = unsafe { read(fd, block.as_mut_ptr().cast(), block.len()) };
    // SAFETY: the descriptor is still open.
    if unsafe { real::close(fd) } != 0 || size <= 0 || size.cast_unsigned() >= block.len() {
        return false;
    }
    let Some(block) = block[..size.cast_unsigned()].strip_suffix(&[0]) else {
        return false;
    };
    let mut loader = false;
    for entry in block.split(|&c| c == 0) {
        let Some(at) = entry.iter().position(|&c| c == b'=') else {
            return false;
        };
        let value = &entry[at + 1..];
        let fits = match &entry[..at] {
            PRELOAD => state.preload.push(value),
            b"SUBROSA_TRACE" => value == state.prefix.as_bytes(),
            b"SUBROSA_TRACE_VERSION" => record::versioned(value),
            b"SUBROSA_TRACE_SKIP" => state.skip.push(value),
            SOURCE => state.source.push(value),
            DOCUMENT => {
                state.document = core::str::from_utf8(value).ok().and_then(|text| text.parse().ok());
                state.document.is_some() && state.document_setting.push(value)
            }
            DRAFT => state.draft.push(value),
            LACKED => state.lacked.push(value),
            CHECKOUT => state.checkout.push(value),
            SERVE => state.serve.push(value),
            SUPERVISOR => state.supervisor.push(value),
            #[cfg(target_os = "linux")]
            CONFINED => state.confined.push(value),
            PROGRAMS => {
                state.script = true;
                state.programs.push(value)
            }
            ENTROPY => state.entropy.push(value),
            LOADER => {
                loader = state.token.as_bytes() == b"0";
                true
            }
            _ => false,
        };
        if !fits {
            return false;
        }
    }
    if loader {
        for index in (0..entries(env).count()).rev() {
            // SAFETY: entries above this one may have moved. This entry is still in the startup vector.
            let entry = unsafe { CStr::from_ptr(*env.add(index)) }.to_bytes();
            if matches!(
                entry,
                b"DYLD_PRINT_SEARCHING=1" | b"DYLD_PRINT_LIBRARIES=1" | b"LD_DEBUG=libs,files"
            ) {
                restore(env, index, entry.len(), None);
            }
        }
    }
    if state.preload.as_bytes().is_empty() {
        return false;
    }
    keep_directory();
    // The first `realpath` of macOS reads the device of `/` with no lock. Threads that make that call at one time can also
    // look at the data volume, so a record would differ from run to run. Here, one thread runs, and the image records nothing.
    #[cfg(target_os = "macos")]
    // SAFETY: the path ends with a NUL byte, and the buffer holds the longest path of the host.
    unsafe {
        real::realpath(c"/".as_ptr(), Text::<PATH>::new().buffer().as_mut_ptr().cast())
    };
    let package = |entry: &&[u8]| entry.starts_with(b"CARGO_PKG_NAME=") || entry.starts_with(b"CARGO_PKG_VERSION=");
    state.package = strings(env).filter(package).fold(0, hash);
    // SAFETY: `getpid` has no precondition.
    state.pid = unsafe { getpid() };
    if !begin(state) {
        return false;
    }
    if state.token.as_bytes() != b"0" && lacks(state, names::TABLE.as_bytes()) {
        let mut program = Text::<PATH>::new();
        executable(&mut program);
        if !names::names_variables(program.as_bytes()) {
            push([b"E", names::TABLE.as_bytes(), b"\0"]);
            stop();
        }
    }
    // SAFETY: the handlers are functions of this library, which the process never unloads. So no unload of a library
    // removes them, and they need no handle.
    #[cfg(all(target_os = "linux", not(subrosa_musl)))]
    unsafe {
        __register_atfork(Some(prepare), Some(parent), Some(child), ptr::null_mut())
    };
    #[cfg(any(target_os = "macos", subrosa_musl))]
    // SAFETY: as above.
    unsafe {
        pthread_atfork(Some(prepare), Some(parent), Some(child))
    };
    #[cfg(target_os = "macos")]
    // SAFETY: as above.
    unsafe {
        atexit(end)
    };
    true
}

/// Creates an image record with its header under its token. Otherwise, uses a unique image name and records that name
/// in the token record.
fn begin(state: &mut State) -> bool {
    let prefix = state.prefix.as_bytes();
    let mut program = Text::<PATH>::new();
    executable(&mut program);
    // rustc asks for variables of its own, and its question is none of the script.
    if program.as_bytes().ends_with(b"/rustc") {
        state.lacked.truncate(0);
    }
    for attempt in 0..16u64 {
        let mut name = Text::<TOKEN>::new();
        let named = name.push(state.token.as_bytes())
            && (attempt == 0 || (name.push(b"~") && name.number(pid())))
            && (attempt < 2 || (name.push(b"~") && name.number(attempt)));
        state.record.truncate(0);
        if !(named && state.record.push(prefix) && state.record.push(name.as_bytes())) {
            return false;
        }
        // SAFETY: the record is a path that ends with a NUL byte.
        let fd = unsafe { real::open(state.record.as_ptr(), O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0o644) };
        if fd < 0 {
            if errno() == EEXIST {
                continue;
            }
            return false;
        }
        let Some((base, size)) = mapped(fd, true) else {
            return false;
        };
        let view = record::View {
            base,
            size,
            #[cfg(target_os = "linux")]
            path: state.record.as_ptr(),
        };
        // SAFETY: `getpid` has no precondition.
        let process = unsafe { getpid() };
        // SAFETY: the view maps the new record, which stays mapped while the image runs.
        unsafe { record::begin(view, process.cast_unsigned(), started(process)) };
        push([b"H", name.event(), program.event()]);
        if attempt > 0 {
            let mut taken = Text::<PATH>::new();
            let mut event = Text::<{ TOKEN + 1 }>::new();
            if !(taken.push(prefix)
                && taken.push(state.token.as_bytes())
                && event.push(b"C")
                && event.push(name.as_bytes())
                && into(&taken, event.event()))
            {
                gap();
            }
            state.token = name;
        }
        let key = state.entropy.as_bytes();
        state.stream = entropy::Stream::of(key, state.token.as_bytes());
        return true;
    }
    false
}

/// Maps the record file `fd`, and closes it. Returns the first byte of the view and its bytes. A new record (`new`)
/// gets its size first: the bound on a volume that keeps a hole in a file, else one window (`record::BOUND`). On Linux
/// its first page takes its disk (`page`). Each other record keeps its size. `None` when a call fails, or when the
/// limit of the size of a file of the process is below the size: a larger file would end the process (`SIGXFSZ`).
fn mapped(fd: c_int, new: bool) -> Option<(*mut u8, usize)> {
    const RLIMIT_FSIZE: c_int = 1;
    #[cfg(target_os = "linux")]
    const SEEK_DATA: c_int = 3;
    #[cfg(target_os = "macos")]
    const SEEK_DATA: c_int = 4;
    const SEEK_END: c_int = 2;
    const ENXIO: c_int = 6;
    const MAP_SHARED: c_int = 1;
    let mut limit = [u64::MAX; 2];
    let fits = |size: u32, limit: &[u64; 2]| u64::from(size) <= limit[0];
    let length = i64::from;
    // SAFETY: each call takes the open file `fd` and plain values, and `limit` holds a `struct rlimit`.
    let size = unsafe {
        if !new {
            usize::try_from(lseek(fd, 0, SEEK_END)).unwrap_or(0)
        } else if getrlimit(RLIMIT_FSIZE, limit.as_mut_ptr()) != 0
            || !fits(record::WINDOW, &limit)
            || ftruncate(fd, length(record::WINDOW)) != 0
        {
            0
        } else if fits(record::BOUND, &limit)
            && lseek(fd, 0, SEEK_DATA) < 0
            && errno() == ENXIO
            && ftruncate(fd, length(record::BOUND)) == 0
        {
            record::BOUND as usize
        } else {
            record::WINDOW as usize
        }
    };
    #[cfg(target_os = "linux")]
    let size = {
        // The mapping retains the open file description and its shared lock until the last unmap.
        // A reader can then verify an unfinished record even if this image left its process group.
        const LOCK_SH: c_int = 1;
        const LOCK_NB: c_int = 4;
        // SAFETY: the descriptor stays open through mmap. A failed lock leaves no usable mapping.
        if size > 0 && unsafe { flock(fd, LOCK_SH | LOCK_NB) } == 0 && (!new || allocate_in(fd, 0, page())) {
            size
        } else {
            0
        }
    };
    // SAFETY: the call maps `size` bytes of the open file, which stay mapped after it closes.
    let base = unsafe {
        let base = (size > 0)
            .then(|| mmap(ptr::null_mut(), size, PROT_READ_WRITE, MAP_SHARED, fd, 0))
            .filter(|&base| base as isize != -1);
        real::close(fd);
        base
    }?;
    // A short process often writes one page. Do not read ahead into the holes of its sparse record.
    #[cfg(target_os = "linux")]
    {
        const MADV_RANDOM: c_int = 1;
        // SAFETY: the mapping covers this range. A refused hint leaves the default read-ahead policy.
        unsafe { madvise(base, size, MADV_RANDOM) };
    }
    Some((base.cast(), size))
}

/// The bytes of a page of memory, which the kernel gives each image (`AT_PAGESZ`): 4 KiB on x86-64, and up to 64 KiB on
/// arm64.
#[cfg(target_os = "linux")]
pub(crate) fn page() -> u32 {
    const AT_PAGESZ: core::ffi::c_ulong = 6;
    // SAFETY: `getauxval` reads the vector that the kernel gave the image.
    u32::try_from(unsafe { getauxval(AT_PAGESZ) }).map_or(4096, |page| page.clamp(4096, 64 << 10))
}

/// Allocates the disk of the bytes `from..upto` of the record at `path`, and keeps the size of the file and `errno`
/// (`record::View`). Returns whether the disk is there. A volume that cannot allocate ahead (`EOPNOTSUPP`) takes the
/// disk at the write, as with no allocation.
#[cfg(target_os = "linux")]
pub(crate) fn allocate(path: *const c_char, from: u32, upto: u32) -> bool {
    let saved = errno();
    // SAFETY: the path ends with a NUL byte.
    let fd = unsafe { real::open(path, O_RDWR | O_CLOEXEC, 0) };
    let allocated = fd >= 0 && {
        let allocated = allocate_in(fd, from, upto);
        // SAFETY: the descriptor is open, and this call owns it.
        unsafe { real::close(fd) };
        allocated
    };
    set_errno(saved);
    allocated
}

/// Allocates the disk of the bytes `from..upto` of the open file `fd`, and keeps its size (see [`allocate`]).
#[cfg(target_os = "linux")]
fn allocate_in(fd: c_int, from: u32, upto: u32) -> bool {
    const FALLOC_FL_KEEP_SIZE: c_int = 1;
    const EOPNOTSUPP: c_int = 95;
    // SAFETY: the call takes the open file `fd` and plain values.
    let result = unsafe {
        fallocate(
            fd,
            FALLOC_FL_KEEP_SIZE,
            i64::from(from),
            i64::from(upto.saturating_sub(from)),
        )
    };
    result == 0 || errno() == EOPNOTSUPP
}

/// Adds the event `event` to the record at `path` of another image, which runs or ran. Returns whether it did.
fn into(path: &Text<PATH>, event: &[u8]) -> bool {
    // SAFETY: the path ends with a NUL byte.
    let fd = unsafe { real::open(path.as_ptr(), O_RDWR | O_CLOEXEC, 0) };
    let Some((base, size)) = (fd >= 0).then(|| mapped(fd, false)).flatten() else {
        return false;
    };
    // SAFETY: the view maps the record of the other image until the unmap below.
    let other = unsafe {
        record::View::other(
            base,
            size,
            #[cfg(target_os = "linux")]
            path.as_ptr(),
        )
    };
    let added = other.map(|other| other.push([event]));
    // SAFETY: the view is this mapping, which no event uses after this.
    unsafe { munmap(base.cast(), size) };
    added.is_some()
}

/// The start time of the process `process`, in the units of the host: on Linux the clock ticks since the boot of the
/// host (field 22 of `/proc/<process>/stat`), and on macOS the microseconds since 1970. 0 when it is unknown, which no
/// process of a tree has.
fn started(process: c_int) -> u64 {
    #[cfg(target_os = "linux")]
    {
        let mut path = Text::<32>::new();
        let named = path.push(b"/proc/") && path.number(u64::from(process.cast_unsigned())) && path.push(b"/stat");
        let mut stat = [0u8; 1024];
        // SAFETY: the path ends with a NUL byte, and the buffer holds 1024 bytes.
        let len = unsafe {
            let fd = match named {
                true => real::open(path.as_ptr(), O_CLOEXEC, 0),
                false => -1,
            };
            if fd < 0 {
                return 0;
            }
            let len = read(fd, stat.as_mut_ptr().cast(), stat.len());
            real::close(fd);
            usize::try_from(len).unwrap_or(0)
        };
        // The name of the command can hold spaces and parentheses, so the fields start after its last `)`.
        let stat = &stat[..len];
        let after = stat
            .iter()
            .rposition(|&byte| byte == b')')
            .map_or(&[][..], |end| &stat[end + 1..]);
        let field = after
            .split(|&byte| byte == b' ')
            .filter(|field| !field.is_empty())
            .nth(19);
        field
            .and_then(|field| core::str::from_utf8(field).ok())
            .and_then(|field| field.parse().ok())
            .unwrap_or(0)
    }
    #[cfg(target_os = "macos")]
    {
        const PROC_PIDTBSDINFO: c_int = 3;
        // `struct proc_bsdinfo`: 136 bytes, with the seconds and microseconds of the start at bytes 120 and 128.
        let mut info = [0u64; 17];
        let size = c_int::try_from(size_of_val(&info)).unwrap_or(0);
        // SAFETY: the buffer holds `size` bytes.
        let len = unsafe { proc_pidinfo(process, PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) };
        match len == size {
            true => info[15].saturating_mul(1_000_000).saturating_add(info[16]),
            false => 0,
        }
    }
}

/// Ends the record of the image as it exits. A process that is not the image ends no record (see [`own`]).
unsafe extern "C" fn end() {
    if tracing().is_some_and(own) {
        scan();
        record::end();
    }
}

/// Whether this process is the image of `state`. `vfork` children share their continuing parent's memory. `clone`
/// children without fork handlers receive a copy. Neither may end or close the buffer, and each start of either is
/// the start of a child.
fn own(state: &State) -> bool {
    // SAFETY: `getpid` has no precondition.
    unsafe { getpid() == state.pid }
}

/// Before a fork: the child takes the next number.
unsafe extern "C" fn prepare() {
    FORKED.store(NEXT.fetch_add(1, Relaxed), Relaxed);
}

/// After a fork, in the parent: record the child, which has no program of its own.
unsafe extern "C" fn parent() {
    let Some(state) = tracing() else {
        return;
    };
    let mut cwd = Text::new();
    directory(&mut cwd);
    let mut event = Text::<{ TOKEN + PATH + 8 }>::new();
    if event.push(b"P")
        && event.push(state.token.as_bytes())
        && event.push(b".")
        && event.number(u64::from(FORKED.load(Relaxed)))
        && event.push(b"\0")
        && event.push(cwd.event())
        && event.push(b"\0")
        && event.push(b"0\0")
    {
        push([event.as_bytes()]);
    }
}

/// After a fork, in the child: the image takes its own token, its own record, and the stream of entropy of its token. It
/// drops the events and the gap of its parent.
unsafe extern "C" fn child() {
    if tracing().is_none() {
        return;
    }
    // SAFETY: the child of a fork runs one thread.
    let state = unsafe { &mut *STATE.0.get() };
    if let Some(parent) = record::forget() {
        // SAFETY: the view of the record of the parent, which the child no longer uses.
        unsafe { munmap(parent.base.cast(), parent.size) };
    }
    socket::forget();
    // A writer of another thread of the parent can hold the copy of the directory, and that thread does not run here.
    DIRECTORY.sequence.store(0, Relaxed);
    keep_directory();
    NEXT.store(0, Relaxed);
    // SAFETY: `getpid` has no precondition.
    state.pid = unsafe { getpid() };
    let number = u64::from(FORKED.load(Relaxed));
    entropy::restart();
    if !(state.token.push(b".") && state.token.number(number) && begin(state)) {
        STATUS.store(OFF, Release);
    }
}

/// End the outer trace before this process forks. A supervisor delegates the subtree to its own
/// filter. Without a matching observation, the outer run cannot reuse the result.
///
/// # Safety
///
/// One thread runs. A non-null prefix names `len` readable bytes. This call takes no lock.
#[unsafe(no_mangle)]
unsafe extern "C" fn sr_handoff(version: u64, prefix: *const u8, len: usize) -> u32 {
    if !record::same(version) {
        return 1;
    }
    if let Some(state) = tracing().filter(|state| own(state)) {
        if !prefix.is_null() {
            if state.document.is_some() {
                gap();
            }
            // SAFETY: the caller keeps the prefix live through this call.
            opened(unsafe { core::slice::from_raw_parts(prefix, len) });
        }
        record::end();
        STATUS.store(OFF, Release);
        if let Some(left) = record::forget() {
            // SAFETY: the view of the record of the image, which its one thread no longer uses.
            unsafe { munmap(left.base.cast(), left.size) };
        }
    }
    0
}

fn executable(program: &mut Text<PATH>) {
    #[cfg(target_os = "linux")]
    {
        const AT_EXECFN: core::ffi::c_ulong = 31;
        // SAFETY: the value of `AT_EXECFN` is the path that started the image, or 0.
        let path = unsafe { getauxval(AT_EXECFN) } as *const c_char;
        if !path.is_null() {
            // SAFETY: the path ends with a NUL byte.
            absolute(AT_FDCWD, unsafe { CStr::from_ptr(path) }, program);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut size = u32::try_from(PATH).unwrap_or(0);
        // SAFETY: the buffer holds `size` bytes.
        if unsafe { _NSGetExecutablePath(program.buffer().as_mut_ptr().cast(), &raw mut size) } == 0 {
            // SAFETY: a success wrote a path that ends with a NUL byte.
            unsafe { program.written() };
        }
    }
}

/// The working directory of the process, into `cwd`, from the C library.
#[cfg(target_os = "linux")]
fn working_directory(cwd: &mut Text<PATH>) {
    let buffer = cwd.buffer().as_mut_ptr().cast();
    // SAFETY: the type is that of `getcwd`, and the buffer holds `PATH` bytes.
    match unsafe { call(&GETCWD, c"getcwd", ptr::null_mut(), |next: Getcwd| next(buffer, PATH)) }.is_null() {
        true => cwd.truncate(0),
        // SAFETY: a success wrote a path that ends with a NUL byte.
        false => unsafe { cwd.written() },
    }
}

/// The working directory of the process, into `cwd`, from the kernel. The C library searches for a directory that is gone
/// with calls that this library takes the place of, and each of them asks for the working directory again.
#[cfg(target_os = "macos")]
fn working_directory(cwd: &mut Text<PATH>) {
    cwd.truncate(0);
    // SAFETY: the path ends with a NUL byte, and this call alone owns the descriptor.
    unsafe {
        let dir = real::open(c".".as_ptr(), host::O_SEARCH | O_CLOEXEC, 0);
        dir_of(dir, cwd);
        real::close(dir);
    }
}

/// The working directory of the image, which a change of directory replaces while other threads read it. The count is
/// odd while a writer writes. A reader copies the words, and keeps the copy only when the count was even and did not
/// change. So a reader gets the directory before a change or after it, never a part of each.
struct Directory {
    sequence: AtomicUsize,
    len: AtomicUsize,
    words: [AtomicU64; PATH / 8],
}

static DIRECTORY: Directory = Directory {
    sequence: AtomicUsize::new(0),
    len: AtomicUsize::new(0),
    words: [const { AtomicU64::new(0) }; PATH / 8],
};

/// Whether a writer could not take [`DIRECTORY`] in time: the thread that holds it can keep a directory from before the
/// last change. Each reader then asks the host, until a writer takes it again.
static STALE: AtomicBool = AtomicBool::new(false);

/// The most turns that a reader of [`DIRECTORY`] waits for its writer. A signal handler can interrupt the writer.
const READS: u32 = 64;
/// The most turns that a writer of [`DIRECTORY`] waits for another writer. A signal handler can interrupt the other
/// writer, and then [`STALE`] takes the place of the wait.
const TURNS: u32 = 1 << 20;

/// Spins once and counts the turn. `false` once the turns reach [`TURNS`].
fn spin(turns: &mut u32) -> bool {
    core::hint::spin_loop();
    *turns += 1;
    *turns < TURNS
}

/// Keeps the working directory of the process in [`DIRECTORY`]. The writer that takes it last asks the host last, so it
/// keeps the directory after each change.
fn keep_directory() {
    let mut turns = 0;
    let sequence = loop {
        let sequence = DIRECTORY.sequence.load(Relaxed);
        if sequence & 1 == 0
            && (DIRECTORY.sequence)
                .compare_exchange_weak(sequence, sequence + 1, Acquire, Relaxed)
                .is_ok()
        {
            break sequence;
        }
        if !spin(&mut turns) {
            STALE.store(true, Release);
            return;
        }
    };
    // Release: a reader that sees a word of this writer sees the odd count too.
    fence(Release);
    STALE.store(false, Relaxed);
    let mut cwd = Text::<PATH>::new();
    working_directory(&mut cwd);
    // The last word takes zeros after the text.
    for (word, bytes) in DIRECTORY.words.iter().zip(cwd.as_bytes().chunks(8)) {
        let mut chunk = [0; 8];
        chunk[..bytes.len()].copy_from_slice(bytes);
        word.store(u64::from_ne_bytes(chunk), Relaxed);
    }
    DIRECTORY.len.store(cwd.len(), Relaxed);
    DIRECTORY.sequence.store(sequence + 2, Release);
}

/// The working directory of the image, into `out`, which is empty.
fn directory(out: &mut Text<PATH>) {
    if !STALE.load(Acquire) {
        for _ in 0..READS {
            let sequence = DIRECTORY.sequence.load(Acquire);
            if sequence & 1 == 0 {
                let len = DIRECTORY.len.load(Relaxed).min(PATH - 1);
                let (words, _) = out.buffer().as_chunks_mut::<8>();
                for (bytes, word) in words.iter_mut().zip(&DIRECTORY.words).take(len.div_ceil(8)) {
                    bytes.write_copy_of_slice(&word.load(Relaxed).to_ne_bytes());
                }
                // Acquire: the count below is at least that of each writer whose word the copy holds.
                fence(Acquire);
                if DIRECTORY.sequence.load(Relaxed) == sequence {
                    // SAFETY: the copy wrote the first `len` bytes.
                    unsafe { out.set_len(len) };
                    return;
                }
            }
            core::hint::spin_loop();
        }
    }
    let saved = errno();
    working_directory(out);
    set_errno(saved);
}

/// The value of the variable `name` in the environment of the image. It reads the environment itself, so it records no
/// event.
fn variable(name: &[u8]) -> Option<&'static [u8]> {
    find(environment(), name)
}

fn find(env: *const *const c_char, name: &[u8]) -> Option<&'static [u8]> {
    strings(env).find_map(|text| text.strip_prefix(name)?.strip_prefix(b"="))
}

fn environment() -> *const *const c_char {
    // SAFETY: the C library defines the environment of the process.
    unsafe {
        #[cfg(target_os = "linux")]
        let environment = environ;
        #[cfg(target_os = "macos")]
        let environment = *_NSGetEnviron();
        environment
    }
}

/// The environment that a program gets from `execv` or `execvp`.
fn inherited() -> *const *const c_char {
    #[cfg(target_os = "linux")]
    return elf::inherited();
    #[cfg(target_os = "macos")]
    environment()
}

fn errno_location() -> *mut c_int {
    // SAFETY: the location of `errno` is valid in each thread.
    unsafe {
        #[cfg(target_os = "linux")]
        let location = __errno_location();
        #[cfg(target_os = "macos")]
        let location = __error();
        location
    }
}

fn errno() -> c_int {
    // SAFETY: the location of `errno` is valid in each thread.
    unsafe { *errno_location() }
}

fn set_errno(value: c_int) {
    // SAFETY: the location of `errno` is valid in each thread.
    unsafe { *errno_location() = value };
}

fn pid() -> u64 {
    // SAFETY: `getpid` has no precondition.
    u64::try_from(unsafe { getpid() }).unwrap_or(0)
}

/// Records the event `tag` for `path`, relative to the directory `dirfd`, after a call that wrote no path. A null path
/// records nothing. A path whose absolute form the image cannot know, or that does not fit, is a gap. A read of a
/// random device of the kernel is a request for entropy ([`random_device`]).
fn path_event(tag: u8, dirfd: c_int, path: *const c_char) {
    path_observation(tag, dirfd, path, None::<(c_int, _)>);
}

/// Checks the open file of `opened` for the editor guard even when the trace excludes its path. The time of `opened`
/// comes before a call that can read the file itself. A read of a directory gives none of its entries, so the event
/// holds its kind, and its listing has an event of its own.
fn path_observation(tag: u8, dirfd: c_int, path: *const c_char, opened: Option<(impl OpenResult, Option<i64>)>) {
    let Some(state) = tracing() else {
        return;
    };
    let saved = errno();
    let mut full = Text::<PATH>::new();
    let recorded = !path.is_null() && {
        // SAFETY: the non-null path ends with a NUL byte.
        let path = unsafe { CStr::from_ptr(path) };
        if absolute(dirfd, path, &mut full) {
            if matches!(tag, b'R' | UPDATE) {
                random_device(full.as_bytes());
            }
            // An open that must follow no link fails with ELOOP at one.
            !skipped(state, &mut full, (tag, saved) != (FAILED, ELOOP))
        } else {
            gap();
            false
        }
    };
    let fields = opened.and_then(|(file, at)| held(file, recorded.then(|| at.or_else(stamp)).flatten(), state));
    if let (Some((file, _)), Some(_)) = (opened, fields) {
        let mut name = Text::new();
        if !dir_of(file.descriptor(), &mut name) || name.as_bytes() != full.as_bytes() {
            entered(&full);
        }
        set_errno(saved);
    }
    if recorded {
        let tag = match tag {
            FAILED => failure(saved, &full),
            // SAFETY: the path ends with a NUL byte.
            LOOK if unsafe { real::access(full.as_ptr(), F_OK) } == 0 => b'S',
            LOOK => failure(errno(), &full),
            UPDATE if fields.is_none_or(|(_, kind)| kind != S_IFREG) => {
                // No event tells which bytes the handle can read.
                gap();
                b'R'
            }
            tag => tag,
        };
        match fields {
            Some((_, S_IFDIR)) if tag == b'R' => push([b"S".as_slice(), full.event()]),
            Some((fields, _)) => {
                let tag = match tag {
                    b'L' => b"l",
                    UPDATE => b"u",
                    _ => b"o",
                };
                push([tag, &fields, full.event()]);
            }
            None => push([&[tag], full.event()]),
        }
    }
    set_errno(saved);
}

/// The kinds of a file in its mode: a directory and a regular file.
const S_IFDIR: u64 = 0o040000;
const S_IFREG: u64 = 0o100000;

/// The file type in the mode field of the native stat.
fn file_type(stat: &[u64; 32]) -> u64 {
    #[cfg(target_os = "linux")]
    let mode = stat[elf::MODE];
    #[cfg(target_os = "macos")]
    let mode = stat[0] >> 32;
    mode & 0o170000
}

/// Whether the path names a regular file. Follow a link to the file that the kernel would run.
fn regular(program: &Text<PATH>) -> bool {
    let mut stat = [0u64; 32];
    lookup(Call::Stat, program.as_ptr(), stat.as_mut_ptr().cast()) == 0 && file_type(&stat) == S_IFREG
}

/// One descriptor lookup checks the saved document and supplies the recorded identity, and the kind of the file.
/// The clock read `at` before the lookup. With no time, only the document check stays.
fn held(file: impl OpenResult, at: Option<i64>, state: &State) -> Option<([u8; 32], u64)> {
    if at.is_none() && state.document.is_none() {
        return None;
    }
    let mut stat = [0u64; 32];
    if !descriptor_stat(file.descriptor(), &mut stat, state) {
        return None;
    }
    let at = at?;
    // The native stat of each supported ABI has the inode in word 1. Linux has the size in word 6 and the change time
    // in words 13 and 14. macOS has the change time in words 8 and 9, the size in word 12, and the mode at byte four.
    #[cfg(target_os = "linux")]
    let (size, seconds, nanos) = (stat[6], stat[13], stat[14]);
    #[cfg(target_os = "macos")]
    let (size, seconds, nanos) = (stat[12], stat[8], stat[9]);
    let changed = (seconds.cast_signed())
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos.cast_signed());
    let mut held = [0; 32];
    held[..8].copy_from_slice(&stat[1].to_le_bytes());
    held[8..16].copy_from_slice(&size.to_le_bytes());
    held[16..24].copy_from_slice(&changed.to_le_bytes());
    held[24..].copy_from_slice(&at.to_le_bytes());
    Some((held, file_type(&stat)))
}

/// The time now in ns since the Unix epoch, by the clock that stamps a change of a file ([`host::STAMP`]), as
/// `fs::changes_from` of subrosa reads it. A change after this time never has an earlier stamp. The call goes to the C
/// library, so it sets no clock flag of the record. `None` when the clock does not read.
fn stamp() -> Option<i64> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let mut time = [0i64; 2];
    // SAFETY: the type is that of `clock_gettime`, and `time` holds a `struct timespec`, which the call writes.
    let read = unsafe {
        call(&NEXT, c"clock_gettime", -1, |next: Clock| {
            next(host::STAMP, time.as_mut_ptr().cast())
        })
    };
    (read == 0).then(|| time[0].saturating_mul(1_000_000_000).saturating_add(time[1]))
}

/// The tag of a lookup that failed: [`path_event`] gives it the class of its failure ([`failure`]).
const FAILED: u8 = b'?';

/// An open that can read an existing file and change it. The event holds the state of the file at the open (`u`), so
/// subrosa can tell whether the image could read bytes from before the run.
const UPDATE: u8 = b'+';

/// A look of the tracer itself: [`path_event`] asks the host what is at the path now.
const LOOK: u8 = b'!';

/// The tag of a lookup of `full` that failed with `error`, by the class that the stat of subrosa gives again:
/// `A` for no entry (an overlong name and a loop of links name none either), `D` for a path that the
/// process may not reach, `U` for a path whose own rights refused the process, and `S` for each other failure, which
/// found the path. A refusal (`EACCES`, `EPERM`) comes from a parent with no search right, or from the rights of the
/// path itself, so a second look at its existence decides, as the stat of subrosa does.
fn failure(error: c_int, full: &Text<PATH>) -> u8 {
    let class = |error| match error {
        ENOENT | ENOTDIR | ENAMETOOLONG | ELOOP => b'A',
        EACCES | EPERM => b'D',
        _ => b'S',
    };
    match class(error) {
        // SAFETY: the path ends with a NUL byte.
        b'D' if unsafe { real::access(full.as_ptr(), F_OK) } == 0 => b'U',
        b'D' => class(errno()),
        tag => tag,
    }
}

/// Records an event of a name: a variable, or an address. A name has fewer bytes than a path.
fn name_event(tag: u8, name: &[u8]) {
    if tracing().is_some() && name.len() < PATH {
        push([&[tag], name, b"\0"]);
    }
}

/// Records what a lookup of `path` found, which succeeded when `ok` holds. Else `errno` holds why it failed.
fn looked(dirfd: c_int, path: *const c_char, ok: bool) {
    path_event(if ok { b'S' } else { FAILED }, dirfd, path);
}

/// Gives `take` the absolute form of `path`, relative to the directory `dirfd` ([`located`]), unless the trace leaves it
/// out. With `follow`, the call followed a link at the end of the path. A path whose absolute form the image cannot know
/// is a gap.
fn recorded((dirfd, path): (c_int, *const c_char), follow: bool, take: impl FnOnce(&mut Text<PATH>)) {
    let Some(state) = tracing().filter(|_| !path.is_null()) else {
        return;
    };
    let saved = errno();
    let mut full = Text::new();
    // SAFETY: the path ends with a NUL byte.
    match located(dirfd, unsafe { CStr::from_ptr(path) }, &mut full) {
        None => gap(),
        Some(true) if !skipped(state, &mut full, follow) => take(&mut full),
        Some(_) => {}
    }
    set_errno(saved);
}

/// Records where the open or entered `path` leads. The image names an entry of the directory, and asks for the fields or
/// the path of the open file, by the real path, so no other event shows a link in `path`. A relative link that leaves the
/// checkout leads elsewhere from another one.
fn entered(path: &Text<PATH>) {
    let mut real = Text::<PATH>::new();
    // SAFETY: the path ends with a NUL byte, and the buffer holds the longest path of the host.
    if unsafe { real::realpath(path.as_ptr(), real.buffer().as_mut_ptr().cast()) }.is_null() {
        // The record holds the lookup of a path that is not there.
        // SAFETY: as above.
        if unsafe { real::access(path.as_ptr(), F_OK) } == 0 {
            gap();
        }
        return;
    }
    // SAFETY: a success wrote a path that ends with a NUL byte.
    unsafe { real.written() };
    if real.as_bytes() != path.as_bytes() {
        placed((inside(path.as_bytes()), inside(real.as_bytes())) == (Some(true), Some(false)));
        told(Call::Real, path, real.as_bytes(), LOADS.load(Relaxed));
    }
}

/// Runs `call`, which makes `path` the working directory of the image or of a program that it starts later, and records
/// the lookup of the directory, and where it leads. An action of a spawn looks for nothing, so the tracer looks.
fn entering(path: *const c_char, ok: impl Fn(&c_int) -> bool, call: impl FnOnce() -> c_int) -> c_int {
    let result = call();
    path_event(if ok(&result) { LOOK } else { FAILED }, AT_FDCWD, path);
    if ok(&result) {
        recorded((AT_FDCWD, path), true, |path| entered(path));
    }
    result
}

/// Runs `read`, which reads the attribute `name` of the file at `path`, relative to the directory `dirfd`, into the
/// buffer `value` of `size` bytes, or the names of all its attributes when `name` is null. Records the whole reply, or
/// its error. `follow` is `None` for an option that changes the reply, because the validator does not repeat it.
fn attribute(
    (dirfd, path): (c_int, *const c_char),
    follow: Option<bool>,
    name: *const c_char,
    (value, size): (*mut c_void, usize),
    read: impl Fn(*mut c_void, usize) -> isize,
) -> isize {
    let given = read(value, size);
    let error = errno();
    if given < 0 && error == EFAULT {
        // One of the addresses holds no text, so the tracer reads none of them.
        record::unverified(LOADS.load(Relaxed));
        return given;
    }
    // SAFETY: a name that is not null ends with a NUL byte.
    let name = (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) }.to_bytes());
    if name == Some(PROVENANCE) {
        return given;
    }
    recorded((dirfd, path), follow != Some(false), |path| {
        let later = LOADS.load(Relaxed);
        let named = name.is_none_or(part) && path.push(b"/") && path.push(name.unwrap_or(NAMES));
        let call = match follow {
            Some(true) if named => Call::Attribute,
            Some(false) if named => Call::LinkAttribute,
            _ => return record::unverified(later),
        };
        let mut whole = [0u8; 4096];
        let reply = match usize::try_from(given) {
            Err(_) if error != ERANGE => {
                return record::reply(call, (Validation::Repeat, later), &error.to_le_bytes(), path.event());
            }
            Ok(given) if given <= size && !value.is_null() => {
                // SAFETY: the call wrote `given` bytes into its buffer.
                Some(unsafe { core::slice::from_raw_parts(value.cast(), given) })
            }
            // The call gave only the size, or its buffer is too small.
            _ => {
                let given = read(whole.as_mut_ptr().cast(), whole.len());
                usize::try_from(given).ok().and_then(|given| whole.get(..given))
            }
        };
        match reply {
            Some(reply) => told(call, path, reply, later),
            None => record::unverified(later),
        }
    });
    given
}

/// Records the text of the link `path`, relative to the directory `dirfd`, of which a call gave `len` bytes in `buffer`.
/// The buffer can hold a part of the text, so the tracer reads the link again. A path that is no link has no text.
fn linked(dirfd: c_int, path: *const c_char, buffer: *const c_char, len: isize) {
    if len < 0 && errno() != EINVAL {
        return looked(dirfd, path, false);
    }
    recorded((dirfd, path), false, |path| {
        let mut text = Text::<PATH>::new();
        // SAFETY: the path ends with a NUL byte, and the buffer holds `PATH - 1` bytes.
        let read = unsafe { real::readlink(path.as_ptr(), text.buffer().as_mut_ptr().cast(), PATH - 1) };
        // SAFETY: the link wrote its first `read` bytes.
        unsafe { text.set_len(usize::try_from(read).unwrap_or(0)) };
        let given = match usize::try_from(len) {
            // SAFETY: the call wrote `len` bytes into its buffer.
            Ok(len @ 1..) => unsafe { core::slice::from_raw_parts(buffer.cast(), len) },
            _ => &[],
        };
        match text.as_bytes().starts_with(given) {
            true => told(Call::Link, path, text.as_bytes(), LOADS.load(Relaxed)),
            false => gap(),
        }
    });
}

/// Records the path `real` that a call resolved `path` to, or why it failed. The call returns to `at` ([`asked`]).
fn resolved(path: *const c_char, real: *const c_char, at: usize) {
    // SAFETY: a path that is not null ends with a NUL byte.
    let real = (!real.is_null()).then(|| unsafe { CStr::from_ptr(real) }.to_bytes());
    asked(real.and_then(inside).is_some(), at);
    match real {
        Some(real) => recorded((AT_FDCWD, path), true, |path| told(Call::Real, path, real, late(at))),
        None => looked(AT_FDCWD, path, false),
    }
}

/// Records a native stat result while its caller still holds the buffer. A path that the trace leaves out is no input:
/// the key of the action holds the store and the sysroot, and each run has its own temporary directory. The call
/// returns to `at` ([`late`]).
fn metadata(
    dirfd: c_int,
    path: *const c_char,
    (named, open): (Option<Call>, Option<Call>),
    (buffer, at): (*mut c_void, usize),
    result: c_int,
) {
    let Some(state) = tracing() else { return };
    let late = late(at);
    if result == 0 {
        // SAFETY: the successful native call initialized this buffer with its named ABI.
        unsafe { document_stat(if path.is_null() || *path == 0 { open } else { named }, buffer.cast()) };
    }
    let saved = errno();
    let mut full = Text::<PATH>::new();
    // SAFETY: a successful lookup consumed a valid path or accepted a null path for the descriptor.
    if dirfd >= 0 && result == 0 && (path.is_null() || unsafe { *path == 0 }) {
        descriptor_metadata(dirfd, open, (buffer, at), result);
    } else if path.is_null() || result != 0 && saved == EFAULT {
        // A null path that failed named no file: the kernel refused the call before a lookup, as it refuses the call
        // by which std probes for `statx`. Each other such call gave a reply that no path can repeat.
        if !path.is_null() || result == 0 {
            record::unverified(late);
        }
    } else {
        // SAFETY: the intercepted call takes a NUL-terminated pathname.
        let path = unsafe { CStr::from_ptr(path) };
        // A draft compares each named reply with the saved file. The path of a directory descriptor is the path of
        // the private copy, which the saved file never answers, so a draft keeps that reply out.
        let private = dirfd != AT_FDCWD && !path.to_bytes().starts_with(b"/") && !state.draft.as_bytes().is_empty();
        if path.is_empty() || private || !absolute(dirfd, path, &mut full) {
            record::unverified(late);
        } else if serves(full.as_bytes())
            || !skipped(state, &mut full, !matches!(named, Some(Call::Lstat | Call::Lstatx)))
        {
            let error = if result == 0 { 0 } else { saved };
            // SAFETY: success initialized the fields of the specified ABI. On failure the encoder reads no buffer.
            unsafe { record::metadata(named, (Validation::Repeat, late), full.event(), buffer.cast(), error) };
        }
    }
    set_errno(saved);
}

/// Records the native stat result of the open file `fd` under the path that names the file now. The validator repeats
/// the lookup there, and each field of one file agrees. An object with no name is no input: the run, or the process
/// that started it, made the pipe or the socket for this execution, and no later run gets its fields again. A draft
/// compares the reply of a file of its root and keeps no result. The call returns to `at` ([`late`]).
fn descriptor_metadata(fd: c_int, call: Option<Call>, (buffer, at): (*mut c_void, usize), result: c_int) -> c_int {
    let Some(state) = tracing().filter(|_| result == 0) else {
        return result;
    };
    let late = late(at);
    // SAFETY: the caller supplied the completed return buffer of this descriptor lookup.
    unsafe { document_stat(call, buffer.cast()) };
    let saved = errno();
    let mut path = Text::new();
    let draft = (!state.draft.as_bytes().is_empty()).then(|| state.draft.as_bytes());
    match (named(fd, &mut path), draft) {
        (Some(true), Some(root)) => {
            record::unverified(late);
            if matches!(path.as_bytes().strip_prefix(root), Some([] | [b'/', ..])) {
                // SAFETY: the successful call initialized the fields of its ABI.
                unsafe { record::metadata(call, (Validation::Compare, late), path.event(), buffer.cast(), 0) };
            }
        }
        (Some(true), None) if !private(state, path.as_bytes()) || serves(path.as_bytes()) => {
            // SAFETY: the successful call initialized the fields of its ABI.
            unsafe { record::metadata(call, (Validation::Repeat, late), path.event(), buffer.cast(), 0) };
        }
        (Some(_), _) => {}
        (None, _) => record::unverified(late),
    }
    set_errno(saved);
    result
}

/// Whether the open file `fd` has a name in the file system, which `out` takes. `None` when the host cannot tell.
/// macOS gives a path for each vnode, and `EBADF` for each other object. Linux names an object with no path by its
/// kind, such as `pipe:[5]`. It names a file with no entry by its last path and ` (deleted)`, which no lookup finds. A
/// file whose own name ends so has its entry at that name.
fn named(fd: c_int, out: &mut Text<PATH>) -> Option<bool> {
    let found = dir_of(fd, out);
    match cfg!(target_os = "macos") {
        true => Some(found),
        false => found.then(|| {
            let name = out.as_bytes();
            // SAFETY: the name ends with a NUL byte.
            let unlinked = name.ends_with(b" (deleted)") && unsafe { real::access(out.as_ptr(), F_OK) } != 0;
            name.first() == Some(&b'/') && !unlinked
        }),
    }
}

/// The two path operations with identical stat semantics on each supported Unix host.
fn stat_flags(flags: c_int) -> Option<Call> {
    match flags {
        0 => Some(Call::Stat),
        NOFOLLOW => Some(Call::Lstat),
        _ => None,
    }
}

/// Compares the kernel's successful native stat reply to the saved document before the caller can change the path.
unsafe fn document_stat(call: Option<Call>, buffer: *const u8) {
    let Some(document) = tracing().and_then(|state| state.document) else {
        return;
    };
    let actual = match call {
        Some(Call::Stat | Call::Lstat) => {
            // SAFETY: the caller supplies the successful native stat buffer. Each supported ABI starts its inode at byte eight.
            let inode = unsafe { buffer.add(8).cast::<u64>().read_unaligned() };
            #[cfg(target_os = "linux")]
            // SAFETY: Linux starts its native stat with the 64-bit device.
            let volume = unsafe { buffer.cast::<u64>().read_unaligned() };
            #[cfg(target_os = "macos")]
            // SAFETY: Darwin starts its stat with signed 32-bit dev_t. MetadataExt converts it to u64.
            let volume = i64::from(unsafe { buffer.cast::<i32>().read_unaligned() }).cast_unsigned();
            Some(crate::metadata::Identity::unix(volume, inode))
        }
        #[cfg(target_os = "linux")]
        Some(Call::Statx | Call::Lstatx) => {
            // SAFETY: statx filled its UAPI structure. STATX_INO certifies stx_ino. The two device fields are always set.
            let word = |at| u64::from(unsafe { buffer.add(at).cast::<u32>().read_unaligned() });
            let (major, minor) = (word(136), word(140));
            let volume = (major & 0xfff) << 8 | (major & !0xfff) << 32 | minor & 0xff | (minor & !0xff) << 12;
            (word(0) & 0x100 != 0).then(|| {
                // SAFETY: the successful statx call supplied a 256-byte result.
                crate::metadata::Identity::unix(volume, unsafe { buffer.add(32).cast::<u64>().read_unaligned() })
            })
        }
        _ => None,
    };
    if actual.is_none_or(|id| id == document) {
        gap();
    }
}

/// Reads the native stat of the open descriptor `fd` into `buffer`, which holds each supported native stat.
fn descriptor_stat(fd: c_int, buffer: &mut [u64; 32], state: &State) -> bool {
    #[cfg(target_os = "linux")]
    let found = elf::stat(fd, buffer);
    #[cfg(target_os = "macos")]
    let found = {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the original fstat receives an open descriptor and space for a native stat.
        let result = unsafe {
            call(&NEXT, c"fstat", -1, |next: FdBuffer| {
                next(fd, buffer.as_mut_ptr().cast())
            })
        };
        result == 0
    };
    if state.document.is_some() {
        if found {
            // SAFETY: fstat initialized its native structure.
            unsafe { document_stat(Some(Call::Stat), buffer.as_ptr().cast()) };
        } else {
            gap();
        }
    }
    found
}

/// The native result of opening a file descriptor or a C stream.
trait OpenResult: Copy {
    fn opened(self) -> bool;
    fn descriptor(self) -> c_int;

    /// The descriptor remains open until the actual open returns to the caller.
    fn check_document(self) {
        let Some(state) = tracing().filter(|state| state.document.is_some()) else {
            return;
        };
        let saved = errno();
        descriptor_stat(self.descriptor(), &mut [0; 32], state);
        set_errno(saved);
    }
}

impl OpenResult for c_int {
    fn opened(self) -> bool {
        self >= 0
    }

    fn descriptor(self) -> c_int {
        self
    }
}

#[cfg(target_os = "linux")]
impl OpenResult for core::ffi::c_long {
    fn opened(self) -> bool {
        self >= 0
    }

    fn descriptor(self) -> c_int {
        c_int::try_from(self).unwrap_or(-1)
    }
}

impl OpenResult for *mut c_void {
    fn opened(self) -> bool {
        !self.is_null()
    }

    fn descriptor(self) -> c_int {
        // SAFETY: the successful fopen returned a live FILE stream.
        unsafe { fileno(self) }
    }
}

/// Opens the selected Cargo file for a read. A writable handle always opens the requested path.
fn served_open<R: OpenResult>(
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    call: impl Fn(c_int, *const c_char) -> R,
) -> R {
    if !reads(flags) {
        // An open that must make the file follows no link at its end.
        let follow = flags & (O_CREAT | O_EXCL) != (O_CREAT | O_EXCL);
        let opened = |result: &R| result.opened();
        let result = wrote((b'W', follow), [(dirfd, path)], opened, || call(dirfd, path));
        if result.opened() {
            result.check_document();
        }
        if result.opened() && flags & O_ACCMODE != O_WRONLY && flags & (O_TRUNC | O_DIRECTORY) == 0 && follow {
            path_observation(UPDATE, dirfd, path, Some((result, None)));
        }
        return result;
    }
    served(
        dirfd,
        path,
        |result: R| !result.opened(),
        call,
        |file, result| {
            let tag = match result.opened() {
                true if flags & O_DIRECTORY != 0 => b'L',
                true => b'R',
                false => FAILED,
            };
            if result.opened() && file.is_none() {
                path_observation(tag, dirfd, path, Some((result, None)));
            } else {
                if result.opened() {
                    result.check_document();
                }
                selected_event(tag, dirfd, path, file);
            }
        },
    )
}

/// Runs `call`, which can write each path of `paths` ([`wrote`]).
fn written<R, const N: usize>(
    paths: [(c_int, *const c_char); N],
    ok: impl Fn(&R) -> bool,
    call: impl FnOnce() -> R,
) -> R {
    wrote((b'W', false), paths, ok, call)
}

/// Runs `call`, which changes the file that it finds at the path ([`wrote`]): with `follow`, that is the file that a
/// link there names.
fn changed<R>(
    (follow, dirfd, path): (bool, c_int, *const c_char),
    ok: impl Fn(&R) -> bool,
    call: impl FnOnce() -> R,
) -> R {
    wrote((b'W', follow), [(dirfd, path)], ok, call)
}

/// Runs `call`, which makes a directory at each path of `paths` ([`wrote`]).
fn new_directory<R, const N: usize>(
    paths: [(c_int, *const c_char); N],
    ok: impl Fn(&R) -> bool,
    call: impl FnOnce() -> R,
) -> R {
    wrote((b'w', false), paths, ok, call)
}

/// Runs `call`, which can make a symbolic link at each path of `paths`, or below it ([`wrote`]).
fn new_link<R, const N: usize>(
    paths: [(c_int, *const c_char); N],
    ok: impl Fn(&R) -> bool,
    call: impl FnOnce() -> R,
) -> R {
    wrote((b'y', false), paths, ok, call)
}

/// Runs `call`, which gives the file at the path `from` another name at the path `to`, or makes a clone of it there
/// ([`wrote`]). Such a call reads `from`, which is the event `tag`.
fn copied<R>(
    (tag, from, to): (u8, (c_int, *const c_char), (c_int, *const c_char)),
    ok: impl Fn(&R) -> bool,
    call: impl FnOnce() -> R,
) -> R {
    let result = new_link([to], &ok, call);
    path_event(if ok(&result) { tag } else { LOOK }, from.0, from.1);
    result
}

/// Runs `call`, which can write each path of `paths`, relative to its directory, and records each write with the tag
/// `tag`: the call wrote the paths when `ok` holds for its result. With `follow`, the call follows a link at the end of
/// each path. The event of each path is in the record before the call ([`record::Intent`]), so a kill inside the call
/// keeps the write. A write that failed changed nothing. Its failure tells the image what is there ([`unwritten`]), and
/// a write that the host refused has an event too ([`finished`], [`refused`]).
///
/// The trace has no event of a link that the run made in a directory of its own. So an entry that a rename moves out of
/// there counts as a link.
fn wrote<R, const N: usize>(
    (tag, follow): (u8, bool),
    paths: [(c_int, *const c_char); N],
    ok: impl Fn(&R) -> bool,
    call: impl FnOnce() -> R,
) -> R {
    let saved = errno();
    let mut intents = paths.map(|(dirfd, path)| writing(b'W', (dirfd, path), follow));
    let tag = if intents.iter().any(Option::is_none) { b'y' } else { tag };
    let around = intents.each_mut().map(|intent| Around::before(intent.as_mut()?));
    set_errno(saved);
    let result = call();
    let (wrote, error) = (ok(&result).then_some(tag), errno());
    for (((dirfd, path), intent), around) in paths.into_iter().zip(intents).zip(around) {
        match intent {
            Some(intent) => finished(intent, wrote, error),
            None if wrote.is_none() => refused(dirfd, path, error),
            None => {}
        }
        if let Some(around) = around.filter(|_| wrote.is_some()) {
            around.after();
        }
    }
    if wrote.is_none() {
        unwritten(paths, error);
    }
    set_errno(error);
    result
}

/// Records what a write that failed with `error` tells the image. The call found an entry at the last of `paths`
/// (`EEXIST`), or a directory with entries there (`ENOTEMPTY`). The host refused it for the rights of a path or of the
/// directory above it ([`refusal`]). Each other failure comes from what is at a path, or from no directory above it.
#[cold]
fn unwritten<const N: usize>(paths: [(c_int, *const c_char); N], error: c_int) {
    let tag = match error {
        EEXIST => b'S',
        ENOTEMPTY => b'L',
        _ if refusal(error) => FAILED,
        _ => LOOK,
    };
    let last = matches!(tag, b'S' | b'L');
    for (dirfd, path) in paths.into_iter().skip(if last { N - 1 } else { 0 }) {
        // The class of a refusal ([`failure`]).
        set_errno(EACCES);
        path_event(tag, dirfd, path);
        if !last {
            recorded((dirfd, path), false, |path| {
                let mut dir = Text::<PATH>::new();
                if dir.push(above(path.as_bytes())) {
                    set_errno(EACCES);
                    path_event(tag, AT_FDCWD, dir.as_ptr());
                }
            });
        }
    }
}

/// The directory of the absolute path `path`. A `/` at the end of the path names no entry.
fn above(path: &[u8]) -> &[u8] {
    let name = path.iter().rposition(|&byte| byte != b'/').map_or(0, |at| at + 1);
    let parent = path[..name].iter().rposition(|&byte| byte == b'/').unwrap_or(0);
    &path[..parent.max(1).min(path.len())]
}

/// Runs `call`, which removes or moves an entry, as [`written`] does. Then a look at each path records what the call
/// took away.
fn removed<R, const N: usize>(
    paths: [(c_int, *const c_char); N],
    ok: impl Fn(&R) -> bool,
    call: impl FnOnce() -> R,
) -> R {
    let result = written(paths, &ok, call);
    for (dirfd, path) in paths.into_iter().filter(|_| ok(&result)) {
        path_event(LOOK, dirfd, path);
    }
    result
}

/// The lookups of a path that the validator repeats on this host. A sample of a directory takes each one.
#[cfg(target_os = "macos")]
const SAMPLED: [Call; 2] = [Call::Stat, Call::Lstat];
#[cfg(target_os = "linux")]
const SAMPLED: [Call; 4] = [Call::Stat, Call::Lstat, Call::Statx, Call::Lstatx];

/// The directory of a path that a call can write, and what each lookup of [`SAMPLED`] gave for it before the call.
/// A write of an entry changes its directory. So a later reply of the directory can differ from an earlier one, and
/// only these samples show that the image made the difference, and that no other writer did.
struct Around {
    dir: Text<PATH>,
    before: [([u8; 188], u8); SAMPLED.len()],
}

impl Around {
    /// Samples the directory of the path of `intent` before its call. `None` for a directory that the trace leaves
    /// out, or that does not fit.
    fn before(intent: &mut record::Intent) -> Option<Self> {
        let state = tracing()?;
        // The event after its tag is the path and its NUL byte.
        let path = intent.body().strip_suffix(b"\0")?;
        let mut dir = Text::new();
        if !dir.push(above(path)) || private(state, dir.as_bytes()) {
            return None;
        }
        let mut before = [([0; 188], 0); SAMPLED.len()];
        for (op, (fields, len)) in SAMPLED.into_iter().zip(&mut before) {
            *len = sample(op, dir.as_ptr(), fields);
        }
        Some(Self { dir, before })
    }

    /// Samples the directory again after the call wrote. Each lookup whose reply changed gives two events: the reply
    /// before the call (`b`), and the reply after it (`a`).
    fn after(&self) {
        for (op, (before, len)) in SAMPLED.into_iter().zip(&self.before) {
            let mut after = [0; 188];
            let (was, now) = (
                usize::from(*len),
                usize::from(sample(op, self.dir.as_ptr(), &mut after)),
            );
            if was != 0 && now != 0 && before[..was] != after[..now] {
                record::reply(op, (Validation::Before, false), &before[..was], self.dir.event());
                record::reply(op, (Validation::After, false), &after[..now], self.dir.event());
            }
        }
    }
}

/// What the lookup `op` gives for `path` now: the bytes of its value in `fields` ([`record::packed`]), or 0 with none.
fn sample(op: Call, path: *const c_char, fields: &mut [u8; 188]) -> u8 {
    let mut buffer = [0u64; 32];
    let error = match lookup(op, path, buffer.as_mut_ptr().cast()) {
        0 => 0,
        _ => errno(),
    };
    // SAFETY: a success initialized the native reply of this lookup, which the buffer holds.
    let value = unsafe { record::packed(op, buffer.as_ptr().cast(), error, fields) };
    value.map_or(0, |value| u8::try_from(value.len()).unwrap_or(0))
}

/// Repeats the lookup `op` of `path` into `buffer`, which holds each native reply.
#[cfg(target_os = "macos")]
fn lookup(op: Call, path: *const c_char, buffer: *mut c_void) -> c_int {
    static STAT: AtomicUsize = AtomicUsize::new(0);
    static LSTAT: AtomicUsize = AtomicUsize::new(0);
    let (slot, name) = match op {
        Call::Stat => (&STAT, c"stat"),
        _ => (&LSTAT, c"lstat"),
    };
    // SAFETY: the type is that of `stat` and of `lstat`. The path ends with a NUL byte, and the buffer holds a stat.
    unsafe { call(slot, name, -1, |next: PathBuffer| next(path, buffer)) }
}
#[cfg(target_os = "linux")]
use glibc::lookup;

/// Whether a call that failed with `error` failed because the host refused its access: the rights of the path, a
/// read-only file system, or the write rule of the kernel (Seatbelt on macOS, Landlock on Linux).
fn refusal(error: c_int) -> bool {
    matches!(error, EACCES | EPERM | EROFS)
}

/// Ends the event of a write before its call ([`writing`]) with the tag `wrote` of a call that wrote the path. With
/// none, the call failed with `error`, and a write that the host refused is `V`, so subrosa can name its path in a
/// failure.
fn finished(intent: record::Intent, wrote: Option<u8>, error: c_int) {
    intent.commit(match (wrote, refusal(error)) {
        (Some(tag), _) => tag,
        (None, true) => b'V',
        (None, false) => b'-',
    });
}

/// Records `V` for a write of `path`, relative to the directory `dirfd`, that the host refused with `error`, when the
/// trace leaves out the path ([`writing`]): a write rule refuses a write into the store. The call changed nothing, so
/// its event comes after it.
fn refused(dirfd: c_int, path: *const c_char, error: c_int) {
    if !refusal(error) || path.is_null() || tracing().is_none() {
        return;
    }
    let mut full = Text::<PATH>::new();
    // SAFETY: the path ends with a NUL byte.
    if absolute(dirfd, unsafe { CStr::from_ptr(path) }, &mut full) {
        push([b"V", full.event()]);
    }
}

/// Runs `call`, which lists the directory `path`, relative to the directory `dirfd`, and records the listing, or the
/// lookup that failed.
fn scanned((dirfd, path): (c_int, *const c_char), ok: impl Fn(&c_int) -> bool, call: impl FnOnce() -> c_int) -> c_int {
    let result = call();
    path_event(if ok(&result) { b'L' } else { FAILED }, dirfd, path);
    result
}

/// Runs `call`, which makes a file or a directory from the template `template` and writes its name into the template,
/// and records the write with the tag `tag` as [`wrote`] does. The event holds the template before the call, with the
/// tag `-`: a kill inside the call leaves no name of a file that the call can have made, so the record misses the write.
/// The call replaces the `X` of the last name of the template, so the event takes that name after the call, which has
/// its length.
fn made<R>((tag, template): (u8, *mut c_char), ok: impl Fn(&R) -> bool, call: impl FnOnce() -> R) -> R {
    let saved = errno();
    let mut intent = writing(b'-', (AT_FDCWD, template), false);
    let around = intent.as_mut().and_then(Around::before);
    set_errno(saved);
    let result = call();
    let (made, error) = (ok(&result).then_some(tag), errno());
    if let Some(around) = around.filter(|_| made.is_some()) {
        around.after();
    }
    match intent {
        Some(mut intent) => {
            // SAFETY: the template ends with a NUL byte.
            let name = unsafe { CStr::from_ptr(template) }.to_bytes();
            let name = name.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
            let body = intent.body();
            // The event is its tag, the path, and its NUL byte.
            let path = body.len().checked_sub(1).map(|len| &mut body[..len]);
            match path.and_then(|path| path.len().checked_sub(name.len()).map(|at| &mut path[at..])) {
                Some(last) => last.copy_from_slice(name),
                None => gap(),
            }
            finished(intent, made, error);
        }
        None if made.is_none() => refused(AT_FDCWD, template, error),
        None => {}
    }
    if made.is_none() {
        unwritten([(AT_FDCWD, template.cast_const())], error);
    }
    set_errno(error);
    result
}

/// The event of a write of `path`, relative to the directory `dirfd`, before the call, with the tag that a kill inside the
/// call leaves. With `follow`, the call follows a link at the end of the path. `None` for a path that the trace leaves
/// out, unless it is below the package of the run ([`sourced`]). A path whose absolute form the image cannot know, or
/// that does not fit, is a gap.
fn writing(tag: u8, (dirfd, path): (c_int, *const c_char), follow: bool) -> Option<record::Intent> {
    let state = tracing()?;
    if path.is_null() {
        return None;
    }
    let mut full = Text::<PATH>::new();
    // SAFETY: the path ends with a NUL byte.
    match located(dirfd, unsafe { CStr::from_ptr(path) }, &mut full) {
        Some(true) => {}
        Some(false) => return None,
        None => {
            gap();
            return None;
        }
    }
    random_device(full.as_bytes());
    if skipped(state, &mut full, follow) && !sourced(state, full.as_bytes()) {
        return None;
    }
    record::intent([&[tag], full.event()])
}

fn fopen_flags(mode: *const c_char) -> c_int {
    if mode.is_null() {
        return 0;
    }
    // SAFETY: the mode ends with a NUL byte.
    let mode = unsafe { CStr::from_ptr(mode) }.to_bytes();
    let update = mode.contains(&b'+');
    if mode.first() == Some(&b'r') {
        return if update { O_RDWR } else { 0 };
    }
    let access = if update { O_RDWR } else { O_WRONLY };
    let create = if mode.contains(&b'x') {
        O_CREAT | O_EXCL
    } else {
        O_CREAT
    };
    if mode.first() == Some(&b'w') {
        access | create | O_TRUNC
    } else {
        access | create
    }
}

/// The working directory changed, so the image keeps it again.
fn moved() {
    if tracing().is_some() {
        let saved = errno();
        keep_directory();
        set_errno(saved);
    }
}

/// Whether a delegated Cargo read came from the active generated directory.
pub(crate) fn serves(path: &[u8]) -> bool {
    tracing().is_some_and(|state| record::served_path(state.serve.as_bytes(), path))
}

/// The served file for `path` relative to `dirfd`. `SUBROSA_TRACE_SERVE` maps `<root>/<rest>` to
/// `<dir>/<name>` when `<rest>` ends in `Cargo.toml` or `Cargo.lock`. `<name>` is the flat name of `<rest>`
/// ([`record::served`]).
fn serving(dirfd: c_int, path: *const c_char) -> Option<Text<PATH>> {
    let state = tracing()?;
    let serve = state.serve.as_bytes();
    if serve.is_empty() || path.is_null() {
        return None;
    }
    // SAFETY: the path ends with a NUL byte.
    let path = unsafe { CStr::from_ptr(path) };
    let named =
        |name: &[u8]| (path.to_bytes().strip_suffix(name)).is_some_and(|head| head.is_empty() || head.ends_with(b"/"));
    if !named(b"Cargo.toml") && !named(b"Cargo.lock") {
        return None;
    }
    let newline = serve.iter().position(|&byte| byte == b'\n')?;
    let (root, dir) = (&serve[..newline], &serve[newline + 1..]);
    let saved = errno();
    let mut full = Text::<PATH>::new();
    let found = absolute(dirfd, path, &mut full);
    set_errno(saved);
    let rest = (full.as_bytes().strip_prefix(root)?.strip_prefix(b"/")).filter(|_| found)?;
    let mut served = Text::new();
    (served.push(dir) && served.push(b"/") && record::served(rest, &mut served)).then_some(served)
}

/// Calls the native operation on the generated Cargo file when it exists. Records the path that supplied the result.
fn served<R: Copy>(
    dirfd: c_int,
    path: *const c_char,
    failed: impl Fn(R) -> bool,
    call: impl Fn(c_int, *const c_char) -> R,
    observe: impl FnOnce(Option<&Text<PATH>>, R),
) -> R {
    if tracing().is_none() {
        return call(dirfd, path);
    }
    let finish = |file: Option<&Text<PATH>>, result| {
        let saved = errno();
        observe(file, result);
        set_errno(saved);
        result
    };
    if let Some(file) = serving(dirfd, path) {
        let result = call(AT_FDCWD, file.as_ptr());
        if !failed(result) || !matches!(errno(), ENOENT | ENOTDIR) {
            return finish(Some(&file), result);
        }
    }
    finish(None, call(dirfd, path))
}

/// A read or lookup of a generated regular file names its exact store path. Other generated replies lack a stable key.
fn selected_event(tag: u8, dirfd: c_int, requested: *const c_char, file: Option<&Text<PATH>>) {
    match file {
        Some(file) if matches!(tag, b'R' | b'S') => push([&[tag], file.event()]),
        Some(_) => gap(),
        None => path_event(tag, dirfd, requested),
    }
}

/// Asks for the rights `mode` of `path`, relative to the directory `dirfd`, with `call`, and records each right that the
/// host gave, or else the lookup.
fn accessed(dirfd: c_int, path: *const c_char, mode: c_int, call: impl Fn(c_int, *const c_char) -> c_int) -> c_int {
    let observe = |file: Option<&Text<PATH>>, result| {
        if result != 0 || mode == F_OK || file.is_some() {
            return selected_event(if result == 0 { b'S' } else { FAILED }, dirfd, path, file);
        }
        recorded((dirfd, path), true, |path| {
            for (_, call) in RIGHTS.into_iter().filter(|(right, _)| mode & right != 0) {
                record::reply(call, (Validation::Repeat, LOADS.load(Relaxed)), &[1], path.event());
            }
        });
    };
    served(dirfd, path, |result| result < 0, call, observe)
}

fn reads(flags: c_int) -> bool {
    flags & O_ACCMODE == 0 && flags & (O_CREAT | O_TRUNC) == 0
}

/// The absolute form of `path`, relative to the directory `dirfd` or the working directory, into `out`, which is empty.
/// Returns `false` when the image cannot know the directory, or when the path does not fit. A test that names a path of its
/// checkout by the absolute name, or by a name from a directory outside it, knows its place ([`placed`]): a trace gives
/// each path from the root of the checkout, and the same test in another checkout can name another path.
fn absolute(dirfd: c_int, path: &CStr, out: &mut Text<PATH>) -> bool {
    let mut path = path.to_bytes();
    if path.first() == Some(&b'/') {
        placed(inside(path) == Some(true));
        return out.push(path);
    }
    while let Some(rest) = path.strip_prefix(b"./") {
        path = rest;
    }
    let base = match dirfd {
        AT_FDCWD => {
            directory(out);
            !out.as_bytes().is_empty()
        }
        _ => dir_of(dirfd, out),
    };
    placed(inside(out.as_bytes()) == Some(false));
    base && (path.is_empty() || path == b"." || (out.push(b"/") && out.push(path)))
}

/// Whether the record holds each library of the start. A lookup of the loader tells the image no place.
static MAPPED: AtomicBool = AtomicBool::new(false);

/// Whether `path` is in the checkout of the test. `None` for a path that the trace leaves out, which is the same for each
/// checkout, for an image of no test, and before the program starts.
fn inside(path: &[u8]) -> Option<bool> {
    let state = tracing().filter(|state| MAPPED.load(Relaxed) && !state.checkout.as_bytes().is_empty())?;
    (!under(state.skip.as_bytes(), path)).then(|| under(state.checkout.as_bytes(), path))
}

/// The image came to a path in a way that depends on where its checkout is, when `known` holds.
fn placed(known: bool) {
    if known {
        record::mark(record::PLACE);
    }
}

/// The absolute form of `path` into `out`, as [`absolute`] gives it. An empty path is the open file `dirfd`: `Some(false)`
/// when it has no name ([`named`]), so it is neither an input nor an effect. `None` when the image cannot know the form.
fn located(dirfd: c_int, path: &CStr, out: &mut Text<PATH>) -> Option<bool> {
    match path.is_empty() && dirfd != AT_FDCWD {
        true => named(dirfd, out),
        false => absolute(dirfd, path, out).then_some(true),
    }
}

/// The path that `link`, a link of procfs, leads to, into `out`.
#[cfg(target_os = "linux")]
fn target(link: *const c_char, out: &mut Text<PATH>) -> bool {
    // SAFETY: the link ends with a NUL byte, and the buffer holds `PATH - 1` bytes.
    let len = unsafe { real::readlink(link, out.buffer().as_mut_ptr().cast(), PATH - 1) };
    // SAFETY: the link wrote its first `len` bytes.
    usize::try_from(len).map(|len| unsafe { out.set_len(len) }).is_ok()
}

fn dir_of(fd: c_int, out: &mut Text<PATH>) -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut link = Text::<64>::new();
        link.push(b"/proc/self/fd/") && link.number(u64::try_from(fd).unwrap_or(u64::MAX)) && target(link.as_ptr(), out)
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `F_GETPATH` writes at most `PATH` bytes into the buffer.
        if unsafe { fcntl(fd, host::F_GETPATH, out.buffer().as_mut_ptr().cast::<c_char>()) } < 0 {
            return false;
        }
        // SAFETY: a success wrote a path that ends with a NUL byte.
        unsafe { out.written() };
        true
    }
}

/// Whether the text of `path` is under a prefix of `SUBROSA_TRACE_SKIP`.
fn private(state: &State, path: &[u8]) -> bool {
    #[cfg(target_os = "linux")]
    procfs(path);
    under(state.skip.as_bytes(), path)
}

/// Whether the trace leaves out `path`, the absolute path of a call that follows a link at its end with `follow`: it is
/// under a prefix of `SUBROSA_TRACE_SKIP`. A run can make a link in a directory of its own, a prefix before the empty
/// line. A path that leaves each prefix through such a link, or through `..`, names an input or an effect.
fn skipped(state: &State, path: &mut Text<PATH>, follow: bool) -> bool {
    if !private(state, path.as_bytes()) {
        return false;
    }
    let error = errno();
    let out = leads_out(state, path, follow);
    set_errno(error);
    placed(out && inside(path.as_bytes()) == Some(true));
    !out
}

/// The most links that a lookup of one path follows, as on Linux.
const LINKS: usize = 40;

/// Follows each link and each `..` of `path` below a directory of the run, until the path is under no prefix. `path`
/// then takes that form, and a later link on it stays. `false` when no form leaves the prefixes, for more than [`LINKS`]
/// links, and for a form that does not fit. A name that is not there is no link.
// Its texts take their stack only for a path of the run.
#[inline(never)]
fn leads_out(state: &State, path: &mut Text<PATH>, follow: bool) -> bool {
    let skip = state.skip.as_bytes();
    let own = &skip[..skip.windows(2).position(|pair| pair == b"\n\n").unwrap_or(0)];
    // The place with no link, then what follows it from `at`.
    let (mut place, mut rest) = (Text::<PATH>::new(), Text::<PATH>::new());
    if !under(own, path.as_bytes()) || !rest.push(path.as_bytes()) {
        return false;
    }
    let (mut at, mut links, mut moved) = (0, 0, false);
    loop {
        let left = &rest.as_bytes()[at..];
        let start = left.iter().position(|&byte| byte != b'/').unwrap_or(left.len());
        let len = left[start..]
            .iter()
            .position(|&byte| byte == b'/')
            .unwrap_or(left.len() - start);
        let name = &left[start..start + len];
        if moved && !matches!(name, b"." | b"..") {
            let mut form = Text::new();
            if form.push(place.as_bytes())
                && form.push(left)
                && (form.len() > 0 || form.push(b"/"))
                && !private(state, form.as_bytes())
            {
                *path = form;
                return true;
            }
            moved = false;
        }
        at += start + len;
        let parent = place.len();
        match name {
            b"" => return false,
            b"." => {}
            b".." => {
                place.truncate(place.as_bytes().iter().rposition(|&byte| byte == b'/').unwrap_or(0));
                moved = true;
            }
            _ if !(place.push(b"/") && place.push(name)) => return false,
            _ if at == rest.len() && !follow || !under(own, place.as_bytes()) => {}
            _ => {
                let mut link = Text::<PATH>::new();
                link.push(b"/");
                let buffer = link.buffer()[1..].as_mut_ptr().cast();
                // SAFETY: the path ends with a NUL byte, and the buffer holds `PATH - 2` bytes and a NUL byte.
                let read = unsafe { real::readlink(place.as_ptr(), buffer, PATH - 2) };
                let Ok(read @ 1..) = usize::try_from(read) else {
                    continue;
                };
                // SAFETY: the link wrote its `read` bytes after the first byte.
                unsafe { link.set_len(1 + read) };
                links += 1;
                if links > LINKS || !link.push(&rest.as_bytes()[at..]) {
                    return false;
                }
                let absolute = link.as_bytes()[1] == b'/';
                place.truncate(if absolute { 0 } else { parent });
                (rest, at, moved) = (link, usize::from(absolute), true);
            }
        }
    }
}

/// Marks `PLACE` when `path` names an entry of procfs that gives a process where it runs: its working directory, its
/// environment, its program, or the path of one of its descriptors or maps, by `self`, `thread-self`, or a process ID, and
/// by a thread of `task`. procfs gives no hook its caller, so the mark `LOADED` holds for each caller once the image
/// called `dlopen` ([`LOADS`]).
#[cfg(target_os = "linux")]
fn procfs(path: &[u8]) {
    let Some(rest) = path.strip_prefix(b"/proc/") else {
        return;
    };
    let mut parts = rest.split(|&byte| byte == b'/').skip(1);
    let mut entry = parts.next();
    if entry == Some(b"task") {
        entry = parts.nth(1);
    }
    let later = LOADS.load(Relaxed);
    match entry {
        Some(b"environ") if later => record::listed(),
        Some(b"cwd" | b"fd") if later => record::mark(record::LOADED),
        _ => {}
    }
    placed(matches!(
        entry,
        Some(b"environ" | b"cwd" | b"fd" | b"exe" | b"maps" | b"smaps" | b"numa_maps" | b"map_files")
    ));
}

/// Whether `path` is below the package of the run of a build script in the store: it is under a prefix of
/// `SUBROSA_TRACE_SOURCE`. A run that has no such package has no prefix.
fn sourced(state: &State, path: &[u8]) -> bool {
    under(state.source.as_bytes(), path)
}

/// Each line is a prefix. One with a `/` at its end names its directory too.
fn under(prefixes: &[u8], path: &[u8]) -> bool {
    (prefixes.split(|&byte| byte == b'\n'))
        .any(|prefix| !prefix.is_empty() && (path.starts_with(prefix) || prefix.strip_suffix(b"/") == Some(path)))
}

/// Memory for one start of a child, from `mmap`: its environment and its event. A child of `vfork` shares the memory of
/// its parent, so this takes no static buffer.
struct Scratch {
    base: *mut u8,
    len: usize,
    used: usize,
}

impl Scratch {
    fn new(len: usize) -> Option<Self> {
        // SAFETY: an anonymous private map has no precondition.
        let base = unsafe { mmap(ptr::null_mut(), len, PROT_READ_WRITE, MAP_PRIVATE_ANONYMOUS, -1, 0) };
        (base as isize != -1).then_some(Self {
            base: base.cast(),
            len,
            used: 0,
        })
    }

    fn pointers(&mut self, count: usize) -> Option<*mut *const c_char> {
        Some(self.take(count.checked_mul(size_of::<*const c_char>())?)?.cast())
    }

    /// `len` bytes aligned for a pointer.
    fn take(&mut self, len: usize) -> Option<*mut u8> {
        let at = self.used.next_multiple_of(align_of::<usize>());
        let end = at.checked_add(len).filter(|&end| end <= self.len)?;
        self.used = end;
        // SAFETY: `at` is within the map.
        Some(unsafe { self.base.add(at) })
    }

    /// Copies `parts` one after the other, with one NUL byte at the end.
    fn text(&mut self, parts: &[&[u8]]) -> Option<*const c_char> {
        let len = parts.iter().map(|part| part.len()).sum::<usize>() + 1;
        let start = self.take(len)?;
        let mut at = start;
        for part in parts {
            // SAFETY: the scratch holds `len` bytes at `start`.
            unsafe {
                ptr::copy_nonoverlapping(part.as_ptr(), at, part.len());
                at = at.add(part.len());
            }
        }
        // SAFETY: as above.
        unsafe { *at = 0 };
        Some(start.cast_const().cast())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // SAFETY: the map is this scratch alone.
        unsafe { munmap(self.base.cast(), self.len) };
    }
}

/// Visit a null-terminated argument or environment vector once. A null vector has no entries.
fn entries(mut list: *const *const c_char) -> impl Iterator<Item = *const c_char> {
    core::iter::from_fn(move || {
        // SAFETY: each live pointer names a C string. The last pointer is null.
        unsafe {
            if list.is_null() || (*list).is_null() {
                return None;
            }
            let entry = *list;
            list = list.add(1);
            Some(entry)
        }
    })
}

fn strings(list: *const *const c_char) -> impl Iterator<Item = &'static [u8]> {
    // SAFETY: each entry names a C string that lives for the call.
    entries(list).map(|entry| unsafe { CStr::from_ptr(entry) }.to_bytes())
}

/// Child startup data: token, environment, program, and backing memory. When subrosa starts in place of the program, also
/// holds the path and the arguments of subrosa ([`routed`]).
struct Start {
    token: Text<TOKEN>,
    program: Text<PATH>,
    argc: usize,
    arguments: usize,
    env: *const *const c_char,
    route: Option<(*const c_char, *const *const c_char)>,
    scratch: Scratch,
}

impl Start {
    /// Prepares the start of the program `file` with `argv` and the environment `env`. `searched` holds when the
    /// start searches `PATH` for it. Returns `None` when tracing is inactive, an outer library call already prepares
    /// startup, or another tracer already observes the program.
    fn new(file: *const c_char, argv: *const *const c_char, env: *const *const c_char, searched: bool) -> Option<Self> {
        let state = tracing()?;
        if file.is_null() {
            return None;
        }
        let mut preload = None;
        let mut given = 0;
        for (index, text) in strings(env).enumerate() {
            given = index + 1;
            if let Some(value) = text.strip_prefix(PRELOAD).and_then(|rest| rest.strip_prefix(b"=")) {
                if let Some(Loader { prefix, .. }) = bootstrap(value) {
                    // macOS execvp can call execve with our prepared vector. A nested sr instead
                    // starts a separate trace and sends back its events.
                    if state.prefix.as_bytes() != prefix {
                        if state.document.is_some() {
                            gap();
                        }
                        opened(prefix);
                    }
                    return None;
                }
                preload = Some((index, value));
            } else if let Some(name) = text.strip_prefix(b"SUBROSA_TRACE=")
                && name.starts_with(b"detached-")
                && record::OWN.load(Relaxed)
            {
                opened(name);
                return None;
            }
        }
        let saved = errno();
        let start = (|| {
            let mut token = Text::new();
            let number = NEXT.fetch_add(1, Relaxed);
            let named = token.push(state.token.as_bytes()) && token.push(b".") && token.number(u64::from(number));
            let mut program = Text::new();
            // SAFETY: the file ends with a NUL byte.
            let file = unsafe { CStr::from_ptr(file) };
            let found = match searched {
                true => search(file, &mut program),
                false => absolute(AT_FDCWD, file, &mut program),
            };
            if !found {
                program.truncate(0);
            } else if private(state, program.as_bytes()) {
                // A link in a directory of the run can lead to a program elsewhere, whose bytes are an input.
                path_event(b'R', AT_FDCWD, program.as_ptr());
            }
            let (argc, arguments) = strings(argv).fold((0, 0), |(n, bytes), arg| (n + 1, bytes + arg.len() + 1));
            let route = (argc + 10) * size_of::<usize>() + PATH + ELF;
            let len = (given + 2) * size_of::<usize>()
                + 5 * PATH
                + 2 * TOKEN
                + arguments
                + if cfg!(target_os = "macos") { 513 } else { 0 }
                + route
                + 64
                + preload.map_or(0, |(_, value)| value.len());
            let mut scratch = Scratch::new(len.next_multiple_of(4096))?;
            if !named {
                return None;
            }
            #[cfg(target_os = "linux")]
            if found && supervised(state, &program, &mut scratch) {
                unseen(state, program.as_bytes());
                let route = if state.supervisor.as_bytes().is_empty()
                    || state.supervisor.as_bytes() == program.as_bytes()
                    || preload.is_some_and(|(_, value)| !value.is_empty())
                {
                    // Do not run a caller's libraries inside the supervisor. No record means no reuse.
                    None
                } else {
                    Some(supervisor(state, &program, token.as_bytes(), argv, &mut scratch)?)
                };
                return Some(Self {
                    token,
                    program,
                    argc,
                    arguments,
                    env,
                    route,
                    scratch,
                });
            }
            #[cfg(target_os = "linux")]
            let launch = false;
            #[cfg(target_os = "macos")]
            let launch = match foreign(&program) {
                true if launcher(state, &program) => true,
                true => {
                    unseen(state, program.as_bytes());
                    return Some(Self {
                        token,
                        program,
                        argc,
                        arguments,
                        env,
                        route: None,
                        scratch,
                    });
                }
                false => false,
            };
            let list = scratch.pointers(given + 2)?;
            if given != 0 {
                // SAFETY: the first `given` entries are live until the call returns. Scratch is private.
                unsafe { ptr::copy_nonoverlapping(env, list, given) };
            }
            let mut end = given;
            let prefix = state.prefix.as_bytes();
            let marker = if matches!(preload, Some((_, []))) {
                b".sr+"
            } else {
                b".sr-"
            };
            let link = scratch.text(&[prefix, marker, token.as_bytes()])?;
            static LINK: AtomicUsize = AtomicUsize::new(0);
            // SAFETY: both paths end with NUL. Use the real symlink to keep this private write out of the trace.
            if unsafe {
                call(&LINK, c"symlink", -1, |next: TwoPaths| {
                    next(state.preload.as_ptr(), link)
                })
            } != 0
            {
                return None;
            }
            let (at, separator, value) = match preload {
                Some((index, [])) => (index, b"".as_slice(), b"".as_slice()),
                Some((index, value)) => (index, b":".as_slice(), value),
                None => {
                    end += 1;
                    (given, b"".as_slice(), b"".as_slice())
                }
            };
            let entry = scratch.text(&[PRELOAD, b"=", prefix, marker, token.as_bytes(), separator, value])?;
            // SAFETY: the index replaces the caller's loader entry or appends one.
            unsafe { *list.add(at) = entry };
            // SAFETY: the last slot terminates the array.
            unsafe { *list.add(end) = ptr::null() };
            let route = if found
                && !state.supervisor.as_bytes().is_empty()
                && preload.is_none_or(|(_, value)| value.is_empty())
                && !record::OWN.load(Relaxed)
                && compiles(state.programs.as_bytes(), program.as_bytes(), argv)
                // A caller can try each path itself. Let the kernel reject an unusable candidate.
                && runnable(&program)
            {
                let role = if launch {
                    c"--sr-launch-program"
                } else {
                    c"--sr-program"
                };
                let head = [
                    role.as_ptr(),
                    state.programs.as_ptr(),
                    state.preload.as_ptr(),
                    link,
                    scratch.text(&[program.as_bytes()])?,
                ];
                Some(routed(state, &head, argv, &mut scratch)?)
            } else if launch {
                let head = [c"--sr-launch".as_ptr(), scratch.text(&[program.as_bytes()])?];
                Some(routed(state, &head, argv, &mut scratch)?)
            } else {
                None
            };
            Some(Self {
                token,
                program,
                argc,
                arguments,
                env: list.cast_const(),
                route,
                scratch,
            })
        })();
        set_errno(saved);
        if start.is_none() {
            gap();
        }
        start
    }

    /// The event `tag` of the start, with the arguments `argv`, in the memory of the start.
    fn event(&mut self, tag: u8, argv: *const *const c_char) -> &[u8] {
        if tracing().is_none() {
            return &[];
        }
        let mut cwd = Text::new();
        directory(&mut cwd);
        let mut count = Text::<24>::new();
        count.number(self.argc as u64);
        let head = [
            self.token.as_bytes(),
            cwd.as_bytes(),
            self.program.as_bytes(),
            count.as_bytes(),
        ];
        let fields: usize = head.iter().map(|field| field.len() + 1).sum();
        // A script can disappear before the parent exits. Keep its interpreter for the explanation.
        // The kernel can run a different image after this read. This name never proves what ran.
        #[cfg(target_os = "macos")]
        let mut bytes = [0; macho::BYTES];
        #[cfg(target_os = "macos")]
        let interpreter = {
            let saved = errno();
            let head = start_of(&self.program, &mut bytes);
            set_errno(saved);
            macho::interpreter(head)
        };
        #[cfg(not(target_os = "macos"))]
        let interpreter: Option<&[u8]> = None;
        let len = 1 + fields + self.arguments + interpreter.map_or(0, |path| path.len() + 1);
        let Some(start) = self.scratch.take(len) else {
            return &[];
        };
        // SAFETY: the scratch holds `len` bytes at `start`, which the tag and each field with its NUL byte fill.
        unsafe {
            *start = tag;
            let mut at = start.add(1);
            let mut put = |field: &[u8]| {
                ptr::copy_nonoverlapping(field.as_ptr(), at, field.len());
                at = at.add(field.len());
                *at = 0;
                at = at.add(1);
            };
            head.into_iter().for_each(&mut put);
            strings(argv).for_each(&mut put);
            if let Some(path) = interpreter {
                put(path);
            }
            core::slice::from_raw_parts(start, len)
        }
    }
}

/// The first bytes of the file `program`. Empty for one that does not read, or that is no regular file.
#[cfg(target_os = "macos")]
fn start_of<'a>(program: &Text<PATH>, bytes: &'a mut [u8; macho::BYTES]) -> &'a [u8] {
    if program.as_bytes().is_empty() {
        return &[];
    }
    // Avoid opening devices and pipes.
    if !regular(program) {
        return &[];
    }
    // SAFETY: the path ends in NUL. O_NONBLOCK (4) also covers a replacement pipe.
    let fd = unsafe { real::open(program.as_ptr(), O_CLOEXEC | 4, 0) };
    if fd < 0 {
        return &[];
    }
    // SAFETY: read fills at most the size of the array. This call owns the descriptor until close.
    let size = unsafe { read(fd, bytes.as_mut_ptr().cast(), bytes.len()) };
    // SAFETY: the descriptor is still open.
    match unsafe { real::close(fd) } {
        0 => &bytes[..usize::try_from(size).unwrap_or(0)],
        _ => &[],
    }
}

/// Whether the kernel runs a program that loads no tracer for the file `program`: the file, or the interpreter of a script.
#[cfg(target_os = "macos")]
fn foreign(program: &Text<PATH>) -> bool {
    let mut bytes = [[0; macho::BYTES]; 2];
    let [own, other] = &mut bytes;
    let head = start_of(program, own);
    let Some(path) = macho::interpreter(head) else {
        return macho::foreign(head);
    };
    let mut program = Text::new();
    program.push(path) && macho::foreign(start_of(&program, other))
}

/// Whether `program` is a launcher of the developer tools, as `/usr/bin/cc` and each other name of its file. A launcher
/// loads no tracer, and only starts the tool of its name in the selected developer directory. subrosa starts that tool
/// in the same way, so the trace holds the tool and its children. An image of subrosa starts the launcher itself.
#[cfg(target_os = "macos")]
fn launcher(state: &State, program: &Text<PATH>) -> bool {
    // Darwin has the device in the first four bytes, and the number of the file in the second word.
    let file = |path: *const c_char| {
        let mut stat = [0u64; 32];
        (lookup(Call::Stat, path, stat.as_mut_ptr().cast()) == 0).then_some((stat[0] & 0xFFFF_FFFF, stat[1]))
    };
    !state.supervisor.as_bytes().is_empty()
        && !record::OWN.load(Relaxed)
        && file(program.as_ptr()).is_some_and(|own| file(c"/usr/bin/cc".as_ptr()) == Some(own))
}

/// Whether the trace leaves out the absolute path `path`, which else takes its form outside ([`skipped`]).
pub(crate) fn skips(path: &mut Text<PATH>, follow: bool) -> bool {
    tracing().is_some_and(|state| skipped(state, path, follow))
}

/// Whether subrosa supervises host ELF `program` instead of starting it directly. Routes images without
/// interpreters or with Go notes, which bypass tracer hooks, and programs that AppArmor confines, which cannot open the
/// tracer. subrosa never supervises itself. Unrunnable programs and programs gaining privileges start unchanged.
/// Privileges include set-user-ID, set-group-ID, and file capabilities. subrosa filters would remove them.
#[cfg(target_os = "linux")]
fn supervised(state: &State, program: &Text<PATH>, scratch: &mut Scratch) -> bool {
    let Some(buffer) = scratch.take(ELF) else {
        return false;
    };
    // SAFETY: the program ends with a NUL byte.
    if unsafe { real::access(program.as_ptr(), X_OK) } != 0 {
        return false;
    }
    // SAFETY: as above.
    let fd = unsafe { real::open(program.as_ptr(), O_CLOEXEC, 0) };
    if fd < 0 {
        return false;
    }
    // SAFETY: the scratch holds `ELF` bytes at `buffer`, which nothing else takes.
    let buffer = unsafe { core::slice::from_raw_parts_mut(buffer, ELF) };
    let supervised = (elf::unhooked(fd, buffer) || confined(state, fd)) && !elf::privileged(fd);
    // SAFETY: `fd` is open, and nothing else closes it.
    unsafe { real::close(fd) };
    supervised
}

/// Whether AppArmor confines the program `fd`: a profile has the path or the file name of this installed program. A
/// program of the project can have the same name, and no profile confines it.
#[cfg(target_os = "linux")]
fn confined(state: &State, fd: c_int) -> bool {
    let (names, mut path) = (state.confined.as_bytes(), Text::new());
    if names.is_empty() || !dir_of(fd, &mut path) || !path.as_bytes().starts_with(b"/usr/") {
        return false;
    }
    let path = path.as_bytes();
    let file = path.rsplit(|&byte| byte == b'/').next();
    names
        .split(|&byte| byte == b'\n')
        .any(|name| name == path || Some(name) == file)
}

/// The start of subrosa in place of a program with the arguments `argv`: only subrosa sees the arguments `head` before
/// them. It starts the program with the original environment.
fn routed(
    state: &State,
    head: &[*const c_char],
    argv: *const *const c_char,
    scratch: &mut Scratch,
) -> Option<(*const c_char, *const *const c_char)> {
    let sr = state.supervisor.as_ptr();
    let list = scratch.pointers(head.len() + entries(argv).count() + 2)?;
    let texts = [sr].into_iter().chain(head.iter().copied()).chain(entries(argv));
    for (at, text) in texts.chain([ptr::null()]).enumerate() {
        // SAFETY: the scratch holds the path of subrosa, each argument, and the terminating null.
        unsafe { *list.add(at) = text };
    }
    Some((sr, list.cast_const()))
}

/// The start of subrosa as the supervisor of `program`.
#[cfg(target_os = "linux")]
fn supervisor(
    state: &State,
    program: &Text<PATH>,
    token: &[u8],
    argv: *const *const c_char,
    scratch: &mut Scratch,
) -> Option<(*const c_char, *const *const c_char)> {
    let head = [
        c"--sr-supervise".as_ptr(),
        state.prefix.as_ptr(),
        scratch.text(&[token])?,
        state.skip.as_ptr(),
        state.source.as_ptr(),
        state.entropy.as_ptr(),
        state.document_setting.as_ptr(),
        scratch.text(&[program.as_bytes()])?,
    ];
    routed(state, &head, argv, scratch)
}

/// Whether `program` with `argv` compiles a source whose saved result subrosa can put in place (`src/exec/programs.rs`).
/// Its name can hold a target and a version, as `x86_64-linux-gnu-g++-13` does. A C compiler counts when the first line
/// of `settings` says so. The output directory, which is the second line, then holds only the C files that test it.
fn compiles(settings: &[u8], program: &[u8], argv: *const *const c_char) -> bool {
    let mut settings = settings.split(|&byte| byte == b'\n');
    let (Some(kind), Some(own)) = (settings.next(), settings.next()) else {
        return false;
    };
    let version = |byte: &&u8| matches!(byte, b'0'..=b'9' | b'.' | b'-');
    let end = program.len() - program.iter().rev().take_while(version).count();
    let options: &[&[u8]] = match program[..end].rsplit(|&byte| matches!(byte, b'/' | b'-')).next() {
        Some(b"nvcc") => &[b"-c", b"--ptx"],
        Some(b"c++" | b"g++" | b"clang++") => &[b"-c"],
        Some(b"cc" | b"gcc" | b"clang") if !kind.is_empty() => &[b"-c"],
        _ => return false,
    };
    let kept = |arg: *const c_char| {
        // SAFETY: each entry names a C string that lives for the call.
        let arg = unsafe { CStr::from_ptr(arg) };
        let mut path = Text::new();
        !arg.to_bytes().ends_with(b".c") || absolute(AT_FDCWD, arg, &mut path) && !path.as_bytes().starts_with(own)
    };
    strings(argv).any(|arg| options.contains(&arg)) && entries(argv).all(kept)
}

/// What the tracer reads of the ELF images of the host (Linux): the program headers, the notes, and the mode of a
/// program that the route starts, and the symbol tables of the loaded objects, which give each hook its next definition.
#[cfg(target_os = "linux")]
mod elf {
    use core::{
        cell::UnsafeCell,
        ffi::{CStr, c_char, c_int, c_long, c_void},
        ptr,
        sync::atomic::{
            AtomicPtr, AtomicUsize,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
        },
    };

    use super::record;
    use crate::elf::{HEADER, long, word};

    /// The offset of `st_mode` in the `struct stat` of the host, in words of 8 bytes.
    #[cfg(target_arch = "x86_64")]
    pub(super) const MODE: usize = 3;
    #[cfg(target_arch = "aarch64")]
    pub(super) const MODE: usize = 2;

    /// The `_STAT_VER` of glibc on the host: the version of `struct stat` that `__fxstat` fills, which is that of
    /// the kernel.
    #[cfg(target_arch = "x86_64")]
    const STAT: c_int = 1;
    #[cfg(target_arch = "aarch64")]
    const STAT: c_int = 0;

    unsafe extern "C" {
        fn mprotect(address: *mut c_void, len: usize, protection: c_int) -> c_int;
        fn pread(fd: c_int, buffer: *mut c_void, count: usize, offset: i64) -> isize;
        fn pwrite(fd: c_int, buffer: *const c_void, count: usize, offset: i64) -> isize;
    }

    /// Reads `into.len()` bytes at `offset` of the file `fd`. `false` when fewer come.
    fn read(fd: c_int, into: &mut [u8], offset: u64) -> bool {
        let Ok(offset) = i64::try_from(offset) else {
            return false;
        };
        // SAFETY: the buffer holds `into.len()` bytes.
        let read = unsafe { pread(fd, into.as_mut_ptr().cast(), into.len(), offset) };
        usize::try_from(read) == Ok(into.len())
    }

    /// Whether host 64-bit ELF image `fd` bypasses syscall hooks (`crate::elf`). `buffer` holds `ELF` bytes.
    pub(crate) fn unhooked(fd: c_int, buffer: &mut [u8]) -> bool {
        crate::elf::unhooked(|into, offset| read(fd, into, offset), buffer)
    }

    /// Reads the native stat of an open descriptor on each supported glibc version.
    pub(super) fn stat(fd: c_int, into: &mut [u64; 32]) -> bool {
        static NEXT: super::AtomicUsize = super::AtomicUsize::new(0);
        // SAFETY: the buffer holds 256 aligned bytes. Each supported native stat fits.
        let result = unsafe {
            super::call(
                &NEXT,
                c"__fxstat",
                -1,
                |next: unsafe extern "C" fn(c_int, c_int, *mut c_void) -> c_int| {
                    next(STAT, fd, into.as_mut_ptr().cast())
                },
            )
        };
        result == 0
    }

    /// Whether the image in `fd` gains privileges at its start: a set-user-ID or set-group-ID bit, or file
    /// capabilities.
    pub(crate) fn privileged(fd: c_int) -> bool {
        type Next = unsafe extern "C" fn(c_int, *const c_char, *mut c_void, usize) -> isize;
        static NEXT: super::AtomicUsize = super::AtomicUsize::new(0);
        let mut fields = [0u64; 32];
        if !stat(fd, &mut fields) {
            return true;
        }
        // SAFETY: the type is that of `fgetxattr`. The name ends with a NUL byte, and a size of 0 asks only whether the
        // attribute exists.
        let capabilities = unsafe {
            super::call(&NEXT, c"fgetxattr", -1, |next: Next| {
                next(fd, c"security.capability".as_ptr(), ptr::null_mut(), 0)
            })
        };
        crate::elf::privileged(fields[MODE], capabilities >= 0)
    }

    // The next definition of a function, which each hook calls. `dlsym` first frees the message of an earlier failed
    // lookup of the thread, and an allocator can call a hook while it frees: the quarantine of ASan reads the clock. A
    // hook with no definition yet then called `dlsym` in that `dlsym`, which freed the message again. So each process with
    // ASan ended in a double free under the tracer. `dlsym` also changed what `dlerror` gave the program next. So the
    // tracer reads the tables of the loaded objects itself, as the loader does, and allocates nothing.

    const PT_LOAD: u32 = 1;
    const PT_DYNAMIC: u32 = 2;
    const PT_GNU_RELRO: u32 = 0x6474_e552;
    const DT_HASH: u64 = 4;
    const DT_STRTAB: u64 = 5;
    const DT_SYMTAB: u64 = 6;
    const DT_RELA: u64 = 7;
    const DT_RELASZ: u64 = 8;
    const DT_DEBUG: u64 = 21;
    const DT_GNU_HASH: u64 = 0x6fff_fef5;
    const DT_VERSYM: u64 = 0x6fff_fff0;
    /// The bit of a hidden version: an old definition, which only a reference to that version gets.
    const HIDDEN: u16 = 0x8000;
    /// The type of a symbol whose value is a resolver: a function that gives the address of the definition.
    const STT_GNU_IFUNC: u8 = 10;
    /// The bytes of a symbol of a 64-bit image.
    const SYMBOL: usize = 24;

    /// The start of `struct dl_phdr_info`: the base address of a loaded object, its name, and its program headers.
    #[repr(C)]
    struct Info {
        base: usize,
        name: *const c_char,
        headers: usize,
        count: u16,
    }

    unsafe extern "C" {
        fn dl_iterate_phdr(
            each: unsafe extern "C" fn(*const Info, usize, *mut c_void) -> c_int,
            data: *mut c_void,
        ) -> c_int;
    }

    /// The flag of a loaded segment that holds code.
    const PF_X: u32 = 1;

    impl Info {
        fn headers(&self) -> &[[u8; HEADER]] {
            // SAFETY: the loader gives the program headers of a loaded object.
            unsafe { at(self.headers, usize::from(self.count) * HEADER) }
                .as_chunks()
                .0
        }

        /// Whether the object is this library.
        fn own(&self) -> bool {
            let own = (next as *const c_void).addr();
            self.headers().iter().any(|header| {
                let start = self.base.wrapping_add(size(header, 16));
                word(header, 0) == PT_LOAD && (start..start.wrapping_add(size(header, 40))).contains(&own)
            })
        }

        fn object(&self) -> Object {
            let dynamic = (self.headers().iter()).find(|header| word(*header, 0) == PT_DYNAMIC);
            Object {
                base: self.base,
                name: self.name,
                dynamic: dynamic.map_or(0, |header| self.base.wrapping_add(size(header, 16))),
                next: ptr::null(),
            }
        }
    }

    /// The start of `struct link_map`, the entry of a loaded object in the list that a loader keeps for debuggers: its
    /// base address, its name, and the address of its dynamic section, or 0.
    #[repr(C)]
    struct Object {
        base: usize,
        name: *const c_char,
        dynamic: usize,
        next: *const Self,
    }

    /// The start of `struct r_debug`, which gives debuggers that list.
    #[repr(C)]
    struct List {
        _version: c_int,
        first: *const Object,
        _hook: usize,
        /// 0 (`RT_CONSISTENT`) while each object of the list is mapped. A loader sets another value before it adds
        /// objects or removes them.
        state: c_int,
    }

    /// The most objects that [`Kept`] holds. A lookup finds the definitions of the others with [`rest`].
    const OBJECTS: usize = 1024;

    /// What the tracer keeps of the objects of the start, which stay loaded as long as the image runs.
    struct Kept {
        /// The base address and the dynamic section of each object after this library, in the order of the loader.
        objects: [(usize, usize); OBJECTS],
        len: usize,
        /// The count of the objects of the loader up to the last one in `objects`, or up to this library.
        passed: usize,
        /// The process that the loader started.
        process: c_int,
        /// The list of the loader, or null for a program with no entry for it.
        list: *const List,
    }

    /// Only [`start`] writes it, before `load` stores the count of the objects.
    static KEPT: super::Shared<Kept> = super::Shared(UnsafeCell::new(Kept {
        objects: [(0, 0); OBJECTS],
        len: 0,
        passed: 0,
        process: 0,
        list: ptr::null(),
    }));

    /// What [`start`] kept, once it ran.
    fn kept() -> Option<&'static Kept> {
        // SAFETY: nothing writes the value after `load` stored the count.
        (super::START.load(Acquire) != usize::MAX).then(|| unsafe { &*KEPT.0.get() })
    }

    /// Gives `each` every loaded object in the order of the loader, until it returns `true`. The loader takes a lock.
    fn walk<F: FnMut(&Info) -> bool>(mut each: F) {
        /// Gives the loaded object `info` to the closure `each`.
        unsafe extern "C" fn pass<F: FnMut(&Info) -> bool>(info: *const Info, _: usize, each: *mut c_void) -> c_int {
            // SAFETY: the loader gives the object, and `walk` gives the closure.
            c_int::from(unsafe { (*each.cast::<F>())(&*info) })
        }
        // SAFETY: `pass` takes the closure, which reads only the objects that the loader gives it.
        unsafe { dl_iterate_phdr(pass::<F>, (&raw mut each).cast()) };
    }

    /// Gives `each` the name of each loaded object other than the program, which comes first.
    pub(super) fn libraries(mut each: impl FnMut(*const c_char)) {
        let mut program = true;
        walk(|info| {
            if !core::mem::take(&mut program) {
                each(info.name);
            }
            false
        });
    }

    /// Gives `each` the name and the run path of each loaded object that has one. The program has an empty name.
    pub(super) fn run_paths(each: impl Fn(&[u8], &[u8])) {
        const DT_RPATH: u64 = 15;
        const DT_RUNPATH: u64 = 29;
        let mut program = true;
        walk(|info| {
            let Object {
                base, name, dynamic, ..
            } = info.object();
            let name = if core::mem::take(&mut program) {
                c"".as_ptr()
            } else {
                name
            };
            if dynamic == 0 {
                return false;
            }
            // SAFETY: the object is loaded, so it maps its dynamic section.
            let entries = unsafe { section(dynamic) };
            let value = |tag| (entries.iter().find(|entry| long(*entry, 0) == tag)).map(|entry| size(entry, 8));
            if let Some(dirs) = value(DT_RUNPATH).or_else(|| value(DT_RPATH))
                && let Some(strings) = value(DT_STRTAB)
            {
                // glibc adds the base to each address of a dynamic section that it can write, and musl adds none.
                let strings = if strings < base {
                    strings.wrapping_add(base)
                } else {
                    strings
                };
                let dirs = ptr::with_exposed_provenance(strings.wrapping_add(dirs));
                // SAFETY: a loaded object keeps its name and its string table, whose strings end with a NUL byte.
                let [name, dirs] = [name, dirs].map(|text| unsafe { CStr::from_ptr(text) }.to_bytes());
                each(name, dirs);
            }
            false
        });
    }

    /// Adds the code of each object of the start to `code`, keeps those objects ([`Kept`]), and returns their count.
    pub(super) fn start(code: &mut super::Code) -> usize {
        // SAFETY: only `load` calls this, on one thread, and no hook reads the value yet.
        let kept = unsafe { &mut *KEPT.0.get() };
        // SAFETY: `getpid` has no precondition.
        kept.process = unsafe { super::getpid() };
        let (mut count, mut past) = (0, false);
        walk(|info| {
            count += 1;
            let tool = count != 1 && super::tool_library(info.name);
            for header in info.headers() {
                if word(header, 0) == PT_LOAD && word(header, 4) & PF_X != 0 {
                    code.add(info.base.wrapping_add(size(header, 16)), size(header, 40), tool);
                }
            }
            let object = info.object();
            // The program comes first. The loader writes the address of its list into the section of the program.
            if count == 1 && object.dynamic != 0 {
                // SAFETY: the program maps its dynamic section.
                let list = unsafe { section(object.dynamic) }
                    .iter()
                    .find(|entry| long(*entry, 0) == DT_DEBUG);
                kept.list = ptr::with_exposed_provenance(list.map_or(0, |entry| size(entry, 8)));
            }
            if !past {
                past = info.own();
                kept.passed = count;
            } else if object.dynamic != 0
                && let Some(slot) = kept.objects.get_mut(kept.len)
            {
                *slot = (object.base, object.dynamic);
                kept.len += 1;
                kept.passed = count;
            }
            false
        });
        count
    }

    /// Gives `each` every object that comes after this library and after the first `skip` objects of the loader, in the
    /// order of the loader, until it returns `true`. Returns `false` when the process has no list that it can read.
    ///
    /// The walk of the loader takes a lock. A copy of a process (`fork`, `clone3`) also copies that lock, and the thread
    /// that held it does not run there. So a process that the loader did not start takes no lock. It reads the list that
    /// the loader keeps for debuggers. A copy runs one thread up to its exec, so its list does not change. When another
    /// thread added or removed objects at the time of the copy, `state` says so. Risk: a copy that runs on with threads of
    /// its own can unload an object during the walk.
    fn rest(skip: usize, mut each: impl FnMut(&Object) -> bool) -> bool {
        let mut passed = 0;
        // SAFETY: `getpid` has no precondition.
        let Some(copied) = kept().filter(|kept| kept.process != unsafe { super::getpid() }) else {
            let mut past = false;
            walk(|info| {
                passed += 1;
                if !past {
                    past = info.own();
                    return false;
                }
                let object = info.object();
                passed > skip && object.dynamic != 0 && each(&object)
            });
            return true;
        };
        // SAFETY: the loader keeps the list as long as the image runs.
        let Some(list) = unsafe { copied.list.as_ref() }.filter(|list| list.state == 0) else {
            return false;
        };
        let mut next = list.first;
        // SAFETY: the list gives each loaded object, and ends with a null pointer.
        while let Some(object) = unsafe { next.as_ref() } {
            passed += 1;
            if passed > skip && object.dynamic != 0 && each(object) {
                break;
            }
            next = object.next;
        }
        true
    }

    /// The names of the environment of the C library, each with its NUL byte.
    const ENVIRON: [&[u8]; 3] = [b"environ\0", b"__environ\0", b"_environ\0"];
    /// The starts of the names of the libraries of the C runtime, which read no environment for a caller with no call
    /// that a hook sees.
    const RUNTIME: [&[u8]; 9] = [
        b"libc.so",
        b"libm.so",
        b"libdl.so",
        b"libpthread.so",
        b"librt.so",
        b"libutil.so",
        b"libgcc_s.so",
        b"ld-linux",
        b"ld-musl",
    ];
    const DT_NEEDED: u64 = 1;

    /// Records what can reach an object that the image loaded after its first `start` objects with no event of its own.
    /// One that imports a name of [`ENVIRON`] can list the environment, unless the import names the page ([`watched`]),
    /// which tells whether an object did. One that needs a library outside the C runtime ([`RUNTIME`]) gives its name.
    /// The code of such a library can be code of the start, as the standard library of rustc is for a proc macro with
    /// `-C prefer-dynamic`, which `late` does not tell apart. An object with no name and a process that cannot read its
    /// objects ([`rest`]) set [`record::UNATTRIBUTED`].
    pub(crate) fn unseen(start: usize) {
        let page = PAGE.load(Acquire);
        if page > NONE && touched(page) != Some(false) {
            record::listed();
        }
        let read = rest(start, |object| {
            // SAFETY: the object is loaded, so it maps its dynamic section and the tables that it names.
            match unsafe { lists(object.base, object.dynamic) } {
                Some(false) => {}
                // SAFETY: as above, and the loader set each word of its table.
                Some(true) => unsafe {
                    imports(object, |word| {
                        if *word != page {
                            record::listed();
                        }
                    });
                },
                None if object.name.is_null() => record::mark(record::UNATTRIBUTED),
                // SAFETY: a loaded object keeps its name, which ends with a NUL byte.
                None => super::push([b"j", unsafe { CStr::from_ptr(object.name) }.to_bytes_with_nul()]),
            }
            false
        });
        if !read {
            record::mark(record::UNATTRIBUTED);
        }
    }

    /// The page of the environment of each object that the image loads after its start. Its first word is the variable of
    /// those objects, and a copy of the array of the C library follows. 0 stands for no load yet, and [`NONE`] for a host
    /// or an image with no page. An object imports the variable also when it can only start a process, as a proc macro
    /// with `Command` does. So the kernel tells whether the image touched the page ([`touched`]).
    static PAGE: AtomicUsize = AtomicUsize::new(0);
    const NONE: usize = 1;
    /// The array of the C library that the page names.
    static ARRAY: AtomicUsize = AtomicUsize::new(0);
    /// The loads that run, and the count of the objects that the last load left.
    static LOADING: AtomicUsize = AtomicUsize::new(0);
    static PASSED: AtomicUsize = AtomicUsize::new(0);

    /// Runs `open`, which loads a library, and points each import of `environ` of the new objects to the page. An
    /// initializer runs inside the load, before that. So the variable of the C library names the array of the page then.
    pub(crate) fn watched(open: impl FnOnce() -> *mut c_void) -> *mut c_void {
        let page = match PAGE.compare_exchange(0, NONE, AcqRel, Acquire) {
            Ok(_) => {
                let page = page().unwrap_or(NONE);
                PAGE.store(page, Release);
                page
            }
            Err(page) => page,
        };
        if page == NONE {
            return open();
        }
        let copy: *mut *const c_char = ptr::with_exposed_provenance_mut(page + 8);
        // SAFETY: the C library defines the variable. A thread that reads it gets one of the two arrays.
        let variable = unsafe { AtomicPtr::from_ptr((&raw mut super::environ).cast::<*mut *const c_char>()) };
        LOADING.fetch_add(1, AcqRel);
        variable.store(copy, Release);
        let library = open();
        if LOADING.fetch_sub(1, AcqRel) == 1 {
            let array = ptr::with_exposed_provenance_mut(ARRAY.load(Acquire));
            // A `setenv` during the load made another array, which stays.
            _ = variable.compare_exchange(copy, array, AcqRel, Relaxed);
        }
        let (mut count, passed) = (0, PASSED.load(Acquire).max(super::START.load(Relaxed)));
        walk(|info| {
            count += 1;
            let object = info.object();
            // SAFETY: the object is loaded, so it maps its dynamic section and the tables that it names.
            if count > passed && object.dynamic != 0 && unsafe { lists(object.base, object.dynamic) } == Some(true) {
                let len = page_size();
                let down = |at: usize| at & !(len - 1);
                // The loader makes no part of a page read-only.
                let fixed = |at: usize| {
                    info.headers().iter().any(|header| {
                        let start = info.base.wrapping_add(size(header, 16));
                        word(header, 0) == PT_GNU_RELRO && (start..down(start + size(header, 40))).contains(&at)
                    })
                };
                // SAFETY: as above. The loader made each fixed word of the table read-only after it set it.
                unsafe {
                    imports(&object, |word| {
                        let start = ptr::with_exposed_provenance_mut(down(word.addr()));
                        let fixed = fixed(word.addr());
                        if !fixed || mprotect(start, len, super::PROT_READ_WRITE) == 0 {
                            *word = page;
                            if fixed {
                                mprotect(start, len, PROT_READ);
                            }
                        }
                    });
                }
            }
            false
        });
        PASSED.store(count, Release);
        library
    }

    const PROT_READ: c_int = 1;

    fn page_size() -> usize {
        const AT_PAGESZ: core::ffi::c_ulong = 6;
        // SAFETY: `getauxval` has no precondition.
        usize::try_from(unsafe { super::getauxval(AT_PAGESZ) }).unwrap_or(4096)
    }

    /// Makes the page: a private map of a file, which the process maps in when it touches it. Its lock keeps it there
    /// under memory pressure. `None` for musl, which has no proof of it, for an array that the page does not hold, and for
    /// a kernel that refuses a call or does not tell what the process touched.
    fn page() -> Option<usize> {
        #[cfg(target_arch = "x86_64")]
        const CALLS: [c_long; 2] = [319, 325];
        #[cfg(target_arch = "aarch64")]
        const CALLS: [c_long; 2] = [279, 284];
        const MFD_CLOEXEC: usize = 1;
        const MLOCK_ONFAULT: usize = 1;
        const MAP_PRIVATE: c_int = 2;
        type Syscall = unsafe extern "C" fn(c_long, ...) -> c_long;
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: each caller gives the arguments of the kernel call `number`.
        let kernel = |number, [a, b, c]: [usize; 3]| unsafe {
            super::call(&NEXT, c"syscall", -1, |next: Syscall| next(number, a, b, c))
        };
        // SAFETY: the C library defines the variable.
        let array = unsafe { super::environ };
        let (len, bytes) = (page_size(), (super::entries(array).count() + 1) * 8);
        if cfg!(subrosa_musl) || array.is_null() || bytes + 8 > len {
            return None;
        }
        let file = c_int::try_from(kernel(CALLS[0], [c"environ".as_ptr().addr(), MFD_CLOEXEC, 0])).ok()?;
        if file < 0 {
            return None;
        }
        // SAFETY: `array` holds `bytes` bytes, and the map is of the file that this function made.
        let page = unsafe {
            let written = pwrite(file, (&raw const array).cast(), 8, 0) == 8
                && usize::try_from(pwrite(file, array.cast(), bytes, 8)) == Ok(bytes);
            let page = super::mmap(ptr::null_mut(), len, super::PROT_READ_WRITE, MAP_PRIVATE, file, 0);
            super::real::close(file);
            if !written || page.addr() == usize::MAX {
                return None;
            }
            page.expose_provenance()
        };
        ARRAY.store(array.expose_provenance(), Release);
        let locked = kernel(CALLS[1], [page, len, MLOCK_ONFAULT]) == 0;
        (locked && touched(page) == Some(false) && touched((&raw const len).addr()) == Some(true)).then_some(page)
    }

    /// Whether the process touched the page of memory at `at`: its entry of the kernel is present, or it names a page that
    /// moves. `None` when the kernel does not tell.
    fn touched(at: usize) -> Option<bool> {
        // SAFETY: the path ends with a NUL byte.
        let file = unsafe { super::real::open(c"/proc/self/pagemap".as_ptr(), super::O_CLOEXEC, 0) };
        if file < 0 {
            return None;
        }
        let mut entry = [0; 8];
        let told = read(file, &mut entry, (at / page_size() * 8) as u64);
        // SAFETY: this function opened the file.
        unsafe { super::real::close(file) };
        told.then(|| long(&entry, 0) >> 62 != 0)
    }

    /// The environment that `execv` and `execvp` give. The child of a fork can write it into the variable of its library
    /// first, as `Command` of std does, and the C library then has the array from before.
    pub(crate) fn inherited() -> *const *const c_char {
        let page = PAGE.load(Acquire);
        // SAFETY: the C library defines the variable.
        let array = unsafe { super::environ };
        if page > NONE && array.addr() == ARRAY.load(Acquire) && touched(page) == Some(true) {
            // SAFETY: the first word of the page is the variable of the later objects.
            return unsafe { *ptr::with_exposed_provenance::<*const *const c_char>(page) };
        }
        array
    }

    /// The C library changed the environment, and can have moved its array. The page takes the array, which touches it.
    pub(crate) fn moved() {
        let page = PAGE.load(Acquire);
        if page > NONE {
            // SAFETY: as in `inherited`.
            unsafe {
                ARRAY.store(super::environ.expose_provenance(), Release);
                *ptr::with_exposed_provenance_mut(page) = super::environ;
            }
        }
    }

    /// Gives `each` each word of `object` that the loader set to the address of a name of [`ENVIRON`].
    ///
    /// # Safety
    ///
    /// The object maps its dynamic section, and each table that the section names.
    unsafe fn imports(object: &Object, mut each: impl FnMut(*mut usize)) {
        // SAFETY: the caller gives the object.
        let Some(tables) = (unsafe { tables(object.base, object.dynamic) }) else {
            return;
        };
        // SAFETY: the table of the relocations holds `relocations.1` bytes.
        for relocation in unsafe { at(tables.relocations.0, tables.relocations.1) }
            .as_chunks::<24>()
            .0
        {
            let index = word(relocation, 12) as usize;
            if index != 0 && tables.environ(index) {
                each(ptr::with_exposed_provenance_mut(
                    object.base.wrapping_add(size(relocation, 0)),
                ));
            }
        }
    }

    /// Whether the loaded object at `base` with the dynamic section `dynamic` imports a name of [`ENVIRON`]. `None` for
    /// one that needs a library outside the C runtime, or that has no GNU hash table.
    ///
    /// # Safety
    ///
    /// The object maps its dynamic section at `dynamic`, and each table that the section names.
    unsafe fn lists(base: usize, dynamic: usize) -> Option<bool> {
        // SAFETY: the caller gives the object.
        let (tables, entries) = unsafe { (tables(base, dynamic)?, section(dynamic)) };
        // The value of a needed library is an offset in the string table, which no loader changes.
        if (entries.iter().filter(|entry| long(*entry, 0) == DT_NEEDED))
            .any(|entry| !RUNTIME.iter().any(|runtime| tables.starts(size(entry, 8), runtime)))
        {
            return None;
        }
        // The GNU hash table holds each defined symbol from its first index on. Each symbol before it is undefined: an
        // import.
        // SAFETY: the table starts with its four words.
        let first = word(unsafe { at(tables.hash, 16) }, 4) as usize;
        Some((1..first).any(|index| tables.environ(index)))
    }

    /// The addresses of the tables of a loaded object: its strings, its symbols, its GNU hash table, and its relocations
    /// with their bytes.
    struct Tables {
        strings: usize,
        symbols: usize,
        hash: usize,
        relocations: (usize, usize),
    }

    /// The tables of the loaded object at `base` with the dynamic section `dynamic`. `None` for one with no GNU hash
    /// table.
    ///
    /// # Safety
    ///
    /// The object maps its dynamic section at `dynamic`, and each table that the section names.
    unsafe fn tables(base: usize, dynamic: usize) -> Option<Tables> {
        let [mut strings, mut symbols, mut hash, mut relocations, mut bytes] = [0; 5];
        // SAFETY: the caller gives the section.
        for entry in unsafe { section(dynamic) } {
            // glibc adds the base to each address of a dynamic section that it can write, and musl adds none.
            let value = size(entry, 8);
            let address = if value < base { value.wrapping_add(base) } else { value };
            match long(entry, 0) {
                DT_STRTAB => strings = address,
                DT_SYMTAB => symbols = address,
                DT_GNU_HASH => hash = address,
                DT_RELA => relocations = address,
                DT_RELASZ => bytes = value,
                _ => {}
            }
        }
        (strings != 0 && symbols != 0 && hash != 0).then_some(Tables {
            strings,
            symbols,
            hash,
            relocations: (relocations, if relocations == 0 { 0 } else { bytes }),
        })
    }

    impl Tables {
        /// Whether the name at `text` of the string table starts with `start`.
        fn starts(&self, text: usize, start: &[u8]) -> bool {
            (start.iter().enumerate()).all(|(at, &byte)| {
                // SAFETY: each name of the string table ends with a NUL byte, so the comparison stops at the first byte
                // that differs, at the latest at that NUL byte.
                let found = unsafe { self::at(self.strings + text + at, 1) };
                found == [byte]
            })
        }

        /// Whether the symbol `index` is an import of a name of [`ENVIRON`].
        fn environ(&self, index: usize) -> bool {
            // SAFETY: each caller takes the index from a table of the object, and the symbol table holds it.
            let symbol = unsafe { at(self.symbols + SYMBOL * index, SYMBOL) };
            symbol[6..8] == [0, 0] && ENVIRON.iter().any(|name| self.starts(word(symbol, 0) as usize, name))
        }
    }

    /// The entries of the dynamic section at `dynamic`, without the null entry that ends them.
    ///
    /// # Safety
    ///
    /// A loaded object has its dynamic section at `dynamic`.
    unsafe fn section<'a>(dynamic: usize) -> &'a [[u8; 16]] {
        // SAFETY: the section holds each entry up to its null entry.
        let entry = |index: usize| unsafe { at(dynamic + 16 * index, 16) };
        let len = (0..).take_while(|&index| long(entry(index), 0) != 0).count();
        // SAFETY: as above.
        unsafe { at(dynamic, 16 * len) }.as_chunks().0
    }

    /// The `len` bytes at `address` of a loaded object.
    ///
    /// # Safety
    ///
    /// The object maps the bytes, and keeps them while the slice lives.
    unsafe fn at<'a>(address: usize, len: usize) -> &'a [u8] {
        if len == 0 {
            return &[];
        }
        // SAFETY: as the caller gives.
        unsafe { core::slice::from_raw_parts(ptr::with_exposed_provenance(address), len) }
    }

    /// The 8 bytes at `at` of `bytes`, as an address or a size of the host.
    fn size(bytes: &[u8], at: usize) -> usize {
        usize::try_from(long(bytes, at)).unwrap_or(usize::MAX)
    }

    /// The next definition of `name` after this library, as `dlsym(RTLD_NEXT, name)` gives it, or 0 when no object has
    /// one. The loader searches the objects of the start first, and the tracer keeps those ([`Kept`]). So a hook finds each
    /// name that they define with no lock of the loader. A name that none of them defines is also looked for in each
    /// object that `dlopen` loaded ([`rest`]).
    pub(crate) fn next(name: &CStr) -> usize {
        let name = name.to_bytes_with_nul();
        let mut found = 0;
        let mut defines = |base, dynamic| {
            // SAFETY: each caller gives a loaded object.
            found = unsafe { defined(base, dynamic, name) };
            found != 0
        };
        let (objects, passed) = kept().map_or((&[][..], 0), |kept| (&kept.objects[..kept.len], kept.passed));
        if !objects.iter().any(|&(base, dynamic)| defines(base, dynamic)) {
            rest(passed, |object| defines(object.base, object.dynamic));
        }
        found
    }

    /// The address of the definition of `name` in the loaded object at `base` with the dynamic section `dynamic`, or 0.
    /// The GNU or System V hash table selects the symbol. An indirect function supplies its address through its resolver.
    ///
    /// # Safety
    ///
    /// The object maps its dynamic section at `dynamic`, and each table that the section names.
    unsafe fn defined(base: usize, dynamic: usize, name: &[u8]) -> usize {
        let [mut strings, mut symbols, mut table, mut sysv, mut versions] = [0; 5];
        // SAFETY: the caller gives the section.
        for entry in unsafe { section(dynamic) } {
            // glibc adds the base to each address of a dynamic section that it can write, and musl adds none.
            let value = size(entry, 8);
            let value = if value < base { value.wrapping_add(base) } else { value };
            match long(entry, 0) {
                DT_STRTAB => strings = value,
                DT_SYMTAB => symbols = value,
                DT_GNU_HASH => table = value,
                DT_HASH => sysv = value,
                DT_VERSYM => versions = value,
                _ => {}
            }
        }
        if strings == 0 || symbols == 0 {
            return 0;
        }
        let lookup = |index| {
            // SAFETY: each hash table names indices in the loaded symbol table.
            let (value, kind) = unsafe { symbol(symbols, strings, versions, index, name) }?;
            let address = base.wrapping_add(value);
            Some(if kind == STT_GNU_IFUNC {
                resolved(address)
            } else {
                address
            })
        };
        if table == 0 {
            if sysv == 0 {
                return 0;
            }
            // SAFETY: DT_HASH holds two counts, followed by that many bucket and chain indices.
            let slot = |index: usize| word(unsafe { at(sysv + 4 * index, 4) }, 0);
            let (buckets, chains) = (slot(0), slot(1));
            if buckets == 0 {
                return 0;
            }
            let hash = name[..name.len() - 1].iter().fold(0u32, |hash, &byte| {
                let hash = (hash << 4).wrapping_add(u32::from(byte));
                let high = hash & 0xf000_0000;
                (hash ^ (high >> 24)) & !high
            });
            let mut index = slot(2 + (hash % buckets) as usize);
            for _ in 0..chains {
                if index == 0 || index >= chains {
                    break;
                }
                if let Some(address) = lookup(index) {
                    return address;
                }
                index = slot(2 + buckets as usize + index as usize);
            }
            return 0;
        }
        // SAFETY: the table starts with its four words: the count of its buckets, the index of its first symbol, the count
        // of the words of its filter, and a shift.
        let header = unsafe { at(table, 16) };
        let [buckets, first, filters] = [0, 4, 8].map(|at| word(header, at));
        if buckets == 0 {
            return 0;
        }
        let hash = (name[..name.len() - 1].iter()).fold(5381u32, |hash, &byte| {
            hash.wrapping_mul(33).wrapping_add(u32::from(byte))
        });
        // Each word of the filter has 8 bytes, and the buckets follow it.
        let bucket = table + 16 + 8 * filters as usize;
        // SAFETY: the table holds a word for each bucket.
        let start = word(unsafe { at(bucket + 4 * (hash % buckets) as usize, 4) }, 0);
        if start < first {
            return 0;
        }
        // The chain of a bucket holds the hash of each of its symbols, with bit 0 set on the last.
        let chain = bucket + 4 * buckets as usize;
        for index in start..u32::MAX {
            // SAFETY: the chain holds a word for each symbol from `first` to the last of the bucket.
            let value = word(unsafe { at(chain + 4 * (index - first) as usize, 4) }, 0);
            if value | 1 == hash | 1
                && let Some(address) = lookup(index)
            {
                return address;
            }
            if value & 1 != 0 {
                break;
            }
        }
        0
    }

    /// The value and the type of the symbol `index` of the table `symbols` when it defines `name`: a symbol with a
    /// section, external visibility, global or weak binding, and a visible version (`versions`, or 0).
    ///
    /// # Safety
    ///
    /// The tables `symbols`, `strings`, and `versions` are loaded, and `symbols` holds the symbol `index`.
    unsafe fn symbol(symbols: usize, strings: usize, versions: usize, index: u32, name: &[u8]) -> Option<(usize, u8)> {
        let index = index as usize;
        // SAFETY: the caller gives the symbol.
        let symbol = unsafe { at(symbols + SYMBOL * index, SYMBOL) };
        if symbol[6..8] == [0, 0] || !matches!(symbol[4] >> 4, 1 | 2) || !matches!(symbol[5] & 3, 0 | 3) {
            return None;
        }
        if versions != 0 {
            // SAFETY: the table of versions holds a version for each symbol.
            let version = unsafe { at(versions + 2 * index, 2) };
            if u16::from_le_bytes([version[0], version[1]]) & HIDDEN != 0 {
                return None;
            }
        }
        let text = strings + word(symbol, 0) as usize;
        // SAFETY: the string of the symbol is in the table, and ends with a NUL byte. So the comparison stops at the first
        // byte that differs, at the latest at that NUL byte.
        let named = (name.iter().enumerate()).all(|(offset, &byte)| unsafe { at(text + offset, 1) } == [byte]);
        named.then_some((size(symbol, 8), symbol[4] & 0xf))
    }

    /// The address that the resolver at `resolver` of an indirect function gives, called as the loader calls it: with no
    /// argument on x86-64.
    #[cfg(target_arch = "x86_64")]
    fn resolved(resolver: usize) -> usize {
        // SAFETY: a resolver of x86-64 takes no argument.
        unsafe { core::mem::transmute_copy::<usize, unsafe extern "C" fn() -> usize>(&resolver)() }
    }

    /// The address that the resolver at `resolver` of an indirect function gives, called as the loader calls it: on arm64
    /// with the capabilities of the processor and their `__ifunc_arg_t`.
    #[cfg(target_arch = "aarch64")]
    fn resolved(resolver: usize) -> usize {
        /// `_IFUNC_ARG_HWCAP`: the resolver also gets the address of `__ifunc_arg_t`.
        const ARGUMENT: u64 = 1 << 62;
        // `AT_HWCAP`, `AT_HWCAP2`, `AT_HWCAP3`, and `AT_HWCAP4`. A kernel with no such entry gives 0.
        // SAFETY: `getauxval` reads the vector that the kernel gave the image.
        let [first, second, third, fourth] = [16, 26, 29, 30].map(|kind| unsafe { super::getauxval(kind) });
        let argument: [u64; 5] = [40, first, second, third, fourth];
        // SAFETY: a resolver of arm64 takes the capabilities and the address of `__ifunc_arg_t`.
        unsafe {
            core::mem::transmute_copy::<usize, unsafe extern "C" fn(u64, *const [u64; 5]) -> usize>(&resolver)(
                first | ARGUMENT,
                &raw const argument,
            )
        }
    }
}

/// Writes the event `F` for the child `token`, whose start failed.
fn failed(token: &[u8]) {
    let mut event = Text::<{ TOKEN + 1 }>::new();
    if event.push(b"F") && event.push(token) {
        push([event.event()]);
    }
}

/// A directory can pass the execute check. Only a regular file can start a compiler.
fn runnable(program: &Text<PATH>) -> bool {
    // SAFETY: the program ends with a NUL byte.
    (unsafe { real::access(program.as_ptr(), X_OK) } == 0) && regular(program)
}

/// The path of the program `file` that a start with a search runs, from `PATH` of the image, into `out`. The search is
/// an event of its own: subrosa keys where the name leads, not the value of `PATH`.
fn search(file: &CStr, out: &mut Text<PATH>) -> bool {
    if file.to_bytes().contains(&b'/') {
        return absolute(AT_FDCWD, file, out);
    }
    name_event(b'Q', file.to_bytes());
    for dir in variable(b"PATH")
        .unwrap_or(b"/usr/bin:/bin")
        .split(|&byte| byte == b':')
    {
        let dir = if dir.is_empty() { b".".as_slice() } else { dir };
        let mut candidate = Text::<PATH>::new();
        if !(candidate.push(dir) && candidate.push(b"/") && candidate.push(file.to_bytes())) {
            continue;
        }
        out.truncate(0);
        // SAFETY: the candidate ends with a NUL byte.
        let candidate = unsafe { CStr::from_ptr(candidate.as_ptr()) };
        if !absolute(AT_FDCWD, candidate, out) {
            continue;
        }
        if runnable(out) {
            return true;
        }
    }
    false
}

/// Flushes image events, then runs `exec` with program, arguments, and environment. Replaces the image with `file`.
/// A failed start writes `F`. A replacement outside the original image starts a child (see [`own`]).
fn replace(
    file: *const c_char,
    argv: *const *const c_char,
    env: *const *const c_char,
    searched: bool,
    exec: impl Fn(*const c_char, *const *const c_char, *const *const c_char) -> c_int,
) -> c_int {
    let Some(mut start) = Start::new(file, argv, env, searched) else {
        return exec(file, argv, env);
    };
    let tag = match tracing().is_some_and(own) {
        true => {
            scan();
            b'X'
        }
        false => b'P',
    };
    push([start.event(tag, argv)]);
    // When subrosa does not start in place of the program, the program starts as it is, and writes no record.
    if let Some((supervisor, routed)) = start.route {
        exec(supervisor, routed, start.env);
    }
    let result = exec(file, argv, start.env);
    failed(start.token.as_bytes());
    result
}

/// Runs `spawn` with a program, its arguments, and its environment, which starts the program `file` as a child, and
/// records the child.
fn spawned(
    file: *const c_char,
    argv: *const *const c_char,
    env: *const *const c_char,
    searched: bool,
    spawn: impl Fn(*const c_char, *const *const c_char, *const *const c_char) -> c_int,
) -> c_int {
    let Some(mut start) = Start::new(file, argv, env, searched) else {
        return spawn(file, argv, env);
    };
    // The start is in the record before the child runs, so a kill of the image keeps the record of the child.
    let intent = record::intent([start.event(b'P', argv)]);
    // When subrosa does not start in place of the program, the program starts as it is, and writes no record.
    let result = match start
        .route
        .map(|(supervisor, routed)| spawn(supervisor, routed, start.env))
    {
        Some(0) => 0,
        _ => spawn(file, argv, start.env),
    };
    if let Some(intent) = intent {
        intent.commit(if result == 0 { b'P' } else { b'-' });
    }
    result
}

/// The next definition of the C function `name` after this library, looked up once into `slot`. `None` when the process
/// has none.
///
/// # Safety
///
/// `F` is the type of a pointer to the function `name`.
unsafe fn next<F: Copy>(slot: &AtomicUsize, name: &CStr) -> Option<F> {
    let mut found = slot.load(Relaxed);
    if found == 0 {
        // The tables of the loaded objects give it, with no call of the loader (see `elf::next`).
        #[cfg(target_os = "linux")]
        let next = elf::next(name);
        // dyld gives this library its own address for each name of the table, so the table gives each original.
        #[cfg(target_os = "macos")]
        let next = interpose::original(name);
        found = next;
        slot.store(found, Relaxed);
    }
    // SAFETY: the caller gives the type of the function, and a function pointer has the size of `usize`.
    (found != 0).then(|| unsafe { core::mem::transmute_copy::<usize, F>(&found) })
}

/// Calls the next definition of `name`, of the type `F`, through `slot` with `call`. `missing` stands in when the
/// process has none, with `errno` set to `ENOSYS`.
///
/// # Safety
///
/// `F` is the type of a pointer to the function `name`, and `call` keeps its contract.
unsafe fn call<F: Copy, R>(slot: &AtomicUsize, name: &CStr, missing: R, call: impl FnOnce(F) -> R) -> R {
    // SAFETY: the caller gives the type.
    match unsafe { next::<F>(slot, name) } {
        Some(next) => call(next),
        None => {
            set_errno(ENOSYS);
            missing
        }
    }
}

/// The calls that the tracer makes itself, which it also takes the place of.
mod real {
    use core::{
        ffi::{c_char, c_int, c_uint},
        ptr,
        sync::atomic::AtomicUsize,
    };

    use super::call;

    /// # Safety
    ///
    /// As `execve`.
    pub(crate) unsafe fn execve(path: *const c_char, argv: *const *const c_char, env: *const *const c_char) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the type is that of `execve`, and the caller keeps its contract.
        unsafe { call(&NEXT, c"execve", -1, |next: super::Execve| next(path, argv, env)) }
    }

    /// # Safety
    ///
    /// As `execvpe`.
    #[cfg(target_os = "linux")]
    pub(crate) unsafe fn execvpe(file: *const c_char, argv: *const *const c_char, env: *const *const c_char) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the type is that of `execvpe`, and the caller keeps its contract.
        unsafe { call(&NEXT, c"execvpe", -1, |next: super::Execve| next(file, argv, env)) }
    }

    /// `open` takes its mode as a variadic argument.
    pub(crate) type Open = unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int;
    type Access = unsafe extern "C" fn(*const c_char, c_int) -> c_int;

    /// # Safety
    ///
    /// As `open`.
    pub(crate) unsafe fn open(path: *const c_char, flags: c_int, mode: c_uint) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the type is that of `open`, and the caller keeps its contract.
        unsafe { call(&NEXT, c"open", -1, |next: Open| next(path, flags, mode)) }
    }

    /// # Safety
    ///
    /// As `close`.
    pub(crate) unsafe fn close(fd: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the type is that of `close`, and the caller keeps its contract.
        unsafe { call(&NEXT, c"close", -1, |next: super::OneFd| next(fd)) }
    }

    /// # Safety
    ///
    /// As `access`.
    pub(crate) unsafe fn access(path: *const c_char, mode: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the type is that of `access`, and the caller keeps its contract.
        unsafe { call(&NEXT, c"access", -1, |next: Access| next(path, mode)) }
    }

    /// # Safety
    ///
    /// As `readlink`.
    pub(crate) unsafe fn readlink(path: *const c_char, buffer: *mut c_char, len: usize) -> isize {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the type is that of `readlink`, and the caller keeps its contract.
        unsafe { call(&NEXT, c"readlink", -1, |next: super::Readlink| next(path, buffer, len)) }
    }

    /// # Safety
    ///
    /// As `realpath`.
    pub(crate) unsafe fn realpath(path: *const c_char, resolved: *mut c_char) -> *mut c_char {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        #[cfg(target_os = "linux")]
        let name = c"realpath";
        #[cfg(target_os = "macos")]
        let name = c"realpath$DARWIN_EXTSN";
        // SAFETY: the type is that of `realpath`, and the caller keeps its contract.
        unsafe {
            call(&NEXT, name, ptr::null_mut(), |next: super::Realpath| {
                next(path, resolved)
            })
        }
    }
}

// The calls that the tracer takes the place of. Each calls the next definition, records what it did, and keeps `errno`
// as that definition left it. On Linux each has the name of its C function. On macOS the table of dyld names them.

type AtFlagsMode = unsafe extern "C" fn(c_int, *const c_char, c_int, ...) -> c_int;
type Fopen = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void;
type PathBuffer = unsafe extern "C" fn(*const c_char, *mut c_void) -> c_int;
type FdBuffer = unsafe extern "C" fn(c_int, *mut c_void) -> c_int;
type AtBuffer = unsafe extern "C" fn(c_int, *const c_char, *mut c_void, c_int) -> c_int;
type Faccessat = unsafe extern "C" fn(c_int, *const c_char, c_int, c_int) -> c_int;
type Readlink = unsafe extern "C" fn(*const c_char, *mut c_char, usize) -> isize;
type Readlinkat = unsafe extern "C" fn(c_int, *const c_char, *mut c_char, usize) -> isize;
type Realpath = unsafe extern "C" fn(*const c_char, *mut c_char) -> *mut c_char;
type Opendir = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type Fdopendir = unsafe extern "C" fn(c_int) -> *mut c_void;
type Glob = unsafe extern "C" fn(*const c_char, c_int, *const c_void, *mut c_void) -> c_int;
type Nftw = unsafe extern "C" fn(*const c_char, *const c_void, c_int, c_int) -> c_int;
type Ftw = unsafe extern "C" fn(*const c_char, *const c_void, c_int) -> c_int;
type FtsOpen = unsafe extern "C" fn(*const *const c_char, c_int, *const c_void) -> *mut c_void;
type Dlopen = unsafe extern "C" fn(*const c_char, c_int) -> *mut c_void;
type OnePath = unsafe extern "C" fn(*const c_char) -> c_int;
type TwoPaths = unsafe extern "C" fn(*const c_char, *const c_char) -> c_int;
type TemplateDir = unsafe extern "C" fn(*mut c_char) -> *mut c_char;
type Getenv = unsafe extern "C" fn(*const c_char) -> *mut c_char;
type Getcwd = unsafe extern "C" fn(*mut c_char, usize) -> *mut c_char;
#[cfg(target_os = "linux")]
type GetcwdChecked = unsafe extern "C" fn(*mut c_char, usize, usize) -> *mut c_char;
#[cfg(target_os = "linux")]
type Getwd = unsafe extern "C" fn(*mut c_char) -> *mut c_char;
#[cfg(target_os = "linux")]
type Named = unsafe extern "C" fn() -> *mut c_char;
#[cfg(target_os = "linux")]
type RealpathChecked = unsafe extern "C" fn(*const c_char, *mut c_char, usize) -> *mut c_char;
#[cfg(target_os = "linux")]
type Canonical = unsafe extern "C" fn(*const c_char) -> *mut c_char;
type OneFd = unsafe extern "C" fn(c_int) -> c_int;
type Connect = unsafe extern "C" fn(c_int, *const c_void, u32) -> c_int;
type Listen = unsafe extern "C" fn(c_int, c_int) -> c_int;
type Accept = unsafe extern "C" fn(c_int, *mut c_void, *mut u32) -> c_int;
#[cfg(target_os = "linux")]
type Accept4 = unsafe extern "C" fn(c_int, *mut c_void, *mut u32, c_int) -> c_int;
type SendTo = unsafe extern "C" fn(c_int, *const c_void, usize, c_int, *const c_void, u32) -> isize;
type SendMessage = unsafe extern "C" fn(c_int, *const Message, c_int) -> isize;
#[cfg(target_os = "linux")]
type SendMessages = unsafe extern "C" fn(c_int, *mut Messages, c_uint, c_int) -> c_int;
type Receive = unsafe extern "C" fn(c_int, *mut c_void, usize, c_int) -> isize;
type ReceiveFrom = unsafe extern "C" fn(c_int, *mut c_void, usize, c_int, *mut c_void, *mut u32) -> isize;
type ReceiveMessage = unsafe extern "C" fn(c_int, *mut Message, c_int) -> isize;
#[cfg(target_os = "linux")]
type ReceiveMessages = unsafe extern "C" fn(c_int, *mut Messages, c_uint, c_int, *mut c_void) -> c_int;
type Socket = unsafe extern "C" fn(c_int, c_int, c_int) -> c_int;
type Clock = unsafe extern "C" fn(c_int, *mut c_void) -> c_int;
type Daytime = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type Time = unsafe extern "C" fn(*mut i64) -> i64;
type TimespecGet = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type Fill = unsafe extern "C" fn(*mut c_void, usize) -> c_int;
type Random = unsafe extern "C" fn() -> u32;
type RandomBuffer = unsafe extern "C" fn(*mut c_void, usize);
type RandomBelow = unsafe extern "C" fn(u32) -> u32;
#[cfg(target_os = "macos")]
type Nanoseconds = unsafe extern "C" fn(c_int) -> u64;
#[cfg(target_os = "macos")]
type CopyBytes = unsafe extern "C" fn(*const c_void, *mut c_void, usize) -> c_int;
type Getaddrinfo = unsafe extern "C" fn(*const c_char, *const c_char, *const c_void, *mut *mut c_void) -> c_int;
type Execve = unsafe extern "C" fn(*const c_char, *const *const c_char, *const *const c_char) -> c_int;
#[cfg(target_os = "macos")]
type Execv = unsafe extern "C" fn(*const c_char, *const *const c_char) -> c_int;
type Spawn = unsafe extern "C" fn(
    *mut c_int,
    *const c_char,
    *const c_void,
    *const c_void,
    *const *const c_char,
    *const *const c_char,
) -> c_int;
type Exit = unsafe extern "C" fn(c_int) -> !;

/// The mode of an open with `flags`, which follows them as a variadic argument when [`moded`] holds. Each other open
/// passes none, so the hook reads none and gives 0, which the C library ignores.
///
/// # Safety
///
/// The caller of the open passes its mode in `rest` when [`moded`] holds.
unsafe fn mode(flags: c_int, mut rest: VaList<'_>) -> c_uint {
    match moded(flags) {
        // SAFETY: the caller passed the mode.
        true => unsafe { rest.next_arg::<c_uint>() },
        false => 0,
    }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn open(path: *const c_char, flags: c_int, rest: ...) -> c_int {
    // SAFETY: the caller keeps the contract of `open`.
    let mode = unsafe { mode(flags, rest) };
    served_open(
        AT_FDCWD,
        path,
        flags,
        // SAFETY: the caller keeps the contract of `open`, and a served path ends with a NUL byte.
        |_, path| unsafe { real::open(path, flags, mode) },
    )
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn openat(dirfd: c_int, path: *const c_char, flags: c_int, rest: ...) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the caller keeps the contract of `openat`.
    let mode = unsafe { mode(flags, rest) };
    served_open(
        dirfd,
        path,
        flags,
        // SAFETY: the type is that of `openat`, the caller keeps its contract, and a served path ends with a
        // NUL byte.
        |dirfd, path| unsafe { call(&NEXT, c"openat", -1, |next: AtFlagsMode| next(dirfd, path, flags, mode)) },
    )
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut c_void {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    served_open(
        AT_FDCWD,
        path,
        fopen_flags(mode),
        // SAFETY: the type is that of `fopen`, the caller keeps its contract, and a served path ends with a NUL
        // byte.
        |_, path| unsafe { call(&NEXT, c"fopen", ptr::null_mut(), |next: Fopen| next(path, mode)) },
    )
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn freopen(path: *const c_char, mode: *const c_char, stream: *mut c_void) -> *mut c_void {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the caller keeps the contract of `freopen`.
    unsafe { reopened((&NEXT, c"freopen"), path, mode, stream) }
}

/// Calls the `freopen` that `next` names, and records the open. With no path, `stream` takes a new mode for its own file,
/// which is a gap.
///
/// # Safety
///
/// As `freopen`.
unsafe fn reopened(
    next: (&AtomicUsize, &CStr),
    path: *const c_char,
    mode: *const c_char,
    stream: *mut c_void,
) -> *mut c_void {
    type Freopen = unsafe extern "C" fn(*const c_char, *const c_char, *mut c_void) -> *mut c_void;
    if path.is_null() {
        gap();
    }
    // SAFETY: the type is that of `freopen`, the caller keeps its contract, and a served path ends with a NUL byte.
    served_open(AT_FDCWD, path, fopen_flags(mode), |_, file| unsafe {
        // A failed call closes the stream, so a served file that does not exist gets no call.
        if file != path && real::access(file, F_OK) != 0 {
            return ptr::null_mut();
        }
        call(next.0, next.1, ptr::null_mut(), |next: Freopen| {
            next(file, mode, stream)
        })
    })
}

/// Record the native reply at the path that supplied it. The reader maps a generated file to its workspace name.
fn stat_result(
    (dirfd, path): (c_int, *const c_char),
    calls: (Option<Call>, Option<Call>),
    (buffer, at): (*mut c_void, usize),
    query: impl Fn(c_int, *const c_char) -> c_int,
) -> c_int {
    served(
        dirfd,
        path,
        |result| result < 0,
        query,
        |file, result| {
            let (fd, actual) = file.map_or((dirfd, path), |file| (AT_FDCWD, file.as_ptr()));
            metadata(fd, actual, calls, (buffer, at), result);
        },
    )
}

/// Forwards a path stat that returns to `at`, and records its returned fields before control returns to its caller.
fn stat_call(
    slot: &AtomicUsize,
    name: &CStr,
    op: Call,
    path: *const c_char,
    (buffer, at): (*mut c_void, usize),
) -> c_int {
    // SAFETY: each caller supplies a path stat with this ABI. A served path ends with a NUL byte.
    stat_result((AT_FDCWD, path), (Some(op), None), (buffer, at), |_, path| unsafe {
        call(slot, name, -1, |next: PathBuffer| next(path, buffer))
    })
}

asking!(
    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    stat => stat_at, "rdx", "x2"
);

unsafe extern "C" fn stat_at(path: *const c_char, buffer: *mut c_void, at: usize) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    stat_call(&NEXT, c"stat", Call::Stat, path, (buffer, at))
}

asking!(
    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    lstat => lstat_at, "rdx", "x2"
);

unsafe extern "C" fn lstat_at(path: *const c_char, buffer: *mut c_void, at: usize) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    stat_call(&NEXT, c"lstat", Call::Lstat, path, (buffer, at))
}

/// Records the result returned by the native descriptor lookup, which returns to `at`.
fn fd_stat(slot: &AtomicUsize, name: &CStr, fd: c_int, (buffer, at): (*mut c_void, usize)) -> c_int {
    // SAFETY: each hook supplies its original descriptor, buffer, and ABI.
    let result = unsafe { call(slot, name, -1, |next: FdBuffer| next(fd, buffer)) };
    descriptor_metadata(fd, Some(Call::Stat), (buffer, at), result)
}

asking!(
    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    fstat => fstat_at, "rdx", "x2"
);

unsafe extern "C" fn fstat_at(fd: c_int, buffer: *mut c_void, at: usize) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    fd_stat(&NEXT, c"fstat", fd, (buffer, at))
}

/// Forwards an `fstatat` that returns to `at`, and records what it found.
fn stat_relative(
    (slot, name): (&AtomicUsize, &CStr),
    (dirfd, path): (c_int, *const c_char),
    (buffer, at): (*mut c_void, usize),
    flags: c_int,
) -> c_int {
    let calls = (stat_flags(flags), Some(Call::Stat));
    // SAFETY: both hooks use the native fstatat ABI. Each served path ends with a NUL byte.
    stat_result((dirfd, path), calls, (buffer, at), |fd, path| unsafe {
        call(slot, name, -1, |next: AtBuffer| next(fd, path, buffer, flags))
    })
}

asking!(
    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    fstatat => fstatat_at, "r8", "x4"
);

unsafe extern "C" fn fstatat_at(
    dirfd: c_int,
    path: *const c_char,
    buffer: *mut c_void,
    flags: c_int,
    at: usize,
) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let name = c"fstatat";
    #[cfg(target_os = "macos")]
    if flags & host::AT_REALDEV != 0 {
        // Cargo asks so when it takes its target directory out of the backups. The flag changes only the device of the
        // reply, which follows from the plain reply. The validator repeats the plain call.
        let mut fields = [0u64; 32];
        let plain = (fields.as_mut_ptr().cast(), at);
        stat_relative((&NEXT, name), (dirfd, path), plain, flags & !host::AT_REALDEV);
        // SAFETY: the type is that of `fstatat`, and the caller keeps its contract.
        return unsafe { call(&NEXT, name, -1, |next: AtBuffer| next(dirfd, path, buffer, flags)) };
    }
    stat_relative((&NEXT, name), (dirfd, path), (buffer, at), flags)
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn access(path: *const c_char, mode: c_int) -> c_int {
    // SAFETY: the caller keeps the contract of `access`, and a served path ends with a NUL byte.
    accessed(AT_FDCWD, path, mode, |_, path| unsafe { real::access(path, mode) })
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn faccessat(dirfd: c_int, path: *const c_char, mode: c_int, flags: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // The trace repeats no lookup of the rights of a link itself.
    let rights = if stat_flags(flags) == Some(Call::Lstat) {
        F_OK
    } else {
        mode
    };
    // SAFETY: the type is that of `faccessat`, the caller keeps its contract, and a served path ends with a NUL byte.
    accessed(dirfd, path, rights, |dirfd, path| unsafe {
        call(&NEXT, c"faccessat", -1, |next: Faccessat| {
            next(dirfd, path, mode, flags)
        })
    })
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn readlink(path: *const c_char, buffer: *mut c_char, len: usize) -> isize {
    // SAFETY: the caller keeps the contract of `readlink`.
    let result = unsafe { real::readlink(path, buffer, len) };
    linked(AT_FDCWD, path, buffer, result);
    result
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn readlinkat(dirfd: c_int, path: *const c_char, buffer: *mut c_char, len: usize) -> isize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `readlinkat`, and the caller keeps its contract.
    let result = unsafe {
        call(&NEXT, c"readlinkat", -1, |next: Readlinkat| {
            next(dirfd, path, buffer, len)
        })
    };
    linked(dirfd, path, buffer, result);
    result
}

asking!(
    /// `realpath`, which is `realpath$DARWIN_EXTSN` on macOS: the resolved path of a name ([`asked`]).
    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    realpath => realpath_at, "rdx", "x2"
);

unsafe extern "C" fn realpath_at(path: *const c_char, resolved: *mut c_char, at: usize) -> *mut c_char {
    // SAFETY: the caller keeps the contract of `realpath`.
    let result = unsafe { real::realpath(path, resolved) };
    self::resolved(path, result, at);
    result
}

asking!(
    /// glibc `__realpath_chk`, which `realpath` becomes with `_FORTIFY_SOURCE`.
    #[cfg(target_os = "linux")]
    #[unsafe(no_mangle)]
    __realpath_chk => realpath_chk_at, "rcx", "x3"
);

#[cfg(target_os = "linux")]
unsafe extern "C" fn realpath_chk_at(path: *const c_char, resolved: *mut c_char, len: usize, at: usize) -> *mut c_char {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `__realpath_chk`, and the caller keeps its contract.
    let result = unsafe {
        call(&NEXT, c"__realpath_chk", ptr::null_mut(), |next: RealpathChecked| {
            next(path, resolved, len)
        })
    };
    self::resolved(path, result, at);
    result
}

asking!(
    /// glibc `canonicalize_file_name`, the `realpath` of a new buffer.
    #[cfg(target_os = "linux")]
    #[unsafe(no_mangle)]
    canonicalize_file_name => canonical_at, "rsi", "x1"
);

#[cfg(target_os = "linux")]
unsafe extern "C" fn canonical_at(path: *const c_char, at: usize) -> *mut c_char {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `canonicalize_file_name`, and the caller keeps its contract.
    let result = unsafe {
        call(&NEXT, c"canonicalize_file_name", ptr::null_mut(), |next: Canonical| {
            next(path)
        })
    };
    resolved(path, result, at);
    result
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn opendir(path: *const c_char) -> *mut c_void {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // The call reads the entries of a union mount itself.
    let at = stamp();
    // SAFETY: the type is that of `opendir`, and the caller keeps its contract.
    let dir = unsafe { call(&NEXT, c"opendir", ptr::null_mut(), |next: Opendir| next(path)) };
    match dir.is_null() {
        true => path_event(FAILED, AT_FDCWD, path),
        // SAFETY: the call opened the stream.
        false => path_observation(b'L', AT_FDCWD, path, Some((unsafe { dirfd(dir) }, at))),
    }
    dir
}

/// `fdopendir` lists the directory of `fd`. An open that took `fd` with no `O_DIRECTORY` recorded its kind. An open with
/// `O_DIRECTORY` recorded the listing already. Linux keeps that flag for `fd` and for each copy of it, and macOS does
/// not, so only Linux skips the second record.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn fdopendir(fd: c_int) -> *mut c_void {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // The call of macOS reads the first entries itself.
    let at = stamp();
    // SAFETY: the type is that of `fdopendir`, and the caller keeps its contract.
    let dir = unsafe { call(&NEXT, c"fdopendir", ptr::null_mut(), |next: Fdopendir| next(fd)) };
    // SAFETY: `F_GETFL` reads the flags of an open descriptor, and changes nothing.
    if !dir.is_null() && !(cfg!(target_os = "linux") && unsafe { fcntl(fd, F_GETFL) } & O_DIRECTORY != 0) {
        path_observation(b'L', fd, c"".as_ptr(), Some((fd, at)));
    }
    dir
}

// The C library enumerates glob and tree-walk directories through internal calls. Hooks cannot observe those calls.
// `nftw` with `FTW_CHDIR` and `fts_read` also change the working directory through them. So each walk is a gap.

/// Records what `glob` lists for `pattern` with `flags`: the directory before the last name. A pattern with magic before
/// its last name lists each directory that the magic finds. A pattern that starts with `~` reads the home directory.
/// Each of these is a gap. With `GLOB_ALTDIRFUNC`, the functions of the caller list each directory through the hooks of
/// this library.
fn globbed(pattern: *const c_char, flags: c_int) {
    if pattern.is_null() {
        return;
    }
    // SAFETY: the pattern ends with a NUL byte.
    let pattern = unsafe { CStr::from_ptr(pattern) }.to_bytes();
    let dir = match pattern.iter().rposition(|&byte| byte == b'/') {
        Some(0) => b"/".as_slice(),
        Some(end) => &pattern[..end],
        None => b".",
    };
    let magic = dir.iter().any(|byte| b"*?[{\\".contains(byte));
    let own = flags & GLOB_ALTDIRFUNC == 0;
    let mut listed = Text::<PATH>::new();
    if pattern.first() == Some(&b'~') || (own && (magic || !listed.push(dir))) {
        gap();
    } else if own {
        path_event(b'L', AT_FDCWD, listed.as_ptr());
    }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn glob(pattern: *const c_char, flags: c_int, error: *const c_void, found: *mut c_void) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    globbed(pattern, flags);
    // SAFETY: the type is that of `glob`, and the caller keeps its contract.
    unsafe {
        call(&NEXT, c"glob", GLOB_ABORTED, |next: Glob| {
            next(pattern, flags, error, found)
        })
    }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn nftw(dir: *const c_char, each: *const c_void, open: c_int, flags: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    gap();
    // SAFETY: the type is that of `nftw`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"nftw", -1, |next: Nftw| next(dir, each, open, flags)) }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn ftw(dir: *const c_char, each: *const c_void, open: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    gap();
    // SAFETY: the type is that of `ftw`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"ftw", -1, |next: Ftw| next(dir, each, open)) }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn fts_open(roots: *const *const c_char, options: c_int, compare: *const c_void) -> *mut c_void {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    gap();
    // SAFETY: the type is that of `fts_open`, and the caller keeps its contract.
    unsafe {
        call(&NEXT, c"fts_open", ptr::null_mut(), |next: FtsOpen| {
            next(roots, options, compare)
        })
    }
}

hooks! {
    scandir(path: *const c_char, list: *mut c_void, filter: *const c_void, compare: *const c_void) -> 0..
        => scanned((AT_FDCWD, path));
    creat(path: *const c_char, mode: c_uint) -> 0.. => changed((true, AT_FDCWD, path));
    mkdir(path: *const c_char, mode: c_uint) -> 0 => new_directory([(AT_FDCWD, path)]);
    mkdirat(dirfd: c_int, path: *const c_char, mode: c_uint) -> 0 => new_directory([(dirfd, path)]);
    /// The action of a spawn that starts its program in another directory. `current_dir` of std takes it.
    posix_spawn_file_actions_addchdir_np(actions: *mut c_void, path: *const c_char) -> 0 => entering(path);
    mkfifo(path: *const c_char, mode: c_uint) -> 0 => written([(AT_FDCWD, path)]);
    mknod(path: *const c_char, mode: c_uint, device: Device) -> 0 => written([(AT_FDCWD, path)]);
    // macOS has `mkfifoat` and `mknodat` since version 13. dyld of an older version refuses a table that names them.
    #[cfg(target_os = "linux")]
    mkfifoat(dirfd: c_int, path: *const c_char, mode: c_uint) -> 0 => written([(dirfd, path)]);
    #[cfg(target_os = "linux")]
    mknodat(dirfd: c_int, path: *const c_char, mode: c_uint, device: Device) -> 0 => written([(dirfd, path)]);
    unlink(path: *const c_char) -> 0 => removed([(AT_FDCWD, path)]);
    unlinkat(dirfd: c_int, path: *const c_char, flags: c_int) -> 0 => removed([(dirfd, path)]);
    rmdir(path: *const c_char) -> 0 => removed([(AT_FDCWD, path)]);
    /// `remove`. glibc and musl remove the path through calls of their own, which pass each other hook. On macOS, the
    /// hooks of `unlink` and `rmdir` see it.
    #[cfg(target_os = "linux")]
    remove(path: *const c_char) -> 0 => removed([(AT_FDCWD, path)]);
    rename(from: *const c_char, to: *const c_char) -> 0 => removed([(AT_FDCWD, from), (AT_FDCWD, to)]);
    renameat(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char) -> 0
        => removed([(from_dir, from), (to_dir, to)]);
    /// `renamex_np`, the `rename` of macOS with flags.
    #[cfg(target_os = "macos")]
    renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> 0
        => removed([(AT_FDCWD, from), (AT_FDCWD, to)]);
    /// `renameatx_np`, the `renameat` of macOS with flags.
    #[cfg(target_os = "macos")]
    renameatx_np(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: c_uint) -> 0
        => removed([(from_dir, from), (to_dir, to)]);
    symlink(target: *const c_char, path: *const c_char) -> 0 => new_link([(AT_FDCWD, path)]);
    symlinkat(target: *const c_char, dirfd: c_int, path: *const c_char) -> 0 => new_link([(dirfd, path)]);
    /// `link`. The source is linked (`K`): the run reads it, and the link moves its change time.
    link(from: *const c_char, to: *const c_char) -> 0 => copied((b'K', (AT_FDCWD, from), (AT_FDCWD, to)));
    /// `linkat`, which `std::fs::hard_link` calls. With `AT_EMPTY_PATH`, the source is the open file `from_dir`, whose
    /// open is in the record. Else the source is linked (`K`), as for `link`.
    linkat(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: c_int) -> 0
        => copied((b'K', (from_dir, if flags & AT_EMPTY_PATH == 0 { from } else { ptr::null() }), (to_dir, to)));
    /// `clonefile`: the clone of the file `from` at the new path `to`, with no `open` of either. A clone keeps the
    /// change time of `from`, so `from` is an input.
    #[cfg(target_os = "macos")]
    clonefile(from: *const c_char, to: *const c_char, flags: c_uint) -> 0
        => copied((b'R', (AT_FDCWD, from), (AT_FDCWD, to)));
    /// `clonefileat`: as [`clonefile`], with each path relative to its directory.
    #[cfg(target_os = "macos")]
    clonefileat(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: c_uint) -> 0
        => copied((b'R', (from_dir, from), (to_dir, to)));
    /// `fclonefileat`: the clone of an open file at a new path. `std::fs::copy` makes each copy on APFS with it, and
    /// calls no `open` for the new file. The open of the source is in the record.
    #[cfg(target_os = "macos")]
    fclonefileat(source: c_int, dirfd: c_int, path: *const c_char, flags: u32) -> 0 => written([(dirfd, path)]);
    truncate(path: *const c_char, len: i64) -> 0 => changed((true, AT_FDCWD, path));

    // Calls that change the owner, the mode or the times of a path. Each moves the change time of the path, which the
    // stamp of an input holds. So each is a write.
    chown(path: *const c_char, user: c_uint, group: c_uint) -> 0 => changed((true, AT_FDCWD, path));
    lchown(path: *const c_char, user: c_uint, group: c_uint) -> 0 => written([(AT_FDCWD, path)]);
    fchownat(dirfd: c_int, path: *const c_char, user: c_uint, group: c_uint, flags: c_int) -> 0
        => changed((flags & NOFOLLOW == 0, dirfd, path));
    chmod(path: *const c_char, mode: c_uint) -> 0 => changed((true, AT_FDCWD, path));
    fchmodat(dirfd: c_int, path: *const c_char, mode: c_uint, flags: c_int) -> 0
        => changed((flags & NOFOLLOW == 0, dirfd, path));
    utime(path: *const c_char, times: *const c_void) -> 0 => changed((true, AT_FDCWD, path));
    utimes(path: *const c_char, times: *const c_void) -> 0 => changed((true, AT_FDCWD, path));
    lutimes(path: *const c_char, times: *const c_void) -> 0 => written([(AT_FDCWD, path)]);
    #[cfg(target_os = "linux")]
    futimesat(dirfd: c_int, path: *const c_char, times: *const c_void) -> 0 => changed((true, dirfd, path));
    /// `utimensat`. On Linux, a null path names the open file `dirfd`, as `futimens` does. The hook records nothing for
    /// it.
    utimensat(dirfd: c_int, path: *const c_char, times: *const c_void, flags: c_int) -> 0
        => changed((flags & NOFOLLOW == 0, dirfd, path));
    /// `setattrlist`, which changes the attributes of a path, such as its times or its mode. `std::fs::set_times` calls
    /// it on macOS. Bit 0 of the options is `FSOPT_NOFOLLOW`.
    #[cfg(target_os = "macos")]
    setattrlist(path: *const c_char, list: *mut c_void, buffer: *mut c_void, size: usize, options: c_uint) -> 0
        => changed((options & 1 == 0, AT_FDCWD, path));
    // An extended attribute. On macOS, bit 0 of the options is `XATTR_NOFOLLOW`.
    #[cfg(target_os = "macos")]
    setxattr(
        path: *const c_char, name: *const c_char, value: *const c_void, size: usize, position: u32, options: c_int
    ) -> 0 => changed((options & 1 == 0, AT_FDCWD, path));
    #[cfg(target_os = "macos")]
    fsetxattr(
        fd: c_int, name: *const c_char, value: *const c_void, size: usize, position: u32, options: c_int
    ) -> 0 => changed((true, fd, c"".as_ptr()));
    #[cfg(target_os = "macos")]
    removexattr(path: *const c_char, name: *const c_char, options: c_int) -> 0
        => changed((options & 1 == 0, AT_FDCWD, path));
    #[cfg(target_os = "macos")]
    fremovexattr(fd: c_int, name: *const c_char, options: c_int) -> 0 => changed((true, fd, c"".as_ptr()));
    #[cfg(target_os = "linux")]
    setxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: usize, flags: c_int) -> 0
        => changed((true, AT_FDCWD, path));
    #[cfg(target_os = "linux")]
    lsetxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: usize, flags: c_int) -> 0
        => written([(AT_FDCWD, path)]);
    #[cfg(target_os = "linux")]
    fsetxattr(fd: c_int, name: *const c_char, value: *const c_void, size: usize, flags: c_int) -> 0
        => changed((true, fd, c"".as_ptr()));
    #[cfg(target_os = "linux")]
    removexattr(path: *const c_char, name: *const c_char) -> 0 => changed((true, AT_FDCWD, path));
    #[cfg(target_os = "linux")]
    lremovexattr(path: *const c_char, name: *const c_char) -> 0 => written([(AT_FDCWD, path)]);
    #[cfg(target_os = "linux")]
    fremovexattr(fd: c_int, name: *const c_char) -> 0 => changed((true, fd, c"".as_ptr()));

    // The template holds the name of the new file after the call. `suffix` counts its bytes after the `XXXXXX`.
    mkstemp(template: *mut c_char) -> 0.. => made((b'W', template));
    mkostemp(template: *mut c_char, flags: c_int) -> 0.. => made((b'W', template));
    mkstemps(template: *mut c_char, suffix: c_int) -> 0.. => made((b'W', template));
    mkostemps(template: *mut c_char, suffix: c_int, flags: c_int) -> 0.. => made((b'W', template));
}

/// Whether a call for an extended attribute with `options` follows a link at the end of its path. `None` with another
/// option than `XATTR_NOFOLLOW`, or with a `position` in a resource fork.
#[cfg(target_os = "macos")]
const fn follows(position: u32, options: c_int) -> Option<bool> {
    match (position, options) {
        (0, 0) => Some(true),
        (0, 1) => Some(false),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
attributes! {
    getxattr(path: *const c_char, name: *const c_char; value, size; position: u32, options: c_int)
        => (AT_FDCWD, path), follows(position, options), name;
    fgetxattr(fd: c_int, name: *const c_char; value, size; position: u32, options: c_int)
        => (fd, c"".as_ptr()), follows(position, options), name;
    listxattr(path: *const c_char; list, size; options: c_int)
        => (AT_FDCWD, path), follows(0, options), ptr::null();
    flistxattr(fd: c_int; list, size; options: c_int) => (fd, c"".as_ptr()), follows(0, options), ptr::null();
}

#[cfg(target_os = "linux")]
attributes! {
    getxattr(path: *const c_char, name: *const c_char; value, size) => (AT_FDCWD, path), Some(true), name;
    lgetxattr(path: *const c_char, name: *const c_char; value, size) => (AT_FDCWD, path), Some(false), name;
    fgetxattr(fd: c_int, name: *const c_char; value, size) => (fd, c"".as_ptr()), Some(true), name;
    listxattr(path: *const c_char; list, size) => (AT_FDCWD, path), Some(true), ptr::null();
    llistxattr(path: *const c_char; list, size) => (AT_FDCWD, path), Some(false), ptr::null();
    flistxattr(fd: c_int; list, size) => (fd, c"".as_ptr()), Some(true), ptr::null();
}

/// `mkdtemp`: the template holds the name of the directory after the call.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn mkdtemp(template: *mut c_char) -> *mut c_char {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    made(
        (b'w', template),
        |dir: &*mut c_char| !dir.is_null(),
        // SAFETY: the type is that of `mkdtemp`, and the caller keeps its contract.
        || unsafe { call(&NEXT, c"mkdtemp", ptr::null_mut(), |next: TemplateDir| next(template)) },
    )
}

asking!(
    /// `getenv`. A proc macro that reads a variable by name can take a path of its worktree ([`asked`]).
    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    getenv => getenv_at, "rsi", "x1"
);

unsafe extern "C" fn getenv_at(name: *const c_char, at: usize) -> *mut c_char {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `getenv`, and the caller keeps its contract.
    let value = unsafe { call(&NEXT, c"getenv", ptr::null_mut(), |next: Getenv| next(name)) };
    read_variable(name, at, !value.is_null());
    value
}

/// Records the read of the variable `name` in a call that returns to `at`. The run of a script that lacks the variable
/// ends here ([`stop`]).
fn read_variable(name: *const c_char, at: usize, present: bool) {
    if !name.is_null()
        && let Some(state) = tracing()
    {
        // SAFETY: the name ends with a NUL byte.
        let name = unsafe { CStr::from_ptr(name) }.to_bytes();
        // A tool cannot request a missing session value on behalf of the script. Keep every value it received.
        if state.script
            && !present
            && state.token.as_bytes() == b"0"
            && core::str::from_utf8(name).is_ok_and(super::session::session)
            // SAFETY: the loader finishes the code table before the image traces.
            && unsafe { &*CODE.0.get() }.tool(at) == Some(true)
        {
            return;
        }
        name_event(if late(at) { b'e' } else { b'E' }, name);
        if lacks(state, name) {
            stop();
        }
    }
}

/// Whether the run of a script lacks the variable `name` ([`LACKED`]).
fn lacks(state: &State, name: &[u8]) -> bool {
    let mut lines = state.lacked.as_bytes().split_inclusive(|&byte| byte == b'\n');
    lines.any(|line| line.strip_suffix(b"\n") == Some(name))
}

/// Ends the run of a script that lacks an entry of the root `[env]` before the image starts `program`, whose questions no
/// record shows. A script always has each name that a tool of [`names::names_variables`] takes from an entry.
fn unseen(state: &State, program: &[u8]) {
    if lacks(state, names::TABLE.as_bytes()) && !names::names_variables(program) {
        name_event(b'E', names::TABLE.as_bytes());
        stop();
    }
}

/// Ends the run of a script that lacks a variable. subrosa starts it again with the variable. Each program of its group
/// gets the signal and can remove its lock files, because a file outside `OUT_DIR` stays for the next start.
fn stop() {
    const SIGTERM: c_int = 15;
    // SAFETY: the call takes plain integers. subrosa gives each run a process group of its own.
    unsafe { kill(0, SIGTERM) };
}

// Where the image runs. A process can take the path of its worktree with no read of a file: from its working directory,
// from the path of its program, from the resolved path of a name or of a descriptor, or from its whole environment. Each
// hook but the last sets `PLACE`, which binds a test to its checkout. On macOS, std asks for the whole environment at each
// start of a program, and on Linux no hook sees who reads it. A hook sets `LOADED` when the code that asked came with an
// object that the image loaded after its start. rustc asks for its working directory and its environment itself. subrosa
// binds a compile to its workspace only when a proc macro asks.

/// The count of the objects of the image at its start ([`load`]): the program and each library that the loader mapped
/// for it. The objects of the start stay loaded, and come first in the order of the loader.
static START: AtomicUsize = AtomicUsize::new(usize::MAX);

/// The most ranges of code of the start that [`Code`] holds. rustc starts with about 550 images on macOS, and with
/// about 20 segments of code on Linux.
const RANGES: usize = 1024;

/// A dynamic Rust standard library asks for variables on behalf of the program itself.
fn tool_library(name: *const c_char) -> bool {
    if name.is_null() {
        return false;
    }
    // SAFETY: the loader keeps the NUL-terminated name of each image during initialization.
    let path = unsafe { CStr::from_ptr(name) }.to_bytes();
    let file = path.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
    !file.is_empty() && !file.starts_with(b"libstd-")
}

/// The code of the objects of the start: the address range of each segment of code, sorted by its start. A hook finds
/// the code of its caller there with no walk of the objects and no call of the loader. Code past [`RANGES`] counts as
/// code that came later, which marks more and keys more.
struct Code {
    ranges: [(usize, usize, bool); RANGES],
    len: usize,
}

/// The code of the start. Only [`load`] writes it, before the image traces.
static CODE: Shared<Code> = Shared(UnsafeCell::new(Code {
    ranges: [(0, 0, false); RANGES],
    len: 0,
}));

impl Code {
    /// Takes the code of each object of the image now, and returns the count of the objects.
    fn start(&mut self) -> usize {
        #[cfg(target_os = "linux")]
        let count = elf::start(self);
        #[cfg(target_os = "macos")]
        let count = {
            // SAFETY: `_dyld_image_count` has no precondition.
            let count = unsafe { _dyld_image_count() };
            for index in 0..count {
                // SAFETY: dyld gives the header of a loaded image, or NULL for an index that an unload removed.
                let header = unsafe { _dyld_get_image_header(index) };
                // SAFETY: a header that dyld gives starts a mapped 64-bit image.
                if let Some(len) = (!header.is_null()).then(|| unsafe { text(header) }).flatten() {
                    // SAFETY: the index belongs to the loaded image whose header dyld gave above.
                    let tool = !main_image(header) && tool_library(unsafe { _dyld_get_image_name(index) });
                    self.add(header.addr(), len, tool);
                }
            }
            count as usize
        };
        self.ranges[..self.len].sort_unstable();
        count
    }

    /// Adds the code of `len` bytes at `start`. Past [`RANGES`] it adds nothing.
    fn add(&mut self, start: usize, len: usize, tool: bool) {
        if let Some(range) = self.ranges.get_mut(self.len) {
            *range = (start, start.saturating_add(len), tool);
            self.len += 1;
        }
    }

    /// Whether a linked tool owns the call site, or `None` for code outside the initial image.
    fn tool(&self, at: usize) -> Option<bool> {
        let ranges = &self.ranges[..self.len];
        let next = ranges.partition_point(|&(start, ..)| start <= at);
        let (_, end, tool) = ranges[next.checked_sub(1)?];
        (at < end).then_some(tool)
    }
}

/// Whether the image called `dlopen` with a path after its start ([`loading`]). Until then, no code of the image came
/// later, and a hook needs no look at the code.
static LOADS: AtomicBool = AtomicBool::new(false);

/// The image asked for its whole environment, or for where it runs when `place` holds, in a call that returns to `at`. A
/// process that is not the image marks nothing (see [`own`]).
fn asked(place: bool, at: usize) {
    let later = late(at);
    if (place || later) && tracing().is_some_and(own) {
        record::mark(if place { record::PLACE } else { 0 } | if later { record::LOADED } else { 0 });
    }
}

/// Whether a call returns to `at` in code that came with an object that the image loaded after its start, or with no
/// object of the start. Such code also gets the native metadata reply of its call ([`crate::metadata::LATER`]). rustc
/// stats each path itself, and a compile keys only the kind of its replies. A proc macro gets each field of its replies,
/// and its compile keys them. A library of the system that the start loaded makes its calls for its caller, so a reply
/// that a proc macro gets through `fts` of the C library reads as a reply of the start. std calls each stat itself.
fn late(at: usize) -> bool {
    // SAFETY: only `load` writes the code, and it does so before the image traces.
    LOADS.load(Relaxed) && unsafe { &*CODE.0.get() }.tool(at).is_none()
}

/// Records what can reach an object that the image loaded after its start with no event of its own (`elf::unseen`). The
/// image calls it as it ends and before it replaces its program.
#[cfg(target_os = "linux")]
fn scan() {
    if LOADS.load(Relaxed) {
        elf::unseen(START.load(Relaxed));
    }
}

/// The load command of a segment of a 64-bit image.
#[cfg(target_os = "macos")]
const LC_SEGMENT_64: u32 = 0x19;

/// The bytes of the segment `__TEXT` of the 64-bit image at `header`. The segment starts with the header, and holds the
/// code of the image.
///
/// # Safety
///
/// `header` starts a mapped 64-bit Mach-O image.
#[cfg(target_os = "macos")]
unsafe fn text(header: *const c_void) -> Option<usize> {
    let mut len = None;
    // SAFETY: the caller gives the image.
    unsafe {
        commands(header, |kind, command| {
            if kind == LC_SEGMENT_64 && command.get(8..24) == Some(b"__TEXT\0\0\0\0\0\0\0\0\0\0") {
                len = command
                    .get(32..40)
                    .and_then(|size| Some(u64::from_le_bytes(size.try_into().ok()?)));
            }
            len.is_some()
        })
    };
    len.and_then(|len| usize::try_from(len).ok())
}

/// Gives `each` the kind and the bytes of each load command of the 64-bit Mach-O image at `header`, until `each`
/// returns `true`. Returns whether it did, or `None` for a command that its image does not bound.
///
/// # Safety
///
/// `header` starts a mapped 64-bit Mach-O image.
#[cfg(target_os = "macos")]
unsafe fn commands(header: *const c_void, mut each: impl FnMut(u32, &[u8]) -> bool) -> Option<bool> {
    let word = |bytes: &[u8], at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    // SAFETY: a 64-bit Mach-O header has 32 bytes.
    let fields = unsafe { core::slice::from_raw_parts(header.cast::<u8>(), 32) };
    let (count, size) = (word(fields, 16)?, word(fields, 20)? as usize);
    // SAFETY: the load commands of the image follow its header in its mapping, `size` bytes of them.
    let commands = unsafe { core::slice::from_raw_parts(header.cast::<u8>().add(32), size) };
    let mut at = 0;
    for _ in 0..count {
        let command = commands.get(at..)?;
        let len = word(command, 4)? as usize;
        if len < 12 || len > command.len() {
            return None;
        }
        if each(word(command, 0)?, &command[..len]) {
            return Some(true);
        }
        at += len;
    }
    Some(false)
}

/// The load commands of a library: `LC_LOAD_DYLIB`, `LC_LAZY_LOAD_DYLIB`, `LC_LOAD_WEAK_DYLIB`, `LC_REEXPORT_DYLIB`, and
/// `LC_LOAD_UPWARD_DYLIB`.
#[cfg(target_os = "macos")]
const LIBRARIES: [u32; 5] = [0xc, 0x20, 0x8000_0018, 0x8000_001f, 0x8000_0023];

/// Gives `each` the path in each load command of the 64-bit Mach-O image at `header` whose kind is one of `kinds`, until
/// `each` returns `true`. Returns whether it did, or `None` as [`commands`].
///
/// # Safety
///
/// `header` starts a mapped 64-bit Mach-O image.
#[cfg(target_os = "macos")]
unsafe fn names(header: *const c_void, kinds: &[u32], mut each: impl FnMut(&[u8]) -> bool) -> Option<bool> {
    let read = |kind: u32, command: &[u8]| {
        kinds.contains(&kind) && {
            let at = (command.get(8..12).and_then(|at| at.try_into().ok())).map_or(0, u32::from_le_bytes);
            let name = command.get(at as usize..).unwrap_or_default();
            each(name.split(|&byte| byte == 0).next().unwrap_or_default())
        }
    };
    // SAFETY: the caller gives the image.
    unsafe { commands(header, read) }
}

/// Report later images that link a library outside the system. They can call the standard library of rustc
/// with no mark at the call site. The reader knows which library is the compiler's own backend.
#[cfg(target_os = "macos")]
fn scan() {
    if !LOADS.load(Relaxed) {
        return;
    }
    // SAFETY: `_dyld_image_count` has no precondition.
    let count = unsafe { _dyld_image_count() };
    for index in u32::try_from(START.load(Relaxed)).unwrap_or(u32::MAX)..count {
        // SAFETY: dyld gives the header of a loaded image, or NULL for an index that an unload removed.
        let header = unsafe { _dyld_get_image_header(index) };
        if header.is_null() {
            continue;
        }
        // SAFETY: dyld gives the header of a mapped 64-bit image.
        if unsafe { names(header, &LIBRARIES, |name| !of_system(name)) } != Some(false) {
            // SAFETY: the loader gives the NUL-terminated path of this image while it is loaded.
            let name = unsafe { _dyld_get_image_name(index) };
            if name.is_null() {
                record::mark(record::UNATTRIBUTED);
            } else {
                // SAFETY: the loader gave the name of this image.
                push([b"j", unsafe { CStr::from_ptr(name) }.to_bytes_with_nul()]);
            }
        }
    }
}

/// The next `getcwd`, which the hook calls, and on Linux the tracer.
static GETCWD: AtomicUsize = AtomicUsize::new(0);

asking!(
    #[cfg_attr(target_os = "linux", unsafe(no_mangle))]
    getcwd => getcwd_at, "rdx", "x2"
);

unsafe extern "C" fn getcwd_at(buffer: *mut c_char, size: usize, at: usize) -> *mut c_char {
    asked(true, at);
    // SAFETY: the type is that of `getcwd`, and the caller keeps its contract.
    unsafe { call(&GETCWD, c"getcwd", ptr::null_mut(), |next: Getcwd| next(buffer, size)) }
}

asking!(
    /// glibc `__getcwd_chk`, which `getcwd` becomes with `_FORTIFY_SOURCE`.
    #[cfg(target_os = "linux")]
    #[unsafe(no_mangle)]
    __getcwd_chk => getcwd_chk_at, "rcx", "x3"
);

#[cfg(target_os = "linux")]
unsafe extern "C" fn getcwd_chk_at(buffer: *mut c_char, size: usize, len: usize, at: usize) -> *mut c_char {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    asked(true, at);
    // SAFETY: the type is that of `__getcwd_chk`, and the caller keeps its contract.
    unsafe {
        call(&NEXT, c"__getcwd_chk", ptr::null_mut(), |next: GetcwdChecked| {
            next(buffer, size, len)
        })
    }
}

asking!(
    #[cfg(target_os = "linux")]
    #[unsafe(no_mangle)]
    getwd => getwd_at, "rsi", "x1"
);

#[cfg(target_os = "linux")]
unsafe extern "C" fn getwd_at(buffer: *mut c_char, at: usize) -> *mut c_char {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    asked(true, at);
    // SAFETY: the type is that of `getwd`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"getwd", ptr::null_mut(), |next: Getwd| next(buffer)) }
}

asking!(
    #[cfg(target_os = "linux")]
    #[unsafe(no_mangle)]
    get_current_dir_name => current_dir_name_at, "rdi", "x0"
);

#[cfg(target_os = "linux")]
unsafe extern "C" fn current_dir_name_at(at: usize) -> *mut c_char {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    asked(true, at);
    // SAFETY: the type is that of `get_current_dir_name`, and it has no precondition.
    unsafe { call(&NEXT, c"get_current_dir_name", ptr::null_mut(), |next: Named| next()) }
}

asking!(
    /// `_NSGetEnviron`, which gives the whole environment of the image.
    #[cfg(target_os = "macos")]
    environ_hook => environ_at, "rdi", "x0"
);

#[cfg(target_os = "macos")]
unsafe extern "C" fn environ_at(at: usize) -> *mut *const *const c_char {
    asked(false, at);
    if tracing().is_some_and(own) {
        record::mark(record::ENVIRON);
        if late(at) {
            record::listed();
        }
    }
    // SAFETY: `_NSGetEnviron` has no precondition.
    unsafe { _NSGetEnviron() }
}

asking!(
    /// `_NSGetExecutablePath`, which gives the path of the program of the image.
    #[cfg(target_os = "macos")]
    executable_hook => executable_at, "rdx", "x2"
);

#[cfg(target_os = "macos")]
unsafe extern "C" fn executable_at(buffer: *mut c_char, size: *mut u32, at: usize) -> c_int {
    asked(true, at);
    // SAFETY: the caller keeps the contract of `_NSGetExecutablePath`.
    unsafe { _NSGetExecutablePath(buffer, size) }
}

/// `fcntl` of macOS: `F_GETPATH` and `F_GETPATH_NOFIRMLINK` give the path of a descriptor ([`fcntl_at`]). The shim keeps
/// each argument register and the stack of the call, whose variadic argument the next `fcntl` reads.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[unsafe(naked)]
unsafe extern "C" fn fcntl_hook() {
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-32]!",
        "mov x29, sp",
        "stp x0, x1, [sp, #16]",
        "mov x0, x1",
        "mov x1, x30",
        "bl {at}",
        "mov x16, x0",
        "ldp x0, x1, [sp, #16]",
        "ldp x29, x30, [sp], #32",
        "br x16",
        at = sym fcntl_at,
    );
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
#[unsafe(naked)]
unsafe extern "C" fn fcntl_hook() {
    core::arch::naked_asm!(
        "push rdi",
        "push rsi",
        "push rdx",
        "push rcx",
        "push r8",
        "push r9",
        "push rax",
        "mov edi, esi",
        "mov rsi, [rsp + 56]",
        "call {at}",
        "mov r11, rax",
        "pop rax",
        "pop r9",
        "pop r8",
        "pop rcx",
        "pop rdx",
        "pop rsi",
        "pop rdi",
        "jmp r11",
        at = sym fcntl_at,
    );
}

/// Marks a request for the path of a descriptor with `command` from the code at `at`, and gives the next `fcntl`.
#[cfg(target_os = "macos")]
unsafe extern "C" fn fcntl_at(command: c_int, at: usize) -> usize {
    /// `F_GETPATH` and `F_GETPATH_NOFIRMLINK`.
    const PATHS: [c_int; 2] = [50, 102];
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if PATHS.contains(&command) {
        asked(true, at);
    }
    // SAFETY: the table holds `fcntl`, and a function pointer has the size of `usize`.
    unsafe { next::<usize>(&NEXT, c"fcntl") }.unwrap_or_default()
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn chdir(path: *const c_char) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `chdir`, and the caller keeps its contract.
    let enter = || unsafe { call(&NEXT, c"chdir", -1, |next: OnePath| next(path)) };
    let result = entering(path, |result| *result == 0, enter);
    if result == 0 {
        moved();
    }
    result
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn fchdir(fd: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `fchdir`, and the caller keeps its contract.
    let result = unsafe { call(&NEXT, c"fchdir", -1, |next: OneFd| next(fd)) };
    if result == 0 {
        moved();
    }
    result
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn connect(fd: c_int, address: *const c_void, len: u32) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `connect`, and the caller keeps its contract.
    let result = unsafe { call(&NEXT, c"connect", -1, |next: Connect| next(fd, address, len)) };
    connected(fd, address, len, result);
    result
}

/// `connect$NOCANCEL` of macOS, which a program built with `__DARWIN_NON_CANCELABLE` calls for `connect`.
#[cfg(target_os = "macos")]
unsafe extern "C" fn connect_nocancel(fd: c_int, address: *const c_void, len: u32) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `connect`, and the caller keeps its contract.
    let result = unsafe { call(&NEXT, c"connect$NOCANCEL", -1, |next: Connect| next(fd, address, len)) };
    connected(fd, address, len, result);
    result
}

/// Records the connect of the socket `fd` to the address `address` of `len` bytes, which gave `result`. A stream socket
/// of the internet that connected, or began to (`EINPROGRESS`), gets the event `J` of its two addresses ([`joined`]).
/// A datagram socket gets the event `s`, for each later send goes to that address. A Unix stream socket that connected
/// gets the event `M` of its peer ([`peer`]). A Unix socket whose path is under a prefix that the trace leaves out,
/// such as the private machine admission of subrosa, gets no event. Each other connect is the event `N` of its address:
/// a failed connect depends on what holds the address, and a Unix datagram socket takes a datagram of each process.
fn connected(fd: c_int, address: *const c_void, len: u32, result: c_int) {
    if tracing().is_none() {
        return;
    }
    let error = errno();
    let started = result == 0 || error == EINPROGRESS;
    let name = socket_name(address, len);
    match family(address, len) {
        Some(AF_UNIX) if unnamed(name) => {}
        Some(AF_UNIX) if started && stream(fd) && peer(fd) => {}
        Some(AF_INET | AF_INET6)
            if started && joined(if stream(fd) { b'J' } else { b's' }, fd, Some((address, len))) => {}
        _ => name_event(b'N', name),
    }
    set_errno(error);
}

/// `bind`. A Unix datagram socket that binds a path takes a datagram from each process that names the path, so it is
/// the event `N` of the path, also under a prefix that the trace leaves out. A datagram socket of the internet gets the
/// event `n` of the address that it has now. A bound stream socket exchanges data only through a connect or an accept,
/// which have their events.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn bind(fd: c_int, address: *const c_void, len: u32) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `bind`, and the caller keeps its contract.
    let result = unsafe { call(&NEXT, c"bind", -1, |next: Connect| next(fd, address, len)) };
    if result == 0 && tracing().is_some() {
        let error = errno();
        if !stream(fd) {
            match family(address, len) {
                Some(AF_UNIX) => name_event(b'N', socket_name(address, len)),
                Some(AF_INET | AF_INET6) => _ = joined(b'n', fd, Some((address, len))),
                _ => {}
            }
        }
        set_errno(error);
    }
    result
}

/// `listen`: the event `Y` of a socket of the internet. A listener exchanges no data: each socket that it accepts has
/// its own events.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn listen(fd: c_int, backlog: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `listen`, and the caller keeps its contract.
    let result = unsafe { call(&NEXT, c"listen", -1, |next: Listen| next(fd, backlog)) };
    if result == 0 && tracing().is_some() && socket::tracked(descriptor(fd)) {
        push([b"Y", &descriptor(fd).to_le_bytes()]);
    }
    result
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn accept(fd: c_int, address: *mut c_void, len: *mut u32) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `accept`, and the caller keeps its contract.
    let socket = unsafe { call(&NEXT, c"accept", -1, |next: Accept| next(fd, address, len)) };
    accepted(socket);
    socket
}

#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
unsafe extern "C" fn accept4(fd: c_int, address: *mut c_void, len: *mut u32, flags: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `accept4`, and the caller keeps its contract.
    let socket = unsafe { call(&NEXT, c"accept4", -1, |next: Accept4| next(fd, address, len, flags)) };
    accepted(socket);
    socket
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn accept_nocancel(fd: c_int, address: *mut c_void, len: *mut u32) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `accept`, and the caller keeps its contract.
    let socket = unsafe { call(&NEXT, c"accept$NOCANCEL", -1, |next: Accept| next(fd, address, len)) };
    accepted(socket);
    socket
}

/// Records the socket `socket` that an accept gave, or a failed accept: the event `T` of a socket of the internet, the
/// event `M` of the peer of a Unix socket, and else the event `N` of its address.
fn accepted(socket: c_int) {
    if socket < 0 || tracing().is_none() {
        return;
    }
    let error = errno();
    let mut local = [0u8; ADDRESS];
    let len = name_of(socket, getsockname, &mut local);
    let address = local.as_ptr().cast();
    match family(address, len) {
        Some(AF_INET | AF_INET6) if joined(b'T', socket, None) => {}
        Some(AF_UNIX) if peer(socket) => {}
        _ => name_event(b'N', socket_name(address, len)),
    }
    set_errno(error);
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn close(fd: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    socket::closing(descriptor(fd));
    // SAFETY: the type is that of `close`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"close", -1, |next: OneFd| next(fd)) }
}

/// `close$NOCANCEL` of macOS, which std calls for `close` on x86_64.
#[cfg(target_os = "macos")]
unsafe extern "C" fn close_nocancel(fd: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    socket::closing(descriptor(fd));
    // SAFETY: the type is that of `close`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"close$NOCANCEL", -1, |next: OneFd| next(fd)) }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn sendto(
    fd: c_int,
    buffer: *const c_void,
    len: usize,
    flags: c_int,
    address: *const c_void,
    address_len: u32,
) -> isize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    sends(fd, address, address_len);
    // SAFETY: the type is that of `sendto`, and the caller keeps its contract.
    unsafe {
        call(&NEXT, c"sendto", -1, |next: SendTo| {
            next(fd, buffer, len, flags, address, address_len)
        })
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn sendto_nocancel(
    fd: c_int,
    buffer: *const c_void,
    len: usize,
    flags: c_int,
    address: *const c_void,
    address_len: u32,
) -> isize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    sends(fd, address, address_len);
    // SAFETY: the type is that of `sendto`, and the caller keeps its contract.
    unsafe {
        call(&NEXT, c"sendto$NOCANCEL", -1, |next: SendTo| {
            next(fd, buffer, len, flags, address, address_len)
        })
    }
}

/// The start of a `struct msghdr` of each host: the address of a send, and its bytes.
#[repr(C)]
struct Message {
    name: *const c_void,
    len: u32,
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn sendmsg(fd: c_int, message: *const Message, flags: c_int) -> isize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the caller gives a valid message, or null.
    if let Some(message) = unsafe { message.as_ref() } {
        sends(fd, message.name, message.len);
    }
    // SAFETY: the type is that of `sendmsg`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"sendmsg", -1, |next: SendMessage| next(fd, message, flags)) }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn sendmsg_nocancel(fd: c_int, message: *const Message, flags: c_int) -> isize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the caller gives a valid message, or null.
    if let Some(message) = unsafe { message.as_ref() } {
        sends(fd, message.name, message.len);
    }
    // SAFETY: the type is that of `sendmsg`, and the caller keeps its contract.
    unsafe {
        call(&NEXT, c"sendmsg$NOCANCEL", -1, |next: SendMessage| {
            next(fd, message, flags)
        })
    }
}

/// A `struct mmsghdr` of Linux in its 64 bytes: a message, then the rest of its `struct msghdr` and its count of bytes.
#[cfg(target_os = "linux")]
#[repr(C)]
struct Messages {
    message: Message,
    rest: [u64; 6],
}

#[cfg(target_os = "linux")]
const _: () = assert!(size_of::<Messages>() == 64);

/// `sendmmsg` of Linux: a `sendmsg` of each of `count` messages. The kernel takes at most `UIO_MAXIOV` (1024) of them in
/// one call.
#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
unsafe extern "C" fn sendmmsg(fd: c_int, messages: *mut Messages, count: c_uint, flags: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the caller gives `count` messages.
    for Messages { message, .. } in unsafe { each(messages, count) } {
        sends(fd, message.name, message.len);
    }
    // SAFETY: the type is that of `sendmmsg`, and the caller keeps its contract.
    unsafe {
        call(&NEXT, c"sendmmsg", -1, |next: SendMessages| {
            next(fd, messages, count, flags)
        })
    }
}

/// The messages of a `sendmmsg` or a `recvmmsg` that the kernel takes.
///
/// # Safety
///
/// `messages` is null, or it holds `count` messages.
#[cfg(target_os = "linux")]
unsafe fn each<'a>(messages: *const Messages, count: c_uint) -> &'a [Messages] {
    match messages.is_null() {
        true => &[],
        // SAFETY: the caller gives `count` messages.
        false => unsafe { core::slice::from_raw_parts(messages, count.min(1024) as usize) },
    }
}

/// Records a send of the socket `fd` to the address `address` of `len` bytes, before its call: the event `s` of the
/// first send to each peer of the internet, and else the event `N` of the address, unless it is a Unix path under a
/// prefix that the trace leaves out. A send of a connected socket names no address, and its peer has the events of its
/// connect.
fn sends(fd: c_int, address: *const c_void, len: u32) {
    if address.is_null() || len == 0 || tracing().is_none() {
        return;
    }
    match family(address, len) {
        Some(AF_INET | AF_INET6)
            if !socket::fresh(descriptor(fd), false, bytes(address, len)) || joined(b's', fd, Some((address, len))) => {
        }
        Some(AF_UNIX) if unnamed(socket_name(address, len)) => {}
        _ => name_event(b'N', socket_name(address, len)),
    }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn recv(fd: c_int, buffer: *mut c_void, len: usize, flags: c_int) -> isize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `recv`, and the caller keeps its contract.
    let got = unsafe { call(&NEXT, c"recv", -1, |next: Receive| next(fd, buffer, len, flags)) };
    took(fd, got, ptr::null(), 0);
    got
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn recvfrom(
    fd: c_int,
    buffer: *mut c_void,
    len: usize,
    flags: c_int,
    address: *mut c_void,
    address_len: *mut u32,
) -> isize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the caller gives a valid length, or null.
    let written = || unsafe { address_len.as_ref() }.map_or(0, |len| *len);
    let room = written();
    // SAFETY: the type is that of `recvfrom`, and the caller keeps its contract.
    let got = unsafe {
        call(&NEXT, c"recvfrom", -1, |next: ReceiveFrom| {
            next(fd, buffer, len, flags, address, address_len)
        })
    };
    took(fd, got, address, written().min(room));
    got
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn recvmsg(fd: c_int, message: *mut Message, flags: c_int) -> isize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the caller gives a valid message, or null.
    let named = || unsafe { message.as_ref() }.map_or((ptr::null(), 0), |message| (message.name, message.len));
    let (_, room) = named();
    // SAFETY: the type is that of `recvmsg`, and the caller keeps its contract.
    let got = unsafe { call(&NEXT, c"recvmsg", -1, |next: ReceiveMessage| next(fd, message, flags)) };
    let (address, len) = named();
    took(fd, got, address, len.min(room));
    got
}

/// `recvmmsg` of Linux: a `recvmsg` of each message.
#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
unsafe extern "C" fn recvmmsg(
    fd: c_int,
    messages: *mut Messages,
    count: c_uint,
    flags: c_int,
    timeout: *mut c_void,
) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the caller gives `count` messages.
    let room = (unsafe { each(messages, count) }.iter())
        .map(|each| each.message.len)
        .min();
    // SAFETY: the type is that of `recvmmsg`, and the caller keeps its contract.
    let got = unsafe {
        call(&NEXT, c"recvmmsg", -1, |next: ReceiveMessages| {
            next(fd, messages, count, flags, timeout)
        })
    };
    // SAFETY: the kernel filled `got` of the messages.
    for Messages { message, .. } in unsafe { each(messages, c_uint::try_from(got).unwrap_or(0)) } {
        took(fd, 0, message.name, message.len.min(room.unwrap_or(0)));
    }
    got
}

/// Records what a receive of the socket `fd` gave (`got`, negative for a failure), with the address `address` of its
/// sender in `len` bytes: the event `t` of the first datagram of each peer of the internet. A stream socket and a Unix
/// socket give no such address, and they have their other events. A connected datagram socket takes datagrams of its
/// peer only. Another one that asks for no sender is the event `N`. A `read` of a socket has no hook.
fn took(fd: c_int, got: isize, address: *const c_void, len: u32) {
    let from = bytes(address, len);
    let internet = matches!(socket::family(from), Some(AF_INET | AF_INET6));
    if got < 0 || tracing().is_none() || !(internet || from.is_empty()) || !socket::fresh(descriptor(fd), true, from) {
        return;
    }
    let error = errno();
    let mut own = [0u8; ADDRESS];
    let mut has = |call| {
        let len = name_of(fd, call, &mut own) as usize;
        matches!(socket::family(&own[..len]), Some(AF_INET | AF_INET6))
    };
    if match internet {
        true => !joined(b't', fd, Some((address, len))),
        false => !stream(fd) && has(getsockname) && !has(getpeername),
    } {
        name_event(b'N', b"socket");
    }
    set_errno(error);
}

/// Whether the trace leaves out the path `name` of a Unix socket.
fn unnamed(name: &[u8]) -> bool {
    let mut path = Text::new();
    name.first() == Some(&b'/') && path.push(name) && skips(&mut path, true)
}

/// `socket`: the event `I` of a socket of TCP or of UDP ([`socket::transport`]), whose close gets the event `B`
/// ([`socket::track`]). Each other socket that is not of Unix is the event `N`: it can reach past the tree. So is a
/// socket of the internet past the bound of the sockets whose close has an event. A Unix socket reaches another process through the path of a connect,
/// a bind, or a send, or through an accept, so it gets its events there. `socketpair` gets no hook: both of its ends
/// stay in the tree.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `socket`, and the caller keeps its contract.
    let fd = unsafe { call(&NEXT, c"socket", -1, |next: Socket| next(domain, kind, protocol)) };
    if fd >= 0 && tracing().is_some() {
        match u16::try_from(domain) {
            Ok(AF_UNIX) => {}
            Ok(AF_INET | AF_INET6) if socket::transport(kind, protocol) && socket::track(descriptor(fd)) => {
                push([b"I", &descriptor(fd).to_le_bytes()]);
            }
            _ => name_event(b'N', b"socket"),
        }
    }
    fd
}

/// The address that `call` (`getsockname` or `getpeername`) gives for the socket `fd`, into `out`. Gives its bytes, or
/// 0 when the call fails.
fn name_of(
    fd: c_int,
    call: unsafe extern "C" fn(c_int, *mut c_void, *mut u32) -> c_int,
    out: &mut [u8; ADDRESS],
) -> u32 {
    let given = u32::try_from(out.len()).unwrap_or(0);
    let mut len = given;
    // SAFETY: `out` holds `len` bytes, which the call writes.
    match unsafe { call(fd, out.as_mut_ptr().cast(), &raw mut len) } {
        0 => len.min(given),
        _ => 0,
    }
}

/// Writes the event `tag` of the socket `fd` of the internet ([`socket::joined`]), with `remote`, the address of its
/// call and its bytes, or with none the address of the peer.
fn joined(tag: u8, fd: c_int, remote: Option<(*const c_void, u32)>) -> bool {
    let remote = remote.map(|(address, len)| bytes(address, len));
    socket::joined(tag, descriptor(fd), remote, |peer, out| {
        name_of(fd, if peer { getpeername } else { getsockname }, out) as usize
    })
}

/// The bytes of the socket address `address` of `len` bytes, at most [`ADDRESS`]. A null address has none.
fn bytes<'a>(address: *const c_void, len: u32) -> &'a [u8] {
    if address.is_null() {
        return &[];
    }
    // SAFETY: the caller of the hooked call gives `len` bytes at `address`, which stay for the hook.
    unsafe { core::slice::from_raw_parts(address.cast::<u8>(), (len as usize).min(ADDRESS)) }
}

/// Writes the event `M` of the peer of the Unix stream socket `fd`: the ID of the process of the peer and the start time
/// of that process, as the header of its record gives them ([`started`]). Linux gives the process that connected or
/// listened (`SO_PEERCRED`), and macOS the last process that used the socket of the peer (`LOCAL_PEERPID`). Returns
/// `false`, and writes nothing, when the host gives no process.
fn peer(fd: c_int) -> bool {
    #[cfg(target_os = "linux")]
    let (level, option, mut credentials) = (1, 17, [0 as c_int; 3]);
    #[cfg(target_os = "macos")]
    let (level, option, mut credentials) = (0, 2, [0 as c_int; 1]);
    let mut len = u32::try_from(size_of_val(&credentials)).unwrap_or(0);
    // SAFETY: `credentials` holds `len` bytes: a `struct ucred` on Linux, and a `pid_t` on macOS.
    let given = unsafe { getsockopt(fd, level, option, credentials.as_mut_ptr().cast(), &raw mut len) } == 0;
    let process = credentials[0];
    let start = match given && process > 0 {
        true => started(process),
        false => 0,
    };
    if start == 0 {
        return false;
    }
    push([b"M", &process.cast_unsigned().to_le_bytes(), &start.to_le_bytes()]);
    true
}

/// Whether the socket `fd` is a stream socket (`SOCK_STREAM` or `SOCK_SEQPACKET`), which has one peer.
fn stream(fd: c_int) -> bool {
    #[cfg(target_os = "linux")]
    let (level, option) = (1, 3);
    #[cfg(target_os = "macos")]
    let (level, option) = (0xffff, 0x1008);
    let (mut kind, mut len): (c_int, u32) = (0, 4);
    // SAFETY: `kind` holds the `int` that the call writes.
    let given = unsafe { getsockopt(fd, level, option, (&raw mut kind).cast(), &raw mut len) } == 0;
    given && matches!(kind, 1 | 5)
}

/// The family of the socket address `address` of `len` bytes, or `None` for an address with no family. The family
/// comes after the length byte on macOS, and first on Linux.
fn family(address: *const c_void, len: u32) -> Option<u16> {
    socket::family(bytes(address, len))
}

/// A name of the socket address `address` of `len` bytes for `sr why rebuild`: the path of a Unix socket, or else
/// `inet`.
fn socket_name(address: *const c_void, len: u32) -> &'static [u8] {
    if family(address, len) != Some(AF_UNIX) || len < 3 {
        return b"inet";
    }
    // SAFETY: the address holds `len` bytes, and the caller keeps it while this event is recorded.
    let bytes: &'static [u8] = unsafe { core::slice::from_raw_parts(address.cast::<u8>(), len.min(110) as usize) };
    let path = &bytes[2..];
    &path[..path.iter().position(|&byte| byte == 0).unwrap_or(path.len())]
}

/// The descriptor `fd` as a socket of an event (`socket.rs`). A negative descriptor names no socket of the record.
fn descriptor(fd: c_int) -> u64 {
    u64::from(fd.cast_unsigned())
}

/// The time of the monotonic clock of the host (`CLOCK_MONOTONIC`), in nanoseconds, which each process of the host
/// reads alike. 0 when the clock does not read.
pub(crate) fn now() -> u64 {
    let mut time = [0i64; 2];
    // SAFETY: `time` holds a `struct timespec`, which the call writes. A monotonic clock sets no flag.
    match unsafe { clock_gettime(host::MONOTONIC, time.as_mut_ptr().cast()) } {
        0 => (time[0].cast_unsigned())
            .saturating_mul(1_000_000_000)
            .saturating_add(time[1].cast_unsigned()),
        _ => 0,
    }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn getaddrinfo(
    node: *const c_char,
    service: *const c_char,
    hints: *const c_void,
    result: *mut *mut c_void,
) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `getaddrinfo`, and the caller keeps its contract.
    let found = unsafe {
        call(&NEXT, c"getaddrinfo", -1, |next: Getaddrinfo| {
            next(node, service, hints, result)
        })
    };
    let name = match node.is_null() {
        true => b"inet".as_slice(),
        // SAFETY: the node ends with a NUL byte.
        false => unsafe { CStr::from_ptr(node) }.to_bytes(),
    };
    name_event(b'N', name);
    found
}

// The realtime clock and system entropy. A read of the time of day, or a request for entropy
// that the image does not serve, makes a test run not reusable. Each hook sets the flag of its kind in the record, and
// writes no event, so a loop of calls adds no byte to the record. A test run serves each request for entropy from the
// stream of its seed (`entropy.rs`). A request that can fail calls the C library first, so each error and each count
// stays that of the host, and the stream then takes the place of each byte that the host gave.

/// The C library gave the `len` bytes at `buffer` for a request of system entropy. A test run writes the bytes of the
/// stream of its image over them. Else the record marks the request.
fn given(buffer: *mut c_void, len: usize) {
    if len > 0 && !draw(buffer.cast(), len) {
        record::mark(record::ENTROPY);
    }
}

/// Writes the next `len` bytes of the stream of the image at `out`, which the process may write. Returns `false`, and
/// writes nothing, when the image serves no entropy: it has no stream (`entropy::Stream::of`), or the process is not
/// the image. A `clone` child with no fork handler holds a copy of the cursor of its parent, so it would repeat the bytes
/// of its parent. A `vfork` child shares the cursor, so the order of the two processes would decide their bytes.
fn draw(out: *mut u8, len: usize) -> bool {
    let Some(state) = tracing().filter(|state| state.stream.is_some() && own(state)) else {
        return false;
    };
    if len == 0 {
        return true;
    }
    // SAFETY: the caller owns these writable bytes. The C buffer can contain uninitialized storage.
    let out = unsafe { core::slice::from_raw_parts_mut(out.cast(), len) };
    let served = entropy::serve(state.stream.as_ref(), out);
    // The first bytes of the stream make the seed an input of the run, as a read of the variable of its key.
    static DRAWN: AtomicBool = AtomicBool::new(false);
    if served && !DRAWN.swap(true, Relaxed) {
        name_event(b'E', ENTROPY);
    }
    served
}

/// `hash` with the bytes of `text` (FNV-1a).
fn hash(hash: u64, text: &[u8]) -> u64 {
    text.iter().fold(hash ^ 0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    })
}

/// Writes the keys of the hash maps of std into the `len` bytes at `buffer`, for a call that returns to `at`
/// (`entropy.rs`). Returns `false`, and writes nothing, for another count of bytes, in a test run, which serves each
/// request from its stream, and in a process that is not the image.
fn keys(buffer: *mut c_void, len: usize, at: usize) -> bool {
    static REQUESTS: AtomicU64 = AtomicU64::new(1);
    let Some(state) = tracing().filter(|state| len == 16 && state.stream.is_none() && own(state)) else {
        return false;
    };
    let request = if late(at) { 0 } else { REQUESTS.fetch_add(1, Relaxed) };
    let keys = [hash(state.package, state.token.as_bytes()), request];
    // SAFETY: the caller of the request owns these writable bytes, 16 as in the two keys.
    unsafe { ptr::copy_nonoverlapping(keys.as_ptr().cast(), buffer, len) };
    true
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn clock_gettime(clock: c_int, time: *mut c_void) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if !host::steady(clock) {
        record::mark(record::CLOCK);
    }
    // SAFETY: the type is that of `clock_gettime`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"clock_gettime", -1, |next: Clock| next(clock, time)) }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn gettimeofday(time: *mut c_void, zone: *mut c_void) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    record::mark(record::CLOCK);
    // SAFETY: the type is that of `gettimeofday`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"gettimeofday", -1, |next: Daytime| next(time, zone)) }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn time(out: *mut i64) -> i64 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    record::mark(record::CLOCK);
    // SAFETY: the type is that of `time`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"time", -1, |next: Time| next(out)) }
}

/// `timespec_get` of C11. Each base of it but `TIME_MONOTONIC` and the CPU bases can give the time of day, so each call
/// counts, as an unknown clock does.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn timespec_get(time: *mut c_void, base: c_int) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    record::mark(record::CLOCK);
    // SAFETY: the type is that of `timespec_get`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"timespec_get", 0, |next: TimespecGet| next(time, base)) }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn getentropy(buffer: *mut c_void, len: usize) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `getentropy`, and the caller keeps its contract.
    let result = unsafe { call(&NEXT, c"getentropy", -1, |next: Fill| next(buffer, len)) };
    if result == 0 {
        given(buffer, len);
    }
    result
}

/// The next definition of the function `name` of the family of `arc4random`, which has no way to fail, for an image that
/// serves no entropy. A process whose C library has none finds the name only in this library (glibc before 2.36,
/// through `dlsym`), so it ends as the `arc4random` of glibc ends when it gets no entropy. An image that serves entropy
/// takes each value of the family from its stream alone.
fn random<F: Copy>(slot: &AtomicUsize, name: &CStr) -> F {
    record::mark(record::ENTROPY);
    // SAFETY: each caller names a function of the type `F`, and `abort` has no precondition.
    unsafe { next::<F>(slot, name).unwrap_or_else(|| abort()) }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn arc4random() -> u32 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let mut value = [0; 4];
    if draw(value.as_mut_ptr(), 4) {
        return u32::from_le_bytes(value);
    }
    // SAFETY: the function has no precondition.
    unsafe { random::<Random>(&NEXT, c"arc4random")() }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn arc4random_buf(buffer: *mut c_void, len: usize) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if draw(buffer.cast(), len) {
        return;
    }
    // SAFETY: the caller keeps the contract of `arc4random_buf`.
    unsafe { random::<RandomBuffer>(&NEXT, c"arc4random_buf")(buffer, len) }
}

/// `arc4random_uniform`, by the rule of OpenBSD: a value of the stream below `2^32 mod bound` goes, so that each value
/// below `bound` comes as often. Each C library gives 0 for a bound below 2 and takes no entropy.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn arc4random_uniform(bound: u32) -> u32 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if bound < 2 {
        return 0;
    }
    let least = bound.wrapping_neg() % bound;
    let mut value = [0; 4];
    while draw(value.as_mut_ptr(), 4) {
        let value = u32::from_le_bytes(value);
        if value >= least {
            return value % bound;
        }
    }
    // SAFETY: the function takes a plain value.
    unsafe { random::<RandomBelow>(&NEXT, c"arc4random_uniform")(bound) }
}

/// `clock_gettime_nsec_np` of macOS, which takes the clock IDs of `clock_gettime`.
#[cfg(target_os = "macos")]
unsafe extern "C" fn clock_gettime_nsec_np(clock: c_int) -> u64 {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if !host::steady(clock) {
        record::mark(record::CLOCK);
    }
    // SAFETY: the type is that of `clock_gettime_nsec_np`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"clock_gettime_nsec_np", 0, |next: Nanoseconds| next(clock)) }
}

asking!(
    /// `CCRandomGenerateBytes` of CommonCrypto: std takes the seeds of each `HashMap` and each other request for entropy
    /// from it. The crates that make a secret call `getentropy`.
    #[cfg(target_os = "macos")]
    random_hook => random_at, "rdx", "x2"
);

#[cfg(target_os = "macos")]
unsafe extern "C" fn random_at(buffer: *mut c_void, len: usize, at: usize) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if keys(buffer, len, at) {
        return 0;
    }
    // SAFETY: the type is that of `CCRandomGenerateBytes`, and the caller keeps its contract.
    let status = unsafe { call(&NEXT, c"CCRandomGenerateBytes", -1, |next: Fill| next(buffer, len)) };
    // `kCCSuccess`.
    if status == 0 {
        given(buffer, len);
    }
    status
}

/// `CCRandomCopyBytes` of CommonCrypto, which `SecRandomCopyBytes` of Security calls.
#[cfg(target_os = "macos")]
#[expect(non_snake_case, reason = "the name of the C function")]
unsafe extern "C" fn CCRandomCopyBytes(generator: *const c_void, buffer: *mut c_void, len: usize) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `CCRandomCopyBytes`, and the caller keeps its contract.
    let status = unsafe {
        call(&NEXT, c"CCRandomCopyBytes", -1, |next: CopyBytes| {
            next(generator, buffer, len)
        })
    };
    if status == 0 {
        given(buffer, len);
    }
    status
}

/// Marks a request for system entropy when the path `full` names a random device of the kernel, or the UUID that it
/// draws for each read. The boot ID beside that UUID is one value for each boot, so it is no entropy. The trace leaves
/// out `/dev` and `/proc`, so the test comes first.
fn random_device(full: &[u8]) {
    if matches!(full, b"/dev/random" | b"/dev/urandom" | b"/proc/sys/kernel/random/uuid") {
        record::mark(record::ENTROPY);
    }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn execve(path: *const c_char, argv: *const *const c_char, env: *const *const c_char) -> c_int {
    // SAFETY: the caller keeps the contract of `execve`.
    replace(path, argv, env, false, |path, argv, env| unsafe {
        real::execve(path, argv, env)
    })
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn execv(path: *const c_char, argv: *const *const c_char) -> c_int {
    // SAFETY: the caller keeps the contract of `execv`, and the process environment is a terminated vector.
    replace(path, argv, inherited(), false, |path, argv, env| unsafe {
        real::execve(path, argv, env)
    })
}

#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
unsafe extern "C" fn execvp(file: *const c_char, argv: *const *const c_char) -> c_int {
    // SAFETY: the caller keeps the contract of `execvp`, and the process environment is a terminated vector.
    replace(file, argv, inherited(), true, |file, argv, env| unsafe {
        real::execvpe(file, argv, env)
    })
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn execvp(file: *const c_char, argv: *const *const c_char) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the caller supplies a terminated name.
    let name = unsafe { CStr::from_ptr(file) };
    if !name.to_bytes().contains(&b'/') {
        name_event(b'Q', name.to_bytes());
    }
    // macOS calls the interposed `execve` for each candidate and for its shell fallback.
    // That hook prepares the child environment without changing the process environment.
    // SAFETY: the type is that of `execvp`, and the caller keeps its contract.
    unsafe { call(&NEXT, c"execvp", -1, |next: Execv| next(file, argv)) }
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn posix_spawn(
    pid: *mut c_int,
    path: *const c_char,
    actions: *const c_void,
    attributes: *const c_void,
    argv: *const *const c_char,
    env: *const *const c_char,
) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `posix_spawn`, and the caller keeps its contract.
    spawned(path, argv, env, false, |path, argv, env| unsafe {
        call(&NEXT, c"posix_spawn", ENOSYS, |next: Spawn| {
            next(pid, path, actions, attributes, argv, env)
        })
    })
}

#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn posix_spawnp(
    pid: *mut c_int,
    file: *const c_char,
    actions: *const c_void,
    attributes: *const c_void,
    argv: *const *const c_char,
    env: *const *const c_char,
) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `posix_spawnp`, and the caller keeps its contract.
    spawned(file, argv, env, true, |file, argv, env| unsafe {
        call(&NEXT, c"posix_spawnp", ENOSYS, |next: Spawn| {
            next(pid, file, actions, attributes, argv, env)
        })
    })
}

/// Ends the record, then calls the next definition of the exit function `name` through `slot`.
fn exit(slot: &AtomicUsize, name: &CStr, status: c_int) -> ! {
    // SAFETY: `end` has no precondition, each caller names a function of the type `Exit`, and `abort` has none.
    unsafe {
        end();
        match next::<Exit>(slot, name) {
            Some(next) => next(status),
            None => abort(),
        }
    }
}

/// `_exit`, which runs no exit handler: the record ends here.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn _exit(status: c_int) -> ! {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    exit(&NEXT, c"_exit", status)
}

/// `_Exit`, which runs no exit handler either. LLVM tools such as lld end with it.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
#[cfg_attr(target_os = "macos", expect(non_snake_case, reason = "the name of the C function"))]
unsafe extern "C" fn _Exit(status: c_int) -> ! {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    exit(&NEXT, c"_Exit", status)
}

// Libraries. The loader maps each library of `dlopen` through calls that it makes itself, which no hook sees.

/// The next `dlopen`, or null and the library that [`loading`] loaded.
#[repr(C)]
struct Loading {
    next: *const c_void,
    library: *mut c_void,
}

/// Records what `dlopen` loads for `name` with `flags`, before the load. A path names its library. Loader-searched
/// names cause gaps unless the library is already loaded. Includes names without `/` and macOS `@rpath`,
/// `@loader_path`, or `@executable_path` prefixes. On Linux it loads a path itself (`elf::watched`), unless the path
/// names a directory of the caller (`$ORIGIN`).
unsafe extern "C" fn loading(name: *const c_char, flags: c_int) -> Loading {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let jump = |next| Loading {
        next,
        library: ptr::null_mut(),
    };
    // SAFETY: the type is that of `dlopen`.
    let Some(open) = (unsafe { next::<Dlopen>(&NEXT, c"dlopen") }) else {
        return jump(loads_nothing as *const c_void);
    };
    if !name.is_null() && flags & RTLD_NOLOAD == 0 && tracing().is_some() {
        // SAFETY: the name ends with a NUL byte.
        let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
        LOADS.store(true, Relaxed);
        if bytes.contains(&b'/') && !(cfg!(target_os = "macos") && bytes.first() == Some(&b'@')) {
            path_event(b'R', AT_FDCWD, name);
            #[cfg(target_os = "linux")]
            if !bytes.contains(&b'$') {
                return Loading {
                    next: ptr::null(),
                    // SAFETY: the caller keeps the contract of `dlopen`.
                    library: elf::watched(|| unsafe { open(name, flags) }),
                };
            }
        } else {
            // SAFETY: a load with `RTLD_NOLOAD` only finds a library that the process has.
            let found = unsafe { open(name, RTLD_LAZY | RTLD_NOLOAD) };
            if found.is_null() {
                gap();
            } else {
                // SAFETY: the close gives back the count that the load took.
                unsafe { dlclose(found) };
            }
        }
    }
    jump(open as *const c_void)
}

/// The next `dlclose`. Before glibc 2.34 it is in `libdl.so.2`, which only a process that calls `dlopen` needs.
#[cfg(target_os = "linux")]
unsafe fn dlclose(handle: *mut c_void) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: the type is that of `dlclose`, and the caller keeps its contract.
    unsafe {
        call(
            &NEXT,
            c"dlclose",
            -1,
            |next: unsafe extern "C" fn(*mut c_void) -> c_int| next(handle),
        )
    }
}

/// The `dlopen` of a process that has none: it loads nothing.
unsafe extern "C" fn loads_nothing(_: *const c_char, _: c_int) -> *mut c_void {
    ptr::null_mut()
}

// The loader searches the paths of the image that calls `dlopen`, which it finds from the address that the call returns
// to. So each shim records the load with `loading`, then jumps to the next `dlopen`, and keeps that address. For a path,
// the loader takes only a `DT_RPATH` of that image from it, for the libraries that the new one needs. `loading` can load
// a path without it.

#[cfg(target_arch = "x86_64")]
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
#[unsafe(naked)]
unsafe extern "C" fn dlopen() {
    core::arch::naked_asm!(
        "push rdi",
        "push rsi",
        "sub rsp, 8",
        "call {loading}",
        "add rsp, 8",
        "pop rsi",
        "pop rdi",
        "test rax, rax",
        "jz 2f",
        "jmp rax",
        "2:",
        "mov rax, rdx",
        "ret",
        loading = sym loading,
    );
}

#[cfg(target_arch = "aarch64")]
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
#[unsafe(naked)]
unsafe extern "C" fn dlopen() {
    core::arch::naked_asm!(
        "stp x29, x30, [sp, #-32]!",
        "mov x29, sp",
        "stp x0, x1, [sp, #16]",
        "bl {loading}",
        "mov x16, x0",
        "mov x17, x1",
        "ldp x0, x1, [sp, #16]",
        "ldp x29, x30, [sp], #32",
        "cbz x16, 2f",
        "br x16",
        "2:",
        "mov x0, x17",
        "ret",
        loading = sym loading,
    );
}

/// libc starts the shell through private functions. Its child no longer inherits a tracer.
/// Use the same shell, signal dispositions and wait status through the observed spawn boundary.
#[cfg(target_os = "linux")]
mod shell {
    use super::{AtomicU32, AtomicUsize, Shared, UnsafeCell, c_char, c_int, ptr};

    // Storage for the opaque glibc and musl objects on the two supported 64-bit targets.
    // The first word of sigaction is the handler. SIG_IGN is 1 on both targets.
    type Action = [usize; 32];
    type Set = [u64; 16];
    type Attributes = [usize; 64];
    unsafe extern "C" {
        fn sigaction(signal: c_int, action: *const Action, old: *mut Action) -> c_int;
        fn sigprocmask(how: c_int, mask: *const Set, old: *mut Set) -> c_int;
        fn posix_spawnattr_init(attr: *mut Attributes) -> c_int;
        fn posix_spawnattr_setsigmask(attr: *mut Attributes, mask: *const Set) -> c_int;
        fn posix_spawnattr_setsigdefault(attr: *mut Attributes, mask: *const Set) -> c_int;
        fn posix_spawnattr_setflags(attr: *mut Attributes, flags: i16) -> c_int;
        fn posix_spawnattr_destroy(attr: *mut Attributes) -> c_int;
        fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    }

    /// Dispositions belong to the process. Only the last concurrent caller restores them.
    static USERS: AtomicU32 = AtomicU32::new(0);
    static SAVED: Shared<[Action; 2]> = Shared(UnsafeCell::new([[0; 32]; 2]));

    fn dispositions(enter: bool) -> Option<Set> {
        let mut turns = 0;
        let count = loop {
            let n = USERS.swap(u32::MAX, super::Acquire);
            if n != u32::MAX {
                break n;
            }
            if !super::spin(&mut turns) {
                return None;
            }
        };
        let mut reset = [0; 16];
        let mut ignore = [0; 32];
        ignore[0] = 1;
        let mut ok = true;
        // SAFETY: the sentinel excludes concurrent access. SIGINT and SIGQUIT are valid signals.
        let saved = unsafe { &mut *SAVED.0.get() };
        for (signal, action) in [2, 3].into_iter().zip(saved) {
            // SAFETY: each buffer holds a complete sigaction. A null old action discards the previous one.
            unsafe {
                if enter && count == 0 {
                    ok &= sigaction(signal, &raw const ignore, action) == 0;
                } else if !enter && count == 1 {
                    ok &= sigaction(signal, action, ptr::null_mut()) == 0;
                }
            }
            if action[0] != 1 {
                reset[0] |= 1 << (signal - 1);
            }
        }
        USERS.store(if enter { count + 1 } else { count.saturating_sub(1) }, super::Release);
        ok.then_some(reset)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn system(command: *const c_char) -> c_int {
        if command.is_null() || super::tracing().is_none() {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            // SAFETY: a null command asks whether a shell is available.
            return unsafe {
                super::call(
                    &NEXT,
                    c"system",
                    -1,
                    |next: unsafe extern "C" fn(*const c_char) -> c_int| next(command),
                )
            };
        }
        let Some(reset) = dispositions(true) else {
            super::gap();
            super::set_errno(11);
            return -1;
        };
        let mut child = [0; 16];
        child[0] = 1 << 16; // SIGCHLD
        let mut mask = [0; 16];
        let mut attrs = [0; 64];
        let mut status = -1;
        let mut pid = 0;
        let args = [c"sh".as_ptr(), c"-c".as_ptr(), c"--".as_ptr(), command, ptr::null()];
        // SAFETY: the mask and attribute storage outlive spawn. Block SIGCHLD here and give the
        // shell the original mask and dispositions (POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF).
        unsafe {
            if sigprocmask(0, &raw const child, &raw mut mask) == 0 {
                if posix_spawnattr_init(&raw mut attrs) == 0 {
                    if posix_spawnattr_setsigmask(&raw mut attrs, &raw const mask) == 0
                        && posix_spawnattr_setsigdefault(&raw mut attrs, &raw const reset) == 0
                        && posix_spawnattr_setflags(&raw mut attrs, 12) == 0
                    {
                        let error = super::posix_spawn(
                            &raw mut pid,
                            c"/bin/sh".as_ptr(),
                            ptr::null(),
                            (&raw const attrs).cast(),
                            args.as_ptr(),
                            super::environment(),
                        );
                        if error == 0 {
                            for _ in 0..super::TURNS {
                                if waitpid(pid, &raw mut status, 0) == pid || super::errno() != 4 {
                                    break;
                                }
                            }
                        } else {
                            super::set_errno(error);
                            status = 127 << 8;
                        }
                    }
                    if posix_spawnattr_destroy(&raw mut attrs) != 0 {
                        super::gap();
                    }
                }
                if sigprocmask(2, &raw const mask, ptr::null_mut()) != 0 {
                    super::gap();
                }
            }
        }
        if dispositions(false).is_none() {
            super::gap();
        }
        status
    }
}

/// A pipe that libc opens to a private shell gives no record of that shell.
#[cfg_attr(target_os = "linux", unsafe(no_mangle))]
unsafe extern "C" fn popen(command: *const c_char, mode: *const c_char) -> *mut c_void {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    type Open = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void;
    gap();
    // SAFETY: preserve the caller's command and mode for the real popen.
    unsafe { call(&NEXT, c"popen", ptr::null_mut(), |next: Open| next(command, mode)) }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn system(command: *const c_char) -> c_int {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    if !command.is_null() {
        gap();
    }
    // SAFETY: the system shell cannot load a tracer. Preserve the complete native call.
    unsafe {
        call(
            &NEXT,
            c"system",
            -1,
            |next: unsafe extern "C" fn(*const c_char) -> c_int| next(command),
        )
    }
}

/// glibc `execl`, `execlp`, and `execle` take their lists as variadic arguments. They call internal `execve`, which
/// passes this library by. Each hook reads its list, and gives it to the hook of `execv`, `execvp`, or `execve`.
#[cfg(target_os = "linux")]
mod variadic {
    use core::ffi::{VaList, c_char, c_int};
    use core::ptr;

    /// The arguments that fit on the stack, including NULL. A larger list uses the existing scratch mapping.
    const MOST: usize = 1024;
    const E2BIG: c_int = 7;
    const ENOMEM: c_int = 12;

    /// The call that a list goes to.
    enum Kind {
        Execl,
        Execlp,
        Execle,
    }

    /// Calls the hook of `kind` with the program `path` and the list that starts with `first`. `rest` holds the
    /// other arguments, then NULL, then the environment of `execle`.
    ///
    /// # Safety
    ///
    /// As the call of `kind`: NULL ends the list, and `execle` passes its environment after the NULL.
    unsafe fn listed(path: *const c_char, first: *const c_char, mut rest: VaList<'_>, kind: Kind) -> c_int {
        // A second cursor reads a list that the stack does not hold.
        let mut again = rest.clone();
        let mut argv = [ptr::null::<c_char>(); MOST];
        let mut count = 0;
        let mut argument = first;
        while !argument.is_null() {
            if count < MOST {
                argv[count] = argument;
            }
            count += 1;
            // SAFETY: the argument before this one is not NULL, so the list goes on.
            argument = unsafe { rest.next_arg::<*const c_char>() };
        }
        let mut scratch = if count >= MOST {
            let Some(bytes) = count
                .checked_add(1)
                .and_then(|len| len.checked_mul(size_of::<*const c_char>()))
            else {
                super::set_errno(E2BIG);
                return -1;
            };
            let Some(scratch) = super::Scratch::new(bytes) else {
                super::set_errno(ENOMEM);
                return -1;
            };
            Some(scratch)
        } else {
            None
        };
        let argv = match scratch.as_mut() {
            Some(scratch) => {
                let Some(argv) = scratch.pointers(count + 1) else {
                    super::set_errno(ENOMEM);
                    return -1;
                };
                let mut argument = first;
                for index in 0..count {
                    // SAFETY: the mapping holds `count + 1` pointers. The first pass found `count` arguments, then
                    // NULL.
                    unsafe {
                        argv.add(index).write(argument);
                        argument = again.next_arg::<*const c_char>();
                    }
                }
                // SAFETY: the mapping holds `count + 1` pointers.
                unsafe { argv.add(count).write(ptr::null()) };
                argv.cast_const()
            }
            None => argv.as_ptr(),
        };
        // SAFETY: each hook takes the contract of its function, which the caller keeps. The environment of `execle`
        // follows the NULL that ended the first pass.
        unsafe {
            match kind {
                Kind::Execl => super::execv(path, argv),
                Kind::Execlp => super::execvp(path, argv),
                Kind::Execle => super::execve(path, argv, rest.next_arg::<*const *const c_char>()),
            }
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn execl(path: *const c_char, first: *const c_char, rest: ...) -> c_int {
        // SAFETY: the caller keeps the contract of `execl`.
        unsafe { listed(path, first, rest, Kind::Execl) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn execlp(file: *const c_char, first: *const c_char, rest: ...) -> c_int {
        // SAFETY: the caller keeps the contract of `execlp`.
        unsafe { listed(file, first, rest, Kind::Execlp) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn execle(path: *const c_char, first: *const c_char, rest: ...) -> c_int {
        // SAFETY: the caller keeps the contract of `execle`.
        unsafe { listed(path, first, rest, Kind::Execle) }
    }
}

/// glibc-only calls: 64-bit names, `_FORTIFY_SOURCE` opens, `statx`, `eaccess`, `scandirat`, `secure_getenv`, `execvpe`,
/// and `renameat2`.
/// Pre-2.33 `stat` calls take a leading version. Also `syscall`, which reaches the kernel past each other hook.
#[cfg(target_os = "linux")]
mod glibc {
    use core::{
        ffi::{CStr, c_char, c_int, c_long, c_uint, c_void},
        ptr,
        sync::atomic::AtomicUsize,
    };

    use super::{
        AT_FDCWD, AtFlagsMode, Call, ENOSYS, Fopen, FtsOpen, Ftw, GLOB_ABORTED, Getenv, Glob, Message, Messages, Nftw,
        accessed, call, changed, descriptor, descriptor_metadata, fd_stat, fopen_flags, gap, given, globbed, keys,
        made, mode, real::Open, record, recvfrom, recvmmsg, recvmsg, removed, reopened, replace, scanned, served_open,
        set_errno, socket, stat_call, stat_flags, stat_relative, stat_result, tracing,
    };

    /// The calls that change the environment, which can move its array ([`super::elf::moved`]).
    macro_rules! changes {
        ($($name:ident($($argument:ident: $type:ty),*);)+) => {
            $(#[unsafe(no_mangle)]
            unsafe extern "C" fn $name($($argument: $type),*) -> c_int {
                static NEXT: AtomicUsize = AtomicUsize::new(0);
                const NAME: &CStr = match CStr::from_bytes_with_nul(concat!(stringify!($name), "\0").as_bytes()) {
                    Ok(name) => name,
                    Err(_) => panic!(),
                };
                // SAFETY: the type is that of the function, and the caller keeps its contract.
                let result = unsafe {
                    call(&NEXT, NAME, -1, |next: unsafe extern "C" fn($($type),*) -> c_int| next($($argument),*))
                };
                super::elf::moved();
                result
            })+
        };
    }
    changes! {
        setenv(name: *const c_char, value: *const c_char, replace: c_int);
        unsetenv(name: *const c_char);
        putenv(text: *mut c_char);
        clearenv();
    }

    type PathFlags = unsafe extern "C" fn(*const c_char, c_int) -> c_int;
    type AtFlags = unsafe extern "C" fn(c_int, *const c_char, c_int) -> c_int;
    type Statx = unsafe extern "C" fn(c_int, *const c_char, c_int, c_uint, *mut c_void) -> c_int;
    type Versioned = unsafe extern "C" fn(c_int, *const c_char, *mut c_void) -> c_int;
    type VersionedAt = unsafe extern "C" fn(c_int, c_int, *const c_char, *mut c_void, c_int) -> c_int;
    type Syscall = unsafe extern "C" fn(c_long, ...) -> c_long;
    type Getrandom = unsafe extern "C" fn(*mut c_void, usize, c_uint) -> isize;

    /// Repeats the lookup `op` of `path` into `buffer`, which holds each native reply. The kernel takes the call, so
    /// each glibc version gives the `struct stat` of the host and the reply of `statx` with the mask of [`statx`].
    pub(super) fn lookup(op: Call, path: *const c_char, buffer: *mut c_void) -> c_int {
        // No flag, `AT_SYMLINK_NOFOLLOW`, and `STATX_BASIC_STATS | STATX_BTIME`. Each variadic argument is a `long`.
        const FOLLOW: c_long = 0;
        const NOFOLLOW: c_long = 0x100;
        const MASK: c_long = 0xfff;
        let at = c_long::from(AT_FDCWD);
        // SAFETY: the type is that of `syscall`. The path ends with a NUL byte, and the buffer holds either reply.
        let result = unsafe {
            call(&SYSCALL, c"syscall", -1, |next: Syscall| match op {
                Call::Stat => next(kernel::NEWFSTATAT, at, path, buffer, FOLLOW),
                Call::Lstat => next(kernel::NEWFSTATAT, at, path, buffer, NOFOLLOW),
                Call::Statx => next(kernel::STATX, at, path, FOLLOW, MASK, buffer),
                _ => next(kernel::STATX, at, path, NOFOLLOW, MASK, buffer),
            })
        };
        -c_int::from(result != 0)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn open64(path: *const c_char, flags: c_int, rest: ...) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the caller keeps the contract of `open64`.
        let mode = unsafe { mode(flags, rest) };
        served_open(
            AT_FDCWD,
            path,
            flags,
            // SAFETY: the type is that of `open64`, the caller keeps its contract, and a served path ends with
            // a NUL byte.
            |_, path| unsafe { call(&NEXT, c"open64", -1, |next: Open| next(path, flags, mode)) },
        )
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn openat64(dirfd: c_int, path: *const c_char, flags: c_int, rest: ...) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the caller keeps the contract of `openat64`.
        let mode = unsafe { mode(flags, rest) };
        served_open(
            dirfd,
            path,
            flags,
            // SAFETY: the type is that of `openat64`, the caller keeps its contract, and a served path ends
            // with a NUL byte.
            |dirfd, path| unsafe {
                call(&NEXT, c"openat64", -1, |next: AtFlagsMode| {
                    next(dirfd, path, flags, mode)
                })
            },
        )
    }

    fn fortified(slot: &AtomicUsize, name: &CStr, path: *const c_char, flags: c_int) -> c_int {
        served_open(
            AT_FDCWD,
            path,
            flags,
            // SAFETY: each caller names a function of the type `PathFlags`, and keeps its contract. A served
            // path ends with a NUL byte.
            |_, path| unsafe { call(slot, name, -1, |next: PathFlags| next(path, flags)) },
        )
    }

    fn fortified_at(slot: &AtomicUsize, name: &CStr, dirfd: c_int, path: *const c_char, flags: c_int) -> c_int {
        served_open(
            dirfd,
            path,
            flags,
            // SAFETY: each caller names a function of the type `AtFlags`, and keeps its contract. A served path
            // ends with a NUL byte.
            |dirfd, path| unsafe { call(slot, name, -1, |next: AtFlags| next(dirfd, path, flags)) },
        )
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn __open_2(path: *const c_char, flags: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fortified(&NEXT, c"__open_2", path, flags)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn __open64_2(path: *const c_char, flags: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fortified(&NEXT, c"__open64_2", path, flags)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn __openat_2(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fortified_at(&NEXT, c"__openat_2", dirfd, path, flags)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn __openat64_2(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fortified_at(&NEXT, c"__openat64_2", dirfd, path, flags)
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn freopen64(path: *const c_char, mode: *const c_char, stream: *mut c_void) -> *mut c_void {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the caller keeps the contract of `freopen64`.
        unsafe { reopened((&NEXT, c"freopen64"), path, mode, stream) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn fopen64(path: *const c_char, mode: *const c_char) -> *mut c_void {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        served_open(
            AT_FDCWD,
            path,
            fopen_flags(mode),
            // SAFETY: the type is that of `fopen64`, the caller keeps its contract, and a served path ends with
            // a NUL byte.
            |_, path| unsafe { call(&NEXT, c"fopen64", ptr::null_mut(), |next: Fopen| next(path, mode)) },
        )
    }

    /// `access` for the effective user. GNU `test -r` calls the second name.
    #[unsafe(no_mangle)]
    unsafe extern "C" fn eaccess(path: *const c_char, mode: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the type is that of `eaccess`, the caller keeps its contract, and a served path ends with a NUL byte.
        accessed(AT_FDCWD, path, mode, |_, path| unsafe {
            call(&NEXT, c"eaccess", -1, |next: PathFlags| next(path, mode))
        })
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn euidaccess(path: *const c_char, mode: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: as `eaccess`.
        accessed(AT_FDCWD, path, mode, |_, path| unsafe {
            call(&NEXT, c"euidaccess", -1, |next: PathFlags| next(path, mode))
        })
    }

    hooks! {
        /// `scandirat`: as `scandir`, relative to a directory.
        scandirat(
            dirfd: c_int, path: *const c_char, list: *mut c_void, filter: *const c_void, compare: *const c_void
        ) -> 0.. => scanned((dirfd, path));
        /// `renameat2`, which GNU `mv`, `cp`, and `install` call.
        renameat2(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: c_uint) -> 0
            => removed([(from_dir, from), (to_dir, to)]);

        // The 64-bit names of a program with `_FILE_OFFSET_BITS=64`.
        scandir64(path: *const c_char, list: *mut c_void, filter: *const c_void, compare: *const c_void) -> 0..
            => scanned((AT_FDCWD, path));
        scandirat64(
            dirfd: c_int, path: *const c_char, list: *mut c_void, filter: *const c_void, compare: *const c_void
        ) -> 0.. => scanned((dirfd, path));
        creat64(path: *const c_char, mode: c_uint) -> 0.. => changed((true, AT_FDCWD, path));
        truncate64(path: *const c_char, len: i64) -> 0 => changed((true, AT_FDCWD, path));
        mkstemp64(template: *mut c_char) -> 0.. => made((b'W', template));
        mkostemp64(template: *mut c_char, flags: c_int) -> 0.. => made((b'W', template));
        mkstemps64(template: *mut c_char, suffix: c_int) -> 0.. => made((b'W', template));
        mkostemps64(template: *mut c_char, suffix: c_int, flags: c_int) -> 0.. => made((b'W', template));
    }

    asking!(
        #[unsafe(no_mangle)]
        fstat64 => fstat64_at, "rdx", "x2"
    );

    unsafe extern "C" fn fstat64_at(fd: c_int, buffer: *mut c_void, at: usize) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fd_stat(&NEXT, c"fstat64", fd, (buffer, at))
    }

    /// Calls the versioned `fstat` function `name` through `slot`, which returns to `at`, and records what it found.
    fn fd_versioned(
        (slot, name): (&AtomicUsize, &CStr),
        (version, fd): (c_int, c_int),
        (buffer, at): (*mut c_void, usize),
    ) -> c_int {
        // SAFETY: both callers supply the glibc versioned fstat ABI.
        let result = unsafe {
            call(
                slot,
                name,
                -1,
                |next: unsafe extern "C" fn(c_int, c_int, *mut c_void) -> c_int| next(version, fd, buffer),
            )
        };
        let op = (version == i32::from(cfg!(target_arch = "x86_64"))).then_some(Call::Stat);
        descriptor_metadata(fd, op, (buffer, at), result)
    }

    asking!(
        #[unsafe(no_mangle)]
        __fxstat => fxstat_at, "rcx", "x3"
    );

    unsafe extern "C" fn fxstat_at(version: c_int, fd: c_int, buffer: *mut c_void, at: usize) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fd_versioned((&NEXT, c"__fxstat"), (version, fd), (buffer, at))
    }

    asking!(
        #[unsafe(no_mangle)]
        __fxstat64 => fxstat64_at, "rcx", "x3"
    );

    unsafe extern "C" fn fxstat64_at(version: c_int, fd: c_int, buffer: *mut c_void, at: usize) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fd_versioned((&NEXT, c"__fxstat64"), (version, fd), (buffer, at))
    }

    asking!(
        #[unsafe(no_mangle)]
        stat64 => stat64_at, "rdx", "x2"
    );

    unsafe extern "C" fn stat64_at(path: *const c_char, buffer: *mut c_void, at: usize) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        stat_call(&NEXT, c"stat64", Call::Stat, path, (buffer, at))
    }

    asking!(
        #[unsafe(no_mangle)]
        lstat64 => lstat64_at, "rdx", "x2"
    );

    unsafe extern "C" fn lstat64_at(path: *const c_char, buffer: *mut c_void, at: usize) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        stat_call(&NEXT, c"lstat64", Call::Lstat, path, (buffer, at))
    }

    asking!(
        #[unsafe(no_mangle)]
        fstatat64 => fstatat64_at, "r8", "x4"
    );

    unsafe extern "C" fn fstatat64_at(
        dirfd: c_int,
        path: *const c_char,
        buffer: *mut c_void,
        flags: c_int,
        at: usize,
    ) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        stat_relative((&NEXT, c"fstatat64"), (dirfd, path), (buffer, at), flags)
    }

    /// Makes the `statx` call `query` of `path` at `dirfd` with `flags` and `mask` into `buffer`, which returns to `at`,
    /// and records what it found. `query` gets the directory and the path of the call.
    fn statx_result(
        (dirfd, path): (c_int, *const c_char),
        (flags, mask): (c_int, c_uint),
        (buffer, at): (*mut c_void, usize),
        query: impl Fn(c_int, *const c_char) -> c_int,
    ) -> c_int {
        let op = match (mask, stat_flags(flags)) {
            (0xfff, Some(Call::Stat)) => Some(Call::Statx),
            (0xfff, Some(Call::Lstat)) => Some(Call::Lstatx),
            _ => None,
        };
        let calls = (op, (mask == 0xfff).then_some(Call::Statx));
        stat_result((dirfd, path), calls, (buffer, at), query)
    }

    asking!(
        #[unsafe(no_mangle)]
        statx => statx_at, "r9", "x5"
    );

    unsafe extern "C" fn statx_at(
        dirfd: c_int,
        path: *const c_char,
        flags: c_int,
        mask: c_uint,
        buffer: *mut c_void,
        at: usize,
    ) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the type is that of `statx`, the caller keeps its contract, and a served path ends with a NUL byte.
        statx_result((dirfd, path), (flags, mask), (buffer, at), |fd, path| unsafe {
            call(&NEXT, c"statx", -1, |next: Statx| next(fd, path, flags, mask, buffer))
        })
    }

    /// Calls the versioned `stat` function `name` through `slot`, which returns to `at`, and records what it found.
    fn versioned(
        (slot, name): (&AtomicUsize, &CStr),
        (version, path): (c_int, *const c_char),
        (buffer, at): (*mut c_void, usize),
    ) -> c_int {
        let op = if name.to_bytes().starts_with(b"__lx") {
            Call::Lstat
        } else {
            Call::Stat
        };
        let op = (version == i32::from(cfg!(target_arch = "x86_64"))).then_some(op);
        // SAFETY: each caller names a function of the type `Versioned`, and keeps its contract. A served path ends with a
        // NUL byte.
        stat_result((AT_FDCWD, path), (op, None), (buffer, at), |_, path| unsafe {
            call(slot, name, -1, |next: Versioned| next(version, path, buffer))
        })
    }

    asking!(
        #[unsafe(no_mangle)]
        __xstat => xstat_at, "rcx", "x3"
    );

    unsafe extern "C" fn xstat_at(version: c_int, path: *const c_char, buffer: *mut c_void, at: usize) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        versioned((&NEXT, c"__xstat"), (version, path), (buffer, at))
    }

    asking!(
        #[unsafe(no_mangle)]
        __xstat64 => xstat64_at, "rcx", "x3"
    );

    unsafe extern "C" fn xstat64_at(version: c_int, path: *const c_char, buffer: *mut c_void, at: usize) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        versioned((&NEXT, c"__xstat64"), (version, path), (buffer, at))
    }

    asking!(
        #[unsafe(no_mangle)]
        __lxstat => lxstat_at, "rcx", "x3"
    );

    unsafe extern "C" fn lxstat_at(version: c_int, path: *const c_char, buffer: *mut c_void, at: usize) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        versioned((&NEXT, c"__lxstat"), (version, path), (buffer, at))
    }

    asking!(
        #[unsafe(no_mangle)]
        __lxstat64 => lxstat64_at, "rcx", "x3"
    );

    unsafe extern "C" fn lxstat64_at(version: c_int, path: *const c_char, buffer: *mut c_void, at: usize) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        versioned((&NEXT, c"__lxstat64"), (version, path), (buffer, at))
    }

    /// Calls the versioned `fstatat` function `name` through `slot`, which returns to `at`, and records what it found.
    fn versioned_at(
        (slot, name): (&AtomicUsize, &CStr),
        (version, dirfd, path): (c_int, c_int, *const c_char),
        (buffer, flags, at): (*mut c_void, c_int, usize),
    ) -> c_int {
        let abi = version == i32::from(cfg!(target_arch = "x86_64"));
        let calls = (abi.then(|| stat_flags(flags)).flatten(), abi.then_some(Call::Stat));
        // SAFETY: each caller names a function of the type `VersionedAt`, and keeps its contract. A served path ends
        // with a NUL byte.
        stat_result((dirfd, path), calls, (buffer, at), |fd, path| unsafe {
            call(slot, name, -1, |next: VersionedAt| {
                next(version, fd, path, buffer, flags)
            })
        })
    }

    asking!(
        #[unsafe(no_mangle)]
        __fxstatat => fxstatat_at, "r9", "x5"
    );

    unsafe extern "C" fn fxstatat_at(
        version: c_int,
        dirfd: c_int,
        path: *const c_char,
        buffer: *mut c_void,
        flags: c_int,
        at: usize,
    ) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        versioned_at((&NEXT, c"__fxstatat"), (version, dirfd, path), (buffer, flags, at))
    }

    asking!(
        #[unsafe(no_mangle)]
        __fxstatat64 => fxstatat64_at, "r9", "x5"
    );

    unsafe extern "C" fn fxstatat64_at(
        version: c_int,
        dirfd: c_int,
        path: *const c_char,
        buffer: *mut c_void,
        flags: c_int,
        at: usize,
    ) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        versioned_at((&NEXT, c"__fxstatat64"), (version, dirfd, path), (buffer, flags, at))
    }

    asking!(
        #[unsafe(no_mangle)]
        secure_getenv => secure_getenv_at, "rsi", "x1"
    );

    unsafe extern "C" fn secure_getenv_at(name: *const c_char, at: usize) -> *mut c_char {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the type is that of `secure_getenv`, and the caller keeps its contract.
        let value = unsafe { call(&NEXT, c"secure_getenv", ptr::null_mut(), |next: Getenv| next(name)) };
        super::read_variable(name, at, !value.is_null());
        value
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn execvpe(file: *const c_char, argv: *const *const c_char, env: *const *const c_char) -> c_int {
        // SAFETY: the caller keeps the contract of `execvpe`.
        replace(file, argv, env, true, |file, argv, env| unsafe {
            super::real::execvpe(file, argv, env)
        })
    }

    // The 64-bit names of `glob` and of the walks of a tree.

    #[unsafe(no_mangle)]
    unsafe extern "C" fn glob64(
        pattern: *const c_char,
        flags: c_int,
        error: *const c_void,
        found: *mut c_void,
    ) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        globbed(pattern, flags);
        // SAFETY: the type is that of `glob64`, and the caller keeps its contract.
        unsafe {
            call(&NEXT, c"glob64", GLOB_ABORTED, |next: Glob| {
                next(pattern, flags, error, found)
            })
        }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn nftw64(dir: *const c_char, each: *const c_void, open: c_int, flags: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        gap();
        // SAFETY: the type is that of `nftw64`, and the caller keeps its contract.
        unsafe { call(&NEXT, c"nftw64", -1, |next: Nftw| next(dir, each, open, flags)) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn ftw64(dir: *const c_char, each: *const c_void, open: c_int) -> c_int {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        gap();
        // SAFETY: the type is that of `ftw64`, and the caller keeps its contract.
        unsafe { call(&NEXT, c"ftw64", -1, |next: Ftw| next(dir, each, open)) }
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn fts64_open(
        roots: *const *const c_char,
        options: c_int,
        compare: *const c_void,
    ) -> *mut c_void {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        gap();
        // SAFETY: the type is that of `fts64_open`, and the caller keeps its contract.
        unsafe {
            call(&NEXT, c"fts64_open", ptr::null_mut(), |next: FtsOpen| {
                next(roots, options, compare)
            })
        }
    }

    asking!(
        /// `getrandom` of glibc 2.25: std takes the seeds of each `HashMap` and each other request for entropy from it.
        /// Only the first asks for bytes that need no secret (`GRND_INSECURE`).
        #[unsafe(no_mangle)]
        getrandom => getrandom_at, "rcx", "x3"
    );

    unsafe extern "C" fn getrandom_at(buffer: *mut c_void, len: usize, flags: c_uint, at: usize) -> isize {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        const GRND_INSECURE: c_uint = 4;
        if flags == GRND_INSECURE && keys(buffer, len, at) {
            return 16;
        }
        // SAFETY: the type is that of `getrandom`, and the caller keeps its contract.
        let got = unsafe { call(&NEXT, c"getrandom", -1, |next: Getrandom| next(buffer, len, flags)) };
        if let Ok(got) = usize::try_from(got) {
            given(buffer, got);
        }
        got
    }

    /// The numbers of the calls of the kernel that [`syscall`] records.
    #[cfg(target_arch = "x86_64")]
    mod kernel {
        use core::ffi::c_long;

        pub(super) const FUTEX: c_long = 202;
        pub(super) const CLOSE: c_long = 3;
        pub(super) const RECVFROM: c_long = 45;
        pub(super) const RECVMSG: c_long = 47;
        pub(super) const RECVMMSG: c_long = 299;
        pub(super) const OPEN: c_long = 2;
        pub(super) const OPENAT: c_long = 257;
        pub(super) const RENAMEAT2: c_long = 316;
        pub(super) const NEWFSTATAT: c_long = 262;
        pub(super) const STATX: c_long = 332;
        pub(super) const CLOCK_GETTIME: c_long = 228;
        pub(super) const GETRANDOM: c_long = 318;
        pub(super) const IO_URING_SETUP: c_long = 425;
        /// `gettimeofday` and `time`, which read the time of day with no clock ID.
        pub(super) const DAYTIME: [c_long; 2] = [96, 201];

        /// Whether syscall `number` accesses paths, lists directories, gives or changes the working directory, or starts
        /// programs. Includes `open`, `stat`, `lstat`, `access`, `execve`, `getdents`, `getcwd`, `chdir`, `fchdir`,
        /// `rename`, `mkdir`, `rmdir`, `creat`, `link`, `unlink`, `symlink`, and `readlink`. Also includes `mknod`, `chroot`,
        /// `getdents64`, `openat`, `mkdirat`, `mknodat`, `newfstatat`, `unlinkat`, `renameat`, `linkat`, `symlinkat`,
        /// `readlinkat`, and `faccessat`. Also includes `name_to_handle_at`, `open_by_handle_at`, `renameat2`,
        /// `execveat`, `statx`, `openat2`, and `faccessat2`. Also includes the calls of sockets, which each have their
        /// events in the C library: `socket`, `connect`, `accept`, `sendto`, `sendmsg`, `bind`, `listen`, `accept4`,
        /// and `sendmmsg`. Also includes the calls for extended attributes, from `setxattr` to `fremovexattr` and from
        /// `setxattrat` to `removexattrat`. Also includes `io_uring_setup`: a ring makes each of these calls with no
        /// hook.
        pub(super) const fn traced(number: c_long) -> bool {
            matches!(
                number,
                2 | 4..=6 | 21 | 41..=44 | 46 | 49 | 50 | 59 | 78..=89 | 133 | 161 | 188..=199 | 217 | 257..=259
                    | 262..=267 | 269 | 288 | 303 | 304 | 307 | 316 | 322 | 332 | 425 | 437 | 439 | 463..=466
            )
        }
    }

    /// The numbers of the calls of the kernel that [`syscall`] records.
    #[cfg(target_arch = "aarch64")]
    mod kernel {
        use core::ffi::c_long;

        pub(super) const FUTEX: c_long = 98;
        pub(super) const CLOSE: c_long = 57;
        pub(super) const RECVFROM: c_long = 207;
        pub(super) const RECVMSG: c_long = 212;
        pub(super) const RECVMMSG: c_long = 243;
        pub(super) const OPENAT: c_long = 56;
        pub(super) const RENAMEAT2: c_long = 276;
        pub(super) const NEWFSTATAT: c_long = 79;
        pub(super) const STATX: c_long = 291;
        pub(super) const CLOCK_GETTIME: c_long = 113;
        pub(super) const GETRANDOM: c_long = 278;
        pub(super) const IO_URING_SETUP: c_long = 425;
        /// `gettimeofday`, which reads the time of day with no clock ID.
        pub(super) const DAYTIME: [c_long; 1] = [169];

        /// Whether syscall `number` accesses paths, lists directories, gives or changes the working directory, or starts
        /// programs. Includes `getcwd`, `mknodat`, `mkdirat`, `unlinkat`, `symlinkat`, `linkat`, `renameat`, `faccessat`,
        /// `chdir`, `fchdir`, `chroot`, `openat`, `getdents64`, `readlinkat`, and `newfstatat`. Also includes `execve`,
        /// `name_to_handle_at`, `open_by_handle_at`, `renameat2`, `execveat`, `statx`, `openat2`, and `faccessat2`.
        /// Also includes the calls of sockets, which each have their events in the C library: `socket`, `bind`,
        /// `listen`, `accept`, `connect`, `sendto`, `sendmsg`, `accept4`, and `sendmmsg`. Also includes the calls for
        /// extended attributes, from `setxattr` to `fremovexattr` and from `setxattrat` to `removexattrat`. Also
        /// includes `io_uring_setup`: a ring makes each of these calls with no hook.
        pub(super) const fn traced(number: c_long) -> bool {
            matches!(
                number,
                5..=17 | 33..=38 | 48..=51 | 56 | 61 | 78..=80 | 198 | 200..=203 | 206 | 211 | 221 | 242 | 264 | 265
                    | 269 | 276 | 281 | 291 | 425 | 437 | 439 | 463..=466
            )
        }
    }

    /// The next `syscall`, once [`called`] looked it up.
    static SYSCALL: AtomicUsize = AtomicUsize::new(0);

    // `syscall` calls the kernel with a number and at most six arguments. A program calls it for a call that glibc
    // has no function for, or to pass glibc by. Locks use `futex`. Each shim compares once and forwards `futex`
    // directly to the next `syscall`. A `statx` and a `newfstatat` go to their own hook with the arguments of the call,
    // then the address that the call returns to, all in registers. Other calls go through `called`.

    #[cfg(target_arch = "x86_64")]
    #[unsafe(no_mangle)]
    #[unsafe(naked)]
    unsafe extern "C" fn syscall() {
        core::arch::naked_asm!(
            "cmp rdi, {futex}",
            "jne 2f",
            "mov rax, [rip + {next}]",
            "test rax, rax",
            "jz {called}",
            "jmp rax",
            "2:",
            "cmp rdi, {statx}",
            "jne 3f",
            "mov rdi, rsi",
            "mov rsi, rdx",
            "mov rdx, rcx",
            "mov rcx, r8",
            "mov r8, r9",
            "mov r9, [rsp]",
            "jmp {statx_at}",
            "3:",
            "cmp rdi, {fstatat}",
            "jne {called}",
            "mov rdi, rsi",
            "mov rsi, rdx",
            "mov rdx, rcx",
            "mov rcx, r8",
            "mov r8, [rsp]",
            "jmp {fstatat_at}",
            futex = const kernel::FUTEX,
            statx = const kernel::STATX,
            fstatat = const kernel::NEWFSTATAT,
            next = sym SYSCALL,
            called = sym called,
            statx_at = sym raw_statx,
            fstatat_at = sym raw_fstatat,
        );
    }

    #[cfg(target_arch = "aarch64")]
    #[unsafe(no_mangle)]
    #[unsafe(naked)]
    unsafe extern "C" fn syscall() {
        core::arch::naked_asm!(
            "cmp x0, #{futex}",
            "b.ne 2f",
            "adrp x16, {next}",
            "ldr x16, [x16, :lo12:{next}]",
            "cbz x16, 4f",
            "br x16",
            "2:",
            "cmp x0, #{statx}",
            "b.ne 3f",
            "mov x0, x1",
            "mov x1, x2",
            "mov x2, x3",
            "mov x3, x4",
            "mov x4, x5",
            "mov x5, x30",
            "b {statx_at}",
            "3:",
            "cmp x0, #{fstatat}",
            "b.ne 4f",
            "mov x0, x1",
            "mov x1, x2",
            "mov x2, x3",
            "mov x3, x4",
            "mov x4, x30",
            "b {fstatat_at}",
            "4:",
            "b {called}",
            futex = const kernel::FUTEX,
            statx = const kernel::STATX,
            fstatat = const kernel::NEWFSTATAT,
            next = sym SYSCALL,
            called = sym called,
            statx_at = sym raw_statx,
            fstatat_at = sym raw_fstatat,
        );
    }

    /// A `statx` through [`syscall`], which returns to `at`. It records what it found, as through `statx` of the C
    /// library ([`statx_result`]): subrosa repeats each such lookup of a trace so, and std calls it so before glibc
    /// 2.28.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the kernel takes an `int` argument from the low 32 bits of its register"
    )]
    unsafe extern "C" fn raw_statx(
        dirfd: c_long,
        path: c_long,
        flags: c_long,
        mask: c_long,
        buffer: c_long,
        at: usize,
    ) -> c_long {
        let query = |dirfd: c_int, path: *const c_char| {
            // SAFETY: the type is that of `syscall`, and the caller keeps its contract.
            let result = unsafe {
                call(&SYSCALL, c"syscall", -1, |next: Syscall| {
                    next(
                        kernel::STATX,
                        c_long::from(dirfd),
                        path as c_long,
                        flags,
                        mask,
                        buffer,
                        0,
                    )
                })
            };
            result as c_int
        };
        let mask = (mask as c_int).cast_unsigned();
        let found = (dirfd as c_int, path as *const c_char);
        c_long::from(statx_result(
            found,
            (flags as c_int, mask),
            (buffer as *mut c_void, at),
            query,
        ))
    }

    /// A `newfstatat` through [`syscall`], which returns to `at`. It records what it found, as through `fstatat`, whose
    /// `struct stat` it fills.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the kernel takes an `int` argument from the low 32 bits of its register"
    )]
    unsafe extern "C" fn raw_fstatat(dirfd: c_long, path: c_long, buffer: c_long, flags: c_long, at: usize) -> c_long {
        let query = |dirfd: c_int, path: *const c_char| {
            // SAFETY: the type is that of `syscall`, and the caller keeps its contract.
            let result = unsafe {
                call(&SYSCALL, c"syscall", -1, |next: Syscall| {
                    next(
                        kernel::NEWFSTATAT,
                        c_long::from(dirfd),
                        path as c_long,
                        buffer,
                        flags,
                        0,
                        0,
                    )
                })
            };
            result as c_int
        };
        let calls = (stat_flags(flags as c_int), Some(Call::Stat));
        let found = (dirfd as c_int, path as *const c_char);
        c_long::from(stat_result(found, calls, (buffer as *mut c_void, at), query))
    }

    /// Calls the next `syscall` with the number `number` and the arguments `a` to `f`, and records the call. C declares
    /// `syscall` variadic. Linux passes each variadic argument as it passes a fixed one. jemalloc in rustc opens its
    /// settings through it. An open records what it opened, and `renameat2` each path that it wrote, as `renameat` does
    /// (subrosa calls it so, for glibc 2.17 has no `renameat2`). A read of the time of day, and `getrandom` (crate
    /// `getrandom` 0.2 calls it so), set their flags. A close of a socket has its event, as through `close`. A `statx`
    /// and a `newfstatat` have their own hooks ([`raw_statx`], [`raw_fstatat`]). An image of an action gets no ring
    /// ([`ringless`]). Each other call that [`kernel::traced`] holds is a gap.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the kernel takes an `int` argument from the low 32 bits of its register"
    )]
    unsafe extern "C" fn called(
        number: c_long,
        a: c_long,
        b: c_long,
        c: c_long,
        d: c_long,
        e: c_long,
        f: c_long,
    ) -> c_long {
        // SAFETY: the type is that of `syscall`, and the caller keeps its contract.
        let syscall = |a: c_long, b: c_long| unsafe {
            call(&SYSCALL, c"syscall", -1, |next: Syscall| next(number, a, b, c, d, e, f))
        };
        let forward = || syscall(a, b);
        match number {
            kernel::OPENAT => served_open(a as c_int, b as *const c_char, c as c_int, |dirfd, path| {
                syscall(c_long::from(dirfd), path as c_long)
            }),
            kernel::RENAMEAT2 => removed(
                [(a as c_int, b as *const c_char), (c as c_int, d as *const c_char)],
                |&result| result == 0,
                forward,
            ),
            #[cfg(target_arch = "x86_64")]
            kernel::OPEN => served_open(AT_FDCWD, a as *const c_char, b as c_int, |_, path| {
                syscall(path as c_long, b)
            }),
            kernel::CLOSE => {
                socket::closing(descriptor(a as c_int));
                forward()
            }
            // The UDP crate of quinn calls `recvmmsg` so.
            // SAFETY: the arguments are those of the call, and the caller keeps its contract.
            kernel::RECVFROM => unsafe {
                recvfrom(
                    a as c_int,
                    b as *mut c_void,
                    c.cast_unsigned() as usize,
                    d as c_int,
                    e as *mut c_void,
                    f as *mut u32,
                ) as c_long
            },
            // SAFETY: as above.
            kernel::RECVMSG => unsafe { recvmsg(a as c_int, b as *mut Message, c as c_int) as c_long },
            // SAFETY: as above.
            kernel::RECVMMSG => c_long::from(unsafe {
                recvmmsg(
                    a as c_int,
                    b as *mut Messages,
                    c.cast_unsigned() as c_uint,
                    d as c_int,
                    e as *mut c_void,
                )
            }),
            kernel::CLOCK_GETTIME => {
                if !super::host::steady(a as c_int) {
                    record::mark(record::CLOCK);
                }
                forward()
            }
            number if kernel::DAYTIME.contains(&number) => {
                record::mark(record::CLOCK);
                forward()
            }
            kernel::GETRANDOM => {
                let got = forward();
                if let Ok(got) = usize::try_from(got) {
                    given(a as *mut c_void, got);
                }
                got
            }
            kernel::IO_URING_SETUP if ringless() => {
                set_errno(ENOSYS);
                -1
            }
            // The gap is in the record before the call, so a kill inside the call leaves it there.
            number if kernel::traced(number) => {
                gap();
                forward()
            }
            _ => forward(),
        }
    }

    /// Whether the image gets the answer of a kernel with no `io_uring` when it asks for a ring: `ENOSYS`, as in a
    /// container whose rule refuses the call. A ring makes each call of a file with no hook, so the record of an image
    /// with a ring misses an event, and its action runs in each build. With no ring, a program makes
    /// each such call through the C library, and the record holds it. This holds for each image of an action. An
    /// image of a test run, which has the key of its entropy, keeps the ring of its host: a test can test the ring.
    fn ringless() -> bool {
        tracing().is_some_and(|state| state.entropy.as_bytes().is_empty())
    }
}

/// The table of dyld: each function of the C library, and the function of this library that takes its place.
#[cfg(target_os = "macos")]
mod interpose {
    use core::ffi::{CStr, c_void};

    #[repr(C)]
    struct Pair {
        new: *const c_void,
        old: *const c_void,
    }

    // SAFETY: the table holds addresses of functions, which never change.
    unsafe impl Sync for Pair {}

    /// Defines the table. An entry gives a hook, and the symbol of its original when the hook has another name. dyld needs
    /// only the address of an original, so no entry gives its type.
    macro_rules! table {
        ($($hook:ident $(= $symbol:literal)?),+ $(,)?) => {
            unsafe extern "C" {
                $($(#[link_name = $symbol])? static $hook: c_void;)+
            }

            /// The names of each entry: its hook, then its symbol.
            const NAMES: [&[&str]; [$(stringify!($hook)),+].len()] = [$(&[stringify!($hook) $(, $symbol)?]),+];

            #[used]
            #[unsafe(link_section = "__DATA,__interpose")]
            static TABLE: [Pair; NAMES.len()] =
                [$(Pair { new: super::$hook as *const c_void, old: &raw const $hook }),+];
        };
    }

    table! {
        open, openat, fopen, freopen, creat, stat, fstat, lstat, fstatat, access, faccessat, readlink, readlinkat,
        realpath = "realpath$DARWIN_EXTSN", opendir, scandir, fdopendir, glob, nftw, ftw, fts_open, dlopen,
        mkdir, mkdirat, mkfifo, mknod, unlink, unlinkat, rmdir, rename, renameat, renamex_np, renameatx_np, symlink,
        symlinkat, link, linkat, clonefile, clonefileat, fclonefileat, truncate, chown, lchown, fchownat, chmod, fchmodat,
        utime, utimes, lutimes, utimensat, setattrlist,
        getxattr, fgetxattr, listxattr, flistxattr, setxattr, fsetxattr, removexattr, fremovexattr,
        mkstemp, mkostemp, mkstemps, mkostemps, mkdtemp,
        getenv, environ_hook = "_NSGetEnviron", executable_hook = "_NSGetExecutablePath", getcwd, chdir, fchdir,
        fcntl_hook = "fcntl",
        execve, execv, execvp, posix_spawn, posix_spawnp, posix_spawn_file_actions_addchdir_np, system, popen, _exit,
        _Exit,
        clock_gettime, clock_gettime_nsec_np, gettimeofday, time, timespec_get,
        getentropy, arc4random, arc4random_buf, arc4random_uniform, random_hook = "CCRandomGenerateBytes",
        CCRandomCopyBytes,
        getaddrinfo, socket, bind, listen, connect, accept, close, sendto, sendmsg, recv, recvfrom, recvmsg,
        connect_nocancel = "connect$NOCANCEL", accept_nocancel = "accept$NOCANCEL",
        close_nocancel = "close$NOCANCEL", sendto_nocancel = "sendto$NOCANCEL",
        sendmsg_nocancel = "sendmsg$NOCANCEL",
    }

    /// The function of the C library that the table names `name`, or 0. dyld binds the table of this library to the C
    /// library itself.
    pub(crate) fn original(name: &CStr) -> usize {
        let named = |names: &&[&str]| names.last().is_some_and(|known| known.as_bytes() == name.to_bytes());
        NAMES
            .iter()
            .position(named)
            .map_or(0, |index| TABLE[index].old as usize)
    }
}
