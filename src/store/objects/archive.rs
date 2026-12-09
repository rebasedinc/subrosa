//! AppleArchive writes a transparent compressed file in the private directory of the operation.

use std::{
    ffi::{CString, c_char, c_int, c_void},
    fs::{File, Metadata},
    io::Read as _,
    os::unix::fs::MetadataExt as _,
    path::Path,
};

type Handle = *mut c_void;

#[link(name = "AppleArchive")]
#[expect(unsafe_code, reason = "AppleArchive supplies the filesystem compression writer")]
unsafe extern "C" {
    fn AAExtractArchiveOutputStreamOpen(
        dir: *const c_char,
        context: Handle,
        callback: Option<extern "C" fn(Handle, u32, *const c_char, Handle) -> c_int>,
        flags: u64,
        threads: c_int,
    ) -> Handle;
    fn AAArchiveStreamClose(stream: Handle) -> c_int;
    fn AAHeaderCreate() -> Handle;
    fn AAHeaderDestroy(header: Handle);
    fn AAHeaderSetFieldUInt(header: Handle, index: u32, key: u32, value: u64) -> c_int;
    fn AAHeaderSetFieldString(header: Handle, index: u32, key: u32, text: *const c_char, len: usize) -> c_int;
    fn AAHeaderSetFieldBlob(header: Handle, index: u32, key: u32, size: u64) -> c_int;
    fn AAArchiveStreamWriteHeader(stream: Handle, header: Handle) -> c_int;
    fn AAArchiveStreamWriteBlob(stream: Handle, key: u32, bytes: *const c_void, size: usize) -> c_int;
}

/// The SDK accepts three ASCII bytes and a trailing zero for each field key.
#[expect(unsafe_code, reason = "the SDK borrows the live header, stream, and byte buffers")]
pub(super) fn write(input: &mut File, path: &Path, metadata: &Metadata) -> Option<()> {
    const DAT: u32 = u32::from_ne_bytes(*b"DAT\0");
    let dir = CString::new(path.parent()?.as_os_str().as_encoded_bytes()).ok()?;
    let name = path.file_name()?.as_encoded_bytes();
    let append = u32::MAX;
    // SAFETY: each handle has one owner. Closing the stream joins its writer before the caller opens the file.
    unsafe {
        let stream = AAExtractArchiveOutputStreamOpen(dir.as_ptr(), std::ptr::null_mut(), None, 0, 1);
        if stream.is_null() {
            return None;
        }
        let header = AAHeaderCreate();
        let written = (|| {
            if header.is_null()
                || AAHeaderSetFieldUInt(header, append, u32::from_ne_bytes(*b"TYP\0"), u64::from(b'F')) != 0
                || AAHeaderSetFieldString(
                    header,
                    append,
                    u32::from_ne_bytes(*b"PAT\0"),
                    name.as_ptr().cast(),
                    name.len(),
                ) != 0
                || AAHeaderSetFieldUInt(
                    header,
                    append,
                    u32::from_ne_bytes(*b"MOD\0"),
                    u64::from(metadata.mode() & 0o7777),
                ) != 0
                || AAHeaderSetFieldUInt(
                    header,
                    append,
                    u32::from_ne_bytes(*b"FLG\0"),
                    u64::from(libc::UF_COMPRESSED),
                ) != 0
                || AAHeaderSetFieldBlob(header, append, DAT, metadata.len()) != 0
                || AAArchiveStreamWriteHeader(stream, header) != 0
            {
                return None;
            }
            let mut buffer = [0u8; 64 * 1024];
            let mut left = metadata.len();
            while left != 0 {
                let count = usize::try_from(left).ok()?.min(buffer.len());
                input.read_exact(&mut buffer[..count]).ok()?;
                if AAArchiveStreamWriteBlob(stream, DAT, buffer.as_ptr().cast(), count) != 0 {
                    return None;
                }
                left -= count as u64;
            }
            Some(())
        })();
        AAHeaderDestroy(header);
        let closed = AAArchiveStreamClose(stream);
        written.filter(|_| closed == 0)
    }
}
