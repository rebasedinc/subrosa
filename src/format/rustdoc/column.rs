//! Stringdex partitions in a stock rustdoc search index. A partition contains at most 96 KiB before the next cell.

use std::{collections::VecDeque, io, rc::Rc};

use super::{LIMIT, ROWS, bitmap, invalid};
use crate::{digest, format::base64};

pub(super) type Cell = Rc<[u8]>;
pub(super) type Hash = [u8; 5];

/// Reads a self-terminating hexadecimal integer. Its last digit uses the range 0x60 through 0x6f.
pub(super) fn integer(input: &mut &[u8]) -> io::Result<u32> {
    let mut value = 0u32;
    for _ in 0..8 {
        let byte = *input.split_off_first().ok_or_else(invalid)?;
        value = value.checked_mul(16).ok_or_else(invalid)? | u32::from(byte & 15);
        match byte {
            0x60..=0x6f => return Ok(value),
            0x40..=0x4f => {}
            _ => return Err(invalid()),
        }
    }
    Err(invalid())
}

pub(super) fn put_number(value: u32, out: &mut Vec<u8>) {
    let digits = (32 - value.leading_zeros()).div_ceil(4).max(1);
    for at in (0..digits).rev() {
        let digit = (value >> (4 * at)).to_le_bytes()[0] & 15;
        out.push((if at == 0 { 0x60 } else { 0x40 }) | digit);
    }
}

/// The counts, empty rows, and fragment names of a column.
pub(super) struct Column {
    pub(super) counts: Vec<u32>,
    pub(super) empty: Vec<u32>,
    pub(super) hashes: Vec<Hash>,
}

impl Column {
    pub(super) fn parse(counts: &str, empty: &str, hashes: &str) -> io::Result<Self> {
        let hashes = base64::decode(hashes).ok_or_else(invalid)?;
        let (hashes, rest) = hashes.as_chunks::<5>();
        if !rest.is_empty() || hashes.len() > ROWS {
            return Err(invalid());
        }
        let mut coded = counts.as_bytes();
        let counts = (0..hashes.len())
            .map(|_| integer(&mut coded))
            .collect::<io::Result<Vec<_>>>()?;
        let nonempty: u64 = counts.iter().map(|&n| u64::from(n)).sum();
        if !coded.is_empty() || nonempty > ROWS as u64 {
            return Err(invalid());
        }
        let bytes = base64::decode(empty).ok_or_else(invalid)?;
        let mut input = bytes.as_slice();
        let empty = bitmap::read(&mut input, ROWS)?;
        let rows = nonempty + empty.len() as u64;
        if !input.is_empty() || rows > ROWS as u64 || empty.last().is_some_and(|&last| u64::from(last) >= rows) {
            return Err(invalid());
        }
        Ok(Self {
            counts,
            empty,
            hashes: hashes.to_vec(),
        })
    }

    pub(super) fn cells(&self, mut load: impl FnMut(Hash) -> io::Result<Vec<u8>>) -> io::Result<Vec<Cell>> {
        let mut cells = Vec::new();
        let empty: Cell = Rc::default();
        let mut holes = self.empty.iter().copied().peekable();
        let mut remaining = LIMIT;
        let mut decoded = LIMIT;
        for (&count, &hash) in self.counts.iter().zip(&self.hashes) {
            let bytes = load(hash)?;
            remaining = remaining.checked_sub(bytes.len()).ok_or_else(invalid)?;
            let part = partition(&bytes)?;
            if digest::rustdoc_fragment(&part) != hash {
                return Err(invalid());
            }
            let mut input = part.as_slice();
            let mut recent: VecDeque<Cell> = VecDeque::new();
            for _ in 0..count {
                while holes.next_if(|&id| id as usize == cells.len()).is_some() {
                    cells.push(empty.clone());
                }
                let cell = match input.first().copied() {
                    Some(byte @ b'0'..=b'?') => {
                        input = &input[1..];
                        recent.get(usize::from(byte - b'0')).ok_or_else(invalid)?.clone()
                    }
                    _ => {
                        let len = integer(&mut input)? as usize;
                        let cell: Cell = input.split_off(..len).ok_or_else(invalid)?.into();
                        recent.truncate(15);
                        recent.push_front(cell.clone());
                        cell
                    }
                };
                decoded = decoded.checked_sub(cell.len()).ok_or_else(invalid)?;
                cells.push(cell);
            }
            if !input.is_empty() {
                return Err(invalid());
            }
        }
        cells.resize(cells.len() + holes.len(), empty);
        Ok(cells)
    }
}

fn partition(file: &[u8]) -> io::Result<Vec<u8>> {
    let file = file.strip_suffix(b"\")").ok_or_else(invalid)?;
    if let Some(b64) = file.strip_prefix(b"rb_(\"") {
        return std::str::from_utf8(b64)
            .ok()
            .and_then(base64::decode)
            .ok_or_else(invalid);
    }
    let mut input = file.strip_prefix(b"rd_(\"").ok_or_else(invalid)?;
    let mut out = Vec::with_capacity(input.len());
    while let Some(&byte) = input.split_off_first() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let escaped = match *input.split_off_first().ok_or_else(invalid)? {
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            byte @ (b'\\' | b'\'' | b'"') => byte,
            b'x' => {
                let hex = input.split_off(..2).ok_or_else(invalid)?;
                u8::from_ascii_bytes_radix(hex, 16).map_err(|_| invalid())?
            }
            _ => return Err(invalid()),
        };
        out.push(escaped);
    }
    Ok(out)
}

/// Encodes a column, with the same partition size and 16-cell dictionary as stock rustdoc.
pub(super) fn encode(
    rows: &[Cell],
    mut save: impl FnMut(Hash, &[u8]) -> io::Result<()>,
) -> io::Result<(String, Vec<Hash>)> {
    let mut counts = Vec::new();
    let mut hashes = Vec::new();
    let mut part = Vec::new();
    let mut recent = VecDeque::<&[u8]>::new();
    let mut empty = Vec::new();
    let mut count = 0u32;
    let mut flush = |part: &mut Vec<u8>, count: u32| -> io::Result<()> {
        let hash = digest::rustdoc_fragment(part);
        let escaped = part.escape_ascii();
        let mut file = Vec::new();
        if escaped.clone().count() <= part.len() * 3 / 2 {
            file.extend(b"rd_(\"");
            file.extend(escaped);
        } else {
            file.extend(b"rb_(\"");
            file.extend(base64::encode(part).bytes());
        }
        file.extend(b"\")");
        save(hash, &file)?;
        hashes.push(hash);
        put_number(count, &mut counts);
        part.clear();
        Ok(())
    };
    for (id, cell) in rows.iter().enumerate() {
        if cell.is_empty() {
            empty.push(u32::try_from(id).map_err(|_| invalid())?);
            continue;
        }
        if part.len() + cell.len() > 96 * 1024 {
            flush(&mut part, count)?;
            count = 0;
            recent.clear();
        }
        if let Some(at) = recent.iter().position(|&prev| prev == cell.as_ref()) {
            part.push(b'0' + u8::try_from(at).map_err(|_| invalid())?);
        } else {
            put_number(u32::try_from(cell.len()).map_err(|_| invalid())?, &mut part);
            part.extend_from_slice(cell);
            recent.truncate(15);
            recent.push_front(cell);
        }
        count += 1;
    }
    flush(&mut part, count)?;
    let counts = std::str::from_utf8(&counts).map_err(|_| invalid())?;
    let empty = base64::encode(&bitmap::write(&empty)?);
    let names = base64::encode(hashes.as_flattened());
    Ok((format!(r#"{{"N":"{counts}","E":"{empty}","H":"{names}"}}"#), hashes))
}
