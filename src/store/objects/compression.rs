//! Darwin reads LZBITMAP blocks through the ordinary file descriptor.
//! The caller verifies that view before it replaces the compiler's file.

use std::{
    ffi::CStr,
    fs::File,
    io::Read as _,
    os::{
        fd::AsRawFd as _,
        unix::fs::{FileExt as _, OpenOptionsExt as _, PermissionsExt as _},
    },
    path::Path,
};

use crate::{
    digest::{self, B3, B3Stream},
    sys::rt::{Budget, Charge},
};

const LZBITMAP: u32 = 0x702;
pub(super) const BLOCK: usize = 64 * 1024;
const FORK: &CStr = c"com.apple.ResourceFork";
const HEADER: &CStr = c"com.apple.decmpfs";

#[link(name = "compression")]
#[expect(unsafe_code, reason = "Darwin supplies the LZBITMAP encoder")]
unsafe extern "C" {
    safe fn compression_encode_scratch_buffer_size(algorithm: u32) -> usize;
    fn compression_encode_buffer(
        dst: *mut u8,
        capacity: usize,
        src: *const u8,
        length: usize,
        scratch: *mut u8,
        algorithm: u32,
    ) -> usize;
}

/// A short read or a missing attribute makes the old encoding unusable.
#[expect(unsafe_code, reason = "Darwin hides the compression attributes from ordinary reads")]
fn get(file: &File, name: &CStr, bytes: &mut [u8], at: u32) -> bool {
    // SAFETY: the file and name stay live. Darwin receives the exact writable extent of the slice.
    let n = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            at,
            libc::XATTR_SHOWCOMPRESSION,
        )
    };
    usize::try_from(n) == Ok(bytes.len())
}

/// Apply the part of each sorted archive change that falls in this block. A link record can span blocks.
fn overlay(changes: &[(usize, Vec<u8>)], at: usize, block: &mut [u8]) {
    let end = at + block.len();
    let first = changes.partition_point(|(start, bytes)| *start + bytes.len() <= at);
    for (start, bytes) in &changes[first..] {
        if *start >= end {
            break;
        }
        let from = at.max(*start);
        let to = end.min(*start + bytes.len());
        block[from - at..to - at].copy_from_slice(&bytes[from - start..to - start]);
    }
}

/// Compare the logical bytes through Darwin's ordinary file descriptor.
fn matches(file: &File, at: usize, bytes: &[u8], buffer: &mut [u8], changes: &[(usize, Vec<u8>)]) -> bool {
    let Some(part) = buffer.get_mut(..bytes.len()) else {
        return false;
    };
    if file.read_exact_at(part, at as u64).is_err() {
        return false;
    }
    overlay(changes, at, part);
    part == bytes
}

/// A digest can replace the later hash only after every byte and both file ends match.
pub(super) fn verify(
    input: &File,
    copy: &File,
    len: u64,
    buffer: &mut [u8],
    changes: &[(usize, Vec<u8>)],
) -> Option<B3> {
    let mut hash = B3Stream::default();
    let mut at = 0;
    digest::absorb(&mut copy.take(len + 1), |bytes| {
        if !matches(input, at, bytes, buffer, changes) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        hash.update(bytes);
        at += bytes.len();
        Ok(())
    })
    .ok()?;
    (at as u64 == len && input.read_at(&mut [0], len).ok()? == 0).then(|| hash.digest())
}

/// Darwin stores a small payload inline (type 13). Type 14 starts the resource fork with one little-endian
/// u32 offset per 64 KiB block and a final end offset. The 64 MiB input limit bounds the table at 4,100 bytes.
#[expect(
    unsafe_code,
    reason = "Darwin encodes bounded blocks and installs the attributes on a private file"
)]
pub(super) fn write(
    input: &mut File,
    path: &Path,
    len: u64,
    budget: &Budget,
    previous: Option<File>,
    changes: &[(usize, Vec<u8>)],
) -> Option<Vec<u8, Charge>> {
    let size = compression_encode_scratch_buffer_size(LZBITMAP);
    if size == 0 || size > 768 * 1024 {
        return None;
    }
    let mut scratch = budget.vec::<u8>(size).ok()?;
    // A first write can fill four blocks at a time. Leave room for the raw block, offsets and header within 1 MiB.
    let blocks = if previous.is_none() && size <= 640 * 1024 {
        len.div_ceil(BLOCK as u64).min(4) as usize
    } else {
        1
    };
    let capacity = (blocks + 1) * (BLOCK + 1);
    let mut buffers = budget.vec(capacity).ok()?;
    buffers.resize(capacity, 0u8);
    let (raw, encoded) = buffers.split_at_mut(BLOCK + 1);
    raw[0] = 0xff; // Darwin's marker for a block that did not shrink.
    let length = usize::try_from(len).ok()?;
    let mut left = length;
    let table = (left.div_ceil(BLOCK) + 1) * 4;
    let mut offsets = budget.vec(table).ok()?;
    let mut offset = u32::try_from(table).ok()?;
    offsets.resize(table, 0u8);

    // XNU's decmpfs header holds the magic, type and logical length in little-endian order.
    let mut header = [0u8; 3802]; // MAX_DECMPFS_XATTR_SIZE
    header[..4].copy_from_slice(b"fpmc");
    header[4..8].copy_from_slice(&14u32.to_le_bytes());
    header[8..16].copy_from_slice(&len.to_le_bytes());
    // Consume each old offset before replacing it. A changed block can shift every later block.
    let previous = previous.filter(|file| {
        let mut old = [0u8; 16];
        get(file, HEADER, &mut old, 0)
            && old == header[..16]
            && get(file, FORK, &mut offsets, 0)
            && offsets.starts_with(&offset.to_le_bytes())
    });
    // A write to a compressed file makes Darwin expand it. Edit only the private clone's encoded fork.
    let cloned = previous
        .as_ref()
        .is_some_and(|old| super::clone_file(old, path).is_some());
    let file = if cloned {
        let (file, _) = super::plain(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600)).ok()?;
        // SAFETY: the open file is the new private clone. The completed fork gets its flag back below.
        (unsafe { libc::fchflags(file.as_raw_fd(), 0) } == 0).then_some(())?;
        file
    } else {
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .ok()?
    };
    let fd = file.as_raw_fd();
    let set = |name: &CStr, bytes: &[u8], at| {
        // SAFETY: the descriptor remains open. Darwin borrows the name and the given byte range.
        let result = unsafe { libc::fsetxattr(fd, name.as_ptr(), bytes.as_ptr().cast(), bytes.len(), at, 0) };
        (result == 0).then_some(())
    };
    // Consecutive matches stay contiguous in both forks, even when their offsets differ.
    let copy = |end: u32, to: u32, size: u32, buffer: &mut [u8]| {
        if cloned && end == to {
            return Some(());
        }
        let data = buffer.get_mut(..size as usize)?;
        get(previous.as_ref()?, FORK, data, end.checked_sub(size)?).then_some(())?;
        set(FORK, data, to.checked_sub(size)?)
    };
    let mut pending = 0;
    let mut start = offset;
    offsets[..4].copy_from_slice(&offset.to_le_bytes());
    let mut used = 16;
    let mut queued = 0;
    for entry in offsets[4..].as_chunks_mut::<4>().0 {
        let count = left.min(BLOCK);
        let bytes = &mut raw[1..=count];
        input.read_exact(bytes).ok()?;
        overlay(changes, length - left, bytes);
        let end = u32::from_le_bytes(*entry);
        // A literal block has one extra marker byte.
        let size = end.saturating_sub(start);
        let reuse = (1..=count + 1).contains(&(size as usize))
            && previous
                .as_ref()
                .is_some_and(|file| matches(file, length - left, bytes, encoded, &[]));
        if pending != 0 && (!reuse || (pending + size) as usize > encoded.len()) {
            copy(start, offset, pending, encoded)?;
            pending = 0;
        }
        start = end;
        left -= count;
        if reuse {
            pending += size;
            offset = offset.checked_add(size)?;
            *entry = offset.to_le_bytes();
            continue;
        }
        let next = encoded.get_mut(queued..=queued + count)?;
        // SAFETY: the buffers do not overlap. The encoder has its requested scratch capacity for every call.
        let n = unsafe {
            compression_encode_buffer(
                next.as_mut_ptr(),
                count,
                bytes.as_ptr(),
                count,
                scratch.as_mut_ptr(),
                LZBITMAP,
            )
        };
        let block = if n == 0 {
            next.copy_from_slice(&raw[..=count]);
            next
        } else {
            next.get_mut(..n)?
        };
        if len <= BLOCK as u64 && used + block.len() <= header.len() {
            header[4..8].copy_from_slice(&13u32.to_le_bytes());
            used += block.len();
            header[16..used].copy_from_slice(block);
            break;
        }
        queued += block.len();
        offset = offset.checked_add(u32::try_from(block.len()).ok()?)?;
        *entry = offset.to_le_bytes();
        // A predecessor uses the same buffer for comparisons and contiguous copies.
        if previous.is_some() || left == 0 || encoded.len() - queued <= left.min(BLOCK) {
            set(
                FORK,
                &encoded[..queued],
                offset.checked_sub(u32::try_from(queued).ok()?)?,
            )?;
            queued = 0;
        }
    }
    if pending != 0 {
        copy(start, offset, pending, encoded)?;
    }
    if used == 16 {
        set(FORK, &offsets, 0)?;
    }
    if cloned {
        if offset < start {
            // A shorter encoding must not leave the old tail in the resource fork.
            File::options()
                .write(true)
                .open(path.join("..namedfork/rsrc"))
                .ok()?
                .set_len(u64::from(offset))
                .ok()?;
        }
    } else {
        set(HEADER, &header[..used], 0)?;
    }
    // SAFETY: this descriptor owns the new file. Only the completed payload gets the compressed flag.
    (unsafe { libc::fchflags(fd, libc::UF_COMPRESSED) } == 0).then_some(buffers)
}
