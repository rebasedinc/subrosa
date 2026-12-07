//! Holds a new TCP socket before its caller can set descriptor flags.

use std::{
    ffi::c_int,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use std::ffi::{c_char, c_void};

unsafe extern "C" {
    #[cfg(target_os = "linux")]
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

#[cfg(target_os = "linux")]
#[unsafe(no_mangle)]
unsafe extern "C" fn socket(family: c_int, kind: c_int, protocol: c_int) -> c_int {
    type Socket = unsafe extern "C" fn(c_int, c_int, c_int) -> c_int;
    // SAFETY: RTLD_NEXT returns the next socket symbol, with this signature.
    let next: Socket = unsafe { std::mem::transmute(dlsym((-1_isize) as *mut c_void, c"socket".as_ptr())) };
    // SAFETY: this hook forwards the caller's arguments without change.
    let fd = unsafe { next(family, kind, protocol) };
    hold(fd, family);
    fd
}

fn hold(fd: c_int, family: c_int) {
    let Some(control) = std::env::var_os("SUBROSA_SOCKET_CONTROL").map(PathBuf::from) else {
        return;
    };
    static HELD: AtomicBool = AtomicBool::new(false);
    if fd >= 0 && matches!(family, 2 | 10) && control.join("armed").exists() && !HELD.swap(true, Ordering::SeqCst) {
        #[cfg(target_os = "linux")]
        let target = std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
        #[cfg(target_os = "linux")]
        std::fs::write(control.join("ready"), target.as_os_str().as_encoded_bytes()).unwrap();
        #[cfg(target_os = "macos")]
        std::fs::write(control.join("ready"), bound(fd)).unwrap();
        let start = Instant::now();
        while !control.join("release").exists() {
            assert!(start.elapsed() < Duration::from_secs(20), "socket was not released");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn socket(family: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn bind(fd: c_int, address: *const u8, len: u32) -> c_int;
    fn getsockname(fd: c_int, address: *mut u8, len: *mut u32) -> c_int;
}

#[cfg(target_os = "macos")]
fn bound(fd: c_int) -> String {
    // Darwin sockaddr_in: length, AF_INET, port, loopback address, and padding.
    let mut address = [16, 2, 0, 0, 127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut len = 16;
    // SAFETY: both calls receive the complete sockaddr_in buffer and its length.
    unsafe {
        assert_eq!(bind(fd, address.as_ptr(), len), 0);
        assert_eq!(getsockname(fd, address.as_mut_ptr(), &raw mut len), 0);
    }
    format!("{fd} {}", u16::from_be_bytes([address[2], address[3]]))
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn held_socket(family: c_int, kind: c_int, protocol: c_int) -> c_int {
    // SAFETY: dyld forwards this call to the original symbol. The arguments are unchanged.
    let fd = unsafe { socket(family, kind, protocol) };
    hold(fd, family);
    fd
}

#[cfg(target_os = "macos")]
#[used]
#[unsafe(link_section = "__DATA,__interpose")]
static INTERPOSE: [unsafe extern "C" fn(c_int, c_int, c_int) -> c_int; 2] = [held_socket, socket];
