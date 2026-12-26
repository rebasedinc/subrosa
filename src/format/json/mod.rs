//! JSON (RFC 8259): a pull reader and a compact writer.
//!
//! Decisions where RFC 8259 gives a choice, which `tests/json_test_suite.rs` pins:
//!
//! - Input must be UTF-8 without a byte order mark.
//! - `\u` escapes must make valid Unicode. Unpaired surrogates are rejected, so
//!   each decoded string is a valid Rust `str`.
//! - The grammar alone decides which numbers of at most 65,535 digits are
//!   accepted, and they are kept as text. [`Number::as_u64`] returns `None` for a
//!   fraction, an exponent, or a value out of range. It never rounds or saturates.
//! - [`MAX_DEPTH`] limits nesting, and [`MAX_BYTES`] limits input size.
//! - Duplicate member names pass through as events. Decoders reject the ones
//!   that matter to them.

mod frame;
mod lines;
mod read;
mod scan;
mod write;

pub use super::{MAX_BYTES, MAX_DEPTH};
pub use frame::frame;
pub use lines::{Line, lines, object, record_type};
pub use read::{Error, ErrorKind, Event, Number, Reader, Str};
pub use write::{WriteError, Writer, line};
