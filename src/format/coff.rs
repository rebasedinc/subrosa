//! Stable object names in private COFF copies.

use std::ops::Range;

use super::archive::invocation_suffix;
use crate::digest::Crc32;

/// Replaces invocation suffixes in `S_OBJNAME` records and updates their section checksums.
/// Other bytes stay unchanged. Discard the private copy if a malformed object returns an error.
///
/// # Errors
///
/// The object has invalid debug records.
pub fn stabilize(bytes: &mut [u8]) -> Result<(), &'static str> {
    object(bytes)
        .map(drop)
        .ok_or("the owned COFF object has invalid debug records")
}

/// An x64 object in which each function of `names` does nothing and returns zero.
pub fn idle(names: [&str; 2]) -> Vec<u8> {
    let words = |words: &[u32]| words.iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<u8>>();
    // The machine and one section, no time, the place of the two symbols, and no more headers.
    let mut object = words(&[0x0001_8664, 0, 63, 2, 0]);
    // The section: its length and its place, no relocation or line, and its rights to be read and executed.
    object.extend(b".text\0\0\0");
    object.extend(words(&[0, 0, 3, 60, 0, 0, 0, 0x6000_0020]));
    // `xor eax, eax` and `ret`.
    object.extend([0x31, 0xC0, 0xC3]);
    let mut table = Vec::new();
    for name in names {
        // The place of the name after the length of the table, no value, section 1, the type of a function, and the
        // external class.
        let at = u32::try_from(4 + table.len()).expect("the names are short");
        object.extend(words(&[0, at, 0, 0x0020_0001]));
        object.extend([2, 0]);
        table.extend(name.bytes().chain([0]));
    }
    object.extend(words(&[u32::try_from(4 + table.len()).expect("the names are short")]));
    object.extend(table);
    object
}

/// [`stabilize`], which also gives the ranges of `bytes` that change.
pub(super) fn object(bytes: &mut [u8]) -> Option<Vec<Range<usize>>> {
    let mut changed = Vec::new();
    for (section, checksum) in sections(bytes)? {
        let data = bytes.get_mut(section.clone())?;
        let names = debug(data)?;
        if !names.is_empty() {
            let crc = Crc32::coff(data).to_le_bytes();
            bytes.get_mut(checksum.clone())?.copy_from_slice(&crc);
            changed.extend((names.into_iter()).map(|name| section.start + name.start..section.start + name.end));
            changed.push(checksum);
        }
    }
    Some(changed)
}

/// The place of each debug section of the x64 object `bytes`, with the place of its checksum, which holds. `None` for
/// other bytes.
pub(super) fn sections(bytes: &[u8]) -> Option<Vec<(Range<usize>, Range<usize>)>> {
    let mut found = Vec::new();
    inspect(bytes, Some(&mut found))?;
    Some(found)
}

/// Whether the compiler wrote an x64 COFF object with visible section data.
#[cfg(windows)]
pub(crate) fn compiler_object(bytes: &[u8]) -> bool {
    inspect(bytes, None).is_some()
}

/// Checks a compiler object. For a Rust object, also collects the sections whose checksums the linker must update.
fn inspect(bytes: &[u8], mut rust: Option<&mut Vec<(Range<usize>, Range<usize>)>>) -> Option<()> {
    let big = bytes.starts_with(b"\0\0\xff\xff");
    let (header, sections, symbols, count, width) = if big {
        if word(bytes, 4)? < 2
            || word(bytes, 6)? != 0x8664
            || bytes.get(12..28)? != b"\xc7\xa1\xba\xd1\xee\xba\xa9\x4b\xaf\x20\xfa\xf6\x6a\xa4\xdc\xb8"
        {
            return None;
        }
        (56, number(bytes, 44)?, number(bytes, 48)?, number(bytes, 52)?, 20)
    } else {
        if word(bytes, 0)? != 0x8664 || word(bytes, 16)? != 0 {
            return None;
        }
        (
            20,
            usize::from(word(bytes, 2)?),
            number(bytes, 8)?,
            number(bytes, 12)?,
            18,
        )
    };
    let headers_end = header + sections.checked_mul(40)?;
    bytes.get(header..headers_end)?;
    let table_end = symbols.checked_add(count.checked_mul(width)?)?;
    bytes.get(symbols..table_end)?;
    let strings = number(bytes, table_end)?;
    if strings < 4 {
        return None;
    }
    bytes.get(table_end..table_end.checked_add(strings)?)?;
    let mut index = 0;
    while index < count {
        let at = symbols + index * width;
        let aux = usize::from(*bytes.get(at + width - 1)?);
        let next = index.checked_add(1 + aux)?;
        if next > count {
            return None;
        }
        if bytes.get(at..at + 8)? == b".debug$S" && bytes.get(at + width - 2) == Some(&3) && aux == 1 {
            let section = if big {
                number(bytes, at + 12)?
            } else {
                usize::from(word(bytes, at + 12)?)
            };
            if section == 0 || section > sections {
                return None;
            }
            let entry = header + (section - 1) * 40;
            if bytes.get(entry..entry + 8)? != b".debug$S" {
                return None;
            }
            let length = number(bytes, entry + 16)?;
            let start = number(bytes, entry + 20)?;
            let end = start.checked_add(length)?;
            if start < headers_end || end > symbols {
                return None;
            }
            let checksum = at + width + 8;
            let stored = number(bytes, checksum)?;
            // MSVC omits the checksum of a private debug section. LLVM writes it also outside a COMDAT group.
            let omitted = rust.is_none()
                && stored == 0
                && number(bytes, entry + 36)? & 0x1000 == 0
                && *bytes.get(at + width + 14)? == 0;
            if !omitted && stored != usize::try_from(Crc32::coff(bytes.get(start..end)?)).ok()? {
                return None;
            }
            if let Some(found) = &mut rust {
                found.push((start..end, checksum..checksum + 4));
            }
        }
        index = next;
    }
    Some(())
}

/// Replaces the invocation suffix of each `S_OBJNAME` record of the debug section `bytes`. Returns the range of each.
fn debug(bytes: &mut [u8]) -> Option<Vec<Range<usize>>> {
    if number(bytes, 0)? != 4 {
        return None;
    }
    let mut changed = Vec::new();
    let mut at = 4;
    while at < bytes.len() {
        let kind = number(bytes, at)?;
        let length = number(bytes, at + 4)?;
        let start = at.checked_add(8)?;
        let end = start.checked_add(length)?;
        let data = bytes.get_mut(start..end)?;
        if kind == 0xf1 {
            let mut symbol = 0;
            while symbol < data.len() {
                let length = usize::from(word(data, symbol)?);
                if length < 2 {
                    return None;
                }
                let next = symbol.checked_add(length + 2)?;
                let record = data.get_mut(symbol..next)?;
                if word(record, 2)? == 0x1101 {
                    let name = record.get_mut(8..)?;
                    let end = name.iter().position(|&byte| byte == 0)?;
                    if let Some(suffix) = invocation_suffix(&name[..end]) {
                        name.get_mut(suffix.clone())?.fill(b'0');
                        let at = start + symbol + 8;
                        changed.push(at + suffix.start..at + suffix.end);
                    }
                }
                symbol = next;
            }
        }
        at = end.checked_add(3)? & !3;
        if at > bytes.len() {
            return None;
        }
    }
    Some(changed)
}

pub(super) fn word(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

pub(super) fn number(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?)).ok()
}

#[cfg(test)]
mod tests;
