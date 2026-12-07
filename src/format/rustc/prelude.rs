//! The crate prelude of a Rust source file (the Rust Reference, "Crates and source files" and "Lexical structure"): an
//! optional byte order mark and shebang line, then white space, comments, and inner attributes up to the first other
//! token. subrosa reads it only to name each source attribute of the lint that it owns. The same lexer
//! finds where a source can name a crate, so code that no compile reads can keep a dependency. It also reads the tests
//! of a test crate that `sr import` converts from trybuild.

use super::OWNED;

/// Each inner attribute of the crate prelude of `source` that names `unused_crate_dependencies`, with each run of white
/// space as one space. The scan ends at the first other token and at a lexical error, so an attribute after the first
/// item or in a module is not in it. A name in a comment or a literal does not count. A name after `::` is the lint of a
/// tool, so it does not count either.
#[must_use]
pub fn owned_attributes(source: &str) -> Vec<String> {
    (attributes(source).into_iter())
        .filter(|(_, owned, _)| *owned)
        .map(|(text, ..)| text)
        .collect()
}

/// The first inner attribute of the crate prelude of `source` whose path is `feature`, such as `#![feature(test)]`. Only
/// a nightly compiler reads it. A `feature` inside `cfg_attr` holds only under its condition, so it does not count.
#[must_use]
pub fn unstable_feature(source: &str) -> Option<String> {
    (attributes(source).into_iter()).find_map(|(text, _, path)| (path == Some("feature")).then_some(text))
}

/// Each inner attribute of the crate prelude of `source`, with each run of white space as one space, whether it names
/// the owned lint outside the path of a tool, and the first name of its path. The scan ends at the first other token
/// and at a lexical error.
fn attributes(source: &str) -> Vec<(String, bool, Option<&str>)> {
    let mut scan = Scan { source, at: 0 };
    scan.eat('\u{feff}');
    if scan.rest().starts_with("#!") && scan.opened().is_none() {
        scan.line();
    }
    let mut found = Vec::new();
    while scan.trivia() {
        let start = scan.at;
        let Some(inside) = scan.opened() else {
            break;
        };
        scan = inside;
        let Some((owned, path)) = scan.tree() else {
            break;
        };
        let text = source.get(start..scan.at).unwrap_or_default();
        found.push((text.split_whitespace().collect::<Vec<_>>().join(" "), owned, path));
    }
    found
}

/// The first line of `source` where each of `names` can name a crate (the Rust Reference, "Paths", "Use declarations",
/// and "Extern crate declarations"): before `::`, after `extern crate`, or in a `use` declaration. A raw name `r#name`
/// counts as `name`. A name in a comment or a literal does not count. The scan ends at a lexical error. `None` for a
/// name that no such place holds.
#[must_use]
pub fn crate_lines(source: &str, names: &[String]) -> Vec<Option<usize>> {
    let (mut lines, newlines) = (vec![None; names.len()], Newlines::of(source));
    let mut scan = Scan { source, at: 0 };
    // Whether the last token is the keyword `crate`, and whether a `use` declaration is open. `use<…>` captures
    // lifetimes, so it opens none.
    let (mut after_crate, mut using) = (false, false);
    while scan.trivia() {
        let Some(next) = scan.peek() else {
            break;
        };
        let (start, extern_crate) = (scan.at, std::mem::take(&mut after_crate));
        let word = match next {
            '"' => {
                scan.bump();
                scan.quoted().map(|()| None)
            }
            '\'' => scan.quote().map(|()| None),
            next if starts(next) => scan.name(),
            _ => {
                scan.bump();
                using &= next != ';';
                Some(None)
            }
        };
        let Some(word) = word else {
            break;
        };
        let Some(word) = word else {
            continue;
        };
        let mut ahead = scan;
        let trivia = ahead.trivia();
        match word {
            "crate" => after_crate = true,
            "use" => using = trivia && ahead.peek() != Some('<'),
            _ => {}
        }
        let path = trivia && ahead.rest().starts_with("::");
        if let Some(at) = names.iter().position(|name| name == word)
            && lines[at].is_none()
            && (path || extern_crate || using)
        {
            lines[at] = Some(newlines.line(start));
        }
    }
    lines
}

/// A test crate source, as `sr import` and the check of `replaces` read it for its trybuild tests: its top
/// level, and each module that it holds inline.
#[derive(Debug, PartialEq, Eq)]
pub struct TestSource {
    /// Each inner attribute of the crate, with each run of white space as one space.
    pub inner: Vec<String>,
    /// Each function with `#[test]`, in order.
    pub tests: Vec<TestFn>,
    /// The line of the first item that can hold a test that is not in `tests`: a module of another file, a macro call,
    /// or an item that is no test with an attribute that can make one, such as `#[tokio::test]`.
    pub more: Option<usize>,
    /// The line of the first item that is no test and names `trybuild`, such as a helper, a `use`, or a function with
    /// `#[rustversion::attr(nightly, test)]`.
    pub trybuild: Option<usize>,
}

/// A function with `#[test]` at the top level of a source, or in a module that the source holds inline.
#[derive(Debug, PartialEq, Eq)]
pub struct TestFn {
    /// Its name after the path of its modules, as libtest lists it: `tests::ui`.
    pub name: String,
    /// The line of its `fn`.
    pub line: usize,
    /// Each attribute of each module that holds it, outermost first. The outer attributes of a module come before its
    /// inner ones, each with each run of white space as one space.
    pub modules: Vec<String>,
    /// Each outer attribute but `#[test]`, with each run of white space as one space.
    pub attributes: Vec<String>,
    /// Whether its body names `trybuild`.
    pub trybuild: bool,
    /// Each call of `trybuild::TestCases` in its body, else the line of the first statement of another form.
    pub calls: Result<Vec<TrybuildCall>, usize>,
}

/// A call `<t>.compile_fail("…")` or `<t>.pass("…")` of a test, with a string that holds no escape.
#[derive(Debug, PartialEq, Eq)]
pub struct TrybuildCall {
    /// Whether it is `pass`, else `compile_fail`.
    pub pass: bool,
    /// The text of its string.
    pub path: String,
    /// Each outer attribute of its statement, with each run of white space as one space.
    pub attributes: Vec<String>,
    /// The line where its statement starts.
    pub line: usize,
}

/// The top level of the test crate source `source`, and each module that it holds inline. `None` at
/// a lexical error, at a delimiter that does not close in kind, and at a module that does not close.
#[must_use]
pub fn test_source(source: &str) -> Option<TestSource> {
    let (tokens, newlines) = (tokens(source)?, Newlines::of(source));
    let mut read = TestSource {
        inner: Vec::new(),
        tests: Vec::new(),
        more: None,
        trybuild: None,
    };
    let trybuild = |tokens: &[(Token<'_>, usize)]| tokens.iter().any(|&(token, _)| token == Token::Name("trybuild"));
    // Each inline module that holds the item at `at`, outermost first: its name and its attributes. Each item in it closes
    // its own delimiters, so the first `}` that starts an item closes the module.
    let mut modules: Vec<(&str, Vec<String>)> = Vec::new();
    // The line of the first outer attribute of the next item that can make a test of it.
    let (mut attributes, mut made, mut at) = (Vec::new(), None, 0);
    while at < tokens.len() {
        if tokens[at].0 == Token::Mark('}') && modules.pop().is_some() {
            attributes.clear();
            made = None;
            at += 1;
            continue;
        }
        if let Some((end, inner)) = attribute(&tokens, at) {
            let text = shown(source, &tokens, at, end);
            match (inner, modules.last_mut()) {
                (true, Some((_, held))) => held.push(text),
                (true, None) => read.inner.push(text),
                (false, _) => {
                    if !inert(&tokens[at + 2..end]) {
                        made.get_or_insert_with(|| newlines.line(tokens[at].1));
                    }
                    attributes.push(text);
                }
            }
            at = end + 1;
            continue;
        }
        // A visibility and the qualifiers of a function come before `fn`.
        let mut item = at;
        loop {
            match tokens.get(item).map(|&(token, _)| token) {
                Some(Token::Name("pub")) if tokens.get(item + 1).map(|&(token, _)| token) == Some(Token::Mark('(')) => {
                    item = closed(&tokens, item + 1)? + 1;
                }
                Some(Token::Name("pub" | "async" | "const" | "unsafe" | "extern") | Token::Text(_)) => item += 1,
                _ => break,
            }
        }
        let (attributes, made) = (std::mem::take(&mut attributes), made.take());
        if let Some([(Token::Name("fn"), _), (Token::Name(name), _), (Token::Mark('('), _)]) =
            tokens.get(item..item + 3)
        {
            // The body is the first brace after the parameters outside each other delimiter.
            let mut look = closed(&tokens, item + 2)? + 1;
            loop {
                match tokens.get(look).map(|&(token, _)| token) {
                    Some(Token::Mark('(' | '[')) => look = closed(&tokens, look)? + 1,
                    Some(Token::Mark('{' | ';')) | None => break,
                    Some(_) => look += 1,
                }
            }
            let end = match tokens.get(look) {
                Some((Token::Mark('{'), _)) => closed(&tokens, look)?,
                _ => look,
            };
            if attributes.iter().any(|attribute| attribute == "#[test]") {
                let body = tokens.get(look + 1..end).unwrap_or_default();
                let at = newlines.line(tokens[item].1);
                let path: Vec<&str> = modules.iter().map(|&(module, _)| module).chain([*name]).collect();
                read.tests.push(TestFn {
                    name: path.join("::"),
                    line: at,
                    modules: (modules.iter()).flat_map(|(_, held)| held.iter().cloned()).collect(),
                    attributes: attributes
                        .into_iter()
                        .filter(|attribute| attribute != "#[test]")
                        .collect(),
                    trybuild: trybuild(body),
                    calls: calls((source, &newlines), body, at),
                });
            } else {
                read.more = read.more.or(made);
                if trybuild(tokens.get(at..=end).unwrap_or_default()) {
                    read.trybuild.get_or_insert_with(|| newlines.line(tokens[at].1));
                }
            }
            at = end + 1;
            continue;
        }
        read.more = read.more.or(made);
        if let Some([(Token::Name("mod"), _), (Token::Name(name), _), (Token::Mark('{'), _)]) =
            tokens.get(item..item + 3)
        {
            modules.push((*name, attributes));
            at = item + 3;
            continue;
        }
        if let Some(&(Token::Name("mod"), offset)) = tokens.get(item) {
            read.more.get_or_insert_with(|| newlines.line(offset));
        }
        // Another item ends at a `;` or after a brace outside each other delimiter, and before the `}` of its module.
        loop {
            match tokens.get(item).map(|&(token, _)| token) {
                Some(Token::Mark('(' | '[')) => item = closed(&tokens, item)? + 1,
                Some(Token::Mark('{')) => {
                    item = closed(&tokens, item)? + 1;
                    break;
                }
                Some(Token::Mark('}')) => break,
                Some(Token::Mark(';')) => {
                    item += 1;
                    break;
                }
                Some(Token::Name(_)) if tokens.get(item + 1).map(|&(token, _)| token) == Some(Token::Mark('!')) => {
                    read.more.get_or_insert_with(|| newlines.line(tokens[item].1));
                    item += 1;
                }
                Some(_) => item += 1,
                None => break,
            }
        }
        if trybuild(tokens.get(at..item).unwrap_or_default()) {
            read.trybuild.get_or_insert_with(|| newlines.line(tokens[at].1));
        }
        at = item.max(at + 1);
    }
    modules.is_empty().then_some(read)
}

/// The calls of trybuild in the statements `body` of a test: `let <t> = trybuild::TestCases::new();`, then each call
/// `<t>.compile_fail("…");` or `<t>.pass("…");` after its outer attributes, then an optional `drop(<t>);`. Else the
/// line of the first statement of another form, or the line `fallback` of the test for an empty body.
fn calls(
    (source, newlines): (&str, &Newlines),
    body: &[(Token<'_>, usize)],
    fallback: usize,
) -> Result<Vec<TrybuildCall>, usize> {
    use Token::{Mark, Name};
    let other = |at: usize| body.get(at).map_or(fallback, |&(_, offset)| newlines.line(offset));
    let holds = |at: usize, wanted: &[Token<'_>]| {
        body.get(at..at + wanted.len())
            .is_some_and(|found| found.iter().map(|&(token, _)| token).eq(wanted.iter().copied()))
    };
    let Some([(Name("let"), _), (Name(cases), _), (Mark('='), _)]) = body.get(..3) else {
        return Err(other(0));
    };
    let mut at = if holds(3, &[Mark(':'), Mark(':')]) { 5 } else { 3 };
    let new = [
        Name("trybuild"),
        Mark(':'),
        Mark(':'),
        Name("TestCases"),
        Mark(':'),
        Mark(':'),
        Name("new"),
        Mark('('),
        Mark(')'),
        Mark(';'),
    ];
    if !holds(at, &new) {
        return Err(other(0));
    }
    at += new.len();
    let mut calls = Vec::new();
    loop {
        let start = at;
        let mut attributes = Vec::new();
        while let Some((end, false)) = attribute(body, at) {
            attributes.push(shown(source, body, at, end));
            at = end + 1;
        }
        let rest = body.get(at..).unwrap_or_default();
        match rest {
            [] if attributes.is_empty() => return Ok(calls),
            [
                (Name("drop"), _),
                (Mark('('), _),
                (Name(dropped), _),
                (Mark(')'), _),
                (Mark(';'), _),
            ] if dropped == cases && attributes.is_empty() => {
                return Ok(calls);
            }
            [
                (Name(called), _),
                (Mark('.'), _),
                (Name(method @ ("compile_fail" | "pass")), _),
                (Mark('('), _),
                (Token::Text(path), _),
                (Mark(')'), _),
                (Mark(';'), _),
                ..,
            ] if called == cases => {
                calls.push(TrybuildCall {
                    pass: *method == "pass",
                    path: (*path).to_owned(),
                    attributes,
                    line: newlines.line(body[start].1),
                });
                at += 7;
            }
            _ => return Err(other(start)),
        }
    }
}

/// The end of the attribute that starts at `at` in `tokens`, at its `]`, and whether it is an inner one: `#`, an
/// optional `!`, then a bracketed tree. `None` for no attribute there.
fn attribute(tokens: &[(Token<'_>, usize)], at: usize) -> Option<(usize, bool)> {
    let (first, second) = (tokens.get(at)?.0, tokens.get(at + 1).map(|&(token, _)| token));
    let inner = second == Some(Token::Mark('!'));
    let open = at + 1 + usize::from(inner);
    (first == Token::Mark('#') && tokens.get(open)?.0 == Token::Mark('['))
        .then(|| closed(tokens, open))
        .flatten()
        .map(|end| (end, inner))
}

/// The built-in attributes that apply no macro, so they make no test of their item (the Rust Reference, "Built-in
/// attributes index").
const INERT: [&str; 12] = [
    "allow",
    "cfg",
    "deny",
    "doc",
    "expect",
    "forbid",
    "ignore",
    "inline",
    "must_use",
    "should_panic",
    "track_caller",
    "warn",
];

/// Whether the outer attribute `tree`, the tokens between its brackets, makes no test of its item: a built-in attribute
/// of [`INERT`], an attribute of the tool `clippy` or `rustfmt`, a gate of rustversion, or a `cfg_attr` or an `attr` of
/// rustversion whose each applied attribute makes none. Another attribute, such as `tokio::test` or `cfg_attr(…, test)`,
/// can make a test. A list of the attributes to read replaces recursion, so a deep nesting needs no stack.
fn inert(tree: &[(Token<'_>, usize)]) -> bool {
    use Token::{Mark, Name};
    let path = |rest: &[(Token<'_>, usize)]| matches!(rest, [(Mark(':'), _), (Mark(':'), _), ..]);
    let mut unread = vec![tree];
    while let Some(tree) = unread.pop() {
        match tree {
            // An attribute takes each delimiter (the Rust Reference, Attributes).
            [
                (Name("cfg_attr"), _),
                (Mark('(' | '[' | '{'), _),
                inside @ ..,
                (Mark(')' | ']' | '}'), _),
            ]
            | [
                (Name("rustversion"), _),
                (Mark(':'), _),
                (Mark(':'), _),
                (Name("attr"), _),
                (Mark('(' | '[' | '{'), _),
                inside @ ..,
                (Mark(')' | ']' | '}'), _),
            ] => {
                // The condition, then each applied attribute, at each comma outside each other delimiter.
                let (mut depth, mut start, mut parts) = (0_usize, 0, Vec::new());
                for (at, &(token, _)) in inside.iter().enumerate() {
                    match token {
                        Mark('(' | '[' | '{') => depth += 1,
                        Mark(')' | ']' | '}') => depth = depth.saturating_sub(1),
                        Mark(',') if depth == 0 => {
                            parts.push(&inside[start..at]);
                            start = at + 1;
                        }
                        _ => {}
                    }
                }
                parts.push(&inside[start..]);
                unread.extend(parts.into_iter().skip(1).filter(|part| !part.is_empty()));
            }
            [(Name("clippy" | "rustfmt" | "rustversion"), _), rest @ ..] if path(rest) => {}
            [(Name(name), _), rest @ ..] if INERT.contains(name) && !path(rest) => {}
            _ => return false,
        }
    }
    true
}

/// The index of the token that closes the delimiter at `open` in `tokens`. `None` when none closes it in kind.
fn closed(tokens: &[(Token<'_>, usize)], open: usize) -> Option<usize> {
    let mut closers = Vec::new();
    for (at, &(token, _)) in tokens.iter().enumerate().skip(open) {
        match token {
            Token::Mark('(') => closers.push(')'),
            Token::Mark('[') => closers.push(']'),
            Token::Mark('{') => closers.push('}'),
            Token::Mark(close @ (')' | ']' | '}')) => {
                if closers.pop() != Some(close) {
                    return None;
                }
                if closers.is_empty() {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// The text of `source` from the token at `from` in `tokens` to the one-byte token at `to`, with each run of white
/// space as one space.
fn shown(source: &str, tokens: &[(Token<'_>, usize)], from: usize, to: usize) -> String {
    let text = source.get(tokens[from].1..=tokens[to].1).unwrap_or_default();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The offset of each line end of a source, which gives the line of a byte with no scan of the text before it.
struct Newlines(Vec<usize>);

impl Newlines {
    fn of(source: &str) -> Self {
        Self(source.match_indices('\n').map(|(at, _)| at).collect())
    }

    /// The line of the byte at `at`.
    fn line(&self, at: usize) -> usize {
        self.0.partition_point(|&end| end < at) + 1
    }
}

/// Each token of `source`, with the byte where it starts. `None` at a lexical error.
#[must_use]
pub fn tokens(source: &str) -> Option<Vec<(Token<'_>, usize)>> {
    let mut scan = Scan { source, at: 0 };
    let mut tokens = Vec::new();
    while let Some(token) = scan.token()? {
        tokens.push(token);
    }
    Some(tokens)
}

/// A token of a source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token<'a> {
    /// A name or a keyword.
    Name(&'a str),
    /// A string with no escape: its text between its quotes.
    Text(&'a str),
    /// Another literal, a lifetime, or a label: its text in the source.
    Literal(&'a str),
    /// Another character: a delimiter or a punctuation character.
    Mark(char),
}

/// A place in a source. Each step moves over one whole character, so `at` is always a character boundary.
#[derive(Clone, Copy)]
struct Scan<'a> {
    source: &'a str,
    at: usize,
}

impl<'a> Scan<'a> {
    fn rest(&self) -> &'a str {
        self.source.get(self.at..).unwrap_or_default()
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    /// The character after the next one.
    fn second(&self) -> Option<char> {
        self.rest().chars().nth(1)
    }

    fn bump(&mut self) -> Option<char> {
        let char = self.peek()?;
        self.at += char.len_utf8();
        Some(char)
    }

    fn eat(&mut self, wanted: char) -> bool {
        let next = self.peek() == Some(wanted);
        if next {
            self.bump();
        }
        next
    }

    /// Moves past the end of the line.
    fn line(&mut self) {
        while self.bump().is_some_and(|char| char != '\n') {}
    }

    /// The next token and the byte where it starts, `Some(None)` at the end, and `None` at a lexical error.
    fn token(&mut self) -> Option<Option<(Token<'a>, usize)>> {
        if !self.trivia() {
            return None;
        }
        let start = self.at;
        let Some(next) = self.peek() else {
            return Some(None);
        };
        let literal = |scan: &Self| Token::Literal(scan.source.get(start..scan.at).unwrap_or_default());
        let token = match next {
            '"' => {
                self.bump();
                self.quoted()?;
                let text = self.source.get(start + 1..self.at - 1).unwrap_or_default();
                if text.contains('\\') {
                    literal(self)
                } else {
                    Token::Text(text)
                }
            }
            '\'' => {
                self.quote()?;
                literal(self)
            }
            next if starts(next) => match self.name()? {
                Some(name) => Token::Name(name),
                None => literal(self),
            },
            next => {
                self.bump();
                Token::Mark(next)
            }
        };
        Some(Some((token, start)))
    }

    /// Moves past white space and comments. `false` at a block comment with no end.
    fn trivia(&mut self) -> bool {
        loop {
            match (self.peek(), self.second()) {
                (Some(char), _) if white(char) => {
                    self.bump();
                }
                (Some('/'), Some('/')) => self.line(),
                (Some('/'), Some('*')) => {
                    if !self.block() {
                        return false;
                    }
                }
                _ => return true,
            }
        }
    }

    /// Moves past a block comment, which can hold other block comments. `false` when it has no end.
    fn block(&mut self) -> bool {
        self.at += 2;
        let mut depth = 1usize;
        while depth > 0 {
            match (self.bump(), self.peek()) {
                (None, _) => return false,
                (Some('/'), Some('*')) => {
                    self.bump();
                    depth += 1;
                }
                (Some('*'), Some('/')) => {
                    self.bump();
                    depth -= 1;
                }
                _ => {}
            }
        }
        true
    }

    /// The scan after `#`, `!`, and `[` at this place, with white space and comments between them: the start of an inner
    /// attribute.
    fn opened(&self) -> Option<Self> {
        let mut scan = *self;
        (scan.eat('#') && scan.trivia() && scan.eat('!') && scan.trivia() && scan.eat('[')).then_some(scan)
    }

    /// Moves past the rest of an attribute, to the `]` that closes its `[`. Whether a name of it outside each literal
    /// and comment is the owned lint, and the name that starts it. `None` at a lexical error or at the end of the source.
    /// Each delimiter closes with its own kind, so another closing delimiter is a lexical error.
    fn tree(&mut self) -> Option<(bool, Option<&'a str>)> {
        let (mut closers, mut owned, mut path) = (vec![']'], false, false);
        let (mut first, mut started) = (None, false);
        loop {
            if !self.trivia() {
                return None;
            }
            let next = self.peek()?;
            let tool = std::mem::take(&mut path);
            let starts_path = !std::mem::replace(&mut started, true);
            match next {
                '(' | '[' | '{' => {
                    self.bump();
                    closers.push(match next {
                        '(' => ')',
                        '[' => ']',
                        _ => '}',
                    });
                }
                ')' | ']' | '}' => {
                    self.bump();
                    if closers.pop() != Some(next) {
                        return None;
                    }
                    if closers.is_empty() {
                        return Some((owned, first));
                    }
                }
                '"' => {
                    self.bump();
                    self.quoted()?;
                }
                '\'' => self.quote()?,
                ':' if self.second() == Some(':') => {
                    self.at += 2;
                    path = true;
                }
                next if starts(next) => {
                    let name = self.name()?;
                    owned |= name.is_some_and(|name| name == OWNED && !tool);
                    if starts_path {
                        first = name;
                    }
                }
                _ => {
                    self.bump();
                }
            }
        }
    }

    /// Moves past a name, or past a literal whose prefix is a name, such as `r"…"`, `b"…"`, or `b'…'`. The name, also of
    /// a raw name `r#name`, or `None` for a literal. `None` at a lexical error.
    fn name(&mut self) -> Option<Option<&'a str>> {
        let name = self.word();
        match (name, self.peek()) {
            ("r" | "br" | "cr", Some('"' | '#')) => self.raw(name),
            ("b" | "c", Some('"')) => {
                self.bump();
                self.quoted().map(|()| None)
            }
            ("b", Some('\'')) => self.quote().map(|()| None),
            _ => Some(Some(name)),
        }
    }

    /// Moves past a name.
    fn word(&mut self) -> &'a str {
        let start = self.at;
        while self.peek().is_some_and(|char| char == '_' || char.is_alphanumeric()) {
            self.bump();
        }
        self.source.get(start..self.at).unwrap_or_default()
    }

    /// Moves past the rest of a string after its opening quote. A backslash escapes the next character.
    fn quoted(&mut self) -> Option<()> {
        loop {
            match self.bump()? {
                '\\' => {
                    self.bump()?;
                }
                '"' => return Some(()),
                _ => {}
            }
        }
    }

    /// Moves past a character literal, or past a lifetime or a label, which has no closing quote.
    fn quote(&mut self) -> Option<()> {
        self.bump();
        match (self.peek()?, self.second()) {
            ('\\', _) => {
                self.bump();
                self.bump()?;
                while self.peek()? != '\'' {
                    self.bump();
                }
                self.bump();
            }
            (_, Some('\'')) => {
                self.bump();
                self.bump();
            }
            (next, _) if starts(next) => {
                self.word();
            }
            _ => return None,
        }
        Some(())
    }

    /// Moves past a raw string after its prefix `prefix`, or past a raw name `r#name`. That name, or `None` for a string.
    fn raw(&mut self, prefix: &str) -> Option<Option<&'a str>> {
        let hashes = self.rest().len() - self.rest().trim_start_matches('#').len();
        self.at += hashes;
        if self.eat('"') {
            let close = format!("\"{}", "#".repeat(hashes));
            self.at += self.rest().find(&close)? + close.len();
            return Some(None);
        }
        match (prefix, hashes, self.peek()) {
            ("r", 1, Some(next)) if starts(next) => Some(Some(self.word())),
            _ => None,
        }
    }
}

/// White space of the Rust grammar (`Pattern_White_Space`).
fn white(char: char) -> bool {
    matches!(
        char,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{85}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}'
    )
}

/// Whether a name can start with `char`. The alphabetic class stands for `XID_Start`.
fn starts(char: char) -> bool {
    char == '_' || char.is_alphabetic()
}
