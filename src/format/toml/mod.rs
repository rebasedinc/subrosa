//! TOML 1.1: a reader that keeps a span for each key and value.
//!
//! A [`Document`] is a flat arena of nodes, each with the byte span it came from, so diagnostics point at the exact
//! text, and `sr fix` and `sr add` rewrite only what changes. Strings borrow from the source unless decoding changed
//! them (the rule is on [`Document`]).
//!
//! TOML 1.1 (2025-12-18) is the baseline, because Cargo reads it since 1.94. The toml-test suite pins conformance
//! (`tests/toml_test_suite.rs`).
//!
//! Decisions that the specification leaves to implementations:
//!
//! - Integers are `i64` and floats are `f64`. An integer out of range is an
//!   error.
//! - Newlines inside multi-line strings become LF.
//! - Fractional seconds keep nanosecond precision. Digits after that are
//!   dropped.
//! - [`MAX_DEPTH`] limits the nesting of arrays and tables, however written:
//!   headers, dotted keys, inline tables, or arrays of tables. [`MAX_BYTES`]
//!   limits the input size.

mod document;
pub mod edit;
mod error;
mod parse;
mod scalar;
mod tables;

use std::fmt::Write as _;

pub use super::{MAX_BYTES, MAX_DEPTH};
pub use document::{
    Array, ArrayKind, Date, Datetime, Document, Key, Node, Offset, Span, Table, TableKind, Time, TypeMismatch, Value,
    ValueKind,
};
pub use error::{Error, ErrorKind};
pub use tables::tables;

// Spans are u32, so a document must stay below 4 GiB.
const _: () = assert!(MAX_BYTES <= u32::MAX as usize);

/// Parses a TOML document.
///
/// # Errors
///
/// Fails at the first syntax error or rule violation (duplicate keys,
/// redefined tables, extended inline values), with the span it concerns, and
/// when the input is larger than [`MAX_BYTES`] or nests deeper than [`MAX_DEPTH`].
pub fn parse(source: &[u8]) -> Result<Document<'_>, Error> {
    // Before any scan of the input, so oversized input costs nothing.
    if source.len() > MAX_BYTES {
        return Err(Error {
            kind: ErrorKind::TooLarge,
            span: Span::default(),
            first: None,
        });
    }
    let text = std::str::from_utf8(source).map_err(|error| {
        let at = u32::try_from(error.valid_up_to()).unwrap_or(u32::MAX);
        Error {
            kind: ErrorKind::InvalidUtf8,
            span: Span {
                start: at,
                end: at.saturating_add(1),
            },
            first: None,
        }
    })?;
    parse::document(text)
}

#[cfg(test)]
mod edit_tests;
#[cfg(test)]
mod tests;

/// `text` as a TOML basic string: quoted, with each quote, backslash, and control character escaped.
#[must_use]
pub fn quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    push_quoted(&mut quoted, text);
    quoted
}

/// An inline TOML array of strings, in input order.
pub(crate) fn string_array(items: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let mut out = String::from("[");
    for (at, item) in items.into_iter().enumerate() {
        if at != 0 {
            out.push_str(", ");
        }
        push_quoted(&mut out, item.as_ref());
    }
    out.push(']');
    out
}

fn push_quoted(quoted: &mut String, text: &str) {
    quoted.push('"');
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            c if c.is_control() => write!(quoted, "\\u{:04X}", u32::from(c)).unwrap_or_default(),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
}

/// `name` as a TOML key: bare when it can be, quoted otherwise.
#[must_use]
pub fn key(name: &str) -> String {
    if !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        name.to_owned()
    } else {
        quote(name)
    }
}
