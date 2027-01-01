//! Stable object names in incremental Rust archives: from 1.88, rustc gives each object of an incremental compile a
//! random invocation suffix, in its member name, in the link metadata of the archive (from 1.97), and in a COFF debug
//! name. The archive is GNU, BSD, or COFF `ar`, and its link metadata is an ELF, Mach-O, or COFF object.

use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::ops::Range;

use super::coff::{self, number, object, word};
use crate::format::state::Decoder;

/// The seven-byte invocation suffix of a rustc incremental object basename.
#[must_use]
pub fn invocation_suffix(name: &[u8]) -> Option<Range<usize>> {
    suffix_at(name, name.strip_suffix(b".rcgu.o")?.len().checked_sub(1)?)
}

/// The invocation suffix that holds the byte `place` of `bytes`, in a name `<crate>.<unit>.<suffix>.rcgu.`.
pub(super) fn suffix_at(bytes: &[u8], place: usize) -> Option<Range<usize>> {
    let places = place.saturating_sub(6).max(1)..=place;
    places.map(|from| from..from + 7).find(|suffix| {
        bytes[suffix.start - 1] == b'.'
            && (bytes.get(suffix.end..)).is_some_and(|rest| rest.starts_with(b".rcgu."))
            && (bytes[suffix.clone()].iter()).all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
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
    let changes = patches(file)?;
    apply(file, &changes)
}

pub(crate) fn apply(file: &mut (impl Write + Seek), changes: &[(usize, Vec<u8>)]) -> io::Result<()> {
    for (at, bytes) in changes {
        file.seek(SeekFrom::Start(*at as u64))?;
        file.write_all(bytes)?;
    }
    Ok(())
}

/// One member of an archive but its indexes and its name table: its name, the offset of that name, its data, and the
/// first eight bytes of its data, which give its format.
pub(super) struct Member {
    pub(super) name: Vec<u8>,
    at: usize,
    pub(super) body: Range<usize>,
    head: Vec<u8>,
}

/// The name table of an archive, the `//` member: the offset and the bytes of its data.
type Table = Option<(usize, Vec<u8>)>;

/// The offset and the new bytes of each change that gives the archive `file` stable names. The long names change in
/// one write of the name table, and the references of the link metadata in one write of its member.
pub(crate) fn patches<F: Read + Seek>(file: &mut F) -> io::Result<Vec<(usize, Vec<u8>)>> {
    let (members, mut table) = members(file)?;
    let (mut patches, mut long) = (Vec::new(), false);
    for member in &members {
        // An ELF archive also holds the split debug file. Change only its member name.
        // The object keeps the original file name that the debugger needs.
        let suffix = invocation_suffix(&member.name).or_else(|| {
            let stem = member.name.strip_suffix(b".rcgu.dwo")?;
            member.head.strip_prefix(b"\x7fELF")?;
            suffix_at(&member.name, stem.len().checked_sub(1)?)
        });
        let Some(suffix) = suffix else { continue };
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
pub(super) fn members<F: Read + Seek>(file: &mut F) -> io::Result<(Vec<Member>, Table)> {
    let len = usize::try_from(file.seek(SeekFrom::End(0))?).map_err(io::Error::other)?;
    file.rewind()?;
    let mut reader = BufReader::new(&mut *file);
    if take(&mut reader, len.min(8))? != b"!<arch>\n" {
        return Err(invalid());
    }
    let (mut members, mut long, mut table) = (Vec::new(), Vec::new(), None);
    let mut at = 8;
    let mut indexes = 0;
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
            b"/" => {
                indexes += 1;
                None
            }
            b"/SYM64/" => None,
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
        if length & 1 == 1 {
            // COFF has two linker indexes. Some Windows SDK libraries use a NUL pad.
            let pad = take(&mut reader, 1)?[0];
            if pad != b'\n' && !(indexes == 2 && pad == 0) {
                return Err(invalid());
            }
        }
        if let Some((name, at)) = name {
            members.push(Member { name, at, body, head });
        }
        at = end + (length & 1);
    }
    // The same offset may occur more than once. Bound the expanded names by the size of the archive.
    let mut remaining = len;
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
        remaining = remaining.checked_sub(name.len()).ok_or_else(invalid)?;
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
        [0x7f, b'E', b'L', b'F', 2, 1, ..] => elf(data, b".rmeta-link\0").map(Some),
        [0xcf, 0xfa, 0xed, 0xfe, ..] => mach(data, b".rmeta-link\0\0\0\0\0").map(Some),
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

/// The section named `wanted` of the 64-bit little-endian ELF object `data`.
pub(super) fn elf(data: &[u8], wanted: &[u8]) -> Option<Range<usize>> {
    let (table, names) = (wide(data, 0x28)?, usize::from(word(data, 0x3e)?));
    let count = usize::from(word(data, 0x3c)?);
    if word(data, 0x3a)? != 64 || names >= count {
        return None;
    }
    let sections = data.get(table..)?.get(..count * 64)?;
    let range = |section: &[u8]| {
        let start = wide(section, 0x18)?;
        let end = start.checked_add(wide(section, 0x20)?)?;
        data.get(start..end)?;
        Some(start..end)
    };
    let strings = data.get(range(&sections[names * 64..])?)?;
    let mut found = None;
    for entry in sections.as_chunks::<64>().0 {
        if strings.get(number(entry, 0)?..)?.starts_with(wanted) {
            // SHT_NOBITS occupies memory only. Other sections need no file range for this lookup.
            if number(entry, 4)? == 8 || found.is_some() {
                return None;
            }
            found = Some(range(entry)?);
        }
    }
    found
}

/// Each digest that a tool writes into the file `data` over its other bytes: the UUID and the code signature of a 64-bit
/// little-endian Mach-O file, the build ID of such an ELF file, and the checksum of each debug section of an x64 COFF
/// object. None for each other file.
pub(super) fn digests(data: &[u8]) -> Vec<Range<usize>> {
    match data {
        [0xcf, 0xfa, 0xed, 0xfe, ..] => commands(data)
            .into_iter()
            .flatten()
            .filter_map(|at| match number(data, at.start)? {
                // LC_UUID
                0x1b => Some(at.start + 8..at.end),
                // LC_CODE_SIGNATURE
                0x1d => {
                    let start = number(data, at.start + 8)?;
                    Some(start..start.checked_add(number(data, at.start + 12)?)?)
                }
                _ => None,
            })
            .collect(),
        // The header and the name of the note take 16 bytes.
        [0x7f, b'E', b'L', b'F', 2, 1, ..] => (elf(data, b".note.gnu.build-id\0").into_iter())
            .map(|note| note.start.saturating_add(16)..note.end)
            .collect(),
        _ => (coff::sections(data).into_iter().flatten())
            .map(|(_, checksum)| checksum)
            .collect(),
    }
}

/// The ID of the split debug file `data` of a Rust unit in DWARF 4. LLVM digests the unit and the name of the file
/// into it. None for another layout.
pub(super) fn split_id(data: &[u8]) -> Option<Range<usize>> {
    // The first abbreviation: the producer, the language, the name, and the file name of the unit, then its ID.
    const UNIT: &[u8] = b"\x01\x11\x01\x25\x82\x3e\x13\x05\x03\x82\x3e\xb0\x42\x82\x3e\xb1\x42\x07\0\0";
    if !data.get(elf(data, b".debug_abbrev.dwo\0")?)?.starts_with(UNIT) {
        return None;
    }
    // The header takes 11 bytes, and the language takes two. Each other value before the ID is a LEB128 number.
    let past = |at: usize| Some(at + data.get(at..)?.iter().position(|&byte| byte < 0x80)? + 1);
    let language = past(past(elf(data, b".debug_info.dwo\0")?.start + 11)?)?;
    let id = past(past(language + 2)?)?;
    Some(id..id + 8)
}

/// The place of each load command of the 64-bit little-endian Mach-O file `data`.
fn commands(data: &[u8]) -> Option<Vec<Range<usize>>> {
    let end = number(data, 20)?.checked_add(32).filter(|&end| end <= data.len())?;
    let (mut found, mut at) = (Vec::new(), 32);
    for _ in 0..number(data, 16)? {
        let size = number(data, at + 4).filter(|&size| size >= 8)?;
        let next = at.checked_add(size).filter(|&next| next <= end)?;
        found.push(std::mem::replace(&mut at, next)..next);
    }
    Some(found)
}

/// The section named `wanted` of the 64-bit little-endian Mach-O object `data`, in its segment.
pub(super) fn mach(data: &[u8], wanted: &[u8]) -> Option<Range<usize>> {
    let mut found = None;
    for command in commands(data)? {
        let command = data.get(command)?;
        // LC_SEGMENT_64 has one 80-byte header per section after its 72-byte header.
        if number(command, 0)? == 0x19 {
            let bytes = number(command, 64)?.checked_mul(80)?;
            for entry in command.get(72..)?.get(..bytes)?.as_chunks::<80>().0 {
                if entry.starts_with(wanted) {
                    if found.is_some() {
                        return None;
                    }
                    let start = number(entry, 48)?;
                    let end = start.checked_add(wide(entry, 40)?)?;
                    data.get(start..end)?;
                    found = Some(start..end);
                }
            }
        }
    }
    found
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
