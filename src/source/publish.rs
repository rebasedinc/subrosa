//! The web API of a registry: the publish of an archive, and the yank of a version. A publish is one
//! transaction with the registry: subrosa reads the index first, sends the archive once, proves an uncertain end from the
//! index, and waits for the index to list the version.

use std::{fs::File, path::PathBuf, time::Duration};

use super::{
    Archive, Location, Origins,
    archive::{self, Bound, Failed, Feeds, Reading, Refused},
    package::COMMIT,
    sparse,
};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, B3Stream, Sha256},
    format::{
        credential::Operation,
        index,
        json::{Event, Reader},
        semver::Version,
        tar,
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
    /// The `config.json` of its index, which gives the URL of each archive.
    config: index::Config,
    /// The root of its web API: the `api` of that file.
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

/// The read of the files of an archive.
struct Files {
    reading: Reading,
    checksum: Sha256,
    /// The digest of the path, the mode, the size, and the bytes of each file so far.
    digest: B3Stream,
    /// Whether the file in progress is [`COMMIT`].
    commit: bool,
    /// The bytes that the entries declared, and their bound.
    declared: u64,
    bound: u64,
}

/// The digest of the files of the archive at `source`, which must have the SHA-256 `checksum`, without [`COMMIT`].
async fn files(
    runtime: &rt::Context,
    net: &Net,
    (source, token): (&archive::Source, Option<&str>),
    checksum: Sha256,
) -> Result<B3, Failed> {
    let mut body = archive::Body::open(net, source, token).await?;
    let state = Files {
        reading: Reading::new(false),
        checksum,
        digest: B3Stream::default(),
        commit: false,
        declared: 0,
        bound: archive::bound(body.length()),
    };
    let feeds: Feeds<Files, B3> = (
        |files, batch| {
            let mut take = |event: tar::Event<'_>| {
                match event {
                    tar::Event::Entry(entry) => {
                        files.declared = files.declared.saturating_add(entry.size);
                        if files.declared > files.bound {
                            return Err(Refused::Bomb { bound: files.bound });
                        }
                        files.commit = entry.path.splitn(2, |&byte| byte == b'/').nth(1) == Some(COMMIT.as_bytes());
                        if !files.commit {
                            files.digest.update(&(entry.path.len() as u64).to_le_bytes());
                            files.digest.update(entry.path);
                            files.digest.update(&entry.mode.to_le_bytes());
                            files.digest.update(&entry.size.to_le_bytes());
                        }
                    }
                    tar::Event::Data(bytes) if !files.commit => files.digest.update(bytes),
                    tar::Event::Data(_) | tar::Event::End => {}
                }
                Ok(())
            };
            batch.consume(|bytes| files.reading.feed(bytes, &mut take))
        },
        |files| files.reading.finish(files.checksum).map(|()| files.digest.digest()),
    );
    let (digest, _) = archive::stream(runtime, &mut body, state, feeds, Bound::Cpu).await?;
    Ok(digest)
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
        let Some(api) = &config.api else {
            return Err(Diagnostic::error(
                "SR7008",
                format!(
                    "the registry `{registry}` has no API: `{}/config.json` names no `api`",
                    home.url
                ),
            )
            .help("a registry that takes a publish names the root of its web API in the `api` of its `config.json`"));
        };
        let api = api.trim_end_matches('/').to_owned();
        Ok(Self { home, config, api })
    }

    /// Whether the archive that the index lists with the checksum `listed` for the version of `archive` holds the files of
    /// `archive`, whose bytes are in the file `blob`. [`COMMIT`] does not count: a later commit that changes no file of a
    /// package gives the version that the registry holds.
    ///
    /// # Errors
    ///
    /// SR4008 or a failure of the network: the registry does not give an archive with that checksum.
    pub(crate) async fn holds(
        &self,
        (runtime, net): (&rt::Context, &Net),
        (archive, blob): (&Archive, PathBuf),
        listed: &str,
    ) -> Result<bool, Diagnostic> {
        let checksum = crate::digest::unhex(listed).map(Sha256::from_bytes);
        let Some((version, checksum)) = Version::parse(&archive.version).ok().zip(checksum) else {
            return Err(Diagnostic::error(
                "SR4008",
                format!("`{listed}` of its index is no SHA-256"),
            ));
        };
        let url = self.config.download(&archive.name, &version, listed);
        let refused = |failed: Failed| {
            failed.diagnostic(&url, |why| {
                Diagnostic::error("SR4008", format!("the archive at `{url}` is refused: {why}"))
            })
        };
        let (own, other) = (archive::Source::File(blob), archive::Source::Url(url.clone()));
        let own = files(runtime, net, (&own, None), archive.sha256)
            .await
            .map_err(refused)?;
        let other = files(runtime, net, (&other, self.home.read.as_deref()), checksum).await;
        Ok(own == other.map_err(refused)?)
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
