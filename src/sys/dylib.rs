//! Host libraries that `dlopen` loads on first use, so an unneeded library never loads.

use std::ffi::{CStr, c_void};

pub(crate) fn open(path: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: `path` is a C string, and a library of the system runs no initializer that subrosa must order.
    #[expect(unsafe_code, reason = "a foreign call")]
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(format!("cannot open {}", path.to_string_lossy()));
    }
    Ok(handle)
}

pub(crate) fn symbol(handle: *mut c_void, name: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: `handle` is open, and `name` is a C string.
    #[expect(unsafe_code, reason = "a foreign call")]
    let address = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if address.is_null() {
        return Err(format!("no symbol {}", name.to_string_lossy()));
    }
    Ok(address)
}

/// The function `name` of an open library, as the C type `F`.
///
/// # Safety
///
/// `F` is a function pointer of the C type of `name`.
#[expect(unsafe_code, reason = "a function of a system library")]
pub(crate) unsafe fn function<F: Copy>(handle: *mut c_void, name: &CStr) -> Result<F, String> {
    let address = symbol(handle, name)?;
    // SAFETY: the caller states that `F` is the function pointer type of `name`, the size of an address.
    Ok(unsafe { std::mem::transmute_copy(&address) })
}

/// A `CFTypeRef`.
#[cfg(target_os = "macos")]
pub(crate) type Ref = *const c_void;

/// `kCFStringEncodingUTF8`.
#[cfg(target_os = "macos")]
pub(crate) const UTF8: u32 = 0x0800_0100;

/// The functions of CoreFoundation that more than one owner calls.
#[cfg(target_os = "macos")]
pub(crate) struct Foundation {
    /// The open framework, for the functions that one owner alone calls.
    pub(crate) library: *mut c_void,
    pub(crate) array_create: unsafe extern "C" fn(Ref, *const Ref, isize, Ref) -> Ref,
    pub(crate) string_create: unsafe extern "C" fn(Ref, *const u8, isize, u32, u8) -> Ref,
    pub(crate) release: unsafe extern "C" fn(Ref),
    /// `kCFTypeArrayCallBacks`.
    pub(crate) array_callbacks: Ref,
}

// SAFETY: the functions of CoreFoundation take calls from each thread. `library` is a handle that is never closed, and
// `array_callbacks` names a constant that nothing writes.
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "the functions and constants of a system framework")]
unsafe impl Send for Foundation {}

// SAFETY: as for `Send`.
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "the functions and constants of a system framework")]
unsafe impl Sync for Foundation {}

#[cfg(target_os = "macos")]
impl Foundation {
    pub(crate) fn open() -> Result<Self, String> {
        let foundation = open(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")?;
        // SAFETY: each field type is the C type of the function of that name.
        #[expect(unsafe_code, reason = "the functions of a system framework")]
        unsafe {
            Ok(Self {
                library: foundation,
                array_create: function(foundation, c"CFArrayCreate")?,
                string_create: function(foundation, c"CFStringCreateWithBytes")?,
                release: function(foundation, c"CFRelease")?,
                array_callbacks: symbol(foundation, c"kCFTypeArrayCallBacks")?.cast_const(),
            })
        }
    }

    /// Owns `at`, a reference that a create function returned.
    pub(crate) fn own(&self, at: Ref) -> Option<Owned<'_>> {
        (!at.is_null()).then_some(Owned { at, foundation: self })
    }
}

#[cfg(target_os = "macos")]
pub(crate) struct Owned<'a> {
    pub(crate) at: Ref,
    foundation: &'a Foundation,
}

#[cfg(target_os = "macos")]
impl Drop for Owned<'_> {
    fn drop(&mut self) {
        // SAFETY: `at` is a reference that a create function of CoreFoundation, or of a framework on it, returned, and
        // this value owns it.
        #[expect(unsafe_code, reason = "a foreign call")]
        unsafe {
            (self.foundation.release)(self.at);
        }
    }
}

#[cfg(test)]
mod tests;
