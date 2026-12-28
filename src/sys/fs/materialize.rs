//! The share of a final file of the store with a target directory.

use super::{
    RACY_NS, Stat, Tuple, boot, copy, digest_note, links, metadata, note, rename_over, same, writable, write_note,
};
use crate::format::native;
use std::{
    fs, io,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

/// Copies the file `source` to `target` as a writable file of its own, a clone or a copy, never a hard link ([`share`]
/// gives a link). The copy replaces `target` in one rename (`rename_over`), so a reader sees the old file or the new
/// one, never a part.
pub(crate) fn materialize(source: &Path, target: &Path, notes: Option<&Path>) -> io::Result<()> {
    let notes = match notes {
        Some(notes) => Some((notes, metadata(source)?.stat())),
        None => None,
    };
    if let Some(notes) = notes
        && let Ok(current) = metadata(target)
        && noted_final(notes, (source, target), current.tuple)
    {
        return Ok(());
    }
    place_final(source, target, notes, |temporary| writable_copy(source, temporary))
}

/// Publishes a writable copy of a sealed directory. Each reader opens one complete version.
pub(crate) fn materialize_directory(source: &Path, target: &Path, staging: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(source)?.is_dir() {
        return Err(io::Error::other("the stored bundle is not a directory"));
    }
    publish_directory(target, staging, |next| super::copy_stored(source, source, next))
}

/// Restore a directory after an interrupted exchange. Call only with the publication lock.
pub(crate) fn recover_directory(target: &Path, staging: &Path) -> io::Result<()> {
    let old = staging.join("previous");
    if !target.try_exists()? && old.try_exists()? {
        if !fs::symlink_metadata(staging)?.is_dir() || !fs::symlink_metadata(&old)?.is_dir() {
            return Err(io::Error::other("the previous installation is not a directory"));
        }
        super::rename_unheld(&old, target)?;
    }
    Ok(())
}

/// Builds a directory in private and replaces its target. The caller holds the target lock through publication.
pub(crate) fn publish_directory(
    target: &Path,
    staging: &Path,
    build: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("a final directory has no parent"))?;
    fs::create_dir_all(parent)?;
    let (next, old) = (staging.join("new"), staging.join("previous"));
    match fs::create_dir(staging) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(staging)?.is_dir() => {
            recover_directory(target, staging)?;
            super::remove_protected(staging)?;
            fs::create_dir(staging)?;
        }
        created => created?,
    }
    let placed = build(&next).and_then(|()| replace_directory(&next, target, &old));
    if placed.is_err() && old.try_exists()? {
        // A failed rollback leaves the previous directory at the path in the error.
        return placed;
    }
    let removed = super::remove_protected(staging);
    placed.and(removed)
}

/// Replaces a directory as a unit. A filesystem without an exchange keeps the previous directory until publication succeeds.
fn replace_directory(next: &Path, target: &Path, old: &Path) -> io::Result<()> {
    let error = match fs::rename(next, target) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    if !fs::symlink_metadata(target).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(error);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    match super::rename_flagged(next, target, super::SWAP) {
        Ok(()) => return Ok(()),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EINVAL | libc::ENOSYS)) => {}
        Err(error) => return Err(error),
    }
    super::rename_unheld(target, old)?;
    if let Err(error) = super::rename_unheld(next, target) {
        super::rename_unheld(old, target).map_err(|restore| {
            io::Error::other(format!(
                "cannot publish the directory: {error}. Its previous version is at `{}`: {restore}",
                old.display()
            ))
        })?;
        return Err(error);
    }
    Ok(())
}

/// Who uses a file of the store that [`share`] places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Holder {
    /// subrosa, which reads the file again: a test binary that it runs, or a library that a compile reads. Each
    /// worktree takes a read-only hard link.
    Subrosa,
    /// The user, who can change the file. One path takes a writable hard link, and each other path takes a copy.
    User,
}

/// Places the file `source` of the store at `target` with no new blocks where the volume allows: a clone, else a hard
/// link, else a writable copy. Gives false, and places nothing, when a write through a hard link changed `source` after
/// its seal gave `sealed` ([`rewritten`]).
///
/// A link for [`Holder::Subrosa`] is read-only. A link for [`Holder::User`] is writable, and `source` takes it only
/// while no other path names it. So a change by the user in one worktree reaches no file of another worktree, which
/// takes a copy. A copy is whole only when `source` kept its stat while the copy ran.
pub(crate) fn share(source: &Path, target: &Path, notes: &Path, (sealed, holder): (Stat, Holder)) -> io::Result<bool> {
    if rewritten(source, sealed)? {
        return Ok(false);
    }
    let notes = (notes, sealed);
    if let Ok(current) = metadata(target)
        && (noted_final(notes, (source, target), current.tuple) || same(source, target))
    {
        return Ok(true);
    }
    let mut linked = false;
    place_final(source, target, Some(notes), |temporary| {
        #[cfg(unix)]
        if super::cloned(source, temporary)? {
            use std::os::unix::fs::PermissionsExt;
            // FICLONE shares the data blocks but leaves the permissions of the new file in place.
            return fs::set_permissions(temporary, writable(fs::Permissions::from_mode(sealed.2)));
        }
        linked = link(source, temporary, holder)?;
        if linked {
            return Ok(());
        }
        // A volume with no hard links, another volume, or a file that another path holds takes a copy.
        writable_copy(source, temporary)
    })?;
    if linked || !rewritten(source, sealed)? {
        return Ok(true);
    }
    // A write through the link of another path changed `source` while the copy ran.
    fs::remove_file(target)?;
    Ok(false)
}

/// Whether `temporary` became a hard link to the file `source` of the store for `holder`. A link for the user needs a
/// file with no other name, before the link and after it: a second link that another worktree makes at the same time
/// leaves three names, and then this link goes. Its file takes write access for its owner. A volume or a file that
/// refuses the link, or the write access, leaves no file.
fn link(source: &Path, temporary: &Path, holder: Holder) -> io::Result<bool> {
    let names = || links(source, &fs::metadata(source)?);
    if holder == Holder::User && names()? != 1 || fs::hard_link(source, temporary).is_err() {
        return Ok(false);
    }
    let alone = holder == Holder::Subrosa
        || names()? == 2 && fs::set_permissions(source, writable(fs::metadata(source)?.permissions())).is_ok();
    if !alone {
        fs::remove_file(temporary)?;
    }
    Ok(alone)
}

/// Whether the note in `notes` of the final file `target` from `source` holds the stat `sealed` of `source`, the stat
/// `tuple` of `target`, and this boot.
fn noted_final((notes, sealed): (&Path, Stat), (source, target): (&Path, &Path), tuple: Tuple) -> bool {
    materialized_note((source, sealed), target, tuple).is_some_and(|(name, body)| {
        note(&notes.join(name.digits(32)), &body, usize::MAX).is_some_and(|payload| payload.is_empty())
    })
}

/// Cuts the modification time of the file `file` to an even second ([`even`]), and gives its stat from before the cut.
/// This stat shows the run that made the file, because two runs in one even second can give files of one size.
pub(crate) fn seal(file: &Path) -> io::Result<Stat> {
    let sealed = metadata(file)?.stat();
    let time = UNIX_EPOCH + Duration::from_nanos(u64::try_from(even(sealed).1).map_err(io::Error::other)?);
    fs::set_times(file, fs::FileTimes::new().set_modified(time))?;
    Ok(sealed)
}

/// The stat that a file keeps after its seal gave `sealed`. GNU tar and the layers of an image keep whole seconds, and
/// the plain time of a zip keeps two. So a store that comes back from an archive holds each seal, and no program links
/// again. The time lies before the seal, so no later write gives it.
pub(crate) const fn even((size, modified, rights): Stat) -> Stat {
    (size, modified - modified.rem_euclid(RACY_NS), rights)
}

/// Whether the file `file` of a sealed output directory of the store changed after [`seal`] gave `sealed`. A write
/// through a hard link of the file moves its size or its modification time, and a change of its rights moves its rights.
fn rewritten(file: &Path, sealed: Stat) -> io::Result<bool> {
    match metadata(file) {
        Ok(metadata) => Ok(metadata.stat() != even(sealed)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Whether the stat tuples `one` and `two` name one file with the same bytes: the same identity, size, modification
/// time, and mode. A rename or a new name of the file moves its change time.
fn unmoved(one: Tuple, two: Tuple) -> bool {
    (one.0, one.1, one.2, one.3, one.5) == (two.0, two.1, two.2, two.3, two.5)
}

/// Windows with no boot ID flushes the copy. Elsewhere the stamp of a final file holds the boot, so the first build of
/// each boot writes it again.
fn writable_copy(source: &Path, temporary: &Path) -> io::Result<()> {
    copy(source, temporary)?;
    fs::set_permissions(temporary, writable(fs::metadata(temporary)?.permissions()))?;
    #[cfg(windows)]
    if boot().is_none() {
        fs::File::options().write(true).open(temporary)?.sync_all()?;
    }
    Ok(())
}

/// Writes the final file `target` through `write`, which makes a temporary file beside `target`, then replaces `target`
/// in one rename. With `notes` and the stat of `source`, a note binds the stat of the file to `source` and the boot.
fn place_final(
    source: &Path,
    target: &Path,
    notes: Option<(&Path, Stat)>,
    write: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(io::Error::other("a final artifact has no directory"));
    };
    fs::create_dir_all(dir)?;
    let mut temporary = name.to_owned();
    temporary.push(format!(".{}.tmp", std::process::id()));
    let temporary = dir.join(temporary);
    // A temporary file of a process that died can be a hard link to the store, so no write opens it.
    match fs::remove_file(&temporary) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let placed = write(&temporary).and_then(|()| {
        let staged = metadata(&temporary)?.tuple;
        rename_over(&temporary, target)?;
        if let Some((notes, sealed)) = notes
            && let Ok(current) = metadata(target)
            && unmoved(staged, current.tuple)
            && let Some((name, body)) = materialized_note((source, sealed), target, current.tuple)
        {
            write_note(notes, name.digits(32), body, &[]);
        }
        Ok(())
    });
    if placed.is_err() {
        fs::remove_file(&temporary).unwrap_or_default();
    }
    placed
}

/// The note that binds the stat `tuple` of a final file to its source, the stat of the source, and the boot. An action
/// that runs again after a sweep writes another file at the same path of the store.
fn materialized_note(
    (source, (size, modified, mode)): (&Path, Stat),
    target: &Path,
    tuple: Tuple,
) -> Option<(crate::digest::Hex, Vec<u8>)> {
    let boot = boot()?;
    let (name, mut body) = digest_note(target, tuple);
    body.extend_from_slice(&native::bytes(source.as_os_str()));
    body.push(0);
    body.extend_from_slice(&size.to_le_bytes());
    body.extend_from_slice(&modified.to_le_bytes());
    body.extend_from_slice(&mode.to_le_bytes());
    body.extend_from_slice(boot.as_bytes());
    Some((name, body))
}
