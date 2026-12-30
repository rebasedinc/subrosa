//! `sr export`: the Cargo files of a native project, written from its native files, and the check of
//! the `export` obligation, which compares each Cargo file that git tracks with its export.

use super::query::{Answer, Request, Session};
use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{
        At, Cx, Engine, Failure, Query,
        inputs::{FileDigest, PathKind},
    },
    format::state::{Decoder, Persist, Writer},
    model::hash::FastSet,
    project::{self, Load, Root, import::PolicyAction},
    resolve::Replayed,
    sys::{
        fs::{Edit, slashed},
        rt,
    },
    vcs,
    view::{self, cargo::export as form},
};
use std::path::Path;

/// The legacy toolchain file of rustup, which rustup reads in place of `rust-toolchain.toml`. The export writes no such
/// file and removes none.
pub const LEGACY: &str = "rust-toolchain";

/// Why the export takes no key of the root manifest from `--set`.
const OVERRIDDEN: &str = "an export holds only the keys of the manifest";

/// What `sr export` did.
#[derive(Debug)]
pub struct Exported {
    /// Each file of the export, by its path from the root with `/`, in path order, and whether the command wrote it.
    pub files: Vec<(String, bool)>,
    /// One line for each native item that the export leaves out, or that Cargo reads with another meaning.
    pub lines: Vec<Diagnostic>,
}

/// `sr export`: renders the export of the project that holds `request.start`, and writes each file
/// whose lines differ from its export, as one edit of the workspace. SR3014 when the project has no Cargo form, SR1025
/// for such a file that is a link or below a link, SR5032 for an input that changed, and SR5045 for a file that the
/// command cannot write.
pub async fn export(runtime: &rt::Context, request: &Request<'_>) -> Answer<Exported> {
    if let Err(errors) = project::config::no_manifest_keys(request.set, OVERRIDDEN) {
        return Answer::failed(errors);
    }
    Session::found(runtime, request, async |session, root| {
        session.lend_resolves(request.locked);
        written(session, runtime, root).await
    })
    .await
}

/// The run of [`export`] for the project at `root`, in `session`.
async fn written(session: &mut Session, runtime: &rt::Context, root: &Root) -> Result<Exported, Vec<Diagnostic>> {
    let outline = session.engine.get::<Load>(runtime, root).await?;
    let policies = project::import::export_policy(
        &mut At {
            runtime,
            engine: &mut session.engine,
        },
        root,
        &outline.settings,
        PolicyAction::Write,
    )
    .await?;
    if !policies.is_empty() {
        check_reviews(session, runtime, root, &outline.settings, PolicyAction::Write).await?;
    }
    let export = rendered(&mut session.engine, runtime, root, policies).await?;
    let (mut edits, mut files) = (Vec::new(), Vec::new());
    for (path, text) in export.files {
        let at = root.dir.join(&path);
        let base = *session.engine.get::<FileDigest>(runtime, &at).await?;
        let same = match base {
            None => false,
            Some(base) if base == B3::of(text.as_bytes()) => true,
            Some(base) => {
                let manifest = path.ends_with("Cargo.toml");
                if let Some(bytes) = session.engine.read(runtime, &at).await? {
                    if manifest {
                        project::import::guard_export(&path, &bytes)?;
                    } else if at.ends_with(form::script::NAME) && !form::script::generated(&bytes) {
                        let message = format!("the file `{path}` already exists and does not belong to the export");
                        return Err(vec![
                            Diagnostic::error("SR3014", message).help("move the file before you run `sr export`"),
                        ]);
                    }
                    B3::of(&bytes) == base && form::digest(&bytes) == form::digest(text.as_bytes())
                } else {
                    false
                }
            }
        };
        if !same {
            edits.push(Edit {
                path: at,
                base,
                bytes: Some(text.into_bytes()),
            });
        }
        files.push((path, !same));
    }
    session.publish(runtime, root, (edits, "the Cargo file"), None).await?;
    Ok(Exported {
        files,
        lines: export.lines,
    })
}

/// SR1025 for each file of `paths`, relative to the root `dir`, that is a link or that is below a link:
/// a write there could leave the workspace, or replace a link with a file. The check follows no link, and
/// a command checks only the files that it writes.
pub(super) async fn confined(runtime: &rt::Context, dir: &Path, paths: Vec<String>) -> Result<(), Vec<Diagnostic>> {
    let dir = dir.to_path_buf();
    let refused = move || {
        let real = crate::sys::fs::real(&dir).unwrap_or_else(|_| dir.clone());
        (paths.iter())
            .filter_map(|path| {
                let error = crate::sys::fs::confined(&dir, &real, Path::new(path)).err()?;
                let message = format!("the write of `{path}` names no file of the workspace: {error}");
                Some(
                    Diagnostic::error("SR1025", message)
                        .help("replace the link with the file or the directory that it names"),
                )
            })
            .collect::<Vec<_>>()
    };
    let errors = runtime.blocking(0, refused).await;
    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// Render each file and diagnostic at `root` with the existing engine ([`view::exported`]).
///
/// # Errors
///
/// The errors of an input that the export reads, and SR3014 for an item with no Cargo form.
pub(super) async fn rendered(
    engine: &mut Engine,
    runtime: &rt::Context,
    root: &Root,
    policies: Vec<(String, String)>,
) -> Result<form::Export, Vec<Diagnostic>> {
    let outline = engine.get::<Load>(runtime, root).await?;
    let mut locks = Vec::with_capacity(outline.domains.len());
    for domain in 0..outline.domains.len() {
        locks.push(engine.get::<Replayed>(runtime, &(root.clone(), domain)).await?);
    }
    crate::resolve::unmatched(&outline.settings, locks.iter().map(|lock| &**lock))?;
    let mut manifests = Vec::new();
    let mut inputs = Vec::new();
    for dir in outline.packages.iter() {
        let file = form::manifest_of(&slashed(dir));
        let package = engine
            .get::<project::Resolve>(runtime, &(root.clone(), dir.to_path_buf()))
            .await?;
        for dep in &package.deps {
            for input in &dep.spec().files {
                let item = format!(
                    "file `{}` of dependency `{}`",
                    input.name,
                    engine.names().read().text(dep.name)
                );
                let cargo = format!(
                    "Cargo does not set `RUST_DEP_FILE_{}` for the build script.",
                    input.name
                );
                inputs.push(form::left_out(&file, &item, &cargo));
            }
        }
        let text = engine.read(runtime, &root.dir.join(&file)).await?;
        manifests.extend(text.map(|text| (file, String::from_utf8_lossy(&text).into_owned())));
    }
    let render = |view: &view::read::View, inputs: &form::Inputs<'_>| form::export(view, inputs, &manifests);
    let mut export = view::exported(&mut At { runtime, engine }, root, render).await??;
    export.lines.extend(inputs);
    export.files.extend(policies);
    export.files.sort();
    Ok(export)
}

/// How one file of the export holds the promise of git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Git tracks it, and it holds the lines of its export.
    Fresh,
    /// Git tracks it, and its lines differ from those of its export: the first line that differs, from 1, then that
    /// line of the file and of the export, `None` past the last line of each.
    Stale(usize, Option<String>, Option<String>),
    /// Git tracks it, and the worktree holds no such file.
    Missing,
    /// Git tracks the root manifest but omits a member manifest or a build script that Cargo needs.
    Untracked,
}

impl Status {
    /// Its name in a record.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Stale(..) => "stale",
            Self::Missing => "missing",
            Self::Untracked => "untracked",
        }
    }
}

/// What the check of the `export` obligation found for a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    /// Each file of the export that the obligation compares or requires, in path order, with its status. No file when
    /// git tracks no path of the export, so the obligation does not apply.
    Files(Vec<(String, Status)>),
    /// A file of the export exists in a checkout, and git cannot list the index: why. The obligation is `missing`.
    Unlisted(String),
}

impl Persist for Status {
    fn encode(&self, e: &mut Writer<'_, impl crate::digest::Sink>) {
        match self {
            Self::Fresh => e.tag(0),
            Self::Stale(line, held, export) => {
                e.tag(1);
                line.encode(e);
                held.encode(e);
                export.encode(e);
            }
            Self::Missing => e.tag(2),
            Self::Untracked => e.tag(3),
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Fresh),
            1 => Some(Self::Stale(usize::decode(d)?, Option::decode(d)?, Option::decode(d)?)),
            2 => Some(Self::Missing),
            3 => Some(Self::Untracked),
            _ => None,
        }
    }
}

impl Persist for Checked {
    fn encode(&self, e: &mut Writer<'_, impl crate::digest::Sink>) {
        match self {
            Self::Files(files) => {
                e.tag(0);
                files.encode(e);
            }
            Self::Unlisted(why) => {
                e.tag(1);
                why.encode(e);
            }
        }
    }

    fn decode(d: &mut Decoder<'_>) -> Option<Self> {
        match d.u8()? {
            0 => Some(Self::Files(Vec::decode(d)?)),
            1 => Some(Self::Unlisted(String::decode(d)?)),
            _ => None,
        }
    }
}

/// The outcome of the `export` obligation for a project. The export and each tracked file come only when git tracks a
/// path of the export, and only the stale files render again, for their notes. So a warm run verifies the stamps of
/// its inputs, and starts no git and reads no Cargo file.
#[derive(Debug)]
pub struct Fresh;

impl Query for Fresh {
    const NAME: &'static str = "Fresh";
    type Key = Root;
    type Value = Checked;

    async fn compute(cx: &mut Cx<'_>, root: &Root) -> Result<Checked, Failure> {
        let tracked = cx.get::<vcs::Tracked>(&root.dir).await;
        let outline = cx.get::<Load>(root).await?;
        project::import::export_policy(cx, root, &outline.settings, PolicyAction::Check).await?;
        let dirs: Vec<String> = (outline.packages.iter())
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(slashed)
            .collect();
        let paths = form::paths(dirs.iter().map(String::as_str), &outline.settings);
        let tracked = match tracked {
            Ok(tracked) => tracked,
            // Git cannot list the index. A file of the export that exists is a promise to each tool that reads it.
            Err(failure) if failure.iter().all(|error| error.code == "SR8005") => {
                for path in &paths {
                    if cx.get::<PathKind>(&root.dir.join(path)).await?.is_some() {
                        let why = failure.first().map(|error| error.message.clone()).unwrap_or_default();
                        return Ok(Checked::Unlisted(why));
                    }
                }
                return Ok(Checked::Files(Vec::new()));
            }
            Err(failure) => return Err(failure),
        };
        let tracked: FastSet<&str> = (tracked.iter().flatten()).map(String::as_str).collect();
        if !paths.iter().any(|path| tracked.contains(path.as_str())) {
            return Ok(Checked::Files(Vec::new()));
        }
        // Each checkout needs the member manifests and the build scripts that they name.
        let rooted = tracked.contains("Cargo.toml");
        let digests = cx.get::<view::Export>(root).await?;
        let (mut files, mut stale) = (Vec::new(), Vec::new());
        for (path, digest) in digests.iter() {
            let status = match tracked.contains(path.as_str()) {
                true => match cx.take(&root.dir.join(path)).await? {
                    None => Status::Missing,
                    Some(bytes) if form::digest(&bytes) == *digest => Status::Fresh,
                    Some(bytes) => {
                        stale.push((path.as_str(), bytes));
                        continue;
                    }
                },
                false
                    if rooted
                        && (path.ends_with("/Cargo.toml") || Path::new(path).ends_with(form::script::NAME))
                        && !inner(cx, root, path).await? =>
                {
                    Status::Untracked
                }
                false => continue,
            };
            files.push((path.clone(), status));
        }
        // A tracked legacy file hides the exported `rust-toolchain.toml` from rustup. It differs from its export, which is
        // no file.
        if digests.iter().any(|(path, _)| path == "rust-toolchain.toml")
            && tracked.contains(LEGACY)
            && let Some(bytes) = cx.take(&root.dir.join(LEGACY)).await?
        {
            let (at, held, _) = form::first_change(&bytes, "");
            let held = held.map(|line| String::from_utf8_lossy(line).into_owned());
            files.push((LEGACY.to_owned(), Status::Stale(at, held, None)));
        }
        if !stale.is_empty() {
            let wanted: Vec<&str> = stale.iter().map(|(path, _)| *path).collect();
            let texts = view::exported(cx, root, |view, inputs| form::exported(view, inputs, &wanted)).await?;
            let line = |line: Option<&[u8]>| line.map(|line| String::from_utf8_lossy(line).into_owned());
            for ((path, bytes), text) in stale.iter().zip(texts) {
                let (at, held, export) = form::first_change(bytes, &text);
                files.push(((*path).to_owned(), Status::Stale(at, line(held), line(export))));
            }
        }
        files.sort_by(|(one, _), (other, _)| one.cmp(other));
        Ok(Checked::Files(files))
    }
}

/// Whether the member `Cargo.toml` at `path` is in another repository than the root, such as a submodule: a directory
/// between it and the root holds a `.git` entry.
async fn inner(cx: &mut Cx<'_>, root: &Root, path: &str) -> Result<bool, Failure> {
    let manifest = root.dir.join(path);
    for dir in (manifest.ancestors().skip(1)).take_while(|dir| *dir != &*root.dir) {
        if cx.get::<PathKind>(&dir.join(".git")).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `sr export --check`: what the check found for the project that holds
/// `request.start`, the git processes that it started, and the lines of the export ([`Exported::lines`]) when `sr
/// export` is the next step, so each loss has its name before the write: a file differs, or git tracks none and the
/// command runs alone. SR5001 when no store is configured, and the errors of the export when git tracks a path of it and
/// it does not render, such as SR3014.
pub async fn check(runtime: &rt::Context, request: &Request<'_>) -> Answer<(Checked, u64, Vec<Diagnostic>)> {
    // The checks of `sr ci` take each key of `--set`, and the export takes none, so its check has a session of its own.
    let set = project::config::machine_keys(request.set);
    let alone = Request {
        set: &set,
        held: None,
        ..*request
    };
    let request = match (set.len() == request.set.len(), request.held) {
        (true, _) => request,
        (false, Some(_)) => &alone,
        (false, None) => {
            return Answer::failed(
                project::config::no_manifest_keys(request.set, OVERRIDDEN)
                    .err()
                    .unwrap_or_default(),
            );
        }
    };
    // Git keeps its notes in the store, and runs no hook of it.
    Session::stored(runtime, request, "check the export", async |session, root, _| {
        session.lend_resolves(request.locked);
        let checked = session.engine.get::<Fresh>(runtime, root).await?;
        let outline = session.engine.get::<Load>(runtime, root).await?;
        check_reviews(session, runtime, root, &outline.settings, PolicyAction::Check).await?;
        let next = match &*checked {
            Checked::Files(files) if files.is_empty() => request.held.is_none(),
            Checked::Files(files) => files.iter().any(|(_, status)| *status != Status::Fresh),
            Checked::Unlisted(_) => false,
        };
        let mut lines = Vec::new();
        // `sr export` writes no file of a project with no Cargo form, so that project loses nothing.
        if next && let Ok(export) = rendered(&mut session.engine, runtime, root, Vec::new()).await {
            lines = export.lines;
        }
        Ok(((*checked).clone(), request.counts.git(), lines))
    })
    .await
}

/// Time and advisory evidence can change while the file comparison in `Fresh` stays valid.
async fn check_reviews(
    session: &mut Session,
    runtime: &rt::Context,
    root: &Root,
    settings: &project::Settings,
    action: PolicyAction,
) -> Result<(), Vec<Diagnostic>> {
    let Some(policy) = settings.supply.as_deref().filter(|p| !p.exceptions.is_empty()) else {
        return Ok(());
    };
    let now = crate::resolve::instant();
    if policy.exceptions.iter().all(|e| !e.relative && e.expires > now) {
        return Ok(());
    }
    // Native-only exceptions have no Cargo file. Read the original only when a cached check needs a deadline.
    if action == PolicyAction::Check {
        let bytes = session
            .engine
            .read(runtime, &root.native().join(crate::MANIFEST))
            .await?;
        if !project::import::has_cargo_policy(bytes.as_deref().map(|b| &b[..]))? {
            return Ok(());
        }
    }
    let resolved;
    let policy = if policy.exceptions.iter().any(|e| e.relative) {
        let store = crate::store::Store::new(session.store("check exception dates")?);
        let snapshot = session
            .snapshot(runtime, root, &store, Some(policy), false)
            .await
            .map_err(|e| vec![e])?;
        resolved = super::ci::supply::resolve_expiries(policy, &snapshot).map_err(|e| vec![e])?;
        resolved.as_ref()
    } else {
        policy
    };
    if let Some(e) = policy.exceptions.iter().find(|e| e.expires <= now) {
        return Err(vec![
            Diagnostic::error(
                "SR3014",
                format!("the exception for `{}` rule `{}` expired", e.package, e.rule),
            )
            .help("review the reason and expiry before exporting the Cargo policy"),
        ]);
    }
    Ok(())
}
