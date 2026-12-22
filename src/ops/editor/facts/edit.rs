//! How an open document differs from its saved file, and which answers of the saved facts still hold in its bytes.

use std::{collections::BTreeSet, ops::Range, path::PathBuf};

use rsc_analysis::Locals;
use rsc_syntax::{Alignment, Element, Kind, NodeKind, SyntaxNode, SyntaxTree};

use super::{Located, bodies, declined, segments};
use crate::{diagnostic::Diagnostic, evidence::collected::File};

/// The most changed significant tokens of a document that an answer maps to its saved file. A larger edit declines
/// until the save. The alignment then holds at most about 2 MiB.
const ALIGNED: usize = 1024;

/// The attributes that change no name and no type, so an edit can add or remove them on any item.
pub(super) const INERT: &[&[u8]] = &[
    b"allow",
    b"cold",
    b"deny",
    b"deprecated",
    b"diagnostic",
    b"doc",
    b"expect",
    b"forbid",
    b"ignore",
    b"inline",
    b"must_use",
    b"non_exhaustive",
    b"repr",
    b"rustfmt",
    b"clippy",
    b"should_panic",
    b"track_caller",
    b"warn",
];

/// The attributes that a new item can carry: they change only that item and the impls of its type. On an existing
/// item, `cfg` and `test` can remove it, and `derive` adds impls to it. Another attribute can be a macro that writes
/// other items.
const NEW: &[&[u8]] = &[b"cfg", b"derive", b"test"];

/// The words before the keyword of the kind of an item, and the empty start.
const QUALIFIERS: &[&[u8]] = &[
    b"", b"async", b"auto", b"const", b"default", b"extern", b"safe", b"unsafe",
];

/// The kinds and qualifiers of an item that the lexer gives as identifiers, because they are keywords only there.
const CONTEXTUAL: &[&[u8]] = &[b"auto", b"default", b"macro_rules", b"safe", b"union"];

/// How an open document differs from its saved file.
pub(super) enum Change {
    Same,
    Edited(Box<Edit>),
    /// The edit can change each name of the document, for this reason.
    Other(&'static str),
}

/// What the edits of an open document can change in the other documents of its project.
pub(super) enum Reach {
    /// Nothing: the document is its saved file.
    Same,
    /// Nothing: each edit is inside a function body.
    Bodies,
    /// Each name with one of these spellings, each field or method after `.`, and the type of each local.
    Names(BTreeSet<Vec<u8>>),
    /// Each name.
    All,
}

impl Change {
    /// What this change can change in the other documents.
    pub(super) fn reach(&self) -> Reach {
        match self {
            Self::Same => Reach::Same,
            Self::Edited(edit) if edit.outside => Reach::Names(edit.names.clone()),
            Self::Edited(_) => Reach::Bodies,
            Self::Other(_) => Reach::All,
        }
    }
}

/// The edits of a saved file: the alignment of its significant tokens with those of the open document.
///
/// An edit inside the body of one function, when that body holds no item in either version, changes no name outside
/// it. In that function, rsc resolves each local name of the buffer ([`Locals`]). A name before the first changed byte
/// resolves as in the saved file, because rustc checks a body in source order. After it, a path name that no local
/// takes resolves as saved. A field or method name there can change with the type of its receiver. A macro call in
/// that body that adds an `impl` is the one exception, and the facts cannot see it.
///
/// Another edit can change a name of the whole crate. A name declines when an edit adds, removes or changes a name
/// with its spelling, and in an item whose signature or fields an edit changes. A field or method after `.` and the
/// type of a local decline too, because a signature, a field or an impl can change them. An edit of a macro, a module,
/// a glob import or an attribute that can write items declines the document. Each other open document declines the
/// same names ([`Reach`]).
pub(super) struct Edit {
    alignment: Alignment,
    /// Each function with changes only inside its body.
    functions: Vec<Function>,
    /// The edited bytes of each item that an edit outside the function bodies changes.
    items: Vec<Range<usize>>,
    /// The spellings of the names that an edit outside the function bodies can change.
    names: BTreeSet<Vec<u8>>,
    /// An edit outside the function bodies exists.
    outside: bool,
    /// With `outside`, each name of the edited text with a spelling of `names`, in source order.
    blocked: Vec<Range<usize>>,
    /// With `outside`, each name after `.` in the edited text, in source order: a field or a method.
    dotted: Vec<Range<usize>>,
    /// The lines of the edited text.
    lines: File,
}

/// A function whose body holds each change inside it, with no item in that body in either version. Its ranges are
/// bytes of the edited text.
pub(super) struct Function {
    item: Range<usize>,
    body: Range<usize>,
    /// The first changed byte of the body.
    start: usize,
    /// The function has no syntax error, so its locals hold.
    clean: bool,
    /// The local names of the function.
    pub(super) locals: Locals,
    /// Each name after a `.` in the body: a field or a method.
    members: Vec<Range<usize>>,
}

/// How a position of an edited document answers.
pub(super) enum Position {
    /// From the saved facts at this byte of the saved file. `inside` an edited function, a local of the facts has no
    /// local of rsc, so it declines.
    Saved { at: usize, inside: bool },
    /// From the local with index `local` of the edited function with index `function`.
    Local { function: usize, local: usize },
    /// No token holds the position, so no name answers.
    Nothing,
}

/// The items of a syntax tree, in source order.
fn items<'t>(tree: &'t SyntaxTree<'_>) -> Vec<SyntaxNode<'t>> {
    (tree.root().descendants())
        .filter(|node| node.kind() == NodeKind::Item)
        .collect()
}

/// The innermost item of `tree` that holds `range`.
pub(super) fn item<'t>(tree: &'t SyntaxTree<'_>, range: &Range<usize>) -> Option<SyntaxNode<'t>> {
    (items(tree).into_iter())
        .filter(|item| holds(&item.range(), range))
        .max_by_key(|item| item.range().start)
}

/// Whether `range` is in an `extern` block of `tree`.
pub(super) fn foreign(tree: &SyntaxTree<'_>, range: &Range<usize>) -> bool {
    (items(tree).into_iter()).any(|item| holds(&item.range(), range) && matches!(head(item), (b"extern", None)))
}

/// Whether `outer` holds `range`: each byte of a range with bytes, or the place between two bytes of an empty one.
fn holds(outer: &Range<usize>, range: &Range<usize>) -> bool {
    if range.is_empty() {
        within(outer, range)
    } else {
        outer.start <= range.start && range.end <= outer.end
    }
}

/// Whether `a` and `b` share a byte.
fn overlap(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end
}

/// The spellings of the tokens of `node` other than whitespace and comments, with their kinds.
fn words<'t>(node: SyntaxNode<'t>) -> impl Iterator<Item = (Kind, &'t [u8])> {
    let source = node.source();
    (node.tokens())
        .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
        .filter_map(move |(kind, range)| Some((kind, source.get(range)?)))
}

/// The keyword that gives the kind of `item`, such as `fn` or `impl`, or `!` for a macro, and the name after it.
fn head(item: SyntaxNode<'_>) -> (&[u8], Option<&[u8]>) {
    let source = item.source();
    let mut kind: &[u8] = b"";
    for child in item.children() {
        let Element::Token(token, range) = child else {
            continue;
        };
        let Some(word) = source.get(range) else {
            continue;
        };
        // A qualifier, such as `async` in `async fn`, comes before the keyword of the kind.
        let open = QUALIFIERS.contains(&kind);
        match token {
            Kind::Keyword if open => kind = word,
            Kind::Ident if open && CONTEXTUAL.contains(&word) => kind = word,
            Kind::Punct(b'!') if open || kind == b"macro_rules" => return (b"!", None),
            Kind::Ident | Kind::RawIdent if !kind.is_empty() => return (kind, Some(word)),
            _ => {}
        }
    }
    (kind, None)
}

/// The names that `item` declares: its own name, each variant of an enum, and each name of a `use`. Each item inside
/// it adds its own.
fn declared(item: SyntaxNode<'_>, names: &mut BTreeSet<Vec<u8>>) {
    match head(item) {
        (b"use", _) => names.extend(spellings(item)),
        (kind, Some(name)) => {
            names.insert(name.to_vec());
            if kind == b"enum" {
                let variants = item.child_nodes().filter(|node| node.kind() == NodeKind::Field);
                names.extend(variants.filter_map(|variant| spellings(variant).next()));
            }
        }
        _ => {}
    }
}

/// The spellings of the identifiers of `node`.
pub(super) fn spellings(node: SyntaxNode<'_>) -> impl Iterator<Item = Vec<u8>> + '_ {
    (words(node))
        .filter(|(kind, _)| matches!(kind, Kind::Ident | Kind::RawIdent))
        .map(|(_, word)| word.to_vec())
}

/// The reason why an edit of `item` can change each name of the document: a macro, a module, an extern crate or a glob
/// import.
fn sweeping(item: SyntaxNode<'_>) -> Option<&'static str> {
    let glob = || words(item).any(|(kind, _)| kind == Kind::Punct(b'*'));
    match head(item).0 {
        b"!" | b"macro_rules" => Some("an edit of a macro can change each name of the document"),
        b"mod" | b"crate" => Some("an edit of a module or an extern crate can change each name of the document"),
        b"use" if glob() => Some("an edit of a glob import can change each name of the document"),
        _ => None,
    }
}

/// The bytes between the braces that hold the members of an `impl`, a `trait`, a `mod` or an `extern` block.
fn members(item: SyntaxNode<'_>) -> Option<Range<usize>> {
    if !matches!(head(item).0, b"impl" | b"trait" | b"mod" | b"extern") {
        return None;
    }
    let braces = item.children().filter_map(|child| match child {
        Element::Token(Kind::Punct(b'{' | b'}'), range) => Some(range),
        Element::Token(..) | Element::Node(_) => None,
    });
    let (mut first, mut last) = (None, None);
    for range in braces {
        first.get_or_insert(range.end);
        last = Some(range.start);
    }
    Some(first?..last?)
}

/// The body block of the function `item`.
fn body(item: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    item.child_nodes().find(|node| node.kind() == NodeKind::Block)
}

/// Whether `outer` holds `range` with a byte of `outer` on each side, so its delimiters stay out.
fn within(outer: &Range<usize>, range: &Range<usize>) -> bool {
    outer.start < range.start && range.end < outer.end
}

impl Function {
    /// The function `item` of `tree`, with the body `block`, where the first change starts at byte `start`.
    fn of(tree: &SyntaxTree<'_>, item: SyntaxNode<'_>, block: SyntaxNode<'_>, start: usize) -> Self {
        let range = item.range();
        let clean = !(tree.diagnostics().iter())
            .any(|error| error.rejects_parse() && error.range.start < range.end && range.start <= error.range.end);
        let body = block.range();
        let tokens: Vec<_> = (item.tokens())
            .filter(|(kind, range)| {
                !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_))
                    && range.start >= body.start
            })
            .collect();
        Self {
            item: range,
            body,
            start,
            clean,
            locals: Locals::of(item),
            members: after_dots(&tokens),
        }
    }
}

/// Each identifier of `tokens` after one `.`, not after `..`: a field or a method.
fn after_dots(tokens: &[(Kind, Range<usize>)]) -> Vec<Range<usize>> {
    (tokens.windows(3))
        .filter(|window| {
            matches!(window, [(before, _), (Kind::Punct(b'.'), _), (Kind::Ident | Kind::RawIdent, _)] if *before != Kind::Punct(b'.'))
        })
        .map(|window| window[2].1.clone())
        .collect()
}

/// The name that holds byte `at` of `text` or ends at it, and whether it comes after one `.`: a field or a method.
pub(super) fn named(text: &str, at: usize, edition: rsc_syntax::Edition) -> Option<(&[u8], bool)> {
    let mut before = [Kind::Whitespace; 2];
    for token in rsc_syntax::lex(text.as_bytes(), edition).take_while(|token| token.range.start <= at) {
        if matches!(
            token.kind,
            Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)
        ) {
            continue;
        }
        if matches!(token.kind, Kind::Ident | Kind::RawIdent) && at <= token.range.end {
            let dotted = before[1] == Kind::Punct(b'.') && before[0] != Kind::Punct(b'.');
            return Some((text.as_bytes().get(token.range)?, dotted));
        }
        before = [before[1], token.kind];
    }
    None
}

/// The innermost function of `tree` whose body holds `range`, with that body.
fn function<'t>(tree: &'t SyntaxTree<'_>, range: &Range<usize>) -> Option<(SyntaxNode<'t>, SyntaxNode<'t>)> {
    bodies(tree)
        .filter(|(_, block)| within(&block.range(), range))
        .max_by_key(|(_, block)| block.range().start)
}

/// The range in `ranges`, which are in order and do not overlap, that holds byte `at` or ends at it.
fn find(ranges: &[Range<usize>], at: usize) -> Option<&Range<usize>> {
    let index = ranges.partition_point(|range| range.end < at);
    ranges.get(index).filter(|range| range.start <= at)
}

/// The attributes of `item`, or the inner attributes of a file.
pub(super) fn attributes(item: SyntaxNode<'_>) -> impl Iterator<Item = SyntaxNode<'_>> {
    item.child_nodes().filter(|node| node.kind() == NodeKind::Attribute)
}

/// Whether a change of `attribute` keeps each name: an inert attribute, or one of [`NEW`] on an item that the change
/// adds or removes as a whole (`whole`).
fn kept(attribute: SyntaxNode<'_>, whole: bool) -> bool {
    let path = spellings(attribute).next();
    path.is_some_and(|path| INERT.contains(&path.as_slice()) || whole && NEW.contains(&path.as_slice()))
}

impl Edit {
    /// How `text` differs from `saved`.
    pub(super) fn of(saved: &[u8], text: &str, edition: rsc_syntax::Edition) -> Change {
        let (old, new) = (
            rsc_syntax::parse(saved, edition),
            rsc_syntax::parse(text.as_bytes(), edition),
        );
        let Some(alignment) = Alignment::new(&old, &new, ALIGNED) else {
            return Change::Other("the document has more than 1024 changed tokens since the save");
        };
        let Some(lines) = File::of(text) else {
            return Change::Other("the document is larger than its facts");
        };
        let mut edit = Self {
            alignment,
            functions: Vec::new(),
            items: Vec::new(),
            names: BTreeSet::new(),
            outside: false,
            blocked: Vec::new(),
            dotted: Vec::new(),
            lines,
        };
        let (old_items, new_items) = (items(&old), items(&new));
        for change in edit.alignment.changes().to_vec() {
            if edit.in_body(&old, &new, &change) {
                continue;
            }
            edit.outside = true;
            let sides = [
                (&old, &old_items, &change.old, false),
                (&new, &new_items, &change.new, true),
            ];
            for (tree, items, range, edited) in sides {
                if let Some(reason) = edit.changed(tree, items, range, edited) {
                    return Change::Other(reason);
                }
            }
        }
        if edit.outside {
            // Each name of the open text with a changed spelling, and each name after `.`, in source order.
            let source = new.source();
            let tokens: Vec<_> = (new.root().tokens())
                .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
                .collect();
            edit.blocked = (tokens.iter())
                .filter(|(kind, range)| {
                    matches!(kind, Kind::Ident | Kind::RawIdent)
                        && source.get(range.clone()).is_some_and(|word| edit.names.contains(word))
                })
                .map(|(_, range)| range.clone())
                .collect();
            edit.dotted = after_dots(&tokens);
            edit.items.sort_by_key(|item| item.start);
        }
        Change::Edited(Box::new(edit))
    }

    /// Adds `change` to its function when it lies inside the body of one function in both versions, and that body holds
    /// no item. Returns whether it does.
    fn in_body(&mut self, old: &SyntaxTree<'_>, new: &SyntaxTree<'_>, change: &rsc_syntax::Change) -> bool {
        let plain = |block: SyntaxNode<'_>| !block.descendants().any(|node| node.kind() == NodeKind::Item);
        let (Some((_, saved)), Some((item, block))) = (function(old, &change.old), function(new, &change.new)) else {
            return false;
        };
        let brace = |block: SyntaxNode<'_>| block.range().start..block.range().start + 1;
        if self.alignment.new_range(brace(saved)) != Some(brace(block)) || !plain(saved) || !plain(block) {
            return false;
        }
        match self.functions.iter_mut().find(|function| function.item == item.range()) {
            Some(function) => function.start = function.start.min(change.new.start),
            None => self.functions.push(Function::of(new, item, block, change.new.start)),
        }
        true
    }

    /// Declines each name of `item`, and the item itself in the open text (`edited`).
    fn whole(&mut self, item: SyntaxNode<'_>, edited: bool) {
        self.names.extend(spellings(item));
        if edited {
            self.items.push(item.range());
        }
    }

    /// Adds the names and the items that a change of the bytes `range` of `tree` can change, outside the bodies of
    /// [`Edit::in_body`]. `edited` for the open text, whose items decline. `Some` with the reason when the change can
    /// change each name of the document.
    fn changed(
        &mut self,
        tree: &SyntaxTree<'_>,
        items: &[SyntaxNode<'_>],
        range: &Range<usize>,
        edited: bool,
    ) -> Option<&'static str> {
        const ATTRIBUTE: &str = "an edit of an attribute can change each name of the document";
        // An inner attribute of the file, such as `#![no_implicit_prelude]`.
        if attributes(tree.root()).any(|attribute| overlap(&attribute.range(), range)) {
            return Some(ATTRIBUTE);
        }
        // The innermost item that holds the change and more. An item that the change holds is whole.
        let holding = |item: &SyntaxNode<'_>| holds(&item.range(), range) && !holds(range, &item.range());
        let holder = (items.iter())
            .filter(|item| holding(item))
            .max_by_key(|item| item.range().start);
        if let Some(&holder) = holder {
            let (kind, name) = head(holder);
            let inside = body(holder).map(|block| block.range()).or_else(|| members(holder));
            let inside = inside.is_some_and(|inside| within(&inside, range));
            if let Some(reason) = sweeping(holder).filter(|_| !(kind == b"mod" && inside)) {
                return Some(reason);
            }
            if (attributes(holder)).any(|attribute| overlap(&attribute.range(), range) && !kept(attribute, false)) {
                return Some(ATTRIBUTE);
            }
            if !inside && matches!(kind, b"fn" | b"impl" | b"trait") {
                // A change of a signature or a header: the names that it changes, the name of the item, and each
                // member of an `impl` or a `trait`, which can now belong to another type.
                let source = tree.source();
                let changed = (holder.tokens())
                    .filter(|(kind, token)| matches!(kind, Kind::Ident | Kind::RawIdent) && overlap(token, range));
                self.names
                    .extend(changed.filter_map(|(_, token)| source.get(token)).map(<[u8]>::to_vec));
                self.names.extend(name.map(<[u8]>::to_vec));
                for member in holder.child_nodes().filter(|node| node.kind() == NodeKind::Item) {
                    declared(member, &mut self.names);
                }
                if edited {
                    self.items.push(holder.range());
                }
            } else if !inside {
                // A change of an item with no body, such as a struct, a `use` or a `const`.
                self.whole(holder, edited);
            } else if kind == b"fn" {
                // A change in a body that holds an item: an `impl` there applies to the whole crate.
                self.names.extend(name.map(<[u8]>::to_vec));
                if edited {
                    self.items.push(holder.range());
                }
            }
        }
        // Each item that the change holds or crosses.
        for &item in items
            .iter()
            .filter(|item| overlap(&item.range(), range) && !holding(item))
        {
            if let Some(reason) = sweeping(item) {
                return Some(reason);
            }
            let whole = holds(range, &item.range());
            if (attributes(item)).any(|attribute| overlap(&attribute.range(), range) && !kept(attribute, whole)) {
                return Some(ATTRIBUTE);
            }
            if whole {
                declared(item, &mut self.names);
            } else {
                self.whole(item, edited);
            }
        }
        None
    }

    /// How the name at byte `at` of the edited `text` answers.
    pub(super) fn request(&self, text: &str, at: usize) -> Result<Position, Diagnostic> {
        let again = |reason: &str| declined(reason).help("save the file, then ask again");
        let index = (self.functions.iter()).position(|function| function.item.start <= at && at <= function.item.end);
        let function = index.map(|index| &self.functions[index]);
        if function.is_some_and(|function| !function.clean) {
            return Err(
                declined("the edited function has a syntax error").help("fix it or save the file, then ask again")
            );
        }
        let blocked = self.outside && find(&self.blocked, at).is_some();
        if let (Some(function), Some(index)) = (function, index)
            && let Some(local) = function.locals.at(at)
        {
            return if blocked {
                Err(again("the edit can change what this name means"))
            } else {
                Ok(Position::Local { function: index, local })
            };
        }
        let Some(saved) = self.alignment.old_byte(at) else {
            let changed =
                (self.alignment.changes().iter()).any(|change| change.new.start <= at && at <= change.new.end);
            return if changed {
                Err(again("this name is new since the save"))
            } else {
                Ok(Position::Nothing)
            };
        };
        if self.outside {
            let path = segments(text, at);
            if blocked || path.iter().any(|segment| self.names.contains(segment.as_bytes())) {
                return Err(again("the edit can change what this name means"));
            }
            if find(&self.dotted, at).is_some() {
                return Err(again("the type of this receiver can change after the edit"));
            }
            if self.items.iter().any(|item| item.start <= at && at <= item.end) {
                return Err(again("the edit changes the item that holds this name"));
            }
        }
        if let Some(function) = function
            && at > function.start
            && find(&function.members, at).is_some()
        {
            return Err(again("the type of this receiver can change after the edit"));
        }
        Ok(Position::Saved {
            at: saved,
            inside: function.is_some(),
        })
    }

    /// The byte of the saved file at the place of byte `at` of the edited text.
    pub(super) fn saved(&self, at: usize) -> Option<usize> {
        self.alignment.old_byte(at)
    }

    /// The function with index `index`.
    pub(super) fn function(&self, index: usize) -> Option<&Function> {
        self.functions.get(index)
    }

    /// Declines the answer whose target has the name `name`, or is a local (`binding`), when the edit can change it.
    pub(super) fn target(&self, name: Option<&str>, binding: bool, hover: bool) -> Result<(), Diagnostic> {
        let again = |reason: &str| Err(declined(reason).help("save the file, then ask again"));
        if !self.outside {
            Ok(())
        } else if binding && hover {
            again("the type of this local can change after the edit")
        } else if name.is_some_and(|name| self.names.contains(name.as_bytes())) {
            again("the edit can change what this name means")
        } else {
            Ok(())
        }
    }

    /// The edited bytes of a place of the saved file, when the edit keeps its meaning.
    fn range(&self, place: &Range<usize>) -> Option<Range<usize>> {
        let range = self.alignment.new_range(place.clone())?;
        if self.outside {
            let item = self.items.iter().any(|item| overlap(item, &range));
            if item || find(&self.blocked, range.start).is_some() || find(&self.dotted, range.start).is_some() {
                return None;
            }
        }
        let Some(function) = (self.functions.iter()).find(|function| {
            function.body.start <= range.start && range.end <= function.body.end && range.start > function.start
        }) else {
            return Some(range);
        };
        // In the body after the first change: a path name that no local takes.
        let local = (function.locals.at(range.start))
            .is_some_and(|local| function.locals.names(local).any(|name| name == range));
        let member = function.members.contains(&range);
        (function.clean && !local && !member).then_some(range)
    }

    /// `range` of the edited text, with its lines and columns there.
    pub(super) fn located(&self, range: Range<usize>, file: PathBuf) -> Option<Located> {
        let point = |at: usize| Some(self.lines.point(u32::try_from(at).ok()?));
        Some(Located {
            points: [point(range.start)?, point(range.end)?],
            range,
            file,
        })
    }

    /// `place` of the saved file in the edited text, with its lines and columns there. `None` for a place that the edit
    /// can change.
    pub(super) fn place(&self, place: Located) -> Option<Located> {
        self.located(self.range(&place.range)?, place.file)
    }
}
