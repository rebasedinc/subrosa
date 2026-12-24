//! The fact collector of a check. The stock `rustc` or `clippy-driver` loads it with `-Zcodegen-backend`, so one
//! compile gives the diagnostics, the Clippy lints and the facts. It gives each method of the backend to the LLVM
//! backend, so the outputs of the compile stay those of the driver.
//!
//! Beside the lints of a crate, it writes `<out-dir>/<crate><extra>.facts`. A crate with an error gets the facts that
//! type checking gives: a name that it could not resolve or type has no reference.
//!
//! A process maps the file and reads it in place, so each row has a fixed length. Each number has 32 bits, little-endian.
//! The file starts with the magic `sr-facts` (8 bytes) and the version, 5. Then come the count of the rows of each table
//! below, in this order, and the count of the bytes of the text. The tables follow, then the text, which is UTF-8.
//!
//! | Table | Numbers of a row |
//! | --- | --- |
//! | files | name (2), lines (2), wide characters (2) |
//! | lines | the first byte |
//! | wide characters | the end, the units saved |
//! | definitions | `DefPathHash` (4), kind, local, name (2), path (2), place of the name (3), place of the head (3) |
//! | references | place of the name (3), target, owner, call |
//! | bindings | place of the name (3), printed type (2), type |
//! | exports | holder, name (2), definition |
//! | types | tag, a, b, list (2) |
//! | functions | definition, method, type that it returns, visibility |
//! | fields | holder, definition, type, visibility |
//! | impls | trait, self type, associated types (2), bounds (2), items (2) |
//! | lists | one number |
//!
//! A pair is a range. A text gives its first byte in the text of the file and its bytes. Lines, wide characters and a list
//! give their first row and their rows. A place is a file, a start and an end, which count the bytes of the file on disk.
//! No place has the file `0xffff_ffff`. A definition, a type and a file are the index of their row. A yes is `1`, and a no
//! is `0`.
//!
//! A file has the name that the JSON diagnostics give. A line ends at `\n`, and the first line starts after a byte order
//! mark. A wide character has more than one byte. Its row counts the bytes that are no UTF-16 unit, from the start of the
//! file through that character: one for a character of two bytes, and two for a longer one.
//!
//! The kinds of a definition are, from 0: module, struct, union, enum, variant, trait, type, type parameter, const
//! parameter, function, method, constant, static, macro, attribute, crate, field, other. The `DefPathHash` is
//! little-endian. The head of a module of the crate is its body, which for a module file is that whole file.
//!
//! A target below the count of definitions is a definition. Another target is the binding at the target minus that count.
//! The printed type of a binding is empty when the type holds an error. The references and the bindings come in the order
//! of their places. An export is a name that a module, an enum, a trait or a type holds. A module of the crate gives each
//! name that it binds, also a private item or import. Another holder gives each public name that another crate can use.
//!
//! The types, functions, fields and impls let a reader list the members of a type. A type names only types before it.
//!
//! | Tag | Type | a | b | List |
//! | --- | --- | --- | --- | --- |
//! | 0 | unknown, such as a closure or an error | | | |
//! | 1 | a generic parameter of the item of a signature | its index in the generics of that item | | |
//! | 2 | a struct, an enum or a union | the definition | | each generic argument, unknown for a lifetime or a constant |
//! | 3, 4 | a reference, a raw pointer | the type | mutable | |
//! | 5, 6 | a slice, an array | the element | | |
//! | 7 | `str` | | | |
//! | 8 | another primitive type | its number | | |
//! | 9 | a tuple | | | each type |
//! | 10 | an associated type of a trait | the type | the trait | its name, as a text |
//! | 11 | a type known by its bounds: an `impl Trait`, a `dyn Trait`, or a generic parameter of a body | the count of traits | | each trait with its supertraits, then each associated type of a bound |
//!
//! The numbers of the primitive types are, from 0: `bool`, `char`, `i8`, `i16`, `i32`, `i64`, `i128`, `isize`, `u8`, `u16`,
//! `u32`, `u64`, `u128`, `usize`, `f16`, `f32`, `f64`, `f128`, `!`. An associated type has four numbers in a list: the
//! trait, the name as a text, and the type.
//!
//! The functions come in the order of their definitions. A field belongs to a struct or a union. A visibility is `0` for
//! public, else the definition of the module that can see the item, plus one. The trait of an impl is `0`, or its definition
//! plus one. The bounds are the traits that bound its self type when that type is a generic parameter. The items are the
//! functions and constants of an inherent impl. The types of a signature, a field or an impl name the generic parameters of
//! that item by index.
//!
//! With the variable [`API`], which names crates separated by `,`, the collector writes only the public names of each
//! of them that an `extern crate` item of the compile names, from their metadata, with no references and no bindings.
//! It also writes the signatures, public fields and impls of those crates, and the inherent impls of the primitive
//! types that they hold.
//! Their paths are canonical, not the paths through the `extern crate` item. Subrosa sets it on the compile of an empty
//! crate (`ops::editor::api`), so the public names of a dependency or of the sysroot need no second check of their
//! source.
//!
//! Subrosa builds this file with `rustc --crate-type dylib -L <sysroot>/lib` once for each toolchain. It compiles
//! against the compiler API of 1.100 and later. Two nightlies of one release can have two forms of that API, so the
//! source takes each form where it can. `cfg(version("1.102"))` selects a name that 1.102 changed.
#![feature(rustc_private, cfg_version, fn_delegation)]
extern crate rustc_codegen_llvm;
extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver;
extern crate rustc_hir;
extern crate rustc_middle;
extern crate rustc_span;

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, OnceLock},
};

use rustc_codegen_ssa::traits::CodegenBackend;
use rustc_data_structures::sync::par_fns;
use rustc_hir::{
    self as hir, HirId,
    def::{DefKind, MacroKinds, Res},
    def_id::{CRATE_DEF_ID, CrateNum, DefId, LOCAL_CRATE, LocalModId},
    intravisit::{self, Visitor},
};
use rustc_middle::{
    dep_graph::{DepKind, DepNode, DepNodeIndex},
    hir::nested_filter,
    ty::{
        self, Clause, Ty, TyCtxt, TypeVisitableExt, TypeckResults,
        fast_reject::SimplifiedType,
        print::{with_forced_trimmed_paths, with_no_trimmed_paths, with_no_visible_paths, with_resolve_crate_name},
    },
    util::Providers,
};
use rustc_span::{Ident, RelativeBytePos, SourceFile, Span, fatal_error::catch_fatal_errors};

/// The most definitions, references, bindings and exports of one crate. A larger crate writes no facts.
const LIMIT: usize = 1 << 22;

/// The most bytes of a file, which its reader takes. A larger one stays unwritten.
const MOST: usize = 256 << 20;

/// The primitive types other than `str`, by their number.
const PRIMITIVES: [&str; 19] = [
    "bool", "char", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize", "f16",
    "f32", "f64", "f128", "!",
];

/// The variable that selects the public names of the crates that the compile names (`exec::api`).
const API: &str = "SR_FACTS_API";

/// The deepest part of a type that the collector writes. A deeper part is unknown.
const DEPTH: usize = 12;

/// The required analysis of the compiler, which the collector runs first.
static ANALYSIS: OnceLock<for<'tcx> fn(TyCtxt<'tcx>, ())> = OnceLock::new();

/// The check of the private types in the public signatures of a module, which the compiler runs beside its lints.
static PRIVATE: OnceLock<for<'tcx> fn(TyCtxt<'tcx>, LocalModId)> = OnceLock::new();

/// Runs the required analysis. Then writes the facts of a crate that has an error: the compiler stops after this query.
/// Before 1.102 the query stops the compiler itself with a fatal error, which waits for the facts. A panic of rustc goes
/// on at once. The query runs in each compile, also an incremental one. Each query of the visitor gives no answer, and
/// does not stop the compiler, for a node that type checking did not type.
fn analysis(tcx: TyCtxt<'_>, (): ()) {
    let stop = ANALYSIS
        .get()
        .and_then(|original| catch_fatal_errors(|| original(tcx, ())).err());
    if stop.is_some() || tcx.dcx().has_errors_excluding_lint_errors().is_some() {
        facts(tcx);
    }
    if let Some(stop) = stop {
        stop.raise();
    }
}

/// Writes the facts of a crate with no error beside its lints. The lints are one pass, and the longest part of an
/// incremental check with Clippy. The first thread of the compiler starts with this check of the root module, and the
/// second one, which a nightly has, takes the lints at once. So this thread first loads what the lints read. The red
/// node makes the query run in each incremental compile, and the facts are no input of it.
fn private(tcx: TyCtxt<'_>, module: LocalModId) {
    let original = || PRIVATE.get().into_iter().for_each(|original| original(tcx, module));
    if module.to_local_def_id() != CRATE_DEF_ID {
        return original();
    }
    tcx.dep_graph.read_index(DepNodeIndex::FOREVER_RED_NODE);
    par_fns(&mut [&mut || original(), &mut || {
        tcx.dep_graph.with_ignore(|| {
            load(tcx);
            facts(tcx);
        });
    }]);
}

/// Loads the types of each body, and its optimized MIR when the last compile read that and it did not change. The lints
/// take the bodies in the same order, and need more time for each one, so they find both in memory. MIR that no lint
/// asked for stays unread.
fn load(tcx: TyCtxt<'_>) {
    for id in tcx.hir_body_owners() {
        tcx.typeck(id);
        let node = DepNode::construct(tcx, DepKind::optimized_mir, &id.to_def_id());
        if tcx.dep_graph.try_mark_green(tcx, &node).is_some() {
            let _ = tcx.optimized_mir(id);
        }
    }
}

/// Writes the facts of the crate of `tcx`, after its required analysis.
fn facts(tcx: TyCtxt<'_>) {
    let api = std::env::var(API).ok();
    let mut facts = Facts {
        tcx,
        typeck: None,
        files: Vec::new(),
        file: HashMap::new(),
        defs: Vec::new(),
        def: HashMap::new(),
        refs: Vec::new(),
        seen: HashSet::new(),
        calls: HashSet::new(),
        bindings: Vec::new(),
        binding: HashMap::new(),
        placed: HashMap::new(),
        exports: Vec::new(),
        exported: HashSet::new(),
        walked: HashSet::new(),
        holders: Vec::new(),
        canonical: api.is_some(),
        full: false,
        types: Vec::new(),
        typed: HashMap::new(),
        lists: Vec::new(),
        text: String::new(),
        texts: HashMap::new(),
        bounded: HashMap::new(),
        functions: Vec::new(),
        signed: HashSet::new(),
        fields: Vec::new(),
        impls: Vec::new(),
        implemented: HashSet::new(),
    };
    let items = tcx.hir_crate_items(()).definitions();
    if let Some(api) = &api {
        // Each crate also names the `std` that rustc injects, which only the compile of the sysroot asks for.
        let named = items.filter(|&id| tcx.def_kind(id) == DefKind::ExternCrate);
        let mut crates = Vec::new();
        for krate in named.filter_map(|id| tcx.extern_mod_stmt_cnum(id)) {
            if api.split(',').any(|name| tcx.crate_name(krate).as_str() == name) && !crates.contains(&krate) {
                facts.walk(krate.as_def_id(), true);
                crates.push(krate);
            }
        }
        let _ = catch_fatal_errors(|| facts.public(&crates));
    } else {
        for id in items {
            if named(tcx.def_kind(id)).is_some() {
                facts.def(id.to_def_id());
            }
        }
        tcx.hir_visit_all_item_likes_in_crate(&mut facts);
        facts.walk(LOCAL_CRATE.as_def_id(), false);
        // A crate with an error can raise a fatal error in a query that its check did not reach, such as the trait of
        // an impl that names no trait. The members then stop there, and the other facts stay.
        let _ = catch_fatal_errors(|| {
            for id in tcx.hir_crate_items(()).definitions() {
                facts.member(id.to_def_id(), false);
            }
        });
    }
    if facts.full {
        return;
    }
    let bytes = facts.encode();
    let file = tcx.output_filenames(()).with_extension("facts");
    // A failed write leaves no file. Subrosa then reports the facts of the unit as missing.
    if bytes.len() <= MOST && std::fs::write(&file, bytes).is_err() {
        drop(std::fs::remove_file(file));
    }
}

/// The facts of one crate while the collector visits it. A row has the numbers of its table.
struct Facts<'tcx> {
    tcx: TyCtxt<'tcx>,
    typeck: Option<&'tcx TypeckResults<'tcx>>,
    files: Vec<Arc<SourceFile>>,
    /// The index of each file, by its start in the source map.
    file: HashMap<u32, u32>,
    defs: Vec<DefId>,
    def: HashMap<DefId, u32>,
    refs: Vec<Ref>,
    /// Each reference by its place and target. Expansions of one macro give one reference.
    seen: HashSet<(Place, Target)>,
    /// The place of the name of each callee.
    calls: HashSet<Place>,
    exports: Vec<[u32; 4]>,
    exported: HashSet<(u32, rustc_span::Symbol, u32)>,
    /// Each module, enum, trait and type whose public names the collector wrote.
    walked: HashSet<DefId>,
    /// Each holder that `walk` recorded, in its order.
    holders: Vec<DefId>,
    /// The paths are canonical, for the public names of other crates.
    canonical: bool,
    bindings: Vec<[u32; 6]>,
    binding: HashMap<HirId, u32>,
    /// The binding at each place. An `async fn` binds each parameter again in its body, at the place of the
    /// parameter, and the uses name that second binding. Both are one binding of the facts.
    placed: HashMap<Place, u32>,
    /// The crate has more facts than [`LIMIT`].
    full: bool,
    /// Each type in the order of its index. A type comes after each type that it holds.
    types: Vec<[u32; 5]>,
    /// The index of each type, by its tag, its numbers and its list.
    typed: HashMap<([u32; 3], Vec<u32>), u32>,
    lists: Vec<u32>,
    text: String,
    /// The place of each text in `text`. Equal texts are there once.
    texts: HashMap<String, [u32; 2]>,
    /// The type of the bounds of each generic parameter of a body, by the owner of the body and the index.
    bounded: HashMap<(DefId, u32), u32>,
    functions: Vec<[u32; 4]>,
    signed: HashSet<DefId>,
    fields: Vec<[u32; 4]>,
    impls: Vec<[u32; 8]>,
    implemented: HashSet<DefId>,
}

/// How a type names a generic parameter: a signature by its index, a body by the bounds of the parameter there.
#[derive(Clone, Copy)]
enum Scope {
    Signature,
    Body(DefId),
}

/// A file, the start of a name in it and its end, in bytes of the file on disk.
type Place = [u32; 3];

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Target {
    Def(u32),
    Local(HirId),
}

struct Ref {
    place: Place,
    target: Target,
    owner: u32,
}

/// `ty` as a diagnostic prints it: each path as its last name when `with_forced_trimmed_paths` prints each item of `ty`
/// alone, else each path in full. For another item, such as a variant, a method of an impl, a constructor or a closure,
/// the forced print asks for the trimmed paths of the crate, and rustc then ends a compile that emits no diagnostic with
/// an internal error.
fn printed<'tcx>(tcx: TyCtxt<'tcx>, ty: Ty<'tcx>) -> String {
    let alone = ty
        .walk()
        .all(|arg| match arg.as_type().map(|part| part.kind().clone()) {
            Some(
                ty::FnDef(..)
                | ty::Foreign(_)
                | ty::Closure(..)
                | ty::Coroutine(..)
                | ty::CoroutineClosure(..)
                | ty::CoroutineWitness(..),
            ) => false,
            Some(ty::Alias(_, alias)) => match alias.kind {
                ty::AliasTyKind::Projection { def_id } => {
                    tcx.opt_item_name(def_id).is_some() && tcx.def_kind(tcx.parent(def_id)) == DefKind::Trait
                }
                ty::AliasTyKind::Opaque { .. } => true,
                _ => false,
            },
            _ => true,
        });
    if alone {
        with_forced_trimmed_paths!(ty.to_string())
    } else {
        with_no_trimmed_paths!(ty.to_string())
    }
}

/// The kind of a definition that a reader can list or show. Other kinds are only targets.
fn named(kind: DefKind) -> Option<u32> {
    Some(match kind {
        DefKind::Mod => 0,
        DefKind::Struct => 1,
        DefKind::Union => 2,
        DefKind::Enum => 3,
        DefKind::Variant => 4,
        DefKind::Trait | DefKind::TraitAlias => 5,
        DefKind::TyAlias | DefKind::ForeignTy | DefKind::AssocTy => 6,
        DefKind::TyParam => 7,
        DefKind::ConstParam => 8,
        DefKind::Fn => 9,
        DefKind::AssocFn => 10,
        DefKind::Const { .. } | DefKind::AssocConst { .. } => 11,
        DefKind::Static { .. } => 12,
        DefKind::Macro(kinds) if kinds.contains(MacroKinds::BANG) => 13,
        // A macro that only an attribute or a derive can call.
        DefKind::Macro(_) => 14,
        DefKind::ExternCrate => 15,
        DefKind::Field => 16,
        _ => return None,
    })
}

impl<'tcx> Facts<'tcx> {
    /// The place of `ident` when its span holds its name in a source file. A `local` place is in a file of this crate,
    /// so the expansion of a macro of another crate gives no reference in the files of that crate.
    ///
    /// Only the text of this crate proves a name. A read of a file of another crate is an input of the compile that
    /// its key does not hold, so the place of such a name comes from the metadata alone.
    fn place(&mut self, ident: Ident, local: bool) -> Option<Place> {
        let span = ident.span;
        let map = self.tcx.sess.source_map();
        if map.lookup_source_file(span.lo()).cnum != LOCAL_CRATE {
            return (!local).then(|| self.span(span)).flatten();
        }
        let text = map.span_to_snippet(span).ok()?;
        if text.strip_prefix("r#").unwrap_or(&text) != ident.name.as_str() {
            return None;
        }
        self.span(span)
    }

    /// The place of `span`, which starts and ends in one source file.
    fn span(&mut self, span: Span) -> Option<Place> {
        let map = self.tcx.sess.source_map();
        let file = map.lookup_source_file(span.lo());
        if span.is_dummy() || span.hi() < span.lo() || span.hi() > file.end_position() {
            return None;
        }
        let start = file.original_relative_byte_pos(span.lo()).0;
        let end = file.original_relative_byte_pos(span.hi()).0;
        let next = self.files.len() as u32;
        let index = *self.file.entry(file.start_pos.0).or_insert_with(|| {
            self.files.push(file.clone());
            next
        });
        Some([index, start, end])
    }

    fn def(&mut self, id: DefId) -> u32 {
        // A constructor stands for its struct or variant.
        let id = match self.tcx.def_kind(id) {
            DefKind::Ctor(..) => self.tcx.parent(id),
            _ => id,
        };
        let next = self.defs.len() as u32;
        *self.def.entry(id).or_insert_with(|| {
            self.defs.push(id);
            next
        })
    }

    fn reference(&mut self, ident: Ident, target: Target, owner: hir::OwnerId) {
        if self.refs.len() + self.defs.len() + self.bindings.len() >= LIMIT {
            self.full = true;
            return;
        }
        let Some(place) = self.place(ident, true) else { return };
        if self.seen.insert((place, target)) {
            let owner = self.def(owner.to_def_id());
            self.refs.push(Ref { place, target, owner });
        }
    }

    /// Records the names `named` of fields in a struct expression or pattern of the type `ty` whose path names `res`:
    /// each one names the field of the struct, of the union or of the variant. A shorthand shares its place with its
    /// value or its binding, so a reader finds both names there.
    fn fields(
        &mut self,
        res: Res,
        ty: Option<Ty<'tcx>>,
        named: impl Iterator<Item = (HirId, Ident)>,
        owner: hir::OwnerId,
    ) {
        // A struct or a union has one variant, also through `Self` or a type alias. `variant_of_res` stops the
        // compiler for a resolution other than a variant.
        let variant = match (ty.map(|ty| ty.kind()), res) {
            (Some(ty::Adt(adt, _)), _) if adt.is_struct() || adt.is_union() => adt.non_enum_variant(),
            (Some(ty::Adt(adt, _)), Res::Def(DefKind::Variant, _)) => adt.variant_of_res(res),
            _ => return,
        };
        let Some(typeck) = self.typeck else { return };
        for (id, ident) in named {
            if let Some(def) = typeck.opt_field_index(id).and_then(|index| variant.fields.get(index)) {
                let target = Target::Def(self.def(def.did));
                self.reference(ident, target, owner);
            }
        }
    }

    fn resolved(&mut self, ident: Ident, res: Res, owner: hir::OwnerId) {
        match res {
            Res::Def(kind, id) if !matches!(kind, DefKind::Use | DefKind::Impl { .. }) => {
                let target = Target::Def(self.def(id));
                self.reference(ident, target, owner);
            }
            Res::Local(binding) => self.reference(ident, Target::Local(binding), owner),
            // `Self` names the type of its impl, or the type that holds it.
            Res::SelfTyAlias { alias_to: id, .. } | Res::SelfCtor(id) => {
                if let Some(adt) = self.tcx.type_of(id).skip_binder().ty_adt_def() {
                    let target = Target::Def(self.def(adt.did()));
                    self.reference(ident, target, owner);
                }
            }
            _ => {}
        }
    }

    /// Records each name below `root`: the children of each module, the variants of each enum, the items of each trait
    /// and the public items of the inherent impls of each type, with no `#[doc(hidden)]` or unstable name. A module of
    /// this crate gives each name that it binds, so completion in it lists its private items and imports. Another module
    /// gives its public names. Each holder comes once. A module of another crate comes only when `other`, because the
    /// facts of that crate hold it.
    fn walk(&mut self, root: DefId, other: bool) {
        let tcx = self.tcx;
        if !self.walked.insert(root) {
            return;
        }
        let mut holders = vec![root];
        while let Some(holder) = holders.pop() {
            self.holders.push(holder);
            let kind = tcx.def_kind(holder);
            let mut names: Vec<(rustc_span::Symbol, DefId)> = match kind {
                // `module_children` has no local provider, so a module of this crate takes the local query.
                DefKind::Mod => (holder.as_local())
                    .map_or_else(|| tcx.module_children(holder), |local| tcx.module_children_local(local))
                    .iter()
                    // A private `extern crate` item or `use` of a crate adds no name: the extern prelude holds each crate.
                    .filter(|child| {
                        child.vis.is_public()
                            || (holder.is_local()
                                && !matches!(child.res, Res::Def(DefKind::Mod, id) if id.is_crate_root()))
                    })
                    .filter_map(|child| match child.res {
                        Res::Def(kind, id) if named(kind).is_some() => Some((child.ident.name, id)),
                        _ => None,
                    })
                    .collect(),
                DefKind::Enum => (tcx.adt_def(holder).variants().iter())
                    .map(|variant| (variant.name, variant.def_id))
                    .collect(),
                DefKind::Trait => (tcx.associated_item_def_ids(holder).iter())
                    .filter_map(|&item| Some((tcx.opt_item_name(item)?, item)))
                    .collect(),
                _ => Vec::new(),
            };
            if matches!(kind, DefKind::Struct | DefKind::Enum | DefKind::Union) {
                for &implementation in tcx.inherent_impls(holder) {
                    let items = tcx.associated_item_def_ids(implementation).iter();
                    let public = items.filter(|&&item| tcx.visibility(item).is_public());
                    names.extend(public.filter_map(|&item| Some((tcx.opt_item_name(item)?, item))));
                }
            }
            let parent = self.def(holder);
            for (name, id) in names {
                if self.exports.len() + self.defs.len() >= LIMIT {
                    self.full = true;
                    return;
                }
                // A crate can name an unstable item only with its feature, which completion does not yet read.
                let unstable = tcx
                    .lookup_stability(id)
                    .is_some_and(|stability| stability.is_unstable());
                if named(tcx.def_kind(id)).is_none() || tcx.is_doc_hidden(id) || unstable {
                    continue;
                }
                let target = self.def(id);
                if self.exported.insert((parent, name, target)) {
                    let [first, length] = self.text(name.as_str());
                    self.exports.push([parent, first, length, target]);
                }
                let holds = matches!(
                    tcx.def_kind(id),
                    DefKind::Mod | DefKind::Enum | DefKind::Trait | DefKind::Struct | DefKind::Union
                );
                if holds && (other || id.is_local()) && self.walked.insert(id) {
                    holders.push(id);
                }
            }
        }
    }

    /// Records the members of definition `id` of the crate: the signature of a function, the fields of a struct or a
    /// union, and an impl. With `public`, a member that another crate cannot name stays out.
    fn member(&mut self, id: DefId, public: bool) {
        match self.tcx.def_kind(id) {
            DefKind::Fn | DefKind::AssocFn => self.function(id),
            DefKind::Struct | DefKind::Union => self.fields_of(id, public),
            DefKind::Impl { .. } => self.implementation(id, public),
            _ => {}
        }
    }

    /// Records the members of the public names of `crates`: the fields of each public struct and union, the signature of
    /// each public function and trait item, each inherent impl of a public type, each impl of a public trait, and each
    /// inherent impl of a primitive type that these crates hold.
    fn public(&mut self, crates: &[CrateNum]) {
        let tcx = self.tcx;
        for index in 0..self.holders.len() {
            let holder = self.holders[index];
            match tcx.def_kind(holder) {
                DefKind::Struct | DefKind::Union | DefKind::Enum => {
                    self.member(holder, true);
                    for &implementation in tcx.inherent_impls(holder) {
                        self.implementation(implementation, true);
                    }
                }
                DefKind::Trait => {
                    for &item in tcx.associated_item_def_ids(holder) {
                        self.member(item, true);
                    }
                }
                _ => {}
            }
        }
        for index in 0..self.exports.len() {
            let target = self.defs[self.exports[index][3] as usize];
            if tcx.def_kind(target) == DefKind::Fn {
                self.function(target);
            }
        }
        for &krate in crates {
            for &implementation in tcx.trait_impls_in_crate(krate) {
                self.implementation(implementation, true);
            }
        }
        let integers = [
            ty::IntTy::Isize,
            ty::IntTy::I8,
            ty::IntTy::I16,
            ty::IntTy::I32,
            ty::IntTy::I64,
            ty::IntTy::I128,
        ];
        let unsigned = [
            ty::UintTy::Usize,
            ty::UintTy::U8,
            ty::UintTy::U16,
            ty::UintTy::U32,
            ty::UintTy::U64,
            ty::UintTy::U128,
        ];
        let floats = [ty::FloatTy::F16, ty::FloatTy::F32, ty::FloatTy::F64, ty::FloatTy::F128];
        let primitives = [
            SimplifiedType::Bool,
            SimplifiedType::Char,
            SimplifiedType::Str,
            SimplifiedType::Slice,
            SimplifiedType::Array,
        ]
        .into_iter()
        .chain(integers.map(SimplifiedType::Int))
        .chain(unsigned.map(SimplifiedType::Uint))
        .chain(floats.map(SimplifiedType::Float));
        for primitive in primitives {
            for &implementation in tcx.incoherent_impls(primitive) {
                if crates.contains(&implementation.krate) {
                    self.implementation(implementation, true);
                }
            }
        }
    }

    /// Whether another crate can name `id`: it is public, not `#[doc(hidden)]` and not unstable.
    fn nameable(&self, id: DefId) -> bool {
        let tcx = self.tcx;
        let unstable = tcx
            .lookup_stability(id)
            .is_some_and(|stability| stability.is_unstable());
        tcx.visibility(id).is_public() && !tcx.is_doc_hidden(id) && !unstable
    }

    /// `0` for a public item, else the definition of the module that can see it, plus one.
    fn visibility(&mut self, id: DefId) -> u32 {
        match self.tcx.visibility(id) {
            ty::Visibility::Public => 0,
            ty::Visibility::Restricted(module) => self.def(module.to_def_id()) + 1,
        }
    }

    /// Records the signature of the function `id`: whether it takes `self`, and the type that it returns.
    fn function(&mut self, id: DefId) {
        let tcx = self.tcx;
        if !self.signed.insert(id) {
            return;
        }
        let method = tcx.def_kind(id) == DefKind::AssocFn && tcx.associated_item(id).is_method();
        let output = self.ty(tcx.fn_sig(id).skip_binder().skip_binder().output(), Scope::Signature, 0);
        let visibility = self.visibility(id);
        let def = self.def(id);
        self.functions.push([def, u32::from(method), output, visibility]);
    }

    /// Records the fields of the struct or union `id`. With `public`, only its public fields.
    fn fields_of(&mut self, id: DefId, public: bool) {
        let tcx = self.tcx;
        if !matches!(tcx.def_kind(id), DefKind::Struct | DefKind::Union) {
            return;
        }
        let holder = self.def(id);
        for field in &tcx.adt_def(id).non_enum_variant().fields {
            if public && !self.nameable(field.did) {
                continue;
            }
            let ty = self.ty(tcx.type_of(field.did).skip_binder(), Scope::Signature, 0);
            let visibility = self.visibility(field.did);
            let def = self.def(field.did);
            self.fields.push([holder, def, ty, visibility]);
        }
    }

    /// Records the impl `id`. With `public`, an impl of a trait or for a type that another crate cannot name stays out,
    /// and so does an item that it cannot name. A negative impl stays out.
    fn implementation(&mut self, id: DefId, public: bool) {
        let tcx = self.tcx;
        if !self.implemented.insert(id) {
            return;
        }
        let of = tcx
            .impl_opt_trait_ref(id)
            .map(|reference| reference.skip_binder().def_id);
        if let Some(of) = of
            && (tcx.impl_polarity(id) == ty::ImplPolarity::Negative || (public && !self.nameable(of)))
        {
            return;
        }
        let this = tcx.type_of(id).skip_binder();
        if public
            && let ty::Adt(adt, _) = this.kind()
            && !self.nameable(adt.did())
        {
            return;
        }
        let (mut types, mut items) = (Vec::new(), Vec::new());
        for &item in tcx.associated_item_def_ids(id) {
            match tcx.def_kind(item) {
                DefKind::AssocFn if of.is_none() && (!public || self.nameable(item)) => {
                    self.function(item);
                    items.push(self.def(item));
                }
                DefKind::AssocConst { .. } if of.is_none() && (!public || self.nameable(item)) => {
                    items.push(self.def(item));
                }
                // A synthetic associated type, such as the type of an `impl Trait` in a trait, has no name.
                DefKind::AssocTy => {
                    if let Some((of, name)) = of.zip(tcx.opt_item_name(item)) {
                        let ty = self.ty(tcx.type_of(item).skip_binder(), Scope::Signature, 0);
                        types.extend(self.associated(of, name, ty));
                    }
                }
                _ => {}
            }
        }
        // A blanket impl holds for each type with the bounds of its parameter. A bound with no items, such as `Sized`,
        // changes no member, so it stays out.
        let mut bounds = Vec::new();
        if let ty::Param(param) = this.kind() {
            for (clause, _) in tcx.clauses_of(id).clauses {
                if let Some(bound) = clause.as_trait_clause()
                    && matches!(bound.self_ty().skip_binder().kind(), ty::Param(other) if other.index == param.index)
                    && !tcx.associated_item_def_ids(bound.def_id()).is_empty()
                {
                    bounds.push(self.def(bound.def_id()));
                }
            }
        }
        let this = self.ty(this, Scope::Signature, 0);
        let of = of.map_or(0, |of| self.def(of) + 1);
        let [types, bounds, items] = [types, bounds, items].map(|list| self.list(&list));
        self.impls
            .push([of, this, types[0], types[1], bounds[0], bounds[1], items[0], items[1]]);
    }

    /// The range of `text` in the text of the file.
    fn text(&mut self, text: &str) -> [u32; 2] {
        if let Some(&range) = self.texts.get(text) {
            return range;
        }
        let range = [self.text.len() as u32, text.len() as u32];
        self.text.push_str(text);
        self.texts.insert(text.to_owned(), range);
        range
    }

    /// The range of a new list of `numbers`.
    fn list(&mut self, numbers: &[u32]) -> [u32; 2] {
        let range = [self.lists.len() as u32, numbers.len() as u32];
        self.lists.extend(numbers);
        range
    }

    /// The numbers in a list of the associated type `name` of the trait `of`, which is the type `ty`.
    fn associated(&mut self, of: DefId, name: rustc_span::Symbol, ty: u32) -> [u32; 4] {
        let [first, length] = self.text(name.as_str());
        [self.def(of), first, length, ty]
    }

    /// The index of the type with the tag and the numbers `row` and with `list`, which it gets when the table lacks it.
    fn typed(&mut self, row: [u32; 3], list: Vec<u32>) -> u32 {
        let record = (row, list);
        if let Some(&index) = self.typed.get(&record) {
            return index;
        }
        if self.types.len() + self.defs.len() >= LIMIT {
            self.full = true;
            return 0;
        }
        let index = self.types.len() as u32;
        let [first, count] = self.list(&record.1);
        self.types.push([row[0], row[1], row[2], first, count]);
        self.typed.insert(record, index);
        index
    }

    /// The index of `ty`, after the index of each type that it holds.
    fn ty(&mut self, ty: Ty<'tcx>, scope: Scope, depth: usize) -> u32 {
        let tcx = self.tcx;
        if depth >= DEPTH {
            return self.typed([0; 3], Vec::new());
        }
        let next = depth + 1;
        let (row, list) = match ty.kind().clone() {
            ty::Param(param) => match scope {
                Scope::Signature => ([1, param.index, 0], Vec::new()),
                Scope::Body(owner) => return self.bounded(owner, param.index, next),
            },
            ty::Adt(adt, args) => {
                let def = self.def(adt.did());
                let args = (args.iter())
                    .map(|arg| match arg.as_type() {
                        Some(arg) => self.ty(arg, scope, next),
                        None => self.typed([0; 3], Vec::new()),
                    })
                    .collect();
                ([2, def, 0], args)
            }
            ty::Ref(_, inner, mutability) | ty::RawPtr(inner, mutability) => {
                let tag = if matches!(ty.kind(), ty::Ref(..)) { 3 } else { 4 };
                let inner = self.ty(inner, scope, next);
                ([tag, inner, u32::from(mutability.is_mut())], Vec::new())
            }
            ty::Slice(inner) | ty::Array(inner, _) => {
                let tag = if matches!(ty.kind(), ty::Slice(_)) { 5 } else { 6 };
                ([tag, self.ty(inner, scope, next), 0], Vec::new())
            }
            ty::Str => ([7, 0, 0], Vec::new()),
            ty::Bool | ty::Char | ty::Int(_) | ty::Uint(_) | ty::Float(_) | ty::Never => {
                let name = ty.to_string();
                let number = PRIMITIVES.iter().position(|&primitive| primitive == name);
                (number.map_or([0; 3], |number| [8, number as u32, 0]), Vec::new())
            }
            ty::Tuple(types) => {
                let types = types.iter().map(|inner| self.ty(inner, scope, next)).collect();
                ([9, 0, 0], types)
            }
            ty::Alias(_, alias) => match alias.kind {
                ty::AliasTyKind::Projection { def_id } => match tcx.opt_item_name(def_id) {
                    Some(name) => {
                        let base = self.ty(alias.args.type_at(0), scope, next);
                        let of = self.def(tcx.parent(def_id));
                        ([10, base, of], self.text(name.as_str()).to_vec())
                    }
                    None => ([0; 3], Vec::new()),
                },
                ty::AliasTyKind::Opaque { def_id } => {
                    let clauses: Vec<Clause<'tcx>> = (tcx.explicit_item_bounds(def_id))
                        .iter_instantiated_copied(tcx, alias.args)
                        .map(|bound| bound.skip_norm_wip().0)
                        .collect();
                    // The binder of a bound shifts each lifetime of a parameter that the type holds.
                    let this = |self_ty: Ty<'tcx>| match self_ty.kind() {
                        ty::Alias(_, this) => {
                            matches!(this.kind, ty::AliasTyKind::Opaque { def_id: id } if id == def_id)
                        }
                        _ => false,
                    };
                    return self.bounds(&clauses, this, scope, next);
                }
                _ => ([0; 3], Vec::new()),
            },
            ty::Dynamic(predicates, _) => {
                let mut traits = Vec::new();
                if let Some(principal) = predicates.principal_def_id() {
                    self.supertraits(principal, &mut traits);
                }
                let projections: Vec<_> = (predicates.projection_bounds())
                    .filter_map(|projection| {
                        let projection = projection.skip_binder();
                        Some((
                            projection.def_id,
                            tcx.opt_item_name(projection.def_id)?,
                            projection.term.as_type()?,
                        ))
                    })
                    .collect();
                return self.encode_bounds(traits, projections, scope, next);
            }
            _ => ([0; 3], Vec::new()),
        };
        self.typed(row, list)
    }

    /// The bounds type of each trait of `clauses` whose self type `this` takes, with its supertraits, and of each
    /// associated type that `clauses` give such a self type.
    fn bounds(&mut self, clauses: &[Clause<'tcx>], this: impl Fn(Ty<'tcx>) -> bool, scope: Scope, depth: usize) -> u32 {
        let tcx = self.tcx;
        let (mut traits, mut projections) = (Vec::new(), Vec::new());
        for clause in clauses {
            if let Some(bound) = clause.as_trait_clause()
                && this(bound.self_ty().skip_binder())
            {
                self.supertraits(bound.def_id(), &mut traits);
            } else if let Some(projection) = clause.as_projection_clause()
                && this(projection.skip_binder().self_ty())
                && let Some(term) = projection.skip_binder().term.as_type()
                && let Some(name) = tcx.opt_item_name(projection.skip_binder().def_id())
            {
                projections.push((projection.skip_binder().def_id(), name, term));
            }
        }
        self.encode_bounds(traits, projections, scope, depth)
    }

    fn encode_bounds(
        &mut self,
        traits: Vec<DefId>,
        projections: Vec<(DefId, rustc_span::Symbol, Ty<'tcx>)>,
        scope: Scope,
        depth: usize,
    ) -> u32 {
        let tcx = self.tcx;
        let count = traits.len() as u32;
        let mut list: Vec<u32> = traits.into_iter().map(|of| self.def(of)).collect();
        for (item, name, term) in projections {
            let ty = self.ty(term, scope, depth);
            list.extend(self.associated(tcx.parent(item), name, ty));
        }
        self.typed([11, count, 0], list)
    }

    /// The bounds type of generic parameter `index` in the body of `owner`, from the clauses of `owner` and its parents.
    fn bounded(&mut self, owner: DefId, index: u32, depth: usize) -> u32 {
        if let Some(&ty) = self.bounded.get(&(owner, index)) {
            return ty;
        }
        let tcx = self.tcx;
        let mut clauses = Vec::new();
        let mut item = Some(owner);
        while let Some(next) = item {
            let generic = tcx.clauses_of(next);
            clauses.extend(generic.clauses.iter().map(|&(clause, _)| clause));
            item = generic.parent;
        }
        let this = |self_ty: Ty<'tcx>| matches!(self_ty.kind(), ty::Param(param) if param.index == index);
        let ty = self.bounds(&clauses, this, Scope::Body(owner), depth);
        self.bounded.insert((owner, index), ty);
        ty
    }

    /// Adds `root` and each trait that it names as a supertrait, once, to `traits`.
    fn supertraits(&self, root: DefId, traits: &mut Vec<DefId>) {
        let tcx = self.tcx;
        let mut next = vec![root];
        while let Some(of) = next.pop() {
            if traits.contains(&of) {
                continue;
            }
            traits.push(of);
            for (clause, _) in tcx.explicit_super_clauses_of(of).skip_binder() {
                if let Some(bound) = clause.as_trait_clause()
                    && matches!(bound.self_ty().skip_binder().kind(), ty::Param(param) if param.index == 0)
                {
                    next.push(bound.def_id());
                }
            }
        }
    }

    fn encode(&mut self) -> Vec<u8> {
        let tcx = self.tcx;
        // The head and name places add files, so the definitions come first.
        let mut defs = Vec::with_capacity(self.defs.len());
        for index in 0..self.defs.len() {
            let id = self.defs[index];
            let path = if self.canonical {
                with_no_visible_paths!(with_no_trimmed_paths!(with_resolve_crate_name!(tcx.def_path_str(id))))
            } else {
                with_no_trimmed_paths!(with_resolve_crate_name!(tcx.def_path_str(id)))
            };
            let first = self.text.len() as u32;
            self.text.push_str(&path);
            // Most paths end with their name.
            let name = tcx.opt_item_name(id);
            let text = name.as_ref().map_or("", |name| name.as_str());
            let text = match path.strip_suffix(text) {
                Some(before) => [first + before.len() as u32, text.len() as u32],
                None => self.text(text),
            };
            let name = (tcx.def_ident_span(id))
                .zip(name)
                .and_then(|(span, name)| self.place(Ident::new(name, span), false));
            // Only a module asks for its node: a synthetic definition, such as an `impl Trait` in a trait, has none.
            let local = id.as_local().filter(|_| tcx.def_kind(id) == DefKind::Mod);
            let body = local.and_then(|local| match tcx.hir_node_by_def_id(local) {
                hir::Node::Crate(module)
                | hir::Node::Item(&hir::Item {
                    kind: hir::ItemKind::Mod(_, module),
                    ..
                }) => Some(module.spans.inner_span),
                _ => None,
            });
            let head = match body {
                Some(body) => self.span(body),
                None => (self.span(tcx.def_span(id))).filter(|head| name.is_none_or(|name| name[0] == head[0])),
            };
            let hash = tcx.def_path_hash(id).0.to_le_bytes();
            defs.extend(hash.as_chunks().0.iter().map(|&number| u32::from_le_bytes(number)));
            defs.extend([named(tcx.def_kind(id)).unwrap_or(17), u32::from(id.is_local())]);
            defs.extend(text);
            defs.extend([first, path.len() as u32]);
            defs.extend(
                [name, head]
                    .map(|place| place.unwrap_or([u32::MAX, 0, 0]))
                    .as_flattened(),
            );
        }
        let (mut files, mut lines, mut wide) = (Vec::new(), Vec::new(), Vec::new());
        for file in std::mem::take(&mut self.files) {
            let name = self.text(&tcx.sess.source_map().filename_for_diagnostics(&file.name).to_string());
            let disk = |at: RelativeBytePos| file.original_relative_byte_pos(file.absolute_position(at)).0;
            let first = [lines.len(), wide.len()];
            lines.extend(file.lines().iter().map(|&line| disk(line)));
            let mut saved = 0;
            wide.extend(file.multibyte_chars.iter().map(|char| {
                saved += if char.bytes == 2 { 1 } else { 2 };
                [disk(char.pos) + u32::from(char.bytes), saved]
            }));
            files.extend(name);
            files.extend(
                [first[0], lines.len() - first[0], first[1], wide.len() - first[1]].map(|number| number as u32),
            );
        }
        // A reader finds the name at a place with a binary search, so the references and bindings go in place order.
        let mut order: Vec<usize> = (0..self.bindings.len()).collect();
        order.sort_by_key(|&binding| self.bindings[binding]);
        let mut rank = vec![0; order.len()];
        for (at, &binding) in order.iter().enumerate() {
            rank[binding] = at as u32;
        }
        let mut refs: Vec<[u32; 6]> = (self.refs.iter())
            .filter_map(|&Ref { place, target, owner }| {
                let target = match target {
                    Target::Def(def) => def,
                    Target::Local(binding) => self.defs.len() as u32 + rank[*self.binding.get(&binding)? as usize],
                };
                let [file, start, end] = place;
                Some([file, start, end, target, owner, u32::from(self.calls.contains(&place))])
            })
            .collect();
        refs.sort_unstable();
        self.bindings.sort_unstable();
        // A reader finds the function of a definition with a binary search.
        self.functions.sort_unstable();
        let tables: [(usize, &[u32]); 12] = [
            (6, &files),
            (1, &lines),
            (2, wide.as_flattened()),
            (16, &defs),
            (6, refs.as_flattened()),
            (6, self.bindings.as_flattened()),
            (4, self.exports.as_flattened()),
            (5, self.types.as_flattened()),
            (4, self.functions.as_flattened()),
            (4, self.fields.as_flattened()),
            (8, self.impls.as_flattened()),
            (1, &self.lists),
        ];
        let counts = tables.map(|(width, table)| (table.len() / width) as u32);
        let mut bytes = b"sr-facts".to_vec();
        for table in [&[5][..], &counts, &[self.text.len() as u32]]
            .into_iter()
            .chain(tables.map(|(_, table)| table))
        {
            bytes.extend(table.iter().flat_map(|number| number.to_le_bytes()));
        }
        bytes.extend_from_slice(self.text.as_bytes());
        bytes
    }
}

impl<'tcx> Visitor<'tcx> for Facts<'tcx> {
    type NestedFilter = nested_filter::OnlyBodies;

    fn maybe_tcx(&mut self) -> TyCtxt<'tcx> {
        self.tcx
    }

    fn visit_nested_body(&mut self, id: hir::BodyId) {
        let outer = self.typeck.replace(self.tcx.typeck_body(id));
        self.visit_body(self.tcx.hir_body(id));
        self.typeck = outer;
    }

    fn visit_path(&mut self, path: &hir::Path<'tcx>, id: HirId) {
        // The last name of a `use` path has no resolution of its own. Its path has one for each namespace.
        if let Some(last) = path.segments.last()
            && matches!(last.res, Res::Err)
        {
            self.resolved(last.ident, path.res, id.owner);
        }
        intravisit::walk_path(self, path);
    }

    fn visit_path_segment(&mut self, segment: &'tcx hir::PathSegment<'tcx>) {
        self.resolved(segment.ident, segment.res, segment.hir_id.owner);
        intravisit::walk_path_segment(self, segment);
    }

    fn visit_qpath(&mut self, qpath: &'tcx hir::QPath<'tcx>, id: HirId, _: Span) {
        if let hir::QPath::TypeRelative(_, segment) = qpath
            && let Some(typeck) = self.typeck
            && let Some(def) = typeck.type_dependent_def_id(id)
        {
            let target = Target::Def(self.def(def));
            self.reference(segment.ident, target, id.owner);
        }
        intravisit::walk_qpath(self, qpath, id);
    }

    fn visit_impl_item(&mut self, item: &'tcx hir::ImplItem<'tcx>) {
        // The name of an item of the impl of a trait also names the item of the trait, so a rename changes both.
        if let hir::ImplItemImplKind::Trait {
            trait_item_def_id: Ok(id),
            ..
        } = item.impl_kind
        {
            let target = Target::Def(self.def(id));
            self.reference(item.ident, target, item.owner_id);
        }
        intravisit::walk_impl_item(self, item);
    }

    fn visit_pat(&mut self, pat: &'tcx hir::Pat<'tcx>) {
        if let hir::PatKind::Binding(_, id, ident, _) = pat.kind
            && let Some(ty) = self.typeck.and_then(|typeck| typeck.node_type_opt(id))
            && !self.binding.contains_key(&id)
            && let Some(place) = self.place(ident, true)
        {
            let next = self.bindings.len() as u32;
            let index = *self.placed.entry(place).or_insert(next);
            if index == next {
                let (printed, typed) = if ty.references_error() {
                    (String::new(), self.typed([0; 3], Vec::new()))
                } else {
                    let scope = Scope::Body(pat.hir_id.owner.to_def_id());
                    (printed(self.tcx, ty), self.ty(ty, scope, 0))
                };
                let ([file, start, end], [first, length]) = (place, self.text(&printed));
                self.bindings.push([file, start, end, first, length, typed]);
            }
            self.binding.insert(id, index);
        }
        // A later alternative of an or-pattern names the binding of the first one.
        if let hir::PatKind::Binding(_, id, ident, _) = pat.kind
            && id != pat.hir_id
        {
            self.reference(ident, Target::Local(id), pat.hir_id.owner);
        }
        if let hir::PatKind::Struct(qpath, fields, _) = &pat.kind
            && let Some(typeck) = self.typeck
        {
            let named = fields.iter().map(|field| (field.hir_id, field.ident));
            let (res, ty) = (typeck.qpath_res(qpath, pat.hir_id), typeck.node_type_opt(pat.hir_id));
            self.fields(res, ty, named, pat.hir_id.owner);
        }
        intravisit::walk_pat(self, pat);
    }

    fn visit_expr(&mut self, expr: &'tcx hir::Expr<'tcx>) {
        let owner = expr.hir_id.owner;
        match expr.kind {
            hir::ExprKind::Call(callee, _) => {
                if let hir::ExprKind::Path(qpath) = &callee.kind {
                    let segment = match qpath {
                        hir::QPath::Resolved(_, path) => path.segments.last(),
                        hir::QPath::TypeRelative(_, segment) => Some(*segment),
                    };
                    if let Some(place) = segment.and_then(|segment| self.place(segment.ident, true)) {
                        self.calls.insert(place);
                    }
                }
            }
            hir::ExprKind::MethodCall(segment, ..) => {
                if let Some(def) = self.typeck.and_then(|typeck| typeck.type_dependent_def_id(expr.hir_id)) {
                    let target = Target::Def(self.def(def));
                    if let Some(place) = self.place(segment.ident, true) {
                        self.calls.insert(place);
                    }
                    self.reference(segment.ident, target, owner);
                }
            }
            hir::ExprKind::Field(base, ident) => {
                if let Some(typeck) = self.typeck
                    && let Some(index) = typeck.opt_field_index(expr.hir_id)
                    && let Some(ty) = typeck.expr_ty_adjusted_opt(base)
                    && let ty::Adt(adt, _) = ty.kind()
                    && (adt.is_struct() || adt.is_union())
                    && let Some(field) = adt.non_enum_variant().fields.get(index)
                {
                    let target = Target::Def(self.def(field.did));
                    self.reference(ident, target, owner);
                }
            }
            hir::ExprKind::Struct(qpath, fields, _) => {
                if let Some(typeck) = self.typeck {
                    // rustc writes the range `start..end` as a struct whose fields have the places of its bounds.
                    let written = fields
                        .iter()
                        .filter(|field| field.ident.span.desugaring_kind().is_none());
                    let named = written.map(|field| (field.hir_id, field.ident));
                    self.fields(
                        typeck.qpath_res(qpath, expr.hir_id),
                        typeck.expr_ty_opt(expr),
                        named,
                        owner,
                    );
                }
            }
            // `offset_of!` names a field, then a field of that field. The field of an enum has its variant before it.
            hir::ExprKind::OffsetOf(_, named) => {
                let data = self.typeck.and_then(|typeck| typeck.offset_of_data().get(expr.hir_id));
                let mut named = named.iter();
                for (ty, variant, field) in data.into_iter().flatten() {
                    let ty::Adt(adt, _) = ty.kind() else {
                        // The number of a tuple field names no definition.
                        named.next();
                        continue;
                    };
                    let variant = adt.variant(*variant);
                    let defs = [
                        adt.is_enum().then_some(variant.def_id),
                        Some(variant.fields[*field].did),
                    ];
                    for (def, &ident) in defs.into_iter().flatten().zip(named.by_ref()) {
                        let target = Target::Def(self.def(def));
                        self.reference(ident, target, owner);
                    }
                }
            }
            _ => {}
        }
        intravisit::walk_expr(self, expr);
    }
}

/// The LLVM backend with the queries of this file. The delegation gives it each other method with the signature that the
/// trait has in this release of the compiler.
struct Backend(Box<dyn CodegenBackend>);

impl CodegenBackend for Backend {
    reuse CodegenBackend::* { self.0 }

    fn provide(&self, providers: &mut Providers) {
        self.0.provide(providers);
        #[cfg(version("1.102"))]
        let query = &mut providers.queries.required_analysis;
        #[cfg(not(version("1.102")))]
        let query = &mut providers.queries.analysis;
        ANALYSIS.get_or_init(|| *query);
        *query = analysis;
        let query = &mut providers.queries.check_private_in_public;
        PRIVATE.get_or_init(|| *query);
        *query = private;
    }
}

/// The entry that rustc calls when `-Zcodegen-backend` names this library.
#[unsafe(no_mangle)]
fn __rustc_codegen_backend() -> Box<dyn CodegenBackend> {
    Box::new(Backend(rustc_codegen_llvm::LlvmCodegenBackend::new()))
}
