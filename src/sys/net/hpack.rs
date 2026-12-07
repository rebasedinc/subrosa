//! HPACK (RFC 7541): the header compression of HTTP/2.
//!
//! A header block is a list of field representations. A representation is an index into the static table or the
//! dynamic table, or a literal: a name, raw or an index, and a value. A string is raw or Huffman-coded. Each direction
//! of a connection has its own dynamic table, newest entry first, within a maximum size that the decoder allows.

use std::collections::VecDeque;

/// The maximum size of a dynamic table when a connection starts (RFC 9113, `SETTINGS_HEADER_TABLE_SIZE`).
pub const INITIAL: usize = 4096;

/// Why a header block does not decode. HTTP/2 makes each a connection error of type `COMPRESSION_ERROR`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The block ends inside a representation.
    Truncated,
    /// An integer has more than four continuation bytes.
    Integer,
    /// An index of 0, or an index after the last entry.
    Index,
    /// A Huffman string holds EOS, or ends with more than 7 bits of padding or a padding bit of 0.
    Huffman,
    /// A dynamic table size update above the limit or after a field, or no update after the limit fell.
    Update,
    /// The fields pass the bound of the header list.
    List,
}

/// How an encoder may keep a field in its dynamic table (RFC 7541, Section 6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Indexing {
    /// The field enters the table, so a later block sends its index alone.
    Incremental,
    /// The field does not enter the table: a value that differs in each request, such as a path.
    Without,
    /// The field never enters a table, also not of an intermediary: a credential (RFC 7541, Section 7.1.3).
    Never,
}

/// The decoder of one direction of a connection.
#[derive(Debug)]
pub struct Decoder {
    table: Table,
    /// The largest maximum size that an update can set: our `SETTINGS_HEADER_TABLE_SIZE`.
    limit: usize,
    /// The bound of the fields of one block, each counted with 32 bytes more (RFC 9113, Section 6.5.2).
    list: usize,
    /// The next block must start with an update, because the limit is below the size of the table.
    update: bool,
    /// The name and the value of a literal.
    scratch: Vec<u8>,
}

impl Decoder {
    /// A decoder whose updates stay within `limit`, with fields of at most `list` bytes in a block.
    #[must_use]
    pub fn new(limit: usize, list: usize) -> Self {
        Self {
            table: Table::new(INITIAL),
            limit,
            list,
            update: limit < INITIAL,
            scratch: Vec::new(),
        }
    }

    /// Decodes the header block `block`, and gives each field to `field` in order.
    ///
    /// # Errors
    ///
    /// Each [`Error`]. The table can then differ from the table of the encoder, so the connection ends.
    pub fn decode(&mut self, block: &[u8], field: &mut impl FnMut(&[u8], &[u8])) -> Result<(), Error> {
        let (mut at, mut start, mut list) = (0, true, 0usize);
        while let Some(&byte) = block.get(at) {
            if byte & 0xe0 == 0x20 {
                let size = integer(block, &mut at, 5)?;
                if !start || size > self.limit {
                    return Err(Error::Update);
                }
                self.table.resize(size);
                self.update = false;
                continue;
            }
            if std::mem::replace(&mut start, false) && self.update {
                return Err(Error::Update);
            }
            if byte & 0x80 != 0 {
                let index = integer(block, &mut at, 7)?;
                let (name, value) = entry(&self.table, index)?;
                list = counted(list, name, value, self.list)?;
                field(name, value);
                continue;
            }
            let (prefix, incremental) = match byte & 0x40 {
                0 => (4, false),
                _ => (6, true),
            };
            self.scratch.clear();
            match integer(block, &mut at, prefix)? {
                0 => string(block, &mut at, &mut self.scratch)?,
                index => self.scratch.extend_from_slice(entry(&self.table, index)?.0),
            }
            let split = self.scratch.len();
            string(block, &mut at, &mut self.scratch)?;
            let (name, value) = self.scratch.split_at(split);
            list = counted(list, name, value, self.list)?;
            field(name, value);
            if incremental {
                self.table.insert(name, value);
            }
        }
        match start && self.update {
            true => Err(Error::Update),
            false => Ok(()),
        }
    }
}

/// The encoder of one direction of a connection.
#[derive(Debug)]
pub struct Encoder {
    table: Table,
    /// The smallest maximum size since the last block, and the maximum size now, when either differs from the table.
    pending: Option<(usize, usize)>,
}

impl Default for Encoder {
    fn default() -> Self {
        Self {
            table: Table::new(INITIAL),
            pending: None,
        }
    }
}

impl Encoder {
    /// Takes the `SETTINGS_HEADER_TABLE_SIZE` of the peer. The table never grows past [`INITIAL`], which the fields of
    /// requests fill.
    pub fn limit(&mut self, peer: usize) {
        let max = peer.min(INITIAL);
        let smallest = self.pending.map_or(self.table.max, |(smallest, _)| smallest);
        self.pending = (smallest != max || max != self.table.max).then_some((smallest.min(max), max));
    }

    /// Writes the header block of `fields` to `out`. A string goes Huffman-coded when that is shorter.
    pub fn encode(&mut self, fields: &[(&[u8], &[u8], Indexing)], out: &mut Vec<u8>) {
        if let Some((smallest, max)) = self.pending.take() {
            if smallest < self.table.max {
                write_integer(out, 0x20, 5, smallest);
                self.table.resize(smallest);
            }
            if max > smallest {
                write_integer(out, 0x20, 5, max);
            }
            self.table.resize(max);
        }
        for &(name, value, indexing) in fields {
            let (mut exact, mut named) = (None, None);
            for index in 1..=STATIC.len() + self.table.entries.len() {
                let Ok((n, v)) = entry(&self.table, index) else {
                    break;
                };
                if n == name {
                    named = named.or(Some(index));
                    if v == value {
                        exact = Some(index);
                        break;
                    }
                }
            }
            match (exact, indexing) {
                (Some(index), Indexing::Incremental | Indexing::Without) => write_integer(out, 0x80, 7, index),
                _ => {
                    let (first, prefix) = match indexing {
                        Indexing::Incremental => (0x40, 6),
                        Indexing::Without => (0x00, 4),
                        Indexing::Never => (0x10, 4),
                    };
                    write_integer(out, first, prefix, named.unwrap_or(0));
                    if named.is_none() {
                        write_string(out, name);
                    }
                    write_string(out, value);
                    if indexing == Indexing::Incremental {
                        self.table.insert(name, value);
                    }
                }
            }
        }
    }
}

/// A dynamic table (RFC 7541, Section 2.3.2).
#[derive(Debug)]
struct Table {
    /// The name and the value of each entry, oldest first. The bytes before the oldest entry are evicted.
    bytes: Vec<u8>,
    /// Each entry, oldest first: the offset of its name in `bytes`, and the lengths of its name and its value.
    entries: VecDeque<(usize, usize, usize)>,
    /// The size of the entries (RFC 7541, Section 4.1).
    size: usize,
    max: usize,
}

impl Table {
    fn new(max: usize) -> Self {
        Self {
            bytes: Vec::new(),
            entries: VecDeque::new(),
            size: 0,
            max,
        }
    }

    /// The entry of dynamic index `index`: 1 is the newest.
    fn get(&self, index: usize) -> Option<(&[u8], &[u8])> {
        let &(at, name, value) = self.entries.get(self.entries.len().checked_sub(index)?)?;
        let bytes = self.bytes.get(at..at + name + value)?;
        Some(bytes.split_at(name))
    }

    /// Adds an entry. Older entries leave until it fits. An entry larger than the maximum size empties the table.
    fn insert(&mut self, name: &[u8], value: &[u8]) {
        let size = name.len() + value.len() + 32;
        self.evict(self.max.saturating_sub(size));
        if size > self.max {
            return;
        }
        // Drop the evicted bytes once they are more than the live bytes, so each byte moves at most once on average.
        let start = self.entries.front().map_or(self.bytes.len(), |&(at, _, _)| at);
        if start > self.bytes.len() - start {
            self.bytes.drain(..start);
            for entry in &mut self.entries {
                entry.0 -= start;
            }
        }
        self.entries.push_back((self.bytes.len(), name.len(), value.len()));
        self.bytes.extend_from_slice(name);
        self.bytes.extend_from_slice(value);
        self.size += size;
    }

    /// Sets the maximum size, and evicts the entries past it.
    fn resize(&mut self, max: usize) {
        self.max = max;
        self.evict(max);
    }

    /// Evicts the oldest entries until the size is at most `size`.
    fn evict(&mut self, size: usize) {
        while self.size > size
            && let Some((_, name, value)) = self.entries.pop_front()
        {
            self.size -= name + value + 32;
        }
        if self.entries.is_empty() {
            self.bytes.clear();
        }
    }
}

/// The field of index `index` in the static table, then the dynamic table (RFC 7541, Section 2.3.3).
fn entry(table: &Table, index: usize) -> Result<(&[u8], &[u8]), Error> {
    match index.checked_sub(1).and_then(|at| STATIC.get(at)) {
        Some(&field) => Ok(field),
        None => index
            .checked_sub(STATIC.len())
            .and_then(|index| table.get(index))
            .ok_or(Error::Index),
    }
}

/// The list size after field `name: value`, within `bound`.
fn counted(list: usize, name: &[u8], value: &[u8], bound: usize) -> Result<usize, Error> {
    let list = list + name.len() + value.len() + 32;
    match list > bound {
        true => Err(Error::List),
        false => Ok(list),
    }
}

/// Reads the integer at `at` with a prefix of `prefix` bits (RFC 7541, Section 5.1), and moves `at` past it.
fn integer(block: &[u8], at: &mut usize, prefix: u8) -> Result<usize, Error> {
    let mask = (1 << prefix) - 1;
    let first = usize::from(block.get(*at).ok_or(Error::Truncated)? & mask);
    *at += 1;
    if first < usize::from(mask) {
        return Ok(first);
    }
    let mut value = first;
    for shift in [0, 7, 14, 21] {
        let byte = *block.get(*at).ok_or(Error::Truncated)?;
        *at += 1;
        value += usize::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(Error::Integer)
}

/// Appends the string at `at` to `out` (RFC 7541, Section 5.2), and moves `at` past it.
fn string(block: &[u8], at: &mut usize, out: &mut Vec<u8>) -> Result<(), Error> {
    let huffman = block.get(*at).is_some_and(|byte| byte & 0x80 != 0);
    let length = integer(block, at, 7)?;
    let bytes = block.get(*at..*at + length).ok_or(Error::Truncated)?;
    *at += length;
    match huffman {
        true => decode_huffman(bytes, out),
        false => {
            out.extend_from_slice(bytes);
            Ok(())
        }
    }
}

/// Writes `value` with a prefix of `prefix` bits, whose first byte holds the bits of `first` above the prefix.
fn write_integer(out: &mut Vec<u8>, first: u8, prefix: u8, value: usize) {
    let mask = (1 << prefix) - 1;
    match u8::try_from(value) {
        Ok(small) if small < mask => out.push(first | small),
        _ => {
            out.push(first | mask);
            let mut rest = value - usize::from(mask);
            while rest >= 0x80 {
                out.push(0x80 | rest.to_le_bytes()[0]);
                rest >>= 7;
            }
            out.push(rest.to_le_bytes()[0]);
        }
    }
}

/// Writes the string `bytes`: Huffman-coded when that is shorter, else raw.
fn write_string(out: &mut Vec<u8>, bytes: &[u8]) {
    let bits: usize = bytes.iter().map(|&byte| usize::from(LENGTHS[usize::from(byte)])).sum();
    let coded = bits.div_ceil(8);
    if coded >= bytes.len() {
        write_integer(out, 0x00, 7, bytes.len());
        out.extend_from_slice(bytes);
        return;
    }
    write_integer(out, 0x80, 7, coded);
    let (mut pending, mut count) = (0u64, 0u32);
    for &byte in bytes {
        let symbol = usize::from(byte);
        pending = (pending << LENGTHS[symbol]) | u64::from(CODES[symbol]);
        count += u32::from(LENGTHS[symbol]);
        while count >= 8 {
            count -= 8;
            out.push((pending >> count).to_le_bytes()[0]);
        }
    }
    // The padding is the most significant bits of EOS: each bit is 1.
    if count > 0 {
        out.push(((pending << (8 - count)) | (0xff >> count)).to_le_bytes()[0]);
    }
}

/// Appends the Huffman-coded string `bytes` to `out`, one nibble for each step of [`DECODE`].
fn decode_huffman(bytes: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
    let (mut state, mut accepts) = (0, true);
    for &byte in bytes {
        for nibble in [byte >> 4, byte & 0x0f] {
            let step = DECODE[state][usize::from(nibble)];
            if step & FAILS != 0 {
                return Err(Error::Huffman);
            }
            if step & EMITS != 0 {
                out.push(step.to_le_bytes()[1]);
            }
            state = usize::from(step.to_le_bytes()[0]);
            accepts = step & ACCEPTS != 0;
        }
    }
    match accepts {
        true => Ok(()),
        false => Err(Error::Huffman),
    }
}

/// A step of [`DECODE`]: the next state in its first byte, the symbol in its second byte, and these flags.
const EMITS: u32 = 1 << 16;
/// The step ends where a string can end: no bits since the last symbol, or at most 7 bits that are each 1.
const ACCEPTS: u32 = 1 << 17;
/// The step decodes EOS.
const FAILS: u32 = 1 << 18;

/// The Huffman decoder: for each internal node of the code tree, and each nibble, the step of its four bits.
static DECODE: [[u32; 16]; 256] = decode_table();

/// Builds [`DECODE`] from [`CODES`]. Each code has at least 5 bits, so a nibble emits at most one symbol.
#[expect(
    clippy::cast_possible_truncation,
    reason = "each node and child is below 513, and const code has no `try_from`"
)]
const fn decode_table() -> [[u32; 16]; 256] {
    // The tree: two children for each internal node, 0 for none yet. A child of 256 or more is the leaf of symbol
    // `child - 256`. Node 0 is the root, which is no child.
    let mut children = [[0u16; 2]; 256];
    // Each node: its depth, and whether each bit on its path is 1.
    let mut depth = [0u8; 256];
    let mut ones = [true; 256];
    let mut nodes = 1;
    let mut symbol = 0;
    while symbol < 257 {
        let (code, length) = (CODES[symbol], LENGTHS[symbol]);
        let mut node = 0;
        let mut bit = length;
        while bit > 1 {
            bit -= 1;
            let side = ((code >> bit) & 1) as usize;
            if children[node][side] == 0 {
                children[node][side] = nodes as u16;
                depth[nodes] = depth[node] + 1;
                ones[nodes] = ones[node] && side == 1;
                nodes += 1;
            }
            node = children[node][side] as usize;
        }
        children[node][(code & 1) as usize] = 256 + symbol as u16;
        symbol += 1;
    }
    let mut table = [[0u32; 16]; 256];
    let mut state = 0;
    while state < 256 {
        let mut nibble = 0;
        while nibble < 16 {
            let (mut node, mut step) = (state, 0);
            let mut bit = 4;
            while bit > 0 {
                bit -= 1;
                let child = children[node][(nibble >> bit) & 1] as usize;
                if child < 256 {
                    node = child;
                } else if child == 256 + 256 {
                    step |= FAILS;
                    node = 0;
                } else {
                    step |= EMITS | ((child as u32 - 256) << 8);
                    node = 0;
                }
            }
            if ones[node] && depth[node] <= 7 {
                step |= ACCEPTS;
            }
            table[state][nibble] = step | node as u32;
            nibble += 1;
        }
        state += 1;
    }
    table
}

/// The Huffman code of each symbol, aligned to the least significant bit. Canonical code (RFC 7541, Appendix B). In
/// length-then-symbol order, each code is its predecessor plus one, shifted left to its length.
static CODES: [u32; 257] = {
    let mut codes = [0; 257];
    let (mut next, mut length) = (0u32, 1);
    while length <= 30 {
        let mut symbol = 0;
        while symbol < 257 {
            if LENGTHS[symbol] == length {
                codes[symbol] = next;
                next += 1;
            }
            symbol += 1;
        }
        next <<= 1;
        length += 1;
    }
    codes
};

/// The length in bits of the Huffman code of each byte, then of EOS (RFC 7541, Appendix B).
static LENGTHS: [u8; 257] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, //
    28, 28, 28, 28, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 28, //
    6, 10, 10, 12, 13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6, //
    5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 7, 8, 15, 6, 12, 10, //
    13, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, //
    7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6, //
    15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7, 6, 6, 6, 5, //
    6, 7, 6, 5, 5, 6, 7, 7, 7, 7, 7, 15, 11, 14, 13, 28, //
    20, 22, 20, 20, 22, 22, 22, 23, 22, 23, 23, 23, 23, 23, 24, 23, //
    24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23, 22, 23, 23, 24, //
    22, 21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23, //
    21, 21, 22, 21, 23, 22, 23, 23, 20, 22, 22, 22, 23, 22, 22, 23, //
    26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, //
    19, 21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28, 27, 27, 27, //
    20, 24, 20, 21, 22, 21, 21, 23, 22, 22, 25, 25, 24, 24, 26, 23, //
    26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27, 26, //
    30,
];

/// The static table (RFC 7541, Appendix A). Index 1 is the first entry.
static STATIC: [(&[u8], &[u8]); 61] = [
    (b":authority", b""),
    (b":method", b"GET"),
    (b":method", b"POST"),
    (b":path", b"/"),
    (b":path", b"/index.html"),
    (b":scheme", b"http"),
    (b":scheme", b"https"),
    (b":status", b"200"),
    (b":status", b"204"),
    (b":status", b"206"),
    (b":status", b"304"),
    (b":status", b"400"),
    (b":status", b"404"),
    (b":status", b"500"),
    (b"accept-charset", b""),
    (b"accept-encoding", b"gzip, deflate"),
    (b"accept-language", b""),
    (b"accept-ranges", b""),
    (b"accept", b""),
    (b"access-control-allow-origin", b""),
    (b"age", b""),
    (b"allow", b""),
    (b"authorization", b""),
    (b"cache-control", b""),
    (b"content-disposition", b""),
    (b"content-encoding", b""),
    (b"content-language", b""),
    (b"content-length", b""),
    (b"content-location", b""),
    (b"content-range", b""),
    (b"content-type", b""),
    (b"cookie", b""),
    (b"date", b""),
    (b"etag", b""),
    (b"expect", b""),
    (b"expires", b""),
    (b"from", b""),
    (b"host", b""),
    (b"if-match", b""),
    (b"if-modified-since", b""),
    (b"if-none-match", b""),
    (b"if-range", b""),
    (b"if-unmodified-since", b""),
    (b"last-modified", b""),
    (b"link", b""),
    (b"location", b""),
    (b"max-forwards", b""),
    (b"proxy-authenticate", b""),
    (b"proxy-authorization", b""),
    (b"range", b""),
    (b"referer", b""),
    (b"refresh", b""),
    (b"retry-after", b""),
    (b"server", b""),
    (b"set-cookie", b""),
    (b"strict-transport-security", b""),
    (b"transfer-encoding", b""),
    (b"user-agent", b""),
    (b"vary", b""),
    (b"via", b""),
    (b"www-authenticate", b""),
];

#[cfg(test)]
mod tests;
