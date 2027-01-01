//! The local store. Its calls block, so the executor runs them as jobs.
//!
//! ```text
//! <store>/
//!   CACHEDIR.TAG                          the tag that backup tools skip
//!   out/<name>/                           output directories, then read-only
//!   out/<name>/CACHEDIR.TAG               the tag of the output directory of the run of a build script
//!   out/<name>/<profile>/build/<package>-<hash>/out/  `OUT_DIR` of that run
//!   out/<name>/source/<tree>/<dir>/       the private copy of the package of a run, or a link to its tree
//!   out/<digest>-metadata-v1/            verified provisional metadata shared by active consumers
//!   results-v<N>/<key>                    result records
//!   results-v<N>/<key>.revoked            the last disputed record of that key, outside the lookup path
//!   formats-v<N>/<key>                    the result of the format check of a crate root
//!   empty-v<N>/clippy.toml                an empty configuration of Clippy
//!   invocations-v<N>/<digest>             observed path sets of an invocation
//!   index-v<N>/<key>                      parsed index files
//!   locks-v<N>/<digest>                   the note of each lock whose records solve together
//!   locks-v1/claim-<key>.lock             the lock of each claim: of an invocation, of the prediction of an
//!                                         incremental compile, of a final file, or of a probe. A sweep removes a
//!                                         free one
//!   src-v<N>/<name>-<version>-<checksum>  the unpacked archive of a registry version, read-only
//!   src-v<N>/git-<revision>               the tree of a git revision with its submodules, read-only
//!   views-v<N>/<name>                     the facts of a view and its served Cargo files, read-only
//!   git-v<N>/<name>                       the bare cache of one git origin, and its lock
//!   receipts-v<N>/reviews/<sha256>        signed version reviews, independent of current trust
//!   receipts-v<N>/<tree>                  the receipt of each source tree
//!   receipts-v<N>/package/<tree>          the receipt of each archive of `sr package`
//!   toolchains-v<N>/                      each toolchain that subrosa installs, by its files
//!   digests-v<N>/<name>, probes-v<N>/<name> notes of large files and of probes (`sys::fs`)
//!   materialized-v<N>/<name>              notes of final artifact clones and copies
//!   fetches-v<N>/<name>                   the note of each index file that subrosa fetched: its validator and digest
//!   blobs-v<N>/<digest>                   the output of each run unit, by its content
//!   state/<workspace-id>/                 engine state, one file for each build of subrosa
//!   incr-v<N>/<workspace-id>/<unit>-<mode> incremental slots, each with its lock beside it
//!   dwo-v1/<unit>-<mode>/                 the split debug files of the incremental Linux compiles of a unit
//!   tmp/<operation-id>/                   the private files of an operation, and its lock
//!   gc-v2/                                the sweep and growth records, their locks, and the trash
//! ```
//!
//! The name of each area of records carries the format version of its records. So two
//! versions of subrosa on one store never read or delete the records of the other. `out/` and `tmp/` are shared.

pub(crate) mod claim;
pub(crate) mod team;

/// An immutable object store. Publication preserves the first complete object at its address.
pub(crate) trait Backend {
    /// The address retained by the caller after publication.
    type Address;

    /// Publishes a staged file whose producer verified its digest and length.
    async fn put_blob(
        &self,
        runtime: &crate::sys::rt::Context,
        file: PathBuf,
        digest: B3,
        length: u64,
    ) -> io::Result<Self::Address>;
}

impl Backend for Store {
    type Address = PathBuf;

    async fn put_blob(
        &self,
        runtime: &crate::sys::rt::Context,
        file: PathBuf,
        digest: B3,
        length: u64,
    ) -> io::Result<PathBuf> {
        let store = self.clone();
        runtime
            .blocking(0, move || store.publish_blob(&file, digest, length))
            .await
    }
}

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::{
    digest::{self, B3, Domain, Encoder, Leaves, Sha256},
    format::{
        native,
        record::{self, Kind},
        rustc::{self, Reported},
        state::{Decoder, Persist, Writer},
    },
    sys::{
        fs::{At, Holder, Stat, boot, flush, protect, settle},
        rt::{Budget, Listing, Mutex, Tokens},
    },
    toolchain::Found,
};

const RESULT: (Kind, u8) = (Kind::Result, 15);
const INVOCATION: (Kind, u8) = (Kind::Invocation, 4);
/// Version 2 records the files of each dependency specification.
pub(crate) const INDEX: (Kind, u8) = (Kind::Index, 2);
const CHECKED: (Kind, u8) = (Kind::Checked, 1);
const RECEIPT: (Kind, u8) = (Kind::Receipt, 1);
const COMPONENT: (Kind, u8) = (Kind::Component, 1);
/// The directory of an empty `clippy.toml`, which a Clippy compile reads when the root has no configuration.
pub(crate) const EMPTY: &str = "empty-v1";
const FORMAT: (Kind, u8) = (Kind::Format, 1);
const VIEW: (Kind, u8) = (Kind::View, 1);
const PACKAGE: (Kind, u8) = (Kind::PackageReceipt, 1);
pub(super) const METADATA: &str = "-metadata-v1";
/// The version of the normalization of the tree digest of a receipt.
const NORMALIZATION: u8 = 1;
/// The most path sets that an invocation record keeps, newest first.
const SETS: usize = 8;
/// The hex digits of a name: the first 16 bytes of a digest.
const NAME: usize = 32;

/// Result names by invocation, read once when an invocation index is missing but its first output survives.
pub(crate) type ResultIndex = std::sync::OnceLock<Vec<(B3, OsString)>>;

#[derive(Clone, Debug)]
pub(crate) struct Store {
    root: PathBuf,
}

/// What a result record holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Recorded {
    /// The output directory relative to the store. Test passes and draft source errors publish no files.
    pub(crate) dir: String,
    pub(crate) tree: B3,
    /// Each artifact that the action reported, by its name in the directory.
    pub(crate) artifacts: Vec<(String, B3)>,
    /// Each file of the directory that a path in `target/` can share, by its name, with its stat at the seal
    /// ([`Store::share`]): the final file of a link, and each file that the linker wrote beside it.
    pub(crate) shared: Vec<(String, Stat)>,
    /// The digest of each artifact that the action consumed.
    pub(crate) consumed: Vec<B3>,
    /// The output directory of each run of a build script and of each artifact file that the action consumed, and of
    /// each library whose objects an Apple link names, sorted. The key holds the digests of their files, not the path,
    /// but the output can hold the path through `env!("OUT_DIR")`, `env!("CARGO_BIN_FILE_<DEP>")`, or the debug map of
    /// the link. So a take holds each directory and refuses the result when one is gone. Do not key the path: each run
    /// of a build script with equal output would then compile each crate that reads `OUT_DIR` again.
    pub(crate) runs: Vec<String>,
    pub(crate) observed: Observed,
    /// The diagnostics of the action, as rustc rendered them, or the warnings of a build script.
    pub(crate) diagnostics: Vec<Reported>,
    /// What the run of a build script discovered.
    pub(crate) found: Option<Found>,
    /// The microseconds that the process of the action ran.
    pub(crate) duration: u64,
    /// The microseconds that it ran before the metadata of its compile was ready, or 0.
    pub(crate) front: u64,
    /// Never [`Purity::Impure`].
    pub(crate) purity: Purity,
    /// The operation that created the record.
    pub(crate) operation: String,
}

impl Recorded {
    /// A result that publishes no files. Its inputs still require the usual checks on reuse.
    pub(crate) fn without_output(operation: &Operation, observed: Observed, purity: Purity, duration: u64) -> Self {
        Self {
            dir: String::new(),
            tree: B3::from_bytes([0; 32]),
            artifacts: Vec::new(),
            shared: Vec::new(),
            consumed: Vec::new(),
            runs: Vec::new(),
            observed,
            diagnostics: Vec::new(),
            found: None,
            duration,
            front: 0,
            purity,
            operation: operation.id().to_owned(),
        }
    }

    pub(crate) fn publication_key(&self, invocation: &B3, workspace: &str) -> Option<B3> {
        self.purity.key(key(invocation, &self.observed.digest()), workspace)
    }
}

/// What the trace of a run shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Purity {
    /// Each process wrote its record, and none opened a socket: the result is reused and shared. This claims the
    /// tracked inputs and the observed containment of the run, not that the run is deterministic.
    Tracked,
    /// A process started a program that wrote no record, whose identity and files the key holds, or the build script of a
    /// dependency used the network: the result is reused, and serves this machine alone.
    ToolBound,
    /// A result whose observations or effects bind it to its producer workspace. It takes a workspace-ID key ([`local`]).
    Local(String),
    /// An effect that subrosa cannot key, for this reason: the result serves its build only.
    Impure(String),
}

impl Purity {
    pub(crate) const WORKSPACE: &str = "the process can observe its workspace path";

    /// A native process can read its working directory and enumerate its environment without a named file lookup.
    pub(crate) fn in_workspace(self) -> Self {
        match self {
            Self::Tracked | Self::ToolBound => Self::Local(Self::WORKSPACE.to_owned()),
            _ => self,
        }
    }

    /// A local result takes its workspace key. An impure result has none.
    pub(crate) fn key(&self, key: B3, workspace: &str) -> Option<B3> {
        match self {
            Self::Local(_) => Some(local(&key, workspace)),
            Self::Impure(_) => None,
            Self::Tracked | Self::ToolBound => Some(key),
        }
    }
}

/// One set of inputs that a run of an invocation observed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Observed {
    /// Paths in observation order, absolute or root-relative with `/`, each by its exact name. An absent path has no
    /// digest.
    pub(crate) paths: Vec<(OsString, Look, Option<B3>)>,
    /// Each variable outside the invocation key, by its name, with the digest of its value ([`variable`]), or none when it
    /// is unset. A value can be a secret, so no record holds one.
    pub(crate) env: Vec<(String, Option<B3>)>,
}

/// An [`Observed`] set without values. An invocation record keeps path sets, so an edit of a file that a run read
/// changes no record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PathSet {
    pub(crate) paths: Vec<(OsString, Look)>,
    pub(crate) env: Vec<String>,
}

/// How a run observed a path: what its key holds of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Look {
    /// The bytes of a file.
    Content,
    /// A candidate of the native loader. Its contents or absence also key the incremental slot.
    Loader,
    /// A directory of sources, with each file under it.
    Tree,
    /// The entries of a directory that a process listed.
    Entries,
    /// The kind of a path that a process examined, or its absence.
    Kind,
    /// The kind and the change time of a path whose own rights refused a process, which a change of its rights moves.
    Rights,
    /// The complete result of this native metadata call.
    Metadata(crate::format::trace::Call),
    /// The program that a name finds on `PATH`, for a process that searched `PATH` for it.
    Search,
    /// A Cargo answer read by the run or its diagnostic, by its canonical text.
    Answer,
    /// A Cargo file that subrosa served to the run in place of the file of the workspace, by its path.
    Served,
    /// The SDK that a name finds in the developer directory of Xcode, for a process that asked `/usr/bin/xcrun` for its
    /// path or its version: its path and its version.
    Sdk,
}

/// The tag of [`Look::Sdk`]. The tags from 8 name a metadata call, and none of them is this one.
const SDK: u8 = 64;
const LOADER: u8 = 65;
const _: () = assert!(crate::format::trace::Call::of(LOADER).is_none());
const _: () = assert!(crate::format::trace::Call::of(SDK).is_none());

impl Look {
    const fn tag(self) -> u8 {
        match self {
            Self::Content => 0,
            Self::Tree => 1,
            Self::Entries => 2,
            Self::Kind => 3,
            Self::Search => 4,
            Self::Answer => 5,
            Self::Served => 6,
            Self::Rights => 7,
            Self::Sdk => SDK,
            Self::Loader => LOADER,
            Self::Metadata(call) => call as u8,
        }
    }

    const fn of(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::Content),
            1 => Some(Self::Tree),
            2 => Some(Self::Entries),
            3 => Some(Self::Kind),
            4 => Some(Self::Search),
            5 => Some(Self::Answer),
            6 => Some(Self::Served),
            7 => Some(Self::Rights),
            SDK => Some(Self::Sdk),
            LOADER => Some(Self::Loader),
            tag => match crate::format::trace::Call::of(tag) {
                Some(call) => Some(Self::Metadata(call)),
                None => None,
            },
        }
    }
}

impl Persist for crate::format::trace::Call {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        e.u8(*self as u8);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Self::of(d.u8()?)
    }
}

impl Persist for Look {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        e.u8(self.tag());
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Self::of(d.u8()?)
    }
}

impl Persist for Observed {
    fn encode(&self, w: &mut Writer<'_, impl digest::Sink>) {
        self.paths.encode(w);
        self.env.encode(w);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            paths: Persist::decode(d)?,
            env: Persist::decode(d)?,
        })
    }
}

impl Persist for PathSet {
    fn encode(&self, w: &mut Writer<'_, impl digest::Sink>) {
        self.paths.encode(w);
        self.env.encode(w);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            paths: Persist::decode(d)?,
            env: Persist::decode(d)?,
        })
    }
}

impl Observed {
    pub(crate) fn path_set(&self) -> PathSet {
        PathSet {
            paths: (self.paths.iter())
                .map(|(path, look, _)| (path.clone(), *look))
                .collect(),
            env: self.env.iter().map(|(name, _)| name.clone()).collect(),
        }
    }

    /// The path set of this set, which takes the names and copies none of them.
    pub(crate) fn into_path_set(self) -> PathSet {
        PathSet {
            paths: (self.paths.into_iter()).map(|(path, look, _)| (path, look)).collect(),
            env: self.env.into_iter().map(|(name, _)| name).collect(),
        }
    }

    pub(crate) fn digest(&self) -> B3 {
        let mut e = Encoder::new(Domain::ObservedInputs);
        e.seq(&self.paths, |e, (path, look, digest)| {
            Self::encode_path(e, path, *look, digest.as_ref());
        });
        e.seq(&self.env, |e, (name, value)| {
            e.str(name);
            e.option(value.as_ref(), Encoder::digest);
        });
        e.finish()
    }

    pub(crate) fn encode_path(e: &mut Encoder<digest::Hashing>, name: &OsStr, look: Look, value: Option<&B3>) {
        e.bytes(&native::bytes(name));
        e.tag(look.tag());
        e.option(value, Encoder::digest);
    }
}

/// The digest of the exact value of a variable, for an [`Observed`] set.
pub(crate) fn variable(value: &OsStr) -> B3 {
    B3::of(&native::bytes(value))
}

/// The workspace ID of the project rooted at `root`: the first 16 bytes of the digest of its real path, in hex. Each
/// spelling of one directory gives one ID, so an editor and a command share the results of one workspace. A root that
/// does not resolve keeps its spelling.
pub(crate) fn workspace(root: &Path) -> String {
    let real = crate::sys::fs::real(root);
    let root = real.as_deref().unwrap_or(root);
    B3::of(&native::bytes(root.as_os_str())).hex().digits(NAME).to_owned()
}

/// Resolves the saved project and its target. The state directory must name that project's workspace ID.
pub(crate) fn workspace_paths(state: &Path, id: &str) -> Option<(PathBuf, PathBuf)> {
    let root = PathBuf::from(std::fs::read_to_string(state.join("root")).ok()?);
    let out = std::fs::read_to_string(state.join(TRIAL_OUT)).ok().map(PathBuf::from);
    let manifest = root.join(crate::MANIFEST);
    let project = match &out {
        Some(_) => root.join("Cargo.toml").is_file() && !manifest.exists(),
        None => manifest.is_file(),
    };
    if !project || workspace(&root) != id {
        return None;
    }
    let target = out.unwrap_or_else(|| root.join("target"));
    Some((root, target))
}

/// The action key of an invocation with one observed set (overview §5).
pub(crate) fn key(invocation: &B3, observed: &B3) -> B3 {
    let mut e = Encoder::new(Domain::Action);
    e.digest(invocation);
    e.digest(observed);
    e.finish()
}

pub(crate) fn local(key: &B3, workspace: &str) -> B3 {
    let mut e = Encoder::new(Domain::Action);
    e.digest(key);
    e.str(workspace);
    e.finish()
}

/// What sealing an output directory found.
#[derive(Debug)]
pub(crate) struct Sealed {
    pub(crate) tree: B3,
    /// Each file at the top of the directory, by name.
    pub(crate) files: Vec<(String, B3)>,
    /// Each file that still needs the flush of the operation.
    pub(crate) written: Vec<PathBuf>,
    /// The listing that the seal read, or none when it cannot be kept.
    pub(crate) listing: Option<Listing>,
}

/// Reads at most the size of `frame` from the current file position. The caller leaves room for an extra byte.
fn read_frame<'a>(file: &fs::File, frame: &'a mut [u8]) -> io::Result<&'a [u8]> {
    let len = file.metadata()?.len();
    let len = usize::try_from(len).unwrap_or(usize::MAX).min(frame.len());
    (&*file).read_exact(&mut frame[..len])?;
    Ok(&frame[..len])
}

impl Store {
    pub(crate) const fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn path(&self, dir: &str) -> PathBuf {
        self.root.join(dir)
    }

    /// Coalesces final copies of one immutable source to one target. The short claim covers no build work.
    pub(crate) fn materialize(&self, source: &str, target: &Path) -> io::Result<()> {
        let mut claim = self.path_claim("final-file", target)?;
        claim.take(crate::sys::fs::wait_lock)?;
        crate::sys::fs::materialize(
            &self.path(source),
            target,
            Some(&self.root.join(crate::sys::fs::MATERIALIZED_NOTES)),
        )
    }

    /// Places a complete directory from a sealed output beside its executable.
    pub(crate) fn materialize_directory(&self, source: &str, target: &Path) -> io::Result<()> {
        let mut claim = self.path_claim("final-file", target)?;
        claim.take(crate::sys::fs::wait_lock)?;
        // Two stores can publish the same target. Each store recovers only its own staging directory.
        let store = B3::of(&crate::format::native::bytes(self.root.as_os_str()));
        let staging = target.with_added_extension(format!("sr-{}.tmp", store.hex().digits(32)));
        crate::sys::fs::materialize_directory(&self.path(source), target, &staging)
    }

    /// Places the file `source` of the store at `target` with no new blocks where the volume allows. When a write
    /// through a hard link reached the file, its output directory goes, so the next build makes it again, and the
    /// result is false.
    pub(crate) fn share(&self, source: &str, target: &Path, held: (Stat, Holder)) -> io::Result<bool> {
        let mut claim = self.path_claim("final-file", target)?;
        claim.take(crate::sys::fs::wait_lock)?;
        let notes = self.root.join(crate::sys::fs::MATERIALIZED_NOTES);
        let shared = crate::sys::fs::share(&self.path(source), target, &notes, held)?;
        if !shared && let Some((dir, _)) = source.rsplit_once('/') {
            crate::sys::fs::remove_protected(&self.path(dir))?;
        }
        Ok(shared)
    }

    /// Opens the claim of `path` for the writers of one `kind`, without taking its lock. Its key holds the case fold of
    /// the path, so two writers of one file take one claim on a volume that ignores case.
    pub(crate) fn path_claim(&self, kind: &str, path: &Path) -> io::Result<crate::sys::fs::LockFile> {
        let mut key = digest::B3Stream::default();
        for part in [&b"sr-"[..], kind.as_bytes(), b"-v1\0", &crate::sys::fs::folded(path)] {
            key.update(part);
        }
        self.open_claim(&key.digest())
    }

    pub(crate) fn result_path(&self, key: &B3) -> PathBuf {
        self.record_path(("results", RESULT), key)
    }

    pub(crate) fn invocation_path(&self, invocation: &B3) -> PathBuf {
        self.record_path(("invocations", INVOCATION), invocation)
    }

    /// Whether an invocation record could describe this documentation group. A group record starts with its crate
    /// count and the first crate, version, and 64 digest digits. Past 128 records, the answer is true.
    pub(crate) fn may_document(&self, count: usize, first: &str) -> io::Result<bool> {
        const LIMIT: usize = 128;
        let entries = match fs::read_dir(self.area("invocations", INVOCATION)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        let paths = entries.take(LIMIT + 1).collect::<io::Result<Vec<_>>>()?;
        if paths.len() > LIMIT {
            return Ok(true);
        }
        let mut writer = Writer::into(record::start(INVOCATION));
        writer.count(count);
        writer.count(first.len() + 64);
        let mut prefix = writer.finish();
        prefix.extend_from_slice(first.as_bytes());
        let mut bytes = vec![0; prefix.len()];
        for entry in paths {
            match fs::File::open(entry.path())?.read_exact(&mut bytes) {
                Ok(()) if bytes == prefix => return Ok(true),
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }

    /// The persistent lock of an invocation. Existing sweepers preserve `.lock` files in this area.
    fn claim_path(&self, invocation: &B3) -> PathBuf {
        self.root
            .join("locks-v1")
            .join(format!("claim-{}.lock", invocation.hex().digits(64)))
    }

    /// Opens the claim file of `invocation`, or of another key such as a probe, without taking its lock.
    pub(crate) fn open_claim(&self, invocation: &B3) -> io::Result<crate::sys::fs::LockFile> {
        let path = self.claim_path(invocation);
        within(path.parent().expect("a claim has its area"), || {
            crate::sys::fs::LockFile::at(&path)
        })
        .at(&path)
    }

    /// `<area>-v<N>/<name>`. Each area is one flat directory, so a new store makes no directory for each prefix.
    fn record_path(&self, (area, kind): (&str, (Kind, u8)), digest: &B3) -> PathBuf {
        self.area(area, kind).join(digest.hex().digits(NAME))
    }

    fn area(&self, name: &str, (_, version): (Kind, u8)) -> PathBuf {
        self.root.join(format!("{name}-v{version}"))
    }

    /// Holds the lock in `tmp/<operation-id>/` until [`Operation::end`]. Tags the store as a cache directory.
    /// The first operation of a boot recovers the trees that a crash can have cut ([`Store::recover`]).
    pub(crate) fn begin(&self, id: &str) -> io::Result<Operation> {
        self.recover()?;
        let dir = self.root.join("tmp").join(id);
        fs::create_dir_all(&dir).at(&dir)?;
        let lock = crate::sys::fs::operation_lock(&dir.join("operation.lock")).at(&dir.join("operation.lock"))?;
        crate::sys::fs::tag(&self.root).at(&self.root)?;
        // The lock comes first, so each batch that a sweep writes later lists this operation.
        self.pin();
        Ok(Operation {
            id: id.to_owned(),
            dir,
            reports: std::sync::OnceLock::new(),
            memory: std::sync::OnceLock::new(),
            _lock: lock,
            next: AtomicU64::new(0),
            slots: Mutex::default(),
            links: std::sync::OnceLock::new(),
        })
    }

    /// Creates the output directory for `prediction`. A collision adds a numeric suffix.
    /// For a build script (`run`), keep the width of the name so a saved object can take the new path.
    /// A Rust compile keeps the full prefix so APFS can find the preceding objects.
    /// Windows can refuse a name during removal. Treat up to `REFUSED` such names as taken.
    /// Grant access after creation so the directory inherits the permissions that let its user write to it.
    pub(crate) fn create_out(&self, prediction: &B3, run: bool) -> io::Result<String> {
        const REFUSED: u32 = 8;
        let hex = prediction.hex();
        let name = hex.digits(NAME);
        let parent = self.root.join("out");
        let mut refused = 0;
        for suffix in 0..=u32::MAX {
            let dir = match suffix {
                0 => name.to_owned(),
                _ if run => {
                    let tail = format!("-{suffix}");
                    format!("{}{tail}", hex.digits(NAME - tail.len()))
                }
                _ => format!("{name}-{suffix}"),
            };
            let path = parent.join(&dir);
            match within(&parent, || fs::create_dir(&path).at(&path)) {
                Ok(()) => {
                    // A name that another process removes before or during the grant is taken too.
                    #[cfg(windows)]
                    match crate::sys::fs::grant(&path) {
                        Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                        Err(error) if error.kind() == io::ErrorKind::PermissionDenied && refused < REFUSED => {
                            refused += 1;
                            continue;
                        }
                        granted => granted.at(&path)?,
                    }
                    return Ok(format!("out/{dir}"));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) if cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied && refused < REFUSED => {
                    refused += 1;
                }
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other("no output directory name is free"))
    }

    pub(crate) fn clear_out(&self, dir: &str) -> io::Result<()> {
        let path = self.path(dir);
        fs::remove_dir_all(&path).at(&path)?;
        fs::create_dir(&path).at(&path)?;
        #[cfg(windows)]
        crate::sys::fs::grant(&path).at(&path)?;
        Ok(())
    }

    pub(crate) fn remove_out(&self, dir: &str) {
        crate::sys::fs::remove_protected(&self.path(dir)).unwrap_or_default();
    }

    /// The result record of `key`. A record that does not validate is removed. A record of an operation of an earlier
    /// boot that did not end its flush validates only when the bytes of its directory still have its tree: no check of
    /// a size proves that a crash left the bytes whole.
    pub(crate) fn result(&self, key: &B3) -> Option<Recorded> {
        self.result_with_owner(key).map(|(_, record)| record)
    }

    /// The validated result together with its invocation, from the same read.
    pub(crate) fn result_with_owner(&self, key: &B3) -> Option<(B3, Recorded)> {
        let recorded = self.read_with_owner(key).ok()?;
        if recorded.is_none() {
            self.forget(key);
        }
        recorded
    }

    /// Reads and validates a result without removing an invalid record. It holds the record and each directory that it
    /// names against a sweep for the life of the operation.
    pub(crate) fn read_result(&self, key: &B3) -> io::Result<Option<Recorded>> {
        Ok(self.read_with_owner(key)?.map(|(_, record)| record))
    }

    pub(crate) fn read_with_owner(&self, key: &B3) -> io::Result<Option<(B3, Recorded)>> {
        let Some((owner, recorded)) = self.result_record(key)? else {
            return Ok(None);
        };
        if recorded.dir.is_empty() {
            return Ok(Some((owner, recorded)));
        }
        self.hold_each(std::iter::once(&recorded.dir).chain(&recorded.runs).map(Path::new));
        let valid = !self.cut(&recorded.operation) || self.tree(&recorded.dir).ok() == Some(recorded.tree);
        Ok(valid.then_some((owner, recorded)))
    }

    /// Reads the invocation and result together. The caller must check any output directories.
    pub(crate) fn result_record(&self, key: &B3) -> io::Result<Option<(B3, Recorded)>> {
        let path = self.result_path(key);
        self.hold(&path);
        let bytes = read_document(&path, crate::format::MAX_BYTES, || io::ErrorKind::InvalidData.into())?;
        Ok(decode_result(&bytes).and_then(|(named, owner, record)| (named == *key).then_some((owner, record))))
    }

    /// Removes the result record of `key`, so that the next record of the key takes its place.
    pub(crate) fn forget(&self, key: &B3) {
        fs::remove_file(self.result_path(key)).unwrap_or_default();
    }

    pub(crate) fn revoked_path(&self, key: &B3) -> PathBuf {
        self.result_path(key).with_extension("revoked")
    }

    /// Move the disputed record out of lookup. Its output still roots it in a sweep.
    /// Leave both output directories for inspection.
    /// Serialize verifiers so a late verdict cannot remove a replacement for the same key.
    pub(crate) fn revoke(&self, key: &B3, saved: &Recorded) -> io::Result<()> {
        let path = self.result_path(key);
        let mut claim = self.path_claim("revoke", &path)?;
        claim.take(crate::sys::fs::try_lock).at(&path)?;
        match self.result_record(key) {
            Ok(Some((_, current))) if current.operation != saved.operation || current.dir != saved.dir => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        fs::rename(&path, self.revoked_path(key)).at(&path)
    }

    pub(crate) fn blob_path(&self, digest: &B3) -> PathBuf {
        self.root.join(BLOBS).join(digest.hex().digits(NAME))
    }

    /// Publishes the completed file at `temporary` under its content digest and accounts for new bytes once.
    pub(crate) fn publish_blob(&self, temporary: &Path, digest: B3, length: u64) -> io::Result<PathBuf> {
        settle(temporary).at(temporary)?;
        let path = self.blob_path(&digest);
        // A record of this run can name an existing blob. A sweep must age it from this write.
        self.hold(&path);
        match publish_file(temporary, &path) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                crate::sys::fs::renew(&path).at(&path).map(|()| path)
            }
            Err(error) => Err(error),
            Ok(()) => {
                self.grew(Class::Blobs, length);
                Ok(path)
            }
        }
    }

    /// Gives the file at `path` a new change time when it is a blob of this store, so a sweep ages the blob from this
    /// use. Another path stays as it is.
    pub(crate) fn renew_blob(&self, path: &Path) -> io::Result<()> {
        let real = |path: &Path| crate::sys::fs::real(path).ok();
        let (Some(file), Some(blobs)) = (real(path), real(&self.root.join(BLOBS))) else {
            return Ok(());
        };
        let (Some(name), true) = (file.file_name(), file.parent() == Some(blobs.as_path())) else {
            return Ok(());
        };
        self.hold(&Path::new(BLOBS).join(name));
        crate::sys::fs::renew(&file)
    }

    /// The result of the format check of `key`: the digest of the blob of the diff that rustfmt printed, or none for no
    /// drift. A record whose blob is gone goes too, because the record of a key that exists wins.
    pub(crate) fn format(&self, key: &B3) -> Option<Option<B3>> {
        let path = self.record_path(("formats", FORMAT), key);
        let drift = drift(&path)?;
        if let Some(blob) = drift.map(|blob| self.blob_path(&blob)) {
            self.hold(&blob);
            if !blob.is_file() {
                fs::remove_file(&path).unwrap_or_default();
                return None;
            }
        }
        Some(drift)
    }

    pub(crate) fn index(&self, key: &B3) -> Option<record::Body> {
        record::read(fs::read(self.record_path(("index", INDEX), key)).ok()?, INDEX)
    }

    /// Creates the index record of `key`, or keeps the valid record that exists. A write needs no temporary file or
    /// flush: a torn record does not validate, and the next writer replaces it.
    pub(crate) fn write_index(&self, key: &B3, record: Vec<u8>) -> io::Result<()> {
        let path = self.record_path(("index", INDEX), key);
        let bytes = record::seal(record);
        let create = || {
            let mut file = within(path.parent().unwrap_or(&path), || {
                fs::File::options().write(true).create_new(true).open(&path)
            })?;
            file.write_all(&bytes)
        };
        match create() {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && self.index(key).is_none() => {
                fs::remove_file(&path)?;
                create()
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            created => created,
        }
    }

    /// The payload of the note of `key` in `notes`. A read stops after the bound of `notes`, and a payload past it is no
    /// note.
    pub(crate) fn note(&self, notes: Notes, key: &str) -> Option<Vec<u8>> {
        self.read_note(notes, key).ok()
    }

    pub(crate) fn read_note(&self, notes: Notes, key: &str) -> io::Result<Vec<u8>> {
        let (area, bound) = notes.area();
        crate::sys::fs::read_fetched(&self.root.join(area), &notes.key(key), bound)
    }

    /// Notes `payload` for `key` in `notes`, in place of its note. A payload past the bound of `notes` writes an empty
    /// payload, except for an inventory, where an empty payload means zero tests.
    pub(crate) fn write_note(&self, notes: Notes, key: &str, payload: &[u8]) {
        // The caller can recompute an ordinary note.
        drop(self.keep_note(notes, key, payload));
    }

    pub(crate) fn keep_note(&self, notes: Notes, key: &str, payload: &[u8]) -> io::Result<()> {
        let (area, bound) = notes.area();
        let fits = payload.len() <= bound;
        // An empty inventory means the harness has no cases. Never substitute one for an oversized list.
        if !fits && notes == Notes::List {
            return Err(io::Error::other("test inventory exceeds 64 MiB"));
        }
        crate::sys::fs::keep_fetched(&self.root.join(area), &notes.key(key), if fits { payload } else { &[] })?;
        fits.then_some(())
            .ok_or_else(|| io::Error::other("note exceeds its size limit"))
    }

    /// Reads the accepted checkpoint. Only a missing file starts a new history.
    pub(crate) fn checkpoint(&self, key: &str, bound: usize) -> io::Result<Option<Vec<u8>>> {
        match crate::sys::fs::read_fetched(&self.root.join(LOG_NOTES), key, bound) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            result => result.map(Some),
        }
    }

    /// Orders the checkpoint before the first proof mark that depends on it.
    pub(crate) fn keep_checkpoint(&self, key: &str, text: &[u8]) -> io::Result<()> {
        let dir = self.root.join(LOG_NOTES);
        let name = crate::sys::fs::keep_fetched(&dir, key, text)?;
        crate::sys::fs::order(&[dir.join(name.digits(32))], &[dir.clone(), self.root.clone()], &dir)
    }

    /// Keep a verified review by content. Trust always comes from the current machine settings.
    pub(crate) fn keep_review(&self, note: &str) -> io::Result<Sha256> {
        let dir = self.area("receipts", RECEIPT).join("reviews");
        let digest = Sha256::of(note.as_bytes());
        let hex = digest.hex();
        let name = hex.digits(64);
        match read_note(&dir.join(name), crate::format::log::NOTE_LIMIT, || {
            io::Error::other("invalid review receipt")
        }) {
            Ok(held) if held == note => (),
            Ok(_) => return Err(io::Error::other("review receipt differs from its digest")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                within(&dir, || crate::sys::fs::write_whole(&dir, name, note.as_bytes()))?
            }
            Err(e) => return Err(e),
        }
        Ok(digest)
    }

    /// Writes the receipt of the tree `dir` (overview §9.4). Gives its file, for the flush.
    pub(crate) fn receipt(&self, dir: &str, registry: &str, archive: &Sha256, tree: &B3) -> io::Result<PathBuf> {
        let path = self.receipt_path(dir);
        let mut e = Encoder::into(record::start(RECEIPT));
        e.str(registry);
        e.bytes(archive.as_bytes());
        e.u8(NORMALIZATION);
        e.digest(tree);
        let bytes = record::seal(e.into_bytes());
        within(path.parent().unwrap_or(&path), || fs::write(&path, &bytes))?;
        Ok(path)
    }

    /// Writes the receipt of the path package `dir` in `workspace` (overview §9.4).
    pub(crate) fn path_receipt(&self, workspace: &str, dir: &str, actions: &[(B3, bool, B3)]) -> io::Result<()> {
        let name = format!("{workspace}-{}", B3::of(dir.as_bytes()).hex().digits(NAME));
        let path = self.area("receipts", RECEIPT).join("path").join(name);
        let mut e = Encoder::into(record::start(RECEIPT));
        e.str(dir);
        e.seq(actions, |e, (unit, run, observed)| {
            e.digest(unit);
            e.bool(*run);
            e.digest(observed);
        });
        let bytes = record::seal(e.into_bytes());
        within(path.parent().unwrap_or(&path), || fs::write(&path, &bytes))
    }

    /// Gives its file, for the flush.
    pub(crate) fn git_receipt(&self, dir: &str, receipt: &GitReceipt) -> io::Result<PathBuf> {
        let path = self.receipt_path(dir);
        let mut w = Writer::into(record::start(RECEIPT));
        receipt.encode(&mut w);
        let bytes = record::seal(w.finish());
        within(path.parent().unwrap_or(&path), || fs::write(&path, &bytes))?;
        Ok(path)
    }

    /// Writes the receipt of the archive of `name` at `version` in one atomic replace. Gives its file, for the flush.
    pub(crate) fn package_receipt(
        &self,
        (name, version): (&str, &str),
        receipt: &PackageReceipt,
    ) -> io::Result<PathBuf> {
        let tree = source_dir(name, version, &receipt.sha256);
        let name = tree_name(&tree);
        let dir = self.area("receipts", RECEIPT).join("package");
        let mut w = Writer::into(record::start(PACKAGE));
        receipt.encode(&mut w);
        let bytes = record::seal(w.finish());
        within(&dir, || crate::sys::fs::write_whole(&dir, name, &bytes))?;
        Ok(dir.join(name))
    }

    pub(crate) fn read_package_receipt(
        &self,
        (name, version): (&str, &str),
        sha256: &Sha256,
    ) -> Option<PackageReceipt> {
        let tree = source_dir(name, version, sha256);
        let name = tree_name(&tree);
        let bytes = fs::read(self.area("receipts", RECEIPT).join("package").join(name)).ok()?;
        package_receipt(&bytes)
    }

    pub(crate) fn receipt_path(&self, dir: &str) -> PathBuf {
        self.area("receipts", RECEIPT).join(tree_name(dir))
    }

    pub(crate) fn read_git_receipt(&self, dir: &str) -> Option<GitReceipt> {
        git_receipt(&fs::read(self.receipt_path(dir)).ok()?)
    }

    pub(crate) fn git_cache(&self, format: &str, canonical: &str) -> PathBuf {
        let mut key = Encoder::new(Domain::Fingerprint);
        key.str(format);
        key.str(canonical);
        self.root.join(GIT).join(key.finish().hex().digits(NAME))
    }

    pub(crate) fn toolchains(&self, part: &str) -> PathBuf {
        self.root.join(TOOLCHAINS).join(part)
    }

    pub(crate) fn manifest_path(&self, digest: &Sha256) -> PathBuf {
        self.toolchains("manifests").join(digest.hex().digits(NAME))
    }

    /// The channel manifest whose SHA-256 is `digest`, held against a sweep.
    pub(crate) fn manifest(&self, digest: &Sha256) -> Option<Vec<u8>> {
        let path = self.manifest_path(digest);
        self.hold(&path);
        let bytes = fs::read(path).ok()?;
        (Sha256::of(&bytes) == *digest).then_some(bytes)
    }

    /// Keeps the verified manifest under its digest. A failed write costs one request later.
    pub(crate) fn keep_manifest(&self, digest: Sha256, bytes: &[u8]) {
        let dir = self.toolchains("manifests");
        let name = digest.hex();
        drop(fs::create_dir_all(&dir).and_then(|()| crate::sys::fs::write_whole(&dir, name.digits(NAME), bytes)));
    }

    pub(crate) fn component(&self, id: &str) -> Option<record::Body> {
        record::read(fs::read(self.toolchains("components").join(id)).ok()?, COMPONENT)
    }

    /// Writes the record of the component `id` in one replacement.
    pub(crate) fn write_component(&self, id: &str, write: impl FnOnce(&mut Vec<u8>)) -> io::Result<()> {
        let components = self.toolchains("components");
        let mut bytes = record::start(COMPONENT);
        write(&mut bytes);
        let bytes = record::seal(bytes);
        within(&components, || {
            crate::sys::fs::replace(&components.join(id), &bytes).map_err(|(error, _)| error)
        })
    }

    /// Whether the records of the lock whose bytes have the digest `lock` solve together.
    pub(crate) fn checked(&self, lock: &B3) -> bool {
        self.record_path(("locks", CHECKED), lock).exists()
    }

    /// A note that cannot be written costs one more check in a later run.
    pub(crate) fn check(&self, lock: &B3) {
        let path = self.record_path(("locks", CHECKED), lock);
        within(path.parent().unwrap_or(&path), || fs::File::create(&path).map(drop)).unwrap_or_default();
    }

    pub(crate) fn sets(&self, invocation: &B3) -> Vec<PathSet> {
        self.invocation(invocation).map(|(_, sets)| sets).unwrap_or_default()
    }

    /// Recover lookup hints from complete result records. The caller checks every observed input before reuse.
    /// A cold compile has no first output, so it reads no result headers. A command inspects at most 65,536 headers.
    pub(crate) fn recover_sets(&self, invocation: &B3, first: &B3, index: &ResultIndex) -> Vec<PathSet> {
        if index.get().is_none() && !self.root.join("out").join(first.hex().digits(NAME)).is_dir() {
            return Vec::new();
        }
        let area = self.area("results", RESULT);
        let records = index.get_or_init(|| {
            // A missing or unreadable header supplies no hint. The normal lookup can still compile.
            let mut records: Vec<_> = fs::read_dir(&area)
                .into_iter()
                .flatten()
                .take(65_536)
                .flatten()
                .filter_map(|entry| Some((head(&entry.path())?.2, entry.file_name())))
                .collect();
            records.sort_unstable();
            records
        });
        let mut sets = Vec::new();
        let first = records.partition_point(|(owner, _)| owner < invocation);
        // Read at most 64 matching records to recover the eight path sets of an index.
        for (_, name) in records[first..]
            .iter()
            .take_while(|(owner, _)| owner == invocation)
            .take(64)
        {
            let Some((_, owner, result)) = fs::read(area.join(name)).ok().and_then(|bytes| decode_result(&bytes))
            else {
                continue;
            };
            let set = result.observed.into_path_set();
            if owner == *invocation && !sets.contains(&set) {
                sets.push(set);
                if sets.len() == SETS {
                    break;
                }
            }
        }
        sets
    }

    /// The invocation as text, and its path sets, newest first. Holds the record against a sweep.
    pub(crate) fn invocation(&self, invocation: &B3) -> Option<(Vec<String>, Vec<PathSet>)> {
        let path = self.invocation_path(invocation);
        self.hold(&path);
        let bytes = fs::read(&path).ok()?;
        let mut d = Decoder::new(record::open(&bytes, INVOCATION)?);
        let lines = Persist::decode(&mut d)?;
        let sets = Persist::decode(&mut d)?;
        d.rest().is_empty().then_some((lines, sets))
    }

    /// Whether a crash can have cut the operation `id`: one of an earlier boot whose mark stays, because its flush did
    /// not end. A reader then checks each tree of it. No process of this boot owns such a mark, so a held lock of it is
    /// the question of another command.
    pub(crate) fn cut(&self, id: &str) -> bool {
        !this_boot(id)
            && !matches!(
                self.root.join("tmp").join(id).join("operation.lock").try_exists(),
                Ok(false)
            )
    }

    /// Whether the store holds the pending mark of an operation of an earlier boot. A crash can then have lost
    /// outputs that a state of that boot names.
    pub(crate) fn unflushed_before_boot(&self) -> bool {
        boot().is_some()
            && fs::read_dir(self.root.join("tmp")).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|entry| !this_boot(&entry.file_name().to_string_lossy()))
            })
    }

    pub(crate) fn tree(&self, dir: &str) -> io::Result<B3> {
        walk(
            (&self.root, &self.path(dir)),
            None,
            (&mut Vec::new(), &mut 0),
            None,
            (None, None),
        )
    }

    /// Whether the output of `recorded` still has its tree. The first artifact counts by its recorded digest, so this
    /// reads only the bytes of the files beside it.
    pub(crate) fn holds(&self, recorded: &Recorded) -> io::Result<bool> {
        let tree = walk(
            (&self.root, &self.path(&recorded.dir)),
            None,
            (&mut Vec::new(), &mut 0),
            None,
            (recorded.artifacts.first(), None),
        )?;
        Ok(tree == recorded.tree)
    }

    /// The tree digest of the output of `recorded` as its seal gave it ([`named`]), else that of its bytes.
    pub(crate) fn sealed(&self, recorded: &Recorded, invocation: &B3) -> io::Result<B3> {
        let named = key(invocation, &recorded.observed.digest());
        let path = self.path(&recorded.dir);
        match walk(
            (&self.root, &path),
            None,
            (&mut Vec::new(), &mut 0),
            None,
            (None, Some(&named)),
        ) {
            Ok(tree) if tree == recorded.tree => Ok(tree),
            _ => self.tree(&recorded.dir),
        }
    }
}

const FETCH_NOTES: &str = "fetches-v1";

pub(crate) const TOOLCHAINS: &str = "toolchains-v1";

const LOG_NOTES: &str = "logs-v1";

const LIST_NOTES: &str = "lists-v1";

const HISTORY_NOTES: &str = "history-v7";
/// The passes of each launch, in the form of [`HISTORY_NOTES`].
const LAUNCH_NOTES: &str = "launches-v7";
const ENVIRONMENT_NOTES: &str = "test-env-v1";
pub(crate) const ENVIRONMENT_BOUND: usize = 1 << 20;

/// The most bytes of the payload of a history note: about 160,000 cases of 100 bytes.
const HISTORY_BOUND: usize = 16 << 20;

const BLOBS: &str = "blobs-v1";

/// The notes of the results of the compilers that build scripts start (`src/exec/programs.rs`).
pub(crate) const PROGRAMS: &str = "programs-v1";

pub(crate) const VIEWS: &str = "views-v1";

/// The file beside the state of a workspace that names the output directory of a trial (overview §3.3, "Trial"). A
/// demotion and `sr clean` take that directory in place of `target/` of the root.
pub(crate) const TRIAL_OUT: &str = "out";

/// The file beside the state of a workspace that marks a command whose state is lost, such as when another command saved
/// first. No root holds the items of such a command, so the next sweep of `--ci` keeps each item.
pub(crate) const UNSAVED: &str = "unsaved";

/// The key, the invocation, and the record.
fn decode_result(bytes: &[u8]) -> Option<(B3, B3, Recorded)> {
    let mut d = Decoder::new(record::open(bytes, RESULT)?);
    let key = d.digest()?;
    let dir = d.str()?.to_owned();
    let invocation = d.digest()?;
    let tree = d.digest()?;
    let artifacts = d.seq(|d| Some((d.str()?.to_owned(), d.digest()?)))?;
    let shared = d.seq(|d| Some((d.str()?.to_owned(), (d.u64()?, d.i64()?, d.u32()?))))?;
    let consumed = d.seq(Decoder::digest)?;
    let runs = d.seq(|d| d.str().map(str::to_owned))?;
    let observed = Observed::decode(&mut d)?;
    let diagnostics = rustc::decode(&mut d)?;
    let found = d.option(Found::decode)?;
    let duration = d.u64()?;
    let front = d.u64()?;
    let purity = match d.u8()? {
        0 => Purity::Tracked,
        1 => Purity::ToolBound,
        2 => Purity::Local(d.str()?.to_owned()),
        _ => return None,
    };
    let operation = d.str()?.to_owned();
    let recorded = Recorded {
        dir,
        tree,
        artifacts,
        shared,
        consumed,
        runs,
        observed,
        diagnostics,
        found,
        duration,
        front,
        purity,
        operation,
    };
    d.rest().is_empty().then_some((key, invocation, recorded))
}

fn invocation_record(lines: &[String], sets: &[PathSet]) -> Vec<u8> {
    let mut writer = Writer::into(record::start(INVOCATION));
    writer.seq(lines, |w, line| w.str(line));
    writer.seq(sets, |w, set| set.encode(w));
    record::seal(writer.finish())
}

fn drift(path: &Path) -> Option<Option<B3>> {
    let bytes = fs::read(path).ok()?;
    let mut d = Decoder::new(record::open(&bytes, FORMAT)?);
    let drift = d.option(Decoder::digest)?;
    d.rest().is_empty().then_some(drift)
}

/// The key, the output directory, and the invocation of the result record at `path`, from its first 128 bytes.
fn head(path: &Path) -> Option<(B3, String, B3)> {
    let mut bytes = Vec::with_capacity(128);
    fs::File::open(path).ok()?.take(128).read_to_end(&mut bytes).ok()?;
    let [prefix @ .., current] = record::header(RESULT);
    let (&version, rest) = bytes.strip_prefix(&prefix)?.split_first()?;
    if version < current {
        return None;
    }
    let mut d = Decoder::new(rest);
    Some((d.digest()?, d.str()?.to_owned(), d.digest()?))
}

/// An area of the notes of the store. A note holds a payload under a key, in place of the note before it. A note that
/// cannot be written costs its work once more in a later run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notes {
    /// Cargo translations and locked withdrawal facts under their inputs and index digests.
    CargoLock,
    /// A registry validator and digest. Its key names the format of the parsed index record.
    Fetch,
    /// A checksum log validator or the checksum of a fixed channel manifest. Neither needs a parsed index.
    RawFetch,
    /// The notes of each checksum log: the latest accepted checkpoint, a lookup by byte digest, or a proven-entry mark.
    Log,
    /// The signed answers of a locked compiler. The verifier and complete probe inputs determine the key.
    Compiler,
    /// The list of each test binary.
    List,
    History,
    Launch,
    /// Diagnostic names and fingerprints. Only a result record can supply a pass.
    Environment,
    /// The digest of the content of a test program that a sweep of a CI store removed, under the key of its result.
    Program,
}

impl Notes {
    /// The area of the notes, and the most bytes of a payload.
    fn area(self) -> (&'static str, usize) {
        match self {
            Self::CargoLock => ("locks-v1", 64 << 20),
            Self::Fetch | Self::RawFetch => (FETCH_NOTES, usize::MAX),
            Self::Log => (LOG_NOTES, usize::MAX),
            Self::Compiler => (crate::sys::fs::PROBE_NOTES, crate::format::team::NOTE),
            Self::List => (LIST_NOTES, crate::format::MAX_BYTES),
            Self::History => (HISTORY_NOTES, HISTORY_BOUND),
            Self::Launch => (LAUNCH_NOTES, HISTORY_BOUND),
            Self::Environment => (ENVIRONMENT_NOTES, ENVIRONMENT_BOUND),
            Self::Program => (crate::sys::fs::DIGEST_NOTES, 32),
        }
    }

    fn key(self, key: &str) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Fetch => format!("index-v{} {key}", INDEX.1).into(),
            Self::RawFetch => format!("index-v1 {key}").into(),
            Self::Program => format!("program {key}").into(),
            Self::Compiler => format!("compiler {key}").into(),
            Self::CargoLock | Self::Log | Self::List | Self::History | Self::Launch | Self::Environment => key.into(),
        }
    }
}

fn tree_name(dir: &str) -> &str {
    dir.rsplit_once('/').map_or(dir, |(_, name)| name)
}

/// `v1` is the version of the rules that unpack the archive.
pub(crate) fn source_dir(name: &str, version: impl std::fmt::Display, checksum: &Sha256) -> String {
    format!("src-v1/{name}-{version}-{}", checksum.hex().digits(NAME))
}

const GIT: &str = "git-v1";

/// A commit names its content, so two origins of one revision share one tree.
pub(crate) fn git_dir(revision: &str) -> String {
    let hex = revision.split_once(':').map_or(revision, |(_, hex)| hex);
    format!("src-v1/git-{}", hex.get(..NAME).unwrap_or(hex))
}

/// The package name and its directory in the store for a locked registry archive or Git revision.
#[must_use]
pub fn locked_source(record: &crate::format::lock::Package) -> Option<(String, String)> {
    let (name, _, source) = crate::resolve::identity_of(&record.identity)?;
    let dir = match source {
        crate::project::Source::Registry(_) => source_dir(&name, &record.version, record.checksum.as_ref()?),
        crate::project::Source::Git { .. } => {
            let mut dir = git_dir(record.revision.as_deref()?);
            if let Some(member) = &record.dir {
                dir.push('/');
                dir.push_str(member);
            }
            dir
        }
        crate::project::Source::Path(_) => return None,
    };
    Some((name, dir))
}

/// The directory of a resolved view. Its name holds this build of subrosa, so no build serves a file that another
/// build rendered.
pub(crate) fn view_dir(record: &str) -> String {
    let mut name = Encoder::new(Domain::Fingerprint);
    name.str(&build());
    name.str(record);
    format!("{VIEWS}/{}", name.finish().hex().digits(NAME))
}

/// Writes into `lock`, the lock of a view of a toolchain, the ID of each component of the view. The caller holds the
/// lock.
pub(crate) fn name_components(mut lock: &fs::File, ids: &[String]) -> io::Result<()> {
    lock.set_len(0)?;
    lock.rewind()?;
    let mut bytes = record::start(VIEW);
    bytes.extend_from_slice(ids.join("\n").as_bytes());
    lock.write_all(&record::seal(bytes))
}

pub(crate) fn components_of(view: &Path) -> Option<Vec<String>> {
    let bytes = fs::read(view.with_added_extension("lock")).ok()?;
    let ids = std::str::from_utf8(record::open(&bytes, VIEW)?).ok()?;
    Some(ids.lines().map(str::to_owned).collect())
}

/// The file that names the last view that this build published for `workspace`. A new view takes each served file of
/// equal bytes from that view.
pub(crate) fn last_view(workspace: &str) -> String {
    format!("{}.last", view_dir(workspace))
}

/// A missing or invalid pointer supplies no file to the next view.
pub(crate) fn previous_view(last: &Path) -> Option<PathBuf> {
    let name = read_note(last, NAME, || io::ErrorKind::InvalidData.into()).ok()?;
    let parent = last.parent()?;
    (name.len() == NAME && name.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| parent.join(name))
}

pub(crate) fn git_tree_of(dir: &str) -> Option<&str> {
    let mut parts = dir.splitn(3, '/');
    let (area, tree) = (parts.next()?, parts.next()?);
    (area == "src-v1" && tree.starts_with("git-")).then(|| dir.get(..area.len() + 1 + tree.len()).unwrap_or(dir))
}

/// What the receipt of a git tree holds, beside the version of the normalization of its digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitReceipt {
    /// The origin that acquired the tree first.
    pub(crate) origin: String,
    /// The revision with its object format, as the lock writes it.
    pub(crate) revision: String,
    pub(crate) tree: B3,
    /// Each package in tree order: its name, its directory (`""` for the top), and its tree digest.
    pub(crate) packages: Vec<(String, String, B3)>,
    /// Each submodule: its path, its origin and its revision, and its tree digest.
    pub(crate) submodules: Vec<(String, (String, String), B3)>,
}

impl Persist for GitReceipt {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.origin.encode(e);
        self.revision.encode(e);
        e.u8(NORMALIZATION);
        self.tree.encode(e);
        self.packages.encode(e);
        self.submodules.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let (origin, revision) = (Persist::decode(d)?, Persist::decode(d)?);
        (d.u8()? == NORMALIZATION).then_some(())?;
        Some(Self {
            origin,
            revision,
            tree: Persist::decode(d)?,
            packages: Persist::decode(d)?,
            submodules: Persist::decode(d)?,
        })
    }
}

/// What the receipt of an archive of `sr package` holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PackageReceipt {
    /// The checksum of the registry.
    pub(crate) sha256: Sha256,
    /// The name of its blob.
    pub(crate) blob: B3,
    pub(crate) length: u64,
    /// The format of the archive (`source::FORMAT`).
    pub(crate) format: u8,
    /// Each file of the archive in byte order of its path, with its source relative to the root, and its BLAKE3. A
    /// file that subrosa generates, `Cargo.toml` or `Cargo.lock`, has no source.
    pub(crate) files: Vec<(String, Option<String>, B3)>,
    /// The real path of the root.
    pub(crate) root: String,
    pub(crate) view: B3,
    /// The identity of the toolchain of the verification, or none for `--no-verify`.
    pub(crate) verified: Option<B3>,
    /// The last step of the publish of the archive to each registry, in the order of the first publish.
    pub(crate) publications: Vec<Publication>,
}

/// The publish of an archive to one registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Publication {
    pub(crate) registry: String,
    /// The last step that ended.
    pub(crate) step: Step,
    /// The milliseconds from the end of the send until the index listed the archive, once it did.
    pub(crate) indexed: Option<u64>,
}

/// A step of a publish that ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// The index does not list the version: the send comes next.
    Checked,
    /// The send ended with no answer that proves its outcome: the index proves it next.
    Sent,
    /// The registry holds the archive.
    Published,
    /// The index listed the archive before the send, so no send went out.
    Present,
    /// No answer, and the index did not list the archive in time.
    Unknown,
}

impl Persist for PackageReceipt {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.sha256.encode(e);
        self.blob.encode(e);
        self.length.encode(e);
        e.u8(self.format);
        self.files.encode(e);
        self.root.encode(e);
        self.view.encode(e);
        self.verified.encode(e);
        self.publications.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            sha256: Persist::decode(d)?,
            blob: Persist::decode(d)?,
            length: Persist::decode(d)?,
            format: d.u8()?,
            files: Persist::decode(d)?,
            root: Persist::decode(d)?,
            view: Persist::decode(d)?,
            verified: Persist::decode(d)?,
            publications: Persist::decode(d)?,
        })
    }
}

impl Persist for Publication {
    fn encode(&self, e: &mut Writer<'_, impl digest::Sink>) {
        self.registry.encode(e);
        e.u8(self.step as u8);
        self.indexed.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some(Self {
            registry: Persist::decode(d)?,
            step: match d.u8()? {
                0 => Step::Checked,
                1 => Step::Sent,
                2 => Step::Published,
                3 => Step::Present,
                4 => Step::Unknown,
                _ => return None,
            },
            indexed: Persist::decode(d)?,
        })
    }
}

pub(crate) fn git_receipt(bytes: &[u8]) -> Option<GitReceipt> {
    let mut d = Decoder::new(record::open(bytes, RECEIPT)?);
    GitReceipt::decode(&mut d).filter(|_| d.rest().is_empty())
}

fn package_receipt(bytes: &[u8]) -> Option<PackageReceipt> {
    let mut d = Decoder::new(record::open(bytes, PACKAGE)?);
    PackageReceipt::decode(&mut d).filter(|_| d.rest().is_empty())
}

/// This build of subrosa: its version and the stamp of its executable, so a rebuilt binary never reads the state or
/// the views that an older one wrote.
pub(crate) fn build() -> String {
    let stamp = std::env::current_exe()
        .and_then(fs::metadata)
        .map(|metadata| {
            let modified = metadata.modified().map_or(0, crate::sys::fs::nanos);
            format!("{}:{modified}", metadata.len())
        })
        .unwrap_or_default();
    format!("{} {stamp}", crate::VERSION)
}

fn this_boot(id: &str) -> bool {
    boot().is_some_and(|boot| id.split('-').next() == Some(boot))
}

/// Each tree that this process published in a store, outside an output directory: its store, the nanoseconds since the
/// epoch at its publication, and each file of the tree and of its receipt. The end of the first operation that began
/// before the publication flushes it, so the mark of that operation stays until the tree is durable.
static PUBLISHED: Mutex<Vec<(PathBuf, i64, Vec<PathBuf>)>> = Mutex::new(Vec::new());

impl Store {
    pub(crate) fn published(&self, files: Vec<PathBuf>) {
        let now = crate::sys::fs::nanos(std::time::SystemTime::now());
        let mut published = PUBLISHED.lock();
        published.push((self.root.clone(), now, files));
    }
}

/// A directory that belongs to one operation. An interrupt also releases it.
#[derive(Debug)]
pub(crate) struct Private(pub(crate) PathBuf);

impl Private {
    /// Removes the directory now. Gives its path and the error of a removal that leaves a file.
    pub(crate) fn remove(mut self) -> Option<(PathBuf, io::Error)> {
        let dir = std::mem::take(&mut self.0);
        match crate::sys::fs::remove_protected(&dir) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Some((dir, error)),
            _ => None,
        }
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            // Store collection can remove any remaining files after the operation releases its lock.
            drop(crate::sys::fs::remove_protected(&self.0));
        }
    }
}

/// Makes the directory of the operation `id` in the memory of the host, with its crash-released lock. The directory goes
/// before its lock. A command that a signal ended leaves its directory, and the next one removes it here.
#[cfg(target_os = "linux")]
fn memory(id: &str) -> io::Result<(Private, crate::sys::fs::Lock)> {
    let root = crate::sys::rt::memory_root()?;
    for left in fs::read_dir(&root)? {
        let left = left?.path();
        if left.extension().is_none() && !crate::sys::fs::held(&left.join("operation")) {
            // Its command can remove it at the same time. What stays goes with the next command, or with the boot.
            drop(fs::remove_dir_all(left));
        }
    }
    // The directory takes its name once its lock is held, so a name with no held lock has no owner.
    let (new, dir) = (root.join(format!("{id}.new")), Private(root.join(id)));
    fs::create_dir(&new)?;
    let lock = crate::sys::fs::operation_lock(&new.join("operation.lock"))?;
    fs::rename(&new, &dir.0)?;
    Ok((dir, lock))
}

/// Only Linux has a memory filesystem that each host mounts.
#[cfg(not(target_os = "linux"))]
fn memory(_: &str) -> io::Result<(Private, crate::sys::fs::Lock)> {
    Err(io::ErrorKind::Unsupported.into())
}

/// The directory of the trace records of one test process ([`Operation::records`]). It goes with this value.
#[derive(Debug)]
pub(crate) struct Records(Private);

impl Records {
    /// The prefix that the records take.
    pub(crate) fn prefix(&self) -> PathBuf {
        self.0.0.join("r")
    }
}

/// The private files of one operation and its crash-released lock.
#[derive(Debug)]
pub(crate) struct Operation {
    id: String,
    dir: PathBuf,
    /// Remove reports before releasing the lock, including on cancellation.
    reports: std::sync::OnceLock<Private>,
    /// The directory for trace records in the memory of the host, when the host has one ([`memory`]).
    memory: std::sync::OnceLock<Option<(Private, crate::sys::fs::Lock)>>,
    _lock: crate::sys::fs::Lock,
    next: AtomicU64,
    /// Each incremental slot that the operation took, for its flush.
    slots: Mutex<Vec<PathBuf>>,
    /// Whether the volume of the store links a file, once a slot asked ([`Operation::slot`]).
    links: std::sync::OnceLock<bool>,
}

impl Operation {
    /// Creates the private temporary and report directories for child processes.
    pub(crate) fn prepare_runs(&self) -> io::Result<()> {
        let reports = self.reports.get_or_init(|| Private(self.reports()));
        for made in [&self.temporary(), &reports.0] {
            fs::create_dir_all(made).at(made)?;
            #[cfg(windows)]
            crate::sys::fs::grant(made).at(made)?;
        }
        Ok(())
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn temporary(&self) -> PathBuf {
        self.dir.join("tmp")
    }

    pub(crate) fn file(&self, extension: &str) -> PathBuf {
        let next = self.next.fetch_add(1, Ordering::Relaxed);
        self.dir.join(format!("{next}.{extension}"))
    }

    /// What the processes of the runs write for subrosa, and the facts that `$CARGO` answers from. No other file of
    /// subrosa is there.
    pub(crate) fn reports(&self) -> PathBuf {
        self.dir.join("reports")
    }

    /// A new path in [`Operation::reports`]. With no extension, it is the prefix of the records of a traced run.
    pub(crate) fn report(&self, extension: &str) -> PathBuf {
        let next = self.next.fetch_add(1, Ordering::Relaxed);
        self.reports().join(format!("{next}.{extension}"))
    }

    /// A new private directory for the trace records of one test process. It is in memory while the host has room there
    /// for the longest record. A test that syncs its files then never waits for the records of the other tests, which
    /// would share the journal of its disk.
    pub(crate) fn records(&self) -> io::Result<Records> {
        let next = self.next.fetch_add(1, Ordering::Relaxed);
        let memory = self.memory.get_or_init(|| memory(&self.id).ok()).as_ref();
        let parent = (memory.map(|(dir, _)| dir.0.clone()))
            .filter(|dir| crate::sys::fs::free(dir).is_ok_and(|(_, left)| left >= crate::format::trace::BOUND as u64))
            .unwrap_or_else(|| self.reports());
        let dir = parent.join(format!("{next}.records"));
        fs::create_dir(&dir).at(&dir)?;
        Ok(Records(Private(dir)))
    }

    /// Makes each file of `dir` read-only, computes its tree digest, and settles its time ([`walk`]). `run` marks the
    /// output of a build script.
    pub(crate) fn seal(
        &self,
        store: &Store,
        dir: &str,
        (tokens, budget): (&Tokens, &Budget),
        (known, named): (Option<&(String, B3)>, Option<&B3>),
        (run, slot): (bool, Option<&Slot>),
    ) -> io::Result<Sealed> {
        let (mut written, mut files, mut listed) = (Vec::new(), Vec::new(), Vec::new());
        let path = store.path(dir);
        // A consumer may already hold the released metadata. Keep its inode and separate only the linked objects.
        #[cfg(target_os = "macos")]
        let aside = match known {
            None => {
                let aside = self.file("separated");
                crate::sys::fs::separate(&path, &aside).at(&path)?.then_some(aside)
            }
            Some(_) => None,
        };
        #[cfg(not(target_os = "macos"))]
        let aside: Option<PathBuf> = None;
        let top = Top {
            #[cfg(target_os = "macos")]
            budget,
            slot,
            files: &mut files,
            listed: &mut listed,
        };
        let mut bytes = 0;
        let tree = std::thread::scope(|scope| {
            // The removal of a name moves the change time of its file, so the old names of a separated directory go
            // before the seal of the slot takes the stat of its files. The end of the operation removes what stays.
            if let Some(aside) = &aside {
                let remove = move || drop(fs::remove_dir_all(aside));
                if std::thread::Builder::new().spawn_scoped(scope, remove).is_err() {
                    remove();
                }
            }
            walk(
                (store.root(), &path),
                Some((self, tokens, run)),
                (&mut written, &mut bytes),
                Some(top),
                (known, named),
            )
        })?;
        #[cfg(target_os = "macos")]
        if !run
            && known.is_none()
            && let Some(shared) = objects::share(
                self,
                store,
                &path,
                &listed,
                // A final link names objects by action. Only content digests can rule out a match.
                if named.is_none() { &files } else { &[] },
                slot.and_then(|s| s.previous.as_deref()),
                budget,
            )
        {
            bytes = bytes.saturating_sub(shared);
        }
        if let Some(slot) = slot {
            slot.keep_split(&path, &files, &mut written)?;
        }
        store.grew(Class::Outputs, bytes);
        settle(&path).at(&path)?;
        let listing = crate::sys::fs::listing(&path, &listed, budget).ok().map(Ok);
        Ok(Sealed {
            tree,
            files,
            written,
            listing,
        })
    }

    /// Creates the record of the format check of `key`. A record that exists wins. Gives its file, for the flush.
    pub(crate) fn format(&self, store: &Store, key: &B3, drift: Option<B3>) -> io::Result<PathBuf> {
        let mut w = Writer::into(record::start(FORMAT));
        w.option(drift.as_ref(), |w, drift| w.digest(drift));
        let (path, bytes) = (store.record_path(("formats", FORMAT), key), record::seal(w.finish()));
        self.create(&path, &bytes)?;
        Ok(path)
    }

    /// Creates the result record of `key` of `invocation`, or finds the record that exists, which wins. Returns the
    /// record that the key has, and its file, for the flush. A winner with another tree is a nondeterminism finding.
    /// An older record wins only while its output and run directories still hold its result.
    /// The key, the output directory, and the invocation come first, so a sweep reads them in the first 128 bytes.
    pub(crate) fn record(
        &self,
        store: &Store,
        (key, invocation): (&B3, &B3),
        recorded: Recorded,
    ) -> io::Result<(Recorded, PathBuf)> {
        let mut w = Writer::into(record::start(RESULT));
        w.digest(key);
        w.str(&recorded.dir);
        w.digest(invocation);
        w.digest(&recorded.tree);
        w.seq(&recorded.artifacts, |w, (name, digest)| {
            w.str(name);
            w.digest(digest);
        });
        w.seq(&recorded.shared, |w, (name, (size, modified, rights))| {
            w.str(name);
            w.u64(*size);
            w.i64(*modified);
            w.u32(*rights);
        });
        w.seq(&recorded.consumed, |w, digest| w.digest(digest));
        w.seq(&recorded.runs, |w, dir| w.str(dir));
        recorded.observed.encode(&mut w);
        rustc::encode(&recorded.diagnostics, &mut w);
        w.option(recorded.found.as_ref(), |w, found| found.encode(w));
        w.u64(recorded.duration);
        w.u64(recorded.front);
        match &recorded.purity {
            Purity::Tracked => w.u8(0),
            Purity::ToolBound => w.u8(1),
            Purity::Local(reason) => {
                w.u8(2);
                w.str(reason);
            }
            Purity::Impure(_) => return Err(io::Error::other("an impure run gets no result record")),
        }
        w.str(&recorded.operation);
        let (path, bytes) = (store.result_path(key), record::seal(w.finish()));
        if bytes.len() > crate::format::MAX_BYTES {
            return Err(io::Error::other("result record exceeds 64 MiB"));
        }
        // An invalid record, or one with stale stats, goes, so the second creation takes its place.
        for _ in 0..2 {
            if self.create(&path, &bytes)? {
                return Ok((recorded, path));
            }
            if let Some(existing) = store.result(key) {
                // Collection can remove an older output before this publication. A reused name now holds the new seal.
                let intact = if existing.dir == recorded.dir {
                    existing.tree == recorded.tree && existing.shared == recorded.shared
                } else {
                    // A record that cannot verify yields to the complete output of this run.
                    existing.dir.is_empty()
                        || store
                            .sealed(&existing, invocation)
                            .is_ok_and(|tree| tree == existing.tree)
                };
                if intact && existing.runs.iter().all(|dir| store.path(dir).is_dir()) {
                    return Ok((existing, path));
                }
                store.forget(key);
            }
        }
        Err(io::Error::other("the result record of the key cannot be created")).at(&path)
    }

    /// Gives the tree `tree` that a run of a build script sealed in `dir` its one directory: the directory of the first
    /// run that sealed this tree and that still stands, else `dir`. Also gives the file of the record, for the flush.
    /// A sweep removes this record with its directory. Equal trees share a directory across worktrees and revisions.
    /// This keeps the compiler arguments stable for canonical names. It keeps versioned source names equal too.
    pub(crate) fn first(
        &self,
        store: &Store,
        (dir, tree): (&str, B3),
        invocation: &B3,
    ) -> io::Result<(String, PathBuf)> {
        // A record whose directory is gone goes, so the second creation takes its place.
        for _ in 0..2 {
            let recorded = Recorded {
                dir: dir.to_owned(),
                tree,
                artifacts: Vec::new(),
                shared: Vec::new(),
                consumed: Vec::new(),
                runs: Vec::new(),
                observed: Observed::default(),
                diagnostics: Vec::new(),
                found: None,
                duration: 0,
                front: 0,
                purity: Purity::Tracked,
                operation: self.id().to_owned(),
            };
            let (first, record) = self.record(store, (&tree, invocation), recorded)?;
            if first.tree == tree && store.path(&first.dir).is_dir() {
                return Ok((first.dir, record));
            }
            store.forget(&tree);
        }
        Err(io::Error::other("the record of the tree cannot be created")).at(&store.result_path(&tree))
    }

    /// Adds `set` to the path sets of `invocation`, newest first, and gives the file of the record. A set that the
    /// record holds writes nothing.
    pub(crate) fn observe(
        &self,
        store: &Store,
        invocation: &B3,
        (mut sets, set): (Vec<PathSet>, PathSet),
        lines: &[String],
    ) -> io::Result<Option<PathBuf>> {
        let path = store.invocation_path(invocation);
        if let Some(at) = sets.iter().position(|known| *known == set) {
            if path.is_file() {
                return Ok(None);
            }
            sets.remove(at);
        }
        sets.insert(0, set);
        sets.truncate(SETS);
        let bytes = invocation_record(lines, &sets);
        // On Linux, a new record needs no temporary name (`O_TMPFILE`). A record that exists goes through a rename.
        if cfg!(target_os = "linux") && self.create(&path, &bytes)? {
            return Ok(Some(path));
        }
        let temporary = self.file("record");
        fs::write(&temporary, bytes).at(&temporary)?;
        within(path.parent().unwrap_or(&path), || {
            fs::rename(&temporary, &path).at(&path)
        })?;
        Ok(Some(path))
    }

    /// Restore a missing index after a checked hit. A concurrent publisher keeps its own index.
    pub(crate) fn restore_set(
        &self,
        store: &Store,
        invocation: &B3,
        lines: &[String],
        set: &PathSet,
    ) -> io::Result<Option<PathBuf>> {
        let path = store.invocation_path(invocation);
        let bytes = invocation_record(lines, std::slice::from_ref(set));
        Ok(self.create(&path, &bytes)?.then_some(path))
    }

    /// Creates `path` whole from `bytes`, or gives `false` when it exists. The file never changes, so it takes the
    /// settled time, and a stamp of it is never racy.
    fn create(&self, path: &Path, bytes: &[u8]) -> io::Result<bool> {
        #[cfg(target_os = "linux")]
        let linked = match crate::sys::fs::unnamed(&self.dir).at(&self.dir)? {
            Some(mut file) => {
                file.write_all(bytes).at(&self.dir)?;
                crate::sys::fs::settled(&file).at(&self.dir)?;
                Some(within(path.parent().unwrap_or(path), || {
                    crate::sys::fs::link_unnamed(&file, path).at(path)
                }))
            }
            None => None,
        };
        #[cfg(not(target_os = "linux"))]
        let linked = None;
        let linked = match linked {
            Some(linked) => linked,
            None => {
                let temporary = self.file("record");
                fs::write(&temporary, bytes).at(&temporary)?;
                settle(&temporary).at(&temporary)?;
                publish_file(&temporary, path)
            }
        };
        match linked {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Creates the blob of the bytes of `reader`, or keeps the blob that exists. Gives the digest and the file, for the
    /// flush.
    pub(crate) fn blob(&self, store: &Store, reader: &mut impl Read) -> io::Result<(B3, PathBuf)> {
        let temporary = self.file("blob");
        let mut file = fs::File::create(&temporary).at(&temporary)?;
        let mut stream = digest::B3Stream::default();
        let mut length = 0u64;
        digest::absorb(reader, |bytes| {
            stream.update(bytes);
            length = length.saturating_add(bytes.len() as u64);
            file.write_all(bytes)
        })
        .at(&temporary)?;
        drop(file);
        let digest = stream.digest();
        store
            .publish_blob(&temporary, digest, length)
            .map(|path| (digest, path))
    }

    /// Ends the operation. A background flush keeps the operation directory until the files are durable.
    /// A foreground flush releases every file before returning.
    /// Windows cannot remove a directory that holds an open file, so the lock goes first. Windows flushes no slot,
    /// because `link.exe` reads its objects with no write sharing, so a slot outlives no boot there.
    pub(crate) fn end(self, store: &Store, mut written: Vec<PathBuf>, background: bool) -> io::Result<()> {
        let Self {
            id,
            dir,
            reports,
            _lock: lock,
            slots,
            ..
        } = self;
        // The flush needs no reports. A container layer can store all 256 MiB of each sparse trace.
        drop(reports);
        let began = gc::began(&id).unwrap_or(i64::MIN);
        let mine = |(root, at, _): &mut (PathBuf, i64, Vec<PathBuf>)| *root == store.root && *at >= began;
        let mut published = PUBLISHED.lock();
        written.extend(published.extract_if(.., mine).flat_map(|(.., files)| files));
        drop(published);
        let slots = slots.into_inner();
        let slots = if cfg!(windows) { Vec::new() } else { slots };
        if written.is_empty() && slots.is_empty() {
            drop(lock);
            return fs::remove_dir_all(&dir).at(&dir);
        }
        for slot in slots {
            written.push(slot.with_extension("lock"));
            listed(&slot, &mut written);
        }
        // A flush takes each directory once in a sorted list. Byte order costs a tenth of the order of components.
        written.sort_unstable_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
        written.dedup_by(|a, b| a.as_os_str() == b.as_os_str());
        if background && boot().is_some() {
            let kept = dir.join("operation").with_extension("lock");
            return crate::sys::fs::flush_behind(lock, &written, &kept, &dir);
        }
        #[cfg(windows)]
        crate::sys::fs::flush_published(&written)?;
        #[cfg(not(windows))]
        flush(&store.root, &written)?;
        drop(lock);
        fs::remove_dir_all(&dir).at(&dir)
    }
}

/// An existing destination stays unchanged.
fn publish_file(temporary: &Path, path: &Path) -> io::Result<()> {
    let linked = within(path.parent().unwrap_or(path), || {
        fs::hard_link(temporary, path).at(path)
    });
    fs::remove_file(temporary).at(temporary)?;
    linked
}

/// Runs `make`, which writes into the directory `parent`, and creates `parent` only when `make` finds it missing.
fn within<T>(parent: &Path, make: impl Fn() -> io::Result<T>) -> io::Result<T> {
    match make() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(parent).at(parent)?;
            make()
        }
        made => made,
    }
}

/// The area of the journals of the edit revisions of a workspace, in its state directory.
pub(crate) const EDITS: &str = "edits-v1";

/// Creates the journal `record` of an edit revision whole in the state directory `state`. The first journal of the
/// workspace is durable at once. Gives its path and the open journal, which holds its lock until the revision settles
/// ([`end_journal`]).
pub(crate) fn journal(state: &Path, record: &[u8]) -> io::Result<(PathBuf, crate::sys::fs::Lock)> {
    let dir = state.join(EDITS);
    let first = match fs::create_dir(&dir) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(_) => {
            fs::create_dir_all(&dir).at(&dir)?;
            true
        }
        Ok(()) => true,
    };
    let name = crate::sys::fs::operation_id();
    let (temporary, path) = (dir.join(format!("{name}.tmp")), dir.join(name));
    let file = (fs::File::options().read(true).write(true).create_new(true))
        .open(&temporary)
        .at(&temporary)?;
    crate::sys::fs::try_lock(&file).at(&temporary)?;
    let file = crate::sys::fs::Lock::from(file);
    (&*file).write_all(record).at(&temporary)?;
    publish_file(&temporary, &path)?;
    if first {
        // `state` is `<store>/state/<workspace>`, so each new directory up to the store takes the flush too.
        flush(state.ancestors().nth(2).unwrap_or(&dir), std::slice::from_ref(&path))?;
    }
    Ok((path, file))
}

/// Settles the journal at `path` of a set in the directories `dirs`. The entries of `dirs` reach the disk before the
/// journal becomes empty. If the order fails, the journal stays for recovery.
pub(crate) fn end_journal(path: &Path, file: &fs::File, dirs: &[PathBuf]) -> io::Result<()> {
    crate::sys::fs::order(&[], dirs, path)?;
    file.set_len(0).at(path)?;
    let intents = path.with_extension("locks");
    match fs::remove_dir_all(&intents) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        removed => removed.at(&intents)?,
    }
    fs::remove_file(path).at(path)
}

/// The path, locked file, and contents of a dead edit journal.
pub(crate) type EndedJournal = (PathBuf, crate::sys::fs::Lock, Vec<u8>);

/// Reads every dead journal before recovery changes the workspace. Only a live lease can skip a journal.
pub(crate) fn ended_journals(state: &Path) -> io::Result<Vec<EndedJournal>> {
    let dir = state.join(EDITS);
    let entries = match fs::read_dir(&dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.at(&dir)?,
    };
    let mut ended = Vec::new();
    for entry in entries {
        let entry = entry.at(&dir)?;
        let path = entry.path();
        let kind = entry.file_type().at(&path)?;
        if kind.is_dir() && path.extension().is_some_and(|ext| ext == "locks") {
            continue;
        }
        if !kind.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "an edit journal must be a regular file",
            ))
            .at(&path);
        }
        let mut options = fs::File::options();
        options.read(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = match options.open(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            file => file.at(&path)?,
        };
        if !file.metadata().at(&path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "an edit journal must be a regular file",
            ))
            .at(&path);
        }
        match crate::sys::fs::try_lock(&file) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            result => result.at(&path)?,
        }
        let file = crate::sys::fs::Lock::from(file);
        if path.extension().is_some_and(|ext| ext == "tmp") {
            fs::remove_file(&path).at(&path)?;
            continue;
        }
        let mut record = Vec::new();
        (&*file).read_to_end(&mut record).at(&path)?;
        ended.push((path, file, record));
    }
    Ok(ended)
}

/// The area of the split debug files of the incremental Linux compiles. An object names its `.dwo` file by a random
/// string of the session that compiled it, and rustc reuses the object in later sessions, which write new output
/// directories. So each unit keeps a hard link of each name here, as Cargo keeps each in `deps/`.
pub(crate) const SPLITS: &str = "dwo-v1";

/// Publishes one debug name. Concurrent publishers can share a name only when both hold the same file.
fn keep_split(split: &Path, file: &Path, name: &std::ffi::OsStr, written: &mut Vec<PathBuf>) -> io::Result<()> {
    let link = split.join(name);
    match within(split, || fs::hard_link(file, &link)) {
        Ok(()) => written.push(link),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && crate::sys::fs::same(file, &link) => {}
        Err(error) => return Err(error).at(&link),
    }
    Ok(())
}

/// Adds each file under `dir` to `files`. A file that goes while the walk runs is no error: the flush skips it too.
fn listed(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => listed(&entry.path(), files),
            Ok(kind) if kind.is_file() => files.push(entry.path()),
            _ => {}
        }
    }
}

const FILE: u8 = 0;
const EXECUTABLE: u8 = 1;
const SYMLINK: u8 = 2;
const DIRECTORY: u8 = 3;

/// What a seal keeps of the top of its directory: each file with its digest, and each entry with its type.
struct Top<'t> {
    #[cfg(target_os = "macos")]
    budget: &'t Budget,
    slot: Option<&'t Slot>,
    files: &'t mut Vec<(String, B3)>,
    listed: &'t mut Vec<(OsString, fs::FileType)>,
}

/// The tree digest of `dir` in the store `root`. With `seal`, each file becomes read-only first ([`protect`]), and
/// spare tokens hash large files. The file that `known` names takes its given digest. With the action key `named`,
/// each large file and each object file takes its [`named`] digest. Adds each file that needs a flush to `written`.
fn walk(
    (root, dir): (&Path, &Path),
    seal: Option<(&Operation, &Tokens, bool)>,
    (written, bytes): (&mut Vec<PathBuf>, &mut u64),
    mut top: Option<Top<'_>>,
    (known, key): (Option<&(String, B3)>, Option<&B3>),
) -> io::Result<B3> {
    let entries = crate::sys::fs::entries(dir).at(dir)?;
    if let Some(top) = top.as_mut() {
        for (name, entry) in &entries {
            top.listed.push((name.clone(), entry.file_type().at(dir)?));
        }
    }
    let mut nodes = Vec::with_capacity(entries.len());
    for (name, entry) in &entries {
        let path = entry.path();
        // A directory of Windows can list the size of a file before a write through another of its links.
        #[cfg(unix)]
        let metadata = entry.metadata();
        #[cfg(windows)]
        let metadata = fs::symlink_metadata(&path);
        let metadata = metadata.at(&path)?;
        let encoded = native::bytes(name);
        if metadata.is_dir() {
            let subtree = walk((root, &path), seal, (&mut *written, &mut *bytes), None, (None, key))?;
            nodes.push((encoded, Node::Directory(subtree)));
        } else if metadata.is_symlink() {
            let target = linked(root, dir, fs::read_link(&path).at(&path)?);
            nodes.push((encoded, Node::Symlink(B3::of(&native::bytes(target.as_os_str())))));
        } else {
            let released = known.filter(|(file, _)| name == file.as_str());
            #[cfg(target_os = "macos")]
            let (metadata, verified) = if let (Some((operation, _, false)), Some(top), None) = (seal, &top, released)
                && let Some((installed, digest)) = objects::compact(operation, &path, &metadata, top.budget, top.slot)
            {
                (installed, Some(digest))
            } else {
                (metadata, None)
            };
            #[cfg(not(target_os = "macos"))]
            let verified = None;
            let flushed = match seal {
                Some((_, _, run)) => {
                    let flushed = if released.is_some() || verified.is_some() {
                        // Consumers read a released file by its name, so its file stays (`sys::fs::protect`). The
                        // release protected and flushed it, and a Windows consumer can now deny write sharing. A
                        // released file that is writable again gets the read-only attribute back and a later flush.
                        #[cfg(windows)]
                        if crate::sys::fs::links(&path, &metadata).at(&path)? > 1 {
                            crate::sys::fs::separate_names(&path).at(&path)?;
                        }
                        let mut permissions = metadata.permissions();
                        let protected = permissions.readonly();
                        if !protected {
                            permissions.set_readonly(true);
                            fs::set_permissions(&path, permissions).at(&path)?;
                        }
                        cfg!(windows) && protected
                    } else {
                        protect(&path, &metadata, run).at(&path)?
                    };
                    *bytes = bytes.saturating_add(crate::sys::fs::physical(&path, &metadata).0);
                    flushed
                }
                None => false,
            };
            let slot = top.as_ref().and_then(|top| top.slot);
            let read = || match slot.and_then(|slot| slot.known(&metadata)) {
                Some(digest) => Ok(digest),
                None => content(&path, metadata.len(), seal.map(|(_, tokens, _)| tokens)).at(&path),
            };
            let digest = match (released, key, verified) {
                (Some((_, digest)), ..) => *digest,
                (_, Some(key), _) if metadata.len() > digest::LEAF || crate::sys::fs::object(&path) => {
                    named(key, name, metadata.len())
                }
                (_, _, Some(digest)) => digest,
                _ => read()?,
            };
            nodes.push((encoded, Node::File(executable(&metadata), metadata.len(), digest)));
            if let Some(top) = top.as_mut() {
                // A final link can name a large file by its action. Debug reuse needs the digest of its bytes.
                let digest = if key.is_some()
                    && metadata.len() > digest::LEAF
                    && slot.is_some_and(|s| s.split.is_some())
                    && path.extension().is_some_and(|ext| ext == "dwo")
                {
                    read()?
                } else {
                    digest
                };
                top.files.push((name.to_string_lossy().into_owned(), digest));
            }
            if !flushed {
                written.push(path);
            }
        }
    }
    Ok(directory(&nodes))
}

/// The target of a link in `dir`, as a tree digest holds it. A target in the store `root` is relative to `dir`, so
/// the digest holds no path of the store.
fn linked(root: &Path, dir: &Path, target: PathBuf) -> PathBuf {
    let target = crate::sys::fs::plain(target);
    match target.starts_with(crate::sys::fs::plain(root.to_path_buf())) {
        true => crate::sys::fs::relative(dir, &target),
        false => target,
    }
}

/// What the tree digest holds of an entry of a directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Node {
    /// A file: whether it is executable, its length, and the digest of its content.
    File(bool, u64, B3),
    /// A symbolic link, by the digest of its target.
    Symlink(B3),
    /// A directory, by its tree digest.
    Directory(B3),
}

/// The tree digest of directory `entries`, sorted by name.
pub(crate) fn directory(entries: &[(impl AsRef<[u8]>, Node)]) -> B3 {
    let mut e = Encoder::new(Domain::Tree);
    e.count(entries.len());
    for (name, node) in entries {
        let (kind, len, digest) = match *node {
            Node::File(executable, len, content) => (if executable { EXECUTABLE } else { FILE }, len, content),
            Node::Symlink(target) => (SYMLINK, 0, target),
            Node::Directory(subtree) => (DIRECTORY, 0, subtree),
        };
        e.bytes(name.as_ref());
        e.tag(kind);
        e.u64(len);
        e.digest(&digest);
    }
    e.finish()
}

/// The digest of the file `name` of a final link by its action key, not its bytes. No compile reads the file.
fn named(key: &B3, name: &std::ffi::OsStr, len: u64) -> B3 {
    let mut e = Encoder::new(Domain::Output);
    e.digest(key);
    e.bytes(&native::bytes(name));
    e.u64(len);
    e.finish()
}

/// Threads on the spare tokens of `tokens` also hash a file of more than one leaf.
fn content(path: &Path, len: u64, tokens: Option<&Tokens>) -> io::Result<B3> {
    let (Some(tokens), Some(leaves)) = (tokens, Leaves::of(len)) else {
        return B3::read(&mut fs::File::open(path)?);
    };
    let (leaves, path) = (Arc::new(leaves), path.to_owned());
    let hashed = Arc::clone(&leaves);
    let runs = tokens.spread(leaves.count(), move || hashed.hash(&mut fs::File::open(&path)?));
    runs.into_iter().collect::<io::Result<()>>()?;
    leaves.finish()
}

#[cfg(unix)]
pub(crate) fn executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(windows)]
pub(crate) fn executable(_: &fs::Metadata) -> bool {
    false
}

mod slot;
pub(crate) use slot::{Slot, SlotStart};

#[cfg(target_os = "macos")]
mod objects;
#[cfg(target_os = "macos")]
pub(crate) use objects::compact;

mod gc;
pub(crate) use gc::{
    Budgets, Class, Evicted, IDLE, Idle, Roots, active, activity, began, clean, keep_growth, target_activity,
};
pub use gc::{Cleaned, Counted, Footprint, Stats, Swept, footprint};
mod verify;
pub use verify::{Mismatch, Verified};
#[cfg(test)]
mod tests;

/// Read a bounded UTF-8 note from a regular file. The signed format owns its limit and error.
pub(crate) fn read_note(path: &Path, bound: usize, invalid: fn() -> io::Error) -> io::Result<String> {
    String::from_utf8(read_document(path, bound, invalid)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Read a bounded regular file. The caller owns the encoding.
pub(crate) fn read_document(path: &Path, bound: usize, invalid: fn() -> io::Error) -> io::Result<Vec<u8>> {
    use std::io::Read as _;
    let (file, metadata) = crate::sys::fs::open_regular(path)?.ok_or_else(invalid)?;
    let size = usize::try_from(metadata.len())
        .ok()
        .filter(|size| *size <= bound)
        .ok_or_else(invalid)?;
    let mut text = Vec::with_capacity(size);
    file.take(bound as u64 + 1).read_to_end(&mut text)?;
    if text.len() > bound {
        return Err(invalid());
    }
    Ok(text)
}
