//! The form of a native string, a path or a variable, in each record and each key.
//!
//! The form is lossless, and it does not depend on how Rust holds an `OsStr` in memory, which Rust does not fix
//! across releases. On Unix, it is the bytes of the string. On Windows, it is WTF-8 (<https://simonsapin.github.io/wtf-8/>)
//! of the UTF-16 units of the string: each character as its UTF-8 bytes, and each surrogate with no pair as the three
//! bytes of its code point (`ED A0 80` to `ED BF BF`). So a string that is UTF-8 text has its UTF-8 bytes on each host.
//! The tracer names each path of a record in the same form, so [`name`] reads each name of a trace too.

use std::{borrow::Cow, ffi::OsStr};

/// The writer of the form on Windows, which the tracer shares.
#[cfg(windows)]
#[path = "../../tracer/src/wtf8.rs"]
mod wtf8;

/// The form of `name`.
#[must_use]
pub fn bytes(name: &OsStr) -> Cow<'_, [u8]> {
    #[cfg(unix)]
    return Cow::Borrowed(std::os::unix::ffi::OsStrExt::as_bytes(name));
    #[cfg(windows)]
    {
        if let Some(text) = name.to_str() {
            return Cow::Borrowed(text.as_bytes());
        }
        let mut form = Vec::with_capacity(name.len());
        let units = std::os::windows::ffi::OsStrExt::encode_wide(name);
        // Each unit has its bytes in the form, so the encoder never stops.
        wtf8::encode(units, |bytes| {
            form.extend_from_slice(bytes);
            Some(())
        });
        Cow::Owned(form)
    }
}

/// The native string whose form is `bytes`. On Unix each byte string is one. On Windows, `None` for bytes that are
/// not WTF-8, also for a surrogate pair in two 3-byte sequences: [`bytes`] gives the pair as one 4-byte character.
#[must_use]
pub fn name(bytes: &[u8]) -> Option<Cow<'_, OsStr>> {
    #[cfg(unix)]
    return Some(Cow::Borrowed(std::os::unix::ffi::OsStrExt::from_bytes(bytes)));
    #[cfg(windows)]
    {
        if let Ok(text) = std::str::from_utf8(bytes) {
            return Some(Cow::Borrowed(OsStr::new(text)));
        }
        let mut units = Vec::with_capacity(bytes.len());
        let mut rest = bytes;
        loop {
            let valid = std::str::from_utf8(rest).map_or_else(|error| error.valid_up_to(), |_| rest.len());
            let (text, after) = rest.split_at(valid);
            units.extend(std::str::from_utf8(text).ok()?.encode_utf16());
            match *after {
                [] => break,
                [0xED, high @ 0xA0..=0xBF, low @ 0x80..=0xBF, ..] => {
                    units.push(0xD000 | (u16::from(high & 0x3F) << 6) | u16::from(low & 0x3F));
                    rest = &after[3..];
                }
                _ => return None,
            }
        }
        let name = <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&units);
        // A pair in two sequences decodes to a string whose form is other bytes.
        (*self::bytes(&name) == *bytes).then_some(Cow::Owned(name))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Contract: the form of a native string is the bytes of WTF-8 on Windows, and each form reads
    /// back as its string. Catches a form that takes the lossy text of a surrogate with no pair (`EF BF BD`), so two
    /// names get one key, and a reader that takes a pair in two 3-byte sequences, so one name gets two forms. Oracle:
    /// the bytes by hand, from the WTF-8 specification (a code point `U` in three bytes is `E0 | U >> 12`,
    /// `80 | (U >> 6) & 3F`, and `80 | U & 3F`).
    #[test]
    fn a_windows_name_takes_the_bytes_of_wtf8() {
        use std::os::windows::ffi::OsStringExt;
        let rows: [(&[u16], &[u8]); 5] = [
            (&[0x61, 0xD800, 0x62], b"a\xED\xA0\x80b"),
            (&[0xDFFF], b"\xED\xBF\xBF"),
            (&[0xDC00, 0xD800], b"\xED\xB0\x80\xED\xA0\x80"),
            (&[0xD83D, 0xDE00], b"\xF0\x9F\x98\x80"),
            (&[0xE9], b"\xC3\xA9"),
        ];
        for (units, form) in rows {
            let string = std::ffi::OsString::from_wide(units);
            assert_eq!(
                (&*bytes(&string), name(form).as_deref()),
                (form, Some(string.as_os_str())),
                "{units:04x?}"
            );
        }
        for refused in [&b"\xED\xA0\x80\xED\xB0\x80"[..], b"\xFF", b"\xC0\x80", b"a\xED\xA0"] {
            assert_eq!(name(refused), None, "{refused:02x?}");
        }
    }
}
