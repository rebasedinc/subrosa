//! The files that the archive of a package takes from the checkout, and the commit that holds them.

use std::path::{Path, PathBuf};

use super::{Reason, below, joined, member, unholdable};
use crate::{
    diagnostic::Diagnostic,
    engine::{
        Cx, Failure, Query, Reads, Value,
        inputs::{DirEntries, PathKind, RealPath, followed},
    },
    format::{
        gitignore::{self, Pattern},
        state::persist,
    },
    project::{self, Load, Root},
    resolve,
    sys::fs::{EntryKind, normal, slashed},
    vcs::{Checkout, CheckoutState, GitDir},
};

/// The pattern of each hidden file, which the first line of `exclude` holds for a package with no `include`.
const HIDDEN: &str = ".*";

/// The patterns of the files of a native project at the top of a package, which no archive takes.
const NATIVE: [&str; 2] = ["/subrosa.toml", "/subrosa*.lock"];

/// The patterns of the files at the top of a package that `sr` and Cargo generate for an archive.
const GENERATED: [&str; 3] = ["/Cargo.toml", "/Cargo.lock", "/.cargo_vcs_info.json"];

/// The `include` and the `exclude` of a `Cargo.toml` with which `cargo package` selects the files that `sr package`
/// selects with `include` and `exclude`. Cargo reads no `exclude` beside `include`, so a `!` line of `include` then takes
/// the place of each pattern of `exclude`. `None` for an `exclude` that gives a path back with `!` beside `include`.
pub(crate) fn cargo_lists(include: &[String], exclude: &[String]) -> Option<(Vec<String>, Vec<String>)> {
    if include.is_empty() {
        let own = NATIVE.iter().map(ToString::to_string);
        let exclude = [HIDDEN.to_owned()].into_iter().chain(exclude.iter().cloned());
        return Some((Vec::new(), exclude.chain(own).collect()));
    }
    if exclude.iter().any(|line| line.starts_with('!')) {
        return None;
    }
    let listed = patterns(include.iter().map(String::as_str));
    let own = (NATIVE.iter())
        .filter(|line| gitignore::takes(&listed, &line.trim_start_matches('/').replace('*', ""), false) == Some(true))
        .map(|line| format!("!{line}"));
    let excluded = exclude.iter().flat_map(|line| gitignore::given_back(line));
    Some((include.iter().cloned().chain(excluded).chain(own).collect(), Vec::new()))
}

/// The patterns of `lines`, which the reader of the manifest took.
fn patterns<'l>(lines: impl Iterator<Item = &'l str>) -> Vec<Pattern> {
    lines
        .map(|line| {
            let pattern = Pattern::parse(line).ok().flatten();
            pattern.expect("a pattern that the reader of the manifest took")
        })
        .collect()
}

/// The hidden files that `cargo package` takes from the package `name` at `dir` below the root at the real path `real`,
/// with `exclude` and no `include`, and that `sr package` leaves out: each topmost hidden path from the package, in
/// order, with a `/` at the end of a directory. Outside a repository Cargo takes no hidden file either.
///
/// # Errors
///
/// Those of the selection of [`Files`].
pub(crate) async fn hidden(
    r: &mut impl Reads,
    (name, real, dir): (&str, &Path, &Path),
    exclude: &[String],
) -> Result<Vec<String>, Failure> {
    let mut checkouts = Checkouts::of(r, real, dir).await?;
    if checkouts.0.is_empty() {
        return Ok(Vec::new());
    }
    let listed = exclude.iter().map(String::as_str);
    let lists = (Vec::new(), patterns(listed.chain(NATIVE).chain(GENERATED)));
    let (files, _) = walk(r, (name, real, &slashed(dir)), &lists, &mut checkouts).await?;
    let mut hidden: Vec<String> = (files.iter())
        .filter_map(|(path, ..)| {
            let mut end = 0;
            for part in path.split('/') {
                end += part.len();
                if part.starts_with('.') {
                    // A directory keeps the `/` behind its name.
                    return path.get(..(end + 1).min(path.len())).map(str::to_owned);
                }
                end += 1;
            }
            None
        })
        .collect();
    hidden.sort_unstable();
    hidden.dedup();
    Ok(hidden)
}

/// The files of the archive of a member, keyed by the root and the name of the member.
#[derive(Debug)]
pub(crate) struct Files;

/// A file of an archive: its path in the archive, its file relative to the root with `/`, and the rule that selects it.
type File = (String, String, Reason);

/// What the archive of a package takes from the checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    /// Each file, in byte order of its path in the archive.
    pub(super) files: Vec<File>,
    /// The path of the readme in the archive.
    pub(super) readme: Option<String>,
    /// The path of the license file in the archive.
    pub(super) license: Option<String>,
    /// The commit of `HEAD` as hex, and the directory of the package from the top of its repository. `None` when no commit
    /// names the archive: with no repository, with no commit in it, and for a package that Git ignores.
    pub(crate) commit: Option<(String, String)>,
    /// Each file that the archive takes, or that gives its `Cargo.toml` or its `Cargo.lock`, and that differs from the
    /// commit: its path from the root, and whether Git ignores it. Empty when no commit names the archive.
    pub(crate) uncommitted: Vec<(String, bool)>,
}

persist!(Selection {
    files,
    readme,
    license,
    commit,
    uncommitted
});

impl Query for Files {
    const NAME: &'static str = "PackageFiles";
    type Key = (Root, String);
    type Value = Selection;

    async fn compute(cx: &mut Cx<'_>, (root, name): &Self::Key) -> Result<Selection, Failure> {
        let (package, domain) = member(cx, root, name).await?;
        let real = project::real(cx, root).await?;
        let dir = slashed(&package.dir);
        let mut checkouts = Checkouts::of(cx, &real, &package.dir).await?;
        let commit = checkouts.commit(&dir);
        let hidden = package.include.is_empty().then_some(HIDDEN);
        let exclude = hidden.into_iter().chain(package.exclude.iter().map(String::as_str));
        let lists = (
            patterns(package.include.iter().map(String::as_str)),
            patterns(exclude.chain(NATIVE).chain(GENERATED)),
        );
        let (mut files, mut targets) = walk(cx, (name, &real, &dir), &lists, &mut checkouts).await?;
        // The readme and the license file enter without a pattern, because the published manifest names them. One outside
        // the package goes to the top of the archive.
        let docs = [&package.readme, &package.license_file]
            .map(|path| path.as_deref().map(|path| slashed(&normal(&package.dir.join(path)))));
        for (source, reason) in docs.iter().zip([Reason::Readme, Reason::License]) {
            let Some(source) = source else {
                continue;
            };
            let inside = below(&dir, source);
            let refused = if Path::new(source).is_absolute() || source.starts_with("..") {
                Some("is outside the root of the workspace")
            } else if inside.is_none() && source.split('/').any(|part| part.starts_with('.')) {
                Some("is a hidden file of the workspace")
            } else {
                None
            };
            if let Some(rule) = refused {
                return Err(vec![unholdable(name, source, rule)]);
            }
            let path = inside.or_else(|| source.rsplit('/').next()).unwrap_or(source);
            match files.iter_mut().find(|(known, ..)| known == path) {
                Some((_, known, rule)) if known == source => *rule = reason,
                Some(_) => {
                    let rule = format!(
                        "is a file of the package, and its {} `{source}` takes that name",
                        reason.as_str()
                    );
                    return Err(vec![unholdable(name, path, &rule)]);
                }
                None => {
                    targets.extend(target(cx, (name, &real), path, source).await?);
                    files.push((path.to_owned(), source.clone(), reason));
                }
            }
        }
        files.sort_unstable();
        let place = |source: &Option<String>| {
            let source = source.as_ref()?;
            (files.iter().find(|(_, known, _)| known == source)).map(|(path, ..)| path.clone())
        };
        let [readme, license] = docs.each_ref().map(place);
        let mut uncommitted = Vec::new();
        if commit.is_some() {
            let taken = files.iter().map(|(_, source, _)| source.clone()).chain(targets);
            uncommitted.extend(taken.filter_map(|path| checkouts.differs(&path).map(|ignored| (path, ignored))));
            // A project can keep its lock out of Git.
            let outline = cx.get::<Load>(root).await?;
            let lock = resolve::file(domain, &outline.domains[domain].name);
            let made = [joined(&dir, crate::MANIFEST), crate::MANIFEST.to_owned(), lock];
            uncommitted.extend(
                made.into_iter()
                    .filter(|path| checkouts.differs(path) == Some(false))
                    .map(|path| (path, false)),
            );
            uncommitted.sort_unstable();
            uncommitted.dedup();
        }
        Ok(Selection {
            files,
            readme,
            license,
            commit,
            uncommitted,
        })
    }
}

/// The checkouts that hold the files of a package, each with its directory relative to the root with `/`: that of the
/// root, then each one below it.
#[derive(Default)]
struct Checkouts(Vec<(String, Value<Checkout>)>);

impl Checkouts {
    /// The checkout of the root at the real path `real`, and each one from there to the package at `dir`. None when Git
    /// ignores the manifest of the package, because no commit then holds the package.
    async fn of(r: &mut impl Reads, real: &Path, dir: &Path) -> Result<Self, Failure> {
        let mut checkouts = Self::default();
        if r.get::<GitDir>(&real.to_path_buf()).await?.is_some() {
            checkouts.enter(r, real, String::new()).await?;
        }
        let mut place = PathBuf::new();
        for name in dir {
            place.push(name);
            let entry = real.join(&place).join(".git");
            if r.get::<PathKind>(&entry).await?.is_some() {
                checkouts.enter(r, real, slashed(&place)).await?;
            }
        }
        if checkouts.differs(&joined(&slashed(dir), crate::MANIFEST)) == Some(true) {
            checkouts.0.clear();
        }
        Ok(checkouts)
    }

    /// Adds the checkout at `dir`.
    async fn enter(&mut self, r: &mut impl Reads, real: &Path, dir: String) -> Result<(), Failure> {
        let checkout = r.get::<CheckoutState>(&real.join(&dir)).await?;
        self.0.push((dir, checkout));
        Ok(())
    }

    /// The commit of the last checkout, and the path of `dir` from the top of its repository.
    fn commit(&self, dir: &str) -> Option<(String, String)> {
        let (at, checkout) = self.0.last()?;
        let path = joined(&checkout.prefix, below(at, dir)?);
        Some((checkout.commit.clone()?, path.trim_end_matches('/').to_owned()))
    }

    /// Whether `path`, relative to the root, differs from its commit ([`Checkout::differs`]). A checkout is one path of the
    /// checkout around it, such as a submodule at another commit.
    fn differs(&self, path: &str) -> Option<bool> {
        (self.0.iter().rev()).find_map(|(dir, checkout)| checkout.differs(below(dir, path)?))
    }
}

/// The files that the package `name` at `dir`, relative to the root at the real path `real`, takes from its directory,
/// then the file that each link of them names. `include` selects them, also a file that Git ignores. An empty one selects
/// each file that Git does not ignore. `exclude` leaves a file out. The directory of another package and one of caches
/// stay out. The walk matches a path as UTF-8 text.
///
/// # Errors
///
/// SR4012 for a link to a directory. SR5067 for a file whose path is not UTF-8, as Cargo refuses it. The errors of
/// [`target`], and those of a listing.
async fn walk(
    r: &mut impl Reads,
    (name, real, dir): (&str, &Path, &str),
    (include, exclude): &(Vec<Pattern>, Vec<Pattern>),
    checkouts: &mut Checkouts,
) -> Result<(Vec<File>, Vec<String>), Failure> {
    let implicit = include.is_empty();
    // A `!` can give a file back from an excluded directory, so the walk then enters each one.
    let closed = exclude.iter().all(Pattern::takes);
    let excluded = |path: &str, dir: bool| gitignore::takes(exclude, path, dir) == Some(true);
    let base = real.join(dir);
    let (mut files, mut targets) = (Vec::new(), Vec::new());
    let mut pending = vec![PathBuf::new()];
    while let Some(at) = pending.pop() {
        let path = base.join(&at);
        let entries = r.get::<DirEntries>(&path).await?;
        if !at.as_os_str().is_empty() {
            let holds = |file: &&str| {
                (entries.iter().flatten()).any(|entry| entry.kind != EntryKind::Dir && *entry.name == **file)
            };
            if ["CACHEDIR.TAG", "Cargo.toml", crate::MANIFEST].iter().any(holds) {
                continue;
            }
            if entries.iter().flatten().any(|entry| entry.name == ".git") {
                checkouts.enter(r, real, joined(dir, &slashed(&at))).await?;
            }
        }
        for entry in entries.iter().flatten().filter(|entry| entry.name != ".git") {
            let child = at.join(entry.name);
            let text = slashed(&child);
            let source = joined(dir, &text);
            let ignored = implicit && checkouts.differs(&source) == Some(true);
            if entry.kind == EntryKind::Dir {
                if !ignored && !(closed && excluded(&text, true)) {
                    pending.push(child);
                }
                continue;
            }
            let kind = followed(r, &path, entry).await?;
            let is_dir = kind == EntryKind::Dir;
            let taken = match implicit {
                true => !ignored,
                false => gitignore::takes(include, &text, is_dir) == Some(true),
            };
            if !taken || excluded(&text, is_dir) || kind == EntryKind::Other {
                continue;
            }
            if is_dir {
                let error = Diagnostic::error("SR4012", format!("`{text}` is a link to a directory"));
                let help = "a package holds no link to a directory: copy the directory, or leave it out";
                return Err(vec![error.help(help)]);
            }
            if child.to_str().is_none() {
                let error = project::not_utf8(&child, "a registry archive holds each path as UTF-8 text");
                return Err(vec![error.help("or leave it out with `exclude`")]);
            }
            if entry.kind != EntryKind::File {
                targets.extend(target(r, (name, real), &text, &source).await?);
            }
            let rule = if implicit { Reason::Default } else { Reason::Include };
            files.push((text, source, rule));
        }
    }
    Ok((files, targets))
}

/// The file that `source` names, relative to the root at the real path `root`: another one when `source` is a link. The
/// archive of the package `name` holds its bytes at `path`. `None` when nothing is there.
///
/// # Errors
///
/// SR4012 for a link to a file outside the root, or to a hidden file of the root, such as an `.env` file. No rule of the
/// selection takes those bytes.
async fn target(
    r: &mut impl Reads,
    (name, root): (&str, &Path),
    path: &str,
    source: &str,
) -> Result<Option<String>, Failure> {
    let target = r.get::<RealPath>(&root.join(source)).await?;
    let Some(target) = target.as_deref() else {
        return Ok(None);
    };
    let hidden = |below: &Path| below.iter().any(|part| part.as_encoded_bytes().starts_with(b"."));
    let why = match target.strip_prefix(root) {
        Err(_) => "which is outside the root of the workspace",
        Ok(below) if hidden(below) && slashed(below) != source => "which is a hidden file of the workspace",
        Ok(below) => return Ok(Some(slashed(below))),
    };
    let message = format!("`{path}` of `{name}` is a link to `{}`, {why}", target.display());
    Err(vec![
        Diagnostic::error("SR4012", message).help("copy the file into the package, or remove the link"),
    ])
}
