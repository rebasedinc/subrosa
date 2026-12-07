//! The pull reader.

use std::{borrow::Cow, fmt, ops::Range, str};

use super::scan::find_special;
use crate::format::{MAX_BYTES, MAX_DEPTH, char_at};

/// One step of a JSON document, in document order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// `{`
    ObjectStart,
    /// `}`
    ObjectEnd,
    /// `[`
    ArrayStart,
    /// `]`
    ArrayEnd,
    /// An object member's name. Its value is the next event.
    Key(Str<'a>),
    /// A string value.
    Str(Str<'a>),
    /// A number value.
    Number(Number<'a>),
    /// `true` or `false`.
    Bool(bool),
    /// `null`.
    Null,
}

/// A string as it appears in the input, between its quotes. The reader validated it, so decoding cannot fail and
/// allocates only for escapes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Str<'a> {
    raw: &'a str,
    escaped: bool,
}

impl<'a> Str<'a> {
    /// The text between the quotes, escapes intact.
    pub fn raw(self) -> &'a str {
        self.raw
    }

    /// Whether the raw text contains escapes.
    pub fn is_escaped(self) -> bool {
        self.escaped
    }

    /// The decoded text. Borrowed unless the string has escapes.
    pub fn decode(self) -> Cow<'a, str> {
        if self.escaped {
            Cow::Owned(unescape(self.raw))
        } else {
            Cow::Borrowed(self.raw)
        }
    }

    /// Whether the decoded text equals `text`, without allocating when the
    /// string has no escapes.
    pub fn is(self, text: &str) -> bool {
        if self.escaped {
            unescape(self.raw) == text
        } else {
            self.raw == text
        }
    }
}

impl fmt::Debug for Str<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.decode(), f)
    }
}

/// A number as it is in the input. It matches the JSON number grammar.
/// Conversion happens on request. A conversion to an integer never rounds: it
/// returns `None` instead.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Number<'a> {
    lexeme: &'a str,
}

impl<'a> Number<'a> {
    /// The exact text of the number.
    pub fn lexeme(self) -> &'a str {
        self.lexeme
    }

    /// The value as a `u64`, if it is an integer in range. A sign, a fraction, or an exponent is no digit, so the
    /// parse refuses each one.
    pub fn as_u64(self) -> Option<u64> {
        self.lexeme.parse().ok()
    }
}

impl fmt::Debug for Number<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.lexeme)
    }
}

/// Why reading failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The input is larger than [`MAX_BYTES`].
    TooLarge,
    /// Nesting exceeds [`MAX_DEPTH`].
    TooDeep,
    /// The input is not UTF-8.
    InvalidUtf8,
    /// The input starts with a byte order mark, which JSON forbids.
    ByteOrderMark,
    /// The input ended inside a value.
    UnexpectedEnd,
    /// A character appeared where the grammar allows only `expected`.
    Unexpected {
        /// What the grammar allows at this position.
        expected: Expected,
    },
    /// A string contains an unescaped control character.
    ControlCharacter,
    /// A backslash is followed by something other than a JSON escape.
    InvalidEscape,
    /// A `\u` escape is not followed by four hex digits.
    InvalidUnicodeEscape,
    /// A `\u` escape names half of a surrogate pair without the other half.
    LoneSurrogate,
    /// A number does not match the JSON grammar.
    InvalidNumber,
}

/// What the grammar allows at the position of an [`ErrorKind::Unexpected`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expected {
    /// Any value.
    Value,
    /// A value or `]`.
    ValueOrArrayEnd,
    /// A member name or `}`.
    KeyOrObjectEnd,
    /// A member name (a string).
    Key,
    /// `:` after a member name.
    Colon,
    /// `,` or `]`.
    CommaOrArrayEnd,
    /// `,` or `}`.
    CommaOrObjectEnd,
    /// Nothing: the document is complete.
    EndOfInput,
}

/// A reading error at a byte offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// What went wrong.
    pub kind: ErrorKind,
    /// The byte offset in the input where it went wrong.
    pub offset: usize,
    end: usize,
}

impl Error {
    fn at(kind: ErrorKind, input: &[u8], offset: usize) -> Self {
        Self {
            kind,
            offset,
            end: char_at(input, offset).end,
        }
    }

    /// The bytes the error points at: the character at the offset, or an
    /// empty range at the end of the input.
    pub fn span(&self) -> Range<usize> {
        self.offset..self.end
    }

    /// What went wrong, without the position.
    pub fn message(&self) -> String {
        let message = match self.kind {
            ErrorKind::TooLarge => "input is larger than the allowed size",
            ErrorKind::TooDeep => "arrays and objects are nested too deeply",
            ErrorKind::InvalidUtf8 => "input is not valid UTF-8",
            ErrorKind::ByteOrderMark => "input starts with a byte order mark",
            ErrorKind::UnexpectedEnd => "input ended inside a value",
            ErrorKind::Unexpected { expected } => match expected {
                Expected::Value => "expected a value",
                Expected::ValueOrArrayEnd => "expected a value or `]`",
                Expected::KeyOrObjectEnd => "expected a member name or `}`",
                Expected::Key => "expected a member name",
                Expected::Colon => "expected `:` after the member name",
                Expected::CommaOrArrayEnd => "expected `,` or `]`",
                Expected::CommaOrObjectEnd => "expected `,` or `}`",
                Expected::EndOfInput => "expected the end of the input",
            },
            ErrorKind::ControlCharacter => "control characters in strings must be escaped",
            ErrorKind::InvalidEscape => "invalid escape sequence",
            ErrorKind::InvalidUnicodeEscape => "`\\u` must be followed by four hex digits",
            ErrorKind::LoneSurrogate => "unpaired UTF-16 surrogate in a `\\u` escape",
            ErrorKind::InvalidNumber => "invalid number",
        };
        message.to_owned()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.message(), self.offset)
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Container {
    Array,
    Object,
}

/// What the grammar allows next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// The top-level value.
    Start,
    /// Right after `[`.
    ArrayFirst,
    /// After an array element.
    ArrayNext,
    /// Right after `{`.
    ObjectFirst,
    /// After a member name: `:` then a value.
    ObjectValue,
    /// After a member value.
    ObjectNext,
    /// The top-level value is complete.
    Done,
    /// An error was returned. The reader is finished.
    Failed(Error),
}

/// A pull parser over one complete JSON document (RFC 8259). After the top-level value, [`Reader::next_event`] checks
/// that only whitespace remains and returns `None`. Parsing never recurses, so hostile input cannot overflow the stack.
#[derive(Debug)]
pub struct Reader<'a> {
    text: &'a str,
    pos: usize,
    container: Option<Container>,
    parents: Vec<Container>,
    state: State,
}

impl<'a> Reader<'a> {
    /// A reader over `input`.
    ///
    /// # Errors
    ///
    /// Fails if `input` is larger than [`MAX_BYTES`], is not UTF-8, or starts
    /// with a byte order mark.
    pub fn new(input: &'a [u8]) -> Result<Self, Error> {
        if input.len() > MAX_BYTES {
            return Err(Error::at(ErrorKind::TooLarge, input, MAX_BYTES));
        }
        if input.starts_with(b"\xEF\xBB\xBF") {
            return Err(Error::at(ErrorKind::ByteOrderMark, input, 0));
        }
        let text =
            str::from_utf8(input).map_err(|error| Error::at(ErrorKind::InvalidUtf8, input, error.valid_up_to()))?;
        Ok(Self {
            text,
            pos: 0,
            container: None,
            parents: Vec::new(),
            state: State::Start,
        })
    }

    /// The byte offset of the next unread byte.
    pub fn offset(&self) -> usize {
        self.pos
    }

    /// The input, which the reader checked to be UTF-8.
    pub fn input(&self) -> &'a str {
        self.text
    }

    /// The next event, or `None` once the document is complete.
    ///
    /// # Errors
    ///
    /// Fails at the first grammar or limit violation. After an error, every
    /// later call returns the same error.
    pub fn next_event(&mut self) -> Result<Option<Event<'a>>, Error> {
        if let State::Failed(error) = self.state {
            return Err(error);
        }
        let result = self.step();
        if let Err(error) = result {
            self.state = State::Failed(error);
        }
        result
    }

    /// Consumes the value that starts with the next event, however deeply nested.
    ///
    /// # Errors
    ///
    /// Fails like [`Reader::next_event`], or with
    /// [`ErrorKind::UnexpectedEnd`] if no value remains.
    pub fn skip_value(&mut self) -> Result<(), Error> {
        let mut depth = 0usize;
        loop {
            match self.next_event()? {
                Some(Event::ObjectStart | Event::ArrayStart) => depth += 1,
                Some(Event::ObjectEnd | Event::ArrayEnd) => depth = depth.saturating_sub(1),
                Some(Event::Key(_)) => continue,
                Some(_) => {}
                None => return Err(self.error(ErrorKind::UnexpectedEnd)),
            }
            if depth == 0 {
                return Ok(());
            }
        }
    }

    /// The next decoded key, or `None` at the object end. The outer `None` reports another event or an error. The key
    /// borrows from the input unless it has escapes.
    pub(crate) fn next_key(&mut self) -> Option<Option<Cow<'a, str>>> {
        match self.next_event().ok()?? {
            Event::Key(key) => Some(Some(key.decode())),
            Event::ObjectEnd => Some(None),
            _ => None,
        }
    }

    /// The next value as a string or `null`. `None` for any other value, and after an error. The text is a
    /// [`Str::decode`], so `T` takes it with no copy as a `Cow`, or owns it as a `String`.
    pub fn next_nullable<T: From<Cow<'a, str>>>(&mut self) -> Option<Option<T>> {
        match self.next_event().ok()? {
            Some(Event::Str(text)) => Some(Some(text.decode().into())),
            Some(Event::Null) => Some(None),
            _ => None,
        }
    }

    /// The next value as a string, as [`Reader::next_nullable`] gives it. `None` for any other value, `null` too, and
    /// after an error.
    pub fn next_string<T: From<Cow<'a, str>>>(&mut self) -> Option<T> {
        self.next_nullable()?
    }

    /// The next value as a string that `T` parses. `None` for any other value, for a text that `T` refuses, and after
    /// an error.
    pub(crate) fn next_parsed<T: str::FromStr>(&mut self) -> Option<T> {
        self.next_string::<Cow<'a, str>>()?.parse().ok()
    }

    /// The next value as an array of strings, or `None` for `null`. The outer `None` for any other value, and after an
    /// error.
    pub(crate) fn next_nullable_strings<T: From<Cow<'a, str>>>(&mut self) -> Option<Option<Vec<T>>> {
        match self.next_event().ok()?? {
            Event::Null => return Some(None),
            Event::ArrayStart => {}
            _ => return None,
        }
        self.array(|_, event| match event {
            Event::Str(text) => Some(text.decode().into()),
            _ => None,
        })
        .map(Some)
    }

    /// Reads an array after its start event. The item decoder receives each item's first event.
    pub(crate) fn array<T>(&mut self, mut item: impl FnMut(&mut Self, Event<'a>) -> Option<T>) -> Option<Vec<T>> {
        let mut items = Vec::new();
        loop {
            match self.next_event().ok()?? {
                Event::ArrayEnd => return Some(items),
                event => items.push(item(self, event)?),
            }
        }
    }

    /// The next value as an array of strings. `None` for any other value, `null` too, and after an error.
    pub(crate) fn next_strings<T: From<Cow<'a, str>>>(&mut self) -> Option<Vec<T>> {
        self.next_nullable_strings()?
    }

    /// The next value as a number that fits `u64`. `None` for any other value, and after an error.
    pub fn next_u64(&mut self) -> Option<u64> {
        match self.next_event().ok()? {
            Some(Event::Number(number)) => number.as_u64(),
            _ => None,
        }
    }

    /// The next value as a bool. `None` for any other value, and after an error.
    pub fn next_bool(&mut self) -> Option<bool> {
        match self.next_event().ok()? {
            Some(Event::Bool(value)) => Some(value),
            _ => None,
        }
    }

    fn step(&mut self) -> Result<Option<Event<'a>>, Error> {
        self.skip_whitespace();
        match self.state {
            State::Start => self.value(Expected::Value).map(Some),
            State::ArrayFirst => {
                if self.peek() == Some(b']') {
                    self.close(Container::Array)
                } else {
                    self.value(Expected::ValueOrArrayEnd).map(Some)
                }
            }
            State::ArrayNext => match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_whitespace();
                    self.value(Expected::Value).map(Some)
                }
                Some(b']') => self.close(Container::Array),
                _ => Err(self.unexpected(Expected::CommaOrArrayEnd)),
            },
            State::ObjectFirst => {
                if self.peek() == Some(b'}') {
                    self.close(Container::Object)
                } else {
                    self.key(Expected::KeyOrObjectEnd).map(Some)
                }
            }
            State::ObjectValue => {
                if self.peek() != Some(b':') {
                    return Err(self.unexpected(Expected::Colon));
                }
                self.pos += 1;
                self.skip_whitespace();
                self.value(Expected::Value).map(Some)
            }
            State::ObjectNext => match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_whitespace();
                    self.key(Expected::Key).map(Some)
                }
                Some(b'}') => self.close(Container::Object),
                _ => Err(self.unexpected(Expected::CommaOrObjectEnd)),
            },
            State::Done => {
                if self.pos == self.text.len() {
                    Ok(None)
                } else {
                    Err(self.unexpected(Expected::EndOfInput))
                }
            }
            State::Failed(error) => Err(error),
        }
    }

    /// Reads a value at the current position. `expected` names what the grammar
    /// allows here, for the error message.
    fn value(&mut self, expected: Expected) -> Result<Event<'a>, Error> {
        let event = match self.peek() {
            Some(b'{') => return self.open(Container::Object),
            Some(b'[') => return self.open(Container::Array),
            Some(b'"') => Event::Str(self.string()?),
            Some(b'-' | b'0'..=b'9') => Event::Number(self.number()?),
            Some(b't') => self.literal("true", Event::Bool(true))?,
            Some(b'f') => self.literal("false", Event::Bool(false))?,
            Some(b'n') => self.literal("null", Event::Null)?,
            _ => return Err(self.unexpected(expected)),
        };
        self.after_value();
        Ok(event)
    }

    fn key(&mut self, expected: Expected) -> Result<Event<'a>, Error> {
        if self.peek() != Some(b'"') {
            return Err(self.unexpected(expected));
        }
        let key = self.string()?;
        self.state = State::ObjectValue;
        Ok(Event::Key(key))
    }

    fn open(&mut self, container: Container) -> Result<Event<'a>, Error> {
        if self.parents.len() + usize::from(self.container.is_some()) >= MAX_DEPTH {
            return Err(self.error(ErrorKind::TooDeep));
        }
        self.pos += 1;
        if let Some(parent) = self.container.replace(container) {
            self.parents.push(parent);
        }
        Ok(match container {
            Container::Array => {
                self.state = State::ArrayFirst;
                Event::ArrayStart
            }
            Container::Object => {
                self.state = State::ObjectFirst;
                Event::ObjectStart
            }
        })
    }

    fn close(&mut self, container: Container) -> Result<Option<Event<'a>>, Error> {
        self.pos += 1;
        assert_eq!(self.container, Some(container));
        self.container = self.parents.pop();
        self.after_value();
        Ok(Some(match container {
            Container::Array => Event::ArrayEnd,
            Container::Object => Event::ObjectEnd,
        }))
    }

    fn after_value(&mut self) {
        self.state = match self.container {
            None => State::Done,
            Some(Container::Array) => State::ArrayNext,
            Some(Container::Object) => State::ObjectNext,
        };
    }

    /// Reads a string starting at its opening quote and validates every
    /// escape, so that decoding later cannot fail.
    fn string(&mut self) -> Result<Str<'a>, Error> {
        let bytes = self.text.as_bytes();
        let start = self.pos + 1;
        let mut pos = start;
        let mut escaped = false;
        loop {
            pos = find_special(bytes, pos);
            match bytes.get(pos) {
                Some(b'"') => break,
                Some(b'\\') => {
                    escaped = true;
                    pos = validate_escape(bytes, pos)?;
                }
                Some(_) => {
                    return Err(Error::at(ErrorKind::ControlCharacter, bytes, pos));
                }
                None => {
                    return Err(Error::at(ErrorKind::UnexpectedEnd, bytes, pos));
                }
            }
        }
        self.pos = pos + 1;
        // Both ends are ASCII quotes, so the slice is on character boundaries.
        let raw = self.text.get(start..pos).unwrap_or_default();
        Ok(Str { raw, escaped })
    }

    /// Reads `-? (0 | [1-9][0-9]*) (. [0-9]+)? ([eE] [+-]? [0-9]+)?`.
    fn number(&mut self) -> Result<Number<'a>, Error> {
        let bytes = self.text.as_bytes();
        let start = self.pos;
        let mut pos = start;
        let invalid = |offset| Error::at(ErrorKind::InvalidNumber, bytes, offset);
        if bytes.get(pos) == Some(&b'-') {
            pos += 1;
        }
        match bytes.get(pos) {
            Some(b'0') => pos += 1,
            Some(b'1'..=b'9') => pos = skip_digits(bytes, pos),
            _ => return Err(invalid(pos)),
        }
        if bytes.get(pos) == Some(&b'.') {
            pos += 1;
            if !bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                return Err(invalid(pos));
            }
            pos = skip_digits(bytes, pos);
        }
        if matches!(bytes.get(pos), Some(b'e' | b'E')) {
            pos += 1;
            if matches!(bytes.get(pos), Some(b'+' | b'-')) {
                pos += 1;
            }
            if !bytes.get(pos).is_some_and(u8::is_ascii_digit) {
                return Err(invalid(pos));
            }
            pos = skip_digits(bytes, pos);
        }
        // A number directly followed by a letter or digit (`01`, `1x`) is one
        // malformed token, not a number and then garbage.
        if bytes.get(pos).is_some_and(|b| b.is_ascii_alphanumeric()) {
            return Err(invalid(pos));
        }
        self.pos = pos;
        Ok(Number {
            lexeme: self.text.get(start..pos).unwrap_or_default(),
        })
    }

    fn literal(&mut self, word: &str, event: Event<'a>) -> Result<Event<'a>, Error> {
        let rest = self.text.as_bytes().get(self.pos..).unwrap_or_default();
        let matched = rest.iter().zip(word.as_bytes()).take_while(|(a, b)| a == b).count();
        if matched < word.len() {
            let kind = if matched == rest.len() {
                ErrorKind::UnexpectedEnd
            } else {
                ErrorKind::Unexpected {
                    expected: Expected::Value,
                }
            };
            return Err(Error::at(kind, self.text.as_bytes(), self.pos + matched));
        }
        if rest.get(word.len()).is_some_and(|b| b.is_ascii_alphanumeric()) {
            return Err(self.error(ErrorKind::Unexpected {
                expected: Expected::Value,
            }));
        }
        self.pos += word.len();
        Ok(event)
    }

    fn skip_whitespace(&mut self) {
        let bytes = self.text.as_bytes();
        while matches!(bytes.get(self.pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn error(&self, kind: ErrorKind) -> Error {
        Error::at(kind, self.text.as_bytes(), self.pos)
    }

    fn unexpected(&self, expected: Expected) -> Error {
        let kind = if self.pos == self.text.len() {
            ErrorKind::UnexpectedEnd
        } else {
            ErrorKind::Unexpected { expected }
        };
        self.error(kind)
    }
}

fn skip_digits(bytes: &[u8], mut pos: usize) -> usize {
    while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
        pos += 1;
    }
    pos
}

/// Validates the escape that starts at the backslash at `pos`. Returns the
/// position after it.
fn validate_escape(bytes: &[u8], pos: usize) -> Result<usize, Error> {
    match bytes.get(pos + 1) {
        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => Ok(pos + 2),
        Some(b'u') => {
            let unit = hex4(bytes, pos + 2)?;
            match unit {
                0xD800..=0xDBFF => {
                    let low = (bytes.get(pos + 6) == Some(&b'\\') && bytes.get(pos + 7) == Some(&b'u'))
                        .then(|| hex4(bytes, pos + 8))
                        .transpose()?;
                    match low {
                        Some(0xDC00..=0xDFFF) => Ok(pos + 12),
                        _ => Err(Error::at(ErrorKind::LoneSurrogate, bytes, pos)),
                    }
                }
                0xDC00..=0xDFFF => Err(Error::at(ErrorKind::LoneSurrogate, bytes, pos)),
                _ => Ok(pos + 6),
            }
        }
        Some(_) => Err(Error::at(ErrorKind::InvalidEscape, bytes, pos)),
        None => Err(Error::at(ErrorKind::UnexpectedEnd, bytes, pos + 1)),
    }
}

/// The value of the four hex digits at `pos`.
fn hex4(bytes: &[u8], pos: usize) -> Result<u32, Error> {
    let invalid = || Error::at(ErrorKind::InvalidUnicodeEscape, bytes, pos);
    let digits = bytes.get(pos..pos + 4).ok_or_else(invalid)?;
    digits.iter().try_fold(0u32, |value, &digit| {
        let nibble = char::from(digit).to_digit(16).ok_or_else(invalid)?;
        Ok(value << 4 | nibble)
    })
}

/// Decodes a string body that [`Reader`] already validated.
fn unescape(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut pos = 0;
    while pos < bytes.len() {
        let next = bytes[pos..]
            .iter()
            .position(|&b| b == b'\\')
            .map_or(bytes.len(), |i| pos + i);
        out.push_str(raw.get(pos..next).unwrap_or_default());
        pos = next;
        let Some(&kind) = bytes.get(pos + 1) else { break };
        pos += 2;
        let decoded = match kind {
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let unit = hex4(bytes, pos).unwrap_or(0xFFFD);
                pos += 4;
                let code = if (0xD800..=0xDBFF).contains(&unit) {
                    let low = hex4(bytes, pos + 2).unwrap_or(0xDC00);
                    pos += 6;
                    0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00)
                } else {
                    unit
                };
                char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
            }
            other => char::from(other),
        };
        out.push(decoded);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(input: &str) -> Result<Vec<String>, Error> {
        let mut reader = Reader::new(input.as_bytes())?;
        let mut out = Vec::new();
        while let Some(event) = reader.next_event()? {
            out.push(format!("{event:?}"));
        }
        Ok(out)
    }

    fn error(input: &[u8]) -> Error {
        let mut reader = match Reader::new(input) {
            Ok(reader) => reader,
            Err(error) => return error,
        };
        loop {
            match reader.next_event() {
                Ok(Some(_)) => {}
                Ok(None) => panic!("{:?} parsed", String::from_utf8_lossy(input)),
                Err(error) => return error,
            }
        }
    }

    /// Contract (RFC 8259): the reader emits one event for each token of a
    /// nested document, in document order, and skips whitespace. The expected
    /// events are written by hand. Catches a lost container end and an empty
    /// container with no events.
    #[test]
    fn nested_document_events() {
        let got = events(r#" {"a": [1, -2.5e3, true, null], "b": {"c": "d"}, "e": []} "#).unwrap();
        assert_eq!(
            got,
            [
                "ObjectStart",
                "Key(\"a\")",
                "ArrayStart",
                "Number(1)",
                "Number(-2.5e3)",
                "Bool(true)",
                "Null",
                "ArrayEnd",
                "Key(\"b\")",
                "ObjectStart",
                "Key(\"c\")",
                "Str(\"d\")",
                "ObjectEnd",
                "Key(\"e\")",
                "ArrayStart",
                "ArrayEnd",
                "ObjectEnd",
            ]
        );
    }

    /// Contract (`Str`): a string without escapes borrows from the input. An
    /// escaped string decodes every RFC 8259 escape, including a surrogate
    /// pair, and keeps its raw text. Catches a needless allocation and a wrong
    /// surrogate pair.
    #[test]
    fn strings_borrow_unless_escaped() {
        let mut reader = Reader::new(br#"["plain", "a\"b\\c\/\n\u00e9\ud83e\udd80"]"#).unwrap();
        reader.next_event().unwrap();
        let Some(Event::Str(plain)) = reader.next_event().unwrap() else {
            panic!()
        };
        assert!(matches!(plain.decode(), Cow::Borrowed("plain")));
        assert!(plain.is("plain"));
        let Some(Event::Str(escaped)) = reader.next_event().unwrap() else {
            panic!()
        };
        assert_eq!(escaped.decode(), "a\"b\\c/\né🦀");
        assert!(escaped.is("a\"b\\c/\né🦀"));
        assert_eq!(escaped.raw(), r#"a\"b\\c\/\n\u00e9\ud83e\udd80"#);
    }

    /// Contract (`Number`): a number keeps its text. `as_u64` returns `None` for a value out of range, a negative
    /// value, a fraction, and an exponent, and never saturates or rounds. The limit is derived by hand from `u64`.
    /// Catches a saturated conversion, an off-by-one range, and a rounded fraction.
    #[test]
    fn numbers_keep_their_lexeme() {
        let mut reader = Reader::new(b"[18446744073709551615, 18446744073709551616, -1, 1.0, 1e2]").unwrap();
        reader.next_event().unwrap();
        let mut numbers = Vec::new();
        while let Some(Event::Number(n)) = reader.next_event().unwrap() {
            numbers.push(n);
        }
        assert_eq!(numbers[0].as_u64(), Some(u64::MAX));
        assert_eq!(numbers[1].as_u64(), None);
        assert_eq!(numbers[1].lexeme(), "18446744073709551616");
        assert_eq!(
            [numbers[2].as_u64(), numbers[3].as_u64(), numbers[4].as_u64()],
            [None; 3]
        );
    }

    /// Contract: each malformed input fails with the error kind for its
    /// problem, at the byte offset where the problem starts. Expected values
    /// are derived by hand from RFC 8259. Catches an error at the wrong offset
    /// and the wrong expected token.
    #[test]
    fn errors_name_the_problem_and_position() {
        let cases: &[(&[u8], ErrorKind, usize)] = &[
            (b"", ErrorKind::UnexpectedEnd, 0),
            (
                b"[1,]",
                ErrorKind::Unexpected {
                    expected: Expected::Value,
                },
                3,
            ),
            (
                b"{\"a\" 1}",
                ErrorKind::Unexpected {
                    expected: Expected::Colon,
                },
                5,
            ),
            (
                b"{1:2}",
                ErrorKind::Unexpected {
                    expected: Expected::KeyOrObjectEnd,
                },
                1,
            ),
            (
                b"[1 2]",
                ErrorKind::Unexpected {
                    expected: Expected::CommaOrArrayEnd,
                },
                3,
            ),
            (
                b"{} x",
                ErrorKind::Unexpected {
                    expected: Expected::EndOfInput,
                },
                3,
            ),
            (b"01", ErrorKind::InvalidNumber, 1),
            (b"-", ErrorKind::InvalidNumber, 1),
            (b"1.e3", ErrorKind::InvalidNumber, 2),
            (b"\"a\tb\"", ErrorKind::ControlCharacter, 2),
            (b"\"\\x\"", ErrorKind::InvalidEscape, 1),
            (b"\"\\u12G4\"", ErrorKind::InvalidUnicodeEscape, 3),
            (b"\"\\ud800\"", ErrorKind::LoneSurrogate, 1),
            (b"\"\\udc00\"", ErrorKind::LoneSurrogate, 1),
            (b"tru", ErrorKind::UnexpectedEnd, 3),
            (
                b"trUe",
                ErrorKind::Unexpected {
                    expected: Expected::Value,
                },
                2,
            ),
            (
                b"nullx",
                ErrorKind::Unexpected {
                    expected: Expected::Value,
                },
                0,
            ),
            (b"\xEF\xBB\xBF{}", ErrorKind::ByteOrderMark, 0),
            (b"[\"\xff\"]", ErrorKind::InvalidUtf8, 2),
        ];
        for &(input, kind, offset) in cases {
            let error = error(input);
            assert_eq!(
                (error.kind, error.offset),
                (kind, offset),
                "{:?}",
                String::from_utf8_lossy(input)
            );
        }
    }

    /// Contract (`Error::span`, `Error::message`): the span is the whole character at the offset, or an empty range at
    /// the end of the input, and the message has no position. Catches a span cut inside a character, which a diagnostic
    /// cannot slice, and a span past the end of the input. Oracle: by hand, in `["é" é]` the second `é` is bytes 6..8,
    /// `[1 2]` fails at byte 3, `[1,` ends at 3, and `["\xC3` stops after the first byte of a character.
    #[test]
    fn errors_have_a_span_and_a_message() {
        let cases: &[(&[u8], Range<usize>, &str)] = &[
            ("[\"é\" é]".as_bytes(), 6..8, "expected `,` or `]`"),
            (b"[1 2]", 3..4, "expected `,` or `]`"),
            (b"[1,", 3..3, "input ended inside a value"),
            (b"[\"\xC3", 2..3, "input is not valid UTF-8"),
        ];
        for &(input, ref span, message) in cases {
            let error = error(input);
            assert_eq!((error.span(), error.message().as_str()), (span.clone(), message));
        }
        assert_eq!(error(b"[1 2]").to_string(), "expected `,` or `]` at byte 3");
    }

    /// Contract (`MAX_DEPTH`, `MAX_BYTES`): 128 levels parse. The 129th fails with `TooDeep`, and the error stays for
    /// each later call. Input larger than 64 MiB fails with `TooLarge`. Catches an off-by-one depth limit and an
    /// error that clears.
    #[test]
    fn depth_and_size_limits() {
        events(&format!("{}{}", "[".repeat(128), "]".repeat(128))).unwrap();
        let deep = format!("{}{}", "[".repeat(129), "]".repeat(129));
        let mut reader = Reader::new(deep.as_bytes()).unwrap();
        for _ in 0..128 {
            reader.next_event().unwrap();
        }
        assert_eq!(reader.next_event().unwrap_err().kind, ErrorKind::TooDeep);
        assert_eq!(
            reader.next_event().unwrap_err().kind,
            ErrorKind::TooDeep,
            "errors are sticky"
        );
        assert_eq!(
            Reader::new(&vec![b' '; MAX_BYTES + 1]).unwrap_err().kind,
            ErrorKind::TooLarge
        );
    }

    /// Contract (`Reader::skip_value`): skipping a value consumes its whole
    /// subtree, so the next event is the next member. Catches a skip that stops
    /// inside a nested container.
    #[test]
    fn skip_value_consumes_whole_subtrees() {
        let mut reader = Reader::new(br#"{"skip": {"x": [1, {"y": []}]}, "keep": 7}"#).unwrap();
        reader.next_event().unwrap();
        assert_eq!(format!("{:?}", reader.next_event().unwrap()), "Some(Key(\"skip\"))");
        reader.skip_value().unwrap();
        assert_eq!(format!("{:?}", reader.next_event().unwrap()), "Some(Key(\"keep\"))");
        reader.skip_value().unwrap();
        assert_eq!(reader.next_event().unwrap(), Some(Event::ObjectEnd));
        assert_eq!(reader.next_event().unwrap(), None);
    }
}
