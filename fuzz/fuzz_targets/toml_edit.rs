//! TOML edit fuzz target. For each document that parses: a new key, a new value of the first key, and the removal of
//! the first key, of the first table of the root, else of the root. For the first array of tables of the root: a new
//! key of its first element, a new element, the removal of its first element, and the removal of the array. An edit can
//! refuse, and never gives a document that does not read back with the entries of the edit. A prune of that table can
//! refuse, and else gives a document that reads. The comments of the document give each comment once, with its text.

#![no_main]

use subrosa::format::toml::{
    self, ArrayKind, Value,
    edit::{self, Refused},
};

fn run(data: &[u8]) {
    let (Ok(document), Ok(text)) = (toml::parse(data), std::str::from_utf8(data)) else {
        return;
    };
    let (path, table) = match document
        .entries(document.root())
        .find_map(|(key, node)| match &node.value {
            Value::Table(table) => Some((vec![key.name.as_ref()], table)),
            _ => None,
        }) {
        Some(found) => found,
        None => (Vec::new(), document.root()),
    };
    let first = document.entries(table).next().map(|(key, _)| key.name.as_ref());
    let mut results = vec![edit::set(text, &path, "fuzz-key", "\"value\"")];
    if let Some(first) = first {
        results.push(edit::set(text, &path, first, "1"));
        results.push(edit::remove(text, &path, first));
    }
    let array = (document.entries(document.root())).find_map(|(key, node)| match &node.value {
        Value::Array(array) if array.kind == ArrayKind::OfTables => Some(key.name.as_ref()),
        _ => None,
    });
    if let Some(array) = array {
        results.push(edit::set(text, &[array, "0"], "fuzz-key", "1"));
        results.push(edit::push(text, &[array], &[("fuzz-key", "\"value\"")]));
        results.push(edit::remove_element(text, &[array], 0));
        results.push(edit::remove(text, &[], array));
    }
    for result in results {
        assert_ne!(result, Err(Refused::Unread), "an edit of {path:?} does not read back");
    }
    if let Some(pruned) = edit::prune(text, &path) {
        assert!(
            toml::parse(pruned.as_bytes()).is_ok(),
            "a prune of {path:?} does not read"
        );
    }
    // A `#` starts a comment when the document reads no more with a `=` in its place. A `#` in a string, in a key, or
    // in a comment keeps the document readable.
    let marks: Vec<usize> = text.match_indices('#').map(|(at, _)| at).collect();
    if marks.len() > 64 {
        return;
    }
    let mut wanted: Vec<&str> = Vec::new();
    for at in marks {
        let mut changed = data.to_vec();
        changed[at] = b'=';
        if toml::parse(&changed).is_err() {
            let line = text
                .get(at..)
                .and_then(|rest| rest.split('\n').next())
                .unwrap_or_default();
            wanted.push(line.trim_end());
        }
    }
    let comments = edit::comments(text, &document);
    let mut given: Vec<&str> = (comments.items.iter())
        .flat_map(|item| &item.comments)
        .chain(&comments.end)
        .map(String::as_str)
        .collect();
    given.sort_unstable();
    wanted.sort_unstable();
    assert_eq!(given, wanted, "the comments of the document");
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
