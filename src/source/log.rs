//! Registry checksum log. Reads package lookups beside index files during resolution. Proves each entry
//! entering a lock against a checkpoint. The store retains each log's latest accepted checkpoint, lookups by digest,
//! and proven-entry marks. Warm resolution needs no proof.

use std::sync::Arc;

use super::sparse::{self, Fetched, Held};
use crate::{
    diagnostic::Diagnostic,
    digest::{B3, Sha256},
    format::{
        log::{self as format, Checkpoint, Key, Publisher, Tile, Tree, Witnesses},
        semver::Version,
    },
    model::hash::FastMap,
    resolve::{LogEntry, Logged, Versions},
    store::{Notes, Store},
    sys::{
        net::client::{Class, Net},
        rt::{self, Context},
    },
};

/// The most bytes of a lookup or a checkpoint.
const LARGEST: usize = 1 << 20;

/// The log of a registry: the URL of its files, with no `/` at its end, and the key of its checkpoints.
#[derive(Clone, Debug)]
pub struct Log {
    /// The URL of the log.
    pub url: String,
    /// The verifier key of its checkpoints, whose name is the origin of the log.
    pub key: Key,
    witnesses: Witnesses,
}

impl Log {
    /// The log that the value of the machine key `registries.<name>.log` names: the URL of the log, one space, and its
    /// verifier key. An optional quorum and witness keys follow.
    ///
    /// # Errors
    ///
    /// A value of another form, a URL that is not of `https` or `http`, or a key that does not read.
    pub fn parse(value: &str) -> Result<Self, String> {
        let mut fields = value.split_ascii_whitespace();
        let (Some(url), Some(key)) = (fields.next(), fields.next()) else {
            return Err("a log is `<url> <verifier key> [<quorum> <witness key>...]`".to_owned());
        };
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(format!("the URL of a log is of `https` or `http`, not `{url}`"));
        }
        let key = Key::parse(key).map_err(|broken| broken.0.to_owned())?;
        let witnesses = Witnesses::parse(&key, fields).map_err(|rule| rule.0.to_owned())?;
        Ok(Self {
            witnesses,
            url: url.trim_end_matches('/').to_owned(),
            key,
        })
    }
    /// The signers and quorum required for a local resolution proof.
    pub(crate) fn policy(&self) -> String {
        self.witnesses.policy(&self.key)
    }

    /// Verifies the checkpoint origin and the configured witness quorum.
    ///
    /// # Errors
    ///
    /// Returns the first invalid field, missing signer, or invalid signature.
    pub fn verify_checkpoint(&self, bytes: &[u8]) -> Result<Checkpoint, format::Broken> {
        if bytes.len() > LARGEST {
            return Err(format::Broken("a checkpoint is larger than 1 MiB"));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| format::Broken("the checkpoint is not UTF-8"))?;
        Checkpoint::witnessed(text, &self.key, &self.witnesses)
    }
}

/// Lookup text at `log`'s sparse `path`, as soon as `class` permits. Gives `None` when the log holds no package
/// version. A response of 304 takes the bytes from the note of their digest in `store`.
pub(super) async fn lookup(
    runtime: &Context,
    net: &Net,
    store: Option<&Store>,
    (log, path): (&Log, &str),
    class: Class,
) -> Result<Option<String>, Diagnostic> {
    let url = format!("{}/{path}", log.url);
    let copies = store.map(|store| (store, Notes::RawFetch));
    let mut copy = Held::Checked;
    loop {
        let bytes = match sparse::file::<Vec<u8>>(runtime, net, copies, None, (&url, None), (class, copy)).await? {
            Fetched::Absent => return Ok(None),
            Fetched::Same(digest) => {
                let (store, key) = (store.cloned(), held(&digest));
                match runtime.blocking(0, move || store?.note(Notes::Log, &key)).await {
                    Some(bytes) => bytes,
                    None => {
                        copy = Held::Unused;
                        continue;
                    }
                }
            }
            Fetched::File(bytes, note) => {
                if let (Some(store), Some(note)) = (store.cloned(), note) {
                    let at = url.clone();
                    // Write the lookup before its note. A reader can then find the bytes by their digest.
                    runtime
                        .blocking(bytes.len(), move || {
                            store.write_note(Notes::Log, &held(&note.digest), &bytes);
                            store.write_note(Notes::RawFetch, &at, &note.bytes);
                            bytes
                        })
                        .await
                } else {
                    bytes
                }
            }
        };
        if bytes.len() > LARGEST {
            return Err(broken(&url, "a lookup is larger than 1 MiB"));
        }
        return String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| broken(&url, "a lookup is not UTF-8"));
    }
}

/// The key of the note of the bytes of a lookup whose digest is `digest`.
fn held(digest: &B3) -> String {
    format!("lookup {}", digest.hex().digits(64))
}

/// Gives each candidate of `versions` its entry in the lookup `text` at `url`, or `Absent`. Each
/// version entry names the newest earlier trusted publish that is stronger. `floor`, the newest trusted publish in a
/// read lock, does likewise for higher versions. Returns the index of each candidate whose checksum differs from its
/// entry, with the entry and its checksum.
pub(super) fn attach(
    versions: &mut Versions,
    (name, symbol): (&str, crate::model::Sym),
    (url, text): (&str, &str),
    floor: Option<&(Version, String)>,
) -> Result<Vec<(usize, Arc<LogEntry>, Sha256)>, Diagnostic> {
    let entries = format::lookup(text).map_err(|rule| broken(url, rule.0))?;
    let mut trusted: Option<(&str, &str)> = None;
    let mut logged: FastMap<Version, (Arc<LogEntry>, Sha256)> = FastMap::default();
    for (leaf, entry) in &entries {
        if entry.name != name {
            return Err(broken(url, &format!("the lookup for `{name}` names `{}`", entry.name)));
        }
        let publisher = entry.publisher();
        let weaker = trusted.and_then(|(version, before)| {
            let why = publisher.weaker(&Publisher::read(before)?)?;
            Some(format!("{why}: `{version}` came from `{before}`"))
        });
        if publisher.origin().is_some() {
            trusted = Some((entry.version, entry.publisher));
        }
        // A version that does not read is no version of the index either.
        if let Ok(version) = Version::parse(entry.version) {
            let logged_entry = LogEntry {
                leaf: *leaf,
                line: format::line(entry),
                publisher: entry.publisher.to_owned(),
                weaker,
            };
            logged.insert(version, (Arc::new(logged_entry), entry.checksum));
        }
    }
    let mut differs = Vec::new();
    for (at, candidate) in versions.candidates_mut().iter_mut().enumerate() {
        if candidate.name != symbol {
            return Err(broken(url, &format!("the index for `{name}` names another package")));
        }
        let Some((entry, checksum)) = logged.get(&candidate.version) else {
            candidate.log = Logged::Absent;
            continue;
        };
        let mut entry = Arc::clone(entry);
        if entry.weaker.is_none()
            && let Some((locked, before)) = floor
            && *locked < candidate.version
            && let Some(why) =
                (Publisher::read(&entry.publisher)).and_then(|publisher| publisher.weaker(&Publisher::read(before)?))
        {
            let weaker = Some(format!("{why}: the lock holds `{locked}` from `{before}`"));
            entry = Arc::new(LogEntry {
                weaker,
                ..(*entry).clone()
            });
        }
        if candidate.checksum != Some(*checksum) {
            differs.push((at, Arc::clone(&entry), *checksum));
        }
        candidate.log = Logged::Entry(entry);
    }
    Ok(differs)
}

/// Proves that `log` holds each entry of `entries`, a leaf index and the line of its entry, against its checkpoint.
/// A warm resolve reads the stored checkpoint and proof marks without a network request. For a missing proof,
/// subrosa fetches the checkpoint and the tiles that the proof needs. The store retains the larger checkpoint
/// only when its tiles reconstruct the smaller tree's root. Thus, checkpoints form one history, and marks hold in
/// later trees.
///
/// # Errors
///
/// SR7004 for a log that cannot answer, and SR7006 for a checkpoint, a tile, or a proof that fails.
pub(super) async fn prove(
    runtime: &Context,
    net: &Net,
    store: Option<&Store>,
    log: &Log,
    entries: Vec<(u64, String)>,
) -> Result<(), Diagnostic> {
    let marks: Vec<_> = entries
        .into_iter()
        .map(|(leaf, mut line)| {
            line.push('\n');
            let hash = Sha256::leaf(line.as_bytes());
            // Diagnostics name the first two fields. Reuse the entry's allocation.
            let end = line.match_indices(' ').nth(1).map_or(line.len() - 1, |(end, _)| end);
            line.truncate(end);
            (mark(log, leaf, &hash), leaf, hash, line)
        })
        .collect();
    let key = checkpoint(log);
    let store_error =
        |error: std::io::Error| broken(&log.url, &format!("cannot retain the checkpoint history: {error}"));
    let todo = if let Some(store) = store.cloned() {
        let key = key.clone();
        let log = log.clone();
        runtime
            .blocking(0, move || {
                let mut marks = marks;
                if store
                    .checkpoint(&key, LARGEST)?
                    .is_some_and(|bytes| log.verify_checkpoint(&bytes).is_ok())
                {
                    marks.retain(|(key, ..)| store.note(Notes::Log, key).is_none());
                }
                Ok(marks)
            })
            .await
            .map_err(store_error)?
    } else {
        marks
    };
    if todo.is_empty() {
        return Ok(());
    }
    if net.offline() {
        let error = super::offline(format!(
            "the store holds no proof from the checksum log `{}` of each version below, and subrosa runs offline",
            log.url
        ));
        return Err((todo.iter()).fold(error, |error, (.., named)| {
            error.note(format!("`{named}` enters the lock"))
        }));
    }
    let url = format!("{}/checkpoint", log.url);
    let text =
        match sparse::file::<Vec<u8>>(runtime, net, None, None, (&url, None), (Class::Wait, Held::Unused)).await? {
            Fetched::File(bytes, _) if bytes.len() <= LARGEST => String::from_utf8(bytes).unwrap_or_default(),
            Fetched::File(..) => return Err(broken(&url, "a checkpoint is larger than 1 MiB")),
            Fetched::Absent | Fetched::Same(_) => return Err(sparse::answered(&url, 404)),
        };
    let fetched = log
        .verify_checkpoint(text.as_bytes())
        .map_err(|rule| broken(&url, rule.0))?;
    // Only cold proofs take the per-log lock. The checkpoint and lookups can arrive concurrently.
    let (claim, kept) = if let Some(store) = store {
        let id = B3::of(key.as_bytes());
        let opener = store.clone();
        let limit = std::time::Duration::from_secs(600);
        let claim = rt::Claims::new(1)
            .take(runtime, move || opener.open_claim(&id), rt::sleep(limit))
            .expect("one checksum log takes one claim")
            .await
            .map_err(store_error)?;
        let (store, key) = (store.clone(), key.clone());
        let kept = runtime
            .blocking(0, move || store.checkpoint(&key, LARGEST))
            .await
            .map_err(store_error)?;
        (Some(claim), kept)
    } else {
        (None, None)
    };
    let kept = kept
        .map(|bytes| {
            let text = String::from_utf8(bytes).map_err(|_| broken(&url, "the stored checkpoint is not UTF-8"))?;
            let checkpoint = Checkpoint::read(&text, &log.key).map_err(|rule| broken(&url, rule.0))?;
            Ok((checkpoint, text))
        })
        .transpose()?;
    // The tree of the larger checkpoint proves each entry, and gives the root of the smaller.
    let (large, small, text) = match kept {
        Some((kept, kept_text)) if kept.size > fetched.size => {
            log.verify_checkpoint(kept_text.as_bytes())
                .map_err(|rule| broken(&url, rule.0))?;
            (kept, Some(fetched), kept_text)
        }
        Some((kept, _)) => (fetched, Some(kept), text),
        None => (fetched, None, text),
    };
    if let Some((_, leaf, ..)) = todo.iter().find(|(_, leaf, ..)| *leaf >= large.size) {
        let rule = format!(
            "a lookup names the leaf {leaf}, past the tree of {} entries",
            large.size
        );
        return Err(broken(&log.url, &rule));
    }
    let mut tree = Tree::new(large.size);
    loop {
        let mut missing = Vec::new();
        let mut wrong = None;
        for checkpoint in small.iter().chain([&large]) {
            match tree.root_of(checkpoint.size) {
                Ok(root) if root != checkpoint.root => wrong = Some(forked(log, large.size, checkpoint.size)),
                Ok(_) => {}
                Err(lacked) => missing.extend(lacked),
            }
        }
        for (_, leaf, hash, _) in &todo {
            match tree.root_with(*leaf, *hash) {
                Ok(root) if root != large.root => wrong = Some(absent(log, *leaf)),
                Ok(_) => {}
                Err(lacked) => missing.extend(lacked),
            }
        }
        if missing.is_empty() {
            if let Some(error) = wrong {
                return Err(error);
            }
            break;
        }
        missing.sort_unstable();
        missing.dedup();
        let fetched = rt::all(
            missing
                .iter()
                .map(|tile| self::tile(runtime, net, log, *tile))
                .collect(),
        )
        .await;
        for (tile, hashes) in missing.into_iter().zip(fetched) {
            tree.put(tile, hashes?);
        }
    }
    if let Some(store) = store.cloned() {
        let noted = move || {
            let _claim = claim;
            store.keep_checkpoint(&key, text.as_bytes())?;
            for (key, ..) in todo {
                store.write_note(Notes::Log, &key, &[]);
            }
            Ok(())
        };
        runtime.blocking(0, noted).await.map_err(store_error)?;
    }
    Ok(())
}

/// Hashes for `log`'s `tile`, or its full tile if absent. Logs may delete partial tiles once full tiles exist.
async fn tile(runtime: &Context, net: &Net, log: &Log, tile: Tile) -> Result<Vec<Sha256>, Diagnostic> {
    for asked in [tile, tile.full()] {
        let url = format!("{}/{}", log.url, asked.path());
        match sparse::file::<Vec<u8>>(runtime, net, None, None, (&url, None), (Class::Wait, Held::Unused)).await? {
            Fetched::File(bytes, _) => return tile.hashes(&bytes).map_err(|rule| broken(&url, rule.0)),
            Fetched::Absent if asked != tile.full() => {}
            Fetched::Absent | Fetched::Same(_) => return Err(sparse::answered(&url, 404)),
        }
    }
    Err(sparse::answered(&log.url, 404))
}

/// The key of the note of the checkpoint that the store took last for `log`.
fn checkpoint(log: &Log) -> String {
    format!("checkpoint {}", log.key)
}

/// The key of the mark of the entry at `leaf` of `log`, whose leaf hash is `hash`.
fn mark(log: &Log, leaf: u64, hash: &Sha256) -> String {
    format!("entry-v2 {} {leaf} {}", log.key, hash.hex().digits(64))
}

/// SR7006: the log at `url` breaks `rule`.
fn broken(url: &str, rule: &str) -> Diagnostic {
    Diagnostic::error("SR7006", format!("the checksum log at `{url}` fails a check: {rule}"))
}

/// SR7006: the tree of `large` entries of `log` does not hold the tree of `small` entries that this store or the log
/// gave: two histories.
fn forked(log: &Log, large: u64, small: u64) -> Diagnostic {
    let message = format!(
        "the checksum log at `{}` forked: its tree of {large} entries does not hold its tree of {small} entries",
        log.url
    );
    Diagnostic::error("SR7006", message)
        .note("a log only appends, so two trees that disagree are two histories, which it showed to different clients")
        .help("report it to the registry, and keep the lock that you have")
}

/// SR7006: the tree of `log` does not hold the entry that its lookup gives at `leaf`.
fn absent(log: &Log, leaf: u64) -> Diagnostic {
    let message = format!(
        "the checksum log at `{}` does not hold the entry that its lookup gives at leaf {leaf}",
        log.url
    );
    Diagnostic::error("SR7006", message).note("the lookup or a tile changed after the log signed its checkpoint")
}
