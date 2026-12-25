//! Convert between LSP positions and rsc byte ranges. CRLF is one line break.
//! Count non-ASCII units once so a long line of findings cannot force quadratic scans.

use super::message::{fields, object, string};
use crate::format::json::{Event, Reader, Writer};
use std::ops::Range;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Encoding {
    Utf8,
    #[default]
    Utf16,
}

impl Encoding {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16 => "utf-16",
        }
    }
}

pub(super) struct Lines<'a> {
    text: &'a str,
    encoding: Encoding,
    starts: Vec<usize>,
    extra: Vec<(usize, usize)>,
}

impl<'a> Lines<'a> {
    pub(super) fn new(text: &'a str, encoding: Encoding) -> Self {
        let mut starts = vec![0];
        let mut extra = Vec::new();
        let mut bytes = 0;
        for (at, c) in text.char_indices() {
            if c == '\n' || c == '\r' && text.as_bytes().get(at + 1) != Some(&b'\n') {
                starts.push(at + 1);
            } else if encoding == Encoding::Utf16 && !c.is_ascii() {
                bytes += c.len_utf8() - c.len_utf16();
                extra.push((at + c.len_utf8(), bytes));
            }
        }
        Self {
            text,
            encoding,
            starts,
            extra,
        }
    }

    fn units(&self, at: usize) -> usize {
        let count = self.extra.partition_point(|&(end, _)| end <= at);
        at - count.checked_sub(1).map_or(0, |i| self.extra[i].1)
    }

    fn end(&self, line: usize) -> usize {
        let Some(&next) = self.starts.get(line + 1) else {
            return self.text.len();
        };
        next - 1 - usize::from(next >= 2 && self.text.as_bytes()[next - 2..next] == *b"\r\n")
    }

    pub(super) fn position(&self, offset: usize) -> (usize, usize) {
        let line = self.starts.partition_point(|&start| start <= offset) - 1;
        (
            line,
            self.units(offset.min(self.end(line))) - self.units(self.starts[line]),
        )
    }

    pub(super) fn width(&self, line: usize) -> usize {
        self.units(self.end(line)) - self.units(self.starts[line])
    }

    pub(super) fn offset(&self, line: usize, column: usize) -> Option<usize> {
        let &start = self.starts.get(line)?;
        let end = self.end(line);
        if self.encoding == Encoding::Utf8 {
            let at = start.saturating_add(column).min(end);
            return self.text.is_char_boundary(at).then_some(at);
        }
        let mut left = column;
        for (i, c) in self.text.get(start..end)?.char_indices() {
            if left == 0 {
                return Some(start + i);
            }
            left = left.checked_sub(c.len_utf16())?;
        }
        Some(end)
    }

    /// The bytes between two protocol positions. A range can end behind the last line. Then it ends with the text.
    pub(super) fn bytes(&self, points: [(usize, usize); 2]) -> Option<Range<usize>> {
        let end = (points[1].0 >= self.starts.len()).then_some(self.text.len());
        let at = |(line, column)| self.offset(line, column);
        Some(at(points[0])?..end.or_else(|| at(points[1]))?)
    }

    pub(super) fn range(&self, out: &mut Writer, bytes: Range<usize>) {
        range(out, [self.position(bytes.start), self.position(bytes.end)]);
    }
}

/// A protocol range from the line and the column of its start and of its end.
pub(super) fn range(out: &mut Writer, points: [(usize, usize); 2]) {
    out.object_start();
    for (key, place) in ["start", "end"].into_iter().zip(points) {
        out.key(key);
        point(out, place);
    }
    out.object_end();
}

/// A protocol position from its line and its column.
pub(super) fn point(out: &mut Writer, (line, column): (usize, usize)) {
    out.object_start();
    out.key("line");
    out.u64(line as u64);
    out.key("character");
    out.u64(column as u64);
    out.object_end();
}

pub(super) fn positions(value: &str) -> Option<Vec<(usize, usize)>> {
    let mut reader = Reader::new(value.as_bytes()).ok()?;
    if reader.next_event().ok()?? != Event::ArrayStart {
        return None;
    }
    let mut remaining = 32_usize;
    reader.array(|reader, event| {
        remaining = remaining.checked_sub(1)?;
        if event != Event::ObjectStart {
            return None;
        }
        let [line, column] = fields(reader, ["line", "character"])?;
        Some((line?.parse().ok()?, column?.parse().ok()?))
    })
}

pub(super) fn position(value: &str) -> Option<(usize, usize)> {
    let [line, column] = object(value, ["line", "character"])?;
    Some((line?.parse().ok()?, column?.parse().ok()?))
}

/// The start and the end of a protocol range.
pub(super) fn points(value: &str) -> Option<[(usize, usize); 2]> {
    let [start, end] = object(value, ["start", "end"])?;
    Some([position(start?)?, position(end?)?])
}

/// A batch applies in order. Its owner discards the document if any edit fails.
pub(super) fn change(text: &mut String, encoding: Encoding, changes: &str) -> Option<()> {
    let mut reader = Reader::new(changes.as_bytes()).ok()?;
    if reader.next_event().ok()?? != Event::ArrayStart {
        return None;
    }
    let mut work = 16 * 1024 * 1024_usize;
    for i in 0..=256 {
        match reader.next_event().ok()?? {
            Event::ArrayEnd if i > 0 => return Some(()),
            Event::ObjectStart if i < 256 => {}
            _ => return None,
        }
        let [replacement, range] = fields(&mut reader, ["text", "range"])?;
        let replacement = string(replacement?)?;
        work = work.checked_sub(text.len() + replacement.len())?;
        let bytes = match range {
            Some(range) => Lines::new(text, encoding).bytes(points(range)?)?,
            None => 0..text.len(),
        };
        if bytes.start > bytes.end || text.len() - bytes.len() + replacement.len() > super::SOURCE_BYTES {
            return None;
        }
        text.replace_range(bytes, &replacement);
    }
    None
}
