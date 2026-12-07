use std::{fs, os::fd::FromRawFd};

/// A new pseudo-terminal: its controller, and the terminal for a child.
pub(crate) fn open() -> (fs::File, fs::File) {
    let (mut controller, mut terminal) = (0, 0);
    // SAFETY: openpty writes two new descriptors into the two integers. Its other arguments may be null.
    #[expect(unsafe_code, reason = "a foreign call")]
    let opened = unsafe {
        use std::ptr::null_mut;
        libc::openpty(
            &raw mut controller,
            &raw mut terminal,
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: each descriptor is new and open, and nothing else owns it.
    #[expect(unsafe_code, reason = "ownership of new descriptors")]
    unsafe {
        (fs::File::from_raw_fd(controller), fs::File::from_raw_fd(terminal))
    }
}
