//! Captured flush batches. One native worker serializes filesystem flushes.

use super::{Event, host};
use crate::{
    digest::B3,
    format::{
        admission::{self, Message},
        state::{Decoder, Persist},
    },
    sys::{
        fs::{Lock, PendingFlush},
        rt,
    },
};
use std::{
    fs,
    io::{self, Read, Write},
    path::PathBuf,
    sync::{Arc, mpsc},
    thread::JoinHandle,
};

#[derive(Debug)]
pub(super) struct Journal {
    filesystem: [u64; 2],
    path: PathBuf,
    mark: PendingFlush,
}

impl Journal {
    /// The journal precedes acknowledgement. A restarted service can adopt each acknowledged mark. Gives none for a
    /// mark whose directory is gone. That mark needs no flush and no journal, so the service acknowledges its handoff.
    /// This rests on one invariant: the mark of an operation that hands off goes only when no flush of
    /// it remains. A batch removes a mark after its flush (`PendingFlush::batch`). A sweep removes only the mark of an
    /// earlier boot whose lock is free (`store::gc`). The client holds the lock of a mark of this boot through its
    /// handoff. A client removes its own mark only when it hands nothing off (`store::Operation::end`). The owner of a
    /// store can remove the store, and then no file of the mark is there to flush. A mark that is there and does not
    /// open is a failure, as before. So is a path that is not absolute. The service cannot find its mark, and a
    /// relative path that names nothing must not count as gone.
    pub(super) fn open(
        namespace: &host::Namespace,
        bytes: Vec<u8>,
        filesystem: [u64; 2],
        budget: rt::Budget,
    ) -> io::Result<Option<Self>> {
        let mut decoder = Decoder::new(&bytes);
        let mark = PathBuf::decode(&mut decoder)
            .filter(|_| decoder.rest().is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the flush mark path is invalid"))?;
        if !mark.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the flush mark path is not absolute",
            ));
        }
        let held = match PendingFlush::open(mark.clone(), filesystem, budget) {
            Ok(held) => held,
            Err(error) if error.kind() == io::ErrorKind::NotFound && matches!(mark.try_exists(), Ok(false)) => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let name = pending(&bytes);
        let mut file = namespace.file(&name)?;
        let record = admission::write(&Message::Flush(1, bytes, filesystem))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the flush handoff exceeds its bound"))?;
        file.set_len(0)?;
        file.write_all(&record)?;
        Ok(Some(Self {
            filesystem,
            path: namespace.dir.join(name),
            mark: held,
        }))
    }
}

/// The name of the pending record of the handoff of the mark path `bytes`.
fn pending(bytes: &[u8]) -> String {
    format!("flush-{}.pending", B3::of(bytes).hex().digits(64))
}

#[derive(Debug)]
pub(super) struct Flushes {
    waiting: Vec<Journal>,
    /// Each journal of a batch that failed. Each one flushes alone, so neither one journal nor the size of a batch
    /// fails another journal again.
    alone: Vec<Journal>,
    /// The pending record of each journal of the batch that flushes now.
    flushing: Vec<PathBuf>,
    send: Option<mpsc::SyncSender<Vec<Journal>>>,
    thread: Option<JoinHandle<()>>,
}

impl Flushes {
    pub(super) fn new(namespace: &host::Namespace, events: Arc<rt::Sender<Event>>) -> io::Result<Self> {
        let (send, batches) = mpsc::sync_channel::<Vec<Journal>>(1);
        let namespace = namespace.clone();
        let thread = rt::io_thread().name("sr-flush".to_owned()).spawn(move || {
            for batch in batches {
                let result = (|| {
                    let turn = namespace.file("turnstile.lock")?;
                    turn.lock_shared()?;
                    let turn = Lock::from(turn);
                    let gate = namespace.file("machine.lock")?;
                    gate.lock_shared()?;
                    let _gate = Lock::from(gate);
                    drop(turn);
                    PendingFlush::batch(batch.iter().map(|journal| &journal.mark))?;
                    // A record that is gone is removed. So a batch that failed once after it
                    // removed a record does not fail again at that record, with each later journal.
                    for journal in &batch {
                        match fs::remove_file(&journal.path) {
                            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                            _ => {}
                        }
                    }
                    Ok(())
                })();
                if let Err(error) = &result {
                    let diagnostic =
                        crate::diagnostic::Diagnostic::error("SR5023", format!("cannot flush store batch: {error}"));
                    let _status = crate::cli::error(&[], &diagnostic);
                }
                if !events.send(Event::Flushed(batch, result)) {
                    break;
                }
            }
        })?;
        Ok(Self {
            waiting: Vec::new(),
            alone: Vec::new(),
            flushing: Vec::new(),
            send: Some(send),
            thread: Some(thread),
        })
    }

    pub(super) fn recover(&mut self, namespace: &host::Namespace, budget: &rt::Budget) -> io::Result<()> {
        for entry in fs::read_dir(&namespace.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.starts_with("flush-") || !name.ends_with(".pending") {
                continue;
            }
            let mut bytes = Vec::new();
            namespace
                .file(name)?
                .take(admission::MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            let Some(Message::Flush(_, mark, filesystem)) = admission::read(&bytes) else {
                fs::remove_file(entry.path())?;
                continue;
            };
            // A record whose mark is gone, or lacks a file, has no flush that this service can run. The record goes.
            let journal = match Journal::open(namespace, mark, filesystem, budget.clone()) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                opened => opened?,
            };
            match journal {
                Some(journal) => self.waiting.push(journal),
                None => fs::remove_file(entry.path())?,
            }
        }
        Ok(())
    }

    /// Whether this service holds the handoff of the mark path `bytes`, with the lock of its operation. The journal is
    /// in a batch that waits or that flushes now. A client whose service ended before its answer hands
    /// off again. The next service holds that handoff from its start when the pending record was there. A second
    /// journal would fail on Windows, where this service holds byte 1 of the operation lock.
    pub(super) fn holds(&self, namespace: &host::Namespace, bytes: &[u8]) -> bool {
        let path = namespace.dir.join(pending(bytes));
        self.flushing.contains(&path) || (self.waiting.iter().chain(&self.alone)).any(|held| held.path == path)
    }

    /// Takes a journal that this service does not hold yet ([`Flushes::holds`]).
    pub(super) fn push(&mut self, journal: Journal) {
        self.waiting.push(journal);
    }

    /// The journals of `batch` that this service lets go, with the lock of each operation. Each journal of a batch of
    /// more than one that failed flushes again alone. A journal that fails alone goes: its mark and its pending record
    /// stay, and the next service flushes it ([`Flushes::recover`]).
    pub(super) fn ended(&mut self, mut batch: Vec<Journal>, result: &io::Result<()>) -> Vec<Journal> {
        self.flushing.clear();
        if result.is_err() && batch.len() > 1 {
            self.alone.append(&mut batch);
        }
        batch
    }

    pub(super) fn idle(&self) -> bool {
        self.flushing.is_empty() && self.waiting.is_empty() && self.alone.is_empty()
    }

    pub(super) fn start(&mut self) -> io::Result<()> {
        if !self.flushing.is_empty() {
            return Ok(());
        }
        let batch = match (self.alone.pop(), self.waiting.first()) {
            (Some(journal), _) => vec![journal],
            (None, Some(first)) => {
                let filesystem = first.filesystem;
                let (batch, later) = std::mem::take(&mut self.waiting)
                    .into_iter()
                    .partition(|journal| journal.filesystem == filesystem);
                self.waiting = later;
                batch
            }
            (None, None) => return Ok(()),
        };
        self.flushing = batch.iter().map(|journal| journal.path.clone()).collect();
        self.send
            .as_ref()
            .expect("a running flush owner has its worker")
            .send(batch)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the filesystem flush worker ends"))
    }
}

impl Drop for Flushes {
    fn drop(&mut self) {
        self.send.take();
        if let Some(thread) = self.thread.take() {
            // Drop waits for the helper to end. It has no caller for a panic.
            drop(thread.join());
        }
    }
}
