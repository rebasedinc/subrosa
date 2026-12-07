//! The client side of an HTTP/2 connection (RFC 9113), with the priorities of RFC 9218.
//!
//! The engine does no I/O. [`Connection::receive`] takes bytes from the server and gives each event to a sink.
//! [`Connection::transmit`] gives the bytes to send. The body of a request goes in DATA frames within the send windows
//! of its stream and of the connection. Consumption reopens each stream's receive window ([`Connection::consumed`]).
//! Slow consumers affect their own streams, and all buffers remain bounded.

use super::{
    Body, Fields, SEND,
    hpack::{self, Indexing},
};

/// The connection preface of a client (RFC 9113, Section 3.4), before its first SETTINGS frame.
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// The largest frame payload that subrosa takes.
const FRAME: u32 = 65_536;

/// The largest frame payload that the server takes before its `SETTINGS_MAX_FRAME_SIZE` arrives.
const INITIAL_FRAME: usize = 16_384;

/// The largest flow-control window (RFC 9113, Section 6.9.1).
const WINDOW: i64 = (1 << 31) - 1;

/// The largest stream identifier.
const LAST_STREAM: u32 = (1 << 31) - 1;

/// An error code of RFC 9113, Section 7.
pub mod code {
    /// A rule of the protocol is broken.
    pub const PROTOCOL_ERROR: u32 = 0x1;
    /// A flow-control window is passed.
    pub const FLOW_CONTROL_ERROR: u32 = 0x3;
    /// A frame has a size that its type does not allow.
    pub const FRAME_SIZE_ERROR: u32 = 0x6;
    /// The server did not process the stream, so a retry is safe.
    pub const REFUSED_STREAM: u32 = 0x7;
    /// The stream is no longer needed.
    pub const CANCEL: u32 = 0x8;
    /// A header block does not decode, so the compression state is lost.
    pub const COMPRESSION_ERROR: u32 = 0x9;
    /// The peer uses more resources than subrosa allows.
    pub const ENHANCE_YOUR_CALM: u32 = 0xb;
}

/// The frame types (RFC 9113, Section 6, and RFC 9218, Section 7.1).
const DATA: u8 = 0x0;
const HEADERS: u8 = 0x1;
const PRIORITY: u8 = 0x2;
const RST_STREAM: u8 = 0x3;
const SETTINGS: u8 = 0x4;
const PUSH_PROMISE: u8 = 0x5;
const PING: u8 = 0x6;
const GOAWAY: u8 = 0x7;
const WINDOW_UPDATE: u8 = 0x8;
const CONTINUATION: u8 = 0x9;

/// The frame flags.
const END_STREAM: u8 = 0x1;
const ACK: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const PADDED: u8 = 0x8;
const PRIORITY_FLAG: u8 = 0x20;

/// The settings of a connection that subrosa sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// The receive window of each stream: `SETTINGS_INITIAL_WINDOW_SIZE`.
    pub stream_window: u32,
    /// The receive window of the connection.
    pub connection_window: u32,
    /// The largest header list of a response: `SETTINGS_MAX_HEADER_LIST_SIZE`, also the bound of a header block.
    pub header_list: u32,
}

/// Why a connection ended. subrosa sent the server GOAWAY with `code`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The error code of RFC 9113, Section 7.
    pub code: u32,
    /// The rule that the server broke.
    pub rule: &'static str,
}

/// What the server sent.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// The final response head of a stream. An informational head (1xx) gives no event.
    Head {
        /// The stream.
        stream: u32,
        /// The status code.
        status: u16,
        /// The fields after `:status`.
        fields: &'a Fields,
    },
    /// Bytes of the body of a stream. The consumer gives their count to [`Connection::consumed`] once it takes them.
    Data {
        /// The stream.
        stream: u32,
        /// The bytes.
        bytes: &'a [u8],
    },
    /// The response of a stream is complete.
    End {
        /// The stream.
        stream: u32,
    },
    /// A stream ended before its response did. `REFUSED_STREAM` means the server does not process the request,
    /// including streams above GOAWAY's last stream. Retrying on another connection is safe.
    Reset {
        /// The stream.
        stream: u32,
        /// The error code: of the server, or `PROTOCOL_ERROR` for a response that breaks a rule.
        code: u32,
    },
    /// The server sends no more responses after stream `last`.
    GoAway {
        /// The last stream that the server can process.
        last: u32,
        /// The error code.
        code: u32,
    },
}

/// A stream that subrosa opened and whose response did not end.
#[derive(Debug)]
struct Stream {
    id: u32,
    /// The status of the final response head, once it came.
    status: Option<u16>,
    /// The `content-length` of the response, or `u64::MAX` for none.
    length: u64,
    /// The body bytes so far.
    received: u64,
    /// What the server may still send on the stream.
    window: i64,
    /// What the server may still send on the stream for subrosa: its own window, which only overflow checks.
    send: i64,
    /// Bytes given to the consumer and not taken yet.
    held: u64,
    /// Bytes taken and not released yet.
    taken: u64,
    /// The body of the request, and the count of its bytes that went out, until its last byte goes.
    body: Option<(super::upload::Payload, usize)>,
}

/// The client side of one HTTP/2 connection.
#[derive(Debug)]
pub struct Connection {
    config: Config,
    encoder: hpack::Encoder,
    decoder: hpack::Decoder,
    /// Each open stream, by identifier.
    streams: Vec<Stream>,
    next: u32,
    /// The settings of the server that subrosa uses.
    max_streams: usize,
    max_frame: usize,
    initial_send: i64,
    /// What the server may still send on the connection, and what the consumer took that subrosa did not release.
    window: i64,
    taken: u64,
    /// What subrosa may still send on the connection: only overflow checks it.
    send: i64,
    /// The server sent its first SETTINGS frame.
    settled: bool,
    /// The last stream that a GOAWAY of the server allows.
    last: Option<u32>,
    /// The error that ended the connection.
    failed: Option<Error>,
    /// The stream, the END_STREAM flag, and the bytes of a header block that waits for CONTINUATION frames.
    block: Option<(u32, bool)>,
    fragment: Vec<u8>,
    fields: Fields,
    /// The bytes of a frame that did not arrive whole.
    partial: Vec<u8>,
    out: Vec<u8>,
}

impl Connection {
    /// A connection with the settings `config`. Its preface is the first output. A connection window below the
    /// initial 65,535 bytes is 65,535, because a window grows only.
    #[must_use]
    pub fn new(mut config: Config) -> Self {
        config.connection_window = config.connection_window.max(65_535);
        let mut connection = Self {
            config,
            encoder: hpack::Encoder::default(),
            decoder: hpack::Decoder::new(hpack::INITIAL, config.header_list as usize),
            streams: Vec::new(),
            next: 1,
            max_streams: 100,
            max_frame: INITIAL_FRAME,
            initial_send: 65_535,
            window: i64::from(config.connection_window),
            taken: 0,
            send: 65_535,
            settled: false,
            last: None,
            failed: None,
            block: None,
            fragment: Vec::new(),
            fields: Fields::default(),
            partial: Vec::new(),
            out: PREFACE.to_vec(),
        };
        // ENABLE_PUSH 0, INITIAL_WINDOW_SIZE, MAX_FRAME_SIZE, MAX_HEADER_LIST_SIZE, and NO_RFC7540_PRIORITIES 1.
        let mut settings = Vec::with_capacity(30);
        for (id, value) in [
            (0x2, 0),
            (0x4, config.stream_window),
            (0x5, FRAME),
            (0x6, config.header_list),
            (0x9, 1),
        ] {
            settings.extend_from_slice(&u16::to_be_bytes(id));
            settings.extend_from_slice(&u32::to_be_bytes(value));
        }
        connection.frame(SETTINGS, 0, 0, &settings);
        let more = config.connection_window.saturating_sub(65_535);
        if more > 0 {
            connection.frame(WINDOW_UPDATE, 0, 0, &more.to_be_bytes());
        }
        connection
    }

    /// Opens a stream for the request head `fields`: `:method`, `:scheme`, `:authority`, and `:path`, then the
    /// others, such as `priority` (RFC 9218). A request with no `body` ends with its head. `None` when the server allows
    /// no more streams now, or after a GOAWAY or an error, or when the identifiers run out.
    pub fn request(&mut self, fields: &[(&[u8], &[u8], Indexing)], body: Option<Body>) -> Option<u32> {
        self.start(fields, body.map(Into::into))
    }

    pub(super) fn start(
        &mut self,
        fields: &[(&[u8], &[u8], Indexing)],
        body: Option<super::upload::Payload>,
    ) -> Option<u32> {
        if self.failed.is_some() || self.last.is_some() || self.streams.len() >= self.max_streams {
            return None;
        }
        let id = self.next;
        if id > LAST_STREAM {
            return None;
        }
        self.next = id + 2;
        let mut block = Vec::new();
        self.encoder.encode(fields, &mut block);
        let end = if body.is_none() { END_STREAM } else { 0 };
        let mut chunks = block.chunks(self.max_frame).peekable();
        let mut kind = HEADERS;
        while let Some(chunk) = chunks.next() {
            let mut flags = if kind == HEADERS { end } else { 0 };
            if chunks.peek().is_none() {
                flags |= END_HEADERS;
            }
            self.frame(kind, flags, id, chunk);
            kind = CONTINUATION;
        }
        if block.is_empty() {
            self.frame(HEADERS, end | END_HEADERS, id, &[]);
        }
        self.streams.push(Stream {
            id,
            status: None,
            length: u64::MAX,
            received: 0,
            window: i64::from(self.config.stream_window),
            send: self.initial_send,
            held: 0,
            taken: 0,
            body: body.map(|body| (body, 0)),
        });
        Some(id)
    }

    /// Ends stream `stream`, whose response subrosa no longer needs, and releases the bytes that its consumer held.
    pub fn cancel(&mut self, stream: u32) {
        if let Some(at) = self.find(stream) {
            self.remove(at);
            self.frame(RST_STREAM, 0, stream, &code::CANCEL.to_be_bytes());
        }
    }

    /// The consumer took `count` bytes of stream `stream`. Each window opens again once half of it is taken. A count
    /// for a stream that ended, reset, or that subrosa cancelled changes nothing: its bytes went back when it closed.
    pub fn consumed(&mut self, stream: u32, count: u64) {
        let Some(at) = self.find(stream) else {
            return;
        };
        let s = &mut self.streams[at];
        let count = count.min(s.held);
        s.held -= count;
        s.taken += count;
        if s.taken >= u64::from(self.config.stream_window) / 2 {
            let taken = std::mem::take(&mut s.taken);
            s.window += i64::try_from(taken).unwrap_or(WINDOW);
            self.frame(
                WINDOW_UPDATE,
                0,
                stream,
                &u32::try_from(taken).unwrap_or(0).to_be_bytes(),
            );
        }
        self.release(count);
    }

    /// The streams that subrosa may still open now. None once the stream identifiers run out (RFC 9113, Section 5.1.1), so
    /// the service opens another connection.
    #[must_use]
    pub fn capacity(&self) -> usize {
        match (self.failed, self.last) {
            (None, None) if self.next <= LAST_STREAM => self.max_streams.saturating_sub(self.streams.len()),
            _ => 0,
        }
    }

    /// Moves the bytes to send to the end of `buffer`, with at most 16 KiB of the bodies of requests. Gives the
    /// count of the bytes of the bodies.
    pub fn transmit(&mut self, buffer: &mut Vec<u8>) -> usize {
        let sent = self.bodies();
        match buffer.is_empty() {
            true => std::mem::swap(buffer, &mut self.out),
            false => buffer.append(&mut self.out),
        }
        sent
    }

    /// Writes the DATA frames of the bodies of the open streams, in the order of the streams, with at most [`SEND`]
    /// bytes in all (RFC 9113, Sections 6.1 and 6.9). Each frame stays within the send window of its stream, the send
    /// window of the connection, and the frame size of the server. The last frame of a body has END_STREAM. Gives the
    /// count of the bytes of the bodies.
    fn bodies(&mut self) -> usize {
        let mut budget = SEND;
        let mut at = 0;
        while let Some(s) = self.streams.get(at) {
            let Some((body, sent)) = &s.body else {
                at += 1;
                continue;
            };
            let room = usize::try_from(s.send.min(self.send)).unwrap_or(0);
            let size = (body.len() - sent).min(room).min(self.max_frame).min(budget);
            let last = sent + size == body.len();
            // An empty frame goes only to end a body.
            if size == 0 && !last {
                at += 1;
                continue;
            }
            let (id, body, start) = (s.id, body.clone(), *sent);
            let length = body.len();
            let Some(size) = body.part(start, size, |bytes| {
                let flags = if start + bytes.len() == length { END_STREAM } else { 0 };
                self.frame(DATA, flags, id, bytes);
            }) else {
                at += 1;
                continue;
            };
            let last = start + size == length;
            let spent = i64::try_from(size).unwrap_or(WINDOW);
            self.send -= spent;
            budget -= size;
            let s = &mut self.streams[at];
            s.send -= spent;
            s.body = (!last).then_some((body, start + size));
        }
        SEND - budget
    }

    /// Reads `bytes` from the server and gives each event to `sink`, in order.
    ///
    /// # Errors
    ///
    /// The [`Error`] of a broken rule of the connection. subrosa then sends GOAWAY, and the connection takes no more bytes.
    pub fn receive(&mut self, mut bytes: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if !self.partial.is_empty() {
            // Complete the header of the frame that did not arrive whole, then the frame.
            let mut partial = std::mem::take(&mut self.partial);
            fill(&mut partial, &mut bytes, 9);
            if partial.len() >= 9 {
                self.check_size(&partial)?;
                let length = frame_length(&partial);
                fill(&mut partial, &mut bytes, length);
            }
            if partial.len() < 9 || partial.len() < frame_length(&partial) {
                self.partial = partial;
                return Ok(());
            }
            self.frames(&partial, sink)?;
        }
        let used = self.frames(bytes, sink)?;
        self.partial.extend_from_slice(&bytes[used..]);
        Ok(())
    }

    /// Reads each whole frame of `bytes`, and returns the count of bytes that they hold.
    fn frames(&mut self, bytes: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<usize, Error> {
        let mut at = 0;
        while let Some(header) = bytes.get(at..at + 9) {
            self.check_size(header)?;
            let end = at + frame_length(header);
            let Some(frame) = bytes.get(at..end) else {
                break;
            };
            if let Err(error) = self.frame_in(frame, sink) {
                return Err(self.fail(error));
            }
            at = end;
        }
        Ok(at)
    }

    /// Fails when the frame header at the start of `bytes` gives a payload above the largest that subrosa takes.
    fn check_size(&mut self, bytes: &[u8]) -> Result<(), Error> {
        match bytes.len() >= 9 && frame_length(bytes) - 9 > FRAME as usize {
            true => Err(self.fail(Error {
                code: code::FRAME_SIZE_ERROR,
                rule: "a frame is larger than SETTINGS_MAX_FRAME_SIZE",
            })),
            false => Ok(()),
        }
    }

    fn frame_in(&mut self, frame: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        let (kind, flags) = (frame[3], frame[4]);
        let stream = u32::from_be_bytes([frame[5], frame[6], frame[7], frame[8]]) & LAST_STREAM;
        let payload = &frame[9..];
        if !self.settled && kind != SETTINGS {
            return Err(protocol("the first frame of the server is not SETTINGS"));
        }
        if let Some((open, _)) = self.block
            && (kind != CONTINUATION || stream != open)
        {
            return Err(protocol("a header block is not followed by its CONTINUATION"));
        }
        match kind {
            DATA => self.data(stream, flags, payload, sink),
            HEADERS => self.headers(stream, flags, payload, sink),
            CONTINUATION => match self.block {
                Some(_) => self.fragment_in(stream, flags, payload, sink),
                None => Err(protocol("a CONTINUATION frame follows no header block")),
            },
            SETTINGS => self.settings(stream, flags, payload),
            PING => match (stream, payload.len()) {
                (0, 8) => {
                    if flags & ACK == 0 {
                        self.frame(PING, ACK, 0, payload);
                    }
                    Ok(())
                }
                (0, _) => Err(size("a PING frame does not hold 8 bytes")),
                _ => Err(protocol("a PING frame names a stream")),
            },
            GOAWAY => self.goaway(stream, payload, sink),
            RST_STREAM => self.reset(stream, payload, sink),
            WINDOW_UPDATE => self.window_update(stream, payload, sink),
            PUSH_PROMISE => Err(protocol("the server pushes, and subrosa turned push off")),
            PRIORITY if payload.len() != 5 => {
                self.stream_error(stream, sink);
                Ok(())
            }
            // PRIORITY, PRIORITY_UPDATE, and each unknown type carry nothing that a client needs.
            _ => Ok(()),
        }
    }

    fn data(&mut self, stream: u32, flags: u8, payload: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        let length = i64::try_from(payload.len()).unwrap_or(WINDOW);
        if stream == 0 {
            return Err(protocol("a DATA frame names no stream"));
        }
        self.window -= length;
        if self.window < 0 {
            return Err(flow("DATA passes the window of the connection"));
        }
        let body = unpadded(flags, payload)?;
        let Some(at) = self.find(stream) else {
            // A stream that subrosa reset or that ended: its bytes go back at once.
            self.release(payload.len() as u64);
            return match stream < self.next {
                true => Ok(()),
                false => Err(protocol("a DATA frame names a stream that subrosa did not open")),
            };
        };
        let s = &mut self.streams[at];
        s.window -= length;
        if s.window < 0 {
            return Err(flow("DATA passes the window of its stream"));
        }
        // The padding is released at once, the body when the consumer takes it.
        let padding = (payload.len() - body.len()) as u64;
        s.taken += padding;
        s.received += body.len() as u64;
        s.held += body.len() as u64;
        let invalid = s.status.is_none() || s.received > s.length;
        self.release(padding);
        if invalid {
            self.stream_error(stream, sink);
            return Ok(());
        }
        if !body.is_empty() {
            sink(Event::Data { stream, bytes: body });
        }
        if flags & END_STREAM != 0 {
            self.end(stream, sink);
        } else {
            self.consumed(stream, 0);
        }
        Ok(())
    }

    fn headers(
        &mut self,
        stream: u32,
        flags: u8,
        payload: &[u8],
        sink: &mut impl FnMut(Event<'_>),
    ) -> Result<(), Error> {
        if stream == 0 {
            return Err(protocol("a HEADERS frame names no stream"));
        }
        if stream >= self.next {
            return Err(protocol("a HEADERS frame names a stream that subrosa did not open"));
        }
        let mut block = unpadded(flags, payload)?;
        if flags & PRIORITY_FLAG != 0 {
            block = block
                .get(5..)
                .ok_or(size("a HEADERS frame is shorter than its priority"))?;
        }
        self.fragment.clear();
        self.block = Some((stream, flags & END_STREAM != 0));
        self.fragment_in(stream, flags, block, sink)
    }

    /// Adds a fragment of a header block, and reads the block once it ends.
    fn fragment_in(
        &mut self,
        stream: u32,
        flags: u8,
        bytes: &[u8],
        sink: &mut impl FnMut(Event<'_>),
    ) -> Result<(), Error> {
        if self.fragment.len() + bytes.len() > self.config.header_list as usize {
            return Err(Error {
                code: code::ENHANCE_YOUR_CALM,
                rule: "a header block is larger than SETTINGS_MAX_HEADER_LIST_SIZE",
            });
        }
        self.fragment.extend_from_slice(bytes);
        if flags & END_HEADERS == 0 {
            return Ok(());
        }
        let Some((_, end)) = self.block.take() else {
            return Ok(());
        };
        let fields = &mut self.fields;
        fields.clear();
        let mut status = None;
        let mut malformed = false;
        let decoded = self.decoder.decode(&self.fragment, &mut |name, value| {
            match name.strip_prefix(b":") {
                Some(b"status") if status.is_none() && fields.ends.is_empty() => {
                    status = std::str::from_utf8(value)
                        .ok()
                        .filter(|text| text.len() == 3)
                        .and_then(|text| text.parse().ok());
                    malformed |= status.is_none();
                }
                Some(_) => malformed = true,
                // A field name in upper case and a field of the connection are malformed in HTTP/2.
                None => {
                    malformed |= name.iter().any(u8::is_ascii_uppercase)
                        || matches!(
                            name,
                            b"connection" | b"keep-alive" | b"proxy-connection" | b"transfer-encoding" | b"upgrade"
                        );
                    fields.push(name, value);
                }
            }
        });
        if decoded.is_err() {
            return Err(Error {
                code: code::COMPRESSION_ERROR,
                rule: "a header block does not decode within SETTINGS_MAX_HEADER_LIST_SIZE",
            });
        }
        // The block of a stream that subrosa reset still kept the table of the decoder right.
        let Some(at) = self.find(stream) else {
            return Ok(());
        };
        let before = self.streams[at].status;
        match (before, status) {
            // Trailers: subrosa reads no field of them.
            (Some(_), None) if end && !malformed => self.end(stream, sink),
            (None, Some(100..=199)) if status != Some(101) && !end && !malformed => {}
            (None, Some(code @ 200..=999)) if !malformed => {
                // A 204 or a 304 has no body, also when it gives a `content-length` (RFC 9110, Section 8.6).
                let length = match (code, self.fields.get(b"content-length")) {
                    (204 | 304, _) => Some(0),
                    (_, Some(value)) => parse_length(value),
                    (_, None) => Some(u64::MAX),
                };
                let Some(length) = length else {
                    self.stream_error(stream, sink);
                    return Ok(());
                };
                let s = &mut self.streams[at];
                (s.status, s.length) = (Some(code), length);
                sink(Event::Head {
                    stream,
                    status: code,
                    fields: &self.fields,
                });
                if end {
                    self.end(stream, sink);
                }
            }
            _ => self.stream_error(stream, sink),
        }
        Ok(())
    }

    fn settings(&mut self, stream: u32, flags: u8, payload: &[u8]) -> Result<(), Error> {
        if stream != 0 {
            return Err(protocol("a SETTINGS frame names a stream"));
        }
        if flags & ACK != 0 {
            return match payload.is_empty() {
                true => Ok(()),
                false => Err(size("a SETTINGS acknowledgment holds a payload")),
            };
        }
        if !payload.len().is_multiple_of(6) {
            return Err(size("a SETTINGS frame is not a list of 6-byte settings"));
        }
        for setting in payload.chunks(6) {
            let id = u16::from_be_bytes([setting[0], setting[1]]);
            let value = u32::from_be_bytes([setting[2], setting[3], setting[4], setting[5]]);
            match id {
                0x1 => self.encoder.limit(value as usize),
                0x2 if value != 0 => return Err(protocol("the server sets SETTINGS_ENABLE_PUSH")),
                0x3 => self.max_streams = value as usize,
                0x4 => {
                    let value = i64::from(value);
                    if value > WINDOW {
                        return Err(flow("SETTINGS_INITIAL_WINDOW_SIZE is above 2^31-1"));
                    }
                    for s in &mut self.streams {
                        s.send += value - self.initial_send;
                        if s.send > WINDOW {
                            return Err(flow("a stream window passes 2^31-1"));
                        }
                    }
                    self.initial_send = value;
                }
                0x5 if !(16_384..=16_777_215).contains(&value) => {
                    return Err(protocol("SETTINGS_MAX_FRAME_SIZE is out of range"));
                }
                0x5 => self.max_frame = value as usize,
                _ => {}
            }
        }
        self.settled = true;
        self.frame(SETTINGS, ACK, 0, &[]);
        Ok(())
    }

    fn goaway(&mut self, stream: u32, payload: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        if stream != 0 {
            return Err(protocol("a GOAWAY frame names a stream"));
        }
        let (Some(last), Some(code)) = (payload.get(..4), payload.get(4..8)) else {
            return Err(size("a GOAWAY frame is shorter than 8 bytes"));
        };
        let last = u32::from_be_bytes([last[0], last[1], last[2], last[3]]) & LAST_STREAM;
        let code = u32::from_be_bytes([code[0], code[1], code[2], code[3]]);
        self.last = Some(self.last.map_or(last, |before| before.min(last)));
        sink(Event::GoAway { last, code });
        let refused: Vec<u32> = self.streams.iter().map(|s| s.id).filter(|&id| id > last).collect();
        for id in refused {
            if let Some(at) = self.find(id) {
                self.remove(at);
            }
            sink(Event::Reset {
                stream: id,
                code: code::REFUSED_STREAM,
            });
        }
        Ok(())
    }

    fn reset(&mut self, stream: u32, payload: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        let code = match payload {
            &[a, b, c, d] => u32::from_be_bytes([a, b, c, d]),
            _ => return Err(size("a RST_STREAM frame does not hold 4 bytes")),
        };
        if stream == 0 || stream >= self.next {
            return Err(protocol("a RST_STREAM frame names a stream that subrosa did not open"));
        }
        if let Some(at) = self.find(stream) {
            self.remove(at);
            sink(Event::Reset { stream, code });
        }
        Ok(())
    }

    fn window_update(&mut self, stream: u32, payload: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        let increment = match payload {
            &[a, b, c, d] => i64::from(u32::from_be_bytes([a, b, c, d]) & LAST_STREAM),
            _ => return Err(size("a WINDOW_UPDATE frame does not hold 4 bytes")),
        };
        match stream {
            0 if increment == 0 => Err(protocol("a WINDOW_UPDATE of the connection adds 0")),
            0 => {
                self.send += increment;
                match self.send > WINDOW {
                    true => Err(flow("the window of the connection passes 2^31-1")),
                    false => Ok(()),
                }
            }
            _ if stream >= self.next => Err(protocol(
                "a WINDOW_UPDATE frame names a stream that subrosa did not open",
            )),
            _ => {
                if let Some(at) = self.find(stream) {
                    self.streams[at].send += increment;
                    if increment == 0 || self.streams[at].send > WINDOW {
                        self.stream_error(stream, sink);
                    }
                }
                Ok(())
            }
        }
    }

    /// Ends stream `stream` whole, after its last body byte. A body shorter than its `content-length` is an error. A
    /// response that ends before the body of its request went out resets the stream with CANCEL, so the server waits
    /// for no more of it (RFC 9113, Section 8.1).
    fn end(&mut self, stream: u32, sink: &mut impl FnMut(Event<'_>)) {
        let Some(at) = self.find(stream) else {
            return;
        };
        let s = &self.streams[at];
        if s.length != u64::MAX && s.received != s.length {
            self.stream_error(stream, sink);
            return;
        }
        if s.body.is_some() {
            self.frame(RST_STREAM, 0, stream, &code::CANCEL.to_be_bytes());
        }
        self.remove(at);
        sink(Event::End { stream });
    }

    /// Resets a stream whose response breaks a rule, and tells its consumer.
    fn stream_error(&mut self, stream: u32, sink: &mut impl FnMut(Event<'_>)) {
        if let Some(at) = self.find(stream) {
            self.remove(at);
            self.frame(RST_STREAM, 0, stream, &code::PROTOCOL_ERROR.to_be_bytes());
            sink(Event::Reset {
                stream,
                code: code::PROTOCOL_ERROR,
            });
        }
    }

    /// Releases `count` bytes of the receive window of the connection, once half of the window is taken.
    fn release(&mut self, count: u64) {
        self.taken += count;
        if self.taken >= u64::from(self.config.connection_window) / 2 {
            let taken = std::mem::take(&mut self.taken);
            self.window += i64::try_from(taken).unwrap_or(WINDOW);
            self.frame(WINDOW_UPDATE, 0, 0, &u32::try_from(taken).unwrap_or(0).to_be_bytes());
        }
    }

    /// Ends the connection with `error`: GOAWAY with no stream processed, as subrosa takes no stream of the server.
    fn fail(&mut self, error: Error) -> Error {
        if self.failed.is_none() {
            let mut payload = [0; 8];
            payload[4..].copy_from_slice(&error.code.to_be_bytes());
            self.frame(GOAWAY, 0, 0, &payload);
            self.failed = Some(error);
        }
        error
    }

    /// Closes the stream at `at`. Each byte that it holds goes back to the window of the connection.
    fn remove(&mut self, at: usize) {
        let removed = self.streams.remove(at);
        self.release(removed.held);
    }

    fn find(&self, stream: u32) -> Option<usize> {
        self.streams.binary_search_by_key(&stream, |s| s.id).ok()
    }

    fn frame(&mut self, kind: u8, flags: u8, stream: u32, payload: &[u8]) {
        let length = u32::try_from(payload.len()).unwrap_or(0).to_be_bytes();
        self.out.extend_from_slice(&length[1..]);
        self.out.extend_from_slice(&[kind, flags]);
        self.out.extend_from_slice(&stream.to_be_bytes());
        self.out.extend_from_slice(payload);
    }
}

/// Moves bytes from the start of `bytes` to `partial` until `partial` holds `to` bytes.
fn fill(partial: &mut Vec<u8>, bytes: &mut &[u8], to: usize) {
    let take = to.saturating_sub(partial.len()).min(bytes.len());
    partial.extend_from_slice(&bytes[..take]);
    *bytes = &bytes[take..];
}

/// The length of the frame whose header starts `bytes`, with its header.
fn frame_length(bytes: &[u8]) -> usize {
    9 + usize::from_be_bytes([0, 0, 0, 0, 0, bytes[0], bytes[1], bytes[2]])
}

/// The payload without its padding (RFC 9113, Section 6.1).
fn unpadded(flags: u8, payload: &[u8]) -> Result<&[u8], Error> {
    if flags & PADDED == 0 {
        return Ok(payload);
    }
    let (&pad, rest) = payload.split_first().ok_or(size("a padded frame has no pad length"))?;
    match rest.len().checked_sub(usize::from(pad)) {
        Some(end) => Ok(&rest[..end]),
        None => Err(protocol("the padding is longer than the frame")),
    }
}

/// A `content-length`: decimal digits alone.
fn parse_length(value: &[u8]) -> Option<u64> {
    match value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        true => None,
        false => std::str::from_utf8(value).ok()?.parse().ok(),
    }
}

const fn protocol(rule: &'static str) -> Error {
    Error {
        code: code::PROTOCOL_ERROR,
        rule,
    }
}

const fn flow(rule: &'static str) -> Error {
    Error {
        code: code::FLOW_CONTROL_ERROR,
        rule,
    }
}

const fn size(rule: &'static str) -> Error {
    Error {
        code: code::FRAME_SIZE_ERROR,
        rule,
    }
}

#[cfg(test)]
mod tests;
