//! toml-test conformance for TOML 1.1.0 (vendored in
//! `tests/fixtures/toml/toml-test`, see its `SOURCE.md`).

use std::{collections::BTreeMap, fs, path::Path};

use subrosa::format::{
    json::{self, Event},
    toml::{self, Document, Node, Table, Value},
};

#[derive(Debug)]
enum Tree {
    Table(BTreeMap<String, Tree>),
    Array(Vec<Tree>),
    Scalar { kind: String, value: String },
}

fn from_table(document: &Document<'_>, table: &Table<'_>) -> Tree {
    Tree::Table(
        document
            .entries(table)
            .map(|(key, node)| (key.name.to_string(), from_toml(document, node)))
            .collect(),
    )
}

fn from_toml(document: &Document<'_>, node: &Node<'_>) -> Tree {
    match &node.value {
        Value::Table(table) => from_table(document, table),
        Value::Array(array) => Tree::Array(document.items(array).map(|item| from_toml(document, item)).collect()),
        Value::String(text) => scalar("string", text),
        Value::Integer(value) => scalar("integer", &value.to_string()),
        Value::Float(value) => scalar("float", &value.to_string()),
        Value::Boolean(value) => scalar("bool", &value.to_string()),
        Value::Datetime(value) => {
            let kind = match (value.date, value.time, value.offset) {
                (Some(_), Some(_), Some(_)) => "datetime",
                (Some(_), Some(_), None) => "datetime-local",
                (Some(_), None, _) => "date-local",
                (None, _, _) => "time-local",
            };
            scalar(kind, &value.to_string())
        }
    }
}

fn scalar(kind: &str, value: &str) -> Tree {
    Tree::Scalar {
        kind: kind.to_owned(),
        value: value.to_owned(),
    }
}

/// Reads the expected JSON of toml-test. An object with exactly a string `type`
/// and a string `value` is a scalar. Any other object is a table.
fn from_json(reader: &mut json::Reader<'_>, first: Event<'_>) -> Tree {
    match first {
        Event::ArrayStart => {
            let mut items = Vec::new();
            loop {
                match reader.next_event().unwrap().unwrap() {
                    Event::ArrayEnd => return Tree::Array(items),
                    event => items.push(from_json(reader, event)),
                }
            }
        }
        Event::ObjectStart => {
            let mut members = BTreeMap::new();
            loop {
                match reader.next_event().unwrap().unwrap() {
                    Event::ObjectEnd => break,
                    Event::Key(key) => {
                        let event = reader.next_event().unwrap().unwrap();
                        members.insert(key.decode().into_owned(), from_json(reader, event));
                    }
                    other => panic!("unexpected {other:?}"),
                }
            }
            let is_scalar = members.len() == 2
                && matches!(members.get("type"), Some(Tree::Scalar { kind, .. }) if kind == "json-string")
                && matches!(members.get("value"), Some(Tree::Scalar { kind, .. }) if kind == "json-string");
            if let (true, Some(Tree::Scalar { value: kind, .. }), Some(Tree::Scalar { value, .. })) =
                (is_scalar, members.get("type"), members.get("value"))
            {
                return scalar(kind, value);
            }
            Tree::Table(members)
        }
        Event::Str(text) => scalar("json-string", &text.decode()),
        other => panic!("unexpected {other:?} in expected JSON"),
    }
}

/// Date-times in RFC 3339 form with `T`, uppercase `Z`, and no trailing
/// zeros in the fraction, which is how `Datetime` displays.
fn normalize_datetime(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().enumerate().peekable();
    while let Some((index, c)) = chars.next() {
        match c {
            ' ' | 't' if index == 10 => out.push('T'),
            'z' => out.push('Z'),
            '.' => {
                let mut fraction = String::new();
                while let Some((_, digit)) = chars.next_if(|(_, c)| c.is_ascii_digit()) {
                    fraction.push(digit);
                }
                let fraction = fraction.trim_end_matches('0');
                if !fraction.is_empty() {
                    out.push('.');
                    out.push_str(fraction);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn same(ours: &Tree, expected: &Tree) -> bool {
    match (ours, expected) {
        (Tree::Table(a), Tree::Table(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|((ka, va), (kb, vb))| ka == kb && same(va, vb))
        }
        (Tree::Array(a), Tree::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y)),
        (Tree::Scalar { kind: ka, value: va }, Tree::Scalar { kind: kb, value: vb }) => {
            ka == kb
                && match ka.as_str() {
                    "float" => {
                        let parse = |text: &str| match text {
                            "inf" | "+inf" => f64::INFINITY,
                            "-inf" => f64::NEG_INFINITY,
                            "nan" | "+nan" | "-nan" => f64::NAN,
                            other => other.parse().unwrap_or(f64::NAN),
                        };
                        let (a, b) = (parse(va), parse(vb));
                        (a.is_nan() && b.is_nan()) || (a == b && a.is_sign_negative() == b.is_sign_negative())
                    }
                    "integer" => va.parse::<i64>().ok() == vb.parse::<i64>().ok(),
                    "datetime" | "datetime-local" | "date-local" | "time-local" => {
                        normalize_datetime(va) == normalize_datetime(vb)
                    }
                    _ => va == vb,
                }
        }
        _ => false,
    }
}

/// Contract: every valid case of toml-test 1.1.0 parses to its expected JSON,
/// and every invalid case is rejected. Oracle: the vendored suite. Catches a
/// grammar or decoding error and an incomplete vendored copy.
#[test]
fn toml_test_suite() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/toml/toml-test");
    let list = fs::read_to_string(root.join("files-toml-1.1.0")).expect("the vendored file list");
    let mut failures = Vec::new();
    let (mut valid, mut invalid) = (0, 0);
    for name in list.lines().filter(|name| name.ends_with(".toml")) {
        let source = fs::read(root.join(name)).expect("vendored case");
        let parsed = toml::parse(&source);
        if name.starts_with("invalid/") {
            invalid += 1;
            if parsed.is_ok() {
                failures.push(format!("{name}: accepted, must be rejected"));
            }
            continue;
        }
        valid += 1;
        let document = match parsed {
            Ok(document) => document,
            Err(error) => {
                failures.push(format!("{name}: rejected: {error}"));
                continue;
            }
        };
        let expected_json = fs::read(root.join(name.replace(".toml", ".json"))).expect("expected JSON");
        let mut reader = json::Reader::new(&expected_json).expect("valid expected JSON");
        let first = reader.next_event().unwrap().unwrap();
        let expected = from_json(&mut reader, first);
        let ours = from_table(&document, document.root());
        if !same(&ours, &expected) {
            failures.push(format!("{name}: parsed to\n  {ours:?}\nexpected\n  {expected:?}"));
        }
    }
    assert_eq!((valid, invalid), (218, 494), "the vendored suite is complete");
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
