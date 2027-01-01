//! `sr add`, `sr remove`, `sr new`, and `sr init`. A command plans each edit of a manifest in one session. Then it
//! writes each edit in place while each input that the plan read holds. Then the session ends, and the
//! command locks each domain, as `sr lock` does. When the end of the session, a load, or a lock fails, the command
//! writes each manifest back and removes a new package.
//!
//! Also the candidate of an agent: `sr check --edits` and `sr test --edits` check an edit set in a copy of
//! the workspace, and `--accept` writes it into the workspace when it passes. And `sr fix`, which writes the
//! fixes of the required check in rounds.

mod preinstantiate;
pub use preinstantiate::{Change, async_method, preinstantiate};

use std::{
    fmt::Write as _,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use super::query::{self, Answer, Build, Locks, Request, Session};
use crate::{
    diagnostic::{Diagnostic, Severity},
    digest::{B3, Sha256},
    engine::{At, Value as Shared},
    exec::{Feed, Tests},
    format::{
        self,
        cfg::Condition,
        edits::{Journal, Wrote},
        semver::Version,
        toml::{self, ArrayKind, Value, edit},
    },
    project::{self, GitRef, Root, Source},
    resolve::{Added, Addition},
    source::CRATES_IO,
    sys::{
        fs::{DraftSources, Edit, apply_ordered, normal, slashed},
        rt,
    },
    toolchain::{Mode, lower::Lints},
};

/// What `sr add` writes.
#[derive(Debug)]
pub struct Add {
    /// The executable of a tool with more than one binary.
    pub bin: Option<String>,
    /// Each dependency: its name, and the requirement after `@` as written.
    pub deps: Vec<(String, Option<String>)>,
    /// The package of `-p`. Else the member of the start directory, else the root package.
    pub package: Option<String>,
    /// `deps`, `test-deps`, or `build-deps`.
    pub table: &'static str,
    /// The features of each entry.
    pub features: Vec<String>,
    /// Whether each entry takes the default features.
    pub default_features: bool,
    /// Whether each entry is optional.
    pub optional: bool,
    /// The source of each entry: a registry by name, a directory, or a git repository.
    pub source: Source,
    /// The condition of the entry of `--when`. With none, the entry that applies on each target.
    pub when: Option<Condition>,
}

/// What `sr remove` removes.
#[derive(Debug)]
pub struct Remove {
    /// The name of each entry.
    pub names: Vec<String>,
    /// The package, as for [`Add`].
    pub package: Option<String>,
    /// The table, as for [`Add`].
    pub table: &'static str,
    /// The condition of the entry, as for [`Add`].
    pub when: Option<Condition>,
}

/// What `sr new` makes.
#[derive(Debug)]
pub struct New {
    /// The new directory, relative to the start directory of the request.
    pub path: PathBuf,
    /// The name of the package, else the name of the directory.
    pub name: Option<String>,
    /// A library, else a binary.
    pub lib: bool,
}

/// What a command changed.
#[derive(Debug)]
pub struct Edited {
    /// Each key that changed: the manifest, relative to the root, the key as a dotted path, and its new value as TOML
    /// text, or `None` for a key that it removed.
    pub keys: Vec<(String, String, Option<String>)>,
    /// The name of the package that `sr new` or `sr init` made.
    pub created: Option<String>,
    /// Files the edit created, sorted by path from the start directory. Lock files have separate records.
    pub created_files: Vec<String>,
    /// The lock of each domain, where the command locked.
    pub locks: Option<Locks>,
}

/// The edits of a command, as one session plans them.
#[derive(Default)]
struct Plan {
    /// Each edit of a manifest, with the bytes that it replaces.
    edits: Vec<(Edit, Vec<u8>)>,
    /// See [`Edited::keys`].
    keys: Vec<(String, String, Option<String>)>,
    /// The directory of a new package, and each of its files with its text.
    files: Option<PackageFiles>,
    /// See [`Edited::created`].
    created: Option<String>,
}

/// The package files to create. An existing directory and its contents belong to the user.
struct PackageFiles {
    dir: PathBuf,
    existing: bool,
    files: Vec<(&'static str, String)>,
}

/// The package of a command, as its load gives it.
struct Package {
    /// Its directory, relative to the root.
    dir: PathBuf,
    domain: usize,
    /// Each name that an entry with no requirement names: each other member, and each shared requirement of the
    /// domain.
    workspace: Vec<String>,
}

/// The dependencies of `add` in the package of the project containing `request.start`. The
/// errors are those of the load, SR4003 for a `-p` that names no package, SR1022 for an entry that one edit cannot
/// change, SR6010 for a package that no version solves, SR9003 for a defect of the editor, and those of [`query::lock`].
pub async fn add(runtime: &rt::Context, request: &Request<'_>, add: &Add) -> Answer<Edited> {
    edit(runtime, request, async |session, start| {
        let root = project::find(runtime, &mut session.engine, start).await?;
        if add.table == "tools" {
            let mut document = Document::read(runtime, session, (&root, Path::new(""))).await?;
            for (name, version) in &add.deps {
                entry(add, (name, version.as_deref(), None), &mut document)?;
            }
            return Ok((Some(root), document.plan()));
        }
        let (package, mut document) = package(runtime, session, (&root, start), add.package.as_deref()).await?;
        let drafted = drafted(runtime, session, (&root, &package), add, &document).await?;
        for (name, requirement) in &add.deps {
            let version = (drafted.iter())
                .find(|(drafted, _)| drafted == name)
                .map(|(_, version)| version.as_ref());
            entry(add, (name, requirement.as_deref(), version), &mut document)?;
            // An optional dependency takes a feature of its name that enables it, as Cargo makes one.
            if add.optional {
                document.enable(name)?;
            }
        }
        Ok((Some(root), document.plan()))
    })
    .await
}

/// The entries of `remove` in the package of the project containing `request.start`, and each feature entry that names
/// one. SR1006 for a name with no entry. The other errors are those of [`add`].
pub async fn remove(runtime: &rt::Context, request: &Request<'_>, remove: &Remove) -> Answer<Edited> {
    edit(runtime, request, async |session, start| {
        let root = project::find(runtime, &mut session.engine, start).await?;
        let mut document = if remove.table == "tools" {
            Document::read(runtime, session, (&root, Path::new(""))).await?
        } else {
            package(runtime, session, (&root, start), remove.package.as_deref())
                .await?
                .1
        };
        for name in &remove.names {
            document.remove_entry(&[remove.table], name, remove.when.as_ref())?;
        }
        Ok((Some(root), document.plan()))
    })
    .await
}

/// The package of `new`: a member of the workspace above it, else a new root. A lone package
/// above it becomes a root with `[workspace]`. SR1022 for a directory that exists. SR5067 for a member whose path from
/// the root is not UTF-8. The other errors are those of the load and of [`query::lock`].
pub async fn new(runtime: &rt::Context, request: &Request<'_>, new: &New) -> Answer<Edited> {
    create(runtime, request, new, false).await
}

/// The package of `new` in a directory that can exist, as for [`new`]. Each existing source file stays. A Cargo
/// manifest there gives SR1022, with the help to run `sr import`.
pub async fn init(runtime: &rt::Context, request: &Request<'_>, new: &New) -> Answer<Edited> {
    create(runtime, request, new, true).await
}

async fn create(runtime: &rt::Context, request: &Request<'_>, new: &New, init: bool) -> Answer<Edited> {
    edit(runtime, request, async |session, start| {
        let dir = normal(&start.join(&new.path));
        let existing = match std::fs::symlink_metadata(&dir) {
            Ok(_) if !init => {
                let error = Diagnostic::error("SR1022", format!("`{}` exists", new.path.display()));
                return Err(vec![error.help("name a new directory")]);
            }
            Ok(meta) if meta.is_dir() => true,
            Ok(_) => {
                return Err(vec![unedited(
                    &dir.display().to_string(),
                    "the path must be a directory",
                )]);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(vec![unedited(&dir.display().to_string(), &error.to_string())]),
        };
        if existing {
            for (manifest, help) in [
                (crate::MANIFEST, "run `sr build` in the existing project"),
                (
                    "Cargo.toml",
                    "run `sr import --check` to try the migration, or `sr import` to migrate",
                ),
            ] {
                match dir.join(manifest).symlink_metadata() {
                    Ok(_) => {
                        return Err(vec![
                            unedited(manifest, "the project already has this manifest").help(help),
                        ]);
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(vec![unedited(manifest, &error.to_string())]),
                }
            }
        }
        let name = (new.name.clone())
            .or_else(|| dir.file_name().map(|name| name.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let (file, source) = match new.lib {
            true => ("src/lib.rs", String::new()),
            false => (
                "src/main.rs",
                "fn main() {\n    println!(\"Hello, world!\");\n}\n".to_owned(),
            ),
        };
        let manifest = format!("[package]\nname = {}\nedition = \"2024\"\n", toml::quote(&name));
        let mut files = vec![(crate::MANIFEST, manifest)];
        if !existing || (!dir.join(file).is_file() && (new.lib || !dir.join("src/lib.rs").is_file())) {
            if existing && dir.join("src").is_symlink() {
                return Err(vec![unedited(
                    "src",
                    "a source template cannot create a file through this symbolic link",
                )]);
            }
            files.push((file, source));
        }
        let files = Some(PackageFiles {
            dir: dir.clone(),
            existing,
            files,
        });
        let Some(above) = (dir.ancestors().skip(1)).find(|parent| parent.join(crate::MANIFEST).is_file()) else {
            let plan = Plan {
                files,
                created: Some(name),
                ..Plan::default()
            };
            return Ok((None, plan));
        };
        let root = project::find(runtime, &mut session.engine, above).await?;
        let member = dir.strip_prefix(&root.dir).unwrap_or(&dir);
        // Cargo refuses such a member also where a `!` entry holds it.
        if member.to_str().is_none() {
            let cause = "`members` holds each path as text, and rustc takes no argument that is not UTF-8";
            return Err(vec![project::not_utf8(member, cause)]);
        }
        let member = slashed(member);
        let mut document = Document::read(runtime, session, (&root, Path::new(""))).await?;
        let members = document.members()?;
        // A package that a `!` entry holds is a root of its own.
        if root.workspace && project::bang_entry(&members, Path::new(&member)).is_some() {
            let plan = Plan {
                files,
                created: Some(name),
                ..Plan::default()
            };
            return Ok((None, plan));
        }
        if !root.workspace || !project::takes(&members, Path::new(&member)) {
            let members: Vec<&String> = members.iter().chain([&member]).collect();
            document.set(&["workspace"], "members", &toml::string_array(&members))?;
        }
        let plan = Plan {
            files,
            created: Some(name),
            ..document.plan()
        };
        Ok((Some(root), plan))
    })
    .await
}

/// Plans in one session with `plan`, then writes, ends the session, and locks, as the module states. `plan` gives the
/// root of the project that it edits.
async fn edit(
    runtime: &rt::Context,
    request: &Request<'_>,
    plan: impl AsyncFnOnce(&mut Session, &Path) -> Result<(Option<Shared<Root>>, Plan), Vec<Diagnostic>>,
) -> Answer<Edited> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Answer::failed(errors),
    };
    let planned = plan(&mut session, &start).await;
    let root = planned.as_ref().ok().and_then(|(root, _)| root.clone());
    // The write follows the check of the inputs at once, before the save of the state.
    let written = match planned {
        Ok((_, plan)) => write(runtime, request, &mut session, root.as_deref(), plan).await,
        Err(errors) => Err(errors),
    };
    let (run, warnings, ended) = session.close(runtime, root.as_deref(), request.explain).await;
    let result = match written {
        Ok(written) => written.lock(runtime, request, root.as_deref(), &start, ended).await,
        Err(errors) => Err(errors),
    };
    Answer {
        result,
        warnings,
        run,
        resolved: Vec::new(),
    }
}

/// What an edit wrote, and what its undo needs.
struct Written {
    /// See [`Edited::keys`].
    keys: Vec<(String, String, Option<String>)>,
    /// See [`Edited::created`].
    created: Option<String>,
    /// The directory of the new package.
    package: Option<PathBuf>,
    /// The edits of the manifests, until they settle.
    revision: Revision,
}

/// Each file that a command writes after an edit set, with its bytes before the set, `None` for no file.
type Before = [(PathBuf, Option<Vec<u8>>)];

/// The lockfile digests that a fix round read or wrote. Each resolver checks its input before recording its intent.
pub(crate) struct FixLocks {
    journal: Option<(PathBuf, Arc<crate::sys::fs::Lock>)>,
    files: Vec<(PathBuf, Option<B3>)>,
}

impl FixLocks {
    pub(crate) fn intent(
        &self,
        path: &Path,
        base: Option<B3>,
        new: B3,
    ) -> io::Result<Option<(PathBuf, Arc<crate::sys::fs::Lock>)>> {
        if !self.files.iter().any(|(file, held)| file == path && *held == base) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the lockfile changed during the fix",
            ));
        }
        Ok(self
            .journal
            .as_ref()
            .map(|(journal, lease)| (lock_intent(journal, path, new), lease.clone())))
    }

    pub(crate) fn wrote(&mut self, path: &Path, digest: B3) {
        let (_, held) = self
            .files
            .iter_mut()
            .find(|(file, _)| file == path)
            .expect("the fix checked this lockfile");
        *held = Some(digest);
    }
}

/// Domain locks are peers in the project root. The journal owns each empty file that names an intended digest.
fn lock_intent(journal: &Path, lock: &Path, digest: B3) -> PathBuf {
    let name = lock.file_name().unwrap_or_default();
    let key = B3::of(&crate::format::native::bytes(name)).hex();
    journal
        .with_extension("locks")
        .join(format!("{}-{}", key.digits(64), digest.hex().digits(64)))
}

/// The journal path, its lease through the last write, and the directories to flush before settlement.
type HeldJournal = (PathBuf, Arc<crate::sys::fs::Lock>, Vec<PathBuf>);

/// An edit set that the workspace holds until it settles. A drop before it settles, such as on an interrupt, rolls it
/// back. A revision that settles or goes back ends its journal.
#[derive(Default)]
pub(super) struct Revision {
    /// Directories created for new files. Rollback removes only those that are still empty.
    directories: Vec<PathBuf>,
    backs: Vec<Edit>,
    state: Option<PathBuf>,
    journal: Option<HeldJournal>,
    later: bool,
}

impl Revision {
    /// Writes `edits` while the caller holds the workspace lock. The journal and the new bytes reach disk before the first rename.
    /// If rollback fails, the journal keeps the original bytes for the next command. An error names the affected file.
    pub(super) fn write(
        edits: &[Edit],
        (backs, later): (Vec<Edit>, &Before),
        (root, state): (&Path, Option<PathBuf>),
        new_package: Option<&Path>,
    ) -> Result<Self, (PathBuf, io::Error)> {
        let journal = match &state {
            Some(state) if !backs.is_empty() => Some(journaled(state, root, &backs, later)?),
            _ => None,
        };
        let (files, dirs): (Vec<PathBuf>, Vec<PathBuf>) = (journal.iter())
            .map(|(path, ..)| (path.clone(), path.parent().unwrap_or(path).to_path_buf()))
            .unzip();
        let mut revision = Self {
            directories: Vec::new(),
            backs: Vec::new(),
            later: !later.is_empty(),
            state,
            journal,
        };
        if let Some(package) = new_package {
            if let Some(parent) = package.parent() {
                revision.create_parents(parent)?;
            }
            std::fs::create_dir(package).map_err(|error| (package.to_path_buf(), error))?;
            revision.directories.push(package.to_path_buf());
        }
        for edit in edits.iter().filter(|edit| edit.base.is_none()) {
            if let Some(parent) = edit.path.parent() {
                revision.create_parents(parent)?;
            }
        }
        if let Err((index, error)) = apply_ordered(edits, None, (&files, &dirs)) {
            // A failed rollback needs recovery. A staged write that changed nothing can settle immediately.
            if !edits.iter().all(Edit::at_base) {
                drop(revision.journal.take());
            }
            return Err((edits[index].path.clone(), error));
        }
        revision.backs = backs;
        Ok(revision)
    }

    /// Records ownership only when this revision creates a directory.
    fn create_parents(&mut self, parent: &Path) -> Result<(), (PathBuf, io::Error)> {
        let missing: Vec<_> = parent.ancestors().take_while(|dir| !dir.exists()).collect();
        for dir in missing.into_iter().rev() {
            match std::fs::create_dir(dir) {
                Ok(()) => self.directories.push(dir.to_path_buf()),
                Err(error)
                    if error.kind() == io::ErrorKind::AlreadyExists
                        && dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) => {}
                Err(error) => return Err((dir.to_path_buf(), error)),
            }
        }
        Ok(())
    }

    /// Keeps the edit set, and ends its journal.
    pub(super) async fn settle(mut self, runtime: &rt::Context) -> Result<(), Diagnostic> {
        self.directories.clear();
        self.backs.clear();
        if let Some((path, file, dirs)) = self.journal.take() {
            runtime
                .blocking(0, move || {
                    crate::store::end_journal(&path, &file, &dirs).map_err(|error| journal_error(&path, &error))
                })
                .await?;
        }
        Ok(())
    }

    /// Each file of the set with the digest of its new bytes, `None` for a removal ([`Engine::published`]).
    ///
    /// [`Engine::published`]: crate::engine::Engine::published
    fn edits(&self) -> Vec<(PathBuf, Option<B3>)> {
        (self.backs.iter()).map(|back| (back.path.clone(), back.base)).collect()
    }

    /// Rolls the edit set back: each file takes the bytes of its base again, while it holds the bytes of its edit. A
    /// file that another writer changed keeps its bytes, and so does each other file of the set. Gives that file and
    /// the error.
    async fn roll_back(mut self, runtime: &rt::Context) -> Result<(), (PathBuf, io::Error)> {
        let (backs, state, journal) = (std::mem::take(&mut self.backs), self.state.take(), self.journal.take());
        let rolled = move || {
            (apply_ordered(&backs, state.as_deref(), (&[], &[])))
                .map_err(|(index, error)| (backs[index].path.clone(), error))?;
            if let Some((path, file, dirs)) = journal {
                crate::store::end_journal(&path, &file, &dirs).map_err(|error| (path, error))?;
            }
            Ok(())
        };
        runtime.blocking(0, rolled).await
    }
}

/// Writes `plan` while each input that the plan in `session` read holds, under the lock of the workspace of the project
/// at `root`. SR5032 names an input that changed since its read, and the command writes nothing.
async fn write(
    runtime: &rt::Context,
    request: &Request<'_>,
    session: &mut Session,
    root: Option<&Root>,
    plan: Plan,
) -> Result<Written, Vec<Diagnostic>> {
    let state = match root {
        Some(root) => query::state(runtime, request, &root.dir).await?,
        None => None,
    };
    let held = match query::accept(runtime, &mut session.engine, state.clone()).await? {
        Ok(held) => held,
        Err(query::Refused::Changed(path)) => {
            return Err(vec![query::stale(&path, root.map(|root| &*root.dir))]);
        }
        Err(query::Refused::Locked(error)) => {
            let lock = state.unwrap_or_default().join(crate::sys::fs::WORKSPACE_LOCK);
            return Err(vec![unedited(&lock.display().to_string(), &error.to_string())]);
        }
    };
    let Plan {
        edits,
        keys,
        files,
        created,
    } = plan;
    let package = files.as_ref().map(|files| files.dir.clone());
    let (mut edits, olds): (Vec<Edit>, Vec<Vec<u8>>) = edits.into_iter().unzip();
    let mut backs: Vec<Edit> = (edits.iter().zip(olds))
        .map(|(edit, old)| edit.back(Some(old)))
        .collect();
    let dir = root.map(|root| root.dir.to_path_buf()).unwrap_or_default();
    let revision = runtime
        .blocking(0, move || {
            let _held = held;
            let mut new_package = None;
            if let Some(PackageFiles { dir, existing, files }) = files {
                for (file, text) in files {
                    let edit = Edit {
                        path: dir.join(file),
                        base: None,
                        bytes: Some(text.into_bytes()),
                    };
                    backs.push(edit.back(None));
                    edits.push(edit);
                }
                new_package = (!existing).then_some(dir);
            }
            Revision::write(&edits, (backs, &[]), (&dir, state), new_package.as_deref())
        })
        .await
        .map_err(|(path, error)| vec![unedited(&path.display().to_string(), &error.to_string())])?;
    Ok(Written {
        keys,
        created,
        package,
        revision,
    })
}

impl Drop for Revision {
    fn drop(&mut self) {
        // A cancelled fix can still have a lockfile writer. Recovery reads every durable intent after its lease ends.
        if self.later && !self.backs.is_empty() && self.journal.is_some() {
            return;
        }
        if !self.backs.is_empty() && apply_ordered(&self.backs, self.state.as_deref(), (&[], &[])).is_err() {
            // Drop has no caller for the error. Keep the journal for workspace recovery.
            return;
        }
        if let Some((path, file, dirs)) = self.journal.take() {
            // Drop has no caller for the error. Recovery can remove a journal which remains.
            drop(crate::store::end_journal(&path, &file, &dirs));
        }
        for dir in self.directories.iter().rev() {
            // A later writer can own a file here. Drop can remove only empty directories.
            drop(std::fs::remove_dir(dir));
        }
    }
}

/// Creates the journal of `backs` and `later` in the state directory `state`. Gives it with the directory of each file
/// of the set, or the file of an error.
fn journaled(state: &Path, root: &Path, backs: &[Edit], later: &Before) -> Result<HeldJournal, (PathBuf, io::Error)> {
    let relative = |path: &Path| path.strip_prefix(root).map_or_else(|_| slashed(path), slashed);
    let files = (backs.iter())
        .map(|back| {
            let wrote = back.base.map_or(Wrote::Nothing, Wrote::Bytes);
            (relative(&back.path), wrote, back.bytes.clone())
        })
        .chain(
            later
                .iter()
                .map(|(path, old)| (relative(path), Wrote::Later, old.clone())),
        )
        .collect();
    let journal = Journal {
        process: std::process::id(),
        files,
    };
    let paths = (backs.iter().map(|back| back.path.as_path())).chain(later.iter().map(|(path, _)| path.as_path()));
    let dirs = crate::sys::fs::parents(paths);
    (crate::store::journal(state, &format::edits::journal(&journal)))
        .map(|(path, file)| (path, Arc::new(file), dirs))
        .map_err(|error| (state.to_path_buf(), error))
}

/// Rolls back the edit set of each command of the workspace at `root` that ended before its set settled, as on a kill:
/// each journal in the state directory `state` whose lock is free. The caller holds the lock of
/// the workspace. SR1029 for a set that went back, SR1032 for a set that stays, and SR1033 for a journal that does not
/// read, which stays. Each later diagnostic is a note of the first.
pub(super) fn recover(root: &Path, state: &Path) -> Option<Diagnostic> {
    let real = crate::sys::fs::real(root).unwrap_or_else(|_| root.to_path_buf());
    let mut found = Vec::new();
    let journals = match crate::store::ended_journals(state) {
        Ok(journals) => journals,
        Err(error) => return Some(unreadable(&state.join(crate::store::EDITS), &error)),
    };
    for (path, file, record) in journals {
        // A file of the journal must be below the root, as each edit of its set was.
        let files = (format::edits::journaled(&record)).and_then(|journal| {
            let files = (journal.files.into_iter())
                .map(|(name, wrote, old)| {
                    let below = crate::sys::fs::confined(root, &real, Path::new(&name)).ok()?;
                    Some((root.join(below), name, wrote, old))
                })
                .collect::<Option<Vec<_>>>()?;
            Some((journal.process, files))
        });
        let dirs = match files {
            // An empty journal settled.
            _ if record.is_empty() => Vec::new(),
            Some((process, files)) => {
                match recovered(&path, process, &files) {
                    Ok(diagnostic) => found.extend(diagnostic),
                    Err(error) => {
                        found.push(error);
                        continue;
                    }
                }
                crate::sys::fs::parents(files.iter().map(|(path, ..)| path.as_path()))
            }
            None => {
                found.push(unreadable(&path, &"the journal is damaged or has an unknown format"));
                continue;
            }
        };
        if let Err(error) = crate::store::end_journal(&path, &file, &dirs) {
            found.push(journal_error(&path, &error));
        }
    }
    let mut found = found.into_iter();
    let first = found.next()?;
    Some(found.fold(first, |first, later| first.note(later.message.clone())))
}

/// SR1033 preserves a journal when its contents or its lease cannot be established.
pub(super) fn unreadable(path: &Path, cause: &dyn std::fmt::Display) -> Diagnostic {
    Diagnostic::warning(
        "SR1033",
        format!("subrosa cannot read the journal `{}` of an edit set", path.display()),
    )
    .note(cause.to_string())
    .note("the workspace can hold part of an edit set")
    .help("check the workspace, then restore access or repair the journal before retrying")
}

/// The recovery of one edit set ([`recover`]) from the temporary files of the dead command `process`, which
/// `sys::fs::apply` names. The set goes back whole, also a file that a kill left with no entry between the two renames
/// of its replacement. When another writer changed a file, the set stays whole instead: a file with no entry takes the
/// new bytes of the set from its staged temporary file, else its old bytes, with a note. A temporary file goes only
/// when its file holds its bytes, or when it holds the bytes of the set at a file that went back.
fn recovered(
    journal: &Path,
    process: u32,
    files: &[(PathBuf, String, Wrote, Option<Vec<u8>>)],
) -> Result<Option<Diagnostic>, Diagnostic> {
    let (mut backs, mut torn, mut changed, mut notes) = (Vec::new(), Vec::new(), None, Vec::new());
    for (path, name, wrote, old) in files {
        let holds = match crate::sys::fs::digest(path) {
            Ok(digest) => Some(digest),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(retry_recovery(path, &error)),
        };
        let was = old.as_deref().map(B3::of);
        if holds == was {
            continue;
        }
        let back = Edit {
            path: path.clone(),
            base: holds,
            bytes: old.clone(),
        };
        let mut wrote = *wrote;
        if wrote == Wrote::Later {
            // During a fallback rename the new lockfile can still have its staging name.
            let candidates = holds.into_iter().chain(
                holds
                    .is_none()
                    .then(|| leftovers(path, process))
                    .into_iter()
                    .flatten()
                    .map(|(_, digest)| digest),
            );
            let mut known = None;
            for digest in candidates {
                let marker = lock_intent(journal, path, digest);
                if marker.try_exists().map_err(|error| retry_recovery(&marker, &error))? {
                    known = Some(digest);
                    break;
                }
            }
            let Some(digest) = known else {
                changed.get_or_insert(name.as_str());
                continue;
            };
            wrote = Wrote::Bytes(digest);
        }
        match wrote {
            Wrote::Nothing if holds.is_none() => backs.push(back),
            Wrote::Bytes(digest) if holds == Some(digest) => backs.push(back),
            _ if holds.is_none() && leftovers(path, process).any(|(_, digest)| Some(digest) == was) => {
                torn.push((back, name, wrote));
            }
            _ => {
                changed.get_or_insert(name.as_str());
            }
        }
    }
    let restore = match changed {
        Some(_) => {
            let mut whole = Vec::with_capacity(torn.len());
            for (back, name, wrote) in torn {
                let staged = (leftovers(&back.path, process))
                    .find(|(_, digest)| wrote == Wrote::Bytes(*digest))
                    .map(|(staged, _)| std::fs::read(&staged).map_err(|error| retry_recovery(&staged, &error)))
                    .transpose()?;
                if staged.is_none() {
                    notes.push(format!(
                        "`{name}` takes its old bytes, because its new bytes are gone, so the set is not whole"
                    ));
                }
                whole.push(Edit {
                    bytes: staged.or(back.bytes),
                    ..back
                });
            }
            whole
        }
        None => {
            backs.extend(torn.into_iter().map(|(back, ..)| back));
            backs
        }
    };
    apply_ordered(&restore, None, (&[], &[])).map_err(|(index, error)| retry_recovery(&restore[index].path, &error))?;
    for (path, name, wrote, old) in files {
        let holds = crate::sys::fs::digest(path).ok();
        let back =
            holds.is_some_and(|holds| old.as_deref().map(B3::of) == Some(holds)) || (holds.is_none() && old.is_none());
        let set = match wrote {
            Wrote::Bytes(digest) => Some(*digest),
            Wrote::Nothing | Wrote::Later => None,
        };
        for (left, digest) in leftovers(path, process) {
            if Some(digest) == holds || (back && Some(digest) == set) {
                std::fs::remove_file(&left).unwrap_or_default();
            } else {
                notes.push(format!("`{}` keeps an earlier copy of `{name}`", left.display()));
            }
        }
    }
    let diagnostic = match changed {
        None if restore.is_empty() => return Ok(None),
        None => Diagnostic::warning("SR1029", "subrosa rolled back an edit set that did not settle")
            .note("its command ended before its answer, or the host failed before the end of the set reached the disk")
            .help("run the command of that edit set again"),
        Some(name) => kept_set(&format!("`{name}` changed after subrosa wrote it")),
    };
    Ok(Some(notes.into_iter().fold(diagnostic, Diagnostic::note)))
}

fn retry_recovery(path: &Path, error: &io::Error) -> Diagnostic {
    Diagnostic::warning("SR1032", format!("cannot recover `{}`: {error}", path.display()))
        .help("correct the file error and run the command again. The journal retains the original files")
}

/// SR1032: the workspace keeps an edit set that did not settle, for `cause`.
fn kept_set(cause: &str) -> Diagnostic {
    Diagnostic::warning(
        "SR1032",
        format!("the workspace keeps an edit set that did not settle: {cause}"),
    )
    .help("check the workspace, and edit it by hand")
}

/// Reports a filesystem failure while settling the edit journal.
fn journal_error(path: &Path, error: &io::Error) -> Diagnostic {
    unedited(
        &path.display().to_string(),
        &format!("cannot settle the edit journal: {error}"),
    )
}

/// Each temporary file of the command `process` beside the file `path` (`<name>.<process>.<count>`, as `sys::fs::apply`
/// names it), with its digest.
fn leftovers(path: &Path, process: u32) -> impl Iterator<Item = (PathBuf, B3)> {
    let (dir, prefix) = match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => (dir.to_path_buf(), format!("{}.{process}.", name.to_string_lossy())),
        _ => (PathBuf::new(), String::new()),
    };
    (std::fs::read_dir(&dir).into_iter().flatten().flatten()).filter_map(move |entry| {
        let count = entry.file_name().to_str()?.strip_prefix(&prefix)?.to_owned();
        let numbered = !prefix.is_empty() && !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit());
        let path = entry.path();
        numbered.then(|| crate::sys::fs::digest(&path).ok().map(|digest| (path, digest)))?
    })
}

impl Written {
    /// Once the session `ended` with no error, locks the project at `root`, else loads the new lone package. A failure
    /// writes each manifest back and removes the new package.
    async fn lock(
        self,
        runtime: &rt::Context,
        request: &Request<'_>,
        root: Option<&Root>,
        start: &Path,
        ended: Result<(), Vec<Diagnostic>>,
    ) -> Result<Edited, Vec<Diagnostic>> {
        let checked = match (ended, root, &self.package) {
            (Err(errors), ..) => Err(errors),
            (Ok(()), Some(root), _) => {
                let request = Request {
                    start: &root.dir,
                    ..*request
                };
                query::lock(runtime, &request).await.result.map(Some)
            }
            (Ok(()), None, Some(dir)) => project::load(runtime, dir).await.map(|_| None),
            (Ok(()), None, None) => Ok(None),
        };
        match checked {
            Ok(locks) => {
                let start = normal(start);
                let mut created_files: Vec<_> = self
                    .revision
                    .backs
                    .iter()
                    .filter(|back| back.bytes.is_none())
                    .map(|back| {
                        let path = crate::sys::fs::relative(&start, &back.path);
                        String::from_utf8_lossy(&crate::sys::fs::slashed_bytes(&path)).into_owned()
                    })
                    .collect();
                created_files.sort_unstable();
                self.revision.settle(runtime).await.map_err(|error| vec![error])?;
                Ok(Edited {
                    keys: self.keys,
                    created: self.created,
                    created_files,
                    locks,
                })
            }
            Err(mut errors) => {
                if let Err((path, error)) = self.revision.roll_back(runtime).await {
                    errors.push(unedited(&path.display().to_string(), &error.to_string()));
                }
                Err(errors)
            }
        }
    }
}

/// What a candidate gave beside its build.
#[derive(Debug)]
pub struct Candidate {
    /// Each edit: its path relative to the root with `/`, its base, and the SHA-256 of its new bytes, or `None` for a
    /// deletion. The SHA-256 is the base of the file after an acceptance.
    pub edits: Vec<(String, Option<Sha256>, Option<Sha256>)>,
    /// Whether the candidate passed: no error, no change of an input, and each run passed.
    pub passed: bool,
    /// Whether the workspace holds the edit set.
    pub accepted: bool,
    /// The time of each stage that ran, in order.
    pub times: Vec<(&'static str, Duration)>,
    /// Why the workspace does not hold an edit set that passed: SR5032, SR1027, SR5037, or SR1028.
    pub refused: Vec<Diagnostic>,
}

/// An edit of a candidate, as the session read its file.
struct Captured {
    /// The path relative to the workspace root.
    relative: PathBuf,
    /// The SHA-256 base that the edit set gives.
    base: Option<Sha256>,
    /// The base that the session read, or `None` for a new file.
    old: Option<Arc<rt::Bytes>>,
    /// The replacement bytes, or `None` for a deletion.
    bytes: Option<Vec<u8>>,
}

/// What the build of an edit set in a copy of the workspace is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// The verdict only.
    Check,
    /// The edit set goes into the workspace when the candidate passes, and then the request builds there.
    Accept,
    /// The verdict on a rename in an editor, which writes the edits next. The build shares its results with the saved
    /// workspace, and runs the build-time code that the next save runs.
    Rename,
}

/// `sr check --edits` and `sr test --edits`: the build of the request `plan` in `mode`,
/// with the runs of `tests` when it has them, on a copy of the workspace that holds `request.start` with `edits`, for
/// `purpose`. The errors are those of the load, SR0017 for two edits of one file, SR1025 for a path outside the
/// workspace, SR1026 for a file that does not hold its base, SR5001 with no store, SR5038 for a copy that fails, and
/// those of [`query::execute`].
pub async fn candidate(
    runtime: &rt::Context,
    request: &Request<'_>,
    (plan, mode, tests): (&crate::plan::Request, Mode, Option<Tests>),
    (edits, purpose): (Vec<format::edits::Edit>, Purpose),
    (fail_fast, feed): (bool, Option<Arc<Feed>>),
) -> Answer<(Build, Candidate)> {
    let feed = feed.unwrap_or_default();
    let answer = Session::found(runtime, request, async |session, root| {
        let (what, edits) = ((plan, mode, tests), (edits, purpose));
        evaluated(
            runtime,
            request,
            (session, root),
            what,
            edits,
            (fail_fast, Arc::clone(&feed)),
        )
        .await
    })
    .await;
    feed.release_candidate(answer.result.is_ok());
    answer
}

/// The candidate of [`candidate`] in the session of the workspace at `root`.
async fn evaluated(
    runtime: &rt::Context,
    request: &Request<'_>,
    (session, root): (&mut Session, &Root),
    (plan, mode, tests): (&crate::plan::Request, Mode, Option<Tests>),
    (edits, purpose): (Vec<format::edits::Edit>, Purpose),
    (fail_fast, feed): (bool, Arc<Feed>),
) -> Result<(Build, Candidate), Vec<Diagnostic>> {
    let store = session.store("check a candidate")?;
    let mut times = Vec::new();
    let clock = Instant::now();
    let captured = capture(runtime, session, root, edits).await?;
    times.push(("capture", clock.elapsed()));
    let clock = Instant::now();
    let saved = Arc::clone(&root.dir);
    let (slot, copy, (captured, linked)) = copied(
        runtime,
        session,
        (root, &store, DraftSources::default()),
        move |copy, real, sources| {
            for file in &captured {
                write_copy((copy, real), &saved, &file.relative, file.bytes.as_deref())?;
            }
            Ok((captured, sources.linked))
        },
    )
    .await?;
    times.push(("copy", clock.elapsed()));
    let clock = Instant::now();
    // Each record names the root of the workspace, not the copy.
    let real = (runtime.real_path(root.dir.to_path_buf()).await).unwrap_or_else(|_| root.dir.to_path_buf());
    let view = Arc::new(crate::engine::inputs::Candidate {
        edits: captured.iter().map(|file| file.relative.clone()).collect(),
        rename: (purpose == Purpose::Rename).then(|| crate::store::workspace(&real)),
        saved: real,
        document: None,
        original: None,
        linked,
        #[cfg(windows)]
        sources: DraftSources::default(),
    });
    drop(feed.workspace.set(view.saved.clone()));
    // The copy is a workspace of its own, so it takes no session that `sr ci` holds for the workspace.
    let candidate = Request {
        start: &copy,
        held: None,
        ..*request
    };
    let mut before = Vec::new();
    let planned = async |session: &mut Session, root: &Root| {
        session.engine.candidate = Some(view);
        if purpose == Purpose::Accept && !request.locked {
            before = locks(runtime, session, root).await?;
        }
        Ok((plan.clone(), None))
    };
    let built = query::built(
        runtime,
        &candidate,
        (planned, mode, false),
        (fail_fast, Some(feed), tests),
    )
    .await;
    times.push(("evaluate", clock.elapsed()));
    let build = built.result?;
    if let Err(errors) = &build.outcome
        && errors.iter().any(|error| error.code == "SR5038")
    {
        return Err(errors.clone());
    }
    let edits = (captured.iter())
        .map(|captured| {
            let digest = captured.bytes.as_deref().map(Sha256::of);
            (slashed(&captured.relative), captured.base, digest)
        })
        .collect();
    let mut candidate = Candidate {
        edits,
        passed: build.passed(),
        accepted: false,
        times,
        refused: Vec::new(),
    };
    if purpose == Purpose::Accept && candidate.passed {
        // The saved build can use the private check only after it verifies the same inputs at their saved paths.
        let source = |file: &Captured| {
            file.old.is_some() && file.bytes.is_some() && file.relative.extension().is_some_and(|ext| ext == "rs")
        };
        if mode == Mode::Check
            && captured.iter().all(source)
            && let Ok(outcome) = &build.outcome
        {
            session.engine.lend(crate::exec::Accepted(outcome.clone()));
        }
        let mut changes: Vec<_> = captured
            .into_iter()
            .map(|file| {
                let edit = Edit {
                    path: root.dir.join(file.relative),
                    base: file.old.as_ref().map(|bytes| B3::of(bytes)),
                    bytes: file.bytes,
                };
                (edit, file.old.map(|bytes| bytes.to_vec()))
            })
            .collect();
        // Publish each lock that the copy resolved in the same transaction as its manifests.
        let prepared = async {
            for (path, old) in before {
                let Some(lock) = built.resolved.iter().find(|lock| copy.join(&lock.file) == path) else {
                    continue;
                };
                let real = root.dir.join(&lock.file);
                if changes.iter().any(|(edit, _)| edit.path == real) {
                    continue;
                }
                let bytes = runtime
                    .blocking(0, move || std::fs::read(path))
                    .await
                    .map_err(|error| vec![unpublished(&real, &error)])?;
                let edit = Edit {
                    path: real,
                    base: old.as_deref().map(B3::of),
                    bytes: Some(bytes),
                };
                changes.push((edit, old));
            }
            Ok::<_, Vec<Diagnostic>>(changes)
        }
        .await;
        drop(slot);
        let published = match prepared {
            Ok(changes) => publish(runtime, request, (session, root), (plan, mode, store), changes).await,
            Err(errors) => Err((Vec::new(), errors)),
        };
        match published {
            Ok(times) => {
                candidate.accepted = true;
                candidate.times.extend(times);
            }
            Err((times, errors)) => {
                candidate.refused = errors;
                candidate.times.extend(times);
            }
        }
    }
    Ok((build, candidate))
}

/// Each edit of `edits` as an edit of the workspace at `root`, with the bytes of its base. The session reads each file,
/// so the acceptance checks it again. SR0017 for a file that two edits name, SR1025 for a path outside the workspace,
/// and SR1026 for a file that does not hold its base.
async fn capture(
    runtime: &rt::Context,
    session: &mut Session,
    root: &Root,
    edits: Vec<format::edits::Edit>,
) -> Result<Vec<Captured>, Vec<Diagnostic>> {
    let dir = root.dir.clone();
    let confined = runtime
        .blocking(0, move || {
            let real = crate::sys::fs::real(&dir).unwrap_or_else(|_| dir.to_path_buf());
            (edits.into_iter())
                .map(|edit| (crate::sys::fs::confined(&dir, &real, Path::new(&edit.path)), edit))
                .collect::<Vec<_>>()
        })
        .await;
    let (mut captured, mut errors): (Vec<Captured>, Vec<Diagnostic>) = (Vec::new(), Vec::new());
    for (relative, edit) in confined {
        let relative = match relative {
            Ok(relative) => relative,
            Err(error) => {
                let message = format!("the edit of `{}` names no file of the workspace: {error}", edit.path);
                errors.push(Diagnostic::error("SR1025", message).help("name a file below the root, and no link"));
                continue;
            }
        };
        if captured.iter().any(|known| known.relative == relative) {
            let file = slashed(&relative);
            let error = Diagnostic::error("SR0017", format!("the edit set edits `{file}` twice"));
            errors.push(error.help("give one edit for each file"));
            continue;
        }
        let path = root.dir.join(&relative);
        let old = session.engine.read(runtime, &path).await?;
        let held = old.as_ref().map(|bytes| Sha256::of(bytes));
        if held != edit.base {
            let file = slashed(&relative);
            let holds = held.map_or_else(|| "no file".to_owned(), |held| format!("`{held}`"));
            let error = Diagnostic::error("SR1026", format!("`{file}` does not hold the base of its edit"))
                .note(format!("it holds {holds}"))
                .help("read the file again, and give the edit on its new base");
            errors.push(error);
            continue;
        }
        captured.push(Captured {
            relative,
            base: edit.base,
            old,
            bytes: edit.content.map(String::into_bytes),
        });
    }
    match errors.is_empty() {
        true => Ok(captured),
        false => Err(errors),
    }
}

/// Brings the copy of the workspace at `root` in the first free slot of `target/candidates/` up to date, as
/// `sr import --check` copies it, with a link to each `.git`. Then applies `write` to the copy. Gives the lock of the
/// slot, which the candidate holds while it runs, and the root of the copy. A slot keeps its copy and its session
/// state, so the next candidate copies and reads only what changed. SR5038 when the copy fails.
pub(super) async fn copied<T: Send + 'static>(
    runtime: &rt::Context,
    session: &mut Session,
    (root, store, mut sources): (&Root, &Path, DraftSources),
    write: impl FnOnce(&Path, &Path, DraftSources) -> io::Result<T> + Send + 'static,
) -> Result<(crate::sys::fs::Lock, PathBuf, T), Vec<Diagnostic>> {
    let target = root.dir.join("target");
    // The copy can make `target/` in the root, which is a write of the command.
    session.engine.wrote(&target)?;
    let dir = root.dir.clone();
    let store = store.to_path_buf();
    let copied = async {
        #[cfg(windows)]
        let lease = DraftSources::claim(
            runtime,
            target.join("candidates"),
            None,
            tokio::time::sleep(std::time::Duration::from_secs(30)),
        )
        .await?;
        runtime
            .blocking(0, move || {
                #[cfg(windows)]
                let _lease = lease;
                let candidates = target.join("candidates");
                std::fs::create_dir_all(&candidates)?;
                crate::sys::fs::tag(&target)?;
                let mut slot = 0u32;
                let lock = loop {
                    match crate::sys::fs::lock_file(&candidates.join(format!("{slot}.lock"))) {
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            slot = slot
                                .checked_add(1)
                                .ok_or_else(|| io::Error::other("candidate slots are exhausted"))?;
                        }
                        held => break held?,
                    }
                };
                let copy =
                    crate::sys::fs::copy_candidate(&dir, &candidates.join(slot.to_string()), &store, &mut sources)?;
                let real = crate::sys::fs::real(&copy)?;
                let result = write(&copy, &real, sources)?;
                Ok::<_, io::Error>((lock, copy, result))
            })
            .await
    }
    .await;
    copied.map_err(|error| {
        let message = format!("cannot copy the workspace for the candidate: {error}");
        vec![Diagnostic::error("SR5038", message)]
    })
}

/// Edits a private file without writing through a link to the saved workspace.
pub(super) fn write_copy(
    (copy, real): (&Path, &Path),
    saved: &Path,
    relative: &Path,
    bytes: Option<&[u8]>,
) -> io::Result<()> {
    let path = copy.join(crate::sys::fs::confined(copy, real, relative)?);
    if let Some(bytes) = bytes {
        path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
        return crate::sys::fs::write_private(&path, &saved.join(relative), bytes);
    }
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

type Times = Vec<(&'static str, Duration)>;

/// Writes the edits of `changes` into the workspace at `root` under the conditional acceptance of `session`,
/// then builds the request `plan` in `mode` there. A build that fails rolls the edits back. Gives
/// the time of each stage. SR5032 for an input that changed since the session read it, SR1027 for a write that fails,
/// SR5037 for a build that fails, and SR1028 for a rollback that a later edit stops.
async fn publish(
    runtime: &rt::Context,
    request: &Request<'_>,
    (session, root): (&mut Session, &Root),
    (plan, mode, store): (&crate::plan::Request, Mode, PathBuf),
    changes: Vec<(Edit, Option<Vec<u8>>)>,
) -> Result<Times, (Times, Vec<Diagnostic>)> {
    let mut times = Vec::new();
    let clock = Instant::now();
    let written = written(runtime, request, (&mut session.engine, root), changes, &[]).await;
    times.push(("accept", clock.elapsed()));
    let revision = match written {
        Ok(revision) => revision,
        Err(errors) => return Err((times, errors)),
    };
    let clock = Instant::now();
    // The edit changed inputs that the session read, so the build reads them again in a new revision.
    let built = match session.engine.published(runtime, revision.edits()).await {
        Ok(_) => {
            // Validation must use the same dependency resolution that the candidate tested.
            session.lend_resolves(true);
            let built = session
                .build(runtime, request, root, (plan, mode, store), (false, None, None))
                .await;
            session.resolved();
            built
        }
        Err(errors) => Err(errors),
    };
    times.push(("validate", clock.elapsed()));
    let causes: Vec<String> = match &built {
        Ok(build) if build.passed() => {
            return match revision.settle(runtime).await {
                Ok(()) => Ok(times),
                Err(error) => Err((times, vec![error])),
            };
        }
        Ok(build) => (build.stale.iter())
            .chain(build.outcome.as_ref().err().into_iter().flatten())
            .map(|error| format!("{}: {}", error.code, error.message))
            .chain((!build.report.failed.is_empty()).then(|| format!("{} had errors", build.report.failed.join(", "))))
            .collect(),
        Err(errors) => (errors.iter())
            .map(|error| format!("{}: {}", error.code, error.message))
            .collect(),
    };
    let clock = Instant::now();
    let rolled = revision.roll_back(runtime).await;
    times.push(("rollback", clock.elapsed()));
    let failed = (causes.into_iter()).fold(
        Diagnostic::error(
            "SR5037",
            "the edit set failed in the workspace, so subrosa rolled it back",
        ),
        Diagnostic::note,
    );
    let stopped = rolled.err().map(|stopped| kept(&root.dir, stopped));
    Err((times, [failed].into_iter().chain(stopped).collect()))
}

/// Writes `changes`, each edit with the bytes of its base, into the workspace at `root` under the conditional
/// acceptance of `engine`, and gives their revision. SR5032 for an input that changed since
/// the engine read it, and SR1027 for a write that fails: nothing is written then.
pub(in crate::ops) async fn written(
    runtime: &rt::Context,
    request: &Request<'_>,
    (engine, root): (&mut crate::engine::Engine, &Root),
    changes: Vec<(Edit, Option<Vec<u8>>)>,
    later: &Before,
) -> Result<Revision, Vec<Diagnostic>> {
    let state = query::state(runtime, request, &root.dir).await?;
    let held = match query::accept(runtime, engine, state.clone()).await? {
        Ok(held) => held,
        Err(query::Refused::Changed(path)) => return Err(vec![query::stale(&path, Some(&root.dir))]),
        Err(query::Refused::Locked(error)) => {
            let lock = state.unwrap_or_default().join(crate::sys::fs::WORKSPACE_LOCK);
            return Err(vec![unpublished(&lock, &error)]);
        }
    };
    let (edits, backs): (Vec<Edit>, Vec<Edit>) = (changes.into_iter())
        .map(|(edit, old)| {
            let back = edit.back(old);
            (edit, back)
        })
        .unzip();
    let (dir, later) = (root.dir.clone(), later.to_vec());
    let applied = runtime
        .blocking(0, move || {
            let _held = held;
            Revision::write(&edits, (backs, &later), (&dir, state), None)
        })
        .await;
    match applied {
        Ok(revision) => Ok(revision),
        Err((path, error)) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(vec![query::stale(&path, Some(&root.dir))])
        }
        Err((path, error)) => Err(vec![unpublished(&path, &error)]),
    }
}

/// SR1028: the workspace at `root` keeps an edit set, because the file `path` changed after subrosa wrote it, as
/// `error` says.
fn kept(root: &Path, (path, error): (PathBuf, io::Error)) -> Diagnostic {
    let file = path
        .strip_prefix(root)
        .map_or_else(|_| path.display().to_string(), slashed);
    let message = format!("the workspace keeps the edit set: `{file}` changed after subrosa wrote it");
    Diagnostic::error("SR1028", message)
        .note(error.to_string())
        .help("check the workspace, and edit it by hand")
}

/// SR1027: the workspace does not take the edit set, because `path` takes no write, for `error`.
fn unpublished(path: &Path, error: &io::Error) -> Diagnostic {
    Diagnostic::error(
        "SR1027",
        format!("cannot write the edit set: `{}`: {error}", path.display()),
    )
    .help("run the command again")
}

/// The most rounds of `sr fix`.
const ROUNDS: usize = 8;

/// What `sr fix` did: each round, and the diagnostics of the rounds.
#[derive(Debug, Default)]
pub struct Fixed {
    /// Each round, in order.
    pub rounds: Vec<Round>,
    /// SR1031 for each finding that no fix covers, and the errors of a round that the workspace does not keep.
    pub diagnostics: Vec<Diagnostic>,
}

/// One round of `sr fix`: one edit revision of each fix that the required check before it confirms.
#[derive(Debug)]
pub struct Round {
    /// Each edit: its path relative to the root with `/`, the SHA-256 of its base, and the SHA-256 of its new bytes, as
    /// in a candidate. `None` is a new file for a base and a deletion for new bytes.
    pub edits: Vec<(String, Option<Sha256>, Option<Sha256>)>,
    /// Each fix: the code of its finding or the name of its lint, its file relative to the root, and the change, such as
    /// `removed deps.spare`.
    pub fixes: Vec<(String, String, String)>,
    /// Whether the workspace keeps the round. A round that adds an error to the required check goes back.
    pub kept: bool,
}

/// What the required check gives `sr fix`, each finding with its package: the unused entries, the unused features of
/// private packages, the stale aliases of each allowance (SR4025), the suggestions of rustc that each compile confirms,
/// SR1031 for each other suggestion, and each other error as text, for the check after a round. `stale` is the first
/// SR5032 of a context, which confirms no fix.
#[derive(Default)]
struct Required {
    packages: Vec<String>,
    unused: Vec<(String, crate::evidence::unused::Unused)>,
    allowances: Vec<(String, Vec<String>)>,
    features: Vec<(String, String)>,
    suggested: Vec<Suggested>,
    skipped: Vec<Diagnostic>,
    errors: Vec<String>,
    /// Each error of rustc, with its file.
    causes: Vec<String>,
    stale: Option<Diagnostic>,
}

/// A machine-applicable suggestion of a warning of rustc. `base` is the digest of the bytes that each compile of
/// `file` read, `code` is the name of its lint, and `change` holds its place and message.
struct Suggested {
    file: String,
    base: B3,
    edits: Vec<format::rustc::Edit>,
    code: String,
    change: String,
}

/// The edits of the fixes of one required check, each with the bytes of its base, each fix, and SR1031 for each finding
/// that no edit can fix.
#[derive(Default)]
struct Planned {
    changes: Vec<(Edit, Option<Vec<u8>>)>,
    fixes: Vec<(String, String, String)>,
    skipped: Vec<Diagnostic>,
}

/// `sr fix` over the policy contexts of `contexts`, in rounds: the required check of `sr check --all-contexts`, then
/// each fix that it confirms as one edit revision, then the required check again. An unused entry (SR4017) goes, or
/// moves to `[test-deps]`, as its fix plan says. A private feature that no required context enables (SR4019) gets a
/// policy context. A round whose check has a new error goes back with SR5040, with each lock that its
/// check wrote. The rounds stop at a check with no fix, at a repeated edit state, and after eight rounds. An SR5032 of
/// a check stops them, because that check confirms no fix, and its round goes back. A write fails with SR5032 or
/// SR1027, and SR1028 names a file that keeps a round that goes back.
pub async fn fix(
    runtime: &rt::Context,
    request: &Request<'_>,
    contexts: &mut query::Contexts,
    wanted: &crate::plan::Request,
    baseline: bool,
) -> Fixed {
    let mut fixed = Fixed::default();
    let mut checked = required(runtime, request, contexts).await;
    if let Some(stale) = checked.stale.take() {
        fixed.diagnostics.push(stale);
        return fixed;
    }
    // The findings that no fix covers in the last plan, which the state after the rounds holds.
    let (mut states, mut skipped) = (Vec::new(), Vec::new());
    for round in 1..=ROUNDS {
        let (session, root) = contexts.parts();
        let root = (**root).clone();
        let planned = match fixes(runtime, session, &root, &checked, baseline).await {
            Ok(planned) => planned,
            Err(errors) => {
                fixed.diagnostics.extend(errors);
                break;
            }
        };
        skipped = planned.skipped;
        // The new bytes of each file name the state of the round.
        let state: Vec<(PathBuf, Option<B3>)> = (planned.changes.iter())
            .map(|(edit, _)| (edit.path.clone(), edit.bytes.as_deref().map(B3::of)))
            .collect();
        if planned.changes.is_empty() || states.contains(&state) {
            break;
        }
        states.push(state);
        let edits = (planned.changes.iter())
            .map(|(edit, old)| {
                let path = edit.path.strip_prefix(&root.dir).unwrap_or(&edit.path);
                let digest = edit.bytes.as_deref().map(Sha256::of);
                (slashed(path), old.as_deref().map(Sha256::of), digest)
            })
            .collect();
        let locks = match locks(runtime, session, &root).await {
            Ok(locks) => locks,
            Err(errors) => {
                fixed.diagnostics.extend(errors);
                break;
            }
        };
        let moves = lent(&mut session.engine, None);
        // The journal holds each lock with its bytes before the round, so a recovery takes back the lock that the check
        // writes too.
        let revision = match written(runtime, request, (&mut session.engine, &root), planned.changes, &locks).await {
            Ok(revision) => revision,
            Err(errors) => {
                // The next check reads each file that another writer changed.
                drop(session.engine.drifted(runtime).await);
                fixed.diagnostics.extend(errors);
                break;
            }
        };
        session.engine.lend(FixLocks {
            journal: revision
                .journal
                .as_ref()
                .map(|(path, lease, _)| (path.clone(), lease.clone())),
            files: locks
                .iter()
                .map(|(path, old)| (path.clone(), old.as_deref().map(B3::of)))
                .collect(),
        });
        // The fixes changed inputs that the session read, so the check reads them again in a new revision.
        let policy_changed = planned.fixes.iter().any(|(code, ..)| code == "SR4019");
        let updated = match session.engine.published(runtime, revision.edits()).await {
            Ok(_) if policy_changed => contexts.refresh(runtime, wanted).await,
            result => result.map(|_| ()),
        };
        let next = match updated {
            Ok(()) => required(runtime, request, contexts).await,
            Err(errors) => Required {
                errors: errors
                    .iter()
                    .map(|error| format!("{}: {}", error.code, error.message))
                    .collect(),
                ..Required::default()
            },
        };
        let (session, _) = contexts.parts();
        let written = session
            .engine
            .reclaim::<FixLocks>()
            .expect("a fix round owns its lockfile writes");
        let mut seen = crate::model::hash::FastSet::default();
        let added: Vec<String> = (next.errors.iter())
            .filter(|error| !checked.errors.contains(error) && seen.insert(error.as_str()))
            .cloned()
            .collect();
        let keeps = added.is_empty() && next.stale.is_none();
        fixed.rounds.push(Round {
            edits,
            fixes: planned.fixes,
            kept: keeps,
        });
        if keeps {
            if let Err(error) = revision.settle(runtime).await {
                fixed.diagnostics.push(error);
                break;
            }
            checked = next;
            continue;
        }
        // The lock of each domain that the check wrote goes back with the round.
        let mut revision = revision;
        for ((path, old), (_, new)) in locks.into_iter().zip(written.files) {
            if new != old.as_deref().map(B3::of) {
                revision.backs.push(Edit {
                    path,
                    base: new,
                    bytes: old,
                });
            }
        }
        let undone: Vec<(PathBuf, Option<B3>)> = (revision.backs.iter())
            .map(|back| (back.path.clone(), back.bytes.as_deref().map(B3::of)))
            .collect();
        let stopped = revision
            .roll_back(runtime)
            .await
            .err()
            .map(|stopped| kept(&root.dir, stopped));
        lent(&mut session.engine, Some(moves));
        // The next check reads the files of the round again.
        if let Err(errors) = session.engine.published(runtime, undone).await {
            fixed.diagnostics.extend(errors);
        } else if policy_changed && let Err(errors) = contexts.refresh(runtime, wanted).await {
            fixed.diagnostics.extend(errors);
        }
        let failed = next.stale.unwrap_or_else(|| {
            let message =
                format!("the fixes of round {round} add errors to the required check, so subrosa rolled them back");
            let cause = (next.causes.into_iter()).find(|cause| !checked.causes.contains(cause));
            (added.into_iter().chain(cause)).fold(Diagnostic::error("SR5040", message), Diagnostic::note)
        });
        fixed.diagnostics.extend([failed].into_iter().chain(stopped));
        break;
    }
    // A failure holds for its revision, and only the check that ran the action reports its errors. So the check that
    // the command reports runs in the next one.
    if !checked.errors.is_empty() {
        contexts.parts().0.engine.next_revision();
    }
    skipped.dedup();
    fixed.diagnostics.splice(0..0, skipped);
    fixed
}

/// The number of lock moves that the resolves of `engine` report, after it keeps only the first `keep` of them.
fn lent(engine: &mut crate::engine::Engine, keep: Option<usize>) -> usize {
    let Some(mut report) = engine.reclaim::<crate::resolve::Report>() else {
        return 0;
    };
    if let Some(keep) = keep {
        report.resolved.truncate(keep);
    }
    let count = report.resolved.len();
    engine.lend(report);
    count
}

/// The lock file of each domain of the project at `root`, with the bytes that `session` reads in it now.
async fn locks(
    runtime: &rt::Context,
    session: &mut Session,
    root: &Root,
) -> Result<Vec<(PathBuf, Option<Vec<u8>>)>, Vec<Diagnostic>> {
    let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
    let mut locks = Vec::with_capacity(project.domains.len());
    for (index, domain) in project.domains.iter().enumerate() {
        let path = root.native().join(crate::resolve::file(index, &domain.name));
        let bytes = session.engine.read(runtime, &path).await?;
        locks.push((path, bytes.map(|bytes| bytes.to_vec())));
    }
    Ok(locks)
}

/// The required check of `contexts` (`sr check --all-contexts`): each context, then the unused-dependency invariant
/// and the unused features. Each error names its context or its package. A finding that a fix covers is no error here.
async fn required(runtime: &rt::Context, request: &Request<'_>, contexts: &mut query::Contexts) -> Required {
    let text = |at: &str, error: &Diagnostic| format!("{at}: {}: {}", error.code, error.message);
    let mut packages: Vec<String> = (contexts.contexts.iter())
        .map(|context| context.request.packages[0].clone())
        .collect();
    packages.dedup();
    let mut required = Required {
        packages,
        ..Required::default()
    };
    // The outcome of each context, `None` for a check with none, and whether a warning of rustc suggests a fix.
    let (mut outcomes, mut suggests) = (Vec::new(), false);
    let mut reviews = std::collections::BTreeSet::new();
    let mut warnings = Refusals::default();
    for at in 0..contexts.contexts.len() {
        let label = contexts.contexts[at].label();
        match contexts.check(runtime, request, (at, None), (false, None)).await {
            Ok(build) => {
                let crates = build
                    .report
                    .failed
                    .iter()
                    .map(|krate| format!("{label}: `{krate}` has errors"));
                required.errors.extend(crates);
                for given in &build.report.rendered {
                    let report = &given.reported;
                    if report.is_error() || given.denied {
                        let file = report
                            .primary()
                            .map(|span| format!("`{}`: ", slashed(Path::new(&span.file))));
                        let cause = format!("{}{}", file.unwrap_or_default(), report.message());
                        required.causes.push(cause);
                    }
                    if !report.is_warning() || given.repeat {
                        continue;
                    }
                    if let Some((span, reason)) = report.review() {
                        let code = report.code().unwrap_or_default();
                        let file = slashed(Path::new(&span.file));
                        let message = format!("review `{code}` at `{file}:{}:{}`", span.line, span.column);
                        // One compile can require review while another proposes an edit at the same call.
                        #[cfg(feature = "toolchain")]
                        if project::lint::edits::risk(code).is_some() {
                            warnings.method(&span, code, || Diagnostic::warning("SR1031", message).note(reason));
                            continue;
                        }
                        reviews.insert((message, reason));
                    } else if !suggests {
                        suggests = !report.suggestions().is_empty();
                    }
                }
                let outcome = match build.outcome {
                    Ok(outcome) => Some(outcome),
                    Err(errors) => {
                        required.errors.extend(errors.iter().map(|error| text(&label, error)));
                        None
                    }
                };
                if let Some(error) = build.stale {
                    required.errors.push(text(&label, &error));
                    required.stale.get_or_insert(error);
                }
                outcomes.push(CheckedContext {
                    label,
                    outcome,
                    severity: build.report.severity,
                    #[cfg(feature = "toolchain")]
                    edits: build.report.checked_edits,
                });
            }
            Err(errors) => {
                required.errors.extend(errors.iter().map(|error| text(&label, error)));
                outcomes.push(CheckedContext {
                    label,
                    outcome: None,
                    severity: Vec::new(),
                    #[cfg(feature = "toolchain")]
                    edits: Default::default(),
                });
            }
        }
    }
    let (session, root) = contexts.parts();
    if suggests && let Ok(store) = session.store("read the suggestions of rustc") {
        let dir = root.dir.clone();
        let read = runtime
            .blocking(0, move || suggestions(&store, &dir, &outcomes, warnings))
            .await;
        (required.suggested, warnings) = read;
    }
    required.skipped = warnings.other;
    #[cfg(feature = "toolchain")]
    required.skipped.extend(warnings.methods.into_values());
    for (message, cause) in reviews {
        required
            .skipped
            .push(Diagnostic::warning("SR1031", message).note(cause));
    }
    match contexts.invariants(runtime).await {
        Ok(answers) => {
            for (checked, rows) in answers {
                let rows = rows.iter().flat_map(crate::evidence::rows::Row::diagnostics);
                // A fix covers each unused entry and each stale alias of an allowance.
                let errors =
                    checked.diagnostics(false).into_iter().chain(rows).filter(|found| {
                        found.severity == Severity::Error && !matches!(found.code, "SR4017" | "SR4025")
                    });
                required
                    .errors
                    .extend(errors.map(|error| text(&checked.package, &error)));
                let stale: Vec<String> = checked.answer.stale.into_iter().map(|stale| stale.alias).collect();
                if !stale.is_empty() {
                    required.allowances.push((checked.package.clone(), stale));
                }
                let unused = checked.answer.unused.into_iter();
                required
                    .unused
                    .extend(unused.map(|unused| (checked.package.clone(), unused)));
            }
        }
        Err(errors) => required
            .errors
            .extend(errors.iter().map(|error| text("invariants", error))),
    }
    match contexts.features(runtime).await {
        Ok(features) => required.features = features.unused,
        Err(errors) => required
            .errors
            .extend(errors.iter().map(|error| text("features", error))),
    }
    required
}

struct CheckedContext {
    label: String,
    outcome: Option<Shared<crate::exec::Outcome>>,
    /// The lint levels of its compiles, by action.
    severity: Vec<(u32, Lints)>,
    #[cfg(feature = "toolchain")]
    edits: project::lint::edits::Checked,
}

/// Keep rejected method calls distinct by file, byte range and rule across all contexts.
#[derive(Default)]
struct Refusals {
    other: Vec<Diagnostic>,
    #[cfg(feature = "toolchain")]
    methods: std::collections::BTreeMap<(String, u64, u64, String), Diagnostic>,
}

#[cfg(feature = "toolchain")]
impl Refusals {
    fn method(&mut self, span: &format::rustc::Span, code: &str, make: impl FnOnce() -> Diagnostic) -> &mut Diagnostic {
        let key = (span.file.clone(), span.start, span.end, code.to_owned());
        self.methods.entry(key).or_insert_with(make)
    }
}

/// Each machine-applicable suggestion of a warning of rustc in the checks `outcomes` that each compile confirms, from
/// the records of `store`: each compile that reads its file gives the same suggestion on the same bytes. Its one file
/// is below `root`, and no edit is in the code that a macro expands (`format::rustc`). A context with no outcome, or a
/// compile with no record, can read each file, so it confirms no suggestion. A blocked method call can have
/// different replacements across contexts. Give one SR1031 for the call and keep each distinct cause.
fn suggestions(
    store: &Path,
    root: &Path,
    outcomes: &[CheckedContext],
    mut warnings: Refusals,
) -> (Vec<Suggested>, Refusals) {
    let (held, workspace) = (
        crate::store::Store::new(store.to_path_buf()),
        crate::store::workspace(root),
    );
    let mut compiles = Vec::new();
    let mut unknown = None;
    for checked in outcomes {
        let (label, outcome) = (&checked.label, &checked.outcome);
        let Some(outcome) = outcome else {
            unknown.get_or_insert((label, "has no result of its check"));
            continue;
        };
        // Clippy gives each fix of a crate that it checks in another action, so the compile by rustc confirms none.
        let elsewhere = |i| (checked.severity.iter()).any(|(at, lints)| lints.elsewhere && *at as usize == i);
        for (_action, done) in (outcome.actions.iter().enumerate())
            .filter(|(i, _)| !elsewhere(*i))
            .filter_map(|(i, d)| Some((i, d.as_ref().filter(|d| !d.run)?)))
        {
            let recorded = (done.impure.is_none())
                .then(|| crate::exec::recorded(&held, (done.invocation, done.observed), &workspace))
                .flatten();
            let Some(recorded) = recorded else {
                unknown.get_or_insert((label, "has a compile with no record"));
                continue;
            };
            // A suggestion of rustc names a file as text, so a name that is not UTF-8 is no file of one.
            let files: Vec<(String, B3)> = (recorded.observed.paths.into_iter())
                .filter(|(name, look, _)| *look == crate::store::Look::Content && !Path::new(name).is_absolute())
                .filter_map(|(name, _, digest)| Some((name.into_string().ok()?, digest?)))
                .filter(|(name, _)| !name.starts_with("target/"))
                .collect();
            let diagnostics = recorded.diagnostics;
            #[cfg(feature = "toolchain")]
            let diagnostics = {
                let mut diagnostics = diagnostics;
                if let Some(Some(edits)) = checked.edits.get(&_action)
                    && edits.matches(done.unit, done.invocation, &files)
                {
                    for report in &mut diagnostics {
                        report.qualify(edits);
                    }
                }
                diagnostics
            };
            let given: Vec<(Vec<format::rustc::Edit>, String, String)> = (diagnostics.iter())
                .filter(|reported| reported.is_warning())
                .flat_map(|reported| {
                    let code = reported.code().unwrap_or_default().to_owned();
                    let message = reported.message();
                    (reported.suggestions().into_iter()).map(move |edits| (edits, code.clone(), message.clone()))
                })
                .collect();
            compiles.push((label, files, given));
        }
    }
    // Whether the relative name `file` stays below the root when each `..` takes the name before it.
    let below = |file: &str| {
        let normal = crate::sys::fs::normal(Path::new(file));
        matches!(normal.components().next(), Some(std::path::Component::Normal(_)))
    };
    let (mut confirmed, mut skipped) = (Vec::new(), Vec::new());
    for (_, files, given) in &compiles {
        for (edits, code, message) in given {
            let file = slashed(Path::new(&edits[0].span.file));
            let one = (edits.iter()).all(|edit| slashed(Path::new(&edit.span.file)) == file);
            let known = confirmed.iter().any(|known: &Suggested| known.edits == *edits) || skipped.contains(&edits);
            let read = files.iter().find(|(name, _)| *name == file);
            let Some(&(_, base)) = read.filter(|_| one && !known && below(&file)) else {
                continue;
            };
            let refused = unknown.or_else(|| {
                (compiles.iter()).find_map(|(label, files, given)| {
                    let read = files.iter().find(|(name, _)| *name == file)?.1;
                    let gives = given.iter().any(|(other, ..)| other == edits);
                    (read != base || !gives).then_some((*label, "compiles the file and gives no such fix"))
                })
            });
            let span = &edits[0].span;
            let change = format!("{}:{}: {message}", span.line, span.column);
            match refused {
                None => confirmed.push(Suggested {
                    file,
                    base,
                    edits: edits.clone(),
                    code: code.clone(),
                    change,
                }),
                Some((label, cause)) => {
                    skipped.push(edits);
                    let note = format!("context `{label}` {cause}");
                    #[cfg(feature = "toolchain")]
                    if project::lint::edits::risk(code).is_some() {
                        let warning = warnings.method(span, code, || {
                            let message =
                                format!("subrosa fixes no `{code}` at `{file}:{}:{}`", span.line, span.column);
                            Diagnostic::warning("SR1031", message).help("make the change by hand")
                        });
                        if !warning.notes.contains(&note) {
                            warning.notes.push(note);
                        }
                        continue;
                    }
                    let message = format!("subrosa fixes no `{code}` at `{file}:{}`", span.line);
                    let warning = Diagnostic::warning("SR1031", message).note(note);
                    warnings.other.push(warning.help("make the change by hand"));
                }
            }
        }
    }
    (confirmed, warnings)
}

/// The fixes of `required` in the project at `root`: one edit of each manifest that a fix changes, and of each file
/// that a suggestion of rustc edits. A suggestion whose edits meet those of an earlier one waits for the next round.
async fn fixes(
    runtime: &rt::Context,
    session: &mut Session,
    root: &Root,
    required: &Required,
    baseline: bool,
) -> Result<Planned, Vec<Diagnostic>> {
    let mut dirs = Vec::new();
    if !baseline {
        let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
        // Native discovery finds `tests/main.rs` named for the package, so it is no crate of the test layout of Cargo.
        dirs.reserve(project.packages.len());
        for package in &project.packages {
            let package = package.decode()?;
            let names = project.names.read();
            let name = names.text(package.name).to_owned();
            let tests: Vec<Test> = (package.crates.iter())
                .filter(|krate| krate.kind == project::CrateKind::Test && krate.discovered)
                .map(|krate| {
                    let [name, path] = [krate.name, krate.path].map(|text| names.text(text).to_owned());
                    (name, path, krate.edition)
                })
                .filter(|(krate, path, _)| (krate, path.as_str()) != (&name, "tests/main.rs"))
                .collect();
            dirs.push((name, package.dir.clone(), tests));
        }
    }
    // `--baseline` writes the allowances of the root manifest alone.
    let (unused, features) = match baseline {
        true => (&[][..], &[][..]),
        false => (&required.unused[..], &required.features[..]),
    };
    let layouts: Vec<_> = (dirs.iter())
        .filter(|(name, _, tests)| !tests.is_empty() && required.packages.contains(name))
        .collect();
    // Each manifest that a fix changes, with the code of the finding of each key that it changes.
    let mut documents: Vec<(&str, Document, Vec<&'static str>)> = Vec::new();
    let named = (unused.iter().map(|(package, _)| package))
        .chain(features.iter().map(|(package, _)| package))
        .chain(layouts.iter().map(|(package, ..)| package));
    for package in named {
        if documents.iter().any(|(known, ..)| known == package) {
            continue;
        }
        if let Some((_, dir, _)) = dirs.iter().find(|(name, ..)| name == package) {
            documents.push((
                package,
                Document::read(runtime, session, (root, dir)).await?,
                Vec::new(),
            ));
        }
    }
    let mut planned = Planned::default();
    for (package, document, codes) in &mut documents {
        for (_, entry) in unused.iter().filter(|(name, _)| name == *package) {
            planned.skipped.extend(document.unused(entry)?);
        }
        codes.resize(document.keys.len(), "SR4017");
        let mut missing = features
            .iter()
            .filter(|(name, _)| name == *package)
            .map(|(_, feature)| feature)
            .peekable();
        if missing.peek().is_some() {
            let doc = document.parsed()?;
            let policy = doc.table(doc.root(), "policy").ok().flatten();
            let array = policy.and_then(|table| doc.array(table, "features").ok().flatten());
            let mut entries = match array {
                Some(_) => strings(&doc, array),
                None => {
                    let mode = policy
                        .and_then(|table| doc.string(table, "features").ok().flatten())
                        .unwrap_or("default");
                    vec![format!("mode:{mode}")]
                }
            };
            entries.extend(missing.cloned());
            document.set(&["policy"], "features", &toml::string_array(&entries))?;
            codes.resize(document.keys.len(), "SR4019");
        }
    }
    for (package, dir, tests) in layouts {
        let Some((_, document, codes)) = documents.iter_mut().find(|(known, ..)| known == package) else {
            continue;
        };
        match layout(runtime, session, (root, dir, package), tests, document).await? {
            Ok(Some((path, main, modules))) => {
                let file = slashed(path.strip_prefix(&root.dir).unwrap_or(&path));
                let modules: Vec<String> = modules.iter().map(|module| format!("`{module}`")).collect();
                let change = format!("made it with the modules {}", modules.join(", "));
                planned.fixes.push(("SR1018".to_owned(), file, change));
                let edit = Edit {
                    path,
                    base: None,
                    bytes: Some(main.into_bytes()),
                };
                planned.changes.push((edit, None));
            }
            Ok(None) => {}
            Err(skipped) => planned.skipped.push(skipped),
        }
        codes.resize(document.keys.len(), "SR1018");
    }
    // The allowance of each package in the root manifest: without each stale alias, and with the alias of each unused
    // entry under `--baseline`.
    let mut allowed: Vec<_> = required
        .allowances
        .iter()
        .map(|(package, stale)| (package.as_str(), stale.as_slice(), Vec::new()))
        .collect();
    for (package, unused) in required.unused.iter().filter(|_| baseline) {
        let alias = unused.entry.alias.as_str();
        match allowed.iter_mut().find(|(known, ..)| *known == package) {
            Some((_, _, new)) if new.contains(&alias) => {}
            Some((_, _, new)) => new.push(alias),
            None => allowed.push((package, &[], vec![alias])),
        }
    }
    let manifest = root.dir.join(crate::MANIFEST);
    if !allowed.is_empty() && !documents.iter().any(|(_, document, _)| document.path == manifest) {
        let document = Document::read(runtime, session, (root, Path::new(""))).await?;
        documents.push(("", document, Vec::new()));
    }
    if let Some((_, document, codes)) = documents.iter_mut().find(|(_, document, _)| document.path == manifest) {
        for (package, stale, new) in allowed {
            planned.skipped.extend(document.allowance(package, (stale, &new))?);
            let code = if new.is_empty() { "SR4025" } else { "SR4017" };
            codes.resize(document.keys.len(), code);
        }
    }
    planned.skipped.extend(required.skipped.iter().cloned());
    let suggested = required.suggested.iter().filter(|_| !baseline);
    let mut files: Vec<&str> = suggested.clone().map(|suggested| suggested.file.as_str()).collect();
    files.sort_unstable();
    files.dedup();
    for file in files {
        let path = root.dir.join(file);
        let Some(old) = session.engine.read(runtime, &path).await? else {
            continue;
        };
        // The bytes of an edit, where the file holds them.
        let range = |edit: &format::rustc::Edit| {
            let range = usize::try_from(edit.span.start).ok()?..usize::try_from(edit.span.end).ok()?;
            (range.end <= old.len()).then_some(range)
        };
        let base = B3::of(&old);
        let mut chosen: Vec<&Suggested> = Vec::new();
        for suggested in suggested.clone().filter(|suggested| suggested.file == file) {
            let fits = suggested.edits.iter().all(|edit| range(edit).is_some());
            let free = !(chosen.iter().flat_map(|known| &known.edits))
                .any(|known| suggested.edits.iter().any(|edit| known.span.overlaps(&edit.span)));
            if suggested.base == base && fits && free {
                chosen.push(suggested);
            }
        }
        if chosen.is_empty() {
            continue;
        }
        let mut edits: Vec<&format::rustc::Edit> = chosen.iter().flat_map(|suggested| &suggested.edits).collect();
        edits.sort_unstable_by_key(|edit| std::cmp::Reverse(edit.span.start));
        let mut bytes = old.to_vec();
        for (edit, range) in edits.into_iter().filter_map(|edit| Some((edit, range(edit)?))) {
            bytes.splice(range, edit.replacement.bytes());
        }
        let fixes = chosen
            .iter()
            .map(|suggested| (suggested.code.clone(), file.to_owned(), suggested.change.clone()));
        planned.fixes.extend(fixes);
        let edit = Edit {
            path,
            base: Some(base),
            bytes: Some(bytes),
        };
        planned.changes.push((edit, Some(old.to_vec())));
    }
    for (_, document, codes) in documents {
        let plan = document.plan();
        planned
            .fixes
            .extend((plan.keys.into_iter().zip(codes)).map(|((file, key, value), code)| {
                let change = match value {
                    Some(value) => format!("set {key} = {value}"),
                    None => format!("removed {key}"),
                };
                (code.to_owned(), file, change)
            }));
        planned
            .changes
            .extend(plan.edits.into_iter().map(|(edit, old)| (edit, Some(old))));
    }
    Ok(planned)
}

/// The words that no module takes as its name (the Rust reference, Keywords).
const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn",
    "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self",
    "Self", "static", "struct", "super", "trait", "true", "try", "type", "unsafe", "use", "where", "while", "abstract",
    "become", "box", "do", "final", "macro", "override", "priv", "typeof", "unsized", "virtual", "yield",
];

/// The name, the path and the edition of a test crate.
type Test = (String, String, project::Edition);

/// Combine compatible test crates in `tests/main.rs`. A `#[path]` module keeps the file's own module lookup.
/// Keep a crate separate if its groups change, the manifest names it, or its name cannot name a module.
/// A crate that needs its own program also stays separate ([`project::mergeable`]).
/// Remove `test-layout`. Return the new file and modules, or `None` when no module moved.
/// Report SR1031 if `tests/main.rs` already has its own crate, or if it would hide the saved seeds of a test.
async fn layout(
    runtime: &rt::Context,
    session: &mut Session,
    (root, dir, package): (&Root, &Path, &str),
    tests: &[Test],
    document: &mut Document,
) -> Result<Result<Option<(PathBuf, String, Vec<String>)>, Diagnostic>, Vec<Diagnostic>> {
    let at = root.dir.join(dir);
    let message = format!("subrosa fixes no test layout of Cargo in `{}`", document.file);
    let skipped = Diagnostic::warning("SR1031", message);
    for (_, path, _) in tests {
        if path == "tests/main.rs" {
            let skipped = skipped.note("`tests/main.rs` is a test crate of its own");
            return Ok(Err(
                skipped.help("move `tests/main.rs` into a module of the test crate by hand")
            ));
        }
        // `proptest` saves its seeds beside a test only while no `main.rs` or `lib.rs` stands above the test.
        let name = (path.strip_prefix("tests/")).and_then(|path| path.strip_suffix(".rs"));
        let name = name.unwrap_or(path);
        let seeds = format!("tests/{name}.proptest-regressions");
        if session.engine.read(runtime, &at.join(&seeds)).await?.is_some() {
            let [seeds, moved] =
                [seeds, format!("proptest-regressions/{name}.txt")].map(|path| slashed(&dir.join(path)));
            let skipped = skipped.note(format!("`proptest` does not read `{seeds}` if `tests/main.rs` exists"));
            return Ok(Err(
                skipped.help(format!("move it to `{moved}`, and run `sr fix` again"))
            ));
        }
    }
    let settings = session.engine.get::<project::TestTable>(runtime, root).await?;
    let groups = |krate: &str| settings.candidates(&[((package, krate, "test"), None)]);
    let merged = groups(package);
    let (mut main, mut modules) = (String::new(), Vec::new());
    // The sources of the modules, and whether two modules hold one of them, which `clippy::duplicate_mod` reports.
    let (mut held, mut twice) = (std::collections::BTreeSet::new(), false);
    for (name, path, edition) in tests {
        let module = name.replace('-', "_");
        let parsed = document.parsed()?;
        let key = Document::crate_key(&parsed, name, project::CrateKind::Test);
        let declared = entry_at(&parsed, &["crates"], &key).is_some();
        drop(parsed);
        let named = module.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
            && module
                .chars()
                .all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
            && !KEYWORDS.contains(&module.as_str());
        let mut reads = At {
            runtime,
            engine: &mut session.engine,
        };
        if named
            && !declared
            && groups(name) == merged
            && let Some(sources) = project::mergeable(&mut reads, (&at, Path::new(path)), *edition).await?
        {
            twice |= !held.is_disjoint(&sources);
            held.extend(sources);
            let file = path.strip_prefix("tests/").unwrap_or(path);
            writeln!(main, "#[path = {file:?}]\nmod {module};").unwrap_or_default();
            modules.push(module);
            continue;
        }
        for (field, value) in [("kind", "test"), ("path", path.as_str())] {
            let parsed = document.parsed()?;
            let set = entry_at(&parsed, &["crates", &key], field).is_some();
            drop(parsed);
            if !set {
                document.set(&["crates", &key], field, &toml::quote(value))?;
            }
        }
    }
    document.unset(&["package"], "test-layout")?;
    let shared = match twice {
        true => "\n// Each test file keeps its own copy of a shared module.\n#![allow(clippy::duplicate_mod)]\n",
        false => "",
    };
    let main = format!("//! The tests of `{package}`.\n{shared}\n{main}");
    Ok(Ok(
        (!modules.is_empty()).then(|| (at.join("tests/main.rs"), main, modules))
    ))
}

/// The package of a command in the project at `root`, and its manifest: the package `named` (`-p`), else the member of
/// the directory `start`, else the root package. SR4003 for a name of no package, and for a root with no package.
async fn package(
    runtime: &rt::Context,
    session: &mut Session,
    (root, start): (&Root, &Path),
    named: Option<&str>,
) -> Result<(Package, Document), Vec<Diagnostic>> {
    let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
    let mut packages = Vec::with_capacity(project.packages.len());
    for package in &project.packages {
        let package = package.decode()?;
        packages.push((package.dir.clone(), project.names.read().text(package.name).to_owned()));
    }
    let found = match named {
        Some(name) => packages.iter().position(|(_, known)| known == name),
        None => project.member_of(start.strip_prefix(&root.dir).unwrap_or_else(|_| Path::new("")))?,
    };
    let Some(index) = found else {
        let message = match named {
            Some(name) => format!("no package of the project is named `{name}`"),
            None => "the root holds no package".to_owned(),
        };
        return Err(vec![
            Diagnostic::error("SR4003", message).help("name a member with `-p`"),
        ]);
    };
    let domain = project.package_domains[index];
    let mut workspace: Vec<String> = {
        let names = project.names.read();
        (project.domains[domain].requirements.iter())
            .map(|requirement| names.text(requirement.name).to_owned())
            .collect()
    };
    workspace.extend(
        (packages.iter().enumerate())
            .filter(|&(other, _)| other != index)
            .map(|(_, (_, name))| name.clone()),
    );
    let package = Package {
        dir: packages[index].0.clone(),
        domain,
        workspace,
    };
    let document = Document::read(runtime, session, (root, &package.dir)).await?;
    Ok((package, document))
}

/// The version that [`Added`] gives for each new entry of `add` in the manifest `document` of `package`, from one draft
/// of all of them. A new entry names a registry, has no requirement, names no package of the workspace, and has a
/// condition that no entry of its dependency has. A name that the command repeats drafts once, at its first entry.
async fn drafted(
    runtime: &rt::Context,
    session: &mut Session,
    (root, package): (&Root, &Package),
    add: &Add,
    document: &Document,
) -> Result<Vec<(String, Option<Version>)>, Vec<Diagnostic>> {
    let Source::Registry(registry) = &add.source else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    {
        let parsed = document.parsed()?;
        for (index, (name, requirement)) in add.deps.iter().enumerate() {
            let first = !add.deps[..index].iter().any(|(earlier, _)| earlier == name);
            let workspace = &**registry == CRATES_IO && package.workspace.contains(name);
            let found = entry_at(&parsed, &[add.table], name);
            let held = matches!(
                located(&parsed, found, add.when.as_ref()),
                Located::Whole | Located::Element(..)
            );
            if first && requirement.is_none() && !workspace && !held {
                names.push(name.clone());
            }
        }
    }
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let addition = Addition {
        member: package.dir.clone(),
        table: add.table.to_owned(),
        names,
        registry: registry.to_string(),
        features: add.features.clone(),
        default_features: add.default_features,
    };
    let key = (root.clone(), package.domain, addition);
    session.lend_resolves(false);
    let versions = session.engine.get::<Added>(runtime, &key).await;
    session.resolved();
    Ok(key.2.names.into_iter().zip(versions?.iter().cloned()).collect())
}

/// Adds the dependency `name` of `add` to the manifest `document`, with `requirement`. Else a new entry takes the
/// version of its draft `drafted` (SR6010 for a draft with no version), and a name of the workspace takes none. The
/// entry of the condition of `add` takes the requirement, and each new feature. A new condition of a dependency with an
/// entry adds an element to its platform array, or makes one of the two entries.
fn entry(
    add: &Add,
    (name, requirement, drafted): (&str, Option<&str>, Option<Option<&Version>>),
    document: &mut Document,
) -> Result<(), Vec<Diagnostic>> {
    let parsed = document.parsed()?;
    let found = entry_at(&parsed, &[add.table], name);
    let located = located(&parsed, found, add.when.as_ref());
    let index = match &located {
        Located::Element(at, _) => Some(at.to_string()),
        _ => None,
    };
    let path: Vec<&str> = [add.table, name].into_iter().chain(index.as_deref()).collect();
    let held = entry_of(&parsed, found, &located);
    // A table entry takes each key of the addition in place.
    if let Some(Value::Table(table)) = held.map(|node| &node.value) {
        let features = merged(
            strings(&parsed, parsed.array(table, "features").ok().flatten()),
            &add.features,
        );
        let mut keys: Vec<(&str, String)> = requirement
            .map(|text| ("version", toml::quote(text)))
            .into_iter()
            .collect();
        keys.extend(keys_of(&add.source));
        if let Some(bin) = &add.bin {
            keys.push(("bin", toml::quote(bin)));
        }
        if features.0 {
            keys.push(("features", toml::string_array(&features.1)));
        }
        if !add.default_features {
            keys.push(("default-features", "false".to_owned()));
        }
        if add.optional {
            keys.push(("optional", "true".to_owned()));
        }
        drop(parsed);
        for (key, value) in keys {
            document.set(&path, key, &value)?;
        }
        return Ok(());
    }
    let (version, features) = match held.map(|node| &node.value) {
        None | Some(Value::Boolean(true)) => (requirement.map(str::to_owned), add.features.clone()),
        Some(Value::String(old)) => (Some(requirement.unwrap_or(old).to_owned()), add.features.clone()),
        Some(Value::Array(array)) if array.kind == ArrayKind::Inline => {
            let old = strings(&parsed, Some(array));
            (requirement.map(str::to_owned), merged(old, &add.features).1)
        }
        Some(_) => return Err(vec![document.shape(&format!("{}.{name}", add.table))]),
    };
    drop(parsed);
    let version = match (version, drafted) {
        (None, None) if add.table == "tools" && matches!(add.source, Source::Registry(_)) => Some("*".to_owned()),
        (None, Some(drafted)) => {
            let Some(version) = drafted else {
                let message = format!("the requirements of the project take no version of `{name}`");
                return Err(vec![Diagnostic::error("SR6010", message)]);
            };
            Some(format!("{}.{}.{}", version.major, version.minor, version.patch))
        }
        (version, _) => version,
    };
    document.join((add.table, name), located, &keys(add, version.as_deref(), &features))
}

/// The entry of a dependency whose condition is `when`, in `found`, the value of the dependency.
enum Located {
    /// The dependency has no entry.
    Absent,
    /// Its one entry, with no platform array.
    Whole,
    /// The element at this index of its platform array, which holds this many.
    Element(usize, usize),
    /// None of its entries, in a platform array when `true`: the condition of each.
    Other(bool, Vec<Option<Condition>>),
}

/// The entry of `found` whose condition is `when`. A table holds the condition of its entry in `when`, and each other
/// entry applies on each target.
fn located(parsed: &toml::Document<'_>, found: Option<&toml::Node<'_>>, when: Option<&Condition>) -> Located {
    let condition = |node: &toml::Node<'_>| match &node.value {
        Value::Table(entry) => {
            (parsed.string(entry, "when").ok().flatten()).and_then(|text| Condition::parse(text).ok())
        }
        _ => None,
    };
    let Some(node) = found else {
        return Located::Absent;
    };
    match platform(parsed, node) {
        Some(items) => {
            let held: Vec<Option<Condition>> = items.into_iter().map(condition).collect();
            match held.iter().position(|held| held.as_ref() == when) {
                Some(at) => Located::Element(at, held.len()),
                None => Located::Other(true, held),
            }
        }
        None => match condition(node) {
            held if held.as_ref() == when => Located::Whole,
            held => Located::Other(false, vec![held]),
        },
    }
}

/// The node of the entry that `located` finds in `found`, the value of a dependency.
fn entry_of<'d, 'a>(
    parsed: &'d toml::Document<'a>,
    found: Option<&'d toml::Node<'a>>,
    located: &Located,
) -> Option<&'d toml::Node<'a>> {
    match located {
        Located::Whole => found,
        Located::Element(at, _) => platform(parsed, found?)?.get(*at).copied(),
        Located::Absent | Located::Other(..) => None,
    }
}

/// Each entry of `node`, the value of a dependency, when a platform array holds them. A platform array holds a table
/// for each entry, and a list of features holds none.
fn platform<'d, 'a>(parsed: &'d toml::Document<'a>, node: &'d toml::Node<'a>) -> Option<Vec<&'d toml::Node<'a>>> {
    match &node.value {
        Value::Array(array) if parsed.items(array).any(|item| matches!(item.value, Value::Table(_))) => {
            Some(parsed.items(array).collect())
        }
        _ => None,
    }
}

/// The value of the key `name` of the table at `path` in `parsed`.
fn entry_at<'d, 'a>(parsed: &'d toml::Document<'a>, path: &[&str], name: &str) -> Option<&'d toml::Node<'a>> {
    let mut table = Some(parsed.root());
    for segment in path {
        table = table.and_then(|table| parsed.table(table, segment).ok().flatten());
    }
    table.and_then(|table| parsed.get(table, name))
}

/// The entry `node` of `text` as an inline table, which an element of a platform array is. An inline table keeps its
/// text. `None` for a table that holds a table of its own lines.
fn inline(parsed: &toml::Document<'_>, text: &str, node: &toml::Node<'_>) -> Option<String> {
    match &node.value {
        Value::Table(held) if held.kind == toml::TableKind::Inline => text.get(node.span.range()).map(str::to_owned),
        _ => Some(table(&fields(parsed, text, node)?)),
    }
}

/// Each key of the entry `node` of `text`, with the text of its value: of a requirement, of `true`, of a list of
/// features, or of a table. `None` for a table that holds a table of its own lines.
fn fields<'d, 'a>(
    parsed: &'d toml::Document<'a>,
    text: &str,
    node: &'d toml::Node<'a>,
) -> Option<Vec<(&'d str, String)>> {
    let written = |node: &toml::Node<'_>| text.get(node.span.range()).map(str::to_owned);
    match &node.value {
        Value::String(_) => Some(vec![("version", written(node)?)]),
        Value::Boolean(true) => Some(Vec::new()),
        Value::Array(_) => Some(vec![("features", written(node)?)]),
        Value::Table(held) => (parsed.entries(held))
            .map(|(key, node)| match &node.value {
                Value::Table(inner) if inner.kind != toml::TableKind::Inline => None,
                Value::Array(array) if array.kind == ArrayKind::OfTables => None,
                _ => Some((&*key.name, written(node)?)),
            })
            .collect(),
        _ => None,
    }
}

/// The features of the entry `node`, and whether it takes the default features.
fn wants(parsed: &toml::Document<'_>, node: &toml::Node<'_>) -> (Vec<String>, bool) {
    match &node.value {
        Value::Array(array) => (strings(parsed, Some(array)), true),
        Value::Table(table) => {
            let off = parsed.get(table, "default-features").map(|node| &node.value);
            (
                strings(parsed, parsed.array(table, "features").ok().flatten()),
                !matches!(off, Some(Value::Boolean(false))),
            )
        }
        _ => (Vec::new(), true),
    }
}

/// The value of each key of the entry `node` that names its package or its source.
fn origin<'d, 'a>(parsed: &'d toml::Document<'a>, node: &toml::Node<'a>) -> [Option<&'d str>; 8] {
    ["package", "member", "registry", "path", "git", "rev", "tag", "branch"].map(|key| match &node.value {
        Value::Table(table) => parsed.string(table, key).ok().flatten(),
        _ => None,
    })
}

/// The keys of the entry of `add` with `version` and `features`.
fn keys(add: &Add, version: Option<&str>, features: &[String]) -> Vec<(&'static str, String)> {
    let mut keys: Vec<(&str, String)> = version.map(|text| ("version", toml::quote(text))).into_iter().collect();
    keys.extend(keys_of(&add.source));
    if let Some(bin) = &add.bin {
        keys.push(("bin", toml::quote(bin)));
    }
    if !features.is_empty() {
        keys.push(("features", toml::string_array(features)));
    }
    if !add.default_features {
        keys.push(("default-features", "false".to_owned()));
    }
    if add.optional {
        keys.push(("optional", "true".to_owned()));
    }
    if let Some(when) = &add.when {
        keys.push(("when", toml::quote(&when.to_string())));
    }
    keys
}

/// `keys` as an inline table.
fn table(keys: &[(&str, String)]) -> String {
    let keys: Vec<String> = keys.iter().map(|(key, value)| format!("{key} = {value}")).collect();
    match keys.is_empty() {
        true => "{}".to_owned(),
        false => format!("{{ {} }}", keys.join(", ")),
    }
}

/// The keys of an entry that name `source`: none for crates-io.
fn keys_of(source: &Source) -> Vec<(&'static str, String)> {
    match source {
        Source::Registry(registry) if &**registry == CRATES_IO => Vec::new(),
        Source::Registry(registry) => vec![("registry", toml::quote(registry))],
        Source::Path(path) => vec![("path", toml::quote(path))],
        Source::Git { url, reference } => {
            let (key, value) = match reference {
                GitRef::Rev(value) => ("rev", value),
                GitRef::Tag(value) => ("tag", value),
                GitRef::Branch(value) => ("branch", value),
            };
            vec![("git", toml::quote(url)), (key, toml::quote(value))]
        }
    }
}

/// `old` with each name of `new` that it lacks, and whether it took one.
fn merged(mut old: Vec<String>, new: &[String]) -> (bool, Vec<String>) {
    let count = old.len();
    for name in new {
        if !old.contains(name) {
            old.push(name.clone());
        }
    }
    (old.len() > count, old)
}

fn strings(document: &toml::Document<'_>, array: Option<&toml::Array>) -> Vec<String> {
    (array.into_iter().flat_map(|array| document.items(array)))
        .filter_map(|item| match &item.value {
            Value::String(text) => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

/// SR1022: the command cannot edit or write the manifest `file`, for `cause`.
fn unedited(file: &str, cause: &str) -> Diagnostic {
    Diagnostic::error("SR1022", format!("cannot edit `{file}`: {cause}"))
}

/// A manifest that a command edits, and each key that changed.
struct Document {
    path: PathBuf,
    /// The file relative to the root, as a message names it.
    file: String,
    /// The original text, retained from the first edit for rollback.
    old: Option<String>,
    /// The text after each edit.
    text: String,
    keys: Vec<(String, String, Option<String>)>,
}

impl Document {
    /// The manifest of the package in `dir` of the project at `root`, as the load read it.
    async fn read(
        runtime: &rt::Context,
        session: &mut Session,
        (root, dir): (&Root, &Path),
    ) -> Result<Self, Vec<Diagnostic>> {
        let path = root.dir.join(dir).join(crate::MANIFEST);
        let file = project::display(dir, crate::MANIFEST);
        let bytes = session.engine.read(runtime, &path).await?;
        let bytes = bytes.as_deref().map_or(&[][..], |bytes| &bytes[..]);
        let text = std::str::from_utf8(bytes)
            .map_err(|_| vec![unedited(&file, "it is not UTF-8")])?
            .to_owned();
        Ok(Self {
            path,
            file,
            old: None,
            text,
            keys: Vec::new(),
        })
    }

    fn replace(&mut self, text: String) {
        let previous = std::mem::replace(&mut self.text, text);
        self.old.get_or_insert(previous);
    }

    fn parsed(&self) -> Result<toml::Document<'_>, Vec<Diagnostic>> {
        toml::parse(self.text.as_bytes()).map_err(|_| vec![unedited(&self.file, "it does not parse")])
    }

    /// The manifest key for this target. A new table needs a qualifier when another target uses its name.
    fn crate_key(doc: &toml::Document<'_>, name: &str, kind: project::CrateKind) -> String {
        let Some(crates) = doc.table(doc.root(), "crates").ok().flatten() else {
            return name.to_owned();
        };
        let mut shared = false;
        for (key, value) in doc.entries(crates) {
            let (prefix, target) = key
                .name
                .split_once(':')
                .map_or_else(|| (None, key.name.as_ref()), |(prefix, name)| (Some(prefix), name));
            if target != name {
                continue;
            }
            let declared = prefix.or_else(|| {
                let Value::Table(table) = &value.value else { return None };
                doc.string(table, "kind").ok().flatten().or_else(|| {
                    let array = doc.array(table, "kind").ok().flatten()?;
                    match &doc.items(array).next()?.value {
                        Value::String(text) => Some(text.as_ref()),
                        _ => None,
                    }
                })
            });
            if declared
                .and_then(project::CrateKind::parse)
                .is_none_or(|found| found.matches(kind))
            {
                return key.name.to_string();
            }
            shared = true;
        }
        if shared {
            format!("{}:{name}", kind.as_str())
        } else {
            name.to_owned()
        }
    }

    /// Each string of `[workspace] members`.
    fn members(&self) -> Result<Vec<String>, Vec<Diagnostic>> {
        let parsed = self.parsed()?;
        let workspace = parsed.table(parsed.root(), "workspace").ok().flatten();
        Ok(strings(
            &parsed,
            workspace.and_then(|workspace| parsed.array(workspace, "members").ok().flatten()),
        ))
    }

    /// Sets `key` of the table at `path` to `value`, as TOML text.
    fn set(&mut self, path: &[&str], key: &str, value: &str) -> Result<(), Vec<Diagnostic>> {
        self.replace(edit::set(&self.text, path, key, value).map_err(|refused| self.refused(refused, path, key))?);
        self.keys
            .push((self.file.clone(), dotted(path, key), Some(value.to_owned())));
        Ok(())
    }

    /// Removes the key `key` of the table at `path`, such as a feature or an entry of the deps of a crate.
    fn unset(&mut self, path: &[&str], key: &str) -> Result<(), Vec<Diagnostic>> {
        self.replace(edit::remove(&self.text, path, key).map_err(|refused| self.refused(refused, path, key))?);
        self.keys.push((self.file.clone(), dotted(path, key), None));
        Ok(())
    }

    /// The fix of the unused entry `unused`: the entry goes, or moves to `[test-deps]`, as its fix plan says. An entry
    /// of a platform array goes alone, by its condition. A table that the fix leaves empty goes too. A move takes each
    /// key of the entry but `optional`, which a test dependency never has, to the doctests ([`Self::serve`]). SR1031
    /// for a move of an entry that is not in the `[deps]` of the package, and for a move where `[test-deps]` takes the
    /// alias from another package or source.
    fn unused(&mut self, unused: &crate::evidence::unused::Unused) -> Result<Option<Diagnostic>, Vec<Diagnostic>> {
        use crate::evidence::unused::Fix;
        let entry = &unused.entry;
        let parsed = self.parsed()?;
        let key = entry
            .krate
            .as_ref()
            .map(|(name, kind)| Self::crate_key(&parsed, name, *kind));
        let path: Vec<&str> = match &key {
            Some(krate) => vec!["crates", krate, entry.class.table()],
            None => vec![entry.class.table()],
        };
        let found = entry_at(&parsed, &path, &entry.alias);
        let held = entry_of(&parsed, found, &located(&parsed, found, entry.when.as_ref()));
        // Each entry of a dependency names one package from one source.
        let tested = entry_at(&parsed, &["test-deps"], &entry.alias);
        let foreign = (tested.into_iter())
            .flat_map(|node| platform(&parsed, node).unwrap_or_else(|| vec![node]))
            .any(|other| held.is_some_and(|held| origin(&parsed, other) != origin(&parsed, held)));
        let cause = match unused.fix {
            Fix::MoveToTestDeps if entry.krate.is_some() || entry.class != project::DepClass::Normal => {
                Some("its fix moves it to `[test-deps]`, which takes only an entry of the `[deps]` of the package")
            }
            Fix::MoveToTestDeps if foreign => {
                Some("its fix moves it to `[test-deps]`, which takes its alias from another package or source")
            }
            _ => None,
        };
        if let Some(cause) = cause {
            let message = format!("subrosa fixes no `{}` in `{}`", dotted(&path, &entry.alias), self.file);
            let warning = Diagnostic::warning("SR1031", message).note(cause);
            return Ok(Some(warning.help("edit the entry by hand")));
        }
        let moved = match (unused.fix, held) {
            (Fix::MoveToTestDeps, Some(node)) => {
                let keys =
                    fields(&parsed, &self.text, node).ok_or_else(|| vec![self.shape(&dotted(&path, &entry.alias))])?;
                let keys: Vec<(String, String)> = (keys.into_iter())
                    .filter(|(key, _)| *key != "optional")
                    .map(|(key, value)| (key.to_owned(), value))
                    .collect();
                Some((keys, wants(&parsed, node)))
            }
            _ => None,
        };
        drop(parsed);
        self.remove_entry(&path, &entry.alias, entry.when.as_ref())?;
        if let Some((keys, wants)) = moved {
            let keys: Vec<(&str, String)> = keys.iter().map(|(key, value)| (key.as_str(), value.clone())).collect();
            self.serve((&entry.alias, entry.when.as_ref()), &keys, wants)?;
        }
        self.prune(&path);
        Ok(None)
    }

    /// Gives the doctests the moved entry `keys` of the dependency `alias` through `[test-deps]`, where its condition
    /// `when` holds, with each of its `features`, and with the default features when `defaults` is `true`. The entry of
    /// the condition there takes each feature and the default features that it lacks. An entry of no condition that has
    /// them serves in its place. Else the moved entry joins the entries there ([`Self::join`]).
    fn serve(
        &mut self,
        (alias, when): (&str, Option<&Condition>),
        keys: &[(&str, String)],
        (features, defaults): (Vec<String>, bool),
    ) -> Result<(), Vec<Diagnostic>> {
        let parsed = self.parsed()?;
        let tested = entry_at(&parsed, &["test-deps"], alias);
        let at = located(&parsed, tested, when);
        // Each feature of `node` and of the moved entry, when `node` lacks one, and whether it lacks the defaults.
        let lacks = |node: &toml::Node<'_>| {
            let (held, on) = wants(&parsed, node);
            let (grew, all) = merged(held, &features);
            (grew.then_some(all), defaults && !on)
        };
        let index = match &at {
            Located::Element(at, _) => Some(at.to_string()),
            _ => None,
        };
        let path: Vec<&str> = ["test-deps", alias].into_iter().chain(index.as_deref()).collect();
        match entry_of(&parsed, tested, &at) {
            Some(held) if matches!(held.value, Value::Table(_)) => {
                let (grown, off) = lacks(held);
                drop(parsed);
                if let Some(all) = grown {
                    self.set(&path, "features", &toml::string_array(&all))?;
                }
                if off {
                    self.unset(&path, "default-features")?;
                }
                Ok(())
            }
            // A requirement, `true`, or a list of features takes the default features.
            Some(held) => {
                let (Some(all), _) = lacks(held) else {
                    return Ok(());
                };
                let version = match &held.value {
                    Value::String(_) => self.text.get(held.span.range()),
                    _ => None,
                };
                let mut keys: Vec<(&str, String)> =
                    version.map(|text| ("version", text.to_owned())).into_iter().collect();
                keys.push(("features", toml::string_array(&all)));
                drop(parsed);
                self.join(("test-deps", alias), at, &keys)
            }
            None if entry_of(&parsed, tested, &located(&parsed, tested, None))
                .is_some_and(|node| lacks(node) == (None, false)) =>
            {
                Ok(())
            }
            None => {
                drop(parsed);
                self.join(("test-deps", alias), at, keys)
            }
        }
    }

    /// The allowance of unused dependencies of `package` in this root manifest: without each alias of `stale`,
    /// and with each alias of `new` (`sr fix --baseline`). A new allowance takes the reason `baseline`, so its stale
    /// aliases fail, as a hand-written one does. An allowance that keeps no alias goes. SR1031 for an allowance of
    /// another form than an element of `[[policy.allow.unused-dependencies]]`.
    fn allowance(
        &mut self,
        package: &str,
        (stale, new): (&[String], &[&str]),
    ) -> Result<Option<Diagnostic>, Vec<Diagnostic>> {
        const PATH: [&str; 3] = ["policy", "allow", "unused-dependencies"];
        let parsed = self.parsed()?;
        let array = entry_at(&parsed, &PATH[..2], PATH[2]);
        let (count, found) = match array.map(|node| &node.value) {
            Some(Value::Array(array)) if array.kind == ArrayKind::OfTables => {
                let items = parsed.items(array);
                let count = items.len();
                let found = items.enumerate().find_map(|(at, item)| {
                    let Value::Table(element) = &item.value else {
                        return None;
                    };
                    (parsed.string(element, "package").ok().flatten() == Some(package))
                        .then(|| (at, strings(&parsed, parsed.array(element, "aliases").ok().flatten())))
                });
                (count, found)
            }
            None => (0, None),
            Some(_) => {
                let message = format!("subrosa fixes no `{}` in `{}`", PATH.join("."), self.file);
                let warning = Diagnostic::warning("SR1031", message).note("it is not an array of `[[header]]` tables");
                return Ok(Some(warning.help("edit the allowance by hand")));
            }
        };
        drop(parsed);
        match found {
            Some((at, aliases)) => {
                let mut kept: Vec<&str> = aliases
                    .iter()
                    .filter(|alias| !stale.contains(alias))
                    .map(String::as_str)
                    .collect();
                kept.extend(
                    new.iter()
                        .copied()
                        .filter(|name| !aliases.iter().any(|alias| alias == name)),
                );
                if kept.is_empty() {
                    self.remove_element(&PATH, at)?;
                } else if kept != aliases {
                    self.set(
                        &[PATH[0], PATH[1], PATH[2], &at.to_string()],
                        "aliases",
                        &toml::string_array(&kept),
                    )?;
                }
            }
            None if !new.is_empty() => {
                let entries = [
                    ("package", toml::quote(package)),
                    ("aliases", toml::string_array(new)),
                    ("reason", toml::quote("baseline")),
                ];
                self.push(&PATH, &entries, count)?;
            }
            None => {}
        }
        Ok(None)
    }

    /// Adds the element of `entries` at the end of the array at `path`, which holds `count` elements.
    fn push(&mut self, path: &[&str], entries: &[(&str, String)], count: usize) -> Result<(), Vec<Diagnostic>> {
        let index = count.to_string();
        let pairs: Vec<(&str, &str)> = entries.iter().map(|(key, value)| (*key, value.as_str())).collect();
        self.replace(edit::push(&self.text, path, &pairs).map_err(|refused| self.refused(refused, path, &index))?);
        let shown: Vec<String> = entries.iter().map(|(key, value)| format!("{key} = {value}")).collect();
        let value = format!("{{ {} }}", shown.join(", "));
        self.keys.push((self.file.clone(), dotted(path, &index), Some(value)));
        Ok(())
    }

    /// Writes the entry `keys` of the dependency `name` of `deps`. Beside the entries of other conditions that
    /// `located` finds, it is a new element of their platform array, or the second entry of a new platform array. Else
    /// it is the dependency, in the shortest form of the grammar: `true`, a list of features, a requirement, or an
    /// inline table.
    fn join(
        &mut self,
        (deps, name): (&str, &str),
        located: Located,
        keys: &[(&str, String)],
    ) -> Result<(), Vec<Diagnostic>> {
        match located {
            Located::Other(true, held) => self.push(&[deps, name], keys, held.len()),
            Located::Other(false, _) => {
                let parsed = self.parsed()?;
                let other = entry_at(&parsed, &[deps], name).and_then(|node| inline(&parsed, &self.text, node));
                drop(parsed);
                let Some(other) = other else {
                    return Err(vec![self.shape(&dotted(&[deps], name))]);
                };
                self.set(&[deps], name, &format!("[{other}, {}]", table(keys)))
            }
            Located::Absent | Located::Whole | Located::Element(..) => {
                let value = match keys {
                    [] => "true".to_owned(),
                    [("version" | "features", value)] => value.clone(),
                    keys => table(keys),
                };
                self.set(&[deps], name, &value)
            }
        }
    }

    /// Removes the element at `index` of the array at `path`.
    fn remove_element(&mut self, path: &[&str], index: usize) -> Result<(), Vec<Diagnostic>> {
        let at = index.to_string();
        self.replace(
            edit::remove_element(&self.text, path, index).map_err(|refused| self.refused(refused, path, &at))?,
        );
        self.keys.push((self.file.clone(), dotted(path, &at), None));
        Ok(())
    }

    /// Removes the table at `path` when an edit leaves it with no entry and no comment (`edit::prune`).
    fn prune(&mut self, path: &[&str]) {
        if let Some(text) = edit::prune(&self.text, path) {
            self.replace(text);
        }
    }

    /// Adds the feature `name` that enables the dependency `name`, unless a feature enables it.
    fn enable(&mut self, name: &str) -> Result<(), Vec<Diagnostic>> {
        let parsed = self.parsed()?;
        let enables = |table: &toml::Table<'_>| {
            (parsed.entries(table)).any(|(_, node)| match &node.value {
                Value::Array(array) => (parsed.items(array)).any(|item| {
                    matches!(&item.value, Value::String(text) if project::Entry::expand(text).any(|entry| entry == project::Entry::Dep(name)))
                }),
                _ => false,
            })
        };
        let enabled = (parsed.table(parsed.root(), "features").ok().flatten()).is_some_and(enables);
        drop(parsed);
        match enabled {
            true => Ok(()),
            false => self.set(&["features"], name, &toml::string_array(&[format!("dep:{name}")])),
        }
    }

    /// Removes the entry of the dependency `name` of the table at `path` whose condition is `when`. An element of a
    /// platform array goes alone. The last entry takes the dependency: from a table of the package as [`Self::remove`]
    /// does, else alone. SR1006 for a dependency with no entry of the condition, with the conditions of its entries.
    fn remove_entry(&mut self, path: &[&str], name: &str, when: Option<&Condition>) -> Result<(), Vec<Diagnostic>> {
        let parsed = self.parsed()?;
        let located = located(&parsed, entry_at(&parsed, path, name), when);
        drop(parsed);
        match (located, path) {
            (Located::Element(at, count), _) if count > 1 => self.remove_element(&[path, &[name]].concat(), at),
            (Located::Other(_, held), _) => {
                let shown = |when: Option<&Condition>| match when {
                    Some(when) => format!("`--when '{when}'`"),
                    None => "no `--when`".to_owned(),
                };
                let entries: Vec<String> = held.iter().map(|when| shown(when.as_ref())).collect();
                let table = path.join(".");
                let message = format!("`{}` has no `{name}` in `[{table}]` with {}", self.file, shown(when));
                let error = Diagnostic::error("SR1006", message);
                Err(vec![
                    error.help(format!("name an entry of `{name}`: {}", entries.join(", "))),
                ])
            }
            (_, [table]) => self.remove(table, name),
            _ => self.unset(path, name),
        }
    }

    /// Removes the entry `name` of `table`, and each feature entry that names it, unless `[deps]` or `[build-deps]`
    /// still holds it. A table that it leaves empty goes too ([`Self::prune`]). SR1006 for a name with no entry.
    fn remove(&mut self, table: &str, name: &str) -> Result<(), Vec<Diagnostic>> {
        let parsed = self.parsed()?;
        let holds = |other: &str| entry_at(&parsed, &[other], name).is_some();
        if !holds(table) {
            let error = Diagnostic::error("SR1006", format!("`{}` has no `{name}` in `[{table}]`", self.file));
            return Err(vec![error.help("name an entry of the table")]);
        }
        let mut features = Vec::new();
        let features_table = parsed.table(parsed.root(), "features").ok().flatten();
        if let Some(entries) = features_table.filter(|_| {
            table != "tools"
                && !["deps", "build-deps"]
                    .iter()
                    .any(|other| *other != table && holds(other))
        }) {
            for (key, node) in parsed.entries(entries) {
                let Value::Array(array) = &node.value else {
                    continue;
                };
                let items = strings(&parsed, Some(array));
                let kept: Vec<&String> = items
                    .iter()
                    .filter(|item| project::Entry::dependency(item) != Some(name))
                    .collect();
                if kept.len() < items.len() {
                    features.push((key.name.to_string(), toml::string_array(&kept)));
                }
            }
        }
        drop(parsed);
        self.replace(
            edit::remove(&self.text, &[table], name).map_err(|refused| self.refused(refused, &[table], name))?,
        );
        self.keys.push((self.file.clone(), dotted(&[table], name), None));
        for (feature, value) in features {
            self.set(&["features"], &feature, &value)?;
        }
        self.prune(&[table]);
        Ok(())
    }

    /// The edit of the manifest, where its text changed.
    fn plan(self) -> Plan {
        let edits = match self.old {
            Some(old) if old != self.text => vec![(
                Edit {
                    path: self.path,
                    base: Some(B3::of(old.as_bytes())),
                    bytes: Some(self.text.into_bytes()),
                },
                old.into_bytes(),
            )],
            _ => Vec::new(),
        };
        Plan {
            edits,
            keys: self.keys,
            ..Plan::default()
        }
    }

    /// SR1022 for an entry at `key` of a form that one edit cannot change.
    fn shape(&self, key: &str) -> Diagnostic {
        unedited(&self.file, &format!("one edit cannot change the form of `{key}`"))
            .help(format!("edit `{key}` by hand"))
    }

    /// The diagnostic of the refusal of an edit of `key` of the table at `path`.
    fn refused(&self, refused: edit::Refused, path: &[&str], key: &str) -> Vec<Diagnostic> {
        let key = dotted(path, key);
        vec![match refused {
            edit::Refused::Unread => Diagnostic::error(
                "SR9003",
                format!(
                    "internal error: the edit of `{key}` in `{}` does not read back",
                    self.file
                ),
            ),
            edit::Refused::Shape(at) => self.shape(&at),
            edit::Refused::Invalid => unedited(&self.file, "it does not parse"),
            edit::Refused::Absent => unedited(&self.file, &format!("it has no `{key}`")),
        }]
    }
}

/// `path` and `key` as one dotted key.
fn dotted(path: &[&str], key: &str) -> String {
    path.iter().chain([&key]).copied().collect::<Vec<_>>().join(".")
}

#[cfg(test)]
mod tests;
