//! The entropy of the host. Each `fill` gives `false` when the host refuses it, and then the bytes have no use.

#[cfg(target_os = "linux")]
use std::io;

#[cfg(target_os = "linux")]
pub(crate) fn fill(output: &mut [u8]) -> bool {
    let mut filled = 0;
    while let Some(rest) = output.get_mut(filled..).filter(|rest| !rest.is_empty()) {
        // The kernel must apply the calling thread's policy to each request.
        // SAFETY: `rest` is valid for writes of its length.
        #[expect(unsafe_code, reason = "a foreign call")]
        let written = unsafe { libc::syscall(libc::SYS_getrandom, rest.as_mut_ptr(), rest.len(), 0u32) };
        match usize::try_from(written) {
            Ok(written) => filled += written,
            Err(_) if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    true
}

#[cfg(target_os = "macos")]
pub(crate) fn fill(output: &mut [u8]) -> bool {
    // `getentropy` fills at most 256 bytes in each call.
    output.chunks_mut(256).all(|chunk| {
        // SAFETY: `chunk` is valid for writes of its length, at most 256.
        #[expect(unsafe_code, reason = "a foreign call")]
        let result = unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) };
        result == 0
    })
}

#[cfg(windows)]
pub(crate) fn fill(output: &mut [u8]) -> bool {
    #[link(name = "bcryptprimitives", kind = "raw-dylib")]
    #[expect(unsafe_code, reason = "a function of a system library")]
    unsafe extern "system" {
        fn ProcessPrng(data: *mut u8, length: usize) -> i32;
    }
    // SAFETY: `output` is valid for writes of its length. `ProcessPrng` always succeeds.
    #[expect(unsafe_code, reason = "a foreign call")]
    let result = unsafe { ProcessPrng(output.as_mut_ptr(), output.len()) };
    result != 0
}
