//! Our deflate encoder (RFC 1951), for the archive of a package. LZ77 over the window of 32 KiB, through
//! hash chains of 3 bytes, with lazy matching and the parameters of zlib at level 9. A block holds at most 16,383
//! symbols. It takes the shortest of the stored, the fixed, and the dynamic codes, with ties in that order. The encoder
//! is no copy of zlib: its stream is valid, and the same bytes always give the same stream.
//!
//! rscodec also has an encoder, but an upgrade of it can change its bytes. With this one, each release of `sr` gives a
//! package the same archive and the same checksum, until the archive format changes.

use std::{cmp::Reverse, collections::BinaryHeap};

/// The window of deflate: the farthest back that a copy reaches.
const WINDOW: usize = 32 << 10;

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

/// The symbols of the fixed code of the literals and lengths.
const LITERALS: usize = 288;

/// The code lengths of that code (RFC 1951, Section 3.2.6).
const FIXED_LENGTHS: [u8; LITERALS] = {
    let (mut lengths, mut symbol) = ([8; LITERALS], 144);
    while symbol < 280 {
        lengths[symbol] = if symbol < 256 { 9 } else { 7 };
        symbol += 1;
    }
    lengths
};

/// The most symbols of a block, as zlib holds with its default memory level.
const SYMBOLS: usize = 16_383;

/// The shortest and the longest match (RFC 1951).
const SHORTEST: usize = 3;
const LONGEST: usize = 258;

/// The farthest match: one byte less than the window. The archive bytes of `sr package` depend on it.
const FARTHEST: usize = WINDOW - 1;

/// The search, with the parameters of zlib at level 9. A walk of a chain takes at most `CHAIN` candidates, and a
/// quarter of them after a match of `GOOD` bytes. A match of `NICE` bytes ends the walk. A match of 3 bytes farther
/// than `NEAR` needs fewer estimated bits than its literals. Lazy matching tries the next position after
/// each match shorter than 258 bytes, as zlib does with a lazy limit of 258.
const CHAIN: usize = 4096;
const GOOD: usize = 32;
const NICE: usize = 258;
const NEAR: usize = 4096;

/// The bits of the hash of 3 bytes.
const HASH: u32 = 15;

/// The longest code of the literals and lengths, and of the distances (RFC 1951).
const LONGEST_CODE: u8 = 15;

/// The longest code of the code lengths.
const LONGEST_RUN_CODE: u8 = 7;

/// The extra bits of each symbol of the code of the code lengths: 2 for 16, 3 for 17, and 7 for 18.
const RUN_BITS: [u32; 19] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 3, 7];

/// The low 16 bits index the hash chain. Sliding this many bytes preserves every link index.
const SLIDE: usize = 1 << 16;

/// The live input limit. Each allocation requests at most one history, one new span, and 258 bytes of lookahead.
const BUFFER: usize = 2 * SLIDE + LONGEST;

/// The state of one deflate stream. Input boundaries never end a block or shorten a match.
pub(super) struct Encoder {
    stream: Stream,
    chains: Chains,
    block: Block,
    input: Vec<u8>,
    at: usize,
    /// The match at the preceding position, and whether that position waits for a symbol.
    held: (usize, usize),
    waits: bool,
}

impl Encoder {
    pub(super) fn new(header: &[u8]) -> Self {
        Self {
            stream: Stream {
                bytes: header.to_vec(),
                word: 0,
                count: 0,
            },
            chains: Chains {
                origin: 0,
                head: Box::new([0; 1 << HASH]),
                before: Box::new([0; 1 << 16]),
            },
            block: Block {
                symbols: Vec::with_capacity(SYMBOLS),
                size: 0,
                previous: None,
            },
            input: Vec::new(),
            at: 0,
            held: (0, 0),
            waits: false,
        }
    }

    /// Feeds at most one buffer at a time. Each slide keeps the complete match history.
    pub(super) fn compress(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let (next, rest) = bytes.split_at(bytes.len().min(BUFFER - self.input.len()));
            let size = self.input.len() + next.len();
            if size > self.input.capacity() {
                self.input
                    .reserve_exact(size.next_power_of_two().min(BUFFER) - self.input.len());
            }
            self.input.extend_from_slice(next);
            bytes = rest;
            if self.input.len() == BUFFER {
                self.encode(BUFFER - LONGEST);
                self.input.copy_within(SLIDE.., 0);
                self.input.truncate(BUFFER - SLIDE);
                self.at -= SLIDE;
                self.chains.origin += SLIDE as u64;
            }
        }
    }

    /// Processes each position before `stop`. The final call includes the lookahead.
    fn encode(&mut self, stop: usize) {
        let bytes = &self.input;
        while self.at < stop {
            let at = self.at;
            let mut found = match bytes.len() - at >= SHORTEST {
                true => {
                    let link = self.chains.insert(bytes, at);
                    self.chains.longest(bytes, at, link, self.held.0.max(SHORTEST - 1))
                }
                false => (0, 0),
            };
            if found.0 == SHORTEST && found.1 > NEAR && !self.block.saves(&bytes[at..at + SHORTEST], found.1) {
                found = (0, 0);
            }
            if self.held.0 >= SHORTEST && found.0 <= self.held.0 {
                // The match before is the longer one. Each position inside it joins the chains.
                let end = at - 1 + self.held.0;
                for inside in at + 1..end.min(bytes.len() - (SHORTEST - 1)) {
                    self.chains.insert(bytes, inside);
                }
                self.block.push(Symbol::copy(self.held), end, bytes, &mut self.stream);
                (self.held, self.waits, self.at) = ((0, 0), false, end);
                continue;
            }
            if self.waits {
                self.block
                    .push(Symbol::literal(bytes[at - 1]), at, bytes, &mut self.stream);
            }
            (self.held, self.waits, self.at) = (found, true, at + 1);
        }
    }

    /// Releases complete bytes. The partial byte and the match history stay in the encoder.
    pub(super) fn drain(&mut self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        out.write_all(&self.stream.bytes)?;
        self.stream.bytes.clear();
        Ok(())
    }

    pub(super) fn finish(mut self) -> Vec<u8> {
        self.encode(self.input.len());
        if self.waits {
            self.block.push(
                Symbol::literal(self.input[self.at - 1]),
                self.at,
                &self.input,
                &mut self.stream,
            );
        }
        self.block.write(&self.input, self.at, &mut self.stream, true);
        self.stream.align();
        self.stream.bytes
    }
}

/// A deflate stream: its whole bytes, then the bits that wait for a whole byte, and their count. Each field goes least
/// significant bit first.
struct Stream {
    bytes: Vec<u8>,
    word: u64,
    count: u32,
}

impl Stream {
    /// Writes the `count` low bits of `value`.
    fn put(&mut self, value: u32, count: u32) {
        self.word |= u64::from(value) << self.count;
        self.count += count;
        while self.count >= 8 {
            self.bytes.push(self.word.to_le_bytes()[0]);
            self.word >>= 8;
            self.count -= 8;
        }
    }

    /// Pads the stream to a whole byte with zero bits.
    fn align(&mut self) {
        self.put(0, (8 - self.count) % 8);
    }
}

/// One symbol of a block: a literal byte (`distance` 0, and the byte in `length`), or a copy of `length` bytes from
/// `distance` bytes back.
#[derive(Clone, Copy)]
struct Symbol {
    length: u16,
    distance: u16,
}

impl Symbol {
    fn literal(byte: u8) -> Self {
        Self {
            length: u16::from(byte),
            distance: 0,
        }
    }

    fn copy((length, distance): (usize, usize)) -> Self {
        Self {
            length: u16::try_from(length).unwrap_or(0),
            distance: u16::try_from(distance).unwrap_or(0),
        }
    }
}

/// The hash chains of each three bytes. Each head holds the last position plus one, so zero means none.
/// Each link holds the low 16 bits of the previous position with the same hash.
/// A walk stops at the first link beyond the window. Each link that it reads is less than two windows back.
/// A position with no previous position in the window links one window back.
struct Chains {
    /// The absolute position of the first buffered byte, a multiple of `SLIDE`.
    origin: u64,
    head: Box<[u32; 1 << HASH]>,
    before: Box<[u16; 1 << 16]>,
}

/// The low 16 bits of a position.
fn low(position: usize) -> u16 {
    u16::try_from(position % (1 << 16)).unwrap_or(0)
}

impl Chains {
    /// Adds position `at` of `bytes`, which has 3 bytes from it, and gives its link.
    fn insert(&mut self, bytes: &[u8], at: usize) -> u16 {
        let hash = hash(bytes, at);
        let last = self.head[hash] as usize;
        let position = self.origin + at as u64;
        let link = match last > 0 && position + 1 - last as u64 <= FARTHEST as u64 {
            true => low(last - 1),
            false => low(at.wrapping_sub(WINDOW)),
        };
        self.before[usize::from(low(at))] = link;
        self.head[hash] = u32::try_from(position + 1).unwrap_or(0);
        link
    }

    /// The longest match `(length, distance)` at `at`, from the chain of the link `link`. `(0, 0)` when no match is
    /// longer than `longer`.
    fn longest(&self, bytes: &[u8], at: usize, link: u16, longer: usize) -> (usize, usize) {
        let most = (bytes.len() - at).min(LONGEST);
        let mut chain = if longer >= GOOD { CHAIN / 4 } else { CHAIN };
        let mut best = (longer, 0);
        // Check the last byte of the best match and the next byte before counting equal bytes.
        let pair = |end: usize| u16::from_le_bytes(bytes[end - 1..=end].try_into().unwrap_or_default());
        // Each link that the walk loads is the index of its next load, with no step between them.
        let mut link = usize::from(link);
        let mut distance = at.wrapping_sub(link) % (1 << 16);
        if distance > FARTHEST || distance > at || longer >= most {
            return (0, 0);
        }
        let mut earliest = self.origin + (at - distance) as u64;
        if longer >= SHORTEST {
            for inside in 1..=longer - (SHORTEST - 1) {
                let head = self.head[hash(bytes, at + inside)] as usize;
                if head == 0 {
                    return (0, 0);
                }
                let point = head - 1;
                if (point as u64) < earliest {
                    earliest = point as u64;
                    link = usize::from(low(point));
                    distance = usize::try_from(self.origin + (at + inside) as u64 - earliest).unwrap_or(usize::MAX);
                }
            }
        }
        loop {
            if distance > FARTHEST || distance > at || chain == 0 || best.0 >= NICE.min(most) {
                break;
            }
            let from = at - distance;
            if pair(from + best.0) == pair(at + best.0) {
                let length = common(bytes, from, at, most);
                if length > best.0 {
                    best = (length, distance);
                    if length >= NICE.min(most) {
                        break;
                    }
                    // Any longer match shares each three-byte substring of this match.
                    if length > SHORTEST && from + length < at {
                        let mut next = (distance, link);
                        for inside in 0..=length - SHORTEST {
                            let point = usize::from(low(from + inside));
                            let previous = usize::from(self.before[point]);
                            let step = point.wrapping_sub(previous) % (1 << 16);
                            let farther = distance + step;
                            if step == 0 || farther > FARTHEST || farther > at {
                                chain = 0;
                                break;
                            }
                            if farther > next.0 {
                                next = (farther, previous);
                            }
                        }
                        if chain == 0 {
                            break;
                        }
                        (distance, link) = next;
                        chain -= 1;
                        continue;
                    }
                }
            }
            let previous = usize::from(self.before[link]);
            let step = link.wrapping_sub(previous) % (1 << 16);
            if step == 0 {
                break;
            }
            distance += step;
            link = previous;
            chain -= 1;
        }
        match best.1 {
            0 => (0, 0),
            _ => best,
        }
    }
}

/// The chain index of three bytes at `at`.
fn hash(bytes: &[u8], at: usize) -> usize {
    let key = u32::from(bytes[at]) << 16 | u32::from(bytes[at + 1]) << 8 | u32::from(bytes[at + 2]);
    (key.wrapping_mul(0x9e37_79b1) >> (32 - HASH)) as usize
}

/// One little-endian word of eight bytes, starting at `start`.
fn word(bytes: &[u8], start: usize) -> u64 {
    u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap_or_default())
}

/// The count of equal bytes at `from` and at `at`, at most `most`, eight bytes at a time.
fn common(bytes: &[u8], from: usize, at: usize, most: usize) -> usize {
    let mut length = 0;
    while length + 8 <= most {
        let differ = word(bytes, from + length) ^ word(bytes, at + length);
        if differ != 0 {
            return length + (differ.trailing_zeros() / 8) as usize;
        }
        length += 8;
    }
    while length < most && bytes[from + length] == bytes[at + length] {
        length += 1;
    }
    length
}

/// The symbols of the block in progress and the number of bytes that they cover.
struct Block {
    symbols: Vec<Symbol>,
    size: usize,
    /// The preceding block's dynamic code lengths predict distant-match costs.
    previous: Option<(Vec<u8>, Vec<u8>)>,
}

impl Block {
    /// Whether the preceding block predicts fewer bits for the three-byte match than for its literals.
    fn saves(&self, bytes: &[u8], distance: usize) -> bool {
        let Some((literal_lengths, distance_lengths)) = &self.previous else {
            return false;
        };
        let bits = |table: &[u8], symbol: usize| {
            u32::from(
                table
                    .get(symbol)
                    .copied()
                    .filter(|&bits| bits > 0)
                    .unwrap_or(LONGEST_CODE),
            )
        };
        let literals: u32 = bytes.iter().map(|&byte| bits(literal_lengths, usize::from(byte))).sum();
        let distance = index(&DISTANCES, u16::try_from(distance).unwrap_or(u16::MAX));
        literals > bits(literal_lengths, 257) + bits(distance_lengths, distance) + u32::from(DISTANCES[distance].1) + 4
    }

    /// Adds `symbol`, which ends before byte `end`. A full block goes out.
    fn push(&mut self, symbol: Symbol, end: usize, bytes: &[u8], stream: &mut Stream) {
        self.size += if symbol.distance == 0 {
            1
        } else {
            usize::from(symbol.length)
        };
        self.symbols.push(symbol);
        if self.symbols.len() == SYMBOLS {
            self.write(bytes, end, stream, false);
        }
    }

    /// Writes the block of the bytes from its start to `end`, with the code of fewest bits: stored, fixed, or dynamic,
    /// with ties in that order. `last` marks the last block of the stream.
    fn write(&mut self, bytes: &[u8], end: usize, stream: &mut Stream, last: bool) {
        let (mut literals, mut distances, mut extra) = ([0u32; 286], [0u32; 30], 0u64);
        for symbol in &self.symbols {
            if symbol.distance == 0 {
                literals[usize::from(symbol.length)] += 1;
                continue;
            }
            let (length, distance) = (index(&LENGTHS, symbol.length), index(&DISTANCES, symbol.distance));
            literals[257 + length] += 1;
            distances[distance] += 1;
            extra += u64::from(LENGTHS[length].1 + DISTANCES[distance].1);
        }
        literals[256] = 1;
        // Each stored block of at most 65,535 bytes takes 3 bits, the pad to a byte, its length and the complement, and
        // its bytes. The first pads from the bits that wait, and each later one pads 5 bits.
        let parts = self.size.div_ceil(0xffff).max(1);
        let pad = u64::from((8 - (stream.count + 3) % 8) % 8);
        let stored = 35 * parts as u64 + pad + 5 * (parts as u64 - 1) + 8 * self.size as u64;
        let fixed_bits = 3 + cost(&FIXED_LENGTHS, &literals) + cost(&[5; 30], &distances) + extra;
        let dynamic = Dynamic::new(&literals, &distances);
        let dynamic_bits = 3 + dynamic.bits() + extra;
        if stored <= fixed_bits && stored <= dynamic_bits {
            // A fixed symbol needs at most 31 bits. At 16,383 symbols even fixed coding beats 65,536 raw bytes.
            // A stored block thus fits in the history that each slide keeps.
            let raw = &bytes[end - self.size..end];
            for part in 0..parts {
                let chunk = &raw[part * 0xffff..raw.len().min((part + 1) * 0xffff)];
                stream.put(u32::from(last && part + 1 == parts), 3);
                stream.align();
                let length = u16::try_from(chunk.len()).unwrap_or(0);
                stream.bytes.extend_from_slice(&length.to_le_bytes());
                stream.bytes.extend_from_slice(&(!length).to_le_bytes());
                stream.bytes.extend_from_slice(chunk);
            }
        } else if fixed_bits <= dynamic_bits {
            stream.put(u32::from(last) | 1 << 1, 3);
            self.put_symbols(stream, &FIXED_LENGTHS, &[5; 30]);
        } else {
            stream.put(u32::from(last) | 2 << 1, 3);
            dynamic.put_header(stream);
            self.put_symbols(stream, &dynamic.literals, &dynamic.distances);
        }
        self.symbols.clear();
        self.size = 0;
        self.previous = Some((dynamic.literals, dynamic.distances));
    }

    /// Writes each symbol of the block, then the end of the block, with the code lengths `literals` and `distances`.
    fn put_symbols(&self, stream: &mut Stream, literals: &[u8], distances: &[u8]) {
        let (literal_codes, distance_codes) = (canonical(literals), canonical(distances));
        let literal = |stream: &mut Stream, symbol: usize| {
            stream.put(u32::from(literal_codes[symbol]), u32::from(literals[symbol]));
        };
        for symbol in &self.symbols {
            if symbol.distance == 0 {
                literal(stream, usize::from(symbol.length));
                continue;
            }
            let (length, distance) = (index(&LENGTHS, symbol.length), index(&DISTANCES, symbol.distance));
            let ((length_base, length_bits), (distance_base, distance_bits)) = (LENGTHS[length], DISTANCES[distance]);
            literal(stream, 257 + length);
            stream.put(u32::from(symbol.length - length_base), u32::from(length_bits));
            stream.put(u32::from(distance_codes[distance]), u32::from(distances[distance]));
            stream.put(u32::from(symbol.distance - distance_base), u32::from(distance_bits));
        }
        literal(stream, 256);
    }
}

/// The index of the entry of `table`, bases in order, whose range holds `value`.
fn index(table: &[(u16, u8)], value: u16) -> usize {
    table.partition_point(|&(base, _)| base <= value) - 1
}

/// The bits of `counts` symbols with the code lengths `lengths`.
fn cost(lengths: &[u8], counts: &[u32]) -> u64 {
    (lengths.iter().zip(counts))
        .map(|(&length, &count)| u64::from(length) * u64::from(count))
        .sum()
}

/// The codes of a dynamic block: the code lengths of the literals and lengths and of the distances, each run of them
/// as a symbol of the code of the code lengths with its extra bits, and the lengths of that code.
struct Dynamic {
    literals: Vec<u8>,
    distances: Vec<u8>,
    runs: Vec<(u8, u8)>,
    run_code: Vec<u8>,
    /// The bits of the symbols, with no extra bits.
    data: u64,
}

impl Dynamic {
    fn new(literals: &[u32; 286], distances: &[u32; 30]) -> Self {
        let (mut literal_lengths, mut distance_lengths) = (
            code_lengths(literals, LONGEST_CODE),
            code_lengths(distances, LONGEST_CODE),
        );
        let data = cost(&literal_lengths, literals) + cost(&distance_lengths, distances);
        // The header names at least 257 literal and length codes, and 1 distance code.
        let used = |lengths: &[u8], least: usize| {
            (lengths.iter().rposition(|&length| length > 0)).map_or(least, |at| (at + 1).max(least))
        };
        literal_lengths.truncate(used(&literal_lengths, 257));
        distance_lengths.truncate(used(&distance_lengths, 1));
        let runs = runs(&[&literal_lengths[..], &distance_lengths[..]].concat());
        let mut counts = [0u32; 19];
        for &(symbol, _) in &runs {
            counts[usize::from(symbol)] += 1;
        }
        Self {
            literals: literal_lengths,
            distances: distance_lengths,
            runs,
            run_code: code_lengths(&counts, LONGEST_RUN_CODE),
            data,
        }
    }

    /// The count of the lengths of the code of the code lengths that the header writes, in [`ORDER`], at least 4.
    fn written(&self) -> usize {
        (ORDER.iter().rposition(|&symbol| self.run_code[symbol] > 0)).map_or(4, |at| (at + 1).max(4))
    }

    /// The bits of the header after its 3 bits, and of the symbols, with no extra bits of the copies.
    fn bits(&self) -> u64 {
        let runs: u64 = (self.runs.iter())
            .map(|&(symbol, _)| {
                u64::from(u32::from(self.run_code[usize::from(symbol)]) + RUN_BITS[usize::from(symbol)])
            })
            .sum();
        5 + 5 + 4 + 3 * self.written() as u64 + runs + self.data
    }

    /// Writes the header after its 3 bits: the counts of the codes, the code of the code lengths, and each run.
    fn put_header(&self, stream: &mut Stream) {
        let count = |count: usize, least: usize| u32::try_from(count - least).unwrap_or(0);
        stream.put(count(self.literals.len(), 257), 5);
        stream.put(count(self.distances.len(), 1), 5);
        let written = self.written();
        stream.put(count(written, 4), 4);
        for &symbol in &ORDER[..written] {
            stream.put(u32::from(self.run_code[symbol]), 3);
        }
        let codes = canonical(&self.run_code);
        for &(symbol, extra) in &self.runs {
            let symbol = usize::from(symbol);
            stream.put(u32::from(codes[symbol]), u32::from(self.run_code[symbol]));
            stream.put(u32::from(extra), RUN_BITS[symbol]);
        }
    }
}

/// The code lengths `lengths` as symbols of the code of the code lengths, each with its extra bits: a length, 16 for 3
/// to 6 more of the length before, 17 for 3 to 10 zeros, and 18 for 11 to 138 zeros (RFC 1951, Section 3.2.7).
fn runs(lengths: &[u8]) -> Vec<(u8, u8)> {
    let mut runs = Vec::new();
    let mut at = 0;
    while at < lengths.len() {
        let length = lengths[at];
        let count = lengths[at..].iter().take_while(|&&next| next == length).count();
        let mut left = count;
        if length == 0 {
            while left >= 11 {
                let run = left.min(138);
                runs.push((18, u8::try_from(run - 11).unwrap_or(0)));
                left -= run;
            }
            if left >= 3 {
                runs.push((17, u8::try_from(left - 3).unwrap_or(0)));
                left = 0;
            }
        } else {
            runs.push((length, 0));
            left -= 1;
            while left >= 3 {
                let run = left.min(6);
                runs.push((16, u8::try_from(run - 3).unwrap_or(0)));
                left -= run;
            }
        }
        runs.extend(std::iter::repeat_n((length, 0), left));
        at += count;
    }
    runs
}

/// The length of the Huffman code of each symbol of `counts`, at most `longest` bits. Each code has at least two
/// symbols, as zlib gives each code, so no reader meets a code of one symbol. The order of count and symbol decides
/// each tie, so the same counts always give the same lengths.
fn code_lengths(counts: &[u32], longest: u8) -> Vec<u8> {
    // The symbols with a count, rarest first, and two at least.
    let mut used: Vec<(u32, usize)> = (counts.iter().enumerate())
        .filter(|&(_, &count)| count > 0)
        .map(|(symbol, &count)| (count, symbol))
        .collect();
    for symbol in 0..2 {
        if used.len() < 2 && !used.iter().any(|&(_, known)| known == symbol) {
            used.push((0, symbol));
        }
    }
    used.sort_unstable();
    // The depth of each leaf of a Huffman tree. A node below `leaves` is a leaf, and each later node joins two.
    let leaves = used.len();
    let mut parents = vec![0usize; 2 * leaves - 1];
    let mut heap: BinaryHeap<Reverse<(u64, usize)>> = (used.iter().enumerate())
        .map(|(node, &(count, _))| Reverse((u64::from(count), node)))
        .collect();
    let mut node = leaves;
    while let (Some(Reverse(first)), Some(Reverse(second))) = (heap.pop(), heap.pop()) {
        parents[first.1] = node;
        parents[second.1] = node;
        heap.push(Reverse((first.0 + second.0, node)));
        node += 1;
    }
    let mut depths = vec![0u8; 2 * leaves - 1];
    for node in (0..2 * leaves - 2).rev() {
        depths[node] = depths[parents[node]] + 1;
    }
    // The count of the codes of each length, with each code past `longest` moved to it. Then each step splits the
    // longest code shorter than `longest` into two codes one bit longer, and takes one code of `longest` away, until
    // the code is complete again (Kraft).
    let limit = usize::from(longest);
    let mut sizes = [0u32; 16];
    for &depth in &depths[..leaves] {
        sizes[usize::from(depth.min(longest))] += 1;
    }
    let mut total: u32 = (1..=limit).map(|size| sizes[size] << (limit - size)).sum();
    while total > 1 << limit {
        sizes[limit] -= 1;
        if let Some(size) = (1..limit).rev().find(|&size| sizes[size] > 0) {
            sizes[size] -= 1;
            sizes[size + 1] += 2;
        }
        total -= 1;
    }
    // The rarest symbols take the longest codes.
    let mut lengths = vec![0u8; counts.len()];
    let mut symbols = used.iter();
    for size in (1..=limit).rev() {
        for &(_, symbol) in symbols.by_ref().take(sizes[size] as usize) {
            lengths[symbol] = u8::try_from(size).unwrap_or(0);
        }
    }
    lengths
}

/// The canonical code of each symbol of `lengths` (RFC 1951, Section 3.2.2), with its bits reversed: deflate sends
/// a code first bit first. A symbol with no length has the code 0.
fn canonical(lengths: &[u8]) -> [u16; LITERALS] {
    let mut counts = [0; 16];
    for &length in lengths {
        counts[usize::from(length)] += 1;
    }
    counts[0] = 0;
    // The next code of each length.
    let mut next = [0u16; 16];
    for length in 1..16 {
        next[length] = (next[length - 1] + counts[length - 1]) << 1;
    }
    let mut codes = [0; LITERALS];
    for (code, &length) in codes.iter_mut().zip(lengths) {
        if length != 0 {
            let next = &mut next[usize::from(length)];
            *code = next.reverse_bits() >> (16 - length);
            *next += 1;
        }
    }
    codes
}
