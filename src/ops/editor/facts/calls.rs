//! The call hierarchy of a definition: the functions whose code names it, and the definitions that its code calls.
//! The facts hold the definition whose code holds each name, so no text search is necessary. A call of a trait method
//! names the method of the trait, so the callers of a method of an impl are those of the trait method.

use std::{collections::BTreeMap, path::PathBuf};

use super::{Asked, Facts, Located, Open, Symbol, edit};
use crate::{
    evidence::collected::{Collected, File, Target},
    project,
    sys::rt,
};

/// An item of a call hierarchy.
#[derive(Debug)]
pub(crate) struct Call {
    pub(crate) symbol: Symbol,
    /// The bytes of the whole item, with its attributes and its documentation.
    pub(crate) item: Located,
    /// The name at each call, in the file of the code that calls.
    pub(crate) places: Vec<Located>,
}

impl Call {
    pub(super) fn of(symbol: Symbol, places: Vec<Located>) -> Self {
        Self {
            item: symbol.place.clone(),
            symbol,
            places,
        }
    }
}

impl Facts {
    /// The callers of definition `index` of `first`, what its code calls, or its own item, in the order of their files
    /// and starts. Code that uses a function as a value is a caller, as rust-analyzer shows it.
    pub(super) fn calls(&self, first: &Collected, index: u32, asked: Asked) -> Vec<Call> {
        let definition = first.definitions().at(index);
        if matches!(asked, Asked::Item) {
            let (holder, definition) = self.best(first, definition);
            let place = definition.name_place.map(|place| self.located(holder, place));
            return (place.into_iter())
                .filter(|place| self.files.contains_key(&place.file))
                .map(|place| Call::of(Symbol::of(definition, place), Vec::new()))
                .collect();
        }
        let callees = matches!(asked, Asked::Callees);
        let mut calls: BTreeMap<(PathBuf, usize), Call> = BTreeMap::new();
        for (collected, named) in self.same(first, definition) {
            for reference in collected.references() {
                let Target::Definition(target) = reference.target else {
                    continue;
                };
                let (from, to) = if callees {
                    (reference.owner, target)
                } else {
                    (target, reference.owner)
                };
                if !named.contains(&from) || callees && !reference.call {
                    continue;
                }
                let owner = collected.definitions().at(reference.owner);
                // An item with no code, such as a `use` or a type, calls nothing. The own name of a method of an impl
                // also names the method of the trait.
                let code = matches!(owner.kind, "function" | "method" | "constant" | "static");
                let other = collected.definitions().at(to);
                let (true, Some(caller), Some(place)) = (code, owner.name_place, other.name_place) else {
                    continue;
                };
                if caller == reference.place {
                    continue;
                }
                let place = self.located(collected, place);
                if !self.files.contains_key(&place.file) {
                    continue;
                }
                let call = (calls.entry((place.file.clone(), place.range.start)))
                    .or_insert_with(|| Call::of(Symbol::of(other, place), Vec::new()));
                // The body of a macro can be in another file.
                if caller.file == reference.place.file {
                    call.places.push(self.located(collected, reference.place));
                }
            }
        }
        // The lib and the test compile of a crate give each call.
        for call in calls.values_mut() {
            call.places.sort_by_key(|place| place.range.start);
            call.places.dedup();
        }
        calls.into_values().collect()
    }

    /// Gives each of `calls`, which come in the order of their files, the bytes of its whole item in the documents `open`
    /// and in the saved files.
    pub(super) async fn whole(&self, runtime: &rt::Context, open: &[Open<'_>], calls: &mut [Call]) {
        for calls in calls.chunk_by_mut(|a, b| a.symbol.place.file == b.symbol.place.file) {
            let file = calls[0].symbol.place.file.clone();
            let source = super::text(runtime, open, &file).await;
            let Some(text) = source.as_ref().and_then(super::Text::utf8) else {
                continue;
            };
            let Some(lines) = File::of(text) else { continue };
            let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(self.edition(&file)));
            for call in calls {
                if let Some(item) = edit::item(&tree, &call.symbol.place.range)
                    && let (Ok(start), Ok(end)) = (item.range().start.try_into(), item.range().end.try_into())
                {
                    call.item = Located {
                        file: file.clone(),
                        range: item.range(),
                        points: [lines.point(start), lines.point(end)],
                    };
                }
            }
        }
    }
}
