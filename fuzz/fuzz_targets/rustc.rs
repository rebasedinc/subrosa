//! rustc message fuzz target. Reading never panics. A diagnostic keeps its line byte for byte, also through the store
//! encoding, where two diagnostics share one buffer. Each edit of a suggestion starts at or before its end. Each
//! suggestion has edits, and no two of its edits overlap or start at one byte. The primary span starts at or before its
//! end, and no diagnostic is both an error and a warning. The same bytes as a Rust source go to the
//! reader of the crate prelude, which never panics. Each attribute that it gives starts with `#`, ends with `]`, and
//! holds the name of the owned lint, and so does the `feature` attribute that it gives. They also go to the reader of
//! crate names, which never panics and gives each name a line of the source, and to the reader of a test crate source,
//! which never panics. Each attribute that it gives, also of a module, starts with `#` and ends with `]`, and the source
//! holds the string of each call. Each test, each call, each statement that blocks the calls of a test, and the first
//! module of another file or macro call has a line of the source.

#![no_main]

use subrosa::format::{
    rustc::{Message, crate_lines, decode, encode, message, owned_attributes, test_source, unstable_feature},
    state::{Decoder, Writer},
};

fn run(data: &[u8]) {
    if data.starts_with(b"alias/") {
        documentation(data);
    }
    if let Ok(source) = std::str::from_utf8(data) {
        for attribute in owned_attributes(source) {
            let whole = attribute.starts_with('#') && attribute.ends_with(']');
            assert!(whole && attribute.contains("unused_crate_dependencies"), "{attribute}");
        }
        if let Some(attribute) = unstable_feature(source) {
            assert!(attribute.starts_with('#') && attribute.ends_with(']') && attribute.contains("feature"));
        }
        let lines = source.matches('\n').count() + 1;
        let names = ["anyhow", "r", "crate", "use"].map(str::to_owned);
        for line in crate_lines(source, &names).into_iter().flatten() {
            assert!((1..=lines).contains(&line), "{line} of {lines}");
        }
        if let Some(read) = test_source(source) {
            let calls = || read.tests.iter().flat_map(|test| test.calls.iter().flatten());
            let tests = (read.tests.iter()).flat_map(|test| test.modules.iter().chain(&test.attributes));
            for attribute in (read.inner.iter())
                .chain(tests)
                .chain(calls().flat_map(|call| &call.attributes))
            {
                assert!(attribute.starts_with('#') && attribute.ends_with(']'), "{attribute}");
            }
            let blocked = read.tests.iter().filter_map(|test| test.calls.as_ref().err());
            for line in (read.tests.iter().map(|test| &test.line))
                .chain(blocked)
                .chain(&read.more)
            {
                assert!((1..=lines).contains(line), "{line} of {lines}");
            }
            for call in calls() {
                assert!((1..=lines).contains(&call.line) && source.contains(&format!("\"{}\"", call.path)));
            }
        }
    }
    let Some(Message::Diagnostic(diagnostic)) = message(data) else {
        return;
    };
    assert_eq!(diagnostic.json().as_bytes(), data);
    drop(diagnostic.rendered());
    drop(diagnostic.message());
    drop(diagnostic.unused_externs());
    assert!(!(diagnostic.is_error() && diagnostic.is_warning()));
    if let Some(span) = diagnostic.primary() {
        assert!(span.start <= span.end, "{span:?}");
    }
    for edits in diagnostic.suggestions() {
        assert!(!edits.is_empty());
        for edit in &edits {
            assert!(edit.span.start <= edit.span.end, "{edit:?}");
        }
        for pair in edits.windows(2) {
            let (a, b) = (&pair[0].span, &pair[1].span);
            assert!(a.file != b.file || b.start >= a.end.max(a.start + 1), "{a:?} {b:?}");
        }
    }
    let two = [diagnostic.clone(), diagnostic];
    let mut writer = Writer::default();
    encode(&two, &mut writer);
    let bytes = writer.finish();
    let mut decoder = Decoder::new(&bytes);
    let decoded = decode(&mut decoder).expect("a record reads its diagnostics");
    assert!(decoder.rest().is_empty());
    let codes = |all: &[subrosa::format::rustc::Reported]| -> Vec<(String, Option<String>, bool)> {
        (all.iter())
            .map(|one| (one.json().to_owned(), one.code().map(str::to_owned), one.is_warning()))
            .collect()
    };
    assert_eq!(codes(&decoded), codes(&two));
}

/// Mutates the native search root and its fragments. A published root must read back with the same row order.
fn documentation(data: &[u8]) {
    use std::{collections::BTreeMap, io};

    let mut files = BTreeMap::new();
    for line in data.split(|&byte| byte == b'\n').take(4096) {
        if let Some(tab) = line.iter().position(|&byte| byte == b'\t')
            && let Ok(path) = std::str::from_utf8(&line[..tab])
        {
            files.insert(path.to_owned(), line[tab + 1..].to_vec());
        }
    }
    let name = |col: &str, [a, b, c, d, e]: [u8; 5]| format!("{col}/{a:02x}{b:02x}{c:02x}{d:02x}{e:02x}.js");
    let Some(root) = files.get("root-1.js") else { return };
    let mut saved = BTreeMap::new();
    let result = subrosa::format::rustdoc::canonicalize(
        root,
        |col, hash| {
            files
                .get(&name(col, hash))
                .cloned()
                .ok_or(io::ErrorKind::NotFound.into())
        },
        |col, hash, content| {
            saved.insert(name(col, hash), content.to_vec());
            Ok(())
        },
    );
    if let Ok(index) = result {
        files.extend(saved);
        let again = subrosa::format::rustdoc::canonicalize(
            &index.root,
            |col, hash| {
                files
                    .get(&name(col, hash))
                    .cloned()
                    .ok_or(io::ErrorKind::NotFound.into())
            },
            |col, hash, content| {
                assert_eq!(files.get(&name(col, hash)).map(Vec::as_slice), Some(content));
                Ok(())
            },
        )
        .expect("a published search root must read back");
        assert_eq!(again.root, index.root);
        assert!(again.obsolete.is_empty());
    }
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
