//! The signature of the function, tuple struct or tuple variant that a call names, while its arguments are typed. The
//! tokens before the cursor give the call, so it needs no closing parenthesis. The saved facts give the callee when no
//! edit can change what its name means. Else an item of the open text in scope has that name, or its path or the type of
//! its receiver gives it, as in a completion list ([`super::members`]). The text of a signature always comes from the
//! current file of its item, so no signature is that of an earlier text.

use std::{borrow::Cow, ops::Range, path::Path};

use rsc_analysis::Locals;
use rsc_syntax::{Element, Kind, NodeKind, SyntaxNode, SyntaxTree};

use super::{
    super::syntax::Document,
    Answer, Asked, Change, Changes, Facts, Open, Position, Symbol, bodies, declined, docs, edit, edit_of, fields,
    members::{Called, Callee, callee, name_of, significant},
};
use crate::{
    diagnostic::Diagnostic,
    evidence::collected::{Collected, Target},
    project::{self, Edition},
    sys::rt,
};

/// The signature of a call.
#[derive(Debug)]
pub(crate) struct Signature {
    /// Its text, such as `fn area(side: u32) -> u32`.
    pub(crate) label: String,
    /// The bytes of each parameter in `label`. The receiver of a method call is none.
    pub(crate) parameters: Vec<Range<usize>>,
    /// The number of arguments before the cursor.
    pub(crate) active: usize,
    /// The documentation of the item, in Markdown.
    pub(crate) docs: String,
}

impl Signature {
    /// The signature of an item with its name at byte `name` of `text` and its head at `head`: a function without its
    /// body, a whole tuple struct, or a variant of the enum `parent`. The label has no attribute, no visibility and no
    /// comment, and its white space is one space. `None` for an item that no call names.
    pub(super) fn of(
        text: &str,
        (name, head): (usize, Range<usize>),
        (kind, parent): (&str, &str),
        edition: Edition,
    ) -> Option<Self> {
        const STRUCT: &str = "struct ";
        let head = text.get(head)?.trim_end_matches(';');
        // A variant has the syntax of a tuple struct after its keyword.
        let keyword = if kind == "variant" { STRUCT } else { "" };
        let source = format!("{keyword}{head};");
        let tree = rsc_syntax::parse(source.as_bytes(), project::syntax(edition));
        let item = tree.root().child_nodes().find(|node| node.kind() == NodeKind::Item)?;
        let hidden: Vec<Range<usize>> = (item.descendants())
            .filter(|node| matches!(node.kind(), NodeKind::Attribute | NodeKind::Visibility))
            .map(|node| node.range())
            .collect();
        let given: Vec<Range<usize>> = (item.child_nodes())
            .filter(|node| matches!(node.kind(), NodeKind::Parameter | NodeKind::Field))
            .map(|node| node.range())
            .collect();
        let inside = |outer: &Range<usize>, range: &Range<usize>| outer.start <= range.start && range.end <= outer.end;
        let (mut label, mut parameters, mut space) = (String::new(), Vec::new(), false);
        for (kind, range) in item.tokens() {
            if matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)) {
                space = true;
                continue;
            }
            if hidden.iter().any(|hidden| inside(hidden, &range)) {
                continue;
            }
            // The `>` of `->` closes nothing.
            let closes = matches!(kind, Kind::Punct(b')' | b']' | b'>')) && !label.ends_with('-');
            if space && closes && label.ends_with(',') {
                label.pop();
            } else if space && !closes && !label.is_empty() && !label.ends_with(['(', '[', '<']) {
                label.push(' ');
            }
            space = false;
            let start = label.len();
            label.push_str(source.get(range.clone())?);
            if let Some(index) = given.iter().position(|given| inside(given, &range)) {
                if parameters.len() == index {
                    parameters.push(start..start);
                }
                parameters.get_mut(index)?.end = label.len();
            }
        }
        label.truncate(label.trim_end_matches([';', ',', ' ']).len());
        if !label.contains('(') {
            return None;
        }
        if !keyword.is_empty() {
            let shown = format!("enum {parent}::");
            for at in parameters
                .iter_mut()
                .flat_map(|range| [&mut range.start, &mut range.end])
            {
                *at += shown.len() - STRUCT.len();
            }
            label.replace_range(..STRUCT.len(), &shown);
        }
        Some(Self {
            label,
            parameters,
            active: 0,
            docs: docs(text, name),
        })
    }
}

/// The innermost call whose arguments hold byte `at` of `text`, with the `tokens` before that byte: what it calls, and
/// the number of arguments before that byte. An argument of several lines hides the call, as in rust-analyzer: its own
/// code is then of more use than the call around it.
fn call(text: &str, tree: &SyntaxTree<'_>, tokens: &[(Kind, Range<usize>)], at: usize) -> Option<(Callee, usize)> {
    let token = |index: Option<usize>| index.and_then(|index| text.get(tokens.get(index)?.1.clone()));
    let (mut depth, mut ended) = (0_usize, false);
    for (index, (kind, open)) in tokens.iter().enumerate().rev() {
        match kind {
            Kind::Punct(b')' | b']' | b'}') => depth += 1,
            Kind::Punct(b'(' | b'[' | b'{') if depth > 0 => depth -= 1,
            Kind::Punct(b';') if depth == 0 => ended = true,
            // No argument holds the end of a statement, so this call is not complete.
            Kind::Punct(b'(') if ended => return None,
            Kind::Punct(b'(') => {
                let callee = match callee(text, tokens, index)? {
                    Callee::Group | Callee::Macro(..) => continue,
                    callee => callee,
                };
                if let Callee::Path(_, first) = callee {
                    let before = [1, 2, 3].map(|back| token(first.checked_sub(back)));
                    // The declaration of a function or of a tuple struct, and an attribute.
                    if matches!(
                        before,
                        [Some("fn" | "struct"), ..] | [Some("["), Some("#"), _] | [Some("["), Some("!"), Some("#")]
                    ) {
                        return None;
                    }
                }
                let list = (tree.root().descendants())
                    .filter(|node| node.range().start <= open.start && open.end <= node.range().end)
                    .last()?;
                let last = &tokens.last()?.1;
                let several = (list.child_nodes())
                    .filter(|node| open.end <= node.range().start)
                    .filter(|node| node.range().start <= last.start && last.end <= node.range().end)
                    .any(|node| {
                        let record = node.kind() == NodeKind::Aggregate && node.text().ends_with(b"}");
                        node.text().contains(&b'\n') && !record
                    });
                let commas = (list.children())
                    .filter(|child| matches!(child, Element::Token(Kind::Punct(b','), range) if range.end <= at));
                return (!several).then(|| (callee, commas.count()));
            }
            Kind::Punct(b'[' | b'{') => ended = false,
            _ => {}
        }
    }
    None
}

/// The function or the tuple struct `name` of `tree` in scope at byte `at`: an item of a block around it, the innermost
/// first, else of its module.
fn beside<'f>(tree: &SyntaxTree<'_>, at: usize, name: &str) -> Option<Called<'f>> {
    let mut scopes = vec![tree.root()];
    for node in (tree.root().descendants()).filter(|node| node.range().start < at && at < node.range().end) {
        match node.kind() {
            // The names around a module do not reach its body.
            NodeKind::Item if edit::head(node).0 == b"mod" => scopes = vec![node],
            NodeKind::Block => scopes.push(node),
            _ => {}
        }
    }
    let mut items = (scopes.into_iter().rev())
        .flat_map(SyntaxNode::child_nodes)
        .filter(|node| node.kind() == NodeKind::Item);
    items.find_map(|item| {
        let kind = match edit::head(item) {
            (b"fn", Some(found)) if found == name.as_bytes() => "function",
            (b"struct", Some(found)) if found == name.as_bytes() => "struct",
            _ => return None,
        };
        Some(Called::Open(kind, name_of(item, name)?))
    })
}

/// The bytes of the item or of the variant of `tree` with its name at `name`, before its body.
fn head(tree: &SyntaxTree<'_>, name: &Range<usize>) -> Option<Range<usize>> {
    let node = (tree.root().descendants())
        .filter(|node| matches!(node.kind(), NodeKind::Item | NodeKind::Field))
        .filter(|node| node.range().start <= name.start && name.end <= node.range().end)
        .last()?;
    let body = node.child_nodes().find(|child| child.kind() == NodeKind::Block);
    let start = if node.kind() == NodeKind::Field {
        name.start
    } else {
        node.range().start
    };
    Some(start..body.map_or_else(|| node.range().end, |body| body.range().start))
}

impl Facts {
    /// The signature of the innermost call whose arguments hold byte `at` of `file`, whose open text is `text`, among
    /// the documents `open`. A call of a closure or of another local has none.
    ///
    /// # Errors
    ///
    /// SR8302 when an edit can change what the call names, when neither the facts nor the open text tell it, when an
    /// edit removed the item, and when this host has no source of it.
    pub(crate) async fn signature(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text): (&Path, &str),
        at: usize,
        document: Option<&Document<'_>>,
    ) -> Result<Answer, Diagnostic> {
        const NONE: Answer = Answer::Signature(None);
        let edition = self.edition(file);
        let tree = document
            .and_then(|doc| doc.items(text.as_bytes(), edition))
            .unwrap_or_else(|| rsc_syntax::parse(text.as_bytes(), project::syntax(edition)));
        let tokens = significant(&tree, at);
        let Some((callee, active)) = call(text, &tree, &tokens, at) else {
            return Ok(NONE);
        };
        let (names, method) = callee.names();
        let Some(last) = names.last() else { return Ok(NONE) };
        let mut changes = Changes::new();
        let position = self.position(runtime, open, (file, last.start), &mut changes).await;
        let edit = edit_of(&changes, file);
        let saved = match position {
            Ok(Position::Saved { at, inside }) => {
                let found = self.target(runtime, (file, text, at), Asked::Definition, inside, edit);
                found.await.map(|found| found.first().copied())
            }
            Ok(Position::Local { .. }) => return Ok(NONE),
            Ok(Position::Nothing) => Ok(None),
            Err(reason) => Err(reason),
        };
        let called = match saved {
            Ok(Some((.., Target::Binding(_)))) => None,
            Ok(Some((collected, place, Target::Definition(index)))) => {
                // The place can be that of the item itself, such as a variant with its fields.
                let own = collected.definitions[index as usize].name_place == Some(place);
                (!own).then_some(Called::Saved(collected, index))
            }
            Err(reason) if matches!(changes.get(file), Some(Change::Other(_))) => return Err(reason),
            Ok(None) | Err(_) => {
                let document = (file, text, edit);
                self.fresh(runtime, document, (&tree, tokens), edition, &callee).await?
            }
        };
        let signature = match called {
            Some(Called::Open(kind, name)) => {
                let holder = edit::item(&tree, &name).and_then(|item| edit::head(item).1);
                let holder = std::str::from_utf8(holder.unwrap_or_default()).unwrap_or_default();
                head(&tree, &name).and_then(|head| Signature::of(text, (name.start, head), (kind, holder), edition))
            }
            Some(Called::Saved(collected, index)) => match self.callable(collected, index) {
                Some((item, head)) => self.current(runtime, open, changes, item, head).await?,
                None => None,
            },
            None => None,
        };
        Ok(Answer::Signature(signature.map(|mut signature| {
            signature.active = active;
            if method && !signature.parameters.is_empty() {
                signature.parameters.remove(0);
            }
            signature
        })))
    }

    /// The item that `callee` names in the open text, when the saved facts have no such name at its place: an item of
    /// that text in scope, or the item of its path or of the type of its receiver ([`Self::callee`]). `None` for a local.
    ///
    /// # Errors
    ///
    /// SR8302 in a function body, when an edit can change what the callee names, or when nothing tells it.
    async fn fresh(
        &self,
        runtime: &rt::Context,
        document: (&Path, &str, Option<&edit::Edit>),
        (tree, tokens): (&SyntaxTree<'_>, Vec<(Kind, Range<usize>)>),
        edition: Edition,
        callee: &Callee,
    ) -> Result<Option<Called<'_>>, Diagnostic> {
        let ((file, text, edit), (names, method)) = (document, callee.names());
        let Some(at) = names.first().map(|name| name.start) else {
            return Ok(None);
        };
        let spelled: Vec<&str> = names.iter().filter_map(|name| text.get(name.clone())).collect();
        let body = (bodies(tree))
            .filter(|(_, block)| block.range().start < at && at < block.range().end)
            .max_by_key(|(_, block)| block.range().start);
        if let ([name], false) = (spelled.as_slice(), method) {
            // A local hides each item with its name.
            let locals = body.map(|(item, _)| Locals::scope(item, at));
            let mut visible = (locals.iter()).flat_map(|locals| locals.visible().iter().map(|&at| locals.get(at)));
            if visible.any(|local| local.is_some_and(|local| text.get(local.name.clone()) == Some(name))) {
                return Ok(None);
            }
            if let Some(called) = beside(tree, at, name) {
                return Ok(Some(called));
            }
        }
        let bytes: Vec<&[u8]> = spelled.iter().map(|name| name.as_bytes()).collect();
        let free = edit.map_or(Ok(()), |edit| edit.declines(method, &spelled));
        let called = match free.and_then(|()| self.others((file, text), method, &bytes)) {
            Ok(()) => (self.callee(runtime, document, (tree, tokens), edition, callee).await).ok_or_else(|| {
                declined("no saved check tells what this call names").help("save the file, then ask again")
            }),
            Err(reason) => Err(reason),
        };
        match called {
            // The code of an attribute or of a type outside a body calls nothing.
            Err(_) if body.is_none() => Ok(None),
            called => called.map(Some),
        }
    }

    /// The item of definition `index` of `collected` when a call can name it, with the bytes of its head in its saved
    /// file.
    fn callable(&self, collected: &Collected, index: u32) -> Option<(Symbol, Range<usize>)> {
        let (holder, definition) = self.best(collected, &collected.definitions[index as usize]);
        let callable = matches!(definition.kind, "function" | "method" | "struct" | "variant");
        let name = definition.name_place.filter(|_| callable)?;
        let item = Symbol::of(definition, self.located(holder, name));
        Some((item, self.located(holder, definition.head?).range))
    }

    /// The signature of `item` in the current text of its file, whose saved text has its head at `saved`.
    ///
    /// # Errors
    ///
    /// Those of [`Self::headed`].
    async fn current(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        mut changes: Changes,
        item: Symbol,
        saved: Range<usize>,
    ) -> Result<Option<Signature>, Diagnostic> {
        let edition = self.edition(&item.place.file);
        let (text, name, head) = self.headed(runtime, open, &mut changes, (&item, saved)).await?;
        let parent = item.container.rsplit("::").next().unwrap_or_default();
        Ok(Signature::of(&text, (name, head), (item.kind, parent), edition))
    }

    /// The current text of the file of `item`, with the first byte of the name of the item and the bytes of its head
    /// there. The saved text has that head at `saved`.
    ///
    /// # Errors
    ///
    /// SR8302 when an edit removed the item, and when this host has no source of it.
    pub(super) async fn headed<'o>(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'o>],
        changes: &mut Changes,
        (item, mut saved): (&Symbol, Range<usize>),
    ) -> Result<(Cow<'o, str>, usize, Range<usize>), Diagnostic> {
        let (file, mut name) = (&item.place.file, item.place.range.clone());
        let edition = self.edition(file);
        self.changes(runtime, open, &[file], changes).await;
        let Some(text) = super::text(runtime, open, file).await else {
            return Err(declined(&format!("this host has no source of `{}`", item.name))
                .help("add the `rust-src` component to the toolchain"));
        };
        match changes.get(file) {
            None | Some(Change::Same) if matches!(item.kind, "struct" | "variant") => {
                saved.end = fields(&text, saved.end, item.kind, edition).unwrap_or(saved.end);
            }
            None | Some(Change::Same) => {}
            Some(Change::Edited(edit)) => {
                let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(edition));
                let moved = (edit.placed(name)).and_then(|name| Some((head(&tree, &name)?, name)));
                (saved, name) =
                    moved.ok_or_else(|| declined("an edit changes this item").help("save the file, then ask again"))?;
            }
            Some(Change::Other(reason)) => return Err(declined(reason).help("save it, then ask again")),
        }
        Ok((text, name.start, saved))
    }
}
