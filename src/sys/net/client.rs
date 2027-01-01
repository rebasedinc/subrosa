//! The client of the network (layers 3 and 4). [`Net::fetch`] takes a request with its method and its
//! class, and gives its response as a stream of parts. No connection and no protocol version reach a caller.
//!
//! One thread of subrosa owns the driver, the TLS client, and the engine of each connection. It starts at the first
//! request, so a run that makes no request starts no thread. The root reaches it through a queue and the waker of the
//! driver. Each part of a response goes to its consumer through a channel of `sys::rt`. Consuming a body chunk
//! reopens that stream's window. Slow consumers affect only their streams. Each stream holds at most 4 MiB: HTTP/2
//! window or HTTP/1.1 body bytes.

use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write as _,
    hash::{BuildHasher, RandomState},
    io, mem,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub use proxy::Proxies;
use proxy::{Kind, Proxy, Tunnel};

use super::{
    Body, Fields,
    connect::{Race, Step},
    driver::{Completion, Driver, Token, Waker},
    h1, h2, tls,
    upload::{Payload, Staged},
};
use crate::sys::rt::{self, Mutex};

/// The window of each HTTP/2 stream, from the controlled transfer comparison.
const STREAM_WINDOW: u32 = 16 << 20;

/// The window of each HTTP/2 connection. It holds four stream windows.
const CONNECTION_WINDOW: u32 = 64 << 20;

/// The largest header list of a response, also the largest response head of HTTP/1.1.
pub(super) const HEADER_LIST: u32 = 64 << 10;

/// The body bytes that the consumer of an HTTP/1.1 response holds, or the bytes that an HTTP/2 connection has to send,
/// before the connection stops its receives.
const HELD: usize = 4 << 20;

/// The most HTTP/1.1 connections of one origin.
const POOL: usize = 6;

/// The longest connect with its TLS handshake.
const DEADLINE: Duration = Duration::from_secs(30);

/// The window of the stall check of a connection.
const STALL: Duration = Duration::from_secs(30);

/// Minimum non-stalled connection rate, in bytes per second. Connections owing bytes with negligible progress for
/// [`STALL`] fail, as with Cargo's low-speed limit. Stalls are fatal because retries also stall. The floor stays
/// below live-link rates: 40 kbit/s across six connections gives 0.8 KiB/s each.
const FLOOR: u64 = 10;

/// The receive buffer of a connection with no TLS.
const RECEIVE: usize = 64 << 10;

/// Request retry cases. Includes unprocessed requests: HTTP/2 refusal or connection closure before headers. Also
/// includes busy or failed servers returning 429, 500, 502, 503, or 504.
const RETRIES: u8 = 2;

/// The resumes in a row of a download that stops after its head, each with less than `PROGRESS` before it stops again.
const RESUMES: u8 = 3;

/// The body bytes after which a resumed download has each of its resumes again.
const PROGRESS: u64 = 1 << 20;

/// The longest `retry-after` that a retry waits for. A response that asks for a longer wait goes to its consumer.
const RETRY_AFTER: Duration = Duration::from_secs(10);

/// The wait before the first retry of a busy or failed server, when it asks for less. Each later retry waits twice as
/// long.
const BACKOFF: Duration = Duration::from_millis(500);

/// The most redirects of one request.
const REDIRECTS: u8 = 10;

/// The fields of a request that go only to its own origin, never through a redirect to another one.
const CREDENTIALS: [&str; 3] = ["authorization", "cookie", "x-amz-security-token"];

/// The `user-agent` of each request.
const AGENT: &str = concat!("subrosa/", env!("CARGO_PKG_VERSION"));

/// The urgency of a request (RFC 9218), most urgent first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// A key that a resolve waits for.
    Wait,
    /// A key that a resolve reads soon.
    Soon,
    /// A guess of a resolve.
    Guess,
    /// A download, in plan order.
    Download,
}

impl Class {
    /// The `priority` field of the class (RFC 9218, Section 4).
    const fn priority(self) -> &'static str {
        match self {
            Self::Wait => "u=0",
            Self::Soon => "u=1",
            Self::Guess => "u=2",
            Self::Download => "u=3",
        }
    }
}

/// The method of a request (RFC 9110, Section 9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// GET.
    Get,
    /// POST.
    Post,
    /// PUT.
    Put,
    /// DELETE.
    Delete,
}

impl Method {
    /// The token of the method in a request line and in `:method`.
    const fn token(self) -> &'static [u8] {
        match self {
            Self::Get => b"GET",
            Self::Post => b"POST",
            Self::Put => b"PUT",
            Self::Delete => b"DELETE",
        }
    }
}

/// A request of one URL.
#[derive(Clone, Debug)]
pub struct Request {
    /// The method.
    pub method: Method,
    /// An `http` or `https` URL.
    pub url: String,
    /// The urgency.
    pub class: Class,
    /// Each field after the fields that subrosa writes, by name in lower case and value.
    pub fields: Vec<(String, String)>,
    /// The body, which goes out once: a request with a body retries only when no server processed it,
    /// and follows no redirect.
    pub body: Option<Body>,
}

/// A part of a response.
#[derive(Debug)]
pub enum Part {
    /// The final head.
    Head {
        /// The status code.
        status: u16,
        /// The fields.
        fields: Fields,
    },
    /// Bytes of the body.
    Body(Vec<u8>),
}

/// The rule that an HTTP/1.1 response over TLS breaks when its body ends with a TCP close and no `close_notify` (RFC
/// 9112, Section 9.8). An attacker can forge that close, so the body is cut.
const CUT: &str = "the TLS connection closed without close_notify inside a response";

/// Why a request failed.
#[derive(Clone, Debug)]
pub enum Error {
    /// The URL is not `http://` or `https://`, then a host, an optional port, and a path.
    Url(String),
    /// The resolver of the host found no address.
    Resolve(Arc<io::Error>),
    /// Each address of the origin refused the connect: the error of the last one.
    Connect(Arc<io::Error>),
    /// The TLS configuration or a handshake failed.
    Tls(Arc<tls::Error>),
    /// The server broke a rule of HTTP/2.
    Http2(h2::Error),
    /// The server or the request broke a rule of HTTP/1.1.
    Http1(h1::Error),
    /// The server reset the stream with this error code of HTTP/2.
    Reset(u32),
    /// The connection closed or failed before the response ended.
    Closed(Option<Arc<io::Error>>),
    /// The connection received less than 10 bytes each second for 30 s, while it owed bytes to a consumer.
    Stalled,
    /// The client stopped, or its thread could not start.
    Stopped,
    /// The client is offline, so it sends no request.
    Offline,
}

/// The trust, the driver, and the proxies of a client.
#[derive(Clone, Debug, Default)]
pub struct Config {
    /// A PEM bundle that takes the place of the store of the host.
    pub bundle: Option<PathBuf>,
    /// The driver of readiness in place of io_uring, as the machine key `net-driver = "epoll"` chooses.
    pub readiness: bool,
    /// The proxies of the requests, from the variables of the environment.
    pub proxies: Proxies,
    /// No request leaves the process, as the machine key `offline` says: each fails with [`Error::Offline`] at once,
    /// and the network thread never starts.
    pub offline: bool,
}

impl Config {
    /// The driver that this configuration chooses on this host.
    pub fn driver(&self) -> io::Result<Driver> {
        match self.readiness {
            true => Driver::readiness(),
            false => Driver::new(),
        }
    }
}

/// The client of one process.
#[derive(Debug)]
pub struct Net {
    config: Config,
    /// The network thread, once the first request started it.
    thread: OnceLock<Started>,
}

#[derive(Debug)]
struct Started {
    inbox: Arc<Inbox>,
    handle: Option<thread::JoinHandle<()>>,
}

/// The commands for the network thread, its waker once it has one, and the count of connections that it opened.
#[derive(Debug, Default)]
struct Inbox {
    commands: Mutex<Commands>,
    waker: OnceLock<Waker>,
    opened: AtomicU64,
}

#[derive(Debug, Default)]
struct Commands {
    pending: Vec<Command>,
    closed: Option<Error>,
}

impl Inbox {
    fn send(&self, command: Command) {
        let mut commands = self.commands.lock();
        if let Some(error) = commands.closed.clone() {
            drop(commands);
            command.refuse(&error);
            return;
        }
        commands.pending.push(command);
        drop(commands);
        self.signal();
    }

    fn signal(&self) {
        if let Some(waker) = self.waker.get() {
            waker.wake();
        }
    }

    fn take(&self) -> Vec<Command> {
        mem::take(&mut self.commands.lock().pending)
    }

    /// Refuses queued and future requests after the network thread fails.
    fn close(&self, error: &Error) {
        let pending = {
            let mut commands = self.commands.lock();
            commands.closed = Some(error.clone());
            mem::take(&mut commands.pending)
        };
        for command in pending {
            command.refuse(error);
        }
    }
}

impl std::task::Wake for Inbox {
    fn wake(self: Arc<Self>) {
        self.signal();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.signal();
    }
}

/// The parts of one response, and why it failed.
type Parts = rt::Sender<Result<Part, Error>>;

#[derive(Debug)]
enum Command {
    Fetch {
        id: u64,
        request: Request,
        file: Option<Arc<Staged>>,
        parts: Parts,
    },
    Consumed {
        id: u64,
        count: usize,
    },
    Cancel {
        id: u64,
    },
    Resolved {
        origin: usize,
        deadline: Instant,
        addresses: io::Result<Vec<SocketAddr>>,
    },
    Stop,
}

impl Command {
    fn refuse(self, error: &Error) {
        if let Self::Fetch { parts, .. } = self {
            parts.send(Err(error.clone()));
        }
    }
}

/// The response of a request, as its parts arrive. A drop before the end cancels the request.
#[derive(Debug)]
pub struct Response {
    id: u64,
    parts: rt::Receiver<Result<Part, Error>>,
    inbox: Arc<Inbox>,
    ended: bool,
}

impl Response {
    /// The next part: the head, then each chunk of the body. `None` after the end of the body.
    ///
    /// # Errors
    ///
    /// The request failed, also after its head.
    pub async fn next(&mut self) -> Result<Option<Part>, Error> {
        if self.ended {
            return Ok(None);
        }
        match self.parts.next().await {
            Some(Ok(part)) => {
                if let Part::Body(bytes) = &part {
                    self.inbox.send(Command::Consumed {
                        id: self.id,
                        count: bytes.len(),
                    });
                }
                Ok(Some(part))
            }
            Some(Err(error)) => {
                self.ended = true;
                Err(error)
            }
            None => {
                self.ended = true;
                Ok(None)
            }
        }
    }
}

impl Drop for Response {
    fn drop(&mut self) {
        if !self.ended {
            self.inbox.send(Command::Cancel { id: self.id });
        }
    }
}

impl Net {
    /// A client that starts no thread until its first request.
    #[must_use]
    pub fn new(config: Config) -> Self {
        Self {
            config,
            thread: OnceLock::new(),
        }
    }

    /// Whether the client sends no request.
    #[must_use]
    pub const fn offline(&self) -> bool {
        self.config.offline
    }

    /// The count of connections that the client opened: one for each origin of HTTP/2 while its streams last.
    #[must_use]
    pub fn opened(&self) -> u64 {
        self.thread
            .get()
            .map_or(0, |started| started.inbox.opened.load(Ordering::Relaxed))
    }

    /// Starts `request`. Its parts come through the response. An offline client starts none: the response fails with
    /// [`Error::Offline`].
    pub fn fetch(&self, request: Request) -> Response {
        self.start(request, None)
    }

    /// Sends the header in `request` followed by a staged file. Poll the file reader until the response ends.
    pub(crate) fn upload<'a>(
        &self,
        request: Request,
        runtime: &'a rt::Context,
        archive: (std::fs::File, usize),
    ) -> (Response, impl Future<Output = io::Error> + use<'a>) {
        let (file, ranges) = Staged::new(archive.1);
        let response = self.start(request, Some(Arc::clone(&file)));
        let inbox = Arc::clone(&response.inbox);
        (response, file.serve(runtime, archive.0, ranges, move || inbox.signal()))
    }

    fn start(&self, request: Request, file: Option<Arc<Staged>>) -> Response {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if self.config.offline {
            let (parts, receiver) = rt::channel();
            parts.send(Err(Error::Offline));
            return Response {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                parts: receiver,
                inbox: Arc::default(),
                ended: false,
            };
        }
        let started = self.thread.get_or_init(|| {
            let inbox = Arc::new(Inbox::default());
            let (config, shared) = (self.config.clone(), Arc::clone(&inbox));
            let handle = thread::Builder::new()
                .name("sr-net".to_owned())
                .spawn(move || run(config, &shared));
            if handle.is_err() {
                inbox.close(&Error::Stopped);
            }
            Started {
                inbox,
                handle: handle.ok(),
            }
        });
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (parts, receiver) = rt::channel();
        started.inbox.send(Command::Fetch {
            id,
            request,
            file,
            parts,
        });
        Response {
            id,
            parts: receiver,
            inbox: Arc::clone(&started.inbox),
            ended: false,
        }
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        if let Some(started) = self.thread.get_mut() {
            started.inbox.send(Command::Stop);
            if let Some(handle) = started.handle.take() {
                // Drop has no caller for a panic from the network thread.
                drop(handle.join());
            }
        }
    }
}

/// An `http` or `https` URL, as RFC 3986 reads it, with the parts that a request needs.
///
/// The host is a name of letters, digits, `-`, `.`, `_`, and `~`, or an IPv6 address in brackets. The path and the
/// query hold only the characters of RFC 3986, and each `%` comes before two hex digits. A URL with credentials
/// (`user@`) is refused, because a registry gives them through its credential provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    https: bool,
    host: String,
    port: u16,
    /// The host as the URL writes it, in lower case, and the port when it is not the default.
    authority: String,
    path: String,
}

impl Url {
    /// Parses `url` with case-insensitive `http://` or `https://` and a host. Port, path, query, and fragment are
    /// optional. Requests omit the fragment.
    ///
    /// # Errors
    ///
    /// [`Error::Url`] with the text, for each other form.
    pub fn parse(url: &str) -> Result<Self, Error> {
        let refuse = || Error::Url(url.to_owned());
        let (https, rest) = match url.split_once("://") {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => (true, rest),
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") => (false, rest),
            _ => return Err(refuse()),
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, rest) = rest.split_at(end);
        let (path, fragment) = rest.split_once('#').unwrap_or((rest, ""));
        if !text(path) || !text(fragment) {
            return Err(refuse());
        }
        let (host, port) = match authority.strip_prefix('[') {
            Some(v6) => {
                let (host, after) = v6.split_once(']').ok_or_else(refuse)?;
                host.parse::<std::net::Ipv6Addr>().map_err(|_| refuse())?;
                match after {
                    "" => (host, None),
                    after => (host, Some(after.strip_prefix(':').ok_or_else(refuse)?)),
                }
            }
            None => {
                let (host, port) = match authority.split_once(':') {
                    Some((host, port)) => (host, Some(port)),
                    None => (authority, None),
                };
                if host.is_empty()
                    || !host
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
                {
                    return Err(refuse());
                }
                (host, port)
            }
        };
        let default = if https { 443 } else { 80 };
        // An empty port is the default (RFC 3986, Section 3.2.3).
        let port = match port {
            Some(port) if !port.is_empty() => {
                if !port.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(refuse());
                }
                port.parse::<u16>().ok().filter(|&port| port != 0).ok_or_else(refuse)?
            }
            _ => default,
        };
        let host = host.to_ascii_lowercase();
        let mut authority = match host.contains(':') {
            true => format!("[{host}]"),
            false => host.clone(),
        };
        if port != default {
            write!(authority, ":{port}").unwrap_or_default();
        }
        let path = match path.starts_with('/') {
            true => path.to_owned(),
            false => format!("/{path}"),
        };
        Ok(Self {
            https,
            host,
            port,
            authority,
            path,
        })
    }

    /// Whether the scheme is `https`.
    #[must_use]
    pub fn https(&self) -> bool {
        self.https
    }

    /// The host in lower case, with no brackets around an IPv6 address.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port: the one that the URL writes, else 443 for `https` and 80 for `http`.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The path and the query, at least `/`.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether `other` has the same origin: the scheme, the host, and the port.
    fn same_origin(&self, other: &Self) -> bool {
        (self.https, &self.host, self.port) == (other.https, &other.host, other.port)
    }

    /// The URL that `reference` names from this one (RFC 3986, Section 5.2), with no fragment.
    pub(crate) fn join(&self, reference: &str) -> Result<Self, Error> {
        let scheme = if self.https { "https" } else { "http" };
        // A reference with a scheme names its URL whole (RFC 3986, Section 4.3).
        if (reference.split_once(':')).is_some_and(|(scheme, _)| !scheme.contains(['/', '?', '#'])) {
            return Self::parse(reference);
        }
        if reference.starts_with("//") {
            return Self::parse(&format!("{scheme}:{reference}"));
        }
        let reference = reference.split('#').next().unwrap_or_default();
        let (path, query) = match reference.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (reference, None),
        };
        let (base, base_query) = match self.path.split_once('?') {
            Some((base, query)) => (base, Some(query)),
            None => (self.path.as_str(), None),
        };
        let (path, query) = match path {
            "" => (base.to_owned(), query.or(base_query)),
            path if path.starts_with('/') => (dots(path), query),
            path => {
                let directory = (base.rfind('/')).and_then(|at| base.get(..=at)).unwrap_or("/");
                (dots(&format!("{directory}{path}")), query)
            }
        };
        let query = query.map(|query| format!("?{query}")).unwrap_or_default();
        Self::parse(&format!("{scheme}://{}{path}{query}", self.authority))
    }
}

/// `path` with its `.` and `..` segments removed (RFC 3986, Section 5.2.4). The path starts with `/`.
pub(crate) fn dots(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/').skip(1) {
        match segment {
            "." => {}
            ".." => drop(out.pop()),
            segment => out.push(segment),
        }
    }
    // A last `.` or `..` keeps the `/` before it.
    if path.ends_with("/.") || path.ends_with("/..") {
        out.push("");
    }
    format!("/{}", out.join("/"))
}

impl std::fmt::Display for Url {
    /// The URL with no fragment, its scheme and host in lower case, and its port only when it is not the default. It
    /// reads back as the same URL.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scheme = if self.https { "https" } else { "http" };
        write!(formatter, "{scheme}://{}{}", self.authority, self.path)
    }
}

/// Whether `text` uses valid path, query, or fragment characters (RFC 3986, Sections 3.3 to 3.5). Requires two hex
/// digits after each `%`.
fn text(text: &str) -> bool {
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        let fits = match byte {
            b'%' => {
                bytes.next().is_some_and(|high| high.is_ascii_hexdigit())
                    && bytes.next().is_some_and(|low| low.is_ascii_hexdigit())
            }
            _ => byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&byte),
        };
        if !fits {
            return false;
        }
    }
    true
}

/// One origin: a scheme, a host, and a port.
#[derive(Debug)]
struct Origin {
    https: bool,
    host: String,
    port: u16,
    /// The proxy that carries each of its requests.
    proxy: Option<Proxy>,
    /// The addresses of its peer, once known.
    addresses: Option<Vec<SocketAddr>>,
    /// The deadline includes admission, system lookup, TCP and the handshake.
    lookup: Option<Lookup>,
    /// The race of the connect in progress, and when it fails.
    race: Option<(Race, Instant)>,
    /// The requests that no connection carries yet, most urgent first.
    queue: VecDeque<u64>,
}

#[derive(Clone, Copy, Debug)]
struct Lookup {
    deadline: Instant,
    admitted: bool,
}

impl Origin {
    /// The host and the port that each of its connects reaches: its proxy, else itself.
    fn peer(&self) -> (&str, u16) {
        (self.proxy.as_ref()).map_or((&self.host, self.port), |proxy| (&proxy.host, proxy.port))
    }
}

#[derive(Debug)]
struct Pending {
    request: Request,
    file: Option<Arc<Staged>>,
    url: Url,
    origin: usize,
    parts: Parts,
    /// The body bytes that its consumer holds.
    held: usize,
    /// Whether its head came, after which a retry is not safe.
    head: bool,
    retries: u8,
    /// When it queues again, while a retry, a redirect, or a resume waits.
    wait: Option<Instant>,
    redirects: u8,
    /// The body bytes that its consumer was given, from which a resume asks for the rest.
    received: u64,
    /// What `if-range` names in a resume: the strong `etag` of its head, else its `last-modified`.
    validator: Option<Vec<u8>>,
    /// The resumes in a row, and the bytes since the last one.
    resumes: u8,
    since: u64,
    /// The bytes of the body of a resume to drop: a server that ignored the range sent the entity whole again.
    skip: u64,
    /// The error that stopped the download, while it resumes.
    cause: Option<Error>,
}

impl Pending {
    fn payload(&self) -> Option<Payload> {
        self.request.body.clone().map(|head| Payload {
            head,
            file: self.file.clone(),
        })
    }
}

/// What a socket of the driver is.
#[derive(Debug)]
enum Socket {
    /// An attempt of the race of an origin.
    Attempt(usize),
    /// An open connection.
    Connection(Box<Connection>),
}

/// One connection, with its TLS session and its engine.
#[derive(Debug)]
struct Connection {
    origin: usize,
    /// The handshake of its proxy, until its tunnel opens.
    tunnel: Option<Tunnel>,
    tls: Option<tls::Session>,
    engine: Engine,
    /// The bytes to send once the send in flight ends.
    outbox: Vec<u8>,
    /// An empty buffer for the next send, while no send is in flight.
    spare: Option<Vec<u8>>,
    /// The length of the buffer of the receive in flight, when one is.
    receiving: Option<usize>,
    /// The receive buffer of a connection with no TLS, while no receive is in flight.
    plain: Option<Vec<u8>>,
    /// When the TLS handshake fails.
    deadline: Option<Instant>,
    /// While the connection owes bytes to a consumer: the start of the window of the stall check, and the bytes
    /// received in it, with the body bytes of each send that ended.
    window: Option<(Instant, u64)>,
    /// The body bytes of the send in flight.
    flight: usize,
}

#[derive(Debug)]
enum Engine {
    /// The TLS handshake or the handshake of a proxy is in progress, so the protocol is not known.
    Handshake,
    /// HTTP/1.1, with the request in flight.
    H1 {
        connection: Box<h1::Connection>,
        request: Option<u64>,
        block: Block,
    },
    H2(Box<h2::Connection>),
}

impl Engine {
    fn h1() -> Result<Self, Error> {
        let connection = h1::Connection::new(HEADER_LIST as usize).map_err(Error::Http1)?;
        Ok(Self::H1 {
            connection: Box::new(connection),
            request: None,
            block: Block::default(),
        })
    }

    fn h2() -> Result<Self, Error> {
        let connection = h2::Connection::new(h2::Config {
            stream_window: STREAM_WINDOW,
            connection_window: CONNECTION_WINDOW,
            header_list: HEADER_LIST,
        });
        Ok(Self::H2(Box::new(connection.map_err(Error::Http2)?)))
    }

    /// The requests that the connection carries.
    fn requests(&self) -> impl Iterator<Item = u64> {
        let (one, more) = match self {
            Self::Handshake => (None, None),
            Self::H1 { request, .. } => (*request, None),
            Self::H2(connection) => (None, Some(connection.requests())),
        };
        one.into_iter().chain(more.into_iter().flatten())
    }

    /// The number of active requests when the connection takes another request now.
    fn load(&self) -> Option<usize> {
        match self {
            Self::H1 {
                connection, request, ..
            } if request.is_none() && connection.idle() => Some(0),
            Self::H2(connection) if connection.capacity() > 0 => Some(connection.requests().len()),
            Self::Handshake | Self::H1 { .. } | Self::H2(_) => None,
        }
    }

    /// Whether the connection takes another request now, or will once its handshake ends.
    fn open(&self) -> bool {
        matches!(self, Self::Handshake) || self.load().is_some()
    }
}

/// What a connection gave from the bytes of its server, for the requests that it carries.
#[derive(Debug)]
enum Delivery {
    Part(u64, Part),
    /// The response of the request ended.
    End(u64),
    /// The request failed. With `true`, no server processed it, so a retry is safe.
    Failed(u64, Error, bool),
}

struct Service {
    inbox: Arc<Inbox>,
    driver: Driver,
    config: Config,
    tls: Option<tls::Client>,
    resolver: Option<dns::Resolver>,
    origins: Vec<Origin>,
    sockets: Vec<Option<Socket>>,
    /// Each request by its ID, which rises with each request, so the oldest comes first.
    requests: BTreeMap<u64, Pending>,
    stopping: bool,
}

/// The loop of the network thread, until [`Command::Stop`].
fn run(config: Config, inbox: &Arc<Inbox>) {
    let driver = match config.driver() {
        Ok(driver) => driver,
        Err(error) => return inbox.close(&Error::Closed(Some(Arc::new(error)))),
    };
    assert!(
        inbox.waker.set(driver.waker()).is_ok(),
        "the client starts one network thread"
    );
    let mut service = Service::new(config, driver, Arc::clone(inbox));
    let mut completions = Vec::new();
    while !service.stopping {
        for command in inbox.take() {
            service.command(command);
        }
        let until = service.progress(Instant::now());
        if service.stopping {
            break;
        }
        if let Err(error) = service.driver.wait(until, &mut completions) {
            let error = Error::Closed(Some(Arc::new(error)));
            let ids: Vec<u64> = service.requests.keys().copied().collect();
            for id in ids {
                service.finish(id, Err(error.clone()));
            }
            return inbox.close(&error);
        }
        for completion in completions.drain(..) {
            service.complete(completion);
        }
    }
    inbox.close(&Error::Stopped);
}

impl Service {
    fn new(config: Config, driver: Driver, inbox: Arc<Inbox>) -> Self {
        Self {
            inbox,
            driver,
            config,
            tls: None,
            resolver: None,
            origins: Vec::new(),
            sockets: Vec::new(),
            requests: BTreeMap::new(),
            stopping: false,
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Fetch {
                id,
                request,
                file,
                parts,
            } => self.queue(id, request, file, parts),
            Command::Consumed { id, count } => self.consumed(id, count),
            Command::Cancel { id } => self.cancel(id),
            Command::Resolved {
                origin,
                deadline,
                addresses,
            } => {
                let peer = &mut self.origins[origin];
                if !peer
                    .lookup
                    .is_some_and(|lookup| lookup.admitted && lookup.deadline == deadline)
                    || Instant::now() >= deadline
                {
                    return;
                }
                peer.lookup = None;
                match addresses {
                    Ok(addresses) => {
                        peer.race = Some((Race::new(addresses.clone()), deadline));
                        peer.addresses = Some(addresses);
                    }
                    Err(error) => self.fail_queue(origin, &Error::Resolve(self.through(origin, error))),
                }
            }
            Command::Stop => {
                self.stopping = true;
                let ids: Vec<u64> = self.requests.keys().copied().collect();
                for id in ids {
                    self.finish(id, Err(Error::Stopped));
                }
            }
        }
    }

    fn queue(&mut self, id: u64, request: Request, file: Option<Arc<Staged>>, parts: Parts) {
        let url = match Url::parse(&request.url) {
            Ok(url) => url,
            Err(error) => {
                parts.send(Err(error));
                return;
            }
        };
        let origin = self.origin(&url);
        let class = request.class;
        self.requests.insert(
            id,
            Pending {
                request,
                file,
                url,
                origin,
                parts,
                held: 0,
                head: false,
                retries: 0,
                wait: None,
                redirects: 0,
                received: 0,
                validator: None,
                resumes: 0,
                since: 0,
                skip: 0,
                cause: None,
            },
        );
        self.enqueue(origin, id, class);
    }

    /// Puts request `id` in the queue of `origin`, after each queued request of its class or a more urgent one.
    fn enqueue(&mut self, origin: usize, id: u64, class: Class) {
        let requests = &self.requests;
        let queue = &mut self.origins[origin].queue;
        let at = queue.partition_point(|queued| {
            requests
                .get(queued)
                .is_some_and(|pending| pending.request.class <= class)
        });
        queue.insert(at, id);
    }

    /// The index of the origin of `url`, which this adds when it is new.
    fn origin(&mut self, url: &Url) -> usize {
        let known = (self.origins.iter())
            .position(|origin| origin.https == url.https && origin.host == url.host && origin.port == url.port);
        known.unwrap_or_else(|| {
            let mut origin = Origin {
                https: url.https,
                host: url.host.clone(),
                port: url.port,
                proxy: self.config.proxies.route(url).cloned(),
                addresses: None,
                lookup: None,
                race: None,
                queue: VecDeque::new(),
            };
            let (host, port) = origin.peer();
            origin.addresses = (host.parse::<IpAddr>().ok()).map(|ip| vec![SocketAddr::new(ip, port)]);
            self.origins.push(origin);
            self.origins.len() - 1
        })
    }

    /// `error` of a connect of `origin`, which names the proxy that the connect reached, when it has one.
    fn through(&self, origin: usize, error: io::Error) -> Arc<io::Error> {
        Arc::new(match &self.origins[origin].proxy {
            Some(proxy) => io::Error::new(error.kind(), format!("{proxy}: {error}")),
            None => error,
        })
    }

    fn pending(&mut self, id: u64) -> Option<&mut Pending> {
        self.requests.get_mut(&id)
    }

    /// Ends request `id`: with an error, or at the end of its body. Its consumer then sees the end.
    fn finish(&mut self, id: u64, result: Result<(), Error>) {
        if let Some(pending) = self.requests.remove(&id) {
            self.origins[pending.origin].queue.retain(|&queued| queued != id);
            if let Err(error) = result {
                pending.parts.send(Err(error));
            }
        }
    }

    fn fail_queue(&mut self, origin: usize, error: &Error) {
        for id in mem::take(&mut self.origins[origin].queue) {
            self.finish(id, Err(error.clone()));
        }
    }

    fn carrier(&self, id: u64) -> Option<Token> {
        self.sockets.iter().position(|socket| {
            matches!(socket, Some(Socket::Connection(connection)) if connection.engine.requests().any(|known| known == id))
        })
    }

    fn consumed(&mut self, id: u64, count: usize) {
        if let Some(pending) = self.pending(id) {
            pending.held = pending.held.saturating_sub(count);
        }
        let Some(token) = self.carrier(id) else {
            return;
        };
        if let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token)
            && let Engine::H2(connection) = &mut connection.engine
        {
            connection.consumed(id, count);
        }
    }

    /// Ends request `id`, whose consumer no longer needs it.
    fn cancel(&mut self, id: u64) {
        self.withdraw(id);
        if let Some(pending) = self.requests.remove(&id) {
            self.origins[pending.origin].queue.retain(|&queued| queued != id);
        }
    }

    /// Takes request `id` off its connection: an HTTP/2 stream resets, and an HTTP/1.1 connection closes, because its
    /// response cannot end early.
    fn withdraw(&mut self, id: u64) {
        let Some(token) = self.carrier(id) else {
            return;
        };
        if let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token) {
            match &mut connection.engine {
                Engine::H2(connection) => connection.cancel(id),
                Engine::H1 { request, .. } => {
                    *request = None;
                    self.close(token, &Error::Stopped);
                }
                Engine::Handshake => {}
            }
        }
    }

    /// Moves each origin and each connection as far as it goes. The earliest deadline, when there is one.
    fn progress(&mut self, now: Instant) -> Option<Instant> {
        // A connection that ends closes first. The steps below then take each request that it queues again, each resume
        // that it starts, and its place in the pool in this pass. Else a request can wait for a wake that never comes.
        for token in 0..self.sockets.len() {
            self.check(token, now);
        }
        let mut until: Option<Instant> = None;
        let mut soonest = |at: Option<Instant>| {
            if let Some(at) = at {
                until = Some(until.map_or(at, |until| until.min(at)));
            }
        };
        let mut due = Vec::new();
        for (id, pending) in &mut self.requests {
            match pending.wait {
                Some(at) if at <= now => {
                    pending.wait = None;
                    due.push((*id, pending.origin, pending.request.class));
                }
                at => soonest(at),
            }
        }
        for (id, origin, class) in due {
            self.enqueue(origin, id, class);
        }
        for origin in 0..self.origins.len() {
            self.assign(origin);
            soonest(self.connect(origin, now));
        }
        if let Some(resolver) = &mut self.resolver {
            resolver.poll(&self.inbox);
        }
        for token in 0..self.sockets.len() {
            let Some(Some(Socket::Connection(connection))) = self.sockets.get(token) else {
                continue;
            };
            soonest(connection.deadline);
            soonest(connection.window.map(|(since, _)| since + STALL));
            self.flush(token);
        }
        until
    }

    /// Closes the connection of `token` when its handshake passed its deadline, when it carries no more requests, or
    /// when it stalled. Else it keeps the window of its stall check.
    fn check(&mut self, token: Token, now: Instant) {
        let requests = &self.requests;
        let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token) else {
            return;
        };
        // A connection after a GOAWAY of its server, or one that its server closes after the response, carries no more
        // requests.
        let spent = match &connection.engine {
            Engine::H2(connection) => connection.capacity() == 0 && connection.requests().len() == 0,
            Engine::H1 {
                connection, request, ..
            } => request.is_none() && !connection.idle(),
            Engine::Handshake => false,
        };
        // Stall timing starts when a connection owes bytes to consumers. Full consumer windows stop servers without
        // stalling. Streams awaiting turns on busy connections also do not stall.
        let (stream, all) = match connection.engine {
            Engine::H2(_) => (STREAM_WINDOW as usize / 2, CONNECTION_WINDOW as usize / 2),
            _ => (HELD, HELD),
        };
        let (mut sum, mut short) = (0, false);
        for pending in connection.engine.requests().filter_map(|id| requests.get(&id)) {
            sum += pending.held;
            short |= pending.held < stream;
        }
        let owed = sum < all && short;
        let ended = match connection.window {
            Some((since, bytes)) if owed && since + STALL <= now => Some(bytes),
            _ => None,
        };
        let stalled = ended.is_some_and(|bytes| bytes < FLOOR * STALL.as_secs());
        if !owed {
            connection.window = None;
        } else if connection.window.is_none() || ended.is_some() {
            connection.window = Some((now, 0));
        }
        match connection.deadline {
            Some(at) if at <= now => self.close(token, &Error::Closed(Some(Arc::new(io::ErrorKind::TimedOut.into())))),
            _ if spent => self.close(token, &Error::Closed(None)),
            _ if stalled => self.close(token, &Error::Stalled),
            _ => {}
        }
    }

    /// Gives the queued requests of `origin` to each of its connections that takes one now.
    fn assign(&mut self, origin: usize) {
        if self.origins[origin].queue.is_empty() {
            return;
        }
        let mut failed = Vec::new();
        // An `http` request through an HTTP proxy names its whole URL, with the credentials of the proxy.
        let forward = (self.origins[origin].proxy.as_ref()).filter(|proxy| proxy.kind == Kind::Http);
        let forward = forward.filter(|_| !self.origins[origin].https);
        let (absolute, authorization) = (forward.is_some(), forward.and_then(Proxy::authorization));
        let mut order: Vec<usize> = (0..self.sockets.len()).collect();
        order.sort_by_key(|&token| match self.sockets.get(token) {
            Some(Some(Socket::Connection(connection))) if connection.origin == origin => {
                connection.engine.load().unwrap_or(usize::MAX)
            }
            _ => usize::MAX,
        });
        for token in order {
            if self.origins[origin].queue.is_empty() {
                break;
            }
            let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token) else {
                continue;
            };
            if connection.origin != origin || connection.engine.load().is_none() {
                continue;
            }
            let queue = &mut self.origins[origin].queue;
            let requests = &self.requests;
            match &mut connection.engine {
                Engine::H2(connection) => {
                    while connection.capacity() > 0
                        && let Some(id) = queue.pop_front()
                    {
                        let Some(pending) = requests.get(&id) else {
                            continue;
                        };
                        let url = &pending.url;
                        let scheme: &[u8] = if url.https { b"https" } else { b"http" };
                        let mut fields: Vec<(&[u8], &[u8])> = vec![
                            (b":method", pending.request.method.token()),
                            (b":scheme", scheme),
                            (b":authority", url.authority.as_bytes()),
                            (b":path", url.path.as_bytes()),
                            (b"user-agent", AGENT.as_bytes()),
                            (b"priority", pending.request.class.priority().as_bytes()),
                        ];
                        for (name, value) in &pending.request.fields {
                            fields.push((name.as_bytes(), value.as_bytes()));
                        }
                        let resume = resume(pending);
                        if let Some((range, validator)) = &resume {
                            fields.push((b"range", range.as_bytes()));
                            fields.push((b"if-range", validator));
                        }
                        if let Err(error) = connection.request(id, &fields, pending.payload()) {
                            failed.push((id, Error::Http2(error)));
                        }
                    }
                }
                Engine::H1 {
                    connection, request, ..
                } => {
                    let Some(id) = queue.pop_front() else {
                        continue;
                    };
                    let Some(pending) = requests.get(&id) else {
                        continue;
                    };
                    let whole = absolute.then(|| pending.url.to_string());
                    let mut fields: Vec<(&[u8], &[u8])> = vec![
                        (b":method", pending.request.method.token()),
                        (b":authority", pending.url.authority.as_bytes()),
                        (b":path", whole.as_deref().unwrap_or(&pending.url.path).as_bytes()),
                        (b"user-agent", AGENT.as_bytes()),
                    ];
                    if let Some(authorization) = &authorization {
                        fields.push((b"proxy-authorization", authorization.as_bytes()));
                    }
                    for (name, value) in &pending.request.fields {
                        fields.push((name.as_bytes(), value.as_bytes()));
                    }
                    let resume = resume(pending);
                    if let Some((range, validator)) = &resume {
                        fields.push((b"range", range.as_bytes()));
                        fields.push((b"if-range", validator));
                    }
                    match connection.request(&fields, pending.payload()) {
                        Ok(()) => {
                            *request = Some(id);
                        }
                        Err(error) => failed.push((id, Error::Http1(error))),
                    }
                }
                Engine::Handshake => {}
            }
        }
        for (id, error) in failed {
            self.finish(id, Err(error));
        }
    }

    /// Starts what the connect of `index` needs next: its resolve, or the next attempt of its race. The time of its
    /// next step, when it waits for one.
    fn connect(&mut self, index: usize, now: Instant) -> Option<Instant> {
        let mut open = 0;
        let mut taking = false;
        for socket in self.sockets.iter().flatten() {
            if let Socket::Connection(connection) = socket
                && connection.origin == index
            {
                open += 1;
                taking |= connection.engine.open();
            }
        }
        let origin = &mut self.origins[index];
        let wanted = !origin.queue.is_empty() && !taking && open < POOL;
        if !wanted {
            origin.lookup = None;
            if origin.race.is_some() {
                self.end_race(index, None);
            }
            return None;
        }
        if origin.race.is_none() {
            match &origin.addresses {
                Some(addresses) => origin.race = Some((Race::new(addresses.clone()), now + DEADLINE)),
                None => {
                    return self.lookup(index, now, |host, port| {
                        (host, port).to_socket_addrs().map(Iterator::collect)
                    });
                }
            }
        }
        let (mut race, deadline) = self.origins[index].race.take()?;
        if deadline <= now {
            self.end_race(index, None);
            self.fail_queue(
                index,
                &Error::Connect(self.through(index, io::ErrorKind::TimedOut.into())),
            );
            return None;
        }
        loop {
            match race.step(now) {
                Step::Start(address) => match self.driver.connect(address) {
                    Ok(token) => self.place(token, Socket::Attempt(index)),
                    Err(error) => race.failed(error),
                },
                Step::Wait(at) => {
                    self.origins[index].race = Some((race, deadline));
                    return Some(at.map_or(deadline, |at| at.min(deadline)));
                }
                Step::Failed(error) => {
                    self.fail_queue(index, &Error::Connect(self.through(index, error)));
                    return None;
                }
            }
        }
    }

    /// Admits a system lookup before the connection deadline of its origin.
    fn lookup(
        &mut self,
        index: usize,
        now: Instant,
        resolve: impl FnOnce(&str, u16) -> io::Result<Vec<SocketAddr>> + Send + 'static,
    ) -> Option<Instant> {
        let origin = &mut self.origins[index];
        let lookup = *origin.lookup.get_or_insert_with(|| Lookup {
            deadline: now + DEADLINE,
            admitted: false,
        });
        let result = if now >= lookup.deadline {
            Err(io::ErrorKind::TimedOut.into())
        } else if lookup.admitted {
            return Some(lookup.deadline);
        } else {
            let pool = match &mut self.resolver {
                Some(pool) => Ok(pool),
                None => dns::Resolver::new().map(|pool| self.resolver.insert(pool)),
            };
            pool.and_then(|pool| pool.submit(index, lookup.deadline, origin.peer(), resolve))
        };
        match result {
            Ok(admitted) => {
                origin.lookup = Some(Lookup { admitted, ..lookup });
                Some(lookup.deadline)
            }
            Err(error) => {
                origin.lookup = None;
                self.fail_queue(index, &Error::Resolve(self.through(index, error)));
                None
            }
        }
    }

    /// Ends the race of `index`: closes each attempt but `winner`.
    fn end_race(&mut self, index: usize, winner: Option<Token>) {
        self.origins[index].race = None;
        for token in 0..self.sockets.len() {
            if Some(token) != winner && matches!(self.sockets[token], Some(Socket::Attempt(origin)) if origin == index)
            {
                self.sockets[token] = None;
                self.driver.close(token);
            }
        }
    }

    fn place(&mut self, token: Token, socket: Socket) {
        if self.sockets.len() <= token {
            self.sockets.resize_with(token + 1, || None);
        }
        self.sockets[token] = Some(socket);
    }

    fn complete(&mut self, completion: Completion) {
        match completion {
            Completion::Connected { token, result } => self.connected(token, result),
            Completion::Sent { token, result } => match result {
                Ok(buffer) => {
                    if let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token) {
                        connection.spare = Some(buffer);
                        let flight = mem::take(&mut connection.flight);
                        if let Some((_, bytes)) = &mut connection.window {
                            *bytes += flight as u64;
                        }
                    }
                }
                Err(error) => self.close(token, &Error::Closed(Some(Arc::new(error)))),
            },
            Completion::Received { token, result } => match result {
                Ok(buffer) => self.received(token, buffer),
                Err(error) => self.close(token, &Error::Closed(Some(Arc::new(error)))),
            },
            Completion::Woken => {}
        }
    }

    fn connected(&mut self, token: Token, result: io::Result<()>) {
        let Some(Some(Socket::Attempt(index))) = self.sockets.get(token) else {
            return;
        };
        let index = *index;
        if let Err(error) = result {
            self.sockets[token] = None;
            self.driver.close(token);
            if let Some((race, _)) = &mut self.origins[index].race {
                race.failed(error);
            }
            return;
        }
        let deadline = self.origins[index]
            .race
            .as_ref()
            .expect("a connect belongs to a live race")
            .1;
        if Instant::now() >= deadline {
            self.end_race(index, None);
            self.fail_queue(
                index,
                &Error::Connect(self.through(index, io::ErrorKind::TimedOut.into())),
            );
            return;
        }
        self.end_race(index, Some(token));
        self.inbox.opened.fetch_add(1, Ordering::Relaxed);
        // A proxy carries an `https` origin and each origin of SOCKS5 through a tunnel, and TLS starts once it opens.
        let origin = &self.origins[index];
        let tunnel = (origin.proxy.as_ref())
            .filter(|proxy| proxy.kind == Kind::Socks5 || origin.https)
            .map(|proxy| Tunnel::new(proxy, &origin.host, origin.port));
        let failed = |service: &mut Self, error: &Error| {
            service.sockets[token] = None;
            service.driver.close(token);
            service.fail_queue(index, error);
        };
        let (tunnel, tls, engine, deadline) = match (tunnel, self.origins[index].https) {
            (Some(Ok(tunnel)), _) => (Some(tunnel), None, Engine::Handshake, Some(deadline)),
            (Some(Err(rule)), _) => return failed(self, &self.refused(index, rule)),
            (None, true) => match self.session(index) {
                Ok(session) => (None, Some(session), Engine::Handshake, Some(deadline)),
                Err(error) => return failed(self, &Error::Tls(Arc::new(error))),
            },
            (None, false) => match Engine::h1() {
                Ok(engine) => (None, None, engine, None),
                Err(error) => return failed(self, &error),
            },
        };
        self.sockets[token] = Some(Socket::Connection(Box::new(Connection {
            origin: index,
            tunnel,
            tls,
            engine,
            outbox: Vec::new(),
            spare: Some(Vec::new()),
            receiving: None,
            plain: None,
            deadline,
            window: None,
            flight: 0,
        })));
    }

    /// The error of a tunnel to `origin` that its proxy refused, as `cause` says.
    fn refused(&self, origin: usize, cause: &str) -> Error {
        let proxy = self.origins[origin]
            .proxy
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default();
        Error::Connect(Arc::new(io::Error::other(format!(
            "{proxy} refused the tunnel: {cause}"
        ))))
    }

    /// A TLS session with the host of `origin`. The first session makes the client, which loads the trust.
    fn session(&mut self, origin: usize) -> Result<tls::Session, tls::Error> {
        if self.tls.is_none() {
            let trust = match &self.config.bundle {
                Some(path) => tls::Trust::Bundle(path),
                None => tls::Trust::Host,
            };
            self.tls = Some(tls::Client::new(trust)?);
        }
        match &self.tls {
            Some(client) => client.session(&self.origins[origin].host),
            None => Err(tls::Error::Verifier("no client".to_owned())),
        }
    }

    /// Moves the bytes of the engine of `token` through TLS to the driver, and keeps a receive in flight.
    fn flush(&mut self, token: Token) {
        let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token) else {
            return;
        };
        let mut plain = Vec::new();
        // The engine gives its bytes only while no send is in flight, so a body goes out as the socket takes it.
        let idle = connection.spare.is_some();
        let body = match &mut connection.engine {
            Engine::H1 { connection, .. } if idle => connection.transmit(&mut plain),
            Engine::H2(connection) if idle => connection.transmit(&mut plain),
            _ => 0,
        };
        if let Some(tunnel) = &mut connection.tunnel {
            tunnel.transmit(&mut plain);
        }
        let sealed = match &mut connection.tls {
            Some(session) => {
                let sealed = match plain.is_empty() {
                    true => Ok(()),
                    false => session.send(&plain),
                };
                session.transmit(&mut connection.outbox);
                sealed
            }
            None => {
                connection.outbox.append(&mut plain);
                Ok(())
            }
        };
        if let Err(error) = sealed {
            return self.close(token, &Error::Tls(Arc::new(error)));
        }
        if !connection.outbox.is_empty()
            && let Some(mut buffer) = connection.spare.take()
        {
            mem::swap(&mut buffer, &mut connection.outbox);
            connection.flight = body;
            self.driver.send(token, buffer);
        }
        let room = match &connection.engine {
            Engine::H1 { request: Some(id), .. } => self.requests.get(id).is_none_or(|pending| pending.held < HELD),
            // A server that asks for answers and reads none of them gets no more reads.
            Engine::H2(connection) => connection.pending() < HELD,
            _ => true,
        };
        if connection.receiving.is_none() && room {
            let buffer = match &mut connection.tls {
                Some(session) => session.buffer(),
                None => connection.plain.take().unwrap_or_else(|| Vec::with_capacity(RECEIVE)),
            };
            connection.receiving = Some(buffer.len());
            self.driver.receive(token, buffer);
        }
    }

    /// Takes the bytes of a receive of `token` into its TLS session and its engine, and gives each part to its
    /// consumer.
    fn received(&mut self, token: Token, mut buffer: Vec<u8>) {
        let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token) else {
            return;
        };
        if let Some(deadline) = connection.deadline
            && Instant::now() >= deadline
        {
            return self.check(token, deadline);
        }
        let before = connection.receiving.take();
        let end = before == Some(buffer.len());
        if let Some((_, bytes)) = &mut connection.window {
            *bytes += buffer.len().saturating_sub(before.unwrap_or_default()) as u64;
        }
        if connection.tunnel.is_some() {
            return self.tunneled(token, buffer, end);
        }
        let mut deliveries = Vec::new();
        let mut broken = None;
        let Connection {
            tls,
            engine,
            deadline,
            plain,
            ..
        } = &mut **connection;
        match tls {
            Some(session) => {
                // A server can send bytes right after its Finished, before ALPN names the engine, so they wait.
                let mut early = Vec::new();
                let read = session.received(buffer, &mut |plaintext| match engine {
                    Engine::Handshake => early.extend_from_slice(plaintext),
                    _ if broken.is_none() => broken = feed(engine, plaintext, &mut deliveries).err(),
                    _ => {}
                });
                if let Err(error) = read {
                    broken = Some(Error::Tls(Arc::new(error)));
                }
                if matches!(engine, Engine::Handshake) && !session.handshaking() && broken.is_none() {
                    *deadline = None;
                    broken = match session.h2() {
                        true => Engine::h2(),
                        false => Engine::h1(),
                    }
                    .and_then(|started| {
                        *engine = started;
                        feed(engine, &early, &mut deliveries)
                    })
                    .err();
                }
            }
            None => {
                broken = feed(engine, &buffer, &mut deliveries).err();
                buffer.clear();
                *plain = Some(buffer);
            }
        }
        // The server sends nothing after its `close_notify` (RFC 8446, Section 6.1). So the connection ends there, and a
        // reset that follows it cuts nothing.
        let end = end || tls.as_ref().is_some_and(|session| session.closed());
        // A body that ends with the connection ends here.
        if end
            && broken.is_none()
            && let Engine::H1 {
                connection, request, ..
            } = engine
            && let Some(id) = *request
        {
            let mut ended = false;
            let closed = connection.closed(&mut |event| ended |= matches!(event, h1::Event::End));
            if ended && tls.as_ref().is_some_and(|session| !session.closed()) {
                broken = Some(Error::Http1(h1::Error { rule: CUT }));
            } else if ended {
                deliveries.push(Delivery::End(id));
                *request = None;
            } else if let Err(error) = closed {
                broken = Some(Error::Http1(error));
            }
        }
        for delivery in deliveries {
            self.deliver(delivery);
        }
        if let Some(error) = broken {
            self.close(token, &error);
        } else if end {
            self.close(token, &Error::Closed(None));
        }
    }

    /// Takes the bytes of a receive of `token` while its tunnel opens. Once it opens, the connection carries its origin,
    /// through TLS for `https`, which starts its handshake, and each byte that came after the tunnel opened. A proxy that
    /// refuses the tunnel, or closes before it opens, fails each queued request of the origin.
    fn tunneled(&mut self, token: Token, mut buffer: Vec<u8>, end: bool) {
        let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token) else {
            return;
        };
        let origin = connection.origin;
        let opened = (connection.tunnel.as_mut()).map(|tunnel| tunnel.receive(&buffer));
        buffer.clear();
        connection.plain = Some(buffer);
        let early = match opened {
            Some(Ok(Some(early))) => early,
            Some(Ok(None)) if !end => return,
            Some(Ok(None)) => return self.close(token, &self.refused(origin, "it closed the connection")),
            Some(Err(cause)) => return self.close(token, &self.refused(origin, &cause)),
            None => return,
        };
        let session = match self.origins[origin].https {
            true => match self.session(origin) {
                Ok(session) => Some(session),
                Err(error) => return self.close(token, &Error::Tls(Arc::new(error))),
            },
            false => None,
        };
        let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token) else {
            return;
        };
        connection.tunnel = None;
        if session.is_none() {
            (connection.engine, connection.deadline) = match Engine::h1() {
                Ok(engine) => (engine, None),
                Err(error) => return self.close(token, &error),
            };
        }
        connection.tls = session;
        if !early.is_empty() {
            let mut buffer = match &mut connection.tls {
                Some(session) => session.buffer(),
                None => connection.plain.take().unwrap_or_default(),
            };
            buffer.extend_from_slice(&early);
            self.received(token, buffer);
        }
    }

    /// Gives one delivery to the consumer of its request.
    fn deliver(&mut self, delivery: Delivery) {
        let (Delivery::Part(id, _) | Delivery::End(id) | Delivery::Failed(id, ..)) = &delivery;
        // The response of a request whose retry or redirect waits ends without its consumer.
        if self.pending(*id).is_none_or(|pending| pending.wait.is_some()) {
            return;
        }
        // A head after the head that the consumer took is the head of a resume.
        if let Delivery::Part(id, Part::Head { status, fields }) = &delivery
            && self.pending(*id).is_some_and(|pending| pending.head)
        {
            return self.resumed(*id, *status, fields);
        }
        if let Delivery::Part(id, Part::Head { status, fields }) = &delivery
            && let Some(at) = self.later(*id, *status, fields)
        {
            let id = *id;
            self.withdraw(id);
            if let Some(pending) = self.pending(id) {
                pending.retries += 1;
                pending.wait = Some(at);
            }
            return;
        }
        if let Delivery::Part(id, Part::Head { status, fields }) = &delivery
            && matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some(location) = fields.get(b"location")
            && self.redirect(*id, &String::from_utf8_lossy(location))
        {
            return;
        }
        match delivery {
            Delivery::Part(id, Part::Body(mut bytes)) => {
                let Some(pending) = self.pending(id) else {
                    return;
                };
                let skipped = usize::try_from(pending.skip).unwrap_or(usize::MAX).min(bytes.len());
                pending.skip -= skipped as u64;
                if skipped > 0 {
                    bytes = bytes[skipped..].to_vec();
                }
                pending.received += bytes.len() as u64;
                pending.since += bytes.len() as u64;
                if pending.since >= PROGRESS {
                    pending.resumes = 0;
                }
                pending.held += bytes.len() + skipped;
                if !bytes.is_empty() {
                    pending.parts.send(Ok(Part::Body(bytes)));
                }
                // The bytes that no consumer takes open the window of their stream at once.
                if skipped > 0 {
                    self.consumed(id, skipped);
                }
            }
            Delivery::Part(id, head) => {
                if let Some(pending) = self.pending(id) {
                    if let Part::Head { fields, .. } = &head {
                        pending.validator = validator(fields);
                    }
                    pending.head = true;
                    pending.parts.send(Ok(head));
                }
            }
            Delivery::End(id) => self.finish(id, Ok(())),
            Delivery::Failed(id, error, safe) => self.retry(id, error, safe),
        }
    }

    /// Takes the head of a resume of request `id`. Continues on 206 at the requested offset. Also accepts 200 with
    /// the same validator, skipping bytes already delivered. Each other head ends the request with the error that
    /// stopped it.
    fn resumed(&mut self, id: u64, status: u16, fields: &Fields) {
        let Some(pending) = self.pending(id) else {
            return;
        };
        let start = (fields.get(b"content-range")).and_then(|range| {
            let range = std::str::from_utf8(range.strip_prefix(b"bytes ")?).ok()?;
            range.split_once('-')?.0.parse::<u64>().ok()
        });
        match status {
            206 if start == Some(pending.received) => {}
            200 if pending.validator.is_some() && validator(fields) == pending.validator => {
                pending.skip = pending.received;
            }
            _ => {
                let error = pending.cause.take().unwrap_or(Error::Closed(None));
                self.withdraw(id);
                self.finish(id, Err(error));
            }
        }
    }

    /// Retry timing for request `id` after head `status`. Requires a busy or failed server, remaining retries, and no
    /// body: no status sends a body again. `retry-after` must omit a delay or specify whole seconds up to
    /// `RETRY_AFTER`. Waits for the greater of server delay and backoff, plus up to half that duration. This spreads
    /// retries across clients.
    fn later(&mut self, id: u64, status: u16, fields: &Fields) -> Option<Instant> {
        let pending = self.pending(id)?;
        let busy = matches!(status, 429 | 500 | 502 | 503 | 504);
        if !busy || pending.retries >= RETRIES || pending.request.body.is_some() {
            return None;
        }
        let asked = match fields.get(b"retry-after") {
            Some(seconds) if !seconds.is_empty() && seconds.iter().all(u8::is_ascii_digit) => {
                Duration::from_secs(std::str::from_utf8(seconds).ok()?.parse().ok()?)
            }
            // A date asks for a wait that only the clock of the server knows.
            Some(_) => return None,
            None => Duration::ZERO,
        };
        if asked > RETRY_AFTER {
            return None;
        }
        Some(jittered(id, asked.max(BACKOFF * (1 << pending.retries))))
    }

    /// Sends request `id` to `location`, read against its URL, if it goes: at most `REDIRECTS` times, never from
    /// `https` to `http`, and never for a request with a body. Its credentials stay with its origin. A
    /// redirect that does not go is the response.
    fn redirect(&mut self, id: u64, location: &str) -> bool {
        let Some(pending) = self.pending(id) else {
            return false;
        };
        let goes = pending.redirects < REDIRECTS && pending.request.body.is_none();
        let next = match pending.url.join(location) {
            Ok(next) if goes && (next.https || !pending.url.https) => next,
            _ => return false,
        };
        pending.redirects += 1;
        if !next.same_origin(&pending.url) {
            (pending.request.fields).retain(|(name, _)| !CREDENTIALS.contains(&name.as_str()));
        }
        self.withdraw(id);
        let origin = self.origin(&next);
        if let Some(pending) = self.pending(id) {
            pending.url = next;
            pending.origin = origin;
            pending.wait = Some(Instant::now());
        }
        true
    }

    /// Requeues unprocessed request `id` while retries remain. Resumes downloads interrupted after headers, but no
    /// request with a body, which a resume would send again. Otherwise, fails the request.
    fn retry(&mut self, id: u64, error: Error, safe: bool) {
        let Some(pending) = self.pending(id) else {
            return;
        };
        let resumes = pending.validator.is_some() && pending.request.body.is_none();
        if safe && !pending.head && pending.retries < RETRIES {
            pending.retries += 1;
            let (origin, class) = (pending.origin, pending.request.class);
            self.enqueue(origin, id, class);
        } else if pending.head && resumes && pending.resumes < RESUMES {
            // A download that stopped after its head resumes from its offset, after the backoff of a retry.
            pending.wait = Some(jittered(id, BACKOFF * (1 << pending.resumes)));
            pending.resumes += 1;
            pending.since = 0;
            pending.cause = Some(error);
        } else {
            self.finish(id, Err(error));
        }
    }

    /// Closes the connection of `token`. Each request that it carries retries when no server processed it, else fails
    /// with `error`. A request with a body can have reached its server, so it fails.
    fn close(&mut self, token: Token, error: &Error) {
        let Some(Some(Socket::Connection(connection))) = self.sockets.get_mut(token).map(Option::take) else {
            return;
        };
        self.driver.close(token);
        if matches!(connection.engine, Engine::Handshake) {
            // The origin refused the handshake, so another connect would fail the same way.
            return self.fail_queue(connection.origin, error);
        }
        for id in connection.engine.requests() {
            let safe = self.pending(id).is_some_and(|pending| pending.request.body.is_none());
            self.retry(id, error.clone(), safe);
        }
    }
}

/// The `range` and the `if-range` of a resume of `pending`: from the bytes that its consumer has, of the entity that its
/// validator names. None for a request that no server answered yet.
fn resume(pending: &Pending) -> Option<(String, &[u8])> {
    let validator = pending.validator.as_deref().filter(|_| pending.head)?;
    Some((format!("bytes={}-", pending.received), validator))
}

/// What `if-range` takes from a head (RFC 9110, Section 13.1.5): its strong `etag`, else its `last-modified`.
fn validator(fields: &Fields) -> Option<Vec<u8>> {
    let strong = fields.get(b"etag").filter(|tag| !tag.starts_with(b"W/"));
    strong.or_else(|| fields.get(b"last-modified")).map(<[u8]>::to_vec)
}

/// The time `wait` from now, and up to half of `wait` again, by request `id`, so the retries of many clients spread.
fn jittered(id: u64, wait: Duration) -> Instant {
    let spread = u32::try_from(RandomState::new().hash_one(id) % 1024).unwrap_or(0);
    Instant::now() + wait + wait * spread / 2048
}

/// The parser borrows the input allocation. A whole body block can move to the reader after the parser releases it.
#[derive(Clone, Debug, Default)]
struct Block(Arc<Vec<u8>>);

impl AsRef<[u8]> for Block {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Block {
    fn region(&mut self, bytes: &[u8]) -> Result<rsnetwork::buffer::Lease, Error> {
        *Arc::make_mut(&mut self.0) = bytes.to_vec();
        rsnetwork::buffer::Lease::from_owner(self.clone(), self.0.capacity()).map_err(|_| {
            Error::Http1(h1::Error {
                rule: "no memory for the HTTP response",
            })
        })
    }

    fn finish(&mut self, whole: bool) -> Option<Vec<u8>> {
        if let Some(block) = Arc::get_mut(&mut self.0) {
            return whole.then_some(mem::take(block));
        }
        // A remaining view still needs the input. Release our reference even for a partial response.
        let shared = mem::take(&mut self.0);
        whole.then(|| Arc::unwrap_or_clone(shared))
    }
}

/// Gives the plaintext of the server to `engine`, and each event as a delivery for its request.
fn feed(engine: &mut Engine, plaintext: &[u8], deliveries: &mut Vec<Delivery>) -> Result<(), Error> {
    match engine {
        Engine::Handshake => Ok(()),
        Engine::H1 {
            connection,
            request,
            block,
        } => {
            let Some(id) = *request else {
                return connection.receive(plaintext, &mut |_| {}).map_err(Error::Http1);
            };
            let (mut whole, mut ended) = (false, false);
            let region = block.region(plaintext)?;
            let result = connection.receive_region(region, &mut |event| match event {
                h1::Event::Head { status, fields } => {
                    deliveries.push(Delivery::Part(id, Part::Head { status, fields }));
                }
                h1::Event::Data(bytes) if std::ptr::eq(bytes, block.as_ref()) => whole = true,
                h1::Event::Data(bytes) => deliveries.push(Delivery::Part(id, Part::Body(bytes.to_vec()))),
                h1::Event::End => ended = true,
            });
            // A block with framing or more than one event cannot be a whole body chunk.
            if let Some(bytes) = block.finish(whole) {
                deliveries.push(Delivery::Part(id, Part::Body(bytes)));
            }
            if ended {
                deliveries.push(Delivery::End(id));
                *request = None;
            }
            result.map_err(Error::Http1)
        }
        Engine::H2(connection) => connection
            .receive(plaintext, &mut |event| {
                deliveries.push(match event {
                    h2::Event::Head { id, status, fields } => Delivery::Part(id, Part::Head { status, fields }),
                    h2::Event::Data { id, bytes } => Delivery::Part(id, Part::Body(bytes)),
                    h2::Event::End { id } => Delivery::End(id),
                    h2::Event::Reset { id, code } => {
                        Delivery::Failed(id, Error::Reset(code), code == h2::REFUSED_STREAM)
                    }
                });
            })
            .map_err(Error::Http2),
    }
}

mod dns;
mod proxy;

#[cfg(test)]
mod tests;
