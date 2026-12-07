//! The zip archive of the Windows release (APPNOTE.TXT 6.3.10). Windows opens a zip with no other tool.
//!
//! [`write`](fn@write) deflates the files of one directory with no metadata of the host: one time, no attributes, no
//! extra fields, and no comments. The same files always give the same archive. Each size and offset fits 32 bits, so
//! the archive has no ZIP64 record.
//!
//! [`file`](fn@file) takes a whole archive and gives the bytes of one file. It reads the part of the format that
//! [`write`](fn@write) writes and that common writers agree on: one disk, a central directory just before the end
//! record, no comment of the archive, no ZIP64 record, no encryption, and deflated files. A deflate stream with the
//! CRC-32 and the size of its file is the body and the trailer of a gzip member (RFC 1952). So [`gzip`] inflates and
//! checks each file.

use std::ops::ControlFlow;

use super::gzip;

/// Why an archive does not read, or why [`write`](fn@write) refuses a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// The rule that the archive or the file breaks.
    pub rule: &'static str,
}

const fn error(rule: &'static str) -> Error {
    Error { rule }
}

/// The signature and the size of the fixed part of a local header, of a central header, and of the end record.
const LOCAL: (u32, usize) = (0x0403_4b50, 30);
const CENTRAL: (u32, usize) = (0x0201_4b50, 46);
const END: (u32, usize) = (0x0605_4b50, 22);

/// The version that deflate needs: 2.0 (APPNOTE 4.4.3). As the version that made a file, it also names MS-DOS.
const VERSION: u16 = 20;

/// The method deflate (APPNOTE 4.4.5).
const DEFLATE: u16 = 8;

/// The MS-DOS date 1980-01-01, the earliest that a zip holds. The time is 00:00.
const DATE: u16 = 1 << 5 | 1;

/// The flags of encryption (bit 0) and of strong encryption (bit 6).
const ENCRYPTED: u16 = 0x41;

/// The header of a gzip member with no name and no time.
const MEMBER: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];

/// The archive of the files of the directory `root`, such as `subrosa-x86_64-pc-windows-msvc`, in their order. Each
/// file is a path relative to `root` and its bytes.
///
/// # Errors
///
/// A path takes 64 KiB or more, a size or an offset takes 4 GiB or more, or the archive holds 65,535 files or more.
pub fn write(root: &str, files: &[(&str, &[u8])]) -> Result<Vec<u8>, Error> {
    let (mut archive, mut central) = (Vec::new(), Vec::new());
    for &(path, bytes) in files {
        let name = format!("{root}/{path}");
        let member = gzip::compress(bytes);
        // The deflate stream is between the header and the trailer of 8 bytes: the CRC-32, then the size.
        let (stream, trailer) = member[MEMBER.len()..].split_at(member.len() - MEMBER.len() - 8);
        let mut fields = Vec::with_capacity(26);
        for half in [VERSION, 0, DEFLATE, 0, DATE] {
            fields.extend_from_slice(&half.to_le_bytes());
        }
        fields.extend_from_slice(&trailer[..4]);
        fields.extend_from_slice(&word(stream.len())?);
        fields.extend_from_slice(&word(bytes.len())?);
        let length = u16::try_from(name.len()).map_err(|_| error("a path takes 64 KiB or more"))?;
        fields.extend_from_slice(&length.to_le_bytes());
        // The length of the extra field.
        fields.extend_from_slice(&[0; 2]);
        let offset = word(archive.len())?;
        for part in [&LOCAL.0.to_le_bytes()[..], &fields[..], name.as_bytes(), stream] {
            archive.extend_from_slice(part);
        }
        // The comment length, the disk, and the internal and external attributes are 0.
        for part in [
            &CENTRAL.0.to_le_bytes()[..],
            &VERSION.to_le_bytes(),
            &fields[..],
            &[0; 10],
            &offset,
            name.as_bytes(),
        ] {
            central.extend_from_slice(part);
        }
    }
    // A count of 0xffff, like a size or an offset of 0xffffffff, means that a ZIP64 record holds the value.
    let count = u16::try_from(files.len())
        .ok()
        .filter(|&count| count != u16::MAX)
        .ok_or(error("the archive holds 65,535 files or more"))?;
    let (size, start) = (word(central.len())?, word(archive.len())?);
    archive.extend_from_slice(&central);
    // The two disks are 0, and the comment is empty.
    for part in [
        &END.0.to_le_bytes()[..],
        &[0; 4],
        &count.to_le_bytes(),
        &count.to_le_bytes(),
        &size,
        &start,
        &[0; 2],
    ] {
        archive.extend_from_slice(part);
    }
    Ok(archive)
}

/// `value` as a field of 32 bits, short of the value that means ZIP64.
fn word(value: usize) -> Result<[u8; 4], Error> {
    u32::try_from(value)
        .ok()
        .filter(|&value| value != u32::MAX)
        .map(u32::to_le_bytes)
        .ok_or(error("a size or an offset takes 4 GiB or more"))
}

/// The little-endian fields of a record that holds at least its fixed part.
#[derive(Clone, Copy)]
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    /// The record at `at` of `bytes`, if `bytes` holds its fixed part of `size` bytes before `end`.
    fn at(bytes: &'a [u8], at: usize, end: usize, size: usize) -> Result<Self, Error> {
        bytes
            .get(at..end)
            .filter(|record| record.len() >= size)
            .map(Self)
            .ok_or(error("a record ends past its bound"))
    }

    fn u16(self, at: usize) -> u16 {
        u16::from_le_bytes([self.0[at], self.0[at + 1]])
    }

    fn u32(self, at: usize) -> u32 {
        u32::from_le_bytes([self.0[at], self.0[at + 1], self.0[at + 2], self.0[at + 3]])
    }

    fn usize(self, at: usize) -> usize {
        usize::try_from(self.u32(at)).unwrap_or(usize::MAX)
    }
}

/// The bytes of the file `path` of the archive `bytes`, which holds at most `bound` bytes.
///
/// # Errors
///
/// The [`Error`] of the rule that the archive breaks. The archive holds no file `path`, or holds it twice.
pub fn file(bytes: &[u8], path: &str, bound: u64) -> Result<Vec<u8>, Error> {
    let end = bytes
        .len()
        .checked_sub(END.1)
        .ok_or(error("the archive has no end record"))?;
    let record = Fields(&bytes[end..]);
    if record.u32(0) != END.0 || record.u16(20) != 0 {
        return Err(error("the archive does not end with an end record that has no comment"));
    }
    if record.u16(4) != 0 || record.u16(6) != 0 || record.u16(8) != record.u16(10) {
        return Err(error("the archive spans more than one disk"));
    }
    let start = record.usize(16);
    if start.checked_add(record.usize(12)) != Some(end) {
        return Err(error("the central directory does not end at the end record"));
    }
    let (mut at, mut found) = (start, None);
    for _ in 0..record.u16(10) {
        let header = Fields::at(bytes, at, end, CENTRAL.1)?;
        if header.u32(0) != CENTRAL.0 {
            return Err(error("a central header has no signature"));
        }
        let name = usize::from(header.u16(28));
        at += CENTRAL.1 + name + usize::from(header.u16(30)) + usize::from(header.u16(32));
        if header.0.get(CENTRAL.1..CENTRAL.1 + name) == Some(path.as_bytes()) {
            if found.is_some() {
                return Err(error("the archive holds the file twice"));
            }
            found = Some(header);
        }
    }
    if at != end {
        return Err(error("the central directory holds more or less than its headers"));
    }
    let header = found.ok_or(error("the archive holds no such file"))?;
    if header.u16(8) & ENCRYPTED != 0 {
        return Err(error("the file is encrypted"));
    }
    if header.u16(10) != DEFLATE {
        return Err(error("the file is not deflated"));
    }
    let size = header.u32(24);
    if u64::from(size) > bound {
        return Err(error("the file holds more bytes than its bound"));
    }
    let local = Fields::at(bytes, header.usize(42), start, LOCAL.1)?;
    let name = usize::from(local.u16(26));
    if local.u32(0) != LOCAL.0 || local.0.get(LOCAL.1..LOCAL.1 + name) != Some(path.as_bytes()) {
        return Err(error("the local header does not name the file"));
    }
    let stream = local
        .0
        .get(LOCAL.1 + name + usize::from(local.u16(28))..)
        .and_then(|rest| rest.get(..header.usize(20)))
        .ok_or(error("the file ends past the central directory"))?;
    let mut trailer = [0; 8];
    trailer[..4].copy_from_slice(&header.0[16..20]);
    trailer[4..].copy_from_slice(&size.to_le_bytes());
    let (mut reader, mut out, mut over) = (gzip::Reader::default(), Vec::new(), false);
    let read = {
        let mut sink = |part: &[u8]| {
            over = (out.len() + part.len()) as u64 > u64::from(size);
            if over {
                return ControlFlow::Break(());
            }
            out.extend_from_slice(part);
            ControlFlow::Continue(())
        };
        [&MEMBER[..], stream, &trailer]
            .into_iter()
            .try_for_each(|piece| reader.read(piece, &mut sink))
            .and_then(|()| reader.finish())
    };
    if over {
        return Err(error("the file inflates to more bytes than its size"));
    }
    read.map_err(|error| Error { rule: error.rule })?;
    Ok(out)
}

#[cfg(test)]
mod tests;
