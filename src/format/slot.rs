//! The private incremental slot record. Its body holds a producer-bound digest, a little-endian byte counts,
//! and the operation ID. An empty lock has no snapshot. The stat record beside a slot holds what its seal knew of each
//! file ([`Stats`]).

use super::record::{self, Kind};
use crate::{digest::B3, sys::fs::Tuple};

/// The store kind and format version of a slot lock.
pub const KIND: (Kind, u8) = (Kind::SlotLock, 2);
/// The frame uses ten header bytes and a 32-byte checksum. An operation ID uses at most 64 ASCII bytes.
pub const MAX: usize = 10 + 32 + 4 * 8 + 64 + 32;

/// The store kind and format version of the stat record of a slot.
pub const STAT: (Kind, u8) = (Kind::SlotStat, 1);
/// The most entries of the directories of a slot, and so the most files of a stat record.
pub const ENTRIES: usize = 65_536;
/// The bytes of one file of a stat record.
const FILE: usize = 5 * 8 + 4 + 32;
/// The largest stat record: the ten header bytes, the tree digest, the seal time, each file, and the checksum.
pub const STAT_MAX: usize = 10 + 32 + 8 + ENTRIES * FILE + 32;

/// A settled file of a slot: its stat tuple, and the digest of its bytes. Its change time is before the time that
/// the volume gave a later change, so each change after that one moves the tuple.
pub type Settled = (Tuple, B3);

/// The stat record of a sealed slot: the stat tuple and the digest of each file, as the seal took them. The next take
/// reads no byte of a file whose tuple is still the same. The body holds the tree digest (32 B), the seal time (i64),
/// then each file: its device, its file number, and its length (u64 each), its modification and change times (i64
/// each, ns since the Unix epoch), its mode (u32), and its digest (32 B). Each number is little-endian. A file has no
/// path: its device and file number name it, and its name is in the tree digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stats {
    /// The digest of the tree that the seal named ([`Snapshot::digest`]).
    pub tree: B3,
    /// The change time that the volume gave a change of the seal, before the seal took the first tuple.
    pub sealed: i64,
    /// Each file whose change time is before `sealed`.
    pub files: Vec<Settled>,
}

impl Stats {
    /// Reads one record. A record of another version, a damaged one, and one with a file that changed at or after its
    /// seal time give none.
    #[must_use]
    pub fn read(record: &[u8]) -> Option<Self> {
        if record.len() > STAT_MAX {
            return None;
        }
        let body = record::open(record, STAT)?;
        let (tree, body) = body.split_first_chunk::<32>()?;
        let (sealed, body) = body.split_first_chunk::<8>()?;
        let sealed = i64::from_le_bytes(*sealed);
        let (files, []) = body.as_chunks::<FILE>() else {
            return None;
        };
        let file = |file: &[u8; FILE]| {
            let (device, file) = file.split_first_chunk::<8>()?;
            let (number, file) = file.split_first_chunk::<8>()?;
            let (size, file) = file.split_first_chunk::<8>()?;
            let (modified, file) = file.split_first_chunk::<8>()?;
            let (changed, file) = file.split_first_chunk::<8>()?;
            let (mode, digest) = file.split_first_chunk::<4>()?;
            let tuple = (
                u64::from_le_bytes(*device),
                u64::from_le_bytes(*number),
                u64::from_le_bytes(*size),
                i64::from_le_bytes(*modified),
                i64::from_le_bytes(*changed),
                u32::from_le_bytes(*mode),
            );
            (tuple.4 < sealed).then_some((tuple, B3::from_bytes(digest.try_into().ok()?)))
        };
        Some(Self {
            tree: B3::from_bytes(*tree),
            sealed,
            files: files.iter().map(file).collect::<Option<_>>()?,
        })
    }

    /// The bytes of the record. A record with more files than [`ENTRIES`], or with a file that changed at or after
    /// its seal time, gives none.
    #[must_use]
    pub fn write(&self) -> Option<Vec<u8>> {
        if self.files.len() > ENTRIES || self.files.iter().any(|(tuple, _)| tuple.4 >= self.sealed) {
            return None;
        }
        let mut record = record::start(STAT);
        record.reserve(32 + 8 + self.files.len() * FILE + 32);
        record.extend_from_slice(self.tree.as_bytes());
        record.extend_from_slice(&self.sealed.to_le_bytes());
        for ((device, number, size, modified, changed, mode), digest) in &self.files {
            for field in [device, number, size] {
                record.extend_from_slice(&field.to_le_bytes());
            }
            for field in [modified, changed] {
                record.extend_from_slice(&field.to_le_bytes());
            }
            record.extend_from_slice(&mode.to_le_bytes());
            record.extend_from_slice(digest.as_bytes());
        }
        Some(record::seal(record))
    }
}

/// The compiler state that one completed operation published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot<'a> {
    /// The digest of the producer identity and the named files.
    pub digest: B3,
    /// The sum of the logical lengths of the files.
    pub bytes: u64,
    /// The collection that measured this tree.
    pub generation: u64,
    /// The physical bytes of this tree still charged to that collection.
    pub physical: u64,
    /// The bytes reserved after that collection.
    pub written: u64,
    /// The ID of the operation that completed the compile.
    pub operation: &'a str,
}

impl<'a> Snapshot<'a> {
    /// Reads a complete slot frame.
    #[must_use]
    pub fn read(frame: &'a [u8]) -> Option<Self> {
        if frame.len() > MAX {
            return None;
        }
        let body = record::open(frame, KIND)?;
        let (digest, body) = body.split_first_chunk::<32>()?;
        let (size, body) = body.split_first_chunk::<8>()?;
        let (generation, body) = body.split_first_chunk::<8>()?;
        let (physical, body) = body.split_first_chunk::<8>()?;
        let (written, id) = body.split_first_chunk::<8>()?;
        let [bytes, generation, physical, written] =
            [size, generation, physical, written].map(|n| u64::from_le_bytes(*n));
        let operation = std::str::from_utf8(id).ok()?;
        (valid(operation)
            && generation != u64::MAX
            && physical.checked_add(written).is_some()
            && (generation != 0 || physical == 0))
            .then(|| Self {
                digest: B3::from_bytes(*digest),
                bytes,
                generation,
                physical,
                written,
                operation,
            })
    }

    /// Writes one frame into caller storage. An invalid operation ID gives no frame.
    pub fn write<'b>(&self, frame: &'b mut [u8; MAX]) -> Option<&'b [u8]> {
        let generation = self.generation;
        if !valid(self.operation)
            || generation == u64::MAX
            || self.physical.checked_add(self.written).is_none()
            || generation == 0 && self.physical != 0
        {
            return None;
        }
        let end = 74 + self.operation.len();
        frame[..10].copy_from_slice(&record::header(KIND));
        frame[10..42].copy_from_slice(self.digest.as_bytes());
        frame[42..50].copy_from_slice(&self.bytes.to_le_bytes());
        frame[50..58].copy_from_slice(&generation.to_le_bytes());
        frame[58..66].copy_from_slice(&self.physical.to_le_bytes());
        frame[66..74].copy_from_slice(&self.written.to_le_bytes());
        frame[74..end].copy_from_slice(self.operation.as_bytes());
        let checksum = B3::of(&frame[10..end]);
        frame[end..end + 32].copy_from_slice(checksum.as_bytes());
        Some(&frame[..end + 32])
    }
}

/// The boot, epoch nanoseconds, process ID, and sequence from `sys::fs::operation_id`.
fn valid(id: &str) -> bool {
    let mut parts = id.split('-');
    let hex = |part: &str, max| !part.is_empty() && part.len() <= max && part.bytes().all(|b| b.is_ascii_hexdigit());
    parts.next().is_some_and(|s| s == "0" || s.len() == 16 && hex(s, 16))
        && [16, 8, 16]
            .into_iter()
            .all(|max| parts.next().is_some_and(|s| hex(s, max)))
        && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frame binds exactly one complete body to its owner. A torn frame, a frame of the first version, or an
    /// invalid ID grants no state.
    /// The test spells the header and little-endian fields by hand. A frame with swapped fields or a torn body
    /// grants no state.
    #[test]
    fn a_slot_frame_binds_its_size_digest_and_operation() {
        let sample = Snapshot {
            digest: B3::from_bytes([0xff; 32]),
            bytes: 0x0102_0304_0506_0708,
            generation: 7,
            physical: 4096,
            written: 3,
            operation: "0-a-b-c",
        };
        let mut body = vec![0xff; 32];
        body.extend([8, 7, 6, 5, 4, 3, 2, 1]);
        let old = [&body[..], b"0-a-b-c"].concat();
        let old_frame = [&b"sr-store\x03\x01"[..], &old, B3::of(&old).as_bytes()].concat();
        assert_eq!(Snapshot::read(&old_frame), None);
        body.extend([7, 0, 0, 0, 0, 0, 0, 0]);
        body.extend([0, 16, 0, 0, 0, 0, 0, 0]);
        body.extend([3, 0, 0, 0, 0, 0, 0, 0]);
        body.extend_from_slice(b"0-a-b-c");
        let frame = |body: &[u8]| [&b"sr-store\x03\x02"[..], body, B3::of(body).as_bytes()].concat();
        let expected = frame(&body);
        assert_eq!(Snapshot::read(&expected), Some(sample));
        assert_eq!(sample.write(&mut [0; MAX]), Some(expected.as_slice()));
        for len in 0..expected.len() {
            assert_eq!(Snapshot::read(&expected[..len]), None);
        }
        assert_eq!(
            Snapshot::read(&frame(b"0123456789abcdef-123456789abcdef0-12345678-123456789abcdef0")),
            None
        );
        body[64..].copy_from_slice(b"0-.-b-c");
        assert_eq!(Snapshot::read(&frame(&body)), None);
    }

    /// Contract: a stat record holds the tree of its seal, its seal time, and each file whose last change came before
    /// that time, in one encoding. A take trusts each file of a record that reads, so a record of another version, a
    /// cut or changed record, and a record with a file that changed at its seal time give none. Catches a changed
    /// field order or width, and a reader that keeps a file whose later change the stat cannot show. Oracle: the
    /// layout by hand, in the frame of the store: the tree digest, the seal time, then for each file three unsigned and
    /// two signed 64-bit numbers, the 32-bit mode, and the digest, each little-endian.
    #[test]
    fn a_stat_record_holds_only_files_that_changed_before_its_seal() {
        let sample = Stats {
            tree: B3::from_bytes([0x11; 32]),
            sealed: 0x0102_0304_0506_0708,
            files: vec![
                ((1, 2, 3, -4, 5, 0o100_644), B3::from_bytes([0x22; 32])),
                (
                    (1, 6, 0, 7, 0x0102_0304_0506_0707, 0o100_755),
                    B3::from_bytes([0x33; 32]),
                ),
            ],
        };
        let mut body = vec![0x11; 32];
        body.extend([8, 7, 6, 5, 4, 3, 2, 1]);
        body.extend([1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0]);
        body.extend([0xfc, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 5, 0, 0, 0, 0, 0, 0, 0]);
        body.extend([0xa4, 0x81, 0, 0]);
        body.extend([0x22; 32]);
        body.extend([1, 0, 0, 0, 0, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        body.extend([7, 0, 0, 0, 0, 0, 0, 0, 7, 7, 6, 5, 4, 3, 2, 1]);
        body.extend([0xed, 0x81, 0, 0]);
        body.extend([0x33; 32]);
        let frame =
            |version: u8, body: &[u8]| [&b"sr-store\x0e"[..], &[version], body, B3::of(body).as_bytes()].concat();
        let expected = frame(1, &body);
        assert_eq!(Stats::read(&expected), Some(sample.clone()));
        assert_eq!(sample.write(), Some(expected.clone()));
        for len in 0..expected.len() {
            assert_eq!(Stats::read(&expected[..len]), None, "prefix {len}");
        }
        assert_eq!(Stats::read(&frame(2, &body)), None);
        assert_eq!(Stats::read(&frame(1, &body[..body.len() - 1])), None);
        let mut changed = expected;
        changed[50] ^= 1;
        assert_eq!(Stats::read(&changed), None);
        // The second file changes at the seal time.
        body[40 + 76 + 32] = 8;
        assert_eq!(Stats::read(&frame(1, &body)), None);
        let racy = Stats {
            sealed: 0x0102_0304_0506_0707,
            ..sample
        };
        assert_eq!(racy.write(), None);
        let empty = Stats {
            files: Vec::new(),
            ..racy
        };
        assert_eq!(empty.write().map(|record| record.len()), Some(10 + 32 + 8 + 32));
    }
}
