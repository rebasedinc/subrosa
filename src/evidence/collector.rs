//! The fact collector of a check. The stock `rustc` or `clippy-driver` loads it with `-Zcodegen-backend`, so one
//! compile gives the diagnostics, the Clippy lints and the facts. It gives each method of the backend to the LLVM
//! backend, so the outputs of the compile stay those of the driver.
//!
//! Beside the lints of a crate, it writes `<out-dir>/<crate><extra>.facts` in the state encoding of Subrosa
//! (`format::state`): each integer and length is an unsigned LEB128 varint. A crate with an error gets the facts that
//! type checking gives: a name that it could not resolve or type has no reference.
//!
//! | Field | Encoding |
//! | --- | --- |
//! | magic, `sr-facts` | 8 bytes |
//! | version | varint |
//! | source files | count, then each file |
//! | definitions | count, then each definition |
//! | references | count, then each reference |
//! | bindings | count, then each binding |
//! | exports | count, then each export |
//! | types | count, then each type |
//! | functions | count, then each function |
//! | fields | count, then each field |
//! | impls | count, then each impl |
//!
//! A file has the name that the JSON diagnostics give, then its lines and its characters of more than one byte. Its lines
//! are a count, then the start of each line minus the start of the line before it. Its characters are a count, then the
//! start of each character minus the start of the character before it, and the bytes of the character. A start counts
//! the bytes of the file on disk. A line ends at `\n`, and the first line starts after a byte order mark.
//!
//! A definition has its `DefPathHash` (16 bytes, little-endian), whether the crate defines it, its kind, name and path,
//! then the place of its name and the place of its head. The head of a module of the crate is its body, which for a
//! module file is that whole file. A place is `0`, or `1` and a file, a start and a length. The start and length count
//! the bytes of the file on disk. A reference has the place of its name, its target, its owner
//! and whether it calls the target. A target below the count of definitions names a definition. Another target names
//! the binding at the target minus that count. A binding has the place of its name, its type as rustc prints it, which is
//! empty when the type holds an error, and the index of its type. The references and the bindings come in the order of
//! their places. An export is a name that a module, an enum, a trait or a type holds: the definition that holds it, its
//! name and the definition that it names. A module of the crate gives each name that it binds, also a private item or
//! import. Another holder gives each public name that another crate can use.
//!
//! The types, functions, fields and impls let a reader list the members of a type (task 14a, V5 step 2). A type is a tag,
//! then the parts of that kind of type. A part that is a type is the index of an earlier type.
//!
//! | Tag | Type | Parts |
//! | --- | --- | --- |
//! | 0 | unknown, such as a closure or an error | none |
//! | 1 | a generic parameter of the item of a signature | its index in the generics of that item |
//! | 2 | a struct, an enum or a union | the definition, a count, then each generic argument (unknown for a lifetime or a constant) |
//! | 3, 4 | a reference, a raw pointer | `1` when mutable, else `0` (1 byte), then the type |
//! | 5, 6 | a slice, an array | the element |
//! | 7 | `str` | none |
//! | 8 | another primitive type | its name, such as `u8` or `!` |
//! | 9 | a tuple | a count, then each type |
//! | 10 | an associated type of a trait | the type, the trait and the name |
//! | 11 | a type known by its bounds: an `impl Trait`, a `dyn Trait`, or a generic parameter of a body | a count, then each trait with its supertraits; a count, then each associated type of a bound: the trait, the name and the type |
//!
//! A function has its definition, `1` when it takes `self` (1 byte), the type that it returns, and its visibility. The
//! functions come in the order of their definitions. A field of a struct or a union has the definition that holds it, its
//! definition, its type and its visibility. A visibility is `0` for public, else the definition of the module that can
//! see the item, plus one. An impl has `0` or its trait plus one, its self type, a count and each associated type (its
//! name and its type), a count and each trait that bounds its self type when that type is a generic parameter, then a
//! count and each function and constant of an inherent impl. The types of a signature, a field or an impl name the generic parameters
//! of that item by index.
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
//! against the compiler API of 1.100 and later: `cfg(version("1.102"))` selects each form that changed in 1.102.
#![feature(rustc_private, cfg_version)]
extern crate rustc_codegen_llvm;
extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver;
extern crate rustc_hir;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_structures;

use std::{
    any::Any,
    collections::{HashMap, HashSet},
    sync::{Arc, OnceLock},
};

use rustc_codegen_ssa::{CompiledModules, CrateInfo, TargetConfig, traits::CodegenBackend};
use rustc_data_structures::sync::par_fns;
use rustc_hir::{
    self as hir, HirId,
    def::{DefKind, MacroKinds, Res},
    def_id::{CRATE_DEF_ID, CrateNum, DefId, LOCAL_CRATE, LocalModId},
    intravisit::{self, Visitor},
};
use rustc_metadata::{EncodedMetadata, creader::MetadataLoaderDyn};
#[cfg(version("1.102"))]
use rustc_middle::dep_graph::IncrCompSession;
use rustc_middle::dep_graph::{DepKind, DepNode, DepNodeIndex};
#[cfg(not(version("1.102")))]
use rustc_middle::dep_graph::WorkProductMap;
use rustc_middle::{
    hir::nested_filter,
    ty::{
        self, Clause, Ty, TyCtxt, TypeVisitableExt, TypeckResults,
        fast_reject::SimplifiedType,
        print::{with_forced_trimmed_paths, with_no_trimmed_paths, with_no_visible_paths, with_resolve_crate_name},
    },
    util::Providers,
};
#[cfg(not(version("1.102")))]
use rustc_session::IncrCompSession;
use rustc_session::{
    CodegenBackendInit, EarlySession, Session,
    config::{OutputFilenames, PrintRequest},
};
use rustc_span::{Ident, RelativeBytePos, SourceFile, Span, fatal_error::catch_fatal_errors};
use rustc_structures::CrateType;

/// The most definitions, references, bindings and exports of one crate. A larger crate writes no facts.
const LIMIT: usize = 1 << 22;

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
    let stop = ANALYSIS.get().and_then(|original| catch_fatal_errors(|| original(tcx, ())).err());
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
    // A failed write leaves no file. Subrosa then reports the facts of the unit as missing.
    drop(std::fs::write(
        tcx.output_filenames(()).with_extension("facts"),
        facts.encode(),
    ));
}

/// The facts of one crate while the collector visits it.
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
    /// Each export: the definition that holds the name, the name, and the definition that it names.
    exports: Vec<(u32, String, u32)>,
    exported: HashSet<(u32, rustc_span::Symbol, u32)>,
    /// Each module, enum, trait and type whose public names the collector wrote.
    walked: HashSet<DefId>,
    /// Each holder that `walk` recorded, in its order.
    holders: Vec<DefId>,
    /// The paths are canonical, for the public names of other crates.
    canonical: bool,
    /// The place of each binding, its type as rustc prints it, and the index of its type.
    bindings: Vec<(Place, String, u32)>,
    binding: HashMap<HirId, u32>,
    /// The binding at each place. An `async fn` binds each parameter again in its body, at the place of the
    /// parameter, and the uses name that second binding. Both are one binding of the facts.
    placed: HashMap<Place, u32>,
    /// The crate has more facts than [`LIMIT`].
    full: bool,
    /// Each type, encoded, in the order of its index. A type comes after each type that it holds.
    types: Vec<Vec<u8>>,
    /// The index of each encoded type.
    typed: HashMap<Vec<u8>, u32>,
    /// The type of the bounds of each generic parameter of a body, by the owner of the body and the index.
    bounded: HashMap<(DefId, u32), u32>,
    /// Each function: its definition, whether it takes `self`, the type that it returns and its visibility.
    functions: Vec<(u32, bool, u32, u32)>,
    signed: HashSet<DefId>,
    /// Each field of a struct or a union: the holder, the field, its type and its visibility.
    fields: Vec<(u32, u32, u32, u32)>,
    impls: Vec<Impl>,
    implemented: HashSet<DefId>,
}

/// An impl: its trait, its self type, its associated types, the traits that bound a generic self type, and the
/// functions and constants of an inherent impl.
struct Impl {
    of: Option<u32>,
    this: u32,
    types: Vec<(String, u32)>,
    bounds: Vec<u32>,
    items: Vec<u32>,
}

/// How a type names a generic parameter: a signature by its index, a body by the bounds of the parameter there.
#[derive(Clone, Copy)]
enum Scope {
    Signature,
    Body(DefId),
}

/// A file, the start of a name in it and its length, in bytes of the file on disk.
type Place = (u32, u32, u32);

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
    let alone = ty.walk().all(|arg| match arg.as_type().map(|part| *part.kind()) {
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

/// The kind name of a definition that a reader can list or show. Other kinds are only targets.
fn named(kind: DefKind) -> Option<&'static str> {
    Some(match kind {
        DefKind::Mod => "module",
        DefKind::Struct => "struct",
        DefKind::Union => "union",
        DefKind::Enum => "enum",
        DefKind::Variant => "variant",
        DefKind::Trait | DefKind::TraitAlias => "trait",
        DefKind::TyAlias | DefKind::ForeignTy | DefKind::AssocTy => "type",
        DefKind::TyParam => "type-parameter",
        DefKind::ConstParam => "const-parameter",
        DefKind::Fn => "function",
        DefKind::AssocFn => "method",
        DefKind::Const { .. } | DefKind::AssocConst { .. } => "constant",
        DefKind::Static { .. } => "static",
        DefKind::Macro(kinds) if kinds.contains(MacroKinds::BANG) => "macro",
        // A macro that only an attribute or a derive can call.
        DefKind::Macro(_) => "attribute",
        DefKind::ExternCrate => "crate",
        DefKind::Field => "field",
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
        Some((index, start, end - start))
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
                let unstable = tcx.lookup_stability(id).is_some_and(|stability| stability.is_unstable());
                if named(tcx.def_kind(id)).is_none() || tcx.is_doc_hidden(id) || unstable {
                    continue;
                }
                let target = self.def(id);
                if self.exported.insert((parent, name, target)) {
                    self.exports.push((parent, name.to_string(), target));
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
            let target = self.defs[self.exports[index].2 as usize];
            if tcx.def_kind(target) == DefKind::Fn {
                self.function(target);
            }
        }
        for &krate in crates {
            for &implementation in tcx.trait_impls_in_crate(krate) {
                self.implementation(implementation, true);
            }
        }
        let integers = [ty::IntTy::Isize, ty::IntTy::I8, ty::IntTy::I16, ty::IntTy::I32, ty::IntTy::I64, ty::IntTy::I128];
        let unsigned = [ty::UintTy::Usize, ty::UintTy::U8, ty::UintTy::U16, ty::UintTy::U32, ty::UintTy::U64, ty::UintTy::U128];
        let floats = [ty::FloatTy::F16, ty::FloatTy::F32, ty::FloatTy::F64, ty::FloatTy::F128];
        let primitives = [SimplifiedType::Bool, SimplifiedType::Char, SimplifiedType::Str, SimplifiedType::Slice, SimplifiedType::Array]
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
        let unstable = tcx.lookup_stability(id).is_some_and(|stability| stability.is_unstable());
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
        self.functions.push((def, method, output, visibility));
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
            self.fields.push((holder, def, ty, visibility));
        }
    }

    /// Records the impl `id`. With `public`, an impl of a trait or for a type that another crate cannot name stays out,
    /// and so does an item that it cannot name. A negative impl stays out.
    fn implementation(&mut self, id: DefId, public: bool) {
        let tcx = self.tcx;
        if !self.implemented.insert(id) {
            return;
        }
        let of = tcx.impl_opt_trait_ref(id).map(|reference| reference.skip_binder().def_id);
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
                DefKind::AssocTy if of.is_some() => {
                    if let Some(name) = tcx.opt_item_name(item) {
                        let ty = self.ty(tcx.type_of(item).skip_binder(), Scope::Signature, 0);
                        types.push((name.to_string(), ty));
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
        let of = of.map(|of| self.def(of));
        self.impls.push(Impl { of, this, types, bounds, items });
    }

    /// The index of the type `record`, which it gets when the table lacks it.
    fn typed(&mut self, record: Vec<u8>) -> u32 {
        if let Some(&index) = self.typed.get(&record) {
            return index;
        }
        if self.types.len() + self.defs.len() >= LIMIT {
            self.full = true;
            return 0;
        }
        let index = self.types.len() as u32;
        self.types.push(record.clone());
        self.typed.insert(record, index);
        index
    }

    /// The index of `ty`, after the index of each type that it holds.
    fn ty(&mut self, ty: Ty<'tcx>, scope: Scope, depth: usize) -> u32 {
        let tcx = self.tcx;
        let mut record = Writer(Vec::new());
        if depth >= DEPTH {
            record.u64(0);
            return self.typed(record.0);
        }
        let next = depth + 1;
        match *ty.kind() {
            ty::Param(param) => match scope {
                Scope::Signature => {
                    record.u64(1);
                    record.u64(u64::from(param.index));
                }
                Scope::Body(owner) => return self.bounded(owner, param.index, next),
            },
            ty::Adt(adt, args) => {
                let def = self.def(adt.did());
                let args: Vec<u32> = (args.iter())
                    .map(|arg| match arg.as_type() {
                        Some(arg) => self.ty(arg, scope, next),
                        None => self.typed(vec![0]),
                    })
                    .collect();
                record.u64(2);
                record.u64(u64::from(def));
                record.seq(&args);
            }
            ty::Ref(_, inner, mutability) | ty::RawPtr(inner, mutability) => {
                let tag = if matches!(ty.kind(), ty::Ref(..)) { 3 } else { 4 };
                let inner = self.ty(inner, scope, next);
                record.u64(tag);
                record.0.push(u8::from(mutability.is_mut()));
                record.u64(u64::from(inner));
            }
            ty::Slice(inner) | ty::Array(inner, _) => {
                let tag = if matches!(ty.kind(), ty::Slice(_)) { 5 } else { 6 };
                let inner = self.ty(inner, scope, next);
                record.u64(tag);
                record.u64(u64::from(inner));
            }
            ty::Str => record.u64(7),
            ty::Bool | ty::Char | ty::Int(_) | ty::Uint(_) | ty::Float(_) | ty::Never => {
                record.u64(8);
                record.str(&ty.to_string());
            }
            ty::Tuple(types) => {
                let types: Vec<u32> = types.iter().map(|inner| self.ty(inner, scope, next)).collect();
                record.u64(9);
                record.seq(&types);
            }
            ty::Alias(_, alias) => match alias.kind {
                ty::AliasTyKind::Projection { def_id } => match tcx.opt_item_name(def_id) {
                    Some(name) => {
                        let base = self.ty(alias.args.type_at(0), scope, next);
                        let of = self.def(tcx.parent(def_id));
                        record.u64(10);
                        record.u64(u64::from(base));
                        record.u64(u64::from(of));
                        record.str(name.as_str());
                    }
                    None => record.u64(0),
                },
                ty::AliasTyKind::Opaque { def_id } => {
                    let clauses: Vec<Clause<'tcx>> = (tcx.explicit_item_bounds(def_id))
                        .iter_instantiated_copied(tcx, alias.args)
                        .map(|bound| bound.skip_norm_wip().0)
                        .collect();
                    return self.bounds(&clauses, |self_ty| self_ty == ty, scope, next);
                }
                _ => record.u64(0),
            },
            ty::Dynamic(predicates, _) => {
                let mut traits = Vec::new();
                if let Some(principal) = predicates.principal_def_id() {
                    self.supertraits(principal, &mut traits);
                }
                let projections: Vec<_> = (predicates.projection_bounds())
                    .filter_map(|projection| {
                        let projection = projection.skip_binder();
                        Some((projection.def_id, tcx.opt_item_name(projection.def_id)?, projection.term.as_type()?))
                    })
                    .collect();
                return self.encode_bounds(traits, projections, scope, next);
            }
            _ => record.u64(0),
        }
        self.typed(record.0)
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
        let traits: Vec<u32> = traits.into_iter().map(|of| self.def(of)).collect();
        let projections: Vec<(u32, String, u32)> = (projections.into_iter())
            .map(|(item, name, term)| (self.def(tcx.parent(item)), name.to_string(), self.ty(term, scope, depth)))
            .collect();
        let mut record = Writer(Vec::new());
        record.u64(11);
        record.seq(&traits);
        record.u64(projections.len() as u64);
        for (of, name, ty) in &projections {
            record.u64(u64::from(*of));
            record.str(name);
            record.u64(u64::from(*ty));
        }
        self.typed(record.0)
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
        let mut w = Writer(Vec::new());
        w.0.extend_from_slice(b"sr-facts");
        w.u64(4);
        // The head and name places add files, so encode the definitions first.
        let mut defs = Writer(Vec::new());
        defs.u64(self.defs.len() as u64);
        for index in 0..self.defs.len() {
            let id = self.defs[index];
            defs.0.extend_from_slice(&tcx.def_path_hash(id).0.to_le_bytes());
            defs.0.push(u8::from(id.is_local()));
            defs.str(named(tcx.def_kind(id)).unwrap_or("other"));
            defs.str(tcx.opt_item_name(id).as_ref().map_or("", |name| name.as_str()));
            let path = if self.canonical {
                with_no_visible_paths!(with_no_trimmed_paths!(with_resolve_crate_name!(tcx.def_path_str(id))))
            } else {
                with_no_trimmed_paths!(with_resolve_crate_name!(tcx.def_path_str(id)))
            };
            defs.str(&path);
            let name = (tcx.def_ident_span(id))
                .zip(tcx.opt_item_name(id))
                .and_then(|(span, name)| self.place(Ident::new(name, span), false));
            // Only a module asks for its node: a synthetic definition, such as an `impl Trait` in a trait, has none.
            let local = id.as_local().filter(|_| tcx.def_kind(id) == DefKind::Mod);
            let body = local.and_then(|local| match tcx.hir_node_by_def_id(local) {
                hir::Node::Crate(module) | hir::Node::Item(&hir::Item { kind: hir::ItemKind::Mod(_, module), .. }) => {
                    Some(module.spans.inner_span)
                }
                _ => None,
            });
            let head = match body {
                Some(body) => self.span(body),
                None => (self.span(tcx.def_span(id))).filter(|head| name.is_none_or(|name| name.0 == head.0)),
            };
            for place in [name, head] {
                defs.place(place);
            }
        }
        w.u64(self.files.len() as u64);
        for file in &self.files {
            w.str(&tcx.sess.source_map().filename_for_diagnostics(&file.name).to_string());
            let disk = |at: RelativeBytePos| file.original_relative_byte_pos(file.absolute_position(at)).0;
            let lines = file.lines().iter().map(|&line| (disk(line), None));
            let chars = (file.multibyte_chars.iter()).map(|wide| (disk(wide.pos), Some(wide.bytes)));
            for starts in [lines.collect::<Vec<_>>(), chars.collect()] {
                w.u64(starts.len() as u64);
                let mut last = 0;
                for (start, bytes) in starts {
                    w.u64(u64::from(start.saturating_sub(last)));
                    w.0.extend(bytes);
                    last = start;
                }
            }
        }
        w.0.extend_from_slice(&defs.0);
        // A reader finds the name at a place with a binary search, so the references and bindings go in place order.
        let mut order: Vec<usize> = (0..self.bindings.len()).collect();
        order.sort_by_key(|&binding| self.bindings[binding].0);
        let mut rank = vec![0; order.len()];
        for (at, &binding) in order.iter().enumerate() {
            rank[binding] = at as u64;
        }
        let defs = self.defs.len() as u64;
        let mut refs: Vec<_> = (self.refs.iter())
            .filter_map(|r| {
                let target = match r.target {
                    Target::Def(def) => u64::from(def),
                    Target::Local(binding) => defs + rank[*self.binding.get(&binding)? as usize],
                };
                Some((r.place, target, r.owner))
            })
            .collect();
        refs.sort_unstable();
        w.u64(refs.len() as u64);
        for (place, target, owner) in refs {
            w.place(Some(place));
            w.u64(target);
            w.u64(u64::from(owner));
            w.0.push(u8::from(self.calls.contains(&place)));
        }
        w.u64(self.bindings.len() as u64);
        for (place, ty, typed) in order.into_iter().map(|binding| &self.bindings[binding]) {
            w.place(Some(*place));
            w.str(ty);
            w.u64(u64::from(*typed));
        }
        w.u64(self.exports.len() as u64);
        for (parent, name, target) in &self.exports {
            w.u64(u64::from(*parent));
            w.str(name);
            w.u64(u64::from(*target));
        }
        w.u64(self.types.len() as u64);
        for record in &self.types {
            w.0.extend_from_slice(record);
        }
        // A reader finds the function of a definition with a binary search.
        self.functions.sort_unstable_by_key(|function| function.0);
        w.u64(self.functions.len() as u64);
        for &(def, method, output, visibility) in &self.functions {
            w.u64(u64::from(def));
            w.0.push(u8::from(method));
            w.u64(u64::from(output));
            w.u64(u64::from(visibility));
        }
        w.u64(self.fields.len() as u64);
        for &(holder, def, ty, visibility) in &self.fields {
            for value in [holder, def, ty, visibility] {
                w.u64(u64::from(value));
            }
        }
        w.u64(self.impls.len() as u64);
        for implementation in &self.impls {
            w.u64(implementation.of.map_or(0, |of| u64::from(of) + 1));
            w.u64(u64::from(implementation.this));
            w.u64(implementation.types.len() as u64);
            for (name, ty) in &implementation.types {
                w.str(name);
                w.u64(u64::from(*ty));
            }
            w.seq(&implementation.bounds);
            w.seq(&implementation.items);
        }
        w.0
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
        if let hir::ImplItemImplKind::Trait { trait_item_def_id: Ok(id), .. } = item.impl_kind {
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
                    (String::new(), self.typed(vec![0]))
                } else {
                    let scope = Scope::Body(pat.hir_id.owner.to_def_id());
                    (printed(self.tcx, ty), self.ty(ty, scope, 0))
                };
                self.bindings.push((place, printed, typed));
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
                    let written = fields.iter().filter(|field| field.ident.span.desugaring_kind().is_none());
                    let named = written.map(|field| (field.hir_id, field.ident));
                    self.fields(typeck.qpath_res(qpath, expr.hir_id), typeck.expr_ty_opt(expr), named, owner);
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
                    let defs = [adt.is_enum().then_some(variant.def_id), Some(variant.fields[*field].did)];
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

/// The state encoding of Subrosa.
struct Writer(Vec<u8>);

impl Writer {
    fn u64(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.0.push(value.to_le_bytes()[0] | 0x80);
            value >>= 7;
        }
        self.0.push(value.to_le_bytes()[0]);
    }

    fn str(&mut self, text: &str) {
        self.u64(text.len() as u64);
        self.0.extend_from_slice(text.as_bytes());
    }

    /// A count, then each value.
    fn seq(&mut self, values: &[u32]) {
        self.u64(values.len() as u64);
        for &value in values {
            self.u64(u64::from(value));
        }
    }

    fn place(&mut self, place: Option<Place>) {
        match place {
            None => self.0.push(0),
            Some((file, start, length)) => {
                self.0.push(1);
                for value in [file, start, length] {
                    self.u64(u64::from(value));
                }
            }
        }
    }
}

struct Backend(Box<dyn CodegenBackend>);

impl CodegenBackend for Backend {
    fn name(&self) -> &'static str {
        self.0.name()
    }
    fn target_cpu(&self, sess: &Session) -> String {
        self.0.target_cpu(sess)
    }
    fn codegen_crate<'tcx>(&self, tcx: TyCtxt<'tcx>) -> Box<dyn Any> {
        self.0.codegen_crate(tcx)
    }
    #[cfg(version("1.102"))]
    fn join_codegen(
        &self,
        ongoing: Box<dyn Any>,
        sess: &Session,
        incr: Option<&mut IncrCompSession>,
        info: &CrateInfo,
    ) -> CompiledModules {
        self.0.join_codegen(ongoing, sess, incr, info)
    }
    #[cfg(not(version("1.102")))]
    fn join_codegen(
        &self,
        ongoing: Box<dyn Any>,
        sess: &Session,
        incr: Option<&IncrCompSession>,
        outputs: &OutputFilenames,
        info: &CrateInfo,
    ) -> (CompiledModules, WorkProductMap) {
        self.0.join_codegen(ongoing, sess, incr, outputs, info)
    }
    #[cfg(version("1.102"))]
    fn init(&mut self, sess: &EarlySession) -> (CodegenBackendInit, TargetConfig) {
        self.0.init(sess)
    }
    #[cfg(not(version("1.102")))]
    fn init(&mut self, sess: &EarlySession) -> CodegenBackendInit {
        self.0.init(sess)
    }
    #[cfg(not(version("1.102")))]
    fn target_config(&self, sess: &EarlySession) -> TargetConfig {
        self.0.target_config(sess)
    }
    #[cfg(not(version("1.102")))]
    fn print_pass_timings(&self) {
        self.0.print_pass_timings()
    }
    #[cfg(not(version("1.102")))]
    fn print_statistics(&self) {
        self.0.print_statistics()
    }
    #[cfg(not(version("1.102")))]
    fn print_statistics_json(&self) -> String {
        self.0.print_statistics_json()
    }
    fn print(&self, req: &PrintRequest, out: &mut String, sess: &Session) {
        self.0.print(req, out, sess)
    }
    fn supported_crate_types(&self, sess: &Session) -> Vec<CrateType> {
        self.0.supported_crate_types(sess)
    }
    fn print_passes(&self) {
        self.0.print_passes()
    }
    fn print_version(&self) {
        self.0.print_version()
    }
    fn has_zstd(&self) -> bool {
        self.0.has_zstd()
    }
    fn has_mnemonic(&self, sess: &Session, mnemonic: &str) -> bool {
        self.0.has_mnemonic(sess, mnemonic)
    }
    fn metadata_loader(&self) -> Box<MetadataLoaderDyn> {
        self.0.metadata_loader()
    }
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
    #[cfg(version("1.102"))]
    fn post_codegen_metrics(&self, sess: &Session, outputs: &OutputFilenames) {
        self.0.post_codegen_metrics(sess, outputs)
    }
    fn link(
        &self,
        sess: &Session,
        modules: CompiledModules,
        info: CrateInfo,
        metadata: EncodedMetadata,
        outputs: &OutputFilenames,
    ) {
        self.0.link(sess, modules, info, metadata, outputs)
    }
}

/// The entry that rustc calls when `-Zcodegen-backend` names this library.
#[unsafe(no_mangle)]
fn __rustc_codegen_backend() -> Box<dyn CodegenBackend> {
    Box::new(Backend(rustc_codegen_llvm::LlvmCodegenBackend::new()))
}
