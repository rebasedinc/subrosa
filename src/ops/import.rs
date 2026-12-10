//! `sr import`, for the library and the CLI. It writes `subrosa.toml` beside each `Cargo.toml` of
//! the Cargo workspace that holds the start directory, and translates its `Cargo.lock` into `subrosa.lock`. Then it loads
//! the native project, checks each package against the Cargo lowering of its manifest, and locks the project.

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
        inputs::{FileDigest, PathKind, Variables},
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
    view::cargo::export::{Export, HEADER},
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
    /// Each file of the export that the import wrote at the path of a Cargo file that it read, in path order.
    pub exported: Vec<String>,
    /// Each file that the import updated with the consent of the caller.
    pub fixed: Vec<String>,
}

/// Imports the Cargo workspace that holds `start`, and locks it with the machine keys of `set`. The errors of the lock
/// join the report, and a lock that cannot complete leaves the translated `Cargo.lock`.
///
/// Each `subrosa.toml` and the translated `subrosa.lock` are one set of new files, which the workspace lock covers. A `subrosa.toml`
/// that holds the bytes of the plan counts as written, so an import that a kill cut short completes when it runs again.
/// After the lock, the import writes the export over each Cargo file that it read, on the base of its read, and the
/// lines of the export join the report.
///
/// # Errors
///
/// SR3001 when a `subrosa.toml` holds other bytes, or when a Cargo file is an export, and its note names each such file.
/// SR3007 when a file that the import read changed before the write, or when a write fails. Both write nothing. SR1001
/// and SR1003 for a Cargo manifest that cannot be read, and SR6007 for a `Cargo.lock`. The errors of a verification
/// load that fails: the import first
/// removes each file of the set that holds the bytes of the plan.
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
/// Cargo translation again if an unlocked trial moved a package version. The reads join the ledger of
/// `engine`. Gives the report of the import, and whether the trial wrote a file, after which a new revision of `engine`
/// reads them.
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
    let written = native.join(project::TRIAL_STAMP);
    let held = engine.read(runtime, &written).await?;
    let held = held.as_deref().map_or(&[][..], |held| &held[..]);
    if !locked && held == stamp.as_bytes() {
        return Ok((lowering.report.clone(), false));
    }
    let last: FastSet<&str> = std::str::from_utf8(held).unwrap_or_default().lines().collect();
    let mut files = Vec::new();
    for (index, ((path, text), line)) in lowering.files.iter().zip(stamp.lines()).enumerate() {
        let target = native.join(path);
        if last.contains(line) {
            if !locked || !path.ends_with(".lock") {
                continue;
            }
            if let Some(bytes) = engine.read(runtime, &target).await?
                && resolve::keeps_cargo_lock(path, text.as_bytes(), &bytes)?
            {
                continue;
            }
        }
        files.push((target, index));
    }
    if files.is_empty() && held == stamp.as_bytes() {
        return Ok((lowering.report.clone(), false));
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
        .blocking(size, move || -> io::Result<()> {
            // A manifest that the lowering does not give, such as one of a skeleton, goes. Each lock stays.
            let mut dirs = vec![dir.clone()];
            while let Some(next) = dirs.pop() {
                let entries = match fs::read_dir(&next) {
                    Err(error) if next == dir && error.kind() == io::ErrorKind::NotFound => continue,
                    entries => entries?,
                };
                for entry in entries {
                    let entry = entry?;
                    let (path, name) = (entry.path(), entry.file_name());
                    if entry.file_type()?.is_dir() {
                        dirs.push(path);
                    } else if [crate::MANIFEST, project::TRIAL_RUSTUP]
                        .map(OsStr::new)
                        .contains(&&*name)
                        && !given.contains(&path)
                    {
                        fs::remove_file(&path)?;
                    }
                }
            }
            let files = files
                .iter()
                .map(|(path, index)| (path, lowering.files[*index].1.as_bytes()));
            for (path, bytes) in files.chain([(&written, stamp.as_bytes())]) {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir)?;
                }
                fs::write(path, bytes)?;
            }
            Ok(())
        })
        .await
        .map_err(|error| {
            vec![unwritten(format!(
                "cannot write the native files of the trial: {error}"
            ))]
        })?;
    Ok((report, true))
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
        .map(|dir| Private(dir.join("import")))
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

/// The private directory of a check. It goes at the end of the check, and also when an interrupt drops
/// the check.
struct Private(PathBuf);

impl Private {
    /// Removes the directory now. Gives its path and the error of a removal that leaves a file.
    fn remove(mut self) -> Option<(PathBuf, io::Error)> {
        let dir = std::mem::take(&mut self.0);
        match crate::sys::fs::remove_protected(&dir) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Some((dir, error)),
            _ => None,
        }
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            // The private copy has no readers after the import. Drop has no caller for a cleanup error.
            drop(crate::sys::fs::remove_protected(&self.0));
        }
    }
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
    let token = runtime.tokens().acquire().await.map_err(failed)?;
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
        let mut stderr = Vec::new();
        drop((ran.stderr.reader()).and_then(|reader| reader.take(4096).read_to_end(&mut stderr)));
        let ended = ran.status.ended(None);
        let crashed = Diagnostic::error(
            "SR9001",
            format!("`sr {command}` failed in the copy with no error: {ended}"),
        );
        let crashed = match String::from_utf8_lossy(&stderr).trim_end() {
            "" => crashed,
            head => crashed.note(format!("its standard error begins:\n{head}")),
        };
        diagnostics.push(crashed.help("report this bug in subrosa"));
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
                let start = reader.offset();
                reader.skip_value().ok()?;
                let bytes = line.get(start..reader.offset())?.trim_ascii_start();
                let bytes = bytes.strip_prefix(b":")?.trim_ascii_start();
                if let Some(rustc::Message::Diagnostic(reported)) = rustc::message(bytes) {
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
    /// The translation of `Cargo.lock`, if any, and whether a `subrosa.lock` exists, which the import keeps.
    translated: (Option<lock::Lock>, bool),
    /// The same for the lock of the domain `fuzz`.
    fuzz: (Option<lock::Lock>, bool),
    /// The full revision of each short `rev` of the manifests, by its URL.
    revisions: Vec<(String, String)>,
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
    };
    // The export set of an import that a kill cut short goes back first, so the plan reads the Cargo files of the team.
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
    let read = async {
        let (cargo_lock, kept) = translated(runtime, engine, (&root, &root.join(crate::LOCK))).await?;
        let mut revisions = import::git_revisions(cargo_lock.as_ref());
        let (mut translation, mut packages) = import::plan(&mut At { runtime, engine }, &root, &revisions).await?;
        // The `Cargo.lock` of the member of the domain `fuzz` becomes the lock of that domain, and its git records give
        // full revisions too.
        let fuzz = match &translation.fuzz {
            Some(dir) => {
                let native = root.join(resolve::file(1, import::FUZZ));
                translated(runtime, engine, (&root.join(dir), &native)).await?
            }
            None => (None, false),
        };
        revisions.extend(import::git_revisions(fuzz.0.as_ref()));
        // A resolve gives each short `rev` that no git record gives, once, and the engine keeps each manifest that it
        // read. The plan runs again when a lock or a resolve gave one.
        let rest: Vec<(String, String)> = (translation.unresolved.iter())
            .filter(|(url, rev)| import::full(&revisions, url, rev).is_none())
            .cloned()
            .collect();
        if !rest.is_empty() {
            revisions.extend(query::revisions(runtime, &request, &rest).await?);
        }
        if !translation.unresolved.is_empty() {
            (translation, packages) = import::plan(&mut At { runtime, engine }, &root, &revisions).await?;
        }
        let cargo_lock = match (translation.rustup.as_deref(), kept) {
            (Some(sysroot), false) => rustup_release(runtime, engine, (sysroot, &packages), cargo_lock).await?,
            _ => cargo_lock,
        };
        Ok::<_, Vec<Diagnostic>>(((cargo_lock, kept), fuzz, revisions, translation, packages))
    };
    match read.await {
        Ok((translated, fuzz, revisions, translation, packages)) => Ok(Planned {
            root,
            translated,
            fuzz,
            revisions,
            translation,
            packages,
            recovered,
        }),
        Err(errors) => Err(recovered.into_iter().chain(errors).collect()),
    }
}

/// Checks each package of `loaded`, the workspace at `dest` that the import wrote, which the engine `native` loaded:
/// against its Cargo package of `compared`, which `engine` read, for each attribute that names
/// `unused_crate_dependencies`, and for each path dependency that must lower from `root`.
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
            let key = dest.join(&package.dir).join(path);
            let attributes = match native.get::<project::OwnedLint>(runtime, &key).await {
                Ok(attributes) => attributes,
                Err(errors) => {
                    report.extend(errors.into_iter().map(Line::from));
                    continue;
                }
            };
            for attribute in attributes.iter() {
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

/// Locks the import of `request`, unless its report has an error, and gives what each lock moved. Each duplicate of
/// the solution becomes an entry of the root manifest, the edit of `manifest` among `edits` and `adopted`, whose bytes
/// `root_held` holds when a kill cut an earlier import short. Then the project locks again.
async fn locked(
    runtime: &rt::Context,
    request: &query::Request<'_>,
    (edits, adopted, manifest): (&[Edit], &[Edit], &Path),
    (mut root_held, state): (Option<Vec<u8>>, Option<PathBuf>),
    report: &mut Vec<Line>,
) -> Vec<resolve::Resolved> {
    // An import whose report has an error is not done, so it does not lock.
    let mut resolved = Vec::new();
    if !report.iter().any(|line| line.diagnostic.severity == Severity::Error) {
        let answer = query::lock(runtime, request).await;
        report.extend(answer.warnings.into_iter().map(Line::from));
        match answer.result {
            Ok(locked) => {
                resolved = locked.report.resolved;
                // The policy is an input of the lock, so the project locks again, which moves nothing. A root
                // manifest that holds the entries already, from an import that a kill cut short, stays.
                let duplicates = (locked.locks.first()).map_or_else(Vec::new, |(_, lock)| resolve::duplicates(lock));
                let root_edit = edits.iter().chain(adopted).find(|edit| edit.path == manifest);
                let edit = root_edit.map(|edit| allow(edit, &duplicates, root_held.take()));
                if let Some(edit) = edit.filter(|edit| edit.base != edit.bytes.as_deref().map(B3::of)) {
                    let state = state.clone();
                    let appended = runtime
                        .blocking(edit.bytes.as_ref().map_or(0, Vec::len), move || {
                            let applied = crate::sys::fs::apply(std::slice::from_ref(&edit), state.as_deref());
                            let path = edit.path.display();
                            applied.map_err(|(_, error)| unwritten(format!("cannot write `{path}`: {error}")))
                        })
                        .await;
                    if let Err(error) = appended {
                        report.push(Line::from(error));
                    } else {
                        let again = query::lock(runtime, request).await;
                        report.extend(again.warnings.into_iter().map(Line::from));
                        match again.result {
                            Ok(_) => (resolved.iter_mut())
                                .for_each(|written| written.warnings.retain(|line| line.code != "SR6004")),
                            Err(errors) => report.extend(errors.into_iter().map(Line::from)),
                        }
                    }
                }
            }
            Err(errors) => report.extend(errors.into_iter().map(Line::from)),
        }
    }
    resolved
}

/// Writes the export of the locked import of `request` at `dest` over each Cargo file of `cargo`, whose bytes the plan
/// read are `olds`: one revision of the pending edit, with its journal in `state`, in the session of the render, while
/// each input of the render holds. `removed` holds when the import removes the legacy toolchain file. Gives each path
/// that the export wrote, and none when the report has an error.
async fn export(
    runtime: &rt::Context,
    request: &query::Request<'_>,
    (dest, cargo, olds): (&Path, &[String], &[Option<Vec<u8>>]),
    (removed, state): (bool, Option<PathBuf>),
    report: &mut Vec<Line>,
    choose: Option<fn(&[String]) -> bool>,
) -> (Vec<String>, Vec<String>) {
    let mut exported = Vec::new();
    let mut fixed = Vec::new();
    if !report.iter().any(|line| line.diagnostic.severity == Severity::Error) {
        let unwritten = |message: String| {
            Diagnostic::error("SR3007", message)
                .note("the native files hold the import, and each Cargo file keeps its bytes")
                .help("run `sr export`, or remove each `subrosa.toml` and run `sr import` again")
        };
        let failed = |path: &Path, error: &dyn std::fmt::Display| {
            unwritten(format!("cannot write the export over `{}`: {error}", path.display()))
        };
        let fixable = |file: &str| import::recipe(file) || import::dependabot(file) || file == import::UPDATE_JOB;
        let files: Vec<_> = report
            .iter()
            .filter(|line| fixable(&line.file))
            .map(|line| line.file.as_str())
            .collect();
        let write = async |session: &mut query::Session, export: Export| -> Result<Written, Vec<Diagnostic>> {
            let (mut edits, mut backs, mut paths) = over(export.files, (cargo, olds), dest);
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
                    let Some(old) = session.engine.read(runtime, &dest.join(file)).await? else {
                        continue;
                    };
                    if import::dependabot(file) {
                        if let Some((job, remaining)) =
                            crate::REVISION.and_then(|revision| import::schedule(&old, revision))
                            && session
                                .engine
                                .read(runtime, &dest.join(import::UPDATE_JOB))
                                .await?
                                .is_none()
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
                .filter(|path| *path == "rust-toolchain.toml" || fixable(path))
                .cloned()
                .chain(removed.then(|| LEGACY.to_owned()))
                .collect();
            let way = "replace the link with the file that it names, then run `sr export`";
            let stopped = |mut error: Diagnostic| {
                error.help = vec![way.to_owned()];
                error.note("the native files hold the import, and each Cargo file keeps its bytes")
            };
            (super::export::confined(runtime, dest, checked).await)
                .map_err(|errors| errors.into_iter().map(stopped).collect::<Vec<_>>())?;
            for edit in &edits {
                session.engine.wrote(&edit.path)?;
            }
            let held = match query::accept(runtime, &mut session.engine, state.clone()).await? {
                Ok(held) => held,
                Err(query::Refused::Changed(path)) => {
                    let message = format!(
                        "`{}` changed while subrosa imported the workspace, so the import writes no export",
                        path.display()
                    );
                    return Ok((export.lines, paths, Some(unwritten(message))));
                }
                Err(query::Refused::Locked(error)) => {
                    let path = edits.first().map_or(dest, |edit| &edit.path);
                    return Ok((export.lines, paths, Some(failed(path, &error))));
                }
            };
            let bytes = edits.iter().flat_map(|edit| &edit.bytes).map(Vec::len).sum();
            let (root, journals) = (dest.to_path_buf(), state.clone());
            let written = runtime
                .blocking(bytes, move || {
                    let _held = held;
                    super::edit::Revision::write(&edits, (backs, &[]), (&root, journals), None)
                })
                .await;
            match written {
                Ok(revision) => Ok((export.lines, paths, revision.settle(runtime).await.err())),
                // The journal comes first, in the state directory of the workspace.
                Err((path, error)) if state.as_deref().is_some_and(|state| path.starts_with(state)) => {
                    let message = format!(
                        "cannot write the journal of the export in `{}`: {error}",
                        path.display()
                    );
                    Ok((export.lines, paths, Some(unwritten(message))))
                }
                Err((path, error)) => Ok((export.lines, paths, Some(failed(&path, &error)))),
            }
        };
        let answer = super::export::render(runtime, request, write).await;
        report.extend(answer.warnings.into_iter().map(Line::from));
        let mut targets = Vec::new();
        match answer.result {
            Ok((lines, paths, refused)) => {
                let lines: Vec<Line> = (lines.into_iter())
                    .filter(|line| !import::restated(line, report))
                    .map(Line::from)
                    .collect();
                report.extend(lines);
                if refused.is_none() {
                    (fixed, exported) = paths.iter().cloned().partition(|path| fixable(path));
                }
                report.extend(refused.map(Line::from));
                targets = paths;
            }
            Err(errors) => report.extend(errors.into_iter().map(Line::from)),
        }
        // Each key that the export holds no form of leaves the project with the file that the export writes over. The
        // help of a failed write names `sr export`, so the line says it then too.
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
            if targets.iter().any(|path| path == file)
                && let Some(note) = import::left(file, line)
            {
                line.diagnostic.notes.push(note);
            }
        }
    }
    (exported, fixed)
}

/// Writes the files of `planned` into the directory `dest`, which holds the workspace of `planned.root`. Then it loads
/// and locks the workspace at `dest` with the machine keys of `set`. `engine` holds each read of the plan, which it
/// checks again before the write. Gives the import with no report, and the lines of its report, which the caller
/// orders ([`import::ordered`]) once each line has joined it.
async fn write(
    runtime: &rt::Context,
    mut engine: Engine,
    planned: Planned,
    (dest, env, set): (&Path, &Variables, &[(String, String)]),
    choose: Option<fn(&[String]) -> bool>,
) -> Result<(Imported, Vec<Line>), Vec<Diagnostic>> {
    let Planned {
        root,
        translated: (translated, kept),
        fuzz: (fuzz, fuzz_kept),
        revisions,
        translation,
        packages,
        ..
    } = planned;
    let request = query::Request {
        start: dest,
        env,
        set,
        explain: false,
        counts: &Arc::default(),
        locked: false,
        held: None,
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
    let planned: Vec<Edit> = (translation.files.into_iter().zip(&written))
        .map(|((_, text), path)| new(dest.join(path), text))
        .collect();
    // A `subrosa.toml` that holds the bytes of the plan is written already: a kill cut an earlier import short. The
    // bytes of the plan of the root manifest also hold the entries that the import appends after its first lock
    // ([`allow`]).
    let manifest = dest.join(crate::MANIFEST);
    let root_manifest = manifest.clone();
    let (mut edits, adopted, other, root_held) = runtime
        .blocking(0, move || {
            let (mut edits, mut adopted, mut other, mut root) = (Vec::new(), Vec::new(), Vec::new(), None);
            for (index, edit) in planned.into_iter().enumerate() {
                let plan = edit.bytes.as_deref().unwrap_or_default();
                match fs::symlink_metadata(&edit.path) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => edits.push(edit),
                    _ => match fs::read(&edit.path) {
                        Ok(held) if held == plan => adopted.push(edit),
                        Ok(held) if edit.path == root_manifest && held.strip_prefix(plan).is_some_and(appended) => {
                            root = Some(held);
                            adopted.push(edit);
                        }
                        _ => other.push(index),
                    },
                }
            }
            (edits, adopted, other, root)
        })
        .await;
    if !other.is_empty() {
        let found: Vec<String> = other.iter().map(|&index| format!("`{}`", written[index])).collect();
        return Err(vec![
            Diagnostic::error(
                "SR3001",
                "the workspace has a native manifest already, so nothing is written",
            )
            .note(format!("found {}", found.join(", ")))
            .help("run `sr export` to keep each `subrosa.toml` and each edit in it")
            .help("or remove each `subrosa.toml` to import again, which loses each edit in it"),
        ]);
    }
    // No file that the import writes is a link or below a link. The export holds `rust-toolchain.toml` only when the
    // root names a channel, so the check of the toolchain files waits for the render.
    let mut files: Vec<String> = written.iter().cloned().chain([crate::LOCK.to_owned()]).collect();
    files.extend(
        (cargo.iter())
            .filter(|file| file.ends_with("Cargo.toml") || *file == "Cargo.lock")
            .cloned(),
    );
    super::export::confined(runtime, &root, files).await?;
    // `Cargo.lock` becomes `subrosa.lock`, as each `Cargo.toml` becomes a `subrosa.toml`, so no resolve reads a Cargo file.
    let mut locks = Vec::new();
    let native = [
        (translated, kept, crate::LOCK.to_owned()),
        (fuzz, fuzz_kept, resolve::file(1, import::FUZZ)),
    ];
    for (translated, _, file) in native.into_iter().filter(|(_, kept, _)| !kept) {
        if let Some(translated) = translated {
            edits.push(new(dest.join(&file), lock::write(&translated)));
            locks.push(file);
        }
    }
    let state = query::state(runtime, &request, dest).await?;
    let held = match query::accept(runtime, &mut engine, state.clone()).await? {
        Ok(held) => held,
        Err(query::Refused::Changed(path)) => {
            let path = path.display();
            return Err(vec![unwritten(format!(
                "`{path}` changed while subrosa imported the workspace, so nothing is written"
            ))]);
        }
        Err(query::Refused::Locked(error)) => {
            let path = edits
                .first()
                .map(|edit| edit.path.display().to_string())
                .unwrap_or_default();
            return Err(vec![unwritten(format!("cannot write `{path}`: {error}"))]);
        }
    };
    let bytes = edits.iter().flat_map(|edit| &edit.bytes).map(Vec::len).sum();
    let (edits, applied) = runtime
        .blocking(bytes, move || {
            let applied = crate::sys::fs::apply(&edits, None);
            drop(held);
            (edits, applied)
        })
        .await;
    if let Err((index, error)) = applied {
        let path = edits[index].path.display();
        return Err(vec![unwritten(format!("cannot write `{path}`: {error}"))]);
    }
    let mut report = translation.report;
    let translation_repeated = translation.repeated;
    let checked = translation.checked;
    // A new engine sees the manifests just written: the first one listed each directory before.
    let mut native = Engine::new(runtime, env.clone());
    let loaded = async {
        let found = project::find(runtime, &mut native, dest).await?;
        let (loaded, _) = project::load_in(runtime, &mut native, &found).await?;
        loaded.packages.iter().map(|encoded| encoded.decode()).collect()
    }
    .await;
    // A load that fails removes each file that this run wrote, so a later import can run. A `subrosa.toml` that holds
    // the bytes of the plan stays: it can be a file of the repository, which this run did not write.
    let loaded: Vec<_> = match loaded {
        Ok(loaded) => loaded,
        Err(mut errors) => {
            let withdrawn = runtime.blocking(0, move || crate::sys::fs::withdraw(&edits)).await;
            errors.extend(
                withdrawn
                    .err()
                    .map(|error| unwritten(format!("cannot remove a file of the import: {error}"))),
            );
            return Err(errors);
        }
    };
    let compared = (&packages[..], &translation_repeated[..], &revisions[..], &checked[..]);
    compare(
        runtime,
        (&mut engine, &mut native),
        &loaded,
        (dest, &root),
        compared,
        &mut report,
    )
    .await;
    let resolved = locked(
        runtime,
        &request,
        (&edits, &adopted, &manifest),
        (root_held, state.clone()),
        &mut report,
    )
    .await;
    for written in &resolved {
        if !locks.contains(&written.file) {
            locks.push(written.file.clone());
        }
    }
    let removed = cargo.iter().any(|file| file == LEGACY);
    let (exported, fixed) = export(
        runtime,
        &request,
        (dest, &cargo, &olds),
        (removed, state),
        &mut report,
        choose,
    )
    .await;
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

/// What the write of the export gives the report: the lines of the export, the path of each file that it writes over,
/// and the SR3007 of a write that fails, which writes nothing.
type Written = (Vec<Diagnostic>, Vec<String>, Option<Diagnostic>);

/// The edits in `dest` that write each file of `export` at the path of a Cargo file of `cargo`, on the base of its
/// bytes in `olds`, the back edit of each, and the path of each such file. A legacy `rust-toolchain` goes, and
/// `rust-toolchain.toml` takes its place.
fn over(
    export: Vec<(String, String)>,
    (cargo, olds): (&[String], &[Option<Vec<u8>>]),
    dest: &Path,
) -> (Vec<Edit>, Vec<Edit>, Vec<String>) {
    let read = |path: &str| (cargo.iter().position(|file| file == path)).map(|at| olds[at].as_ref());
    let (mut edits, mut backs, mut paths) = (Vec::new(), Vec::new(), Vec::new());
    let mut push = |edit: Edit, old: Option<&Vec<u8>>| {
        backs.push(edit.back(old.cloned()));
        edits.push(edit);
    };
    for (path, text) in export {
        let legacy = read(LEGACY).flatten().filter(|_| path == "rust-toolchain.toml");
        let old = match (read(&path), legacy) {
            (Some(old), _) => old,
            (None, Some(_)) => None,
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

/// The edit of the root manifest of the plan `edit` that allows each package and bucket of `duplicates`:
/// an entry of `[policy.allow] duplicates` with the reason `imported` for each. Its base is `held`, the bytes of the
/// root manifest when they are not those of the plan, else the plan.
fn allow(edit: &Edit, duplicates: &[(String, Vec<Bucket>)], held: Option<Vec<u8>>) -> Edit {
    let mut bytes = edit.bytes.clone().unwrap_or_default();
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
    Edit {
        path: edit.path.clone(),
        base: held.as_deref().or(edit.bytes.as_deref()).map(B3::of),
        bytes: Some(bytes),
    }
}

/// The header of each entry that [`allow`] appends.
const ALLOWED: &str = "\n[[policy.allow.duplicates]]\n";

/// Whether `rest`, the bytes of a root manifest after those of the plan, holds only entries that [`allow`] appends.
fn appended(rest: &[u8]) -> bool {
    let Ok(rest) = std::str::from_utf8(rest) else {
        return false;
    };
    let mut entries = rest.split(ALLOWED);
    entries.next() == Some("")
        && entries.all(|entry| {
            let lines: Vec<&str> = entry.lines().collect();
            entry.ends_with('\n')
                && matches!(lines[..], [package, buckets, "reason = \"imported\""]
                    if package.starts_with("package = ") && buckets.starts_with("buckets = ["))
        })
}

/// Translates the `Cargo.lock` in `dir`, or returns `None` if absent. Also reports
/// whether the native lock `native` exists, which must remain unchanged. Each read joins the ledger of `engine`. SR0012
/// for a `Cargo.lock` that is not a file, and SR6007 for one that does not read.
async fn translated(
    runtime: &rt::Context,
    engine: &mut Engine,
    (dir, native): (&Path, &Path),
) -> Result<(Option<lock::Lock>, bool), Vec<Diagnostic>> {
    let kept = engine
        .get::<FileDigest>(runtime, &native.to_path_buf())
        .await?
        .is_some();
    let translated = import::cargo_lock(&mut At { runtime, engine }, dir).await?;
    Ok((translated, kept))
}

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
