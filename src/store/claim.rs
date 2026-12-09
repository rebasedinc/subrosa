//! One native claim and its provisional metadata.

use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    sync::{Arc, Weak, atomic::AtomicBool},
};

use super::Store;
use crate::{
    digest::B3,
    format::claim::{self, Metadata},
    sys::{
        fs::{self, At},
        rt::{Acquisition, Lease, Mutex},
    },
};

/// The invocation lock and the publisher that it owns through publication.
#[derive(Debug)]
pub(crate) struct Held {
    primary: Lease,
    publisher: Arc<Publisher>,
}

/// The metadata gate. A weak reference lets the scheduler publish while the run owns its claim.
#[derive(Debug)]
pub(crate) struct Publisher(Mutex<Option<fs::Lock>>);

impl Acquired {
    pub(crate) fn publisher(&self) -> Weak<Publisher> {
        match self {
            Self::Held(held) => Arc::downgrade(&held.publisher),
            Self::Offered(_) => Weak::new(),
        }
    }

    /// The invocation lock, which the paying token also retains through native cleanup.
    pub(crate) fn lease(&self) -> Option<Lease> {
        match self {
            Self::Held(held) => Some(held.primary.clone()),
            Self::Offered(_) => None,
        }
    }
}

impl Publisher {
    /// Writes metadata once, then releases its gate. Failure also releases the gate.
    pub(crate) fn publish(&self, metadata: &Metadata) -> io::Result<()> {
        let gate = self.0.lock().take();
        if let Some(gate) = gate {
            let mut file: &File = &gate;
            file.rewind()?;
            file.set_len(0)?;
            file.write_all(&claim::write(metadata))?;
        }
        Ok(())
    }
}

/// The first acquisition holds the invocation, or offers metadata and ends its native wait.
#[derive(Debug)]
pub(crate) enum Acquired {
    Held(Held),
    Offered(fs::Lock),
}

/// Where native acquisition waits.
enum Stage {
    Acquire,
    Read,
    Hold,
}

struct Waiting {
    primary: Option<fs::LockFile>,
    metadata: Option<fs::LockFile>,
    stage: Stage,
    offer: bool,
}

impl Store {
    /// Opens an invocation and its metadata gate. Metadata remains provisional until the full result validates.
    pub(crate) fn pipeline_claim(
        &self,
        invocation: &B3,
        offer: bool,
    ) -> io::Result<Acquisition<Acquired, impl FnOnce(&AtomicBool) -> io::Result<Acquired> + Send + 'static + use<>>>
    {
        let primary = self.open_claim(invocation)?;
        let path = self
            .root()
            .join("locks-v1")
            .join(format!("metadata-{}.lock", invocation.hex().digits(64)));
        let mut waiting = Waiting {
            primary: Some(primary),
            metadata: Some(fs::LockFile::at(&path).at(&path)?),
            stage: Stage::Acquire,
            offer,
        };
        Ok(match waiting.advance(None)? {
            Some(held) => Acquisition::Ready(held),
            None => Acquisition::Wait(move |cancel: &AtomicBool| {
                waiting
                    .advance(Some(cancel))?
                    .ok_or_else(|| io::Error::other("a native claim remains pending"))
            }),
        })
    }
}

impl Waiting {
    fn advance(&mut self, cancel: Option<&AtomicBool>) -> io::Result<Option<Acquired>> {
        loop {
            match self.stage {
                Stage::Acquire => {
                    let stop = if self.offer { None } else { cancel };
                    if take(&mut self.primary, false, stop)? {
                        self.stage = Stage::Hold;
                    } else if self.offer {
                        self.stage = Stage::Read;
                    } else {
                        return Ok(None);
                    }
                }
                Stage::Read => {
                    if !take(&mut self.metadata, true, cancel)? {
                        return Ok(None);
                    }
                    return Ok(Some(Acquired::Offered(
                        self.metadata
                            .take()
                            .expect("a reader holds its metadata gate")
                            .into_lock(),
                    )));
                }
                Stage::Hold => {
                    if !take(&mut self.metadata, false, cancel)? {
                        return Ok(None);
                    }
                    return Ok(Some(Acquired::Held(Held {
                        primary: Lease::new(
                            self.primary
                                .take()
                                .expect("a holder owns its invocation lock")
                                .into_lock(),
                        ),
                        publisher: Arc::new(Publisher(Mutex::new(self.metadata.take().map(fs::LockFile::into_lock)))),
                    })));
                }
            }
        }
    }
}

/// Takes a gate without polling. A blocking acquisition returns only after success or cancellation.
fn take(slot: &mut Option<fs::LockFile>, shared: bool, cancel: Option<&AtomicBool>) -> io::Result<bool> {
    let mut lock = slot.take().expect("a pending claim owns each gate that it needs");
    if let Some(cancel) = cancel {
        match shared {
            true => lock.take(|file| fs::waited(file, cancel, File::lock_shared))?,
            false => lock.take(|file| fs::waited(file, cancel, fs::wait_lock))?,
        }
        *slot = Some(lock);
        return Ok(true);
    }
    let taken = match match shared {
        true => lock.take(|file| file.try_lock_shared().map_err(io::Error::from)),
        false => lock.take(fs::try_lock),
    } {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
        Err(error) => return Err(error),
    };
    *slot = Some(lock);
    Ok(taken)
}

/// Reads an offered record while its shared metadata gate remains held.
pub(crate) fn offered(gate: fs::Lock) -> io::Result<Option<Metadata>> {
    let mut bytes = Vec::new();
    let mut file: &File = &gate;
    file.rewind()?;
    file.take((claim::MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    Ok(claim::read(&bytes))
}

/// Retains verified offered metadata before a holder can remove its output directory.
/// A missing source or a changed digest gives no offer. Other I/O errors retain their normal store error.
pub(crate) fn accept(
    store: &Store,
    operation: &super::Operation,
    gate: fs::Lock,
) -> io::Result<Option<(String, Metadata)>> {
    let Some(metadata) = offered(gate)? else {
        return Ok(None);
    };
    Ok(operation.metadata(store, &metadata)?.map(|dir| (dir, metadata)))
}

impl super::Operation {
    /// Shares one verified immutable copy. Each consumer pins its directory through its active operation.
    fn metadata(&self, store: &Store, metadata: &Metadata) -> io::Result<Option<String>> {
        let dir = format!("out/{}", metadata_name(&metadata.digest, &metadata.name));
        let shared = store.path(&dir);
        let published = shared.join(&metadata.name);
        store.hold(&shared);
        let produced = store.path(&metadata.dir);
        let source = produced.join(&metadata.name);
        store.hold(&produced);
        let mut claim = store.open_claim(&B3::of(dir.as_bytes()))?;
        claim.take(fs::wait_lock)?;
        match fs::digest(&published) {
            Ok(digest) if digest == metadata.digest => {
                let attributes = std::fs::metadata(&published)?;
                if !attributes.permissions().readonly() {
                    fs::protect(&published, &attributes, false)?;
                }
                return Ok(Some(dir));
            }
            Ok(_) => fs::remove_protected(&published)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let target = self.file("metadata");
        let copy = target.join(&metadata.name);
        match fs::materialize(&source, &copy, None) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A missing source makes this a cache miss. The operation owns any temporary files that remain.
                drop(fs::remove_protected(&target));
                return Ok(None);
            }
            result => result?,
        }
        if fs::digest(&copy)? != metadata.digest {
            // A mismatch makes this a cache miss. Cleanup of the operation also owns this directory.
            drop(fs::remove_protected(&target));
            return Ok(None);
        }
        super::publish_file(&copy, &published)?;
        fs::protect(&published, &std::fs::metadata(&published)?, false)?;
        fs::settle(&shared)?;
        std::fs::remove_dir(&target)?;
        Ok(Some(dir))
    }
}

/// The bounded directory name of one metadata payload and file name.
pub(super) fn metadata_name(digest: &B3, name: &str) -> String {
    let mut key = crate::digest::B3Stream::default();
    for part in [&b"sr-metadata-v1\0"[..], digest.as_bytes(), name.as_bytes()] {
        key.update(part);
    }
    format!("{}{}", key.digest().hex().digits(32), super::METADATA)
}
