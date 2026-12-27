//! Fuzz target of the pattern language of `include` and `exclude`, with a matcher by dynamic programming as the oracle.
//! The first byte 0xFF separates a line of a `.gitignore` from a path. UTF-8 never contains this byte. Parsing never
//! panics. A line takes the path exactly when the oracle does, which reads each line with no class. The lines that give
//! back what a line takes leave nothing of it.

#![no_main]

use subrosa::format::gitignore::{Pattern, expanded, given_back, takes};

fn run(data: &[u8]) {
    let (line, path) = data.split_at(data.iter().position(|&byte| byte == 0xff).unwrap_or(data.len()));
    let (Ok(line), Ok(path)) = (
        std::str::from_utf8(line),
        std::str::from_utf8(path.get(1..).unwrap_or_default()),
    ) else {
        return;
    };
    for (text, pattern) in expanded(line).unwrap_or_default() {
        assert_eq!(Pattern::parse(&text), Ok(Some(pattern)), "{line:?} gives {text:?}");
    }
    let Ok(Some(pattern)) = Pattern::parse(line) else {
        return;
    };
    if path.split('/').any(|name| matches!(name, "" | "." | "..")) {
        return;
    }
    let taken = takes(std::slice::from_ref(&pattern), path, false);
    if taken == Some(true) {
        let back: Vec<Pattern> = given_back(line)
            .iter()
            .map(|line| {
                Pattern::parse(line)
                    .expect("the line parsed")
                    .expect("the line has a name")
            })
            .collect();
        let list = [vec![pattern], back].concat();
        assert_eq!(takes(&list, path, false), Some(false), "{line:?} {path:?}");
    }
    // The oracle reads no class, no space at the end, and no `/` behind a `\`.
    if line.contains('[') || line.ends_with(' ') || line.contains("\\/") {
        return;
    }
    assert_eq!(taken, oracle(line, path), "{line:?} {path:?}");
}

/// What `line` says about the file `path`: it matches the path, or a directory above it. The directory of the list has
/// the empty name.
fn oracle(line: &str, path: &str) -> Option<bool> {
    let text = line.strip_prefix('!').unwrap_or(line);
    let name = text.strip_suffix('/').unwrap_or(text);
    let wanted: Vec<&str> = name.strip_prefix('/').unwrap_or(name).split('/').collect();
    let given: Vec<&str> = path.split('/').collect();
    let matched = (0..=given.len()).any(|end| {
        let start = if name.contains('/') { 0 } else { end.saturating_sub(1) };
        let place = if end == 0 { &[""][..] } else { &given[start..end] };
        (end < given.len() || text == name) && names(&wanted, place)
    });
    matched.then_some(text == line)
}

/// Whether the names `wanted` match all names of `path`, where a name of more than one `*` stands for each number of
/// names, and as the last one for one name or more. `taken[j]` says whether the names so far match the first `j` names.
fn names(wanted: &[&str], path: &[&str]) -> bool {
    let mut taken = vec![false; path.len() + 1];
    taken[0] = true;
    for (at, name) in wanted.iter().enumerate() {
        let many = name.len() > 1 && name.bytes().all(|byte| byte == b'*');
        let mut next = vec![false; path.len() + 1];
        let mut any = false;
        for end in 0..=path.len() {
            let before = any;
            any |= taken[end];
            next[end] = match many {
                true if at + 1 == wanted.len() => before,
                true => any,
                false => end > 0 && taken[end - 1] && matches(name.as_bytes(), path[end - 1].as_bytes()),
            };
        }
        taken = next;
    }
    taken[path.len()]
}

/// Whether the name `wanted` matches the whole of `name`, where `*` stands for any bytes, `?` for one byte, and a `\`
/// takes the byte behind it as it is.
fn matches(mut wanted: &[u8], name: &[u8]) -> bool {
    let mut taken = vec![false; name.len() + 1];
    taken[0] = true;
    while let [first, rest @ ..] = wanted {
        let (byte, plain, rest) = match (first, rest) {
            (b'\\', [byte, rest @ ..]) => (byte, true, rest),
            _ => (first, false, rest),
        };
        let mut next = vec![false; name.len() + 1];
        let mut any = false;
        for end in 0..=name.len() {
            next[end] = match byte {
                b'*' if !plain => {
                    any |= taken[end];
                    any
                }
                _ => end > 0 && taken[end - 1] && ((*byte == b'?' && !plain) || name[end - 1] == *byte),
            };
        }
        (taken, wanted) = (next, rest);
    }
    taken[name.len()]
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
