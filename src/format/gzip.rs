//! A streaming reader of one gzip member (RFC 1952) and its deflate stream (RFC 1951). Inflates `.crate` and
//! toolchain archives.
//!
//! The reader takes bytes as they come, from a download, and gives the inflated bytes to a sink in order. It keeps the
//! last 32 KiB that it gave, the window of deflate. Input that ends inside a symbol waits for the next bytes. The
//! member ends with the CRC-32 and the length of its bytes, which the reader checks, as the `GzDecoder` of Cargo does.
//! Bytes after the member are left, as that decoder leaves them. A sink can stop the member, so the reader inflates at
//! most one give of 1 MiB past the decision of its caller.
//!
//! The package writer feeds tar bytes into one gzip member as each file becomes available.
//! [`compress`] uses the same deflate encoder for a complete slice.

mod deflate;

use std::{
    io::{self, Write},
    ops::ControlFlow,
};

use crate::digest::{Crc32, Sink};

/// The window of deflate: the farthest back that a copy reaches.
const WINDOW: usize = 32 << 10;

/// The inflated bytes that the reader holds before it gives them and keeps only the window.
const FLUSH: usize = 1 << 20;

/// The error of each read and finish of a member after its sink stopped it. The caller reports its own reason.
const STOPPED: Error = error("the sink stopped the stream");

/// The bits of the fast table of a Huffman code. A longer code takes the canonical walk.
const FAST: u32 = 11;

/// Why a member does not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The rule that the member breaks.
    pub rule: &'static str,
}

const fn error(rule: &'static str) -> Error {
    Error { rule }
}

/// The base length and the extra bits of each length symbol from 257 (RFC 1951, Section 3.2.5).
const LENGTHS: [(u16, u8); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];

/// The base distance and the extra bits of each distance symbol.
const DISTANCES: [(u16, u8); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

/// The order of the code length codes of a dynamic block.
const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// The entries of the fast table of a code of literals and lengths, or of distances.
const TABLE: usize = 1 << FAST;

/// The most symbols of a code: the literals and lengths of the fixed code.
const SYMBOLS: usize = 288;

/// A canonical Huffman code (RFC 1951, Section 3.2.2) of at most [`SYMBOLS`] symbols. A code that fits in the bits of
/// the fast table of `N` entries uses it. Other codes use counts per length and symbols in code order.
#[derive(Clone, Debug)]
struct Huffman<const N: usize> {
    /// For each index of the bits of the table, read least significant bit first: the symbol and the length of its
    /// code, or 0.
    fast: [u16; N],
    counts: [u16; 16],
    symbols: [u16; SYMBOLS],
}

/// The code of the literals and lengths, and the code of the distances, of a block.
type Codes = (Huffman<TABLE>, Huffman<TABLE>);

/// The fixed codes of RFC 1951, Section 3.2.6. The compiler makes them, so a code that breaks a rule stops the build.
/// 32 distance codes of 5 bits, as zlib builds them: the symbols 30 and 31 are reserved.
static FIXED: Codes = match (Huffman::new(&FIXED_LENGTHS), Huffman::new(&[5; 32])) {
    (Ok(literals), Ok(distances)) => (literals, distances),
    _ => panic!("the fixed codes break a rule of RFC 1951"),
};

impl<const N: usize> Huffman<N> {
    /// The code of `lengths`, one for each symbol (0 for a symbol with no code). A code with more codes than its
    /// lengths allow fails. A code with fewer is incomplete, which only a code of one symbol may be.
    const fn new(lengths: &[u8]) -> Result<Self, Error> {
        assert!(lengths.len() <= SYMBOLS && N.is_power_of_two());
        let counts = counts(lengths);
        // `offsets` places the symbols of each length in code order.
        let (mut left, mut used, mut offsets, mut length) = (1i32, 0u16, [0u16; 16], 1);
        while length < 16 {
            left = (left << 1) - counts[length] as i32;
            if left < 0 {
                return Err(error("a Huffman code has more codes than its lengths allow"));
            }
            used += counts[length];
            offsets[length] = offsets[length - 1] + counts[length - 1];
            length += 1;
        }
        if left > 0 && used > 1 {
            return Err(error("a Huffman code is incomplete"));
        }
        let codes = canonical(lengths);
        let (mut fast, mut symbols) = ([0u16; N], [0u16; SYMBOLS]);
        let mut symbol: u16 = 0;
        while (symbol as usize) < lengths.len() {
            let length = lengths[symbol as usize];
            if length != 0 {
                symbols[offsets[length as usize] as usize] = symbol;
                offsets[length as usize] += 1;
                // The fast table: each code that fits fills each entry whose low bits are its reversed code.
                let mut slot = codes[symbol as usize] as usize;
                while 1 << length <= N && slot < N {
                    fast[slot] = symbol << 4 | length as u16;
                    slot += 1 << length;
                }
            }
            symbol += 1;
        }
        Ok(Self { fast, counts, symbols })
    }
}

/// The number of codes of each length of `lengths`. The count of length 0 is 0.
const fn counts(lengths: &[u8]) -> [u16; 16] {
    let (mut counts, mut symbol) = ([0u16; 16], 0);
    while symbol < lengths.len() {
        counts[lengths[symbol] as usize] += 1;
        symbol += 1;
    }
    counts[0] = 0;
    counts
}

/// The canonical code of each symbol of `lengths` (RFC 1951, Section 3.2.2), with its bits reversed: deflate sends
/// a code first bit first. A symbol with no length has the code 0.
const fn canonical(lengths: &[u8]) -> [u16; SYMBOLS] {
    let counts = counts(lengths);
    let (mut next, mut length) = ([0u16; 16], 1);
    while length < 16 {
        next[length] = (next[length - 1] + counts[length - 1]) << 1;
        length += 1;
    }
    let (mut codes, mut symbol) = ([0u16; SYMBOLS], 0);
    while symbol < lengths.len() {
        let length = lengths[symbol] as usize;
        if length != 0 {
            codes[symbol] = next[length].reverse_bits() >> (16 - length);
            next[length] += 1;
        }
        symbol += 1;
    }
    codes
}

/// The code lengths of the fixed code of the literals and lengths (RFC 1951, Section 3.2.6).
const FIXED_LENGTHS: [u8; SYMBOLS] = {
    let (mut lengths, mut symbol) = ([8; SYMBOLS], 144);
    while symbol < 280 {
        lengths[symbol] = if symbol < 256 { 9 } else { 7 };
        symbol += 1;
    }
    lengths
};

/// Where the reader is in the member.
#[derive(Clone, Debug)]
enum State {
    Header,
    Block,
    /// A stored block, with its bytes left.
    Stored(usize),
    /// A block of Huffman codes: those that a dynamic block sends, or the fixed codes.
    Codes(Option<Box<Codes>>),
    /// The CRC-32 and the length of the member.
    Trailer,
    Done,
}

/// The input ended inside a part of the member, so the reader waits for more.
struct Short;

/// The reader of one gzip member.
#[derive(Clone, Debug)]
pub struct Reader {
    state: State,
    /// Whether the block in progress is the last one.
    last: bool,
    /// The bytes that came and that the reader did not take whole.
    input: Vec<u8>,
    /// The position of the next bit in `input`.
    bit: usize,
    /// The window, then the inflated bytes that the sink did not get.
    output: Vec<u8>,
    /// Where the bytes that the sink did not get start in `output`.
    given: usize,
    crc: Crc32,
    length: u32,
    failed: Option<Error>,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            state: State::Header,
            last: false,
            input: Vec::new(),
            bit: 0,
            output: Vec::new(),
            given: 0,
            crc: Crc32::default(),
            length: 0,
            failed: None,
        }
    }
}

/// The input of one step, read from a bit position. A read past the end is [`Short`].
struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// The next `count` bits, at most 32, least significant first, with no move.
    fn peek(&self, count: u32) -> Option<u32> {
        let byte = self.at / 8;
        let shift = self.at % 8;
        let mut word = [0u8; 8];
        let tail = self.bytes.get(byte..).unwrap_or_default();
        let have = tail.len().min(8);
        word[..have].copy_from_slice(&tail[..have]);
        let available = have * 8 - shift;
        if (count as usize) > available {
            return None;
        }
        let value = u64::from_le_bytes(word) >> shift;
        Some(u32::try_from(value & ((1u64 << count) - 1)).unwrap_or(0))
    }

    /// The bits that remain, at most 15, for the last code of the input.
    fn left(&self) -> u32 {
        u32::try_from((self.bytes.len() * 8).saturating_sub(self.at))
            .unwrap_or(u32::MAX)
            .min(15)
    }

    fn take(&mut self, count: u32) -> Result<u32, Short> {
        let value = self.peek(count).ok_or(Short)?;
        self.at += count as usize;
        Ok(value)
    }

    /// Moves to the next whole byte.
    fn align(&mut self) {
        self.at = self.at.div_ceil(8) * 8;
    }

    fn decode<const N: usize>(&mut self, code: &Huffman<N>) -> Result<Result<u16, Error>, Short> {
        let window = self.peek(15).or_else(|| self.peek(self.left())).ok_or(Short)?;
        let entry = code.fast[window as usize & (N - 1)];
        let length = u32::from(entry & 0xf);
        if length != 0 && self.peek(length).is_some() {
            self.at += length as usize;
            return Ok(Ok(entry >> 4));
        }
        // The canonical walk, one bit at a time (RFC 1951, Section 3.2.2).
        let (mut code_value, mut first, mut index) = (0i32, 0i32, 0i32);
        for length in 1..16 {
            code_value |= i32::try_from(self.take(1)?).unwrap_or(0);
            let count = i32::from(code.counts[length]);
            if code_value - first < count {
                let at = usize::try_from(index + code_value - first).unwrap_or(0);
                return Ok(code.symbols.get(at).copied().ok_or(error("a code names no symbol")));
            }
            index += count;
            first = (first + count) << 1;
            code_value <<= 1;
        }
        Ok(Err(error("a code names no symbol")))
    }
}

impl Reader {
    /// Reads `bytes` and gives each inflated byte to `sink`, in order. A sink returning `Break` stops the member and
    /// returns from the read immediately. Later reads and [`Reader::finish`] fail with "the sink stopped the stream".
    ///
    /// # Errors
    ///
    /// The [`Error`] of a broken rule. The reader then takes no more bytes.
    pub fn read(&mut self, bytes: &[u8], sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if matches!(self.state, State::Done) {
            return Ok(());
        }
        self.input.extend_from_slice(bytes);
        let ran = self.run(sink);
        let flow = match ran {
            Ok(ControlFlow::Break(())) => ControlFlow::Break(()),
            _ => self.give(sink),
        };
        let whole = self.bit / 8;
        self.input.drain(..whole);
        self.bit -= whole * 8;
        match (ran, flow) {
            (Err(error), _) => {
                self.failed = Some(error);
                Err(error)
            }
            (Ok(_), ControlFlow::Break(())) => {
                self.failed = Some(STOPPED);
                Ok(())
            }
            (Ok(_), ControlFlow::Continue(())) => Ok(()),
        }
    }

    /// Checks that the member ended, with its trailer.
    ///
    /// # Errors
    ///
    /// The input ended inside the member, or an earlier read failed.
    pub fn finish(&self) -> Result<(), Error> {
        match (self.failed, &self.state) {
            (Some(error), _) => Err(error),
            (None, State::Done) => Ok(()),
            (None, _) => Err(error("the input ends inside the member")),
        }
    }

    /// Gives the inflated bytes that the sink did not get, and keeps only the window. `Break` when the sink stops.
    fn give(&mut self, sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> ControlFlow<()> {
        let new = &self.output[self.given..];
        let mut flow = ControlFlow::Continue(());
        if !new.is_empty() {
            self.crc.update(new);
            self.length = self.length.wrapping_add(u32::try_from(new.len()).unwrap_or(0));
            flow = sink(new);
        }
        self.given = self.output.len();
        if self.output.len() > WINDOW + FLUSH / 2 {
            self.output.drain(..self.output.len() - WINDOW);
            self.given = self.output.len();
        }
        flow
    }

    /// Moves through the member as far as the input goes, or until the sink stops.
    fn run(&mut self, sink: &mut impl FnMut(&[u8]) -> ControlFlow<()>) -> Result<ControlFlow<()>, Error> {
        loop {
            let mut bits = Bits {
                bytes: &self.input,
                at: self.bit,
            };
            let after = if self.last { State::Trailer } else { State::Block };
            let step = match &mut self.state {
                State::Header => header(&mut bits).map(|done| done.map(|()| State::Block)),
                State::Block => block(&mut bits, &mut self.last),
                State::Stored(left) => {
                    let start = bits.at / 8;
                    let take = (*left).min(self.input.len() - start);
                    self.output.extend_from_slice(&self.input[start..start + take]);
                    *left -= take;
                    bits.at += take * 8;
                    match *left {
                        0 => Ok(Ok(after)),
                        _ => Err(Short),
                    }
                }
                State::Codes(codes) => {
                    let (literals, distances) = codes.as_deref().unwrap_or(&FIXED);
                    match symbols(&mut bits, literals, distances, &mut self.output, self.given) {
                        Ok(Ok(Symbols::End)) => Ok(Ok(after)),
                        Ok(Ok(Symbols::Full)) => {
                            self.bit = bits.at;
                            if self.give(sink).is_break() {
                                return Ok(ControlFlow::Break(()));
                            }
                            continue;
                        }
                        Ok(Err(error)) => Ok(Err(error)),
                        Err(Short) => Err(Short),
                    }
                }
                State::Trailer => {
                    trailer(&mut bits, self.crc.value(), self.length).map(|done| done.map(|()| State::Done))
                }
                State::Done => return Ok(ControlFlow::Continue(())),
            };
            match step {
                Ok(Ok(next)) => {
                    self.bit = bits.at;
                    self.state = next;
                    // The sink gets each byte before the trailer checks them, and before the output passes `FLUSH`.
                    if self.give(sink).is_break() {
                        return Ok(ControlFlow::Break(()));
                    }
                }
                Ok(Err(error)) => return Err(error),
                Err(Short) => {
                    // The symbols that ended before the input are kept.
                    self.bit = bits.at;
                    return Ok(ControlFlow::Continue(()));
                }
            }
        }
    }
}

/// Reads the ten-byte member header (RFC 1952, Section 2.3). Skips optional extra, name, comment, and header-CRC
/// fields.
fn header(bits: &mut Bits<'_>) -> Result<Result<(), Error>, Short> {
    let (bytes, start) = (bits.bytes, bits.at / 8);
    let byte = |at: usize| bytes.get(start + at).copied().ok_or(Short);
    byte(9)?;
    if byte(0)? != 0x1f || byte(1)? != 0x8b {
        return Ok(Err(error("the input is not gzip")));
    }
    if byte(2)? != 8 {
        return Ok(Err(error("the method of the member is not deflate")));
    }
    let flags = byte(3)?;
    if flags & 0xe0 != 0 {
        return Ok(Err(error("the header sets a reserved flag")));
    }
    let mut at = 10;
    if flags & 0x04 != 0 {
        at += 2 + (usize::from(byte(at)?) | usize::from(byte(at + 1)?) << 8);
    }
    for flag in [0x08, 0x10] {
        if flags & flag != 0 {
            while byte(at)? != 0 {
                at += 1;
            }
            at += 1;
        }
    }
    if flags & 0x02 != 0 {
        at += 2;
    }
    if start + at > bytes.len() {
        return Err(Short);
    }
    bits.at = (start + at) * 8;
    Ok(Ok(()))
}

/// Reads the header of a block (RFC 1951, Section 3.2.3), and its codes.
fn block(bits: &mut Bits<'_>, last: &mut bool) -> Result<Result<State, Error>, Short> {
    let start = bits.at;
    let result = (|| {
        let head = bits.take(3)?;
        *last = head & 1 == 1;
        Ok(match head >> 1 {
            0 => {
                bits.align();
                let length = bits.take(16)?;
                let complement = bits.take(16)?;
                if length != !complement & 0xffff {
                    return Ok(Err(error("the length of a stored block does not match its complement")));
                }
                Ok(State::Stored(length as usize))
            }
            1 => Ok(State::Codes(None)),
            2 => dynamic(bits)?.map(|codes| State::Codes(Some(Box::new(codes)))),
            _ => Err(error("a block has the reserved type")),
        })
    })();
    if result.is_err() {
        bits.at = start;
    }
    result
}

/// Reads the codes of a dynamic block (RFC 1951, Section 3.2.7).
fn dynamic(bits: &mut Bits<'_>) -> Result<Result<Codes, Error>, Short> {
    let literals = bits.take(5)? as usize + 257;
    let distances = bits.take(5)? as usize + 1;
    let codes = bits.take(4)? as usize + 4;
    if literals > 286 || distances > 30 {
        return Ok(Err(error("a dynamic block has too many codes")));
    }
    let mut lengths = [0u8; 19];
    for &symbol in &ORDER[..codes] {
        lengths[symbol] = u8::try_from(bits.take(3)?).unwrap_or(0);
    }
    // Each code of a code length has at most 7 bits, so a table of 128 entries holds each one.
    let code = match Huffman::<128>::new(&lengths) {
        Ok(code) => code,
        Err(error) => return Ok(Err(error)),
    };
    let mut all = [0u8; 286 + 30];
    let mut at = 0;
    while at < literals + distances {
        let symbol = match bits.decode(&code)? {
            Ok(symbol) => symbol,
            Err(error) => return Ok(Err(error)),
        };
        let (value, repeat) = match symbol {
            0..=15 => (u8::try_from(symbol).unwrap_or(0), 1),
            16 if at == 0 => return Ok(Err(error("a repeat has no length before it"))),
            16 => (all[at - 1], 3 + bits.take(2)? as usize),
            17 => (0, 3 + bits.take(3)? as usize),
            _ => (0, 11 + bits.take(7)? as usize),
        };
        if at + repeat > literals + distances {
            return Ok(Err(error("a repeat passes the last code length")));
        }
        all[at..at + repeat].fill(value);
        at += repeat;
    }
    if all[256] == 0 {
        return Ok(Err(error("the end of a block has no code")));
    }
    let literal = Huffman::new(&all[..literals]);
    let distance = Huffman::new(&all[literals..literals + distances]);
    Ok(match (literal, distance) {
        (Ok(literal), Ok(distance)) => Ok((literal, distance)),
        (Err(error), _) | (_, Err(error)) => Err(error),
    })
}

/// How far the symbols of a block went.
enum Symbols {
    /// The block ended.
    End,
    /// The output that the sink did not get reached [`FLUSH`], so the sink gets it before more.
    Full,
}

/// Reads the symbols of a block of codes into `output`, until its end or until `output` holds [`FLUSH`] bytes past
/// `given`. A symbol that the input ends inside is left whole for the next read.
fn symbols(
    bits: &mut Bits<'_>,
    literals: &Huffman<TABLE>,
    distances: &Huffman<TABLE>,
    output: &mut Vec<u8>,
    given: usize,
) -> Result<Result<Symbols, Error>, Short> {
    while output.len() - given < FLUSH {
        // The fast loop takes each symbol that it can. The careful step below takes one that it cannot: a code longer
        // than the fast table, or a symbol near the end of the input. Then the fast loop goes on.
        if let Some(outcome) = run(bits, literals, distances, output, given) {
            return Ok(outcome.map(|end| if end { Symbols::End } else { Symbols::Full }));
        }
        if output.len() - given >= FLUSH {
            break;
        }
        let start = bits.at;
        let step = (|| {
            let symbol = match bits.decode(literals)? {
                Ok(symbol) => symbol,
                Err(error) => return Ok(Err(error)),
            };
            match symbol {
                0..=255 => {
                    output.push(u8::try_from(symbol).unwrap_or(0));
                    Ok(Ok(false))
                }
                256 => Ok(Ok(true)),
                257..=285 => {
                    let (base, extra) = LENGTHS[usize::from(symbol - 257)];
                    let length = usize::from(base) + bits.take(u32::from(extra))? as usize;
                    let symbol = match bits.decode(distances)? {
                        Ok(symbol) if symbol < 30 => symbol,
                        Ok(_) => return Ok(Err(error("a distance symbol is reserved"))),
                        Err(error) => return Ok(Err(error)),
                    };
                    let (base, extra) = DISTANCES[usize::from(symbol)];
                    let distance = usize::from(base) + bits.take(u32::from(extra))? as usize;
                    if distance > output.len() {
                        return Ok(Err(error("a copy reaches before the first byte")));
                    }
                    copy(output, distance, length);
                    Ok(Ok(false))
                }
                _ => Ok(Err(error("a length symbol is reserved"))),
            }
        })();
        match step {
            Ok(Ok(true)) => return Ok(Ok(Symbols::End)),
            Ok(Ok(false)) => {}
            Ok(Err(error)) => return Ok(Err(error)),
            Err(Short) => {
                bits.at = start;
                return Err(Short);
            }
        }
    }
    Ok(Ok(Symbols::Full))
}

/// Appends `length` bytes from `distance` bytes back, which `output` holds. A copy that overlaps its source repeats
/// it, in chunks that double, so a run takes few calls.
fn copy(output: &mut Vec<u8>, distance: usize, length: usize) {
    let from = output.len() - distance;
    // A short copy moves whole chunks of a fixed size, which need no call, and then drops the bytes past its end.
    if distance >= 32 && length <= 32 {
        return chunk::<32>(output, from, length);
    }
    if distance >= 16 && length <= 16 {
        return chunk::<16>(output, from, length);
    }
    if distance >= 8 && length <= 8 {
        return chunk::<8>(output, from, length);
    }
    if distance == 1 {
        let byte = output[from];
        output.resize(output.len() + length, byte);
        return;
    }
    let (mut left, mut have) = (length, distance);
    while left > 0 {
        let count = left.min(have);
        output.extend_from_within(from..from + count);
        left -= count;
        have += count;
    }
}

/// Appends the `length` bytes at `from`, at most `N`, through a chunk of `N` bytes that `output` holds whole.
fn chunk<const N: usize>(output: &mut Vec<u8>, from: usize, length: usize) {
    let mut chunk = [0u8; N];
    chunk.copy_from_slice(&output[from..from + N]);
    let end = output.len() + length;
    output.extend_from_slice(&chunk);
    output.truncate(end);
}

/// The low `count` bits of `word`, at most 16.
fn low(word: u64, count: u32) -> usize {
    usize::try_from(word & ((1 << count) - 1)).unwrap_or(0)
}

/// The 8 bytes of `bytes` at `at`, when it holds them.
fn load(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(*bytes.get(at..)?.first_chunk()?))
}

/// Reads symbols through a bit buffer of 64 bits, as libdeflate does, while the input holds 8 more bytes. A refill
/// retains at least 56 bits. One symbol needs at most 48: 15 code bits, 5 extra bits, 15 distance-code bits, and 13
/// extra bits. No symbol in this loop exhausts the input. `Some(Ok(true))` at the end of the block and
/// `Some(Ok(false))` once `output` holds [`FLUSH`] bytes past `given`. `None` near the end of the input or at a code
/// longer than the fast table, where the careful loop goes on from `bits`.
fn run(
    bits: &mut Bits<'_>,
    literals: &Huffman<TABLE>,
    distances: &Huffman<TABLE>,
    output: &mut Vec<u8>,
    given: usize,
) -> Option<Result<bool, Error>> {
    let bytes = bits.bytes;
    let mut next = bits.at / 8;
    let (mut buffer, mut left) = (load(bytes, next)?, 56u32);
    next += 7;
    // The bits of the first byte before the position are taken already.
    let skip = u32::try_from(bits.at % 8).unwrap_or(0);
    buffer >>= skip;
    left -= skip;
    let mut outcome = None;
    while output.len() - given < FLUSH {
        if left < 48 {
            let Some(word) = load(bytes, next) else {
                break;
            };
            buffer |= word << left;
            next += usize::try_from((63 - left) / 8).unwrap_or(0);
            left |= 56;
        }
        let entry = literals.fast[low(buffer, FAST)];
        let code = u32::from(entry & 0xf);
        if code == 0 {
            break;
        }
        let symbol = entry >> 4;
        if symbol < 256 {
            output.push(u8::try_from(symbol).unwrap_or(0));
            buffer >>= code;
            left -= code;
            continue;
        }
        if symbol == 256 {
            left -= code;
            outcome = Some(Ok(true));
            break;
        }
        let Some(&(base, extra)) = LENGTHS.get(usize::from(symbol - 257)) else {
            outcome = Some(Err(error("a length symbol is reserved")));
            break;
        };
        let mut word = buffer >> code;
        let count = usize::from(base) + low(word, u32::from(extra));
        word >>= extra;
        let entry = distances.fast[low(word, FAST)];
        let distance_code = u32::from(entry & 0xf);
        if distance_code == 0 {
            break;
        }
        let Some(&(base, far)) = DISTANCES.get(usize::from(entry >> 4)) else {
            outcome = Some(Err(error("a distance symbol is reserved")));
            break;
        };
        word >>= distance_code;
        let distance = usize::from(base) + low(word, u32::from(far));
        if distance > output.len() {
            outcome = Some(Err(error("a copy reaches before the first byte")));
            break;
        }
        copy(output, distance, count);
        let used = code + u32::from(extra) + distance_code + u32::from(far);
        buffer >>= used;
        left -= used;
    }
    // The buffer holds the `left` bits before byte `next`: the position of the next bit that no symbol took.
    bits.at = next * 8 - usize::try_from(left).unwrap_or(0);
    if outcome.is_none() && output.len() - given >= FLUSH {
        outcome = Some(Ok(false));
    }
    outcome
}

/// Reads the trailer of the member: the CRC-32 and the length modulo 2^32 of its inflated bytes.
fn trailer(bits: &mut Bits<'_>, crc: u32, length: u32) -> Result<Result<(), Error>, Short> {
    bits.align();
    let start = bits.at / 8;
    let bytes = bits.bytes.get(start..start + 8).ok_or(Short)?;
    let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    bits.at += 64;
    if word(0) != crc {
        return Ok(Err(error("the CRC-32 of the member does not match its bytes")));
    }
    if word(4) != length {
        return Ok(Err(error("the length of the member does not match its bytes")));
    }
    Ok(Ok(()))
}

/// One gzip member of `bytes`: a header with no name, time 0, the flag of the best
/// compression, and an unknown system. Then our deflate stream, the CRC-32, and the length. The same bytes always give
/// the same member.
#[must_use]
pub fn compress(bytes: &[u8]) -> Vec<u8> {
    let mut writer = Writer::new(Vec::new());
    writer.put(bytes);
    writer.finish().expect("a vector accepts the gzip trailer").0
}

/// A gzip member with bounded input history and bounded compressed output.
pub(crate) struct Writer<W> {
    // The first I/O error ends all writes and returns to the caller at finish.
    out: io::Result<W>,
    encoder: deflate::Encoder,
    crc: Crc32,
    length: u64,
}

impl<W: Write> Writer<W> {
    pub(crate) fn new(out: W) -> Self {
        Self {
            out: Ok(out),
            encoder: deflate::Encoder::new(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 2, 0xff]),
            crc: Crc32::default(),
            length: 0,
        }
    }

    /// Writes the last block and the RFC 1952 trailer. Returns the sink and the uncompressed length.
    pub(crate) fn finish(self) -> io::Result<(W, u64)> {
        let mut out = self.out?;
        let mut last = self.encoder.finish();
        last.extend_from_slice(&self.crc.value().to_le_bytes());
        last.extend_from_slice(&self.length.to_le_bytes()[..4]);
        out.write_all(&last)?;
        out.flush()?;
        Ok((out, self.length))
    }
}

impl<W: Write> Sink for Writer<W> {
    fn put(&mut self, bytes: &[u8]) {
        let Ok(out) = &mut self.out else { return };
        // Draining complete bytes keeps both partial bits and the match history across input boundaries.
        for chunk in bytes.chunks(64 << 10) {
            self.encoder.compress(chunk);
            if let Err(error) = self.encoder.drain(out) {
                self.out = Err(error);
                return;
            }
        }
        self.crc.update(bytes);
        self.length += bytes.len() as u64;
    }
}

#[cfg(test)]
mod tests;
