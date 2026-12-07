//! Spans, borrowing, limits, error positions, and written keys and strings.
//! Conformance to the specification is covered by the toml-test suite.

use std::borrow::Cow;

use super::*;

const SOURCE: &str = r#"name = "sr"   # the tool
[deps]
serde = { version = "1", features = ["derive"] }
"quoted.key" = 'literal'
a.b.c = 1

[[bin]]
path = "src/main.rs"
[[bin]]
path = """
multi\
   line"""
"#;

fn text(span: Span) -> &'static str {
    SOURCE.get(span.range()).expect("spans are on character boundaries")
}

fn entry<'d>(document: &'d Document<'d>, table: &'d Table<'d>, key: &str) -> (&'d Key<'d>, &'d Node<'d>) {
    document
        .entries(table)
        .find(|(name, _)| name.name == key)
        .unwrap_or_else(|| panic!("no key {key}"))
}

fn table<'d>(node: &'d Node<'_>) -> &'d Table<'d> {
    match &node.value {
        Value::Table(table) => table,
        other => panic!("not a table: {other:?}"),
    }
}

/// Contract (`Node::span`): an array of tables spans its first
/// `[[header]]`, and each element spans its own. Positions come from the
/// source text. Catches the array's span moving to a later header, which
/// would point edits and diagnostics at the wrong `[[bin]]`.
#[test]
fn arrays_of_tables_span_their_first_header() {
    let document = parse(SOURCE.as_bytes()).unwrap();
    let (_, bins) = entry(&document, document.root(), "bin");
    let first = SOURCE.find("[[bin]]").unwrap();
    let second = SOURCE.rfind("[[bin]]").unwrap();
    assert_eq!(bins.span.range(), first..first + "[[bin]]".len());
    let Value::Array(array) = &bins.value else {
        panic!("not an array: {:?}", bins.value)
    };
    let starts: Vec<usize> = document.items(array).map(|node| node.span.range().start).collect();
    assert_eq!(starts, [first, second]);
}

/// Contract (`Node::span`): each key and value spans its exact source text. A
/// quoted key includes its quotes. A dotted key spans each segment. An inline
/// table or array spans the whole value. A table spans its header. Positions
/// come from the source text. Catches a span that leaves out quotes or covers
/// part of a value.
#[test]
fn every_key_and_value_has_its_source_span() {
    let document = parse(SOURCE.as_bytes()).unwrap();
    let root = document.root();
    let (name, value) = entry(&document, root, "name");
    assert_eq!((text(name.span), text(value.span)), ("name", "\"sr\""));

    let (deps_key, deps) = entry(&document, root, "deps");
    assert_eq!((text(deps_key.span), text(deps.span)), ("deps", "[deps]"));
    let deps = table(deps);
    let (_, serde) = entry(&document, deps, "serde");
    assert_eq!(text(serde.span), r#"{ version = "1", features = ["derive"] }"#);
    let (features, list) = entry(&document, table(serde), "features");
    assert_eq!((text(features.span), text(list.span)), ("features", r#"["derive"]"#));

    let (quoted, literal) = entry(&document, deps, "quoted.key");
    assert_eq!((text(quoted.span), text(literal.span)), ("\"quoted.key\"", "'literal'"));

    let (a, a_table) = entry(&document, deps, "a");
    assert_eq!((text(a.span), text(a_table.span)), ("a", "a"));
    assert_eq!(table(a_table).kind, TableKind::Dotted);
    let (_, b) = entry(&document, table(a_table), "b");
    let (c, one) = entry(&document, table(b), "c");
    assert_eq!((text(c.span), text(one.span)), ("c", "1"));

    let (_, bins) = entry(&document, root, "bin");
    let Value::Array(bins) = &bins.value else { panic!() };
    assert_eq!(bins.kind, ArrayKind::OfTables);
    assert_eq!(
        document.items(bins).map(|node| text(node.span)).collect::<Vec<_>>(),
        ["[[bin]]", "[[bin]]"]
    );
    let (_, multi) = entry(&document, table(document.items(bins).nth(1).unwrap()), "path");
    assert!(text(multi.span).starts_with("\"\"\"") && text(multi.span).ends_with("line\"\"\""));
}

/// Contract (`Document`): a string that needs no decoding borrows from the
/// source. A multi-line string with a line-ending backslash decodes into an
/// owned string. Catches a needless allocation and a wrong decoding.
#[test]
fn strings_borrow_unless_decoded() {
    let document = parse(SOURCE.as_bytes()).unwrap();
    let (_, name) = entry(&document, document.root(), "name");
    assert!(matches!(&name.value, Value::String(Cow::Borrowed("sr"))));
    let (_, bins) = entry(&document, document.root(), "bin");
    let Value::Array(bins) = &bins.value else { panic!() };
    let (_, multi) = entry(&document, table(document.items(bins).nth(1).unwrap()), "path");
    assert!(matches!(&multi.value, Value::String(Cow::Owned(text)) if text == "multiline"));
}

/// Contract (`key`, `quote`): a key and a string that subrosa writes parse back to
/// the same text. A key is bare only when TOML reads it whole. Each control
/// character is escaped, because TOML forbids it raw. Catches a dotted or
/// empty key written bare, and a raw control character. Oracle: the parser,
/// which the toml-test suite checks.
#[test]
fn written_keys_and_strings_parse_back() {
    for text in ["serde", "a.b", "", "\"\\\n\t\r\u{1}\u{7f}"] {
        let line = format!("{} = {}", key(text), quote(text));
        let document = parse(line.as_bytes()).unwrap();
        let (_, node) = entry(&document, document.root(), text);
        assert!(matches!(&node.value, Value::String(value) if value == text), "{line}");
    }
}

/// Contract: each rule violation has its error kind and a span over the text
/// that breaks the rule. Expected spans are derived by hand from the TOML 1.1
/// specification. Catches a span on the first definition instead of the
/// duplicate.
#[test]
fn errors_point_at_the_offending_text() {
    let cases: &[(&str, ErrorKind, &str)] = &[
        ("a = 1\na = 2", ErrorKind::DuplicateKey, "a"),
        ("[t]\n[t]", ErrorKind::DuplicateTable, "[t]"),
        ("t = {}\n[t]", ErrorKind::ExtendsInlineValue, "[t]"),
        ("[t.x]\n[t]\nx.y = 1", ErrorKind::DottedKeyConflict, "x"),
        ("a.b = 1\n[a]", ErrorKind::DottedKeyConflict, "[a]"),
        ("a = 1\n[[a]]", ErrorKind::NotAnArrayOfTables, "[[a]]"),
        ("a = \"x", ErrorKind::UnterminatedString, "\"x"),
        ("a = 01", ErrorKind::InvalidNumber, "01"),
        (
            "a = 9223372036854775808",
            ErrorKind::IntegerOverflow,
            "9223372036854775808",
        ),
        ("a = 2026-02-30", ErrorKind::InvalidDatetime, "2026-02-30"),
        ("a = \"\\q\"", ErrorKind::InvalidEscape, "\\q"),
        ("a = \"\\é\"", ErrorKind::InvalidEscape, "\\é"),
        ("a = \"\\xAé\"", ErrorKind::InvalidEscape, "\\xAé"),
        ("a = \"x\\", ErrorKind::UnexpectedEnd, "\\"),
        (
            "a = 1 b = 2",
            ErrorKind::Unexpected {
                expected: "a new line after the expression",
            },
            "b",
        ),
    ];
    for &(source, kind, pointed) in cases {
        let error = parse(source.as_bytes()).expect_err(source);
        assert_eq!(
            (error.kind, source.get(error.span.range()).unwrap_or_default()),
            (kind, pointed),
            "{source:?}"
        );
    }
}

/// Contract (`MAX_DEPTH`, `MAX_BYTES`): arrays nest at most 128 deep, and input over 64 MiB is `TooLarge` before
/// anything else is checked, even when it is not UTF-8. Catches an off-by-one depth limit and a size check that runs
/// after the full UTF-8 scan.
#[test]
fn limits_hold() {
    let deep = format!("a = {}{}", "[".repeat(129), "]".repeat(129));
    assert_eq!(parse(deep.as_bytes()).unwrap_err().kind, ErrorKind::TooDeep);
    let ok = format!("a = {}{}", "[".repeat(128), "]".repeat(128));
    parse(ok.as_bytes()).unwrap();
    // Size is checked before UTF-8, so oversized input is never scanned.
    let mut large = vec![b' '; MAX_BYTES + 1];
    large[0] = 0xff;
    assert_eq!(parse(&large).unwrap_err().kind, ErrorKind::TooLarge);
    assert_eq!(parse(b"a = \"\xff\"").unwrap_err().kind, ErrorKind::InvalidUtf8);
}

/// Contract (`Document` navigation): `entries` visits a table in source order,
/// which edits need (`path` goes after the last entry). A typed lookup gives
/// `Ok(None)` for an absent key. For a key that holds another type, it gives a
/// `TypeMismatch` with the spans of the key and value and both kinds, never
/// "absent". Spans are counted by hand in the literal: `z` 0..1 and `1` 4..5.
/// `a` 6..7 and `"x"` 10..13. `bin` 16..19 in `[[bin]]` 14..21. `m` 34..35 in
/// `[m]` 33..36. Catches entries visited in key order, a wrong type reported as
/// absent, and `table` resolving an array of tables to its last element.
#[test]
fn navigation_keeps_source_order_and_value_types() {
    let document = parse(b"z = 1\na = \"x\"\n[[bin]]\nname = \"b\"\n[m]\nk = [1, 2]\n").unwrap();
    let root = document.root();
    let keys: Vec<&str> = document.entries(root).map(|(key, _)| &*key.name).collect();
    assert_eq!(keys, ["z", "a", "bin", "m"]);

    let mismatch = |key: (u32, u32), value: (u32, u32), expected, found| TypeMismatch {
        key: Span {
            start: key.0,
            end: key.1,
        },
        value: Span {
            start: value.0,
            end: value.1,
        },
        expected,
        found,
    };
    assert_eq!(document.string(root, "a"), Ok(Some("x")));
    assert_eq!(document.string(root, "missing"), Ok(None));
    assert_eq!(
        document.string(root, "z"),
        Err(mismatch((0, 1), (4, 5), ValueKind::String, ValueKind::Integer))
    );
    assert_eq!(
        document.table(root, "bin").err(),
        Some(mismatch((16, 19), (14, 21), ValueKind::Table, ValueKind::Array))
    );
    assert_eq!(
        document.table(root, "a").err(),
        Some(mismatch((6, 7), (10, 13), ValueKind::Table, ValueKind::String))
    );
    assert_eq!(
        document.array(root, "m").err(),
        Some(mismatch((34, 35), (33, 36), ValueKind::Array, ValueKind::Table))
    );
    let m = document.table(root, "m").unwrap().expect("`m` is a table");
    let k = document.array(m, "k").unwrap().expect("`k` is an array");
    let items: Vec<i64> = document
        .items(k)
        .map(|item| match item.value {
            Value::Integer(value) => value,
            ref other => panic!("not an integer: {other:?}"),
        })
        .collect();
    assert_eq!(items, [1, 2]);
}

/// The `TooDeep` error's span in `source`, or a panic if it parses.
fn too_deep(source: &str) -> std::ops::Range<usize> {
    let error = parse(source.as_bytes()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::TooDeep, "{source:?}");
    error.span.range()
}

/// Contract (`MAX_DEPTH`): tables count toward the nesting limit, with arrays, however they are written: header
/// segments, dotted-key segments, inline tables, or an array of tables with its element. The error points at what
/// crosses the limit. Catches a limit on inline values only. Oracle: by hand, in `[a.a.….a]` segment `i` (from 0) is
/// bytes `1 + 2i`, and in a dotted key it is bytes `2i`.
#[test]
fn table_nesting_is_limited_however_written() {
    let path = |segments: usize| vec!["a"; segments].join(".");
    parse(format!("[{}]", path(128)).as_bytes()).unwrap();
    assert_eq!(too_deep(&format!("[{}]", path(129))), 257..258);
    // 129 segments are 128 tables and a value. 130 are one table too many.
    parse(format!("{} = 1", path(129)).as_bytes()).unwrap();
    assert_eq!(too_deep(&format!("{} = 1", path(130))), 256..257);

    // Mixed: the header of 124 segments is 124 deep, and `c` is 125. The inline
    // table at `d` is 126, and the one at `e` is 127. The array (or inline table)
    // at `f` is 128. The inline table at `g` would be 129.
    let header = format!("[{}]\n", path(124));
    parse(format!("{header}c.d = {{ e = {{ f = [1] }} }}\n").as_bytes()).unwrap();
    let source = format!("{header}c.d = {{ e = {{ f = {{ g = {{ h = 1 }} }} }} }}\n");
    let deepest = source.rfind('{').unwrap();
    assert_eq!(too_deep(&source), deepest..deepest + 1);
    // An array of tables and its element are one level each. The array at the
    // end of 127 segments is 127 deep and its element 128. Thus the table `b`
    // of the element and the inline table `c` are 129 deep.
    let array = path(127);
    let source = format!("[[{array}]]\n[{array}.b]\n");
    let b = source.find('b').unwrap();
    assert_eq!(too_deep(&source), b..b + 1);
    let source = format!("[[{array}]]\nc = {{}}\n");
    let brace = source.find('{').unwrap();
    assert_eq!(too_deep(&source), brace..brace + 1);
}

/// Contract (`Error::span`, `Error::message`, and the same on `TypeMismatch`):
/// a diagnostic takes the range and the description directly from the error.
/// The message has no position, and `Display` adds it. Hand-derived: in `a = 1
/// b = 2`, the parser stops at `b`, byte 6. In `z = 1`, the value `1` is byte
/// 4. Catches a span moved off the bad text, and a message that repeats the
/// position.
#[test]
fn errors_have_a_span_and_a_message() {
    let error = parse(b"a = 1 b = 2").unwrap_err();
    assert_eq!(
        (error.span(), error.message()),
        (6..7, "expected a new line after the expression".to_owned())
    );
    assert_eq!(error.to_string(), "expected a new line after the expression at byte 6");
    let document = parse(b"z = 1").unwrap();
    let mismatch = document.string(document.root(), "z").unwrap_err();
    assert_eq!(
        (mismatch.span(), mismatch.message()),
        (4..5, "expected a string, found an integer".to_owned())
    );
}

/// Contract (`Date::unix_days` and `Date::from_unix_days`): convert between Gregorian dates and day counts from
/// 1970-01-01. Catches misplaced leap days, wrongly leap-marked centuries, shifted months, and dates before 1970
/// rounded up. Oracle: Python's `datetime.date` subtraction.
#[test]
fn dates_count_days_from_the_unix_epoch() {
    let cases = [
        ((2026, 11, 1), 20_758),
        ((2000, 2, 29), 11_016),
        ((1969, 12, 31), -1),
        ((2100, 3, 1), 47_541),
    ];
    for ((year, month, day), days) in cases {
        assert_eq!(Date { year, month, day }.unix_days(), days, "{year}-{month}-{day}");
        assert_eq!(Date::from_unix_days(days), Date { year, month, day }, "{days}");
    }
}
