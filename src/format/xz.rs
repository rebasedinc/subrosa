//! A streaming reader for one xz stream, format 1.2.1, and its blocks' LZMA2 data. Decompresses Rust dist toolchain
//! archives.
//!
//! The reader takes bytes as they come, from a download, and gives the decompressed bytes to a sink in order. A
//! stream is a header, blocks, an index of the blocks, and a footer. A block is a header, LZMA2 chunks, padding, and
//! the check that the stream header names. The reader waits for each part whole: a header of at most 1 KiB, or a
//! chunk of at most 64 KiB of input. It holds the window of the dictionary, which grows with the output to the size
//! that the block header names, at most 1 GiB. The index must hold the sizes of the blocks that the reader read.
//! Bytes after the stream are left, as the `XzDecoder` of rustup leaves them. A sink can stop the stream. Decoding
//! then continues by at most the remainder of one 2 MiB chunk.
//!
//! The Rust dist writes one block with no check and no filter but LZMA2. A block with another filter, such as BCJ or
//! delta, fails. So does a stream with a CRC-64 check, which subrosa does not verify.

mod lzma;

use std::ops::ControlFlow;

use crate::digest::{Crc32, Sha256Stream};

/// The first bytes of a stream.
const MAGIC: [u8; 6] = [0xfd, b'7', b'z', b'X', b'Z', 0];

/// The last bytes of a stream.
const FOOTER: [u8; 2] = *b"YZ";

/// The filter ID of LZMA2.
const LZMA2: u64 = 0x21;

/// The largest dictionary that a block may name: eight times the 128 MiB of the Rust dist.
const DICTIONARY: usize = 1 << 30;

/// Why a stream does not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The rule that the stream breaks.
    pub rule: &'static str,
}

const fn error(rule: &'static str) -> Error {
    Error { rule }
}

/// The error of each read and finish of a stream after its sink stopped it. The caller reports its own reason.
const STOPPED: Error = error("the sink stopped the stream");

/// Why a step of the reader stops.
enum Stop {
    /// The input ended inside a part of the stream, so the reader waits for more.
    Short,
    /// The sink stopped the stream.
    Sunk,
    /// The stream breaks a rule.
    Broken(Error),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Broken(error)
    }
}

const fn broken(rule: &'static str) -> Stop {
    Stop::Broken(error(rule))
}

/// The check of the decompressed bytes of each block, which the stream header names.
#[derive(Clone, Debug)]
enum Check {
    None,
    Crc32(Crc32),
    Sha256(Sha256Stream),
}

impl Check {
    /// The check of the ID `id` of the stream flags.
    fn of(id: u8) -> Result<Self, Error> {
        match id {
            0x00 => Ok(Self::None),
            0x01 => Ok(Self::Crc32(Crc32::default())),
            0x0a => Ok(Self::Sha256(Sha256Stream::default())),
            0x04 => Err(error("the stream has a CRC-64 check, which subrosa does not verify")),
            _ => Err(error("the stream has a check of a reserved ID")),
        }
    }

    /// The same check, of no bytes.
    fn fresh(&self) -> Self {
        match self {
            Self::None => Self::None,
            Self::Crc32(_) => Self::Crc32(Crc32::default()),
            Self::Sha256(_) => Self::Sha256(Sha256Stream::default()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::None => {}
            Self::Crc32(crc) => crc.update(bytes),
            Self::Sha256(sha) => sha.update(bytes),
        }
    }

    /// The bytes of the check after a block.
    const fn size(&self) -> usize {
        match self {
            Self::None => 0,
            Self::Crc32(_) => 4,
            Self::Sha256(_) => 32,
        }
    }

    /// Whether `stored` is the check of the bytes so far.
    fn holds(&self, stored: &[u8]) -> bool {
        match self {
            Self::None => true,
            Self::Crc32(crc) => stored == crc.value().to_le_bytes(),
            Self::Sha256(sha) => stored == sha.digest().as_bytes(),
        }
    }
}

/// The sizes of the block in progress.
#[derive(Clone, Copy, Debug, Default)]
struct Block {
    /// The bytes of its header.
    header: u64,
    /// The compressed size and the uncompressed size that its header names.
    compressed: Option<u64>,
    uncompressed: Option<u64>,
    /// The bytes of its LZMA2 data so far, and the bytes that they decompress to.
    taken: u64,
    given: u64,
}

/// Where the reader is in the stream.
#[derive(Clone, Debug)]
enum State {
    /// The stream header.
    Header,
    /// A block header, or the index after the last block.
    Block,
    /// The next LZMA2 chunk of a block.
    Chunk,
    /// The padding and the check of a block.
    Check,
    /// The index, as the blocks that the reader read write it.
    Index(Vec<u8>),
    /// The stream footer, after an index of this many bytes.
    Footer(usize),
    /// The stream ended.
    Done,
}

/// The stream that the reader is in, apart from its input.
#[derive(Clone, Debug)]
struct Stream {
    state: State,
    /// The stream flags of the header, which the footer repeats.
    flags: [u8; 2],
    check: Check,
    lzma: lzma::Lzma2,
    block: Block,
    /// The record of each block so far, as the index writes it: its unpadded size and its uncompressed size.
    records: Vec<u8>,
    blocks: u64,
}

/// The reader of one xz stream.
#[derive(Clone, Debug)]
pub struct Reader {
    stream: Stream,
    /// The bytes that came and that the reader did not take.
    input: Vec<u8>,
    /// The position of the next byte in `input`.
    at: usize,
    failed: Option<Error>,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            stream: Stream {
                state: State::Header,
                flags: [0; 2],
                check: Check::None,
                lzma: lzma::Lzma2::default(),
                block: Block::default(),
                records: Vec::new(),
                blocks: 0,
            },
            input: Vec::new(),
            at: 0,
            failed: None,
        }
    }
}

impl Reader {
    /// Reads `bytes` and gives each decompressed byte to `sink`, in order. A sink returning `Break` stops the stream
    /// and returns from the read immediately. Later reads and [`Reader::finish`] fail with "the sink stopped the
    /// stream".
    ///
    /// # Errors
    ///
    /// The [`Error`] of a broken rule. The reader then takes no more bytes.
    pub fn read(&mut self, bytes: &[u8], sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if matches!(self.stream.state, State::Done) {
            return Ok(());
        }
        self.input.extend_from_slice(bytes);
        let result = self.run(sink);
        self.input.drain(..self.at);
        self.at = 0;
        match result {
            Ok(()) | Err(Stop::Short) => Ok(()),
            Err(Stop::Sunk) => {
                self.failed = Some(STOPPED);
                Ok(())
            }
            Err(Stop::Broken(error)) => {
                self.failed = Some(error);
                Err(error)
            }
        }
    }

    /// Checks that the stream ended, with its footer.
    ///
    /// # Errors
    ///
    /// The input ended inside the stream, or an earlier read failed.
    pub fn finish(&self) -> Result<(), Error> {
        match (self.failed, &self.stream.state) {
            (Some(error), _) => Err(error),
            (None, State::Done) => Ok(()),
            (None, _) => Err(error("the input ends inside the stream")),
        }
    }

    /// Moves through the stream as far as the input goes: to its end, or to the stop of the next step.
    fn run(&mut self, sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> Result<(), Stop> {
        while !matches!(self.stream.state, State::Done) {
            self.at += self.stream.step(&self.input[self.at..], sink)?;
        }
        Ok(())
    }
}

impl Stream {
    /// Reads the next part of the stream from the start of `bytes`. The bytes that it takes.
    fn step(&mut self, bytes: &[u8], sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> Result<usize, Stop> {
        match &self.state {
            State::Header => {
                self.flags = stream(bytes)?;
                self.check = Check::of(self.flags[1])?;
                self.state = State::Block;
                Ok(12)
            }
            State::Block if bytes.first() == Some(&0) => {
                self.state = State::Index(index(&self.records, self.blocks));
                Ok(0)
            }
            State::Block => {
                let (block, dictionary) = header(bytes)?;
                self.block = block;
                self.check = self.check.fresh();
                self.lzma.begin(dictionary);
                self.state = State::Chunk;
                Ok(usize::try_from(block.header).unwrap_or(0))
            }
            State::Chunk => {
                let (taken, end) = self.chunk(bytes, sink)?;
                if end {
                    self.state = State::Check;
                }
                Ok(taken)
            }
            State::Check => {
                let taken = self.trailer(bytes)?;
                self.state = State::Block;
                Ok(taken)
            }
            State::Index(expected) => {
                let taken = expected.len();
                if bytes.get(..taken).ok_or(Stop::Short)? != expected.as_slice() {
                    return Err(broken("the index does not match the blocks"));
                }
                self.state = State::Footer(taken);
                Ok(taken)
            }
            State::Footer(index) => {
                footer(bytes, self.flags, *index)?;
                self.state = State::Done;
                Ok(12)
            }
            State::Done => Ok(0),
        }
    }

    /// Reads the next LZMA2 chunk of the block, and gives its bytes to `sink` through the check. A chunk that passes a
    /// size of the block header fails before it decodes. The bytes that it takes, and whether it ends the block.
    fn chunk(&mut self, bytes: &[u8], sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> Result<(usize, bool), Stop> {
        let chunk = lzma::chunk(bytes)?;
        let length = chunk.length();
        let block = &mut self.block;
        if block.compressed.is_some_and(|size| block.taken + length as u64 > size) {
            return Err(broken("a block does not match the compressed size of its header"));
        }
        if block
            .uncompressed
            .is_some_and(|size| block.given + chunk.unpacked as u64 > size)
        {
            return Err(broken("a block does not match the uncompressed size of its header"));
        }
        let bytes = bytes.get(..length).ok_or(Stop::Short)?;
        let (check, given) = (&mut self.check, &mut block.given);
        let mut flow = ControlFlow::Continue(());
        self.lzma.decode(&chunk, bytes, &mut |out| {
            if flow.is_continue() {
                check.update(out);
                *given += out.len() as u64;
                flow = sink(out);
            }
        })?;
        if flow.is_break() {
            return Err(Stop::Sunk);
        }
        block.taken += length as u64;
        Ok((length, chunk.end()))
    }

    /// Reads the padding and the check of the block, and keeps its record for the index. The bytes that it takes.
    fn trailer(&mut self, bytes: &[u8]) -> Result<usize, Stop> {
        let block = &self.block;
        let padding = usize::try_from(block.taken.wrapping_neg() % 4).unwrap_or(0);
        let read = bytes.get(..padding + self.check.size()).ok_or(Stop::Short)?;
        if read[..padding].iter().any(|&byte| byte != 0) {
            return Err(broken("the padding of a block is not zero"));
        }
        if !self.check.holds(&read[padding..]) {
            return Err(broken("the check of a block does not match its bytes"));
        }
        if block.compressed.is_some_and(|size| size != block.taken) {
            return Err(broken("a block does not match the compressed size of its header"));
        }
        if block.uncompressed.is_some_and(|size| size != block.given) {
            return Err(broken("a block does not match the uncompressed size of its header"));
        }
        number(&mut self.records, block.header + block.taken + self.check.size() as u64);
        number(&mut self.records, block.given);
        self.blocks += 1;
        Ok(read.len())
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::default();
    crc.update(bytes);
    crc.value()
}

/// The little-endian `u32` of 4 bytes.
fn le32(bytes: &[u8]) -> u32 {
    let mut word = [0u8; 4];
    word.copy_from_slice(bytes);
    u32::from_le_bytes(word)
}

/// Appends `value` in least-significant-first groups of seven bits per byte. Every byte except the last has its high
/// bit set.
fn number(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(u8::try_from(value & 0x7f).unwrap_or(0) | 0x80);
        value >>= 7;
    }
    out.push(u8::try_from(value).unwrap_or(0));
}

/// Reads a number of the format at `at` in `bytes`: at most 9 bytes, with no zero byte after the first. `None` for a
/// number that breaks a rule or passes the end.
fn read_number(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..63).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return (byte != 0 || shift == 0).then_some(value);
        }
    }
    None
}

/// Reads the stream header: the magic, the stream flags, and their CRC-32. The flags hold only the ID of the check.
fn stream(bytes: &[u8]) -> Result<[u8; 2], Stop> {
    let header = bytes.get(..12).ok_or(Stop::Short)?;
    if header[..6] != MAGIC {
        return Err(broken("the input is not xz"));
    }
    let flags = [header[6], header[7]];
    if crc32(&flags) != le32(&header[8..]) {
        return Err(broken("the CRC-32 of the stream flags does not match them"));
    }
    if flags[0] != 0 || flags[1] & 0xf0 != 0 {
        return Err(broken("the stream flags set a reserved bit"));
    }
    Ok(flags)
}

/// Reads block-header size, flags, optional sizes, one LZMA2 filter with dictionary size, zero padding, and CRC-32.
/// The block and its dictionary size.
fn header(bytes: &[u8]) -> Result<(Block, usize), Stop> {
    let size = (usize::from(*bytes.first().ok_or(Stop::Short)?) + 1) * 4;
    let header = bytes.get(..size).ok_or(Stop::Short)?;
    let (body, crc) = header.split_at(size - 4);
    if crc32(body) != le32(crc) {
        return Err(broken("the CRC-32 of a block header does not match it"));
    }
    let flags = body[1];
    if flags & 0x3c != 0 {
        return Err(broken("a block header sets a reserved flag"));
    }
    let mut at = 2;
    let mut size_field = |present: bool| match present {
        true => read_number(body, &mut at).map(Some),
        false => Some(None),
    };
    let (Some(compressed), Some(uncompressed)) = (size_field(flags & 0x40 != 0), size_field(flags & 0x80 != 0)) else {
        return Err(broken("a size of a block header does not read"));
    };
    let filter = read_number(body, &mut at);
    if flags & 0x03 != 0 || filter != Some(LZMA2) {
        return Err(broken("a block has a filter other than LZMA2"));
    }
    let properties = read_number(body, &mut at);
    let Some((1, &dictionary)) = properties.zip(body.get(at)) else {
        return Err(broken("the properties of LZMA2 are not one byte"));
    };
    if dictionary > 40 {
        return Err(broken("the dictionary size of LZMA2 is out of range"));
    }
    let dictionary = (2 | usize::from(dictionary & 1)) << (dictionary / 2 + 11);
    if dictionary > DICTIONARY {
        return Err(broken("the dictionary of a block is larger than the reader allows"));
    }
    if body[at + 1..].iter().any(|&byte| byte != 0) {
        return Err(broken("the padding of a block header is not zero"));
    }
    let block = Block {
        header: size as u64,
        compressed,
        uncompressed,
        taken: 0,
        given: 0,
    };
    Ok((block, dictionary))
}

/// The index of `blocks` blocks with the records `records`: the indicator, the count, the records, zero padding, and
/// the CRC-32.
fn index(records: &[u8], blocks: u64) -> Vec<u8> {
    let mut index = vec![0];
    number(&mut index, blocks);
    index.extend_from_slice(records);
    index.resize(index.len().next_multiple_of(4), 0);
    let crc = crc32(&index);
    index.extend_from_slice(&crc.to_le_bytes());
    index
}

/// Reads the stream footer: the CRC-32, the size of the index, the stream flags of the header, and the magic.
fn footer(bytes: &[u8], flags: [u8; 2], index: usize) -> Result<(), Stop> {
    let footer = bytes.get(..12).ok_or(Stop::Short)?;
    if crc32(&footer[4..10]) != le32(&footer[..4]) {
        return Err(broken("the CRC-32 of the stream footer does not match it"));
    }
    if footer[10..] != FOOTER {
        return Err(broken("the stream footer does not end with its magic"));
    }
    if footer[8..10] != flags {
        return Err(broken("the stream flags of the footer differ from those of the header"));
    }
    if (u64::from(le32(&footer[4..8])) + 1) * 4 != index as u64 {
        return Err(broken("the stream footer does not match the size of the index"));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
