// A build script that writes one path below `out/` through the call of the C library that the file `mode` names. A
// call that makes a path from another path takes a file of the temporary directory of the run, which is in the store.
// A call that changes a path takes the file `out/<mode>` that the test made. A template call takes `out/<mode>.XXXXXX`,
// with the suffix `.rs` for the `s` forms.
use std::{
    ffi::{CString, c_char, c_int},
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::Path,
    ptr,
    time::SystemTime,
};

#[cfg(target_os = "linux")]
const AT_FDCWD: c_int = -100;
#[cfg(target_os = "macos")]
const AT_FDCWD: c_int = -2;
#[cfg(target_os = "linux")]
const O_CLOEXEC: c_int = 0o2_000_000;
#[cfg(target_os = "macos")]
const O_CLOEXEC: c_int = 0x0100_0000;

unsafe extern "C" {
    fn symlinkat(target: *const c_char, dirfd: c_int, path: *const c_char) -> c_int;
    fn truncate(path: *const c_char, len: i64) -> c_int;
    fn mkostemp(template: *mut c_char, flags: c_int) -> c_int;
    fn mkstemps(template: *mut c_char, suffix: c_int) -> c_int;
    fn mkostemps(template: *mut c_char, suffix: c_int, flags: c_int) -> c_int;
    fn remove(path: *const c_char) -> c_int;
    fn utimes(path: *const c_char, times: *const u8) -> c_int;
    fn utimensat(dirfd: c_int, path: *const c_char, times: *const u8, flags: c_int) -> c_int;
    fn fchmodat(dirfd: c_int, path: *const c_char, mode: u32, flags: c_int) -> c_int;
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn renameat2(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: u32) -> c_int;
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn renamex_np(from: *const c_char, to: *const c_char, flags: u32) -> c_int;
    fn renameatx_np(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: u32) -> c_int;
    fn clonefile(from: *const c_char, to: *const c_char, flags: u32) -> c_int;
    fn clonefileat(from_dir: c_int, from: *const c_char, to_dir: c_int, to: *const c_char, flags: u32) -> c_int;
}

fn main() {
    let mode = fs::read_to_string("mode").unwrap();
    let source = std::env::temp_dir().join("source");
    fs::write(&source, "source").unwrap();
    let out = Path::new("out").join(&mode);
    let text = |path: &Path| CString::new(path.as_os_str().as_bytes()).unwrap();
    let (from, to) = (text(&source), text(&out));
    let (from, to) = (from.as_ptr(), to.as_ptr());
    let template = |suffix: &str| text(&out.with_extension(format!("XXXXXX{suffix}"))).into_raw();
    // Each pointer names a path that ends with a NUL byte, and each template ends with `XXXXXX` and its suffix.
    let result = unsafe {
        match mode.as_str() {
            "linkat" => fs::hard_link(&source, &out).map_or(-1, |()| 0),
            "symlinkat" => symlinkat(from, AT_FDCWD, to),
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            "renameat2" => renameat2(AT_FDCWD, from, AT_FDCWD, to, 0),
            #[cfg(target_os = "macos")]
            "renamex_np" => renamex_np(from, to, 0),
            #[cfg(target_os = "macos")]
            "renameatx_np" => renameatx_np(AT_FDCWD, from, AT_FDCWD, to, 0),
            #[cfg(target_os = "macos")]
            "clonefile" => clonefile(from, to, 0),
            #[cfg(target_os = "macos")]
            "clonefileat" => clonefileat(AT_FDCWD, from, AT_FDCWD, to, 0),
            "truncate" => truncate(to, 0),
            "mkostemp" => mkostemp(template(""), O_CLOEXEC),
            "mkstemps" => mkstemps(template(".rs"), 3),
            "mkostemps" => mkostemps(template(".rs"), 3, O_CLOEXEC),
            "remove" => remove(to),
            "chmod" => fs::set_permissions(&out, fs::Permissions::from_mode(0o600)).map_or(-1, |()| 0),
            "fchmodat" => fchmodat(AT_FDCWD, to, 0o600, 0),
            "utimes" => utimes(to, ptr::null()),
            "utimensat" => utimensat(AT_FDCWD, to, ptr::null(), 0),
            "set_times" => fs::set_times(&out, fs::FileTimes::new().set_modified(SystemTime::now())).map_or(-1, |()| 0),
            _ => panic!("{mode}"),
        }
    };
    assert!(result >= 0, "{mode}: {}", std::io::Error::last_os_error());
}
