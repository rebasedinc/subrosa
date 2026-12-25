//! Checksum log fuzz target. Covers verifier keys, signed notes, checkpoints, lookups, tiles, base64, and proof
//! trees. No input panics. A base64 text that decodes is the one text of its bytes. A lookup that reads gives entries
//! whose fields read again from their own text.

#![no_main]

use subrosa::{
    digest::Sha256,
    format::{
        base64,
        log::{AdvisorySet, Checkpoint, Entry, Key, Tile, Tree, WIDTH, leaf, lookup, review::Review},
    },
};

/// The key of `example.com/log` of the conformance test, which Go made from 32 bytes of 1.
const LOG: &str = "example.com/log+9be5d3c6+AYqI4910CfGV/VLbLTy6XXLKZwm/HZQSG/N0iAG0D29c";

/// A signed body has one header and no blank rows. Its parser must consume the final newline.
fn signed(body: &str, accepts: impl Fn(&str) -> bool) {
    if accepts(body) {
        assert!(!accepts(body.strip_suffix('\n').expect("missing final newline")));
        assert!(!accepts(&format!("{body}\n")));
        assert!(!accepts(&body.repeat(2)));
    }
}

fn run(data: &[u8]) {
    let Some((&choice, rest)) = data.split_first() else {
        return;
    };
    if choice == b'L' {
        use subrosa::format::log::link::{Calls, Link, apple_map, architectures, inventory, lld_map};
        drop(apple_map(rest, "aarch64-apple-darwin"));
        let _deployment = subrosa::format::log::elf::linux(
            &mut std::io::Cursor::new(rest),
            rest.len() as u64,
            "aarch64-unknown-linux",
            Some(("/lib/ld-linux-aarch64.so.1", 17)),
        );
        let _loads = subrosa::format::log::elf::loads(&mut std::io::Cursor::new(rest));
        let _image = architectures(&mut std::io::Cursor::new(rest), rest.len() as u64);
        if let Ok(text) = std::str::from_utf8(rest) {
            signed(text, |s| Link::parse(s).is_ok());
            signed(text, |s| Calls::parse(s).is_ok());
            drop(inventory(text));
            for windows in [false, true] {
                drop(lld_map(text, windows));
            }
        }
        return;
    }
    if choice == b'R' {
        if let Ok(body) = std::str::from_utf8(rest) {
            signed(body, |s| Review::parse(s).is_ok());
        }
        return;
    }
    if choice == b'A' {
        if let Ok(body) = std::str::from_utf8(rest) {
            signed(body, |s| AdvisorySet::parse(s).is_ok());
        }
        return;
    }
    if choice == b'T' {
        let Ok(rows) = std::str::from_utf8(rest) else {
            return;
        };
        let Some(key) = rows.split_once(' ').and_then(|(digest, _)| digest.parse().ok()) else {
            return;
        };
        let body = format!("subrosa-team-v1 {} ci\n{rows}", subrosa::format::trace::OBSERVATION);
        if let Ok(record) = subrosa::format::team::Manifest::parse(&body, "ci", &key) {
            assert_eq!(record.text("ci").expect("a decoded record encodes"), body);
        }
        return;
    }
    if choice == b'W' {
        if let Some(at) = rest.iter().position(|byte| *byte == b'\n')
            && let Ok(policy) = std::str::from_utf8(&rest[..at])
            && let Ok(log) = subrosa::source::Log::parse(policy)
        {
            let _ = log.verify_checkpoint(&rest[at + 1..]);
        }
        return;
    }
    if choice == b'O' {
        if let Some((size, manifest)) = rest.split_first_chunk::<8>() {
            let _ = subrosa::format::team::oci_layer(manifest, u64::from_le_bytes(*size));
        }
        return;
    }
    let text = String::from_utf8_lossy(rest);
    match choice % 5 {
        0 => {
            if let Some(bytes) = base64::decode(&text) {
                assert_eq!(base64::encode(&bytes), text, "a second text of the same bytes");
            }
        }
        1 => drop(Key::parse(&text)),
        2 => {
            let key = Key::parse(LOG).expect("the key of the test reads");
            if Checkpoint::read(&text, &key).is_ok() {
                assert!(
                    key.open(&text).is_ok(),
                    "a checkpoint of a note that its key does not open"
                );
            }
        }
        3 => {
            if let Ok(entries) = lookup(&text) {
                for (_, entry) in entries {
                    let line = format!(
                        "{} {} {} {} {}",
                        entry.name,
                        entry.version,
                        entry.checksum.hex().digits(64),
                        entry.time,
                        entry.publisher
                    );
                    assert_eq!(Entry::read(&line), Ok(entry), "an entry that does not read again");
                    let bytes = format!("{line}\n");
                    assert_eq!(
                        leaf(&entry),
                        Sha256::leaf(bytes.as_bytes()),
                        "a leaf of other bytes than its line"
                    );
                }
            }
        }
        _ => tree(rest),
    }
}

/// The first 8 bytes give the tree size. The next 8 bytes give the root index. The rest supplies tiles.
fn tree(data: &[u8]) {
    let number = |bytes: Option<&[u8]>| bytes.and_then(|bytes| bytes.try_into().ok()).map(u64::from_le_bytes);
    let (Some(size), Some(index)) = (number(data.get(..8)), number(data.get(8..16))) else {
        return;
    };
    let size = size % (1 << 40);
    let mut tree = Tree::new(size);
    let index = index % size.max(1);
    for (at, chunk) in data
        .get(16..)
        .unwrap_or_default()
        .chunks(32 * usize::from(WIDTH))
        .enumerate()
    {
        let tile = Tile {
            level: u8::try_from(at % 3).unwrap_or(0),
            index: u64::try_from(at / 3).unwrap_or(0),
            width: u16::try_from(chunk.len() / 32).unwrap_or(WIDTH).max(1),
        };
        if let Ok(hashes) = tile.hashes(chunk) {
            tree.put(tile, hashes);
        }
    }
    drop(tree.root_with(index, Sha256::leaf(b"")));
    drop(tree.root_of(index));
}

libfuzzer_sys::fuzz_target!(|data: &[u8]| run(data));
