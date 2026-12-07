//! The network. Its engines read and write the bytes of each protocol, and do no I/O. The client of
//! `client` runs them on a thread of its own over the driver of the host.

pub mod client;
mod connect;
pub mod driver;
pub mod h1;
pub mod h2;
pub mod hpack;
pub mod socks;
pub mod tls;
mod upload;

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

    pub(crate) fn clear(&mut self) {
        self.bytes.clear();
        self.ends.clear();
    }

    pub(crate) fn push(&mut self, name: &[u8], value: &[u8]) {
        self.bytes.extend_from_slice(name);
        let end = self.bytes.len();
        self.bytes.extend_from_slice(value);
        self.ends.push((end, self.bytes.len()));
    }
}
