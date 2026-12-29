//! Formats we own: parsing and writing with exact, fuzzed semantics.

mod bounds;

use bounds::char_at;
pub use bounds::{MAX_BYTES, MAX_DEPTH};

pub mod admission;
pub mod archive;
pub mod auditable;
pub mod base64;
pub mod bundle;
pub mod bzip2;
pub mod cfg;
pub mod ci;
pub mod claim;
pub mod coff;
pub mod credential;
pub mod depinfo;
pub mod directives;
pub mod edits;
pub mod events;
pub mod gitignore;
pub mod gzip;
pub mod index;
pub mod io_stat;
pub mod json;
pub mod lock;
pub mod log;
pub mod native;
pub mod record;
pub mod repeat;
pub mod response;
pub mod rustc;
pub mod rustdoc;
pub mod semver;
pub mod slot;
pub mod state;
pub mod tar;
pub mod team;
pub mod toml;
pub mod trace;
pub mod vet;
pub mod xz;
pub mod zip;

/// The bytes of `text` with each `%` and its two hex digits as one byte (RFC 3986, Section 2.1). `None` for a `%`
/// without two hex digits.
pub(crate) fn percent_decoded(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'%' => {
                let digit = |byte: Option<u8>| char::from(byte?).to_digit(16);
                u8::try_from(digit(bytes.next())? * 16 + digit(bytes.next())?).ok()?
            }
            byte => byte,
        });
    }
    Some(out)
}

/// Encodes an RFC 3986 component or an HTML form query value. Form queries write a space as `+`.
pub(crate) fn percent_encoded(text: &str, form: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' => out.push(char::from(byte)),
            b'~' if !form => out.push('~'),
            b'*' if form => out.push('*'),
            b' ' if form => out.push('+'),
            byte => {
                let hex = |digit: u8| char::from(b"0123456789ABCDEF"[usize::from(digit)]);
                out.extend(['%', hex(byte >> 4), hex(byte & 15)]);
            }
        }
    }
    out
}

/// The number that `text` writes in decimal digits, with no sign and no leading zero. `None` for another text, and for
/// a number that `u64` does not hold.
pub(crate) fn decimal(text: &str) -> Option<u64> {
    let valid =
        !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) && (text == "0" || !text.starts_with('0'));
    valid.then(|| text.parse().ok()).flatten()
}
