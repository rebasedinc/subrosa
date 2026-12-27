// A build script whose child reads through a resolved native function, with an empty environment. A thread with a
// stack of 256 KiB starts the child.
use std::{
    env,
    ffi::c_void,
    fs,
    io::Read,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    ptr,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

type Handle = *mut c_void;

/// The thread that initialized this process. The runtime of MSYS keeps that thread as the main thread.
static FIRST: AtomicU32 = AtomicU32::new(0);

/// Windows calls each entry of this section in the initialization of the process, with the reason 1.
#[used]
#[unsafe(link_section = ".CRT$XLB")]
static INITIALIZE: unsafe extern "system" fn(Handle, u32, Handle) = initialize;

unsafe extern "system" fn initialize(_: Handle, reason: u32, _: Handle) {
    if reason == 1 {
        // The Windows ABI defines this function.
        FIRST.store(unsafe { GetCurrentThreadId() }, Relaxed);
    }
}

#[repr(C)]
struct Unicode {
    len: u16,
    capacity: u16,
    text: *const u16,
}

#[repr(C)]
struct Object {
    len: u32,
    root: Handle,
    name: *const Unicode,
    attributes: u32,
    security: Handle,
    quality: Handle,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn GetProcAddress(module: Handle, name: *const u8) -> Handle;
    fn FindFirstFileW(name: *const u16, data: *mut u8) -> Handle;
    fn FindClose(find: Handle) -> i32;
    fn QueryDosDeviceW(device: *const u16, target: *mut u16, capacity: u32) -> u32;
    fn WaitNamedPipeW(name: *const u16, timeout: u32) -> i32;
    fn CreateNamedPipeW(
        name: *const u16, open: u32, mode: u32, instances: u32, output: u32, input: u32, timeout: u32, security: Handle,
    ) -> Handle;
}

/// Whether a lookup of one exact name, as Windows makes for each component of a path, finds `..\exact\one.txt`.
fn exact() -> bool {
    let name: Vec<u16> = "..\\exact\\one.txt\0".encode_utf16().collect();
    // WIN32_FIND_DATAW holds 592 bytes.
    let mut data = [0u8; 600];
    // The Windows ABI defines this function, which writes at most the size of WIN32_FIND_DATAW.
    let find = unsafe { FindFirstFileW(name.as_ptr(), data.as_mut_ptr()) };
    if find as isize == -1 {
        return false;
    }
    // The handle came from FindFirstFileW.
    unsafe { FindClose(find) };
    true
}

/// Restarts one NTFS directory handle with another exact filename.
fn restarted() -> bool {
    type Query = unsafe extern "system" fn(
        Handle, Handle, Handle, Handle, *mut [usize; 2], *mut [u64; 24], u32, u32, u8, *const Unicode, u8,
    ) -> i32;
    // The Windows ABI defines this export and the counted filter.
    let query: Query = unsafe { std::mem::transmute(native(c"NtQueryDirectoryFile")) };
    let (volume, rest) = nt("../restart");
    // SYNCHRONIZE and FILE_LIST_DIRECTORY, with a synchronous directory handle.
    let dir = native_open(&format!("{volume}{rest}"), None, 0x10_0001, 0x21).unwrap();
    for filter in ["one.txt", "new.txt"] {
        let text: Vec<_> = filter.encode_utf16().collect();
        let len = u16::try_from(text.len() * 2).unwrap();
        let name = Unicode {
            len,
            capacity: len,
            text: text.as_ptr(),
        };
        let mut data = [0u64; 24];
        let mut status = [0; 2];
        // Class 1 puts the counted UTF-16 name after its 64-byte header. The handle is synchronous.
        let none = ptr::null_mut();
        let code = unsafe { query(dir.as_raw_handle(), none, none, none, &mut status, &mut data, 192, 1, 1, &name, 1) };
        if filter == "new.txt" && code.cast_unsigned() == 0x8000_0006 {
            return false;
        }
        assert_eq!(code, 0);
        let bytes: Vec<_> = data.into_iter().flat_map(u64::to_le_bytes).collect();
        assert_eq!(bytes[60..64], u32::from(len).to_le_bytes());
        let expected: Vec<_> = text.into_iter().flat_map(u16::to_le_bytes).collect();
        assert_eq!(&bytes[64..64 + usize::from(len)], expected);
    }
    true
}

/// The address of `name` in ntdll, through GetProcAddress, which the tracer intercepts.
fn native(name: &std::ffi::CStr) -> Handle {
    let dll: Vec<u16> = "ntdll.dll\0".encode_utf16().collect();
    // The Windows ABI defines this export.
    let address = unsafe { GetProcAddress(GetModuleHandleW(dll.as_ptr()), name.as_ptr().cast()) };
    assert!(!address.is_null());
    address
}

/// The NT name of the volume of `path`, as `\Device\HarddiskVolume3`, and the rest of its absolute path.
fn nt(path: &str) -> (String, String) {
    let file = fs::canonicalize(path).unwrap();
    let file = file.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
    let (drive, rest) = file.split_at(2);
    let drive: Vec<u16> = format!("{drive}\0").encode_utf16().collect();
    let mut volume = [0u16; 256];
    // The Windows ABI defines this function, which writes at most 256 units.
    let len = unsafe { QueryDosDeviceW(drive.as_ptr(), volume.as_mut_ptr(), 256) } as usize;
    let end = volume[..len].iter().position(|&unit| unit == 0).unwrap();
    (String::from_utf16(&volume[..end]).unwrap(), rest.to_owned())
}

/// Opens the NT name `name`, below the directory `root` when it is relative, through NtOpenFile, found through
/// GetProcAddress, with no regard to case. Returns the handle, or the status of the failed open.
fn native_open(name: &str, root: Option<&fs::File>, access: u32, options: u32) -> Result<fs::File, i32> {
    let name: Vec<u16> = name.encode_utf16().collect();
    let name = Unicode {
        len: u16::try_from(name.len() * 2).unwrap(),
        capacity: u16::try_from(name.len() * 2).unwrap(),
        text: name.as_ptr(),
    };
    let object = Object {
        len: u32::try_from(size_of::<Object>()).unwrap(),
        root: root.map_or(ptr::null_mut(), |root| root.as_raw_handle()),
        name: &name,
        attributes: 0x40,
        security: ptr::null_mut(),
        quality: ptr::null_mut(),
    };
    type Open = unsafe extern "system" fn(*mut Handle, u32, *const Object, *mut [usize; 2], u32, u32) -> i32;
    // The Windows ABI defines this export and these counted structures. A handle that it gives is the caller's.
    unsafe {
        let open: Open = std::mem::transmute(native(c"NtOpenFile"));
        let mut file = ptr::null_mut();
        let mut status = [0; 2];
        match open(&mut file, access, &object, &mut status, 7, options) {
            0 => Ok(fs::File::from_raw_handle(file)),
            failed => Err(failed),
        }
    }
}

/// The text of `../данные.txt`, which NtOpenFile opens by the NT name of its volume, as Git for Windows opens a path:
/// `\Device\HarddiskVolume3\…`. First it opens devices with no path under them, with no access, as `link.exe` 14.51
/// queries its disk: a DOS device, a disk, and the volume through the root of the NT namespace.
fn native_read() -> String {
    let (volume, rest) = nt("../данные.txt");
    for device in [r"\\.\Nsi".to_owned(), r"\\.\PhysicalDrive0".to_owned(), format!(r"\\.\GLOBALROOT{volume}")] {
        fs::OpenOptions::new().access_mode(0).open(device).unwrap();
    }
    let mut text = String::new();
    let mut file = native_open(&format!(r"{volume}{rest}"), None, 0x10_0001, 0x60).unwrap();
    file.read_to_string(&mut text).unwrap();
    text
}

fn main() {
    // The Windows ABI defines this function.
    assert_eq!(FIRST.load(Relaxed), unsafe { GetCurrentThreadId() });
    if env::args().nth(1).as_deref() != Some("child") {
        // A variable of the host that the run reads keys the run, through the hook of GetEnvironmentVariableW, also
        // beside a variable that the run declares.
        drop(env::var_os("LOCALAPPDATA"));
        println!("cargo::rerun-if-env-changed=SUBROSA_TEST_UNSET");
        // git starts the shell of MSYS for an alias, as for `git submodule`. That shell starts git again.
        let alias = ["-c", "alias.shell=!git --version", "shell"];
        let shell = std::process::Command::new("git").args(alias).output().unwrap();
        assert!(shell.status.success(), "{shell:?}");
        let start = || {
            std::process::Command::new(env::current_exe().unwrap())
                .arg("child")
                .arg(env::var_os("OUT_DIR").unwrap())
                .env_clear()
                .output()
                .unwrap()
        };
        let thread = std::thread::Builder::new().stack_size(256 * 1024);
        let child = thread.spawn(start).unwrap().join().unwrap();
        assert!(child.status.success(), "{child:?}");
        println!("cargo:rustc-env=VALUE={}", String::from_utf8(child.stdout).unwrap());
        return;
    }
    // The first file of the child, so no other open names its volume to the tracer first.
    let read = native_read();
    // A pipe is no file input. MSBuild waits so for the pipe of a worker node, and Windows opens `\DosDevices\pipe\`.
    let pipe: Vec<u16> = "\\\\.\\pipe\\subrosa-absent\0".encode_utf16().collect();
    // The Windows ABI defines this function. No process makes this pipe, so the wait ends at once.
    unsafe { WaitNamedPipeW(pipe.as_ptr(), 1) };
    // The one instance of this pipe gives data and takes none. Windows refuses a client that writes, and the instance
    // stays free for a client that reads.
    let pipe = format!(r"\\.\pipe\subrosa-{}", std::process::id());
    let name: Vec<u16> = pipe.encode_utf16().chain([0]).collect();
    // The Windows ABI defines this function. The pipe ends with this process.
    let server = unsafe { CreateNamedPipeW(name.as_ptr(), 2, 0, 1, 0, 0, 0, ptr::null_mut()) };
    assert_ne!(server as isize, -1);
    fs::OpenOptions::new().write(true).open(&pipe).unwrap_err();
    fs::File::open(&pipe).unwrap();
    // The same root of pipes in other forms of the root of DOS names, which NT names with no regard to case.
    for root in [r"\dosdevices\PIPE\", r"\??\GLOBALROOT\DosDevices\pipe\", r"\??\globalroot\??\pipe\"] {
        native_open(root, None, 0x10_0080, 0x20).unwrap_or_else(|status| panic!("{root}: {status:#x}"));
    }
    // A share that does not exist, through both NT forms of UNC, and the name `UNC\x` below the working directory. Each
    // lookup fails, and each is an input with its name.
    for share in [r"\DosDevices\UNC\localhost\subrosa-absent\f", r"\??\UNC\localhost\subrosa-absent\g"] {
        assert!(native_open(share, None, 0x10_0080, 0x20).is_err());
    }
    let here = fs::OpenOptions::new().read(true).custom_flags(0x0200_0000).open(".").unwrap();
    assert!(native_open(r"UNC\x", Some(&here), 0x10_0080, 0x20).is_err());
    // A file under a device is a file input, also through the root of the NT namespace.
    let (volume, rest) = nt("../mode");
    let mode = fs::read_to_string(format!(r"\\?\GLOBALROOT{volume}{rest}")).unwrap();
    match mode.as_str() {
        "socket" => {
            let _ = std::net::TcpStream::connect("127.0.0.1:9");
        }
        "dns" => {
            use std::net::ToSocketAddrs;
            let _ = "localhost:9".to_socket_addrs();
        }
        "write" => fs::write("../written", "effect").unwrap(),
        "rename" => {
            let source = std::path::PathBuf::from(env::args_os().nth(2).unwrap()).join("move.txt");
            // The claim and cleanup threads of sr use 64 KiB stacks. A file write and rename must fit there.
            std::thread::Builder::new()
                .stack_size(64 * 1024)
                .spawn(move || {
                    fs::write(&source, "effect").unwrap();
                    fs::rename(source, "../written").unwrap();
                })
                .unwrap()
                .join()
                .unwrap();
        }
        "gap" => {
            // NtTerminateProcess skips DLL detach, and no hook sees it. The record must stay incomplete despite exit code
            // zero.
            type Terminate = unsafe extern "system" fn(Handle, u32) -> i32;
            // The Windows ABI defines this export. The pseudo handle names this process.
            unsafe {
                let terminate: Terminate = std::mem::transmute(native(c"NtTerminateProcess"));
                terminate(-1isize as Handle, 0);
            }
        }
        "pure" => {}
        _ => panic!("unknown mode"),
    }
    assert!(exact());
    let kind = std::path::Path::new("../kind").is_dir();
    // The same file through the NT name of its volume in another case, which NT takes as the same volume.
    let (volume, rest) = nt("../kind");
    native_open(&format!("{}{rest}", volume.to_lowercase()), None, 0x10_0080, 0x20).unwrap();
    // This listing closes its handle, so Windows can give the same value to the handle of the next listing.
    assert_eq!(fs::read_dir("../before").unwrap().count(), 1);
    let mut listed: Vec<_> = fs::read_dir("../listed")
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    listed.sort();
    let extra = if restarted() { "|new.txt" } else { "" };
    print!("{read}|{kind}|{listed:?}{extra}");
}
