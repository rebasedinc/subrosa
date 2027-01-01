/// Contract: consumers share one verified provisional metadata copy with its original file name.
/// Corrupt copies fail verification and are replaced. A wrong offered digest gives no early release.
/// Catches private duplicate copies, unchecked cache hits, and publication before digest validation.
/// Oracle: the written cache-name contract, literal payloads, and the store verifier's exact corrupt path.
#[test]
fn consumers_share_verified_metadata_and_repair_corrupt_copies() {
    use super::{Store, claim};
    use crate::{
        digest::B3,
        format::claim::Metadata,
        sys::{fs, rt::Acquisition},
    };

    let root = crate::scratch::Scratch::new("store-metadata").unwrap();
    let store = Store::new(root.clone());
    std::fs::create_dir_all(root.join("out/aa")).unwrap();
    std::fs::write(root.join("out/aa/liba.rmeta"), b"metadata").unwrap();
    let invocation = B3::of(b"shared metadata");
    let row = Metadata {
        dir: "out/aa".to_owned(),
        name: "liba.rmeta".to_owned(),
        digest: B3::of(b"metadata"),
    };
    let mut key = b"sr-metadata-v1\0".to_vec();
    key.extend_from_slice(B3::of(b"metadata").as_bytes());
    key.extend_from_slice(b"liba.rmeta");
    let expected = format!("out/{}-metadata-v1", B3::of(&key).hex().digits(32));
    let copied = root.join(&expected).join("liba.rmeta");
    for round in 0..2 {
        let Acquisition::Ready(holder) = store.pipeline_claim(&invocation, true, None).unwrap() else {
            panic!("the first request holds the invocation");
        };
        holder.publisher().upgrade().unwrap().publish(&row).unwrap();
        for consumer in 0..2 {
            let operation = store.begin(&format!("consumer-{round}-{consumer}")).unwrap();
            let Acquisition::Ready(claim::Acquired::Offered(gate)) =
                store.pipeline_claim(&invocation, true, None).unwrap()
            else {
                panic!("a consumer receives the published metadata");
            };
            let (dir, offered) = claim::accept(&store, &operation, gate).unwrap().unwrap();
            assert_eq!((dir, offered.name), (expected.clone(), "liba.rmeta".to_owned()));
            assert_eq!(offered.digest, B3::of(b"metadata"));
            assert_eq!(std::fs::read(&copied).unwrap(), b"metadata");
            assert!(std::fs::metadata(&copied).unwrap().permissions().readonly());
            operation.end(&store, Vec::new(), true).unwrap();
        }
        drop(holder);
        if round == 0 {
            fs::remove_protected(&copied).unwrap();
            std::fs::write(&copied, b"corrupt").unwrap();
            assert_eq!(store.verify().unwrap_err().file, format!("{expected}/liba.rmeta"));
        }
    }
    let Acquisition::Ready(holder) = store.pipeline_claim(&invocation, true, None).unwrap() else {
        panic!("the next holder acquires the released invocation");
    };
    holder
        .publisher()
        .upgrade()
        .unwrap()
        .publish(&Metadata {
            digest: B3::of(b"other"),
            ..row
        })
        .unwrap();
    let operation = store.begin("wrong-digest").unwrap();
    let Acquisition::Ready(claim::Acquired::Offered(gate)) = store.pipeline_claim(&invocation, true, None).unwrap()
    else {
        panic!("a consumer receives the wrong digest candidate");
    };
    assert!(claim::accept(&store, &operation, gate).unwrap().is_none());
    assert_eq!(std::fs::read(&copied).unwrap(), b"metadata");
    let mut directories: Vec<_> = std::fs::read_dir(root.join("out"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    directories.sort();
    let mut expected_directories = vec!["aa".to_owned(), expected.strip_prefix("out/").unwrap().to_owned()];
    expected_directories.sort();
    assert_eq!(directories, expected_directories);
    operation.end(&store, Vec::new(), true).unwrap();
    drop(holder);
    fs::remove_protected(&root).unwrap();
}

/// Contract: directory tree digests encode entries by name. Each includes kind (file 0,
/// executable 1, symlink 2, directory 3), size, and digest. Symlinks and directories have size zero. Digests cover
/// file content, symlink targets, or subtrees. A mode bit other than execute changes nothing. Catches an executable
/// read as a file or a file as an executable, another order, and a mode that leaks into the digest. Oracle: the rules
/// of the store, written out here.
#[cfg(unix)]
#[test]
fn a_tree_digest_follows_its_format() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    use super::Store;
    use crate::digest::{B3, Domain, Encoder};
    let root = crate::scratch::Scratch::new("store-tree").unwrap();
    let dir = root.join("out/aa/x");
    fs::create_dir_all(dir.join("c")).unwrap();
    for (name, bytes, mode) in [("a", "x", 0o640), ("b", "yy", 0o755), ("c/d", "z", 0o600)] {
        fs::write(dir.join(name), bytes).unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(mode)).unwrap();
    }
    symlink("a", dir.join("e")).unwrap();
    let tree = |entries: &[(&str, u8, u64, B3)]| {
        let mut e = Encoder::new(Domain::Tree);
        e.count(entries.len());
        for (name, kind, size, digest) in entries {
            e.bytes(name.as_bytes());
            e.tag(*kind);
            e.u64(*size);
            e.digest(digest);
        }
        e.finish()
    };
    let c = tree(&[("d", 0, 1, B3::of(b"z"))]);
    let expected = tree(&[
        ("a", 0, 1, B3::of(b"x")),
        ("b", 1, 2, B3::of(b"yy")),
        ("c", 3, 0, c),
        ("e", 2, 0, B3::of(b"a")),
    ]);
    assert_eq!(Store::new(root.clone()).tree("out/aa/x").unwrap(), expected);
}

/// Contract (`sys::fs::protect`): at its seal, a compile output that shares its file with the incremental slot gets a
/// file of its own only where a later write can reach it through the slot. On Windows the names share one DACL and one
/// read-only attribute. rustc keeps a reused Mac object writable, so one clone of the Mac directory gives each of its
/// files a file of its own (`sys::fs::separate`). Elsewhere the output keeps its file, and both names are read-only.
/// Each output keeps its bytes and its time.
/// Catches a Windows output or a Mac object that shares its file with the writable slot, and a copy of each other work
/// product.
/// Oracle: the rule of each host, and the bytes and time of each file, by hand.
#[test]
fn a_sealed_work_product_shares_its_file_with_the_slot_only_where_no_write_reaches_it() {
    use super::Store;
    use crate::{digest::B3, sys::rt::Runtime};
    use std::{
        fs,
        time::{Duration, SystemTime},
    };

    let scratch = crate::scratch::Scratch::new("sealed-work-products").unwrap();
    let store = Store::new(scratch.join("store"));
    let operation = store.begin("compile").unwrap();
    let dir = store.create_out(&B3::of(b"compile"), false).unwrap();
    let output = store.path(&dir);
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(123_456_789);
    let files = [("cached.o", "app.rcgu.o"), ("metadata.rmeta", "libapp.rmeta")];
    for (work, name) in files {
        let cache = scratch.join(work);
        let mut file = fs::File::create_new(&cache).unwrap();
        std::io::Write::write_all(&mut file, name.as_bytes()).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(time)).unwrap();
        drop(file);
        fs::hard_link(cache, output.join(name)).unwrap();
    }
    Runtime::new().unwrap().run(async |context| {
        operation
            .seal(
                &store,
                &dir,
                (context.tokens(), context.buffers()),
                (None, None),
                (false, None),
            )
            .unwrap();
    });
    // Each output, by name: whether it shares its file with the slot, and whether the slot name is read-only.
    let mut seen = Vec::new();
    for (work, name) in files {
        let (cached, published) = (scratch.join(work), output.join(name));
        let sealed = fs::metadata(&published).unwrap();
        assert_eq!(
            (
                sealed.permissions().readonly(),
                sealed.modified().unwrap(),
                fs::read(&published).unwrap()
            ),
            (true, time, name.as_bytes().to_vec())
        );
        let slot = fs::metadata(&cached).unwrap().permissions().readonly();
        seen.push((name, crate::sys::fs::same(&published, &cached), slot));
    }
    let own = cfg!(windows) || cfg!(target_os = "macos");
    assert_eq!(seen, [("app.rcgu.o", !own, !own), ("libapp.rmeta", !own, !own)]);
}

/// Contract (`sys::fs::protect`, `sys::fs::separate_names`): a released output keeps its name and its file through the
/// seal of its directory, also when rustc linked it into its incremental slot after the release. On Windows the slot
/// name gets a writable file of its own, which the next take keeps. Elsewhere both names keep the one read-only file. Catches a seal that renames a copy over the
/// released name, which gave a consumer that started then "extern location ... does not exist" on Windows (1 of 48
/// runs of `checks::member_compiles_retain_the_exact_unused_aliases_of_each_unit` under `sr test`). Also catches a
/// read-only slot copy, which the next take copies again. Oracle: the identity of each file, from a handle opened before
/// the seal, and the attribute and the bytes of the slot name, by hand.
#[test]
fn a_released_output_keeps_its_file_when_its_slot_links_it_before_the_seal() {
    use super::Store;
    use crate::{digest::B3, sys::rt::Runtime};
    use std::fs;

    let scratch = crate::scratch::Scratch::new("released-output").unwrap();
    let store = Store::new(scratch.join("store"));
    let operation = store.begin("compile").unwrap();
    let dir = store.create_out(&B3::of(b"compile"), false).unwrap();
    let released = store.path(&dir).join("libapp.rmeta");
    fs::write(&released, b"metadata").unwrap();
    // The release protects the metadata, and a consumer opens it.
    crate::sys::fs::protect(&released, &fs::metadata(&released).unwrap(), false).unwrap();
    let consumer = fs::File::open(&released).unwrap();
    // rustc saves its work product: a second name of the released file in its slot.
    let slot = scratch.join("slot.rmeta");
    fs::hard_link(&released, &slot).unwrap();
    let known = ("libapp.rmeta".to_owned(), B3::of(b"metadata"));
    Runtime::new().unwrap().run(async |context| {
        operation
            .seal(
                &store,
                &dir,
                (context.tokens(), context.buffers()),
                (Some(&known), None),
                (false, None),
            )
            .unwrap();
    });
    assert_eq!(
        (
            crate::sys::fs::names(&released, &consumer),
            crate::sys::fs::same(&released, &slot),
            fs::metadata(&slot).unwrap().permissions().readonly(),
            fs::read(&slot).unwrap()
        ),
        (true, !cfg!(windows), !cfg!(windows), b"metadata".to_vec())
    );
}

/// A reused object still names its first split debug file after an edit on stable Rust.
/// The session of the next compile, and the copy of another worktree, keep that file. A copy of it would cost each edit
/// a write for each unit. Publishing must keep the original link, also beside a new file of equal bytes.
/// Otherwise collection can strand a live executable without debug information.
#[cfg(unix)]
#[test]
fn a_reused_split_debug_file_keeps_its_first_name_while_a_later_output_holds_it() {
    use super::Store;
    use crate::{digest::B3, sys::rt::Runtime};
    use std::{fs, path::Path};

    let scratch = crate::scratch::Scratch::new("split-reuse").unwrap();
    let store = Store::new(scratch.join("store"));
    let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let names = ["crate.unit.first.rcgu.dwo", "crate.unit.later.rcgu.dwo"];
    let split = store.root().join(super::SPLITS).join("unit-build");
    let original = split.join(names[0]);
    // A final link names large files by the action key. Only the debug bytes identify a match.
    let bytes = vec![42; 1_048_577];
    let [(first, _), (later, state)] = names.map(|name| {
        let key = B3::of(name.as_bytes());
        let dir = store.create_out(&key, false).unwrap();
        let out = store.path(&dir);
        let slot = operation
            .slot(
                store.clone(),
                (Path::new("work/unit"), "build", super::SlotStart::Local),
                (Some(&dir), true),
                &[],
                Default::default(),
                None,
            )
            .unwrap();
        let cached = slot.state.join("session/unit.dwo");
        if name == names[0] {
            fs::create_dir_all(slot.state.join("session")).unwrap();
            fs::write(&cached, &bytes).unwrap();
        } else {
            assert_eq!(fs::read(&cached).unwrap(), bytes);
            assert!(crate::sys::fs::same(&cached, &original));
            assert!(fs::metadata(&cached).unwrap().permissions().readonly());
            fs::write(out.join("crate.equal.later.rcgu.dwo"), &bytes).unwrap();
        }
        fs::hard_link(&cached, out.join(name)).unwrap();
        let changed = name.replace("unit", "other");
        fs::write(out.join(&changed), name).unwrap();
        Runtime::new().unwrap().run(async |context| {
            operation
                .seal(
                    &store,
                    &dir,
                    (context.tokens(), context.buffers()),
                    (None, Some(&key)),
                    (false, Some(&slot)),
                )
                .unwrap();
        });
        operation.complete_slot(&slot, None).unwrap();
        assert_eq!(fs::read_to_string(split.join(changed)).unwrap(), name);
        assert!(crate::sys::fs::same(&out.join(name), &original));
        assert!(crate::sys::fs::same(&slot.dir.join("session/unit.dwo"), &original));
        (out, slot.dir.clone())
    });
    let mut pins: Vec<_> = (fs::read_dir(state.join(".subrosa-names")).unwrap())
        .map(|pin| pin.unwrap().file_name().into_string().unwrap())
        .collect();
    pins.sort_unstable();
    assert_eq!(
        pins,
        ["crate.equal.later.rcgu.dwo", "crate.other.later.rcgu.dwo", names[0]]
    );
    let peer = operation
        .slot(
            store,
            (Path::new("peer/unit"), "build", super::SlotStart::Seed),
            (None, true),
            &[],
            Default::default(),
            None,
        )
        .unwrap();
    assert!(crate::sys::fs::same(&peer.state.join("session/unit.dwo"), &original));
    drop(peer);
    crate::sys::fs::remove_protected(&first).unwrap();
    crate::sys::fs::remove_protected(&state).unwrap();
    assert_eq!(fs::read(&original).unwrap(), bytes);
    assert!(crate::sys::fs::same(&original, &later.join(names[1])));
    assert!(!split.join(names[1]).exists());
}

/// Contract: operation completion flushes every written file, including files briefly held
/// by other handles. Scanners hold new files. Ended processes can hold their programs. Catches a flush that fails at
/// once with a sharing violation (SR5002, `os error 32`), as a loaded Windows gate did. Oracle: Windows refuses an
/// open for write while another handle shares only reads (`ERROR_SHARING_VIOLATION`), which the test checks first.
/// The holder lets go after 200 ms, inside the 2 s that the flush waits. A permanent conflict retains its pending
/// mark. Catches an end that omits its flush or removes its mark early. A directory at a file path fails without an
/// attribute change. Catches recovery for an unrelated access error.
#[cfg(windows)]
#[test]
fn an_operation_ends_while_another_handle_holds_its_file_for_a_moment() {
    use std::{fs, os::windows::fs::OpenOptionsExt, thread, time::Duration};

    use windows_sys::Win32::{Foundation::ERROR_SHARING_VIOLATION, Storage::FileSystem::FILE_SHARE_READ};

    use super::Store;
    let root = crate::scratch::Scratch::new("store-held").unwrap();
    let store = Store::new(root.clone());
    let operation = store.begin("held").unwrap();
    let file = root.join("held");
    fs::write(&file, "x").unwrap();
    let holder = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&file)
        .unwrap();
    let refused = fs::File::options().write(true).open(&file).unwrap_err();
    assert_eq!(refused.raw_os_error(), i32::try_from(ERROR_SHARING_VIOLATION).ok());
    let holding = thread::spawn(move || {
        thread::sleep(Duration::from_millis(200));
        drop(holder);
    });
    operation.end(&store, vec![file], true).unwrap();
    holding.join().unwrap();
    let operation = store.begin("held-forever").unwrap();
    let holder = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(root.join("held"))
        .unwrap();
    let error = operation.end(&store, vec![root.join("held")], true).unwrap_err();
    assert!(error.to_string().ends_with("(os error 32)"), "{error}");
    assert!(root.join("tmp/held-forever/operation.lock").is_file());
    drop(holder);
    let operation = store.begin("not-a-file").unwrap();
    let directory = root.join("directory");
    fs::create_dir(&directory).unwrap();
    let refused = fs::File::options().write(true).open(&directory).unwrap_err();
    assert_eq!(refused.raw_os_error(), Some(5));
    assert!(!fs::metadata(&directory).unwrap().permissions().readonly());
    let error = operation.end(&store, vec![directory.clone()], true).unwrap_err();
    assert!(error.to_string().ends_with("(os error 5)"), "{error}");
    assert!(!fs::metadata(&directory).unwrap().permissions().readonly());
}

/// Contract: Windows flushes each output at its seal, before publication, whatever its kind,
/// and gives none to the background flush. A reader that shares no write access and holds a file at the seal fails the
/// seal, after the wait for a held file. Catches a seal that gives a published output to a later writer, whose write
/// handle made the `link.exe` of a peer fail with LNK1104. Oracle: Windows reports 32 for a refused writer. Each file
/// ends read-only, and the image still runs.
#[cfg(windows)]
#[test]
fn windows_outputs_are_durable_before_they_are_published() {
    use super::Store;
    use crate::{digest::B3, sys::rt::Runtime};
    use std::{fs, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::{Foundation::ERROR_SHARING_VIOLATION, Storage::FileSystem::FILE_SHARE_READ};

    let root = crate::scratch::Scratch::new("store-images").unwrap();
    let store = Store::new(root.clone());
    let operation = store.begin("images").unwrap();
    let dir = store.create_out(&B3::of(b"images"), false).unwrap();
    let output = store.path(&dir);
    fs::create_dir(output.join("nested")).unwrap();
    let cmd = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join("cmd.exe");
    for name in ["nested/image.payload", "program.exe"] {
        fs::copy(&cmd, output.join(name)).unwrap();
    }
    for (name, bytes) in [
        ("empty", b"".as_slice()),
        ("one", b"M"),
        ("library.rlib", b"!<arch>\n"),
        ("known.rmeta", b"data"),
    ] {
        fs::write(output.join(name), bytes).unwrap();
    }
    let known = ("known.rmeta".to_owned(), B3::of(b"data"));
    let library = output.join("library.rlib");
    let held = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&library)
        .unwrap();
    let refused = fs::File::options().write(true).open(&library).unwrap_err();
    assert_eq!(refused.raw_os_error(), i32::try_from(ERROR_SHARING_VIOLATION).ok());
    let sealed = Runtime::new().unwrap().run(async |context| {
        let admission = (context.tokens(), context.buffers());
        let error = operation
            .seal(&store, &dir, admission, (Some(&known), None), (false, None))
            .unwrap_err();
        assert!(error.to_string().ends_with("(os error 32)"), "{error}");
        drop(held);
        operation
            .seal(&store, &dir, admission, (Some(&known), None), (false, None))
            .unwrap()
    });
    assert_eq!(sealed.written, Vec::<std::path::PathBuf>::new());
    for name in [
        "empty",
        "known.rmeta",
        "library.rlib",
        "one",
        "nested/image.payload",
        "program.exe",
    ] {
        assert!(fs::metadata(output.join(name)).unwrap().permissions().readonly());
    }
    let ran = std::process::Command::new(output.join("program.exe"))
        .args(["/d", "/c", "exit", "23"])
        .output()
        .unwrap();
    assert_eq!(
        (ran.status.code(), ran.stdout, ran.stderr),
        (Some(23), Vec::new(), Vec::new())
    );
    operation.end(&store, sealed.written, true).unwrap();
}

/// Sealing a linked compiler object preserves metadata that a consumer already opened.
/// Replacing the whole directory gives a later consumer a different metadata inode.
/// The open descriptor supplies the metadata inode. The compressed library must retain its short final block.
#[cfg(target_os = "macos")]
#[test]
fn a_seal_preserves_the_inode_of_released_metadata() {
    use crate::{digest::B3, sys::rt::Runtime};
    use std::{fs, os::unix::fs::MetadataExt};

    let scratch = crate::scratch::Scratch::new("released-inode").unwrap();
    let store = super::Store::new(scratch.join("store"));
    let operation = store.begin("producer").unwrap();
    let dir = store.create_out(&B3::of(b"compile"), false).unwrap();
    let out = store.path(&dir);
    let metadata = out.join("liba.rmeta");
    let mut bytes = vec![0x35; 128 * 1024];
    bytes.extend_from_slice(b"end");
    fs::write(&metadata, &bytes).unwrap();
    let reader = fs::File::open(&metadata).unwrap();
    let library = out.join("liba.rlib");
    fs::write(&library, &bytes).unwrap();
    let uncompressed = fs::metadata(&library).unwrap().blocks();
    let slot = scratch.join("writable.o");
    fs::write(&slot, b"object").unwrap();
    fs::hard_link(&slot, out.join("a.o")).unwrap();
    let known = ("liba.rmeta".to_owned(), B3::of(&bytes));
    Runtime::new().unwrap().run(async |context| {
        let admission = (context.tokens(), context.buffers());
        operation
            .seal(&store, &dir, admission, (Some(&known), None), (false, None))
            .unwrap();
    });
    assert_eq!(fs::metadata(&metadata).unwrap().ino(), reader.metadata().unwrap().ino());
    assert!(fs::metadata(&library).unwrap().blocks() < uncompressed);
    assert_eq!(fs::read(&library).unwrap(), bytes);
    fs::write(&slot, b"new").unwrap();
    assert_eq!(fs::read(out.join("a.o")).unwrap(), b"object");
}

/// Contract: the seal of a final link names each file of more than one leaf, and each
/// object file, by its action key, its name, and its size, not by its bytes. It hashes each other file. The seal gives
/// each file that it did not flush to the flush of its operation: each, except on Windows, which flushes each at its
/// seal. Catches a named digest for another file of one leaf or less, a seal that reads the bytes of an object, and a
/// seal that gives the flush no file. Oracle: the seal rule of the store, with
/// a leaf of 1 MiB. Two directories hold the same names and sizes with other bytes, so only a named file keeps its
/// digest.
#[test]
fn a_final_link_names_each_object_and_each_file_of_more_than_one_leaf() {
    use std::fs;

    use super::Store;
    use crate::{
        digest::{B3, LEAF},
        sys::rt::Runtime,
    };
    let root = crate::scratch::Scratch::new("store-named").unwrap();
    let store = Store::new(root.clone());
    let operation = store.begin("named").unwrap();
    let (key, leaf) = (B3::of(b"link"), usize::try_from(LEAF).unwrap());
    let mut named = Vec::new();
    for fill in *b"ab" {
        let dir = store.create_out(&B3::of(&[fill]), false).unwrap();
        let output = store.path(&dir);
        let files = [
            ("large", vec![fill; leaf + 1]),
            ("leaf", vec![fill; leaf]),
            ("small", vec![fill]),
            ("small.o", vec![fill]),
        ];
        for (name, bytes) in &files {
            fs::write(output.join(name), bytes).unwrap();
        }
        let sealed = Runtime::new().unwrap().run(async |context| {
            let admission = (context.tokens(), context.buffers());
            operation
                .seal(&store, &dir, admission, (None, Some(&key)), (false, None))
                .unwrap()
        });
        let hashed: Vec<(&str, bool)> = (sealed.files.iter().zip(&files))
            .map(|((name, digest), (_, bytes))| (name.as_str(), *digest == B3::of(bytes)))
            .collect();
        assert_eq!(
            hashed,
            [("large", false), ("leaf", true), ("small", true), ("small.o", false)]
        );
        named.push([sealed.files[0].1, sealed.files[3].1]);
        let unflushed = files.map(|(name, _)| output.join(name)).to_vec();
        assert_eq!(sealed.written, if cfg!(windows) { Vec::new() } else { unflushed });
    }
    assert_eq!(named[0], named[1]);
    drop(operation);
}

/// A native debug name continues to serve its first file. A second producer cannot publish different bytes there.
/// The two inputs contain different bytes. A replacement would change the file opened by a debugger after the
/// first publication.
#[test]
fn a_split_debug_name_collision_preserves_the_published_file() {
    use std::{fs, io::ErrorKind};

    let scratch = crate::scratch::Scratch::new("split-collision").unwrap();
    let split = scratch.join("debug");
    let name = "crate.unit.session.rcgu.dwo";
    let mut written = Vec::new();
    let [first, second] = ["first", "second"].map(|value| {
        let file = scratch.join(value);
        fs::write(&file, value).unwrap();
        file
    });
    super::keep_split(&split, &first, name.as_ref(), &mut written).unwrap();
    assert_eq!(written, [split.join(name)]);
    assert_eq!(
        super::keep_split(&split, &second, name.as_ref(), &mut written)
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(split.join(name)).unwrap(), b"first");
}

/// Two compiles can publish debug files into a new directory at once.
/// Neither publisher can replace the directory and lose the other file.
#[test]
fn simultaneous_split_debug_publications_keep_both_outputs() {
    use std::{fs, thread};

    let scratch = crate::scratch::Scratch::new("split-publish").unwrap();
    let split = scratch.join("debug");
    let outputs = ["first", "second"].map(|session| {
        let name = format!("crate.unit.{session}.rcgu.dwo");
        let file = scratch.join(&name);
        fs::write(&file, session).unwrap();
        (file, name)
    });
    let publish = |i: usize| {
        let (file, name) = &outputs[i];
        let mut written = Vec::new();
        super::keep_split(&split, file, name.as_ref(), &mut written).unwrap();
        assert_eq!(written, [split.join(name)]);
    };
    thread::scope(|threads| {
        threads.spawn(|| publish(0));
        publish(1);
    });
    for ((_, name), bytes) in outputs.iter().zip([b"first".as_slice(), b"second"]) {
        assert_eq!(fs::read(split.join(name)).unwrap(), bytes);
    }
}

/// Contract: the store empties a slot whose last operation it does not trust, and a slot that
/// it cannot empty is no slot. An error names the path that failed, with the error of the host. Catches a slot that
/// keeps the state of an untrusted operation, and an error that names a parent that the store tried to create in its
/// place. Oracle: the host refuses each directory operation on a regular file with `ENOTDIR` (error 20 on Linux and
/// macOS).
#[cfg(unix)]
#[test]
fn a_slot_that_cannot_be_emptied_is_no_slot() {
    use std::{fs, io::ErrorKind, path::Path};

    use super::Store;
    let root = crate::scratch::Scratch::new("store-slot").unwrap();
    let store = Store::new(root.clone());
    let operation = store.begin("slot").unwrap();
    let area = root.join("incr-v1");
    fs::create_dir_all(area.join("ws")).unwrap();
    // A file where the state of the slot belongs, and a file where the slots of a workspace belong.
    fs::write(area.join("ws/unit-build"), "").unwrap();
    fs::write(area.join("lone"), "").unwrap();
    for (unit, failed) in [("ws/unit", "ws/unit-build"), ("lone/unit", "lone/unit-build.lock")] {
        let error = operation
            .slot(
                store.clone(),
                (Path::new(unit), "build", super::SlotStart::Local),
                (None, false),
                &[],
                Default::default(),
                None,
            )
            .unwrap_err();
        let message = format!("{}: Not a directory (os error 20)", area.join(failed).display());
        assert_eq!((error.kind(), error.to_string()), (ErrorKind::NotADirectory, message));
    }
    drop(operation);
}

/// A dependency edit must leave other libraries and their metadata links intact.
/// Replacing the directory changes their file stamps and invalidates other readers' observations.
/// A missing link and a stale link simulate an interrupted repair.
#[cfg(unix)]
#[test]
fn a_slot_repairs_only_changed_library_links() {
    use std::{fs, os::unix::fs::MetadataExt as _, path::Path};

    let root = crate::scratch::Scratch::new("slot-links").unwrap();
    let store = super::Store::new(root.join("store"));
    let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let unit = (Path::new("work/app"), "build", super::SlotStart::Local);
    let take = |files: &[_]| {
        op.slot(store.clone(), unit, (None, false), files, Default::default(), None)
            .unwrap()
    };
    let mut files = ["a.rlib", "a.rmeta", "b.rlib", "b.rmeta"].map(|name| root.join(name));
    for file in &files {
        fs::write(file, "original").unwrap();
    }
    let dir = take(&files).libraries.take().unwrap();
    let metadata = dir.join("a.rmeta");
    let original = fs::symlink_metadata(&metadata).unwrap().ino();
    let stamp = || crate::sys::fs::Metadata::of(&fs::symlink_metadata(dir.join("a.rlib")).unwrap()).tuple;
    let before = stamp();
    fs::remove_file(dir.join("b.rmeta")).unwrap();
    std::os::unix::fs::symlink(&root, dir.join("stale")).unwrap();
    fs::create_dir(root.join("next")).unwrap();
    for file in &mut files[2..] {
        *file = root.join("next").join(file.file_name().unwrap());
        fs::write(file, "changed").unwrap();
    }
    let repaired = take(&files);
    assert_eq!(repaired.libraries.as_ref(), Some(&dir));
    assert_eq!(fs::read_link(dir.join("b.rmeta")).unwrap(), files[3]);
    let library = dir.join("b.rlib");
    assert!(fs::symlink_metadata(&library).unwrap().is_file() && crate::sys::fs::same(&files[2], &library));
    assert!(!dir.join("stale").try_exists().unwrap());
    assert_eq!(fs::symlink_metadata(metadata).unwrap().ino(), original);
    assert_eq!(stamp(), before);
}

/// A compiler can reuse a slot from an older installation without changing a sealed work product.
/// Older installations kept another name for the same file in the slot.
/// The fixture supplies hard-linked metadata from an old slot. Restoring it must leave the sealed file's
/// contents and permissions intact. A failed fresh compile must not copy that metadata into its empty directory.
/// The next compile must see the replacement in the private slot.
#[test]
fn a_restored_slot_detaches_a_published_work_product() {
    use super::{Budgets, Store};
    use std::{fs, path::Path};

    let scratch = crate::scratch::Scratch::new("linked-slot").unwrap();
    let store = Store::new(scratch.join("store"));
    let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let take = |start| {
        op.slot(
            store.clone(),
            (Path::new("work/unit"), "check", start),
            (None, false),
            &[],
            Budgets {
                size: Some(1024),
                free: Some(0),
            },
            None,
        )
        .unwrap()
    };
    let writer = take(super::SlotStart::Local);
    fs::create_dir_all(&writer.state).unwrap();
    let cache = writer.state.join("metadata.rmeta");
    fs::write(&cache, b"previous metadata").unwrap();
    let sealed = scratch.join("libunit.rmeta");
    fs::hard_link(&cache, &sealed).unwrap();
    let mut permissions = fs::metadata(&sealed).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&sealed, permissions).unwrap();
    // Windows can also leave read-only metadata with just its private name after the output seal replaces its link.
    #[cfg(windows)]
    {
        let private = writer.state.join("prior.rmeta");
        fs::copy(&sealed, &private).unwrap();
        assert!(fs::metadata(private).unwrap().permissions().readonly());
    }
    op.complete_slot(&writer, None).unwrap();
    drop(writer);

    let fresh = take(super::SlotStart::Fresh);
    assert!(!fresh.state.join("metadata.rmeta").try_exists().unwrap());
    assert_eq!(
        crate::sys::fs::links(&sealed, &fs::metadata(&sealed).unwrap()).unwrap(),
        2
    );
    fs::create_dir_all(&fresh.state).unwrap();
    fs::write(fresh.state.join("metadata.rmeta"), b"failed").unwrap();
    drop(fresh);

    let restored = take(super::SlotStart::Local);
    let cache = restored.state.join("metadata.rmeta");
    assert_eq!(fs::read(&cache).unwrap(), b"previous metadata");
    let metadata = fs::metadata(&sealed).unwrap();
    assert_eq!(crate::sys::fs::links(&sealed, &metadata).unwrap(), 1);
    fs::write(cache, b"next metadata").unwrap();
    #[cfg(windows)]
    {
        let private = restored.state.join("prior.rmeta");
        assert_eq!(fs::read(&private).unwrap(), b"previous metadata");
        fs::write(private, b"next metadata").unwrap();
    }
    assert_eq!(fs::read(&sealed).unwrap(), b"previous metadata");
    assert!(fs::metadata(sealed).unwrap().permissions().readonly());
    op.complete_slot(&restored, None).unwrap();
    drop(restored);
    assert_eq!(
        fs::read(take(super::SlotStart::Local).state.join("metadata.rmeta")).unwrap(),
        b"next metadata"
    );
}

/// A new worktree can copy a sealed compiler snapshot while its producer builds the next unit.
/// Waiting for the whole command would force another full compile. The copy must leave the producer's files intact.
/// A compile that drops its slot without publishing supplies no seed, even when its operation ends normally.
/// A publishing compile whose operation aborts supplies no seed either.
/// Oracle: the completed slot contains `finished`. The more recent slots contain `tentative` and `aborted`.
#[test]
fn a_seed_comes_from_a_completed_compile() {
    use std::{
        fs,
        path::Path,
        time::{Duration, Instant},
    };

    use super::Store;
    let root = crate::scratch::Scratch::new("store-seed").unwrap();
    let store = Store::new(root.clone());
    let slot = |operation: &super::Operation, unit: &str, start| {
        operation
            .slot(
                store.clone(),
                (Path::new(unit), "check", start),
                (None, false),
                &[],
                Default::default(),
                None,
            )
            .unwrap()
    };
    let finish = |operation: super::Operation| {
        let mark = root.join("tmp").join(operation.id());
        operation.end(&store, Vec::new(), true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while mark.exists() {
            assert!(Instant::now() < deadline, "the completed operation still has its mark");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let finished_id = crate::sys::fs::operation_id();
    let finished = store.begin(&finished_id).unwrap();
    let earlier = slot(&finished, "earlier/unit", super::SlotStart::Local);
    fs::create_dir_all(&earlier.state).unwrap();
    fs::write(earlier.state.join("cache"), b"finished").unwrap();
    finished.complete_slot(&earlier, None).unwrap();
    drop(earlier);
    let peer = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let copy = slot(&peer, "peer/unit", super::SlotStart::Seed);
    assert_eq!(fs::read(copy.state.join("cache")).unwrap(), b"finished");
    fs::write(copy.state.join("cache"), b"changed").unwrap();
    assert_eq!(
        fs::read(root.join("incr-v1/earlier/unit-check/cache")).unwrap(),
        b"finished"
    );
    drop((copy, peer));
    finish(finished);

    let pending_id = crate::sys::fs::operation_id();
    let pending = store.begin(&pending_id).unwrap();
    let latest = slot(&pending, "later/unit", super::SlotStart::Local);
    fs::create_dir_all(&latest.state).unwrap();
    fs::write(latest.state.join("cache"), b"tentative").unwrap();
    drop(latest);
    finish(pending);

    let aborted = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let discarded = slot(&aborted, "aborted/unit", super::SlotStart::Local);
    fs::create_dir_all(&discarded.state).unwrap();
    fs::write(discarded.state.join("cache"), b"aborted").unwrap();
    aborted.complete_slot(&discarded, None).unwrap();
    drop((discarded, aborted));

    let reader = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let seal = crate::sys::fs::Lock::shared(&root.join("incr-v1/earlier/unit-check.lock")).unwrap();
    let private = slot(&reader, "reader/unit", super::SlotStart::Seed);
    assert_eq!(fs::read(private.state.join("cache")).unwrap(), b"finished");
    fs::write(private.state.join("cache"), b"reader").unwrap();
    assert_eq!(
        fs::read(root.join("incr-v1/earlier/unit-check/cache")).unwrap(),
        b"finished"
    );
    drop((seal, private, reader));
}

/// Contract: the pending mark of an operation keeps its lock until the flush process ends.
/// So a reader of a later boot finds a mark with a free lock when that process died, and verifies each record of the
/// operation. The mark also holds `ended`, so a sweep waits for no flush. The flush takes each file of a tree that the
/// process published after the begin of the operation (`Store::published`). Catches an end that removes the
/// lock before the flush, or that gives the lock back before the flush, and an end that leaves out a published tree,
/// which a crash can then cut with no mark to show it. Oracle: a FIFO holds the flush process in its
/// `open` until the test opens the write end, as POSIX defines for a FIFO with no writer. The lock of std on a new
/// handle of the lock fails while a process holds the lock.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_pending_mark_keeps_its_lock_until_the_flush_ends() {
    use std::{fs, os::unix::fs::OpenOptionsExt, process::Command, time::Duration};

    use super::Store;
    let root = crate::scratch::Scratch::new("store-mark").unwrap();
    let store = Store::new(root.clone());
    let operation = store.begin("mark").unwrap();
    let (fifo, mark) = (root.join("fifo"), root.join("tmp/mark"));
    assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
    fs::write(mark.join("written"), "").unwrap();
    store.published(vec![fifo.clone()]);
    operation.end(&store, Vec::new(), true).unwrap();
    let mut kept: Vec<String> = (fs::read_dir(&mark).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    kept.sort();
    let busy = fs::File::open(mark.join("operation.lock")).unwrap().try_lock();
    // The write end lets the flush go on, also when the checks above fail. With no reader yet, the open fails at once.
    let mut write = fs::OpenOptions::new();
    write.write(true).custom_flags(libc::O_NONBLOCK);
    let mut writer = None;
    for _ in 0..1000 {
        writer = write.open(&fifo).ok();
        if writer.is_some() || !mark.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    for _ in 0..1000 {
        if !mark.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(writer);
    assert_eq!(kept, ["ended", "operation.lock"]);
    assert!(
        matches!(busy, Err(fs::TryLockError::WouldBlock)),
        "the flush does not hold the lock: {busy:?}"
    );
    assert!(!mark.exists(), "the flush ends and removes the mark");
}

/// A compiler object can contain its output path before a table of byte offsets.
/// A collision must keep that path as long as the first one, or a later build must compile the file again.
#[test]
fn a_taken_output_name_keeps_the_width_of_a_path_in_an_object() {
    use crate::{digest::B3, store::Store};

    let root = crate::scratch::Scratch::new("output-width").unwrap();
    let store = Store::new(root.join("store"));
    let prediction = B3::from_bytes([0xab; 32]);
    let first = store.create_out(&prediction, true).unwrap();
    assert_eq!(first, "out/abababababababababababababababab");
    for suffix in 1..=10 {
        let next = store.create_out(&prediction, true).unwrap();
        assert_eq!(next.len(), first.len(), "{next}");
        assert!(next.ends_with(&format!("-{suffix}")), "{next}");
    }
}

/// Contract: an output directory takes a free name while another process removes the name
/// of its prediction, as a failed holder does after its claim goes. Catches a Windows refusal of a name
/// in removal, which failed the next holder with a store error. Oracle: a second thread creates and removes the
/// predicted name in a loop, and no creation fails.
#[cfg(windows)]
#[test]
fn an_output_directory_takes_a_free_name_beside_a_removal() {
    use super::{NAME, Store};
    use crate::digest::B3;
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = crate::scratch::Scratch::new("store-removal").unwrap();
    let store = Store::new(root.clone());
    let prediction = B3::of(b"removed");
    let predicted = format!("out/{}", prediction.hex().digits(NAME));
    std::fs::create_dir_all(root.join("out")).unwrap();
    let ended = AtomicBool::new(false);
    let failed = std::thread::scope(|scope| {
        scope.spawn(|| {
            while !ended.load(Ordering::Relaxed) {
                drop(std::fs::create_dir(store.path(&predicted)));
                drop(std::fs::remove_dir(store.path(&predicted)));
            }
        });
        let mut failed = Vec::new();
        for _ in 0..5000 {
            match store.create_out(&prediction, false) {
                Ok(dir) if dir != predicted => drop(std::fs::remove_dir(store.path(&dir))),
                Ok(_) => {}
                Err(error) => failed.push(error.to_string()),
            }
        }
        ended.store(true, Ordering::Relaxed);
        failed
    });
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(failed, Vec::<String>::new());
}

/// Contract: a close finds a sweep due once a day passed since the count of the growth
/// record started, when the record holds bytes. So each day of use measures its working set. Catches a sweep that only
/// the budget starts, and one that a record of no bytes starts. Oracle: a store whose last sweep left no bytes and
/// measured a working set that no growth passes.
#[test]
fn a_day_of_growth_makes_a_sweep_due() {
    use super::{Budgets, Store, gc::Growth};
    let dir = crate::scratch::Scratch::new("growth").unwrap();
    let store = Store::new(dir.join("store"));
    store
        .change_sweep(|sweep| {
            sweep.time = 1;
            sweep.working = u64::MAX / 4;
        })
        .unwrap();
    let day = 86_400_000_000_000;
    let now = 10 * day;
    let budgets = Budgets {
        size: Some(u64::MAX),
        free: None,
    };
    let due = |since, written| {
        store
            .due(
                store.swept().as_ref(),
                (budgets, 0),
                0,
                Growth {
                    since,
                    written,
                    ..Growth::default()
                },
                now,
            )
            .unwrap()
    };
    assert_eq!(
        [due(now - day + 1, 1), due(now - day - 1, 1), due(now - day - 1, 0)],
        [false, true, false]
    );
}

/// Contract: a growth record that does not read, damaged or of another format, gives no command an error. Its account
/// holds the most bytes, so a sweep is due, and the sweep measures the store and writes a sound record. Catches a
/// reader that fails each write, take, and sweep of a store with such a record, and a measured generation that repeats
/// one that the charge of a slot can hold. Oracle: format 13.1 by hand, which builds before 2026-11-27 wrote: the
/// varints `since` and `written`, in the frame of the store.
#[test]
fn a_growth_record_that_does_not_read_is_measured_again() {
    use super::{Budgets, Roots, Store, gc::Growth};
    let dir = crate::scratch::Scratch::new("lost-growth").unwrap();
    let store = Store::new(dir.join("store"));
    store.change_sweep(|sweep| sweep.time = 1).unwrap();
    let body = [2, 3];
    let frame = [&b"sr-store\x0d\x01"[..], &body, crate::digest::B3::of(&body).as_bytes()].concat();
    std::fs::write(store.gc("written"), frame).unwrap();
    let now = crate::sys::fs::nanos(std::time::SystemTime::now()).unsigned_abs();
    let growth = store
        .change_growth(now, |growth| growth.written = growth.written.saturating_add(5))
        .unwrap();
    assert_eq!(
        growth,
        Growth {
            since: now,
            ..Growth::LOST
        }
    );
    let budgets = Budgets {
        size: Some(1 << 30),
        free: None,
    };
    assert!(
        store
            .due(store.swept().as_ref(), (budgets, 1 << 40), 1 << 40, growth, now)
            .unwrap()
    );
    store.sweep(&Roots::default(), |_, _| u64::MAX, false, None).unwrap();
    let measured = store.growth().unwrap();
    assert_eq!(measured.written, 0);
    assert!(measured.generation >= now, "{}", measured.generation);
}

/// Contract: `sr store verify` checks each record of the store, and the temporary file that a
/// killed writer left is no record. `sys::fs::write_whole` writes a record or a note through `<name>.<pid>.<count>`,
/// then a rename, so a kill can leave that file with a part of its bytes beside the records. Catches a verify that
/// reads it as a record, so that SR5021 names it until something removes it. Oracle: the kill of a build inside the
/// write of a digest note (`a_build_killed_at_each_moment_recovers`, case 5, 2026-11-15), and a damaged note beside it,
/// which still fails.
#[test]
fn the_temporary_file_of_a_killed_writer_is_no_record() {
    use super::Store;
    let dir = crate::scratch::Scratch::new("killed-writer").unwrap();
    let store = Store::new(dir.join("store"));
    let notes = dir.join("store").join(crate::sys::fs::DIGEST_NOTES);
    std::fs::create_dir_all(&notes).unwrap();
    let name = "975f011b819118be16cac83c602bcd85";
    std::fs::write(notes.join(format!("{name}.47919.3")), b"a part").unwrap();
    store.verify().unwrap();
    std::fs::write(notes.join(name), b"a part").unwrap();
    let damaged = format!("{}/{name}", crate::sys::fs::DIGEST_NOTES);
    assert_eq!(store.verify().unwrap_err().file, damaged);
}

/// Contract: a history note holds a payload of at most
/// [`super::HISTORY_BOUND`] bytes. A payload at the bound reads whole. A run whose record passes the bound leaves an
/// empty payload, which is no history, in place of the earlier note, so no older outcome stays. A note past the bound,
/// from another writer, reads as no note. Catches a read with no bound, a bound that is one byte off, and a record past
/// the bound that keeps the note of an earlier run. Oracle: the written contract, with payloads sized by hand.
#[test]
fn a_history_note_past_its_bound_is_no_history() {
    use super::{HISTORY_BOUND, HISTORY_NOTES, Notes, Store};

    let root = crate::scratch::Scratch::new("store-history").unwrap();
    let store = Store::new(root.clone());
    let past = vec![b'x'; HISTORY_BOUND + 1];
    store.write_note(Notes::History, "unit", &past[1..]);
    assert_eq!(
        store.note(Notes::History, "unit").map(|payload| payload.len()),
        Some(HISTORY_BOUND)
    );
    store.write_note(Notes::History, "unit", &past);
    assert_eq!(store.note(Notes::History, "unit"), Some(Vec::new()));
    crate::sys::fs::note_fetched(&root.join(HISTORY_NOTES), "unit", &past);
    assert_eq!(store.note(Notes::History, "unit"), None);
}

/// Contract: the tree digest of an output directory holds no path of the store. A run that left its private copy as it
/// was keeps a link to its package in the tree in its place ([`crate::sys::fs::collapse`]): a relative link on Unix, and
/// a junction on Windows, which names its whole target. So two stores at two paths, with one tree and one output
/// directory, give that directory one digest. Catches a digest that holds the whole target of a junction, which gives
/// each compile of a package of the store another key in each store. Oracle: the two stores, by hand.
#[test]
fn a_link_into_the_store_gives_one_tree_digest_in_each_store() {
    use super::Store;
    use crate::sys::fs::{collapse, copy_stored};
    let scratch = crate::scratch::Scratch::new("store-link").unwrap();
    let digests = ["one", "two/deeper"].map(|at| {
        let store = Store::new(scratch.join(at));
        let package = store.path("src-v1/t/crates/p");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(package.join("lib.rs"), "lib").unwrap();
        let copy = store.path("out/o/source/t/crates/p");
        copy_stored(&store.path("src-v1/t"), &package, &copy).unwrap();
        collapse(&package, &copy, &store.path("aside")).unwrap();
        assert_eq!(std::fs::read_to_string(copy.join("lib.rs")).unwrap(), "lib");
        store.tree("out/o").unwrap()
    });
    assert_eq!(digests[0], digests[1]);
}

/// Contract: an eviction during a command waits for each live operation of another
/// process, and for an operation of its own process only through its holds. Its batch keeps each item that such an
/// operation took, and the operation takes back each name of the batch that it looks up later. So the eviction removes
/// an output that no root holds while its own operation lives. Catches the protocol of a sweep at the close, whose batch
/// waits for each operation that began before it, so that no space came free while a command worked. Oracle: the
/// protocol of D3, applied by hand to five output directories that are older than each operation. Reading a file in `d` keeps its whole output directory through the pending eviction.
#[test]
fn an_eviction_waits_for_its_own_process_only_through_its_holds() {
    use std::fs;

    use super::{Roots, Store};
    let dir = crate::scratch::Scratch::new("evict").unwrap();
    let store = Store::new(dir.join("store"));
    let names = ["a", "b", "c", "d", "e"];
    let out = |name: &str| dir.join("store/out").join(name);
    for name in names {
        fs::create_dir_all(out(name)).unwrap();
        fs::write(out(name).join("file"), [0u8; 1024]).unwrap();
    }
    // Each operation begins after the outputs changed, so no operation wrote them.
    std::thread::sleep(std::time::Duration::from_millis(10));
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let boot = crate::sys::fs::boot().unwrap();
    let other = format!("{boot}-{:x}-{:x}-0", since.as_nanos(), std::process::id() + 1);
    let mark = dir.join("store/tmp").join(other);
    fs::create_dir_all(&mark).unwrap();
    let held = fs::File::create(mark.join("operation.lock")).unwrap();
    held.lock().unwrap();
    // The drop of a `Lock` unlocks it. A close alone leaves it held while a child that another test starts has a copy.
    let held = crate::sys::fs::Lock::from(held);
    let own = store.begin(&crate::sys::fs::operation_id()).unwrap();
    store.hold(&out("b"));
    let kept = || names.map(|name| out(name).is_dir());
    let evict = || store.evict(&Roots::default(), 0).unwrap();
    evict();
    let waited = kept();
    store.hold(&out("d").join("file"));
    drop(held);
    evict();
    assert_eq!((waited, kept()), ([true; 5], [false, true, false, true, false]));
    own.end(&store, Vec::new(), true).unwrap();
}

/// Contract: an eviction removes the slots of each workspace and the outputs that no root holds in the order of their
/// last use. Catches an eviction that removes each slot first, so the next edit in each worktree compiles from nothing
/// while the store still holds the outputs of earlier edits. Oracle: two of four equal items go, by hand: the slot of a
/// unit that no edit compiled since, and the output of an earlier edit.
#[test]
fn an_eviction_removes_the_output_of_an_earlier_edit_before_the_slot_of_the_last() {
    use super::{Roots, Store};
    let dir = crate::scratch::Scratch::new("order").unwrap();
    let store = Store::new(dir.join("store"));
    let item = |name: &str| {
        let path = store.path(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("file"), [1u8; 64 << 10]).unwrap();
        // A slot takes the time of its lock.
        if name.starts_with("incr-v1/") {
            std::fs::write(path.with_extension("lock"), "").unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        path
    };
    let items = ["incr-v1/one/old", "out/earlier", "incr-v1/one/last", "incr-v1/two/last"].map(item);
    let roots = Roots {
        workspaces: ["one", "two"].map(str::to_owned).into_iter().collect(),
        ..Roots::default()
    };
    store.evict(&roots, 160 << 10).unwrap();
    assert_eq!(items.map(|item| item.is_dir()), [false, false, true, true]);
}

/// Contract: a sweep keeps an invocation record as long as the newest output of its results. A lookup finds each result
/// through that record, and a later compile of the invocation writes no new one. Catches a record that goes at the age
/// of its first output, or at the last use of the idle workspace that holds that output: then no command finds the
/// younger output, and each one compiles again. Oracle: three equal outputs in the order of their age, by hand. One
/// invocation has the first and the last. A sweep to one and a half outputs leaves the last one and its records.
#[test]
fn an_invocation_record_stays_with_its_newest_output() {
    use super::{PathSet, Roots, Store};
    use crate::digest::B3;
    for idle in [None, Some(("out/first".to_owned(), 1))] {
        let dir = crate::scratch::Scratch::new("newest").unwrap();
        let store = Store::new(dir.join("store"));
        let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let invocation = B3::of(b"twice");
        let published = [
            ("first", &invocation),
            ("other", &B3::of(b"once")),
            ("last", &invocation),
        ];
        for (name, invocation) in published {
            let out = format!("out/{name}");
            std::fs::create_dir_all(store.path(&out)).unwrap();
            std::fs::write(store.path(&out).join("file"), [1u8; 256 << 10]).unwrap();
            let sets = (store.sets(invocation), PathSet::default());
            operation.observe(&store, invocation, sets, &[]).unwrap();
            let tree = B3::of(name.as_bytes());
            operation.first(&store, (&out, tree), invocation).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        operation.end(&store, Vec::new(), false).unwrap();
        let roots = Roots {
            items: idle.into_iter().collect(),
            ..Roots::default()
        };
        store.sweep(&roots, |_, _| 384 << 10, false, None).unwrap();
        let kept = published.map(|(name, _)| store.path(&format!("out/{name}")).is_dir());
        assert_eq!(
            (kept, store.invocation(&invocation).is_some()),
            ([false, false, true], true)
        );
    }
}

/// A new publication must provide the executable when collection removed the previous output.
/// Returning the old record can send a test to a missing file or give a reused directory the wrong digest.
#[test]
fn a_publication_replaces_a_result_whose_output_went() {
    use super::{Observed, Purity, Recorded, Store};
    use crate::digest::B3;
    use std::fs;

    let root = crate::scratch::Scratch::new("republished").unwrap();
    let store = Store::new(root.join("store"));
    let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let invocation = B3::of(b"compile");
    let key = super::key(&invocation, &Observed::default().digest());
    let publish = |dir: &str, bytes: &[u8]| {
        fs::create_dir_all(store.path(dir)).unwrap();
        fs::write(store.path(dir).join("test"), bytes).unwrap();
        let record = Recorded {
            dir: dir.to_owned(),
            tree: store.tree(dir).unwrap(),
            artifacts: vec![("test".into(), B3::of(bytes))],
            shared: Vec::new(),
            consumed: Vec::new(),
            runs: Vec::new(),
            observed: Observed::default(),
            diagnostics: Vec::new(),
            found: None,
            duration: 0,
            front: 0,
            purity: Purity::Tracked,
            operation: operation.id().to_owned(),
        };
        operation.record(&store, (&key, &invocation), record).unwrap().0
    };
    publish("out/first", b"first");
    assert_eq!(publish("out/other", b"other").dir, "out/first");
    fs::remove_dir_all(store.path("out/first")).unwrap();
    let winner = publish("out/new", b"second");
    assert_eq!(fs::read(store.path(&winner.dir).join("test")).unwrap(), b"second");
    fs::remove_dir_all(store.path("out/new")).unwrap();
    let winner = publish("out/new", b"third");
    assert_eq!(winner.artifacts, [("test".to_owned(), B3::of(b"third"))]);
}

/// Contract: a take of a result holds each run directory that the result names, as it holds its own output directory
/// ([`Store::read_result`]). So the eviction of a command keeps each one while the operation of the take lives.
/// Catches a take that holds its own output directory alone: the evictor of a build then removes a run directory that
/// no root holds yet, and the program of the result reads a file that is gone. Oracle: the protocol of D3, by hand,
/// on three output directories that are older than the operation and that no root holds. The record names `taken` as
/// its output directory and `run` as its run directory, and nothing names `other`.
#[test]
fn a_take_holds_each_run_directory_that_its_result_names() {
    use std::fs;

    use super::{Observed, Purity, Recorded, Roots, Store};
    use crate::digest::B3;
    let dir = crate::scratch::Scratch::new("take").unwrap();
    let store = Store::new(dir.join("store"));
    let names = ["taken", "run", "other"];
    let out = |name: &str| dir.join("store/out").join(name);
    for name in names {
        fs::create_dir_all(out(name)).unwrap();
        fs::write(out(name).join("file"), [0u8; 1024]).unwrap();
    }
    // The operation begins after the outputs changed, so it wrote none of them.
    std::thread::sleep(std::time::Duration::from_millis(10));
    let own = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let key = B3::of(b"key");
    let recorded = Recorded {
        dir: "out/taken".to_owned(),
        tree: B3::of(b"tree"),
        artifacts: Vec::new(),
        shared: Vec::new(),
        consumed: Vec::new(),
        runs: vec!["out/run".to_owned()],
        observed: Observed::default(),
        diagnostics: Vec::new(),
        found: None,
        duration: 0,
        front: 0,
        purity: Purity::Tracked,
        operation: own.id().to_owned(),
    };
    own.record(&store, (&key, &B3::of(b"invocation")), recorded.clone())
        .unwrap();
    assert_eq!(store.read_result(&key).unwrap(), Some(recorded));
    store.evict(&Roots::default(), 0).unwrap();
    assert_eq!(names.map(|name| out(name).is_dir()), [true, true, false]);
    own.end(&store, Vec::new(), true).unwrap();
}

/// Contract (owner 2026-11-23): with no `store-size`, the budget of a store is the larger
/// of a quarter of its filesystem and its working set, and at most twice the working set. An explicit `store-size` is a
/// hard cap. Catches a default budget below a day of work, which made each close remove outputs that the next command
/// builds again (a corpus run: zed works with 110 GiB on a disk of 300 GB, whose quarter is 75 GB). Oracle: the rule
/// of the owner, by hand, in bytes of a filesystem of 300.
#[test]
fn the_default_budget_holds_a_day_of_work() {
    use super::Budgets;
    let default = Budgets::default();
    let capped = Budgets {
        size: Some(72),
        free: None,
    };
    let budgets = [
        default.budget(300, None),
        default.budget(300, Some(20)),
        default.budget(300, Some(110)),
        capped.budget(300, Some(110)),
    ];
    assert_eq!(budgets, [75, 40, 110, 72]);
}

/// Cancellation must charge the private copy of a file that the last collection found shared.
/// An added session must not hide an edit that preserves the size and modification time of a file.
/// Both a private copy and a local restore count as reuse after cancellation.
/// The interrupted operation must release its private reports and keep its recovery marker.
#[test]
fn cancellation_returns_only_an_intact_compiler_snapshot() {
    use std::{fs, path::Path};

    let root = crate::scratch::Scratch::new("cancel-slot").unwrap();
    let store = super::Store::new(root.join("store"));
    let take = |op: &super::Operation, unit: &str| {
        op.slot(
            store.clone(),
            (Path::new(unit), "build", super::SlotStart::Seed),
            (None, false),
            &[],
            Default::default(),
            None,
        )
        .unwrap()
    };
    let source = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let writer = take(&source, "one/unit");
    fs::create_dir_all(writer.state.join("crate/old")).unwrap();
    fs::write(writer.state.join("crate/old/object"), b"saved").unwrap();
    source.complete_slot(&writer, None).unwrap();
    let out = store.root().join("out/live");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("program"), [1; 65536]).unwrap();
    let published = out.join("published");
    fs::hard_link(writer.dir.join("crate/old/object"), &published).unwrap();
    drop(writer);
    source.end(&store, Vec::new(), false).unwrap();
    let mut roots = super::Roots::default();
    roots.workspaces.insert("one".into());
    roots.hold(
        "out/live".into(),
        crate::sys::fs::nanos(std::time::SystemTime::now()),
        true,
    );
    store.sweep(&roots, |_, _| u64::MAX, false, None).unwrap();
    assert_eq!(store.growth().unwrap().written, 0);

    let reader = store.begin(&crate::sys::fs::operation_id()).unwrap();
    reader.prepare_runs().unwrap();
    let report = reader.report("trace");
    fs::write(&report, b"partial").unwrap();
    let cancelled = take(&reader, "one/unit");
    fs::create_dir(cancelled.state.join("crate/new")).unwrap();
    fs::write(cancelled.state.join("crate/new/object"), b"partial").unwrap();
    fs::write(cancelled.state.join("crate/new.lock"), b"").unwrap();
    drop(cancelled);
    assert_eq!(store.growth().unwrap().written, 5);
    let copy = take(&reader, "two/unit");
    assert!(copy.reused);
    assert_eq!(fs::read(copy.state.join("crate/old/object")).unwrap(), b"saved");
    assert!(!copy.state.join("crate/new").exists());
    assert!(!copy.state.join("crate/new.lock").exists());
    drop(copy);

    let changed = take(&reader, "one/unit");
    assert!(changed.reused);
    let path = changed.state.join("crate/old/object");
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, b"wrong").unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let dir = changed.dir.clone();
    drop(changed);
    assert_eq!(fs::read(published).unwrap(), b"saved");
    assert!(!dir.exists());
    assert_eq!(fs::read(dir.with_extension("lock")).unwrap(), b"");
    assert_eq!(store.growth().unwrap().written, 0);
    let marker = reader.dir().join("operation.lock");
    drop(reader);
    assert!(!report.try_exists().unwrap());
    assert!(marker.is_file());
}

/// A changed snapshot supplies no compiler state, even when the changed file keeps its length.
/// Both worktrees start cold and charge a fresh compile. Removing the damaged snapshot leaves room for a full replacement.
/// The fixture overwrites bytes without changing the file length. The cold restore has no cache until a new
/// snapshot supplies `0123456789`.
#[test]
fn a_damaged_snapshot_supplies_neither_worktree() {
    use std::{fs, path::Path};

    let root = crate::scratch::Scratch::new("damaged-slot").unwrap();
    let store = super::Store::new(root.clone());
    let budget = super::Budgets {
        size: Some(10),
        free: Some(0),
    };
    let slot = |operation: &super::Operation, unit: &str| {
        operation
            .slot(
                store.clone(),
                (Path::new(unit), "check", super::SlotStart::Seed),
                (None, false),
                &[],
                budget,
                None,
            )
            .unwrap()
    };
    let first = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let writer = slot(&first, "first/unit");
    fs::create_dir_all(&writer.state).unwrap();
    fs::write(writer.state.join("cache"), b"right").unwrap();
    first.complete_slot(&writer, None).unwrap();
    drop(writer);
    first.end(&store, Vec::new(), true).unwrap();
    fs::write(root.join("incr-v1/first/unit-check/cache"), b"wrong").unwrap();
    let seal = crate::sys::fs::Lock::shared(&root.join("incr-v1/first/unit-check.lock")).unwrap();
    let mismatch = store.verify().unwrap_err();
    assert_eq!(mismatch.file, "incr-v1/first/unit-check");
    drop(seal);
    let next = store.begin(&crate::sys::fs::operation_id()).unwrap();
    for unit in ["other/unit", "first/unit"] {
        let cold = slot(&next, unit);
        assert!(!cold.reused);
        assert_eq!(
            fs::read(cold.state.join("cache")).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }
    let fresh = slot(&next, "first/unit");
    fs::create_dir_all(&fresh.state).unwrap();
    fs::write(fresh.state.join("cache"), b"0123456789").unwrap();
    next.complete_slot(&fresh, None).unwrap();
    drop(fresh);
    assert_eq!(
        fs::read(slot(&next, "first/unit").state.join("cache")).unwrap(),
        b"0123456789"
    );
    next.end(&store, Vec::new(), true).unwrap();
}

/// Contract: the seal after a compile takes the digest that the take settled for each file that rustc kept, and reads
/// each file that rustc wrote. rustc keeps a file by a hard link in its next session directory, and removes the old one.
/// So `sr store verify`, which reads each byte, finds the unit `kept` as its seal named it, and the take of the next
/// build restores it. In the unit `changed`, the kept file changes in place during the compile, with its length and
/// modification time. The seal names the bytes of the take for it, and `sr store verify` refuses the slot. Catches a
/// seal that names a kept file by a wrong digest, a seal that reads a kept file, and a verify that takes a digest from
/// a stat. Oracle: the slot rule, by hand. The first file changes a tick before its seal, which is 15.625 ms on Windows
/// and one tick of the coarse clock on Linux, so each host settles it.
#[test]
fn a_seal_reads_only_the_files_that_the_compile_wrote() {
    use std::{fs, io::Write, path::Path};

    let root = crate::scratch::Scratch::new("kept-slot").unwrap();
    let store = super::Store::new(root.clone());
    let slot = |operation: &super::Operation, unit: &str| {
        operation
            .slot(
                store.clone(),
                (Path::new(unit), "build", super::SlotStart::Local),
                (None, false),
                &[],
                Default::default(),
                None,
            )
            .unwrap()
    };
    let units = ["kept/unit", "changed/unit"];
    let first = store.begin(&crate::sys::fs::operation_id()).unwrap();
    for unit in units {
        let writer = slot(&first, unit);
        fs::create_dir_all(writer.state.join("s-1")).unwrap();
        fs::write(writer.state.join("s-1/object.o"), b"old object").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(32));
        first.complete_slot(&writer, None).unwrap();
    }
    first.end(&store, Vec::new(), true).unwrap();
    let second = store.begin(&crate::sys::fs::operation_id()).unwrap();
    for unit in units {
        let compile = slot(&second, unit);
        let (old, new) = (compile.state.join("s-1"), compile.state.join("s-2"));
        fs::create_dir(&new).unwrap();
        fs::hard_link(old.join("object.o"), new.join("object.o")).unwrap();
        fs::remove_dir_all(old).unwrap();
        fs::write(new.join("dep-graph.bin"), b"graph").unwrap();
        if unit == "changed/unit" {
            let kept = new.join("object.o");
            let modified = fs::metadata(&kept).unwrap().modified().unwrap();
            let file = fs::File::options().write(true).open(&kept).unwrap();
            (&file).write_all(b"new object").unwrap();
            file.set_modified(modified).unwrap();
        }
        second.complete_slot(&compile, None).unwrap();
        drop(compile);
        // Each of the two slots has a lock and a tree.
        let verified = store.verify().map_err(|mismatch| (mismatch.file, mismatch.record));
        let expected = match unit {
            "kept/unit" => Ok(super::Verified {
                records: 2,
                trees: 2,
                files: 0,
            }),
            _ => Err((
                "incr-v1/changed/unit-build".to_owned(),
                Some("incr-v1/changed/unit-build.lock".to_owned()),
            )),
        };
        assert_eq!(verified, expected, "{unit}");
    }
    second.end(&store, Vec::new(), true).unwrap();
    let third = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let kept = slot(&third, "kept/unit");
    assert_eq!(fs::read(kept.state.join("s-2/object.o")).unwrap(), b"old object");
    assert_eq!(fs::read(kept.state.join("s-2/dep-graph.bin")).unwrap(), b"graph");
    drop(kept);
    third.end(&store, Vec::new(), true).unwrap();
}

/// Contract: a seal that reads the files of a compile on the spare tokens of its root names each file by its own bytes.
/// Catches a read ahead that gives a digest to another file of its directory, or to the file that the take settled
/// between two files that the compile wrote. Oracle: `sr store verify` reads each byte of the slot on one thread, and
/// the next take restores the bytes that the test wrote. The first seal reads `a.o`, `b.o`, and `s/c.o`. The second seal
/// knows `b.o` from its take, and reads the new `a.o` and `c.o`. A tick before each seal lets each host settle a file.
/// More than one thread reads `s/graph.bin`, which has more than one leaf.
#[test]
fn a_seal_on_spare_tokens_names_each_file_by_its_own_bytes() {
    use std::{fs, path::Path};

    use crate::sys::rt::Runtime;

    let root = crate::scratch::Scratch::new("ahead-slot").unwrap();
    let store = super::Store::new(root.clone());
    let slot = |operation: &super::Operation| {
        (operation.slot(
            store.clone(),
            (Path::new("ws/unit"), "build", super::SlotStart::Local),
            (None, false),
            &[],
            Default::default(),
            None,
        ))
        .unwrap()
    };
    let graph = "0123456789abcdef".repeat((1 << 16) + 1);
    let write = |slot: &super::Slot, files: &[(&str, &str)]| {
        for (name, bytes) in files {
            fs::write(slot.state.join(name), bytes).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(32));
    };
    Runtime::new().unwrap().run(async |context| {
        let first = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let writer = slot(&first);
        fs::create_dir_all(writer.state.join("s")).unwrap();
        write(
            &writer,
            &[
                ("a.o", "first a"),
                ("b.o", "kept b"),
                ("s/c.o", "first c, longer"),
                ("s/graph.bin", &graph),
            ],
        );
        first.complete_slot(&writer, Some(context.tokens())).unwrap();
        drop(writer);
        first.end(&store, Vec::new(), true).unwrap();
        let second = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let compile = slot(&second);
        write(&compile, &[("a.o", "second a, longer"), ("c.o", "new c")]);
        second.complete_slot(&compile, Some(context.tokens())).unwrap();
        drop(compile);
        second.end(&store, Vec::new(), true).unwrap();
    });
    // The slot has a lock and a tree.
    let verified = store.verify().map_err(|mismatch| (mismatch.file, mismatch.record));
    let expected = super::Verified {
        records: 1,
        trees: 1,
        files: 0,
    };
    assert_eq!(verified, Ok(expected));
    let third = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let taken = slot(&third);
    let files = ["a.o", "b.o", "c.o", "s/c.o"].map(|name| fs::read_to_string(taken.state.join(name)).unwrap());
    assert_eq!(files, ["second a, longer", "kept b", "new c", "first c, longer"]);
    drop(taken);
    third.end(&store, Vec::new(), true).unwrap();
}

/// The first edit in a new worktree verifies each object once. The seal must recognize the private file
/// that rustc can keep. A missing stamp or the source stamp costs another full read.
/// Compare the copy record with the operating system identity of the destination and the literal bytes.
#[test]
fn a_verified_copy_identifies_the_object_that_rustc_can_keep() {
    use crate::{digest::B3, sys::fs::Metadata};
    use std::fs;

    let root = crate::scratch::Scratch::new("private-object").unwrap();
    let (source, copy) = (root.join("source"), root.join("copy"));
    fs::create_dir(&source).unwrap();
    fs::write(source.join("kept.o"), b"object").unwrap();
    let (_, _, files) = super::slot::contents(&source, &copy, 6, Some(&copy), None, Default::default()).unwrap();
    let private = fs::File::open(copy.join("kept.o")).unwrap();
    assert_eq!(files, [(Metadata::of_file(&private).unwrap().tuple, B3::of(b"object"))]);
}

/// Contract: a seed that copies and reads the files of a slot on the spare tokens of its root gives each file of the
/// copy the bytes of its source. The seed checks the digest of its copy against the seal of the source, and a copy
/// that fails the check starts cold. Catches a copy ahead that writes a file under the name of another, or that names
/// a file by the digest of another: then each first edit in a new worktree compiles with no state. Oracle: the bytes
/// that the test wrote. Three files of one directory hold 1 MiB or more each, so the seed takes them in three parts,
/// and a separate session holds two files. A write to the copy must leave the original object intact.
#[test]
fn a_seed_on_spare_tokens_gives_each_file_the_bytes_of_its_source() {
    use std::{fs, path::Path};

    use crate::sys::rt::Runtime;

    let root = crate::scratch::Scratch::new("ahead-seed").unwrap();
    let store = super::Store::new(root.clone());
    let files = [
        ("a.o", vec![b'a'; 1 << 20]),
        ("b.o", vec![b'b'; (1 << 20) + 1]),
        ("c.o", vec![b'c'; 1 << 20]),
        ("s/d.o", b"below".to_vec()),
        ("s/e.o", b"kept".to_vec()),
    ];
    Runtime::new().unwrap().run(async |context| {
        let slot = |operation: &super::Operation, unit: &str| {
            (operation.slot(
                store.clone(),
                (Path::new(unit), "build", super::SlotStart::Seed),
                (None, false),
                &[],
                Default::default(),
                Some(context.tokens()),
            ))
            .unwrap()
        };
        let first = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let source = slot(&first, "one/unit");
        fs::create_dir_all(source.state.join("s")).unwrap();
        for (name, bytes) in &files {
            fs::write(source.state.join(name), bytes).unwrap();
        }
        first.complete_slot(&source, Some(context.tokens())).unwrap();
        let original = source.dir.join("s/e.o");
        drop(source);
        first.end(&store, Vec::new(), true).unwrap();
        let second = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let copy = slot(&second, "two/unit");
        for (name, bytes) in &files {
            assert!(
                fs::read(copy.state.join(name)).is_ok_and(|read| read == *bytes),
                "{name}"
            );
        }
        fs::write(copy.state.join("s/e.o"), b"edit").unwrap();
        assert_eq!(fs::read(original).unwrap(), b"kept");
        drop(copy);
        second.end(&store, Vec::new(), true).unwrap();
    });
}

/// Contract: the take of a slot reads no byte of a file that the stat record of its seal settles, and reads each other
/// file. A settled file has each field of its tuple, and a change time before the seal time of the record. Each case
/// seals one file with the bytes `old object`. The case `settled` then changes the file, and restores the slot with
/// new bytes that the take did not read: a record written by hand settles the changed file with the old digest. The
/// case `no record` removes the record, as a slot of an earlier subrosa has none: the take reads the old bytes and
/// restores them. In each other case the take reads new bytes, which the seal did not name, and starts cold:
///
/// - `rewritten`: a process writes the file in place with its length, and sets its modification time back. The write
///   moves the change time, which is `ChangeTime` on Windows.
/// - `copied`: a copy with the length and the modification time of the file takes its place, as in a copied slot. The
///   copy has another file number.
/// - `damaged`, `older`, `other seal`, and `racy`: the record that settles the changed file has one changed byte, the
///   version 0, the tree of another seal, or a seal time that is the change time of the file.
///
/// Catches a take that reads each file, a take that needs a record, a take that knows a file by its path, its length,
/// and its modification time, and a take that trusts a record that it must refuse. Oracle: the rule above, by hand,
/// and the stat of the host for the tuple that the seal writes.
#[test]
fn a_take_reads_only_the_files_that_its_stat_record_does_not_settle() {
    use std::{fs, io::Write, path::Path};

    use crate::{
        digest::B3,
        format::{record, slot::Stats},
    };

    let root = crate::scratch::Scratch::new("stat-slot").unwrap();
    let store = super::Store::new(root.clone());
    let slot = |operation: &super::Operation, unit: &str| {
        operation
            .slot(
                store.clone(),
                (Path::new(unit), "build", super::SlotStart::Local),
                (None, false),
                &[],
                Default::default(),
                None,
            )
            .unwrap()
    };
    let tuple = |file: &Path| (crate::sys::fs::Metadata::of_file(&fs::File::open(file).unwrap()).unwrap()).tuple;
    // Writes the new bytes over `file` in place, and sets its modification time back.
    let rewrite = |file: &Path| {
        let modified = fs::metadata(file).unwrap().modified().unwrap();
        let open = fs::File::options().write(true).open(file).unwrap();
        (&open).write_all(b"new object").unwrap();
        open.set_modified(modified).unwrap();
    };
    // Rewrites `file`, and gives the record that settles it with the old digest, for the tree of the record at `stat`.
    let settle = |file: &Path, stat: &Path| {
        rewrite(file);
        let tuple = tuple(file);
        Stats {
            tree: Stats::read(&fs::read(stat).unwrap()).unwrap().tree,
            sealed: tuple.4 + 1,
            files: vec![(tuple, B3::of(b"old object"))],
        }
    };
    // A case changes the file, or the stat record beside its slot.
    type Change<'a> = &'a dyn Fn(&Path, &Path);
    let cases: [(&str, Change<'_>, Option<&[u8]>); 8] = [
        (
            "settled",
            &|file, stat| fs::write(stat, settle(file, stat).write().unwrap()).unwrap(),
            Some(b"new object"),
        ),
        (
            "no record",
            &|_, stat| fs::remove_file(stat).unwrap(),
            Some(b"old object"),
        ),
        ("rewritten", &|file, _| rewrite(file), None),
        (
            "copied",
            &|file, _| {
                let copy = file.with_extension("copy");
                fs::write(&copy, b"new object").unwrap();
                let modified = fs::metadata(file).unwrap().modified().unwrap();
                fs::File::options()
                    .write(true)
                    .open(&copy)
                    .unwrap()
                    .set_modified(modified)
                    .unwrap();
                fs::rename(copy, file).unwrap();
            },
            None,
        ),
        (
            "damaged",
            &|file, stat| {
                let mut record = settle(file, stat).write().unwrap();
                record[50] ^= 1;
                fs::write(stat, record).unwrap();
            },
            None,
        ),
        (
            "older",
            &|file, stat| {
                let mut record = settle(file, stat).write().unwrap();
                record[9] = 0;
                fs::write(stat, record).unwrap();
            },
            None,
        ),
        (
            "other seal",
            &|file, stat| {
                let other = Stats {
                    tree: B3::of(b"other"),
                    ..settle(file, stat)
                };
                fs::write(stat, other.write().unwrap()).unwrap();
            },
            None,
        ),
        (
            "racy",
            &|file, stat| {
                // The seal time is the eight bytes after the ten header bytes and the tree digest.
                let mut record = settle(file, stat).write().unwrap();
                record.truncate(record.len() - 32);
                record[42..50].copy_from_slice(&tuple(file).4.to_le_bytes());
                fs::write(stat, record::seal(record)).unwrap();
            },
            None,
        ),
    ];
    for (case, change, restored) in cases {
        let unit = format!("{case}/unit");
        let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let writer = slot(&operation, &unit);
        fs::create_dir_all(&writer.state).unwrap();
        fs::write(writer.state.join("object.o"), b"old object").unwrap();
        // A tick of each host, so the seal settles the file.
        std::thread::sleep(std::time::Duration::from_millis(32));
        operation.complete_slot(&writer, None).unwrap();
        let (file, stat) = (writer.dir.join("object.o"), writer.dir.with_extension("stat"));
        drop(writer);
        operation.end(&store, Vec::new(), true).unwrap();
        let sealed = Stats::read(&fs::read(&stat).unwrap()).unwrap();
        assert_eq!(sealed.files, [(tuple(&file), B3::of(b"old object"))], "{case}");
        change(&file, &stat);
        let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let taken = slot(&operation, &unit);
        assert_eq!(
            fs::read(taken.state.join("object.o")).ok().as_deref(),
            restored,
            "{case}"
        );
        drop(taken);
        operation.end(&store, Vec::new(), true).unwrap();
    }
}

/// Windows grants one explicit access rule to a new slot, a private copy and each later take.
/// A missing grant blocks compiler writes. A grant with a new name rewrites the access list of every child.
/// Read the Windows access list and require the original object across worktrees.
#[cfg(windows)]
#[test]
fn each_take_of_a_slot_keeps_its_one_ace_on_windows() {
    use std::{fs, os::windows::ffi::OsStrExt, path::Path, ptr};

    use windows_sys::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::{
            ACE_HEADER, ACL,
            Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
            DACL_SECURITY_INFORMATION, GetAce, INHERITED_ACE, PSECURITY_DESCRIPTOR,
        },
    };
    // The count of the ACEs of the DACL of `dir` that it did not inherit.
    #[expect(unsafe_code, reason = "Windows gives the DACL of the directory")]
    let explicit = |dir: &Path| {
        let name: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let (mut dacl, mut descriptor): (*mut ACL, PSECURITY_DESCRIPTOR) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: the name ends with NUL. The call allocates the descriptor, and the DACL points into it.
        let code = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut dacl,
                ptr::null_mut(),
                &raw mut descriptor,
            )
        };
        assert_eq!(code, 0, "{}", dir.display());
        // SAFETY: the DACL lives in the descriptor until its free below. Each index is below its count, so `GetAce`
        // gives an ACE of it, which starts with its header.
        let count = unsafe {
            (0..u32::from((*dacl).AceCount))
                .filter(|&index| {
                    let mut ace = ptr::null_mut();
                    GetAce(dacl, index, &raw mut ace) != 0
                        && u32::from((*ace.cast::<ACE_HEADER>()).AceFlags) & INHERITED_ACE == 0
                })
                .count()
        };
        // SAFETY: `GetNamedSecurityInfoW` allocated the descriptor, which nothing uses after this.
        unsafe { LocalFree(descriptor as HLOCAL) };
        count
    };
    let root = crate::scratch::Scratch::new("acl-slot").unwrap();
    let store = super::Store::new(root.clone());
    let mut counts = Vec::new();
    for unit in ["first/unit", "second/unit", "second/unit", "second/unit"] {
        let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let slot = operation
            .slot(
                store.clone(),
                (Path::new(unit), "build", super::SlotStart::Seed),
                (None, false),
                &[],
                Default::default(),
                None,
            )
            .unwrap();
        let object = slot.state.join("object.o");
        if counts.is_empty() {
            fs::write(object, b"object").unwrap();
        } else {
            assert_eq!(fs::read(object).unwrap(), b"object");
        }
        counts.push(explicit(&slot.state));
        operation.complete_slot(&slot, None).unwrap();
        drop(slot);
        operation.end(&store, Vec::new(), true).unwrap();
    }
    assert_eq!(counts, [1, 1, 1, 1]);
}

/// A previous boot supplies a verified snapshot only after its operation finished its flush.
/// A flush can finish in this boot while its empty directory still exists. Windows discards previous-boot state.
/// The fixture supplies an unfinished operation mark and a `warm` cache. Returning that cache for an untrusted
/// operation reuses partial compiler state.
#[test]
fn a_slot_of_an_untrusted_operation_is_emptied() {
    use crate::format::slot::{MAX, Snapshot};
    use std::{fs, path::Path};
    let id = crate::sys::fs::operation_id();
    let root = std::env::temp_dir().join(format!("sr-boot-slot-{id}"));
    let store = super::Store::new(root.clone());
    let slot = |operation: &super::Operation, unit: &str| {
        operation
            .slot(
                store.clone(),
                (Path::new(unit), "check", super::SlotStart::Local),
                (None, false),
                &[],
                Default::default(),
                None,
            )
            .unwrap()
    };
    let (boot, rest) = id.split_once('-').unwrap();
    let earlier = format!(
        "{}-{rest}",
        if boot == "0000000000000001" {
            "0000000000000002"
        } else {
            "0000000000000001"
        }
    );
    let finishing = crate::sys::fs::operation_id();
    for (unit, owner, pending) in [
        ("one/unit", &earlier, false),
        ("two/unit", &earlier, true),
        ("three/unit", &finishing, false),
    ] {
        let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let writer = slot(&operation, unit);
        fs::create_dir_all(&writer.state).unwrap();
        fs::write(writer.state.join("cache"), b"warm").unwrap();
        operation.complete_slot(&writer, None).unwrap();
        let lock = writer.dir.with_extension("lock");
        drop(writer);
        let bytes = fs::read(&lock).unwrap();
        let mut record = Snapshot::read(&bytes).unwrap();
        assert_eq!(record.operation, operation.id());
        record.operation = owner;
        fs::write(lock, record.write(&mut [0; MAX]).unwrap()).unwrap();
        operation.end(&store, Vec::new(), true).unwrap();
        if owner == &finishing {
            // A successful flush unlinks the holder and its completion marker before it removes the directory.
            fs::create_dir(root.join("tmp").join(owner)).unwrap();
        }
        if pending {
            let mark = root.join("tmp").join(owner);
            fs::create_dir(&mark).unwrap();
            fs::write(mark.join("operation.lock"), []).unwrap();
            // A live output leaves room for the snapshot in the measured working set.
            let live = root.join("out/live");
            fs::create_dir_all(&live).unwrap();
            fs::write(live.join("data"), vec![7; 64 * 1024]).unwrap();
            let mut roots = super::Roots::default();
            roots.hold(
                "out/live".to_owned(),
                crate::sys::fs::nanos(std::time::SystemTime::now()),
                true,
            );
            roots.workspaces.insert("two".to_owned());
            store.sweep(&roots, |_, _| u64::MAX, false, None).unwrap();
            assert!(!mark.exists(), "the sweep must reclaim the interrupted operation");
            assert!(store.snapshot_room(Some(super::Budgets::default()), 4).unwrap() >= 4);
        }
        let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let reader = slot(&operation, unit);
        let cache = fs::read(reader.state.join("cache"));
        if pending || cfg!(windows) && owner == &earlier {
            assert_eq!(cache.unwrap_err().kind(), std::io::ErrorKind::NotFound);
        } else {
            assert_eq!(cache.unwrap(), b"warm");
        }
    }
    fs::remove_dir_all(root).unwrap();
}

/// Contract: a seal waits for the reservation of another seal, then publishes its slot. While a collection runs, a
/// compile seals its state, the next one takes it, and one that fails gives it back. Catches a compile that gives up the
/// state while another seal holds the growth record, or beside a sweep or a pass of the evictor, so the next edit of its
/// crate compiles from nothing. Oracle: the byte string that the test writes. The test holds the lock of the growth
/// record, as the seal of another compile does, and the lock of a collection.
#[test]
fn a_compile_keeps_its_state_beside_a_seal_and_a_collection() {
    use std::{
        fs,
        path::Path,
        thread,
        time::{Duration, Instant},
    };
    let id = crate::sys::fs::operation_id();
    let root = std::env::temp_dir().join(format!("sr-slot-wait-{id}"));
    let store = super::Store::new(root.clone());
    let operation = store.begin(&id).unwrap();
    let disk = super::Budgets {
        size: Some(1 << 20),
        free: Some(0),
    };
    let take = || {
        let unit = (Path::new("one/unit"), "check", super::SlotStart::Seed);
        operation
            .slot(store.clone(), unit, (None, false), &[], disk, None)
            .unwrap()
    };
    let slot = take();
    fs::create_dir_all(&slot.state).unwrap();
    fs::write(slot.state.join("cache"), b"warm").unwrap();
    let _collection = store.run_lock().unwrap();
    let growth = (fs::OpenOptions::new().create(true).truncate(false).write(true))
        .open(store.gc("written.lock"))
        .unwrap();
    growth.lock().unwrap();
    thread::scope(|scope| {
        let seal = scope.spawn(|| operation.complete_slot(&slot, None));
        // The seal reaches the held lock within the bound. The old seal gave up there at once.
        let start = Instant::now();
        while !seal.is_finished() && start.elapsed() < Duration::from_millis(500) {
            thread::sleep(Duration::from_millis(1));
        }
        growth.unlock().unwrap();
        seal.join().unwrap().unwrap();
    });
    let sealed = slot.dir.join("cache");
    assert_eq!(fs::read(&sealed).unwrap(), b"warm");
    drop(slot);
    let failed = take();
    assert_eq!(fs::read(failed.state.join("cache")).unwrap(), b"warm");
    drop(failed);
    assert_eq!(fs::read(sealed).unwrap(), b"warm");
    operation.end(&store, Vec::new(), true).unwrap();
    fs::remove_dir_all(root).unwrap();
}

/// Contract: a volume keeps the first compiler state of a unit until a build must free space there, below half of
/// `store-free`. Catches a volume with less than `store-free` that keeps no state, so each edit compiles from nothing.
/// Oracle: the contract above, by hand, for `store-free` at 3/2 and at 3 times the free bytes of the volume.
#[test]
fn a_volume_keeps_compiler_state_until_a_build_frees_space() {
    use std::{fs, io::ErrorKind, path::Path};
    let root = crate::scratch::Scratch::new("short-volume").unwrap();
    let store = super::Store::new(root.join("store"));
    let operation = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let (_, free) = crate::sys::fs::free(&root).unwrap();
    let kept = |level: u64, unit: &str| {
        let disk = super::Budgets {
            size: None,
            free: Some(level),
        };
        let unit = (Path::new(unit), "check", super::SlotStart::Local);
        let slot = operation
            .slot(store.clone(), unit, (None, false), &[], disk, None)
            .unwrap();
        fs::create_dir_all(&slot.state).unwrap();
        fs::write(slot.state.join("cache"), b"warm").unwrap();
        operation.complete_slot(&slot, None).map_err(|error| error.kind())
    };
    assert_eq!(kept(free / 2 * 3, "one/unit"), Ok(()));
    assert_eq!(kept(free.saturating_mul(3), "two/unit"), Err(ErrorKind::StorageFull));
    operation.end(&store, Vec::new(), true).unwrap();
}

/// Two publications share the remaining disk budget. A snapshot that replaces another one needs no room, so an edit in
/// a full store starts from the compiler state of its unit and saves the next one. The first snapshot uses four of five
/// bytes, and its replacement, under a budget of one byte, all five. The next one frees four bytes for the second unit.
/// The fixture's file lengths determine the charge. Charging discarded files twice would reject the second
/// valid publication.
#[test]
fn snapshot_admission_charges_only_the_retained_bytes() {
    use std::{fs, io::ErrorKind, path::Path};
    let id = crate::sys::fs::operation_id();
    let root = std::env::temp_dir().join(format!("sr-slot-budget-{id}"));
    let store = super::Store::new(root.clone());
    let first = store.begin(&id).unwrap();
    let other = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let disk = super::Budgets {
        size: Some(5),
        free: Some(0),
    };
    let slot = |op: &super::Operation, name: &str| {
        op.slot(
            store.clone(),
            (Path::new(name), "check", super::SlotStart::Seed),
            (None, false),
            &[],
            disk,
            None,
        )
        .unwrap()
    };
    let write = |s: &super::Slot, bytes: &[u8]| {
        fs::create_dir_all(&s.state).unwrap();
        fs::write(s.state.join("cache"), bytes).unwrap();
    };
    let retained = slot(&first, "one/unit");
    write(&retained, b"warm");
    assert_eq!(
        other.complete_slot(&retained, None).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    first.complete_slot(&retained, None).unwrap();
    drop(retained);
    let constrained = first
        .slot(
            store.clone(),
            (Path::new("one/unit"), "check", super::SlotStart::Seed),
            (None, false),
            &[],
            super::Budgets {
                size: Some(1),
                free: Some(0),
            },
            None,
        )
        .unwrap();
    assert_eq!(fs::read(constrained.state.join("cache")).unwrap(), b"warm");
    write(&constrained, b"grown");
    first.complete_slot(&constrained, None).unwrap();
    drop(constrained);
    let pending = slot(&other, "two/another");
    write(&pending, b"OK");
    assert_eq!(
        other.complete_slot(&pending, None).unwrap_err().kind(),
        ErrorKind::StorageFull
    );
    assert_eq!(fs::metadata(pending.dir.with_extension("lock")).unwrap().len(), 0);
    assert!(!pending.dir.exists());
    let restored = slot(&first, "one/unit");
    assert_eq!(fs::read(restored.state.join("cache")).unwrap(), b"grown");
    write(&restored, b"x");
    first.complete_slot(&restored, None).unwrap();
    other.complete_slot(&pending, None).unwrap();
    assert_eq!(fs::read(pending.dir.join("cache")).unwrap(), b"OK");
    assert_eq!(store.growth().unwrap().written, 3);
    drop((restored, pending));
    first.end(&store, Vec::new(), true).unwrap();
    let copy = slot(&other, "three/unit");
    assert_eq!(fs::read(copy.state.join("cache")).unwrap(), b"x");
    let blocked = slot(&other, "four/another");
    assert_eq!(
        fs::read(blocked.state.join("cache")).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(store.growth().unwrap().written, 4);
    drop((copy, blocked));
    assert_eq!(store.growth().unwrap().written, 3);
    let retry = slot(&other, "four/another");
    assert_eq!(fs::read(retry.state.join("cache")).unwrap(), b"OK");
    assert_eq!(store.growth().unwrap().written, 5);
    drop((retry, other));
    fs::remove_dir_all(root).unwrap();
}

/// Cleaning a worktree releases its recent compiler reservation. Its next build can fill the same budget. The clean
/// leaves the lock of the slot, and no stat record with no slot.
/// The fixture fills the five-byte budget. After cleanup, only the lock file remains and zero bytes stay
/// charged.
#[test]
fn cleaning_a_worktree_releases_its_snapshot_reservation() {
    use std::fs;
    let root = crate::scratch::Scratch::new("clean-slot").unwrap();
    let store = super::Store::new(root.join("store"));
    let worktree = root.join("workspace");
    let unit = std::path::PathBuf::from(super::workspace(&worktree)).join("unit");
    let budget = super::Budgets {
        size: Some(5),
        free: Some(0),
    };
    for bytes in [b"first", b"later"] {
        let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let slot = op
            .slot(
                store.clone(),
                (&unit, "build", super::SlotStart::Seed),
                (None, false),
                &[],
                budget,
                None,
            )
            .unwrap();
        fs::create_dir_all(&slot.state).unwrap();
        fs::write(slot.state.join("cache"), bytes).unwrap();
        op.complete_slot(&slot, None).unwrap();
        assert_eq!(fs::read(slot.dir.join("cache")).unwrap(), bytes);
        drop(slot);
        op.end(&store, Vec::new(), true).unwrap();
        let cleaned = {
            let _run = store.run_lock().unwrap();
            super::gc::clean(Some(&store), (&worktree, &worktree.join("target"))).unwrap()
        };
        assert_eq!((cleaned.slots, cleaned.left), (1, Vec::new()));
        // The lock stays, and the stat record of the slot goes with it.
        let left = fs::read_dir(store.root().join("incr-v1").join(unit.parent().unwrap())).unwrap();
        let left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["unit-build.lock"]);
    }
    assert_eq!(store.growth().unwrap().written, 0);
}

/// A first build can save its root after collection lists workspaces or after it measures their files.
/// The active mark must keep its name in both orders.
#[test]
fn a_workspace_published_after_the_root_scan_keeps_its_build_mark() {
    use std::fs;
    let root = crate::scratch::Scratch::new("late-workspace").unwrap();
    let store = super::Store::new(root.join("store"));
    let roots = super::Roots::default();
    fs::write(root.join(crate::MANIFEST), "[package]\nname = \"late\"\n").unwrap();
    let state = store.root().join("state").join(super::workspace(&root));
    let events = state.join("events");
    fs::create_dir_all(&events).unwrap();
    let publish = || fs::write(state.join("root"), root.to_str().unwrap()).unwrap();
    let mark = events.join("build.lock");
    let held = crate::sys::fs::lock_file(&mark).unwrap();
    publish();
    store.sweep(&roots, |_, _| u64::MAX, false, None).unwrap();
    assert!(crate::sys::fs::names(&mark, &held));
    fs::remove_file(state.join("root")).unwrap();
    store
        .sweep(
            &roots,
            |_, _| {
                publish();
                0
            },
            false,
            None,
        )
        .unwrap();
    assert!(crate::sys::fs::names(&mark, &held));
}

/// Removing a corrupt snapshot counted by the last sweep preserves the charge for another worktree's newer snapshot.
/// The second worktree publishes three bytes. Removing the older corrupt slot cannot refund those bytes.
#[test]
fn a_swept_snapshot_cannot_refund_another_worktree() {
    use std::{fs, path::Path};
    let root = crate::scratch::Scratch::new("swept-slot").unwrap();
    let store = super::Store::new(root.clone());
    let slot = |op: &super::Operation, unit: &str| {
        op.slot(
            store.clone(),
            (Path::new(unit), "check", super::SlotStart::Local),
            (None, false),
            &[],
            Default::default(),
            None,
        )
        .unwrap()
    };
    let publish = |unit, bytes: &[u8]| {
        let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
        let slot = slot(&op, unit);
        fs::create_dir_all(&slot.state).unwrap();
        fs::write(slot.state.join("cache"), bytes).unwrap();
        op.complete_slot(&slot, None).unwrap();
        let file = slot.dir.join("cache");
        drop(slot);
        op.end(&store, Vec::new(), true).unwrap();
        file
    };
    let old = publish("first/library", b"first");
    fs::create_dir_all(root.join("out/live")).unwrap();
    fs::write(root.join("out/live/program"), vec![1; 65536]).unwrap();
    let mut roots = super::Roots::default();
    roots.workspaces.insert("first".into());
    roots.hold(
        "out/live".into(),
        crate::sys::fs::nanos(std::time::SystemTime::now()),
        true,
    );
    store.sweep(&roots, |_, _| u64::MAX, false, None).unwrap();
    assert_eq!(store.growth().unwrap().written, 0);
    let new = publish("second/library", b"new");
    fs::write(old, b"wrong").unwrap();
    let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let refused = slot(&op, "first/library");
    assert_eq!(
        fs::read(refused.state.join("cache")).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(fs::read(new).unwrap(), b"new");
    assert_eq!(store.growth().unwrap().written, 3);
    drop(refused);
    op.end(&store, Vec::new(), true).unwrap();
}

/// A collection measures private compiler files. Cancellation returns their allocation and preserves a shared file.
/// The filesystem supplies the private allocation before cancellation. The shared file must retain all 4096
/// bytes.
#[test]
fn cancelling_a_slot_after_collection_releases_its_own_allocation() {
    use std::fs;
    let root = crate::scratch::Scratch::new("live-slot").unwrap();
    let store = super::Store::new(root.join("store"));
    let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let private = |unit: &str| {
        let slot = op
            .slot(
                store.clone(),
                (std::path::Path::new(unit), "build", super::SlotStart::Local),
                (None, false),
                &[],
                super::Budgets {
                    size: Some(1 << 20),
                    free: Some(0),
                },
                None,
            )
            .unwrap();
        fs::create_dir_all(&slot.state).unwrap();
        fs::write(slot.state.join("work-product"), [3; 8192]).unwrap();
        slot
    };
    let plain = private("work/one");
    let linked = private("work/two");
    let shared = root.join("other-owner");
    fs::write(&shared, [7; 4096]).unwrap();
    fs::hard_link(&shared, linked.state.join("linked")).unwrap();
    let mut roots = super::Roots::default();
    roots.workspaces.insert("work".into());
    let swept = store.sweep(&roots, |_, _| u64::MAX, false, None).unwrap();
    let used = || store.growth().unwrap().used(swept.after);
    drop(plain);
    let after_plain = used();
    let private_bytes = swept.after - after_plain;
    assert!(private_bytes > 0);
    let state = linked.state.clone();
    drop(linked);
    assert!(!state.exists());
    assert_eq!(fs::read(&shared).unwrap(), [7; 4096]);
    // Both slots own identical regular files. The additional link has an owner outside the slot.
    assert_eq!(after_plain - used(), private_bytes);
    op.end(&store, Vec::new(), true).unwrap();
}

/// Contract: a compile that fails gives the last sealed state back, also when a collection ran during the compile. The
/// return refunds what that collection charged for the files of the failed attempt. Catches a failure beside a pass of the
/// evictor that discards the state, so the next edit compiles from nothing, and a return that keeps the charge. Oracle:
/// the bytes that the test writes, and the allocation that the next sweep measures.
#[test]
fn a_failed_compile_gives_its_state_back_after_a_collection() {
    use std::{fs, path::Path};
    let root = crate::scratch::Scratch::new("failed-slot").unwrap();
    let store = super::Store::new(root.join("store"));
    let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let take = || {
        let unit = (Path::new("work/unit"), "check", super::SlotStart::Seed);
        let disk = super::Budgets {
            size: Some(1 << 20),
            free: Some(0),
        };
        op.slot(store.clone(), unit, (None, false), &[], disk, None).unwrap()
    };
    let session = |state: &Path, name: &str, bytes: &[u8]| {
        let dir = state.join("unit").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("cache"), bytes).unwrap();
    };
    let slot = take();
    session(&slot.state, "sealed", b"warm");
    op.complete_slot(&slot, None).unwrap();
    drop(slot);
    let mut roots = super::Roots::default();
    roots.workspaces.insert("work".into());
    let sweep = || store.sweep(&roots, |_, _| u64::MAX, false, None).unwrap().after;
    // A first sweep makes the records of the collector longer, and Windows counts each byte of a small file.
    sweep();
    let failed = take();
    session(&failed.state, "failed", &[7; 8192]);
    let during = sweep();
    let (unit, lock) = (failed.dir.join("unit"), failed.dir.with_extension("lock"));
    drop(failed);
    let used = store.growth().unwrap().used(during);
    assert_eq!(fs::read(unit.join("sealed/cache")).unwrap(), b"warm");
    assert!(!unit.join("failed").exists());
    // The return writes the record of the lock file, which a take empties. Only a sweep counts that file.
    let record = super::footprint(&[&lock]).unwrap().allocated;
    assert_eq!(used + record, sweep());
    op.end(&store, Vec::new(), true).unwrap();
}

/// Contract: an operation keeps its private files while it runs. When it dies in this boot, a sweep removes each of
/// them. The mark keeps its lock, because this boot still asks whether the operation completed.
/// Catches the half-written compiler state of a killed command, often hundreds of megabytes, that stays until the next
/// boot. Catches a sweep that takes the state of a live compile, and one that changes a published output or its reader.
/// Oracle: the files that the test wrote, and the names that recovery reads, by hand.
#[test]
fn a_sweep_reclaims_the_private_files_of_a_dead_operation() {
    use std::{fs, io::Read as _};

    let scratch = crate::scratch::Scratch::new("operation-death").unwrap();
    let store = super::Store::new(scratch.join("store"));
    let writer = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let output = store.path("out/kept");
    fs::create_dir_all(&output).unwrap();
    let previous = output.join("compiled.o");
    let bytes = [0x35; 8192];
    fs::write(&previous, bytes).unwrap();
    let mut reader = fs::File::open(&previous).unwrap();
    let staged = writer.file("object");
    fs::copy(&previous, &staged).unwrap();
    let state = writer.file("incr").join("unit/s-working");
    fs::create_dir_all(&state).unwrap();
    let graph = state.join("dep-graph.part.bin");
    fs::write(&graph, bytes).unwrap();
    let mark = writer.dir().to_owned();
    let mut roots = super::Roots::default();
    roots.hold(
        "out/kept".to_owned(),
        crate::sys::fs::nanos(std::time::SystemTime::now()),
        true,
    );
    let sweep = || {
        let _lock = store.run_lock().unwrap();
        store.sweep(&roots, |_, _| u64::MAX, false, None).unwrap()
    };
    assert_eq!(sweep().left, Vec::<String>::new());
    assert_eq!([&staged, &graph].map(|file| fs::read(file).unwrap()), [bytes, bytes]);
    // An interrupted writer releases its operation lock without completing the flush.
    drop(writer);
    assert_eq!(sweep().left, Vec::<String>::new());
    let left: Vec<_> = (fs::read_dir(mark).unwrap())
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["operation.lock"]);
    assert_eq!(fs::read(previous).unwrap(), bytes);
    let mut retained = Vec::new();
    reader.read_to_end(&mut retained).unwrap();
    assert_eq!(retained, bytes);
}

/// Successive object names can share their data while readers retain their original files.
/// A same-length change or a distinct extended attribute must keep the compiler's own output.
/// The fixture sets the byte values and extended attribute. Reused data must preserve both and keep the
/// existing reader's inode.
#[cfg(target_os = "macos")]
#[test]
fn successive_seals_share_only_identical_object_data() {
    use std::{
        fs,
        os::{fd::AsRawFd as _, unix::fs::MetadataExt as _},
        path::Path,
        time::{Duration, UNIX_EPOCH},
    };

    use crate::{digest::B3, store::Store, sys::rt::Runtime};

    let scratch = crate::scratch::Scratch::new("object-clones").unwrap();
    let store = Store::new(scratch.join("store"));
    let operation = store.begin("compile").unwrap();
    let key = B3::of(b"prediction");
    let first = store.create_out(&key, false).unwrap();
    let second = store.create_out(&key, false).unwrap();
    let later = store.create_out(&key, false).unwrap();
    let (older, newer) = (store.path(&first), store.path(&second));
    let racing = store.path(&later).join("racing.o");
    let length = 64 * 1024;
    for (dir, name, fill) in [
        (&older, "a-first.o", 1),
        (&older, "b-first.o", 2),
        (&newer, "a-second.o", 2),
        (&newer, "changed.o", 3),
        (&newer, "annotated.o", 2),
    ] {
        fs::write(dir.join(name), vec![fill; length]).unwrap();
    }
    fs::write(&racing, vec![2; length]).unwrap();
    let frozen = older.join("frozen.o");
    fs::write(&frozen, vec![7; length * 2]).unwrap();
    fs::write(newer.join("another.o"), vec![7; length * 2]).unwrap();
    let annotated = newer.join("annotated.o");
    let extra = fs::File::open(&annotated).unwrap();
    #[expect(
        unsafe_code,
        reason = "the native extended attribute distinguishes two compiler objects"
    )]
    // SAFETY: the open descriptor owns the file. The attribute name and its five bytes live through this call.
    let set = unsafe {
        libc::fsetxattr(
            extra.as_raw_fd(),
            c"test.annotation".as_ptr(),
            b"debug".as_ptr().cast(),
            5,
            0,
            0,
        )
    };
    assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
    drop(extra);
    let matched = newer.join("a-second.o");
    let time = UNIX_EPOCH + Duration::new(1_600_000_000, 123_456_789);
    fs::set_times(&matched, fs::FileTimes::new().set_modified(time)).unwrap();
    let original_stat = fs::metadata(&matched).unwrap();
    let allocated = original_stat.blocks() * 512;
    assert!(allocated > 0);
    let seal = |dir| {
        Runtime::new().unwrap().run(async |cx| {
            operation
                .seal(
                    &store,
                    dir,
                    (cx.tokens(), cx.buffers()),
                    (None, Some(&key)),
                    (false, None),
                )
                .unwrap();
        })
    };
    seal(&first);
    let flagged = fs::File::open(&frozen).unwrap();
    let set_flags = |flags| {
        #[expect(unsafe_code, reason = "Darwin sets the native flags of this fixture file")]
        // SAFETY: the file stays open through each change.
        let result = unsafe { libc::fchflags(flagged.as_raw_fd(), flags) };
        assert_eq!(result, 0, "{}", std::io::Error::last_os_error());
    };
    set_flags(libc::UF_IMMUTABLE);
    // Another publisher owns the preceding directory when this one finishes.
    seal(&later);
    let original = older.join("b-first.o");
    let reader = fs::File::open(&original).unwrap();
    let probe = scratch.join("control");
    let clones = crate::sys::fs::cloned(&original, &probe).unwrap();
    if clones {
        fs::remove_file(probe).unwrap();
    }
    let before = store.growing();
    let written = fs::read_dir(&newer)
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().blocks() * 512)
        .sum::<u64>();
    seal(&second);
    set_flags(0);
    assert_eq!(store.growing() - before, written - if clones { allocated } else { 0 });
    // An immutable clone left in the private directory would prevent this cleanup.
    operation.end(&store, Vec::new(), true).unwrap();
    assert_eq!(reader.metadata().unwrap().ino(), fs::metadata(&original).unwrap().ino());
    assert_ne!(reader.metadata().unwrap().ino(), fs::metadata(&matched).unwrap().ino());
    let published = fs::metadata(&matched).unwrap();
    assert_eq!(published.modified().unwrap(), original_stat.modified().unwrap());
    assert_eq!(published.created().unwrap(), original_stat.created().unwrap());
    let freed = |file: &Path, fill| {
        assert_eq!(fs::read(file).unwrap(), vec![fill; length]);
        let mut freed = 0;
        crate::sys::fs::reclaim::remove(file, &mut freed).unwrap();
        freed
    };
    assert_eq!(freed(&matched, 2), if clones { 0 } else { allocated });
    assert_eq!(freed(&newer.join("changed.o"), 3), allocated);
    let annotated_file = fs::File::open(&annotated).unwrap();
    let mut value = [0u8; 5];
    #[expect(unsafe_code, reason = "the kernel reads the attribute preserved by sealing")]
    // SAFETY: the descriptor stays open and the attribute value fits in this array.
    let length = unsafe {
        libc::fgetxattr(
            annotated_file.as_raw_fd(),
            c"test.annotation".as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    assert_eq!((length, value), (5, *b"debug"));
    drop(annotated_file);
    assert_eq!(freed(&annotated, 2), allocated);
    assert_eq!(freed(&racing, 2), allocated);
}

#[cfg(target_os = "macos")]
fn slot_output(store: &super::Store, op: &super::Operation, unit: &str, key: &[u8]) -> (String, super::Slot) {
    use super::Budgets;
    use crate::digest::B3;
    use std::path::Path;

    let dir = store.create_out(&B3::of(key), false).unwrap();
    let slot = op
        .slot(
            store.clone(),
            (Path::new(unit), "build", super::SlotStart::Seed),
            (Some(&dir), false),
            &[],
            Budgets { size: None, free: None },
            None,
        )
        .unwrap();
    (dir, slot)
}

/// A compiler may remove a borrowed cache name. It must keep the donor locked and never share writable objects.
#[cfg(target_os = "macos")]
#[test]
fn invalidating_a_private_session_keeps_the_borrowed_files() {
    use std::{fs, path::Path};

    let scratch = crate::scratch::Scratch::new("borrowed-input").unwrap();
    let store = super::Store::new(scratch.join("store"));
    let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let (_, source) = slot_output(&store, &op, "original/unit", b"source");
    fs::create_dir_all(&source.state).unwrap();
    let inputs = ["dep-graph.bin", "query-cache.bin", "work-products.bin"];
    for file in inputs.into_iter().chain(["unit.o", "metadata.rmeta"]) {
        fs::write(source.state.join(file), file).unwrap();
    }
    op.complete_slot(&source, None).unwrap();
    drop(source);
    let peer = op
        .slot(
            store.clone(),
            (Path::new("other/unit"), "build", super::SlotStart::Borrow),
            (None, false),
            &[],
            Default::default(),
            None,
        )
        .unwrap();
    let dir = store.root().join("incr-v1/original/unit-build");
    let lock = fs::File::open(dir.with_extension("lock")).unwrap();
    assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
    for name in inputs {
        let file = peer.state.join(name);
        assert_eq!(fs::read_link(&file).unwrap(), dir.join(name));
        fs::remove_file(&file).unwrap();
        fs::write(file, b"new").unwrap();
        assert_eq!(fs::read(dir.join(name)).unwrap(), name.as_bytes());
    }
    for name in ["unit.o", "metadata.rmeta"] {
        fs::write(peer.state.join(name), b"new").unwrap();
        assert_eq!(fs::read(dir.join(name)).unwrap(), name.as_bytes());
    }
    drop(peer);
    lock.try_lock().unwrap();
}

/// An invocation suffix can cross a compression block. The final archive and its digest must include both halves.
#[cfg(target_os = "macos")]
#[test]
fn an_archive_name_can_cross_a_compression_block() {
    use std::fs;

    let scratch = crate::scratch::Scratch::new("archive-name").unwrap();
    let store = super::Store::new(scratch.join("store"));
    let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let (dir, slot) = slot_output(&store, &op, "workspace/unit", b"stable");
    let path = store.path(&dir).join("liba.rlib");
    let mut bytes = format!("!<arch>\n{:<48}{:<10}`\n", "data/", 65396).into_bytes();
    bytes.resize(65464, 0);
    bytes.extend(format!("{:<48}{:<10}`\ncrate.x.abcdef1.rcgu.o", "#1/22", 30).bytes());
    bytes.extend_from_slice(b"\x7fELF1234");
    fs::write(&path, &bytes).unwrap();
    let mut file = fs::File::options().read(true).write(true).open(&path).unwrap();
    crate::sys::rt::Runtime::new().unwrap().run(async |cx| {
        slot.stabilize(&op, &path, &mut file, cx.buffers()).unwrap();
        bytes[65532..65539].fill(b'0');
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(
            slot.known(&fs::metadata(&path).unwrap()),
            Some(crate::digest::B3::of(&bytes))
        );
        // The private compiler file still has its original bytes. Only the replacement contains stable names.
        let mut suffix = [0; 7];
        std::os::unix::fs::FileExt::read_exact_at(&file, &mut suffix, 65532).unwrap();
        assert_eq!(&suffix, b"abcdef1");
    });
}

/// A first edit in another worktree must share an unchanged prefix and keep a shifted block encoded.
/// Rewriting the whole fork loses shared pages. Encoding the same bytes again would shrink the literal tail.
#[cfg(target_os = "macos")]
#[test]
fn a_seal_shares_a_literal_prefix_and_reuses_a_shifted_tail() {
    use std::{fs, os::fd::AsRawFd as _};

    use super::Store;
    use crate::sys::rt::Runtime;

    let scratch = crate::scratch::Scratch::new("compressed-edit").unwrap();
    let store = Store::new(scratch.join("store"));
    let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let (dir, slot) = slot_output(&store, &op, "earlier/unit", b"first");
    let first = store.path(&dir).join("liba.rlib");
    // Four full blocks precede a short tail. Each literal starts with a one-byte marker.
    let mut fork = Vec::new();
    for offset in [24u32, 65561, 131098, 196635, 262172, 262429] {
        fork.extend_from_slice(&offset.to_le_bytes());
    }
    for _ in 0..4 {
        fork.push(0xff);
        fork.resize(fork.len() + 65536, 1);
    }
    fork.push(0xff);
    fork.extend_from_slice(&[2; 256]);
    let file = fs::File::create(&first).unwrap();
    fs::write(first.join("..namedfork/rsrc"), &fork).unwrap();
    let header = b"fpmc\x0e\0\0\0\0\x01\x04\0\0\0\0\0";
    #[expect(unsafe_code, reason = "Darwin reads the fixture as a type 14 compressed file")]
    // SAFETY: the file stays open and the attribute has exactly the length of the header.
    unsafe {
        let fd = file.as_raw_fd();
        let name = c"com.apple.decmpfs".as_ptr();
        let set = libc::fsetxattr(fd, name, header.as_ptr().cast(), header.len(), 0, 0);
        assert_eq!(set, 0);
        assert_eq!(libc::fchflags(fd, libc::UF_COMPRESSED), 0);
    }
    drop(file);
    Runtime::new().unwrap().run(async |cx| {
        let admission = (cx.tokens(), cx.buffers());
        op.seal(&store, &dir, admission, (None, None), (false, Some(&slot)))
            .unwrap();
        fs::create_dir_all(&slot.state).unwrap();
        fs::write(slot.state.join("work-products.bin"), b"state").unwrap();
        op.complete_slot(&slot, None).unwrap();
        drop(slot);
        let (dir, slot) = slot_output(&store, &op, "workspace/unit", b"edit");
        let second = store.path(&dir).join("liba.rlib");
        let mut edited = vec![1; 65536];
        edited.resize(4 * 65536, 3);
        edited.extend_from_slice(&[2; 256]);
        fs::write(&second, &edited).unwrap();
        op.seal(&store, &dir, admission, (None, None), (false, Some(&slot)))
            .unwrap();
        assert_eq!(fs::read(&second).unwrap(), edited);
        assert_eq!(fs::read(first.join("..namedfork/rsrc")).unwrap(), fork);
        let stored = fs::read(second.join("..namedfork/rsrc")).unwrap();
        assert!(stored.ends_with(&fork[262172..]));
        let size = super::footprint(&[&first, &second]).unwrap();
        if crate::sys::fs::cloned(&first, &scratch.join("control")).unwrap() {
            assert!(size.physical < size.allocated, "{size:?}");
        } else {
            assert_eq!(size.physical, size.allocated);
        }
        drop(slot);

        // Two adjacent short matches follow the literal prefix. The edit moves the tail again.
        let (dir, slot) = slot_output(&store, &op, "workspace/unit", b"next");
        let third = store.path(&dir).join("liba.rlib");
        edited[3 * 65536] = 4;
        fs::write(&third, &edited).unwrap();
        let sealed = op
            .seal(&store, &dir, admission, (None, None), (false, Some(&slot)))
            .unwrap();
        assert_eq!(sealed.files, [("liba.rlib".to_owned(), crate::digest::B3::of(&edited))]);
        assert_eq!(fs::read(&third).unwrap(), edited);
        assert!(fs::metadata(&third).unwrap().permissions().readonly());
        assert!(
            fs::read(third.join("..namedfork/rsrc"))
                .unwrap()
                .ends_with(&fork[262172..])
        );
    });
}

/// A small edit to an executable must share unchanged APFS blocks across different invocation keys.
/// Both published files keep their exact bytes and execute permissions.
#[cfg(target_os = "macos")]
#[test]
fn a_linked_executable_shares_unchanged_pages_after_an_edit() {
    use std::{
        fs,
        os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    };

    use super::Store;
    use crate::sys::rt::Runtime;

    let scratch = crate::scratch::Scratch::new("linked-pages").unwrap();
    let store = Store::new(scratch.join("store"));
    let op = store.begin(&crate::sys::fs::operation_id()).unwrap();
    let mut bytes = vec![1; 1024 * 1024 + 7];
    let publish = |key: &[u8], bytes: &[u8]| {
        let (dir, slot) = slot_output(&store, &op, "workspace/unit", key);
        let file = store.path(&dir).join("app");
        fs::write(&file, bytes).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        Runtime::new().unwrap().run(async |cx| {
            op.seal(
                &store,
                &dir,
                (cx.tokens(), cx.buffers()),
                (None, None),
                (false, Some(&slot)),
            )
            .unwrap();
        });
        file
    };
    let first = publish(b"first", &bytes);
    bytes[4095..4098].fill(2);
    *bytes.last_mut().unwrap() = 3;
    let second = publish(b"second", &bytes);
    assert_eq!(fs::read(&second).unwrap(), bytes);
    assert_eq!(fs::read(&first).unwrap(), vec![1; bytes.len()]);
    let stat = fs::metadata(&second).unwrap();
    assert_eq!(stat.mode() & 0o777, 0o555);
    let alias = scratch.join("placed");
    fs::hard_link(&first, &alias).unwrap();
    let size = super::footprint(&[&first, &second, &alias]).unwrap();
    let first_blocks = fs::metadata(&first).unwrap().blocks() * 512;
    let supported = crate::sys::fs::cloned(&first, &scratch.join("control")).unwrap();
    let mut freed = 0;
    crate::sys::fs::reclaim::remove(&second, &mut freed).unwrap();
    assert_eq!(size.logical, 2 * stat.len());
    assert_eq!(size.allocated, first_blocks + stat.blocks() * 512);
    assert_eq!(size.physical, first_blocks + freed);
    if supported {
        assert!(freed < stat.blocks() * 512 / 2, "{freed} private bytes");
    } else {
        assert_eq!(freed, stat.blocks() * 512);
    }
}

use crate::test_origin as team_origin;

/// Both backends preserve the first verified blob at its digest. The remote checks an existing object's bytes.
/// The hand-encoded team vector names the six bytes of "answer". Two independent writes must retain that value.
#[test]
fn both_backends_keep_the_first_verified_blob() {
    use super::{Backend, Store, team::Team};
    use crate::{
        digest::{B3, Ed25519},
        format::log::Key,
        scratch::Scratch,
        sys::{net::client::Net, rt},
    };
    use std::{fs, path::Path, sync::Arc};

    async fn write_twice<B: Backend>(backend: &B, rt: &rt::Context, root: &Path, digest: B3) -> B::Address {
        let file = root.join("input");
        fs::write(&file, b"answer").unwrap();
        backend.put_blob(rt, file.clone(), digest, 6).await.unwrap();
        fs::write(&file, b"answer").unwrap();
        backend.put_blob(rt, file, digest, 6).await.unwrap()
    }

    const ENDPOINT: &str = "SUBROSA_CONTRACT_ORIGIN";
    if let Ok(url) = std::env::var(ENDPOINT) {
        assert!(
            url.strip_prefix("http://127.0.0.1:")
                .and_then(|p| p.parse::<u16>().ok())
                .is_some()
        );
        let dir = Scratch::new("backend-contract").unwrap();
        let store = Store::new(dir.join("store"));
        let verifier = Key::of(
            "ci",
            Ed25519::from_bytes(rscrypto::Ed25519SecretKey::from_bytes([1; 32]).public_key().to_bytes()),
        )
        .unwrap();
        let remote = Team::new(
            &format!("{url} {verifier}"),
            true,
            None,
            Arc::new(Net::new(Default::default())),
        )
        .unwrap();
        let digest = "b3:63b24a318813c47bce54f4e4dc1f052a586c63eeb96d20ed88bf1b86bd6d362c"
            .parse()
            .unwrap();
        rt::Runtime::new().unwrap().run(async |rt| {
            let local = write_twice(&store, rt, &dir, digest).await;
            assert_eq!(local, store.blob_path(&digest));
            assert_eq!(fs::read(local).unwrap(), b"answer");
            write_twice(&remote, rt, &dir, digest).await;
        });
        return;
    }

    let bytes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let object = Arc::clone(&bytes);
    let (url, log) = team_origin::origin(move |r| {
        r.stream
            .set_write_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        if r.authorization.is_none() {
            return (403, vec![], vec![]);
        }
        let mut held = object.lock().unwrap();
        match (r.method.as_str(), r.condition.as_deref()) {
            ("PUT", Some("*")) if held.is_empty() => {
                held.clone_from(&r.body);
                (200, vec![], vec![])
            }
            ("PUT", Some("*")) => (412, vec![], vec![]),
            ("GET", None) => (200, vec![], held.clone()),
            _ => (400, vec![], vec![]),
        }
    });
    // A dedicated process supplies credentials without changing the environment of concurrent tests.
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "store::tests::both_backends_keep_the_first_verified_blob",
            "--nocapture",
        ])
        .env(ENDPOINT, url)
        .env("AWS_ACCESS_KEY_ID", "fixture")
        .env("AWS_SECRET_ACCESS_KEY", "fixture")
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let path = "/team-v3/ci/blobs/63b24a318813c47bce54f4e4dc1f052a586c63eeb96d20ed88bf1b86bd6d362c";
    assert_eq!(*bytes.lock().unwrap(), b"answer");
    assert_eq!(
        *log.lock().unwrap(),
        [
            format!("PUT {path}? 200"),
            format!("PUT {path}? 412"),
            format!("{path} 200")
        ]
    );
}
