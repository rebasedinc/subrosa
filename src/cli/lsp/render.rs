//! Both clients render the same checked report. Protocol positions never enter the analysis key.

use super::{
    Method,
    message::{self, Fault},
    text::{self, Encoding, Lines},
};
use crate::{
    diagnostic::{Diagnostic, Severity},
    digest::B3,
    exec::Given,
    format::{json::Writer, rustc::Span},
    ops::editor::{
        facts::{Access, Answer, Asked, Hinted, Import, Located, Rename},
        syntax::{Report, ResultKind},
        workspace::Source,
    },
    project,
};
use rsc_syntax::{Element, Kind, Literal, NodeKind, SyntaxNode};
use std::{ops::Range, path::Path};

/// The command of the client that runs `sr` with the arguments `args` in the directory `cwd` and shows its output.
pub(super) const RUN: &str = "subrosa.run";

pub(super) fn fits(out: &Writer) -> Result<(), Fault> {
    if out.bytes().len() > super::MESSAGE_BYTES {
        return Err(Fault::failed("SR8301: response exceeds 4 MiB"));
    }
    Ok(())
}

pub(super) fn identity(out: &mut Writer, source: &Source, report: &Report<'_>) {
    out.key("path");
    out.display(report.path.display());
    out.key("version");
    out.i64(i64::from(report.version));
    out.key("digest");
    out.display(report.digest);
    out.key("project");
    out.display(source.project);
    out.key("revision");
    out.display(report.revision);
    out.key("coverage");
    out.string(match report.result {
        ResultKind::Lint(_) => "syntax-and-structural-lints",
        ResultKind::Format(_) => "format",
        _ => "syntax",
    });
    if let ResultKind::Incomplete(errors) = &report.result {
        out.key("reason");
        out.string(&super::failed(errors).1);
    }
}

struct Diagnostics<'a, 'b> {
    lines: &'a Lines<'a>,
    source: &'a Source,
    report: &'a Report<'b>,
}

impl Diagnostics<'_, '_> {
    fn emit(
        &self,
        out: &mut Writer,
        range: Range<usize>,
        code: &str,
        message: &str,
        severity: u64,
    ) -> Result<(), Fault> {
        out.object_start();
        out.key("range");
        self.lines.range(out, range.clone());
        out.key("source");
        out.string("sr");
        out.key("severity");
        out.u64(severity);
        out.key("code");
        out.string(code);
        out.key("message");
        out.string(message);
        out.key("data");
        out.object_start();
        identity(out, self.source, self.report);
        out.key("start");
        out.u64(range.start as u64);
        out.key("end");
        out.u64(range.end as u64);
        out.object_end();
        out.object_end();
        fits(out)
    }

    fn write(&self, out: &mut Writer, id: &str) -> Result<(), Fault> {
        out.object_start();
        if !id.is_empty() {
            out.key("resultId");
            out.string(id);
        }
        out.key("kind");
        if matches!(self.report.result, ResultKind::Unchanged) {
            out.string("unchanged");
        } else {
            out.string("full");
            out.key("items");
            out.array_start();
            let diagnostics = self.report.tree.diagnostics();
            for diagnostic in diagnostics {
                let reason = project::syntax_reason(diagnostic.reason);
                self.emit(
                    out,
                    diagnostic.range.clone(),
                    "syntax",
                    &reason,
                    if diagnostic.rejects_parse() { 1 } else { 2 },
                )?;
            }
            match &self.report.result {
                ResultKind::Lint(findings) => {
                    for (index, range, _) in &findings.hits {
                        let (rule, level, message) = &findings.rules[*index];
                        self.emit(out, range.clone(), rule, message, if level == "warn" { 2 } else { 1 })?;
                    }
                }
                ResultKind::Incomplete(errors)
                    if diagnostics.is_empty() || errors.first().is_none_or(|error| error.code != "SR8102") =>
                {
                    return Err(super::failed(errors));
                }
                _ => {}
            }
            out.array_end();
        }
        out.object_end();
        Ok(())
    }
}

/// The array of diagnostics of one file after a saved check: those that rustc located in it, the coded errors of the
/// project, then the notes. The caller supplies the bytes of that file in `lines`. Only an open document has a version.
pub(super) fn listed(
    lines: &Lines<'_>,
    (path, version, digest): (&Path, Option<i32>, B3),
    (spans, coded, notes): (&[(Span, &Given)], &[&Diagnostic], &[super::Note]),
) -> Result<String, Fault> {
    let mut out = Writer::new();
    out.array_start();
    let mut item = |range: Range<usize>, source: &str, severity: u64, code: Option<&str>, message: &str| {
        out.object_start();
        out.key("range");
        lines.range(&mut out, range.clone());
        out.key("source");
        out.string(source);
        out.key("severity");
        out.u64(severity);
        if let Some(code) = code {
            out.key("code");
            out.string(code);
        }
        out.key("message");
        out.string(message);
        out.key("data");
        out.object_start();
        out.key("path");
        out.display(path.display());
        if let Some(version) = version {
            out.key("version");
            out.i64(i64::from(version));
        }
        out.key("digest");
        out.display(digest);
        out.key("coverage");
        out.string(match source {
            "rustc" => "compiler",
            "rsc" => "provisional",
            _ => "project",
        });
        out.key("start");
        out.u64(range.start as u64);
        out.key("end");
        out.u64(range.end as u64);
        out.object_end();
        out.object_end();
        fits(&out)
    };
    for (span, given) in spans {
        let reported = &given.reported;
        let (Ok(start), Ok(end)) = (usize::try_from(span.start), usize::try_from(span.end)) else {
            continue;
        };
        let severity = match (given.denied || reported.is_error(), reported.is_warning()) {
            (true, _) => 1,
            (false, true) => 2,
            (false, false) => 3,
        };
        item(start..end, "rustc", severity, reported.code(), &reported.message())?;
    }
    for error in coded {
        if let Some(label) = error.located() {
            let severity = if error.severity == Severity::Error { 1 } else { 2 };
            item(label.span.clone(), "sr", severity, Some(error.code), &error.message)?;
        }
    }
    for (range, rule, message) in notes {
        // The compiler gives some lints before the error that stops it.
        let given = |(span, given): &(Span, &Given)| {
            given.reported.code() == Some(rule.as_str())
                && (span.start, span.end) == (range.start as u64, range.end as u64)
        };
        if !spans.iter().any(given) {
            item(range.clone(), "rsc", 3, Some(rule), message)?;
        }
    }
    out.array_end();
    Ok(out.finish())
}

/// One quick fix for each checked edit group. Each edit names the document version, so a newer version refuses it.
pub(super) fn actions<'a>(
    lines: &Lines<'_>,
    uri: &str,
    version: i32,
    fixes: impl Iterator<Item = &'a super::Fix>,
) -> Result<String, Fault> {
    let mut out = Writer::new();
    out.array_start();
    for fix in fixes {
        out.object_start();
        out.key("title");
        out.string(&fix.title);
        out.key("kind");
        out.string("quickfix");
        out.key("edit");
        out.object_start();
        out.key("documentChanges");
        out.array_start();
        out.object_start();
        out.key("textDocument");
        out.object_start();
        out.key("uri");
        out.string(uri);
        out.key("version");
        out.i64(i64::from(version));
        out.object_end();
        out.key("edits");
        out.array_start();
        for (range, text) in &fix.edits {
            out.object_start();
            out.key("range");
            lines.range(&mut out, range.clone());
            out.key("newText");
            out.string(text);
            out.object_end();
        }
        out.array_end();
        out.object_end();
        out.array_end();
        out.object_end();
        out.object_end();
        fits(&out)?;
    }
    out.array_end();
    Ok(out.finish())
}

/// An empty array clears the compiler diagnostics of earlier bytes.
pub(super) fn published(uri: &str, version: Option<i32>, items: &str) -> String {
    message::notification("textDocument/publishDiagnostics", |out| {
        out.key("uri");
        out.string(uri);
        if let Some(version) = version {
            out.key("version");
            out.i64(i64::from(version));
        }
        out.key("diagnostics");
        out.raw(items);
    })
}

/// One array of the diagnostics in the arrays `first` and `second`, which this module wrote.
pub(super) fn joined(first: &str, second: &str) -> String {
    match (first.strip_suffix(']'), second.strip_prefix('[')) {
        (Some(head), Some(tail)) if head != "[" && tail != "]" => format!("{head},{tail}"),
        _ if first == "[]" => second.to_owned(),
        _ => first.to_owned(),
    }
}

pub(super) fn result(
    method: &Method,
    lines: &Lines<'_>,
    source: &Source,
    report: &Report<'_>,
    id: &str,
) -> Result<String, Fault> {
    let mut out = Writer::new();
    let root = report.tree.root();
    match method {
        Method::Diagnostics => Diagnostics { lines, source, report }.write(&mut out, id)?,
        Method::Format(points) => {
            let layout = match report.result {
                ResultKind::Format(layout) => layout,
                ResultKind::Incomplete(errors) => return Err(super::failed(errors)),
                _ => return Err(Fault::STALE),
            };
            let range = match points {
                Some(points) => lines.bytes(*points).ok_or(Fault::PARAMS)?,
                None => 0..report.tree.source().len(),
            };
            out.array_start();
            for (range, new) in rsc_fmt::edits(&report.tree, layout, range) {
                let value = layout.get(new).and_then(|text| std::str::from_utf8(text).ok());
                out.object_start();
                out.key("range");
                lines.range(&mut out, range);
                out.key("newText");
                out.string(value.ok_or_else(|| Fault::failed("SR8201: invalid format output"))?);
                out.object_end();
                fits(&out)?;
            }
            out.array_end();
        }
        Method::Folds => {
            out.array_start();
            let mut previous = None;
            for node in root
                .descendants()
                .filter(|n| matches!(n.kind(), NodeKind::Block | NodeKind::Item | NodeKind::TokenTree))
            {
                let range = node.range();
                let (start, _) = lines.position(range.start);
                let (end, _) = lines.position(range.end.saturating_sub(1));
                if end <= start || previous == Some(start) {
                    continue;
                }
                previous = Some(start);
                out.object_start();
                out.key("startLine");
                out.u64(start as u64);
                out.key("endLine");
                out.u64(end as u64);
                out.object_end();
                fits(&out)?;
            }
            out.array_end();
        }
        Method::Selection(positions) => {
            out.array_start();
            for &(line, col) in positions {
                let at = lines.offset(line, col).ok_or(Fault::PARAMS)?;
                let mut chain = Vec::new();
                chain.push(0..report.tree.source().len());
                for node in root.descendants() {
                    let range = node.range();
                    if range.contains(&at) && chain.last() != Some(&range) && chain.len() < 96 {
                        chain.push(range);
                    }
                }
                let mut depth = 0;
                for range in chain.into_iter().rev() {
                    if depth > 0 {
                        out.key("parent");
                    }
                    out.object_start();
                    out.key("range");
                    lines.range(&mut out, range);
                    depth += 1;
                }
                for _ in 0..depth {
                    out.object_end();
                }
            }
            out.array_end();
        }
        Method::Tokens => tokens(&mut out, root, lines)?,
        Method::Symbols => {
            out.array_start();
            for item in root.descendants().filter(|node| node.kind() == NodeKind::Item) {
                let Some((kind, name)) = symbol(item) else { continue };
                let text = std::str::from_utf8(&item.source()[name.clone()]).map_err(|_| Fault::PARAMS)?;
                out.object_start();
                out.key("name");
                out.string(text);
                out.key("kind");
                out.u64(kind);
                out.key("range");
                lines.range(&mut out, item.range());
                out.key("selectionRange");
                lines.range(&mut out, name);
                out.object_end();
                fits(&out)?;
            }
            out.array_end();
        }
    }
    fits(&out)?;
    Ok(out.finish())
}

fn markdown(out: &mut Writer, text: &str) {
    out.object_start();
    out.key("kind");
    out.string("markdown");
    out.key("value");
    out.string(text);
    out.object_end();
}

/// The protocol result of an answer of the compiler facts: locations, a hover, a signature, inlay hints, code lenses, symbol
/// information, or the items of a call hierarchy. The editor and `sr query code` give this one result. A place whose
/// path is no URI goes. A parameter has its `offsets` in the signature, for a client that takes them.
pub(super) fn coded(answer: &Answer, encoding: Encoding, offsets: bool) -> Result<String, Fault> {
    let mut out = Writer::new();
    match answer {
        Answer::Places(places) => {
            out.array_start();
            for place in places {
                if let Some(uri) = message::uri(&place.file) {
                    location(&mut out, uri, place, encoding);
                    fits(&out)?;
                }
            }
            out.array_end();
        }
        Answer::Highlights(marks) if marks.is_empty() => out.null(),
        Answer::Highlights(marks) => {
            out.array_start();
            for (place, used) in marks {
                out.object_start();
                out.key("range");
                range(&mut out, place, encoding);
                let kind = match used {
                    Access::Name => None,
                    Access::Read => Some(2),
                    Access::Write => Some(3),
                };
                if let Some(kind) = kind {
                    out.key("kind");
                    out.u64(kind);
                }
                out.object_end();
                fits(&out)?;
            }
            out.array_end();
        }
        Answer::Runs(root, runs) => {
            out.array_start();
            for run in runs {
                out.object_start();
                out.key("range");
                range(&mut out, &run.place, encoding);
                out.key("command");
                out.object_start();
                out.key("title");
                out.string(run.title);
                out.key("command");
                out.string(RUN);
                out.key("arguments");
                out.array_start();
                out.object_start();
                out.key("cwd");
                out.display(root.display());
                out.key("args");
                out.array_start();
                for arg in &run.args {
                    out.string(arg);
                }
                out.array_end();
                out.object_end();
                out.array_end();
                out.object_end();
                out.object_end();
                fits(&out)?;
            }
            out.array_end();
        }
        Answer::Hover(None) => out.null(),
        Answer::Hover(Some((place, text))) => {
            out.object_start();
            out.key("contents");
            markdown(&mut out, text);
            out.key("range");
            range(&mut out, place, encoding);
            out.object_end();
        }
        Answer::Signature(None) => out.null(),
        Answer::Signature(Some(signature)) => {
            out.object_start();
            out.key("signatures");
            out.array_start();
            out.object_start();
            out.key("label");
            out.string(&signature.label);
            if !signature.docs.is_empty() {
                out.key("documentation");
                markdown(&mut out, &signature.docs);
            }
            out.key("parameters");
            out.array_start();
            for parameter in &signature.parameters {
                out.object_start();
                out.key("label");
                if offsets {
                    // The protocol counts these in UTF-16 units, also with positions in bytes.
                    out.array_start();
                    for at in [parameter.start, parameter.end] {
                        let before = signature.label.get(..at).unwrap_or_default();
                        out.u64(before.encode_utf16().count() as u64);
                    }
                    out.array_end();
                } else {
                    out.string(signature.label.get(parameter.clone()).unwrap_or_default());
                }
                out.object_end();
            }
            out.array_end();
            out.object_end();
            out.array_end();
            out.key("activeSignature");
            out.u64(0);
            out.key("activeParameter");
            out.u64(signature.active as u64);
            out.object_end();
        }
        Answer::Hints(hints) => {
            out.array_start();
            for hint in hints {
                out.object_start();
                out.key("position");
                text::point(&mut out, column(hint.point, encoding));
                out.key("label");
                out.string(&hint.label);
                let (kind, padding) = match hint.kind {
                    Hinted::Type => (Some(1), None),
                    Hinted::Parameter => (Some(2), Some("paddingRight")),
                    Hinted::End => (None, Some("paddingLeft")),
                };
                if let Some(kind) = kind {
                    out.key("kind");
                    out.u64(kind);
                }
                if let Some(padding) = padding {
                    out.key(padding);
                    out.bool(true);
                }
                if let Some(whole) = &hint.whole {
                    out.key("tooltip");
                    out.string(whole);
                }
                out.object_end();
                fits(&out)?;
            }
            out.array_end();
        }
        Answer::Completions(names, incomplete) => {
            out.object_start();
            out.key("isIncomplete");
            out.bool(*incomplete);
            out.key("items");
            out.array_start();
            // The client sorts names of an equal match by `sortText`, so it keeps the order of the list.
            for (index, name) in names.iter().enumerate() {
                out.object_start();
                out.key("label");
                out.string(&name.name);
                if name.raw {
                    out.key("insertText");
                    out.string(&format!("r#{}", name.name));
                }
                out.key("kind");
                out.u64(completion(name.kind));
                if !name.detail.is_empty() {
                    out.key("detail");
                    out.string(&name.detail);
                }
                if let Some(import) = &name.import {
                    out.key("labelDetails");
                    out.object_start();
                    out.key("detail");
                    out.string(&format!(" (use {})", import.path));
                    out.object_end();
                    out.key("additionalTextEdits");
                    inserted(&mut out, import, encoding);
                }
                out.key("sortText");
                out.string(&format!("{index:04}"));
                out.object_end();
                fits(&out)?;
            }
            out.array_end();
            out.object_end();
        }
        Answer::Symbols(symbols) => {
            out.array_start();
            for symbol in symbols {
                let Some(uri) = message::uri(&symbol.place.file) else {
                    continue;
                };
                out.object_start();
                out.key("name");
                out.string(&symbol.name);
                out.key("kind");
                out.u64(kind(symbol.kind));
                out.key("location");
                location(&mut out, uri, &symbol.place, encoding);
                if !symbol.container.is_empty() {
                    out.key("containerName");
                    out.string(&symbol.container);
                }
                out.object_end();
                fits(&out)?;
            }
            out.array_end();
        }
        Answer::Calls(asked, calls) => {
            // A caller and what it calls hold their item beside the places of the calls.
            let direction = match asked {
                Asked::Callers => Some("from"),
                Asked::Callees => Some("to"),
                _ => None,
            };
            out.array_start();
            for call in calls {
                let Some(uri) = message::uri(&call.item.file) else {
                    continue;
                };
                if let Some(direction) = direction {
                    out.object_start();
                    out.key(direction);
                }
                out.object_start();
                out.key("name");
                out.string(&call.symbol.name);
                out.key("kind");
                out.u64(kind(call.symbol.kind));
                out.key("detail");
                out.string(&call.symbol.container);
                out.key("uri");
                out.string(&uri);
                out.key("range");
                range(&mut out, &call.item, encoding);
                out.key("selectionRange");
                range(&mut out, &call.symbol.place, encoding);
                out.object_end();
                if direction.is_some() {
                    out.key("fromRanges");
                    out.array_start();
                    for place in &call.places {
                        range(&mut out, place, encoding);
                    }
                    out.array_end();
                    out.object_end();
                }
                fits(&out)?;
            }
            out.array_end();
        }
    }
    fits(&out)?;
    Ok(out.finish())
}

/// The reply to `textDocument/prepareRename`: the range of `name`.
pub(super) fn renamable(name: &Located, encoding: Encoding) -> String {
    let mut out = Writer::new();
    range(&mut out, name, encoding);
    out.finish()
}

/// The reply to `textDocument/rename`: the changes of each document, then each file that moves. Each document has the
/// version that `version` gives for its file, and a file that is not open has none.
pub(super) fn renamed(
    edit: &Rename,
    encoding: Encoding,
    version: impl Fn(&Path) -> Option<i32>,
) -> Result<String, Fault> {
    let mut out = Writer::new();
    out.object_start();
    out.key("documentChanges");
    out.array_start();
    let uri = |file: &Path| message::uri(file).ok_or_else(|| Fault::failed("SR8302: a file of this name has no URI"));
    for group in edit.places.chunk_by(|a, b| a.0.file == b.0.file) {
        let file = &group[0].0.file;
        let uri = uri(file)?;
        out.object_start();
        out.key("textDocument");
        out.object_start();
        out.key("uri");
        out.string(&uri);
        out.key("version");
        match version(file) {
            Some(version) => out.i64(i64::from(version)),
            None => out.null(),
        }
        out.object_end();
        out.key("edits");
        out.array_start();
        for (place, text) in group {
            out.object_start();
            out.key("range");
            range(&mut out, place, encoding);
            out.key("newText");
            out.string(text);
            out.object_end();
        }
        out.array_end();
        out.object_end();
        fits(&out)?;
    }
    for (from, to) in &edit.moves {
        out.object_start();
        out.key("kind");
        out.string("rename");
        for (key, file) in [("oldUri", from), ("newUri", to)] {
            out.key(key);
            out.string(&uri(file)?);
        }
        out.object_end();
    }
    fits(&out)?;
    out.array_end();
    out.object_end();
    Ok(out.finish())
}

/// An LSP location: the URI of a file, and the range of `place` in it.
fn location(out: &mut Writer, uri: String, place: &Located, encoding: Encoding) {
    out.object_start();
    out.key("uri");
    out.string(&uri);
    out.key("range");
    range(out, place, encoding);
    out.object_end();
}

/// The LSP range of `place`, with its columns in `encoding`.
fn range(out: &mut Writer, place: &Located, encoding: Encoding) {
    text::range(out, place.points.map(|point| column(point, encoding)));
}

/// The line of a point of the facts, and its column in `encoding`.
fn column((line, bytes, units): (usize, usize, usize), encoding: Encoding) -> (usize, usize) {
    (line, if encoding == Encoding::Utf8 { bytes } else { units })
}

/// The LSP symbol kind of a kind name of the collector, with the numbers that [`symbol`] gives the items of a document.
fn kind(kind: &str) -> u64 {
    match kind {
        "module" => 2,
        "method" => 6,
        "field" => 8,
        "enum" => 10,
        "trait" => 11,
        "function" | "macro" | "attribute" => 12,
        "constant" => 14,
        "variant" => 22,
        "struct" | "union" => 23,
        "type" => 26,
        _ => 13,
    }
}

/// The insertions of `import` as an array of `TextEdit`.
fn inserted(out: &mut Writer, import: &Import, encoding: Encoding) {
    out.array_start();
    for (point, text) in &import.edits {
        out.object_start();
        out.key("range");
        text::range(out, [column(*point, encoding); 2]);
        out.key("newText");
        out.string(text);
        out.object_end();
    }
    out.array_end();
}

/// The LSP `CompletionItemKind` of a kind name of the collector or of `facts::Completion`, as rust-analyzer gives it.
fn completion(kind: &str) -> u64 {
    match kind {
        "method" => 2,
        "function" | "macro" | "attribute" => 3,
        "field" => 5,
        "local" => 6,
        "trait" => 8,
        "module" | "crate" => 9,
        "enum" => 13,
        "keyword" => 14,
        "variant" => 20,
        "constant" | "static" => 21,
        "struct" | "union" | "type" | "builtin" => 22,
        "type-parameter" => 25,
        _ => 1,
    }
}

/// Only report an item when rsc places its declaration keyword and its name directly on the item.
fn symbol(item: SyntaxNode<'_>) -> Option<(u64, Range<usize>)> {
    let mut kind = None;
    for child in item.children() {
        let Element::Token(token, range) = child else { continue };
        match token {
            Kind::Whitespace | Kind::LineComment(_) | Kind::BlockComment(_) => continue,
            Kind::Ident | Kind::RawIdent if kind.is_some() => return Some((kind?, range)),
            Kind::Keyword | Kind::Ident => {
                kind = match &item.source()[range] {
                    b"fn" => Some(12),
                    b"struct" | b"union" => Some(23),
                    b"enum" => Some(10),
                    b"mod" => Some(2),
                    b"trait" => Some(11),
                    b"const" => Some(14),
                    b"static" => Some(13),
                    b"mut" => kind,
                    b"use" | b"impl" => return None,
                    _ => None,
                };
            }
            _ => {}
        }
    }
    None
}

/// The legend uses keyword, comment, string, number and lifetime in this order.
/// Split multiline tokens at physical lines. The client needs no multiline token support.
fn tokens(out: &mut Writer, root: SyntaxNode<'_>, lines: &Lines<'_>) -> Result<(), Fault> {
    out.object_start();
    out.key("data");
    out.array_start();
    let mut previous = (0, 0);
    for (token, range) in root.tokens() {
        let kind = match token {
            Kind::Keyword | Kind::ForcedKeyword => 0,
            Kind::LineComment(_) | Kind::BlockComment(_) | Kind::Shebang => 1,
            Kind::Literal(Literal::Integer(_) | Literal::Float) => 3,
            Kind::Literal(_) => 2,
            Kind::Lifetime | Kind::RawLifetime => 4,
            _ => continue,
        };
        let (first, start) = lines.position(range.start);
        let (last, end) = lines.position(range.end);
        for line in first..=last {
            let column = if line == first { start } else { 0 };
            let stop = if line == last { end } else { lines.width(line) };
            if stop <= column {
                continue;
            }
            let delta = if line == previous.0 {
                column - previous.1
            } else {
                column
            };
            for value in [line - previous.0, delta, stop - column, kind, 0] {
                out.u64(value as u64);
            }
            previous = (line, column);
            fits(out)?;
        }
    }
    out.array_end();
    out.object_end();
    Ok(())
}
