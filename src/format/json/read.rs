//! The pull reader, over the tokens of rscodec.

use std::{borrow::Cow, fmt, str};

use rscodec::json::{self, Limits, Profile, Slot, Token, Tokens};
pub use rscodec::json::{Error, ErrorKind};

use crate::format::{MAX_BYTES, MAX_DEPTH};

/// The limits of a document. Its size alone bounds a string, an object, and an array. A number has at most 65,535
/// digits, the highest limit of rscodec.
#[expect(clippy::cast_possible_truncation, reason = "64 MiB fits u32, and 128 fits u16")]
const LIMITS: Limits = Limits {
    input_bytes_max: MAX_BYTES as u32,
    depth_max: MAX_DEPTH as u16,
    string_bytes_max: u32::MAX,
    members_max: u32::MAX,
    elements_max: u32::MAX,
    number_digits_max: u16::MAX,
};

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
/// allocates only for escapes. Equality compares the decoded text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Str<'a>(json::Str<'a>);

impl<'a> Str<'a> {
    /// The text between the quotes, escapes intact.
    pub fn raw(self) -> &'a str {
        self.0.raw()
    }

    /// Whether the raw text contains escapes.
    pub fn is_escaped(self) -> bool {
        self.0.borrowed().is_none()
    }

    /// The decoded text. Borrowed unless the string has escapes.
    pub fn decode(self) -> Cow<'a, str> {
        if let Some(text) = self.0.borrowed() {
            return Cow::Borrowed(text);
        }
        let mut text = vec![0; self.0.len()];
        self.0.decode(&mut text).expect("the buffer has the length of the text");
        Cow::Owned(String::from_utf8(text).expect("a JSON string decodes to UTF-8"))
    }

    /// Whether the decoded text equals `text`. It does not allocate.
    pub fn is(self, text: &str) -> bool {
        self.0 == text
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Number<'a>(&'a str);

impl<'a> Number<'a> {
    /// The exact text of the number.
    pub fn lexeme(self) -> &'a str {
        self.0
    }

    /// The value as a `u64`, if it is an integer in range. A sign, a fraction, or an exponent is no digit, so the
    /// parse refuses each one.
    pub fn as_u64(self) -> Option<u64> {
        self.0.parse().ok()
    }
}

/// A pull parser over one complete JSON document (RFC 8259). After the top-level value, [`Reader::next_event`] checks
/// that only whitespace remains and returns `None`. Parsing never recurses, so hostile input cannot overflow the stack.
#[derive(Debug)]
pub struct Reader<'a> {
    input: &'a [u8],
    tokens: Tokens<'a, Vec<Slot>>,
    offset: usize,
}

impl<'a> Reader<'a> {
    /// A reader over `input`.
    ///
    /// # Errors
    ///
    /// Fails if `input` is larger than [`MAX_BYTES`].
    pub fn new(input: &'a [u8]) -> Result<Self, Error> {
        let tokens = Tokens::new(input, &LIMITS, Profile::RepeatedKeys, vec![Slot::EMPTY; MAX_DEPTH])?;
        Ok(Self {
            input,
            tokens,
            offset: 0,
        })
    }

    /// The end of the last event in the input. The end of a member name is its closing quote, before the `:`.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// The next event, or `None` once the document is complete.
    ///
    /// # Errors
    ///
    /// Fails at the first violation of the grammar, of UTF-8, or of a limit. After an error, every later call returns
    /// the same error.
    pub fn next_event(&mut self) -> Result<Option<Event<'a>>, Error> {
        let Some((at, token)) = self.tokens.next()? else {
            return Ok(None);
        };
        let (event, length) = match token {
            Token::ObjectStart => (Event::ObjectStart, 1),
            Token::ObjectEnd => (Event::ObjectEnd, 1),
            Token::ArrayStart => (Event::ArrayStart, 1),
            Token::ArrayEnd => (Event::ArrayEnd, 1),
            Token::Key(key) => (Event::Key(Str(key)), key.raw().len() + 2),
            Token::Str(text) => (Event::Str(Str(text)), text.raw().len() + 2),
            Token::Number(number) => (Event::Number(Number(number.as_str())), number.as_str().len()),
            Token::Bool(value) => (Event::Bool(value), if value { 4 } else { 5 }),
            Token::Null => (Event::Null, 4),
        };
        self.offset = at + length;
        Ok(Some(event))
    }

    /// Consumes the value that starts with the next event, however deeply nested.
    ///
    /// # Errors
    ///
    /// Fails like [`Reader::next_event`], or with [`ErrorKind::End`] if no value remains.
    pub fn skip_value(&mut self) -> Result<(), Error> {
        let mut depth = 0usize;
        loop {
            match self.next_event()? {
                Some(Event::ObjectStart | Event::ArrayStart) => depth += 1,
                Some(Event::ObjectEnd | Event::ArrayEnd) => depth = depth.saturating_sub(1),
                Some(Event::Key(_)) => continue,
                Some(_) => {}
                None => return Err(Error::new(ErrorKind::End, self.offset)),
            }
            if depth == 0 {
                return Ok(());
            }
        }
    }

    /// The next value as it stands in the input. `None` after an error.
    pub(crate) fn next_raw(&mut self) -> Option<&'a str> {
        let start = self.offset;
        self.skip_value().ok()?;
        let text = str::from_utf8(self.input.get(start..self.offset)?).ok()?;
        Some(text.trim_start_matches([':', ',', ' ', '\t', '\n', '\r']))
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
}

#[cfg(test)]
mod tests {
    use rscodec::json::Limit;

    use super::*;

    /// Contract (`Reader::next_event`, `Reader::offset`): each token gives its event, in document order, and the reader
    /// then stands at its end. A key ends at its closing quote. Catches a token that gives another event, and an offset
    /// that cuts a token or takes a byte after it, which a caller that copies a value would write. Oracle: the events
    /// and the text from one offset to the next, by hand.
    #[test]
    fn each_event_ends_at_its_offset() {
        let text = r#" {"a\"": [1, -2.5e3, true, null] , "é" : {"c": "d\n"}, "e": [false]} "#;
        let mut reader = Reader::new(text.as_bytes()).unwrap();
        let mut got = Vec::new();
        let mut start = 0;
        while let Some(event) = reader.next_event().unwrap() {
            got.push((format!("{event:?}"), text.get(start..reader.offset()).unwrap()));
            start = reader.offset();
        }
        let expected = [
            ("ObjectStart", " {"),
            (r#"Key("a\"")"#, r#""a\"""#),
            ("ArrayStart", ": ["),
            (r#"Number(Number("1"))"#, "1"),
            (r#"Number(Number("-2.5e3"))"#, ", -2.5e3"),
            ("Bool(true)", ", true"),
            ("Null", ", null"),
            ("ArrayEnd", "]"),
            (r#"Key("é")"#, r#" , "é""#),
            ("ObjectStart", " : {"),
            (r#"Key("c")"#, r#""c""#),
            (r#"Str("d\n")"#, r#": "d\n""#),
            ("ObjectEnd", "}"),
            (r#"Key("e")"#, r#", "e""#),
            ("ArrayStart", ": ["),
            ("Bool(false)", "false"),
            ("ArrayEnd", "]"),
            ("ObjectEnd", "}"),
        ];
        assert_eq!(got, expected.map(|(event, text)| (event.to_owned(), text)));
    }

    /// Contract (`Str`): a string without escapes borrows from the input. An escaped string decodes, compares by its
    /// decoded text, and keeps its raw text. Catches a needless allocation, a cut text, and a comparison of raw text.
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

    /// Contract (`MAX_DEPTH`, `MAX_BYTES`): 128 levels parse. The 129th fails, and the error stays for each later call.
    /// Input larger than 64 MiB fails. Catches an off-by-one depth limit and an error that clears.
    #[test]
    fn depth_and_size_limits() {
        let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
        Reader::new(nested(128).as_bytes()).unwrap().skip_value().unwrap();
        let deep = nested(129);
        let mut reader = Reader::new(deep.as_bytes()).unwrap();
        for _ in 0..2 {
            let error = reader.skip_value().unwrap_err();
            assert_eq!((error.kind(), error.offset()), (ErrorKind::Limit(Limit::Depth), 128));
        }
        let large = Reader::new(&vec![b' '; MAX_BYTES + 1]).unwrap_err();
        assert_eq!(large.kind(), ErrorKind::Limit(Limit::InputBytes));
    }

    /// Contract (`Reader::skip_value`, `Reader::next_raw`): each consumes the whole subtree of a value, so the next
    /// event is the next member, and the raw text is the value alone, as written. Catches a skip that stops inside a
    /// nested container, and a raw text with a separator.
    #[test]
    fn a_skipped_value_is_its_whole_subtree() {
        let mut reader =
            Reader::new(br#"{"skip": {"x": [1, {"y": []}]}, "raw" : [ {"a": 1} , 2 ] , "keep": 7}"#).unwrap();
        reader.next_event().unwrap();
        assert_eq!(reader.next_key().unwrap().unwrap(), "skip");
        reader.skip_value().unwrap();
        assert_eq!(reader.next_key().unwrap().unwrap(), "raw");
        assert_eq!(reader.next_raw().unwrap(), r#"[ {"a": 1} , 2 ]"#);
        assert_eq!(reader.next_key().unwrap().unwrap(), "keep");
        assert_eq!(reader.next_raw().unwrap(), "7");
        assert_eq!(reader.next_event().unwrap(), Some(Event::ObjectEnd));
        assert_eq!(reader.next_event().unwrap(), None);
    }
}
