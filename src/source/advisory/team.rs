//! A machine approves one publisher and its exact source set. Projects can require sources, never grant trust.

use super::{Expected, Snapshot, load};
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    format::{
        decimal,
        log::{AdvisorySet, Key, NOTE_LIMIT},
    },
    project::config,
    source::archive,
    store::{self, Store},
    sys::{fs, net::client::Net, rt},
};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

const NOTE: &str = "advisories.note";
const SEED: &str = "SUBROSA_ADVISORY_SIGNING_KEY";

pub(crate) fn verifier(publisher: &str) -> Result<String, Diagnostic> {
    store::team::verifier(SEED, publisher)
        .map(|key| key.to_string())
        .map_err(|e| refused(e.to_string()))
}

pub(crate) enum Job<'a> {
    Publish(&'a Path),
    Check(&'a Path, &'a crate::project::supply::Supply, bool),
}

pub(crate) struct Verified {
    pub(crate) identity: String,
    pub(crate) feeds: Vec<(Vec<String>, Snapshot)>,
}

fn refused(why: impl Into<String>) -> Diagnostic {
    Diagnostic::error("SR6019", why.into()).help(
        "check the publisher, sequence floor and sources in `advisory-trust`. Restore the signed set in `advisory-dir`",
    )
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "expected a regular advisory note up to 64 KiB",
    )
}

/// Only machine configuration selects keys and the location of the distribution.
pub(crate) struct Trust {
    key: Key,
    floor: u64,
    sources: Vec<String>,
    directory: PathBuf,
}

impl Trust {
    pub(crate) fn read(settings: &[config::Setting]) -> Result<Self, Diagnostic> {
        let mut fields = config::value(settings, "advisory-trust")
            .unwrap_or_default()
            .split_ascii_whitespace();
        let key = Key::parse(fields.next().unwrap_or_default())
            .map_err(|_| refused("missing or invalid advisory verifier key"))?;
        if !crate::format::team::namespace_name(key.name()) {
            return Err(refused("invalid advisory publisher name"));
        }
        let floor = fields
            .next()
            .and_then(decimal)
            .filter(|n| *n > 0)
            .ok_or_else(|| refused("the advisory sequence floor must be positive"))?;
        let mut sources = Vec::new();
        for source in fields {
            if sources.len() == AdvisorySet::SOURCES || !AdvisorySet::source(source) {
                return Err(refused("expected at most 32 approved HTTPS advisory sources"));
            }
            sources.push(source.to_owned());
        }
        sources.sort_unstable();
        if sources.is_empty() || sources.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(refused("approve each advisory source exactly once"));
        }
        let directory = config::value(settings, "advisory-dir")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| refused("set an absolute `advisory-dir` outside the checkout"))?;
        Ok(Self {
            key,
            floor,
            sources,
            directory,
        })
    }

    pub(crate) fn count(&self) -> usize {
        self.sources.len()
    }

    fn open<'a>(&self, note: &'a str) -> Result<&'a str, Diagnostic> {
        if !Key::single(note) {
            return Err(refused("expected one advisory signature in at most 64 KiB"));
        }
        self.key
            .open(note)
            .map_err(|_| refused("the advisory signature does not match the trusted publisher"))
    }

    fn check(&self, set: &AdvisorySet<'_>, age: Option<(i64, u32)>) -> Result<(), Diagnostic> {
        if set.publisher != self.key.name()
            || self
                .sources
                .iter()
                .map(String::as_str)
                .ne(set.sources.iter().map(|s| s.0))
        {
            return Err(refused(
                "the advisory publisher or source set differs from machine policy",
            ));
        }
        let now = crate::resolve::instant();
        if set.sequence < self.floor || set.observed > now || now >= set.expires || super::expired(set.observed, age) {
            return Err(refused(
                "the signed advisory set is stale, in the future or below the trusted sequence",
            ));
        }
        Ok(())
    }

    // The accepted checkpoint keeps the old key with its signed note. Rotation needs a new floor.
    fn advance(&self, previous: &str, body: &str, set: &AdvisorySet<'_>) -> Result<(), Diagnostic> {
        let corrupt = || refused("invalid prior advisory checkpoint");
        let (key, note) = previous.split_once('\n').ok_or_else(corrupt)?;
        let prior = Key::parse(key).map_err(|_| corrupt())?;
        let prior_body = prior.open(note).map_err(|_| corrupt())?;
        let old = AdvisorySet::parse(prior_body).map_err(|_| corrupt())?;
        if old.publisher != set.publisher || prior.name() != set.publisher {
            return Err(corrupt());
        }
        if prior != self.key && self.floor <= old.sequence {
            return Err(refused(
                "raise the trusted sequence floor when rotating the advisory key",
            ));
        }
        if set.sequence < old.sequence
            || set.observed < old.observed
            || (set.sequence == old.sequence && body != prior_body)
        {
            return Err(refused(
                "the signed advisory set rolls back or conflicts with an accepted sequence",
            ));
        }
        Ok(())
    }

    /// Read each content index once. Publish no checkpoint until all archives have passed.
    pub(crate) async fn verify(
        &self,
        runtime: &rt::Context,
        net: &Net,
        store: &Store,
        job: Job<'_>,
    ) -> Result<Verified, Diagnostic> {
        let calls = matches!(job, Job::Check(_, _, true));
        let (path, workspace, age) = match job {
            Job::Publish(body) => (body.to_owned(), None, None),
            Job::Check(root, policy, _) => {
                for required in &policy.advisory_sources {
                    if !self.sources.contains(required) {
                        return Err(refused(format!(
                            "the machine has not approved advisory source `{required}`"
                        )));
                    }
                }
                (
                    self.directory.join(NOTE),
                    Some(root.to_owned()),
                    policy.max_snapshot_age,
                )
            }
        };
        let dir = self.directory.clone();
        let publishing = workspace.is_none();
        let text = runtime
            .blocking(NOTE_LIMIT, move || {
                if let Some(root) = workspace
                    && dir.canonicalize()?.starts_with(root.canonicalize()?)
                {
                    return Err(io::Error::other("keep the advisory distribution outside the project"));
                }
                store::read_note(&path, NOTE_LIMIT, invalid)
            })
            .await
            .map_err(|e| refused(format!("cannot read the advisory note: {e}")))?;
        let body = if publishing { &text } else { self.open(&text)? };
        let set = AdvisorySet::parse(body).map_err(|e| refused(e.0))?;
        self.check(&set, age)?;
        let role = if publishing { "signer" } else { "reader" };
        let checkpoint = format!("advisories-{role}-{}", set.publisher);
        let _guard = archive::exclusive(runtime, &store.root().join(&checkpoint), |_| false)
            .await
            .map_err(|e| refused(format!("cannot lock the advisory checkpoint: {e}")))?;
        let prior = store
            .checkpoint(&checkpoint, NOTE_LIMIT + 256)
            .map_err(|e| refused(format!("cannot read the advisory checkpoint: {e}")))?;
        let previous = prior
            .as_deref()
            .map(std::str::from_utf8)
            .transpose()
            .map_err(|_| refused("invalid advisory checkpoint"))?;
        let unchanged = !publishing
            && previous.is_some_and(|record| record.strip_prefix(&format!("{}\n", self.key)) == Some(&text));
        if let Some(record) = previous
            && !unchanged
        {
            self.advance(record, body, &set)?;
        }
        // Distinct signing jobs may have distinct stores. Serialize replacement at their shared destination.
        let _publication = if publishing {
            let path = self.directory.join(NOTE);
            let guard = archive::exclusive(runtime, &path, |_| false)
                .await
                .map_err(|e| refused(format!("cannot lock the publication: {e}")))?;
            match runtime
                .blocking(NOTE_LIMIT, move || store::read_note(&path, NOTE_LIMIT, invalid))
                .await
            {
                Ok(current)
                    if previous
                        .and_then(|r| r.split_once('\n'))
                        .is_some_and(|(_, n)| n == current) => {}
                Ok(current) => self.advance(&format!("{}\n{current}", self.key), body, &set)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(refused(format!("cannot read the current publication: {e}"))),
            }
            guard
        } else {
            None
        };
        let feeds = self.archives(runtime, net, store, &set, publishing, calls).await?;
        self.check(&set, age)?;
        let identity = format!("{} {} {}", set.publisher, set.sequence, Sha256::of(body.as_bytes()));
        let note = if publishing {
            let secret = store::team::seed(SEED).map_err(|e| refused(e.to_string()))?;
            let signed = format!("{body}\n{}", self.key.line(&secret.sign(body.as_bytes()).to_bytes()));
            self.open(&signed)?;
            signed
        } else {
            text
        };
        if !unchanged {
            let record = format!("{}\n{note}", self.key);
            let owned = store.clone();
            let dir = self.directory.clone();
            runtime
                .blocking(record.len(), move || {
                    owned.keep_checkpoint(&checkpoint, record.as_bytes())?;
                    if publishing {
                        fs::write_whole(&dir, NOTE, note.as_bytes())?;
                    }
                    Ok::<_, io::Error>(())
                })
                .await
                .map_err(|e| refused(format!("cannot save the verified advisory set: {e}")))?;
        }
        Ok(Verified { identity, feeds })
    }

    // A mirror may carry identical content. Keep each digest once and credit every origin.
    async fn archives(
        &self,
        runtime: &rt::Context,
        net: &Net,
        store: &Store,
        set: &AdvisorySet<'_>,
        publishing: bool,
        calls: bool,
    ) -> Result<Vec<(Vec<String>, Snapshot)>, Diagnostic> {
        let mut archives = BTreeMap::<Sha256, Vec<String>>::new();
        for &(source, _, digest) in &set.sources {
            archives.entry(digest).or_default().push(source.to_owned());
        }
        let mut feeds = Vec::with_capacity(archives.len());
        let mut retained = 0;
        for (digest, sources) in archives {
            let file = format!("{}.tar.gz", digest.hex().digits(64));
            let expected = if publishing {
                Expected::Staged(digest)
            } else {
                Expected::Digest(digest, calls)
            };
            let snapshot = load(runtime, net, store, &file, expected, &self.directory)
                .await
                .map_err(|e| {
                    refused(format!(
                        "advisory source `{}` failed verification: {}",
                        sources.join(", "),
                        e.message
                    ))
                })?;
            retained += snapshot.stored as u64;
            if retained > super::UNPACK {
                return Err(refused("the combined advisory indexes exceed 64 MiB"));
            }
            if !publishing {
                feeds.push((sources, snapshot));
            }
        }
        Ok(feeds)
    }
}
