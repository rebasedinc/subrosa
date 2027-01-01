//! The implementations of a name: each impl of a trait or of a type, or each item that implements an item of a trait.
//! The facts name the impl whose header holds a name, and the syntax of its file tells which name of the header is the
//! trait and which one is the self type. An impl of a library has no place in the facts of the project.

use std::collections::{BTreeMap, BTreeSet};

use super::{Facts, Located, edit, ordered, text};
use crate::{
    evidence::collected::{Collected, Place, Target},
    project,
    sys::rt,
};

impl Facts {
    /// The implementations of definition `index` of `first`, in the order of their files and starts. The place of an impl
    /// is its self type, as rust-analyzer gives it: the last name of its path, else the first token.
    pub(super) async fn implementations(&self, runtime: &rt::Context, first: &Collected, index: u32) -> Vec<Located> {
        let definition = first.definitions().at(index);
        let mut places = Vec::new();
        // The first byte of each name in the header of an impl, by its file, so each file is read one time.
        let mut headers = BTreeMap::new();
        for (collected, named) in self.same(first, definition) {
            for generated in collected.implementations() {
                if named.contains(&generated.ty) || generated.of.is_some_and(|of| named.contains(&of)) {
                    places.push(self.located(collected, generated.place));
                }
            }
            for reference in collected.references() {
                if !matches!(reference.target, Target::Definition(target) if named.contains(&target)) {
                    continue;
                }
                let owner = collected.definitions().at(reference.owner);
                if owner.name_place == Some(reference.place) {
                    // The own name of an item of the impl of a trait names the item of the trait.
                    places.push(self.located(collected, reference.place));
                } else if owner.kind == "other" {
                    let file = self.located(collected, reference.place).file;
                    let (.., names) =
                        (headers.entry(file)).or_insert((collected, reference.place.file, BTreeSet::new()));
                    names.insert(reference.place.start as usize);
                }
            }
        }
        for (path, (collected, file, names)) in headers {
            let saved = text(runtime, &[], &path).await;
            let Some(text) = saved.as_ref().and_then(super::Text::utf8) else {
                continue;
            };
            let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(self.edition(&path)));
            for (of, this) in edit::items(&tree).into_iter().filter_map(edit::header) {
                let of = if definition.kind == "trait" { of } else { Some(this) };
                let shown = edit::type_name(this).or_else(|| Some(this.tokens().next()?.1));
                if (of.and_then(edit::type_name)).is_some_and(|name| names.contains(&name.start))
                    && let Some(shown) = shown
                    && let (Ok(start), Ok(end)) = (shown.start.try_into(), shown.end.try_into())
                {
                    places.push(self.located(collected, Place { file, start, end }));
                }
            }
        }
        ordered(places)
    }
}
