//! Parsing versions and requirements with the exact grammar of Cargo.
//!
//! Each function takes the remaining input as a suffix of the original text.
//! Thus the byte offset of an error is the original length minus what is left.

use std::{fmt, ops::Range};

use super::{BuildMetadata, Comparator, Op, Precision, Prerelease, Version, VersionReq};
use crate::format::char_at;

/// A requirement holds at most this many comparators, as in Cargo.
const MAX_COMPARATORS: usize = 32;

/// The part of a version where parsing failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The major number.
    Major,
    /// The minor number.
    Minor,
    /// The patch number.
    Patch,
    /// The prerelease.
    Pre,
    /// The build metadata.
    Build,
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Major => "major version",
            Self::Minor => "minor version",
            Self::Patch => "patch version",
            Self::Pre => "prerelease",
            Self::Build => "build metadata",
        })
    }
}

/// Why a version or requirement did not parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The text is empty.
    Empty,
    /// The text ended in the middle of `part`.
    UnexpectedEnd(Part),
    /// `found` appeared in or after `part` where the grammar forbids it.
    UnexpectedChar(Part, char),
    /// A number in `part` has a leading zero.
    LeadingZero(Part),
    /// A number in `part` exceeds `u64::MAX`.
    Overflow(Part),
    /// An identifier in `part` is empty (`1.0.0-` or `1.0.0-a..b`).
    EmptySegment(Part),
    /// `*` must be the whole requirement. It cannot be combined.
    WildcardNotAlone,
    /// Nothing may follow a wildcard except another wildcard.
    UnexpectedAfterWildcard,
    /// A comma must separate comparators, but `found` came instead.
    ExpectedComma(char),
    /// More than 32 comparators.
    TooManyComparators,
}

/// A parse error at a byte offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// What went wrong.
    pub kind: ErrorKind,
    /// The byte offset in the input where it went wrong.
    pub offset: usize,
    end: usize,
}

impl Error {
    /// The bytes the error points at: the character at the offset, or an
    /// empty range at the end of the input.
    pub fn span(&self) -> Range<usize> {
        self.offset..self.end
    }

    /// What went wrong. Versions are short, so this text has no position, as
    /// `Display` has none. [`Error::span`] has the position.
    pub fn message(&self) -> String {
        match self.kind {
            ErrorKind::Empty => "empty version".to_owned(),
            ErrorKind::UnexpectedEnd(part) => format!("unexpected end in the {part}"),
            ErrorKind::UnexpectedChar(part, found) => format!("unexpected {found:?} in the {part}"),
            ErrorKind::LeadingZero(part) => format!("the {part} has a leading zero"),
            ErrorKind::Overflow(part) => format!("the {part} is larger than {}", u64::MAX),
            ErrorKind::EmptySegment(part) => format!("empty identifier in the {part}"),
            ErrorKind::WildcardNotAlone => "a wildcard requirement cannot be combined with others".to_owned(),
            ErrorKind::UnexpectedAfterWildcard => "unexpected characters after a wildcard".to_owned(),
            ErrorKind::ExpectedComma(found) => format!("expected `,` between comparators, found {found:?}"),
            ErrorKind::TooManyComparators => format!("more than {MAX_COMPARATORS} comparators"),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for Error {}

/// Tracks the original text so errors can report offsets.
struct Input<'a> {
    original: &'a str,
}

impl<'a> Input<'a> {
    fn error(&self, rest: &str, kind: ErrorKind) -> Error {
        let offset = self.original.len() - rest.len();
        Error {
            kind,
            offset,
            end: char_at(self.original.as_bytes(), offset).end,
        }
    }

    /// Reads a number without leading zeros.
    fn numeric(&self, text: &'a str, part: Part) -> Result<(u64, &'a str), Error> {
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        let Some(first) = text.chars().next() else {
            return Err(self.error(text, ErrorKind::UnexpectedEnd(part)));
        };
        if digits == 0 {
            return Err(self.error(text, ErrorKind::UnexpectedChar(part, first)));
        }
        if digits > 1 && first == '0' {
            return Err(self.error(text.get(1..).unwrap_or_default(), ErrorKind::LeadingZero(part)));
        }
        let (number, rest) = text.split_at(digits);
        let value = number
            .parse()
            .map_err(|_| self.error(text, ErrorKind::Overflow(part)))?;
        Ok((value, rest))
    }

    /// Expects `.` after `part`.
    fn dot(&self, text: &'a str, part: Part) -> Result<&'a str, Error> {
        match text.strip_prefix('.') {
            Some(rest) => Ok(rest),
            None => Err(self.unexpected(text, part)),
        }
    }

    /// Reads dot-separated identifiers of `[A-Za-z0-9-]`, stopping at the
    /// first other character. Every segment, the first included, must be
    /// non-empty.
    fn identifier(&self, text: &'a str, part: Part) -> Result<(&'a str, &'a str), Error> {
        let bytes = text.as_bytes();
        let mut end = 0;
        loop {
            let segment = bytes
                .get(end..)
                .unwrap_or_default()
                .iter()
                .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'-')
                .count();
            let boundary = bytes.get(end + segment);
            if segment == 0 {
                return Err(self.error(text.get(end..).unwrap_or_default(), ErrorKind::EmptySegment(part)));
            }
            let segment_bytes = &bytes[end..end + segment];
            if part == Part::Pre
                && segment > 1
                && segment_bytes[0] == b'0'
                && segment_bytes.iter().all(u8::is_ascii_digit)
            {
                return Err(self.error(text.get(end..).unwrap_or_default(), ErrorKind::LeadingZero(part)));
            }
            end += segment;
            if boundary == Some(&b'.') {
                end += 1;
            } else {
                return Ok(text.split_at(end));
            }
        }
    }

    fn unexpected(&self, text: &str, part: Part) -> Error {
        match text.chars().next() {
            Some(found) => self.error(text, ErrorKind::UnexpectedChar(part, found)),
            None => self.error(text, ErrorKind::UnexpectedEnd(part)),
        }
    }
}

pub(super) fn version(text: &str) -> Result<Version, Error> {
    let input = Input { original: text };
    if text.is_empty() {
        return Err(input.error(text, ErrorKind::Empty));
    }
    let (major, rest) = input.numeric(text, Part::Major)?;
    let rest = input.dot(rest, Part::Major)?;
    let (minor, rest) = input.numeric(rest, Part::Minor)?;
    let rest = input.dot(rest, Part::Minor)?;
    let (patch, mut rest) = input.numeric(rest, Part::Patch)?;
    let mut part = Part::Patch;
    let mut version = Version::new(major, minor, patch);
    if let Some(after) = rest.strip_prefix('-') {
        part = Part::Pre;
        let (pre, after) = input.identifier(after, part)?;
        version.pre = Prerelease::from_parsed(pre);
        rest = after;
    }
    if let Some(after) = rest.strip_prefix('+') {
        part = Part::Build;
        let (build, after) = input.identifier(after, part)?;
        version.build = BuildMetadata::from_parsed(build);
        rest = after;
    }
    if let Some(found) = rest.chars().next() {
        return Err(input.error(rest, ErrorKind::UnexpectedChar(part, found)));
    }
    Ok(version)
}

pub(super) fn version_req(text: &str) -> Result<VersionReq, Error> {
    let input = Input { original: text };
    let mut rest = text.trim_start_matches(' ');
    if let Some(after) = strip_wildcard(rest) {
        let after = after.trim_start_matches(' ');
        return if after.is_empty() {
            Ok(VersionReq::STAR)
        } else if after.starts_with(',') {
            Err(input.error(rest, ErrorKind::WildcardNotAlone))
        } else {
            Err(input.error(after, ErrorKind::UnexpectedAfterWildcard))
        };
    }
    let mut comparators = Vec::new();
    loop {
        let (comparator, after) = match self::comparator(&input, rest) {
            Ok(parsed) => parsed,
            Err(mut error) => {
                // `1, *` tries to combine a wildcard. Say so.
                if strip_wildcard(rest)
                    .map(|after| after.trim_start_matches(' '))
                    .is_some_and(|after| after.is_empty() || after.starts_with(','))
                {
                    error.kind = ErrorKind::WildcardNotAlone;
                }
                return Err(error);
            }
        };
        comparators.push(comparator);
        if after.is_empty() {
            return Ok(VersionReq { comparators });
        }
        let Some(next) = after.strip_prefix(',') else {
            let found = after.chars().next().unwrap_or(',');
            return Err(input.error(after, ErrorKind::ExpectedComma(found)));
        };
        if comparators.len() == MAX_COMPARATORS {
            return Err(input.error(after, ErrorKind::TooManyComparators));
        }
        rest = next.trim_start_matches(' ');
    }
}

/// Reads one comparator and the spaces after it.
fn comparator<'a>(input: &Input<'a>, text: &'a str) -> Result<(Comparator, &'a str), Error> {
    let (mut op, rest) = strip_op(text);
    let default_op = rest.len() == text.len();
    let rest = rest.trim_start_matches(' ');

    let (major, mut rest) = input.numeric(rest, Part::Major)?;

    let mut minor = None;
    let mut minor_wildcard = false;
    if let Some(after) = rest.strip_prefix('.') {
        if let Some(after) = strip_wildcard(after) {
            minor_wildcard = true;
            if default_op {
                op = Op::Wildcard;
            }
            rest = after;
        } else {
            let (value, after) = input.numeric(after, Part::Minor)?;
            minor = Some(value);
            rest = after;
        }
    }

    let mut patch = None;
    if let Some(after) = rest.strip_prefix('.') {
        if let Some(after) = strip_wildcard(after) {
            if default_op {
                op = Op::Wildcard;
            }
            rest = after;
        } else if minor_wildcard {
            return Err(input.error(after, ErrorKind::UnexpectedAfterWildcard));
        } else {
            let (value, after) = input.numeric(after, Part::Patch)?;
            patch = Some(value);
            rest = after;
        }
    }

    let precision = match (minor, patch) {
        (Some(minor), Some(patch)) => {
            let mut pre = Prerelease::EMPTY;
            if let Some(after) = rest.strip_prefix('-') {
                let (text, after) = input.identifier(after, Part::Pre)?;
                pre = Prerelease::from_parsed(text);
                rest = after;
            }
            // Build metadata is accepted and ignored: it never affects matching.
            if let Some(after) = rest.strip_prefix('+') {
                let (_, after) = input.identifier(after, Part::Build)?;
                rest = after;
            }
            Precision::Patch { minor, patch, pre }
        }
        (Some(minor), None) => Precision::Minor(minor),
        (None, _) => Precision::Major,
    };

    Ok((Comparator { op, major, precision }, rest.trim_start_matches(' ')))
}

fn strip_op(text: &str) -> (Op, &str) {
    for (symbol, op) in [
        (">=", Op::GreaterEq),
        ("<=", Op::LessEq),
        ("=", Op::Exact),
        (">", Op::Greater),
        ("<", Op::Less),
        ("~", Op::Tilde),
        ("^", Op::Caret),
    ] {
        if let Some(rest) = text.strip_prefix(symbol) {
            return (op, rest);
        }
    }
    (Op::Caret, text)
}

fn strip_wildcard(text: &str) -> Option<&str> {
    text.strip_prefix(['*', 'x', 'X'])
}
