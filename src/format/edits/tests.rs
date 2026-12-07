use super::{Edit, JOURNAL, Journal, Wrote, journal, journaled, read};
use crate::{
    digest::{B3, Sha256},
    format::record,
};

/// Contract: each line of an edit set is one object with exactly `path`, `base`, and
/// `content`. A `null` base is a new file, a `null` content a deletion, and `""` an empty file. A blank line holds no
/// edit. Each other line fails with its number from 1. A line of bytes that are not UTF-8, also through a lone surrogate
/// escape, names the limit to text. Catches a missing or extra member, a member twice, a base in another spelling or of
/// BLAKE3, a deletion of a new file, an empty path, an empty set, bytes that are not text, and a line number that counts
/// blank lines wrong. Oracle: the lines, written by hand, and the SHA-256 of `a`, as `sha256sum` gives it.
#[test]
fn an_edit_set_reads_each_line_as_one_edit() {
    let base: Sha256 = "sha256:ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb"
        .parse()
        .unwrap();
    assert_eq!(Sha256::of(b"a"), base);
    let set = format!(
        "{{\"path\":\"src/a.rs\",\"base\":\"{base}\",\"content\":\"b\\n\"}}\n\n\
         {{\"content\":\"\",\"base\":null,\"path\":\"/abs/new.rs\"}}\r\n  \n\
         {{\"path\":\"old.rs\",\"base\":\"{base}\",\"content\":null}}"
    );
    let edit = |path: &str, base: Option<Sha256>, content: Option<&str>| Edit {
        path: path.to_owned(),
        base,
        content: content.map(str::to_owned),
    };
    assert_eq!(
        read(set.as_bytes()),
        Ok(vec![
            edit("src/a.rs", Some(base), Some("b\n")),
            edit("/abs/new.rs", None, Some("")),
            edit("old.rs", Some(base), None),
        ])
    );
    let hex = base.hex().digits(64).to_owned();
    for (line, cause) in [
        ("[]", "it is no object"),
        ("{\"path\":\"a\",\"base\":null}", "it has no member `content`"),
        ("{\"path\":\"a\",\"content\":\"\"}", "it has no member `base`"),
        ("{\"base\":null,\"content\":\"\"}", "it has no member `path`"),
        (
            "{\"path\":\"a\",\"path\":\"b\",\"base\":null,\"content\":\"\"}",
            "it has the member `path` twice",
        ),
        (
            "{\"path\":\"a\",\"base\":null,\"content\":\"\",\"mode\":1}",
            "it has the member `mode`, which no edit has",
        ),
        (
            "{\"path\":1,\"base\":null,\"content\":\"\"}",
            "its `path` is no string or `null`",
        ),
        (
            "{\"path\":\"\",\"base\":null,\"content\":\"\"}",
            "its `path` is no file",
        ),
        (
            "{\"path\":null,\"base\":null,\"content\":\"\"}",
            "its `path` is no file",
        ),
        (
            &format!("{{\"path\":\"a\",\"base\":\"{hex}\",\"content\":\"\"}}"),
            "its `base` is no `sha256:` and 64 lowercase hex digits",
        ),
        (
            &format!("{{\"path\":\"a\",\"base\":\"b3:{hex}\",\"content\":\"\"}}"),
            "its `base` is no `sha256:` and 64 lowercase hex digits",
        ),
        (
            "{\"path\":\"a\",\"base\":null,\"content\":\"\\ud800\"}",
            "it is not UTF-8: an edit set holds text only, so a file of other bytes takes no edit",
        ),
        (
            "{\"path\":\"a\",\"base\":null,\"content\":null}",
            "it removes a new file: a deletion needs the base of its file",
        ),
    ] {
        assert_eq!(
            read(format!("\n\n{line}\n").as_bytes()),
            Err((3, cause.to_owned())),
            "{line}"
        );
    }
    assert_eq!(read(b" \n\n"), Err((1, "the edit set holds no edit".to_owned())));
    let text = "it is not UTF-8: an edit set holds text only, so a file of other bytes takes no edit".to_owned();
    assert_eq!(
        read(b"{\"path\":\"a\",\"base\":null,\"content\":\"\xff\"}"),
        Err((1, text))
    );
    let (line, cause) = read(b"{\"path\":").unwrap_err();
    assert_eq!((line, cause.starts_with("it is no JSON: ")), (1, true), "{cause}");
}

/// An edit journal starts with `sr-store`, kind 12, and version 1. Its body holds the process ID and each file in order.
/// Each file gives its path, the result of the edit, and any bytes to restore.
/// The literal body encodes 300 as `ac 02` and each option or kind in one byte. The BLAKE3 digest covers the whole body.
/// The reader must reject another record kind, a different version, a damaged record, or extra body bytes.
#[test]
fn a_journal_reads_back_each_file() {
    let (new, created) = (B3::of(b"new"), B3::of(b"made"));
    let journaled_set = Journal {
        process: 300,
        files: vec![
            ("src/a.rs".to_owned(), Wrote::Bytes(new), Some(b"old".to_vec())),
            ("made.rs".to_owned(), Wrote::Bytes(created), None),
            ("gone.rs".to_owned(), Wrote::Nothing, Some(b"x".to_vec())),
            ("subrosa.lock".to_owned(), Wrote::Later, Some(b"lock".to_vec())),
        ],
    };
    let mut body = b"\xac\x02\x04\x08src/a.rs\x01".to_vec();
    body.extend_from_slice(new.as_bytes());
    body.extend_from_slice(b"\x01\x03old\x07made.rs\x01");
    body.extend_from_slice(created.as_bytes());
    body.extend_from_slice(b"\x00\x07gone.rs\x00\x01\x01x\x0csubrosa.lock\x02\x01\x04lock");
    let mut wanted = b"sr-store\x0c\x01".to_vec();
    wanted.extend_from_slice(&body);
    wanted.extend_from_slice(B3::of(&body).as_bytes());
    let bytes = journal(&journaled_set);
    assert_eq!(bytes, wanted);
    assert_eq!(journaled(&bytes), Some(journaled_set));
    let mut changed = bytes.clone();
    changed[12] ^= 1;
    let mut receipt = bytes.clone();
    receipt[8] = 6;
    for other in [
        receipt,
        record::seal([record::start((JOURNAL.0, 2)), body.clone()].concat()),
        bytes[..bytes.len() - 1].to_vec(),
        changed,
        record::seal([&record::start(JOURNAL), &body[..], b"\x00"].concat()),
    ] {
        assert_eq!(journaled(&other), None);
    }
}

/// A version selects stdin only for a single document. Ambiguous requests must never select saved bytes.
/// The one valid request names the fixture document and version. A request with several documents or a non-
/// integer version fails.
#[test]
fn an_editor_request_has_one_document_and_one_integer_version() {
    use super::document;
    let read = |bytes: &[u8], check| document(bytes, check).map(|(path, version)| (path.into_owned(), version));
    assert_eq!(
        read(br#"{"path":"a","version":-2147483648}"#, true),
        Some(("a".into(), Some(i32::MIN)))
    );
    assert_eq!(read(br#"{"buildfile":"a"}"#, false), Some(("a".into(), None)));
    for (input, check) in [
        (r#"{"version":1,"path":"a"}"#, false),
        (r#"{"version":1,"buildfile":"a"}"#, true),
        (r#"{"path":"a","version":2147483648}"#, true),
        (r#"{"path":"a","version":1.0}"#, true),
        (r#"{"path":"a","version":1,"version":2}"#, true),
        (r#"{"path":"a","buildfile":"b"}"#, true),
        (r#"{"path":"","version":0}"#, true),
        (r#"{"path":"a","version":1} {}"#, true),
    ] {
        assert_eq!(read(input.as_bytes(), check), None, "{input}");
    }
}
