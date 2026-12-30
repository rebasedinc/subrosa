//! Typed digests and the canonical encoding (overview §5).
//!
//! All hashing goes through this module, with rscrypto. Content (file bytes,
//! archives, output blobs) is plain BLAKE3-256, as `b3sum` computes it. A
//! structured record is BLAKE3 in derive-key mode, under the context of its
//! [`Domain`]. Thus no record digest equals a content digest or the digest of
//! another record type.
//!
//! An [`Encoder`] writes records. It only encodes, and it writes no type tags.
//! Each domain has exactly one schema. The encoding is injective for these
//! reasons:
//! - Each byte string has its `u64` little-endian length.
//! - Each option and variant has a discriminant byte.
//! - Each sequence has a `u64` count. A sequence that its writer streams has a
//!   discriminant byte before each item, and an end byte.
//!
//! A map or a set is a sequence sorted by its key, with each key one time, so
//! equal maps have one encoding. The encoder writes items in the order that it
//! gets, so the caller sorts. The order of a `FastMap` changes in each process
//! (`model::hash`), so a key that holds that order changes in each run.
//!
//! Floats have no encoding.

use std::{
    cell::Cell,
    fmt,
    io::{self, Read, Seek, SeekFrom},
    str::FromStr,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::sys::rt::Mutex;
use rscrypto::{
    Blake3, Blake3DeriveContext, Digest as _,
    hashes::expert::blake3_tree::{Blake3ChainingValue, Blake3Tree},
};

/// The low 40 bits of SipHash-1-3 with a zero key name each stock rustdoc search fragment.
pub(crate) fn rustdoc_fragment(bytes: &[u8]) -> [u8; 5] {
    let hash = rscrypto::SipHash13::hash(&rscrypto::SipHashKey::from_bytes([0; 16]), bytes);
    let [_, _, _, a, b, c, d, e] = hash.to_be_bytes();
    [a, b, c, d, e]
}

const READ_BUFFER: usize = 64 * 1024;

thread_local! {
    static BUFFER: Cell<Option<Box<[u8]>>> = const { Cell::new(None) };
}

/// The bytes of each leaf of a [`Leaves`] hash. Each leaf starts at a multiple of it, and only the last leaf is shorter.
pub const LEAF: u64 = 1024 * 1024;

/// A BLAKE3-256 digest.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct B3([u8; 32]);

impl B3 {
    /// The plain BLAKE3 digest of `bytes`: the content hash.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Blake3::digest(bytes))
    }

    /// The content hash of everything `reader` yields, read as [`absorb`] reads.
    pub fn read(reader: &mut impl Read) -> io::Result<Self> {
        let mut hasher = Blake3::new();
        absorb(reader, |bytes| {
            hasher.update(bytes);
            Ok(())
        })?;
        Ok(Self(hasher.finalize()))
    }

    /// The digest of a record whose canonical encoding is `encoded`, in
    /// `domain`: the same value an [`Encoder`] streaming those bytes
    /// produces.
    #[must_use]
    pub fn record(domain: Domain, encoded: &[u8]) -> Self {
        Self(Blake3::derive_key_with(domain.key(), encoded))
    }

    /// The raw bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// From raw bytes, as stored by an owner.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The 64 lowercase hex digits.
    #[must_use]
    pub fn hex(&self) -> Hex {
        Hex::of(&self.0)
    }
}

/// The content hash of an input of more than one leaf, whose leaves several threads hash at once.
/// The result is [`B3::of`] of the whole input.
#[derive(Debug)]
pub struct Leaves {
    tree: Blake3Tree,
    len: u64,
    next: AtomicU64,
    hashed: Mutex<Vec<Blake3ChainingValue>>,
}

impl Leaves {
    /// The leaves of an input of `len` bytes, or `None` when one leaf holds it.
    #[must_use]
    pub fn of(len: u64) -> Option<Self> {
        (len > LEAF).then(|| Self {
            tree: Blake3Tree::new(),
            len,
            next: AtomicU64::new(0),
            hashed: Mutex::new(Vec::new()),
        })
    }

    /// The number of leaves.
    #[must_use]
    pub fn count(&self) -> usize {
        usize::try_from(self.len.div_ceil(LEAF)).unwrap_or(usize::MAX)
    }

    /// Hashes the next leaf of the input that `input` reads, until no leaf is left. Each thread reads through its own
    /// `input`.
    ///
    /// # Errors
    ///
    /// A read fails or the input length differs from its declared length.
    pub fn hash(&self, input: &mut (impl Read + Seek)) -> io::Result<()> {
        let mut position = None;
        loop {
            let start = self.next.fetch_add(1, Ordering::Relaxed).saturating_mul(LEAF);
            if start >= self.len {
                return Ok(());
            }
            if position != Some(start) {
                input.seek(SeekFrom::Start(start))?;
            }
            let mut leaf = self.tree.subtree(start).map_err(io::Error::other)?;
            let size = (self.len - start).min(LEAF);
            let probe = u64::from(start + size == self.len);
            let mut part = input.by_ref().take(size + probe);
            absorb(&mut part, |bytes| leaf.update(bytes).map_err(io::Error::other))?;
            if part.limit() > probe {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if part.limit() < probe {
                return Err(io::ErrorKind::InvalidData.into());
            }
            position = Some(start + size);
            let hashed = leaf.finalize().map_err(io::Error::other)?;
            self.hashed.lock().push(hashed);
        }
    }

    /// The content hash, once each leaf is hashed. Each level merges pairs and moves an odd last value up unchanged,
    /// which gives the tree of BLAKE3.
    ///
    /// # Errors
    ///
    /// A leaf is missing or short: the input ended before its length.
    pub fn finish(&self) -> io::Result<B3> {
        let mut level = std::mem::take(&mut *self.hashed.lock());
        if level.len() != self.count() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        level.sort_unstable_by_key(Blake3ChainingValue::input_offset);
        let mut parents = Vec::new();
        while level.len() > 2 {
            if parents.is_empty() {
                parents.reserve_exact(level.len().div_ceil(2));
            }
            let carried = if level.len() % 2 == 1 { level.pop() } else { None };
            parents.resize_with(level.len() / 2, || level[0].clone());
            self.tree.merge_level(&level, &mut parents).map_err(io::Error::other)?;
            parents.extend(carried);
            std::mem::swap(&mut parents, &mut level);
        }
        match &level[..] {
            [left, right] => self.tree.merge_root(left, right).map(B3).map_err(io::Error::other),
            _ => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
}

/// Gives `update` each piece that `reader` yields, until the end, through the read buffer of this thread.
pub fn absorb(reader: &mut impl Read, mut update: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    // A read in `update` finds no buffer and takes a new one. This read drops that one when it puts its own back.
    let mut buffer = BUFFER.take().unwrap_or_else(|| vec![0; READ_BUFFER].into_boxed_slice());
    let absorbed = loop {
        match reader.read(&mut buffer) {
            Ok(0) => break Ok(()),
            Ok(read) => {
                if let Err(error) = update(&buffer[..read]) {
                    break Err(error);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => break Err(error),
        }
    };
    BUFFER.set(Some(buffer));
    absorbed
}

/// The 64 lowercase hex digits of a digest.
#[derive(Clone, Copy, Debug)]
pub struct Hex([u8; 64]);

impl Hex {
    pub(crate) fn of(bytes: &[u8; 32]) -> Self {
        let mut hex = [0; 64];
        rscodec::hex::encode(bytes, &mut hex).expect("64 digits hold 32 bytes");
        Self(hex)
    }

    /// The first `count` digits, or each digit when `count` is larger.
    #[must_use]
    pub fn digits(&self, count: usize) -> &str {
        let digits = self.0.get(..count).unwrap_or(&self.0);
        str::from_utf8(digits).unwrap_or_default()
    }
}

/// A SHA-256 digest, used only where an external protocol requires it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha256([u8; 32]);

impl Sha256 {
    /// The SHA-256 digest of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(rscrypto::Sha256::digest(bytes))
    }

    /// The raw bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// From raw bytes, as stored by an owner.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The 64 lowercase hex digits.
    #[must_use]
    pub fn hex(&self) -> Hex {
        Hex::of(&self.0)
    }

    /// The hash of the leaf `entry` of a log (RFC 6962, section 2.1): the SHA-256 of the byte 0, then the entry.
    #[must_use]
    pub fn leaf(entry: &[u8]) -> Self {
        let mut hasher = rscrypto::Sha256::new();
        hasher.update(&[0]);
        hasher.update(entry);
        Self(hasher.finalize())
    }

    /// The hash of a node of a log (RFC 6962, section 2.1): the SHA-256 of the byte 1, then `left`, then `right`.
    #[must_use]
    pub fn node(left: &Self, right: &Self) -> Self {
        let mut hasher = rscrypto::Sha256::new();
        hasher.update(&[1]);
        hasher.update(&left.0);
        hasher.update(&right.0);
        Self(hasher.finalize())
    }
}

/// An Ed25519 public key (RFC 8032): the key that signs the checkpoints of a checksum log.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ed25519([u8; 32]);

impl Ed25519 {
    /// The key of its 32 bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The 32 bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Whether `signature` signs `message` under this key. A key that is no point, a key of small order, and a
    /// signature that is not canonical fail.
    #[must_use]
    pub fn verifies(&self, message: &[u8], signature: &[u8; 64]) -> bool {
        let signature = rscrypto::Ed25519Signature::from_bytes(*signature);
        rscrypto::Ed25519PublicKey::from_bytes(self.0)
            .verify(message, &signature)
            .is_ok()
    }
}

impl fmt::Debug for Ed25519 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        display(f, "ed25519:", &self.0)
    }
}

/// A SHA-256 digest as its bytes stream: the check of an archive against the checksum of its lock.
#[derive(Clone, Debug, Default)]
pub struct Sha256Stream(rscrypto::Sha256);

impl Sha256Stream {
    /// Adds `bytes`.
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// The digest of each byte so far.
    #[must_use]
    pub fn digest(&self) -> Sha256 {
        Sha256(self.0.finalize())
    }
}

/// A content hash as its bytes stream: the digest of each file that an unpack writes.
#[derive(Clone, Debug, Default)]
pub struct B3Stream(Blake3);

impl B3Stream {
    /// Adds `bytes`.
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// The content hash of each byte so far: [`B3::of`] of their concatenation.
    #[must_use]
    pub fn digest(&self) -> B3 {
        B3(self.0.finalize())
    }
}

/// The CRC-32 of gzip (RFC 1952), as it streams: the check of each member that `sr` writes.
#[derive(Clone, Debug, Default)]
pub struct Crc32(rscrypto::checksum::Crc32);

impl Crc32 {
    /// The zero-initialized JamCRC that LLVM writes in a COFF section definition.
    pub(crate) fn coff(bytes: &[u8]) -> u32 {
        let mut crc = rscrypto::checksum::Crc32::resume(u32::MAX);
        rscrypto::checksum::Checksum::update(&mut crc, bytes);
        !rscrypto::checksum::Checksum::finalize(&crc)
    }

    /// Adds `bytes`.
    pub fn update(&mut self, bytes: &[u8]) {
        rscrypto::checksum::Checksum::update(&mut self.0, bytes);
    }

    /// The CRC-32 of each byte so far.
    #[must_use]
    pub fn value(&self) -> u32 {
        rscrypto::checksum::Checksum::finalize(&self.0)
    }
}

/// What a record digest identifies. Each domain has one context string, fixed
/// forever. A schema change makes a new version, never a new meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Domain {
    /// A Merkle directory.
    Tree,
    /// What is known before an action runs.
    Invocation,
    /// One set of inputs an action was observed to read.
    ObservedInputs,
    /// An action key: an invocation plus one observed set.
    Action,
    /// An action's result record.
    Result,
    /// A unit of compilation in its context.
    Unit,
    /// An immutable source origin.
    Source,
    /// A package: name, version, and source.
    Package,
    /// An engine value, for early cutoff.
    Fingerprint,
    /// A directory of sources that a build script observes.
    Sources,
    /// A file of a final link, by its action key, its name, and its size.
    Output,
    /// A library with each library that it links, as a search path supplies them.
    Closure,
    /// The parsed record of an index file: its registry and the digest of the file.
    Index,
    /// The identity of a toolchain that subrosa installed: its host, its commit, and the archive of its `rustc`.
    Toolchain,
    /// An item of a plan of `sr ci`: its obligation, its context, and its unit.
    CiItem,
    /// A plan of `sr ci`: its inputs, and each item with its shard and weight.
    CiPlan,
    /// The paths where a worktree differs from `HEAD`, with their content.
    CiOverlay,
    /// The group of the shared steps of `sr doc`: the count and the invocation digest of each step.
    Docs,
    /// The first key of a case of a test binary: what is known before it runs.
    Case,
    /// The key of the entropy of a test run: its seed, then the name of its case.
    Entropy,
}

impl Domain {
    fn key(self) -> &'static Blake3DeriveContext {
        const fn key(context: &str) -> Blake3DeriveContext {
            Blake3DeriveContext::new_const(context)
        }
        match self {
            Self::Tree => const { &key("top-secret 2026-09-30 tree v1") },
            Self::Invocation => const { &key("top-secret 2026-09-30 invocation v1") },
            Self::ObservedInputs => const { &key("top-secret 2026-09-30 observed-inputs v1") },
            Self::Action => const { &key("top-secret 2026-09-30 action v1") },
            Self::Result => const { &key("top-secret 2026-09-30 result v1") },
            Self::Unit => const { &key("top-secret 2026-09-30 unit v1") },
            Self::Source => const { &key("top-secret 2026-09-30 source v1") },
            Self::Package => const { &key("top-secret 2026-09-30 package v1") },
            Self::Fingerprint => const { &key("top-secret 2026-09-30 fingerprint v1") },
            Self::Sources => const { &key("top-secret 2026-10-10 sources v1") },
            Self::Output => const { &key("top-secret 2026-10-16 output v1") },
            Self::Closure => const { &key("top-secret 2026-10-17 closure v1") },
            Self::Index => const { &key("top-secret 2026-10-19 index v1") },
            Self::Toolchain => const { &key("top-secret 2026-10-23 toolchain v1") },
            Self::CiItem => const { &key("subrosa 2026-11-06 ci-item v1") },
            Self::CiPlan => const { &key("subrosa 2026-11-06 ci-plan v1") },
            Self::CiOverlay => const { &key("subrosa 2026-11-06 ci-overlay v1") },
            Self::Docs => const { &key("subrosa 2026-11-10 docs v1") },
            Self::Case => const { &key("subrosa 2026-11-18 case v1") },
            Self::Entropy => const { &key("subrosa 2026-11-18 entropy v1") },
        }
    }
}

/// Where an encoder writes: a record hasher or retained bytes.
pub trait Sink {
    /// Appends `bytes`.
    fn put(&mut self, bytes: &[u8]);

    /// Appends one byte, with no copy of a slice.
    fn byte(&mut self, byte: u8) {
        self.put(&[byte]);
    }
}

impl Sink for Vec<u8> {
    fn put(&mut self, bytes: &[u8]) {
        self.extend_from_slice(bytes);
    }

    fn byte(&mut self, byte: u8) {
        self.push(byte);
    }
}

/// The bytes that [`Hashing`] gathers before each BLAKE3 update, which has a fixed cost.
const GATHER: usize = 256;

/// A BLAKE3 derive-key hasher for one domain.
pub struct Hashing {
    hasher: Blake3,
    gathered: [u8; GATHER],
    len: usize,
}

impl fmt::Debug for Hashing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hashing").finish_non_exhaustive()
    }
}

impl Hashing {
    /// Streams a record in `domain` without retaining bytes.
    #[must_use]
    pub fn new(domain: Domain) -> Self {
        Self {
            hasher: Blake3::new_derive_key_from(domain.key()),
            gathered: [0; GATHER],
            len: 0,
        }
    }

    /// The record's digest.
    #[must_use]
    pub fn finish(mut self) -> B3 {
        self.hasher.update(&self.gathered[..self.len]);
        B3(self.hasher.finalize())
    }
}

impl Sink for Hashing {
    #[inline]
    fn put(&mut self, bytes: &[u8]) {
        if bytes.len() > GATHER - self.len {
            self.hasher.update(&self.gathered[..self.len]);
            self.len = 0;
            if bytes.len() >= GATHER {
                self.hasher.update(bytes);
                return;
            }
        }
        self.gathered[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    #[inline]
    fn byte(&mut self, byte: u8) {
        if self.len == GATHER {
            self.hasher.update(&self.gathered);
            self.len = 0;
        }
        self.gathered[self.len] = byte;
        self.len += 1;
    }
}

/// Writes a record's canonical encoding.
#[derive(Debug)]
pub struct Encoder<S> {
    sink: S,
}

impl Encoder<Hashing> {
    /// Streams a `domain` record into its hasher, with no allocation.
    #[must_use]
    pub fn new(domain: Domain) -> Self {
        Self {
            sink: Hashing::new(domain),
        }
    }

    /// The record's digest.
    #[must_use]
    pub fn finish(self) -> B3 {
        self.sink.finish()
    }
}

impl Encoder<Vec<u8>> {
    /// Encodes into `buffer`, after what it holds.
    #[must_use]
    pub const fn into(buffer: Vec<u8>) -> Self {
        Self { sink: buffer }
    }

    /// The buffer.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.sink
    }
}

impl<S: Sink> Encoder<S> {
    /// One byte.
    pub fn u8(&mut self, value: u8) {
        self.sink.byte(value);
    }

    /// `0` or `1`.
    pub fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    /// Four bytes, little-endian.
    pub fn u32(&mut self, value: u32) {
        self.sink.put(&value.to_le_bytes());
    }

    /// Eight bytes, little-endian.
    pub fn u64(&mut self, value: u64) {
        self.sink.put(&value.to_le_bytes());
    }

    /// Eight bytes, little-endian two's complement.
    pub fn i64(&mut self, value: i64) {
        self.sink.put(&value.to_le_bytes());
    }

    /// A byte string: its `u64` length, then its bytes.
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.count(bytes.len());
        self.sink.put(bytes);
    }

    /// A string, as its UTF-8 bytes.
    pub fn str(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    /// The discriminant of an option or variant.
    pub fn tag(&mut self, tag: u8) {
        self.u8(tag);
    }

    /// The `u64` count that starts a sequence.
    pub fn count(&mut self, count: usize) {
        self.u64(count as u64);
    }

    /// A digest's 32 bytes, which need no length.
    pub fn digest(&mut self, digest: &B3) {
        self.sink.put(&digest.0);
    }

    /// `0` for `None`. `1` and then the value for `Some`.
    pub fn option<T>(&mut self, value: Option<&T>, mut encode: impl FnMut(&mut Self, &T)) {
        match value {
            None => self.tag(0),
            Some(value) => {
                self.tag(1);
                encode(self, value);
            }
        }
    }

    /// The count, then each item in order.
    pub fn seq<T>(&mut self, items: &[T], mut encode: impl FnMut(&mut Self, &T)) {
        self.count(items.len());
        for item in items {
            encode(self, item);
        }
    }
}

/// `prefix:` then 64 lowercase hex digits.
fn display(f: &mut fmt::Formatter<'_>, prefix: &str, bytes: &[u8; 32]) -> fmt::Result {
    f.write_str(prefix)?;
    f.write_str(Hex::of(bytes).digits(64))
}

/// Reads a team signer's 32-byte seed in lowercase hexadecimal.
pub(crate) fn signing_key(seed: &str) -> Option<rscrypto::Ed25519SecretKey> {
    parse(seed, "").map(rscrypto::Ed25519SecretKey::from_bytes)
}

/// The 32 bytes after the given prefix, in canonical lowercase hexadecimal.
fn parse(text: &str, prefix: &str) -> Option<[u8; 32]> {
    let hex = text.strip_prefix(prefix)?;
    (hex.len() == 64).then(|| unhex(hex))?
}

/// The bytes of an even count of lowercase hex digits, at most 64, at the start of 32 bytes, and zeros after them.
/// Each other text gives `None`.
pub(crate) fn unhex(hex: &str) -> Option<[u8; 32]> {
    let mut bytes = [0; 32];
    rscodec::hex::decode(hex.as_bytes(), &mut bytes).ok()?;
    Some(bytes)
}

impl fmt::Display for B3 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        display(f, "b3:", &self.0)
    }
}

impl fmt::Debug for B3 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        display(f, "sha256:", &self.0)
    }
}

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Text that is not a digest's one spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidDigest;

impl fmt::Display for InvalidDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected `b3:` or `sha256:` and 64 lowercase hex digits")
    }
}

impl std::error::Error for InvalidDigest {}

impl FromStr for B3 {
    type Err = InvalidDigest;

    fn from_str(text: &str) -> Result<Self, InvalidDigest> {
        parse(text, "b3:").map(Self).ok_or(InvalidDigest)
    }
}

impl FromStr for Sha256 {
    type Err = InvalidDigest;

    fn from_str(text: &str) -> Result<Self, InvalidDigest> {
        parse(text, "sha256:").map(Self).ok_or(InvalidDigest)
    }
}

#[cfg(test)]
mod tests;
