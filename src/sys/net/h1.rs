//! The client side of an HTTP/1.1 connection (RFC 9112), over the engine of rsnetwork.
//!
//! The engine does no I/O. It writes each request head and checks each response. [`Connection::request`] starts a
//! request that [`Connection::transmit`] gives to send: its head, then its body, at most 16 KiB at a time.
//! [`Connection::receive`] takes the bytes of the server and gives the head, the body, and the end of the response to
//! a sink. One request is in flight at a time: subrosa does not pipeline. A 2xx CONNECT response opens a proxy tunnel.
//! All bytes after its head belong to the tunnel, delivered as body bytes until close.

use rsnetwork::{
    body::Outcome,
    buffer::{Backing, Buffer as _, Lease},
    drive::{Progress, TurnLimits},
    h1::{BodyLimits, Client, ClientEvent, Framing, Limits},
    value::{Authority, Field, InvalidValue, Method, Target},
};

pub use super::Error;
use super::{Fields, Queues, SEND, upload::Payload};

/// What the server sent.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// The final response head. An informational head (1xx) gives no event.
    Head {
        /// The status code.
        status: u16,
        /// The fields, with their names in lower case.
        fields: Fields,
    },
    /// Bytes of the body.
    Data(&'a [u8]),
    /// The response is complete.
    End,
}

/// The client side of one HTTP/1.1 connection.
#[derive(Debug)]
pub struct Connection {
    engine: Client,
    queues: Queues,
    /// The body of the request in flight, and the count of its bytes that went out, until its last byte goes.
    body: Option<(Payload, usize)>,
}

impl Connection {
    /// A connection whose response heads have at most `bound` bytes.
    ///
    /// # Errors
    ///
    /// The host has no memory for the queues.
    pub fn new(bound: usize) -> Result<Self, Error> {
        let (queues, budget) = Queues::new()?;
        let limits = Limits {
            head_bytes: bound,
            fields: bound,
            name_bytes: bound,
            value_bytes: bound,
        };
        let (body, turn) = (BodyLimits::DEFAULT, TurnLimits::DEFAULT);
        Ok(Self {
            engine: Client::new(limits, body, turn, &queues.outbound, &budget)?,
            queues,
            body: None,
        })
    }

    /// Writes the request of `fields`: `:method`, `:authority`, and `:path` give the request line and `Host`, and
    /// each other field follows. `:scheme` and each other pseudo-field are left out. A `body` gives its
    /// `content-length`, and its bytes follow the head (RFC 9112, Section 6). A `PUT` with no body gives
    /// `content-length: 0`.
    ///
    /// # Errors
    ///
    /// A request is in flight, the connection closed, or a field holds a byte that would end it early.
    pub fn request(&mut self, fields: &[(&[u8], &[u8])], body: Option<Payload>) -> Result<(), Error> {
        let invalid = |_: InvalidValue| Error {
            rule: "a value of the request holds a byte that HTTP does not allow",
        };
        let pseudo = |wanted: &[u8]| {
            (fields.iter())
                .find(|&&(name, _)| name == wanted)
                .map_or(&b""[..], |&(_, value)| value)
        };
        let method = Method::new(pseudo(b":method")).map_err(invalid)?;
        let target = Target::new(pseudo(b":path")).map_err(invalid)?;
        let authority = Authority::new(pseudo(b":authority")).map_err(invalid)?;
        let lines = (fields.iter())
            .filter(|(name, _)| !name.starts_with(b":"))
            .map(|&(name, value)| Field::new(name, value))
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        let body = body.filter(|payload| payload.len() > 0);
        let framing = Framing::Length(body.as_ref().map_or(0, |payload| payload.len() as u64));
        // Each line adds less than 8 bytes to its field. The version and the length need less than 64.
        let text: usize = fields.iter().map(|(name, value)| name.len() + value.len() + 8).sum();
        let head = Backing::from(Vec::with_capacity(text + 64));
        let out = &mut self.queues.outbound;
        self.engine
            .request(out, method, target, authority, &lines, framing, head)?;
        if body.is_none() {
            self.engine.finish(out)?;
        }
        self.queues.drain();
        self.body = body.map(|payload| (payload, 0));
        Ok(())
    }

    /// Whether the connection can carry another request: no request is in flight, and the last response kept it open.
    #[must_use]
    pub fn idle(&self) -> bool {
        self.engine.ready()
    }

    /// Moves the bytes to send to the end of `buffer`: the head, then at most 16 KiB of the body. Gives the
    /// count of the bytes of the body.
    pub fn transmit(&mut self, buffer: &mut Vec<u8>) -> usize {
        let mut count = 0;
        if let Some((payload, sent)) = &mut self.body {
            let mut part = Vec::new();
            count = (payload.part(*sent, SEND, |bytes| part.extend_from_slice(bytes))).unwrap_or(0);
            *sent += count;
            let last = *sent == payload.len();
            // The engine refuses a part only after the end of the connection, which the next receive tells.
            let out = &mut self.queues.outbound;
            self.engine.send(out, &Lease::from(part)).unwrap_or_default();
            if last {
                self.engine.finish(out).unwrap_or_default();
                self.body = None;
            }
            self.queues.drain();
        }
        buffer.append(&mut self.queues.out);
        count
    }

    /// Reads `bytes` from the server and gives each event to `sink`, in order.
    ///
    /// # Errors
    ///
    /// The [`Error`] of a broken rule. The connection then takes no more bytes.
    pub fn receive(&mut self, bytes: &[u8], sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        self.receive_region(Lease::from(bytes.to_vec()), sink)
    }

    pub(super) fn receive_region(&mut self, region: Lease, sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        self.queues.push(region);
        self.drive(sink)
    }

    /// The server closed the connection. A body that ends with the connection ends here.
    ///
    /// # Errors
    ///
    /// The connection closed inside a response that has a length or chunks.
    pub fn closed(&mut self, sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        self.queues.inbound.end();
        self.drive(sink)
    }

    /// Runs the engine until it needs more bytes of the server, or until the connection ends.
    fn drive(&mut self, sink: &mut impl FnMut(Event<'_>)) -> Result<(), Error> {
        loop {
            let (event, turn) = self.engine.drive(&mut self.queues.inbound);
            match (event, turn.progress) {
                (Some(ClientEvent::Response(head)), _) => {
                    let head = head.head();
                    let mut fields = Fields::default();
                    for field in head.fields() {
                        fields.push(&field.name().to_ascii_lowercase(), field.value());
                    }
                    let status = head.status().code();
                    sink(Event::Head { status, fields });
                }
                (Some(ClientEvent::Data(data)), _) => sink(Event::Data(data.bytes())),
                (Some(ClientEvent::End(Outcome::Complete(_))), _) => {
                    // A response that ends before the body of its request went out closes the connection, and the rest
                    // of the body stays (RFC 9112, Section 9.5).
                    if self.body.take().is_some() {
                        self.engine.cancel_upload();
                    }
                    sink(Event::End);
                }
                (None, Progress::Blocked(_)) => return Ok(()),
                (None, Progress::Terminal(end)) => return end.map_err(Error::from),
                // An informational head. After a body that did not end well, the next turn gives the error.
                (Some(_), _) | (None, _) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests;
