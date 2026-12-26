//! The driver of a run-only build. No value of it exists: `sr` refuses each command that needs a connection there
//! (SR0019).

use std::{convert::Infallible, io, net::SocketAddr, time::Instant};

use super::{Completion, Kind, Token};

/// The driver of `native.rs`, with the same functions and no value.
#[derive(Debug)]
pub struct Driver(Infallible);

/// The waker of a [`Driver`].
#[derive(Clone, Debug)]
pub struct Waker(Infallible);

#[expect(missing_docs, reason = "`native.rs` documents each function")]
impl Driver {
    pub fn new() -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "a run-only build has no network",
        ))
    }

    pub fn readiness() -> io::Result<Self> {
        Self::new()
    }

    pub fn kind(&self) -> &Kind {
        match self.0 {}
    }

    pub fn waker(&self) -> Waker {
        match self.0 {}
    }

    pub fn connect(&mut self, _: SocketAddr) -> io::Result<Token> {
        match self.0 {}
    }

    pub fn send(&mut self, _: Token, _: Vec<u8>) {
        match self.0 {}
    }

    pub fn receive(&mut self, _: Token, _: Vec<u8>) {
        match self.0 {}
    }

    pub fn close(&mut self, _: Token) {
        match self.0 {}
    }

    pub fn wait(&mut self, _: Option<Instant>, _: &mut Vec<Completion>) -> io::Result<()> {
        match self.0 {}
    }
}

impl Waker {
    /// Wakes the driver.
    pub fn wake(&self) {
        match self.0 {}
    }
}
