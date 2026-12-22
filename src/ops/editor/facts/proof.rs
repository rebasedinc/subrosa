//! The proof of a rename from the facts and the tokens of the project (task 14a, V6). It starts no process and writes no
//! copy, so it takes milliseconds, and it also serves a host that starts no build script of a draft. A name that is new
//! where Rust looks for it changes the meaning of no other name. The rename is complete when the facts know each token
//! with the old spelling.

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use rsc_syntax::{Kind, Literal, NodeKind};

use super::{Facts, edit::INERT, identifier, rename::Renamable};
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

impl Facts {
    /// Why the facts do not prove that `target` can change its name from `old` to `new`. `None` is the proof: in the
    /// item of a local, or in each file of the project that the facts hold,
    ///
    /// 1. The facts know each token `old`, or that token cannot name the target. No place of the target names
    ///    something else too.
    /// 2. No token `new` is a name of the class of the target.
    /// 3. No macro, glob import or other crate gives a name `new` of that class.
    ///
    /// A file that the check does not compile stays out, as it does in the compiler check of a copy.
    pub(super) async fn unproved(
        &self,
        runtime: &rt::Context,
        target: &Renamable,
        (old, new): (&str, &str),
    ) -> Option<String> {
        let names = (bare(old), bare(new));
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
        // The facts hold no call of a macro, and the compiler finds `main` by its name. rustc normalizes a name that is
        // not ASCII, so two spellings can be one name.
        let hidden = target.mixed || old == "main" || !old.is_ascii() || !new.is_ascii();
        if hidden || matches!(target.kind, "macro" | "attribute" | "crate") {
            return Some(format!("the facts do not show each use of `{old}`"));
        }
        let class = Class::of(target.kind);
        let kind = |held: &Collected, index: u32| held.definitions[index as usize].kind;
        let member = |held: &Collected| {
            (held.definitions.iter()).any(|definition| definition.name == new && Class::of(definition.kind) == class)
        };
        let taken = match (class, &target.definition) {
            // A public field or method of a linked crate can come first on a receiver.
            (Class::Field | Class::Method, _) => {
                let known = (self.externs.iter().flatten()).all(|(_, file)| self.api.contains_key(file));
                !known || self.collected().chain(self.api.values().map(|api| &**api)).any(member)
            }
            // The exports hold each name that a module binds, also through a glob import.
            (Class::Scope, Some(_)) => {
                let bound = |held: &Collected| {
                    (held.exports.iter()).any(|export| export.name == new && kind(held, export.parent) == "module")
                };
                self.collected().any(bound) || self.externs.iter().flatten().any(|(name, _)| name == new)
            }
            // The pattern of a binding takes a constant, a unit struct or a variant in scope as a path.
            (Class::Scope, None) => {
                let constant = |held: &Collected| {
                    (held.exports.iter()).any(|export| {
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
    fn clash(&self, file: &Path, text: &str, target: &Renamable, (old, new): (&str, &str)) -> Option<(usize, String)> {
        if !text.contains(old) && !text.contains(new) {
            return None;
        }
        let edition = project::syntax(self.edition(file));
        let scope = match target.definition {
            Some(_) => 0..text.len(),
            // No other item can name a local of the innermost item that declares it.
            None => {
                let declared = &target.declared.range;
                (rsc_syntax::parse(text.as_bytes(), edition).root().descendants())
                    .filter(|node| node.kind() == NodeKind::Item)
                    .map(|item| item.range())
                    .filter(|item| item.start <= declared.start && declared.end <= item.end)
                    .max_by_key(|item| item.start)
                    .unwrap_or(0..text.len())
            }
        };
        let tokens: Vec<(Kind, Range<usize>)> = (rsc_syntax::lex(text.as_bytes(), edition))
            .map(|token| (token.kind, token.range))
            .filter(|(kind, _)| !matches!(kind, Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_)))
            .collect();
        let class = Class::of(target.kind);
        // The open brackets of an attribute, and whether the attribute is inert.
        let (mut open, mut inert) = (0usize, false);
        for (index, (kind, range)) in tokens.iter().enumerate() {
            let near = |at: Option<usize>| at.and_then(|at| tokens.get(at)).map(|(kind, _)| *kind);
            let [before, first] = [1, 2].map(|count| near(index.checked_sub(count)));
            let [after, last] = [1, 2].map(|count| near(index.checked_add(count)));
            let is = |kind: Option<Kind>, byte: u8| kind == Some(Kind::Punct(byte));
            match kind {
                Kind::Punct(b'[') if open > 0 => open += 1,
                Kind::Punct(b'[') if is(before, b'#') || is(before, b'!') && is(first, b'#') => {
                    let name = tokens
                        .get(index + 1)
                        .and_then(|(_, range)| text.as_bytes().get(range.clone()));
                    (open, inert) = (1, name.is_some_and(|name| INERT.contains(&name)));
                }
                Kind::Punct(b']') => open = open.saturating_sub(1),
                _ => {}
            }
            if range.start < scope.start || scope.end < range.end {
                continue;
            }
            let word = text.get(range.clone()).unwrap_or_default();
            let (unknown, taken) = match kind {
                Kind::Ident | Kind::RawIdent if bare(word) == old || bare(word) == new => {
                    let classes = self.classes(file, range);
                    // The words of an attribute, the variables of a macro and the name of its call name no such target.
                    let other = open > 0
                        || is(before, b'$')
                        || is(after, b'!') && !is(last, b'=')
                        || match class {
                            Class::Method => !is(before, b'.') && !is(before, b':'),
                            // A field comes after `.`, or in the braces of a struct, also after `ref` or `mut`.
                            Class::Field => !matches!(before, Some(Kind::Punct(b'.' | b'{' | b',') | Kind::Keyword)),
                            // A name after one `.` is a member, and a name before one `:` is a field or a parameter.
                            Class::Scope => is(before, b'.') && !is(first, b'.') || is(after, b':') && !is(last, b':'),
                        };
                    let unknown = classes.is_empty() && !other;
                    (
                        unknown && bare(word) == old,
                        bare(word) == new && (unknown || classes.contains(&class)),
                    )
                }
                // The calls of a proc macro name the function that gives it.
                Kind::Ident if open > 0 && word.starts_with("proc_macro") => {
                    (target.kind == "function" && *file == *target.declared.file, false)
                }
                Kind::Literal(Literal::Str | Literal::RawStr) => {
                    let whole = |before: Option<u8>, after: Option<u8>| {
                        !before.is_some_and(identifier) && !after.is_some_and(identifier)
                    };
                    // `{name}`, `{name:…}` and `name$` are inline arguments of a format string.
                    let captures = |before: Option<u8>, after: Option<u8>| {
                        before == Some(b'{') && matches!(after, Some(b'}' | b':'))
                            || after == Some(b'$') && !before.is_some_and(identifier)
                    };
                    let scoped = class == Class::Scope;
                    let captured = scoped && holds(word, old, captures) && !self.inside(file, range);
                    // An attribute of a derive can name an item in a string, such as `#[serde(with = "module")]`.
                    let attribute = open > 0 && !inert && holds(word, old, whole);
                    // A path in a string can name the file or the directory of a module, such as in `include_str!`.
                    let path = |before: Option<u8>, after: Option<u8>| {
                        whole(before, after) && (before == Some(b'/') || matches!(after, Some(b'/' | b'.')))
                    };
                    let file = target.module.is_some() && holds(word, old, path);
                    (captured || attribute || file, scoped && holds(word, new, captures))
                }
                _ => (false, false),
            };
            if unknown {
                return Some((range.start, format!("the facts do not know this use of `{old}`")));
            }
            if taken {
                return Some((range.start, format!("`{new}` is already a name")));
            }
        }
        None
    }

    /// The class of each name that a result has at the bytes `range` of `file`.
    fn classes(&self, file: &Path, range: &Range<usize>) -> Vec<Class> {
        (self.placed(file, range))
            .flat_map(|(held, place)| {
                (held.named(place).into_iter()).map(move |target| match target {
                    Target::Binding(_) => Class::Scope,
                    Target::Definition(index) => Class::of(held.definitions[index as usize].kind),
                })
            })
            .collect()
    }

    /// Whether a result has a reference inside the bytes `range` of `file`.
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
