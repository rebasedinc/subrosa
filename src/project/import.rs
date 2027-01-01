//! `sr import`, manifest half: native manifests from a Cargo workspace, with a coded report. Cargo
//! semantics come from `cargo.rs`, so the import and the dependency lowering read each key alike.

mod cargo_config;
mod census;
mod compare;
mod members;
mod package;
mod profiles;
mod recipes;
mod report;
mod ui;
mod walk;
mod workspace;
pub(crate) use super::cargo::guard_export;
use cargo_config::{env_text, policy_text, registries_text, sparse, toolchain_text};
use census::{TRYBUILD, census, comments_of, fact_line, runs_clippy};
pub(crate) use census::{UPDATE_JOB, dependabot, schedule};
pub(crate) use compare::compare;
pub(crate) use members::FUZZ;
use members::{APART, Member, glob, outside};
pub(in crate::project) use members::{CargoMember, CargoMembership, CargoShared, apart};
#[cfg(feature = "toolchain")]
pub(in crate::project) use package::flag_sources;
use package::{flagged, lints_text, package_text};
use profiles::{Committed, Profiles, committed, profiles_text};
pub(crate) use recipes::{fix_recipe, recipe};
pub(crate) use report::{Class, Line, left, ordered, restated};
use report::{Lines, legacy, line, row_line, setting, split, words};
use ui::{Converted, Trybuild, cargo_test, trybuild};
#[cfg(feature = "toolchain")]
pub(in crate::project) use walk::lint_flags;
pub(in crate::project) use walk::{CargoPaths, selects_nightly};
use walk::{Inherited, Toolchain, set, sets, setters, variable_line, walk};
pub(crate) use workspace::full;
pub(super) use workspace::given_lints;
use workspace::{
    Given, default_text, dep_text, domain_text, git_lines, list_text, publish_text, shared_kept, source_text, sourced,
    unresolved, workspace_text,
};

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::{self, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{
    CrateKind, Edition, Entry, Package, Profile,
    cargo::{self, CargoDep, CargoLint, CargoManifest, CargoWorkspace, Context},
    discover::{self, display},
    manifest::{self, Role},
    rooted,
};
use crate::{
    diagnostic::{Diagnostic, Severity},
    engine::{
        Cx, Failure, Query, Reads,
        inputs::{Home, PathKind, Probe, kind_value, unreadable},
    },
    format::toml::{
        self, Document, Value,
        edit::{self, Comments, Item},
        key, quote,
    },
    format::{lock, semver::Version, state::persist},
    model::Interner,
    source::CRATES_IO,
    sys::fs::slashed,
};

/// The trial can also build a cargo-fuzz package outside the root workspace.
/// A package named `fuzz` can instead be an ordinary member of that workspace.
pub(crate) async fn separate_trial(cx: &mut impl Reads, root: &super::Root, dir: &Path) -> Result<bool, Failure> {
    if root.trial.is_none() || dir != Path::new(FUZZ) {
        return Ok(false);
    }
    let membership = cx.get::<CargoMembership>(&root.dir.to_path_buf()).await?;
    Ok(membership.members.len() != membership.visits.len())
}

/// The full revision of each short `rev`: each a URL and the hex digits of a commit.
pub(crate) type Revisions = [(String, String)];

/// The lowering of a trial (overview §3.3, "Trial"): each native file that `sr import` writes for the Cargo workspace
/// at the root of the key, by its path below the root with `/`, with its text, and the report of the import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lowering {
    pub(crate) files: Vec<(String, String)>,
    pub(crate) report: Vec<Line>,
}

persist!(Lowering { files, report });

/// The lowering of the trial at the root of the key: the native files of [`plan`] for its
/// Cargo workspace, the translation of each `Cargo.lock`, and the sysroot that rustup selects when its release serves
/// ([`super::TRIAL_RUSTUP`]). It is a query, so an unchanged trial verifies its Cargo inputs with stats and lowers
/// nothing again, and a new lowering that gives the same files stops there.
#[derive(Debug)]
pub(crate) struct TrialLowering;

impl Query for TrialLowering {
    const NAME: &'static str = "TrialLowering";
    type Key = PathBuf;
    type Value = Lowering;

    async fn compute(cx: &mut Cx<'_>, root: &PathBuf) -> Result<Lowering, Failure> {
        let (translation, packages) = plan(cx, root, Vec::new(), None).await?;
        let CargoLocks {
            root: translated,
            independent: fuzz,
            ..
        } = translation.locks;
        let mut files: Vec<_> = translation
            .files
            .into_iter()
            .map(|(dir, text)| (display(Path::new(&dir), crate::MANIFEST), text))
            .collect();
        files.extend(translated.map(|lock| (crate::LOCK.to_owned(), lock::write(&lock))));
        files.extend(fuzz.map(|lock| (crate::resolve::file(1, FUZZ), lock::write(&lock))));
        // The sysroot that rustup selects serves the trial with no lock record, as its release serves the import.
        if let Some(sysroot) = translation.rustup.as_deref()
            && rustup_stable(cx, (sysroot, &packages)).await?.is_some()
            && let Some(path) = sysroot.to_str()
        {
            files.push((super::TRIAL_RUSTUP.to_owned(), path.to_owned()));
        }
        Ok(Lowering {
            files,
            report: translation.report,
        })
    }
}

/// Whether a trial lock keeps the package versions of its translation ([`crate::resolve::keeps_cargo_lock`]). The key
/// holds the root, the path of the lock in the [`Lowering`], and the trial lock. An unchanged trial reads no lock.
#[derive(Debug)]
pub(crate) struct KeepsCargoLock;

impl Query for KeepsCargoLock {
    const NAME: &'static str = "KeepsCargoLock";
    type Key = (PathBuf, String, PathBuf);
    type Value = bool;

    async fn compute(cx: &mut Cx<'_>, (root, file, completed): &Self::Key) -> Result<bool, Failure> {
        let lowering = cx.get::<TrialLowering>(root).await?;
        if file == crate::LOCK
            && let Some(bytes) = cx.read(&root.join("Cargo.lock")).await?
        {
            check_cargo_members(cx, root, &bytes).await?;
        }
        let translated = lowering.files.iter().find(|(path, _)| path == file);
        let (Some((_, cargo)), Some(completed)) = (translated, cx.read(completed).await?) else {
            return Ok(false);
        };
        crate::resolve::keeps_cargo_lock(file, cargo.as_bytes(), &completed)
    }
}

/// The native translation omits the versions and local edges of workspace members. Check the Cargo records
/// before a locked trial can install that translation or replay a previous unlocked trial.
async fn check_cargo_members(cx: &mut Cx<'_>, root: &PathBuf, bytes: &[u8]) -> Result<(), Failure> {
    let records = crate::resolve::cargo_records(bytes).map_err(|error| vec![error])?;
    let graph = lock::cargo::edges(&records);
    let local: BTreeMap<_, _> = records
        .iter()
        .enumerate()
        .filter(|(_, record)| record.source.is_none())
        .map(|(index, record)| ((record.name.as_str(), &record.version), index))
        .collect();
    let workspace = cx.get::<CargoShared>(root).await?;
    let membership = cx.get::<CargoMembership>(root).await?;
    for member in membership.declared() {
        let stale = |why: String| {
            vec![
                Diagnostic::error("SR6008", "`Cargo.lock` needs a change, and `--locked` forbids it")
                    .note(why)
                    .help("update `Cargo.lock` with Cargo, or run the command without `--locked`"),
            ]
        };
        let Some(&index) = local.get(&(member.name.as_str(), &member.version)) else {
            return Err(stale(format!(
                "missing workspace member `{}` {}",
                member.name, member.version
            )));
        };
        let manifest = cargo::load(cx, root, Path::new(&member.dir)).await?;
        let expected: BTreeSet<_> = manifest
            .deps
            .iter()
            .map(|dep| {
                let source = cargo::shared(dep, workspace.0.workspace.as_ref()).unwrap_or(dep);
                source.package.as_deref().unwrap_or(&dep.name)
            })
            .collect();
        let locked: BTreeSet<_> = graph[index].iter().map(|&at| records[at].name.as_str()).collect();
        if graph[index].len() != records[index].dependencies.len() || expected != locked {
            return Err(stale(format!(
                "the dependencies of workspace member `{}` changed",
                member.name
            )));
        }
    }
    Ok(())
}

/// The profiles with which `cargo install` builds the program of a package, in the native form, and the directory of the
/// `Cargo.toml` that holds them: that of the workspace of the package, else that of the package. Cargo takes none of a
/// project that installs the program. The key holds a base, the directory of the package from there, and the one above
/// which the search for the workspace does not go.
#[derive(Debug)]
pub(crate) struct ProgramProfile;

impl Query for ProgramProfile {
    const NAME: &'static str = "ProgramProfile";
    type Key = (Arc<Path>, PathBuf, Option<PathBuf>);
    type Value = (PathBuf, Vec<Profile>);

    async fn compute(cx: &mut Cx<'_>, (base, package, top): &Self::Key) -> Result<Self::Value, Failure> {
        let (mut dir, mut cargo) = (package.clone(), cargo::load(cx, base, package).await?);
        if cargo.workspace.is_none()
            && let Some((above, _)) = cargo::workspace_above(cx, base, package, top.as_deref()).await?
        {
            (cargo, dir) = (cargo::load(cx, base, &above).await?, above);
        }
        cargo.profiles.retain(|(name, _)| name == "release");
        let mut text = Text::new(false);
        let sources: [(&str, &Profiles); 1] = [("Cargo.toml", &cargo.profiles)];
        profiles_text((&sources, None), (&[], false), &mut text, &mut Vec::new());
        let document = discover::parse(crate::MANIFEST, &text).map_err(|error| vec![error])?;
        let draft = manifest::lower(
            &document,
            Role::Workspace,
            crate::MANIFEST,
            &text,
            &mut cx.names().write(),
        )?;
        Ok((dir, draft.settings.profiles))
    }
}

/// Translate the Cargo lock below `root` at `relative`. Each path patch uses the project root as its base.
///
/// # Errors
///
/// SR0012 for a `Cargo.lock` that is not a file, and SR6007 for one that does not read.
async fn cargo_lock(
    r: &mut impl Reads,
    root: &Path,
    relative: &str,
    (config, manifest): (&CargoManifest, &CargoManifest),
) -> Result<Option<lock::Lock>, Failure> {
    let dir = root.join(relative);
    let path = dir.join("Cargo.lock");
    let Some(bytes) = r.read(&path).await? else {
        return match *r.get::<PathKind>(&path).await? {
            Some(_) => Err(unreadable(&path, &std::io::ErrorKind::IsADirectory.into())),
            None => Ok(None),
        };
    };
    let membership = r.get::<CargoMembership>(&dir).await?;
    let declared = membership
        .declared()
        .map(|member| (member.name.as_str(), &member.version));
    let paths = cargo::patches([&config.patches, &manifest.patches]).filter_map(|(origin, patch)| {
        let base = if origin == 0 { "" } else { relative };
        Some((
            patch.dep.name.as_str(),
            rooted(Path::new(base), patch.dep.path.as_deref()?),
        ))
    });
    crate::resolve::translate(&bytes, declared, paths, &config.registries)
        .map(Some)
        .map_err(|error| vec![error])
}

/// The full revision of each git record of `lock`, by its URL: each gives a short `rev` of that URL.
fn git_revisions(lock: Option<&lock::Lock>) -> Vec<(String, String)> {
    (lock.iter().flat_map(|lock| &lock.packages))
        .filter_map(|package| match crate::resolve::identity_of(&package.identity)?.2 {
            super::Source::Git { url, .. } => Some((url, package.revision.as_deref()?.split_once(':')?.1.to_owned())),
            _ => None,
        })
        .collect()
}

/// The release of the `rustc` of `sysroot` when it is a stable release that meets the `rust-version` of each member of
/// `packages`. `None` otherwise, and when that `rustc` does not run. Only a sysroot that rustup installed from a dist
/// runs: one below `toolchains` of the home of rustup, with the channel manifest of rustup. A path of a toolchain file
/// or of `RUSTUP_TOOLCHAIN` can name any directory, and the import of a project runs no program of it.
///
/// # Errors
///
/// The errors of the reads of the home of rustup and of the channel manifest.
pub(crate) async fn rustup_stable(
    r: &mut impl Reads,
    (sysroot, packages): (&Path, &[(String, crate::engine::Value<Package>)]),
) -> Result<Option<Version>, Failure> {
    let home = (*r.get::<Home>(&("RUSTUP_HOME".into(), ".rustup".into())).await?).clone();
    let manifest = sysroot.join("lib").join("rustlib").join(crate::toolchain::MANIFEST);
    let file = Some(kind_value(crate::sys::fs::EntryKind::File));
    if home.is_none_or(|home| sysroot.parent() != Some(&home.join("toolchains")))
        || *r.get::<PathKind>(&manifest).await? != file
    {
        return Ok(None);
    }
    let rustc = sysroot.join("bin").join(crate::toolchain::RUSTC);
    // A `rustc` that does not run selects no release, so its error drops.
    let Ok(verbose) = r.get::<Probe>(&(rustc, vec!["-vV".into()])).await else {
        return Ok(None);
    };
    let release = (verbose.lines())
        .find_map(|line| line.strip_prefix("release: "))
        .and_then(|text| Version::parse(text).ok())
        .filter(|release| release.pre.is_empty());
    let Some(release) = release else {
        return Ok(None);
    };
    // A `rust-version` names `1.<minor>` or `1.<minor>.<patch>`.
    let bound = |text: &str| {
        Version::parse(text)
            .or_else(|_| Version::parse(&format!("{text}.0")))
            .ok()
    };
    let mut wanted = (packages.iter()).filter_map(|(_, package)| package.rust_version.as_deref());
    Ok((!wanted.any(|wanted| bound(wanted).is_none_or(|wanted| wanted > release))).then_some(release))
}

/// Lock inputs of the same plan for a trial, a preview and a writable import.
pub(crate) struct CargoLocks {
    pub(crate) root: Option<lock::Lock>,
    pub(crate) independent: Option<lock::Lock>,
    pub(crate) revisions: Vec<(String, String)>,
}

/// The native manifests of a Cargo workspace, and the report.
pub(crate) struct Translation {
    pub(crate) locks: CargoLocks,
    /// Each `subrosa.toml` to write: its directory relative to the root, and its text.
    pub(crate) files: Vec<(String, String)>,
    /// One coded line for each key that does not translate, and for each change of meaning.
    pub(crate) report: Vec<Line>,
    /// Dependencies that import cannot represent, by directory. The report explains each omission.
    pub(crate) repeated: Vec<(String, Vec<String>)>,
    /// Each short `rev` that the revisions of the translation do not give, by its URL and as written.
    pub(crate) unresolved: Vec<(String, String)>,
    /// The configuration files of the root that the translation takes: the toolchain file of rustup, and the
    /// configuration file of Cargo. Also the `rust-toolchain.toml` that rustup does not read, whose comments it takes.
    pub(crate) cargo: Vec<String>,
    /// The custom cfgs that `--check-cfg` of the configuration file of the root declares in the `[cfg]` of each
    /// member. The verification load leaves them out.
    pub(crate) checked: Vec<String>,
    /// The directory of the member of the domain `fuzz`, whose `Cargo.lock` becomes the lock of that domain.
    pub(crate) fuzz: Option<String>,
    /// The sysroot that rustup selects for Cargo at the root, when the translation pins no release: the lock then records
    /// its release, if that release serves (owner, 2026-12-01).
    pub(crate) rustup: Option<PathBuf>,
}

/// The file of a Cargo item whose comments the import carries into the native files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CargoFile {
    /// A `Cargo.toml`.
    Manifest,
    /// The toolchain file of rustup in the root.
    Toolchain,
    /// The `rust-toolchain.toml` of the root that rustup does not read, because `rust-toolchain` is there too. The import
    /// takes no item of it, and the export writes over it.
    Shadowed,
}

/// The text of one native manifest that the import writes. Each writer of the import writes its lines
/// here. When a Cargo file of the manifest holds a comment, it keeps the native line of each Cargo item too.
#[derive(Debug, Default)]
struct Text {
    text: String,
    /// The native line of each Cargo item: the byte where the line starts, the file of the item, and its path. `None`
    /// when the Cargo files of the manifest hold no comment.
    lines: Option<Vec<(usize, CargoFile, Vec<String>)>>,
}

impl Text {
    /// An empty text, which keeps the native line of each Cargo item when `commented`.
    fn new(commented: bool) -> Self {
        Self {
            text: String::new(),
            lines: commented.then(Vec::new),
        }
    }

    /// An empty text for a part of this one, which keeps native lines as this one does.
    fn part(&self) -> Self {
        Self::new(self.lines.is_some())
    }

    /// Makes the next line the native line of the item at `path` of the `Cargo.toml` of the manifest.
    fn item(&mut self, path: &[impl AsRef<str>]) {
        self.item_of(CargoFile::Manifest, path);
    }

    /// Makes the next line the native line of the item at `path` of the Cargo file `file`.
    fn item_of(&mut self, file: CargoFile, path: &[impl AsRef<str>]) {
        if let Some(lines) = &mut self.lines {
            let path = path.iter().map(|segment| segment.as_ref().to_owned()).collect();
            lines.push((self.text.len(), file, path));
        }
    }

    fn push_str(&mut self, text: &str) {
        self.text.push_str(text);
    }

    /// Writes `block`, whose keys and headers have the paths of the items of the `Cargo.toml` of the manifest. Each one
    /// is the native line of its item.
    fn items(&mut self, block: &str) {
        let at = self.text.len();
        if let Some(lines) = &mut self.lines
            && let Ok(document) = toml::parse(block.as_bytes())
        {
            let items = edit::comments(block, &document).items.into_iter();
            lines.extend(items.map(|item| (at + item.line, CargoFile::Manifest, item.path)));
        }
        self.text.push_str(block);
    }

    /// Writes the text of `other`, with the native line of each of its items.
    fn append(&mut self, other: &Self) {
        let at = self.text.len();
        if let (Some(lines), Some(others)) = (&mut self.lines, &other.lines) {
            lines.extend(
                others
                    .iter()
                    .map(|(start, file, path)| (at + start, *file, path.clone())),
            );
        }
        self.text.push_str(&other.text);
    }

    /// Writes the table `header` with the lines of `body`, after an empty line. The header is the native line of each
    /// item of `from` of the `Cargo.toml` of the manifest.
    fn table(&mut self, header: &str, from: &[&[&str]], body: &Self) {
        self.text.push('\n');
        for path in from {
            self.item(path);
        }
        self.text.push_str(header);
        self.text.push('\n');
        self.append(body);
    }

    /// The text, with each comment of `sources` above the native line of its item.
    /// The comments keep the order of their Cargo file. Each source is a Cargo file, its name, and its comments. The
    /// native line of a key of a dotted key is that of the key of its line. An item with no native line gives its
    /// comments to the nearest native line of its table, else to the end of the file. The line `# <file>: <key>` starts
    /// that block, and an empty line ends it before a native line.
    fn commented(self, sources: &[(CargoFile, &str, &Comments)]) -> String {
        let Some(lines) = &self.lines else {
            return self.text;
        };
        let native = |file: CargoFile, item: &Item| {
            (item.table + 1..=item.path.len()).rev().find_map(|at| {
                (lines.iter())
                    .filter(|(_, held, path)| *held == file && **path == item.path[..at])
                    .map(|(start, ..)| *start)
                    .min()
            })
        };
        // Each block, by its place, and whether it holds the own comments of the line at that place.
        let mut blocks: Vec<(usize, bool, Vec<String>)> = Vec::new();
        for &(file, name, comments) in sources {
            for (index, item) in comments.items.iter().enumerate() {
                if item.comments.is_empty() {
                    continue;
                }
                if let Some(at) = native(file, item) {
                    blocks.push((at, true, item.comments.clone()));
                    continue;
                }
                // The next item of the table, else the item before it, else the table, else the end of the file.
                let table = &item.path[..item.table];
                let sibling = |other: &&Item| other.table == item.table && other.path.starts_with(table);
                let after = || {
                    (comments.items[index + 1..].iter())
                        .filter(sibling)
                        .find_map(|other| native(file, other))
                };
                let before = || {
                    (comments.items[..index].iter().rev())
                        .filter(sibling)
                        .find_map(|other| native(file, other))
                };
                let header = || {
                    (lines.iter())
                        .filter(|(_, held, path)| *held == file && *path == table)
                        .map(|(start, ..)| *start)
                        .min()
                };
                let at = after().or_else(before).or_else(header).unwrap_or(self.text.len());
                let dotted: Vec<String> = item.path.iter().map(|segment| key(segment)).collect();
                let mut block = vec![format!("# {name}: {}", dotted.join("."))];
                block.extend(item.comments.iter().cloned());
                if at < self.text.len() {
                    block.push(String::new());
                }
                blocks.push((at, false, block));
            }
            if !comments.end.is_empty() {
                blocks.push((self.text.len(), true, comments.end.clone()));
            }
        }
        // A block of an item with no native line comes before the own comments of its line, so its empty line keeps them
        // beside that line. At the end of the file, each block keeps the order of its source and of its file.
        let end = self.text.len();
        blocks.sort_by_key(|(at, own, _)| (*at, *own && *at < end));
        let mut text = String::with_capacity(self.text.len());
        let mut done = 0;
        for (at, _, block) in blocks {
            text.push_str(self.text.get(done..at).unwrap_or_default());
            for line in block {
                text.push_str(&line);
                text.push('\n');
            }
            done = at;
        }
        text.push_str(self.text.get(done..).unwrap_or_default());
        text
    }
}

impl fmt::Write for Text {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.push_str(text);
        Ok(())
    }
}

impl std::ops::Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

/// Keep the source and workspace of each patch. Cargo configuration entries take precedence in each workspace.
fn patches_text(
    (root, inherited): (&CargoManifest, &Inherited<'_>),
    (config, independent): (&str, Option<&Member<'_>>),
    (revisions, root_registry): (&Revisions, &dyn Fn(&str) -> bool),
    root_text: &mut Text,
    report: &mut Vec<Line>,
) {
    let mut patched = root_text.part();
    let mut named = crate::model::hash::FastSet::default();
    let mut keys = crate::model::hash::FastSet::default();
    let mut tables: Vec<Vec<&str>> = Vec::new();
    let roots =
        std::iter::once(("default", "", root)).chain(independent.map(|member| (FUZZ, member.dir, member.manifest)));
    for (domain, dir, manifest) in roots {
        let file = display(Path::new(dir), "Cargo.toml");
        for (source, entry) in cargo::patches([&inherited.config.patches, &manifest.patches]) {
            let registry = &entry.source;
            if entry.replace.is_none() && registry != CRATES_IO && !root_registry(registry) {
                continue;
            }
            let mut patch = entry.dep.clone();
            let origin = if source == 0 { config } else { &file };
            git_lines(
                &patch,
                revisions,
                (origin, &format!("git patch `{}`", patch.name)),
                report,
            );
            let table = match entry.replace {
                Some(_) => vec!["replace"],
                None => vec!["patch", registry],
            };
            if dir.is_empty() {
                patched.item(&[&table[..], &[entry.key.as_str()]].concat());
                if !tables.contains(&table) {
                    tables.push(table);
                }
            } else if source != 0
                && let Some(path) = &mut patch.path
            {
                *path = rooted(Path::new(dir), path);
            }
            let mut extra = Vec::new();
            let mut alias = if entry.replace.is_some() {
                patch.name.clone()
            } else {
                entry.key.clone()
            };
            if !dir.is_empty() {
                alias = format!("{domain}-{alias}");
            }
            if keys.contains(&alias) {
                alias = format!("{registry}-{alias}");
            }
            if !keys.insert(alias.clone()) {
                report.push(
                    Diagnostic::error("SR3005", format!("{origin}: duplicate native patch key `{alias}`")).into(),
                );
                continue;
            }
            if alias != patch.name {
                patch.package = Some(patch.name.clone());
            }
            if entry.replace.is_none() {
                extra.push(format!("from = {}", quote(registry)));
            }
            if entry.replace.is_none() || independent.is_some() {
                extra.push(format!("domain = {}", quote(domain)));
            }
            named.insert(patch.name.clone());
            writeln!(patched, "{} = {}", key(&alias), source_text(&patch, &extra, revisions)).unwrap_or_default();
        }
    }
    for (path, packages) in &inherited.paths {
        if packages.is_empty() {
            report.push(line(
                "SR3002",
                config,
                format!("`{path}` of `paths`"),
                "it holds no package",
            ));
        }
        for (dir, name) in packages {
            if !named.insert(name.clone()) {
                let why = format!("`[patch]` names its package `{name}` already");
                report.push(line("SR3002", config, format!("`{dir}` of `paths`"), &why));
            } else {
                writeln!(patched, "{} = {{ path = {} }}", key(name), quote(dir)).unwrap_or_default();
            }
        }
    }
    if let Some(row) = table::config(&["paths"]).filter(|_| !inherited.paths.is_empty()) {
        report.push(row_line(row, config, "`paths`".to_owned()));
    }
    if !patched.is_empty() {
        let tables: Vec<&[&str]> = tables.iter().map(Vec::as_slice).collect();
        root_text.table("[patch]", &[&[&["patch"][..]], &tables[..]].concat(), &patched);
    }
}

/// Writes the keys of the configuration of Cargo and rustup of `inherited` that the root manifest takes, from each file
/// and each variable that sets one.
/// Each registry that the project uses: crates.io, each registry that a dependency, a `publish` list, or a `[patch]`
/// names, and each one that a `[source]` of the configuration of Cargo puts in the place of a used one. Cargo reads each
/// registry of each configuration file, but only a used one changes what it does for the project.
fn used_registries(root: &CargoManifest, members: &[Member<'_>], inherited: &Inherited<'_>) -> Vec<String> {
    let deps = (root.workspace.iter().flat_map(|workspace| &workspace.dependencies))
        .chain(members.iter().flat_map(|member| &member.manifest.deps));
    let publish = members
        .iter()
        .flat_map(|member| member.package.publish.iter().flatten());
    let patches = inherited.config.patches.iter().chain(&root.patches).chain(
        members
            .iter()
            .filter(|member| apart(root, member.dir, member.manifest))
            .flat_map(|member| &member.manifest.patches),
    );
    let mut used: Vec<String> = std::iter::once(CRATES_IO)
        .chain(deps.filter_map(|dep| dep.registry.as_deref()))
        .chain(publish.map(String::as_str))
        .chain(
            patches
                .flat_map(|patch| [Some(&*patch.source), patch.dep.registry.as_deref()])
                .flatten(),
        )
        .map(str::to_owned)
        .collect();
    let replaced: Vec<(String, String)> = (inherited.configs.iter())
        .flat_map(|(_, document)| {
            let sources = document.table(document.root(), "source").ok().flatten();
            (sources.into_iter().flat_map(|sources| document.entries(sources))).filter_map(|(name, node)| {
                let Value::Table(source) = &node.value else {
                    return None;
                };
                let with = document.string(source, "replace-with").ok().flatten()?;
                Some((name.name.to_string(), with.to_owned()))
            })
        })
        .collect();
    // Each pass adds the replacement of a used source. A chain longer than the replacements is a cycle.
    for _ in 0..replaced.len() {
        let next: Vec<String> = (replaced.iter())
            .filter(|(source, with)| used.contains(source) && !used.contains(with))
            .map(|(_, with)| with.clone())
            .collect();
        if next.is_empty() {
            break;
        }
        used.extend(next);
    }
    used
}

fn config_text(
    inherited: &Inherited<'_>,
    used: &[String],
    root_dir: &Path,
    root_text: &mut Text,
    report: &mut Vec<Line>,
) {
    // Cargo takes the value of a key from the variable that sets it, else from the deepest file.
    let variables = &inherited.walk.variables;
    let aliases = |name: &str| {
        let setter = table::setter(&format!("alias.{name}"));
        match variables.iter().find(|(variable, _)| *variable == setter) {
            Some((_, value)) => Some(split(value)),
            None => (inherited.configs.iter()).find_map(|(_, document)| {
                let aliases = document.table(document.root(), "alias").ok().flatten()?;
                words(document, &document.get(aliases, name)?.value)
            }),
        }
    };
    if let Some((file, toolchain, _)) = &inherited.toolchain {
        let mut lines = Lines {
            file,
            project: true,
            shadowed: &|_| false,
            aliases: &aliases,
            report,
        };
        toolchain_text(toolchain, root_dir, root_text, &mut lines);
    }
    let mut policy = String::new();
    let mut workspace_features = false;
    for (index, (file, document)) in inherited.configs.iter().enumerate() {
        let higher = &inherited.configs[..index];
        let shadowed = |path: &[&str]| {
            (higher.iter()).any(|(_, higher)| sets(higher, path))
                || setters(path).iter().any(|name| set(variables, name))
        };
        let mut lines = Lines {
            file,
            project: index == 0 && inherited.walk.project,
            shadowed: &shadowed,
            aliases: &aliases,
            report,
        };
        if lines.project && inherited.nightly {
            workspace_features = cargo_config::workspace_features(document, &mut lines);
        }
        policy_text(document, used, &mut policy, &mut lines);
        env_text(document, root_text, &mut lines);
        registries_text(document, used, root_text, &mut lines);
    }
    if !workspace_features {
        policy.insert_str(0, "unify-exempt = [\"*\"]\n");
    }
    if !policy.is_empty() {
        write!(root_text, "\n[policy]\n{policy}").unwrap_or_default();
    }
    root_text.push_str(&inherited.supply);
    report.extend(inherited.walk.report.iter().cloned());
    let mut lines = Lines {
        file: "the environment",
        project: false,
        shadowed: &|_| false,
        aliases: &aliases,
        report,
    };
    for (name, value) in variables {
        // Of the variables that set one key, Cargo takes the first that is set.
        let first = |names: &[&str]| names.iter().find(|other| set(variables, other)) == Some(&name.as_str());
        if (table::ALIASES.iter()).all(|(_, names)| !names.contains(&name.as_str()) || first(names)) {
            variable_line(&mut lines, (name, value));
        }
    }
}

/// The manifest of each member but the root, which goes into `root_text`, then the dependencies that each member names
/// again, and each member whose `publish` takes its default. `fuzz` is the package of `cargo fuzz init` that is the
/// root of its own workspace, and `flagged` what the flags of rustc give each member, with the root lints.
fn members_text<'m>(
    (root_dir, root, inherited): (&Path, &CargoManifest, &Inherited<'_>),
    (members, cargo_members, fuzz, shared_license): (&[Member<'m>], &[cargo::Member], Option<&Member<'m>>, bool),
    (names, revisions, flagged): (&Interner, &Revisions, Given<'_>),
    root_text: &mut Text,
    report: &mut Vec<Line>,
) -> Manifests {
    let workspace = root.workspace.as_ref();
    let fuzz_dir = fuzz.map(|member| member.dir);
    let (mut files, mut repeated) = (Vec::new(), Vec::new());
    let shared_aliases = workspace.map_or_else(Vec::new, |workspace| shared_kept(workspace, cargo_members).1);
    let context = Context {
        workspace,
        workspace_dir: PathBuf::new(),
        members: cargo_members,
        patches: cargo::member_patches([&inherited.config.patches, &root.patches]),
        registries: &inherited.config.registries,
        root: Some(root_dir),
        spelled: &inherited.spelled,
    };
    // The package of `cargo fuzz init` that is the root of its own workspace takes its own `[workspace]` and its own
    // `[patch]`, as Cargo does.
    let own = fuzz.map(|member| Context {
        workspace: member.manifest.workspace.as_ref(),
        workspace_dir: PathBuf::from(member.dir),
        members: cargo_members,
        patches: cargo::member_patches([&inherited.config.patches, &member.manifest.patches]),
        registries: &inherited.config.registries,
        root: Some(root_dir),
        spelled: &inherited.spelled,
    });
    let context_of = |member: &Member<'_>| match &own {
        Some(own) if fuzz_dir == Some(member.dir) => own,
        _ => &context,
    };
    // The dependencies of other members on each member, by its index, in the order of the members and of their
    // dependencies: one lookup for each dependency of the workspace.
    let mut incoming: Vec<Vec<(&Member<'_>, &CargoDep)>> = vec![Vec::new(); members.len()];
    for other in members {
        let context = context_of(other);
        for dep in &other.manifest.deps {
            let target = cargo::member_of(
                dep,
                cargo::shared(dep, context.workspace),
                Path::new(other.dir),
                context,
            );
            let at = target.and_then(|target| members.binary_search_by(|member| member.dir.cmp(&target.dir)).ok());
            if let Some(at) = at.filter(|&at| members[at].dir != other.dir) {
                incoming[at].push((other, dep));
            }
        }
    }
    for (member, incoming) in members.iter().zip(&incoming) {
        let file = display(Path::new(member.dir), "Cargo.toml");
        let mut text = if member.dir.is_empty() {
            std::mem::take(root_text)
        } else {
            Text::new(!member.comments.is_empty())
        };
        if !text.is_empty() {
            text.push_str("\n");
        }
        let mut explained = Vec::new();
        package_text(
            member,
            (workspace, &shared_aliases, shared_license),
            context_of(member),
            names,
            (&file, revisions, flagged),
            &mut text,
            (report, &mut explained),
        );
        unified_tests(member, incoming, context_of(member).workspace, names, (&file, report));
        repeated.push((member.dir.to_owned(), explained));
        if member.dir.is_empty() {
            *root_text = text;
        } else {
            let text = text.commented(&[(CargoFile::Manifest, "Cargo.toml", member.comments)]);
            files.push((member.dir.to_owned(), text));
        }
    }
    Manifests { files, repeated }
}

/// What [`members_text`] gives.
struct Manifests {
    /// The text of each manifest but the root, by the directory of its member.
    files: Vec<(String, String)>,
    /// Dependencies that import omits and explains, by member directory.
    repeated: Vec<(String, Vec<String>)>,
}

/// Translates a Cargo workspace. `root` is the root manifest, and `inherited` the configuration of Cargo
/// and rustup that a build at the root takes. `revisions` gives the full revision of each short `rev`.
fn translate(
    root_dir: &Path,
    (root, comments): (&CargoManifest, &Comments),
    (members, cargo_members, defaults): (&[Member<'_>], &[cargo::Member], Option<&[String]>),
    inherited: Inherited<'_>,
    names: &Interner,
    locks: CargoLocks,
    visits: &[String],
) -> Result<Translation, Failure> {
    let revisions = locks.revisions.as_slice();
    let mut report = Vec::new();
    let workspace = root.workspace.as_ref();
    // A setting of the configuration file of the root wins over the manifest, as Cargo takes it.
    let project = inherited.configs.first().filter(|_| inherited.walk.project);
    let config = project.map_or("", |(file, _)| *file);
    let flags = project.map_or_else(Committed::default, |(file, document)| {
        committed(file, document, &mut report)
    });
    let toolchain = inherited.toolchain.as_ref().map(|(_, _, comments)| comments);
    // The export writes over the `rust-toolchain.toml` that rustup does not read, so its comments go to the root manifest.
    let shadowed = (inherited.walk.shadowed.as_ref()).map(|read| (read.file.as_str(), comments_of(&read.bytes)));
    let held = [
        Some(comments),
        toolchain,
        shadowed.as_ref().map(|(_, comments)| comments),
    ];
    let mut root_text = Text::new(held.into_iter().flatten().any(|comments| !comments.is_empty()));
    if let Some((file, document)) = project
        && let Some(target) = cargo_config::default_target(file, document)?
    {
        writeln!(root_text, "default-target = {}\n", quote(target)).unwrap_or_default();
    }
    let fuzz = (members.iter()).find(|member| apart(root, member.dir, member.manifest));
    // The root `[lints]` hold the lints that Cargo gives the root package, or the workspace lints with no root package.
    // They cover each member. So a member that Cargo gives other lints takes none of them, and holds its own
    // (`[lints] workspace = false`).
    let rooted: &[CargoLint] = match members.iter().find(|member| member.dir.is_empty()) {
        Some(package) => given_lints(package.manifest, workspace),
        None => workspace.map_or(&[][..], |workspace| &workspace.lints[..]),
    };
    let clippy = inherited.clippy
        && !(members.iter().map(|member| given_lints(member.manifest, workspace)))
            .chain([&flags.lints[..]])
            .flatten()
            .any(|lint| lint.tool.as_deref() == Some("clippy"));
    let fuzz_dir = fuzz.map(|member| member.dir);
    let domain = fuzz_dir.map(|dir| (dir, inherited.walk.fuzz.as_deref()));
    // Cargo grants a workspace license only to members that request it.
    let shared_license = members.iter().all(|member| member.package.license.is_some());
    if let Some(workspace) = workspace {
        workspace_text(
            workspace,
            (
                cargo_members,
                revisions,
                workspace::member_dirs(names, members, visits, fuzz_dir, &mut report),
            ),
            (fuzz_dir, defaults, shared_license),
            &mut root_text,
            &mut report,
        );
        domain_text(domain, &mut root_text);
        lints_text(
            &flagged(rooted, &flags.lints),
            ("Cargo.toml", false, clippy),
            &mut root_text,
            &mut report,
        );
    } else if let Some(dir) = fuzz_dir {
        // A lone package and the package of `cargo fuzz init` become one workspace.
        writeln!(root_text, "[workspace]\nmembers = [{}]", quote(dir)).unwrap_or_default();
        default_text(defaults, &mut root_text);
        domain_text(domain, &mut root_text);
    }
    let profiles: [(&str, &Profiles); 2] = [("Cargo.toml", &root.profiles), (config, &inherited.config.profiles)];
    // The profiles of the workspace that holds the package of `cargo fuzz init`.
    let fuzz_file = fuzz_dir.map(|dir| display(Path::new(dir), "Cargo.toml"));
    let holder = match (fuzz, &fuzz_file) {
        (Some(member), Some(file)) => Some([(file.as_str(), &member.manifest.profiles[..]), profiles[1]]),
        _ => (members.iter())
            .any(|member| member.manifest.package.as_ref().is_some_and(cargo::CargoPackage::fuzz))
            .then_some(profiles),
    };
    let fuzz_profiles = holder.as_ref().map(|holder| &holder[..]);
    profiles_text(
        (&profiles[..], fuzz_profiles),
        (&flags.keys, inherited.line_tables),
        &mut root_text,
        &mut report,
    );
    for entry in &flags.entries {
        write!(root_text, "\n[target.{}]\n", key(&entry.platform)).unwrap_or_default();
        if let Some(linker) = &entry.linker {
            writeln!(root_text, "linker = {}", quote(linker)).unwrap_or_default();
        }
        for (name, words) in [("rustflags", &entry.rustflags), ("runner", &entry.runner)] {
            if !words.is_empty() {
                writeln!(root_text, "{name} = {}", toml::string_array(words)).unwrap_or_default();
            }
        }
    }
    let root_registry = |name: &str| {
        inherited.walk.project
            && inherited.configs.first().is_some_and(|(_, document)| {
                let Some(registries) = document.table(document.root(), "registries").ok().flatten() else {
                    return false;
                };
                document
                    .table(registries, name)
                    .ok()
                    .flatten()
                    .is_some_and(|entry| sparse(document, name, entry).is_some())
            })
    };
    let imported_patch = |fact: &&String| {
        cargo::patches([&inherited.config.patches, &root.patches])
            .any(|(_, patch)| root_registry(&patch.source) && **fact == format!("patch.{}.{}", patch.source, patch.key))
    };
    report.extend(
        inherited
            .config
            .facts
            .iter()
            .filter(|fact| !imported_patch(fact))
            .filter_map(|fact| fact_line(config, fact)),
    );
    patches_text(
        (root, &inherited),
        (config, fuzz),
        (revisions, &root_registry),
        &mut root_text,
        &mut report,
    );
    let used = used_registries(root, members, &inherited);
    config_text(&inherited, &used, root_dir, &mut root_text, &mut report);
    report.extend(
        root.facts
            .iter()
            .filter(|fact| !imported_patch(fact))
            .filter_map(|fact| fact_line("Cargo.toml", fact)),
    );
    // Without a `resolver`, Cargo takes resolver 1 for a virtual workspace and for a root package before edition 2021.
    let edition = (members.iter()).find_map(|member| member.dir.is_empty().then_some(member.package.edition));
    if !root.facts.iter().any(|fact| fact.ends_with("resolver"))
        && edition.is_none_or(|edition| edition < Edition::E2021)
        && let Some(row) = table::manifest(&["workspace", "resolver"])
    {
        report.push(row_line(row, "Cargo.toml", "the default `resolver = \"1\"`".to_owned()));
    }
    let flagged = (&flags.lints[..], &flags.checks[..], rooted, clippy);
    let Manifests { mut files, repeated } = members_text(
        (root_dir, root, &inherited),
        (members, cargo_members, fuzz, shared_license),
        (names, revisions, flagged),
        &mut root_text,
        &mut report,
    );
    allowed_text(workspace, members, &mut root_text);
    // The groups of `[test]` name the native crates, which the translation of the members gives.
    if let Some(bytes) = inherited.nextest {
        let targets = nextest_targets(members, names);
        let (text, lines) = nextest::convert(bytes, &targets);
        root_text.push_str(&text);
        report.extend(lines);
    }
    // The comments of `rust-toolchain.toml` go to the root manifest too.
    let mut sources = vec![(CargoFile::Manifest, "Cargo.toml", comments)];
    sources.extend((inherited.toolchain.iter()).map(|(file, _, comments)| (CargoFile::Toolchain, *file, comments)));
    sources.extend((shadowed.iter()).map(|(file, comments)| (CargoFile::Shadowed, *file, comments)));
    if !root_text.is_empty() {
        files.insert(0, (String::new(), root_text.commented(&sources)));
    }
    let walk = inherited.walk;
    let configs = walk.configs.first().filter(|_| walk.project);
    Ok(Translation {
        files,
        report,
        repeated,
        unresolved: unresolved((root, &inherited.config), members, revisions, &root_registry),
        locks,
        cargo: (walk.toolchain.iter().chain(&walk.shadowed).chain(configs))
            .map(|read| read.file.clone())
            .chain(inherited.nextest.map(|_| nextest::FILE.to_owned()))
            .collect(),
        checked: (flags.checks.iter())
            .filter_map(|check| super::check_cfg(check))
            .flat_map(|(names, ..)| names.into_iter().map(str::to_owned))
            .collect(),
        fuzz: fuzz_dir.map(str::to_owned),
        // A toolchain file of the channel `stable` takes the stable release that rustup holds, as rustup does. A release or
        // a minor channel keeps its pin.
        rustup: (walk.rustup.clone()).filter(|_| {
            let pinned = inherited
                .toolchain
                .as_ref()
                .and_then(|(_, toolchain, _)| toolchain.channel());
            pinned.is_none_or(|channel| channel == "stable")
        }),
    })
}

/// A required feature that Cargo cannot enable, because the package has no such feature or no such dependency. Cargo skips
/// the target on every platform.
fn missing_requirement<'a>(krate: &super::Crate, package: &Package, names: &'a Interner) -> Option<&'a str> {
    let known = |name: &str| match name.split_once('/') {
        Some((wanted, _)) => package.deps.iter().any(|dep| names.text(dep.name) == wanted),
        None => (package.features.iter()).any(|feature| names.text(feature.name) == name),
    };
    (krate.requires.iter())
        .map(|&name| names.text(name))
        .find(|name| !known(name))
}

/// The Cargo targets that a Nextest `binary()` filter can select. Output types of one library share a test binary.
fn nextest_targets(members: &[Member<'_>], names: &Interner) -> Vec<nextest::Target> {
    let mut targets = Vec::new();
    for member in members {
        let package = names.text(member.package.name);
        let crates = &member.package.crates;
        let rank = |kind| match kind {
            CrateKind::Cdylib => 1,
            CrateKind::Staticlib => 2,
            _ => 0,
        };
        for krate in crates
            .iter()
            .filter(|krate| missing_requirement(krate, member.package, names).is_none())
        {
            let name = names.text(krate.name);
            let cargo = match krate.kind {
                kind if kind.is_library() => name.replace('-', "_"),
                CrateKind::Build => continue,
                _ => name.to_owned(),
            };
            if krate.kind.is_library()
                && (crates.iter()).any(|other| {
                    other.kind.is_library() && other.path == krate.path && rank(other.kind) < rank(krate.kind)
                })
            {
                continue;
            }
            targets.push(nextest::Target {
                package: package.to_owned(),
                kind: krate.kind,
                cargo,
                native: name.to_owned(),
            });
        }
    }
    targets
}

/// The paths below `[package.metadata]` of the ignore lists of each tool that finds unused dependencies, with the tool,
/// and whether `[workspace.metadata]` holds the list for each member too.
const IGNORED: [(&str, &[&str], bool); 5] = [
    ("cargo-machete", &["cargo-machete", "ignored"], true),
    ("cargo-udeps", &["cargo-udeps", "ignore", "normal"], false),
    ("cargo-udeps", &["cargo-udeps", "ignore", "development"], false),
    ("cargo-udeps", &["cargo-udeps", "ignore", "build"], false),
    ("cargo-shear", &["cargo-shear", "ignored"], true),
];

/// The `[[policy.allow.unused-dependencies]]` entries of the root manifest: for each member, each name of an
/// ignore list of [`IGNORED`] in its `[package.metadata]`, or in the `[workspace.metadata]` of `workspace`, that names
/// one of its dependency entries on another package. The reason starts with `imported`, so a stale alias is a warning
/// (SR4025), and names each tool and each manifest. A name of no such entry would be stale at once, so it stays out: the
/// native manifest gives a dependency of a package on itself to a crate of the package.
fn allowed_text(workspace: Option<&CargoWorkspace>, members: &[Member<'_>], text: &mut Text) {
    for member in members {
        let Some(package) = &member.manifest.package else {
            continue;
        };
        let own = display(Path::new(member.dir), "Cargo.toml");
        let lists = [
            (package.metadata.as_deref(), own.as_str(), false),
            (
                workspace.and_then(|workspace| workspace.metadata.as_deref()),
                "Cargo.toml",
                true,
            ),
        ];
        let (mut tools, mut files, mut aliases): (Vec<String>, Vec<String>, Vec<String>) =
            (Vec::new(), Vec::new(), Vec::new());
        for (metadata, file, shared) in lists {
            let Some(metadata) = metadata else {
                continue;
            };
            for (tool, path, _) in IGNORED.into_iter().filter(|(.., each)| *each || !shared) {
                let names = (super::read::json_at(metadata, path))
                    .and_then(|mut reader| reader.next_strings())
                    .unwrap_or_default();
                let other = |dep: &CargoDep| dep.package.as_deref().unwrap_or(&dep.name) != package.name;
                for name in names
                    .into_iter()
                    .filter(|name| member.manifest.deps.iter().any(|dep| dep.name == *name && other(dep)))
                {
                    for (known, found) in [(&mut tools, tool), (&mut files, file)] {
                        if !known.iter().any(|known| known == found) {
                            known.push(found.to_owned());
                        }
                    }
                    if !aliases.contains(&name) {
                        aliases.push(name);
                    }
                }
            }
        }
        if aliases.is_empty() {
            continue;
        }
        let lists = if tools.len() == 1 {
            "ignore list"
        } else {
            "ignore lists"
        };
        let reason = format!(
            "imported: {} {lists} ({})",
            crate::diagnostic::and(&tools),
            files.join(", ")
        );
        write!(
            text,
            "\n[[policy.allow.unused-dependencies]]\npackage = {}\naliases = {}\nreason = {}\n",
            quote(&package.name),
            toml::string_array(aliases),
            quote(&reason)
        )
        .unwrap_or_default();
    }
}

/// Warn when Cargo gives this member's tests extra features through other workspace members.
/// Subrosa runs the tests with the requested features.
fn unified_tests(
    member: &Member<'_>,
    incoming: &[(&Member<'_>, &CargoDep)],
    workspace: Option<&CargoWorkspace>,
    names: &Interner,
    (file, report): (&str, &mut Vec<Line>),
) {
    if !(member.package.crates.iter()).any(|krate| krate.kind == CrateKind::Test) {
        return;
    }
    let defaults = member.package.enabled(names, ["default"]);
    let (mut features, mut from) = (Vec::new(), Vec::new());
    for &(other, dep) in incoming {
        let mut added = dep.enabled_features(cargo::shared(dep, workspace));
        added.retain(|&feature| !defaults.contains(&Entry::Feature(feature)));
        let other = names.text(other.package.name);
        if !added.is_empty() && !from.contains(&other) {
            from.push(other);
        }
        added.retain(|feature| !features.contains(feature));
        features.extend(added);
    }
    if !features.is_empty() {
        let list = |items: &[&str]| {
            items
                .iter()
                .map(|item| format!("`{item}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let name = names.text(member.package.name);
        let why = format!(
            "Cargo builds each member in one build, so the tests of `{name}` get the features that {} enable. subrosa builds \
             them with the features that the request names (`--features`)",
            list(&from)
        );
        let what = format!("the features {} of the tests of `{name}`", list(&features));
        report.push(line("SR3004", file, what, &why));
    }
}

/// The root policy and each setting that needs review. Cargo-deny uses the first file in its search order.
async fn supply_policy(r: &mut impl Reads, root: &Path, until: Option<&str>) -> Result<(String, Vec<Line>), Failure> {
    let mut deny = None;
    for path in supply::DENY {
        if let Some(bytes) = r.read(&root.join(path)).await? {
            deny = Some((path, bytes));
            break;
        }
    }
    let audit = r.read(&root.join(supply::AUDIT)).await?;
    let vet = r.read(&root.join(crate::format::vet::FILES[0])).await?.is_some();
    let (mut policy, mut lines, reviews) = supply::convert(
        [
            deny.as_ref().map(|(path, bytes)| (*path, &bytes[..])),
            audit.as_deref().map(|bytes| (supply::AUDIT, &bytes[..])),
        ],
        &mut supply::Exceptions::ending(until),
    );
    lines.extend(reviews);
    if vet {
        policy.push_str("cargo-vet = true\n");
        if let Err(why) = supply::vet(r, root).await? {
            lines.push(line("SR3003", "supply-chain/", "the Cargo Vet policy".into(), &why));
        }
    }
    Ok((policy, lines))
}

/// An audit must refuse a policy that needs review before the trial selects a compiler.
pub(crate) async fn audit_policy(r: &mut impl Reads, root: &Path) -> Result<(), Failure> {
    let (_, mut lines) = supply_policy(r, root, None).await?;
    if lines.iter().any(|line| line.diagnostic.code == "SR3006") {
        let configured = r
            .get::<super::config::Machine>(&"advisory-trust".to_owned())
            .await?
            .is_some();
        lines.retain_mut(|line| {
            if line.diagnostic.code == "SR3006" {
                line.diagnostic.code = "SR3003";
                return !configured;
            }
            true
        });
    }
    if !lines.is_empty() {
        return Err(supply::refuse(lines));
    }
    Ok(())
}

/// Selects rustfmt in the root manifest of `translation` when the native formatter refuses a key of a rustfmt
/// configuration of `packages`, so the project keeps its layout. SR8202 names each key, here and in the manifest.
async fn keep_rustfmt(
    r: &mut impl Reads,
    (root, packages): (&Path, &[crate::engine::Value<Package>]),
    translation: &mut Translation,
) -> Result<(), Failure> {
    let nightly = selects_nightly(r, root).await?;
    let mut dirs = BTreeSet::new();
    for package in packages {
        let names = r.names().read();
        let files = (package.crates.iter()).map(|krate| root.join(&package.dir).join(names.text(krate.path)));
        dirs.extend(files.filter_map(|file| file.parent().map(Path::to_owned)));
    }
    let mut refused: Vec<Diagnostic> = Vec::new();
    for dir in &dirs {
        let above = dir.ancestors().take_while(|dir| dir.starts_with(root));
        let Err(errors) = discover::format_settings(r, above, (None, nightly)).await else {
            continue;
        };
        for error in errors {
            // An error of another code stops rustfmt too, and `sr fmt` gives it.
            if error.code == "SR8202" && !refused.contains(&error) {
                refused.push(error);
            }
        }
    }
    let Some((_, text)) = translation.files.first_mut().filter(|_| !refused.is_empty()) else {
        return Ok(());
    };
    text.push_str("\n[format]\n");
    for mut diagnostic in refused {
        // The manifest and the report name the file from the root.
        if let Some(source) = diagnostic.source.take() {
            let file = Path::new(&source.name);
            let shown = slashed(file.strip_prefix(root).unwrap_or(file));
            diagnostic.message = diagnostic.message.replace(&source.name, &shown);
        }
        writeln!(text, "# {} (SR8202).", diagnostic.message).unwrap_or_default();
        diagnostic.severity = Severity::Warning;
        diagnostic.labels.clear();
        diagnostic.notes = vec!["the import selects rustfmt with `[format] engine = \"rustfmt\"`".to_owned()];
        diagnostic.help.truncate(1);
        translation.report.push(diagnostic.into());
    }
    text.push_str("engine = \"rustfmt\"\n");
    Ok(())
}

/// Everything import reads from the Cargo workspace at an absolute root and its Cargo and rustup build configuration,
/// with the variables of the environment. Gives the translation and each member package as Cargo lowers it, keyed by directory.
/// `revisions` gives the full revision of each short `rev`, and `until` the day on which an import ends an exception with
/// no date.
///
/// # Errors
///
/// SR1001 for a manifest that cannot be read, and for a configuration file that is not UTF-8 or not TOML. SR1003 for a
/// value that Cargo rejects. SR0012 for a file that exists but cannot be read, and SR0016 for a variable that is not
/// UTF-8.
pub(crate) async fn plan(
    r: &mut impl crate::engine::Reads,
    root: &Path,
    mut revisions: Vec<(String, String)>,
    until: Option<&str>,
) -> Result<(Translation, Vec<(String, crate::engine::Value<Package>)>), Failure> {
    let root = root.to_path_buf();
    let membership = r.get::<CargoMembership>(&root).await?;
    let members::Membership {
        members,
        defaults,
        visits,
        ..
    } = membership.as_ref();
    let walk = walk(r, &root, (members, members.len() != visits.len())).await?;
    let configs: Vec<(&str, Document<'_>)> = (walk.configs.iter())
        .map(|read| read.document().map(|document| (&*read.file, document)))
        .collect::<Result<_, _>>()?;
    // The tables of the configuration file of the root in the form of `Cargo.toml`, and the package at each path of
    // `paths`, as Cargo reads it from the root.
    let mut config = CargoManifest::default();
    let mut paths = Vec::new();
    let project = (walk.configs.first().zip(configs.first())).filter(|_| walk.project);
    if let Some((read, (file, document))) = project {
        config = cargo::config_tables(file, &read.bytes)?;
        let list = document.array(document.root(), "paths").ok().flatten();
        for node in list.into_iter().flat_map(|list| document.items(list)) {
            if let Value::String(path) = &node.value {
                let packages = r.get::<CargoPaths>(&(root.clone(), path.to_string())).await?;
                paths.push((path.to_string(), (*packages).clone()));
            }
        }
    }
    for (file, document) in &configs {
        if let Some(source) = cargo::url_patch(document) {
            return Err(cargo::patch_error(file, source));
        }
    }
    let mut manifests = Vec::new();
    let mut comments = Vec::new();
    let mut packages = Vec::new();
    let mut discovers = Vec::new();
    let mut layouts = Vec::new();
    let file = project.map(|(read, _)| read.file.clone());
    for cargo::Member { dir, name, .. } in members.iter() {
        let bytes = r.read(&root.join(dir).join("Cargo.toml")).await?;
        let bytes = bytes.as_deref().map_or(&[][..], |bytes| &bytes[..]);
        let manifest = cargo::read(Path::new(dir), bytes)?;
        if let Some(source) = &manifest.url_patch {
            return Err(cargo::patch_error(&display(Path::new(dir), "Cargo.toml"), source));
        }
        comments.push(comments_of(bytes));
        let package = (r.get::<CargoMember>(&(root.clone(), dir.clone(), file.clone()))).await?;
        // Native discovery finds the kinds that Cargo discovers. Each kind is the native default.
        // A library at `src/lib.rs` with the name of the package is the library that native discovery finds.
        let discover = (manifest.package.as_ref())
            .map(|cargo| {
                let mut kinds = cargo::discovered(&manifest, cargo, package.edition);
                let library = (manifest.targets.iter()).any(|target| {
                    target.kind == CrateKind::Lib
                        && target.name.as_ref().is_none_or(|name| *name == cargo.name)
                        && target.path.as_deref().is_none_or(|path| path == "src/lib.rs")
                });
                if library && !kinds.contains(&CrateKind::Lib) {
                    kinds.insert(0, CrateKind::Lib);
                }
                let names = r.names().read();
                for krate in package
                    .crates
                    .iter()
                    .filter(|krate| missing_requirement(krate, &package, &names).is_some())
                {
                    kinds.retain(|kind| !kind.matches(krate.kind));
                }
                kinds
            })
            .filter(|kinds| kinds[..] != discover::KINDS[..]);
        // Two test crates or more where Cargo discovers them keep its layout, a legacy form. One is a
        // declared crate.
        let discovered = {
            let names = r.names().read();
            (package.crates.iter())
                .filter(|krate| krate.kind == CrateKind::Test && cargo_test(names.text(krate.path)))
                .count()
        };
        let tests = discover.as_ref().is_none_or(|kinds| kinds.contains(&CrateKind::Test));
        let cargo_tests = tests && discovered >= 2;
        let key = (root.join(dir), name.clone(), (discover.clone(), cargo_tests));
        layouts.push(r.get::<discover::Layout>(&key).await?);
        discovers.push((discover, cargo_tests));
        manifests.push(manifest);
        packages.push(package);
    }
    let nextest = r.read(&root.join(nextest::FILE)).await?;
    let (supply, mut lines) = supply_policy(r, &root, until).await?;
    // A virtual workspace has no root package, so its manifest is not a member.
    let virtual_root;
    let root_manifest = match members.iter().position(|member| member.dir.is_empty()) {
        Some(index) => (&manifests[index], &comments[index]),
        None => {
            let bytes = r.read(&root.join("Cargo.toml")).await?;
            let bytes = bytes.as_deref().map_or(&[][..], |bytes| &bytes[..]);
            virtual_root = (cargo::read(Path::new(""), bytes)?, comments_of(bytes));
            if let Some(source) = &virtual_root.0.url_patch {
                return Err(cargo::patch_error("Cargo.toml", source));
            }
            (&virtual_root.0, &virtual_root.1)
        }
    };
    let mut spelled = Vec::new();
    for dir in cargo::absolute(&root, manifests.iter().chain([root_manifest.0, &config])) {
        let name = r
            .get::<crate::project::Inside>(&(Arc::from(root.as_path()), dir.clone()))
            .await?;
        spelled.push((dir, (*name).clone()));
    }
    let toolchain = (walk.toolchain.as_ref())
        .map(|read| {
            read.toolchain()
                .map(|toolchain| (&*read.file, toolchain, comments_of(&read.bytes)))
        })
        .transpose()?;
    let channel = toolchain
        .as_ref()
        .and_then(|(_, toolchain, _)| toolchain.channel())
        .map(str::to_owned);
    let selection = super::Root {
        dir: Arc::from(root.as_path()),
        workspace: root_manifest.0.workspace.is_some(),
        trial: None,
        deps: false,
    };
    let key = (selection, channel, walk.rustup.clone());
    let (line_tables, nightly) = *r.get::<crate::toolchain::CargoDefaults>(&key).await?;
    let inherited = Inherited {
        toolchain,
        line_tables,
        nightly,
        configs,
        config,
        paths,
        supply,
        clippy: until.is_some() && runs_clippy(r, &root).await?,
        nextest: nextest.as_deref().map(|bytes| &bytes[..]),
        walk: &walk,
        spelled,
    };
    // The trybuild tests of each member that become `ui` crates, and what became of each use of trybuild.
    let (mut converted, mut whole) = (Vec::new(), Vec::new());
    for (index, member) in members.iter().enumerate() {
        let (sets, more, uses) = trybuild(r, (&root, &member.dir), (&packages[index], &layouts[index].0)).await?;
        whole.push(uses);
        converted.push(sets);
        lines.extend(more);
    }
    // A package of `cargo fuzz init` beside a member is the root of its own workspace, which the import takes only at
    // `fuzz/` of the root.
    for member in members.iter() {
        let dir = rooted(Path::new(&member.dir), FUZZ);
        if members.binary_search_by(|held| held.dir.cmp(&dir)).is_ok() {
            continue;
        }
        let Some(bytes) = r.read(&root.join(&dir).join("Cargo.toml")).await? else {
            continue;
        };
        let package = (cargo::read(Path::new(&dir), &bytes).ok()).and_then(|manifest| manifest.package);
        if let Some(package) = package.filter(cargo::CargoPackage::fuzz) {
            let why =
                "the import takes a package of cargo-fuzz as a member, or at `fuzz/` of the root as the domain `fuzz`";
            let what = format!("the package `{}` of cargo-fuzz", package.name);
            lines.push(line("SR3002", &display(Path::new(&dir), "Cargo.toml"), what, why));
        }
    }
    let members_view: Vec<Member<'_>> = (members.iter().enumerate())
        .map(|(index, member)| Member {
            dir: &member.dir,
            manifest: &manifests[index],
            package: &packages[index],
            discover: discovers[index].0.as_deref(),
            cargo_tests: discovers[index].1,
            native: &layouts[index].0,
            converted: &converted[index],
            comments: &comments[index],
        })
        .collect();
    // Both locks supply short Git revisions before any remote lookup. Each workspace keeps its own path base.
    let config = &inherited.config;
    let primary = cargo_lock(r, &root, "", (config, root_manifest.0)).await?;
    let independent = match members_view
        .iter()
        .find(|member| apart(root_manifest.0, member.dir, member.manifest))
    {
        Some(member) => cargo_lock(r, &root, member.dir, (config, member.manifest)).await?,
        None => None,
    };
    revisions.extend(git_revisions(primary.as_ref()));
    revisions.extend(git_revisions(independent.as_ref()));
    let mut translation = translate(
        &root,
        root_manifest,
        (&members_view, members, defaults.as_deref()),
        inherited,
        &r.names().read(),
        CargoLocks {
            root: primary,
            independent,
            revisions,
        },
        visits,
    )?;
    translation.report.extend(lines);
    (translation.report).extend(census(r, &root, (members, &packages), &whole).await?);
    keep_rustfmt(r, (&root, &packages), &mut translation).await?;
    let packages = (members.iter())
        .map(|member| member.dir.clone())
        .zip(packages)
        .collect();
    Ok((translation, packages))
}

mod nextest;
pub(super) mod supply;
pub(crate) use supply::{PolicyAction, export_policy, has_cargo_policy, native_policy, review_day, vet};
pub(crate) mod table;
#[cfg(test)]
mod tests;
