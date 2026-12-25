//! Host adapters. Runtime dependencies stay inside this module.

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod dylib;
pub(crate) mod entropy;
pub mod fs;
pub(crate) mod host;
pub(crate) mod map;
pub mod net;
pub mod process;
pub(crate) mod program;
pub mod rt;
pub(crate) mod secret;
pub mod tracer;

/// Keep the heaps of a short command small. Without this, glibc gives each thread a huge page and keeps the memory of
/// the large blocks that a thread returned. The command calls it before it starts a thread. The programs that it starts
/// get no huge page either. A host that refuses keeps its defaults, which cost only memory.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn small_heaps() {
    // SAFETY: both calls take numbers and change settings of a process that has one thread.
    #[expect(unsafe_code, reason = "sets the limits of the allocator")]
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 << 10);
        libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0);
    }
}

/// An ANSI-aware terminal pipe has no console mode. A native console interprets escapes only in virtual terminal mode.
#[cfg(windows)]
pub(crate) fn terminal_escapes(stream: &impl std::os::windows::io::AsRawHandle) -> bool {
    use windows_sys::Win32::System::Console::{
        ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
    };
    let mut mode = 0;
    let required = ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
    // SAFETY: the stream owns a live handle and mode is writable.
    #[expect(unsafe_code, reason = "reads the mode of a terminal output handle")]
    let console = unsafe { GetConsoleMode(stream.as_raw_handle(), &raw mut mode) };
    console == 0 || mode & required == required
}

#[cfg(test)]
#[cfg(target_os = "linux")]
pub(crate) mod tests;
