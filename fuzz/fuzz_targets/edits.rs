//! Edit set fuzzing: each accepted edit names a file, no edit removes a new file, and the edits of an accepted set read
//! back unchanged from their own lines. Each accepted journal of an edit revision has one encoding.

#![no_main]

use subrosa::format::{
    edits::{JOURNAL, document, journal, journaled, read},
    json::Writer,
    record,
};

fn run(data: &[u8]) {
    if let Some((path, version)) = document(data, true) {
        assert_eq!(document(data, false).is_some(), version.is_none());
        if version.is_some() {
            assert!(!path.is_empty());
        }
    }
    if let Ok(text) = std::str::from_utf8(data)
        && let Some((path, count)) = subrosa::ops::edit::async_method(text)
    {
        assert!(count <= 12 && path.split("::").count() >= 3);
        assert!(!path.contains(['\n', '(', ')', ';', '{', '}']));
        assert_eq!(format!("{path}/{count}"), text);
    }
    // The input as a body in the frame reaches the reader of the journal past the digest of the frame.
    for bytes in [data.to_vec(), record::seal([&record::start(JOURNAL), data].concat())] {
        if let Some(read) = journaled(&bytes) {
            assert_eq!(journal(&read), bytes);
        }
    }
    let Ok(edits) = read(data) else {
        return;
    };
    let mut lines = String::new();
    for edit in &edits {
        assert!(!edit.path.is_empty());
        assert!(edit.base.is_some() || edit.content.is_some());
        let mut w = Writer::new();
        w.object_start();
        w.key("path");
        w.string(&edit.path);
        w.key("base");
        match edit.base {
            Some(base) => w.string(&base.to_string()),
            None => w.null(),
        }
        w.key("content");
        match &edit.content {
            Some(content) => w.string(content),
            None => w.null(),
        }
        w.object_end();
        lines.push_str(&w.finish());
        lines.push('\n');
    }
    assert_eq!(read(lines.as_bytes()), Ok(edits));
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
