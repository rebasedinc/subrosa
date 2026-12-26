//! Cargo.lock formats 1 to 4 for sr import. Reads each package's name, version, source,
//! checksum, and dependencies. Git sources also retain their reference and revision. A key that the
//! import does not need is skipped, because each release of Cargo can add one.

use super::Error;
use crate::{
    digest::Sha256,
    format::{
        percent_decoded,
        semver::Version,
        toml::{self, Node, Value},
    },
    model::hash::FastMap,
};

/// The newest format of `Cargo.lock` that this reader knows.
const NEWEST: i64 = 4;

/// One package of a `Cargo.lock`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    /// `name`.
    pub name: String,
    /// `version`.
    pub version: Version,
    /// `source`: none for a package of the workspace or of a path.
    pub source: Option<String>,
    /// `checksum`, or the entry of `[metadata]` in format 1.
    pub checksum: Option<Sha256>,
    /// `dependencies`: each as `name`, `name version`, or `name version (source)`.
    pub dependencies: Vec<String>,
}

/// A git source of a `Cargo.lock`: `git+<url>`, then `?<kind>=<value>` for a reference other than the
/// default branch, then `#<revision>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Git {
    /// The URL, as the manifest writes it.
    pub url: String,
    /// `rev`, `tag`, or `branch`, with its value. `None` for the default branch.
    pub reference: Option<(String, String)>,
    /// The commit, in hex.
    pub revision: String,
}

impl Locked {
    /// The git source of the package, with the value of its reference decoded (Cargo writes it with the percent
    /// encoding of RFC 3986). `None` for a source of another kind, and for one that does not read.
    #[must_use]
    pub fn git(&self) -> Option<Git> {
        let (head, revision) = self.source.as_deref()?.strip_prefix("git+")?.rsplit_once('#')?;
        let (url, reference) = match head.split_once('?') {
            None => (head, None),
            Some((url, query)) => match query.split_once('=')? {
                (kind @ ("rev" | "tag" | "branch"), value) => {
                    let value = String::from_utf8(percent_decoded(value)?).ok()?;
                    (url, Some((kind.to_owned(), value)))
                }
                _ => return None,
            },
        };
        Some(Git {
            url: url.to_owned(),
            reference,
            revision: revision.to_owned(),
        })
    }
}

/// Reads the `Cargo.lock` `bytes`.
///
/// # Errors
///
/// Returns [`Error`] for invalid TOML, formats newer than 4, invalid package names or versions, and checksums other
/// than SHA-256.
pub fn read(bytes: &[u8]) -> Result<Vec<Locked>, Error> {
    read_format(bytes).map(|(_, packages)| packages)
}

/// Reads the lock format and its packages. Format 4 uses form encoding for Git queries.
pub(crate) fn read_format(bytes: &[u8]) -> Result<(i64, Vec<Locked>), Error> {
    let document = toml::parse(bytes).map_err(|error| Error {
        message: format!("not valid TOML: {}", error.message()),
        span: error.span(),
    })?;
    let root = document.root();
    let shaped = |node: &Node<'_>, what: &str| Error {
        message: format!("`Cargo.lock` has no valid {what}"),
        span: node.span.range(),
    };
    let format = if let Some(node) = document.get(root, "version") {
        match node.value {
            Value::Integer(format) if (1..=NEWEST).contains(&format) => format,
            Value::Integer(format) => {
                return Err(Error {
                    message: format!(
                        "`Cargo.lock` format {format} is newer than the format {NEWEST} that subrosa reads"
                    ),
                    span: node.span.range(),
                });
            }
            _ => return Err(shaped(node, "`version`")),
        }
    } else {
        1
    };
    // Format 1 keeps each checksum in `[metadata]`, under `checksum <name> <version> (<source>)`.
    let metadata = document.table(root, "metadata")?;
    let mut packages = Vec::new();
    let Some(array) = document.array(root, "package")? else {
        return Ok((format, packages));
    };
    for node in document.items(array) {
        let Value::Table(table) = &node.value else {
            return Err(shaped(node, "`[[package]]`"));
        };
        let string = |key: &str| document.string(table, key);
        let name = string("name")?.ok_or_else(|| shaped(node, "`name`"))?.to_owned();
        let version = string("version")?.and_then(|text| Version::parse(text).ok());
        let version = version.ok_or_else(|| shaped(node, "`version`"))?;
        let source = string("source")?.map(str::to_owned);
        let listed = match (string("checksum")?, metadata) {
            (Some(checksum), _) => Some(checksum),
            (None, Some(metadata)) => {
                let key = format!("checksum {name} {version} ({})", source.as_deref().unwrap_or_default());
                document.string(metadata, &key)?
            }
            (None, None) => None,
        };
        let checksum = match listed {
            None | Some("<none>") => None,
            Some(hex) => Some(
                format!("sha256:{hex}")
                    .parse()
                    .map_err(|_| shaped(node, "`checksum`"))?,
            ),
        };
        let mut dependencies = Vec::new();
        if let Some(listed) = document.array(table, "dependencies")? {
            for item in document.items(listed) {
                match &item.value {
                    Value::String(text) => dependencies.push(text.to_string()),
                    _ => return Err(shaped(item, "`dependencies`")),
                }
            }
        }
        packages.push(Locked {
            name,
            version,
            source,
            checksum,
            dependencies,
        });
    }
    Ok((format, packages))
}

/// The source of a package as a dependency on it names it: a Git source without its commit.
pub(crate) fn without_commit(source: &str) -> &str {
    source.split_once('#').map_or(source, |(named, _)| named)
}

/// Resolves each dependency spelling in a Cargo lock to its unique package index.
pub(crate) fn edges(locked: &[Locked]) -> Vec<Vec<usize>> {
    let mut named: FastMap<&str, Vec<usize>> = FastMap::default();
    for (at, package) in locked.iter().enumerate() {
        named.entry(&package.name).or_default().push(at);
    }
    locked
        .iter()
        .map(|package| {
            package
                .dependencies
                .iter()
                .filter_map(|dependency| {
                    let mut parts = dependency.splitn(3, ' ');
                    let name = parts.next()?;
                    let version = parts.next().map(Version::parse).transpose().ok()?;
                    let source = parts.next();
                    let source = source.map(|s| s.trim_start_matches('(').trim_end_matches(')'));
                    let candidates = named.get(name)?.iter().copied().filter(|&at| {
                        version.as_ref().is_none_or(|v| &locked[at].version == v)
                            && source.is_none_or(|s| {
                                locked[at].source.as_deref().map(without_commit) == Some(without_commit(s))
                            })
                    });
                    let mut found = candidates.clone();
                    let first = found.next()?;
                    if found.next().is_none() {
                        return Some(first);
                    }
                    // Cargo omits the source of a path package even when a registry has the same name and version.
                    let mut paths = candidates.filter(|&at| locked[at].source.is_none());
                    let local = paths.next()?;
                    paths.next().is_none().then_some(local)
                })
                .collect()
        })
        .collect()
}
