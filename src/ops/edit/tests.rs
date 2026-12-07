use std::{fs, path::Path};

use super::recover;
use crate::{
    digest::B3,
    format::edits::{Journal, Wrote, journal},
};

/// Writes `files` (each name with its bytes, `None` for no file) below `root`.
fn write(root: &Path, files: &[(&str, Option<&str>)]) {
    for (name, bytes) in files {
        match bytes {
            Some(bytes) => fs::write(root.join(name), bytes).unwrap(),
            None => fs::remove_file(root.join(name)).unwrap_or_default(),
        }
    }
}

/// The bytes of each of `names` below `root`, `None` for no file.
fn read(root: &Path, names: &[&str]) -> Vec<Option<String>> {
    (names.iter())
        .map(|name| fs::read_to_string(root.join(name)).ok())
        .collect()
}

/// The journal of a dead command with the process ID 4242 in `state`: each file with what its set left there and the
/// bytes that it gives back. The command ended, so the lock of the journal is free.
fn dead(state: &Path, files: &[(&str, Wrote, Option<&str>)]) {
    let files = (files.iter())
        .map(|(name, wrote, old)| ((*name).to_owned(), *wrote, old.map(|old| old.as_bytes().to_vec())))
        .collect();
    let record = journal(&Journal { process: 4242, files });
    drop(crate::store::journal(state, &record).unwrap());
}

/// The count of the journals of `state`.
fn journals(state: &Path) -> usize {
    fs::read_dir(state.join(crate::store::EDITS)).map_or(0, Iterator::count)
}

/// Contract: the next command rolls the edit set of a dead command back whole: an edit, a new file, a removal, the lock
/// that the check wrote, and a file that a kill left with no entry between the two renames of its replacement. Then
/// each temporary file of the dead command and the journal go (SR1029). When another writer changed a file of the set,
/// the whole set stays (SR1032): a file with no entry takes the new bytes of the set from its staged copy, and each
/// temporary file that holds the only copy of old bytes stays, with a note. With no staged copy, that file takes its
/// old bytes, with a note. A journal that does not read (SR1033), a held journal, and a settled one change nothing.
/// Catches the loss of the last copy of a file at a kill between two renames, a partial rollback, a kept set that
/// mixes old and new bytes, a rollback over a change of another writer, a false report of a rollback, and a recovery
/// of a live command. Oracle: the fixture, by hand.
#[test]
fn a_recovery_rolls_a_dead_set_back_whole_and_keeps_each_last_copy() {
    let scratch = crate::scratch::Scratch::new("recover").unwrap();
    let (root, state) = (scratch.join("r"), scratch.join("state"));
    let set = |digest: &str| Wrote::Bytes(B3::of(digest.as_bytes()));
    let names = ["a.txt", "b.txt", "c.txt", "d.txt", "subrosa.lock", "e.txt"];
    // A kill between the two renames of `b.txt`: the old bytes aside, the new bytes staged, and no file.
    let start = || {
        fs::remove_dir_all(&root).unwrap_or_default();
        fs::create_dir_all(&root).unwrap();
        write(
            &root,
            &[
                ("a.txt", Some("a-new")),
                ("b.txt.4242.0", Some("b-old")),
                ("b.txt.4242.1", Some("b-new")),
                ("c.txt", Some("c-new")),
                ("subrosa.lock", Some("lock-new")),
                ("e.txt", Some("e-old")),
            ],
        );
    };
    let files = [
        ("a.txt", set("a-new"), Some("a-old")),
        ("b.txt", set("b-new"), Some("b-old")),
        ("c.txt", set("c-new"), None),
        ("d.txt", Wrote::Nothing, Some("d-old")),
        ("subrosa.lock", Wrote::Later, Some("lock-old")),
        ("e.txt", set("e-new"), Some("e-old")),
    ];
    start();
    dead(&state, &files);
    let found = recover(&root, &state).unwrap();
    let cause = "its command ended before its answer, or the host failed before the end of the set reached the disk";
    assert_eq!(
        (found.code, &found.notes[..]),
        ("SR1029", &[cause.to_owned()][..]),
        "{found:?}"
    );
    let old = [
        Some("a-old"),
        Some("b-old"),
        None,
        Some("d-old"),
        Some("lock-old"),
        Some("e-old"),
    ];
    assert_eq!(read(&root, &names), old.map(|old| old.map(str::to_owned)));
    assert_eq!((fs::read_dir(&root).unwrap().count(), journals(&state)), (5, 0));
    // Another writer changed `e.txt`, so the set stays whole: `b.txt` takes the new bytes of the set from its staged
    // copy. The displaced old bytes of `a.txt` and of `b.txt` have no other copy.
    let kept = |root: &Path, notes: &[String], b: &str| {
        let found = recover(root, &state).unwrap();
        assert_eq!(
            (found.code, found.message.as_str(), &found.notes[..]),
            (
                "SR1032",
                "the workspace keeps an edit set that did not settle: `e.txt` changed after \
                 subrosa wrote it",
                notes
            )
        );
        let kept = [
            Some("a-new"),
            Some(b),
            Some("c-new"),
            None,
            Some("lock-new"),
            Some("e-other"),
        ];
        assert_eq!(read(root, &names), kept.map(|kept| kept.map(str::to_owned)));
        assert_eq!(journals(&state), 0);
    };
    let earlier = |name: &str, of: &str| format!("`{}` keeps an earlier copy of `{of}`", root.join(name).display());
    start();
    write(&root, &[("e.txt", Some("e-other")), ("a.txt.4242.2", Some("a-old"))]);
    dead(&state, &files);
    kept(
        &root,
        &[earlier("a.txt.4242.2", "a.txt"), earlier("b.txt.4242.0", "b.txt")],
        "b-new",
    );
    assert_eq!(
        read(&root, &["a.txt.4242.2", "b.txt.4242.0", "b.txt.4242.1"]),
        [Some("a-old".to_owned()), Some("b-old".to_owned()), None]
    );
    // With no staged copy, `b.txt` takes its old bytes, and a note says that the set is not whole.
    start();
    write(&root, &[("e.txt", Some("e-other")), ("b.txt.4242.1", None)]);
    dead(&state, &files);
    let torn = "`b.txt` takes its old bytes, because its new bytes are gone, so the set is not whole".to_owned();
    kept(&root, &[torn], "b-old");
    assert_eq!(read(&root, &["b.txt.4242.0"]), [None]);
    // A journal that does not read, a journal that a command holds, and a settled journal change nothing.
    start();
    let held = crate::store::journal(&state, b"sr-store\x0c\x02").unwrap();
    assert!(recover(&root, &state).is_none());
    drop(held);
    let found = recover(&root, &state).unwrap();
    assert_eq!(found.code, "SR1033", "{found:?}");
    let (path, file) = crate::store::journal(&state, &[]).unwrap();
    drop(file);
    assert!(recover(&root, &state).is_some_and(|found| found.code == "SR1033"));
    assert!(!path.exists());
    assert_eq!(
        read(&root, &names),
        [
            Some("a-new"),
            None,
            Some("c-new"),
            None,
            Some("lock-new"),
            Some("e-old")
        ]
        .map(|bytes| bytes.map(str::to_owned))
    );
    assert_eq!(journals(&state), 1);
}

/// A method selection supplies one Rust path and one supported argument count.
/// This catches source text that could escape the generated call and counts outside the crate's published API.
#[test]
fn async_method_accepts_only_a_qualified_method_and_its_argument_count() {
    use super::async_method;
    for (text, path, arity) in [
        ("db::Store::get/1", "db::Store::get", 1),
        ("r#type::deep::Store::r#async/0", "r#type::deep::Store::r#async", 0),
        ("db::Store::twelve/12", "db::Store::twelve", 12),
    ] {
        assert_eq!(async_method(text), Some((path, arity)));
    }
    for text in [
        "",
        "db::get/1",
        "db::Store::get",
        "db::Store::get/13",
        "db::Store::get/01",
        "db::::get/1",
        "db::Store::self/0",
        "db::r#crate::get/1",
        "db::Store::get();other/0",
        "db::Store::get\n/1",
    ] {
        assert_eq!(async_method(text), None, "{text}");
    }
}
