//! The client side of a SOCKS5 handshake (RFC 1928), with username and password authentication (RFC 1929).
//!
//! The engine does no I/O. [`Socks5::transmit`] gives the bytes to send, and [`Socks5::receive`] takes the bytes of
//! the proxy until the tunnel opens. A host name goes to the proxy as a name, so the proxy resolves it, and no lookup
//! of the host leaves around the proxy.

/// Why a handshake failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The rule that the proxy broke, or what it refused.
    pub rule: &'static str,
    /// The reply code of a refused connect (RFC 1928, Section 6).
    pub reply: Option<u8>,
}

/// Where the tunnel leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    /// A host name, which the proxy resolves.
    Name(&'a str),
    /// An IPv4 address.
    V4([u8; 4]),
    /// An IPv6 address.
    V6([u8; 16]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Waiting for the method that the proxy chose.
    Method,
    /// Waiting for the answer to the username and the password.
    Auth,
    /// Waiting for the reply to the connect request.
    Reply,
    /// The tunnel is open.
    Open,
}

/// One SOCKS5 handshake.
#[derive(Debug)]
pub struct Socks5 {
    state: State,
    /// The authentication request, when subrosa has credentials.
    auth: Option<Vec<u8>>,
    connect: Vec<u8>,
    /// The bytes of a message of the proxy that did not arrive whole.
    partial: Vec<u8>,
    out: Vec<u8>,
}

impl Socks5 {
    /// A handshake for a tunnel to `target` at `port`, with the username and the password of `credentials`.
    ///
    /// # Errors
    ///
    /// A name, a username, or a password of more than 255 bytes, which the protocol cannot carry.
    pub fn new(target: Target<'_>, port: u16, credentials: Option<(&[u8], &[u8])>) -> Result<Self, Error> {
        let long = |rule| Error { rule, reply: None };
        let auth = match credentials {
            Some((user, password)) => {
                let (Ok(user_length), Ok(password_length)) = (u8::try_from(user.len()), u8::try_from(password.len()))
                else {
                    return Err(long("a SOCKS5 username or password is longer than 255 bytes"));
                };
                let mut auth = vec![0x01, user_length];
                auth.extend_from_slice(user);
                auth.push(password_length);
                auth.extend_from_slice(password);
                Some(auth)
            }
            None => None,
        };
        let mut connect = vec![0x05, 0x01, 0x00];
        match target {
            Target::Name(name) => {
                let length =
                    u8::try_from(name.len()).map_err(|_| long("a SOCKS5 host name is longer than 255 bytes"))?;
                connect.extend_from_slice(&[0x03, length]);
                connect.extend_from_slice(name.as_bytes());
            }
            Target::V4(address) => {
                connect.push(0x01);
                connect.extend_from_slice(&address);
            }
            Target::V6(address) => {
                connect.push(0x04);
                connect.extend_from_slice(&address);
            }
        }
        connect.extend_from_slice(&port.to_be_bytes());
        // The greeting offers no authentication, and username and password when subrosa has them.
        let out = match auth {
            Some(_) => vec![0x05, 0x02, 0x00, 0x02],
            None => vec![0x05, 0x01, 0x00],
        };
        Ok(Self {
            state: State::Method,
            auth,
            connect,
            partial: Vec::new(),
            out,
        })
    }

    /// Moves the bytes to send to the end of `buffer`.
    pub fn transmit(&mut self, buffer: &mut Vec<u8>) {
        buffer.append(&mut self.out);
    }

    /// Reads `bytes` from the proxy. `Some(at)` once the tunnel is open: the bytes from `at` on are the first bytes of
    /// the tunnel.
    ///
    /// # Errors
    ///
    /// A message that breaks RFC 1928 or RFC 1929, a refused authentication, or a refused connect with its reply code.
    pub fn receive(&mut self, mut bytes: &[u8]) -> Result<Option<usize>, Error> {
        let start = bytes.len();
        while self.state != State::Open {
            // The reply is the version, the reply code, a reserved byte, the address type, the address, and the port.
            let need = match self.state {
                State::Reply if self.partial.len() + bytes.len() >= 5 => match self.byte(3, bytes) {
                    0x01 => 4 + 4 + 2,
                    0x04 => 4 + 16 + 2,
                    0x03 => 4 + 1 + usize::from(self.byte(4, bytes)) + 2,
                    _ => return Err(broken("the SOCKS5 reply has an unknown address type")),
                },
                State::Reply => 5,
                _ => 2,
            };
            let take = need.saturating_sub(self.partial.len()).min(bytes.len());
            self.partial.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.partial.len() < need {
                return Ok(None);
            }
            let message = std::mem::take(&mut self.partial);
            self.message(&message)?;
        }
        Ok(Some(start - bytes.len()))
    }

    /// Byte `at` of the message in progress, from `partial` and then `bytes`.
    fn byte(&self, at: usize, bytes: &[u8]) -> u8 {
        match self.partial.get(at) {
            Some(&byte) => byte,
            None => bytes.get(at - self.partial.len()).copied().unwrap_or(0),
        }
    }

    /// Takes one whole message of the proxy.
    fn message(&mut self, message: &[u8]) -> Result<(), Error> {
        match (self.state, message) {
            (State::Method, [0x05, 0x00]) => self.send_connect(),
            (State::Method, [0x05, 0x02]) => match self.auth.take() {
                Some(auth) => {
                    self.out.extend_from_slice(&auth);
                    self.state = State::Auth;
                }
                None => return Err(broken("the SOCKS5 proxy chose a method that subrosa did not offer")),
            },
            (State::Method, [0x05, 0xff]) => {
                return Err(broken("the SOCKS5 proxy accepts no method that subrosa offers"));
            }
            (State::Method, [0x05, _]) => {
                return Err(broken("the SOCKS5 proxy chose a method that subrosa did not offer"));
            }
            (State::Auth, [0x01, 0x00]) => self.send_connect(),
            (State::Auth, [0x01, _]) => return Err(broken("the SOCKS5 proxy refused the username and password")),
            (State::Reply, [0x05, 0x00, 0x00, ..]) => self.state = State::Open,
            (State::Reply, [0x05, reply, 0x00, ..]) => {
                return Err(Error {
                    rule: "the SOCKS5 proxy refused the connect",
                    reply: Some(*reply),
                });
            }
            _ => {
                return Err(broken(
                    "a SOCKS5 message has the wrong version or a reserved byte that is not 0",
                ));
            }
        }
        Ok(())
    }

    fn send_connect(&mut self) {
        self.out.extend_from_slice(&self.connect);
        self.state = State::Reply;
    }
}

const fn broken(rule: &'static str) -> Error {
    Error { rule, reply: None }
}

#[cfg(test)]
mod tests;
