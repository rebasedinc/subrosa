// A build script that makes each call of the C library that a line `<call> <path>` of the file `calls` names. An open
// reads the file, and a scan lists the directory. A question for the access finds the `Cargo.toml` that subrosa
// generates, and no file at its own path at first.
use std::{
    ffi::{CString, c_char, c_int, c_void},
    fs, ptr,
};

unsafe extern "C" {
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut c_void;
    fn freopen(path: *const c_char, mode: *const c_char, stream: *mut c_void) -> *mut c_void;
    fn scandir(path: *const c_char, list: *mut *mut c_void, filter: *const c_void, compare: *const c_void) -> c_int;
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn freopen64(path: *const c_char, mode: *const c_char, stream: *mut c_void) -> *mut c_void;
    fn scandir64(path: *const c_char, list: *mut *mut c_void, filter: *const c_void, compare: *const c_void) -> c_int;
    fn scandirat(
        dirfd: c_int,
        path: *const c_char,
        list: *mut *mut c_void,
        filter: *const c_void,
        compare: *const c_void,
    ) -> c_int;
    fn scandirat64(
        dirfd: c_int,
        path: *const c_char,
        list: *mut *mut c_void,
        filter: *const c_void,
        compare: *const c_void,
    ) -> c_int;
    fn eaccess(path: *const c_char, mode: c_int) -> c_int;
    fn euidaccess(path: *const c_char, mode: c_int) -> c_int;
}

fn main() {
    for line in fs::read_to_string("calls").unwrap().lines() {
        let (call, path) = line.split_once(' ').unwrap();
        let path = CString::new(path).unwrap();
        let (path, read, mut list) = (path.as_ptr(), c"r".as_ptr(), ptr::null_mut());
        let (list, none) = (&raw mut list, ptr::null());
        // Each path and each mode ends with a NUL byte, and `list` takes the list of a scan. -100 is `AT_FDCWD`.
        let done = unsafe {
            let stream = || fopen(c"/dev/null".as_ptr(), read);
            match call {
                "freopen" => !freopen(path, read, stream()).is_null(),
                "scandir" => scandir(path, list, none, none) >= 0,
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                "freopen64" => !freopen64(path, read, stream()).is_null(),
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                "scandir64" => scandir64(path, list, none, none) >= 0,
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                "scandirat" => scandirat(-100, path, list, none, none) >= 0,
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                "scandirat64" => scandirat64(-100, path, list, none, none) >= 0,
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                "eaccess" => eaccess(c"Cargo.toml".as_ptr(), 0) == 0 && eaccess(path, 0) <= 0,
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                "euidaccess" => euidaccess(c"Cargo.toml".as_ptr(), 0) == 0 && euidaccess(path, 0) <= 0,
                _ => panic!("{call}"),
            }
        };
        assert!(done, "{call}: {}", std::io::Error::last_os_error());
    }
}
