//! A generator reads the file length from the fixed Windows FILE_ALL_INFORMATION reply. It also takes the reply for the
//! directory above its workspace, as the runtime of MSYS takes that of the temporary directory of the user.
use std::{
    ffi::c_void,
    fs::File,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationFile(file: *mut c_void, status: *mut [usize; 2], data: *mut u64, length: u32, class: u32) -> i32;
}

fn length(path: &str) -> u64 {
    // FILE_READ_ATTRIBUTES gives no right to the bytes. FILE_FLAG_BACKUP_SEMANTICS opens a directory too.
    let file = File::options().access_mode(0x80).custom_flags(0x0200_0000).open(path).unwrap();
    let mut io = [0; 2];
    let mut data = [0u64; 13];
    // SAFETY: the file and the aligned 104-byte output remain live until the synchronous call returns.
    let status = unsafe { NtQueryInformationFile(file.as_raw_handle(), &raw mut io, data.as_mut_ptr(), 104, 18) };
    assert_eq!((status.cast_unsigned(), io[1]), (0x8000_0005, 104));
    data[6]
}

fn main() {
    length("../..");
    println!("cargo::rustc-env=INPUT_BYTES={}", length("metadata-input.txt"));
    println!("cargo::rerun-if-changed=build.rs");
}
