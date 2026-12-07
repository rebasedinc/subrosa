//! Overlapped I/O on the parent ends of child pipes. Windows dispatches completions on its system thread pool.

use std::{
    io,
    ops::Range,
    os::windows::io::AsRawHandle,
    pin::Pin,
    ptr,
    task::{Context, Poll, ready},
};

use tokio::{
    io::{AsyncRead, ReadBuf},
    sync::oneshot,
};
use windows_sys::Win32::{
    Foundation::{ERROR_BROKEN_PIPE, ERROR_IO_PENDING, RtlNtStatusToDosError},
    Storage::FileSystem::{ReadFile, WriteFile},
    System::IO::{BindIoCompletionCallback, CancelIoEx, OVERLAPPED},
};

type Reply = (Vec<u8>, io::Result<usize>);

/// The first field points back to this allocation in the completion callback.
#[repr(C)]
struct Transfer {
    operation: OVERLAPPED,
    bytes: Vec<u8>,
    reply: oneshot::Sender<Reply>,
}

/// Returns the allocation to the pipe, or frees it if the caller dropped the pipe.
///
/// # Safety
///
/// `operation` must name a submitted transfer. Windows calls this function once after it releases the buffer.
#[expect(unsafe_code, reason = "Windows invokes this completion function")]
unsafe extern "system" fn completed(status: u32, size: u32, operation: *mut OVERLAPPED) {
    // SAFETY: the first field has the address of the box that submit transferred to Windows.
    let transfer = unsafe { Box::from_raw(operation.cast::<Transfer>()) };
    let result = match status {
        0 => Ok(size as usize),
        status => {
            // SAFETY: the thread pool gives the native status of the transfer. The conversion takes it by value.
            let error = unsafe { RtlNtStatusToDosError(status.cast_signed()) };
            Err(io::Error::from_raw_os_error(error.cast_signed()))
        }
    };
    // A dropped pipe needs no reply. Dropping the reply releases its buffer.
    drop(transfer.reply.send((transfer.bytes, result)));
}

/// The pinned standard library creates an overlapped parent handle and a synchronous child handle.
/// Each parent handle has at most one transfer and one 16 KiB buffer.
pub(in crate::sys) struct Pipe<T: AsRawHandle> {
    handle: T,
    bound: bool,
    pending: Option<oneshot::Receiver<Reply>>,
    bytes: Vec<u8>,
    unread: Range<usize>,
}

impl<T: AsRawHandle> Pipe<T> {
    pub(in crate::sys) fn new(handle: T) -> Self {
        Self {
            handle,
            bound: false,
            pending: None,
            bytes: Vec::new(),
            unread: 0..0,
        }
    }

    #[expect(unsafe_code, reason = "Windows owns the boxed transfer until its completion")]
    fn submit(&mut self, limit: usize, input: Option<&[u8]>) -> io::Result<oneshot::Receiver<Reply>> {
        let handle = self.handle.as_raw_handle();
        if !self.bound {
            // SAFETY: the pipe owns this handle. Its first transfer binds the callback before submission.
            if unsafe { BindIoCompletionCallback(handle, Some(completed), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            self.bound = true;
        }
        let size = u32::try_from(limit).unwrap_or(u32::MAX).min(16 << 10);
        let mut bytes = std::mem::take(&mut self.bytes);
        bytes.resize(size as usize, 0);
        if let Some(input) = input {
            bytes.copy_from_slice(&input[..size as usize]);
        }
        let (reply, pending) = oneshot::channel();
        let mut transfer = Box::new(Transfer {
            operation: OVERLAPPED::default(),
            bytes,
            reply,
        });
        let buffer = transfer.bytes.as_mut_ptr();
        let operation = Box::into_raw(transfer).cast::<OVERLAPPED>();
        // SAFETY: the box and its buffer keep their addresses until the callback. No other transfer uses them.
        let sent = unsafe {
            if input.is_some() {
                WriteFile(handle, buffer, size, ptr::null_mut(), operation)
            } else {
                ReadFile(handle, buffer, size, ptr::null_mut(), operation)
            }
        };
        if sent == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING.cast_signed()) {
                // SAFETY: an immediate failure queues no callback. The caller still owns this box.
                self.bytes = unsafe { Box::from_raw(operation.cast::<Transfer>()) }.bytes;
                return Err(error);
            }
        }
        Ok(pending)
    }

    fn transfer(&mut self, cx: &mut Context<'_>, size: usize, input: Option<&[u8]>) -> Poll<io::Result<usize>> {
        if self.pending.is_none() {
            self.pending = Some(self.submit(size, input)?);
        }
        let pending = self.pending.as_mut().expect("submitted transfer has its receiver");
        let reply = ready!(Pin::new(pending).poll(cx));
        self.pending = None;
        let (bytes, result) = reply.map_err(io::Error::other)?;
        self.bytes = bytes;
        Poll::Ready(result)
    }

    pub(in crate::sys::process) fn poll_write(
        &mut self,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.transfer(cx, bytes.len(), Some(bytes))
    }
}

impl<T: AsRawHandle + Unpin> AsyncRead for Pipe<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if output.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if self.unread.is_empty() {
            match ready!(self.transfer(cx, output.remaining(), None)) {
                Ok(size) => self.unread = 0..size,
                Err(error) if error.raw_os_error() == Some(ERROR_BROKEN_PIPE.cast_signed()) => {
                    return Poll::Ready(Ok(()));
                }
                Err(error) => return Poll::Ready(Err(error)),
            }
        }
        let size = output.remaining().min(self.unread.len());
        output.put_slice(&self.bytes[self.unread.start..self.unread.start + size]);
        self.unread.start += size;
        Poll::Ready(Ok(()))
    }
}

impl<T: AsRawHandle> Drop for Pipe<T> {
    fn drop(&mut self) {
        if self.pending.is_some() {
            // SAFETY: only this pipe submits work on this handle. A completed transfer needs no cancellation.
            #[expect(unsafe_code, reason = "the callback retains the transfer through cancellation")]
            unsafe {
                CancelIoEx(self.handle.as_raw_handle(), ptr::null());
            }
        }
    }
}
