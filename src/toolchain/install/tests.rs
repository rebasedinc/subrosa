use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use super::{Item, Record, Sysroot, no_dist, read};
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    engine::{Engine, Query, inputs::Variables},
    project::config::{Origin, Setting, Settings},
    source::{Credentials, Origins},
    store::Store,
    sys::{
        net::client::{Config, Net},
        rt::{self, Runtime},
    },
    toolchain::{Archive, Archives, Component},
};

use crate::test_origin as origin;

/// The date of the archives of the fixture dist.
const DATE: &str = "2026-10-15";

/// The channel manifest of each view of the tests, which the store holds before an install.
const MANIFEST: &[u8] = b"manifest-version = \"2\"\ndate = \"2026-10-15\"\n";

/// The key of the view of `components` in `store`: the SHA-256 of [`MANIFEST`], which it keeps in `store`, and them.
fn keyed(store: &Path, components: Vec<Component>) -> <Sysroot as Query>::Key {
    let digest = Sha256::of(MANIFEST);
    Store::new(store.to_path_buf()).keep_manifest(digest, MANIFEST);
    (None, Some(digest), components)
}

/// The files that rustup writes in `lib/rustlib` for `components`, each as `(<name>, <archive>)` in the order of their
/// IDs, as [`listed`] gives them: the `file:` line of each path of the archive in `cases.txt`, the names, the installer
/// version, and [`MANIFEST`]. Oracle: the files that rustup wrote for `nightly-2026-10-15`.
fn rustup(components: &[(&str, &str)]) -> Vec<(String, bool, String)> {
    let digest = |bytes: &[u8]| Sha256::of(bytes).to_string();
    let mut files: Vec<(String, bool, String)> = (components.iter())
        .map(|(name, archive)| {
            let mut paths: Vec<String> = cases(archive).into_iter().map(|(path, ..)| path).collect();
            paths.sort();
            let text: String = paths.iter().map(|path| format!("file:{path}\n")).collect();
            (format!("lib/rustlib/manifest-{name}"), false, digest(text.as_bytes()))
        })
        .collect();
    let names: String = components.iter().map(|(name, _)| format!("{name}\n")).collect();
    files.push(("lib/rustlib/components".to_owned(), false, digest(names.as_bytes())));
    files.push(("lib/rustlib/rust-installer-version".to_owned(), false, digest(b"3")));
    files.push((
        "lib/rustlib/multirust-channel-manifest.toml".to_owned(),
        false,
        digest(MANIFEST),
    ));
    files
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/toolchain")
        .join(name)
}

/// A scratch directory, removed on drop. A store holds read-only files, which Windows removes only once writable.
struct Scratch(crate::scratch::Scratch);

impl Scratch {
    fn new(name: &str) -> Self {
        Self(crate::scratch::Scratch::new(name).unwrap())
    }
}

/// The component `name` for `target` from the archive `archive` of the fixture dist, with its xz archive when `xz`
/// holds. `bytes` names the file whose SHA-256 the gzip archive takes, as a manifest names it.
fn component(name: &str, target: &str, (archive, bytes): (&str, &str), xz: bool) -> Component {
    let at = |file: &str, hashed: &str| Archive {
        url: format!("https://static.rust-lang.org/dist/{DATE}/{file}"),
        hash: Sha256::of(&fs::read(fixture(hashed)).unwrap()),
    };
    Component {
        name: name.to_owned(),
        target: target.to_owned(),
        archives: Archives {
            gzip: at(&format!("{archive}.tar.gz"), bytes),
            xz: xz.then(|| at(&format!("{archive}.tar.xz"), &format!("{archive}.tar.xz"))),
        },
        whole: false,
    }
}

/// The component of the archive `archive` for `target`, as the fixture dist names it, with its xz archive.
fn named(name: &str, target: &str, archive: &str) -> Component {
    component(name, target, (archive, &format!("{archive}.tar.gz")), true)
}

/// An origin that serves each archive of the fixture dist at `/dist/<date>/<file>`, after `delay` for an xz archive, and
/// 404 at each other path.
fn served(delay: std::time::Duration) -> (String, Arc<Mutex<Vec<String>>>) {
    let prefix = format!("/dist/{DATE}/");
    origin::origin(move |asked| {
        let file = asked.path.strip_prefix(&prefix).filter(|file| !file.contains('/'));
        match file.map(|file| (file.ends_with(".xz"), fs::read(fixture(file)))) {
            Some((xz, Ok(bytes))) => {
                if xz {
                    std::thread::sleep(delay);
                }
                (200, Vec::new(), bytes)
            }
            _ => (404, Vec::new(), Vec::new()),
        }
    })
}

/// An engine of the store `store` whose machine key `dist` is `dist`, with a client of the network, as an operation
/// lends them.
fn engine(runtime: &rt::Context, store: &Path, dist: &str) -> Engine {
    let mut engine = Engine::new(runtime, Variables::default());
    engine.share(store.to_path_buf());
    engine.lend(Origins {
        index: None,
        net: Arc::new(Net::new(Config::default())),
        mirrors: Vec::new(),
        credentials: Arc::new(Credentials::default()),
        logs: Vec::new(),
        staged: Vec::new(),
        lowest: Vec::new(),
    });
    let dist = Setting {
        key: "dist".to_owned(),
        value: dist.to_owned(),
        origin: Origin::Set,
    };
    engine.lend(Settings(vec![dist]));
    engine
}

/// The stored `component` record after a fresh engine requests its standalone view. Runs on a separate thread to
/// model an independent installing process.
fn installed(
    store: &Path,
    dist: &str,
    component: Component,
) -> std::thread::JoinHandle<Result<Record, Vec<Diagnostic>>> {
    let (store, dist) = (store.to_path_buf(), dist.to_owned());
    std::thread::spawn(move || {
        Runtime::new().unwrap().run(async |runtime| {
            let mut engine = engine(runtime, &store, &dist);
            engine
                .get::<Sysroot>(runtime, &keyed(&store, vec![component.clone()]))
                .await?;
            Ok(read(&Store::new(store).component(&component.id()).unwrap()).unwrap())
        })
    })
}

/// The view of `components` from a new engine of the store `store`.
fn sysroot(store: &Path, dist: &str, components: &[Component]) -> PathBuf {
    Runtime::new().unwrap().run(async |runtime| {
        let mut engine = engine(runtime, store, dist);
        (*engine
            .get::<Sysroot>(runtime, &keyed(store, components.to_vec()))
            .await
            .unwrap())
        .clone()
    })
}

/// Files taken into the sysroot from fixture `archive` (`cases.txt`). Each has a path, executable flag, and byte
/// SHA-256.
fn cases(archive: &str) -> Vec<(String, bool, String)> {
    let cases = fs::read_to_string(fixture("cases.txt")).unwrap();
    (cases.lines().map(|line| line.split(' ').collect::<Vec<_>>()))
        .filter(|fields| fields[0] == archive)
        .map(|fields| (fields[3].to_owned(), fields[1] == "x", format!("sha256:{}", fields[2])))
        .collect()
}

/// Each file under `dir`, with whether it is executable (`None` on Windows, which has no mode) and the SHA-256 of its
/// bytes, sorted by path.
fn listed(dir: &Path) -> Vec<(String, Option<bool>, String)> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(next) = dirs.pop() {
        for entry in fs::read_dir(&next).unwrap().flatten() {
            if entry.file_type().unwrap().is_dir() {
                dirs.push(entry.path());
                continue;
            }
            #[cfg(unix)]
            let executable =
                Some(std::os::unix::fs::PermissionsExt::mode(&entry.metadata().unwrap().permissions()) & 0o111 != 0);
            #[cfg(windows)]
            let executable = None;
            let path = entry
                .path()
                .strip_prefix(dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            found.push((
                path,
                executable,
                Sha256::of(&fs::read(entry.path()).unwrap()).to_string(),
            ));
        }
    }
    found.sort();
    found
}

/// The files of `cases`, as [`listed`] gives them on this host.
fn hosted(cases: Vec<(String, bool, String)>) -> Vec<(String, Option<bool>, String)> {
    let mut cases: Vec<_> = (cases.into_iter())
        .map(|(path, executable, digest)| (path, cfg!(unix).then_some(executable), digest))
        .collect();
    cases.sort();
    cases
}

/// Contract: a component installs once for each store. Two processes that need it at once
/// download its archive once, and the one that waits takes the record of the other. With no note of the rate of the
/// link, the install takes the xz archive. Sysroot files exclude archive top-level files and `manifest.in`. Store
/// paths are `files/<2 hex>/<62 hex>`, keyed by content BLAKE3, with `-x` for executables. Files are read-only.
/// Shared component files occur once. Catches per-process installs, repeated downloads after waits, and gzip selected
/// despite the xz default. Catches archive top-level files in sysroots, lost executable bits, writable store files,
/// and duplicate component files. Oracle: `cases.txt` of `make.py` (the SHA-256 of `hashlib`), and the log of the
/// origin. A synthetic component also holds one file and its hard link. Cleanup must preserve the stored file's
/// read-only attribute. This catches a temporary alias that makes the stored file writable after its rename. A file
/// that does not reach `files/` fails its component, so no record names a file that the store lacks. A record reads
/// back each form of its lines: `f`, `x`, and `l`. Catches a record of a file that the store lacks, and a record of a
/// link that does not read, so its component installs again.
#[test]
fn a_component_installs_once_for_each_store_and_each_file_once() {
    let scratch = Scratch::new("once");
    let store = scratch.0.join("store");
    let (url, log) = served(std::time::Duration::from_millis(300));
    let dist = format!("{url}/dist");
    let rustc = named("rustc", "x86_64-unknown-test", "rustc");
    let (first, second) = (installed(&store, &dist, rustc.clone()), installed(&store, &dist, rustc));
    let (first, second) = (first.join().unwrap().unwrap(), second.join().unwrap().unwrap());
    assert_eq!(first, second);
    assert_eq!(origin::taken(&log), [format!("/dist/{DATE}/rustc.tar.xz 200")]);
    let std = installed(&store, &dist, named("rust-std", "a", "rust-std-a"))
        .join()
        .unwrap()
        .unwrap();
    let files = store.join("toolchains-v1/files");
    for (record, archive) in [(&first, "rustc"), (&std, "rust-std-a")] {
        let mut found = Vec::new();
        for (path, item) in record {
            let Item::File(executable, digest) = item else {
                panic!("{path} is a link");
            };
            let hex = digest.hex();
            let (dir, name) = hex.digits(64).split_at(2);
            let file = files
                .join(dir)
                .join(format!("{name}{}", if *executable { "-x" } else { "" }));
            assert!(
                fs::metadata(&file).unwrap().permissions().readonly(),
                "{}",
                file.display()
            );
            found.push((
                path.clone(),
                *executable,
                Sha256::of(&fs::read(&file).unwrap()).to_string(),
            ));
        }
        assert_eq!(found, cases(archive), "{archive}");
    }
    let stored = listed(&files);
    assert_eq!(stored.len(), 6, "{stored:?}");
    let executables: Vec<bool> = stored.iter().map(|(path, ..)| path.ends_with("-x")).collect();
    assert_eq!(executables.iter().filter(|&&executable| executable).count(), 2);
    assert!(
        stored
            .iter()
            .all(|(path, executable, _)| executable.is_none_or(|bit| bit == path.ends_with("-x")))
    );

    let store = Store::new(scratch.0.join("hardlinks"));
    let files = store.toolchains("files");
    let budget = Runtime::new().unwrap().run(async |context| context.buffers().clone());
    let mut extract = super::Extract::new(budget, &store, ("component", false), None);
    use crate::format::tar::{Entry, Event, Kind};
    for (path, kind, body, target) in [
        ("archive/component/lib/a", Kind::File, &b"shared"[..], ""),
        (
            "archive/component/lib/b",
            Kind::Hardlink,
            &b""[..],
            "archive/component/lib/a",
        ),
    ] {
        extract
            .write(Event::Entry(Entry {
                path: path.as_bytes(),
                kind,
                mode: 0o644,
                size: body.len() as u64,
                target: target.as_bytes(),
            }))
            .unwrap();
        extract.write(Event::Data(body)).unwrap();
    }
    let digest = crate::digest::B3::of(b"shared");
    assert_eq!(
        extract.finish().unwrap(),
        [
            ("lib/a".to_owned(), Item::File(false, digest)),
            ("lib/b".to_owned(), Item::File(false, digest)),
        ]
    );
    let name = super::file(&digest, false);
    let file = fs::File::open(files.join(&name)).unwrap();
    assert!(file.metadata().unwrap().permissions().readonly());
    assert_eq!(fs::read(files.join(&name)).unwrap(), b"shared");
    let names: Vec<_> = fs::read_dir(&files)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [name.split('/').next().unwrap()]);
    // A file that does not reach `files/` fails the component: here its temporary file goes before the move. Unix can
    // remove a file that the writer holds open.
    #[cfg(unix)]
    {
        let store = Store::new(scratch.0.join("vanished"));
        let files = store.toolchains("files");
        let budget = Runtime::new().unwrap().run(async |context| context.buffers().clone());
        let mut extract = super::Extract::new(budget, &store, ("component", false), None);
        let entry = Entry {
            path: b"archive/component/lib/a",
            kind: Kind::File,
            mode: 0o644,
            size: 6,
            target: b"",
        };
        extract.write(Event::Entry(entry)).unwrap();
        extract.write(Event::Data(b"vanish")).unwrap();
        let temporary = (fs::read_dir(&files).unwrap())
            .map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().to_string_lossy().starts_with(".component."))
            .unwrap();
        fs::remove_file(temporary.join("lib/a")).unwrap();
        let failed = extract.finish().unwrap_err();
        let missing = matches!(&failed, crate::source::archive::Refused::Io(error) if error.kind() == std::io::ErrorKind::NotFound);
        assert!(missing, "{failed:?}");
    }
    let hex = digest.hex();
    let body = format!("f {0} lib/a\nx {0} bin/b\nl ../lib/a lib/c\n", hex.digits(64));
    let lines = vec![
        ("lib/a".to_owned(), Item::File(false, digest)),
        ("bin/b".to_owned(), Item::File(true, digest)),
        ("lib/c".to_owned(), Item::Link("../lib/a".to_owned())),
    ];
    assert_eq!(read(body.as_bytes()), Some(lines));
}

/// Contract: component-set views contain every recorded file at its path. Without
/// `llvm-tools`, also places rustc's `lib/libLLVM*` under `lib/rustlib/<host>/lib`, and no other file of its `lib/`.
/// Bytes remain equal. A path that two components hold is there once. The view of a new set is a new view, and each
/// old view stays as it was. A view that exists installs nothing. An engine with no key `dist`, as that of an editor,
/// takes such a view and makes none. Each view holds the files that rustup writes in `lib/rustlib`, so a test that reads
/// the sysroot of its `rustc` finds them. Catches views shared across different sets or changed by new sets. Catches lost
/// libLLVM links, a link of `lib/librustc_driver*`, archive views instead of component views, per-view installs, and a
/// view with no rustup file. Catches an editor that finds no toolchain that subrosa installed. Oracle: `cases.txt` of
/// `make.py`, the layout of the toolchain install, the files of rustup ([`rustup`]), and the log of the origin.
#[test]
fn a_view_of_a_new_set_leaves_each_old_view_as_it_was() {
    let scratch = Scratch::new("views");
    let store = scratch.0.join("store");
    let (url, log) = served(std::time::Duration::ZERO);
    let dist = format!("{url}/dist");
    let (rustc, a, b) = (
        named("rustc", "x86_64-unknown-test", "rustc"),
        named("rust-std", "a", "rust-std-a"),
        named("rust-std", "b", "rust-std-b"),
    );
    let mut set = vec![a, rustc];
    set.sort_by_key(Component::id);
    let first = sysroot(&store, &dist, &set);
    let mut expected = cases("rustc");
    let llvm = expected
        .iter()
        .find(|(path, ..)| path.starts_with("lib/libLLVM"))
        .unwrap()
        .clone();
    expected.push((
        llvm.0.replace("lib/", "lib/rustlib/x86_64-unknown-test/lib/"),
        llvm.1,
        llvm.2,
    ));
    expected.extend(
        cases("rust-std-a")
            .into_iter()
            .filter(|(path, ..)| !path.starts_with("share/")),
    );
    // The IDs sort `rust-std-a`, then `rust-std-b`, then `rustc`.
    let (std_a, std_b, compiler) = (
        ("rust-std-a", "rust-std-a"),
        ("rust-std-b", "rust-std-b"),
        ("rustc-x86_64-unknown-test", "rustc"),
    );
    assert_eq!(
        listed(&first),
        hosted([expected.clone(), rustup(&[std_a, compiler])].concat())
    );
    let tree = |view: &Path| {
        Store::new(store.clone())
            .tree(&view.strip_prefix(&store).unwrap().to_string_lossy())
            .unwrap()
    };
    let before = tree(&first);
    set.push(b);
    set.sort_by_key(Component::id);
    let second = sysroot(&store, &dist, &set);
    assert_ne!(first, second);
    expected.extend(cases("rust-std-b"));
    expected.extend(rustup(&[std_a, std_b, compiler]));
    assert_eq!(listed(&second), hosted(expected));
    assert_eq!(tree(&first), before);
    set.retain(|component| component.target != "b");
    assert_eq!(sysroot(&store, &dist, &set), first);
    let read = |set: &[Component]| {
        Runtime::new().unwrap().run(async |runtime| {
            let mut engine = engine(runtime, &store, &dist);
            engine.lend(Settings(Vec::new()));
            let view = engine.get::<Sysroot>(runtime, &keyed(&store, set.to_vec())).await;
            view.map(|view| (*view).clone())
        })
    };
    assert_eq!(read(&set), Ok(first));
    assert_eq!(read(&set[..1]), Err(vec![no_dist()]));
    let requests = origin::taken(&log);
    assert_eq!(requests.len(), 3, "{requests:?}");
}

/// A restart repairs damaged component bytes and a published sysroot before the compiler can use either one.
/// A same-length replacement catches a size-only check. The store must keep no copy of the damaged file.
#[test]
fn a_restart_repairs_the_component_and_its_published_view() {
    let scratch = Scratch::new("component-recovery");
    let store = scratch.0.join("store");
    let (url, log) = served(std::time::Duration::ZERO);
    let dist = format!("{url}/dist");
    let component = named("rust-std", "a", "rust-std-a");
    let set = [component];
    let root = sysroot(&store, &dist, &set);
    let expected = b"the standard library of a\n";
    let relative = "lib/rustlib/a/lib/libstd-0a.rlib";
    let files = store.join("toolchains-v1/files");
    let original = listed(&files);
    let blob = files.join(super::file(&crate::digest::B3::of(expected), false));
    let damaged = vec![b'x'; expected.len()];
    for file in [&blob, &root.join(relative)] {
        fs::remove_file(file).unwrap();
        fs::write(file, &damaged).unwrap();
        let mut permissions = fs::metadata(file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(file, permissions).unwrap();
    }
    assert_eq!(sysroot(&store, &dist, &set), root);
    assert_eq!(listed(&files), original);
    assert_eq!(fs::read(&blob).unwrap(), expected);
    assert_eq!(fs::read(root.join(relative)).unwrap(), expected);
    assert!(fs::metadata(&blob).unwrap().permissions().readonly());
    let download = format!("/dist/{DATE}/rust-std-a.tar.xz 200");
    assert_eq!(origin::taken(&log), [download.clone(), download]);
}

/// Contract: an install waits for no disk, and the flush of its operation takes each file of it. Until that flush ends,
/// the operation keeps its mark, so the next boot takes no state that names a file that a crash cut. Catches an install
/// that no flush covers: after a crash, a warm build then runs a cut compiler. Oracle: a FIFO at the path of a stored
/// file has a reader only while the flush opens it, and POSIX refuses a writer that does not wait before that.
#[cfg(unix)]
#[test]
fn the_flush_of_an_operation_takes_each_file_of_its_install() {
    use std::{os::unix::fs::OpenOptionsExt, process::Command, thread, time::Duration};

    let scratch = Scratch::new("install-flush");
    let store = Store::new(scratch.0.join("store"));
    let operation = store.begin("install").unwrap();
    let (url, _log) = served(Duration::ZERO);
    let set = [named("rust-std", "a", "rust-std-a")];
    sysroot(store.root(), &format!("{url}/dist"), &set);
    let digest = crate::digest::B3::of(b"the standard library of a\n");
    let blob = store.toolchains("files").join(super::file(&digest, false));
    fs::remove_file(&blob).unwrap();
    assert!(Command::new("mkfifo").arg(&blob).status().unwrap().success());
    operation.end(&store, Vec::new(), true).unwrap();
    let mut write = fs::File::options();
    write.write(true).custom_flags(libc::O_NONBLOCK);
    let read = (0..1000).any(|_| {
        thread::sleep(Duration::from_millis(10));
        write.open(&blob).is_ok()
    });
    assert!(read, "the flush opens the file");
}

/// Contract: archive SHA-256 mismatches and invalid tar cause SR2004. Diagnostics name the
/// component and URL. Neither writes a record or a file. Catches a record written before the checksum holds, a file
/// of a refused archive left in `files/`, and another code. Oracle: the install rules, and the tar of
/// `broken.tar.gz`, whose second header has a checksum that does not match.
#[test]
fn an_archive_that_does_not_verify_or_unpack_writes_no_record() {
    let scratch = Scratch::new("refuse");
    let store = scratch.0.join("store");
    let (url, _log) = served(std::time::Duration::ZERO);
    let dist = format!("{url}/dist");
    let other = component("rust-std", "a", ("rust-std-a", "rust-std-b.tar.gz"), false);
    let error = installed(&store, &dist, other.clone()).join().unwrap().unwrap_err();
    let shown = format!("{dist}/{DATE}/rust-std-a.tar.gz");
    let [expected, actual] =
        ["rust-std-b.tar.gz", "rust-std-a.tar.gz"].map(|file| Sha256::of(&fs::read(fixture(file)).unwrap()));
    let refused = |cause: &str, url: &str| {
        vec![
            Diagnostic::error(
                "SR2004",
                format!("the archive of `rust-std` for `a` is refused: {cause}"),
            )
            .note(format!("subrosa downloaded it from `{url}`, and wrote no record of it")),
        ]
    };
    let checksum = format!("the archive has the checksum {actual}, not {expected}");
    assert_eq!(error, refused(&checksum, &shown));
    let broken = component("rust-std", "a", ("broken", "broken.tar.gz"), false);
    let error = installed(&store, &dist, broken.clone()).join().unwrap().unwrap_err();
    let rule = "the archive is not a valid tar archive: a header checksum does not match the header";
    assert_eq!(error, refused(rule, &format!("{dist}/{DATE}/broken.tar.gz")));
    assert_eq!(listed(&store.join("toolchains-v1/files")), Vec::new());
    // Each crash-released lock stays, as the lock of a tree stays.
    let mut locks: Vec<String> = [other.id(), broken.id()].map(|id| format!("{id}.lock")).to_vec();
    locks.sort();
    let names: Vec<String> = (listed(&store.join("toolchains-v1/components")).into_iter())
        .map(|(path, ..)| path)
        .collect();
    assert_eq!(names, locks);
}

/// A custom toolchain can contain a sysroot at the top or beside the vendor's other tools.
/// Accept gzip and bzip2 without a dist. Keep only the sysroot, including its hard links.
/// A gzip-only reader refuses the original Solana format. A missing compiler must leave no record or file.
/// The fixture list and the origin log give the expected files and requests.
#[test]
fn the_view_of_a_custom_toolchain_holds_its_archive_alone() {
    let scratch = Scratch::new("custom");
    let store = scratch.0.join("store");
    let (url, log) = served(std::time::Duration::ZERO);
    let view = |archive: &str| {
        let url = format!("{url}/dist/{DATE}/{archive}");
        let hash = Sha256::of(&fs::read(fixture(archive)).unwrap());
        let custom = Component {
            name: "vendor".to_owned(),
            target: "x86_64-unknown-test".to_owned(),
            archives: Archives {
                gzip: Archive { url, hash },
                xz: None,
            },
            whole: true,
        };
        Runtime::new().unwrap().run(async |runtime| {
            let mut engine = engine(runtime, &store, "");
            let view = engine.get::<Sysroot>(runtime, &(None, None, vec![custom])).await;
            view.map(|view| (*view).clone())
        })
    };
    for archive in ["custom.tar.gz", "nested.tar.gz", "nested.tar.bz2"] {
        assert_eq!(listed(&view(archive).unwrap()), hosted(cases("custom")), "{archive}");
    }
    let kept = ["files", "components"].map(|dir| listed(&store.join("toolchains-v1").join(dir)));
    let [refusal] = &view("rustc.tar.gz").unwrap_err()[..] else {
        panic!("one refusal");
    };
    let rustc = super::discover::RUSTC;
    let message =
        format!("the archive of `vendor` for `x86_64-unknown-test` is refused: the entry `bin/{rustc}` is missing");
    assert_eq!((refusal.code, &*refusal.message), ("SR2004", &*message));
    let found = ["files", "components"].map(|dir| listed(&store.join("toolchains-v1").join(dir)));
    assert_eq!(found[0], kept[0]);
    let records = |listed: &[(String, Option<bool>, String)]| {
        let names = listed.iter().map(|(path, ..)| path.clone());
        names.filter(|path| !path.ends_with(".lock")).collect::<Vec<_>>()
    };
    assert_eq!(records(&found[1]), records(&kept[1]));
    let asked = ["custom.tar.gz", "nested.tar.gz", "nested.tar.bz2", "rustc.tar.gz"]
        .map(|archive| format!("/dist/{DATE}/{archive} 200"));
    assert_eq!(origin::taken(&log), asked);
}

/// A complete tar can precede the last byte of a bzip2 checksum. Reject that cut even with a matching digest.
/// A complete stream with the wrong digest must also leave no files or record. Only custom toolchains accept bzip2.
#[test]
fn a_custom_toolchain_checks_the_bzip2_footer_and_the_download_digest_before_publication() {
    let bytes = fs::read(fixture("nested.tar.bz2")).unwrap();
    let short = &bytes[..bytes.len() - 1];
    let actual = Sha256::of(&bytes);
    let cut = Sha256::of(short);
    let checksum = format!("the archive has the checksum {actual}, not {cut}");
    for (body, expected, whole, rule) in [
        (
            short,
            cut,
            true,
            "the archive is not a valid bzip2 file: incomplete input",
        ),
        (&bytes[..], cut, true, &checksum),
        (
            &bytes[..],
            actual,
            false,
            "the archive is not a valid gzip member: the input is not gzip",
        ),
    ] {
        let scratch = Scratch::new("bzip2");
        let store = scratch.0.join("store");
        let body = body.to_vec();
        let (url, _log) = origin::origin(move |_| (200, Vec::new(), body.clone()));
        let archive = Archive {
            url: format!("{url}/toolchain"),
            hash: expected,
        };
        let vendor = Component {
            name: "vendor".to_owned(),
            target: "host".to_owned(),
            archives: Archives {
                gzip: archive,
                xz: None,
            },
            whole,
        };
        let id = vendor.id();
        let errors = installed(&store, &url, vendor).join().unwrap().unwrap_err();
        let [error] = &errors[..] else { panic!("one refusal") };
        let message = format!("the archive of `vendor` for `host` is refused: {rule}");
        assert_eq!((error.code, &*error.message), ("SR2004", &*message));
        let entries = listed(&store.join("toolchains-v1/components"));
        assert_eq!(
            entries.into_iter().map(|(path, ..)| path).collect::<Vec<_>>(),
            [format!("{id}.lock")]
        );
        let files = store.join("toolchains-v1/files");
        assert!(!files.try_exists().unwrap() || fs::read_dir(files).unwrap().next().is_none());
    }
}

/// Contract: xz and gzip installs produce equal records under the gzip-named ID. Includes
/// dist directories. Catches IDs based on the selected archive, format-dependent records, and local dists that read
/// no archive. Oracle: the record of the other format.
#[test]
fn an_install_from_xz_and_one_from_gzip_give_one_record() {
    let scratch = Scratch::new("formats");
    let (url, log) = served(std::time::Duration::ZERO);
    let local = scratch.0.join("dist");
    fs::create_dir_all(local.join(DATE)).unwrap();
    fs::copy(fixture("rustc.tar.gz"), local.join(DATE).join("rustc.tar.gz")).unwrap();
    let xz = named("rustc", "x86_64-unknown-test", "rustc");
    let gzip = component("rustc", "x86_64-unknown-test", ("rustc", "rustc.tar.gz"), false);
    assert_eq!(xz.id(), gzip.id());
    let (first, second) = (scratch.0.join("first"), scratch.0.join("second"));
    let from_xz = installed(&first, &format!("{url}/dist"), xz).join().unwrap().unwrap();
    let from_gzip = installed(&second, &local.display().to_string(), gzip.clone())
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(from_xz, from_gzip);
    assert_eq!(origin::taken(&log), [format!("/dist/{DATE}/rustc.tar.xz 200")]);
    let record = |store: &Path| fs::read(store.join("toolchains-v1/components").join(gzip.id())).unwrap();
    assert!(record(&first) == record(&second));
}

/// Contract: a download takes xz while the rate that the store notes for
/// the link to the origin of the dist, shared by the downloads at once, stays below 1.6 times the noted rate of the xz
/// decode of the host, or 29 MB/s with no such note. With no note of the link, it takes xz. A note of no positive
/// finite rate counts as none, and a download shorter than 8 MB notes no rate. Catches a choice that ignores the note
/// of the link or reads the note of another origin, and a choice against the decode note or the default rate. Catches
/// downloads at once that each take the whole rate, xz at exactly 1.6 times the rate, and a short download that notes
/// its rate. Oracle: the install rule, applied by hand to each case, and the log of the origin.
#[test]
fn an_install_takes_xz_while_its_link_is_slower_than_the_decode() {
    let scratch = Scratch::new("rates");
    let (url, log) = served(std::time::Duration::ZERO);
    let dist = format!("{url}/dist");
    let component = |archive: &str| match archive {
        "rustc" => named("rustc", "x86_64-unknown-test", "rustc"),
        _ => named("rust-std", "a", archive),
    };
    // Each case: the noted rate of the link and of the xz decode, in bytes each second, the archives, and their format.
    type Case = (Option<f64>, Option<f64>, &'static [&'static str], &'static str);
    let cases: [Case; 6] = [
        (None, None, &["rustc"], "xz"),
        (Some(1e9), None, &["rustc"], "gz"),
        (Some(30e6), None, &["rustc"], "xz"),
        (Some(30e6), Some(0.0), &["rustc"], "xz"),
        (Some(50e6), None, &["rustc", "rust-std-a"], "xz"),
        (Some(1.6 * 25e6), Some(25e6), &["rustc"], "gz"),
    ];
    for (case, (link, decode, archives, format)) in cases.into_iter().enumerate() {
        let store = scratch.0.join(format!("store-{case}"));
        let rates = store.join("toolchains-v1/rates");
        let notes = [(format!("link {url}"), link), ("xz".to_owned(), decode)];
        for (key, rate) in &notes {
            if let Some(rate) = rate {
                crate::sys::fs::note_fetched(&rates, key, &rate.to_le_bytes());
            }
        }
        let mut set: Vec<Component> = archives.iter().map(|archive| component(archive)).collect();
        set.sort_by_key(Component::id);
        sysroot(&store, &dist, &set);
        let mut expected: Vec<String> = (archives.iter())
            .map(|archive| format!("/dist/{DATE}/{archive}.tar.{format} 200"))
            .collect();
        expected.sort();
        assert_eq!(origin::taken(&log), expected, "case {case}");
        for (key, rate) in &notes {
            let noted = rate.map(|rate| rate.to_le_bytes().to_vec());
            assert_eq!(
                crate::sys::fs::fetched(&rates, key, usize::MAX),
                noted,
                "case {case}: {key}"
            );
        }
    }
}
