//! Checksum log formats. Covers C2SP signed notes, verifier keys, checkpoints, and `tlog-tiles`, plus
//! subrosa entries and lookups. A proof of the log lives here too. It does no I/O: it names each tile that it needs, and
//! computes a root of the tree from the tiles that it holds.

/// ELF deployment requirements.
pub mod elf;

/// Signed final link inventories and compiler evidence.
pub mod link;

/// Signed version review bodies.
pub mod review;

use std::{collections::BTreeMap, fmt::Write as _};

use super::{base64, decimal};
use crate::{
    digest::{Ed25519, Sha256},
    model::hash::FastSet,
};

/// The hashes of a full tile.
pub const WIDTH: u16 = 256;

/// The levels of the tree that one level of tiles spans.
const HEIGHT: u8 = 8;

/// The most signature lines of a note, as Go reads a note.
const SIGNATURES: usize = 100;

/// A rule of a format of the log that an input breaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broken(pub &'static str);

pub(crate) const NOTE_LIMIT: usize = 64 << 10;

pub(crate) fn sha256(text: &str) -> Option<Sha256> {
    if text.len() != 64 {
        return None;
    }
    crate::digest::unhex(text).map(Sha256::from_bytes)
}

/// A complete publisher statement. The signature covers the exact body, including its final LF.
#[derive(Debug)]
pub struct AdvisorySet<'a> {
    pub(crate) publisher: &'a str,
    pub(crate) sequence: u64,
    pub(crate) observed: i64,
    pub(crate) expires: i64,
    pub(crate) sources: Vec<(&'a str, &'a str, Sha256)>,
}

impl<'a> AdvisorySet<'a> {
    pub(crate) const SOURCES: usize = 32;

    pub(crate) fn source(url: &str) -> bool {
        url.len() <= 2048
            && url.is_ascii()
            && !url.contains(['?', '#', '\\'])
            && crate::sys::net::client::Url::parse(url).is_ok_and(|url| url.https())
    }

    /// Parse the exact body before signing or after signature verification. Parsing alone grants no trust.
    ///
    /// # Errors
    ///
    /// Returns the first invalid field, source ordering error or size violation.
    pub fn parse(body: &'a str) -> Result<Self, Broken> {
        let invalid = Broken("invalid advisory set header");
        if body.len() > NOTE_LIMIT || !body.is_ascii() {
            return Err(invalid);
        }
        let mut lines = body.strip_suffix('\n').ok_or(invalid)?.split('\n');
        let mut fields = lines.next().ok_or(invalid)?.split(' ');
        let positive = |s: &str| decimal(s).filter(|n| *n > 0).ok_or(invalid);
        if fields.next() != Some("subrosa-advisories-v1") {
            return Err(invalid);
        }
        let publisher = fields
            .next()
            .filter(|s| super::team::namespace_name(s))
            .ok_or(invalid)?;
        let sequence = positive(fields.next().ok_or(invalid)?)?;
        let observed = i64::try_from(positive(fields.next().ok_or(invalid)?)?).map_err(|_| invalid)?;
        let expires = i64::try_from(positive(fields.next().ok_or(invalid)?)?).map_err(|_| invalid)?;
        if fields.next().is_some() || expires <= observed {
            return Err(invalid);
        }
        let mut sources = Vec::new();
        let mut previous = "";
        for line in lines {
            let row = Broken("expected a sorted HTTPS source, Git revision and SHA-256 digest");
            let (source, rest) = line.split_once(' ').ok_or(row)?;
            let (revision, hash) = rest.split_once(' ').ok_or(row)?;
            if sources.len() == Self::SOURCES
                || source <= previous
                || !Self::source(source)
                || crate::vcs::Revision::of_hex(revision).is_none()
            {
                return Err(row);
            }
            sources.push((source, revision, sha256(hash).ok_or(row)?));
            previous = source;
        }
        if sources.is_empty() {
            return Err(Broken("the advisory set needs at least one source"));
        }
        Ok(Self {
            publisher,
            sequence,
            observed,
            expires,
            sources,
        })
    }
}

/// A verifier key of a signed note: the name of its signer, its key ID, and its Ed25519 public key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    name: String,
    id: [u8; 4],
    algorithm: u8,
    key: Ed25519,
}

impl Key {
    pub(crate) fn single(note: &str) -> bool {
        note.len() <= NOTE_LIMIT
            && note
                .split_once("\n\n")
                .is_some_and(|(_, lines)| lines.lines().count() == 1)
    }

    /// The key of the text `<name>+<key ID>+<data>` (C2SP signed-note). The key ID is 8 hex digits, and the data is the
    /// base64 of the byte 1 and the 32 bytes of an Ed25519 key.
    ///
    /// # Errors
    ///
    /// Another form or algorithm, or a key ID that is not the hash of the name and the data.
    pub fn parse(text: &str) -> Result<Self, Broken> {
        Self::parse_as(text, 1)
    }

    fn parse_as(text: &str, algorithm: u8) -> Result<Self, Broken> {
        // The data is base64, which can hold `+`.
        let mut parts = text.splitn(3, '+');
        let (Some(name), Some(id), Some(data)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(Broken("a key is `<name>+<key ID>+<data>`"));
        };
        if !named(name) {
            return Err(Broken(
                "the name of a key is empty, or holds a space or a control character",
            ));
        }
        let id = hex(id).ok_or(Broken("the key ID of a key is not 8 lowercase hex digits"))?;
        let data = base64::decode(data).ok_or(Broken("the data of a key is not base64"))?;
        let Some((_, key)) = data.split_first().filter(|(kind, _)| **kind == algorithm) else {
            return Err(Broken(match algorithm {
                1 => "a key is not of Ed25519, the algorithm 1",
                _ => "a witness key must use Ed25519 cosignature algorithm 4",
            }));
        };
        let key: [u8; 32] = key.try_into().map_err(|_| Broken("an Ed25519 key is not 32 bytes"))?;
        if id != key_id(name, &data) {
            return Err(Broken("the key ID of a key is not the hash of its name and data"));
        }
        Ok(Self {
            name: name.to_owned(),
            id,
            algorithm,
            key: Ed25519::from_bytes(key),
        })
    }

    /// The key of the signer `name` and its Ed25519 public key `key`, as a writer of a log signs with it.
    ///
    /// # Errors
    ///
    /// A name that is empty, or that holds a `+`, a space, or a control character.
    pub fn of(name: &str, key: Ed25519) -> Result<Self, Broken> {
        if !named(name) {
            return Err(Broken(
                "the name of a key is empty, or holds a space or a control character",
            ));
        }
        let mut data = vec![1];
        data.extend_from_slice(key.as_bytes());
        Ok(Self {
            name: name.to_owned(),
            id: key_id(name, &data),
            algorithm: 1,
            key,
        })
    }

    /// The name of the signer.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The signature line of a note that this key signs with `signature`: `— <name> <base64(key ID || signature)>`.
    #[must_use]
    pub fn line(&self, signature: &[u8; 64]) -> String {
        let mut bytes = self.id.to_vec();
        bytes.extend_from_slice(signature);
        format!("\u{2014} {} {}\n", self.name, base64::encode(&bytes))
    }

    /// The text of the signed note `note` that this key signs (C2SP signed-note): each line before the last blank line,
    /// with its newline. The signature lines follow the blank line. A line of another key is ignored.
    ///
    /// # Errors
    ///
    /// A note that breaks the form, a note with no signature of this key, or a signature of this key that does not
    /// verify.
    pub fn open<'n>(&self, note: &'n str) -> Result<&'n str, Broken> {
        Witnesses::default().open(note, self)
    }
}

/// Reads each signature of a signed note and returns the text that the signatures cover.
fn signatures<'n>(
    note: &'n str,
    mut visit: impl FnMut(&str, &'n str, &[u8; 4], &[u8]) -> Result<(), Broken>,
) -> Result<&'n str, Broken> {
    let split = note
        .rfind("\n\n")
        .ok_or(Broken("a note has no blank line before its signatures"))?;
    let (text, signatures) = note.split_at(split + 1);
    if text.bytes().any(|byte| byte.is_ascii_control() && byte != b'\n') {
        return Err(Broken("the text of a note holds a control character"));
    }
    let signatures = (signatures.strip_prefix('\n'))
        .and_then(|lines| lines.strip_suffix('\n'))
        .ok_or(Broken("the signatures of a note do not end with a newline"))?;
    for (at, line) in signatures.split('\n').enumerate() {
        if at == SIGNATURES {
            return Err(Broken("a note has more than 100 signatures"));
        }
        let (name, signature) = (line.strip_prefix("\u{2014} "))
            .and_then(|line| line.split_once(' '))
            .ok_or(Broken("a signature line is not `\u{2014} <name> <signature>`"))?;
        let signature = base64::decode(signature).ok_or(Broken("a signature is not base64"))?;
        let (id, signature) = (signature.split_first_chunk::<4>()).ok_or(Broken("a signature has no key ID"))?;
        if !named(name) {
            return Err(Broken(
                "the name of a signature is empty, or holds a space or a control character",
            ));
        }
        visit(text, name, id, signature)?;
    }
    Ok(text)
}

impl std::fmt::Display for Key {
    /// The verifier key includes its name, ID, algorithm byte, and public key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut data = vec![self.algorithm];
        data.extend_from_slice(self.key.as_bytes());
        let id = u32::from_be_bytes(self.id);
        write!(f, "{}+{id:08x}+{}", self.name, base64::encode(&data))
    }
}

/// The independent Ed25519 witnesses required by machine policy for a checkpoint.
#[derive(Clone, Debug, Default)]
pub(crate) struct Witnesses {
    required: usize,
    keys: Vec<Key>,
}

impl Witnesses {
    /// A quorum and its verifier keys. One of the 100 signature slots belongs to the log.
    pub(crate) fn parse<'a>(log: &Key, mut fields: impl Iterator<Item = &'a str>) -> Result<Self, Broken> {
        let Some(count) = fields.next() else {
            return Ok(Self::default());
        };
        let required = decimal(count)
            .and_then(|count| usize::try_from(count).ok())
            .filter(|count| (1..SIGNATURES).contains(count))
            .ok_or(Broken("the witness quorum must be between 1 and 99"))?;
        let mut keys = Vec::<Key>::new();
        for field in fields {
            if keys.len() == SIGNATURES - 1 {
                return Err(Broken("a log can have at most 99 witness keys"));
            }
            let key = Key::parse_as(field, 4)?;
            if key.name.len() > 255 {
                return Err(Broken("a witness name exceeds 255 bytes"));
            }
            if std::iter::once(log)
                .chain(&keys)
                .any(|other| other.name == key.name || other.key == key.key)
            {
                return Err(Broken(
                    "each witness needs a distinct name and public key independent of the log",
                ));
            }
            keys.push(key);
        }
        if keys.len() < required {
            return Err(Broken("the witness quorum exceeds the number of keys"));
        }
        keys.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        Ok(Self { required, keys })
    }

    /// Appends the configured quorum and full keys in signer order to the identity of a proof.
    pub(crate) fn policy(&self, key: &Key) -> String {
        let mut policy = key.to_string();
        if self.required > 0 {
            write!(policy, " {}", self.required).expect("writing to a String is infallible");
            for witness in &self.keys {
                write!(policy, " {witness}").expect("writing to a String is infallible");
            }
        }
        policy
    }

    fn open<'n>(&self, note: &'n str, log: &Key) -> Result<&'n str, Broken> {
        let mut origin = false;
        let mut witnessed = 0;
        let mut seen = FastSet::default();
        let text = signatures(note, |text, name, id, bytes| {
            if !seen.insert((name, *id)) {
                return Err(Broken("a signer and key ID occur twice in a note"));
            }
            if name == log.name && *id == log.id {
                let signature = bytes
                    .try_into()
                    .map_err(|_| Broken("an Ed25519 signature is not 64 bytes"))?;
                if !log.key.verifies(text.as_bytes(), signature) {
                    return Err(Broken("the signature of the key of the log does not verify"));
                }
                origin = true;
            } else if let Ok(at) = self.keys.binary_search_by(|key| key.name.as_str().cmp(name))
                && self.keys[at].id == *id
            {
                let (time, signature) = bytes
                    .split_first_chunk::<8>()
                    .and_then(|(time, tail)| Some((u64::from_be_bytes(*time), tail.try_into().ok()?)))
                    .ok_or(Broken(
                        "an Ed25519 cosignature must contain a timestamp and a 64-byte signature",
                    ))?;
                let message = format!("cosignature/v1\ntime {time}\n{text}");
                if !self.keys[at].key.verifies(message.as_bytes(), signature) {
                    return Err(Broken("a witness cosignature does not verify"));
                }
                witnessed += 1;
            }
            Ok(())
        })?;
        if !origin {
            return Err(Broken("the key of the log did not sign the note"));
        }
        if witnessed < self.required {
            return Err(Broken("the checkpoint lacks the required witness cosignatures"));
        }
        Ok(text)
    }
}

/// The key ID for `name` and `data`, where data contains the algorithm byte and key. Uses the first four SHA-256
/// bytes of name, newline, and data.
fn key_id(name: &str, data: &[u8]) -> [u8; 4] {
    let mut bytes = Vec::with_capacity(name.len() + 1 + data.len());
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(b'\n');
    bytes.extend_from_slice(data);
    let digest = Sha256::of(&bytes);
    let mut id = [0; 4];
    id.copy_from_slice(&digest.as_bytes()[..4]);
    id
}

/// Whether `name` can name a key: not empty, with no `+`, no space, and no control character.
fn named(name: &str) -> bool {
    !name.is_empty() && !name.contains(|c: char| c == '+' || c.is_whitespace() || c.is_control())
}

/// The 4 bytes of 8 lowercase hex digits.
fn hex(text: &str) -> Option<[u8; 4]> {
    (text.len() == 8)
        .then(|| crate::digest::unhex(text))??
        .first_chunk()
        .copied()
}

/// A checkpoint of a log (C2SP tlog-checkpoint): its origin, its tree size, and the root hash of that tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// The origin: the name of the log, which is the name of its key.
    pub origin: String,
    /// The leaves of its tree.
    pub size: u64,
    /// The root hash of its tree (RFC 6962).
    pub root: Sha256,
}

impl Checkpoint {
    /// The checkpoint of the signed note `note`, which `key` signs, of the log that `key` names. Extension lines after
    /// the root hash are ignored.
    ///
    /// # Errors
    ///
    /// A note that `key` does not open, another origin, or a body that breaks the form.
    pub fn read(note: &str, key: &Key) -> Result<Self, Broken> {
        Self::body(key.open(note)?, key)
    }

    pub(crate) fn witnessed(note: &str, key: &Key, witnesses: &Witnesses) -> Result<Self, Broken> {
        Self::body(witnesses.open(note, key)?, key)
    }

    fn body(text: &str, key: &Key) -> Result<Self, Broken> {
        let mut lines = text.split_terminator('\n');
        let origin = lines.next().unwrap_or_default();
        if origin != key.name() {
            return Err(Broken("the checkpoint names another log than its key"));
        }
        let size = lines
            .next()
            .and_then(decimal)
            .ok_or(Broken("the tree size is no decimal number"))?;
        let root = (lines.next())
            .and_then(base64::decode)
            .and_then(|root| <[u8; 32]>::try_from(root).ok())
            .ok_or(Broken("the root hash is not 32 bytes of base64"))?;
        if lines.any(str::is_empty) {
            return Err(Broken("an extension line of the checkpoint is empty"));
        }
        Ok(Self {
            origin: origin.to_owned(),
            size,
            root: Sha256::from_bytes(root),
        })
    }
}

/// Publisher evidence in a signed version entry. Earlier log entries keep their original encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Publisher<'a> {
    /// A publish with a token.
    Token,
    /// Facts from the crates.io dump or API. Neither source always identifies the account.
    Observed {
        /// The crates.io account ID, when available.
        account: Option<u64>,
        /// The provider's build evidence, when available.
        build: Option<PublishedBuild<'a>>,
    },
    /// A trusted publish: the issuer of its identity (`github`), the repository, and the workflow.
    Trusted {
        /// The issuer, in lowercase letters.
        issuer: &'a str,
        /// The repository, as `<owner>/<repo>`.
        repository: &'a str,
        /// The workflow, which takes the rest of the text.
        workflow: &'a str,
    },
}

/// The build that crates.io associates with a trusted publish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublishedBuild<'a> {
    /// The provider, either `github` or `gitlab`.
    pub provider: &'a str,
    /// The GitHub repository or GitLab project path.
    pub repository: &'a str,
    /// The GitHub workflow run ID or GitLab job ID.
    pub run: u64,
    /// The commit named by that build.
    pub commit: &'a str,
}

impl<'a> Publisher<'a> {
    /// Reads legacy evidence and `pub-v1 <account|-> [<provider> <repository> <run> <commit>]`.
    #[must_use]
    pub fn read(text: &'a str) -> Option<Self> {
        if text == "token" {
            return Some(Self::Token);
        }
        if let Some(fields) = text.strip_prefix("pub-v1 ") {
            let mut fields = fields.split(' ');
            let id = |text: &str| decimal(text).filter(|&n| n > 0);
            let account = match fields.next()? {
                "-" => None,
                value => Some(id(value)?),
            };
            let build = if let Some(provider) = fields.next() {
                let (repository, run, commit) = (fields.next()?, id(fields.next()?)?, fields.next()?);
                if !matches!(provider, "github" | "gitlab")
                    || repository.len() > 255
                    || !repository.contains('/')
                    || !repository.split('/').all(|part| {
                        !matches!(part, "" | "." | "..")
                            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    })
                    || !matches!(commit.len(), 40 | 64)
                    || !commit.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    || fields.next().is_some()
                {
                    return None;
                }
                Some(PublishedBuild {
                    provider,
                    repository,
                    run,
                    commit,
                })
            } else {
                None
            };
            return Some(Self::Observed { account, build });
        }
        let (issuer, rest) = text.split_once(' ')?;
        let (repository, workflow) = rest.split_once(' ')?;
        let valid = !issuer.is_empty()
            && issuer.bytes().all(|byte| byte.is_ascii_lowercase())
            && !repository.is_empty()
            && !workflow.is_empty()
            && !text.contains(char::is_control);
        valid.then_some(Self::Trusted {
            issuer,
            repository,
            workflow,
        })
    }

    /// The provider and repository for which crates.io supplied trusted publishing evidence.
    #[must_use]
    pub(crate) fn origin(&self) -> Option<(&str, &str)> {
        match self {
            Self::Trusted { issuer, repository, .. } => Some((issuer, repository)),
            Self::Observed { build: Some(build), .. } => Some((build.provider, build.repository)),
            Self::Token | Self::Observed { build: None, .. } => None,
        }
    }

    /// A later publish must preserve the provider and repository of an earlier trusted publish.
    #[must_use]
    pub fn weaker(&self, before: &Self) -> Option<&'static str> {
        let before = before.origin()?;
        match self.origin() {
            Some(now) if now != before => Some("a trusted publish from another repository"),
            Some(_) => None,
            None if matches!(self, Self::Token) => Some("a token publish after a trusted publish"),
            None => Some("no trusted publisher evidence after a trusted publish"),
        }
    }
}

/// One entry of the log: a version, the checksum of its archive, its publish time, and its publisher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    /// The name of the package.
    pub name: &'a str,
    /// The version, as the index writes it.
    pub version: &'a str,
    /// The SHA-256 of the archive.
    pub checksum: Sha256,
    /// The publish time, in seconds since the Unix epoch (UTC).
    pub time: i64,
    /// The text of the publisher, as [`Publisher::read`] reads it.
    pub publisher: &'a str,
}

impl<'a> Entry<'a> {
    /// The entry of `line`, with no newline: `<name> <version> <sha256> <time> <publisher>`.
    ///
    /// # Errors
    ///
    /// A line that breaks the form.
    pub fn read(line: &'a str) -> Result<Self, Broken> {
        let mut fields = line.splitn(5, ' ');
        let (Some(name), Some(version), Some(checksum), Some(time), Some(publisher)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(Broken("an entry is `<name> <version> <sha256> <time> <publisher>`"));
        };
        if name.is_empty() || version.is_empty() || line.contains(char::is_control) {
            return Err(Broken("an entry has an empty name or version, or a control character"));
        }
        if !crate::project::is_name(name) || super::tar::differs(name, true).is_some() {
            return Err(Broken("an entry has an invalid package name"));
        }
        let checksum = (checksum.len() == 64)
            .then(|| format!("sha256:{checksum}").parse().ok())
            .flatten()
            .ok_or(Broken("the checksum of an entry is not 64 lowercase hex digits"))?;
        let time = (decimal(time))
            .and_then(|time| i64::try_from(time).ok())
            .ok_or(Broken("the time of an entry is no decimal number"))?;
        if Publisher::read(publisher).is_none() {
            return Err(Broken("the publisher evidence of an entry is malformed"));
        }
        Ok(Self {
            name,
            version,
            checksum,
            time,
            publisher,
        })
    }

    /// The text of the publisher.
    #[must_use]
    pub fn publisher(&self) -> Publisher<'a> {
        Publisher::read(self.publisher).unwrap_or(Publisher::Token)
    }
}

/// The leaf index and the entry of each line of a lookup file, in the order of the log. Its leaf data
/// is the line after the index, with its newline.
///
/// # Errors
///
/// Malformed lines, missing final newlines, non-increasing indexes, or duplicate versions.
pub fn lookup(text: &str) -> Result<Vec<(u64, Entry<'_>)>, Broken> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let lines = text
        .strip_suffix('\n')
        .ok_or(Broken("a lookup does not end with a newline"))?;
    let mut entries: Vec<(u64, Entry<'_>)> = Vec::new();
    let mut versions = FastSet::default();
    for line in lines.split('\n') {
        let (index, entry) = line
            .split_once(' ')
            .ok_or(Broken("a lookup line is `<index> <entry>`"))?;
        let index = decimal(index).ok_or(Broken("the index of a lookup line is no decimal number"))?;
        let entry = Entry::read(entry)?;
        if entries.last().is_some_and(|(last, _)| *last >= index) {
            return Err(Broken("the indexes of a lookup do not increase"));
        }
        if !versions.insert(entry.version) {
            return Err(Broken("a lookup holds two entries of one version"));
        }
        entries.push((index, entry));
    }
    Ok(entries)
}

/// The line of `entry`, with no newline: the line of a lookup after its index.
#[must_use]
pub fn line(entry: &Entry<'_>) -> String {
    format!(
        "{} {} {} {} {}",
        entry.name,
        entry.version,
        entry.checksum.hex().digits(64),
        entry.time,
        entry.publisher
    )
}

/// The leaf hash of `entry`: of its line and a newline.
#[must_use]
pub fn leaf(entry: &Entry<'_>) -> Sha256 {
    Sha256::leaf((line(entry) + "\n").as_bytes())
}

/// A tile of a log (C2SP tlog-tiles): its level, its index in its level, and the hashes that it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tile {
    /// The level of tiles: its hashes are those of level `8 × level` of the tree.
    pub level: u8,
    /// The index among the tiles of its level.
    pub index: u64,
    /// The hashes that it holds: [`WIDTH`] for a full tile.
    pub width: u16,
}

impl Tile {
    /// The path of the tile under the URL of its log: `tile/<L>/<N>`, and `.p/<W>` for a partial tile. `N` is written
    /// in groups of three digits, each group but the last after an `x`.
    #[must_use]
    pub fn path(&self) -> String {
        let mut groups = Vec::new();
        let mut index = self.index;
        loop {
            groups.push(index % 1000);
            index /= 1000;
            if index == 0 {
                break;
            }
        }
        let mut path = format!("tile/{}", self.level);
        for (at, group) in groups.iter().rev().enumerate() {
            let x = if at + 1 < groups.len() { "x" } else { "" };
            write!(path, "/{x}{group:03}").unwrap_or_default();
        }
        if self.width < WIDTH {
            write!(path, ".p/{}", self.width).unwrap_or_default();
        }
        path
    }

    /// The full tile of this tile: a log can delete a partial tile once its full tile exists.
    #[must_use]
    pub const fn full(&self) -> Self {
        Self { width: WIDTH, ..*self }
    }

    /// The hashes of `bytes`, the body of this tile, or of its full tile: the first `width` hashes of 32 bytes.
    ///
    /// # Errors
    ///
    /// A body of another length.
    pub fn hashes(&self, bytes: &[u8]) -> Result<Vec<Sha256>, Broken> {
        let width = usize::from(self.width);
        if bytes.len() != width * 32 && bytes.len() != usize::from(WIDTH) * 32 {
            return Err(Broken("a tile is not 32 bytes for each of its hashes"));
        }
        let (hashes, _) = bytes.as_chunks::<32>();
        Ok(hashes
            .iter()
            .take(width)
            .map(|hash| Sha256::from_bytes(*hash))
            .collect())
    }
}

/// The tree of a log of `size` leaves, as a proof reads it from its tiles. Computed roots report
/// missing tiles. One pass finds every tile required by a proof set. A second pass computes the roots.
#[derive(Debug)]
pub struct Tree {
    size: u64,
    /// The hashes of each tile that it holds, by level and index.
    tiles: BTreeMap<(u8, u64), Vec<Sha256>>,
    /// Each hash of a level between two levels of tiles that a root computed, by level and index.
    nodes: BTreeMap<(u8, u64), Sha256>,
}

impl Tree {
    /// The tree of `size` leaves, with no tile.
    #[must_use]
    pub const fn new(size: u64) -> Self {
        Self {
            size,
            tiles: BTreeMap::new(),
            nodes: BTreeMap::new(),
        }
    }

    /// Takes the hashes of `tile`.
    pub fn put(&mut self, tile: Tile, hashes: Vec<Sha256>) {
        self.tiles.insert((tile.level, tile.index), hashes);
    }

    /// The root of the tree with the hash `leaf` at `index`, as RFC 6962 computes it. Its path takes the hash of each
    /// other subtree from the tiles.
    ///
    /// # Errors
    ///
    /// Each tile that the path needs and the tree lacks.
    pub fn root_with(&mut self, index: u64, leaf: Sha256) -> Result<Sha256, Vec<Tile>> {
        let mut missing = Vec::new();
        let root = self.with((0, self.size), (index, leaf), &mut missing);
        Self::end(root, missing)
    }

    /// The root of the first `size` leaves of the tree, from its tiles: the root of an older checkpoint of the log.
    ///
    /// # Errors
    ///
    /// Each tile that the root needs and the tree lacks.
    pub fn root_of(&mut self, size: u64) -> Result<Sha256, Vec<Tile>> {
        let mut missing = Vec::new();
        let root = match size {
            0 => Sha256::of(b""),
            size => self.range(0, size.min(self.size), &mut missing),
        };
        Self::end(root, missing)
    }

    /// `root`, or each tile of `missing` once.
    fn end(root: Sha256, mut missing: Vec<Tile>) -> Result<Sha256, Vec<Tile>> {
        missing.sort_unstable();
        missing.dedup();
        match missing.is_empty() {
            true => Ok(root),
            false => Err(missing),
        }
    }

    /// The hash of the leaves `lo..hi`, where the leaf at `index` has the hash `leaf`.
    fn with(&mut self, (lo, hi): (u64, u64), (index, leaf): (u64, Sha256), missing: &mut Vec<Tile>) -> Sha256 {
        if hi - lo <= 1 {
            return leaf;
        }
        let split = lo + half(hi - lo);
        match index < split {
            true => {
                let left = self.with((lo, split), (index, leaf), missing);
                Sha256::node(&left, &self.range(split, hi, missing))
            }
            false => {
                let left = self.range(lo, split, missing);
                Sha256::node(&left, &self.with((split, hi), (index, leaf), missing))
            }
        }
    }

    /// The hash of the leaves `lo..hi` (RFC 6962, section 2.1).
    fn range(&mut self, lo: u64, hi: u64, missing: &mut Vec<Tile>) -> Sha256 {
        let count = hi - lo;
        if count.is_power_of_two() && lo.is_multiple_of(count) {
            let level = u8::try_from(count.trailing_zeros()).unwrap_or(u8::MAX);
            return self.node(level, lo / count, missing);
        }
        let split = lo + half(count);
        let left = self.range(lo, split, missing);
        Sha256::node(&left, &self.range(split, hi, missing))
    }

    /// The hash of the complete subtree `index` of `level`: from a tile at a level of tiles, else from its children.
    fn node(&mut self, level: u8, index: u64, missing: &mut Vec<Tile>) -> Sha256 {
        if level.is_multiple_of(HEIGHT) {
            return self.stored(level / HEIGHT, index, missing);
        }
        if let Some(hash) = self.nodes.get(&(level, index)) {
            return *hash;
        }
        let lacked = missing.len();
        let left = self.node(level - 1, index * 2, missing);
        let hash = Sha256::node(&left, &self.node(level - 1, index * 2 + 1, missing));
        // A hash over a missing tile is no hash, so only a whole one is kept.
        if missing.len() == lacked {
            self.nodes.insert((level, index), hash);
        }
        hash
    }

    /// The hash at `index` of the tiles of `level`, or a placeholder, with its tile in `missing`.
    fn stored(&self, level: u8, index: u64, missing: &mut Vec<Tile>) -> Sha256 {
        let (tile, at) = (index / u64::from(WIDTH), index % u64::from(WIDTH));
        let held =
            (self.tiles.get(&(level, tile))).and_then(|hashes| hashes.get(usize::try_from(at).unwrap_or(usize::MAX)));
        if let Some(hash) = held {
            return *hash;
        }
        let count = self.size >> (u32::from(HEIGHT) * u32::from(level));
        let width = (count - tile * u64::from(WIDTH)).min(u64::from(WIDTH));
        missing.push(Tile {
            level,
            index: tile,
            width: u16::try_from(width).unwrap_or(WIDTH),
        });
        Sha256::from_bytes([0; 32])
    }
}

/// The largest power of two below `count`, which is at least 2: the split of RFC 6962.
const fn half(count: u64) -> u64 {
    1 << (63 - (count - 1).leading_zeros())
}

#[cfg(test)]
mod tests;
