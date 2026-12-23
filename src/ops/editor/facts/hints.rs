//! The inlay hints of a range of a document: the type of each local that states none, the name of the parameter of an
//! argument, and what the closing brace of a long block ends. The saved facts give the types and the item that each call
//! names. The text gives the rest. A type or a name that an edit can change has no hint until the save. The rules of
//! rust-analyzer select the places and the short labels.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
};

use rsc_analysis::{Local, Locals};
use rsc_syntax::{Element, Kind, NodeKind, SyntaxNode, SyntaxTree};

use super::{
    super::syntax::Document,
    Answer, Change, Changes, Edit, Facts, Open, Position, Symbol, bodies,
    edit::{head, holds, members, words},
    edit_of,
    members::{Callee, Ty, callee, name_of, punct, significant},
};
use crate::{
    evidence::{
        Known,
        collected::{File, Target},
    },
    project::{self, Edition},
    sys::rt,
};

/// A part of a type that starts at or after this character of its label shows as `…`. So does the end of a longer
/// expression.
const LENGTH: usize = 25;
/// The fewest lines of a block with a hint after its closing brace.
const LINES: usize = 25;
/// The deepest argument whose names a hint reads, as a bound of the walk.
const DEPTH: usize = 32;
/// The names of a parameter that tell nothing in a call with one argument.
const USUAL: &[&str] = &["msg", "op", "other", "pat", "predicate", "rhs", "value"];

/// A hint that an editor shows inside a document.
#[derive(Debug)]
pub(crate) struct Hint {
    /// The line of its place, and the column in bytes and in UTF-16 units.
    pub(crate) point: (usize, usize, usize),
    pub(crate) kind: Hinted,
    pub(crate) label: String,
    /// The whole type, when the label shows a part of it.
    pub(crate) whole: Option<String>,
}

/// What a hint shows.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Hinted {
    /// The type of the local before it.
    Type,
    /// The name of the parameter of the argument after it.
    Parameter,
    /// What the closing brace before it ends.
    End,
}

/// The byte of a hint, what it shows, its label, and the whole type of a label that shows a part of it.
type Found = (usize, Hinted, String, Option<String>);

/// The open text of the document of a request.
struct Source<'t> {
    file: &'t Path,
    text: &'t str,
    tree: &'t SyntaxTree<'t>,
    /// The tokens of the text, without white space and comments.
    tokens: Vec<(Kind, Range<usize>)>,
    edition: Edition,
    /// The bytes that the client shows.
    range: Range<usize>,
}

impl<'t> Source<'t> {
    fn shows(&self, at: usize) -> bool {
        self.range.start <= at && at <= self.range.end
    }

    /// The index of the first token that starts at or after byte `at`.
    fn token(&self, at: usize) -> usize {
        self.tokens.partition_point(|(_, token)| token.start < at)
    }

    /// The text of `range` without the white space around it.
    fn trimmed(&self, range: Range<usize>) -> &'t str {
        self.text.get(range).unwrap_or_default().trim()
    }

    /// Each outermost pattern in source order, with the first byte of the name whose type the `:` after it states. That
    /// type names no part of a larger pattern, so the names inside one state none.
    fn patterns(&self) -> Vec<(Range<usize>, Option<usize>)> {
        let mut end = 0;
        let patterns = (self.tree.root().descendants()).filter(|node| node.kind() == NodeKind::Pattern);
        (patterns.map(SyntaxNode::range))
            .filter(|pattern| {
                let outermost = pattern.start >= end;
                end = end.max(pattern.end);
                outermost
            })
            .map(|pattern| {
                let stated = punct(&self.tokens, self.token(pattern.end), b':').then(|| {
                    let mut words = self.tokens[self.token(pattern.start)..].iter().map(|(_, range)| range);
                    words.find(|word| !matches!(self.trimmed((*word).clone()), "mut" | "ref"))
                });
                (pattern, stated.flatten().map(|name| name.start))
            })
            .collect()
    }

    /// The place of the hint of `block`: after its closing brace and a `;`. `None` for a short block, for a brace that
    /// does not end its line, and for a place that the client does not show.
    fn end(&self, block: &Range<usize>) -> Option<usize> {
        let rest = self.text.get(block.end..)?;
        let after = rest.strip_prefix(';').unwrap_or(rest);
        let at = self.text.len() - after.len();
        let after = after.trim_start_matches([' ', '\t', '\r']);
        let last = after.is_empty() || after.starts_with('\n');
        let lines = || (self.text.get(block.clone())).map_or(0, |block| block.matches('\n').count() + 1);
        (self.shows(at) && last && lines() >= LINES).then_some(at)
    }

    /// The hint of each long block: the item, the loop, the branch, the label or the macro that the block belongs to.
    fn ends(&self) -> Vec<Found> {
        let mut found = Vec::new();
        for node in self.tree.root().descendants() {
            let start = self.token(node.range().start);
            let labelled = (start.checked_sub(2))
                .filter(|&label| punct(&self.tokens, label + 1, b':') && self.tokens[label].0 == Kind::Lifetime);
            if let (Some(label), NodeKind::Expression | NodeKind::Block) = (labelled, node.kind()) {
                let label = || self.trimmed(self.tokens[label].1.clone()).to_owned();
                found.extend(self.end(&node.range()).map(|at| (at, label())));
                continue;
            }
            match node.kind() {
                NodeKind::Item => {
                    let block =
                        (node.child_nodes().find(|child| child.kind() == NodeKind::Block)).map(SyntaxNode::range);
                    let block = block.or_else(|| members(node).map(|inside| inside.start - 1..inside.end + 1));
                    let end = block.and_then(|block| Some((self.end(&block)?, block.start)));
                    found.extend(end.map(|(at, open)| (at, self.item(node, open))));
                }
                NodeKind::Expression | NodeKind::Statement => self.blocks(node, &mut found),
                NodeKind::TokenTree if node.text().ends_with(b"}") => {
                    if let Some(at) = self.end(&node.range())
                        && let Some(Callee::Macro(name, _)) = callee(self.text, &self.tokens, start)
                    {
                        found.push((at, format!("{}!", self.trimmed(name))));
                    }
                }
                _ => {}
            }
        }
        (found.into_iter())
            .map(|(at, label)| (at, Hinted::End, label, None))
            .collect()
    }

    /// The head of `item`, whose block starts at byte `open`: a function with its qualifiers, a module, a trait, a
    /// constant, a static, or an `impl` with the name of its trait and its type.
    fn item(&self, item: SyntaxNode<'_>, open: usize) -> String {
        let (kind, name) = head(item);
        let [kind, name] = [kind, name.unwrap_or(b"_")].map(|word| std::str::from_utf8(word).unwrap_or_default());
        let tokens = || {
            (item.children()).filter_map(|child| match child {
                Element::Token(Kind::Keyword, range) => Some((self.trimmed(range.clone()), range)),
                Element::Token(..) | Element::Node(_) => None,
            })
        };
        if kind != "impl" {
            let qualifiers = tokens().take_while(|(word, _)| *word != kind);
            let shown = qualifiers.filter(|(word, _)| kind == "fn" && matches!(*word, "async" | "const" | "unsafe"));
            let shown: String = shown.flat_map(|(word, _)| [word, " "]).collect();
            return format!("{shown}{kind} {name}");
        }
        let node = |kind| {
            item.child_nodes()
                .find(|child| child.kind() == kind)
                .map(SyntaxNode::range)
        };
        let start = tokens()
            .find(|(word, _)| *word == "impl")
            .map_or(open, |(_, range)| range.end);
        let start = node(NodeKind::Generics).map_or(start, |generics| generics.end);
        let end = node(NodeKind::Where).map_or(open, |bounds| bounds.start);
        let ty = |range| shown(self.trimmed(range)).unwrap_or_default();
        match tokens().find(|(word, range)| *word == "for" && range.start > start) {
            Some((_, of)) => {
                let name = self.trimmed(start..of.start).split('<').next().unwrap_or_default();
                let name = name.rsplit("::").next().unwrap_or_default();
                format!("impl {name} for {}", ty(of.end..end))
            }
            None => format!("impl {}", ty(start..end)),
        }
    }

    /// Adds the place and the label of each long block of the loop, the branch, the `match` or the `let … else` `node`.
    fn blocks(&self, node: SyntaxNode<'_>, found: &mut Vec<(usize, String)>) {
        let mut words: Vec<(&str, Range<usize>)> = Vec::new();
        let mut braces: Option<Range<usize>> = None;
        let mut blocks = Vec::new();
        for child in node.children() {
            match child {
                Element::Token(Kind::Keyword | Kind::Punct(b'='), range) => {
                    words.push((self.trimmed(range.clone()), range));
                }
                Element::Token(Kind::Punct(b'{'), range) => braces = braces.or(Some(range)),
                Element::Token(Kind::Punct(b'}'), range) => {
                    if let Some(open) = &mut braces {
                        open.end = range.end;
                    }
                }
                Element::Node(node) if node.kind() == NodeKind::Block => blocks.push(node.range()),
                Element::Node(_) | Element::Token(..) => {}
            }
        }
        let Some((first, keyword)) = words.first().cloned() else {
            return;
        };
        let word = |name: &str| {
            (words.iter())
                .find(|(word, _)| *word == name)
                .map(|(_, range)| range.clone())
        };
        let part = |range: Range<usize>| snippet(self.trimmed(range));
        let after = |block: &Range<usize>| word("else").is_some_and(|other| other.start < block.start);
        // The body of an arm can be a child of the `match`, whose own braces hold the arms.
        let blocks = if first == "match" {
            braces.into_iter().collect()
        } else {
            blocks
        };
        for block in blocks {
            let Some(at) = self.end(&block) else { continue };
            let head = keyword.end..block.start;
            let label = match (first, word("in"), word("="), word("else")) {
                ("loop", ..) => first.to_owned(),
                ("if", ..) if after(&block) => "else".to_owned(),
                ("if" | "while" | "match", ..) => format!("{first} {}", part(head)),
                ("for", Some(of), ..) => format!("for {} in {}", part(head.start..of.start), part(of.end..head.end)),
                ("let", _, Some(of), Some(other)) if after(&block) => {
                    let (pattern, value) = (part(head.start..of.start), part(of.end..other.start));
                    format!("let {pattern} = {value} else")
                }
                _ => continue,
            };
            found.push((at, label));
        }
    }
}

/// `text` on one line of at most [`LENGTH`] bytes: `…` for text of more lines, and after the last word that fits.
fn snippet(text: &str) -> String {
    if text.contains('\n') {
        return "…".to_owned();
    }
    if text.len() <= LENGTH {
        return text.to_owned();
    }
    let start = text.get(..text.floor_char_boundary(LENGTH)).unwrap_or_default();
    format!("{}…", start.rsplit_once(' ').map_or("", |(kept, _)| kept))
}

/// The type `ty` as a hint shows it: each path as its last name, a closure without its place, and one `…` for the parts
/// of a list that start at or after [`LENGTH`] characters. `None` for a closure, which its value shows.
fn shown(ty: &str) -> Option<String> {
    let tokens: Vec<(Kind, &str)> = (rsc_syntax::lex(ty.as_bytes(), rsc_syntax::Edition::E2024))
        .filter_map(|token| Some((token.kind, ty.get(token.range)?)))
        .collect();
    let word = |at: usize| tokens.get(at).map_or("", |(_, word)| *word);
    let (mut label, mut at, mut starts) = (String::new(), 0, true);
    while let Some(&(kind, text)) = tokens.get(at) {
        let blank = kind == Kind::Whitespace;
        if starts && !blank && label.chars().count() >= LENGTH {
            label.push('…');
            starts = false;
            let mut depth = 0_usize;
            while at < tokens.len() {
                match word(at) {
                    ";" if depth == 0 => break,
                    "<" | "(" | "[" | "{" => depth += 1,
                    // The `>` of `->` closes nothing.
                    ">" if at > 0 && word(at - 1) == "-" => {}
                    ">" | ")" | "]" | "}" if depth == 0 => break,
                    ">" | ")" | "]" | "}" => depth -= 1,
                    _ => {}
                }
                at += 1;
            }
        } else if matches!(kind, Kind::Ident | Kind::RawIdent) && (word(at + 1), word(at + 2)) == (":", ":") {
            at += 3;
        } else if text == "@" {
            // The place of a closure or of an `async` block.
            at = (at..tokens.len()).find(|&end| word(end) == "}").unwrap_or(tokens.len());
        } else {
            label.push_str(text);
            starts = matches!(text, "<" | "(" | "[" | "," | "&" | "=")
                || starts && (blank || text == "mut" || kind == Kind::Lifetime);
            at += 1;
        }
    }
    (label != "{closure}").then_some(label)
}

/// The tokens and nodes of `node`, without white space and comments.
fn plain(node: SyntaxNode<'_>) -> Vec<Element<'_>> {
    let blank = |kind| matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_));
    (node.children())
        .filter(|child| !matches!(child, Element::Token(kind, _) if blank(*kind)))
        .collect()
}

/// The byte of the `(` of the call `node`, and its arguments without their attributes. `None` for another node.
fn arguments(node: SyntaxNode<'_>) -> Option<(usize, Vec<Vec<Element<'_>>>)> {
    if node.kind() != NodeKind::Postfix {
        return None;
    }
    let mut children = plain(node).into_iter();
    let open = children.find_map(|child| match child {
        Element::Token(Kind::Punct(b'('), range) => Some(range.start),
        Element::Token(..) | Element::Node(_) => None,
    })?;
    let mut arguments = vec![Vec::new()];
    for child in children {
        match &child {
            Element::Token(Kind::Punct(b','), _) => arguments.push(Vec::new()),
            Element::Token(Kind::Punct(b')'), _) => {}
            Element::Node(node) if node.kind() == NodeKind::Attribute => {}
            _ => arguments.last_mut()?.push(child),
        }
    }
    Some((open, arguments))
}

/// The name of each parameter of the function or the closure `node`. A pattern that is no name has none.
fn parameters(node: SyntaxNode<'_>) -> Vec<Option<String>> {
    let parameters = (node.child_nodes()).filter(|child| child.kind() == NodeKind::Parameter);
    let named = |parameter: SyntaxNode<'_>| {
        let pattern = parameter.child_nodes().find(|child| child.kind() == NodeKind::Pattern);
        // The receiver of a method has no pattern.
        let Some(pattern) = pattern else {
            let receiver = words(parameter).any(|(_, word)| word == b"self");
            return receiver.then(|| "self".to_owned());
        };
        let mut words = words(pattern).skip_while(|(_, word)| matches!(*word, b"mut" | b"ref"));
        match (words.next()?, words.next()) {
            ((Kind::Ident | Kind::RawIdent, name), None) => String::from_utf8(name.to_vec()).ok(),
            _ => None,
        }
    };
    parameters.map(named).collect()
}

/// The names of the path `path`, without its generic arguments.
fn segments(path: SyntaxNode<'_>) -> Vec<&str> {
    let named = |child| match child {
        Element::Token(Kind::Ident | Kind::RawIdent | Kind::Keyword, range) => {
            std::str::from_utf8(path.source().get(range)?).ok()
        }
        Element::Token(..) | Element::Node(_) => None,
    };
    path.children().filter_map(named).collect()
}

/// The names that the argument `elements` reads: a local with its fields and method calls in source order, or a path with
/// more than one name, a record literal or a macro when `true`. `None` for an argument that no name tells, at most
/// `depth` levels deep.
fn reads<'t>(elements: &[Element<'t>], depth: usize) -> Option<(Vec<&'t str>, bool)> {
    let depth = depth.checked_sub(1)?;
    let node = match elements {
        [
            Element::Node(path),
            Element::Token(Kind::Punct(b'!'), _),
            Element::Node(_),
        ] => {
            return Some((segments(*path), true));
        }
        [Element::Node(node)] => *node,
        _ => return None,
    };
    let inner = plain(node);
    let operator = |at: usize| match inner.get(at)? {
        Element::Node(node) if node.kind() == NodeKind::Operator => Some(node.text()),
        Element::Node(_) => None,
        Element::Token(kind, _) => matches!(kind, Kind::Punct(b'(' | b'[')).then_some(&b""[..]),
    };
    let at = (0..inner.len()).find(|&at| operator(at).is_some()).unwrap_or_default();
    match node.kind() {
        NodeKind::Path => Some(segments(node)).map(|names| (names.clone(), names.len() > 1)),
        NodeKind::Prefix if operator(0) != Some(b"!") => reads(inner.get(1..)?, depth),
        NodeKind::Binary if operator(at) == Some(b"as") => reads(inner.get(..at)?, depth),
        NodeKind::Aggregate => match inner.as_slice() {
            [Element::Token(Kind::Punct(b'('), _), inside @ .., Element::Token(..)] => reads(inside, depth),
            [Element::Node(path), Element::Token(Kind::Punct(b'{'), _), ..] => Some((segments(*path), true)),
            _ => None,
        },
        NodeKind::Postfix => {
            let base = reads(inner.get(..at)?, depth);
            // A call, an index and `?` read the names before them.
            let (Some(b"."), Some(Element::Token(_, name))) = (operator(at), inner.get(at + 1)) else {
                return base;
            };
            let name = std::str::from_utf8(node.source().get(name.clone())?).ok()?;
            if matches!(name, "as_ref" | "await" | "clone" | "into") {
                return base;
            }
            let mut names = base.filter(|(_, path)| !path).map_or_else(Vec::new, |(names, _)| names);
            names.push(name);
            Some((names, false))
        }
        _ => None,
    }
}

/// Whether the parameter `name` of `function` tells no more than the call: its only parameter has a usual name or is a
/// part of the name of the function, or the argument reads the name of the parameter, of its start or of its end.
fn obvious(name: &str, (function, alone): (&str, bool), argument: &[Element<'_>]) -> bool {
    fn same(a: &str, b: &str) -> bool {
        a.eq_ignore_ascii_case(b)
    }
    let name = name.trim_start_matches("r#").trim_matches('_');
    let end = || {
        let at = function.len().checked_sub(name.len())?;
        Some((function.get(..at)?, function.get(at..)?))
    };
    let part = || end().is_some_and(|(before, end)| same(end, name) && (before.is_empty() || before.ends_with('_')));
    if name.is_empty() || alone && (name.len() == 1 || USUAL.contains(&name) || part()) {
        return true;
    }
    let Some((names, path)) = reads(argument, DEPTH) else {
        return false;
    };
    if path {
        // `FooBar` and `FooBar::new` tell a parameter `foo_bar`.
        let snake = |name: &str| {
            let mut snake = String::new();
            for letter in name.chars() {
                if letter.is_ascii_uppercase() && !snake.is_empty() && !snake.ends_with('_') {
                    snake.push('_');
                }
                snake.push(letter.to_ascii_lowercase());
            }
            snake
        };
        let ty = names
            .iter()
            .rev()
            .nth(1)
            .filter(|of| of.starts_with(char::is_uppercase));
        let last = names.last().filter(|last| same(last, name));
        return last.is_some() || (names.last().into_iter().chain(ty)).any(|of| snake(of) == name);
    }
    let read: Vec<&str> = (names.iter())
        .flat_map(|name| name.trim_start_matches("r#").split('_'))
        .collect();
    let wanted: Vec<&str> = name.split('_').collect();
    (read.iter().zip(&wanted)).all(|(a, b)| same(a, b))
        || (read.iter().rev().zip(wanted.iter().rev())).all(|(a, b)| same(a, b))
}

/// A call of `function` with its arguments. A call of a method gives no argument for `self`.
struct Call<'t> {
    callee: Named<'t>,
    function: String,
    method: bool,
    arguments: Vec<Vec<Element<'t>>>,
}

/// What names the parameters of a call.
enum Named<'t> {
    /// A function or a closure of the open text.
    Here(SyntaxNode<'t>),
    /// A function of another file, with the bytes of its head in the saved text.
    There(Symbol, Range<usize>),
}

impl Facts {
    /// The hints with a place in `range` of `file`, whose open text is `text`, among the documents `open`, in the order of
    /// their places.
    pub(crate) async fn hints(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text): (&Path, &str),
        range: Range<usize>,
        document: Option<&Document<'_>>,
    ) -> Answer {
        let edition = self.edition(file);
        let tree = document
            .and_then(|doc| doc.items(text.as_bytes(), edition))
            .unwrap_or_else(|| rsc_syntax::parse(text.as_bytes(), project::syntax(edition)));
        let tokens = significant(&tree, text.len());
        let source = Source {
            file,
            text,
            tree: &tree,
            tokens,
            edition,
            range,
        };
        let mut found = source.ends();
        let mut changes = Changes::new();
        self.refresh(runtime, open, file, &mut changes).await;
        if !matches!(changes.get(file), Some(Change::Other(_))) {
            let edit = edit_of(&changes, file);
            // An edit outside the function bodies, here or in another document, can change each type.
            let typed = self.others((file, text), true, &[]).is_ok();
            if typed && edit.is_none_or(|edit| !edit.outside) {
                found.extend(self.types(runtime, &source, edit).await);
            }
            let calls = self.called_in(&source, edit, typed);
            found.extend(self.names(runtime, open, changes, &calls).await);
        }
        found.sort_by_key(|&(at, ..)| at);
        let lines = File::of(text);
        let hints = found.into_iter().filter_map(|(at, kind, label, whole)| {
            Some(Hint {
                point: lines.as_ref()?.point(u32::try_from(at).ok()?),
                kind,
                label,
                whole,
            })
        });
        Answer::Hints(hints.collect())
    }

    /// The type of each local of `source` that states none, from the saved facts. `edit` is inside function bodies. New
    /// statements keep the types of a function. After another edit, a local keeps a type that its value still gives.
    async fn types(&self, runtime: &rt::Context, source: &Source<'_>, edit: Option<&Edit>) -> Vec<Found> {
        let patterns = source.patterns();
        let untyped = |name: &Range<usize>| {
            let index = patterns.partition_point(|(pattern, _)| pattern.end < name.end);
            (patterns.get(index))
                .is_some_and(|(pattern, stated)| pattern.start <= name.start && *stated != Some(name.start))
        };
        // The lib and the test compile of a crate can hold one file.
        let mut seen = BTreeSet::new();
        let mut found: Vec<(Range<usize>, &str, Ty)> = Vec::new();
        for &(unit, index) in self.files.get(source.file).map_or(&[][..], Vec::as_slice) {
            let Some(collected) = self.known.get(unit).and_then(Known::collected) else {
                continue;
            };
            let first = (collected.bindings).partition_point(|binding| binding.place.file < index);
            for binding in (collected.bindings[first..].iter()).take_while(|binding| binding.place.file == index) {
                let place = binding.place.start as usize..binding.place.end as usize;
                let name = match edit {
                    None => Some(place),
                    Some(edit) => edit.placed(place),
                };
                if let Some(name) = name.filter(|name| source.shows(name.end) && untyped(name))
                    && !binding.ty.is_empty()
                    && seen.insert(name.start)
                {
                    found.push((name, &binding.ty, Ty::of(collected, binding.typed, 0)));
                }
            }
        }
        for function in edit.map_or(&[][..], Edit::functions) {
            // An item inside the body has types of its own.
            let inner: Vec<Range<usize>> = (bodies(source.tree).map(|(item, _)| item.range()))
                .filter(|item| *item != function.item && holds(&function.body, item))
                .collect();
            let own = |name: &Range<usize>| holds(&function.body, name) && !inner.iter().any(|item| holds(item, name));
            let local = |name: &Range<usize>| {
                let index = function.locals.at(name.start)?;
                Some((index, function.locals.get(index).filter(|local| local.name == *name)?))
            };
            let (held, others): (Vec<_>, Vec<_>) = found.into_iter().partition(|(name, ..)| own(name));
            found = others;
            // With no context, rustc gives a number the type `i32` or `f64`. A new statement can give it another one.
            let used = |name: &Range<usize>| local(name).is_some_and(|(index, _)| function.adds(index));
            let open = held.iter().any(|(name, _, ty)| ty.number() && used(name));
            let (doubted, kept): (Vec<_>, Vec<_>) =
                (held.into_iter()).partition(|(.., ty)| function.changed || open && ty.number());
            found.extend(kept);
            let doubted: Vec<(&Local, _)> = (doubted.into_iter())
                .filter_map(|hint| Some((local(&hint.0)?.1, hint)))
                .collect();
            if doubted.is_empty() {
                continue;
            }
            let locals: Vec<&Local> = doubted.iter().map(|(local, _)| *local).collect();
            let document = (source.file, source.text, edit);
            let syntax = (source.tree, source.tokens.clone());
            let at = function.body.start + 1;
            let values = self
                .valued(runtime, document, syntax, source.edition, (at, &locals))
                .await;
            let proved = (doubted.into_iter().zip(values)).filter(|((_, (.., ty)), value)| value.as_ref() == Some(ty));
            found.extend(proved.map(|((_, hint), _)| hint));
        }
        let hint = |(name, ty, _): (Range<usize>, &str, Ty)| {
            let label = shown(ty)?;
            let whole = (label != ty).then(|| ty.to_owned());
            Some((name.end, Hinted::Type, format!(": {label}"), whole))
        };
        found.into_iter().filter_map(hint).collect()
    }

    /// Each call of `source` with an argument in its range, whose function no edit can change. Without `typed`, an edit of
    /// another document can change the method of a receiver.
    fn called_in<'t>(&self, source: &Source<'t>, edit: Option<&Edit>, typed: bool) -> Vec<Call<'t>> {
        // The functions of the open text, by the place of their names.
        let functions: BTreeMap<usize, SyntaxNode<'_>> = (source.tree.root().descendants())
            .filter(|node| node.kind() == NodeKind::Item)
            .filter_map(|item| match head(item) {
                (b"fn", Some(name)) => Some((name_of(item, std::str::from_utf8(name).ok()?)?.start, item)),
                _ => None,
            })
            .collect();
        let shown = |node: &SyntaxNode<'_>| {
            let range = node.range();
            range.start <= source.range.end && source.range.start <= range.end
        };
        let named = |open: usize, arguments| {
            let callee = callee(source.text, &source.tokens, source.token(open))?;
            let (names, method) = callee.names();
            let name = names.last()?;
            let words: Vec<&[u8]> = (names.iter())
                .filter_map(|name| source.text.as_bytes().get(name.clone()))
                .collect();
            if method && !typed || self.others((source.file, source.text), false, &words).is_err() {
                return None;
            }
            let saved = match edit {
                None => Some(name.start),
                Some(edit) => match edit.request(source.text, name.start) {
                    Ok(Position::Saved { at, .. }) => Some(at),
                    Ok(Position::Local { .. } | Position::Nothing) => None,
                    Err(_) => Some(edit.around(name.start)?),
                },
            };
            let target = saved.and_then(|at| {
                let found = self.found(source.file, u32::try_from(at).ok()?, false);
                found.first().copied()
            });
            let (callee, function) = match target {
                Some((collected, _, Target::Definition(index))) => {
                    let definition = &collected.definitions[index as usize];
                    let function = &definition.name;
                    let free = edit.is_none_or(|edit| edit.target(Some(function), false, false).is_ok())
                        && (self.others((source.file, source.text), false, &[function.as_bytes()])).is_ok();
                    if !free || !matches!(definition.kind, "function" | "method") {
                        return None;
                    }
                    let item = Symbol::of(definition, self.located(collected, definition.name_place?));
                    let callee = if item.place.file == source.file {
                        let name = match edit {
                            None => item.place.range,
                            Some(edit) => edit.placed(item.place.range)?,
                        };
                        Named::Here(*functions.get(&name.start)?)
                    } else {
                        Named::There(item, self.located(collected, definition.head?).range)
                    };
                    (callee, function.clone())
                }
                // A local that is a closure of the open text.
                _ => {
                    let (item, _) = bodies(source.tree)
                        .filter(|(_, block)| holds(&block.range(), name))
                        .max_by_key(|(_, block)| block.range().start)?;
                    let locals = Locals::of(item);
                    let value = locals.get(locals.at(name.start)?)?.value.clone()?;
                    let mut nodes = item.descendants().filter(|node| node.kind() == NodeKind::Expression);
                    let closure = nodes.find(|node| node.range() == value)?;
                    (Named::Here(closure), String::new())
                }
            };
            Some(Call {
                callee,
                function,
                method,
                arguments,
            })
        };
        (source.tree.root().descendants().filter(shown))
            .filter_map(arguments)
            .map(|(open, mut arguments)| {
                for argument in &mut arguments {
                    let start = match argument.first() {
                        Some(Element::Node(node)) => node.range().start,
                        Some(Element::Token(_, range)) => range.start,
                        None => usize::MAX,
                    };
                    if !source.shows(start) {
                        argument.clear();
                    }
                }
                (open, arguments)
            })
            .filter(|(_, arguments)| arguments.iter().any(|argument| !argument.is_empty()))
            .filter_map(|(open, arguments)| named(open, arguments))
            .collect()
    }

    /// The name of the parameter before each argument of `calls`, except an obvious one ([`obvious`]). The names come from
    /// the current text of the function.
    async fn names(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        mut changes: Changes,
        calls: &[Call<'_>],
    ) -> Vec<Found> {
        let mut found = Vec::new();
        let mut read: BTreeMap<(PathBuf, usize), Vec<Option<String>>> = BTreeMap::new();
        for call in calls {
            let names = match &call.callee {
                Named::Here(node) => parameters(*node),
                Named::There(item, saved) => {
                    let key = (item.place.file.clone(), item.place.range.start);
                    if !read.contains_key(&key) {
                        let edition = project::syntax(self.edition(&item.place.file));
                        let headed = self.headed(runtime, open, &mut changes, (item, saved.clone())).await;
                        let names = headed.ok().and_then(|(text, _, head)| {
                            let source = format!("{};", text.get(head)?);
                            let tree = rsc_syntax::parse(source.as_bytes(), edition);
                            let item = tree.root().child_nodes().find(|node| node.kind() == NodeKind::Item);
                            item.map(parameters)
                        });
                        read.insert(key.clone(), names.unwrap_or_default());
                    }
                    read.get(&key).cloned().unwrap_or_default()
                }
            };
            let names = names.get(usize::from(call.method)..).unwrap_or_default();
            for (name, argument) in names.iter().zip(&call.arguments) {
                let start = match argument.first() {
                    Some(Element::Node(node)) => node.range().start,
                    Some(Element::Token(_, range)) => range.start,
                    None => continue,
                };
                if let Some(name) = name
                    && !obvious(name, (&call.function, names.len() == 1), argument)
                {
                    found.push((start, Hinted::Parameter, format!("{name}:"), None));
                }
            }
        }
        found
    }
}
