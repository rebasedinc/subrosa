//! Stable object names in incremental Rust archives: from 1.88, rustc gives each object of an incremental compile a
//! random invocation suffix, in its member name, in the link metadata of the archive (from 1.97), and in a COFF debug
//! name. The archive is GNU, BSD, or COFF `ar`, and its link metadata is an ELF, Mach-O, or COFF object.

use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::ops::Range;

use super::coff::{number, object, word};
use crate::format::state::Decoder;

/// The seven-byte invocation suffix of a rustc incremental object basename.
#[must_use]
pub fn invocation_suffix(name: &[u8]) -> Option<Range<usize>> {
    let stem = name.strip_suffix(b".rcgu.o")?;
    let at = stem.len().checked_sub(7)?;
    (at > 0
        && stem[at - 1] == b'.'
        && stem[at..]
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit()))
    .then_some(at..stem.len())
}

/// Replaces the invocation suffix of each Rust object name of the archive `file` with `0000000`: in its member name, in
/// the link metadata, and in the debug records of an x86-64 COFF object. A Rust object is a member whose name has the
/// suffix, the rule of rustc before 1.97. An archive with a Rust object or link metadata of another format stays as
/// rustc wrote it. It writes only the bytes that change.
///
/// # Errors
///
/// The archive has invalid link records, or the host cannot read or write it. A failed write can leave a part of the
/// changes, so discard the archive on an error.
pub fn stabilize<F: Read + Write + Seek>(file: &mut F) -> io::Result<()> {
    for (at, bytes) in patches(file)? {
        file.seek(SeekFrom::Start(at as u64))?;
        file.write_all(&bytes)?;
    }
    Ok(())
}

/// One member of an archive but its indexes and its name table: its name, the offset of that name, its data, and the
/// first eight bytes of its data, which give its format.
struct Member {
    name: Vec<u8>,
    at: usize,
    body: Range<usize>,
    head: Vec<u8>,
}

/// The name table of an archive, the `//` member: the offset and the bytes of its data.
type Table = Option<(usize, Vec<u8>)>;

/// The offset and the new bytes of each change that gives the archive `file` stable names. The long names change in
/// one write of the name table, and the references of the link metadata in one write of its member.
fn patches<F: Read + Seek>(file: &mut F) -> io::Result<Vec<(usize, Vec<u8>)>> {
    let (members, mut table) = members(file)?;
    let (mut patches, mut long) = (Vec::new(), false);
    for member in &members {
        let Some(suffix) = invocation_suffix(&member.name) else {
            continue;
        };
        let at = member.at + suffix.start;
        let named = table.as_mut().and_then(|(start, names)| {
            let offset = at.checked_sub(*start)?;
            names.get_mut(offset..offset + 7)
        });
        match named {
            Some(name) => {
                name.fill(b'0');
                long = true;
            }
            None => patches.push((at, b"0000000".to_vec())),
        }
        match member.head.as_slice() {
            // An x86-64 COFF object, normal or big, holds its name in its debug records.
            [0x64, 0x86, ..] | [0, 0, 0xff, 0xff, _, _, 0x64, 0x86, ..] => {
                let mut data = read(file, member.body.clone())?;
                for range in object(&mut data).ok_or_else(invalid)? {
                    patches.push((member.body.start + range.start, data[range].to_vec()));
                }
            }
            // ELF, Mach-O, and the LLVM bitcode of linker-plugin LTO hold no name while their debug information stays
            // in the object.
            [0x7f, b'E', b'L', b'F', ..]
            | [0xcf, 0xfa, 0xed, 0xfe, ..]
            | [b'B', b'C', 0xc0, 0xde, ..]
            | [0xde, 0xc0, 0x17, 0x0b, ..] => {}
            _ => return Ok(Vec::new()),
        }
    }
    patches.extend(table.filter(|_| long));
    // rustc writes link metadata from 1.97. Each reference in it names one member, which takes the same name.
    let Some(link) = members.iter().find(|member| member.name == b"lib.rmeta-link") else {
        return Ok(patches);
    };
    let mut data = read(file, link.body.clone())?;
    let Some(section) = section(&data).ok_or_else(invalid)? else {
        return Ok(Vec::new());
    };
    let mut changed = false;
    for reference in references(&data, section).ok_or_else(invalid)? {
        let name = &data[reference.clone()];
        let Some(suffix) = invocation_suffix(name) else {
            continue;
        };
        if members.iter().filter(|member| member.name == name).count() != 1 {
            return Err(invalid());
        }
        data[reference.start + suffix.start..reference.start + suffix.end].fill(b'0');
        changed = true;
    }
    patches.extend(changed.then_some((link.body.start, data)));
    Ok(patches)
}

/// Each member of the archive `file` but its indexes and its name table, and that table. A name is a BSD name
/// (`#1/<length>`) before the data of its member, with NUL bytes after it, a GNU or COFF name before its `/`, or a long
/// name in the table, which ends with NUL in COFF and with `/\n` in GNU.
fn members<F: Read + Seek>(file: &mut F) -> io::Result<(Vec<Member>, Table)> {
    let len = usize::try_from(file.seek(SeekFrom::End(0))?).map_err(io::Error::other)?;
    file.rewind()?;
    let mut reader = BufReader::new(&mut *file);
    if take(&mut reader, len.min(8))? != b"!<arch>\n" {
        return Err(invalid());
    }
    let (mut members, mut long, mut table) = (Vec::new(), Vec::new(), None);
    let mut at = 8;
    while at < len {
        let header = take(&mut reader, 60)?;
        if header[58..] != *b"`\n" {
            return Err(invalid());
        }
        let length = decimal(&header[48..58])?;
        let start = at + 60;
        let end = start
            .checked_add(length)
            .filter(|&end| end <= len)
            .ok_or_else(invalid)?;
        let mut body = start..end;
        let name = match header[..16].trim_ascii_end() {
            b"/" | b"/SYM64/" => None,
            b"//" if table.is_none() => {
                table = Some((start, take(&mut reader, length)?));
                body.start = end;
                None
            }
            b"//" => return Err(invalid()),
            [b'#', b'1', b'/', size @ ..] => {
                let size = decimal(size)?;
                if size > length {
                    return Err(invalid());
                }
                let mut name = take(&mut reader, size)?;
                name.truncate(name.iter().position(|&byte| byte == 0).unwrap_or(size));
                body.start += size;
                Some((name, start))
            }
            [b'/', offset @ ..] => {
                long.push((members.len(), decimal(offset)?));
                Some((Vec::new(), 0))
            }
            name => Some((name.strip_suffix(b"/").ok_or_else(invalid)?.to_vec(), at)),
        };
        let head = take(&mut reader, if name.is_some() { body.len().min(8) } else { 0 })?;
        reader.seek_relative(i64::try_from(body.len() - head.len()).map_err(io::Error::other)?)?;
        if length & 1 == 1 && take(&mut reader, 1)? != b"\n" {
            return Err(invalid());
        }
        if let Some((name, at)) = name {
            members.push(Member { name, at, body, head });
        }
        at = end + (length & 1);
    }
    for (index, offset) in long {
        let (start, names) = table.as_ref().ok_or_else(invalid)?;
        let name = names.get(offset..).ok_or_else(invalid)?;
        let end = name
            .iter()
            .position(|&byte| byte == 0 || byte == b'\n')
            .ok_or_else(invalid)?;
        let name = match name[end] {
            b'\n' => name[..end].strip_suffix(b"/").ok_or_else(invalid)?,
            _ => &name[..end],
        };
        members[index].name = name.to_vec();
        members[index].at = start + offset;
    }
    Ok((members, table))
}

fn read<F: Read + Seek>(file: &mut F, range: Range<usize>) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(range.start as u64))?;
    take(file, range.len())
}

/// The next `count` bytes of `reader`. Bytes past the end of the file make the archive invalid.
fn take(reader: &mut impl Read, count: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; count];
    match reader.read_exact(&mut bytes) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Err(invalid()),
        read => read.map(|()| bytes),
    }
}

/// The decimal number `bytes`, with spaces after it.
fn decimal(bytes: &[u8]) -> io::Result<usize> {
    let text = std::str::from_utf8(bytes.trim_ascii_end()).map_err(|_| invalid())?;
    text.parse().map_err(|_| invalid())
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the owned Rust archive has invalid link records",
    )
}

/// The `.rmeta-link` section of the link-metadata object `data`, or `Some(None)` for an object of another format.
/// `None` for an object of a known format whose section does not read.
fn section(data: &[u8]) -> Option<Option<Range<usize>>> {
    match data {
        [0x7f, b'E', b'L', b'F', 2, 1, ..] => elf(data).map(Some),
        [0xcf, 0xfa, 0xed, 0xfe, ..] => mach(data).map(Some),
        [0x64, 0x86, ..] => coff(data).map(Some),
        [..] if data.len() < 4 => None,
        _ => Some(None),
    }
}

/// The `.rmeta-link` section of the x86-64 COFF object `data`, which holds that one section.
fn coff(data: &[u8]) -> Option<Range<usize>> {
    if word(data, 0)? != 0x8664 || word(data, 2)? != 1 || word(data, 16)? != 0 || number(data, 12)? != 1 {
        return None;
    }
    let symbols = number(data, 8)?;
    let strings = symbols.checked_add(18)?;
    let end = strings.checked_add(number(data, strings)?)?;
    if data.get(20..28)? != b"/4\0\0\0\0\0\0"
        || data.get(strings + 4..end)? != b".rmeta-link\0"
        || data.get(symbols + 17) != Some(&0)
    {
        return None;
    }
    let start = number(data, 40)?;
    let end = start.checked_add(number(data, 36)?)?;
    (start >= 60 && end <= symbols).then_some(start..end)
}

/// The `.rmeta-link` section of the 64-bit little-endian ELF object `data`.
fn elf(data: &[u8]) -> Option<Range<usize>> {
    let (table, names) = (wide(data, 0x28)?, usize::from(word(data, 0x3e)?));
    if word(data, 0x3a)? != 64 {
        return None;
    }
    // The name and the data of section `index`.
    let section = |index: usize| -> Option<(usize, Range<usize>)> {
        let at = table.checked_add(index.checked_mul(64)?)?;
        let start = wide(data, at.checked_add(0x18)?)?;
        let end = start.checked_add(wide(data, at.checked_add(0x20)?)?)?;
        data.get(start..end)?;
        Some((number(data, at)?, start..end))
    };
    let (_, strings) = section(names)?;
    for index in 0..usize::from(word(data, 0x3c)?) {
        let (name, range) = section(index)?;
        if data
            .get(strings.start.checked_add(name)?..strings.end)?
            .starts_with(b".rmeta-link\0")
        {
            return Some(range);
        }
    }
    None
}

/// The `.rmeta-link` section of the 64-bit little-endian Mach-O object `data`, in its segment.
fn mach(data: &[u8]) -> Option<Range<usize>> {
    let mut at = 32usize;
    for _ in 0..number(data, 16)? {
        let size = number(data, at.checked_add(4)?)?;
        // `LC_SEGMENT_64` holds a section header of 80 bytes for each of its sections, after 72 bytes.
        if number(data, at)? == 0x19 {
            for index in 0..number(data, at.checked_add(64)?)? {
                let entry = at.checked_add(72)?.checked_add(index.checked_mul(80)?)?;
                if data.get(entry..entry.checked_add(16)?)? == b".rmeta-link\0\0\0\0\0" {
                    let start = number(data, entry.checked_add(48)?)?;
                    let end = start.checked_add(wide(data, entry.checked_add(40)?)?)?;
                    data.get(start..end)?;
                    return Some(start..end);
                }
            }
        }
        if size < 8 {
            return None;
        }
        at = at.checked_add(size)?;
    }
    None
}

/// The little-endian 64-bit number at `at` of `bytes`.
fn wide(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u64::from_le_bytes(bytes.get(at..at.checked_add(8)?)?.try_into().ok()?)).ok()
}

/// The range of each object name that the payload of the link metadata at `section` of `bytes` names.
fn references(bytes: &[u8], section: Range<usize>) -> Option<Vec<Range<usize>>> {
    let start = section.start;
    let payload = bytes.get(section)?.strip_suffix(b"rust-end-file")?;
    let mut decoder = Decoder::new(payload);
    let mut references = Vec::new();
    for _ in 0..decoder.count()? {
        let name = decoder.str()?;
        let at = start + payload.len() - decoder.rest().len() - name.len();
        references.push(at..at + name.len());
        if decoder.u8()? != 0xc1 {
            return None;
        }
    }
    // rustc 1.98 ends the payload after the object names. Later compilers add a second list.
    let others = if decoder.rest().is_empty() { 0 } else { decoder.count()? };
    for _ in 0..others {
        match decoder.u8()? {
            0 => {}
            1 => {
                decoder.str()?;
                if decoder.u8()? != 0xc1 {
                    return None;
                }
            }
            _ => return None,
        }
    }
    decoder.rest().is_empty().then_some(references)
}

#[cfg(test)]
mod tests;
