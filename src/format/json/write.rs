//! The writer.

use std::fmt::{self, NumBuffer, Write as _};

use rscodec::{json, stream::Status};

/// Why a value could not be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteError {
    /// NaN and infinities have no JSON representation.
    NonFiniteNumber,
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteNumber => f.write_str("NaN and infinities cannot be written as JSON"),
        }
    }
}

impl std::error::Error for WriteError {}

/// Writes one compact JSON value. The output is deterministic: members stay in the order written, and strings escape only
/// `"`, `\`, and control characters, with the short forms where they exist (RFC 8785). The output is valid
/// I-JSON (RFC 7493) if callers write unique member names, and integers within ±2⁵³ where consumers use doubles. The
/// caller owns the structure. Assertions catch a missing member name or an unbalanced end.
#[derive(Debug, Default)]
pub struct Writer {
    out: Text,
    /// One entry per open container: whether it has had an element yet.
    open: Vec<Open>,
    /// A member name was written and its value is next.
    after_key: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Open {
    Array { empty: bool },
    Object { empty: bool },
}

impl Writer {
    /// An empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes `{`.
    pub fn object_start(&mut self) {
        self.before_value();
        self.out.push("{");
        self.open.push(Open::Object { empty: true });
    }

    /// Writes `}`.
    pub fn object_end(&mut self) {
        assert!(matches!(self.open.last(), Some(Open::Object { .. })) && !self.after_key);
        self.open.pop();
        self.out.push("}");
    }

    /// Writes `[`.
    pub fn array_start(&mut self) {
        self.before_value();
        self.out.push("[");
        self.open.push(Open::Array { empty: true });
    }

    /// Writes `]`.
    pub fn array_end(&mut self) {
        assert!(matches!(self.open.last(), Some(Open::Array { .. })));
        self.open.pop();
        self.out.push("]");
    }

    /// Writes a member name. The next call writes its value.
    pub fn key(&mut self, name: &str) {
        let open = self.open.last_mut();
        assert!(
            matches!(open, Some(Open::Object { .. })) && !self.after_key,
            "a member name must be written directly inside an object"
        );
        if let Some(Open::Object { empty }) = open {
            self.out.push(if *empty { "\"" } else { ",\"" });
            *empty = false;
        }
        self.out.escape(name);
        self.out.push("\":");
        self.after_key = true;
    }

    /// Writes `json`, a value that is JSON already, as it is.
    pub fn raw(&mut self, json: &str) {
        self.before_value();
        self.out.push(json);
    }

    /// Writes a string value.
    pub fn string(&mut self, text: &str) {
        self.before_value();
        self.out.push("\"");
        self.out.escape(text);
        self.out.push("\"");
    }

    /// Writes the text of `value` as a string value. The escapes apply to each part of the text as it forms, so the text
    /// needs no buffer of its own.
    pub fn display(&mut self, value: impl fmt::Display) {
        self.before_value();
        self.out.push("\"");
        write!(self.out, "{value}").expect("a Display implementation that writes to a buffer cannot fail");
        self.out.push("\"");
    }

    /// Writes `texts` as an array of strings.
    pub fn strings(&mut self, texts: &[String]) {
        self.array_start();
        for text in texts {
            self.string(text);
        }
        self.array_end();
    }

    /// Writes an unsigned integer.
    pub fn u64(&mut self, value: u64) {
        self.before_value();
        self.out.push(value.format_into(&mut NumBuffer::new()));
    }

    /// Writes the canonical tagged spelling of a BLAKE3 digest.
    pub(crate) fn b3(&mut self, value: &crate::digest::B3) {
        self.display(value);
    }

    /// Writes a 64-bit value as a string of sixteen lowercase hex digits.
    pub(crate) fn hex64(&mut self, value: u64) {
        self.display(format_args!("{value:016x}"));
    }

    /// Writes a signed integer.
    pub fn i64(&mut self, value: i64) {
        self.before_value();
        self.out.push(value.format_into(&mut NumBuffer::new()));
    }

    /// Writes a floating-point number as the shortest digits that round-trip,
    /// always with a fraction or exponent (`1.0`, `1e-7`), so it reads back
    /// as a float.
    ///
    /// # Errors
    ///
    /// Fails for NaN and infinities, writing nothing.
    pub fn f64(&mut self, value: f64) -> Result<(), WriteError> {
        if !value.is_finite() {
            return Err(WriteError::NonFiniteNumber);
        }
        self.before_value();
        // `Debug` for f64 gives the shortest form that reads back exactly. It
        // changes to exponent notation for very large and very small
        // magnitudes. Thus the output is always a valid, compact JSON number.
        write!(self.out, "{value:?}").expect("a number that writes to a buffer cannot fail");
        Ok(())
    }

    /// Writes a number read by [`Reader`](super::Reader), exactly as it was
    /// written, so passing values through never changes them.
    pub fn number(&mut self, number: super::Number<'_>) {
        self.before_value();
        self.out.push(number.lexeme());
    }

    /// Writes `true` or `false`.
    pub fn bool(&mut self, value: bool) {
        self.before_value();
        self.out.push(if value { "true" } else { "false" });
    }

    /// Writes `null`.
    pub fn null(&mut self) {
        self.before_value();
        self.out.push("null");
    }

    /// The document written so far.
    pub fn bytes(&self) -> &[u8] {
        &self.out.bytes[..self.out.len]
    }

    /// Empties the writer after a finished document, for the next one. It keeps its room.
    pub fn clear(&mut self) {
        assert!(self.open.is_empty() && !self.after_key, "unbalanced JSON writer");
        self.out.len = 0;
    }

    /// The finished document.
    pub fn finish(mut self) -> String {
        assert!(self.open.is_empty() && !self.after_key, "unbalanced JSON writer");
        self.out.bytes.truncate(self.out.len);
        String::from_utf8(self.out.bytes).expect("a document holds only text")
    }

    fn before_value(&mut self) {
        if self.after_key {
            self.after_key = false;
            return;
        }
        match self.open.last_mut() {
            Some(Open::Array { empty }) => {
                if !*empty {
                    self.out.push(",");
                }
                *empty = false;
            }
            open => assert!(
                open.is_none() && self.out.len == 0,
                "a value needs a member name or an empty writer"
            ),
        }
    }
}

/// The text of a document, and room after it. The room stays filled between the writes, because to fill it for each short
/// text takes longer than to write the text.
#[derive(Debug, Default)]
struct Text {
    bytes: Vec<u8>,
    len: usize,
}

impl Text {
    /// Appends `text` as it is.
    fn push(&mut self, text: &str) {
        let end = self.len + text.len();
        if end > self.bytes.len() {
            self.grow(text.len());
        }
        self.bytes[self.len..end].copy_from_slice(text.as_bytes());
        self.len = end;
    }

    /// Appends `text` with the escapes of a JSON string, and with no quotes. Each turn after the first writes a character
    /// or more, because [`Text::grow`] gives more room than the longest escape needs.
    fn escape(&mut self, mut text: &str) {
        loop {
            let progress = json::escape(text, &mut self.bytes[self.len..]);
            self.len += progress.written;
            if progress.status == Status::Done {
                return;
            }
            text = text.get(progress.read..).expect("no character is in two parts");
            self.grow(text.len());
        }
    }

    /// Makes room for `more` bytes, and for as many again as the text has, from 256 bytes to 4 KiB.
    #[cold]
    fn grow(&mut self, more: usize) {
        self.bytes.resize(self.len + more + self.len.clamp(256, 4096), 0);
    }
}

/// Each formatted value is in a string, or is a number, which has nothing to escape.
impl fmt::Write for Text {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.escape(text);
        Ok(())
    }
}

/// Writes one JSON object line built by `fill` through `w`, which keeps its room from line to line. The line and its end
/// go out in one write.
pub fn line(out: &mut impl std::io::Write, w: &mut Writer, fill: impl FnOnce(&mut Writer)) -> std::io::Result<()> {
    w.clear();
    w.object_start();
    fill(w);
    w.object_end();
    w.out.push("\n");
    out.write_all(w.bytes())
}

#[cfg(test)]
mod tests {
    use super::super::{Event, Reader};
    use super::*;

    /// Contract: the writer writes compact JSON, with no whitespace and with
    /// commas only between items, at every depth. The expected text is written
    /// by hand. Catches a missing or extra comma after an empty container.
    #[test]
    fn writes_compact_nested_documents() {
        let mut w = Writer::new();
        w.object_start();
        w.key("name");
        w.string("sr");
        w.key("list");
        w.array_start();
        w.u64(1);
        w.i64(-2);
        w.f64(0.5).unwrap();
        w.bool(false);
        w.null();
        w.array_start();
        w.array_end();
        w.array_end();
        w.key("empty");
        w.object_start();
        w.object_end();
        w.object_end();
        assert_eq!(
            w.finish(),
            r#"{"name":"sr","list":[1,-2,0.5,false,null,[]],"empty":{}}"#
        );
    }

    /// Contract (RFC 8785): the writer escapes only `"`, `\`, and controls
    /// below U+0020, and the reader decodes the result to the same text.
    /// `display` writes the same string as `string`, also when the text forms
    /// in parts. Catches an escaped DEL or non-ASCII character, a lost control
    /// character, a part that is not escaped, and a character that is lost or
    /// written twice where the buffer grows: the text before moves that place
    /// through both strings.
    #[test]
    fn escapes_minimally_and_round_trips() {
        let (head, tail) = ("\"\\\n\t\r\u{8}", "\u{c}\u{7}\u{7f}é🦀\u{2028}");
        let text = format!("{head}{tail}");
        let escaped = concat!(r#"\"\\\n\t\r\b\f\u0007"#, "\u{7f}é🦀\u{2028}");
        for before in 0..300 {
            let before = "a".repeat(before);
            let mut w = Writer::new();
            w.array_start();
            w.string(&before);
            w.string(&text);
            w.display(format_args!("{head}{tail}"));
            w.array_end();
            let out = w.finish();
            assert_eq!(out, format!(r#"["{before}","{escaped}","{escaped}"]"#));
            let mut reader = Reader::new(out.as_bytes()).unwrap();
            assert_eq!(reader.next_event().unwrap(), Some(Event::ArrayStart));
            for expected in [&before, &text, &text] {
                assert_eq!(reader.next_string::<String>().as_ref(), Some(expected));
            }
        }
    }

    /// Contract: a float is written in the shortest form that reads back
    /// exactly, and always as valid JSON. NaN and infinities fail. Expected
    /// texts are derived by hand. Catches `1.0` written as `1`, which reads
    /// back as an integer, and a non-finite number written.
    #[test]
    fn floats_are_shortest_and_valid_json() {
        for (value, text) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1e21, "1e21"),
            (1e-7, "1e-7"),
            (-0.0, "-0.0"),
        ] {
            let mut w = Writer::new();
            w.f64(value).unwrap();
            let out = w.finish();
            assert_eq!(out, text);
            Reader::new(out.as_bytes()).unwrap().next_event().unwrap();
        }
        assert_eq!(Writer::new().f64(f64::NAN), Err(WriteError::NonFiniteNumber));
        assert_eq!(Writer::new().f64(f64::INFINITY), Err(WriteError::NonFiniteNumber));
    }
}
