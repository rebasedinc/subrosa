//! The items, references and bindings that the fact collector writes beside the outputs of a check. `collector.rs`
//! states the format of the file. Each process maps the file and decodes a row when it reads it, so the processes share
//! one copy. `Collected::open` checks each count, index, place and order one time, and no later read of a row fails.

use std::{
    borrow::Cow,
    fmt, io,
    marker::PhantomData,
    path::{Path, PathBuf},
};

#[cfg(feature = "editor")]
use crate::{diagnostic::Diagnostic, format::semver::Version};
use crate::{
    digest::{B3, Domain, Encoder},
    format::json::Writer as Json,
    sys::map::Image,
};

/// The source of the collector. The toolchain builds it once for each identity.
pub(crate) const SOURCE: &str = include_str!("collector.rs");

/// The extension of the file that the collector writes in the output directory of a compile.
pub(crate) const EXTENSION: &str = "facts";

/// The most bytes of one facts file that a reader takes.
const LIMIT: u64 = 256 << 20;

/// The kinds of a definition, by their number.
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

/// The primitive types other than `str`, by their number.
const PRIMITIVES: [&str; 19] = [
    "bool", "char", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize", "f16",
    "f32", "f64", "f128", "!",
];

/// A number of the file, little-endian.
type Word = [u8; 4];

fn number(word: Word) -> u32 {
    u32::from_le_bytes(word)
}

/// A table of the file.
#[derive(Clone, Copy)]
struct Table {
    /// Its place in the order of the file.
    index: usize,
    /// The name of a row, for its damage.
    row: &'static str,
    /// The words of a row.
    words: usize,
}

const fn table(index: usize, row: &'static str, words: usize) -> Table {
    Table { index, row, words }
}

const FILES: Table = table(0, "file", 6);
const LINES: Table = table(1, "line", 1);
const CHARACTERS: Table = table(2, "character", 2);
const DEFINITIONS: Table = table(3, "definition", 16);
const REFERENCES: Table = table(4, "reference", 6);
const BINDINGS: Table = table(5, "binding", 6);
const EXPORTS: Table = table(6, "export", 4);
const TYPES: Table = table(7, "type", 5);
const FUNCTIONS: Table = table(8, "function", 4);
const FIELDS: Table = table(9, "field", 4);
const IMPLS: Table = table(10, "impl", 8);
const LISTS: Table = table(11, "list", 1);

/// The tables in the order of the file. The text comes after them.
const TABLES: [Table; 12] = [
    FILES,
    LINES,
    CHARACTERS,
    DEFINITIONS,
    REFERENCES,
    BINDINGS,
    EXPORTS,
    TYPES,
    FUNCTIONS,
    FIELDS,
    IMPLS,
    LISTS,
];

/// The bytes before the tables: the magic, the version, the count of rows of each table and the bytes of the text.
const HEAD: usize = 8 + 4 + (TABLES.len() + 1) * 4;

/// The file of a place that a definition lacks.
const NOWHERE: Word = [0xff; 4];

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

/// Why a facts file gives no facts.
#[derive(Debug)]
pub enum Damage {
    /// The system did not read the file.
    Unread(io::Error),
    /// The file does not hold the bytes that its writer sealed.
    Changed,
    /// The file has another magic or version.
    Format,
    /// The file does not have the length that its counts give.
    Length,
    /// The text is not UTF-8.
    Text,
    /// A row, by the name of its table and its index, names something that the file lacks, or breaks an order.
    Row(&'static str, usize),
}

impl fmt::Display for Damage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unread(error) => write!(f, "cannot read the facts file: {error}"),
            Self::Changed => f.write_str("the facts file changed after its check wrote it"),
            Self::Format => f.write_str("the facts file has another format"),
            Self::Length => f.write_str("the facts file does not have the length that it states"),
            Self::Text => f.write_str("the text of the facts file is not UTF-8"),
            Self::Row(table, row) => write!(f, "{table} {row} of the facts file is not valid"),
        }
    }
}

/// A row of a table or of a list, which a reader decodes from its words.
pub trait Row<'a> {
    /// The words of one row.
    const WORDS: usize;
    /// The row with the words `row` of `facts`.
    fn read(facts: &'a Collected, row: &'a [[u8; 4]]) -> Self;
}

/// The rows of a table or of a list, in the order of the file. Each step decodes one row.
#[derive(Clone, Debug)]
pub struct Rows<'a, T> {
    facts: &'a Collected,
    words: &'a [Word],
    row: PhantomData<T>,
}

impl<'a, T: Row<'a>> Rows<'a, T> {
    /// The row `index`.
    #[must_use]
    pub fn get(&self, index: u32) -> Option<T> {
        self.after(index).next()
    }

    /// The row `index` that another row names. The check of the file found it.
    #[must_use]
    pub fn at(&self, index: u32) -> T {
        self.get(index)
            .expect("a checked facts file holds each row that a row names")
    }

    /// The rows from row `first` on.
    #[must_use]
    pub fn after(&self, first: u32) -> Self {
        let words = self.words.get(first as usize * T::WORDS..).unwrap_or_default();
        self.facts.rows(words)
    }

    /// The count of the first rows for which `before` holds, when it holds for no row after them.
    #[cfg(feature = "editor")]
    pub(crate) fn partition_point(&self, before: impl Fn(T) -> bool) -> u32 {
        // The file states each count as a number of this size.
        let (mut low, mut high) = (0, u32::try_from(self.len()).unwrap_or(u32::MAX));
        while low < high {
            let middle = low.midpoint(high);
            if before(self.at(middle)) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }
}

impl<'a, T: Row<'a>> Iterator for Rows<'a, T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        let (row, words) = self.words.split_at_checked(T::WORDS)?;
        self.words = words;
        Some(T::read(self.facts, row))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rows = self.words.len() / T::WORDS;
        (rows, Some(rows))
    }
}

impl<'a, T: Row<'a>> ExactSizeIterator for Rows<'a, T> {}

impl<'a> Row<'a> for u32 {
    const WORDS: usize = 1;
    fn read(_: &'a Collected, row: &'a [Word]) -> Self {
        number(row[0])
    }
}

/// A source file of the facts and its lines.
#[derive(Clone, Debug)]
pub struct File<'a> {
    /// The name that the JSON diagnostics of the compile give.
    pub name: &'a str,
    /// The first byte of each line.
    lines: Cow<'a, [Word]>,
    /// The end of each character that has fewer UTF-16 units than bytes, and the units that it and each character
    /// before it save.
    narrow: Cow<'a, [[Word; 2]]>,
}

impl<'a> Row<'a> for File<'a> {
    const WORDS: usize = FILES.words;
    fn read(facts: &'a Collected, row: &'a [Word]) -> Self {
        Self {
            name: facts.held(row),
            lines: facts.part(LINES, &row[2..]).unwrap_or_default().into(),
            narrow: (facts.part(CHARACTERS, &row[4..]).unwrap_or_default().as_chunks().0).into(),
        }
    }
}

impl File<'_> {
    /// The lines of `text`, as the collector gives them for a file with no name. `None` for more than `u32` bytes.
    #[cfg(feature = "editor")]
    pub(crate) fn of(text: &str) -> Option<Self> {
        let mut lines = vec![if text.starts_with('\u{feff}') { 3_u32 } else { 0 }.to_le_bytes()];
        let (mut narrow, mut saved) = (Vec::new(), 0);
        for (at, char) in text.char_indices() {
            let (at, bytes) = (u32::try_from(at).ok()?, u32::try_from(char.len_utf8()).ok()?);
            if char == '\n' {
                lines.push((at + 1).to_le_bytes());
            } else if bytes > 1 {
                saved += bytes - if bytes == 4 { 2 } else { 1 };
                narrow.push([at + bytes, saved].map(u32::to_le_bytes));
            }
        }
        Some(Self {
            name: "",
            lines: lines.into(),
            narrow: narrow.into(),
        })
    }

    /// The line of byte `at`, and its column in bytes and in UTF-16 units, each from 0.
    #[must_use]
    pub fn point(&self, at: u32) -> (usize, usize, usize) {
        let line = (self.lines.partition_point(|&start| number(start) <= at)).saturating_sub(1);
        let start = self.lines.get(line).map_or(0, |&start| number(start).min(at));
        let saved = |at: u32| {
            let count = self.narrow.partition_point(|&[end, _]| number(end) <= at);
            count.checked_sub(1).map_or(0, |last| number(self.narrow[last][1]))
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

impl Place {
    fn of(row: &[Word]) -> Self {
        Self {
            file: number(row[0]),
            start: number(row[1]),
            end: number(row[2]),
        }
    }

    /// The place at the start of `row`, which can hold none.
    fn held(row: &[Word]) -> Option<Self> {
        (row[0] != NOWHERE).then(|| Self::of(row))
    }

    /// The order of the references and of the bindings.
    #[cfg(feature = "editor")]
    fn order(self) -> (u32, u32) {
        (self.file, self.start)
    }
}

/// A definition that the crate defines or that a reference names.
#[derive(Clone, Copy, Debug)]
pub struct Definition<'a> {
    /// The `DefPathHash` of rustc, which names the definition in each crate that reads it.
    pub id: [u8; 16],
    /// Whether the crate of the facts defines it.
    pub local: bool,
    /// One of the kind names.
    pub kind: &'static str,
    /// Its name, or empty.
    pub name: &'a str,
    /// Its path, with the name of its crate first.
    pub path: &'a str,
    /// The place of its name.
    pub name_place: Option<Place>,
    /// The place of its head, such as a signature, in the file of its name.
    pub head: Option<Place>,
}

impl<'a> Row<'a> for Definition<'a> {
    const WORDS: usize = DEFINITIONS.words;
    fn read(facts: &'a Collected, row: &'a [Word]) -> Self {
        let id = row.as_flattened().first_chunk();
        Self {
            id: *id.expect("a row holds its hash"),
            kind: KINDS[number(row[4]) as usize],
            local: number(row[5]) != 0,
            name: facts.held(&row[6..]),
            path: facts.held(&row[8..]),
            name_place: Place::held(&row[10..]),
            head: Place::held(&row[13..]),
        }
    }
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
#[derive(Clone, Copy, Debug)]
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

impl<'a> Row<'a> for Reference {
    const WORDS: usize = REFERENCES.words;
    fn read(facts: &'a Collected, row: &'a [Word]) -> Self {
        let target = number(row[3]);
        Self {
            place: Place::of(row),
            target: match target.checked_sub(facts.defined) {
                None => Target::Definition(target),
                Some(binding) => Target::Binding(binding),
            },
            owner: number(row[4]),
            call: number(row[5]) != 0,
        }
    }
}

/// A name that a module, an enum, a trait or a type holds. A module of the crate of the facts gives each name that it
/// binds. Another holder gives each public name that another crate can use.
#[derive(Clone, Copy, Debug)]
pub struct Export<'a> {
    /// The module, enum, trait or type that holds the name, by its index.
    pub parent: u32,
    /// The name.
    pub name: &'a str,
    /// The definition that the name names, by its index.
    pub target: u32,
}

impl<'a> Row<'a> for Export<'a> {
    const WORDS: usize = EXPORTS.words;
    fn read(facts: &'a Collected, row: &'a [Word]) -> Self {
        Self {
            parent: number(row[0]),
            name: facts.held(&row[1..]),
            target: number(row[3]),
        }
    }
}

/// A local binding and its type.
#[derive(Clone, Copy, Debug)]
pub struct Binding<'a> {
    /// The place of its name.
    pub place: Place,
    /// Its type, as rustc prints it.
    pub ty: &'a str,
    /// Its type, by its index.
    pub typed: u32,
}

impl<'a> Row<'a> for Binding<'a> {
    const WORDS: usize = BINDINGS.words;
    fn read(facts: &'a Collected, row: &'a [Word]) -> Self {
        Self {
            place: Place::of(row),
            ty: facts.held(&row[3..]),
            typed: number(row[5]),
        }
    }
}

/// An associated type of a trait, with the type that a bound or an impl gives it.
#[derive(Clone, Copy, Debug)]
pub struct Associated<'a> {
    /// The trait, by its index.
    pub of: u32,
    /// The name.
    pub name: &'a str,
    /// The type, by its index.
    pub ty: u32,
}

impl<'a> Row<'a> for Associated<'a> {
    const WORDS: usize = 4;
    fn read(facts: &'a Collected, row: &'a [Word]) -> Self {
        Self {
            of: number(row[0]),
            name: facts.held(&row[1..]),
            ty: number(row[3]),
        }
    }
}

/// A type. A part that is a type names it by its index, and a definition by its index.
#[derive(Clone, Debug)]
pub enum Type<'a> {
    /// A closure, an error, or another type that the facts do not describe.
    Unknown,
    /// A generic parameter of the item of a signature, by its index in the generics of that item.
    Param(u32),
    /// A struct, an enum or a union, and each generic argument. A lifetime or a constant is unknown.
    Adt(u32, Rows<'a, u32>),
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
    Tuple(Rows<'a, u32>),
    /// An associated type of a trait: the type, the trait and the name.
    Projection(u32, u32, &'a str),
    /// A type known by its bounds: each trait with its supertraits, and each associated type of a bound.
    Bounds(Rows<'a, u32>, Rows<'a, Associated<'a>>),
}

impl<'a> Row<'a> for Type<'a> {
    const WORDS: usize = TYPES.words;
    fn read(facts: &'a Collected, row: &'a [Word]) -> Self {
        let [a, b] = [row[1], row[2]].map(number);
        let list = facts.part(LISTS, &row[3..]).unwrap_or_default();
        match number(row[0]) {
            1 => Self::Param(a),
            2 => Self::Adt(a, facts.rows(list)),
            3 => Self::Ref(b != 0, a),
            4 => Self::Ptr(b != 0, a),
            5 => Self::Slice(a),
            6 => Self::Array(a),
            7 => Self::Str,
            8 => Self::Primitive(PRIMITIVES[a as usize]),
            9 => Self::Tuple(facts.rows(list)),
            10 => Self::Projection(a, b, facts.held(list)),
            11 => {
                let (traits, types) = list.split_at(a as usize);
                Self::Bounds(facts.rows(traits), facts.rows(types))
            }
            _ => Self::Unknown,
        }
    }
}

/// The signature of a function.
#[derive(Clone, Copy, Debug)]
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

impl<'a> Row<'a> for Function {
    const WORDS: usize = FUNCTIONS.words;
    fn read(_: &'a Collected, row: &'a [Word]) -> Self {
        Self {
            def: number(row[0]),
            method: number(row[1]) != 0,
            output: number(row[2]),
            visibility: number(row[3]),
        }
    }
}

/// A field of a struct or a union.
#[derive(Clone, Copy, Debug)]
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

impl<'a> Row<'a> for Field {
    const WORDS: usize = FIELDS.words;
    fn read(_: &'a Collected, row: &'a [Word]) -> Self {
        Self {
            holder: number(row[0]),
            def: number(row[1]),
            ty: number(row[2]),
            visibility: number(row[3]),
        }
    }
}

/// An impl. Its types name its generic parameters by index.
#[derive(Clone, Debug)]
pub struct Impl<'a> {
    /// The trait of a trait impl.
    pub of: Option<u32>,
    /// The self type.
    pub this: u32,
    /// Each associated type.
    pub types: Rows<'a, Associated<'a>>,
    /// The traits that bound the self type, when it is a generic parameter.
    pub bounds: Rows<'a, u32>,
    /// The functions and constants of an inherent impl.
    pub items: Rows<'a, u32>,
}

impl<'a> Row<'a> for Impl<'a> {
    const WORDS: usize = IMPLS.words;
    fn read(facts: &'a Collected, row: &'a [Word]) -> Self {
        let list = |at: usize| facts.part(LISTS, &row[at..]).unwrap_or_default();
        Self {
            of: number(row[0]).checked_sub(1),
            this: number(row[1]),
            types: facts.rows(list(2)),
            bounds: facts.rows(list(4)),
            items: facts.rows(list(6)),
        }
    }
}

/// The facts of one compile, in the bytes of their file.
#[derive(Debug)]
pub struct Collected {
    image: Image,
    /// The first byte of each table, then that of the text.
    starts: [usize; TABLES.len() + 1],
    /// The count of the definitions. The target of a reference to a binding starts after them.
    defined: u32,
}

impl Collected {
    /// The facts file that the collector wrote in the output directory `dir`.
    pub(crate) fn find(dir: &Path) -> Option<PathBuf> {
        (std::fs::read_dir(dir).ok()?.flatten())
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|extension| extension == EXTENSION))
    }

    /// The facts in the sealed file `path`. `holds` tells whether the file still has the bytes of its seal.
    ///
    /// # Errors
    ///
    /// The damage of a file that this process cannot read, that changed, or that the collector does not write.
    pub(crate) fn open(path: &Path, holds: io::Result<bool>) -> Result<Self, Damage> {
        if !holds.map_err(Damage::Unread)? {
            return Err(Damage::Changed);
        }
        Self::checked(Image::open(path, LIMIT).map_err(Damage::Unread)?)
    }

    /// The facts in the `bytes` of a file.
    ///
    /// # Errors
    ///
    /// The damage of bytes that the collector does not write.
    pub fn decode(bytes: Vec<u8>) -> Result<Self, Damage> {
        Self::checked(Image::copied(bytes))
    }

    fn checked(image: Image) -> Result<Self, Damage> {
        let head = image
            .first_chunk::<HEAD>()
            .and_then(|head| head.strip_prefix(b"sr-facts"));
        let (words, _) = head.ok_or(Damage::Format)?.as_chunks::<4>();
        if number(words[0]) != 5 {
            return Err(Damage::Format);
        }
        let mut starts = [HEAD; TABLES.len() + 1];
        for Table {
            index, words: width, ..
        } in TABLES
        {
            starts[index + 1] = starts[index] + number(words[index + 1]) as usize * width * 4;
        }
        let text = starts[TABLES.len()];
        if image.len() != text + number(words[TABLES.len() + 1]) as usize {
            return Err(Damage::Length);
        }
        let defined = number(words[1 + DEFINITIONS.index]);
        let image = image.ending(text).ok_or(Damage::Text)?;
        let facts = Self { image, starts, defined };
        facts.check()?;
        Ok(facts)
    }

    /// Checks each row, so that a later read finds each row and text that a row names.
    fn check(&self) -> Result<(), Damage> {
        let count = |table: Table| self.words(table).len() / table.words;
        let below = |word: Word, table: Table| (number(word) as usize) < count(table);
        let def = |word: Word| below(word, DEFINITIONS);
        let optional = |word: Word| number(word) <= self.defined;
        let flag = |word: Word| number(word) <= 1;
        let text = |range: &[Word]| self.text(range).is_some();
        let place = |row: &[Word]| below(row[0], FILES) && number(row[1]) <= number(row[2]);
        let placed = |row: &[Word]| row[0] == NOWHERE || place(row);
        let ordered = |last: Option<&[Word]>, row: &[Word]| {
            last.is_none_or(|last| [last[0], last[1]].map(number) <= [row[0], row[1]].map(number))
        };
        let associated = |rows: &[Word], types: usize| {
            let (rows, rest) = rows.as_chunks::<4>();
            let valid = |row: &[Word; 4]| def(row[0]) && text(&row[1..]) && (number(row[3]) as usize) < types;
            rest.is_empty() && rows.iter().all(valid)
        };
        self.every(FILES, |_, _, row| {
            let lines = |lines: &[Word]| lines.is_sorted_by(|&a, &b| number(a) < number(b));
            // A character saves one or two units, and has more bytes than that.
            let narrow = |wide: &[Word]| {
                let mut last = [0; 2];
                wide.as_chunks::<2>().0.iter().all(|wide| {
                    let [end, saved] = wide.map(number);
                    let saves = saved.checked_sub(last[1]);
                    let valid = matches!(saves, Some(1 | 2)) && end.checked_sub(last[0]) > saves;
                    last = [end, saved];
                    valid
                })
            };
            text(row)
                && self.part(LINES, &row[2..]).is_some_and(lines)
                && self.part(CHARACTERS, &row[4..]).is_some_and(narrow)
        })?;
        self.every(DEFINITIONS, |_, _, row| {
            let kind = (number(row[4]) as usize) < KINDS.len();
            kind && flag(row[5]) && text(&row[6..]) && text(&row[8..]) && placed(&row[10..]) && placed(&row[13..])
        })?;
        self.every(REFERENCES, |_, last, row| {
            let target = (number(row[3]) as usize) < count(DEFINITIONS) + count(BINDINGS);
            place(row) && target && def(row[4]) && flag(row[5]) && ordered(last, row)
        })?;
        self.every(BINDINGS, |_, last, row| {
            place(row) && text(&row[3..]) && below(row[5], TYPES) && ordered(last, row)
        })?;
        self.every(EXPORTS, |_, _, row| def(row[0]) && text(&row[1..]) && def(row[3]))?;
        // A type names only types before it, so no type holds itself.
        self.every(TYPES, |at, _, row| {
            let Some(list) = self.part(LISTS, &row[3..]) else {
                return false;
            };
            let earlier = |ty: &Word| (number(*ty) as usize) < at;
            match number(row[0]) {
                0 | 1 | 7 => true,
                2 => def(row[1]) && list.iter().all(earlier),
                3 | 4 => earlier(&row[1]) && flag(row[2]),
                5 | 6 => earlier(&row[1]),
                8 => (number(row[1]) as usize) < PRIMITIVES.len(),
                9 => list.iter().all(earlier),
                10 => earlier(&row[1]) && def(row[2]) && list.len() == 2 && text(list),
                11 => (list.split_at_checked(number(row[1]) as usize))
                    .is_some_and(|(traits, types)| traits.iter().all(|&of| def(of)) && associated(types, at)),
                _ => false,
            }
        })?;
        self.every(FUNCTIONS, |_, last, row| {
            let after = last.is_none_or(|last| number(last[0]) < number(row[0]));
            after && def(row[0]) && flag(row[1]) && below(row[2], TYPES) && optional(row[3])
        })?;
        self.every(FIELDS, |_, _, row| {
            def(row[0]) && def(row[1]) && below(row[2], TYPES) && optional(row[3])
        })?;
        self.every(IMPLS, |_, _, row| {
            let list = |at: usize| self.part(LISTS, &row[at..]);
            let defs = |at: usize| list(at).is_some_and(|list| list.iter().all(|&item| def(item)));
            let types = list(2).is_some_and(|types| associated(types, count(TYPES)));
            optional(row[0]) && below(row[1], TYPES) && types && defs(4) && defs(6)
        })
    }

    /// Finds the first row of `table` that is not `valid`: a function of its index, the row before it and its words.
    fn every(&self, table: Table, valid: impl Fn(usize, Option<&[Word]>, &[Word]) -> bool) -> Result<(), Damage> {
        let mut last = None;
        for (at, row) in self.words(table).chunks_exact(table.words).enumerate() {
            if !valid(at, last.replace(row), row) {
                return Err(Damage::Row(table.row, at));
            }
        }
        Ok(())
    }

    /// The words of `table`.
    fn words(&self, table: Table) -> &[Word] {
        self.image[self.starts[table.index]..self.starts[table.index + 1]]
            .as_chunks()
            .0
    }

    /// The words of the rows of `table` that `range` starts with: the first row and their count.
    fn part(&self, table: Table, range: &[Word]) -> Option<&[Word]> {
        let [first, count] = [range[0], range[1]].map(|word| number(word) as usize * table.words);
        self.words(table).get(first..first + count)
    }

    /// The text that `range` starts with: its first byte and its length.
    fn text(&self, range: &[Word]) -> Option<&str> {
        let [first, length] = [range[0], range[1]].map(|word| number(word) as usize);
        self.image.text().get(first..first + length)
    }

    /// [`Self::text`] of a checked row.
    fn held(&self, range: &[Word]) -> &str {
        self.text(range).unwrap_or_default()
    }

    fn rows<'a, T: Row<'a>>(&'a self, words: &'a [Word]) -> Rows<'a, T> {
        let row = PhantomData;
        Rows {
            facts: self,
            words,
            row,
        }
    }

    /// The source files.
    #[must_use]
    pub fn files(&self) -> Rows<'_, File<'_>> {
        self.rows(self.words(FILES))
    }

    /// The definitions.
    #[must_use]
    pub fn definitions(&self) -> Rows<'_, Definition<'_>> {
        self.rows(self.words(DEFINITIONS))
    }

    /// The references, in the order of their places.
    #[must_use]
    pub fn references(&self) -> Rows<'_, Reference> {
        self.rows(self.words(REFERENCES))
    }

    /// The bindings, in the order of their places.
    #[must_use]
    pub fn bindings(&self) -> Rows<'_, Binding<'_>> {
        self.rows(self.words(BINDINGS))
    }

    /// The names that each module, enum, trait and type holds.
    #[must_use]
    pub fn exports(&self) -> Rows<'_, Export<'_>> {
        self.rows(self.words(EXPORTS))
    }

    /// The types.
    #[must_use]
    pub fn types(&self) -> Rows<'_, Type<'_>> {
        self.rows(self.words(TYPES))
    }

    /// The signatures, in the order of their definitions.
    #[must_use]
    pub fn functions(&self) -> Rows<'_, Function> {
        self.rows(self.words(FUNCTIONS))
    }

    /// The fields of structs and unions.
    #[must_use]
    pub fn fields(&self) -> Rows<'_, Field> {
        self.rows(self.words(FIELDS))
    }

    /// The impls.
    #[must_use]
    pub fn impls(&self) -> Rows<'_, Impl<'_>> {
        self.rows(self.words(IMPLS))
    }

    /// The bytes that this process alone holds, which their reader charges to its budget. A map has none.
    #[cfg(feature = "editor")]
    pub(crate) fn private(&self) -> usize {
        self.image.private()
    }

    /// The name that holds byte `at` of the file `file`, and what it names: the target of a reference, else the binding
    /// or the local definition of that name. A name also holds the byte after it, where a cursor stops after a word.
    /// A field shorthand names its value or its binding there, and not its field. The name of an item of the impl of a
    /// trait names the item of the trait, or with `own` the item itself.
    #[cfg(feature = "editor")]
    pub(crate) fn at(&self, file: u32, at: u32, own: bool) -> Option<(Place, Target)> {
        let holds = |place: &Place| place.file == file && place.start <= at && at <= place.end;
        let (references, bindings) = (self.references(), self.bindings());
        let end = references.partition_point(|reference| reference.place.order() <= (file, at));
        let ending = (0..end).rev().map(|index| references.at(index));
        let place = ending.clone().next().map(|reference| reference.place).filter(holds);
        let referenced = |field: bool| {
            (ending.clone())
                .take_while(|reference| Some(reference.place) == place)
                .find(|reference| self.field(reference.target) == field)
                .map(|reference| {
                    let named = self.definitions().at(reference.owner).name_place == Some(reference.place);
                    let target = match own && named {
                        true => Target::Definition(reference.owner),
                        false => reference.target,
                    };
                    (reference.place, target)
                })
        };
        let bound = || {
            let end = bindings.partition_point(|binding| binding.place.order() <= (file, at));
            let index = end.checked_sub(1)?;
            let place = bindings.at(index).place;
            holds(&place).then_some((place, Target::Binding(index)))
        };
        let defined = || {
            (0..).zip(self.definitions()).find_map(|(index, definition)| {
                let place = definition.name_place.filter(|place| definition.local && holds(place))?;
                Some((place, Target::Definition(index)))
            })
        };
        (referenced(false).or_else(bound))
            .or_else(|| referenced(true))
            .or_else(defined)
    }

    /// Whether `target` is a field of a struct, a union or a variant.
    #[cfg(feature = "editor")]
    pub(crate) fn field(&self, target: Target) -> bool {
        matches!(target, Target::Definition(index) if self.definitions().at(index).kind == "field")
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
            |target: &Target| matches!(*target, Target::Binding(index) if self.bindings().at(index).place == place);
        self.named(place).into_iter().find(declares).is_some_and(|bound| {
            let mut uses = (self.references())
                .filter(|reference| reference.target == bound)
                .peekable();
            uses.peek().is_some() && uses.all(|reference| reference.place == place)
        })
    }

    /// The references that start at or after `place`, in the order of their places.
    #[cfg(feature = "editor")]
    fn from(&self, place: Place) -> Rows<'_, Reference> {
        let references = self.references();
        references.after(references.partition_point(|reference| reference.place.order() < place.order()))
    }

    /// What the name with the bytes `place` names: the target of each reference and the binding there, else the local
    /// definition of that name. A name that the compiler did not resolve, or did not compile, names nothing.
    #[cfg(feature = "editor")]
    pub(crate) fn named(&self, place: Place) -> Vec<Target> {
        let referenced = self.from(place).take_while(|reference| reference.place == place);
        let mut named: Vec<Target> = referenced.map(|reference| reference.target).collect();
        let index = (self.bindings()).partition_point(|binding| binding.place.order() < place.order());
        let bound = (self.bindings().get(index)).filter(|binding| binding.place.order() == place.order());
        named.extend(bound.map(|_| Target::Binding(index)));
        if named.is_empty() {
            let defined = (0..)
                .zip(self.definitions())
                .find(|(_, definition)| definition.local && definition.name_place == Some(place));
            named.extend(defined.map(|(index, _)| Target::Definition(index)));
        }
        named
    }

    /// Whether a name is inside the bytes `place`, as an inline argument is inside its format string.
    #[cfg(feature = "editor")]
    pub(crate) fn inside(&self, place: Place) -> bool {
        let inside = |held: Place| held.file == place.file && place.start <= held.start && held.end <= place.end;
        let bound = (self.bindings()).partition_point(|binding| binding.place.order() < place.order());
        (self.from(place).next()).is_some_and(|reference| inside(reference.place))
            || (self.bindings().get(bound)).is_some_and(|binding| inside(binding.place))
            || (self.definitions()).any(|definition| definition.local && definition.name_place.is_some_and(inside))
    }

    /// Writes the local definitions and bindings, as the JSON array `items` of `sr query evidence`.
    pub(crate) fn write_items(&self, w: &mut Json) {
        w.array_start();
        for definition in self.definitions().filter(|definition| definition.local) {
            w.object_start();
            self.definition(w, definition);
            w.object_end();
        }
        for binding in self.bindings() {
            w.object_start();
            w.key("kind");
            w.string("binding");
            self.place(w, "place", Some(binding.place));
            w.key("type");
            w.string(binding.ty);
            w.object_end();
        }
        w.array_end();
    }

    /// Writes the references, as the JSON array `references` of `sr query evidence`.
    pub(crate) fn write_references(&self, w: &mut Json) {
        w.array_start();
        for reference in self.references() {
            w.object_start();
            self.place(w, "place", Some(reference.place));
            w.key("call");
            w.bool(reference.call);
            w.key("owner");
            w.string(self.definitions().at(reference.owner).path);
            w.key("target");
            w.object_start();
            match reference.target {
                Target::Definition(index) => self.definition(w, self.definitions().at(index)),
                Target::Binding(index) => {
                    w.key("kind");
                    w.string("binding");
                    self.place(w, "place", Some(self.bindings().at(index).place));
                }
            }
            w.object_end();
            w.object_end();
        }
        w.array_end();
    }

    fn definition(&self, w: &mut Json, definition: Definition<'_>) {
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
            ("name", definition.name),
            ("path", definition.path),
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
        w.string(self.files().at(place.file).name);
        w.key("start");
        w.u64(u64::from(place.start));
        w.key("end");
        w.u64(u64::from(place.end));
        w.object_end();
    }
}
