//! The members after `.` (task 14a, V5 step 2): the fields of the receiver that the module of the cursor can see, then
//! the methods that a call with `.` can name. Those are the methods of its inherent impls, the methods of each trait in
//! scope that it implements, and the methods of each trait that bounds it. Each `Deref` step adds its members, and a
//! member of an earlier step hides a later member with its name, as rustc picks the first.
//!
//! The saved facts give the type of the receiver: the type of a local, a parameter or `self` that the saved file
//! declares, or the type that a signature, a field or an impl of the facts gives to a call, a record literal, a field,
//! `?`, an index or `.await` on such a receiver. A new local, and one whose declaration has an edit, takes the type of
//! its value or of the items of its iterator. An impl applies when its self type matches, and a blanket impl when the
//! receiver implements each trait that bounds it. No other bound of an impl is checked. This module solves no trait goal
//! and infers no closure, so such a part of a type is unknown.

use std::{cell::Cell, ops::Range, path::Path};

use rsc_analysis::{INTEGERS, Local, LocalKind, Locals};
use rsc_syntax::{Element, Kind, Literal, NodeKind, SyntaxNode, SyntaxTree};

use super::{
    Answer, COMPLETIONS, Changes, Completion, Edit, Edition, Facts, PRIMITIVES, Rebound, Saved, Sources, bodies,
    distant,
    edit::head as item_head,
    edit_of,
    imports::{Importable, Offer},
    own, rank,
    uses::Uses,
};
use crate::{
    evidence::collected::{Collected, Definition, File, Function, Target, Type},
    model::hash::FastMap,
    sys::rt,
};

/// The `DefPathHash` of a definition, which names it in each crate.
type Id = [u8; 16];

/// The most `Deref` steps of a receiver, as a bound of the walk.
const STEPS: usize = 8;
/// The deepest projection or bound that a type takes, as a bound of the walk.
const DEPTH: usize = 8;
/// The most locals whose values give the type of a receiver in turn.
const VALUES: usize = 4;
/// The deepest type that the editor reads from the facts.
const NESTED: usize = 16;

/// A type, with each definition by its [`Id`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Ty {
    Unknown,
    Param(u32),
    Adt(Id, Vec<Ty>),
    Ref(bool, Box<Ty>),
    Ptr(bool, Box<Ty>),
    Slice(Box<Ty>),
    Array(Box<Ty>),
    Str,
    Primitive(&'static str),
    Tuple(Vec<Ty>),
    Projection(Box<Ty>, Id, String),
    Bounds(Vec<Id>, Vec<(Id, String, Ty)>),
}

impl Ty {
    /// Type `index` of `collected`.
    pub(super) fn of(collected: &Collected, index: u32, depth: usize) -> Self {
        let Some(ty) = collected.types.get(index as usize).filter(|_| depth < NESTED) else {
            return Self::Unknown;
        };
        let id = |def: &u32| Some(collected.definitions.get(*def as usize)?.id);
        let inner = |index: &u32| Box::new(Self::of(collected, *index, depth + 1));
        let all =
            |types: &[u32]| -> Vec<Self> { (types.iter()).map(|ty| Self::of(collected, *ty, depth + 1)).collect() };
        match ty {
            Type::Unknown => Self::Unknown,
            Type::Param(index) => Self::Param(*index),
            Type::Adt(def, args) => id(def).map_or(Self::Unknown, |id| Self::Adt(id, all(args))),
            Type::Ref(mutable, ty) => Self::Ref(*mutable, inner(ty)),
            Type::Ptr(mutable, ty) => Self::Ptr(*mutable, inner(ty)),
            Type::Slice(ty) => Self::Slice(inner(ty)),
            Type::Array(ty) => Self::Array(inner(ty)),
            Type::Str => Self::Str,
            Type::Primitive(name) => Self::Primitive(name),
            Type::Tuple(types) => Self::Tuple(all(types)),
            Type::Projection(base, of, name) => {
                id(of).map_or(Self::Unknown, |of| Self::Projection(inner(base), of, name.clone()))
            }
            Type::Bounds(traits, projections) => Self::Bounds(
                traits.iter().filter_map(id).collect(),
                (projections.iter())
                    .filter_map(|(of, name, ty)| Some((id(of)?, name.clone(), Self::of(collected, *ty, depth + 1))))
                    .collect(),
            ),
        }
    }

    /// Whether `test` holds for this type or for a part of it.
    fn any(&self, test: fn(&Self) -> bool) -> bool {
        test(self)
            || match self {
                Self::Adt(_, parts) | Self::Tuple(parts) => parts.iter().any(|part| part.any(test)),
                Self::Ref(_, part) | Self::Ptr(_, part) | Self::Projection(part, ..) => part.any(test),
                Self::Slice(part) | Self::Array(part) => part.any(test),
                Self::Bounds(_, projections) => projections.iter().any(|(.., part)| part.any(test)),
                Self::Unknown | Self::Param(_) | Self::Str | Self::Primitive(_) => false,
            }
    }

    /// Whether a part of this type is one that rustc gives to a number without a context.
    pub(super) fn number(&self) -> bool {
        self.any(|part| matches!(part, Self::Primitive("i32" | "f64")))
    }

    fn head(&self) -> Head {
        match self {
            Self::Adt(id, _) => Head::Adt(*id),
            Self::Str => Head::Str,
            Self::Slice(_) => Head::Slice,
            Self::Array(_) => Head::Array,
            Self::Ref(..) => Head::Ref,
            Self::Ptr(..) => Head::Ptr,
            Self::Tuple(types) => Head::Tuple(types.len()),
            Self::Primitive(name) => Head::Primitive(name),
            Self::Bounds(traits, _) => Head::Bounds(traits.first().copied()),
            Self::Param(_) => Head::Param,
            Self::Unknown | Self::Projection(..) => Head::Unknown,
        }
    }

    /// The type with each generic parameter that `binds` holds, and each other one unknown.
    fn subst(&self, binds: &[Option<Self>]) -> Self {
        let all = |types: &[Self]| -> Vec<Self> { types.iter().map(|ty| ty.subst(binds)).collect() };
        match self {
            Self::Param(index) => binds.get(*index as usize).cloned().flatten().unwrap_or(Self::Unknown),
            Self::Adt(id, args) => Self::Adt(*id, all(args)),
            Self::Ref(mutable, ty) => Self::Ref(*mutable, Box::new(ty.subst(binds))),
            Self::Ptr(mutable, ty) => Self::Ptr(*mutable, Box::new(ty.subst(binds))),
            Self::Slice(ty) => Self::Slice(Box::new(ty.subst(binds))),
            Self::Array(ty) => Self::Array(Box::new(ty.subst(binds))),
            Self::Tuple(types) => Self::Tuple(all(types)),
            Self::Projection(base, of, name) => Self::Projection(Box::new(base.subst(binds)), *of, name.clone()),
            Self::Bounds(traits, projections) => Self::Bounds(
                traits.clone(),
                (projections.iter())
                    .map(|(of, name, ty)| (*of, name.clone(), ty.subst(binds)))
                    .collect(),
            ),
            Self::Unknown | Self::Str | Self::Primitive(_) => self.clone(),
        }
    }
}

/// Binds each generic parameter of `pattern` so that it is `ty`, when it can be. An unknown part matches each type.
fn bind(pattern: &Ty, ty: &Ty, binds: &mut Vec<Option<Ty>>) -> bool {
    match (pattern, ty) {
        (Ty::Param(index), _) => {
            let index = *index as usize;
            if binds.len() <= index {
                binds.resize(index + 1, None);
            }
            if binds[index].is_none() {
                binds[index] = Some(ty.clone());
            }
            true
        }
        (Ty::Unknown | Ty::Projection(..), _) | (_, Ty::Unknown) => true,
        (Ty::Adt(a, x), Ty::Adt(b, y)) => a == b && x.iter().zip(y).all(|(x, y)| bind(x, y, binds)),
        (Ty::Ref(m, a), Ty::Ref(n, b)) | (Ty::Ptr(m, a), Ty::Ptr(n, b)) => m == n && bind(a, b, binds),
        (Ty::Slice(a), Ty::Slice(b)) | (Ty::Array(a), Ty::Array(b)) => bind(a, b, binds),
        (Ty::Tuple(a), Ty::Tuple(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| bind(x, y, binds)),
        (Ty::Bounds(a, _), Ty::Bounds(b, _)) => a.first() == b.first(),
        (Ty::Str, Ty::Str) => true,
        (Ty::Primitive(a), Ty::Primitive(b)) => a == b,
        _ => false,
    }
}

/// The kind of a type that selects its impls.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Head {
    Adt(Id),
    Str,
    Slice,
    Array,
    Ref,
    Ptr,
    Tuple(usize),
    Primitive(&'static str),
    /// A type known by its bounds, by its first trait.
    Bounds(Option<Id>),
    /// A generic parameter: the self type of a blanket impl.
    Param,
    Unknown,
}

/// The head of type `index` of `collected`.
fn head(collected: &Collected, index: u32) -> Head {
    let id = |def: &u32| collected.definitions.get(*def as usize).map(|definition| definition.id);
    match collected.types.get(index as usize) {
        Some(Type::Adt(def, _)) => id(def).map_or(Head::Unknown, Head::Adt),
        Some(Type::Str) => Head::Str,
        Some(Type::Slice(_)) => Head::Slice,
        Some(Type::Array(_)) => Head::Array,
        Some(Type::Ref(..)) => Head::Ref,
        Some(Type::Ptr(..)) => Head::Ptr,
        Some(Type::Tuple(types)) => Head::Tuple(types.len()),
        Some(Type::Primitive(name)) => Head::Primitive(name),
        Some(Type::Bounds(traits, _)) => Head::Bounds(traits.first().and_then(id)),
        Some(Type::Param(_)) => Head::Param,
        Some(Type::Unknown | Type::Projection(..)) | None => Head::Unknown,
    }
}

/// The signature of definition `def` of `collected`.
fn function(collected: &Collected, def: u32) -> Option<&Function> {
    let index = (collected.functions)
        .binary_search_by_key(&def, |function| function.def)
        .ok()?;
    collected.functions.get(index)
}

/// The definitions of the standard library that the walk names.
#[derive(Default)]
struct Known {
    deref: Option<Id>,
    into_iterator: Option<Id>,
    index: Option<Id>,
    future: Option<Id>,
    into_future: Option<Id>,
    option: Option<Id>,
    result: Option<Id>,
    string: Option<Id>,
    vec: Option<Id>,
}

/// The facts of one request, with the impls by the head of their self type, the methods of each trait, the fields of
/// each struct or union and the signature of each function, by the [`Id`] of their holder.
struct Index<'f> {
    sources: Vec<&'f Collected>,
    impls: FastMap<Head, Vec<(usize, usize)>>,
    methods: FastMap<Id, Vec<(usize, u32)>>,
    fields: FastMap<Id, Vec<(usize, usize)>>,
    functions: FastMap<Id, (usize, u32)>,
    known: Known,
}

impl<'f> Index<'f> {
    fn new(sources: Vec<&'f Collected>) -> Self {
        let mut index = Self {
            sources,
            impls: FastMap::default(),
            methods: FastMap::default(),
            fields: FastMap::default(),
            functions: FastMap::default(),
            known: Known::default(),
        };
        for (source, collected) in index.sources.iter().enumerate() {
            for (at, implementation) in collected.impls.iter().enumerate() {
                let head = head(collected, implementation.this);
                index.impls.entry(head).or_default().push((source, at));
            }
            for export in &collected.exports {
                let parent = &collected.definitions[export.parent as usize];
                if parent.kind == "trait" && collected.definitions[export.target as usize].kind == "method" {
                    index
                        .methods
                        .entry(parent.id)
                        .or_default()
                        .push((source, export.target));
                }
            }
            for (at, field) in collected.fields.iter().enumerate() {
                let holder = collected.definitions[field.holder as usize].id;
                index.fields.entry(holder).or_default().push((source, at));
            }
            for function in &collected.functions {
                let id = collected.definitions[function.def as usize].id;
                index.functions.entry(id).or_insert((source, function.def));
            }
            for definition in &collected.definitions {
                let slot = match definition.path.as_str() {
                    "core::ops::deref::Deref" => &mut index.known.deref,
                    "core::iter::traits::collect::IntoIterator" => &mut index.known.into_iterator,
                    "core::ops::index::Index" => &mut index.known.index,
                    "core::future::future::Future" => &mut index.known.future,
                    "core::future::into_future::IntoFuture" => &mut index.known.into_future,
                    "core::option::Option" => &mut index.known.option,
                    "core::result::Result" => &mut index.known.result,
                    "alloc::string::String" => &mut index.known.string,
                    "alloc::vec::Vec" => &mut index.known.vec,
                    _ => continue,
                };
                slot.get_or_insert(definition.id);
            }
        }
        index
    }

    /// The definition `id` in the first source that holds it. The source of a function holds its signature.
    fn defined(&self, id: &Id) -> Option<(&'f Collected, u32)> {
        if let Some(&(source, def)) = self.functions.get(id) {
            return Some((self.sources[source], def));
        }
        self.sources.iter().find_map(|&collected| {
            let def = (collected.definitions.iter()).position(|definition| definition.id == *id)?;
            Some((collected, u32::try_from(def).ok()?))
        })
    }

    /// Each impl whose self type has the head of `ty` and matches it, with the generic parameters that the match binds.
    /// A blanket impl comes when `ty` implements each trait that bounds its self type.
    fn applying(
        &self,
        ty: &Ty,
        depth: usize,
    ) -> Vec<(&'f Collected, &'f crate::evidence::collected::Impl, Vec<Option<Ty>>)> {
        let mut found = Vec::new();
        for head in [ty.head(), Head::Param] {
            for &(source, at) in self.impls.get(&head).map_or(&[][..], Vec::as_slice) {
                let collected = self.sources[source];
                let implementation = &collected.impls[at];
                let mut binds = Vec::new();
                if !bind(&Ty::of(collected, implementation.this, 0), ty, &mut binds) {
                    continue;
                }
                let bounded = head != Head::Param
                    || (depth > 0
                        && (implementation.bounds.iter()).all(|bound| {
                            let bound = collected.definitions[*bound as usize].id;
                            self.implements(ty, bound, depth - 1)
                        }));
                if bounded {
                    found.push((collected, implementation, binds));
                }
            }
        }
        found
    }

    /// Whether `ty` implements the trait `of`: a bound names it, or an impl of it applies. Only the impls of `of` are
    /// read, so the walk of the bounds of blanket impls stays small.
    fn implements(&self, ty: &Ty, of: Id, depth: usize) -> bool {
        if let Ty::Bounds(traits, _) = ty {
            return traits.contains(&of);
        }
        for head in [ty.head(), Head::Param] {
            for &(source, at) in self.impls.get(&head).map_or(&[][..], Vec::as_slice) {
                let collected = self.sources[source];
                let implementation = &collected.impls[at];
                let trait_id = implementation
                    .of
                    .map(|trait_def| collected.definitions[trait_def as usize].id);
                if trait_id != Some(of) || !bind(&Ty::of(collected, implementation.this, 0), ty, &mut Vec::new()) {
                    continue;
                }
                let bounded = || {
                    (implementation.bounds.iter())
                        .all(|bound| self.implements(ty, collected.definitions[*bound as usize].id, depth - 1))
                };
                if head != Head::Param || (depth > 0 && bounded()) {
                    return true;
                }
            }
        }
        false
    }

    /// The type that the associated type `name` of the trait `of` takes for `base`: from a bound of `base`, else from
    /// an impl of `of` that applies to it.
    fn project(&self, base: &Ty, of: Id, name: &str, depth: usize) -> Ty {
        if depth == 0 {
            return Ty::Unknown;
        }
        let base = self.normalize(base, depth - 1);
        if let Ty::Bounds(_, projections) = &base {
            let bound = projections
                .iter()
                .find(|(trait_id, bound, _)| *trait_id == of && bound == name);
            return bound.map_or(Ty::Unknown, |(_, _, ty)| self.normalize(ty, depth - 1));
        }
        for (collected, implementation, binds) in self.applying(&base, depth - 1) {
            let Some(trait_def) = implementation.of else { continue };
            if collected.definitions[trait_def as usize].id != of {
                continue;
            }
            if let Some((_, ty)) = implementation.types.iter().find(|(assoc, _)| assoc == name) {
                return self.normalize(&Ty::of(collected, *ty, 0).subst(&binds), depth - 1);
            }
        }
        Ty::Unknown
    }

    /// `ty` with each projection that the facts resolve.
    fn normalize(&self, ty: &Ty, depth: usize) -> Ty {
        if depth == 0 {
            return ty.clone();
        }
        let all = |types: &[Ty]| -> Vec<Ty> { types.iter().map(|ty| self.normalize(ty, depth - 1)).collect() };
        match ty {
            Ty::Projection(base, of, name) => self.project(base, *of, name, depth),
            Ty::Adt(id, args) => Ty::Adt(*id, all(args)),
            Ty::Ref(mutable, ty) => Ty::Ref(*mutable, Box::new(self.normalize(ty, depth - 1))),
            Ty::Ptr(mutable, ty) => Ty::Ptr(*mutable, Box::new(self.normalize(ty, depth - 1))),
            Ty::Slice(ty) => Ty::Slice(Box::new(self.normalize(ty, depth - 1))),
            Ty::Array(ty) => Ty::Array(Box::new(self.normalize(ty, depth - 1))),
            Ty::Tuple(types) => Ty::Tuple(all(types)),
            _ => ty.clone(),
        }
    }

    /// `ty`, then the target of each `Deref` step, then the slice of a last array.
    fn steps(&self, ty: Ty) -> Vec<Ty> {
        let mut steps: Vec<Ty> = Vec::new();
        let mut next = Some(ty);
        while let Some(ty) = next.take().filter(|_| steps.len() < STEPS) {
            next = match &ty {
                Ty::Ref(_, inner) => Some((**inner).clone()),
                Ty::Unknown | Ty::Param(_) => None,
                _ => (self.known.deref)
                    .map(|deref| self.project(&ty, deref, "Target", DEPTH))
                    .filter(|target| *target != Ty::Unknown),
            };
            steps.push(ty);
        }
        if let Some(Ty::Array(element)) = steps.last() {
            let slice = Ty::Slice(element.clone());
            steps.push(slice);
        }
        steps
    }

    /// The methods of the trait `of` that take `self`: the source and the definition of each.
    fn trait_methods(&self, of: Id) -> impl Iterator<Item = (&'f Collected, u32)> + '_ {
        (self.methods.get(&of).map_or(&[][..], Vec::as_slice).iter())
            .map(|&(source, def)| (self.sources[source], def))
            .filter(|&(collected, def)| function(collected, def).is_some_and(|function| function.method))
    }

    /// The members of `ty`, or the first one with the name and the kind of `wanted`: a method when `true`, else a field.
    /// A member of an earlier `Deref` step hides a later member with its name and kind. The list has the fields, then the
    /// methods of inherent impls, then the methods of traits, each group in the order of the steps, and each part of a
    /// step in the order of the fields or by name.
    fn members(&self, ty: Ty, scope: &Scope<'_>, wanted: Option<(&str, bool)>) -> Vec<Member> {
        let mut found: Vec<Member> = Vec::new();
        let add = |found: &mut Vec<Member>, member: Member| {
            let named = wanted.is_none_or(|(name, method)| name == member.name && method == (member.kind == "method"));
            if named && (found.iter()).all(|other| (&other.name, other.kind) != (&member.name, member.kind)) {
                found.push(member);
            }
        };
        // A method of the referent of a reference comes before a method of the reference, as rustc first tries each
        // method whose `self` type is the step.
        let (mut steps, references): (Vec<Ty>, Vec<Ty>) = self
            .steps(ty)
            .into_iter()
            .partition(|step| !matches!(step, Ty::Ref(..)));
        steps.extend(references.into_iter().rev());
        for step in steps {
            // The fields first, in their order.
            match &step {
                Ty::Adt(id, args) => {
                    let binds: Vec<Option<Ty>> = args.iter().cloned().map(Some).collect();
                    for &(source, at) in self.fields.get(id).map_or(&[][..], Vec::as_slice) {
                        let collected = self.sources[source];
                        let field = &collected.fields[at];
                        let definition = &collected.definitions[field.def as usize];
                        if scope.sees(collected, field.visibility) {
                            let ty = Ty::of(collected, field.ty, 0).subst(&binds);
                            add(&mut found, Member::of(definition, "field", ty, true));
                        }
                    }
                }
                Ty::Tuple(types) => {
                    for (at, ty) in types.iter().enumerate() {
                        let member = Member {
                            name: at.to_string(),
                            kind: "field",
                            detail: String::new(),
                            id: None,
                            ty: ty.clone(),
                            inherent: true,
                        };
                        add(&mut found, member);
                    }
                }
                _ => {}
            }
            // Then the methods of the inherent impls, then those of the traits, each group by name.
            let (mut inherent, mut traits) = (Vec::new(), Vec::new());
            let mut implemented = Vec::new();
            for (collected, implementation, binds) in self.applying(&step, DEPTH) {
                match implementation.of {
                    None => {
                        for &def in &implementation.items {
                            let Some(function) = function(collected, def) else {
                                continue;
                            };
                            if function.method && scope.sees(collected, function.visibility) {
                                let output = Ty::of(collected, function.output, 0).subst(&binds);
                                inherent.push(Member::of(&collected.definitions[def as usize], "method", output, true));
                            }
                        }
                    }
                    Some(trait_def) => {
                        let of = collected.definitions[trait_def as usize].id;
                        if scope.traits.contains(&of) && !implemented.contains(&of) {
                            implemented.push(of);
                        }
                    }
                }
            }
            if let Ty::Bounds(bounds, _) = &step {
                for of in bounds {
                    if !implemented.contains(of) {
                        implemented.push(*of);
                    }
                }
            }
            for of in implemented {
                for (collected, def) in self.trait_methods(of) {
                    let output = function(collected, def)
                        .map_or(Ty::Unknown, |function| Ty::of(collected, function.output, 0))
                        .subst(&[Some(step.clone())]);
                    traits.push(Member::of(
                        &collected.definitions[def as usize],
                        "method",
                        output,
                        false,
                    ));
                }
            }
            inherent.sort_by(|a, b| a.name.cmp(&b.name));
            traits.sort_by(|a, b| a.name.cmp(&b.name));
            for member in inherent.into_iter().chain(traits) {
                add(&mut found, member);
            }
            if wanted.is_some() && !found.is_empty() {
                break;
            }
        }
        // A stable sort keeps the order of the steps in each group.
        found.sort_by_key(|member| match member.kind {
            "field" => 0,
            _ if member.inherent => 1,
            _ => 2,
        });
        found
    }

    /// The type of member `name` of `ty`.
    fn member(&self, ty: Ty, name: &str, scope: &Scope<'_>, method: bool) -> Ty {
        let member = self.members(ty, scope, Some((name, method))).into_iter().next();
        member.map_or(Ty::Unknown, |member| self.normalize(&member.ty, DEPTH))
    }
}

/// A member of a receiver, with the type of its value or of the value that it returns.
struct Member {
    name: String,
    kind: &'static str,
    detail: String,
    /// The definition. A field of a tuple has none.
    id: Option<Id>,
    ty: Ty,
    /// A field, or a method of an inherent impl.
    inherent: bool,
}

impl Member {
    fn of(definition: &Definition, kind: &'static str, ty: Ty, inherent: bool) -> Self {
        Self {
            name: definition.name.clone(),
            kind,
            detail: definition.path.clone(),
            id: Some(definition.id),
            ty,
            inherent,
        }
    }
}

/// What the cursor can see: the path of its module, and the traits in scope.
struct Scope<'a> {
    module: Option<&'a str>,
    traits: Vec<Id>,
}

impl Scope<'_> {
    /// Whether the cursor sees an item with `visibility` of `collected`: a public one, or one whose module holds the
    /// module of the cursor.
    fn sees(&self, collected: &Collected, visibility: u32) -> bool {
        let Some(def) = visibility.checked_sub(1) else {
            return true;
        };
        let (Some(module), Some(seen)) = (self.module, collected.definitions.get(def as usize)) else {
            return true;
        };
        (module.strip_prefix(seen.path.as_str())).is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    }
}

/// The part of a receiver before its links.
enum Atom {
    /// A name, such as a local or `self`.
    Name(Range<usize>),
    /// A call of the path of these names, or a record literal of it.
    Call(Vec<Range<usize>>),
    /// A call of the macro of this name.
    Macro(Range<usize>),
    Literal(Literal),
    /// A receiver in parentheses.
    Group(Box<Chain>),
    /// A value of a primitive type: a comparison or a logical operator in parentheses, or a cast to that type.
    Primitive(&'static str),
}

/// A link after the atom of a receiver.
enum Link {
    Field(Range<usize>),
    Method(Range<usize>),
    Try,
    Index,
    Await,
}

/// A receiver: an atom and its links in source order, and the first byte of the atom.
struct Chain {
    atom: Atom,
    links: Vec<Link>,
    start: usize,
}

/// The tokens of `tree` that end at or before byte `end`, without white space and comments.
pub(super) fn significant(tree: &SyntaxTree<'_>, end: usize) -> Vec<(Kind, Range<usize>)> {
    (tree.root().tokens())
        .take_while(|(_, range)| range.end <= end)
        .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
        .collect()
}

/// Whether token `at` is one `.`, not a part of `..`.
fn dot(tokens: &[(Kind, Range<usize>)], at: Option<usize>) -> bool {
    let Some(at) = at else { return false };
    punct(tokens, at, b'.') && !at.checked_sub(1).is_some_and(|before| punct(tokens, before, b'.'))
}

/// The index of the token that opens the group that token `close` closes.
fn opening(tokens: &[(Kind, Range<usize>)], close: usize, (open, shut): (u8, u8)) -> Option<usize> {
    let mut depth = 0_usize;
    for at in (0..=close).rev() {
        match tokens.get(at)?.0 {
            Kind::Punct(byte) if byte == shut => depth += 1,
            Kind::Punct(byte) if byte == open => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// The name at token `at`: an identifier, or a keyword that a path can hold.
fn word(text: &str, tokens: &[(Kind, Range<usize>)], at: usize) -> Option<Range<usize>> {
    match tokens.get(at)? {
        (Kind::Ident | Kind::RawIdent, range) => Some(range.clone()),
        (Kind::Keyword, range) if matches!(text.get(range.clone()), Some("self" | "Self" | "crate" | "super")) => {
            Some(range.clone())
        }
        _ => None,
    }
}

/// Whether token `at` is the punctuation `byte`.
pub(super) fn punct(tokens: &[(Kind, Range<usize>)], at: usize, byte: u8) -> bool {
    tokens.get(at).is_some_and(|(kind, _)| *kind == Kind::Punct(byte))
}

/// What the parentheses that token `open` opens call.
pub(super) enum Callee {
    /// Nothing: they hold a group.
    Group,
    /// The macro of this name, which is this token.
    Macro(Range<usize>, usize),
    /// The method of this name, of the receiver whose last token is this one.
    Method(Range<usize>, usize),
    /// The path of these names, and its first token.
    Path(Vec<Range<usize>>, usize),
}

impl Callee {
    /// The names of the path or of the method, and whether it is a method. Another callee has none.
    pub(super) fn names(&self) -> (&[Range<usize>], bool) {
        match self {
            Self::Path(names, _) => (names, false),
            Self::Method(name, _) => (std::slice::from_ref(name), true),
            Self::Group | Self::Macro(..) => (&[], false),
        }
    }
}

/// The item that a call names.
pub(super) enum Called<'f> {
    /// This definition of the facts.
    Saved(&'f Collected, u32),
    /// The item of the open text with this kind, and with its name at these bytes.
    Open(&'static str, Range<usize>),
}

/// What the parentheses from token `open` of `tokens` call, in `text`. `None` when the names before them do not tell.
pub(super) fn callee(text: &str, tokens: &[(Kind, Range<usize>)], open: usize) -> Option<Callee> {
    let Some(mut callee) = open.checked_sub(1) else {
        return Some(Callee::Group);
    };
    // A turbofish, as in `collect::<Vec<_>>()`.
    if punct(tokens, callee, b'>') {
        callee = opening(tokens, callee, (b'<', b'>'))?.checked_sub(3)?;
    }
    if punct(tokens, callee, b'!') {
        let name = callee.checked_sub(1)?;
        return Some(Callee::Macro(word(text, tokens, name)?, name));
    }
    // Parentheses after no name, such as after `if` or an operator, hold a group.
    let Some(name) = word(text, tokens, callee) else {
        return Some(Callee::Group);
    };
    if dot(tokens, callee.checked_sub(1)) {
        return Some(Callee::Method(name, callee.checked_sub(2)?));
    }
    // The path of a call: names separated by `::`.
    let mut names = vec![name];
    let mut first = callee;
    while first >= 3 && punct(tokens, first - 1, b':') && punct(tokens, first - 2, b':') {
        names.push(word(text, tokens, first - 3)?);
        first -= 3;
    }
    names.reverse();
    Some(Callee::Path(names, first))
}

/// The receiver whose last token is token `last` of `tokens`, in `text`.
fn chain(text: &str, tokens: &[(Kind, Range<usize>)], last: usize) -> Option<Chain> {
    let mut links = Vec::new();
    let mut at = last;
    // The atom and the index of its first token.
    let (atom, first) = loop {
        let (kind, range) = tokens.get(at)?.clone();
        match kind {
            Kind::Punct(b')') => {
                let open = opening(tokens, at, (b'(', b')'))?;
                match callee(text, tokens, open)? {
                    Callee::Group => break (group(text, tokens, open, at)?, open),
                    Callee::Macro(name, first) => break (Atom::Macro(name), first),
                    Callee::Method(name, receiver) => {
                        links.push(Link::Method(name));
                        at = receiver;
                    }
                    Callee::Path(names, first) => break (Atom::Call(names), first),
                }
            }
            Kind::Punct(b']') => {
                let open = opening(tokens, at, (b'[', b']'))?;
                if punct(tokens, open.checked_sub(1)?, b'!') {
                    let name = open.checked_sub(2)?;
                    break (Atom::Macro(word(text, tokens, name)?), name);
                }
                links.push(Link::Index);
                at = open.checked_sub(1)?;
            }
            // A record literal, such as `Point { x: 1 }`. The name before another block starts with a small letter.
            Kind::Punct(b'}') => match callee(text, tokens, opening(tokens, at, (b'{', b'}'))?)? {
                Callee::Path(names, first)
                    if (names.last().and_then(|name| text.get(name.clone())))
                        .is_some_and(|name| name.starts_with(char::is_uppercase)) =>
                {
                    break (Atom::Call(names), first);
                }
                _ => return None,
            },
            Kind::Punct(b'?') => {
                links.push(Link::Try);
                at = at.checked_sub(1)?;
            }
            Kind::Keyword if text.get(range.start..range.end) == Some("await") && dot(tokens, at.checked_sub(1)) => {
                links.push(Link::Await);
                at = at.checked_sub(2)?;
            }
            Kind::Literal(Literal::Integer(_)) if dot(tokens, at.checked_sub(1)) => {
                links.push(Link::Field(range));
                at = at.checked_sub(2)?;
            }
            Kind::Literal(literal) => break (Atom::Literal(literal), at),
            _ => {
                let name = word(text, tokens, at)?;
                if dot(tokens, at.checked_sub(1)) {
                    links.push(Link::Field(name));
                    at = at.checked_sub(2)?;
                    continue;
                }
                // A path to a constant or a static has no type in the facts.
                if at
                    .checked_sub(2)
                    .is_some_and(|before| punct(tokens, before, b':') && punct(tokens, before + 1, b':'))
                {
                    return None;
                }
                break (Atom::Name(name), at);
            }
        }
    };
    links.reverse();
    Some(Chain {
        atom,
        links,
        start: tokens.get(first)?.1.start,
    })
}

/// The text of the function `item` that gives the type of `local` at byte `end`: its parameter, or its statement up to
/// that byte.
fn declaration(item: SyntaxNode<'_>, local: &Local, end: usize) -> Range<usize> {
    let kind = match local.kind {
        LocalKind::Parameter => NodeKind::Parameter,
        LocalKind::Generic | LocalKind::Binding | LocalKind::Label => NodeKind::Statement,
    };
    let range = (item.descendants())
        .filter(|node| node.kind() == kind && node.range().start <= local.name.start)
        .filter(|node| local.name.end <= node.range().end)
        .last()
        .map_or_else(|| local.name.clone(), |node| node.range());
    range.start..range.end.min(end)
}

/// The atom of the parentheses from token `open` to token `close`: the receiver that they hold after `*`, `&` or
/// `mut`, a `bool` for `!` before it or for a comparison or a logical operator outside inner groups, or the primitive
/// type after an `as` outside inner groups.
fn group(text: &str, tokens: &[(Kind, Range<usize>)], open: usize, close: usize) -> Option<Atom> {
    let inner = tokens.get(open + 1..close)?;
    let token = |at: usize| inner.get(at).and_then(|(_, range)| text.get(range.clone()));
    let mut first = 0;
    while matches!(token(first), Some("*" | "&" | "mut" | "-")) {
        first += 1;
    }
    if token(first) == Some("!") {
        return Some(Atom::Primitive("bool"));
    }
    let last = close.checked_sub(1)?;
    if let Some(chain) =
        chain(text, tokens, last).filter(|chain| Some(chain.start) == inner.get(first).map(|(_, range)| range.start))
    {
        return Some(Atom::Group(Box::new(chain)));
    }
    // The operators and casts outside inner groups. A `<` after `::` opens the generic arguments of a turbofish, and
    // its `>` closes them. A `>` after `-` is an arrow.
    let (mut depth, mut angles) = (0_usize, 0_usize);
    for (at, (kind, _)) in inner.iter().enumerate() {
        let before = at.checked_sub(1).and_then(token);
        match (kind, token(at), token(at + 1)) {
            (Kind::Punct(b'(' | b'[' | b'{'), ..) => depth += 1,
            (Kind::Punct(b')' | b']' | b'}'), ..) => depth = depth.saturating_sub(1),
            (_, Some("<"), _) if before == Some(":") => angles += 1,
            (_, Some(">"), _) if angles > 0 => angles -= 1,
            (_, Some("&"), Some("&")) | (_, Some("|"), Some("|")) | (_, Some("=" | "!" | "<" | ">"), Some("="))
                if depth == 0 =>
            {
                return Some(Atom::Primitive("bool"));
            }
            (_, Some("<" | ">"), _) if depth == 0 && before != Some("-") => return Some(Atom::Primitive("bool")),
            (Kind::Keyword, Some("as"), Some(name)) if depth == 0 => {
                let primitive = INTEGERS
                    .iter()
                    .chain(&PRIMITIVES)
                    .find(|primitive| **primitive == name)?;
                return Some(Atom::Primitive(primitive));
            }
            _ => {}
        }
    }
    None
}

/// What the place of a member expects, from the text around it: the name of the struct field or the `let` that it
/// gives, a `bool` after `&&`, `||`, `!`, `if` or `while`, an `Option` or a `Result` before `?` or after
/// `let Some(..) =` and `let Ok(..) =`, and a method when `(` follows the cursor.
#[derive(Default)]
pub(super) struct Expected {
    pub(super) name: Option<String>,
    boolean: bool,
    option: bool,
    result: bool,
    call: bool,
}

impl Expected {
    /// How `member` fits, for the order of a list: `false` comes first for the expected name, then the expected type,
    /// then a method before a call.
    fn fit(&self, member: &Member, known: &Known) -> [bool; 3] {
        let head = |id: Option<Id>| matches!(&member.ty, Ty::Adt(adt, _) if Some(*adt) == id);
        let typed = (self.boolean && member.ty == Ty::Primitive("bool"))
            || (self.option && head(known.option))
            || (self.result && head(known.result));
        [
            self.name.as_ref().is_some_and(|name| *name != member.name),
            (self.boolean || self.option || self.result) && !typed,
            self.call && member.kind != "method",
        ]
    }
}

/// What the receiver or path that starts at byte `start` expects, with the cursor at byte `end` of `text`, and `tokens`
/// before the cursor. A type applies only when the member is the whole value: no `.`, comparison or arithmetic
/// follows it.
pub(super) fn expected(text: &str, tokens: &[(Kind, Range<usize>)], start: usize, end: usize) -> Expected {
    let first = tokens
        .iter()
        .position(|(_, range)| range.start == start)
        .unwrap_or(tokens.len());
    let before = tokens.get(..first).unwrap_or_default();
    let back = |count: usize| {
        let at = before.len().checked_sub(count)?;
        let (kind, range) = before.get(at)?;
        Some((*kind, text.get(range.clone())?))
    };
    let mut wanted = Expected::default();
    // A field `name: receiver` or `name: (receiver`, and `let name = receiver`.
    let skip = usize::from(matches!(back(1), Some((_, "("))));
    if let (Some((Kind::Ident, name)), Some((_, ":")), before_name) = (back(skip + 2), back(skip + 1), back(skip + 3))
        && !matches!(before_name, Some((_, ":")))
    {
        wanted.name = Some(name.to_owned());
    }
    if let (Some((_, "=")), Some((Kind::Ident, name))) = (back(1), back(2))
        && matches!(back(3), Some((_, "let" | "mut")))
    {
        wanted.name = Some(name.to_owned());
    }
    // `&&` and `||` after the end of an operand: not a reference of a reference, and not the head of a closure.
    let operand = matches!(
        back(3),
        Some((Kind::Ident | Kind::Literal(_), _) | (_, ")" | "]" | "?" | "self" | "true" | "false"))
    );
    wanted.boolean = matches!(
        (back(2), back(1)),
        (_, Some((_, "!" | "if" | "while"))) | (Some((_, "if" | "while")), Some((_, "(")))
    ) || (operand
        && matches!(
            (back(2), back(1)),
            (Some((_, "&")), Some((_, "&"))) | (Some((_, "|")), Some((_, "|")))
        ));
    // `let Some(..) = receiver` and `let Ok(..) =` or `Err(..)`.
    if matches!(back(1), Some((_, "="))) && matches!(back(2), Some((_, ")"))) {
        let open = before
            .len()
            .checked_sub(2)
            .and_then(|close| opening(before, close, (b'(', b')')));
        let variant = open
            .and_then(|open| open.checked_sub(1))
            .and_then(|at| text.get(before.get(at)?.1.clone()));
        wanted.option = variant == Some("Some");
        wanted.result = matches!(variant, Some("Ok" | "Err"));
    }
    // The text after the cursor: the rest of a name, then a call, then what follows the member.
    let after = text.get(end..).unwrap_or_default();
    let mut rest = after.trim_start_matches(|letter: char| letter.is_alphanumeric() || letter == '_');
    if rest.starts_with('(') {
        wanted.call = true;
        let mut depth = 0_usize;
        for (at, letter) in rest.char_indices().take(4096) {
            match letter {
                '(' => depth += 1,
                ')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        rest = rest.get(at + 1..).unwrap_or_default();
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    let rest = rest.trim_start();
    if rest.starts_with('?') {
        (wanted.option, wanted.result) = (true, true);
    } else if rest.starts_with(['.', '<', '>', '+', '-', '*', '/', '%', '['])
        || rest.starts_with("==")
        || rest.starts_with("!=")
    {
        (wanted.boolean, wanted.option, wanted.result) = (false, false, false);
    }
    wanted
}

/// What a receiver of one request needs.
struct Context<'r> {
    text: &'r str,
    tree: &'r SyntaxTree<'r>,
    tokens: Vec<(Kind, Range<usize>)>,
    /// The saved file, and the lengths of its equal start and equal end with `text`.
    saved: Option<Saved>,
    /// The edit of the file. A file with no change has none, and one with an edit that can change each name.
    edit: Option<&'r Edit>,
    /// The answer takes no type and no name that an edit can change. A completion list also takes the saved one below
    /// an edit, because a likely list is of more use there than none.
    exact: bool,
    /// The byte of the receiver or of the path.
    at: usize,
    /// The results that hold the file, with the index of the file in each.
    holders: &'r [(usize, u32)],
    scope: Scope<'r>,
    /// How the open text changes the names of `module`.
    rebound: Rebound,
    module: Option<&'r Definition>,
    prelude: Option<([u8; 16], String)>,
}

impl Context<'_> {
    /// The byte of the saved file at the start of `range` of the text, when both texts have the same bytes there.
    fn kept(&self, range: Range<usize>) -> Option<usize> {
        let (saved, _, (head, tail)) = self.saved.as_ref()?;
        let at = if range.end <= *head {
            range.start
        } else if range.start >= self.text.len() - tail {
            range.start + saved.len() - self.text.len()
        } else {
            self.edit?.saved(range.start)?
        };
        let same = saved.get(at..at + range.len())? == self.text.as_bytes().get(range)?;
        same.then_some(at)
    }

    /// Whether no edit can change the type that a receiver has at byte `at`.
    fn settled(&self, at: usize) -> bool {
        match self.edit {
            Some(edit) => edit.settled(at),
            None => {
                let whole = |head: usize, saved: &[u8]| head == saved.len() && head == self.text.len();
                (self.saved.as_ref()).is_some_and(|(saved, _, (head, _))| whole(*head, saved))
            }
        }
    }
}

impl Facts {
    /// The members of the receiver before `.` and the prefix at `start..end`, in the order of
    /// [`Index::members`], with a better match of the typed letters first. A receiver whose type the facts do not give
    /// lists nothing, and the list misses names.
    pub(super) async fn members(
        &self,
        runtime: &rt::Context,
        (file, text, changes): (&Path, &str, &Changes),
        Range { start, end }: Range<usize>,
        edition: Edition,
        tree: &SyntaxTree<'_>,
    ) -> Answer {
        let typed = text.get(start..end).unwrap_or_default();
        let prefix = typed.to_lowercase();
        let tokens = significant(tree, start);
        // A `.` in a comment or a literal, or the point of a number, has no receiver.
        if !dot(&tokens, tokens.len().checked_sub(1)) {
            return Answer::Completions(Vec::new(), false);
        }
        let Some(chain) = tokens.len().checked_sub(2).and_then(|last| chain(text, &tokens, last)) else {
            return Answer::Completions(Vec::new(), true);
        };
        let index = self.index();
        let document = (file, text, edit_of(changes, file));
        let context = (self.context(runtime, document, (tree, tokens), edition, chain.start)).await;
        let ty = self.receiver(&context, &index, &chain, VALUES);
        if ty == Ty::Unknown {
            return Answer::Completions(Vec::new(), true);
        }
        let wanted = expected(text, &context.tokens, chain.start, end);
        let mut found: Vec<((u8, [bool; 3]), Completion)> =
            (index.members(ty.clone(), &context.scope, None).into_iter())
                .filter_map(|member| {
                    let fit = wanted.fit(&member, &index.known);
                    let completion = Completion {
                        name: member.name,
                        kind: member.kind,
                        detail: member.detail,
                        import: None,
                    };
                    Some(((rank(&prefix, &completion.name)?, fit), completion))
                })
                .collect();
        // A method of a trait that is not in scope comes after the members of its rank.
        let cut = Cell::new(false);
        let new = |name: &str| found.iter().all(|(_, held)| held.name != name);
        let query = (typed, prefix.as_str());
        let wanted = |name: &str| new(name) && distant(query, name, &cut).is_some();
        let foreign = (self.foreign((runtime, changes), &context, &index, (ty, edition), wanted)).await;
        if let Some(file) = File::of(text).filter(|_| !foreign.is_empty()) {
            let uses = Uses::of(tree, text, start);
            for (name, import) in foreign {
                let completion = import.completes((name, "method"), &uses, &file);
                found.push(((distant(query, name, &cut).unwrap_or(2), [true; 3]), completion));
            }
        }
        // A stable sort keeps the order of the members for each rank and fit.
        found.sort_by_key(|&(key, _)| key);
        let incomplete = cut.get() || found.len() > COMPLETIONS;
        let found = found.into_iter().take(COMPLETIONS).map(|(_, completion)| completion);
        Answer::Completions(found.collect(), incomplete)
    }

    /// Each method that `wanted` takes by its name and that a trait out of scope gives to `ty`, with the import of that
    /// trait. The methods of `Borrow` and `BorrowMut`, which each type has, are none of them, as in rust-analyzer.
    async fn foreign<'f>(
        &'f self,
        sources: Sources<'_>,
        context: &Context<'f>,
        index: &Index<'f>,
        (ty, edition): (Ty, Edition),
        wanted: impl Fn(&str) -> bool,
    ) -> Vec<(&'f str, Importable<'f>)> {
        let mut traits: Vec<(Id, Vec<&'f str>)> = Vec::new();
        for step in index.steps(ty) {
            for (collected, implementation, _) in index.applying(&step, DEPTH) {
                let Some(of) = implementation.of.map(|of| &collected.definitions[of as usize]) else {
                    continue;
                };
                let common = matches!(of.path.as_str(), "core::borrow::Borrow" | "core::borrow::BorrowMut");
                if common || context.scope.traits.contains(&of.id) || traits.iter().any(|(held, _)| *held == of.id) {
                    continue;
                }
                let names = (index.trait_methods(of.id))
                    .map(|(collected, def)| collected.definitions[def as usize].name.as_str())
                    .filter(|name| wanted(name));
                traits.push((of.id, names.collect()));
            }
        }
        traits.retain(|(_, names)| !names.is_empty());
        if traits.is_empty() {
            return Vec::new();
        }
        let named = |_: &str, definition: &Definition| traits.iter().position(|(of, _)| *of == definition.id);
        let (std, _) = self.prelude(context.holders, edition);
        let (found, _) = self
            .imports(sources, (context.holders, std), context.module, named)
            .await;
        let mut methods: Vec<(&str, Importable<'_>)> = Vec::new();
        for (at, import) in found {
            // One trait can have more than one name. The first one is enough.
            if let Some((_, names)) = traits.get_mut(at) {
                methods.extend(std::mem::take(names).into_iter().map(|name| (name, import.clone())));
            }
        }
        methods.sort_by(|(a, x), (b, y)| (a, x.order, x.path.len(), &x.path).cmp(&(b, y.order, y.path.len(), &y.path)));
        methods
    }

    /// The imports of the traits that give the method at byte `at` of the open text to its receiver, when no member in
    /// scope has that name. An import can bind the trait without its name.
    pub(super) async fn method_offers(
        &self,
        runtime: &rt::Context,
        (file, text, changes): (&Path, &str, &Changes),
        tree: &SyntaxTree<'_>,
        edition: Edition,
        at: usize,
    ) -> Vec<Offer> {
        let mut tokens = significant(tree, text.len());
        let name = (tokens.iter()).position(|(kind, range)| {
            matches!(kind, Kind::Ident | Kind::RawIdent) && range.start <= at && at <= range.end
        });
        let Some(name) = name.filter(|&name| dot(&tokens, name.checked_sub(1)) && punct(&tokens, name + 1, b'('))
        else {
            return Vec::new();
        };
        let range = tokens[name].1.clone();
        let Some(chain) = name.checked_sub(2).and_then(|last| chain(text, &tokens, last)) else {
            return Vec::new();
        };
        tokens.truncate(name);
        let index = self.index();
        let document = (file, text, edit_of(changes, file));
        let context = (self.context(runtime, document, (tree, tokens), edition, chain.start)).await;
        let ty = self.receiver(&context, &index, &chain, VALUES);
        let method = text.get(range).unwrap_or_default().trim_start_matches("r#");
        if ty == Ty::Unknown
            || !index
                .members(ty.clone(), &context.scope, Some((method, true)))
                .is_empty()
        {
            return Vec::new();
        }
        let foreign = self
            .foreign((runtime, changes), &context, &index, (ty, edition), |name| {
                name == method
            })
            .await;
        let uses = Uses::of(tree, text, at);
        let mut offers = Vec::new();
        for (_, import) in foreign {
            let mut hidden = import.path.clone();
            let last = format!("{} as _", import.name);
            hidden.splice(hidden.len() - 1.., [last.as_str()]);
            offers.extend([&import.path, &hidden].map(|path| (path.join("::"), uses.add(path))));
        }
        offers
    }

    /// The public names and the facts of the crates, for one request.
    fn index(&self) -> Index<'_> {
        Index::new((self.api.values().map(|api| &**api)).chain(self.collected()).collect())
    }

    /// What a receiver or a path at byte `at` of `file` needs, with the `tokens` before the cursor.
    async fn context<'r>(
        &'r self,
        runtime: &rt::Context,
        (file, text, edit): (&Path, &'r str, Option<&'r Edit>),
        (tree, tokens): (&'r SyntaxTree<'r>, Vec<(Kind, Range<usize>)>),
        edition: Edition,
        at: usize,
    ) -> Context<'r> {
        let holders = self.files.get(file).map_or(&[][..], Vec::as_slice);
        let (module, saved) = self.cursor(runtime, holders, (file, tree), at).await;
        let rebound = (self.rebound(runtime, holders, (file, text, at), tree, (module, saved.as_ref()))).await;
        let (_, prelude) = self.prelude(holders, edition);
        let prelude = prelude.and_then(|(_, module)| module);
        Context {
            text,
            tree,
            tokens,
            saved,
            edit,
            exact: false,
            at,
            holders,
            scope: self.scope((module, &rebound), prelude.as_ref()),
            rebound,
            module,
            prelude,
        }
    }

    /// The item that `callee` names in the open `text` of `file`, with the `tokens` before the cursor: that of its path,
    /// or the method of the type of its receiver. No edit of `file` can change it, when `edit` declines neither
    /// ([`Edit::declines`]). An item that the facts lack comes from the open text, when their type tells its `impl`.
    pub(super) async fn callee(
        &self,
        runtime: &rt::Context,
        document: (&Path, &str, Option<&Edit>),
        (tree, tokens): (&SyntaxTree<'_>, Vec<(Kind, Range<usize>)>),
        edition: Edition,
        callee: &Callee,
    ) -> Option<Called<'_>> {
        let (Callee::Path(_, at) | Callee::Method(_, at)) = callee else {
            return None;
        };
        let (at, text) = (tokens.get(*at)?.1.start, document.1);
        let index = self.index();
        let context = self.context(runtime, document, (tree, tokens), edition, at).await;
        let context = Context { exact: true, ..context };
        let (name, types) = match callee {
            Callee::Path(names, _) => {
                if let Some((collected, def, _)) = self.called(&context, &index, names) {
                    return Some(Called::Saved(collected, def));
                }
                let names: Vec<&str> = names.iter().filter_map(|name| text.get(name.clone())).collect();
                let (name, parents) = names.split_last()?;
                let this = implemented(tree, text, at);
                let of = match *expanded(tree, at, parents).last()? {
                    "Self" => this?,
                    of => of.to_owned(),
                };
                (*name, vec![of])
            }
            Callee::Method(name, receiver) => {
                let chain = chain(text, &context.tokens, *receiver)?;
                let ty = self.receiver(&context, &index, &chain, VALUES);
                let name = text.get(name.clone())?.trim_start_matches("r#");
                let found = index.members(ty.clone(), &context.scope, Some((name, true)));
                if let Some(id) = found.first().and_then(|member| member.id) {
                    return (index.defined(&id)).map(|(collected, def)| Called::Saved(collected, def));
                }
                let types = index.steps(ty).into_iter().filter_map(|step| match step {
                    Ty::Adt(id, _) => Some(self.definition(&id)?.name.clone()),
                    _ => None,
                });
                (name, types.collect())
            }
            Callee::Group | Callee::Macro(..) => return None,
        };
        let (kind, name) = types.iter().find_map(|of| associated(tree, text, of, name))?;
        Some(Called::Open(kind, name))
    }

    /// The type that the value of each of `locals` gives at byte `at` of the open text of `document`, from signatures and
    /// from types that no edit can change. `None` for a type with a part that they do not tell.
    pub(super) async fn valued(
        &self,
        runtime: &rt::Context,
        document: (&Path, &str, Option<&Edit>),
        (tree, tokens): (&SyntaxTree<'_>, Vec<(Kind, Range<usize>)>),
        edition: Edition,
        (at, locals): (usize, &[&Local]),
    ) -> Vec<Option<Ty>> {
        let index = self.index();
        let context = self.context(runtime, document, (tree, tokens), edition, at).await;
        let context = Context { exact: true, ..context };
        let known = |ty: &Ty| !ty.any(|part| *part == Ty::Unknown);
        (locals.iter())
            .map(|local| Some(self.value_type(&context, &index, local, VALUES)).filter(known))
            .collect()
    }

    /// The current module and the traits that it, the open text or its prelude binds.
    fn scope<'a>(
        &self,
        (module, rebound): (Option<&'a Definition>, &Rebound),
        prelude: Option<&(Id, String)>,
    ) -> Scope<'a> {
        let traits_of = |id: &Id, path: &str| {
            let names = self.children(id, path).into_iter();
            names.filter(|(_, definition)| definition.kind == "trait")
        };
        let new = rebound.new.iter().filter(|(name, _)| name.kind == "trait");
        let mut traits: Vec<Id> = new.filter_map(|(_, id)| *id).collect();
        if let Some(module) = module {
            let kept = |(name, definition): &(&str, &Definition)| match *name {
                "_" => !rebound.unnamed.contains(&definition.id),
                name => !rebound.gone.contains(name),
            };
            let named = traits_of(&module.id, &module.path).filter(kept);
            traits.extend(named.map(|(_, definition)| definition.id));
        }
        if let Some((id, path)) = prelude {
            traits.extend(traits_of(id, path).map(|(_, definition)| definition.id));
        }
        traits.sort_unstable();
        traits.dedup();
        Scope {
            module: module.map(|module| module.path.as_str()),
            traits,
        }
    }

    /// List visible items of `ty`. Constructors come first, then constants, other functions and methods.
    pub(super) fn type_items(
        &self,
        holders: &[(usize, u32)],
        edition: Edition,
        module: (Option<&Definition>, &Rebound),
        ty: &Ty,
    ) -> Vec<(u8, Completion)> {
        let (_, prelude) = self.prelude(holders, edition);
        let prelude = prelude.and_then(|(_, module)| module);
        let scope = self.scope(module, prelude.as_ref());
        let index = self.index();
        let head = ty.head();
        let named = |collected: &Collected, def: u32| {
            let definition = &collected.definitions[def as usize];
            let group = match function(collected, def) {
                None => 1,
                Some(function) if function.method => 4,
                Some(function) => {
                    let output = Ty::of(collected, function.output, 0).subst(&[Some(ty.clone())]);
                    match (output.head() == head, definition.name == "new") {
                        (true, true) => 0,
                        (true, false) => 1,
                        (false, _) => 3,
                    }
                }
            };
            let completion = Completion {
                name: definition.name.clone(),
                kind: definition.kind,
                detail: definition.path.clone(),
                import: None,
            };
            (group, completion)
        };
        let (mut found, mut implemented) = (Vec::new(), Vec::new());
        for (collected, implementation, _) in index.applying(ty, DEPTH) {
            match implementation.of {
                None => {
                    let visible = |def: &&u32| {
                        function(collected, **def).is_none_or(|function| scope.sees(collected, function.visibility))
                    };
                    found.extend(
                        (implementation.items.iter())
                            .filter(visible)
                            .map(|&def| named(collected, def)),
                    );
                }
                Some(trait_def) => {
                    let of = collected.definitions[trait_def as usize].id;
                    if scope.traits.contains(&of) && !implemented.contains(&of) {
                        implemented.push(of);
                    }
                }
            }
        }
        for of in implemented {
            let items = index.methods.get(&of).map_or(&[][..], Vec::as_slice);
            found.extend(items.iter().map(|&(source, def)| named(index.sources[source], def)));
        }
        found
    }

    /// The type of the receiver `chain`. A local takes the type of its value through at most `values` locals.
    fn receiver(&self, context: &Context<'_>, index: &Index<'_>, chain: &Chain, values: usize) -> Ty {
        let mut ty = match &chain.atom {
            Atom::Name(range) => self.local_type(context, index, range, values),
            Atom::Call(names) => self.call(context, index, names),
            Atom::Macro(name) => match context.text.get(name.clone()) {
                Some("format") => index
                    .known
                    .string
                    .map_or(Ty::Unknown, |string| Ty::Adt(string, Vec::new())),
                Some("vec") => {
                    (index.known.vec).map_or(Ty::Unknown, |vec| Ty::Adt(vec, vec![Ty::Unknown, Ty::Unknown]))
                }
                _ => Ty::Unknown,
            },
            Atom::Literal(Literal::Str | Literal::RawStr) => Ty::Ref(false, Box::new(Ty::Str)),
            Atom::Literal(Literal::Char) => Ty::Primitive("char"),
            Atom::Literal(_) => Ty::Unknown,
            Atom::Group(chain) => self.receiver(context, index, chain, values),
            Atom::Primitive("str") => Ty::Str,
            Atom::Primitive(name) => Ty::Primitive(name),
        };
        for link in &chain.links {
            ty = match link {
                Link::Field(range) => {
                    let name = context.text.get(range.clone()).unwrap_or_default();
                    index.member(ty, name.trim_start_matches("r#"), &context.scope, false)
                }
                Link::Method(range) => {
                    let name = context.text.get(range.clone()).unwrap_or_default();
                    index.member(ty, name.trim_start_matches("r#"), &context.scope, true)
                }
                Link::Try => match index.normalize(&ty, DEPTH) {
                    Ty::Adt(id, args) if Some(id) == index.known.option || Some(id) == index.known.result => {
                        args.into_iter().next().unwrap_or(Ty::Unknown)
                    }
                    _ => Ty::Unknown,
                },
                Link::Index => {
                    let steps = index.steps(ty);
                    let element = steps.iter().find_map(|step| match step {
                        Ty::Slice(element) | Ty::Array(element) => Some((**element).clone()),
                        _ => None,
                    });
                    let output = || {
                        let of = index.known.index?;
                        (steps.iter())
                            .map(|step| index.project(step, of, "Output", DEPTH))
                            .find(|output| *output != Ty::Unknown)
                    };
                    element.or_else(output).unwrap_or(Ty::Unknown)
                }
                Link::Await => [index.known.future, index.known.into_future]
                    .into_iter()
                    .flatten()
                    .map(|of| index.project(&ty, of, "Output", DEPTH))
                    .find(|output| *output != Ty::Unknown)
                    .unwrap_or(Ty::Unknown),
            };
            if ty == Ty::Unknown {
                break;
            }
        }
        ty
    }

    /// The type of the local named by the text `range`. The saved file gives it when no edit can change it. An edit
    /// above an unchanged declaration can change the type of its value, so a value with another type comes first. A local
    /// whose declaration is new or has an edit takes the type of its value.
    fn local_type(&self, context: &Context<'_>, index: &Index<'_>, range: &Range<usize>, values: usize) -> Ty {
        let Some(name) = context.text.get(range.clone()) else {
            return Ty::Unknown;
        };
        let function = bodies(context.tree)
            .filter(|(_, block)| block.range().start < range.start && range.end <= block.range().end)
            .max_by_key(|(_, block)| block.range().start);
        let Some((item, _)) = function else { return Ty::Unknown };
        let locals = Locals::scope(item, range.start);
        let declared = (locals.visible().iter())
            .filter_map(|&local| locals.get(local))
            .find(|local| context.text.get(local.name.clone()) == Some(name));
        let Some(local) = declared else {
            // A unit struct is a value. The name of a tuple struct is a function, so an exact answer takes neither.
            let item = self
                .called(context, index, std::slice::from_ref(range))
                .filter(|_| !context.exact);
            let item = item.map(|(collected, def, _)| &collected.definitions[def as usize]);
            return (item.filter(|item| item.kind == "struct"))
                .map_or(Ty::Unknown, |item| Ty::Adt(item.id, Vec::new()));
        };
        let settled = context.settled(range.start);
        let given = match settled {
            true => local.name.clone(),
            false => declaration(item, local, range.start),
        };
        let binding = |at: usize| {
            let at = u32::try_from(at + local.name.start - given.start).ok()?;
            (context.holders.iter())
                .filter_map(|&(unit, file)| {
                    let collected = self.known.get(unit)?.collected()?;
                    let (_, Target::Binding(binding)) = collected.at(file, at, false)? else {
                        return None;
                    };
                    Some(Ty::of(collected, collected.bindings[binding as usize].typed, 0))
                })
                .find(|ty| *ty != Ty::Unknown)
        };
        // A stated type with a `_` takes that part from the value.
        let whole =
            |ty: &str| !(ty.split(|letter: char| !(letter.is_alphanumeric() || letter == '_'))).any(|word| word == "_");
        let stated = local.kind == LocalKind::Parameter
            || (local.ty.clone().and_then(|ty| context.text.get(ty))).is_some_and(whole);
        let value = || self.value_type(context, index, local, values);
        match context.kept(given.clone()).and_then(binding) {
            None => value(),
            Some(saved) if settled || stated => saved,
            // An unknown part of the value matches each type.
            Some(saved) => match value() {
                value if !context.exact && bind(&value, &saved, &mut Vec::new()) => saved,
                value => value,
            },
        }
    }

    /// The type of the value of the `let` that declares `local`, or of the items of the iterator of its `for` loop,
    /// through at most `values` locals.
    fn value_type(&self, context: &Context<'_>, index: &Index<'_>, local: &Local, values: usize) -> Ty {
        let Some(values) = values.checked_sub(1) else {
            return Ty::Unknown;
        };
        // The value or the iterator of a local is a receiver that ends at its last byte, after each `&` and `&mut`.
        let tokens = &context.tokens;
        let typed = |range: &Range<usize>| {
            let last = tokens.iter().position(|(_, token)| token.end == range.end)?;
            let mut first = tokens.iter().position(|(_, token)| token.start == range.start)?;
            let mut references = Vec::new();
            while punct(tokens, first, b'&') {
                first += 1;
                let mutable = context.text.get(tokens.get(first)?.1.clone()) == Some("mut");
                first += usize::from(mutable);
                references.push(mutable);
            }
            let start = tokens.get(first)?.1.start;
            let chain = chain(context.text, tokens, last).filter(|chain| chain.start == start)?;
            let reference = |ty, mutable| match ty {
                Ty::Unknown => ty,
                ty => Ty::Ref(mutable, Box::new(ty)),
            };
            let ty = self.receiver(context, index, &chain, values);
            Some(references.into_iter().rev().fold(ty, reference))
        };
        if let Some(value) = &local.value {
            return typed(value).unwrap_or(Ty::Unknown);
        }
        if let (Some(iterator), Some(into_iterator)) = (&local.iterator, index.known.into_iterator) {
            let ty = typed(iterator).unwrap_or(Ty::Unknown);
            return index.project(&ty, into_iterator, "Item", DEPTH);
        }
        Ty::Unknown
    }

    /// The type that a call of the path `names` returns.
    fn call(&self, context: &Context<'_>, index: &Index<'_>, names: &[Range<usize>]) -> Ty {
        let Some((collected, def, holder)) = self.called(context, index, names) else {
            return Ty::Unknown;
        };
        let definition = &collected.definitions[def as usize];
        match (function(collected, def), definition.kind) {
            // `Self` is the first generic parameter of a method of a trait.
            (Some(function), _) => {
                let output = Ty::of(collected, function.output, 0).subst(&[holder]);
                index.normalize(&output, DEPTH)
            }
            (None, "struct") => Ty::Adt(definition.id, Vec::new()),
            (None, "variant") => holder.unwrap_or(Ty::Unknown),
            _ => Ty::Unknown,
        }
    }

    /// The definition that a call of the path `names` names, in the source that holds it: a function, an associated
    /// function of a type, a struct, a variant with the type that holds it, or a method of a trait in scope with the
    /// type that implements it.
    fn called<'f>(
        &self,
        context: &Context<'_>,
        index: &Index<'f>,
        names: &[Range<usize>],
    ) -> Option<(&'f Collected, u32, Option<Ty>)> {
        let names: Vec<&str> = (names.iter())
            .map(|name| context.text.get(name.clone()).unwrap_or_default())
            .collect();
        let (last, parents) = names.split_last()?;
        let holder = match parents.split_first() {
            None => None,
            Some((first, rest)) => Some(self.descend(self.named(context, first), rest)?),
        };
        let definition = match &holder {
            None => self.named(context, last),
            Some((id, path)) => self.descend(Some((*id, path.clone())), &[*last]),
        };
        let kind = |(collected, def): (&Collected, u32)| collected.definitions[def as usize].kind;
        let this = holder.map(|(id, _)| (id, Ty::Adt(id, Vec::new())));
        if let Some((id, _)) = definition {
            let (collected, def) = index.defined(&id)?;
            let this = this.filter(|_| kind((collected, def)) == "variant");
            return Some((collected, def, this.map(|(_, this)| this)));
        }
        // A method of a trait in scope that the type implements, such as `String::from`.
        let (id, this) = this?;
        if !matches!(kind(index.defined(&id)?), "struct" | "enum" | "union") {
            return None;
        }
        let (collected, def) = (context.scope.traits.iter())
            .filter(|of| index.implements(&this, **of, DEPTH))
            .flat_map(|of| index.methods.get(of).map_or(&[][..], Vec::as_slice))
            .map(|&(source, def)| (index.sources[source], def))
            .find(|&(collected, def)| {
                collected.definitions[def as usize].name == *last && function(collected, def).is_some()
            })?;
        Some((collected, def, Some(this)))
    }

    /// The definition that the first name of a path names at the cursor: `crate`, `self`, `super`, `Self`, a name that the
    /// open text binds, a name of its module, a name of the prelude, or a crate that the file can name.
    fn named(&self, context: &Context<'_>, name: &str) -> Option<(Id, String)> {
        let local = (context.holders.first()).and_then(|&(unit, _)| self.known.get(unit)?.collected());
        match name {
            "crate" => own(local?).map(|root| (root.id, root.path.clone())),
            "self" => context.module.map(|module| (module.id, module.path.clone())),
            "super" => (self.parent(context.holders, context.module?)).map(|module| (module.id, module.path.clone())),
            "Self" => {
                let name = implemented(context.tree, context.text, context.at)?;
                self.named(context, &name)
            }
            name => context.rebound.get(name).unwrap_or_else(|| {
                let module = context.module.map(|module| (module.id, module.path.clone()));
                let found = [module, context.prelude.clone()]
                    .into_iter()
                    .flatten()
                    .find_map(|(id, path)| {
                        let (_, definition) = self
                            .children(&id, &path)
                            .into_iter()
                            .find(|(child, _)| *child == name)?;
                        Some((definition.id, definition.path.clone()))
                    });
                found.or_else(|| {
                    let mut externs = (context.holders.iter())
                        .filter_map(|&(unit, _)| self.externs.get(unit))
                        .flatten();
                    let (_, library) = externs.find(|(extern_name, _)| extern_name == name)?;
                    let (_, root) = self.library(name, library)?;
                    Some((root.id, root.path.clone()))
                })
            }),
        }
    }
}

/// The last name of the self type of the innermost `impl` of `tree` that holds byte `at` of `text`.
pub(super) fn implemented(tree: &SyntaxTree<'_>, text: &str, at: usize) -> Option<String> {
    let item: SyntaxNode<'_> = (tree.root().descendants())
        .filter(|node| node.kind() == NodeKind::Item && node.range().start < at && at < node.range().end)
        .filter(|node| {
            (node.children()).any(|child| {
                matches!(child, Element::Token(Kind::Keyword, range) if text.get(range.clone()) == Some("impl"))
            })
        })
        .max_by_key(|node| node.range().start)?;
    // The names of the head of the impl before its body. After `for`, the self type starts again.
    let mut name = None;
    let mut depth = 0_usize;
    for (kind, range) in item.tokens() {
        let token = text.get(range).unwrap_or_default();
        match kind {
            Kind::Punct(b'{') if depth == 0 => break,
            Kind::Punct(b'<') => depth += 1,
            Kind::Punct(b'>') => depth = depth.saturating_sub(1),
            Kind::Keyword if token == "for" && depth == 0 => name = None,
            Kind::Keyword if token == "where" && depth == 0 => break,
            Kind::Ident | Kind::RawIdent if depth == 0 => name = Some(token.to_owned()),
            _ => {}
        }
    }
    name
}

/// The path `names` at byte `at` of `tree`, whose first name takes the path of the `use` of the text that binds it, one
/// time for each import.
pub(super) fn expanded<'t>(tree: &'t SyntaxTree<'_>, at: usize, names: &[&'t str]) -> Vec<&'t str> {
    let mut imports = rsc_analysis::written(tree.root(), at);
    let mut names = names.to_vec();
    while let Some(index) = (imports.iter()).position(|written| Some(&written.name) == names.first())
        && imports[index].keyword == "use"
    {
        names.splice(..1, imports.remove(index).path);
    }
    names
}

/// The bytes of the name `name` of `node`: its first token with that spelling.
pub(super) fn name_of(node: SyntaxNode<'_>, name: &str) -> Option<Range<usize>> {
    node.children().find_map(|child| match child {
        Element::Token(Kind::Ident | Kind::RawIdent, range)
            if node.source().get(range.clone()) == Some(name.as_bytes()) =>
        {
            Some(range)
        }
        _ => None,
    })
}

/// The function `name` of an `impl` of the type `of`, or the variant `name` of the enum `of`, in `tree` with the source
/// `text`: its kind and the bytes of its name. `None` when more than one item has that name.
fn associated(tree: &SyntaxTree<'_>, text: &str, of: &str, name: &str) -> Option<(&'static str, Range<usize>)> {
    let mut found = (tree.root().descendants())
        .filter(|node| node.kind() == NodeKind::Item)
        .filter_map(|item| match item_head(item) {
            (b"fn", Some(own)) if own == name.as_bytes() => {
                let held = implemented(tree, text, item.range().start).is_some_and(|holder| holder == of);
                held.then(|| Some(("method", name_of(item, name)?)))?
            }
            (b"enum", Some(own)) if own == of.as_bytes() => {
                let mut variants = item.child_nodes().filter(|node| node.kind() == NodeKind::Field);
                Some(("variant", variants.find_map(|variant| name_of(variant, name))?))
            }
            _ => None,
        });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}
