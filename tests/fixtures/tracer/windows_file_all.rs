//! A generator reads the file length from the fixed Windows FILE_ALL_INFORMATION reply.
use std::{ffi::c_void, fs::File, os::windows::io::AsRawHandle};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationFile(file: *mut c_void, status: *mut [usize; 2], data: *mut u64, length: u32, class: u32) -> i32;
}

fn main() {
    let file = File::open("metadata-input.txt").unwrap();
    let mut io = [0; 2];
    let mut data = [0u64; 13];
    // SAFETY: the file and the aligned 104-byte output remain live until the synchronous call returns.
    let status = unsafe { NtQueryInformationFile(file.as_raw_handle(), &raw mut io, data.as_mut_ptr(), 104, 18) };
    assert_eq!((status.cast_unsigned(), io[1]), (0x8000_0005, 104));
    println!("cargo::rustc-env=INPUT_BYTES={}", data[6]);
    println!("cargo::rerun-if-changed=build.rs");
}
