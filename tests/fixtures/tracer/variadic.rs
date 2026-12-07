// The exec test expands each rest marker into 1,023 arguments. Each child checks the complete list.
use std::{
    ffi::{CString, c_char},
    os::unix::ffi::OsStrExt,
};

unsafe extern "C" {
    fn execl(path: *const c_char, arg: *const c_char, ...) -> i32;
    fn execlp(path: *const c_char, arg: *const c_char, ...) -> i32;
    fn execle(path: *const c_char, arg: *const c_char, ...) -> i32;
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn _exit(code: i32) -> !;
}

fn main() {
    let mode = std::env::args().next().unwrap();
    if mode == "inherit" || mode == "explicit" {
        let args: Vec<String> = std::env::args().collect();
        assert_eq!(args.len(), 1024);
        assert!(args.iter().skip(1).all(|arg| arg == "a"));
        if mode == "explicit" {
            assert_eq!(std::env::var("EXEC_SENTINEL").unwrap(), "kept");
        }
        std::process::exit(42);
    }
    let file = std::env::current_exe().unwrap();
    let path = CString::new(file.as_os_str().as_bytes()).unwrap();
    let name = CString::new(file.file_name().unwrap().as_bytes()).unwrap();
    // This program has one thread.
    unsafe { std::env::set_var("PATH", file.parent().unwrap()) };
    let arg = c"a".as_ptr();
    let none = std::ptr::null::<c_char>();
    let env = [c"EXEC_SENTINEL=kept".as_ptr(), none];
    for kind in 0..3 {
        // The parent has one thread. Each list and string is terminated and stays live.
        unsafe {
            let pid = fork();
            assert!(pid >= 0);
            if pid == 0 {
                let result = match kind {
                    0 => execl(path.as_ptr(), c"inherit".as_ptr(), /* rest */ none),
                    1 => execlp(name.as_ptr(), c"inherit".as_ptr(), /* rest */ none),
                    _ => execle(path.as_ptr(), c"explicit".as_ptr(), /* rest */ none, env.as_ptr()),
                };
                eprintln!("failed call {kind}: {result}, errno {:?}", std::io::Error::last_os_error().raw_os_error());
                _exit(9);
            }
            let mut status = 0;
            assert_eq!(waitpid(pid, &mut status, 0), pid);
            assert_eq!(status, 42 << 8, "call {kind}");
        }
    }
    // The missing path and all arguments are terminated. A failure returns with its native errno.
    let failed = unsafe { execl(c"/sr_missing_program_7965".as_ptr(), c"missing".as_ptr(), /* rest */ none) };
    assert_eq!(failed, -1);
    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(2));
    std::fs::write("variadic-report", "execl 42\nexeclp 42\nexecle 42\n").unwrap();
}
