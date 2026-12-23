//! Auto-import: the items of the project, of its libraries and of the standard library that a `use` item can name. The
//! saved facts give the names of each module, and the saved text of a member decides which of them a module can see.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
};

use rsc_syntax::{Kind, NodeKind, SyntaxTree};

use super::{
    Changes, Completion, Definition, Facts, Import, Library, Open, Sources, bodies, edit::head, members::significant,
    own, placed, uses::Uses,
};
use crate::{
    evidence::collected::{Collected, Export, File},
    model::hash::FastMap,
    project,
    sys::rt,
};

/// The search for the path of one item takes at most this number of steps, each with at most [`DEPTH`] modules.
const STEPS: usize = 64;
/// The most modules of the path of an import.
const DEPTH: usize = 8;
/// One list has at most this number of imports, as that of rust-analyzer.
const LISTED: usize = 100;

/// A crate whose items a file can import.
struct Origin<'f> {
    /// The first name of each path to its items.
    name: &'f str,
    facts: &'f Collected,
    /// The index of its root module.
    root: u32,
    /// The place of its imports beside equal ones: this crate, the members, the standard library, then the others.
    order: u8,
    /// Its facts also hold the names that no other crate can see.
    member: bool,
}

/// An item that a `use` item can bring into scope.
#[derive(Clone)]
pub(super) struct Importable<'f> {
    pub(super) name: &'f str,
    pub(super) definition: &'f Definition,
    /// The names of its path, with the first name of its crate and with its own name.
    pub(super) path: Vec<&'f str>,
    /// [`Origin::order`].
    pub(super) order: u8,
}

/// Each item that a search takes, by its rank, its name and its `DefPathHash`, with its exports: the index of the crate
/// among the [`Origin`]s, and the index of the export there.
type Matches<'f, R> = BTreeMap<(R, &'f str, [u8; 16]), Vec<(usize, u32)>>;
/// Each export that names a module, by that module.
type Above = FastMap<u32, Vec<u32>>;
impl Importable<'_> {
    /// The completion of `name` with this import, whose places are in `file`.
    pub(super) fn completes(&self, (name, kind): (&str, &'static str), uses: &Uses<'_>, file: &File) -> Completion {
        let path = self.path.join("::");
        let point = |(at, added)| Some((file.point(u32::try_from(at).ok()?), added));
        let edits = uses.add(&self.path).into_iter().filter_map(point).collect();
        Completion {
            import: Some(Import {
                path: path.clone(),
                edits,
            }),
            ..Completion::named(name, kind, &format!("use {path}"))
        }
    }
}

/// The saved texts that one search reads, each one time.
type Texts = BTreeMap<PathBuf, Option<rt::Bytes>>;

/// An import that a quick fix offers: its path, and each insertion that adds it to the open text.
pub(crate) type Offer = (String, Vec<(usize, String)>);

impl Facts {
    /// The imports that give a definition to the name at byte `at` of the open text `text` of `file`, the nearest crate
    /// first. The name is the first one of a path, the path starts with it, or a trait gives it to a receiver
    /// ([`Self::method_offers`]). A name in scope takes none, and a list of the names in scope that can miss names gives
    /// none.
    pub(crate) async fn offers(
        &mut self,
        runtime: &rt::Context,
        open: &[Open<'_>],
        (file, text): (&Path, &str),
        at: usize,
        document: Option<&crate::ops::editor::syntax::Document<'_>>,
    ) -> Vec<Offer> {
        let edition = self.edition(file);
        let tree = document
            .and_then(|doc| doc.items(text.as_bytes(), edition))
            .unwrap_or_else(|| rsc_syntax::parse(text.as_bytes(), project::syntax(edition)));
        let mut changes = Changes::new();
        self.drafts(runtime, open, &mut changes).await;
        let Some((range, path, place)) = missing(&tree, text, at) else {
            let document = (file, text, &changes);
            return self.method_offers(runtime, document, &tree, edition, at).await;
        };
        let (Range { start, end }, Some((name, rest))) = (range, path.split_first()) else {
            return Vec::new();
        };
        let name = name.strip_prefix("r#").unwrap_or(name);
        let function = bodies(&tree)
            .filter(|(_, block)| block.range().start < start && end < block.range().end)
            .max_by_key(|(_, block)| block.range().start)
            .map(|(item, _)| item);
        let scope = self
            .in_scope(runtime, (file, text), start..end, edition, &tree, function)
            .await;
        // The list gives a macro its `!`.
        let bound = match place {
            Role::Macro => format!("{name}!"),
            _ => name.to_owned(),
        };
        if scope.missing || scope.names.iter().any(|held| held.name == bound) {
            return Vec::new();
        }
        let wanted = |found: &str, definition: &Definition| {
            let fits = match (definition.kind, place) {
                (kind, Role::Macro) => kind == "macro",
                ("macro", _) => false,
                ("module", _) => !rest.is_empty(),
                (kind, Role::Type) => matches!(kind, "struct" | "enum" | "union" | "trait" | "type"),
                (kind, Role::Pattern) => matches!(kind, "struct" | "union" | "constant"),
                (_, Role::Value) => true,
            };
            (found == name && fits).then_some(())
        };
        let holders = self.files.get(file).map_or(&[][..], Vec::as_slice);
        let (found, _) = self
            .imports((runtime, &changes), (holders, scope.std), scope.module, wanted)
            .await;
        let uses = Uses::of(&tree, text, start);
        // The module holds the next name of the path. A later one can be that of an associated item.
        let next = rest.get(..1).unwrap_or_default();
        let whole = |import: &Importable<'_>| {
            let holder = (import.definition.id, import.definition.path.clone());
            import.definition.kind != "module" || self.descend(Some(holder), next).is_some()
        };
        (found.into_iter())
            .filter(|(_, import)| whole(import))
            .map(|(_, import)| (import.path.join("::"), uses.add(&import.path)))
            .collect()
    }

    /// The crates whose items a file of the results `holders` can import. `std` tells whether its crate has `std`.
    fn origins(&self, holders: &[(usize, u32)], std: bool) -> Vec<Origin<'_>> {
        let known = holders.first().and_then(|&(unit, _)| self.known.get(unit)?.collected());
        let krate = known.and_then(|facts| Origin::of("crate", (facts, own(facts)?), (0, true)));
        let (kernel, mut seen) = (if std { "core" } else { "std" }, BTreeSet::new());
        let linked = (holders.iter())
            .filter_map(|&(unit, _)| self.externs.get(unit))
            .flatten();
        let linked = linked.filter_map(|(name, library)| {
            if [kernel, "alloc", "proc_macro"].contains(&name.as_str()) || !seen.insert(name) {
                return None;
            }
            let member = matches!(library, Library::Member(_));
            let order = match name.as_str() {
                _ if member => 1,
                "std" | "core" => 2,
                _ => 3,
            };
            Origin::of(name, self.library(name, library)?, (order, member))
        });
        krate.into_iter().chain(linked).collect()
    }

    /// The items that `wanted` ranks by their name and definition, the best rank first, each with its best path. Also
    /// whether the list misses items. The path of an item of the crate of `holders` is one that the module `from` can see.
    /// An item that the edits `changes` of the open documents removed is none of them.
    pub(super) async fn imports<R: Copy + Ord>(
        &self,
        (runtime, changes): Sources<'_>,
        (holders, std): (&[(usize, u32)], bool),
        from: Option<&Definition>,
        wanted: impl Fn(&str, &Definition) -> Option<R>,
    ) -> (Vec<(R, Importable<'_>)>, bool) {
        let origins = self.origins(holders, std);
        let mut matches = Matches::new();
        for (index, origin) in origins.iter().enumerate() {
            let definitions = &origin.facts.definitions;
            for (at, export) in (0..).zip(&origin.facts.exports) {
                let target = &definitions[export.target as usize];
                // A module of a member holds each name that it imports. Only its root counts as the source of those.
                let own = target.local || !origin.member || origin.order > 0 && export.parent == origin.root;
                let place = target.name_place.filter(|_| origin.member && target.local);
                let stands = || place.is_none_or(|at| placed(changes, self.located(origin.facts, at)).is_some());
                if own
                    && definitions[export.parent as usize].kind == "module"
                    && !matches!(target.kind, "attribute" | "crate" | "other")
                    && let Some(rank) = wanted(&export.name, target)
                    && stands()
                {
                    matches
                        .entry((rank, &export.name, target.id))
                        .or_default()
                        .push((index, at));
                }
            }
        }
        let (mut found, mut texts) = (Vec::new(), Texts::new());
        let mut above: Vec<Option<Above>> = origins.iter().map(|_| None).collect();
        let cut = matches.len() > LISTED;
        for ((rank, name, _), exports) in matches.into_iter().take(LISTED) {
            let mut best: Option<((bool, usize, u8), Importable<'_>)> = None;
            for (index, origin) in origins.iter().enumerate() {
                let chains: Vec<_> = (exports.iter())
                    .filter(|(of, _)| *of == index)
                    .map(|&(_, at)| vec![at])
                    .collect();
                let Some(&[first]) = chains.first().map(Vec::as_slice) else {
                    continue;
                };
                let above = above[index].get_or_insert_with(|| origin.above());
                if let Some(path) = self.path(runtime, origin, above, chains, from, &mut texts).await {
                    let key = (path.contains(&"prelude"), path.len(), origin.order);
                    if best.as_ref().is_none_or(|(held, _)| key < *held) {
                        let target = origin.facts.exports[first as usize].target;
                        let definition = &origin.facts.definitions[target as usize];
                        best = Some((
                            key,
                            Importable {
                                name,
                                definition,
                                path,
                                order: origin.order,
                            },
                        ));
                    }
                }
            }
            found.extend(best.map(|(_, import)| (rank, import)));
        }
        let key = |import: &Importable<'_>| (import.name.to_owned(), import.order, import.path.len());
        found.sort_by_cached_key(|(rank, import)| (*rank, key(import), import.path.clone()));
        (found, cut)
    }

    /// The names of the best path from the root of `origin` to one of the exports of `chains`, which name one item: a
    /// path with no `prelude` module, then the shortest one, then that of the declarations. `above` gives each export that
    /// names a module.
    async fn path<'f>(
        &self,
        runtime: &rt::Context,
        origin: &Origin<'f>,
        above: &Above,
        chains: Vec<Vec<u32>>,
        from: Option<&Definition>,
        texts: &mut Texts,
    ) -> Option<Vec<&'f str>> {
        let exports = &origin.facts.exports;
        // A module of a member also holds each name that it imports, and a popular item has more of those than one search
        // can read. So the chain with the shortest whole path comes first, when each module has the length of its own path.
        let key = |chain: &[u32], order: usize| {
            let prelude = chain.iter().any(|&at| exports[at as usize].name == "prelude");
            let holder = chain.last().map(|&at| exports[at as usize].parent);
            let modules = holder.map_or(0, |at| origin.facts.definitions[at as usize].path.matches("::").count());
            let imports = chain
                .iter()
                .filter(|&&at| !origin.declares(&exports[at as usize]))
                .count();
            (prelude, chain.len() + modules, imports, order)
        };
        let mut open: BTreeMap<_, _> = (0..).zip(chains).map(|(at, chain)| (key(&chain, at), chain)).collect();
        for step in 1..=STEPS {
            let (_, chain) = open.pop_first()?;
            let holder = exports[*chain.last()? as usize].parent;
            if holder != origin.root {
                let ups = above.get(&holder).into_iter().flatten().filter(|_| chain.len() < DEPTH);
                for (at, &up) in ups.enumerate() {
                    let longer = [chain.as_slice(), &[up]].concat();
                    open.insert(key(&longer, step << 32 | at), longer);
                }
                continue;
            }
            let mut seen = true;
            for &at in chain.iter().filter(|_| origin.member) {
                seen = seen && self.sees(runtime, origin, at, from, texts).await == Some(true);
            }
            if seen {
                let names = chain.iter().rev().map(|&at| exports[at as usize].name.as_str());
                return Some(std::iter::once(origin.name).chain(names).collect());
            }
        }
        None
    }

    /// Whether the module `from` of the member `origin`, or each crate when the member is another one, can see its export
    /// `at`. The saved text states the visibility of an item, and that of each `use` item. `None` when it states none.
    async fn sees(
        &self,
        runtime: &rt::Context,
        origin: &Origin<'_>,
        at: u32,
        from: Option<&Definition>,
        texts: &mut Texts,
    ) -> Option<bool> {
        let export = origin.facts.exports.get(at as usize)?;
        let [holder, target] = [export.parent, export.target].map(|at| &origin.facts.definitions[at as usize]);
        let from = from.filter(|_| origin.order == 0).map(|from| from.path.as_str());
        let sees = |stated: &str| visible(stated, &holder.path, from);
        if let Some(place) = target.name_place.filter(|_| target.local && origin.declares(export)) {
            let (_, text) = self.text(runtime, origin.facts, place.file, texts).await?;
            let before = text.get(..place.start as usize)?;
            if !text
                .get(place.start as usize..place.end as usize)?
                .ends_with(&export.name)
            {
                return None;
            }
            if !before.trim_end().ends_with("macro_rules!") {
                return Some(sees(&super::uses::stated(before)));
            }
        }
        let body = holder.head?;
        let (file, text) = self.text(runtime, origin.facts, body.file, texts).await?;
        let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(self.edition(&file)));
        let [named, globs] = Uses::of(&tree, text, body.start as usize).visibilities(&export.name);
        // An import with no visibility is for its own module, as in rust-analyzer.
        let sees = |stated: &&str| !stated.is_empty() && sees(&stated.split_whitespace().collect::<String>());
        Some(match (named.is_empty(), globs.is_empty()) {
            (false, _) => named.iter().any(sees),
            (true, false) => globs.iter().all(sees),
            // `#[macro_export]` makes a macro of any module a name of the root.
            (true, true) => target.local && target.kind == "macro",
        })
    }

    /// The path and the saved text of the file `index` of `facts`.
    async fn text<'t>(
        &self,
        runtime: &rt::Context,
        facts: &Collected,
        index: u32,
        texts: &'t mut Texts,
    ) -> Option<(PathBuf, &'t str)> {
        let file = super::path(&self.root, &self.packages, &facts.files.get(index as usize)?.name);
        if !texts.contains_key(&file) {
            let (_, read) = runtime.read(file.clone()).await;
            texts.insert(file.clone(), read.ok().and_then(|(_, bytes)| bytes));
        }
        let text = std::str::from_utf8(texts.get(&file)?.as_deref()?).ok()?;
        Some((file, text))
    }
}

impl<'f> Origin<'f> {
    /// The crate of `facts` with the root module `root`.
    fn of(name: &'f str, (facts, root): (&'f Collected, &Definition), (order, member): (u8, bool)) -> Option<Self> {
        let (root, _) = (0..)
            .zip(&facts.definitions)
            .find(|(_, definition)| definition.id == root.id)?;
        Some(Self {
            name,
            facts,
            root,
            order,
            member,
        })
    }

    /// Whether the module of `export` declares the item of `export`, by the paths of both. Else it imports that item.
    fn declares(&self, export: &Export) -> bool {
        let [holder, target] = [export.parent, export.target].map(|at| &self.facts.definitions[at as usize]);
        let below = target.path.strip_prefix(holder.path.as_str());
        below.and_then(|below| below.strip_prefix("::")) == Some(export.name.as_str())
    }

    /// Each export that names a module, by that module.
    fn above(&self) -> Above {
        let mut above = Above::default();
        for (at, export) in (0..).zip(&self.facts.exports) {
            if self.facts.definitions[export.target as usize].kind == "module" {
                above.entry(export.target).or_default().push(at);
            }
        }
        above
    }
}

/// Whether byte `at` of `tree` is in a `use` item, an attribute or a visibility, where no name takes an import.
pub(super) fn closed(tree: &SyntaxTree<'_>, at: usize) -> bool {
    (tree.root().descendants()).any(|node| {
        let held = node.range().start < at && at < node.range().end;
        held && match node.kind() {
            NodeKind::Attribute | NodeKind::Visibility => true,
            NodeKind::Item => head(node).0 == b"use",
            _ => false,
        }
    })
}

/// What the first name of a path must be at its place.
#[derive(Clone, Copy)]
enum Role {
    /// The name before `!`.
    Macro,
    /// A name that stands for a type, or that holds the next name of the path.
    Type,
    /// A pattern names a struct or a constant, else it binds a new local.
    Pattern,
    Value,
}

/// The first name of the path that holds byte `at` of `text`: its range, the names of the path, and its role. `None` for
/// another name, such as that of a field, a method or a new item.
fn missing<'t>(tree: &SyntaxTree<'_>, text: &'t str, at: usize) -> Option<(Range<usize>, Vec<&'t str>, Role)> {
    let tokens = significant(tree, text.len());
    let word = |index: usize| tokens.get(index).and_then(|(_, range)| text.get(range.clone()));
    let name = |index: usize| matches!(tokens.get(index), Some((Kind::Ident | Kind::RawIdent, _)));
    let colons = |index: usize| word(index) == Some(":") && word(index + 1) == Some(":");
    let mut first = (tokens.iter()).position(|(kind, range)| {
        matches!(kind, Kind::Ident | Kind::RawIdent) && range.start <= at && at <= range.end
    })?;
    while first >= 3 && colons(first - 2) && name(first - 3) {
        first -= 3;
    }
    let (mut last, mut path) = (first, vec![word(first)?]);
    while colons(last + 1) && name(last + 3) {
        last += 3;
        path.push(word(last)?);
    }
    let start = tokens.get(first)?.1.start;
    let after = word(last + 1);
    let call = path.len() == 1 && after == Some("!") && word(last + 2) != Some("=");
    // The arguments of a macro have no paths. A name there counts when a path, a call or a literal follows, or the
    // arguments of a type.
    let follows = path.len() > 1 || colons(last + 1) || matches!(after, Some("!" | "(" | "{"));
    let generic = after == Some("<") && path[0].starts_with(char::is_uppercase);
    // The nodes around the name, the outer one first.
    let around: Vec<_> = (tree.root().descendants())
        .filter(|node| node.range().start <= start && start < node.range().end)
        .map(|node| node.kind())
        .collect();
    let role = match around.as_slice() {
        [.., NodeKind::Path | NodeKind::TokenTree] if call => Role::Macro,
        [.., NodeKind::Path] if path.len() > 1 => Role::Type,
        [.., NodeKind::Type, NodeKind::Path] => Role::Type,
        [.., NodeKind::Pattern, NodeKind::Path] => Role::Pattern,
        [.., NodeKind::Path] => Role::Value,
        [.., NodeKind::TokenTree] if path.len() > 1 || generic => Role::Type,
        [.., NodeKind::TokenTree] if follows => Role::Value,
        _ => return None,
    };
    let dot = first.checked_sub(1).and_then(word) == Some(".") && first.checked_sub(2).and_then(word) != Some(".");
    let rooted = first.checked_sub(2).is_some_and(colons);
    (!dot && !rooted && !closed(tree, start)).then(|| (tokens[first].1.clone(), path, role))
}

/// Whether the module `from` of the same crate, or each crate without it, can see an item of the module `holder` whose
/// visibility is `stated`, without white space.
fn visible(stated: &str, holder: &str, from: Option<&str>) -> bool {
    let krate = holder.split("::").next().unwrap_or_default();
    let reach = match stated {
        "pub" => return true,
        "" | "pub(self)" => Some(holder.to_owned()),
        "pub(crate)" => Some(krate.to_owned()),
        "pub(super)" => holder.rsplit_once("::").map(|(parent, _)| parent.to_owned()),
        other => (other.strip_prefix("pub(incrate"))
            .and_then(|rest| rest.strip_suffix(')'))
            .map(|rest| [krate, rest].concat()),
    };
    let below = |reach: String| {
        from?
            .strip_prefix(&reach)
            .map(|rest| rest.is_empty() || rest.starts_with("::"))
    };
    reach.and_then(below) == Some(true)
}
