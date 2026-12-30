//! Convert between LSP positions and rsc byte ranges. CRLF is one line break.
//! Count non-ASCII units once so a long line of findings cannot force quadratic scans.

use super::message::{fields, object, string};
use super::{Error, Fault};
use crate::format::json::{Event, Reader, Writer};
use crate::sys::rt;
use std::{ops::Range, sync::OnceLock};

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

/// Positions of one open revision. A request without positions needs no table.
pub(super) struct Index {
    encoding: Encoding,
    budget: rt::Budget,
    table: OnceLock<Table>,
}

struct Table {
    starts: Vec<usize, rt::Charge>,
    // Byte offset after each non-ASCII character and the cumulative excess of bytes over UTF-16 units.
    extra: Vec<(usize, usize), rt::Charge>,
}

fn reserve<T>(values: &mut Vec<T, rt::Charge>, additional: usize) -> Result<(), Error> {
    rt::Charge::grow(values, additional).map_err(|_| Error::Limit("editor bytes"))
}

/// Replace an index range under the same charge. The caller already shifted the offsets of the suffix.
fn replace<T: Copy>(values: &mut Vec<T, rt::Charge>, range: Range<usize>, new: &[T]) -> Result<(), Error> {
    let old = values.len();
    let end = range.start + new.len();
    if end != range.end {
        if new.len() > range.len() {
            reserve(values, new.len() - range.len())?;
            values.extend_from_slice(&new[range.len()..]);
        }
        values.copy_within(range.end..old, end);
        values.truncate(old - range.len() + new.len());
    }
    values[range.start..end].copy_from_slice(new);
    Ok(())
}

impl Index {
    pub(super) fn new(encoding: Encoding, budget: &rt::Budget) -> Self {
        Self {
            encoding,
            budget: budget.clone(),
            table: OnceLock::new(),
        }
    }

    pub(super) fn lines<'a>(&'a self, text: &'a str) -> Result<Lines<'a>, Error> {
        let table = match self.table.get() {
            Some(table) => table,
            None => {
                let mut table = Table::empty(&self.budget);
                reserve(&mut table.starts, 1)?;
                table.starts.push(0);
                table.scan(text, 0..text.len(), self.encoding, 0)?;
                self.table.get_or_init(|| table)
            }
        };
        Ok(Lines {
            text,
            starts: &table.starts,
            extra: &table.extra,
        })
    }

    fn replace(&mut self, text: &mut String, bytes: Range<usize>, replacement: &str) -> Result<(), Error> {
        // Only the preceding CR can join a new LF or lose its old LF.
        let from = bytes.start - usize::from(text.as_bytes()[..bytes.start].ends_with(b"\r"));
        let end = bytes.start + replacement.len();
        let old = bytes.end;
        text.replace_range(bytes, replacement);
        let Some(table) = self.table.get_mut() else {
            return Ok(());
        };
        let starts = table.starts.partition_point(|&at| at <= from)..table.starts.partition_point(|&at| at <= old);
        let extra =
            table.extra.partition_point(|&(at, _)| at <= from)..table.extra.partition_point(|&(at, _)| at <= old);
        let before = |i| table.extra[..i].last().map_or(0, |&(_, n)| n);
        let (base, was) = (before(extra.start), before(extra.end));
        let mut new = Table::empty(&self.budget);
        let now = new.scan(text, from..end, self.encoding, base)?;
        if old != end {
            for at in &mut table.starts[starts.end..] {
                *at = *at - old + end;
            }
        }
        if old != end || was != now {
            for (at, n) in &mut table.extra[extra.end..] {
                *at = *at - old + end;
                *n = *n - was + now;
            }
        }
        replace(&mut table.starts, starts, &new.starts)?;
        replace(&mut table.extra, extra, &new.extra)
    }
}

impl Table {
    fn empty(budget: &rt::Budget) -> Self {
        Self {
            starts: budget.empty(),
            extra: budget.empty(),
        }
    }

    fn scan(&mut self, text: &str, range: Range<usize>, encoding: Encoding, mut excess: usize) -> Result<usize, Error> {
        for (offset, c) in text.get(range.clone()).ok_or(Error::Stale)?.char_indices() {
            let at = range.start + offset;
            if c == '\n' || c == '\r' && text.as_bytes().get(at + 1) != Some(&b'\n') {
                reserve(&mut self.starts, 1)?;
                self.starts.push(at + 1);
            } else if encoding == Encoding::Utf16 && !c.is_ascii() {
                reserve(&mut self.extra, 1)?;
                excess += c.len_utf8() - c.len_utf16();
                self.extra.push((at + c.len_utf8(), excess));
            }
        }
        Ok(excess)
    }
}

pub(super) struct Lines<'a> {
    text: &'a str,
    starts: &'a [usize],
    extra: &'a [(usize, usize)],
}

impl Lines<'_> {
    pub(super) fn empty() -> Self {
        Self {
            text: "",
            starts: &[0],
            extra: &[],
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
        let units = self.units(start).saturating_add(column).min(self.units(end));
        let count = self.extra.partition_point(|&(at, excess)| at - excess <= units);
        let at = units + self.extra[..count].last().map_or(0, |&(_, excess)| excess);
        self.text.is_char_boundary(at).then_some(at)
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
pub(super) fn change(text: &mut String, index: &mut Index, changes: &str) -> Result<(), Fault> {
    let mut reader = Reader::new(changes.as_bytes()).map_err(|_| Fault::PARAMS)?;
    if reader.next_event().ok().flatten() != Some(Event::ArrayStart) {
        return Err(Fault::PARAMS);
    }
    let mut work = 16 * 1024 * 1024_usize;
    for i in 0..=256 {
        match reader.next_event().ok().flatten() {
            Some(Event::ArrayEnd) if i > 0 => return Ok(()),
            Some(Event::ObjectStart) if i < 256 => {}
            _ => return Err(Fault::PARAMS),
        }
        let [replacement, range] = fields(&mut reader, ["text", "range"]).ok_or(Fault::PARAMS)?;
        let replacement = replacement.and_then(string).ok_or(Fault::PARAMS)?;
        work = work.checked_sub(text.len() + replacement.len()).ok_or(Fault::PARAMS)?;
        let bytes = match range {
            Some(range) => index
                .lines(text)?
                .bytes(points(range).ok_or(Fault::PARAMS)?)
                .ok_or(Fault::PARAMS)?,
            None => 0..text.len(),
        };
        if bytes.start > bytes.end || text.len() - bytes.len() + replacement.len() > super::SOURCE_BYTES {
            return Err(Fault::PARAMS);
        }
        if range.is_none() {
            index.table.take();
        }
        index.replace(text, bytes, &replacement)?;
    }
    Err(Fault::PARAMS)
}
