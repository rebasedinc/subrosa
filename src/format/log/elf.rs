//! Deployment checks for ELF programs, and the architectures of an ELF program or a Mach-O image. Read the loader's
//! tables, which survive stripping. The ELF gABI defines the segments and dynamic tags. The LSB defines Verneed and
//! Vernaux.

use super::Broken;
use std::io::{Read, Seek, SeekFrom};

const INVALID: Broken = Broken("invalid ELF deployment metadata");

fn read<const N: usize>(file: &mut (impl Read + Seek), at: u64) -> Result<[u8; N], Broken> {
    let mut bytes = [0; N];
    file.seek(SeekFrom::Start(at))
        .and_then(|_| file.read_exact(&mut bytes))
        .map_err(|_| INVALID)?;
    Ok(bytes)
}

fn field<const N: usize>(bytes: &[u8], at: usize) -> Result<[u8; N], Broken> {
    bytes
        .get(at..at + N)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(INVALID)
}

fn long(bytes: &[u8], at: usize) -> Result<u64, Broken> {
    Ok(u64::from_le_bytes(field(bytes, at)?))
}

fn number(bytes: &[u8], at: usize) -> Result<u64, Broken> {
    Ok(u32::from_le_bytes(field(bytes, at)?).into())
}

/// The architecture that the header of a program names, or the two of a universal Mach-O file. The machine field of an
/// ELF program gives no C library. The slices of a universal file must not overlap.
///
/// # Errors
///
/// Refuse a short header, another format or architecture, and a malformed table of slices.
pub fn architectures(file: &mut (impl Read + Seek), len: u64) -> Result<(&'static str, Option<&'static str>), Broken> {
    let mach = |bytes: &[u8]| match bytes {
        [0xcf, 0xfa, 0xed, 0xfe, cpu, 0, 0, 1, _, _, _, _, 2 | 6 | 8, 0, 0, 0, ..] => match cpu {
            12 => Ok("aarch64-apple-darwin"),
            7 => Ok("x86_64-apple-darwin"),
            _ => Err(INVALID),
        },
        _ => Err(INVALID),
    };
    let header = read::<64>(file, 0)?;
    let single = match &header {
        [0x7f, b'E', b'L', b'F', 2, 1, 1, ..] if matches!(&header[16..18], [2 | 3, 0]) => match &header[18..20] {
            [62, 0] => "x86_64-unknown-linux",
            [183, 0] => "aarch64-unknown-linux",
            _ => return Err(INVALID),
        },
        [0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2, ..] => {
            let mut slices = [(0, 0, ""); 2];
            for (slot, row) in slices.iter_mut().zip(header[8..48].as_chunks::<20>().0) {
                let value = |at| field(row, at).map(u32::from_be_bytes);
                let (at, size, align) = (u64::from(value(8)?), u64::from(value(12)?), value(16)?);
                if size < 32 || at < 48 || at + size > len || align > 31 || !at.is_multiple_of(1 << align) {
                    return Err(INVALID);
                }
                let inner = read::<32>(file, at)?;
                if number(&inner, 4)? != u64::from(value(0)?) || number(&inner, 8)? != u64::from(value(4)?) {
                    return Err(INVALID);
                }
                *slot = (at, at + size, mach(&inner)?);
            }
            slices.sort_unstable();
            if slices[0].1 > slices[1].0 || slices[0].2 == slices[1].2 {
                return Err(INVALID);
            }
            return Ok((slices[0].2, Some(slices[1].2)));
        }
        _ => mach(&header)?,
    };
    Ok((single, None))
}

/// Whether a section of the object of a 64-bit host is compressed, so no search finds a name in it.
///
/// # Errors
///
/// Refuse another format, and a table of sections that does not read or whose length is not in the header.
#[cfg(target_os = "linux")]
pub(crate) fn compressed(file: &mut (impl Read + Seek)) -> Result<bool, Broken> {
    const COMPRESSED: u64 = 0x800;
    let header = read::<64>(file, 0)?;
    let (table, size) = (long(&header, 40)?, u16::from_le_bytes(field(&header, 58)?));
    let count = u16::from_le_bytes(field(&header, 60)?);
    if !header.starts_with(b"\x7fELF\x02\x01") || count == 0 {
        return Err(INVALID);
    }
    for section in 0..u64::from(count) {
        let at = table.checked_add(section * u64::from(size) + 8).ok_or(INVALID)?;
        if u64::from_le_bytes(read(file, at)?) & COMPRESSED != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a linked program has something to load. With no entry point, a linker can drop each section and still write
/// a segment with its own headers and `.eh_frame`, and one with the dynamic table. Only code, or data in another
/// segment, is of the program. A relocatable object passes, because its loader reads sections. So does each other
/// format, and a file whose table does not read.
pub fn loads(file: &mut (impl Read + Seek)) -> bool {
    let Ok(header @ [0x7f, b'E', b'L', b'F', class, order, ..]) = read::<64>(file, 0) else {
        return true;
    };
    let value = |bytes: &[u8], at: usize, size: usize| {
        let mut value = [0; 8];
        value[..size].copy_from_slice(&bytes[at..at + size]);
        if order == 2 {
            value[..size].reverse();
        }
        u64::from_le_bytes(value)
    };
    // The size of an address, the places of the segment table and of its length, and the size of a row with the places
    // of its flags, offset and file size.
    let (word, table, rows, size, flags, offset, bytes) = match class {
        1 => (4, 28, 44, 32, 24, 4, 16),
        _ => (8, 32, 56, 56, 4, 8, 32),
    };
    if !matches!(value(&header, 16, 2), 2 | 3) || value(&header, 24, word) != 0 {
        return true;
    }
    let table = value(&header, table, word);
    let mut segments = Vec::new();
    for row in 0..value(&header, rows, 2) {
        let Ok(row) = read::<56>(file, table.saturating_add(row * size)) else {
            return true;
        };
        segments.push(row);
    }
    let kind = |row: &[u8; 56]| value(row, 0, 4);
    let dynamic = (segments.iter().find(|row| kind(row) == 2)).map(|row| value(row, offset, word));
    segments.iter().any(|row| {
        let at = value(row, offset, word);
        let apart = at != 0 && Some(at) != dynamic;
        kind(row) == 1 && value(row, bytes, word) != 0 && (value(row, flags, 4) & 1 != 0 || apart)
    })
}

/// Verify the machine, interpreter, shared dependencies and required glibc versions.
/// A static musl program has neither an interpreter nor DT_NEEDED. Limit each table to 4096 rows.
///
/// # Errors
///
/// Reject malformed metadata, an unexpected loader or library, and a requirement above the requested floor.
pub fn linux(file: &mut (impl Read + Seek), len: u64, machine: &str, glibc: Option<(&str, u8)>) -> Result<(), Broken> {
    if architectures(file, len)?.0 != machine {
        return Err(Broken("wrong ELF machine"));
    }
    let header = read::<64>(file, 0)?;
    let start = long(&header, 32)?;
    let count = u16::from_le_bytes(field(&header, 56)?);
    if count == 0 || count > 128 || header[54..56] != [56, 0] {
        return Err(INVALID);
    }
    let mut loads = Vec::new();
    let mut dynamic = None;
    let mut interpreted = false;
    for i in 0..u64::from(count) {
        let row = read::<56>(file, start.checked_add(i * 56).ok_or(INVALID)?)?;
        let (at, size) = (long(&row, 8)?, long(&row, 32)?);
        if at.checked_add(size).is_none_or(|end| end > len) {
            return Err(INVALID);
        }
        match number(&row, 0)? {
            1 => loads.push((long(&row, 16)?, at, size)),
            2 if dynamic.replace((at, size)).is_some() => return Err(INVALID),
            3 => {
                let (loader, _) = glibc.ok_or(Broken("a static musl program has an interpreter"))?;
                if interpreted || size != loader.len() as u64 + 1 || size > 256 {
                    return Err(Broken("wrong ELF interpreter"));
                }
                let mut text = vec![0; loader.len() + 1];
                file.seek(SeekFrom::Start(at))
                    .and_then(|_| file.read_exact(&mut text))
                    .map_err(|_| INVALID)?;
                if text.strip_suffix(&[0]) != Some(loader.as_bytes()) {
                    return Err(Broken("wrong ELF interpreter"));
                }
                interpreted = true;
            }
            _ => {}
        }
    }
    if loads.is_empty() || interpreted != glibc.is_some() {
        return Err(INVALID);
    }
    let Some((at, size)) = dynamic else {
        return if glibc.is_none() { Ok(()) } else { Err(INVALID) };
    };
    if size > 4096 * 16 || size % 16 != 0 {
        return Err(INVALID);
    }
    let (mut strings, mut length, mut versions, mut count) = (0, 0, 0, 0);
    let mut needed = Vec::new();
    let mut terminated = false;
    for i in 0..size / 16 {
        let row = read::<16>(file, at + i * 16)?;
        let value = long(&row, 8)?;
        match long(&row, 0)? {
            0 => {
                terminated = true;
                break;
            }
            1 => needed.push(value),
            5 => strings = value,
            10 => length = value,
            0x6fff_fffe => versions = value,
            0x6fff_ffff => count = value,
            _ => {}
        }
    }
    if !terminated || count > 4096 {
        return Err(INVALID);
    }
    let Some((_, floor)) = glibc else {
        return if needed.is_empty() && count == 0 {
            Ok(())
        } else {
            Err(Broken("a static musl program needs a shared library"))
        };
    };
    let offset = |addr: u64, n: u64| {
        loads
            .iter()
            .find_map(|&(base, at, bytes)| {
                let delta = addr.checked_sub(base)?;
                (delta.checked_add(n)? <= bytes).then(|| at + delta)
            })
            .ok_or(INVALID)
    };
    let string = offset(strings, length)?;
    let name = |file: &mut _, index: u64| {
        let size = length.checked_sub(index).ok_or(INVALID)?.min(256) as usize;
        let mut text = vec![0; size];
        Seek::seek(file, SeekFrom::Start(string + index))
            .and_then(|_| Read::read_exact(file, &mut text))
            .map_err(|_| INVALID)?;
        text.truncate(text.iter().position(|&b| b == 0).ok_or(INVALID)?);
        String::from_utf8(text).map_err(|_| INVALID)
    };
    let mut libc = false;
    for index in needed {
        match name(file, index)?.as_str() {
            "libc.so.6" => libc = true,
            "libgcc_s.so.1" | "libm.so.6" | "libpthread.so.0" | "libdl.so.2" | "librt.so.1" | "libutil.so.1"
            | "libresolv.so.2" => {}
            _ => return Err(Broken("unexpected shared library in a portable GNU program")),
        }
    }
    if !libc || count == 0 {
        return Err(Broken("missing glibc version requirements"));
    }
    let mut remaining = 4096_u64;
    let mut found = false;
    for i in 0..count {
        let row = read::<16>(file, offset(versions, 16)?)?;
        let aux = u64::from(u16::from_le_bytes(field(&row, 2)?));
        remaining = remaining.checked_sub(aux).ok_or(INVALID)?;
        let mut address = versions.checked_add(number(&row, 8)?).ok_or(INVALID)?;
        for j in 0..aux {
            let version = read::<16>(file, offset(address, 16)?)?;
            let text = name(file, number(&version, 8)?)?;
            if let Some(v) = text.strip_prefix("GLIBC_") {
                let mut pieces = v.split('.');
                let major = pieces.next();
                let minor = pieces.next().and_then(|v| v.parse::<u8>().ok()).ok_or(INVALID)?;
                if major != Some("2") || minor > floor || (minor == floor && pieces.next().is_some()) {
                    return Err(Broken("a required symbol exceeds the glibc baseline"));
                }
                found = true;
            }
            let next = number(&version, 12)?;
            if (next == 0) != (j + 1 == aux) {
                return Err(INVALID);
            }
            address = address.checked_add(next).ok_or(INVALID)?;
        }
        let next = number(&row, 12)?;
        if (next == 0) != (i + 1 == count) {
            return Err(INVALID);
        }
        versions = versions.checked_add(next).ok_or(INVALID)?;
    }
    if !found {
        return Err(INVALID);
    }
    Ok(())
}
