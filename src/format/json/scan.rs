//! Finding the bytes that end a run of plain string content.
//!
//! The scan checks eight bytes in each step with word-at-a-time arithmetic (SWAR) and takes the lowest flagged byte.
//! Borrows can flag bytes above the first true match, but never below it, so the lowest flag is exact. Bytes 0x80 and
//! above are never flagged.

const ONES: u64 = 0x0101_0101_0101_0101;
const HIGHS: u64 = 0x8080_8080_8080_8080;

/// The index of the first byte at or after `start` that is `"`, `\`, or a
/// control character, or `bytes.len()` if there is none.
pub(super) fn find_special(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while let Some(chunk) = bytes.get(index..).and_then(<[u8]>::first_chunk::<8>) {
        let word = u64::from_le_bytes(*chunk);
        let flags = equals(word, b'"') | equals(word, b'\\') | below(word, 0x20);
        if flags != 0 {
            return index + (flags.trailing_zeros() / 8) as usize;
        }
        index += 8;
    }
    while let Some(&byte) = bytes.get(index) {
        if is_special(byte) {
            return index;
        }
        index += 1;
    }
    bytes.len()
}

/// Whether `byte` needs attention inside a JSON string.
pub(super) const fn is_special(byte: u8) -> bool {
    byte == b'"' || byte == b'\\' || byte < 0x20
}

/// High bit set in each byte of `word` that is zero (exact for the lowest).
const fn zero_bytes(word: u64) -> u64 {
    word.wrapping_sub(ONES) & !word & HIGHS
}

const fn equals(word: u64, byte: u8) -> u64 {
    zero_bytes(word ^ (ONES * byte as u64))
}

/// High bit set in each byte of `word` below `limit` (`limit` ≤ 0x80).
const fn below(word: u64, limit: u8) -> u64 {
    word.wrapping_sub(ONES * limit as u64) & !word & HIGHS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive(bytes: &[u8], start: usize) -> usize {
        bytes[start..]
            .iter()
            .position(|&b| is_special(b))
            .map_or(bytes.len(), |i| start + i)
    }

    /// Contract: `find_special` finds the first special byte at or after
    /// `start`. Oracle: a loop over the bytes with `is_special`, for every byte
    /// value at every position in inputs of up to 19 bytes. Catches a
    /// word-at-a-time scan that misses a byte at a word edge or at the end.
    #[test]
    fn agrees_with_a_byte_loop_at_every_offset_and_value() {
        for special in 0u8..=255 {
            for len in 0..20 {
                for at in 0..len {
                    let mut bytes = vec![b'a'; len];
                    bytes[at] = special;
                    for start in 0..=len {
                        assert_eq!(
                            find_special(&bytes, start),
                            naive(&bytes, start),
                            "{special:#x} {len} {at} {start}"
                        );
                    }
                }
            }
        }
    }
}
