//! Rendering diagnostics: rustc's layout for people, one JSON record for
//! tools.

use std::fmt::Write as _;

use super::term::{Paint, Style, char_width};
use crate::{
    diagnostic::{Diagnostic, Label, Severity, Source},
    exec::Given,
    format::json::Writer,
};

/// Renders `diagnostic` for a terminal:
///
/// ```text
/// error[SR0103]: unknown key `dependecies` in `[package]`
///  --> subrosa.toml:7:1
///   |
/// 7 | dependecies = { serde = "1" }
///   | ^^^^^^^^^^^ not a package key
///   |
///   = help: did you mean `[deps]`?
/// ```
pub fn human(diagnostic: &Diagnostic, style: Style) -> String {
    let heading = match diagnostic.severity {
        Severity::Error => Paint::RedBold,
        Severity::Warning => Paint::Bold,
    };
    let mut out = String::new();
    style.push(
        &mut out,
        heading,
        &format!("{}[{}]", diagnostic.severity.as_str(), diagnostic.code),
    );
    style.push(&mut out, Paint::Bold, &format!(": {}", sanitize(&diagnostic.message)));
    out.push('\n');

    let lines = diagnostic
        .source
        .as_ref()
        .map(|source| snippet_lines(source, &diagnostic.labels));
    let gutter = lines
        .as_ref()
        .and_then(|lines| lines.last())
        .map_or(1, |line| line.number.checked_ilog10().map_or(1, |log| log as usize + 1));
    let pad = " ".repeat(gutter);

    if let (Some(source), Some(lines)) = (&diagnostic.source, &lines) {
        if let Some(primary) = diagnostic.located() {
            let (line, column) = line_column(&source.text, primary.span.start);
            style.push(&mut out, Paint::Dim, &format!("{pad}--> "));
            write!(out, "{}:{line}:{column}", sanitize(&source.name)).unwrap_or_default();
            out.push('\n');
        }
        style.push(&mut out, Paint::Dim, &format!("{pad} |"));
        out.push('\n');
        let mut previous: Option<usize> = None;
        for line in lines {
            if previous.is_some_and(|previous| line.number > previous + 1) {
                style.push(&mut out, Paint::Dim, "...");
                out.push('\n');
            }
            previous = Some(line.number);
            render_line(&mut out, line, gutter, heading, style);
        }
        if !diagnostic.notes.is_empty() || !diagnostic.help.is_empty() {
            style.push(&mut out, Paint::Dim, &format!("{pad} |"));
            out.push('\n');
        }
    }

    for (kind, texts) in [("note", &diagnostic.notes), ("help", &diagnostic.help)] {
        for text in texts {
            style.push(&mut out, Paint::Dim, &format!("{pad} = "));
            style.push(&mut out, Paint::Bold, &format!("{kind}:"));
            let continuation = " ".repeat(gutter + 4 + kind.len() + 2);
            out.push(' ');
            out.push_str(&sanitize(text).replace('\n', &format!("\n{continuation}")));
            out.push('\n');
        }
    }
    out
}

/// One source line to show, with the labels that fall on it.
struct SnippetLine<'a> {
    number: usize,
    text: String,
    /// `(start column, width, label)`, in display columns.
    marks: Vec<(usize, usize, &'a Label)>,
}

fn snippet_lines<'a>(source: &Source, labels: &'a [Label]) -> Vec<SnippetLine<'a>> {
    let mut lines: Vec<SnippetLine<'a>> = Vec::new();
    for label in labels {
        // A span edge inside a character moves out to that character's edges,
        // so the whole character is shown and marked.
        let start = source.text.floor_char_boundary(label.span.start);
        let line_start = source
            .text
            .get(..start)
            .and_then(|before| before.rfind('\n'))
            .map_or(0, |i| i + 1);
        let line_end = source
            .text
            .get(start..)
            .and_then(|rest| rest.find('\n'))
            .map_or(source.text.len(), |i| start + i);
        let raw_line = source.text.get(line_start..line_end).unwrap_or_default();
        let before = source.text.get(line_start..start).unwrap_or_default();
        let marked = source
            .text
            .get(start..source.text.ceil_char_boundary(label.span.end).clamp(start, line_end))
            .unwrap_or_default();
        let column = display_chars(before).map(char_width).sum();
        let width = display_chars(marked).map(char_width).sum::<usize>().max(1);
        let number = line_column(&source.text, start).0;
        match lines.iter_mut().find(|line| line.number == number) {
            Some(line) => line.marks.push((column, width, label)),
            None => lines.push(SnippetLine {
                number,
                text: display(raw_line),
                marks: vec![(column, width, label)],
            }),
        }
    }
    lines.sort_by_key(|line| line.number);
    for line in &mut lines {
        line.marks.sort_by_key(|&(column, _, _)| column);
    }
    // A gap of exactly one line shows that line: an ellipsis would hide it
    // without saving any space.
    let single_gaps: Vec<usize> = lines
        .windows(2)
        .filter(|pair| pair[1].number == pair[0].number + 2)
        .map(|pair| pair[0].number + 1)
        .collect();
    for number in single_gaps {
        let text = source.text.split('\n').nth(number - 1).unwrap_or_default();
        lines.push(SnippetLine {
            number,
            text: display(text),
            marks: Vec::new(),
        });
    }
    lines.sort_by_key(|line| line.number);
    lines
}

fn render_line(out: &mut String, line: &SnippetLine<'_>, gutter: usize, primary: Paint, style: Style) {
    style.push(out, Paint::Dim, &format!("{:>gutter$} |", line.number));
    if !line.text.is_empty() {
        out.push(' ');
        out.push_str(&line.text);
    }
    out.push('\n');
    if line.marks.is_empty() {
        return;
    }

    let prefix = |out: &mut String| style.push(out, Paint::Dim, &format!("{} |", " ".repeat(gutter)));
    let paint = |label: &Label| if label.primary { primary } else { Paint::Bold };

    // Underlines, with the rightmost message on the same line.
    prefix(out);
    out.push(' ');
    let mut column = 0;
    for &(start, width, label) in &line.marks {
        if start < column {
            continue;
        }
        out.push_str(&" ".repeat(start - column));
        style.push(
            out,
            paint(label),
            &(if label.primary { "^" } else { "-" }).repeat(width),
        );
        column = start + width;
    }
    let (last, rest) = line
        .marks
        .split_last()
        .map_or((None, &[][..]), |(last, rest)| (Some(last), rest));
    if let Some(&(_, _, label)) = last
        && !label.message.is_empty()
    {
        out.push(' ');
        style.push(out, paint(label), &sanitize(&label.message));
    }
    out.push('\n');

    // Other messages hang below their underlines, joined by `|`.
    let hanging: Vec<(usize, &Label)> = rest
        .iter()
        .filter(|(_, _, label)| !label.message.is_empty())
        .map(|&(start, _, label)| (start, label))
        .collect();
    if hanging.is_empty() {
        return;
    }
    let connectors = |out: &mut String, marks: &[(usize, &Label)]| {
        let mut column = 0;
        for &(start, label) in marks {
            out.push_str(&" ".repeat(start.saturating_sub(column)));
            style.push(out, paint(label), "|");
            column = start + 1;
        }
        column
    };
    prefix(out);
    out.push(' ');
    connectors(out, &hanging);
    out.push('\n');
    for index in (0..hanging.len()).rev() {
        prefix(out);
        out.push(' ');
        let column = connectors(out, &hanging[..index]);
        let (start, label) = hanging[index];
        out.push_str(&" ".repeat(start.saturating_sub(column)));
        style.push(out, paint(label), &sanitize(&label.message));
        out.push('\n');
    }
}

/// `text`, safe to write to a terminal. Each character that [`is_unsafe`]
/// rejects becomes U+FFFD, except the `\n` that notes and help continue on.
/// Tabs become four spaces. Each text field of a human diagnostic goes through
/// this function or [`display`]. The styling of `sr` comes after.
fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if is_unsafe(c) => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// Text that rustc rendered, safe to write to a terminal. With `color`, each SGR sequence (`ESC [ … m`, the colors of
/// rustc) stays. Without it, each goes. The text of a dependency is untrusted, so each other character that
/// [`is_unsafe`] rejects becomes U+FFFD, except `\n`. Tabs become four spaces.
pub(crate) fn compiler(text: &str, color: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        if let Some(sequence) = text.get(at..).and_then(sgr) {
            if color {
                out.push_str(sequence);
            }
            // A sequence is ASCII, so each of its bytes is one character.
            chars.nth(sequence.len() - 2);
            continue;
        }
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if is_unsafe(c) => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// The native warning that `given` holds, when its code is one of the surface. `None` for a compiler diagnostic.
pub(super) fn native(given: &Given) -> Option<Diagnostic> {
    let code = super::surface::SURFACE.code(given.reported.code()?)?;
    given.reported.native(code.code)
}

/// The text that rustc rendered for `given`, through [`compiler`], with the [`heading`] of a denied warning.
pub(crate) fn reported(given: &Given, color: bool) -> String {
    match native(given) {
        Some(diagnostic) => heading(human(&diagnostic, Style { color }), given.denied),
        None => heading(compiler(&given.reported.rendered(), color), given.denied),
    }
}

/// `text`, which rustc rendered, with no SGR sequence and no other change: the rendered text of a JSON record, whose
/// escapes make each character safe.
pub(crate) fn uncolored(text: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some((before, from)) = rest.find('\u{1b}').and_then(|at| rest.split_at_checked(at)) {
        out.push_str(before);
        let skip = match sgr(from) {
            Some(sequence) => sequence.len(),
            None => {
                out.push('\u{1b}');
                1
            }
        };
        rest = from.get(skip..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// `text`, which rustc rendered, after [`compiler`] or [`uncolored`]. A warning that the lint severity denies, when
/// `denied` holds, is an error: its heading says `error`, in the red of rustc. rustc writes a warning in yellow, or in
/// bright yellow on Windows.
pub(crate) fn heading(text: String, denied: bool) -> String {
    let mut at = 0;
    while let Some(sequence) = text.get(at..).and_then(sgr) {
        at += sequence.len();
    }
    let denied = denied.then(|| text.split_at_checked(at)).flatten();
    let denied = denied.and_then(|(colors, heading)| {
        let rest = heading.strip_prefix("warning")?;
        let colors = colors
            .replace("\u{1b}[33m", "\u{1b}[91m")
            .replace("\u{1b}[93m", "\u{1b}[91m");
        Some(format!("{colors}error{rest}"))
    });
    denied.unwrap_or(text)
}

/// The SGR sequence at the start of `text`: `ESC [`, digits and `;`, then `m`.
fn sgr(text: &str) -> Option<&str> {
    let body = text.strip_prefix("\u{1b}[")?;
    let end = body.find(|c: char| !(c.is_ascii_digit() || c == ';'))?;
    let (_, rest) = body.split_at_checked(end)?;
    rest.starts_with('m').then(|| text.get(..end + 3))?
}

/// Characters that act on a terminal or on the reading order, and do not show.
/// These are C0 controls, DEL, and C1 controls (escape sequences, BEL, CSI).
/// They are also the bidirectional embeddings, overrides, and isolates of
/// "Trojan Source".
pub(super) fn is_unsafe(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Renders a source line, reserving its byte length before expanding tabs.
fn display(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    shown.extend(display_chars(text));
    shown
}

/// Characters of a source line as displayed: tabs as four spaces, carriage returns
/// dropped, other [`is_unsafe`] characters as U+FFFD. Width-only callers
/// consume the same characters without allocating a string.
fn display_chars(text: &str) -> impl Iterator<Item = char> {
    text.chars().flat_map(|c| {
        let (shown, count) = match c {
            '\t' => (' ', 4),
            '\r' => (c, 0),
            c if is_unsafe(c) => ('\u{fffd}', 1),
            c => (c, 1),
        };
        std::iter::repeat_n(shown, count)
    })
}

/// The 1-based line and column (in characters) of a byte offset. An offset
/// inside a character counts from the start of that character. One past the end
/// counts from the end.
pub(crate) fn line_column(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..text.floor_char_boundary(offset)).unwrap_or_default();
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
    (line, column)
}

/// Renders `diagnostic` as one JSON object, without a trailing newline.
pub fn json(diagnostic: &Diagnostic) -> String {
    let mut w = Writer::new();
    write_json(&mut w, diagnostic);
    w.finish()
}

/// Writes one complete diagnostic into an existing JSON document.
pub(super) fn write_json(w: &mut Writer, diagnostic: &Diagnostic) {
    w.object_start();
    w.key("type");
    w.string("diagnostic");
    w.key("severity");
    w.string(diagnostic.severity.as_str());
    w.key("code");
    w.string(diagnostic.code);
    w.key("message");
    w.string(&diagnostic.message);
    w.key("source");
    match &diagnostic.source {
        Some(source) => w.string(&source.name),
        None => w.null(),
    }
    w.key("labels");
    w.array_start();
    for label in &diagnostic.labels {
        w.object_start();
        w.key("start");
        w.u64(label.span.start as u64);
        w.key("end");
        w.u64(label.span.end as u64);
        if let Some(source) = &diagnostic.source {
            let (line, column) = line_column(&source.text, label.span.start);
            w.key("line");
            w.u64(line as u64);
            w.key("column");
            w.u64(column as u64);
        }
        w.key("message");
        w.string(&label.message);
        w.key("primary");
        w.bool(label.primary);
        w.object_end();
    }
    w.array_end();
    for (key, texts) in [("notes", &diagnostic.notes), ("help", &diagnostic.help)] {
        w.key(key);
        w.strings(texts);
    }
    w.object_end();
}
