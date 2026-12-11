//! `sr editor`: the plan request of the file that an editor opened, and `sr editor check`.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use super::query::{self, Answer, Build, Request, Session};
use crate::{
    diagnostic::Diagnostic,
    engine::{Value, inputs::Candidate},
    exec::{Editor, Given},
    plan,
    project::{self, CrateKind, Root, Target},
    sys::rt,
    toolchain::Mode,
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
    checked(runtime, request, None).await
}

async fn checked(
    runtime: &rt::Context,
    request: &Request<'_>,
    view: Option<Arc<Candidate>>,
) -> Answer<(PathBuf, Build)> {
    let mut named = PathBuf::new();
    let plan = async |session: &mut Session, root: &Root| {
        (*root.dir).clone_into(&mut named);
        session.engine.candidate = view;
        Ok((self::request(runtime, session, root, request.start).await?.0, None))
    };
    let answer = query::built(runtime, request, (plan, Mode::Check, false), (false, None, None)).await;
    answer.map(|build| (named, build))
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
        let answer = checked(runtime, &candidate, Some(Arc::clone(&view))).await;
        let (_, mut build) = answer.result?;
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
    /// The coded errors of the actions that failed.
    pub failures: Vec<Diagnostic>,
    /// Each diagnostic of rustc that the actions gave.
    pub rendered: Vec<Given>,
}

/// `sr editor project`: the project file of rust-analyzer for the request of the directory
/// `request.start`, which is absolute and lexical, as the editor names it. SR5001 when no store is configured, and
/// SR4003 for a directory that no package holds. The other errors are those of planning and of the query `Editor`.
pub async fn project(runtime: &rt::Context, request: &Request<'_>) -> Answer<Project> {
    Session::stored(runtime, request, "build", async |session, root, store| {
        let start = session.start_dir().to_path_buf();
        session.lend_resolves(request.locked);
        let (plan, dir) = self::request(runtime, session, root, &start).await?;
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
            failures: report.failures,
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

/// The plan request of an editor in the project at `root`: the package that holds the directory `start`,
/// then each member that a dependency entry of a root package names, in each table, until no member joins. The
/// packages sort by name, and each takes each kind. Also gives the directory of the package of `start`, relative to the
/// root. SR4003 when no package holds `start`.
async fn request(
    runtime: &rt::Context,
    session: &mut Session,
    root: &Root,
    start: &Path,
) -> Result<(plan::Request, PathBuf), Vec<Diagnostic>> {
    let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
    let dir = start.strip_prefix(&root.dir).unwrap_or_else(|_| Path::new(""));
    let Some(index) = project.member_of(dir)? else {
        let error = Diagnostic::error(
            "SR4003",
            format!("no package of the project holds `{}`", start.display()),
        );
        return Err(vec![
            error.help("open a file of a member, or add its directory to `members`"),
        ]);
    };
    let mut packages = Vec::with_capacity(project.packages.len());
    for package in &project.packages {
        packages.push(package.decode()?);
    }
    let dir = packages[index].dir.clone();
    let mut roots = vec![packages[index].name];
    let mut next = 0;
    while let Some(&name) = roots.get(next) {
        next += 1;
        let Some(package) = packages.iter().find(|package| package.name == name) else {
            continue;
        };
        for dep in &package.deps {
            if let Target::Member(member) = dep.target
                && !roots.contains(&member)
            {
                roots.push(member);
            }
        }
    }
    let names = project.names.read();
    let mut packages: Vec<String> = roots.into_iter().map(|name| names.text(name).to_owned()).collect();
    packages.sort_unstable();
    let request = plan::Request {
        packages,
        kinds: KINDS.to_vec(),
        ..plan::Request::default()
    };
    Ok((request, dir))
}
