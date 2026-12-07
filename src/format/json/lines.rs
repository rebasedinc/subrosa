//! JSON Lines: one JSON document per line.

use super::{Error, Event, Reader};

/// One non-blank line of a JSON Lines input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line<'a> {
    /// Where the line starts in the input.
    pub offset: usize,
    /// The line without its line ending (`\n` or `\r\n`).
    pub bytes: &'a [u8],
}

impl<'a> Line<'a> {
    /// A reader over the line's document.
    ///
    /// # Errors
    ///
    /// Fails like [`Reader::new`].
    pub fn reader(&self) -> Result<Reader<'a>, Error> {
        Reader::new(self.bytes)
    }
}

/// The reader of the one object on the line `line` of a record, after its `{`. `None` for a line that is no object.
pub fn object(line: &[u8]) -> Option<Reader<'_>> {
    let mut reader = Reader::new(line).ok()?;
    (reader.next_event().ok()? == Some(Event::ObjectStart)).then_some(reader)
}

/// The type of the record on `line`: its one object, whose first member `type` names it.
pub fn record_type(line: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
    let mut reader = object(line)?;
    (reader.next_key()?? == "type").then(|| reader.next_string()).flatten()
}

/// The lines of `input` that hold a document, in order. Lines are split at
/// `\n`, a `\r` before it belongs to the line ending, and lines of only
/// spaces and tabs are blank and skipped. The last line needs no `\n`.
pub fn lines(input: &[u8]) -> impl Iterator<Item = Line<'_>> {
    let mut next = 0;
    input.split(|&byte| byte == b'\n').filter_map(move |line| {
        let offset = next;
        next += line.len() + 1;
        let bytes = line.strip_suffix(b"\r").unwrap_or(line);
        let blank = bytes.iter().all(|&byte| byte == b' ' || byte == b'\t');
        (!blank).then_some(Line { offset, bytes })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Contract: `lines` yields each line that holds a document, with the offset where it starts and without its line
    /// ending. It skips blank lines, and the last line needs no newline. Catches blank lines yielded as documents,
    /// offsets that drop the bytes of a line ending, and a `\r` left on the line. Oracle: offsets derived by hand: the
    /// object starts at byte 1, the blank line is 10..12, and `[2]` starts at 13.
    #[test]
    fn lines_skip_blanks_and_keep_offsets() {
        let found: Vec<(usize, &[u8])> = lines(b"\n{\"a\":1}\r\n  \n[2]")
            .map(|line| (line.offset, line.bytes))
            .collect();
        assert_eq!(found, [(1, &b"{\"a\":1}"[..]), (13, &b"[2]"[..])]);
    }
}
