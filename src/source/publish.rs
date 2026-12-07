//! The web API of a registry: the publish of an archive, and the yank of a version. A publish is one
//! transaction with the registry: subrosa reads the index first, sends the archive once, proves an uncertain end from the
//! index, and waits for the index to list the version.

use std::{fs::File, time::Duration};

use super::{Location, Origins, sparse};
use crate::{
    diagnostic::Diagnostic,
    format::{
        credential::Operation,
        index,
        json::{Event, Reader},
    },
    sys::{
        net::client::{Class, Error, Method, Net, Request},
        net::tls::Cause,
        rt,
    },
};

/// The sparse index that a registry serves itself, read past each cache.
#[derive(Debug)]
pub(crate) struct Home {
    pub(crate) registry: String,
    /// The URL of its sparse index, with no `sparse+` and no `/` at its end.
    pub(crate) url: String,
    /// The token to read it, when its `config.json` asks for one.
    read: Option<String>,
}

/// The registry of a publish: its index and the root of its web API.
#[derive(Debug)]
pub(crate) struct Api {
    pub(crate) home: Home,
    /// The root of its web API: the `api` of the `config.json` of its index.
    api: String,
}

/// The versions that an index file lists: each version with its checksum in hex, and whether it is yanked.
pub(crate) type Listed = Vec<(String, String, bool)>;

/// How the send of a publish ended.
#[derive(Debug)]
pub(crate) enum Sent {
    /// The registry answered 200: it holds the archive. Each warning of its answer.
    Published(Vec<String>),
    /// The registry refused the archive (SR7010): it holds nothing new.
    Refused(Diagnostic),
    /// No server got the request, so nothing was published: the error of the network.
    Unsent(Diagnostic),
    /// The end proves nothing: the index proves the outcome. Why.
    Uncertain(String),
}

impl Home {
    /// The sparse index of `registry` at `url`, and its `config.json`.
    ///
    /// # Errors
    ///
    /// The errors of its `config.json`.
    pub(crate) async fn of(
        runtime: &rt::Context,
        origins: &Origins,
        (registry, url): (&str, String),
    ) -> Result<(Self, index::Config), Diagnostic> {
        let (config, read) = sparse::configured(runtime, &origins.net, &origins.credentials, (registry, &url)).await?;
        let index = Self {
            registry: registry.to_owned(),
            url,
            read,
        };
        Ok((index, config))
    }

    /// The versions of the package `name` that the index lists now, read past each cache.
    ///
    /// # Errors
    ///
    /// SR7001 to SR7004 for a request that failed.
    pub(crate) async fn listed(&self, net: &Net, name: &str) -> Result<Listed, Diagnostic> {
        let url = format!("{}/{}", self.url, index::path(name));
        let mut fields = vec![
            ("accept-encoding".to_owned(), "gzip".to_owned()),
            ("cache-control".to_owned(), "no-cache".to_owned()),
        ];
        fields.extend((self.read.iter()).map(|token| ("authorization".to_owned(), token.clone())));
        match sparse::send(net, (Method::Get, &url, None), Class::Wait, fields).await? {
            (200, _, body) => Ok((body.split(|&byte| byte == b'\n'))
                .filter_map(index::read)
                .map(|record| (record.vers.to_string(), record.cksum.into_owned(), record.yanked))
                .collect()),
            (404 | 410 | 451, ..) => Ok(Vec::new()),
            (status, ..) => Err(sparse::answered(&url, status)),
        }
    }

    /// Reads the index of `name` each second, for at most `wait`, until `holds` holds for what it lists. Gives the time
    /// that it took, or `None` when `holds` did not hold in time. A read that fails counts as a read that does not hold,
    /// so a short failure of the network waits on. `wait` 0 reads once.
    pub(crate) async fn indexed(
        &self,
        net: &Net,
        name: &str,
        wait: Duration,
        holds: impl Fn(&Listed) -> bool,
    ) -> Option<Duration> {
        let start = std::time::Instant::now();
        let probe = async || self.listed(net, name).await.is_ok_and(|listed| holds(&listed));
        if wait.is_zero() {
            return probe().await.then(|| start.elapsed());
        }
        rt::until(rt::sleep(wait), async {
            while !probe().await {
                rt::sleep(Duration::from_secs(1)).await;
            }
            start.elapsed()
        })
        .await
        .ok()
    }
}

impl Api {
    /// The API of `registry`, from the index that it serves itself ([`Origins::home`]). `registries` is the root
    /// `[registries]`.
    ///
    /// # Errors
    ///
    /// SR7008 for an index with no `api`, or in a directory. The errors of its `config.json`.
    pub(crate) async fn of(
        runtime: &rt::Context,
        origins: &Origins,
        registries: &[(String, String)],
        registry: &str,
    ) -> Result<Self, Diagnostic> {
        let url = match origins.home(registries, registry) {
            Some(Location::Url(url)) => url,
            Some(Location::Dir(dir)) => {
                return Err(Diagnostic::error(
                    "SR7008",
                    format!(
                        "the registry `{registry}` has no API: its index is the directory `{}`",
                        dir.display()
                    ),
                )
                .help("publish to a registry that serves its index over HTTP"));
            }
            None => {
                return Err(Diagnostic::error(
                    "SR6006",
                    format!("the metadata of the registry `{registry}` is not available on this machine"),
                ));
            }
        };
        let (home, config) = Home::of(runtime, origins, (registry, url)).await?;
        let Some(api) = config.api else {
            return Err(Diagnostic::error(
                "SR7008",
                format!(
                    "the registry `{registry}` has no API: `{}/config.json` names no `api`",
                    home.url
                ),
            )
            .help("a registry that takes a publish names the root of its web API in the `api` of its `config.json`"));
        };
        Ok(Self {
            home,
            api: api.trim_end_matches('/').to_owned(),
        })
    }

    /// Sends the archive once: `PUT <api>/api/v1/crates/new` with the frame of the web API of Cargo, and the token of
    /// the operation `publish`. `sha256` is the checksum of the archive in hex.
    ///
    /// # Errors
    ///
    /// The errors of the token (SR7005).
    pub(crate) async fn send(
        &self,
        runtime: &rt::Context,
        origins: &Origins,
        (name, version, sha256): (&str, &str, &str),
        (metadata, archive, length): (&str, File, u64),
    ) -> Result<Sent, Diagnostic> {
        let operation = Operation::Publish {
            name,
            vers: version,
            cksum: sha256,
        };
        let trusted = Some((&*origins.net, self.api.as_str()));
        let token = (origins.credentials)
            .token(runtime, (&self.home.registry, &self.home.url), operation, trusted)
            .await?;
        let url = format!("{}/api/v1/crates/new", self.api);
        let fields = vec![
            ("authorization".to_owned(), token),
            ("content-type".to_owned(), "application/octet-stream".to_owned()),
            ("accept".to_owned(), "application/json".to_owned()),
        ];
        let (prefix, length) = frame(metadata, length)?;
        let request = Request {
            method: Method::Put,
            url: url.clone(),
            class: Class::Wait,
            fields,
            body: Some(prefix.into()),
        };
        let (response, reader) = origins.net.upload(request, runtime, (archive, length));
        let ended = match rt::until(sparse::exchange(&url, response), reader).await {
            Err(ended) => ended,
            Ok(error) => return Ok(Sent::Uncertain(format!("could not read the staged archive: {error}"))),
        };
        Ok(match ended {
            Ok((status, _, body)) => answer(&self.home.registry, status, &body),
            Err(sparse::Ended::Net(error)) if unsent(&error) => Sent::Unsent(sparse::failure(&url, &error)),
            Err(sparse::Ended::Net(error)) => Sent::Uncertain(sparse::failure(&url, &error).message.clone()),
            Err(sparse::Ended::Response(error)) => Sent::Uncertain(error.message.clone()),
        })
    }

    /// Yanks the version `version` of `name`, or with `undo` takes the yank back: `DELETE
    /// <api>/api/v1/crates/<name>/<version>/yank`, or `PUT …/unyank`, with no body and the token of its operation. Both
    /// are idempotent, so they take the retry rules of a `GET`.
    ///
    /// # Errors
    ///
    /// SR7010 when the registry refuses it. The errors of the token (SR7005) and of the request (SR7001 to SR7004).
    pub(crate) async fn yank(
        &self,
        runtime: &rt::Context,
        origins: &Origins,
        (name, version): (&str, &str),
        undo: bool,
    ) -> Result<(), Diagnostic> {
        let (operation, method, change) = match undo {
            true => (Operation::Unyank { name, vers: version }, Method::Put, "unyank"),
            false => (Operation::Yank { name, vers: version }, Method::Delete, "yank"),
        };
        let token = (origins.credentials)
            .token(runtime, (&self.home.registry, &self.home.url), operation, None)
            .await?;
        let url = format!("{}/api/v1/crates/{name}/{version}/{change}", self.api);
        let fields = vec![
            ("authorization".to_owned(), token),
            ("accept".to_owned(), "application/json".to_owned()),
        ];
        let (status, _, body) = sparse::send(&origins.net, (method, &url, None), Class::Wait, fields).await?;
        match (status, details(&body).0) {
            (_, Some(details)) => Err(refused(&self.home.registry, change, status, details)),
            (200, None) => Ok(()),
            (400..=499, None) => Err(refused(&self.home.registry, change, status, Vec::new())),
            (status, None) => Err(sparse::answered(&url, status)),
        }
    }
}

/// The two little-endian lengths and the metadata that precede the archive in a Cargo registry request.
fn frame(metadata: &str, length: u64) -> Result<(Vec<u8>, usize), Diagnostic> {
    let large = || {
        Diagnostic::error(
            "SR4012",
            "a part of a publish holds 4 GiB or more, which the web API of Cargo cannot frame",
        )
    };
    let archive = u32::try_from(length).map_err(|_| large())?;
    let text = u32::try_from(metadata.len()).map_err(|_| large())?;
    let head = metadata.len().checked_add(8).ok_or_else(large)?;
    head.checked_add(archive as usize).ok_or_else(large)?;
    let mut frame = Vec::with_capacity(head);
    frame.extend_from_slice(&text.to_le_bytes());
    frame.extend_from_slice(metadata.as_bytes());
    frame.extend_from_slice(&archive.to_le_bytes());
    Ok((frame, archive as usize))
}

/// Whether the request that failed with `error` provably reached no server: no address, no connect, or no handshake.
/// The client sends no byte of a request before its handshake, and sends a body again only after a refused stream.
fn unsent(error: &Error) -> bool {
    match error {
        Error::Url(_) | Error::Resolve(_) | Error::Connect(_) | Error::Offline => true,
        Error::Tls(error) => !matches!(error.cause(), Cause::Other),
        _ => false,
    }
}

/// What the answer `body` with `status` of the registry `registry` to a publish says. Each answer with `errors` is a
/// refusal, as Cargo reads it, also with 200. Each other 4xx but 408 and 429 refuses with no detail. 200 is a publish
/// with the warnings of its answer. Each other status is uncertain.
fn answer(registry: &str, status: u16, body: &[u8]) -> Sent {
    let (errors, warnings) = details(body);
    match (status, errors) {
        (_, Some(errors)) => Sent::Refused(refused(registry, "publish", status, errors)),
        (200, None) => Sent::Published(warnings),
        (408 | 429, None) => Sent::Uncertain(format!("the registry answered {status}")),
        (400..=499, None) => Sent::Refused(refused(registry, "publish", status, Vec::new())),
        (status, None) => Sent::Uncertain(format!("the registry answered {status}")),
    }
}

/// SR7010: the registry `registry` refused the change `change` with `status`, and each of its `details`.
fn refused(registry: &str, change: &str, status: u16, details: Vec<String>) -> Diagnostic {
    let diagnostic = Diagnostic::error(
        "SR7010",
        format!("the registry `{registry}` refused the {change} ({status})"),
    );
    (details.into_iter()).fold(diagnostic, |diagnostic, detail| diagnostic.note(detail))
}

/// The `detail` of each item of the `errors` of the answer `body`, when it has `errors`, and each warning of its
/// `warnings`: `invalid_categories`, `invalid_badges`, and `other`. An answer that is no JSON object has neither.
fn details(body: &[u8]) -> (Option<Vec<String>>, Vec<String>) {
    let (mut errors, mut warnings) = (None, Vec::new());
    let Ok(mut reader) = Reader::new(body) else {
        return (errors, warnings);
    };
    if !matches!(reader.next_event(), Ok(Some(Event::ObjectStart))) {
        return (errors, warnings);
    }
    while let Ok(Some(Event::Key(key))) = reader.next_event() {
        let read = match &*key.decode() {
            "errors" => items(&mut reader, Some("detail")).map(|details| errors = Some(details)),
            "warnings" => warned(&mut reader).map(|items| warnings = items),
            _ => reader.skip_value().ok(),
        };
        if read.is_none() {
            break;
        }
    }
    (errors, warnings)
}

/// The warnings of the `warnings` object of an answer: each string of each of its arrays.
fn warned(reader: &mut Reader<'_>) -> Option<Vec<String>> {
    let mut warnings = Vec::new();
    if !matches!(reader.next_event().ok()?, Some(Event::ObjectStart)) {
        return None;
    }
    while let Some(Event::Key(_)) = reader.next_event().ok()? {
        warnings.extend(items(reader, None)?);
    }
    Some(warnings)
}

/// Each string of the array at the reader, or with `key`, the string `key` of each object of the array.
fn items(reader: &mut Reader<'_>, key: Option<&str>) -> Option<Vec<String>> {
    let mut items = Vec::new();
    if !matches!(reader.next_event().ok()?, Some(Event::ArrayStart)) {
        return None;
    }
    loop {
        match (reader.next_event().ok()?, key) {
            (Some(Event::ArrayEnd), _) => return Some(items),
            (Some(Event::Str(text)), None) => items.push(text.decode().into_owned()),
            (Some(Event::ObjectStart), Some(key)) => {
                while let Some(Event::Key(name)) = reader.next_event().ok()? {
                    match &*name.decode() == key {
                        true => items.push(reader.next_string()?),
                        false => reader.skip_value().ok()?,
                    }
                }
            }
            _ => return None,
        }
    }
}
