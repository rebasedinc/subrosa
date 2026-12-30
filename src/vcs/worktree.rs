//! Reads of the worktree of the user: its comparison with a base commit. They also give the Cargo files
//! that the index of its checkout holds. Each git process runs in the repository of the user with no optional
//! lock. No command compares a tree with the worktree, so no command refreshes and writes the index. No hook runs, and
//! no transport runs, so no read fetches history. The paths of git stay in their bytes.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

use super::{Git, Kind, Revision, git::text};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Domain, Encoder},
    engine::{
        Cx, Failure, Query,
        inputs::{PathKind, Written, kind_value},
    },
    format::{native, state::persist},
    sys::{
        fs::{self, EntryKind},
        process::Status,
        rt,
    },
};

/// The tracked Rust sources and expected diagnostics in this project. Missing inventory requires a full case run.
pub(crate) async fn case_files(runtime: &rt::Context, dir: &Path, store: &Path, tally: &mut Tally) -> Vec<String> {
    let Ok(git) = Git::find(runtime, store, std::env::vars_os().collect()).await else {
        return Vec::new();
    };
    let args = [
        "ls-files",
        "-z",
        "--cached",
        "--",
        ":(glob)**/*.rs",
        ":(glob)**/*.stderr",
    ];
    let Ok((true, out, _)) = read(runtime, (&git, tally), (dir, store), &args).await else {
        return Vec::new();
    };
    let mut paths: Vec<_> = out
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .filter_map(|path| std::str::from_utf8(path).ok().map(str::to_owned))
        .collect();
    paths.sort_unstable();
    paths
}

/// The most bytes of one listing of git that a comparison reads.
const LISTED: u64 = 16 << 20;

/// How a comparison selects its base commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Base {
    /// The commit that a revision names.
    Exact(String),
    /// The one merge base of the commit that a revision names and `HEAD`.
    MergeBase(String),
}

impl Base {
    /// The base that `text` spells: `<revision>...` selects the merge base with `HEAD`, as in `git diff`.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text.strip_suffix("...") {
            Some(revision) => Self::MergeBase(revision.to_owned()),
            None => Self::Exact(text.to_owned()),
        }
    }

    /// The revision as the request spells it.
    #[must_use]
    pub fn revision(&self) -> &str {
        match self {
            Self::Exact(revision) | Self::MergeBase(revision) => revision,
        }
    }
}

/// The worktree and a base commit, each resolved once, and each path between them. The head is the
/// worktree with its untracked files, as a build reads it. Ignored files are part of neither endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    /// The real path of the top of the worktree.
    pub root: PathBuf,
    /// The real path of the git directory of the worktree.
    pub git: PathBuf,
    /// The base commit.
    pub base: Revision,
    /// The commit of `HEAD`. `None` on a branch with no commit.
    pub head: Option<Revision>,
    /// Whether the index holds a change against `HEAD`.
    pub staged: bool,
    /// Whether the worktree holds a change against the index.
    pub unstaged: bool,
    /// Whether the worktree holds a file that git neither tracks nor ignores.
    pub untracked: bool,
    /// Each path whose entry differs between the base and the worktree, in path order.
    pub changes: Vec<Change>,
    /// Each directory whose entries differ between the base and the worktree, in path order, with `/`. An entry
    /// appears, disappears, or changes its kind. `""` names the root.
    pub listings: Vec<Vec<u8>>,
}

/// The git processes that a comparison started, and the bytes of their output that it read.
#[derive(Debug, Default)]
pub struct Tally {
    /// The git processes.
    pub processes: u32,
    /// The bytes of their output.
    pub read: u64,
}

impl Tally {
    fn count(&mut self, bytes: usize) {
        self.processes += 1;
        self.read += bytes as u64;
    }
}

/// One path whose entry differs between the base and the worktree. A rename is a deletion and an addition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// Its path below the root, with `/`, in the bytes of git.
    pub path: Vec<u8>,
    /// Its kind in the base. `None` when the base has no entry.
    pub before: Option<Kind>,
    /// Its kind in the worktree. `None` when the worktree has no entry. An untracked repository is a gitlink.
    pub after: Option<Kind>,
}

/// Why no comparison is available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// No repository holds the directory, or git cannot read it. It holds the words of git.
    Repository(String),
    /// The revision names no commit in the repository.
    Revision(String),
    /// A merge base needs the complete history, and the clone is shallow.
    Shallow,
    /// `HEAD` and the revision have no merge base.
    NoMergeBase,
    /// `HEAD` and the revision have more than one merge base: each one, in order.
    MergeBases(Vec<Revision>),
    /// git cannot compare the base with the worktree, because an object is missing. It holds the words of git.
    Incomplete(String),
    /// A listing of git holds more than 16 MiB.
    Unbounded,
}

impl Unavailable {
    /// The stable name of the reason in a record.
    #[must_use]
    pub const fn reason(&self) -> &'static str {
        match self {
            Self::Repository(_) => "no-vcs",
            Self::Revision(_) => "unknown-revision",
            Self::Shallow => "shallow-history",
            Self::NoMergeBase => "no-merge-base",
            Self::MergeBases(_) => "ambiguous-merge-base",
            Self::Incomplete(_) => "incomplete-history",
            Self::Unbounded => "unbounded-changes",
        }
    }

    /// The reason as a sentence.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Repository(said) => format!("no git repository is readable here: {said}"),
            Self::Revision(revision) => format!("`{revision}` names no commit in this repository"),
            Self::Shallow => "the clone is shallow, so it cannot prove a merge base".to_owned(),
            Self::NoMergeBase => "`HEAD` and the revision have no merge base".to_owned(),
            Self::MergeBases(bases) => {
                let bases: Vec<String> = bases.iter().map(Revision::to_string).collect();
                format!(
                    "`HEAD` and the revision have {} merge bases: {}",
                    bases.len(),
                    bases.join(", ")
                )
            }
            Self::Incomplete(said) => format!("git cannot compare the base with the worktree: {said}"),
            Self::Unbounded => "the changes exceed 16 MiB of git output".to_owned(),
        }
    }
}

/// Compares the worktree that holds `dir` with `base`. Resolves the base once, then reads the state of
/// the index and the worktree, then the changes between the base and the index, then the directories of the additions
/// in the base. The changes of the worktree come from the status, which compares content in memory and writes no index. Starts four
/// git processes, one more for a merge base, and one more for the directories of additions. Each one runs with
/// `core.hooksPath` below `hooks`, which does not exist, and may run no transport. `tally` takes each process and the
/// bytes of its output, also when no comparison is available.
///
/// Do not read the index and the trees in this process: most of the time of the status is its walk of the worktree for
/// untracked files, which such a read needs too.
///
/// # Errors
///
/// Why no comparison is available.
pub async fn compare(
    context: &rt::Context,
    (git, tally): (&Git, &mut Tally),
    (dir, hooks): (&Path, &Path),
    base: &Base,
) -> Result<Comparison, Unavailable> {
    let top = [
        "rev-parse",
        "--show-toplevel",
        "--absolute-git-dir",
        "--is-shallow-repository",
    ];
    let (ok, out, said) = read(context, (git, &mut *tally), (dir, hooks), &top).await?;
    let mut lines = out.split(|&byte| byte == b'\n');
    let shallow = lines.clone().nth(2) == Some(&b"true"[..]);
    let (top, dot) = (lines.next().and_then(native), lines.next().and_then(native));
    let real = context
        .blocking(0, move || Some((fs::real(&top?).ok()?, fs::real(&dot?).ok()?)))
        .await;
    let Some((root, dot)) = real.filter(|_| ok) else {
        return Err(Unavailable::Repository(said));
    };
    let commit = format!("{}^{{commit}}", base.revision());
    let verify = ["rev-parse", "--verify", "--quiet", "--end-of-options", &commit];
    let (_, out, _) = read(context, (git, &mut *tally), (&root, hooks), &verify).await?;
    let named = std::str::from_utf8(&out)
        .ok()
        .and_then(|hex| Revision::of_hex(hex.trim()));
    let named = named.ok_or_else(|| Unavailable::Revision(base.revision().to_owned()))?;
    let base = match base {
        Base::Exact(_) => named,
        Base::MergeBase(_) if shallow => return Err(Unavailable::Shallow),
        Base::MergeBase(_) => {
            let hex = named.hex();
            let (_, out, _) = read(
                context,
                (git, &mut *tally),
                (&root, hooks),
                &["merge-base", "--all", &hex, "HEAD"],
            )
            .await?;
            let mut bases: Vec<Revision> = (String::from_utf8_lossy(&out).lines())
                .filter_map(|line| Revision::of_hex(line.trim()))
                .collect();
            bases.sort();
            match bases.as_slice() {
                [] => return Err(Unavailable::NoMergeBase),
                [one] => *one,
                _ => return Err(Unavailable::MergeBases(bases)),
            }
        }
    };
    let status = [
        "--no-optional-locks",
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--untracked-files=all",
        "--ignore-submodules=none",
        "--no-renames",
    ];
    let (ok, out, said) = read(context, (git, &mut *tally), (&root, hooks), &status).await?;
    if !ok {
        return Err(Unavailable::Repository(said));
    }
    let mut comparison = Comparison {
        root,
        git: dot,
        base,
        head: None,
        staged: false,
        unstaged: false,
        untracked: false,
        changes: Vec::new(),
        listings: Vec::new(),
    };
    let (moved, untracked) = state(&out, &mut comparison);
    // The index side of `diff` reads no worktree, so no stat of a worktree file can make git refresh the index.
    let hex = base.hex();
    let diff = [
        "--no-optional-locks",
        "diff",
        "--cached",
        "--raw",
        "-z",
        "--no-renames",
        "--no-abbrev",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=none",
        "--no-relative",
        &hex,
        "--",
    ];
    let (ok, out, said) = read(context, (git, &mut *tally), (&comparison.root, hooks), &diff).await?;
    let indexed = (ok.then(|| changes(&out)).flatten()).ok_or(Unavailable::Incomplete(said))?;
    let mut changes: BTreeMap<Vec<u8>, (Option<Kind>, Option<Kind>)> = (indexed.into_iter())
        .map(|change| (change.path, (change.before, change.after)))
        .collect();
    for (path, index, worktree) in moved {
        changes.entry(path).or_insert((index, index)).1 = worktree;
    }
    let at = comparison.root.clone();
    let added = context
        .blocking(0, move || {
            (untracked.into_iter())
                .map(|path| {
                    let after = native(&path).and_then(|name| added(&at.join(name)));
                    (path.strip_suffix(b"/").map(<[u8]>::to_vec).unwrap_or(path), after)
                })
                .collect::<Vec<_>>()
        })
        .await;
    for (path, after) in added {
        changes.entry(path).or_insert((None, None)).1 = Some(after.unwrap_or(Kind::File(false)));
    }
    // A path that the index adds and the worktree deletes is at neither endpoint.
    comparison.changes = (changes.into_iter())
        .filter(|(_, (before, after))| before.is_some() || after.is_some())
        .map(|(path, (before, after))| Change { path, before, after })
        .collect();
    let listed = listings(
        context,
        (git, tally),
        (&comparison.root, hooks),
        base,
        &comparison.changes,
    )
    .await?;
    comparison.listings = listed;
    Ok(comparison)
}

/// Each directory whose entries differ between `base` and the worktree at `root`, from `changes`. A change of the kind
/// of a path changes the entries of its parent. A directory that only the worktree holds, or only the base, changes
/// the entries of its parent too. One `cat-file --batch-check` asks the base for the directories of the additions, and
/// the worktree answers for those of the deletions.
async fn listings(
    context: &rt::Context,
    (git, tally): (&Git, &mut Tally),
    (root, hooks): (&Path, &Path),
    base: Revision,
    changes: &[Change],
) -> Result<Vec<Vec<u8>>, Unavailable> {
    let kind = |kind: Option<Kind>| kind.as_ref().map(std::mem::discriminant);
    let mut listed = BTreeSet::new();
    let (mut added, mut removed) = (BTreeSet::new(), BTreeSet::new());
    for change in changes {
        if kind(change.before) != kind(change.after) {
            listed.insert(parent(&change.path));
        }
        let mut dir = parent(&change.path);
        while !dir.is_empty() {
            match (change.before, change.after) {
                (None, Some(_)) => added.insert(dir),
                // The blocking closure below owns each removed directory.
                (Some(_), None) => removed.insert(dir.to_vec()),
                _ => false,
            };
            dir = parent(dir);
        }
    }
    let hex = base.hex();
    let mut input = Vec::new();
    for &dir in &added {
        input.extend_from_slice(hex.as_bytes());
        input.push(b':');
        input.extend(dir.iter().map(|&byte| if byte == b'\n' { b'?' } else { byte }));
        input.push(b'\n');
    }
    if !added.is_empty() {
        let mut spec = git.spec(root, hooks, false, "", &["cat-file", "--batch-check"].map(OsStr::new));
        spec.stdin = Some(input);
        let ran = git.run(context, &spec, "cat-file").await;
        let ran = ran.map_err(|error| Unavailable::Incomplete(error.message.to_string()))?;
        if ran.status != Status::Exited(0) {
            return Err(Unavailable::Incomplete(text(&ran.stderr)));
        }
        let bytes = super::git::output(&ran.stdout).map_err(|error| Unavailable::Incomplete(error.to_string()))?;
        tally.count(bytes.len());
        let out = String::from_utf8_lossy(&bytes);
        let mut answers = out.lines();
        for &dir in &added {
            let held = answers.next().is_some_and(|answer| !answer.ends_with(" missing"));
            if !held || dir.contains(&b'\n') {
                listed.insert(parent(dir));
            }
        }
    }
    let root = root.to_path_buf();
    let gone: Vec<Vec<u8>> = context
        .blocking(0, move || {
            (removed.into_iter())
                .filter(|dir| native(dir).is_none_or(|dir| std::fs::symlink_metadata(root.join(dir)).is_err()))
                .collect()
        })
        .await;
    listed.extend(gone.iter().map(|dir| parent(dir)));
    Ok(listed.into_iter().map(<[u8]>::to_vec).collect())
}

/// The directory of the path `path` below the root, with `/`: `""` for the root.
fn parent(path: &[u8]) -> &[u8] {
    path.iter()
        .rposition(|&byte| byte == b'/')
        .map_or(&[], |at| &path[..at])
}

/// Runs `git <args>` in `dir` with no transport. Gives whether it exited with 0, its standard output, and the first line
/// of its standard error. [`Unavailable::Unbounded`] when its output holds more than [`LISTED`] bytes.
async fn read(
    context: &rt::Context,
    (git, tally): (&Git, &mut Tally),
    (dir, hooks): (&Path, &Path),
    args: &[&str],
) -> Result<(bool, Vec<u8>, String), Unavailable> {
    let words: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let spec = git.spec(dir, hooks, false, "", &words);
    let ran = (git.run(
        context,
        &spec,
        args.iter().find(|arg| !arg.starts_with('-')).unwrap_or(&""),
    ))
    .await
    .map_err(|error| Unavailable::Repository(error.message.to_string()))?;
    let mut out = Vec::new();
    let read = ran
        .stdout
        .reader()
        .and_then(|reader| reader.take(LISTED + 1).read_to_end(&mut out));
    tally.count(out.len());
    read.map_err(|error| Unavailable::Incomplete(error.to_string()))?;
    if out.len() as u64 > LISTED {
        return Err(Unavailable::Unbounded);
    }
    let stderr = text(&ran.stderr);
    let said = stderr.lines().find(|line| !line.trim().is_empty()).unwrap_or_default();
    Ok((ran.status == Status::Exited(0), out, said.trim().to_owned()))
}

/// What a status gives beside its flags: each path whose worktree differs from its index entry, with its kind in the
/// index and in the worktree, then the path of each untracked entry. An unmerged path has no kind in the index.
type State = (Vec<(Vec<u8>, Option<Kind>, Option<Kind>)>, Vec<Vec<u8>>);

/// Reads the output of `git status --porcelain=v2 -z --branch` into `comparison`: the commit of `HEAD`, and whether the
/// index, the worktree, and untracked files hold changes.
fn state(output: &[u8], comparison: &mut Comparison) -> State {
    let (mut moved, mut untracked) = (Vec::new(), Vec::new());
    for entry in output.split(|&byte| byte == 0).filter(|entry| !entry.is_empty()) {
        match entry {
            [b'#', b' ', header @ ..] => {
                if let Some(oid) = header.strip_prefix(b"branch.oid ") {
                    comparison.head = std::str::from_utf8(oid).ok().and_then(Revision::of_hex);
                }
            }
            [b'?', b' ', path @ ..] => {
                comparison.untracked = true;
                untracked.push(path.to_vec());
            }
            [kind @ (b'1' | b'u'), b' ', x, y, ..] => {
                comparison.staged |= *x != b'.';
                comparison.unstaged |= *y != b'.';
                if *y == b'.' && *kind == b'1' {
                    continue;
                }
                let mut modes = entry.split(|&byte| byte == b' ').skip(4);
                let (index, worktree) = match kind {
                    b'1' => (modes.next(), modes.next()),
                    _ => (None, modes.nth(2)),
                };
                if let (Some(worktree), Some(path)) = (worktree, listed(entry)) {
                    moved.push((path.to_vec(), index.and_then(Kind::of), Kind::of(worktree)));
                }
            }
            _ => {}
        }
    }
    (moved, untracked)
}

/// The path of the entry `entry` of `git status --porcelain=v2 -z --no-renames`: `1 XY sub mH mI mW hH hI path` for a
/// changed path, `u XY sub m1 m2 m3 mW h1 h2 h3 path` for an unmerged one, `? path` for an untracked one, and `! path`
/// for an ignored one. `None` for a header.
fn listed(entry: &[u8]) -> Option<&[u8]> {
    let fields = match entry.first()? {
        b'1' => 9,
        b'u' => 11,
        b'?' | b'!' => 2,
        _ => return None,
    };
    entry.splitn(fields, |&byte| byte == b' ').nth(fields - 1)
}

/// The changes of the output of `git diff --cached --raw -z --no-renames`: `:<mode> <mode> <object> <object> <status>`,
/// then the path, each one ended by a zero byte. `None` for output that breaks that form.
fn changes(output: &[u8]) -> Option<Vec<Change>> {
    let mut fields = output.split(|&byte| byte == 0);
    let mut changes = Vec::new();
    while let Some(meta) = fields.next().filter(|meta| !meta.is_empty()) {
        let meta = std::str::from_utf8(meta.strip_prefix(b":")?).ok()?;
        let mut modes = meta.split(' ');
        let (before, after) = (modes.next()?, modes.next()?);
        let path = fields.next().filter(|path| !path.is_empty())?;
        changes.push(Change {
            path: path.to_vec(),
            before: Kind::of(before.as_bytes()),
            after: Kind::of(after.as_bytes()),
        });
    }
    Some(changes)
}

/// The kind of the untracked entry at `path`, which git listed: a file, a symbolic link, or a repository that the
/// worktree does not track. `None` when nothing is there now, which a comparison takes as a file.
fn added(path: &Path) -> Option<Kind> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    #[cfg(unix)]
    let executable = std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let executable = false;
    Some(match metadata.file_type() {
        kind if kind.is_symlink() => Kind::Symlink,
        kind if kind.is_dir() => Kind::Gitlink,
        _ => Kind::File(executable),
    })
}

/// The digest of the overlay of the worktree of `comparison` over its base: each changed path, in order,
/// with its kind in the worktree and its content: the digest of a file, the target of a link, or nothing for a gitlink or
/// an absent entry. A comparison with `HEAD` as its base gives the overlay of a checkout.
///
/// # Errors
///
/// The error of a file or a link of the worktree that does not read.
pub fn overlay(comparison: &Comparison) -> std::io::Result<B3> {
    let mut e = Encoder::new(Domain::CiOverlay);
    e.count(comparison.changes.len());
    for change in &comparison.changes {
        e.bytes(&change.path);
        let path = native(&change.path).map(|path| comparison.root.join(path));
        match (change.after, path) {
            (Some(Kind::File(executable)), Some(path)) => {
                e.tag(1);
                e.bool(executable);
                e.digest(&B3::read(&mut std::fs::File::open(path)?)?);
            }
            (Some(Kind::Symlink), Some(path)) => {
                e.tag(2);
                e.bytes(&native::bytes(std::fs::read_link(path)?.as_os_str()));
            }
            (Some(Kind::Gitlink), _) => e.tag(3),
            _ => e.tag(0),
        }
    }
    Ok(e.finish())
}

/// The index of the checkout that holds a directory. The lookup starts no process. `None` when no ancestor
/// holds a `.git` entry, so git tracks no path there. The kind of the `.git` entry of each directory up to the top of the
/// checkout keys it. The bytes of the `.git` file of a linked worktree or of a submodule key it too.
#[derive(Debug)]
pub struct GitDir;

impl Query for GitDir {
    const NAME: &'static str = "GitDir";
    type Key = PathBuf;
    type Value = Option<PathBuf>;

    async fn compute(cx: &mut Cx<'_>, dir: &PathBuf) -> Result<Option<PathBuf>, Failure> {
        for ancestor in dir.ancestors() {
            let entry = ancestor.join(".git");
            let Some(kind) = *cx.get::<PathKind>(&entry).await? else {
                continue;
            };
            let named = if kind == kind_value(EntryKind::Dir) {
                None
            } else {
                let Some(bytes) = cx.take(&entry).await? else {
                    return Ok(None);
                };
                Some(String::from_utf8_lossy(&bytes).into_owned())
            };
            return Ok(fs::git_dir(&entry, named.as_deref()).map(|git| git.join("index")));
        }
        Ok(None)
    }
}

/// The commit of `HEAD` of the checkout that holds a directory, as hex. The lookup starts no process: it reads `HEAD`,
/// then the file of its branch, then `packed-refs`. `None` when git tracks no path there, and for a branch with no
/// commit. Also `None` for a repository of the `reftable` format, whose references only git reads.
#[derive(Debug)]
pub struct Head;

impl Query for Head {
    const NAME: &'static str = "Head";
    type Key = PathBuf;
    type Value = Option<String>;

    async fn compute(cx: &mut Cx<'_>, dir: &PathBuf) -> Result<Option<String>, Failure> {
        let index = cx.get::<GitDir>(dir).await?;
        let Some(git) = index.as_deref().and_then(Path::parent) else {
            return Ok(None);
        };
        let text = async |cx: &mut Cx<'_>, path: PathBuf| -> Result<Option<String>, Failure> {
            Ok((cx.take(&path).await?).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
        };
        let Some(head) = text(cx, git.join("HEAD")).await? else {
            return Ok(None);
        };
        let mut commit = head.trim_end().to_owned();
        if let Some(branch) = head.trim_end().strip_prefix("ref: ") {
            // A linked worktree keeps its branches in the common directory of its repository.
            let common = text(cx, git.join("commondir")).await?;
            let common = common.map_or_else(|| git.to_path_buf(), |common| git.join(common.trim_end()));
            commit = match text(cx, common.join(branch)).await? {
                Some(loose) => loose.trim_end().to_owned(),
                None => {
                    let packed = text(cx, common.join("packed-refs")).await?.unwrap_or_default();
                    let line = packed
                        .lines()
                        .find_map(|line| line.strip_suffix(branch)?.strip_suffix(' '));
                    line.unwrap_or_default().to_owned()
                }
            };
        }
        Ok(Revision::of_hex(&commit).map(|commit| commit.hex()))
    }
}

/// The files below a directory of a checkout, as Git sees them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Checkout {
    /// The commit of `HEAD`, as hex. `None` on a branch with no commit.
    pub(crate) commit: Option<String>,
    /// The path of the directory from the top of its repository, with `/`. `""` for the top.
    pub(crate) prefix: String,
    /// Each path below the directory that differs from the commit, in order, and whether Git ignores it. A directory
    /// stands for each file below it.
    differing: Vec<(String, bool)>,
}

persist!(Checkout {
    commit,
    prefix,
    differing
});

impl Checkout {
    /// Whether `path`, from the directory with `/`, differs from the commit, as itself or below a directory that does:
    /// `Some(true)` when Git ignores it, and `Some(false)` for each other difference. `None` when the commit holds it.
    pub(crate) fn differs(&self, path: &str) -> Option<bool> {
        let mut place = path;
        loop {
            if let Ok(at) = self.differing.binary_search_by(|(known, _)| known.as_str().cmp(place)) {
                return Some(self.differing[at].1);
            }
            if place.is_empty() {
                return None;
            }
            place = place.rsplit_once('/').map_or("", |(above, _)| above);
        }
    }
}

/// The state of the files below a directory of a checkout ([`Checkout`]). Another repository below the directory, such
/// as a submodule, is one path of it. The query of its own directory gives its files. No stamp shows that a file is as
/// the commit holds it, so each run asks Git again. It fails as [`Tracked`] does.
#[derive(Debug)]
pub(crate) struct CheckoutState;

impl Query for CheckoutState {
    const NAME: &'static str = "CheckoutState";
    const INPUT: bool = true;
    type Key = PathBuf;
    type Value = Checkout;

    async fn compute(cx: &mut Cx<'_>, dir: &PathBuf) -> Result<Checkout, Failure> {
        let text = |path: &[u8]| {
            let path = path.strip_suffix(b"/").unwrap_or(path);
            String::from_utf8_lossy(path).into_owned()
        };
        let prefix = asked(cx, dir, &["rev-parse", "--show-prefix"]).await?;
        let prefix = text(prefix.strip_suffix(b"\n").unwrap_or(&prefix));
        let status = [
            // Git gives each name in the bytes of the directory, which the listing of a package gives too.
            "-c",
            "core.precomposeUnicode=false",
            "--no-optional-locks",
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=all",
            "--ignored=matching",
            "--ignore-submodules=dirty",
            "--no-renames",
            "--",
            ".",
        ];
        let out = asked(cx, dir, &status).await?;
        let (mut commit, mut differing) = (None, Vec::new());
        for entry in out.split(|&byte| byte == 0) {
            if let Some(oid) = entry.strip_prefix(b"# branch.oid ") {
                commit = (std::str::from_utf8(oid).ok().and_then(Revision::of_hex)).map(|commit| commit.hex());
            } else if let Some(path) = listed(entry) {
                let path = text(path);
                // Git gives each path from the top of the repository.
                let below = match &*prefix {
                    "" => Some(&*path),
                    prefix => path.strip_prefix(prefix).and_then(|path| path.strip_prefix('/')),
                };
                // The directory itself, or one above it, stands for each file below it.
                differing.push((below.unwrap_or_default().to_owned(), entry.starts_with(b"!")));
            }
        }
        differing.sort_unstable();
        Ok(Checkout {
            commit,
            prefix,
            differing,
        })
    }
}

/// The output of `git <args>` in `dir`, which a query reads. The git of the machine runs with the overrides of `vcs`. It
/// keeps its notes in the store, which the command requires.
///
/// # Errors
///
/// SR8005 when git does not run or does not exit with 0. Its message gives the reason.
async fn asked(cx: &mut Cx<'_>, dir: &Path, args: &[&str]) -> Result<Vec<u8>, Failure> {
    let Some(store) = cx.store().map(Path::to_path_buf) else {
        return Err(vec![Diagnostic::error(
            "SR9001",
            "internal error: git runs with no store",
        )]);
    };
    let unanswered = |unavailable: Unavailable| vec![Diagnostic::error("SR8005", unavailable.message())];
    let git = Git::find(cx.runtime(), &store, std::env::vars_os().collect()).await;
    let git = git.map_err(|error| unanswered(Unavailable::Repository(error.message.to_string())))?;
    let mut tally = Tally::default();
    let ran = read(cx.runtime(), (&git, &mut tally), (dir, &store), args).await;
    cx.started_git(tally.processes);
    match ran.map_err(unanswered)? {
        (true, out, _) => Ok(out),
        (false, _, said) => Err(unanswered(Unavailable::Repository(said))),
    }
}

/// The Cargo manifests, generated build scripts, lock and toolchain files that git tracks below
/// a directory. Each one is a path from the directory with `/`, from `git ls-files -z --cached` in the
/// directory. `None` with no checkout ([`GitDir`]). The stat of the index keys it ([`Written`]), so a command with an
/// unchanged index starts no git. It fails with SR8005 when git gives no answer.
#[derive(Debug)]
pub struct Tracked;

impl Query for Tracked {
    const NAME: &'static str = "Tracked";
    type Key = Arc<Path>;
    type Value = Option<Vec<String>>;

    async fn compute(cx: &mut Cx<'_>, dir: &Arc<Path>) -> Result<Option<Vec<String>>, Failure> {
        let Some(index) = (*cx.get::<GitDir>(&dir.to_path_buf()).await?).clone() else {
            return Ok(None);
        };
        cx.get::<Written>(&index).await?;
        let listing = [
            "ls-files",
            "-z",
            "--cached",
            "--",
            ":(glob)**/Cargo.toml",
            ":(glob)**/subrosa-build.rs",
            "Cargo.lock",
            "rust-toolchain.toml",
            "rust-toolchain",
        ];
        let out = asked(cx, dir, &listing).await?;
        // A path that is not UTF-8 is no path of an export.
        let paths = (out.split(|&byte| byte == 0))
            .filter_map(|path| std::str::from_utf8(path).ok())
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect();
        Ok(Some(paths))
    }
}

/// The native path that git printed as `bytes`: its bytes on Unix, and its UTF-8 text on Windows.
fn native(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    let path = <OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes);
    #[cfg(not(unix))]
    let path = std::str::from_utf8(bytes).ok()?;
    Some(PathBuf::from(path))
}
