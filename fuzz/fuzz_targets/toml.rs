//! TOML fuzz target. Parsing never panics. Every span (of each key, each value,
//! and the error) is inside the input, on character boundaries when the input
//! is UTF-8.

#![no_main]

use subrosa::format::toml::{self, Document, Node, Span, Table, Value};

fn run(data: &[u8]) {
    let _ = subrosa::source::advisory::parse(data);
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = subrosa::project::supply::licensed(text, |id| id == "MIT");
    }
    match toml::parse(data) {
        Ok(document) => {
            let text = std::str::from_utf8(data).expect("accepted input is UTF-8");
            walk_table(&document, document.root(), text);
        }
        Err(error) => match std::str::from_utf8(data) {
            Ok(text) => check(error.span, text),
            Err(_) => assert!(
                error.span.start <= error.span.end && error.span.end as usize <= data.len(),
                "{error:?} is outside the input"
            ),
        },
    }
}

fn walk_table(document: &Document<'_>, table: &Table<'_>, text: &str) {
    for (key, node) in document.entries(table) {
        check(key.span, text);
        walk(document, node, text);
    }
}

fn walk(document: &Document<'_>, node: &Node<'_>, text: &str) {
    check(node.span, text);
    match &node.value {
        Value::Table(table) => walk_table(document, table, text),
        Value::Array(array) => {
            for item in document.items(array) {
                walk(document, item, text);
            }
        }
        Value::Datetime(datetime) => {
            let _ = datetime.to_string();
        }
        _ => {}
    }
}

fn check(span: Span, text: &str) {
    assert!(span.start <= span.end, "{span:?} is inverted");
    assert!(
        text.get(span.range()).is_some(),
        "{span:?} is outside the input or splits a character"
    );
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
