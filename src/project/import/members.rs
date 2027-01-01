//! The members of a Cargo workspace that the import translates.

use super::Converted;
use crate::{
    diagnostic::Diagnostic,
    engine::{
        Cx, Failure, Query,
        inputs::{DirEntries, PathKind, followed},
    },
    format::{state::persist, toml::edit::Comments},
    project::{
        Crate, CrateKind, Inside, Package,
        cargo::{self, CargoManifest, Context, Shared, load},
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

// Expand a Cargo workspace in declaration order. A path can occur under several patterns.
async fn listed(cx: &mut Cx<'_>, root: &Path, workspace: &cargo::CargoWorkspace) -> Result<Vec<String>, Failure> {
    let mut queue = Vec::new();
    // A partial workspace cannot answer a workspace build.
    for pattern in &workspace.members {
        if outside(pattern) {
            return Err(vec![
                Diagnostic::error(
                    "SR1011",
                    format!("the Cargo workspace member `{pattern}` is outside the directory of its workspace"),
                )
                .help(
                    "build this workspace with Cargo. It can use the packages of an imported workspace, because the import \
                     keeps each `Cargo.toml`",
                ),
            ]);
        }
        let dirs = expand(cx, root, pattern).await?;
        if dirs.is_empty() {
            return Err(member_error(pattern, "the pattern matches no member path"));
        }
        for dir in dirs {
            if !workspace.excludes(&dir)
                && *cx.get::<PathKind>(&root.join(&dir)).await?
                    != Some(crate::engine::inputs::kind_value(EntryKind::File))
            {
                queue.push(dir);
            }
        }
    }
    Ok(queue)
}

/// The packages of one Cargo workspace in directory and discovery order.
#[derive(Debug)]
pub(in crate::project) struct Membership {
    /// A separate workspace joins this index after the walk.
    pub(in crate::project) members: Vec<cargo::Member>,
    pub(super) defaults: Option<Vec<String>>,
    /// Only members of this workspace have a first visit.
    pub(in crate::project) visits: Vec<String>,
}

impl Membership {
    /// A detached fuzz package belongs only to its own Cargo lock.
    pub(super) fn declared(&self) -> impl Iterator<Item = &cargo::Member> {
        self.members
            .iter()
            .filter(|member| member.dir != FUZZ || self.members.len() == self.visits.len())
    }
}

persist!(Membership {
    members,
    defaults,
    visits
});

/// Collect each Cargo member in a single walk.
#[derive(Debug)]
pub(in crate::project) struct CargoMembership;

impl Query for CargoMembership {
    const NAME: &'static str = "CargoMembership";
    type Key = PathBuf;
    type Value = Membership;

    async fn compute(cx: &mut Cx<'_>, root: &PathBuf) -> Result<Self::Value, Failure> {
        let manifest = load(cx, root, Path::new("")).await?;
        let workspace = manifest.workspace.as_ref();
        let mut queue: Vec<String> = Vec::new();
        if manifest.package.is_some() {
            queue.push(String::new());
        }
        if let Some(workspace) = workspace {
            queue.extend(listed(cx, root, workspace).await?.into_iter().rev());
        }
        let mut members = BTreeMap::new();
        let mut visits = Vec::new();
        while let Some(dir) = queue.pop() {
            if members.contains_key(&dir) {
                continue;
            }
            let loaded;
            let member = if dir.is_empty() {
                &manifest
            } else {
                loaded = load(cx, root, Path::new(&dir)).await?;
                &loaded
            };
            let Some(package) = &member.package else {
                if dir.is_empty() {
                    continue;
                }
                return Err(member_error(&dir, "the member manifest has no package"));
            };
            if !dir.is_empty() && (dir.starts_with('!') || !crate::project::manifest::relative(&dir, false)) {
                return Err(member_error(
                    &dir,
                    "the native manifest cannot represent this member path",
                ));
            }
            if let Some(workspace) = workspace {
                let mut paths = Vec::new();
                for dep in &member.deps {
                    let shared = cargo::shared(dep, Some(workspace));
                    if let Some(path) = cargo::path_of(dep, shared, (Path::new(&dir), Path::new(""))) {
                        paths.push((dep.platform.as_ref().map(|(text, _)| text), dep.class, &dep.name, path));
                    }
                }
                paths.sort_unstable();
                for (_, _, _, path) in paths.into_iter().rev() {
                    let path = crate::project::inside(cx, root, &path).await?;
                    if !outside(&path) && !workspace.excludes(&path) {
                        queue.push(path);
                    }
                }
            }
            let version = package.version(workspace, &display(Path::new(&dir), "Cargo.toml"))?;
            visits.push(dir.clone());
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
        Ok(Membership {
            members,
            defaults,
            visits,
        })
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
        if outside(pattern) {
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
pub(in crate::project) fn apart(root: &CargoManifest, dir: &str, manifest: &CargoManifest) -> bool {
    dir == FUZZ
        && manifest.package.as_ref().is_some_and(cargo::CargoPackage::fuzz)
        && (manifest.workspace.is_some() || root.workspace.as_ref().is_none_or(|workspace| workspace.excludes(dir)))
}

/// Why the import leaves out a root table of the package of `cargo fuzz init` that is the root of its own workspace.
pub(super) const APART: &str = "the import takes the `[workspace]` of the package of cargo-fuzz as the domain `fuzz`, and its \
                     `[profile.release]` as `[profile.fuzz]`, and scopes its patches to that domain";

/// Whether a path from the root leaves it, after `rooted`.
pub(super) fn outside(path: &str) -> bool {
    let path = rooted(Path::new(""), path);
    Path::new(&path).starts_with("..") || Path::new(&path).has_root()
}

fn member_error(pattern: &str, why: &str) -> Failure {
    vec![
        Diagnostic::error(
            "SR1011",
            format!("cannot select Cargo workspace members with `{pattern}`: {why}"),
        )
        .help("check the member paths in Cargo.toml"),
    ]
}

/// Expands Cargo member patterns before the importer loads their manifests.
/// A recursive segment visits at most 64 directory levels. A cycle or a deeper tree fails the import.
async fn expand(cx: &mut Cx<'_>, root: &Path, pattern: &str) -> Result<Vec<String>, Failure> {
    let mut dirs = vec![String::new()];
    let mut segments = pattern.split('/').peekable();
    while let Some(segment) = segments.next() {
        let last = segments.peek().is_none();
        if segment == "**" {
            let mut next = Vec::new();
            let mut work: Vec<_> = dirs.into_iter().map(|dir| (dir, 0)).collect();
            while let Some((dir, depth)) = work.pop() {
                if depth > 64 {
                    return Err(member_error(
                        pattern,
                        "a recursive member path exceeds 64 directory levels",
                    ));
                }
                if !last || depth != 0 {
                    next.push(dir.clone());
                }
                let path = root.join(&dir);
                let entries = cx.get::<DirEntries>(&path).await?;
                for entry in entries.iter().flatten() {
                    if followed(cx, &path, entry).await? != EntryKind::Dir {
                        continue;
                    }
                    let name = entry
                        .name
                        .to_str()
                        .ok_or_else(|| member_error(pattern, "a directory name is not UTF-8"))?;
                    work.push((rooted(Path::new(&dir), name), depth + 1));
                }
            }
            dirs = next;
            continue;
        }
        if segment.contains("**") || segment.contains('\\') || !valid_classes(segment) {
            return Err(member_error(pattern, "invalid glob segment"));
        }
        let wildcard = segment.contains(['*', '?', '[']);
        let mut next = Vec::new();
        for dir in dirs {
            if !wildcard {
                let path = rooted(Path::new(&dir), segment);
                if cx.get::<PathKind>(&root.join(&path)).await?.is_some() {
                    next.push(path);
                }
                continue;
            }
            let at = root.join(&dir);
            let entries = cx.get::<DirEntries>(&at).await?;
            // A literal leading dot in a Cargo glob can also select the current and parent directories.
            if entries.is_some() && segment.starts_with('.') {
                for name in [".", ".."].into_iter().filter(|name| glob(segment, name)) {
                    let path = rooted(Path::new(&dir), name);
                    if outside(&path) {
                        return Err(member_error(
                            pattern,
                            "the pattern selects a path outside the workspace",
                        ));
                    }
                    next.push(path);
                }
            }
            for entry in entries.iter().flatten() {
                let Some(name) = entry.name.to_str().filter(|name| glob(segment, name)) else {
                    continue;
                };
                let kind = followed(cx, &at, entry).await?;
                if kind == EntryKind::Dir || (last && kind != EntryKind::File) {
                    next.push(rooted(Path::new(&dir), name));
                }
            }
        }
        dirs = next;
    }
    dirs.sort_unstable();
    dirs.dedup();
    Ok(dirs)
}

/// Splits a bracket class after its closing bracket. A leading `]` belongs to the class.
fn class(pattern: &str) -> Option<(&str, &str)> {
    let items = pattern.strip_prefix('!').unwrap_or(pattern);
    let mut chars = items.chars();
    chars.next()?;
    let (_, rest) = chars.as_str().split_once(']')?;
    Some((pattern.strip_suffix(rest)?.strip_suffix(']')?, rest))
}

fn valid_classes(mut pattern: &str) -> bool {
    while let Some((_, after)) = pattern.split_once('[') {
        let Some((_, rest)) = class(after) else { return false };
        pattern = rest;
    }
    true
}

fn in_class(items: &str, value: char) -> bool {
    let positive = items.strip_prefix('!');
    let mut chars = positive.unwrap_or(items).chars();
    let mut found = false;
    while let Some(start) = chars.next() {
        let mut range = chars.clone();
        if range.next() == Some('-')
            && let Some(end) = range.next()
        {
            found |= (start..=end).contains(&value);
            chars = range;
        } else {
            found |= start == value;
        }
    }
    found != positive.is_some()
}

/// Matches a single Cargo glob segment. A star can resume at each subsequent character.
pub(super) fn glob(pattern: &str, name: &str) -> bool {
    if !pattern.contains(['?', '[']) {
        return crate::project::glob(pattern, name);
    }
    let (mut pattern, mut name) = (pattern, name.chars());
    let (mut star, mut resume) = (None, name.clone());
    while let Some(value) = name.clone().next() {
        let mut tokens = pattern.chars();
        let after = match tokens.next() {
            Some('*') => {
                pattern = tokens.as_str();
                star = Some(pattern);
                resume = name.clone();
                continue;
            }
            Some('[') => class(tokens.as_str()).and_then(|(items, rest)| in_class(items, value).then_some(rest)),
            Some(ch) if ch == '?' || ch == value => Some(tokens.as_str()),
            _ => None,
        };
        if let Some(after) = after {
            pattern = after;
            name.next();
        } else {
            let Some(after) = star else { return false };
            resume.next();
            name = resume.clone();
            pattern = after;
        }
    }
    pattern.chars().all(|ch| ch == '*')
}

/// The tables of the root manifest that each member reads. All members share one parse of the root, and an edit of another
/// table there lowers no member again.
#[derive(Debug)]
pub(in crate::project) struct CargoShared;

impl Query for CargoShared {
    const NAME: &'static str = "CargoShared";
    type Key = PathBuf;
    type Value = Shared;

    async fn compute(cx: &mut Cx<'_>, root: &PathBuf) -> Result<Shared, Failure> {
        let CargoManifest { workspace, patches, .. } = load(cx, root, Path::new("")).await?;
        Ok(Shared(CargoManifest {
            workspace,
            patches,
            ..CargoManifest::default()
        }))
    }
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
        let root_manifest = &cx.get::<CargoShared>(root).await?.0;
        let members = cx.get::<CargoMembership>(root).await?;
        let manifest = load(cx, root, Path::new(dir)).await?;
        let config = match config {
            Some(file) => {
                let bytes = cx.read(&root.join(file)).await?;
                cargo::config_tables(file, bytes.as_deref().map_or(&[][..], |bytes| &bytes[..]))?
            }
            None => CargoManifest::default(),
        };
        let own = apart(root_manifest, dir, &manifest);
        let holder = if own { &manifest } else { root_manifest };
        let mut spelled = Vec::new();
        for dir in cargo::absolute(root, [&manifest, holder, &config]) {
            let name = cx.get::<Inside>(&(Arc::from(root.as_path()), dir.clone())).await?;
            spelled.push((dir, (*name).clone()));
        }
        let context = Context {
            workspace: holder.workspace.as_ref(),
            workspace_dir: PathBuf::from(if own { dir.as_str() } else { "" }),
            members: &members.members,
            patches: cargo::member_patches([&config.patches, &holder.patches]),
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
