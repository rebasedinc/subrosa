//! The connect of one origin: Happy Eyeballs (RFC 8305) over the addresses of its name, without I/O. The client
//! service starts each attempt that a step names, and ends the race at the first connection.

use std::{
    io,
    net::SocketAddr,
    time::{Duration, Instant},
};

/// The delay between the start of one attempt and the start of the next (RFC 8305, Section 5).
pub(super) const DELAY: Duration = Duration::from_millis(250);

/// What the client service does next for the connect of an origin.
#[derive(Debug)]
pub(super) enum Step {
    /// Start a connect to this address.
    Start(SocketAddr),
    /// Wait until an attempt ends, or until this time, when there is one.
    Wait(Option<Instant>),
    /// Each attempt failed: the error of the last one.
    Failed(io::Error),
}

/// The race of the connects of one origin.
#[derive(Debug)]
pub(super) struct Race {
    /// The addresses, families interleaved, the first family first.
    addresses: Vec<SocketAddr>,
    next: usize,
    /// The attempts in flight.
    racing: usize,
    /// When the next attempt starts while an attempt is in flight. None starts it at once.
    at: Option<Instant>,
    last: Option<io::Error>,
}

impl Race {
    /// Races `addresses` in host resolver order (RFC 6724), interleaving families (RFC 8305, Section 4). Starts with
    /// the first address's family, then alternates.
    pub(super) fn new(addresses: Vec<SocketAddr>) -> Self {
        let first = addresses.first().map(SocketAddr::is_ipv6);
        let (mut same, mut other): (Vec<_>, Vec<_>) = addresses
            .into_iter()
            .partition(|address| Some(address.is_ipv6()) == first);
        let mut interleaved = Vec::with_capacity(same.len() + other.len());
        let (mut same, mut other) = (same.drain(..), other.drain(..));
        loop {
            let (one, two) = (same.next(), other.next());
            if one.is_none() && two.is_none() {
                break;
            }
            interleaved.extend(one.into_iter().chain(two));
        }
        Self {
            addresses: interleaved,
            next: 0,
            racing: 0,
            at: None,
            last: None,
        }
    }

    /// The next step at `now`. A step that starts an attempt counts it in flight.
    pub(super) fn step(&mut self, now: Instant) -> Step {
        let due = self.racing == 0 || self.at.is_none_or(|at| at <= now);
        match self.addresses.get(self.next) {
            Some(&address) if due => {
                self.next += 1;
                self.racing += 1;
                self.at = Some(now + DELAY);
                Step::Start(address)
            }
            Some(_) => Step::Wait(self.at),
            None if self.racing > 0 => Step::Wait(None),
            None => Step::Failed(
                self.last
                    .take()
                    .unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "the name has no address")),
            ),
        }
    }

    /// An attempt failed. The next one starts at once.
    pub(super) fn failed(&mut self, error: io::Error) {
        self.racing = self.racing.saturating_sub(1);
        self.last = Some(error);
        self.at = None;
    }
}

#[cfg(test)]
mod tests;
