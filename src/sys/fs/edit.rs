//! Edit sets: files that one change replaces together, or not at all.

use super::At;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::{NEW, SWAP, rename_flagged};
use super::{order, real, slashed, unique, wait_lock, workspace_lock, write_new};
use crate::digest::B3;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

/// A failed replacement, and its temporary file when that file remains.
pub(crate) type Unreplaced = (io::Error, Option<PathBuf>);

/// Replaces `path` with `bytes` through a temporary file beside it. The caller holds the lock of `path`, so only the
/// caller owns the temporary path. A temporary file that a failure leaves goes at the next replacement.
pub(crate) fn replace(path: &Path, bytes: &[u8]) -> Result<(), Unreplaced> {
    let temporary = path.with_extension("tmp");
    let orphan = match fs::remove_file(&temporary) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    };
    let replaced = orphan
        .and_then(|()| write_new(&temporary, bytes))
        .and_then(|()| fs::rename(&temporary, path));
    replaced.map_err(|error| {
        fs::remove_file(&temporary).unwrap_or_default();
        (error, fs::symlink_metadata(&temporary).is_ok().then_some(temporary))
    })
}

/// A pending edit of a file of the workspace, such as a lock.
#[derive(Debug)]
pub(crate) struct Edit {
    pub(crate) path: PathBuf,
    /// The digest of the bytes that the plan read, or `None` for a new file.
    pub(crate) base: Option<B3>,
    /// The new bytes, or `None` to remove the file. Empty bytes give an empty file.
    pub(crate) bytes: Option<Vec<u8>>,
}

impl Edit {
    /// The edit that undoes this one after it publishes. `old` holds the bytes of its base, or `None` for a new file.
    pub(crate) fn back(&self, old: Option<Vec<u8>>) -> Self {
        Self {
            path: self.path.clone(),
            base: self.bytes.as_deref().map(B3::of),
            bytes: old,
        }
    }
}

/// The part of the absolute `path` below a spelling of the root `root`, whose real path is `real`: `root`, `real`, or
/// the first ancestor of `path` whose real path is `real`. A link above the root gives such a spelling, as `/var` does
/// for `/private/var` on macOS.
pub(crate) fn below<'p>(root: &Path, real: &Path, path: &'p Path) -> Option<&'p Path> {
    let spelled = || {
        let mut above: Vec<&Path> = path.ancestors().collect();
        above.reverse();
        let root = above
            .into_iter()
            .find(|above| self::real(above).is_ok_and(|above| above == real))?;
        path.strip_prefix(root).ok()
    };
    (path.strip_prefix(root).or_else(|_| path.strip_prefix(real)).ok()).or_else(spelled)
}

/// The file that the edit path `path` names below `root`, relative to `root`. A relative
/// `path` is below `root`. An absolute `path` must be below a spelling of the root ([`below`]). No component below the
/// root may be `..`, a root, or a prefix, and no file or directory below the root may be a link: a write there could
/// leave the workspace, or replace a link with a file. The check follows no link below the root.
///
/// # Errors
///
/// `InvalidInput` with the cause, or the error of a stat.
pub(crate) fn confined(root: &Path, real: &Path, path: &Path) -> io::Result<PathBuf> {
    let refused = |cause: String| io::Error::new(io::ErrorKind::InvalidInput, cause);
    let rest = match path.is_absolute() {
        true => below(root, real, path).ok_or_else(|| refused("it is outside the root".to_owned()))?,
        false => path,
    };
    let mut relative = PathBuf::new();
    for component in rest.components() {
        match component {
            Component::Normal(name) => relative.push(name),
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(refused("it leaves the root".to_owned()));
            }
        }
        match fs::symlink_metadata(root.join(&relative)) {
            Ok(metadata) if metadata.is_symlink() => {
                return Err(refused(format!("`{}` is a link", slashed(&relative))));
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    match relative.as_os_str().is_empty() {
        true => Err(refused("it names no file".to_owned())),
        false => Ok(relative),
    }
}

/// Applies the set `edits`. Each edit first writes its bytes to a temporary file beside its file, so a failure there
/// publishes nothing. Then, under the lock of the workspace in `state`, each edit publishes in one rename that checks
/// its base ([`publish`]). A failure there undoes the earlier publications of the set. subrosa never removes or
/// replaces unread bytes: other bytes stay at their path, or the error names their location.
///
/// # Errors
///
/// The index of the edit that failed, and its error. `InvalidInput` comes before any write: for a file that an earlier
/// edit of the set names, and for a deletion with no base. `AlreadyExists` when another process changed its file after
/// the plan read it.
pub(crate) fn apply(edits: &[Edit], state: Option<&Path>) -> Result<(), (usize, io::Error)> {
    let staged = staged(edits)?;
    published(edits, &staged, state)
}

/// Checks the set `edits`, then stages the bytes of each edit. Gives the temporary file of each edit, `None` for a
/// deletion.
fn staged(edits: &[Edit]) -> Result<Vec<Option<PathBuf>>, (usize, io::Error)> {
    for (index, edit) in edits.iter().enumerate() {
        let refused = match edit.base {
            None if edit.bytes.is_none() => "a deletion needs the base of its file",
            _ if edits[..index].iter().any(|other| other.path == edit.path) => "the set edits this file twice",
            _ => continue,
        };
        return Err((index, io::Error::new(io::ErrorKind::InvalidInput, refused)));
    }
    let mut staged = Vec::with_capacity(edits.len());
    for (index, edit) in edits.iter().enumerate() {
        match (edit.bytes.as_deref())
            .map(|bytes| stage(&edit.path, &edit.path, bytes))
            .transpose()
        {
            Ok(temporary) => staged.push(temporary),
            Err(error) => {
                unstage(&staged);
                return Err((index, error));
            }
        }
    }
    Ok(staged)
}

/// Applies the set `edits` as [`apply`] does, but first orders the bytes of each staged file and of `files`, and the
/// entries of `dirs`, before the first rename of the set ([`order`]). So after a host failure no file of the set holds
/// a rename with no bytes.
///
/// # Errors
///
/// As [`apply`]. A failed order publishes nothing, and gives the index 0.
pub(crate) fn apply_ordered(
    edits: &[Edit],
    state: Option<&Path>,
    (files, dirs): (&[PathBuf], &[PathBuf]),
) -> Result<(), (usize, io::Error)> {
    let staged = staged(edits)?;
    if let Some(first) = edits.first() {
        let ahead: Vec<PathBuf> = (files.iter().cloned())
            .chain(staged.iter().flatten().cloned())
            .collect();
        let later = first.path.parent().unwrap_or(&first.path);
        if let Err(error) = order(&ahead, dirs, later) {
            unstage(&staged);
            return Err((0, error));
        }
    }
    published(edits, &staged, state)
}

fn unstage(staged: &[Option<PathBuf>]) {
    (staged.iter().flatten()).for_each(|path| fs::remove_file(path).unwrap_or_default());
}

fn published(edits: &[Edit], staged: &[Option<PathBuf>], state: Option<&Path>) -> Result<(), (usize, io::Error)> {
    let wait = |file: fs::File, _: &[u8]| wait_lock(&file).map(|()| file.into());
    let _held = state
        .map(|dir| workspace_lock(dir, wait))
        .transpose()
        .map_err(|error| {
            unstage(staged);
            (0, error)
        })?;
    let mut displaced = Vec::with_capacity(edits.len());
    for (index, (edit, from)) in edits.iter().zip(staged).enumerate() {
        match publish(from.as_deref(), edit) {
            Ok(out) => displaced.push(out),
            Err(error) => {
                if let (Some(from), Some(bytes)) = (from, &edit.bytes) {
                    discard(from, bytes).unwrap_or_default();
                }
                unstage(&staged[index + 1..]);
                let undone = (edits.iter().zip(displaced).rev()).filter_map(|(edit, out)| undo(edit, out).err());
                let error = undone.fold(error, |error, undo| {
                    io::Error::new(error.kind(), format!("{error}. The undo of the set failed: {undo}"))
                });
                return Err((index, error));
            }
        }
    }
    for out in displaced.into_iter().flatten() {
        fs::remove_file(out).unwrap_or_default();
    }
    Ok(())
}

/// Writes a private edit through a fresh file. A hard link to the saved workspace must never receive the write.
pub(crate) fn write_private(path: &Path, saved: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = stage(path, saved, bytes)?;
    fs::rename(&temporary, path).map_err(|error| uninstalled(error, &temporary))
}

fn uninstalled(error: io::Error, path: &Path) -> io::Error {
    match fs::remove_file(path) {
        Ok(()) => error,
        Err(_) => kept(error, path),
    }
}

/// Stages new bytes beside their destination. On Unix the saved file supplies its access rules.
fn stage(path: &Path, saved: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    use std::io::Write as _;
    let mut options = fs::File::options();
    options.create_new(true).write(true);
    #[cfg(unix)]
    let original = {
        use std::os::unix::fs::OpenOptionsExt as _;
        match regular(saved) {
            Ok(source) => {
                options.mode(0o600);
                Some(source)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        }
    };
    #[cfg(windows)]
    let _ = saved;
    // A previous process with the same ID can leave temporary names. Limit the search for a free name.
    for _ in 0..64 {
        let temporary = unique(path);
        let mut file = match options.open(&temporary) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        #[cfg(unix)]
        let access = original.as_ref().map_or(Ok(()), |source| set_access(source, &file));
        #[cfg(not(unix))]
        let access = Ok(());
        let written = access.and_then(|()| file.write_all(bytes));
        drop(file);
        return written
            .map_err(|error| uninstalled(error, &temporary))
            .map(|()| temporary);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not reserve a temporary edit file",
    ))
}

/// Copies the access rules before any new bytes become readable.
#[cfg(unix)]
fn set_access(source: &fs::File, file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, fchown};
    let original = source.metadata()?;
    let created = file.metadata()?;
    let uid = (original.uid() != created.uid()).then(|| original.uid());
    let gid = (original.gid() != created.gid()).then(|| original.gid());
    if uid.is_some() || gid.is_some() {
        fchown(file, uid, gid)?;
    }
    // Changed executable bytes must not inherit set-user-ID or set-group-ID.
    file.set_permissions(fs::Permissions::from_mode(original.mode() & 0o777))?;
    copy_acl(source, file)
}

/// Copies the Darwin access list, including its absence. Keep other extended attributes outside the edited file.
#[cfg(target_os = "macos")]
fn copy_acl(source: &fs::File, file: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: both handles remain open. A null state requests the default behavior.
    #[expect(unsafe_code, reason = "Darwin copies access lists between open file descriptors")]
    let result = unsafe {
        libc::fcopyfile(
            source.as_raw_fd(),
            file.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_ACL,
        )
    };
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Copies the Linux access list. A destination can inherit a list even when the source has none.
#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "Linux exposes the POSIX access list through file descriptor attributes"
)]
fn copy_acl(source: &fs::File, file: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let name = c"system.posix_acl_access".as_ptr();
    let absent = |error: &io::Error| matches!(error.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP));
    // SAFETY: a zero buffer size requests the attribute size on this open descriptor.
    let size = unsafe { libc::fgetxattr(source.as_raw_fd(), name, std::ptr::null_mut(), 0) };
    if size < 0 {
        let error = io::Error::last_os_error();
        if !absent(&error) {
            return Err(error);
        }
        // SAFETY: the descriptor and attribute name remain valid.
        if unsafe { libc::fremovexattr(file.as_raw_fd(), name) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        return if absent(&error) { Ok(()) } else { Err(error) };
    }
    // Linux limits an extended attribute to 64 KiB.
    let length = usize::try_from(size).ok().filter(|n| *n <= 65536).ok_or_else(changed)?;
    let mut acl = vec![0u8; length];
    // SAFETY: the buffer has the length given to each call.
    let read = unsafe { libc::fgetxattr(source.as_raw_fd(), name, acl.as_mut_ptr().cast(), length) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    if read != size {
        return Err(changed());
    }
    // SAFETY: the read initialized the complete buffer. The destination remains open.
    match unsafe { libc::fsetxattr(file.as_raw_fd(), name, acl.as_ptr().cast(), length, 0) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Removes each new file of `edits`, which [`apply`] published, while it holds the bytes of its edit. A file of other
/// bytes stays.
///
/// # Errors
///
/// The first error, which names its file, and where the bytes of that file stay when they cannot come back.
pub(crate) fn withdraw<'e>(edits: impl IntoIterator<Item = &'e Edit>) -> io::Result<()> {
    (edits.into_iter())
        .filter_map(|edit| Some(withdrawn(&edit.path, edit.bytes.as_deref()?).at(&edit.path)))
        .fold(Ok(()), Result::and)
}

/// Removes the file at `path` while it holds `bytes`. It goes aside first, so no writer opens it by its name between the
/// check and the removal. A file of other bytes comes back.
fn withdrawn(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let aside = unique(path);
    match fs::rename(path, &aside) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        moved => moved?,
    }
    discard(&aside, bytes).or_else(|_| rename_new(&aside, path).map_err(|error| kept(error, &aside)))
}

/// Undoes the publication of `edit`, which displaced the file at `out`.
fn undo(edit: &Edit, out: Option<PathBuf>) -> io::Result<()> {
    let withdrawn = (edit.bytes.as_deref()).map_or(Ok(()), |bytes| withdrawn(&edit.path, bytes));
    match out {
        Some(out) => (withdrawn.and_then(|()| rename_new(&out, &edit.path))).map_err(|error| kept(error, &out)),
        None => withdrawn,
    }
}

/// Renames the staged file `from` to the path of `edit` while its base still matches, or moves the file of a deletion
/// aside while it holds its base. Gives the path of the file that it displaced.
///
/// A new file takes the one call of Linux or macOS that refuses an entry at its target, also a symlink:
/// `RENAME_NOREPLACE` or `RENAME_EXCL`. Elsewhere a hard link refuses it, and `from` goes after. NTFS, APFS, ext4, and
/// NFS each link. FAT does not.
///
/// A file with a base takes one exchange on Linux and macOS, `RENAME_EXCHANGE` or `RENAME_SWAP`, so a reader always
/// finds a file. Displaced bytes that are not the base then go back. Elsewhere, and for a deletion, the file goes aside
/// first and must hold the base, so a reader can find no file between the two renames. Windows has no exchange:
/// `ReplaceFileW` also makes two renames, and a failure between them can leave no file.
fn publish(from: Option<&Path>, edit: &Edit) -> io::Result<Option<PathBuf>> {
    let base = match (edit.base, from) {
        (Some(base), _) => base,
        (None, Some(from)) => return rename_new(from, &edit.path).map(|()| None).map_err(conflict),
        // `apply` refuses a deletion with no base.
        (None, None) => return Err(io::ErrorKind::InvalidInput.into()),
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(from) = from {
        match rename_flagged(from, &edit.path, SWAP) {
            Ok(()) if file_digest(from).is_ok_and(|digest| digest == base) => return Ok(Some(from.to_path_buf())),
            // Another process changed the file, so its bytes go back.
            Ok(()) => {
                rename_flagged(from, &edit.path, SWAP).map_err(|error| kept(error, from))?;
                let bytes = edit.bytes.as_deref().unwrap_or_default();
                return discard(from, bytes).and_then(|()| Err(changed()));
            }
            Err(error) if !unsupported(&error) => return Err(conflict(error)),
            Err(_) => {}
        }
    }
    let aside = unique(&edit.path);
    fs::rename(&edit.path, &aside).map_err(conflict)?;
    let published = match file_digest(&aside).is_ok_and(|digest| digest == base) {
        true => from.map_or(Ok(()), |from| rename_new(from, &edit.path).map_err(conflict)),
        false => Err(changed()),
    };
    match published {
        Ok(()) => Ok(Some(aside)),
        Err(error) => match rename_new(&aside, &edit.path) {
            Ok(()) => Err(error),
            Err(_) => Err(kept(error, &aside)),
        },
    }
}

/// Exchanges two installation files under their directory lock. The native exchange keeps both names live.
pub(crate) fn exchange(first: &Path, second: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    match rename_flagged(first, second, SWAP) {
        Err(error) if unsupported(&error) => {}
        exchanged => return exchanged,
    }
    let aside = unique(first);
    let rename = |from: &Path, to: &Path| super::rename_unheld(from, to).at(from);
    rename(first, &aside)?;
    if let Err(error) = rename(second, first) {
        rename(&aside, first).map_err(|restore| kept(restore, &aside))?;
        return Err(error);
    }
    if let Err(error) = rename(&aside, second) {
        rename(first, second)
            .and_then(|()| rename(&aside, first))
            .map_err(|restore| kept(restore, &aside))?;
        return Err(error);
    }
    Ok(())
}

/// Renames `from` to `to`, where no entry may be, also no symlink: else `AlreadyExists` (see [`publish`]).
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    match rename_flagged(from, to, NEW) {
        Err(error) if unsupported(&error) => {}
        renamed => return renamed,
    }
    fs::hard_link(from, to)?;
    fs::remove_file(from).unwrap_or_default();
    Ok(())
}

/// Whether the volume has no rename of [`rename_flagged`]: Linux gives `EINVAL`, and macOS `ENOTSUP`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn unsupported(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP))
}

/// Removes the file at `path`, a temporary name of this process, while it holds `bytes`. A path with no entry is gone.
/// A symlink to nothing is an entry. Else the entry stays, and the error names it.
fn discard(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let gone = || fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    match file_digest(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && gone() => Ok(()),
        Ok(digest) if digest == B3::of(bytes) => fs::remove_file(path),
        _ => Err(kept(changed(), path)),
    }
}

/// Hashes a regular file through one handle, so an edit cannot claim a link to matching bytes.
fn file_digest(path: &Path) -> io::Result<B3> {
    B3::read(&mut regular(path)?)
}

fn regular(path: &Path) -> io::Result<fs::File> {
    super::open_regular(path)?.map(|(file, _)| file).ok_or_else(changed)
}

fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "another process changed it after subrosa read it",
    )
}

fn conflict(error: io::Error) -> io::Error {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::AlreadyExists => changed(),
        _ => error,
    }
}

fn kept(error: io::Error, path: &Path) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("{error}. The bytes of the file stay in `{}`", path.display()),
    )
}

/// Gives the file at `path` a new modification time, which moves its change time. Writing the times needs no write
/// access to a file that is read-only.
pub(crate) fn renew(path: &Path) -> io::Result<()> {
    fs::set_times(path, fs::FileTimes::new().set_modified(std::time::SystemTime::now()))
}
