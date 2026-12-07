//! The bounded wait for a Windows file that another process holds.

use std::{fs, io, path::Path};

/// The most time that [`Sharing`] waits for another process to let go of a file.
#[cfg(windows)]
const HELD: std::time::Duration = std::time::Duration::from_secs(2);

/// The bounded wait for a Windows file that another process holds. Each wait doubles from 1 ms.
#[cfg(windows)]
#[derive(Debug)]
pub(crate) struct Sharing {
    started: std::time::Instant,
    wait: std::time::Duration,
    /// The errors that a held file gives.
    held: &'static [u32],
}

#[cfg(windows)]
impl Default for Sharing {
    fn default() -> Self {
        Self {
            started: std::time::Instant::now(),
            wait: std::time::Duration::from_millis(1),
            held: &[windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION],
        }
    }
}

#[cfg(windows)]
impl Sharing {
    /// The next wait for an error that a held file gives, or none for another error or a wait past the bound.
    pub(crate) fn wait(&mut self, error: &io::Error) -> Option<std::time::Duration> {
        let code = error.raw_os_error().and_then(|code| u32::try_from(code).ok());
        if !code.is_some_and(|code| self.held.contains(&code)) || self.started.elapsed() + self.wait > HELD {
            return None;
        }
        let wait = self.wait;
        self.wait *= 2;
        Some(wait)
    }
}

/// Runs `open` again while another process holds its file, for at most [`HELD`]. Windows refuses an open for write with
/// `ERROR_SHARING_VIOLATION` while a scanner or an indexer opens a new file for a moment, or while a handle of an ended
/// process keeps its program in use.
#[cfg(windows)]
pub(crate) fn unheld<T>(open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    wait_while_held(Sharing::default(), open)
}

/// Replaces one read-only name with a private copy. Every other name keeps its read-only attribute.
#[cfg(windows)]
pub(crate) fn replace_readonly(copy: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_RENAME_INFO, FileRenameInfoEx, SetFileInformationByHandle,
    };

    // FileRenameInfoEx accepts REPLACE_IF_EXISTS, POSIX_SEMANTICS, and IGNORE_READONLY_ATTRIBUTE.
    const FLAGS: u32 = 0x01 | 0x02 | 0x40;
    let file = fs::File::options()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(copy)?;
    let target = std::path::absolute(target)?;
    let name: Vec<u16> = target.as_os_str().encode_wide().collect();
    let bytes = size_of_val(name.as_slice());
    let size = size_of::<FILE_RENAME_INFO>() + bytes;
    let length = u32::try_from(size).map_err(io::Error::other)?;
    let name_length = u32::try_from(bytes).map_err(io::Error::other)?;
    let mut buffer = vec![0_usize; size.div_ceil(size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: the aligned buffer holds the header, the UTF-16 name, and its zero terminator. The file owns the handle.
    #[expect(unsafe_code, reason = "Windows atomically replaces a read-only directory entry")]
    let renamed = unsafe {
        (*info).Anonymous.Flags = FLAGS;
        (*info).FileNameLength = name_length;
        let to = info
            .byte_add(std::mem::offset_of!(FILE_RENAME_INFO, FileName))
            .cast::<u16>();
        std::ptr::copy_nonoverlapping(name.as_ptr(), to, name.len());
        SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfoEx, info.cast(), length)
    };
    if renamed == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Moves the file or directory `from` to `to`, and waits as [`unheld`] does. Windows also refuses to move a directory
/// while a file below it is open, such as one that a flush holds, with `ERROR_ACCESS_DENIED`. The move waits for that
/// error too.
#[cfg(windows)]
pub(crate) fn rename_unheld(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    let sharing = Sharing {
        held: &[ERROR_SHARING_VIOLATION, ERROR_ACCESS_DENIED],
        ..Sharing::default()
    };
    wait_while_held(sharing, || fs::rename(from, to))
}

/// Unix moves a directory with open files.
#[cfg(not(windows))]
pub(crate) fn rename_unheld(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(windows)]
fn wait_while_held<T>(mut sharing: Sharing, mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match open() {
            Err(error) => match sharing.wait(&error) {
                Some(wait) => std::thread::sleep(wait),
                None => return Err(error),
            },
            opened => return opened,
        }
    }
}
