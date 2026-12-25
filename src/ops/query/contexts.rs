//! The contexts of `sr check --all-contexts` and `sr check --msrv` in one session, and the invariants of each plan.

use super::{Answer, Build, Derive, Planned, Request, Session, members, platforms, unchecked, unstable};
use crate::{
    diagnostic::Diagnostic,
    engine::Value,
    model::Interner,
    project::{self, DepClass, Project, Root},
    sys::rt,
    toolchain::{Mode, Toolchain},
};
use std::{path::Path, sync::Arc};

/// The policy contexts of `sr check --all-contexts`, or the MSRV contexts of `sr check --msrv`,
/// in one session: one engine, one store operation, and one close. The command plans or checks each context in
/// turn.
pub struct Contexts {
    session: Session,
    root: Value<Root>,
    /// The contexts of the selected packages, with the crate kinds, profile, and target of the command.
    pub contexts: Vec<crate::plan::Context>,
    /// The contexts of each member. An edge of another member can enable a feature of a selected package.
    every: Vec<crate::plan::Context>,
    /// The successful full checks in this command. Each slot belongs to the context at the same index.
    checked: Vec<Option<Value<crate::exec::Outcome>>>,
    /// The comparison of `--since`, which the first check takes and each later check keeps.
    compared: Option<crate::ops::since::Compared>,
}

/// The plan and the retained facts of one context, which each invariant reads.
#[derive(Debug)]
struct Evidence {
    package: String,
    /// The package and the policy label of the context.
    label: String,
    units: Value<crate::plan::Units>,
    /// The facts of each unit, in the order of `units`.
    known: Vec<crate::evidence::Known>,
    /// The attributes of the owned lint in the crate prelude of each unit, in the order of `units`.
    owned: Vec<Vec<String>>,
    /// The attribute of each root unit for a nightly compiler, which its toolchain is not, in the order of `units`.
    unstable: Vec<Option<String>>,
    /// Its toolchain, by name.
    toolchain: String,
    nightly: bool,
    /// Whether the compiles of that toolchain keep a record of unused externs: from 1.79.
    records: bool,
}

impl Evidence {
    /// The context of the invariants, whose units hold the names of `names`.
    fn context<'a>(&'a self, names: &'a Interner) -> crate::evidence::unused::Context<'a> {
        crate::evidence::unused::Context {
            label: &self.label,
            units: &self.units,
            names,
            known: &self.known,
            owned: &self.owned,
            nightly: &self.unstable,
        }
    }
}

/// The contexts that `derive` gives of the members that `wanted` selects, in the project containing `request.start`:
/// the policy contexts of [`crate::plan::contexts`], or the MSRV contexts of [`crate::plan::minimums`]. Each context
/// keeps the profile and the target of `wanted`. A check needs a store: SR5001 when none is configured. SR4003 for a
/// name of no member. The other errors are those of [`declared`](super::declared).
///
/// # Errors
///
/// The answer of the closed session.
pub async fn contexts(
    runtime: &rt::Context,
    request: &Request<'_>,
    (wanted, derive): (&crate::plan::Request, Derive),
    checks: bool,
) -> Result<Contexts, Box<Answer<()>>> {
    let (mut session, start) = match Session::start(runtime, request).await {
        Ok(started) => started,
        Err(errors) => return Err(Box::new(Answer::failed(errors))),
    };
    if checks && let Err(errors) = session.store("check") {
        return Err(Box::new(Answer::failed(errors)));
    }
    let found = project::find(runtime, &mut session.engine, &start).await;
    let derived = match &found {
        Ok(root) => match project::load_in(runtime, &mut session.engine, root).await {
            Ok((project, _)) => selected_contexts(&project, wanted, derive, session.here(root)),
            Err(errors) => Err(errors),
        },
        Err(errors) => Err(errors.clone()),
    };
    match (found, derived) {
        (Ok(root), Ok((every, contexts))) => {
            session.lend_resolves(request.locked);
            Ok(Contexts {
                session,
                root,
                checked: vec![None; contexts.len()],
                contexts,
                every,
                compared: None,
            })
        }
        (found, derived) => {
            let errors = derived.err().unwrap_or_default();
            let root = found.ok();
            let answer = (session.answer(runtime, root.as_deref(), request.explain, (Err(errors), Vec::new()))).await;
            Err(Box::new(answer))
        }
    }
}

/// All contexts and the selected contexts use the profile and target of the request. `here` is the start directory,
/// relative to the root.
fn selected_contexts(
    project: &Project,
    wanted: &crate::plan::Request,
    derive: Derive,
    here: &Path,
) -> Result<(Vec<crate::plan::Context>, Vec<crate::plan::Context>), Vec<Diagnostic>> {
    let packages = wanted.root_packages(project.member_at(here)?, project.settings.default_members.as_deref())?;
    members(project, &packages)?;
    let mut every = derive(project, wanted.target.as_deref())?;
    for context in &mut every {
        context.request.profile.clone_from(&wanted.profile);
    }
    let selected = every
        .iter()
        .filter(|context| packages.is_empty() || packages.contains(&context.request.packages[0]))
        .cloned()
        .collect();
    Ok((every, selected))
}

impl std::fmt::Debug for Contexts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Contexts")
            .field("contexts", &self.contexts)
            .finish_non_exhaustive()
    }
}

impl Contexts {
    /// The session of the contexts and the root of their project, for a command that writes between two checks
    /// (`sr fix`).
    pub(in crate::ops) fn parts(&mut self) -> (&mut Session, &Value<Root>) {
        (&mut self.session, &self.root)
    }

    /// Read the edited policy before checking a fix. Keep the request's package selection, target and profile.
    pub(in crate::ops) async fn refresh(
        &mut self,
        runtime: &rt::Context,
        wanted: &crate::plan::Request,
    ) -> Result<(), Vec<Diagnostic>> {
        let (project, _) = project::load_in(runtime, &mut self.session.engine, &self.root).await?;
        let here = self.session.here(&self.root);
        (self.every, self.contexts) = selected_contexts(&project, wanted, crate::plan::contexts, here)?;
        self.checked = vec![None; self.contexts.len()];
        Ok(())
    }

    /// The plan of the context at `at` (see [`plan`](super::plan)).
    ///
    /// # Errors
    ///
    /// The errors of [`plan`](super::plan).
    pub async fn plan(
        &mut self,
        runtime: &rt::Context,
        request: &Request<'_>,
        at: usize,
    ) -> Result<Planned, Vec<Diagnostic>> {
        self.plan_since(runtime, request, at, None).await
    }

    /// Plans the units of this context that changes since the revision can affect.
    pub(crate) async fn plan_since(
        &mut self,
        runtime: &rt::Context,
        request: &Request<'_>,
        at: usize,
        since: Option<&str>,
    ) -> Result<Planned, Vec<Diagnostic>> {
        let mode = Mode::Check;
        let Some(base) = since else {
            let plan = &self.contexts[at].request;
            return self
                .session
                .planned(runtime, request, &self.root, (plan, mode), None)
                .await;
        };
        let store = self.session.store("check")?;
        let (plan, selection, warnings) = self.selected(runtime, (at, Some(base)), &store).await?;
        let mut result = self
            .session
            .planned(runtime, request, &self.root, (&plan, mode), None)
            .await?;
        result.selection = selection;
        result.warnings.extend(warnings);
        Ok(result)
    }

    /// The check of the context at `at` (see [`execute`](super::execute)). Its outcome stays in the store when another
    /// context fails. With `since`, the plan of the context keeps only the units that the changes since that base can affect.
    /// One comparison serves each context, and the same engine plans each context at the base.
    ///
    /// # Errors
    ///
    /// The errors of [`execute`](super::execute).
    pub async fn check(
        &mut self,
        runtime: &rt::Context,
        request: &Request<'_>,
        (at, since): (usize, Option<&str>),
        (fail_fast, feed): (bool, Option<Arc<crate::exec::Feed>>),
    ) -> Result<Build, Vec<Diagnostic>> {
        let store = self.session.store("check")?;
        self.checked[at] = None;
        let (mut plan, selection, warnings) = self.selected(runtime, (at, since), &store).await?;
        let full = plan == self.contexts[at].request;
        self.execution(runtime, &mut plan).await?;
        let mode = Mode::Check;
        let options = (fail_fast, feed, None);
        let mut build = self
            .session
            .build(runtime, request, &self.root, (&plan, mode, store), options)
            .await?;
        if full && build.passed() {
            self.checked[at] = build.outcome.as_ref().ok().cloned();
        }
        build.selection = selection;
        for warning in warnings {
            if !build.warnings.contains(&warning) {
                build.warnings.push(warning);
            }
        }
        Ok(build)
    }

    /// Isolation changes only the feature floor of a domain. Without that floor, both contexts
    /// request the same execution in this revision. Keep their labels and selections separate.
    async fn execution(
        &mut self,
        runtime: &rt::Context,
        plan: &mut crate::plan::Request,
    ) -> Result<(), Vec<Diagnostic>> {
        if plan.isolated && plan.msrv.is_none() {
            let outline = self.session.engine.get::<project::Load>(runtime, &self.root).await?;
            plan.isolated = outline.settings.domain_features();
        }
        Ok(())
    }

    /// The roots that this context can check, the causes of its selection, and the warnings for skipped nightly crates.
    async fn selected(
        &mut self,
        runtime: &rt::Context,
        (at, since): (usize, Option<&str>),
        store: &Path,
    ) -> Result<
        (
            crate::plan::Request,
            Option<crate::ops::since::Selection>,
            Vec<Diagnostic>,
        ),
        Vec<Diagnostic>,
    > {
        let mut plan = self.contexts[at].request.clone();
        let mode = Mode::Check;
        let key = crate::plan::Plan::key(&self.root, &plan, mode);
        // A shard of `sr ci` selects the roots of its items in the request of the context.
        let shard = match plan.selected {
            Some(_) => {
                let selection = (key.0.clone(), key.1.clone());
                Some(
                    self.session
                        .engine
                        .get::<crate::plan::KeptIds>(runtime, &selection)
                        .await?,
                )
            }
            None => None,
        };
        let toolchain = self.session.engine.get::<crate::plan::Compiler>(runtime, &key).await?;
        let units = self.session.engine.get::<crate::plan::Plan>(runtime, &key).await?;
        let unstable = unstable(
            &mut self.session.engine,
            runtime,
            &self.root,
            (&units, toolchain.nightly()),
        )
        .await?;
        let mut selection = None;
        if let Some(since) = since {
            let engine = &mut self.session.engine;
            let selected = (since, &mut self.compared, crate::ops::since::Work::Build);
            let (chosen, request) =
                crate::ops::since::select(engine, runtime, &self.root, (&plan, mode, store), selected).await?;
            (selection, plan) = (Some(chosen), request);
        }
        // A crate for a nightly compiler stays out of the plan, as no other compiler reads it.
        let skipped: Vec<_> = (units.units.iter().zip(&unstable))
            .filter_map(|(unit, attribute)| Some((unit, attribute.as_ref()?)))
            .collect();
        if !skipped.is_empty() {
            let kept: Vec<_> = match plan.selected {
                Some(_) => {
                    let selection = ((*self.root).clone(), plan.clone());
                    let engine = &mut self.session.engine;
                    engine.get::<crate::plan::KeptIds>(runtime, &selection).await?.to_vec()
                }
                None => units.roots.iter().map(|root| units.units[root.index()].id).collect(),
            };
            let kept = kept
                .into_iter()
                .filter(|id| skipped.iter().all(|(unit, _)| unit.id != *id));
            plan.selected = Some(crate::plan::Kept::new(kept.collect()));
        }
        let names = Arc::clone(self.session.engine.names());
        let names = names.read();
        // The plan of a shard also holds each left-out root that a root of an item needs. The plan job gave the warning
        // of each left-out root, so a shard warns only of one that its selection holds.
        let warned =
            (skipped.into_iter()).filter(|(unit, _)| shard.as_ref().is_none_or(|shard| shard.contains(&unit.id)));
        let warnings = warned
            .map(|(unit, attribute)| unchecked(&names, unit, (attribute, &toolchain)))
            .collect();
        Ok((plan, selection, warnings))
    }

    /// The build toolchain of the project, which each policy context selects.
    ///
    /// # Errors
    ///
    /// The errors of the selection and of the discovery of the toolchain.
    async fn toolchain(
        &mut self,
        runtime: &rt::Context,
    ) -> Result<Value<crate::toolchain::Toolchain>, Vec<Diagnostic>> {
        let selection = self
            .session
            .engine
            .get::<project::Selected>(runtime, &self.root)
            .await?;
        self.session
            .engine
            .get::<crate::toolchain::Find>(runtime, &selection)
            .await
    }

    /// The plan and the retained facts of each context, in order, which each invariant reads. It starts
    /// no compiler.
    ///
    /// # Errors
    ///
    /// SR5001 when no store is configured, and the errors of each plan.
    async fn evidence(&mut self, runtime: &rt::Context) -> Result<Vec<Evidence>, Vec<Diagnostic>> {
        let store = self.session.store("read compiler evidence")?;
        let mut read = Vec::with_capacity(self.contexts.len());
        for (at, context) in self.contexts.clone().into_iter().enumerate() {
            let key = crate::plan::Plan::key(&self.root, &context.request, Mode::Check);
            let units = self.session.engine.get::<crate::plan::Plan>(runtime, &key).await?;
            let compiler = self.session.engine.get::<crate::plan::Compiler>(runtime, &key).await?;
            let checked = self.checked[at].clone();
            read.push(
                self.read(runtime, &store, &context, (units, &compiler), checked)
                    .await?,
            );
        }
        Ok(read)
    }

    /// The evidence of `context`, whose plan is `units` and whose toolchain is `compiler`, from the retained results in
    /// `store`.
    ///
    /// # Errors
    ///
    /// The errors of the retained results and of each crate prelude that the lowering read.
    async fn read(
        &mut self,
        runtime: &rt::Context,
        store: &Path,
        context: &crate::plan::Context,
        (units, compiler): (Value<crate::plan::Units>, &Value<Toolchain>),
        checked: Option<Value<crate::exec::Outcome>>,
    ) -> Result<Evidence, Vec<Diagnostic>> {
        // The toolchain of the context decides whether its compiles keep a record of unused externs.
        let records = (compiler.capabilities.each()).any(|(name, has)| has && name == "unused-externs-silent");
        let toolchain = match &compiler.origin {
            crate::toolchain::Origin::Local(name) | crate::toolchain::Origin::Installed(name) => name.clone(),
        };
        // The attributes of the owned lint in the crate prelude of each member, as its lowering read them. A toolchain
        // with no record has no attribute to name.
        let mut owned = Vec::with_capacity(units.units.len());
        for unit in &units.units {
            let member_root = records
                .then(|| unit.member_root(&self.root.dir, &self.session.engine.names().read()))
                .flatten();
            owned.push(match member_root {
                Some(path) => self
                    .session
                    .engine
                    .get::<project::CratePrelude>(runtime, &path)
                    .await?
                    .0
                    .clone(),
                None => Vec::new(),
            });
        }
        let mode = Mode::Check;
        let mut plan = context.request.clone();
        self.execution(runtime, &mut plan).await?;
        let key = ((*self.root).clone(), plan, (mode, store.to_path_buf()));
        let held = crate::store::Store::new(store.to_path_buf());
        let engine = &mut self.session.engine;
        let known = if let Some(outcome) = checked
            && engine
                .current::<crate::exec::Built>(&key)
                .is_some_and(|(value, _)| std::ptr::eq(value, outcome.as_ref()))
        {
            let lowering = engine
                .get::<crate::plan::Lowered>(runtime, &(key.0, key.1, mode))
                .await?;
            let workspace = crate::store::workspace(&self.root.dir);
            let names = Arc::clone(engine.names());
            let (plan, compiler) = (units.clone(), compiler.clone());
            runtime
                .blocking(0, move || {
                    crate::exec::Retained::checked(
                        &held,
                        &workspace,
                        &outcome,
                        (&plan, &names.read()),
                        (&compiler, &lowering),
                    )
                })
                .await
        } else {
            let (root, plan, (mode, store)) = key;
            let key = (root, plan, (mode, store, false));
            let retained = (*engine.get::<crate::exec::Retained>(runtime, &key).await?).clone();
            runtime
                .blocking(0, move || crate::exec::Retained::facts(&held, retained, None))
                .await
        };
        let nightly = compiler.nightly();
        let unstable = unstable(&mut self.session.engine, runtime, &self.root, (&units, nightly)).await?;
        Ok(Evidence {
            package: context.request.packages[0].clone(),
            label: context.label(),
            units,
            known,
            owned,
            unstable,
            toolchain,
            nightly,
            records,
        })
    }

    /// The unused-dependency invariant of each package of the contexts, with the rows of its other
    /// invariants, from the plan and the retained facts of each of its contexts. It starts no compiler. A package whose
    /// `[lints]` allow the lint has no answer. An unused entry whose crate a source of its package names stays
    /// unverified (`project::Named`). The row of visibility is off until `[lints]` sets `unreachable_pub`: subrosa does
    /// not force that lint (integrator decision of 2026-11-06).
    ///
    /// # Errors
    ///
    /// SR5001 when no store is configured, and the errors of the project and of each plan.
    pub async fn invariants(
        &mut self,
        runtime: &rt::Context,
    ) -> Result<Vec<(crate::evidence::unused::Checked, Vec<crate::evidence::rows::Row>)>, Vec<Diagnostic>> {
        use crate::evidence::{Kind, rows, unused};
        let read = self.evidence(runtime).await?;
        let features = self.features(runtime).await?;
        let (project, _) = project::load_in(runtime, &mut self.session.engine, &self.root).await?;
        let found = self.toolchain(runtime).await?;
        // Each context keeps the target of the command. Its facts and those of the host decide where an entry applies.
        let target = (self.contexts.first()).and_then(|context| context.request.target.clone());
        let target = target.unwrap_or_else(|| found.host.clone());
        let platforms = platforms(runtime, &mut self.session.engine, &self.root, &target).await?;
        // Decoding a package interns its names, so it comes before the read of those names.
        let packages = members(&project, &[])?;
        let interned = Arc::clone(self.session.engine.names());
        let named: Vec<String> = (packages.iter())
            .map(|package| interned.read().text(package.name).to_owned())
            .collect();
        // The directory of a package below the root, with `/` between names.
        let shown = |package: &project::Package| -> String {
            let dir: Vec<_> = (package.dir.components())
                .map(|name| name.as_os_str().to_string_lossy())
                .collect();
            dir.join("/")
        };
        // The aliases that a source of each package with a fuzz crate names: a fuzz crate can use them. The
        // alias with `_` for `-` stands for the library of an entry that no required crate links, whose name no plan
        // holds. The extern name of each other entry decides in `Answer::named`.
        let mut sourced = Vec::with_capacity(packages.len());
        for package in &packages {
            let aliases: Vec<String> = match package
                .crates
                .iter()
                .any(|krate| krate.kind == project::CrateKind::Fuzz)
            {
                true => (package.deps.iter())
                    .filter(|dep| dep.krate.is_none() && dep.class != DepClass::Build)
                    .map(|dep| interned.read().text(dep.name).to_owned())
                    .collect(),
                false => Vec::new(),
            };
            if aliases.is_empty() {
                sourced.push(Vec::new());
                continue;
            }
            let crates = aliases.iter().map(|alias| alias.replace('-', "_")).collect();
            let dir = (self.root.dir.join(shown(package)), package.edition);
            let key = (dir, crates, Vec::new());
            let places = self.session.engine.get::<project::Named>(runtime, &key).await?;
            let named = aliases
                .into_iter()
                .zip(places.iter())
                .filter(|(_, place)| place.is_some());
            sourced.push(named.map(|(alias, _)| alias).collect());
        }
        // Each answer, with the directory of its package below the root and the edition of the package.
        let mut answers = Vec::new();
        for (package, sourced) in packages.into_iter().zip(sourced) {
            let names = interned.read();
            let dir = (shown(&package), package.edition);
            let name = names.text(package.name).to_owned();
            let read: Vec<&Evidence> = read.iter().filter(|read| read.package == name).collect();
            // The policy contexts of a package share the build toolchain.
            let Some(Evidence { toolchain, records, .. }) = read.first() else {
                continue;
            };
            let contexts: Vec<unused::Context<'_>> = read.iter().map(|read| read.context(&names)).collect();
            // A lint of the package replaces the lint of the root with its name, and a package that stands apart takes
            // no lint of the root.
            let root = project.settings.lints.iter().filter(|_| !package.apart);
            let level = |name: &str| {
                (package.lints.iter().chain(root.clone()))
                    .find(|lint| lint.tool.is_none() && lint.name.replace('-', "_") == name)
                    .map(|lint| lint.level)
            };
            let (cfgs, visibility) = (level("unexpected_cfgs"), level("unreachable_pub"));
            let mut rows = vec![
                rows::lint(
                    ("undeclared-cfgs", Kind::CheckCfg),
                    (&name, cfgs, cfgs == Some("allow")),
                    &contexts,
                ),
                rows::lint(
                    ("unreachable-pub", Kind::UnreachablePub),
                    (&name, visibility, visibility.is_none_or(|level| level == "allow")),
                    &contexts,
                ),
                rows::features(&name, &contexts, &features),
            ];
            let private = (package.deps.iter()).any(|dep| {
                dep.class == DepClass::Normal && !dep.spec().public && !matches!(dep.target, project::Target::Crate(_))
            });
            let mut toolchains: Vec<(String, bool)> = Vec::new();
            for read in &read {
                if !toolchains.iter().any(|(toolchain, _)| *toolchain == read.toolchain) {
                    toolchains.push((read.toolchain.clone(), read.nightly));
                }
            }
            rows.push(rows::private(&name, private, &toolchains));
            let level = level(crate::format::rustc::OWNED);
            let checked = |answer| unused::Checked {
                package: name.clone(),
                toolchain: toolchain.clone(),
                records: *records,
                level,
                answer,
            };
            if level == Some("allow") {
                answers.push((checked(unused::Answer::default()), rows, dir));
                continue;
            }
            let entries = (package.deps.iter())
                .filter(|dep| !matches!(dep.target, project::Target::Crate(_)))
                .map(|dep| {
                    let entry = unused::Entry {
                        class: dep.class,
                        krate: (dep.krate)
                            .and_then(|krate| package.crates.get(krate as usize))
                            .map(|krate| (names.text(krate.name).to_owned(), krate.kind)),
                        alias: names.text(dep.name).to_owned(),
                        when: dep.spec().condition().cloned(),
                    };
                    let enabling = dep.spec().optional.then(|| {
                        (package.features.iter())
                            .filter(|feature| {
                                feature
                                    .entries(&names)
                                    .any(|entry| entry == project::Entry::Dep(names.text(dep.name)))
                            })
                            .map(|feature| names.text(feature.name).to_owned())
                            .collect()
                    });
                    unused::Declared {
                        entry,
                        files: dep.spec().artifact.is_some(),
                        admits: platforms.by_role(dep),
                        enabling,
                    }
                })
                .collect();
            let doctests = crate::plan::doctests(&package).is_some();
            let features = (package.features.iter())
                .map(|feature| names.text(feature.name).to_owned())
                .filter(|feature| feature != "default")
                .collect();
            let allowed = (project.settings.allow.iter())
                .filter(|entry| entry.rule == "unused-dependencies")
                .filter(|entry| matches!(&entry.scope, project::Scope::Package(scope) if *scope == name))
                .flat_map(|entry| (entry.aliases.iter()).map(move |alias| (alias.clone(), entry)))
                .collect();
            let fuzz = (package.crates.iter())
                .filter(|krate| krate.kind == project::CrateKind::Fuzz)
                .map(|krate| names.text(krate.name).to_owned())
                .collect();
            let package = unused::Package {
                name: &name,
                entries,
                features,
                doctests,
                fuzz,
                sourced,
                allowed,
            };
            answers.push((checked(unused::check(&package, &contexts)), rows, dir));
        }
        // An allowance of a package that the project does not have keeps nothing. It belongs to no selected package, so
        // only a query of each member names it, as for the row of a lock.
        let level = (project.settings.lints.iter())
            .find(|lint| lint.tool.is_none() && lint.name.replace('-', "_") == crate::format::rustc::OWNED)
            .map(|lint| lint.level);
        let absent = (project.settings.allow.iter())
            .filter(|entry| entry.rule == "unused-dependencies" && level != Some("allow"))
            .filter(|_| self.contexts.len() == self.every.len());
        for allowance in absent {
            let project::Scope::Package(name) = &allowance.scope else {
                continue;
            };
            if named.contains(name) {
                continue;
            }
            let stale = (allowance.aliases.iter())
                .map(|alias| unused::Stale {
                    alias: alias.clone(),
                    declared: false,
                    imported: allowance.imported(),
                    linked: None,
                })
                .collect();
            let answer = unused::Answer {
                stale,
                absent: true,
                ..unused::Answer::default()
            };
            // No context compiles such a package, so it names no toolchain.
            let checked = unused::Checked {
                package: name.clone(),
                toolchain: String::new(),
                records: true,
                level,
                answer,
            };
            answers.push((checked, Vec::new(), (String::new(), project::Edition::E2024)));
        }
        let mut checked = Vec::with_capacity(answers.len());
        for (mut answer, rows, (dir, edition)) in answers {
            let unused = &answer.answer.unused;
            if !unused.is_empty() {
                let key = (
                    (self.root.dir.join(&dir), edition),
                    unused.iter().map(|unused| unused.name.clone()).collect(),
                    Vec::new(),
                );
                let places = self.session.engine.get::<project::Named>(runtime, &key).await?;
                answer.answer.named(&dir, &places);
            }
            let linked: Vec<String> = (answer.answer.stale.iter())
                .filter_map(|stale| stale.linked.as_ref().map(|(_, name, _)| name.clone()))
                .collect();
            if !linked.is_empty() {
                let key = ((self.root.dir.join(&dir), edition), linked, Vec::new());
                let places = self.session.engine.get::<project::Named>(runtime, &key).await?;
                answer.answer.kept(&places);
            }
            checked.push((answer, rows));
        }
        Ok(checked)
    }

    /// The MSRV row of each selected package: `passed` when each unit of a member in each of its MSRV
    /// contexts has a producer, and `violated` with SR4021 or with the errors of a plan of such a context. A package that
    /// states no `rust-version` has an `off` row. A read-only query installs no toolchain, so an MSRV context whose
    /// toolchain no earlier command found is missing work, which `sr check --msrv` does.
    ///
    /// # Errors
    ///
    /// SR5001 when no store is configured, and the errors of the project and of each retained result.
    pub async fn minimums(
        &mut self,
        runtime: &rt::Context,
    ) -> Result<Vec<crate::evidence::rows::Row>, Vec<Diagnostic>> {
        use crate::evidence::rows::{Finding, Row, built};
        let store = self.session.store("read compiler evidence")?;
        let (project, _) = project::load_in(runtime, &mut self.session.engine, &self.root).await?;
        // Each context keeps the profile and the target of the command, as `sr check --msrv` gives them.
        let Some(first) = self.contexts.first().map(|context| context.request.clone()) else {
            return Ok(Vec::new());
        };
        let mut promises = crate::plan::promises(&project, first.target.as_deref())?;
        for (_, promise) in &mut promises {
            for context in promise.iter_mut().flatten() {
                context.request.profile.clone_from(&first.profile);
            }
        }
        let found = |error: &Diagnostic| Finding {
            message: error.message.clone(),
            place: None,
            fix: error.help.first().cloned(),
        };
        let mut selected: Vec<String> = (self.contexts.iter())
            .map(|context| context.request.packages[0].clone())
            .collect();
        selected.dedup();
        let mut rows = Vec::with_capacity(selected.len());
        for name in selected {
            let (mut read, mut findings, mut missing) = (Vec::new(), Vec::new(), Vec::new());
            match (promises.iter()).find(|(package, _)| *package == name) {
                None => {
                    rows.push(Row::new("msrv", &name, (None, true)));
                    continue;
                }
                Some((_, Err(error))) => findings.push(found(error)),
                Some((_, Ok(contexts))) => {
                    for context in contexts {
                        let key = crate::plan::Plan::key(&self.root, &context.request, Mode::Check);
                        let saved = self.session.engine.saved::<crate::plan::Compiler>(runtime, &key).await;
                        if saved.is_none_or(|toolchain| !toolchain.rustc.is_file()) {
                            let bound = context
                                .request
                                .msrv
                                .as_ref()
                                .map(ToString::to_string)
                                .unwrap_or_default();
                            let label = context.label();
                            missing.push(format!(
                                "context `{label}` needs rustc {bound}, which `sr check --msrv` installs"
                            ));
                            continue;
                        }
                        let units = match self.session.engine.get::<crate::plan::Plan>(runtime, &key).await {
                            Ok(units) => units,
                            Err(errors) => {
                                findings.extend(errors.iter().map(found));
                                continue;
                            }
                        };
                        let compiler = self.session.engine.get::<crate::plan::Compiler>(runtime, &key).await?;
                        read.push(self.read(runtime, &store, context, (units, &compiler), None).await?);
                    }
                }
            }
            let names = self.session.engine.names().read();
            let contexts: Vec<_> = read.iter().map(|read| read.context(&names)).collect();
            let mut row = built("msrv", &name, &contexts);
            row.findings = findings;
            row.missing.splice(0..0, missing);
            if !row.missing.is_empty() {
                row.coverage = crate::evidence::Coverage::Missing;
            }
            rows.push(row);
        }
        Ok(rows)
    }

    /// The row of duplicate versions of each lock: each package with records in two buckets, or two
    /// records of one bucket, that no unexpired entry of `[policy.allow] duplicates` allows. A row of a lock belongs to
    /// no package, so a query that selects some packages gives none.
    ///
    /// # Errors
    ///
    /// The errors of the project and of each lock.
    pub async fn duplicates(
        &mut self,
        runtime: &rt::Context,
    ) -> Result<Vec<crate::evidence::rows::Row>, Vec<Diagnostic>> {
        use crate::evidence::rows::{Finding, Row};
        if self.contexts.len() != self.every.len() {
            return Ok(Vec::new());
        }
        let (project, _) = project::load_in(runtime, &mut self.session.engine, &self.root).await?;
        let (settings, now) = (&project.settings, crate::resolve::instant());
        let mut rows = Vec::with_capacity(project.domains.len());
        for (index, domain) in project.domains.iter().enumerate() {
            let key = ((*self.root).clone(), index);
            let lock = self
                .session
                .engine
                .get::<crate::resolve::Replayed>(runtime, &key)
                .await?;
            let file = crate::resolve::file(index, &domain.name);
            let mut row = Row::new(
                "duplicate-versions",
                "",
                (Some(settings.duplicates.unwrap_or("deny-public")), false),
            );
            for (name, buckets) in crate::resolve::duplicates(&lock) {
                if (settings.allow.iter()).any(|entry| entry.allows(&name, &buckets, now)) {
                    continue;
                }
                let packages: Vec<_> = (lock.packages.iter())
                    .filter_map(|package| {
                        let (named, _, source) = crate::resolve::identity_of(&package.identity)?;
                        (named == name).then(|| (package.version.clone(), source))
                    })
                    .collect();
                row.findings.push(Finding {
                    message: crate::resolve::duplicated(&name, &format!("`{file}`"), &packages),
                    place: None,
                    fix: Some(crate::resolve::consolidate(&name, &buckets)),
                });
            }
            row.lock = Some(file);
            rows.push(row);
        }
        Ok(rows)
    }

    /// The features of each selected private package ([`crate::plan::Features`]), from the plans of
    /// [`crate::plan::feature_requests`].
    ///
    /// # Errors
    ///
    /// The errors of the project, and those of each single context that does not plan. Such a context leaves each
    /// feature unknown, so the required check fails with its errors and never passes in silence.
    pub async fn features(&mut self, runtime: &rt::Context) -> Result<crate::plan::Features, Vec<Diagnostic>> {
        let (project, _) = project::load_in(runtime, &mut self.session.engine, &self.root).await?;
        let mut selected: Vec<String> = self
            .contexts
            .iter()
            .map(|context| context.request.packages[0].clone())
            .collect();
        selected.dedup();
        let (mut planned, mut errors) = (Vec::new(), Vec::new());
        for (merged, alone) in crate::plan::feature_requests(&project, &self.every, &selected)? {
            let key = crate::plan::Plan::key(&self.root, &merged, Mode::Check);
            if let Ok(units) = self.session.engine.get::<crate::plan::Plan>(runtime, &key).await {
                planned.push(units);
                continue;
            }
            // A merged request fails where each of its contexts plans when they enable two features of one group. Only
            // the errors of a single context count.
            for request in alone {
                let key = crate::plan::Plan::key(&self.root, &request, Mode::Check);
                match self.session.engine.get::<crate::plan::Plan>(runtime, &key).await {
                    Ok(units) => planned.push(units),
                    Err(failed) => errors.extend(failed),
                }
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        let planned: Vec<&crate::plan::Units> = planned.iter().map(|units| &**units).collect();
        let names = Arc::clone(self.session.engine.names());
        crate::plan::features(&project, (&planned, &names), &selected)
    }

    /// Each feature that the unified context of the isolated context at `at` borrows from another member.
    /// Empty for a context that is not isolated, and for a unified context that does not plan.
    pub async fn borrowed(&mut self, runtime: &rt::Context, at: usize) -> Vec<String> {
        let isolated = &self.contexts[at];
        let unified = (self.every.iter()).find(|context| {
            !context.request.isolated
                && context.name == isolated.name
                && context.request.packages == isolated.request.packages
        });
        let Some(unified) = unified.filter(|_| isolated.request.isolated) else {
            return Vec::new();
        };
        let key = crate::plan::Plan::key(&self.root, &unified.request, Mode::Check);
        match self.session.engine.get::<crate::plan::Plan>(runtime, &key).await {
            Ok(units) => crate::plan::borrowed(&units, &self.session.engine.names().read(), &unified.label()),
            Err(_) => Vec::new(),
        }
    }

    /// Closes the session. Its answer holds each lock that a resolve of the command wrote.
    pub async fn close(mut self, runtime: &rt::Context, request: &Request<'_>) -> Answer<()> {
        let resolved = self.session.resolved().resolved;
        let root = Some(&*self.root);
        self.session
            .answer(runtime, root, request.explain, (Ok(()), resolved))
            .await
    }
}
