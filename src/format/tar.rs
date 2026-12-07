//! A streaming reader of tar archives: ustar, GNU, and pax (POSIX.1-2001). A writer of archives of regular files, in
//! the form of the archives of Cargo.
//!
//! The reader receives inflated download bytes and emits entries followed by body bytes. It copies no body bytes. An
//! archive is a list of 512-byte blocks: each entry is a header block, then its body padded to a whole block. GNU `L`
//! and `K` entries supply the next entry's long path or link target. pax `x` supplies `path`, `linkpath`, and `size`.
//! Two zero blocks end the archive. The reader names each path as the archive writes it: a writer contains each path.
//!
//! `differs` and `Folded` hold the names that an archive of subrosa can hold. The contained writer of each unpack
//! (`source::archive`) and [`Writer`] take them, so a package never fails its own unpack.

use std::borrow::Cow;

use crate::{digest::Sink, model::hash::FastMap};

const BLOCK: usize = 512;

/// The largest body of a GNU long name or a pax header, which the reader holds whole.
const EXTENDED: u64 = 1 << 20;

/// Why an archive does not read, or why [`Writer`] refuses a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The rule that the archive breaks, or the rule that the file breaks, which follows its path.
    pub rule: &'static str,
}

/// The kind of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link to the target of the entry.
    Symlink,
    /// A hard link to the earlier entry that its target names.
    Hardlink,
}

/// One entry, before the bytes of its body.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    /// The path, as the archive writes it.
    pub path: &'a [u8],
    /// The kind.
    pub kind: Kind,
    /// The permission bits.
    pub mode: u32,
    /// The size of the body: 0 for each kind but a file.
    pub size: u64,
    /// The target of a link, as the archive writes it. A file or a directory leaves it empty.
    pub target: &'a [u8],
}

/// What the archive holds, in order.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// An entry starts.
    Entry(Entry<'a>),
    /// Bytes of the body of the entry.
    Data(&'a [u8]),
    /// The archive ended with its zero blocks.
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// At a header block.
    Header,
    /// Inside the body of a file, with this count of bytes left, then this count of padding bytes.
    Body(u64, usize),
    /// Inside the body of an extended header of this type, with this count of bytes left, then padding.
    Extended(u8, u64, usize),
    /// Inside bytes that no event takes, with this count left.
    Skip(u64),
    /// After the first zero block.
    Zero,
    /// After the end.
    Ended,
}

/// The reader of one archive.
#[derive(Debug)]
pub struct Reader {
    state: State,
    /// The bytes of a block that did not arrive whole, or of an extended header.
    partial: Vec<u8>,
    /// The path, the link target, and the size that the extended headers give the next entry.
    path: Option<Vec<u8>>,
    target: Option<Vec<u8>>,
    size: Option<u64>,
    failed: Option<Error>,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            state: State::Header,
            partial: Vec::new(),
            path: None,
            target: None,
            size: None,
            failed: None,
        }
    }
}

impl Reader {
    /// Reads `bytes` and gives each event to `sink`, in order.
    ///
    /// # Errors
    ///
    /// The [`Error`] of a block that breaks the format. The reader then takes no more bytes.
    pub fn read(&mut self, mut bytes: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        while !bytes.is_empty() {
            if let Err(error) = self.step(&mut bytes, sink) {
                self.failed = Some(error);
                return Err(error);
            }
        }
        Ok(())
    }

    /// The input ended. It may end after the zero blocks, or at a header with none: the checksum of the archive
    /// guards its length.
    ///
    /// # Errors
    ///
    /// The input ended inside a block, a body, or an extended header, or an earlier read failed.
    pub fn finish(&self) -> Result<(), Error> {
        match (self.failed, self.state, self.partial.is_empty()) {
            (Some(error), ..) => Err(error),
            (None, State::Header | State::Zero | State::Ended, true) => Ok(()),
            _ => Err(Error {
                rule: "the archive ends inside an entry",
            }),
        }
    }

    fn step(&mut self, bytes: &mut &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        match self.state {
            State::Header | State::Zero => {
                let take = (BLOCK - self.partial.len()).min(bytes.len());
                self.partial.extend_from_slice(&bytes[..take]);
                *bytes = &bytes[take..];
                if self.partial.len() == BLOCK {
                    // The block comes back empty, so each header reuses its bytes.
                    let mut block = std::mem::take(&mut self.partial);
                    self.header(&block, sink)?;
                    block.clear();
                    self.partial = block;
                }
            }
            State::Body(left, padding) => {
                let take = usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len());
                if take > 0 {
                    sink(Event::Data(&bytes[..take]));
                }
                *bytes = &bytes[take..];
                let left = left - take as u64;
                self.state = State::Body(left, padding);
                if left == 0 {
                    self.skip(padding as u64);
                }
            }
            State::Extended(kind, left, padding) => {
                let take = usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len());
                self.partial.extend_from_slice(&bytes[..take]);
                *bytes = &bytes[take..];
                let left = left - take as u64;
                self.state = State::Extended(kind, left, padding);
                if left == 0 {
                    let body = std::mem::take(&mut self.partial);
                    self.extended(kind, &body)?;
                    self.skip(padding as u64);
                }
            }
            State::Skip(left) => {
                let take = usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len());
                *bytes = &bytes[take..];
                self.skip(left - take as u64);
            }
            State::Ended => {
                // Zero blocks may pad an archive to a record size after its end.
                if bytes.iter().any(|&byte| byte != 0) {
                    return Err(Error {
                        rule: "bytes other than zeros follow the end of the archive",
                    });
                }
                *bytes = &[];
            }
        }
        Ok(())
    }

    /// Moves to the next header after `left` more bytes that no event takes, such as the padding of a body.
    fn skip(&mut self, left: u64) {
        self.state = match left {
            0 => State::Header,
            left => State::Skip(left),
        };
    }

    fn header(&mut self, block: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        if block.iter().all(|&byte| byte == 0) {
            self.state = match self.state {
                State::Zero => {
                    sink(Event::End);
                    State::Ended
                }
                _ => State::Zero,
            };
            return Ok(());
        }
        if self.state == State::Zero {
            return Err(Error {
                rule: "an entry follows a single zero block",
            });
        }
        // The checksum counts its own field as spaces. Some writers sum signed bytes.
        let stored = octal(&block[148..156]).ok_or(Error {
            rule: "a header checksum is not octal",
        })?;
        let bytes = block[..148].iter().chain(&block[156..]).copied();
        let unsigned = 8 * u64::from(b' ') + bytes.clone().map(u64::from).sum::<u64>();
        if stored != unsigned {
            let signed = 8 * i64::from(b' ') + bytes.map(|byte| i64::from(byte.cast_signed())).sum::<i64>();
            if i64::try_from(stored).ok() != Some(signed) {
                return Err(Error {
                    rule: "a header checksum does not match the header",
                });
            }
        }
        let size = number(&block[124..136]).ok_or(Error {
            rule: "a header size is not a number",
        })?;
        let kind = block[156];
        let pad = padding(size);
        if matches!(kind, b'L' | b'K' | b'x') {
            if size > EXTENDED {
                return Err(Error {
                    rule: "an extended header is larger than 1 MiB",
                });
            }
            self.state = State::Extended(kind, size, pad);
            if size == 0 {
                self.extended(kind, &[])?;
                self.skip(pad as u64);
            }
            return Ok(());
        }
        let kind = match kind {
            b'0' | 0 | b'7' => Kind::File,
            b'5' => Kind::Directory,
            b'2' => Kind::Symlink,
            b'1' => Kind::Hardlink,
            // A pax global header and a GNU volume label carry nothing that a tree needs. Their bodies give no event.
            b'g' | b'V' => {
                self.skip(size.saturating_add(pad as u64));
                return Ok(());
            }
            _ => {
                return Err(Error {
                    rule: "an entry is a device, a FIFO, or of an unknown type",
                });
            }
        };
        let ustar = &block[257..263] == b"ustar\0";
        let path = match self.path.take() {
            Some(path) => Cow::Owned(path),
            None => {
                let name = field(&block[..100]);
                let prefix = field(&block[345..500]);
                match ustar && !prefix.is_empty() {
                    true => Cow::Owned([prefix, b"/", name].concat()),
                    false => Cow::Borrowed(name),
                }
            }
        };
        let target = self.target.take();
        let size = match kind {
            Kind::File => self.size.take().unwrap_or(size),
            _ => {
                self.size = None;
                0
            }
        };
        let mode = u32::try_from(octal(&block[100..108]).unwrap_or(0) & 0o7777).unwrap_or(0);
        sink(Event::Entry(Entry {
            path: &path,
            kind,
            mode,
            size,
            target: target.as_deref().unwrap_or_else(|| field(&block[157..257])),
        }));
        // A pax size replaces the size of the header, so the padding follows the body that the archive holds.
        self.state = match size {
            0 => State::Header,
            _ => State::Body(size, padding(size)),
        };
        Ok(())
    }

    /// Takes the body of a GNU long name or link, or of a pax header, for the next entry.
    fn extended(&mut self, kind: u8, body: &[u8]) -> Result<(), Error> {
        match kind {
            b'L' => self.path = Some(field(body).to_vec()),
            b'K' => self.target = Some(field(body).to_vec()),
            _ => {
                // Each record is `<length> <key>=<value>\n`, where the length counts the whole record.
                let mut rest = body;
                while !rest.is_empty() {
                    let broken = Error {
                        rule: "a pax record is not `<length> <key>=<value>`",
                    };
                    let space = rest.iter().position(|&byte| byte == b' ').ok_or(broken)?;
                    let length: usize = std::str::from_utf8(&rest[..space])
                        .ok()
                        .and_then(|text| text.parse().ok())
                        .ok_or(broken)?;
                    let record = rest.get(space + 1..length).ok_or(broken)?;
                    let record = record.strip_suffix(b"\n").ok_or(broken)?;
                    let equals = record.iter().position(|&byte| byte == b'=').ok_or(broken)?;
                    let (key, value) = (&record[..equals], &record[equals + 1..]);
                    match key {
                        b"path" => self.path = Some(value.to_vec()),
                        b"linkpath" => self.target = Some(value.to_vec()),
                        b"size" => {
                            let size = std::str::from_utf8(value).ok().and_then(|text| text.parse().ok());
                            self.size = Some(size.ok_or(broken)?);
                        }
                        _ => {}
                    }
                    rest = &rest[length..];
                }
            }
        }
        Ok(())
    }
}

/// The bytes of a field before its first NUL.
fn field(bytes: &[u8]) -> &[u8] {
    bytes
        .iter()
        .position(|&byte| byte == 0)
        .map_or(bytes, |end| &bytes[..end])
}

/// An octal field: digits, with spaces or NULs around them. An empty field is 0.
fn octal(bytes: &[u8]) -> Option<u64> {
    let digits = field(bytes).trim_ascii();
    digits.iter().try_fold(0u64, |value, &digit| match digit {
        b'0'..=b'7' => value.checked_mul(8)?.checked_add(u64::from(digit - b'0')),
        _ => None,
    })
}

/// A number field: octal, or base-256 when its first byte has its high bit set (GNU), for a size of 8 GiB or more.
fn number(bytes: &[u8]) -> Option<u64> {
    match bytes.first() {
        Some(&first) if first & 0x80 != 0 => {
            if first & 0x40 != 0 {
                return None;
            }
            (bytes[1..].iter()).try_fold(u64::from(first & 0x3f), |value, &byte| {
                value.checked_mul(256)?.checked_add(u64::from(byte))
            })
        }
        _ => octal(bytes),
    }
}

/// The rule that a component of the path of an entry breaks. Rejects empty, `.`, and `..` components. With `portable`,
/// rejects names that differ between hosts.
pub(crate) fn differs(component: &str, portable: bool) -> Option<&'static str> {
    if component.is_empty() || component == "." || component == ".." {
        return Some("has an empty, `.`, or `..` component");
    }
    if !portable {
        return None;
    }
    if component.ends_with(['.', ' ']) {
        return Some("has a component that ends with a dot or a space, which Windows drops");
    }
    if component
        .chars()
        .any(|c| c.is_control() || matches!(c, ':' | '\\' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Some("has a character that Windows reserves");
    }
    let stem = component.split('.').next().unwrap_or(component).as_bytes();
    let device = [b"CON", b"PRN", b"AUX", b"NUL"]
        .into_iter()
        .any(|word| stem.eq_ignore_ascii_case(word))
        || stem.split_last().is_some_and(|(digit, prefix)| {
            digit.is_ascii_digit() && (prefix.eq_ignore_ascii_case(b"COM") || prefix.eq_ignore_ascii_case(b"LPT"))
        });
    device.then_some("has a component that is a device name on Windows")
}

/// Each path of a portable tree so far, in lower case, and whether it names a directory.
#[derive(Debug, Default)]
pub(crate) struct Folded(FastMap<String, bool>);

impl Folded {
    /// Takes `path` for a directory, or for a file or a link, or gives the rule that it breaks: an earlier path of
    /// another kind is the same, also in another case.
    pub(crate) fn claim(&mut self, path: &str, directory: bool) -> Option<&'static str> {
        let earlier = *self.0.entry(path.to_lowercase()).or_insert(directory);
        (earlier != directory).then_some("has the path of another kind of entry, or differs from it only in case")
    }
}

/// The time of each file that [`Writer`] writes, 2006-07-24, as Cargo writes it: not 0, and after 1980, so a tool that
/// repacks the tree into zip takes it.
const TIME: u64 = 1_153_704_088;

/// The longest path that a header holds. A longer path goes in a GNU `L` entry before it.
const NAME: usize = 100;

/// The writer of an archive of the regular files of one directory, `<name>-<version>/`, with no metadata of the host.
/// Each file takes a GNU header, after a GNU `L` entry where its path takes more than 100
/// bytes, as Cargo writes them. Mode 0o644 or 0o755, user and group 0 with no names, one time, and no directory
/// entries. The files come in byte order of their paths. Two zero blocks end the archive.
#[derive(Debug)]
pub struct Writer<W = Vec<u8>> {
    out: W,
    /// The directory of each file, with its `/`.
    root: String,
    /// The path of the last file, which the next one follows in byte order.
    last: String,
    /// The kind of each path so far, as the unpack of the archive takes it.
    folded: Folded,
}

impl Writer {
    /// A writer of the files of the directory `root`, such as `app-0.1.0`, into memory.
    #[must_use]
    pub fn new(root: &str) -> Self {
        Self::to(root, Vec::new())
    }
}

impl<W: Sink> Writer<W> {
    /// Adds the file `path`, relative to the root, with the body `bytes`, and mode 0o755 when it is `executable`.
    ///
    /// # Errors
    ///
    /// The path does not follow the path before it in byte order, the unpack of the archive refuses it,
    /// or the body takes 8 GiB or more.
    pub fn file(&mut self, path: &str, executable: bool, bytes: &[u8]) -> Result<(), Error> {
        let size = bytes.len() as u64;
        let header = self.header(path, executable, size)?;
        self.out.put(&header);
        self.out.put(bytes);
        self.out.put(&[0; BLOCK][..padding(size)]);
        Ok(())
    }

    /// The output after the two zero blocks that end the archive.
    #[must_use]
    pub fn finish(mut self) -> W {
        self.out.put(&[0; 2 * BLOCK]);
        self.out
    }
}

impl<W: std::io::Write> Writer<W> {
    /// Adds the file `path` of `size` bytes, relative to the root, whose body it copies from `body`, and mode 0o755
    /// when it is `executable`.
    ///
    /// # Errors
    ///
    /// A refusal of [`Writer::file`], of the kind `InvalidInput` with the rule as its text, an error of `body` or of
    /// the output, or a body that gives another count of bytes than `size`.
    pub fn copy(
        &mut self,
        path: &str,
        executable: bool,
        (size, body): (u64, &mut impl std::io::Read),
    ) -> std::io::Result<()> {
        let refused = |error: Error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error.rule);
        let header = self.header(path, executable, size).map_err(refused)?;
        self.out.write_all(&header)?;
        let copied = std::io::copy(&mut std::io::Read::take(&mut *body, size), &mut self.out)?;
        if copied != size {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if body.read(&mut [0])? != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the body holds more bytes than its size",
            ));
        }
        let pad = [0; BLOCK];
        self.out.write_all(&pad[..padding(size)])
    }

    /// The output of the archive, after its two zero blocks.
    pub fn end(mut self) -> std::io::Result<W> {
        self.out.write_all(&[0; 2 * BLOCK])?;
        self.out.flush()?;
        Ok(self.out)
    }
}

impl<W> Writer<W> {
    /// A writer of the files of the directory `root` into `out`.
    pub fn to(root: &str, out: W) -> Self {
        Self {
            out,
            root: format!("{root}/"),
            last: String::new(),
            folded: Folded::default(),
        }
    }

    /// The header of the file `path` of `size` bytes, with the refusals of [`Writer::file`].
    fn header(&mut self, path: &str, executable: bool, size: u64) -> Result<Vec<u8>, Error> {
        if path <= self.last.as_str() {
            return Err(Error {
                rule: "does not follow the path before it in byte order",
            });
        }
        // The rules of a portable tree: each component, each directory above the file, and the file.
        let refused = (path.split('/').find_map(|component| differs(component, true)))
            .or_else(|| (path.match_indices('/')).find_map(|(at, _)| self.folded.claim(path.get(..at)?, true)))
            .or_else(|| self.folded.claim(path, false));
        if let Some(rule) = refused {
            return Err(Error { rule });
        }
        if size >= 1 << 33 {
            return Err(Error {
                rule: "takes 8 GiB or more, which a header cannot name",
            });
        }
        let full = format!("{}{path}", self.root);
        let mut header = Vec::new();
        if full.len() > NAME {
            // The `L` entry of Cargo: time 0, and the path with a NUL. The header keeps the path cut at a character.
            entry(&mut header, (b"././@LongLink", b'L'), (0o644, 0), full.len() as u64 + 1);
            header.extend_from_slice(full.as_bytes());
            // The first byte of the padding is the NUL.
            header.resize((header.len() + 1).next_multiple_of(BLOCK), 0);
        }
        let mode = if executable { 0o755 } else { 0o644 };
        let name = &full.as_bytes()[..full.floor_char_boundary(NAME)];
        entry(&mut header, (name, b'0'), (mode, TIME), size);
        path.clone_into(&mut self.last);
        Ok(header)
    }
}

/// The count of zero bytes that pad a body of `size` bytes to a whole block. No `size` overflows it: the reader gives
/// it the size of an untrusted header.
fn padding(size: u64) -> usize {
    (BLOCK - usize::try_from(size % BLOCK as u64).unwrap_or(0)) % BLOCK
}

/// Appends to `out` a header of `name` and `kind`, with `mode` and `time`, for a body of `size` bytes.
fn entry(out: &mut Vec<u8>, (name, kind): (&[u8], u8), (mode, time): (u64, u64), size: u64) {
    let mut header = [0u8; BLOCK];
    header[..name.len()].copy_from_slice(name);
    for (field, value) in [
        (100..108, mode),
        (108..116, 0),
        (116..124, 0),
        (124..136, size),
        (136..148, time),
    ] {
        octal_into(&mut header[field], value);
    }
    header[156] = kind;
    header[257..265].copy_from_slice(b"ustar  \0");
    // Cargo gives a file, and no `L` entry, the device numbers 0.
    if kind == b'0' {
        octal_into(&mut header[329..337], 0);
        octal_into(&mut header[337..345], 0);
    }
    // The checksum counts its own field as spaces.
    header[148..156].fill(b' ');
    let sum = header.iter().map(|&byte| u64::from(byte)).sum();
    octal_into(&mut header[148..156], sum);
    out.extend_from_slice(&header);
}

/// Writes `value` into `field` as Cargo writes each number: octal digits, with zeros before them, then a NUL.
fn octal_into(field: &mut [u8], value: u64) {
    let (digits, end) = field.split_at_mut(field.len() - 1);
    digits.copy_from_slice(format!("{value:0width$o}", width = digits.len()).as_bytes());
    end[0] = 0;
}

#[cfg(test)]
mod tests;
