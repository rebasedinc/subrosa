//! `sr query`: the declared facts of the project and the effective
//! configuration, for the library and the CLI.
//!
//! A run loads the engine state of its project, evaluates, and saves the state
//! back. State is in the store, one file for each project root:
//! `state/<workspace-id>/state-<build>`.
//! Before discovery, the root is unknown. Thus the run loads the file of the
//! nearest enclosing directory that has one. It saves under the root that it
//! discovers, only if that file still holds the save that the run saw when it
//! started: its generation and the checksum of its body. A run that
//! loses this race keeps its answer and drops its state. If the run loaded a
//! file nearer than the root, it removes that file, because it is stale.

mod accept;
mod build;
mod contexts;
mod machine;
pub(crate) mod reuse;
mod session;
mod storage;
pub(in crate::ops) use crate::engine::inputs::stale;
pub(in crate::ops) use accept::recover;
pub(crate) use accept::{Refused, accept, state};
pub(in crate::ops) use build::built;
pub(crate) use build::cargo_build;
pub use build::{Build, evidence, execute, test, unbundled};
pub use contexts::{Contexts, contexts};
use machine::machine;
pub(in crate::ops) use machine::machine_of;
use session::RunOptions;
pub(in crate::ops) use session::Session;
pub(in crate::ops) use storage::state_path;
use storage::{StateWriter, Storage, discard, log, newest, unsaved};

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    diagnostic::Diagnostic,
    digest::B3,
    engine::{
        Counts, Engine, Value,
        inputs::{self, Variables},
    },
    format::{
        events::{self},
        state,
    },
    model::Interner,
    project::{
        self, CrateKind, Dep, DepClass, Project, Root,
        config::{self, Config, Setting},
    },
    sys::{rt, rt::Mutex},
    toolchain::{Facts, Find, Target, Toolchain},
};

/// What a query runs against.
#[derive(Debug)]
pub struct Request<'a> {
    /// Where to look for the project.
    pub start: &'a Path,
    /// The environment subrosa reads.
    pub env: &'a Variables,
    /// `--set` overrides, in order.
    pub set: &'a [(String, String)],
    /// Whether the run names what it recomputed and read again. On a large
    /// project, naming every fact costs time.
    pub explain: bool,
    /// Where the engine counts its work as it runs, for a progress reader.
    pub counts: &'a Arc<Counts>,
    /// `--locked`: a lock that needs a change is SR6008.
    pub locked: bool,
    /// The session that `sr ci` keeps from one command to the next. `None` for a command alone.
    pub held: Option<&'a Held>,
    /// The part of the build worker in the command.
    pub worker: Worker,
    /// `--verify-reuse` of a build that runs no test: each reused action runs again beside its saved result.
    pub verify_reuse: bool,
}

/// The part of the build worker in a command. The worker is a second process of the command, which can leave a running
/// build script for its other readers. So a build takes one only when it starts a build script whose result they can
/// take.
#[derive(Clone, Copy, Debug, Default)]
pub enum Worker {
    /// The command has none.
    #[default]
    Never,
    /// A worker takes the build before a build script starts ([`Build::handed`]).
    Offered,
    /// This process is the worker. It goes on with the session of its command.
    Continues(&'static Moved),
}

/// A session that its command gives to the build worker. No other command sees it, and it changes no state file, so a
/// stopped build still leaves the state of the build before it.
#[derive(Debug)]
pub struct Moved {
    /// The facts of the session, in the format of a state file.
    pub(crate) state: rt::Bytes,
    /// When the revision of the session started, in nanoseconds since the epoch. With `None`, the worker takes the next
    /// revision, which verifies each input again.
    pub(crate) started: Option<i64>,
}

/// The session of `sr ci`, which each of its commands takes at its start and leaves at its close. So each
/// command reads the inputs of one capture, and the state saves and the store operation ends once, at
/// [`Held::close`]. A command that fails before its close drops the session, and the next command starts another one.
#[derive(Clone, Default)]
pub struct Held(Arc<Mutex<Option<Parked>>>);

/// A session that waits for the next command, with the root of the last one, under which its state saves.
type Parked = (Session, Option<Root>);

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Held")
    }
}

impl Held {
    /// The session that the last command left, which the next command takes.
    fn take(&self) -> Option<Parked> {
        self.0.lock().take()
    }

    /// Closes the session that the last command left, as a command alone closes its own: what the recovery of the edit
    /// sets of dead commands at its start found (SR1029, SR1032, SR1033), SR0014 when the state does not save, and the
    /// errors of the end of the store operation.
    pub async fn close(&self, runtime: &rt::Context) -> (Vec<Diagnostic>, Result<(), Vec<Diagnostic>>) {
        match self.take() {
            Some((session, root)) => {
                let (_, warnings, ended) = session.close(runtime, root.as_ref(), false).await;
                (warnings, ended)
            }
            None => (Vec::new(), Ok(())),
        }
    }
}

/// How a run used its state file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// No store is configured.
    Off,
    /// No state file existed.
    Fresh,
    /// Loaded from this file.
    Loaded(PathBuf),
    /// This file could not be used, for the reason given.
    Discarded(PathBuf, String),
}

/// What a run did, for `--explain` and measurement.
#[derive(Debug)]
pub struct Run {
    /// How the state file was used.
    pub state: State,
    /// The session, when the worker of the command goes on with it ([`Build::handed`]).
    pub moved: Option<Moved>,
    /// Derived facts recomputed, as `Kind(key)`, in order. Empty unless
    /// the request explains.
    pub recomputed: Vec<String>,
    /// Inputs read again because their stamp changed or was racy. Empty
    /// unless the request explains.
    pub reread: Vec<String>,
    /// Files and directories statted.
    pub statted: u64,
    /// Files and directories read.
    pub read: u64,
    /// Bytes of manifests parsed.
    pub parsed: u64,
}

/// A query's result, and what the run did either way.
#[derive(Debug)]
pub struct Answer<T> {
    /// The facts, or every problem found as a coded diagnostic.
    pub result: Result<T, Vec<Diagnostic>>,
    /// The problems that keep the result, such as SR0014 when the state file was not saved.
    pub warnings: Vec<Diagnostic>,
    /// What the run did.
    pub run: Run,
    /// Each lock that a resolve of the run wrote, also when the result is an error.
    pub resolved: Vec<crate::resolve::Resolved>,
}

/// The declared view.
#[derive(Debug)]
pub struct Declared {
    /// The project.
    pub project: Project,
    /// The fingerprint of the project's facts: equal identities, equal views.
    pub identity: B3,
    /// With a target, the facts that its dependencies apply on.
    pub platforms: Option<Platforms>,
}

/// The facts that decide where a dependency applies: the host for build dependencies, which run on
/// it, and the target for the others.
#[derive(Debug)]
pub struct Platforms {
    /// The host of the toolchain.
    pub host: Facts,
    /// The target that the view names.
    pub target: Facts,
}

impl Platforms {
    /// Whether `dep` can apply: its condition can hold on the facts of its role.
    #[must_use]
    pub fn admits(&self, dep: &Dep) -> bool {
        let [host, target] = self.by_role(dep);
        if dep.class == DepClass::Build { host } else { target }
    }

    /// Whether the condition of `dep` can hold on the facts of each role: the host, then the target.
    #[must_use]
    pub fn by_role(&self, dep: &Dep) -> [bool; 2] {
        [&self.host, &self.target].map(|facts| {
            dep.spec()
                .condition()
                .is_none_or(|when| facts.admits(when) != Some(false))
        })
    }
}

/// An engine of at most this many nodes drops in well under one turn, so its summary runs on the root.
const INLINE_NODES: usize = 4096;

/// The declared facts of the project containing `request.start`. With a `target`, also the facts that decide
/// where its dependencies apply: SR2001 when no toolchain is found, and SR2002 when a probe fails.
pub async fn declared(runtime: &rt::Context, request: &Request<'_>, target: Option<&str>) -> Answer<Declared> {
    Session::found(runtime, request, async |session, root| {
        match project::load_in(runtime, &mut session.engine, root).await {
            Ok((project, identity)) => match target {
                Some(target) => platforms(runtime, &mut session.engine, root, target).await.map(Some),
                None => Ok(None),
            }
            .map(|platforms| Declared {
                project,
                identity,
                platforms,
            }),
            Err(errors) => Err(errors),
        }
    })
    .await
}

/// The files of `sr query --view skeleton` for the project containing `request.start`: the files that
/// `sr build --deps` reads, each by its path from the root, with `/`. Each manifest keeps only the keys that a
/// third-party unit reads (`view::skeleton::manifest`). Each lock stays as it is, so the view reads no index. In a
/// trial, these are the native files of its lowering, with the sysroot that rustup selects for its Cargo. Its lock is
/// the translation of `Cargo.lock`, which `sr build --deps` completes. The project loads from its manifests alone
/// (`Root::deps`), so the view reads no first-party source file. SR0012 for a file that it cannot read.
pub async fn skeleton(runtime: &rt::Context, request: &Request<'_>) -> Answer<Vec<(String, Vec<u8>)>> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Answer::failed(errors),
    };
    // A trial lowers its Cargo workspace into its native files first.
    let found = (session.build_root(runtime, &start, (crate::toolchain::Mode::Check, request.locked))).await;
    let result = match &found {
        Ok(root) => {
            let root = Root {
                deps: true,
                ..(**root).clone()
            };
            match session.engine.get::<project::Load>(runtime, &root).await {
                Ok(outline) => {
                    let mut manifests: Vec<String> = (std::iter::once(String::new()))
                        .chain(outline.packages.iter().map(crate::sys::fs::slashed))
                        .map(|dir| match dir.is_empty() {
                            true => crate::MANIFEST.to_owned(),
                            false => format!("{dir}/{}", crate::MANIFEST),
                        })
                        .collect();
                    manifests.sort_unstable();
                    manifests.dedup();
                    // A trial keeps the sysroot that rustup selects for its Cargo beside its native files.
                    let kept: Vec<String> = (outline.domains.iter().enumerate())
                        .map(|(index, domain)| crate::resolve::file(index, &domain.name))
                        .chain(root.trial.iter().map(|_| project::TRIAL_RUSTUP.to_owned()))
                        .collect();
                    let (dir, native) = (Arc::clone(&root.dir), root.native());
                    runtime
                        .blocking(0, move || skeleton_files((&dir, &native), &manifests, &kept))
                        .await
                }
                Err(errors) => Err(errors),
            }
        }
        Err(errors) => Err(errors.clone()),
    };
    (session.answer(runtime, found.ok().as_deref(), request.explain, (result, Vec::new()))).await
}

/// Each file of [`skeleton`] in `native`, the directory of the native files of the root `root`, by its path from the
/// root: each manifest of `manifests` in the form of `view::skeleton::manifest`, then each file of `kept` that exists,
/// as it is: each lock, and the sysroot of rustup of a trial. Then the stamp of the lowering of a trial, with the line
/// of each file of `kept` alone. The native files of a trial are below its output directory, so a container stage that
/// copies the skeleton into the root has them where the trial reads them. SR0020 for native files outside the root,
/// which no path below `--out` names.
fn skeleton_files(
    (root, native): (&Path, &Path),
    manifests: &[String],
    kept: &[String],
) -> Result<Vec<(String, Vec<u8>)>, Vec<Diagnostic>> {
    let Ok(prefix) = native.strip_prefix(root) else {
        let message = format!(
            "the native files at `{}` are outside the root `{}`",
            native.display(),
            root.display()
        );
        return Err(vec![
            Diagnostic::error("SR0020", message).help("keep the target directory of Cargo below the root"),
        ]);
    };
    let at = |path: &str| crate::sys::fs::slashed(&prefix.join(path));
    let mut files = Vec::with_capacity(manifests.len() + kept.len());
    for path in manifests {
        let file = native.join(path);
        let text = std::fs::read_to_string(&file).map_err(|error| crate::engine::inputs::unreadable(&file, &error))?;
        let manifest = crate::view::skeleton::manifest(&text).map_err(|error| {
            vec![Diagnostic::error(
                "SR1001",
                format!("`{path}` is not valid TOML: {}", error.message()),
            )]
        })?;
        files.push((at(path), manifest.into_bytes()));
    }
    for path in kept {
        match std::fs::read(native.join(path)) {
            Ok(bytes) => files.push((at(path), bytes)),
            // A domain with no lock yet resolves in `sr build --deps`, and a trial whose Cargo has no stable sysroot of
            // rustup keeps none.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(crate::engine::inputs::unreadable(&native.join(path), &error)),
        }
    }
    // A trial with the Cargo files then writes each stripped manifest again, and keeps the lock that a resolve of
    // `sr build --deps` completed, so its build reads no index.
    let stamp = native.join(project::TRIAL_STAMP);
    match std::fs::read_to_string(&stamp) {
        Ok(text) => {
            let held = |line: &&str| {
                line.split_once(' ')
                    .is_some_and(|(_, path)| kept.iter().any(|kept| kept == path))
            };
            let lines: String = text.lines().filter(held).flat_map(|line| [line, "\n"]).collect();
            files.push((at(project::TRIAL_STAMP), lines.into_bytes()));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(crate::engine::inputs::unreadable(&stamp, &error)),
    }
    Ok(files)
}

/// The declared facts of the project containing `request.start`, and the text of its resolved view. The
/// lock of each domain is current first, as for a plan. The errors are those of [`declared`], SR2001 and SR2002 for the
/// toolchain, and those of [`lock`].
pub async fn resolved(runtime: &rt::Context, request: &Request<'_>) -> Answer<(Declared, Value<String>)> {
    Session::found(runtime, request, async |session, root| {
        session.lend_resolves(request.locked);
        let facts = session.engine.get::<crate::view::Facts>(runtime, root).await;
        let loaded = project::load_in(runtime, &mut session.engine, root).await;
        facts.and_then(|facts| {
            let (project, identity) = loaded?;
            let declared = Declared {
                project,
                identity,
                platforms: None,
            };
            Ok((declared, facts))
        })
    })
    .await
}

/// The Cargo view for an external tool. Only full metadata needs to acquire dependency sources.
pub(crate) async fn cargo_facts(
    runtime: &rt::Context,
    request: &Request<'_>,
    ask: &crate::view::cargo::Ask,
) -> Answer<Value<String>> {
    use crate::view::{CargoMetadata, CargoWorkspace, cargo::Ask};
    Session::found(runtime, request, async |session, root| {
        if matches!(ask, Ask::Metadata { deps: true, .. }) {
            session.lend_resolves(request.locked);
            session.engine.get::<CargoMetadata>(runtime, root).await
        } else {
            let key = ((**root).clone(), *ask == Ask::Version);
            session.engine.get::<CargoWorkspace>(runtime, &key).await
        }
    })
    .await
}

/// The units and actions of a plan, with the names that they hold.
#[derive(Debug)]
pub struct Planned {
    /// The affected units and their causes when the request specifies a base revision.
    pub selection: Option<super::since::Selection>,
    /// The unit graph.
    pub units: crate::engine::Value<crate::plan::Units>,
    /// What lowers each action: the compile of each unit, then each run of a build script.
    pub actions: crate::engine::Value<crate::toolchain::Lowering>,
    /// The names that its units and actions hold as symbols.
    pub names: Arc<crate::model::Names>,
    /// The environment that the workspace declares for each action.
    pub env: Vec<(String, project::EnvValue)>,
    /// SR4004 when `RUSTFLAGS` is set: subrosa ignores it.
    pub ignored: Option<Diagnostic>,
    /// SR4027 for each crate that the docs of a doc request leave out for another crate of its name.
    pub warnings: Vec<Diagnostic>,
}

impl Planned {
    /// Check link prerequisites for a build preview. A caller that only inspects compiler arguments needs no SDK.
    pub(crate) fn check_linkers(&self) -> Result<(), Vec<Diagnostic>> {
        if let Some((_, host)) = self.actions.facts.first() {
            let names = self.names.read();
            for (index, unit) in self.units.units.iter().enumerate() {
                if unit.role != crate::plan::Role::Target
                    || !self.actions.final_link(&self.units, index)
                    || !unit.harness
                        && unit
                            .crate_types
                            .of(unit.kind)
                            .all(|kind| matches!(kind, "lib" | "rlib" | "staticlib"))
                {
                    continue;
                }
                let code = &self.units.codegen[unit.codegen.index()];
                if code.linker.is_none() && !project::selects_linker(code.flags(&names)) {
                    crate::toolchain::portable::prerequisite(names.text(unit.triple), &host.target)?;
                }
            }
        }
        Ok(())
    }
}

/// The units and actions that `plan` gives in `mode`, in the project containing `request.start`.
/// SR2001 when no toolchain is found, SR2002 when a probe fails, and SR4001 to SR4003 when the units cannot be
/// derived.
pub async fn plan(
    runtime: &rt::Context,
    request: &Request<'_>,
    plan: &crate::plan::Request,
    mode: crate::toolchain::Mode,
) -> Answer<Planned> {
    plan_since(runtime, request, (plan, None), mode).await
}

/// Plans the same affected work as a build from the given revision. It starts no action.
pub(crate) async fn plan_since(
    runtime: &rt::Context,
    request: &Request<'_>,
    (plan, since): (&crate::plan::Request, Option<&str>),
    mode: crate::toolchain::Mode,
) -> Answer<Planned> {
    Session::found(runtime, request, async |session, root| {
        // Keep proposed domain edits in this session. A preview cannot publish a project lock.
        session.engine.lend(crate::resolve::UpdateEdits::default());
        session.lend_resolves(request.locked);
        let root = session
            .lower(runtime, (request.start, request.locked), root.clone())
            .await?;
        let root = Root {
            deps: plan.deps,
            ..(*root).clone()
        };
        session.planned(runtime, request, &root, (plan, mode), since).await
    })
    .await
}

/// What derives the contexts of a [`Contexts`]: [`crate::plan::contexts`] or [`crate::plan::minimums`].
pub type Derive = fn(&Project, Option<&str>) -> Result<Vec<crate::plan::Context>, Vec<Diagnostic>>;

/// What `sr fmt` did.
#[derive(Debug)]
pub struct Fmt {
    /// The check of each crate root, after a rewrite when there was one.
    pub formats: crate::exec::Formats,
    /// Each crate root with a file that the formatter rewrote, relative to the root.
    pub rewritten: Vec<String>,
    /// The diff of each crate root that drifts, as `rustfmt --check` prints it.
    pub diffs: Vec<Vec<u8>>,
    /// SR1020 for each configuration of rustfmt above the root, which `cargo fmt` would read. With the native formatter,
    /// SR8203 for each configuration below it with keys without an effect, and SR9004 for each item that keeps its text.
    pub warnings: Vec<Diagnostic>,
}

/// `sr fmt`: the format check of each crate root of the project containing `request.start`, with the formatter that
/// `[format] engine` selects: the rustfmt of its toolchain, or the native one. Without `check`, it rewrites each file
/// that drifts, then checks again. A file that the formatter cannot read stops no other file. Its crate root holds the
/// error. With rustfmt, SR5001 when no store is configured.
pub async fn fmt(runtime: &rt::Context, request: &Request<'_>, check: bool) -> Answer<Fmt> {
    Session::found(runtime, request, async |session, root| {
        if *session.engine.get::<project::SelectsNative>(runtime, root).await? {
            return session.fmt_native(runtime, request, root, check).await;
        }
        let store = session.store("format")?;
        session.fmt(runtime, root, (&store, check)).await
    })
    .await
}

/// `sr fmt --stdin`: `text` formatted as `sr fmt` formats the file `path` of the project containing `request.start`:
/// with the formatter of the project, and the edition and the configuration of the crate root that holds `path`, in the
/// nearest directory above it. `path` is absolute and lexical, and a directory stands for a file in it. Outside a
/// project, the native formatter takes the nearest settings, with no store. The native formatter also gives its warnings
/// ([`Fmt::warnings`]). SR4003 when no crate root holds `path`, and with rustfmt SR5001 when no store is configured.
pub async fn fmt_text(
    runtime: &rt::Context,
    request: &Request<'_>,
    (path, text): (&Path, Vec<u8>),
) -> Answer<(crate::sys::rt::Bytes, Vec<Diagnostic>)> {
    let mut engine = Engine::new(runtime, request.env.clone());
    let mut cx = crate::engine::At {
        runtime,
        engine: &mut engine,
    };
    match project::buffer_settings(&mut cx, request.start).await {
        Ok(Some(settings)) => {
            return Answer::done(crate::project::fmt::format_buffer(runtime, (path, text), settings).await);
        }
        Err(errors) => return Answer::failed(errors),
        Ok(None) => {}
    }
    Session::found(runtime, request, async |session, root| {
        if *session.engine.get::<project::SelectsNative>(runtime, root).await? {
            return session.fmt_text_native(runtime, root, (path, text)).await;
        }
        let store = session.store("format")?;
        let text = session.fmt_text(runtime, (root, &store), (path, text)).await?;
        Ok((text, Vec::new()))
    })
    .await
}

/// What `sr lock` did: the lock of each domain, and each resolve that wrote one.
#[derive(Debug)]
pub struct Locks {
    /// The file and the lock of each domain, in the order of the domains.
    pub locks: Vec<(String, crate::engine::Value<crate::format::lock::Lock>)>,
    /// What each resolve wrote.
    pub report: crate::resolve::Report,
}

/// The lock of each domain of the project containing `request.start`: replayed when it holds the inputs
/// of its domain, else resolved and written. With `--locked`, a lock that needs a change is SR6008. SR6006 means this
/// machine cannot read metadata. SR6007 means the lock cannot be read. SR6009 means the lock cannot be written.
/// SR6010 means the requirements have no solution.
pub async fn lock(runtime: &rt::Context, request: &Request<'_>) -> Answer<Locks> {
    Session::found(runtime, request, async |session, root| {
        session
            .locks::<crate::resolve::Locked>(runtime, root, request.locked, None)
            .await
    })
    .await
}

/// The full revision of each short `rev` in `wanted`. Each input gives a URL and the written
/// revision. Resolution uses this machine's git and the store that the machine keys of `request` name. SR5001 with no
/// store.
///
/// # Errors
///
/// SR5001, the errors of the URL of a source, and those of git and of the commits API of GitHub.
pub async fn revisions(
    runtime: &rt::Context,
    request: &Request<'_>,
    wanted: &[(String, String)],
) -> Result<Vec<(String, String)>, Vec<Diagnostic>> {
    let machine = machine_of(runtime, request).await?;
    let Some(store) = machine.store else {
        let error = Diagnostic::error(
            "SR5001",
            "no store is configured, so subrosa cannot resolve a short `rev`",
        )
        .help("set the `store` key to a directory, or write the full revision in each `rev`");
        return Err(vec![error]);
    };
    let net = Arc::new(crate::sys::net::client::Net::new(machine.net));
    let sources = crate::source::Sources::new(net, store, std::env::vars_os().collect());
    let mut full = Vec::new();
    for (url, short) in wanted {
        let origin = crate::vcs::Origin::parse(url, crate::vcs::Author::User).map_err(|error| vec![error])?;
        let revision = sources
            .expand(runtime, &origin, short)
            .await
            .map_err(|error| vec![error])?;
        full.push((url.clone(), revision.hex()));
    }
    Ok(full)
}

/// The domain locks of the project containing `request.start` after `sr update`. Each lock
/// resolves again without preferences for packages that `update` names. An empty `update` removes all package
/// preferences. SR6012 when a named package is in no lock. The other errors are those of [`lock`].
pub async fn update(runtime: &rt::Context, request: &Request<'_>, update: &crate::resolve::Update) -> Answer<Locks> {
    Session::found(runtime, request, async |session, root| {
        session
            .locks::<crate::resolve::Locked>(runtime, root, false, Some(update))
            .await
    })
    .await
}

/// Lists each package that a scheduled update can move and the RustSec advisories of its locked versions.
pub(crate) async fn update_list(runtime: &rt::Context, request: &Request<'_>) -> Answer<String> {
    Session::found(runtime, request, async |session, root| {
        let locks = session
            .locks::<crate::resolve::Replayed>(runtime, root, true, None)
            .await?;
        let mut packages = std::collections::BTreeMap::<String, std::collections::BTreeSet<_>>::new();
        for (_, lock) in &locks.locks {
            for record in lock.records() {
                if let Some((name, _, source)) = crate::resolve::identity_of(&record.identity)
                    && !matches!(source, project::Source::Path(_))
                {
                    let versions = packages.entry(name).or_default();
                    if source.is_crates_io() {
                        versions.insert(&record.version);
                    }
                }
            }
        }
        let issues = if packages.values().any(|v| !v.is_empty()) {
            Some(session.advisories(runtime, root).await?)
        } else {
            None
        };
        let mut out = crate::format::json::Writer::new();
        out.object_start();
        for (name, versions) in packages {
            out.key(&name);
            out.array_start();
            let mut seen = std::collections::BTreeSet::new();
            for (_, issue, _) in issues.iter().flat_map(|index| index.matching(&name)) {
                if !issue.toolchain
                    && versions.iter().any(|version| issue.affects(version, None, None))
                    && seen.insert(&issue.id)
                {
                    out.string(&issue.id);
                }
            }
            out.array_end();
        }
        out.object_end();
        Ok(out.finish())
    })
    .await
}

/// Applies one advisory with the same resolver and policy as a named update.
pub(crate) async fn repair(runtime: &rt::Context, request: &Request<'_>, id: &str) -> Answer<Locks> {
    Session::found(runtime, request, async |session, root| {
        let snapshot = session.advisories(runtime, root).await?;
        let mut matches = snapshot
            .indexes()
            .flat_map(|(_, records)| records)
            .filter(|issue| !issue.toolchain && issue.id == id);
        let issue = matches.next().ok_or_else(|| {
            vec![Diagnostic::error(
                "SR0004",
                format!("the advisory set has no package advisory `{id}`"),
            )]
        })?;
        if matches.any(|other| other != issue) {
            return Err(vec![
                Diagnostic::error("SR6019", format!("the sources disagree on the repair for `{id}`"))
                    .help("review each affected range and select a version that fixes every finding"),
            ]);
        }
        let update = crate::resolve::Update {
            tool: false,
            names: vec![issue.package.clone()],
            precise: Some(crate::resolve::Precise::Advisory(Arc::new(issue.clone()))),
        };
        session
            .locks::<crate::resolve::Replayed>(runtime, root, true, Some(&update))
            .await
    })
    .await
}

/// What `sr fetch` did. The store holds its inputs for builds of the project.
#[derive(Debug)]
pub struct Fetch {
    /// The lock of each domain, as for `sr lock`.
    pub locks: Locks,
    /// The tree of each registry package of each lock.
    pub sources: usize,
    /// The `rustc` and the standard library of the host and of each declared target of a toolchain that subrosa installs.
    pub components: usize,
}

/// What `sr vendor` did.
#[derive(Debug)]
pub struct Vendor {
    /// The lock of each domain, as for `sr lock`.
    pub locks: Locks,
    /// The tree of each registry package of each lock.
    pub sources: usize,
    /// The index files and the archives that the vendor directory lacked.
    pub fetched: usize,
    /// The directory that a new `[vendor]` table of the root `subrosa.toml` names, where the root declared none.
    pub declared: Option<String>,
}

/// The domain locks of the project containing `request.start`, as a plan reads them, then the vendor directory.
/// That directory holds each lock's registry sources in the fixture registry layout. A root with no
/// `[vendor]` table gets one that names `vendor`, so each build reads the directory with no step on each machine. The
/// errors are those of [`lock`], SR4008 for an archive of other bytes, and SR4009 for a directory that cannot be
/// written.
pub async fn vendor(runtime: &rt::Context, request: &Request<'_>) -> Answer<Vendor> {
    Session::found(runtime, request, async |session, root| {
        session.vendor(runtime, root, request.locked).await
    })
    .await
}

/// The domain locks of the project containing `request.start`, as a plan reads them. Then, each source and toolchain
/// component that a project build can need. Each missing input downloads into the store. A lock that holds the inputs
/// replays without an index read, even before the store checks its bytes. Each tree verifies against
/// its lock checksum. The next build checks each edge that it reads. The errors are those of [`lock`], each tree that
/// no download gives, and each toolchain component that the install lacks.
pub async fn fetch(runtime: &rt::Context, request: &Request<'_>) -> Answer<Fetch> {
    Session::found(runtime, request, async |session, root| {
        match session
            .locks::<crate::resolve::Replayed>(runtime, root, request.locked, None)
            .await
        {
            Ok(locks) => (session.engine.get::<crate::plan::Fetched>(runtime, root).await)
                .map(|fetched| {
                    let (sources, components) = *fetched;
                    Fetch {
                        locks,
                        sources,
                        components,
                    }
                })
                .map_err(|errors| errors.to_vec()),
            Err(errors) => Err(errors),
        }
    })
    .await
}

/// Why each record of the package `name` is in the lock of its domain, and why it has its version.
/// Each lock is current first, as for `sr lock`. SR6012 when no lock holds the package. The other errors are
/// those of [`lock`].
pub async fn why(runtime: &rt::Context, request: &Request<'_>, name: &str) -> Answer<Vec<crate::resolve::Why>> {
    Session::found(runtime, request, async |session, root| {
        session.lend_resolves(request.locked);
        session.why(runtime, root, name).await
    })
    .await
}

/// The lock file and the inventory of each domain of the project containing `request.start`. Each lock is
/// current first. A lock that holds the inputs replays without an index read, as for [`fetch`]. The errors are those of
/// [`lock`], and SR0004 when `only` names no lock file of the project, before any lock changes.
pub async fn inventory(
    runtime: &rt::Context,
    request: &Request<'_>,
    only: Option<&str>,
) -> Answer<Vec<(String, crate::resolve::inventory::Inventory)>> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Answer::failed(errors),
    };
    let found = project::find(runtime, &mut session.engine, &start).await;
    let (result, resolved) = match &found {
        Ok(root) => match session.inventories(runtime, root, (request.locked, only)).await {
            Ok((inventories, resolved)) => (Ok(inventories), resolved),
            Err(errors) => (Err(errors), Vec::new()),
        },
        Err(errors) => (Err(errors.clone()), Vec::new()),
    };
    (session.answer(runtime, found.ok().as_deref(), request.explain, (result, resolved))).await
}

/// The changes from resolving each lock of the project containing `request.start`. Gives
/// each changed input and each move, or states that the lock replays. It writes nothing. The errors are those of
/// [`lock`].
pub async fn draft(runtime: &rt::Context, request: &Request<'_>) -> Answer<Vec<crate::resolve::Resolved>> {
    Session::found(runtime, request, async |session, root| {
        session.drafts(runtime, root).await
    })
    .await
}

/// The tools that the root manifest declares, in manifest order.
pub async fn tool_names(runtime: &rt::Context, request: &Request<'_>) -> Answer<Vec<String>> {
    Session::found(runtime, request, async |session, root| {
        let tools = session.engine.get::<project::ProjectTools>(runtime, root).await?;
        let names = session.engine.names().read();
        Ok(tools
            .iter()
            .map(|(spec, ..)| names.text(spec.name).to_owned())
            .collect())
    })
    .await
}

/// The binary or example that a run selects.
#[derive(Debug, Default)]
pub struct Named {
    /// The binary to run.
    pub bin: Option<String>,
    /// The example to run.
    pub example: Option<String>,
}

/// Builds the selected binary and gives what runs it. `named` selects a binary or example.
/// Otherwise, exactly one root package's `default-run` selects it. Otherwise, the root packages must have one binary.
/// The plan holds only that crate as its root. SR4006 means the root packages have no matching crate or have several.
/// It also means the package lacks a feature that the crate's `requires` names. No program comes from a build that
/// failed. The other errors are those of [`execute`].
pub async fn run(
    runtime: &rt::Context,
    request: &Request<'_>,
    plan: &crate::plan::Request,
    named: &Named,
    (fail_fast, feed): (bool, Option<Arc<crate::exec::Feed>>),
) -> Answer<(Build, Option<crate::exec::Run>)> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Answer::failed(errors),
    };
    // On Unix the program takes the place of subrosa, and a sweep that subrosa starts would be a child of the program.
    session.collect = cfg!(not(unix));
    let store = match session.store("build") {
        Ok(store) => store,
        Err(errors) => return Answer::failed(errors),
    };
    let found = (session.build_root(runtime, &start, (crate::toolchain::Mode::Build, request.locked))).await;
    let result = match &found {
        Ok(root) => {
            session.lend_resolves(request.locked);
            let ran = session
                .run(runtime, request, root, (plan, named, store), (fail_fast, feed))
                .await;
            (ran, session.resolved().resolved)
        }
        Err(errors) => (Err(errors.clone()), Vec::new()),
    };
    (session.answer(runtime, found.ok().as_deref(), request.explain, result)).await
}

/// The count of the fuzz crates of the members of the project containing `request.start`, and of those with an input.
/// Each corpus reads as the replay reads it. An input that the replay refuses (SR5064)
/// counts, so that the replay gives that error.
pub async fn fuzzed(runtime: &rt::Context, request: &Request<'_>) -> Answer<(usize, usize)> {
    Session::found(runtime, request, async |session, root| {
        corpora(session, runtime, root).await
    })
    .await
}

/// The count of [`fuzzed`] for the project at `root`.
async fn corpora(session: &mut Session, runtime: &rt::Context, root: &Root) -> Result<(usize, usize), Vec<Diagnostic>> {
    let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
    let (mut crates, mut held) = (0, 0);
    for package in members(&project, &[])? {
        let dir = crate::sys::fs::slashed(&package.dir);
        let fuzz: Vec<String> = (package.crates.iter())
            .filter(|krate| krate.kind == project::CrateKind::Fuzz)
            .map(|krate| project.names.read().text(krate.name).to_owned())
            .collect();
        for krate in fuzz {
            let corpus = crate::exec::corpus(&root.dir, &dir, &krate);
            let listed = session.engine.get::<inputs::DirEntries>(runtime, &corpus).await?;
            crates += 1;
            held += usize::from(!crate::exec::inputs(listed.as_ref().as_ref()).is_ok_and(|inputs| inputs.is_empty()));
        }
    }
    Ok((crates, held))
}

/// The members of `project` that `names` selects, or each member when `names` is empty. SR4003 for a name of no member.
/// The plan reports the same error, but a selection before the plan reports it first.
fn members(project: &Project, names: &[String]) -> Result<Vec<Value<project::Package>>, Vec<Diagnostic>> {
    let (mut packages, mut members) = (Vec::new(), Vec::new());
    for package in &project.packages {
        let package = package.decode()?;
        let name = project.names.read().text(package.name).to_owned();
        if names.is_empty() || names.contains(&name) {
            packages.push(package);
        }
        members.push(name);
    }
    if let Some(name) = names.iter().find(|name| !members.contains(name)) {
        return Err(vec![Diagnostic::error(
            "SR4003",
            format!("no member is named `{name}`"),
        )]);
    }
    Ok(packages)
}

/// The `#![feature(..)]` attribute of each root unit of `units` whose crate needs a nightly compiler, in the order of the
/// units, when the build toolchain is not `nightly`. No required context checks such a crate: rustc of
/// another channel refuses the attribute, also under Cargo. On a nightly toolchain each unit has none.
///
/// # Errors
///
/// The errors of the read of a crate root.
pub(super) async fn unstable(
    engine: &mut Engine,
    runtime: &rt::Context,
    root: &Root,
    (units, nightly): (&crate::plan::Units, bool),
) -> Result<Vec<Option<String>>, Vec<Diagnostic>> {
    let mut unstable = vec![None; units.units.len()];
    if nightly {
        return Ok(unstable);
    }
    for &at in &units.roots {
        let path = units.units[at.index()].member_root(&root.dir, &engine.names().read());
        if let Some(path) = path {
            unstable[at.index()].clone_from(&engine.get::<project::CratePrelude>(runtime, &path).await?.1);
        }
    }
    Ok(unstable)
}

/// The SR4022 warning of `unit`, a root crate for a nightly compiler (see [`unstable`]). Its crate prelude holds
/// `attribute`, so no required context of `toolchain` checks it.
pub(super) fn unchecked(
    names: &Interner,
    unit: &crate::plan::Unit,
    (attribute, toolchain): (&str, &Toolchain),
) -> Diagnostic {
    let (krate, package) = (names.text(unit.krate), names.text(unit.package));
    let message = format!(
        "crate `{krate}` ({}) of package `{package}` needs a nightly compiler, so no required context checks it",
        unit.kind.as_str()
    );
    let release = &toolchain.release;
    (Diagnostic::warning("SR4022", message))
        .note(format!(
            "its crate prelude holds `{attribute}`, and rustc {release} is not a nightly compiler"
        ))
        .help("check the crate with a nightly toolchain, or remove the attribute")
}

/// The kind and name of the crate that `sr run` runs from `packages`. `named` selects it
/// first. Otherwise, exactly one package's `default-run` selects it. Otherwise, `packages` must have one binary.
/// SR4006 when there is no such crate, or more than one.
fn selected(
    packages: &[Value<project::Package>],
    names: &Interner,
    named: &Named,
) -> Result<(CrateKind, String), Diagnostic> {
    let (kind, wanted) = match (&named.bin, &named.example) {
        (Some(_), Some(_)) => {
            let error = Diagnostic::error(
                "SR4006",
                "`--bin` and `--example` name two crates, and `sr run` runs one",
            );
            return Err(error);
        }
        (None, Some(example)) => (CrateKind::Example, Some(example.as_str())),
        (bin, None) => (CrateKind::Bin, bin.as_deref()),
    };
    let defaults: Vec<&str> = (packages.iter())
        .filter_map(|package| package.default_run.map(|name| names.text(name)))
        .collect();
    let wanted = wanted.or(match defaults.as_slice() {
        [one] => Some(*one),
        _ => None,
    });
    let crates: Vec<&str> = (packages.iter().flat_map(|package| &package.crates))
        .filter(|krate| krate.kind == kind && krate.crate_types.0.is_empty())
        .map(|krate| names.text(krate.name))
        .collect();
    let found = crates
        .iter()
        .filter(|name| wanted.is_none_or(|wanted| wanted == **name))
        .count();
    let what = if kind == CrateKind::Bin { "binary" } else { "example" };
    let error = match (found, wanted) {
        (1, _) => {
            return Ok((
                kind,
                wanted
                    .or_else(|| crates.first().copied())
                    .unwrap_or_default()
                    .to_owned(),
            ));
        }
        (0, Some(wanted)) => {
            if let Some(krate) = packages
                .iter()
                .flat_map(|package| &package.crates)
                .find(|krate| krate.kind == kind && names.text(krate.name) == wanted)
            {
                let types = krate.crate_types.0.join(", ");
                return Err(Diagnostic::error(
                    "SR4006",
                    format!("example `{wanted}` builds {types} and has no executable"),
                )
                .help("build the example with `sr build --kind example`"));
            }
            Diagnostic::error("SR4006", format!("no root package has the {what} `{wanted}`"))
        }
        (0, None) => Diagnostic::error("SR4006", format!("no root package has a {what} to run")),
        (_, _) => Diagnostic::error(
            "SR4006",
            format!("the root packages have {found} crates that `sr run` can run"),
        )
        .help("name one with `--bin`, `--example`, or `-p`, or set `default-run` in `[package]`"),
    };
    let listed: Vec<String> = crates.iter().map(|name| format!("`{name}`")).collect();
    Err(match listed.is_empty() {
        true => error,
        false => error.note(format!("the {what} crates of the root packages: {}", listed.join(", "))),
    })
}

/// The newest event log of the workspace: the last build that ran. SR5001 when no store is configured,
/// and SR5007 when no event log of the workspace reads.
pub async fn last_build(runtime: &rt::Context, request: &Request<'_>) -> Answer<events::Log> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Answer::failed(errors),
    };
    let found = project::find(runtime, &mut session.engine, &start).await;
    let result = match (&found, &session.storage.dir) {
        (Err(errors), _) => Err(errors.clone()),
        (Ok(_), None) => Err(vec![Diagnostic::error(
            "SR5001",
            "no store is configured, so no build has an event log",
        )]),
        (Ok(root), Some(dir)) => {
            let (dir, buffers) = (
                dir.join(crate::store::workspace(&root.dir)).join("events"),
                runtime.buffers().clone(),
            );
            let newest = runtime.blocking(0, move || newest(&dir, &buffers)).await;
            newest.map_err(|error| vec![error])
        }
    };
    (session.answer(runtime, found.ok().as_deref(), request.explain, (result, Vec::new()))).await
}

/// The host and `target` facts of the toolchain that the project at `root` selects.
async fn platforms(
    runtime: &rt::Context,
    engine: &mut Engine,
    root: &Root,
    target: &str,
) -> Result<Platforms, Vec<Diagnostic>> {
    let selection = (*engine.get::<project::Selected>(runtime, root).await?).clone();
    let host = engine.get::<Find>(runtime, &selection).await?.host.clone();
    let host = (*engine.get::<Target>(runtime, &(selection.clone(), host, None)).await?).clone();
    let target = (*engine
        .get::<Target>(runtime, &(selection, target.to_owned(), None))
        .await?)
        .clone();
    Ok(Platforms { host, target })
}

/// The effective value and origin of each configuration key, and the network driver of this host where the key
/// `net-driver` does not choose it. SR1016 for an unknown key, and SR1001 when the config file is not valid.
pub async fn config(runtime: &rt::Context, request: &Request<'_>) -> Answer<Vec<Setting>> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Answer::failed(errors),
    };
    let result = session
        .engine
        .get::<Config>(runtime, &config::file(&request.env.vars))
        .await
        .and_then(|settings| {
            let mut settings = (*settings).clone();
            config::apply(&mut settings, request.set)?;
            // A driver that cannot be made fails the first request, which names the error.
            if !session.net.readiness
                && let Ok(driver) = session.net.driver()
            {
                let kind = driver.kind();
                let origin = (kind.refused()).map_or(config::Origin::Default, |error| {
                    config::Origin::Fallback(format!("io_uring failed: {error}"))
                });
                config::set_value(&mut settings, "net-driver", kind.name().to_owned(), origin);
            }
            Ok(settings)
        });
    let root = project::find(runtime, &mut session.engine, &start).await.ok();
    (session.answer(runtime, root.as_deref(), request.explain, (result, Vec::new()))).await
}

/// The toolchain that the project containing `request.start` selects. SR2001 when there is none,
/// and SR2002 when its probe fails.
pub async fn toolchain(runtime: &rt::Context, request: &Request<'_>) -> Answer<Toolchain> {
    Session::found(runtime, request, async |session, root| {
        let selection = session.engine.get::<project::Selected>(runtime, root).await?;
        (session.engine.get::<Find>(runtime, &selection).await).map(|toolchain| (*toolchain).clone())
    })
    .await
}

impl<T> Answer<T> {
    /// The answer of a command that runs no engine: `result`, with no state.
    pub(super) fn done(result: Result<T, Vec<Diagnostic>>) -> Self {
        Self {
            result,
            ..Self::failed(Vec::new())
        }
    }

    pub(super) fn failed(errors: Vec<Diagnostic>) -> Self {
        Self {
            result: Err(errors),
            warnings: Vec::new(),
            run: Run {
                state: State::Off,
                moved: None,
                recomputed: Vec::new(),
                reread: Vec::new(),
                statted: 0,
                read: 0,
                parsed: 0,
            },
            resolved: Vec::new(),
        }
    }

    /// The answer with `map` applied to its facts.
    pub fn map<U>(self, map: impl FnOnce(T) -> U) -> Answer<U> {
        Answer {
            result: self.result.map(map),
            warnings: self.warnings,
            run: self.run,
            resolved: self.resolved,
        }
    }
}

#[cfg(test)]
mod tests;
