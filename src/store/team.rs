//! Immutable handoff and verified exchanges for a protected build.
use crate::{
    digest::B3,
    format::team::{self, BYTES, FILES, Manifest, NOTE, Output, invalid},
};
use std::io;

mod http;
mod objects;
mod oci;
mod s3;

use super::{Backend, Store};
use crate::{
    digest::Ed25519,
    format::log::Key,
    sys::{net::client::Net, rt},
};
use std::{
    fs::{self, File},
    io::Read as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

pub(crate) fn seed(variable: &str) -> io::Result<rscrypto::Ed25519SecretKey> {
    let secret = std::env::var(variable).map_err(|_| io::Error::other(format!("the signing job needs {variable}")))?;
    crate::digest::signing_key(&secret).ok_or_else(|| io::Error::other("the signing seed needs 64 hexadecimal digits"))
}

/// Each signing job reads its own seed. Only the verifier leaves the job.
pub(crate) fn verifier(variable: &str, namespace: &str) -> io::Result<Key> {
    if !crate::format::team::namespace_name(namespace) {
        return Err(invalid());
    }
    let public = Ed25519::from_bytes(seed(variable)?.public_key().to_bytes());
    Key::of(namespace, public).map_err(|_| invalid())
}

pub(crate) struct Team {
    records: objects::Objects,
    blobs: Option<objects::Objects>,
    verifier: Key,
    pub(crate) required: bool,
    /// A private directory of the protected build job. The signing job receives its sealed files.
    pub(crate) stage: Option<PathBuf>,
    unavailable: AtomicBool,
    pub(crate) passes: super::Mutex<Measurement>,
}

pub(crate) fn protected_branch() -> bool {
    let is = |key, value| std::env::var(key).is_ok_and(|v| v == value);
    is("GITHUB_ACTIONS", "true")
        && is("GITHUB_EVENT_NAME", "push")
        && is("GITHUB_REF_PROTECTED", "true")
        && std::env::var("GITHUB_REF").is_ok_and(|v| v.starts_with("refs/heads/") && v.len() > 11)
}

impl Team {
    /// Read the public trust policy without opening a store or creating a staging directory.
    pub(crate) fn trust(setting: &str) -> io::Result<(&str, Key)> {
        let (url, key) = setting
            .rsplit_once(' ')
            .ok_or_else(|| io::Error::other("remote takes a storage endpoint and a signed-note verifier key"))?;
        let verifier = Key::parse(key).map_err(|e| io::Error::other(e.0))?;
        let name = verifier.name();
        if !crate::format::team::namespace_name(name) {
            return Err(invalid());
        }
        Ok((url, verifier))
    }

    pub(crate) fn new(setting: &str, required: bool, stage: Option<PathBuf>, net: Arc<Net>) -> io::Result<Self> {
        let (url, verifier) = Self::trust(setting)?;
        let records = objects::Objects::new(url, Arc::clone(&net))?;
        if matches!(records, objects::Objects::Oci(_)) {
            return Err(objects::Objects::record_error());
        }
        let blobs = match std::env::var("SUBROSA_REMOTE_BLOBS") {
            Ok(endpoint) => Some(objects::Objects::new(&endpoint, net)?),
            Err(std::env::VarError::NotPresent) => None,
            Err(error) => return Err(io::Error::other(error)),
        };
        let stage = stage.filter(|_| protected_branch());
        if let Some(dir) = &stage {
            fs::create_dir_all(dir)?;
        }
        Ok(Self {
            records,
            blobs,
            verifier,
            required,
            stage,
            unavailable: AtomicBool::new(false),
            passes: super::Mutex::new(Measurement::default()),
        })
    }

    pub(crate) fn verifier(&self) -> &Key {
        &self.verifier
    }
    pub(crate) fn namespace(&self) -> &str {
        self.verifier.name()
    }
    pub(crate) fn endpoint(&self) -> &str {
        self.records.endpoint()
    }
    fn blobs(&self) -> &objects::Objects {
        self.blobs.as_ref().unwrap_or(&self.records)
    }
    fn object(&self, kind: &str, key: &B3) -> String {
        format!("team-v3/{}/{kind}/{}", self.namespace(), key.hex().digits(64))
    }

    /// A failed optional exchange disables further remote requests for this command.
    pub(crate) fn available(&self) -> bool {
        !self.unavailable.load(Ordering::Relaxed)
    }
    pub(crate) fn unavailable(&self) -> bool {
        !self.unavailable.swap(true, Ordering::Relaxed)
    }

    /// Verify the record before the executor checks the inputs and requests any output.
    pub(crate) async fn lookup(&self, runtime: &rt::Context, key: &B3) -> io::Result<Option<(Manifest, Measurement)>> {
        let started = Instant::now();
        let Some(note) = self.records.note(runtime, &self.object("results", key)).await? else {
            return Ok(None);
        };
        let verify = Instant::now();
        let trusted = self.verifier.open(&note).map_err(|_| invalid())?;
        let mut manifest = Manifest::parse(trusted, self.namespace(), key)?;
        if let Some(effects) = &mut manifest.effects {
            for (name, _, _) in &mut effects.inputs.paths {
                if let Some(file) = name.to_str().filter(|s| team::PREFERENCES.contains(s)) {
                    let Some(home) = std::env::home_dir() else {
                        return Ok(None);
                    };
                    *name = home.join(file.trim_start_matches("~/")).into_os_string();
                }
            }
        }
        let verify = verify.elapsed();
        let lookup = started.elapsed().saturating_sub(verify);
        Ok(Some((
            manifest,
            Measurement {
                lookup,
                verify,
                ..Measurement::default()
            },
        )))
    }

    /// Keep the signed bytes. Each read checks the selected verifier, even in a restored local store.
    pub(crate) async fn compiler(&self, runtime: &rt::Context, store: &Store, key: &B3) -> io::Result<Option<String>> {
        let name = key.hex();
        let name = name.digits(64);
        let local = store.note(super::Notes::Compiler, name);
        let note = match &local {
            Some(bytes) => std::str::from_utf8(bytes).map_err(|_| invalid())?.to_owned(),
            None => match self.records.note(runtime, &self.object("results", key)).await {
                Ok(Some(note)) => note,
                Ok(None) => return Ok(None),
                Err(error) if !self.required && error.kind() != io::ErrorKind::InvalidData => {
                    runtime.notices().write(&crate::diagnostic::Diagnostic::warning(
                        "SR5080",
                        format!("{} is unavailable. Checking locally: {error}", self.endpoint()),
                    ));
                    return Ok(None);
                }
                Err(error) => return Err(error),
            },
        };
        let trusted = self.verifier.open(&note).map_err(|_| invalid())?;
        let answer = Manifest::parse(trusted, self.namespace(), key)?
            .probe
            .ok_or_else(invalid)?;
        if local.is_none() {
            store.write_note(super::Notes::Compiler, name, note.as_bytes());
        }
        Ok(Some(answer.into_string()))
    }

    /// Seal the small answer inline, without a second object or a transfer directory.
    pub(crate) fn stage_compiler(&self, dir: &Path, key: B3, answer: String) -> io::Result<()> {
        let manifest = Manifest {
            action: key,
            tree: team::empty_tree(),
            files: Box::default(),
            dirs: Box::default(),
            effects: None,
            pass: None,
            probe: Some(answer.into_boxed_str()),
        };
        let body = manifest.text(self.namespace())?;
        fs::create_dir_all(dir.join("blobs"))?;
        receipt(dir, self.namespace(), &manifest, &body)
    }

    /// A verified pass supplies observations for the normal local validator. It grants no file access.
    pub(crate) async fn pass(
        &self,
        runtime: &rt::Context,
        key: &B3,
    ) -> io::Result<Option<(team::Effects, u64, Measurement)>> {
        if !self.available() {
            return Ok(None);
        }
        match self.lookup(runtime, key).await {
            Ok(Some((manifest, mut measured))) => {
                let micros = manifest.pass.ok_or_else(invalid)?;
                let effects = *manifest.effects.ok_or_else(invalid)?;
                measured.hits = 1;
                Ok(Some((effects, micros, measured)))
            }
            Err(error) if !self.required && error.kind() != io::ErrorKind::InvalidData => {
                if self.unavailable() {
                    runtime.notices().write(&crate::diagnostic::Diagnostic::warning(
                        "SR5080",
                        format!("{} is unavailable. Checking locally: {error}", self.endpoint()),
                    ));
                }
                Ok(None)
            }
            Err(error) => Err(error),
            Ok(None) => Ok(None),
        }
    }

    /// Only a complete, portable trace of a pass can go to the signing job.
    pub(crate) fn stage_pass(
        &self,
        key: B3,
        inputs: &super::Observed,
        micros: u64,
        cases: Option<team::Cases>,
    ) -> io::Result<()> {
        let Some(dir) = &self.stage else { return Ok(()) };
        let inputs = portable_names(inputs);
        if !team::portable_pass(&inputs) {
            return Ok(());
        }
        let manifest = Manifest {
            action: key,
            tree: team::empty_tree(),
            files: Box::default(),
            dirs: Box::default(),
            effects: Some(Box::new(team::Effects {
                inputs,
                script: None,
                cases,
            })),
            pass: Some(micros),
            probe: None,
        };
        let Ok(body) = manifest.text(self.namespace()) else {
            return Ok(());
        };
        fs::create_dir_all(dir.join("blobs"))?;
        receipt(dir, self.namespace(), &manifest, &body)
    }

    pub(crate) async fn restore(
        &self,
        runtime: &rt::Context,
        (manifest, mut measured): (Manifest, Measurement),
        out: &Path,
    ) -> io::Result<Lookup> {
        let transfer = Instant::now();
        let signature = measured.verify;
        fs::create_dir(out)?;
        for dir in &manifest.dirs {
            fs::create_dir(out.join(dir))?;
        }
        let complete = http::bounded(http::TRANSFER, async {
            for file in &manifest.files {
                let Some(time) = self
                    .blobs()
                    .download(
                        runtime,
                        &self.object("blobs", &file.digest),
                        Some(out.join(&file.name)),
                        (file.digest, file.length),
                    )
                    .await?
                else {
                    return Ok(false);
                };
                measured.verify += time;
                if file.executable {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt as _;
                        fs::set_permissions(out.join(&file.name), fs::Permissions::from_mode(0o755))?;
                    }
                    #[cfg(windows)]
                    return Err(invalid());
                }
            }
            Ok(true)
        })
        .await?;
        if !complete {
            return Ok(Lookup::Incomplete);
        }
        measured.hits = 1;
        measured.bytes = manifest.files.iter().map(|f| f.length).sum();
        measured.transfer = transfer
            .elapsed()
            .saturating_sub(measured.verify.saturating_sub(signature));
        Ok(Lookup::Hit(manifest, measured))
    }

    /// The signer runs in a separate job. It verifies the file closure before publishing the signed record.
    pub(crate) async fn publish(
        &self,
        runtime: &rt::Context,
        stage: &Path,
        key: rscrypto::Ed25519SecretKey,
    ) -> io::Result<usize> {
        if !protected_branch() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "only a protected branch push can publish team builds",
            ));
        }
        let public =
            Key::of(self.namespace(), Ed25519::from_bytes(key.public_key().to_bytes())).map_err(|_| invalid())?;
        if public != self.verifier {
            return Err(io::Error::other(
                "the signing key does not match the configured team verifier",
            ));
        }
        if !fs::symlink_metadata(stage)?.is_dir() {
            return Err(invalid());
        }
        let records = stage.join("results");
        let mut count = 0;
        let mut uploaded = std::collections::BTreeMap::new();
        let blobs = stage.join("blobs");
        match fs::symlink_metadata(&records) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            result => {
                if !result?.is_dir() {
                    return Err(invalid());
                }
            }
        }
        if !fs::symlink_metadata(&blobs)?.is_dir() {
            return Err(invalid());
        }
        for item in fs::read_dir(records)? {
            if count == 16384 {
                return Err(io::Error::other("team publication exceeds 16384 results"));
            }
            let item = item?;
            let action: B3 = format!("b3:{}", item.file_name().to_str().ok_or_else(invalid)?)
                .parse()
                .map_err(|_| invalid())?;
            let body = read_note(&item.path())?;
            let manifest = Manifest::parse(&body, self.namespace(), &action)?;
            // Four stream windows fit one connection window. The manifest bounds the bytes of the whole batch.
            for group in manifest.files.chunks(4) {
                let mut sends = Vec::new();
                for output in group {
                    if let Some(length) = uploaded.insert(output.digest, output.length) {
                        if length != output.length {
                            return Err(invalid());
                        }
                        continue;
                    }
                    if uploaded.len() > 65536 {
                        return Err(io::Error::other("team publication exceeds 65536 blobs"));
                    }
                    let file = blobs.join(output.digest.hex().digits(64));
                    sends.push(self.put_blob(runtime, file, output.digest, output.length));
                }
                if sends.len() == 1 {
                    sends.pop().expect("one transfer").await?;
                } else {
                    for result in rt::all(sends).await {
                        result?;
                    }
                }
            }
            let note = format!("{body}\n{}", public.line(&key.sign(body.as_bytes()).to_bytes()));
            let object = self.object("results", &action);
            if !self.records.put_note(runtime, &object, note).await? {
                let old = self.records.note(runtime, &object).await?.ok_or_else(invalid)?;
                let old = self.verifier.open(&old).map_err(|_| invalid())?;
                if !same_result(&Manifest::parse(old, self.namespace(), &action)?, &manifest) {
                    return Err(io::Error::other(
                        "the team already published another tree for this action",
                    ));
                }
            }
            count += 1;
        }
        Ok(count)
    }
}

fn portable_names(inputs: &super::Observed) -> super::Observed {
    let mut inputs = inputs.clone();
    if let Some(home) = std::env::home_dir() {
        for file in team::PREFERENCES {
            let path = home.join(file.trim_start_matches("~/"));
            for (name, _, _) in &mut inputs.paths {
                if Path::new(name) == path {
                    *name = file.into();
                }
            }
        }
    }
    inputs
}

pub(crate) enum Lookup {
    Miss,
    Incomplete,
    Hit(Manifest, Measurement),
}

// The tree binds names, lengths, modes and contents. Its first publication preserves the producer's object times.
fn same_result(a: &Manifest, b: &Manifest) -> bool {
    a.tree == b.tree
        && a.probe == b.probe
        && a.effects == b.effects
        && a.pass.is_some() == b.pass.is_some()
        && a.files
            .iter()
            .map(|f| f.artifact)
            .eq(b.files.iter().map(|f| f.artifact))
}

fn regular(path: &Path) -> io::Result<File> {
    crate::sys::fs::open_regular(path)?
        .map(|(file, _)| file)
        .ok_or_else(invalid)
}

fn read_note(path: &Path) -> io::Result<String> {
    super::read_note(path, NOTE, invalid)
}

impl Backend for Team {
    type Address = ();
    async fn put_blob(&self, runtime: &rt::Context, file: PathBuf, digest: B3, length: u64) -> io::Result<()> {
        let object = self.object("blobs", &digest);
        if !self.blobs().put(runtime, &object, file, length, digest).await?
            && http::bounded(
                http::TRANSFER,
                self.blobs().download(runtime, &object, None, (digest, length)),
            )
            .await?
            .is_none()
        {
            return Err(invalid());
        }
        Ok(())
    }
}

/// Copies each reference first. The receipt becomes visible after the full output closure exists.
pub(crate) fn stage(
    dir: &Path,
    namespace: &str,
    key: B3,
    store: &Store,
    record: &super::Recorded,
    private: &[Vec<u8>],
    (source, traced): (Option<&(String, B3)>, bool),
) -> io::Result<Option<&'static str>> {
    let out = store.path(&record.dir);
    let effects = if traced {
        let inputs = portable_names(&record.observed);
        if !team::portable(&inputs) {
            return Ok(Some("the trace has a nonportable input"));
        }
        let effects = team::Effects {
            inputs,
            cases: None,
            script: record.found.as_ref().map(|found| team::Script {
                found: found.clone(),
                link: source.cloned(),
            }),
        };
        let Some(data) = crate::format::state::bounded(Vec::new(), NOTE, |writer| {
            use crate::format::state::Persist as _;
            effects.encode(writer);
        }) else {
            return Ok(Some("the trace exceeds the team limit"));
        };
        if private
            .iter()
            .any(|prefix| data.windows(prefix.len()).any(|part| part == prefix))
        {
            return Ok(Some("the trace contains a physical path"));
        }
        Some(Box::new(effects))
    } else {
        None
    };
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut pending = vec![String::new()];
    let mut remaining = BYTES;
    while let Some(parent) = pending.pop() {
        for entry in fs::read_dir(out.join(&parent))? {
            let entry = entry?;
            let Some(mut name) = entry.file_name().to_str().map(str::to_owned) else {
                return Ok(Some("the output name is not UTF-8"));
            };
            if !parent.is_empty() {
                name = format!("{parent}/{name}");
            }
            if files.len() + dirs.len() == FILES || !team::path(&name) {
                return Ok(Some("the output exceeds the portable path or file limit"));
            }
            let kind = entry.file_type()?;
            if kind.is_dir() && record.found.is_some() {
                pending.push(name.clone());
                dirs.push(name);
                continue;
            }
            if kind.is_symlink() && source.is_some_and(|(copy, _)| *copy == name) {
                // The tree digest checks this link against the target from the plan.
                continue;
            }
            if !kind.is_file() {
                return Ok(Some("the output contains a special file or an unexpected directory"));
            }
            let meta = entry.metadata()?;
            let Some(rest) = remaining.checked_sub(meta.len()) else {
                return Ok(Some("the output exceeds the team transfer limit"));
            };
            remaining = rest;
            let Some(digest) = portable_digest(&entry.path(), meta.len(), private)? else {
                return Ok(Some("an output contains a physical path or changed during capture"));
            };
            let modified_ns = u64::try_from(
                meta.modified()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_nanos(),
            )
            .map_err(io::Error::other)?;
            let artifact = record.artifacts.iter().any(|(n, d)| n == &name && d == &digest);
            files.push(Output {
                name,
                digest,
                length: meta.len(),
                modified_ns,
                executable: super::executable(&meta),
                artifact,
            });
        }
    }
    dirs.sort_unstable();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    let manifest = Manifest {
        action: key,
        tree: record.tree,
        files: files.into(),
        dirs: dirs.into(),
        effects,
        pass: None,
        probe: None,
    };
    let Ok(body) = manifest.text(namespace) else {
        return Ok(Some("the sealed output has no portable team record"));
    };
    let blobs = dir.join("blobs");
    fs::create_dir_all(&blobs)?;
    for file in &manifest.files {
        let to = blobs.join(file.digest.hex().digits(64));
        let from = out.join(&file.name);
        // On macOS the loader can report a hard link as the executable path. A stage must never become a script input.
        let placed = if cfg!(target_os = "macos") {
            crate::sys::fs::cloned(&from, &to)
        } else {
            fs::hard_link(&from, &to).map(|()| true)
        };
        match placed {
            Ok(true) => continue,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) if e.kind() != io::ErrorKind::CrossesDevices => return Err(e),
            _ => {}
        }
        let temp = crate::sys::fs::unique(&dir.join("pending"));
        let mut source = regular(&from)?.take(file.length + 1);
        let mut target = File::create_new(&temp)?;
        let copied = io::copy(&mut source, &mut target);
        drop(target);
        match copied {
            Ok(n) if n == file.length => match super::publish_file(&temp, &to) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e),
            },
            other => {
                fs::remove_file(&temp)?;
                return Err(other.err().unwrap_or_else(invalid));
            }
        }
    }
    receipt(dir, namespace, &manifest, &body)?;
    Ok(None)
}

fn receipt(dir: &Path, namespace: &str, manifest: &Manifest, body: &str) -> io::Result<()> {
    let key = manifest.action;
    let records = dir.join("results");
    fs::create_dir_all(&records)?;
    let name = records.join(key.hex().digits(64));
    let temp = crate::sys::fs::unique(&dir.join("pending"));
    use std::io::Write as _;
    File::create_new(&temp)?.write_all(body.as_bytes())?;
    match super::publish_file(&temp, &name) {
        Ok(()) => Ok(()),
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && same_result(&Manifest::parse(&read_note(&name)?, namespace, &key)?, manifest) =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Checks each physical prefix across buffer boundaries while computing the content digest.
fn portable_digest(path: &Path, length: u64, private: &[Vec<u8>]) -> io::Result<Option<B3>> {
    let mut hash = crate::digest::B3Stream::default();
    let overlap = private.iter().map(Vec::len).max().unwrap_or(1).saturating_sub(1);
    let mut window = Vec::new();
    let mut retained = 0;
    let mut portable = true;
    crate::digest::absorb(&mut regular(path)?.take(length + 1), |chunk| {
        retained += chunk.len() as u64;
        hash.update(chunk);
        if portable {
            window.extend_from_slice(chunk);
            portable = !private
                .iter()
                .any(|prefix| window.windows(prefix.len()).any(|part| part == prefix));
            let start = window.len().saturating_sub(overlap);
            window.copy_within(start.., 0);
            window.truncate(window.len() - start);
        }
        Ok(())
    })?;
    Ok((portable && retained == length).then(|| hash.digest()))
}

/// Work performed for the verified remote hits of one command.
#[derive(Clone, Debug, Default)]
pub struct Measurement {
    /// Number of actions served by the team.
    pub hits: usize,
    /// Bytes in the verified output closure.
    pub bytes: u64,
    /// Elapsed time for signed record lookups.
    pub lookup: std::time::Duration,
    /// Elapsed time for blob transfers.
    pub transfer: std::time::Duration,
    /// Time spent verifying received data.
    pub verify: std::time::Duration,
}

impl std::ops::AddAssign for Measurement {
    fn add_assign(&mut self, other: Self) {
        self.hits += other.hits;
        self.bytes += other.bytes;
        self.lookup += other.lookup;
        self.transfer += other.transfer;
        self.verify += other.verify;
    }
}
