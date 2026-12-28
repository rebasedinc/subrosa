//! The program of `exec::tests::a_copy_of_a_process_waits_for_no_lock_of_the_loader`. A thread holds the lock that
//! `dl_iterate_phdr` of glibc takes while the main thread copies the process. The copy then acts, and must end.
//!
//! Arguments: the kind of the copy (`fork` or `clone3`), its action (`chdir`, `procfs`, or `exec`), and a library that
//! the process loads first. A copy that acts with `exec` first calls that library.

use std::{
    env,
    ffi::{CStr, CString, c_char, c_int, c_long, c_void},
    ptr,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    thread,
};

type Each = extern "C" fn(*mut c_void, usize, *mut c_void) -> c_int;

unsafe extern "C" {
    fn _exit(status: c_int) -> !;
    fn chdir(path: *const c_char) -> c_int;
    fn dl_iterate_phdr(each: Each, data: *mut c_void) -> c_int;
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
    fn execv(path: *const c_char, arguments: *const *const c_char) -> c_int;
    fn fork() -> c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn syscall(number: c_long, ...) -> c_long;
    fn waitpid(process: c_int, status: *mut c_int, options: c_int) -> c_int;
}

static HELD: AtomicBool = AtomicBool::new(false);
static COPIED: AtomicBool = AtomicBool::new(false);

/// Keeps the walk, and so the lock, at the first object until the process has its copy.
extern "C" fn hold(_: *mut c_void, _: usize, _: *mut c_void) -> c_int {
    HELD.store(true, SeqCst);
    while !COPIED.load(SeqCst) {
        thread::yield_now();
    }
    1
}

fn run(program: &CStr) -> c_int {
    unsafe { execv(program.as_ptr(), [program.as_ptr(), ptr::null()].as_ptr()) }
}

/// Copies the process with the first `size` bytes of `struct clone_args`: no flag, and the signal of the end of a child.
fn clone3(size: usize) -> c_int {
    const CLONE3: c_long = 435;
    const SIGCHLD: u64 = 17;
    unsafe { syscall(CLONE3, [0, 0, 0, 0, SIGCHLD, 0, 0, 0].as_ptr(), size) as c_int }
}

fn main() {
    const RTLD_NOW: c_int = 2;

    let arguments: Vec<String> = env::args().collect();
    let variables = arguments.get(3).map(|library| {
        let library = CString::new(library.as_str()).unwrap();
        let library = unsafe { dlopen(library.as_ptr(), RTLD_NOW) };
        assert!(!library.is_null());
        let variables = unsafe { dlsym(library, c"variables".as_ptr()) };
        assert!(!variables.is_null());
        unsafe { std::mem::transmute::<*mut c_void, extern "C" fn() -> usize>(variables) }
    });
    // The tracer finds the next definitions of `open`, `execv` and `syscall` here. So the main thread waits for no lock,
    // and the copy waits only in its action.
    assert!(unsafe { open(c"/dev/null".as_ptr(), 0) } >= 0);
    assert_eq!(run(c"/"), -1);
    assert_eq!(clone3(0), -1);
    let holder = thread::spawn(|| unsafe { dl_iterate_phdr(hold, ptr::null_mut()) });
    while !HELD.load(SeqCst) {
        thread::yield_now();
    }
    let copy = match arguments[1].as_str() {
        "fork" => unsafe { fork() },
        "clone3" => clone3(64),
        kind => panic!("no copy `{kind}`"),
    };
    if copy == 0 {
        let done = match arguments[2].as_str() {
            "chdir" => unsafe { chdir(c"/".as_ptr()) == 0 },
            "procfs" => unsafe { open(c"/proc/self/cwd".as_ptr(), 0) >= 0 },
            _ => {
                std::hint::black_box(variables.map(|variables| variables()));
                run(c"/bin/true") == 0
            }
        };
        unsafe { _exit(c_int::from(!done)) }
    }
    COPIED.store(true, SeqCst);
    holder.join().unwrap();
    let mut status = -1;
    assert_eq!(unsafe { waitpid(copy, &raw mut status, 0) }, copy);
    assert_eq!(status, 0);
}
