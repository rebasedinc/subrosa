//! The module files of a crate: each child file that a `mod` declaration selects among the sources of its package.
//! The native formatter walks them as `cargo fmt` does, and native rules check the declarations of active scopes.

use std::path::{Path, PathBuf};

use rsc_syntax::{Element, Kind, NodeKind, SyntaxNode, SyntaxTree};

use crate::{
    diagnostic::Diagnostic,
    engine::Failure,
    sys::fs::{normal, slashed},
};

pub(super) fn failure(path: &Path, message: impl std::fmt::Display) -> Failure {
    vec![Diagnostic::error(
        "SR8102",
        format!("cannot check `{}` ({message})", slashed(path)),
    )]
}

/// Only a single literal can select a file without expansion. The parser already checked the delimiters.
fn location<'a>(item: SyntaxNode<'a>, source: &[u8], file: &Path) -> Result<Option<&'a Path>, Failure> {
    let mut path = None;
    for attr in item.child_nodes().filter(|node| node.kind() == NodeKind::Attribute) {
        let mut parts = attr.child_nodes();
        let Some(name) = parts.next() else { continue };
        let invalid = || failure(file, format!("cannot determine the module path at {:?}", attr.range()));
        match name.text() {
            b"cfg_attr" | b"r#cfg_attr" => {
                // A conditional attribute starts after a comma. A qualified rule can also end in `path`.
                let mut after_comma = false;
                for (kind, range) in attr.tokens() {
                    if matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)) {
                        continue;
                    }
                    if after_comma && matches!(&source[range], b"path" | b"r#path") {
                        return Err(invalid());
                    }
                    after_comma = kind == Kind::Punct(b',');
                }
            }
            b"path" | b"r#path" => {
                let Some(value) = parts.next().filter(|node| node.kind() == NodeKind::Literal) else {
                    return Err(invalid());
                };
                let text = str::from_utf8(value.text()).map_err(|_| invalid())?;
                let name = if let Some(raw) = text.strip_prefix('r') {
                    let (hashes, tail) = raw.split_once('"').ok_or_else(invalid)?;
                    tail.strip_suffix(hashes).and_then(|s| s.strip_suffix('"'))
                } else {
                    text.strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .filter(|s| !s.contains('\\'))
                };
                let name = name
                    .map(Path::new)
                    .filter(|p| p.is_relative() && !p.as_os_str().is_empty())
                    .ok_or_else(invalid)?;
                if path.replace(name).is_some() {
                    return Err(invalid());
                }
            }
            _ => {}
        }
    }
    Ok(path)
}

pub(super) fn module_dir(file: &Path, crate_root: bool) -> PathBuf {
    if crate_root || file.ends_with("mod.rs") {
        file.parent().unwrap_or_else(|| Path::new("")).to_owned()
    } else {
        file.with_extension("")
    }
}

pub(super) fn contains(sources: &[(String, PathBuf)], path: &Path) -> bool {
    let name = slashed(path);
    sources.binary_search_by(|(source, _)| source.cmp(&name)).is_ok()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Resolution {
    /// Keep each possible child. An unrelated broken tree cannot block a file selection.
    Discover,
    /// Require a unique captured source for every declaration in an active scope. Only native rules check.
    #[cfg(feature = "editor")]
    Check,
}

pub(super) fn module_name(item: SyntaxNode<'_>) -> Option<&str> {
    let mut words = item.children().filter_map(|element| match element {
        Element::Token(Kind::Keyword | Kind::Ident | Kind::RawIdent, range) => Some(&item.source()[range]),
        _ => None,
    });
    if words.find(|word| *word != b"unsafe") != Some(b"mod") {
        return None;
    }
    str::from_utf8(words.next()?).ok()
}

/// Declaration offset, source path and the directory for its ordinary children.
pub(super) type Children = Vec<(usize, PathBuf, PathBuf)>;

/// In a flat module file, ordinary children use the module directory. A path attribute uses the file directory.
/// Inside an inline module both use the directory selected by that module.
/// `contains` tells whether a file is a candidate, and takes whether a path attribute names it.
pub(super) fn children(
    tree: &SyntaxTree<'_>,
    file: &Path,
    base: PathBuf,
    contains: &impl Fn(&Path, bool) -> bool,
    resolution: Resolution,
) -> Result<Children, Failure> {
    let mut children = Vec::new();
    let mut bodies = vec![(tree.root(), base)];
    // Each inline body occurs once in the bounded syntax tree.
    while let Some((body, dir)) = bodies.pop() {
        let relative = if body.kind() == NodeKind::File {
            file.parent().unwrap_or_else(|| Path::new(""))
        } else {
            &dir
        };
        for item in body.child_nodes().filter(|node| node.kind() == NodeKind::Item) {
            let Some(name) = module_name(item) else { continue };
            let explicit = match location(item, tree.source(), file) {
                Ok(path) => path,
                // An unresolved path identifies no child. Report its error only when checking the declaring tree.
                Err(_) if resolution == Resolution::Discover => continue,
                Err(error) => return Err(error),
            };
            let child = match explicit {
                Some(path) => normal(&relative.join(path)),
                None => dir.join(name.strip_prefix("r#").unwrap_or(name)),
            };
            if !item.text().ends_with(b";") {
                bodies.push((item, child));
                continue;
            }
            let (path, base) = if explicit.is_some() {
                if !contains(&child, true) {
                    if resolution == Resolution::Discover {
                        continue;
                    }
                    return Err(failure(file, format!("`{}` is not a package source", slashed(&child))));
                }
                let base = child.parent().unwrap_or_else(|| Path::new("")).to_owned();
                (child, base)
            } else {
                let flat = child.with_extension("rs");
                let nested = child.join("mod.rs");
                match (contains(&flat, false), contains(&nested, false)) {
                    (true, false) => (flat, child),
                    (false, true) => (nested, child),
                    (false, false) if resolution == Resolution::Discover => continue,
                    (true, true) if resolution == Resolution::Discover => {
                        children.push((item.range().start, flat, child.clone()));
                        (nested, child)
                    }
                    _ => {
                        return Err(failure(
                            file,
                            format!(
                                "expected exactly one of `{}` and `{}`",
                                slashed(&flat),
                                slashed(&nested)
                            ),
                        ));
                    }
                }
            };
            children.push((item.range().start, path, base));
        }
    }
    Ok(children)
}

/// Each child file that a `mod` declaration of `tree` can select among the sources `sources` of its package, with its
/// declaration offset and the directory of its own children. `cargo fmt` formats each of them, also one behind `cfg`,
/// but none inside a module that rustfmt skips. A path attribute can name a file in the directory of another package. No
/// source shows whether that file or one of its children exists, so the caller reads each candidate.
pub(super) fn declared(
    tree: &SyntaxTree<'_>,
    file: &Path,
    base: PathBuf,
    sources: &[(String, PathBuf)],
) -> Result<Children, Failure> {
    let skipped: Vec<_> = (tree.root().descendants())
        .filter(|&item| item.kind() == NodeKind::Item && module_name(item).is_some() && skipped(item))
        .map(|item| item.range())
        .collect();
    let outside = !contains(sources, file);
    let candidate = |path: &Path, named| named || outside || contains(sources, path);
    let mut found = children(tree, file, base, &candidate, Resolution::Discover)?;
    found.retain(|(at, ..)| !skipped.iter().any(|range| range.contains(at)));
    Ok(found)
}

/// Whether rustfmt skips the module `item` with its files (`contains_skip`): `#[rustfmt::skip]`, `#[rustfmt_skip]`, or
/// either as the second and last argument of `cfg_attr`.
fn skipped(item: SyntaxNode<'_>) -> bool {
    let source = item.source();
    item.child_nodes()
        .filter(|node| node.kind() == NodeKind::Attribute)
        .any(|attr| {
            let words: Vec<&[u8]> = (attr.tokens())
                .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
                .map(|(_, range)| &source[range])
                .collect();
            let skip = |path: &[&[u8]]| matches!(path, [b"rustfmt", b":", b":", b"skip"] | [b"rustfmt_skip"]);
            match words.as_slice() {
                [b"#", b"[", path @ .., b"]"] if skip(path) => true,
                [b"#", b"[", b"cfg_attr", b"(", inner @ .., b")", b"]"] => {
                    let inner = inner.strip_suffix(&[b",".as_slice()]).unwrap_or(inner);
                    // Nested groups in the predicate hold their own commas.
                    let mut depth = 0usize;
                    let commas: Vec<usize> = (inner.iter().enumerate())
                        .filter_map(|(at, word)| {
                            match *word {
                                b"(" | b"[" | b"{" => depth += 1,
                                b")" | b"]" | b"}" => depth = depth.saturating_sub(1),
                                b"," if depth == 0 => return Some(at),
                                _ => {}
                            }
                            None
                        })
                        .collect();
                    matches!(commas.as_slice(), [at] if skip(&inner[at + 1..]))
                }
                _ => false,
            }
        })
}
