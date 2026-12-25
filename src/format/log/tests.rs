use std::{fs, path::PathBuf};

use super::{Broken, Checkpoint, Entry, Key, Publisher, Tile, Tree, WIDTH, leaf, lookup};
use crate::{digest::Sha256, format::base64};

/// The verifier key that Go's `note.GenerateKey` makes for `example.com/log` from 32 bytes of 1 (`SOURCE.md`).
const LOG: &str = "example.com/log+9be5d3c6+AYqI4910CfGV/VLbLTy6XXLKZwm/HZQSG/N0iAG0D29c";

/// The verifier key that Go makes for `witness.example` from 32 bytes of 2.
const WITNESS: &str = "witness.example+749679f8+AYE5dw6ofRdfVqNUZsNMfszLjYqRtO43ol32D1uPybOU";

/// A checkpoint of a tree of 3 leaves with a root of zeros, as Go's `note.Sign` signs it with both keys.
const SIGNED: &str = "example.com/log\n3\nAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n\n\
    \u{2014} example.com/log m+XTxoc05KukqXpRNqhWoWMPliWEtU7cQRZGzadKZp01G8tA5UH1lii5i3jpAc9O7kWxefLMAto6I1FbtDhej5Ty7As=\n\
    \u{2014} witness.example dJZ5+FLppzLSPSPk/pV9OCbnYqiVPBd/5z8CsYj3qvIY/dhqdxW0skdgIM/csAPB4rczxbz+DhWmfMYiPP+3zxqJqQM=\n";

/// The key of `sum.golang.org`, as Go 1.27.3 ships it (`cmd/go/internal/modfetch/key.go`).
const GO: &str = "sum.golang.org+033de0ae+Ac4zctda0e5eza+HJyk9SxEdh+s3Ux18htTTAD8OuAn8";

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/log")
        .join(name)
}

/// Contract (C2SP signed-note): a key opens a note that it signs and gives its text, whatever other signatures the note
/// holds. A line of another key ID belongs to another key, also with the same name. A note that it did not sign, a text
/// that changed, and a note that breaks the form fail, each with its rule. A key does not parse when its ID is not the
/// hash of its name and data, or when its name holds a space. Catches verification over wrong bytes, misplaced key IDs,
/// accepted signatures from other keys, and skipped malformed lines. Oracle: Go's `golang.org/x/mod/sumdb/note`
/// (vendored in Go 1.27.3), which made both keys and the note from fixed seeds.
#[test]
fn a_key_opens_a_note_as_go_signs_it() {
    let (log, witness) = (Key::parse(LOG).unwrap(), Key::parse(WITNESS).unwrap());
    let text = "example.com/log\n3\nAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n";
    assert_eq!(log.open(SIGNED), Ok(text));
    assert_eq!(witness.open(SIGNED), Ok(text));
    let renamed = SIGNED.replacen("\u{2014} witness.example", "\u{2014} example.com/log", 1);
    assert_eq!(log.open(&renamed), Ok(text));
    assert_eq!(log.name(), "example.com/log");
    // A writer makes the same key and the same signature line from the key and the signature.
    assert_eq!(Key::of("example.com/log", log.key).unwrap().to_string(), LOG);
    let line = SIGNED.lines().nth(4).unwrap();
    let signature = base64::decode(line.rsplit_once(' ').unwrap().1).unwrap();
    assert_eq!(log.line(signature[4..].try_into().unwrap()), format!("{line}\n"));
    let (head, signatures) = SIGNED.split_once("\n\n").unwrap();
    let (first, second) = signatures.split_once('\n').unwrap();
    let alone = format!("{head}\n\n{second}");
    assert_eq!(
        log.open(&alone),
        Err(Broken("the key of the log did not sign the note"))
    );
    let changed = SIGNED.replacen('3', "4", 1);
    assert_eq!(
        log.open(&changed),
        Err(Broken("the signature of the key of the log does not verify"))
    );
    let broken = [
        (
            SIGNED.replace("\n\n", "\n"),
            "a note has no blank line before its signatures",
        ),
        (
            SIGNED.trim_end().to_owned(),
            "the signatures of a note do not end with a newline",
        ),
        (
            format!("{head}\n\n{}\n", first.replacen('\u{2014}', "-", 1)),
            "a signature line is not `\u{2014} <name> <signature>`",
        ),
        (
            format!("{head}\n\n\u{2014} example.com/log m+X=\n"),
            "a signature is not base64",
        ),
        (
            format!("{head}\n\n\u{2014} example.com/log AAA=\n"),
            "a signature has no key ID",
        ),
        (
            SIGNED.replacen("3\n", "3\r\n", 1),
            "the text of a note holds a control character",
        ),
    ];
    for (note, rule) in broken {
        assert_eq!(log.open(&note), Err(Broken(rule)), "{note:?}");
    }
    let keys = [
        (
            LOG.replacen("9be5d3c6", "9be5d3c7", 1),
            "the key ID of a key is not the hash of its name and data",
        ),
        (
            LOG.replacen("9be5d3c6", "9BE5D3C6", 1),
            "the key ID of a key is not 8 lowercase hex digits",
        ),
        (
            LOG.replacen("+AYqI", "+AoqI", 1),
            "a key is not of Ed25519, the algorithm 1",
        ),
        (
            "example.com/log+9be5d3c6".to_owned(),
            "a key is `<name>+<key ID>+<data>`",
        ),
        (
            LOG.replacen("example.com/log", "", 1),
            "the name of a key is empty, or holds a space or a control character",
        ),
        (
            LOG.replacen("example.com/log", "example.com log", 1),
            "the name of a key is empty, or holds a space or a control character",
        ),
    ];
    for (key, rule) in keys {
        assert_eq!(Key::parse(&key), Err(Broken(rule)), "{key}");
    }
}

/// Contract (C2SP tlog-checkpoint): a verified checkpoint yields its origin, tree size, and root hash.
/// It names the key's log. Catches sizes or roots read from incorrect lines, leading zeros permitting alternative
/// spellings, and keys accepting checkpoints from another log. Oracle: the note of Go above, and the root of zeros
/// that it signs, by hand.
#[test]
fn a_checkpoint_gives_the_tree_of_its_log() {
    let log = Key::parse(LOG).unwrap();
    let checkpoint = Checkpoint::read(SIGNED, &log).unwrap();
    assert_eq!(
        checkpoint,
        Checkpoint {
            origin: "example.com/log".to_owned(),
            size: 3,
            root: Sha256::from_bytes([0; 32]),
        }
    );
    let witness = Key::parse(WITNESS).unwrap();
    assert_eq!(
        Checkpoint::read(SIGNED, &witness),
        Err(Broken("the checkpoint names another log than its key"))
    );
}

/// The tree and the root of the checkpoint of `sum.golang.org` in the fixtures, with each tile of the fixtures.
fn go() -> (Tree, Sha256) {
    let note = fs::read_to_string(fixture("go/checkpoint")).unwrap();
    let text = Key::parse(GO).unwrap().open(&note).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let root = base64::decode(lines[2]).unwrap().try_into().unwrap();
    let mut tree = Tree::new(lines[1].parse().unwrap());
    for entry in walk(&fixture("go/tile")) {
        let relative = entry
            .strip_prefix(fixture("go"))
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let (level, index, width) = parse_path(&relative);
        let tile = Tile { level, index, width };
        assert_eq!(tile.path(), relative);
        tree.put(tile, tile.hashes(&fs::read(&entry).unwrap()).unwrap());
    }
    (tree, Sha256::from_bytes(root))
}

/// Each file under `dir`.
fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => files.extend(walk(&path)),
            false => files.push(path),
        }
    }
    files
}

/// The level, the index, and the width of the tile at `path`, read by hand from its groups.
fn parse_path(path: &str) -> (u8, u64, u16) {
    let (path, width) = match path.split_once(".p/") {
        Some((path, width)) => (path, width.parse().unwrap()),
        None => (path, WIDTH),
    };
    let mut parts = path.split('/').skip(1);
    let level = parts.next().unwrap().parse().unwrap();
    let index = parts.fold(0, |index, group| {
        index * 1000 + group.trim_start_matches('x').parse::<u64>().unwrap()
    });
    (level, index, width)
}

/// Contract (RFC 6962 and C2SP tlog-tiles): tiles and an entry hash reconstruct the signed root for an entry at its
/// stated index. The tiles of a newer tree give the root of an older one, which proves that the older tree is a prefix
/// of the newer. Catches tree splits other than the largest power of two, wrong node or leaf prefixes, reversed child
/// order, misplaced tile hashes, and wrong partial-tile widths. Oracle: the `sum.golang.org` checkpoints of 69,819,052
/// and 69,808,852 records, lookups 0 and 28,818,796, and their tiles (`SOURCE.md`).
#[test]
fn a_record_of_go_proves_against_the_checkpoint_of_go() {
    let (mut tree, root) = go();
    for (index, record) in [(0, "go/record-0"), (28_818_796, "go/record-28818796")] {
        let entry = Sha256::leaf(&fs::read(fixture(record)).unwrap());
        assert_eq!(tree.root_with(index, entry), Ok(root), "{record}");
        let other = Sha256::leaf(b"golang.org/x/text v0.3.1 h1:x\n");
        assert_ne!(tree.root_with(index, other), Ok(root));
    }
    let older = fs::read_to_string(fixture("go/older")).unwrap();
    let lines: Vec<&str> = older.lines().collect();
    let size: u64 = lines[1].parse().unwrap();
    let root: [u8; 32] = base64::decode(lines[2]).unwrap().try_into().unwrap();
    assert_eq!(tree.root_of(size), Ok(Sha256::from_bytes(root)));
}

/// Contract: a proof names each missing tile once. Tree size determines tile widths. One pass
/// finds all requests. A full tile path has no width, and a partial one has `.p/<W>`. Catches a tile asked twice, a
/// partial tile asked as full, and a path with its groups out of order. Oracle: the example `x001/x234/067` of C2SP
/// tlog-tiles, and the tiles by hand. A tree of 70,000 leaves is subtrees of 65,536, 4,096, 256, and 112 leaves.
/// Level 0 has 273 full tiles and a partial tile of 112 hashes. Level 1 has 273 hashes: one full tile and 17
/// remaining hashes. Level 2 has one hash. The last leaf needs the partial tile of 112 hashes. It also needs 4,096-
/// and 256-leaf subtrees from level 1's partial tile, and the 65,536-leaf subtree from level 2. Leaf 5 needs the full
/// tiles under the first subtree in place of level 2.
#[test]
fn a_proof_names_each_tile_that_it_lacks() {
    let tile = |level, index, width| Tile { level, index, width };
    let paths = [
        (tile(0, 0, WIDTH), "tile/0/000"),
        (tile(0, 1_234_067, WIDTH), "tile/0/x001/x234/067"),
        (tile(2, 1000, 5), "tile/2/x001/000.p/5"),
    ];
    for (tile, path) in paths {
        assert_eq!(tile.path(), path);
    }
    assert_eq!(tile(1, 3, 17).full(), tile(1, 3, WIDTH));
    let mut tree = Tree::new(70_000);
    let missing = tree.root_with(69_999, Sha256::leaf(b"")).unwrap_err();
    assert_eq!(missing, vec![tile(0, 273, 112), tile(1, 1, 17), tile(2, 0, 1)]);
    let missing = tree.root_with(5, Sha256::leaf(b"")).unwrap_err();
    assert_eq!(
        missing,
        vec![tile(0, 0, WIDTH), tile(0, 273, 112), tile(1, 0, WIDTH), tile(1, 1, 17)]
    );
    assert_eq!(tree.root_of(0), Ok(Sha256::of(b"")));
    let short = tile(0, 273, 112).hashes(&[0; 32]);
    assert_eq!(short, Err(Broken("a tile is not 32 bytes for each of its hashes")));
    assert_eq!(
        tile(0, 273, 1).hashes(&[7; 8192]).unwrap(),
        vec![Sha256::from_bytes([7; 32])]
    );
}

/// Contract: an entry is `<name> <version> <sha256> <time> <publisher>`, and its leaf hashes
/// the line with its newline. A lookup gives each entry with its index, in the order of the log, one for each
/// version. Catches publishers cut at their first space, an empty version, alternative time or checksum spellings,
/// unordered lookups, and duplicate versions. Also catches leaf hashes over bytes other than the entry line. Oracle:
/// the form of the checksum log, and `Sha256::leaf` of the line written by hand.
#[test]
fn a_lookup_gives_each_entry_in_the_order_of_the_log() {
    let sum = "a".repeat(64);
    let text = format!(
        "4 serde 1.0.0 {sum} 1700000000 token\n9 serde 1.0.1 {sum} 1700000100 github serde-rs/serde .github/workflows/publish.yml\n"
    );
    let entries = lookup(&text).unwrap();
    assert_eq!(entries.len(), 2);
    let (index, entry) = entries[1];
    assert_eq!(index, 9);
    assert_eq!(
        entry,
        Entry {
            name: "serde",
            version: "1.0.1",
            checksum: format!("sha256:{sum}").parse().unwrap(),
            time: 1_700_000_100,
            publisher: "github serde-rs/serde .github/workflows/publish.yml",
        }
    );
    assert_eq!(
        entry.publisher(),
        Publisher::Trusted {
            issuer: "github",
            repository: "serde-rs/serde",
            workflow: ".github/workflows/publish.yml",
        }
    );
    let line = format!("serde 1.0.1 {sum} 1700000100 github serde-rs/serde .github/workflows/publish.yml\n");
    assert_eq!(leaf(&entry), Sha256::leaf(line.as_bytes()));
    assert_eq!(lookup(""), Ok(Vec::new()));
    let broken = [
        (text.trim_end().to_owned(), "a lookup does not end with a newline"),
        (text.replacen("9 ", "4 ", 1), "the indexes of a lookup do not increase"),
        (
            text.replacen("1.0.1", "1.0.0", 1),
            "a lookup holds two entries of one version",
        ),
        (
            text.replacen("4 ", "04 ", 1),
            "the index of a lookup line is no decimal number",
        ),
        (
            text.replacen("1700000000", "01700000000", 1),
            "the time of an entry is no decimal number",
        ),
        (
            text.replacen(&sum, &"A".repeat(64), 1),
            "the checksum of an entry is not 64 lowercase hex digits",
        ),
        (
            text.replacen(" token", " github x", 1),
            "the publisher evidence of an entry is malformed",
        ),
        (
            text.replacen(" token", "", 1),
            "an entry is `<name> <version> <sha256> <time> <publisher>`",
        ),
        (
            text.replacen("serde 1.0.0", "serde ", 1),
            "an entry has an empty name or version, or a control character",
        ),
    ];
    for (text, rule) in broken {
        assert_eq!(lookup(&text), Err(Broken(rule)), "{text}");
    }
}

/// Contract: `token` after a trusted publish is weaker, and so is a trusted publish from another
/// repository or issuer. A new workflow in one repository is as strong. Catches a filter that compares workflows, or
/// that takes a token after a trusted publish. Oracle: the rule of the checksum log, by hand.
#[test]
fn a_publisher_is_weaker_after_a_trusted_publish() {
    let read = |text| Publisher::read(text).unwrap();
    let trusted = read("github serde-rs/serde publish.yml");
    let cases = [
        ("token", Some("a token publish after a trusted publish")),
        ("github serde-rs/serde release.yml", None),
        (
            "github dtolnay/serde publish.yml",
            Some("a trusted publish from another repository"),
        ),
        (
            "gitlab serde-rs/serde publish.yml",
            Some("a trusted publish from another repository"),
        ),
    ];
    for (text, weaker) in cases {
        assert_eq!(read(text).weaker(&trusted), weaker, "{text}");
    }
    let sha = "00112233445566778899aabbccddeeff00112233";
    let from_api = format!("pub-v1 - github serde-rs/serde 321 {sha}");
    let api = read(&from_api);
    assert_eq!(
        api,
        Publisher::Observed {
            account: None,
            build: Some(super::PublishedBuild {
                provider: "github",
                repository: "serde-rs/serde",
                run: 321,
                commit: sha,
            }),
        },
    );
    let account = read("pub-v1 42");
    assert_eq!(
        account,
        Publisher::Observed {
            account: Some(42),
            build: None
        }
    );
    assert_eq!(api.weaker(&trusted), None);
    assert_eq!(trusted.weaker(&api), None);
    assert_eq!(
        account.weaker(&api),
        Some("no trusted publisher evidence after a trusted publish")
    );
    assert_eq!(
        read("pub-v1 -").weaker(&trusted),
        Some("no trusted publisher evidence after a trusted publish")
    );
    for bad in ["pub-v1 0", "pub-v1 01", "pub-v1 42 ", "pub-v1 - github a/b 7 bogus"] {
        assert_eq!(Publisher::read(bad), None, "{bad}");
    }
    assert_eq!(trusted.weaker(&read("token")), None);
    assert_eq!(Publisher::read("GitHub a/b c"), None);
}

/// An ambiguous signed source set could let the publisher and the consumer select different archives.
#[test]
fn signed_advisories_require_canonical_sources_and_freshness_fields() {
    use super::AdvisorySet;
    let header = "subrosa-advisories-v1 ci 9 1 10\n";
    let row = "https://a.example/db aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
    let body = format!("{header}{row}");
    let set = AdvisorySet::parse(&body).unwrap();
    assert_eq!(
        (set.publisher, set.sequence, set.observed, set.expires),
        ("ci", 9, 1, 10)
    );
    assert_eq!(set.sources[0].0, "https://a.example/db");
    for bad in [
        header.to_owned(),
        body.trim_end().to_owned(),
        format!("{body}{row}"),
        format!("{body}{}", row.replace("a.example", "0.example")),
        body.replace("v1", "v2"),
        body.replace("ci ", "ci  "),
        body.replace("9 1", "0 1"),
        body.replace("9 1", "09 1"),
        body.replace("1 10", "10 10"),
        body.replace("https:", "http:"),
        body.replace("a.example", "user@a.example"),
        body.replace("/db", "/db?key=value"),
        body.replace("aaaa", "AAaa"),
        body.replace("abcdef", "abcde"),
        body.replace('\n', "\r\n"),
    ] {
        assert!(AdvisorySet::parse(&bad).is_err(), "{bad:?}");
    }
}

/// A malformed review must never authorize a different archive or a different set of criteria.
#[test]
fn version_review_binds_one_archive_and_canonical_criteria() {
    use super::review::Review;
    let body = format!(
        "subrosa-audit-v1 ci 1 10\nY3JhdGVzLWlv cfg-if MS4wLjQ= {} deploy,run {}\n",
        "93".repeat(32),
        "04".repeat(32)
    );
    let review = Review::parse(&body).unwrap();
    assert_eq!((review.auditor, review.observed, review.expires), ("ci", 1, 10));
    assert_eq!((review.origin.as_str(), review.package), ("crates-io", "cfg-if"));
    assert_eq!(review.version.to_string(), "1.0.4");
    assert_eq!(review.criteria, ["deploy", "run"]);
    assert_eq!(review.archive, Sha256::from_bytes([0x93; 32]));
    assert_eq!(review.evidence, Sha256::from_bytes([4; 32]));
    for bad in [
        body.replace("1 10", "01 10"),
        body.replace("1 10", "10 10"),
        body.replace("ci ", "ci  "),
        body.replace("cfg-if", "../cfg-if"),
        body.replace("Y3JhdGVzLWlv", "aHR0cDovL2E="),
        body.replace("LjQ=", "LjR="),
        body.replace("deploy,run", "run,deploy"),
        body.replace("deploy,run", "run,run"),
        body.replace("9393", "aB"),
        body.trim_end().to_owned(),
        format!("{body}\n"),
    ] {
        assert!(Review::parse(&bad).is_err(), "{bad:?}");
    }
}

/// Rust string literals can contain non-UTF-8 bytes. They must not hide an invalid link input.
#[test]
fn apple_map_checks_object_numbers_even_for_raw_literals() {
    use super::link::apple_map;
    let mut map = b"# Path: app\n# Arch: arm64\n# Object files:\n[  0] linker synthesized\n[  1] app.o\n\
        # Sections:\n# Symbols:\n0x1000 0x02 [  1] literal string: \xc0\x03\n\n# Dead Stripped Symbols:\n"
        .to_vec();
    let target = "aarch64-apple-darwin";
    assert_eq!(
        apple_map(&map, target).unwrap().into_values().collect::<Vec<_>>(),
        ["app.o"]
    );
    let last = map.iter().rposition(|&b| b == b']').unwrap();
    map[last - 1] = b'2';
    apple_map(&map, target).unwrap_err();
}

/// A Windows link can exceed 32 MiB of symbols. Keep every input even when the map repeats symbol rows.
#[test]
fn lld_maps_keep_the_inputs_for_the_selected_image() {
    use super::link::{architectures, lld_map};
    for (header, map, target, input, windows) in [
        (
            include_bytes!("../../../fuzz/corpus/log/seed-header-elf").as_slice(),
            include_str!("../../../fuzz/corpus/log/seed-lld-elf"),
            "x86_64-unknown-linux",
            "input.a(input.o)",
            false,
        ),
        (
            include_bytes!("../../../fuzz/corpus/log/seed-header-pe").as_slice(),
            include_str!("../../../fuzz/corpus/log/seed-lld-pe"),
            "x86_64-pc-windows-msvc",
            "input.o",
            true,
        ),
    ] {
        let image = &header[1..];
        assert_eq!(
            architectures(&mut std::io::Cursor::new(image), image.len() as u64).unwrap(),
            (target, None)
        );
        let mut map = map.strip_prefix('L').unwrap().to_owned();
        if windows {
            let symbol = format!("00001020 00000000     0                 {}\n", "s".repeat(4096));
            map.reserve_exact(symbol.len() * 8192);
            for _ in 0..8192 {
                map.push_str(&symbol);
            }
        }
        let mut inputs = lld_map(&map, windows).unwrap().into_values().collect::<Vec<_>>();
        inputs.sort_unstable();
        assert_eq!(inputs, [input, "main.o"]);
        lld_map(&map, !windows).unwrap_err();
    }
}

/// A stored executable can name newer glibc symbols even with the right machine and interpreter.
/// The ELF64 layout below has no sections. DT_VERNEED names GLIBC_2.18 through a mapped virtual address.
#[test]
fn deployment_reads_loader_tables_and_rejects_an_excess_version() {
    let mut image = [0u8; 480];
    image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    image[16] = 3;
    image[18] = 183;
    image[32] = 64;
    image[54] = 56;
    image[56] = 3;
    for (row, kind, offset, size) in [(64, 1u8, 0u64, 480u64), (120, 3, 240, 27), (176, 2, 272, 96)] {
        image[row] = kind;
        image[row + 8..row + 16].copy_from_slice(&offset.to_le_bytes());
        image[row + 16..row + 24].copy_from_slice(&(offset + 4096).to_le_bytes());
        image[row + 32..row + 40].copy_from_slice(&size.to_le_bytes());
    }
    let loader = "/lib/ld-linux-aarch64.so.1";
    image[240..266].copy_from_slice(loader.as_bytes());
    for (at, tag, value) in [
        (272, 1u64, 1u64),
        (288, 5, 4096 + 368),
        (304, 10, 32),
        (320, 0x6fff_fffe, 4096 + 400),
        (336, 0x6fff_ffff, 1),
    ] {
        image[at..at + 8].copy_from_slice(&tag.to_le_bytes());
        image[at + 8..at + 16].copy_from_slice(&value.to_le_bytes());
    }
    image[369..390].copy_from_slice(b"libc.so.6\0GLIBC_2.18\0");
    image[400] = 1;
    image[402] = 1;
    image[404] = 1;
    image[408] = 16;
    image[424] = 11;
    let check = |bytes: &[u8], floor| {
        super::elf::linux(
            &mut std::io::Cursor::new(bytes),
            bytes.len() as u64,
            "aarch64-unknown-linux",
            Some((loader, floor)),
        )
    };
    assert_eq!(check(&image, 18), Ok(()));
    assert_eq!(
        check(&image, 17),
        Err(Broken("a required symbol exceeds the glibc baseline"))
    );
    image[244] = b'X';
    assert_eq!(check(&image, 18), Err(Broken("wrong ELF interpreter")));
    image[244] = b'/';
    image[424] = 32;
    assert_eq!(check(&image, 18), Err(Broken("invalid ELF deployment metadata")));
}

/// A program has something to load when it has an entry point, code, or data in a segment of its own. Catches a check that
/// refuses a right program, which then does not build, and one that takes the headers of a linker for a program.
/// Oracle: the places of the ELF gABI, and the segments that `readelf` gives for programs of `rust-lld` for
/// `thumbv6m-none-eabi`, `aarch64-unknown-none` and `x86_64-unknown-none`, with and with no entry point.
#[test]
fn a_program_that_holds_only_the_tables_of_the_linker_has_nothing_to_load() {
    let image = |(class, order): (u8, u8), (kind, entry): (u64, u64), segments: &[[u64; 4]]| {
        let mut image = vec![0; 1024];
        let mut put = |at: usize, size: usize, value: u64| match order {
            1 => image[at..at + size].copy_from_slice(&value.to_le_bytes()[..size]),
            _ => image[at..at + size].copy_from_slice(&value.to_be_bytes()[8 - size..]),
        };
        put(16, 2, kind);
        let (word, table, rows, size, places) = match class {
            1 => (4, 28, 44, 32, [0, 24, 4, 16]),
            _ => (8, 32, 56, 56, [0, 4, 8, 32]),
        };
        put(24, word, entry);
        put(table, word, 64);
        put(rows, 2, segments.len() as u64);
        for (row, segment) in segments.iter().enumerate() {
            for (at, (place, value)) in places.iter().zip(segment).enumerate() {
                put(64 + row * size + place, if at < 2 { 4 } else { word }, *value);
            }
        }
        image[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', class, order]);
        image
    };
    let loads = |image: &[u8]| super::elf::loads(&mut std::io::Cursor::new(image));
    // Each segment: its kind, its flags, its place in the file, and its size there.
    let (headers, stack) = ([1, 4, 0, 0x94], [0x6474_e551, 6, 0, 0]);
    let (table, dynamic) = ([1, 6, 0x1d8, 0xa0], [2, 6, 0x1d8, 0xa0]);
    for format in [(1, 1), (1, 2), (2, 1), (2, 2)] {
        for (start, segments, expected) in [
            ((2, 0), &[headers, stack][..], false),
            ((3, 0), &[headers, table, dynamic], false),
            ((2, 0), &[headers, [1, 6, 0x1_0000, 0]], false),
            ((2, 0), &[headers, [1, 5, 0xe4, 2]], true),
            ((2, 0), &[[1, 5, 0, 0x94]], true),
            ((2, 0), &[headers, [1, 4, 0x1_0000, 0x40]], true),
            ((2, 0x1_0000), &[headers], true),
            ((1, 0), &[], true),
        ] {
            let found = loads(&image(format, start, segments));
            assert_eq!(found, expected, "{format:?} {start:?} {segments:x?}");
        }
        assert!(loads(&image(format, (2, 0), &[headers, stack])[..100]), "{format:?}");
    }
    assert!(loads(b"") && loads(&b"!<arch>\n".repeat(16)));
}
