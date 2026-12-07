//! Rendering fuzz target. Any diagnostic renders for people, with and without
//! color, and as JSON, without a panic. Human output holds no terminal controls
//! except the SGR codes of `sr`. The JSON parses, and the line of each label is
//! in the source.
//!
//! The first character of the input separates the rest into fields:
//! - words
//! - the source text
//! - the message
//! - the source name
//! - the note
//! - the help
//! - one message for each label
//!
//! A missing field is empty.
//!
//! In the words, `^S..E` adds a primary label over bytes `S..E`, and `-S..E`
//! adds a secondary one. The range can be anything: reversed, empty, past the
//! end, or inside a character. There are at most eight labels. The words
//! `warning`, `note`, `help`, and `nosource` shape the rest. Other words have
//! no effect.

#![no_main]

use std::ops::Range;

use subrosa::{
    cli::{render, term::Style},
    diagnostic::Diagnostic,
    format::json::{Event, Reader},
};

fn run(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let mut chars = text.chars();
    let fields: Vec<&str> = match chars.next() {
        Some(separator) => chars.as_str().split(separator).collect(),
        None => Vec::new(),
    };
    let source = field(&fields, 1);
    let diagnostic = diagnostic(&fields);
    let plain = render::human(&diagnostic, Style { color: false });
    assert!(plain.chars().all(is_safe), "a terminal control in {plain:?}");
    let colored = render::human(&diagnostic, Style { color: true });
    assert_eq!(without_sgr(&colored), plain, "color added more than SGR codes");
    let lines = label_lines(&render::json(&diagnostic));
    let labelled = if diagnostic.source.is_some() {
        diagnostic.labels.len()
    } else {
        0
    };
    assert_eq!(lines.len(), labelled, "a line for each label");
    let line_count = source.split('\n').count();
    for line in lines {
        assert!(
            (1..=line_count).contains(&line),
            "line {line} is outside a source of {line_count} lines"
        );
    }
}

fn field<'a>(fields: &[&'a str], index: usize) -> &'a str {
    fields.get(index).copied().unwrap_or_default()
}

fn diagnostic(fields: &[&str]) -> Diagnostic {
    let field = |index| field(fields, index);
    let words: Vec<&str> = field(0).split_whitespace().collect();
    let mut diagnostic = if words.contains(&"warning") {
        Diagnostic::warning("SR0000", field(2))
    } else {
        Diagnostic::error("SR0000", field(2))
    };
    if !words.contains(&"nosource") {
        diagnostic = diagnostic.with_source(field(3), field(1));
    }
    if words.contains(&"note") {
        diagnostic = diagnostic.note(field(4));
    }
    if words.contains(&"help") {
        diagnostic = diagnostic.help(field(5));
    }
    let labels = words.iter().filter_map(|word| label(word)).take(8);
    for (index, (primary, span)) in labels.enumerate() {
        let message = field(6 + index);
        diagnostic = if primary {
            diagnostic.label(span, message)
        } else {
            diagnostic.secondary(span, message)
        };
    }
    diagnostic
}

fn label(word: &str) -> Option<(bool, Range<usize>)> {
    let (primary, span) = match word.split_at_checked(1)? {
        ("^", span) => (true, span),
        ("-", span) => (false, span),
        _ => return None,
    };
    let (start, end) = span.split_once("..")?;
    Some((primary, start.parse().ok()?..end.parse().ok()?))
}

fn label_lines(json: &str) -> Vec<usize> {
    let mut reader = Reader::new(json.as_bytes()).unwrap_or_else(|error| panic!("{error}: {json}"));
    let mut lines = Vec::new();
    let mut line_key = false;
    while let Some(event) = reader.next_event().unwrap_or_else(|error| panic!("{error}: {json}")) {
        if line_key && let Event::Number(number) = event {
            let line = number.as_u64().expect("a line is an integer");
            lines.push(usize::try_from(line).expect("a line fits in usize"));
        }
        line_key = matches!(event, Event::Key(key) if key.is("line"));
    }
    lines
}

fn is_safe(c: char) -> bool {
    let control = matches!(c, '\0'..='\u{1f}' | '\u{7f}'..='\u{9f}');
    let bidi = matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    c == '\n' || !(control || bidi)
}

/// `text` without its SGR codes (`ESC [ digits and ; m`), which must be the
/// only escapes in it.
fn without_sgr(text: &str) -> String {
    let mut pieces = text.split('\u{1b}');
    let mut out = pieces.next().unwrap_or_default().to_owned();
    for piece in pieces {
        let (parameters, rest) = piece
            .strip_prefix('[')
            .and_then(|code| code.split_once('m'))
            .unwrap_or_else(|| panic!("a non-SGR escape in {text:?}"));
        assert!(
            parameters.chars().all(|c| c.is_ascii_digit() || c == ';'),
            "a non-SGR escape in {text:?}"
        );
        out.push_str(rest);
    }
    out
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
