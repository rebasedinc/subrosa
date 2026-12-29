//! The filesystem side of loading, as engine queries over the file ledger. It
//! finds the root, expands member patterns, and lists the crates that the
//! directory conventions of a package declare.
//! Membership reads one directory listing for each `*` and each
//! member. Thus a new member never causes a scan of the repository.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{Crate, CrateKind, Edition, Manifest, Role, Root, Source, fmt::Ignored, read::is_crate_name};
use crate::{
    diagnostic::Diagnostic,
    engine::{
        Cx, Engine, Failure, Query, Reads,
        inputs::{Candidate, DirEntries, EnvOs, FileDigest, Home, PathKind, RealPath, followed, has_entry},
        resource,
    },
    format::{gitignore, toml},
    model::Names,
    sys::{
        fs::{EntryKind, Paths, slashed},
        rt::{self, INPUT_BATCH},
    },
};

/// The root found from a starting directory, which must be absolute.
///
/// SR1010 when the nearest manifest is a `Cargo.toml`, SR1009 when the
/// enclosing workspace does not list the package, and SR1001 when no
/// `subrosa.toml` exists. A package below a `!` entry of the workspace is its
/// own root.
#[derive(Debug)]
pub(super) struct Discover;

impl Query for Discover {
    const NAME: &'static str = "Discover";
    type Key = PathBuf;
    type Value = Root;

    async fn compute(cx: &mut Cx<'_>, start: &PathBuf) -> Result<Root, Failure> {
        Self::locate(cx, start).await?.ok_or_else(|| {
            vec![Diagnostic::error(
                "SR1001",
                format!("no `subrosa.toml` in `{}` or any parent directory", start.display()),
            )]
        })
    }
}

impl Discover {
    /// An editor buffer can have no project. Propagate manifest errors separately from an absent root.
    pub(super) async fn locate(cx: &mut impl Reads, start: &Path) -> Result<Option<Root>, Failure> {
        let mut package: Option<&Path> = None;
        for dir in start.ancestors() {
            let manifest = dir.join(crate::MANIFEST);
            if cx.get::<FileDigest>(&manifest).await?.is_none() {
                // A Cargo project with no `subrosa.toml` is a trial. The commands that need native manifests refuse it
                // (SR1010).
                if package.is_none()
                    && cx.get::<FileDigest>(&dir.join("Cargo.toml")).await?.is_some()
                    && let Some((dir, workspace)) = (*cx.get::<CargoRoot>(&dir.to_path_buf()).await?).clone()
                {
                    let target = cx.get::<CargoTarget>(&(dir.clone(), start.to_path_buf())).await?;
                    let out = trial_out(&dir, &target);
                    // The lowering decides the shape of the root: a package with a fuzz crate becomes a workspace. A
                    // trial that has not lowered yet takes that of Cargo.
                    let native = out.join(super::TRIAL_NATIVE);
                    let workspace = match *cx.get::<FileDigest>(&native.join(crate::MANIFEST)).await? {
                        Some(_) => (*cx.get::<Shape>(&native).await?).is_some(),
                        None => workspace,
                    };
                    return Ok(Some(Root {
                        trial: Some(out.into()),
                        dir: dir.into(),
                        workspace,
                        deps: false,
                    }));
                }
                continue;
            }
            let Some(patterns) = &*cx.get::<Shape>(&dir.to_path_buf()).await? else {
                package.get_or_insert(dir);
                continue;
            };
            let root = Root {
                dir: dir.into(),
                workspace: true,
                trial: None,
                deps: false,
            };
            let Some(package) = package else {
                return Ok(Some(root));
            };
            let relative = package.strip_prefix(dir).unwrap_or(package);
            // A package below a `!` entry is a root of its own, as Cargo takes a package below an `exclude` entry.
            if bang_entry(patterns, relative).is_some() {
                break;
            }
            if takes(patterns, relative) {
                return Ok(Some(root));
            }
            return Err(vec![
                Diagnostic::error(
                    "SR1009",
                    format!(
                        "`{}` is inside the workspace at `{}` but is not one of its members",
                        package.display(),
                        dir.display()
                    ),
                )
                .help(format!(
                    "add `{}` to `members` in `{}`",
                    slashed(relative),
                    manifest.display()
                )),
            ]);
        }
        // The native files of a trial with no Cargo file beside them, such as a stage of a container that copies
        // only them, make the start directory the root of that trial.
        if package.is_none() {
            let target = cx
                .get::<CargoTarget>(&(start.to_path_buf(), start.to_path_buf()))
                .await?;
            let out = trial_out(start, &target);
            let native = out.join(super::TRIAL_NATIVE);
            if cx.get::<FileDigest>(&native.join(crate::MANIFEST)).await?.is_some() {
                return Ok(Some(Root {
                    workspace: (*cx.get::<Shape>(&native).await?).is_some(),
                    trial: Some(out.into()),
                    dir: start.into(),
                    deps: false,
                }));
            }
        }
        Ok(package.map(|dir| Root {
            dir: dir.into(),
            workspace: false,
            trial: None,
            deps: false,
        }))
    }
}

/// SR1010: the project at `dir` is a Cargo project with no `subrosa.toml`, and the command needs native manifests.
pub(crate) fn cargo_project(dir: &Path) -> Diagnostic {
    Diagnostic::error(
        "SR1010",
        format!("`{}` is a Cargo project with no `subrosa.toml`", dir.display()),
    )
    .help("run `sr import` to write native manifests beside the Cargo files")
}

/// The root of the Cargo workspace that holds the directory of the key, as Cargo finds it: the nearest directory with a
/// `Cargo.toml` that declares `[workspace]`, or else the nearest package, and whether it declares `[workspace]`. A
/// `Cargo.toml` that does not read as TOML counts as none. `None` with no `Cargo.toml`.
#[derive(Debug)]
pub(crate) struct CargoRoot;

impl Query for CargoRoot {
    const NAME: &'static str = "CargoRoot";
    type Key = PathBuf;
    type Value = Option<(PathBuf, bool)>;

    async fn compute(cx: &mut Cx<'_>, start: &PathBuf) -> Result<Option<(PathBuf, bool)>, Failure> {
        let mut package: Option<&Path> = None;
        for dir in start.ancestors() {
            let Some(bytes) = cx.read(&dir.join("Cargo.toml")).await? else {
                continue;
            };
            let workspace =
                toml::parse(&bytes).is_ok_and(|document| document.get(document.root(), "workspace").is_some());
            if workspace {
                if let Some(package) = package
                    && let Ok(relative) = package.strip_prefix(dir)
                    && super::cargo::read(dir, &bytes)?
                        .workspace
                        .is_some_and(|root| root.excludes(&slashed(relative)))
                {
                    return Ok(Some((package.to_path_buf(), false)));
                }
                return Ok(Some((dir.to_path_buf(), true)));
            }
            package.get_or_insert(dir);
        }
        Ok(package.map(|dir| (dir.to_path_buf(), false)))
    }
}

/// Cargo reads the first file that exists in each configuration directory.
pub(super) const CARGO_CONFIG: [&str; 2] = ["config", "config.toml"];

/// The target directory that Cargo uses for the root of the key, from the start directory of the key: the variable
/// `CARGO_TARGET_DIR` or `CARGO_BUILD_TARGET_DIR`, relative to the start directory, else `build.target-dir` of the
/// nearest Cargo configuration from the root up, then that of the home of Cargo, relative to the directory above its
/// `.cargo`, else `target` below the root.
#[derive(Debug)]
pub(crate) struct CargoTarget;

impl Query for CargoTarget {
    const NAME: &'static str = "CargoTarget";
    type Key = (PathBuf, PathBuf);
    type Value = PathBuf;

    async fn compute(cx: &mut Cx<'_>, (root, start): &(PathBuf, PathBuf)) -> Result<PathBuf, Failure> {
        for name in super::import::table::TARGET_DIR {
            if let Some(value) = (*cx.get::<EnvOs>(&name.to_owned()).await?)
                .as_ref()
                .filter(|value| !value.is_empty())
            {
                return Ok(start.join(value));
            }
        }
        let home = (*cx.get::<Home>(&("CARGO_HOME".to_owned(), ".cargo".to_owned())).await?).clone();
        let dirs = root.ancestors().map(|dir| dir.join(".cargo"));
        for dir in dirs.chain(home) {
            for name in CARGO_CONFIG {
                let Some(bytes) = cx.read(&dir.join(name)).await? else {
                    continue;
                };
                let set = toml::parse(&bytes).ok().and_then(|document| {
                    let build = document.table(document.root(), "build").ok()??;
                    document.string(build, "target-dir").ok()?.map(str::to_owned)
                });
                if let Some(set) = set {
                    return Ok(dir.parent().unwrap_or(&dir).join(set));
                }
                break;
            }
        }
        Ok(root.join("target"))
    }
}

/// The output directory of the trial at `root`, below the target directory `target` of Cargo: `.subrosa/<name of the
/// root>-<12 hex digits of its path>`. A name that starts with `.` is no Cargo profile and no target triple. So no
/// output of Cargo is there, and two roots of one target directory never share it.
fn trial_out(root: &Path, target: &Path) -> PathBuf {
    let digest = crate::digest::B3::of(root.as_os_str().as_encoded_bytes());
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    target
        .join(".subrosa")
        .join(format!("{name}-{}", digest.hex().digits(12)))
}

/// The entries of `[workspace] members` of the `subrosa.toml` in a directory, or
/// `None` if it has no `[workspace]`. It keeps each entry that the lowering
/// takes (`manifest::entry`), and the lowering names each other one.
#[derive(Debug)]
pub(crate) struct Shape;

impl Query for Shape {
    const NAME: &'static str = "Shape";
    type Key = PathBuf;
    type Value = Option<Vec<String>>;

    async fn compute(cx: &mut Cx<'_>, dir: &PathBuf) -> Result<Option<Vec<String>>, Failure> {
        let path = dir.join(crate::MANIFEST);
        let file = path.display().to_string();
        let Some(bytes) = cx.read(&path).await? else {
            return Ok(None);
        };
        let (result, parsed) = cx
            .compute(bytes.len(), move || {
                let text = match text(&file, &bytes) {
                    Ok(text) => text,
                    Err(errors) => return (Err(errors), 0),
                };
                let result = (|| {
                    let document = parse(&file, text).map_err(|error| vec![error])?;
                    let Ok(Some(workspace)) = document.table(document.root(), "workspace") else {
                        return Ok(document.get(document.root(), "workspace").map(|_| Vec::new()));
                    };
                    let mut patterns = Vec::new();
                    let root_package = document.get(document.root(), "package").is_some();
                    if let Ok(Some(members)) = document.array(workspace, "members") {
                        for item in document.items(members) {
                            if let toml::Value::String(pattern) = &item.value
                                && super::manifest::entry(pattern, root_package)
                            {
                                patterns.push(pattern.to_string());
                            }
                        }
                    }
                    Ok(Some(patterns))
                })();
                (result, text.len())
            })
            .await;
        cx.parsed(parsed);
        result
    }
}

/// The member directories that the patterns of a workspace select, relative to
/// its root, sorted. A `*` match without `subrosa.toml` is skipped, and so is a
/// directory below a `!` entry. A literal path without one is SR1011, and so is
/// one below a `!` entry. So is a `*` match with one whose path is not
/// UTF-8. A package names its directory as text, and rustc takes no argument
/// that is not UTF-8. So no command can use that member.
#[derive(Debug)]
pub(super) struct Members;

impl Query for Members {
    const NAME: &'static str = "Members";
    type Key = Arc<Path>;
    type Value = Paths;

    async fn compute(cx: &mut Cx<'_>, root: &Arc<Path>) -> Result<Paths, Failure> {
        let draft = cx
            .get::<Manifest>(&(root.clone(), PathBuf::new(), Role::Workspace))
            .await?;
        let patterns = (draft.as_ref().as_ref())
            .and_then(|draft| draft.workspace.as_ref())
            .map(|workspace| workspace.members.clone())
            .unwrap_or_default();
        let mut found = Vec::new();
        // Load reads the root once. Its position in Cargo metadata adds no directory.
        for pattern in patterns.iter().filter(|entry| *entry != "." && !entry.starts_with('!')) {
            let literal = !pattern.split('/').any(|segment| segment == "*");
            if literal && let Some(entry) = bang_entry(&patterns, Path::new(pattern)) {
                let message = format!(
                    "`members` names `{pattern}`, and the `!` entry `!{entry}` names it or a directory above it"
                );
                return Err(vec![Diagnostic::error("SR1011", message)]);
            }
            let mut dirs = vec![PathBuf::new()];
            for segment in pattern.split('/') {
                let mut next = Vec::new();
                for dir in dirs {
                    if segment != "*" {
                        next.push(dir.join(segment));
                        continue;
                    }
                    let at = root.join(&dir);
                    for entry in cx.get::<DirEntries>(&at).await?.iter().flatten() {
                        cx.cooperate().await;
                        if !entry.name.to_string_lossy().starts_with('.')
                            && followed(cx, &at, entry).await? == EntryKind::Dir
                        {
                            next.push(dir.join(entry.name));
                        }
                    }
                }
                // No pattern takes a directory that a `!` entry names, or a directory below it.
                next.retain(|dir| bang_entry(&patterns, dir).is_none());
                dirs = next;
            }
            // Workers list the next batch while this one is checked.
            let len = dirs.len();
            let first = dirs.iter().take(INPUT_BATCH).map(|dir| root.join(dir));
            let mut prefetch = cx.start_ahead(std::iter::empty(), first).await?;
            for start in (0..len).step_by(INPUT_BATCH) {
                cx.finish_ahead(prefetch).await?;
                let next = dirs.iter().skip(start + INPUT_BATCH).take(INPUT_BATCH);
                prefetch = cx
                    .start_ahead(std::iter::empty(), next.map(|dir| root.join(dir)))
                    .await?;
                for dir in &mut dirs[start..(start + INPUT_BATCH).min(len)] {
                    let at = root.join(&*dir);
                    let entries = cx.get::<DirEntries>(&at).await?;
                    if has_entry(cx, (&at, &entries), crate::MANIFEST, EntryKind::File).await?
                        || cx.proposed(&at.join(crate::MANIFEST)).is_some()
                    {
                        if let Some(odd) = super::not_utf8_dir(dir) {
                            let member = slashed(dir);
                            let message = format!(
                                "the pattern `{pattern}` of `members` takes `{member}`, whose path is not UTF-8"
                            );
                            let cause = "rustc takes no argument that is not UTF-8, and each compile of a member names \
                                         its directory";
                            let help = format!("rename the directory `{}`", slashed(odd));
                            return Err(vec![Diagnostic::error("SR1011", message).note(cause).help(help)]);
                        }
                        found.push(std::mem::take(dir));
                    } else if literal {
                        return Err(vec![Diagnostic::error(
                            "SR1011",
                            format!("member `{pattern}` has no `subrosa.toml`"),
                        )]);
                    }
                }
            }
        }
        Ok(cx
            .compute(found.len() * size_of::<PathBuf>(), move || {
                // Listings are sorted, so each pattern adds one sorted run, and the sort merges the runs.
                found.sort();
                found.dedup();
                let mut paths = Paths::default();
                for dir in &found {
                    paths.push(dir);
                }
                paths
            })
            .await)
    }
}

/// The order of first visits in Cargo metadata. Package lookup keeps its independent path order.
/// A member contributes its path dependencies before the next listed member. The root comes last
/// unless a member entry or a dependency already selected it.
pub(crate) async fn cargo_order<T>(
    cx: &mut impl Reads,
    root: &Root,
    members: &mut [T],
    package: fn(&T) -> &super::Package,
) -> Result<(), Failure> {
    if members.len() < 2 {
        return Ok(());
    }
    let dir = root.dir.to_path_buf();
    let order = if root.trial.is_some() {
        let membership = cx.get::<super::import::CargoMembership>(&dir).await?;
        let visits = &membership.visits;
        visits
            .iter()
            .enumerate()
            .map(|(i, dir)| (PathBuf::from(dir), i))
            .collect()
    } else {
        let entries = cx.get::<Shape>(&dir).await?;
        let listed = entries.as_ref().iter().flatten().map(String::as_str);
        visit_order(&cx.names().read(), members.iter().map(package), listed)
    };
    // A separate trial workspace follows all the packages of its parent.
    members.sort_by_cached_key(|member| order.get(&package(member).dir).copied().unwrap_or(usize::MAX));
    Ok(())
}

pub(super) fn visit_order<'a, 'e>(
    names: &crate::model::Interner,
    packages: impl Iterator<Item = &'a super::Package>,
    entries: impl Iterator<Item = &'e str>,
) -> BTreeMap<PathBuf, usize> {
    let paths: BTreeMap<_, _> = packages.map(|package| (package.dir.as_path(), package)).collect();
    let by_name: BTreeMap<_, _> = paths.values().map(|&package| (package.name, package)).collect();
    let mut order = BTreeMap::new();
    let mut pending = Vec::new();
    let mut edges = Vec::new();
    // Visit each package once. The stack holds at most one entry per member edge and one starting package.
    let mut visit = |first: &'a super::Package| {
        pending.push(first);
        while let Some(package) = pending.pop() {
            if order.contains_key(&package.dir) {
                continue;
            }
            order.insert(package.dir.clone(), order.len());
            for dep in &package.deps {
                if let super::Target::Member(target) = dep.target
                    && let Some(&next) = by_name.get(&target)
                {
                    edges.push((dep, next));
                }
            }
            // Cargo visits the unconditional tables before the tables of each target.
            edges.sort_unstable_by_key(|(dep, _)| (dep.spec().target_key(), dep.class, names.text(dep.name)));
            pending.extend(edges.drain(..).rev().map(|(_, next)| next));
        }
    };
    for entry in entries.filter(|entry| !entry.starts_with('!')) {
        if entry.contains('*') {
            for (&dir, &package) in &paths {
                if pattern_takes(entry, dir) {
                    visit(package);
                }
            }
        } else if let Some(&package) = paths.get(Path::new(if entry == "." { "" } else { entry })) {
            visit(package);
        }
    }
    for package in paths.values() {
        visit(package);
    }
    order
}

/// The `members` and the `exclude` of the root `Cargo.toml` of a workspace, and each `!` entry with no Cargo form.
/// The export and the served view write them. Cargo never excludes a path below a string of `members` that
/// names a directory. So a pattern keeps its `*` where a `!` entry lies below a member that the pattern takes through a
/// `*`. Then `exclude` names each directory that its glob takes in Cargo and that holds no member. Each other member is
/// its directory, and a `!` entry below one has no Cargo form.
#[derive(Debug)]
pub(crate) struct CargoForm;

/// The `members` and the `exclude` of a root `Cargo.toml`, and each `!` entry with no Cargo form ([`CargoForm`]).
pub(crate) type Membership = (Vec<String>, Vec<String>, Vec<String>);

impl Query for CargoForm {
    const NAME: &'static str = "CargoForm";
    type Key = Arc<Path>;
    type Value = Membership;

    async fn compute(cx: &mut Cx<'_>, root: &Arc<Path>) -> Result<Self::Value, Failure> {
        let entries = cx.get::<Shape>(&root.to_path_buf()).await?;
        let members = cx.get::<Members>(root).await?;
        let entries = (*entries).as_deref().unwrap_or_default();
        let dirs: Vec<&Path> = members.iter().collect();
        let bangs: Vec<&str> = entries.iter().filter_map(|entry| entry.strip_prefix('!')).collect();
        let below = |dir: &Path| bangs.iter().any(|bang| Path::new(bang).starts_with(dir));
        let globs: Vec<&str> = (entries.iter())
            .filter(|entry| !entry.starts_with('!') && entry.split('/').any(|segment| segment == "*"))
            .filter(|pattern| dirs.iter().any(|dir| pattern_takes(pattern, dir) && below(dir)))
            .map(String::as_str)
            .collect();
        let globbed = |dir: &Path| globs.iter().any(|pattern| pattern_takes(pattern, dir));
        let literal: Vec<&Path> = dirs.iter().copied().filter(|dir| !globbed(dir)).collect();
        let mut others: Vec<String> = Vec::new();
        for pattern in &globs {
            for dir in cx.get::<Globbed>(&(root.clone(), (*pattern).to_owned())).await?.iter() {
                let path = Path::new(dir);
                if !dirs.contains(&path) && bang_entry(entries, path).is_none() {
                    others.push(dir.clone());
                }
            }
        }
        others.sort();
        others.dedup();
        // Expand each glob in place. Keep a glob that protects an excluded child.
        let mut members = Vec::new();
        let mut written = BTreeSet::new();
        let mut take = |dir| {
            if written.insert(dir) {
                members.push(slashed(dir));
            }
        };
        for entry in entries.iter().filter(|entry| !entry.starts_with('!')) {
            let dir = Path::new(entry);
            if entry.contains('*') && !globs.contains(&entry.as_str()) {
                for &matched in &dirs {
                    if pattern_takes(entry, matched) {
                        take(matched);
                    }
                }
            } else if !(below(dir) && globbed(dir)) {
                take(dir);
            }
        }
        let exclude = bangs.iter().map(|bang| (*bang).to_owned()).chain(others);
        let unexcluded = (bangs.iter())
            .filter(|bang| literal.iter().any(|dir| Path::new(bang).starts_with(dir)))
            .map(|bang| format!("!{bang}"));
        Ok((members, exclude.collect(), unexcluded.collect()))
    }
}

/// Each directory below a root that the glob `pattern` of `members` takes in Cargo, relative to the root, in path
/// order. A `*` takes each directory, also a hidden one. A name takes the directory of that name.
#[derive(Debug)]
pub(crate) struct Globbed;

impl Query for Globbed {
    const NAME: &'static str = "Globbed";
    type Key = (Arc<Path>, String);
    type Value = Vec<String>;

    async fn compute(cx: &mut Cx<'_>, (root, pattern): &(Arc<Path>, String)) -> Result<Vec<String>, Failure> {
        let mut dirs = vec![PathBuf::new()];
        for segment in pattern.split('/') {
            let mut next = Vec::new();
            for dir in dirs {
                let at = root.join(&dir);
                for entry in cx.get::<DirEntries>(&at).await?.iter().flatten() {
                    if (segment == "*" || entry.name == segment) && followed(cx, &at, entry).await? == EntryKind::Dir {
                        next.push(dir.join(entry.name));
                    }
                }
            }
            dirs = next;
        }
        let mut dirs: Vec<String> = dirs.iter().map(|dir| slashed(dir)).collect();
        dirs.sort();
        Ok(dirs)
    }
}

/// The kinds that discovery can find, in the order that `discover` lists them.
pub(super) const KINDS: [CrateKind; 6] = [
    CrateKind::Lib,
    CrateKind::Bin,
    CrateKind::Test,
    CrateKind::Bench,
    CrateKind::Example,
    CrateKind::Build,
];

/// Where discovery finds the crates of a package. Native and Cargo packages differ.
pub(super) struct Conventions<'k> {
    /// The kinds of [`KINDS`] that discovery finds. `None` finds each.
    pub(super) kinds: Option<&'k [CrateKind]>,
    /// Whether each directory in `benches` holds a crate in its `main.rs`, as in Cargo. A directory in `src/bin` or
    /// `examples` always can. Native benches are flat.
    pub(super) nested: bool,
    /// Whether test crates use Cargo's layout. Includes each file under `tests/` and each subdirectory with
    /// `main.rs`, named for that file or directory. Else the one test crate is `tests/main.rs`, named for the
    /// package, and each other file of `tests/` is a module of it.
    pub(super) cargo_tests: bool,
}

impl Conventions<'_> {
    fn finds(&self, kind: CrateKind) -> bool {
        self.kinds.is_none_or(|kinds| kinds.contains(&kind))
    }
}

/// The groups of crates in the package directory: the directory of each and the kind of its crates. `src/bin` is the
/// one group in `src`.
const GROUPS: [(&str, CrateKind); 3] = [
    ("tests", CrateKind::Test),
    ("benches", CrateKind::Bench),
    ("examples", CrateKind::Example),
];

/// Directories that [`Layout`] lists for packages at `dirs`, from this run's available listings. Covers as many
/// packages as one batch holds. Returns them and the number of packages that they cover. It records no dependency, so
/// it only chooses what to read ahead.
pub(super) fn layouts_ahead(cx: &mut Cx<'_>, dirs: impl Iterator<Item = PathBuf>) -> (Vec<PathBuf>, usize) {
    let mut ahead = Vec::new();
    let mut packages = 0;
    for dir in dirs {
        if ahead.len() + 1 + GROUPS.len() > INPUT_BATCH {
            break;
        }
        cx.dirs_ahead(
            &dir,
            std::iter::once("src").chain(GROUPS.map(|group| group.0)),
            &mut ahead,
        );
        packages += 1;
    }
    (ahead, packages)
}

/// Crates declared by native conventions for the package at an absolute directory, and each
/// crate file that it skips. Uses the package name and the kinds that discovery finds. See [`layout`].
#[derive(Debug)]
pub(crate) struct Layout;

impl Query for Layout {
    const NAME: &'static str = "Layout";
    type Key = (PathBuf, String, (Option<Vec<CrateKind>>, bool));
    type Value = (Vec<Crate>, Vec<PathBuf>);

    async fn compute(
        cx: &mut Cx<'_>,
        (dir, package, (kinds, cargo_tests)): &(PathBuf, String, (Option<Vec<CrateKind>>, bool)),
    ) -> Result<(Vec<Crate>, Vec<PathBuf>), Failure> {
        let conventions = Conventions {
            kinds: kinds.as_deref(),
            nested: false,
            cargo_tests: *cargo_tests,
        };
        layout(cx, dir, package, &conventions).await
    }
}

impl Layout {
    /// A changed directory can leave the same targets and skipped names. A new document can supply
    /// one target in the private copy. Only that target can be absent from the saved package.
    pub(crate) async fn unchanged(
        view: &Candidate,
        engine: &mut Engine,
        runtime: &rt::Context,
        mut key: <Self as Query>::Key,
    ) -> Result<bool, Failure> {
        let Some((private, document)) = &view.document else {
            return Ok(false);
        };
        let Ok(package) = key.0.strip_prefix(private) else {
            return Ok(false);
        };
        let before = engine.get::<Self>(runtime, &key).await?;
        let added = document.strip_prefix(package).ok().filter(|_| view.original.is_none());
        key.0 = view.saved.join(package);
        let now = match engine.get::<Self>(runtime, &key).await {
            // A newly invalid target invalidates the old result. A fresh check reports the discovery error.
            Err(errors) if errors.iter().any(|error| error.code == "SR1005") => return Ok(false),
            result => result?,
        };
        let Some(added) = added else { return Ok(*before == *now) };
        let names = engine.names().read();
        Ok(before.1 == now.1
            && before
                .0
                .iter()
                .filter(|krate| Path::new(names.text(krate.path)) != added)
                .eq(&now.0))
    }
}

/// The crate name of the build script of a package: the target name of Cargo, so rustc builds
/// `build_script_build`.
pub(super) const BUILD_SCRIPT: &str = "build-script-build";

/// The crates that `conventions` find in the package `package` at the absolute directory `dir`, and each conventional
/// crate file whose name is not UTF-8, relative to `dir`. A hidden entry, whose name starts with `.`, is no crate, as in
/// Cargo: a copy from macOS leaves such files, as `tests/._t.rs`. Cargo skips a file whose name is not UTF-8, so no
/// crate takes it, and each build warns of it (SR5067).
///
/// # Errors
///
/// SR1005 for a conventional file whose name is not a valid crate name, or two crates of one kind with the same name.
pub(super) async fn layout(
    cx: &mut Cx<'_>,
    dir: &Path,
    package: &str,
    conventions: &Conventions<'_>,
) -> Result<(Vec<Crate>, Vec<PathBuf>), Failure> {
    if matches!(conventions.kinds, Some([])) {
        return Ok((Vec::new(), Vec::new()));
    }
    let (mut crates, mut skipped) = (Vec::new(), Vec::new());
    let names = Arc::clone(cx.names());
    let mut add = |kind, name: &str, path: String| -> Result<(), Failure> {
        crates.push(found(&names, kind, name, &path)?);
        Ok(())
    };
    let top = cx.get::<DirEntries>(&dir.to_path_buf()).await?;
    let (top, sources) = ((dir, &*top), dir.join("src"));
    let source_targets = conventions.finds(CrateKind::Lib) || conventions.finds(CrateKind::Bin);
    let src = if source_targets && has_entry(cx, top, "src", EntryKind::Dir).await? {
        Some(cx.get::<DirEntries>(&sources).await?)
    } else {
        None
    };
    let src = (sources.as_path(), src.as_deref().unwrap_or(&None));
    for (file, kind) in [("lib.rs", CrateKind::Lib), ("main.rs", CrateKind::Bin)] {
        if conventions.finds(kind) && has_entry(cx, src, file, EntryKind::File).await? {
            add(kind, package, format!("src/{file}"))?;
        }
    }
    if conventions.finds(CrateKind::Build) && has_entry(cx, top, "build.rs", EntryKind::File).await? {
        add(CrateKind::Build, BUILD_SCRIPT, "build.rs".to_owned())?;
    }
    if conventions.finds(CrateKind::Test)
        && !conventions.cargo_tests
        && has_entry(cx, top, "tests", EntryKind::Dir).await?
    {
        let tests = dir.join("tests");
        let entries = cx.get::<DirEntries>(&tests).await?;
        if has_entry(cx, (&tests, &entries), "main.rs", EntryKind::File).await? {
            add(CrateKind::Test, package, "tests/main.rs".to_owned())?;
        }
    }
    let nested = |kind| match kind {
        CrateKind::Test => conventions.cargo_tests,
        CrateKind::Example => true,
        _ => conventions.nested,
    };
    let groups = std::iter::once((src, "bin", "src/bin", CrateKind::Bin, true))
        .chain(GROUPS.map(|(name, kind)| (top, name, name, kind, nested(kind))));
    for (parent, name, sub, kind, nested) in groups {
        let native_tests = kind == CrateKind::Test && !conventions.cargo_tests;
        if native_tests || !conventions.finds(kind) || !has_entry(cx, parent, name, EntryKind::Dir).await? {
            continue;
        }
        let (mut found, at) = (Vec::new(), dir.join(sub));
        for entry in cx.get::<DirEntries>(&at).await?.iter().flatten() {
            cx.cooperate().await;
            let file = entry.name.to_string_lossy();
            if file.starts_with('.') {
                continue;
            }
            let (name, path) = if followed(cx, &at, entry).await? == EntryKind::Dir {
                if !nested {
                    continue;
                }
                let below = at.join(entry.name);
                let entries = cx.get::<DirEntries>(&below).await?;
                if !has_entry(cx, (&below, &entries), "main.rs", EntryKind::File).await? {
                    continue;
                }
                (file.to_string(), format!("{sub}/{file}/main.rs"))
            } else if let Some(stem) = file.strip_suffix(".rs") {
                (stem.to_owned(), format!("{sub}/{file}"))
            } else {
                continue;
            };
            // Its lossy path names another file.
            if entry.name.to_str().is_none() {
                skipped.push(Path::new(sub).join(entry.name));
                continue;
            }
            found.push((name, path));
        }
        let found = cx
            .compute(found.len() * size_of::<(String, String)>(), move || {
                found.sort();
                found
            })
            .await;
        for (name, path) in found {
            cx.cooperate().await;
            if !is_crate_name(&name, false) {
                return Err(vec![Diagnostic::error(
                    "SR1005",
                    format!("`{path}` is not a valid crate name: use ASCII letters, digits, `-`, and `_`"),
                )]);
            }
            add(kind, &name, path)?;
        }
    }
    for (index, krate) in crates.iter().enumerate() {
        if crates[..index]
            .iter()
            .any(|seen| seen.kind == krate.kind && seen.name == krate.name)
        {
            return Err(vec![Diagnostic::error(
                "SR1005",
                format!(
                    "two {:?} crates are named `{}` in `{}`",
                    krate.kind,
                    cx.names().read().text(krate.name),
                    dir.display()
                ),
            )]);
        }
    }
    Ok((crates, skipped))
}

/// The crates that `conventions` give the package `package` of a root read from its manifests alone (`Root::deps`):
/// the library at `src/lib.rs`, and the build script at `build.rs` when the package has a build dependency (`build`).
/// It lists no directory. So a third-party unit plans without a first-party file. Each crate that it gives or misses
/// costs at most a compile of a third-party unit that the later build does not need, or needs.
pub(super) fn manifest_layout(
    names: &Names,
    package: &str,
    kinds: Option<&[CrateKind]>,
    build: bool,
) -> Result<Vec<Crate>, Failure> {
    let finds = |kind| kinds.is_none_or(|kinds| kinds.contains(&kind));
    let mut crates = Vec::new();
    if finds(CrateKind::Lib) {
        crates.push(found(names, CrateKind::Lib, package, "src/lib.rs")?);
    }
    if build && finds(CrateKind::Build) {
        crates.push(found(names, CrateKind::Build, BUILD_SCRIPT, "build.rs")?);
    }
    Ok(crates)
}

/// The crate of `kind` named `name` that a convention finds at `path`, before its package configures it.
fn found(names: &Names, kind: CrateKind, name: &str, path: &str) -> Result<Crate, Failure> {
    Ok(Crate {
        name: names.intern(name).map_err(resource)?,
        kind,
        crate_types: super::CrateTypes::default(),
        path: names.intern(path).map_err(resource)?,
        edition: Edition::E2024,
        discovered: true,
        harness: false,
        requires: Vec::new(),
        test: false,
        doctest: false,
        doc: false,
        set: None,
        when: None,
        ignore: None,
    })
}

/// Whether the entries `entries` of `[workspace] members` take the directory `dir`, relative to the root.
/// A pattern takes it, and no `!` entry names it or a directory above it.
pub(crate) fn takes(entries: &[String], dir: &Path) -> bool {
    bang_entry(entries, dir).is_none()
        && (entries.iter()).any(|entry| !entry.starts_with('!') && pattern_takes(entry, dir))
}

/// The `!` entry of `entries` that names the directory `dir`, relative to the root, or a directory above it, with no
/// `!`.
pub(crate) fn bang_entry<'e>(entries: &'e [String], dir: &Path) -> Option<&'e str> {
    (entries.iter())
        .filter_map(|entry| entry.strip_prefix('!'))
        .find(|entry| dir.starts_with(entry))
}

/// Whether `pattern` takes the directory `dir` (relative to the root).
fn pattern_takes(pattern: &str, dir: &Path) -> bool {
    let mut parts = dir.iter();
    for segment in pattern.split('/') {
        let Some(part) = parts.next() else {
            return false;
        };
        let part = part.to_string_lossy();
        let rejected = if segment == "*" {
            part.starts_with('.')
        } else {
            part != segment
        };
        if rejected {
            return false;
        }
    }
    parts.next().is_none()
}

/// The domain of the member at `dir`: the `[domains.*]` whose patterns
/// select it (1-based), or 0 for the default.
///
/// # Errors
///
/// The message when two domains select it.
pub(super) fn domain(dir: &Path, patterns: &[&[String]]) -> Result<usize, String> {
    let hits: Vec<usize> = (1..)
        .zip(patterns)
        .filter(|(_, patterns)| patterns.iter().any(|pattern| pattern_takes(pattern, dir)))
        .map(|(index, _)| index)
        .collect();
    match hits.as_slice() {
        [] => Ok(0),
        [one] => Ok(*one),
        _ => Err(format!("member `{}` is in more than one domain", slashed(dir))),
    }
}

/// The text of the TOML file `file` as a document. A syntax error is SR1001, with the text attached and the span of
/// the error labeled. A duplicate key or table also labels its first definition.
pub(super) fn parse<'t>(file: &str, text: &'t str) -> Result<toml::Document<'t>, Diagnostic> {
    toml::parse(text.as_bytes()).map_err(|error| {
        let diagnostic = Diagnostic::error("SR1001", format!("`{file}` is not valid TOML: {}", error.message()))
            .with_source(file, text);
        match error.first {
            Some(first) => {
                (diagnostic.label(error.span(), "defined again here")).secondary(first.range(), "first defined here")
            }
            None => diagnostic.label(error.span(), "here"),
        }
    })
}

/// The bytes of a manifest as text. SR1001 when they are not UTF-8.
pub(super) fn text<'b>(file: &str, bytes: &'b [u8]) -> Result<&'b str, Failure> {
    std::str::from_utf8(bytes)
        .map_err(|error| vec![Diagnostic::error("SR1001", format!("cannot read `{file}`: {error}"))])
}

/// The manifest `file` in `dir` as subrosa shows it, with `/` on each host: `subrosa.toml` for the root, `crates/a/subrosa.toml`
/// for a member.
pub(crate) fn display(dir: &Path, file: &str) -> String {
    if dir.as_os_str().is_empty() {
        file.to_owned()
    } else {
        format!("{}/{file}", slashed(dir))
    }
}

/// Names a package inside the workspace relative to its root, including when the manifest uses an absolute path.
/// An absolute path can name the root by another spelling than `root` has ([`Inside`]). An outside path keeps its
/// origin and symlink names.
pub(crate) async fn inside(cx: &mut Cx<'_>, root: &Path, path: &str) -> Result<String, Failure> {
    match lexical(root, path) {
        Ok(name) => Ok(name),
        Err(dir) => Ok((*cx.get::<Inside>(&(Arc::from(root), dir)).await?).clone()),
    }
}

/// The name of `path` relative to `root` ([`inside`]) when the path alone gives it. Else the absolute directory that
/// it names outside `root` by its spelling, for [`Inside`].
pub(crate) fn lexical(root: &Path, path: &str) -> Result<String, PathBuf> {
    let source = Path::new(path);
    if !source.has_root() && !source.starts_with("..") {
        return Ok(path.to_owned());
    }
    let dir = crate::sys::fs::normal(&root.join(source));
    match dir.strip_prefix(root) {
        Ok(relative) => Ok(slashed(relative)),
        Err(_) if source.has_root() => Err(dir),
        Err(_) => Ok(path.to_owned()),
    }
}

/// The name of an absolute directory outside the spelling of the root that the key gives. The name is relative to
/// another spelling of the root, or else it is the directory itself. A short name of Windows gives another spelling,
/// and so does a link above the root, as `/var` is for `/private/var` on macOS. Such a spelling is the first directory
/// from the top whose real path is that of the root, as [`crate::sys::fs::below`] finds it. Each real path is a
/// tracked input, so a new target of a link names the directory again.
#[derive(Debug)]
pub(crate) struct Inside;

impl Query for Inside {
    const NAME: &'static str = "Inside";
    type Key = (Arc<Path>, PathBuf);
    type Value = String;

    async fn compute(cx: &mut Cx<'_>, (root, dir): &(Arc<Path>, PathBuf)) -> Result<String, Failure> {
        let Some(real) = (*cx.get::<RealPath>(&root.to_path_buf()).await?).clone() else {
            return Ok(slashed(dir));
        };
        if let Ok(relative) = dir.strip_prefix(&real) {
            return Ok(slashed(relative));
        }
        let mut above: Vec<&Path> = dir.ancestors().collect();
        above.reverse();
        for above in above {
            if (*cx.get::<RealPath>(&above.to_path_buf()).await?).as_ref() == Some(&real) {
                return Ok(slashed(dir.strip_prefix(above).unwrap_or(dir)));
            }
        }
        Ok(slashed(dir))
    }
}

/// The directory of the one of `members` that `source` is a path to, from the absolute `root`. Such a path names that
/// member, as planning reads it, so it selects no version.
pub(crate) async fn names_member<'m>(
    cx: &mut Cx<'_>,
    root: &Path,
    members: &'m Paths,
    source: &Source,
) -> Result<Option<&'m Path>, Failure> {
    let Source::Path(path) = source else {
        return Ok(None);
    };
    let dir = inside(cx, root, path).await?;
    Ok(members.iter().find(|member| *member == Path::new(&dir)))
}

/// The configuration of a tool, which each crate or member takes from the nearest directory up to the root, as the tool
/// reads it.
#[derive(Debug)]
pub(crate) struct ToolConfig {
    /// Its file names, in the order that the tool reads them.
    pub(crate) names: [&'static str; 2],
    /// The tool, as a diagnostic names it.
    tool: &'static str,
    /// What subrosa does with the configuration, as a diagnostic says it.
    pub(crate) note: &'static str,
}

pub(crate) const RUSTFMT: ToolConfig = ToolConfig {
    names: [".rustfmt.toml", "rustfmt.toml"],
    tool: "rustfmt",
    note: "subrosa formats each crate with the nearest configuration from the directory of its root up to the root",
};

/// What the nearest rustfmt configuration gives a file: the edition, the options, the files that keep their text, and
/// SR8203 for the keys without an effect.
pub(crate) type FormatSettings = (rsc_syntax::Edition, rsc_fmt::Options, Ignored, Option<Diagnostic>);

/// The settings of the native formatter for the file `path`, whose directory is `start`, or for a file in the directory
/// `path`. `None` when the project of the file selects rustfmt.
pub(crate) async fn buffer_settings(
    cx: &mut impl Reads,
    (start, path): (&Path, &Path),
) -> Result<Option<FormatSettings>, Failure> {
    let start = super::absolute_start(start)?;
    let Some(root) = Discover::locate(cx, &start).await? else {
        // No project selects a nightly toolchain for the file.
        return format_settings(cx, start.ancestors(), (None, false)).await.map(Some);
    };
    match *cx.get::<super::SelectsNative>(&root).await? {
        true => super::fmt::held(cx, &root, path).await.map(Some),
        false => Ok(None),
    }
}

/// The settings of a file of the crate edition `edition` from the nearest rustfmt configuration in `dirs`, for a
/// project whose toolchain is a nightly when `nightly` holds. As `cargo fmt`, a crate ignores the key `edition`. A file
/// with no crate takes the edition of that key, else Rust 2024. The nightly key `ignore` counts with each toolchain.
/// SR8202 names each key that the native formatter does not read, and the way to give up that key.
pub(crate) async fn format_settings<'d>(
    cx: &mut impl Reads,
    dirs: impl Iterator<Item = &'d Path>,
    (edition, nightly): (Option<rsc_syntax::Edition>, bool),
) -> Result<FormatSettings, Failure> {
    let mut settings = rsc_fmt::Settings::new(nightly);
    let (mut ignored, mut warning) = (Ignored::default(), None);
    for dir in dirs {
        let Some(path) = RUSTFMT.at_root(cx, dir).await? else {
            continue;
        };
        let file = path.display().to_string();
        let Some(bytes) = cx.read(&path).await? else {
            return Err(vec![Diagnostic::error("SR1001", format!("cannot read `{file}`"))]);
        };
        let source = text(&file, &bytes)?;
        let doc = parse(&file, source).map_err(|error| vec![error])?;
        let mut refused = Vec::new();
        for (key, node) in doc.entries(doc.root()) {
            let text = |item: &toml::Node<'_>| match &item.value {
                toml::Value::String(text) => Some(text.to_string()),
                _ => None,
            };
            let report = |reason: &str| {
                Diagnostic::error("SR8202", format!("`{}` in `{file}` {reason}", key.name))
                    .with_source(&file, source)
                    .label(node.span.range(), reason)
            };
            if key.name == "ignore"
                && let toml::Value::Array(list) = &node.value
                && let Some(lines) = doc.items(list).map(text).collect::<Option<Vec<_>>>()
            {
                let mut patterns = Vec::with_capacity(lines.len());
                for line in &lines {
                    match gitignore::expanded(line) {
                        Ok(read) => patterns.extend(read.into_iter().map(|(_, pattern)| pattern)),
                        Err(why) => refused.push(report(&format!("holds the malformed pattern `{line}`: {why}"))),
                    }
                }
                let dir = dir.to_owned();
                ignored = Ignored { dir, patterns };
                continue;
            }
            let value = match &node.value {
                toml::Value::Boolean(value) => rsc_fmt::Value::Flag(*value),
                toml::Value::Integer(value) => rsc_fmt::Value::Number(*value),
                toml::Value::String(value) => rsc_fmt::Value::Text(value),
                toml::Value::Array(value) => rsc_fmt::Value::List(doc.items(value).len()),
                _ => rsc_fmt::Value::Other,
            };
            match settings.set(&key.name, value) {
                // rustfmt prints a line for each key and each crate root. One warning names all keys of the file.
                Err(reason) if reason.is_warning() => {
                    let first = warning.unwrap_or_else(|| {
                        Diagnostic::warning("SR8203", format!("`{file}` has keys without an effect"))
                            .help("correct or remove an unknown key, and keep each other key only for rustfmt")
                    });
                    warning = Some(first.note(format!("`{}` {reason}", key.name)));
                }
                Err(reason) => refused.push(migration(reason, report(&reason.to_string()))),
                Ok(()) => {}
            }
        }
        if !refused.is_empty() {
            return Err(refused);
        }
        break;
    }
    let edition = edition
        .or_else(|| settings.edition())
        .unwrap_or(rsc_syntax::Edition::E2024);
    Ok((edition, settings.options(edition), ignored, warning))
}

/// The way to give up a key that the native formatter does not read, in `report`.
fn migration(refusal: rsc_fmt::Refusal, report: Diagnostic) -> Diagnostic {
    use rsc_fmt::{Migration, Refusal};
    let Refusal::Unsupported { migration, .. } = refusal else {
        return report;
    };
    report
        .help(match migration {
            Migration::Reformat => "remove the key to take the native layout",
            Migration::Remove => "remove the key: it does not change the layout",
        })
        .help(
            "or keep rustfmt: select it with `[format] engine = \"rustfmt\"` in the root `subrosa.toml`, or run `cargo fmt` in \
             a Cargo checkout",
        )
}

pub(crate) const CLIPPY: ToolConfig = ToolConfig {
    names: [".clippy.toml", "clippy.toml"],
    tool: "Clippy",
    note: "subrosa lints each member with the nearest configuration from its directory up to the root",
};

impl ToolConfig {
    /// The first file in the directory `real` that configures the tool, as the tool reads them.
    pub(crate) async fn at_root(&self, cx: &mut impl Reads, real: &Path) -> Result<Option<PathBuf>, Failure> {
        for name in self.names {
            let path = real.join(name);
            if cx.get::<PathKind>(&path).await?.is_some() {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    /// Each file above the root at `dir` that configures the tool, as subrosa shows it, with its warning SR1020: the Cargo
    /// command of the tool reads it, and subrosa does not.
    pub(crate) fn above(&self, dir: &Path) -> Vec<(String, Diagnostic)> {
        (dir.ancestors().skip(1))
            .flat_map(|dir| self.names.map(|name| dir.join(name)))
            .filter(|path| path.is_file())
            .map(|path| {
                let file = path.display().to_string();
                let message = format!("`{file}` configures {} above the root", self.tool);
                (file, Diagnostic::warning("SR1020", message).note(self.note))
            })
            .collect()
    }

    /// The nearest directory from `dir` up to the root `real`, the root excluded, that holds a configuration of the tool,
    /// relative to `real` with `/`. `dir` is relative to `real`. Clippy searches so from the directory of a package, and
    /// rustfmt from the directory of a crate root.
    pub(crate) async fn nearest(
        &self,
        cx: &mut impl Reads,
        real: &Path,
        dir: &Path,
    ) -> Result<Option<String>, Failure> {
        for at in dir.ancestors().filter(|at| !at.as_os_str().is_empty()) {
            if self.at_root(cx, &real.join(at)).await?.is_some() {
                return Ok(Some(slashed(at)));
            }
        }
        Ok(None)
    }
}
