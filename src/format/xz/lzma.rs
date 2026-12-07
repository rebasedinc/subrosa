//! LZMA2 block data: stored-byte or LZMA-symbol chunks decoded into the block's dictionary window. The decoder
//! follows the LZMA SDK and liblzma, and checks the rules of liblzma.

use super::{Error, Stop, error};

/// The states of the model: what the last symbols were. The first [`LITERAL_STATES`] follow a literal.
const STATES: usize = 12;

/// The count of the states that follow a literal. The others follow a match.
const LITERAL_STATES: usize = 7;

/// The state after a literal, for each state.
const AFTER_LITERAL: [u8; STATES] = [0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 4, 5];

/// A probability of one, in 11 bits. Each probability starts at half.
const ONE: u16 = 1 << 11;

/// The range coder takes the next byte of input when its range falls below this.
const TOP: u32 = 1 << 24;

/// The shortest match.
const SHORTEST: usize = 2;

/// The first size of the window. It doubles toward the dictionary size of the block.
const FIRST: usize = 1 << 16;

/// The probabilities of a length: two choices, then a tree of 3 bits for each position state, or a tree of 8 bits.
#[derive(Clone, Debug)]
struct Length {
    choice: [u16; 2],
    low: [[u16; 8]; 16],
    middle: [[u16; 8]; 16],
    high: [u16; 256],
}

/// The probabilities of the model. LZMA2 allows at most 4 literal context and position bits, so 16 literal coders.
#[derive(Clone, Debug)]
struct Model {
    literal: [[u16; 0x300]; 16],
    is_match: [[u16; 16]; STATES],
    is_rep: [u16; STATES],
    is_rep0: [u16; STATES],
    is_rep1: [u16; STATES],
    is_rep2: [u16; STATES],
    is_rep0_long: [[u16; 16]; STATES],
    slot: [[u16; 64]; 4],
    /// The reverse trees of the distance slots from 4 to 13, indexed from the base of each distance less its slot.
    special: [u16; 115],
    align: [u16; 16],
    length: Length,
    rep_length: Length,
}

impl Model {
    /// The model with each probability at half.
    fn new() -> Self {
        const HALF: u16 = ONE / 2;
        let length = Length {
            choice: [HALF; 2],
            low: [[HALF; 8]; 16],
            middle: [[HALF; 8]; 16],
            high: [HALF; 256],
        };
        Self {
            literal: [[HALF; 0x300]; 16],
            is_match: [[HALF; 16]; STATES],
            is_rep: [HALF; STATES],
            is_rep0: [HALF; STATES],
            is_rep1: [HALF; STATES],
            is_rep2: [HALF; STATES],
            is_rep0_long: [[HALF; 16]; STATES],
            slot: [[HALF; 64]; 4],
            special: [HALF; 115],
            align: [HALF; 16],
            length: length.clone(),
            rep_length: length,
        }
    }
}

/// The window: the last bytes of the block, at most its dictionary size, in a ring.
#[derive(Clone, Debug, Default)]
struct Window {
    /// The ring. It grows by doubling until it holds the dictionary size.
    bytes: Vec<u8>,
    /// The dictionary size of the block.
    size: usize,
    /// The position of the next byte.
    at: usize,
    /// Where the bytes that the sink did not get start.
    given: usize,
    /// Whether the ring wrapped since the last reset, so that each of its bytes is in the dictionary.
    full: bool,
}

impl Window {
    /// Gives the bytes that the sink did not get.
    fn give(&mut self, give: &mut impl FnMut(&[u8])) {
        if self.given < self.at {
            give(&self.bytes[self.given..self.at]);
        }
        self.given = self.at;
    }

    /// The end of the bytes that the ring takes from `at` now. At the end of the ring, it grows toward the dictionary
    /// size. A ring of the whole size gives its bytes and wraps.
    fn room(&mut self, give: &mut impl FnMut(&[u8])) -> usize {
        if self.at == self.bytes.len() {
            if self.bytes.len() < self.size {
                let grown = (self.bytes.len() * 2).max(FIRST).min(self.size);
                self.bytes.resize(grown, 0);
            } else {
                self.give(give);
                (self.at, self.given, self.full) = (0, 0, true);
            }
        }
        self.bytes.len()
    }
}

/// The position of the byte `distance` bytes before `at` in a ring of `size` bytes.
fn back(at: usize, distance: usize, size: usize) -> usize {
    if distance <= at {
        at - distance
    } else {
        at + size - distance
    }
}

/// Copies `length` bytes from `distance` bytes back to `at`, in a ring of `size` bytes. A copy that overlaps its
/// source repeats it. A short copy moves one byte at a time, which costs less than a call.
#[inline(always)]
fn copy(bytes: &mut [u8], size: usize, at: usize, distance: usize, length: usize) {
    let from = back(at, distance, size);
    if from + length <= size {
        if length > 32 && distance >= length && from < at {
            bytes.copy_within(from..from + length, at);
            return;
        }
        for offset in 0..length {
            bytes[at + offset] = bytes[from + offset];
        }
        return;
    }
    let mut from = from;
    for to in at..at + length {
        bytes[to] = bytes[from];
        from += 1;
        if from == size {
            from = 0;
        }
    }
}

/// The range coder of one chunk, over its data.
#[derive(Clone, Copy)]
struct Range<'a> {
    data: &'a [u8],
    /// The position of the next byte in `data`. Past its end, the coder reads zeros, and the end of the chunk fails.
    at: usize,
    range: u32,
    code: u32,
}

impl<'a> Range<'a> {
    /// The coder of `data`, which starts with a zero byte and the first code.
    fn new(data: &'a [u8]) -> Result<Self, Error> {
        match data {
            [0, a, b, c, d, ..] => Ok(Self {
                data,
                at: 5,
                range: u32::MAX,
                code: u32::from_be_bytes([*a, *b, *c, *d]),
            }),
            [0, ..] => Err(error("the range coder of a chunk does not end with its data")),
            _ => Err(error("the range coder of a chunk does not start with a zero byte")),
        }
    }

    /// Takes the next byte of input while the range is below [`TOP`].
    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < TOP {
            self.range <<= 8;
            self.code = (self.code << 8) | u32::from(self.data.get(self.at).copied().unwrap_or(0));
            self.at += 1;
        }
    }

    /// The next bit, with the probability `zero` of a zero, and that probability moved toward the bit.
    #[inline(always)]
    fn decide(&mut self, zero: u16) -> (usize, u16) {
        self.normalize();
        let bound = (self.range >> 11).wrapping_mul(u32::from(zero));
        if self.code < bound {
            self.range = bound;
            (0, zero.wrapping_add(ONE.wrapping_sub(zero) >> 5))
        } else {
            self.range = self.range.wrapping_sub(bound);
            self.code = self.code.wrapping_sub(bound);
            (1, zero.wrapping_sub(zero >> 5))
        }
    }

    /// The next bit, with its `probability` of a zero, which moves toward the bit.
    #[inline(always)]
    fn bit(&mut self, probability: &mut u16) -> usize {
        let bit;
        (bit, *probability) = self.decide(*probability);
        bit
    }

    /// The next `bits` bits through a tree of probabilities, most significant first.
    #[inline(always)]
    fn tree(&mut self, probabilities: &mut [u16], bits: u32) -> usize {
        let (mut symbol, mut zero) = (1, probabilities[1]);
        for _ in 1..bits {
            // Both children load before the bit is known, so no load waits on the bit.
            let children = (probabilities[symbol << 1], probabilities[(symbol << 1) | 1]);
            let bit;
            (bit, probabilities[symbol]) = self.decide(zero);
            symbol = (symbol << 1) | bit;
            zero = if bit == 1 { children.1 } else { children.0 };
        }
        let bit;
        (bit, probabilities[symbol]) = self.decide(zero);
        ((symbol << 1) | bit) - (1 << bits)
    }

    /// The next `bits` bits through a tree of probabilities, least significant first.
    fn reverse(&mut self, probabilities: &mut [u16], bits: usize) -> usize {
        let (mut index, mut symbol) = (1, 0);
        for bit in 0..bits {
            let value = self.bit(&mut probabilities[index]);
            index = (index << 1) | value;
            symbol |= value << bit;
        }
        symbol
    }

    /// The next `bits` bits, each of probability half, most significant first.
    fn direct(&mut self, bits: usize) -> usize {
        let mut value = 0;
        for _ in 0..bits {
            self.normalize();
            self.range >>= 1;
            let bit = self.code >= self.range;
            self.code = self.code.wrapping_sub(self.range & 0u32.wrapping_sub(u32::from(bit)));
            value = (value << 1) | usize::from(bit);
        }
        value
    }

    /// A literal byte.
    #[inline(always)]
    fn literal(&mut self, probabilities: &mut [u16; 0x300]) -> u8 {
        u8::try_from(self.tree(probabilities, 8)).unwrap_or(0)
    }

    /// A literal byte after a match, whose bits take the probabilities of the bits of `matched` until they differ.
    #[inline(always)]
    fn matched(&mut self, probabilities: &mut [u16; 0x300], matched: u8) -> u8 {
        let (mut matched, mut offset, mut symbol) = (usize::from(matched), 0x100, 1);
        for _ in 0..8 {
            matched <<= 1;
            let match_bit = matched & offset;
            let bit = self.bit(&mut probabilities[offset + match_bit + symbol]);
            symbol = (symbol << 1) | bit;
            offset &= if bit == 1 { match_bit } else { !match_bit };
        }
        u8::try_from(symbol & 0xff).unwrap_or(0)
    }

    /// The length of a match, less [`SHORTEST`].
    #[inline(always)]
    fn length(&mut self, length: &mut Length, position: usize) -> usize {
        if self.bit(&mut length.choice[0]) == 0 {
            return self.tree(&mut length.low[position], 3);
        }
        if self.bit(&mut length.choice[1]) == 0 {
            return 8 + self.tree(&mut length.middle[position], 3);
        }
        16 + self.tree(&mut length.high, 8)
    }

    /// The distance of a match, less one, after its `length` less [`SHORTEST`]. The end marker is `u32::MAX`.
    fn distance(&mut self, model: &mut Model, length: usize) -> usize {
        let slot = self.tree(&mut model.slot[length.min(3)], 6);
        if slot < 4 {
            return slot;
        }
        let direct = (slot >> 1) - 1;
        let base = (2 | (slot & 1)) << direct;
        if slot < 14 {
            return base + self.reverse(&mut model.special[base - slot..], direct);
        }
        base + (self.direct(direct - 4) << 4) + self.reverse(&mut model.align, 4)
    }
}

/// The header of a chunk.
#[derive(Clone, Copy, Debug)]
pub(super) struct Chunk {
    /// The control byte: 0 ends the data, 1 and 2 store bytes, and from 0x80 the chunk holds LZMA symbols.
    control: u8,
    /// The bytes of the header.
    header: usize,
    /// The bytes of the data after the header.
    packed: usize,
    /// The bytes that the chunk decompresses to.
    pub(super) unpacked: usize,
}

impl Chunk {
    /// The bytes of the chunk, with its header.
    pub(super) const fn length(&self) -> usize {
        self.header + self.packed
    }

    /// Whether the chunk ends the data of its block.
    pub(super) const fn end(&self) -> bool {
        self.control == 0
    }
}

/// Reads the header of the chunk at the start of `bytes`.
pub(super) fn chunk(bytes: &[u8]) -> Result<Chunk, Stop> {
    let control = *bytes.first().ok_or(Stop::Short)?;
    let byte = |at: usize| bytes.get(at).copied().map(usize::from).ok_or(Stop::Short);
    let (header, packed, unpacked) = match control {
        0 => (1, 0, 0),
        1 | 2 => {
            let size = ((byte(1)? << 8) | byte(2)?) + 1;
            (3, size, size)
        }
        0x80.. => {
            let unpacked = ((usize::from(control & 0x1f) << 16) | (byte(1)? << 8) | byte(2)?) + 1;
            let packed = ((byte(3)? << 8) | byte(4)?) + 1;
            (if control >= 0xc0 { 6 } else { 5 }, packed, unpacked)
        }
        _ => return Err(error("a chunk has a reserved control byte").into()),
    };
    Ok(Chunk {
        control,
        header,
        packed,
        unpacked,
    })
}

/// The LZMA2 decoder of the blocks of a stream, with the window of the dictionary.
#[derive(Clone, Debug)]
pub(super) struct Lzma2 {
    window: Window,
    model: Box<Model>,
    /// The state of the model.
    state: usize,
    /// The last four distances, less one.
    reps: [usize; 4],
    /// The bytes of a match that the end of the ring cut, which the next run copies first.
    pending: usize,
    /// The literal context bits, and the masks of the literal position and of the position state.
    lc: u32,
    lp: usize,
    pb: usize,
    /// Whether the next chunk must reset the dictionary.
    reset: bool,
    /// Whether the next chunk of LZMA symbols must set the properties.
    properties: bool,
}

impl Default for Lzma2 {
    fn default() -> Self {
        Self {
            window: Window::default(),
            model: Box::new(Model::new()),
            state: 0,
            reps: [0; 4],
            pending: 0,
            lc: 0,
            lp: 0,
            pb: 0,
            reset: true,
            properties: true,
        }
    }
}

impl Lzma2 {
    /// Starts the data of a block whose dictionary holds `size` bytes. Its first chunk must reset the dictionary and
    /// set the properties.
    pub(super) fn begin(&mut self, size: usize) {
        self.window.size = size;
        self.window.bytes.truncate(size);
        self.reset = true;
        self.properties = true;
    }

    /// Decodes the chunk `bytes`, with its header `chunk`, and gives its bytes to `give` in order.
    pub(super) fn decode(&mut self, chunk: &Chunk, bytes: &[u8], give: &mut impl FnMut(&[u8])) -> Result<(), Error> {
        if chunk.end() {
            return Ok(());
        }
        if chunk.control == 1 || chunk.control >= 0xe0 {
            (self.window.at, self.window.given, self.window.full) = (0, 0, false);
            (self.reset, self.properties) = (false, true);
        } else if self.reset {
            return Err(error("the first chunk of a block does not reset the dictionary"));
        }
        let data = &bytes[chunk.header..chunk.length()];
        if chunk.control < 0x80 {
            self.store(data, give);
            return Ok(());
        }
        if chunk.control >= 0xc0 {
            self.set(bytes[5])?;
            self.properties = false;
        } else if self.properties {
            return Err(error("a chunk after a dictionary reset does not set the properties"));
        }
        if chunk.control >= 0xa0 {
            *self.model = Model::new();
            (self.state, self.reps) = (0, [0; 4]);
        }
        self.lzma(data, chunk.unpacked, give)
    }

    /// Reads chunk properties: literal context bits, literal position bits, and position bits. LZMA2 permits at most
    /// four combined literal bits.
    fn set(&mut self, byte: u8) -> Result<(), Error> {
        let (lc, lp, pb) = (byte % 9, byte / 9 % 5, byte / 45);
        if pb > 4 || lc + lp > 4 {
            return Err(error("the properties of a chunk are out of range"));
        }
        (self.lc, self.lp, self.pb) = (u32::from(lc), (1 << lp) - 1, (1 << pb) - 1);
        Ok(())
    }

    /// Copies the stored bytes `data` into the window.
    fn store(&mut self, mut data: &[u8], give: &mut impl FnMut(&[u8])) {
        while !data.is_empty() {
            let end = self.window.room(give);
            let at = self.window.at;
            let take = data.len().min(end - at);
            self.window.bytes[at..at + take].copy_from_slice(&data[..take]);
            self.window.at += take;
            data = &data[take..];
        }
        self.window.give(give);
    }

    /// Decodes the LZMA symbols of `data` into `unpacked` bytes. The range coder must end with the data, at a code of
    /// zero, as liblzma checks.
    fn lzma(&mut self, data: &[u8], unpacked: usize, give: &mut impl FnMut(&[u8])) -> Result<(), Error> {
        let mut range = Range::new(data)?;
        let mut left = unpacked;
        while left > 0 {
            let end = self.window.room(give).min(self.window.at + left);
            let start = self.window.at;
            self.run(&mut range, end)?;
            left -= self.window.at - start;
        }
        if self.pending > 0 {
            return Err(error("a match passes the end of its chunk"));
        }
        range.normalize();
        if range.at != data.len() || range.code != 0 {
            return Err(error("the range coder of a chunk does not end with its data"));
        }
        self.window.give(give);
        Ok(())
    }

    /// Decodes symbols into the window until it reaches `end`. A match that passes `end` leaves its rest in `pending`.
    fn run(&mut self, coder: &mut Range<'_>, end: usize) -> Result<(), Error> {
        let Self {
            window,
            model,
            pending,
            lc,
            lp,
            pb,
            ..
        } = self;
        let (lc, lp, pb, size, full) = (*lc, *lp, *pb, window.size, window.full);
        // A copy of the coder stays in registers through the loop.
        let mut range = *coder;
        let bytes = &mut window.bytes[..];
        let mut at = window.at;
        let mut state = self.state;
        let [mut rep0, mut rep1, mut rep2, mut rep3] = self.reps;
        if *pending > 0 {
            let take = (*pending).min(end - at);
            copy(bytes, size, at, rep0 + 1, take);
            at += take;
            *pending -= take;
        }
        // The byte before `at`: the literal context. A dictionary of no bytes gives zero.
        let mut previous = match (at, full) {
            (0, false) => 0,
            _ => bytes[back(at, 1, size)],
        };
        let mut result = Ok(());
        while at < end {
            // A coder that read past its data reads zeros, so it stops at once.
            if range.at > range.data.len() {
                result = Err(error("the range coder of a chunk does not end with its data"));
                break;
            }
            let position = at & pb;
            if range.bit(&mut model.is_match[state][position]) == 0 {
                // A literal. The bits of the context are disjoint, and at most 4 of them, so the mask changes nothing.
                let context = (at & lp).wrapping_shl(lc) | usize::from(previous).wrapping_shr(8 - lc);
                let coder = &mut model.literal[context & 15];
                previous = if state < LITERAL_STATES {
                    range.literal(coder)
                } else {
                    range.matched(coder, bytes[back(at, rep0 + 1, size)])
                };
                bytes[at] = previous;
                at += 1;
                state = usize::from(AFTER_LITERAL[state]);
                continue;
            }
            let length = if range.bit(&mut model.is_rep[state]) == 0 {
                // A match at a new distance.
                let length = range.length(&mut model.length, position);
                (rep3, rep2, rep1) = (rep2, rep1, rep0);
                rep0 = range.distance(model, length);
                state = if state < LITERAL_STATES { 7 } else { 10 };
                length
            } else {
                // A match at one of the last four distances.
                if range.bit(&mut model.is_rep0[state]) == 0 {
                    if range.bit(&mut model.is_rep0_long[state][position]) == 0 {
                        // One byte at the last distance.
                        if !full && rep0 >= at {
                            result = Err(error("a match reaches before the first byte of the dictionary"));
                            break;
                        }
                        state = if state < LITERAL_STATES { 9 } else { 11 };
                        previous = bytes[back(at, rep0 + 1, size)];
                        bytes[at] = previous;
                        at += 1;
                        continue;
                    }
                } else {
                    let distance = if range.bit(&mut model.is_rep1[state]) == 0 {
                        rep1
                    } else {
                        let distance = if range.bit(&mut model.is_rep2[state]) == 0 {
                            rep2
                        } else {
                            let distance = rep3;
                            rep3 = rep2;
                            distance
                        };
                        rep2 = rep1;
                        distance
                    };
                    rep1 = rep0;
                    rep0 = distance;
                }
                state = if state < LITERAL_STATES { 8 } else { 11 };
                range.length(&mut model.rep_length, position)
            };
            if rep0 >= if full { size } else { at } {
                result = Err(error("a match reaches before the first byte of the dictionary"));
                break;
            }
            let length = length + SHORTEST;
            let take = length.min(end - at);
            copy(bytes, size, at, rep0 + 1, take);
            at += take;
            previous = bytes[at - 1];
            *pending = length - take;
        }
        window.at = at;
        *coder = range;
        self.state = state;
        self.reps = [rep0, rep1, rep2, rep3];
        result
    }
}
