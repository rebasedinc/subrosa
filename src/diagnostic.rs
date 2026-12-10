//! Diagnostics: what went wrong, where, why, and what to do next.
//!
//! Each problem that a user sees is a [`Diagnostic`]. The CLI shows it in the
//! layout of rustc for people, and as a JSON record for tools. Libraries (the
//! JSON, TOML, and SemVer readers) return typed errors with offsets or spans.
//! The code that reads a file for the user turns these errors into diagnostics.

use std::ops::Range;

use crate::{
    digest::Sink,
    format::state::{Decoder, Persist, Writer},
};

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// The operation failed.
    Error,
    /// The operation continued, but something needs attention.
    Warning,
}

impl Severity {
    /// The word printed before the message.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// A source text that labels point into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// How the source is named in the location line, such as `subrosa.toml`.
    pub name: String,
    /// The full text.
    pub text: String,
}

/// A span of the source with a short message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    /// Byte range in the source.
    pub span: Range<usize>,
    /// Printed next to the underline. It can be empty.
    pub message: String,
    /// The primary label marks the problem. Other labels give context.
    pub primary: bool,
}

/// A problem report. It boxes its [`Report`] to stay one pointer wide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic(Box<Report>);

/// The contents of a [`Diagnostic`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// How serious it is.
    pub severity: Severity,
    /// The stable code (`SR0002`), explained by `sr explain`.
    pub code: &'static str,
    /// One sentence saying what went wrong.
    pub message: String,
    /// The text the labels point into, if any.
    pub source: Option<Source>,
    /// Underlined spans of `source`.
    pub labels: Vec<Label>,
    /// Why it happened: causes and context, in order.
    pub notes: Vec<String>,
    /// What to do about it.
    pub help: Vec<String>,
}

impl std::ops::Deref for Diagnostic {
    type Target = Report;

    fn deref(&self) -> &Report {
        &self.0
    }
}

impl std::ops::DerefMut for Diagnostic {
    fn deref_mut(&mut self) -> &mut Report {
        &mut self.0
    }
}

impl Diagnostic {
    /// The heap bytes that the diagnostic owns.
    pub(crate) fn allocated(&self) -> usize {
        size_of::<Report>()
            + self.message.capacity()
            + self
                .source
                .as_ref()
                .map_or(0, |source| source.name.capacity() + source.text.capacity())
            + self.labels.capacity() * size_of::<Label>()
            + self.labels.iter().map(|label| label.message.capacity()).sum::<usize>()
            + (self.notes.capacity() + self.help.capacity()) * size_of::<String>()
            + self.notes.iter().chain(&self.help).map(String::capacity).sum::<usize>()
    }

    /// An error with a code.
    pub fn error(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(Severity::Error, code, message)
    }

    /// A warning with a code.
    pub fn warning(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, code, message)
    }

    /// A new diagnostic. A code of the class SR9 marks a bug in subrosa, so its help names the command that reports it.
    fn new(severity: Severity, code: &'static str, message: impl Into<String>) -> Self {
        let help = match code.starts_with("SR9") {
            true => vec![format!("run `sr report {code}` and open its link to report this bug")],
            false => Vec::new(),
        };
        Self(Box::new(Report {
            severity,
            code,
            message: message.into(),
            source: None,
            labels: Vec::new(),
            notes: Vec::new(),
            help,
        }))
    }

    /// Attaches the source text that labels point into.
    #[must_use]
    pub fn with_source(mut self, name: impl Into<String>, text: impl Into<String>) -> Self {
        self.source = Some(Source {
            name: name.into(),
            text: text.into(),
        });
        self
    }

    /// The label that the location of the diagnostic names: the primary label, else the first label.
    pub(crate) fn located(&self) -> Option<&Label> {
        (self.labels.iter().find(|label| label.primary)).or_else(|| self.labels.first())
    }

    /// Adds the primary label.
    #[must_use]
    pub fn label(mut self, span: Range<usize>, message: impl Into<String>) -> Self {
        self.labels.push(Label {
            span,
            message: message.into(),
            primary: true,
        });
        self
    }

    /// Adds a secondary label for context.
    #[must_use]
    pub fn secondary(mut self, span: Range<usize>, message: impl Into<String>) -> Self {
        self.labels.push(Label {
            span,
            message: message.into(),
            primary: false,
        });
        self
    }

    /// Adds a note: a cause or piece of context.
    #[must_use]
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Adds help: what to do next.
    #[must_use]
    pub fn help(mut self, help: impl Into<String>) -> Self {
        self.help.push(help.into());
        self
    }
}

/// The nearest candidate within edit distance 2 of `word`. Ties keep the first candidate.
pub(crate) fn closest<'a>(word: &str, candidates: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut best: Option<(usize, &str)> = None;
    for candidate in candidates {
        let distance = edit_distance(word, candidate);
        if distance <= 2 && best.is_none_or(|(best, _)| distance < best) {
            best = Some((distance, candidate));
        }
    }
    best.map(|(_, candidate)| candidate)
}

/// Levenshtein distance over characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let substitute = diagonal + usize::from(ca != cb);
            diagonal = row[j + 1];
            row[j + 1] = substitute.min(row[j] + 1).min(row[j + 1] + 1);
        }
    }
    row[b.len()]
}

/// `items` for people, joined with `, ` and a last `and`.
pub(crate) fn and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// A number of bytes for people, in the binary unit below 1024 of it: `512 B`, `3.8 GiB`. Each unit truncates.
pub(crate) fn bytes(bytes: u64) -> String {
    let units = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    let Some(at) = (0..units.len()).rev().find(|&at| bytes >= 1 << (10 * (at + 1))) else {
        return format!("{bytes} B");
    };
    let tenths = (u128::from(bytes) * 10) >> (10 * (at + 1));
    format!("{}.{} {}", tenths / 10, tenths % 10, units[at])
}

/// A diagnostic in the engine state, such as a line of the import report that the lowering of a trial keeps. Its code
/// reads back as the code of the surface of that name, so a code that subrosa no longer has does not decode.
impl Persist for Diagnostic {
    fn encode(&self, e: &mut Writer<'_, impl Sink>) {
        e.bool(self.severity == Severity::Error);
        e.str(self.code);
        self.message.encode(e);
        e.option(self.source.as_ref(), |e, source| {
            source.name.encode(e);
            source.text.encode(e);
        });
        e.count(self.labels.len());
        for label in &self.labels {
            label.span.start.encode(e);
            label.span.end.encode(e);
            label.message.encode(e);
            e.bool(label.primary);
        }
        self.notes.encode(e);
        self.help.encode(e);
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        let severity = if d.bool()? { Severity::Error } else { Severity::Warning };
        let code = crate::cli::surface::SURFACE.code(d.str()?)?.code;
        let message = String::decode(d)?;
        let source = d.option(|d| {
            Some(Source {
                name: String::decode(d)?,
                text: String::decode(d)?,
            })
        })?;
        let mut labels = Vec::new();
        for _ in 0..d.count()? {
            let (start, end) = (usize::decode(d)?, usize::decode(d)?);
            labels.push(Label {
                span: start..end,
                message: String::decode(d)?,
                primary: d.bool()?,
            });
        }
        Some(Self(Box::new(Report {
            severity,
            code,
            message,
            source,
            labels,
            notes: Persist::decode(d)?,
            help: Persist::decode(d)?,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract: the edit distance is the Levenshtein distance over characters.
    /// Each insertion, deletion, and substitution costs 1. Hand-derived:
    /// `kitten` to `sitting` is 3. Catches a substitution that costs 2, which
    /// hides close suggestions.
    #[test]
    fn edit_distance_is_levenshtein() {
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(closest("fromat", ["format", "color"].into_iter()), Some("format"));
        assert_eq!(closest("xyz", ["format"].into_iter()), None);
    }
}
