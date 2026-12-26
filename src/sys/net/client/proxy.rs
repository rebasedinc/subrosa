//! The proxies of the client, from the variables of the environment, as curl reads them for Cargo (`lib/proxy.c`).
//! `https_proxy` names the proxy of each `https` request, and `http_proxy` that of each `http` request, else
//! `all_proxy` names it. `no_proxy` names the hosts that go around it. Each variable counts in lower case, then in upper
//! case, and an empty value counts as none. `http_proxy` counts only in lower case, because a CGI server sets
//! `HTTP_PROXY` from a field of the request that it serves (httpoxy).

use std::net::IpAddr;

use super::{HEADER_LIST, Url};
use crate::{
    format::{base64, percent_decoded},
    sys::net::{h1, socks},
};

/// The names of each variable, the lower case first.
const HTTPS: &[&str] = &["https_proxy", "HTTPS_PROXY"];
const HTTP: &[&str] = &["http_proxy"];
const ALL: &[&str] = &["all_proxy", "ALL_PROXY"];
const NONE: &[&str] = &["no_proxy", "NO_PROXY"];

/// The port of a proxy URL that writes none, as in curl.
const PORT: u16 = 1080;

/// The longest token of `no_proxy` that can name an address, as in curl.
const ADDRESS: usize = 128;

/// How a proxy carries a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// An HTTP proxy: a CONNECT tunnel for `https`, and a request in absolute form for `http`.
    Http,
    /// A SOCKS5 proxy, for `socks5://` and `socks5h://` both. It takes each host by its name, so no lookup of a host
    /// leaves around the proxy.
    Socks5,
}

/// One proxy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Proxy {
    pub(super) kind: Kind,
    /// The host in lower case, with no brackets around an IPv6 address.
    pub(super) host: String,
    pub(super) port: u16,
    /// The username and the password of the proxy URL, percent-decoded.
    pub(super) credentials: Option<(Vec<u8>, Vec<u8>)>,
}

impl Proxy {
    /// The `proxy-authorization` of each request to an HTTP proxy with credentials: `Basic` (RFC 7617).
    pub(super) fn authorization(&self) -> Option<String> {
        let (user, password) = self.credentials.as_ref()?;
        Some(format!(
            "Basic {}",
            base64::encode(&[&user[..], b":", password].concat())
        ))
    }
}

impl std::fmt::Display for Proxy {
    /// The proxy as an error names it: its host and its port, with no credentials.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.host.contains(':') {
            true => write!(formatter, "the proxy [{}]:{}", self.host, self.port),
            false => write!(formatter, "the proxy {}:{}", self.host, self.port),
        }
    }
}

/// The handshake of a proxy, before its connection carries its origin.
#[derive(Debug)]
pub(super) enum Tunnel {
    /// A CONNECT through an HTTP proxy, which a 2xx response opens.
    Connect(Box<h1::Connection>),
    /// A SOCKS5 handshake.
    Socks5(socks::Socks5),
}

impl Tunnel {
    /// The handshake of a tunnel through `proxy` to `host` at `port`.
    ///
    /// # Errors
    ///
    /// Why the handshake cannot carry `host` or the credentials of `proxy`.
    pub(super) fn new(proxy: &Proxy, host: &str, port: u16) -> Result<Self, &'static str> {
        if proxy.kind == Kind::Socks5 {
            let target = match host.parse::<IpAddr>() {
                Ok(IpAddr::V4(address)) => socks::Target::V4(address.octets()),
                Ok(IpAddr::V6(address)) => socks::Target::V6(address.octets()),
                Err(_) => socks::Target::Name(host),
            };
            let credentials = (proxy.credentials.as_ref()).map(|(user, password)| (&user[..], &password[..]));
            return (socks::Socks5::new(target, port, credentials).map(Self::Socks5)).map_err(|error| error.rule);
        }
        let authority = match host.contains(':') {
            true => format!("[{host}]:{port}"),
            false => format!("{host}:{port}"),
        };
        let authorization = proxy.authorization();
        let mut fields: Vec<(&[u8], &[u8])> = vec![
            (b":method", b"CONNECT"),
            (b":authority", authority.as_bytes()),
            (b":path", authority.as_bytes()),
        ];
        if let Some(authorization) = &authorization {
            fields.push((b"proxy-authorization", authorization.as_bytes()));
        }
        let mut connect = h1::Connection::new(HEADER_LIST as usize).map_err(|error| error.rule)?;
        connect.request(&fields, None).map_err(|error| error.rule)?;
        Ok(Self::Connect(Box::new(connect)))
    }

    /// Moves the bytes to send to the end of `buffer`.
    pub(super) fn transmit(&mut self, buffer: &mut Vec<u8>) {
        match self {
            Self::Connect(connect) => drop(connect.transmit(buffer)),
            Self::Socks5(socks) => socks.transmit(buffer),
        }
    }

    /// Reads `bytes` of the proxy. Once the tunnel opens, the bytes of it that came with them.
    ///
    /// # Errors
    ///
    /// Why the proxy refused the tunnel.
    pub(super) fn receive(&mut self, bytes: &[u8]) -> Result<Option<Vec<u8>>, String> {
        match self {
            Self::Socks5(socks) => match socks.receive(bytes) {
                Ok(opened) => Ok(opened.map(|at| bytes[at..].to_vec())),
                Err(error) => Err(match error.reply {
                    Some(reply) => format!("{}, with the reply {reply}", error.rule),
                    None => error.rule.to_owned(),
                }),
            },
            Self::Connect(connect) => {
                let (mut status, mut after) = (None, Vec::new());
                let read = connect.receive(bytes, &mut |event| match event {
                    h1::Event::Head { status: code, .. } => status = Some(code),
                    h1::Event::Data(bytes) => after.extend_from_slice(bytes),
                    h1::Event::End => {}
                });
                read.map_err(|error| error.rule.to_owned())?;
                match status {
                    Some(200..=299) => Ok(Some(after)),
                    Some(status) => Err(format!("it answered {status} to CONNECT")),
                    None => Ok(None),
                }
            }
        }
    }
}

/// The proxies of a client.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proxies {
    /// The proxy of each `https` request, and of each `http` request.
    https: Option<Proxy>,
    http: Option<Proxy>,
    /// The value of `no_proxy`.
    bypass: String,
}

impl Proxies {
    /// Each variable that the reader reads, also for the check that it is UTF-8.
    pub const VARIABLES: [&str; 7] = [HTTPS[0], HTTPS[1], HTTP[0], ALL[0], ALL[1], NONE[0], NONE[1]];

    /// The proxies that the variables name, through `variable`, which gives the value of a variable by its name.
    ///
    /// # Errors
    ///
    /// The name of a variable whose value is no proxy URL. Proxy URLs use `http://`, `socks5://`, or `socks5h://`.
    /// Omitted schemes mean `http://`. Optional percent-encoded `user:password@` precedes the host. Ports and ignored
    /// paths are optional.
    pub fn read(variable: impl Fn(&str) -> Option<String>) -> Result<Self, &'static str> {
        let value = |names: &[&'static str]| {
            (names.iter()).find_map(|&name| {
                variable(name)
                    .filter(|value| !value.is_empty())
                    .map(|value| (name, value))
            })
        };
        let proxy = |names| match value(names) {
            Some((name, value)) => proxy(&value).map(Some).ok_or(name),
            None => Ok(None),
        };
        let all = proxy(ALL)?;
        Ok(Self {
            https: proxy(HTTPS)?.or_else(|| all.clone()),
            http: proxy(HTTP)?.or(all),
            bypass: value(NONE).map(|(_, value)| value).unwrap_or_default(),
        })
    }

    /// The proxy of a request to `url`, when one carries it.
    pub(super) fn route(&self, url: &Url) -> Option<&Proxy> {
        let proxy = if url.https { &self.https } else { &self.http };
        proxy.as_ref().filter(|_| !around(&url.host, &self.bypass))
    }
}

/// Whether `host`, in lower case and with no brackets, goes around each proxy by the list `list`, as
/// `proxy_check_noproxy` of curl reads it. `*` alone takes each host. A token ends at a comma or a blank, and the
/// list ends at a blank that no comma follows. Addresses match only address tokens, with optional prefix bit counts.
/// Names match the same name or a parent domain token.
fn around(host: &str, list: &str) -> bool {
    if list == "*" {
        return true;
    }
    let address = host.parse::<IpAddr>().ok();
    let name = host.strip_suffix('.').unwrap_or(host);
    let blank = [' ', '\t'];
    let mut rest = list;
    loop {
        rest = rest.trim_start_matches(blank);
        let (token, after) = rest.split_at(rest.find([' ', '\t', ',']).unwrap_or(rest.len()));
        let matched = match address {
            _ if token.is_empty() => false,
            Some(address) => network(address, token),
            None => domain(name, token),
        };
        if matched {
            return true;
        }
        match after.trim_start_matches(blank).strip_prefix(',') {
            Some(next) => rest = next.trim_start_matches(','),
            None => return false,
        }
    }
}

/// Whether the token `token` takes the host `name`: its name, or a domain above it, with no case. A trailing dot and a
/// leading dot of the token count for nothing.
fn domain(name: &str, token: &str) -> bool {
    let token = token.strip_suffix('.').unwrap_or(token);
    let token = token.strip_prefix('.').unwrap_or(token);
    let (name, token) = (name.as_bytes(), token.as_bytes());
    match name.len().checked_sub(token.len()) {
        Some(0) => name.eq_ignore_ascii_case(token),
        Some(more) => name[more - 1] == b'.' && name[more..].eq_ignore_ascii_case(token),
        None => false,
    }
}

/// Whether the token `token`, an address with an optional `/bits`, takes `address`, as `cidr4_match` and `cidr6_match`
/// of curl read it. With no bits, an address takes itself alone. With 0 bits, an IPv4 address takes itself alone, but
/// `0.0.0.0/0` and an IPv6 network take each address of their family.
fn network(address: IpAddr, token: &str) -> bool {
    if token.len() >= ADDRESS {
        return false;
    }
    let (net, bits) = match token.split_once('/') {
        None => (token, None),
        Some((net, bits)) if !bits.is_empty() && bits.bytes().all(|byte| byte.is_ascii_digit()) => {
            match bits.parse::<u32>() {
                Ok(bits) if bits <= 128 => (net, Some(bits)),
                _ => return false,
            }
        }
        Some(_) => return false,
    };
    match (address, net.parse::<IpAddr>()) {
        (IpAddr::V4(address), Ok(IpAddr::V4(net))) => {
            let (address, net) = (address.to_bits(), net.to_bits());
            match bits {
                Some(bits @ 1..32) => (address ^ net) >> (32 - bits) == 0,
                Some(0) if net == 0 => true,
                Some(bits) if bits > 32 => false,
                _ => address == net,
            }
        }
        (IpAddr::V6(address), Ok(IpAddr::V6(net))) => match bits.unwrap_or(128) {
            0 => true,
            bits => (address.to_bits() ^ net.to_bits()) >> (128 - bits) == 0,
        },
        _ => false,
    }
}

/// The proxy that `value` names.
fn proxy(value: &str) -> Option<Proxy> {
    let (scheme, rest) = value.split_once("://").unwrap_or(("http", value));
    let kind = match scheme.to_ascii_lowercase().as_str() {
        "http" => Kind::Http,
        "socks5" | "socks5h" => Kind::Socks5,
        _ => return None,
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    let (credentials, host) = match authority.rsplit_once('@') {
        Some((user, host)) => {
            let (name, password) = user.split_once(':').unwrap_or((user, ""));
            (Some((percent_decoded(name)?, percent_decoded(password)?)), host)
        }
        None => (None, authority),
    };
    // The reader of request URLs checks the host and the port.
    let url = Url::parse(&format!("http://{host}/")).ok()?;
    let written = host
        .rsplit_once(':')
        .is_some_and(|(_, port)| !port.ends_with(']') && !port.is_empty());
    Some(Proxy {
        kind,
        host: url.host,
        port: if written { url.port } else { PORT },
        credentials,
    })
}
