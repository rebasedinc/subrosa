//! The builds, the tests, and the evidence of a plan.

use super::{Answer, Request, RunOptions, Session};
use crate::{
    diagnostic::Diagnostic,
    project::{self, Root},
    sys::rt,
};
use std::{path::PathBuf, sync::Arc};

/// What a build of a plan did: the outcome of each action, and what this run ran and printed.
#[derive(Debug)]
pub struct Build {
    /// A tool keeps its workspace active through the child process or personal publication.
    pub(crate) tool: Option<(String, crate::sys::fs::Lock)>,
    /// The outcome, or the errors of the build. An empty list means that rustc reported each error.
    pub outcome: Result<crate::engine::Value<crate::exec::Outcome>, Vec<Diagnostic>>,
    /// The final files of a build that succeeded, in `target/`. `None` for a check or a failed build.
    pub placed: Option<crate::engine::Value<Vec<crate::exec::Placed>>>,
    /// What this run did. A warm no-op ran nothing, and its diagnostics come from the records of their actions.
    pub report: crate::exec::Report,
    /// How many actions of the report ran beside the install of a compiler. The build took their results from the store.
    pub ahead: usize,
    /// Reports SR4004 for ignored `RUSTFLAGS`, SR5006 for unwritten event logs, and SR5012 for inputs changed during
    /// actions. Reports SR1018 for Cargo test layouts and SR5015 for files under `tests/` that no compile reads. Reports
    /// SR5053 for each final file that two crates give.
    pub warnings: Vec<Diagnostic>,
    /// SR5032 when an input changed after the build read it. The build then fails, and places no final file.
    pub stale: Option<Diagnostic>,
    /// Whether the build stopped before its first action, because a build script must start. The worker of the command
    /// goes on with it ([`super::Worker::Offered`]).
    pub handed: bool,
    /// The selection of `--since` that chose the plan.
    pub selection: Option<crate::ops::since::Selection>,
    /// Whether a selection of the request leaves out a root whose tests the words of `sr test` can take.
    /// `--since` makes such a selection. A run of no test then does not show that the words select no test
    /// (SR5047).
    pub left_out: bool,
    /// When `[test] select` selects the tests, the count of the test crates that it leaves out.
    pub unselected: Option<usize>,
    /// How the work of each root unit ended, for the coverage of a shard of `sr ci`. Only a command of
    /// `sr ci` (`Request::held`) reads it, so another build keeps it empty.
    pub covered: Vec<crate::exec::Covered>,
    /// The page of the first root crate of a doc request that succeeded.
    pub page: Option<PathBuf>,
    /// The output directory of a trial (overview §3.3, "Trial"), which its human status names.
    pub trial: Option<PathBuf>,
    /// The import report of a trial, by class: each line of the lowering of its Cargo files.
    pub trial_report: Vec<Diagnostic>,
}

impl Build {
    /// Whether the build passed: it has an outcome, no crate had errors, no input changed while it ran, and each run
    /// passed.
    #[must_use]
    pub fn passed(&self) -> bool {
        let mut ran = self.report.tests.iter().flat_map(|tests| &tests.ran);
        self.outcome.is_ok()
            && self.report.failed.is_empty()
            && self.stale.is_none()
            && !ran.any(|(_, tested)| tested.failed())
    }
}

/// Runs the actions that `plan` gives in `mode` through the store, with `--fail-fast` when
/// `fail_fast` holds. Each event goes to `feed` too. With `since`, the plan keeps only the units that the changes since
/// that base can affect. SR5001 when no store is configured. The errors of planning are those of
/// [`plan`](super::plan).
pub async fn execute(
    runtime: &rt::Context,
    request: &Request<'_>,
    (plan, since): (&crate::plan::Request, Option<&str>),
    mode: crate::toolchain::Mode,
    fail_fast: bool,
    feed: Option<Arc<crate::exec::Feed>>,
) -> Answer<Build> {
    build_selected(runtime, request, (plan, since, mode), (fail_fast, feed, None)).await
}

/// Builds an external Cargo request and keeps the same plan for its compiler messages.
pub(crate) async fn cargo_build(
    runtime: &rt::Context,
    request: &Request<'_>,
    plan: &crate::plan::Request,
) -> Answer<(Build, super::Planned, PathBuf, PathBuf)> {
    let mode = crate::toolchain::Mode::Build;
    building(runtime, request, (mode, plan.deps), async |session, root, store| {
        let selected = session.scoped(runtime, root, plan.clone()).await?;
        let build = session
            .build(
                runtime,
                request,
                root,
                (&selected, mode, store.clone()),
                (false, None, None),
            )
            .await?;
        let planned = session.planned(runtime, request, root, (&selected, mode), None).await?;
        Ok((build, planned, root.dir.to_path_buf(), store))
    })
    .await
}

/// `sr test`: builds `plan`, then runs each run unit of its roots with the arguments and the environment
/// of `tests`. What each run gave is in the `tests` of the report. With `since`, the plan keeps only the units that the
/// changes since that base can affect. Its errors are those of [`execute`].
pub async fn test(
    runtime: &rt::Context,
    request: &Request<'_>,
    (plan, since): (&crate::plan::Request, Option<&str>),
    (fail_fast, feed): (bool, Option<Arc<crate::exec::Feed>>),
    mut tests: crate::exec::Tests,
) -> Answer<Build> {
    tests.affected = since.is_some()
        && tests.class == crate::exec::Class::Shared
        && tests.fuzz.is_none()
        && !tests.no_run
        && tests.bundle.is_none();
    let mode = crate::toolchain::Mode::Build;
    build_selected(runtime, request, (plan, since, mode), (fail_fast, feed, Some(tests))).await
}

/// The run of the run units of a bundle of `sr test --run-bundle`, which `tests` holds, in the project containing
/// `request.start`: the files of each one go to their places in its target directory, then
/// each one runs with the rules of `sr test`, with no compile. SR5001 when no store is configured.
pub async fn unbundled(
    runtime: &rt::Context,
    request: &Request<'_>,
    (fail_fast, feed): (bool, Option<Arc<crate::exec::Feed>>),
    tests: crate::exec::Tests,
) -> Answer<Build> {
    Session::stored(runtime, request, "run a bundle", async |session, root, store| {
        let plan = crate::plan::Request {
            target: tests.bundled.as_ref().map(|bundle| bundle.bundle.target.clone()),
            ..Default::default()
        };
        session.lend_resolves(request.locked);
        let warnings = crate::ops::ci::supply::admit(session, runtime, request, root, &plan).await?;
        let mut build = session
            .unbundled(runtime, root, store, (fail_fast, feed, tests))
            .await?;
        build.warnings.extend(warnings);
        Ok(build)
    })
    .await
}

/// The build of [`execute`] and [`test()`]: of `plan`, or of the units of it that `since` selects.
async fn build_selected(
    runtime: &rt::Context,
    request: &Request<'_>,
    (plan, since, mode): (&crate::plan::Request, Option<&str>, crate::toolchain::Mode),
    options: RunOptions,
) -> Answer<Build> {
    use crate::ops::since::Work;
    let work = match &options.2 {
        None => Work::Build,
        Some(tests) if tests.affected => Work::Cases,
        Some(_) => Work::TestBinaries,
    };
    // What the scope of the project adds to the request: the warnings of a required check, and the features of docs.rs.
    let (mut left_out, mut paged) = (Vec::new(), false);
    let chosen = async |session: &mut Session, root: &Root| {
        // The check of `sr ci` takes each crate kind, so it leaves out each crate that only a nightly compiler reads.
        if request.held.is_some() && mode == crate::toolchain::Mode::Check && plan.docs.is_none() {
            let plan = session.scoped(runtime, root, plan.clone()).await?;
            let store = session.store("check")?;
            let (plan, selection, warnings) = (session)
                .required(runtime, root, plan, (since, &mut None, &store))
                .await?;
            left_out = warnings;
            return Ok((plan, selection));
        }
        let chosen = session.affected(runtime, root, (plan, mode), (since, work)).await?;
        paged = plan.docs.is_some() && chosen.0.features != plan.features;
        Ok(chosen)
    };
    let mut answer = built(runtime, request, (chosen, mode, plan.deps), options).await;
    if let Ok(build) = &mut answer.result {
        build.warnings.extend(left_out);
        if paged {
            let note = "`[package.metadata.docs.rs]` gives the features of each page. `--features` and \
                        `--no-default-features` name others";
            build.report.unsaid.push(note.to_owned());
        }
    }
    answer
}

/// Validated compiler evidence of `kinds` for a request. Missing producers remain work, and no action runs.
/// Resolution stays locked. Session bookkeeping keeps its existing conditional publication.
///
/// # Errors
///
/// Project, toolchain, store, and input errors. Missing compiler facts are part of the answer.
pub async fn evidence(
    runtime: &rt::Context,
    request: &Request<'_>,
    plan: &crate::plan::Request,
    (mode, kinds): (crate::toolchain::Mode, &[crate::evidence::Kind]),
) -> Answer<Vec<crate::evidence::Known>> {
    use crate::evidence::Kind;
    let collected = kinds.contains(&Kind::Items) || kinds.contains(&Kind::References);
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Answer::failed(errors),
    };
    session.collect = false;
    let store = match session.store("read compiler evidence") {
        Ok(store) => store,
        Err(errors) => return Answer::failed(errors),
    };
    let found = project::find(runtime, &mut session.engine, &start).await;
    let result = match &found {
        Ok(root) => {
            session.lend_resolves(true);
            async {
                let plan = session.scoped(runtime, root, plan.clone()).await?;
                let key = ((**root).clone(), plan, (mode, store.clone(), false));
                let records = session.engine.get::<crate::exec::Retained>(runtime, &key).await?;
                let records = (*records).clone();
                Ok(runtime
                    .blocking(0, move || {
                        let held = collected.then_some(&[][..]);
                        crate::exec::Retained::facts(&crate::store::Store::new(store), records, held)
                    })
                    .await)
            }
            .await
        }
        Err(errors) => Err(errors.clone()),
    };
    session.resolved();
    session
        .answer(runtime, found.ok().as_deref(), request.explain, (result, Vec::new()))
        .await
}

/// The build of [`execute`], [`test()`], `sr editor check`, and a candidate: of the plan request that `plan` gives from
/// the session and the root of the project. With `deps`, the root reads the manifests alone (`Root::deps`).
pub(in crate::ops) async fn built(
    runtime: &rt::Context,
    request: &Request<'_>,
    (plan, mode, deps): (
        impl AsyncFnOnce(
            &mut Session,
            &Root,
        ) -> Result<(crate::plan::Request, Option<crate::ops::since::Selection>), Vec<Diagnostic>>,
        crate::toolchain::Mode,
        bool,
    ),
    mut options: RunOptions,
) -> Answer<Build> {
    building(runtime, request, (mode, deps), async |session, root, store| {
        let (plan, mut selection) = plan(session, root).await?;
        if let Some(tests) = options.2.as_mut()
            && tests.compare_ui()
            && let Some(selection) = selection.as_mut()
            && selection
                .units
                .iter()
                .any(|unit| unit.kind == crate::project::CrateKind::Ui)
            && selection.comparison.as_ref().is_ok_and(|base| {
                base.changes.iter().all(|change| {
                    change.before.is_some() && change.after == change.before && change.path.ends_with(b".stderr")
                })
            })
        {
            let mut tally = crate::vcs::Tally::default();
            tests.case_files = crate::vcs::case_files(runtime, &root.dir, &store, &mut tally).await;
            selection.processes += tally.processes;
            selection.read += tally.read;
        }
        // The words of the command line replace `[test] select`. Benches and fuzz crates take neither.
        let mut keyed = false;
        if let Some(tests) = options.2.as_mut()
            && tests.selector.is_none()
            && plan.kinds.contains(&project::CrateKind::Test)
        {
            keyed = selected(session, runtime, root, tests).await?;
        }
        let selector = options.2.as_ref().and_then(|tests| tests.selector.as_ref());
        let (plan, left_out, unselected) = tested(session, runtime, root, plan, selector).await?;
        let build = session
            .build(runtime, request, root, (&plan, mode, store), options)
            .await?;
        Ok(Build {
            selection,
            left_out,
            unselected: keyed.then_some(unselected),
            ..build
        })
    })
    .await
}

/// Opens the build store and the project once. Both command interfaces share the same build session.
async fn building<T>(
    runtime: &rt::Context,
    request: &Request<'_>,
    (mode, deps): (crate::toolchain::Mode, bool),
    run: impl AsyncFnOnce(&mut Session, &Root, PathBuf) -> Result<T, Vec<Diagnostic>>,
) -> Answer<T> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Answer::failed(errors),
    };
    let store = match session.store("build") {
        Ok(store) => store,
        Err(errors) => return Answer::failed(errors),
    };
    let found = (session.build_root(runtime, &start, (mode, request.locked)).await).map(|root| Root {
        deps,
        ..(*root).clone()
    });
    let result = match &found {
        Ok(root) => {
            session.lend_resolves(request.locked);
            let built = run(&mut session, root, store).await;
            (built, session.resolved().resolved)
        }
        Err(errors) => (Err(errors.clone()), Vec::new()),
    };
    (session.answer(runtime, found.as_ref().ok(), request.explain, result)).await
}

/// Gives `tests` the words of `[test] select`, and whether it has any. Such a run is no full run, so it compares no two
/// cases (SR5072).
pub(super) async fn selected(
    session: &mut Session,
    runtime: &rt::Context,
    root: &Root,
    tests: &mut crate::exec::Tests,
) -> Result<bool, Vec<Diagnostic>> {
    let settings = session.engine.get::<project::TestTable>(runtime, root).await?;
    tests.selector.clone_from(&settings.select);
    tests.probe_shared &= settings.select.is_none();
    Ok(settings.select.is_some())
}

/// `plan` with only the roots whose tests `selector` can take, and the units that they need. A
/// selection of `plan` stays: the roots are the roots of both. The flag tells whether that selection leaves out a root
/// whose tests `selector` can take. The count is that of the roots of the selection whose tests it cannot take.
async fn tested(
    session: &mut Session,
    runtime: &rt::Context,
    root: &Root,
    plan: crate::plan::Request,
    selector: Option<&project::Selector>,
) -> Result<(crate::plan::Request, bool, usize), Vec<Diagnostic>> {
    let Some(selector) = selector else {
        return Ok((plan, false, 0));
    };
    let units = (session.engine)
        .get::<crate::plan::Plan>(
            runtime,
            &crate::plan::Plan::key(root, &plan.whole(), crate::toolchain::Mode::Build),
        )
        .await?;
    let choose = |selector| crate::exec::chosen(&units, &session.engine.names().read(), selector);
    let (mut every, mut chosen) = (choose(&project::Selector::default()), choose(selector));
    let taken = chosen.len();
    if plan.selected.is_some() {
        let selection = (root.clone(), plan.clone());
        let kept = (session.engine)
            .get::<crate::plan::KeptIds>(runtime, &selection)
            .await?;
        for roots in [&mut every, &mut chosen] {
            roots.retain(|id| kept.contains(id));
        }
    }
    let (left_out, unselected) = (chosen.len() < taken, every.len() - chosen.len());
    let selected = Some(crate::plan::Kept::new(chosen));
    Ok((crate::plan::Request { selected, ..plan }, left_out, unselected))
}
