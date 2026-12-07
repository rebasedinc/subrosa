// Failed calls preserve the process environment. Successful calls keep child variables and tracing.
use std::{
    ffi::{CString, c_char},
    os::unix::ffi::OsStrExt,
    process::Command,
    sync::{Arc, Barrier},
    thread,
};

unsafe extern "C" {
    fn execv(path: *const c_char, argv: *const *const c_char) -> i32;
    fn execvp(path: *const c_char, argv: *const *const c_char) -> i32;
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("leaf") {
        assert_eq!(std::env::var("EXEC_KEEP").unwrap(), "kept");
        if !args[2].is_empty() {
            let token = std::env::var("SUBROSA_TRACE_ID").unwrap();
            assert_ne!(token, args[2], "exec must give the new image its own trace");
        }
        assert_eq!(std::fs::read(format!("../{}-child", args[3])).unwrap(), b"child");
        return;
    }
    let program = std::env::current_exe().unwrap();
    if let Some(mode) = args.get(1) {
        let path = if mode == "execv" { program.as_os_str() } else { program.file_name().unwrap() };
        let path = CString::new(path.as_bytes()).unwrap();
        let token = CString::new(std::env::var("SUBROSA_TRACE_ID").unwrap_or_default()).unwrap();
        let kind = CString::new(mode.as_str()).unwrap();
        let argv = [c"child".as_ptr(), c"leaf".as_ptr(), token.as_ptr(), kind.as_ptr(), std::ptr::null()];
        // Each argument and both pointer lists are terminated and remain live across the call.
        let result = unsafe {
            match mode.as_str() {
                "execv" => execv(path.as_ptr(), argv.as_ptr()),
                "execvp" => execvp(path.as_ptr(), argv.as_ptr()),
                _ => execvp(c"fallback".as_ptr(), [c"fallback".as_ptr(), c"shellarg".as_ptr(), std::ptr::null()].as_ptr()),
            }
        };
        panic!("exec returns {result}: {}", std::io::Error::last_os_error());
    }
    let expected = std::env::var("SUBROSA_TRACE_ID").ok();
    let start = Arc::new(Barrier::new(3));
    thread::scope(|scope| {
        for search in [false, true] {
            let start = Arc::clone(&start);
            scope.spawn(move || {
                start.wait();
                for _ in 0..256 {
                    let argv = [c"missing".as_ptr(), std::ptr::null()];
                    // Both calls have terminated paths and argument vectors.
                    let result = unsafe {
                        if search {
                            execvp(c"sr_missing_program_7965".as_ptr(), argv.as_ptr())
                        } else {
                            execv(c"/sr_missing_program_7965".as_ptr(), argv.as_ptr())
                        }
                    };
                    assert_eq!(result, -1);
                    assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(2));
                    thread::yield_now();
                }
            });
        }
        start.wait();
        for _ in 0..16384 {
            assert!(std::env::var("SUBROSA_TRACE_ID").ok() == expected, "exec changes the reader's environment");
            thread::yield_now();
        }
    });
    assert!(std::env::var("SUBROSA_TRACE_ID").ok() == expected, "failed exec changes the environment");
    assert_eq!(std::fs::read("../exec-value").unwrap(), b"stable");
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("fallback-result");
    let fallback = std::path::Path::new("fallback").is_file();
    for mode in ["execv", "execvp"].into_iter().chain(fallback.then_some("fallback")) {
        let path = if mode == "fallback" { std::env::current_dir().unwrap() } else { program.parent().unwrap().to_owned() };
        let status = Command::new(&program)
            .arg(mode)
            .env("PATH", path)
            .env("EXEC_KEEP", "kept")
            .env("EXEC_OUT", &output)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(if mode == "fallback" { 17 } else { 0 }), "{mode}");
    }
    if fallback {
        assert_eq!(std::fs::read(output).unwrap(), b"kept:shellarg\n");
    }
}
