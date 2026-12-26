//! Replayable request bodies. A file worker reads a staged file only when a sender needs its next bytes.

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    sync::Arc,
};

use super::Body;
use crate::sys::rt::{self, Mutex};

/// One file read supplies up to eight 16 KiB socket sends.
const WINDOW: usize = 128 << 10;

/// The body of one request: bytes in memory, and then a staged file.
#[derive(Clone, Debug)]
pub struct Payload {
    pub(super) head: Body,
    pub(super) file: Option<Arc<Staged>>,
}

impl From<Body> for Payload {
    fn from(head: Body) -> Self {
        Self { head, file: None }
    }
}

impl Payload {
    pub(super) fn len(&self) -> usize {
        self.head.len() + self.file.as_ref().map_or(0, |file| file.length)
    }

    /// Gives up to `limit` bytes at `at`. A pending read wakes the network driver after the file worker completes it.
    pub(super) fn part(&self, at: usize, limit: usize, send: impl FnOnce(&[u8])) -> Option<usize> {
        let give = |bytes: &[u8]| {
            let n = bytes.len().min(limit);
            send(&bytes[..n]);
            Some(n)
        };
        if at < self.head.len() {
            return give(&self.head[at..]);
        }
        if at == self.len() {
            return give(&[]);
        }
        let file = self.file.as_ref()?;
        let offset = at - self.head.len();
        let mut window = file.window.lock();
        let bytes = window.bytes.as_ref()?;
        if let Some(part) = offset.checked_sub(window.start).and_then(|i| bytes.get(i..))
            && !part.is_empty()
        {
            return give(part);
        }
        if let Some(bytes) = window.bytes.take() {
            // One buffer bounds the queue to one read. A dropped receiver has already canceled the upload.
            file.read.send((offset, bytes));
        }
        None
    }
}

/// The sender lends its only buffer to the file worker. A retried stream can request an earlier offset.
#[derive(Debug)]
pub(super) struct Staged {
    length: usize,
    read: rt::Sender<(usize, Vec<u8>)>,
    window: Mutex<Window>,
}

#[derive(Debug)]
struct Window {
    start: usize,
    bytes: Option<Vec<u8>>,
}

impl Staged {
    pub(super) fn new(length: usize) -> (Arc<Self>, rt::Receiver<(usize, Vec<u8>)>) {
        let (read, ranges) = rt::channel();
        let window = Mutex::new(Window {
            start: 0,
            bytes: Some(Vec::new()),
        });
        (Arc::new(Self { length, read, window }), ranges)
    }

    /// Reads the ranges the network thread requests. The response ends this future on success or cancellation.
    pub(super) async fn serve(
        self: Arc<Self>,
        runtime: &rt::Context,
        mut file: File,
        mut ranges: rt::Receiver<(usize, Vec<u8>)>,
        wake: impl Fn(),
    ) -> io::Error {
        let mut position = 0;
        while let Some((offset, mut bytes)) = ranges.next().await {
            let count = WINDOW.min(self.length - offset);
            let (next, bytes, result) = runtime
                .blocking(WINDOW, move || {
                    let result = (|| {
                        if offset != position {
                            file.seek(SeekFrom::Start(offset as u64))?;
                        }
                        bytes.resize(count, 0);
                        file.read_exact(&mut bytes)
                    })();
                    (file, bytes, result)
                })
                .await;
            if let Err(error) = result {
                return error;
            }
            file = next;
            position = offset + count;
            *self.window.lock() = Window {
                start: offset,
                bytes: Some(bytes),
            };
            wake();
        }
        io::ErrorKind::BrokenPipe.into()
    }
}
