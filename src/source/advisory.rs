//! The RustSec snapshot of a supply-chain check. The archive digest keys its parsed package index.

mod team;
pub(crate) use team::{Job, Trust, verifier};

use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

use super::archive::{self, Body, Reading, Refused};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder, Sha256},
    format::{
        record,
        semver::{Version, VersionReq},
        state::{Decoder, Persist, Writer, persist},
        tar, toml,
    },
    store::{self, Store},
    sys::{net::client::Net, rt},
};

pub(crate) const REVISION: &str = "9af89d8dc6de67777f9d58b78106c8add835ea2b";
pub(crate) const SHA256: Sha256 = Sha256::from_bytes([
    0x7d, 0xc4, 0x58, 0xcf, 0xad, 0xfe, 0x71, 0x19, 0x6a, 0x4d, 0x2f, 0xcb, 0xf2, 0xd8, 0x46, 0x1a, 0x7e, 0x24, 0xa9,
    0xbc, 0x2f, 0x47, 0x35, 0xf4, 0xf2, 0xa6, 0xcc, 0x89, 0x2f, 0x35, 0x7b, 0xc7,
]);
const UNPACK: u64 = 64 << 20;
const DOCUMENT: u64 = 256 << 10;
const ENTRIES: usize = 65_536;

/// A non-withdrawn package advisory. The source URL credits the original advisory when RustSec imports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advisory {
    pub(crate) toolchain: bool,
    pub(crate) informational: Option<String>,
    pub(crate) registry: Option<String>,
    pub(crate) package: String,
    pub(crate) id: String,
    pub(crate) patched: Vec<VersionReq>,
    unaffected: Vec<VersionReq>,
    os: Vec<String>,
    arch: Vec<String>,
    pub(crate) url: Option<String>,
}

persist!(Advisory {
    toolchain,
    informational,
    registry,
    package,
    id,
    patched,
    unaffected,
    os,
    arch,
    url
});

impl Advisory {
    pub(crate) fn matches_registry(&self, registry: &str) -> bool {
        fn origin(s: &str) -> &str {
            s.strip_prefix("registry+")
                .or_else(|| s.strip_prefix("sparse+"))
                .unwrap_or(s)
                .trim_end_matches('/')
        }
        match self.registry.as_deref() {
            None => registry == crate::source::CRATES_IO,
            Some(expected) => {
                let expected = origin(expected);
                if registry == crate::source::CRATES_IO {
                    matches!(
                        expected,
                        "https://github.com/rust-lang/crates.io-index" | crate::source::CRATES_IO_SPARSE
                    )
                } else {
                    expected == origin(registry)
                }
            }
        }
    }

    pub(crate) fn matches_record(&self, record: &crate::format::lock::Package) -> bool {
        self.matches_registry(crate::source::CRATES_IO)
            && crate::format::lock::name_of(&record.identity) == self.package
            && crate::resolve::identity_of(&record.identity).is_some_and(|(_, _, source)| source.is_crates_io())
            && self.affects(&record.version, None, None)
    }

    pub(crate) fn fix(&self) -> String {
        let subject = if self.toolchain { "toolchain" } else { "dependency" };
        let fix = if self.patched.is_empty() {
            format!("remove or replace the affected {subject}")
        } else {
            format!(
                "update the {subject} to {}",
                self.patched
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" or ")
            )
        };
        let url = self
            .url
            .clone()
            .unwrap_or_else(|| format!("https://rustsec.org/advisories/{}.html", self.id));
        format!("{fix}. See {url}")
    }

    pub(crate) fn targets(&self, os: &[String], arch: &[String]) -> bool {
        let overlaps = |a: &[String], b: &[String]| a.is_empty() || b.is_empty() || a.iter().any(|v| b.contains(v));
        overlaps(&self.os, os) && overlaps(&self.arch, arch)
    }

    pub(crate) fn affects(&self, version: &Version, os: Option<&str>, arch: Option<&str>) -> bool {
        let target = |set: &[String], value: Option<&str>| {
            set.is_empty() || value.is_none_or(|v| set.iter().any(|item| item == v))
        };
        target(&self.os, os)
            && target(&self.arch, arch)
            && !(self.patched.iter().chain(&self.unaffected)).any(|range| range.contains_installed(version))
    }
}

/// RustSec Markdown starts with a TOML code block. A malformed record invalidates the whole snapshot.
///
/// # Errors
///
/// Returns the field that prevents a check of this advisory.
pub fn parse(bytes: &[u8]) -> Result<Option<Advisory>, &'static str> {
    Ok(dated(bytes)?.map(|(issue, _, _)| issue))
}

const UNDATED: i64 = i64::MIN;

fn dated(bytes: &[u8]) -> Result<Option<(Advisory, i64, Paths)>, &'static str> {
    let text = std::str::from_utf8(bytes).map_err(|_| "has invalid UTF-8")?;
    let meta = text
        .strip_prefix("```toml\n")
        .and_then(|text| text.split_once("\n```"))
        .ok_or("has no TOML header")?
        .0;
    let doc = toml::parse(meta.as_bytes()).map_err(|_| "has an invalid TOML header")?;
    let table = doc
        .table(doc.root(), "advisory")
        .ok()
        .flatten()
        .ok_or("has no advisory table")?;
    let field = |name| doc.string(table, name).ok().flatten().filter(|text| !text.is_empty());
    let id = field("id")
        .filter(|id| {
            let mut parts = id.split('-');
            let (Some(class), Some(year), Some(number), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return false;
            };
            year.len() == 4
                && year.bytes().all(|b| b.is_ascii_digit())
                && number.bytes().all(|b| b.is_ascii_digit())
                && match class {
                    "RUSTSEC" => number.len() == 4,
                    "CVE" => (4..=12).contains(&number.len()),
                    _ => false,
                }
        })
        .ok_or("has an invalid advisory ID")?;
    let package = field("package").ok_or("has no package")?;
    let day = |value: &toml::Node<'_>| {
        let day = match &value.value {
            toml::Value::Datetime(day) => Some(*day),
            toml::Value::String(text) => toml::Datetime::parse(text),
            _ => None,
        }?;
        day.time.is_none().then_some(day.date?.unix_days())
    };
    if let Some(date) = doc.get(table, "withdrawn") {
        day(date).ok_or("has an invalid withdrawal date")?;
        return Ok(None);
    }
    let published = match doc.get(table, "date") {
        Some(value) => day(value).ok_or("has an invalid publication date")?,
        None => UNDATED,
    };
    let versions = doc
        .table(doc.root(), "versions")
        .ok()
        .flatten()
        .ok_or("has no versions table")?;
    let strings = |table: &toml::Table<'_>, name, required| -> Result<Vec<String>, &'static str> {
        match doc.array(table, name).map_err(|_| "has an invalid list")? {
            Some(array) => doc
                .items(array)
                .map(|item| match &item.value {
                    toml::Value::String(s) => Ok(s.to_string()),
                    _ => Err("has an invalid list item"),
                })
                .collect(),
            None if required => Err("has no patched versions field"),
            None => Ok(Vec::new()),
        }
    };
    let ranges = |name, required| -> Result<Vec<VersionReq>, &'static str> {
        strings(versions, name, required)?
            .iter()
            .map(|s| VersionReq::parse(s).map_err(|_| "has an invalid version range"))
            .collect()
    };
    let affected = doc
        .table(doc.root(), "affected")
        .map_err(|_| "has an invalid affected table")?;
    let mut functions = Paths::new();
    if let Some(affected) = affected
        && let Some(paths) = doc
            .table(affected, "functions")
            .map_err(|_| "has an invalid functions table")?
    {
        for (key, _) in doc.entries(paths) {
            let path = key.name.as_ref();
            if path.is_empty() || path.len() > 4096 || path.chars().any(char::is_control) {
                return Err("has an invalid function path");
            }
            functions.insert(path.to_owned(), strings(paths, path, true)?);
        }
    }
    let platforms = |name| affected.map_or_else(|| Ok(Vec::new()), |table| strings(table, name, false));
    Ok(Some((
        Advisory {
            toolchain: false,
            registry: doc
                .string(table, "source")
                .map_err(|_| "has an invalid advisory registry")?
                .map(str::to_owned),
            informational: doc
                .string(table, "informational")
                .map_err(|_| "has an invalid advisory type")?
                .map(str::to_owned),
            package: package.to_owned(),
            id: id.to_owned(),
            patched: ranges("patched", true)?,
            unaffected: ranges("unaffected", false)?,
            os: platforms("os")?,
            arch: platforms("arch")?,
            url: doc
                .string(table, "url")
                .map_err(|_| "has an invalid advisory URL")?
                .map(str::to_owned),
        },
        published,
        functions,
    )))
}

// Only a release job keeps the affected functions in memory.
// The sparse rows use fixed-width little-endian counts, offsets and UTF-8 lengths.
pub(crate) type Paths = BTreeMap<String, Vec<String>>;
type Functions = BTreeMap<usize, Paths>;

fn length(d: &mut Decoder<'_>) -> Option<usize> {
    usize::try_from(u64::from_le_bytes(d.take(8)?.try_into().ok()?)).ok()
}

fn field<'a>(d: &mut Decoder<'a>) -> Option<&'a str> {
    let len = length(d)?;
    std::str::from_utf8(d.take(len)?).ok()
}

fn read_functions(d: &mut Decoder<'_>, records: usize, keep: bool) -> Option<Functions> {
    let mut result = Functions::new();
    let mut previous = None;
    for _ in 0..length(d)? {
        let row = length(d)?;
        if row >= records || previous.is_some_and(|p| row <= p) {
            return None;
        }
        previous = Some(row);
        let count = length(d)?;
        if count == 0 {
            return None;
        }
        let mut prior = "";
        for _ in 0..count {
            let path = field(d)?;
            if path <= prior || path.len() > 4096 || path.chars().any(char::is_control) {
                return None;
            }
            prior = path;
            let mut ranges = Vec::new();
            for _ in 0..length(d)? {
                let range = field(d)?;
                if keep {
                    ranges.push(range.to_owned());
                }
            }
            if keep {
                result.entry(row).or_default().insert(path.to_owned(), ranges);
            }
        }
    }
    Some(result)
}

fn write_functions(w: &mut Writer<'_, impl crate::digest::Sink>, functions: &Functions) {
    let count = |n: usize| (n as u64).to_le_bytes();
    w.raw(&count(functions.len()));
    for (&row, paths) in functions {
        w.raw(&count(row));
        w.raw(&count(paths.len()));
        for (name, ranges) in paths {
            w.raw(&count(name.len()));
            w.raw(name.as_bytes());
            w.raw(&count(ranges.len()));
            for range in ranges {
                w.raw(&count(range.len()));
                w.raw(range.as_bytes());
            }
        }
    }
}

/// The validated package index for a single immutable archive.
#[derive(Debug)]
pub struct Database {
    pub(crate) records: Vec<Advisory>,
    days: Vec<i64>,
    functions: Functions,
}

impl Database {
    /// Read a sorted index: the records, the date table and the sparse function table, which only `calls` keeps.
    /// A wrong count, date or trailing byte rejects the index.
    #[must_use]
    pub fn decode(bytes: &[u8], calls: bool) -> Option<Self> {
        if bytes.len() as u64 > UNPACK {
            return None;
        }
        let mut d = Decoder::new(bytes);
        let records = Vec::<Advisory>::decode(&mut d)?;
        if records.is_empty()
            || records.len() > ENTRIES
            || !records.is_sorted_by(|a, b| (&a.package, &a.id) < (&b.package, &b.id))
            || d.take(8)? != (records.len() as u64).to_le_bytes()
        {
            return None;
        }
        let mut days = Vec::with_capacity(records.len());
        for _ in 0..records.len() {
            let day = i64::from_le_bytes(d.take(8)?.try_into().ok()?);
            if day != UNDATED && !(-719_528..=2_932_896).contains(&day) {
                return None;
            }
            days.push(day);
        }
        let functions = read_functions(&mut d, records.len(), calls)?;
        d.rest().is_empty().then_some(Self {
            records,
            days,
            functions,
        })
    }
}

/// The time spent waiting for the archive and decoding it. A cache hit reports its retained bytes.
pub(crate) struct Snapshot {
    pub(crate) hash: Sha256,
    pub(crate) database: Database,
    pub(crate) team: Option<String>,
    pub(crate) feeds: Vec<(Vec<String>, Database)>,
    pub(crate) waited: Duration,
    pub(crate) parsed: Duration,
    pub(crate) stored: usize,
}

impl Snapshot {
    /// A later date from another database cannot extend an exception.
    pub(crate) fn deadline(&self, id: &str, days: i64) -> Result<i64, Diagnostic> {
        let first = std::iter::once(&self.database)
            .chain(self.feeds.iter().map(|(_, db)| db))
            .flat_map(|db| db.records.iter().zip(&db.days))
            .filter_map(|(issue, &day)| (issue.id == id).then_some(day))
            .min();
        match first {
            None => Ok(i64::MAX), // The unused exception rule handles a missing advisory.
            Some(UNDATED) => Err(stale(format!(
                "advisory `{id}` has no publication date for its relative exception"
            ))),
            Some(day) => day
                .checked_add(days)
                .and_then(|d| d.checked_add(1))
                .and_then(|d| d.checked_mul(86_400))
                .ok_or_else(|| stale(format!("the exception for `{id}` ends outside the supported calendar"))),
        }
    }

    /// Each source has its own sorted, digest-keyed index. Never copy a combined database on a warm check.
    fn databases(&self) -> impl Iterator<Item = (&str, &Database)> {
        std::iter::once(("RustSec", &self.database)).chain(
            self.feeds
                .iter()
                .flat_map(|(sources, db)| sources.iter().map(move |source| (source.as_str(), db))),
        )
    }

    pub(crate) fn indexes(&self) -> impl Iterator<Item = (&str, &[Advisory])> {
        self.databases().map(|(source, db)| (source, db.records.as_slice()))
    }

    pub(crate) fn matching<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = (&'a str, &'a Advisory, Option<&'a Paths>)> {
        self.databases().flat_map(move |(source, db)| {
            let start = db.records.partition_point(|a| a.package.as_str() < name);
            db.records[start..]
                .iter()
                .take_while(move |a| a.package == name)
                .enumerate()
                .map(move |(i, issue)| (source, issue, db.functions.get(&(start + i))))
        })
    }
}

#[derive(Default)]
struct Index {
    prefix: Option<String>,
    records: Vec<Advisory>,
    dates: BTreeMap<String, i64>,
    functions: BTreeMap<String, Paths>,
    path: String,
    body: Vec<u8>,
    size: u64,
    entries: usize,
}

impl Index {
    fn end(&mut self) -> Result<(), Refused> {
        if !self.path.is_empty() {
            let invalid = |rule| Refused::Entry {
                path: self.path.clone(),
                rule,
            };
            // RustSec merges an advisory before it assigns the ID. Until then the advisory is not published.
            if let Some((mut entry, day, functions)) = dated(&self.body).map_err(invalid)?
                && entry.id != "RUSTSEC-0000-0000"
            {
                entry.toolchain = self
                    .path
                    .split_once('/')
                    .is_some_and(|(_, rest)| rest.starts_with("rust/"));
                if !self.path.ends_with(&format!("/{}/{}.md", entry.package, entry.id))
                    || self.dates.insert(entry.id.clone(), day).is_some()
                {
                    return Err(invalid("has a conflicting package or advisory ID"));
                }
                if !functions.is_empty() {
                    self.functions.insert(entry.id.clone(), functions);
                }
                self.records.push(entry);
            }
            self.path.clear();
            self.body.clear();
        }
        Ok(())
    }

    fn take(&mut self, event: tar::Event<'_>) -> Result<(), Refused> {
        match event {
            tar::Event::Entry(entry) => {
                self.end()?;
                self.entries += 1;
                self.size = self.size.saturating_add(entry.size);
                if self.entries > ENTRIES || self.size > UNPACK {
                    return Err(Refused::Bomb { bound: UNPACK });
                }
                let path = std::str::from_utf8(entry.path).map_err(|_| {
                    Refused::Tar(tar::Error {
                        rule: "an entry path is not UTF-8",
                    })
                })?;
                if let Some(prefix) = &self.prefix
                    && path != prefix
                    && !path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
                {
                    return Err(Refused::Tar(tar::Error {
                        rule: "the archive does not match the RustSec revision",
                    }));
                }
                if let Some((_, rest)) = path.split_once('/')
                    && (rest.starts_with("crates/") || rest.starts_with("rust/"))
                    && path.ends_with(".md")
                {
                    if entry.kind != tar::Kind::File || entry.size > DOCUMENT {
                        return Err(Refused::Entry {
                            path: path.to_owned(),
                            rule: "is not a bounded advisory file",
                        });
                    }
                    self.path.push_str(path);
                }
            }
            tar::Event::Data(bytes) if !self.path.is_empty() => self.body.extend_from_slice(bytes),
            tar::Event::End => self.end()?,
            tar::Event::Data(_) => {}
        }
        Ok(())
    }
}

const CURRENT: &str = "rustsec-head-v1";

/// The store checks the note checksum. The payload uses the state encoding and fits in 128 bytes.
struct Current {
    fetched: i64,
    revision: String,
    hash: Sha256,
}

persist!(Current {
    fetched,
    revision,
    hash
});

fn stale(why: impl Into<String>) -> Diagnostic {
    Diagnostic::error("SR6019", why.into()).help("run `sr audit --refresh` with network access in the same store")
}

fn expired(observed: i64, limit: Option<(i64, u32)>) -> bool {
    limit.is_some_and(|(seconds, nanos)| {
        let now = crate::sys::fs::nanos(std::time::SystemTime::now());
        let elapsed = (now / 1_000_000_000).saturating_sub(observed);
        (elapsed, now % 1_000_000_000) >= (seconds, i64::from(nanos))
    })
}

impl Current {
    fn read(store: &Store) -> Result<Option<Self>, Diagnostic> {
        let Some(bytes) = store
            .checkpoint(CURRENT, 128)
            .map_err(|e| stale(format!("cannot read the RustSec refresh time: {e}")))?
        else {
            return Ok(None);
        };
        let mut d = Decoder::new(&bytes);
        Self::decode(&mut d)
            .filter(|c| d.rest().is_empty() && c.fetched > 0 && crate::vcs::Revision::of_hex(&c.revision).is_some())
            .map(Some)
            .ok_or_else(|| stale("the RustSec refresh record is invalid"))
    }

    fn check(&self, now: i64, limit: Option<(i64, u32)>) -> Result<(), Diagnostic> {
        if now < self.fetched || expired(self.fetched, limit) {
            return Err(stale(format!(
                "the RustSec refresh for {} is expired or in the future",
                self.revision
            )));
        }
        Ok(())
    }
}

/// Explicit pins never consult the moving head. An age limit requires a successful online observation.
pub(crate) async fn snapshot(
    runtime: &rt::Context,
    net: &Net,
    store: &Store,
    policy: Option<&crate::project::supply::Supply>,
    root: &Path,
    refresh: bool,
    calls: bool,
) -> Result<Snapshot, Diagnostic> {
    let now = crate::resolve::instant();
    if let Some((source, hash)) = policy.and_then(|p| p.snapshot.as_ref()) {
        if policy
            .and_then(|p| p.snapshot_expires)
            .is_some_and(|expiry| now >= expiry)
        {
            return Err(
                Diagnostic::error("SR6019", format!("the RustSec pin for `{source}` has expired"))
                    .help("review the archive, checksum and expiry in `[policy.supply-chain.snapshot]`"),
            );
        }
        return pinned(runtime, net, store, source, *hash, root, calls).await;
    }
    let url = |rev: &str| format!("https://codeload.github.com/RustSec/advisory-db/tar.gz/{rev}");
    let limit = policy.and_then(|p| p.max_snapshot_age);
    if refresh {
        if net.offline() {
            return Err(stale("cannot refresh RustSec offline"));
        }
        let _lock = archive::exclusive(runtime, &store.root().join(CURRENT), |_| false)
            .await
            .map_err(|e| stale(format!("cannot lock the RustSec refresh: {e}")))?;
        let start = Instant::now();
        let revision =
            crate::vcs::github_revision(net, "https://api.github.com/repos/RustSec/advisory-db/commits/HEAD")
                .await
                .map_err(|e| stale(format!("cannot refresh RustSec: {}", e.message)))?
                .hex();
        let fetched = crate::resolve::instant();
        let lookup = start.elapsed();
        let source = url(&revision);
        let mut result = if revision == REVISION {
            pinned(runtime, net, store, &source, SHA256, root, calls).await?
        } else {
            load(runtime, net, store, &source, Expected::Revision(&revision), root)
                .await
                .map_err(|e| stale(format!("cannot refresh RustSec: {}", e.message)))?
        };
        result.waited += lookup;
        let current = Current {
            revision,
            hash: result.hash,
            fetched,
        };
        current.check(crate::resolve::instant(), limit)?;
        let mut record = Writer::into(Vec::new());
        current.encode(&mut record);
        let bytes = record.finish();
        let owned = store.clone();
        runtime
            .blocking(bytes.len(), move || owned.keep_checkpoint(CURRENT, &bytes))
            .await
            .map_err(|e| stale(format!("cannot save the RustSec refresh: {e}")))?;
        return Ok(result);
    }
    match Current::read(store)? {
        Some(current) => {
            current.check(now, limit)?;
            pinned(runtime, net, store, &url(&current.revision), current.hash, root, calls).await
        }
        None if limit.is_some() => Err(stale("the store has no RustSec refresh")),
        None => pinned(runtime, net, store, &url(REVISION), SHA256, root, calls).await,
    }
}

async fn pinned(
    runtime: &rt::Context,
    net: &Net,
    store: &Store,
    url: &str,
    hash: Sha256,
    root: &Path,
    calls: bool,
) -> Result<Snapshot, Diagnostic> {
    load(runtime, net, store, url, Expected::Digest(hash, calls), root)
        .await
        .map_err(|why| {
            Diagnostic::error(
                "SR6019",
                format!("the supply-chain check needs RustSec snapshot {hash}"),
            )
            .note(why.message.as_str())
            .help(format!(
                "restore access to `{url}` or supply a verified snapshot in `[policy.supply-chain]`"
            ))
        })
}

#[derive(Clone, Copy)]
enum Expected<'a> {
    /// Whether the caller matches resolved calls too.
    Digest(Sha256, bool),
    Staged(Sha256),
    Revision(&'a str),
}

/// Each earlier form can hold an advisory with no ID.
fn index_key(hash: Sha256) -> B3 {
    let mut key = Encoder::new(Domain::Index);
    key.str("rustsec-v6");
    key.bytes(hash.as_bytes());
    key.finish()
}

/// Gets the index by checksum. Only a complete verified archive can publish a new index.
async fn load(
    runtime: &rt::Context,
    net: &Net,
    store: &Store,
    source: &str,
    expected: Expected<'_>,
    root: &Path,
) -> Result<Snapshot, Diagnostic> {
    let owned = store.clone();
    if let Expected::Digest(hash, calls) = expected
        && let Some((database, stored)) = runtime
            .blocking(0, move || {
                let bytes = owned.index(&index_key(hash))?;
                Some((Database::decode(&bytes, calls)?, record::Body::stored_len(bytes.len())))
            })
            .await
    {
        return Ok(Snapshot {
            team: None,
            feeds: Vec::new(),
            hash,
            database,
            stored,
            waited: Duration::ZERO,
            parsed: Duration::ZERO,
        });
    }
    let input = if source.starts_with("https://") {
        archive::Source::Url(source.to_owned())
    } else {
        archive::Source::File(root.join(source))
    };
    let error = |failed: archive::Failed| {
        failed.diagnostic(source, |cause| {
            Diagnostic::error("SR6019", format!("the RustSec snapshot failed verification: {cause}"))
        })
    };
    let opening = Instant::now();
    let mut body = Body::open(net, &input, None).await.map_err(error)?;
    let opened = opening.elapsed();
    let mut index = Index::default();
    let hash = match expected {
        Expected::Digest(hash, _) | Expected::Staged(hash) => Some(hash),
        Expected::Revision(rev) => {
            index.prefix = Some(format!("advisory-db-{rev}"));
            None
        }
    };
    let state = (hash, Reading::new(false), index);
    let feed = |(_, reading, index): &mut (Option<Sha256>, Reading, Index), batch: archive::Batch| {
        batch.consume(|bytes| reading.feed(bytes, &mut |event| index.take(event)))
    };
    let finish = |(hash, reading, mut index): (Option<Sha256>, Reading, Index)| {
        let hash = if let Some(hash) = hash {
            reading.finish(hash)?;
            hash
        } else {
            reading.digest()?
        };
        if index.records.is_empty() {
            return Err(Refused::Tar(tar::Error {
                rule: "the archive contains no package advisories",
            }));
        }
        index
            .records
            .sort_unstable_by(|a, b| (&a.package, &a.id).cmp(&(&b.package, &b.id)));
        let functions = index
            .records
            .iter()
            .enumerate()
            .filter_map(|(i, a)| index.functions.remove(&a.id).map(|paths| (i, paths)))
            .collect();
        let days = index.records.iter().map(|a| index.dates[&a.id]).collect();
        Ok((
            hash,
            Database {
                records: index.records,
                days,
                functions,
            },
        ))
    };
    let ((hash, database), flow) = archive::stream(runtime, &mut body, state, (feed, finish), archive::Bound::Cpu)
        .await
        .map_err(error)?;
    let owned = store.clone();
    let (database, stored) = runtime
        .blocking(0, move || {
            let mut w = Writer::into(record::start(store::INDEX));
            database.records.encode(&mut w);
            w.raw(&(database.days.len() as u64).to_le_bytes());
            for day in &database.days {
                w.raw(&day.to_le_bytes());
            }
            write_functions(&mut w, &database.functions);
            let bytes = w.finish();
            if bytes.len() as u64 > UNPACK {
                return Err(std::io::Error::other("advisory index exceeds 64 MiB"));
            }
            let stored = record::Body::stored_len(bytes.len() - record::header(store::INDEX).len());
            owned.write_index(&index_key(hash), bytes).map(|()| (database, stored))
        })
        .await
        .map_err(|error| Diagnostic::error("SR5002", format!("cannot store the RustSec index: {error}")))?;
    Ok(Snapshot {
        team: None,
        feeds: Vec::new(),
        hash,
        database,
        stored,
        waited: opened + flow.waited,
        parsed: flow.decoding,
    })
}

#[cfg(test)]
mod tests {
    use super::{Database, Index, Refused, Version, parse, tar};

    /// A shifted date array could renew a waiver for another advisory. The literal body encodes one entry.
    #[test]
    fn rustsec_waiver_dates_are_bound_to_the_sorted_index() {
        let rows = b"\x01\0\0\0\x01a\x11RUSTSEC-2026-9999\0\0\0\0\0";
        assert!(Database::decode(rows, false).is_none());
        // The last count is that of the function table.
        let dated = |n: u64, d: i64| [rows.as_slice(), &n.to_le_bytes(), &d.to_le_bytes(), &[0; 8]].concat();
        // January 1, 2026 is 56 years and 14 leap days after the Unix epoch.
        let index = Database::decode(&dated(1, 20454), false).unwrap();
        assert_eq!(
            (index.records[0].id.as_str(), &index.days[..]),
            ("RUSTSEC-2026-9999", &[20454][..])
        );
        assert!(Database::decode(&dated(2, 20454), false).is_none());
        assert!(Database::decode(&dated(1, i64::MAX), false).is_none());
    }

    /// The release reader must associate the affected path with its own advisory row and version range.
    #[test]
    fn sparse_functions_need_a_real_row_and_a_complete_range() {
        let mut body = b"\x01\0\0\0\x01a\x11RUSTSEC-2026-9999\0\0\0\0\0".to_vec();
        for n in [1_u64, 20454, 1, 0, 1, 4] {
            body.extend(n.to_le_bytes());
        }
        body.extend(b"a::f");
        body.extend(1_u64.to_le_bytes());
        body.extend(2_u64.to_le_bytes());
        body.extend(b"<2");
        let read = |bytes: &[u8]| Database::decode(bytes, true);
        assert_eq!(read(&body).unwrap().functions[&0]["a::f"], ["<2"]);
        assert!(Database::decode(&body, false).unwrap().functions.is_empty());
        let row = body.len() - 46;
        body[row] = 1;
        assert!(read(&body).is_none());
        body[row] = 0;
        assert!(read(&body[..body.len() - 1]).is_none());
    }

    /// Contract: an advisory that RustSec merged with no ID is not published, and stops no refresh. RustSec can hold more
    /// than one in a package, and then numbers their files. Each malformed entry still stops the refresh: a header that
    /// gives no answer, a second entry with one real ID, and an entry in the directory of another package. Catches
    /// SR6019 for the three such entries of revision `bc59f0e1`. Oracle: cargo-deny 0.22.3 also reads and skips them.
    #[test]
    fn an_advisory_with_no_id_is_not_published() {
        let entry = |id: &str, package: &str| {
            format!("```toml\n[advisory]\nid='{id}'\npackage='{package}'\n[versions]\npatched=[]\n```\n")
        };
        let read = |files: &[(&str, String)]| {
            let mut index = Index::default();
            for (path, text) in files {
                index.take(tar::Event::Entry(tar::Entry {
                    path: path.as_bytes(),
                    kind: tar::Kind::File,
                    mode: 0o644,
                    size: text.len() as u64,
                    target: b"",
                }))?;
                index.take(tar::Event::Data(text.as_bytes()))?;
            }
            index.take(tar::Event::End)?;
            Ok(index
                .records
                .into_iter()
                .map(|advisory| advisory.id)
                .collect::<Vec<_>>())
        };
        let (none, real) = ("RUSTSEC-0000-0000", "RUSTSEC-2026-0001");
        let mut files = vec![
            ("db/crates/a/RUSTSEC-0000-0000.0.md", entry(none, "a")),
            ("db/crates/a/RUSTSEC-0000-0000.1.md", entry(none, "a")),
            ("db/crates/a/RUSTSEC-2026-0001.md", entry(real, "a")),
            ("db/crates/b/RUSTSEC-0000-0000.md", entry(none, "b")),
        ];
        assert!(matches!(read(&files), Ok(ids) if ids == [real]));
        for (path, text, expected) in [
            (
                files[0].0,
                "```toml\n[advisory]\n```".to_owned(),
                "has an invalid advisory ID",
            ),
            (
                "db/crates/b/RUSTSEC-2026-0001.md",
                entry(real, "b"),
                "has a conflicting package or advisory ID",
            ),
            (
                "db/crates/b/RUSTSEC-2026-0002.md",
                entry("RUSTSEC-2026-0002", "a"),
                "has a conflicting package or advisory ID",
            ),
        ] {
            files.push((path, text));
            assert!(
                matches!(read(&files), Err(Refused::Entry { rule, .. }) if rule == expected),
                "{path}"
            );
            files.pop();
        }
    }

    /// RustSec patched and unaffected ranges, target filters, and withdrawal all change the linked package verdict.
    #[test]
    fn rustsec_ranges_target_and_withdrawal_follow_the_header() {
        let header = "```toml\n[advisory]\nid='RUSTSEC-2026-0001'\npackage='p'\n";
        let versions =
            "[versions]\npatched=['>=1.3.0']\nunaffected=['<1.1.0']\n[affected]\nos=['linux']\narch=['aarch64']\n```\n";
        let issue = parse(format!("{header}{versions}").as_bytes()).unwrap().unwrap();
        for (v, os, arch, affected) in [
            ("1.0.0", "linux", "aarch64", false),
            ("1.2.0", "linux", "aarch64", true),
            ("1.3.0-beta.1", "linux", "aarch64", true),
            ("1.4.0-nightly", "linux", "aarch64", false),
            ("1.2.0", "windows", "aarch64", false),
            ("1.2.0", "linux", "x86_64", false),
        ] {
            assert_eq!(
                issue.affects(&Version::parse(v).unwrap(), Some(os), Some(arch)),
                affected
            );
        }
        assert_eq!(
            parse(format!("{header}withdrawn='2026-02-01'\n{versions}").as_bytes()),
            Ok(None)
        );
        assert_eq!(
            parse(b"```toml\n[advisory]\nid='RUSTSEC-bad'\n```"),
            Err("has an invalid advisory ID")
        );
    }
}
