//! The registry of subrosa: the writer of a checksum log.
//!
//! ```text
//! registry log <dir> <origin> <entries> < seed-file
//! ```
//!
//! It writes each entry of `<entries>` into `<dir>`, in file order.
//! The output holds tiles, sparse package lookups, and a signed checkpoint.
//! Redirect a protected seed file to standard input. It holds 64 hex digits, with an optional line ending.
//! The Ed25519 key signs the checkpoint as `<origin>`. The command prints its verifier key.
//! Equal input gives equal output bytes.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    io::{self, IsTerminal, Read},
    path::Path,
    process::ExitCode,
};

use rscrypto::Ed25519SecretKey;
use subrosa::{
    digest::{Ed25519, Sha256},
    format::{
        base64, index,
        log::{Checkpoint, Entry, Key, Tile, Tree, WIDTH, leaf},
    },
    model::hash::FastSet,
};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (dir, origin, entries) = match args.as_slice() {
        [verb, dir, origin, entries] if verb == "log" => (dir, origin, entries),
        _ => {
            eprintln!("usage: registry log <dir> <origin> <entries> < seed-file");
            return ExitCode::from(2);
        }
    };
    let result = (|| {
        let origin = origin.to_str().ok_or("the log origin must be Unicode")?;
        let input = io::stdin();
        if input.is_terminal() {
            return Err("redirect a protected seed file to standard input".to_owned());
        }
        let mut seed = String::new();
        input
            .take(67)
            .read_to_string(&mut seed)
            .map_err(|_| "cannot read the seed")?;
        let seed = seed
            .strip_suffix("\r\n")
            .or_else(|| seed.strip_suffix('\n'))
            .unwrap_or(&seed);
        write(Path::new(dir), origin, seed, Path::new(entries))
    })();
    match result {
        Ok(key) => {
            println!("{key}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("registry: {error}");
            ExitCode::FAILURE
        }
    }
}

fn write(dir: &Path, origin: &str, seed: &str, entries: &Path) -> Result<Key, String> {
    let secret: Ed25519SecretKey = seed.parse().map_err(|_| "the seed is not 64 hex digits")?;
    let key = Key::of(origin, Ed25519::from_bytes(secret.public_key().to_bytes())).map_err(|broken| broken.0)?;
    let text = fs::read_to_string(entries).map_err(|error| format!("{}: {error}", entries.display()))?;
    let mut leaves = Vec::new();
    let mut lookups = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let entry = Entry::read(line).map_err(|broken| format!("line {}: {}", index + 1, broken.0))?;
        let (name, lookup, versions, last) = lookups
            .entry(index::path(entry.name))
            .or_insert_with(|| (entry.name, String::new(), FastSet::default(), index));
        if *name != entry.name {
            return Err(format!(
                "line {}: {} shares a lookup with {name}",
                index + 1,
                entry.name
            ));
        }
        if !versions.insert(entry.version) {
            return Err(format!(
                "line {}: duplicate version {} of {}",
                index + 1,
                entry.version,
                entry.name
            ));
        }
        *last = index;
        leaves.push(leaf(&entry));
        writeln!(lookup, "{index} {line}").expect("writing to a String is infallible");
    }
    let size = u64::try_from(leaves.len()).map_err(|_| "too many entries")?;
    let tiles = tiles(leaves);
    let mut tree = Tree::new(size);
    // A root needs only the tiles on its right boundary.
    let mut root_at = |count| {
        let missing = match tree.root_of(count) {
            Ok(root) => return Ok::<_, String>(root),
            Err(missing) => missing,
        };
        for wanted in missing {
            let at = tiles
                .binary_search_by_key(&(wanted.level, wanted.index), |(tile, _)| (tile.level, tile.index))
                .map_err(|_| "a tile of the tree is missing")?;
            tree.put(wanted, tiles[at].1.clone());
        }
        tree.root_of(count)
            .map_err(|_| "a tile of the tree is incomplete".to_owned())
    };
    fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let local = |name: &str| {
        subrosa::sys::fs::confined(dir, dir, Path::new(name))
            .map(|path| dir.join(path))
            .map_err(|error| format!("{name}: {error}"))
    };
    let _writer =
        subrosa::sys::fs::lock_file(&local(".writer")?).map_err(|error| format!("cannot claim the log: {error}"))?;
    let old = match fs::read_to_string(local("checkpoint")?) {
        Ok(note) => Some(Checkpoint::read(&note, &key).map_err(|broken| format!("existing checkpoint: {}", broken.0))?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("existing checkpoint: {error}")),
    };
    if let Some(old) = &old {
        if old.size > size || root_at(old.size)? != old.root {
            return Err(format!(
                "the input conflicts with the first {} published entries",
                old.size
            ));
        }
        if old.size == size {
            // Preserve the signatures that witnesses added to this checkpoint.
            return Ok(key);
        }
    }
    let root = root_at(size)?;
    for (tile, hashes) in tiles {
        let end = (tile.index + 1) * u64::from(WIDTH);
        if tile.width == WIDTH && old.as_ref().is_some_and(|old| end <= (old.size >> (8 * tile.level))) {
            continue;
        }
        let bytes: Vec<u8> = hashes.iter().flat_map(|hash| *hash.as_bytes()).collect();
        put(dir, &tile.path(), &bytes)?;
    }
    for (path, (_, lookup, _, last)) in lookups {
        if old.as_ref().is_some_and(|old| (last as u64) < old.size) {
            continue;
        }
        put(dir, &path, lookup.as_bytes())?;
    }
    let body = format!("{origin}\n{size}\n{}\n", base64::encode(root.as_bytes()));
    let signature = secret.sign(body.as_bytes()).to_bytes();
    put(
        dir,
        "checkpoint",
        format!("{body}\n{}", key.line(&signature)).as_bytes(),
    )?;
    Ok(key)
}

/// The tiles of the leaf hashes in `level`, with their hashes. Each tile level has full tiles of 256 hashes and one
/// partial remainder.
fn tiles(mut level: Vec<Sha256>) -> Vec<(Tile, Vec<Sha256>)> {
    let mut tiles = Vec::new();
    for tiled in 0u8.. {
        if level.is_empty() {
            break;
        }
        for (index, hashes) in level.chunks(usize::from(WIDTH)).enumerate() {
            let tile = Tile {
                level: tiled,
                index: u64::try_from(index).unwrap_or(u64::MAX),
                width: u16::try_from(hashes.len()).unwrap_or(WIDTH),
            };
            tiles.push((tile, hashes.to_vec()));
        }
        // The hashes 8 levels up: each complete subtree of 256 hashes of this level.
        for _ in 0..8 {
            let (pairs, _) = level.as_chunks::<2>();
            level = pairs.iter().map(|[left, right]| Sha256::node(left, right)).collect();
        }
    }
    tiles
}

fn put(dir: &Path, path: &str, bytes: &[u8]) -> Result<(), String> {
    subrosa::sys::fs::write_below(dir, Path::new(path), bytes).map_err(|error| format!("{path}: {error}"))
}
