//! The definition of the type of a name: of a local, of a field, of the value that a function returns, or of a constant.
//! The facts state each of these types. A field or a call whose type holds a generic parameter, such as `Option<T>`,
//! takes that part from its receiver in the text, as a completion list does.

use std::path::Path;

use super::{Context, Id, Index, Ty, VALUES, chain, dot, function, opening, punct, significant};
use crate::{
    evidence::collected::{Collected, Definition, Place, Target},
    ops::editor::facts::{Facts, Located, edit::Edit},
    project,
    sys::rt,
};

/// The most aliases and constants that a type goes through, as a bound of the walk.
const DECLARED: usize = 8;

/// Whether `path` is a definition that a type can hold without naming it: the allocator of a `Vec`, the hash state of a
/// map, or a marker such as `Sized`.
fn implied(path: &str) -> bool {
    let path: Vec<&str> = path.split("::").collect();
    matches!(
        path[..],
        ["core" | "std", "marker", _] | ["alloc" | "std", .., "Global"] | ["std", .., "RandomState"]
    )
}

impl Index<'_> {
    /// Adds each definition that `ty` names to `found`, the outer one first. A generic parameter names each trait that
    /// bounds it, but none inside the arguments of another type.
    fn names(&self, ty: &Ty, inside: bool, found: &mut Vec<Id>) {
        let sized = |of: &Id| {
            self.defined(of)
                .is_some_and(|(source, def)| source.definitions[def as usize].path.ends_with("::marker::Sized"))
        };
        match ty {
            Ty::Adt(id, parts) => {
                found.push(*id);
                parts.iter().for_each(|part| self.names(part, true, found));
            }
            Ty::Tuple(parts) => parts.iter().for_each(|part| self.names(part, inside, found)),
            Ty::Ref(_, part) | Ty::Ptr(_, part) | Ty::Slice(part) | Ty::Array(part) => self.names(part, inside, found),
            Ty::Projection(_, of, _) => found.push(*of),
            // A `dyn` type has no `Sized`.
            Ty::Bounds(traits, _) if inside && traits.iter().any(sized) => {}
            Ty::Bounds(traits, projections) => {
                found.extend(traits);
                projections.iter().for_each(|(.., part)| self.names(part, true, found));
            }
            Ty::Unknown | Ty::Param(_) | Ty::Str | Ty::Primitive(_) => {}
        }
    }
}

/// The type that the facts state for `target` of `collected`: a type or a trait itself, the enum of a variant, the type of
/// a local or of a field, or the type that a function returns. A constant, an alias and a field of a variant have the
/// types that their declaration names, through at most `depth` declarations.
fn stated(index: &Index<'_>, collected: &Collected, target: Target, depth: usize) -> Ty {
    let id = match target {
        Target::Binding(binding) => return Ty::of(collected, collected.bindings[binding as usize].typed, 0),
        Target::Definition(def) => collected.definitions[def as usize].id,
    };
    let Some((source, def)) = index.defined(&id) else {
        return Ty::Unknown;
    };
    let definition = &source.definitions[def as usize];
    let own = |id| Ty::Adt(id, Vec::new());
    let declared = || {
        let (source, def) = index.sources.iter().filter(|_| depth > 0).find_map(|source| {
            let held = |other: &Definition| other.local && other.id == id;
            Some((*source, source.definitions.iter().position(held)?))
        })?;
        let item = &source.definitions[def];
        let head = |place: Place| {
            (item.head)
                .is_some_and(|head| head.file == place.file && head.start <= place.start && place.end <= head.end)
        };
        let named = (source.references.iter())
            .filter(|named| Some(named.place) != item.name_place)
            .filter(|named| match item.kind {
                "type" => named.owner as usize == def,
                _ => head(named.place),
            });
        let named: Vec<Ty> = (named.map(|named| stated(index, source, named.target, depth - 1))).collect();
        (!named.is_empty()).then_some(Ty::Tuple(named))
    };
    let ty = match definition.kind {
        "struct" | "enum" | "union" | "trait" => Some(own(id)),
        "variant" => {
            let parent = definition.path.rsplit_once("::").map(|(parent, _)| parent);
            let mut held = std::iter::once(source).chain(index.sources.iter().copied());
            held.find_map(|source| {
                let holder = |other: &&Definition| other.kind == "enum" && Some(other.path.as_str()) == parent;
                source.definitions.iter().find(holder)
            })
            .map(|holder| own(holder.id))
        }
        "function" | "method" => function(source, def).map(|function| Ty::of(source, function.output, 0)),
        "field" => (index.sources.iter())
            .find_map(|source| {
                let same = |def: u32| source.definitions[def as usize].id == id;
                let field = source.fields.iter().find(|field| same(field.def))?;
                Some(Ty::of(source, field.ty, 0))
            })
            .or_else(declared),
        // An associated type can have no value, and the facts state no type for an alias of another crate.
        "type" => declared().or_else(|| Some(own(id))),
        "constant" | "static" => declared(),
        _ => None,
    };
    ty.unwrap_or(Ty::Unknown)
}

impl Facts {
    /// The definition of each type and trait that the type of a name holds, the outer one first: of `target`, else of the
    /// local whose name starts at byte `at` of the open text of `document`. `None` when nothing tells that type.
    pub(in crate::ops::editor::facts) async fn type_definitions(
        &self,
        runtime: &rt::Context,
        document: (&Path, &str, Option<&Edit>),
        at: Option<usize>,
        target: Option<(&Collected, Target)>,
    ) -> Option<Vec<Located>> {
        let index = self.index();
        let ty = target.map(|(collected, target)| stated(&index, collected, target, DECLARED));
        // A generic parameter takes its type from the receiver of the text. A local has none in the facts.
        let open = |ty: &Ty| ty.any(|part| matches!(part, Ty::Param(_) | Ty::Projection(..)));
        let ty = match (at, ty) {
            (Some(at), ty) if ty.as_ref().is_none_or(open) => {
                let given = self.inferred(runtime, document, &index, at, ty.is_none()).await;
                given.or(ty)
            }
            (_, ty) => ty,
        };
        let (mut names, mut places) = (Vec::new(), Vec::new());
        index.names(&ty?, false, &mut names);
        for (source, def) in names.iter().filter_map(|id| index.defined(id)) {
            let definition = &source.definitions[def as usize];
            let (holder, best) = self.best(source, definition);
            let Some(place) = best.name_place.map(|place| self.located(holder, place)) else {
                continue;
            };
            if implied(&definition.path) || places.contains(&place) {
                continue;
            }
            // The code of a member can hold a value of a type without its name, so no member has the file of that type.
            if self.files.contains_key(&place.file) || runtime.metadata(place.file.clone()).await.1.is_ok() {
                places.push(place);
            }
        }
        Some(places)
    }

    /// The type of the name at byte `at` of the open text of `document`, from that text: of a `local`, else of the field
    /// after its `.` or of the call of its function.
    async fn inferred(
        &self,
        runtime: &rt::Context,
        document: (&Path, &str, Option<&Edit>),
        index: &Index<'_>,
        at: usize,
        local: bool,
    ) -> Option<Ty> {
        let (file, text, _) = document;
        let edition = self.edition(file);
        let tree = rsc_syntax::parse(text.as_bytes(), project::syntax(edition));
        let tokens = significant(&tree, text.len());
        let name = tokens.iter().position(|(_, range)| range.start == at)?;
        let close = |open: usize, pair: (u8, u8)| {
            let mut ends = (open..tokens.len()).filter(|&end| punct(&tokens, end, pair.1));
            ends.find(|&end| opening(&tokens, end, pair) == Some(open))
        };
        let mut last = name;
        if !local {
            // The arguments of a call can follow a turbofish.
            let generic = punct(&tokens, name + 1, b':') && punct(&tokens, name + 3, b'<');
            let open = if generic { close(name + 3, (b'<', b'>'))? } else { name } + 1;
            if punct(&tokens, open, b'(') {
                last = close(open, (b'(', b')'))?;
            } else if !dot(&tokens, name.checked_sub(1)) {
                return None;
            }
        }
        let chain = chain(text, &tokens, last)?;
        let context = (self.context(runtime, document, (&tree, tokens), edition, chain.start)).await;
        let context = Context { exact: true, ..context };
        Some(self.receiver(&context, index, &chain, VALUES)).filter(|ty| *ty != Ty::Unknown)
    }
}
