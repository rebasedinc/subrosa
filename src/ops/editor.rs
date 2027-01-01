//! `sr editor`: the plan request of the file that an editor opened, and `sr editor check`.

#[cfg(feature = "editor")]
mod api;
#[cfg(feature = "editor")]
pub(crate) mod facts;
#[cfg(feature = "editor")]
pub mod syntax;
#[cfg(feature = "editor")]
pub(crate) mod workspace;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use super::query::{self, Answer, Build, Request, Session};
use crate::{
    diagnostic::Diagnostic,
    engine::{Engine, Value, inputs::Candidate},
    exec::{Editor, Feed, Given},
    model::hash::{FastMap, FastSet},
    plan,
    project::{self, CrateKind, Root, Target},
    sys::rt,
    toolchain::Mode,
};
#[cfg(feature = "editor")]
use crate::{
    source::Location,
    store::Store,
    sys::net::client::Net,
    toolchain::{Toolchain, collector},
};

/// The kinds of the request of an editor: each kind of `--kind`, as the `--all-targets` check of rust-analyzer. So the
/// test module of each root package has its test-deps.
const KINDS: [CrateKind; 7] = [
    CrateKind::Lib,
    CrateKind::Bin,
    CrateKind::Test,
    CrateKind::Bench,
    CrateKind::Example,
    CrateKind::Cdylib,
    CrateKind::Staticlib,
];

/// `sr editor check`: `sr check` of the request of the directory `request.start`, which is absolute and
/// lexical, as the editor names it. Gives the root as `request.start` names it, and the build. SR4003 for a directory
/// that no package holds. The other errors are those of [`query::execute`].
pub async fn check(runtime: &rt::Context, request: &Request<'_>) -> Answer<(PathBuf, Build)> {
    let (root, answer) = checked(runtime, request, &[], None, None).await;
    answer.map(|build| (root, build))
}

/// The pending saves and the reports of the check before it ends.
pub(crate) struct Saves<'a> {
    /// The saved documents. A planned check keeps only those that it covers.
    pub(crate) files: &'a mut BTreeSet<PathBuf>,
    pub(crate) root: &'a OnceLock<PathBuf>,
    pub(crate) feed: Arc<Feed>,
}

/// The check of a save in an editor: [`check`] with the package of each directory of `others` in the request.
/// A directory outside the project adds no package. Gives the root also for a request that fails after its discovery.
/// The root is empty before that. `saves` gets the root at its discovery, and then each diagnostic of rustc when
/// its action reports it. Only the answer holds the verdict.
#[cfg(feature = "editor")]
pub(crate) async fn saved(
    runtime: &rt::Context,
    request: &Request<'_>,
    others: &[PathBuf],
    saves: Saves<'_>,
) -> (PathBuf, Answer<Build>) {
    checked(runtime, request, others, None, Some(saves)).await
}

/// Gives the store the fact collector of `toolchain` ([`collector::fetch`]), with the machine settings and the variables
/// of `request`. `shown` takes the start and the end of the build.
#[cfg(feature = "editor")]
pub(crate) async fn collect(
    runtime: &rt::Context,
    request: &Request<'_>,
    toolchain: &Toolchain,
    shown: impl AsyncFn(bool),
) -> Result<(), Vec<Diagnostic>> {
    let machine = query::machine_of(runtime, request).await?;
    let dist = project::config::value(&machine.settings, "dist").filter(|dist| !dist.is_empty());
    let dist = dist.map(Location::parse);
    let store = Store::new(machine.store.ok_or_else(|| vec![facts::storeless()])?);
    let place = (&Net::new(machine.net), &store, dist.as_ref());
    let env = api::variables(&request.env.vars);
    let fetched = collector::fetch(runtime, place, (toolchain, &env), shown).await;
    fetched.map_err(|error| vec![error])
}

async fn checked(
    runtime: &rt::Context,
    request: &Request<'_>,
    others: &[PathBuf],
    view: Option<Arc<Candidate>>,
    saves: Option<Saves<'_>>,
) -> (PathBuf, Answer<Build>) {
    let mut named = PathBuf::new();
    let feed = saves.as_ref().map(|saves| Arc::clone(&saves.feed));
    let plan = async |session: &mut Session, root: &Root| {
        (*root.dir).clone_into(&mut named);
        if let Some(saves) = &saves {
            // One check finds one root, so no earlier value refuses this one.
            drop(saves.root.set(named.clone()));
        }
        session.engine.candidate = view;
        let (plan, _, members) = self::request(runtime, &mut session.engine, root, request.start, others).await?;
        if let Some(saves) = saves
            && saves.files.len() > 1
        {
            // A nested project can have its own manifest inside a member. An uncertain save keeps its own check.
            for file in std::mem::take(saves.files) {
                let Some(dir) = file.parent() else { continue };
                if dir == request.start
                    || members.iter().any(|(member, _)| dir.starts_with(member))
                        && project::find(runtime, &mut session.engine, dir)
                            .await
                            .is_ok_and(|found| *found == *root)
                {
                    saves.files.insert(file);
                }
            }
        }
        Ok((plan, None))
    };
    let answer = query::built(runtime, request, (plan, Mode::Check, false), (false, feed, None)).await;
    (named, answer)
}

/// Checks one unsaved document in a private candidate slot. A read of saved workspace bytes refuses the verdict.
pub(crate) async fn buffer(
    runtime: &rt::Context,
    request: &Request<'_>,
    path: PathBuf,
    bytes: rt::Bytes,
    digest: crate::digest::B3,
) -> Answer<(PathBuf, Build)> {
    Session::found(runtime, request, async |session, root| {
        let store = session.store("check an editor buffer")?;
        let dir = Arc::clone(&root.dir);
        let sources = crate::sys::fs::DraftSources::editor(runtime.buffers());
        let (_slot, copy, (relative, view, handle, stamp)) =
            super::edit::copied(runtime, session, (root, &store, sources), move |copy, real, sources| {
                let saved = crate::sys::fs::real(&dir)?;
                let relative = crate::sys::fs::confined(&dir, &saved, &path)?;
                let view = Arc::new(Candidate::editor(saved, real, &relative, sources)?);
                super::edit::write_copy((copy, real), &dir, &relative, Some(&bytes))?;
                let handle = std::fs::File::open(copy.join(&relative))?;
                let stamp = crate::sys::fs::Metadata::of_file(&handle)?.tuple;
                Ok((relative, view, handle, stamp))
            })
            .await?;
        let file = copy.join(&relative);
        let candidate = Request {
            start: file.parent().unwrap_or(&copy),
            held: None,
            ..*request
        };
        rt::coordinator::draft(digest);
        let (_, answer) = checked(runtime, &candidate, &[], Some(Arc::clone(&view)), None).await;
        let mut build = answer.result?;
        if let Some(stale) = build.stale.take() {
            return Err(vec![stale]);
        }
        if let Err(errors) = &build.outcome
            && errors.iter().any(|error| error.code == "SR5038")
        {
            return Err(errors.clone());
        }
        let wrong_source = build
            .report
            .rendered
            .iter()
            .filter_map(|given| given.sources.as_deref())
            .flatten()
            .any(|(name, held)| Path::new(name) == relative && *held != digest);
        // The original handle bounds the read even if another process replaces the path.
        let validate = move || {
            use std::io::Read;
            let private = crate::sys::fs::metadata(&file).is_ok_and(|now| now.tuple == stamp)
                && crate::digest::B3::read(&mut handle.take(stamp.2.saturating_add(1))).ok() == Some(digest);
            (private, view.saved_changed())
        };
        let (private, saved_changed) = runtime.blocking(0, validate).await;
        if saved_changed {
            return Err(vec![
                Diagnostic::error("SR5038", "the saved document changed during its editor check")
                    .help("check the current document version"),
            ]);
        }
        if wrong_source || !private {
            return Err(vec![query::stale(&root.dir.join(&relative), Some(&root.dir))]);
        }
        build.warnings.extend(answer.warnings);
        Ok((root.dir.to_path_buf(), build))
    })
    .await
}

/// What `sr editor project` gives.
#[derive(Debug)]
pub struct Project {
    /// The root, as the editor names it.
    pub root: PathBuf,
    /// The manifest of the package of the path, as the editor names it.
    pub buildfile: PathBuf,
    /// The text of the JSON object of the project file.
    pub project: Value<String>,
    /// The warnings of the supply policy, and the coded errors of the actions that failed.
    pub diagnostics: Vec<Diagnostic>,
    /// Each diagnostic of rustc that the actions gave.
    pub rendered: Vec<Given>,
}

/// `sr editor project`: the project file of rust-analyzer for the request of the directory
/// `request.start`, which is absolute and lexical, as the editor names it. SR5001 when no store is configured, and
/// SR4003 for a directory that no package holds. A package that the supply policy refuses starts no action. The other
/// errors are those of planning and of the query `Editor`.
pub async fn project(runtime: &rt::Context, request: &Request<'_>) -> Answer<Project> {
    Session::stored(runtime, request, "build", async |session, root, store| {
        let start = session.start_dir().to_path_buf();
        session.lend_resolves(request.locked);
        let (plan, dir, _) = self::request(runtime, &mut session.engine, root, &start, &[]).await?;
        let warnings = super::ci::supply::admit(session, runtime, request, root, &plan).await?;
        let buildfile = root.dir.join(dir).join(crate::MANIFEST);
        let key = ((**root).clone(), plan, (store.clone(), buildfile.clone()));
        let (project, report) = (session.traced_query::<Editor>(runtime, (root, &store), &key)).await;
        if let Ok(project) = &project {
            let state = store.join("state").join(crate::store::workspace(&root.dir));
            // A project file that cannot be cached still goes to the editor.
            if session.hold_state(runtime, &state).await.is_ok() {
                let given = crate::engine::Value::clone(project);
                runtime.blocking(0, move || keep(&state.join("editor"), &given)).await;
            }
        }
        project.map(|project| Project {
            root: root.dir.to_path_buf(),
            buildfile,
            project,
            diagnostics: [warnings, report.failures].concat(),
            rendered: report.rendered,
        })
    })
    .await
}

/// Writes the project file `given` into `file`, `state/<workspace-id>/editor`, when its bytes changed. Each path in it
/// below the store is a root of a sweep, so no sweep removes a library that the editor loaded. A
/// file that cannot be written leaves the roots of the last one.
fn keep(file: &Path, given: &str) {
    if std::fs::read(file).ok().as_deref() != Some(given.as_bytes()) {
        // The first project file of a workspace can come before the first save of its state.
        drop(file.parent().map(std::fs::create_dir_all));
        drop(crate::sys::fs::replace(file, given.as_bytes()));
    }
}

/// The plan request of an editor in the project at `root`: each kind of each member, so each crate has the features of
/// a check of the workspace. It keeps the roots of the package that holds the directory `start`, of the package that
/// holds each directory of `others` below the root, and of each member that a dependency entry of a kept package names,
/// in each table. Also gives the directory of the package of `start`, relative to the root, and the edition of each
/// package. SR4003 when no package holds `start`.
async fn request(
    runtime: &rt::Context,
    engine: &mut Engine,
    root: &Root,
    start: &Path,
    others: &[PathBuf],
) -> Result<(plan::Request, PathBuf, Editions), Vec<Diagnostic>> {
    let (project, _) = project::load_in(runtime, engine, root).await?;
    // A stored package decodes on every read. Use the same value for all open directories and dependencies.
    let mut packages = FastMap::with_capacity_and_hasher(project.packages.len(), Default::default());
    let mut editions = Vec::with_capacity(project.packages.len());
    for encoded in &project.packages {
        let package = encoded.decode()?;
        editions.push((root.dir.join(&package.dir), package.edition));
        packages.insert(package.name, package);
    }
    let member = |dir: &Path| project::owner(packages.values().map(|p| (p.dir.as_path(), p)), dir);
    let Some(first) = member(start.strip_prefix(&root.dir).unwrap_or_else(|_| Path::new(""))) else {
        let error = Diagnostic::error(
            "SR4003",
            format!("no package of the project holds `{}`", start.display()),
        );
        return Err(vec![
            error.help("open a file of a member, or add its directory to `members`"),
        ]);
    };
    let dir = first.dir.clone();
    let mut pending = vec![first.name];
    for other in others {
        if other != start
            && let Ok(dir) = other.strip_prefix(&*root.dir)
            && let Some(package) = member(dir)
        {
            pending.push(package.name);
        }
    }
    let mut kept = FastSet::default();
    while let Some(name) = pending.pop() {
        let Some(package) = packages.remove(&name) else {
            continue;
        };
        kept.insert(name);
        for dep in &package.deps {
            if let Target::Member(member) = dep.target {
                pending.push(member);
            }
        }
    }
    let mut request = plan::Request {
        kinds: KINDS.to_vec(),
        ..plan::Request::default()
    };
    let key = plan::Plan::key(root, &request, Mode::Check);
    let units = engine.get::<plan::Plan>(runtime, &key).await?;
    let roots = (units.roots.iter().map(|root| &units.units[root.index()])).filter(|unit| kept.contains(&unit.package));
    request.selected = Some(plan::Kept::new(roots.map(|unit| unit.id).collect()));
    Ok((request, dir, editions))
}

/// The directory of each member that a dependency entry leads to the package of the directory `start`, in any table
/// and through any count of members: each package of the project that can name an item of that package.
#[cfg(feature = "editor")]
async fn dependents(
    runtime: &rt::Context,
    engine: &mut Engine,
    root: &Root,
    start: &Path,
) -> Result<Vec<PathBuf>, Vec<Diagnostic>> {
    let (project, _) = project::load_in(runtime, engine, root).await?;
    let dir = start.strip_prefix(&root.dir).unwrap_or_else(|_| Path::new(""));
    let mut packages = Vec::with_capacity(project.packages.len());
    for package in &project.packages {
        packages.push(package.decode()?);
    }
    let mut found: Vec<usize> = project.member_of(dir)?.into_iter().collect();
    let mut next = 0;
    while let Some(&held) = found.get(next) {
        next += 1;
        let name = packages[held].name;
        let naming = |index: &usize| {
            let deps = &packages[*index].deps;
            !found.contains(index)
                && deps
                    .iter()
                    .any(|dep| matches!(dep.target, Target::Member(member) if member == name))
        };
        let naming: Vec<usize> = (0..packages.len()).filter(naming).collect();
        found.extend(naming);
    }
    let dirs = found.iter().skip(1).map(|&index| root.dir.join(&packages[index].dir));
    Ok(dirs.collect())
}

/// The directory and the edition of each package of a project.
type Editions = Vec<(PathBuf, project::Edition)>;
