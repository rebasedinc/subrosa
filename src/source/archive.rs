//! The archive of a registry version: its bytes stream through SHA-256, inflate, and the tar reader into a new
//! directory of the store. One rename publishes the tree as `src-v1/<name>-<version>-<checksum>`, only after the
//! checksum of the lock holds and both readers ended. A failed or dropped unpack removes its directory, so an
//! interrupted write never publishes.
//!
//! The writer contains each entry. Its path is UTF-8, under the `<name>-<version>/` of the archive, as Cargo
//! requires, with no `.`, `..`, or empty component. Components must have the same name on every host. Rejects
//! trailing dots or spaces and Windows-reserved characters: `:`, `\`, `<`, `>`, `"`, `|`, `?`, `*`, and control
//! characters. Rejects device names with any extension: `CON`, `PRN`, `AUX`, `NUL`, `COM0` to `COM9`, and `LPT0` to
//! `LPT9`. A file or a link does not repeat a path, and no directory has the path of another kind of entry, also in
//! another case. `format::tar` holds the rules of each name (`differs`, `Folded`), which the writer of a package
//! takes too. A symbolic link stays inside the tree, and a hard link names an earlier file. The sizes that the headers
//! declare hold at most 512 MiB, or 20 times the archive when that is more, as Cargo bounds an unpack.
//!
//! Paths differing only by case remain distinct on case-sensitive volumes. On case-folding volumes, the last entry
//! wins, as with Cargo extraction. The receipt names the entries of the archive, so it is the same on each host.
//!
//! Windows link kinds follow their targets, which can appear later in the stream. Tree completion therefore creates
//! the links. Without link privilege or developer mode, the host receives target copies. The tree digest still
//! records the links.
//!
//! Retained entry names, directory ancestors, and publication workspace share the operation's input budget.
//! Admission precedes entry effects. Exhaustion stops the unpack, and cleanup releases its reservation.

use std::{
    fmt,
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    ops::ControlFlow,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};

use crate::model::hash::{FastMap, FastSet, FastState};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, B3Stream, Sha256, Sha256Stream},
    format::{
        bzip2, gzip,
        semver::Version,
        tar::{self, Event, Folded, Kind, differs},
        xz,
    },
    store::{self, Node, Store},
    sys::{
        fs::At,
        net::client::{self as net, Net},
        rt::{self, Context},
    },
};

/// The least bound of the bytes of a tree, as the `MAX_UNPACK_SIZE` of Cargo.
const UNPACK: u64 = 512 << 20;

/// The bound of the bytes of a tree, for each byte of its archive, as the `MAX_COMPRESSION_RATIO` of Cargo.
const RATIO: u64 = 20;

/// The most bytes that the entries of an archive of `length` bytes declare ([`UNPACK`], [`RATIO`]).
pub(crate) fn bound(length: Option<u64>) -> u64 {
    UNPACK.max(length.unwrap_or(0).saturating_mul(RATIO))
}

/// Why an archive did not unpack.
#[derive(Debug)]
pub enum Refused {
    /// The bytes of the archive have another SHA-256 than the lock or the manifest that names it.
    Checksum {
        /// The checksum that they must have.
        expected: Sha256,
        /// The checksum of the bytes.
        actual: Sha256,
    },
    /// The custom toolchain has a broken bzip2 stream.
    Bzip2(bzip2::ErrorKind),
    /// The gzip member breaks a rule.
    Gzip(gzip::Error),
    /// The xz stream breaks a rule.
    Xz(xz::ErrorKind),
    /// The tar archive breaks a rule.
    Tar(tar::Error),
    /// An entry breaks a rule of the writer.
    Entry {
        /// The path, as the archive writes it.
        path: String,
        /// The rule.
        rule: &'static str,
    },
    /// The entries declare more bytes than the bound.
    Bomb {
        /// The bound, in bytes.
        bound: u64,
    },
    /// A file read, input admission, or a write to the store failed.
    Io(io::Error),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Checksum { expected, actual } => {
                write!(f, "the archive has the checksum {actual}, not {expected}")
            }
            Self::Bzip2(error) => write!(f, "the archive is not a valid bzip2 file: {error}"),
            Self::Gzip(error) => write!(f, "the archive is not a valid gzip member: {}", error.rule),
            Self::Xz(error) => write!(f, "the archive is not a valid xz stream: {error}"),
            Self::Tar(error) => write!(f, "the archive is not a valid tar archive: {}", error.rule),
            Self::Entry { path, rule } => write!(f, "the entry `{path}` {rule}"),
            Self::Bomb { bound } => write!(f, "the entries of the archive hold more than {bound} bytes"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

/// The unpack of one archive into the store.
#[derive(Debug)]
pub struct Unpack {
    /// The identity of the registry of the archive, which its receipt names.
    registry: String,
    expected: Sha256,
    reading: Reading,
    writer: Writer,
    /// The tree, relative to the store.
    dir: String,
    store: PathBuf,
}

/// The readers of one archive, as its bytes come: its SHA-256, its decompression, and its tar reader, which gives each
/// event to a writer.
#[derive(Debug)]
pub(crate) struct Reading {
    hash: Sha256Stream,
    /// A custom toolchain waits for the first byte to select its reader.
    decompress: Option<Decompress>,
    tar: tar::Reader,
    /// Whether the tar archive ended with its zero blocks.
    ended: bool,
    failed: bool,
}

/// Only the Rust distribution uses xz. Only custom toolchains accept bzip2.
#[derive(Debug)]
enum Decompress {
    Bzip2(bzip2::Reader),
    Gzip(gzip::Reader),
    Xz(xz::Reader),
}

impl Reading {
    /// Reads an xz stream when `xz` holds, or a gzip member.
    pub(crate) fn new(xz: bool) -> Self {
        Self {
            decompress: Some(match xz {
                true => Decompress::Xz(xz::Reader::default()),
                false => Decompress::Gzip(gzip::Reader::default()),
            }),
            ..Self::custom()
        }
    }

    /// A custom archive can have a URL without a file extension.
    pub(crate) fn custom() -> Self {
        Self {
            hash: Sha256Stream::default(),
            decompress: None,
            tar: tar::Reader::default(),
            ended: false,
            failed: false,
        }
    }

    /// Takes the next bytes of the archive, and gives each event of its tar to `write`.
    ///
    /// # Errors
    ///
    /// The archive breaks a rule, or `write` refuses an event. The readers then take no more bytes.
    pub(crate) fn feed(
        &mut self,
        bytes: &[u8],
        write: &mut impl FnMut(Event<'_>) -> Result<(), Refused>,
    ) -> Result<(), Refused> {
        if self.failed {
            return Err(Refused::Io(io::Error::other("the unpack failed")));
        }
        let Some(&first) = bytes.first() else { return Ok(()) };
        self.hash.update(bytes);
        let Self {
            decompress, tar, ended, ..
        } = self;
        let mut refused = None;
        // A refused entry stops the decompression, so a bomb gives no more than one give past its refusal.
        let mut sink = |out: &[u8]| {
            let read = tar.read(out, &mut |event| {
                if refused.is_none() {
                    *ended |= matches!(event, Event::End);
                    refused = write(event).err();
                }
            });
            if let Err(error) = read {
                refused.get_or_insert(Refused::Tar(error));
            }
            match refused {
                Some(_) => ControlFlow::Break(()),
                None => ControlFlow::Continue(()),
            }
        };
        // The decoder checks the rest of the header, even across download boundaries.
        let reader = decompress.get_or_insert_with(|| match first {
            b'B' => Decompress::Bzip2(bzip2::Reader::new(DOWNLOAD, bound(Some(DOWNLOAD)))),
            _ => Decompress::Gzip(gzip::Reader::default()),
        });
        let read = match reader {
            Decompress::Bzip2(reader) => reader.read(bytes, &mut sink).map_err(Refused::Bzip2),
            Decompress::Gzip(reader) => reader.read(bytes, &mut sink).map_err(Refused::Gzip),
            Decompress::Xz(reader) => reader.read(bytes, &mut sink).map_err(Refused::Xz),
        };
        let result = match (read, refused) {
            (Err(error), _) => Err(error),
            (Ok(()), Some(refused)) => Err(refused),
            (Ok(()), None) => Ok(()),
        };
        self.failed = result.is_err();
        result
    }

    /// Checks that the archive ended whole, with the SHA-256 that it must have.
    ///
    /// # Errors
    ///
    /// An earlier read failed, the archive ended early, or its SHA-256 differs.
    pub(crate) fn finish(&self, expected: Sha256) -> Result<(), Refused> {
        let actual = self.digest()?;
        if actual != expected {
            return Err(Refused::Checksum { expected, actual });
        }
        Ok(())
    }

    /// Only a complete compressed stream and tar have a digest.
    pub(super) fn digest(&self) -> Result<Sha256, Refused> {
        if self.failed {
            return Err(Refused::Io(io::Error::other("the unpack failed")));
        }
        // A cut download names its cut first. Then the checksum decides.
        let reader = self.decompress.as_ref().ok_or(Refused::Tar(tar::Error {
            rule: "the archive is empty",
        }))?;
        match reader {
            Decompress::Bzip2(reader) => reader.finish().map_err(Refused::Bzip2)?,
            Decompress::Gzip(reader) => reader.finish().map_err(Refused::Gzip)?,
            Decompress::Xz(reader) => reader.finish().map_err(Refused::Xz)?,
        }
        self.tar.finish().map_err(Refused::Tar)?;
        if !self.ended {
            return Err(Refused::Tar(tar::Error {
                rule: "the archive ends before its zero blocks",
            }));
        }
        Ok(self.hash.digest())
    }
}

/// The writer of the entries of one archive into a temporary directory.
#[derive(Debug)]
pub(crate) struct Writer {
    /// The temporary directory, until the publish.
    root: Option<PathBuf>,
    /// The `<name>-<version>/` that each path starts with.
    prefix: String,
    /// The file that receives the body of the entry in progress.
    file: Option<Open>,
    /// Windows keeps up to 32 original write handles for concurrent flushes before publication.
    #[cfg(windows)]
    pending: Vec<File>,
    /// Each path so far, in lower case, and whether it names a directory.
    folded: Folded,
    /// Each file and link so far, as the archive writes it after its prefix, with what the tree digest holds of it.
    nodes: FastMap<String, Node>,
    /// Each directory that the writer made, after the prefix, so it makes each one once.
    dirs: FastSet<String>,
    /// The bytes that the entries declared, and their bound.
    declared: u64,
    bound: u64,
    /// Whether each path takes the rules of each host, as the entries of an archive must. A tree that this host makes
    /// for itself alone takes only the rules of its filesystem.
    portable: bool,
    /// Each symbolic link on Windows, by its path after the prefix and its target, which the end of the tree makes.
    #[cfg(windows)]
    links: Vec<(String, String)>,
    /// Retained paths and publication workspace. Drops after the maps and cleanup.
    metadata: rt::Reservation,
}

/// The file of the entry in progress, with the digest and the length of its bytes so far.
#[derive(Debug)]
struct Open {
    out: BufWriter<File>,
    path: String,
    executable: bool,
    content: B3Stream,
    len: u64,
}

impl Unpack {
    /// An unpack that requires the SHA-256 `expected`. A known compressed `length` can raise the bound of the bytes of
    /// the tree.
    pub fn new(
        context: &Context,
        store: &Path,
        (registry, name, version): (&str, &str, &Version),
        expected: Sha256,
        length: Option<u64>,
    ) -> io::Result<Self> {
        Self::with_budget(
            context.buffers().clone(),
            store,
            (registry, name, version),
            expected,
            length,
        )
    }

    /// Creates an unpack with the caller's input budget, which can move to a worker.
    fn with_budget(
        budget: rt::Budget,
        store: &Path,
        (registry, name, version): (&str, &str, &Version),
        expected: Sha256,
        length: Option<u64>,
    ) -> io::Result<Self> {
        let dir = store::source_dir(name, version, &expected);
        let (parent, tree) = dir.rsplit_once('/').unwrap_or(("", dir.as_str()));
        Ok(Self {
            registry: registry.to_owned(),
            expected,
            reading: Reading::new(false),
            writer: Writer::new(
                budget,
                &store.join(parent),
                tree,
                format!("{name}-{version}/"),
                bound(length),
            )?,
            dir,
            store: store.to_path_buf(),
        })
    }

    /// Takes the next bytes of the archive.
    ///
    /// # Errors
    ///
    /// The archive or an entry breaks a rule, or a write fails. The unpack then takes no more bytes.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), Refused> {
        let Self { reading, writer, .. } = self;
        reading.feed(bytes, &mut |event| writer.write(event))
    }

    /// Checks the archive and publishes its tree with its receipt. The path of the tree in the store, also when
    /// another process published it first, whose receipt stays.
    ///
    /// # Errors
    ///
    /// The checksum differs from the lock, the archive ended early, or a write fails.
    pub fn finish(self) -> Result<PathBuf, Refused> {
        self.reading.finish(self.expected)?;
        let Self {
            registry,
            expected,
            reading: _,
            writer,
            dir,
            store,
        } = self;
        let tree = store.join(&dir);
        writer.publish(&tree, Writer::digests, |digests, mut files| {
            let store = Store::new(store);
            store.grew(crate::store::Class::Sources, digests.bytes);
            // A receipt that cannot be written leaves the tree with none, and an audit walks the tree.
            files.extend(store.receipt(&dir, &registry, &expected, &digests.root).ok());
            store.published(files);
        })
    }
}

/// The tree digests of a published tree: the tree, and each directory of it by its path after the prefix.
#[derive(Debug)]
pub(crate) struct Digests {
    pub(crate) root: B3,
    pub(crate) dirs: FastMap<String, B3>,
    /// The bytes that the entries of the tree declared.
    pub(crate) bytes: u64,
}

/// One entry of a tree, as its source writes it: each path is under the prefix of the writer.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Entry<'a> {
    /// A file of `size` bytes, which [`Writer::data`] gives next.
    File {
        path: &'a [u8],
        size: u64,
        executable: bool,
    },
    /// A directory, also an empty one.
    Directory { path: &'a [u8] },
    /// A symbolic link to `target`, a path relative to the directory of the link.
    Symlink { path: &'a [u8], target: &'a [u8] },
    /// A hard link to the earlier file `target`.
    Hardlink { path: &'a [u8], target: &'a [u8] },
    /// A file of the store with the bytes of the entry, and what the tree digest holds of it. The tree takes it as a
    /// hard link or a clone ([`crate::sys::fs::place`]).
    Placed {
        path: &'a [u8],
        source: &'a Path,
        node: Node,
    },
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.file = None;
        #[cfg(windows)]
        self.pending.clear();
        if let Some(root) = self.root.take() {
            discard(&root);
        }
    }
}

impl Writer {
    /// Creates temporary directory `.<name>.<process ID>-<count>` under `parent`. Accepts entries under `prefix`,
    /// with declared bodies totaling at most `bound` bytes. A drop removes the directory, unless a publish took it.
    pub(crate) fn new(budget: rt::Budget, parent: &Path, name: &str, prefix: String, bound: u64) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // One open file buffer and the root entry in the publication map.
        let metadata = budget.reserve((64 << 10) + 4 * (size_of::<(&str, Vec<(Vec<u8>, Node)>)>() + 1))?;
        fs::create_dir_all(parent)?;
        let count = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = parent.join(format!(".{name}.{}-{count}", std::process::id()));
        fs::create_dir(&root)?;
        Ok(Self {
            root: Some(root),
            prefix,
            file: None,
            #[cfg(windows)]
            pending: Vec::new(),
            folded: Folded::default(),
            nodes: FastMap::default(),
            dirs: FastSet::default(),
            declared: 0,
            bound,
            portable: true,
            #[cfg(windows)]
            links: Vec::new(),
            metadata,
        })
    }

    fn root(&self) -> &Path {
        self.root.as_deref().expect("an open tree has a root")
    }

    /// The writer with the rules of this host alone: a path that the host holds is valid. A tree of the host for itself,
    /// as a view of a project, never fails for a rule of another host.
    pub(crate) const fn local(mut self) -> Self {
        self.portable = false;
        self
    }

    /// Writes one event of the tar archive.
    pub(crate) fn write(&mut self, event: Event<'_>) -> Result<(), Refused> {
        match event {
            Event::Entry(entry) => self
                .entry(match entry.kind {
                    Kind::File => Entry::File {
                        path: entry.path,
                        size: entry.size,
                        executable: entry.mode & 0o111 != 0,
                    },
                    Kind::Directory => Entry::Directory { path: entry.path },
                    Kind::Symlink => Entry::Symlink {
                        path: entry.path,
                        target: entry.target,
                    },
                    Kind::Hardlink => Entry::Hardlink {
                        path: entry.path,
                        target: entry.target,
                    },
                })
                .map_err(|refused| match refused {
                    Refused::Io(error) if error.kind() == io::ErrorKind::InvalidFilename => Refused::Entry {
                        path: String::from_utf8_lossy(entry.path).into_owned(),
                        rule: "has a name that the filesystem refuses",
                    },
                    other => other,
                }),
            Event::Data(bytes) => self.data(bytes),
            Event::End => self.close(),
        }
    }

    /// Writes one entry of the tree, by the rules of the writer. A file takes its bytes from [`Writer::data`], until
    /// the next entry, [`Writer::publish`], or the end of the tar archive.
    ///
    /// # Errors
    ///
    /// The entry breaks a rule, exceeds body or metadata admission, or a write fails.
    pub(crate) fn entry(&mut self, entry: Entry<'_>) -> Result<(), Refused> {
        self.close()?;
        let (raw, size) = match entry {
            Entry::File { path, size, .. } => (path, size),
            Entry::Directory { path }
            | Entry::Symlink { path, .. }
            | Entry::Hardlink { path, .. }
            | Entry::Placed { path, .. } => (path, 0),
        };
        let path = self.contained(raw)?;
        self.declared = self.declared.saturating_add(size);
        if self.declared > self.bound {
            return Err(Refused::Bomb { bound: self.bound });
        }
        let Some(path) = path else {
            return Ok(());
        };
        let link = match entry {
            Entry::Symlink { target, .. } => Some(target.len()),
            _ => None,
        };
        self.admit(path, matches!(entry, Entry::Directory { .. }), link)?;
        let path = path.to_owned();
        let target = self.root().join(&path);
        let refuse = |rule| Refused::Entry {
            path: String::from_utf8_lossy(raw).into_owned(),
            rule,
        };
        self.make_directory(split(&path).0, refuse)?;
        if !matches!(entry, Entry::Directory { .. })
            && let Some(rule) = self.claim(&path, false)
        {
            return Err(refuse(rule));
        }
        match entry {
            Entry::Directory { .. } => self.make_directory(&path, refuse)?,
            Entry::File { executable, .. } => {
                // Each file of a tree is read-only from its creation, as the store holds it.
                let file = self
                    .replace(&target, || crate::sys::fs::create_read_only(&target, executable))
                    .map_err(Refused::Io)?;
                self.file = Some(Open {
                    out: BufWriter::with_capacity(64 << 10, file),
                    path,
                    executable,
                    content: B3Stream::default(),
                    len: 0,
                });
            }
            Entry::Symlink { target: link, .. } => {
                let link = std::str::from_utf8(link).map_err(|_| refuse("links to a name that is not UTF-8"))?;
                if !inside(&path, link) {
                    return Err(refuse("links outside the tree"));
                }
                #[cfg(unix)]
                self.replace(&target, || symlink(link, &target)).map_err(Refused::Io)?;
                // An earlier entry of a name that differs only in case goes, so the last entry stays.
                #[cfg(windows)]
                {
                    crate::sys::fs::flush_open(&mut self.pending).map_err(Refused::Io)?;
                    match fs::remove_file(&target) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(Refused::Io(error)),
                    }
                    self.links.push((path.clone(), link.to_owned()));
                }
                self.nodes.insert(path, Node::Symlink(B3::of(link.as_bytes())));
            }
            Entry::Hardlink { target: link, .. } => {
                let link = std::str::from_utf8(link).map_err(|_| refuse("links to a name that is not UTF-8"))?;
                let link = link.strip_prefix(&self.prefix).unwrap_or(link);
                let Some(&file @ Node::File(..)) = self.nodes.get(link) else {
                    return Err(refuse("links to no earlier file of the tree"));
                };
                let source = self.root().join(link);
                self.replace(&target, || fs::hard_link(&source, &target))
                    .map_err(Refused::Io)?;
                self.nodes.insert(path, file);
            }
            Entry::Placed { source, node, .. } => {
                self.replace(&target, || crate::sys::fs::place(source, &target))
                    .map_err(Refused::Io)?;
                self.nodes.insert(path, node);
            }
        }
        Ok(())
    }

    /// Writes the next bytes of the file of the last entry. With no file in progress, it writes nothing.
    ///
    /// # Errors
    ///
    /// A write fails.
    pub(crate) fn data(&mut self, bytes: &[u8]) -> Result<(), Refused> {
        match &mut self.file {
            Some(file) => {
                file.content.update(bytes);
                file.len += bytes.len() as u64;
                file.out.write_all(bytes).map_err(Refused::Io)
            }
            None => Ok(()),
        }
    }

    /// Lets its owner write the file of the last entry. A program that copies the file copies its mode too.
    ///
    /// # Errors
    ///
    /// The host refuses the change.
    pub(crate) fn writable(&mut self) -> Result<(), Refused> {
        let Some(file) = &self.file else { return Ok(()) };
        let file = file.out.get_ref();
        file.metadata()
            .and_then(|metadata| file.set_permissions(crate::sys::fs::writable(metadata.permissions())))
            .map_err(Refused::Io)
    }

    /// Clones directory `source` to top-level `dir` in one [`crate::sys::fs::clone_dir`] call. Omits files in `gone`.
    /// A later entry in `dir` takes the place of its file in the clone. The tree digest omits cloned files. Thus,
    /// only trees without digest requirements use clones: project views. A failure leaves no directory.
    ///
    /// # Errors
    ///
    /// The clone fails, or a removal fails.
    #[cfg(target_os = "macos")]
    pub(crate) fn cloned(&mut self, dir: &str, source: &Path, gone: &[String]) -> Result<(), Refused> {
        self.close()?;
        self.admit(dir, true, None)?;
        let target = self.root().join(dir);
        crate::sys::fs::clone_dir(source, &target).map_err(Refused::Io)?;
        if let Err(error) = gone.iter().try_for_each(|name| fs::remove_file(target.join(name))) {
            // Report the failed removal. The tree writer also removes its temporary root when it drops.
            drop(fs::remove_dir_all(&target));
            return Err(Refused::Io(error));
        }
        self.dirs.insert(dir.to_owned());
        Ok(())
    }

    /// Prepares the receipt before the rename. The winning publisher records it with the files that need a flush.
    /// Windows flushes the files before the rename. Each publisher returns the path of the published tree.
    ///
    /// # Errors
    ///
    /// A write fails.
    pub(crate) fn publish<T>(
        mut self,
        tree: &Path,
        prepare: impl FnOnce(&Self) -> T,
        receipt: impl FnOnce(T, Vec<PathBuf>),
    ) -> Result<PathBuf, Refused> {
        self.end()?;
        let prepared = prepare(&self);
        let root = (self.root.take()).ok_or_else(|| Refused::Io(io::Error::other("no tree")))?;
        match fs::rename(&root, tree) {
            Ok(()) => {
                let files = (self.nodes.iter())
                    .filter(|(_, node)| !cfg!(windows) && matches!(node, Node::File(..)))
                    .map(|(path, _)| tree.join(path));
                receipt(prepared, files.collect());
                Ok(tree.to_path_buf())
            }
            // Another process published the same tree, of the same bytes, first.
            Err(_) if tree.is_dir() => {
                discard(&root);
                Ok(tree.to_path_buf())
            }
            Err(error) => {
                discard(&root);
                Err(Refused::Io(error))
            }
        }
    }

    /// Admits a new entry and its missing parents before allocation or filesystem effects.
    fn admit(&mut self, path: &str, directory: bool, link: Option<usize>) -> Result<(), Refused> {
        let storage = |path: &str, directory| {
            // Four slots cover table slack, vector growth, and old storage during replacement.
            // Each hash table also holds one control byte per slot.
            let slots = size_of::<(String, bool)>() + size_of::<(Vec<u8>, Node)>() + 1;
            let slots = slots
                + if directory {
                    size_of::<String>()
                        + size_of::<(String, B3)>()
                        + size_of::<(&str, Vec<(Vec<u8>, Node)>)>()
                        + size_of::<&str>()
                        + 3
                } else {
                    size_of::<(String, Node)>() + 1
                };
            // The original name, its publication basename, and a directory's digest key.
            let names = path.len().saturating_mul(if directory { 3 } else { 2 });
            let folded = if self.portable {
                path.chars()
                    .flat_map(char::to_lowercase)
                    .map(char::len_utf8)
                    .fold(0usize, usize::saturating_add)
                    .saturating_mul(2)
            } else {
                0
            };
            (4 * slots).saturating_add(names).saturating_add(folded)
        };
        let mut bytes = if directory { 0 } else { storage(path, false) };
        // Reserve Windows link records on each host, so the same archive has the same schema charge.
        if let Some(length) = link {
            bytes = bytes
                .saturating_add(4 * size_of::<(String, String)>())
                .saturating_add(path.len())
                .saturating_add(length);
        }
        self.metadata.grow(bytes).map_err(Refused::Io)?;
        let mut dir = if directory { path } else { split(path).0 };
        while !dir.is_empty() && !self.dirs.contains(dir) {
            // Stop at exhaustion instead of sizing every remaining ancestor of a deep path.
            self.metadata.grow(storage(dir, true)).map_err(Refused::Io)?;
            dir = split(dir).0;
        }
        Ok(())
    }

    /// Makes the directory `dir` of the tree, and each one above it, once. `refuse` names the entry that needs it.
    fn make_directory(&mut self, dir: &str, refuse: impl Fn(&'static str) -> Refused) -> Result<(), Refused> {
        if dir.is_empty() || self.dirs.contains(dir) {
            return Ok(());
        }
        let mut made = dir;
        while self.dirs.insert(made.to_owned()) {
            if let Some(rule) = self.claim(made, true) {
                return Err(refuse(rule));
            }
            match made.rsplit_once('/') {
                Some((up, _)) => made = up,
                None => break,
            }
        }
        fs::create_dir_all(self.root().join(dir)).map_err(Refused::Io)
    }

    /// Takes `path` for a directory, or for a file or a link, or gives the rule that it breaks. A directory can repeat,
    /// also in another case, because its entries merge on each host. A portable writer also refuses a path of another
    /// kind of entry, or one that differs from another only in case.
    fn claim(&mut self, path: &str, directory: bool) -> Option<&'static str> {
        if !directory && self.nodes.contains_key(path) {
            return Some("repeats a path");
        }
        if !self.portable {
            return None;
        }
        self.folded.claim(path, directory)
    }

    /// Runs `create` for the path `target` of a new entry. On case-folding volumes, an earlier differently cased entry
    /// retains the name. Removes it first so the last entry wins, as with Cargo extraction.
    fn replace<T>(&mut self, target: &Path, create: impl Fn() -> io::Result<T>) -> io::Result<T> {
        match create() {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                #[cfg(windows)]
                crate::sys::fs::flush_open(&mut self.pending)?;
                fs::remove_file(target)?;
                create()
            }
            result => result,
        }
    }

    /// Ends the file in progress and records its digest. Windows flushes private files in batches before readers can open them.
    fn close(&mut self) -> Result<(), Refused> {
        let Some(mut file) = self.file.take() else {
            return Ok(());
        };
        file.out.flush().map_err(Refused::Io)?;
        #[cfg(windows)]
        {
            self.pending.push(file.out.into_parts().0);
            if self.pending.len() == 32 {
                crate::sys::fs::flush_open(&mut self.pending).map_err(Refused::Io)?;
            }
        }
        let node = Node::File(file.executable, file.len, file.content.digest());
        self.nodes.insert(file.path, node);
        Ok(())
    }

    /// Creates Windows symbolic links after all files and directories, in reverse order. Uses each
    /// target's kind. Copies targets when the host refuses links. A link whose target the tree lacks, or that ends in
    /// a loop, is no entry. A later entry of a name that differs only in case holds the name, and stays.
    #[cfg(windows)]
    fn link(&mut self) -> Result<(), Refused> {
        use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;
        crate::sys::fs::flush_open(&mut self.pending).map_err(Refused::Io)?;
        let links = std::mem::take(&mut self.links);
        let root = self.root();
        for (path, link) in links.iter().rev() {
            let at = root.join(path);
            if fs::symlink_metadata(&at).is_ok() {
                continue;
            }
            let Some(real) = resolved(root, &links, path, link) else {
                continue;
            };
            let directory = fs::metadata(root.join(&real)).map_err(Refused::Io)?.is_dir();
            let written = link.replace('/', "\\");
            let made = match directory {
                true => std::os::windows::fs::symlink_dir(&written, &at),
                false => std::os::windows::fs::symlink_file(&written, &at),
            };
            match made {
                Ok(()) => {}
                Err(error) if error.raw_os_error() == i32::try_from(ERROR_PRIVILEGE_NOT_HELD).ok() => {
                    copy(root, &links, &real, &at, &mut Vec::new()).map_err(Refused::Io)?;
                }
                Err(error) => return Err(Refused::Io(error)),
            }
        }
        Ok(())
    }

    /// What comes before `path` in the tree so far, after the prefix: nothing, or `<directory>/` for the one directory
    /// at the top that holds it. `None` for no such file or link, and for more than one directory.
    pub(crate) fn above(&self, path: &str) -> Option<String> {
        if self.nodes.contains_key(path) {
            return Some(String::new());
        }
        let mut above = (self.nodes.keys())
            .filter_map(|node| node.strip_suffix(path))
            .filter(|above| above.find('/') == Some(above.len() - 1));
        above.next().filter(|_| above.next().is_none()).map(str::to_owned)
    }

    /// Finishes the files and the links of the tree. Gives its temporary directory, which goes when the writer drops.
    ///
    /// # Errors
    ///
    /// A write fails.
    pub(crate) fn end(&mut self) -> Result<&Path, Refused> {
        self.close()?;
        #[cfg(windows)]
        self.link()?;
        Ok(self.root())
    }

    /// Finishes without publication. Gives `take` each file and link, its path after the prefix, tree-digest data,
    /// and temporary path. Then removes the temporary directory.
    ///
    /// # Errors
    ///
    /// A write fails, or `take` fails.
    pub(crate) fn take(
        mut self,
        mut take: impl FnMut(&str, &Node, &Path) -> Result<(), Refused>,
    ) -> Result<(), Refused> {
        self.end()?;
        let root = self.root();
        (self.nodes.iter()).try_for_each(|(path, node)| take(path, node, &root.join(path)))
    }

    /// The tree digest of written entries and their directories, without reads. Equals `Store::tree` on
    /// a host with modes. Archive modes determine executable status, including on Windows. Thus, the digest
    /// identifies the archive's tree on every host.
    pub(super) fn digests(&self) -> Digests {
        let mut entries: FastMap<&str, Vec<(&[u8], Node)>> = FastMap::default();
        for (path, node) in &self.nodes {
            let (parent, name) = split(path);
            entries.entry(parent).or_default().push((name.as_bytes(), *node));
        }
        // A child sorts after its parent. Reverse order gives each child its digest first.
        let mut dirs: Vec<&str> = self.dirs.iter().map(String::as_str).collect();
        dirs.sort_unstable_by(|a, b| b.cmp(a));
        let digest = |dir: &str, entries: &mut FastMap<&str, Vec<(&[u8], Node)>>| {
            let mut listed = entries.remove(dir).unwrap_or_default();
            listed.sort_unstable_by(|a, b| a.0.cmp(b.0));
            store::directory(&listed)
        };
        let mut digests = FastMap::with_capacity_and_hasher(dirs.len() + 1, FastState::default());
        for dir in dirs {
            let subtree = digest(dir, &mut entries);
            digests.insert(dir.to_owned(), subtree);
            let (parent, name) = split(dir);
            entries
                .entry(parent)
                .or_default()
                .push((name.as_bytes(), Node::Directory(subtree)));
        }
        let root = digest("", &mut entries);
        Digests {
            root,
            dirs: digests,
            bytes: self.declared,
        }
    }

    /// The path of an entry inside the tree, or `None` for the directory of the prefix itself.
    fn contained<'a>(&self, raw: &'a [u8]) -> Result<Option<&'a str>, Refused> {
        let refuse = |rule| Refused::Entry {
            path: String::from_utf8_lossy(raw).into_owned(),
            rule,
        };
        let path = std::str::from_utf8(raw).map_err(|_| refuse("has a name that is not UTF-8"))?;
        let Some(rest) = path
            .strip_prefix(&self.prefix)
            .or_else(|| (path == self.prefix.trim_end_matches('/')).then_some(""))
        else {
            return Err(refuse("is outside the directory of its package"));
        };
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        if rest.is_empty() {
            return Ok(None);
        }
        for component in rest.split('/') {
            if let Some(rule) = differs(component, self.portable) {
                return Err(refuse(rule));
            }
        }
        Ok(Some(rest))
    }
}

/// The directory of `path` and its name, with `""` for the top.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// Whether the link `link` of the entry `path` names a path inside the tree.
fn inside(path: &str, link: &str) -> bool {
    if link.starts_with('/') || link.contains('\\') {
        return false;
    }
    // The depth of the directory of the link, then each component of its target.
    let mut depth = path.split('/').count() - 1;
    for component in link.split('/') {
        match component {
            "" | "." => {}
            ".." => match depth.checked_sub(1) {
                Some(up) => depth = up,
                None => return false,
            },
            _ => depth += 1,
        }
    }
    true
}

/// The tree path named by entry `path`'s `link`, resolved through encountered links in `links`. That map holds each
/// link's path and target. `None` for a loop, and for a target that the tree in `root` lacks.
#[cfg(windows)]
fn resolved(root: &Path, links: &[(String, String)], path: &str, link: &str) -> Option<String> {
    let mut at = crate::project::rooted(Path::new(split(path).0), link);
    // Each step takes the target of one link, so a path that meets more links than the tree holds is in a loop.
    for _ in 0..=links.len() {
        let met = links.iter().find_map(|(held, target)| {
            let rest = at.strip_prefix(held)?;
            (rest.is_empty() || rest.starts_with('/')).then_some((held, target, rest))
        });
        let Some((held, target, rest)) = met else {
            return root.join(&at).exists().then_some(at);
        };
        at = crate::project::rooted(Path::new(split(held).0), target) + rest;
    }
    None
}

/// Copies tree file or directory `from` to `to` under `root`. Replaces directory links from `links` with copies of
/// their targets. `within` holds each directory that the copy is inside, so a link to one of them, or a directory
/// that holds `to`, copies nothing.
#[cfg(windows)]
fn copy(root: &Path, links: &[(String, String)], from: &str, to: &Path, within: &mut Vec<String>) -> io::Result<()> {
    let source = root.join(from);
    if !fs::metadata(&source)?.is_dir() {
        fs::copy(&source, to)?;
        // The copy is a file of the tree, which Windows flushes before its publication ([`Writer::close`]).
        return crate::sys::fs::flush(root, &[to.to_path_buf()]);
    }
    if within.iter().any(|held| held == from) || to.starts_with(&source) {
        return Ok(());
    }
    within.push(from.to_owned());
    fs::create_dir(to)?;
    let child = |name: &str| match from {
        "" => name.to_owned(),
        from => format!("{from}/{name}"),
    };
    for entry in fs::read_dir(&source)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        copy(root, links, &child(&name), &to.join(&name), within)?;
    }
    // Each link of the directory that the end of the tree has not made yet.
    for (path, link) in links.iter().filter(|(path, _)| split(path).0 == from) {
        let name = split(path).1;
        if !to.join(name).exists()
            && let Some(real) = resolved(root, links, path, link)
        {
            copy(root, links, &real, &to.join(name), within)?;
        }
    }
    within.pop();
    Ok(())
}

pub(crate) fn symlink(link: &str, target: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(link, target);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(link.replace('/', "\\"), target);
}

/// Removes a temporary directory without changing the attributes of files that its hard links share.
pub(crate) fn discard(dir: &Path) {
    // Discard follows a failed or abandoned publication. The temporary directory has no readers.
    drop(fs::remove_dir_all(dir));
}

/// The most bytes of one archive that a download takes. The archive of a custom toolchain has 300 to 600 MB.
const DOWNLOAD: u64 = 1 << 30;

/// Why an acquisition failed.
#[derive(Debug)]
pub enum Failed {
    /// The origin answered with this status, not 200.
    Status(u16),
    /// The archive exceeds 1 GiB or its initial length. Records the byte count.
    Length(u64),
    /// The request failed.
    Net(net::Error),
    /// The archive did not unpack.
    Refused(Refused),
}

impl Failed {
    /// Diagnostic for failed acquisition from `url`. Uses SR7001 to SR7004 for request failures, as index reads do.
    /// Uses `refused` for extraction failures.
    pub(crate) fn diagnostic(self, url: &str, refused: impl FnOnce(Refused) -> Diagnostic) -> Diagnostic {
        match self {
            Self::Status(status) => super::answered(url, status),
            Self::Length(length) => Diagnostic::error(
                "SR7004",
                format!("cannot fetch `{url}`: the response holds {length} bytes, more than it declares or 1 GiB"),
            ),
            Self::Net(error) => super::sparse::failure(url, &error),
            Self::Refused(Refused::Io(error)) if error.kind() == io::ErrorKind::OutOfMemory => {
                Diagnostic::error("SR0012", format!("cannot read `{url}`: {error}"))
            }
            Self::Refused(why) => refused(why),
        }
    }
}

/// The stored tree of a registry version, else the tree that it unpacks from `source`, which must have the SHA-256
/// `checksum`. Each process of one store reads an archive once, under the crash-released lock `<tree>.lock`.
/// Directories, locks, and byte feeds run on file workers, off the root ([`stream`], [`Bound::Files`]). The lock goes
/// with the unpack, so it spans the publish, and a job whose caller drops it keeps both until the job ends.
///
/// # Errors
///
/// The origin refused the request, the archive is too long or cannot be read, or it did not unpack.
pub(crate) async fn acquire(
    context: &Context,
    net: &Net,
    store: &Path,
    (registry, name, version): (&str, &str, &Version),
    checksum: Sha256,
    (source, token): (&Source, Option<&str>),
) -> Result<PathBuf, Failed> {
    let tree = store.join(store::source_dir(name, version, &checksum));
    store::Store::new(store.to_path_buf()).hold(&tree);
    let io = |error| Failed::Refused(Refused::Io(error));
    if let Some(parent) = tree.parent().map(Path::to_path_buf) {
        context
            .blocking(usize::MAX, move || fs::create_dir_all(parent))
            .await
            .map_err(io)?;
    }
    let Some(lock) = exclusive(context, &tree, Path::is_dir).await.map_err(io)? else {
        return Ok(tree);
    };
    let mut body = Body::open(net, source, token).await?;
    let (store, length) = (store.to_path_buf(), body.length());
    let (registry, name, version) = (registry.to_owned(), name.to_owned(), version.clone());
    let budget = context.buffers().clone();
    let made = context.blocking(usize::MAX, move || {
        Unpack::with_budget(budget, &store, (&registry, &name, &version), checksum, length)
    });
    let unpack = made.await.map_err(io)?;
    let feeds: Feeds<(Unpack, crate::sys::fs::Lock), PathBuf> = (
        |(unpack, _), batch| batch.consume(|bytes| unpack.feed(bytes)),
        |(unpack, lock)| (unpack.finish(), drop(lock)).0,
    );
    let (tree, _) = stream(context, &mut body, (unpack, lock), feeds, Bound::Files).await?;
    Ok(tree)
}

/// Archive body flow after response headers. Records received bytes, wait time for bytes, and feed time.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Flow {
    pub(crate) received: u64,
    pub(crate) waited: Duration,
    pub(crate) decoding: Duration,
}

/// How bytes go into the state `S` of an unpack, and how that state ends with its value `T`.
pub(crate) type Feeds<S, T> = (fn(&mut S, Batch) -> Result<(), Refused>, fn(S) -> Result<T, Refused>);

/// The minimum bytes per worker job, except the final job.
const FEED: usize = 256 << 10;

/// The body bytes waiting for the next archive worker.
#[derive(Default)]
pub(crate) struct Batch {
    chunks: Vec<Vec<u8>>,
    bytes: usize,
}

impl Batch {
    fn full(&self) -> bool {
        self.bytes >= FEED
    }

    /// Keep at most 64 buffers. Further fragments share the last buffer until the batch reaches [`FEED`].
    fn push(&mut self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.bytes += bytes.len();
        if self.chunks.len() == 64
            && let Some(last) = self.chunks.last_mut()
        {
            last.extend_from_slice(&bytes);
        } else {
            self.chunks.push(bytes);
        }
    }

    /// Feeds the chunks in wire order. Each allocation drops after the decoder takes its bytes.
    pub(crate) fn consume(self, mut feed: impl FnMut(&[u8]) -> Result<(), Refused>) -> Result<(), Refused> {
        self.chunks.into_iter().try_for_each(|bytes| feed(&bytes))
    }
}

/// What bounds the feeds of an archive, which places them.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Bound {
    /// The decode, as of the xz archive of a toolchain: each job takes a CPU token.
    Cpu,
    /// The creation of files, as of the many small files of a registry archive: each job takes a file worker. A volume
    /// that orders the updates of its metadata, as APFS does, gives no more files to more threads, only more work.
    Files,
}

/// Runs `work` as `bound` places it: on a CPU token of `runtime`, or on one of its file workers.
async fn placed<T: Send + 'static>(
    runtime: &Context,
    bound: Bound,
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    match bound {
        Bound::Cpu => runtime.tokens().run(work).await,
        Bound::Files => Ok(runtime.blocking(usize::MAX, work).await),
    }
}

/// What a stream of an archive takes next: a feed that ended, with the state, or the next bytes of the body, with the body.
enum Next<'b, S> {
    Fed(io::Result<(Result<(), Refused>, Duration, S)>),
    Read(Result<Option<Vec<u8>>, Failed>, &'b mut Body),
}

/// Streams `body` into `state` through `feed`, then gives `state` to `finish`, each off the root as `bound` places it.
/// Each worker takes ownership of the chunk buffers. One batch can fill while the worker consumes the previous batch.
/// A full batch stops body reads until the worker finishes.
/// `state` goes into each job and comes back from it, so a job whose caller drops it keeps the state until the job ends.
///
/// # Errors
///
/// The body fails, or a feed or `finish` refuses the archive.
pub(crate) async fn stream<S: Send + 'static, T: Send + 'static>(
    runtime: &Context,
    body: &mut Body,
    state: S,
    (feed, finish): Feeds<S, T>,
    bound: Bound,
) -> Result<(T, Flow), Failed> {
    type Pending<'f, T> = Option<Pin<Box<dyn Future<Output = T> + 'f>>>;
    let (mut received, mut waited, mut decoding) = (0, Duration::ZERO, Duration::ZERO);
    let (mut state, mut body) = (Some(state), Some(body));
    let (mut feeding, mut reading): (Pending<'_, Next<'_, S>>, Pending<'_, Next<'_, S>>) = (None, None);
    let (mut batch, mut ended, mut asked) = (Batch::default(), false, Instant::now());
    loop {
        if feeding.is_none()
            && (batch.full() || (ended && !batch.chunks.is_empty()))
            && let Some(mut held) = state.take()
        {
            let incoming = std::mem::take(&mut batch);
            let fed = placed(runtime, bound, move || {
                let started = Instant::now();
                let fed = feed(&mut held, incoming);
                (fed, started.elapsed(), held)
            });
            feeding = Some(Box::pin(async move { Next::Fed(fed.await) }));
        }
        if ended && feeding.is_none() {
            break;
        }
        if !ended
            && !batch.full()
            && let Some(body) = body.take()
        {
            asked = Instant::now();
            reading = Some(Box::pin(async move { Next::Read(body.next(runtime).await, body) }));
        }
        let next = std::future::poll_fn(|context| {
            for pending in [&mut feeding, &mut reading] {
                if let Some(future) = pending
                    && let Poll::Ready(next) = future.as_mut().poll(context)
                {
                    *pending = None;
                    return Poll::Ready(next);
                }
            }
            Poll::Pending
        })
        .await;
        match next {
            Next::Fed(result) => {
                let (fed, took, held) = result.map_err(|error| Failed::Refused(Refused::Io(error)))?;
                (state, decoding) = (Some(held), decoding + took);
                fed.map_err(Failed::Refused)?;
            }
            Next::Read(read, back) => {
                (body, waited) = (Some(back), waited + asked.elapsed());
                match read? {
                    Some(bytes) => {
                        received += bytes.len() as u64;
                        batch.push(bytes);
                    }
                    None => ended = true,
                }
            }
        }
    }
    let state = state.expect("no feed runs at the end of the body");
    let finished = placed(runtime, bound, move || finish(state))
        .await
        .map_err(|error| Failed::Refused(Refused::Io(error)))?;
    let flow = Flow {
        received,
        waited,
        decoding,
    };
    Ok((finished.map_err(Failed::Refused)?, flow))
}

/// The archive byte source: a URL or file. Files include archives in local dist or index directories.
#[derive(Debug)]
pub(crate) enum Source {
    Url(String),
    File(PathBuf),
    /// An open regular file from the Cargo cache, with its length at open.
    Cached(Arc<File>, u64),
}

impl Source {
    /// Opens a Cargo archive once. A missing or nonregular file has no archive bytes.
    pub(crate) fn cached(path: &Path) -> Result<Option<Self>, Failed> {
        let (file, metadata) = match crate::sys::fs::open_regular(path).at(path) {
            Ok(Some(regular)) => regular,
            Ok(None) => return Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Failed::Refused(Refused::Io(error))),
        };
        let length = metadata.len();
        if length > DOWNLOAD {
            return Err(Failed::Length(length));
        }
        Ok(Some(Self::Cached(Arc::new(file), length)))
    }
}

/// The bytes of an archive in a file that one read takes.
const CHUNK: usize = 1 << 20;

/// The bytes of an archive as they come: a download, or the reads of a file.
pub(crate) enum Body {
    Net(Download),
    File {
        file: Arc<File>,
        /// The original and remaining bytes of a cache file. Configured local sources set no compressed limit.
        cache: Option<(u64, u64)>,
    },
}

impl Body {
    /// The body of the archive at `source`, with `token` as the credential of a download when it has one.
    ///
    /// # Errors
    ///
    /// The request failed, its status is not 200, or its head declares more than 1 GiB, or the file cannot be opened.
    pub(crate) async fn open(net: &Net, source: &Source, token: Option<&str>) -> Result<Self, Failed> {
        match source {
            Source::Url(url) => Ok(Self::Net(Download::start(net, url, net::Class::Download, token).await?)),
            Source::File(path) => match File::open(path).at(path) {
                Ok(file) => Ok(Self::File {
                    file: Arc::new(file),
                    cache: None,
                }),
                Err(error) => Err(Failed::Refused(Refused::Io(error))),
            },
            Source::Cached(file, length) => Ok(Self::File {
                file: Arc::clone(file),
                cache: Some((*length, *length)),
            }),
        }
    }

    /// The length of the archive, where the head or the file gives it.
    pub(crate) fn length(&self) -> Option<u64> {
        match self {
            Self::Net(download) => download.length(),
            Self::File { file, cache } => cache
                .map(|(length, _)| length)
                .or_else(|| file.metadata().ok().map(|metadata| metadata.len())),
        }
    }

    /// The next bytes of the archive, `None` at its end. A file reads on a blocking worker of `runtime`.
    ///
    /// # Errors
    ///
    /// The request failed, or the body passes its bound, or the read of the file failed.
    pub(crate) async fn next(&mut self, runtime: &Context) -> Result<Option<Vec<u8>>, Failed> {
        let (file, cache) = match self {
            Self::Net(download) => return download.next().await,
            Self::File { file, cache } => (Arc::clone(file), cache),
        };
        // A single extra byte detects growth even after a read exactly filled the original length.
        let capacity = cache.map_or(CHUNK, |(_, left)| CHUNK.min(usize::try_from(left + 1).unwrap_or(CHUNK)));
        let bytes = runtime
            .blocking(capacity, move || -> io::Result<Vec<u8>> {
                let mut bytes = vec![0; capacity];
                let read = (&*file).read(&mut bytes)?;
                bytes.truncate(read);
                Ok(bytes)
            })
            .await
            .map_err(|error| Failed::Refused(Refused::Io(error)))?;
        if let Some((length, left)) = cache {
            *left = left
                .checked_sub(bytes.len() as u64)
                .ok_or(Failed::Length(*length + 1))?;
        }
        Ok((!bytes.is_empty()).then_some(bytes))
    }
}

/// Streams an archive body through `sys::net` within download bounds. Requires status 200 and at most the response
/// `content-length`, or 1 GiB.
#[derive(Debug)]
pub(crate) struct Download {
    response: net::Response,
    length: Option<u64>,
    received: u64,
}

impl Download {
    /// The GET of `url` in `class`, with `token` as its credential when it has one, once its head arrives.
    ///
    /// # Errors
    ///
    /// The request failed, its status is not 200, or its head declares more than 1 GiB.
    pub(crate) async fn start(net: &Net, url: &str, class: net::Class, token: Option<&str>) -> Result<Self, Failed> {
        let request = net::Request {
            method: net::Method::Get,
            url: url.to_owned(),
            class,
            fields: (token.iter())
                .map(|token| ("authorization".to_owned(), (*token).to_owned()))
                .collect(),
            body: None,
        };
        let mut response = net.fetch(request);
        while let Some(part) = response.next().await.map_err(Failed::Net)? {
            let net::Part::Head { status, fields } = part else {
                continue;
            };
            if status != 200 {
                return Err(Failed::Status(status));
            }
            let length =
                (fields.get(b"content-length")).and_then(|value| std::str::from_utf8(value).ok()?.parse::<u64>().ok());
            if let Some(declared) = length.filter(|&declared| declared > DOWNLOAD) {
                return Err(Failed::Length(declared));
            }
            return Ok(Self {
                response,
                length,
                received: 0,
            });
        }
        Err(Failed::Status(0))
    }

    /// The length that the head declares.
    pub(crate) const fn length(&self) -> Option<u64> {
        self.length
    }

    /// The next bytes of the body, `None` at its end.
    ///
    /// # Errors
    ///
    /// The request failed, or the body passes the length that its head declares, or 1 GiB.
    pub(crate) async fn next(&mut self) -> Result<Option<Vec<u8>>, Failed> {
        while let Some(part) = self.response.next().await.map_err(Failed::Net)? {
            if let net::Part::Body(bytes) = part {
                self.received += bytes.len() as u64;
                if self.received > self.length.unwrap_or(DOWNLOAD) {
                    return Err(Failed::Length(self.received));
                }
                return Ok(Some(bytes));
            }
        }
        Ok(None)
    }
}

/// Takes the artifact lock, or returns `None` if another writer published the artifact.
/// Contention waits in the kernel for at most ten minutes.
pub(crate) async fn exclusive(
    runtime: &Context,
    path: &Path,
    made: fn(&Path) -> bool,
) -> io::Result<Option<crate::sys::fs::Lock>> {
    use crate::sys::fs::{LockFile, try_lock, wait_lock, waited};
    let owned = path.to_path_buf();
    let open = move || {
        if made(&owned) {
            return Ok(rt::Acquisition::Ready(None));
        }
        let mut lock = LockFile::at(&owned.with_added_extension("lock"))?;
        let finish = move |lock: LockFile| (!made(&owned)).then(|| lock.into_lock());
        match lock.take(try_lock) {
            Ok(()) => Ok(rt::Acquisition::Ready(finish(lock))),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                Ok(rt::Acquisition::Wait(move |cancel: &std::sync::atomic::AtomicBool| {
                    lock.take(|file| waited(file, cancel, wait_lock))?;
                    Ok(finish(lock))
                }))
            }
            Err(error) => Err(error),
        }
    };
    let limit = Duration::from_secs(600);
    let deadline = Instant::now() + limit;
    let claim = rt::Claims::new(1)
        .work(runtime, open, rt::sleep(limit))
        .expect("one artifact takes one lock");
    match claim.await {
        Err(error) if error.kind() == io::ErrorKind::Interrupted && Instant::now() >= deadline => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("waited ten minutes for the artifact at `{}`", path.display()),
        )),
        result => result.map(rt::Claim::into_inner),
    }
}

#[cfg(test)]
mod tests;
