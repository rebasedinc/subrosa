//! Search indexes from stock rustdoc 1.100. The two crates declare `DFA` in opposite module orders.

use std::{collections::BTreeMap, io};

use super::canonicalize;

/// Contract: the order of the search rows has one version for each code of this module, so a group of shared
/// documentation that the store holds never has an order that this build does not give. Catches a change of the order
/// that keeps the version. Oracle: the digest of the code of the module ([`crate::code::digest`]), which a person pins
/// with the version.
#[test]
fn the_order_version_pins_its_sources() {
    const PINNED: (u32, &str) = (1, "5312908694963c1dc6a7c315f6884be4547ed7aff3ed8905cbbbe757c957020a");
    let sources = [
        include_str!("mod.rs"),
        include_str!("bitmap.rs"),
        include_str!("column.rs"),
        include_str!("rows.rs"),
    ];
    let digest = crate::code::digest(&sources).hex();
    assert_eq!(
        (super::VERSION, digest.digits(64)),
        PINNED,
        "the code of the order of the search rows changed: raise `VERSION` and pin this digest"
    );
}

const FIXTURE: &str = include_str!("../../../fuzz/corpus/rustc/rustdoc-1.100");

/// Two orders of the same crates must publish the same search rows and references.
/// Stock rustdoc supplied both indexes. Its serial directory is the oracle for all search fragments.
#[test]
fn parallel_module_registration_preserves_the_serial_search_index() {
    let files: BTreeMap<_, _> = FIXTURE.lines().map(|line| line.split_once('\t').unwrap()).collect();
    let run = |root: &str| {
        let mut saved = BTreeMap::new();
        let path = |col: &str, [a, b, c, d, e]: [u8; 5]| format!("{col}/{a:02x}{b:02x}{c:02x}{d:02x}{e:02x}.js");
        let index = canonicalize(
            files[root].as_bytes(),
            |col, hash| Ok(files[&*path(col, hash)].as_bytes().to_owned()),
            |col, hash, bytes| {
                saved.insert(path(col, hash), bytes.to_vec());
                Ok(())
            },
        )
        .unwrap();
        (index.root, saved)
    };
    let serial = run("root-0.js");
    assert_eq!(run("root-1.js"), serial);
    assert_eq!(serial.0, files["root-0.js"].as_bytes());
    for (name, content) in serial.1 {
        assert_eq!(files[&*name].as_bytes(), content, "{name}");
    }
}

/// A damaged fragment must report invalid data before the caller publishes a replacement root.
/// The fixture cuts a stock rustdoc fragment. Reading a partial result would expose an incomplete search index.
#[test]
fn a_truncated_partition_cannot_publish_an_index() {
    let root = FIXTURE
        .lines()
        .find_map(|line| line.strip_prefix("root-0.js\t"))
        .unwrap();
    let result = canonicalize(
        root.as_bytes(),
        |_, _| Ok(b"rd_(\"Aw\")".to_vec()),
        |_, _, _| panic!("no publication"),
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
}
