//! A read-only map of a whole file. The processes that map one file share one copy of its bytes, in pages that the
//! system can drop and read again.

use std::{fs::File, io, io::Read as _, ops::Deref, path::Path, ptr::NonNull};

/// The bytes of a file that no process writes any more, such as a sealed file of the store. A write that cuts a mapped
/// file stops each process that reads the lost bytes.
///
/// On Unix the bytes stay after another process removes the file. Windows refuses to remove a mapped file. A sweep of
/// the store then keeps that item as one that did not go, and the next sweep removes it.
#[derive(Debug)]
struct Map {
    address: NonNull<u8>,
    length: usize,
}

// SAFETY: each thread only reads the bytes, and the drop of the one owner releases them.
#[expect(unsafe_code, reason = "a read-only map has no thread of its own")]
unsafe impl Send for Map {}
// SAFETY: as above.
#[expect(unsafe_code, reason = "a read-only map has no thread of its own")]
unsafe impl Sync for Map {}

impl Map {
    /// Maps the `length` bytes of `file`, at least one.
    #[cfg(unix)]
    fn of(file: &File, length: usize) -> io::Result<Self> {
        use std::os::fd::AsRawFd as _;
        // SAFETY: the system selects the address, and the map holds the file after its descriptor closes. A private map
        // also works on a file system that shares none, and its pages stay shared because nobody writes them.
        #[expect(unsafe_code, reason = "maps a file")]
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let address = NonNull::new(address.cast()).ok_or(io::ErrorKind::AddrNotAvailable)?;
        Ok(Self { address, length })
    }

    /// Maps the `length` bytes of `file`, at least one.
    #[cfg(windows)]
    fn of(file: &File, length: usize) -> io::Result<Self> {
        use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY};
        // SAFETY: the file handle is live. The system selects the size and gives a new handle, or null.
        #[expect(unsafe_code, reason = "maps a file")]
        let mapping = unsafe {
            CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                PAGE_READONLY,
                0,
                0,
                std::ptr::null(),
            )
        };
        if mapping.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call above gave this handle, and nothing else closes it. The view holds the mapping after that.
        #[expect(unsafe_code, reason = "maps a file")]
        let mapping = unsafe { OwnedHandle::from_raw_handle(mapping) };
        // SAFETY: the mapping is live and has `length` bytes, because it has the size of the file.
        #[expect(unsafe_code, reason = "maps a file")]
        let view = unsafe { MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ, 0, 0, length) };
        let address = NonNull::new(view.Value.cast()).ok_or_else(io::Error::last_os_error)?;
        Ok(Self { address, length })
    }
}

impl Deref for Map {
    type Target = [u8];

    #[expect(unsafe_code, reason = "reads a map")]
    fn deref(&self) -> &[u8] {
        // SAFETY: the map holds `length` initialized bytes until its drop, and no process writes them.
        unsafe { std::slice::from_raw_parts(self.address.as_ptr(), self.length) }
    }
}

impl Drop for Map {
    #[expect(unsafe_code, reason = "releases a map")]
    fn drop(&mut self) {
        // SAFETY: this owner has the address and the length of a live map, and no borrow of its bytes is live.
        #[cfg(unix)]
        unsafe {
            libc::munmap(self.address.as_ptr().cast(), self.length);
        }
        // SAFETY: as above.
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.address.as_ptr().cast(),
            });
        }
    }
}

#[derive(Debug)]
enum Held {
    Shared(Map),
    Copied(Vec<u8>),
}

/// The bytes of a file that ends with text.
#[derive(Debug)]
pub(crate) struct Image {
    held: Held,
    /// The first byte of the text.
    text: usize,
}

impl Image {
    /// The bytes of the sealed file at `path`, which has at most `limit` bytes. A file system that maps no file gives a
    /// copy.
    pub(crate) fn open(path: &Path, limit: u64) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let length = file.metadata()?.len();
        let size = usize::try_from(length).ok().filter(|_| length <= limit);
        let size = size.ok_or(io::ErrorKind::FileTooLarge)?;
        let held = match Map::of(&file, size) {
            Ok(map) => Held::Shared(map),
            Err(_) => {
                let mut bytes = Vec::with_capacity(size);
                file.read_to_end(&mut bytes)?;
                Held::Copied(bytes)
            }
        };
        Ok(Self { held, text: size })
    }

    /// The bytes of a file that the caller read.
    pub(crate) fn copied(bytes: Vec<u8>) -> Self {
        let text = bytes.len();
        let held = Held::Copied(bytes);
        Self { held, text }
    }

    /// Takes each byte from `start` on as the text. `None` when these bytes are no text.
    pub(crate) fn ending(mut self, start: usize) -> Option<Self> {
        str::from_utf8(self.get(start..)?).ok()?;
        self.text = start;
        Some(self)
    }

    /// The text at the end.
    #[expect(unsafe_code, reason = "one check of the text serves each read of it")]
    pub(crate) fn text(&self) -> &str {
        let text = self.get(self.text..).unwrap_or_default();
        // SAFETY: `ending` checked these bytes, or there are none, and no process writes them.
        unsafe { str::from_utf8_unchecked(text) }
    }

    /// The bytes that this process holds alone.
    #[cfg(feature = "editor")]
    pub(crate) fn private(&self) -> usize {
        match &self.held {
            Held::Shared(_) => 0,
            Held::Copied(bytes) => bytes.len(),
        }
    }
}

impl Deref for Image {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match &self.held {
            Held::Shared(map) => map,
            Held::Copied(bytes) => bytes,
        }
    }
}
