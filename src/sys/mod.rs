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

/// Keep the heaps of a command small. Without this, glibc keeps the memory of the large blocks that a thread returned.
/// A `server` lives long, and each heap keeps a huge page and what its threads returned, so two heaps serve all threads.
/// This costs `sr fmt` 13% of its time. So a short command has a heap for each thread, without the huge page of glibc.
/// The programs that it starts get no huge page either. The command calls this before it starts a thread. A host that
/// refuses keeps its defaults, which cost only memory.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn small_heaps(server: bool) {
    // SAFETY: the calls take numbers and change settings of a process that has one thread.
    #[expect(unsafe_code, reason = "sets the limits of the allocator")]
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 128 << 10);
        if server {
            libc::mallopt(libc::M_ARENA_MAX, 2);
        } else {
            libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0);
        }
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
