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
