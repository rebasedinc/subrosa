//! The JSON messages of rustc (`--error-format=json --json=diagnostic-rendered-ansi,artifacts`): each diagnostic, and
//! each artifact notification. A diagnostic keeps its object as rustc wrote it, so nothing of it is lost: children,
//! secondary spans, labels, expansions, and each suggestion. Execution reads only its level and its code. Each output
//! reads the rest from the text when it needs it. The record of unused externs (`unused-externs-silent`) stays beside
//! the diagnostics as a fact that renders nothing.

use std::{borrow::Cow, ops::Range, sync::Arc};

use super::{
    json::{self, Event, Reader, Str},
    state::{Decoder, Writer},
};
use crate::{
    diagnostic::Diagnostic,
    digest,
    evidence::{Coverage, Data, Fact, Kind},
};

pub use prelude::{TestFn, TestSource, TrybuildCall, crate_lines, crate_prelude, test_source, tokens};

mod prelude;

#[cfg(feature = "toolchain")]
use crate::project::lint::edits::{Correction, Edits, Verified};

/// The lint that subrosa owns as one check of each package. Its native report is the record of unused externs.
pub(crate) const OWNED: &str = "unused_crate_dependencies";

/// A diagnostic of rustc, or its record of unused externs: its JSON object, as rustc wrote it. Lint severity changes no
/// byte of it.
#[derive(Clone, Debug)]
pub struct Reported {
    /// The text that holds the object at `at`: its line, or the lines of the diagnostics of one record.
    text: Arc<str>,
    at: Range<usize>,
    /// The bytes of the code of the error or of the name of the lint in `text`. A code with an escape is no lint name,
    /// so it has none.
    code: Option<Range<usize>>,
    /// Whether its level is `warning`: the one level that lint severity changes.
    warning: bool,
    /// Whether its level is `error`, also that of an internal compiler error.
    error: bool,
    /// Whether it is a diagnostic. A record of unused externs renders nothing.
    renders: bool,
    /// In-memory qualification of this exact method replacement. Decoding requires fresh evidence.
    #[cfg(feature = "toolchain")]
    checked: Option<Verified>,
}

/// A range of a source file, as rustc reports it. Byte offsets start at zero. Lines and columns start at one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    /// The source path that rustc reports.
    pub file: String,
    /// The first byte, inclusive.
    pub start: u64,
    /// The last byte, exclusive.
    pub end: u64,
    /// The line of the first byte.
    pub line: u64,
    /// The column of the first byte.
    pub column: u64,
    /// The line after the last byte.
    pub end_line: u64,
    /// The column after the last byte.
    pub end_column: u64,
}

impl Span {
    /// Whether edits to these spans share a byte or an insertion point.
    pub(crate) fn overlaps(&self, other: &Self) -> bool {
        self.file == other.file && (self.start == other.start || self.start < other.end && other.start < self.end)
    }
}

/// One edit of a machine-applicable suggestion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// The bytes to replace. An empty range inserts text.
    pub span: Span,
    /// The replacement text. Empty text deletes the range.
    pub replacement: String,
}

/// What execution reads from one line of the JSON output of rustc.
#[derive(Debug)]
pub enum Message {
    /// An artifact notification: the path of the file.
    Artifact(String),
    /// A diagnostic.
    Diagnostic(Reported),
    /// A line that holds no JSON object of rustc, as rustc wrote it: a panic, an internal compiler error, an error of
    /// its command line, or the output of a procedural macro.
    Text(String),
}

/// Positive native diagnostic facts. Source-level suppression leaves each kind partially covered. A record of unused
/// externs covers each direct alias of its compile, so it gives complete `unused-externs` coverage. A
/// compile with no record collects nothing of that kind: a dependency, or a toolchain before 1.79. Its coverage is
/// missing.
pub(crate) fn facts(diagnostics: &[Reported]) -> Vec<Fact> {
    let (coverage, data) = match diagnostics.iter().find_map(Reported::unused_externs) {
        Some(aliases) => (Coverage::Complete, Data::Unused(aliases)),
        None => (Coverage::Missing, Data::Diagnostics(Vec::new())),
    };
    let unused = Fact {
        kind: Kind::UnusedExterns,
        coverage,
        data,
    };
    let partial = [
        ("unexpected_cfgs", Kind::CheckCfg),
        ("unreachable_pub", Kind::UnreachablePub),
        ("dead_code", Kind::DeadCode),
        ("unsafe_code", Kind::UnsafeSites),
    ]
    .into_iter()
    .map(|(lint, kind)| Fact {
        kind,
        coverage: Coverage::Partial,
        data: Data::Diagnostics(
            diagnostics
                .iter()
                .filter(|reported| reported.code() == Some(lint))
                .cloned()
                .collect(),
        ),
    });
    std::iter::once(unused).chain(partial).collect()
}

/// What the top level of one object of rustc says.
struct Top<'a> {
    /// The object, which the reader checked whole.
    text: &'a str,
    /// `$message_type`, `artifact`, and `message`, as written.
    kind: Option<Str<'a>>,
    artifact: Option<Str<'a>>,
    message: Option<Str<'a>>,
    /// Whether `rendered` is text that is not empty.
    rendered: bool,
    code: Option<Range<usize>>,
    warning: bool,
    error: bool,
}

/// The message of `line`, or `None` for a JSON line that execution does not read. rustc ends with a count of its errors
/// and warnings. That count is no diagnostic, so it does not read, as in Cargo (`on_stderr_line_inner`). A line holds no
/// `\n`, so a record keeps its diagnostics as JSON Lines. A record of unused externs reads as a message that renders
/// nothing. Each diagnostic reads, also an unfulfilled `expect` of the owned lint. A compile whose crate prelude names
/// that lint asks for no record, so rustc decides that `expect` as under Cargo. A line that holds no JSON
/// object of rustc reads as its text, which Cargo also prints.
pub fn message(line: &[u8]) -> Option<Message> {
    if line.contains(&b'\n') {
        return None;
    }
    let Some(top) = top(line) else {
        let text = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line));
        return Some(Message::Text(text.into_owned()));
    };
    let kind = top.kind?;
    if kind.is("artifact") {
        return Some(Message::Artifact(top.artifact?.decode().into_owned()));
    }
    let count = top.message.is_some_and(|message| {
        let message = message.decode();
        message.starts_with("aborting due to")
            || message.ends_with(" warning emitted")
            || message.ends_with(" warnings emitted")
    });
    let read = (kind.is("diagnostic") && !count && top.rendered) || kind.is("unused_extern");
    read.then(|| Message::Diagnostic(Reported::new(Arc::from(top.text), 0, &top)))
}

/// Reads the top level of the one object in `line`, and checks the rest of it as JSON. `None` for a line that holds
/// no single object, or whose `$message_type`, `level`, or `code` has another shape than in rustc.
fn top(line: &[u8]) -> Option<Top<'_>> {
    let mut reader = Reader::new(line).ok()?;
    if reader.next_event().ok()? != Some(Event::ObjectStart) {
        return None;
    }
    let mut top = Top {
        text: str::from_utf8(line).ok()?,
        kind: None,
        artifact: None,
        message: None,
        rendered: false,
        code: None,
        warning: false,
        error: false,
    };
    loop {
        let key = match reader.next_event().ok()? {
            Some(Event::Key(key)) => key.decode(),
            Some(Event::ObjectEnd) => break,
            _ => return None,
        };
        match (key.as_ref(), reader.next_event().ok()??) {
            ("$message_type", Event::Str(kind)) => top.kind = Some(kind),
            ("artifact", Event::Str(path)) => top.artifact = Some(path),
            ("message", Event::Str(message)) => top.message = Some(message),
            ("rendered", Event::Str(text)) => top.rendered = !text.raw().is_empty(),
            ("level", Event::Str(level)) => {
                top.warning = level.is("warning");
                top.error = level.decode().starts_with("error");
            }
            ("code", Event::Null) => {}
            ("code", Event::ObjectStart) => loop {
                match reader.next_event().ok()? {
                    Some(Event::Key(key)) if key.is("code") => {
                        let Some(Event::Str(code)) = reader.next_event().ok()? else {
                            return None;
                        };
                        let end = reader.offset() - 1;
                        top.code = (!code.is_escaped()).then(|| end - code.raw().len()..end);
                    }
                    Some(Event::Key(_)) => reader.skip_value().ok()?,
                    _ => break,
                }
            },
            ("$message_type" | "level" | "code", _) => return None,
            (_, Event::ObjectStart | Event::ArrayStart) => skip_rest(&mut reader)?,
            _ => {}
        }
    }
    reader.next_event().ok()?.is_none().then_some(top)
}

/// Skips the rest of the value whose `{` or `[` the reader just read.
fn skip_rest(reader: &mut Reader<'_>) -> Option<()> {
    let mut depth = 1usize;
    while depth > 0 {
        match reader.next_event().ok()?? {
            Event::ObjectStart | Event::ArrayStart => depth += 1,
            Event::ObjectEnd | Event::ArrayEnd => depth -= 1,
            _ => {}
        }
    }
    Some(())
}

impl Reported {
    /// The diagnostic at `start` in `text`, whose top level `top` read.
    fn new(text: Arc<str>, start: usize, top: &Top<'_>) -> Self {
        Self {
            text,
            at: start..start + top.text.len(),
            code: top.code.as_ref().map(|code| start + code.start..start + code.end),
            warning: top.warning,
            error: top.error,
            #[cfg(feature = "toolchain")]
            checked: None,
            renders: top.kind.is_some_and(|kind| kind.is("diagnostic")),
        }
    }

    /// A Cargo-style build-script warning in rustc diagnostic form. Contains no code, span, or child.
    pub fn warning(message: &str, rendered: &str) -> Self {
        let text = Arc::<str>::from(warning_json(message, rendered, None));
        Self {
            at: 0..text.len(),
            text,
            code: None,
            warning: true,
            error: false,
            #[cfg(feature = "toolchain")]
            checked: None,
            renders: true,
        }
    }

    /// Names the file `from` by `to` in each span and in the text.
    pub(crate) fn rename(&mut self, from: &str, to: &str) {
        let [from, to] = [from, to].map(|name| {
            let mut w = json::Writer::new();
            w.string(name);
            w.finish()
        });
        let text = self.json().replace(from.trim_matches('"'), to.trim_matches('"'));
        if let Some(top) = top(text.as_bytes()) {
            *self = Self::new(Arc::from(top.text), 0, &top);
        }
    }

    /// A native warning with structured notes and help. The CLI renders it when it reads the cached object.
    pub(crate) fn native_warning(diagnostic: &Diagnostic) -> Self {
        let text = Arc::<str>::from(warning_json(&diagnostic.message, "", Some(diagnostic)));
        let top = top(text.as_bytes()).expect("the writer gives valid JSON");
        Self::new(Arc::clone(&text), 0, &top)
    }

    /// The native warning of `code`, or `None` for a compiler diagnostic. The surface owns each static code.
    pub(crate) fn native(&self, code: &'static str) -> Option<Diagnostic> {
        let mut reader = Reader::new(self.json().as_bytes()).ok()?;
        (reader.next_event().ok()? == Some(Event::ObjectStart)).then_some(())?;
        let mut native = false;
        let mut diagnostic = Diagnostic::warning(code, "");
        loop {
            let key = match reader.next_event().ok()? {
                Some(Event::Key(key)) => key,
                Some(Event::ObjectEnd) => break,
                _ => return None,
            };
            if key.is("sr") {
                native = reader.next_event().ok()? == Some(Event::Bool(true));
            } else if key.is("message") {
                diagnostic.message = reader.next_string()?;
            } else if key.is("notes") {
                diagnostic.notes = reader.next_strings()?;
            } else if key.is("help") {
                diagnostic.help = reader.next_strings()?;
            } else {
                reader.skip_value().ok()?;
            }
        }
        native.then_some(diagnostic)
    }

    /// The JSON object, as rustc wrote it.
    pub fn json(&self) -> &str {
        self.text.get(self.at.clone()).unwrap_or_default()
    }

    /// The code of the error or the name of the lint, when it has one.
    pub fn code(&self) -> Option<&str> {
        self.text.get(self.code.clone()?)
    }

    /// Whether rustc reported it as a warning.
    pub fn is_warning(&self) -> bool {
        self.warning
    }

    /// Whether rustc reported it as an error. A note of rustc, such as the line that names `rustc --explain`, is
    /// neither an error nor a warning.
    pub fn is_error(&self) -> bool {
        self.error
    }

    /// An ordinary source error has a primary span. An internal compiler error has a different level.
    pub(crate) fn source_error(&self) -> Option<Span> {
        (self.string("level").as_deref() == Some("error")).then(|| self.primary())?
    }

    /// The first primary span of its top level: the location that rustc names after `-->`. `None` when it has none,
    /// or when its spans have another shape than in rustc.
    pub fn primary(&self) -> Option<Span> {
        self.primary_at().map(|(_, span)| span)
    }

    /// The offset after the opening brace identifies this span in the unmodified JSON record.
    pub(crate) fn primary_at(&self) -> Option<(usize, Span)> {
        let mut reader = Reader::new(self.json().as_bytes()).ok()?;
        (reader.next_event().ok()? == Some(Event::ObjectStart)).then_some(())?;
        loop {
            match reader.next_event().ok()?? {
                Event::Key(key) if key.is("spans") => {
                    let spans = spans(&mut reader)?;
                    return spans
                        .into_iter()
                        .find(|read| read.primary)
                        .map(|read| (read.offset, read.span));
                }
                Event::Key(_) => reader.skip_value().ok()?,
                _ => return None,
            }
        }
    }

    /// Whether it is a diagnostic. A record of unused externs is a fact that renders nothing.
    pub fn renders(&self) -> bool {
        self.renders
    }

    /// The unused direct aliases of a record of unused externs, in the order of rustc. `None` for a diagnostic.
    pub fn unused_externs(&self) -> Option<Vec<String>> {
        if self.renders {
            return None;
        }
        let mut reader = Reader::new(self.json().as_bytes()).ok()?;
        (reader.next_event().ok()? == Some(Event::ObjectStart)).then_some(())?;
        loop {
            match reader.next_event().ok()?? {
                Event::Key(key) if key.is("unused_extern_names") => return reader.next_strings(),
                Event::Key(_) => reader.skip_value().ok()?,
                _ => return None,
            }
        }
    }

    /// The message of its top level, as rustc wrote it, such as ``unused import: `std::fmt` ``. Empty when it has none.
    pub fn message(&self) -> String {
        self.string("message").unwrap_or_default()
    }

    /// The whole diagnostic as rustc rendered it, with the source lines and the colors of rustc.
    pub fn rendered(&self) -> String {
        self.string("rendered").unwrap_or_default()
    }

    /// The text of the top-level key `name`. `None` when it has none, or when its value is no text.
    fn string(&self, name: &str) -> Option<String> {
        let mut reader = Reader::new(self.json().as_bytes()).ok()?;
        reader.next_event().ok()?;
        loop {
            let Event::Key(key) = reader.next_event().ok()?? else {
                return None;
            };
            if key.is(name) {
                return reader.next_nullable()?;
            }
            reader.skip_value().ok()?;
        }
    }

    /// Files named by diagnostic spans, including children and expansions. Removes duplicates and preserves rustc
    /// object order.
    pub fn files(&self) -> Vec<Cow<'_, str>> {
        let mut files: Vec<Cow<'_, str>> = Vec::new();
        let Ok(mut reader) = Reader::new(self.json().as_bytes()) else {
            return files;
        };
        let mut name = None;
        while let Ok(Some(event)) = reader.next_event() {
            match (name.take(), event) {
                (_, Event::Key(key)) => name = Some(key),
                (Some(key), Event::Str(file)) if key.is("file_name") => {
                    let file = file.decode();
                    if !files.contains(&file) {
                        files.push(file);
                    }
                }
                _ => {}
            }
        }
        files
    }

    #[cfg(feature = "toolchain")]
    pub(crate) fn qualify(&mut self, evidence: &Edits) {
        self.checked = evidence.verify(self);
    }

    /// The checked replacement applies only to the single proposal that supplied its evidence.
    #[cfg(feature = "toolchain")]
    pub(crate) fn correction(&self) -> Option<&Correction> {
        match &self.checked {
            Some(Verified::Mutable(change)) => Some(change),
            _ => None,
        }
    }

    /// Complete groups eligible for automatic use. The stored diagnostic retains the driver's proposals.
    pub fn suggestions(&self) -> Vec<Vec<Edit>> {
        if self.review().is_some() {
            return Vec::new();
        }
        #[cfg(feature = "toolchain")]
        if let Some(change) = self.correction() {
            return vec![vec![change.edit.clone()]];
        }
        self.proposals()
    }

    /// A successful recheck cannot prove these edits preserve behavior. The diagnostic lacks the
    /// type or effect information needed to rule out the risk. Keep the entire proposal for review.
    pub(crate) fn review(&self) -> Option<(Span, &'static str)> {
        let code = self.code()?;
        let reason = match code {
            #[cfg(not(feature = "toolchain"))]
            "clippy::single_component_path_imports" => {
                "deleting the import can break a qualified path or remove a comment"
            }
            "clippy::deprecated_cfg_attr"
            | "clippy::deprecated_clippy_cfg_attr"
            | "clippy::unnecessary_clippy_cfg"
            | "clippy::double_parens"
            | "clippy::let_with_type_underscore" => {
                let mut risk = None;
                self.collect_proposals(&mut |read| {
                    if risk.is_none()
                        && !read
                            .original(self.json())
                            .zip(read.replacement.as_deref())
                            .is_some_and(|(source, edit)| prelude::keeps_comments(&source, edit))
                    {
                        risk = Some(read.span.clone());
                    }
                });
                return Some((risk?, "the replacement can remove a source comment"));
            }
            "clippy::identity_op" => "removing an operand can change the inferred integer type",
            "clippy::double_comparisons" => {
                "unordered values such as NaN compare unequal but are neither less nor greater"
            }
            "clippy::manual_dangling_ptr" => "the target alignment can differ from the original pointer address",
            "clippy::double_ended_iterator_last" => "reverse iteration can change which elements the iterator visits",
            "clippy::manual_map" => "a call through a closure can change the location reported by `track_caller`",
            #[cfg(feature = "toolchain")]
            _ if self.checked.is_none() => crate::project::lint::edits::risk(code)?,
            _ => return None,
        };
        // Only the inequality rewrite changes the result for unordered values.
        let edit = self
            .proposals()
            .into_iter()
            .flatten()
            .find(|edit| code != "clippy::double_comparisons" || edit.replacement.contains("!="))?;
        Some((edit.span, reason))
    }

    /// Each complete group the driver marks machine-applicable, including proposals that need review.
    pub(crate) fn proposals(&self) -> Vec<Vec<Edit>> {
        self.collect_proposals(&mut |_| {})
    }

    fn collect_proposals(&self, inspect: &mut impl FnMut(&Spanned)) -> Vec<Vec<Edit>> {
        let mut suggestions = Vec::new();
        let read = Reader::new(self.json().as_bytes()).ok().and_then(|mut reader| {
            (reader.next_event().ok()? == Some(Event::ObjectStart)).then_some(())?;
            suggested(&mut reader, &mut suggestions, inspect)
        });
        if read.is_none() {
            suggestions.clear();
        }
        suggestions
    }
}

/// A Cargo-style warning object, with its message and rendered text.
fn warning_json(message: &str, rendered: &str, native: Option<&Diagnostic>) -> String {
    let mut w = json::Writer::new();
    w.object_start();
    for (key, value) in [("$message_type", "diagnostic"), ("message", message)] {
        w.key(key);
        w.string(value);
    }
    w.key("code");
    match native {
        Some(diagnostic) => {
            w.object_start();
            w.key("code");
            w.string(diagnostic.code);
            w.key("explanation");
            w.null();
            w.object_end();
        }
        None => w.null(),
    }
    w.key("level");
    w.string("warning");
    for key in ["spans", "children"] {
        w.key(key);
        w.array_start();
        w.array_end();
    }
    w.key("rendered");
    w.string(rendered);
    if let Some(diagnostic) = native {
        w.key("sr");
        w.bool(true);
        for (key, lines) in [("notes", &diagnostic.notes), ("help", &diagnostic.help)] {
            w.key(key);
            w.array_start();
            for line in lines {
                w.string(line);
            }
            w.array_end();
        }
    }
    w.object_end();
    w.finish()
}

impl PartialEq for Reported {
    fn eq(&self, other: &Self) -> bool {
        self.json() == other.json()
    }
}

impl Eq for Reported {}

/// Reads the rest of a diagnostic object after its `{`, and adds each suggestion of its spans and of its children to
/// `into`. The JSON reader bounds the depth of its children.
fn suggested(reader: &mut Reader<'_>, into: &mut Vec<Vec<Edit>>, inspect: &mut impl FnMut(&Spanned)) -> Option<()> {
    loop {
        match reader.next_event().ok()? {
            Some(Event::Key(key)) if key.is("spans") => {
                let edits = edits(reader, inspect)?;
                if !edits.is_empty() {
                    into.push(edits);
                }
            }
            Some(Event::Key(key)) if key.is("children") => {
                if reader.next_event().ok()? != Some(Event::ArrayStart) {
                    return None;
                }
                while reader.next_event().ok()? == Some(Event::ObjectStart) {
                    suggested(reader, into, inspect)?;
                }
            }
            Some(Event::Key(_)) => reader.skip_value().ok()?,
            Some(Event::ObjectEnd) => return Some(()),
            _ => return None,
        }
    }
}

/// Reads the spans of a diagnostic: the edits of one suggestion. A suggestion is machine-applicable only when each edit
/// is, and when no edit is in the code that a macro expands: such an edit changes each expansion of the macro. rustc
/// writes the alternatives of one suggestion in one list, so a list whose edits overlap or start at one byte is no
/// suggestion. A suggestion never applies in part.
fn edits(reader: &mut Reader<'_>, inspect: &mut impl FnMut(&Spanned)) -> Option<Vec<Edit>> {
    let mut spans = spans(reader)?;
    spans.retain(|read| read.replacement.is_some());
    if spans.iter().any(|read| !read.machine || read.expanded) {
        return Some(Vec::new());
    }
    spans.sort_by(|a, b| (&a.span.file, a.span.start).cmp(&(&b.span.file, b.span.start)));
    if spans.windows(2).any(|pair| pair[0].span.overlaps(&pair[1].span)) {
        return Some(Vec::new());
    }
    Some(
        spans
            .into_iter()
            .inspect(inspect)
            .filter_map(|read| {
                Some(Edit {
                    span: read.span,
                    replacement: read.replacement?,
                })
            })
            .collect(),
    )
}

/// One span object of rustc: its range, whether it is primary, its suggested replacement, whether that replacement is
/// machine-applicable, and whether the span is in the code that a macro expands.
struct Spanned {
    offset: usize,
    lines: Range<usize>,
    span: Span,
    primary: bool,
    replacement: Option<String>,
    machine: bool,
    expanded: bool,
}

impl Spanned {
    /// Read only the part that the proposal replaces. Columns count characters. Check the length in bytes.
    fn original(&self, json: &str) -> Option<String> {
        let lines = json.get(self.lines.clone())?.trim_start().strip_prefix(':')?;
        let mut reader = Reader::new(lines.as_bytes()).ok()?;
        (reader.next_event().ok()? == Some(Event::ArrayStart)).then_some(())?;
        let mut original = String::new();
        let mut line = self.span.line;
        while reader.next_event().ok()? == Some(Event::ObjectStart) {
            let mut text = None;
            while let Some(key) = reader.next_key()? {
                if key == "text" {
                    text = Some(reader.next_string::<Cow<'_, str>>()?);
                } else {
                    reader.skip_value().ok()?;
                }
            }
            let text = text?;
            let from = if line == self.span.line {
                self.span.column.checked_sub(1)?
            } else {
                0
            };
            let until = if line == self.span.end_line {
                self.span.end_column.checked_sub(1)?
            } else {
                text.chars().count() as u64
            };
            original.extend(
                text.chars()
                    .skip(usize::try_from(from).ok()?)
                    .take(usize::try_from(until.checked_sub(from)?).ok()?),
            );
            if line < self.span.end_line {
                original.push('\n');
            }
            line = line.checked_add(1)?;
        }
        (line == self.span.end_line.checked_add(1)? && original.len() as u64 == self.span.end - self.span.start)
            .then_some(original)
    }
}

/// Reads a list of span objects of rustc. `None` for a list with another shape than in rustc: a value that is no object,
/// an `is_primary` that is no boolean, or a span whose start comes after its end.
fn spans(reader: &mut Reader<'_>) -> Option<Vec<Spanned>> {
    if reader.next_event().ok()? != Some(Event::ArrayStart) {
        return None;
    }
    let mut spans = Vec::new();
    loop {
        match reader.next_event().ok()? {
            Some(Event::ArrayEnd) => return Some(spans),
            Some(Event::ObjectStart) => {}
            _ => return None,
        }
        let offset = reader.offset();
        let mut lines = 0..0;
        let (mut span, mut primary, mut machine, mut replacement) = (Span::default(), false, false, None);
        let mut expanded = false;
        loop {
            let key = match reader.next_event().ok()? {
                Some(Event::Key(key)) => key.decode(),
                Some(Event::ObjectEnd) => break,
                _ => return None,
            };
            match key.as_ref() {
                "text" => {
                    let start = reader.offset();
                    reader.skip_value().ok()?;
                    lines = start..reader.offset();
                }
                "file_name" => span.file = reader.next_string()?,
                "byte_start" => span.start = reader.next_u64()?,
                "byte_end" => span.end = reader.next_u64()?,
                "line_start" => span.line = reader.next_u64()?,
                "column_start" => span.column = reader.next_u64()?,
                "line_end" => span.end_line = reader.next_u64()?,
                "column_end" => span.end_column = reader.next_u64()?,
                "is_primary" => match reader.next_event().ok()? {
                    Some(Event::Bool(value)) => primary = value,
                    _ => return None,
                },
                "suggested_replacement" => replacement = reader.next_nullable()?,
                "suggestion_applicability" => {
                    machine = reader.next_nullable::<Cow<'_, str>>()?.as_deref() == Some("MachineApplicable")
                }
                "expansion" => match reader.next_event().ok()? {
                    Some(Event::Null) => {}
                    Some(Event::ObjectStart) => {
                        expanded = true;
                        while reader.next_key()?.is_some() {
                            reader.skip_value().ok()?;
                        }
                    }
                    _ => return None,
                },
                _ => reader.skip_value().ok()?,
            }
        }
        if span.start > span.end {
            return None;
        }
        spans.push(Spanned {
            offset,
            lines,
            span,
            primary,
            replacement,
            machine,
            expanded,
        });
    }
}

/// Writes `diagnostics` as one text: the object of each, as rustc wrote it, on a line of its own.
pub fn encode(diagnostics: &[Reported], e: &mut Writer<'_, impl digest::Sink>) {
    e.count(diagnostics.iter().map(|diagnostic| diagnostic.json().len() + 1).sum());
    for diagnostic in diagnostics {
        e.raw(diagnostic.json().as_bytes());
        e.raw(b"\n");
    }
}

/// Reads the diagnostics that [`encode`] wrote. They share one buffer.
pub fn decode(d: &mut Decoder<'_>) -> Option<Vec<Reported>> {
    let text = d.str()?;
    if text.is_empty() {
        return Some(Vec::new());
    }
    let (text, mut start) = (Arc::<str>::from(text), 0);
    let mut diagnostics = Vec::new();
    for line in text.split_terminator('\n') {
        diagnostics.push(Reported::new(Arc::clone(&text), start, &top(line.as_bytes())?));
        start += line.len() + 1;
    }
    Some(diagnostics)
}

#[cfg(test)]
mod tests;
