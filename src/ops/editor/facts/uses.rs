//! The `use` items of a text, and the insertions that add an import to them. The granularity, the groups and the order
//! are those of rust-analyzer. An insertion never replaces text, and `sr fmt` makes the final layout.

use std::ops::Range;

use rsc_syntax::{Doc, Element, Kind, NodeKind, SyntaxNode, SyntaxTree};

use super::edit::head;

/// The most lists of a `use` item inside one another.
const DEPTH: usize = 32;

/// A part of a `use` item: a path, and what ends it.
struct Tree<'t> {
    range: Range<usize>,
    /// Each name of the path with its first byte.
    path: Vec<(&'t str, usize)>,
    end: End<'t>,
}

enum End<'t> {
    /// The last name of the path.
    Name,
    /// This name after `as`.
    Alias(&'t str),
    Glob,
    List(Vec<Tree<'t>>),
}

/// How the `use` items of a scope hold their imports.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    /// One item for each crate.
    Crate,
    /// One item for each module.
    Module,
    /// One item for each import.
    Item,
}

/// A `use` item: its range, its attributes and visibility, its visibility alone, and its tree.
struct Use<'t> {
    range: Range<usize>,
    head: &'t str,
    visibility: &'t str,
    tree: Tree<'t>,
}

/// The `use` items of a file or of an inline module, without those of its blocks and inner modules.
pub(super) struct Uses<'t> {
    text: &'t str,
    scope: SyntaxNode<'t>,
    items: Vec<Use<'t>>,
    style: Style,
}

/// The place of a name in the order of imports: `self`, `super`, `crate`, then the other names.
fn order(name: &str) -> (u8, &str) {
    match name {
        "self" => (0, ""),
        "super" => (1, ""),
        "crate" => (2, ""),
        name => (3, name.strip_prefix("r#").unwrap_or(name)),
    }
}

/// The group of an import whose path starts with `first`: the standard library, the other crates, then this crate.
fn group(first: &str) -> u8 {
    match first {
        "std" | "core" | "alloc" => 0,
        "crate" => 2,
        "self" => 3,
        "super" => 4,
        _ => 1,
    }
}

impl<'t> Tree<'t> {
    /// Reads the tree that starts at the word `at` of a `use` item.
    fn read(words: &[(&'t str, Range<usize>)], at: &mut usize, depth: usize) -> Option<Self> {
        let start = words.get(*at)?.1.start;
        let mut path = Vec::new();
        let end = loop {
            let (word, range) = words.get(*at)?;
            *at += 1;
            match *word {
                "{" if depth < DEPTH => {
                    let mut list = Vec::new();
                    while words.get(*at)?.0 != "}" {
                        list.push(Self::read(words, at, depth + 1)?);
                        *at += usize::from(words.get(*at)?.0 == ",");
                    }
                    *at += 1;
                    break End::List(list);
                }
                "*" => break End::Glob,
                "{" | "}" | "," | ":" => return None,
                name => path.push((name, range.start)),
            }
            match words.get(*at..).unwrap_or_default() {
                [(":", _), (":", _), ..] => *at += 2,
                [("as", _), (alias, _), ..] => {
                    *at += 2;
                    break End::Alias(alias);
                }
                _ => break End::Name,
            }
        };
        let last = words.get(at.checked_sub(1)?)?;
        Some(Self {
            range: start..last.1.end,
            path,
            end,
        })
    }

    /// The place of the tree in the order of imports. A path comes before the longer paths and the lists below it.
    fn key(&self) -> Vec<(u8, &'t str)> {
        let end = match self.end {
            End::Name => None,
            End::Alias(_) => Some((4, "")),
            End::Glob => Some((5, "")),
            End::List(_) => Some((6, "")),
        };
        self.path.iter().map(|&(name, _)| order(name)).chain(end).collect()
    }

    /// Whether the tree binds `name` by its name, or can bind it by a glob import. `module` is the name before it.
    fn binds(&self, name: &str, module: &str) -> (bool, bool) {
        let last = self.path.last().map_or(module, |&(last, _)| last);
        let same = |bound: &str| bound.strip_prefix("r#").unwrap_or(bound) == name;
        match &self.end {
            End::Name if last == "self" => (same(module), false),
            End::Name => (same(last), false),
            End::Alias(alias) => (same(alias), false),
            End::Glob => (false, true),
            End::List(list) => (list.iter().map(|tree| tree.binds(name, last)))
                .fold((false, false), |found, next| (found.0 | next.0, found.1 | next.1)),
        }
    }

    /// Whether a path of the tree starts with `first`.
    fn holds(&self, first: &str) -> bool {
        match (self.path.first(), &self.end) {
            (Some(&(own, _)), _) => order(own) == order(first),
            (None, End::List(list)) => list.iter().any(|tree| tree.holds(first)),
            (None, End::Name | End::Alias(_) | End::Glob) => false,
        }
    }

    /// Adds the path of each import with `as _` to `found`, below the path `above`.
    fn unnamed(&self, above: &[&'t str], found: &mut Vec<Vec<&'t str>>) {
        let own = self.path.iter().map(|&(name, _)| name);
        let path: Vec<_> = above.iter().copied().chain(own).collect();
        match &self.end {
            End::Alias("_") => found.push(path),
            End::List(list) => list.iter().for_each(|tree| tree.unnamed(&path, found)),
            End::Name | End::Alias(_) | End::Glob => {}
        }
    }

    /// The insertions that add the import `path` to the tree, or `None` when they cannot share one item. A `module` style
    /// tree holds only names of one module.
    fn join(&self, path: &[&str], module: bool) -> Option<Vec<(usize, String)>> {
        let same = (self.path.iter().zip(path))
            .take_while(|&(own, new)| order(own.0) == order(new))
            .count();
        let (old, new) = (self.path.get(same..)?, path.get(same..)?);
        if same == 0 && !self.path.is_empty() || module && new.len() > 1 {
            return None;
        }
        let key: Vec<_> = new.iter().map(|name| order(name)).collect();
        let added = if new.is_empty() {
            "self".to_owned()
        } else {
            new.join("::")
        };
        let end = self.range.end;
        if let Some(&(first, start)) = old.first() {
            if module && (old.len() > 1 || matches!(self.end, End::List(_))) {
                return None;
            }
            // The path splits into a list with its old end and the new one.
            return Some(if new.first().is_none_or(|name| order(name) < order(first)) {
                vec![(start, format!("{{{added}, ")), (end, "}".to_owned())]
            } else {
                vec![(start, "{".to_owned()), (end, format!(", {added}}}"))]
            });
        }
        match &self.end {
            End::Name if new.is_empty() => Some(Vec::new()),
            End::Name if !module => Some(vec![(end, format!("::{{self, {added}}}"))]),
            End::List(list) => {
                if module && (list.iter()).any(|tree| tree.path.len() > 1 || matches!(tree.end, End::List(_))) {
                    return None;
                }
                let beside =
                    (list.iter()).filter(|tree| tree.path.first().map(|name| order(name.0)) == key.first().copied());
                let joined = beside.filter_map(|tree| tree.join(new, module)).next();
                let next = list.iter().find(|tree| tree.key() > key);
                Some(joined.unwrap_or_else(|| match (next, list.last()) {
                    (Some(next), _) => vec![(next.range.start, format!("{added}, "))],
                    (None, Some(last)) => vec![(last.range.end, format!(", {added}"))],
                    (None, None) => vec![(end - 1, added)],
                }))
            }
            End::Name | End::Alias(_) | End::Glob => None,
        }
    }
}

/// The style of `items`, as rust-analyzer guesses it from each item and the item after it.
fn style(items: &[Use<'_>]) -> Style {
    let list = |item: &Use<'_>| matches!(item.tree.end, End::List(_));
    let mut style = Style::Crate;
    for (index, item) in items.iter().enumerate() {
        if let End::List(list) = &item.tree.end {
            style = Style::Crate;
            if list.iter().any(|tree| matches!(tree.end, End::List(_))) {
                return style;
            }
        }
        let Some(next) = items.get(index + 1).filter(|next| next.head == item.head) else {
            continue;
        };
        let (own, other) = (&item.tree.path, &next.tree.path);
        let same = own
            .iter()
            .zip(other)
            .take_while(|(own, other)| own.0 == other.0)
            .count();
        if same > 0 && (list(item) || list(next)) {
            return Style::Module;
        }
        if same > 0 && own.len() == same + 1 && other.len() == same + 1 {
            return Style::Item;
        }
        if same > 0 {
            style = Style::Module;
        }
    }
    style
}

impl<'t> Uses<'t> {
    /// The `use` items of the innermost inline module of `tree` that holds byte `at`, or of the file. `text` is its source.
    pub(super) fn of(tree: &'t SyntaxTree<'_>, text: &'t str, at: usize) -> Self {
        let modules = (tree.root().descendants()).filter(|node| {
            let range = node.range();
            node.kind() == NodeKind::Item && range.start < at && at < range.end && head(*node).0 == b"mod"
        });
        // The innermost module comes last.
        let scope = modules.last().unwrap_or_else(|| tree.root());
        let items: Vec<_> = (scope.child_nodes())
            .filter(|node| node.kind() == NodeKind::Item && head(*node).0 == b"use")
            .filter_map(|item| {
                let visibility = item.child_nodes().find(|node| node.kind() == NodeKind::Visibility);
                let words: Vec<_> = (item.children())
                    .filter_map(|child| match child {
                        Element::Token(Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_), _)
                        | Element::Node(_) => None,
                        Element::Token(_, range) => Some((text.get(range.clone())?, range)),
                    })
                    .skip_while(|(word, _)| *word != "use")
                    .collect();
                Some(Use {
                    range: item.range(),
                    head: text.get(item.range().start..words.first()?.1.start)?.trim(),
                    visibility: visibility.map_or("", |node| text.get(node.range()).unwrap_or_default()),
                    tree: Tree::read(&words, &mut 1, 0)?,
                })
            })
            .collect();
        Self {
            text,
            scope,
            style: style(&items),
            items,
        }
    }

    /// The visibility of each item that binds `name`, and of each item that can bind it by a glob import.
    pub(super) fn visibilities(&self, name: &str) -> [Vec<&'t str>; 2] {
        let mut found = [Vec::new(), Vec::new()];
        for item in &self.items {
            let (named, glob) = item.tree.binds(name, "");
            found[0].extend(named.then_some(item.visibility));
            found[1].extend(glob.then_some(item.visibility));
        }
        found
    }

    /// The path of each import with `as _`, which binds no name.
    pub(super) fn unnamed(&self) -> Vec<Vec<&'t str>> {
        let mut found = Vec::new();
        for item in &self.items {
            item.tree.unnamed(&[], &mut found);
        }
        found
    }

    /// The insertions that import `path`, in the order of their places. None for a path that an item imports already. An
    /// item with the first name of `path` takes it before a group of more than one crate.
    pub(super) fn add(&self, path: &[&str]) -> Vec<(usize, String)> {
        let plain = (self.items.iter()).filter(|item| item.head.is_empty() && self.style != Style::Item);
        let mut plain: Vec<_> = plain.collect();
        plain.sort_by_key(|item| !path.first().is_some_and(|first| item.tree.holds(first)));
        (plain.iter())
            .find_map(|item| item.tree.join(path, self.style == Style::Module))
            .unwrap_or_else(|| vec![self.item(path)])
    }

    /// The new item of `path`: in the first items of its group, before the first one that comes after it. A group that has
    /// no item yet goes before the next group, or after the last item, with an empty line between them.
    fn item(&self, path: &[&str]) -> (usize, String) {
        let line = format!("use {};", path.join("::"));
        let key: Vec<_> = path.iter().map(|name| order(name)).collect();
        let own = path.first().map_or(1, |first| group(first));
        let of = |item: &&Use<'_>| item.tree.path.first().map_or(1, |first| group(first.0));
        let new = if self.text.contains("\r\n") { "\r\n" } else { "\n" };
        let before = |item: &Use<'_>, gap: &str| {
            let indent = self.indent(item.range.start);
            (item.range.start, format!("{line}{new}{gap}{indent}"))
        };
        let after = |item: &Use<'_>, gap: &str| {
            let indent = self.indent(item.range.start);
            (self.end(item.range.end), format!("{new}{gap}{indent}{line}"))
        };
        let run = (self.items.iter())
            .skip_while(|item| of(item) != own)
            .take_while(|item| of(item) == own);
        let run: Vec<_> = run.collect();
        let next = run.iter().find(|item| key <= item.tree.key());
        match (
            next,
            run.last(),
            self.items.iter().find(|item| of(item) > own),
            self.items.last(),
        ) {
            (Some(item), ..) => before(item, ""),
            (None, Some(item), ..) => after(item, ""),
            (None, None, Some(item), _) => before(item, new),
            (None, None, None, Some(item)) => after(item, new),
            (None, None, None, None) => self.first(&line, new),
        }
    }

    /// The place and the text of the item `line` in a scope with no `use` item: after the inner attributes and the
    /// comments that an empty line separates from the first item.
    fn first(&self, line: &str, new: &str) -> (usize, String) {
        let module = self.scope.kind() == NodeKind::Item;
        let mut open = None;
        // The end of the header, and of the comments that can belong to the item after them.
        let (mut header, mut comment) = (None, None);
        for child in self.scope.children() {
            match child {
                Element::Token(Kind::Punct(b'{'), range) if module && open.is_none() => open = Some(range.end),
                _ if module && open.is_none() => {}
                Element::Node(node) if node.kind() == NodeKind::Attribute => {
                    (header, comment) = (Some(node.range().end), None);
                }
                Element::Token(Kind::Shebang, range)
                | Element::Token(Kind::LineComment(Doc::Inner) | Kind::BlockComment(Doc::Inner), range) => {
                    (header, comment) = (Some(range.end), None);
                }
                Element::Token(Kind::LineComment(Doc::None) | Kind::BlockComment(Doc::None), range) => {
                    comment = Some(range.end);
                }
                Element::Token(Kind::Whitespace, range) => {
                    let lines = self.text.get(range).unwrap_or_default().matches('\n').count();
                    if lines > 1 && comment.is_some() {
                        header = comment.take();
                    }
                }
                Element::Node(_) | Element::Token(..) => break,
            }
        }
        let indent = match module {
            true => format!("{}    ", self.indent(self.scope.range().start)),
            false => String::new(),
        };
        match (header, open) {
            (Some(end), _) => (end, format!("{new}{new}{indent}{line}")),
            (None, Some(open)) => (open, format!("{new}{indent}{line}{new}")),
            (None, None) => {
                let start = if self.text.starts_with('\u{feff}') { 3 } else { 0 };
                (start, format!("{line}{new}{new}"))
            }
        }
    }

    /// The white space before byte `at` on its line, or nothing when other text stands there.
    fn indent(&self, at: usize) -> &'t str {
        let before = self.text.get(..at).unwrap_or_default();
        let line = before.rsplit('\n').next().unwrap_or_default();
        if line.trim().is_empty() { line } else { "" }
    }

    /// The end of the comment after byte `at` on its line, or `at`.
    fn end(&self, at: usize) -> usize {
        let line = (self.text.get(at..).unwrap_or_default().lines().next()).unwrap_or_default();
        if line.trim_start().starts_with("//") {
            at + line.len()
        } else {
            at
        }
    }
}

/// The visibility that the item states whose name follows `before`, without white space. Empty for none.
pub(super) fn stated(before: &str) -> String {
    let mut rest = before.trim_end();
    loop {
        let start = rest.trim_end_matches(|char: char| char.is_alphanumeric() || char == '_');
        match rest.get(start.len()..).unwrap_or_default() {
            "pub" => return "pub".to_owned(),
            "async" | "auto" | "const" | "enum" | "extern" | "fn" | "macro" | "mod" | "mut" | "safe" | "static"
            | "struct" | "trait" | "type" | "union" | "unsafe" => rest = start.trim_end(),
            // The ABI after `extern`.
            "" if start.ends_with('"') => {
                let abi = start.trim_end_matches('"');
                rest = abi.rsplit_once('"').map_or("", |(before, _)| before).trim_end();
            }
            "" if start.ends_with(')') => {
                let (before, reach) = start.rsplit_once('(').unwrap_or_default();
                let reach: String = reach.split_whitespace().collect();
                let public = before.trim_end().ends_with("pub");
                return if public { format!("pub({reach}") } else { String::new() };
            }
            _ => return String::new(),
        }
    }
}
