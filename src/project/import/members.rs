//! The members of a Cargo workspace that the import translates.

use super::Converted;
use crate::{
    diagnostic::Diagnostic,
    engine::{Cx, Failure, Query, inputs::DirEntries},
    format::toml::edit::Comments,
    project::{
        Crate, CrateKind, Inside, Package,
        cargo::{self, CargoManifest, Context, load},
        discover::display,
        rooted,
    },
    sys::fs::EntryKind,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The packages that the import takes at an absolute root: each member of the Cargo workspace, and the package of
/// `cargo fuzz init` at `fuzz/` that is the root of its own workspace. Each has its directory
/// (relative to the root) and its package name, sorted by directory. Member globs select directories with a
/// `Cargo.toml`. As in Cargo, `exclude` removes directories under an entry, except explicit members. Path dependencies
/// inside the root are also members. A lone package is its own member, and its path dependencies stay outside.
/// The second result gives the default package names when import must write a selection.
#[derive(Debug)]
pub(in crate::project) struct CargoMembers;

impl Query for CargoMembers {
    const NAME: &'static str = "CargoMembers";
    type Key = PathBuf;
    type Value = (Vec<cargo::Member>, Option<Vec<String>>);

    async fn compute(cx: &mut Cx<'_>, root: &PathBuf) -> Result<Self::Value, Failure> {
        let manifest = load(cx, root, Path::new("")).await?;
        let workspace = manifest.workspace.as_ref();
        let excluded = |dir: &str| workspace.is_some_and(|workspace| workspace.excludes(dir));
        let mut queue: Vec<String> = Vec::new();
        if manifest.package.is_some() {
            queue.push(String::new());
        }
        // `translate` reports each member pattern that leaves the root.
        for pattern in workspace.iter().flat_map(|workspace| &workspace.members) {
            if outside(pattern) {
                continue;
            }
            for dir in expand(cx, root, pattern).await? {
                if !excluded(&dir) {
                    queue.push(dir);
                }
            }
        }
        let mut members = BTreeMap::new();
        while let Some(dir) = queue.pop() {
            if members.contains_key(&dir) {
                continue;
            }
            let member = load(cx, root, Path::new(&dir)).await?;
            let Some(package) = &member.package else {
                continue;
            };
            let paths = (member.deps.iter())
                .filter_map(|dep| cargo::path_of(dep, cargo::shared(dep, workspace), (Path::new(&dir), Path::new(""))));
            for path in paths {
                let path = crate::project::inside(cx, root, &path).await?;
                if workspace.is_some() && !outside(&path) && !excluded(&path) {
                    queue.push(path);
                }
            }
            let version = package.version(workspace, &display(Path::new(&dir), "Cargo.toml"))?;
            members.insert(dir, (package.name.clone(), version));
        }
        // The package of `cargo fuzz init` joins the import also as the root of its own workspace.
        // A manifest there that does not parse is no member of Cargo, so the import leaves it out.
        let fuzz = match members.contains_key(FUZZ) {
            true => None,
            false => cx.read(&root.join(FUZZ).join("Cargo.toml")).await?,
        };
        let fuzz = fuzz
            .and_then(|bytes| cargo::read(Path::new(FUZZ), &bytes).ok())
            .filter(|fuzz| apart(&manifest, FUZZ, fuzz));
        let defaults = if let Some(patterns) = workspace.and_then(|workspace| workspace.default_members.as_ref()) {
            Some(default_names(cx, root, patterns, &members).await?)
        } else if let Some(package) = manifest
            .package
            .as_ref()
            .filter(|_| members.len() > 1 || fuzz.is_some())
        {
            Some(vec![package.name.clone()])
        } else {
            fuzz.as_ref()
                .map(|_| members.values().map(|(name, _)| name.clone()).collect())
        };
        if let Some(fuzz) = fuzz
            && let Some(package) = &fuzz.package
        {
            let version = package.version(fuzz.workspace.as_ref(), &display(Path::new(FUZZ), "Cargo.toml"))?;
            members.insert(FUZZ.to_owned(), (package.name.clone(), version));
        }
        let members = members
            .into_iter()
            .map(|(dir, (name, version))| cargo::Member { dir, name, version })
            .collect();
        Ok((members, defaults))
    }
}

/// Resolves Cargo's default member directories to the names that native commands select.
async fn default_names(
    cx: &mut Cx<'_>,
    root: &Path,
    patterns: &[String],
    members: &BTreeMap<String, (String, crate::format::semver::Version)>,
) -> Result<Vec<String>, Failure> {
    let mut defaults = Vec::new();
    for pattern in patterns {
        if outside(pattern) || pattern.contains(['[', ']', '\\']) || pattern.contains("**") {
            return Err(vec![
                Diagnostic::error(
                    "SR3002",
                    format!("cannot import the `default-members` pattern `{pattern}`"),
                )
                .help("list the selected member directories in `workspace.default-members`"),
            ]);
        }
        let found = expand(cx, root, pattern).await?;
        if found.is_empty() {
            return Err(vec![Diagnostic::error(
                "SR1011",
                format!("`default-members` selects no package at `{pattern}`"),
            )]);
        }
        for dir in found {
            if let Some((name, _)) = members.get(&dir) {
                defaults.push(name.clone());
            } else if !dir.is_empty() {
                return Err(vec![Diagnostic::error(
                    "SR1011",
                    format!("`{dir}` in `default-members` is outside the workspace membership"),
                )]);
            }
        }
    }
    defaults.sort();
    defaults.dedup();
    Ok(defaults)
}

/// The directory of the package of `cargo fuzz init`, and the domain of that package when it is the root of its own
/// workspace.
pub(crate) const FUZZ: &str = "fuzz";

/// Whether the package of `manifest` at `dir` is the package of `cargo fuzz init` that is the root of its own workspace:
/// it declares `[workspace]`, or the root manifest `root` declares none or excludes it.
pub(super) fn apart(root: &CargoManifest, dir: &str, manifest: &CargoManifest) -> bool {
    dir == FUZZ
        && manifest.package.as_ref().is_some_and(cargo::CargoPackage::fuzz)
        && (manifest.workspace.is_some() || root.workspace.as_ref().is_none_or(|workspace| workspace.excludes(dir)))
}

/// Why the import leaves out a root table of the package of `cargo fuzz init` that is the root of its own workspace.
/// A native root table covers each domain.
pub(super) const APART: &str = "the import takes the `[workspace]` of the package of cargo-fuzz as the domain `fuzz`, and its \
                     `[profile.release]` as `[profile.fuzz]`, and no other root table";

/// Whether a path from the root leaves it, after `rooted`.
pub(super) fn outside(path: &str) -> bool {
    let path = rooted(Path::new(""), path);
    path.starts_with("..") || Path::new(&path).has_root()
}

/// The directories that the Cargo glob `pattern` selects under `root`, each with a `Cargo.toml`. A segment matches
/// with `*` and `?`.
async fn expand(cx: &mut Cx<'_>, root: &Path, pattern: &str) -> Result<Vec<String>, Failure> {
    let mut dirs = vec![String::new()];
    for segment in pattern.split('/') {
        let mut next = Vec::new();
        for dir in dirs {
            if !segment.contains(['*', '?']) {
                next.push(rooted(Path::new(&dir), segment));
                continue;
            }
            let entries = cx.get::<DirEntries>(&root.join(&dir)).await?;
            for entry in entries.iter().flatten() {
                // Cargo takes no directory whose name is not UTF-8 as a member, and neither does the import.
                let Some(name) = entry.name.to_str() else {
                    continue;
                };
                if entry.kind == EntryKind::Dir && !name.starts_with('.') && glob(segment, name) {
                    next.push(rooted(Path::new(&dir), name));
                }
            }
        }
        dirs = next;
    }
    let mut found = Vec::new();
    for dir in dirs {
        let entries = cx.get::<DirEntries>(&root.join(&dir)).await?;
        if entries
            .iter()
            .flatten()
            .any(|entry| entry.kind == EntryKind::File && entry.name == "Cargo.toml")
        {
            found.push(dir);
        }
    }
    Ok(found)
}

/// Whether `name` matches the glob segment `pattern`: `*` matches any run of characters, and `?` matches one.
pub(super) fn glob(pattern: &str, name: &str) -> bool {
    if !pattern.contains('?') {
        return crate::project::glob(pattern, name);
    }
    let (mut pattern, mut name) = (pattern.chars(), name.chars());
    let (mut star, mut resume) = (None, name.clone());
    while !name.as_str().is_empty() {
        match pattern.next() {
            Some('*') => {
                star = Some(pattern.clone());
                resume = name.clone();
            }
            Some(ch) if ch == '?' || name.as_str().starts_with(ch) => {
                name.next();
            }
            _ => {
                let Some(after) = &star else { return false };
                pattern = after.clone();
                resume.next();
                name = resume.clone();
            }
        }
    }
    pattern.all(|ch| ch == '*')
}

/// A Cargo workspace member at an absolute root, lowered as a first-party package. Fields inherit from
/// the workspace. Path dependencies on members name them. The key holds the directory of the member, and the path of the
/// configuration file of the root that Cargo reads ([`walk`](super::walk::walk)). Its `[patch]` goes over that of the root manifest.
/// The package of `cargo fuzz init` that is the root of its own workspace takes its own `[workspace]` and its own
/// `[patch]` instead, as Cargo does.
#[derive(Debug)]
pub(in crate::project) struct CargoMember;

impl Query for CargoMember {
    const NAME: &'static str = "CargoMember";
    type Key = (PathBuf, String, Option<String>);
    type Value = Package;

    async fn compute(
        cx: &mut Cx<'_>,
        (root, dir, config): &(PathBuf, String, Option<String>),
    ) -> Result<Package, Failure> {
        let root_manifest = load(cx, root, Path::new("")).await?;
        let members = cx.get::<CargoMembers>(root).await?;
        let manifest = load(cx, root, Path::new(dir)).await?;
        let config = match config {
            Some(file) => {
                let bytes = cx.read(&root.join(file)).await?;
                cargo::config_tables(file, bytes.as_deref().map_or(&[][..], |bytes| &bytes[..]))?
            }
            None => CargoManifest::default(),
        };
        let own = apart(&root_manifest, dir, &manifest);
        let holder = if own { &manifest } else { &root_manifest };
        let mut spelled = Vec::new();
        for dir in cargo::absolute(root, [&manifest, holder, &config]) {
            let name = cx.get::<Inside>(&(Arc::from(root.as_path()), dir.clone())).await?;
            spelled.push((dir, (*name).clone()));
        }
        let context = Context {
            workspace: holder.workspace.as_ref(),
            workspace_dir: PathBuf::from(if own { dir.as_str() } else { "" }),
            members: &members.0,
            patches: [&config.patches, &holder.patches],
            registries: &config.registries,
            root: Some(root),
            spelled: &spelled,
        };
        cargo::package(cx, &manifest, &root.join(dir), Path::new(dir), &context).await
    }
}

/// What one member gives the import: its directory, its manifest, its package as Cargo lowers it, and the crates
/// that native discovery finds in it.
pub(super) struct Member<'m> {
    pub(super) dir: &'m str,
    pub(super) manifest: &'m CargoManifest,
    pub(super) package: &'m Package,
    /// The kinds that Cargo discovers, when not each kind.
    pub(super) discover: Option<&'m [CrateKind]>,
    /// Whether it keeps the test layout of Cargo.
    pub(super) cargo_tests: bool,
    pub(super) native: &'m [Crate],
    /// Each of its test crates whose trybuild tests become `ui` crates.
    pub(super) converted: &'m [Converted],
    /// The comments of its `Cargo.toml`, which the import carries into its `subrosa.toml`.
    pub(super) comments: &'m Comments,
}
