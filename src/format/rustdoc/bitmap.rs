//! Portable Roaring bitmaps in rustdoc's empty-row maps and inverted search lists.

use std::io;

use super::invalid;

fn word(input: &mut &[u8]) -> io::Result<u16> {
    Ok(u16::from_le_bytes(
        input
            .split_off(..2)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(invalid)?,
    ))
}

fn number(input: &mut &[u8]) -> io::Result<u32> {
    Ok(u32::from_le_bytes(
        input
            .split_off(..4)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(invalid)?,
    ))
}

/// Reads one bitmap. Every decoded row must precede `limit`.
pub(super) fn read(input: &mut &[u8], limit: usize) -> io::Result<Vec<u32>> {
    let length = input.len();
    let cookie = number(input)?;
    let runs = cookie & 0xffff == 12347;
    let count = if runs {
        (cookie >> 16) + 1
    } else if cookie == 12346 {
        number(input)?
    } else {
        return Err(invalid());
    };
    let count = usize::try_from(count).map_err(|_| invalid())?;
    if count > limit.div_ceil(1 << 16) {
        return Err(invalid());
    }
    let flags = input
        .split_off(..if runs { count.div_ceil(8) } else { 0 })
        .ok_or_else(invalid)?;
    let headers = input.split_off(..count * 4).ok_or_else(invalid)?;
    let offsets = input
        .split_off(..if runs && count < 4 { 0 } else { 4 * count })
        .ok_or_else(invalid)?;
    let mut rows = Vec::new();
    for (i, &[lo, hi, a, b]) in headers.as_chunks().0.iter().enumerate() {
        if !offsets.is_empty() {
            let offset = u32::from_le_bytes(offsets.as_chunks::<4>().0[i]);
            if usize::try_from(offset).ok() != Some(length - input.len()) {
                return Err(invalid());
            }
        }
        let base = u32::from(u16::from_le_bytes([lo, hi])) << 16;
        let cardinality = usize::from(u16::from_le_bytes([a, b])) + 1;
        let start = rows.len();
        if start + cardinality > limit || rows.last().is_some_and(|&previous| previous >= base) {
            return Err(invalid());
        }
        if runs && flags[i / 8] & (1 << (i % 8)) != 0 {
            let count = word(input)?;
            for _ in 0..count {
                let first = word(input)?;
                let last = first.checked_add(word(input)?).ok_or_else(invalid)?;
                if rows.len() - start + usize::from(last - first) + 1 > cardinality {
                    return Err(invalid());
                }
                rows.extend((first..=last).map(|low| base | u32::from(low)));
            }
        } else if cardinality >= 4096 {
            let bits = input.split_off(..8192).ok_or_else(invalid)?;
            for (at, bytes) in bits.as_chunks::<8>().0.iter().enumerate() {
                let mut mask = u64::from_le_bytes(*bytes);
                let first = base | (u32::try_from(at).map_err(|_| invalid())? << 6);
                while mask != 0 {
                    rows.push(first | mask.trailing_zeros());
                    mask &= mask - 1;
                }
            }
        } else {
            for _ in 0..cardinality {
                rows.push(base | u32::from(word(input)?));
            }
        }
        let chunk = &rows[start..];
        if chunk.len() != cardinality
            || !chunk.is_sorted_by(|a, b| a < b)
            || chunk.last().is_some_and(|&last| u64::from(last) >= limit as u64)
        {
            return Err(invalid());
        }
    }
    Ok(rows)
}

/// Encodes sorted rows. Rustdoc keeps arrays of up to five entries and can compress longer arrays into runs.
pub(super) fn write(rows: &[u32]) -> io::Result<Vec<u8>> {
    let mut containers = Vec::new();
    for part in rows.chunk_by(|a, b| a >> 16 == b >> 16) {
        let low = |value: u32| u16::try_from(value & 0xffff).map_err(|_| invalid());
        let spans = part.chunk_by(|a, b| a.checked_add(1) == Some(*b));
        let run_bytes = 2 + 4 * spans.clone().count();
        let regular_bytes = if part.len() >= 4096 { 8192 } else { 2 * part.len() };
        let mut bytes = Vec::with_capacity(run_bytes.min(regular_bytes));
        let run = if part.len() >= 4096 {
            run_bytes < regular_bytes
        } else {
            // The native writer counts a leading zero as part of an existing run.
            let counted = spans.clone().count() - usize::from(low(part[0])? == 0);
            part.len() > 5 && 2 * counted < part.len()
        };
        if run {
            bytes.extend(
                u16::try_from(spans.clone().count())
                    .map_err(|_| invalid())?
                    .to_le_bytes(),
            );
            for span in spans {
                bytes.extend(low(span[0])?.to_le_bytes());
                bytes.extend(u16::try_from(span.len() - 1).map_err(|_| invalid())?.to_le_bytes());
            }
        } else if part.len() >= 4096 {
            bytes.resize(8192, 0);
            for &id in part {
                let bit = usize::from(low(id)?);
                bytes[bit / 8] |= 1 << (bit % 8);
            }
        } else {
            for &id in part {
                bytes.extend(low(id)?.to_le_bytes());
            }
        }
        let header = (part[0] >> 16) | (u32::try_from(part.len() - 1).map_err(|_| invalid())? << 16);
        containers.push((header, run, bytes));
    }
    let count = u32::try_from(containers.len()).map_err(|_| invalid())?;
    let runs = containers.iter().any(|(_, run, _)| *run);
    let mut out = Vec::new();
    if runs {
        out.extend((12347 | ((count - 1) << 16)).to_le_bytes());
        for group in containers.chunks(8) {
            out.push(
                group
                    .iter()
                    .enumerate()
                    .fold(0, |flags, (i, (_, run, _))| flags | (u8::from(*run) << i)),
            );
        }
    } else {
        out.extend(12346u32.to_le_bytes());
        out.extend(count.to_le_bytes());
    }
    for (header, _, _) in &containers {
        out.extend(header.to_le_bytes());
    }
    if !runs || count >= 4 {
        let mut offset = u32::try_from(out.len() + 4 * containers.len()).map_err(|_| invalid())?;
        for (_, _, bytes) in &containers {
            out.extend(offset.to_le_bytes());
            offset = offset
                .checked_add(u32::try_from(bytes.len()).map_err(|_| invalid())?)
                .ok_or_else(invalid)?;
        }
    }
    for (_, _, bytes) in containers {
        out.extend(bytes);
    }
    Ok(out)
}
