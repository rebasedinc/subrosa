//! Measures each file at unlink. Removing one APFS clone can give its blocks to the next clone.

use std::{
    ffi::{CStr, CString},
    io,
    os::fd::{FromRawFd as _, OwnedFd, RawFd},
    path::Path,
    ptr::NonNull,
};

/// Removes a tree without following links. Each successful unlink credits the bytes that its last name releases.
pub(crate) fn remove(path: &Path, removed: &mut u64) -> io::Result<()> {
    let name = CString::new(path.as_os_str().as_encoded_bytes())?;
    let mut directories = Vec::new();
    if let Some(root) = entry(libc::AT_FDCWD, &name, removed)? {
        directories.push(root);
    }
    // Each level owns one directory descriptor. The host descriptor limit bounds the stack.
    while let Some(directory) = directories.last_mut() {
        let fd = directory.fd();
        match directory.next()? {
            Some(name) if matches!(name.to_bytes(), b"." | b"..") => {}
            Some(name) => match entry(fd, name, removed) {
                Ok(Some(child)) => directories.push(child),
                Ok(None) => {}
                // Another process already removed this entry. It contributes no bytes.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            },
            None => {
                let directory = directories.pop().expect("the directory at the top just ended");
                let parent = directories.last().map_or(libc::AT_FDCWD, Directory::fd);
                if let Err(error) = unlink(parent, &directory.name, libc::AT_REMOVEDIR)
                    && (directories.is_empty() || error.kind() != io::ErrorKind::NotFound)
                {
                    return Err(error);
                }
            }
        }
    }
    Ok(())
}

#[expect(
    unsafe_code,
    reason = "Darwin fills the requested attributes relative to the open parent"
)]
fn entry(at: RawFd, name: &CStr, removed: &mut u64) -> io::Result<Option<Directory>> {
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_OBJTYPE,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE,
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE,
    };
    // Length, five returned masks, vnode type, link count, allocated bytes, private bytes. Directories omit file fields.
    #[repr(C)]
    #[derive(Default)]
    struct Attributes {
        length: u32,
        returned: [u32; 5],
        kind: u32,
        links: u32,
        allocated: i64,
        private: i64,
    }
    let mut result = Attributes::default();
    // Request only valid fields. Packing unavailable fields makes HFS+ report a zero private size as valid.
    let flags = libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED;
    // SAFETY: name ends with NUL. The input and output live through the call and have the requested native layouts.
    if unsafe {
        libc::getattrlistat(
            at,
            name.as_ptr(),
            (&raw mut request).cast(),
            (&raw mut result).cast(),
            size_of::<Attributes>(),
            flags.into(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if result.returned[0] & libc::ATTR_CMN_OBJTYPE == 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // Darwin's vnode type for a directory, VDIR in sys/vnode.h.
    const VDIR: u32 = 2;
    if result.kind == VDIR {
        return Directory::open(at, name).map(Some);
    }
    let sizes = libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE;
    let bytes = if result.returned[3] & sizes == sizes && result.links == 1 {
        if result.returned[4] & libc::ATTR_CMNEXT_PRIVATESIZE != 0 {
            result.private
        } else {
            // Volumes without private sizes supply their allocated bytes.
            result.allocated
        }
    } else {
        0
    };
    let bytes = u64::try_from(bytes).map_err(|_| io::ErrorKind::InvalidData)?;
    if bytes > 0 {
        // Darwin's AT_NODELETEBUSY and AT_UNIQUE from sys/fcntl.h check other readers and names at unlink.
        const AT_NODELETEBUSY: libc::c_int = 0x4000;
        const AT_UNIQUE: libc::c_int = 0x8000;
        match unlink(at, name, AT_NODELETEBUSY | AT_UNIQUE) {
            Ok(()) => {
                *removed = removed.saturating_add(bytes);
                return Ok(None);
            }
            // Another owner retains the file, or this host cannot check its owners. Remove this name without credit.
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::EBUSY | libc::ENOTCAPABLE | libc::EINVAL | libc::ENOTSUP)
                ) => {}
            Err(error) => return Err(error),
        }
    }
    unlink(at, name, 0)?;
    Ok(None)
}

#[expect(unsafe_code, reason = "unlinkat removes the named entry relative to its open parent")]
fn unlink(at: RawFd, name: &CStr, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: name ends with NUL. The directory stays open through this call.
    if unsafe { libc::unlinkat(at, name.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

struct Directory {
    stream: NonNull<libc::DIR>,
    name: CString,
}

#[expect(
    unsafe_code,
    reason = "the directory stream owns its descriptor and the current entry"
)]
impl Directory {
    fn open(at: RawFd, name: &CStr) -> io::Result<Self> {
        let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: name ends with NUL. A successful open returns a new descriptor.
        let fd = unsafe { libc::openat(at, name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd names an open directory. A successful fdopendir takes ownership of fd.
        let stream = NonNull::new(unsafe { libc::fdopendir(fd) }).ok_or_else(|| {
            let error = io::Error::last_os_error();
            // SAFETY: the failed fdopendir left the descriptor from openat with this owner.
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
            error
        })?;
        Ok(Self {
            stream,
            name: name.to_owned(),
        })
    }

    fn fd(&self) -> RawFd {
        // SAFETY: the stream stays open while this directory lives.
        unsafe { libc::dirfd(self.stream.as_ptr()) }
    }

    fn next(&mut self) -> io::Result<Option<&CStr>> {
        // SAFETY: this thread owns errno and the directory stream. The next read ends the borrow of the entry.
        unsafe {
            *libc::__error() = 0;
            let entry = libc::readdir(self.stream.as_ptr());
            if !entry.is_null() {
                return Ok(Some(CStr::from_ptr((&raw const (*entry).d_name).cast())));
            }
            match *libc::__error() {
                0 => Ok(None),
                error => Err(io::Error::from_raw_os_error(error)),
            }
        }
    }
}

impl Drop for Directory {
    #[expect(unsafe_code, reason = "the stream owns its directory descriptor")]
    fn drop(&mut self) {
        // SAFETY: only this owner closes the stream. Closing a read-only directory commits no data.
        unsafe { libc::closedir(self.stream.as_ptr()) };
    }
}
