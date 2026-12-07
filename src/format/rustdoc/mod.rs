//! Orders the native search rows of stable rustdoc by module spelling. Rustdoc orders these rows by symbol number.
//! The name trie stays valid because only rows with identical names exchange places.

mod bitmap;
mod column;
mod rows;

#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    ops::Range,
    rc::Rc,
};

use super::json;
use column::{Cell, Column, Hash};

/// The version of the order that [`canonicalize`] gives. The key of a group of shared documentation holds it, so a
/// change of the order builds documentation again, and no other result.
pub const VERSION: u32 = 1;

/// The maximum size of each input column after decoding its cell references.
const LIMIT: usize = 512 << 20;
/// The maximum number of rows in one documentation index.
const ROWS: usize = 4 << 20;

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid rustdoc search index or its size exceeds the supported limit",
    )
}

/// A new search root and the old fragments it no longer names. Publish the root before removing these fragments.
#[derive(Debug)]
pub struct Index {
    /// The complete native `root.js`.
    pub root: Vec<u8>,
    /// Each column name and obsolete 40-bit fragment name.
    pub obsolete: Vec<(String, [u8; 5])>,
}

struct Header {
    range: Range<usize>,
    column: Column,
}

const COLUMNS: [&str; 8] = [
    "name",
    "path",
    "entry",
    "desc",
    "function",
    "type",
    "alias",
    "generic_inverted_index",
];

fn headers(root: &[u8]) -> io::Result<BTreeMap<String, Header>> {
    let prefix = b"rr_('";
    let json = root
        .strip_prefix(prefix)
        .and_then(|r| r.strip_suffix(b"')"))
        .ok_or_else(invalid)?;
    let mut reader = json::object(json).ok_or_else(invalid)?;
    let mut headers = BTreeMap::new();
    while let Some(key) = reader.next_key().ok_or_else(invalid)? {
        if !COLUMNS.contains(&key.as_ref()) {
            reader.skip_value().map_err(|_| invalid())?;
            continue;
        }
        if reader.next_event().map_err(|_| invalid())? != Some(json::Event::ObjectStart) {
            return Err(invalid());
        }
        let start = prefix.len() + reader.offset() - 1;
        let mut values = [None, None, None];
        while let Some(field) = reader.next_key().ok_or_else(invalid)? {
            let at = ["N", "E", "H"]
                .iter()
                .position(|&name| field == name)
                .ok_or_else(invalid)?;
            if values[at]
                .replace(reader.next_string::<std::borrow::Cow<'_, str>>().ok_or_else(invalid)?)
                .is_some()
            {
                return Err(invalid());
            }
        }
        let [Some(n), Some(e), Some(h)] = values else {
            return Err(invalid());
        };
        let header = Header {
            range: start..prefix.len() + reader.offset(),
            column: Column::parse(&n, &e, &h)?,
        };
        if headers.insert(key.into_owned(), header).is_some() {
            return Err(invalid());
        }
    }
    if headers.len() != COLUMNS.len() || reader.next_event().map_err(|_| invalid())?.is_some() {
        return Err(invalid());
    }
    Ok(headers)
}

/// Orders the search index that stock rustdoc wrote. Loads and saves only named fragments inside the supplied columns.
/// Each fragment has a five-byte name. The reader checks every row reference before the caller publishes the root.
///
/// # Errors
///
/// An input is malformed, exceeds a size limit, or cannot be read or written.
pub fn canonicalize(
    root: &[u8],
    mut load: impl FnMut(&str, [u8; 5]) -> io::Result<Vec<u8>>,
    mut save: impl FnMut(&str, [u8; 5], &[u8]) -> io::Result<()>,
) -> io::Result<Index> {
    let headers = headers(root)?;
    let mut cells = |name: &str| headers[name].column.cells(|hash| load(name, hash));
    let names = cells("name")?;
    let paths = cells("path")?;
    let entries = cells("entry")?;
    if names.len() != paths.len() || names.len() != entries.len() {
        return Err(invalid());
    }
    let keys = paths
        .iter()
        .zip(&entries)
        .map(|(path, entry)| Ok((rows::path(path)?, rows::krate(entry, names.len())?)))
        .collect::<io::Result<Vec<_>>>()?;
    let mut order: Vec<usize> = (0..names.len()).collect();
    order.sort_by_key(|&i| {
        (
            names[i].len(),
            &names[i],
            keys[i].1.map(|k| &names[k]),
            keys[i].0.as_str(),
        )
    });
    if order.iter().enumerate().any(|(i, &old)| names[i] != names[old]) {
        return Err(invalid());
    }
    drop(keys);
    drop(names);
    let mut map = vec![0; order.len()];
    for (new, &old) in order.iter().enumerate() {
        map[old] = new;
    }
    let mut cached = [("path", paths), ("entry", entries)]
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let mut changes = Vec::new();
    let mut obsolete = Vec::new();
    for name in &COLUMNS[1..] {
        let name = *name;
        let old = match cached.remove(name) {
            Some(old) => old,
            None => cells(name)?,
        };
        let generic = name == "generic_inverted_index";
        if !generic && old.len() != order.len() {
            return Err(invalid());
        }
        let mut updated = Vec::with_capacity(old.len());
        let mut remaining = LIMIT;
        for i in 0..old.len() {
            let cell = &old[if generic { i } else { order[i] }];
            let value: Cell = if cell.is_empty() || matches!(name, "path" | "desc") {
                cell.clone()
            } else {
                Rc::from(rows::references(name, cell, &map)?)
            };
            remaining = remaining.checked_sub(value.len()).ok_or_else(invalid)?;
            updated.push(value);
        }
        let header = &headers[name];
        let (data, hashes) = column::encode(&updated, |hash, bytes| save(name, hash, bytes))?;
        let kept = hashes.into_iter().collect::<BTreeSet<Hash>>();
        let old = header.column.hashes.iter().copied().collect::<BTreeSet<_>>();
        obsolete.extend(old.difference(&kept).map(|&hash| (name.to_owned(), hash)));
        changes.push((header.range.clone(), data));
    }
    changes.sort_unstable_by_key(|(range, _)| range.start);
    let mut result = Vec::new();
    let mut last = 0;
    for (range, data) in changes {
        result.extend_from_slice(&root[last..range.start]);
        result.extend(data.bytes());
        last = range.end;
    }
    result.extend_from_slice(&root[last..]);
    Ok(Index { root: result, obsolete })
}
