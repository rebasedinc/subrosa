//! Document structure: expressions, keys, tables, arrays, and the rules for
//! which tables may be defined or extended where. Scalars are in `scalar.rs`.

use std::borrow::Cow;

use super::{
    Array, ArrayKind, Document, Error, ErrorKind, Key, MAX_DEPTH, Node, Span, Table, TableKind, Value,
    document::{Entry, NodeId},
};
use crate::{
    format::char_at,
    model::hash::{FastMap, FastState},
};

/// The root has no node in the arena. Its key space follows the last possible node.
const ROOT: u32 = u32::MAX;

pub(super) struct Parser<'a> {
    root: Table<'a>,
    pub(super) text: &'a str,
    pub(super) bytes: &'a [u8],
    pub(super) pos: usize,
    nodes: Vec<Node<'a>>,
    /// `(table, key name) → child`, so every lookup is O(1) however large
    /// a table grows.
    index: FastMap<(u32, Cow<'a, str>), u32>,
    /// How many tables and arrays enclose the value being parsed.
    depth: usize,
    /// The byte where each comment starts, in source order.
    comments: Vec<u32>,
}

/// Parses `text`, which [`super::parse()`] has checked against [`super::MAX_BYTES`].
pub(super) fn document(text: &str) -> Result<Document<'_>, Error> {
    let mut parser = Parser {
        text,
        bytes: text.as_bytes(),
        pos: 0,
        root: Table {
            entries: Vec::new(),
            kind: TableKind::Root,
        },
        nodes: Vec::new(),
        // A key and its value take about 32 bytes, so the index of a long manifest does not grow.
        index: FastMap::with_capacity_and_hasher(text.len() / 32, FastState::default()),
        depth: 0,
        comments: Vec::new(),
    };
    parser.expressions()?;
    Ok(Document {
        root: parser.root,
        nodes: parser.nodes,
        comments: parser.comments,
    })
}

impl<'a> Parser<'a> {
    /// `expression *( newline expression )`.
    fn expressions(&mut self) -> Result<(), Error> {
        // The table that key-values fill and its depth (the root is 0).
        let (mut table, mut depth) = (ROOT, 0usize);
        loop {
            self.skip_ws();
            match self.peek() {
                None => return Ok(()),
                Some(b'[') => (table, depth) = self.header()?,
                Some(b'#' | b'\n' | b'\r') => {}
                Some(_) => self.keyval(table, depth)?,
            }
            self.skip_ws();
            self.comment()?;
            match self.peek() {
                None => return Ok(()),
                Some(_) => self.newline("a new line after the expression")?,
            }
        }
    }

    /// `[key]` or `[[key]]`. Returns the table that the next keys fill, and its
    /// depth.
    fn header(&mut self) -> Result<(u32, usize), Error> {
        let start = self.pos;
        let array = self.bytes.get(start + 1) == Some(&b'[');
        self.pos += if array { 2 } else { 1 };
        self.skip_ws();
        let (parents, last) = self.key()?;
        self.skip_ws();
        let close: &[u8] = if array { b"]]" } else { b"]" };
        if !self.bytes.get(self.pos..).unwrap_or_default().starts_with(close) {
            return Err(self.unexpected(if array { "`]]`" } else { "`]`" }));
        }
        self.pos += close.len();
        let span = self.span(start, self.pos);
        if array {
            self.open_array_table(&parents, last, span)
        } else {
            self.open_table(&parents, last, span)
        }
    }

    /// `key = value`, inserted into `table`, which is `depth` tables deep.
    fn keyval(&mut self, table: u32, mut depth: usize) -> Result<(), Error> {
        let (parents, last) = self.key()?;
        // Each segment before the last is a table one level deeper.
        for key in &parents {
            depth = self.deeper(depth, key.span)?;
        }
        self.skip_ws();
        if self.peek() != Some(b'=') {
            return Err(self.unexpected("`=` after the key"));
        }
        self.pos += 1;
        self.skip_ws();
        // An array or inline table value nests below the key's table.
        let outer = std::mem::replace(&mut self.depth, depth);
        let value = self.value()?;
        self.depth = outer;
        self.insert(table, parents, last, value)
    }

    /// A simple or dotted key: the segments before the last, and the last.
    /// A simple key, the common case, allocates nothing.
    fn key(&mut self) -> Result<(Vec<Key<'a>>, Key<'a>), Error> {
        let mut parents = Vec::new();
        let mut last = self.simple_key()?;
        loop {
            let save = self.pos;
            self.skip_ws();
            if self.peek() != Some(b'.') {
                self.pos = save;
                return Ok((parents, last));
            }
            self.pos += 1;
            self.skip_ws();
            parents.push(core::mem::replace(&mut last, self.simple_key()?));
        }
    }

    fn simple_key(&mut self) -> Result<Key<'a>, Error> {
        let start = self.pos;
        let name = match self.peek() {
            Some(b'"') => {
                if self.starts_with("\"\"\"") {
                    return Err(self.error(ErrorKind::InvalidKey, start, start + 3));
                }
                self.basic_string()?
            }
            Some(b'\'') => {
                if self.starts_with("'''") {
                    return Err(self.error(ErrorKind::InvalidKey, start, start + 3));
                }
                self.literal_string()?
            }
            _ => {
                let len = self.bytes[start..]
                    .iter()
                    .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    .count();
                if len == 0 {
                    return Err(self.unexpected("a key"));
                }
                self.pos += len;
                Cow::Borrowed(self.text.get(start..start + len).unwrap_or_default())
            }
        };
        Ok(Key {
            name,
            span: self.span(start, self.pos),
        })
    }

    pub(super) fn value(&mut self) -> Result<u32, Error> {
        let start = self.pos;
        let value = match self.peek() {
            Some(b'"') => Value::String(if self.starts_with("\"\"\"") {
                self.ml_basic_string()?
            } else {
                self.basic_string()?
            }),
            Some(b'\'') => Value::String(if self.starts_with("'''") {
                self.ml_literal_string()?
            } else {
                self.literal_string()?
            }),
            Some(b'[') => return self.array(),
            Some(b'{') => return self.inline_table(),
            Some(b't') if self.word("true") => Value::Boolean(true),
            Some(b'f') if self.word("false") => Value::Boolean(false),
            Some(b'0'..=b'9' | b'+' | b'-' | b'i' | b'n') => self.number_or_datetime()?,
            None => return Err(self.error(ErrorKind::UnexpectedEnd, start, start)),
            Some(_) => return Err(self.unexpected("a value")),
        };
        Ok(self.push(value, self.span(start, self.pos)))
    }

    fn array(&mut self) -> Result<u32, Error> {
        let start = self.pos;
        self.enter(start)?;
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws_comments_newlines()?;
            if self.peek() == Some(b']') {
                break;
            }
            items.push(NodeId(self.value()?));
            self.skip_ws_comments_newlines()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => break,
                _ => return Err(self.unexpected("`,` or `]`")),
            }
        }
        self.pos += 1;
        self.depth -= 1;
        Ok(self.push(
            Value::Array(Array {
                items,
                kind: ArrayKind::Inline,
            }),
            self.span(start, self.pos),
        ))
    }

    /// `{ key = value, ... }`, where TOML 1.1 allows newlines, comments, and a
    /// trailing comma.
    fn inline_table(&mut self) -> Result<u32, Error> {
        let start = self.pos;
        self.enter(start)?;
        self.pos += 1;
        // Built as a dotted-style table, so its own keys can nest. Sealed as
        // `Inline` when closed, so nothing outside can extend it.
        let table = self.push(
            Value::Table(Table {
                entries: Vec::new(),
                kind: TableKind::Dotted,
            }),
            Span::default(),
        );
        loop {
            self.skip_ws_comments_newlines()?;
            if self.peek() == Some(b'}') {
                break;
            }
            self.keyval(table, self.depth)?;
            self.skip_ws_comments_newlines()?;
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => break,
                _ => return Err(self.unexpected("`,` or `}`")),
            }
        }
        self.pos += 1;
        self.depth -= 1;
        let span = self.span(start, self.pos);
        let node = &mut self.nodes[table as usize];
        node.span = span;
        if let Value::Table(inline) = &mut node.value {
            inline.kind = TableKind::Inline;
        }
        Ok(table)
    }

    /// Inserts `value` at the dotted path `parents`, `last` below `table`.
    fn insert(&mut self, mut table: u32, parents: Vec<Key<'a>>, last: Key<'a>, value: u32) -> Result<(), Error> {
        for key in parents {
            table = match self.lookup(table, &key.name) {
                None => self.add_table(table, key, TableKind::Dotted),
                Some(child) => match self.kind(child) {
                    Some(TableKind::Dotted) => child,
                    Some(TableKind::Implicit) => {
                        self.set_kind(child, TableKind::Dotted);
                        child
                    }
                    Some(TableKind::Inline) => return Err(at(ErrorKind::ExtendsInlineValue, key.span)),
                    Some(_) => return Err(at(ErrorKind::DottedKeyConflict, key.span)),
                    None => return Err(at(ErrorKind::NotATable, key.span)),
                },
            };
        }
        let span = last.span;
        match self.add_entry(table, last, value) {
            Some(first) => Err(self.again(ErrorKind::DuplicateKey, span, table, first)),
            None => Ok(()),
        }
    }

    /// Walks the parent keys of a header and creates implicit tables as needed.
    /// Returns the innermost table and its depth.
    fn header_parent(&mut self, keys: &[Key<'a>]) -> Result<(u32, usize), Error> {
        let (mut table, mut depth) = (ROOT, 0);
        for key in keys {
            depth = self.deeper(depth, key.span)?;
            table = match self.lookup(table, &key.name) {
                None => self.add_table(table, key.clone(), TableKind::Implicit),
                Some(child) => match &self.nodes[child as usize].value {
                    Value::Table(Table {
                        kind: TableKind::Inline,
                        ..
                    }) => {
                        return Err(at(ErrorKind::ExtendsInlineValue, key.span));
                    }
                    Value::Table(_) => child,
                    Value::Array(Array {
                        kind: ArrayKind::OfTables,
                        items,
                    }) => {
                        // The array's last element, a level below the array.
                        let element = items.last().map_or(child, |last| last.0);
                        depth = self.deeper(depth, key.span)?;
                        element
                    }
                    Value::Array(_) => return Err(at(ErrorKind::ExtendsInlineValue, key.span)),
                    _ => return Err(at(ErrorKind::NotATable, key.span)),
                },
            };
        }
        Ok((table, depth))
    }

    fn open_table(&mut self, parents: &[Key<'a>], last: Key<'a>, span: Span) -> Result<(u32, usize), Error> {
        let (parent, depth) = self.header_parent(parents)?;
        let depth = self.deeper(depth, last.span)?;
        match self.lookup(parent, &last.name) {
            None => {
                let table = self.add_table(parent, last, TableKind::Header);
                self.nodes[table as usize].span = span;
                Ok((table, depth))
            }
            Some(child) => match self.kind(child) {
                Some(TableKind::Implicit) => {
                    self.set_kind(child, TableKind::Header);
                    self.nodes[child as usize].span = span;
                    Ok((child, depth))
                }
                Some(TableKind::Dotted) => Err(at(ErrorKind::DottedKeyConflict, span)),
                Some(TableKind::Inline) => Err(at(ErrorKind::ExtendsInlineValue, span)),
                Some(_) => Err(self.again(ErrorKind::DuplicateTable, span, parent, child)),
                None => Err(self.again(ErrorKind::DuplicateKey, span, parent, child)),
            },
        }
    }

    fn open_array_table(&mut self, parents: &[Key<'a>], last: Key<'a>, span: Span) -> Result<(u32, usize), Error> {
        let (parent, depth) = self.header_parent(parents)?;
        // The array, then the element below it.
        let depth = self.deeper(self.deeper(depth, last.span)?, last.span)?;
        let element = self.push(
            Value::Table(Table {
                entries: Vec::new(),
                kind: TableKind::ArrayElement,
            }),
            span,
        );
        match self.lookup(parent, &last.name) {
            None => {
                let array = self.push(
                    Value::Array(Array {
                        items: vec![NodeId(element)],
                        kind: ArrayKind::OfTables,
                    }),
                    span,
                );
                self.add_entry(parent, last, array);
                Ok((element, depth))
            }
            Some(child) => match &mut self.nodes[child as usize].value {
                Value::Array(Array {
                    kind: ArrayKind::OfTables,
                    items,
                }) => {
                    items.push(NodeId(element));
                    Ok((element, depth))
                }
                Value::Array(_) => Err(at(ErrorKind::ExtendsInlineValue, span)),
                _ => Err(at(ErrorKind::NotAnArrayOfTables, span)),
            },
        }
    }

    /// The error `kind` at `span` for a key that `table` already holds as `first`, with the key of that entry.
    fn again(&self, kind: ErrorKind, span: Span, table: u32, first: u32) -> Error {
        let first = if table == ROOT {
            Some(&self.root)
        } else if let Value::Table(parent) = &self.nodes[table as usize].value {
            Some(parent)
        } else {
            None
        }
        .and_then(|table| table.entries.iter().find(|entry| entry.value.0 == first));
        Error {
            first: first.map(|entry| entry.key.span),
            ..at(kind, span)
        }
    }

    fn lookup(&self, table: u32, name: &str) -> Option<u32> {
        self.index.get(&(table, Cow::Borrowed(name))).copied()
    }

    fn kind(&self, node: u32) -> Option<TableKind> {
        match &self.nodes[node as usize].value {
            Value::Table(table) => Some(table.kind),
            _ => None,
        }
    }

    fn set_kind(&mut self, node: u32, kind: TableKind) {
        if let Value::Table(table) = &mut self.nodes[node as usize].value {
            table.kind = kind;
        }
    }

    fn add_table(&mut self, parent: u32, key: Key<'a>, kind: TableKind) -> u32 {
        let table = self.push(
            Value::Table(Table {
                entries: Vec::new(),
                kind,
            }),
            key.span,
        );
        self.add_entry(parent, key, table);
        table
    }

    /// Adds an entry to `table`. Returns the value that the table already holds for the key.
    fn add_entry(&mut self, table: u32, key: Key<'a>, value: u32) -> Option<u32> {
        let earlier = self.index.insert((table, key.name.clone()), value);
        let parent = if table == ROOT {
            &mut self.root
        } else if let Value::Table(parent) = &mut self.nodes[table as usize].value {
            parent
        } else {
            return earlier;
        };
        parent.entries.push(Entry {
            key,
            value: NodeId(value),
        });
        earlier
    }

    fn push(&mut self, value: Value<'a>, span: Span) -> u32 {
        // Node count is bounded by the input length, which is below u32::MAX.
        let id = u32::try_from(self.nodes.len()).unwrap_or(u32::MAX);
        self.nodes.push(Node { value, span });
        id
    }

    /// Opens an array or inline table at `start`, one level deeper.
    fn enter(&mut self, start: usize) -> Result<(), Error> {
        self.depth = self.deeper(self.depth, self.span(start, start + 1))?;
        Ok(())
    }

    /// The depth of a table or array one level below `depth`, or `TooDeep`
    /// at `span` past `max_depth`. Tables count however they are written:
    /// header segments, dotted-key segments, inline tables, and each
    /// array of tables and its element.
    fn deeper(&self, depth: usize, span: Span) -> Result<usize, Error> {
        if depth >= MAX_DEPTH {
            return Err(at(ErrorKind::TooDeep, span));
        }
        Ok(depth + 1)
    }

    pub(super) fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    /// An optional comment, up to (not including) the line ending.
    fn comment(&mut self) -> Result<(), Error> {
        if self.peek() != Some(b'#') {
            return Ok(());
        }
        self.comments.push(self.offset(self.pos));
        let plain = |b: &&u8| !b.is_ascii_control() || **b == b'\t';
        self.pos += self.bytes[self.pos..].iter().take_while(plain).count();
        let kind = match self.peek() {
            Some(b'\r') if self.newline_len(self.pos).is_none() => ErrorKind::BareCarriageReturn,
            None | Some(b'\n' | b'\r') => return Ok(()),
            Some(_) => ErrorKind::ControlCharacter,
        };
        Err(self.error(kind, self.pos, self.pos + 1))
    }

    /// `LF` or `CRLF`.
    fn newline(&mut self, expected: &'static str) -> Result<(), Error> {
        match self.newline_len(self.pos) {
            Some(len) => self.pos += len,
            None if self.peek() == Some(b'\r') => {
                return Err(self.error(ErrorKind::BareCarriageReturn, self.pos, self.pos + 1));
            }
            None => return Err(self.unexpected(expected)),
        }
        Ok(())
    }

    fn skip_ws_comments_newlines(&mut self) -> Result<(), Error> {
        loop {
            self.skip_ws();
            self.comment()?;
            match self.peek() {
                Some(b'\n' | b'\r') => self.newline("a line feed")?,
                _ => return Ok(()),
            }
        }
    }

    pub(super) fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// The length of the line ending at `pos`: 1 for `LF`, 2 for `CRLF`, and
    /// `None` for anything else, a bare `CR` included.
    pub(super) fn newline_len(&self, pos: usize) -> Option<usize> {
        match self.bytes.get(pos) {
            Some(b'\n') => Some(1),
            Some(b'\r') if self.bytes.get(pos + 1) == Some(&b'\n') => Some(2),
            _ => None,
        }
    }

    pub(super) fn starts_with(&self, prefix: &str) -> bool {
        self.bytes
            .get(self.pos..)
            .unwrap_or_default()
            .starts_with(prefix.as_bytes())
    }

    /// Consumes `word` if it is next and not followed by a key character.
    fn word(&mut self, word: &str) -> bool {
        let end = self.pos + word.len();
        let boundary = self
            .bytes
            .get(end)
            .is_none_or(|&b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
        if self.starts_with(word) && boundary {
            self.pos = end;
            true
        } else {
            false
        }
    }

    pub(super) fn offset(&self, pos: usize) -> u32 {
        // `document` rejects inputs longer than u32::MAX.
        u32::try_from(pos).unwrap_or(u32::MAX)
    }

    pub(super) fn span(&self, start: usize, end: usize) -> Span {
        Span {
            start: self.offset(start),
            end: self.offset(end),
        }
    }

    pub(super) fn error(&self, kind: ErrorKind, start: usize, end: usize) -> Error {
        Error {
            kind,
            span: self.span(start, end),
            first: None,
        }
    }

    pub(super) fn unexpected(&self, expected: &'static str) -> Error {
        let found = char_at(self.text.as_bytes(), self.pos);
        let kind = if found.is_empty() {
            ErrorKind::UnexpectedEnd
        } else {
            ErrorKind::Unexpected { expected }
        };
        self.error(kind, found.start, found.end)
    }
}

fn at(kind: ErrorKind, span: Span) -> Error {
    Error {
        kind,
        span,
        first: None,
    }
}
