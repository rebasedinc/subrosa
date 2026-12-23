// A build script that writes one path below `out/` through the call of the C library that the file `mode` names. A
// call that makes a path from another path takes a file of the temporary directory of the run, which is in the store.
// A call that changes a path takes the file `out/<mode>` that the test made. A template call takes `out/<mode>.XXXXXX`,
// with the suffix `.rs` for the `s` forms.
use std::{
    ffi::{CString, c_char, c_int, c_void},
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
const S_IFIFO: u32 = 0o010_000;

unsafe extern "C" {
    fn symlinkat(target: *const c_char, dirfd: c_int, path: *const c_char) -> c_int;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut c_void;
    fn freopen(path: *const c_char, mode: *const c_char, stream: *mut c_void) -> *mut c_void;
    fn mkfifo(path: *const c_char, mode: u32) -> c_int;
    fn mknod(path: *const c_char, mode: u32, device: u64) -> c_int;
    fn truncate(path: *const c_char, len: i64) -> c_int;
    fn mkostemp(template: *mut c_char, flags: c_int) -> c_int;
    fn mkstemps(template: *mut c_char, suffix: c_int) -> c_int;
    fn mkostemps(template: *mut c_char, suffix: c_int, flags: c_int) -> c_int;
    fn remove(path: *const c_char) -> c_int;
    fn chown(path: *const c_char, user: u32, group: u32) -> c_int;
    fn lchown(path: *const c_char, user: u32, group: u32) -> c_int;
    fn fchownat(dirfd: c_int, path: *const c_char, user: u32, group: u32, flags: c_int) -> c_int;
    fn utime(path: *const c_char, times: *const u8) -> c_int;
    fn utimes(path: *const c_char, times: *const u8) -> c_int;
    fn lutimes(path: *const c_char, times: *const u8) -> c_int;
    fn utimensat(dirfd: c_int, path: *const c_char, times: *const u8, flags: c_int) -> c_int;
    fn fchmodat(dirfd: c_int, path: *const c_char, mode: u32, flags: c_int) -> c_int;
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn mkfifoat(dirfd: c_int, path: *const c_char, mode: u32) -> c_int;
    fn mknodat(dirfd: c_int, path: *const c_char, mode: u32, device: u64) -> c_int;
    fn futimesat(dirfd: c_int, path: *const c_char, times: *const u8) -> c_int;
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
unsafe extern "C" {
    fn creat64(path: *const c_char, mode: u32) -> c_int;
    fn mkstemps64(template: *mut c_char, suffix: c_int) -> c_int;
    fn mkostemps64(template: *mut c_char, suffix: c_int, flags: c_int) -> c_int;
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
            "freopen" => {
                let stream = fopen(c"/dev/null".as_ptr(), c"r".as_ptr());
                c_int::from(!freopen(to, c"w".as_ptr(), stream).is_null()) - 1
            }
            "mkfifo" => mkfifo(to, 0o600),
            "mknod" => mknod(to, S_IFIFO | 0o600, 0),
            #[cfg(target_os = "linux")]
            "mkfifoat" => mkfifoat(AT_FDCWD, to, 0o600),
            #[cfg(target_os = "linux")]
            "mknodat" => mknodat(AT_FDCWD, to, S_IFIFO | 0o600, 0),
            #[cfg(target_os = "linux")]
            "futimesat" => futimesat(AT_FDCWD, to, ptr::null()),
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            "creat64" => creat64(to, 0o600),
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            "mkstemps64" => mkstemps64(template(".rs"), 3),
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            "mkostemps64" => mkostemps64(template(".rs"), 3, O_CLOEXEC),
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
            // The user and the group stay as they are.
            "chown" => chown(to, u32::MAX, u32::MAX),
            "lchown" => lchown(to, u32::MAX, u32::MAX),
            "fchownat" => fchownat(AT_FDCWD, to, u32::MAX, u32::MAX, 0),
            "utime" => utime(to, ptr::null()),
            "utimes" => utimes(to, ptr::null()),
            "lutimes" => lutimes(to, ptr::null()),
            "utimensat" => utimensat(AT_FDCWD, to, ptr::null(), 0),
            "set_times" => fs::set_times(&out, fs::FileTimes::new().set_modified(SystemTime::now())).map_or(-1, |()| 0),
            _ => panic!("{mode}"),
        }
    };
    assert!(result >= 0, "{mode}: {}", std::io::Error::last_os_error());
}
