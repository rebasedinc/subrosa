// A build script that starts itself as a child, which reads `input.txt` and writes `OUT_DIR/child`. The script waits
// for that file, so the record of the child holds the read. The file `mode` says what the child does next:
// - `linger`: it waits up to 60 s. The script ends, so the tree kills the child at the end of the linger.
// - `crash`: it ends with no end of its record, and the script waits for that.
// - `cut`: it opens the file `../cut` of the test to write, which waits until the kill: on Unix the file is a pipe that
//   no process reads, and on Windows a second child holds it under a batch oplock and never gives it up. The script ends
//   once the child is about to open it, so the tree kills the child inside the open.
// - `telemetry`: it waits as for `linger`. The script copies itself as `link.exe`, which starts the child as `VCTIP.EXE`.
use std::{
    env, fs,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};

/// Waits up to 60 s for `path` to exist.
fn wait_for(path: &Path) {
    let start = Instant::now();
    while !path.exists() {
        assert!(start.elapsed() < Duration::from_secs(60), "no {}", path.display());
        thread::sleep(Duration::from_millis(10));
    }
}

fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);
    let mode = fs::read_to_string("mode").unwrap();
    let own = env::current_exe().unwrap();
    let start = |program: &Path, role: &str| Command::new(program).arg(role).spawn().unwrap();
    match env::args().nth(1).as_deref() {
        Some("child") => {
            let input = fs::read("input.txt").unwrap();
            fs::write(out.join("child"), input).unwrap();
            match mode.as_str() {
                "crash" => crash(),
                "cut" => {
                    fs::write(out.join("opening"), "").unwrap();
                    // The open waits until the kill.
                    drop(fs::OpenOptions::new().write(true).open("../cut"));
                    panic!("the open of `../cut` ended");
                }
                _ => thread::sleep(Duration::from_secs(60)),
            }
        }
        #[cfg(windows)]
        Some("holder") => hold(out),
        Some("linker") => {
            start(&out.join("VCTIP.EXE"), "child");
            wait_for(&out.join("child"));
        }
        _ if mode == "telemetry" => {
            for name in ["link.exe", "VCTIP.EXE"] {
                fs::copy(&own, out.join(name)).unwrap();
            }
            assert!(start(&out.join("link.exe"), "linker").wait().unwrap().success());
        }
        _ => {
            #[cfg(windows)]
            if mode == "cut" {
                start(&own, "holder");
                wait_for(&out.join("held"));
            }
            let mut child = start(&own, "child");
            wait_for(&out.join(if mode == "cut" { "opening" } else { "child" }));
            if mode == "crash" {
                child.wait().unwrap();
            }
        }
    }
}

/// Holds a batch oplock of `../cut`, and never gives it up: an open of another process waits for it until the kill.
#[cfg(windows)]
fn hold(out: &Path) {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};

    #[repr(C)]
    struct Overlapped {
        internal: [usize; 2],
        offset: [u32; 2],
        event: isize,
    }
    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: isize,
            code: u32,
            input: *const u8,
            input_len: u32,
            output: *mut u8,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut Overlapped,
        ) -> i32;
        fn GetLastError() -> u32;
    }
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const FSCTL_REQUEST_BATCH_OPLOCK: u32 = 0x0009_0008;
    const ERROR_IO_PENDING: u32 = 997;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .open("../cut")
        .unwrap();
    let mut overlapped = Overlapped {
        internal: [0; 2],
        offset: [0; 2],
        event: 0,
    };
    // The handle is open for overlapped I/O, and `overlapped` lives until the process ends.
    let requested = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as isize,
            FSCTL_REQUEST_BATCH_OPLOCK,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &raw mut overlapped,
        )
    };
    assert!(requested == 0 && unsafe { GetLastError() } == ERROR_IO_PENDING);
    fs::write(out.join("held"), "").unwrap();
    thread::sleep(Duration::from_secs(60));
}

/// Ends the process at once: its record gets no end.
#[cfg(unix)]
fn crash() {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
        fn getpid() -> i32;
    }
    // A process may kill itself.
    unsafe { kill(getpid(), 9) };
}

/// Ends the process at once through the native call, which the tracer does not see: its record gets no end.
#[cfg(windows)]
fn crash() {
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtTerminateProcess(process: isize, status: i32) -> i32;
    }
    // The handle -1 names this process.
    unsafe { NtTerminateProcess(-1, 1) };
}
