//! Reader limits and character bounds shared by format readers.

use std::ops::Range;

/// The deepest nesting of arrays, tables, and objects, however written, that a reader accepts. It is far above any
/// manifest, index file, or rustc diagnostic.
pub const MAX_DEPTH: usize = 128;

/// The largest input, in bytes, that a reader accepts: 64 MiB, far below what can exhaust memory.
pub const MAX_BYTES: usize = 64 << 20;

/// The bytes of the character that starts at `offset` in `input`. At the end of the input, the range is empty.
/// A truncated sequence ends at the end of the input.
pub(super) fn char_at(input: &[u8], offset: usize) -> Range<usize> {
    let width = match input.get(offset) {
        None => 0,
        Some(0xF0..=0xF7) => 4,
        Some(0xE0..=0xEF) => 3,
        Some(0xC0..=0xDF) => 2,
        Some(_) => 1,
    };
    offset..(offset + width).min(input.len())
}
