//! The network. Its engines read and write the bytes of each protocol, and do no I/O. The client of
//! `client` runs them on a thread of its own over the driver of the host.

pub mod client;
mod connect;
pub mod driver;
pub mod h1;
pub mod h2;
pub mod socks;
pub mod tls;
mod upload;

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::{NonZeroU64, NonZeroUsize},
};

use rsnetwork::{
    buffer::{Buffer as _, Lease},
    capacity::Budget,
    drive::{self, Ecn, Endpoint, Inbound, Outbound, Received},
};

/// The memory of a connection: its tables, the one head that it reads at a time, and a long head that it sends.
const MEMORY: NonZeroU64 = NonZeroU64::new(1 << 20).expect("the budget of a connection is positive");

/// The regions that each queue of an engine holds. Each call of an engine empties both queues.
const QUEUE: NonZeroUsize = NonZeroUsize::new(16).expect("a queue has room");

/// The addresses of a received region, which no engine reads.
const ENDPOINT: Endpoint = Endpoint {
    peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
    local: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
    ecn: Ecn::NotEct,
    segment: None,
};

/// The bytes of the body of a request, which its caller shares with the engine that sends them.
pub type Body = std::sync::Arc<[u8]>;

/// The most bytes of a body that an engine gives to one transmit. So a send holds at most one part of a body, the body
/// goes out as the socket takes it, and the stall check of a send sees each part.
pub(crate) const SEND: usize = 16 << 10;

/// The fields of a response head, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fields {
    /// The name, then the value, of each field.
    bytes: Vec<u8>,
    /// For each field: the end of its name and the end of its value in `bytes`.
    ends: Vec<(usize, usize)>,
}

impl Fields {
    /// Each field: its name and its value.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        let mut start = 0;
        self.ends.iter().map(move |&(name, value)| {
            let field = (
                self.bytes.get(start..name).unwrap_or_default(),
                self.bytes.get(name..value).unwrap_or_default(),
            );
            start = value;
            field
        })
    }

    /// The value of the first field named `name`, which is in lower case.
    #[must_use]
    pub fn get(&self, name: &[u8]) -> Option<&[u8]> {
        self.iter().find(|&(field, _)| field == name).map(|(_, value)| value)
    }

    pub(crate) fn push(&mut self, name: &[u8], value: &[u8]) {
        self.bytes.extend_from_slice(name);
        let end = self.bytes.len();
        self.bytes.extend_from_slice(value);
        self.ends.push((end, self.bytes.len()));
    }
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

/// The bytes between the socket of a connection and its engine.
#[derive(Debug)]
struct Queues {
    inbound: Inbound,
    outbound: Outbound,
    /// The bytes to send.
    out: Vec<u8>,
}

impl Queues {
    /// Empty queues, and the budget that also pays for the engine.
    fn new() -> Result<(Self, Budget), Error> {
        let budget = Budget::new(MEMORY);
        let queues = Self {
            inbound: Inbound::new(QUEUE, &budget)?,
            outbound: Outbound::new(QUEUE, &budget)?,
            out: Vec::new(),
        };
        Ok((queues, budget))
    }

    /// Gives `bytes` of the server to the engine.
    fn push(&mut self, bytes: &[u8]) {
        let received = Received {
            region: Lease::from(bytes.to_vec()),
            endpoint: ENDPOINT,
            capacity: u64::MAX,
        };
        // The queue is full only after the end of the connection, which the engine then tells again.
        self.inbound.push(received).unwrap_or_default();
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
}
