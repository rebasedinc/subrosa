//! The crate prelude of a Rust source file (the Rust Reference, "Crates and source files" and "Lexical structure"): an
//! optional byte order mark and shebang line, then white space, comments, and inner attributes up to the first other
//! token. Subrosa reads the lint attributes and the first direct feature attribute together. The tokens of
//! `rsc_syntax` also show where a source can name a crate, so code that no compile reads can keep a dependency. They
//! show the tests of a test crate that `sr import` converts from trybuild, and the comments that an edit keeps.

use rsc_syntax::{Kind, Token, is_identifier_start, lex};

use super::OWNED;
use crate::project::{Edition, syntax};

/// The tokens of `source`, one at a time, as [`tokens`] gives them. `None` at a lexical error.
fn lexed(source: &str, edition: Edition) -> impl Iterator<Item = Option<(&str, usize)>> {
    lex(source.as_bytes(), syntax(edition)).filter_map(|Token { range, kind, error }| {
        let start = range.start;
        let text = match kind {
            _ if error.is_some() => None,
            Kind::Bom | Kind::Shebang | Kind::Frontmatter | Kind::Whitespace => return None,
            Kind::LineComment(_) | Kind::BlockComment(_) => return None,
            Kind::RawIdent => source.get(start + 2..range.end),
            _ => source.get(range),
        };
        Some(text.map(|text| (text, start)))
    })
}

/// Each token of `source`: its text, and the byte where it starts. White space and comments are no tokens, and a raw name
/// `r#name` has the text `name`. `None` at a lexical error.
#[must_use]
pub fn tokens(source: &str, edition: Edition) -> Option<Vec<(&str, usize)>> {
    lexed(source, edition).collect()
}

/// Each inner attribute that names `unused_crate_dependencies` and the first direct `#![feature(...)]`.
/// Ignore names in comments and literals, tool lints after `::` and conditional features inside `cfg_attr`.
/// Stop at the first item or lexical error. Show each run of white space as one space.
#[must_use]
pub fn crate_prelude(source: &str, edition: Edition) -> (Vec<String>, Option<String>) {
    // The scan reads no more than the attributes: outside each delimiter, another token starts the first item.
    let mut depth = 0_usize;
    let tokens: Vec<_> = lexed(source, edition)
        .map_while(|token| token)
        .take_while(|&(token, _)| {
            match token {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth > 0 || matches!(token, "#" | "!" | "]")
        })
        .collect();
    let (mut lints, mut feature, mut at) = (Vec::new(), None, 0);
    while let Some((end, true)) = attribute(&tokens, at) {
        if (tokens[at + 2..end].array_windows()).any(|&[(before, _), (name, _)]| name == OWNED && before != ":") {
            lints.push(shown(source, &tokens, at, end));
        }
        if feature.is_none() && tokens[at + 3].0 == "feature" {
            feature = Some(shown(source, &tokens, at, end));
        }
        at = end + 1;
    }
    (lints, feature)
}

/// The first line of `source` where each of `names` can name a crate (the Rust Reference, "Paths", "Use declarations",
/// and "Extern crate declarations"): before `::`, after `extern crate`, or in a `use` declaration. A raw name `r#name`
/// counts as `name`. A name in a comment or a literal does not count. The scan ends at a lexical error. `None` for a
/// name that no such place holds.
#[must_use]
pub fn crate_lines(source: &str, edition: Edition, names: &[String]) -> Vec<Option<usize>> {
    let (mut lines, newlines) = (vec![None; names.len()], Newlines::of(source));
    let mut tokens = lexed(source, edition).map_while(|token| token).peekable();
    // Whether the last token is the keyword `crate`, and whether a `use` declaration is open. `use<…>` captures
    // lifetimes, so it opens none.
    let (mut after_crate, mut using) = (false, false);
    while let Some((token, start)) = tokens.next() {
        let ahead = (tokens.peek().and_then(|&(_, next)| source.get(next..))).unwrap_or_default();
        let extern_crate = std::mem::replace(&mut after_crate, token == "crate");
        match token {
            "use" => using = !ahead.starts_with('<'),
            ";" => using = false,
            _ => {}
        }
        if let Some(at) = names.iter().position(|name| name == token)
            && lines[at].is_none()
            && (ahead.starts_with("::") || extern_crate || using)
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
pub fn test_source(source: &str, edition: Edition) -> Option<TestSource> {
    let (tokens, newlines) = (tokens(source, edition)?, Newlines::of(source));
    let mut read = TestSource {
        inner: Vec::new(),
        tests: Vec::new(),
        more: None,
        trybuild: None,
    };
    let trybuild = |tokens: &[(&str, usize)]| tokens.iter().any(|&(token, _)| token == "trybuild");
    // Each inline module that holds the item at `at`, outermost first: its name and its attributes. Each item in it closes
    // its own delimiters, so the first `}` that starts an item closes the module.
    let mut modules: Vec<(&str, Vec<String>)> = Vec::new();
    // The line of the first outer attribute of the next item that can make a test of it.
    let (mut attributes, mut made, mut at) = (Vec::new(), None, 0);
    while at < tokens.len() {
        if tokens[at].0 == "}" && modules.pop().is_some() {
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
                Some("pub") if tokens.get(item + 1).map(|&(token, _)| token) == Some("(") => {
                    item = closed(&tokens, item + 1)? + 1;
                }
                Some("pub" | "async" | "const" | "unsafe" | "extern") => item += 1,
                Some(abi) if abi.starts_with('"') => item += 1,
                _ => break,
            }
        }
        let (attributes, made) = (std::mem::take(&mut attributes), made.take());
        if let Some([("fn", _), (name, _), ("(", _)]) = tokens.get(item..item + 3) {
            // The body is the first brace after the parameters outside each other delimiter.
            let mut look = closed(&tokens, item + 2)? + 1;
            loop {
                match tokens.get(look).map(|&(token, _)| token) {
                    Some("(" | "[") => look = closed(&tokens, look)? + 1,
                    Some("{" | ";") | None => break,
                    Some(_) => look += 1,
                }
            }
            let end = match tokens.get(look) {
                Some(("{", _)) => closed(&tokens, look)?,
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
        if let Some([("mod", _), (name, _), ("{", _)]) = tokens.get(item..item + 3) {
            modules.push((*name, attributes));
            at = item + 3;
            continue;
        }
        if let Some(&("mod", offset)) = tokens.get(item) {
            read.more.get_or_insert_with(|| newlines.line(offset));
        }
        // Another item ends at a `;` or after a brace outside each other delimiter, and before the `}` of its module.
        loop {
            match tokens.get(item).map(|&(token, _)| token) {
                Some("(" | "[") => item = closed(&tokens, item)? + 1,
                Some("{") => {
                    item = closed(&tokens, item)? + 1;
                    break;
                }
                Some("}") => break,
                Some(";") => {
                    item += 1;
                    break;
                }
                Some(name)
                    if name.starts_with(is_identifier_start)
                        && tokens.get(item + 1).map(|&(token, _)| token) == Some("!") =>
                {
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
    body: &[(&str, usize)],
    fallback: usize,
) -> Result<Vec<TrybuildCall>, usize> {
    let other = |at: usize| body.get(at).map_or(fallback, |&(_, offset)| newlines.line(offset));
    let holds = |at: usize, wanted: &[&str]| {
        body.get(at..at + wanted.len())
            .is_some_and(|found| found.iter().map(|&(token, _)| token).eq(wanted.iter().copied()))
    };
    let Some([("let", _), (cases, _), ("=", _)]) = body.get(..3) else {
        return Err(other(0));
    };
    let mut at = if holds(3, &[":", ":"]) { 5 } else { 3 };
    let new = ["trybuild", ":", ":", "TestCases", ":", ":", "new", "(", ")", ";"];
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
            [("drop", _), ("(", _), (dropped, _), (")", _), (";", _)] if dropped == cases && attributes.is_empty() => {
                return Ok(calls);
            }
            [
                (called, _),
                (".", _),
                (method @ ("compile_fail" | "pass"), _),
                ("(", _),
                (text, _),
                (")", _),
                (";", _),
                ..,
            ] if called == cases
                && let Some(path) = text.strip_prefix('"').and_then(|text| text.strip_suffix('"'))
                && !path.contains('\\') =>
            {
                calls.push(TrybuildCall {
                    pass: *method == "pass",
                    path: path.to_owned(),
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
fn attribute(tokens: &[(&str, usize)], at: usize) -> Option<(usize, bool)> {
    let (first, second) = (tokens.get(at)?.0, tokens.get(at + 1).map(|&(token, _)| token));
    let inner = second == Some("!");
    let open = at + 1 + usize::from(inner);
    (first == "#" && tokens.get(open)?.0 == "[")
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
fn inert(tree: &[(&str, usize)]) -> bool {
    let path = |rest: &[(&str, usize)]| matches!(rest, [(":", _), (":", _), ..]);
    let mut unread = vec![tree];
    while let Some(tree) = unread.pop() {
        match tree {
            // An attribute takes each delimiter (the Rust Reference, Attributes).
            [("cfg_attr", _), ("(" | "[" | "{", _), inside @ .., (")" | "]" | "}", _)]
            | [
                ("rustversion", _),
                (":", _),
                (":", _),
                ("attr", _),
                ("(" | "[" | "{", _),
                inside @ ..,
                (")" | "]" | "}", _),
            ] => {
                // The condition, then each applied attribute, at each comma outside each other delimiter.
                let (mut depth, mut start, mut parts) = (0_usize, 0, Vec::new());
                for (at, &(token, _)) in inside.iter().enumerate() {
                    match token {
                        "(" | "[" | "{" => depth += 1,
                        ")" | "]" | "}" => depth = depth.saturating_sub(1),
                        "," if depth == 0 => {
                            parts.push(&inside[start..at]);
                            start = at + 1;
                        }
                        _ => {}
                    }
                }
                parts.push(&inside[start..]);
                unread.extend(parts.into_iter().skip(1).filter(|part| !part.is_empty()));
            }
            [("clippy" | "rustfmt" | "rustversion", _), rest @ ..] if path(rest) => {}
            [(name, _), rest @ ..] if INERT.contains(name) && !path(rest) => {}
            _ => return false,
        }
    }
    true
}

/// The index of the token that closes the delimiter at `open` in `tokens`. `None` when none closes it in kind.
fn closed(tokens: &[(&str, usize)], open: usize) -> Option<usize> {
    let mut closers = Vec::new();
    for (at, &(token, _)) in tokens.iter().enumerate().skip(open) {
        match token {
            "(" => closers.push(")"),
            "[" => closers.push("]"),
            "{" => closers.push("}"),
            ")" | "]" | "}" => {
                if closers.pop() != Some(token) {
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
fn shown(source: &str, tokens: &[(&str, usize)], from: usize, to: usize) -> String {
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

/// Whether `replacement` holds the comments of `source`, in order. A comment delimiter in a literal starts no comment.
pub(super) fn keeps_comments(source: &str, replacement: &str) -> bool {
    comments(source).is_some_and(|held| comments(replacement).is_some_and(|kept| kept == held))
}

/// Each comment of `source`, in order. `None` at a lexical error of the newest edition, which reserves the most tokens.
fn comments(source: &str) -> Option<Vec<&str>> {
    lex(source.as_bytes(), syntax(Edition::E2024))
        .filter(|token| token.error.is_some() || matches!(token.kind, Kind::LineComment(_) | Kind::BlockComment(_)))
        .map(|token| source.get(token.range).filter(|_| token.error.is_none()))
        .collect()
}
