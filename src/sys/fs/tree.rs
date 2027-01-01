//! The copies of trees: of a workspace, of a stored tree, and of a directory.

use super::tuple;
use super::{digest, relink, remove_protected, writable};
use crate::{digest::B3, format::native, model::hash::FastSet};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Copied {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
}

/// The most that an import check copies outside its workspace: the levels of the checkout above it, and each directory
/// outside it that its lock reads. A checkout is below this bound, and a home directory is above it. The workspace has
/// no bound, because it is the request of the user.
pub(crate) const OUTSIDE: Copied = Copied {
    files: 1 << 20,
    bytes: 4 << 30,
};

impl Copied {
    fn passes(&self, most: &Self) -> bool {
        self.files > most.files || self.bytes > most.bytes
    }

    fn count(&mut self, bytes: u64, most: &Self) -> io::Result<()> {
        self.files += 1;
        self.bytes += bytes;
        match self.passes(most) {
            true => Err(io::Error::other("the copy passes its bound")),
            false => Ok(()),
        }
    }
}

/// What the copy of a draft captures of its saved files: the identities of the regular Rust source files of a Windows
/// editor view, and the first file with another name.
#[derive(Debug, Default)]
pub(crate) struct DraftSources {
    #[cfg(windows)]
    files: Option<Vec<(B3, crate::format::trace::metadata::DraftFile), crate::sys::rt::Charge>>,
    /// The first regular file of the copy that has more than one name, on Unix. A rule that keeps a path read-only
    /// keeps no write through another name of its file. On Windows, the rule of a rename check examines the names of
    /// each file, and no other draft starts code that can write one.
    pub(crate) linked: Option<PathBuf>,
}

impl DraftSources {
    pub(crate) fn editor(_budget: &crate::sys::rt::Budget) -> Self {
        Self {
            #[cfg(windows)]
            files: Some(_budget.empty()),
            linked: None,
        }
    }

    /// Copies share the entire lock file. A compiler holds one exclusive byte for its native source ID.
    /// This keeps an ordinary copy reader from invalidating a compiler's filter grant.
    #[cfg(windows)]
    pub(crate) async fn claim(
        runtime: &crate::sys::rt::Context,
        directory: PathBuf,
        source: Option<crate::format::trace::Identity>,
        stop: impl Future<Output = ()>,
    ) -> io::Result<crate::sys::rt::Claim> {
        use crate::sys::rt::{Acquisition, Claims, Lease};
        use windows_sys::Win32::Storage::FileSystem::LOCKFILE_EXCLUSIVE_LOCK;

        let slot = source.map(|id| {
            let hash = B3::of(&id.file);
            u32::from_le_bytes(
                *hash
                    .as_bytes()
                    .first_chunk::<4>()
                    .expect("a digest starts with four bytes"),
            )
        });
        let open = move || {
            fs::create_dir_all(&directory)?;
            let file = super::open_lock(&directory.join("sources.lock"))?;
            let try_lock = match slot {
                Some(at) => super::lock_byte(&file, at, super::TRY_EXCLUSIVE),
                None => file.try_lock_shared().map_err(io::Error::from),
            };
            match try_lock {
                Ok(()) => Ok(Acquisition::Ready(Lease::new(file.into()))),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    Ok(Acquisition::Wait(move |cancel: &std::sync::atomic::AtomicBool| {
                        super::lock::wait_until(file, cancel, |file| match slot {
                            Some(at) => super::lock_byte(file, at, LOCKFILE_EXCLUSIVE_LOCK),
                            None => file.lock_shared(),
                        })
                        .map(|file| Lease::new(file.into()))
                    }))
                }
                Err(error) => Err(error),
            }
        };
        Claims::new(1)
            .work(runtime, open, stop)
            .expect("a new claim has one free permit")
            .await
    }

    /// Finds the saved file that supplied this relative name in the private revision.
    #[cfg(windows)]
    pub(crate) fn get(&self, relative: &Path) -> Option<crate::format::trace::metadata::DraftFile> {
        let key = B3::of(&super::slashed_bytes(relative));
        let files = self.files.as_ref()?;
        let at = files.binary_search_by_key(&key, |entry| entry.0).ok()?;
        Some(files[at].1)
    }
}

enum Tree<'a> {
    /// The count of the copy, and the most that it can reach.
    Import(&'a mut Copied, Copied),
    Candidate {
        excluded: [&'a Path; 2],
        linked: &'a mut Option<PathBuf>,
        #[cfg(windows)]
        sources: (&'a Path, &'a mut DraftSources),
    },
    Stored,
}

#[cfg(windows)]
impl Tree<'_> {
    /// Returns the key for an ordinary source file that belongs to the editor workspace.
    fn source_key(&self, from: &Path, metadata: &fs::Metadata) -> Option<B3> {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        let Self::Candidate {
            sources: (root, captures),
            ..
        } = self
        else {
            return None;
        };
        if captures.files.is_none()
            || from.extension()? != "rs"
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        {
            return None;
        }
        let relative = from.strip_prefix(root).ok()?;
        Some(B3::of(&super::slashed_bytes(relative)))
    }

    fn capture(
        &mut self,
        key: B3,
        ((_, _, volume, file), times): (super::FileId, [i64; 4]),
        copy: &Path,
    ) -> io::Result<()> {
        use crate::format::trace::{Identity, metadata::DraftFile};
        let Self::Candidate {
            sources: (_, captures), ..
        } = self
        else {
            return Ok(());
        };
        let saved = Identity { volume, file };
        if file != [0; 16]
            && let Some(files) = &mut captures.files
            && let Ok((private, changed)) = super::document(copy, false)
            && private != saved
            && changed == times[3]
        {
            crate::sys::rt::Charge::grow(files, 1)?;
            files.push((
                key,
                DraftFile {
                    saved,
                    private,
                    changed,
                },
            ));
        }
        Ok(())
    }
}

/// The top of the checkout of `dir`: the nearest directory at or above `dir` that holds a `.git` entry, a directory or
/// the file of a linked worktree or of a submodule.
pub(crate) fn checkout(dir: &Path) -> Option<&Path> {
    (dir.ancestors()).find(|dir| fs::symlink_metadata(dir.join(".git")).is_ok())
}

/// The directory of git of the checkout whose `.git` entry is `entry` (`gitrepository-layout`). It is the entry itself,
/// or the directory that the `gitdir:` line of `named` names. `named` is the text of the file of a linked worktree or of
/// a submodule. `None` for a file with no such line.
pub(crate) fn git_dir(entry: &Path, named: Option<&str>) -> Option<PathBuf> {
    match named {
        None => Some(entry.to_path_buf()),
        Some(named) => Some(entry.parent()?.join(named.trim_end().strip_prefix("gitdir: ")?)),
    }
}

#[derive(Debug)]
pub(crate) struct WorkspaceCopy {
    pub(crate) root: PathBuf,
    /// The copy of each directory outside the workspace, in the order of the request.
    pub(crate) outside: Vec<PathBuf>,
    pub(crate) copied: Copied,
}

/// Copies a workspace for an import check, and each directory of `outside`: the absolute directories outside `root`
/// that its lock reads. Each one comes with its checkout, as `root` does. Each copy is below `tree` at its path from
/// the nearest directory that holds them all, so each relative path between them holds in the copy. `Err` gives the
/// checkout of `root`, or the directory of `outside`, whose copy passes [`OUTSIDE`].
pub(crate) fn copy_workspace(
    root: &Path,
    outside: &[PathBuf],
    tree: &Path,
) -> io::Result<Result<WorkspaceCopy, PathBuf>> {
    // A path that keeps a `..` is above the top of the file system, and its place would be outside `tree`.
    let below = |dir: &PathBuf| dir.components().all(|part| part != std::path::Component::ParentDir);
    assert!(outside.iter().all(below), "a directory of the copy keeps a `..`");
    let unit = |dir| checkout(dir).unwrap_or(dir);
    // A checkout comes before each checkout below it, which its copy holds.
    let mut units: Vec<(&Path, &Path)> = outside.iter().map(|dir| (unit(dir), &**dir)).collect();
    units.sort_unstable();
    let repository = unit(root);
    if repository.file_name().is_none() {
        return Err(io::Error::other("the repository has no name"));
    }
    let mut top = repository;
    while units.iter().any(|(unit, _)| !unit.starts_with(top)) {
        top = (top.parent()).ok_or_else(|| io::Error::other("no directory holds each path dependency"))?;
    }
    // The copy of the top keeps its name. The top of a file system has none, and `tree` is its copy.
    let above = top.parent().unwrap_or(top);
    let place = |unit: &Path| (unit.strip_prefix(above).map(|below| tree.join(below))).map_err(io::Error::other);
    let mut copied = Copied::default();
    let copy = match copy_above(
        (repository, root),
        place(repository)?,
        &mut Tree::Import(&mut copied, OUTSIDE),
    ) {
        Err(_) if copied.passes(&OUTSIDE) => return Ok(Err(repository.to_path_buf())),
        copy => copy?,
    };
    let above = copied;
    let unbounded = Copied {
        files: u64::MAX,
        bytes: u64::MAX,
    };
    let mut import = Tree::Import(&mut copied, unbounded);
    copy_root(root, &copy, &mut import)?;
    private_git(repository, &place(repository)?, &mut import)?;
    // The levels above the workspace and the directories outside it share one bound.
    let most = Copied {
        files: copied.files - above.files + OUTSIDE.files,
        bytes: copied.bytes - above.bytes + OUTSIDE.bytes,
    };
    let mut held = vec![repository];
    for (unit, dir) in units {
        let (to, mut import) = (place(unit)?, Tree::Import(&mut copied, most));
        // The copy of a checkout above it holds this checkout, with the `.git` file of a linked worktree as it is.
        let taken = match held.iter().any(|held| unit.starts_with(held)) {
            true => Ok(()),
            false => copy_below((unit, dir), to.clone(), &mut import).map(drop),
        };
        match taken.and_then(|()| private_git(unit, &to, &mut import)) {
            Ok(()) => held.push(unit),
            Err(_) if copied.passes(&most) => return Ok(Err(dir.to_path_buf())),
            Err(error) => return Err(error),
        }
    }
    let copies = outside.iter().map(|dir| place(dir)).collect::<io::Result<_>>()?;
    Ok(Ok(WorkspaceCopy {
        root: copy,
        outside: copies,
        copied,
    }))
}

/// Gives the copy `copy` of the checkout `unit` a directory of git of its own when `unit` is a linked worktree. The
/// `.git` file of a linked worktree names its directory of git in the main repository, which holds its `HEAD` and its
/// index (`gitrepository-layout`), so a git in a copy of that file writes that index. So `.git` of the copy becomes a
/// copy of that directory, whose `commondir` names the common directory of the main repository by its real path. A
/// command that makes an object or moves a branch still writes the main repository. The `.git` file of a submodule
/// names a directory with no `commondir`, and stays as it is.
fn private_git(unit: &Path, copy: &Path, kind: &mut Tree<'_>) -> io::Result<()> {
    // Git reads no `.git` file of more than 1 MiB, and `commondir` holds one path.
    let text = |file: &Path| match fs::metadata(file) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= 1 << 20 => fs::read_to_string(file).ok(),
        _ => None,
    };
    let (entry, to) = (unit.join(".git"), copy.join(".git"));
    let Some(git) = text(&entry).and_then(|named| git_dir(&entry, Some(&named))) else {
        return Ok(());
    };
    let common = text(&git.join("commondir")).and_then(|common| super::real(&git.join(common.trim_end())).ok());
    // The copy holds the file until this function replaces it, so one checkout takes its directory once.
    let (Some(common), true) = (common, fs::symlink_metadata(&to).is_ok_and(|held| held.is_file())) else {
        return Ok(());
    };
    remove_protected(&to)?;
    fs::create_dir(&to)?;
    for entry in fs::read_dir(&git)? {
        let entry = entry?;
        // `gitdir` names the `.git` file of the saved worktree, which this directory does not serve.
        if entry.file_name() != "gitdir" && entry.file_name() != "commondir" {
            copy_entry(&entry.path(), &to.join(entry.file_name()), kind)?;
        }
    }
    // Git spells a path with `/` on each host.
    let mut line = super::slashed_bytes(&common).into_owned();
    line.push(b'\n');
    write_new(&to.join("commondir"), &line)
}

/// Copies a candidate with its tagged project directories. Its generated target and store stay outside the copy. A
/// link above the root can give the store another spelling than the root has, as `/tmp` does on macOS. The copy names
/// each entry below `root`, so the store takes that spelling ([`super::below`]).
pub(crate) fn copy_candidate(
    root: &Path,
    tree: &Path,
    store: &Path,
    sources: &mut DraftSources,
) -> io::Result<PathBuf> {
    let below = super::real(root)
        .ok()
        .and_then(|real| Some(root.join(super::below(root, &real, store)?)));
    let store = below.as_deref().unwrap_or(store);
    let mut linked = None;
    let copy = workspace(
        root,
        tree,
        &mut Tree::Candidate {
            excluded: [&root.join("target"), store],
            linked: &mut linked,
            #[cfg(windows)]
            sources: (root, sources),
        },
    )?;
    sources.linked = linked;
    #[cfg(windows)]
    if let Some(files) = &mut sources.files {
        files.sort_unstable_by_key(|entry| entry.0);
    }
    Ok(copy)
}

fn workspace(root: &Path, tree: &Path, kind: &mut Tree<'_>) -> io::Result<PathBuf> {
    let repository = checkout(root).unwrap_or(root);
    let name = repository
        .file_name()
        .ok_or_else(|| io::Error::other("the repository has no name"))?;
    copy_below((repository, root), tree.join(name), kind)
}

/// Copies the directory `dir` of the tree `top` of the store to `copy`. The copy holds each entry of `dir`, and each
/// file takes write access for its owner. A `copy` that holds an earlier copy keeps each entry that still equals its
/// source, and loses each entry with no source ([`copy_below`]). Each level from `top` down to `dir` is a directory
/// above `copy`, so a path through `..` finds the entry that it finds in the tree.
pub(crate) fn copy_stored(top: &Path, dir: &Path, copy: &Path) -> io::Result<()> {
    let levels = dir.strip_prefix(top).map_err(io::Error::other)?;
    let above = (copy.ancestors().nth(levels.components().count()))
        .ok_or_else(|| io::Error::other("the copy has no directory for each level of its tree"))?;
    copy_below((top, dir), above.to_path_buf(), &mut Tree::Stored).map(drop)
}

/// Each entry of the directory `dir` with its name, in the order of the names. Each name is read once.
pub(crate) fn entries(dir: &Path) -> io::Result<Vec<(OsString, fs::DirEntry)>> {
    let mut entries: Vec<_> = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| (entry.file_name(), entry)))
        .collect::<io::Result<_>>()?;
    // The names of one directory differ, so an unstable sort gives the one order.
    entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    Ok(entries)
}

/// The stamp of the directory `dir`: the digest of the name and the stat of each entry below it, in the order of its
/// names, with no link followed. A write of each process changes it, because the write moves a time of its file, or
/// adds, removes, or replaces an entry. The stat of a directory stays out: a file that a run makes and removes again
/// moves the times of its directory, and leaves its entries as they were.
pub(crate) fn stamp(dir: &Path) -> io::Result<B3> {
    fn stamped(dir: &Path, e: &mut digest::Encoder<digest::Hashing>) -> io::Result<()> {
        let entries = entries(dir)?;
        e.count(entries.len());
        for (name, entry) in entries {
            // The metadata of an entry is that of a link, not of its target.
            let metadata = entry.metadata()?;
            e.bytes(&native::bytes(&name));
            e.bool(metadata.is_dir());
            if metadata.is_dir() {
                stamped(&entry.path(), e)?;
            } else {
                let (device, inode, size, modified, changed, mode) = tuple(&metadata);
                e.u64(device);
                e.u64(inode);
                e.u64(size);
                e.i64(modified);
                e.i64(changed);
                e.u32(mode);
            }
        }
        Ok(())
    }
    let mut e = digest::Encoder::new(digest::Domain::Fingerprint);
    stamped(dir, &mut e)?;
    Ok(e.finish())
}

/// Puts a link to the directory `dir` of a tree of the store in the place of `copy`, its copy that a run left as it was
/// ([`copy_stored`]). The copy goes to `aside`, which its owner removes later. The link is relative on Unix and a
/// junction on Windows, as a link above a copy is ([`link_entry`]).
pub(crate) fn collapse(dir: &Path, copy: &Path, aside: &Path) -> io::Result<()> {
    fs::rename(copy, aside)?;
    link_entry(dir, copy, true)
}

/// Makes each entry of the directory `to` that `chosen` takes equal to the entry of its name in the directory `from`,
/// as [`copy_stored`] copies an entry. Such an entry of `to` that `from` does not hold goes, and each other entry of
/// `to` stays. On macOS a directory goes and takes one clone, because one clone costs less than a check of each entry:
/// rustdoc writes each file of `search.index/` again.
pub(crate) fn mirror(from: &Path, to: &Path, chosen: impl Fn(&std::ffi::OsStr) -> bool) -> io::Result<()> {
    selected_entries(from, to, &chosen, |source, copy| {
        if cfg!(target_os = "macos") && fs::symlink_metadata(source)?.is_dir() {
            match remove_protected(copy) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        copy_entry(source, copy, &mut Tree::Stored)
    })
}

/// Publishes the selected entries of a private rustdoc index on the same volume.
/// Identical public files keep their timestamps and directory entries. New entries move into place.
pub(crate) fn publish_indexes(from: &Path, to: &Path, chosen: impl Fn(&OsStr) -> bool) -> io::Result<()> {
    fn install(from: &Path, to: &Path) -> io::Result<()> {
        let held = match fs::symlink_metadata(to) {
            Ok(held) => held,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return super::rename_unheld(from, to),
            Err(error) => return Err(error),
        };
        let source = fs::symlink_metadata(from)?;
        if source.is_dir() && held.is_dir() {
            return selected_entries(from, to, &|_| true, install);
        }
        if source.is_file() && held.is_file() {
            if source.len() == held.len() && equal_bytes(&fs::File::open(from)?, &fs::File::open(to)?, source.len())? {
                return Ok(());
            }
            if !held.permissions().readonly() {
                return super::rename_unheld(from, to);
            }
        }
        remove_protected(to)?;
        super::rename_unheld(from, to)
    }
    selected_entries(from, to, &chosen, install)
}

/// Reconciles only the selected entries. Read every source name before an operation can move one.
fn selected_entries(
    from: &Path,
    to: &Path,
    chosen: &impl Fn(&OsStr) -> bool,
    mut apply: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut kept = FastSet::default();
    for entry in fs::read_dir(from)? {
        let name = entry?.file_name();
        if chosen(&name) {
            kept.insert(name);
        }
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(to)? {
        let entry = entry?;
        let name = entry.file_name();
        if chosen(&name) && !kept.contains(&name) {
            remove_protected(&entry.path())?;
        }
    }
    for name in kept {
        apply(&from.join(&name), &to.join(name))?;
    }
    Ok(())
}

/// Copies the directory `root`, at or below the directory `top`, into `copy`, the copy of `top`, and gives the path of
/// the copy of `root`: the levels above `root` ([`copy_above`]), then `root` ([`copy_root`]). A `copy` that holds an
/// earlier copy keeps each entry that still equals its source, and loses each entry with no source.
fn copy_below((top, root): (&Path, &Path), copy: PathBuf, kind: &mut Tree<'_>) -> io::Result<PathBuf> {
    let copy = copy_above((top, root), copy, kind)?;
    copy_root(root, &copy, kind)?;
    Ok(copy)
}

/// Makes one directory in `copy`, the copy of `top`, for each level from `top` down to `root`, and gives the path
/// of the copy of `root`. An import counts each copied file. An import copies each sibling at those levels because
/// generators can write there. Other views link those siblings with [`link_entry`].
fn copy_above((top, root): (&Path, &Path), mut copy: PathBuf, kind: &mut Tree<'_>) -> io::Result<PathBuf> {
    let below = root.strip_prefix(top).map_err(io::Error::other)?;
    let mut real = top.to_path_buf();
    for level in below.components() {
        fs::create_dir_all(&copy)?;
        copy_entries(&real, &copy, true, |name| {
            if name == level.as_os_str() {
                return Ok(());
            }
            let (from, to) = (real.join(name), copy.join(name));
            match kind {
                Tree::Import(..) => copy_entry(&from, &to, kind),
                _ => link_entry(&from, &to, matches!(kind, Tree::Stored)),
            }
        })?;
        real.push(level);
        copy.push(level);
    }
    Ok(copy)
}

/// Copies each entry of the directory `root` into the directory `copy` ([`copy_entry`]). A candidate links `.git`.
fn copy_root(root: &Path, copy: &Path, kind: &mut Tree<'_>) -> io::Result<()> {
    fs::create_dir_all(copy)?;
    copy_entries(root, copy, true, |name| {
        let (from, to) = (root.join(name), copy.join(name));
        match matches!(kind, Tree::Candidate { .. }) && name == ".git" {
            true => link_entry(&from, &to, false),
            false => copy_entry(&from, &to, kind),
        }
    })
}

/// Makes `to` a link to the real entry `from` above the root for [`copy_below`]. On Unix it is a symbolic link. On
/// Windows it is a junction for a directory and a hard link for a file. A symbolic link to `from` stays.
///
/// An entry of a tree of the store (`stored`) differs in two ways. On Unix its link is relative. So the tree digest of
/// an output directory that holds the link holds no path of the store. On Windows its file is a copy: the seal of the
/// output directory opens each of its files to write it to the disk ([`protect`](super::protect)), which must not open a file of the
/// store.
pub(crate) fn link_entry(from: &Path, to: &Path, stored: bool) -> io::Result<()> {
    let held = fs::symlink_metadata(to).ok();
    #[cfg(unix)]
    let from = &match (stored, to.parent()) {
        (true, Some(dir)) => relative(dir, from),
        _ => from.to_path_buf(),
    };
    #[cfg(unix)]
    if held.as_ref().is_some_and(fs::Metadata::is_symlink) && fs::read_link(to)? == *from {
        return Ok(());
    }
    if held.is_some() {
        remove_protected(to)?;
    }
    #[cfg(windows)]
    if !fs::symlink_metadata(from)?.is_dir() {
        return match stored {
            true => fs::copy(from, to).map(drop),
            false => fs::hard_link(from, to).or_else(|_| fs::copy(from, to).map(drop)),
        };
    }
    relink(from, to, true)
}

/// The path of `to` from the directory `dir`: `..` for each level of `dir` below the directory that holds both, then
/// the rest of `to`. Both paths are absolute.
pub(crate) fn relative(dir: &Path, to: &Path) -> PathBuf {
    let shared = (dir.components().zip(to.components()))
        .take_while(|(a, b)| a == b)
        .count();
    let up = (dir.components().skip(shared)).map(|_| std::path::Component::ParentDir);
    up.chain(to.components().skip(shared)).collect()
}

/// Visits each source entry once. A retained directory also loses each name absent from the source.
fn copy_entries(
    from: &Path,
    to: &Path,
    retained: bool,
    mut copy: impl FnMut(&OsStr) -> io::Result<()>,
) -> io::Result<()> {
    let mut kept = FastSet::default();
    for entry in fs::read_dir(from)? {
        let name = entry?.file_name();
        copy(&name)?;
        if retained {
            kept.insert(name);
        }
    }
    if retained {
        for entry in fs::read_dir(to)? {
            let name = entry?.file_name();
            if !kept.contains(&name) {
                remove_protected(&to.join(name))?;
            }
        }
    }
    Ok(())
}

/// Copies the entry `from` of a workspace to `to`. A file is a clone where the volume clones, else a copy, with the
/// modification time of its source. A regular file of `to` stays when its bytes, permissions, and modification time
/// match. A Windows candidate also checks its other native times.
///
/// An import counts its files, and omits each directory with a `CACHEDIR.TAG`, each entry that the user cannot read,
/// and each special file, as `sr import` reads none. It copies the files inside `.git`, which a tool in the preview can
/// update in place. A candidate omits its generated target and its store. macOS clones each new directory with no
/// excluded directory below it in one call.
///
/// A regular file stays when its bytes, permissions, and modification time match. A Windows candidate also checks its other native timestamps.
fn copy_entry(from: &Path, to: &Path, kind: &mut Tree<'_>) -> io::Result<()> {
    let stored = matches!(kind, Tree::Stored);
    let import = matches!(kind, Tree::Import(..));
    let denied = |error: Option<&io::Error>| {
        import && error.is_some_and(|error| error.kind() == io::ErrorKind::PermissionDenied)
    };
    let metadata = fs::symlink_metadata(from);
    let held = fs::symlink_metadata(to).ok();
    let clear = |held: Option<&fs::Metadata>| held.map_or(Ok(()), |_| remove_protected(to));
    if denied(metadata.as_ref().err()) {
        return clear(held.as_ref());
    }
    let metadata = metadata?;
    if matches!(kind, Tree::Candidate { excluded, .. } if excluded.contains(&from)) {
        return clear(held.as_ref());
    }
    if metadata.is_symlink() {
        let target = fs::read_link(from)?;
        if held.as_ref().is_some_and(fs::Metadata::is_symlink) && fs::read_link(to)? == target {
            return Ok(());
        }
        clear(held.as_ref())?;
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, to);
        // Windows takes the target of a link: a junction to a directory, else a copy of the file.
        #[cfg(windows)]
        return match fs::metadata(from)?.is_dir() {
            true => relink(&fs::canonicalize(from)?, to, true),
            false => fs::copy(from, to).map(drop),
        };
    }
    if !metadata.is_dir() {
        if !metadata.is_file() && import {
            return clear(held.as_ref());
        }
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("cannot copy special file `{}`", from.display()),
            ));
        }
        if cfg!(unix)
            && let Tree::Candidate { linked, .. } = kind
            && linked.is_none()
            && super::links(from, &metadata)? > 1
        {
            **linked = Some(from.to_path_buf());
        }
        let modified = metadata.modified()?;
        let permissions = if stored {
            writable(metadata.permissions())
        } else {
            metadata.permissions()
        };
        #[cfg(windows)]
        let witness = kind
            .source_key(from, &metadata)
            .map(|key| super::metadata::source_times(from).map(|source| (key, source)))
            .transpose()?;
        if let Some(held) = held.as_ref()
            && held.is_file()
            && held.len() == metadata.len()
            && held.modified()? == modified
            && held.permissions() == permissions
            && (!matches!(kind, Tree::Candidate { .. }) || super::links(to, held)? == 1)
            && retained(from, to, held.len(), kind)?
        {
            #[cfg(windows)]
            if let Some((key, before)) = witness {
                let after = super::metadata::source_times(from)?;
                if before.0 == after.0 && before.1[3] == after.1[3] {
                    kind.capture(key, after, to)?;
                }
            }
            return Ok(());
        }
        clear(held.as_ref())?;
        if let Tree::Import(copied, most) = kind {
            copied.count(metadata.len(), most)?;
        }
        #[cfg(windows)]
        let source = match witness {
            Some((_, before)) => Some(before),
            None if matches!(kind, Tree::Candidate { .. }) => Some(super::metadata::source_times(from)?),
            _ => None,
        };
        let copied = copy(from, to);
        if denied(copied.as_ref().err()) {
            return clear(fs::symlink_metadata(to).ok().as_ref());
        }
        copied?;
        // Writing the attributes needs no write access to a file that is read-only.
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            let access = windows_sys::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;
            fs::File::options().access_mode(access).open(to)?
        };
        #[cfg(unix)]
        let file = fs::File::open(to)?;
        if stored {
            file.set_permissions(permissions)?;
        }
        #[cfg(windows)]
        if let Some(mut before) = source {
            let after = super::metadata::source_times(from)?;
            // Reading the source can advance its access time. The copy takes the final value.
            before.1[1] = after.1[1];
            if before != after {
                return Err(io::Error::other(format!(
                    "source changed while copying `{}`",
                    from.display()
                )));
            }
            super::metadata::set_times(&file, after.1)?;
            if let Some((key, _)) = witness {
                kind.capture(key, after, to)?;
            }
            return Ok(());
        }
        return file.set_modified(modified);
    }
    if import && (fs::symlink_metadata(from.join("CACHEDIR.TAG")).is_ok() || denied(fs::read_dir(from).as_ref().err()))
    {
        return clear(held.as_ref());
    }
    let retained_dir = held.as_ref().is_some_and(fs::Metadata::is_dir);
    if !retained_dir {
        clear(held.as_ref())?;
        // One clone of a directory of the store keeps each file read-only, so each file then takes write access.
        #[cfg(target_os = "macos")]
        if stored && clone_dir(from, to).is_ok() {
            return writable_below(to);
        }
        #[cfg(target_os = "macos")]
        if let Tree::Candidate { excluded, linked, .. } = kind
            && excluded.iter().all(|skip| !skip.starts_with(from))
            && clone_dir(from, to).is_ok()
        {
            // One clone reads no file of the directory, so a walk for another name follows it.
            if linked.is_none() {
                **linked = named_twice(from)?;
            }
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        if let Tree::Import(copied, most) = kind {
            // One clone visits no file, so a walk counts each file first. A directory with no clone counts its files again.
            let before = **copied;
            if !tagged(from, copied, most)? && clone_dir(from, to).is_ok() {
                return Ok(());
            }
            **copied = before;
        }
        fs::create_dir(to)?;
    }
    copy_entries(from, to, retained_dir, |name| {
        copy_entry(&from.join(name), &to.join(name), kind)
    })
}

/// A retained draft can share an immutable data stream with the saved file and other draft slots.
fn retained(from: &Path, to: &Path, length: u64, _kind: &Tree<'_>) -> io::Result<bool> {
    let (source, copy) = (fs::File::open(from)?, fs::File::open(to)?);
    #[cfg(target_os = "macos")]
    if matches!(_kind, Tree::Candidate { .. })
        && let Some(saved) = clone_stream(&source, length)
        && clone_stream(&copy, length) == Some(saved)
    {
        return Ok(true);
    }
    #[cfg(windows)]
    if matches!(_kind, Tree::Candidate { .. }) && super::metadata::times(&source)? != super::metadata::times(&copy)? {
        return Ok(false);
    }
    equal_bytes(&source, &copy, length)
}

/// Darwin identifies a fully shared data fork by its volume and clone ID. Missing attributes give no proof.
#[cfg(target_os = "macos")]
fn clone_stream(file: &fs::File, length: u64) -> Option<([i32; 2], u64)> {
    use std::os::fd::AsRawFd;
    const FORK: u32 = libc::ATTR_CMNEXT_REALFSID | libc::ATTR_CMNEXT_CLONEID | libc::ATTR_CMNEXT_EXT_FLAGS;
    const SHARES_ALL_BLOCKS: u64 = 0x40; // EF_SHARES_ALL_BLOCKS in sys/stat.h
    #[derive(Default)]
    #[repr(C)]
    struct Attributes {
        length: u32,
        returned: [u32; 5],
        bytes: u64,
        volume: [i32; 2],
        stream: u64,
        flags: u64,
    }
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: libc::ATTR_FILE_DATALENGTH,
        forkattr: FORK,
    };
    let mut reply = Attributes::default();
    #[expect(unsafe_code, reason = "Darwin supplies the data stream identity of the open file")]
    // SAFETY: the descriptor stays open. The reply fits the packed attributes in request order.
    let status = unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            (&raw mut request).cast(),
            (&raw mut reply).cast(),
            size_of::<Attributes>(),
            libc::FSOPT_ATTR_CMN_EXTENDED | libc::FSOPT_PACK_INVAL_ATTRS,
        )
    };
    (status == 0
        && reply.length as usize == size_of::<Attributes>()
        && reply.returned[3] & libc::ATTR_FILE_DATALENGTH != 0
        && reply.returned[4] & FORK == FORK
        && reply.stream != 0
        && reply.flags & SHARES_ALL_BLOCKS != 0
        && reply.bytes == length)
        .then_some((reply.volume, reply.stream))
}

/// Compares at most the observed length and one further byte in each regular file.
pub(crate) fn equal_bytes(mut source: &fs::File, mut copy: &fs::File, mut remaining: u64) -> io::Result<bool> {
    use std::io::Read;
    let (mut left, mut right) = ([0; 8192], [0; 8192]);
    while remaining != 0 {
        let size = usize::try_from(remaining).unwrap_or(usize::MAX).min(left.len());
        source.read_exact(&mut left[..size])?;
        copy.read_exact(&mut right[..size])?;
        if left[..size] != right[..size] {
            return Ok(false);
        }
        remaining -= size as u64;
    }
    Ok(source.read(&mut left[..1])? == 0 && copy.read(&mut right[..1])? == 0)
}

/// The first regular file below the directory `dir` that has more than one name. It follows no link.
#[cfg(target_os = "macos")]
fn named_twice(dir: &Path) -> io::Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        let found = match metadata.is_dir() {
            true => named_twice(&entry.path())?,
            false => (metadata.is_file() && metadata.nlink() > 1).then(|| entry.path()),
        };
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

#[cfg(target_os = "macos")]
fn writable_below(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            writable_below(&entry.path())?;
        } else if metadata.is_file() && writable(metadata.permissions()) != metadata.permissions() {
            fs::set_permissions(entry.path(), writable(metadata.permissions()))?;
        }
    }
    Ok(())
}

/// Whether a directory below `dir` holds a `CACHEDIR.TAG`. Counts each file below `dir` in `copied`, up to `most`
/// ([`Copied::count`]).
#[cfg(target_os = "macos")]
fn tagged(dir: &Path, copied: &mut Copied, most: &Copied) -> io::Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if fs::symlink_metadata(entry.path().join("CACHEDIR.TAG")).is_ok() || tagged(&entry.path(), copied, most)? {
                return Ok(true);
            }
        } else if !kind.is_symlink() {
            copied.count(entry.metadata()?.len(), most)?;
        }
    }
    Ok(false)
}

/// Places the read-only store file `source` at the new `target`: a clone on macOS, which APFS makes faster than a hard
/// link, else a hard link. A file that has the most links that its volume allows (NTFS allows 1,023) takes a copy.
pub(crate) fn place(source: &Path, target: &Path) -> io::Result<()> {
    #[cfg(unix)]
    const MOST_LINKS: i32 = libc::EMLINK;
    #[cfg(windows)]
    const MOST_LINKS: i32 = windows_sys::Win32::Foundation::ERROR_TOO_MANY_LINKS.cast_signed();
    if cfg!(target_os = "macos") {
        return copy(source, target);
    }
    match fs::hard_link(source, target) {
        Err(error) if error.raw_os_error() == Some(MOST_LINKS) => copy(source, target),
        linked => linked,
    }
}

/// Clones the store directory `source` to the new `target` in one `clonefile` call, which keeps the modes of the files.
/// A failed clone leaves the target unchanged.
#[cfg(target_os = "macos")]
pub(crate) fn clone_dir(source: &Path, target: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let c = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other);
    let (from, to) = (c(source)?, c(target)?);
    // SAFETY: both paths are strings that end in NUL and live until the call returns.
    #[expect(unsafe_code, reason = "a foreign call")]
    let cloned = unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) };
    if cloned == 0 {
        return Ok(());
    }
    Err(io::Error::last_os_error())
}

/// Return whether `aside` holds the old directory after a swap with a clone.
/// A swap gives each object its own inode when rustc shares it with the incremental cache.
/// If the volume cannot clone a directory, [`protect`](super::protect) separates each shared object.
#[cfg(target_os = "macos")]
pub(crate) fn separate(dir: &Path, aside: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if super::object(Path::new(&entry.file_name())) && entry.metadata()?.nlink() > 1 {
            return match clone_dir(dir, aside) {
                Ok(()) => rename_flagged(aside, dir, SWAP).map(|()| true),
                Err(_) => Ok(false),
            };
        }
    }
    Ok(false)
}

/// Copies the file `source` to `target` with its permissions. Linux asks the volume to clone the file first
/// (`FICLONE`: btrfs, XFS). A file with holes, which has fewer blocks than its length, copies only its data
/// ([`copy_data`]). Else `fallocate` reserves the length, so ext4 allocates the blocks together and not for each page.
/// A volume that reserves nothing copies all the same.
#[cfg(target_os = "linux")]
pub(crate) fn copy(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    let mut from = fs::File::open(source)?;
    let metadata = from.metadata()?;
    let mut to = fs::File::create(target)?;
    to.set_permissions(metadata.permissions())?;
    if clone_into(&from, &to) {
        return Ok(());
    }
    if metadata.blocks().saturating_mul(512) < metadata.len() {
        return copy_data(&from, &to, metadata.len());
    }
    let length = libc::off_t::try_from(metadata.len()).map_err(io::Error::other)?;
    // SAFETY: the descriptor is an open file of this process.
    #[expect(unsafe_code, reason = "a foreign call")]
    unsafe {
        libc::fallocate(to.as_raw_fd(), 0, 0, length);
    }
    io::copy(&mut from, &mut to).map(drop)
}

/// Copies each range of data of the file `from` to the same place in the empty file `to`, and gives `to` the length
/// `length`. So each hole of `from` stays a hole (`SEEK_DATA`, `SEEK_HOLE`). A volume that reports no hole gives one
/// range of data, the whole file.
#[cfg(target_os = "linux")]
fn copy_data(mut from: &fs::File, mut to: &fs::File, length: u64) -> io::Result<()> {
    use std::{
        io::{Read, Seek, SeekFrom},
        os::fd::AsRawFd,
    };
    let descriptor = from.as_raw_fd();
    // The next offset at or after `at` where data, or a hole, begins. `None` past the last data.
    let next = |whence: libc::c_int, at: u64| -> io::Result<Option<u64>> {
        let at = libc::off_t::try_from(at).map_err(io::Error::other)?;
        // SAFETY: the descriptor is an open file of this process.
        #[expect(unsafe_code, reason = "a foreign call")]
        let found = unsafe { libc::lseek(descriptor, at, whence) };
        match u64::try_from(found) {
            Ok(found) => Ok(Some(found)),
            Err(_) => match io::Error::last_os_error() {
                error if error.raw_os_error() == Some(libc::ENXIO) => Ok(None),
                error => Err(error),
            },
        }
    };
    let mut at = 0;
    while let Some(data) = next(libc::SEEK_DATA, at)? {
        let end = next(libc::SEEK_HOLE, data)?.unwrap_or(length);
        from.seek(SeekFrom::Start(data))?;
        to.seek(SeekFrom::Start(data))?;
        io::copy(&mut from.take(end - data), &mut to)?;
        at = end;
    }
    to.set_len(length)
}

/// Whether the volume cloned the file `from` into the empty file `to` (`FICLONE`: btrfs, XFS).
#[cfg(target_os = "linux")]
pub(crate) fn clone_into(from: &fs::File, to: &fs::File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: both descriptors are open files of this process.
    #[expect(unsafe_code, reason = "a foreign call")]
    let cloned = unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) };
    cloned == 0
}

/// Copies the file `source` to `target` with its permissions: a clone where the volume clones.
#[cfg(not(target_os = "linux"))]
pub(crate) fn copy(source: &Path, target: &Path) -> io::Result<()> {
    fs::copy(source, target).map(drop)
}

/// Whether the volume cloned the file `source` to the new file `target`. A volume that cannot clone leaves no file.
#[cfg(target_os = "linux")]
pub(crate) fn cloned(source: &Path, target: &Path) -> io::Result<bool> {
    let from = fs::File::open(source)?;
    let to = fs::File::create_new(target)?;
    if clone_into(&from, &to) {
        return Ok(true);
    }
    drop(to);
    fs::remove_file(target)?;
    Ok(false)
}

/// Whether the volume cloned the file `source` to the new file `target` (`clonefile`: APFS). Another volume, or one
/// that cannot clone, leaves no file.
#[cfg(target_os = "macos")]
pub(crate) fn cloned(source: &Path, target: &Path) -> io::Result<bool> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let c = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other);
    let (from, to) = (c(source)?, c(target)?);
    // SAFETY: both paths are strings that end in NUL and live until the call returns.
    #[expect(unsafe_code, reason = "a foreign call")]
    let cloned = unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) };
    if cloned == 0 {
        return Ok(true);
    }
    match io::Error::last_os_error() {
        error if matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EXDEV)) => Ok(false),
        error => Err(error),
    }
}

/// Windows has no call that only clones a file. So a placement takes a hard link, which takes no new blocks either.
#[cfg(windows)]
pub(crate) fn cloned(_: &Path, _: &Path) -> io::Result<bool> {
    Ok(false)
}

/// Exchanges `temporary` and `target`, then removes the old file. With no file at `target`, or a filesystem with no
/// exchange, a rename. Do not rename over `target`: with `auto_da_alloc`, ext4 then writes the new data before the
/// rename returns. A final file needs no durability, because the first build of each boot writes it again.
#[cfg(target_os = "linux")]
pub(crate) fn rename_over(temporary: &Path, target: &Path) -> io::Result<()> {
    match rename_flagged(temporary, target, SWAP) {
        Ok(()) => fs::remove_file(temporary),
        Err(_) => fs::rename(temporary, target),
    }
}

/// The flags of [`rename_flagged`]: a rename that refuses an entry at its target, and an exchange of the two entries.
#[cfg(target_os = "linux")]
pub(super) const NEW: libc::c_uint = libc::RENAME_NOREPLACE;

#[cfg(target_os = "linux")]
pub(super) const SWAP: libc::c_uint = libc::RENAME_EXCHANGE;

#[cfg(target_os = "macos")]
pub(super) const NEW: libc::c_uint = libc::RENAME_EXCL;

#[cfg(target_os = "macos")]
pub(super) const SWAP: libc::c_uint = libc::RENAME_SWAP;

/// Renames `from` to `to` in one call with `flags`: [`NEW`] or [`SWAP`]. Linux makes the call to the kernel itself,
/// because glibc before 2.28 has no `renameat2`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn rename_flagged(from: &Path, to: &Path, flags: libc::c_uint) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let c = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other);
    let (from, to) = (c(from)?, c(to)?);
    // SAFETY: both paths are strings that end in NUL and live until the call returns.
    #[expect(unsafe_code, reason = "a foreign call")]
    let renamed = unsafe {
        #[cfg(target_os = "linux")]
        let renamed = libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            flags,
        );
        #[cfg(target_os = "macos")]
        let renamed = libc::renamex_np(from.as_ptr(), to.as_ptr(), flags);
        renamed
    };
    if renamed == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn rename_over(temporary: &Path, target: &Path) -> io::Result<()> {
    fs::rename(temporary, target)
}

/// Renames `temporary` onto `target`. A running executable at `target` cannot be replaced, so it goes aside to
/// `<name>.<process ID>.old` first. The old files of earlier writes go where no program runs them any more.
#[cfg(windows)]
pub(crate) fn rename_over(temporary: &Path, target: &Path) -> io::Result<()> {
    let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(io::Error::other("a final artifact has no directory"));
    };
    let mut prefix = name.to_owned();
    prefix.push(".");
    let old = |entry: &fs::DirEntry| {
        let file = entry.file_name();
        file.as_encoded_bytes().starts_with(prefix.as_encoded_bytes()) && file.as_encoded_bytes().ends_with(b".old")
    };
    for entry in fs::read_dir(dir)?.flatten().filter(old) {
        fs::remove_file(entry.path()).unwrap_or_default();
    }
    match fs::rename(temporary, target) {
        Err(error) if target.exists() => {
            let mut aside = prefix;
            aside.push(format!("{}.old", std::process::id()));
            match fs::rename(target, dir.join(aside)) {
                // Another build can move the target aside first.
                Err(moved) if moved.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            fs::rename(temporary, target)
        }
        renamed => renamed,
    }
}

pub(super) fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::File::options()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(bytes)
}
