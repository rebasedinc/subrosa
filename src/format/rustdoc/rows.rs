//! Row references in rustdoc's search entries, function signatures, and inverted search lists.

use std::io::{self, Write as _};

use super::{LIMIT, bitmap, column, invalid};
use crate::format::{base64, json};

fn array(bytes: &[u8]) -> io::Result<json::Reader<'_>> {
    let mut reader = json::Reader::new(bytes).map_err(|_| invalid())?;
    if reader.next_event().map_err(|_| invalid())? != Some(json::Event::ArrayStart) {
        return Err(invalid());
    }
    Ok(reader)
}

/// The written module path supplies the order that rustdoc derives from its process-local symbol numbers.
pub(super) fn path(cell: &[u8]) -> io::Result<String> {
    if cell.is_empty() {
        return Ok(String::new());
    }
    let mut reader = array(cell)?;
    reader.next_u64().ok_or_else(invalid)?;
    reader.next_string().ok_or_else(invalid)
}

pub(super) fn krate(cell: &[u8], count: usize) -> io::Result<Option<usize>> {
    if cell.is_empty() {
        return Ok(None);
    }
    let id = usize::try_from(array(cell)?.next_u64().ok_or_else(invalid)?).map_err(|_| invalid())?;
    (id < count).then_some(Some(id)).ok_or_else(invalid)
}

fn id(map: &[usize], old: u64) -> io::Result<usize> {
    usize::try_from(old)
        .ok()
        .and_then(|i| map.get(i))
        .copied()
        .ok_or_else(invalid)
}

fn optional(map: &[usize], old: u64) -> io::Result<usize> {
    match old.checked_sub(1) {
        None => Ok(0),
        Some(old) => Ok(id(map, old)? + 1),
    }
}

/// Applies the row permutation to one reference-bearing cell. Every index must name an actual row.
pub(super) fn references(column: &str, cell: &[u8], map: &[usize]) -> io::Result<Vec<u8>> {
    match column {
        "entry" => {
            let mut reader = array(cell)?;
            let krate = id(map, reader.next_u64().ok_or_else(invalid)?)?;
            let kind = reader.next_u64().ok_or_else(invalid)?;
            let mut out = format!("[{krate},{kind}").into_bytes();
            for _ in 0..4 {
                write!(out, ",{}", optional(map, reader.next_u64().ok_or_else(invalid)?)?)?;
            }
            out.extend_from_slice(&cell[reader.offset()..]);
            Ok(out)
        }
        "alias" => {
            let mut reader = json::Reader::new(cell).map_err(|_| invalid())?;
            let row = id(map, reader.next_u64().ok_or_else(invalid)?)?;
            if reader.next_event().map_err(|_| invalid())?.is_some() {
                return Err(invalid());
            }
            Ok(row.to_string().into_bytes())
        }
        "function" => {
            let mut reader = array(cell)?;
            let sig: std::borrow::Cow<'_, str> = reader.next_string().ok_or_else(invalid)?;
            let mut input = sig.as_bytes();
            let mut out = b"[\"".to_vec();
            let mut depth = 0u32;
            while let Some(&byte) = input.first() {
                match byte {
                    b'{' | b'}' => {
                        depth = if byte == b'{' {
                            depth.checked_add(1)
                        } else {
                            depth.checked_sub(1)
                        }
                        .ok_or_else(invalid)?;
                        out.push(byte);
                        input = &input[1..];
                    }
                    _ => {
                        let value = column::integer(&mut input)?;
                        let value = if value & 1 == 0 {
                            u32::try_from(2 * optional(map, u64::from(value >> 1))?).map_err(|_| invalid())?
                        } else {
                            value
                        };
                        column::put_number(value, &mut out);
                    }
                }
            }
            if depth != 0 {
                return Err(invalid());
            }
            out.push(b'"');
            out.extend_from_slice(&cell[reader.offset()..]);
            Ok(out)
        }
        "type" => {
            let mut reader = array(cell)?;
            let mut out = Vec::new();
            for start in *b"[," {
                let coded: std::borrow::Cow<'_, str> = reader.next_string().ok_or_else(invalid)?;
                let bytes = base64::decode(&coded).ok_or_else(invalid)?;
                out.extend([start, b'"']);
                out.extend(base64::encode(&postings(&bytes, map)?).bytes());
                out.push(b'"');
            }
            out.extend_from_slice(&cell[reader.offset()..]);
            Ok(out)
        }
        "generic_inverted_index" => postings(cell, map),
        _ => Err(invalid()),
    }
}

fn postings(mut input: &[u8], map: &[usize]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut left = LIMIT / 4;
    while let Some(&first) = input.first() {
        let encoded = input;
        let mut list = if first < 0x3a {
            input = &input[1..];
            let bytes = input.split_off(..4 * usize::from(first)).ok_or_else(invalid)?;
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(u32::from_le_bytes)
                .collect()
        } else {
            bitmap::read(&mut input, map.len())?
        };
        left = left.checked_sub(list.len()).ok_or_else(invalid)?;
        let mut changed = false;
        for old in &mut list {
            let new = u32::try_from(id(map, u64::from(*old))?).map_err(|_| invalid())?;
            changed |= new != *old;
            *old = new;
        }
        if !changed && list.len() < 4096 {
            out.extend_from_slice(&encoded[..encoded.len() - input.len()]);
            continue;
        }
        list.sort_unstable();
        let encoded = bitmap::write(&list)?;
        if list.len() < 0x3a && 1 + 4 * list.len() < encoded.len() {
            out.push(u8::try_from(list.len()).map_err(|_| invalid())?);
            out.extend(list.into_iter().flat_map(u32::to_le_bytes));
        } else {
            out.extend(encoded);
        }
        if out.len() > LIMIT {
            return Err(invalid());
        }
    }
    Ok(out)
}
