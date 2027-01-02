//! Concrete file effects. Each operation owns its path and buffers until its job returns.
//!
//! A dropped future removes interest only. Errors return unchanged from `sys::fs`.

use std::{
    borrow::Borrow,
    io,
    path::{Path, PathBuf},
};

use super::{BATCH, Batch, Bytes, Context, INLINE_BYTES, Mutex, Part, STAT_BATCH, WORKERS, interrupt, yield_now};
use crate::{
    digest::B3,
    model::hash::FastMap,
    sys::fs::{self, Metadata, Started, Tuple, Unsorted},
};

/// One command keeps the last stable digest for each path.
#[cfg(not(target_os = "macos"))]
pub(super) type Digests = std::sync::Arc<Mutex<FastMap<PathBuf, (Tuple, B3)>>>;

/// SDK paths can name the same file. Only one reader per device and inode needs to hash it.
/// Keep the original path to check access through any other name.
#[cfg(target_os = "macos")]
pub(super) type Digests = std::sync::Arc<Mutex<FastMap<(u64, u64), FileDigest>>>;

#[cfg(target_os = "macos")]
type FileDigest = std::sync::Arc<tokio::sync::Mutex<Option<(Tuple, PathBuf, B3)>>>;

#[cfg(target_os = "macos")]
fn file_digest(digests: &Digests, tuple: Tuple) -> Option<FileDigest> {
    (tuple.1 != 0).then(|| digests.lock().entry((tuple.0, tuple.1)).or_default().clone())
}

/// What reading a path found: its metadata, then its contents when it is a file.
pub(crate) type Read = io::Result<(Metadata, Option<Bytes>)>;

/// What listing a path found: its metadata, then its unsorted entries when it is a directory.
pub(crate) type Listing = io::Result<(Metadata, Option<Unsorted>)>;

impl Context {
    pub(crate) async fn metadata<P: Borrow<Path> + Send + 'static>(&self, path: P) -> (P, io::Result<Metadata>) {
        self.submit(&self.slots, "stat", true, move || {
            let metadata = fs::metadata(path.borrow());
            (path, metadata)
        })
        .await
    }

    /// The nearest entry at or above `path` that exists, and its metadata. `stat` is the metadata of `path`, which the
    /// caller has. `None` when no entry up to the top of the filesystem exists.
    pub(crate) async fn nearest<'p>(&self, path: &'p Path, stat: Option<Metadata>) -> Option<(&'p Path, Metadata)> {
        if let Some(stat) = stat {
            return Some((path, stat));
        }
        for dir in path.ancestors().skip(1) {
            if let Ok(stat) = self.metadata(dir.to_path_buf()).await.1 {
                return Some((dir, stat));
            }
        }
        None
    }

    /// Opens and reads `path` under input admission. During the inline turn, opens and
    /// metadata calls run on the root. Reads also run there for files at most [`INLINE_BYTES`]. A larger file, and a
    /// file that grows past that bound, reads on a file worker from the same open file into the same buffer.
    pub(crate) async fn read<P: Borrow<Path> + Send + 'static>(&self, path: P) -> (P, Read) {
        if interrupt::arrived() {
            yield_now().await;
        }
        let budget = self.buffers.clone();
        if !self.inline_lasts() {
            return self
                .submit(&self.slots, "read", false, move || {
                    let read = fs::read(path.borrow(), &budget);
                    (path, read)
                })
                .await;
        }
        match self.inline("read", || started(path, &budget)) {
            Ok(read) => read,
            Err((path, partial)) => {
                self.submit(&self.slots, "read", false, move || (path, partial.finish()))
                    .await
            }
        }
    }

    /// Lists `dir` under input admission.
    pub(crate) async fn list<P: Borrow<Path> + Send + 'static>(&self, dir: P) -> (P, Listing) {
        let budget = self.buffers.clone();
        self.submit(&self.slots, "list", true, move || {
            let listed = fs::list(dir.borrow(), &budget);
            (dir, listed)
        })
        .await
    }

    /// The digest of the file at `path`, streamed without retaining its contents. With
    /// digest-note directory `noted`, a note matching path and stat `tuple` replaces the read ([`fs::noted`]). Lookup
    /// can run inline. The read runs inline only when `tuple` gives at most [`INLINE_BYTES`]: a larger file, or one
    /// of no known size, streams on a file worker.
    ///
    /// An earlier read of the same file and `tuple` also replaces the read ([`Digests`]). A note waits
    /// [`fs::RACY_NS`] after the last change of its file, so the cases of a test that each read a binary that the same
    /// command linked would each read it again. A read keeps its digest only when the change stamp of `tuple` is earlier
    /// than [`fs::changes_from`] before the read, and the file has `tuple` after the read. A later change then has a
    /// later stamp, so it changes the tuple.
    pub(crate) async fn digest<P: Borrow<Path> + Send + 'static>(
        &self,
        path: P,
        tuple: Option<Tuple>,
        noted: Option<PathBuf>,
    ) -> io::Result<B3> {
        if interrupt::arrived() {
            yield_now().await;
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(tuple) = tuple
            && let Some(&(known, digest)) = self.digests.lock().get(path.borrow())
            && known == tuple
        {
            return Ok(digest);
        }
        #[cfg(target_os = "macos")]
        let mut held = match tuple.and_then(|stamp| file_digest(&self.digests, stamp)) {
            Some(file) => {
                // Wait for a concurrent read without occupying a worker. A slow reader costs another read.
                match file.clone().try_lock_owned() {
                    Ok(lock) => Some(lock),
                    Err(_) => tokio::time::timeout(std::time::Duration::from_secs(5), file.lock_owned())
                        .await
                        .ok(),
                }
            }
            None => None,
        };
        #[cfg(target_os = "macos")]
        if let Some((known, original, digest)) = held.as_deref().and_then(Option::as_ref)
            && Some(*known) == tuple
        {
            let digest = *digest;
            if original == path.borrow() {
                return Ok(digest);
            }
            drop(held);
            return self
                .submit(&self.slots, "digest alias", false, move || {
                    let mut file = std::fs::File::open(path.borrow())?;
                    if Some(Metadata::of_file(&file)?.tuple) == tuple {
                        Ok(digest)
                    } else {
                        // The link changed between the caller's stat and this open.
                        B3::read(&mut file)
                    }
                })
                .await;
        }
        let mut looked = false;
        if let (Some(notes), Some(tuple), true) = (&noted, tuple, self.inline_lasts()) {
            if let Some(digest) = self.inline("digest note", || fs::note_of(path.borrow(), notes, tuple)) {
                return Ok(digest);
            }
            looked = true;
        }
        let small = tuple.is_some_and(|tuple| usize::try_from(tuple.2).is_ok_and(|size| size <= INLINE_BYTES));
        let (path, digest, kept) = self
            .submit(&self.slots, "digest", small, move || {
                let mark = fs::changes_from();
                let digest = match (&noted, tuple) {
                    (Some(notes), Some(tuple)) if looked => fs::noting(path.borrow(), notes, tuple),
                    (Some(notes), Some(tuple)) => fs::noted(path.borrow(), notes, tuple),
                    _ => fs::digest(path.borrow()),
                };
                let kept = tuple.filter(|&(.., modified, changed, _)| {
                    modified.max(changed) < mark
                        && fs::metadata(path.borrow()).is_ok_and(|after| Some(after.tuple) == tuple)
                });
                (path, digest, kept)
            })
            .await;
        if let (Ok(digest), Some(tuple)) = (&digest, kept) {
            #[cfg(target_os = "macos")]
            if let Some(entry) = held.as_mut() {
                **entry = Some((tuple, path.borrow().to_path_buf(), *digest));
            }
            #[cfg(not(target_os = "macos"))]
            self.digests
                .lock()
                .insert(path.borrow().to_path_buf(), (tuple, *digest));
        }
        digest
    }

    /// Prime the command's digest cache with `paths`, which the caller reads next. The reader checks the stamp again in
    /// input order. A file of at least `noted` bytes takes its digest from `notes` or adds it ([`fs::noted`]). A failed
    /// prefetch supplies no value or error to a later read.
    pub(crate) async fn digest_ahead(
        &self,
        paths: impl Iterator<Item = PathBuf>,
        (notes, noted): (Option<PathBuf>, u64),
    ) {
        let mut files = paths.take(super::STAT_INPUT_BATCH).peekable();
        while files.peek().is_some() {
            let count = files
                .size_hint()
                .1
                .unwrap_or(super::INPUT_BATCH)
                .min(super::INPUT_BATCH);
            let Ok(mut jobs) = self.graph().vec(count) else { return };
            for path in files.by_ref().take(count) {
                let Ok(space) = self.graph().reserve(path.capacity()) else {
                    return;
                };
                jobs.push((path, space));
            }
            if jobs.len() < 2 {
                return;
            }
            let per_job = jobs.len().div_ceil(WORKERS);
            let digests = self.digests.clone();
            let notes = notes.clone();
            let mark = fs::changes_from();
            let batch = self
                .start_batch("digest", per_job, &mut jobs.into_iter(), move |(path, _space)| {
                    let Ok(Metadata {
                        kind: fs::EntryKind::File,
                        tuple,
                    }) = fs::metadata(&path)
                    else {
                        return;
                    };
                    if tuple.3.max(tuple.4) >= mark {
                        return;
                    }
                    #[cfg(target_os = "macos")]
                    let Some(mut held) = file_digest(&digests, tuple).and_then(|file| file.try_lock_owned().ok())
                    else {
                        return;
                    };
                    #[cfg(target_os = "macos")]
                    if held.as_ref().is_some_and(|(known, ..)| *known == tuple) {
                        return;
                    }
                    if let Ok(digest) = match &notes {
                        Some(notes) if tuple.2 >= noted => fs::noted(&path, notes, tuple),
                        _ => fs::digest(&path),
                    } && fs::metadata(&path).is_ok_and(|after| after.tuple == tuple)
                    {
                        #[cfg(target_os = "macos")]
                        {
                            *held = Some((tuple, path, digest));
                        }
                        #[cfg(not(target_os = "macos"))]
                        digests.lock().insert(path, (tuple, digest));
                    }
                })
                .await;
            batch.finish().await;
        }
    }

    pub(crate) async fn real_path<P: Borrow<Path> + Send + 'static>(&self, path: P) -> io::Result<PathBuf> {
        self.submit(&self.slots, "real path", true, move || fs::real(path.borrow()))
            .await
    }

    /// A process tree can add records after the first header. Read the entire tree on one file worker.
    pub(crate) async fn read_trace<T: Send + 'static>(&self, read: impl FnOnce() -> T + Send + 'static) -> T {
        self.submit(&self.slots, "trace read", false, read).await
    }

    /// Reads an owned state stream to its end under state admission.
    pub(crate) async fn read_state(&self, source: impl io::Read + Send + 'static, size: u64) -> io::Result<Bytes> {
        let budget = self.state.clone();
        let small = usize::try_from(size).is_ok_and(|size| size <= INLINE_BYTES);
        self.submit(&self.slots, "state read", small, move || budget.read(source, size))
            .await
    }

    /// The metadata of at most one batch of paths, in order. The caller keeps the rest.
    pub(crate) async fn metadata_many<P: Borrow<Path> + Send + 'static>(
        &self,
        paths: &mut impl Iterator<Item = P>,
    ) -> Vec<(P, io::Result<Metadata>)> {
        let stats = self.start_lookups("stat", paths, |path| {
            let metadata = fs::metadata(path.borrow());
            (path, metadata)
        });
        stats.await.finish().await
    }

    /// Starts `look` for each input of at most one batch. An input takes one lookup and no buffer. The caller keeps the
    /// rest.
    pub(crate) async fn start_lookups<I: Send + 'static, T: Send + 'static>(
        &self,
        name: &'static str,
        inputs: &mut impl Iterator<Item = I>,
        look: impl Fn(I) -> T + Clone + Send + 'static,
    ) -> Batch<T> {
        // Share a short final batch between the workers. Small batches still fit in one job.
        let per_job = inputs.size_hint().1.map_or(STAT_BATCH, |remaining| {
            remaining.div_ceil(WORKERS).clamp(BATCH, STAT_BATCH)
        });
        self.start_batch(name, per_job, inputs, look).await
    }

    /// Starts reading at most one batch of paths, each placed as [`Context::read`] places it. The caller keeps the rest.
    pub(crate) async fn read_many<P: Borrow<Path> + Send + 'static>(
        &self,
        paths: &mut impl Iterator<Item = P>,
    ) -> Batch<(P, Read)> {
        let budget = self.buffers.clone();
        let inline = budget.clone();
        let work = move |part: Part<P, (P, fs::Partial)>| match part {
            Part::Whole(path) => {
                let read = fs::read(path.borrow(), &budget);
                (path, read)
            }
            Part::Rest((path, partial)) => (path, fs::Partial::finish(partial)),
        };
        self.start_parts("read", BATCH, paths, move |path| started(path, &inline), work)
            .await
    }

    /// Starts listing at most one batch of directories. The caller keeps the rest.
    pub(crate) async fn list_many<P: Borrow<Path> + Send + 'static>(
        &self,
        dirs: &mut impl Iterator<Item = P>,
    ) -> Batch<(P, Listing)> {
        let budget = self.buffers.clone();
        self.start_batch("list", BATCH, dirs, move |dir| {
            let listed = fs::list(dir.borrow(), &budget);
            (dir, listed)
        })
        .await
    }
}

/// The inline part of a read of `path`: the whole read, or the rest of a file of more than [`INLINE_BYTES`].
fn started<P: Borrow<Path>>(path: P, budget: &super::Budget) -> Result<(P, Read), (P, fs::Partial)> {
    match fs::start_read(path.borrow(), budget, INLINE_BYTES) {
        Ok(Started::Read(metadata, contents)) => Ok((path, Ok((metadata, contents)))),
        Ok(Started::Partial(partial)) => Err((path, partial)),
        Err(error) => Ok((path, Err(error))),
    }
}
