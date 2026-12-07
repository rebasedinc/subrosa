//! Terminal facts and styling: whether to use color, how wide the terminal
//! is, and how many columns text occupies. The only place escape codes are
//! written.

use std::{ffi::OsString, fmt::Write as _, time::Duration};

use super::width_table::{WIDE, ZERO};

/// When to use color, from `--color`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColorChoice {
    /// Color when writing to a terminal and the environment allows it.
    Auto,
    Always,
    Never,
}

impl ColorChoice {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    /// Whether to color a stream, given whether it is a terminal and a lookup
    /// of the environment.
    ///
    /// `auto` follows the conventions. A non-empty `NO_COLOR` disables color. A
    /// `CLICOLOR_FORCE` that is not empty and not `0` enables it. Otherwise
    /// color is on only on a terminal whose `TERM` is not `dumb`.
    pub(crate) fn enabled(self, is_terminal: bool, env: impl Fn(&str) -> Option<OsString>) -> bool {
        let non_empty = |name: &str| env(name).filter(|value| !value.is_empty());
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto if non_empty("NO_COLOR").is_some() => false,
            Self::Auto if non_empty("CLICOLOR_FORCE").is_some_and(|value| value != "0") => true,
            Self::Auto => is_terminal && env("TERM").is_none_or(|term| term != "dumb"),
        }
    }
}

/// The widest `sr` wraps text, even on wider terminals.
pub(crate) const MAX_WIDTH: usize = 100;

/// Returns to the start of the line and clears it, for the live line.
pub(crate) const ERASE_LINE: &str = "\r\x1b[2K";

/// The longest message of a program status report, in bytes of UTF-8.
const STATUS_TEXT: usize = 2048;

/// A root program status report. Holds `state`, whole-percent `progress`, and
/// the UTF-8 `text` message in base64. Each control character of `text` becomes U+FFFD, and the text ends at the last
/// whole character within 2048 bytes.
pub(crate) fn status(state: &str, progress: Option<u64>, text: &str) -> String {
    let mut message = String::new();
    for c in text
        .chars()
        .map(|c| if super::render::is_unsafe(c) { '\u{fffd}' } else { c })
    {
        if message.len() + c.len_utf8() > STATUS_TEXT {
            break;
        }
        message.push(c);
    }
    let progress = progress
        .map(|progress| format!(":progress={progress}"))
        .unwrap_or_default();
    format!(
        "\x1b]7501;state={state}{progress}:msg={}:app={}\x07",
        crate::format::base64::encode(message.as_bytes()),
        crate::PROGRAM
    )
}

/// A duration as people read it: `840µs`, `430ms`, `4.21s`, or `2m 04s`.
/// Each unit truncates, so a value never shows the next unit too early.
pub(crate) fn duration(elapsed: std::time::Duration) -> String {
    let micros = elapsed.as_micros();
    match micros {
        0..1_000 => format!("{micros}µs"),
        1_000..1_000_000 => format!("{}ms", micros / 1_000),
        1_000_000..60_000_000 => format!("{}.{:02}s", micros / 1_000_000, micros / 10_000 % 100),
        _ => format!("{}m {:02}s", micros / 60_000_000, micros / 1_000_000 % 60),
    }
}

/// The status of an operation, its elapsed time, and any details.
pub(super) fn outcome(out: &mut String, check: &str, status: &str, elapsed: Duration, detail: &str) {
    write!(out, "{check:<12} {status:<7} {:>7}", duration(elapsed)).unwrap_or_default();
    if !detail.is_empty() {
        write!(out, "  {detail}").unwrap_or_default();
    }
    out.push('\n');
}

/// A number of things for people: `1 unit`, `2 units`.
pub(crate) fn count(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

/// The width to wrap at, given `COLUMNS`: its value if it is a number of at
/// least 20, otherwise 80, never more than [`MAX_WIDTH`].
pub(crate) fn width(columns: Option<&str>) -> usize {
    columns
        .and_then(|columns| columns.trim().parse::<usize>().ok())
        .filter(|&columns| columns >= 20)
        .unwrap_or(80)
        .min(MAX_WIDTH)
}

/// The number of terminal columns `c` occupies.
pub(crate) fn char_width(c: char) -> usize {
    let code = u32::from(c);
    if code < 0x20 || (0x7f..0xa0).contains(&code) {
        return 0;
    }
    if code < 0x300 {
        return 1;
    }
    if in_ranges(ZERO, code) {
        0
    } else if in_ranges(WIDE, code) {
        2
    } else {
        1
    }
}

/// The number of terminal columns `text` occupies.
pub(crate) fn text_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

fn in_ranges(ranges: &[(u32, u32)], code: u32) -> bool {
    let at = ranges.partition_point(|&(_, end)| end < code);
    ranges.get(at).is_some_and(|&(start, _)| start <= code)
}

/// A text style. Each color has one meaning, and bold marks what to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Paint {
    /// Secondary detail.
    Dim,
    /// The one thing to read.
    Bold,
    /// Error headings.
    RedBold,
    /// The verb of the live line. Near-black on blue from the product palette.
    Accent,
}

impl Paint {
    fn code(self) -> &'static str {
        match self {
            Self::Dim => "2",
            Self::Bold => "1",
            Self::RedBold => "1;31",
            Self::Accent => "1;38;2;10;10;10;48;2;64;116;251",
        }
    }
}

/// Whether output is styled: paints apply when color is on, and text passes
/// through unchanged when it is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    /// Whether escape codes are written.
    pub color: bool,
}

impl Style {
    pub(crate) fn push(self, out: &mut String, paint: Paint, text: &str) {
        if self.color && !text.is_empty() {
            out.write_fmt(format_args!("\x1b[{}m{text}\x1b[0m", paint.code()))
                .unwrap_or_default();
        } else {
            out.push_str(text);
        }
    }
}

/// Wraps `text` at `width` columns, keeping existing line breaks and never
/// splitting words. Lines after the first are prefixed with `indent`.
pub(crate) fn wrap(text: &str, width: usize, indent: &str) -> String {
    let mut out = String::new();
    for (index, paragraph) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
            out.push_str(indent);
        }
        let mut column = if index == 0 { 0 } else { text_width(indent) };
        let mut first = true;
        for word in paragraph.split(' ').filter(|word| !word.is_empty()) {
            let word_width = text_width(word);
            if !first && column + 1 + word_width > width {
                out.push('\n');
                out.push_str(indent);
                column = text_width(indent);
            } else if !first {
                out.push(' ');
                column += 1;
            }
            out.push_str(word);
            column += word_width;
            first = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract: durations adapt their unit and truncate within it.
    /// Catches a wrong unit boundary, rounding up into the next unit, and unpadded seconds.
    /// Oracle: the rule's own examples, and boundaries derived by hand.
    #[test]
    fn durations_read_cleanly() {
        use std::time::Duration;
        let cases = [
            (Duration::from_micros(840), "840µs"),
            (Duration::from_micros(999), "999µs"),
            (Duration::from_millis(1), "1ms"),
            (Duration::from_micros(430_999), "430ms"),
            (Duration::from_millis(4_219), "4.21s"),
            (Duration::from_millis(59_999), "59.99s"),
            (Duration::from_secs(60), "1m 00s"),
            (Duration::from_secs(124), "2m 04s"),
        ];
        for (elapsed, shown) in cases {
            assert_eq!(super::duration(elapsed), shown);
        }
    }

    /// Contract (OSC 7501 revision 0.2): each report addresses the root record. It
    /// includes state, optional whole-percent progress, the UTF-8 message in standard base64, and `app=sr`. Each
    /// control character of the message becomes U+FFFD, and the message ends at the last whole character within 2048
    /// bytes. Catches a control that reaches the terminal, which then drops the report, a message past its limit, a
    /// split character, and base64 without padding. Oracle: the base64 of Python for `a\u{fffd}b\u{fffd}`, and by
    /// hand: 2047 bytes `a` are 682 groups `YWFh`, then `YQ==`. The 2-byte `é` does not fit after them, and of 2049
    /// bytes `a` the first 2048 fit: 682 groups, then `YWE=`.
    #[test]
    fn a_status_report_is_safe_and_short() {
        assert_eq!(
            status("working", Some(37), "a\x1bb\u{202e}"),
            "\x1b]7501;state=working:progress=37:msg=Ye+/vWLvv70=:app=sr\x07"
        );
        let long = format!("{}é", "a".repeat(2047));
        let message = format!("{}YQ==", "YWFh".repeat(682));
        assert_eq!(
            status("done", None, &long),
            format!("\x1b]7501;state=done:msg={message}:app=sr\x07")
        );
        let message = format!("{}YWE=", "YWFh".repeat(682));
        let report = status("done", None, &"a".repeat(2049));
        assert_eq!(report, format!("\x1b]7501;state=done:msg={message}:app=sr\x07"));
    }

    /// Contract: a character's width is the number of terminal columns it uses.
    /// East Asian wide characters and emoji use 2. Combining marks, zero-width
    /// characters, and controls use 0. Oracle: Unicode `EastAsianWidth.txt` and
    /// the general categories. Catches a tab or a combining mark counted as one
    /// column.
    #[test]
    fn display_widths() {
        assert_eq!(text_width("subrosa.toml"), 12);
        assert_eq!(text_width("日本語"), 6);
        assert_eq!(text_width("e\u{301}"), 1, "combining acute accent");
        assert_eq!(text_width("🦀"), 2);
        assert_eq!(text_width("a\u{200b}b"), 2, "zero-width space");
        assert_eq!(text_width("\u{ad}"), 1, "soft hyphen stays visible");
        assert_eq!(char_width('\t'), 0);
    }

    /// Contract: a paint writes ECMA-48 SGR escape codes only when color is on
    /// and the text is not empty. Expected codes come from ECMA-48. Catches
    /// escape codes written around empty text.
    #[test]
    fn styles_only_when_colored() {
        let paint = |color, paint, text| {
            let mut out = String::new();
            Style { color }.push(&mut out, paint, text);
            out
        };
        assert_eq!(paint(false, Paint::RedBold, "error"), "error");
        assert_eq!(paint(true, Paint::RedBold, "error"), "\x1b[1;31merror\x1b[0m");
        assert_eq!(paint(true, Paint::Dim, ""), "");
    }

    /// Contract: `--color` follows the color conventions. From no-color.org, a
    /// non-empty `NO_COLOR` disables color. From bixense.com/clicolors, a
    /// `CLICOLOR_FORCE` that is not empty and not `0` forces it. `TERM=dumb`
    /// disables it on a terminal. `always` and `never` ignore the environment.
    /// Expected values come from these documents. Catches an empty `NO_COLOR`
    /// counted as set, `0` forcing color, and escape codes sent to a dumb
    /// terminal.
    #[test]
    fn color_follows_the_conventions() {
        use ColorChoice::{Always, Auto, Never};
        /// Environment variables set for one case.
        type Vars = &'static [(&'static str, &'static str)];
        let cases: &[(ColorChoice, bool, Vars, bool)] = &[
            (Always, false, &[("NO_COLOR", "1")], true),
            (Never, true, &[("CLICOLOR_FORCE", "1")], false),
            (Auto, true, &[], true),
            (Auto, false, &[], false),
            (Auto, true, &[("NO_COLOR", "1")], false),
            (Auto, true, &[("NO_COLOR", "")], true),
            (Auto, true, &[("NO_COLOR", "1"), ("CLICOLOR_FORCE", "1")], false),
            (Auto, false, &[("CLICOLOR_FORCE", "1")], true),
            (Auto, false, &[("CLICOLOR_FORCE", "0")], false),
            (Auto, false, &[("CLICOLOR_FORCE", "")], false),
            (Auto, true, &[("TERM", "dumb")], false),
            (Auto, true, &[("TERM", "xterm-256color")], true),
            (Auto, false, &[("TERM", "dumb"), ("CLICOLOR_FORCE", "1")], true),
        ];
        for &(choice, is_terminal, vars, expected) in cases {
            let env = |name: &str| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(value))
            };
            assert_eq!(
                choice.enabled(is_terminal, env),
                expected,
                "{choice:?} terminal={is_terminal} {vars:?}"
            );
        }
    }

    /// Contract: `COLUMNS` sets the wrap width when it is a number of at least
    /// 20. Any other value gives 80. Nothing wraps wider than 100. Catches a
    /// missing cap, a missing floor, and garbage accepted.
    #[test]
    fn width_follows_columns() {
        for (columns, expected) in [
            (None, 80),
            (Some("60"), 60),
            (Some(" 72 "), 72),
            (Some("20"), 20),
            (Some("19"), 80),
            (Some("0"), 80),
            (Some("wide"), 80),
            (Some(""), 80),
            (Some("100"), 100),
            (Some("120"), 100),
        ] {
            assert_eq!(width(columns), expected, "COLUMNS={columns:?}");
        }
    }

    /// Contract: `wrap` breaks between words so that no line is wider than
    /// `width`, indents each later line, and keeps existing line breaks.
    /// Hand-derived: `ab cd` is 5 columns, so at width 4 it breaks. Catches a
    /// line one column too wide and a dropped indent.
    #[test]
    fn wrapping_keeps_words_whole() {
        assert_eq!(wrap("one two three four", 9, "  "), "one two\n  three\n  four");
        assert_eq!(wrap("ab cd", 4, ""), "ab\ncd");
        assert_eq!(wrap("ab cd", 5, ""), "ab cd");
        assert_eq!(wrap("a\nb c", 80, ""), "a\nb c");
    }
}
