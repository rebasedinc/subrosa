//! One engine run with its state file: a session, from its load to its close.

use super::{
    Answer, Build, Fmt, Held, INLINE_NODES, Locks, Named, Planned, Refused, Request, Run, State, Storage, Vendor,
    accept, discard, log, machine, members, recover, save, selected, stale, state, state_path, unsaved,
};
use crate::{
    diagnostic::Diagnostic,
    engine::{Engine, Value, Work, inputs},
    format::events,
    project::{self, CrateKind, Root},
    sys::{fs::Edit, rt},
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// The options of the build of [`Session::built`]: `--fail-fast`, the reader of its events, and the store operation of
/// its command.
type Options = (RunOptions, Arc<crate::exec::Shared>);

/// `--fail-fast`, the reader of the events, and what `sr test` asks of the run units.
pub(super) type RunOptions = (bool, Option<Arc<crate::exec::Feed>>, Option<crate::exec::Tests>);

/// The install of the components of a toolchain that the store lacks, which an operation that builds runs beside its
/// plan: the dist, the SHA-256 of the channel manifest and the components, and the sender whose drop at the end
/// of the install ends the wait of `Find`.
type Install = (
    crate::source::Location,
    (crate::digest::Sha256, Vec<crate::toolchain::Component>),
    rt::Sender<()>,
);

/// One engine run with its state file.
pub(in crate::ops) struct Session {
    pub(in crate::ops) engine: Engine,
    pub(super) storage: Storage,
    state: State,
    /// The configured most tokens of a build.
    jobs: Option<usize>,
    /// The trust and the driver of the client of the network.
    pub(super) net: crate::sys::net::client::Config,
    /// The client of the network, which the engine shares.
    pub(in crate::ops) client: Arc<crate::sys::net::client::Net>,
    /// The store operation of the command, from its first use to the close of the session.
    shared: Option<Arc<crate::exec::Shared>>,
    /// The budgets of the store, and the `--set` options of the command, which a sweep at its close takes.
    pub(in crate::ops) budget: crate::store::Budgets,
    set: Vec<(String, String)>,
    /// Whether the close starts a sweep that is due.
    pub(in crate::ops) collect: bool,
    /// The holder that takes the session at its close, for the next command of `sr ci`.
    held: Option<Held>,
    /// The digest of each diagnostic of rustc that a build of a held session gave. A later build of `sr ci` gives it as a
    /// repeat, so the output of `sr ci` shows it once.
    seen: crate::model::hash::FastSet<crate::digest::B3>,
    /// What the recovery of the edit sets of dead commands at the start found. A held session keeps it for
    /// [`Held::close`].
    recovered: Option<Diagnostic>,
    /// The absolute directory that the command starts in. A plain build takes the member that holds it.
    start: PathBuf,
    /// Shared locks keep each workspace state in this store until the command closes (disk spec D7).
    active: Vec<(PathBuf, crate::sys::fs::Lock)>,
    /// Target locks survive all builds of a held session, including test bundles.
    targets: Vec<(PathBuf, crate::sys::fs::Lock)>,
    /// The import report of the lowering of a trial, by class ([`crate::project::import::ordered`]).
    trial_report: Vec<Diagnostic>,
}

impl Session {
    /// The session for `request`, and the absolute directory it starts in.
    pub(in crate::ops) async fn start(
        runtime: &rt::Context,
        request: &Request<'_>,
    ) -> Result<(Self, PathBuf), Vec<Diagnostic>> {
        if let Some((mut session, _)) = request.held.and_then(Held::take) {
            session.held = request.held.cloned();
            session.engine.count_into(Arc::clone(request.counts));
            let start = std::path::absolute(request.start).unwrap_or_else(|_| request.start.to_path_buf());
            session.start.clone_from(&start);
            return Ok((session, start));
        }
        let (start, set) = (request.start.to_path_buf(), request.set.to_vec());
        let env = request.env.without_tokens();
        let buffers = runtime.buffers().clone();
        let (storage, loaded, start, env, set, mut machine, active) = runtime
            .blocking(0, move || -> Result<_, Vec<Diagnostic>> {
                let machine = machine(&env, &set, &buffers)?;
                let start = std::path::absolute(&start).unwrap_or(start);
                let (storage, loaded) = Storage::open(machine.store.clone(), &start);
                // Hold existing workspace states before headroom collection. New states take the lock before publication.
                let active = (storage.seen.iter())
                    .filter_map(|(path, ..)| path.parent().filter(|dir| dir.is_dir()))
                    .map(|dir| crate::store::activity(dir).map(|lock| (dir.to_path_buf(), lock)))
                    .collect::<io::Result<Vec<_>>>()
                    .map_err(|error| vec![crate::ops::store::failed(&error)])?;
                Ok((storage, loaded, start, env, set, machine, active))
            })
            .await?;
        // The edit set of a command that died goes back before any read of the workspace, under the lock of the
        // workspace.
        let mut recovered = None;
        for (path, root, _) in &storage.seen {
            let Some(state) = path.parent().map(Path::to_path_buf) else {
                continue;
            };
            recovered = recover(runtime, root.clone(), state).await;
            if recovered.is_some() {
                break;
            }
        }
        // A state that does not load takes a second copy of the environment for its new engine.
        let fresh = |path, reason| {
            (
                Engine::new(runtime, request.env.without_tokens()),
                State::Discarded(path, reason),
            )
        };
        let (mut engine, state) = match loaded {
            Some((path, file, size)) => {
                match Engine::load(runtime, file, size, &storage.build, project::QUERIES, env).await {
                    // Earlier-boot state can name crash-lost outputs while an operation from that boot has an
                    // unfinished flush.
                    Ok(engine)
                        if Some(engine.boot()) != crate::sys::fs::boot()
                            && let Some(store) = storage.store.clone().map(crate::store::Store::new)
                            && runtime.blocking(0, move || store.unflushed_before_boot()).await =>
                    {
                        fresh(path, state::Discard::Boot.to_string())
                    }
                    Ok(engine) => (engine, State::Loaded(path)),
                    Err(reason) => fresh(path, reason.to_string()),
                }
            }
            None => (
                Engine::new(runtime, env),
                if storage.dir.is_some() {
                    State::Fresh
                } else {
                    State::Off
                },
            ),
        };
        engine.count_into(Arc::clone(request.counts));
        if let Some(store) = &storage.store {
            engine.share(store.clone());
        }
        let budget = machine.budget;
        let client = machine.lend(&mut engine, request.env);
        let mut session = Self {
            engine,
            storage,
            state,
            jobs: machine.jobs,
            net: machine.net,
            client,
            shared: None,
            budget,
            set,
            collect: true,
            held: request.held.cloned(),
            seen: crate::model::hash::FastSet::default(),
            recovered,
            start: start.clone(),
            active,
            targets: Vec::new(),
            trial_report: Vec::new(),
        };
        // The command holds its store operation from here to its close. A store that cannot begin one now begins it at
        // its first write, which then reports the error. The filesystems of the store and the workspace need headroom
        // first.
        let store = session.storage.store.clone().map(crate::store::Store::new);
        // The last use of the workspace is now, to the hour. Its activity lock keeps it live, also for a sweep of headroom.
        if let (Some(_), State::Loaded(path) | State::Discarded(path, _)) = (&store, &session.state) {
            let root = path.with_file_name("root");
            runtime.blocking(0, move || used(&root)).await;
        }
        crate::ops::store::headroom(runtime, (store.as_ref(), &start), budget, request).await?;
        if let Some(store) = store {
            let shared = session.operation(&store);
            drop(runtime.blocking(0, move || shared.begin()).await);
            // The command reaches the items of its state with no lookup by name, so it takes them back from each batch
            // that its operation read.
            if store.pinned() && matches!(session.state, State::Loaded(_)) {
                let watched = crate::ops::store::reached(runtime, &mut session.engine).await;
                runtime.blocking(0, move || store.hold_reached(&watched)).await;
            }
        }
        Ok((session, start))
    }

    /// Protects the state directory before a command writes its first file there.
    pub(in crate::ops) async fn hold_state(&mut self, runtime: &rt::Context, dir: &Path) -> io::Result<()> {
        if !self.active.iter().any(|(held, _)| held == dir) {
            let dir = dir.to_path_buf();
            let held = runtime
                .blocking(0, move || crate::store::activity(&dir).map(|lock| (dir, lock)))
                .await?;
            self.active.push(held);
        }
        Ok(())
    }

    /// Finds the workspace before planning. A build can then use the same relative output path on its first compile.
    pub(super) async fn build_root(
        &mut self,
        runtime: &rt::Context,
        start: &Path,
        (mode, locked): (crate::toolchain::Mode, bool),
    ) -> Result<crate::engine::Value<Root>, Vec<Diagnostic>> {
        let root = project::find(runtime, &mut self.engine, start).await?;
        let root = self.lower(runtime, (start, locked), root).await?;
        // A held CI session uses one input capture across commands.
        if mode == crate::toolchain::Mode::Build && self.held.is_none() {
            let out = root.out();
            // An existing entry or a refusal leaves output placement to its owner. A read-only library can use the store.
            if runtime.blocking(0, move || std::fs::create_dir(out).is_ok()).await {
                self.engine.next_revision();
                if *project::find(runtime, &mut self.engine, start).await? != *root {
                    return Err(vec![stale(&root.anchor(), Some(&root.dir))]);
                }
            }
        }
        Ok(root)
    }

    /// Lowers the Cargo workspace of the trial at `root` into its own native files (overview §3.3, "Trial"), under
    /// `--locked` when `locked` holds. Gives the root that a new revision finds from `start` when the lowering wrote a
    /// file, so the next reads take those files.
    pub(in crate::ops) async fn lower(
        &mut self,
        runtime: &rt::Context,
        (start, locked): (&Path, bool),
        root: crate::engine::Value<Root>,
    ) -> Result<crate::engine::Value<Root>, Vec<Diagnostic>> {
        if root.trial.is_none() {
            return Ok(root);
        }
        let (lines, wrote) = crate::ops::import::trial_native(runtime, &mut self.engine, &root, locked).await?;
        self.trial_report = crate::project::import::ordered(lines);
        if !wrote {
            return Ok(root);
        }
        self.engine.next_revision();
        project::find(runtime, &mut self.engine, start).await
    }

    /// Runs the actions of `plan` in `mode` for the project at `root`, through `store`.
    /// Enables `--fail-fast` when `fail_fast` holds. Also sends each event to `feed`. A build in `build` mode that
    /// succeeds gives its final artifacts.
    pub(in crate::ops) async fn build(
        &mut self,
        runtime: &rt::Context,
        request: &Request<'_>,
        root: &Root,
        (plan, mode, store): (&crate::plan::Request, crate::toolchain::Mode, PathBuf),
        (fail_fast, feed, mut tests): RunOptions,
    ) -> Result<Build, Vec<Diagnostic>> {
        // A trial whose input changes while it builds, such as the `Cargo.lock` that a `cargo build` beside it writes,
        // lowers again and builds again, once (task 05-2, acceptance 5). A trial runs no bundle, so its tests come
        // back in the report. A new lowering that changes the root keeps SR5032.
        // CI keeps one input capture for every check. A fresh revision here would discard the earlier check's inputs.
        let mut again = root.trial.is_some() && self.held.is_none();
        loop {
            // The plan reports each error of the toolchain. The command has one store operation, which the close of
            // the session ends.
            let (installed, shared) = self.early(runtime, root, &store).await;
            let options = ((fail_fast, feed.clone(), tests), shared);
            let built = self.built(runtime, request, root, (plan, mode, store.clone()), options);
            let mut build = rt::both(installed, built).await.1?;
            if !again || build.stale.is_none() || !self.lowered_again(runtime, (root, request.locked)).await? {
                return Ok(build);
            }
            again = false;
            tests = build.report.tests.take();
        }
    }

    /// Lowers the trial at `root` again in a new revision, after an input of it changed while it built, under `--locked`
    /// when `locked` holds. Whether the new lowering gives the same root, so the plan of the build serves again.
    async fn lowered_again(
        &mut self,
        runtime: &rt::Context,
        (root, locked): (&Root, bool),
    ) -> Result<bool, Vec<Diagnostic>> {
        self.engine.next_revision();
        let start = self.start.clone();
        let found = project::find(runtime, &mut self.engine, &start).await?;
        Ok(found.trial.is_some() && *self.lower(runtime, (&start, locked), found).await? == *root)
    }

    /// The start directory of the command, relative to `root`: empty at the root.
    pub(super) fn here(&self, root: &Root) -> &Path {
        self.start.strip_prefix(&root.dir).unwrap_or_else(|_| Path::new(""))
    }

    /// The absolute start directory of the command.
    pub(in crate::ops) fn start_dir(&self) -> &Path {
        &self.start
    }

    /// The answer of `run` on the project that holds `request.start`, in a new session that ends with the answer
    /// ([`Session::answer`]). An error of the start or of the find ends the answer. The answer holds what each resolve of
    /// `run` wrote, when `run` lends their settings ([`Session::lend_resolves`]).
    pub(in crate::ops) async fn found<T>(
        runtime: &rt::Context,
        request: &Request<'_>,
        run: impl AsyncFnOnce(&mut Self, &Value<Root>) -> Result<T, Vec<Diagnostic>>,
    ) -> Answer<T> {
        match Self::start(runtime, request).await {
            Ok((session, _)) => session.on(runtime, request, run).await,
            Err(errors) => Answer::failed(errors),
        }
    }

    /// [`Session::found`] for a command that does `work` with the store, which `run` takes. SR5001 without a store ends
    /// the answer before the find ([`Session::store`]).
    pub(in crate::ops) async fn stored<T>(
        runtime: &rt::Context,
        request: &Request<'_>,
        work: &str,
        run: impl AsyncFnOnce(&mut Self, &Value<Root>, PathBuf) -> Result<T, Vec<Diagnostic>>,
    ) -> Answer<T> {
        let session = match Self::start(runtime, request).await {
            Ok((session, _)) => session,
            Err(errors) => return Answer::failed(errors),
        };
        match session.store(work) {
            Ok(store) => (session.on(runtime, request, async |session, root| run(session, root, store).await)).await,
            Err(errors) => Answer::failed(errors),
        }
    }

    /// The answer of `run` on the project that holds the start of this session ([`Session::found`]).
    async fn on<T>(
        mut self,
        runtime: &rt::Context,
        request: &Request<'_>,
        run: impl AsyncFnOnce(&mut Self, &Value<Root>) -> Result<T, Vec<Diagnostic>>,
    ) -> Answer<T> {
        let found = project::find(runtime, &mut self.engine, &self.start).await;
        let result = match &found {
            Ok(root) => run(&mut self, root).await,
            Err(errors) => Err(errors.clone()),
        };
        let resolved = self.resolved().resolved;
        self.answer(runtime, found.ok().as_deref(), request.explain, (result, resolved))
            .await
    }

    /// Resolves the command's default before a plan or a recorded build takes the request as its key: the member that
    /// holds the start directory, else the default members of the root.
    pub(super) async fn scoped(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        mut plan: crate::plan::Request,
    ) -> Result<crate::plan::Request, Vec<Diagnostic>> {
        if plan.tool.is_some() || (!plan.project_defaults && plan.target.is_some()) {
            return Ok(plan);
        }
        let defaults = self.engine.get::<project::CommandDefaults>(runtime, root).await?;
        if plan.target.is_none() {
            plan.target.clone_from(&defaults.1);
        }
        if plan.project_defaults {
            let here = self.here(root).to_path_buf();
            // At the root, the default members need no load of the member manifests.
            let member = match here.as_os_str().is_empty() {
                true => None,
                false => project::load_in(runtime, &mut self.engine, root)
                    .await?
                    .0
                    .member_at(&here)?,
            };
            plan.packages = plan.root_packages(member, defaults.0.as_deref())?;
            plan.project_defaults = false;
        }
        Ok(plan)
    }

    /// Applies project defaults, then selects the roots that the revision can affect.
    pub(super) async fn affected(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        (plan, mode): (&crate::plan::Request, crate::toolchain::Mode),
        (since, work): (Option<&str>, crate::ops::since::Work),
    ) -> Result<(crate::plan::Request, Option<crate::ops::since::Selection>), Vec<Diagnostic>> {
        let plan = self.scoped(runtime, root, plan.clone()).await?;
        let Some(base) = since else { return Ok((plan, None)) };
        let store = self.store("build")?;
        let (selection, plan) = crate::ops::since::select(
            &mut self.engine,
            runtime,
            root,
            (&plan, mode, &store),
            (base, &mut None, work),
        )
        .await?;
        Ok((plan, Some(selection)))
    }

    /// The units and actions that `plan` gives in `mode` for the project at `root` (see [`plan`](super::plan)).
    pub(in crate::ops) async fn planned(
        &mut self,
        runtime: &rt::Context,
        request: &Request<'_>,
        root: &Root,
        (plan, mode): (&crate::plan::Request, crate::toolchain::Mode),
        since: Option<&str>,
    ) -> Result<Planned, Vec<Diagnostic>> {
        let (plan, selection) = self
            .affected(runtime, root, (plan, mode), (since, crate::ops::since::Work::Build))
            .await?;
        let units = (self.engine)
            .get::<crate::plan::Plan>(runtime, &crate::plan::Plan::key(root, &plan))
            .await?;
        let actions = (self.engine)
            .get::<crate::plan::Lowered>(runtime, &(root.clone(), plan, mode))
            .await?;
        let warnings = crate::plan::collisions(&units, &actions, &self.engine.names().read());
        let outline = self.engine.get::<project::Load>(runtime, root).await?;
        Ok(Planned {
            selection,
            env: outline.settings.env.clone(),
            units,
            actions,
            names: Arc::clone(self.engine.names()),
            ignored: request
                .env
                .vars
                .get("RUSTFLAGS")
                .and_then(|flags| project::ignored(flags)),
            warnings,
        })
    }

    /// The run of `sr fmt` for the project at `root` (see [`fmt`](super::fmt)).
    pub(super) async fn fmt(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        (store, check): (&Path, bool),
    ) -> Result<Fmt, Vec<Diagnostic>> {
        let key = (root.clone(), store.to_path_buf());
        let mut formats = self
            .traced_query::<crate::exec::Formatted>(runtime, (root, store), &key)
            .await
            .0?;
        let mut rewritten = Vec::new();
        if !check && formats.roots.iter().any(|format| format.drift.is_some()) {
            let shared = self.operation(&crate::store::Store::new(store.to_path_buf()));
            // The check ran rustfmt in the real path of the root, and the configuration of each crate root is below it.
            // On Windows, `root.dir` can keep an 8.3 name of the working directory.
            let manifest = (self.engine).get::<inputs::RealPath>(runtime, &root.anchor()).await?;
            let real = project::real_of(root, (*manifest).as_deref());
            rewritten = crate::exec::rewrite(runtime, &formats, (&real, &shared)).await?;
            // The rewrite changed files that this run read, so the check runs again in the next revision. A check that
            // is not tracked keys none of them, and runs again there too.
            self.engine.next_revision();
            formats = self
                .traced_query::<crate::exec::Formatted>(runtime, (root, store), &key)
                .await
                .0?;
        }
        let warnings: Vec<Diagnostic> = (project::RUSTFMT.above(&root.dir).into_iter())
            .map(|(_, warning)| warning)
            .collect();
        let held = crate::store::Store::new(store.to_path_buf());
        let diffs = (formats.roots.iter().filter_map(|format| format.drift))
            .map(|drift| std::fs::read(held.blob_path(&drift)).unwrap_or_default())
            .collect();
        Ok(Fmt {
            formats,
            rewritten,
            diffs,
            warnings,
        })
    }

    /// The text of [`fmt_text`](super::fmt_text) for the project at `root`, with the store at `store`.
    pub(super) async fn fmt_text(
        &mut self,
        runtime: &rt::Context,
        (root, store): (&Root, &Path),
        (path, text): (&Path, Vec<u8>),
    ) -> Result<crate::sys::rt::Bytes, Vec<Diagnostic>> {
        let formats = self
            .traced_query::<crate::exec::Configured>(runtime, (root, store), root)
            .await
            .0?;
        let file = path.strip_prefix(&root.dir).ok().map(crate::sys::fs::slashed);
        let Some(format) = file.and_then(|file| crate::exec::holder(&formats.roots, &file)) else {
            let message = format!("no crate root of the project holds `{}`", path.display());
            return Err(vec![
                Diagnostic::error("SR4003", message).help("format a file of a crate of a member"),
            ]);
        };
        let shared = self.operation(&crate::store::Store::new(store.to_path_buf()));
        // rustfmt runs in the real path of the root, as the check runs it, and the configuration is below it.
        let manifest = (self.engine).get::<inputs::RealPath>(runtime, &root.anchor()).await?;
        let real = project::real_of(root, (*manifest).as_deref());
        crate::exec::text(runtime, (&formats.rustfmt, format), (&real, &shared), text).await
    }

    /// The query `Q` at `key` of the project at `root`, whose runs are traced, with the store at `store`, in a store
    /// operation of its own, beside the install of its toolchain, and what its run reported.
    pub(in crate::ops) async fn traced_query<Q: crate::engine::Query>(
        &mut self,
        runtime: &rt::Context,
        (root, store): (&Root, &Path),
        key: &Q::Key,
    ) -> (
        Result<crate::engine::Value<Q::Value>, Vec<Diagnostic>>,
        crate::exec::Report,
    ) {
        let (installed, shared) = self.early(runtime, root, store).await;
        self.engine.lend(crate::exec::Report {
            jobs: self.jobs.unwrap_or_else(|| runtime.tokens().count()),
            operation: Some(shared),
            budget: Some(self.budget),
            ..Default::default()
        });
        let engine = &mut self.engine;
        let value = rt::both(installed, engine.get::<Q>(runtime, key)).await.1;
        (
            value,
            self.engine
                .reclaim::<crate::exec::Report>()
                .unwrap_or_default()
                .ordered(),
        )
    }

    /// The store operation of a command on `store`, and a future that installs the components of the toolchain of the
    /// project at `root` that the store lacks, beside the work of the command.
    async fn early<'s>(
        &mut self,
        runtime: &'s rt::Context,
        root: &Root,
        store: &Path,
    ) -> (impl Future<Output = ()> + 's, Arc<crate::exec::Shared>) {
        let held = crate::store::Store::new(store.to_path_buf());
        let install = self
            .install(runtime, root, &held)
            .await
            .map(|install| (install, Arc::clone(&self.engine.work().counts)));
        let (client, shared) = (Arc::clone(&self.client), self.operation(&held));
        let installed = async move {
            if let Some(((dist, (manifest, components), ended), counts)) = install {
                // `Find` waits for the end of the install, and it reports each error of the toolchain.
                let components = (manifest, components.as_slice());
                drop(crate::toolchain::prepare(runtime, (&client, &held, &dist), components, &counts).await);
                drop(ended);
            }
        };
        (installed, shared)
    }

    /// The install of the toolchain of the project at `root` that the operation runs beside its plan: the components
    /// that `store` lacks. `Find` waits for its end. `None` when the store holds them, or when the selection
    /// fails: the plan then reports why.
    async fn install(&mut self, runtime: &rt::Context, root: &Root, store: &crate::store::Store) -> Option<Install> {
        let selection = self.engine.get::<project::Selected>(runtime, root).await.ok()?;
        let install = self
            .engine
            .get::<crate::toolchain::Install>(runtime, &selection)
            .await
            .ok()?;
        let (dist, components) = (*install).clone()?;
        // `Install` gives components only for a selection with a pin.
        let manifest = selection.pin.as_ref()?.manifest;
        if crate::toolchain::held(store, manifest, &components).is_dir() {
            return None;
        }
        let (ended, waits) = rt::channel();
        self.engine.lend(crate::toolchain::Installing(Some(waits)));
        Some((dist, (manifest, components), ended))
    }

    /// The run of the run units of the bundle that `tests` holds in the project at `root`, with the store at `store`
    /// (see [`unbundled`](super::unbundled)). The root `[test]` configures each run.
    pub(super) async fn unbundled(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        store: PathBuf,
        (fail_fast, feed, mut tests): (bool, Option<Arc<crate::exec::Feed>>, crate::exec::Tests),
    ) -> Result<Build, Vec<Diagnostic>> {
        tests.settings = (*self.engine.get::<project::TestTable>(runtime, root).await?).clone();
        self.hold_target(runtime, root, true).await?;
        let (units, profile) = match &tests.bundled {
            Some(runnable) => (runnable.bundle.units.clone(), runnable.bundle.profile.clone()),
            None => (Vec::new(), String::new()),
        };
        let shared = self.operation(&crate::store::Store::new(store.clone()));
        self.engine.lend(crate::exec::Report {
            fail_fast,
            feed,
            tests: Some(tests),
            jobs: self.jobs.unwrap_or_else(|| runtime.tokens().count()),
            operation: Some(shared),
            budget: Some(self.budget),
            ..Default::default()
        });
        let request = crate::plan::Request {
            profile,
            ..Default::default()
        };
        let key = (root.clone(), request, (crate::toolchain::Mode::Build, store));
        let outcome = self.engine.get::<crate::exec::Unbundled>(runtime, &key).await;
        let report = self.engine.reclaim::<crate::exec::Report>().unwrap_or_default();
        let covered = crate::exec::unbundled(&units, &report);
        Ok(Build {
            outcome,
            placed: None,
            report: report.ordered(),
            warnings: Vec::new(),
            stale: None,
            selection: None,
            left_out: false,
            covered,
            page: None,
            trial: root.trial.as_deref().map(Path::to_path_buf),
            trial_report: self.trial_report.clone(),
        })
    }

    /// Holds the actual output directory across stores before a run can use files there.
    async fn hold_target(&mut self, runtime: &rt::Context, root: &Root, create: bool) -> Result<(), Vec<Diagnostic>> {
        let manifest = self.engine.get::<inputs::RealPath>(runtime, &root.anchor()).await?;
        let target = root.out_of(&project::real_of(root, (*manifest).as_deref()));
        if !self.targets.iter().any(|(held, _)| *held == target) {
            let held = runtime
                .blocking(0, move || {
                    crate::store::target_activity(&target, create).map(|lock| lock.map(|lock| (target, lock)))
                })
                .await
                .map_err(|error| vec![crate::ops::store::failed(&error)])?;
            self.targets.extend(held);
        }
        Ok(())
    }

    /// The build of [`Session::build`], in the store operation `shared`.
    async fn built(
        &mut self,
        runtime: &rt::Context,
        request: &Request<'_>,
        root: &Root,
        (plan, mode, store): (&crate::plan::Request, crate::toolchain::Mode, PathBuf),
        ((fail_fast, feed, mut tests), shared): Options,
    ) -> Result<Build, Vec<Diagnostic>> {
        let key = crate::plan::Plan::key(root, plan);
        // The lint severity and the lowering of the plan have this one key.
        let lowered = (root.clone(), plan.clone(), mode);
        // The plan gives its errors here. A warm no-op does not decode it.
        self.engine.encoded::<crate::plan::Plan>(runtime, &key).await?;
        let severity = self.engine.get::<crate::exec::Severity>(runtime, &lowered).await?;
        let testing = tests.as_ref().is_some_and(|tests| !tests.no_run);
        // The root `[test]` configures each run of `sr test`. A campaign of `sr fuzz` takes
        // none of it, because its budget bounds it.
        if let Some(tests) =
            (tests.as_mut()).filter(|tests| tests.class == crate::exec::Class::Shared && tests.fuzz.is_none())
        {
            tests.settings = (*self.engine.get::<project::TestTable>(runtime, root).await?).clone();
            if tests
                .settings
                .groups
                .iter()
                .any(|group| group.process == Some(project::Process::Shared))
            {
                tests.case_files.clear();
            }
        }
        self.hold_target(
            runtime,
            root,
            mode == crate::toolchain::Mode::Build || tests.is_some() || plan.tests,
        )
        .await?;
        // The build of a bundle runs no test: each run unit gives its record after the build. That of `--no-run` runs
        // no test and gives no record.
        let (tests, bundling) = match tests {
            Some(tests) if tests.bundle.is_some() => (None, Some(tests)),
            Some(tests) if tests.no_run => (None, None),
            tests => (tests, None),
        };
        // A build that runs work marks itself in the directory of its event logs until it reaches its log.
        let workspace = crate::store::workspace(&root.dir);
        let state = (self.storage.dir.as_ref()).map(|dir| dir.join(&workspace));
        if let Some(dir) = &state {
            self.hold_state(runtime, dir)
                .await
                .map_err(|error| vec![crate::ops::store::failed(&error)])?;
        }
        let log_dir = state.map(|dir| dir.join("events"));
        // The evictor of the command frees room in the store beside the build and its runs.
        let room = Arc::new(crate::exec::Room::default());
        self.engine.lend(crate::exec::Report {
            fail_fast,
            feed,
            tests,
            editor_buffer: self
                .engine
                .candidate
                .as_ref()
                .is_some_and(|view| view.document.is_some()),
            jobs: self.jobs.unwrap_or_else(|| runtime.tokens().count()),
            severity: severity.to_vec(),
            operation: Some(shared),
            logs: log_dir.clone(),
            budget: Some(self.budget),
            room: Some(Arc::clone(&room)),
            seen: self.held.as_ref().map(|_| self.seen.clone()).unwrap_or_default(),
            ..Default::default()
        });
        let key = (root.clone(), plan.clone(), (mode, store.clone()));
        let held = crate::store::Store::new(store.clone());
        let evicting = (&held, self.budget, request, workspace.as_str());
        let built = async {
            if self.engine.candidate.is_some() {
                self.engine.recompute::<crate::exec::Built>(runtime, &key).await
            } else {
                self.engine.get::<crate::exec::Built>(runtime, &key).await
            }
        };
        let mut outcome = crate::ops::store::beside(runtime, evicting, &room, built).await;
        let mut report = self.engine.reclaim::<crate::exec::Report>().unwrap_or_default();
        // The runs of `sr test` place the final files and keep their outcomes, so they come after the check.
        let stale = self.stale(runtime, Some(&root.dir), report.changed.take()).await?;
        if testing && outcome.is_ok() && stale.is_none() {
            let ran = match bundling {
                Some(tests) => {
                    report.tests = Some(tests);
                    self.engine.lend(report);
                    let bundled = self.engine.get::<crate::exec::Bundled>(runtime, &key);
                    crate::ops::store::beside(runtime, evicting, &room, bundled)
                        .await
                        .map(drop)
                }
                None => {
                    self.engine.lend(report);
                    let runs = self.engine.get::<crate::exec::Runs>(runtime, &key);
                    crate::ops::store::beside(runtime, evicting, &room, runs)
                        .await
                        .map(drop)
                }
            };
            if let Err(errors) = ran {
                outcome = Err(errors);
            }
            report = self.engine.reclaim::<crate::exec::Report>().unwrap_or_default();
            if outcome.is_ok()
                && let Err(errors) = self.bless(runtime, root, &report).await
            {
                outcome = Err(errors);
            }
            if outcome.is_ok()
                && let Err(errors) = self.minimize(runtime, root, &report, &plan.crates).await
            {
                outcome = Err(errors);
            }
        }
        if !report.fresh
            && let Ok(outcome) = &outcome
        {
            crate::exec::replay(&mut self.engine, runtime, (root, &store), outcome, &mut report).await?;
        }
        // The session takes the set. No reader of the report uses it after the build.
        if self.held.is_some() {
            self.seen = std::mem::take(&mut report.seen);
        }
        // Only a build that succeeded on one state of its inputs gives its final files, so `target/` holds those of one
        // build.
        let mut placed = None;
        if mode == crate::toolchain::Mode::Build && outcome.is_ok() && report.failed.is_empty() && stale.is_none() {
            match self.engine.get::<crate::exec::Materialized>(runtime, &key).await {
                Ok(files) => placed = Some(files),
                Err(errors) => outcome = Err(errors),
            }
        }
        let mut warnings: Vec<Diagnostic> = (request.env.vars.get("RUSTFLAGS"))
            .and_then(|flags| project::ignored(flags))
            .into_iter()
            .collect();
        // A stale build verified its inputs again, so the facts of the project can differ from those of its plan.
        if stale.is_none() {
            let outline = self.engine.get::<project::Load>(runtime, root).await?;
            warnings.extend(project::global(&outline.settings.targets));
            warnings.extend(project::skipped_warnings(
                &self.engine.get::<project::Skipped>(runtime, root).await?,
            ));
        }
        warnings.append(&mut report.warnings);
        if let Some(placed) = &placed {
            warnings.extend(crate::exec::Materialized::warnings(placed));
        }
        if outcome.is_ok() && stale.is_none() {
            let tested = self.engine.get::<crate::exec::TestLayout>(runtime, &key).await?;
            warnings.extend(tested.notices.iter().map(crate::exec::Notice::warning));
            if self
                .engine
                .get::<crate::plan::Lowered>(runtime, &lowered)
                .await?
                .clippy
                .is_some()
            {
                warnings.extend(project::CLIPPY.above(&root.dir).into_iter().map(|(_, warning)| warning));
            }
        }
        let written = match log_dir.clone().filter(|_| !report.log.events.is_empty()) {
            Some(dir) => {
                let (operation, bytes) = (report.log.operation.clone(), events::write(&report.log));
                let size = bytes.len();
                let store = store.clone();
                let write = move || log(&dir, &store, &operation, &bytes).map_err(|error| (dir, error));
                runtime.blocking(size, write).await
            }
            None => Ok(()),
        };
        // A failed publication keeps its mark so a reader cannot use an older log for this build.
        let unwritten = match written {
            Err((dir, error)) => Some(("write the event log", dir, error)),
            Ok(()) => match report.mark.take() {
                Some(Ok(mark)) => runtime
                    .blocking(0, move || mark.end())
                    .await
                    .err()
                    .and_then(|error| log_dir.map(|dir| ("remove the build mark", dir, error))),
                Some(Err(error)) => log_dir.map(|dir| ("mark the build", dir, error)),
                None => None,
            },
        };
        if let Some((what, dir, error)) = unwritten {
            let message = format!("cannot {what} in `{}`: {error}", dir.display());
            warnings.push(Diagnostic::warning("SR5006", message));
        }
        if let (Some(trace), Some(started)) = (runtime.trace(), report.started) {
            for run in crate::ops::timings::runs(&report.log) {
                let (lane, name) = (format!("token {}", run.token + 1), report.log.name(run.action));
                trace.span_at(&lane, ("action", name), started, (run.start, run.end), |w| {
                    w.key("reason");
                    w.string(run.how.reason());
                });
            }
        }
        // A doc request names each crate that its docs leave out (SR4027), and the page of its first root crate.
        let mut page = None;
        if let Some(docs) = &plan.docs {
            let units = (self.engine)
                .get::<crate::plan::Plan>(runtime, &crate::plan::Plan::key(root, plan))
                .await?;
            let lowering = self.engine.get::<crate::plan::Lowered>(runtime, &lowered).await?;
            let names = self.engine.names().read();
            warnings.extend(crate::plan::collisions(&units, &lowering, &names));
            if outcome.is_ok() && report.failed.is_empty() && stale.is_none() {
                page = crate::exec::page((&units, &lowering, docs), &names, (&root.out(), plan.target.as_deref()));
            }
        }
        let covered = match request.held {
            Some(_) => {
                let units = self
                    .engine
                    .get::<crate::plan::Plan>(runtime, &crate::plan::Plan::key(root, plan))
                    .await?;
                let lowering = self.engine.get::<crate::plan::Lowered>(runtime, &lowered).await?;
                crate::exec::covered(&units, &lowering, &report, outcome.as_deref().ok())
            }
            None => Vec::new(),
        };
        Ok(Build {
            outcome,
            placed,
            report: report.ordered(),
            warnings,
            stale,
            selection: None,
            left_out: false,
            covered,
            page,
            trial: root.trial.as_deref().map(Path::to_path_buf),
            trial_report: self.trial_report.clone(),
        })
    }

    /// Writes the expected file of each compile-fail case of `report` that `sr test --bless` blessed, as an
    /// edit writes ([`Session::publish`]).
    async fn bless(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        report: &crate::exec::Report,
    ) -> Result<(), Vec<Diagnostic>> {
        let edits: Vec<Edit> = (report.tests.iter().flat_map(|tests| &tests.ran))
            .filter_map(|(_, tested)| tested.blessed.as_ref())
            .map(|blessed| Edit {
                path: blessed.path.clone(),
                base: blessed.base,
                bytes: Some(blessed.text.clone().into_bytes()),
            })
            .collect();
        self.publish(runtime, root, (edits, "the expected file"), None).await
    }

    /// Writes the corpus of each fuzz crate that `sr fuzz --minimize` of `report` merged, as
    /// one edit set with its journal ([`Session::publish`]). So a command that dies in the write leaves each corpus as
    /// it was, after the recovery of the pending edit. A command that fails writes no corpus. It fails when one merge
    /// fails, and with SR4006 when `requires` leaves out a crate of `named`, the crates that it names (Campaigns).
    async fn minimize(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        report: &crate::exec::Report,
        named: &[String],
    ) -> Result<(), Vec<Diagnostic>> {
        let Some(tests) = report.tests.as_ref() else {
            return Ok(());
        };
        let ran: Vec<&crate::exec::Tested> = tests.ran.iter().map(|(_, tested)| tested).collect();
        let unplanned =
            (tests.skipped.iter()).any(|skipped| skipped.kind == CrateKind::Fuzz && named.contains(&skipped.krate));
        if unplanned || ran.iter().any(|tested| tested.failed()) {
            return Ok(());
        }
        let (edits, backs): (Vec<Edit>, Vec<Edit>) = (ran.iter().filter_map(|tested| tested.minimized.as_ref()))
            .flat_map(|minimized| &minimized.edits)
            .map(|(edit, old)| {
                let (path, base, bytes) = (edit.path.clone(), edit.base, edit.bytes.clone());
                (Edit { path, base, bytes }, edit.back(old.clone()))
            })
            .unzip();
        self.publish(runtime, root, (edits, "the corpus file"), Some(backs))
            .await
    }

    /// Writes `edits` as an edit writes. First SR1025 refuses each file that is a link or below a link.
    /// Then it takes the lock of the workspace of the project at `root`. Under the lock, it checks that
    /// each input that the command read still holds. Then it writes each file on the base that the command read. With the
    /// back edits `backs`, the set is one revision with its journal, and the directory of each new
    /// file comes first, under the lock. A directory stays when the set fails. SR5032 names an input that changed. SR5045
    /// names a file or the journal that the command cannot write, with `what` as the word for the file.
    pub(in crate::ops) async fn publish(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        (edits, what): (Vec<Edit>, &str),
        backs: Option<Vec<Edit>>,
    ) -> Result<(), Vec<Diagnostic>> {
        let Some(first) = edits.first().map(|edit| edit.path.clone()) else {
            return Ok(());
        };
        let paths = (edits.iter())
            .map(|edit| {
                (edit.path.strip_prefix(&root.dir).unwrap_or(&edit.path))
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        crate::ops::export::confined(runtime, &root.dir, paths).await?;
        // The base check of each edit covers its file, so the write is no change of another writer.
        for edit in &edits {
            self.engine.wrote(&edit.path)?;
        }
        let unwritten = |path: &Path, error: &io::Error| {
            let message = format!("cannot write {what} `{}`: {error}", path.display());
            Diagnostic::error("SR5045", message)
        };
        let state = (self.storage.dir.as_ref()).map(|dir| dir.join(crate::store::workspace(&root.dir)));
        let held = match accept(runtime, &mut self.engine, state.clone()).await? {
            Ok(held) => held,
            Err(Refused::Changed(path)) => return Err(vec![stale(&path, Some(&root.dir))]),
            Err(Refused::Locked(error)) => return Err(vec![unwritten(&first, &error)]),
        };
        let (dir, journals) = (root.dir.clone(), state.clone());
        let written = runtime
            .blocking(0, move || {
                let _held = held;
                match backs {
                    Some(backs) => {
                        let new = (edits.iter()).filter(|edit| edit.base.is_none()).map(|edit| &edit.path);
                        for parent in new.filter_map(|path| path.parent()) {
                            std::fs::create_dir_all(parent).map_err(|error| (parent.to_path_buf(), error))?;
                        }
                        crate::ops::edit::Revision::write(&edits, (backs, &[]), (&dir, journals), None).map(Some)
                    }
                    None => (crate::sys::fs::apply(&edits, None).map(|()| None))
                        .map_err(|(index, error)| (edits[index].path.clone(), error)),
                }
            })
            .await;
        match written {
            Ok(revision) => {
                if let Some(revision) = revision {
                    revision.settle(runtime).await.map_err(|error| vec![error])?;
                }
                Ok(())
            }
            // The journal comes first, in the state directory of the workspace.
            Err((path, error)) if state.as_deref().is_some_and(|state| path.starts_with(state)) => {
                let message = format!("cannot write the journal of {what} `{}`: {error}", first.display());
                Err(vec![Diagnostic::error("SR5045", message)])
            }
            Err((path, error)) => Err(vec![unwritten(&path, &error)]),
        }
    }

    /// SR5032 when an input of the command in the workspace at `root` changed while the command used it, from another
    /// writer than the run: `changed`, which an action saw move while it ran, else an input that the run
    /// reads again when it read one after a change since its start ([`Engine::late`]). `None` when each input holds,
    /// and with no such read. Each command checks before it publishes: a build before its final files and its runs,
    /// and each command before its answer ([`Session::answer`]).
    async fn stale(
        &mut self,
        runtime: &rt::Context,
        root: Option<&Path>,
        changed: Option<PathBuf>,
    ) -> Result<Option<Diagnostic>, Vec<Diagnostic>> {
        if changed.is_none() && self.engine.late().next().is_none() {
            return Ok(None);
        }
        // The outputs of an action that saw a change can hold either state, also when each input reads as it did.
        let found = self.engine.drifted(runtime).await?;
        Ok(changed.or(found).map(|path| stale(&path, root)))
    }

    /// The run of `sr run` for the project at `root` (see [`run`](super::run)).
    pub(super) async fn run(
        &mut self,
        runtime: &rt::Context,
        request: &Request<'_>,
        root: &Root,
        (plan, named, store): (&crate::plan::Request, &Named, PathBuf),
        (fail_fast, feed): (bool, Option<Arc<crate::exec::Feed>>),
    ) -> Result<(Build, Option<crate::exec::Run>), Vec<Diagnostic>> {
        let (kind, name) = if plan.tool.is_some() {
            (CrateKind::Bin, named.bin.clone())
        } else {
            let (project, _) = project::load_in(runtime, &mut self.engine, root).await?;
            let packages = members(&project, &plan.packages)?;
            let (kind, name) = selected(&packages, &project.names.read(), named).map_err(|error| vec![error])?;
            (kind, Some(name))
        };
        let plan = crate::plan::Request {
            kinds: vec![kind],
            crates: name.iter().cloned().collect(),
            ..plan.clone()
        };
        let mode = crate::toolchain::Mode::Build;
        let build = self
            .build(
                runtime,
                request,
                root,
                (&plan, mode, store.clone()),
                (fail_fast, feed, None),
            )
            .await?;
        if build.placed.is_none() {
            return Ok((build, None));
        }
        let destination = named.install.then(|| store.join("bin"));
        let key = (root.clone(), plan, (mode, store));
        match (*self.engine.get::<crate::exec::Program>(runtime, &key).await?).clone() {
            Some(mut program) => {
                if let Some(dir) = destination {
                    let placed =
                        build.placed.as_ref().and_then(|placed| placed.first()).ok_or_else(|| {
                            vec![Diagnostic::error("SR4006", "the tool has no executable to install")]
                        })?;
                    let target = dir.join(format!("{}{}", placed.krate, std::env::consts::EXE_SUFFIX));
                    let (from, to) = (program.path, target.clone());
                    runtime
                        .blocking(0, move || crate::sys::fs::install_link(&from, &to))
                        .await
                        .map_err(|error| {
                            vec![Diagnostic::error(
                                "SR5013",
                                format!("cannot install `{}`: {error}", target.display()),
                            )]
                        })?;
                    program.path = target;
                }
                Ok((build, Some(program)))
            }
            None => {
                let name = name.as_deref().unwrap_or("the selected tool");
                let message =
                    format!("`{name}` is in no plan: its package does not enable each feature that it requires");
                Err(vec![
                    Diagnostic::error("SR4006", message).help("enable them with `--features`"),
                ])
            }
        }
    }

    /// The store of the run, where commands `work`. SR5001 when no store is configured.
    pub(in crate::ops) fn store(&self, work: &str) -> Result<PathBuf, Vec<Diagnostic>> {
        let error = || {
            let error = Diagnostic::error("SR5001", format!("no store is configured, so nothing can {work}"));
            vec![error.help("set the `store` key to a directory, or remove its empty value")]
        };
        self.storage.store.clone().ok_or_else(error)
    }

    /// Lends the settings of each resolve of this run: `--locked` when `locked` holds, and the resolution
    /// instant.
    pub(in crate::ops) fn lend_resolves(&mut self, locked: bool) {
        self.engine.lend(crate::resolve::Report {
            locked,
            now: crate::resolve::instant(),
            jobs: self.jobs,
            update: None,
            resolved: Vec::new(),
        });
    }

    /// Takes back what the resolves of this run report.
    pub(in crate::ops) fn resolved(&mut self) -> crate::resolve::Report {
        self.engine.reclaim::<crate::resolve::Report>().unwrap_or_default()
    }

    /// Opens the same verified advisory snapshot that CI checks.
    pub(super) async fn advisories(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
    ) -> Result<crate::source::advisory::Snapshot, Vec<Diagnostic>> {
        let outline = self.engine.get::<project::Load>(runtime, root).await?;
        let pin = outline
            .settings
            .supply
            .as_ref()
            .and_then(|policy| policy.snapshot.as_ref());
        let store = crate::store::Store::new(self.store("dependency updates")?);
        crate::source::advisory::snapshot(runtime, &self.client, &store, pin, &root.dir)
            .await
            .map_err(|error| vec![error])
    }

    /// Reads each domain lock. An update resolves each domain that holds a selected package.
    pub(super) async fn locks<Q: crate::engine::Query<Key = (Root, usize), Value = crate::format::lock::Lock>>(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        locked: bool,
        update: Option<&crate::resolve::Update>,
    ) -> Result<Locks, Vec<Diagnostic>> {
        let outline = self.engine.get::<project::Load>(runtime, root).await?;
        self.lend_resolves(locked);
        // Each lock is current first, and a version that `update` moves can have left the index (SR6018).
        if let Some(update) = update
            && let Some(mut report) = self.engine.reclaim::<crate::resolve::Report>()
        {
            report.update = Some(update.names.clone());
            self.engine.lend(report);
        }
        let (mut locks, mut errors) = (Vec::new(), Vec::new());
        for (domain, named) in outline.domains.iter().enumerate() {
            let key = (root.clone(), domain);
            match self.engine.get::<Q>(runtime, &key).await {
                Ok(lock) => locks.push((crate::resolve::file(domain, &named.name), lock)),
                Err(mut failed) => errors.append(&mut failed),
            }
        }
        if let Some(update) = update
            && errors.is_empty()
        {
            let advisory = match &update.precise {
                Some(crate::resolve::Precise::Advisory(issue)) => Some(issue),
                _ => None,
            };
            let held =
                |name: &String| advisory.is_some() || locks.iter().any(|(_, lock)| crate::resolve::holds(lock, name));
            for name in update.names.iter().filter(|name| !held(name)) {
                let error = Diagnostic::error("SR6012", format!("no lock holds a record of `{name}`"));
                errors.push(error.help("name a package of a lock, or run `sr update` with no name"));
            }
            let known = errors.is_empty();
            if advisory.is_some()
                && let Some(mut report) = self.engine.reclaim::<crate::resolve::Report>()
            {
                report.locked = false;
                self.engine.lend(report);
            }
            if locks.len() > 1 {
                self.engine.lend(crate::resolve::UpdateEdits::default());
            }
            for (domain, (_, lock)) in locks.iter_mut().enumerate() {
                let touched = match advisory {
                    Some(issue) => lock.records().any(|p| issue.matches_record(p)),
                    None => {
                        update.names.is_empty() || update.names.iter().any(|name| crate::resolve::holds(lock, name))
                    }
                };
                if !known || !touched {
                    continue;
                }
                if let Some(issue) = advisory
                    && issue.patched.is_empty()
                {
                    errors.push(
                        Diagnostic::error("SR6010", format!("{} has no published fix", issue.id)).help(issue.fix()),
                    );
                    break;
                }
                let key = (root.clone(), domain, update.clone());
                match self.engine.get::<crate::resolve::Updated>(runtime, &key).await {
                    Ok(new) => *lock = new,
                    Err(mut failed) => errors.append(&mut failed),
                }
            }
        }
        if let Some(edits) = self.engine.reclaim::<crate::resolve::UpdateEdits>()
            && errors.is_empty()
        {
            self.publish(runtime, root, (edits.0, "domain lock"), None).await?;
        }
        let report = self.resolved();
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(Locks { locks, report })
    }

    /// The vendor directory of the project at `root` (see [`vendor`](super::vendor)).
    pub(super) async fn vendor(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        locked: bool,
    ) -> Result<Vendor, Vec<Diagnostic>> {
        let locks = self
            .locks::<crate::resolve::Replayed>(runtime, root, locked, None)
            .await?;
        let vendored = self.engine.get::<crate::source::Vendored>(runtime, root).await;
        let (sources, fetched) = *vendored.map_err(|errors| errors.to_vec())?;
        let outline = self.engine.get::<project::Load>(runtime, root).await?;
        if outline.settings.vendor.is_some() {
            return Ok(Vendor {
                locks,
                sources,
                fetched,
                declared: None,
            });
        }
        // A new table at the end of the file keeps each byte of the file before it. Its base is the file that the load
        // read, so an edit since then fails.
        let manifest = root.dir.join(crate::MANIFEST);
        let base = *self.engine.get::<inputs::FileDigest>(runtime, &manifest).await?;
        // The base check of the edit covers the manifest, so the new table is no change of another writer.
        self.engine.wrote(&manifest)?;
        let state = (self.storage.dir.as_ref()).map(|dir| dir.join(crate::store::workspace(&root.dir)));
        if let Some(dir) = &state {
            self.hold_state(runtime, dir)
                .await
                .map_err(|error| vec![crate::ops::store::failed(&error)])?;
        }
        let (path, budget) = (manifest.clone(), runtime.buffers().clone());
        let appended = runtime
            .blocking(0, move || -> io::Result<()> {
                let mut text = crate::sys::fs::read(&path, &budget)?
                    .1
                    .map(|bytes| bytes.to_vec())
                    .unwrap_or_default();
                if !text.is_empty() && !text.ends_with(b"\n") {
                    text.push(b'\n');
                }
                text.extend_from_slice(format!("\n[vendor]\ndir = \"{}\"\n", crate::source::VENDOR).as_bytes());
                let edit = crate::sys::fs::Edit {
                    path,
                    base,
                    bytes: Some(text),
                };
                crate::sys::fs::apply(std::slice::from_ref(&edit), state.as_deref()).map_err(|(_, error)| error)
            })
            .await;
        appended.map_err(|error| {
            let message = format!("cannot add `[vendor]` to `{}`: {error}", manifest.display());
            vec![Diagnostic::error("SR4009", message)]
        })?;
        Ok(Vendor {
            locks,
            sources,
            fetched,
            declared: Some(crate::source::VENDOR.to_owned()),
        })
    }

    /// The draft of each lock of the project at `root` (see [`draft`](super::draft)).
    pub(super) async fn drafts(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
    ) -> Result<Vec<crate::resolve::Resolved>, Vec<Diagnostic>> {
        let outline = self.engine.get::<project::Load>(runtime, root).await?;
        self.lend_resolves(false);
        let mut errors = Vec::new();
        for domain in 0..outline.domains.len() {
            if let Err(mut failed) = self
                .engine
                .get::<crate::resolve::Drafted>(runtime, &(root.clone(), domain))
                .await
            {
                errors.append(&mut failed);
            }
        }
        let drafts = self.resolved().resolved;
        match errors.is_empty() {
            true => Ok(drafts),
            false => Err(errors),
        }
    }

    /// The file and the inventory of each lock of the project at `root`, and each resolve that wrote one (see
    /// [`inventory`](super::inventory)).
    pub(super) async fn inventories(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        (locked, only): (bool, Option<&str>),
    ) -> Result<
        (
            Vec<(String, crate::resolve::inventory::Inventory)>,
            Vec<crate::resolve::Resolved>,
        ),
        Vec<Diagnostic>,
    > {
        // A lock that `--lock` names is one of the project, which the check reads before any resolve writes a lock.
        if let Some(only) = only {
            let outline = self.engine.get::<project::Load>(runtime, root).await?;
            let files: Vec<String> = (outline.domains.iter().enumerate())
                .map(|(at, domain)| crate::resolve::file(at, &domain.name))
                .collect();
            if !files.iter().any(|file| file == only) {
                let files: Vec<String> = files.iter().map(|file| format!("`{file}`")).collect();
                let error = Diagnostic::error("SR0004", format!("`{only}` is not a valid value for `--lock`"))
                    .help(format!("name a lock of the project: {}", files.join(", ")));
                return Err(vec![error]);
            }
        }
        let Locks { locks, report } = self
            .locks::<crate::resolve::Replayed>(runtime, root, locked, None)
            .await?;
        let (mut files, mut inventories) = (Vec::new(), Vec::new());
        for (domain, (file, lock)) in locks.into_iter().enumerate() {
            let request = (self.engine)
                .get::<crate::resolve::Request>(runtime, &(root.clone(), domain))
                .await?;
            let mut inventory = crate::resolve::inventory::inventory(&lock, &request, &self.engine.names().read());
            // Before the join, so that an item of another domain names only the lock that holds it.
            for item in &mut inventory.items {
                item.locks.push(file.clone());
            }
            inventories.push(inventory);
            files.push(file);
        }
        if inventories.len() > 1 {
            // The build of a domain links each member of another domain that its members name.
            let (project, _) = project::load_in(runtime, &mut self.engine, root).await?;
            let mut linked = Vec::with_capacity(project.packages.len());
            for (package, &domain) in project.packages.iter().zip(&project.package_domains) {
                // The decode writes the names, so it comes before the read of the names.
                let package = package.decode()?;
                let names = project.names.read();
                let mut members: Vec<(String, bool)> = Vec::new();
                for dep in &package.deps {
                    let project::Target::Member(member) = dep.target else {
                        continue;
                    };
                    let (name, test) = (names.text(member), dep.class == project::DepClass::Test);
                    match members.iter_mut().find(|(held, _)| held == name) {
                        Some((_, only)) => *only &= test,
                        None => members.push((name.to_owned(), test)),
                    }
                }
                let name = names.text(package.name).to_owned();
                linked.push(crate::resolve::inventory::Linked { name, domain, members });
            }
            crate::resolve::inventory::joined(&mut inventories, &linked);
        }
        let mut inventories: Vec<(String, crate::resolve::inventory::Inventory)> =
            files.into_iter().zip(inventories).collect();
        // Each package of the root `Cargo.lock` that no solution binds, which a scanner of that file sees. A file that
        // does not read adds none: `sr import` reports it.
        if let Some(bytes) = self.engine.read(runtime, &root.dir.join("Cargo.lock")).await? {
            let held = crate::format::lock::cargo::read(&bytes).unwrap_or_default();
            let outline = self.engine.get::<project::Load>(runtime, root).await?;
            let restricted =
                (outline.settings.toolchain.as_ref()).is_some_and(|toolchain| !toolchain.targets.is_empty());
            crate::resolve::inventory::unbound(&mut inventories, &held, restricted);
        }
        Ok((inventories, report.resolved))
    }

    /// The [`crate::resolve::Why`] of each record of `name` in each lock of the project at `root` (see
    /// [`why`](super::why)).
    pub(super) async fn why(
        &mut self,
        runtime: &rt::Context,
        root: &Root,
        name: &str,
    ) -> Result<Vec<crate::resolve::Why>, Vec<Diagnostic>> {
        let outline = self.engine.get::<project::Load>(runtime, root).await?;
        let mut whys = Vec::new();
        for domain in 0..outline.domains.len() {
            let key = (root.clone(), domain, name.to_owned());
            whys.extend(
                self.engine
                    .get::<crate::resolve::Explained>(runtime, &key)
                    .await?
                    .iter()
                    .cloned(),
            );
        }
        if whys.is_empty() {
            let error = Diagnostic::error("SR6012", format!("no lock holds a record of `{name}`"));
            return Err(vec![error.help("name a package of a lock")]);
        }
        Ok(whys)
    }

    /// Closes the session (see [`Session::close`]) and gives the answer of its command: `result`, and each resolve of
    /// the run in `resolved`. An answer from inputs of two states is SR5032.
    pub(in crate::ops) async fn answer<T>(
        mut self,
        runtime: &rt::Context,
        root: Option<&Root>,
        explain: bool,
        (result, resolved): (Result<T, Vec<Diagnostic>>, Vec<crate::resolve::Resolved>),
    ) -> Answer<T> {
        let result = match result {
            Ok(value) => match self.stale(runtime, root.map(|root| &*root.dir), None).await {
                Ok(None) => Ok(value),
                Ok(Some(stale)) => Err(vec![stale]),
                Err(errors) => Err(errors),
            },
            Err(errors) => Err(errors),
        };
        let (run, warnings, ended) = self.close(runtime, root, explain).await;
        Answer {
            result: result.and_then(|value| ended.map(|()| value)),
            warnings,
            run,
            resolved,
        }
    }

    /// The store operation of the command on `store`, which its first use begins.
    pub(in crate::ops) fn operation(&mut self, store: &crate::store::Store) -> Arc<crate::exec::Shared> {
        Arc::clone((self.shared).get_or_insert_with(|| Arc::new(crate::exec::Shared::new(store.clone()))))
    }

    /// Saves the state for `root` and reports what the run did, with what the recovery at the start found, and SR0014
    /// when the save fails. Then it ends the store operation of the command, whose errors it gives. A held session
    /// gives no warning: it keeps each for [`Held::close`].
    pub(in crate::ops) async fn close(
        mut self,
        runtime: &rt::Context,
        root: Option<&Root>,
        explain: bool,
    ) -> (Run, Vec<Diagnostic>, Result<(), Vec<Diagnostic>>) {
        // A held session waits for the next command, which reads the same capture of the inputs.
        if let Some(held) = self.held.take() {
            let run = summary(&self.engine, self.state.clone(), explain);
            *held.0.lock() = Some((self, root.cloned()));
            return (run, Vec::new(), Ok(()));
        }
        let mut warnings: Vec<Diagnostic> = self.recovered.take().into_iter().collect();
        if let (Some(dir), Some(root)) = (&self.storage.dir, root) {
            let path = state_path(dir, &root.dir, &self.storage.build);
            let seen = self.storage.seen(&path);
            // A run that changed nothing has nothing new to keep.
            let unchanged =
                !self.engine.work().changed && matches!(&self.state, State::Loaded(loaded) if *loaded == path);
            if !unchanged {
                let superseded = crate::exec::superseded(&mut self.engine, runtime).await;
                self.engine.forget(&superseded);
            }
            if !unchanged
                && let Some(next) = seen.map_or(0, |seen| seen.generation).checked_add(1)
                && let Ok(bytes) = self
                    .engine
                    .save(runtime, &self.storage.build, next, project::QUERIES)
                    .await
            {
                // The state of a former root that this root holds now is obsolete. The state of a workspace around
                // this one is not.
                let obsolete = match &self.state {
                    State::Loaded(loaded) if *loaded != path && self.storage.inside(loaded, &root.dir) => {
                        Some((loaded.clone(), self.storage.seen(loaded)))
                    }
                    _ => None,
                };
                let store = self.storage.store.clone().unwrap_or_default();
                // The `root` file names the root of the workspace, so a sweep finds its state. The `out` file of a
                // trial names its output directory, which a demotion takes in place of `target/`.
                let (named, file) = (root.dir.to_str().map(str::to_owned), path.with_file_name("root"));
                let out = (path.with_file_name(crate::store::TRIAL_OUT), root.trial.clone());
                let state = path.parent().expect("a state file is below its workspace directory");
                let held = self.hold_state(runtime, state).await;
                let saved = runtime
                    .blocking(bytes.len(), move || {
                        match held
                            .map_err(|error| (error, None))
                            .and_then(|()| save(&bytes, &path, seen))
                        {
                            Ok(saved) => {
                                // A store with no cache directory tag costs only its copy in a backup.
                                crate::sys::fs::tag(&store).unwrap_or_default();
                                if let Some(named) = named.filter(|_| !file.exists()) {
                                    drop(crate::sys::fs::replace(&file, named.as_bytes()));
                                }
                                // A failed write of the `out` file leaves the demotion of the trial to the next save.
                                match out {
                                    (file, Some(dir)) => {
                                        if let Some(dir) = dir.to_str()
                                            && fs::read(&file).ok().as_deref() != Some(dir.as_bytes())
                                        {
                                            drop(crate::sys::fs::replace(&file, dir.as_bytes()));
                                        }
                                    }
                                    (file, None) => drop(fs::remove_file(file)),
                                }
                                if saved && let Some((loaded, seen)) = obsolete {
                                    discard(&loaded, seen);
                                }
                                None
                            }
                            // A busy writer skips its save.
                            Err((error, _)) if error.kind() == io::ErrorKind::WouldBlock => None,
                            Err((error, remains)) => Some(unsaved(&path, &error, remains.as_deref())),
                        }
                    })
                    .await;
                warnings.extend(saved);
            }
        }
        // The flush of the operation then covers each file that the command wrote.
        let ended = match self.shared.take() {
            Some(shared) => (runtime.blocking(0, move || shared.end(Vec::new())).await).map_err(|error| vec![error]),
            None => Ok(!cfg!(windows)),
        };
        // The command reads no file of its workspace again. So the sweep of its close finds the workspace idle, as each
        // later sweep does.
        self.active.clear();
        self.targets.clear();
        // Account for the command's writes. A Windows query finishes its own sweep before returning.
        if let Some(store) = self.storage.store.clone() {
            let (budget, set, collect) = (self.budget, std::mem::take(&mut self.set), self.collect);
            let start = runtime.trace().map(|trace| trace.now());
            let background = ended.as_ref().copied().unwrap_or(false);
            let (started, over) = crate::ops::store::collect(
                runtime,
                crate::store::Store::new(store),
                budget,
                (set, collect, background),
                self.engine.environment(),
            )
            .await;
            if started && let (Some(trace), Some(start)) = (runtime.trace(), start) {
                trace.span("store", "gc", start, |_| {});
            }
            warnings.extend(over);
        }
        // The summary drops the engine. A large one drops on the compute worker, off the root.
        let small = self.engine.nodes() <= INLINE_NODES;
        let (engine, state) = (self.engine, self.state);
        let summary = move || summary(&engine, state, explain);
        let run = if small {
            summary()
        } else {
            runtime.compute(summary).await
        };
        (run, warnings, ended.map(drop))
    }
}

/// Sets the modification time of the `root` file `file` of a workspace to now when it is more than an hour old, so it
/// gives the last use of the workspace to the hour. A file that cannot change costs only a sweep
/// that finds the workspace older.
fn used(file: &Path) {
    let now = std::time::SystemTime::now();
    let old = std::fs::metadata(file)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| now.duration_since(modified).is_ok_and(|age| age.as_secs() > 3_600));
    if old && let Ok(opened) = std::fs::File::options().write(true).open(file) {
        // The current workspace remains live under its activity lock. A later command can update the timestamp.
        drop(opened.set_modified(now));
    }
}

/// What the run of `engine` did, with `state`, the use of its state file. With `explain`, it names each fact that it
/// computed and each input that it read again.
fn summary(engine: &Engine, state: State, explain: bool) -> Run {
    let work: &Work = engine.work();
    let named = if explain { work.computed.as_slice() } else { &[] };
    let (reread, recomputed) = named.iter().partition::<Vec<_>, _>(|&&id| engine.is_input(id));
    Run {
        recomputed: recomputed.into_iter().map(|&id| engine.describe(id)).collect(),
        reread: reread.into_iter().map(|&id| engine.describe(id)).collect(),
        statted: work.counts.statted(),
        read: work.counts.read(),
        parsed: work.counts.parsed(),
        state,
    }
}
