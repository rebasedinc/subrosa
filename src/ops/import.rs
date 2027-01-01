//! `sr import` validates the proposed native files and Cargo exports before one conditional publication.

use std::{
    borrow::Cow,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use crate::model::hash::{FastMap, FastSet};
use crate::{
    diagnostic::{Diagnostic, Severity},
    digest::B3,
    engine::{
        At, Engine,
        inputs::{FileDigest, PathKind, RealPath, Variables},
    },
    format::{json, lock, rustc, semver::Bucket, toml},
    ops::{export::LEGACY, query},
    project::{
        self, CrateKind, Source, Target,
        import::{self, Line},
    },
    resolve::{self, Resolved},
    sys::{
        fs::Edit,
        process::{self, ProcessSpec, Status},
        rt,
    },
    view::cargo::export::{Export, HEADER, script},
};

/// What an import did.
#[derive(Debug)]
pub struct Imported {
    /// The root of the workspace.
    pub root: PathBuf,
    /// Each `subrosa.toml` that holds the bytes of the plan, relative to the root, with `/` on each host.
    pub written: Vec<String>,
    /// Each lock file written: the translation of `Cargo.lock`, and each lock that the resolve wrote.
    pub locks: Vec<String>,
    /// What each resolve of the lock reported: its moves and its warnings.
    pub resolved: Vec<Resolved>,
    /// One coded line for each key that does not translate, for each change of meaning, and for each difference of
    /// the verification load (SR3005), by class.
    pub report: Vec<Diagnostic>,
    /// Each Cargo file of the root that subrosa reads no more after the import, relative to the root, with `/`: the
    /// `Cargo.toml` of each manifest, `Cargo.lock`, and the configuration files that the import takes.
    pub cargo: Vec<String>,
    /// The Cargo files that the import exports, including new build scripts, in path order.
    pub exported: Vec<String>,
    /// Each file that the import updated with the consent of the caller.
    pub fixed: Vec<String>,
}

/// Validate the native manifests, all domain locks and the export of the Cargo workspace at `start`.
/// The import checks the inputs again under the workspace lock. Identical files keep their bytes and timestamps.
///
/// # Errors
///
/// SR3001 for a different native manifest or a Cargo export. SR3007 for changed inputs or a failed write.
/// SR3014 for an occupied script path. SR1025 for a link at an output path.
/// A failed load, resolve or export leaves the workspace intact.
pub async fn import(
    runtime: &rt::Context,
    start: &Path,
    env: &Variables,
    set: &[(String, String)],
) -> Result<Imported, Vec<Diagnostic>> {
    with_fixes(runtime, start, env, set, None).await
}

/// Imports the workspace and offers the caller each file with a mechanical fix.
pub(crate) async fn with_fixes(
    runtime: &rt::Context,
    start: &Path,
    env: &Variables,
    set: &[(String, String)],
    choose: Option<fn(&[String]) -> bool>,
) -> Result<Imported, Vec<Diagnostic>> {
    let start = std::path::absolute(start).unwrap_or_else(|_| start.to_path_buf());
    let mut engine = Engine::new(runtime, env.clone());
    let mut planned = plan(runtime, &mut engine, &start, (env, set)).await?;
    let (root, recovered) = (planned.root.clone(), planned.recovered.take());
    let (mut imported, mut lines) = match write(runtime, engine, planned, (&root, env, set), choose).await {
        Ok(written) => written,
        Err(errors) => return Err(recovered.into_iter().chain(errors).collect()),
    };
    lines.extend(recovered.map(Line::from));
    imported.report = import::ordered(lines);
    Ok(imported)
}

/// The native files of the trial at `root` (overview §3.3, "Trial"): those that `sr import` writes for its Cargo
/// workspace, in [`project::Root::native`]. A file is written when the lowering gives other bytes for it than at the
/// last trial. So a lock that a resolve of the trial completed stays while the translation of its `Cargo.lock` stays,
/// also when a manifest changes, and also with no `Cargo.lock` (owner, 2026-12-02). A locked trial starts from the
/// Cargo translation again if an unlocked trial moved or removed a package. The reads join the ledger of
/// `engine`. Gives the report of the import, and whether a new revision of `engine` must read the files: this trial wrote
/// one, or another command wrote them after `engine` read the root manifest.
///
/// # Errors
///
/// The errors of the plan of the import, each error line of its report, and SR3007 for a write that fails. SR6008 with
/// `locked` and no `Cargo.lock`, as `cargo build --locked` fails (owner, 2026-12-03). A trial with an error writes
/// nothing.
pub(crate) async fn trial_native(
    runtime: &rt::Context,
    engine: &mut Engine,
    root: &project::Root,
    locked: bool,
) -> Result<(Vec<Line>, bool), Vec<Diagnostic>> {
    let native = root.native();
    // With no Cargo file, the native files of the trial stay as they are.
    if engine
        .get::<FileDigest>(runtime, &root.dir.join("Cargo.toml"))
        .await?
        .is_none()
    {
        return Ok((Vec::new(), false));
    }
    let lowering = engine
        .get::<import::TrialLowering>(runtime, &root.dir.to_path_buf())
        .await?;
    let errors: Vec<Diagnostic> = (lowering.report.iter())
        .filter(|line| line.diagnostic.severity == Severity::Error)
        .map(|line| line.diagnostic.clone())
        .collect();
    if !errors.is_empty() {
        return Err(errors);
    }
    // The lowering gives the lock of the root when the checkout holds a `Cargo.lock`.
    if locked && !lowering.files.iter().any(|(path, _)| path == crate::LOCK) {
        let path = root.dir.join("Cargo.lock");
        return Err(vec![
            Diagnostic::error(
                "SR6008",
                format!(
                    "`{}` does not exist, and `--locked` forbids its creation",
                    path.display()
                ),
            )
            .help("run the command without `--locked`, or commit a `Cargo.lock`"),
        ]);
    }
    // The stamp of the lowering holds a line for each file: the digest of its bytes and its path.
    let stamp: String = (lowering.files.iter())
        .map(|(path, text)| format!("{} {path}\n", B3::of(text.as_bytes()).hex().digits(64)))
        .collect();
    let found = *engine.get::<FileDigest>(runtime, &native.join(crate::MANIFEST)).await?;
    let moved =
        !(lowering.files.iter()).any(|(path, text)| path == crate::MANIFEST && found == Some(B3::of(text.as_bytes())));
    let written = native.join(project::TRIAL_STAMP);
    let held = engine.read(runtime, &written).await?;
    let held = held.as_deref().map_or(&[][..], |held| &held[..]);
    if !locked && held == stamp.as_bytes() {
        return Ok((lowering.report.clone(), moved));
    }
    let last: FastSet<&str> = std::str::from_utf8(held).unwrap_or_default().lines().collect();
    let mut files = Vec::new();
    for (index, ((path, _), line)) in lowering.files.iter().zip(stamp.lines()).enumerate() {
        let target = native.join(path);
        let unchanged = last.contains(line);
        if locked && path.ends_with(".lock") {
            let lock = (root.dir.to_path_buf(), path.clone(), target.clone());
            if *engine.get::<import::KeepsCargoLock>(runtime, &lock).await? && unchanged {
                continue;
            }
        } else if unchanged {
            continue;
        }
        files.push((target, index));
    }
    if files.is_empty() && held == stamp.as_bytes() {
        return Ok((lowering.report.clone(), moved));
    }
    let given: FastSet<PathBuf> = lowering.files.iter().map(|(path, _)| native.join(path)).collect();
    for (path, _) in &files {
        engine.wrote(path)?;
    }
    engine.wrote(&written)?;
    let size = files.iter().map(|&(_, index)| lowering.files[index].1.len()).sum();
    let dir = native.to_path_buf();
    let report = lowering.report.clone();
    runtime
        .blocking(size, move || -> Result<(), Vec<Diagnostic>> {
            let failed = |action: &str, path: &Path, error: io::Error| {
                vec![unwritten(format!(
                    "cannot {action} `{}` for the trial: {error}",
                    path.display()
                ))]
            };
            // A manifest that the lowering does not give, such as one of a skeleton, goes. Each lock stays.
            let mut dirs = vec![dir.clone()];
            while let Some(next) = dirs.pop() {
                let entries = match fs::read_dir(&next) {
                    Err(error) if next == dir && error.kind() == io::ErrorKind::NotFound => {
                        #[cfg(unix)]
                        if let Some(base) = dir.parent().and_then(Path::parent) {
                            trial_base(base).map_err(|error| failed("create", base, error))?;
                        }
                        continue;
                    }
                    entries => entries.map_err(|error| failed("read", &next, error))?,
                };
                for entry in entries {
                    let entry = entry.map_err(|error| failed("read", &next, error))?;
                    let (path, name) = (entry.path(), entry.file_name());
                    if entry
                        .file_type()
                        .map_err(|error| failed("inspect", &path, error))?
                        .is_dir()
                    {
                        dirs.push(path);
                    } else if [crate::MANIFEST, project::TRIAL_RUSTUP]
                        .map(OsStr::new)
                        .contains(&&*name)
                        && !given.contains(&path)
                    {
                        fs::remove_file(&path).map_err(|error| failed("remove", &path, error))?;
                    }
                }
            }
            let files = files
                .iter()
                .map(|(path, index)| (path, lowering.files[*index].1.as_bytes()));
            for (path, bytes) in files.chain([(&written, stamp.as_bytes())]) {
                let (dir, name) = (path.parent().unwrap_or(&dir), path.file_name().unwrap_or_default());
                fs::create_dir_all(dir).map_err(|error| failed("create", dir, error))?;
                // Another command can read the file at the same time.
                crate::sys::fs::write_whole(dir, &name.to_string_lossy(), bytes)
                    .map_err(|error| failed("write", path, error))?;
            }
            Ok(())
        })
        .await?;
    Ok((report, true))
}

/// Cargo can rename a prepared directory over an empty target while the trial creates `.subrosa`.
/// Claim the original target before writing any file. Only a different directory can win that race.
/// The normal manifest placement creates the trial tree in the winner.
#[cfg(unix)]
fn trial_base(base: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let target = base.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(target)?;
    let before = fs::symlink_metadata(target)?;
    match fs::create_dir(base) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && base.is_dir() => Ok(()),
        Err(error)
            if matches!(error.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::NotFound)
                && before.is_dir()
                && fs::symlink_metadata(target)
                    .is_ok_and(|now| now.is_dir() && now.dev() == before.dev() && now.ino() != before.ino()) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// What a check of an import did.
#[derive(Debug)]
pub struct Checked {
    /// The import into the private copy. Its files are relative to the root of the workspace.
    pub imported: Imported,
    /// The files of the copy and their bytes.
    pub copied: (u64, u64),
    /// The wall time of the copy.
    pub copy: Duration,
    /// Each phase of the trial that ran, in order. An import whose report has an error runs none, and no phase runs
    /// after a phase that fails.
    pub trial: Vec<Phase>,
}

/// One phase of the trial of a check: one child `sr`.
#[derive(Debug)]
pub struct Phase {
    /// `fetch`, `cold build`, `warm no-op`, `second worktree`, or `leaf edit`.
    pub name: &'static str,
    /// The wall time from the start of the child to its exit.
    pub wall: Duration,
    /// The CPU time of the tree of the child.
    pub cpu: Duration,
    /// The two counts of the summary record of the child: `sources` and `components` of the fetch, else `compiled`
    /// and `reused`.
    pub counts: (usize, usize),
    /// The root file of the leaf crate that the leaf edit changes, relative to the root, with `/`.
    pub file: Option<String>,
    /// Whether the child fails.
    pub failed: bool,
}

/// Imports the Cargo workspace that holds `start` into a private copy, and writes nothing in the workspace.
/// The check builds the copy once with the configured store. It removes the copy before returning.
/// A failed build contributes its diagnostics. SR5022 reports a file that cleanup leaves.
///
/// # Errors
///
/// SR5001 with no store, SR3007 when the copy cannot be made, and SR3016 when it passes its bound. The errors of
/// [`import()`].
pub async fn check(
    runtime: &rt::Context,
    start: &Path,
    env: &Variables,
    set: &[(String, String)],
) -> Result<Checked, Vec<Diagnostic>> {
    preview(runtime, start, env, set, false).await
}

/// Builds the private copy once, or measures the five phases with an empty store when `timed` is set.
pub(crate) async fn preview(
    runtime: &rt::Context,
    start: &Path,
    env: &Variables,
    set: &[(String, String)],
    timed: bool,
) -> Result<Checked, Vec<Diagnostic>> {
    let start = std::path::absolute(start).unwrap_or_else(|_| start.to_path_buf());
    let request = query::Request {
        start: &start,
        env,
        set,
        explain: false,
        counts: &Arc::default(),
        locked: false,
        held: None,
        worker: query::Worker::Never,
        verify_reuse: false,
    };
    let Some(store) = query::machine_of(runtime, &request).await?.store else {
        let error = Diagnostic::error(
            "SR5001",
            "no store is configured, so `sr import --check` has no private directory",
        )
        .help("set the `store` key to a directory");
        return Err(vec![error]);
    };
    let operation = Arc::new(crate::exec::Shared::new(crate::store::Store::new(store)));
    let begun = Arc::clone(&operation);
    let private = (runtime.blocking(0, move || begun.dir()).await)
        .map(|dir| crate::store::Private(dir.join("import")))
        .map_err(|error| vec![unwritten(format!("cannot begin an operation of the store: {error}"))])?;
    let mut checked = checked(runtime, (&start, &private.0), env, set, timed).await;
    let (removed, ended) = runtime
        .blocking(0, move || (private.remove(), operation.end(Vec::new())))
        .await;
    let left = removed.map(|(path, error)| {
        let path = path.display();
        Diagnostic::warning("SR5022", format!("cleanup left `{path}` in the store")).note(error.to_string())
    });
    match &mut checked {
        Ok(checked) => checked.imported.report.extend(left),
        Err(errors) => errors.extend(left),
    }
    ended.map_err(|error| vec![error])?;
    checked
}

/// The import of [`check`] into `private`, with an optional empty timing store in `store/`, and the
/// copy of the workspace in `tree/`. It copies sibling files up to the nearest checkout so a generator can edit them
/// without changing the saved files. A workspace outside a checkout uses its own root. The copy takes each directory
/// outside the workspace that the lock reads in the same way ([`outside`]). So the lock and the trial read each path
/// package at its relative path, and no build-time code writes a saved file through a link. SR3016 when those
/// directories pass the bound of the copy ([`OUTSIDE`](crate::sys::fs::OUTSIDE)).
async fn checked(
    runtime: &rt::Context,
    (start, private): (&Path, &Path),
    env: &Variables,
    set: &[(String, String)],
    timed: bool,
) -> Result<Checked, Vec<Diagnostic>> {
    let mut set = set.to_vec();
    if timed {
        set.push(("store".to_owned(), private.join("store").display().to_string()));
    }
    let mut engine = Engine::new(runtime, env.clone());
    let planned = plan(runtime, &mut engine, start, (env, &set)).await?;
    let (outside, mut absolute) = outside(runtime, &mut engine, &planned).await?;
    let (root, tree) = (planned.root.clone(), private.join("tree"));
    let started = Instant::now();
    let (outside, tree, copied) = runtime
        .blocking(0, move || {
            let copied = crate::sys::fs::copy_workspace(&root, &outside, &tree);
            (outside, tree, copied)
        })
        .await;
    let copied = copied.map_err(|error| vec![unwritten(format!("cannot copy the workspace: {error}"))])?;
    let crate::sys::fs::WorkspaceCopy {
        root: copy,
        outside: copies,
        copied,
    } = copied.map_err(|dir| {
        let most = crate::sys::fs::OUTSIDE;
        let message = format!(
            "the private copy passes its bound of {} files and {} GiB outside the workspace",
            most.files,
            most.bytes >> 30
        );
        let stopped = match crate::sys::fs::checkout(&planned.root) == Some(&*dir) {
            true => format!(
                "the copy stopped in the levels of the checkout `{}` above the workspace",
                dir.display()
            ),
            false => format!(
                "the copy stopped in `{}`, which holds a path package or its workspace",
                dir.display()
            ),
        };
        let error = Diagnostic::error("SR3016", message).note(stopped);
        vec![error.help("run `sr import` in a clean worktree, which makes no copy")]
    })?;
    let mut locations: Vec<_> = outside.into_iter().zip(copies).collect();
    locations.push((planned.root.clone(), copy.clone()));
    let mut files: Vec<PathBuf> = planned
        .packages
        .iter()
        .map(|(dir, _)| copy.join(dir).join("Cargo.toml"))
        .chain(locations.iter().map(|(_, dir)| dir.join("Cargo.toml")))
        .chain([".cargo/config.toml", ".cargo/config"].map(|file| copy.join(file)))
        .collect();
    files.sort_unstable();
    files.dedup();
    let relocated = runtime
        .blocking(0, move || relocate(&files, &locations, &tree))
        .await
        .map_err(|error| {
            vec![unwritten(format!(
                "cannot relocate a path in the private copy: {error}"
            ))]
        })?;
    let (mut engine, mut planned) = (engine, planned);
    if relocated {
        engine = Engine::new(runtime, env.clone());
        planned = plan(runtime, &mut engine, &copy, (env, &set)).await?;
        absolute = self::outside(runtime, &mut engine, &planned).await?.1;
    }
    if let Some(path) = absolute {
        let message = format!("the private copy cannot hold the path package `{path}`");
        return Err(vec![
            Diagnostic::error("SR3016", message).help("run `sr import` in a clean worktree, which makes no copy"),
        ]);
    }
    let wall = started.elapsed();
    let (mut imported, mut lines) = write(runtime, engine, planned, (&copy, env, &set), None).await?;
    let mut phases = Vec::new();
    // An import whose report has an error is not done, so it builds nothing.
    if !(lines.iter()).any(|line| line.diagnostic.severity == Severity::Error) {
        let added;
        (phases, added) = trial(runtime, (private, &copy), env, &set, timed).await;
        lines.extend(added);
    }
    imported.report = import::ordered(lines);
    Ok(Checked {
        imported,
        copied: (copied.files, copied.bytes),
        copy: wall,
        trial: phases,
    })
}

/// Each directory outside the root of `planned` that the lock of the import reads, as an absolute path: the directory
/// of each path package, and of the workspace that it inherits from. A path package is the path dependency of a member
/// or of another path package, or a path of the planned root `[patch]`, which holds each path of the `[patch]`, the
/// `[replace]`, and the `paths` of Cargo. A path joins the walk once, so the walk ends. A package that does not lower
/// names no directory, and the import reports it. The second value names the first absolute dependency outside the root.
///
/// # Errors
///
/// SR3007 for a path with more `..` than the root has levels, which no place below the private directory can copy.
async fn outside(
    runtime: &rt::Context,
    engine: &mut Engine,
    planned: &Planned,
) -> Result<(Vec<PathBuf>, Option<String>), Vec<Diagnostic>> {
    let paths = |package: &project::Package| -> Vec<String> {
        (package.deps.iter())
            .filter_map(|dep| match &dep.target {
                Target::External(requirement) => match &requirement.source {
                    Source::Path(path) => Some(path.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    };
    let mut pending: Vec<String> = (planned.packages.iter())
        .flat_map(|(_, package)| paths(package))
        .collect();
    let manifest = (planned.translation.files.iter()).find(|(dir, _)| dir.is_empty());
    if let Some(Ok(document)) = manifest.map(|(_, text)| toml::parse(text.as_bytes()))
        && let Ok(Some(patch)) = document.table(document.root(), "patch")
    {
        for (_, node) in document.entries(patch) {
            if let toml::Value::Table(entry) = &node.value
                && let Ok(Some(path)) = document.string(entry, "path")
            {
                pending.push(path.to_owned());
            }
        }
    }
    let root: Arc<Path> = Arc::from(&*planned.root);
    let (mut found, mut dirs, mut written) = (FastSet::default(), Vec::new(), None);
    while let Some(path) = pending.pop() {
        let dir = match project::lexical(&root, &path) {
            Ok(name) => name,
            Err(dir) => (*engine
                .get::<project::Inside>(runtime, &(Arc::clone(&root), dir))
                .await?)
                .clone(),
        };
        let key = (Arc::clone(&root), PathBuf::from(dir));
        if key.1.has_root() && written.is_none() {
            written = Some(path);
        }
        if !found.insert(key.1.clone()) {
            continue;
        }
        let Ok(package) = engine.get::<project::Dependency>(runtime, &key).await else {
            continue;
        };
        let above = engine.get::<project::DependencyWorkspace>(runtime, &key).await;
        let above = above.ok().and_then(|above| (*above).clone());
        for dir in [Some(key.1), above].into_iter().flatten() {
            if !dir.starts_with("..") && !dir.has_root() {
                continue;
            }
            let dir = crate::sys::fs::normal(&root.join(dir));
            if dir.components().any(|part| part == std::path::Component::ParentDir) {
                let dir = dir.display();
                let message = format!("cannot copy the workspace: `{dir}` is above the top of the file system");
                let error = Diagnostic::error("SR3007", message);
                return Err(vec![error.help("write the path of that package with fewer `..`")]);
            }
            dirs.push(dir);
        }
        pending.extend(paths(&package));
    }
    dirs.sort_unstable();
    dirs.dedup();
    Ok((dirs, written))
}

/// Rewrites only absolute package paths in copied Cargo files. Relative paths survive the move of the trial tree.
fn relocate(files: &[PathBuf], locations: &[(PathBuf, PathBuf)], tree: &Path) -> io::Result<bool> {
    let private = crate::sys::fs::real(tree)?;
    let mut changed = false;
    for file in files {
        if !crate::sys::fs::normal(file).starts_with(tree) {
            return Err(io::Error::other(format!(
                "{} is outside the private copy",
                file.display()
            )));
        }
        let text = match fs::read_to_string(file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let document = toml::parse(text.as_bytes())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {error}", file.display())))?;
        let directory = file.parent().unwrap_or(tree);
        let name = file
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| io::Error::other("missing Cargo filename"))?;
        let config = name != "Cargo.toml";
        let base = if config {
            directory.parent().unwrap_or(directory)
        } else {
            directory
        };
        let mut edits = Vec::new();
        project::package_paths(&document, config, |value, span| {
            let path = Path::new(value);
            if !path.has_root() {
                return;
            }
            let path = crate::sys::fs::normal(path);
            let placed = |path: &Path| {
                locations
                    .iter()
                    .find_map(|(source, copy)| Some(copy.join(path.strip_prefix(source).ok()?)))
            };
            if let Some(copy) = placed(&path).or_else(|| placed(&crate::sys::fs::real(&path).ok()?)) {
                let relative = crate::sys::fs::slashed(&crate::sys::fs::relative(base, &copy));
                edits.push((
                    span.range(),
                    toml::quote(if relative.is_empty() { "." } else { &relative }),
                ));
            }
        });
        if !edits.is_empty() {
            edits.sort_unstable_by_key(|(span, _)| span.start);
            let mut written = String::with_capacity(text.len());
            let mut at = 0;
            let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid Cargo path span");
            for (span, value) in edits {
                written.push_str(text.get(at..span.start).ok_or_else(invalid)?);
                written.push_str(&value);
                at = span.end;
            }
            written.push_str(text.get(at..).ok_or_else(invalid)?);
            if !crate::sys::fs::real(directory)?.starts_with(&private) {
                return Err(io::Error::other(format!(
                    "{} resolves outside the private copy",
                    directory.display()
                )));
            }
            crate::sys::fs::write_whole(directory, name, written.as_bytes())?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Runs the trial of a check in the copy `copy` in `tree/` of `private`. Each phase is one
/// child `sr` with the machine keys of `set`. A timed trial uses a private store. The second worktree renames `tree/` to
/// `moved/`. Gives each phase that ran, and the lines that the trial adds to the report: a SR3008 line for each
/// question of the build-time code of the cold build, and the errors of the phase that failed, after which no phase
/// runs. A copy with no leaf crate runs no leaf edit.
async fn trial(
    runtime: &rt::Context,
    (private, copy): (&Path, &Path),
    env: &Variables,
    set: &[(String, String)],
    timed: bool,
) -> (Vec<Phase>, Vec<Line>) {
    let leaf = match timed {
        false => None,
        true => match leaf(runtime, copy, env).await {
            Ok(leaf) => leaf,
            Err(errors) => return (Vec::new(), errors.into_iter().map(Line::from).collect()),
        },
    };
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            let message = format!("subrosa cannot find its own path, so it cannot build the copy: {error}");
            return (Vec::new(), vec![Line::from(Diagnostic::error("SR5004", message))]);
        }
    };
    let (tree, moved) = (private.join("tree"), private.join("moved"));
    let worktree = moved.join(copy.strip_prefix(&tree).unwrap_or(copy));
    let (mut phases, mut lines) = (Vec::new(), Vec::new());
    let steps: &[(&str, &Path)] = if timed {
        &[
            ("fetch", copy),
            ("cold build", copy),
            ("warm no-op", copy),
            ("second worktree", &worktree),
            ("leaf edit", &worktree),
        ]
    } else {
        &[("build", copy)]
    };
    for &(name, dir) in steps {
        let prepared = match (name, &leaf) {
            // A new path is a new workspace: no state, no slots, and no `target/`, so each output comes from the store.
            ("second worktree", _) => {
                let (tree, moved, target) = (tree.clone(), moved.clone(), worktree.join("target"));
                (runtime.blocking(0, move || {
                    fs::rename(&tree, &moved)?;
                    match crate::sys::fs::remove_protected(&target) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                        _ => Ok(()),
                    }
                }))
                .await
            }
            ("leaf edit", None) => break,
            ("leaf edit", Some(file)) => {
                let path = worktree.join(file);
                runtime.blocking(0, move || edit(&path)).await
            }
            _ => Ok(()),
        };
        if let Err(error) = prepared {
            let path = private.display();
            let message = format!("cannot prepare the {name} in `{path}`: {error}");
            lines.push(Line::from(Diagnostic::error("SR5002", message)));
            return (phases, lines);
        }
        let (phase, asked, errors) = match child(runtime, (&program, dir), set, name).await {
            Ok((phase, asked)) => (Some(phase), asked, Vec::new()),
            Err((phase, errors)) => (phase, Vec::new(), errors),
        };
        // Each action runs in the cold build, so its questions are each question of the build-time code.
        if matches!(name, "build" | "cold build") {
            lines.extend(asked);
        }
        if let Some(mut phase) = phase {
            phase.file = (leaf.as_deref())
                .filter(|_| name == "leaf edit")
                .map(crate::sys::fs::slashed);
            phases.push(phase);
        }
        if !errors.is_empty() {
            lines.extend(errors.into_iter().map(Line::from));
            return (phases, lines);
        }
    }
    (phases, lines)
}

/// The root file of the leaf crate of the copy at `copy`, relative to it: a binary, else the library, of the member
/// with the largest closure, then the first by path. The closure of a member holds each member and each record of
/// `subrosa.lock` that it needs in a build, so no other member with a binary or a library needs the leaf. `None` when
/// no member has a binary or a library.
async fn leaf(runtime: &rt::Context, copy: &Path, env: &Variables) -> Result<Option<PathBuf>, Vec<Diagnostic>> {
    let mut engine = Engine::new(runtime, env.clone());
    let found = project::find(runtime, &mut engine, copy).await?;
    let (loaded, _) = project::load_in(runtime, &mut engine, &found).await?;
    let packages: Vec<_> = (loaded.packages.iter())
        .map(|encoded| encoded.decode())
        .collect::<Result<_, _>>()?;
    let lock = match engine
        .read(runtime, &copy.join(crate::LOCK))
        .await?
        .map(|bytes| lock::read(&bytes))
    {
        Some(Ok(lock::Read::One(lock))) => lock,
        _ => lock::Lock::default(),
    };
    let names = engine.names().read();
    // Each edge of a build: from a member to each member that it needs, not for its tests, and to each record that it
    // binds. From a record to each record that it binds.
    let mut edges: FastMap<&str, Vec<&str>> = FastMap::default();
    for package in &packages {
        let needs = (package.deps.iter()).filter(|dep| dep.class != project::DepClass::Test);
        edges
            .entry(names.text(package.name))
            .or_default()
            .extend(needs.filter_map(|dep| match dep.target {
                Target::Member(name) => Some(names.text(name)),
                _ => None,
            }));
    }
    for member in &lock.members {
        (edges.entry(&member.name).or_default()).extend(member.deps.iter().map(String::as_str));
    }
    for record in &lock.packages {
        (edges.entry(&record.identity).or_default()).extend(record.deps.iter().map(String::as_str));
    }
    let closure = |start: &str| {
        let (mut reached, mut pending) = (FastSet::from_iter([start]), vec![start]);
        while let Some(next) = pending.pop() {
            for &to in edges.get(next).into_iter().flatten() {
                if reached.insert(to) {
                    pending.push(to);
                }
            }
        }
        reached.len()
    };
    let leaves = packages.iter().filter_map(|package| {
        let root = [CrateKind::Bin, CrateKind::Lib].into_iter().find_map(|kind| {
            (package.crates.iter())
                .filter(|krate| krate.kind == kind)
                .map(|krate| names.text(krate.path))
                .min()
        })?;
        Some((closure(names.text(package.name)), package.dir.join(root)))
    });
    let leaf = leaves.max_by(|(size, path), (other, other_path)| size.cmp(other).then(other_path.cmp(path)));
    Ok(leaf.map(|(_, path)| path))
}

/// Appends the line `// sr import --check` to the file at `path`, through one rename with the digest of the file as
/// its base.
fn edit(path: &Path) -> io::Result<()> {
    let mut edited = fs::read(path)?;
    let base = B3::of(&edited);
    if !edited.is_empty() && !edited.ends_with(b"\n") {
        edited.push(b'\n');
    }
    edited.extend_from_slice(b"// sr import --check\n");
    let edit = Edit {
        path: path.to_path_buf(),
        base: Some(base),
        bytes: Some(edited),
    };
    crate::sys::fs::apply(std::slice::from_ref(&edit), None).map_err(|(_, error)| error)
}

/// Runs the phase `name` of the trial: `sr --format json <command> --locked` in `dir` with the machine keys of `set`,
/// with `program` as `sr`. Gives the phase: the wall time of the child, the CPU time of its tree, and the two counts of
/// its summary record. Also gives one SR3008 line for each package and question of its `asked` records. A child that
/// fails gives its diagnostics with their codes.
async fn child(
    runtime: &rt::Context,
    (program, dir): (&Path, &Path),
    set: &[(String, String)],
    name: &'static str,
) -> Result<(Phase, Vec<Line>), (Option<Phase>, Vec<Diagnostic>)> {
    let command = if name == "fetch" { "fetch" } else { "build" };
    let mut args = Vec::new();
    for (key, value) in set {
        args.extend([OsString::from("--set"), OsString::from(format!("{key}={value}"))]);
    }
    args.extend(["--format", "json", command, "--locked"].map(OsString::from));
    let env = std::env::vars_os().collect();
    let spec = ProcessSpec {
        terminal: false,
        ..ProcessSpec::new(program.to_path_buf(), args, env, dir.to_path_buf())
    };
    let failed = |error| {
        let message = format!("`sr {command}` cannot start in the copy: {error}");
        (None, vec![Diagnostic::error("SR5004", message)])
    };
    let token = runtime.tokens().preview().await.map_err(failed)?;
    let started = Instant::now();
    let ran = process::run(runtime, &spec, &token, std::future::pending(), |_| {}).await;
    let wall = started.elapsed();
    let ran = ran.map_err(failed)?;
    let mut stdout = Vec::new();
    (ran.stdout.reader())
        .and_then(|mut reader| reader.read_to_end(&mut stdout))
        .map_err(|error| {
            let message = format!("cannot read the output of `sr {command}` in the copy: {error}");
            (None, vec![Diagnostic::error("SR5004", message)])
        })?;
    let (mut counts, mut diagnostics, mut asked, mut compiler) = ((0, 0), Vec::new(), Vec::new(), Vec::new());
    for line in json::lines(&stdout) {
        match record(line.bytes) {
            Some(Record::Counts(first, second)) => counts = (first, second),
            Some(Record::Diagnostic(diagnostic)) => diagnostics.push(diagnostic),
            Some(Record::Compiler(reported)) if !reported.is_warning() => compiler.push(reported.rendered()),
            // Two actions of a package can ask one question: two runs of a build script, for the host and the target.
            Some(Record::Asked(question))
                if !(asked.iter()).any(|known: &Line| (&known.file, &known.key) == (&question.file, &question.key)) =>
            {
                asked.push(question);
            }
            Some(Record::Asked(_) | Record::Compiler(_)) | None => {}
        }
    }
    let phase = Phase {
        name,
        wall,
        cpu: ran.cpu,
        counts,
        file: None,
        failed: ran.status != Status::Exited(0),
    };
    if ran.status == Status::Exited(0) {
        return Ok((phase, asked));
    }
    if !diagnostics.iter().any(|line| line.severity == Severity::Error) {
        // A child that fails with no error crashed. Include any standard error available.
        let ended = ran.status.ended(None);
        let crashed = Diagnostic::error(
            "SR9001",
            format!("`sr {command}` failed in the copy with no error: {ended}"),
        );
        let crashed = match ran.stderr.end() {
            end if end.is_empty() => crashed,
            end => crashed.note(format!("its standard error ends:\n{end}")),
        };
        diagnostics.push(crashed);
    }
    if let Some(failed) = diagnostics.iter_mut().find(|line| line.code == "SR5003") {
        failed.notes.extend(compiler);
    }
    Err((Some(phase), diagnostics))
}

/// A record of a child `sr` that a check reads.
enum Record {
    /// The two counts of a `build` record (`compiled`, `reused`), or of a `fetch` record (`sources`, `components`).
    Counts(usize, usize),
    /// A `diagnostic` record, with its code, message, notes, and help. Its source and labels stay out.
    Diagnostic(Diagnostic),
    /// A compiler-message diagnostic, retained under SR5003 when the child fails.
    Compiler(rustc::Reported),
    /// The SR3008 line of an `asked` record, by its package and its query or its file.
    Asked(Line),
}

/// The record of the JSON line `line`, if a check reads it.
fn record(line: &[u8]) -> Option<Record> {
    let mut reader = json::Reader::new(line).ok()?;
    if reader.next_event().ok()?? != json::Event::ObjectStart || reader.next_key()?.as_deref() != Some("type") {
        return None;
    }
    let kind: Cow<'_, str> = reader.next_string()?;
    let (mut first, mut second) = (0, 0);
    let (mut severity, mut code, mut message): (Option<Cow<'_, str>>, Option<Cow<'_, str>>, Option<String>) =
        (None, None, None);
    let (mut notes, mut help): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let (mut package, mut question) = (None, None);
    let (mut compiler, mut compiler_message) = (None, false);
    while let Some(key) = reader.next_key()? {
        match (&*kind, &*key) {
            ("asked", "package") => package = reader.next_string(),
            ("asked", "query" | "file") => question = Some((reader.next_string()?, key == "file")),
            ("build", "compiled") | ("fetch", "sources") => first = reader.next_u64()?,
            ("build", "reused") | ("fetch", "components") => second = reader.next_u64()?,
            ("diagnostic", "severity") => severity = reader.next_string(),
            ("diagnostic", "code") => code = reader.next_string(),
            ("diagnostic", "reason") => compiler_message = reader.next_string::<Cow<'_, str>>()? == "compiler-message",
            ("diagnostic", "message") if compiler_message => {
                if let Some(rustc::Message::Diagnostic(reported)) = rustc::message(reader.next_raw()?.as_bytes()) {
                    compiler = Some(reported);
                }
            }
            ("diagnostic", "message") => message = reader.next_string(),
            ("diagnostic", "notes") => notes = reader.next_strings()?,
            ("diagnostic", "help") => help = reader.next_strings()?,
            _ => reader.skip_value().ok()?,
        }
    }
    match &*kind {
        "build" | "fetch" => Some(Record::Counts(
            usize::try_from(first).ok()?,
            usize::try_from(second).ok()?,
        )),
        "diagnostic" if compiler_message => compiler.map(Record::Compiler),
        "diagnostic" => {
            // The code takes its entry of the surface table, which the child shares.
            let code = crate::cli::surface::SURFACE.code(&code?)?.code;
            let diagnostic = match &*severity? {
                "error" => Diagnostic::error(code, message?),
                _ => Diagnostic::warning(code, message?),
            };
            let diagnostic = notes.into_iter().fold(diagnostic, Diagnostic::note);
            Some(Record::Diagnostic(help.into_iter().fold(diagnostic, Diagnostic::help)))
        }
        "asked" => {
            let (package, (question, file)) = (package?, question?);
            let diagnostic = match file {
                false => Diagnostic::warning("SR3008", format!("`{package}` asks `{question}`"))
                    .note("subrosa answers it from the facts of the build, and keys the answer"),
                true => Diagnostic::warning("SR3008", format!("`{package}` reads `{question}`"))
                    .note("subrosa serves it from the facts of the build, and keys the file"),
            };
            Some(Record::Asked(Line {
                file: package,
                key: question,
                diagnostic,
            }))
        }
        _ => None,
    }
}

/// What an import read from a Cargo workspace, and the native files that it plans.
struct Planned {
    /// The root of the Cargo workspace.
    root: PathBuf,
    translation: import::Translation,
    /// Each member as Cargo lowers it, by directory.
    packages: Vec<(String, crate::engine::Value<project::Package>)>,
    /// The line of the export set of a dead import that the plan rolled back first (SR1029).
    recovered: Option<Diagnostic>,
}

/// Reads the Cargo workspace that holds the absolute `start` through the ledger of `engine`, and plans its native
/// files. A short `rev` that no git record gives resolves through the store of the machine keys of `set`. The state
/// directory of the workspace in that store comes before the first listing ([`query::state`]). The errors after the
/// recovery of a dead set start with its line.
async fn plan(
    runtime: &rt::Context,
    engine: &mut Engine,
    start: &Path,
    (env, set): (&Variables, &[(String, String)]),
) -> Result<Planned, Vec<Diagnostic>> {
    let root = cargo_root(runtime, engine, start).await?;
    let request = query::Request {
        start: &root,
        env,
        set,
        explain: false,
        counts: &Arc::default(),
        locked: false,
        held: None,
        worker: query::Worker::Never,
        verify_reuse: false,
    };
    // Recover an interrupted import before reading the files of the team.
    // The state directory, and a new store with it, comes before the first listing, so the lock of the acceptance sees
    // no change of another writer below the root (SR3007). A directory that cannot be made fails at the lock.
    let mut recovered = None;
    let mut machine = query::machine_of(runtime, &request).await?;
    if let Some(state) = machine.state(&root) {
        recovered = query::recover(runtime, root.clone(), state.clone()).await;
        if recovered.is_some() {
            *engine = Engine::new(runtime, env.clone());
        }
        drop(runtime.blocking(0, move || fs::create_dir_all(state)).await);
    }
    if let Some(store) = &machine.store {
        engine.share(store.clone());
    }
    machine.lend(engine, env);
    let day = import::review_day();
    let read = async {
        let (translation, packages) = import::plan(&mut At { runtime, engine }, &root, Vec::new(), Some(&day)).await?;
        if translation.unresolved.is_empty() {
            return Ok((translation, packages));
        }
        let revisions = query::revisions(runtime, &request, &translation.unresolved).await?;
        import::plan(&mut At { runtime, engine }, &root, revisions, Some(&day)).await
    };
    match read.await {
        Ok((translation, packages)) => Ok(Planned {
            root,
            translation,
            packages,
            recovered,
        }),
        Err(errors) => Err(recovered.into_iter().chain(errors).collect()),
    }
}

/// Compare each proposed package with its Cargo package. Check each attribute that names
/// `unused_crate_dependencies` and each path dependency that must lower from `root`.
async fn compare(
    runtime: &rt::Context,
    (engine, native): (&mut Engine, &mut Engine),
    loaded: &[crate::engine::Value<project::Package>],
    (dest, root): (&Path, &Path),
    (packages, translation_repeated, revisions, checked): Compared<'_>,
    report: &mut Vec<Line>,
) {
    for package in loaded {
        let dir = package.dir.to_string_lossy().replace('\\', "/");
        if let Some((_, cargo)) = packages.iter().find(|(member, _)| *member == dir) {
            let repeated = (translation_repeated.iter())
                .find(|(member, _)| *member == dir)
                .map_or(&[][..], |(_, names)| names);
            report.extend(import::compare(
                &dir,
                (package, &native.names().read()),
                (cargo, &engine.names().read()),
                (repeated, revisions),
                checked,
            ));
        }
        // subrosa owns `unused_crate_dependencies`. A crate attribute that names it leaves the lint to rustc for that crate,
        // so the check of the package stays unverified. A crate root that cannot be read is SR0012.
        for krate in &package.crates {
            let path = native.names().read().text(krate.path).to_owned();
            let shown = project::display(Path::new(&dir), &path);
            let key = (dest.join(&package.dir).join(path), krate.edition);
            let prelude = match native.get::<project::CratePrelude>(runtime, &key).await {
                Ok(prelude) => prelude,
                Err(errors) => {
                    report.extend(errors.into_iter().map(Line::from));
                    continue;
                }
            };
            for attribute in &prelude.0 {
                let message = format!(
                    "{shown}: `{attribute}` names `unused_crate_dependencies`, which subrosa checks once for each package"
                );
                report.push(Line {
                    file: shown.clone(),
                    key: attribute.clone(),
                    diagnostic: Diagnostic::warning("SR4018", message)
                        .help("remove the attribute, then set the level of the lint in `[lints]`"),
                });
            }
        }
        // The import names each member, so each path dependency is a dependency package that must lower.
        for dep in &package.deps {
            if let Target::External(requirement) = &dep.target
                && let Source::Path(path) = &requirement.source
                && let Err(errors) = engine
                    .get::<project::Dependency>(runtime, &(Arc::from(root), PathBuf::from(path)))
                    .await
            {
                let note = errors.first().map(|error| error.message.clone()).unwrap_or_default();
                let message = format!("dependency package `{path}` does not lower");
                report.push(Line {
                    file: path.clone(),
                    key: String::new(),
                    diagnostic: Diagnostic::error("SR3005", message).note(note),
                });
            }
        }
    }
}

/// What [`compare`] compares a package of the import with: the Cargo package of each member by its directory, the
/// dependencies that each member names again, the full revision of
/// each short `rev`, and the cfgs of the flags of rustc.
type Compared<'c> = (
    &'c [(String, crate::engine::Value<project::Package>)],
    &'c [(String, Vec<String>)],
    &'c [(String, String)],
    &'c [String],
);

/// Publish the validated manifests, locks, Cargo exports and accepted fixes as one journaled revision.
async fn publish(
    runtime: &rt::Context,
    (engine, native): (&mut Engine, &mut Engine),
    (dest, cargo, olds): (&Path, &[String], &[Option<Vec<u8>>]),
    (pending, export, state): (Vec<Edit>, Export, Option<PathBuf>),
    report: &mut Vec<Line>,
    choose: Option<fn(&[String]) -> bool>,
) -> Result<(Vec<String>, Vec<String>), Vec<Diagnostic>> {
    let removed = cargo.iter().any(|file| file == LEGACY);
    let failed =
        |path: &Path, error: &dyn std::fmt::Display| unwritten(format!("cannot write `{}`: {error}", path.display()));
    let fixable = |file: &str| import::recipe(file) || import::dependabot(file) || file == import::UPDATE_JOB;
    let files: Vec<_> = report
        .iter()
        .filter(|line| fixable(&line.file))
        .map(|line| line.file.as_str())
        .collect();
    let (mut edits, mut backs, mut paths) = over(export.files, (cargo, olds), dest);
    for edit in pending {
        let held = engine.read(runtime, &edit.path).await?;
        if held.as_deref().map(|bytes| &bytes[..]) != edit.bytes.as_deref() {
            backs.push(edit.back(held.map(|bytes| bytes.to_vec())));
            edits.push(edit);
        }
    }
    if let Some(choose) = choose {
        let mut fixes = Vec::new();
        let mut fix = |file: &str, old: Option<&[u8]>, next: Option<String>| {
            let edit = Edit {
                path: dest.join(file),
                base: old.map(B3::of),
                bytes: next.map(String::into_bytes),
            };
            fixes.push((file.to_owned(), edit.back(old.map(<[u8]>::to_vec)), edit));
        };
        for &file in &files {
            let Some(old) = engine.read(runtime, &dest.join(file)).await? else {
                continue;
            };
            if import::dependabot(file) {
                if let Some((job, remaining)) = crate::REVISION.and_then(|revision| import::schedule(&old, revision))
                    && engine.read(runtime, &dest.join(import::UPDATE_JOB)).await?.is_none()
                    && files.iter().filter(|file| import::dependabot(file)).count() == 1
                {
                    fix(import::UPDATE_JOB, None, Some(job));
                    fix(file, Some(&old), remaining);
                }
            } else if let Some(next) = import::fix_recipe(file, &old) {
                fix(file, Some(&old), Some(next));
            }
        }
        let names: Vec<_> = fixes.iter().map(|(file, ..)| file.clone()).collect();
        if !names.is_empty() && runtime.blocking(0, move || choose(&names)).await {
            for (file, back, edit) in fixes {
                paths.push(file);
                backs.push(back);
                edits.push(edit);
            }
        }
    }
    // The export holds `rust-toolchain.toml` only when the root names a channel, so its check comes now, after
    // the native set.
    let checked = paths
        .iter()
        .filter(|path| *path == "rust-toolchain.toml" || Path::new(path).ends_with(script::NAME) || fixable(path))
        .cloned()
        .chain(removed.then(|| LEGACY.to_owned()))
        .collect();
    super::export::confined(runtime, dest, checked).await?;
    for path in paths.iter().filter(|path| Path::new(path).ends_with(script::NAME)) {
        if engine.get::<PathKind>(runtime, &dest.join(path)).await?.is_some() {
            return Err(vec![
                Diagnostic::error("SR3014", format!("the file `{path}` already exists"))
                    .help("move the file before you run `sr import`"),
            ]);
        }
    }
    let changed = |path: &Path| {
        vec![unwritten(format!(
            "`{}` changed while subrosa imported the workspace, so nothing is written",
            path.display()
        ))]
    };
    let held = match query::accept(runtime, engine, state.clone()).await? {
        Ok(held) => held,
        Err(query::Refused::Changed(path)) => return Err(changed(&path)),
        Err(query::Refused::Locked(error)) => return Err(vec![failed(dest, &error)]),
    };
    if let Some(path) = native.drifted(runtime).await? {
        return Err(changed(&path));
    }
    let bytes = edits.iter().flat_map(|edit| &edit.bytes).map(Vec::len).sum();
    let root = dest.to_path_buf();
    let revision = runtime
        .blocking(bytes, move || {
            super::edit::Revision::write(&edits, (backs, &[]), (&root, state), None)
        })
        .await
        .map_err(|(path, error)| vec![failed(&path, &error)])?;
    revision.settle(runtime).await.map_err(|error| vec![error])?;
    drop(held);
    let lines: Vec<Line> = export
        .lines
        .into_iter()
        .filter(|line| !import::restated(line, report))
        .map(Line::from)
        .collect();
    report.extend(lines);
    let (fixed, exported): (Vec<_>, Vec<_>) = paths.iter().cloned().partition(|path| fixable(path));
    for line in report.iter_mut() {
        if line.diagnostic.code == "SR3011" && fixed.contains(&line.file) {
            line.diagnostic.help.clear();
            let applied = if import::dependabot(&line.file) {
                "the import moved the Cargo schedule to the pinned subrosa workflow"
            } else {
                "the import replaced each supported literal Cargo command in this file"
            };
            line.diagnostic.notes.push(applied.into());
        }
        let file = match line.file.as_str() {
            LEGACY if removed => "rust-toolchain.toml",
            file => file,
        };
        if paths.iter().any(|path| path == file)
            && let Some(note) = import::left(file, line)
        {
            line.diagnostic.notes.push(note);
        }
    }
    Ok((exported, fixed))
}

/// Validate the same plan in a private preview or in the original tree. Only publication writes files.
async fn write(
    runtime: &rt::Context,
    mut engine: Engine,
    planned: Planned,
    (dest, env, set): (&Path, &Variables, &[(String, String)]),
    choose: Option<fn(&[String]) -> bool>,
) -> Result<(Imported, Vec<Line>), Vec<Diagnostic>> {
    let Planned {
        root,
        translation,
        packages,
        ..
    } = planned;
    let import::CargoLocks {
        root: translated,
        independent: fuzz,
        revisions,
    } = translation.locks;
    let request = query::Request {
        start: dest,
        env,
        set,
        explain: false,
        counts: &Arc::default(),
        locked: false,
        held: None,
        worker: query::Worker::Never,
        verify_reuse: false,
    };
    let written: Vec<String> = (translation.files.iter())
        .map(|(dir, _)| project::display(Path::new(dir), crate::MANIFEST))
        .collect();
    let mut cargo: Vec<String> = (translation.files.iter())
        .map(|(dir, _)| project::display(Path::new(dir), "Cargo.toml"))
        .collect();
    cargo.extend(translated.as_ref().map(|_| "Cargo.lock".to_owned()));
    let fuzz_dir = translation.fuzz.as_deref().unwrap_or_default();
    cargo.extend(
        fuzz.as_ref()
            .map(|_| project::display(Path::new(fuzz_dir), "Cargo.lock")),
    );
    cargo.extend(translation.cargo);
    exports(runtime, &mut engine, &root, &cargo).await?;
    // Each Cargo file as the plan read it: the base of the edit that writes its export, and the old bytes of its
    // journal.
    let mut olds = Vec::with_capacity(cargo.len());
    for file in &cargo {
        olds.push(
            engine
                .read(runtime, &root.join(file))
                .await?
                .map(|bytes| bytes.to_vec()),
        );
    }
    let mut edits = Vec::new();
    let mut other = Vec::new();
    let manifest = dest.join(crate::MANIFEST);
    for ((_, text), file) in translation.files.into_iter().zip(&written) {
        let mut edit = new(dest.join(file), text);
        if let Some(held) = engine.read(runtime, &edit.path).await? {
            let plan = edit.bytes.as_deref().unwrap_or_default();
            // Only the solved graph can supply the exact duplicate allowances. Check those bytes below.
            if held[..] != *plan
                && !(edit.path == manifest
                    && held
                        .strip_prefix(plan)
                        .is_some_and(|suffix| suffix.starts_with(ALLOWED.as_bytes())))
            {
                other.push(format!("`{file}`"));
            }
            edit.base = Some(B3::of(&held));
        }
        edits.push(edit);
    }
    let existing = |found: &str| {
        vec![
            Diagnostic::error(
                "SR3001",
                "the workspace has a native manifest already, so nothing is written",
            )
            .note(format!("found {found}"))
            .help("run `sr export` to keep each `subrosa.toml` and each edit in it")
            .help("or remove each `subrosa.toml` to import again, which loses each edit in it"),
        ]
    };
    if !other.is_empty() {
        return Err(existing(&other.join(", ")));
    }
    let mut files = written.clone();
    files.push(crate::LOCK.to_owned());
    if translation.fuzz.is_some() {
        files.push(resolve::file(1, import::FUZZ));
    }
    files.extend(
        cargo
            .iter()
            .filter(|file| file.ends_with("Cargo.toml") || *file == "Cargo.lock")
            .cloned(),
    );
    super::export::confined(runtime, dest, files).await?;
    let manifests = edits.len();
    for (domain, lock) in [translated, fuzz].into_iter().enumerate() {
        if domain != 0 && translation.fuzz.is_none() {
            continue;
        }
        let path = dest.join(resolve::file(domain, import::FUZZ));
        if engine.get::<FileDigest>(runtime, &path).await?.is_some() {
            continue;
        }
        let lock = match (domain, translation.rustup.as_deref()) {
            (0, Some(sysroot)) => rustup_release(runtime, &mut engine, (sysroot, &packages), lock).await?,
            _ => lock,
        };
        if let Some(lock) = lock {
            edits.push(new(path, lock::write(&lock)));
        }
    }
    let mut machine = query::machine_of(runtime, &request).await?;
    let state = machine.state(dest);
    let mut native = Engine::new(runtime, env.clone());
    if let Some(store) = &machine.store {
        native.share(store.clone());
    }
    machine.lend(&mut native, env);
    native.lend(resolve::UpdateEdits::default());
    native.lend(crate::source::ImportReads::default());
    native.propose(runtime, &edits)?;
    edits.truncate(manifests);
    let found = project::find(runtime, &mut native, dest).await?;
    let (loaded, _) = project::load_in(runtime, &mut native, &found).await?;
    let packages_native: Vec<_> = loaded
        .packages
        .iter()
        .map(|encoded| encoded.decode())
        .collect::<Result<_, _>>()?;
    let mut report = translation.report;
    compare(
        runtime,
        (&mut engine, &mut native),
        &packages_native,
        (dest, &root),
        (&packages, &translation.repeated, &revisions, &translation.checked),
        &mut report,
    )
    .await;
    report.extend(hidden(runtime, (&mut engine, &native), &root, &packages_native).await);
    let mut locks = Vec::new();
    let mut resolved = Vec::new();
    let mut exported = Vec::new();
    let mut fixed = Vec::new();
    if !report.iter().any(|line| line.diagnostic.severity == Severity::Error) {
        native.lend(resolve::Report {
            now: resolve::instant(),
            jobs: machine.jobs,
            ..resolve::Report::default()
        });
        let prepare = async {
            let outline = native.get::<project::Load>(runtime, &found).await?;
            let mut drafts = Vec::new();
            let mut errors = Vec::new();
            for domain in 0..outline.domains.len() {
                match native
                    .get::<resolve::Replayed>(runtime, &(found.as_ref().clone(), domain))
                    .await
                {
                    Ok(lock) => drafts.push(lock),
                    Err(mut failed) => errors.append(&mut failed),
                }
            }
            if !errors.is_empty() {
                return Err(errors);
            }
            let policies = import::export_policy(
                &mut At {
                    runtime,
                    engine: &mut native,
                },
                &found,
                &outline.settings,
                import::PolicyAction::Write,
            )
            .await?;
            let export = super::export::rendered(&mut native, runtime, &found, policies).await?;
            // An allowance names buckets of every domain. Only common duplicates qualify for a global allowance.
            let mut duplicates = drafts.first().map_or_else(Vec::new, |lock| resolve::duplicates(lock));
            for draft in drafts.iter().skip(1) {
                let other = resolve::duplicates(draft);
                duplicates.retain(|entry| other.contains(entry));
            }
            if let Some(edit) = edits.iter_mut().find(|edit| edit.path == manifest) {
                allow(edit, &duplicates);
                if edit.base.is_some() && edit.base != edit.bytes.as_deref().map(B3::of) {
                    return Err(existing("`subrosa.toml`"));
                }
            }
            let mut report = native.reclaim::<resolve::Report>().unwrap_or_default();
            if drafts.len() == 1 {
                for lock in &mut report.resolved {
                    lock.warnings.retain(|line| line.code != "SR6004");
                }
            }
            let mut staged = native.reclaim::<resolve::UpdateEdits>().unwrap_or_default().0;
            for (domain, lock) in drafts.into_iter().enumerate() {
                let file = resolve::file(domain, &outline.domains[domain].name);
                let path = dest.join(&file);
                let mut edit = if duplicates.is_empty() {
                    let Some(at) = staged.iter().position(|edit| edit.path == path) else {
                        continue;
                    };
                    staged.swap_remove(at)
                } else {
                    let request = native
                        .get::<resolve::Request>(runtime, &(found.as_ref().clone(), domain))
                        .await?;
                    let mut allow = lock.options.allow.clone();
                    // These grants only acknowledge buckets of the validated solution. They cannot change its selection.
                    for (package, buckets) in &duplicates {
                        allow.push(resolve::allowance(&project::Allowance {
                            rule: "duplicates",
                            scope: project::Scope::Package(package.clone()),
                            buckets: buckets.clone(),
                            reason: "imported".to_owned(),
                            aliases: Vec::new(),
                            expires: None,
                        }));
                    }
                    new(path, resolve::unbound(&lock, &request, &native.names().read(), &allow)?)
                };
                edit.base = *engine.get::<FileDigest>(runtime, &edit.path).await?;
                if edit.base != edit.bytes.as_deref().map(B3::of) {
                    locks.push(file);
                    edits.push(edit);
                }
            }
            resolved = report.resolved;
            Ok::<_, Vec<Diagnostic>>(export)
        }
        .await;
        match prepare {
            Ok(export) if !export.lines.iter().any(|line| line.severity == Severity::Error) => {
                (exported, fixed) = publish(
                    runtime,
                    (&mut engine, &mut native),
                    (dest, &cargo, &olds),
                    (edits, export, state),
                    &mut report,
                    choose,
                )
                .await?;
            }
            Ok(export) => report.extend(export.lines.into_iter().map(Line::from)),
            Err(errors) => report.extend(errors.into_iter().map(Line::from)),
        }
    }
    let imported = Imported {
        root,
        written,
        locks,
        resolved,
        report: Vec::new(),
        cargo,
        exported,
        fixed,
    };
    Ok((imported, report))
}

/// The line of the hidden files of the workspace at `root` that `cargo package` takes for the packages of `loaded`, and
/// that `sr package` leaves out. `None` with no such file. A package whose files cannot be listed gives none, because
/// `sr package` stops with that error.
async fn hidden(
    runtime: &rt::Context,
    (engine, native): (&mut Engine, &Engine),
    root: &Path,
    loaded: &[crate::engine::Value<project::Package>],
) -> Option<Line> {
    /// The count of the paths that the line names.
    const NAMED: usize = 10;
    let manifest = engine.get::<RealPath>(runtime, &root.join("Cargo.toml")).await.ok()?;
    let root = manifest.as_deref()?.parent()?;
    let mut paths = Vec::new();
    for package in loaded.iter().filter(|package| package.include.is_empty()) {
        if package.publish.as_ref().is_some_and(Vec::is_empty) {
            continue;
        }
        let name = native.names().read().text(package.name).to_owned();
        let place = (name.as_str(), root, package.dir.as_path());
        let found = crate::source::hidden(&mut At { runtime, engine }, place, &package.exclude).await;
        paths.extend((found.into_iter().flatten()).map(|path| format!("`{}`", project::display(&package.dir, &path))));
    }
    let rest = paths.len().saturating_sub(NAMED);
    paths.truncate(NAMED);
    if rest > 0 {
        paths.push(format!("and {rest} more"));
    }
    (!paths.is_empty()).then(|| Line {
        file: "Cargo.toml".to_owned(),
        key: "hidden files".to_owned(),
        diagnostic: Diagnostic::warning(
            "SR3004",
            format!(
                "`sr package` leaves out hidden files that `cargo package` packs: {}",
                paths.join(", ")
            ),
        )
        .help("name each one that the package needs in `include`, or in `readme` or `license-file`"),
    })
}

/// SR3001 when a file of `cargo`, the Cargo files of the workspace at `root` that the import read, is the export of a
/// native project: its first line is the header of the export, also with a CRLF ending. Such a file is no Cargo input.
async fn exports(
    runtime: &rt::Context,
    engine: &mut Engine,
    root: &Path,
    cargo: &[String],
) -> Result<(), Vec<Diagnostic>> {
    let header = HEADER.trim_end().as_bytes();
    let mut found = Vec::new();
    for file in cargo {
        let read = engine.read(runtime, &root.join(file)).await?;
        let rest = read.as_deref().and_then(|bytes| bytes.strip_prefix(header));
        if rest.is_some_and(|rest| rest.starts_with(b"\n") || rest.starts_with(b"\r\n")) {
            found.push(format!("`{file}`"));
        }
    }
    if found.is_empty() {
        return Ok(());
    }
    let found = format!("found {}", found.join(", "));
    let error = match engine
        .get::<PathKind>(runtime, &root.join(crate::MANIFEST))
        .await?
        .is_some()
    {
        true => Diagnostic::error(
            "SR3001",
            "the workspace has a native manifest already, so nothing is written",
        )
        .note("the Cargo files are the export of `subrosa.toml`")
        .note(found)
        .help("edit `subrosa.toml`, then run `sr export`"),
        false => Diagnostic::error(
            "SR3001",
            "the Cargo files are the export of a native manifest, so nothing is written",
        )
        .note(format!("{found}, and no `subrosa.toml` at the root"))
        .help("restore the Cargo files of the project, for example from git, or restore `subrosa.toml`"),
    };
    Err(vec![error])
}

/// The edits in `dest` that write each file of `export` at the path of a Cargo file of `cargo`, on the base of its
/// bytes in `olds`, the back edit of each, and the path of each such file. A legacy `rust-toolchain` goes, and
/// `rust-toolchain.toml` takes its place. A generated build script must be new.
fn over(
    export: Vec<(String, String)>,
    (cargo, olds): (&[String], &[Option<Vec<u8>>]),
    dest: &Path,
) -> (Vec<Edit>, Vec<Edit>, Vec<String>) {
    let read = |path: &str| (cargo.iter().position(|file| file == path)).map(|at| olds[at].as_ref());
    let (mut edits, mut backs, mut paths) = (Vec::new(), Vec::new(), Vec::new());
    let mut push = |edit: Edit, old: Option<&Vec<u8>>| {
        if edit.bytes.as_ref() != old {
            backs.push(edit.back(old.cloned()));
            edits.push(edit);
        }
    };
    for (path, text) in export {
        let legacy = read(LEGACY).flatten().filter(|_| path == "rust-toolchain.toml");
        let old = match (read(&path), legacy) {
            (Some(old), _) => old,
            (None, Some(_)) => None,
            (None, None) if Path::new(&path).ends_with(script::NAME) => None,
            (None, None) => continue,
        };
        if let Some(legacy) = legacy {
            let edit = Edit {
                path: dest.join(LEGACY),
                base: Some(B3::of(legacy)),
                bytes: None,
            };
            push(edit, Some(legacy));
        }
        let edit = Edit {
            path: dest.join(&path),
            base: old.map(|old| B3::of(old)),
            bytes: Some(text.into_bytes()),
        };
        push(edit, old);
        paths.push(path);
    }
    (edits, backs, paths)
}

/// The edit that writes the new file `path` with `text`.
fn new(path: PathBuf, text: String) -> Edit {
    Edit {
        path,
        base: None,
        bytes: Some(text.into_bytes()),
    }
}

/// SR3007: the import cannot write its files, for the reason `message`.
fn unwritten(message: String) -> Diagnostic {
    Diagnostic::error("SR3007", message).help("run `sr import` again")
}

/// Acknowledge the duplicate packages that every domain selected.
fn allow(edit: &mut Edit, duplicates: &[(String, Vec<Bucket>)]) {
    let Some(bytes) = &mut edit.bytes else { return };
    for (package, buckets) in duplicates {
        bytes.extend_from_slice(
            format!(
                "{ALLOWED}package = {}\nbuckets = {}\nreason = \"imported\"\n",
                toml::quote(package),
                toml::string_array(buckets.iter().map(ToString::to_string))
            )
            .as_bytes(),
        );
    }
}

/// The header of each entry that [`allow`] appends.
const ALLOWED: &str = "\n[[policy.allow.duplicates]]\n";

/// The translation of `Cargo.lock`, `translated`, with the record of the build toolchain at `sysroot`, the sysroot that
/// rustup selects for Cargo at the root (owner, 2026-12-01). So the import keeps the compiler that Cargo used, and a
/// first build needs no other toolchain. Only the release of [`import::rustup_stable`] serves, and only when `translated` holds
/// no record. Otherwise `translated` stays, and the lock records the newest stable release.
///
/// # Errors
///
/// The errors of the read of the channel manifest of the release.
async fn rustup_release(
    runtime: &rt::Context,
    engine: &mut Engine,
    (sysroot, packages): (&Path, &[(String, crate::engine::Value<project::Package>)]),
    translated: Option<lock::Lock>,
) -> Result<Option<lock::Lock>, Vec<Diagnostic>> {
    if translated.as_ref().is_some_and(|lock| lock.build.is_some()) {
        return Ok(translated);
    }
    let Some(release) = import::rustup_stable(&mut At { runtime, engine }, (sysroot, packages)).await? else {
        return Ok(translated);
    };
    let Some(record) = (*engine.get::<resolve::Stable>(runtime, &release.to_string()).await?).clone() else {
        return Ok(translated);
    };
    let mut lock = translated.unwrap_or_default();
    lock.build = Some(Box::new(record));
    Ok(Some(lock))
}

/// The root of the Cargo workspace that holds `start` ([`project::CargoRoot`]). Each read joins the ledger of `engine`.
///
/// # Errors
///
/// SR1001 with no `Cargo.toml` in `start` or above it.
async fn cargo_root(runtime: &rt::Context, engine: &mut Engine, start: &Path) -> Result<PathBuf, Vec<Diagnostic>> {
    let found = engine.get::<project::CargoRoot>(runtime, &start.to_path_buf()).await?;
    (*found).clone().map(|(root, _)| root).ok_or_else(|| {
        vec![Diagnostic::error(
            "SR1001",
            format!("no `Cargo.toml` in `{}` or any parent directory", start.display()),
        )]
    })
}

#[cfg(test)]
mod tests;
