//! TOML tables from JSON: the `[package.metadata]` that the facts give as JSON, written again as TOML.

use std::fmt::Write as _;

use super::{Value, key, parse, quote};
use crate::format::json::{Event, Reader};

/// A JSON value, with the members of each object in their order.
enum Json {
    Text(String),
    /// The text of a number.
    Number(String),
    Bool(bool),
    Null,
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

/// The JSON object `json` as the TOML table at the dotted header `header`, such as `package.metadata`: the keys of each
/// table that hold no object first, then a table of its own for each object, with no header for a table that holds only
/// tables. An object in an array is an inline table. A datetime in the object form of the `toml` crate of Cargo is a
/// datetime again. A `null`, which no TOML value gives, is left out. `None` for text that is no JSON object.
#[must_use]
pub fn tables(header: &str, json: &str) -> Option<String> {
    let mut reader = Reader::new(json.as_bytes()).ok()?;
    let first = reader.next_event().ok()??;
    let Json::Object(members) = read(&mut reader, first)? else {
        return None;
    };
    let mut text = String::new();
    table(&mut text, header, &members);
    Some(text)
}

/// The value that starts with `event`.
fn read(reader: &mut Reader<'_>, event: Event<'_>) -> Option<Json> {
    Some(match event {
        Event::ObjectStart => {
            let mut members = Vec::new();
            loop {
                match reader.next_event().ok()?? {
                    Event::ObjectEnd => break Json::Object(members),
                    Event::Key(name) => {
                        let next = reader.next_event().ok()??;
                        members.push((name.decode().into_owned(), read(reader, next)?));
                    }
                    _ => return None,
                }
            }
        }
        Event::ArrayStart => {
            let mut items = Vec::new();
            loop {
                match reader.next_event().ok()?? {
                    Event::ArrayEnd => break Json::List(items),
                    next => items.push(read(reader, next)?),
                }
            }
        }
        Event::Str(text) => Json::Text(text.decode().into_owned()),
        Event::Number(number) => Json::Number(number.lexeme().to_owned()),
        Event::Bool(value) => Json::Bool(value),
        Event::Null => Json::Null,
        Event::ObjectEnd | Event::ArrayEnd | Event::Key(_) => return None,
    })
}

/// Writes the table `members` at `header`, then each table below it.
fn table(text: &mut String, header: &str, members: &[(String, Json)]) {
    let below = |value: &Json| matches!(value, Json::Object(inner) if datetime(inner).is_none());
    let (tables, values): (Vec<_>, Vec<_>) = (members.iter())
        .filter(|(_, value)| !matches!(value, Json::Null))
        .partition(|(_, value)| below(value));
    if !values.is_empty() || tables.is_empty() {
        writeln!(text, "\n[{header}]").unwrap_or_default();
    }
    for (name, value) in values {
        writeln!(text, "{} = {}", key(name), inline(value)).unwrap_or_default();
    }
    for (name, value) in tables {
        if let Json::Object(inner) = value {
            table(text, &format!("{header}.{}", key(name)), inner);
        }
    }
}

/// The TOML text of `value` on one line.
fn inline(value: &Json) -> String {
    match value {
        Json::Text(text) => quote(text),
        Json::Number(text) => text.clone(),
        Json::Bool(value) => value.to_string(),
        Json::Null => String::new(),
        Json::List(items) => {
            let items: Vec<String> = (items.iter())
                .filter(|item| !matches!(item, Json::Null))
                .map(inline)
                .collect();
            format!("[{}]", items.join(", "))
        }
        Json::Object(members) => match datetime(members) {
            Some(datetime) => datetime.to_owned(),
            None => {
                let members: Vec<String> = (members.iter())
                    .filter(|(_, value)| !matches!(value, Json::Null))
                    .map(|(name, value)| format!("{} = {}", key(name), inline(value)))
                    .collect();
                match members.is_empty() {
                    true => "{}".to_owned(),
                    false => format!("{{ {} }}", members.join(", ")),
                }
            }
        },
    }
}

/// The text of the datetime that `members` give in the object form of the `toml` crate, when it reads as a TOML
/// datetime.
fn datetime(members: &[(String, Json)]) -> Option<&str> {
    let [(name, Json::Text(text))] = members else {
        return None;
    };
    let read = (name == "$__toml_private_datetime").then(|| format!("x = {text}"))?;
    let read = parse(read.as_bytes()).ok()?;
    matches!(read.get(read.root(), "x")?.value, Value::Datetime(_)).then_some(text.as_str())
}
