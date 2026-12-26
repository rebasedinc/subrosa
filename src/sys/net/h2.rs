//! The client side of an HTTP/2 connection (RFC 9113), over the engine of rsnetwork.
//!
//! The engine does no I/O. It checks and writes the frames, and keeps the streams, the flow control, and the
//! compression tables. This module gives it the bytes of the server, and turns its events into the parts of responses.
//! The caller names each request by an ID of its own. [`Connection::transmit`] gives the bytes to send. The window of
//! a stream opens again as its consumer takes the bytes ([`Connection::consumed`]), so a slow consumer holds back only
//! its own response.

use std::{
    mem,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::{NonZeroU64, NonZeroUsize},
};

use rsnetwork::{
    buffer::{Backing, Buffer as _, Lease},
    capacity::Budget,
    drive::{self, Ecn, Endpoint, Inbound, Outbound, Progress, Received, TurnLimits},
    h2::{self, Limits, Message, Role, Settings, frame::ErrorCode},
    hpack::FieldLine,
};

use super::{Fields, SEND, upload::Payload};

/// The largest frame payload that subrosa takes.
const FRAME: u32 = 65_536;

/// The most streams of a connection, above what each registry allows.
const STREAMS: u32 = 1_024;

/// The streams that a connection opens before the settings of its server arrive: the least that RFC 9113, Section 6.5.2,
/// recommends to a server.
const FIRST_STREAMS: u32 = 100;

/// The memory of a connection: its tables, and the one header block that it reads at a time.
const MEMORY: NonZeroU64 = NonZeroU64::new(1 << 20).expect("the budget of a connection is positive");

/// The regions that each queue of the engine holds. Each call of this module empties both queues.
const QUEUE: NonZeroUsize = NonZeroUsize::new(16).expect("a queue has room");

/// The fields that most requests of a connection repeat. Only they go into the compression table. Each other field can
/// hold a secret, so no table keeps it (RFC 7541, Section 7.1.3).
const INDEXED: [&[u8]; 5] = [b":method", b":scheme", b":authority", b"user-agent", b"priority"];

/// The addresses of a received region, which the engine of HTTP/2 does not read.
const ENDPOINT: Endpoint = Endpoint {
    peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
    local: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
    ecn: Ecn::NotEct,
    segment: None,
};

/// The error code of a request that the server did not process, so a retry is safe (RFC 9113, Section 7).
pub const REFUSED_STREAM: u32 = ErrorCode::REFUSED_STREAM.0;

/// The settings of a connection that subrosa sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// The receive window of each stream: `SETTINGS_INITIAL_WINDOW_SIZE`.
    pub stream_window: u32,
    /// The receive window of the connection, at least the initial 65,535 bytes.
    pub connection_window: u32,
    /// The largest header list of a response: `SETTINGS_MAX_HEADER_LIST_SIZE`.
    pub header_list: u32,
}

/// Why a connection ended, or why it does not take a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The rule that the server or the request broke.
    pub rule: &'static str,
}

impl From<drive::Error> for Error {
    fn from(error: drive::Error) -> Self {
        Self { rule: error.reason() }
    }
}

/// What the server sent for a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// The final response head. An informational head (1xx) gives no event.
    Head {
        /// The request.
        id: u64,
        /// The status code.
        status: u16,
        /// The fields after `:status`.
        fields: Fields,
    },
    /// Bytes of the body. The consumer gives their count to [`Connection::consumed`] once it takes them.
    Data {
        /// The request.
        id: u64,
        /// The bytes.
        bytes: Vec<u8>,
    },
    /// The response is complete.
    End {
        /// The request.
        id: u64,
    },
    /// The request ended before its response did. [`REFUSED_STREAM`] means that the server does not process it, also
    /// for a stream above the last one of a GOAWAY. A retry on another connection is then safe.
    Reset {
        /// The request.
        id: u64,
        /// The error code: of the server, or `PROTOCOL_ERROR` for a response that breaks a rule.
        code: u32,
    },
}

/// A request whose response did not end.
#[derive(Debug)]
struct Request {
    id: u64,
    stream: u32,
    /// The body bytes that the `content-length` of the response still promises, once its head gives one.
    left: Option<u64>,
    /// The body bytes that the consumer did not take yet.
    held: u32,
    /// The body of the request, until its last byte goes.
    upload: Option<Upload>,
}

/// The body of a request, which goes to the engine one part at a time.
#[derive(Debug)]
struct Upload {
    payload: Payload,
    /// The bytes that the engine took.
    at: usize,
    /// The engine holds a part until the windows of the server take it.
    waits: bool,
}

/// The client side of one HTTP/2 connection.
#[derive(Debug)]
pub struct Connection {
    engine: h2::Connection,
    inbound: Inbound,
    outbound: Outbound,
    /// The bytes to send.
    out: Vec<u8>,
    /// The body bytes that went into `out`, up to the last transmit.
    sent: u64,
    requests: Vec<Request>,
    /// The streams that the server allows, or none after a GOAWAY.
    allowed: Option<u32>,
}

impl Connection {
    /// A connection with the settings `config`. Its preface is the first output.
    ///
    /// # Errors
    ///
    /// `config` is out of range, or the host has no memory for the tables.
    pub fn new(config: Config) -> Result<Self, Error> {
        let budget = Budget::new(MEMORY);
        let mut outbound = Outbound::new(QUEUE, &budget)?;
        let limits = Limits {
            settings: Settings {
                max_concurrent_streams: STREAMS,
                initial_window_size: config.stream_window,
                max_frame_size: FRAME,
                max_header_list_size: config.header_list,
                ..Settings::INITIAL
            },
            work: 2 * config.header_list as usize,
            encoder_table_bytes: Settings::INITIAL.header_table_size as usize,
            connection_window: config.connection_window,
        };
        let engine = h2::Connection::new(Role::Client, limits, TurnLimits::DEFAULT, &mut outbound, &budget)?;
        let mut connection = Self {
            // The stall check of the client bounds each wait, so the engine needs no clock.
            engine: engine.settings_timeout(None),
            inbound: Inbound::new(QUEUE, &budget)?,
            outbound,
            out: Vec::new(),
            sent: 0,
            requests: Vec::new(),
            allowed: Some(FIRST_STREAMS),
        };
        connection.drain();
        Ok(connection)
    }

    /// Sends request `id` with the head `fields`: `:method`, `:scheme`, `:authority`, and `:path`, then the others, such
    /// as `priority` (RFC 9218). Each [`transmit`](Self::transmit) gives a part of its `body`.
    ///
    /// # Errors
    ///
    /// The connection has no [`capacity`](Self::capacity), or it cannot send the head.
    pub fn request(&mut self, id: u64, fields: &[(&[u8], &[u8])], body: Option<Payload>) -> Result<(), Error> {
        let body = body.filter(|payload| payload.len() > 0);
        let lines = fields.iter().map(|&(name, value)| FieldLine {
            name,
            value,
            never_indexed: !INDEXED.contains(&name),
        });
        // A line grows by less than 32 bytes, and each frame of 16 KiB has a header of 9.
        let text: usize = fields.iter().map(|(name, value)| name.len() + value.len() + 32).sum();
        let region = Backing::from(Vec::with_capacity(text + text / 1_024 + 64));
        let stream = self.engine.open(&mut self.outbound, lines, body.is_none(), region)?;
        self.drain();
        self.requests.push(Request {
            id,
            stream,
            left: None,
            held: 0,
            upload: body.map(|payload| Upload {
                payload,
                at: 0,
                waits: false,
            }),
        });
        Ok(())
    }

    /// The requests whose responses did not end.
    pub fn requests(&self) -> impl ExactSizeIterator<Item = u64> {
        self.requests.iter().map(|request| request.id)
    }

    /// The requests that the connection takes now.
    #[must_use]
    pub fn capacity(&self) -> usize {
        (self.allowed.unwrap_or(0).min(STREAMS) as usize).saturating_sub(self.requests.len())
    }

    /// Ends request `id`, whose response subrosa no longer needs, and releases the bytes that its consumer held.
    pub fn cancel(&mut self, id: u64) {
        if let Some(stream) = self.requests.iter().find(|request| request.id == id).map(|r| r.stream) {
            self.reset(stream, ErrorCode::CANCEL);
            self.remove(stream);
        }
    }

    /// The consumer took `count` body bytes of request `id`. A count for a request that ended changes nothing: its bytes
    /// went back when it ended.
    pub fn consumed(&mut self, id: u64, count: usize) {
        if let Some(request) = self.requests.iter_mut().find(|request| request.id == id) {
            let count = u32::try_from(count).unwrap_or(u32::MAX).min(request.held);
            request.held -= count;
            let stream = request.stream;
            self.release(stream, count);
        }
    }

    /// The bytes that wait for the next [`transmit`](Self::transmit).
    #[must_use]
    pub fn pending(&self) -> usize {
        self.out.len()
    }

    /// Moves the bytes to send to the end of `buffer`, with at most 16 KiB more of the bodies of requests. Returns the
    /// count of the body bytes that went out since the last transmit.
    pub fn transmit(&mut self, buffer: &mut Vec<u8>) -> usize {
        let mut room = SEND;
        for request in &mut self.requests {
            let Some(upload) = (request.upload.as_mut()).filter(|upload| !upload.waits && room > 0) else {
                continue;
            };
            let mut part = Vec::new();
            let Some(size) = (upload.payload).part(upload.at, room, |bytes| part.extend_from_slice(bytes)) else {
                continue;
            };
            room -= size;
            upload.at += size;
            upload.waits = true;
            let last = upload.at == upload.payload.len();
            // The engine refuses a part only after the end of the connection, which the next receive tells.
            (self.engine)
                .data(&mut self.outbound, request.stream, Lease::from(part), last)
                .unwrap_or_default();
        }
        // The engine read each byte of the server before, so it only sends the parts. The next receive tells an error.
        self.drive(&mut |_| {}).unwrap_or_default();
        buffer.append(&mut self.out);
        let sent = self.outbound.accepted().payload;
        usize::try_from(sent - mem::replace(&mut self.sent, sent)).unwrap_or(usize::MAX)
    }

    /// Reads `bytes` from the server and gives each event to `sink`, in order.
    ///
    /// # Errors
    ///
    /// The [`Error`] of a broken rule of the connection. The connection then takes no more bytes.
    pub fn receive(&mut self, bytes: &[u8], sink: &mut impl FnMut(Event)) -> Result<(), Error> {
        let received = Received {
            region: Lease::from(bytes.to_vec()),
            endpoint: ENDPOINT,
            capacity: u64::MAX,
        };
        // The queue is full only after the end of the connection, which the engine then tells again.
        self.inbound.push(received).unwrap_or_default();
        self.drive(sink)
    }

    /// Runs the engine until it needs more bytes of the server, or until the connection ends.
    fn drive(&mut self, sink: &mut impl FnMut(Event)) -> Result<(), Error> {
        loop {
            let (event, turn) = self.engine.drive(&mut self.inbound, &mut self.outbound, None);
            let drained = self.drain();
            match (event, turn.progress) {
                (Some(event), _) => self.event(event, sink),
                (None, Progress::Blocked(_)) if !drained => return Ok(()),
                (None, Progress::Terminal(end)) => return end.map_err(Error::from),
                (None, _) => {}
            }
        }
    }

    fn event(&mut self, event: h2::Event, sink: &mut impl FnMut(Event)) {
        match event {
            h2::Event::Headers {
                stream,
                end_stream,
                message: Ok(Message::Response(head)),
            } => {
                let status = head.status().code();
                let Some(request) = self.find(stream).filter(|_| status >= 200) else {
                    return;
                };
                request.left = head.length();
                let id = request.id;
                let mut fields = Fields::default();
                for field in head.fields() {
                    fields.push(field.name(), field.value());
                }
                sink(Event::Head { id, status, fields });
                if end_stream {
                    self.end(stream, sink);
                }
            }
            // The head or the trailers break a rule.
            h2::Event::Headers { stream, .. }
            | h2::Event::Trailers {
                stream,
                trailers: Err(_),
            } => self.refuse(stream, sink),
            // subrosa reads no field of the trailers.
            h2::Event::Trailers { stream, .. } => self.end(stream, sink),
            h2::Event::Data {
                stream,
                data,
                end_stream,
            } => self.data(stream, data.bytes(), end_stream, sink),
            h2::Event::Sent { stream } => {
                if let Some(request) = self.find(stream) {
                    // The next transmit gives the next part, unless this one was the last.
                    request.upload.take_if(|upload| {
                        upload.waits = false;
                        upload.at == upload.payload.len()
                    });
                }
            }
            h2::Event::Reset { stream, code } | h2::Event::StreamError { stream, code } => {
                self.closed(stream, code, sink);
            }
            h2::Event::Settings(settings) => {
                self.allowed = self.allowed.and(Some(settings.max_concurrent_streams));
            }
            h2::Event::GoAway { last_stream, .. } => {
                self.allowed = None;
                while let Some(stream) = (self.requests.iter().map(|r| r.stream)).find(|&stream| stream > last_stream) {
                    self.closed(stream, ErrorCode::REFUSED_STREAM, sink);
                }
            }
            h2::Event::PingAck(_) => {}
        }
    }

    fn data(&mut self, stream: u32, bytes: &[u8], last: bool, sink: &mut impl FnMut(Event)) {
        let Some(request) = self.find(stream) else {
            return;
        };
        let id = request.id;
        // A stream window is below 2^31.
        request.held += u32::try_from(bytes.len()).unwrap_or(0);
        if let Some(left) = &mut request.left {
            match left.checked_sub(bytes.len() as u64) {
                Some(rest) => *left = rest,
                None => return self.refuse(stream, sink),
            }
        }
        if !bytes.is_empty() {
            let bytes = bytes.to_vec();
            sink(Event::Data { id, bytes });
        }
        if last {
            self.end(stream, sink);
        }
    }

    /// Ends the response of `stream` after its last byte. A body shorter than its `content-length` is an error. A
    /// response that ends before the body of its request went out resets the stream with CANCEL, so the server waits
    /// for no more of it (RFC 9113, Section 8.1).
    fn end(&mut self, stream: u32, sink: &mut impl FnMut(Event)) {
        let Some(request) = self.find(stream) else {
            return;
        };
        if request.left.is_some_and(|left| left > 0) {
            return self.refuse(stream, sink);
        }
        if request.upload.is_some() {
            self.reset(stream, ErrorCode::CANCEL);
        }
        if let Some(id) = self.remove(stream) {
            sink(Event::End { id });
        }
    }

    /// Resets a stream whose response breaks a rule, and tells its consumer.
    fn refuse(&mut self, stream: u32, sink: &mut impl FnMut(Event)) {
        self.reset(stream, ErrorCode::PROTOCOL_ERROR);
        self.closed(stream, ErrorCode::PROTOCOL_ERROR, sink);
    }

    /// Tells the consumer of `stream` that the stream ended before its response.
    fn closed(&mut self, stream: u32, code: ErrorCode, sink: &mut impl FnMut(Event)) {
        if let Some(id) = self.remove(stream) {
            sink(Event::Reset { id, code: code.0 });
        }
    }

    fn reset(&mut self, stream: u32, code: ErrorCode) {
        // The engine refuses to reset a stream whose two sides ended, which needs no reset.
        (self.engine.reset(&mut self.outbound, stream, code)).unwrap_or_default();
        self.drain();
    }

    /// Takes the request of `stream` off the list and gives its ID. The bytes that its consumer holds go back to the
    /// window of the connection.
    fn remove(&mut self, stream: u32) -> Option<u64> {
        // The engine keeps the slot of a stream only after a reset.
        self.engine.close(stream).unwrap_or_default();
        let at = self.requests.iter().position(|request| request.stream == stream)?;
        let request = self.requests.remove(at);
        self.release(stream, request.held);
        Some(request.id)
    }

    /// Gives `count` bytes of `stream` back to the windows of the server.
    fn release(&mut self, stream: u32, count: u32) {
        // The engine refuses only after the end of the connection, and a window then has no use.
        (self.engine.release(&mut self.outbound, stream, count)).unwrap_or_default();
        self.drain();
    }

    /// Moves the output of the engine to `out`, so that each call finds an empty queue. Tells whether there was any.
    fn drain(&mut self) -> bool {
        let before = self.out.len();
        while let Some(output) = self.outbound.submit() {
            let bytes = output.region.bytes();
            self.out.extend_from_slice(bytes);
            let taken = self.outbound.ack(output.id, bytes.len());
            assert_eq!(taken, Ok(()), "the queue takes the count of the bytes that it offered");
        }
        self.out.len() > before
    }

    fn find(&mut self, stream: u32) -> Option<&mut Request> {
        self.requests.iter_mut().find(|request| request.stream == stream)
    }
}

#[cfg(test)]
mod tests;
