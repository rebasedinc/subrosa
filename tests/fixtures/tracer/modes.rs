// A build script that creates one file below `out/` through each open of the C library that takes a mode, with the
// mode 0o600, which no usual umask changes. `std::fs` calls `open` on macOS and `open64` on Linux with glibc.
use std::{
    ffi::{c_char, c_int, c_uint},
    fs,
    os::unix::fs::OpenOptionsExt,
};

#[cfg(target_os = "linux")]
const AT_FDCWD: c_int = -100;
#[cfg(target_os = "macos")]
const AT_FDCWD: c_int = -2;
#[cfg(target_os = "linux")]
const O_CREAT: c_int = 0o100;
#[cfg(target_os = "macos")]
const O_CREAT: c_int = 0x200;
const O_WRONLY: c_int = 1;
const MODE: c_uint = 0o600;

unsafe extern "C" {
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn openat(dirfd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn openat64(dirfd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
}

fn main() {
    fs::create_dir("out").unwrap();
    fs::OpenOptions::new().write(true).create_new(true).mode(MODE).open("out/std").unwrap();
    let flags = O_CREAT | O_WRONLY;
    // Each path ends with a NUL byte, and each open passes the mode that its flags take. The test reads each file.
    unsafe {
        open(c"out/open".as_ptr(), flags, MODE);
        openat(AT_FDCWD, c"out/openat".as_ptr(), flags, MODE);
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        openat64(AT_FDCWD, c"out/openat64".as_ptr(), flags, MODE);
    }
}
