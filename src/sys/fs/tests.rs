#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::{fs, io::ErrorKind, path::Path};

use super::{Edit, Holder, apply, flush, seal, share};
#[cfg(unix)]
use super::{EntryKind, listing, metadata, note_probe, noted, probed};
use crate::digest::B3;
#[cfg(unix)]
use crate::sys::rt::Runtime;

/// Contract (input `DirEntries`): sealed listings match directory entries and kinds. A link is `Other`, because a
/// change of its target leaves the stamp of the directory. Catches a listing from walked entries that loses an entry,
/// or that gives a link the kind of its target. Oracle: the fixture, by hand: a file, a directory, a link to the file,
/// and a link to nothing.
#[cfg(unix)]
#[test]
fn a_listing_of_walked_entries_is_the_listing_of_its_directory() {
    let dir = crate::scratch::Scratch::new("listing").unwrap();
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a"), "").unwrap();
    fs::create_dir(dir.join("b")).unwrap();
    symlink("a", dir.join("c")).unwrap();
    symlink("missing", dir.join("d")).unwrap();
    let walked: Vec<_> = (fs::read_dir(&dir).unwrap().flatten())
        .map(|entry| (entry.file_name(), entry.file_type().unwrap()))
        .collect();
    let listed = Runtime::new().unwrap().run(async |context| {
        let (_, unsorted) = listing(&dir, &walked, context.buffers()).unwrap();
        let entries = unsorted.unwrap().sort().unwrap();
        (&entries)
            .into_iter()
            .map(|entry| (entry.name.to_string_lossy().into_owned(), entry.kind))
            .collect::<Vec<_>>()
    });
    let expected = [
        ("a", EntryKind::File),
        ("b", EntryKind::Dir),
        ("c", EntryKind::Other),
        ("d", EntryKind::Other),
    ];
    assert_eq!(listed, expected.map(|(name, kind)| (name.to_owned(), kind)));
}

/// Contract: notes require file changes at least the racy interval (2 s)
/// before measurement. Uses read time for digests and start time for probes. An edit inside that interval can keep
/// the stat tuple of the file. Catches racy-file notes, checks of only one surrounding stat, and reversed racy
/// intervals. Each defect can reuse an old digest after a tuple-preserving edit. Oracle: the BLAKE3 digest of the
/// bytes in the file at each call.
#[cfg(unix)]
#[test]
fn a_racy_change_gets_no_note() {
    let dir = crate::scratch::Scratch::new("notes").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let (file, notes) = (dir.join("file"), dir.join("notes"));
    fs::write(&file, "one").unwrap();
    // A time ahead of the clock is racy on any clock.
    let ahead = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(ahead)
        .unwrap();
    let tuple = metadata(&file).unwrap().tuple;
    assert_eq!(noted(&file, &notes, tuple).unwrap(), B3::of(b"one"));
    fs::write(&file, "two").unwrap();
    assert_eq!(noted(&file, &notes, tuple).unwrap(), B3::of(b"two"));
    // A probe that started at the last change of its program is racy too.
    let (tuple, args) = (metadata(&file).unwrap().tuple, ["-vV".into()]);
    note_probe(&notes, (&file, &args), tuple, tuple.4, "out");
    assert_eq!(probed(&notes, &file, &args, tuple), None);
}

/// Contract (workspace edit owner): edits apply as a whole or not at all. subrosa never loses unread
/// bytes. A new file refuses each entry at its path, also a symlink to nothing, and the error says that another
/// process changed it. A failed set removes each file that it published, and no temporary file stays. A staged file
/// takes the next temporary name after the name of a writer that died. An edit in a missing directory fails at its
/// stage. An edit with a base replaces a file only while the file holds the bytes of the base. Catches first-file retention
/// after later failure, publication through or over symlinks, abandoned temporary files, and edits replacing another
/// process's bytes. Catches a raw error of the host in place of the changed-file error. Catches a stage that fails on
/// the name of a dead writer, or that retries a missing directory. Oracle: the names and bytes
/// in the directory, by hand. A temporary name is `<name>.<process ID>.<count>`. The count of a new process starts at
/// 0, and nextest runs each test in a process of its own.
#[cfg(unix)]
#[test]
fn a_set_of_edits_applies_whole_and_only_over_its_bases() {
    let dir = crate::scratch::Scratch::new("edits").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let names = || {
        let mut names: Vec<String> = (fs::read_dir(&dir).unwrap().flatten())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let edit = |name: &str, base: Option<&[u8]>, bytes: &[u8]| Edit {
        path: dir.join(name),
        base: base.map(B3::of),
        bytes: Some(bytes.to_vec()),
    };
    let dead = format!("a.{}.0", std::process::id());
    fs::write(dir.join(&dead), "dead").unwrap();
    symlink("gone", dir.join("b")).unwrap();
    let new = [edit("a", None, b"a"), edit("b", None, b"b")];
    let (index, error) = apply(&new, None).unwrap_err();
    assert_eq!(
        (index, error.kind(), error.to_string(), names()),
        (
            1,
            ErrorKind::AlreadyExists,
            "another process changed it after subrosa read it".to_owned(),
            vec![dead.clone(), "b".to_owned()]
        )
    );
    assert_eq!(fs::read_link(dir.join("b")).unwrap(), Path::new("gone"));
    fs::remove_file(dir.join("b")).unwrap();
    apply(&new, None).unwrap();
    fs::write(dir.join("b"), "other").unwrap();
    let (_, error) = apply(&[edit("b", Some(b"b"), b"c")], None).unwrap_err();
    assert_eq!(
        (error.kind(), fs::read_to_string(dir.join("b")).unwrap()),
        (ErrorKind::AlreadyExists, "other".to_owned())
    );
    let (index, error) = apply(&[edit("missing/a", None, b"a")], None).unwrap_err();
    assert_eq!((index, error.kind()), (0, ErrorKind::NotFound));
    apply(&[edit("b", Some(b"other"), b"c")], None).unwrap();
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(
        (names(), read("a"), read(&dead), read("b")),
        (
            vec!["a".to_owned(), dead.clone(), "b".to_owned()],
            "a".to_owned(),
            "dead".to_owned(),
            "c".to_owned()
        )
    );
    fs::write(dir.join("target"), b"c").unwrap();
    for name in ["replace", "remove"] {
        symlink("target", dir.join(name)).unwrap();
    }
    let replacement = edit("replace", Some(b"c"), b"new");
    let deletion = Edit {
        bytes: None,
        ..edit("remove", Some(b"c"), b"")
    };
    let replaced = apply(&[replacement], None).err().map(|(_, error)| error.kind());
    let removed = apply(&[deletion], None).err().map(|(_, error)| error.kind());
    assert_eq!(
        (replaced, removed),
        (Some(ErrorKind::AlreadyExists), Some(ErrorKind::AlreadyExists))
    );
    for name in ["replace", "remove"] {
        assert_eq!(fs::read_link(dir.join(name)).unwrap(), Path::new("target"));
        fs::remove_file(dir.join(name)).unwrap();
    }
    assert_eq!(fs::read(dir.join("target")).unwrap(), b"c");
    fs::remove_file(dir.join("target")).unwrap();
    assert_eq!(names(), ["a".to_owned(), dead, "b".to_owned()]);
}

/// Contract: an edit with no bytes removes its file while the file holds its base, and an edit
/// with empty bytes writes an empty file. A set refuses a file that it edits twice, and a deletion with no base, before
/// it writes. A set that fails after a deletion puts the file back, and the back edits of a set undo it. Catches empty
/// bytes taken as a deletion, a deletion of other bytes, a deletion that a failed set keeps, a refusal after a write,
/// and a back edit with the wrong base. Oracle: the names and bytes in the directory, by hand.
#[test]
fn a_deletion_removes_a_file_only_on_its_base_and_a_failed_set_puts_it_back() {
    let dir = crate::scratch::Scratch::new("deletions").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let names = || {
        let mut names: Vec<String> = (fs::read_dir(&dir).unwrap().flatten())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names.join(" ")
    };
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
    let edit = |name: &str, base: Option<&[u8]>, bytes: Option<&[u8]>| Edit {
        path: dir.join(name),
        base: base.map(B3::of),
        bytes: bytes.map(<[u8]>::to_vec),
    };
    fs::write(dir.join("a"), "a").unwrap();
    fs::write(dir.join("b"), "b").unwrap();
    for set in [
        [edit("c", None, Some(b"c")), edit("a", None, None)],
        [edit("c", None, Some(b"")), edit("c", None, Some(b"x"))],
    ] {
        let (index, error) = apply(&set, None).unwrap_err();
        assert_eq!(
            (index, error.kind(), names()),
            (1, ErrorKind::InvalidInput, "a b".to_owned())
        );
    }
    let (index, error) = apply(&[edit("a", Some(b"other"), None)], None).unwrap_err();
    assert_eq!(
        (index, error.kind(), read("a")),
        (0, ErrorKind::AlreadyExists, "a".to_owned())
    );
    let set = [edit("a", Some(b"a"), None), edit("b", Some(b"other"), Some(b"x"))];
    let (index, error) = apply(&set, None).unwrap_err();
    assert_eq!(
        (index, error.kind(), names(), read("a"), read("b")),
        (
            1,
            ErrorKind::AlreadyExists,
            "a b".to_owned(),
            "a".to_owned(),
            "b".to_owned()
        )
    );
    let set = [edit("a", Some(b"a"), None), edit("c", None, Some(b""))];
    apply(&set, None).unwrap();
    assert_eq!((names(), read("c")), ("b c".to_owned(), String::new()));
    let backs = [set[0].back(Some(b"a".to_vec())), set[1].back(None)];
    apply(&backs, None).unwrap();
    assert_eq!((names(), read("a")), ("a b".to_owned(), "a".to_owned()));
}

/// An unchanged lock keeps its file identity. Catch a redundant replacement, a lost conflict, or a removal on rollback.
#[test]
fn an_unchanged_edit_checks_its_base_without_replacing_the_file() {
    let dir = crate::scratch::Scratch::new("unchanged").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let edit = |name: &str| Edit {
        path: dir.join(name),
        base: Some(B3::of(b"saved")),
        bytes: Some(b"saved".to_vec()),
    };
    let mut set = [edit("lock"), edit("manifest"), edit("other")];
    set[1].bytes = Some(b"changed".to_vec());
    fs::write(&set[0].path, "saved").unwrap();
    fs::write(&set[1].path, "saved").unwrap();
    let original = fs::File::open(&set[0].path).unwrap();
    apply(&set[..1], None).unwrap();
    assert!(super::names(&set[0].path, &original));
    fs::write(&set[2].path, "concurrent").unwrap();
    let (index, error) = apply(&set, None).unwrap_err();
    assert_eq!((index, error.kind()), (2, ErrorKind::AlreadyExists));
    assert!(super::names(&set[0].path, &original));
    assert_eq!(fs::read(&set[1].path).unwrap(), b"saved");
    assert_eq!(fs::read(&set[2].path).unwrap(), b"concurrent");
}

/// Contract: a flush of many files names the file that failed. Linux syncs the volume of
/// the root once, and macOS and Windows flush each file. A read-only file keeps its attribute. A failed open on
/// Windows leaves a writable entry writable. Catches a flush that does no work, a flush that fails on each file that
/// it flushed, and a flush that cannot open a read-only file. Catches a failed open that makes an entry read-only.
/// Oracle: the fixture by hand: a read-only file, a missing path, and on Windows a directory, which takes no write
/// handle.
#[test]
fn a_flush_names_the_path_that_failed() {
    let dir = crate::scratch::Scratch::new("flush").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let (file, missing) = (dir.join("file"), dir.join("missing"));
    fs::write(&file, "file").unwrap();
    let readonly = |path: &Path| fs::metadata(path).unwrap().permissions().readonly();
    let mut permissions = fs::metadata(&file).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&file, permissions).unwrap();
    flush(&dir, std::slice::from_ref(&file)).unwrap();
    assert!(readonly(&file));
    let error = flush(&missing, std::slice::from_ref(&missing)).unwrap_err();
    let named = error.to_string().starts_with(&format!("{}: ", missing.display()));
    assert_eq!((error.kind(), named), (ErrorKind::NotFound, true));
    #[cfg(windows)]
    {
        let error = flush(&dir, std::slice::from_ref(&dir)).unwrap_err();
        assert_eq!((error.kind(), readonly(&dir)), (ErrorKind::PermissionDenied, false));
    }
}

/// Contract (`replace`): a replacement first removes the temporary file of an earlier writer, and the failure of that
/// removal is its error. The temporary path stays in the error. Catches a replacement that goes on after the failed
/// removal and reports a later failure. Oracle: unlink(2) of a directory gives `EISDIR` on Linux and `EPERM` on
/// macOS.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_replacement_fails_with_the_removal_of_its_orphan() {
    let dir = crate::scratch::Scratch::new("replace").unwrap();
    let (path, temporary) = (dir.join("record"), dir.join("record.tmp"));
    fs::create_dir_all(&temporary).unwrap();
    let (error, left) = super::replace(&path, b"record").unwrap_err();
    #[cfg(target_os = "linux")]
    let refused = libc::EISDIR;
    #[cfg(target_os = "macos")]
    let refused = libc::EPERM;
    assert_eq!(
        (error.raw_os_error(), left, path.exists()),
        (Some(refused), Some(temporary), false)
    );
}

/// Contract: Linux and Windows place a store file with a hard link, which refuses an entry at
/// its target. The unpack of an archive takes that refusal, so the last of two entries of one name wins. On Windows,
/// a file with the most links that NTFS allows is copied. Catches a copy over the entry at the target after a failed
/// link, and a failed place at the limit of links. Oracle: link(2) and `CreateHardLinkW` refuse an existing target.
/// `CreateHardLinkW` gives `ERROR_TOO_MANY_LINKS` (1142) past the limit of links.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_placed_file_refuses_an_entry_at_its_target() {
    let dir = crate::scratch::Scratch::new("place").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let (source, target) = (dir.join("source"), dir.join("target"));
    fs::write(&source, "source").unwrap();
    fs::write(&target, "target").unwrap();
    let error = super::place(&source, &target).unwrap_err();
    assert_eq!(
        (error.kind(), fs::read_to_string(&target).unwrap()),
        (ErrorKind::AlreadyExists, "target".to_owned())
    );
    #[cfg(windows)]
    {
        let mut links = (0..2048).map(|link| fs::hard_link(&source, dir.join(format!("link-{link}"))));
        let full = links.find_map(Result::err).unwrap();
        assert_eq!(full.raw_os_error(), Some(1142));
        let copy = dir.join("copy");
        super::place(&source, &copy).unwrap();
        assert_eq!(fs::read_to_string(&copy).unwrap(), "source");
    }
}

/// Contract (`share`): a path takes the file of the last run, also when two runs give files of one size at one path
/// in one even second, as a run after a sweep can. The stat of a seal shows its run, and the file keeps the even second,
/// which an archive gives back. Catches a seal that gives both files one stat: `target/` then keeps the program of the
/// first run, and its debug information names objects that are gone. Oracle: the bytes and the times, by hand.
#[test]
fn a_path_takes_the_file_of_the_last_of_two_runs_in_one_even_second() {
    let dir = crate::scratch::Scratch::new("runs").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let [run, source, target, notes] = ["run", "source", "target", "notes"].map(|name| dir.join(name));
    let even = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let [first, last] = [("one", 100), ("two", 1_900)].map(|(bytes, after)| {
        fs::write(&run, bytes).unwrap();
        let time = even + std::time::Duration::from_millis(after);
        fs::set_times(&run, fs::FileTimes::new().set_modified(time)).unwrap();
        fs::rename(&run, &source).unwrap();
        let sealed = seal(&source).unwrap();
        assert_eq!(fs::metadata(&source).unwrap().modified().unwrap(), even);
        assert!(share(&source, &target, &notes, (sealed, Holder::User)).unwrap());
        assert_eq!(fs::read_to_string(&target).unwrap(), bytes);
        sealed
    });
    assert_ne!(first, last);
}

/// Contract: before the seal protects a shared Mac object, the object gets a separate inode
/// with the same bytes and time, and rustc finds its reused object writable. Where the volume clones directories, one
/// clone and one exchange give each file at the top its own inode, and the old entries go to the given path. Else each
/// object of more than one link moves when it is protected, and another file keeps its inode. Catches a seal that makes
/// the object of rustc read-only, an exchange that publishes the old entries, and a copy of each file that it protects.
/// Oracle: the inode, mode, time, and bytes of each file, by hand. A clone to a path that exists fails (`EEXIST`).
#[cfg(target_os = "macos")]
#[test]
fn a_shared_mac_object_gets_an_inode_of_its_own() {
    use std::os::unix::fs::MetadataExt;
    let root = crate::scratch::Scratch::new("protect").unwrap();
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
    // Each file of a new output directory, by name: whether it is flushed, whether its inode moved, whether it is
    // read-only with its time, and its bytes. Then whether its cache is read-only, and whether `aside` has its old inode.
    let separate = |name: &str, refused: bool| {
        let (dir, cache, aside) = (
            root.join(name),
            root.join(format!("{name}.cache")),
            root.join(format!("{name}.aside")),
        );
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&dir).unwrap();
        let mut before = Vec::new();
        for (file, linked) in [("shared.o", true), ("alone.o", false), ("shared.rlib", true)] {
            let path = dir.join(file);
            fs::write(&path, file).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(at)
                .unwrap();
            if linked {
                fs::hard_link(&path, cache.join(file)).unwrap();
            }
            before.push(fs::metadata(&path).unwrap().ino());
        }
        if refused {
            fs::create_dir(&aside).unwrap();
        }
        super::separate(&dir, &aside).unwrap();
        let mut seen = Vec::new();
        for (file, before) in ["shared.o", "alone.o", "shared.rlib"].into_iter().zip(before) {
            let path = dir.join(file);
            let flushed = super::protect(&path, &fs::metadata(&path).unwrap(), false).unwrap();
            let after = fs::metadata(&path).unwrap();
            let kept = (after.permissions().readonly(), after.modified().unwrap() == at);
            let bytes = fs::read_to_string(&path).unwrap() == file;
            let cache = fs::metadata(cache.join(file))
                .ok()
                .map(|cache| cache.permissions().readonly());
            let old = fs::metadata(aside.join(file)).is_ok_and(|old| old.ino() == before);
            seen.push((file, flushed, after.ino() != before, kept, bytes, cache, old));
        }
        seen
    };
    assert_eq!(
        separate("cloned", false),
        [
            ("shared.o", false, true, (true, true), true, Some(false), true),
            ("alone.o", false, true, (true, true), true, None, true),
            ("shared.rlib", false, true, (true, true), true, Some(false), true),
        ]
    );
    assert_eq!(
        separate("refused", true),
        [
            ("shared.o", false, true, (true, true), true, Some(false), false),
            ("alone.o", false, false, (true, true), true, None, false),
            ("shared.rlib", false, false, (true, true), true, Some(true), false),
        ]
    );
}

/// Contract: one clone copies a store directory to a new target, and each file
/// keeps its bytes and mode. A failed clone leaves an existing target intact and creates no new target.
/// Catches failure cleanup that removes a directory the caller did not create. Oracle: the fixture bytes and mode.
#[cfg(target_os = "macos")]
#[test]
fn a_directory_clones_whole_or_leaves_none() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::scratch::Scratch::new("clone").unwrap();
    let (source, clone, none) = (dir.join("source"), dir.join("clone"), dir.join("none"));
    fs::create_dir_all(source.join("sub")).unwrap();
    fs::write(source.join("a"), "a").unwrap();
    fs::write(source.join("sub/b"), "b").unwrap();
    fs::set_permissions(source.join("a"), fs::Permissions::from_mode(0o555)).unwrap();
    super::clone_dir(&source, &clone).unwrap();
    let mode = fs::metadata(clone.join("a")).unwrap().permissions().mode() & 0o777;
    let read = |path: &Path| fs::read_to_string(path).unwrap();
    assert_eq!(
        (read(&clone.join("a")), mode, read(&clone.join("sub/b"))),
        ("a".to_owned(), 0o555, "b".to_owned())
    );
    let error = super::clone_dir(&dir.join("missing"), &none).unwrap_err();
    assert_eq!((error.kind(), none.exists()), (ErrorKind::NotFound, false));
    fs::write(clone.join("existing"), "keep").unwrap();
    assert_eq!(
        super::clone_dir(&source, &clone).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(read(&clone.join("existing")), "keep");
}

/// Contract: Windows flushes each file that it protects, before its publication, so the
/// seal leaves no file to the flush process. That covers each kind of output, and an output that is read-only already,
/// as a copy of a protected source. Catches a published file left to the flush process, whose write handle made the
/// `link.exe` of a peer fail with LNK1104, and a flush that cannot open a read-only output. Oracle: each file ends
/// read-only, and the protection says that it flushed each.
#[cfg(windows)]
#[test]
fn each_protected_windows_file_flushes_before_its_publication() {
    let dir = crate::scratch::Scratch::new("protect").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let readonly = |path: &Path| fs::metadata(path).unwrap().permissions().readonly();
    let mut seen = Vec::new();
    for (name, bytes, protected) in [
        ("image.exe", &b"MZ\x90\0"[..], false),
        ("library.rlib", b"!<arch>\n", false),
        ("library.rmeta", b"rust", false),
        ("empty", b"", false),
        ("copied.res", b"\0\0\0\0 \0\0\0", true),
    ] {
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(protected);
        fs::set_permissions(&path, permissions).unwrap();
        let flushed = super::protect(&path, &fs::metadata(&path).unwrap(), false).unwrap();
        seen.push((name, flushed, readonly(&path), fs::read(&path).unwrap() == bytes));
    }
    assert_eq!(
        seen,
        [
            ("image.exe", true, true, true),
            ("library.rlib", true, true, true),
            ("library.rmeta", true, true, true),
            ("empty", true, true, true),
            ("copied.res", true, true, true)
        ]
    );
}

/// Contract (`plain`): a canonical drive path of Windows loses its `\\?\` prefix, also when a name of it is not UTF-8,
/// and each name keeps each of its units. A verbatim share path keeps its prefix. Catches a path that is not UTF-8 that
/// keeps the prefix, so SR5050 names `\\?\C:\…` and the path differs from the same path that a process gives. Oracle:
/// the units by hand. A lone surrogate is a name that is not UTF-8.
#[cfg(windows)]
#[test]
fn a_plain_drive_path_keeps_each_unit_of_a_name_that_is_not_utf8() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    let odd = |text: &str| {
        let units: Vec<u16> = text.encode_utf16().chain([0xd800]).collect();
        OsString::from_wide(&units)
    };
    for (path, plain) in [
        (r"\\?\C:\ws\", r"C:\ws\"),
        (r"\\?\UNC\host\share\", r"\\?\UNC\host\share\"),
        (r"C:\ws\", r"C:\ws\"),
    ] {
        assert_eq!(super::plain(odd(path).into()).into_os_string(), odd(plain), "{path}");
    }
}

/// Windows must open the same source after the editor converts its manifest path to extended form.
/// An unconverted slash in that form made the protected reader lose the saved crate root.
/// The fixture supplies the source bytes and the existing verbatim name.
#[cfg(windows)]
#[test]
fn an_extended_source_path_opens_the_manifest_file() {
    let scratch = crate::scratch::Scratch::new("verbatim-source").unwrap();
    let root = super::real(&scratch).unwrap();
    let src = root.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("lib.rs"), b"pub fn saved() {}").unwrap();

    assert_eq!(
        fs::read(super::verbatim(&root.join("src/lib.rs"))).unwrap(),
        b"pub fn saved() {}"
    );
    let literal = Path::new(r"\\?\C:\src/file");
    assert_eq!(super::verbatim(literal).as_os_str(), literal.as_os_str());
}

/// Contract (`unheld`): only a sharing violation waits. The first wait is 1 ms, each wait doubles, and all waits together
/// take 2 s. Other errors return after one attempt. Catches a policy that waits for another file error, that does not
/// wait, that does not double, that never ends, or that gives up after 1 s. Oracle: the file wait contract retries only
/// error 32. Errors 2, 5, and 33 keep their code and make one attempt. The waits are 1, 2, 4, and on to 512 ms, by hand.
/// They take 1023 ms, so the last wait is 977 ms.
#[cfg(windows)]
#[test]
fn only_a_held_file_waits_and_each_wait_doubles() {
    for code in [2, 5, 33] {
        let mut attempts = 0;
        let error = super::unheld(|| {
            attempts += 1;
            Err::<(), _>(std::io::Error::from_raw_os_error(code))
        })
        .unwrap_err();
        assert_eq!((error.raw_os_error(), attempts), (Some(code), 1));
    }
    let (held, mut sharing) = (std::io::Error::from_raw_os_error(32), super::Sharing::default());
    let waits: Vec<_> = std::iter::from_fn(|| sharing.wait(&held)).take(16).collect();
    let doubled = [1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 977];
    assert_eq!(waits, doubled.map(std::time::Duration::from_millis));
}

/// A flush batch removes each remaining operation mark and its private files when another mark disappears.
/// A process waiting for a mark can remove the store. A missing mark once blocked cleanup of every later batch.
/// The worker must also remove deep private trees. Recursive removal exhausted its 64 KiB stack on macOS at depth 400.
/// The fixture writes the handoff marks and checks which directories remain.
#[test]
fn a_gone_mark_fails_no_other_mark_of_its_batch() {
    use super::{ENDED, Paths, PendingFlush, flush::filesystem, operation_lock};

    let dir = crate::scratch::Scratch::new("flush-batch").unwrap();
    let mark = |name: &str| dir.join(name).join("tmp").join(name);
    crate::sys::rt::Runtime::new().unwrap().run(async |context| {
        let marks: Vec<PendingFlush> = ["gone", "cut", "kept"]
            .into_iter()
            .map(|name| {
                let (root, mark) = (dir.join(name), mark(name));
                fs::create_dir_all(&mark).unwrap();
                drop(operation_lock(&mark.join("operation.lock")).unwrap());
                let mut files = Paths::default();
                files.push(&root.join("record"));
                fs::write(root.join("record"), name).unwrap();
                let manifest = crate::format::admission::flush_write(&root, &files).unwrap();
                fs::write(mark.join("flush"), manifest).unwrap();
                fs::File::create(mark.join(ENDED)).unwrap();
                PendingFlush::open(mark, filesystem(&root).unwrap(), context.graph().clone()).unwrap()
            })
            .collect();
        fs::remove_dir_all(dir.join("gone")).unwrap();
        fs::remove_file(mark("cut").join("flush")).unwrap();
        fs::remove_file(mark("cut").join(ENDED)).unwrap();
        fs::write(mark("kept").join("args"), "private").unwrap();
        let deep = (0..400).fold(mark("kept").join("copy"), |deep, _| deep.join("d"));
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("f"), "private").unwrap();
        std::thread::scope(|scope| {
            let batch = crate::sys::rt::io_thread()
                .spawn_scoped(scope, || PendingFlush::batch(marks.iter()))
                .unwrap();
            batch.join().unwrap().unwrap();
        });
    });
    let left = ["gone", "cut", "kept"].map(|name| mark(name).exists());
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(left, [false; 3]);
}

/// Contract: on Linux, a flush batch opens each file of its marks, each directory from the
/// parent of a file up to the root of its own store, and the directory of each mark, which it lists to remove the
/// private files of its operation (`clear`). It opens no other path. Catches a flush of the whole
/// filesystem (`syncfs`), which also writes back the dirty pages of each other program, and a flush that leaves out a
/// new directory, whose entries a power loss can lose. Also catches a batch that takes the directories of a second
/// store up to the root of the first. Oracle: the two stores by hand, and the open events of inotify(7) on each
/// directory.
#[cfg(target_os = "linux")]
#[test]
fn a_flush_opens_the_files_of_its_marks_and_the_directories_above_them() {
    use super::{ENDED, Paths, PendingFlush, flush::filesystem, operation_lock};
    use std::{
        io::Read,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::ffi::OsStrExt,
        },
        path::PathBuf,
    };

    let base = crate::scratch::Scratch::new("flush-opens").unwrap();
    let stores = base.join("stores");
    let listed = [
        ("a", &["out/o1/f", "out/o1/d/e/g", "results-v1/r"][..]),
        ("b", &["out/o3/f"]),
    ];
    fs::create_dir_all(stores.join("a/out/o2")).unwrap();
    fs::write(stores.join("a/out/o2/h"), "h").unwrap();
    let marks = Runtime::new().unwrap().run(async |context| {
        (listed.iter())
            .map(|(store, files)| {
                let (root, mark) = (stores.join(store), stores.join(store).join("tmp").join(store));
                fs::create_dir_all(&mark).unwrap();
                drop(operation_lock(&mark.join("operation.lock")).unwrap());
                let mut paths = Paths::default();
                for file in *files {
                    let file = root.join(file);
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(&file, "file").unwrap();
                    paths.push(&file);
                }
                let manifest = crate::format::admission::flush_write(&root, &paths).unwrap();
                fs::write(mark.join("flush"), manifest).unwrap();
                fs::File::create(mark.join(ENDED)).unwrap();
                PendingFlush::open(mark, filesystem(&root).unwrap(), context.graph().clone()).unwrap()
            })
            .collect::<Vec<_>>()
    });
    let (mut dirs, mut watched) = (vec![base.clone()], Vec::new());
    // SAFETY: a foreign call with no pointer.
    #[expect(unsafe_code, reason = "inotify(7) has no wrapper in std")]
    let events = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    assert!(events >= 0, "{}", std::io::Error::last_os_error());
    // SAFETY: `inotify_init1` gave a new descriptor, which nothing else owns.
    #[expect(unsafe_code, reason = "an owner for a descriptor of a foreign call")]
    let events = fs::File::from(unsafe { OwnedFd::from_raw_fd(events) });
    while let Some(dir) = dirs.pop() {
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).unwrap();
        // SAFETY: `path` ends with a NUL, and `events` stays open for the call.
        #[expect(unsafe_code, reason = "inotify(7) has no wrapper in std")]
        let watch = unsafe { libc::inotify_add_watch(events.as_raw_fd(), path.as_ptr(), libc::IN_OPEN) };
        assert!(watch >= 0, "{}", std::io::Error::last_os_error());
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(entry.path());
            }
        }
        watched.push((watch, dir));
    }
    let drained = || {
        let (mut bytes, mut buffer) = (Vec::new(), [0; 65536]);
        while let Ok(read @ 1..) = (&events).read(&mut buffer) {
            bytes.extend_from_slice(&buffer[..read]);
        }
        bytes
    };
    // The walk above opened each directory too.
    drained();
    PendingFlush::batch(marks.iter()).unwrap();
    let bytes = drained();
    let (mut opened, mut rest) = (Vec::new(), bytes.as_slice());
    while let Some((header, after)) = rest.split_at_checked(16) {
        let field = |at: usize| -> [u8; 4] { header[at..at + 4].try_into().unwrap() };
        let length = usize::try_from(u32::from_ne_bytes(field(12))).unwrap();
        let (name, after) = after.split_at(length);
        let name = name.split(|&byte| byte == 0).next().unwrap();
        // An open of a directory comes to its own watch too, with no name. The watch of its parent names it.
        if !name.is_empty() {
            let watch = i32::from_ne_bytes(field(0));
            let dir = &watched.iter().find(|(seen, _)| *seen == watch).unwrap().1;
            opened.push(dir.join(std::ffi::OsStr::from_bytes(name)));
        }
        rest = after;
    }
    // The flush opens each file twice: to start its writeback, and to flush it.
    opened.sort();
    opened.dedup();
    fs::remove_dir_all(&base).unwrap();
    let expected: Vec<PathBuf> = [
        "a",
        "a/out",
        "a/out/o1",
        "a/out/o1/d",
        "a/out/o1/d/e",
        "a/out/o1/d/e/g",
        "a/out/o1/f",
        "a/results-v1",
        "a/results-v1/r",
        "a/tmp/a",
        "b",
        "b/out",
        "b/out/o3",
        "b/out/o3/f",
        "b/tmp/b",
    ]
    .map(|path| stores.join(path))
    .into();
    assert_eq!(opened, expected);
}

/// Contract: the drop of a held [`super::Lock`] releases the lock at once. This is also true while another handle
/// shares its open file. A child that another thread starts holds such a copy until it runs its program. Catches a
/// release that waits for the last close. Then a state save beside a process start fails as busy (SR0014), and a build
/// takes a new slot of incremental state. The self-host job of CI run 41939365410 failed so. The lock of an operation
/// is a `Lock` too. Else a take of it after a cancelled build fails as busy. Oracle: the lock of std on a new handle of
/// the same file. It fails while the lock is held, and it succeeds after the drop.
#[cfg(unix)]
#[test]
fn a_dropped_lock_is_released_while_a_copy_of_its_handle_lives() {
    use super::{lock_file, operation_lock};

    let dir = crate::scratch::Scratch::new("lock-copy").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let paths = [dir.join("state.lock"), dir.join("operation.lock")];
    let probe = || paths.each_ref().map(|path| fs::File::open(path).unwrap().try_lock());
    let held = (lock_file(&paths[0]).unwrap(), operation_lock(&paths[1]).unwrap());
    // Each copy shares the open file of its lock, as the copy of a forked child does.
    let copies = (held.0.try_clone().unwrap(), held.1.try_clone().unwrap());
    let before = probe();
    drop(held);
    let after = probe();
    drop(copies);
    fs::remove_dir_all(&dir).unwrap();
    for before in before {
        assert!(
            matches!(before, Err(fs::TryLockError::WouldBlock)),
            "the lock was not held: {before:?}"
        );
    }
    for after in after {
        assert!(after.is_ok(), "the dropped lock is still held: {after:?}");
    }
}

/// An import preview keeps Git edits and cleanup private. Updating its exclude file must preserve the saved bytes.
/// Removing its read-only copies must preserve the saved permissions.
/// The saved fixture supplies the expected exclude bytes and read-only permissions. Cleanup that chmods a
/// shared file would change them.
#[test]
fn the_removal_of_a_copy_of_a_workspace_changes_no_file_of_the_user() {
    let scratch = crate::scratch::Scratch::new("copy-workspace").unwrap();
    let repository = scratch.join("repository");
    let files = [
        ("top.txt", "top"),
        (".git/objects/ab/cdef", "object"),
        ("ws/Cargo.toml", "[package]\n"),
    ];
    for (file, text) in files {
        let path = repository.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
    }
    let exclude = Path::new(".git").join("info").join("exclude");
    let saved = repository.join(&exclude);
    fs::create_dir_all(saved.parent().unwrap()).unwrap();
    fs::write(&saved, b"*.local\n").unwrap();
    let copied = super::copy_workspace(&repository.join("ws"), &[], &scratch.join("tree"));
    let workspace = copied.unwrap().unwrap().root;
    let private = workspace.parent().unwrap().join(exclude);
    assert_eq!(fs::read(&private).unwrap(), b"*.local\n");
    fs::write(private, b"*.generated\n").unwrap();
    super::remove_protected(&scratch.join("tree")).unwrap();
    assert_eq!(fs::read(saved).unwrap(), b"*.local\n");
    let kept = files.map(|(file, _)| {
        let path = repository.join(file);
        (
            fs::read_to_string(&path).unwrap(),
            fs::metadata(&path).unwrap().permissions().readonly(),
        )
    });
    assert_eq!(kept, files.map(|(_, text)| (text.to_owned(), true)));
}

/// Contract: a copy of a workspace keeps each hole of a sparse file. Catches a copy that gives the file a block for each
/// byte of its length, as a reservation of the whole length did on ext4. Then a sparse file of a few GiB in a checkout
/// fills the disk of an import preview. Oracle: the fixture by hand, a file of 64 MiB that holds 4 KiB of data in its
/// middle. A volume that clones (btrfs, XFS) keeps the holes either way.
#[cfg(target_os = "linux")]
#[test]
fn a_copy_of_a_workspace_keeps_the_holes_of_a_sparse_file() {
    use std::{
        io::{Seek, SeekFrom, Write},
        os::unix::fs::{FileExt, MetadataExt},
    };
    let scratch = crate::scratch::Scratch::new("copy-sparse").unwrap();
    let (root, middle, data) = (scratch.join("ws"), 32 << 20, [7u8; 4096]);
    fs::create_dir_all(&root).unwrap();
    let mut file = fs::File::create(root.join("sparse.bin")).unwrap();
    file.seek(SeekFrom::Start(middle)).unwrap();
    file.write_all(&data).unwrap();
    file.set_len(64 << 20).unwrap();
    drop(file);
    let workspace = super::copy_workspace(&root, &[], &scratch.join("tree"))
        .unwrap()
        .unwrap()
        .root;
    let copy = fs::File::open(workspace.join("sparse.bin")).unwrap();
    let mut read = [0u8; 4096];
    copy.read_exact_at(&mut read, middle).unwrap();
    let metadata = copy.metadata().unwrap();
    assert_eq!((metadata.len(), read), (64 << 20, data));
    assert!(metadata.blocks() * 512 < 1 << 20, "{} blocks", metadata.blocks());
}

/// A tool can rewrite a private source file and preserve its length and modification time.
/// The next copy must restore the source bytes before another compiler reads them.
/// The saved source supplies the expected bytes. Equal size and timestamps alone leave the private edit in
/// place.
#[test]
fn refreshing_a_private_copy_restores_a_timestamp_preserving_edit() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan/app/src");
    let copy = crate::scratch::Scratch::new("copy-source-bytes").unwrap();
    let file = copy.join("main.rs");
    fs::copy(source.join("main.rs"), &file).unwrap();
    fs::write(&file, b"fn fail() {}\n").unwrap();
    let modified = fs::metadata(source.join("main.rs")).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    super::copy_stored(&source, &source, &copy).unwrap();
    assert_eq!(fs::read(file).unwrap(), b"fn main() {}\n");
}

/// Contract: the doc directory takes each shared entry of its base again ([`super::mirror`]). A file below a shared
/// directory that a tool rewrote with its length and modification time takes the bytes of the base, and an entry
/// below it that the base lacks goes. An entry that is not shared stays. Catches a restore that trusts the stat of a
/// file, and a restore that keeps a stale shard of the search index. Oracle: the rule of the restore, by hand.
#[test]
fn a_restore_gives_each_shared_entry_the_bytes_of_the_base() {
    let scratch = crate::scratch::Scratch::new("mirror-shared").unwrap();
    let (base, doc) = (scratch.join("base"), scratch.join("doc"));
    for dir in [&base, &doc] {
        fs::create_dir_all(dir.join("static.files")).unwrap();
        fs::write(dir.join("static.files/main.js"), b"base").unwrap();
    }
    fs::create_dir_all(doc.join("search.index")).unwrap();
    fs::write(doc.join("search.index/stale.js"), b"hot").unwrap();
    fs::create_dir(doc.join("rg")).unwrap();
    fs::write(doc.join("rg/index.html"), b"page").unwrap();
    let edited = doc.join("static.files/main.js");
    let modified = fs::metadata(base.join("static.files/main.js"))
        .unwrap()
        .modified()
        .unwrap();
    fs::write(&edited, b"user").unwrap();
    fs::File::options()
        .write(true)
        .open(&edited)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::create_dir(base.join("search.index")).unwrap();
    fs::write(base.join("search.index/root.js"), b"root").unwrap();
    super::mirror(&base, &doc, |name| name != "rg").unwrap();
    assert_eq!(fs::read(&edited).unwrap(), b"base");
    let index: Vec<_> = (fs::read_dir(doc.join("search.index")).unwrap())
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(index, ["root.js"]);
    assert_eq!(fs::read(doc.join("rg/index.html")).unwrap(), b"page");
}

/// Two drafts of one saved revision can retain the same file without reading it again.
/// A read of its data on APFS advances the access time from the Unix epoch.
/// The fixture sets each access time to the Unix epoch. A read of the shared copy changes that time.
#[cfg(target_os = "macos")]
#[test]
fn two_drafts_retain_shared_bytes_without_reading_them() {
    use std::time::UNIX_EPOCH;

    let scratch = crate::scratch::Scratch::new("draft-shared-stream").unwrap();
    let (root, store) = (scratch.join("project"), scratch.join("store"));
    fs::create_dir_all(root.join("src")).unwrap();
    let input = root.join("src/lib.rs");
    fs::write(&input, [b'r'; 8192]).unwrap();
    let refresh =
        |slot: &str| super::copy_candidate(&root, &scratch.join(slot), &store, &mut Default::default()).unwrap();
    let files = [
        input,
        refresh("first").join("src/lib.rs"),
        refresh("second").join("src/lib.rs"),
    ];
    for file in &files {
        fs::File::open(file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(UNIX_EPOCH))
            .unwrap();
    }
    fs::write(root.join("other.rs"), b"pub fn changed() {}").unwrap();
    for slot in ["first", "second"] {
        let copy = refresh(slot);
        assert_eq!(fs::read(copy.join("other.rs")).unwrap(), b"pub fn changed() {}");
    }
    assert_eq!(
        files.map(|file| fs::metadata(file).unwrap().accessed().unwrap()),
        [UNIX_EPOCH; 3]
    );
}

/// A private edit and a saved edit can each keep the original length and modification time.
/// Each draft must take the current saved bytes. Another private copy must keep its own bytes until refresh.
/// The fixture supplies the successive bytes `first`, `later`, and `draft`. A metadata-only comparison can
/// choose the wrong version.
#[test]
fn drafts_repair_divergent_copies_with_matching_metadata() {
    let scratch = crate::scratch::Scratch::new("draft-divergent").unwrap();
    let root = scratch.join("project");
    fs::create_dir(&root).unwrap();
    let saved = root.join("input");
    fs::write(&saved, b"first").unwrap();
    let modified = fs::metadata(&saved).unwrap().modified().unwrap();
    let refresh = |slot: &str| {
        super::copy_candidate(
            &root,
            &scratch.join(slot),
            &scratch.join("store"),
            &mut Default::default(),
        )
        .unwrap()
        .join("input")
    };
    let rewrite = |path: &Path, bytes| {
        fs::write(path, bytes).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    };
    let (first, second) = (refresh("first"), refresh("second"));
    rewrite(&first, b"draft");
    // A full clone of the private edit gives it a shared data stream distinct from the saved stream.
    let other = scratch.join("other");
    fs::copy(&first, &other).unwrap();
    assert_eq!(fs::read(refresh("first")).unwrap(), b"first");
    rewrite(&saved, b"later");
    assert_eq!(fs::read(&second).unwrap(), b"first");
    assert_eq!(fs::read(refresh("second")).unwrap(), b"later");
    assert_eq!(fs::read(other).unwrap(), b"draft");
}

/// A previous script can leave a hard link to a saved file in the editor copy.
/// The next draft must detach that link before a tool writes through it.
/// The test writes through the refreshed draft. The saved file must keep its original `saved` bytes.
#[test]
fn refreshing_an_editor_copy_detaches_a_saved_hard_link() {
    let scratch = crate::scratch::Scratch::new("copy-linked-input").unwrap();
    let (root, tree, store) = (scratch.join("project"), scratch.join("private"), scratch.join("store"));
    fs::create_dir(&root).unwrap();
    let saved = root.join("input");
    fs::write(&saved, b"saved").unwrap();
    let private = super::copy_candidate(&root, &tree, &store, &mut Default::default())
        .unwrap()
        .join("input");
    fs::remove_file(&private).unwrap();
    fs::hard_link(&saved, &private).unwrap();
    super::copy_candidate(&root, &tree, &store, &mut Default::default()).unwrap();
    fs::write(&private, b"draft").unwrap();
    assert_eq!(fs::read(&saved).unwrap(), b"saved");
}

/// An unchanged Windows source must report the same native timestamps in a new or refreshed editor copy.
/// A creation-time edit keeps the bytes and modification time. A stale copy can give a false Rust error.
/// The saved file's native timestamp queries supply the expected values. Copying only the modification time
/// loses the creation-time edit.
#[cfg(windows)]
#[test]
fn editor_copies_keep_native_times_after_a_creation_time_edit() {
    use crate::format::trace::metadata::Call;
    use std::{
        os::windows::fs::FileTimesExt,
        time::{Duration, UNIX_EPOCH},
    };

    let scratch = crate::scratch::Scratch::new("copy-native-times").unwrap();
    let root = scratch.join("project");
    fs::create_dir(&root).unwrap();
    let path = root.join("input");
    fs::write(&path, b"saved input").unwrap();
    for day in [10_000, 11_000] {
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_created(UNIX_EPOCH + Duration::from_secs(day * 86_400)))
            .unwrap();
        let original = [Call::Basic, Call::Network].map(|call| super::observed(&path, call).unwrap());
        let copy = super::copy_candidate(
            &root,
            &scratch.join("private"),
            &scratch.join("store"),
            &mut Default::default(),
        )
        .unwrap()
        .join("input");
        assert_eq!(
            [Call::Basic, Call::Network].map(|call| super::observed(&copy, call).unwrap()),
            original
        );
        assert_eq!(
            [Call::Basic, Call::Network].map(|call| super::observed(&path, call).unwrap()),
            original
        );
    }
}

/// Contract: the private copy of a package of the store holds each entry of the package with write
/// access. That includes a directory with a `CACHEDIR.TAG`. Each level of the tree above the package is a directory
/// above the copy, and each other entry of a level leads to the tree. On Unix such an entry is a relative link, so the
/// tree digest of the output directory holds no path of the store. The removal of the copy changes no file of the tree.
/// Catches a hard link for a file of a level on Windows. It shares the read-only attribute of the file of the store,
/// which the removal clears. Catches a link that holds the path of the store, a copy that keeps a file read-only, and a
/// copy that leaves a directory out. Oracle: the fixture by hand. The tree `src-v1/t` holds a file and two directories
/// beside the package `crates/p`. The copy is four directories below the directory that holds both.
#[test]
fn a_copy_of_a_package_of_the_store_shares_no_attribute_with_its_tree() {
    let scratch = crate::scratch::Scratch::new("copy-package").unwrap();
    let (tree, copy) = (scratch.join("src-v1/t"), scratch.join("out/o/source/t"));
    let files = [
        ("top.txt", "top"),
        ("shared/s.txt", "shared"),
        ("crates/q/q.txt", "q"),
        ("crates/p/src/lib.rs", "lib"),
        ("crates/p/cache/CACHEDIR.TAG", "tag"),
    ];
    for (file, text) in files {
        let path = tree.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
    }
    super::copy_stored(&tree, &tree.join("crates/p"), &copy.join("crates/p")).unwrap();
    let read = |root: &Path| files.map(|(file, _)| fs::read_to_string(root.join(file)).unwrap());
    assert_eq!(read(&copy), files.map(|(_, text)| text.to_owned()));
    #[cfg(unix)]
    assert_eq!(
        [copy.join("top.txt"), copy.join("crates/q")].map(|link| fs::read_link(link).unwrap()),
        ["../../../../src-v1/t/top.txt", "../../../../../src-v1/t/crates/q"].map(std::path::PathBuf::from)
    );
    for file in ["crates/p/src/lib.rs", "crates/p/cache/CACHEDIR.TAG"] {
        fs::write(copy.join(file), "written").unwrap();
    }
    super::remove_protected(&scratch.join("out")).unwrap();
    assert_eq!(read(&tree), files.map(|(_, text)| text.to_owned()));
    let kept = files.map(|(file, _)| fs::metadata(tree.join(file)).unwrap().permissions().readonly());
    assert_eq!(kept, [true; 5]);
}

/// Contract: the seal of the output of a build-script run gives each file
/// with another name a file of its own, with its bytes, beside it under a temporary name from its whole file name. A
/// temporary name that exists is an error, and its file stays. Catches a temporary name from the stem, which `a.x` and
/// `a.y` share, and which can write over another file of the output, and a copy over a file that exists. Oracle: the
/// bytes and the names of each file, by hand. A read-only alias retains its protection after replacement.
#[test]
fn a_protected_file_with_another_name_gets_a_file_of_its_own_and_writes_over_no_file() {
    let root = crate::scratch::Scratch::new("protect-run").unwrap();
    let (out, user) = (root.join("out"), root.join("user"));
    fs::create_dir_all(&out).unwrap();
    fs::create_dir_all(&user).unwrap();
    for name in ["a.x", "a.y"] {
        fs::write(user.join(name), name).unwrap();
        fs::hard_link(user.join(name), out.join(name)).unwrap();
    }
    let saved = user.join("a.y");
    let mut permissions = fs::metadata(&saved).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(saved, permissions).unwrap();
    // The name that a temporary name from the stem of `a.x` and of `a.y` takes.
    let stem = out.join(format!("a.sr-{}", std::process::id()));
    fs::write(&stem, "other").unwrap();
    for name in ["a.x", "a.y"] {
        let path = out.join(name);
        super::protect(&path, &fs::metadata(&path).unwrap(), true).unwrap();
    }
    let state = |name: &str| {
        let (path, theirs) = (out.join(name), user.join(name));
        let bytes = fs::read_to_string(&path).unwrap();
        (
            bytes,
            super::same(&path, &theirs),
            fs::metadata(theirs).unwrap().permissions().readonly(),
        )
    };
    assert_eq!(
        (state("a.x"), state("a.y"), fs::read_to_string(&stem).unwrap()),
        (
            ("a.x".to_owned(), false, false),
            ("a.y".to_owned(), false, true),
            "other".to_owned()
        )
    );
    // A third file with another name, whose temporary name exists.
    let (path, taken) = (out.join("b"), out.join(format!("b.sr-{}", std::process::id())));
    fs::write(user.join("b"), "b").unwrap();
    fs::hard_link(user.join("b"), &path).unwrap();
    fs::write(&taken, "taken").unwrap();
    let refused = super::protect(&path, &fs::metadata(&path).unwrap(), true).map_err(|error| error.kind());
    assert_eq!(
        (refused, fs::read_to_string(&taken).unwrap()),
        (Err(std::io::ErrorKind::AlreadyExists), "taken".to_owned())
    );
    super::remove_protected(&root).unwrap();
}

/// Contract (`remove_protected`, `vanished`): an entry whose removal another process began counts as removed. Windows
/// refuses each open of such an entry with `ERROR_ACCESS_DENIED`, until its remover closes its handle. Catches the
/// "Access is denied" of a removal or a sweep that met the private files of an operation while the flush of the admission
/// service removed them (CI on Windows, 2026-12-02). Oracle: Windows keeps the name of an empty directory whose delete
/// disposition a handle set without POSIX semantics, until that handle closes, and then deletes the directory.
#[cfg(windows)]
#[test]
#[expect(
    unsafe_code,
    reason = "sets the delete disposition of a handle, which std has no call for"
)]
fn an_entry_whose_removal_began_counts_as_removed() {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FileDispositionInfo, SetFileInformationByHandle,
    };
    let scratch = crate::scratch::Scratch::new("removal-began").unwrap();
    let dir = scratch.join("going");
    fs::create_dir(&dir).unwrap();
    let remover = fs::File::options()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&dir)
        .unwrap();
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the handle is open, and the record has the type and the size of its class.
    let set = unsafe {
        SetFileInformationByHandle(
            remover.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            u32::try_from(size_of::<FILE_DISPOSITION_INFO>()).unwrap(),
        )
    };
    assert_ne!(set, 0, "{}", std::io::Error::last_os_error());
    assert_eq!(
        fs::read_dir(&dir).map(|_| ()).map_err(|error| error.kind()),
        Err(ErrorKind::PermissionDenied)
    );
    assert_eq!(super::remove_protected(&dir).map_err(|error| error.kind()), Ok(()));
    drop(remover);
    assert!(!dir.try_exists().unwrap());
}

/// Contract (`remove_protected`, `vanished`): only an entry in removal or gone counts as removed. Each other refusal
/// stays an error of the removal: here the delete of the program of a process that runs (`STATUS_CANNOT_DELETE`).
/// Catches a classification that takes each refusal for a removal: the removal then passes over the program, and its
/// directory fails with another error. Oracle: Windows refuses the delete of the image of a running process. A test
/// with a DACL is no oracle here: an administrator with `SeBackupPrivilege` enabled lists past a denying ACE.
#[cfg(windows)]
#[test]
fn a_program_that_runs_stays_an_error_of_its_removal() {
    use std::process::{Command, Stdio};
    let scratch = crate::scratch::Scratch::new("running-program").unwrap();
    let dir = scratch.join("dir");
    fs::create_dir(&dir).unwrap();
    let program = dir.join("waitfor.exe");
    let system = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32");
    fs::copy(system.join("waitfor.exe"), &program).unwrap();
    let mut running = Command::new(&program)
        .args(["/t", "60", "subrosa-test-signal"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let removal = super::remove_protected(&dir).map_err(|error| error.kind());
    running.kill().unwrap();
    running.wait().unwrap();
    assert_eq!((removal, program.is_file()), (Err(ErrorKind::PermissionDenied), true));
}

/// Contract ([`super::grant`]): both of two grants of one directory at the same time succeed. Catches a call of Windows
/// that ends with error 122, because the entry of the other grant came between its two steps. A team compile then runs
/// locally. Each grant adds an entry of its own, so the two meet in almost each run. Oracle: no call fails, by hand.
#[cfg(windows)]
#[test]
fn a_grant_succeeds_beside_another_grant() {
    let dir = crate::scratch::Scratch::new("grants").unwrap();
    let grants =
        |first: u32| (first..first + 300).try_for_each(|name| super::grant_as(&dir, Path::new(&name.to_string())));
    std::thread::scope(|scope| {
        let other = scope.spawn(|| grants(300));
        grants(0).unwrap();
        other.join().unwrap().unwrap();
    });
}
