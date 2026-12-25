use std::{
    fs,
    path::{Path, PathBuf},
};

use super::{Refused, Unpack};
use crate::{
    digest::{B3, Sha256},
    format::semver::Version,
    source::tests::{gzip, raw},
};

/// The checksum of `cfg-if-1.0.4.crate`, as the index of crates.io holds it.
const CFG_IF: &str = "9330f8b2ff13f34540b44e946ef35111825727b38d33286ef986142615121801";

fn store(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sr-archive-{name}-{}", std::process::id()));
    drop(fs::remove_dir_all(&dir));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn checksum(hex: &str) -> Sha256 {
    let bytes: Vec<u8> = (hex.as_bytes().chunks(2))
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    Sha256::from_bytes(bytes.try_into().unwrap())
}

/// The names in `src-v1/` of a store: each published tree and each temporary directory that remains.
fn listed(store: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(store.join("src-v1"))
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Unpacks `archive` in pieces of `size`.
fn unpack(
    store: &Path,
    (name, version): (&str, &str),
    expected: Sha256,
    archive: &[u8],
    size: usize,
) -> Result<PathBuf, Refused> {
    let version = Version::parse(version).unwrap();
    let mut unpack = crate::sys::rt::Runtime::new()
        .unwrap()
        .run(async |context| {
            Unpack::new(
                context,
                store,
                ("crates-io", name, &version),
                expected,
                Some(archive.len() as u64),
            )
        })
        .unwrap();
    for piece in archive.chunks(size) {
        unpack.feed(piece)?;
    }
    unpack.finish()
}

/// One ustar header block.
fn header(path: &str, kind: u8, size: u64, link: &str, mode: u64) -> Vec<u8> {
    let mut block = vec![0u8; 512];
    let mut field = |at: usize, width: usize, value: u64| {
        let text = format!("{value:0width$o}\0", width = width - 1);
        block[at..at + width].copy_from_slice(text.as_bytes());
    };
    field(100, 8, mode);
    field(108, 8, 0);
    field(116, 8, 0);
    field(124, 12, size);
    field(136, 12, 0);
    block[..path.len()].copy_from_slice(path.as_bytes());
    block[156] = kind;
    block[157..157 + link.len()].copy_from_slice(link.as_bytes());
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    block[148..156].fill(b' ');
    let sum: u32 = block.iter().map(|&byte| u32::from(byte)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    block
}

/// The entries of a test archive: the path, the kind, the body, and the target of a link.
type Entries<'a> = Vec<(&'a str, u8, &'a [u8], &'a str)>;

/// A tar archive of `entries`, each body padded to a block, then the two zero blocks.
fn tar(entries: &[(&str, u8, &[u8], &str)]) -> Vec<u8> {
    let mut archive = Vec::new();
    for &(path, kind, body, link) in entries {
        archive.extend(header(path, kind, body.len() as u64, link, 0o644));
        archive.extend(body);
        archive.resize(archive.len().div_ceil(512) * 512, 0);
    }
    archive.resize(archive.len() + 1024, 0);
    archive
}

/// Contract: cleanup preserves the bytes and read-only attribute of each reused view file.
/// A dropped writer, a lost publication, and a failed publication leave no temporary tree. A publication gives each file
/// of its tree for the flush of its operation, but on Windows, which flushes each file at its close. A lost publication
/// gives none. Catches cleanup that clears shared NTFS attributes or leaves read-only temporary files behind, and a
/// tree that no flush takes, which a crash can cut. Oracle: the published bytes, unchanged attributes from a reopened
/// file, the exact directory entries, and the files of the published tree on the disk.
#[test]
fn cleanup_preserves_each_reused_view_file() {
    use super::{Entry, Writer};
    use crate::store::Node;

    let budget = crate::sys::rt::Runtime::new()
        .unwrap()
        .run(async |context| context.buffers().clone());
    let facts = "{\"type\":\"package\",\"name\":\"app\",\"dir\":\"\",\"domain\":\"default\",\"version\":\"0.1.0\"}\n";
    for case in ["drop", "lost", "failed"] {
        let store = store(&format!("shared-{case}"));
        let parent = store.join("src-v1");
        let (view, last, blocked) = (parent.join("published"), parent.join("last"), parent.join("blocked"));
        let mut published = crate::view::publish(budget.clone(), &view, facts, Some("lock"), &last).unwrap();
        published.sort();
        let mut files = vec![view.join("facts")];
        files.extend((fs::read_dir(view.join("cargo")).unwrap()).map(|entry| entry.unwrap().path()));
        files.sort();
        assert_eq!(published, if cfg!(windows) { Vec::new() } else { files }, "{case}");
        fs::write(&blocked, b"blocked").unwrap();
        let source = view.join("cargo/Cargo.toml");
        let bytes = fs::read(&source).unwrap();
        match case {
            "lost" => {
                let lost = crate::view::publish(budget.clone(), &view, facts, Some("lock"), &last).unwrap();
                assert_eq!(lost, Vec::<PathBuf>::new());
            }
            _ => {
                let mut writer = Writer::new(budget.clone(), &parent, "draft", String::new(), 0).unwrap();
                writer
                    .entry(Entry::Placed {
                        path: b"nested/shared",
                        source: &source,
                        node: Node::File(false, bytes.len() as u64, B3::of(&bytes)),
                    })
                    .unwrap();
                if case == "failed" {
                    // A file cannot be the parent of the publication target on any host.
                    writer.publish(&blocked.join("tree"), |_| (), |(), _| {}).unwrap_err();
                }
            }
        }
        // NTFS directory metadata can keep the old attributes. Read them through a new handle.
        let file = fs::File::open(&source).unwrap();
        assert!(file.metadata().unwrap().permissions().readonly(), "{case}");
        assert_eq!(fs::read(&source).unwrap(), bytes, "{case}");
        assert_eq!(fs::read(&blocked).unwrap(), b"blocked", "{case}");
        assert_eq!(listed(&store), ["blocked", "last", "published"], "{case}");
        drop(file);
        fs::remove_dir_all(&store).unwrap();
    }
}

/// Contract: a view that starts from the last view holds each file of its facts and its lock, as a view of those
/// alone holds it. On macOS, one clone takes each file of the last view that stayed. Catches a clone that takes
/// no file, and a file of the last view that changed but stays. Oracle: the view of the same facts and lock with no last
/// view, which writes each file, and the views before it.
#[test]
fn a_view_from_the_last_view_holds_the_files_of_its_facts() {
    let budget = crate::sys::rt::Runtime::new()
        .unwrap()
        .run(async |context| context.buffers().clone());
    // An edition changes the `Cargo.toml` of the view alone, and a lock its `Cargo.lock` alone.
    let facts = |edition: &str| {
        format!(
            "{{\"type\":\"package\",\"name\":\"app\",\"dir\":\"\",\"domain\":\"default\",\"version\":\"0.1.0\",\
             \"edition\":\"{edition}\"}}\n"
        )
    };
    let store = store("view-start");
    let parent = store.join("views-v1");
    let files = |view: &str| {
        let mut files: Vec<(String, Vec<u8>)> = (fs::read_dir(parent.join(view).join("cargo")).unwrap())
            .map(|entry| entry.unwrap().path())
            .map(|path| {
                (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    fs::read(path).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    };
    let publish = |view: &str, edition: &str, lock: &str, last: &str| {
        let (view, last) = (parent.join(view), parent.join(last));
        crate::view::publish(budget.clone(), &view, &facts(edition), Some(lock), &last).unwrap();
    };
    publish("one", "2021", "a", "last");
    publish("two", "2024", "a", "last");
    publish("three", "2024", "b", "last");
    publish("alone", "2024", "b", "none");
    let kept = |one: &str, two: &str| {
        let (one, two) = (files(one), files(two));
        assert_eq!((one.len(), two.len()), (2, 2));
        let same = one.into_iter().filter(|file| two.contains(file));
        same.map(|(name, _)| name).collect::<Vec<_>>()
    };
    assert_eq!(kept("one", "two"), ["Cargo.lock"]);
    assert_eq!(kept("two", "three"), ["Cargo.toml"]);
    assert_eq!(files("three"), files("alone"));
    fs::remove_dir_all(&store).unwrap();
}

/// Contract: the static.crates.io cfg-if 1.0.4 archive unpacks in 1000-byte and 64 KiB pieces into
/// `src-v1/cfg-if-1.0.4-<checksum>`. Every file retains its bytes under that directory and becomes read-only. No
/// temporary directory remains. A second unpack of the same bytes, as from another process, finds the tree and keeps
/// it. Catches retained path prefixes, lost or truncated files, writable trees, and remaining temporary directories.
/// Catches repeated unpacks that fail or replace the first tree. Oracle: `tar -tvzf` and the SHA-256 of two files
/// that bsdtar extracted.
#[test]
fn an_archive_unpacks_into_its_tree() {
    let store = store("unpack");
    let archive =
        fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gzip/cfg-if-1.0.4.crate")).unwrap();
    let tree = unpack(&store, ("cfg-if", "1.0.4"), checksum(CFG_IF), &archive, 1000).unwrap();
    let name = "cfg-if-1.0.4-9330f8b2ff13f34540b44e946ef35111";
    assert_eq!(tree, store.join("src-v1").join(name));
    assert_eq!(listed(&store), [name]);
    let files = [
        (".cargo_vcs_info.json", 94),
        (".github/dependabot.yml", 284),
        (".github/workflows/main.yaml", 1186),
        (".github/workflows/publish.yaml", 620),
        (".gitignore", 18),
        ("CHANGELOG.md", 1140),
        ("Cargo.lock", 556),
        ("Cargo.toml", 1239),
        ("Cargo.toml.orig", 580),
        ("LICENSE-APACHE", 10_847),
        ("LICENSE-MIT", 1057),
        ("README.md", 1436),
        ("src/lib.rs", 6368),
        ("tests/xcrate.rs", 296),
    ];
    for (file, length) in files {
        let metadata = fs::metadata(tree.join(file)).unwrap();
        assert_eq!(metadata.len(), length, "{file}");
        assert!(metadata.permissions().readonly(), "{file}");
    }
    assert_eq!(
        Sha256::of(&fs::read(tree.join("src/lib.rs")).unwrap()).to_string(),
        "sha256:c09723e0890d15810374009e96b20bf0eb2f65f383006516f34db36240835c85"
    );
    assert_eq!(
        Sha256::of(&fs::read(tree.join("Cargo.toml")).unwrap()).to_string(),
        "sha256:281d508beb1fe3927cf03d3f2f8c9a5117b1e4fe97ae21b9026cf318e8c35273"
    );
    assert_eq!(
        unpack(&store, ("cfg-if", "1.0.4"), checksum(CFG_IF), &archive, 64 << 10).unwrap(),
        tree
    );
    assert_eq!(listed(&store), [name]);
    drop(fs::remove_dir_all(&store));
}

/// Contract: any executable mode bit makes an entry executable in its tree. No file retains a write bit, as
/// with Cargo extraction. A build script can then run a script of its package. Catches an executable script that loses
/// its bit, and a file that keeps a write bit. Oracle: the modes that the archive writes, with the write bits cleared.
#[cfg(unix)]
#[test]
fn an_executable_entry_stays_executable() {
    use std::os::unix::fs::PermissionsExt;
    let store = store("modes");
    let mut archive = Vec::new();
    for (path, mode) in [("p-1.0.0/Configure", 0o755), ("p-1.0.0/src/lib.rs", 0o644)] {
        archive.extend(header(path, b'0', 2, "", mode));
        archive.extend(b"ok");
        archive.resize(archive.len().div_ceil(512) * 512, 0);
    }
    archive.resize(archive.len() + 1024, 0);
    let archive = gzip(&archive);
    let tree = unpack(&store, ("p", "1.0.0"), Sha256::of(&archive), &archive, 4096).unwrap();
    for (file, executable) in [("Configure", true), ("src/lib.rs", false)] {
        let mode = fs::metadata(tree.join(file)).unwrap().permissions().mode();
        assert_eq!((mode & 0o100 != 0, mode & 0o222), (executable, 0), "{file}: {mode:o}");
    }
    drop(fs::remove_dir_all(&store));
}

/// Contract (overview §9.4): a published tree has a receipt at `receipts-v1/<the name of the tree>`. Holds
/// registry identity, archive SHA-256, and normalized entry tree digest (normalization 1). The body's BLAKE3 seals
/// it. The unpack computes the digest as it writes, with no second read. It is the digest of a walk of the tree, also
/// over an executable, an empty directory, and a hard link. Catches a receipt that names another registry or archive,
/// and a digest that misses an entry, a mode, or a directory, or takes another order. Oracle: store record layout,
/// archive SHA-256, and `Store::tree` of the published macOS tree. The literal records that tree digest for every
/// host.
#[test]
fn a_tree_has_the_receipt_of_its_registry_archive_and_entries() {
    let store = store("receipt");
    let mut archive = Vec::new();
    for (path, kind, body, link, mode) in [
        ("p-1.0.0/src/lib.rs", b'0', &b"pub fn f() {}"[..], "", 0o644),
        ("p-1.0.0/run.sh", b'0', b"exit 0", "", 0o755),
        ("p-1.0.0/empty/", b'5', b"", "", 0o755),
        ("p-1.0.0/src/copy.rs", b'1', b"", "p-1.0.0/src/lib.rs", 0o644),
    ] {
        archive.extend(header(path, kind, body.len() as u64, link, mode));
        archive.extend(body);
        archive.resize(archive.len().div_ceil(512) * 512, 0);
    }
    archive.resize(archive.len() + 1024, 0);
    let archive = gzip(&archive);
    let sha = Sha256::of(&archive);
    let tree = unpack(&store, ("p", "1.0.0"), sha, &archive, 4096).unwrap();
    let name = tree.file_name().unwrap().to_str().unwrap();
    let digest = "b3:d87ed616fe2d8d9cb23ea24f903c250be4b264dd2246f8535767aeda7756faed";
    #[cfg(unix)]
    assert_eq!(
        crate::store::Store::new(store.clone())
            .tree(&format!("src-v1/{name}"))
            .unwrap()
            .to_string(),
        digest
    );
    let record = fs::read(store.join("receipts-v1").join(name)).unwrap();
    let (head, rest) = record.split_at(10);
    let (body, seal) = rest.split_at(rest.len() - 32);
    assert_eq!((head, seal), (&b"sr-store\x06\x01"[..], &B3::of(body).as_bytes()[..]));
    let mut expected = Vec::new();
    expected.extend(9u64.to_le_bytes());
    expected.extend(b"crates-io");
    expected.extend(32u64.to_le_bytes());
    expected.extend(sha.as_bytes());
    expected.push(1);
    expected.extend(digest.parse::<B3>().unwrap().as_bytes());
    assert_eq!(body, expected);
    drop(fs::remove_dir_all(&store));
}

/// Contract: symbolic links read as their targets on each host. File and directory links precede their targets in the
/// stream. A link can name its target through another link, or go down and up again. The tree digest of the receipt
/// holds each link, so each host has one digest. On Windows, tree completion creates each link with its target's kind.
/// Hosts that refuse links receive copies of their targets. A copy of a directory holds its subdirectories and the
/// copies of its links. A link to a directory that holds it copies nothing. Catches Windows directory links created as
/// file links, which list only the link. Catches refused links failing extraction, digests recording copies instead of
/// links, and links resolved past another link. Catches copies that lose a subdirectory or a link, and copies that
/// never end. Oracle: target bytes and `Store::tree` of the published macOS tree, which reads links as links. The
/// literal records that tree digest for every host.
#[test]
fn a_link_reads_as_its_target_and_the_digest_holds_the_link() {
    let store = store("links");
    let archive = gzip(&tar(&[
        ("p-1.0.0/extra/g", b'2', b"", "f"),
        ("p-1.0.0/a/dir", b'2', b"", "../extra"),
        ("p-1.0.0/a/file", b'2', b"", "../extra/f"),
        ("p-1.0.0/b", b'2', b"", "a/../a/dir/f"),
        ("p-1.0.0/loop/self", b'2', b"", "."),
        ("p-1.0.0/extra/f", b'0', b"text", ""),
        ("p-1.0.0/extra/sub/h", b'0', b"deep", ""),
    ]));
    let tree = unpack(&store, ("p", "1.0.0"), Sha256::of(&archive), &archive, 4096).unwrap();
    for (read, bytes) in [
        ("a/file", &b"text"[..]),
        ("a/dir/f", b"text"),
        ("a/dir/g", b"text"),
        ("a/dir/sub/h", b"deep"),
        ("b", b"text"),
        ("extra/g", b"text"),
    ] {
        assert_eq!(fs::read(tree.join(read)).unwrap(), bytes, "{read}");
    }
    // Windows reads a file through a link of the kind of a file to a directory too, but lists only the link itself.
    let mut listed: Vec<_> = (fs::read_dir(tree.join("a/dir")).unwrap())
        .map(|entry| entry.unwrap().file_name())
        .collect();
    listed.sort();
    assert_eq!(listed, ["f", "g", "sub"]);
    let name = tree.file_name().unwrap().to_str().unwrap();
    let digest = "b3:d315083d61376fe136a850172702e34e73d10a8d93589401884e13e3cecf09a9";
    #[cfg(unix)]
    assert_eq!(
        crate::store::Store::new(store.clone())
            .tree(&format!("src-v1/{name}"))
            .unwrap()
            .to_string(),
        digest
    );
    // The tree digest is the last field of the body of the receipt, before its seal.
    let record = fs::read(store.join("receipts-v1").join(name)).unwrap();
    let (body, _) = record.split_at(record.len() - 32);
    let (_, held) = body.split_at(body.len() - 32);
    assert_eq!(held, digest.parse::<B3>().unwrap().as_bytes());
    drop(fs::remove_dir_all(&store));
}

/// Contract: rejects archives absent from the lock, truncated or altered archives, tree escapes, declared
/// bombs, and names that differ between hosts. Reports the cause and publishes nothing. Interrupted extraction leaves
/// nothing. Catches publication before checks, escaping paths or links, disk-filling archives, host-dependent trees,
/// and temporary directories surviving failures. Oracle: the unpack rules and the bound of Cargo (`MAX_UNPACK_SIZE`),
/// on archives written by hand.
#[test]
fn a_broken_archive_publishes_nothing() {
    let store = store("refuse");
    let crate_file =
        fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gzip/cfg-if-1.0.4.crate")).unwrap();
    let other = checksum(&"0".repeat(64));
    let cfg_if = ("cfg-if", "1.0.4");
    match unpack(&store, cfg_if, other, &crate_file, 4096) {
        Err(Refused::Checksum { expected, actual }) => assert_eq!((expected, actual), (other, checksum(CFG_IF))),
        result => panic!("{result:?}"),
    }
    let cut = &crate_file[..crate_file.len() / 2];
    assert!(matches!(
        unpack(&store, cfg_if, checksum(CFG_IF), cut, 4096),
        Err(Refused::Gzip(error)) if error.rule == "the input ends inside the member"
    ));
    let mut altered = crate_file.clone();
    let crc = altered.len() - 8;
    altered[crc] ^= 1;
    assert!(matches!(
        unpack(&store, cfg_if, checksum(CFG_IF), &altered, 4096),
        Err(Refused::Gzip(error)) if error.rule == "the CRC-32 of the member does not match its bytes"
    ));
    let file = b'0';
    let cases: Vec<(Entries<'_>, &str)> = vec![
        (
            vec![("p-1.0.0/../evil", file, b"x", "")],
            "has an empty, `.`, or `..` component",
        ),
        (
            vec![("p-1.0.0/./evil", file, b"x", "")],
            "has an empty, `.`, or `..` component",
        ),
        (
            vec![("/etc/evil", file, b"x", "")],
            "is outside the directory of its package",
        ),
        (
            vec![("q-1.0.0/evil", file, b"x", "")],
            "is outside the directory of its package",
        ),
        (
            vec![("p-1.0.0/a/l", b'2', b"", "../../outside")],
            "links outside the tree",
        ),
        (vec![("p-1.0.0/l", b'2', b"", "/etc/passwd")], "links outside the tree"),
        (vec![("p-1.0.0/l", b'2', b"", "./../outside")], "links outside the tree"),
        (
            vec![("p-1.0.0/h", b'1', b"", "p-1.0.0/none")],
            "links to no earlier file of the tree",
        ),
        (
            vec![("p-1.0.0/aux.rs", file, b"x", "")],
            "has a component that is a device name on Windows",
        ),
        (
            vec![("p-1.0.0/COM1", file, b"x", "")],
            "has a component that is a device name on Windows",
        ),
        (
            vec![("p-1.0.0/a.", file, b"x", "")],
            "has a component that ends with a dot or a space, which Windows drops",
        ),
        (
            vec![("p-1.0.0/a ", file, b"x", "")],
            "has a component that ends with a dot or a space, which Windows drops",
        ),
        (
            vec![("p-1.0.0/a:b", file, b"x", "")],
            "has a character that Windows reserves",
        ),
        (
            vec![
                ("p-1.0.0/src/lib.rs", file, b"x", ""),
                ("p-1.0.0/src/lib.rs", file, b"y", ""),
            ],
            "repeats a path",
        ),
        (
            vec![("p-1.0.0/Src", file, b"x", ""), ("p-1.0.0/src/lib.rs", file, b"y", "")],
            "has the path of another kind of entry, or differs from it only in case",
        ),
        (
            vec![("p-1.0.0/l/f", file, b"x", ""), ("p-1.0.0/L", b'2', b"", "l/f")],
            "has the path of another kind of entry, or differs from it only in case",
        ),
    ];
    for (entries, rule) in cases {
        let archive = gzip(&tar(&entries));
        match unpack(&store, ("p", "1.0.0"), Sha256::of(&archive), &archive, 100) {
            Err(Refused::Entry { rule: found, .. }) => assert_eq!(found, rule, "{entries:?}"),
            result => panic!("{entries:?}: {result:?}"),
        }
    }
    // A header that declares 600 MiB fails at the header, before a byte of its body.
    let mut bomb = header("p-1.0.0/zeros", file, 600 << 20, "", 0o644);
    bomb.resize(1024, 0);
    let bomb = gzip(&bomb);
    assert!(matches!(
        unpack(&store, ("p", "1.0.0"), Sha256::of(&bomb), &bomb, 100),
        Err(Refused::Bomb { bound }) if bound == 512 << 20
    ));
    // An unpack that stops midway, as at an interrupt, leaves nothing.
    let version = Version::parse("1.0.4").unwrap();
    let mut stopped = crate::sys::rt::Runtime::new()
        .unwrap()
        .run(async |context| {
            Unpack::new(
                context,
                &store,
                ("crates-io", "cfg-if", &version),
                checksum(CFG_IF),
                None,
            )
        })
        .unwrap();
    stopped.feed(&crate_file[..crate_file.len() / 2]).unwrap();
    drop(stopped);
    assert_eq!(listed(&store), Vec::<String>::new());
    drop(fs::remove_dir_all(&store));
}

/// Contract: paths that differ only in case unpack as Cargo unpacks them. A volume that keeps case holds each entry. A
/// volume that folds case holds the last with its name and bytes, and two directories merge. The receipt names each
/// entry of the archive on each host. Catches a refused archive, a second create that fails or keeps the first entry,
/// and a receipt that names the tree of its host. Oracle: tar 0.4 `Entry::unpack`, which Cargo runs, removes an
/// existing file and creates it again. The literal is `Store::tree` of the tree on a volume that keeps case
/// (case-sensitive APFS), which the test checks there.
#[test]
fn paths_that_differ_only_in_case_unpack_as_cargo_unpacks_them() {
    let store = store("case");
    fs::write(store.join("probe"), b"").unwrap();
    let folds = store.join("PROBE").exists();
    let file = b'0';
    let archive = gzip(&tar(&[
        ("p-1.0.0/README.md", file, b"first", ""),
        ("p-1.0.0/Readme.md", file, b"last", ""),
        ("p-1.0.0/Docs/a.md", file, b"a", ""),
        ("p-1.0.0/docs/b.md", file, b"b", ""),
    ]));
    let tree = unpack(&store, ("p", "1.0.0"), Sha256::of(&archive), &archive, 100).unwrap();
    let mut top: Vec<String> = (fs::read_dir(&tree).unwrap())
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    top.sort();
    if folds {
        assert_eq!(top, ["Docs", "Readme.md"]);
        assert_eq!(fs::read(tree.join("Readme.md")).unwrap(), b"last");
        assert_eq!(fs::read(tree.join("Docs/b.md")).unwrap(), b"b");
    } else {
        assert_eq!(top, ["Docs", "README.md", "Readme.md", "docs"]);
        assert_eq!(fs::read(tree.join("README.md")).unwrap(), b"first");
    }
    let name = tree.file_name().unwrap().to_str().unwrap();
    let record = fs::read(store.join("receipts-v1").join(name)).unwrap();
    let digest = B3::from_bytes(record[record.len() - 64..record.len() - 32].try_into().unwrap());
    if !folds {
        let walked = crate::store::Store::new(store.clone())
            .tree(&format!("src-v1/{name}"))
            .unwrap();
        assert_eq!(digest, walked);
    }
    assert_eq!(
        digest.to_string(),
        "b3:2cb9851ffa9ca4c21bf7ded3cacad8ccdb884a62be5cb3073e7c5a73b186b78c"
    );
    drop(fs::remove_dir_all(&store));
}

/// A loopback HTTP/1.1 origin serving `archive` at `/crate` and `large` at `/large`. Large responses use 4 KiB
/// writes, 1 ms apart. Other paths return 404. Counts requests.
fn origin(archive: Vec<u8>, large: Vec<u8>) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                while !matches!(reader.read_line(&mut String::new()), Ok(0 | 2) | Err(_)) {}
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let (status, body, piece): (_, &[u8], _) = match line.split_whitespace().nth(1) {
                    Some("/crate") => ("200 OK", &archive, archive.len()),
                    Some("/large") => ("200 OK", &large, 4096),
                    _ => ("404 Not Found", b"", 1),
                };
                let head = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n", body.len());
                let mut written = writer.write_all(head.as_bytes());
                for chunk in body.chunks(piece.max(1)) {
                    std::thread::sleep(std::time::Duration::from_millis(u64::from(piece < body.len())));
                    written = written.and_then(|()| writer.write_all(chunk));
                }
                if written.is_err() {
                    break;
                }
            }
        }
    });
    (port, requests)
}

/// Contract: an acquisition downloads the archive of a tree that the store lacks once, verifies it as it
/// streams, and publishes its tree. The next acquisition of the tree makes no request. A 404 publishes nothing. When
/// another process holds the lock of the tree, an acquisition waits, and takes the tree that the other process
/// publishes with no request. A lock that cannot be taken fails at once. Small network pieces feed in 256 KiB batches,
/// plus a short final batch, on file workers. The tree contains every byte once,
/// and the flow of the body counts each byte once. Catches per-acquisition or concurrent duplicate downloads and locks
/// shared by two versions. Catches a lock failure that waits as for a busy lock. Catches failed responses publishing,
/// lost, repeated, or truncated batches, and a miscounted flow. Oracle: origin request counts, the archive tree, and
/// each large-archive file's bytes. The test writes those bytes.
#[test]
fn an_archive_downloads_once_for_each_store() {
    use std::sync::atomic::Ordering;

    use super::{Failed, Source, acquire};
    use crate::sys::{
        net::client::{Config, Net},
        rt::Runtime,
    };
    let (first, second) = (store("acquire"), store("coalesce"));
    let archive =
        fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gzip/cfg-if-1.0.4.crate")).unwrap();
    let a: Vec<u8> = (0..520 * 1024).map(|at: u32| (at % 251) as u8).collect();
    let b = vec![b'b'; 5000];
    let large = gzip(&tar(&[("big-1.0.0/a", b'0', &a, ""), ("big-1.0.0/b", b'0', &b, "")]));
    let (port, requests) = origin(archive.clone(), large.clone());
    let net = Net::new(Config::default());
    let version = Version::parse("1.0.4").unwrap();
    let url = Source::Url(format!("http://127.0.0.1:{port}/crate"));
    let name = "cfg-if-1.0.4-9330f8b2ff13f34540b44e946ef35111";
    Runtime::new().unwrap().run(async |context| {
        let cfg_if = ("crates-io", "cfg-if", &version);
        let tree = acquire(context, &net, &first, cfg_if, checksum(CFG_IF), (&url, None))
            .await
            .unwrap();
        assert_eq!(tree, first.join("src-v1").join(name));
        assert_eq!(fs::metadata(tree.join("src/lib.rs")).unwrap().len(), 6368);
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        // The lock of a tree is its own, never one of each version that shares `cfg-if-1.0`.
        assert_eq!(listed(&first), [name.to_owned(), format!("{name}.lock")]);
        assert_eq!(
            acquire(context, &net, &first, cfg_if, checksum(CFG_IF), (&url, None))
                .await
                .unwrap(),
            tree
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        let missing = Source::Url(format!("http://127.0.0.1:{port}/missing"));
        let gone = acquire(
            context,
            &net,
            &first,
            ("crates-io", "gone", &version),
            checksum(CFG_IF),
            (&missing, None),
        )
        .await;
        assert!(matches!(gone, Err(Failed::Status(404))), "{gone:?}");
        assert!(
            !listed(&first)
                .iter()
                .any(|entry| entry.starts_with("gone-1.0.4") && !entry.ends_with(".lock"))
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        // A lock that cannot be taken fails the acquisition at once, with no request.
        let blocked = crate::store::source_dir("blocked", &version, &checksum(CFG_IF));
        fs::create_dir_all(first.join(format!("{blocked}.lock"))).unwrap();
        let refused = acquire(
            context,
            &net,
            &first,
            ("crates-io", "blocked", &version),
            checksum(CFG_IF),
            (&url, None),
        )
        .await;
        assert!(matches!(refused, Err(Failed::Refused(Refused::Io(_)))), "{refused:?}");
        assert_eq!(requests.load(Ordering::SeqCst), 2);

        // Another process holds the lock, then publishes the tree.
        let tree = second.join("src-v1").join(name);
        fs::create_dir_all(second.join("src-v1")).unwrap();
        let held = crate::sys::fs::lock_file(&tree.with_added_extension("lock")).unwrap();
        let (store, bytes) = (second.clone(), archive.clone());
        let other = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            unpack(&store, ("cfg-if", "1.0.4"), checksum(CFG_IF), &bytes, 4096).unwrap();
            drop(held);
        });
        assert_eq!(
            acquire(context, &net, &second, cfg_if, checksum(CFG_IF), (&url, None))
                .await
                .unwrap(),
            tree
        );
        other.join().unwrap();
        assert_eq!(requests.load(Ordering::SeqCst), 2);

        // Two batches of 256 KiB and a short last one.
        let pieces = Source::Url(format!("http://127.0.0.1:{port}/large"));
        let big = ("crates-io", "big", &Version::parse("1.0.0").unwrap());
        let tree = acquire(context, &net, &first, big, Sha256::of(&large), (&pieces, None))
            .await
            .unwrap();
        assert_eq!(
            (fs::read(tree.join("a")).unwrap(), fs::read(tree.join("b")).unwrap()),
            (a, b)
        );
        // The flow of a body counts each byte once.
        let mut body = super::Body::open(&net, &pieces, None).await.unwrap();
        let feeds: super::Feeds<Vec<usize>, Vec<usize>> = (
            |sizes, batch| {
                sizes.push(batch.chunks.iter().map(Vec::len).sum());
                Ok(())
            },
            Ok,
        );
        let (sizes, flow) = super::stream(context, &mut body, Vec::new(), feeds, super::Bound::Files)
            .await
            .unwrap();
        assert_eq!(
            (flow.received, sizes.iter().sum::<usize>()),
            (large.len() as u64, large.len())
        );
        assert!(
            sizes[..sizes.len() - 1].iter().all(|&size| size >= 256 << 10),
            "{sizes:?}"
        );
    });
    drop(fs::remove_dir_all(&first));
    drop(fs::remove_dir_all(&second));
}

/// Contract: the entries of an archive declare at most 512 MiB, or 20 times the length of the archive when that
/// is more. A file gives its length, and so does the `content-length` of a download. A head that declares more than
/// 512 MiB fails before its body, and a body longer than its `content-length` fails. Catches a lost archive length, a
/// download refused at exactly 512 MiB, an unchecked body length, or a cache file that grows after opening.
/// Oracle: the bounds of Cargo (`MAX_UNPACK_SIZE`,
/// `MAX_COMPRESSION_RATIO`) and responses written by hand.
#[test]
fn an_archive_length_bounds_its_entries_and_its_download() {
    use super::{Failed, Source, acquire};
    use crate::sys::{
        net::client::{Config, Net},
        rt::Runtime,
    };

    let store = store("length");
    // A gzip member whose first stored block holds a header of 600 MiB. Zeros follow, which break the next block.
    let mut head = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff, 0];
    head.extend(512u16.to_le_bytes());
    head.extend((!512u16).to_le_bytes());
    head.extend(header("big-1.0.0/zeros", b'0', 600 << 20, "", 0o644));
    // 20 times 31 MiB holds 600 MiB.
    let length: u64 = 31 << 20;
    let file = store.join("big.crate");
    fs::write(&file, &head).unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_len(length)
        .unwrap();
    let declared = |length: u64| format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n");
    let mut long = declared(length).into_bytes();
    long.extend(fs::read(&file).unwrap());
    let more = "HTTP/1.1 200 OK\r\ncontent-length: 1\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n\
                2\r\nab\r\n0\r\n\r\n";
    let port = raw(vec![
        ("/long".to_owned(), long),
        ("/over".to_owned(), declared((512 << 20) + 1).into_bytes()),
        ("/bound".to_owned(), declared(512 << 20).into_bytes()),
        ("/more".to_owned(), more.as_bytes().to_vec()),
    ]);
    let net = Net::new(Config::default());
    let version = Version::parse("1.0.0").unwrap();
    let url = |path: &str| Source::Url(format!("http://127.0.0.1:{port}{path}"));
    Runtime::new().unwrap().run(async |context| {
        let big = ("crates-io", "big", &version);
        let acquired =
            async |source: Source| acquire(context, &net, &store, big, Sha256::of(b""), (&source, None)).await;
        for source in [Source::File(file.clone()), url("/long")] {
            let refused = acquired(source).await;
            assert!(matches!(refused, Err(Failed::Refused(Refused::Gzip(_)))), "{refused:?}");
        }
        let over = acquired(url("/over")).await;
        assert!(
            matches!(over, Err(Failed::Length(declared)) if declared == (512 << 20) + 1),
            "{over:?}"
        );
        // A head of 512 MiB starts its body, which ends before its length.
        let bound = acquired(url("/bound")).await;
        assert!(matches!(bound, Err(Failed::Net(_))), "{bound:?}");
        let more = acquired(url("/more")).await;
        assert!(matches!(more, Err(Failed::Length(2))), "{more:?}");

        fs::write(&file, b"a").unwrap();
        let cached = Source::cached(&file).unwrap().unwrap();
        fs::write(&file, b"ab").unwrap();
        let grew = acquired(cached).await;
        assert!(matches!(grew, Err(Failed::Length(2))), "{grew:?}");
    });
    fs::remove_dir_all(&store).unwrap();
}

/// Contract: simultaneous unpacks share input capacity, including zero-byte entries.
/// Exhaustion reports SR0012 and leaves no tree. Completion and failure release their reservations.
/// Catches body-only admission, separate accounts per unpack, and charges that leak after cleanup.
/// Oracle: the input-class limit, empty fixture files, and store entries after each outcome.
#[test]
fn empty_entries_share_input_capacity_and_release_it() {
    use crate::sys::rt::Runtime;

    let store = store("input-capacity");
    let (first, second) = (store.join("first"), store.join("second"));
    let names: Vec<_> = (0..128).map(|index| format!("p-1.0.0/f{index:03}")).collect();
    let entries: Entries<'_> = names.iter().map(|path| (path.as_str(), b'0', &b""[..], "")).collect();
    let archive = gzip(&tar(&entries));
    let version = Version::parse("1.0.0").unwrap();
    Runtime::new().unwrap().run(async |context| {
        let _pressure = context.buffers().reserve((512 << 20) - (256 << 10)).unwrap();
        let start = |store: &Path| {
            Unpack::new(context, store, ("crates-io", "p", &version), Sha256::of(&archive), None).unwrap()
        };
        let mut one = start(&first);
        one.feed(&archive).unwrap();
        let mut two = start(&second);
        let error = two.feed(&archive).unwrap_err();
        assert!(matches!(&error, Refused::Io(error) if error.kind() == std::io::ErrorKind::OutOfMemory));
        let diagnostic = super::Failed::Refused(error).diagnostic("fixture.crate", |_| panic!("input failure"));
        assert_eq!(diagnostic.code, "SR0012");
        two.finish().unwrap_err();
        assert_eq!(listed(&second), Vec::<String>::new());
        let tree = one.finish().unwrap();
        for name in &names {
            assert_eq!(
                fs::read(tree.join(name.strip_prefix("p-1.0.0/").unwrap())).unwrap(),
                b""
            );
        }
        let mut retry = start(&second);
        retry.feed(&archive).unwrap();
        let tree = retry.finish().unwrap();
        for name in &names {
            assert_eq!(
                fs::read(tree.join(name.strip_prefix("p-1.0.0/").unwrap())).unwrap(),
                b""
            );
        }
        // Every writer has ended, so its full share can be reserved again.
        let _released = context.buffers().reserve(256 << 10).unwrap();
    });
    fs::remove_dir_all(store).unwrap();
}

/// Contract: retained name bytes and missing directory ancestors require input admission.
/// Equal file counts with short names fit. Longer names or nested parents exhaust the same available capacity.
/// Catches entry-count-only accounting and omitted ancestor names. Oracle: fixture paths and the input-class limit.
#[test]
fn names_and_parent_directories_take_input_capacity() {
    use crate::sys::rt::Runtime;

    let store = store("name-capacity");
    let version = Version::parse("1.0.0").unwrap();
    for (case, prefix, accepted) in [
        ("short", String::new(), true),
        ("long", "a".repeat(80), false),
        ("parents", "a/".repeat(25), false),
    ] {
        let names: Vec<_> = (0..160).map(|index| format!("p-1.0.0/{prefix}f{index:03}")).collect();
        let entries: Entries<'_> = names.iter().map(|path| (path.as_str(), b'0', &b""[..], "")).collect();
        let archive = gzip(&tar(&entries));
        let at = store.join(case);
        Runtime::new().unwrap().run(async |context| {
            let _pressure = context.buffers().reserve((512 << 20) - (192 << 10)).unwrap();
            let mut unpack =
                Unpack::new(context, &at, ("crates-io", "p", &version), Sha256::of(&archive), None).unwrap();
            if accepted {
                unpack.feed(&archive).unwrap();
                let tree = unpack.finish().unwrap();
                for name in &names {
                    assert_eq!(
                        fs::read(tree.join(name.strip_prefix("p-1.0.0/").unwrap())).unwrap(),
                        b""
                    );
                }
            } else {
                let error = unpack.feed(&archive).unwrap_err();
                assert!(
                    matches!(error, Refused::Io(error) if error.kind() == std::io::ErrorKind::OutOfMemory),
                    "{case}"
                );
                unpack.finish().unwrap_err();
                assert_eq!(listed(&at), Vec::<String>::new(), "{case}");
            }
            let _released = context.buffers().reserve(192 << 10).unwrap();
        });
    }
    fs::remove_dir_all(store).unwrap();
}

/// Contract: admission precedes directory creation and covers retained Windows link targets on each host.
/// Repeated directory headers retain no new entry. Catches admission after effects and an uncharged link queue.
/// Oracle: the unchanged temporary tree after each refusal and the input-class limit.
#[test]
fn refused_metadata_creates_no_entry() {
    use super::{Entry, Writer};
    use crate::sys::rt::Runtime;

    let store = store("metadata-effects");
    Runtime::new().unwrap().run(async |context| {
        let _pressure = context.buffers().reserve((512 << 20) - (72 << 10)).unwrap();
        let mut writer = Writer::new(context.buffers().clone(), &store, "draft", String::new(), 0).unwrap();
        let root = writer.root.as_ref().unwrap().clone();
        for _ in 0..100 {
            writer.entry(Entry::Directory { path: b"kept" }).unwrap();
        }
        let nested = format!("{}leaf", "new/".repeat(4096));
        let link = "kept/".repeat(4096);
        for entry in [
            Entry::File {
                path: nested.as_bytes(),
                size: 0,
                executable: false,
            },
            Entry::Symlink {
                path: b"link",
                target: link.as_bytes(),
            },
        ] {
            let error = writer.entry(entry).unwrap_err();
            assert!(matches!(error, Refused::Io(error) if error.kind() == std::io::ErrorKind::OutOfMemory));
            let entries: Vec<_> = fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(entries, ["kept"]);
        }
        drop(writer);
        assert!(!root.exists());
        let _released = context.buffers().reserve(72 << 10).unwrap();
    });
    fs::remove_dir_all(store).unwrap();
}
