//! Cargo manifests. One reader serves dependency packages and `sr import`, so a key of `Cargo.toml`
//! means the same thing in each. Cargo semantics live here and in the import only.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{
    Artifacts, Cfg, Crate, CrateKind, Dep, DepClass, DepSpec, Edition, Feature, GitRef, Package, PatchFrom,
    Requirement, Source, Target,
    discover::{BUILD_SCRIPT, Conventions, display, layout, parse, text},
    manifest::{between, rooted, texts},
    read::{Reader, feature_name, json},
};
use crate::{
    diagnostic::Diagnostic,
    engine::{Cx, Failure, Query, inputs::DirEntries, resource},
    format::{
        cfg::{self, Class, Condition},
        index,
        semver::{Version, VersionReq},
        toml::{self, Node, Table, Value},
    },
    model::{
        Sym,
        hash::{FastMap, FastSet},
    },
    source::{CRATES_IO, CRATES_IO_SPARSE, Location},
    sys::fs::EntryKind,
};

/// A value that a member writes, or inherits from its workspace (`x.workspace = true`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Field<T> {
    Own(T),
    #[default]
    Inherited,
}

/// `publish`: `false`, `true`, or the registries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Publish {
    On,
    To(Vec<String>),
}

impl Publish {
    /// The registry restriction in the resolved package. An unrestricted package has no list.
    pub(super) fn registries(self) -> Option<Vec<String>> {
        match self {
            Self::On => None,
            Self::To(names) => Some(names),
        }
    }
}

/// The string fields of `[package]` that subrosa keeps, in the order it writes them.
pub(super) const FIELDS: [&str; 8] = [
    "version",
    "edition",
    "rust-version",
    "license",
    "description",
    "repository",
    "homepage",
    "documentation",
];

/// The fields of `[package]` that hold an array of strings, in the order that subrosa writes them.
pub(super) const LISTS: [&str; 4] = ["keywords", "categories", "include", "exclude"];

/// `[package]` as written.
#[derive(Debug, Default)]
pub(super) struct CargoPackage {
    pub(super) name: String,
    /// The value of each of [`FIELDS`] that the manifest writes.
    pub(super) fields: Vec<(&'static str, Field<String>)>,
    pub(super) publish: Option<Field<Publish>>,
    pub(super) links: Option<String>,
    /// `default-run`: the binary that `cargo run` runs when the request names none.
    pub(super) default_run: Option<String>,
    /// `build`: a path, or `None` for `false`. Without the key, discovery finds `build.rs`.
    pub(super) build: Option<Option<String>>,
    /// `autolib`, `autobins`, `autotests`, `autobenches`, and `autoexamples`, when written.
    pub(super) auto: [Option<bool>; 5],
    /// `readme`: a path, `README.md` for `true`, or `None` for `false`.
    pub(super) readme: Option<Field<Option<String>>>,
    /// The value of each of [`LISTS`] that the manifest writes.
    pub(super) lists: Vec<(&'static str, Field<Vec<String>>)>,
    /// `license-file`: a path from the package directory.
    pub(super) license_file: Option<Field<String>>,
    /// `[package.metadata]` as JSON.
    pub(super) metadata: Option<String>,
}

/// SR1017: `file` inherits `name` without a workspace.
fn inheritance(file: &str, name: &str) -> Failure {
    vec![Diagnostic::error(
        "SR1017",
        format!("`{file}` inherits `{name}`, but it has no workspace"),
    )]
}

/// Miri supplies its own compiler facts. Keep its condition for dependency selection and export.
pub(super) fn dependency_default(name: &str, value: Option<&str>) -> Option<bool> {
    if name == "miri" && value.is_none() {
        return None;
    }
    cfg::build_default(name, value)
}

impl CargoPackage {
    /// The value of the field `name`, when written.
    pub(super) fn field(&self, name: &str) -> Option<&Field<String>> {
        self.fields
            .iter()
            .find(|(field, _)| *field == name)
            .map(|(_, value)| value)
    }

    /// The value of `name`, after workspace inheritance.
    ///
    /// # Errors
    ///
    /// The name of a field inherited without a workspace.
    pub(super) fn inherited<'n>(
        &self,
        name: &'n str,
        workspace: Option<&CargoWorkspace>,
    ) -> Result<Option<String>, &'n str> {
        match (self.field(name), workspace) {
            (Some(Field::Own(value)), _) => Ok(Some(value.clone())),
            (Some(Field::Inherited), Some(workspace)) => Ok(workspace
                .fields
                .iter()
                .find(|(field, _)| *field == name)
                .map(|(_, value)| value.clone())),
            (Some(Field::Inherited), None) => Err(name),
            (None, _) => Ok(None),
        }
    }

    /// The package version after inheritance, or the default 0.0.0 of Cargo.
    ///
    /// # Errors
    ///
    /// SR1017 for inheritance without a workspace. SR1003 for a version that does not parse.
    pub(super) fn version(&self, workspace: Option<&CargoWorkspace>, file: &str) -> Result<Version, Failure> {
        let text = self
            .inherited("version", workspace)
            .map_err(|name| inheritance(file, name))?;
        let text = text.unwrap_or_else(|| "0.0.0".to_owned());
        Version::parse(&text).map_err(|error| vec![Diagnostic::error("SR1003", format!("`{file}`: `{text}`: {error}"))])
    }

    /// The value of the list `name`, when written.
    pub(super) fn list(&self, name: &str) -> Option<&Field<Vec<String>>> {
        (self.lists.iter())
            .find(|(list, _)| *list == name)
            .map(|(_, value)| value)
    }

    /// Whether `cargo fuzz init` wrote the package: its `[package.metadata]` holds `cargo-fuzz = true`, as cargo-fuzz
    /// finds its package. Each `[[bin]]` of it is a `fuzz` crate.
    pub(super) fn fuzz(&self) -> bool {
        let reader = (self.metadata.as_deref()).and_then(|metadata| super::read::json_at(metadata, &["cargo-fuzz"]));
        reader.is_some_and(|mut reader| {
            reader.next_event().ok().flatten() == Some(crate::format::json::Event::Bool(true))
        })
    }
}

/// One explicit target: `[lib]`, `[[bin]]`, `[[test]]`, `[[bench]]`, or `[[example]]`.
#[derive(Clone, Debug)]
pub(super) struct CargoTarget {
    /// `Lib`, `ProcMacro`, `Bin`, `Test`, `Bench`, or `Example`.
    pub(super) kind: CrateKind,
    pub(super) name: Option<String>,
    pub(super) path: Option<String>,
    /// The Rust output types of the target.
    pub(super) crate_types: super::CrateTypes,
    pub(super) harness: Option<bool>,
    /// `test`, `doctest`, and `doc`, when written.
    pub(super) test: Option<bool>,
    pub(super) doctest: Option<bool>,
    pub(super) doc: Option<bool>,
    pub(super) edition: Option<String>,
    pub(super) required: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CargoDep {
    /// The name the code uses: the key.
    pub(super) name: String,
    pub(super) class: Option<DepClass>,
    /// The `[target.<platform>]` that holds it, as written and parsed.
    pub(super) platform: Option<(String, Condition)>,
    pub(super) version: Option<String>,
    pub(super) registry: Option<String>,
    /// `registry-index`: the URL of the index of its registry, as Cargo writes `registry` in a published manifest.
    pub(super) registry_index: Option<String>,
    /// `artifact`: the kinds of an artifact dependency (RFC 3028).
    pub(super) artifact: Option<Vec<String>>,
    /// `target`: the target of its artifacts.
    pub(super) artifact_target: Option<String>,
    /// `lib`: whether the artifact dependency also links the library.
    pub(super) lib: Option<bool>,
    /// `git`, and its one reference when written.
    pub(super) git: Option<(String, Option<GitRef>)>,
    pub(super) path: Option<String>,
    pub(super) package: Option<String>,
    pub(super) features: Vec<String>,
    pub(super) default_features: Option<bool>,
    pub(super) optional: bool,
    pub(super) public: bool,
    /// `workspace = true`: the requirement comes from `[workspace.dependencies]`.
    pub(super) workspace: bool,
}

impl CargoDep {
    fn patched_by(&self, source: &str) -> bool {
        let selector = PatchFrom::named(source);
        match (&self.git, &self.registry) {
            (Some((url, _)), _) => selector.matches_git(url),
            (None, Some(name)) => selector == PatchFrom::Registry(name),
            (None, None) => selector.is_crates_io(),
        }
    }

    /// Keeps the written member requirement when the native Cargo export would change it.
    pub(super) fn member_version<'a>(&'a self, shared: Option<&'a Self>, version: &Version) -> Option<&'a str> {
        let written = shared.unwrap_or(self).version.as_deref().unwrap_or("*");
        let default = if self.class == Some(DepClass::Test) {
            "*".to_owned()
        } else {
            version.to_string()
        };
        (VersionReq::parse(written).ok() != VersionReq::parse(&default).ok()).then_some(written)
    }

    /// The features that the dependency enables, each once: those of its shared entry, then its own.
    pub(super) fn enabled_features<'d>(&'d self, shared: Option<&'d Self>) -> Vec<&'d str> {
        let mut features: Vec<&str> = Vec::new();
        for feature in (shared.iter().flat_map(|shared| &shared.features)).chain(&self.features) {
            if !features.contains(&feature.as_str()) {
                features.push(feature);
            }
        }
        features
    }

    /// Whether the dependency keeps its default features: its own key, else that of its shared entry. Cargo ignores
    /// `default-features = false` in a package of an edition before 2024 ([`Self::ignored_defaults`]).
    pub(super) fn keeps_defaults(&self, shared: Option<&Self>, edition: Edition) -> bool {
        if self.ignored_defaults(shared, edition) {
            return true;
        }
        (self.default_features)
            .or_else(|| shared.and_then(|shared| shared.default_features))
            .unwrap_or(true)
    }

    /// Whether Cargo ignores this use's `default-features = false` (Cargo 1.99: `uses_default_features`). Applies
    /// before edition 2024 when the shared entry does not specify `default-features = false`.
    pub(super) fn ignored_defaults(&self, shared: Option<&Self>, edition: Edition) -> bool {
        let base = shared.map(|shared| shared.default_features);
        self.default_features == Some(false) && base.is_some_and(|base| base != Some(false)) && edition < Edition::E2024
    }
}

/// Cargo manifest levels also name the possible caps. Only a compiler flag can force a warning in Cargo.
pub(super) const LINT_LEVELS: &[&str] = &["allow", "warn", "deny", "forbid"];

/// One lint entry. `tool` is `None` for the lints of rustc.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CargoLint {
    pub(super) tool: Option<String>,
    pub(super) name: String,
    pub(super) level: String,
    pub(super) priority: Option<i64>,
    /// `check-cfg` of `unexpected_cfgs`: the cfgs that the package declares.
    pub(super) check_cfg: Vec<String>,
}

/// A value of a profile key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Setting {
    Text(String),
    Flag(bool),
    Number(i64),
}

/// `[workspace]` as written.
#[derive(Debug, Default)]
pub(super) struct CargoWorkspace {
    pub(super) members: Vec<String>,
    pub(super) default_members: Option<Vec<String>>,
    pub(super) exclude: Vec<String>,
    /// `[workspace.package]`: each of [`FIELDS`] that it writes, and `publish`.
    pub(super) fields: Vec<(String, String)>,
    pub(super) publish: Option<Publish>,
    /// `readme` of `[workspace.package]`, as `readme` of `[package]` writes it.
    pub(super) readme: Option<Option<String>>,
    /// Each of [`LISTS`] that `[workspace.package]` writes, and its `license-file`.
    pub(super) lists: Vec<(String, Vec<String>)>,
    pub(super) license_file: Option<String>,
    pub(super) dependencies: Vec<CargoDep>,
    pub(super) lints: Vec<CargoLint>,
    /// `[workspace.metadata]` as JSON.
    pub(super) metadata: Option<String>,
}

impl CargoWorkspace {
    /// Whether the workspace excludes `dir`, relative to its root. An `exclude` entry must cover it, and no `members`
    /// entry may cover it, as in Cargo.
    pub(super) fn excludes(&self, dir: &str) -> bool {
        let covered =
            |entries: &[String]| (entries.iter()).any(|entry| Path::new(dir).starts_with(rooted(Path::new(""), entry)));
        covered(&self.exclude) && !covered(&self.members)
    }
}

/// One `Cargo.toml`, in the schema that subrosa uses.
#[derive(Debug, Default)]
pub(super) struct CargoManifest {
    pub(super) package: Option<CargoPackage>,
    pub(super) targets: Vec<CargoTarget>,
    /// Normal, then test (`dev-dependencies`), then build dependencies. Each table lists its base entries, then
    /// those of each `[target.<platform>]` in order.
    pub(super) deps: Vec<CargoDep>,
    pub(super) features: Vec<(String, Vec<String>)>,
    /// `[lints]`. `workspace = true` inherits the lints of the workspace.
    pub(super) lints: Option<Field<Vec<CargoLint>>>,
    pub(super) profiles: Vec<(String, Vec<(String, Setting)>)>,
    pub(super) workspace: Option<CargoWorkspace>,
    /// Path and git entries in `[patch.<key>]`, with each source and alias as written.
    pub(super) patches: Vec<CargoPatch>,
    /// Save the first unsupported URL for import. The shared reader also loads dependency manifests,
    /// where Cargo ignores `[patch]`.
    pub(super) unsupported_url_patch: Option<String>,
    /// Registry index URLs of the root configuration, for source-qualified replacement selectors.
    pub(super) registries: Vec<(String, String)>,
    /// The path of each key outside the schema, such as `package.metadata` or `badges`.
    pub(super) facts: Vec<String>,
}

/// A root manifest with only the tables that each member reads: `[workspace]` and `[patch]`.
#[derive(Debug)]
pub(super) struct Shared(pub(super) CargoManifest);

/// One Cargo patch, with the source that it replaces and its dependency fields.
#[derive(Debug)]
pub(super) struct CargoPatch {
    pub(super) source: String,
    pub(super) key: String,
    pub(super) replace: Option<Version>,
    pub(super) dep: CargoDep,
}

impl CargoPatch {
    pub(super) fn manifest_key(&self) -> String {
        format!("patch.{}.{}", self.source, self.key)
    }

    pub(super) fn registry(&self) -> Option<&str> {
        match PatchFrom::named(&self.source) {
            PatchFrom::Registry(name) => Some(name),
            _ => None,
        }
    }

    pub(super) fn needs_registry_config(&self) -> bool {
        let source = PatchFrom::named(&self.source);
        matches!(source, PatchFrom::Registry(_)) && !source.is_crates_io()
    }

    /// Cargo scopes aliases by source. Native `[patch]` has one key space for all sources and domains.
    pub(super) fn reserve_native_key(&self, domain: Option<&str>, used: &mut FastSet<String>) -> String {
        let key = if self.replace.is_some() {
            &self.dep.name
        } else {
            &self.key
        };
        let alias = domain.map_or_else(|| key.clone(), |domain| format!("{domain}-{key}"));
        if used.insert(alias.clone()) {
            return alias;
        }
        let registry = self.registry();
        if let Some(name) = registry {
            let candidate = format!("{name}-{alias}");
            if used.insert(candidate.clone()) {
                return candidate;
            }
        }
        let prefix = registry.unwrap_or("git");
        let mut n = 1;
        loop {
            let candidate = format!("{prefix}-{n}-{alias}");
            if used.insert(candidate.clone()) {
                return candidate;
            }
            n += 1;
        }
    }
}

/// A Cargo package selector, with its optional version and source as written.
#[derive(Debug)]
pub(crate) struct CargoId<'t> {
    pub(crate) name: &'t str,
    pub(crate) version: Option<&'t str>,
    pub(crate) source: Option<&'t str>,
}

impl<'t> CargoId<'t> {
    /// The package-ID forms of Cargo: `name`, `name@version`, `name:version`, and a URL with a fragment.
    pub(crate) fn parse(text: &'t str) -> Option<Self> {
        let (source, spec, inferred) = if text.contains("://") {
            let (source, fragment) = text
                .split_once('#')
                .map_or((text, None), |(url, fragment)| (url, Some(fragment)));
            let path = source.split_once('?').map_or(source, |(url, _)| url);
            let name = path.rsplit_once('/')?.1;
            (Some(source), fragment.unwrap_or(name), name)
        } else {
            (None, text, text)
        };
        let pair = spec
            .rsplit_once('@')
            .or_else(|| spec.rsplit_once(':').filter(|(name, _)| !name.ends_with(':')));
        let (name, version) = match pair {
            Some((name, version)) => (name, Some(version)),
            None if source.is_some() && spec.starts_with(|c: char| c.is_ascii_digit()) => (inferred, Some(spec)),
            None => (spec, None),
        };
        if name.is_empty() || name.contains(['/', '\\', '@', '#']) || name.chars().any(char::is_whitespace) {
            return None;
        }
        if let Some(version) = version {
            VersionReq::parse(&format!("={version}")).ok()?;
        }
        Some(Self { name, version, source })
    }

    /// Whether this selector names the package and version. Full versions also compare their metadata.
    pub(crate) fn selects(&self, name: &str, version: &Version) -> bool {
        self.name == name
            && self.version.is_none_or(|text| match Version::parse(text) {
                Ok(wanted) => wanted == *version,
                Err(_) => VersionReq::parse(&format!("={text}")).is_ok_and(|wanted| wanted.matches(version)),
            })
    }

    /// Whether its source constraint matches this origin. Cargo omits a kind to match each kind at the URL.
    pub(crate) fn matches_source(&self, source: &Source, registries: &[(String, String)], root: &Path) -> bool {
        let Some(written) = self.source else {
            return true;
        };
        let (kind, url) = written
            .split_once('+')
            .filter(|(kind, _)| matches!(*kind, "git" | "registry" | "sparse" | "path"))
            .map_or((None, written), |(kind, url)| (Some(kind), url));
        match source {
            Source::Registry(name) if kind.is_none_or(|kind| matches!(kind, "registry" | "sparse")) => {
                let actual = super::registry(registries, name);
                let protocol = if actual.starts_with("sparse+") {
                    "sparse"
                } else {
                    "registry"
                };
                (kind.is_some_and(|kind| kind == protocol) || kind.is_none() && protocol == "registry")
                    && indexed(url) == indexed(actual)
            }
            Source::Git { url: actual, reference } if kind.is_none_or(|kind| kind == "git") => {
                let (url, query) = url
                    .split_once('?')
                    .map_or((url, None), |(url, query)| (url, Some(query)));
                let origins = crate::vcs::Origin::parse(url, crate::vcs::Author::User).and_then(|wanted| {
                    crate::vcs::Origin::parse(actual, crate::vcs::Author::User)
                        .map(|actual| wanted.canonical() == actual.canonical())
                });
                if origins != Ok(true) {
                    return false;
                }
                if kind.is_none() {
                    return query.is_none();
                }
                let actual = crate::view::cargo::git_source("", reference, None);
                let wanted = query.map_or_else(
                    || Some(String::new()),
                    |query| {
                        Some(format!(
                            "?{}",
                            String::from_utf8(crate::format::percent_decoded(query)?).ok()?
                        ))
                    },
                );
                wanted.as_deref() == actual.strip_prefix("git+")
            }
            Source::Path(path) if kind.is_none_or(|kind| kind == "path") => {
                let actual = crate::view::cargo::package_id(&root.join(path), self.name, "0.0.0", None);
                let Some(actual) = actual
                    .strip_prefix("path+")
                    .and_then(|actual| actual.split_once('#').map(|(url, _)| url))
                else {
                    return false;
                };
                crate::format::percent_decoded(url)
                    .is_some_and(|wanted| crate::format::percent_decoded(actual).is_some_and(|actual| wanted == actual))
            }
            _ => false,
        }
    }
}

/// The dependency tables, as Cargo accepts them.
const DEP_TABLES: [&str; 5] = [
    "dependencies",
    "dev-dependencies",
    "dev_dependencies",
    "build-dependencies",
    "build_dependencies",
];

/// Visits package and workspace paths in a Cargo manifest or its configuration.
pub(crate) fn package_paths(document: &toml::Document<'_>, config: bool, mut visit: impl FnMut(&str, toml::Span)) {
    let root = document.root();
    let tables = |table| {
        document.entries(table).filter_map(|(key, node)| match &node.value {
            Value::Table(inner) => Some((key.name.as_ref(), inner)),
            _ => None,
        })
    };
    let mut paths = |entries| {
        for (_, dep) in tables(entries) {
            if let Some(Node {
                value: Value::String(path),
                span,
            }) = document.get(dep, "path")
            {
                visit(path, *span);
            }
        }
    };
    for (name, table) in tables(root) {
        match name {
            "patch" => {
                for (_, source) in tables(table) {
                    paths(source);
                }
            }
            "replace" if !config => paths(table),
            "workspace" if !config => {
                if let Ok(Some(deps)) = document.table(table, "dependencies") {
                    paths(deps);
                }
            }
            "target" if !config => {
                for (_, platform) in tables(table) {
                    for (_, deps) in tables(platform).filter(|(name, _)| DEP_TABLES.contains(name)) {
                        paths(deps);
                    }
                }
            }
            name if !config && DEP_TABLES.contains(&name) => paths(table),
            _ => {}
        }
    }
    if config && let Ok(Some(paths)) = document.array(root, "paths") {
        for node in document.items(paths) {
            if let Value::String(path) = &node.value {
                visit(path, node.span);
            }
        }
    }
    if !config {
        for (name, package) in tables(root) {
            if matches!(name, "package" | "project")
                && let Some(Node {
                    value: Value::String(path),
                    span,
                }) = document.get(package, "workspace")
            {
                visit(path, *span);
            }
        }
    }
}

/// Cargo allows different aliases for the same package. Compare what each entry selects, ignoring its alias.
#[derive(PartialEq, Eq)]
struct PathPatch<'a> {
    package: &'a str,
    path: String,
    version: Option<VersionReq>,
}

impl<'a> PathPatch<'a> {
    fn parse(document: &'a toml::Document<'_>, key: &'a str, entry: &'a Node<'_>) -> Option<Self> {
        let Value::Table(fields) = &entry.value else {
            return None;
        };
        if document
            .entries(fields)
            .any(|(key, _)| !matches!(&*key.name, "path" | "package" | "version"))
        {
            return None;
        }
        let package = document.string(fields, "package").ok()?.unwrap_or(key);
        let path = document.string(fields, "path").ok()??;
        let version = document
            .string(fields, "version")
            .ok()?
            .map(VersionReq::parse)
            .transpose()
            .ok()?;
        Some(Self {
            package,
            path: rooted(Path::new(""), path),
            version,
        })
    }
}

/// Empty `[patch."<url>"]` tables select no replacement and can be omitted on export.
pub(super) fn url_patches<'d, 'a>(document: &'d toml::Document<'a>) -> impl Iterator<Item = (&'d str, &'d Table<'a>)> {
    let patches = document.table(document.root(), "patch").ok().flatten();
    patches
        .into_iter()
        .flat_map(|patches| document.entries(patches))
        .filter_map(|(source, node)| {
            let Value::Table(entries) = &node.value else {
                return None;
            };
            let PatchFrom::Git(url) = PatchFrom::named(&source.name) else {
                return None;
            };
            document.entries(entries).next().map(|_| (url, entries))
        })
}

fn path_patches<'d, 'a>(
    document: &'d toml::Document<'a>,
    url: &str,
    entries: &'d Table<'a>,
) -> Option<Vec<PathPatch<'d>>> {
    crate::vcs::Origin::parse(url, crate::vcs::Author::User).ok()?;
    document
        .entries(entries)
        .map(|(key, entry)| PathPatch::parse(document, &key.name, entry))
        .collect()
}

impl CargoManifest {
    pub(super) fn check_patches(&self, file: &str) -> Result<(), Failure> {
        if let Some(url) = &self.unsupported_url_patch {
            return Err(unsupported_patch(file, url));
        }
        Ok(())
    }
}

fn unsupported_patch(file: &str, url: &str) -> Failure {
    let message = format!("subrosa cannot represent `[patch.\"{url}\"]` in `{file}`");
    vec![Diagnostic::error("SR3003", message)
        .help("use a supported git URL and a local `path` for each replacement. Only `package` and `version` may accompany `path`")]
}

pub(crate) fn guard_export(file: &str, existing: &[u8], rendered: &str) -> Result<(), Failure> {
    // Export can repair a malformed manifest.
    let Ok(document) = toml::parse(existing) else {
        return Ok(());
    };
    let mut patches = url_patches(&document).peekable();
    if patches.peek().is_none() {
        return Ok(());
    }
    let output = toml::parse(rendered.as_bytes()).ok();
    for (url, entries) in patches {
        let mut required = path_patches(&document, url, entries).ok_or_else(|| unsupported_patch(file, url))?;
        let changed = || {
            let message = format!("exporting `{file}` would remove or change a replacement in `[patch.\"{url}\"]`");
            vec![Diagnostic::error("SR3003", message)
                .help("in `subrosa.toml`, set `from` to this URL and `path` to the original directory. Keep the package and version requirement")]
        };
        let output = output.as_ref().ok_or_else(changed)?;
        let (_, table) = url_patches(output)
            .find(|(source, _)| *source == url)
            .ok_or_else(changed)?;
        // Each exported entry can account for only one original alias.
        for (key, entry) in output.entries(table) {
            if let Some(target) = PathPatch::parse(output, &key.name, entry)
                && let Some(at) = required.iter().position(|patch| *patch == target)
            {
                required.swap_remove(at);
            }
        }
        if !required.is_empty() {
            return Err(changed());
        }
    }
    Ok(())
}

/// Reads the bytes of the `Cargo.toml` in `relative`.
///
/// # Errors
///
/// SR1001 when they are not valid TOML. SR1003 for a value of the wrong type, and SR1005 for the name of a feature,
/// which Cargo rejects too.
pub(super) fn read(relative: &Path, bytes: &[u8]) -> Result<CargoManifest, Failure> {
    let file = display(relative, "Cargo.toml");
    let text = text(&file, bytes)?;
    let document = parse(&file, text).map_err(|error| vec![error])?;
    let mut reader = Reader {
        document: &document,
        file: &file,
        text,
        errors: Vec::new(),
    };
    let mut manifest = CargoManifest::default();
    let mut allowed = vec![
        "cargo-features",
        "package",
        "lib",
        "bin",
        "test",
        "bench",
        "example",
        "target",
        "features",
        "lints",
        "profile",
        "workspace",
        "patch",
        "replace",
    ];
    allowed.extend(DEP_TABLES);
    let (known, unknown) = reader.entries(document.root(), &allowed);
    manifest
        .facts
        .extend(unknown.iter().map(|(key, _)| key.name.to_string()));
    let mut read = Read {
        reader: &mut reader,
        manifest: &mut manifest,
    };
    let mut deps: [Vec<CargoDep>; 3] = Default::default();
    for (key, node) in known {
        let name = &*key.name;
        match name {
            // Each key that a feature of Cargo unlocks has its own row in `import::table`.
            "cargo-features" => {}
            "package" => read.package(node),
            "lib" => read.target(node, CrateKind::Lib, "lib"),
            "bin" | "test" | "bench" | "example" => {
                let kind = match name {
                    "bin" => CrateKind::Bin,
                    "test" => CrateKind::Test,
                    "bench" => CrateKind::Bench,
                    _ => CrateKind::Example,
                };
                let Value::Array(array) = &node.value else {
                    read.reader
                        .mismatch::<()>(node, name, "an array of tables", &node.value);
                    continue;
                };
                for item in document.items(array) {
                    read.target(item, kind, name);
                }
            }
            "target" => read.platforms(node, &mut deps),
            "features" => read.features(node),
            "lints" => read.manifest.lints = read.lints(node, "lints"),
            "profile" => read.profiles(node),
            "workspace" => read.workspace(node),
            "patch" => read.patches(node),
            "replace" => read.replacements(node),
            table => {
                let entries = read.deps(node, table, None);
                deps[class(table)].splice(0..0, entries);
            }
        }
    }
    for (class, entries) in [DepClass::Normal, DepClass::Test, DepClass::Build]
        .into_iter()
        .zip(deps)
    {
        manifest.deps.extend(entries.into_iter().map(|dep| CargoDep {
            class: Some(class),
            ..dep
        }));
    }
    if reader.errors.is_empty() {
        Ok(manifest)
    } else {
        Err(reader.errors)
    }
}

/// The `[profile]` and `[patch]` of the configuration file `file` of Cargo, with its bytes `bytes`, in the form of
/// `Cargo.toml`. The path of each key of them that the schema does not take is a fact.
///
/// # Errors
///
/// SR1001 when the bytes are not valid TOML. SR1003 for a value of the wrong type, which Cargo rejects too.
pub(super) fn config_tables(file: &str, bytes: &[u8]) -> Result<CargoManifest, Failure> {
    let text = text(file, bytes)?;
    let document = parse(file, text).map_err(|error| vec![error])?;
    let mut reader = Reader {
        document: &document,
        file,
        text,
        errors: Vec::new(),
    };
    let mut manifest = CargoManifest::default();
    let mut read = Read {
        reader: &mut reader,
        manifest: &mut manifest,
    };
    for (key, node) in document.entries(document.root()) {
        match &*key.name {
            "profile" => read.profiles(node),
            "patch" => read.patches(node),
            _ => {}
        }
    }
    if let Some(registries) = document.table(document.root(), "registries").ok().flatten() {
        for (name, node) in document.entries(registries) {
            if let Value::Table(fields) = &node.value
                && let Some(url) = document.string(fields, "index").ok().flatten()
            {
                manifest.registries.push((name.name.to_string(), url.to_owned()));
            }
        }
    }
    if reader.errors.is_empty() {
        Ok(manifest)
    } else {
        Err(reader.errors)
    }
}

/// The index of a dependency table: 0 for normal, 1 for test (`dev-dependencies`), and 2 for build dependencies.
fn class(table: &str) -> usize {
    match table {
        "dependencies" => 0,
        "dev-dependencies" | "dev_dependencies" => 1,
        _ => 2,
    }
}

/// Reading state: the reader and the manifest so far.
struct Read<'r, 'd, 'a> {
    reader: &'r mut Reader<'d, 'a>,
    manifest: &'r mut CargoManifest,
}

impl<'d, 'a> Read<'_, 'd, 'a> {
    /// The entries of a table, keeping the others as facts under `path`. Each table of `metadata` is a fact of its own,
    /// because it configures one tool.
    fn entries(&mut self, table: &'d Table<'a>, allowed: &[&str], path: &str) -> Vec<(String, &'d Node<'a>)> {
        let (known, unknown) = self.reader.entries(table, allowed);
        for (key, node) in unknown {
            let mut facts: Vec<String> = match &node.value {
                Value::Table(tables) if key.name == "metadata" => (self.reader.entries(tables, &[]).1.iter())
                    .map(|(name, _)| format!("{path}.metadata.{}", name.name))
                    .collect(),
                _ => Vec::new(),
            };
            if facts.is_empty() {
                facts.push(format!("{path}.{}", key.name));
            }
            self.manifest.facts.append(&mut facts);
        }
        known
            .into_iter()
            .map(|(key, node)| (key.name.to_string(), node))
            .collect()
    }

    /// A string, or `{ workspace = true }`.
    fn field(&mut self, node: &'d Node<'a>, what: &str) -> Option<Field<String>> {
        if let Value::Table(table) = &node.value {
            return self.inherited(table, what).then_some(Field::Inherited);
        }
        self.reader.string(node, what).map(|text| Field::Own(text.to_owned()))
    }

    /// An array of strings, without their spans.
    fn texts(&mut self, node: &'d Node<'a>, what: &str) -> Vec<String> {
        texts(self.reader.strings(node, what).unwrap_or_default())
    }

    /// Whether `table` is `{ workspace = true }`.
    fn inherited(&mut self, table: &'d Table<'a>, what: &str) -> bool {
        let entries = self.entries(table, &["workspace"], what);
        entries
            .iter()
            .any(|(_, node)| self.reader.boolean(node, "workspace") == Some(true))
    }

    /// A `readme`: a path, `README.md` for `true`, or `None` for `false` (Cargo 3960fa69b, `resolve_package_readme`).
    fn readme(&mut self, node: &'d Node<'a>) -> Option<Option<String>> {
        match &node.value {
            Value::Boolean(on) => Some(on.then(|| "README.md".to_owned())),
            _ => self.reader.string(node, "readme").map(|path| Some(path.to_owned())),
        }
    }

    fn publish(&mut self, node: &'d Node<'a>) -> Option<Publish> {
        match &node.value {
            Value::Boolean(true) => Some(Publish::On),
            Value::Boolean(false) => Some(Publish::To(Vec::new())),
            _ => self
                .reader
                .strings(node, "publish")
                .map(|list| Publish::To(texts(list))),
        }
    }

    fn package(&mut self, node: &'d Node<'a>) {
        let Some(table) = self.reader.table(node, "package") else {
            return;
        };
        let mut package = CargoPackage::default();
        let mut allowed = vec![
            "name",
            "publish",
            "links",
            "default-run",
            "build",
            "autolib",
            "autobins",
            "autotests",
            "autobenches",
            "autoexamples",
            "readme",
            "license-file",
        ];
        allowed.extend(FIELDS);
        allowed.extend(LISTS);
        for (key, node) in self.entries(table, &allowed, "package") {
            match key.as_str() {
                "name" => package.name = self.reader.string(node, "name").unwrap_or_default().to_owned(),
                "readme" => {
                    package.readme = match &node.value {
                        Value::Table(table) => self.inherited(table, "readme").then_some(Field::Inherited),
                        _ => self.readme(node).map(Field::Own),
                    }
                }
                "license-file" => package.license_file = self.field(node, "license-file"),
                list if LISTS.contains(&list) => {
                    let list = LISTS.into_iter().find(|name| *name == list).unwrap_or_default();
                    let value = match &node.value {
                        Value::Table(table) => self.inherited(table, list).then_some(Field::Inherited),
                        _ => Some(Field::Own(self.texts(node, list))),
                    };
                    package.lists.extend(value.map(|value| (list, value)));
                }
                "publish" => {
                    package.publish = match &node.value {
                        Value::Table(table) => self.inherited(table, "publish").then_some(Field::Inherited),
                        _ => self.publish(node).map(Field::Own),
                    }
                }
                "links" => package.links = self.reader.string(node, "links").map(str::to_owned),
                "default-run" => package.default_run = self.reader.string(node, "default-run").map(str::to_owned),
                "build" => {
                    package.build = match &node.value {
                        Value::Boolean(on) => Some(on.then(|| "build.rs".to_owned())),
                        _ => self.reader.string(node, "build").map(|path| Some(path.to_owned())),
                    }
                }
                auto if auto.starts_with("auto") => {
                    let index = ["autolib", "autobins", "autotests", "autobenches", "autoexamples"]
                        .iter()
                        .position(|name| *name == auto)
                        .unwrap_or_default();
                    package.auto[index] = self.reader.boolean(node, auto);
                }
                field => {
                    let field = FIELDS.into_iter().find(|name| *name == field).unwrap_or_default();
                    if let Some(value) = self.field(node, field) {
                        package.fields.push((field, value));
                    }
                }
            }
        }
        // `[package.metadata]` stays a fact too, so the census of the import finds the tables of tools.
        package.metadata = (self.reader.document.get(table, "metadata")).map(|node| json(self.reader.document, node));
        self.manifest.package = Some(package);
    }

    fn target(&mut self, node: &'d Node<'a>, kind: CrateKind, what: &str) {
        let Some(table) = self.reader.table(node, what) else {
            return;
        };
        let mut target = CargoTarget {
            kind,
            name: None,
            path: None,
            crate_types: super::CrateTypes::default(),
            harness: None,
            test: None,
            doctest: None,
            doc: None,
            edition: None,
            required: Vec::new(),
        };
        let mut bench = None;
        let allowed = [
            "name",
            "path",
            "crate-type",
            "crate_type",
            "proc-macro",
            "proc_macro",
            "harness",
            "test",
            "doctest",
            "bench",
            "doc",
            "edition",
            "required-features",
        ];
        for (key, node) in self.entries(table, &allowed, what) {
            match key.as_str() {
                "name" => target.name = self.reader.string(node, "name").map(str::to_owned),
                // Cargo reads `./tests/x.rs` as the file `tests/x.rs`, where native discovery finds the crate.
                "path" => {
                    target.path = (self.reader.string(node, "path")).map(|path| match Path::new(path).is_relative() {
                        true => crate::sys::fs::slashed(&crate::sys::fs::normal(Path::new(path))),
                        false => path.to_owned(),
                    });
                }
                "harness" => target.harness = self.reader.boolean(node, "harness"),
                "test" => target.test = self.reader.boolean(node, "test"),
                "doctest" => target.doctest = self.reader.boolean(node, "doctest"),
                "bench" => bench = self.reader.boolean(node, "bench"),
                "doc" => target.doc = self.reader.boolean(node, "doc"),
                "edition" => target.edition = self.reader.string(node, "edition").map(str::to_owned),
                "required-features" => target.required = self.texts(node, &key),
                key @ ("proc-macro" | "proc_macro") => {
                    if self.reader.boolean(node, key) == Some(true) {
                        target.kind = CrateKind::ProcMacro;
                    }
                }
                _ => target.crate_types = self.reader.crate_types(node, what == "example"),
            }
        }
        // subrosa runs doctests only of a library, and documents only a library and a binary.
        // Native `harness` applies only to test and bench crates, and a library or an example takes crate types.
        let (test, doctest, doc) = (target.kind.testable(), target.kind.doctests(), target.kind.documented());
        let keys = [
            ("test", target.test, test),
            ("doctest", target.doctest, doctest),
            ("doc", target.doc, doc),
        ];
        for (key, value, native) in keys {
            if value == Some(true) && !native {
                self.manifest.facts.push(format!("{what}.{key}"));
            }
        }
        // Only a bench crate runs as a benchmark, so a `bench` that says other is a fact. The export
        // writes `bench = false` for a library and a binary.
        if bench.is_some_and(|bench| bench != matches!(target.kind, CrateKind::Bench)) {
            self.manifest.facts.push(format!("{what}.bench"));
        }
        let tested = matches!(target.kind, CrateKind::Test | CrateKind::Bench);
        if target.harness == Some(false) && !tested {
            self.manifest.facts.push(format!("{what}.harness"));
        }
        if !matches!(what, "lib" | "example") && target.crate_types.0.iter().any(|&kind| kind != "bin") {
            self.manifest.facts.push(format!("{what}.crate-type"));
        }
        self.manifest.targets.push(target);
    }

    /// `[target.<platform>]`: its three dependency tables.
    fn platforms(&mut self, node: &'d Node<'a>, deps: &mut [Vec<CargoDep>; 3]) {
        let Some(table) = self.reader.table(node, "target") else {
            return;
        };
        for (key, node) in self.reader.document.entries(table) {
            let platform = match Condition::parse(&key.name) {
                Ok(mut condition) => {
                    if let Condition::Cfg(predicate) = &mut condition {
                        predicate.substitute(dependency_default);
                    }
                    (key.name.to_string(), condition)
                }
                Err(error) => {
                    let message = format!("`{}` is not a platform: {}", key.name, error.message());
                    self.reader
                        .push(self.reader.error("SR1003", key.span, message, "invalid platform"));
                    continue;
                }
            };
            let Some(tables) = self.reader.table(node, "target") else {
                continue;
            };
            for (name, node) in self.entries(tables, &DEP_TABLES, &format!("target.{}", key.name)) {
                let entries = self.deps(node, &name, Some(&platform));
                deps[class(&name)].extend(entries);
            }
        }
    }

    fn deps(&mut self, node: &'d Node<'a>, what: &str, platform: Option<&(String, Condition)>) -> Vec<CargoDep> {
        let Some(table) = self.reader.table(node, what) else {
            return Vec::new();
        };
        let mut deps = Vec::new();
        for (key, node) in self.reader.document.entries(table) {
            let mut dep = CargoDep {
                name: key.name.to_string(),
                platform: platform.cloned(),
                ..CargoDep::default()
            };
            match &node.value {
                Value::String(text) => dep.version = Some(text.to_string()),
                Value::Table(table) => self.dep(table, &mut dep, &format!("{what}.{}", key.name)),
                other => {
                    self.reader
                        .mismatch::<()>(node, &key.name, "a version or a table", other);
                    continue;
                }
            }
            deps.push(dep);
        }
        deps
    }

    fn dep(&mut self, table: &'d Table<'a>, dep: &mut CargoDep, path: &str) {
        let allowed = [
            "version",
            "registry",
            "registry-index",
            "artifact",
            "target",
            "lib",
            "git",
            "rev",
            "tag",
            "branch",
            "path",
            "package",
            "features",
            "default-features",
            "default_features",
            "optional",
            "public",
            "workspace",
        ];
        let mut reference = None;
        for (key, node) in self.entries(table, &allowed, path) {
            let text = |read: &mut Self| read.reader.string(node, &key).map(str::to_owned);
            match key.as_str() {
                "version" => dep.version = text(self),
                "registry" => dep.registry = text(self),
                "registry-index" => dep.registry_index = text(self),
                "artifact" => {
                    dep.artifact = Some(match &node.value {
                        Value::String(kind) => vec![kind.to_string()],
                        _ => self.texts(node, "artifact"),
                    });
                }
                "target" => dep.artifact_target = text(self),
                "lib" => dep.lib = self.reader.boolean(node, "lib"),
                "git" => dep.git = text(self).map(|url| (url, None)),
                "rev" => reference = text(self).map(GitRef::Rev),
                "tag" => reference = text(self).map(GitRef::Tag),
                "branch" => reference = text(self).map(GitRef::Branch),
                "path" => dep.path = text(self),
                "package" => dep.package = text(self),
                "features" => dep.features = self.texts(node, "features"),
                "optional" => dep.optional = self.reader.boolean(node, "optional").unwrap_or(false),
                "public" => dep.public = self.reader.boolean(node, "public").unwrap_or(false),
                "workspace" => dep.workspace = self.reader.boolean(node, "workspace").unwrap_or(false),
                key => dep.default_features = self.reader.boolean(node, key),
            }
        }
        if let Some((_, slot)) = &mut dep.git {
            *slot = reference;
        }
    }

    fn features(&mut self, node: &'d Node<'a>) {
        let Some(table) = self.reader.table(node, "features") else {
            return;
        };
        for (key, node) in self.reader.document.entries(table) {
            if self.reader.feature_key(key, "feature") {
                let items = self.texts(node, &key.name);
                self.manifest.features.push((key.name.to_string(), items));
            }
        }
    }

    /// `[lints]` or `[workspace.lints]`: tool tables of `lint = level` or `{ level, priority }`.
    fn lints(&mut self, node: &'d Node<'a>, what: &str) -> Option<Field<Vec<CargoLint>>> {
        let table = self.reader.table(node, what)?;
        let mut lints = Vec::new();
        for (tool, node) in self.reader.document.entries(table) {
            if &*tool.name == "workspace" {
                return (self.reader.boolean(node, "workspace") == Some(true)).then_some(Field::Inherited);
            }
            let Some(entries) = self.reader.table(node, &tool.name) else {
                continue;
            };
            for (name, node) in self.reader.document.entries(entries) {
                let mut lint = CargoLint {
                    tool: (&*tool.name != "rust").then(|| tool.name.to_string()),
                    // A Cargo lint named `cap-lints` passes a lint selector, never the compiler option.
                    name: if &*tool.name == "rust" && &*name.name == "cap-lints" {
                        "cap_lints".to_owned()
                    } else {
                        name.name.to_string()
                    },
                    level: String::new(),
                    priority: None,
                    check_cfg: Vec::new(),
                };
                match &node.value {
                    Value::String(_) => {
                        lint.level = self
                            .reader
                            .choice(node, "lint level", LINT_LEVELS)
                            .unwrap_or_default()
                            .to_owned();
                    }
                    Value::Table(table) => {
                        let path = format!("{what}.{}.{}", tool.name, name.name);
                        for (key, node) in self.entries(table, &["level", "priority", "check-cfg"], &path) {
                            match key.as_str() {
                                "level" => {
                                    lint.level = self
                                        .reader
                                        .choice(node, "lint level", LINT_LEVELS)
                                        .unwrap_or_default()
                                        .to_owned()
                                }
                                "priority" => lint.priority = self.reader.integer(node, "priority"),
                                _ => lint.check_cfg = self.texts(node, "check-cfg"),
                            }
                        }
                    }
                    other => {
                        self.reader
                            .mismatch::<()>(node, &name.name, "a level or a table", other);
                        continue;
                    }
                }
                lints.push(lint);
            }
        }
        Some(Field::Own(lints))
    }

    fn profiles(&mut self, node: &'d Node<'a>) {
        let Some(table) = self.reader.table(node, "profile") else {
            return;
        };
        for (name, node) in self.reader.document.entries(table) {
            let Some(settings) = self.reader.table(node, &name.name) else {
                continue;
            };
            // A setting of `build-override` or of `package.<spec>` takes the path of its key, such as
            // `package.syn.opt-level`. No key of a setting holds a dot, so its last segment names it.
            let mut values = Vec::new();
            let mut tables = std::collections::VecDeque::from([(String::new(), settings)]);
            while let Some((path, settings)) = tables.pop_front() {
                for (key, node) in self.reader.document.entries(settings) {
                    let key = format!("{path}{}", key.name);
                    let value = match &node.value {
                        Value::String(text) => Setting::Text(text.to_string()),
                        Value::Boolean(flag) => Setting::Flag(*flag),
                        Value::Integer(number) => Setting::Number(*number),
                        Value::Table(table) if key == "build-override" || path == "package." => {
                            tables.push_back((format!("{key}."), table));
                            continue;
                        }
                        Value::Table(table) if key == "package" => {
                            tables.push_back(("package.".to_owned(), table));
                            continue;
                        }
                        _ => {
                            self.manifest.facts.push(format!("profile.{}.{key}", name.name));
                            continue;
                        }
                    };
                    values.push((key, value));
                }
            }
            self.manifest.profiles.push((name.name.to_string(), values));
        }
    }

    /// The path and git entries of `[patch.<key>]`. The import checks registry names against the root configuration.
    fn patches(&mut self, node: &'d Node<'a>) {
        let document = self.reader.document;
        self.manifest.unsupported_url_patch = url_patches(document)
            .find(|(url, entries)| path_patches(document, url, entries).is_none())
            .map(|(url, _)| url.to_owned());
        let Some(table) = self.reader.table(node, "patch") else {
            return;
        };
        for (key, source) in self.reader.document.entries(table) {
            let Value::Table(entries) = &source.value else {
                continue;
            };
            for (name, entry) in self.reader.document.entries(entries) {
                let what = format!("patch.{}.{}", key.name, name.name);
                let Some(mut patch) = self.patch_entry(&name.name, entry, &what) else {
                    continue;
                };
                if patch.path.is_none() && patch.git.is_none() {
                    self.manifest.facts.push(what);
                    continue;
                }
                patch.name = patch.package.take().unwrap_or(patch.name);
                let patch = CargoPatch {
                    source: key.name.to_string(),
                    key: name.name.to_string(),
                    replace: None,
                    dep: patch,
                };
                if patch.needs_registry_config() {
                    self.manifest.facts.push(what);
                }
                self.manifest.patches.push(patch);
            }
        }
    }

    /// Legacy replacements select one full package version. Native patches report their changed resolution rule.
    fn replacements(&mut self, node: &'d Node<'a>) {
        let Some(table) = self.reader.table(node, "replace") else {
            return;
        };
        for (key, node) in self.reader.document.entries(table) {
            let what = format!("replace.{}", key.name);
            let selector = CargoId::parse(&key.name);
            let valid = selector
                .as_ref()
                .filter(|id| super::read::is_name(id.name))
                .and_then(|id| Some((id, Version::parse(id.version?).ok()?)));
            let Some((id, version)) = valid else {
                self.manifest.facts.push(what);
                continue;
            };
            let Some(mut dep) = self.patch_entry(id.name, node, &what) else {
                continue;
            };
            if dep.package.as_deref().is_some_and(|name| name != id.name)
                || !dep.features.is_empty()
                || dep.path.is_none() && dep.git.is_none()
            {
                self.manifest.facts.push(what);
                continue;
            }
            dep.package = None;
            self.manifest.patches.push(CargoPatch {
                source: id.source.unwrap_or("").to_owned(),
                key: key.name.to_string(),
                replace: Some(version),
                dep,
            });
            if !self.manifest.facts.iter().any(|fact| fact == "replace") {
                self.manifest.facts.push("replace".to_owned());
            }
        }
    }

    /// A path or git entry of a patch table, with its dependency fields.
    fn patch_entry(&mut self, name: &str, entry: &'d Node<'a>, what: &str) -> Option<CargoDep> {
        let Value::Table(fields) = &entry.value else {
            return None;
        };
        let mut patch = CargoDep {
            name: name.to_owned(),
            ..CargoDep::default()
        };
        self.dep(fields, &mut patch, what);
        Some(patch)
    }

    fn workspace(&mut self, node: &'d Node<'a>) {
        let Some(table) = self.reader.table(node, "workspace") else {
            return;
        };
        let mut workspace = CargoWorkspace::default();
        let allowed = [
            "members",
            "default-members",
            "exclude",
            "package",
            "dependencies",
            "lints",
        ];
        for (key, node) in self.entries(table, &allowed, "workspace") {
            match key.as_str() {
                "default-members" => workspace.default_members = Some(self.texts(node, &key)),
                "members" | "exclude" => {
                    let list = self.texts(node, &key);
                    if key == "members" {
                        &mut workspace.members
                    } else {
                        &mut workspace.exclude
                    }
                    .extend(list);
                }
                "package" => {
                    let Some(table) = self.reader.table(node, "workspace.package") else {
                        continue;
                    };
                    let mut allowed = vec!["publish", "readme", "license-file"];
                    allowed.extend(FIELDS);
                    allowed.extend(LISTS);
                    for (key, node) in self.entries(table, &allowed, "workspace.package") {
                        if key == "publish" {
                            workspace.publish = self.publish(node);
                        } else if key == "readme" {
                            workspace.readme = self.readme(node);
                        } else if LISTS.contains(&key.as_str()) {
                            let list = self.texts(node, &key);
                            workspace.lists.push((key, list));
                        } else if key == "license-file" {
                            workspace.license_file = self.reader.string(node, &key).map(str::to_owned);
                        } else if let Some(text) = self.reader.string(node, &key) {
                            workspace.fields.push((key, text.to_owned()));
                        }
                    }
                }
                "dependencies" => workspace.dependencies = self.deps(node, "workspace.dependencies", None),
                _ => {
                    if let Some(Field::Own(lints)) = self.lints(node, "workspace.lints") {
                        workspace.lints = lints;
                    }
                }
            }
        }
        // `[workspace.metadata]` stays a fact too, so the census of the import finds the tables of tools.
        workspace.metadata = (self.reader.document.get(table, "metadata")).map(|node| json(self.reader.document, node));
        self.manifest.workspace = Some(workspace);
    }
}

/// The identity of one Cargo member, with its version after inheritance.
#[derive(Clone, Debug)]
pub(super) struct Member {
    pub(super) dir: String,
    pub(super) name: String,
    pub(super) version: Version,
}

/// What a first-party lowering knows beyond one manifest: the workspace, and the directory (relative to the root)
/// and name of each member. A dependency package has neither.
#[derive(Default)]
pub(super) struct Context<'w> {
    pub(super) workspace: Option<&'w CargoWorkspace>,
    /// The directory of the workspace, relative to the root, where the path of each of its shared entries starts.
    pub(super) workspace_dir: PathBuf,
    /// Each member with its version, in byte order of its directory.
    pub(super) members: &'w [Member],
    /// The effective overrides of this workspace, grouped by package.
    pub(super) patches: FastMap<&'w str, Vec<(usize, &'w CargoPatch)>>,
    pub(super) registries: &'w [(String, String)],
    pub(super) root: Option<&'w Path>,
    /// The name of each absolute directory outside the spelling of `root` that a path of the manifests names
    /// ([`absolute`]), as [`crate::project::Inside`] gives it. The entries are in byte order of the directory.
    pub(super) spelled: &'w [(PathBuf, String)],
}

/// Each absolute directory outside the spelling of `root` ([`crate::project::lexical`]) that a path of `manifests`
/// names. A path of a dependency, a shared dependency, or a patch counts. Each directory comes once, sorted.
pub(super) fn absolute<'m>(root: &Path, manifests: impl IntoIterator<Item = &'m CargoManifest>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = (manifests.into_iter())
        .flat_map(|manifest| {
            let shared = manifest.workspace.iter().flat_map(|workspace| &workspace.dependencies);
            let patches = manifest.patches.iter().map(|patch| &patch.dep);
            manifest.deps.iter().chain(shared).chain(patches)
        })
        .filter_map(|dep| super::lexical(root, dep.path.as_deref()?).err())
        .collect();
    dirs.sort_unstable();
    dirs.dedup();
    dirs
}

/// The configuration overrides the manifest for the same source and key (`Workspace::root_patch`).
/// The index of the origin is 0 for the configuration and 1 for the manifest.
pub(super) fn patches([config, manifest]: [&[CargoPatch]; 2]) -> impl Iterator<Item = (usize, &CargoPatch)> {
    let overrides: FastSet<_> = config.iter().map(|patch| (&patch.source, &patch.key)).collect();
    config.iter().map(|patch| (0, patch)).chain(
        manifest
            .iter()
            .filter(move |patch| !overrides.contains(&(&patch.source, &patch.key)))
            .map(|patch| (1, patch)),
    )
}

/// Index once per lowering. A dependency can only bind a member through an override of its own package.
pub(super) fn member_patches(sources: [&[CargoPatch]; 2]) -> FastMap<&str, Vec<(usize, &CargoPatch)>> {
    let mut by_name = FastMap::<_, Vec<_>>::default();
    for (origin, patch) in patches(sources) {
        if patch.dep.path.is_some() {
            by_name
                .entry(patch.dep.name.as_str())
                .or_default()
                .push((origin, patch));
        }
    }
    by_name
}

/// The edition of a Cargo value: 2015 when absent, as in Cargo.
fn edition(text: Option<&str>) -> Result<Edition, String> {
    let text = text.unwrap_or("2015");
    Edition::parse(text).ok_or_else(|| format!("`{text}` is not an edition"))
}

/// Names, bare-name allowance, and permitted values from `check-cfg` entries. Matches rustc parsing of `cfg(a, b)` or
/// `cfg(a, b, values(none(), "x"))`. `None` for a form that `[cfg]` cannot write: no name, a name that is not an
/// identifier, `values()`, or `any()`.
pub(crate) fn check_cfg(text: &str) -> Option<(Vec<&str>, bool, Vec<String>)> {
    let inner = text.trim().strip_prefix("cfg(")?.strip_suffix(')')?.trim_end();
    let inner = inner.strip_suffix(',').unwrap_or(inner);
    let (names, list) = match inner.split_once("values(") {
        Some((names, list)) => (names.trim_end().strip_suffix(',')?, list.strip_suffix(')')?),
        None => (inner, "none()"),
    };
    let names: Vec<&str> = names.split(',').map(str::trim).collect();
    let identifier = |name: &&str| !name.is_empty() && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric());
    if !names.iter().all(identifier) {
        return None;
    }
    let (mut bare, mut values) = (false, Vec::new());
    for value in list.split(',').map(str::trim).filter(|value| !value.is_empty()) {
        match value.strip_prefix('"').and_then(|value| value.strip_suffix('"')) {
            Some(value) => values.push(value.to_owned()),
            None if value == "none()" => bare = true,
            None => return None,
        }
    }
    (bare || !values.is_empty()).then_some((names, bare, values))
}

/// Custom cfgs from the `check-cfg` entries in `lints`, then from platform conditions in `deps`. Native conditions
/// require these declarations. The entries of one name merge, as in rustc. `[cfg]` has no bare cfg
/// beside values, so such a cfg keeps its values. `unwritten` takes each entry that `[cfg]` cannot write as written,
/// with the reason.
pub(super) fn cfgs<'a>(
    lints: &'a [CargoLint],
    deps: &'a [CargoDep],
    mut unwritten: impl FnMut(&str, &str),
) -> Vec<(String, Vec<String>)> {
    // Each name, the first entry that allows it bare, and its values.
    let mut cfgs: Vec<(&str, Option<&str>, Vec<String>)> = Vec::new();
    for entry in lints.iter().flat_map(|lint| &lint.check_cfg) {
        let Some((names, bare, values)) = check_cfg(entry) else {
            unwritten(entry, "native `[cfg]` declares names and values only");
            continue;
        };
        for name in names {
            if !cfg::declarable(name, !values.is_empty()) {
                unwritten(entry, "this name comes from rustc or the features of the package");
                continue;
            }
            declare(&mut cfgs, (entry, name), bare, &values);
        }
    }
    for (text, condition) in deps.iter().filter_map(|dep| dep.platform.as_ref()) {
        if let Condition::Cfg(predicate) = condition {
            predicate.options(&mut |name, value| {
                if cfg::class(name) == Class::Custom {
                    let values: Vec<String> = value.iter().map(|&value| value.to_owned()).collect();
                    declare(&mut cfgs, (text, name), value.is_none(), &values);
                }
            });
        }
    }
    let mut written = Vec::new();
    for (name, bare, values) in cfgs {
        if let Some(entry) = bare.filter(|_| !values.is_empty()) {
            unwritten(entry, &format!("native `[cfg]` has no bare `{name}` beside its values"));
        }
        written.push((name.to_owned(), values));
    }
    written
}

/// Declares `name` of `entry` in `cfgs`: bare, with `values`, or both.
fn declare<'a>(
    cfgs: &mut Vec<(&'a str, Option<&'a str>, Vec<String>)>,
    (entry, name): (&'a str, &'a str),
    bare: bool,
    values: &[String],
) {
    let index = cfgs.iter().position(|(known, ..)| *known == name).unwrap_or_else(|| {
        cfgs.push((name, None, Vec::new()));
        cfgs.len() - 1
    });
    let (_, bare_entry, known) = &mut cfgs[index];
    if bare {
        bare_entry.get_or_insert(entry);
    }
    for value in values {
        if !known.contains(value) {
            known.push(value.clone());
        }
    }
}

/// Lowers `manifest`, at the absolute directory `dir` and at `relative` from the root, into a package.
///
/// # Errors
///
/// SR1017 for a field inherited outside a workspace. SR1003 for a value that Cargo rejects.
pub(super) async fn package(
    cx: &mut Cx<'_>,
    manifest: &CargoManifest,
    dir: &Path,
    relative: &Path,
    context: &Context<'_>,
) -> Result<Package, Failure> {
    let file = display(relative, "Cargo.toml");
    let invalid = |message: String| vec![Diagnostic::error("SR1003", format!("`{file}`: {message}"))];
    let Some(cargo) = &manifest.package else {
        return Err(invalid("it has no `[package]`".to_owned()));
    };
    let outside = |name: &str| inheritance(&file, name);
    let field = |name: &str| cargo.inherited(name, context.workspace).map_err(outside);
    let list = |name: &str| -> Result<Vec<String>, Failure> {
        match (cargo.list(name), context.workspace) {
            (Some(Field::Own(items)), _) => Ok(items.clone()),
            (Some(Field::Inherited), Some(workspace)) => Ok((workspace.lists.iter())
                .find(|(list, _)| *list == name)
                .map(|(_, items)| items.clone())
                .unwrap_or_default()),
            (Some(Field::Inherited), None) => Err(outside(name)),
            (None, _) => Ok(Vec::new()),
        }
    };
    // Cargo 3960fa69b `InheritableFields`: a path of the workspace, as a path from the package directory.
    let rebased = |path: &str| {
        between(
            &crate::sys::fs::slashed(relative),
            Path::new(&rooted(&context.workspace_dir, path)),
        )
    };
    let edition = edition(field("edition")?.as_deref()).map_err(invalid)?;
    let version = cargo.version(context.workspace, &file)?;
    let versioned = field("version")?.is_some();
    let publish = match (
        &cargo.publish,
        context.workspace.and_then(|workspace| workspace.publish.as_ref()),
    ) {
        // Cargo publishes a package by default, and takes the publish of the workspace only with `publish.workspace`.
        (Some(Field::Own(publish)), _) | (Some(Field::Inherited), Some(publish)) => publish.clone(),
        (Some(Field::Inherited), None) => return Err(outside("publish")),
        (None, _) if versioned => Publish::On,
        (None, _) => Publish::To(Vec::new()),
    };
    let publish = publish.registries();
    if !versioned && publish.as_ref().is_none_or(|names| !names.is_empty()) {
        return Err(invalid("`package.publish` requires `package.version`".to_owned()));
    }
    let readme = match (&cargo.readme, context.workspace) {
        (Some(Field::Own(readme)), _) => readme.clone(),
        (Some(Field::Inherited), Some(workspace)) => workspace.readme.clone().flatten().map(|readme| rebased(&readme)),
        (Some(Field::Inherited), None) => return Err(outside("readme")),
        (None, _) => readme(cx, dir).await?,
    };
    let license_file = match (&cargo.license_file, context.workspace) {
        (Some(Field::Own(path)), _) => Some(path.clone()),
        (Some(Field::Inherited), Some(workspace)) => workspace.license_file.as_deref().map(rebased),
        (Some(Field::Inherited), None) => return Err(outside("license-file")),
        (None, _) => None,
    };
    let crates = crates(cx, manifest, cargo, dir, edition).await?;
    let deps = deps(cx, manifest, (relative, edition), (context, &crates), &invalid)?;
    // The custom cfgs that check-cfg of unexpected_cfgs declares, in the lints of the package or of its workspace.
    let lints = match &manifest.lints {
        Some(Field::Own(lints)) => &lints[..],
        Some(Field::Inherited) => context.workspace.map_or(&[][..], |workspace| &workspace.lints[..]),
        None => &[],
    };
    let cfgs = (cfgs(lints, &manifest.deps, |_, _| {}).into_iter())
        .map(|(name, values)| {
            Ok(Cfg {
                name: cx.intern(&name)?,
                values: values.iter().map(|value| cx.intern(value)).collect::<Result<_, _>>()?,
            })
        })
        .collect::<Result<_, Failure>>()?;
    Ok(Package {
        name: cx.intern(&cargo.name)?,
        dir: relative.to_path_buf(),
        links: cargo.links.as_deref().map(|links| cx.intern(links)).transpose()?,
        default_run: cargo.default_run.as_deref().map(|name| cx.intern(name)).transpose()?,
        version: Some(Box::new(version)),
        publish,
        edition,
        rust_version: field("rust-version")?,
        license: field("license")?,
        description: field("description")?,
        repository: field("repository")?,
        homepage: field("homepage")?,
        documentation: field("documentation")?,
        keywords: list("keywords")?,
        categories: list("categories")?,
        include: list("include")?,
        exclude: list("exclude")?,
        readme,
        license_file,
        metadata: cargo.metadata.clone(),
        crates,
        deps,
        features: features(
            |name| cx.names().intern(name),
            &(manifest.deps.iter())
                .filter(|dep| dep.optional)
                .map(|dep| dep.name.as_str())
                .collect::<Vec<_>>(),
            &manifest.features,
            !context.members.is_empty(),
        )
        .map_err(resource)?,
        cfgs,
        lints: Vec::new(),
        apart: false,
        feature_policy: None,
        test_policy: None,
        target_policy: Vec::new(),
        replaced: Vec::new(),
        skipped: Vec::new(),
        feature_groups: Vec::new(),
    })
}

/// The implicit readme in `dir` (Cargo 3960fa69b, `default_readme_from_package_root`): the first non-directory among
/// `README.md`, `README.txt`, and `README`, for a manifest that names none.
pub(super) async fn readme(cx: &mut Cx<'_>, dir: &Path) -> Result<Option<String>, Failure> {
    let entries = cx.get::<DirEntries>(&dir.to_path_buf()).await?;
    let held =
        |name: &&str| (entries.iter().flatten()).any(|entry| entry.name == *name && entry.kind != EntryKind::Dir);
    Ok(["README.md", "README.txt", "README"]
        .into_iter()
        .find(held)
        .map(str::to_owned))
}

/// The crates of a package: its explicit targets, then those that the Cargo conventions discover.
async fn crates(
    cx: &mut Cx<'_>,
    manifest: &CargoManifest,
    cargo: &CargoPackage,
    dir: &Path,
    edition: Edition,
) -> Result<Vec<Crate>, Failure> {
    let kinds = discovered(manifest, cargo, edition);
    let conventions = Conventions {
        kinds: Some(&kinds),
        nested: true,
        cargo_tests: true,
    };
    // Cargo skips a crate file whose name is not UTF-8, and so does the import. The load of its manifest warns of it.
    let (mut crates, _) = layout(cx, dir, &cargo.name, &conventions).await?;
    // Cargo names a build script after the stem of its file: `builder/main.rs` is `build-script-main`.
    if let Some(Some(path)) = &cargo.build {
        let stem = Path::new(path).file_stem().map(|stem| stem.to_string_lossy());
        let name = stem.map_or_else(|| BUILD_SCRIPT.to_owned(), |stem| format!("build-script-{stem}"));
        crates.push(crate_of(cx, CrateKind::Build, &name, path, edition)?);
    }
    for target in &manifest.targets {
        let library = target.kind.rust_library();
        let name = target.name.as_deref().unwrap_or(&cargo.name);
        let found = (crates.iter())
            .position(|krate| target.kind.matches(krate.kind) && cx.names().read().text(krate.name) == name);
        let path = match (&target.path, found) {
            (Some(path), _) => path.clone(),
            (None, Some(index)) => cx.names().read().text(crates[index].path).to_owned(),
            (None, None) if library => "src/lib.rs".to_owned(),
            (None, None) if target.kind == CrateKind::Bin && name == cargo.name => "src/main.rs".to_owned(),
            (None, None) => format!("{}/{name}.rs", group(target.kind)),
        };
        if let Some(index) = found {
            crates.remove(index);
        }
        // The target takes over the file of a discovered crate of its kind only, as in Cargo. Thus a test at the path
        // of the build script keeps the build script.
        crates.retain(|krate| {
            !(krate.discovered && target.kind.matches(krate.kind)) || cx.names().read().text(krate.path) != path
        });
        let edition = match &target.edition {
            Some(text) => self::edition(Some(text)).map_err(|message| vec![Diagnostic::error("SR1003", message)])?,
            None => edition,
        };
        let mut kinds = match target.kind {
            CrateKind::Bin if cargo.fuzz() => vec![CrateKind::Fuzz],
            kind => vec![kind],
        };
        if library && !target.crate_types.0.is_empty() {
            kinds.clear();
            for &kind in &target.crate_types.0 {
                let kind = match kind {
                    "lib" | "rlib" | "dylib" => target.kind,
                    "cdylib" => CrateKind::Cdylib,
                    "staticlib" => CrateKind::Staticlib,
                    "proc-macro" => CrateKind::ProcMacro,
                    _ => continue,
                };
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
        }
        for kind in kinds {
            let mut krate = crate_of(cx, kind, name, &path, edition)?;
            if kind == CrateKind::Example {
                krate.crate_types.clone_from(&target.crate_types);
            } else if kind == CrateKind::Lib {
                krate.crate_types.0.extend(
                    target
                        .crate_types
                        .0
                        .iter()
                        .copied()
                        .filter(|word| super::CrateTypes::RUST.contains(word)),
                );
            }
            krate.harness = target
                .harness
                .unwrap_or(matches!(kind, CrateKind::Test | CrateKind::Bench));
            krate.test = target.test.map_or(krate.test, |test| test && kind.testable());
            krate.doctest = target.doctest.unwrap_or(true) && krate.doctests();
            krate.doc = target.doc.map_or(krate.doc, |doc| doc && kind.documented());
            krate.requires = target
                .required
                .iter()
                .map(|feature| cx.intern(feature))
                .collect::<Result<_, _>>()?;
            crates.push(krate);
        }
    }
    for krate in &mut crates {
        if krate.discovered {
            krate.edition = edition;
            krate.harness = matches!(krate.kind, CrateKind::Test | CrateKind::Bench);
            (krate.test, krate.doctest) = (krate.kind.tests(), krate.kind.doctests());
            krate.doc = krate.kind.documented();
        }
    }
    Ok(crates)
}

/// Cargo discovery kinds, in [`KINDS`](super::discover::KINDS) order. Includes each kind unless its `auto*` key is
/// `false`. Includes the build script unless `build` is explicit. Under edition 2015, a kind with an explicit target
/// is not discovered, unless its `auto*` key says so. A package has one library, so an explicit library stops library
/// discovery.
pub(super) fn discovered(manifest: &CargoManifest, cargo: &CargoPackage, edition: Edition) -> Vec<CrateKind> {
    let explicit = |kind: CrateKind| (manifest.targets.iter()).any(|target| target.kind == kind);
    let auto = |index: usize, kind: CrateKind| {
        cargo.auto[index].unwrap_or_else(|| !(edition == Edition::E2015 && explicit(kind)))
    };
    let library = explicit(CrateKind::Lib) || explicit(CrateKind::ProcMacro);
    [
        (CrateKind::Lib, !library && auto(0, CrateKind::Lib)),
        (CrateKind::Bin, auto(1, CrateKind::Bin)),
        (CrateKind::Test, auto(2, CrateKind::Test)),
        (CrateKind::Bench, auto(3, CrateKind::Bench)),
        (CrateKind::Example, auto(4, CrateKind::Example)),
        (CrateKind::Build, cargo.build.is_none()),
    ]
    .into_iter()
    .filter_map(|(kind, finds)| finds.then_some(kind))
    .collect()
}

/// The directory of a group of crates.
fn group(kind: CrateKind) -> &'static str {
    match kind {
        CrateKind::Bin => "src/bin",
        CrateKind::Test => "tests",
        CrateKind::Bench => "benches",
        _ => "examples",
    }
}

fn crate_of(cx: &Cx<'_>, kind: CrateKind, name: &str, path: &str, edition: Edition) -> Result<Crate, Failure> {
    Ok(Crate {
        name: cx.intern(name)?,
        kind,
        crate_types: super::CrateTypes::default(),
        path: cx.intern(path)?,
        edition,
        discovered: false,
        harness: false,
        requires: Vec::new(),
        test: kind.tests(),
        doctest: kind.doctests(),
        doc: kind.documented(),
        set: None,
        when: None,
        ignore: None,
    })
}

/// The dependencies of a package of `edition` in the directory `relative`. A path to a member names that member, and
/// `workspace = true` takes the requirement of the workspace.
fn deps(
    cx: &Cx<'_>,
    manifest: &CargoManifest,
    (relative, edition): (&Path, Edition),
    (context, crates): (&Context<'_>, &[Crate]),
    invalid: &impl Fn(String) -> Failure,
) -> Result<Vec<Dep>, Failure> {
    let mut deps = Vec::new();
    for dep in &manifest.deps {
        let shared = shared(dep, context.workspace);
        let source = shared.unwrap_or(dep);
        let package = source.package.as_deref().unwrap_or(&dep.name);
        let member = context.declared_member(dep, shared, relative);
        // A dependency of a package on itself is one on its library.
        let own = crates.iter().position(|krate| krate.kind.is_library());
        let target = match (member, own) {
            (Some(member), Some(own)) if Path::new(&member.dir) == relative => Target::Crate(own),
            (Some(member), _) => Target::Member(cx.intern(&member.name)?),
            (None, _) => {
                let path = path_of(dep, shared, (relative, &context.workspace_dir));
                let mut written = requirement(cx, source, package, path, invalid)?;
                if let Some(root) = context.root {
                    written.source.normalize_path(root);
                }
                Target::External(Box::new(written))
            }
        };
        let features = dep.enabled_features(shared);
        let class = dep.class.unwrap_or(DepClass::Normal);
        let target_of = source.artifact_target.as_deref();
        // Cargo takes `lib` and `target` only with `artifact`, and the target of the build only for a build dependency.
        let artifact = match &source.artifact {
            Some(_) if target_of == Some("target") && class != DepClass::Build => {
                let message = format!("`target = \"target\"` of `{}` is only for a build dependency", dep.name);
                return Err(invalid(message));
            }
            Some(kinds) => Some(Box::new(
                artifacts(
                    &|text| cx.names().intern(text),
                    kinds,
                    target_of,
                    source.lib.unwrap_or(false),
                )
                .map_err(|unread| match unread {
                    Unread::Unsupported(why) => invalid(format!("{why} of `{}`", dep.name)),
                    Unread::Names(error) => resource(error),
                })?,
            )),
            None if source.lib.is_some() || target_of.is_some() => {
                return Err(invalid(format!("`lib` and `target` of `{}` need `artifact`", dep.name)));
            }
            None => None,
        };
        let spec = DepSpec {
            member_version: member
                .filter(|m| Path::new(&m.dir) != relative)
                .and_then(|m| dep.member_version(shared, &m.version))
                .map(Into::into),
            features: features
                .into_iter()
                .map(|feature| cx.intern(feature))
                .collect::<Result<_, _>>()?,
            default_features: dep.keeps_defaults(shared, edition),
            optional: dep.optional,
            public: dep.public,
            when: dep.platform.as_ref().map(|(key, condition)| {
                Box::new(super::DependencyTarget {
                    key: key.clone(),
                    condition: condition.clone(),
                })
            }),
            cfg: Vec::new(),
            artifact,
        };
        deps.push(Dep {
            name: cx.intern(&dep.name)?,
            class,
            krate: None,
            target,
            spec: (spec != DepSpec::default()).then(|| Box::new(spec)),
        });
    }
    Ok(deps)
}

/// The entry of `[workspace.dependencies]` that `dep` inherits with `workspace = true`.
pub(super) fn shared<'w>(dep: &CargoDep, workspace: Option<&'w CargoWorkspace>) -> Option<&'w CargoDep> {
    let workspace = workspace.filter(|_| dep.workspace)?;
    workspace.dependencies.iter().find(|shared| shared.name == dep.name)
}

/// The path of `dep` from the root, for the package in `relative`. The path of a `shared` entry starts at `workspace`,
/// the directory of its workspace.
pub(super) fn path_of(
    dep: &CargoDep,
    shared: Option<&CargoDep>,
    (relative, workspace): (&Path, &Path),
) -> Option<String> {
    let path = shared.unwrap_or(dep).path.as_deref()?;
    Some(rooted(if shared.is_some() { workspace } else { relative }, path))
}

enum GitPatches {
    KeepDeclaration,
    Apply,
}

impl<'w> Context<'w> {
    /// Keep the git URL and reference in the declaration so Cargo export can reproduce the dependency.
    pub(super) fn declared_member(
        &self,
        dep: &CargoDep,
        shared: Option<&CargoDep>,
        relative: &Path,
    ) -> Option<&'w Member> {
        self.member(dep, shared, relative, GitPatches::KeepDeclaration)
    }

    pub(super) fn resolved_member(
        &self,
        dep: &CargoDep,
        shared: Option<&CargoDep>,
        relative: &Path,
    ) -> Option<&'w Member> {
        self.member(dep, shared, relative, GitPatches::Apply)
    }

    fn member(
        &self,
        dep: &CargoDep,
        shared: Option<&CargoDep>,
        relative: &Path,
        git: GitPatches,
    ) -> Option<&'w Member> {
        let source = shared.unwrap_or(dep);
        let package = source.package.as_deref().unwrap_or(&dep.name);
        let path = path_of(dep, shared, (relative, &self.workspace_dir));
        let patch = self
            .patches
            .get(package)
            .into_iter()
            .flatten()
            .find_map(|&(origin, patch)| {
                let applies = match &patch.replace {
                    None => {
                        path.is_none()
                            && (source.git.is_none() || matches!(git, GitPatches::Apply))
                            && source.patched_by(&patch.source)
                    }
                    Some(version) => {
                        let selected = source
                            .version
                            .as_ref()
                            .is_none_or(|text| VersionReq::parse(text).is_ok_and(|wanted| wanted.matches(version)));
                        let original = match (&path, &source.git) {
                            (Some(path), _) => Source::Path(path.clone()),
                            (_, Some((url, reference))) => Source::Git {
                                url: url.clone(),
                                reference: reference.clone().unwrap_or_else(|| GitRef::Branch("HEAD".to_owned())),
                            },
                            _ => Source::Registry(
                                source
                                    .registry_index
                                    .as_deref()
                                    .unwrap_or_else(|| source.registry.as_deref().unwrap_or(CRATES_IO))
                                    .into(),
                            ),
                        };
                        selected
                            && CargoId::parse(&patch.key).is_some_and(|id| {
                                id.matches_source(
                                    &original,
                                    self.registries,
                                    self.root.unwrap_or_else(|| Path::new("")),
                                )
                            })
                    }
                };
                applies.then_some((origin, patch))
            });
        let path = patch
            .and_then(|(origin, patch)| {
                let dir = if origin == 0 {
                    Path::new("")
                } else {
                    &self.workspace_dir
                };
                patch.dep.path.as_deref().map(|path| rooted(dir, path))
            })
            .or(path)?;
        let path = match super::lexical(self.root?, &path) {
            Ok(name) => name,
            Err(dir) => match self.spelled.binary_search_by(|(at, _)| at.cmp(&dir)) {
                Ok(at) => self.spelled[at].1.clone(),
                // Each context with a root names each such directory of its manifests. A directory with no name stays outside.
                Err(_) => crate::sys::fs::slashed(&dir),
            },
        };
        let at = self.members.binary_search_by(|member| member.dir.cmp(&path)).ok()?;
        let member = &self.members[at];
        if !self.workspace_dir.as_os_str().is_empty() && !Path::new(&member.dir).starts_with(&self.workspace_dir) {
            return None;
        }
        if let Some((_, patch)) = patch {
            if patch.replace.is_some()
                && !CargoId::parse(&patch.key).is_some_and(|id| id.selects(&member.name, &member.version))
            {
                return None;
            }
            let mut requirements = source.version.iter().chain(&patch.dep.version);
            if !requirements.all(|text| VersionReq::parse(text).is_ok_and(|wanted| wanted.matches(&member.version))) {
                return None;
            }
        }
        Some(member)
    }
}

/// The requirement and source of a dependency that is not a member. `path` is its path from the root.
fn requirement(
    cx: &Cx<'_>,
    dep: &CargoDep,
    package: &str,
    path: Option<String>,
    invalid: &impl Fn(String) -> Failure,
) -> Result<Requirement, Failure> {
    let source = match (&dep.git, path) {
        // Cargo builds a path dependency from its path, even when it also has a version.
        (_, Some(path)) => Source::Path(path),
        (Some((url, reference)), None) => Source::Git {
            url: url.clone(),
            reference: reference.clone().unwrap_or_else(|| GitRef::Branch("HEAD".to_owned())),
        },
        (None, None) if dep.version.is_some() => match (&dep.registry, &dep.registry_index) {
            (Some(_), Some(_)) => {
                let message = format!("dependency `{}` names both `registry` and `registry-index`", dep.name);
                return Err(invalid(message));
            }
            (Some(registry), None) => Source::Registry(registry.as_str().into()),
            (None, Some(url)) => indexed(url),
            (None, None) => Source::Registry(CRATES_IO.into()),
        },
        (None, None) => {
            return Err(invalid(format!(
                "dependency `{}` has no version and no source",
                dep.name
            )));
        }
    };
    let version = (dep.version.as_ref())
        .map(|text| VersionReq::parse(text).map_err(|error| invalid(format!("`{text}`: {error}"))))
        .transpose()?;
    Ok(Requirement {
        name: cx.intern(package)?,
        version,
        source,
        shared: false,
        features: Vec::new(),
        default_features: None,
    })
}

/// Keep each optional `x/f` of a member as `dep:x/f` for export. The solver takes the individual effects
/// for third-party packages. A `dep:x` suppresses the implicit feature `x`. A weak `x?/f` never enables `x`.
fn features<S: AsRef<str>>(
    intern: impl Fn(&str) -> io::Result<Sym>,
    optional_deps: &[&str],
    declared_features: &[(S, Vec<S>)],
    member: bool,
) -> io::Result<Vec<Feature>> {
    let named = |name: &str| {
        (declared_features.iter()).any(|(_, items)| {
            items
                .iter()
                .any(|item| item.as_ref().strip_prefix("dep:") == Some(name))
        })
    };
    let declared = |name: &str| !named(name) || declared_features.iter().any(|(feature, _)| feature.as_ref() == name);
    let optional = |name: &str| optional_deps.contains(&name);
    let mut features = Vec::with_capacity(declared_features.len());
    for (name, items) in declared_features {
        let name = name.as_ref();
        let mut feature = Feature {
            name: intern(name)?,
            enables: Vec::with_capacity(items.len()),
        };
        let mut enable = |item: &str| -> io::Result<()> {
            let item = intern(item)?;
            if !feature.enables.contains(&item) {
                feature.enables.push(item);
            }
            Ok(())
        };
        for item in items.iter().map(AsRef::as_ref) {
            match item.split_once('/') {
                Some((dep, wanted)) => match dep.strip_suffix('?') {
                    Some(dep) => enable(&format!("{dep}/{wanted}"))?,
                    None if member && optional(dep) => enable(&format!("dep:{item}"))?,
                    None if optional(dep) => {
                        enable(&format!("dep:{dep}"))?;
                        enable(item)?;
                        // Cargo enables a feature once, so `x/f` in the feature `x` enables no more (axum `tokio`).
                        if declared(dep) && dep != name {
                            enable(&format!("{dep}?"))?;
                        }
                    }
                    None => enable(item)?,
                },
                None => enable(item)?,
            }
        }
        features.push(feature);
    }
    for &name in optional_deps.iter().filter(|name| !named(name)) {
        let implicit = intern(name)?;
        if !features.iter().any(|feature| feature.name == implicit) {
            features.push(Feature {
                name: implicit,
                enables: vec![intern(&format!("dep:{name}"))?],
            });
        }
    }
    Ok(features)
}

/// Why Cargo makes no summary of `record`, the rules of `Summary::new` and `build_feature_map` of the pinned Cargo, or
/// `None`. Cargo keeps such a version for its messages alone, so it is no candidate. A feature name is
/// ASCII in a crates.io record, even when a local manifest permits Unicode.
fn invalid(record: &index::Record<'_>) -> Option<String> {
    // Each dependency by its name in the manifest, and whether one of that name is optional.
    let mut deps: FastMap<&str, bool> = FastMap::default();
    for dep in &record.deps {
        if dep.optional && dep.kind.as_deref() == Some("dev") {
            return Some(format!("the optional dev dependency `{}`", dep.name));
        }
        *deps.entry(&*dep.name).or_default() |= dep.optional;
    }
    let declared = |name: &str| {
        record
            .features
            .binary_search_by(|(feature, _)| (**feature).cmp(name))
            .is_ok()
    };
    let explicit = |name: &str| {
        (record.features.iter()).any(|(_, items)| items.iter().any(|item| item.strip_prefix("dep:") == Some(name)))
    };
    // An optional dependency that no `dep:` names and no feature of its name declares has its implicit feature.
    let implicit = |name: &str| deps.get(name) == Some(&true) && !declared(name) && !explicit(name);
    let mut used: FastSet<&str> = FastSet::default();
    for (feature, items) in &record.features {
        if !(feature.is_ascii() && feature_name(feature)) {
            return Some(format!("the feature name `{feature}`"));
        }
        for item in items {
            let valid = match item.split_once('/') {
                Some((dep, wanted)) => {
                    let (dep, weak) = dep.strip_suffix('?').map_or((dep, false), |dep| (dep, true));
                    used.insert(dep);
                    !wanted.contains('/')
                        && !dep.starts_with("dep:")
                        && deps.get(dep).is_some_and(|&optional| optional || !weak)
                }
                None => match item.strip_prefix("dep:") {
                    Some(dep) => {
                        used.insert(dep);
                        deps.get(dep) == Some(&true)
                    }
                    None => declared(item) || implicit(item),
                },
            };
            if !valid {
                return Some(format!("the entry `{item}` of the feature `{feature}`"));
            }
        }
    }
    let unused = (record.deps.iter()).find(|dep| dep.optional && !used.contains(&*dep.name) && !implicit(&dep.name));
    unused.map(|dep| format!("the optional dependency `{}`, which no feature names", dep.name))
}

/// Dependency artifact needs from an index line or `Cargo.toml` (RFC 3028). Kinds are `bin`,
/// `bin:<name>`, `cdylib`, or `staticlib`. Includes the artifact target, where `target` means the build target, and
/// whether the dependency also links the library. [`Unread::Unsupported`] names what `Artifact::parse` of Cargo refuses.
fn artifacts(
    intern: &impl Fn(&str) -> io::Result<Sym>,
    kinds: &[impl AsRef<str>],
    target: Option<&str>,
    lib: bool,
) -> Result<Artifacts, Unread> {
    let mut selected: Vec<(CrateKind, Option<Sym>)> = Vec::with_capacity(kinds.len());
    for kind in kinds.iter().map(AsRef::as_ref) {
        let entry = match (kind, kind.strip_prefix("bin:")) {
            ("bin", _) => (CrateKind::Bin, None),
            ("cdylib", _) => (CrateKind::Cdylib, None),
            ("staticlib", _) => (CrateKind::Staticlib, None),
            (_, Some(name)) => (CrateKind::Bin, Some(intern(name)?)),
            _ => return Err(Unread::Unsupported(format!("the artifact `{kind}`"))),
        };
        if selected.contains(&entry) {
            return Err(Unread::Unsupported(format!("the artifact `{kind}` twice")));
        }
        selected.push(entry);
    }
    let named = selected
        .iter()
        .any(|&(kind, name)| kind == CrateKind::Bin && name.is_some());
    if named && selected.contains(&(CrateKind::Bin, None)) {
        return Err(Unread::Unsupported(
            "the artifacts `bin` and `bin:<name>` together".to_owned(),
        ));
    }
    if selected.is_empty() {
        return Err(Unread::Unsupported("an artifact dependency with no kind".to_owned()));
    }
    Ok(Artifacts {
        kinds: selected,
        target: target.map(intern).transpose()?,
        lib,
    })
}

/// Why a version of an index, or an artifact dependency, gives no lowering.
pub(crate) enum Unread {
    /// What subrosa cannot state, which makes the version unsupported.
    Unsupported(String),
    /// The names cannot take a name of it.
    Names(io::Error),
}

impl From<String> for Unread {
    fn from(why: String) -> Self {
        Self::Unsupported(why)
    }
}

impl From<io::Error> for Unread {
    fn from(error: io::Error) -> Self {
        Self::Names(error)
    }
}

/// The URL of the git index of crates.io, which the index of another registry writes for a dependency from crates.io.
const CRATES_IO_INDEX: &str = "https://github.com/rust-lang/crates.io-index";

/// A dependency source whose registry uses an index URL. Uses `crates-io` for a crates.io index. Otherwise, uses the
/// URL in root `[registries]` form. A resolve takes the registry of `[registries]` at that URL.
fn indexed(url: &str) -> Source {
    let url = match Location::parse(url) {
        Location::Url(url) => url,
        Location::Dir(_) => url.to_owned(),
    };
    match url.as_str() {
        CRATES_IO_INDEX | CRATES_IO_SPARSE => Source::Registry(CRATES_IO.into()),
        _ => Source::Registry(url.into()),
    }
}

/// Edges and features for one version in `registry`'s index. Lowers each dependency as a
/// dependency package does. Uses native feature semantics.
///
/// # Errors
///
/// [`Unread::Unsupported`] names what subrosa cannot state, which makes the version unsupported. [`Unread::Names`] is
/// a refusal of the names.
pub(crate) fn published(
    intern: impl Fn(&str) -> io::Result<Sym>,
    registry: &str,
    record: &index::Record<'_>,
) -> Result<(Vec<Dep>, Vec<Feature>), Unread> {
    if let Some(reason) = invalid(record) {
        return Err(Unread::Unsupported(reason));
    }
    let mut deps = Vec::with_capacity(record.deps.len());
    for dep in &record.deps {
        let name = &dep.name;
        // Cargo reads `bindep_target` and `lib` only with `artifact`.
        let artifact = (dep.artifact.as_deref())
            .map(|kinds| artifacts(&intern, kinds, dep.bindep_target.as_deref(), dep.lib))
            .transpose()
            .map_err(|unread| match unread {
                Unread::Unsupported(why) => Unread::Unsupported(format!("{why} of `{name}`")),
                names => names,
            })?;
        let class = match dep.kind.as_deref() {
            None | Some("normal") => DepClass::Normal,
            Some("build") => DepClass::Build,
            Some("dev") => DepClass::Test,
            Some(kind) => return Err(Unread::Unsupported(format!("the dependency kind `{kind}` of `{name}`"))),
        };
        let version = VersionReq::parse(&dep.req).map_err(|_| format!("the requirement `{}` of `{name}`", dep.req))?;
        let when = dep
            .target
            .as_deref()
            .map(|target| {
                let condition = Condition::parse(target).map_err(|_| format!("the target `{target}` of `{name}`"))?;
                Ok::<_, String>(Box::new(super::DependencyTarget {
                    key: target.to_owned(),
                    condition,
                }))
            })
            .transpose()?;
        let source = match dep.registry.as_deref() {
            None => Source::Registry(registry.into()),
            Some(url) => indexed(url),
        };
        // Old entries of crates.io ask for the feature "", which Cargo drops.
        let spec = DepSpec {
            features: (dep.features.iter())
                .filter(|feature| !feature.is_empty())
                .map(|feature| intern(feature))
                .collect::<io::Result<_>>()?,
            default_features: dep.default_features,
            optional: dep.optional,
            when,
            artifact: artifact.map(Box::new),
            ..DepSpec::default()
        };
        let written = Requirement {
            name: intern(dep.package.as_deref().unwrap_or(name))?,
            version: Some(version),
            source,
            shared: false,
            features: Vec::new(),
            default_features: None,
        };
        deps.push(Dep {
            name: intern(name)?,
            class,
            krate: None,
            target: Target::External(Box::new(written)),
            spec: (spec != DepSpec::default()).then(|| Box::new(spec)),
        });
    }
    let optional: Vec<&str> = (record.deps.iter())
        .filter(|dep| dep.optional)
        .map(|dep| &*dep.name)
        .collect();
    Ok((deps, features(&intern, &optional, &record.features, false)?))
}

/// A dependency package, read from its `Cargo.toml`. Keyed by the root and the directory relative to
/// it. Its source never changes, so the state file keeps the package.
#[derive(Debug)]
pub(crate) struct Dependency;

impl Query for Dependency {
    const NAME: &'static str = "Dependency";
    type Key = (Arc<Path>, PathBuf);
    type Value = Package;

    async fn compute(cx: &mut Cx<'_>, (root, relative): &(Arc<Path>, PathBuf)) -> Result<Package, Failure> {
        let manifest = load(cx, root, relative).await?;
        let above = inherited(cx, root, relative, &manifest).await?;
        let context = Context {
            workspace: manifest
                .workspace
                .as_ref()
                .or_else(|| above.as_ref().map(|(_, workspace)| workspace)),
            workspace_dir: above.as_ref().map_or_else(|| relative.clone(), |(dir, _)| dir.clone()),
            root: Some(root),
            ..Context::default()
        };
        package(cx, &manifest, &root.join(relative), relative, &context).await
    }
}

/// The workspace above the dependency package of `manifest` at `relative` under `root` that the package inherits
/// from, with its directory. Inherited workspaces follow Cargo discovery. Uses the package's own `[workspace]`,
/// otherwise the nearest enclosing `Cargo.toml` with a non-excluding workspace. The search reads nothing for another.
async fn inherited(
    cx: &mut Cx<'_>,
    root: &Path,
    relative: &Path,
    manifest: &CargoManifest,
) -> Result<Option<(PathBuf, CargoWorkspace)>, Failure> {
    match inherits(manifest) && manifest.workspace.is_none() {
        true => workspace_above(cx, root, relative, None).await,
        false => Ok(None),
    }
}

/// The directory of the workspace that a dependency package inherits from, relative to the root. [`Dependency`] reads
/// the `Cargo.toml` of that directory. `None` for a package that inherits nothing, or that holds its own
/// `[workspace]`. Keyed as [`Dependency`]. The private copy of `sr import --check` takes that directory.
#[derive(Debug)]
pub(crate) struct DependencyWorkspace;

impl Query for DependencyWorkspace {
    const NAME: &'static str = "DependencyWorkspace";
    type Key = (Arc<Path>, PathBuf);
    type Value = Option<PathBuf>;

    async fn compute(cx: &mut Cx<'_>, (root, relative): &(Arc<Path>, PathBuf)) -> Result<Option<PathBuf>, Failure> {
        let manifest = load(cx, root, relative).await?;
        Ok(inherited(cx, root, relative, &manifest).await?.map(|(dir, _)| dir))
    }
}

/// The tree package at `relative` under `store`. Lowers its `Cargo.toml` as a published
/// package without a workspace. Inherited keys cause SR1017. Reads no file above the tree. A path dependency of a
/// registry package is a dependency on the registry, as Cargo reads one that an old Cargo published. A git revision's
/// tree package lowers within the tree top. It finds its Cargo workspace no higher than that top and path
/// dependencies inside the tree. `None` when the store holds no tree there. A path dependency outside the tree of a
/// git revision is SR1003.
pub(crate) async fn stored(cx: &mut Cx<'_>, store: &Path, relative: &Path) -> Result<Option<Package>, Failure> {
    let dir = store.join(relative);
    crate::store::Store::new(store.to_path_buf()).hold(relative);
    let Some(bytes) = cx.read(&dir.join("Cargo.toml")).await? else {
        return Ok(None);
    };
    cx.parsed(bytes.len());
    let mut manifest = read(relative, &bytes)?;
    let top = crate::store::git_tree_of(&relative.to_string_lossy().replace('\\', "/")).map(PathBuf::from);
    // Registry-package path dependencies retain the package source (Cargo 3960fa69b, `to_dependency_source_id`).
    if top.is_none() {
        for dep in &mut manifest.deps {
            if dep.path.take().is_some() {
                dep.version.get_or_insert_with(|| "*".to_owned());
            }
        }
    }
    let above = match (&top, inherits(&manifest) && manifest.workspace.is_none()) {
        (Some(top), true) => workspace_above(cx, store, relative, Some(top)).await?,
        _ => None,
    };
    let context = Context {
        workspace: manifest
            .workspace
            .as_ref()
            .or_else(|| above.as_ref().map(|(_, workspace)| workspace)),
        workspace_dir: above
            .as_ref()
            .map_or_else(|| relative.to_path_buf(), |(dir, _)| dir.clone()),
        ..Context::default()
    };
    let package = package(cx, &manifest, &dir, relative, &context).await?;
    let inside = |path: &str| top.as_ref().is_some_and(|top| Path::new(path).starts_with(top));
    let path = (package.deps.iter()).find(|dep| {
        matches!(&dep.target, Target::External(written) if matches!(&written.source, Source::Path(path) if !inside(path)))
    });
    if let Some(dep) = path {
        let file = display(relative, "Cargo.toml");
        let name = cx.names().read().text(dep.name).to_owned();
        let message = format!("`{file}`: `{name}` is a path dependency outside the tree of its git revision");
        return Err(vec![Diagnostic::error("SR1003", message)]);
    }
    Ok(Some(package))
}

/// The directory of the Cargo workspace above the package at `dir` of `store`, in the tree `top` of its git revision.
/// `None` for a package that is its own workspace. A build reads no manifest above a package that inherits nothing, so
/// one that does not parse names no workspace.
pub(crate) async fn git_workspace(
    cx: &mut Cx<'_>,
    store: &Path,
    dir: &str,
    top: &str,
) -> Result<Option<String>, Failure> {
    let dir = Path::new(dir);
    if load(cx, store, dir).await?.workspace.is_some() {
        return Ok(None);
    }
    let above = workspace_above(cx, store, dir, Some(Path::new(top))).await;
    Ok(above
        .unwrap_or_default()
        .map(|(above, _)| crate::sys::fs::slashed(&above)))
}

/// Whether `manifest` inherits a field, `publish`, `readme`, a dependency, or its lints from a workspace.
fn inherits(manifest: &CargoManifest) -> bool {
    let package = manifest.package.as_ref();
    package.is_some_and(|package| {
        (package.fields.iter()).any(|(_, field)| matches!(field, Field::Inherited))
            || matches!(package.publish, Some(Field::Inherited))
            || matches!(package.readme, Some(Field::Inherited))
    }) || manifest.deps.iter().any(|dep| dep.workspace)
        || matches!(manifest.lints, Some(Field::Inherited))
}

/// The nearest non-excluding workspace above the package at `relative` under `root`, with its directory relative to
/// `root`. Uses Cargo's workspace search. Stops at `top` under `root` when given. `None` with no such `Cargo.toml`.
pub(super) async fn workspace_above(
    cx: &mut Cx<'_>,
    root: &Path,
    relative: &Path,
    top: Option<&Path>,
) -> Result<Option<(PathBuf, CargoWorkspace)>, Failure> {
    // Keep the store path intact. A symlink before `..` can change which tree it names.
    let dir = match top {
        Some(_) => root.join(crate::sys::fs::normal(relative)),
        None => crate::sys::fs::normal(&root.join(relative)),
    };
    let top = top.map(|top| root.join(top));
    for (up, above) in dir.ancestors().skip(1).enumerate() {
        if top.as_ref().is_some_and(|top| !above.starts_with(top)) {
            break;
        }
        let Some(bytes) = cx.read(&above.join("Cargo.toml")).await? else {
            continue;
        };
        cx.parsed(bytes.len());
        let Some(workspace) = read(above, &bytes)?.workspace else {
            continue;
        };
        let inside = dir
            .strip_prefix(above)
            .unwrap_or(&dir)
            .to_string_lossy()
            .replace('\\', "/");
        if !workspace.excludes(&inside) {
            let found = rooted(relative, &"../".repeat(up + 1));
            return Ok(Some((PathBuf::from(found), workspace)));
        }
    }
    Ok(None)
}

/// Reads the `Cargo.toml` in `relative` under `root`.
///
/// # Errors
///
/// SR1001 when it does not exist or is not valid TOML. SR1003 for a value of the wrong type.
pub(super) async fn load(cx: &mut Cx<'_>, root: &Path, relative: &Path) -> Result<CargoManifest, Failure> {
    let Some(bytes) = cx.read(&root.join(relative).join("Cargo.toml")).await? else {
        let file = display(relative, "Cargo.toml");
        return Err(vec![Diagnostic::error("SR1001", format!("`{file}` does not exist"))]);
    };
    cx.parsed(bytes.len());
    read(relative, &bytes)
}

#[cfg(test)]
mod tests;
