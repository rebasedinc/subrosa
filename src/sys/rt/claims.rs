//! Native invocation-claim waits. Helpers hold no file-worker slot and no CPU token.

use std::{
    future::{Future, poll_fn},
    io,
    pin::{Pin, pin},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::Poll,
    time::Duration,
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};

use super::Context;
use crate::sys::fs;

/// Native claim capacity of one scheduler. Sealed actions return capacity while retaining their locks.
#[derive(Debug)]
pub(crate) struct Claims(Arc<Semaphore>);

/// A primary invocation lock, separate from active-claim capacity.
#[derive(Clone, Debug)]
pub(crate) struct Lease {
    _lock: Arc<fs::Lock>,
}

impl Lease {
    /// Takes ownership of an acquired primary lock.
    pub(crate) fn new(lock: fs::Lock) -> Self {
        Self { _lock: Arc::new(lock) }
    }
}

/// An invocation lock, retained through publication, and its active-claim capacity.
#[derive(Debug)]
pub(crate) struct Claim<T = Lease> {
    _held: T,
    capacity: Option<OwnedSemaphorePermit>,
}

/// Native work that completed, or the owned continuation that waits in the kernel.
pub(crate) enum Acquisition<T, W> {
    Ready(T),
    Wait(W),
}

/// Owns a native helper until its join, including while the runtime unwinds.
struct Waiter {
    thread: Option<std::thread::JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
}

impl Waiter {
    fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(std::thread::JoinHandle::is_finished)
    }

    fn stop(&self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = &self.thread {
            fs::interrupt_lock(thread);
        }
    }

    fn join(&mut self) -> std::thread::Result<()> {
        self.thread.take().expect("an unjoined waiter has its thread").join()
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        if self.thread.is_some() {
            while !self.finished() {
                self.stop();
                std::thread::sleep(Duration::from_millis(1));
            }
            // Drop has no waiter to receive a panic after cancellation.
            drop(self.join());
        }
    }
}

impl<T> Claim<T> {
    pub(crate) const fn held(&self) -> &T {
        &self._held
    }

    /// Takes the state and returns active-claim capacity.
    pub(crate) fn into_inner(self) -> T {
        self._held
    }

    /// Returns active-claim capacity while this sealed action waits for its producers. Its lock stays held.
    pub(crate) fn park(&mut self) {
        self.capacity = None;
    }
}

impl Claims {
    /// Bounds active claims by the operation's job count.
    pub(crate) fn new(jobs: usize) -> Self {
        Self(Arc::new(Semaphore::new(jobs)))
    }

    /// Starts a claim when capacity is free. `open` owns the store's file creation policy.
    /// A stopped action waits for native cleanup before this future returns. Drop also requests cleanup.
    pub(crate) fn take<'r, F, S>(
        &self,
        runtime: &'r Context,
        open: F,
        stop: S,
    ) -> Option<impl Future<Output = io::Result<Claim>> + use<'r, F, S>>
    where
        F: FnOnce() -> io::Result<fs::LockFile> + Send + 'static,
        S: Future<Output = ()> + 'r,
    {
        self.work(
            runtime,
            move || {
                let mut lock = open()?;
                match lock.take(fs::try_lock) {
                    Ok(()) => Ok(Acquisition::Ready(Lease::new(lock.into_lock()))),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        Ok(Acquisition::Wait(move |cancel: &AtomicBool| {
                            lock.take(|file| fs::waited(file, cancel, fs::wait_lock))?;
                            Ok(Lease::new(lock.into_lock()))
                        }))
                    }
                    Err(error) => Err(error),
                }
            },
            stop,
        )
    }

    /// Admits native work, then retains its state through publication.
    pub(crate) fn work<'r, T, F, W, S>(
        &self,
        runtime: &'r Context,
        open: F,
        stop: S,
    ) -> Option<impl Future<Output = io::Result<Claim<T>>> + use<'r, T, F, W, S>>
    where
        T: Send + 'static,
        F: FnOnce() -> io::Result<Acquisition<T, W>> + Send + 'static,
        W: FnOnce(&AtomicBool) -> io::Result<T> + Send + 'static,
        S: Future<Output = ()> + 'r,
    {
        let capacity = Arc::clone(&self.0).try_acquire_owned().ok()?;
        Some(async move {
            let mut stop = pin!(stop);
            let (acquisition, capacity) = runtime
                .blocking(0, move || {
                    let acquisition = open()?;
                    Ok::<_, io::Error>((acquisition, capacity))
                })
                .await?;
            if poll_fn(|cx| Poll::Ready(stop.as_mut().poll(cx).is_ready())).await {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let wait = match acquisition {
                Acquisition::Ready(held) => {
                    return Ok(Claim {
                        _held: held,
                        capacity: Some(capacity),
                    });
                }
                Acquisition::Wait(wait) => wait,
            };
            #[cfg(unix)]
            fs::lock_interrupts()?;
            if super::interrupt::arrived() {
                super::yield_now().await;
            }
            let cancel = Arc::new(AtomicBool::new(false));
            let cancelled = Arc::clone(&cancel);
            let (finished, mut result) = oneshot::channel();
            let running = runtime.jobs.start();
            let worker = super::io_thread().name("sr-claim".to_owned()).spawn(move || {
                let answer = wait(&cancelled);
                // A cancelled caller can leave before the waiter takes a lock. The send then drops the lock.
                drop(finished.send(answer));
            })?;
            let mut worker = Waiter {
                thread: Some(worker),
                cancel,
            };
            let (stopping, mut stopped) = oneshot::channel::<()>();
            let (deliver, mut delivered) = oneshot::channel();
            drop(runtime.handle.spawn(async move {
                let answer = poll_fn(|cx| {
                    if let Poll::Ready(answer) = Pin::new(&mut result).poll(cx) {
                        return Poll::Ready(Some(answer));
                    }
                    Pin::new(&mut stopped).poll(cx).map(|_| None)
                })
                .await;
                if answer.is_none() {
                    worker.stop();
                }
                while !worker.finished() {
                    if answer.is_none() {
                        worker.stop();
                    }
                    super::sleep(Duration::from_millis(1)).await;
                }
                let joined = worker.join();
                drop(result);
                let answer = joined.map(|()| {
                    let answer = match answer {
                        Some(answer) => answer.expect("a completed waiter sends its result"),
                        None => Err(io::ErrorKind::Interrupted.into()),
                    };
                    answer.map(|file| Claim {
                        _held: file,
                        capacity: Some(capacity),
                    })
                });
                // The caller can abandon its claim. The send then releases its lock and capacity.
                drop(deliver.send(answer));
                drop(running);
            }));
            let mut stopping = Some(stopping);
            let answer = poll_fn(|cx| {
                if let Poll::Ready(answer) = Pin::new(&mut delivered).poll(cx) {
                    return Poll::Ready(answer);
                }
                if stopping.is_some() && stop.as_mut().poll(cx).is_ready() {
                    stopping.take();
                }
                Poll::Pending
            })
            .await
            .expect("the native wait monitor returns its result");
            drop(stopping);
            answer.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }
}
