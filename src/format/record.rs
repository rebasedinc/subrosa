//! A store frame starts with `sr-store`, a one-byte [`Kind`], and a one-byte version.
//! The body follows the header. Its BLAKE3 digest fills the last 32 bytes.
//! The owner of each body sets its version.

use std::ops::Deref;

use crate::digest::B3;

/// The permanent kind bytes of the store. Keep each assigned value when a record format changes or retires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// The result of an action.
    Result = 1,
    /// The observed path sets of an invocation.
    Invocation = 2,
    /// The snapshot in an incremental slot lock.
    SlotLock = 3,
    /// A parsed registry index file.
    Index = 4,
    /// Reserved for the empty lock check marker. Only its directory uses the version.
    Checked = 5,
    /// The receipt of a source tree.
    Receipt = 6,
    /// An installed toolchain component.
    Component = 7,
    /// The result of a format check.
    Format = 8,
    /// The state of the store after a sweep.
    Sweep = 9,
    /// The component IDs of a toolchain view.
    View = 10,
    /// The receipt of a package archive.
    PackageReceipt = 11,
    /// The recovery journal of an edit revision.
    EditJournal = 12,
    /// The disk usage of the store since its last sweep.
    Growth = 13,
    /// The file metadata and digests of a sealed incremental slot.
    SlotStat = 14,
}

/// The bytes that start each record.
pub const MAGIC: &[u8; 8] = b"sr-store";

/// The bytes of a record before its body: the magic, the kind, and the version.
const HEAD: usize = MAGIC.len() + 2;

/// The bytes of a record after its body: the digest of the body.
const TAIL: usize = 32;

/// The header bytes that precede the body of this format.
pub(crate) fn header((kind, version): (Kind, u8)) -> [u8; HEAD] {
    let mut bytes = [0; HEAD];
    bytes[..MAGIC.len()].copy_from_slice(MAGIC);
    bytes[MAGIC.len()..].copy_from_slice(&[kind as u8, version]);
    bytes
}

/// The header of a new record. Its writer appends the body, and [`seal`] appends the digest.
#[must_use]
pub fn start(format: (Kind, u8)) -> Vec<u8> {
    header(format).to_vec()
}

/// `record`, which [`start`] began and its writer filled with the body, with the digest of the body after it.
///
/// # Panics
///
/// If [`start`] did not begin `record`.
#[must_use]
pub fn seal(mut record: Vec<u8>) -> Vec<u8> {
    assert!(
        record.len() >= HEAD && record.starts_with(MAGIC),
        "a record that `start` began"
    );
    let digest = B3::of(&record[HEAD..]);
    record.extend_from_slice(digest.as_bytes());
    record
}

/// The body of a record with this kind and version, when its digest matches.
#[must_use]
pub fn open(record: &[u8], format: (Kind, u8)) -> Option<&[u8]> {
    let rest = record.strip_prefix(&header(format))?;
    let (body, digest) = rest.split_at_checked(rest.len().checked_sub(TAIL)?)?;
    (B3::of(body).as_bytes() == digest).then_some(body)
}

/// The body of a record that validated, in the bytes of the record, which it keeps.
#[derive(Debug)]
pub struct Body(Vec<u8>);

/// The body of a record with this kind and version, when its digest matches. The body keeps the original allocation.
#[must_use]
pub fn read(bytes: Vec<u8>, format: (Kind, u8)) -> Option<Body> {
    open(&bytes, format)?;
    Some(Body(bytes))
}

impl Body {
    /// The on-disk length of a record with this many body bytes.
    pub(crate) const fn stored_len(body: usize) -> usize {
        HEAD + body + TAIL
    }
}

impl Deref for Body {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // `read` checked that the record holds its head and its digest.
        &self.0[HEAD..self.0.len() - TAIL]
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, start};

    /// Existing store files identify each framed record by byte 8. Renumbering a kind loses those files even if
    /// the new reader and writer agree.
    #[test]
    fn existing_record_kinds_keep_their_bytes() {
        let kinds = [
            Kind::Result,
            Kind::Invocation,
            Kind::SlotLock,
            Kind::Index,
            Kind::Receipt,
            Kind::Component,
            Kind::Format,
            Kind::Sweep,
            Kind::View,
            Kind::PackageReceipt,
            Kind::EditJournal,
            Kind::Growth,
            Kind::SlotStat,
        ];
        assert_eq!(
            kinds.map(|kind| start((kind, 1))[8]),
            [1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14]
        );
    }
}
