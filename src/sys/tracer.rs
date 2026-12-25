//! The tracer that traces this process, when the run of an outer subrosa started it: the entry point `sr_observe` of
//! that tracer (`tracer/src/record.rs`). Windows loads the tracer in subrosa itself (`process::trace_self`).

use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};

/// The variable that loads the tracer library into each process.
pub(crate) const PRELOAD: &str = if cfg!(windows) {
    "SUBROSA_TRACE_DLL"
} else if cfg!(target_os = "macos") {
    "DYLD_INSERT_LIBRARIES"
} else {
    "LD_PRELOAD"
};

/// The C type of `sr_observe`: the version of observation, the prefix and its bytes, the events and their bytes, and the
/// flags. It gives 0 when it took the events.
type Observe = unsafe extern "C" fn(u64, *const u8, u64, *const u8, u64, u32) -> u32;

fn entry() -> Option<Observe> {
    static ENTRY: OnceLock<Option<Observe>> = OnceLock::new();
    *ENTRY.get_or_init(|| {
        let address = found(c"sr_observe")?;
        // SAFETY: the tracer exports `sr_observe` with the C type `Observe`.
        #[expect(unsafe_code, reason = "the entry point of the tracer")]
        Some(unsafe { std::mem::transmute::<*mut std::ffi::c_void, Observe>(address) })
    })
}

/// Tells the tracer of this process, when one traces it, that this process is subrosa (`sr_own` of the tracer): its
/// realtime clock and its system entropy keep no result of the run of that tracer. Call it first, before a read of the
/// clock.
pub fn own() {
    let Some(address) = found(c"sr_own") else {
        return;
    };
    // SAFETY: the tracer exports `sr_own` with this C type.
    #[expect(unsafe_code, reason = "the entry point of the tracer")]
    let own = unsafe { std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn(u64) -> u32>(address) };
    // A tracer of another version keeps each flag of this process, so its run keeps no result, as with no call. So the
    // answer needs no action.
    // SAFETY: the function takes a number, and has no other precondition.
    #[expect(unsafe_code, reason = "the entry point of the tracer")]
    let _ = unsafe { own(crate::format::trace::OBSERVATION) };
}

pub(crate) fn traced() -> bool {
    entry().is_some()
}

/// Gives the tracer of this process the events `events` of the run whose records have the prefix `prefix`, of the
/// version of observation `version`, with the flags `flags`. Nothing when no tracer traces this process.
pub(crate) fn observe(version: u64, prefix: &[u8], events: &[u8], flags: u32) {
    let Some(observe) = entry() else {
        return;
    };
    let len = |bytes: &[u8]| u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    // A tracer that does not take the events, such as one of another version, leaves the gap of the run in the record
    // of this process: the outer run then keeps no result, as it keeps none of a run that it cannot see. So the answer
    // needs no action.
    // SAFETY: each pointer points to the bytes of its length, which stay live through the call.
    #[expect(unsafe_code, reason = "the entry point of the tracer")]
    let _ = unsafe {
        observe(
            version,
            prefix.as_ptr(),
            len(prefix),
            events.as_ptr(),
            len(events),
            flags,
        )
    };
}

/// A new name of a trace for a process that this subrosa detaches, when a tracer traces this subrosa: the process
/// starts under it, with no library in [`PRELOAD`], so the tracer does not enter it. `None` when no tracer traces this
/// process.
pub(crate) fn leaving() -> Option<String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    traced().then(|| {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        format!("detached-{}-{number}", crate::sys::fs::operation_id())
    })
}

/// Tells the tracer of this process that the process that started under the trace `name` ([`leaving`]) gives no event:
/// it is no part of the run of that tracer.
pub(crate) fn left(name: &str) {
    observe(crate::format::trace::OBSERVATION, name.as_bytes(), &[], 0);
}

#[cfg(unix)]
type Handoff = unsafe extern "C" fn(u64, *const u8, usize) -> u32;

/// End this image's trace before detaching or supervising another tree.
#[cfg(unix)]
pub(crate) struct Leave(Option<Handoff>);

#[cfg(unix)]
impl Leave {
    /// Resolve the entry point before a fork. Another thread can hold the loader lock at the fork.
    pub(crate) fn find() -> Self {
        Self(found(c"sr_handoff").map(|address| {
            // SAFETY: the tracer exports `sr_handoff` with this C type.
            #[expect(unsafe_code, reason = "the entry point of the tracer")]
            unsafe {
                std::mem::transmute::<*mut std::ffi::c_void, Handoff>(address)
            }
        }))
    }

    /// A supervisor requires a report from the new observer. A detached service has no such obligation.
    ///
    /// # Safety
    ///
    /// Only one thread can run in this process.
    #[expect(unsafe_code, reason = "the entry point of the tracer")]
    pub(crate) unsafe fn leave(&self, prefix: Option<&[u8]>) {
        if let Some(leave) = self.0 {
            let (data, len) = prefix.map_or((std::ptr::null(), 0), |s| (s.as_ptr(), s.len()));
            // A version mismatch leaves the outer record incomplete and prevents reuse.
            // SAFETY: the prefix stays live for the call. The caller guarantees exclusive access.
            let _ = unsafe { leave(crate::format::trace::OBSERVATION, data, len) };
        }
    }
}

/// The address of the function `name` in a library that this process loaded: the preloaded tracer.
#[cfg(unix)]
fn found(name: &std::ffi::CStr) -> Option<*mut std::ffi::c_void> {
    // SAFETY: the name is a C string, and `RTLD_DEFAULT` searches each loaded library.
    #[expect(unsafe_code, reason = "a foreign call")]
    let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!address.is_null()).then_some(address)
}

/// The loaded Windows observer always has the same file name (`exec::trace::file`).
#[cfg(windows)]
fn found(name: &std::ffi::CStr) -> Option<*mut std::ffi::c_void> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

    // SAFETY: the file name ends with NUL. A loaded module stays loaded, because no code of subrosa frees it.
    #[expect(unsafe_code, reason = "a Windows call")]
    let module = unsafe { GetModuleHandleA(c"sr_tracer.dll".as_ptr().cast()) };
    if module.is_null() {
        return None;
    }
    // SAFETY: the module is loaded, and the name ends with NUL.
    #[expect(unsafe_code, reason = "a Windows call")]
    let address = unsafe { GetProcAddress(module, name.as_ptr().cast()) }?;
    Some(address as *mut std::ffi::c_void)
}

/// Keep an outer observer out of a Windows launch which applies its own containment or observation.
/// Only the thread inside CreateProcess delegates. Ordinary application environments carry no marker.
#[cfg(windows)]
pub(super) fn delegated<T>(prefix: Option<&[u8]>, launch: impl FnOnce() -> T) -> T {
    let Some((prefix, address)) = prefix.zip(found(c"sr_delegate")) else {
        return launch();
    };
    type Delegate = unsafe extern "C" fn(u64, *const u8, usize);
    // SAFETY: the tracer exports this ABI. The prefix stays live during the call.
    #[expect(unsafe_code, reason = "the entry point of the Windows tracer")]
    unsafe {
        let delegate = std::mem::transmute::<*mut std::ffi::c_void, Delegate>(address);
        delegate(crate::format::trace::OBSERVATION, prefix.as_ptr(), prefix.len());
        let result = launch();
        delegate(crate::format::trace::OBSERVATION, std::ptr::null(), 0);
        result
    }
}
