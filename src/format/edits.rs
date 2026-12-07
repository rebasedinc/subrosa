//! The edit set of an agent: JSON Lines, one object for each file, with exactly the
//! members `path`, `base`, and `content`. A blank line holds no edit. A base is a SHA-256, which each host computes with
//! no tool of subrosa. An edit set is text, so a file of other bytes takes no edit. The journal of an edit revision
//! is a record of the store.

use super::{
    json::{ErrorKind, Event, lines},
    record::{self, Kind},
    state::{Decoder, Writer},
};
use crate::digest::{B3, Sha256};

/// Reads an editor request. Only a document check accepts a version, which requires a nonempty file path.
pub fn document(bytes: &[u8], check: bool) -> Option<(std::borrow::Cow<'_, str>, Option<i32>)> {
    let mut reader = super::json::Reader::new(bytes).ok()?;
    if reader.next_event().ok()? != Some(Event::ObjectStart) {
        return None;
    }
    let (mut path, mut version, mut buildfile) = (None, None, false);
    loop {
        match reader.next_event().ok()?? {
            Event::Key(key) if path.is_none() && (key.is("path") || key.is("buildfile")) => {
                buildfile = key.is("buildfile");
                let Event::Str(file) = reader.next_event().ok()?? else {
                    return None;
                };
                path = Some(file.decode());
            }
            Event::Key(key) if check && version.is_none() && key.is("version") => {
                let Event::Number(number) = reader.next_event().ok()?? else {
                    return None;
                };
                version = Some(number.lexeme().parse().ok()?);
            }
            Event::ObjectEnd => break,
            _ => return None,
        }
    }
    if reader.next_event().ok()?.is_some() || (version.is_some() && (buildfile || path.as_ref()?.is_empty())) {
        return None;
    }
    Some((path?, version))
}

/// One edit, as its line gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// The file: relative to the root, or absolute.
    pub path: String,
    /// The SHA-256 of the bytes that the edit replaces, or `None` for a new file.
    pub base: Option<Sha256>,
    /// The new text of the file, or `None` to remove it.
    pub content: Option<String>,
}

/// Each edit of `input`, in order.
///
/// # Errors
///
/// The number of the first line that holds no edit, from 1, and the cause: bytes that are not UTF-8, no object, a member
/// that is missing, another member, a member twice, a base that is no SHA-256 in its one spelling, or a deletion of a new
/// file. An input with no edit is an error of line 1.
pub fn read(input: &[u8]) -> Result<Vec<Edit>, (usize, String)> {
    let mut edits = Vec::new();
    for line in lines(input) {
        edits.push(edit(line.bytes).map_err(|cause| {
            (
                1 + input[..line.offset].iter().filter(|&&byte| byte == b'\n').count(),
                cause,
            )
        })?);
    }
    if edits.is_empty() {
        return Err((1, "the edit set holds no edit".to_owned()));
    }
    Ok(edits)
}

/// The edit of one line, or the cause of its error.
fn edit(line: &[u8]) -> Result<Edit, String> {
    let invalid = |error: super::json::Error| match error.kind {
        ErrorKind::InvalidUtf8 | ErrorKind::LoneSurrogate => {
            "it is not UTF-8: an edit set holds text only, so a file of other bytes takes no edit".to_owned()
        }
        _ => format!("it is no JSON: {}", error.message()),
    };
    let mut reader = super::json::Reader::new(line).map_err(invalid)?;
    if reader.next_event().map_err(invalid)? != Some(Event::ObjectStart) {
        return Err("it is no object".to_owned());
    }
    let (mut path, mut base, mut content) = (None, None, None);
    loop {
        let key = match reader.next_event().map_err(invalid)? {
            Some(Event::Key(key)) => key.decode(),
            Some(Event::ObjectEnd) => break,
            _ => return Err("it is no object".to_owned()),
        };
        let slot = match key.as_ref() {
            "path" => &mut path,
            "base" => &mut base,
            "content" => &mut content,
            _ => return Err(format!("it has the member `{key}`, which no edit has")),
        };
        if slot.is_some() {
            return Err(format!("it has the member `{key}` twice"));
        }
        let value = match reader.next_event().map_err(invalid)? {
            Some(Event::Str(text)) => Some(text.decode()),
            Some(Event::Null) => None,
            _ => return Err(format!("its `{key}` is no string or `null`")),
        };
        *slot = Some(value);
    }
    reader.next_event().map_err(invalid)?;
    let missing = |key: &str| format!("it has no member `{key}`");
    let path = path.ok_or_else(|| missing("path"))?.filter(|path| !path.is_empty());
    let path = path.ok_or_else(|| "its `path` is no file".to_owned())?;
    let base = (base.ok_or_else(|| missing("base"))?)
        .map(|base| {
            (base.parse::<Sha256>()).map_err(|_| "its `base` is no `sha256:` and 64 lowercase hex digits".to_owned())
        })
        .transpose()?;
    let content = content.ok_or_else(|| missing("content"))?;
    if base.is_none() && content.is_none() {
        return Err("it removes a new file: a deletion needs the base of its file".to_owned());
    }
    Ok(Edit {
        path: path.into_owned(),
        base,
        content: content.map(std::borrow::Cow::into_owned),
    })
}

/// The store kind and format version of an edit journal.
pub const JOURNAL: (Kind, u8) = (Kind::EditJournal, 1);

/// What an edit of a revision left at its file, which a recovery compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrote {
    /// No file: the edit removed it.
    Nothing,
    /// The bytes of this digest.
    Bytes(B3),
    /// The bytes of a write that comes after the journal, such as the lock that the check of a round of `sr fix` writes.
    Later,
}

/// The journal of an edit revision that a command wrote and has not settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    /// The process ID of the command, which names its temporary files beside each file of the set.
    pub process: u32,
    /// Each file: its path relative to the root with `/`, what the revision left there, and the bytes that it gives
    /// back, or `None` to remove the file.
    pub files: Vec<(String, Wrote, Option<Vec<u8>>)>,
}

/// The record of `journal`.
#[must_use]
pub fn journal(journal: &Journal) -> Vec<u8> {
    let mut w = Writer::into(record::start(JOURNAL));
    w.u32(journal.process);
    w.seq(&journal.files, |w, (path, wrote, old)| {
        w.str(path);
        match wrote {
            Wrote::Nothing => w.tag(0),
            Wrote::Bytes(digest) => {
                w.tag(1);
                w.digest(digest);
            }
            Wrote::Later => w.tag(2),
        }
        w.option(old.as_ref(), |w, old| w.bytes(old));
    });
    record::seal(w.finish())
}

/// The journal that the record `bytes` holds in its one encoding, else `None`.
#[must_use]
pub fn journaled(bytes: &[u8]) -> Option<Journal> {
    let mut d = Decoder::new(record::open(bytes, JOURNAL)?);
    let process = d.u32()?;
    let files = d.seq(|d| {
        let path = d.str()?.to_owned();
        let wrote = match d.u8()? {
            0 => Wrote::Nothing,
            1 => Wrote::Bytes(d.digest()?),
            2 => Wrote::Later,
            _ => return None,
        };
        let old = d.option(|d| d.bytes().map(<[u8]>::to_vec))?;
        Some((path, wrote, old))
    })?;
    d.rest().is_empty().then_some(Journal { process, files })
}

#[cfg(test)]
mod tests;
