//! How an open document differs from its saved file, and which answers of the saved facts still hold in its bytes.

use std::{collections::BTreeSet, ops::Range, path::PathBuf};

use rsc_analysis::{Locals, Written, written};
use rsc_syntax::{Alignment, Element, Kind, NodeKind, SyntaxNode, SyntaxTree};

use super::{Located, bodies, declined, members::implemented, segments};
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
    /// Each name with one of these spellings, which new items and imports bind. In a document that has one of them, also
    /// each field or method after `.`, and the type of each local.
    Added(BTreeSet<Vec<u8>>),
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
            Self::Edited(edit) if !edit.added.is_empty() => Reach::Added(edit.added.clone()),
            Self::Edited(_) => Reach::Bodies,
            Self::Other(_) => Reach::All,
        }
    }
}

/// The edits of a saved file: the alignment of its significant tokens with those of the open document.
///
/// An edit inside the body of one function that touches no item there changes no name outside it. In that function, rsc
/// resolves each local name of the buffer ([`Locals`]). A name before the first changed byte resolves as in the saved
/// file, because rustc checks a body in source order. After it, a path name that no local takes resolves as saved. A
/// field or method name there can change with the type of its receiver. New whole statements change no such type: the
/// saved statements around them still give each local its one type. Only a new local that takes a name of a later
/// saved statement does. A macro call in that body that adds an `impl` or a local is the one exception, and the facts
/// cannot see it.
///
/// New imports and new whole items change no saved name and no type when no saved code can mean one of their names. The
/// one exception is a method of a trait that takes `self`: a new import or impl of that trait can put it before a saved
/// method that borrows the receiver.
/// Another edit can change a name of the whole crate. A name declines when an edit adds, removes or changes a name
/// with its spelling, and in an item whose signature or fields an edit changes. A field or method after `.` and the
/// type of a local decline too, because a signature, a field or an impl can change them. An edit of a macro, a module,
/// a glob import or an attribute that can write items declines the document. Each other open document declines the
/// same names ([`Reach`]).
pub(super) struct Edit {
    alignment: Alignment,
    moved: Moved,
    /// Each function with changes only inside its body.
    functions: Vec<Function>,
    /// The edited bytes of each item that an edit outside the function bodies changes.
    items: Vec<Range<usize>>,
    /// The spellings of the names that an edit outside the function bodies can change.
    names: BTreeSet<Vec<u8>>,
    /// The spellings of the names that new imports and new items bind, where no saved code can mean one of them.
    added: BTreeSet<Vec<u8>>,
    /// An edit outside the function bodies does more than add such names.
    pub(super) outside: bool,
    /// With `outside`, each name of the edited text with a spelling of `names`, in source order.
    blocked: Vec<Range<usize>>,
    /// With `outside`, each name after `.` in the edited text, in source order: a field or a method.
    dotted: Vec<Range<usize>>,
    /// The lines of the edited text.
    lines: File<'static>,
}

/// A function whose body holds each change inside it, with no item in that change in either version. Its ranges are
/// bytes of the edited text.
pub(super) struct Function {
    pub(super) item: Range<usize>,
    pub(super) body: Range<usize>,
    /// The first byte where an edit can change the type of a receiver: `usize::MAX` when each change adds whole
    /// statements.
    start: usize,
    /// The new statements, and whether each one is whole.
    added: Vec<(Range<usize>, bool)>,
    /// An edit does more than add statements, so it can change the type of each local.
    pub(super) changed: bool,
    /// The function has no syntax error outside its new statements, so its locals hold.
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

/// One version of a document: its tree, with its items and its tokens other than whitespace and comments, in source order.
struct Side<'t> {
    tree: &'t SyntaxTree<'t>,
    items: Vec<SyntaxNode<'t>>,
    tokens: Vec<(Kind, Range<usize>)>,
    /// The `use` items.
    uses: Vec<Range<usize>>,
}

impl<'t> Side<'t> {
    fn of(tree: &'t SyntaxTree<'_>) -> Self {
        let items = items(tree);
        let uses = items.iter().filter(|item| head(**item).0 == b"use");
        Self {
            tree,
            uses: uses.map(|item| item.range()).collect(),
            tokens: significant(tree.root()),
            items,
        }
    }

    /// Whether a `use` item holds the token `token`.
    fn imports(&self, token: &Range<usize>) -> bool {
        find(&self.uses, token.start + 1).is_some()
    }

    /// The imports in scope at byte `at`.
    fn imported(&self, at: usize) -> Vec<Written<'t>> {
        let written = written(self.tree.root(), at).into_iter();
        written.filter(|written| written.keyword == "use").collect()
    }
}

/// The items of a syntax tree, in source order.
pub(super) fn items<'t>(tree: &'t SyntaxTree<'_>) -> Vec<SyntaxNode<'t>> {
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
pub(super) fn holds(outer: &Range<usize>, range: &Range<usize>) -> bool {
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
pub(super) fn words<'t>(node: SyntaxNode<'t>) -> impl Iterator<Item = (Kind, &'t [u8])> {
    let source = node.source();
    (node.tokens())
        .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
        .filter_map(move |(kind, range)| Some((kind, source.get(range)?)))
}

/// The keyword that gives the kind of `item`, such as `fn` or `impl`, or `!` for a macro, and the name after it.
pub(super) fn head(item: SyntaxNode<'_>) -> (&[u8], Option<&[u8]>) {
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

/// The trait that the `impl` `item` implements, when it names one, and its self type.
pub(super) fn header(item: SyntaxNode<'_>) -> Option<(Option<SyntaxNode<'_>>, SyntaxNode<'_>)> {
    let mut types = item.child_nodes().filter(|node| node.kind() == NodeKind::Type);
    let first = types.next().filter(|_| head(item).0 == b"impl")?;
    Some(types.next().map_or((None, first), |this| (Some(first), this)))
}

/// The bytes of the last name of the path of the type `ty`, also behind a reference. Another type, such as a tuple, has
/// none.
pub(super) fn type_name(ty: SyntaxNode<'_>) -> Option<Range<usize>> {
    let inner = ty.child_nodes().next()?;
    let names = inner.children().filter_map(|child| match child {
        Element::Token(Kind::Ident | Kind::RawIdent, range) => Some(range),
        Element::Token(..) | Element::Node(_) => None,
    });
    match inner.kind() {
        NodeKind::Path => names.last(),
        NodeKind::Type if ty.text().starts_with(b"&") => type_name(inner),
        _ => None,
    }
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
pub(super) fn members(item: SyntaxNode<'_>) -> Option<Range<usize>> {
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
    /// The function `item` with the body `block`.
    fn of(item: SyntaxNode<'_>, block: SyntaxNode<'_>) -> Self {
        let body = block.range();
        let tokens: Vec<_> = (significant(item).into_iter())
            .filter(|(_, range)| range.start >= body.start)
            .collect();
        Self {
            item: item.range(),
            body,
            start: usize::MAX,
            added: Vec::new(),
            changed: false,
            clean: true,
            locals: Locals::of(item),
            members: after_dots(&tokens),
        }
    }

    /// Finds the syntax errors of `tree` outside the new statements, and each new local that takes a name of the code
    /// after its statement.
    fn settle(&mut self, tree: &SyntaxTree<'_>) {
        // The error of a new statement with no `;` can have the place of the token after it.
        let own = |at: usize| {
            (self.added.iter()).any(|(added, whole)| {
                let gap = tree.source().get(added.end..at).unwrap_or_default();
                *whole && added.start <= at && gap.iter().all(u8::is_ascii_whitespace)
            })
        };
        self.clean = !(tree.diagnostics().iter()).any(|error| {
            let (start, end) = (error.range.start, error.range.end);
            error.rejects_parse() && start < self.item.end && self.item.start <= end && !own(start)
        });
        let new = |name: &Range<usize>| self.added.iter().any(|(added, _)| holds(added, name));
        let locals = (0..).map_while(|index| Some((index, self.locals.get(index)?)));
        let taken = locals
            .filter(|(_, local)| new(&local.name))
            .filter_map(|(index, _)| self.locals.names(index).find(|name| !new(name)))
            .map(|name| name.start)
            .min();
        self.start = taken.map_or(self.start, |taken| self.start.min(taken));
        self.changed |= taken.is_some();
    }

    /// Whether a new statement names local number `index`.
    pub(super) fn adds(&self, index: usize) -> bool {
        let new = |name: Range<usize>| self.added.iter().any(|(added, _)| holds(added, &name));
        self.locals.names(index).any(new)
    }
}

/// The tokens of `node` other than whitespace and comments.
fn significant(node: SyntaxNode<'_>) -> Vec<(Kind, Range<usize>)> {
    (node.tokens())
        .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
        .collect()
}

/// Each token of an edited text that the alignment gives a saved token which belongs to an equal token, with that other
/// token.
type Moved = Vec<(Range<usize>, Range<usize>)>;

/// The tokens that a change adds, as a range of indices in `tokens`. They can have other places that give the same text.
/// The token before them can equal their last token, as the `let` before a new `let` statement does, and the token
/// after them can equal their first one. The alignment knows one of those places.
struct Added<'t> {
    source: &'t [u8],
    tokens: &'t [(Kind, Range<usize>)],
    range: Range<usize>,
}

impl<'t> Added<'t> {
    fn of(source: &'t [u8], tokens: &'t [(Kind, Range<usize>)], bytes: &Range<usize>) -> Self {
        let first = tokens.partition_point(|(_, token)| token.start < bytes.start);
        let last = tokens.partition_point(|(_, token)| token.end <= bytes.end);
        Self {
            source,
            tokens,
            range: first..last.max(first),
        }
    }

    /// Each place of the tokens, that of the alignment first.
    fn places(&self) -> impl Iterator<Item = Range<usize>> {
        let Range { start, end } = self.range;
        let word = |at: usize| self.source.get(self.tokens.get(at)?.1.clone());
        let back = (1..=start).take_while(move |&back| start < end && word(start - back) == word(end - back));
        let ahead =
            (0..self.tokens.len() - end).take_while(move |&by| start < end && word(start + by) == word(end + by));
        std::iter::once(self.range.clone())
            .chain(back.map(move |back| start - back..end - back))
            .chain(ahead.map(move |by| start + by + 1..end + by + 1))
    }

    /// The bytes of the tokens at `place`.
    fn bytes(&self, place: &Range<usize>) -> Option<Range<usize>> {
        let tokens = self.tokens.get(place.clone())?;
        Some(tokens.first()?.1.start..tokens.last()?.1.end)
    }

    /// The tokens whose saved token belongs to an equal token when the added tokens are at `place`.
    fn moved(&self, place: &Range<usize>) -> Moved {
        let Range { start, end } = self.range;
        let (from, to) = if place.start <= start {
            (place.start..start, place.end..end)
        } else {
            (end..place.end, start..place.start)
        };
        let token = |at: usize| Some(self.tokens.get(at)?.1.clone());
        from.zip(to)
            .filter_map(|(from, to)| Some((token(from)?, token(to)?)))
            .collect()
    }
}

/// The blocks of the function body `body`.
fn blocks(body: SyntaxNode<'_>) -> impl Iterator<Item = SyntaxNode<'_>> {
    body.descendants().filter(|node| node.kind() == NodeKind::Block)
}

/// Whether the words `words` of saved code can mean a new item `name`. A path can start with an item of a module. An item
/// of an `impl` of the type `of` comes after `.`, or after that type and `::`. The type is `""` when it is not known.
fn taken(words: &[(Kind, &[u8])], name: &[u8], of: Option<&str>) -> bool {
    let word = |at: Option<usize>| at.and_then(|at| words.get(at)).map(|(_, word)| *word);
    (0..words.len())
        .filter(|&at| matches!(words[at], (Kind::Ident | Kind::RawIdent, word) if word == name))
        .any(|at| {
            let [first, second, third] = [1, 2, 3].map(|back| word(at.checked_sub(back)));
            let path = (first, second) == (Some(b":"), Some(b":"));
            match of {
                None => !path && !matches!(first, Some(b"." | b"fn")),
                Some(of) if path => {
                    of.is_empty()
                        || third.is_some_and(|holder| holder == of.as_bytes() || matches!(holder, b"Self" | b">"))
                }
                Some(_) => first == Some(b"."),
            }
        })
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

/// Whether a change of `attribute` keeps each name: a documentation comment, which has no word, an inert attribute, or
/// one of [`NEW`] on an item that the change adds or removes as a whole (`whole`).
fn kept(attribute: SyntaxNode<'_>, whole: bool) -> bool {
    let known = |path: Vec<u8>| INERT.contains(&path.as_slice()) || whole && NEW.contains(&path.as_slice());
    words(attribute).next().is_none() || spellings(attribute).next().is_some_and(known)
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
            moved: Vec::new(),
            functions: Vec::new(),
            items: Vec::new(),
            names: BTreeSet::new(),
            added: BTreeSet::new(),
            outside: false,
            blocked: Vec::new(),
            dotted: Vec::new(),
            lines,
        };
        let sides = [Side::of(&old), Side::of(&new)];
        let [saved, open] = &sides;
        for change in edit.alignment.changes().to_vec() {
            if edit.in_body(&old, &new, &change) || edit.adds(&sides, &change) {
                continue;
            }
            edit.outside = true;
            for (side, range, edited) in [(saved, &change.old, false), (open, &change.new, true)] {
                if let Some(reason) = edit.changed(side, range, edited) {
                    return Change::Other(reason);
                }
            }
        }
        for function in &mut edit.functions {
            function.settle(&new);
        }
        if edit.outside {
            edit.names.extend(edit.added.iter().cloned());
            // Each name of the open text with a changed spelling, and each name after `.`, in source order.
            let source = new.source();
            edit.blocked = (open.tokens.iter())
                .filter(|(kind, range)| {
                    matches!(kind, Kind::Ident | Kind::RawIdent)
                        && source.get(range.clone()).is_some_and(|word| edit.names.contains(word))
                })
                .map(|(_, range)| range.clone())
                .collect();
            edit.dotted = after_dots(&open.tokens);
            edit.items.sort_by_key(|item| item.start);
        }
        Change::Edited(Box::new(edit))
    }

    /// Adds `change` to its function when it lies inside the body of one function in both versions and touches no item
    /// there. Returns whether it does.
    fn in_body(&mut self, old: &SyntaxTree<'_>, new: &SyntaxTree<'_>, change: &rsc_syntax::Change) -> bool {
        let plain = |block: SyntaxNode<'_>, range: &Range<usize>| {
            !(block.descendants()).any(|node| node.kind() == NodeKind::Item && overlap(&node.range(), range))
        };
        let (Some((_, saved)), Some((item, block))) = (function(old, &change.old), function(new, &change.new)) else {
            return false;
        };
        let brace = |block: SyntaxNode<'_>| block.range().start..block.range().start + 1;
        if self.alignment.new_range(brace(saved)) != Some(brace(block))
            || !plain(saved, &change.old)
            || !plain(block, &change.new)
        {
            return false;
        }
        let added = (change.old.is_empty())
            .then(|| self.statements(saved, block, &change.new))
            .flatten();
        let added = added.map(|(range, whole, moved)| {
            self.moved.extend(moved);
            (range, whole)
        });
        let index = (self.functions.iter()).position(|function| function.item == item.range());
        let index = index.unwrap_or_else(|| {
            self.functions.push(Function::of(item, block));
            self.functions.len() - 1
        });
        let function = &mut self.functions[index];
        let start = match &added {
            Some((_, true)) => usize::MAX,
            // A statement with no end yet: only the code after it can change.
            Some((added, false)) => added.end,
            None => change.new.start,
        };
        function.start = function.start.min(start);
        function.changed |= added.is_none();
        function.added.extend(added);
        true
    }

    /// The statements that the change of the bytes `range` of the body `block` adds between two statements of the saved
    /// body `saved`, whether each one is whole, and the tokens that [`Added::moved`] gives.
    fn statements(
        &self,
        saved: SyntaxNode<'_>,
        block: SyntaxNode<'_>,
        range: &Range<usize>,
    ) -> Option<(Range<usize>, bool, Moved)> {
        let tokens = significant(block);
        let added = Added::of(block.source(), &tokens, range);
        // A place between two statements: after the `{` of a block, or after the `;` or the `}` of a statement.
        let between = |at: usize| {
            blocks(saved).any(|block| {
                block.range().start + 1 == at
                    || (block.child_nodes()).any(|node| {
                        node.range().end == at && (node.text().ends_with(b";") || node.text().ends_with(b"}"))
                    })
            })
        };
        let whole = |range: &Range<usize>| {
            blocks(block).any(|inner| {
                let statements: Vec<_> = inner.child_nodes().map(SyntaxNode::range).collect();
                let last = statements.iter().position(|statement| statement.end == range.end);
                // A new last value changes the type of a block inside the body.
                let value = last.is_some_and(|last| last + 1 == statements.len())
                    && block.source().get(range.end - 1) != Some(&b';')
                    && inner.range() != block.range();
                last.is_some() && !value && statements.iter().any(|statement| statement.start == range.start)
            })
        };
        let mut found = added.places().filter_map(|place| {
            // The saved token before the place, which can belong to an equal token.
            let before = &tokens.get(place.start.checked_sub(1)?)?.1;
            let moved = added.moved(&place);
            let saved = (moved.iter().find(|(_, to)| to == before)).map_or(before, |(from, _)| from);
            let at = self.alignment.old_byte(saved.start)? + saved.len();
            let range = added.bytes(&place)?;
            between(at).then(|| (range.clone(), whole(&range), moved))
        });
        let first = found.next()?;
        if first.1 {
            return Some(first);
        }
        Some(found.find(|(_, whole, _)| *whole).unwrap_or(first))
    }

    /// Adds the names that `change` binds outside the bodies of [`Edit::in_body`], when it only adds imports or whole
    /// items, and no saved code can mean one of those names. Returns whether it does.
    fn adds(&mut self, [old, new]: &[Side<'_>; 2], change: &rsc_syntax::Change) -> bool {
        // Each token of a change of imports is in a `use` item. An attribute can remove that item.
        let imports = |side: &Side<'_>, range: &Range<usize>| {
            let mut tokens = (side.tokens.iter()).filter(|(_, token)| overlap(token, range));
            let mut attributes = (side.items.iter())
                .filter(|item| overlap(&item.range(), range))
                .flat_map(|&item| attributes(item).map(move |attribute| (attribute, holds(range, &item.range()))));
            tokens.all(|(_, token)| side.imports(token))
                && attributes.all(|(attribute, whole)| !overlap(&attribute.range(), range) || kept(attribute, whole))
        };
        // Each token of new items is in an item that a place of the change holds.
        let added = Added::of(new.tree.source(), &new.tokens, &change.new);
        let whole = |place: Range<usize>| {
            let range = added.bytes(&place)?;
            let held: Vec<_> = (new.items.iter()).filter(|item| holds(&range, &item.range())).collect();
            let covered = |(_, token): &(Kind, Range<usize>)| held.iter().any(|item| holds(&item.range(), token));
            let covered = new.tokens.get(place.clone())?.iter().all(covered);
            covered.then(|| (held, added.moved(&place)))
        };
        let (held, moved) = if imports(old, &change.old) && imports(new, &change.new) {
            (Vec::new(), Vec::new())
        } else if change.old.is_empty()
            && let Some(found) = added.places().find_map(whole)
        {
            found
        } else {
            return false;
        };
        let (before, after) = (old.imported(change.old.start), new.imported(change.new.start));
        // Each new name, with the type of its `impl`.
        let mut names: Vec<(&[u8], Option<String>)> = (after.iter())
            .filter(|import| !before.contains(import))
            .map(|import| (import.name.as_bytes(), None))
            .collect();
        if before.iter().any(|import| !after.contains(import)) || names.iter().any(|(name, _)| *name == b"*") {
            return false;
        }
        let text = std::str::from_utf8(new.tree.source()).unwrap_or_default();
        for item in &held {
            let (range, (kind, name)) = (item.range(), head(**item));
            if matches!(kind, b"!" | b"macro_rules" | b"crate")
                || kind == b"mod" && members(**item).is_none()
                || attributes(**item).any(|attribute| !kept(attribute, true))
            {
                return false;
            }
            let holder = (new.items.iter().map(|outer| (outer.range(), head(*outer).0)))
                .filter(|(outer, _)| *outer != range && holds(outer, &range))
                .max_by_key(|(outer, _)| outer.start);
            let of = match holder {
                Some((_, b"impl")) => Some(implemented(new.tree, text, range.start).unwrap_or_default()),
                Some((_, b"trait")) => Some(String::new()),
                // No saved code reaches a name in a new module or in the body of a new function.
                Some((outer, b"mod" | b"fn")) if held.iter().any(|item| item.range() == outer) => continue,
                _ => None,
            };
            names.extend(name.filter(|_| kind != b"use").map(|name| (name, of)));
        }
        let words: Vec<(Kind, &[u8])> = (old.tokens.iter())
            .filter(|(_, token)| !old.imports(token))
            .filter_map(|(kind, token)| Some((*kind, old.tree.source().get(token.clone())?)))
            .collect();
        let free = !(names.iter()).any(|(name, of)| taken(&words, name, of.as_deref()));
        if free {
            self.added.extend(names.into_iter().map(|(name, _)| name.to_vec()));
            self.moved.extend(moved);
        }
        free
    }

    /// Declines each name of `item`, and the item itself in the open text (`edited`).
    fn whole(&mut self, item: SyntaxNode<'_>, edited: bool) {
        self.names.extend(spellings(item));
        if edited {
            self.items.push(item.range());
        }
    }

    /// Adds the names and the items that a change of the bytes `range` of `side` can change, outside the bodies of
    /// [`Edit::in_body`]. `edited` for the open text, whose items decline. `Some` with the reason when the change can
    /// change each name of the document.
    fn changed(&mut self, side: &Side<'_>, range: &Range<usize>, edited: bool) -> Option<&'static str> {
        const ATTRIBUTE: &str = "an edit of an attribute can change each name of the document";
        // An inner attribute of the file, such as `#![no_implicit_prelude]`.
        let (tree, items) = (side.tree, &side.items);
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

    /// The byte of the saved file at the place of byte `at` of the edited text ([`Alignment::old_byte`]).
    pub(super) fn saved(&self, at: usize) -> Option<usize> {
        let token = |token: &Range<usize>| token.start <= at && at <= token.end;
        if let Some((from, to)) = self.moved.iter().find(|(_, to)| token(to)) {
            return self.alignment.old_byte(from.start + (at - to.start));
        }
        let new = self.moved.iter().any(|(from, _)| token(from));
        self.alignment.old_byte(at).filter(|_| !new)
    }

    /// The edited bytes of `range` of the saved file, which lies in one token that is not changed
    /// ([`Alignment::new_range`]).
    pub(super) fn placed(&self, range: Range<usize>) -> Option<Range<usize>> {
        let range = self.alignment.new_range(range)?;
        let Some((from, to)) = self.moved.iter().find(|(from, _)| holds(from, &range)) else {
            return Some(range);
        };
        Some(to.start + (range.start - from.start)..to.start + (range.end - from.start))
    }

    /// Whether a new item or import binds `name`, and no saved code can mean it.
    pub(super) fn binds(&self, name: &str) -> bool {
        self.added.contains(name.as_bytes())
    }

    /// Declines a new path of the names `names` when the edit can change what one of them means, except a name that a new
    /// item or import binds. With `typed`, declines when the edit can change the type of a receiver.
    pub(super) fn declines(&self, typed: bool, names: &[&str]) -> Result<(), Diagnostic> {
        let changed = |name: &&str| self.names.contains(name.as_bytes()) && !self.binds(name);
        let reason = match self.outside {
            true if typed => "the type of this receiver can change after the edit",
            true if names.iter().any(changed) => "the edit can change what this name means",
            _ => return Ok(()),
        };
        Err(declined(reason).help("save the file, then ask again"))
    }

    /// Whether no edit can change the type that a receiver has at byte `at` of the edited text.
    pub(super) fn settled(&self, at: usize) -> bool {
        let mut functions = (self.functions.iter()).filter(|function| holds(&function.item, &(at..at)));
        !self.outside && functions.all(|function| at <= function.start)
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
        let Some(saved) = self.saved(at) else {
            let mut new = (self.alignment.changes().iter()).map(|change| &change.new);
            let mut from = self.moved.iter().map(|(from, _)| from);
            let holds = |range: &Range<usize>| range.start <= at && at <= range.end;
            return if new.any(holds) || from.any(holds) {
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

    /// The function with index `index`.
    pub(super) fn function(&self, index: usize) -> Option<&Function> {
        self.functions.get(index)
    }

    /// Each function whose body an edit changes.
    pub(super) fn functions(&self) -> &[Function] {
        &self.functions
    }

    /// The saved byte of the name at byte `at` when each edit of its function adds statements. The code around them keeps
    /// its meaning, also while a new statement has no end.
    pub(super) fn around(&self, at: usize) -> Option<usize> {
        let mut functions = (self.functions.iter()).filter(|function| holds(&function.item, &(at..at)));
        (!self.outside && functions.all(|function| !function.changed)).then(|| self.saved(at))?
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
        let range = self.placed(place.clone())?;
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
