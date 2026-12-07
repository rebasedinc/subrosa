/// A loopback address where no process listens: TCP port 1 (tcpmux, RFC 1078), below each ephemeral range. Do not use
/// the port of a dropped listener: the bind of another test can take it.
pub(crate) const REFUSING: &str = "127.0.0.1:1";
