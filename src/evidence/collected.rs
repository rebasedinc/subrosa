//! The items, references and bindings that the fact collector writes beside the outputs of a check. `collector.rs`
//! states the format of the file. The store checks its output tree before a reader gets it, and the decoder checks each
//! count, index and place.

use std::path::{Path, PathBuf};

#[cfg(feature = "editor")]
use crate::{diagnostic::Diagnostic, format::semver::Version};
use crate::{
    digest::{B3, Domain, Encoder},
    format::{json::Writer as Json, state::Decoder},
};

/// The source of the collector. The toolchain builds it once for each identity.
pub(crate) const SOURCE: &str = include_str!("collector.rs");

/// The extension of the file that the collector writes in the output directory of a compile.
pub(crate) const EXTENSION: &str = "facts";

/// The most bytes of one facts file that a reader takes.
const LIMIT: u64 = 256 << 20;

/// The kinds of a definition, as the collector names them.
const KINDS: [&str; 18] = [
    "module",
    "struct",
    "union",
    "enum",
    "variant",
    "trait",
    "type",
    "type-parameter",
    "const-parameter",
    "function",
    "method",
    "constant",
    "static",
    "macro",
    "attribute",
    "crate",
    "field",
    "other",
];

/// The names of the primitive types other than `str` that the collector writes.
const PRIMITIVES: [&str; 18] = [
    "bool", "char", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize", "f16",
    "f32", "f64", "f128",
];

/// Whether the collector compiles with a rustc of `release`: 1.100 or later.
#[cfg(feature = "editor")]
pub(crate) fn supports(release: &Version) -> bool {
    (release.major, release.minor) >= (1, 100)
}

/// The key of the collector of the toolchain `identity`: one build serves each compile of that toolchain.
pub(crate) fn key(identity: &B3) -> B3 {
    let mut e = Encoder::new(Domain::Toolchain);
    e.str("fact collector");
    e.digest(identity);
    e.str(SOURCE);
    e.finish()
}

/// The path of the collector of `key` below the toolchain area of the store, with `/`. The store keeps it as it keeps
/// the other drivers of a toolchain.
pub(crate) fn file(key: &B3) -> String {
    let (prefix, suffix) = (std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    format!("drivers/{}/{prefix}sr_facts{suffix}", key.hex().digits(32))
}

/// The record of a collector that did not build, beside the path of its library. It holds the start of the errors of
/// rustc, and no later check builds that collector again.
pub(crate) const FAILED: &str = "failed";

/// SR8302 with the first error of rustc, when the collector at `library` did not build. Reads its record.
#[cfg(feature = "editor")]
pub(crate) fn unbuilt(library: &Path) -> Option<Diagnostic> {
    let record = library.with_file_name(FAILED);
    let text = std::fs::read(&record).ok()?;
    let text = String::from_utf8_lossy(&text);
    let first = (text.lines().find(|line| line.starts_with("error"))).or_else(|| text.lines().next());
    let message = format!(
        "the fact collector did not build for this toolchain: {}",
        first.unwrap_or_default()
    );
    let help = format!("read `{0}`. Remove `{0}` to build it again", record.display());
    Some(Diagnostic::error("SR8302", message).help(help))
}

/// Whether the places are in the order of their file and their start.
fn ordered(mut places: impl Iterator<Item = Place>) -> bool {
    let mut last = None;
    places.all(|place| {
        let key = (place.file, place.start);
        last.replace(key).is_none_or(|last| last <= key)
    })
}

/// A source file of the facts and its lines.
#[derive(Debug)]
pub struct File {
    /// The name that the JSON diagnostics of the compile give.
    pub name: String,
    /// The first byte of each line.
    lines: Vec<u32>,
    /// The end of each character that has fewer UTF-16 units than bytes, and the units that it and each character
    /// before it save.
    narrow: Vec<(u32, u32)>,
}

impl File {
    /// The lines of `text`, as the collector gives them for a file with no name. `None` for more than `u32` bytes.
    #[cfg(feature = "editor")]
    pub(crate) fn of(text: &str) -> Option<Self> {
        let mut lines = vec![if text.starts_with('\u{feff}') { 3 } else { 0 }];
        let (mut narrow, mut saved) = (Vec::new(), 0);
        for (at, char) in text.char_indices() {
            let (at, bytes) = (u32::try_from(at).ok()?, u32::try_from(char.len_utf8()).ok()?);
            if char == '\n' {
                lines.push(at + 1);
            } else if bytes > 1 {
                saved += bytes - if bytes == 4 { 2 } else { 1 };
                narrow.push((at + bytes, saved));
            }
        }
        Some(Self {
            name: String::new(),
            lines,
            narrow,
        })
    }

    /// The line of byte `at`, and its column in bytes and in UTF-16 units, each from 0.
    #[must_use]
    pub fn point(&self, at: u32) -> (usize, usize, usize) {
        let line = self.lines.partition_point(|&start| start <= at).saturating_sub(1);
        let start = self.lines.get(line).map_or(0, |&start| start.min(at));
        let saved = |at: u32| {
            let count = self.narrow.partition_point(|&(end, _)| end <= at);
            count.checked_sub(1).map_or(0, |last| self.narrow[last].1)
        };
        let column = (at - start) as usize;
        (line, column, column.saturating_sub((saved(at) - saved(start)) as usize))
    }
}

/// A range of bytes of a file on disk, which names the file by its index in [`Collected::files`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    /// The index of the file.
    pub file: u32,
    /// The first byte.
    pub start: u32,
    /// The byte after the last.
    pub end: u32,
}

/// A definition that the crate defines or that a reference names.
#[derive(Debug)]
pub struct Definition {
    /// The `DefPathHash` of rustc, which names the definition in each crate that reads it.
    pub id: [u8; 16],
    /// Whether the crate of the facts defines it.
    pub local: bool,
    /// One of the kind names of the collector.
    pub kind: &'static str,
    /// Its name, or empty.
    pub name: String,
    /// Its path, with the name of its crate first.
    pub path: String,
    /// The place of its name.
    pub name_place: Option<Place>,
    /// The place of its head, such as a signature, in the file of its name.
    pub head: Option<Place>,
}

/// What a reference names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A definition, by its index.
    Definition(u32),
    /// A local binding, by its index.
    Binding(u32),
}

/// A name in the source that resolves to a definition or a binding.
#[derive(Debug)]
pub struct Reference {
    /// The place of the name.
    pub place: Place,
    /// What it names.
    pub target: Target,
    /// The definition whose code holds the name, by its index.
    pub owner: u32,
    /// Whether the name is the callee of a call.
    pub call: bool,
}

/// A name that a module, an enum, a trait or a type holds. A module of the crate of the facts gives each name that it
/// binds. Another holder gives each public name that another crate can use.
#[derive(Debug)]
pub struct Export {
    /// The module, enum, trait or type that holds the name, by its index.
    pub parent: u32,
    /// The name.
    pub name: String,
    /// The definition that the name names, by its index.
    pub target: u32,
}

/// A local binding and its type.
#[derive(Debug)]
pub struct Binding {
    /// The place of its name.
    pub place: Place,
    /// Its type, as rustc prints it.
    pub ty: String,
    /// Its type, by its index.
    pub typed: u32,
}

/// A type. A part that is a type names it by its index, and a definition by its index.
#[derive(Debug, PartialEq, Eq)]
pub enum Type {
    /// A closure, an error, or another type that the facts do not describe.
    Unknown,
    /// A generic parameter of the item of a signature, by its index in the generics of that item.
    Param(u32),
    /// A struct, an enum or a union, and each generic argument. A lifetime or a constant is unknown.
    Adt(u32, Vec<u32>),
    /// A reference, mutable when `true`.
    Ref(bool, u32),
    /// A raw pointer, mutable when `true`.
    Ptr(bool, u32),
    /// A slice of the element type.
    Slice(u32),
    /// An array of the element type.
    Array(u32),
    /// `str`.
    Str,
    /// Another primitive type, by its name. `!` is the never type.
    Primitive(&'static str),
    /// A tuple of the types.
    Tuple(Vec<u32>),
    /// An associated type of a trait: the type, the trait and the name.
    Projection(u32, u32, String),
    /// A type known by its bounds: each trait with its supertraits, and each associated type of a bound with its trait,
    /// name and type.
    Bounds(Vec<u32>, Vec<(u32, String, u32)>),
}

/// The signature of a function.
#[derive(Debug)]
pub struct Function {
    /// The definition of the function.
    pub def: u32,
    /// Whether it takes `self`, so that a method call names it.
    pub method: bool,
    /// The type that it returns.
    pub output: u32,
    /// `0` when public, else the definition of the module that can see it, plus one.
    pub visibility: u32,
}

/// A field of a struct or a union.
#[derive(Debug)]
pub struct Field {
    /// The struct or union.
    pub holder: u32,
    /// The field.
    pub def: u32,
    /// Its type, with the generic parameters of its holder.
    pub ty: u32,
    /// `0` when public, else the definition of the module that can see it, plus one.
    pub visibility: u32,
}

/// An impl. Its types name its generic parameters by index.
#[derive(Debug)]
pub struct Impl {
    /// The trait of a trait impl.
    pub of: Option<u32>,
    /// The self type.
    pub this: u32,
    /// The name and the type of each associated type.
    pub types: Vec<(String, u32)>,
    /// The traits that bound the self type, when it is a generic parameter.
    pub bounds: Vec<u32>,
    /// The functions and constants of an inherent impl.
    pub items: Vec<u32>,
}

/// The facts of one compile.
#[derive(Debug)]
pub struct Collected {
    /// Each source file.
    pub files: Vec<File>,
    /// The definitions.
    pub definitions: Vec<Definition>,
    /// The references.
    pub references: Vec<Reference>,
    /// The bindings.
    pub bindings: Vec<Binding>,
    /// The names that each module, enum, trait and type holds.
    pub exports: Vec<Export>,
    /// The types.
    pub types: Vec<Type>,
    /// The signatures, in the order of their definitions.
    pub functions: Vec<Function>,
    /// The fields of structs and unions.
    pub fields: Vec<Field>,
    /// The impls.
    pub impls: Vec<Impl>,
}

impl Collected {
    /// The facts file that the collector wrote in the output directory `dir`.
    pub(crate) fn find(dir: &Path) -> Option<PathBuf> {
        (std::fs::read_dir(dir).ok()?.flatten())
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|extension| extension == EXTENSION))
    }

    /// The facts in the file `path`. `None` for a file that is too large or unreadable, or bytes that the collector
    /// does not write.
    pub(crate) fn file(path: &Path) -> Option<Self> {
        if std::fs::metadata(path).ok()?.len() > LIMIT {
            return None;
        }
        Self::decode(&std::fs::read(path).ok()?)
    }

    /// Decodes the bytes of a facts file and checks each index and place.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut d = Decoder::new(bytes);
        if d.take(8)? != b"sr-facts" || d.u32()? != 4 {
            return None;
        }
        // Each start of a line or a character, from its difference to the start before it.
        let starts = |d: &mut Decoder<'_>, wide: bool| {
            let mut last = 0_u32;
            d.seq(|d| {
                last = last.checked_add(d.u32()?)?;
                Some((last, if wide { d.take(1)?[0] } else { 0 }))
            })
        };
        let files = d.seq(|d| {
            let name = d.str()?.to_owned();
            let lines: Vec<u32> = starts(d, false)?.into_iter().map(|(start, _)| start).collect();
            let mut saved = 0;
            let mut narrow = Vec::new();
            for (start, bytes) in starts(d, true)? {
                let units = match bytes {
                    2 | 3 => 1,
                    4 => 2,
                    _ => return None,
                };
                if narrow.last().is_some_and(|&(end, _)| start < end) {
                    return None;
                }
                saved += u32::from(bytes) - units;
                narrow.push((start.checked_add(u32::from(bytes))?, saved));
            }
            (lines.is_sorted_by(|a, b| a < b)).then_some(File { name, lines, narrow })
        })?;
        let count = u32::try_from(files.len()).ok()?;
        let place = |d: &mut Decoder<'_>| {
            let (file, start, length) = (d.u32()?, d.u32()?, d.u32()?);
            (file < count).then_some(Place {
                file,
                start,
                end: start.checked_add(length)?,
            })
        };
        let definitions = d.seq(|d| {
            Some(Definition {
                id: d.take(16)?.try_into().ok()?,
                local: d.bool()?,
                kind: d.word(&KINDS)?,
                name: d.str()?.to_owned(),
                path: d.str()?.to_owned(),
                name_place: d.option(place)?,
                head: d.option(place)?,
            })
        })?;
        let defined = u32::try_from(definitions.len()).ok()?;
        let references = d.seq(|d| {
            let place = d.option(place)??;
            let target = d.u32()?;
            let owner = d.u32()?;
            let call = d.bool()?;
            let target = match target.checked_sub(defined) {
                None => Target::Definition(target),
                Some(binding) => Target::Binding(binding),
            };
            (owner < defined).then_some(Reference {
                place,
                target,
                owner,
                call,
            })
        })?;
        let bindings = d.seq(|d| {
            Some(Binding {
                place: d.option(place)??,
                ty: d.str()?.to_owned(),
                typed: d.u32()?,
            })
        })?;
        let bound = u32::try_from(bindings.len()).ok()?;
        let exports = d.seq(|d| {
            let (parent, name, target) = (d.u32()?, d.str()?.to_owned(), d.u32()?);
            (parent < defined && target < defined).then_some(Export { parent, name, target })
        })?;
        let def = |d: &mut Decoder<'_>| d.u32().filter(|&def| def < defined);
        let visibility = |d: &mut Decoder<'_>| d.u32().filter(|&visibility| visibility <= defined);
        // A type names only types before it, so no type holds itself.
        let mut count = 0_u32;
        let types = d.seq(|d| {
            let earlier = |d: &mut Decoder<'_>| d.u32().filter(|&ty| ty < count);
            let earliest = |d: &mut Decoder<'_>| d.seq(earlier);
            let ty = match d.u32()? {
                0 => Type::Unknown,
                1 => Type::Param(d.u32()?),
                2 => Type::Adt(def(d)?, earliest(d)?),
                tag @ (3 | 4) => {
                    let (mutable, inner) = (d.bool()?, earlier(d)?);
                    if tag == 3 {
                        Type::Ref(mutable, inner)
                    } else {
                        Type::Ptr(mutable, inner)
                    }
                }
                5 => Type::Slice(earlier(d)?),
                6 => Type::Array(earlier(d)?),
                7 => Type::Str,
                8 => match d.str()? {
                    "!" => Type::Primitive("!"),
                    name => Type::Primitive(PRIMITIVES.into_iter().find(|primitive| *primitive == name)?),
                },
                9 => Type::Tuple(earliest(d)?),
                10 => Type::Projection(earlier(d)?, def(d)?, d.str()?.to_owned()),
                11 => Type::Bounds(
                    d.seq(def)?,
                    d.seq(|d| Some((def(d)?, d.str()?.to_owned(), earlier(d)?)))?,
                ),
                _ => return None,
            };
            count += 1;
            Some(ty)
        })?;
        let typed = |d: &mut Decoder<'_>| d.u32().filter(|&ty| ty < count);
        let functions = d.seq(|d| {
            Some(Function {
                def: def(d)?,
                method: d.bool()?,
                output: typed(d)?,
                visibility: visibility(d)?,
            })
        })?;
        let fields = d.seq(|d| {
            Some(Field {
                holder: def(d)?,
                def: def(d)?,
                ty: typed(d)?,
                visibility: visibility(d)?,
            })
        })?;
        let impls = d.seq(|d| {
            let of = match d.u32()? {
                0 => None,
                of => Some(Some(of - 1).filter(|&of| of < defined)?),
            };
            Some(Impl {
                of,
                this: typed(d)?,
                types: d.seq(|d| Some((d.str()?.to_owned(), typed(d)?)))?,
                bounds: d.seq(def)?,
                items: d.seq(def)?,
            })
        })?;
        let valid = (references.iter()).all(|reference| match reference.target {
            Target::Definition(_) => true,
            Target::Binding(binding) => binding < bound,
        }) && ordered(references.iter().map(|reference| reference.place))
            && ordered(bindings.iter().map(|binding| binding.place))
            && bindings.iter().all(|binding| binding.typed < count)
            && functions.is_sorted_by(|a, b| a.def < b.def);
        (valid && d.rest().is_empty()).then_some(Self {
            files,
            definitions,
            references,
            bindings,
            exports,
            types,
            functions,
            fields,
            impls,
        })
    }

    /// The bytes that the decoded facts hold, which their reader charges to its budget.
    #[cfg(feature = "editor")]
    pub(crate) fn bytes(&self) -> usize {
        let names = (self.definitions.iter()).flat_map(|definition| [&definition.name, &definition.path]);
        let types =
            (self.bindings.iter().map(|binding| &binding.ty)).chain(self.exports.iter().map(|export| &export.name));
        let lines = (self.files.iter())
            .map(|file| file.lines.capacity() * size_of::<u32>() + file.narrow.capacity() * size_of::<(u32, u32)>());
        let files = self.files.iter().map(|file| &file.name);
        let text: usize = files.chain(names).chain(types).map(String::capacity).sum();
        let types = (self.types.iter())
            .map(|ty| match ty {
                Type::Adt(_, parts) | Type::Tuple(parts) => parts.capacity() * size_of::<u32>(),
                Type::Projection(_, _, name) => name.capacity(),
                Type::Bounds(traits, projections) => {
                    traits.capacity() * size_of::<u32>()
                        + projections.capacity() * size_of::<(u32, String, u32)>()
                        + projections.iter().map(|(_, name, _)| name.capacity()).sum::<usize>()
                }
                _ => 0,
            })
            .sum::<usize>();
        let impls = (self.impls.iter())
            .map(|implementation| {
                implementation.types.capacity() * size_of::<(String, u32)>()
                    + (implementation.types.iter())
                        .map(|(name, _)| name.capacity())
                        .sum::<usize>()
                    + (implementation.bounds.capacity() + implementation.items.capacity()) * size_of::<u32>()
            })
            .sum::<usize>();
        text + lines.sum::<usize>()
            + types
            + impls
            + self.files.capacity() * size_of::<File>()
            + self.definitions.capacity() * size_of::<Definition>()
            + self.references.capacity() * size_of::<Reference>()
            + self.bindings.capacity() * size_of::<Binding>()
            + self.exports.capacity() * size_of::<Export>()
            + self.types.capacity() * size_of::<Type>()
            + self.functions.capacity() * size_of::<Function>()
            + self.fields.capacity() * size_of::<Field>()
            + self.impls.capacity() * size_of::<Impl>()
    }

    /// The name that holds byte `at` of the file `file`, and what it names: the target of a reference, else the binding
    /// or the local definition of that name. A name also holds the byte after it, where a cursor stops after a word.
    /// A field shorthand names its value or its binding there, and not its field. The name of an item of the impl of a
    /// trait names the item of the trait, or with `own` the item itself.
    #[cfg(feature = "editor")]
    pub(crate) fn at(&self, file: u32, at: u32, own: bool) -> Option<(Place, Target)> {
        let holds = |place: &Place| place.file == file && place.start <= at && at <= place.end;
        let last = |count: usize| count.checked_sub(1);
        let before = |place: &Place| (place.file, place.start) <= (file, at);
        let end = self.references.partition_point(|reference| before(&reference.place));
        let place = last(end).map(|index| self.references[index].place).filter(holds);
        let referenced = |field: bool| {
            (self.references[..end].iter().rev())
                .take_while(|reference| Some(reference.place) == place)
                .find(|reference| self.field(reference.target) == field)
                .map(|reference| {
                    let named = self.definitions[reference.owner as usize].name_place == Some(reference.place);
                    let target = match own && named {
                        true => Target::Definition(reference.owner),
                        false => reference.target,
                    };
                    (reference.place, target)
                })
        };
        let bound = || {
            let index = last(self.bindings.partition_point(|binding| before(&binding.place)))?;
            let place = self.bindings[index].place;
            holds(&place).then_some((place, Target::Binding(u32::try_from(index).ok()?)))
        };
        let defined = || {
            let index = (self.definitions.iter())
                .position(|definition| definition.local && definition.name_place.as_ref().is_some_and(holds))?;
            Some((
                self.definitions[index].name_place?,
                Target::Definition(u32::try_from(index).ok()?),
            ))
        };
        (referenced(false).or_else(bound))
            .or_else(|| referenced(true))
            .or_else(defined)
    }

    /// Whether `target` is a field of a struct, a union or a variant.
    #[cfg(feature = "editor")]
    pub(crate) fn field(&self, target: Target) -> bool {
        matches!(target, Target::Definition(index) if self.definitions[index as usize].kind == "field")
    }

    /// Whether `place` is a field shorthand: the name of a field of a struct expression or pattern, which is also the
    /// name of its value or of its binding.
    #[cfg(feature = "editor")]
    pub(crate) fn shorthand(&self, place: Place) -> bool {
        let named = self.named(place);
        named.iter().any(|&target| self.field(target)) && named.iter().any(|&target| !self.field(target))
    }

    /// Whether one token of a macro call gives each name at the field shorthand `place`: the field, a binding, and each
    /// use of that binding. `{ $field }` with `$field` in the body of the macro does so. A new token then renames all.
    #[cfg(feature = "editor")]
    pub(crate) fn doubled(&self, place: Place) -> bool {
        let declares =
            |target: &Target| matches!(target, Target::Binding(index) if self.bindings[*index as usize].place == place);
        self.named(place).into_iter().find(declares).is_some_and(|bound| {
            let mut uses = (self.references.iter())
                .filter(|reference| reference.target == bound)
                .peekable();
            uses.peek().is_some() && uses.all(|reference| reference.place == place)
        })
    }

    /// The references that start at or after `place`, in the order of their places.
    #[cfg(feature = "editor")]
    fn from(&self, place: Place) -> &[Reference] {
        let start = |held: &Place| (held.file, held.start);
        let from = (self.references).partition_point(|reference| start(&reference.place) < start(&place));
        &self.references[from..]
    }

    /// What the name with the bytes `place` names: the target of each reference and the binding there, else the local
    /// definition of that name. A name that the compiler did not resolve, or did not compile, names nothing.
    #[cfg(feature = "editor")]
    pub(crate) fn named(&self, place: Place) -> Vec<Target> {
        let referenced = (self.from(place).iter()).take_while(|reference| reference.place == place);
        let mut named: Vec<Target> = referenced.map(|reference| reference.target).collect();
        let bound = (self.bindings).binary_search_by_key(&(place.file, place.start), |binding| {
            (binding.place.file, binding.place.start)
        });
        named.extend((bound.ok()).and_then(|index| Some(Target::Binding(u32::try_from(index).ok()?))));
        if named.is_empty() {
            let defined = (self.definitions.iter())
                .position(|definition| definition.local && definition.name_place == Some(place));
            named.extend(defined.and_then(|index| Some(Target::Definition(u32::try_from(index).ok()?))));
        }
        named
    }

    /// Whether a name is inside the bytes `place`, as an inline argument is inside its format string.
    #[cfg(feature = "editor")]
    pub(crate) fn inside(&self, place: Place) -> bool {
        let inside = |held: &Place| held.file == place.file && place.start <= held.start && held.end <= place.end;
        let start = |held: &Place| (held.file, held.start);
        let bound = (self.bindings).partition_point(|binding| start(&binding.place) < start(&place));
        (self.from(place).first()).is_some_and(|reference| inside(&reference.place))
            || (self.bindings.get(bound)).is_some_and(|binding| inside(&binding.place))
            || (self.definitions.iter())
                .any(|definition| definition.local && definition.name_place.as_ref().is_some_and(inside))
    }

    /// The local definitions and bindings, as the JSON array `items` of `sr query evidence`.
    pub(crate) fn items(&self, w: &mut Json) {
        w.array_start();
        for definition in self.definitions.iter().filter(|definition| definition.local) {
            w.object_start();
            self.definition(w, definition);
            w.object_end();
        }
        for binding in &self.bindings {
            w.object_start();
            w.key("kind");
            w.string("binding");
            self.place(w, "place", Some(binding.place));
            w.key("type");
            w.string(&binding.ty);
            w.object_end();
        }
        w.array_end();
    }

    /// The references, as the JSON array `references` of `sr query evidence`.
    pub(crate) fn references(&self, w: &mut Json) {
        w.array_start();
        for reference in &self.references {
            w.object_start();
            self.place(w, "place", Some(reference.place));
            w.key("call");
            w.bool(reference.call);
            w.key("owner");
            w.string(&self.definitions[reference.owner as usize].path);
            w.key("target");
            w.object_start();
            match reference.target {
                Target::Definition(index) => self.definition(w, &self.definitions[index as usize]),
                Target::Binding(index) => {
                    w.key("kind");
                    w.string("binding");
                    self.place(w, "place", Some(self.bindings[index as usize].place));
                }
            }
            w.object_end();
            w.object_end();
        }
        w.array_end();
    }

    fn definition(&self, w: &mut Json, definition: &Definition) {
        w.key("id");
        w.string(
            &definition
                .id
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
        );
        for (key, value) in [
            ("kind", definition.kind),
            ("name", &definition.name),
            ("path", &definition.path),
        ] {
            w.key(key);
            w.string(value);
        }
        self.place(w, "place", definition.name_place);
        self.place(w, "head", definition.head);
    }

    fn place(&self, w: &mut Json, key: &str, place: Option<Place>) {
        w.key(key);
        let Some(place) = place else { return w.null() };
        w.object_start();
        w.key("file");
        w.string(&self.files[place.file as usize].name);
        w.key("start");
        w.u64(u64::from(place.start));
        w.key("end");
        w.u64(u64::from(place.end));
        w.object_end();
    }
}
