//! The comparison of two files that two runs of one action wrote. A compile names its output directory, its incremental
//! slot, and its objects in some files, and each run has names of its own. A linker then digests the file with those
//! names in it.

use std::{collections::BTreeMap, io::Cursor};

use super::archive::{digests, members, split_id, suffix_at};

/// The names that two runs give their own directories: that of the first run, and that of the second in one length.
pub type Names = Vec<(Vec<u8>, Vec<u8>)>;

/// The first byte that differs between `first` and `second` and that no name of a run explains: a name of `names`, or
/// the invocation suffix of an object. A digest of a linked file can differ only beside such a name. The files beside
/// a program, such as its debug symbols, name it by that digest, so `names` takes the digest too.
pub fn difference(first: &[u8], second: &[u8], names: &mut Names) -> Option<usize> {
    let length = first.len().min(second.len());
    if first.len() != second.len() {
        return Some(mismatch(&first[..length], &second[..length], 0).unwrap_or(length));
    }
    let (digests, known) = (digests(first), names.len());
    let (mut at, mut named, mut digested) = (0, false, None);
    while let Some(place) = mismatch(first, second, at) {
        if let Some(end) = name(first, second, place, &names[..known]) {
            (at, named) = (end, true);
            continue;
        }
        let Some(digest) = digests.iter().find(|digest| digest.contains(&place)) else {
            return Some(place);
        };
        digested.get_or_insert(place);
        at = digest.end.min(length);
        // A signature holds one digest for each page, and no other file names it.
        if digest.len() <= 32 {
            names.push((first[digest.start..at].to_vec(), second[digest.start..at].to_vec()));
        }
    }
    digested.filter(|_| !named)
}

/// The [`difference`] of the library archives `first` and `second` outside their metadata.
#[must_use]
pub fn objects(first: &[u8], second: &[u8], names: &mut Names) -> Option<usize> {
    let members = |data: &[u8]| {
        let (mut members, _) = members(&mut Cursor::new(data)).ok()?;
        members.retain(|member| member.name != b"lib.rmeta");
        Some(members)
    };
    let [Some(one), Some(two)] = [first, second].map(members) else {
        return Some(0);
    };
    if one.len() != two.len() {
        return Some(0);
    }
    one.iter().zip(&two).find_map(|(one, two)| {
        let at = match one.name == two.name {
            true => difference(&first[one.body.clone()], &second[two.body.clone()], names)?,
            false => 0,
        };
        Some(one.body.start + at)
    })
}

/// The first file of `sources` whose digest in the library metadata `first` is not its digest in `second`, the metadata
/// of a second run that read an equal text. With it, the two digests of each such file, for `names`. An incremental
/// compile keeps the metadata of its last session while no item of the crate changed. So after an edit of a comment,
/// `first` still describes the text before that edit: its digest, its length, and its lines. An object for Windows holds
/// the digest too.
#[must_use]
pub fn kept<'a>(first: &[u8], second: &[u8], sources: &[&'a str]) -> Option<(&'a str, Names)> {
    let [first, second] = [first, second].map(|data| described(data, sources));
    let mut earlier = (first.into_iter())
        .filter_map(|(source, digest)| Some((source, digest, *second.get(source)?)))
        .filter(|(_, digest, now)| digest != now)
        .peekable();
    let (source, ..) = *earlier.peek()?;
    let digests = earlier.map(|(_, digest, now)| (digest.to_vec(), now.to_vec()));
    Some((source, digests.collect()))
}

/// The digest of each file of `sources` in the library metadata `data`. rustc writes the path of a file, the end mark of
/// a string, the kind of the digest, its length, and its 32 bytes. From 1.94, the scopes of the path come before the
/// kind.
fn described<'a, 'd>(data: &'d [u8], sources: &[&'a str]) -> BTreeMap<&'a str, &'d [u8]> {
    let ends = |path: &[u8], source: &str| {
        let slash = |&byte: &u8| if byte == b'\\' { b'/' } else { byte };
        (path.len().checked_sub(source.len())).is_some_and(|from| path[from..].iter().map(slash).eq(source.bytes()))
    };
    let described = (0..data.len()).filter_map(|at| {
        let digest = match data[at..] {
            [0xc1, 0..=3, 32, ..] => at + 3,
            [0xc1, _, 0..=3, 32, ..] => at + 4,
            _ => return None,
        };
        let source = sources.iter().find(|source| ends(&data[..at], source))?;
        Some((*source, data.get(digest..digest + 32)?))
    });
    described.collect()
}

/// The IDs of the split debug files `first` and `second`, for `names`. Each object names such a file by its ID, and the
/// ID follows the file name, which differs in each run.
#[must_use]
pub fn split(first: &[u8], second: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let id = |data: &[u8]| data.get(split_id(data)?).map(<[u8]>::to_vec);
    id(first).zip(id(second))
}

/// Whether the names of a run can change any byte of the file `data`, so no rule here covers it. A Windows linker
/// digests the names into the program and its PDB. A Linux linker sorts the name of each split debug file among the
/// strings of the program. A file with split debug files in it names the IDs of them, which `names` must hold.
#[must_use]
pub fn opaque(data: &[u8], names: &Names) -> bool {
    match data {
        [b'M', b'Z', ..] => true,
        // An executable file or a shared library.
        [0x7f, b'E', b'L', b'F', ..] if matches!(data.get(16), Some(2 | 3)) => holds(data, b".dwo\0"),
        _ => {
            // The name of a directory is longer than an ID.
            let known = names.iter().any(|(id, _)| id.len() == 8);
            data.starts_with(b"Microsoft C/C++ MSF") || !known && holds(data, b".debug_info.dwo\0")
        }
    }
}

/// Whether `data` holds `wanted`, which is not empty.
#[must_use]
pub(crate) fn holds(data: &[u8], wanted: &[u8]) -> bool {
    data.windows(wanted.len()).any(|at| at == wanted)
}

/// The file name `name` with zeros for its invocation suffix.
#[must_use]
pub fn stable(name: &str) -> String {
    let mut stable = name.to_owned();
    let last = name.find(".rcgu.").and_then(|end| end.checked_sub(1));
    if let Some(suffix) = last.and_then(|last| suffix_at(name.as_bytes(), last)) {
        stable.replace_range(suffix, "0000000");
    }
    stable
}

/// The end of the name that both files hold at `place`.
fn name(first: &[u8], second: &[u8], place: usize, names: &[(Vec<u8>, Vec<u8>)]) -> Option<usize> {
    let directory = names.iter().find_map(|(one, two)| {
        let from = ((place + 1).saturating_sub(one.len())..=place)
            .find(|&from| first[from..].starts_with(one) && second[from..].starts_with(two))?;
        Some(from + one.len())
    });
    directory.or_else(|| {
        let suffix = suffix_at(first, place)?;
        (suffix_at(second, place)? == suffix).then_some(suffix.end)
    })
}

/// The first place from `at` where `first` and `second`, of one length, hold another byte.
fn mismatch(first: &[u8], second: &[u8], at: usize) -> Option<usize> {
    const BLOCK: usize = 4096;
    let block = (at..first.len()).step_by(BLOCK).find(|&from| {
        let to = first.len().min(from + BLOCK);
        first[from..to] != second[from..to]
    })?;
    (block..first.len()).find(|&at| first[at] != second[at])
}

#[cfg(test)]
mod tests;
