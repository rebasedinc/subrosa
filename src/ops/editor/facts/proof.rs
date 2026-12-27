//! The proof of a rename from the facts and the tokens of the project (task 14a, V6). It starts no process and writes no
//! copy, so it takes milliseconds. A name that is new where Rust looks for it changes the meaning of no other name. The
//! rename is complete when the facts know each token with the old spelling.

use std::{
    collections::BTreeMap,
    ops::Range,
    path::{Path, PathBuf},
};

use rsc_syntax::{Kind, Literal};

use super::{
    Facts, Library,
    edit::{INERT, item},
    identifier,
    rename::Renamable,
};
use crate::{
    evidence::collected::{Collected, Place, Target},
    project,
    sys::rt,
};

/// Where Rust looks for a name: among the fields or the methods of a type, or in the scope of its place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Field,
    Method,
    Scope,
}

impl Class {
    fn of(kind: &str) -> Self {
        match kind {
            "field" => Self::Field,
            "method" => Self::Method,
            _ => Self::Scope,
        }
    }
}

/// The macros of the standard library that take expressions and patterns, so their input reads as other code.
const PLAIN: [&str; 21] = [
    "assert",
    "assert_eq",
    "assert_ne",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "eprint",
    "eprintln",
    "format",
    "format_args",
    "matches",
    "panic",
    "print",
    "println",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];

/// Where a token is: in the group of a macro call, which can be one of [`PLAIN`] or include a file, in an attribute,
/// which can be inert, or in other code.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Site {
    Code,
    Plain,
    Call,
    Include,
    Attribute,
    Inert,
}

/// The tokens of a file other than whitespace and comments, with their bytes.
type Tokens = [(Kind, Range<usize>)];

impl Facts {
    /// Why the facts do not prove that `target` can change its name from `old` to `new`. `None` is the proof: in the
    /// item of a local, or in each file of the project that the facts hold,
    ///
    /// 1. The facts know each token `old`, or that token cannot name the target. No place of the target names
    ///    something else too, and no macro of the project takes a field shorthand of it, whose edit adds tokens.
    /// 2. No token `new` is a name of the class of the target.
    /// 3. No macro, glob import or other crate gives a name `new` of that class.
    /// 4. The project uses no name that a macro can make from `old`, such as `with_old` of a derive.
    ///
    /// Code that the check does not compile stays out, as it does in the compiler check of a copy.
    pub(super) async fn unproved(
        &self,
        runtime: &rt::Context,
        target: &Renamable,
        (old, new): (&str, &str),
    ) -> Option<String> {
        let names = (bare(old), new);
        let project = |file: &&PathBuf| file.starts_with(&self.root) && !file.starts_with(&self.store);
        let files: Vec<&PathBuf> = match target.definition {
            Some(_) => self.files.keys().filter(project).collect(),
            None => vec![&target.declared.file],
        };
        for file in files {
            let shown = file.strip_prefix(&self.root).unwrap_or(file).display();
            let (_, read) = runtime.read(file.clone()).await;
            let bytes = read.ok().and_then(|(_, bytes)| bytes);
            let Some(text) = bytes.as_deref().and_then(|bytes| str::from_utf8(bytes).ok()) else {
                return Some(format!("`{shown}` has no text"));
            };
            if let Some((at, reason)) = self.clash(file, text, target, names) {
                let line = 1 + text.bytes().take(at).filter(|&byte| byte == b'\n').count();
                return Some(format!("{shown}:{line}: {reason}"));
            }
        }
        self.unseen(target, names)
    }

    /// The reason of [`Self::unproved`] that no token shows.
    fn unseen(&self, target: &Renamable, (old, new): (&str, &str)) -> Option<String> {
        // The facts hold no call of a macro. The compiler finds `main` by its name, and `write!` finds `write_fmt`.
        // rustc normalizes a name that is not ASCII, so two spellings can be one name.
        let hidden = target.mixed || matches!(old, "main" | "write_fmt") || !old.is_ascii() || !new.is_ascii();
        if hidden || matches!(target.kind, "macro" | "attribute" | "crate") {
            return Some(format!("the facts do not show each use of `{old}`"));
        }
        if let Some(made) = target.definition.as_ref().and_then(|_| self.made(old)) {
            return Some(format!("a macro can make the name `{made}` from `{old}`"));
        }
        let new = bare(new);
        let class = Class::of(target.kind);
        let kind = |held: &Collected, index: u32| held.definitions().at(index).kind;
        let member = |held: &Collected| {
            (held.definitions()).any(|definition| definition.name == new && Class::of(definition.kind) == class)
        };
        let taken = match (class, &target.definition) {
            // A public field or method of a linked crate can come first on a receiver.
            (Class::Field | Class::Method, _) => {
                // The facts of a member hold each of its names.
                let held = |name: &str| {
                    (self.known.iter()).any(|known| known.record.krate == name && known.collected().is_some())
                };
                let mut linked = self.externs.iter().flatten();
                let unknown = |(name, library): &&(String, Library)| {
                    let known = match library {
                        Library::Names(dir) => self.api.contains_key(dir),
                        Library::Member(unit) => self.known.get(*unit).is_some_and(|known| known.collected().is_some()),
                    };
                    !known && !held(name)
                };
                if let Some((name, _)) = linked.find(unknown) {
                    return Some(format!("the public names of `{name}` are not known"));
                }
                self.collected().chain(self.api.values().map(|api| &**api)).any(member)
            }
            // The exports hold each name that a module binds, also through a glob import.
            (Class::Scope, Some(_)) => {
                let bound = |held: &Collected| {
                    (held.exports()).any(|export| export.name == new && kind(held, export.parent) == "module")
                };
                self.collected().any(bound) || self.externs.iter().flatten().any(|(name, _)| name == new)
            }
            // The pattern of a binding takes a constant, a unit struct or a variant in scope as a path.
            (Class::Scope, None) => {
                let constant = |held: &Collected| {
                    (held.exports()).any(|export| {
                        let kind = kind(held, export.target);
                        export.name == new && matches!(kind, "constant" | "static" | "struct" | "variant")
                    })
                };
                let pattern =
                    new.starts_with(|first: char| first.is_ascii_uppercase()) || self.collected().any(constant);
                target.kind == "binding" && pattern
            }
        };
        taken.then(|| format!("`{new}` is already a name"))
    }

    /// The first token of `file`, whose text is `text`, that keeps the facts from the proof, with the reason.
    fn clash(&self, file: &Path, text: &str, target: &Renamable, (old, name): (&str, &str)) -> Option<(usize, String)> {
        let new = bare(name);
        if !text.contains(old) && !text.contains(new) {
            return None;
        }
        let edition = project::syntax(self.edition(file));
        let scope = match target.definition {
            Some(_) => 0..text.len(),
            // No other item can name a local of the innermost item that declares it.
            None => item(&rsc_syntax::parse(text.as_bytes(), edition), &target.declared.range)
                .map_or(0..text.len(), |item| item.range()),
        };
        let tokens: Vec<(Kind, Range<usize>)> = (rsc_syntax::lex(text.as_bytes(), edition))
            .map(|token| (token.kind, token.range))
            .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
            .collect();
        let class = Class::of(target.kind);
        let (sites, mut dead) = (sites(text, &tokens), None);
        for (index, (kind, range)) in tokens.iter().enumerate() {
            if range.start < scope.start || scope.end < range.end {
                continue;
            }
            let near = |count: isize| {
                let token = index.checked_add_signed(count).and_then(|at| tokens.get(at));
                token.and_then(|(_, range)| text.get(range.clone())).unwrap_or_default()
            };
            let (word, (site, _)) = (near(0), sites[index]);
            let (unknown, taken) = match kind {
                Kind::Ident | Kind::RawIdent if bare(word) == old || bare(word) == new => {
                    let classes = self.classes(file, range);
                    let other = other(
                        class,
                        target.definition.is_none(),
                        sites[index],
                        [-2, -1, 1, 2].map(near),
                    );
                    let unknown = classes.is_empty() && !other;
                    // A macro can take a field shorthand for a name alone.
                    let short =
                        site == Site::Call && classes.contains(&Class::Field) && classes.contains(&Class::Scope);
                    let taken = short
                        && (target.places.iter()).any(|place| {
                            place.range == *range
                                && place.file == *file
                                && !(class == Class::Field && self.doubled(place))
                        });
                    (
                        (unknown || taken) && bare(word) == old,
                        bare(word) == new && (unknown || classes.contains(&class)),
                    )
                }
                // The calls of a proc macro name the function that gives it.
                Kind::Ident if site == Site::Attribute && word.starts_with("proc_macro") => {
                    (target.kind == "function" && *file == *target.declared.file, false)
                }
                Kind::Literal(Literal::Str | Literal::RawStr) => {
                    let whole = |before: Option<u8>, after: Option<u8>| {
                        !before.is_some_and(identifier) && !after.is_some_and(identifier)
                    };
                    // `{name}`, `{name:…}` and `name$` are inline arguments of a format string in a macro call.
                    let captures = |before: Option<u8>, after: Option<u8>| {
                        before == Some(b'{') && matches!(after, Some(b'}' | b':'))
                            || after == Some(b'$') && !before.is_some_and(identifier)
                    };
                    let format = class == Class::Scope && matches!(site, Site::Call | Site::Plain);
                    // A format string takes no `r#`.
                    let captured = format && holds(word, old, captures) && (name != new || !self.inside(file, range));
                    // An attribute of a derive can name an item in a string, such as `#[serde(with = "module")]`. The
                    // text of a reason names none.
                    let named = site == Site::Attribute && near(-2) != "reason" && holds(word, old, whole);
                    // An attribute, or a macro such as `include_str!`, can name the file or the directory of a module.
                    let starts = |before: Option<u8>, _: Option<u8>| !before.is_some_and(identifier);
                    let ends = |_: Option<u8>, after: Option<u8>| !after.is_some_and(identifier);
                    let file = target.module.is_some()
                        && !matches!(site, Site::Code | Site::Call | Site::Plain)
                        && (holds(word, &format!("{old}/"), starts)
                            || holds(word, &format!("{old}.rs"), starts)
                            || holds(word, &format!("/{old}"), ends));
                    (captured || named || file, format && holds(word, new, captures))
                }
                _ => (false, false),
            };
            if !unknown && !taken {
                continue;
            }
            let dead = dead.get_or_insert_with(|| self.dead(file, text, (&tokens, &sites)));
            if dead
                .iter()
                .any(|code| code.start <= range.start && range.end <= code.end)
            {
                continue;
            }
            if unknown {
                return Some((range.start, format!("the facts do not know this use of `{old}`")));
            }
            return Some((range.start, format!("`{new}` is already a name")));
        }
        None
    }

    /// The code of `file` that no result compiles: what a `cfg` attribute holds, when no result knows a name in it. A
    /// name outside a macro call shows that, because the compiler resolves each such name of the code that it compiles.
    fn dead(&self, file: &Path, text: &str, (tokens, sites): (&Tokens, &[(Site, u8)])) -> Vec<Range<usize>> {
        let punct = |index: usize, byte: u8| tokens.get(index).is_some_and(|token| token.0 == Kind::Punct(byte));
        // The token after the group that opens at `index`.
        let after = |index: usize| {
            let mut depth = 0usize;
            let end = (tokens.iter().skip(index)).position(|(kind, _)| {
                match kind {
                    Kind::Punct(b'(' | b'[' | b'{') => depth += 1,
                    Kind::Punct(b')' | b']' | b'}') => depth = depth.saturating_sub(1),
                    _ => {}
                }
                depth == 0
            });
            end.map_or(tokens.len(), |end| index + end + 1)
        };
        let mut dead = Vec::new();
        for (index, (_, range)) in tokens.iter().enumerate() {
            let cfg = text.get(range.clone()) == Some("cfg") && punct(index + 1, b'(');
            if !cfg || index < 2 || !punct(index - 1, b'[') || !punct(index - 2, b'#') {
                continue;
            }
            let mut start = after(index - 1);
            while punct(start, b'#') && punct(start + 1, b'[') {
                start = after(start + 1);
            }
            // The code ends with the `;`, the `,` or the group in braces that comes first, or with the group around it.
            // A pattern in braces has a `=` after it, and more of an expression can follow its braces.
            // An item starts with a keyword, and it can have a `,` in its types. A field can start with a visibility.
            let is = |index: usize, kind: Kind| tokens.get(index).is_some_and(|token| token.0 == kind);
            let shown = if punct(start + 1, b'(') {
                after(start + 1)
            } else {
                start + 1
            };
            let item = is(start, Kind::Keyword) && !(is(shown, Kind::Ident) && punct(shown + 1, b':'));
            let mut end = start;
            while let Some((kind, _)) = tokens.get(end) {
                match kind {
                    Kind::Punct(b')' | b']' | b'}') => break,
                    Kind::Punct(b'(' | b'[' | b'{') => end = after(end),
                    _ => end += 1,
                }
                let more = b"=.?".iter().any(|&byte| punct(end, byte))
                    || tokens.get(end).and_then(|(_, range)| text.get(range.clone())) == Some("else");
                if matches!(kind, Kind::Punct(b';'))
                    || *kind == Kind::Punct(b'{') && !more
                    || *kind == Kind::Punct(b',') && !item
                {
                    break;
                }
            }
            let (Some((_, first)), Some((_, last))) = (tokens.get(start), tokens.get(end.saturating_sub(1))) else {
                continue;
            };
            let named = (start..end).any(|at| {
                matches!(tokens[at].0, Kind::Ident | Kind::RawIdent)
                    && matches!(sites[at].0, Site::Code | Site::Plain)
                    && !punct(at + 1, b'!')
            });
            let code = first.start..last.end;
            if named && !self.inside(file, &code) {
                dead.push(code);
            }
        }
        dead
    }

    /// A name that the project uses and that a macro can make from the name `old`: it holds the words of `old`, and its
    /// definition has no place, because no token spells it.
    fn made(&self, old: &str) -> Option<&str> {
        let old = words(old);
        let made: BTreeMap<[u8; 16], &str> = (self.collected())
            .flat_map(|held| held.definitions())
            .filter(|made| made.local && made.name_place.is_none() && words(made.name).contains(&old))
            .map(|made| (made.id, made.name))
            .collect();
        let used = |held: &Collected| {
            (held.references()).find_map(|reference| match reference.target {
                Target::Definition(index) => made.get(&held.definitions().at(index).id).copied(),
                Target::Binding(_) => None,
            })
        };
        // Most projects have no such definition, so they need no pass over the references.
        (!made.is_empty()).then(|| self.collected().find_map(used)).flatten()
    }

    /// The class of each name that a result has at the bytes `range` of `file`.
    fn classes(&self, file: &Path, range: &Range<usize>) -> Vec<Class> {
        (self.placed(file, range))
            .flat_map(|(held, place)| {
                (held.named(place).into_iter()).map(move |target| match target {
                    Target::Binding(_) => Class::Scope,
                    Target::Definition(index) => Class::of(held.definitions().at(index).kind),
                })
            })
            .collect()
    }

    /// Whether a result has a name inside the bytes `range` of `file`.
    fn inside(&self, file: &Path, range: &Range<usize>) -> bool {
        self.placed(file, range).any(|(held, place)| held.inside(place))
    }

    /// The bytes `range` of `file` in each result that holds the file.
    pub(super) fn placed(&self, file: &Path, range: &Range<usize>) -> impl Iterator<Item = (&Collected, Place)> {
        let bytes = u32::try_from(range.start).ok().zip(u32::try_from(range.end).ok());
        let holders = self.files.get(file).map_or(&[][..], Vec::as_slice);
        holders.iter().filter_map(move |&(unit, file)| {
            let (start, end) = bytes?;
            Some((&**self.known.get(unit)?.collected()?, Place { file, start, end }))
        })
    }
}

/// Whether a token that the facts do not know cannot name the target: a `local`, or an item of `class`. `near` has the
/// two tokens before it and the two after it.
fn other(class: Class, local: bool, (site, group): (Site, u8), near: [&str; 4]) -> bool {
    let [first, before, after, last] = near;
    let key = after == "=" && last != "=" && before != ".";
    // The variables of a macro and the name of its call name no such target.
    before == "$"
        || after == "!" && last != "="
        || match (site, class) {
            (Site::Inert, _) => true,
            // The path, the flags and the keys of an attribute name no item. A list can name a local, as `skip(name)`.
            (Site::Attribute, _) => {
                let listed = local && matches!(before, "(" | ",") && !key && after != "(";
                group == b'[' || !listed && !matches!(before, "=" | "." | ":")
            }
            // The key of an argument, as in `info!(name = value)`, names no such target. A macro can take a member at
            // each other place, as `offset_of!` does.
            (Site::Call | Site::Include, _) if key => true,
            (Site::Call | Site::Include, Class::Field | Class::Method) => false,
            (_, Class::Method) => !matches!(before, "." | ":" | "fn"),
            // A field comes after `.`, or in the braces of a struct.
            (_, Class::Field) => {
                before != "." && !(group == b'{' && matches!(before, "{" | "," | "ref" | "mut" | "pub"))
            }
            // A name after one `.` is a member, and a name before one `:` is a field or a parameter.
            (_, Class::Scope) => before == "." && first != "." || after == ":" && last != ":",
        }
}

/// The words of `name` in lowercase, each between two `_`: `_with_size_` for `with_size` and `WithSize`.
fn words(name: &str) -> String {
    let bytes = name.as_bytes();
    let lower = |at: Option<usize>| at.and_then(|at| bytes.get(at)).is_some_and(u8::is_ascii_lowercase);
    let mut words = String::from("_");
    for (at, char) in name.char_indices() {
        let starts = char.is_ascii_uppercase() && (lower(at.checked_sub(1)) || lower(Some(at + 1)));
        if starts && !words.ends_with('_') {
            words.push('_');
        }
        words.push(char.to_ascii_lowercase());
    }
    words + "_"
}

/// Where each token of `tokens` is in the source `text`, and the bracket that opens the group around it.
fn sites(text: &str, tokens: &Tokens) -> Vec<(Site, u8)> {
    let word = |index: usize| {
        let range = tokens.get(index).map(|(_, range)| range.clone());
        range.and_then(|range| text.get(range)).unwrap_or_default()
    };
    let mut groups: Vec<(Site, u8)> = Vec::new();
    let mut sites = Vec::with_capacity(tokens.len());
    for (index, (kind, _)) in tokens.iter().enumerate() {
        let near = |count: usize| index.checked_sub(count).map(|at| tokens[at].0);
        let around = groups.last().copied().unwrap_or((Site::Code, 0));
        sites.push(around);
        match *kind {
            Kind::Punct(b')' | b']' | b'}') => drop(groups.pop()),
            Kind::Punct(open @ (b'(' | b'[' | b'{')) => {
                let [before, first] = [near(1), near(2)];
                let bang = before == Some(Kind::Punct(b'!'));
                let hash = before == Some(Kind::Punct(b'#')) || bang && first == Some(Kind::Punct(b'#'));
                let called = bang && matches!(first, Some(Kind::Ident | Kind::RawIdent));
                let site = match around.0 {
                    // Each name of a `derive` is a macro.
                    Site::Attribute if word(index.wrapping_sub(1)) == "derive" => Site::Inert,
                    Site::Attribute | Site::Inert | Site::Include | Site::Call => around.0,
                    // The strings of `#[path]` and `#[cfg]` name no item.
                    Site::Code | Site::Plain if open == b'[' && hash => match word(index + 1) {
                        "path" | "cfg" => Site::Inert,
                        name if INERT.contains(&name.as_bytes()) => Site::Inert,
                        _ => Site::Attribute,
                    },
                    Site::Code | Site::Plain if called => match word(index - 2) {
                        name if name.starts_with("include") => Site::Include,
                        name if PLAIN.contains(&name) => Site::Plain,
                        _ => Site::Call,
                    },
                    Site::Code | Site::Plain => around.0,
                };
                groups.push((site, open));
            }
            _ => {}
        }
    }
    sites
}

/// `name` without `r#`.
pub(super) fn bare(name: &str) -> &str {
    name.trim_start_matches("r#")
}

/// Whether `text` holds `name` between two bytes that `fits` accepts.
fn holds(text: &str, name: &str, fits: impl Fn(Option<u8>, Option<u8>) -> bool) -> bool {
    let bytes = text.as_bytes();
    (text.match_indices(name)).any(|(at, _)| {
        let before = at.checked_sub(1).and_then(|at| bytes.get(at));
        fits(before.copied(), bytes.get(at + name.len()).copied())
    })
}
