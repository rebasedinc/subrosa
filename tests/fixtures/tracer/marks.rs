//! The cases of `exec::tests::a_test_record_marks_the_realtime_clock_entropy_and_each_socket` and of
//! `exec::tests::a_test_run_takes_its_entropy_from_the_stream_of_its_seed`, each run alone.

#[test]
fn clock() {
    assert!(std::time::SystemTime::now() > std::time::UNIX_EPOCH);
}

/// A subrosa of another version says what it is, and then reads the clock.
#[cfg(unix)]
#[test]
fn other() {
    use std::ffi::{c_char, c_void};
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    let every = std::ptr::without_provenance_mut(if cfg!(target_os = "macos") { usize::MAX - 1 } else { 0 });
    let own: extern "C" fn(u64) -> u32 = unsafe { std::mem::transmute(dlsym(every, c"sr_own".as_ptr())) };
    assert_eq!(own(1), 1);
    clock();
}

#[test]
fn instant() {
    assert!(std::time::Instant::now().elapsed() < std::time::Duration::from_secs(60));
}

#[test]
fn map() {
    let map: std::collections::HashMap<u8, u8> = [(1, 2)].into();
    assert_eq!(map[&1], 2);
}

#[cfg(unix)]
#[test]
fn device() {
    use std::io::Read;
    let mut bytes = [0; 8];
    std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut bytes).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn boot() {
    std::fs::read("/proc/sys/kernel/random/boot_id").unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn uuid() {
    std::fs::read("/proc/sys/kernel/random/uuid").unwrap();
}

#[test]
fn socket() {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    assert!(socket.local_addr().unwrap().port() > 0);
}

#[test]
fn empty() {}

/// The bound of `arc4random_uniform`: about half of the values of the stream go.
#[cfg(unix)]
const BOUND: u32 = 0x8000_0001;

/// Each request for system entropy of the host, once, in one order, from one thread, or the first alone with `first`.
/// Linux: `getrandom`, `getentropy`,
/// `syscall` with `getrandom`, `arc4random`, `arc4random_buf`, then `arc4random_uniform`.
#[cfg(target_os = "linux")]
fn each(first: bool) -> Vec<u8> {
    use std::ffi::c_void;
    unsafe extern "C" {
        fn getrandom(buffer: *mut c_void, len: usize, flags: u32) -> isize;
        fn getentropy(buffer: *mut c_void, len: usize) -> i32;
        fn syscall(number: i64, ...) -> i64;
        fn arc4random() -> u32;
        fn arc4random_buf(buffer: *mut c_void, len: usize);
        fn arc4random_uniform(bound: u32) -> u32;
    }
    const GETRANDOM: i64 = if cfg!(target_arch = "x86_64") { 318 } else { 278 };
    let mut out = Vec::new();
    let mut bytes = [0u8; 16];
    unsafe {
        assert_eq!(getrandom(bytes.as_mut_ptr().cast(), 16, 0), 16);
        out.extend(bytes);
        if first {
            return out;
        }
        assert_eq!(getentropy(bytes.as_mut_ptr().cast(), 16), 0);
        out.extend(bytes);
        assert_eq!(syscall(GETRANDOM, bytes.as_mut_ptr(), 16usize, 0u32), 16);
        out.extend(bytes);
        out.extend(arc4random().to_le_bytes());
        let mut buffer = std::mem::MaybeUninit::<[u8; 16]>::uninit();
        arc4random_buf(buffer.as_mut_ptr().cast(), 16);
        out.extend(buffer.assume_init());
        out.extend(arc4random_uniform(BOUND).to_le_bytes());
    }
    out
}

/// macOS: `getentropy`, `CCRandomGenerateBytes`, `CCRandomCopyBytes`, `arc4random`, `arc4random_buf`, then
/// `arc4random_uniform`. After a fork, the first request of CommonCrypto takes a new seed for its generator through
/// `getentropy`, a request of its own, so the first request here is a call of the kernel.
#[cfg(target_os = "macos")]
fn each(first: bool) -> Vec<u8> {
    use std::ffi::c_void;
    unsafe extern "C" {
        fn CCRandomGenerateBytes(bytes: *mut c_void, count: usize) -> i32;
        fn CCRandomCopyBytes(generator: *const c_void, bytes: *mut c_void, count: usize) -> i32;
        static kCCRandomDefault: *const c_void;
        fn getentropy(buffer: *mut c_void, len: usize) -> i32;
        fn arc4random() -> u32;
        fn arc4random_buf(buffer: *mut c_void, len: usize);
        fn arc4random_uniform(bound: u32) -> u32;
    }
    let mut out = Vec::new();
    let mut bytes = [0u8; 16];
    unsafe {
        assert_eq!(getentropy(bytes.as_mut_ptr().cast(), 16), 0);
        out.extend(bytes);
        if first {
            return out;
        }
        assert_eq!(CCRandomGenerateBytes(bytes.as_mut_ptr().cast(), 16), 0);
        out.extend(bytes);
        assert_eq!(CCRandomCopyBytes(kCCRandomDefault, bytes.as_mut_ptr().cast(), 16), 0);
        out.extend(bytes);
        out.extend(arc4random().to_le_bytes());
        let mut buffer = std::mem::MaybeUninit::<[u8; 16]>::uninit();
        arc4random_buf(buffer.as_mut_ptr().cast(), 16);
        out.extend(buffer.assume_init());
        out.extend(arc4random_uniform(BOUND).to_le_bytes());
    }
    out
}

/// Windows: `ProcessPrng`, `BCryptGenRandom`, then `SystemFunction036`.
#[cfg(windows)]
fn each(first: bool) -> Vec<u8> {
    #[link(name = "bcryptprimitives", kind = "raw-dylib")]
    unsafe extern "system" {
        fn ProcessPrng(data: *mut u8, len: usize) -> i32;
    }
    #[link(name = "bcrypt", kind = "raw-dylib")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: *mut std::ffi::c_void, data: *mut u8, len: u32, flags: u32) -> i32;
    }
    #[link(name = "advapi32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn SystemFunction036(data: *mut u8, len: u32) -> u8;
    }
    /// `BCRYPT_USE_SYSTEM_PREFERRED_RNG`.
    const PREFERRED: u32 = 2;
    let mut out = Vec::new();
    let mut bytes = [0u8; 16];
    unsafe {
        assert_eq!(ProcessPrng(bytes.as_mut_ptr(), 16), 1);
        out.extend(bytes);
        if first {
            return out;
        }
        assert_eq!(BCryptGenRandom(std::ptr::null_mut(), bytes.as_mut_ptr(), 16, PREFERRED), 0);
        out.extend(bytes);
        assert_eq!(SystemFunction036(bytes.as_mut_ptr(), 16), 1);
        out.extend(bytes);
    }
    out
}

fn print(name: &str, bytes: &[u8]) {
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    println!("\n{name} {hex}");
}

/// Prints the bytes of each request of the host, then forks (Unix), and the child of the fork prints the bytes of the
/// first request. Then it starts the case `child` (with no variable on Unix), and prints what it prints.
#[test]
fn served() {
    print("0", &each(false));
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn fork() -> i32;
            fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
            fn _exit(status: i32) -> !;
        }
        let pid = unsafe { fork() };
        if pid == 0 {
            print("fork", &each(true));
            unsafe { _exit(0) }
        }
        let mut status = -1;
        assert_eq!(unsafe { waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0);
    }
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", "child", "--nocapture"]);
    #[cfg(unix)]
    command.env_clear();
    let child = command.output().unwrap();
    assert!(child.status.success(), "{child:?}");
    let printed = String::from_utf8(child.stdout).unwrap();
    for line in printed.lines().filter(|line| line.starts_with("child ")) {
        println!("{line}");
    }
}

// The program can examine envp before any ordinary initializer or Rust runtime code.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
static EMPTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[used]
#[unsafe(link_section = ".preinit_array")]
static BEFORE: extern "C" fn(i32, *const *const u8, *const *const u8) = {
    extern "C" fn inspect(_: i32, _: *const *const u8, env: *const *const u8) {
        // SAFETY: glibc supplies the initial null-terminated vector.
        EMPTY.store(unsafe { (*env).is_null() }, std::sync::atomic::Ordering::Relaxed);
    }
    inspect
};

/// Prints the bytes of the first request of the host.
#[test]
fn child() {
    #[cfg(unix)]
    assert_eq!(std::env::vars_os().next(), None);
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    assert!(EMPTY.load(std::sync::atomic::Ordering::Relaxed));
    #[cfg(target_os = "linux")]
    assert!(std::fs::read("/proc/self/environ").unwrap().iter().all(|&byte| byte == 0));
    print("child", &each(true));
}
