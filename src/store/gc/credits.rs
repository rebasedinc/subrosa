//! Disk charges for incremental state. A scan measures the private and sealed trees it actually visits.

use super::{Growth, Store};
use crate::{digest::B3, format::native, sys::fs::At};
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

/// The bytes of one tree already included in the physical count or reserved since that count.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::store) struct Charge {
    pub(in crate::store) generation: u64,
    pub(in crate::store) physical: u64,
    pub(in crate::store) written: u64,
}

impl Charge {
    pub(in crate::store) fn sealed(seal: crate::format::slot::Snapshot<'_>) -> Self {
        Self {
            generation: seal.generation,
            physical: seal.physical,
            written: seal.written,
        }
    }

    pub(in crate::store) fn bytes(self) -> u64 {
        self.physical.saturating_add(self.written)
    }
}

/// A tree owns a physical allocation only when the tree contains all names of that allocation.
#[derive(Default)]
pub(super) struct Allocation {
    pub(super) bytes: u64,
    links: crate::model::hash::FastMap<crate::sys::fs::FileId, u64>,
}

impl Allocation {
    pub(super) fn add(&mut self, bytes: u64, identity: Option<crate::sys::fs::FileId>, names: u64) {
        if names == 0 {
            return;
        }
        if names > 1 {
            let Some(id) = identity else { return };
            let count = self.links.entry(id).or_default();
            *count += 1;
            if *count != names {
                return;
            }
        }
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

/// The sorted scan index stores one fixed frame per tree. Each frame binds a path digest and two little-endian u64s.
/// Independent checksums let one lookup read at most 32 frames. A missing credit grants no refund.
const FRAME: usize = 32 + 8 + 8 + 32;
pub(super) const INDEX: &str = "slot-credits-v1";

pub(super) fn key(path: &Path) -> B3 {
    B3::of(&native::bytes(path.as_os_str()))
}

impl Store {
    /// Replaces the index with a fresh file and measures its native allocation.
    pub(super) fn index_credits(&self, generation: u64, credits: &mut [(B3, u64)]) -> io::Result<u64> {
        if u32::try_from(credits.len()).is_err() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        credits.sort_unstable_by_key(|&(key, _)| key);
        let mut bytes = Vec::new();
        for &(key, physical) in credits.iter() {
            let start = bytes.len();
            bytes.extend(key.as_bytes());
            bytes.extend(generation.to_le_bytes());
            bytes.extend(physical.to_le_bytes());
            let checksum = B3::of(&bytes[start..]);
            bytes.extend(checksum.as_bytes());
        }
        let path = self.gc(INDEX);
        crate::sys::fs::replace(&path, &bytes)
            .map_err(|(error, _)| error)
            .at(&path)?;
        let file = fs::File::open(&path).at(&path)?;
        crate::sys::fs::allocated(&file, &file.metadata().at(&path)?).at(&path)
    }

    fn measured(&self, generation: u64, tree: &Path) -> io::Result<u64> {
        let relative = tree.strip_prefix(&self.root).map_err(|_| io::ErrorKind::InvalidInput)?;
        let key = key(relative);
        let mut file = match fs::File::open(self.gc(INDEX)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            opened => opened?,
        };
        let len = file.metadata()?.len();
        let width = FRAME as u64;
        if !len.is_multiple_of(width) || len / width > u64::from(u32::MAX) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let (mut lo, mut hi) = (0, len / width);
        while lo < hi {
            let mid = lo.midpoint(hi);
            file.seek(SeekFrom::Start(mid * width))?;
            let mut frame = [0; FRAME];
            file.read_exact(&mut frame)?;
            let (row, checksum) = frame.split_at(48);
            if B3::of(row).as_bytes() != checksum {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let (path, fields) = row.split_at(32);
            if fields[..8] != generation.to_le_bytes() {
                return Ok(0);
            }
            match path.cmp(key.as_bytes()) {
                std::cmp::Ordering::Equal => {
                    return Ok(u64::from_le_bytes(frame[40..48].try_into().expect("eight bytes")));
                }
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Ok(0)
    }

    pub(in crate::store) fn charge(&self, tree: &Path, old: Charge, growth: Growth) -> io::Result<Charge> {
        if old.generation == growth.generation {
            return Ok(old);
        }
        let physical = self.measured(growth.generation, tree)?;
        Ok(Charge {
            generation: growth.generation,
            physical,
            written: 0,
        })
    }
}
