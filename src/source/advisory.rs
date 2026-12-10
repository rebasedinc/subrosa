//! The RustSec snapshot of a supply-chain check. The archive digest keys its parsed package index.

use std::{
    collections::BTreeSet,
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

pub(crate) const REVISION: &str = "35cac1c5054654c38bccc4e77818412dd03f1f3d";
pub(crate) const SHA256: Sha256 = Sha256::from_bytes([
    0x36, 0xb0, 0x92, 0xba, 0x4b, 0xa3, 0xab, 0x21, 0x1c, 0x6a, 0x21, 0x5a, 0xe2, 0x59, 0xdd, 0x84, 0xd5, 0x44, 0x1e,
    0x04, 0x1f, 0xe6, 0x88, 0xc5, 0xc4, 0x6e, 0x4f, 0x80, 0x18, 0x4d, 0x1a, 0xd1,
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
    if let Some(date) = doc.get(table, "withdrawn") {
        let day = match &date.value {
            toml::Value::Datetime(day) => Some(*day),
            toml::Value::String(text) => toml::Datetime::parse(text),
            _ => None,
        };
        if !day.is_some_and(|day| day.date.is_some() && day.time.is_none()) {
            return Err("has an invalid withdrawal date");
        }
        return Ok(None);
    }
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
    let platforms = |name| affected.map_or_else(|| Ok(Vec::new()), |table| strings(table, name, false));
    Ok(Some(Advisory {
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
    }))
}

/// The time spent waiting for the archive and decoding it. A cache hit reports its retained bytes.
pub(crate) struct Snapshot {
    pub(crate) hash: Sha256,
    pub(crate) records: Vec<Advisory>,
    pub(crate) waited: Duration,
    pub(crate) parsed: Duration,
    pub(crate) stored: usize,
}

#[derive(Default)]
struct Index {
    records: Vec<Advisory>,
    ids: BTreeSet<String>,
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
            if let Some(mut entry) = parse(&self.body).map_err(invalid)? {
                entry.toolchain = self
                    .path
                    .split_once('/')
                    .is_some_and(|(_, rest)| rest.starts_with("rust/"));
                if !self.path.ends_with(&format!("/{}/{}.md", entry.package, entry.id))
                    || !self.ids.insert(entry.id.clone())
                {
                    return Err(invalid("has a conflicting package or advisory ID"));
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

/// Loads the project's verified archive, or the snapshot pinned by this release.
pub(crate) async fn snapshot(
    runtime: &rt::Context,
    net: &Net,
    store: &Store,
    pin: Option<&(String, Sha256)>,
    root: &Path,
) -> Result<Snapshot, Diagnostic> {
    let (url, hash) = pin.cloned().unwrap_or_else(|| {
        (
            format!("https://codeload.github.com/RustSec/advisory-db/tar.gz/{REVISION}"),
            SHA256,
        )
    });
    load(runtime, net, store, &url, hash, root).await.map_err(|why| {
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

/// Gets the index by checksum. Only a complete verified archive can publish a new index.
async fn load(
    runtime: &rt::Context,
    net: &Net,
    store: &Store,
    source: &str,
    hash: Sha256,
    root: &Path,
) -> Result<Snapshot, Diagnostic> {
    let mut key = Encoder::new(Domain::Index);
    key.str("rustsec-v3");
    key.bytes(hash.as_bytes());
    let key: B3 = key.finish();
    let owned = store.clone();
    if let Some((records, stored)) = runtime
        .blocking(0, move || {
            let bytes = owned.index(&key)?;
            let mut d = Decoder::new(&bytes);
            let records = Vec::<Advisory>::decode(&mut d)?;
            (!records.is_empty()
                && d.rest().is_empty()
                && records.is_sorted_by(|a, b| (&a.package, &a.id) < (&b.package, &b.id)))
            .then_some((records, record::Body::stored_len(bytes.len())))
        })
        .await
    {
        return Ok(Snapshot {
            hash,
            records,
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
    let state = (Reading::new(hash, false), Index::default());
    let feed = |(reading, index): &mut (Reading, Index), batch: archive::Batch| {
        batch.consume(|bytes| reading.feed(bytes, &mut |event| index.take(event)))
    };
    let finish = |(reading, mut index): (Reading, Index)| {
        reading.finish()?;
        if index.records.is_empty() {
            return Err(Refused::Tar(tar::Error {
                rule: "the archive contains no package advisories",
            }));
        }
        index
            .records
            .sort_unstable_by(|a, b| (&a.package, &a.id).cmp(&(&b.package, &b.id)));
        Ok(index.records)
    };
    let (records, flow) = archive::stream(runtime, &mut body, state, (feed, finish), archive::Bound::Cpu)
        .await
        .map_err(error)?;
    let owned = store.clone();
    let (records, stored) = runtime
        .blocking(0, move || {
            let mut w = Writer::into(record::start(store::INDEX));
            records.encode(&mut w);
            let bytes = w.finish();
            let stored = record::Body::stored_len(bytes.len() - record::header(store::INDEX).len());
            owned.write_index(&key, bytes).map(|()| (records, stored))
        })
        .await
        .map_err(|error| Diagnostic::error("SR5002", format!("cannot store the RustSec index: {error}")))?;
    Ok(Snapshot {
        hash,
        records,
        stored,
        waited: opened + flow.waited,
        parsed: flow.decoding,
    })
}

#[cfg(test)]
mod tests {
    use super::{Version, parse};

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
