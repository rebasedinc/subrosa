//! Parse errors with the span they point at.

use std::{fmt, ops::Range};

use super::Span;

/// Why a document did not parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The input is larger than the limit (and at most 4 GiB).
    TooLarge,
    /// Arrays and tables are nested too deeply.
    TooDeep,
    /// The input is not UTF-8.
    InvalidUtf8,
    /// A control character appears outside a place that allows it.
    ControlCharacter,
    /// A carriage return not followed by a line feed.
    BareCarriageReturn,
    /// The input ended where more was required.
    UnexpectedEnd,
    /// Something appeared where the grammar allows only `expected`.
    Unexpected {
        /// What the grammar allows here.
        expected: &'static str,
    },
    /// A key is empty or has invalid characters.
    InvalidKey,
    /// A string is not closed.
    UnterminatedString,
    /// An escape sequence is unknown or names a non-scalar code point.
    InvalidEscape,
    /// A number does not match TOML's grammar.
    InvalidNumber,
    /// An integer does not fit in 64 bits.
    IntegerOverflow,
    /// A date or time does not match the grammar or names an impossible value.
    InvalidDatetime,
    /// A key is assigned twice.
    DuplicateKey,
    /// A `[header]` names a table that is already defined.
    DuplicateTable,
    /// An inline table or array is extended after it was written.
    ExtendsInlineValue,
    /// A table header or dotted key goes through a value that is not a table.
    NotATable,
    /// `[[header]]` names something that is not an array of tables.
    NotAnArrayOfTables,
    /// Dotted keys reach into a table defined by a header, or a header
    /// reopens a table defined by dotted keys.
    DottedKeyConflict,
}

/// A parse error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    /// What went wrong.
    pub kind: ErrorKind,
    /// The source text the error is about.
    pub span: Span,
    /// The key of the first definition, for a duplicate key or table.
    pub first: Option<Span>,
}

impl Error {
    /// The bytes the error concerns.
    pub fn span(&self) -> Range<usize> {
        self.span.range()
    }

    /// What went wrong, without the position.
    pub fn message(&self) -> String {
        let message = match self.kind {
            ErrorKind::TooLarge => "the document is too large",
            ErrorKind::TooDeep => "arrays and tables are nested too deeply",
            ErrorKind::InvalidUtf8 => "the document is not valid UTF-8",
            ErrorKind::ControlCharacter => "control characters are not allowed here",
            ErrorKind::BareCarriageReturn => "a carriage return must be followed by a line feed",
            ErrorKind::UnexpectedEnd => "the document ended unexpectedly",
            ErrorKind::Unexpected { expected } => return format!("expected {expected}"),
            ErrorKind::InvalidKey => "invalid key",
            ErrorKind::UnterminatedString => "unterminated string",
            ErrorKind::InvalidEscape => "invalid escape sequence",
            ErrorKind::InvalidNumber => "invalid number",
            ErrorKind::IntegerOverflow => "integer does not fit in 64 bits",
            ErrorKind::InvalidDatetime => "invalid date or time",
            ErrorKind::DuplicateKey => "duplicate key",
            ErrorKind::DuplicateTable => "table is defined more than once",
            ErrorKind::ExtendsInlineValue => "inline tables and arrays cannot be extended after they are written",
            ErrorKind::NotATable => "this key does not name a table",
            ErrorKind::NotAnArrayOfTables => "this key does not name an array of tables",
            ErrorKind::DottedKeyConflict => {
                "a table defined by a header cannot be extended with dotted keys, or the reverse"
            }
        };
        message.to_owned()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}", self.message(), self.span.start)
    }
}

impl std::error::Error for Error {}
