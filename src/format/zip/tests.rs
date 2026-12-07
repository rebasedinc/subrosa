use std::{fs, path::PathBuf};

use super::{Error, file, write};
use crate::digest::Sha256;

fn fixture(name: &str) -> Vec<u8> {
    fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/zip")
            .join(name),
    )
    .unwrap()
}

/// Conformance (APPNOTE 6.3.10): the archives of Python `zipfile`, Info-ZIP `zip`, and libarchive `bsdtar` give each
/// deflated file. Info-ZIP and bsdtar add extra fields, and bsdtar adds a data descriptor after each file. Catches a
/// misread field, an extra field or another header not skipped, and a file read from the wrong offset or with the
/// wrong length. Oracle: the length and the SHA-256 of each input, from Python (`cases.txt`).
#[test]
fn the_archives_of_other_writers_give_each_file() {
    let cases = String::from_utf8(fixture("cases.txt")).unwrap();
    for line in cases.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let [archive, path, length, digest] = fields[..] else {
            panic!("{line}");
        };
        let bytes = file(&fixture(archive), path, 1 << 20).unwrap_or_else(|error| panic!("{line}: {error:?}"));
        assert_eq!(bytes.len().to_string(), length, "{line}");
        assert_eq!(Sha256::of(&bytes).to_string(), format!("sha256:{digest}"), "{line}");
    }
}

/// Contract: an archive outside the part of the format that the reader takes fails with the rule that it breaks, and
/// gives no bytes. A corrupt file fails its CRC-32, and a file larger than its bound fails before it inflates. Catches
/// a reader that takes a stored or an encrypted file, the first of two files with one path, a comment, a cut archive,
/// or a file with a wrong CRC-32. Oracle: the rules of APPNOTE and of this reader. The end record of `python.zip` puts
/// its central directory at 26,082, so the header of `dir/text.txt` follows that of `dir/` at 26,082 + 46 + 4.
#[test]
fn an_archive_outside_the_format_fails_with_its_rule() {
    let python = fixture("python.zip");
    let cut = &python[..python.len() - 1];
    let central = 26_082 + 46 + 4;
    let mut encrypted = python.clone();
    encrypted[central + 8] |= 1;
    let mut corrupt = python.clone();
    corrupt[central + 16] ^= 1;
    let cases: [(&[u8], &str, u64, &str); 8] = [
        (
            &fixture("stored.zip"),
            "dir/text.txt",
            1 << 20,
            "the file is not deflated",
        ),
        (
            &fixture("twice.zip"),
            "dir/text.txt",
            1 << 20,
            "the archive holds the file twice",
        ),
        (
            &fixture("comment.zip"),
            "dir/text.txt",
            1 << 20,
            "the archive does not end with an end record that has no comment",
        ),
        (
            cut,
            "dir/text.txt",
            1 << 20,
            "the archive does not end with an end record that has no comment",
        ),
        (&python, "dir/other", 1 << 20, "the archive holds no such file"),
        (&encrypted, "dir/text.txt", 1 << 20, "the file is encrypted"),
        (
            &corrupt,
            "dir/text.txt",
            1 << 20,
            "the CRC-32 of the member does not match its bytes",
        ),
        (
            &python,
            "dir/text.txt",
            39_004,
            "the file holds more bytes than its bound",
        ),
    ];
    for (archive, path, bound, rule) in cases {
        assert_eq!(file(archive, path, bound), Err(Error { rule }), "{rule}");
    }
}

/// Contract: the archive of `write` gives back each file under its root, as the update of a Windows release reads it.
/// Catches a size, an offset, or a CRC-32 that the writer puts in the wrong field, and a stream cut from the gzip
/// member at the wrong place. Oracle: the bytes of each file.
#[test]
fn the_archive_of_write_gives_back_each_file() {
    let large: Vec<u8> = (0..100_000u32).map(|at| (at * 7 % 251) as u8).collect();
    let files: [(&str, &[u8]); 3] = [("LICENSE", b"license text\n"), ("empty", b""), ("sr.exe", &large)];
    let archive = write("subrosa-x86_64-pc-windows-msvc", &files).unwrap();
    for (path, bytes) in files {
        let path = format!("subrosa-x86_64-pc-windows-msvc/{path}");
        assert!(file(&archive, &path, 1 << 20).unwrap() == bytes, "{path}");
    }
}
