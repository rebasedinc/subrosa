//! Notes: a payload under a key, beside the tuple of the file that it describes, checked at each read.

use super::{Metadata, RACY_NS, Tuple, metadata, nanos, write_whole};
use crate::{digest::B3, format::native};
use std::{
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

/// The area of the store that holds the digest notes, and the one that holds the probe notes. Each name carries the
/// format version of its notes.
pub(crate) const DIGEST_NOTES: &str = "digests-v1";
pub(crate) const PROBE_NOTES: &str = "probes-v1";
/// Notes of final copies. A lost or stale note costs another copy.
pub(crate) const MATERIALIZED_NOTES: &str = "materialized-v1";
/// Notes of the public types of libraries. A lost note costs another read of its library.
pub(crate) const TYPE_NOTES: &str = "types-v1";

/// The payload of the note in `notes` of the fetched file that `key` names, or `None` past `bound` bytes.
pub(crate) fn fetched(notes: &Path, key: &str, bound: usize) -> Option<Vec<u8>> {
    read_fetched(notes, key, bound).ok()
}

pub(crate) fn read_fetched(notes: &Path, key: &str, bound: usize) -> io::Result<Vec<u8>> {
    read_note(&fetched_at(notes, key), key.as_bytes(), bound)
}

/// The path of that note.
pub(crate) fn fetched_at(notes: &Path, key: &str) -> PathBuf {
    notes.join(B3::of(key.as_bytes()).hex().digits(32))
}

pub(crate) fn note_fetched(notes: &Path, key: &str, payload: &[u8]) {
    // Each ordinary note can be recomputed.
    drop(keep_fetched(notes, key, payload));
}

/// Write the two parts of a library record into the final note allocation.
#[cfg(feature = "editor")]
pub(crate) fn note_types(notes: &Path, key: &str, [line, types]: &[Vec<u8>; 2]) {
    let mut body = Vec::with_capacity(key.len() + line.len() + types.len() + 32);
    body.extend_from_slice(key.as_bytes());
    body.extend_from_slice(line);
    write_note(notes, B3::of(key.as_bytes()).hex().digits(32), body, types);
}

pub(crate) fn keep_fetched(notes: &Path, key: &str, payload: &[u8]) -> io::Result<crate::digest::Hex> {
    let name = B3::of(key.as_bytes()).hex();
    put_note(notes, name.digits(32), key.as_bytes().to_vec(), payload)?;
    Ok(name)
}

/// Take the digest from a note that matches the path and its stat tuple. On macOS the real path can share that note.
/// A read adds a note only when the stat stays `tuple` across the read and the last change is older than [`RACY_NS`].
pub(crate) fn noted(path: &Path, notes: &Path, tuple: Tuple) -> io::Result<B3> {
    match note_of(path, notes, tuple) {
        Some(digest) => Ok(digest),
        None => noting(path, notes, tuple),
    }
}

pub(crate) fn note_of(path: &Path, notes: &Path, tuple: Tuple) -> Option<B3> {
    let (name, body) = digest_note(path, tuple);
    let digest = note(&notes.join(name.digits(32)), &body, usize::MAX)?;
    <[u8; 32]>::try_from(digest).ok().map(B3::from_bytes)
}

pub(crate) fn noting(path: &Path, notes: &Path, tuple: Tuple) -> io::Result<B3> {
    // The Mac linker opens the same library through symlinks and several paths with `..`.
    // Share only the note. The trace keeps each path and a read still opens that path.
    #[cfg(target_os = "macos")]
    if tuple.1 != 0
        && let Ok(real) = super::real(path)
        && real != path
        && metadata(&real).is_ok_and(|stat| stat.tuple == tuple)
    {
        if let Some(digest) = note_of(&real, notes, tuple)
            && Metadata::of_file(&fs::File::open(path)?)?.tuple == tuple
        {
            return Ok(digest);
        }
        let (name, body) = digest_note(&real, tuple);
        return read_digest(path, notes, tuple, name, body);
    }
    let (name, body) = digest_note(path, tuple);
    read_digest(path, notes, tuple, name, body)
}

/// A toolchain file must verify again after a reboot. A crash can preserve its stamp while losing its bytes.
pub(crate) fn noted_this_boot(path: &Path, notes: &Path, tuple: Tuple) -> io::Result<B3> {
    let Some(boot) = super::boot() else {
        return super::digest(path);
    };
    let (name, mut body) = digest_note(path, tuple);
    body.extend_from_slice(boot.as_bytes());
    if let Some(digest) = note(&notes.join(name.digits(32)), &body, 32).and_then(|bytes| bytes.try_into().ok()) {
        return Ok(B3::from_bytes(digest));
    }
    read_digest(path, notes, tuple, name, body)
}

fn read_digest(path: &Path, notes: &Path, tuple: Tuple, name: crate::digest::Hex, body: Vec<u8>) -> io::Result<B3> {
    let taken = nanos(std::time::SystemTime::now());
    let mut file = fs::File::open(path)?;
    let before = Metadata::of_file(&file)?.tuple;
    let digest = B3::read(&mut file)?;
    let after = Metadata::of_file(&file)?.tuple;
    let (.., modified, changed, _) = tuple;
    if before == tuple && after == tuple && taken - modified.max(changed) >= RACY_NS {
        write_note(notes, name.digits(32), body, digest.as_bytes());
    }
    Ok(digest)
}

/// The name and the body of the digest note of `path`: the path, then the stat tuple.
pub(super) fn digest_note(path: &Path, tuple: Tuple) -> (crate::digest::Hex, Vec<u8>) {
    let mut body = native::bytes(path.as_os_str()).into_owned();
    let name = B3::of(&body).hex();
    push_tuple(&mut body, tuple);
    (name, body)
}

/// The output of the probe of `program` with `args`, whose stat gave `tuple`, from its note in `notes`.
pub(crate) fn probed(notes: &Path, program: &Path, args: &[OsString], tuple: Tuple) -> Option<String> {
    let (name, body) = probe_note(program, args, tuple);
    String::from_utf8(note(&notes.join(name.digits(32)), &body, usize::MAX)?).ok()
}

/// Notes the probe `output` of `program`, taken at `taken`, when the stat of `program` is still `tuple` and its last
/// change is older than [`RACY_NS`] at `taken`.
pub(crate) fn note_probe(notes: &Path, (program, args): (&Path, &[OsString]), tuple: Tuple, taken: i64, output: &str) {
    let (.., modified, changed, _) = tuple;
    let same = metadata(program).is_ok_and(|metadata| metadata.tuple == tuple);
    if same && taken - modified.max(changed) >= RACY_NS {
        let (name, body) = probe_note(program, args, tuple);
        write_note(notes, name.digits(32), body, output.as_bytes());
    }
}

/// The name and the body of the note of a probe: the program and each argument, each ended by NUL, then the stat
/// tuple. Its name comes from the program and its arguments, so a new stat of the program replaces the note.
fn probe_note(program: &Path, args: &[OsString], tuple: Tuple) -> (crate::digest::Hex, Vec<u8>) {
    let mut body = native::bytes(program.as_os_str()).into_owned();
    for arg in args {
        body.push(0);
        body.extend_from_slice(&native::bytes(arg));
    }
    body.push(0);
    let name = B3::of(&body).hex();
    push_tuple(&mut body, tuple);
    (name, body)
}

fn push_tuple(body: &mut Vec<u8>, (dev, ino, size, modified, changed, mode): Tuple) {
    for field in [dev, ino, size] {
        body.extend_from_slice(&field.to_le_bytes());
    }
    for field in [modified, changed] {
        body.extend_from_slice(&field.to_le_bytes());
    }
    body.extend_from_slice(&mode.to_le_bytes());
}

/// The payload of the note at `note` when the note starts with `body`, or `None` past `bound` bytes.
pub(super) fn note(note: &Path, body: &[u8], bound: usize) -> Option<Vec<u8>> {
    read_note(note, body, bound).ok()
}

fn read_note(note: &Path, body: &[u8], bound: usize) -> io::Result<Vec<u8>> {
    let mut bytes = verified(note, body, bound)?;
    bytes.drain(..body.len());
    Ok(bytes)
}

/// Keep the allocation of a checked type record. Advancing its iterator moves no payload bytes.
#[cfg(feature = "editor")]
pub(crate) fn type_payload(notes: &Path, key: &str) -> Option<std::vec::IntoIter<u8>> {
    let mut bytes = verified(&fetched_at(notes, key), key.as_bytes(), usize::MAX)
        .ok()?
        .into_iter();
    bytes.nth(key.len().checked_sub(1)?)?;
    Some(bytes)
}

fn verified(note: &Path, body: &[u8], bound: usize) -> io::Result<Vec<u8>> {
    let most = body.len().saturating_add(bound).saturating_add(32);
    let file = fs::File::open(note)?;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid store note");
    let size = usize::try_from(file.metadata()?.len())
        .ok()
        .filter(|&size| size <= most)
        .ok_or_else(invalid)?;
    let mut bytes = Vec::with_capacity(size);
    file.take((most as u64).saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() > most || !checked(&bytes).is_some_and(|data| data.starts_with(body)) {
        return Err(invalid());
    }
    bytes.truncate(bytes.len() - 32);
    Ok(bytes)
}

/// The bytes of a note before its check, when its last 32 bytes are the BLAKE3 of the rest.
pub(crate) fn checked(note: &[u8]) -> Option<&[u8]> {
    let (rest, check) = note.split_last_chunk::<32>()?;
    (check == B3::of(rest).as_bytes()).then_some(rest)
}

/// Writes the note `name` in `notes`: `body`, then `payload`, then the BLAKE3 of both. A note that cannot be written
/// costs only its work again in a later build.
pub(super) fn write_note(notes: &Path, name: &str, body: Vec<u8>, payload: &[u8]) {
    // A missing cache note costs another read.
    drop(put_note(notes, name, body, payload));
}

fn put_note(notes: &Path, name: &str, mut body: Vec<u8>, payload: &[u8]) -> io::Result<()> {
    body.reserve_exact(payload.len().saturating_add(32));
    body.extend_from_slice(payload);
    let check = B3::of(&body);
    body.extend_from_slice(check.as_bytes());
    fs::create_dir_all(notes)?;
    write_whole(notes, name, &body)
}
