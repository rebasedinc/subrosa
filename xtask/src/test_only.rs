//! The public items of the library that only tests name.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use subrosa::{
    format::rustc::{Token, tokens},
    model::hash::FastMap,
};

use crate::run::{named, read, root};

/// The words that come directly before the name of an item, after `pub`.
const KINDS: [&str; 9] = [
    "fn", "const", "static", "mut", "struct", "enum", "trait", "type", "union",
];

/// Each `pub` item of `src/` has a name that production code holds outside the definitions of that name: `src/` or
/// `registry/src/`, without their tests. An item with no such name serves only tests, fuzz targets, or benches, which
/// must reach code through production entry points. The library is `pub`, so rustc reports no such item.
///
/// The check compares names, not paths. It does not find an item whose name another production token also holds.
pub(crate) fn check() -> Result<(), String> {
    eprintln!("── items that only tests name");
    let mut sources = Vec::new();
    for (dir, library) in [("src", true), ("registry/src", false)] {
        let mut paths = Vec::new();
        files(&root().join(dir), &mut paths)?;
        for path in paths {
            let text = read(&path)?;
            sources.push((path, library, text));
        }
    }
    let (mut named, mut items) = (FastMap::<&str, usize>::default(), Vec::new());
    for (path, library, text) in &sources {
        let tokens = tokens(text).ok_or_else(|| format!("{}: a lexical error", path.display()))?;
        let mut at = 0;
        while at < tokens.len() {
            if let Some(item) = gated(&tokens, at) {
                at = item;
                continue;
            }
            if let (Token::Name(name), start) = tokens[at] {
                *named.entry(name).or_default() += 1;
                if *library
                    && name == "pub"
                    && let Some(item) = item(&tokens[at + 1..])
                {
                    items.push((item, path, text, start));
                }
            }
            at += 1;
        }
    }
    let mut defined = FastMap::<&str, usize>::default();
    for (name, ..) in &items {
        *defined.entry(name).or_default() += 1;
    }
    let found: Vec<String> = (items.iter())
        .filter(|(name, ..)| named.get(name) == defined.get(name))
        .map(|(name, path, text, start)| {
            let line = text.get(..*start).unwrap_or_default().matches('\n').count() + 1;
            format!("{}:{line}: `{name}`", path.display())
        })
        .collect();
    if found.is_empty() {
        return Ok(());
    }
    Err(format!(
        "only tests name these public items:\n{}\nremove each one, or move it into the tests that name it",
        found.join("\n")
    ))
}

/// Appends each Rust source below `dir` that holds no tests: no `tests.rs`, and no file of a directory `tests`.
fn files(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries = (fs::read_dir(dir).map_err(named(dir))?)
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()
        .map_err(named(dir))?;
    entries.sort_unstable();
    for path in entries {
        if path.file_stem().is_some_and(|stem| stem == "tests") {
            continue;
        }
        if path.is_dir() {
            files(&path, found)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
    Ok(())
}

/// The index after the item that the attribute at `at` gates, when the attribute is a `cfg` that names `test`. The
/// item ends at its `;`, or at the `}` that closes its body.
fn gated(tokens: &[(Token<'_>, usize)], at: usize) -> Option<usize> {
    let [
        (Token::Mark('#'), _),
        (Token::Mark('['), _),
        (Token::Name("cfg"), _),
        condition @ ..,
    ] = &tokens[at..]
    else {
        return None;
    };
    let close = condition.iter().position(|&(token, _)| token == Token::Mark(']'))?;
    if !condition[..close]
        .iter()
        .any(|&(token, _)| token == Token::Name("test"))
    {
        return None;
    }
    let item = at + 3 + close + 1;
    let mut depth = 0_usize;
    for (offset, &(token, _)) in tokens[item..].iter().enumerate() {
        match token {
            Token::Mark('{' | '(' | '[') => depth += 1,
            Token::Mark(';') if depth == 0 => return Some(item + offset + 1),
            Token::Mark('}' | ')' | ']') => {
                depth = depth.saturating_sub(1);
                if depth == 0 && token == Token::Mark('}') {
                    return Some(item + offset + 1);
                }
            }
            _ => {}
        }
    }
    Some(tokens.len())
}

/// The name of the item that `after`, the tokens after a `pub`, start: a function, a constant, a static, or a type.
/// `None` for a field, a module, a `use`, and a `pub` with a path.
fn item<'a>(after: &[(Token<'a>, usize)]) -> Option<&'a str> {
    let names: Vec<&str> = (after.iter())
        .take_while(|(token, _)| !matches!(token, Token::Mark(_)))
        .filter_map(|&(token, _)| match token {
            Token::Name(name) => Some(name),
            _ => None,
        })
        .collect();
    match names[..] {
        [.., kind, name] if KINDS.contains(&kind) => Some(name),
        _ => None,
    }
}
