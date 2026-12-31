//! The names that complete a name of the open text, and the imports that a quick fix offers. The type engine gives each
//! name that the place can have ([`super::drafts`]): one in scope, one of a type, a module or an enum, and one that needs
//! an import. One order ranks them.

use std::{cell::LazyCell, cmp::Reverse, collections::BTreeSet, ops::Range, path::Path, sync::Arc};

use rsc_analysis::{
    draft::{Drafts, IMPORTS, Offer, What},
    store::Kind as Of,
};
use rsc_syntax::{Edition, Kind, NodeKind, SyntaxNode, SyntaxTree};

use super::{
    Answer, Changes, Completion, Facts, Import, Known, Open, declined,
    drafts::{Counts, Drawn, called, words},
    edit::{Change, Reach, significant},
    name_start,
    uses::Uses,
};
use crate::{
    diagnostic::Diagnostic, evidence::collected::File, model::hash::FastMap, ops::editor::syntax::Document, project,
    sys::rt,
};

/// A completion list holds at most this number of names. A longer list is incomplete, so the client asks again.
const COMPLETIONS: usize = 256;
/// The keywords that start a name with no path in a function body, at the start of an item, and elsewhere.
const BODY: &[&str] = &[
    "async", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for", "if",
    "impl", "in", "let", "loop", "match", "mod", "move", "mut", "ref", "return", "self", "static", "struct", "super",
    "trait", "true", "type", "unsafe", "use", "while",
];
const ITEM: &[&str] = &[
    "async", "const", "crate", "enum", "extern", "fn", "impl", "mod", "pub", "self", "static", "struct", "super",
    "trait", "type", "unsafe", "use",
];
const OUTSIDE: &[&str] = &[
    "crate", "dyn", "fn", "for", "impl", "mut", "self", "super", "unsafe", "where",
];

/// Where a name stands in an open document.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Spot {
    /// No name completes: in a comment, a literal or a lifetime, or where the name is new.
    Nothing,
    /// After a `.` or a `::`.
    Member,
    /// The start of an item outside a function body. A keyword or a macro completes.
    Item,
    /// Another place outside a function body, such as a type.
    Outside,
    /// A function body.
    Body,
}

/// A name to complete.
struct Query {
    /// The typed letters.
    typed: String,
    /// The typed letters in lower case.
    letters: String,
    cased: bool,
    pattern: Vec<char>,
    /// The first byte of the name in the open text, and the number of the bytes after the name.
    start: usize,
    after: usize,
}

/// The names of a list with the insertions that import each one, the best name first, and whether the list misses names.
pub(super) type Listed = (Vec<(Offer, Vec<(usize, String)>)>, bool);

/// An import that a quick fix offers: its path, and each insertion that adds it to the open text.
type Fix = (String, Vec<(usize, String)>);

impl Query {
    /// The name that ends at byte `at` of the open text `text`.
    fn new(text: &str, at: usize) -> Self {
        let end = at.min(text.len());
        let start = name_start(text.as_bytes(), end);
        let typed = text.get(start..end).unwrap_or_default().to_owned();
        Self {
            letters: typed.to_lowercase(),
            cased: typed.contains(char::is_uppercase),
            pattern: typed.chars().collect(),
            typed,
            start,
            after: text.len() - end,
        }
    }

    fn range(&self) -> Range<usize> {
        self.start..self.start + self.typed.len()
    }

    /// The list from the definitions of a draft. `None` when nothing tells what stands before the name.
    fn answer(&self, drafts: &mut Drafts<'_>, (draft, tree, uses): Drawn<'_>) -> Option<Listed> {
        let near = |name: &str| rank(&self.letters, name).is_some();
        let offers = drafts.offers(draft, &near, &|name| self.distant(name))?;
        // A name with an import can need three letters ([`Self::distant`]), so the client asks again until the third one. No
        // name after a `::` needs an import.
        let path = tree
            .source()
            .get(..self.start)
            .is_some_and(|before| before.ends_with(b"::"));
        let cut = !path && self.letters.chars().nth(2).is_none();
        Some(self.list((offers, cut), (tree, uses)))
    }

    /// The list of `offers` and of the keywords. `cut` tells that `offers` lacks some names. `tree` can have another name
    /// at the cursor, and `uses` gives the uses of a name after a `.` or a `::` in the other files of the crate.
    ///
    /// The better match of the typed letters comes first, then a name in scope, then one with their case. Then the place
    /// decides: a name that it can take, one with the name of the field, the `let` or the parameter there, one with the
    /// type that it takes, and a field. Then the code decides: the function or the constant of this type that the text
    /// before the cursor used last, else the one that the crate uses most. Then a local comes before an item, and a
    /// function before a method. The last use of the name before the cursor and its uses in the crate decide the rest.
    fn list(
        &self,
        (mut offers, cut): (Vec<Offer>, bool),
        (tree, uses): (&SyntaxTree<'_>, &dyn Fn(u64) -> u32),
    ) -> Listed {
        let (start, text) = (self.start, str::from_utf8(tree.source()).unwrap_or_default());
        let end = text.len() - self.after;
        let spot = spot(tree, &(start..end));
        if spot == Spot::Nothing {
            return (Vec::new(), false);
        }
        let imports = offers.iter().filter(|offer| offer.import.is_some()).count();
        // Each type has the methods of `Borrow` and `BorrowMut`.
        let common = |path: &str| matches!(path.split_once("::"), Some((_, "borrow::Borrow" | "borrow::BorrowMut")));
        offers.retain(|offer| {
            let item = spot != Spot::Item || offer.what == What::Item(Of::Macro);
            item && !(offer.method && offer.import.as_deref().is_some_and(common))
        });
        let keywords = match spot {
            // A name of a struct expression or a pattern is that of a field.
            _ if offers.iter().any(|offer| offer.what == What::Item(Of::Field)) => &[],
            Spot::Body => BODY,
            Spot::Item => ITEM,
            Spot::Outside => OUTSIDE,
            Spot::Member | Spot::Nothing => &[],
        };
        let keywords = keywords.iter().filter(|word| {
            let known = tree.edition() != Edition::E2015 || **word != "async";
            known && rank(&self.letters, word).is_some()
        });
        offers.extend(keywords.map(|word| Offer {
            name: (*word).to_owned(),
            what: What::Keyword,
            method: false,
            holder: Of::Other,
            path: String::new(),
            steps: usize::MAX,
            import: None,
            suits: false,
            fits: false,
            named: false,
        }));
        let more = cut || imports == IMPORTS || offers.len() > COMPLETIONS;
        if offers.len() <= 1 && offers.first().is_none_or(|offer| offer.import.is_none()) {
            return (offers.into_iter().map(|offer| (offer, Vec::new())).collect(), more);
        }
        // Each name has one entry for its last position before the cursor and its member uses.
        // Zero means no preceding occurrence. Ignore the name at the cursor.
        let mut local = FastMap::<_, (u32, u32)>::default();
        let mut number = 0;
        words(tree, |name, at, follows| {
            if at < start || follows && at != start {
                let (last, count) = local.entry(Counts::key(name)).or_default();
                *count += u32::from(follows);
                if at < start {
                    number += 1;
                    *last = number;
                }
            }
        });
        let of = text
            .get(..start)
            .and_then(|before| before.strip_suffix("::"))
            .unwrap_or_default();
        let of = of.get(name_start(of.as_bytes(), of.len())..).unwrap_or_default();
        let usage = |name: &str| {
            let key = Counts::key(name.as_bytes());
            let (last, count) = local.get(&key).copied().unwrap_or_default();
            (Reverse(last), count + uses(key))
        };
        let mut member = format!("{of}::");
        let prefix = member.len();
        let mut order: Vec<_> = offers
            .iter()
            .enumerate()
            .map(|(index, offer)| {
                let name = offer.name.as_str();
                member.truncate(prefix);
                member.push_str(name);
                let (near, count) = usage(name);
                let (latest, total) = usage(&member);
                // Many types have `from` and `default`, so the uses of a name of a trait tell less.
                let scale = if offer.holder == Of::Trait { 1 } else { 16 };
                (
                    (
                        rank(&self.letters, name),
                        offer.import.is_some(),
                        !name.starts_with(&self.typed),
                    ),
                    (
                        !offer.suits,
                        !offer.named,
                        !offer.fits,
                        offer.what != What::Item(Of::Field),
                    ),
                    (latest, Reverse(total)),
                    (offer.what != What::Local, offer.method),
                    (near, Reverse(count.saturating_mul(scale)), offer.steps),
                    name,
                    index,
                )
            })
            .collect();
        if order.len() > COMPLETIONS {
            order.select_nth_unstable(COMPLETIONS);
            order.truncate(COMPLETIONS);
        }
        order.sort_unstable();
        let indices: Vec<_> = order.into_iter().map(|key| key.6).collect();
        let mut offers: Vec<_> = offers.into_iter().map(Some).collect();
        let items = LazyCell::new(|| Uses::of(tree, text, start));
        let place = |at: usize| if at < end { at } else { at - end + self.range().end };
        let names = indices.into_iter().map(|index| {
            let offer = offers[index].take().expect("each ranked offer occurs once");
            let path = offer
                .import
                .iter()
                .flat_map(|path| items.add(&path.split("::").collect::<Vec<_>>()));
            let edits = path.map(|(at, added)| (place(at), added)).collect();
            (offer, edits)
        });
        (names.collect(), more)
    }

    /// The order of the name `name` of an item that is not in scope, or none for a name that the list leaves out. There are
    /// many such items. So each letter follows the letter before it or starts a word of the name, and fewer than three
    /// letters match only the start of the name. With an upper-case letter, each letter has its case.
    fn distant(&self, name: &str) -> Option<usize> {
        let (typed, rank) = (
            &*self.typed,
            rank(&self.letters, name).filter(|_| !self.letters.is_empty())?,
        );
        let matches = match rank {
            2 => self.pattern.len() >= 3 && worded(&self.pattern, name, self.cased),
            _ => !self.cased || name.starts_with(typed),
        };
        matches.then(|| usize::from(rank) << 16 | name.len())
    }
}

/// Whether each letter of `typed` follows the letter before it in `name` or starts a word of `name`, with its case when
/// `cased`.
fn worded(typed: &[char], name: &str, cased: bool) -> bool {
    let mut short = [false; 64];
    let mut long;
    let ends = if typed.len() <= short.len() {
        &mut short[..typed.len()]
    } else {
        long = vec![false; typed.len()];
        &mut long[..]
    };
    // At a word boundary every prefix through the longest match can continue.
    // Within a word only the prefixes that ended at the preceding character can continue.
    let mut longest = 0;
    let mut previous = None;
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        let starts = previous.is_none_or(|before: char| {
            before == '_'
                || c.is_uppercase() && (!before.is_uppercase() || chars.peek().is_some_and(|c| c.is_lowercase()))
        });
        let mut follows = false;
        for (index, (&letter, end)) in typed.iter().zip(ends.iter_mut()).take(longest + 1).enumerate() {
            let matched = (starts || follows) && (c == letter || !cased && c.to_lowercase().eq([letter]));
            follows = std::mem::replace(end, matched);
            if matched {
                longest = longest.max(index + 1);
                if longest == typed.len() {
                    return true;
                }
            }
        }
        previous = Some(c);
    }
    typed.is_empty()
}

/// How `name` matches `query`, which is in lower case, when it holds the letters of `query` in order in any case: 0 for
/// an equal name, 1 for a name that starts with it, 2 for another.
pub(super) fn rank(query: &str, name: &str) -> Option<u8> {
    let mut letters = name.chars().flat_map(char::to_lowercase);
    let mut starts = true;
    for letter in query.chars() {
        starts &= letters.position(|other| other == letter)? == 0;
    }
    Some(match starts {
        true => u8::from(letters.next().is_some()),
        false => 2,
    })
}

/// Where the name at `range` of `tree` stands.
fn spot(tree: &SyntaxTree<'_>, range: &Range<usize>) -> Spot {
    let source = tree.source();
    // The two last tokens before the name, without white space and comments.
    let mut before: [Option<&[u8]>; 2] = [None, None];
    for (kind, token) in tree.root().tokens() {
        if token.start >= range.end {
            break;
        }
        let text = matches!(
            kind,
            Kind::LineComment(_) | Kind::BlockComment(_) | Kind::Literal(_) | Kind::Lifetime | Kind::RawLifetime
        );
        if text && range.end <= token.end {
            return Spot::Nothing;
        }
        let trivia = matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_));
        if token.end <= range.start && !trivia {
            before = [before[1], source.get(token)];
        }
    }
    let body = || {
        let around = |outer: Range<usize>| outer.start < range.start && range.end < outer.end;
        let blocks = tree.root().descendants().filter(|node| node.kind() == NodeKind::Block);
        blocks.map(SyntaxNode::range).any(around)
    };
    match before {
        [Some(b"let"), Some(b"mut")]
        | [
            _,
            Some(b"fn" | b"struct" | b"enum" | b"union" | b"trait" | b"type" | b"mod" | b"const" | b"static" | b"let"),
        ] => Spot::Nothing,
        [Some(b":"), Some(b":")] => Spot::Member,
        // A member after `.` is not a range after `..`.
        [previous, Some(b".")] if previous != Some(b".") => Spot::Member,
        _ if body() => Spot::Body,
        [_, None | Some(b";" | b"{" | b"}" | b"]" | b"pub")] => Spot::Item,
        _ => Spot::Outside,
    }
}

/// The kind name of the collector for `what`, which a definition of the kind `holder` can hold.
pub(super) fn kind(what: What, holder: Of) -> &'static str {
    match what {
        What::Local => "local",
        What::Generic => "type-parameter",
        What::Crate => "crate",
        What::Primitive => "builtin",
        What::Keyword => "keyword",
        What::Item(item) => match item {
            Of::Mod => "module",
            Of::Struct => "struct",
            Of::Union => "union",
            Of::Enum => "enum",
            Of::Variant => "variant",
            Of::Field => "field",
            Of::Fn if matches!(holder, Of::Impl | Of::Trait) => "method",
            Of::Fn => "function",
            Of::Const => "constant",
            Of::Static => "static",
            Of::Trait => "trait",
            Of::Type => "type",
            Of::Macro => "macro",
            _ => "other",
        },
    }
}

/// The bytes of the name at byte `at` that an import can give: the first name of a path, or a method that a call names.
/// `None` for another name, such as that of a field or of a new item.
fn missing(tree: &SyntaxTree<'_>, text: &str, at: usize) -> Option<Range<usize>> {
    let tokens = significant(tree.root());
    let word = |index: usize| tokens.get(index).and_then(|(_, range)| text.get(range.clone()));
    let name = |index: usize| matches!(tokens.get(index), Some((Kind::Ident | Kind::RawIdent, _)));
    let colons = |index: usize| word(index) == Some(":") && word(index + 1) == Some(":");
    let holds = |(_, range): &(Kind, Range<usize>)| range.start <= at && at <= range.end;
    let mut first = (0..tokens.len()).find(|&index| name(index) && holds(&tokens[index]))?;
    while first >= 3 && colons(first - 2) && name(first - 3) {
        first -= 3;
    }
    let range = tokens[first].1.clone();
    let around = tree.root().descendants();
    let around = around.filter(|node| node.range().contains(&range.start));
    let before = [2, 1].map(|count| first.checked_sub(count).and_then(word));
    let gives = match (before, around.last()?.kind()) {
        ([Some(":"), Some(":")], _) => false,
        ([previous, Some(".")], _) if previous != Some(".") => called(text.get(range.end..)?),
        (_, NodeKind::Path) => true,
        // The arguments of a macro have no paths, so the token after the name tells.
        (_, NodeKind::TokenTree) => colons(first + 1) || matches!(word(first + 1), Some("!" | "(" | "{" | "<")),
        _ => false,
    };
    gives.then_some(range)
}

/// The syntax tree of the open text `text`: that of its `document`, else a new one.
fn parsed<'t>(document: Option<&'t Document<'_>>, text: &'t str, edition: project::Edition) -> SyntaxTree<'t> {
    let held = document.and_then(|document| document.items(text.as_bytes(), edition));
    held.unwrap_or_else(|| rsc_syntax::parse(text.as_bytes(), project::syntax(edition)))
}

/// One result for the other open documents. Text numbers are unique within the connection, even after a reopen.
/// The engine verifies the saved files before each request. A new set of compiler facts clears this result.
pub(super) struct Removed {
    texts: Vec<u64>,
    paths: Arc<[String]>,
    _charge: rt::Reservation,
}

impl Facts {
    /// Asks for the names of [`Self::complete`] while the host still checks its inputs, when the last draft of the type
    /// thread was one of the same file. A new plan or a new check makes this answer void.
    pub(crate) async fn ahead(&mut self, open: &[Open<'_>], document: (&Path, &str, Option<&Document<'_>>), at: usize) {
        let thread = self.thread.as_mut().filter(|thread| thread.drew(document.0));
        self.ahead = if let Some(thread) = thread {
            let query = Query::new(document.1, at);
            let range = query.range();
            thread
                .ask(open, document, range, move |drafts, drawn| query.answer(drafts, drawn))
                .await
        } else {
            None
        };
    }

    /// The names that complete the one at byte `at` of `file`, whose open text is `text`, among the documents `open`. A
    /// name with an import comes with the insertions that add it.
    ///
    /// # Errors
    ///
    /// SR8302 for a name after a `.` or a `::` in a file that no current result holds.
    pub(crate) async fn complete(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text): (&Path, &str),
        at: usize,
        document: Option<&Document<'_>>,
    ) -> Result<Answer, Diagnostic> {
        let edition = self.edition(file);
        let ahead = (self.ahead.take()).filter(|_| self.thread.as_ref().is_some_and(|thread| thread.drew(file)));
        let found = match ahead {
            Some(answer) => answer.await.ok(),
            None => {
                let query = Query::new(text, at);
                let range = query.range();
                let ask = move |drafts: &mut Drafts<'_>, drawn: Drawn<'_>| query.answer(drafts, drawn);
                self.drafted(runtime, open, (file, text, document), range, ask).await
            }
        };
        let (names, more) = match found {
            Some(found) => found,
            // Without a type, the list has only the keywords, and the client asks again.
            None => {
                let query = Query::new(text, at);
                let tree = parsed(document, text, edition);
                if !self.files.contains_key(file) && spot(&tree, &query.range()) == Spot::Member {
                    let error = declined("no current check result holds this file");
                    return Err(error.help("save the file, or run `sr check`"));
                }
                query.list((Vec::new(), true), (&tree, &|_| 0))
            }
        };
        let (lines, syntax) = (LazyCell::new(|| File::of(text)), project::syntax(edition));
        let bang = text.as_bytes().get(at) == Some(&b'!');
        let removed = self.removed(runtime, open, file).await;
        let names = names
            .into_iter()
            .filter(|(offer, _)| removed.binary_search(&offer.path).is_err());
        let names = names.map(|(offer, edits)| {
            let kind = kind(offer.what, offer.holder);
            let place = |(at, added)| Some((lines.as_ref()?.point(u32::try_from(at).ok()?), added));
            let import = offer.import.map(|path| Import {
                edits: edits.into_iter().filter_map(place).collect(),
                path,
            });
            Completion {
                raw: kind != "keyword" && keyword(&offer.name, syntax),
                detail: match (&import, &self.thread) {
                    (Some(import), _) => format!("use {}", import.path),
                    (None, Some(thread)) => thread.path(&offer.path),
                    (None, None) => offer.path,
                },
                name: if kind == "macro" && !bang {
                    offer.name + "!"
                } else {
                    offer.name
                },
                kind,
                import,
            }
        });
        Ok(Answer::Completions(names.collect(), more))
    }

    /// The path of each item that the edits of the other open documents removed. The type engine has the items of another
    /// crate as its last check read them.
    async fn removed(&mut self, runtime: &rt::Context, open: &[Open<'_>], file: &Path) -> Arc<[String]> {
        let keeps = |path: &Path, number: u64| {
            let held = self.reach.get(path).filter(|held| held.0 == number);
            held.is_some_and(|(_, reach)| matches!(reach, Reach::Same | Reach::Bodies | Reach::Added(_)))
        };
        let others = open
            .iter()
            .filter(|&&(path, number, _)| path != file && !keeps(path, number));
        let others: Vec<Open<'_>> = others.copied().collect();
        if let Some(held) = &self.removed
            && held
                .texts
                .iter()
                .copied()
                .eq(others.iter().map(|&(_, number, _)| number))
        {
            return Arc::clone(&held.paths);
        }
        self.removed = None;
        if others.is_empty() {
            return Arc::default();
        }
        let mut changes = Changes::new();
        self.drafts(runtime, &others, &mut changes).await;
        let mut removed = Vec::new();
        for (path, change) in &changes {
            let (Change::Edited(edit), Some(holders)) = (change, self.files.get(path)) else {
                continue;
            };
            for &(unit, index) in holders {
                let facts = self.known.get(unit).and_then(Known::collected);
                let items = facts
                    .into_iter()
                    .flat_map(|facts| facts.definitions().map(move |item| (facts, item)));
                let gone = items.filter(|(facts, item)| {
                    let place = item.name_place.filter(|place| place.file == index);
                    place.is_some_and(|place| edit.place(self.located(facts, place)).is_none())
                });
                removed.extend(gone.map(|(_, item)| item.path.to_owned()));
            }
        }
        removed.sort_unstable();
        removed.dedup();
        let paths: Arc<[String]> = removed.into();
        // A failed read cannot prove absence. A full buffer budget permits the answer but prevents retention.
        if changes.len() == others.len() && changes.values().all(|change| matches!(change, Change::Edited(_))) {
            let bytes = others.len() * size_of::<u64>()
                + size_of_val(&*paths)
                + paths.iter().map(String::capacity).sum::<usize>();
            if let Ok(charge) = runtime.buffers().reserve(bytes) {
                self.removed = Some(Removed {
                    texts: others.iter().map(|&(_, number, _)| number).collect(),
                    paths: Arc::clone(&paths),
                    _charge: charge,
                });
            }
        }
        paths
    }

    /// The imports that give a definition to the name at byte `at` of the open text `text` of `file`, the nearest crate
    /// first: this one, the members, the standard library, then the others. A name in scope takes none. An import can
    /// bind the trait of a method without its name.
    pub(crate) async fn offers(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text): (&Path, &str),
        at: usize,
        document: Option<&Document<'_>>,
    ) -> Vec<Fix> {
        let tree = parsed(document, text, self.edition(file));
        let Some(range) = missing(&tree, text, at) else {
            return Vec::new();
        };
        let (start, after) = (range.start, text.get(range.end..).unwrap_or_default());
        let name = text
            .get(range.clone())
            .unwrap_or_default()
            .trim_start_matches("r#")
            .to_owned();
        let ask = move |drafts: &mut Drafts<'_>, drawn: Drawn<'_>| {
            drafts.offers(drawn.0, &|own| own == name, &|own| (own == name).then_some(0))
        };
        let mut found = self
            .drafted(runtime, open, (file, text, document), range, ask)
            .await
            .unwrap_or_default();
        let removed = self.removed(runtime, open, file).await;
        // A place that takes a value also takes a macro or a module, before a `!` or a `::`.
        found.retain(|offer| {
            offer.suits
                && removed.binary_search(&offer.path).is_err()
                && match offer.what {
                    What::Item(Of::Macro) => after.starts_with('!'),
                    What::Crate | What::Item(Of::Mod) => after.starts_with("::"),
                    _ => true,
                }
        });
        let Some(mut found) = found
            .into_iter()
            .map(|offer| Some((offer.import?, offer.method)))
            .collect::<Option<Vec<_>>>()
        else {
            return Vec::new();
        };
        let members = self.known.iter().zip(&self.members).filter(|(_, member)| **member);
        let members: BTreeSet<&str> = members.map(|(known, _)| known.record.krate.as_str()).collect();
        let order = |path: &str| match path.split("::").next().unwrap_or_default() {
            "crate" => 0,
            name if members.contains(name) => 1,
            "std" | "core" | "alloc" => 2,
            _ => 3,
        };
        found.sort_by_cached_key(|(path, _)| (order(path), path.matches("::").count(), path.clone()));
        let uses = Uses::of(&tree, text, start);
        let mut fixes = Vec::new();
        for (path, method) in found {
            let unnamed = method.then(|| format!("{path} as _"));
            fixes.extend([Some(path), unnamed].into_iter().flatten().map(|path| {
                let edits = uses.add(&path.split("::").collect::<Vec<_>>());
                (path, edits)
            }));
        }
        fixes
    }
}

/// Whether `name` is a keyword of `edition`.
fn keyword(name: &str, edition: Edition) -> bool {
    rsc_syntax::lex(name.as_bytes(), edition).any(|token| token.kind == Kind::Keyword)
}
