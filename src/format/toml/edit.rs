//! Span-preserving edits of a TOML document (overview §4.5). Each edit changes one key of one table, or one
//! element of an array of tables, and keeps each other byte: each comment, the order of each table, and the layout. A
//! path names an element of an array of tables by its index after the name of the array, as `["bin", "0"]`. An inline
//! array of inline tables, as `x = [{ a = 1 }, { a = 2 }]`, is an array of tables too.

use std::fmt::Write as _;

use super::{Array, ArrayKind, Document, Node, Span, Table, TableKind, Value, key as bare, parse};

/// Why an edit leaves a document as it is.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// The document does not parse.
    Invalid,
    /// The key at this path holds what the edit cannot change in place: a value that is not a table on the path, or a
    /// dotted key in an inline table. A key to set cannot hold a table of a `[header]` or of dotted keys, or an array
    /// of tables. A key to remove cannot hold a table below such a table, as `[a.b]` below `[[a]]`.
    Shape(String),
    /// The key to remove is absent.
    Absent,
    /// The result does not read back with the entries of the edit: a defect of the editor (SR9003).
    Unread,
}

/// A table and the span that opens it.
type Found<'d, 'a> = (Span, &'d Table<'a>);

/// `text` with `key` of the table at `path` set to `value`, the TOML text of a value.
pub fn set(text: &str, path: &[&str], key: &str, value: &str) -> Result<String, Refused> {
    let document = parse(text.as_bytes()).map_err(|_| Refused::Invalid)?;
    let edited = match find(&document, path)? {
        None => append(text, path, key, value),
        Some(found @ (_, table)) => match document.get(table, key) {
            Some(node) if in_place(node) => cut(text, (node.span.start as usize, node.span.end as usize), value)?,
            Some(_) => return Err(Refused::Shape(shown(path, key))),
            None => insert(text, &document, found, (path, key, value))?,
        },
    };
    verify((&document, text, &edited), (path, key), Some(value))?;
    Ok(edited)
}

/// `text` without `key` of the table at `path`. A value on the line of its key takes its lines, its comment, and each
/// comment line directly above it. A table of a `[header]` takes its lines, an array of tables the lines of each
/// element, and a table of dotted keys the lines of each key. Such a table must hold each value on the line of its key.
pub fn remove(text: &str, path: &[&str], key: &str) -> Result<String, Refused> {
    let document = parse(text.as_bytes()).map_err(|_| Refused::Invalid)?;
    let found @ (_, table) = find(&document, path)?.ok_or(Refused::Absent)?;
    let (at, (name, node)) = document
        .entries(table)
        .enumerate()
        .find(|(_, (name, _))| name.name == key)
        .ok_or(Refused::Absent)?;
    let keyed = |held: &Table<'_>| document.entries(held).all(|(_, inner)| in_place(inner));
    let inner = [path, &[key]].concat();
    let edited = match &node.value {
        _ if in_place(node) && table.kind == TableKind::Inline => uncut(text, &document, found, at)?,
        _ if in_place(node) => {
            let start = comments_above(text, &document, line_start(text, name.span.start));
            cut(text, (start, line_end(text, last(&document, node))), "")?
        }
        Value::Table(held) if held.kind == TableKind::Header && keyed(held) => {
            cut(text, header_lines(text, &document, (node.span, held))?, "")?
        }
        // Each key and each element goes in an edit of its own, which reads back.
        Value::Table(held) if held.kind == TableKind::Dotted && keyed(held) => {
            (document.entries(held)).try_fold(text.to_owned(), |text, (name, _)| remove(&text, &inner, &name.name))?
        }
        Value::Array(array)
            if array.kind == ArrayKind::OfTables
                && (document.items(array)).all(|item| matches!(&item.value, Value::Table(held) if keyed(held))) =>
        {
            (0..array.items.len())
                .rev()
                .try_fold(text.to_owned(), |text, index| remove_element(&text, &inner, index))?
        }
        _ => return Err(Refused::Shape(shown(path, key))),
    };
    verify((&document, text, &edited), (path, key), None)?;
    Ok(edited)
}

/// `text` without the table at `path`, when a `[header]` gives it and it holds no entry and no comment: its header line
/// and each empty line after it go, and for a last table each empty line before it too. `None` for a table that stays:
/// one with an entry, one with a comment above its header, on its line, or in its section, and one of another form.
#[must_use]
pub fn prune(text: &str, path: &[&str]) -> Option<String> {
    let document = parse(text.as_bytes()).ok()?;
    let found @ (span, table) = find(&document, path).ok()??;
    if table.kind != TableKind::Header || document.entries(table).next().is_some() {
        return None;
    }
    let start = line_start(text, span.start);
    let (_, end) = section(text, &document, found);
    let held = text.get(span.end as usize..end)?;
    if comments_above(text, &document, start) != start || held.lines().any(|line| !line.trim().is_empty()) {
        return None;
    }
    let pruned = cut(text, header_lines(text, &document, found).ok()?, "").ok()?;
    let read = parse(pruned.as_bytes()).ok()?;
    (leaves(&read, &pruned) == leaves(&document, text)).then_some(pruned)
}

/// `text` with a new last element of the array of tables at `path`, which holds each of `entries`, a key and the TOML
/// text of its value, in order. An absent array starts at the end, after an empty line. A new element follows the last
/// entry of the last element, after an empty line. In an inline array, a new inline table follows the last element: on a
/// line of its own when that element has one, else after a comma.
///
/// # Errors
///
/// [`Refused`] when the edit does not apply: the path holds another value, or the last element has a table of its own,
/// which the new element would take.
pub fn push(text: &str, path: &[&str], entries: &[(&str, &str)]) -> Result<String, Refused> {
    let document = parse(text.as_bytes()).map_err(|_| Refused::Invalid)?;
    let (name, parent) = path.split_last().ok_or_else(|| Refused::Shape(String::new()))?;
    let nl = newline(text);
    let header: Vec<String> = path.iter().map(|segment| bare(segment)).collect();
    let body: String = (entries.iter())
        .map(|(key, value)| format!("{} = {value}{nl}", bare(key)))
        .collect();
    let element = format!("[[{}]]{nl}{body}", header.join("."));
    let array = match find(&document, parent)? {
        Some((_, table)) => document.get(table, name),
        None => None,
    };
    let (edited, count) = match array.map(|node| (node, &node.value)) {
        Some((node, Value::Array(array))) if array.kind == ArrayKind::Inline => {
            let items = inline_tables(&document, array).ok_or_else(|| Refused::Shape(path.join(".")))?;
            let tail = items[items.len() - 1];
            let inline: Vec<String> = (entries.iter())
                .map(|(key, value)| format!("{} = {value}", bare(key)))
                .collect();
            let element = format!("{{ {} }}", inline.join(", "));
            let end = tail.span.end as usize;
            let edited = match own_line(text, node, tail) {
                // The new line follows the comma and the comment of the last element, and takes its comma style.
                Some(comma) => {
                    let indent = indent(text, line_start(text, tail.span.start));
                    let text = match comma {
                        true => text.to_owned(),
                        false => cut(text, (end, end), ",")?,
                    };
                    let line = format!("{indent}{element}{}", if comma { "," } else { "" });
                    line_at(&text, line_end(&text, tail.span.end), &line)?
                }
                None => cut(text, (end, end), &format!(", {element}"))?,
            };
            (edited, items.len())
        }
        None => {
            let mut out = opened(text, nl);
            out.push_str(&element);
            (out, 0)
        }
        Some((_, Value::Array(array))) if array.kind == ArrayKind::OfTables => {
            let tail = document.items(array).last().ok_or(Refused::Unread)?;
            let Value::Table(table) = &tail.value else {
                return Err(Refused::Unread);
            };
            let entries: Vec<_> = document.entries(table).map(|(_, node)| node).collect();
            if entries.iter().any(|node| !in_place(node)) {
                return Err(Refused::Shape(path.join(".")));
            }
            let end = (entries.iter().map(|node| line_end(text, last(&document, node))))
                .max()
                .unwrap_or_else(|| line_end(text, tail.span.end));
            // A last line with no line ending takes one first.
            let lead = if end == text.len() && !text.ends_with('\n') {
                nl
            } else {
                ""
            };
            (
                cut(text, (end, end), &format!("{lead}{nl}{element}"))?,
                array.items.len(),
            )
        }
        Some(_) => return Err(Refused::Shape(path.join("."))),
    };
    // Each old value reads back where it was, and the new element holds each entry.
    let (before, after) = (
        leaves(&document, text),
        leaves(&parse(edited.as_bytes()).map_err(|_| Refused::Unread)?, &edited),
    );
    let mut at: Vec<String> = path.iter().map(|segment| (*segment).to_owned()).collect();
    at.push(count.to_string());
    let new: Vec<(Vec<String>, &str)> = (entries.iter())
        .map(|(key, value)| (at.iter().cloned().chain([(*key).to_owned()]).collect(), *value))
        .collect();
    let added = |(path, _): &&(Vec<String>, &str)| path.starts_with(&at);
    if !after.iter().filter(|leaf| !added(leaf)).eq(&before) || !after.iter().filter(added).eq(&new) {
        return Err(Refused::Unread);
    }
    Ok(edited)
}

/// `text` without the element at `index` of the array of tables at `path`: its header line, each line of its section,
/// and the comment lines above its header. The comment lines above the next header stay. A last element takes each
/// empty line before it too. An element of an inline array takes its line and the comment lines above it when it has a
/// line of its own, else one comma. The last element of an inline array takes the key of the array.
///
/// # Errors
///
/// [`Refused`] when the edit does not apply: the path holds no such element, or the element has a table of its own.
pub fn remove_element(text: &str, path: &[&str], index: usize) -> Result<String, Refused> {
    let document = parse(text.as_bytes()).map_err(|_| Refused::Invalid)?;
    let at = index.to_string();
    let found @ (_, table) = find(&document, &[path, &[at.as_str()]].concat())?.ok_or(Refused::Absent)?;
    if document.entries(table).any(|(_, inner)| !in_place(inner)) {
        return Err(Refused::Shape(format!("{}.{at}", path.join("."))));
    }
    let (name, parent) = path.split_last().ok_or(Refused::Absent)?;
    let array = find(&document, parent)?.and_then(|(_, table)| document.get(table, name));
    let (start, end) = match array.map(|node| (node, &node.value)) {
        Some((node, Value::Array(array))) if array.kind == ArrayKind::Inline => {
            let items = inline_tables(&document, array).ok_or(Refused::Unread)?;
            let item = items[index];
            match (own_line(text, node, item), items.get(index + 1), index.checked_sub(1)) {
                (_, None, None) => return remove(text, parent, name),
                (Some(_), ..) => (
                    comments_above(text, &document, line_start(text, item.span.start)),
                    line_end(text, item.span.end),
                ),
                (None, Some(next), _) => (item.span.start as usize, next.span.start as usize),
                (None, None, Some(before)) => (items[before].span.end as usize, item.span.end as usize),
            }
        }
        _ => header_lines(text, &document, found)?,
    };
    let edited = cut(text, (start, end), "")?;
    // Each other value reads back, and each later element of the array takes the index before its own.
    let prefix: Vec<String> = path.iter().map(|segment| (*segment).to_owned()).collect();
    let expected: Vec<(Vec<String>, &str)> = (leaves(&document, text).into_iter())
        .filter_map(|(mut leaf, value)| {
            if leaf.starts_with(&prefix) && leaf.len() > prefix.len() {
                match leaf[prefix.len()].parse::<usize>() {
                    Ok(element) if element == index => return None,
                    Ok(element) if element > index => leaf[prefix.len()] = (element - 1).to_string(),
                    _ => {}
                }
            }
            Some((leaf, value))
        })
        .collect();
    let read = parse(edited.as_bytes()).map_err(|_| Refused::Unread)?;
    if leaves(&read, &edited) != expected {
        return Err(Refused::Unread);
    }
    Ok(edited)
}

/// The table at `path`, or `None` when the document has none where a `[header]` can make it.
fn find<'d, 'a>(document: &'d Document<'a>, path: &[&str]) -> Result<Option<Found<'d, 'a>>, Refused> {
    let mut found = (Span::default(), document.root());
    let mut depth = 0;
    while let Some(segment) = path.get(depth) {
        let (_, table) = found;
        let shape = || Refused::Shape(path[..=depth].join("."));
        match document.get(table, segment) {
            None if matches!(table.kind, TableKind::Inline | TableKind::Dotted) => return Err(shape()),
            None => return Ok(None),
            // A dotted key in an inline table has no line of its own.
            Some(Node {
                value: Value::Table(inner),
                ..
            }) if inner.kind == TableKind::Dotted && table.kind == TableKind::Inline => {
                return Err(shape());
            }
            Some(
                node @ Node {
                    value: Value::Table(inner),
                    ..
                },
            ) if inner.kind != TableKind::ArrayElement => {
                found = (node.span, inner);
            }
            // The segment after an array of tables is the index of one of its elements.
            Some(Node {
                value: Value::Array(array),
                ..
            }) if array.kind == ArrayKind::OfTables || inline_tables(document, array).is_some() => {
                let index = (path.get(depth + 1)).and_then(|index| index.parse::<usize>().ok());
                match index.and_then(|index| document.items(array).nth(index)) {
                    Some(
                        node @ Node {
                            value: Value::Table(inner),
                            ..
                        },
                    ) => found = (node.span, inner),
                    _ => return Err(Refused::Shape(path[..(depth + 2).min(path.len())].join("."))),
                }
                depth += 1;
            }
            Some(_) => return Err(shape()),
        }
        depth += 1;
    }
    Ok(Some(found))
}

/// The elements of `array` when it is an inline array of inline tables, with one element at least.
fn inline_tables<'d, 'a>(document: &'d Document<'a>, array: &'d Array) -> Option<Vec<&'d Node<'a>>> {
    let items: Vec<&Node<'a>> = document.items(array).collect();
    let tables =
        (items.iter()).all(|item| matches!(&item.value, Value::Table(table) if table.kind == TableKind::Inline));
    (array.kind == ArrayKind::Inline && !items.is_empty() && tables).then_some(items)
}

/// Whether `item`, an element of the inline array `array`, has a line of its own: white space before it, then after it
/// a comma, white space, and a comment at most, and the `]` of the array on a later line. `Some` holds whether the
/// comma follows it.
fn own_line(text: &str, array: &Node<'_>, item: &Node<'_>) -> Option<bool> {
    let end = line_end(text, item.span.end);
    let before = text.get(line_start(text, item.span.start)..item.span.start as usize)?;
    let after = text.get(item.span.end as usize..end)?.trim_start_matches([' ', '\t']);
    let comma = after.starts_with(',');
    let rest = after.strip_prefix(',').unwrap_or(after).trim_start_matches([' ', '\t']);
    let alone = before.trim_start_matches([' ', '\t']).is_empty()
        && (rest.is_empty() || rest.starts_with(['\r', '\n', '#']))
        && end < array.span.end as usize;
    alone.then_some(comma)
}

/// Whether the text of the value of `node` is all of it, so an edit can replace or remove it.
fn in_place(node: &Node<'_>) -> bool {
    match &node.value {
        Value::Table(table) => table.kind == TableKind::Inline,
        Value::Array(array) => array.kind == ArrayKind::Inline,
        _ => true,
    }
}

/// `text` with a new `key` of `value` in the existing table `found` at `path`.
fn insert(
    text: &str,
    document: &Document<'_>,
    (span, table): Found<'_, '_>,
    (path, key, value): (&[&str], &str, &str),
) -> Result<String, Refused> {
    let entry = format!("{} = {value}", bare(key));
    let entries: Vec<_> = document.entries(table).collect();
    // The anchor of a new key has its key on a line of keys, not in a header.
    let headers = headers(document);
    let latest = (entries.iter())
        .filter(|(name, _)| {
            !headers
                .clone()
                .any(|header| header.range().contains(&(name.span.start as usize)))
        })
        .max_by_key(|(_, node)| last(document, node));
    match table.kind {
        TableKind::Inline => match latest {
            Some((_, node)) => {
                let end = last(document, node) as usize;
                cut(text, (end, end), &format!(", {entry}"))
            }
            None => cut(
                text,
                (span.start as usize, span.end as usize),
                &format!("{{ {entry} }}"),
            ),
        },
        TableKind::Implicit => Ok(append(text, path, key, value)),
        TableKind::Dotted => {
            let Some((name, node)) = latest else {
                return Err(Refused::Shape(path.join(".")));
            };
            let start = line_start(text, name.span.start);
            let indent = indent(text, start);
            let prefix = (text.get(start + indent.len()..name.span.start as usize)).ok_or(Refused::Unread)?;
            line_at(
                text,
                line_end(text, last(document, node)),
                &format!("{indent}{prefix}{entry}"),
            )
        }
        TableKind::Root | TableKind::Header | TableKind::ArrayElement => {
            let (start, end) = section(text, document, (span, table));
            let inside: Vec<_> = (entries.iter())
                .filter(|(name, _)| (start..end).contains(&(name.span.start as usize)))
                .collect();
            let ordered = inside.windows(2).all(|pair| pair[0].0.name <= pair[1].0.name);
            let next = (inside.iter()).find(|(name, _)| ordered && name.name.as_ref() > key);
            let after = inside.iter().max_by_key(|(_, node)| last(document, node));
            match (next, after) {
                (Some((next, _)), _) => {
                    let line = line_start(text, next.span.start);
                    line_at(
                        text,
                        comments_above(text, document, line),
                        &format!("{}{entry}", indent(text, line)),
                    )
                }
                (None, Some((name, node))) => {
                    let entry = format!("{}{entry}", indent(text, line_start(text, name.span.start)));
                    line_at(text, line_end(text, last(document, node)), &entry)
                }
                (None, None) => line_at(text, start, &entry),
            }
        }
    }
}

/// `text` with the new table at `path` and its one `key` of `value` at its end, after an empty line.
fn append(text: &str, path: &[&str], key: &str, value: &str) -> String {
    let nl = newline(text);
    let header: Vec<String> = path.iter().map(|segment| bare(segment)).collect();
    let mut out = opened(text, nl);
    write!(out, "[{}]{nl}{} = {value}{nl}", header.join("."), bare(key)).unwrap_or_default();
    out
}

/// `text` with the line ending `nl` and an empty line at its end, for a new table. An empty `text` stays empty.
fn opened(text: &str, nl: &str) -> String {
    let mut out = text.to_owned();
    if !out.is_empty() {
        if !out.ends_with('\n') {
            out.push_str(nl);
        }
        if !out.strip_suffix(nl).is_some_and(|rest| rest.ends_with(nl)) {
            out.push_str(nl);
        }
    }
    out
}

/// `text` without the entry at `at` of the inline table `found`, with one comma. A last entry leaves `{}`.
fn uncut(text: &str, document: &Document<'_>, (span, table): Found<'_, '_>, at: usize) -> Result<String, Refused> {
    let entries: Vec<_> = document.entries(table).collect();
    let (key, value) = entries[at];
    match (entries.get(at + 1), at.checked_sub(1).map(|before| entries[before])) {
        (Some((next, _)), _) => cut(text, (key.span.start as usize, next.span.start as usize), ""),
        (None, Some((_, before))) => cut(
            text,
            (last(document, before) as usize, last(document, value) as usize),
            "",
        ),
        (None, None) => cut(text, (span.start as usize, span.end as usize), "{}"),
    }
}

/// Where the section of the table `found` holds its entries: after its header line, up to the next header. The root
/// holds the text before the first header.
fn section(text: &str, document: &Document<'_>, (span, table): Found<'_, '_>) -> (usize, usize) {
    let start = match table.kind {
        TableKind::Root => 0,
        _ => line_end(text, span.end),
    };
    let end = headers(document)
        .filter(|header| header.start as usize >= start)
        .map(|header| line_start(text, header.start))
        .min();
    (start, end.unwrap_or(text.len()))
}

/// The lines of the table `found` of a header: the comment lines above its header, its header line, and each line of
/// its section. The comment lines above the next header stay with it. A last table takes each empty line before it too.
fn header_lines(
    text: &str,
    document: &Document<'_>,
    found @ (span, _): Found<'_, '_>,
) -> Result<(usize, usize), Refused> {
    let mut start = comments_above(text, document, line_start(text, span.start));
    let (_, end) = section(text, document, found);
    let end = match end < text.len() {
        true => comments_above(text, document, end),
        false => end,
    };
    while end == text.len() && start > 0 {
        let above = line_start(text, u32::try_from(start - 1).map_err(|_| Refused::Unread)?);
        if !text.get(above..start).ok_or(Refused::Unread)?.trim().is_empty() {
            break;
        }
        start = above;
    }
    Ok((start, end))
}

/// The span of each `[header]` and `[[header]]` of `document`.
fn headers(document: &Document<'_>) -> impl Iterator<Item = Span> + Clone {
    document.nodes.iter().filter_map(|node| match &node.value {
        Value::Table(table) if matches!(table.kind, TableKind::Header | TableKind::ArrayElement) => Some(node.span),
        _ => None,
    })
}

/// The byte after the last byte of the value of `node`: for a table of dotted keys, of its last entry on a line of
/// keys. A table or an array of tables that a header opens has no such line.
fn last(document: &Document<'_>, node: &Node<'_>) -> u32 {
    match &node.value {
        Value::Table(table) if table.kind == TableKind::Dotted => (document.entries(table))
            .filter(|(_, inner)| {
                in_place(inner) || matches!(&inner.value, Value::Table(inner) if inner.kind == TableKind::Dotted)
            })
            .map(|(_, inner)| last(document, inner))
            .max()
            .unwrap_or(node.span.end),
        _ => node.span.end,
    }
}

/// Checks that `edited` reads back with each entry of `text` but those at `path` and `key`, in the same order, and with
/// `key` holding `value` when one is set.
fn verify(
    (original, text, edited): (&Document<'_>, &str, &str),
    (path, key): (&[&str], &str),
    value: Option<&str>,
) -> Result<(), Refused> {
    let result = parse(edited.as_bytes()).map_err(|_| Refused::Unread)?;
    let mut at: Vec<String> = path.iter().map(|segment| (*segment).to_owned()).collect();
    at.push(key.to_owned());
    let (before, after) = (leaves(original, text), leaves(&result, edited));
    let outside = |(path, _): &&(Vec<String>, &str)| !path.starts_with(&at);
    if !before.iter().filter(outside).eq(after.iter().filter(outside)) {
        return Err(Refused::Unread);
    }
    let node = node_at(&result, &at);
    match value {
        Some(value) if node.and_then(|node| edited.get(node.span.range())) == Some(value) => Ok(()),
        // An empty table that stays holds no value, but it is still an entry.
        None if node.is_none() => Ok(()),
        _ => Err(Refused::Unread),
    }
}

/// Each value of `document` that is not a table, in source order: its path and its text. The order of the tables is not
/// the source order: a table of dotted keys takes the place of its first key.
fn leaves<'a>(document: &Document<'_>, text: &'a str) -> Vec<(Vec<String>, &'a str)> {
    let mut leaves = Vec::new();
    let mut pending: Vec<_> = document
        .entries(document.root())
        .map(|(key, node)| (vec![key.name.to_string()], node))
        .collect();
    while let Some((at, node)) = pending.pop() {
        match &node.value {
            Value::Table(table) => {
                for (key, inner) in document.entries(table).rev() {
                    let mut path = at.clone();
                    path.push(key.name.to_string());
                    pending.push((path, inner));
                }
            }
            Value::Array(array) if array.kind == ArrayKind::OfTables || inline_tables(document, array).is_some() => {
                for (index, item) in document.items(array).enumerate().rev() {
                    let mut path = at.clone();
                    path.push(index.to_string());
                    pending.push((path, item));
                }
            }
            _ => leaves.push((node.span.start, at, text.get(node.span.range()).unwrap_or_default())),
        }
    }
    leaves.sort_unstable_by_key(|(start, _, _)| *start);
    leaves.into_iter().map(|(_, path, text)| (path, text)).collect()
}

/// The node at `path`: a key of a table, or an index of an array.
fn node_at<'d, 'a>(document: &'d Document<'a>, path: &[String]) -> Option<&'d Node<'a>> {
    let (first, rest) = path.split_first()?;
    let mut node = document.get(document.root(), first)?;
    for segment in rest {
        node = match &node.value {
            Value::Table(table) => document.get(table, segment)?,
            Value::Array(array) => document.items(array).nth(segment.parse().ok()?)?,
            _ => return None,
        };
    }
    Some(node)
}

/// `text` with the bytes from `start` to `end` replaced by `with`. A bound inside a character is a defect.
fn cut(text: &str, (start, end): (usize, usize), with: &str) -> Result<String, Refused> {
    match (text.get(..start), text.get(end..)) {
        (Some(before), Some(after)) => Ok(format!("{before}{with}{after}")),
        _ => Err(Refused::Unread),
    }
}

/// `text` with `line` and a line ending at `at`, the start of a line. At the end of a last line with no ending, the line
/// takes one before it.
fn line_at(text: &str, at: usize, line: &str) -> Result<String, Refused> {
    let nl = newline(text);
    let lead = if at == text.len() && !text.is_empty() && !text.ends_with('\n') {
        nl
    } else {
        ""
    };
    cut(text, (at, at), &format!("{lead}{line}{nl}"))
}

/// The start of the line of `at`.
fn line_start(text: &str, at: u32) -> usize {
    let bytes = text.as_bytes().get(..at as usize).unwrap_or_default();
    bytes
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |newline| newline + 1)
}

/// The start of the line after the line of `at`, or the end of `text`.
fn line_end(text: &str, at: u32) -> usize {
    let bytes = text.as_bytes().get(at as usize..).unwrap_or_default();
    (bytes.iter().position(|&byte| byte == b'\n')).map_or(text.len(), |newline| at as usize + newline + 1)
}

/// The start of the comment lines directly above the line at `start`, or `start`. A line of a string of `document` is
/// not a comment, also when it starts with `#`.
fn comments_above(text: &str, document: &Document<'_>, mut start: usize) -> usize {
    let bytes = text.as_bytes();
    while start > 0 {
        let above = (bytes[..start - 1].iter().rposition(|&byte| byte == b'\n')).map_or(0, |newline| newline + 1);
        let mark = above + indent(text, above).len();
        // The parser knows each comment, also a `#` in no string and in no key.
        if !u32::try_from(mark).is_ok_and(|mark| document.comments.binary_search(&mark).is_ok()) {
            break;
        }
        start = above;
    }
    start
}

/// The spaces and tabs that start the line at `start`.
fn indent(text: &str, start: usize) -> &str {
    let rest = text.get(start..).unwrap_or_default();
    let end = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    rest.get(..end).unwrap_or_default()
}

/// The line ending of `text`: CRLF where it has one, else LF.
fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// The comments of a document. Each key and each header holds its comments. The comment lines
/// below the last of them end the document.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Comments {
    /// Each key and each header, in source order.
    pub items: Vec<Item>,
    /// The comment lines with no key or header below them.
    pub end: Vec<String>,
}

/// A key or a header of a document, and its comments.
#[derive(Debug, PartialEq, Eq)]
pub struct Item {
    /// The byte where its line starts.
    pub line: usize,
    /// Its path. The path of an element of an array of tables holds its index.
    pub path: Vec<String>,
    /// How many segments of the path name the table that holds it: the table of a header, or of the line of a key.
    /// The other segments of a key are those of its line.
    pub table: usize,
    /// The text of each of its comments from its `#`, in source order.
    pub comments: Vec<String>,
}

impl Comments {
    /// Whether the document has no comment.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.end.is_empty() && self.items.iter().all(|item| item.comments.is_empty())
    }
}

/// The comments of `document`, the document of `text`, each with its item. A
/// comment line belongs to the first key or header below it. A trailing comment belongs to the key or the header of
/// its line. A comment inside a value of more than one line belongs to the key of the value.
pub fn comments(text: &str, document: &Document<'_>) -> Comments {
    // Each key and header: the start of its line, its path, the length of the path of its table, and the span of its
    // value, none for a header.
    let mut items: Vec<(usize, Vec<String>, usize, Span)> = Vec::new();
    let mut pending = vec![(Vec::new(), 0, document.root())];
    while let Some((at, table, held)) = pending.pop() {
        for (key, inner) in document.entries(held) {
            let mut path = at.clone();
            path.push(key.name.to_string());
            match &inner.value {
                // The keys of a dotted key are on the line of the table that holds it.
                Value::Table(nested) if nested.kind == TableKind::Dotted => pending.push((path, table, nested)),
                Value::Table(nested) if nested.kind == TableKind::Implicit => {
                    let depth = path.len();
                    pending.push((path, depth, nested));
                }
                Value::Table(nested) if nested.kind == TableKind::Header => {
                    items.push((
                        line_start(text, inner.span.start),
                        path.clone(),
                        at.len(),
                        Span::default(),
                    ));
                    let depth = path.len();
                    pending.push((path, depth, nested));
                }
                Value::Array(array) if array.kind == ArrayKind::OfTables => {
                    for (index, element) in document.items(array).enumerate() {
                        let mut path = path.clone();
                        path.push(index.to_string());
                        items.push((
                            line_start(text, element.span.start),
                            path.clone(),
                            at.len(),
                            Span::default(),
                        ));
                        if let Value::Table(nested) = &element.value {
                            let depth = path.len();
                            pending.push((path, depth, nested));
                        }
                    }
                }
                _ => items.push((line_start(text, key.span.start), path, table, inner.span)),
            }
        }
    }
    items.sort_by_key(|(line, ..)| *line);
    let values: Vec<Span> = items.iter().map(|(.., value)| *value).collect();
    let mut comments = Comments {
        items: (items.into_iter())
            .map(|(line, path, table, _)| Item {
                line,
                path,
                table,
                comments: Vec::new(),
            })
            .collect(),
        end: Vec::new(),
    };
    // The next item, the last item at or above the line of a comment, and the comment lines that wait for the next item.
    let (mut next, mut last, mut above) = (0, None, Vec::new());
    for &start in &document.comments {
        let line = line_start(text, start);
        let comment = (text.get(start as usize..line_end(text, start)))
            .map_or(String::new(), |comment| comment.trim_end().to_owned());
        while let Some(item) = comments.items.get_mut(next).filter(|item| item.line <= line) {
            item.comments.append(&mut above);
            (last, next) = (Some(next), next + 1);
        }
        let own = (text.get(line..start as usize)).is_some_and(|lead| lead.trim_matches([' ', '\t']).is_empty());
        let item = last.filter(|&last| {
            let (at, value) = (comments.items[last].line, values[last]);
            (at == line && !own) || ((value.start as usize) < line && line < value.end as usize)
        });
        match item {
            Some(item) => comments.items[item].comments.push(comment),
            None => above.push(comment),
        }
    }
    match comments.items.get_mut(next) {
        Some(item) => item.comments.append(&mut above),
        None => comments.end = above,
    }
    comments
}

/// `path` and `key` as a dotted key, for a refusal.
fn shown(path: &[&str], key: &str) -> String {
    let mut shown = path.join(".");
    if !shown.is_empty() {
        shown.push('.');
    }
    shown.push_str(key);
    shown
}
