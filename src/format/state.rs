//! The engine state file (overview §4.3), and the state encoding, in which the
//! engine keeps its keys and values.
//!
//! The state encoding has the structure of the canonical encoding (overview
//! §5). But each integer, length, and count is an unsigned LEB128 varint, and
//! signed integers are zigzag-encoded first. A varint is prefix-free and has
//! one spelling, so the encoding stays injective. Small numbers take one byte.
//! Record digests still use the canonical encoding.
//!
//! A state file is a header, then a body that the engine writes:
//!
//! | Field | Encoding |
//! | --- | --- |
//! | magic, `sr-state` | 8 bytes |
//! | format version | varint |
//! | tool build ID | string |
//! | boot of the save (`sys::fs::boot`), or empty | string |
//! | generation, incremented by each save | varint |
//! | engine revision | varint |
//! | checksum of the body (`model::hash::checksum`) | 8 bytes, little-endian |
//! | the body | the rest |
//!
//! The engine discards a file, with the reason, if its magic, version, or build differs, or if its body does not
//! match its checksum. A session also discards earlier-boot files while an earlier-boot store operation has an
//! unfinished flush. A lost file costs time, never correctness. Each read is
//! bounds-checked, and nothing here is `unsafe`.

use std::{
    ffi::OsString,
    fmt, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::native;
use crate::{
    digest::{B3, Sha256, Sink},
    model::{Id, Interner, Joining, Sym, hash::checksum},
    sys::{
        fs::Paths,
        rt::{Budget, Reservation},
    },
};

const MAGIC: &[u8; 8] = b"sr-state";

/// The format version: bumped by any change to the header or body layout.
pub const VERSION: u32 = 31;

/// What a state file's header records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The build of `sr` that wrote it.
    pub build: String,
    /// The boot of the host in which it was saved, or empty.
    pub boot: String,
    /// How many saves produced it, for conditional replacement.
    pub generation: u64,
    /// The engine revision it was saved at.
    pub revision: u32,
}

/// Why a state file was not used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discard {
    /// Not a state file.
    Foreign,
    /// Written in another format version.
    Version(u32),
    /// Written by another build of `sr`.
    Build(String),
    /// Truncated, or its body does not match its checksum.
    Corrupt,
    /// Reading or allocating its bytes failed.
    Read(String),
    /// Saved in an earlier boot, while the store holds an operation of an earlier boot that did not end its flush.
    Boot,
}

impl fmt::Display for Discard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Foreign => f.write_str("not a subrosa state file"),
            Self::Version(version) => write!(f, "format version {version}, not {VERSION}"),
            Self::Build(build) => write!(f, "written by another build of subrosa ({build})"),
            Self::Corrupt => f.write_str("truncated or corrupt"),
            Self::Read(error) => f.write_str(error),
            Self::Boot => f.write_str("saved before a restart, which can have lost outputs that it names"),
        }
    }
}

/// The header and body of `bytes`, if it is an intact state file written
/// by `build`.
pub fn open<'a>(bytes: &'a [u8], build: &str) -> Result<(Header, &'a [u8]), Discard> {
    let (header, sum, body) = read_header(bytes, Some(build))?;
    if checksum(body) != sum {
        return Err(Discard::Corrupt);
    }
    Ok((header, body))
}

/// The header of `bytes`, the checksum that it holds, and the body after it, which no check reads. A `build` that is
/// not `None` must be the build that wrote the file.
fn read_header<'a>(bytes: &'a [u8], build: Option<&str>) -> Result<(Header, u64, &'a [u8]), Discard> {
    let mut d = Decoder::new(bytes);
    if d.take(MAGIC.len()) != Some(MAGIC) {
        return Err(Discard::Foreign);
    }
    let version = d.u32().ok_or(Discard::Corrupt)?;
    if version != VERSION {
        return Err(Discard::Version(version));
    }
    let written = d.str().ok_or(Discard::Corrupt)?;
    if build.is_some_and(|build| written != build) {
        return Err(Discard::Build(written.to_owned()));
    }
    let header = Header {
        build: written.to_owned(),
        boot: d.str().ok_or(Discard::Corrupt)?.to_owned(),
        generation: d.u64().ok_or(Discard::Corrupt)?,
        revision: d.u32().ok_or(Discard::Corrupt)?,
    };
    let sum = d.array().map(u64::from_le_bytes).ok_or(Discard::Corrupt)?;
    Ok((header, sum, d.rest()))
}

/// Writes the header of a state file, with a zero checksum. The body follows it. Then [`seal`] sets the checksum.
#[must_use]
pub fn header<S: Sink>(header: &Header, mut sink: S) -> S {
    sink.put(MAGIC);
    let mut w = Writer::into(sink);
    w.u32(VERSION);
    w.str(&header.build);
    w.str(&header.boot);
    w.u64(header.generation);
    w.u32(header.revision);
    w.raw(&[0; 8]);
    w.finish()
}

/// Sets the checksum of the body in `file`. The body starts at `start`, after the header that [`header`] wrote.
///
/// # Panics
///
/// If `start` is shorter than a checksum or past the end of `file`.
pub fn seal(file: &mut [u8], start: usize) {
    let (header, body) = file.split_at_mut(start);
    header[start - 8..].copy_from_slice(&checksum(body).to_le_bytes());
}

/// Writes the state encoding.
#[derive(Debug)]
pub struct Writer<'n, S = Vec<u8>> {
    sink: S,
    pub(crate) allocated: usize,
    remaining: usize,
    /// The names that symbols in the value resolve through.
    names: Option<&'n Interner>,
}

impl Default for Writer<'_> {
    fn default() -> Self {
        Self::into(Vec::new())
    }
}

impl<'n, S: Sink> Writer<'n, S> {
    /// Writes into `sink`, after what it holds.
    #[must_use]
    pub const fn into(sink: S) -> Self {
        Self {
            sink,
            allocated: 0,
            remaining: usize::MAX,
            names: None,
        }
    }

    /// This writer, resolving symbols through `names` until [`Writer::without_names`].
    #[must_use]
    pub fn with_names<'m>(self, names: &'m Interner) -> Writer<'m, S> {
        Writer {
            sink: self.sink,
            allocated: self.allocated,
            remaining: self.remaining,
            names: Some(names),
        }
    }

    /// This writer, holding no names, so it outlives their guard.
    #[must_use]
    pub fn without_names(self) -> Writer<'static, S> {
        Writer {
            sink: self.sink,
            allocated: self.allocated,
            remaining: self.remaining,
            names: None,
        }
    }

    /// A symbol, as its bytes, so the encoding and its fingerprint mean the same in every process.
    ///
    /// # Panics
    ///
    /// If the writer holds no names. Only the engine's writers encode values with symbols.
    pub fn sym(&mut self, sym: Sym) {
        let names = self.names.expect("a writer of symbols holds the names");
        self.bytes(names.resolve(sym));
    }

    /// Reports owned payload capacity without changing the encoding.
    pub fn allocation(&mut self, bytes: usize) {
        self.allocated = self.allocated.saturating_add(bytes);
        self.remaining = self.remaining.saturating_sub(bytes);
    }

    /// Writes an already framed portion of an encoding.
    pub(crate) fn raw(&mut self, bytes: &[u8]) {
        self.remaining = self.remaining.saturating_sub(bytes.len());
        self.sink.put(bytes);
    }

    /// Writes display text without allocating a temporary string.
    pub(crate) fn display(&mut self, value: &impl fmt::Display) {
        let mut size = Writer::into(Size(0));
        fmt::write(&mut size, format_args!("{value}")).expect("the size sink cannot fail");
        self.count(size.finish().0);
        fmt::write(self, format_args!("{value}")).expect("the state sink cannot fail");
    }

    /// The completed sink.
    #[must_use]
    pub fn finish(self) -> S {
        self.sink
    }

    /// One byte.
    pub fn u8(&mut self, value: u8) {
        self.remaining = self.remaining.saturating_sub(1);
        self.sink.byte(value);
    }

    /// `0` or `1`.
    pub fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    /// A varint.
    pub fn u32(&mut self, value: u32) {
        self.u64(u64::from(value));
    }

    /// A varint: seven bits in each byte, low bits first, and the high bit
    /// set on every byte but the last.
    pub fn u64(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.u8(value.to_le_bytes()[0] | 0x80);
            value >>= 7;
        }
        self.u8(value.to_le_bytes()[0]);
    }

    /// A zigzag varint: 0, -1, 1, -2, ... become 0, 1, 2, 3, ...
    pub fn i64(&mut self, value: i64) {
        self.u64(((value << 1) ^ (value >> 63)).cast_unsigned());
    }

    /// A byte string: its length, then its bytes.
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.count(bytes.len());
        self.raw(bytes);
    }

    /// A string, as its UTF-8 bytes.
    pub fn str(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    /// The discriminant of an option or variant.
    pub fn tag(&mut self, tag: u8) {
        self.u8(tag);
    }

    /// The count that starts a sequence.
    pub fn count(&mut self, count: usize) {
        self.u64(count as u64);
    }

    /// A digest's 32 bytes, which need no length.
    pub fn digest(&mut self, digest: &B3) {
        self.raw(digest.as_bytes());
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
            if self.remaining == 0 {
                break;
            }
            encode(self, item);
        }
    }
}

/// One save of a state file: its generation and the checksum of its body. A state that a sweep or a new
/// worktree starts again takes each generation again, so a generation alone names no save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Saved {
    /// How many saves produced the file.
    pub generation: u64,
    /// The checksum of its body.
    pub checksum: u64,
}

/// The save of the state file `bytes`, if it has a readable header.
#[must_use]
pub fn saved(bytes: &[u8]) -> Option<Saved> {
    let (header, checksum, _) = read_header(bytes, None).ok()?;
    Some(Saved {
        generation: header.generation,
        checksum,
    })
}

impl<S: Sink> fmt::Write for Writer<'_, S> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.raw(text.as_bytes());
        Ok(())
    }
}

/// Reads the state encoding back. Every method returns `None` instead
/// of reading past the end or accepting a value the encoder never writes.
#[derive(Debug)]
pub struct Decoder<'a> {
    bytes: &'a [u8],
    budget: Option<&'a Budget>,
    pub(crate) graph: Option<Reservation>,
    /// The graph admission that stopped the decode, if one did.
    pub(crate) exhausted: Option<io::Error>,
    /// The names that decoded symbols join.
    names: Joins<'a>,
}

/// Where a decoder interns the symbols that it reads.
#[derive(Debug)]
enum Joins<'a> {
    /// It reads no symbol.
    None,
    /// The names of the engine, held for the whole decode.
    Held(&'a mut Interner),
    /// The names of a job that decodes beside other jobs.
    Shared(&'a Joining<'a>),
}

impl<'a> Decoder<'a> {
    /// Reads `bytes` from the start.
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            budget: None,
            graph: None,
            exhausted: None,
            names: Joins::None,
        }
    }

    /// Restores input values under the root's byte admission.
    pub(crate) const fn with_budget(bytes: &'a [u8], budget: &'a Budget, names: &'a mut Interner) -> Self {
        Self {
            bytes,
            budget: Some(budget),
            graph: None,
            exhausted: None,
            names: Joins::Held(names),
        }
    }

    /// Restores input values under the root's byte admission, interning through `names` beside other jobs.
    pub(crate) const fn joining(bytes: &'a [u8], budget: &'a Budget, names: &'a Joining<'a>) -> Self {
        Self {
            bytes,
            budget: Some(budget),
            graph: None,
            exhausted: None,
            names: Joins::Shared(names),
        }
    }

    /// Admits owned allocations before a state value constructs them. A refusal stays in `exhausted`.
    pub(crate) fn allocation(&mut self, bytes: usize) -> Option<()> {
        if let Some(graph) = &mut self.graph
            && let Err(error) = graph.grow(bytes)
        {
            self.exhausted = Some(error);
            return None;
        }
        Some(())
    }

    /// The admission for decoded input values. Plain format readers have no budget.
    pub(crate) const fn budget(&self) -> Option<&'a Budget> {
        self.budget
    }

    /// What is left.
    #[must_use]
    pub const fn rest(&self) -> &'a [u8] {
        self.bytes
    }

    /// The next `len` bytes.
    pub fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.bytes.split_at_checked(len)?;
        self.bytes = rest;
        Some(taken)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    /// One byte.
    pub fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|[byte]| byte)
    }

    /// `0` or `1`.
    pub fn bool(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    /// A varint that fits in 32 bits.
    pub fn u32(&mut self) -> Option<u32> {
        u32::try_from(self.u64()?).ok()
    }

    /// A varint in its one spelling: at most ten bytes, no bits past 64,
    /// and no trailing zero byte.
    pub fn u64(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for index in 0..10 {
            let byte = self.u8()?;
            let bits = u64::from(byte & 0x7f);
            if index == 9 && bits > 1 {
                return None;
            }
            value |= bits << (7 * index);
            if byte < 0x80 {
                return (index == 0 || byte != 0).then_some(value);
            }
        }
        None
    }

    /// A zigzag varint.
    pub fn i64(&mut self) -> Option<i64> {
        let value = self.u64()?;
        Some((value >> 1).cast_signed() ^ -(value & 1).cast_signed())
    }

    /// A count. It is never more than the bytes left, because each counted item
    /// takes at least one byte. Thus a corrupt count cannot reserve memory that
    /// the input does not back.
    pub fn count(&mut self) -> Option<usize> {
        usize::try_from(self.u64()?)
            .ok()
            .filter(|&count| count <= self.bytes.len())
    }

    /// A length-prefixed byte string.
    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = self.count()?;
        self.take(len)
    }

    /// A length-prefixed UTF-8 string.
    pub fn str(&mut self) -> Option<&'a str> {
        std::str::from_utf8(self.bytes()?).ok()
    }

    /// A string that must be one of `words`, as that word.
    pub fn word(&mut self, words: &[&'static str]) -> Option<&'static str> {
        let text = self.str()?;
        words.iter().find(|&&word| word == text).copied()
    }

    /// A symbol, as its text. `None` for a decoder that holds no names, or whose names cannot take a new name. That
    /// refusal stays in `exhausted`.
    pub fn sym(&mut self) -> Option<Sym> {
        let text = self.str()?;
        let interned = match &mut self.names {
            Joins::None => return None,
            Joins::Held(names) => names.intern_str(text),
            Joins::Shared(names) => names.intern(text.as_bytes()),
        };
        interned.map_err(|error| self.exhausted = Some(error)).ok()
    }

    /// A digest's 32 bytes.
    pub fn digest(&mut self) -> Option<B3> {
        self.array().map(B3::from_bytes)
    }

    /// An option: `0`, or `1` and the value.
    pub fn option<T>(&mut self, decode: impl FnOnce(&mut Self) -> Option<T>) -> Option<Option<T>> {
        match self.u8()? {
            0 => Some(None),
            1 => decode(self).map(Some),
            _ => None,
        }
    }

    /// A counted sequence.
    pub fn seq<T>(&mut self, mut decode: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let count = self.count()?;
        self.allocation(count.checked_mul(size_of::<T>())?)?;
        let mut values = Vec::new();
        values.try_reserve_exact(count).ok()?;
        for _ in 0..count {
            values.push(decode(self)?);
        }
        Some(values)
    }
}

/// Counts encoding bytes and owned capacity. Stops a probe at `limit` units of work.
/// A value that holds symbols needs `names`.
pub(crate) fn measure(value: &impl Persist, limit: usize, names: Option<&Interner>) -> Option<(usize, usize)> {
    let mut writer = Writer::into(Size(0));
    writer.names = names;
    writer.remaining = limit;
    value.encode(&mut writer);
    (writer.remaining > 0).then_some((writer.sink.0, writer.allocated))
}

/// The sink that `encode` writes into, when the bytes and the owned capacity that it reports stay under `limit`. The
/// writer stops each sequence at the limit, so an encoding past it writes about `limit` bytes, plus one item.
pub(crate) fn bounded<S: Sink>(sink: S, limit: usize, encode: impl FnOnce(&mut Writer<'_, S>)) -> Option<S> {
    let mut writer = Writer::into(sink);
    writer.remaining = limit;
    encode(&mut writer);
    (writer.remaining > 0).then(|| writer.finish())
}

/// Counts emitted bytes without retaining them.
pub(crate) struct Size(pub(crate) usize);

impl Writer<'_, Size> {
    /// Counts `len` bytes that another pass writes.
    pub(crate) fn skip(&mut self, len: usize) {
        self.remaining = self.remaining.saturating_sub(len);
        self.sink.0 = self.sink.0.saturating_add(len);
    }
}

impl Sink for Size {
    fn put(&mut self, bytes: &[u8]) {
        self.0 = self.0.saturating_add(bytes.len());
    }
}

/// A value the engine keeps across runs: written in the state encoding
/// (which its fingerprint hashes) and read back exactly.
pub trait Persist: Sized {
    /// Writes the state encoding and reports each owned allocation through [`Writer::allocation`].
    fn encode(&self, e: &mut Writer<'_, impl Sink>);

    /// Reads what [`Persist::encode`] wrote. `None` for anything else.
    fn decode(d: &mut Decoder<'_>) -> Option<Self>;
}

/// Implements [`Persist`] for the struct `$type` as the encoding of each field, in the order of the list. The order is
/// the format. The list names each field of the struct, or the struct does not compile.
macro_rules! persist {
    ($type:path { $($field:ident),+ $(,)? }) => {
        impl $crate::format::state::Persist for $type {
            fn encode(&self, e: &mut $crate::format::state::Writer<'_, impl $crate::digest::Sink>) {
                let Self { $($field),+ } = self;
                $($crate::format::state::Persist::encode($field, e);)+
            }

            fn decode(d: &mut $crate::format::state::Decoder<'_>) -> Option<Self> {
                Some(Self { $($field: $crate::format::state::Persist::decode(d)?),+ })
            }
        }
    };
}
pub(crate) use persist;

persist!(std::ops::Range<usize> { start, end });

impl Persist for () {
    fn encode(&self, _: &mut Writer<'_, impl Sink>) {}

    fn decode(_: &mut Decoder<'_>) -> Option<Self> {
        Some(())
    }
}

impl Persist for bool {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.bool(*self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.bool()
    }
}

impl Persist for u32 {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.u32(*self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.u32()
    }
}

impl Persist for u64 {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.u64(*self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.u64()
    }
}

impl Persist for i64 {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.i64(*self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.i64()
    }
}

impl Persist for usize {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.count(*self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        usize::try_from(d.u64()?).ok()
    }
}

impl Persist for String {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.capacity());
        e.str(self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let text = d.str()?;
        d.allocation(text.len())?;
        Some(text.to_owned())
    }
}

impl<T> Persist for Id<T> {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.u32(self.raw());
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.u32().map(Self::from_raw)
    }
}

impl Persist for Sym {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.sym(*self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.sym()
    }
}

impl Persist for B3 {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.digest(self);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.digest()
    }
}

/// The raw bytes, as a digest of the same length.
impl Persist for Sha256 {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.digest(&B3::from_bytes(*self.as_bytes()));
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.digest().map(|digest| Self::from_bytes(*digest.as_bytes()))
    }
}

/// A native string, in its form ([`native`]).
impl Persist for OsString {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.capacity());
        e.bytes(&native::bytes(self));
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let bytes = d.bytes()?;
        d.allocation(bytes.len())?;
        native::name(bytes).map(std::borrow::Cow::into_owned)
    }
}

/// A native path, as a native string.
impl Persist for PathBuf {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.capacity());
        e.bytes(&native::bytes(self.as_os_str()));
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        OsString::decode(d).map(Self::from)
    }
}

/// The encoding of a `PathBuf`, for a path that its holders share.
impl Persist for Arc<Path> {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.as_os_str().len());
        e.bytes(&native::bytes(self.as_os_str()));
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let bytes = d.bytes()?;
        d.allocation(bytes.len())?;
        native::name(bytes).map(|name| Self::from(Path::new(&*name)))
    }
}

impl<T: Persist> Persist for Box<T> {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(size_of::<T>());
        (**self).encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.allocation(size_of::<T>())?;
        T::decode(d).map(Self::new)
    }
}

/// The same encoding as a `Vec<PathBuf>`: the count, then the bytes of each path.
impl Persist for Paths {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.capacity());
        e.count(self.len());
        for path in self.iter() {
            if e.remaining == 0 {
                break;
            }
            e.bytes(&native::bytes(path.as_os_str()));
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let count = d.count()?;
        d.allocation(count.checked_mul(size_of::<u32>())?)?;
        let mut paths = Self::default();
        for _ in 0..count {
            let bytes = d.bytes()?;
            d.allocation(bytes.len())?;
            paths.push_bytes(bytes)?;
        }
        Some(paths)
    }
}

impl<T: Persist> Persist for Option<T> {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.option(self.as_ref(), |e, value| value.encode(e));
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.option(T::decode)
    }
}

impl<T: Persist> Persist for Vec<T> {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.allocation(self.capacity().saturating_mul(size_of::<T>()));
        e.seq(self, |e, value| value.encode(e));
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        d.seq(T::decode)
    }
}

impl<A: Persist, B: Persist> Persist for (A, B) {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.0.encode(e);
        self.1.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some((A::decode(d)?, B::decode(d)?))
    }
}

impl<A: Persist, B: Persist, C: Persist> Persist for (A, B, C) {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        self.0.encode(e);
        self.1.encode(e);
        self.2.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        Some((A::decode(d)?, B::decode(d)?, C::decode(d)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract: a varint has one spelling. The decoder reads back each
    /// value the writer writes, at every 7-bit boundary, and rejects an
    /// overlong form, bits past 64, and a cut-off form. Hand-derived: 300 is
    /// `ac 02`, and zigzag maps -1 to 1. Catches a decoder that accepts two
    /// spellings of one value, so equal values could get unequal fingerprints.
    #[test]
    fn varints_have_one_spelling() {
        let written = |value: u64| {
            let mut w = Writer::default();
            w.u64(value);
            w.finish()
        };
        assert_eq!(written(300), [0xac, 0x02]);
        for shift in 0..64 {
            for value in [(1u64 << shift) - 1, 1 << shift] {
                let bytes = written(value);
                let mut d = Decoder::new(&bytes);
                assert_eq!((d.u64(), d.rest().len()), (Some(value), 0), "{value}");
            }
        }
        let mut w = Writer::default();
        w.i64(-1);
        w.i64(i64::MIN);
        let bytes = w.finish();
        let mut d = Decoder::new(&bytes);
        assert_eq!((bytes[0], d.i64(), d.i64()), (1, Some(-1), Some(i64::MIN)));
        let mut max = vec![0xff; 9];
        max.push(0x01);
        assert_eq!(Decoder::new(&max).u64(), Some(u64::MAX));
        let mut past = vec![0xff; 9];
        past.push(0x02);
        for bad in [&[0x80, 0x00][..], &[0x81, 0x80, 0x00], &past, &[0xff; 10], &[0x80]] {
            assert_eq!(Decoder::new(bad).u64(), None, "{bad:02x?}");
        }
    }

    /// Contract: each reader of a native string of the state reads the string that
    /// Windows wrote: a string, a path list, and a listing (`format::native`). Windows writes WTF-8, in which a lone
    /// surrogate takes three bytes. A surrogate pair in two 3-byte sequences is not WTF-8, so each reader refuses it.
    /// Catches a reader that takes only UTF-8: then a path list or a listing computes again in each run, and a key gives
    /// SR9001. Catches a reader that takes the pair: its string encodes to other bytes, so the key does not equal itself.
    /// Oracle: the bytes by hand, from the WTF-8 specification.
    #[cfg(windows)]
    #[test]
    fn each_reader_of_a_native_string_takes_wtf8_alone() {
        use std::os::windows::ffi::OsStringExt;

        use crate::sys::fs::Entries;
        crate::sys::rt::Runtime::new().unwrap().run(async |runtime| {
            let rows: [(&[u8], Option<&[u16]>); 3] = [
                (b"a\xED\xA0\x80b", Some(&[0x61, 0xD800, 0x62])),
                (b"\xED\xBF\xBF", Some(&[0xDFFF])),
                (b"\xED\xA0\x80\xED\xB0\x80", None),
            ];
            for (bytes, units) in rows {
                // A string is its length, then its bytes. A list starts with its count, and an entry ends with its kind.
                let string = [&[u8::try_from(bytes.len()).unwrap()][..], bytes].concat();
                let decoded = OsString::decode(&mut Decoder::new(&string));
                let listed = Paths::decode(&mut Decoder::new(&[&[1][..], &string].concat()));
                let entries = [&[1][..], &string, &[0]].concat();
                let mut names = Interner::new(runtime.graph());
                let entries = Entries::decode(&mut Decoder::with_budget(&entries, runtime.buffers(), &mut names));
                assert_eq!(
                    (
                        decoded,
                        listed.map(|paths| paths.get(0).unwrap().as_os_str().to_owned()),
                        entries.map(|entries| (&entries).into_iter().next().unwrap().name.to_owned())
                    ),
                    (
                        units.map(OsString::from_wide),
                        units.map(OsString::from_wide),
                        units.map(OsString::from_wide)
                    ),
                    "{bytes:02x?}"
                );
            }
        });
    }
}
