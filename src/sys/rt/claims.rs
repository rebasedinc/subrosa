//! Native invocation-claim waits. Helpers hold no file-worker slot and no CPU token.

use std::{
    future::Future,
    io,
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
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

/// The time that the first interrupt of a native wait has to end it. An interrupt that comes before the native call is
/// lost, so the owner sends another one, each time after twice the time.
const INTERRUPT: Duration = Duration::from_millis(1);

/// Owns a helper thread in a native wait until its join. Its drop ends the wait, also while the runtime unwinds.
#[derive(Debug)]
pub(super) struct Waiter {
    thread: Option<std::thread::JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    /// Closes when the work of the helper ends.
    ended: mpsc::Receiver<()>,
}

impl Waiter {
    /// Starts `work`, whose native wait ends after an interrupt that finds the flag set.
    pub(super) fn start(name: &str, work: impl FnOnce(&AtomicBool) + Send + 'static) -> io::Result<Self> {
        #[cfg(unix)]
        fs::lock_interrupts()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&cancel);
        let (ending, ended) = mpsc::channel();
        let thread = super::io_thread().name(name.to_owned()).spawn(move || {
            let _ending = ending;
            work(&cancelled);
        })?;
        Ok(Self {
            thread: Some(thread),
            cancel,
            ended,
        })
    }

    fn interrupt(&self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(thread) = &self.thread {
            fs::interrupt_lock(thread);
        }
    }

    /// Joins the helper, whose work ended.
    fn join(mut self) -> std::thread::Result<()> {
        self.thread.take().expect("an unjoined waiter has its thread").join()
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        let mut pause = INTERRUPT;
        while self.thread.is_some() {
            self.interrupt();
            if self.ended.recv_timeout(pause) != Err(mpsc::RecvTimeoutError::Timeout) {
                // Drop has no caller to receive a panic of the helper.
                drop(self.thread.take().map(std::thread::JoinHandle::join));
            }
            pause *= 2;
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
            if super::until(stop.as_mut(), std::future::ready(())).await.is_err() {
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
            if super::interrupt::arrived() {
                super::yield_now().await;
            }
            let (finished, mut result) = oneshot::channel();
            let running = runtime.jobs.start();
            let worker = Waiter::start("sr-claim", move |cancel| {
                // A cancelled caller can leave before the waiter takes a lock. The send then drops the lock.
                drop(finished.send(wait(cancel)));
            })?;
            let (stopping, stopped) = oneshot::channel::<()>();
            let (deliver, mut delivered) = oneshot::channel();
            drop(runtime.handle.spawn(async move {
                let answer = match super::until(stopped, &mut result).await {
                    Ok(answer) => answer,
                    Err(_) => {
                        let mut pause = INTERRUPT;
                        loop {
                            worker.interrupt();
                            // The lock of an answer that comes after the stop drops here.
                            if super::until(super::sleep(pause), &mut result).await.is_ok() {
                                break Ok(Err(io::ErrorKind::Interrupted.into()));
                            }
                            pause *= 2;
                        }
                    }
                };
                // The helper ends right after its answer.
                let answer = worker.join().map(|()| {
                    let held = answer.expect("a completed waiter sends its result")?;
                    Ok(Claim {
                        _held: held,
                        capacity: Some(capacity),
                    })
                });
                // The caller can abandon its claim. The send then releases its lock and capacity.
                drop(deliver.send(answer));
                drop(running);
            }));
            let answer = match super::until(stop, &mut delivered).await {
                Ok(answer) => answer,
                Err(()) => {
                    drop(stopping);
                    delivered.await
                }
            };
            answer
                .expect("the native wait monitor returns its result")
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }
}
