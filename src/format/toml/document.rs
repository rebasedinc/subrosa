//! The parsed document: a flat arena of nodes, each with its source span.

use std::{borrow::Cow, fmt};

/// A byte range in the source. Every key and value carries one, for
/// diagnostics and for surgical edits that rewrite only what changed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    /// The first byte.
    pub start: u32,
    /// One past the last byte.
    pub end: u32,
}

impl Span {
    /// The span as a `usize` range, for slicing the source.
    pub fn range(self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }
}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

/// A node's index in its [`Document`]'s arena.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct NodeId(pub(super) u32);

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeId({})", self.0)
    }
}

/// A parsed TOML document. Strings and keys borrow from the source unless
/// decoding changed them: escapes, line continuations, or CRLF line ends
/// (stored as LF).
#[derive(Debug)]
pub struct Document<'a> {
    pub(super) root: Table<'a>,
    pub(super) nodes: Vec<Node<'a>>,
    /// The byte where each comment starts, in source order: the `#` of a comment line or of a trailing comment.
    pub(super) comments: Vec<u32>,
}

impl<'a> Document<'a> {
    /// The root table.
    pub fn root(&self) -> &Table<'a> {
        &self.root
    }

    /// The value of `key` in `table`, if present.
    pub fn get(&self, table: &Table<'a>, key: &str) -> Option<&Node<'a>> {
        table
            .entries
            .iter()
            .find(|entry| entry.key.name == key)
            .map(|entry| self.node(entry.value))
    }

    /// The table at `key` in `table`: `Ok(None)` if the key is absent.
    ///
    /// # Errors
    ///
    /// Fails if the key holds another kind of value.
    pub fn table(&self, table: &Table<'a>, key: &str) -> Result<Option<&Table<'a>>, TypeMismatch> {
        self.typed(table, key, ValueKind::Table, |value| match value {
            Value::Table(table) => Some(table),
            _ => None,
        })
    }

    /// The string at `key` in `table`: `Ok(None)` if the key is absent.
    ///
    /// # Errors
    ///
    /// Fails if the key holds another kind of value.
    pub fn string(&self, table: &Table<'a>, key: &str) -> Result<Option<&str>, TypeMismatch> {
        self.typed(table, key, ValueKind::String, |value| match value {
            Value::String(text) => Some(&**text),
            _ => None,
        })
    }

    /// The array at `key` in `table`: `Ok(None)` if the key is absent.
    ///
    /// # Errors
    ///
    /// Fails if the key holds another kind of value.
    pub fn array(&self, table: &Table<'a>, key: &str) -> Result<Option<&Array>, TypeMismatch> {
        self.typed(table, key, ValueKind::Array, |value| match value {
            Value::Array(array) => Some(array),
            _ => None,
        })
    }

    /// The value at `key` in `table` as `expected`, which `extract` accepts.
    fn typed<'d, T: ?Sized>(
        &'d self,
        table: &Table<'a>,
        key: &str,
        expected: ValueKind,
        extract: impl FnOnce(&'d Value<'a>) -> Option<&'d T>,
    ) -> Result<Option<&'d T>, TypeMismatch> {
        let Some(entry) = table.entries.iter().find(|entry| entry.key.name == key) else {
            return Ok(None);
        };
        let node = self.node(entry.value);
        match extract(&node.value) {
            Some(value) => Ok(Some(value)),
            None => Err(TypeMismatch {
                key: entry.key.span,
                value: node.span,
                expected,
                found: node.value.kind(),
            }),
        }
    }

    /// The entries of `table` in source order: each key with its value.
    pub fn entries<'d>(
        &'d self,
        table: &'d Table<'a>,
    ) -> impl DoubleEndedIterator<Item = (&'d Key<'a>, &'d Node<'a>)> + ExactSizeIterator {
        table.entries.iter().map(|entry| (&entry.key, self.node(entry.value)))
    }

    /// The elements of `array` in order.
    pub fn items<'d>(&'d self, array: &'d Array) -> impl DoubleEndedIterator<Item = &'d Node<'a>> + ExactSizeIterator {
        array.items.iter().map(|&item| self.node(item))
    }

    /// The node for `id`, which the parser took from this document's arena.
    fn node(&self, id: NodeId) -> &Node<'a> {
        &self.nodes[id.0 as usize]
    }
}

/// A value and where it came from.
#[derive(Debug)]
pub struct Node<'a> {
    /// The value.
    pub value: Value<'a>,
    /// Where it is in the source:
    /// - For scalars, inline arrays, and inline tables: the text of the value.
    /// - For tables from a `[header]` or `[[header]]`: the header.
    /// - For an array of tables: its first `[[header]]`. Each element spans its
    ///   own header.
    /// - For tables that a header path or a dotted key creates: the key segment
    ///   that created them.
    pub span: Span,
}

/// A TOML value.
#[derive(Debug)]
pub enum Value<'a> {
    /// A string, with escapes decoded.
    String(Cow<'a, str>),
    /// A 64-bit signed integer.
    Integer(i64),
    /// A 64-bit float. The source text is at the span of the node.
    Float(f64),
    /// `true` or `false`.
    Boolean(bool),
    /// A date, time, or both, with an optional offset.
    Datetime(Datetime),
    /// An array.
    Array(Array),
    /// A table.
    Table(Table<'a>),
}

impl Value<'_> {
    /// What kind of value this is.
    pub fn kind(&self) -> ValueKind {
        match self {
            Self::String(_) => ValueKind::String,
            Self::Integer(_) => ValueKind::Integer,
            Self::Float(_) => ValueKind::Float,
            Self::Boolean(_) => ValueKind::Boolean,
            Self::Datetime(_) => ValueKind::Datetime,
            Self::Array(_) => ValueKind::Array,
            Self::Table(_) => ValueKind::Table,
        }
    }
}

/// The kinds of [`Value`], for type errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    /// A string.
    String,
    /// An integer.
    Integer,
    /// A float.
    Float,
    /// A boolean.
    Boolean,
    /// A date, time, or both.
    Datetime,
    /// An array.
    Array,
    /// A table.
    Table,
}

impl fmt::Display for ValueKind {
    /// With its article, as in "expected a table".
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::String => "a string",
            Self::Integer => "an integer",
            Self::Float => "a float",
            Self::Boolean => "a boolean",
            Self::Datetime => "a date or time",
            Self::Array => "an array",
            Self::Table => "a table",
        })
    }
}

/// A typed lookup found its key holding another kind of value. The spans
/// let a caller point a diagnostic at the key and the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeMismatch {
    /// The key, as written.
    pub key: Span,
    /// The value found there.
    pub value: Span,
    /// The kind the lookup asked for.
    pub expected: ValueKind,
    /// The kind the key holds.
    pub found: ValueKind,
}

impl TypeMismatch {
    /// The value of the wrong kind.
    pub fn span(&self) -> std::ops::Range<usize> {
        self.value.range()
    }

    /// What went wrong, without the position.
    pub fn message(&self) -> String {
        format!("expected {}, found {}", self.expected, self.found)
    }
}

impl fmt::Display for TypeMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for TypeMismatch {}

/// The elements of an array, in order. [`Document::items`] visits them.
#[derive(Debug)]
pub struct Array {
    pub(super) items: Vec<NodeId>,
    /// Whether it was written inline or built from `[[headers]]`.
    pub kind: ArrayKind,
}

/// How an array was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrayKind {
    /// `key = [ ... ]`: complete as written.
    Inline,
    /// `[[key]]` headers, one element per header.
    OfTables,
}

/// The entries of a table, in source order. [`Document::entries`] visits them.
#[derive(Debug)]
pub struct Table<'a> {
    pub(super) entries: Vec<Entry<'a>>,
    /// How the table was created, which decides what may extend it.
    pub kind: TableKind,
}

/// How a table was created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableKind {
    /// The document root.
    Root,
    /// Defined by a `[header]`.
    Header,
    /// Created as a parent of a header path (`a` in `[a.b]`). A later `[a]`
    /// header can still define it.
    Implicit,
    /// Created by a dotted key (`a` in `a.b = 1`).
    Dotted,
    /// An inline table: complete as written.
    Inline,
    /// One element of an array of tables.
    ArrayElement,
}

/// One key-value pair.
#[derive(Debug)]
pub(super) struct Entry<'a> {
    pub(super) key: Key<'a>,
    pub(super) value: NodeId,
}

/// A key segment: its decoded name and where it was written.
#[derive(Clone, Debug)]
pub struct Key<'a> {
    /// The name, with quotes removed and escapes decoded.
    pub name: Cow<'a, str>,
    /// The segment's source text, including any quotes.
    pub span: Span,
}

/// A date-time in any of TOML's four forms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Datetime {
    /// The date, if given.
    pub date: Option<Date>,
    /// The time, if given.
    pub time: Option<Time>,
    /// The offset, only with both a date and a time.
    pub offset: Option<Offset>,
}

/// A calendar date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Date {
    /// The year, 0000 to 9999.
    pub year: u16,
    /// The month, 1 to 12.
    pub month: u8,
    /// The day, valid for the month and year.
    pub day: u8,
}

impl Date {
    /// The days from 1970-01-01 to this date in the proleptic Gregorian calendar, negative before it. The count runs
    /// in eras of 400 years from a March, so a leap day ends its year (H. Hinnant, `days_from_civil`).
    #[must_use]
    pub fn unix_days(&self) -> i64 {
        let (month, day) = (i64::from(self.month), i64::from(self.day));
        let year = i64::from(self.year) - i64::from(month <= 2);
        let era = year.div_euclid(400);
        let of_era = year - era * 400;
        let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
        era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
    }

    /// The date `days` days from 1970-01-01, the inverse of [`Date::unix_days`] (H. Hinnant, `civil_from_days`).
    #[must_use]
    pub fn from_unix_days(days: i64) -> Self {
        let shifted = days + 719_468;
        let era = shifted.div_euclid(146_097);
        let of_era = shifted.rem_euclid(146_097);
        let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_index = (5 * of_year + 2) / 153;
        let day = of_year - (153 * month_index + 2) / 5 + 1;
        let month = if month_index < 10 {
            month_index + 3
        } else {
            month_index - 9
        };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        Self {
            year: u16::try_from(year).unwrap_or(0),
            month: u8::try_from(month).unwrap_or(0),
            day: u8::try_from(day).unwrap_or(0),
        }
    }
}

/// A time of day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    /// 0 to 23.
    pub hour: u8,
    /// 0 to 59.
    pub minute: u8,
    /// 0 to 60 (60 for a leap second). 0 when omitted.
    pub second: u8,
    /// Fractional seconds in nanoseconds. Digits after the ninth are dropped.
    pub nanosecond: u32,
}

/// A UTC offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offset {
    /// `Z`.
    Z,
    /// `+HH:MM` or `-HH:MM`, in minutes east of UTC.
    Minutes(i16),
}

impl Datetime {
    /// The UTC date-time `seconds` after 1970-01-01T00:00:00Z.
    #[must_use]
    pub fn utc(seconds: i64) -> Self {
        let of_day = seconds.rem_euclid(86_400);
        let part = |value: i64| u8::try_from(value).unwrap_or_default();
        Self {
            date: Some(Date::from_unix_days(seconds.div_euclid(86_400))),
            time: Some(Time {
                hour: part(of_day / 3600),
                minute: part(of_day / 60 % 60),
                second: part(of_day % 60),
                nanosecond: 0,
            }),
            offset: Some(Offset::Z),
        }
    }

    /// The date-time that `text` writes in one of TOML's four forms, which RFC 3339 also takes.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        super::scalar::datetime(text.as_bytes())
    }
}

impl fmt::Display for Datetime {
    /// RFC 3339 form: `T` between date and time, seconds always shown, the
    /// fraction without trailing zeros.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(date) = self.date {
            write!(f, "{:04}-{:02}-{:02}", date.year, date.month, date.day)?;
            if self.time.is_some() {
                f.write_str("T")?;
            }
        }
        if let Some(time) = self.time {
            write!(f, "{:02}:{:02}:{:02}", time.hour, time.minute, time.second)?;
            if time.nanosecond > 0 {
                let fraction = format!("{:09}", time.nanosecond);
                write!(f, ".{}", fraction.trim_end_matches('0'))?;
            }
        }
        match self.offset {
            Some(Offset::Z) => f.write_str("Z"),
            Some(Offset::Minutes(minutes)) => {
                let sign = if minutes < 0 { '-' } else { '+' };
                let minutes = minutes.unsigned_abs();
                write!(f, "{sign}{:02}:{:02}", minutes / 60, minutes % 60)
            }
            None => Ok(()),
        }
    }
}
