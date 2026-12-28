//! The module files of a crate: each child file that a `mod` declaration selects among the sources of its package.
//! The native formatter walks them as `cargo fmt` does, and native rules check the declarations of active scopes.
//! `sr fix` walks them to find a test crate that can be a module.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use rsc_syntax::{Element, Kind, NodeKind, SyntaxNode, SyntaxTree};

use super::{Edition, RustSources, syntax};
use crate::{
    diagnostic::Diagnostic,
    engine::{Failure, Reads},
    sys::fs::{normal, slashed},
};

pub(super) fn failure(path: &Path, message: impl std::fmt::Display) -> Failure {
    vec![Diagnostic::error(
        "SR8102",
        format!("cannot check `{}` ({message})", slashed(path)),
    )]
}

/// The words of a node, without its spaces and comments.
fn words<'a>(node: SyntaxNode<'a>) -> Vec<&'a [u8]> {
    let source = node.source();
    (node.tokens())
        .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
        .map(|(_, range)| &source[range])
        .collect()
}

/// The relative path in a string literal without an escape. No other literal selects a file without expansion.
fn literal(text: &[u8]) -> Option<&Path> {
    let text = str::from_utf8(text).ok()?;
    let name = if let Some(raw) = text.strip_prefix('r') {
        let (hashes, tail) = raw.split_once('"')?;
        tail.strip_suffix(hashes)?.strip_suffix('"')?
    } else {
        (text.strip_prefix('"')?.strip_suffix('"')).filter(|name| !name.contains('\\'))?
    };
    Some(Path::new(name)).filter(|path| path.is_relative() && !path.as_os_str().is_empty())
}

/// Each path that a `cfg_attr` can give its module. A conditional attribute starts after a comma. A qualified rule can
/// also end in `path`.
fn conditional<'a>(attr: SyntaxNode<'a>) -> Vec<Option<&'a Path>> {
    let name = attr.child_nodes().next().map(|name| name.text());
    if !matches!(name, Some(b"cfg_attr" | b"r#cfg_attr")) {
        return Vec::new();
    }
    (words(attr).windows(4))
        .filter_map(|four| match four {
            [b",", b"path" | b"r#path", _, value] => Some(literal(value)),
            _ => None,
        })
        .collect()
}

/// The path that an attribute of `item` selects in each configuration. The parser already checked the delimiters.
fn location<'a>(item: SyntaxNode<'a>, file: &Path) -> Result<Option<&'a Path>, Failure> {
    let mut path = None;
    for attr in item.child_nodes().filter(|node| node.kind() == NodeKind::Attribute) {
        let mut parts = attr.child_nodes();
        let Some(name) = parts.next() else { continue };
        let invalid = || failure(file, format!("cannot determine the module path at {:?}", attr.range()));
        if !conditional(attr).is_empty() {
            return Err(invalid());
        }
        if matches!(name.text(), b"path" | b"r#path") {
            let value = parts.next().filter(|node| node.kind() == NodeKind::Literal);
            let name = value.and_then(|node| literal(node.text())).ok_or_else(invalid)?;
            if path.replace(name).is_some() {
                return Err(invalid());
            }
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
    /// Keep each file that rustfmt formats: each path of a `cfg_attr` beside the ordinary file, and the modules in each
    /// branch of `cfg_if!` and `cfg_select!`, but no file of a module that rustfmt skips.
    Format,
    /// Keep each possible child. An unrelated broken tree cannot block a file selection.
    #[cfg(feature = "editor")]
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
    let discover = match resolution {
        Resolution::Format => true,
        #[cfg(feature = "editor")]
        other => other == Resolution::Discover,
    };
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
            if resolution == Resolution::Format {
                for branch in branches(item).filter_map(|group| tree.parse_items(group)) {
                    // A branch stands in the directory of its call.
                    let here = relative.join("mod.rs");
                    children.extend(self::children(&branch, &here, dir.clone(), contains, resolution)?);
                }
            }
            let Some(name) = module_name(item) else { continue };
            if resolution == Resolution::Format && skipped(item) {
                continue;
            }
            let explicit = match location(item, file) {
                Ok(path) => path,
                Err(_) if resolution == Resolution::Format => None,
                // An unresolved path identifies no child. Report its error only when checking the declaring tree.
                Err(_) if discover => continue,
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
            if resolution == Resolution::Format {
                for path in item.child_nodes().flat_map(conditional).flatten() {
                    let child = normal(&relative.join(path));
                    let base = child.parent().unwrap_or_else(|| Path::new("")).to_owned();
                    children.push((item.range().start, child, base));
                }
            }
            let (path, base) = if explicit.is_some() {
                if !contains(&child, true) {
                    if discover {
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
                    (false, false) if discover => continue,
                    (true, true) if discover => {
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
/// declaration offset and the directory of its own children. `cargo fmt` formats each of them, also one behind `cfg`. A
/// path attribute can name a file in the directory of another package. No source shows whether that file or one of its
/// children exists, so the caller reads each candidate.
pub(super) fn declared(
    tree: &SyntaxTree<'_>,
    file: &Path,
    base: PathBuf,
    sources: &[(String, PathBuf)],
) -> Result<Children, Failure> {
    let outside = !contains(sources, file);
    let candidate = |path: &Path, named| named || outside || contains(sources, path);
    children(tree, file, base, &candidate, Resolution::Format)
}

/// The words that tie a source to its own program: a path or a name of the crate root, an item that a program holds one
/// time or that serves the whole program, and the name of a test or of its module.
const OWN: &[&str] = &[
    " crate : : ",
    " extern crate ",
    " global_allocator ",
    " no_mangle ",
    " export_name ",
    " link_section ",
    " ctor ",
    " dtor ",
    " distributed_slice ",
    " inventory ",
    " module_path ",
    " type_name",
    " current ( ) . name ",
    " \"--exact\" ",
];

/// The sources of the crate with the root `file` in the package at `dir`, when it does the same as a module of another
/// crate. Its root then has no `main` and no attribute that only a crate takes. Each source that its `mod` declarations
/// select holds no word of [`OWN`] and no snapshot in a file, whose name comes from the path of the module.
pub(crate) async fn mergeable(
    reads: &mut impl Reads,
    (dir, file): (&Path, &Path),
    edition: Edition,
) -> Result<Option<BTreeSet<PathBuf>>, Failure> {
    let sources = reads.get::<RustSources>(&dir.to_path_buf()).await?;
    let mut waiting = vec![(file.to_owned(), module_dir(file, true))];
    let mut seen = BTreeSet::new();
    while let Some((path, base)) = waiting.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        let Some(source) = reads.read(&normal(&dir.join(&path))).await? else {
            continue;
        };
        let tree = rsc_syntax::parse(&source, syntax(edition));
        let text = format!(" {} ", String::from_utf8_lossy(&words(tree.root()).join(&b' ')));
        let main = || text.contains(" fn main ") || tree.root().child_nodes().any(for_crate);
        // An inline snapshot, such as `@"text"`, has no file.
        let mut snapshots = text.split("snapshot ! ").skip(1);
        if OWN.iter().any(|words| text.contains(words))
            || snapshots.any(|call| !call.contains(" @ "))
            || path == file && main()
        {
            return Ok(None);
        }
        let children = declared(&tree, &path, base, &sources)?;
        waiting.extend(children.into_iter().map(|(_, path, base)| (path, base)));
    }
    Ok(Some(seen))
}

/// Whether `node` of a crate root is an attribute that no module takes.
fn for_crate(node: SyntaxNode<'_>) -> bool {
    node.kind() == NodeKind::Attribute
        && !matches!(
            words(node).get(3),
            None | Some(&(b"allow" | b"warn" | b"deny" | b"forbid" | b"expect" | b"cfg" | b"doc"))
        )
}

/// The braces of each branch when `item` calls `cfg_if!` or `cfg_select!`.
fn branches<'a>(item: SyntaxNode<'a>) -> impl Iterator<Item = SyntaxNode<'a>> {
    let mut nodes = item.child_nodes().filter(|node| node.kind() != NodeKind::Attribute);
    let call = nodes.next().is_some_and(|path| {
        let name = path.text().rsplit(|byte| *byte == b':').next();
        path.kind() == NodeKind::Path && matches!(name, Some(b"cfg_if" | b"cfg_select"))
    });
    let input = nodes.next().filter(|node| call && node.kind() == NodeKind::TokenTree);
    (input.into_iter().flat_map(SyntaxNode::child_nodes)).filter(|group| group.text().starts_with(b"{"))
}

/// Whether rustfmt skips the module `item` with its files (`contains_skip`): `#[rustfmt::skip]`, `#[rustfmt_skip]`, or
/// either as the second and last argument of `cfg_attr`.
fn skipped(item: SyntaxNode<'_>) -> bool {
    item.child_nodes()
        .filter(|node| node.kind() == NodeKind::Attribute)
        .any(|attr| {
            let words = words(attr);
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
