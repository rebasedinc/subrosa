//! The sparse index of a registry over the network: its `config.json`, then the file of each package at its
//! sparse path. Each file takes at most one conditional request in an operation. The store records each fetched file's
//! validator (ETag, otherwise modification time) and byte digest. A 304 response reuses the parsed
//! record without transfer or parsing. A file that only Cargo fetched comes from its cache in the same way.

use std::{
    ops::ControlFlow,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

use super::{CargoHome, Credentials};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, B3Stream},
    format::{credential::Operation, gzip, index},
    store::{Notes, Store},
    sys::{
        net::{
            Body, Fields,
            client::{self as net, Class, Method, Net, Part, Request},
            tls,
        },
        rt::{Bytes, Context},
    },
};

/// The most bytes of an index file or a `config.json`, as they arrive and once inflated.
const LARGEST: usize = 64 << 20;

/// The digest of a fresh response and the cache note that holds it with its HTTP validator.
#[derive(Debug)]
pub(super) struct Note {
    pub(super) digest: B3,
    pub(super) bytes: Vec<u8>,
}

/// What a request of an index file gave.
#[derive(Debug)]
pub(super) enum Fetched<T> {
    /// The bytes of the file (200), and the note to keep for it when the response has a validator.
    File(T, Option<Note>),
    /// The bytes of the file are those of the note, whose digest this is (304).
    Same(B3),
    /// The registry has no such file (404, 410, or 451): a package with no version.
    Absent,
}

/// How a read of an index file uses the copy that this machine holds: that of the store, else that of Cargo.
#[derive(Clone, Copy, Debug)]
pub(super) enum Held<'a> {
    /// The copy answers with no request, and sets this flag.
    Answers(&'a AtomicBool),
    /// The request asks whether the copy is current.
    Checked,
    /// The request sends no condition.
    Unused,
}

/// A registry response or a charged Cargo cache. A checksum log only receives HTTP bytes.
pub(super) enum Rows {
    Http(Vec<u8>),
    Cargo(index::Kept<Bytes>, usize),
}

impl From<Vec<u8>> for Rows {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Http(bytes)
    }
}

type Cache<'a, T> = (&'a CargoHome, fn(index::Kept<Bytes>, usize) -> T);

/// GETs `url`'s index file as `class`, with the registry token, if present. `held` says how the read uses the held copy.
/// Offline, that copy answers, and a file with no copy is SR7007.
pub(super) async fn file<T: From<Vec<u8>> + Send + 'static>(
    runtime: &Context,
    net: &Net,
    store: Option<(&Store, Notes)>,
    cargo: Option<Cache<'_, T>>,
    (url, token): (&str, Option<&str>),
    (class, held): (Class, Held<'_>),
) -> Result<Fetched<T>, Diagnostic> {
    let (note, lines) = match store {
        Some((store, notes)) if !matches!(held, Held::Unused) => {
            let (store, cargo, at) = (
                store.clone(),
                cargo.map(|(home, wrap)| (home.clone(), wrap)),
                url.to_owned(),
            );
            let budget = runtime.buffers().clone();
            let copy = move || match store.note(notes, &at) {
                // An empty note says that the registry has no such package.
                Some(note) => (note, None),
                None => cargo
                    .and_then(|(home, wrap)| {
                        let (etag, rows) = home.index(&at, &budget)?;
                        let mut hash = B3Stream::default();
                        let mut size = 0;
                        for row in rows.rows() {
                            hash.update(row);
                            hash.update(b"\n");
                            size += row.len() + 1;
                        }
                        let note = [hash.digest().as_bytes(), &b"t"[..], etag.as_bytes()].concat();
                        Some((note, Some(wrap(rows, size))))
                    })
                    .unwrap_or_default(),
            };
            runtime.blocking(0, copy).await
        }
        _ => Default::default(),
    };
    let copy = note.first_chunk().map(|digest| (B3::from_bytes(*digest), &note[32..]));
    let same = |digest| match lines {
        Some(lines) => Fetched::File(
            lines,
            Some(Note {
                digest,
                bytes: note.clone(),
            }),
        ),
        None => Fetched::Same(digest),
    };
    let answers = match held {
        Held::Answers(answered) if copy.is_some() => {
            answered.store(true, Relaxed);
            true
        }
        _ => net.offline(),
    };
    if answers {
        return copy
            .map(|(digest, _)| same(digest))
            .ok_or_else(|| failure(url, &net::Error::Offline));
    }
    let mut fields = vec![("accept-encoding".to_owned(), "gzip".to_owned())];
    fields.extend(token.map(|token| ("authorization".to_owned(), token.to_owned())));
    // The first byte of a validator names its field: `t` for an ETag, `m` for a time of change.
    let condition = copy.and_then(|(digest, validator)| {
        let field = match validator.first()? {
            b't' => "if-none-match",
            b'm' => "if-modified-since",
            _ => return None,
        };
        let value = std::str::from_utf8(&validator[1..]).ok()?;
        fields.push((field.to_owned(), value.to_owned()));
        Some(digest)
    });
    let (status, head, body) = send(net, (Method::Get, url, None), class, fields).await?;
    match status {
        200 => {
            let validator = (head.get(b"etag").map(|tag| (b't', tag)))
                .or_else(|| head.get(b"last-modified").map(|time| (b'm', time)));
            let note = store.and(validator).map(|(kind, value)| {
                let digest = B3::of(&body);
                let bytes = [digest.as_bytes().as_slice(), &[kind], value].concat();
                Note { digest, bytes }
            });
            Ok(Fetched::File(body.into(), note))
        }
        304 => match condition {
            Some(digest) => Ok(same(digest)),
            None => Err(failed(
                url,
                &format!("{} answered 304 to a request with no condition", origin(url)),
            )),
        },
        404 | 410 | 451 => Ok(Fetched::Absent),
        401 => Err(Diagnostic::error(
            "SR7005",
            format!("`{url}` asks for a credential that its registry did not need for its `config.json`"),
        )),
        status => Err(answered(url, status)),
    }
}

/// A provider token for an index's registry. Required when `config.json` sets `auth-required` or an uncredentialed
/// request returns 401.
pub(super) type Token = Option<String>;

/// The `config.json` of the sparse index at `base`, and the token of the registry `registry` when it asks for one,
/// which `credentials` gives. SR6006 means the origin serves no `config.json`, as with git-only indexes. Otherwise,
/// repeated 404 responses would appear as packages without versions.
pub(super) async fn configured(
    runtime: &Context,
    net: &Net,
    credentials: &Credentials,
    (registry, base): (&str, &str),
) -> Result<(index::Config, Token), Diagnostic> {
    let url = format!("{base}/config.json");
    let (mut status, _, mut body) = send(net, (Method::Get, &url, None), Class::Wait, Vec::new()).await?;
    let mut token = None;
    if status == 401 {
        let given = credentials
            .token(runtime, (registry, base), Operation::Read, None)
            .await?;
        let field = vec![("authorization".to_owned(), given.clone())];
        (status, _, body) = send(net, (Method::Get, &url, None), Class::Wait, field).await?;
        token = Some(given);
    }
    let config = config(registry, base, status, &body)?;
    if config.auth_required && token.is_none() {
        token = Some(
            credentials
                .token(runtime, (registry, base), Operation::Read, None)
                .await?,
        );
    }
    Ok((config, token))
}

/// The `config.json` of the sparse index at `base` of `registry`, which answered `status` with `body`.
fn config(registry: &str, base: &str, status: u16, body: &[u8]) -> Result<index::Config, Diagnostic> {
    let url = format!("{base}/config.json");
    if status == 401 {
        let message = format!("the registry `{registry}` refused the credential of its provider for `{url}`");
        return Err(Diagnostic::error("SR7005", message));
    }
    let config = (status == 200).then(|| index::config(body)).flatten();
    config.ok_or_else(|| {
        let message = format!("the registry `{registry}` serves no sparse index at `{base}`");
        let note = match status {
            200 => format!("`{url}` is no `config.json` of a sparse index"),
            status => format!("`{url}` answered {status}"),
        };
        Diagnostic::error("SR6006", message)
            .note(note)
            .help("name the URL of its sparse index: subrosa reads no index over git")
    })
}

/// Sends `method` to `url` with `body` as `class` with `fields`: the status, the fields, and the body of the response,
/// inflated when it comes as gzip.
pub(crate) async fn send(
    net: &Net,
    (method, url, body): (Method, &str, Option<Body>),
    class: Class,
    fields: Vec<(String, String)>,
) -> Result<(u16, Fields, Vec<u8>), Diagnostic> {
    let request = Request {
        method,
        url: url.to_owned(),
        class,
        fields,
        body,
    };
    exchange(url, net.fetch(request)).await.map_err(|ended| match ended {
        Ended::Net(error) => failure(url, &error),
        Ended::Response(error) => error,
    })
}

/// How an exchange of [`exchange`] failed.
#[derive(Debug)]
pub(crate) enum Ended {
    /// The network failed, so the caller can ask whether the server got the request.
    Net(net::Error),
    /// The response breaks a bound or its gzip.
    Response(Diagnostic),
}

/// [`send`], with the error of the network as it is.
pub(crate) async fn exchange(url: &str, mut response: net::Response) -> Result<(u16, Fields, Vec<u8>), Ended> {
    let (mut status, mut head, mut body) = (0, Fields::default(), Vec::new());
    let mut inflate: Option<gzip::Reader> = None;
    let large = || Ended::Response(failed(url, &format!("the response holds more than {LARGEST} bytes")));
    let broken = |error: gzip::Error| Ended::Response(failed(url, &format!("the gzip body is broken: {}", error.rule)));
    while let Some(part) = response.next().await.map_err(Ended::Net)? {
        match part {
            Part::Head { status: code, fields } => {
                inflate = (fields.get(b"content-encoding") == Some(b"gzip")).then(gzip::Reader::default);
                (status, head) = (code, fields);
            }
            Part::Body(bytes) => {
                match &mut inflate {
                    Some(reader) => {
                        // A body past the bound stops the inflate, so a bomb inflates no more than one give past it.
                        let mut inflated = |out: &[u8]| {
                            body.extend_from_slice(out);
                            match body.len() > LARGEST {
                                true => ControlFlow::Break(()),
                                false => ControlFlow::Continue(()),
                            }
                        };
                        reader.read(&bytes, &mut inflated).map_err(broken)?;
                    }
                    None if body.is_empty() => body = bytes,
                    None => body.extend_from_slice(&bytes),
                }
                if body.len() > LARGEST {
                    return Err(large());
                }
            }
        }
    }
    if let Some(reader) = &inflate {
        reader.finish().map_err(broken)?;
    }
    Ok((status, head, body))
}

/// The host and the port of `url`, as an error names its origin.
fn origin(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// SR7004: the request of `url` failed, as `cause` says.
fn failed(url: &str, cause: &str) -> Diagnostic {
    Diagnostic::error("SR7004", format!("cannot fetch `{url}`: {cause}"))
}

/// SR7004: the origin of `url` answered with `status`, which subrosa does not take.
pub(crate) fn answered(url: &str, status: u16) -> Diagnostic {
    failed(url, &format!("{} answered {status}", origin(url)))
}

/// Diagnostic for request `url` failing with `error`. SR7001 means roots cannot load. SR7002 means no TLS 1.3. SR7003
/// means certificate rejection. SR7007 means offline operation. Other failures use SR7004.
pub(crate) fn failure(url: &str, error: &net::Error) -> Diagnostic {
    let host = origin(url);
    let cause = match error {
        net::Error::Tls(error) => match error.cause() {
            tls::Cause::Roots => {
                let diagnostic = Diagnostic::error("SR7001", format!("cannot fetch `{url}`: {error}"));
                let searched = match &**error {
                    tls::Error::NoStore(paths) => paths.as_slice(),
                    _ => &[],
                };
                return (searched.iter())
                    .fold(diagnostic, |diagnostic, path| {
                        diagnostic.note(format!("subrosa looked for roots in `{}`", path.display()))
                    })
                    .help("install the root certificates of the host, or name a PEM bundle in the key `tls-roots`");
            }
            tls::Cause::Version => {
                return Diagnostic::error("SR7002", format!("cannot fetch `{url}`: {host} offers no TLS 1.3"))
                    .note("subrosa takes only TLS 1.3, which each registry and mirror of the ecosystem offers")
                    .help("ask the owner of the origin to turn on TLS 1.3");
            }
            tls::Cause::Certificate => {
                return Diagnostic::error(
                    "SR7003",
                    format!("cannot fetch `{url}`: the certificate of {host} is refused: {error}"),
                )
                .help(
                    "a company root goes in the store of the host, or in a PEM bundle that the key `tls-roots` names",
                );
            }
            tls::Cause::Other => format!("the TLS of {host} failed: {error}"),
        },
        net::Error::Url(_) => "it is no URL of `http` or `https` with a host".to_owned(),
        net::Error::Resolve(error) => format!("cannot find the address of {host}: {error}"),
        net::Error::Connect(error) => format!("cannot connect to {host}: {error}"),
        net::Error::Http2(error) => format!("{host} broke a rule of HTTP/2: {}", error.rule),
        net::Error::Http1(error) => format!("{host} broke a rule of HTTP/1.1: {}", error.rule),
        net::Error::Reset(code) => format!("{host} reset the request with the HTTP/2 error code {code}"),
        net::Error::Closed(Some(error)) => format!("the connection to {host} failed: {error}"),
        net::Error::Closed(None) => format!("the connection to {host} closed before the response ended"),
        net::Error::Stalled => format!("{host} sent less than 10 bytes each second for 30 s"),
        net::Error::Stopped => "the client of the network stopped".to_owned(),
        net::Error::Offline => {
            return super::offline(format!(
                "cannot fetch `{url}`: subrosa runs offline, and the store does not hold it"
            ));
        }
    };
    failed(url, &cause)
}
