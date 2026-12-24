//! The storage of the state of a workspace: its state files and the logs of its builds.

use super::state;
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    format::events::{self, Log},
    sys::{fs::Unreplaced, rt},
};
use std::io::Read;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// The bytes of a state, with their count.
pub(super) type Source = (Box<dyn Read + Send>, u64);

/// State-file I/O, independent of the engine's local query values.
pub(super) struct Storage {
    pub(super) store: Option<PathBuf>,
    /// Its state directory.
    pub(super) dir: Option<PathBuf>,
    pub(super) build: String,
    /// Every candidate state file, with the directory of its workspace and its save when the run started.
    pub(super) seen: Vec<(PathBuf, PathBuf, Option<state::Saved>)>,
}

impl Storage {
    /// Opens the nearest state file in `store` and records the save of each candidate. The state that `moved` from
    /// another process of the command takes the place of that file.
    pub(super) fn open(
        store: Option<PathBuf>,
        start: &Path,
        moved: Option<&'static [u8]>,
    ) -> (Self, Option<(PathBuf, Source)>) {
        let mut storage = Self {
            build: store.is_some().then(crate::store::build).unwrap_or_default(),
            dir: store.as_ref().map(|store| store.join("state")),
            store,
            seen: Vec::new(),
        };
        let mut loaded: Option<(PathBuf, Source)> = None;
        if let Some(dir) = &storage.dir {
            // A Cargo project with no `subrosa.toml` is the root of a trial, which keeps its state too.
            let root = |dir: &&Path| dir.join(crate::MANIFEST).is_file() || dir.join("Cargo.toml").is_file();
            for candidate in start.ancestors().filter(root) {
                let path = state_path(dir, candidate, &storage.build);
                // State that cannot open is a cache miss. The command computes its inputs again.
                let file = fs::File::open(&path).ok();
                let mut prefix = Vec::new();
                let seen = file.as_ref().and_then(|file| read_save(file, &mut prefix));
                // A concurrent save can replace the path. The engine must read the same file as its generation.
                if loaded.is_none()
                    && let Some(file) = file
                    && let Ok(metadata) = file.metadata()
                {
                    let file = Box::new(io::Cursor::new(prefix).chain(file));
                    loaded = Some((path.clone(), (file, metadata.len())));
                }
                storage.seen.push((path, candidate.to_path_buf(), seen));
            }
        }
        if let (Some(moved), Some((nearest, ..))) = (moved, storage.seen.first()) {
            let path = loaded.map_or_else(|| nearest.clone(), |(path, ..)| path);
            loaded = Some((path, (Box::new(moved), moved.len() as u64)));
        }
        (storage, loaded)
    }

    /// The save of the state file `path` when the run started, or `None` when it had none.
    pub(super) fn seen(&self, path: &Path) -> Option<state::Saved> {
        (self.seen.iter())
            .find(|(seen, ..)| *seen == path)
            .and_then(|(.., seen)| *seen)
    }

    /// Whether the workspace of the candidate state file `path` is `root` or below it.
    pub(super) fn inside(&self, path: &Path, root: &Path) -> bool {
        (self.seen.iter()).any(|(seen, dir, _)| *seen == path && dir.starts_with(root))
    }
}

/// The state file for the project at `root` and this subrosa `build`: `<workspace-id>/state-<build>`. The suffix uses the
/// first eight digest bytes of `build`, in hex. Each build of subrosa keeps its own file, so two builds on one machine
/// never discard the state of the other.
pub(in crate::ops) fn state_path(dir: &Path, root: &Path, build: &str) -> PathBuf {
    let build = B3::of(build.as_bytes()).hex();
    dir.join(crate::store::workspace(root))
        .join(format!("state-{}", build.digits(16)))
}

/// The most event logs that a workspace keeps, and the most bytes of them.
const LOGS: usize = 16;
const LOG_BYTES: u64 = 64 << 20;

/// Writes `bytes` as the next event log in `dir`, then removes the oldest logs past [`LOGS`] logs or [`LOG_BYTES`]
/// bytes. A log is created whole through a hard link of the file `<operation>.tmp`, beside the mark of the build, so a
/// reader never sees a part of one, and two operations never take one number.
pub(super) fn log(dir: &Path, store: &Path, operation: &str, bytes: &[u8]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let mut logs = logs(dir, Some(store))?;
    let temporary = dir.join(format!("{operation}.tmp"));
    let advance = |number: u64| {
        number
            .checked_add(1)
            .ok_or_else(|| io::Error::other("event log numbers are exhausted"))
    };
    let mut next = advance(logs.iter().map(|&(number, _)| number).max().unwrap_or(0))?;
    let linked = fs::write(&temporary, bytes).and_then(|()| {
        loop {
            match fs::hard_link(&temporary, dir.join(next.to_string())) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => next = advance(next)?,
                linked => break linked,
            }
        }
    });
    // A write that fails, as on a full disk, also removes its part. The mark of the build goes next, so no later log
    // would remove it.
    let removed = fs::remove_file(&temporary);
    // A failed publication is the primary error. Its build mark keeps the failed log open for recovery.
    linked?;
    removed?;
    // A build that ended before its log ended before this one. The temporary file of its log goes before its mark.
    for mark in crate::exec::unended(dir) {
        for extension in ["tmp", "lock"] {
            match fs::remove_file(mark.with_extension(extension)) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    logs.push((next, bytes.len() as u64));
    logs.sort_unstable_by(|a, b| b.cmp(a));
    let mut kept = 0u64;
    for (index, &(number, size)) in logs.iter().enumerate() {
        kept = kept.saturating_add(size);
        if index >= LOGS || kept > LOG_BYTES {
            match fs::remove_file(dir.join(number.to_string())) {
                // Another operation can remove the same old log first.
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    Ok(())
}

/// Lists the number and size of each event log. A writer also recovers temporary files from abandoned store operations.
fn logs(dir: &Path, store: Option<&Path>) -> io::Result<Vec<(u64, u64)>> {
    let mut logs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(number) = events::number(&name) {
            match entry.metadata() {
                Ok(metadata) => logs.push((number, metadata.len())),
                // Another build can prune this numbered log after the directory returns its name.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        } else if let Some(store) = store
            && let Some(operation) = name.to_str().and_then(|name| name.strip_suffix(".tmp"))
        {
            // A kill before mark publication can leave only its temporary file.
            let owner = store.join("tmp").join(operation).join("operation.lock");
            if !owner.try_exists()? || crate::sys::fs::released(&owner) {
                match fs::remove_file(entry.path()) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                    _ => {}
                }
            }
        }
    }
    Ok(logs)
}

/// The newest event log in `dir`, read under the admission of `buffers`. SR5007 when there is none, when it does not
/// read, or when a build after it ended before it wrote its log, so that the log is not of the newest build.
pub(super) fn newest(dir: &Path, buffers: &rt::Budget) -> Result<Log, Diagnostic> {
    let none = || {
        Diagnostic::error("SR5007", "no build of this workspace has an event log")
            .help("run `sr build` or `sr check`, then ask again")
    };
    if crate::exec::unended(dir).next().is_some() {
        let error = Diagnostic::error("SR5007", "the newest build of this workspace left no event log");
        return Err(error
            .note("it ended before it wrote its log: a kill, an interrupt, or a crash stopped it")
            .help("run the build again, then ask again"));
    }
    let listed = match logs(dir, None) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && !dir.exists() => return Err(none()),
        listed => listed
            .map_err(|error| none().note(format!("cannot list the event logs in `{}`: {error}", dir.display())))?,
    };
    let number = listed.into_iter().map(|(number, _)| number).max().ok_or_else(none)?;
    let path = dir.join(number.to_string());
    let damaged = || {
        none().note(format!(
            "the newest log `{}` is damaged or has another format version",
            path.display()
        ))
    };
    match crate::sys::fs::read(&path, buffers) {
        Ok((_, Some(bytes))) => events::read(&bytes).ok_or_else(damaged),
        Ok((_, None)) => Err(damaged()),
        Err(error) => Err(none().note(format!("cannot read the newest log `{}`: {error}", path.display()))),
    }
}

/// The save of the state file at `path`, or `None` when there is none or its header does not read.
fn saved(path: &Path) -> Option<state::Saved> {
    read_save(&fs::File::open(path).ok()?, &mut Vec::new())
}

/// Leaves the bytes read from the file in `prefix` so the engine can consume the complete stream.
fn read_save(file: &fs::File, prefix: &mut Vec<u8>) -> Option<state::Saved> {
    file.take(4096).read_to_end(prefix).ok()?;
    state::saved(prefix)
}

/// Permission to replace exactly the state that this session opened.
#[derive(Debug)]
pub(super) struct StateWriter {
    path: PathBuf,
    _lock: crate::sys::fs::Lock,
}

impl StateWriter {
    /// Take the nonblocking lock before encoding. A new generation or a different checksum wins the race.
    pub(super) fn take(path: PathBuf, seen: Option<state::Saved>) -> io::Result<Option<Self>> {
        let lock = crate::sys::fs::lock(&path)?;
        Ok((saved(&path) == seen).then_some(Self { path, _lock: lock }))
    }

    /// Keep the lock until the atomic replacement finishes, even if the client cancels its wait.
    pub(super) fn replace(self, bytes: &[u8]) -> Result<(), Unreplaced> {
        crate::sys::fs::replace(&self.path, bytes)
    }
}

/// SR0014: the answer stands, but the next run cannot reuse the work of this run.
pub(super) fn unsaved(path: &Path, error: &io::Error, remains: Option<&Path>) -> Diagnostic {
    let warning = Diagnostic::warning("SR0014", format!("cannot save `{}`: {error}", path.display()));
    match remains {
        Some(temporary) => warning.note(format!(
            "the temporary file `{}` remains until a later save succeeds",
            temporary.display()
        )),
        None => warning,
    }
}

/// Removes a stale state file unless another writer owns or replaces it.
pub(super) fn discard(path: PathBuf, seen: Option<state::Saved>) {
    // A failed removal leaves the old file for the next sweep.
    if let Ok(Some(writer)) = StateWriter::take(path, seen) {
        fs::remove_file(&writer.path).unwrap_or_default();
    }
}
