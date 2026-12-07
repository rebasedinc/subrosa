//! Span-preserving edits. Each expected text is derived by hand from the rules of the design.

use super::edit::{Refused, comments, prune, push, remove, remove_element, set};

/// Contract: a new key of a `[header]` table takes its place in order where the keys of its section are in order,
/// before the comments of the next key, else a line after the last entry of its section. Catches an edit that appends to
/// an ordered table, splits a comment from its key, or writes into the next section.
#[test]
fn a_new_key_of_a_section_keeps_its_order_and_its_comments() {
    let ordered = "[package]\nname = \"a\"\n\n[deps]\nanyhow = \"1\"\n# for json\nserde = \"1\"\n";
    assert_eq!(
        set(ordered, &["deps"], "regex", "\"1.11.0\""),
        Ok(
            "[package]\nname = \"a\"\n\n[deps]\nanyhow = \"1\"\nregex = \"1.11.0\"\n# for json\nserde = \"1\"\n"
                .to_owned()
        )
    );
    let unordered = "[deps]\nserde = \"1\"\nanyhow = \"1\"\n\n[test-deps]\nx = \"1\"\n";
    assert_eq!(
        set(unordered, &["deps"], "regex", "\"1\""),
        Ok("[deps]\nserde = \"1\"\nanyhow = \"1\"\nregex = \"1\"\n\n[test-deps]\nx = \"1\"\n".to_owned())
    );
    assert_eq!(
        set("[deps]\n\n[x]\n", &["deps"], "a", "1"),
        Ok("[deps]\na = 1\n\n[x]\n".to_owned())
    );
    assert_eq!(
        set("[deps]\r\nserde = \"1\"\r\n", &["deps"], "regex", "\"1\""),
        Ok("[deps]\r\nregex = \"1\"\r\nserde = \"1\"\r\n".to_owned())
    );
}

/// Contract: a key that exists takes the new text of its value, and keeps its comment. An inline table takes a new key
/// before its `}`. A table of dotted keys takes a new dotted key after its last one, with the prefix of that key. A
/// table that a header opens below it holds no line of keys. Catches a replace that drops a comment, an inline entry on
/// a line of its own, a dotted key without its prefix, and a key after the header of a table below (`[[b.b]]`).
#[test]
fn a_key_takes_the_form_of_its_table() {
    assert_eq!(
        set("[deps]\nserde = \"1\" # pinned\n", &["deps"], "serde", "\"1.0.219\""),
        Ok("[deps]\nserde = \"1.0.219\" # pinned\n".to_owned())
    );
    assert_eq!(
        set(
            "[deps]\nserde = { version = \"1\" }\n",
            &["deps", "serde"],
            "features",
            "[\"derive\"]"
        ),
        Ok("[deps]\nserde = { version = \"1\", features = [\"derive\"] }\n".to_owned())
    );
    assert_eq!(set("x = {}\n", &["x"], "a", "1"), Ok("x = { a = 1 }\n".to_owned()));
    assert_eq!(
        set(
            "deps.serde = \"1\"\n[package]\nname = \"a\"\n",
            &["deps"],
            "regex",
            "\"1\""
        ),
        Ok("deps.serde = \"1\"\ndeps.regex = \"1\"\n[package]\nname = \"a\"\n".to_owned())
    );
    assert_eq!(
        set("b.x = 1 # c\n\n[[b.b]]\nt = 1\n", &["b"], "k", "2"),
        Ok("b.x = 1 # c\nb.k = 2\n\n[[b.b]]\nt = 1\n".to_owned())
    );
    assert_eq!(
        set("b.c.x = 1\n[b.c.d]\ny = 2\n", &[], "z", "3"),
        Ok("b.c.x = 1\nz = 3\n[b.c.d]\ny = 2\n".to_owned())
    );
    assert_eq!(
        set("[a.b.c.d]\n[a]\nb.x = 1\nb.c.y = 2\n", &["a", "b"], "z", "3"),
        Ok("[a.b.c.d]\n[a]\nb.x = 1\nb.z = 3\nb.c.y = 2\n".to_owned())
    );
}

/// Contract: an absent table is a new `[header]` at the end of the document, after an empty line. Catches a header in
/// the middle of a section, a document left with no final newline, and a nested path written with one segment.
#[test]
fn an_absent_table_is_a_new_header_at_the_end() {
    let package = "[package]\nname = \"a\"\n";
    assert_eq!(
        set(package, &["deps"], "serde", "\"1\""),
        Ok("[package]\nname = \"a\"\n\n[deps]\nserde = \"1\"\n".to_owned())
    );
    assert_eq!(
        set("[package]\nname = \"a\"", &["crates", "cli", "deps"], "clap", "\"4\""),
        Ok("[package]\nname = \"a\"\n\n[crates.cli.deps]\nclap = \"4\"\n".to_owned())
    );
}

/// Contract: a removed key takes its lines, its comment, and each comment line directly above it. In an inline table,
/// the entry takes one comma, and a last entry leaves `{}`. The first dotted key of a table can go, also when the
/// table then starts after another key. Catches a comment left behind, a value cut at its first line, a dangling comma,
/// and a check of the result that takes the order of the tables for the order of the source.
#[test]
fn a_removed_key_takes_its_lines_and_its_comments() {
    let deps = "[deps]\nanyhow = \"1\"\n# for json\nserde = \"1\" # x\nregex = \"1\"\n";
    assert_eq!(
        remove(deps, &["deps"], "serde"),
        Ok("[deps]\nanyhow = \"1\"\nregex = \"1\"\n".to_owned())
    );
    assert_eq!(
        remove("[deps]\na = [\n  \"x\",\n]\nb = 1\n", &["deps"], "a"),
        Ok("[deps]\nb = 1\n".to_owned())
    );
    let inline = "[deps]\nserde = { version = \"1\", features = [\"derive\"] }\n";
    assert_eq!(
        remove(inline, &["deps", "serde"], "version"),
        Ok("[deps]\nserde = { features = [\"derive\"] }\n".to_owned())
    );
    assert_eq!(
        remove(inline, &["deps", "serde"], "features"),
        Ok("[deps]\nserde = { version = \"1\" }\n".to_owned())
    );
    assert_eq!(remove("x = { a = 1 }\n", &["x"], "a"), Ok("x = {}\n".to_owned()));
    assert_eq!(
        remove("b.a = 1\nx = 2\nb.c = 3\n", &["b"], "a"),
        Ok("x = 2\nb.c = 3\n".to_owned())
    );
}

/// Contract: a line of a multi-line string is part of its value, also when it starts with `#`. Catches a new key and a
/// removed key that take such a line for a comment above the next key, and so write into the string or cut its end.
#[test]
fn a_line_of_a_string_is_not_a_comment() {
    assert_eq!(
        set("a = '''\n#'''\nc = 1\n", &[], "b", "1"),
        Ok("a = '''\n#'''\nb = 1\nc = 1\n".to_owned())
    );
    assert_eq!(
        remove("a = '''\n#'''\nb = 1\n", &[], "b"),
        Ok("a = '''\n#'''\n".to_owned())
    );
}

/// Contract: a removed table of its own lines takes them. A `[header]` table takes its header line, its section, and
/// the comment lines above its header. An array of tables takes each element, also around another table. A table of
/// dotted keys takes the line of each key. The comment lines above the next header stay. Catches SR1022 for a
/// dependency of each such form in `sr remove` and `sr fix` (2026-12-04), and a removal that takes another table or
/// another key. Oracle: the documents, by hand.
#[test]
fn a_removed_table_takes_its_own_lines() {
    let header = "[deps]\na = \"1\"\n\n# Serde.\n[deps.serde]\nversion = \"1\"\nfeatures = [\"derive\"]\n\n# Next.\n\
                  [features]\nf = []\n";
    assert_eq!(
        remove(header, &["deps"], "serde"),
        Ok("[deps]\na = \"1\"\n\n# Next.\n[features]\nf = []\n".to_owned())
    );
    let array = "[package]\nname = \"p\"\n\n[[deps.x]]\npath = \"../x\"\nwhen = \"cfg(unix)\"\n\n[deps]\ny = \"1\"\n\n\
                 [[deps.x]]\npath = \"../x\"\nwhen = \"cfg(windows)\"\n";
    assert_eq!(
        remove(array, &["deps"], "x"),
        Ok("[package]\nname = \"p\"\n\n[deps]\ny = \"1\"\n".to_owned())
    );
    let dotted = "[deps]\na = \"1\"\n# The spare.\nspare.path = \"../spare\"\nb = \"2\"\nspare.version = \"1\"\n";
    assert_eq!(
        remove(dotted, &["deps"], "spare"),
        Ok("[deps]\na = \"1\"\nb = \"2\"\n".to_owned())
    );
}

/// Contract: an edit that one key cannot make in place is refused, and an absent key cannot go. Catches an edit that
/// writes a `[header]` table as a value, a path through a value that is not a table, the removal of nothing, and a
/// removal that leaves a table below the removed table.
#[test]
fn an_edit_that_one_key_cannot_make_is_refused() {
    let headed = "[deps]\n\n[deps.serde]\nversion = \"1\"\n";
    assert_eq!(
        set(headed, &["deps"], "serde", "\"1\""),
        Err(Refused::Shape("deps.serde".to_owned()))
    );
    assert_eq!(
        set("deps = \"x\"\n", &["deps"], "a", "1"),
        Err(Refused::Shape("deps".to_owned()))
    );
    assert_eq!(
        set("x = { a.b = 1 }\n", &["x", "a"], "c", "1"),
        Err(Refused::Shape("x.a".to_owned()))
    );
    assert_eq!(remove("[deps]\n", &["deps"], "serde"), Err(Refused::Absent));
    assert_eq!(
        remove("[[bin]]\nname = \"a\"\n\n[bin.extra]\nk = 1\n", &[], "bin"),
        Err(Refused::Shape("bin".to_owned()))
    );
    assert_eq!(
        remove("[deps.x]\nv = 1\n\n[deps.x.sub]\nk = 1\n", &["deps"], "x"),
        Err(Refused::Shape("deps.x".to_owned()))
    );
}

/// Contract (`prune`): an empty `[header]` table goes with its header line and each empty line after it, and a last
/// one with each empty line before it, so each other byte stays. A table with an entry, a subtable, or a comment above
/// its header, on its line, or in its section stays, and so does a table of another form. Catches a table that takes a
/// comment or another table with it, a blank line that a removal leaves at the end, and a removal of a table that
/// holds a key. Oracle: the documents, by hand.
#[test]
fn an_empty_table_goes_with_its_empty_lines() {
    let middle = "[package]\nname = \"p\"\n\n[deps]\n\n[features]\nfast = []\n";
    assert_eq!(
        prune(middle, &["deps"]).as_deref(),
        Some("[package]\nname = \"p\"\n\n[features]\nfast = []\n")
    );
    let last = "[package]\nname = \"p\"\n\n[features]\n\n";
    assert_eq!(prune(last, &["features"]).as_deref(), Some("[package]\nname = \"p\"\n"));
    let crlf = "[package]\r\nname = \"p\"\r\n\r\n[deps]\r\n";
    assert_eq!(prune(crlf, &["deps"]).as_deref(), Some("[package]\r\nname = \"p\"\r\n"));
    for (stays, path) in [
        ("[deps]\na = 1\n", &["deps"][..]),
        ("[deps]\n\n[deps.a]\nv = 1\n", &["deps"]),
        ("# The deps.\n[deps]\n", &["deps"]),
        ("[deps] # none yet\n", &["deps"]),
        ("[deps]\n# none yet\n", &["deps"]),
        ("deps = {}\n", &["deps"]),
        ("[a]\n", &["b"]),
    ] {
        assert_eq!(prune(stays, path), None, "{stays}");
    }
}

/// Contract: a path names an element of an array of tables by its index. `set` changes a key of that element, `push`
/// adds a last element after the last entry of the array, or starts the array at the end, and `remove_element` takes
/// the lines of one element and the comments above its header, so each other byte stays. The comments above the next
/// header stay, and a last element takes the empty lines before it. Catches an edit of another element, a new element
/// that takes a table or a comment of the next section, a removal that renumbers no later element, and a blank line
/// that a removal leaves at the end. Oracle: the documents, by hand.
#[test]
fn an_element_of_an_array_of_tables_is_one_edit() {
    let path = ["policy", "allow", "unused"];
    let two = "[package]\nname = \"p\"\n\n[[policy.allow.unused]]\npackage = \"a\"\naliases = [\"x\"]\n\n\
               # The second.\n[[policy.allow.unused]]\npackage = \"b\"\naliases = [\"y\"]\n\n# Next.\n[vendor]\ndir = \"v\"\n";
    assert_eq!(
        set(two, &["policy", "allow", "unused", "1"], "aliases", "[\"y\", \"z\"]"),
        Ok(two.replace("[\"y\"]", "[\"y\", \"z\"]"))
    );
    assert_eq!(
        remove_element(two, &path, 0),
        Ok(two.replace("[[policy.allow.unused]]\npackage = \"a\"\naliases = [\"x\"]\n\n", ""))
    );
    assert_eq!(
        remove_element(two, &path, 1),
        Ok(two.replace(
            "# The second.\n[[policy.allow.unused]]\npackage = \"b\"\naliases = [\"y\"]\n\n",
            ""
        ))
    );
    assert_eq!(
        push(two, &path, &[("package", "\"c\""), ("reason", "\"r\"")]),
        Ok(two.replace(
            "aliases = [\"y\"]\n",
            "aliases = [\"y\"]\n\n[[policy.allow.unused]]\npackage = \"c\"\nreason = \"r\"\n"
        ))
    );
    let last = "[package]\nname = \"p\"\n\n[[policy.allow.unused]]\npackage = \"a\"\n";
    assert_eq!(
        remove_element(last, &path, 0),
        Ok("[package]\nname = \"p\"\n".to_owned())
    );
    assert_eq!(
        push("[package]\nname = \"p\"\n", &path, &[("package", "\"a\"")]),
        Ok(last.to_owned())
    );
    assert_eq!(
        remove_element(last, &path, 1),
        Err(Refused::Shape("policy.allow.unused.1".to_owned()))
    );
    // A last line of white space with no line ending (a fuzz input).
    assert_eq!(remove_element("[[a]]\n\t\t", &["a"], 0), Ok(String::new()));
    assert_eq!(
        push("[[a]]\nk = 1", &["a"], &[("k", "2")]),
        Ok("[[a]]\nk = 1\n\n[[a]]\nk = 2\n".to_owned())
    );
    let nested = "[[bin]]\nname = \"a\"\n\n[bin.extra]\nk = 1\n";
    assert_eq!(
        push(nested, &["bin"], &[("name", "\"b\"")]),
        Err(Refused::Shape("bin".to_owned()))
    );
    assert_eq!(
        remove_element(nested, &["bin"], 0),
        Err(Refused::Shape("bin.0".to_owned()))
    );
}

/// Contract: a path names an inline table of an inline array by its index, as it names an element of an array of
/// tables. `set` changes a key of that element. `push` adds an inline table after the last element: on a line of its
/// own, with the comma style of that element, when the last element has a line of its own, else after a comma.
/// `remove_element` takes the line and the comment lines above an element with a line of its own, else one comma, and
/// a last element takes the key. Catches an edit that rewrites the whole array, which dropped each other entry of a
/// dependency (`sr add` on a platform array), a removal that keeps a comma or takes the comment of the next element,
/// and an empty array, which reads as a list of features. Oracle: the documents, by hand.
#[test]
fn an_element_of_an_inline_array_is_one_edit() {
    let path = ["deps", "x"];
    let line = "[deps]\nx = [{ version = \"1\" }, { version = \"2\", when = \"cfg(unix)\" }]\n";
    assert_eq!(
        set(line, &["deps", "x", "1"], "version", "\"3\""),
        Ok(line.replace("\"2\"", "\"3\""))
    );
    assert_eq!(
        set(line, &["deps", "x", "0"], "optional", "true"),
        Ok(line.replace("{ version = \"1\" }", "{ version = \"1\", optional = true }"))
    );
    assert_eq!(
        push(line, &path, &[("version", "\"4\""), ("when", "\"cfg(windows)\"")]),
        Ok(line.replace(
            "\"cfg(unix)\" }]",
            "\"cfg(unix)\" }, { version = \"4\", when = \"cfg(windows)\" }]"
        ))
    );
    assert_eq!(
        remove_element(line, &path, 0),
        Ok("[deps]\nx = [{ version = \"2\", when = \"cfg(unix)\" }]\n".to_owned())
    );
    assert_eq!(
        remove_element(line, &path, 1),
        Ok("[deps]\nx = [{ version = \"1\" }]\n".to_owned())
    );
    assert_eq!(
        remove_element("[deps]\nx = [{ version = \"1\" }]\ny = \"1\"\n", &path, 0),
        Ok("[deps]\ny = \"1\"\n".to_owned())
    );
    let lines = "[deps]\nx = [\n  # Each platform.\n  { version = \"1\" },\n  # Unix only.\n  \
                 { version = \"2\", when = \"cfg(unix)\" }, # pinned\n]\n";
    assert_eq!(
        push(lines, &path, &[("version", "\"4\"")]),
        Ok(lines.replace("# pinned\n", "# pinned\n  { version = \"4\" },\n"))
    );
    assert_eq!(
        remove_element(lines, &path, 0),
        Ok(lines.replace("  # Each platform.\n  { version = \"1\" },\n", ""))
    );
    assert_eq!(
        remove_element(lines, &path, 1),
        Ok(lines.replace(
            "  # Unix only.\n  { version = \"2\", when = \"cfg(unix)\" }, # pinned\n",
            ""
        ))
    );
    let bare = "x = [\n  { a = 1 },\n  { a = 2 }\n]\n";
    assert_eq!(
        push(bare, &["x"], &[("a", "3")]),
        Ok("x = [\n  { a = 1 },\n  { a = 2 },\n  { a = 3 }\n]\n".to_owned())
    );
    assert_eq!(
        set("x = [\"a\"]\n", &["x", "0"], "k", "1"),
        Err(Refused::Shape("x".to_owned()))
    );
}

/// The comments of `text`: for each item with comments, its path with `.`, the length of the path of its table, and
/// its comments, as `path table: one | two`. Then the comments at the end of the file, as `end: one | two`.
fn read(text: &str) -> Vec<String> {
    let document = super::parse(text.as_bytes()).unwrap();
    let read = comments(text, &document);
    let mut lines: Vec<String> = (read.items.into_iter())
        .filter(|item| !item.comments.is_empty())
        .map(|item| format!("{} {}: {}", item.path.join("."), item.table, item.comments.join(" | ")))
        .collect();
    if !read.end.is_empty() {
        lines.push(format!("end: {}", read.end.join(" | ")));
    }
    lines
}

/// Contract: a comment line belongs to the first key or header below it. A
/// trailing comment belongs to the key or the header of its line. A comment inside a value of more than one line
/// belongs to the key of the value. A comment line with no key or header below it belongs to the end of the file. A `#`
/// in a string of each form or in a quoted key starts no comment. A key of a dotted key holds the path of its table and
/// of its line. Each element of an array of tables holds its index. CRLF endings and a last line with no ending keep
/// each comment. Catches a comment of another item, a lost comment, and a string or a key read as a comment. Also
/// catches a dotted key with the path of its table. Oracle: each text, read by hand.
#[test]
fn each_comment_belongs_to_its_item() {
    let cases: [(&str, &[&str]); 8] = [
        (
            "a = \"x # y\" # one\nb = 'p#q'\nc = \"\"\"\n# not a comment\n\"\"\" # two\nd = '''\n#no\n'''\n# three\n",
            &["a 0: # one", "c 0: # two", "end: # three"],
        ),
        (
            "[a.\"x#y\".b]\nk = 1\n[a.\"x#y\".c] # three\nm = { \"a#b\" = 1 } # four\n",
            &["a.x#y.c 2: # three", "a.x#y.c.m 3: # four"],
        ),
        (
            "[package]\n# why\nversion.workspace = true\n",
            &["package.version.workspace 1: # why"],
        ),
        (
            "# first\n[[bin]]\nname = \"a\" # n\n[[bin]]\n",
            &["bin.0 0: # first", "bin.0.name 2: # n"],
        ),
        (
            "f = [\n  # one\n  \"x\", # two\n] # three\ng = {\n  # four\n  h = 1,\n}\n",
            &["f 0: # one | # two | # three", "g 0: # four"],
        ),
        ("# a\r\nk = 1 # b\r\n# c", &["k 0: # a | # b", "end: # c"]),
        ("[t]\n# x\nk = 1\n", &["t.k 1: # x"]),
        ("# a\n# b\n", &["end: # a | # b"]),
    ];
    for (text, wanted) in cases {
        assert_eq!(read(text), wanted, "{text}");
    }
}
