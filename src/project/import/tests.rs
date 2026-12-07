use std::{fs, path::PathBuf};

use super::compare;
use crate::{diagnostic::Diagnostic, engine::Engine, project::Dependency, sys::rt::Runtime};

/// Contract (SR3004 and SR3005): verification names crate roots that only native builds (SR3004). It
/// names other package lowering differences as SR3005, and nothing else. It compares each publication setting. It compares the name and settings of each target. Catches
/// missed differences that hide import bugs and reports of equal parts as differences. Catches native-added roots
/// reported incorrectly or omitted. Catches a rename that the comparison overlooks. Oracle: two hand-read manifests
/// differ in version, publish settings, the `log` requirement, and one feature. Only the first package has a test
/// file. A bench file's crate is `gone-bench` in the first package.
#[test]
fn the_verification_names_each_part_that_differs() {
    let root = crate::scratch::Scratch::new("compare").unwrap();
    let manifest = |version: &str, features: &str| {
        format!(
            "[package]\nname = \"p\"\nversion = \"{version}\"\n\n[dependencies]\nlog = \"0.4\"\n\n[features]\n{features}"
        )
    };
    for (dir, text) in [
        ("a", manifest("1.0.0", "x = []\n")),
        (
            "b",
            manifest("1.0.1", "x = []\ny = [\"x\"]\n")
                .replace("\n\n[dep", "\npublish = [\"internal\"]\n\n[dep")
                .replace("0.4", "0.3"),
        ),
    ] {
        fs::create_dir_all(root.join(dir).join("src")).unwrap();
        fs::write(root.join(dir).join("Cargo.toml"), text).unwrap();
        fs::write(root.join(dir).join("src/lib.rs"), "").unwrap();
    }
    fs::create_dir_all(root.join("a/tests")).unwrap();
    fs::write(root.join("a/tests/extra.rs"), "").unwrap();
    for dir in ["a", "b"] {
        fs::create_dir_all(root.join(dir).join("benches")).unwrap();
        fs::write(root.join(dir).join("benches/gone.rs"), "").unwrap();
    }
    let renamed = "\n[[bench]]\nname = \"gone-bench\"\npath = \"benches/gone.rs\"\n";
    let manifest_a = fs::read_to_string(root.join("a/Cargo.toml")).unwrap();
    fs::write(root.join("a/Cargo.toml"), manifest_a + renamed).unwrap();
    let parts = Runtime::new().unwrap().run(async |runtime| {
        let mut engine = Engine::new(runtime, Default::default());
        let a = engine
            .get::<Dependency>(runtime, &(root.as_path().into(), PathBuf::from("a")))
            .await
            .unwrap();
        let b = engine
            .get::<Dependency>(runtime, &(root.as_path().into(), PathBuf::from("b")))
            .await
            .unwrap();
        let names = engine.names().read();
        // A SR3004 line names its root in the message, and a SR3005 line names its part in the note.
        let part = |line: &Diagnostic| match line.notes.first() {
            Some(note) if line.code == "SR3005" => format!("SR3005 {}", note.split(':').next().unwrap_or_default()),
            _ => format!("{} {}", line.code, line.message),
        };
        let lines = |b| -> Vec<String> {
            compare("a", (&a, &names), (b, &names), (&[], &[]), &[])
                .iter()
                .map(|line| part(&line.diagnostic))
                .collect()
        };
        (lines(&b), lines(&a))
    });
    fs::remove_dir_all(&root).unwrap_or_default();
    assert_eq!(
        parts,
        (
            vec![
                "SR3004 a/Cargo.toml: `tests/extra.rs` is not imported as written".to_owned(),
                "SR3005 package".to_owned(),
                "SR3005 publish".to_owned(),
                "SR3005 crates".to_owned(),
                "SR3005 dependencies".to_owned(),
                "SR3005 features".to_owned()
            ],
            Vec::new()
        )
    );
}

/// Contract: a short `rev` is a run of hex digits, read in lower case, that is no full revision.
/// Only a short `rev` expands to the full revision of `Cargo.lock` or of a resolve. A full revision and a name under
/// `refs/` are native as written. Catches a full revision or a name under `refs/` taken as short, which the import
/// then reports or resolves again, and a short revision lost. Oracle: the git source rules, by hand: a full revision
/// has 40 or 64 hex digits.
#[test]
fn a_short_revision_is_hex_digits_that_are_no_full_revision() {
    for (rev, short) in [
        ("58CF8f9", Some("58cf8f9")),
        ("58cf8f9c35b355199727627d07ae34a4e2846d67", None),
        ("refs/pull/7/head", None),
        ("", None),
    ] {
        assert_eq!(super::workspace::short(rev).as_deref(), short, "{rev}");
    }
}

/// Contract: the Cargo table holds one row for each item of the surface of the pinned Cargo,
/// and the code of each row is the code of the line of its item in the fixture: `same` for a flag that subrosa takes with
/// its spelling, SR0002 for each other flag, and `-` for an item with no line. Catches a row removed, a row with another code, and a row twice.
/// Oracle: the fixture of the pinned Cargo, by hand from the sources of Cargo 3960fa69b.
#[test]
fn the_cargo_table_names_each_item_of_the_pinned_cargo() {
    use super::table::{CARGO, Disposition, Item};
    let fixture = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/cargo/table.txt")).unwrap();
    // A flag names its command and itself, and each other item is one word.
    let mut expected: Vec<String> = (fixture.lines())
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let words: Vec<&str> = line.split(' ').collect();
            words[..if words[0] == "flag" { 4 } else { 3 }].join(" ")
        })
        .collect();
    let mut rows: Vec<String> = (CARGO.iter())
        .map(|row| {
            let code = match (row.item, row.disposition) {
                (Item::Flag(..), Disposition::Lowered) => "same",
                (Item::Flag(..), _) => "SR0002",
                (_, disposition) => disposition.code().unwrap_or("-"),
            };
            match row.item {
                Item::Command(item) => format!("command {item} {code}"),
                Item::Flag(command, flag) => format!("flag {command} {flag} {code}"),
                Item::Config(item) => format!("config {item} {code}"),
                Item::Variable(item) => format!("variable {item} {code}"),
                Item::Manifest(item) => format!("manifest {item} {code}"),
                Item::Toolchain(item) => format!("toolchain {item} {code}"),
            }
        })
        .collect();
    // An item with more than one form has a line for each one.
    expected.sort();
    expected.dedup();
    rows.sort();
    assert_eq!(rows, expected);
}
