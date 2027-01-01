//! The signature of the function, tuple struct or tuple variant that a call names, while its arguments are typed. The type
//! engine finds the call and its callee in the open text ([`super::drafts`]). When it does not know the callee, the saved
//! facts give the item, if no edit can change what the name means. The text of a signature always comes from the current
//! file of its item, so no signature is that of an earlier text.

use std::{ops::Range, path::Path};

use rsc_analysis::draft::{Called, Drafts};
use rsc_syntax::{Element, Kind, NodeKind, SyntaxTree};

use super::{
    Answer, Asked, Change, Changes, Facts, Open, Position, Symbol, declined, docs, drafts::Drawn, edit_of, fields,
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

/// The bytes of the item, the field or the variant of `tree` with its name at `name`, from its attributes to its body, its
/// value or its `where` clause, and whether it is no item.
pub(super) fn head(tree: &SyntaxTree<'_>, name: &Range<usize>) -> Option<(Range<usize>, bool)> {
    let node = (tree.root().descendants())
        .filter(|node| matches!(node.kind(), NodeKind::Item | NodeKind::Field))
        .filter(|node| node.range().start <= name.start && name.end <= node.range().end)
        .last()?;
    let mut head: Option<Range<usize>> = None;
    for part in node.children() {
        let range = match part {
            Element::Node(node) if node.kind() == NodeKind::Attribute => continue,
            Element::Node(node) if matches!(node.kind(), NodeKind::Block | NodeKind::TokenTree | NodeKind::Where) => {
                break;
            }
            Element::Node(node) => node.range(),
            Element::Token(Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_), _) => continue,
            Element::Token(Kind::Punct(b'{' | b';' | b'='), _) => break,
            Element::Token(_, range) => range,
        };
        head = Some(head.map_or(range.start, |head| head.start)..range.end);
    }
    Some((head?, node.kind() == NodeKind::Field))
}

impl Facts {
    /// The signature of the innermost call whose arguments hold byte `at` of `file`, whose open text is `text`, among
    /// the documents `open`. A call of a closure or of another local has none, and so has a call of an item that nothing
    /// tells before a save.
    ///
    /// # Errors
    ///
    /// SR8302 when an edit removed the item, and when this host has no source of it.
    pub(crate) async fn signature(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text, document): (&Path, &str, Option<&crate::ops::editor::syntax::Document<'_>>),
        at: usize,
    ) -> Result<Answer, Diagnostic> {
        const CALLABLE: &[&str] = &["function", "method", "struct", "variant"];
        let call = |drafts: &mut Drafts<'_>, drawn: Drawn<'_>| drafts.call(drawn.0);
        let called = self.drafted(runtime, open, (file, text, document), at..at, call).await;
        let Some(Called {
            callee,
            name,
            method,
            active,
        }) = called
        else {
            return Ok(Answer::Signature(None));
        };
        let mut changes = Changes::new();
        let own = match &callee {
            Some(callee) => self.written(runtime, open, callee).await,
            None => None,
        };
        let signature = if let (Some(callee), Some((source, place))) = (&callee, own)
            && let Some(text) = source.utf8()
        {
            let edition = self.edition(&place.file);
            let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(edition));
            let of = callee.path.rsplit("::").nth(1).unwrap_or_default();
            head(&tree, &place.range).and_then(|(head, variant)| {
                let kind = if variant { "variant" } else { "" };
                Signature::of(text, (place.range.start, head), (kind, of), edition)
            })
        } else {
            let known = match &callee {
                Some(callee) => self.known(&callee.path, CALLABLE),
                None => match self
                    .position(runtime, open, (file, name.start), Asked::Definition, &mut changes)
                    .await
                {
                    Ok(Position::Saved { at, inside }) => {
                        let edit = edit_of(&changes, file);
                        let found = self
                            .target((file, text, at), Asked::Definition, inside, edit)
                            .unwrap_or_default();
                        found.first().and_then(|&(collected, _, target)| match target {
                            Target::Definition(index) => Some((collected, index)),
                            Target::Binding(_) => None,
                        })
                    }
                    Ok(_) | Err(_) => None,
                },
            };
            match known.and_then(|(collected, index)| self.callable(collected, index)) {
                Some((item, head)) => self.current(runtime, open, changes, item, head).await?,
                None => None,
            }
        };
        Ok(Answer::Signature(signature.map(|mut signature| {
            signature.active = active;
            if method && !signature.parameters.is_empty() {
                signature.parameters.remove(0);
            }
            signature
        })))
    }

    /// The item of definition `index` of `collected` when a call can name it, with the bytes of its head in its saved
    /// file.
    fn callable(&self, collected: &Collected, index: u32) -> Option<(Symbol, Range<usize>)> {
        let (holder, definition) = self.best(collected, collected.definitions().at(index));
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
        Ok(text
            .utf8()
            .and_then(|text| Signature::of(text, (name, head), (item.kind, parent), edition)))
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
    ) -> Result<(super::Text<'o>, usize, Range<usize>), Diagnostic> {
        let (file, mut name) = (&item.place.file, item.place.range.clone());
        let edition = self.edition(file);
        self.changes(runtime, open, &[file], changes).await;
        let missing = || {
            declined(&format!("this host has no source of `{}`", item.name))
                .help("add the `rust-src` component to the toolchain")
        };
        let source = super::text(runtime, open, file).await.ok_or_else(missing)?;
        let text = source.utf8().ok_or_else(missing)?;
        match changes.get(file) {
            None | Some(Change::Same) if matches!(item.kind, "struct" | "variant") => {
                saved.end = fields(text, saved.end, item.kind, edition).unwrap_or(saved.end);
            }
            None | Some(Change::Same) => {}
            Some(Change::Edited(edit)) => {
                let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(edition));
                let moved = (edit.placed(name)).and_then(|name| Some((head(&tree, &name)?.0, name)));
                (saved, name) =
                    moved.ok_or_else(|| declined("an edit changes this item").help("save the file, then ask again"))?;
            }
            Some(Change::Other(reason)) => return Err(declined(reason).help("save it, then ask again")),
        }
        Ok((source, name.start, saved))
    }
}
