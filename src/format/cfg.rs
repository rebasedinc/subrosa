//! Platform conditions: `cfg(<predicate>)` or a target name. The grammar is that of Cargo
//! (`cargo-platform`), so a Cargo dependency table and a native `when` parse alike.

use std::{fmt, ops::Range};

/// Where a dependency applies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Condition {
    /// `cfg(<predicate>)`: where the facts of the target satisfy the predicate.
    Cfg(Predicate),
    /// A target name: only on that target.
    Target(String),
}

/// A cfg predicate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Predicate {
    /// `name`, or `name = "value"`.
    Option(String, Option<String>),
    /// `all(…)`: each one holds. An empty list holds.
    All(Vec<Predicate>),
    /// `any(…)`: some one holds. An empty list does not hold.
    Any(Vec<Predicate>),
    /// `not(…)`.
    Not(Box<Predicate>),
    /// `true` or `false`.
    Literal(bool),
}

/// Why a condition does not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// What went wrong.
    pub kind: ErrorKind,
    span: Range<usize>,
}

/// What went wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The input ended where the grammar expects this.
    End(&'static str),
    /// A character that no token starts with.
    Char(char),
    /// A token where the grammar expects another.
    Token {
        /// What the grammar expects.
        expected: &'static str,
        /// What was found.
        found: &'static str,
    },
    /// A string with no closing `"`.
    Unterminated,
    /// Text after a complete predicate.
    Rest,
    /// A target name with a character that names do not have.
    TargetChar(char),
    /// Nesting deeper than [`MAX_DEPTH`].
    Depth,
}

impl Error {
    /// The bytes of the input that the error points at. At the end of the input, the range is empty.
    #[must_use]
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }

    /// What went wrong, with no position. [`Error::span`] has the position.
    #[must_use]
    pub fn message(&self) -> String {
        match &self.kind {
            ErrorKind::End(expected) => format!("the condition ends where it needs {expected}"),
            ErrorKind::Char(found) => format!("unexpected {found:?}"),
            ErrorKind::Token { expected, found } => format!("{found} where it needs {expected}"),
            ErrorKind::Unterminated => "a string has no closing `\"`".to_owned(),
            ErrorKind::Rest => "text follows the complete predicate".to_owned(),
            ErrorKind::TargetChar('(') => "a cfg expression starts with `cfg(` and ends with `)`".to_owned(),
            ErrorKind::TargetChar(found) => format!("a target name has no {found:?}"),
            ErrorKind::Depth => format!("the predicate nests deeper than {MAX_DEPTH} levels"),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for Error {}

impl Condition {
    /// Parses a condition. Text in `cfg(` and `)` is a predicate. Other text is a target name.
    ///
    /// # Errors
    ///
    /// Fails on each condition that Cargo rejects, with the bytes of the problem.
    pub fn parse(text: &str) -> Result<Self, Error> {
        if text.strip_prefix("cfg(").is_some_and(|rest| rest.ends_with(')')) {
            return Parser::parse(text, "cfg(".len()..text.len() - 1, false).map(Self::Cfg);
        }
        match text
            .char_indices()
            .find(|&(_, c)| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')))
        {
            Some((at, found)) => {
                // A `(` anywhere means a cfg expression that is not written as one.
                let (at, found) = text.char_indices().find(|&(_, c)| c == '(').unwrap_or((at, found));
                Err(Error {
                    kind: ErrorKind::TargetChar(found),
                    span: at..at + found.len_utf8(),
                })
            }
            None => Ok(Self::Target(text.to_owned())),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Open,
    Close,
    Comma,
    Equals,
    /// An identifier, and whether it was written raw (`r#`).
    Ident(&'a str, bool),
    String(&'a str),
}

impl Token<'_> {
    const fn describe(self) -> &'static str {
        match self {
            Self::Open => "`(`",
            Self::Close => "`)`",
            Self::Comma => "`,`",
            Self::Equals => "`=`",
            Self::Ident(..) => "a name",
            Self::String(_) => "a string",
        }
    }
}

/// The deepest nesting of `all`, `any`, and `not`. Each level costs a frame of the parser and of each walk.
pub const MAX_DEPTH: usize = 128;

/// Evaluate a Rust predicate only when its result is independent of the compiler invocation.
/// A raw identifier or an escape can have a different meaning in Cargo.
#[cfg(feature = "toolchain")]
pub(crate) fn constant_condition(predicate: &[u8]) -> Option<bool> {
    let text = str::from_utf8(predicate).ok()?;
    Parser::parse(text, 0..text.len(), true).ok()?.holds(&|_, _| None)
}

/// A predicate in a Cargo condition or a Rust attribute, read from `at` to `end`.
struct Parser<'a> {
    text: &'a str,
    source: bool,
    at: usize,
    end: usize,
    /// The `all`, `any`, and `not` that enclose the next predicate.
    depth: usize,
}

impl<'a> Parser<'a> {
    fn parse(text: &'a str, span: Range<usize>, source: bool) -> Result<Predicate, Error> {
        let mut parser = Self {
            text,
            source,
            at: span.start,
            end: span.end,
            depth: 0,
        };
        let predicate = parser.predicate()?;
        parser.skip_spaces();
        if parser.at < parser.end {
            return Err(parser.error(ErrorKind::Rest, parser.at..parser.end));
        }
        Ok(predicate)
    }

    fn error(&self, kind: ErrorKind, span: Range<usize>) -> Error {
        assert!(self.text.get(span.clone()).is_some());
        Error { kind, span }
    }

    fn skip_spaces(&mut self) {
        let bytes = &self.text.as_bytes()[..self.end];
        while bytes.get(self.at) == Some(&b' ') {
            self.at += 1;
        }
        #[cfg(feature = "toolchain")]
        if self.source && bytes.get(self.at).is_some_and(|&b| b == b'/' || !b.is_ascii_graphic()) {
            use rsc_syntax::{Doc, Edition, Kind, lex};
            // All Rust editions share the same whitespace and ordinary comments. Doc comments are attributes.
            for token in lex(&bytes[self.at..], Edition::E2024) {
                if token.error.is_some()
                    || !matches!(
                        token.kind,
                        Kind::Whitespace | Kind::LineComment(Doc::None) | Kind::BlockComment(Doc::None)
                    )
                {
                    break;
                }
                self.at += token.range.len();
            }
        }
    }

    /// The next token and its bytes.
    fn next(&mut self) -> Result<Option<(Token<'a>, Range<usize>)>, Error> {
        self.skip_spaces();
        // Each position is on a character boundary: tokens end on ASCII bytes, and strings end on a `"`.
        let rest = self.text.get(self.at..self.end).unwrap_or_default();
        let Some(first) = rest.chars().next() else {
            return Ok(None);
        };
        let start = self.at;
        let token = match first {
            '(' => Token::Open,
            ')' => Token::Close,
            ',' => Token::Comma,
            '=' => Token::Equals,
            '"' => {
                let body = rest.get(1..).unwrap_or_default();
                let Some((value, _)) = body.split_once('"') else {
                    return Err(self.error(ErrorKind::Unterminated, start..self.end));
                };
                if self.source
                    && let Some(i) = value.find('\\')
                {
                    let at = start + 1 + i;
                    return Err(self.error(ErrorKind::Char('\\'), at..at + 1));
                }
                self.at += value.len() + 2;
                return Ok(Some((Token::String(value), start..self.at)));
            }
            c if c == '_' || c.is_ascii_alphabetic() => {
                let (name, raw) = match rest.strip_prefix("r#") {
                    Some(name) if !self.source => (name, true),
                    _ => (rest, false),
                };
                match name.chars().next() {
                    Some(c) if c == '_' || c.is_ascii_alphabetic() => {}
                    Some(c) => {
                        let at = start + 2;
                        return Err(self.error(ErrorKind::Char(c), at..at + c.len_utf8()));
                    }
                    None => return Err(self.error(ErrorKind::End("a name"), self.end..self.end)),
                }
                let end = name.find(|c: char| !(c == '_' || c.is_ascii_alphanumeric()));
                let ident = end.and_then(|end| name.get(..end)).unwrap_or(name);
                self.at = start + (rest.len() - name.len()) + ident.len();
                return Ok(Some((Token::Ident(ident, raw), start..self.at)));
            }
            c => return Err(self.error(ErrorKind::Char(c), start..start + c.len_utf8())),
        };
        self.at += 1;
        Ok(Some((token, start..self.at)))
    }

    fn peek(&mut self) -> Result<Option<Token<'a>>, Error> {
        // Keep the start of the token so that lookahead skips a nested comment only once.
        Ok(self.next()?.map(|(token, span)| {
            self.at = span.start;
            token
        }))
    }

    fn take(&mut self, token: Token<'_>) -> Result<bool, Error> {
        if self.peek()? == Some(token) {
            self.next()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn expect(&mut self, token: Token<'_>) -> Result<(), Error> {
        match self.next()? {
            Some((found, _)) if found == token => Ok(()),
            Some((found, span)) => Err(self.error(
                ErrorKind::Token {
                    expected: token.describe(),
                    found: found.describe(),
                },
                span,
            )),
            None => Err(self.error(ErrorKind::End(token.describe()), self.end..self.end)),
        }
    }

    fn predicate(&mut self) -> Result<Predicate, Error> {
        if self.depth == MAX_DEPTH {
            return Err(self.error(ErrorKind::Depth, self.at..self.at));
        }
        self.depth += 1;
        let predicate = self.operator();
        self.depth -= 1;
        predicate
    }

    fn operator(&mut self) -> Result<Predicate, Error> {
        match self.peek()? {
            Some(Token::Ident(name @ ("all" | "any"), false)) => {
                self.next()?;
                self.expect(Token::Open)?;
                let mut list = Vec::new();
                while !self.take(Token::Close)? {
                    list.push(self.predicate()?);
                    if !self.take(Token::Comma)? {
                        self.expect(Token::Close)?;
                        break;
                    }
                }
                Ok(if name == "all" {
                    Predicate::All(list)
                } else {
                    Predicate::Any(list)
                })
            }
            Some(Token::Ident("not", false)) => {
                self.next()?;
                self.expect(Token::Open)?;
                let inner = self.predicate()?;
                if self.source {
                    self.take(Token::Comma)?;
                }
                self.expect(Token::Close)?;
                Ok(Predicate::Not(Box::new(inner)))
            }
            Some(_) => self.option(),
            None => Err(self.error(ErrorKind::End("a predicate"), self.end..self.end)),
        }
    }

    /// `name` or `name = "value"`. The names `true` and `false`, also raw, are literals, as in Cargo.
    fn option(&mut self) -> Result<Predicate, Error> {
        let name = match self.next()? {
            Some((Token::Ident(name, _), _)) => name,
            Some((found, span)) => {
                let kind = ErrorKind::Token {
                    expected: "a name",
                    found: found.describe(),
                };
                return Err(self.error(kind, span));
            }
            None => return Err(self.error(ErrorKind::End("a name"), self.end..self.end)),
        };
        if !self.take(Token::Equals)? {
            return Ok(match name {
                "true" => Predicate::Literal(true),
                "false" => Predicate::Literal(false),
                name => Predicate::Option(name.to_owned(), None),
            });
        }
        match self.next()? {
            Some((Token::String(value), _)) => Ok(Predicate::Option(name.to_owned(), Some(value.to_owned()))),
            Some((found, span)) => {
                let kind = ErrorKind::Token {
                    expected: "a string",
                    found: found.describe(),
                };
                Err(self.error(kind, span))
            }
            None => Err(self.error(ErrorKind::End("a string"), self.end..self.end)),
        }
    }
}

impl Condition {
    /// Whether it holds on the target `target`. `fact` answers each option: true, false, or `None` when it is
    /// unknown. Unknown options make the answer `None` only where they decide it (three-valued logic).
    pub fn holds(&self, target: &str, fact: &impl Fn(&str, Option<&str>) -> Option<bool>) -> Option<bool> {
        match self {
            Self::Cfg(predicate) => predicate.holds(fact),
            Self::Target(name) => Some(name == target),
        }
    }

    /// Whether it holds on no target: a predicate that is false whatever the facts, such as `cfg(any())`.
    #[must_use]
    pub fn never(&self) -> bool {
        matches!(self, Self::Cfg(predicate) if predicate.holds(&|_, _| None) == Some(false))
    }

    /// The bytes that its strings, lists, and boxes own.
    #[must_use]
    pub fn allocated(&self) -> usize {
        match self {
            Self::Cfg(predicate) => predicate.allocated(),
            Self::Target(name) => name.capacity(),
        }
    }

    /// The condition with each build name that [`build_default`] answers as that literal.
    #[must_use]
    pub fn with_defaults(&self) -> Self {
        let mut condition = self.clone();
        if let Self::Cfg(predicate) = &mut condition {
            predicate.substitute(build_default);
        }
        condition
    }
}

/// Whether build cfg `name` or `name = "value"` holds without flags across targets. `debug_assertions`,
/// `overflow_checks`, `ub_checks`, and `fmt_debug = "full"` hold. Other build cfgs are absent. `None` for a name that
/// is not a build name, and for `panic` and `relocation_model`, which differ by target.
#[must_use]
pub fn build_default(name: &str, value: Option<&str>) -> Option<bool> {
    if class(name) != Class::Build || matches!(name, "panic" | "relocation_model") {
        return None;
    }
    Some(matches!(
        (name, value),
        ("debug_assertions" | "overflow_checks" | "ub_checks", None) | ("fmt_debug", Some("full"))
    ))
}

impl Predicate {
    /// Replace only the options that have a fixed value in this context.
    pub(crate) fn substitute(&mut self, value: fn(&str, Option<&str>) -> Option<bool>) {
        match self {
            Self::Option(name, argument) => {
                if let Some(holds) = value(name, argument.as_deref()) {
                    *self = Self::Literal(holds);
                }
            }
            Self::All(list) | Self::Any(list) => {
                for item in list {
                    item.substitute(value);
                }
            }
            Self::Not(inner) => inner.substitute(value),
            Self::Literal(_) => {}
        }
    }

    /// Calls `visit` with the name and value of each option, in order.
    pub fn options<'p>(&'p self, visit: &mut impl FnMut(&'p str, Option<&'p str>)) {
        match self {
            Self::Option(name, value) => visit(name, value.as_deref()),
            Self::All(list) | Self::Any(list) => list.iter().for_each(|item| item.options(visit)),
            Self::Not(inner) => inner.options(visit),
            Self::Literal(_) => {}
        }
    }

    fn holds(&self, fact: &impl Fn(&str, Option<&str>) -> Option<bool>) -> Option<bool> {
        // `all` is false once an item is false, and `any` is true once an item is true. Otherwise an unknown item
        // leaves the answer unknown.
        let decide = |list: &[Self], decisive: bool| {
            let mut answer = Some(!decisive);
            for item in list {
                match item.holds(fact) {
                    Some(holds) if holds == decisive => return Some(decisive),
                    Some(_) => {}
                    None => answer = None,
                }
            }
            answer
        };
        match self {
            Self::Option(name, value) => fact(name, value.as_deref()),
            Self::All(list) => decide(list, false),
            Self::Any(list) => decide(list, true),
            Self::Not(inner) => inner.holds(fact).map(|holds| !holds),
            Self::Literal(value) => Some(*value),
        }
    }

    fn allocated(&self) -> usize {
        match self {
            Self::Option(name, value) => name.capacity() + value.as_ref().map_or(0, String::capacity),
            Self::All(list) | Self::Any(list) => {
                list.capacity() * size_of::<Self>() + list.iter().map(Self::allocated).sum::<usize>()
            }
            Self::Not(inner) => size_of::<Self>() + inner.allocated(),
            Self::Literal(_) => 0,
        }
    }
}

impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cfg(predicate) => write!(f, "cfg({predicate})"),
            Self::Target(name) => f.write_str(name),
        }
    }
}

impl fmt::Display for Predicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |f: &mut fmt::Formatter<'_>, name: &str, list: &[Self]| {
            write!(f, "{name}(")?;
            for (index, item) in list.iter().enumerate() {
                if index > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{item}")?;
            }
            f.write_str(")")
        };
        match self {
            Self::Option(name, value) => {
                // These names read as operators unless they are raw.
                if matches!(name.as_str(), "all" | "any" | "not") {
                    f.write_str("r#")?;
                }
                f.write_str(name)?;
                match value {
                    Some(value) => write!(f, " = \"{value}\""),
                    None => Ok(()),
                }
            }
            Self::All(items) => list(f, "all", items),
            Self::Any(items) => list(f, "any", items),
            Self::Not(inner) => write!(f, "not({inner})"),
            Self::Literal(value) => write!(f, "{value}"),
        }
    }
}

/// What a cfg name describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// A fact of the target platform, which a platform condition can test.
    Platform,
    /// A fact of a build: a profile, a mode, or a tool sets it.
    Build,
    /// A name that rustc does not define. A package declares it in `[cfg]`.
    Custom,
}

/// The names that rustc defines and that describe a build, not a platform.
const BUILD: &[&str] = &[
    "feature",
    "test",
    "debug_assertions",
    "overflow_checks",
    "ub_checks",
    "fmt_debug",
    "contract_checks",
    "panic",
    "relocation_model",
    "sanitize",
    "proc_macro",
    "doc",
    "doctest",
    "miri",
    "clippy",
    "rustfmt",
    "rust_analyzer",
];

/// The class of the cfg `name`.
#[must_use]
pub fn class(name: &str) -> Class {
    if name.starts_with("target_") || name == "unix" || name == "windows" {
        Class::Platform
    } else if BUILD.contains(&name) || name.starts_with("sanitizer_cfi_") {
        Class::Build
    } else {
        Class::Custom
    }
}

/// The name and the value of a `--cfg` of rustc, such as `simd` and `backend="serial"`. `None` for another form, also
/// with a space or an escape.
pub(crate) fn setting(text: &str) -> Option<(&str, Option<&str>)> {
    let (name, value) = match text.split_once('=') {
        Some((name, value)) => (name, Some(value.strip_prefix('"')?.strip_suffix('"')?)),
        None => (text, None),
    };
    let identifier = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (identifier && value.is_none_or(|value| !value.contains(['"', '\\']))).then_some((name, value))
}

/// The entry of `[cfg]` that declares the cfg `name` with `value`.
pub(crate) fn declaration((name, value): (&str, Option<&str>)) -> String {
    format!("{name} = {}", crate::format::toml::string_array(value))
}

/// Whether a package can declare this name in `[cfg]`. Values extend the checks of rustc.
/// The package features supply the values of `feature`.
pub(crate) fn declarable(name: &str, valued: bool) -> bool {
    name != "feature" && (valued || class(name) == Class::Custom)
}

#[cfg(test)]
mod tests;
