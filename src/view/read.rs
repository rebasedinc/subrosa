//! The resolved view, read back from its text: what subrosa as `$CARGO` answers from. Each line is one object
//! whose first member is its `type`. A record or a member that this reader does not know is skipped, so an additive
//! revision of the schema reads.

use std::{
    borrow::Cow,
    fs::File,
    io::{self, BufRead as _, BufReader, Read as _},
    path::PathBuf,
    sync::Arc,
};

use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    format::json::{Event, Reader},
    project::{GitRef, Source},
    sys::rt::Mutex,
};

/// The records of a resolved view that the answers need.
#[derive(Clone, Debug, Default)]
pub(crate) struct View {
    /// The identity of the view: the digest of each line after its `view` record.
    pub(crate) identity: Option<B3>,
    /// The real path of the root.
    pub(crate) root: PathBuf,
    pub(crate) store: PathBuf,
    pub(crate) release: String,
    /// The view contains declarations only. It cannot supply a lock or a dependency graph.
    pub(crate) unresolved: bool,
    /// The root `[registries]`: each alternative registry and the URL of its index.
    pub(crate) registries: Vec<(String, String)>,
    /// The `members` of the root `Cargo.toml` of a workspace. Each member is its directory, and a
    /// pattern that a `!` entry needs is a glob.
    pub(crate) members_form: Vec<String>,
    /// The default package names. A missing field selects every member.
    pub(crate) default_members: Option<Vec<String>>,
    /// The `exclude` of the root `Cargo.toml`: each `!` entry, then each directory that a glob of `members` takes and
    /// that holds no member.
    pub(crate) exclude: Vec<String>,
    /// Each `!` entry below a member that `members` names by its directory, which Cargo cannot exclude.
    pub(crate) unexcluded: Vec<String>,
    /// The root `[workspace.metadata]`, as JSON.
    pub(crate) metadata: Option<String>,
    /// Each first-party package, then each path package of a solution.
    pub(crate) packages: Vec<Package>,
    /// The bindings of each member in the lock of its domain.
    pub(crate) members: Vec<Member>,
    /// Each record of the `default` solution of each domain.
    pub(crate) records: Vec<Record>,
}

impl View {
    /// The first-party package `name`.
    pub(crate) fn member(&self, name: &str) -> Option<&Package> {
        (self.packages.iter()).find(|package| package.member && package.name == name)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Package {
    pub(crate) name: String,
    /// Its directory with `/`: relative to the store for a tree, else to the root.
    pub(crate) dir: String,
    /// Whether it is the tree of a record of a registry, in the store.
    pub(crate) tree: bool,
    /// Its `[package.metadata]`, as JSON.
    pub(crate) metadata: Option<String>,
    /// Whether it is first-party: it has a domain.
    pub(crate) member: bool,
    /// The package belongs to an independent workspace.
    pub(crate) separate: bool,
    pub(crate) version: Option<String>,
    /// `None` means each registry.
    pub(crate) publish: Option<Vec<String>>,
    pub(crate) edition: String,
    pub(crate) rust_version: Option<String>,
    pub(crate) license: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) repository: Option<String>,
    pub(crate) homepage: Option<String>,
    pub(crate) documentation: Option<String>,
    pub(crate) keywords: Vec<String>,
    pub(crate) categories: Vec<String>,
    /// Its readme and its license file, relative to its directory.
    pub(crate) readme: Option<String>,
    pub(crate) license_file: Option<String>,
    pub(crate) links: Option<String>,
    pub(crate) default_run: Option<String>,
    pub(crate) crates: Vec<Crate>,
    pub(crate) deps: Vec<Dep>,
    /// Each feature with what it enables, in the order of the manifest.
    pub(crate) features: Vec<(String, Vec<String>)>,
    /// The name of each group of `[feature-groups]`.
    pub(crate) groups: Vec<String>,
    /// Each cfg of `[cfg]`, with its values.
    pub(crate) cfgs: Vec<(String, Vec<String>)>,
    /// Its own `[lints]` entries.
    pub(crate) lints: Vec<Lint>,
    /// Whether it takes no lint of the root: `[lints] workspace = false`.
    pub(crate) apart: bool,
    /// Each key of `[policy]` that it states.
    pub(crate) policy: Vec<&'static str>,
    /// Each `ui` crate that replaces a test of libtest.
    pub(crate) replaced: Vec<String>,
}

/// One entry of `[lints]`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lint {
    /// `clippy` or `rustdoc`, or `None` for rustc.
    pub(crate) tool: Option<String>,
    pub(crate) name: String,
    /// `allow`, `warn`, `deny`, or `forbid`.
    pub(crate) level: String,
    pub(crate) priority: i64,
}

impl Package {
    /// Whether its `publish` names `registry`.
    pub(crate) fn publishes(&self, registry: &str) -> bool {
        self.publish
            .as_ref()
            .is_none_or(|names| names.iter().any(|known| known == registry))
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Crate {
    pub(crate) name: String,
    /// `lib`, `bin`, `proc-macro`, `cdylib`, `staticlib`, `test`, `bench`, `example`, or `build`.
    pub(crate) kind: String,
    pub(crate) crate_types: crate::project::CrateTypes,
    /// Its root source file, relative to the directory of its package.
    pub(crate) path: String,
    pub(crate) edition: String,
    pub(crate) harness: bool,
    pub(crate) requires: Vec<String>,
    /// Whether `sr test` runs it, and the doctests of a library.
    pub(crate) test: bool,
    pub(crate) doctest: bool,
    /// Whether `sr doc` documents it.
    pub(crate) doc: bool,
    /// The `ui` crate that declares it, for a compile-fail or a pass case.
    pub(crate) set: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Dep {
    pub(crate) member_version: Option<String>,
    /// Its name in the manifest: the name of the package, or its rename.
    pub(crate) name: String,
    /// `normal`, `test`, or `build`.
    pub(crate) class: String,
    pub(crate) target: Target,
    pub(crate) features: Vec<String>,
    pub(crate) default_features: bool,
    pub(crate) optional: bool,
    /// Cargo sorts by the written key and reports the normalized condition.
    pub(crate) when: Option<Box<(String, String)>>,
    /// The built files of its package that it needs.
    pub(crate) artifact: Option<Files>,
    /// The crate whose `deps` declare it, or `None` for a table of the package.
    pub(crate) scope: Option<String>,
    pub(crate) public: bool,
    /// The cfgs that it passes to its package.
    pub(crate) cfg: Vec<String>,
}

/// The built files that a dependency needs, as its entry names them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Files {
    /// Each kind, with a crate or without: `bin:<name>` or `bin`.
    pub(crate) kinds: Vec<String>,
    /// `host`, `target`, or a target name. `None` for the target of the consumer.
    pub(crate) target: Option<String>,
    /// Whether the entry also links the library.
    pub(crate) lib: bool,
}

/// What a dependency names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// A crate of its own package.
    Crate,
    /// A member, by its package name.
    Member(String),
    /// A package outside the workspace: its name, its version requirement, and its source.
    External(String, Option<String>, Source),
}

#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub(crate) domain: String,
    /// Its identity in the lock.
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) source: Source,
    /// The SHA-256 of its archive, as `sha256:<hex>`.
    pub(crate) checksum: Option<String>,
    /// The revision of a git record.
    pub(crate) revision: Option<String>,
    /// The identity of each record that one of its edges binds.
    pub(crate) deps: Vec<String>,
    /// What each dependency of its package binds, in the order of the `deps` of the package.
    pub(crate) binds: Vec<Option<Bind>>,
}

/// What a dependency binds in the solution of a domain ([`crate::resolve::Solved::bind`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Bind {
    /// A record of the lock of the domain, by its identity.
    Record(String),
    /// The member that a root `[patch]` gives the package, by its name.
    Member(String),
}

/// The bindings of one member in the lock of its domain.
#[derive(Clone, Debug, Default)]
pub(crate) struct Member {
    pub(crate) name: String,
    pub(crate) domain: String,
    /// The identity of each record that a requirement binds.
    pub(crate) deps: Vec<String>,
    /// What each dependency of the member binds, in the order of the `deps` of its package.
    pub(crate) binds: Vec<Option<Bind>>,
}

/// Whether its `[package.metadata]` names it the package of cargo-fuzz: `cargo-fuzz = true`.
pub(crate) fn cargo_fuzz(metadata: Option<&str>) -> bool {
    let mut fuzz = false;
    let metadata = metadata.and_then(|metadata| crate::format::json::object(metadata.as_bytes()));
    if let Some(mut reader) = metadata {
        // A metadata table that does not read names no cargo-fuzz.
        object(&mut reader, |reader, key| {
            match key {
                "cargo-fuzz" => fuzz = boolean(reader)?,
                _ => reader.skip_value().ok()?,
            }
            Some(())
        })
        .unwrap_or_default();
    }
    fuzz
}

/// The view of `text`, or `None` when a line is no record of the resolved view.
pub(crate) fn read(text: &str) -> Option<View> {
    parse(text, true)
}

/// SR9001: the resolved view of the root does not read.
pub(crate) fn unread() -> Vec<Diagnostic> {
    vec![Diagnostic::error(
        "SR9001",
        "internal error: the resolved view does not read",
    )]
}

/// The view of `text` with each package by its name, its directory, and its kind alone, and with no record of a lock.
/// subrosa as `$CARGO` needs no more for each question but `metadata`. It allocates no dependency, crate, or feature.
pub(crate) fn places(text: &str) -> Option<View> {
    parse(text, false)
}

/// Read only the header and toolchain records. Package records do not affect the toolchain release.
pub(super) fn toolchain(file: File) -> io::Result<Option<View>> {
    let mut reader = BufReader::new(file);
    let mut text = String::new();
    let limit = crate::format::MAX_BYTES;
    for kind in ["view", "toolchain"] {
        let start = text.len();
        let size = reader.by_ref().take(limit as u64 + 1).read_line(&mut text)?;
        let line = text.as_bytes()[start..].trim_ascii_end();
        if size == 0
            || (size > limit && !text.ends_with('\n'))
            || crate::format::json::record_type(line).as_deref() != Some(kind)
        {
            return Ok(None);
        }
    }
    Ok(places(&text).filter(|view| !view.release.is_empty()))
}

/// The view of `text`, read once while it is the last view that this process read. So each answer of one
/// view shares one read. The `view` record names the text, because its identity is the digest of each line after it.
pub(crate) fn shared(text: &str) -> Option<Arc<View>> {
    static LAST: Mutex<Option<(String, Arc<View>)>> = Mutex::new(None);
    let record = text.lines().next()?;
    let mut last = LAST.lock();
    if let Some((_, view)) = last.as_ref().filter(|(known, _)| known == record) {
        return Some(Arc::clone(view));
    }
    let view = Arc::new(read(text)?);
    *last = Some((record.to_owned(), Arc::clone(&view)));
    Some(view)
}

/// The view of `text`, with each field of each record when `deep` holds, else its places alone ([`places`]).
fn parse(text: &str, deep: bool) -> Option<View> {
    let mut view = View::default();
    for line in text.lines() {
        let mut reader = Reader::new(line.as_bytes()).ok()?;
        if reader.next_event().ok()?? != Event::ObjectStart || reader.next_key()?.as_deref() != Some("type") {
            return None;
        }
        match &*reader.next_string::<Cow<'_, str>>()? {
            "member" | "record" if !deep => {}
            "view" => object(&mut reader, |reader, key| {
                match key {
                    "identity" => view.identity = reader.next_string::<Cow<'_, str>>()?.parse().ok(),
                    "root" => view.root = PathBuf::from(reader.next_string::<String>()?),
                    "store" => view.store = reader.next_nullable::<String>()?.map(PathBuf::from).unwrap_or_default(),
                    "missing" => {
                        view.unresolved = reader
                            .next_strings::<Cow<'_, str>>()?
                            .iter()
                            .any(|name| name == "resolution");
                    }
                    _ => reader.skip_value().ok()?,
                }
                Some(())
            })?,
            "toolchain" => object(&mut reader, |reader, key| {
                match key {
                    "release" => view.release = reader.next_string()?,
                    _ => reader.skip_value().ok()?,
                }
                Some(())
            })?,
            "workspace" => object(&mut reader, |reader, key| {
                match key {
                    "members" => view.members_form = reader.next_strings()?,
                    "default_members" => view.default_members = Some(reader.next_strings()?),
                    "exclude" => view.exclude = reader.next_strings()?,
                    "unexcluded" => view.unexcluded = reader.next_strings()?,
                    "metadata" => view.metadata = Some(raw(reader, line)?),
                    _ => reader.skip_value().ok()?,
                }
                Some(())
            })?,
            "registry" => {
                let (mut name, mut index) = (String::new(), String::new());
                object(&mut reader, |reader, key| {
                    match key {
                        "name" => name = reader.next_string()?,
                        "index" => index = reader.next_string()?,
                        _ => reader.skip_value().ok()?,
                    }
                    Some(())
                })?;
                view.registries.push((name, index));
            }
            "package" => view.packages.push(package(&mut reader, line, deep)?),
            "member" => {
                let mut member = Member::default();
                object(&mut reader, |reader, key| {
                    match key {
                        "name" => member.name = reader.next_string()?,
                        "domain" => member.domain = reader.next_string()?,
                        "deps" => member.deps = reader.next_strings()?,
                        "binds" => member.binds = binds(reader)?,
                        _ => reader.skip_value().ok()?,
                    }
                    Some(())
                })?;
                view.members.push(member);
            }
            "record" => view.records.push(record(&mut reader)?),
            _ => object(&mut reader, |reader, _| reader.skip_value().ok())?,
        }
    }
    Some(view)
}

/// The JSON value that comes next in the record `line`, as its text stands there: a table of `metadata`, which subrosa
/// reads none of.
fn raw(reader: &mut Reader<'_>, line: &str) -> Option<String> {
    let start = reader.offset();
    reader.skip_value().ok()?;
    let text = line.get(start..reader.offset())?.trim_start();
    Some(text.strip_prefix(':').unwrap_or(text).trim().to_owned())
}

/// The rest of a package record: each field with `deep`, else its name, its directory, and its kind.
fn package(reader: &mut Reader<'_>, line: &str, deep: bool) -> Option<Package> {
    let mut package = Package::default();
    object(reader, |reader, key| {
        match key {
            key if !deep && !matches!(key, "name" | "dir" | "domain" | "separate" | "tree") => {
                reader.skip_value().ok()?
            }
            "name" => package.name = reader.next_string()?,
            "dir" => package.dir = reader.next_string()?,
            "domain" => package.member = reader.next_nullable::<Cow<'_, str>>()?.is_some(),
            "separate" => package.separate = boolean(reader)?,
            "version" => package.version = reader.next_nullable()?,
            "publish" => package.publish = reader.next_nullable_strings()?,
            "edition" => package.edition = reader.next_string()?,
            "rust-version" => package.rust_version = reader.next_nullable()?,
            "license" => package.license = reader.next_nullable()?,
            "description" => package.description = reader.next_nullable()?,
            "repository" => package.repository = reader.next_nullable()?,
            "homepage" => package.homepage = reader.next_nullable()?,
            "documentation" => package.documentation = reader.next_nullable()?,
            "keywords" => package.keywords = reader.next_strings()?,
            "categories" => package.categories = reader.next_strings()?,
            "readme" => package.readme = reader.next_nullable()?,
            "license-file" => package.license_file = reader.next_nullable()?,
            "links" => package.links = reader.next_nullable()?,
            "default-run" => package.default_run = reader.next_nullable()?,
            "tree" => package.tree = reader.next_event().ok()?? == Event::Bool(true),
            "metadata" => package.metadata = Some(raw(reader, line)?),
            "crates" => package.crates = objects(reader, krate)?,
            "deps" => package.deps = objects(reader, dep)?,
            "features" => {
                package.features = objects(reader, |reader| {
                    let (mut name, mut enables) = (String::new(), Vec::new());
                    object(reader, |reader, key| {
                        match key {
                            "name" => name = reader.next_string()?,
                            "enables" => enables = reader.next_strings()?,
                            _ => reader.skip_value().ok()?,
                        }
                        Some(())
                    })?;
                    Some((name, enables))
                })?;
            }
            "feature-groups" => {
                package.groups = objects(reader, |reader| {
                    let mut name = String::new();
                    object(reader, |reader, key| {
                        match key {
                            "name" => name = reader.next_string()?,
                            _ => reader.skip_value().ok()?,
                        }
                        Some(())
                    })?;
                    Some(name)
                })?;
            }
            "cfgs" => {
                package.cfgs = objects(reader, |reader| {
                    let (mut name, mut values) = (String::new(), Vec::new());
                    object(reader, |reader, key| {
                        match key {
                            "name" => name = reader.next_string()?,
                            "values" => values = reader.next_strings()?,
                            _ => reader.skip_value().ok()?,
                        }
                        Some(())
                    })?;
                    Some((name, values))
                })?;
            }
            "lints" => package.lints = objects(reader, lint)?,
            "workspace-lints" => package.apart = !boolean(reader)?,
            // `null`, a mode, or a list of feature names.
            "feature-policy" | "test-feature-policy" => {
                let stated = match reader.next_event().ok()?? {
                    Event::Null => false,
                    Event::Str(_) => true,
                    Event::ArrayStart => {
                        reader.array(|_, name| matches!(name, Event::Str(_)).then_some(()))?;
                        true
                    }
                    _ => return None,
                };
                if stated {
                    let test = key == "test-feature-policy";
                    package.policy.push(if test { "test-features" } else { "features" });
                }
            }
            "replaced" => package.replaced = reader.next_strings()?,
            _ => reader.skip_value().ok()?,
        }
        Some(())
    })?;
    Some(package)
}

/// The rest of a lint, after its `{`.
fn lint(reader: &mut Reader<'_>) -> Option<Lint> {
    let mut lint = Lint::default();
    object(reader, |reader, key| {
        match key {
            "tool" => lint.tool = reader.next_nullable()?,
            "name" => lint.name = reader.next_string()?,
            "level" => lint.level = reader.next_string()?,
            "priority" => match reader.next_event().ok()?? {
                Event::Number(number) => lint.priority = number.lexeme().parse().ok()?,
                _ => return None,
            },
            _ => reader.skip_value().ok()?,
        }
        Some(())
    })?;
    Some(lint)
}

/// The rest of a crate, after its `{`.
fn krate(reader: &mut Reader<'_>) -> Option<Crate> {
    let mut krate = Crate::default();
    object(reader, |reader, key| {
        match key {
            "name" => krate.name = reader.next_string()?,
            "kind" => krate.kind = reader.next_string()?,
            "crate-types" => {
                for word in reader.next_strings::<Cow<'_, str>>()? {
                    krate.crate_types.0.push(
                        crate::project::CrateTypes::NAMES
                            .into_iter()
                            .find(|known| *known == word)?,
                    );
                }
            }
            "path" => krate.path = reader.next_string()?,
            "edition" => krate.edition = reader.next_string()?,
            "harness" => krate.harness = boolean(reader)?,
            "requires" => krate.requires = reader.next_strings()?,
            "test" => krate.test = boolean(reader)?,
            "doctest" => krate.doctest = boolean(reader)?,
            "doc" => krate.doc = boolean(reader)?,
            "set" => krate.set = reader.next_nullable()?,
            _ => reader.skip_value().ok()?,
        }
        Some(())
    })?;
    Some(krate)
}

impl Dep {
    pub(crate) fn target_key(&self) -> Option<&str> {
        self.when.as_ref().map(|target| target.0.as_str())
    }
    pub(crate) fn condition(&self) -> Option<&str> {
        self.when.as_ref().map(|target| target.1.as_str())
    }
}

/// The rest of a dependency, after its `{`.
fn dep(reader: &mut Reader<'_>) -> Option<Dep> {
    let mut dep = Dep {
        member_version: None,
        name: String::new(),
        class: String::new(),
        target: Target::Crate,
        features: Vec::new(),
        default_features: true,
        optional: false,
        when: None,
        artifact: None,
        scope: None,
        public: false,
        cfg: Vec::new(),
    };
    object(reader, |reader, key| {
        match key {
            "name" => dep.name = reader.next_string()?,
            "class" => dep.class = reader.next_string()?,
            "member-version" => dep.member_version = Some(reader.next_string()?),
            "target" => dep.target = target(reader)?,
            "artifact" => dep.artifact = Some(files(reader)?),
            "features" => dep.features = reader.next_strings()?,
            "default-features" => dep.default_features = boolean(reader)?,
            "optional" => dep.optional = boolean(reader)?,
            "when" => {
                if let Some(key) = reader.next_nullable::<String>()? {
                    let condition = crate::format::cfg::Condition::parse(&key).ok()?;
                    dep.when = Some(Box::new((key, condition.to_string())));
                }
            }
            "crate" => dep.scope = reader.next_nullable()?,
            "public" => dep.public = boolean(reader)?,
            "cfg" => dep.cfg = reader.next_strings()?,
            _ => reader.skip_value().ok()?,
        }
        Some(())
    })?;
    Some(dep)
}

/// The built files that a dependency needs.
fn files(reader: &mut Reader<'_>) -> Option<Files> {
    if reader.next_event().ok()?? != Event::ObjectStart {
        return None;
    }
    let mut files = Files::default();
    object(reader, |reader, key| {
        match key {
            "kinds" => files.kinds = reader.next_strings()?,
            "target" => files.target = reader.next_nullable()?,
            "lib" => files.lib = boolean(reader)?,
            _ => reader.skip_value().ok()?,
        }
        Some(())
    })?;
    Some(files)
}

/// The target of a dependency: an object with one member, `crate`, `member`, or `external`.
fn target(reader: &mut Reader<'_>) -> Option<Target> {
    if reader.next_event().ok()?? != Event::ObjectStart {
        return None;
    }
    let mut target = None;
    object(reader, |reader, key| {
        match key {
            "member" => target = Some(Target::Member(reader.next_string()?)),
            "external" => {
                if reader.next_event().ok()?? != Event::ObjectStart {
                    return None;
                }
                let (mut name, mut version, mut source) = (String::new(), None, None);
                object(reader, |reader, key| {
                    match key {
                        "name" => name = reader.next_string()?,
                        "version" => version = reader.next_nullable()?,
                        "source" => source = Some(self::source(reader)?),
                        _ => reader.skip_value().ok()?,
                    }
                    Some(())
                })?;
                target = Some(Target::External(name, version, source?));
            }
            _ => {
                reader.skip_value().ok()?;
                target = Some(Target::Crate);
            }
        }
        Some(())
    })?;
    target
}

/// A source: an object with `registry`, `path`, or `git` and its reference.
fn source(reader: &mut Reader<'_>) -> Option<Source> {
    if reader.next_event().ok()?? != Event::ObjectStart {
        return None;
    }
    let (mut source, mut reference) = (None, None);
    object(reader, |reader, key| {
        match key {
            "registry" => source = Some(Source::Registry(reader.next_string()?)),
            "path" => source = Some(Source::Path(reader.next_string()?)),
            "git" => {
                source = Some(Source::Git {
                    url: reader.next_string()?,
                    reference: GitRef::Rev(String::new()),
                })
            }
            "rev" => reference = Some(GitRef::Rev(reader.next_string()?)),
            "tag" => reference = Some(GitRef::Tag(reader.next_string()?)),
            "branch" => reference = Some(GitRef::Branch(reader.next_string()?)),
            _ => reader.skip_value().ok()?,
        }
        Some(())
    })?;
    match (source?, reference) {
        (Source::Git { url, .. }, Some(reference)) => Some(Source::Git { url, reference }),
        (source, _) => Some(source),
    }
}

/// The rest of a record of a solution.
fn record(reader: &mut Reader<'_>) -> Option<Record> {
    let (mut domain, mut id, mut name, mut version) = (String::new(), String::new(), String::new(), String::new());
    let (mut source, mut checksum, mut revision, mut deps, mut bound) = (None, None, None, Vec::new(), Vec::new());
    object(reader, |reader, key| {
        match key {
            "domain" => domain = reader.next_string()?,
            "id" => id = reader.next_string()?,
            "name" => name = reader.next_string()?,
            "version" => version = reader.next_string()?,
            "source" => source = Some(self::source(reader)?),
            "checksum" => checksum = reader.next_nullable()?,
            "revision" => revision = Some(reader.next_string()?),
            "deps" => deps = reader.next_strings()?,
            "binds" => bound = binds(reader)?,
            _ => reader.skip_value().ok()?,
        }
        Some(())
    })?;
    Some(Record {
        domain,
        id,
        name,
        version,
        source: source?,
        checksum,
        revision,
        deps,
        binds: bound,
    })
}

/// The `binds` of a member or a record: for each dependency of its package, `null`, or the record or the member that it
/// binds.
fn binds(reader: &mut Reader<'_>) -> Option<Vec<Option<Bind>>> {
    if reader.next_event().ok()?? != Event::ArrayStart {
        return None;
    }
    let mut binds = Vec::new();
    loop {
        match reader.next_event().ok()?? {
            Event::Null => binds.push(None),
            Event::ObjectStart => {
                let mut bind = None;
                object(reader, |reader, key| {
                    match key {
                        "record" => bind = Some(Bind::Record(reader.next_string()?)),
                        "member" => bind = Some(Bind::Member(reader.next_string()?)),
                        _ => reader.skip_value().ok()?,
                    }
                    Some(())
                })?;
                binds.push(bind);
            }
            Event::ArrayEnd => return Some(binds),
            _ => return None,
        }
    }
}

/// Reads each member of an object up to its end through `member`, which reads the value of the key.
fn object(reader: &mut Reader<'_>, mut member: impl FnMut(&mut Reader<'_>, &str) -> Option<()>) -> Option<()> {
    while let Some(key) = reader.next_key()? {
        member(reader, &key)?;
    }
    Some(())
}

/// An array of objects, each read by `item` after its `{`.
fn objects<T>(reader: &mut Reader<'_>, mut item: impl FnMut(&mut Reader<'_>) -> Option<T>) -> Option<Vec<T>> {
    if reader.next_event().ok()?? != Event::ArrayStart {
        return None;
    }
    let mut items = Vec::new();
    loop {
        match reader.next_event().ok()?? {
            Event::ObjectStart => items.push(item(reader)?),
            Event::ArrayEnd => return Some(items),
            _ => return None,
        }
    }
}

/// A boolean.
fn boolean(reader: &mut Reader<'_>) -> Option<bool> {
    match reader.next_event().ok()?? {
        Event::Bool(value) => Some(value),
        _ => None,
    }
}
