//! A bounded acknowledgement from a detached store sweep.

use std::{ffi::OsStr, io, path::Path, time::Duration};

/// A stalled sweep releases the invoking command after ten seconds.
const LIMIT: Duration = Duration::from_secs(10);

/// The acknowledgement endpoint of an automatic sweep.
pub(crate) const VARIABLE: &str = "_TS_GC_START";

pub(crate) use native::{acknowledge, start};

#[cfg(unix)]
mod native {
    use super::{LIMIT, OsStr, Path, VARIABLE, io};
    use std::{
        io::{Read as _, Write as _},
        os::{
            fd::{AsFd as _, OwnedFd},
            unix::net::UnixStream,
        },
    };

    /// The child signals readiness on its standard input socket. An early exit closes the socket.
    pub(crate) fn start(args: &[&OsStr], dir: &Path) -> io::Result<bool> {
        let (mut parent, child) = UnixStream::pair()?;
        parent.set_read_timeout(Some(LIMIT))?;
        let mut process = super::super::start_detached(
            args,
            &[(OsStr::new(VARIABLE), OsStr::new("stdin"))],
            dir,
            OwnedFd::from(child).into(),
        )?;
        let mut ready = [0];
        let read = parent.read(&mut ready);
        // Reap a child that exited during startup. A running sweep outlives this command.
        process.try_wait()?;
        Ok(read? == 1 && ready == [1])
    }

    pub(crate) fn acknowledge(endpoint: &OsStr, started: bool) -> io::Result<()> {
        if endpoint != "stdin" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid sweep startup socket",
            ));
        }
        let mut parent = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
        parent.write_all(&[u8::from(started)])
    }
}

#[cfg(windows)]
mod native {
    use super::{LIMIT, OsStr, Path, VARIABLE, io};
    use std::{
        os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0},
        System::Threading::{CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForMultipleObjects},
    };

    fn name(id: &str) -> Vec<u16> {
        format!("Local\\subrosa-gc-{id}").encode_utf16().chain([0]).collect()
    }

    fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the caller supplies a newly opened event handle.
        #[expect(unsafe_code, reason = "takes ownership of a Windows event")]
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    /// An event signals success. The process handle signals an early exit.
    pub(crate) fn start(args: &[&OsStr], dir: &Path) -> io::Result<bool> {
        let id = crate::sys::fs::operation_id();
        // SAFETY: the event uses the process security descriptor and a terminated name.
        #[expect(unsafe_code, reason = "creates a Windows event")]
        let event = owned(unsafe { CreateEventW(ptr::null(), 1, 0, name(&id).as_ptr()) })?;
        let child = super::super::detach(args, &[(OsStr::new(VARIABLE), OsStr::new(&id))], dir)?;
        let handles = [event.as_raw_handle(), child.as_raw_handle()];
        // SAFETY: both handles live through the bounded wait.
        #[expect(unsafe_code, reason = "waits for a Windows event or the child process")]
        let result = unsafe {
            WaitForMultipleObjects(
                2,
                handles.as_ptr(),
                0,
                u32::try_from(LIMIT.as_millis()).unwrap_or(u32::MAX - 1),
            )
        };
        match result {
            WAIT_FAILED => Err(io::Error::last_os_error()),
            result => Ok(result == WAIT_OBJECT_0),
        }
    }

    pub(crate) fn acknowledge(endpoint: &OsStr, started: bool) -> io::Result<()> {
        let id = endpoint
            .to_str()
            .filter(|id| !id.is_empty() && id.len() <= 96 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid sweep startup event"))?;
        if started {
            // SAFETY: the name is terminated. The owned event lives through SetEvent.
            #[expect(unsafe_code, reason = "signals a Windows event")]
            unsafe {
                let event = owned(OpenEventW(EVENT_MODIFY_STATE, 0, name(id).as_ptr()))?;
                if SetEvent(event.as_raw_handle()) == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok(())
    }
}
