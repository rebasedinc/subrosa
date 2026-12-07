//! The client side of an HTTP/1.1 connection (RFC 9112).
//!
//! The engine does no I/O. [`Connection::request`] writes a request that [`Connection::transmit`] gives to send: its
//! head, then its body, at most 16 KiB at a time.
//! [`Connection::receive`] takes the bytes of the server and gives the head, the body, and the end of the response to
//! a sink. A body byte goes to the sink from the bytes that came, with no copy. One request is in flight at a time:
//! subrosa does not pipeline. A 2xx CONNECT response opens a proxy tunnel. All bytes after its head belong to the tunnel,
//! delivered as body bytes until close.

use std::io::Write as _;

use super::{Fields, SEND};

/// Why a connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The rule that the server or the request broke.
    pub rule: &'static str,
}

/// What the server sent.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// The final response head. An informational head (1xx) gives no event.
    Head {
        /// The status code.
        status: u16,
        /// The fields.
        fields: &'a Fields,
    },
    /// Bytes of the body.
    Data(&'a [u8]),
    /// The response is complete.
    End,
}

/// How the body of a response ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Body {
    /// After this count of bytes.
    Length(u64),
    /// At the last chunk, then its trailer section.
    Chunked(Chunk),
    /// When the server closes the connection.
    Close,
}

/// Where a chunked body is (RFC 9112, Section 7.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Chunk {
    /// At a chunk-size line.
    Size,
    /// Inside the data of a chunk, with this count of bytes left.
    Data(u64),
    /// At the CRLF after the data of a chunk.
    End,
    /// Inside the trailer section, after the last chunk.
    Trailers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// No request is in flight.
    Idle,
    /// A request is in flight, and its response head did not end.
    Head,
    /// The body of the response.
    Body(Body),
    /// The connection can carry no more requests.
    Closed,
}

/// The client side of one HTTP/1.1 connection.
#[derive(Debug)]
pub struct Connection {
    state: State,
    /// The largest response head, also the largest line of a chunked body.
    bound: usize,
    /// The connection stays open after the response.
    keep: bool,
    /// The request in flight is a CONNECT.
    connect: bool,
    /// The bytes of a head or of a line that did not arrive whole.
    partial: Vec<u8>,
    fields: Fields,
    out: Vec<u8>,
    /// The body of the request in flight, and the count of its bytes that went out, until its last byte goes.
    body: Option<(super::upload::Payload, usize)>,
    failed: Option<Error>,
}

impl Connection {
    /// A connection whose response heads have at most `bound` bytes.
    #[must_use]
    pub fn new(bound: usize) -> Self {
        Self {
            state: State::Idle,
            bound,
            keep: true,
            connect: false,
            partial: Vec::new(),
            fields: Fields::default(),
            out: Vec::new(),
            body: None,
            failed: None,
        }
    }

    /// Writes the request of `fields`: `:method`, `:authority`, and `:path` give the request line and `Host`, and
    /// each other field follows. `:scheme` and each other pseudo-field are left out. A `body` gives its
    /// `content-length`, and its bytes follow the head (RFC 9112, Section 6). A `PUT` with no body gives
    /// `content-length: 0`.
    ///
    /// # Errors
    ///
    /// A request is in flight, the connection closed, or a field holds CR, LF, or NUL, which would end it early.
    pub fn request(&mut self, fields: &[(&[u8], &[u8])], body: Option<super::Body>) -> Result<(), Error> {
        self.start(fields, body.map(Into::into))
    }

    pub(super) fn start(
        &mut self,
        fields: &[(&[u8], &[u8])],
        body: Option<super::upload::Payload>,
    ) -> Result<(), Error> {
        if self.state != State::Idle {
            return Err(Error {
                rule: "a request is in flight, or the connection closed",
            });
        }
        if (fields.iter()).any(|(name, value)| {
            [name, value]
                .iter()
                .any(|text| text.iter().any(|b| b"\r\n\0".contains(b)))
        }) {
            return Err(Error {
                rule: "a request field holds CR, LF, or NUL",
            });
        }
        let pseudo = |wanted: &[u8]| {
            fields
                .iter()
                .find(|&&(name, _)| name == wanted)
                .map_or(&b""[..], |&(_, value)| value)
        };
        for part in [
            pseudo(b":method"),
            b" ",
            pseudo(b":path"),
            b" HTTP/1.1\r\nhost: ",
            pseudo(b":authority"),
            b"\r\n",
        ] {
            self.out.extend_from_slice(part);
        }
        for &(name, value) in fields.iter().filter(|(name, _)| !name.starts_with(b":")) {
            for part in [name, b": ", value, b"\r\n"] {
                self.out.extend_from_slice(part);
            }
        }
        // A PUT with no body has content of 0 bytes (RFC 9110, Section 8.6), and a server can refuse one with no length.
        let length = match (&body, pseudo(b":method")) {
            (Some(body), _) => Some(body.len()),
            (None, b"PUT") => Some(0),
            (None, _) => None,
        };
        if let Some(length) = length {
            // A write to a `Vec` cannot fail.
            write!(self.out, "content-length: {length}\r\n").unwrap_or_default();
        }
        self.out.extend_from_slice(b"\r\n");
        self.connect = pseudo(b":method") == b"CONNECT";
        self.state = State::Head;
        self.body = body.map(|body| (body, 0));
        Ok(())
    }

    /// Whether the connection can carry another request: no request is in flight, and the last response kept it open.
    #[must_use]
    pub fn idle(&self) -> bool {
        self.state == State::Idle
    }

    /// Moves the bytes to send to the end of `buffer`: the head, then at most 16 KiB of the body. Gives the
    /// count of the bytes of the body.
    pub fn transmit(&mut self, buffer: &mut Vec<u8>) -> usize {
        match buffer.is_empty() {
            true => std::mem::swap(buffer, &mut self.out),
            false => buffer.append(&mut self.out),
        }
        let Some((body, sent)) = &mut self.body else {
            return 0;
        };
        let count = body
            .part(*sent, SEND, |bytes| buffer.extend_from_slice(bytes))
            .unwrap_or(0);
        *sent += count;
        if *sent == body.len() {
            self.body = None;
        }
        count
    }

    /// Reads `bytes` from the server and gives each event to `sink`, in order.
    ///
    /// # Errors
    ///
    /// The [`Error`] of a broken rule. The connection then takes no more bytes.
    pub fn receive(&mut self, mut bytes: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        while !bytes.is_empty() {
            let result = match self.state {
                State::Head => self.head(&mut bytes, sink),
                State::Body(body) => self.body(body, &mut bytes, sink),
                State::Idle | State::Closed => Err(Error {
                    rule: "the server sent bytes that no request asked for",
                }),
            };
            if let Err(error) = result {
                self.failed = Some(error);
                (self.state, self.body) = (State::Closed, None);
                return Err(error);
            }
        }
        Ok(())
    }

    /// The server closed the connection. A body that ends with the connection ends here.
    ///
    /// # Errors
    ///
    /// The connection closed inside a response that has a length or chunks.
    pub fn closed(&mut self, sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        let state = std::mem::replace(&mut self.state, State::Closed);
        match (state, self.failed) {
            (_, Some(error)) => Err(error),
            (State::Body(Body::Close), None) => {
                sink(Event::End);
                Ok(())
            }
            (State::Idle | State::Closed, None) => Ok(()),
            (State::Head | State::Body(_), None) => {
                let error = Error {
                    rule: "the connection closed inside a response",
                };
                self.failed = Some(error);
                Err(error)
            }
        }
    }

    /// Reads the response head, once its empty line came.
    fn head(&mut self, bytes: &mut &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        let Some(head) = self.line(bytes, b"\r\n\r\n")? else {
            return Ok(());
        };
        let mut lines = head
            .split(|&byte| byte == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line));
        // `HTTP/1.x`, a space, three digits, then a space and a reason, or nothing.
        let status_line = lines.next().unwrap_or_default();
        let (eleven, rest) = match (
            status_line.strip_prefix(b"HTTP/1.1 "),
            status_line.strip_prefix(b"HTTP/1.0 "),
        ) {
            (Some(rest), _) => (true, rest),
            (_, Some(rest)) => (false, rest),
            _ => {
                return Err(Error {
                    rule: "the status line is not `HTTP/1.x NNN`",
                });
            }
        };
        let status = match (rest.get(..3), rest.get(3)) {
            (Some(digits), None | Some(b' ')) if digits.iter().all(u8::is_ascii_digit) => digits
                .iter()
                .fold(0, |status, &digit| status * 10 + u16::from(digit - b'0')),
            _ => {
                return Err(Error {
                    rule: "the status line is not `HTTP/1.x NNN`",
                });
            }
        };
        if status < 100 || status == 101 {
            return Err(Error {
                rule: "the status is out of range, or an upgrade that subrosa did not ask for",
            });
        }
        self.fields.clear();
        for line in lines.filter(|line| !line.is_empty()) {
            let Some(colon) = line.iter().position(|&byte| byte == b':') else {
                return Err(Error {
                    rule: "a field line has no colon",
                });
            };
            let (name, value) = (&line[..colon], &line[colon + 1..]);
            if name.is_empty() || !name.iter().all(|&byte| is_token(byte)) {
                // This also rejects a folded line (obs-fold), which starts with a space or a tab.
                return Err(Error {
                    rule: "a field name is not a token",
                });
            }
            let value = value.trim_ascii();
            if value.iter().any(|&byte| byte == 0 || byte == b'\r') {
                return Err(Error {
                    rule: "a field value holds NUL or CR",
                });
            }
            self.fields.push(&name.to_ascii_lowercase(), value);
        }
        if (100..=199).contains(&status) {
            return Ok(());
        }
        let has = |name: &[u8], word: &[u8]| {
            (self.fields.iter())
                .filter(|&(field, _)| field == name)
                .flat_map(|(_, value)| value.split(|&byte| byte == b','))
                .any(|item| item.trim_ascii().eq_ignore_ascii_case(word))
        };
        self.keep = match eleven {
            true => !has(b"connection", b"close"),
            false => has(b"connection", b"keep-alive"),
        };
        let coded = self.fields.get(b"transfer-encoding").is_some();
        let chunked = (self.fields.iter())
            .filter(|&(field, _)| field == b"transfer-encoding")
            .flat_map(|(_, value)| value.split(|&byte| byte == b','))
            .last()
            .is_some_and(|coding| coding.trim_ascii().eq_ignore_ascii_case(b"chunked"));
        let body = match (status, coded) {
            // A tunnel ignores Content-Length and Transfer-Encoding (RFC 9110, Section 9.3.6).
            (200..=299, _) if self.connect => Body::Close,
            (204 | 304, _) => Body::Length(0),
            // Transfer-Encoding overrides Content-Length, and the connection then closes (RFC 9112, Section 6.3).
            (_, true) => {
                self.keep &= self.fields.get(b"content-length").is_none();
                match chunked {
                    true => Body::Chunked(Chunk::Size),
                    false => Body::Close,
                }
            }
            (_, false) => match self.length()? {
                Some(length) => Body::Length(length),
                None => Body::Close,
            },
        };
        sink(Event::Head {
            status,
            fields: &self.fields,
        });
        self.state = State::Body(body);
        if body == Body::Length(0) {
            self.end(sink);
        }
        Ok(())
    }

    /// The `content-length` of the response: each of its values, which must all be the same count.
    fn length(&self) -> Result<Option<u64>, Error> {
        let mut length = None;
        for value in (self.fields.iter())
            .filter(|&(name, _)| name == b"content-length")
            .flat_map(|(_, value)| value.split(|&byte| byte == b','))
        {
            let value = value.trim_ascii();
            let count = (!value.is_empty() && value.iter().all(u8::is_ascii_digit))
                .then(|| std::str::from_utf8(value).ok()?.parse::<u64>().ok())
                .flatten()
                .ok_or(Error {
                    rule: "a content-length is not a count",
                })?;
            if length.is_some_and(|length| length != count) {
                return Err(Error {
                    rule: "two content-length values differ",
                });
            }
            length = Some(count);
        }
        Ok(length)
    }

    fn body(&mut self, body: Body, bytes: &mut &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        match body {
            Body::Close => {
                sink(Event::Data(bytes));
                *bytes = &[];
            }
            Body::Length(left) => {
                let (data, rest) = bytes.split_at(usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len()));
                sink(Event::Data(data));
                *bytes = rest;
                let left = left - data.len() as u64;
                self.state = State::Body(Body::Length(left));
                if left == 0 {
                    self.end(sink);
                }
            }
            Body::Chunked(Chunk::Data(left)) => {
                let (data, rest) = bytes.split_at(usize::try_from(left).unwrap_or(usize::MAX).min(bytes.len()));
                sink(Event::Data(data));
                *bytes = rest;
                let left = left - data.len() as u64;
                self.state = State::Body(Body::Chunked(if left == 0 { Chunk::End } else { Chunk::Data(left) }));
            }
            Body::Chunked(Chunk::End) => {
                // Exactly CRLF, checked as each byte comes.
                let want = b"\r\n".get(self.partial.len()..).unwrap_or_default();
                let take = want.len().min(bytes.len());
                if bytes[..take] != want[..take] {
                    return Err(Error {
                        rule: "the data of a chunk does not end with CRLF",
                    });
                }
                self.partial.extend_from_slice(&bytes[..take]);
                *bytes = &bytes[take..];
                if self.partial.len() == 2 {
                    self.partial.clear();
                    self.state = State::Body(Body::Chunked(Chunk::Size));
                }
            }
            Body::Chunked(Chunk::Size) => {
                let Some(line) = self.line(bytes, b"\r\n")? else {
                    return Ok(());
                };
                // The size in hex, then each chunk extension, which subrosa ignores.
                let digits = line.iter().take_while(|byte| byte.is_ascii_hexdigit()).count();
                let size = (1..=15)
                    .contains(&digits)
                    .then(|| u64::from_str_radix(std::str::from_utf8(&line[..digits]).ok()?, 16).ok())
                    .flatten()
                    .filter(|_| matches!(line.get(digits), Some(b';' | b'\r' | b' ' | b'\t')))
                    .ok_or(Error {
                        rule: "a chunk size is not hex digits",
                    })?;
                self.state = State::Body(Body::Chunked(match size {
                    0 => Chunk::Trailers,
                    size => Chunk::Data(size),
                }));
            }
            Body::Chunked(Chunk::Trailers) => {
                // The trailer section ends with an empty line. subrosa reads no trailer field.
                let Some(line) = self.line(bytes, b"\r\n")? else {
                    return Ok(());
                };
                if line == b"\r\n" {
                    self.end(sink);
                }
            }
        }
        Ok(())
    }

    /// Ends the response. The connection takes the next request, or closes. A response that ends before the body of
    /// its request went out closes it, and the rest of the body stays (RFC 9112, Section 9.5).
    fn end(&mut self, sink: &mut impl FnMut(Event<'_>)) {
        self.keep &= self.body.take().is_none();
        self.state = match self.keep {
            true => State::Idle,
            false => State::Closed,
        };
        sink(Event::End);
    }

    /// The bytes up to and with the first `end`, from what waited in `partial` and then `bytes`, and moves `bytes`
    /// past them. `None` when `end` did not come yet: the bytes then wait in `partial`.
    fn line(&mut self, bytes: &mut &[u8], end: &[u8]) -> Result<Option<Vec<u8>>, Error> {
        // An end that starts in the last bytes of `partial`, then one inside `bytes`.
        let from = self.partial.len().saturating_sub(end.len() - 1);
        let straddles = (from..self.partial.len()).find_map(|start| {
            let (head, tail) = end.split_at(self.partial.len() - start);
            (self.partial[start..] == *head && bytes.starts_with(tail)).then_some(tail.len())
        });
        let found =
            straddles.or_else(|| (bytes.windows(end.len()).position(|window| window == end)).map(|at| at + end.len()));
        let take = found.unwrap_or(bytes.len());
        if self.partial.len() + take > self.bound {
            return Err(Error {
                rule: "a response head or a line is larger than its bound",
            });
        }
        self.partial.extend_from_slice(&bytes[..take]);
        *bytes = &bytes[take..];
        Ok(found.map(|_| std::mem::take(&mut self.partial)))
    }
}

/// A byte of a token (RFC 9110, Section 5.6.2).
fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

#[cfg(test)]
mod tests;
