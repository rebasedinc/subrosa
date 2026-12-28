//! The entropy of a test run. subrosa gives each test run a key (`SUBROSA_TRACE_ENTROPY`, 64 lowercase hex digits),
//! which its seed fixes. Each image of the run takes its bytes from its own stream: the BLAKE3 keyed XOF of its token
//! under that key, as `rscrypto::Blake3::keyed_xof` gives it. The image takes each request from the next bytes of its
//! stream ([`serve`]). A served request sets no flag, so the run stays reusable, and the history note of the run keeps
//! its seed.
//!
//! The limits of the seed:
//!
//! - It fixes the bytes of each request that comes from one thread at a time. The order of the requests of the threads
//!   of one image, of the starts of its threads, and of the calls of the processes under one supervisor decides which
//!   request gets which bytes.
//! - A value of a clock, an address, or a process ID stays outside it.
//! - A request through a channel with no hook gets the entropy of the host and sets no flag: `rdrand` and `rdseed`
//!   (which BoringSSL and AWS-LC mix into each draw on x86-64), a system call with its own instruction, a direct call
//!   of the vDSO, `AT_RANDOM`, and a call inside the C library itself. A reused pass assumes that its outcome takes no
//!   such value.
//! - A value that a test makes from served entropy (a key, a password) comes from a 64-bit seed that the history note
//!   keeps and that a failure prints. It is a test value, not a secret.
//!
//! A test of subrosa proves each served byte equal to the output of rscrypto.
//!
//! An image of a build gets no key. On Linux and macOS, it gives std the keys of its hash maps itself (`keys`): a hash of
//! its package and its token, then the number of the request. So a script or a macro that walks a `HashMap` gives equal
//! bytes in each run and on each host. No two threads, images, or packages get the same keys, because code also makes the
//! names of its temporary files from them, such as the crate `cc`. A proc macro always gets the number 0, so no thread of
//! rustc and no other macro changes its order. Each other request gets the entropy of the host, because a package can
//! make a secret from it. Windows has one function for both, so it fixes neither.

use super::blake3::{CHUNK_END, CHUNK_START, KEYED_HASH, ROOT, block_words, compress, compress_cv};
use core::{
    mem::MaybeUninit,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

const BLOCK: usize = 64;
/// The bytes of a chunk. A token is shorter, so its stream is the output of one chunk.
const CHUNK: usize = 1024;

/// The stream of an image: the last block of its token, with the chaining value of the blocks before it.
#[derive(Debug)]
pub(crate) struct Stream {
    chaining: [u32; 8],
    block: [u8; BLOCK],
    len: u32,
    flags: u32,
}

impl Stream {
    /// The stream of the image `token` under the key `key`, as `SUBROSA_TRACE_ENTROPY` gives it. `None` when the key is
    /// not 64 lowercase hex digits, or when the token holds more than digits and dots: such an image took the record of
    /// another image (`~` and its process ID), or it is a process of subrosa on Windows. The seed fixes neither.
    pub(crate) fn of(key: &[u8], token: &[u8]) -> Option<Self> {
        if key.len() != 64
            || token.is_empty()
            || token.len() > CHUNK
            || !token.iter().all(|&byte| byte.is_ascii_digit() || byte == b'.')
        {
            return None;
        }
        // Two digits make a byte, the high digit first, and four bytes make a word, little-endian.
        let mut chaining = [0; 8];
        for (at, &digit) in key.iter().enumerate() {
            let value = match digit {
                b'0'..=b'9' => digit - b'0',
                b'a'..=b'f' => digit - b'a' + 10,
                _ => return None,
            };
            chaining[at / 8] |= u32::from(value) << (8 * (at / 2 % 4) + 4 * (1 - at % 2));
        }
        let (head, last) = token.split_at((token.len() - 1) / BLOCK * BLOCK);
        let mut flags = KEYED_HASH | CHUNK_START;
        for block in head.as_chunks::<BLOCK>().0 {
            chaining = compress_cv(&chaining, &block_words(block), 0, 64, flags);
            flags = KEYED_HASH;
        }
        let mut block = [0; BLOCK];
        block[..last.len()].copy_from_slice(last);
        Some(Self {
            chaining,
            block,
            len: u32::try_from(last.len()).ok()?,
            flags: flags | CHUNK_END | ROOT,
        })
    }

    /// Writes the bytes `at..at + out.len()` of the stream into `out`. Each block of 64 bytes of output is one
    /// compression with its own counter, so no block needs an earlier one.
    fn fill(&self, at: u64, out: &mut [MaybeUninit<u8>]) {
        let mut counter = at / 64;
        let mut offset = usize::try_from(at % 64).unwrap_or(0);
        let mut words = compress(&self.chaining, &self.block, counter, self.len, self.flags);
        for byte in out {
            if offset == BLOCK {
                counter += 1;
                words = compress(&self.chaining, &self.block, counter, self.len, self.flags);
                offset = 0;
            }
            byte.write(words[offset / 4].to_le_bytes()[offset % 4]);
            offset += 1;
        }
    }
}

/// The next byte of the stream of the image. On Unix, the child of a fork starts its own stream at 0 (`restart`).
static CURSOR: AtomicU64 = AtomicU64::new(0);

/// Writes the next bytes of `stream` into `out`. So no two requests of the image get one byte, and no thread waits for
/// another. Returns `false`, and writes nothing, with no stream.
pub(crate) fn serve(stream: Option<&Stream>, out: &mut [MaybeUninit<u8>]) -> bool {
    let (Some(stream), Ok(len)) = (stream, u64::try_from(out.len())) else {
        return false;
    };
    // No run of a test draws 2^64 bytes.
    let at = CURSOR.fetch_add(len, Relaxed);
    if at.checked_add(len).is_none() {
        return false;
    }
    stream.fill(at, out);
    true
}

/// The child of a fork starts the stream of its own token at its first byte.
#[cfg(unix)]
pub(crate) fn restart() {
    CURSOR.store(0, Relaxed);
}
