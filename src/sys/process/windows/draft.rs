//! The source of one private editor compile. A save breaks its filter lock and stops the compiler.

use std::{
    cell::UnsafeCell,
    fs::File,
    future::{Future, poll_fn},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    pin::pin,
    ptr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{
        ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, GetLastError, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Storage::FileSystem::{
        CREATEFILE2_EXTENDED_PARAMETERS, CreateFile2, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_GUID,
    },
    System::{
        IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED},
        Threading::{CreateEventW, WaitForSingleObject},
    },
};

use crate::{
    format::trace::metadata::{DraftFile, DraftReader},
    sys::{fs, rt},
};

/// The observer, compiler, and trace consumer share one request for this source.
#[derive(Debug)]
pub(crate) struct DraftSource {
    pub(super) reader: DraftReader,
    saved: PathBuf,
    candidates: PathBuf,
    lease: OnceLock<rt::Claim>,
    pub(super) process: OnceLock<(u32, u64)>,
    verified: AtomicBool,
}

impl DraftSource {
    pub(crate) fn new(root: &Path, private: &Path, relative: &Path, source: DraftFile) -> Option<Arc<Self>> {
        let mut reader = DraftReader {
            source,
            logical: [0; 4096],
            saved: [0; 4096],
        };
        let saved = root.join(relative);
        let logical = fs::slashed_bytes(private);
        std::str::from_utf8(&logical).ok()?;
        if logical.len() >= reader.logical.len() {
            return None;
        }
        reader.logical[..logical.len()].copy_from_slice(&logical);
        let saved_wide = fs::verbatim(&saved);
        let mut units = saved_wide.as_os_str().encode_wide();
        for place in &mut reader.saved {
            let Some(unit) = units.next() else { break };
            *place = unit;
        }
        if reader.saved.last() != Some(&0) {
            return None;
        }
        Some(Arc::new(Self {
            reader,
            saved,
            candidates: root.join("target/candidates"),
            lease: OnceLock::new(),
            process: OnceLock::new(),
            verified: AtomicBool::new(false),
        }))
    }

    /// Waits up to thirty seconds for another editor that shares the source. Cancellation abandons the request.
    pub(crate) async fn prepare(
        self: &Arc<Self>,
        runtime: &rt::Context,
        stop: impl Future<Output = ()>,
    ) -> Option<Prepared> {
        let mut stop = pin!(async {
            drop(tokio::time::timeout(Duration::from_secs(30), stop).await);
        });
        let held = fs::DraftSources::claim(
            runtime,
            self.candidates.clone(),
            Some(self.reader.source.saved),
            stop.as_mut(),
        )
        .await
        .ok()?;
        let source = self.clone();
        let open = runtime.blocking(0, move || {
            let parent = source
                .saved
                .parent()
                .ok_or_else(|| io::Error::other("the source has no directory"))?;
            let leaf = source
                .saved
                .file_name()
                .ok_or_else(|| io::Error::other("the source has no name"))?;
            let directory = File::options()
                .access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(parent)?;
            // Network shares have no volume GUID. Resolve the local parent without opening the editor's file.
            let mut volume = [0u16; 4096];
            #[expect(unsafe_code, reason = "the volume GUID query excludes network shares")]
            // SAFETY: the live directory handle names the parent. The buffer holds 4096 native units.
            let mut len = unsafe {
                GetFinalPathNameByHandleW(directory.as_raw_handle(), volume.as_mut_ptr(), 4096, VOLUME_NAME_GUID)
            } as usize;
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            let separator = (volume.get(len.saturating_sub(1)) != Some(&92)).then_some(92);
            for unit in separator.into_iter().chain(leaf.encode_wide()).chain([0]) {
                *volume
                    .get_mut(len)
                    .ok_or_else(|| io::Error::other("the source volume path exceeds the trace limit"))? = unit;
                len += 1;
            }
            source
                .lease
                .set(held)
                .map_err(|_| io::Error::other("the source already has a compiler claim"))?;
            Ok(Prepared {
                source,
                name: volume[..len].into(),
            })
        });
        let mut open = pin!(open);
        poll_fn(|cx| {
            if stop.as_mut().poll(cx).is_ready() {
                Poll::Ready(None)
            } else {
                open.as_mut().poll(cx).map(Result::ok)
            }
        })
        .await
    }

    pub(crate) fn verified(&self) -> bool {
        self.verified.load(Ordering::Acquire)
    }

    pub(crate) fn matches(&self, process: (u32, u64), path: &str, volume: u64, file: [u8; 16], changed: i64) -> bool {
        let source = self.reader.source;
        self.verified()
            && self.process.get() == Some(&process)
            && source.saved.volume == volume
            && source.saved.file == file
            && source.changed == changed
            && self.names(path.as_bytes())
            && fs::document(&self.saved, false).ok() == Some((source.saved, changed))
            && fs::document(Path::new(path), false).ok() == Some((source.private, changed))
    }

    pub(crate) fn names(&self, path: &[u8]) -> bool {
        self.reader.logical.get(..path.len()) == Some(path) && self.reader.logical.get(path.len()) == Some(&0)
    }
}

/// The local volume name of the captured source. Process creation holds no handle to the saved file.
#[derive(Debug)]
pub(crate) struct Prepared {
    source: Arc<DraftSource>,
    name: Box<[u16]>,
}

/// Only the job owns the pending request. Its cleanup drains the request after the last compiler handle closes.
pub(super) struct Filter {
    source: Arc<DraftSource>,
    observer: File,
    event: OwnedHandle,
    request: Box<UnsafeCell<OVERLAPPED>>,
    cancelling: Option<bool>,
    broken: bool,
}

#[expect(
    unsafe_code,
    clippy::non_send_fields_in_send_ty,
    reason = "the kernel alone writes the stable request until the job drains its completion"
)]
// SAFETY: only Windows writes the pinned request until it signals the event. The job has the sole owner.
unsafe impl Send for Filter {}

impl std::fmt::Debug for Filter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Filter")
            .field("saved", &self.source.saved)
            .finish_non_exhaustive()
    }
}

impl Filter {
    /// Installs the filter before the suspended compiler starts. Its job retains the request from this point.
    #[expect(unsafe_code, reason = "the job owns the native overlapped filter request")]
    pub(super) fn request(prepared: Prepared) -> io::Result<Self> {
        // SAFETY: the new manual-reset event has no name. This owner closes it after completion.
        let raw = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateEventW returned a new owned handle.
        let event = unsafe { OwnedHandle::from_raw_handle(raw) };
        let request = Box::new(UnsafeCell::new(OVERLAPPED {
            hEvent: raw,
            ..OVERLAPPED::default()
        }));
        // A save can finish before the filter grant. The first query on the granted observer checks the captured identity and change time.
        const FILE_FLAG_OPEN_REQUIRING_OPLOCK: u32 = 0x0004_0000;
        let params = CREATEFILE2_EXTENDED_PARAMETERS {
            dwSize: u32::try_from(size_of::<CREATEFILE2_EXTENDED_PARAMETERS>()).map_err(io::Error::other)?,
            dwFileFlags: FILE_FLAG_OVERLAPPED | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_REQUIRING_OPLOCK,
            ..Default::default()
        };
        // SAFETY: the name has a trailing zero. The parameters describe one asynchronous attributes-only open.
        let raw = unsafe {
            CreateFile2(
                prepared.name.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                OPEN_EXISTING,
                &raw const params,
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateFile2 returned a new owned handle. Its first file operation must request the oplock.
        let observer = unsafe { File::from_raw_handle(raw) };
        // FSCTL_REQUEST_FILTER_OPLOCK takes no buffers. ERROR_IO_PENDING grants the lock.
        // SAFETY: the file, event and stable request remain live until the job drains the completion.
        let done = unsafe {
            DeviceIoControl(
                observer.as_raw_handle(),
                0x9005c,
                ptr::null(),
                0,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                request.get(),
            )
        };
        if done != 0 {
            return Err(io::Error::other(
                "the source filter completed before the compiler started",
            ));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_IO_PENDING.cast_signed()) {
            return Err(error);
        }
        Ok(Self {
            source: prepared.source,
            observer,
            event,
            request,
            cancelling: None,
            broken: false,
        })
    }

    /// The job owns the pending request before any further operation on the opened file.
    pub(super) fn source(&mut self) -> Option<Arc<DraftSource>> {
        let source = self.source.reader.source;
        self.broken |= fs::document_file(&self.observer).ok() != Some((source.saved, source.changed));
        (!self.changed()).then(|| Arc::clone(&self.source))
    }

    #[expect(unsafe_code, reason = "a zero-time wait checks the owned filter event")]
    fn event_state(&self) -> u32 {
        // SAFETY: this owner keeps the event live.
        unsafe { WaitForSingleObject(self.event.as_raw_handle(), 0) }
    }

    pub(super) fn changed(&mut self) -> bool {
        self.broken |= self.event_state() != WAIT_TIMEOUT;
        self.broken
    }

    /// Acknowledges a save only after the job is empty. The cleanup owner retains a cancelled request until completion.
    #[expect(
        unsafe_code,
        reason = "completion releases the kernel's borrow of the filter request"
    )]
    pub(super) fn drained(&mut self) -> bool {
        let file = self.observer.as_raw_handle();
        if self.cancelling.is_none() {
            self.changed();
            // SAFETY: the observer owns exactly this pending request.
            self.cancelling = Some(unsafe { CancelIoEx(file, self.request.get()) != 0 });
        }
        match self.event_state() {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return false,
            _ => {
                self.broken = true;
                return false;
            }
        }
        let mut bytes = 0;
        // SAFETY: the event signaled completion. The result function receives that same file and request.
        let completed = unsafe { GetOverlappedResult(file, self.request.get(), &raw mut bytes, 0) };
        let error = if completed == 0 {
            // SAFETY: the failed result supplies the status of this request on the current thread.
            unsafe { GetLastError() }
        } else {
            0
        };
        if error == ERROR_IO_INCOMPLETE {
            self.broken = true;
            return false;
        }
        let cancelled = error == ERROR_OPERATION_ABORTED;
        self.source.verified.store(
            !self.broken && self.cancelling == Some(true) && cancelled,
            Ordering::Release,
        );
        true
    }
}
