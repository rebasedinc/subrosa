//! The digest of a reply that a trace cannot hold whole: a listing, the text of a link, and a real path.

use crate::blake3::{CHUNK_END, CHUNK_START, IV, PARENT, ROOT, compress};

/// The BLAKE3 hash of a stream of bytes, as rscrypto gives it: chunks of 1024 bytes, the leaves of a binary tree whose
/// each node is one compression ([`compress`]).
pub(crate) struct Hasher {
    /// The chaining value of the current chunk, the blocks of the chunk that a compression took, and its counter.
    chunk: [u32; 8],
    blocks: u32,
    counter: u64,
    /// The next block, and the bytes of it that hold input. A full block waits for more input: the last block of the
    /// input takes other flags.
    block: [u8; 64],
    len: usize,
    /// The chaining value of each complete subtree on the left of the current chunk, one for each bit of `counter`.
    stack: [[u32; 8]; 54],
    depth: usize,
}

impl Hasher {
    pub(crate) const fn new() -> Self {
        Self {
            chunk: IV,
            blocks: 0,
            counter: 0,
            block: [0; 64],
            len: 0,
            stack: [[0; 8]; 54],
            depth: 0,
        }
    }

    /// The flag of the first block of a chunk.
    const fn start(&self) -> u32 {
        if self.blocks == 0 { CHUNK_START } else { 0 }
    }

    pub(crate) fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            if self.len == 64 {
                // The 16th block ends its chunk of 1024 bytes.
                let end = if self.blocks == 15 { CHUNK_END } else { 0 };
                let value = chaining(compress(&self.chunk, &self.block, self.counter, 64, self.start() | end));
                if end == 0 {
                    (self.chunk, self.blocks) = (value, self.blocks + 1);
                } else {
                    self.merge(value);
                }
                self.len = 0;
            }
            let take = (64 - self.len).min(input.len());
            self.block[self.len..self.len + take].copy_from_slice(&input[..take]);
            self.len += take;
            input = &input[take..];
        }
    }

    /// Adds the chaining value `value` of the complete current chunk. Each pair of complete subtrees of equal size
    /// becomes their parent, as the bits of the count of chunks carry.
    fn merge(&mut self, mut value: [u32; 8]) {
        self.counter += 1;
        let mut total = self.counter;
        while total & 1 == 0 {
            self.depth -= 1;
            value = chaining(compress(&IV, &node(&self.stack[self.depth], &value), 0, 64, PARENT));
            total >>= 1;
        }
        self.stack[self.depth] = value;
        self.depth += 1;
        (self.chunk, self.blocks) = (IV, 0);
    }

    /// The digest: the root of the tree, whose right edge holds the current chunk.
    #[expect(clippy::cast_possible_truncation, reason = "a block holds at most 64 bytes")]
    pub(crate) fn finish(&self) -> [u8; 32] {
        let mut block = [0; 64];
        block[..self.len].copy_from_slice(&self.block[..self.len]);
        let (mut value, mut counter, mut len, mut flags) =
            (self.chunk, self.counter, self.len as u32, self.start() | CHUNK_END);
        for left in self.stack[..self.depth].iter().rev() {
            let right = chaining(compress(&value, &block, counter, len, flags));
            block = node(left, &right);
            (value, counter, len, flags) = (IV, 0, 64, PARENT);
        }
        let words = compress(&value, &block, 0, len, flags | ROOT);
        let mut digest = [0; 32];
        for (bytes, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            *bytes = word.to_le_bytes();
        }
        digest
    }
}

/// The chaining value of a compression: its first eight words.
const fn chaining(words: [u32; 16]) -> [u32; 8] {
    let [a, b, c, d, e, f, g, h, ..] = words;
    [a, b, c, d, e, f, g, h]
}

/// The block of a parent node: the chaining values of its two children, little-endian.
fn node(left: &[u32; 8], right: &[u32; 8]) -> [u8; 64] {
    let mut block = [0; 64];
    for (bytes, word) in block.as_chunks_mut::<4>().0.iter_mut().zip(left.iter().chain(right)) {
        *bytes = word.to_le_bytes();
    }
    block
}
