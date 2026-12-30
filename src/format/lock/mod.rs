//! The lock file of a domain: `subrosa.lock`, a TOML document in the one canonical form that [`write()`] gives.
//!
//! The reader preserves input inline-table text. A resolve compares that text with its own canonical inputs. Records
//! take their types: a version, a checksum, and lists of identities. The meaning of an identity and of a requirement
//! belongs to the resolver. A lock with merge markers reads as its two sides.

pub mod cargo;

use std::{fmt::Write as _, ops::Range};

use super::{
    semver::Version,
    toml::{self, Document, Node, Table, TableKind, Value},
};
use crate::{
    digest::Sha256,
    model::hash::{FastMap, FastSet},
};

/// The format of the lock.
pub const FORMAT: u32 = 1;

/// Revision 1 adds `binds`. Revision 2 adds tool solutions. Revision 3 records patch scope and selected edges.
pub const REVISION: u32 = 3;

/// A lock file: the inputs of the resolve that wrote it, and its records.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lock {
    /// `[options]`: the policy of the domain.
    pub options: Options,
    /// `[patch]`: each root patch, by name, as the text of its inline table.
    pub patch: Vec<(String, String)>,
    /// One validated binding per selected replacement, by patch key.
    pub patch_use: Vec<(String, String)>,
    /// `[toolchain.build]`: the build toolchain of the project, in the lock of the default domain alone.
    pub build: Option<Box<Toolchain>>,
    /// `[toolchain.nightly]`: the toolchain of the `nightly` role of a project whose build toolchain is no nightly, in the
    /// lock of the default domain alone. Its `channel` is the input `[toolchain] nightly`.
    pub nightly: Option<Box<Toolchain>>,
    /// `[msrv."<release>"]`: the exact stable toolchain of a `rust-version`, by release, in the lock of the default
    /// domain alone. Its key, channel, and release name the same full stable version.
    pub msrv: Vec<Toolchain>,
    /// `[shared]`: each shared requirement once, as its table writes it, as the text of its inline table.
    pub shared: Vec<String>,
    /// `[member.<name>]`, by name.
    pub members: Vec<Member>,
    /// `[package."<identity>"]`, by identity.
    pub packages: Vec<Package>,
    /// `[solution."<name>"]`: each named solution other than `default` by name, as `msrv 1.85.0`, with its records
    /// that differ from `packages`, by identity. A promise that does not hold has no table.
    pub solutions: Vec<(String, Vec<Package>)>,
    /// `[bindings."<name>"]`: for each named solution by name, each member that its bound reaches, by name, with the
    /// identity of each record that the requirements of the member bind in it. A promise that does not
    /// hold keeps the members with no binding.
    pub bindings: Vec<(String, Bindings)>,
    /// `[binds."<name>"]`: for each named solution by name, the `binds` of each member that has one.
    pub binds: Vec<(String, Binds)>,
    /// Each project tool and its complete host solution.
    pub tools: Vec<Tool>,
}

/// One named tool solution. Each dependency names a package in this solution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tool {
    /// The name in the root `[tools]` table.
    pub name: String,
    /// The requirement that selected this tool.
    pub requirement: String,
    /// The package identity that supplies the binary.
    pub root: String,
    /// The tool package and its dependencies, in identity order.
    pub packages: Vec<Package>,
}

impl Lock {
    /// The default records and each different record of another solution.
    pub(crate) fn records(&self) -> impl Iterator<Item = &Package> {
        self.packages
            .iter()
            .chain(self.solutions.iter().flat_map(|(_, records)| records))
    }
}

/// The bindings of a named solution: each member that its bound reaches, by name, with the identity of each record that
/// the requirements of the member bind in it.
pub type Bindings = Vec<(String, Vec<String>)>;

/// The `binds` of the members of a named solution: each member that has one, by name, with its `binds`.
pub type Binds = Vec<(String, Vec<Bind>)>;

/// One entry of `binds`: the record that each entry with the requirement `version` on the package of the record binds.
/// The lock holds it where rule 9 of the resolver derives another record for the entry: a newer record that it matches
/// declares no feature that the entry asks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bind {
    /// `version`: the requirement of the entry as the resolver writes it, `*` for none.
    pub version: String,
    /// `record`: the identity of the record.
    pub record: String,
}

/// `[options]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// `duplicates`.
    pub duplicates: String,
    /// `min-publish-age`, as the manifest writes it.
    pub min_publish_age: String,
    /// `targets`: the declared target set. `None` for the open set.
    pub targets: Option<Vec<String>>,
    /// `allow`: each `[policy.allow]` entry, as the text of its inline table.
    pub allow: Vec<String>,
    /// `registries`: each alternative registry, by name, and the URL of its sparse index.
    pub registries: Vec<(String, String)>,
}

/// `[toolchain.build]`, `[toolchain.nightly]`, and each `[msrv."<release>"]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    /// `channel`: the `[toolchain] channel` of the root, or `stable`.
    pub channel: String,
    /// `release`: the release of `rustc` in its channel manifest.
    pub release: Version,
    /// `date`: the date of its channel manifest, `YYYY-MM-DD`.
    pub date: String,
    /// `commit`: the commit of `rustc`, 40 lowercase hexadecimal digits.
    pub commit: String,
    /// `manifest`: the SHA-256 of its channel manifest.
    pub manifest: Sha256,
}

impl Toolchain {
    /// The release. That of a nightly or a beta also names its date, because two of them can have one release.
    #[must_use]
    pub fn dated(&self) -> Version {
        let dated = || Version::parse(&format!("{}+{}", self.release, self.date)).ok();
        (!self.release.pre.is_empty())
            .then(dated)
            .flatten()
            .unwrap_or_else(|| self.release.clone())
    }
}

/// The inputs of one member and the records that its requirements bind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    /// Its package name.
    pub name: String,
    /// `dir`: its directory, relative to the root, with `/`.
    pub dir: String,
    /// `links`.
    pub links: Option<String>,
    /// `rust-version`: the oldest rustc that builds it for its users.
    pub rust_version: Option<String>,
    /// `requires`: by table of the manifest, such as `test-deps`, each requirement on a package outside the workspace,
    /// as the text of its inline table. A use of a line of `[shared]` holds the keys of its use alone.
    pub requires: Vec<(String, Vec<String>)>,
    /// `deps`: the identity of each record that a requirement binds.
    pub deps: Vec<String>,
    /// `binds`: the record of each requirement that rule 9 does not derive.
    pub binds: Vec<Bind>,
}

impl Member {
    /// Each line of `requires`.
    pub fn lines(&self) -> impl Iterator<Item = &String> {
        self.requires.iter().flat_map(|(_, lines)| lines)
    }
}

/// One record: a bucket of a package from a source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    /// Its identity: `<name> <bucket>`, with ` (<source>)` for a source other than `crates-io`.
    pub identity: String,
    /// `version`.
    pub version: Version,
    /// `pinned = true`: a prerelease that `sr update --precise` named, which stays until `sr update` names its package.
    pub pinned: bool,
    /// `revision`: the commit of a git package, with its object format, as `sha1:<40 hex>`.
    pub revision: Option<String>,
    /// `dir`: the directory of a git package in the tree of its revision, absent for the top of the tree.
    pub dir: Option<String>,
    /// `sha256`: the SHA-256 of the archive of a registry package, in hex.
    pub checksum: Option<Sha256>,
    /// `publisher`: who published the version, as the checksum log of its registry gives it: `token`, or
    /// `github <owner>/<repo> <workflow>` for a trusted publish.
    pub publisher: Option<String>,
    /// `targets`: the declared targets where it applies, when that is not each of them.
    pub targets: Vec<String>,
    /// `requires`: the requirements of a path package, as the text of each inline table.
    pub requires: Vec<String>,
    /// `deps`: the identity of each record that one of its edges binds.
    pub deps: Vec<String>,
    /// `binds`: the record of each edge that rule 9 does not derive.
    pub binds: Vec<Bind>,
}

/// What a lock file holds.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "a value lives for one resolve, so its size costs nothing"
)]
pub enum Read {
    /// One lock.
    One(Lock),
    /// The two sides of a merge with conflicts: ours, then theirs, each with the common lines.
    Merge(Lock, Lock),
}

/// Why a lock file does not read: a message, and the bytes of the side that it concerns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// What is wrong.
    pub message: String,
    /// Where, in the text of the side.
    pub span: Range<usize>,
}

impl From<toml::TypeMismatch> for Error {
    fn from(error: toml::TypeMismatch) -> Self {
        Self {
            message: error.message(),
            span: error.span(),
        }
    }
}

/// Reads the lock file `bytes`.
///
/// # Errors
///
/// Returns [`Error`] for invalid TOML, unsupported [`FORMAT`], incorrectly shaped values, or misplaced merge markers.
/// Unknown keys fail in current or older revisions.
pub fn read(bytes: &[u8]) -> Result<Read, Error> {
    match sides(bytes)? {
        None => document(bytes, true).map(Read::One),
        Some((ours, theirs)) => Ok(Read::Merge(document(&ours, false)?, document(&theirs, false)?)),
    }
}

/// The text of `lock` in the canonical form: tables and keys in a fixed order, LF line ends, and a final newline.
#[must_use]
pub fn write(lock: &Lock) -> String {
    write_with(lock, &lock.options.allow, |_, _| true)
}

/// Serialize a projection of the member bindings with the allowances of this request.
pub(crate) fn write_with(lock: &Lock, allow: &[String], include: impl Fn(&str, &str) -> bool) -> String {
    let single = single(lock.records());
    // The oldest revision that holds each key of the lock.
    let binds = (lock.members.iter().map(|member| &member.binds))
        .chain(lock.packages.iter().map(|package| &package.binds))
        .chain(
            lock.solutions
                .iter()
                .flat_map(|(_, packages)| packages.iter().map(|package| &package.binds)),
        );
    let revision = if !lock.patch.is_empty() {
        3
    } else if lock.tools.is_empty() {
        u32::from(binds.into_iter().any(|binds| !binds.is_empty()) || !lock.binds.is_empty())
    } else {
        2
    };
    let mut out = format!("version = \"{FORMAT}.{revision}\"\n\n[options]\n");
    let options = &lock.options;
    line(&mut out, "duplicates", &toml::quote(&options.duplicates));
    line(&mut out, "min-publish-age", &toml::quote(&options.min_publish_age));
    if let Some(targets) = &options.targets {
        line(&mut out, "targets", &toml::string_array(targets));
    }
    list(&mut out, "allow", allow);
    for (name, url) in &options.registries {
        line(&mut out, &format!("registries.{}", toml::key(name)), &toml::quote(url));
    }
    if !lock.patch.is_empty() {
        out.push_str("\n[patch]\n");
        for (name, value) in &lock.patch {
            line(&mut out, &toml::key(name), value);
        }
    }
    if !lock.patch_use.is_empty() {
        out.push_str("\n[patch-use]\n");
        for (key, edge) in &lock.patch_use {
            line(&mut out, &toml::key(key), &toml::quote(edge));
        }
    }
    if let Some(build) = &lock.build {
        toolchain(&mut out, "toolchain.build", build);
    }
    if let Some(nightly) = &lock.nightly {
        toolchain(&mut out, "toolchain.nightly", nightly);
    }
    for minimum in &lock.msrv {
        toolchain(
            &mut out,
            &format!("msrv.{}", toml::key(&minimum.release.to_string())),
            minimum,
        );
    }
    if !lock.shared.is_empty() {
        out.push_str("\n[shared]\n");
        list(&mut out, "requires", &lock.shared);
    }
    for member in &lock.members {
        writeln!(out, "\n[member.{}]", toml::key(&member.name)).unwrap_or_default();
        line(&mut out, "dir", &toml::quote(&member.dir));
        if let Some(links) = &member.links {
            line(&mut out, "links", &toml::quote(links));
        }
        if let Some(bound) = &member.rust_version {
            line(&mut out, "rust-version", &toml::quote(bound));
        }
        for (table, lines) in &member.requires {
            list(&mut out, &format!("requires.{}", toml::key(table)), lines);
        }
        let deps = member.deps.iter().filter(|dep| include(&member.name, dep));
        list(&mut out, "deps", &edges(&single, deps));
        list(&mut out, "binds", &bound(&member.binds));
    }
    records(&mut out, ("package", &single), &lock.packages);
    for (name, packages) in &lock.solutions {
        let table = format!("solution.{}", toml::key(name));
        writeln!(out, "\n[{table}]").unwrap_or_default();
        records(&mut out, (&table, &single), packages);
    }
    for (name, members) in &lock.bindings {
        writeln!(out, "\n[bindings.{}]", toml::key(name)).unwrap_or_default();
        for (member, deps) in members {
            // An exact empty binding stays explicit.
            match deps.is_empty() {
                true => line(&mut out, &toml::key(member), "[]"),
                false => list(&mut out, &toml::key(member), &edges(&single, deps)),
            }
        }
    }
    for (name, members) in &lock.binds {
        writeln!(out, "\n[binds.{}]", toml::key(name)).unwrap_or_default();
        for (member, binds) in members {
            list(&mut out, &toml::key(member), &bound(binds));
        }
    }
    for tool in &lock.tools {
        let table = format!("tool.{}", toml::key(&tool.name));
        writeln!(out, "\n[{table}]").unwrap_or_default();
        line(&mut out, "requirement", &toml::quote(&tool.requirement));
        line(&mut out, "root", &toml::quote(&tool.root));
        records(
            &mut out,
            (&format!("{table}.package"), &self::single(tool.packages.iter())),
            &tool.packages,
        );
    }
    out
}

/// Each entry of `binds` as the text of its inline table.
fn bound(binds: &[Bind]) -> Vec<String> {
    (binds.iter())
        .map(|bind| {
            format!(
                "{{ version = {}, record = {} }}",
                toml::quote(&bind.version),
                toml::quote(&bind.record)
            )
        })
        .collect()
}

/// The table `table` of the toolchain `record`.
fn toolchain(out: &mut String, table: &str, record: &Toolchain) {
    writeln!(out, "\n[{table}]").unwrap_or_default();
    line(out, "channel", &toml::quote(&record.channel));
    line(out, "release", &toml::quote(&record.release.to_string()));
    line(out, "date", &toml::quote(&record.date));
    line(out, "commit", &toml::quote(&record.commit));
    line(out, "manifest", &toml::quote(&record.manifest.to_string()));
}

/// The identity of each name in the tables of a lock, `None` for a name of more than one identity. An edge to the one
/// identity of a name is the name alone, as `Cargo.lock` writes it. So a move of a package to
/// another bucket changes its record, not the lines of the records that take it.
type Single<'l> = FastMap<&'l str, Option<&'l str>>;

/// Maps each package name to its sole identity in these records.
fn single<'a>(records: impl Iterator<Item = &'a Package>) -> Single<'a> {
    let mut single = Single::default();
    for identity in records.map(|package| package.identity.as_str()) {
        let held = single.entry(name_of(identity)).or_insert(Some(identity));
        if *held != Some(identity) {
            *held = None;
        }
    }
    single
}

/// `edges` as TOML strings, each as its name alone where the lock holds one identity of that name: that of the edge.
fn edges<'a>(single: &Single<'_>, edges: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    edges
        .into_iter()
        .map(|edge| match single.get(name_of(edge)) {
            Some(&Some(identity)) if identity == edge => toml::quote(name_of(edge)),
            _ => toml::quote(edge),
        })
        .collect()
}

/// The name of an identity: `serde` for `serde 1`.
pub(crate) fn name_of(identity: &str) -> &str {
    identity.split(' ').next().unwrap_or(identity)
}

/// Each record of `packages` as a table under `table`, with the edges of `single`.
fn records(out: &mut String, (table, single): (&str, &Single<'_>), packages: &[Package]) {
    for package in packages {
        writeln!(out, "\n[{table}.{}]", toml::key(&package.identity)).unwrap_or_default();
        line(out, "version", &toml::quote(&package.version.to_string()));
        if let Some(revision) = &package.revision {
            line(out, "revision", &toml::quote(revision));
        }
        if let Some(dir) = &package.dir {
            line(out, "dir", &toml::quote(dir));
        }
        if package.pinned {
            line(out, "pinned", "true");
        }
        if let Some(checksum) = &package.checksum {
            line(out, "sha256", &toml::quote(checksum.hex().digits(64)));
        }
        if let Some(publisher) = &package.publisher {
            line(out, "publisher", &toml::quote(publisher));
        }
        list(out, "targets", &quoted(&package.targets));
        list(out, "requires", &package.requires);
        list(out, "deps", &edges(single, &package.deps));
        list(out, "binds", &bound(&package.binds));
    }
}

fn line(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push_str(" = ");
    out.push_str(value);
    out.push('\n');
}

fn quoted(items: &[String]) -> Vec<String> {
    items.iter().map(|item| toml::quote(item)).collect()
}

/// An array with one item on each line, when `items` holds one. A merge of two changes to one array then conflicts
/// only where they change adjacent items.
fn list(out: &mut String, key: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    out.push_str(key);
    out.push_str(" = [\n");
    for item in items {
        out.push(' ');
        out.push_str(item);
        out.push_str(",\n");
    }
    out.push_str("]\n");
}

/// The text of ours and of theirs.
type Sides = (Vec<u8>, Vec<u8>);

/// The two sides of a text with merge markers, or `None` for a text with none. A diff3 base section is dropped.
fn sides(bytes: &[u8]) -> Result<Option<Sides>, Error> {
    #[derive(PartialEq)]
    enum At {
        Common,
        Ours,
        Base,
        Theirs,
    }
    let marker = |line: &[u8], mark: &[u8]| {
        line.strip_prefix(mark)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b" ") || rest == b"\r")
    };
    let (mut ours, mut theirs, mut at, mut found) = (Vec::new(), Vec::new(), At::Common, false);
    let mut offset = 0;
    for line in bytes.split_inclusive(|&byte| byte == b'\n') {
        let text = line.strip_suffix(b"\n").unwrap_or(line);
        let next = match (&at, text) {
            (At::Common, _) if marker(text, b"<<<<<<<") => Some(At::Ours),
            (At::Ours, _) if marker(text, b"|||||||") => Some(At::Base),
            (At::Ours | At::Base, _) if marker(text, b"=======") => Some(At::Theirs),
            (At::Theirs, _) if marker(text, b">>>>>>>") => Some(At::Common),
            _ if [b"<<<<<<<".as_slice(), b"|||||||", b"=======", b">>>>>>>"]
                .iter()
                .any(|mark| marker(text, mark)) =>
            {
                return Err(Error {
                    message: "a merge marker out of order".to_owned(),
                    span: offset..offset + text.len(),
                });
            }
            _ => None,
        };
        offset += line.len();
        if let Some(next) = next {
            if !found {
                // Each line before the first marker is common.
                let common = &bytes[..offset - line.len()];
                (ours, theirs) = (common.to_vec(), common.to_vec());
            }
            found = true;
            at = next;
            continue;
        }
        match at {
            At::Common if found => {
                ours.extend_from_slice(line);
                theirs.extend_from_slice(line);
            }
            At::Common | At::Base => {}
            At::Ours => ours.extend_from_slice(line),
            At::Theirs => theirs.extend_from_slice(line),
        }
    }
    match (found, at == At::Common) {
        (false, _) => Ok(None),
        (true, true) => Ok(Some((last_tables(&ours), last_tables(&theirs)))),
        (true, false) => Err(Error {
            message: "a merge conflict with no end marker".to_owned(),
            span: bytes.len()..bytes.len(),
        }),
    }
}

/// `side` with the last definition of each table only. git merges lines, not tables, so a side can define a record
/// twice when both sides change it, or add it, near the same place.
fn last_tables(side: &[u8]) -> Vec<u8> {
    let (mut tables, mut start, mut offset) = (Vec::new(), 0, 0);
    for line in side.split_inclusive(|&byte| byte == b'\n') {
        if line.starts_with(b"[") && offset > start {
            tables.push(&side[start..offset]);
            start = offset;
        }
        offset += line.len();
    }
    tables.push(&side[start..]);
    fn header(table: &[u8]) -> &[u8] {
        table.split(|&byte| byte == b'\n').next().unwrap_or_default()
    }
    let last: FastMap<&[u8], usize> = (tables.iter().enumerate())
        .map(|(at, table)| (header(table), at))
        .collect();
    (tables.iter().enumerate())
        .filter(|&(at, table)| !table.starts_with(b"[") || last.get(header(table)) == Some(&at))
        .flat_map(|(_, table)| table.iter().copied())
        .collect()
}

/// The lock of one side. Each merge side includes common lines. These can name a record exclusive to the other side,
/// or a bucket beside this side's bucket. A side's short edge therefore stays short when it cannot identify one
/// record. `whole` rejects such edges. Sides supply only versions to resolution.
fn document(bytes: &[u8], whole: bool) -> Result<Lock, Error> {
    let document = toml::parse(bytes).map_err(|error| Error {
        message: format!("not valid TOML: {}", error.message()),
        span: error.span(),
    })?;
    let text = std::str::from_utf8(bytes).unwrap_or_default();
    let root = document.root();
    let version = document.get(root, "version").ok_or_else(|| Error {
        message: "the first line names no `version`".to_owned(),
        span: 0..0,
    })?;
    let revision = revision(version)?;
    let reader = Reader {
        document: &document,
        text,
        lenient: revision > REVISION,
    };
    reader.known(
        root,
        &[
            "version",
            "options",
            "patch",
            "patch-use",
            "toolchain",
            "msrv",
            "shared",
            "member",
            "package",
            "solution",
            "bindings",
            "binds",
            "tool",
        ],
    )?;
    let mut lock = Lock::default();
    if let Some(options) = reader.table(root, "options")? {
        reader.known(
            options,
            &["duplicates", "min-publish-age", "targets", "allow", "registries"],
        )?;
        let mut registries = Vec::new();
        if let Some(table) = reader.table(options, "registries")? {
            for (key, _) in document.entries(table) {
                let url = reader.string(table, &key.name)?.unwrap_or_default();
                registries.push((key.name.to_string(), url));
            }
        }
        lock.options = Options {
            duplicates: reader.string(options, "duplicates")?.unwrap_or_default(),
            min_publish_age: reader.string(options, "min-publish-age")?.unwrap_or_default(),
            targets: reader.strings(options, "targets")?,
            allow: reader.tables(options, "allow")?,
            registries,
        };
    }
    if let Some(patch) = reader.table(root, "patch")? {
        for (key, node) in document.entries(patch) {
            lock.patch.push((key.name.to_string(), reader.inline(node)?));
        }
    }
    if let Some(used) = reader.table(root, "patch-use")? {
        let keys: crate::model::hash::FastSet<_> = lock.patch.iter().map(|(name, _)| name.as_str()).collect();
        for (key, node) in document.entries(used) {
            let Value::String(edge) = &node.value else {
                return Err(Error {
                    message: "a patch binding takes a string".to_owned(),
                    span: node.span.range(),
                });
            };
            if !keys.contains(&*key.name) {
                return Err(Error {
                    message: "a patch binding needs a patch entry".to_owned(),
                    span: key.span.range(),
                });
            }
            lock.patch_use.push((key.name.to_string(), edge.to_string()));
        }
    }
    if let Some(toolchains) = reader.table(root, "toolchain")? {
        reader.known(toolchains, &["build", "nightly"])?;
        // A lock of a higher revision can hold a table that this revision does not know, which it skips.
        for (key, node) in document.entries(toolchains) {
            let slot = match &*key.name {
                "build" => &mut lock.build,
                "nightly" => &mut lock.nightly,
                _ => continue,
            };
            *slot = Some(Box::new(reader.toolchain(node, &format!("toolchain.{}", key.name))?));
        }
    }
    if let Some(minimums) = reader.table(root, "msrv")? {
        for (key, node) in document.entries(minimums) {
            let minimum = reader.toolchain(node, &format!("msrv.\"{}\"", key.name))?;
            // Each key, channel, and release names the same full stable version.
            let release = &minimum.release;
            let full = Version::new(release.major, release.minor, release.patch);
            if full != *release || full.to_string() != *key.name || minimum.channel != *key.name {
                return Err(Error {
                    message: format!(
                        "`msrv.\"{}\"` takes the channel and the release of that full stable version",
                        key.name
                    ),
                    span: node.span.range(),
                });
            }
            lock.msrv.push(minimum);
        }
    }
    if let Some(shared) = reader.table(root, "shared")? {
        reader.known(shared, &["requires"])?;
        lock.shared = reader.tables(shared, "requires")?;
    }
    if let Some(members) = reader.table(root, "member")? {
        for (key, node) in document.entries(members) {
            let table = reader.of(node)?;
            reader.known(table, &["dir", "links", "rust-version", "requires", "deps", "binds"])?;
            let mut requires = Vec::new();
            if let Some(tables) = reader.table(table, "requires")? {
                for (key, _) in document.entries(tables) {
                    let lines = reader.tables(tables, &key.name)?;
                    // The writer names no table without a line.
                    if !lines.is_empty() {
                        requires.push((key.name.to_string(), lines));
                    }
                }
            }
            lock.members.push(Member {
                name: key.name.to_string(),
                dir: reader.string(table, "dir")?.unwrap_or_default(),
                links: reader.string(table, "links")?,
                rust_version: reader.string(table, "rust-version")?,
                requires,
                deps: reader.strings(table, "deps")?.unwrap_or_default(),
                binds: reader.binds(table, "binds")?,
            });
        }
    }
    if let Some(packages) = reader.table(root, "package")? {
        lock.packages = reader.records(packages)?;
    }
    if let Some(solutions) = reader.table(root, "solution")? {
        for (key, node) in document.entries(solutions) {
            lock.solutions
                .push((key.name.to_string(), reader.records(reader.of(node)?)?));
        }
    }
    if let Some(tools) = reader.table(root, "tool")? {
        for (key, node) in document.entries(tools) {
            let table = reader.of(node)?;
            reader.known(table, &["requirement", "root", "package"])?;
            let missing = |field: &str| Error {
                message: format!("tool `{}` has no `{field}`", key.name),
                span: node.span.range(),
            };
            let root = reader.string(table, "root")?.ok_or_else(|| missing("root"))?;
            let requirement = reader
                .string(table, "requirement")?
                .ok_or_else(|| missing("requirement"))?;
            let packages = reader
                .table(table, "package")?
                .map(|table| reader.records(table))
                .transpose()?
                .unwrap_or_default();
            let mut scope = Lock {
                packages,
                ..Lock::default()
            };
            full_edges(&mut scope, whole)?;
            if whole {
                bound_edges(&scope)?;
                let ids: FastSet<_> = scope.packages.iter().map(|package| &package.identity).collect();
                for edge in std::iter::once(&root).chain(scope.packages.iter().flat_map(|package| &package.deps)) {
                    if !ids.contains(edge) {
                        return Err(Error {
                            message: format!("tool `{}` names missing package `{edge}`", key.name),
                            span: node.span.range(),
                        });
                    }
                }
            }
            lock.tools.push(Tool {
                name: key.name.to_string(),
                requirement,
                root,
                packages: scope.packages,
            });
        }
    }
    if let Some(bindings) = reader.table(root, "bindings")? {
        for (key, node) in document.entries(bindings) {
            let table = reader.of(node)?;
            let mut members = Vec::new();
            for (member, _) in document.entries(table) {
                let deps = reader.strings(table, &member.name)?.unwrap_or_default();
                members.push((member.name.to_string(), deps));
            }
            lock.bindings.push((key.name.to_string(), members));
        }
    }
    if let Some(binds) = reader.table(root, "binds")? {
        for (key, node) in document.entries(binds) {
            let table = reader.of(node)?;
            let mut members = Vec::new();
            for (member, _) in document.entries(table) {
                let binds = reader.binds(table, &member.name)?;
                // The writer names no member without an entry.
                if !binds.is_empty() {
                    members.push((member.name.to_string(), binds));
                }
            }
            lock.binds.push((key.name.to_string(), members));
        }
    }
    full_edges(&mut lock, whole)?;
    if whole {
        bound_edges(&lock)?;
    }
    Ok(lock)
}

/// Checks that the record of each entry of `binds` is one that its record binds, or for a member a record of the lock:
/// the file leaves out of the `deps` of a member each binding that a requirement decides. Checks that each requirement
/// reads.
fn bound_edges(lock: &Lock) -> Result<(), Error> {
    let records = || lock.records();
    let members = (lock.members.iter().map(|member| (member.name.as_str(), &member.binds)))
        .chain(
            lock.binds
                .iter()
                .flat_map(|(_, members)| members.iter().map(|(name, binds)| (name.as_str(), binds))),
        )
        .map(|(name, binds)| (name, None::<&[String]>, &binds[..]));
    let owners = records()
        .map(|package| (package.identity.as_str(), Some(&package.deps[..]), &package.binds[..]))
        .chain(members);
    for (owner, deps, binds) in owners {
        for bind in binds {
            let read = bind.version == "*" || crate::format::semver::VersionReq::parse(&bind.version).is_ok();
            let bound = match deps {
                Some(deps) => deps.contains(&bind.record),
                None => records().any(|package| package.identity == bind.record),
            };
            if !read || !bound {
                return Err(Error {
                    message: format!(
                        "`{owner}` binds `{}` to `{}`, which is no record that it binds",
                        bind.version, bind.record
                    ),
                    span: 0..0,
                });
            }
        }
    }
    Ok(())
}

/// Gives each edge that names a package alone the one identity of that name in the lock. An
/// edge that names no one record is an error in a `whole` lock, and stays short in a side of a merge.
fn full_edges(lock: &mut Lock, whole: bool) -> Result<(), Error> {
    // The edges leave the lock while the map borrows its identities.
    let mut edges: Vec<Vec<String>> = deps(lock).map(std::mem::take).collect();
    let single = single(lock.records());
    for edge in edges.iter_mut().flatten().filter(|edge| !edge.contains(' ')) {
        match single.get(edge.as_str()) {
            Some(&Some(identity)) => identity.clone_into(edge),
            _ if !whole => {}
            _ => {
                return Err(Error {
                    message: format!("the edge `{edge}` names no one record of the lock"),
                    span: 0..0,
                });
            }
        }
    }
    for (deps, edges) in deps(lock).zip(edges) {
        *deps = edges;
    }
    Ok(())
}

/// The edges of each member, of each record, and of each binding of `lock`.
fn deps(lock: &mut Lock) -> impl Iterator<Item = &mut Vec<String>> {
    let records = (lock.packages.iter_mut()).chain(lock.solutions.iter_mut().flat_map(|(_, records)| records));
    let bindings = (lock.bindings.iter_mut()).flat_map(|(_, members)| members.iter_mut().map(|(_, deps)| deps));
    (lock.members.iter_mut().map(|member| &mut member.deps))
        .chain(records.map(|package| &mut package.deps))
        .chain(bindings)
}

/// Whether `text` is a date with no time: `2026-10-15`.
pub(crate) fn is_date(text: &str) -> bool {
    matches!(
        toml::Datetime::parse(text),
        Some(toml::Datetime {
            date: Some(_),
            time: None,
            ..
        })
    )
}

/// Whether `text` is the commit of a git object: 40 lowercase hexadecimal digits.
pub(crate) fn is_commit(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The revision of a `version` value of [`FORMAT`]: `"1.0"`.
fn revision(node: &Node<'_>) -> Result<u32, Error> {
    let error = |message: String| Error {
        message,
        span: node.span.range(),
    };
    let Value::String(text) = &node.value else {
        return Err(error("`version` takes a string".to_owned()));
    };
    let parsed =
        (text.split_once('.')).and_then(|(format, revision)| Some((format.parse().ok()?, revision.parse().ok()?)));
    match parsed {
        Some((FORMAT, revision)) => Ok(revision),
        Some((format, _)) => Err(error(format!(
            "the lock format {format} is not the format {FORMAT} of this subrosa"
        ))),
        None => Err(error(format!("`version` takes `{FORMAT}.<revision>`, not `{text}`"))),
    }
}

/// Typed reads of one side, with errors that name the key.
struct Reader<'d, 'a> {
    document: &'d Document<'a>,
    text: &'d str,
    /// Whether the file has a later revision, whose new keys this reader skips.
    lenient: bool,
}

impl<'d, 'a> Reader<'d, 'a> {
    /// An error for each key of `table` outside `keys`, unless the file has a later revision.
    fn known(&self, table: &Table<'a>, keys: &[&str]) -> Result<(), Error> {
        match self
            .document
            .entries(table)
            .find(|(key, _)| !keys.contains(&&*key.name))
        {
            Some((key, _)) if !self.lenient => Err(Error {
                message: format!("unknown key `{}`", key.name),
                span: key.span.range(),
            }),
            _ => Ok(()),
        }
    }

    /// The toolchain record of the table `node`, which errors name `name`.
    fn toolchain(&self, node: &'d Node<'a>, name: &str) -> Result<Toolchain, Error> {
        let table = self.of(node)?;
        self.known(table, &["channel", "release", "date", "commit", "manifest"])?;
        let shaped = |what: &str| Error {
            message: format!("`{name}` has no valid `{what}`"),
            span: node.span.range(),
        };
        let field = |key: &str| self.string(table, key)?.ok_or_else(|| shaped(key));
        let date = field("date")?;
        if !is_date(&date) {
            return Err(shaped("date"));
        }
        let commit = field("commit")?;
        if !is_commit(&commit) {
            return Err(shaped("commit"));
        }
        Ok(Toolchain {
            channel: field("channel")?,
            release: Version::parse(&field("release")?).map_err(|_| shaped("release"))?,
            date,
            commit,
            manifest: field("manifest")?.parse().map_err(|_| shaped("manifest"))?,
        })
    }

    fn table(&self, table: &Table<'a>, key: &str) -> Result<Option<&'d Table<'a>>, Error> {
        Ok(self.document.table(table, key)?)
    }

    /// Each record of `[package]` or `[solution.msrv]`, the tables of `table` by identity.
    fn records(&self, table: &Table<'a>) -> Result<Vec<Package>, Error> {
        let mut records = Vec::new();
        for (key, node) in self.document.entries(table) {
            let table = self.of(node)?;
            self.known(
                table,
                &[
                    "version",
                    "revision",
                    "dir",
                    "pinned",
                    "sha256",
                    "publisher",
                    "targets",
                    "requires",
                    "deps",
                    "binds",
                ],
            )?;
            let shaped = |what: &str| Error {
                message: format!("`{}` has no valid {what}", key.name),
                span: node.span.range(),
            };
            let version = self.string(table, "version")?.ok_or_else(|| shaped("`version`"))?;
            let checksum = self.string(table, "sha256")?;
            let revision = self.string(table, "revision")?;
            if match revision.as_deref() {
                Some(revision) => crate::vcs::Revision::parse(revision).is_none(),
                None => key
                    .name
                    .split_once(" (")
                    .is_some_and(|(_, source)| source.starts_with("git ")),
            } {
                return Err(shaped("`revision`"));
            }
            records.push(Package {
                identity: key.name.to_string(),
                version: Version::parse(&version).map_err(|_| shaped("`version`"))?,
                revision,
                dir: self.string(table, "dir")?,
                pinned: match self.document.get(table, "pinned").map(|node| &node.value) {
                    None => false,
                    Some(Value::Boolean(true)) => true,
                    Some(_) => return Err(shaped("`pinned`")),
                },
                checksum: checksum
                    .map(|hex| format!("sha256:{hex}").parse().map_err(|_| shaped("`sha256`")))
                    .transpose()?,
                publisher: self.string(table, "publisher")?,
                targets: self.strings(table, "targets")?.unwrap_or_default(),
                requires: self.tables(table, "requires")?,
                deps: self.strings(table, "deps")?.unwrap_or_default(),
                binds: self.binds(table, "binds")?,
            });
        }
        Ok(records)
    }

    /// The entries of the array of inline tables `binds` at `key`, each with its `version` and its `record`.
    fn binds(&self, table: &Table<'a>, key: &str) -> Result<Vec<Bind>, Error> {
        let Some(array) = self.document.array(table, key)? else {
            return Ok(Vec::new());
        };
        let mut binds = Vec::new();
        for item in self.document.items(array) {
            let entry = self.of(item)?;
            self.known(entry, &["version", "record"])?;
            let shaped = || Error {
                message: format!("each entry of `{key}` takes a `version` and a `record`"),
                span: item.span.range(),
            };
            let (Some(version), Some(record)) = (self.string(entry, "version")?, self.string(entry, "record")?) else {
                return Err(shaped());
            };
            binds.push(Bind { version, record });
        }
        Ok(binds)
    }

    fn of(&self, node: &'d Node<'a>) -> Result<&'d Table<'a>, Error> {
        match &node.value {
            Value::Table(table) => Ok(table),
            _ => Err(Error {
                message: "expected a table".to_owned(),
                span: node.span.range(),
            }),
        }
    }

    fn string(&self, table: &Table<'a>, key: &str) -> Result<Option<String>, Error> {
        Ok(self.document.string(table, key)?.map(str::to_owned))
    }

    fn strings(&self, table: &Table<'a>, key: &str) -> Result<Option<Vec<String>>, Error> {
        let Some(array) = self.document.array(table, key)? else {
            return Ok(None);
        };
        (self.document.items(array))
            .map(|item| match &item.value {
                Value::String(text) => Ok(text.to_string()),
                _ => Err(Error {
                    message: format!("`{key}` takes strings"),
                    span: item.span.range(),
                }),
            })
            .collect::<Result<_, _>>()
            .map(Some)
    }

    /// The text of each inline table of the array at `key`.
    fn tables(&self, table: &Table<'a>, key: &str) -> Result<Vec<String>, Error> {
        let Some(array) = self.document.array(table, key)? else {
            return Ok(Vec::new());
        };
        self.document.items(array).map(|item| self.inline(item)).collect()
    }

    /// The text of the inline table `node`, as written. A table with a header has its values outside that text.
    fn inline(&self, node: &Node<'a>) -> Result<String, Error> {
        match &node.value {
            Value::Table(table) if table.kind == TableKind::Inline => {
                Ok(self.text.get(node.span.range()).unwrap_or_default().to_owned())
            }
            _ => Err(Error {
                message: "expected an inline table".to_owned(),
                span: node.span.range(),
            }),
        }
    }
}

#[cfg(test)]
mod tests;
