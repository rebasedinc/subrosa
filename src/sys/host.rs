//! Facts of the OS of the host for a problem report (`sr report`). Each one is `None` when the host does not give it.

/// The version of the OS: the product version on macOS, the kernel release on Linux, and the build on Windows.
#[cfg(target_os = "macos")]
pub(crate) fn os_version() -> Option<String> {
    let mut bytes = [0u8; 64];
    let mut size = bytes.len();
    // SAFETY: the name ends with NUL. The call writes at most `size` bytes and updates `size`.
    #[expect(unsafe_code, reason = "a foreign call")]
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            bytes.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0).then(|| text(bytes.get(..size)?)).flatten()
}

/// The version of the OS: the product version on macOS, the kernel release on Linux, and the build on Windows.
#[cfg(target_os = "linux")]
pub(crate) fn os_version() -> Option<String> {
    // SAFETY: utsname holds only byte arrays, so all zeros is a valid value.
    #[expect(unsafe_code, reason = "a zeroed foreign record")]
    let mut name: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: uname writes one record into the supplied storage.
    #[expect(unsafe_code, reason = "a foreign call")]
    let status = unsafe { libc::uname(&raw mut name) };
    let release = name.release.map(|byte| byte.to_ne_bytes()[0]);
    (status == 0).then(|| text(&release)).flatten()
}

/// The version of the OS: the product version on macOS, the kernel release on Linux, and the build on Windows.
#[cfg(windows)]
pub(crate) fn os_version() -> Option<String> {
    use windows_sys::{Wdk::System::SystemServices::RtlGetVersion, Win32::System::SystemInformation::OSVERSIONINFOW};
    // SAFETY: OSVERSIONINFOW holds only integers and a UTF-16 array, so all zeros is a valid value.
    #[expect(unsafe_code, reason = "a zeroed foreign record")]
    let mut info: OSVERSIONINFOW = unsafe { std::mem::zeroed() };
    info.dwOSVersionInfoSize = u32::try_from(size_of::<OSVERSIONINFOW>()).ok()?;
    // SAFETY: the record states its size, and the call writes only inside it. RtlGetVersion reports the true version,
    // which GetVersionExW hides from a program with no manifest.
    #[expect(unsafe_code, reason = "a foreign call")]
    let status = unsafe { RtlGetVersion(&raw mut info) };
    (status == 0).then(|| format!("{}.{}.{}", info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber))
}

/// The version of glibc that this process runs with.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn glibc() -> Option<String> {
    // SAFETY: glibc gives a static string that ends with NUL.
    #[expect(unsafe_code, reason = "a foreign call")]
    let version = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) };
    text(version.to_bytes())
}

/// `bytes` up to its first NUL, when it is UTF-8.
#[cfg(unix)]
fn text(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
    String::from_utf8(bytes.get(..end)?.to_vec()).ok()
}
