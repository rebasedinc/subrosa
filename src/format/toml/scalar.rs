//! Strings, numbers, and date-times.

use std::borrow::Cow;

use super::{Date, Datetime, Error, ErrorKind, Offset, Time, Value, parse::Parser};

impl<'a> Parser<'a> {
    /// `"..."`: escapes decoded. Borrowed when there are none.
    pub(super) fn basic_string(&mut self) -> Result<Cow<'a, str>, Error> {
        let open = self.pos;
        self.pos += 1;
        let mut text = Text::new(self.pos);
        loop {
            match self.peek() {
                Some(b'"') => {
                    let value = text.finish(self.text, self.pos);
                    self.pos += 1;
                    return Ok(value);
                }
                Some(b'\\') => {
                    let decoded = self.escape()?;
                    text.replace(self.text, self.pos - decoded.1, decoded.0, self.pos);
                }
                Some(b'\n' | b'\r') | None => {
                    return Err(self.error(ErrorKind::UnterminatedString, open, self.pos));
                }
                Some(byte) => self.plain_chars(byte)?,
            }
        }
    }

    /// `"""..."""`: a newline directly after the opening delimiter is dropped,
    /// and CRLF becomes LF. A backslash at the end of a line removes the line
    /// break and all whitespace after it.
    pub(super) fn ml_basic_string(&mut self) -> Result<Cow<'a, str>, Error> {
        let open = self.pos;
        self.pos += 3;
        self.skip_first_newline();
        let mut text = Text::new(self.pos);
        loop {
            match self.peek() {
                Some(b'"') => {
                    if let Some(value) = self.close_ml(&mut text, b'"')? {
                        return Ok(value);
                    }
                }
                Some(b'\\') => {
                    let backslash = self.pos;
                    if self.line_ending_backslash() {
                        text.remove(self.text, backslash, self.pos);
                    } else {
                        let decoded = self.escape()?;
                        text.replace(self.text, self.pos - decoded.1, decoded.0, self.pos);
                    }
                }
                Some(b'\r') => self.crlf(&mut text)?,
                Some(b'\n') => self.pos += 1,
                None => return Err(self.error(ErrorKind::UnterminatedString, open, self.pos)),
                Some(byte) => self.plain_chars(byte)?,
            }
        }
    }

    /// `'...'`: no escapes, always borrowed.
    pub(super) fn literal_string(&mut self) -> Result<Cow<'a, str>, Error> {
        let open = self.pos;
        self.pos += 1;
        let start = self.pos;
        loop {
            match self.peek() {
                Some(b'\'') => {
                    let value = self.text.get(start..self.pos).unwrap_or_default();
                    self.pos += 1;
                    return Ok(Cow::Borrowed(value));
                }
                Some(b'\n' | b'\r') | None => {
                    return Err(self.error(ErrorKind::UnterminatedString, open, self.pos));
                }
                Some(byte) => self.plain_chars(byte)?,
            }
        }
    }

    /// `'''...'''`: no escapes. A newline directly after the opening delimiter
    /// is dropped, and CRLF becomes LF.
    pub(super) fn ml_literal_string(&mut self) -> Result<Cow<'a, str>, Error> {
        let open = self.pos;
        self.pos += 3;
        self.skip_first_newline();
        let mut text = Text::new(self.pos);
        loop {
            match self.peek() {
                Some(b'\'') => {
                    if let Some(value) = self.close_ml(&mut text, b'\'')? {
                        return Ok(value);
                    }
                }
                Some(b'\r') => self.crlf(&mut text)?,
                Some(b'\n') => self.pos += 1,
                None => return Err(self.error(ErrorKind::UnterminatedString, open, self.pos)),
                Some(byte) => self.plain_chars(byte)?,
            }
        }
    }

    /// At a run of `quote`s inside a multi-line string. Three to five end the
    /// string, and up to two of them are content. Fewer than three are content.
    fn close_ml(&mut self, text: &mut Text<'a>, quote: u8) -> Result<Option<Cow<'a, str>>, Error> {
        let run = self.bytes[self.pos..].iter().take_while(|&&b| b == quote).count();
        if run < 3 {
            self.pos += run;
            return Ok(None);
        }
        if run > 5 {
            return Err(self.error(
                ErrorKind::Unexpected {
                    expected: "at most five closing quotes",
                },
                self.pos + 5,
                self.pos + run,
            ));
        }
        let content_end = self.pos + run - 3;
        let value = text.finish(self.text, content_end);
        self.pos += run;
        Ok(Some(value))
    }

    fn skip_first_newline(&mut self) {
        self.pos += self.newline_len(self.pos).unwrap_or(0);
    }

    /// CRLF inside a multi-line string, stored as LF.
    fn crlf(&mut self, text: &mut Text<'a>) -> Result<(), Error> {
        if self.newline_len(self.pos).is_none() {
            return Err(self.error(ErrorKind::BareCarriageReturn, self.pos, self.pos + 1));
        }
        text.replace(self.text, self.pos, '\n', self.pos + 2);
        self.pos += 2;
        Ok(())
    }

    /// A `\` followed by optional whitespace and a line ending: consumes it
    /// and every following space, tab, and line ending.
    fn line_ending_backslash(&mut self) -> bool {
        let mut pos = self.pos + 1;
        while matches!(self.bytes.get(pos), Some(b' ' | b'\t')) {
            pos += 1;
        }
        let Some(newline) = self.newline_len(pos) else {
            return false;
        };
        pos += newline;
        loop {
            if matches!(self.bytes.get(pos), Some(b' ' | b'\t')) {
                pos += 1;
            } else if let Some(newline) = self.newline_len(pos) {
                pos += newline;
            } else {
                break;
            }
        }
        self.pos = pos;
        true
    }

    /// Decodes the escape at the backslash under the cursor. Returns the
    /// character and the length of the escape, and leaves the cursor after it.
    fn escape(&mut self) -> Result<(char, usize), Error> {
        let start = self.pos;
        let simple = match self.bytes.get(start + 1) {
            Some(b'b') => Some('\u{8}'),
            Some(b't') => Some('\t'),
            Some(b'n') => Some('\n'),
            Some(b'f') => Some('\u{c}'),
            Some(b'r') => Some('\r'),
            Some(b'e') => Some('\u{1b}'),
            Some(b'"') => Some('"'),
            Some(b'\\') => Some('\\'),
            _ => None,
        };
        if let Some(decoded) = simple {
            self.pos += 2;
            return Ok((decoded, 2));
        }
        let digits = match self.bytes.get(start + 1) {
            Some(b'x') => 2,
            Some(b'u') => 4,
            Some(b'U') => 8,
            // The span covers the whole character after the backslash.
            Some(&next) => return Err(self.error(ErrorKind::InvalidEscape, start, start + 1 + utf8_len(next))),
            None => return Err(self.error(ErrorKind::UnexpectedEnd, start, self.bytes.len())),
        };
        let len = 2 + digits;
        let code = self
            .bytes
            .get(start + 2..start + len)
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .and_then(char::from_u32)
            .ok_or_else(|| {
                // The span covers the hex digits and the whole first character that is not one.
                let rest = &self.bytes[start + 2..];
                let hex = rest
                    .iter()
                    .take(digits)
                    .take_while(|byte| byte.is_ascii_hexdigit())
                    .count();
                let end = match rest.get(hex) {
                    Some(&next) if hex < digits => start + 2 + hex + utf8_len(next),
                    _ => start + 2 + hex,
                };
                self.error(ErrorKind::InvalidEscape, start, end)
            })?;
        self.pos += len;
        Ok((code, len))
    }

    /// Accepts string content from `byte`, which ends no string here, up to the
    /// next quote, backslash, or control character. A control character other
    /// than tab is an error.
    fn plain_chars(&mut self, byte: u8) -> Result<(), Error> {
        if byte.is_ascii_control() && byte != b'\t' {
            return Err(self.error(ErrorKind::ControlCharacter, self.pos, self.pos + 1));
        }
        let plain = |b: &&u8| !(b.is_ascii_control() || matches!(b, b'"' | b'\'' | b'\\'));
        self.pos += 1 + self.bytes[self.pos + 1..].iter().take_while(plain).count();
        Ok(())
    }

    /// An integer, float, or date-time. Its shape decides the kind.
    pub(super) fn number_or_datetime(&mut self) -> Result<Value<'a>, Error> {
        let start = self.pos;
        let mut end = self.token_end(start);
        // `1979-05-27 07:32:00`: a space may separate a date from its time.
        if end - start == 10
            && is_date(&self.bytes[start..end])
            && self.bytes.get(end) == Some(&b' ')
            && self
                .bytes
                .get(end + 1..end + 3)
                .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
            && self.bytes.get(end + 3) == Some(&b':')
        {
            end = self.token_end(end + 1);
        }
        let token = self.text.get(start..end).unwrap_or_default();
        self.pos = end;
        let bytes = token.as_bytes();
        let is_time = bytes.len() >= 3 && bytes[..2].iter().all(u8::is_ascii_digit) && bytes[2] == b':';
        if (bytes.len() >= 10 && is_date(&bytes[..10])) || is_time {
            datetime(bytes)
                .map(Value::Datetime)
                .ok_or_else(|| self.error(ErrorKind::InvalidDatetime, start, end))
        } else {
            number(token).map_err(|kind| self.error(kind, start, end))
        }
    }

    fn token_end(&self, start: usize) -> usize {
        start
            + self.bytes[start..]
                .iter()
                .take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'.' | b':'))
                .count()
    }
}

/// String content being read: borrowed from the source until the first
/// escape or normalization, then copied into an owned buffer.
struct Text<'a> {
    owned: Option<String>,
    /// Where the not-yet-copied run of source text starts.
    run: usize,
    marker: std::marker::PhantomData<&'a str>,
}

impl<'a> Text<'a> {
    fn new(start: usize) -> Self {
        Self {
            owned: None,
            run: start,
            marker: std::marker::PhantomData,
        }
    }

    /// Replaces `source[from..to]` with `with`.
    fn replace(&mut self, source: &'a str, from: usize, with: char, to: usize) {
        let owned = self.owned.get_or_insert_with(String::new);
        owned.push_str(source.get(self.run..from).unwrap_or_default());
        owned.push(with);
        self.run = to;
    }

    /// Removes `source[from..to]`.
    fn remove(&mut self, source: &'a str, from: usize, to: usize) {
        let owned = self.owned.get_or_insert_with(String::new);
        owned.push_str(source.get(self.run..from).unwrap_or_default());
        self.run = to;
    }

    fn finish(&mut self, source: &'a str, end: usize) -> Cow<'a, str> {
        let rest = source.get(self.run..end).unwrap_or_default();
        match self.owned.take() {
            Some(mut owned) => {
                owned.push_str(rest);
                Cow::Owned(owned)
            }
            None => Cow::Borrowed(rest),
        }
    }
}

fn utf8_len(first: u8) -> usize {
    match first {
        0xf0.. => 4,
        0xe0.. => 3,
        0xc0.. => 2,
        _ => 1,
    }
}

fn is_date(bytes: &[u8]) -> bool {
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 || i == 7 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
}

/// An integer or float, per TOML's grammar.
fn number(token: &str) -> Result<Value<'static>, ErrorKind> {
    let (negative, body) = match token.as_bytes().first() {
        Some(b'+') => (false, token.get(1..).unwrap_or_default()),
        Some(b'-') => (true, token.get(1..).unwrap_or_default()),
        _ => (false, token),
    };
    let signed = body.len() != token.len();
    match body {
        "inf" => return Ok(Value::Float(if negative { f64::NEG_INFINITY } else { f64::INFINITY })),
        "nan" => return Ok(Value::Float(if negative { -f64::NAN } else { f64::NAN })),
        _ => {}
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = body.strip_prefix(prefix) {
            if signed || !digits_with_underscores(digits, |b| char::from(b).is_digit(radix)) {
                return Err(ErrorKind::InvalidNumber);
            }
            return i64::from_str_radix(&without_underscores(digits), radix)
                .map(Value::Integer)
                .map_err(|_| ErrorKind::IntegerOverflow);
        }
    }

    // [int] [. frac] [e exp]
    let (int, rest) = split_digits(body);
    if !digits_with_underscores(int, |b| b.is_ascii_digit()) || (int.len() > 1 && int.starts_with('0')) {
        return Err(ErrorKind::InvalidNumber);
    }
    let mut rest = rest;
    let mut is_float = false;
    if let Some(after) = rest.strip_prefix('.') {
        let (fraction, after) = split_digits(after);
        if !digits_with_underscores(fraction, |b| b.is_ascii_digit()) {
            return Err(ErrorKind::InvalidNumber);
        }
        rest = after;
        is_float = true;
    }
    if let Some(after) = rest.strip_prefix(['e', 'E']) {
        let after = after.strip_prefix(['+', '-']).unwrap_or(after);
        let (exponent, after) = split_digits(after);
        if !digits_with_underscores(exponent, |b| b.is_ascii_digit()) {
            return Err(ErrorKind::InvalidNumber);
        }
        rest = after;
        is_float = true;
    }
    if !rest.is_empty() {
        return Err(ErrorKind::InvalidNumber);
    }
    let cleaned = without_underscores(token);
    if is_float {
        cleaned.parse().map(Value::Float).map_err(|_| ErrorKind::InvalidNumber)
    } else {
        cleaned
            .parse()
            .map(Value::Integer)
            .map_err(|_| ErrorKind::IntegerOverflow)
    }
}

fn without_underscores(token: &str) -> Cow<'_, str> {
    if token.contains('_') {
        Cow::Owned(token.replace('_', ""))
    } else {
        Cow::Borrowed(token)
    }
}

/// Splits off the leading run of digits and underscores.
fn split_digits(text: &str) -> (&str, &str) {
    let len = text.bytes().take_while(|&b| b.is_ascii_digit() || b == b'_').count();
    text.split_at(len)
}

/// One or more digits, with each underscore between two digits.
fn digits_with_underscores(text: &str, is_digit: impl Fn(u8) -> bool) -> bool {
    let bytes = text.as_bytes();
    !bytes.is_empty()
        && bytes.iter().enumerate().all(|(i, &b)| {
            if b == b'_' {
                i > 0 && i + 1 < bytes.len() && is_digit(bytes[i - 1]) && is_digit(bytes[i + 1])
            } else {
                is_digit(b)
            }
        })
}

/// Any of TOML's four date-time forms.
pub(super) fn datetime(bytes: &[u8]) -> Option<Datetime> {
    let mut rest = bytes;
    let mut value = Datetime {
        date: None,
        time: None,
        offset: None,
    };
    if bytes.len() >= 10 && is_date(&bytes[..10]) {
        let date = Date {
            year: u16::try_from(digits(&bytes[0..4])?).ok()?,
            month: u8::try_from(digits(&bytes[5..7])?).ok()?,
            day: u8::try_from(digits(&bytes[8..10])?).ok()?,
        };
        if !(1..=12).contains(&date.month) || date.day == 0 || date.day > days_in_month(date.year, date.month) {
            return None;
        }
        value.date = Some(date);
        rest = &bytes[10..];
        if rest.is_empty() {
            return Some(value);
        }
        if !matches!(rest[0], b'T' | b't' | b' ') {
            return None;
        }
        rest = &rest[1..];
    }
    let (time, after) = time(rest)?;
    value.time = Some(time);
    rest = after;
    if value.date.is_some() && !rest.is_empty() {
        value.offset = Some(match rest[0] {
            b'Z' | b'z' => {
                rest = &rest[1..];
                Offset::Z
            }
            b'+' | b'-' if rest.len() >= 6 && rest[3] == b':' => {
                let hours = digits(&rest[1..3])?;
                let minutes = digits(&rest[4..6])?;
                if hours > 23 || minutes > 59 {
                    return None;
                }
                let total = i16::try_from(hours * 60 + minutes).ok()?;
                let offset = if rest[0] == b'-' { -total } else { total };
                rest = &rest[6..];
                Offset::Minutes(offset)
            }
            _ => return None,
        });
    }
    rest.is_empty().then_some(value)
}

/// `HH:MM[:SS[.fraction]]`. Returns the time and what follows it.
fn time(bytes: &[u8]) -> Option<(Time, &[u8])> {
    if bytes.len() < 5 || bytes[2] != b':' {
        return None;
    }
    let mut time = Time {
        hour: u8::try_from(digits(&bytes[0..2])?).ok()?,
        minute: u8::try_from(digits(&bytes[3..5])?).ok()?,
        second: 0,
        nanosecond: 0,
    };
    let mut rest = &bytes[5..];
    if rest.first() == Some(&b':') {
        time.second = u8::try_from(digits(rest.get(1..3)?)?).ok()?;
        rest = &rest[3..];
        if rest.first() == Some(&b'.') {
            let count = rest[1..].iter().take_while(|b| b.is_ascii_digit()).count();
            if count == 0 {
                return None;
            }
            // Digits beyond nanoseconds are truncated, as TOML requires.
            let kept = &rest[1..1 + count.min(9)];
            let scale = 10u32.pow(u32::try_from(9 - kept.len()).ok()?);
            time.nanosecond = digits(kept)? * scale;
            rest = &rest[1 + count..];
        }
    }
    if time.hour > 23 || time.minute > 59 || time.second > 60 {
        return None;
    }
    Some((time, rest))
}

/// The value of an all-digit slice of at most nine digits.
fn digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes.len() > 9 || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        bytes
            .iter()
            .fold(0, |value, &digit| value * 10 + u32::from(digit - b'0')),
    )
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}
