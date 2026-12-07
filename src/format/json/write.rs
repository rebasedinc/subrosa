//! The writer.

use std::fmt::{self, Write as _};

use super::scan::{find_special, is_special};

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

/// Writes one compact JSON value into a `String`. The output is deterministic: members stay in the order written, and
/// strings escape only `"`, `\`, and control characters, with the short forms where they exist. The output is valid
/// I-JSON (RFC 7493) if callers write unique member names, and integers within ±2⁵³ where consumers use doubles. The
/// caller owns the structure. Assertions catch a missing member name or an unbalanced end.
#[derive(Debug, Default)]
pub struct Writer {
    out: String,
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
        self.out.push('{');
        self.open.push(Open::Object { empty: true });
    }

    /// Writes `}`.
    pub fn object_end(&mut self) {
        assert!(matches!(self.open.last(), Some(Open::Object { .. })) && !self.after_key);
        self.open.pop();
        self.out.push('}');
    }

    /// Writes `[`.
    pub fn array_start(&mut self) {
        self.before_value();
        self.out.push('[');
        self.open.push(Open::Array { empty: true });
    }

    /// Writes `]`.
    pub fn array_end(&mut self) {
        assert!(matches!(self.open.last(), Some(Open::Array { .. })));
        self.open.pop();
        self.out.push(']');
    }

    /// Writes a member name. The next call writes its value.
    pub fn key(&mut self, name: &str) {
        let open = self.open.last_mut();
        assert!(
            matches!(open, Some(Open::Object { .. })) && !self.after_key,
            "a member name must be written directly inside an object"
        );
        if let Some(Open::Object { empty }) = open {
            if !*empty {
                self.out.push(',');
            }
            *empty = false;
        }
        self.escaped(name);
        self.out.push(':');
        self.after_key = true;
    }

    /// Writes `json`, a value that is JSON already, as it is.
    pub fn raw(&mut self, json: &str) {
        self.before_value();
        self.out.push_str(json);
    }

    /// Writes a string value.
    pub fn string(&mut self, text: &str) {
        self.before_value();
        self.escaped(text);
    }

    /// Writes the text of `value` as a string value. The escapes apply to each part of the text as it forms, so the text
    /// needs no buffer of its own.
    pub fn display(&mut self, value: impl fmt::Display) {
        self.before_value();
        self.out.push('"');
        write!(Escaping(&mut self.out), "{value}")
            .expect("a Display implementation that writes to a String cannot fail");
        self.out.push('"');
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
        push_fmt(&mut self.out, format_args!("{value}"));
    }

    /// Writes the canonical tagged spelling of a BLAKE3 digest.
    pub(crate) fn b3(&mut self, value: &crate::digest::B3) {
        self.before_value();
        push_fmt(&mut self.out, format_args!("\"{value}\""));
    }

    /// Writes a 64-bit value as a string of sixteen lowercase hex digits.
    pub(crate) fn hex64(&mut self, value: u64) {
        self.before_value();
        push_fmt(&mut self.out, format_args!("\"{value:016x}\""));
    }

    /// Writes a signed integer.
    pub fn i64(&mut self, value: i64) {
        self.before_value();
        push_fmt(&mut self.out, format_args!("{value}"));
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
        push_fmt(&mut self.out, format_args!("{value:?}"));
        Ok(())
    }

    /// Writes a number read by [`Reader`](super::Reader), exactly as it was
    /// written, so passing values through never changes them.
    pub fn number(&mut self, number: super::Number<'_>) {
        self.before_value();
        self.out.push_str(number.lexeme());
    }

    /// Writes `true` or `false`.
    pub fn bool(&mut self, value: bool) {
        self.before_value();
        self.out.push_str(if value { "true" } else { "false" });
    }

    /// Writes `null`.
    pub fn null(&mut self) {
        self.before_value();
        self.out.push_str("null");
    }

    /// The document written so far.
    pub fn text(&self) -> &str {
        &self.out
    }

    /// Empties the writer after a finished document, for the next one. It keeps its capacity.
    pub fn clear(&mut self) {
        assert!(self.open.is_empty() && !self.after_key, "unbalanced JSON writer");
        self.out.clear();
    }

    /// The finished document.
    pub fn finish(self) -> String {
        assert!(self.open.is_empty() && !self.after_key, "unbalanced JSON writer");
        self.out
    }

    fn before_value(&mut self) {
        if self.after_key {
            self.after_key = false;
            return;
        }
        match self.open.last_mut() {
            Some(Open::Array { empty }) => {
                if !*empty {
                    self.out.push(',');
                }
                *empty = false;
            }
            open => assert!(
                open.is_none() && self.out.is_empty(),
                "a value needs a member name or an empty writer"
            ),
        }
    }

    fn escaped(&mut self, text: &str) {
        self.out.push('"');
        escape(&mut self.out, text);
        self.out.push('"');
    }
}

/// Appends formatted text. Formatting into a `String` cannot fail.
/// Writes `text` into `out` with the escapes of a JSON string, and with no quotes.
fn escape(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let mut start = 0;
    loop {
        let special = find_special(bytes, start);
        out.push_str(
            text.get(start..special)
                .expect("the scan stops at a character boundary"),
        );
        let Some(&byte) = bytes.get(special) else { break };
        assert!(is_special(byte));
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            control => push_fmt(out, format_args!("\\u{control:04x}")),
        }
        start = special + 1;
    }
}

/// A [`fmt::Write`] that writes each part of its text into a JSON string ([`escape`]).
struct Escaping<'a>(&'a mut String);

impl fmt::Write for Escaping<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        escape(self.0, text);
        Ok(())
    }
}

fn push_fmt(out: &mut String, args: fmt::Arguments<'_>) {
    out.write_fmt(args)
        .expect("JSON number and digest formatting cannot fail");
}

/// Writes one JSON object line built by `fill` through `w`, which keeps its capacity from line to line.
pub fn line(out: &mut impl std::io::Write, w: &mut Writer, fill: impl FnOnce(&mut Writer)) -> std::io::Result<()> {
    w.clear();
    w.object_start();
    fill(w);
    w.object_end();
    out.write_all(w.text().as_bytes())?;
    out.write_all(b"\n")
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

    /// Contract (RFC 8259): the writer escapes only `"`, `\`, and controls
    /// below U+0020, and the reader decodes the result to the same text.
    /// `display` writes the same string as `string`. Catches an escaped DEL or
    /// non-ASCII character, a lost control character, and a part of a displayed
    /// text that is not escaped.
    #[test]
    fn escapes_minimally_and_round_trips() {
        let text = "quote \" backslash \\ nl \n tab \t bs \u{8} ff \u{c} bell \u{7} del \u{7f} é 🦀 \u{2028}";
        let mut w = Writer::new();
        w.string(text);
        let out = w.finish();
        assert_eq!(
            out,
            "\"quote \\\" backslash \\\\ nl \\n tab \\t bs \\b ff \\f bell \\u0007 del \u{7f} é 🦀 \u{2028}\""
        );
        let mut reader = Reader::new(out.as_bytes()).unwrap();
        let Some(Event::Str(read)) = reader.next_event().unwrap() else {
            panic!()
        };
        assert_eq!(read.decode(), text);
        // `display` escapes each part of a text that forms in parts.
        let mut shown = Writer::new();
        let (head, tail) = text.split_at_checked(7).unwrap();
        shown.display(format_args!("{head}{tail}"));
        assert_eq!(shown.finish(), out);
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
