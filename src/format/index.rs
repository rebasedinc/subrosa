//! The lines of a registry index: the index format of Cargo, which crates.io serves in the sparse and
//! the git layout. Each line is one JSON object for one version of a package. The reader keeps each field that
//! resolution reads, as written, with the shapes and defaults of the format as Cargo reads it (`IndexPackage` of
//! `cargo-util-schemas`). A key that the format does not name is skipped. A field of the wrong shape, a missing field
//! that has no default, and a field written twice fail the line. Lowering gives each field its meaning
//! (`resolve::Candidate::read`).

use std::{borrow::Cow, collections::BTreeMap};

use super::{
    json::{Event, Reader},
    semver::Version,
    toml::Datetime,
};

/// One version of a package, as one line of an index file writes it. Each text borrows from the line, unless the line
/// writes it with an escape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record<'a> {
    /// `name`.
    pub name: Cow<'a, str>,
    /// `vers`: the version.
    pub vers: Version,
    /// `deps`: each dependency, of each kind.
    pub deps: Vec<Dependency<'a>>,
    /// `features`, by name, with the entries of `features2` added to the feature of each name, as Cargo merges them.
    /// Of two features of one name in one table, the last one counts.
    /// The names sort in byte order.
    pub features: Vec<(Cow<'a, str>, Vec<Cow<'a, str>>)>,
    /// `cksum`: the SHA-256 of the archive, in hex.
    pub cksum: Cow<'a, str>,
    /// `yanked`. Absent is `false`.
    pub yanked: bool,
    /// `links`.
    pub links: Option<Cow<'a, str>>,
    /// `rust_version`: one, two, or three numbers, as `1.85`. A number that it omits is 0.
    pub rust_version: Option<Version>,
    /// `pubtime`: when the version was published, in seconds since the Unix epoch. The line writes it as
    /// `yyyy-mm-ddThh:mm:ssZ`, the one form that Cargo reads.
    pub pubtime: Option<i64>,
    /// `v`: the version of the schema. Absent is 1.
    pub v: u64,
}

/// One dependency of a [`Record`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency<'a> {
    /// `name`: the name that the code uses.
    pub name: Cow<'a, str>,
    /// `req`: the version requirement.
    pub req: Cow<'a, str>,
    /// `features`.
    pub features: Vec<Cow<'a, str>>,
    /// `optional`. Absent is `false`.
    pub optional: bool,
    /// `default_features`. Absent is `true`.
    pub default_features: bool,
    /// `target`: a platform condition or a target name.
    pub target: Option<Cow<'a, str>>,
    /// `kind`: `normal`, `build`, or `dev`. Absent is `normal`.
    pub kind: Option<Cow<'a, str>>,
    /// `registry`: the URL of the index of another registry.
    pub registry: Option<Cow<'a, str>>,
    /// `package`: the name of the package, when `name` renames it.
    pub package: Option<Cow<'a, str>>,
    /// `artifact`: the kinds of an artifact dependency (RFC 3028), each `bin`, `bin:<name>`, `cdylib`, or `staticlib`.
    pub artifact: Option<Vec<Cow<'a, str>>>,
    /// `bindep_target`: the target of the artifacts, or `target` for the target of the build.
    pub bindep_target: Option<Cow<'a, str>>,
    /// `lib`: whether an artifact dependency also links the library. Absent is `false`.
    pub lib: bool,
}

/// The fields of a record, so that a field written twice fails.
const FIELDS: [&str; 11] = [
    "name",
    "vers",
    "deps",
    "features",
    "features2",
    "cksum",
    "yanked",
    "links",
    "rust_version",
    "pubtime",
    "v",
];

/// The fields of a dependency.
const DEPENDENCY: [&str; 13] = [
    "name",
    "req",
    "features",
    "optional",
    "default_features",
    "target",
    "kind",
    "registry",
    "package",
    "public",
    "artifact",
    "bindep_target",
    "lib",
];

/// The `config.json` of a sparse index, as Cargo reads it (`RegistryConfig`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// `dl`: the template of the URL of each archive.
    pub dl: String,
    /// `api`: the root of the web API, which subrosa reads only to publish.
    pub api: Option<String>,
    /// `auth-required`: each request of the index and of the archives needs a credential. Absent is `false`.
    pub auth_required: bool,
}

/// The fields of a `config.json`.
const CONFIG: [&str; 3] = ["dl", "api", "auth-required"];

/// The `config.json` of a sparse index, or `None` when it is no object of the format. A key that the format does not
/// name is skipped. A field of the wrong shape, a missing `dl`, and a field written twice fail the file.
#[must_use]
pub fn config(bytes: &[u8]) -> Option<Config> {
    let mut reader = Reader::new(bytes).ok()?;
    let (mut dl, mut api, mut auth_required) = (None, None, false);
    let mut seen = Seen::default();
    value(&mut reader, |_, event| (event == Event::ObjectStart).then_some(()))?;
    while let Some(key) = seen.key(&mut reader, &CONFIG)? {
        match &*key {
            "dl" => dl = Some(reader.next_string()?),
            "api" => api = reader.next_nullable()?,
            "auth-required" => auth_required = value(&mut reader, boolean)?,
            _ => reader.skip_value().ok()?,
        }
    }
    if reader.next_event().ok()?.is_some() {
        return None;
    }
    Some(Config {
        dl: dl?,
        api,
        auth_required,
    })
}

impl Config {
    /// Cargo-compatible archive URL for `name` and `version`, with hexadecimal SHA-256 `checksum`. Replaces
    /// `{crate}`, `{version}`, `{prefix}`, `{lowerprefix}`, and `{sha256-checksum}` in `dl`. A `dl` with none of them
    /// takes `/{crate}/{version}/download`. The prefix is the directory of the sparse path of the name, in its case.
    #[must_use]
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "the markers of the template of Cargo"
    )]
    pub fn download(&self, name: &str, version: &Version, checksum: &str) -> String {
        const MARKERS: [&str; 5] = ["{crate}", "{version}", "{prefix}", "{lowerprefix}", "{sha256-checksum}"];
        let mut url = self.dl.clone();
        if !MARKERS.iter().any(|marker| url.contains(marker)) {
            url.push_str("/{crate}/{version}/download");
        }
        let prefix = prefix(name);
        url.replace("{crate}", name)
            .replace("{version}", &version.to_string())
            .replace("{prefix}", &prefix)
            .replace("{lowerprefix}", &prefix.to_ascii_lowercase())
            .replace("{sha256-checksum}", checksum)
    }
}

/// Return the lowercase sparse-index path for the ASCII package name `name`.
#[must_use]
pub fn path(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    format!("{}/{name}", prefix(&name))
}

/// Preserve the case of `name` for registries that use `{prefix}` in the download URL.
fn prefix(name: &str) -> String {
    let part = |from: usize, to: usize| name.get(from..to).unwrap_or_default();
    match name.len() {
        1 => "1".to_owned(),
        2 => "2".to_owned(),
        3 => format!("3/{}", part(0, 1)),
        _ => format!("{}/{}", part(0, 2), part(2, 4)),
    }
}

/// The complete cache file with the offset of its first version. Keep the read allocation while a reader uses its rows.
#[derive(Debug)]
pub struct Kept<B> {
    bytes: B,
    start: usize,
}

impl<B: AsRef<[u8]>> Kept<B> {
    /// Each row follows its version. Neither field includes the NUL separator.
    pub fn rows(&self) -> impl Iterator<Item = &[u8]> {
        let bytes = self.bytes.as_ref();
        bytes[self.start..bytes.len() - 1]
            .split(|&byte| byte == 0)
            .skip(1)
            .step_by(2)
    }
}

/// Read Cargo's sparse cache header and check every version and row before accepting the ETag.
#[must_use]
pub fn kept<B: AsRef<[u8]>>(bytes: B) -> Option<(String, Kept<B>)> {
    let raw = bytes.as_ref();
    let rest = raw.strip_prefix(&[3, 2, 0, 0, 0])?.strip_suffix(&[0])?;
    let end = rest.iter().position(|&byte| byte == 0)?;
    let etag = str::from_utf8(&rest[..end]).ok()?.strip_prefix("etag: ")?;
    let fields = rest[end + 1..].split(|&byte| byte == 0).count();
    if !fields.is_multiple_of(2) {
        return None;
    }
    let start = raw.len() - rest.len() + end;
    Some((etag.to_owned(), Kept { bytes, start }))
}

/// The record of one line of an index file, or `None` when the line is no record of the format.
#[must_use]
pub fn read(line: &[u8]) -> Option<Record<'_>> {
    let mut reader = Reader::new(line).ok()?;
    let (mut name, mut vers, mut deps, mut cksum, mut features2) = (None, None, None, None, None);
    let (mut features, mut yanked, mut links, mut rust_version, mut pubtime, mut v) =
        (BTreeMap::new(), false, None, None, None, 1);
    let mut seen = Seen::default();
    value(&mut reader, |_, event| (event == Event::ObjectStart).then_some(()))?;
    while let Some(key) = seen.key(&mut reader, &FIELDS)? {
        match &*key {
            "name" => name = Some(reader.next_string()?),
            "vers" => vers = Some(Version::parse(&reader.next_string::<Cow<'_, str>>()?).ok()?),
            "deps" => deps = Some(value(&mut reader, dependencies)?),
            "features" => features = value(&mut reader, table)?,
            "features2" => features2 = nullable(&mut reader, table)?,
            "cksum" => cksum = Some(reader.next_string()?),
            "yanked" => yanked = nullable(&mut reader, boolean)?.unwrap_or(false),
            "links" => links = reader.next_nullable()?,
            "rust_version" => rust_version = typed(reader.next_nullable()?, rust)?,
            "pubtime" => pubtime = typed(reader.next_nullable()?, instant)?,
            "v" => v = nullable(&mut reader, schema)?.unwrap_or(1),
            _ => reader.skip_value().ok()?,
        }
    }
    if reader.next_event().ok()?.is_some() {
        return None;
    }
    for (name, entries) in features2.unwrap_or_default() {
        features.entry(name).or_default().extend(entries);
    }
    Some(Record {
        name: name?,
        vers: vers?,
        deps: deps?,
        features: features.into_iter().collect(),
        cksum: cksum?,
        yanked,
        links,
        rust_version,
        pubtime,
        v,
    })
}

/// The value that `read` reads from `text`, or `None` for `null`. A text that `read` rejects fails the line.
fn typed<T>(text: Option<Cow<'_, str>>, read: impl Fn(&str) -> Option<T>) -> Option<Option<T>> {
    match text {
        None => Some(None),
        Some(text) => read(&text).map(Some),
    }
}

/// The release of a `rust_version`, as Cargo reads it: one, two, or three numbers with no leading zero, and no
/// prerelease or build. A number that it omits is 0.
fn rust(text: &str) -> Option<Version> {
    let mut numbers = text.split('.').map(super::decimal);
    let major = numbers.next()??;
    let minor = numbers.next().unwrap_or(Some(0))?;
    let patch = numbers.next().unwrap_or(Some(0))?;
    numbers.next().is_none().then(|| Version::new(major, minor, patch))
}

/// The seconds since the Unix epoch of a publish time `yyyy-mm-ddThh:mm:ssZ`, the one form that Cargo reads.
fn instant(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() != 20 || bytes[10] != b'T' || bytes[19] != b'Z' {
        return None;
    }
    let Datetime {
        date: Some(date),
        time: Some(time),
        offset: Some(_),
    } = Datetime::parse(text)?
    else {
        return None;
    };
    let seconds = i64::from(time.hour) * 3_600 + i64::from(time.minute) * 60 + i64::from(time.second);
    Some(date.unix_days() * 86_400 + seconds)
}

/// The fields of one object that the reader has read.
#[derive(Default)]
struct Seen(u16);

impl Seen {
    /// The next key of an object, or `None` at its end. The outer `None` is neither, or a field of `fields` that the
    /// object writes again.
    fn key<'a>(&mut self, reader: &mut Reader<'a>, fields: &[&str]) -> Option<Option<Cow<'a, str>>> {
        let Some(key) = reader.next_key()? else {
            return Some(None);
        };
        if let Some(index) = fields.iter().position(|field| *field == key) {
            let bit = 1 << index;
            if self.0 & bit != 0 {
                return None;
            }
            self.0 |= bit;
        }
        Some(Some(key))
    }
}

/// The next value, which `read` reads from its first event.
fn value<'a, T>(reader: &mut Reader<'a>, read: impl FnOnce(&mut Reader<'a>, Event<'a>) -> Option<T>) -> Option<T> {
    let event = reader.next_event().ok()??;
    read(reader, event)
}

/// The next value, which `read` reads from its first event, or `None` for `null`.
fn nullable<'a, T>(
    reader: &mut Reader<'a>,
    read: impl FnOnce(&mut Reader<'a>, Event<'a>) -> Option<T>,
) -> Option<Option<T>> {
    match reader.next_event().ok()?? {
        Event::Null => Some(None),
        event => read(reader, event).map(Some),
    }
}

fn boolean(_: &mut Reader<'_>, event: Event<'_>) -> Option<bool> {
    match event {
        Event::Bool(value) => Some(value),
        _ => None,
    }
}

/// A version of the schema, which fits `u32` as in Cargo.
fn schema(_: &mut Reader<'_>, event: Event<'_>) -> Option<u64> {
    match event {
        Event::Number(number) => number.as_u64().filter(|&v| u32::try_from(v).is_ok()),
        _ => None,
    }
}

fn strings<'a>(reader: &mut Reader<'a>, event: Event<'a>) -> Option<Vec<Cow<'a, str>>> {
    if event != Event::ArrayStart {
        return None;
    }
    reader.array(|_, event| match event {
        Event::Str(text) => Some(text.decode()),
        _ => None,
    })
}

/// A table of features: an object that maps each name to an array of entries.
fn table<'a>(reader: &mut Reader<'a>, event: Event<'a>) -> Option<BTreeMap<Cow<'a, str>, Vec<Cow<'a, str>>>> {
    if event != Event::ObjectStart {
        return None;
    }
    let mut table = BTreeMap::new();
    while let Some(name) = reader.next_key()? {
        let entries = value(reader, strings)?;
        drop(table.insert(name, entries));
    }
    Some(table)
}

fn dependencies<'a>(reader: &mut Reader<'a>, event: Event<'a>) -> Option<Vec<Dependency<'a>>> {
    if event != Event::ArrayStart {
        return None;
    }
    reader.array(|reader, event| match event {
        Event::ObjectStart => dependency(reader),
        _ => None,
    })
}

/// The rest of one dependency, after its `{`.
fn dependency<'a>(reader: &mut Reader<'a>) -> Option<Dependency<'a>> {
    let (mut name, mut req) = (None, None);
    let mut dep = Dependency {
        name: Cow::Borrowed(""),
        req: Cow::Borrowed(""),
        features: Vec::new(),
        optional: false,
        default_features: true,
        target: None,
        kind: None,
        registry: None,
        package: None,
        artifact: None,
        bindep_target: None,
        lib: false,
    };
    let mut seen = Seen::default();
    while let Some(key) = seen.key(reader, &DEPENDENCY)? {
        match &*key {
            "name" => name = Some(reader.next_string()?),
            "req" => req = Some(reader.next_string()?),
            "features" => dep.features = value(reader, strings)?,
            "optional" => dep.optional = value(reader, boolean)?,
            "default_features" => dep.default_features = value(reader, boolean)?,
            "target" => dep.target = reader.next_nullable()?,
            "kind" => dep.kind = reader.next_nullable()?,
            "registry" => dep.registry = reader.next_nullable()?,
            "package" => dep.package = reader.next_nullable()?,
            "public" => _ = nullable(reader, boolean)?,
            "artifact" => dep.artifact = nullable(reader, strings)?,
            "bindep_target" => dep.bindep_target = reader.next_nullable()?,
            "lib" => dep.lib = value(reader, boolean)?,
            _ => reader.skip_value().ok()?,
        }
    }
    dep.name = name?;
    dep.req = req?;
    Some(dep)
}
