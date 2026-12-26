//! Supply-chain evidence for the packages that the required contexts build.

mod lock;
pub(crate) mod review;
pub(crate) mod shipped;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use super::super::query::{Answer, Planned, Request, Session};
use crate::{
    diagnostic::Diagnostic,
    digest::Sha256,
    plan::Place,
    project::{
        self,
        supply::{Supply, licensed},
    },
    source::advisory,
    store::Store,
    sys::rt,
    toolchain::Mode,
};

pub(crate) const COVERAGE: crate::engine::Kind = crate::engine::Kind::of::<lock::Coverage>();

pub(crate) struct Report {
    pub(crate) scope: &'static str,
    pub(crate) snapshot: Sha256,
    pub(crate) team: Option<String>,
    pub(crate) reviews: Vec<[Sha256; 3]>,
    pub(crate) release: Option<(Sha256, usize)>,
    pub(crate) waited: Duration,
    pub(crate) parsed: Duration,
    pub(crate) checked: Duration,
    pub(crate) bytes: usize,
    pub(crate) packages: usize,
    pub(crate) findings: Vec<Diagnostic>,
    pub(crate) warnings: Vec<Diagnostic>,
    pub(crate) deny_exit: u8,
}

type Package = (String, String, String);
type Evidence<'a> = (&'a mut BTreeSet<Package>, &'a mut Findings, &'a Usage);
type Versions<'a> = BTreeMap<&'a str, BTreeSet<(String, &'a str, &'a str)>>;
type License = Result<Option<String>, String>;
type Manifests = BTreeMap<usize, crate::engine::Value<project::Package>>;
type Findings = BTreeMap<(String, String, String, String), Finding>;

#[derive(Default)]
struct Finding {
    fatal: bool,
    direct: Option<bool>,
    contexts: BTreeSet<String>,
    sources: BTreeMap<String, String>,
}

/// Keep each source and its advice, even when a second database publishes a different range for the same ID.
fn affected(
    findings: &mut Findings,
    issue: &advisory::Advisory,
    origin: &str,
    version: String,
    context: String,
    direct: Option<bool>,
    fatal: bool,
) {
    let finding = findings
        .entry((issue.package.clone(), version, issue.id.clone(), String::new()))
        .or_default();
    finding.fatal |= fatal;
    finding.direct = finding.direct.max(direct);
    finding.contexts.insert(context);
    finding.sources.entry(origin.to_owned()).or_insert_with(|| issue.fix());
}

/// Finds duplicate exemptions at package identities. A tree root has depth one.
fn exempt<'a, I: IntoIterator<Item = usize>>(
    rules: &[project::supply::Skip],
    packages: impl IntoIterator<Item = (&'a str, Option<&'a crate::format::semver::Version>)>,
    children: impl Fn(usize) -> I,
) -> BTreeSet<usize> {
    let mut result = BTreeSet::new();
    if rules.is_empty() {
        return result;
    }
    let mut pending = std::collections::BinaryHeap::new();
    for (id, (name, version)) in packages.into_iter().enumerate() {
        for rule in rules {
            if rule.package == name
                && rule
                    .version
                    .as_ref()
                    .is_none_or(|r| version.is_some_and(|v| r.matches(v)))
            {
                pending.push((rule.depth.unwrap_or(1).saturating_sub(1), id));
            }
        }
    }
    while let Some((remaining, id)) = pending.pop() {
        if result.insert(id) && remaining > 0 {
            pending.extend(children(id).into_iter().map(|child| (remaining - 1, child)));
        }
    }
    result
}

/// Reading compiler facts needs the pinned compiler and its host standard library.
fn compiler(selection: &crate::toolchain::Selection) -> crate::toolchain::Selection {
    crate::toolchain::Selection {
        components: Vec::new(),
        std: Vec::new(),
        ..selection.clone()
    }
}

/// Uses the build planner and the source receipts of the current CI session. The lock never holds the snapshot.
pub(crate) async fn run(
    runtime: &rt::Context,
    request: &Request<'_>,
    wanted: &crate::plan::Request,
) -> Answer<Result<Report, Diagnostic>> {
    Session::found(runtime, request, async |session, root| {
        session.lend_resolves(request.locked);
        let report = assess(session, runtime, request, root, wanted, false).await?;
        if report
            .as_ref()
            .is_ok_and(|result| result.findings.is_empty() && result.team.is_none() && result.reviews.is_empty())
        {
            session.admitted = Some(root.as_ref().clone());
        }
        Ok(report)
    })
    .await
}

/// Verify every archive before a signing job replaces the team's complete set. Never open a project.
pub(crate) async fn publish(
    runtime: &rt::Context,
    request: &Request<'_>,
    path: &std::path::Path,
) -> Result<usize, Vec<Diagnostic>> {
    let machine = super::super::query::machine_of(runtime, request).await?;
    let trust = advisory::Trust::read(&machine.settings).map_err(|e| vec![e])?;
    let store = Store::new(
        machine
            .store
            .ok_or_else(|| vec![Diagnostic::error("SR6019", "the signing job needs a store")])?,
    );
    let net = crate::sys::net::client::Net::new(machine.net);
    trust
        .verify(runtime, &net, &store, advisory::Job::Publish(path))
        .await
        .map(|_| trust.count())
        .map_err(|e| vec![e])
}

/// Inspects a workspace under its lock. Cargo trials keep all translated files in the store.
pub(crate) async fn audit(
    runtime: &rt::Context,
    request: &Request<'_>,
    refresh: bool,
) -> Answer<Result<Report, Diagnostic>> {
    Session::found(runtime, request, async |session, root| {
        let mut root = root.as_ref().clone();
        if root.trial.is_some() {
            project::import::audit_policy(
                &mut crate::engine::At {
                    runtime,
                    engine: &mut session.engine,
                },
                &root.dir,
            )
            .await?;
            // A build keeps translated files under target. An audit must leave even a fresh checkout untouched.
            let store = Store::new(session.store("audit Cargo.lock")?);
            let operation = session.operation(&store);
            let dir = runtime
                .blocking(0, move || operation.dir())
                .await
                .map_err(|error| vec![crate::ops::store::failed(&error)])?;
            root.trial = Some(dir.join("audit").into());
            let (_, moved) = crate::ops::import::trial_native(runtime, &mut session.engine, &root, true).await?;
            if moved {
                session.engine.next_revision();
            }
            // The lowering decides the shape of the root: a package with a fuzz crate becomes a workspace.
            let native = root.native().to_path_buf();
            root.workspace = (session.engine.get::<project::Shape>(runtime, &native).await?).is_some();
        }
        session.lend_resolves(true);
        assess(
            session,
            runtime,
            request,
            &root,
            &crate::plan::Request::default(),
            refresh,
        )
        .await
    })
    .await
}

/// Keep one shortest prefix per parent. A diamond needs both incoming edges, and a cycle must end.
struct Paths {
    parents: Vec<Vec<usize>>,
    previous: Vec<Option<usize>>,
}

impl Paths {
    fn new(mut queue: Vec<usize>, edges: Vec<Vec<usize>>) -> Self {
        let mut parents = vec![Vec::new(); edges.len()];
        for (i, children) in edges.iter().enumerate() {
            for &child in children {
                parents[child].push(i);
            }
        }
        let mut previous = vec![None; edges.len()];
        for &root in &queue {
            previous[root] = Some(root);
        }
        // Each package enters the queue once.
        let mut at = 0;
        while let Some(&parent) = queue.get(at) {
            at += 1;
            for &child in &edges[parent] {
                if previous[child].is_none() {
                    previous[child] = Some(parent);
                    queue.push(child);
                }
            }
        }
        Self { parents, previous }
    }

    fn describe<'a>(&self, id: usize, context: &str, name: impl Fn(usize) -> &'a str) -> String {
        // Bound expansion when many incoming edges share a deep chain. Always mark omitted paths.
        const PARENTS: usize = 32;
        const DEPTH: usize = 64;
        let mut paths = BTreeSet::new();
        for &parent in self.parents[id].iter().take(PARENTS) {
            let mut path = vec![name(id)];
            let mut at = parent;
            while at != id {
                if path.len() == DEPTH {
                    path.push("…");
                    break;
                }
                path.push(name(at));
                let Some(before) = self.previous[at] else { break };
                if before == at {
                    break;
                }
                at = before;
            }
            path.reverse();
            paths.insert(path.join(" → "));
        }
        if self.parents[id].len() > PARENTS {
            paths.insert(format!("{} additional parents", self.parents[id].len() - PARENTS));
        }
        if paths.is_empty() {
            context.to_owned()
        } else {
            format!("{context} ({})", paths.into_iter().collect::<Vec<_>>().join(", "))
        }
    }
}

/// Detached inputs have no workspace, target or source tree. Only registry advisories apply.
pub(crate) async fn audit_packages(
    runtime: &rt::Context,
    request: &Request<'_>,
    packages: &[crate::format::lock::cargo::Locked],
    inventory: Option<(usize, Vec<Vec<usize>>)>,
    refresh: bool,
) -> Result<Report, Vec<Diagnostic>> {
    let (session, start) = Session::start(runtime, request).await?;
    let store = Store::new(session.store("audit Cargo.lock")?);
    let snapshot = advisory::snapshot(runtime, &session.client, &store, None, &start, refresh, false).await;
    let result = snapshot.map_err(|error| vec![error]).map(|snapshot| {
        let started = Instant::now();
        let policy = Supply {
            registry_advisories_only: true,
            ..Supply::default()
        };
        let mut findings = Findings::new();
        let now = crate::resolve::instant();
        let mut count = 0;
        let context = if inventory.is_some() {
            "cargo-auditable"
        } else {
            "Cargo.lock"
        };
        let paths = std::cell::LazyCell::new(|| {
            let (roots, edges) = match inventory {
                Some((root, edges)) => (vec![root], edges),
                None => {
                    let roots = packages
                        .iter()
                        .enumerate()
                        .filter_map(|(i, p)| p.source.is_none().then_some(i))
                        .collect();
                    (roots, crate::format::lock::cargo::edges(packages))
                }
            };
            Paths::new(roots, edges)
        });
        for (i, package) in packages.iter().enumerate() {
            let Some(index) = package
                .source
                .as_deref()
                .and_then(|src| src.strip_prefix("registry+").or_else(|| src.strip_prefix("sparse+")))
            else {
                continue;
            };
            let registry = crate::resolve::cargo_source(package, &[]);
            let index = match &registry {
                Some((project::Source::Registry(name), _)) => name.as_ref(),
                _ => index,
            };
            count += 1;
            Check {
                policy: &policy,
                member: false,
                source_git: false,
                registry: true,
                direct: false,
                transitive: false,
                name: &package.name,
                version: Some(&package.version),
                parents: &BTreeSet::new(),
                now,
                context: &|| paths.describe(i, context, |at| &packages[at].name),
                findings: &mut findings,
                used: &Usage::default(),
            }
            .advisories(&snapshot, (None, None), index, None, false);
        }
        report(None, context, &snapshot, count, findings, started.elapsed())
    });
    session.answer(runtime, None, false, (result, Vec::new())).await.result
}

/// Direct builds and shards without the policy item must check the same captured inputs before execution or reuse.
pub(in crate::ops) async fn admit(
    session: &mut Session,
    runtime: &rt::Context,
    request: &Request<'_>,
    root: &project::Root,
    wanted: &crate::plan::Request,
) -> Result<Vec<Diagnostic>, Vec<Diagnostic>> {
    if root.trial.is_some() || session.admitted.as_ref() == Some(root) {
        return Ok(Vec::new());
    }
    let outline = session.engine.get::<project::Load>(runtime, root).await?;
    if !outline.settings.required.contains(&"supply-chain") {
        return Ok(Vec::new());
    }
    let report = assess(session, runtime, request, root, wanted, false)
        .await?
        .map_err(|error| vec![error])?;
    if report.findings.is_empty() {
        Ok(report.warnings)
    } else {
        Err(report.findings)
    }
}

pub(in crate::ops) fn resolve_expiries<'a>(
    policy: &'a Supply,
    snapshot: &advisory::Snapshot,
) -> Result<std::borrow::Cow<'a, Supply>, Diagnostic> {
    let mut resolved = std::borrow::Cow::Borrowed(policy);
    if policy.exceptions.iter().any(|e| e.relative) {
        for exception in resolved.to_mut().exceptions.iter_mut().filter(|e| e.relative) {
            exception.expires = snapshot.deadline(&exception.rule, exception.expires)?;
            exception.relative = false;
        }
    }
    Ok(resolved)
}

async fn assess(
    session: &mut Session,
    runtime: &rt::Context,
    request: &Request<'_>,
    root: &project::Root,
    wanted: &crate::plan::Request,
    refresh: bool,
) -> Result<Result<Report, Diagnostic>, Vec<Diagnostic>> {
    let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
    let default = Supply::default();
    let policy = project.settings.supply.as_deref().unwrap_or(&default);
    let store = Store::new(session.store("supply-chain")?);
    let acquired = Instant::now();
    let snapshot = match session
        .snapshot(runtime, root, &store, Some(policy), refresh, false)
        .await
    {
        Ok(snapshot) => snapshot,
        Err(error) => return Ok(Err(error)),
    };
    let resolved = match resolve_expiries(policy, &snapshot) {
        Ok(policy) => policy,
        Err(error) => return Ok(Err(error)),
    };
    let policy = resolved.as_ref();
    let restored = if snapshot.parsed.is_zero() {
        acquired.elapsed()
    } else {
        Duration::ZERO
    };
    let toolchain_issues: Vec<_> = snapshot
        .indexes()
        .flat_map(|(source, records)| records.iter().filter(|a| a.toolchain).map(move |a| (source, a)))
        .collect();
    let started = Instant::now();
    let now = crate::resolve::instant();
    let mut findings = Findings::new();
    for exception in policy.exceptions.iter().filter(|e| now >= e.expires) {
        findings
            .entry((
                exception.package.clone(),
                String::new(),
                format!("expired-exception:{}", exception.rule),
                format!(
                    "the exception for `{}` expired. Review its expiry and reason ({})",
                    exception.rule, exception.reason
                ),
            ))
            .or_default();
    }
    let mut packages = BTreeSet::new();
    let check_yanks = policy.yank_level() != "allow";
    let need_versions = check_yanks || policy.check_patches();
    let mut selected = BTreeSet::new();
    let mut licenses = BTreeMap::new();
    let used = Usage::default();
    let check_toolchain = |release: &crate::format::semver::Version,
                           (os, arch): (Option<&str>, Option<&str>),
                           label: &str,
                           findings: &mut Findings| {
        for &(origin, issue) in toolchain_issues.iter().filter(|(_, a)| a.affects(release, os, arch)) {
            if let Some(i) = policy.exceptions.iter().position(|e| {
                (e.package.as_str(), e.rule.as_str()) == (issue.package.as_str(), issue.id.as_str())
                    && e.version.as_ref().is_none_or(|r| r.matches(release))
                    && now < e.expires
                    && e.via.is_empty()
            }) {
                used.exceptions.borrow_mut().insert(i);
                continue;
            }
            affected(
                findings,
                issue,
                origin,
                release.to_string(),
                label.to_owned(),
                None,
                true,
            );
        }
    };
    let coverage = if policy.full_lock {
        Some(session.engine.get::<lock::Coverage>(runtime, root).await?)
    } else {
        None
    };
    let mut reviews = match &coverage {
        Some(entries) if !policy.require_reviews.is_empty() => {
            review::check(
                session,
                runtime,
                &root.dir,
                &store,
                &policy.require_reviews,
                &project.settings.registries,
                entries,
            )
            .await?
        }
        _ => review::Results::default(),
    };
    let needs_plan = !policy.full_lock
        || policy
            .scan
            .as_ref()
            .is_some_and(|s| s.bypass.iter().any(|b| !b.features.is_empty()))
        || !policy.features.is_empty()
        || !policy.graph_features.is_empty()
        || [
            policy.workspace_defaults.as_deref(),
            policy.external_defaults.as_deref(),
        ]
        .into_iter()
        .any(|level| matches!(level, Some("warn" | "deny")))
        || policy.std_replacements.as_deref().is_some_and(|level| level != "allow");
    let mut targets: Vec<_> = policy.targets.iter().map(|t| Some(t.as_str())).collect();
    if let Some(target) = wanted.target.as_deref()
        && !targets.contains(&Some(target))
    {
        targets.push(Some(target));
    }
    if targets.is_empty() {
        targets.push(None)
    }
    // The compiler of the project, and that of each lock domain that names one.
    let named = match needs_plan || toolchain_issues.is_empty() {
        true => 0,
        false => project.domains.len(),
    };
    for domain in 0..named {
        let selected = match domain {
            0 => Some((*session.engine.get::<project::Selected>(runtime, root).await?).clone()),
            _ => {
                let key = (root.clone(), domain);
                (*session.engine.get::<project::DomainCompiler>(runtime, &key).await?).clone()
            }
        };
        if let Some(selected) = &selected {
            let found = (session
                .engine
                .get::<crate::toolchain::Find>(runtime, &compiler(selected)))
            .await?;
            check_toolchain(&found.release, (None, None), "full lock", &mut findings);
        }
    }
    let excluded: BTreeSet<_> = coverage
        .iter()
        .flat_map(|list| list.iter())
        .filter(|e| needs_plan && e.excluded)
        .map(|e| e.dir.as_str())
        .collect();
    let mut plans = Vec::new();
    if needs_plan && wanted.selects_features() {
        plans.push(("selected build".to_owned(), wanted.clone()));
    }
    for target in targets.into_iter().filter(|_| needs_plan) {
        let contexts = crate::plan::contexts(&project, target)?;
        if !policy.graph_features.is_empty()
            && let Some(first) = contexts.first()
        {
            let graph = crate::plan::Request {
                kinds: first.request.kinds.clone(),
                target: target.map(str::to_owned),
                profile: wanted.profile.clone(),
                features: crate::plan::Listed::new(policy.graph_features.clone()),
                all_features: policy.all_features,
                default_features: !policy.no_default_features,
                once: true,
                ..crate::plan::Request::default()
            };
            plans.push(("workspace features".into(), graph));
        }
        for mut context in contexts {
            if !wanted.packages.is_empty() && !context.request.packages.iter().any(|p| wanted.packages.contains(p)) {
                continue;
            }
            context.request.profile.clone_from(&wanted.profile);
            context.request.all_features |= policy.all_features;
            context.request.default_features &= !policy.no_default_features;
            plans.push((context.label(), context.request));
        }
    }
    for (label, plan) in plans {
        let planned = session
            .planned(runtime, request, root, (&plan, Mode::Check), None)
            .await?;
        for compiler in planned
            .actions
            .compilers
            .iter()
            .filter(|_| !toolchain_issues.is_empty())
        {
            let found = (session
                .engine
                .get::<crate::toolchain::Find>(runtime, &compiler.selection))
            .await?;
            for (_, facts) in &compiler.facts {
                let cfg = |key: &str| {
                    facts
                        .cfg
                        .iter()
                        .find(|(name, _)| name == key)
                        .and_then(|(_, value)| value.as_deref())
                };
                check_toolchain(
                    &found.release,
                    (cfg("target_os"), cfg("target_arch")),
                    &format!("{label} ({})", facts.target),
                    &mut findings,
                );
            }
        }
        let manifests = manifests(session, runtime, root, &planned).await?;
        let reviewed = if policy.full_lock {
            BTreeMap::new()
        } else {
            license_files(
                runtime,
                (&planned, &manifests),
                policy,
                &root.dir,
                &store,
                &mut licenses,
            )
            .await
        };
        inspect(
            (&planned, &manifests, &excluded),
            policy,
            (&snapshot, &reviewed),
            &label,
            now,
            (&mut packages, &mut findings, &used),
        );
        if policy.full_lock {
            continue;
        }
        if policy.wildcards.as_deref().is_some_and(|level| level != "allow") {
            wildcard(&planned, &manifests, policy, &label, &mut findings);
        }
        if need_versions {
            let names = planned.names.read();
            for (i, unit) in planned.units.units.iter().enumerate() {
                if let Place::Store { registry, .. } = unit.place
                    && let Some(version) = &planned.actions.abi[planned.actions.package[i] as usize].version
                {
                    selected.insert((
                        names.text(registry).to_owned(),
                        names.text(unit.package).to_owned(),
                        version.as_ref().clone(),
                    ));
                }
            }
        }
    }
    if let Some(closure) = &coverage {
        if policy.workspace_duplicates.is_some() || policy.workspace_unused.is_some() {
            workspace_dependencies(&project, closure, policy, &mut findings)?;
        }
        let mut versions = Versions::new();
        let members: BTreeSet<_> = closure.iter().filter(|e| e.member).map(|e| e.name.as_str()).collect();
        let mut encountered = BTreeSet::new();
        for (id, entry) in closure.iter().enumerate() {
            if entry.excluded && !policy.audit_full_lock && entry.vet.is_none() && !reviews.rejected.contains_key(&id) {
                continue;
            }
            let manifest = match &entry.source {
                project::Source::Path(_) if entry.member => {
                    session
                        .engine
                        .get::<project::Resolve>(runtime, &(root.clone(), entry.dir.clone().into()))
                        .await?
                }
                project::Source::Path(_) => {
                    session
                        .engine
                        .get::<project::Dependency>(runtime, &(root.dir.clone(), entry.dir.clone().into()))
                        .await?
                }
                _ => {
                    session
                        .engine
                        .get::<crate::source::Acquired>(runtime, &entry.dir)
                        .await?
                }
            };
            let (source, allowed_source) = match &entry.source {
                project::Source::Registry(registry) => {
                    let origin = project::registry(&project.settings.registries, registry);
                    if need_versions && (!entry.excluded || policy.audit_full_lock) {
                        selected.insert((registry.to_string(), entry.name.clone(), entry.version.clone()));
                    }
                    (origin, !entry.excluded && used.allowed(policy, origin, false))
                }
                project::Source::Git { url, .. } => (url.as_str(), !entry.excluded && used.allowed(policy, url, true)),
                project::Source::Path(dir) => (dir.as_str(), entry.member || allowed_path(policy, dir)),
            };
            let name = entry.name.as_str();
            let parents = entry.parents.iter().map(String::as_str).collect();
            let mut check = Check {
                member: entry.member,
                registry: matches!(entry.source, project::Source::Registry(_)),
                source_git: matches!(entry.source, project::Source::Git { .. }),
                direct: entry.parents.iter().any(|s| members.contains(s.as_str())),
                transitive: entry.parents.iter().any(|s| !members.contains(s.as_str())),
                policy,
                name,
                version: Some(&entry.version),
                parents: &parents,
                now,
                context: &|| {
                    if entry.parents.is_empty() {
                        return "full lock".into();
                    }
                    let paths = entry
                        .parents
                        .iter()
                        .map(|parent| format!("{parent} → {name}"))
                        .collect::<Vec<_>>();
                    format!("full lock ({})", paths.join(", "))
                },
                findings: &mut findings,
                used: &used,
            };
            if let Some((exempt, why)) = &entry.vet {
                check.require(if *exempt { "cargo-vet-exemption" } else { "cargo-vet" }, why.clone());
            }
            if let Some(reason) = reviews.rejected.remove(&id) {
                check.require("signed-review", reason);
            }
            if entry.excluded {
                if policy.audit_full_lock && check.registry {
                    check.advisories(&snapshot, (None, None), source, None, true);
                    packages.insert((name.to_owned(), entry.version.to_string(), source.to_owned()));
                }
                continue;
            }
            if let project::Source::Git { reference, .. } = &entry.source {
                let kind = match crate::view::git_ref(reference) {
                    ("branch", "HEAD") => "any",
                    (kind, _) => kind,
                };
                check.git_spec(kind);
            }
            let dir = match entry.source {
                project::Source::Path(_) => root.dir.join(&entry.dir),
                _ => store.path(&entry.dir),
            };
            if let Some(scan) = &entry.scan {
                let mut exempt = false;
                if let Some(i) = scan.bypass
                    && let Some(policy) = &policy.scan
                {
                    encountered.insert(i);
                    let rule = &policy.bypass[i];
                    exempt = scan.matched
                        && (rule.features.is_empty() || used.disabled.borrow().get(&entry.dir) == Some(&true));
                }
                if !exempt {
                    for (rule, fix) in &scan.issues {
                        check.require(rule, fix.clone());
                    }
                    check.script(&manifest);
                } else if manifest.crates.iter().any(|c| c.kind == project::CrateKind::Build) {
                    used.scripts.borrow_mut().insert(name.to_owned());
                }
            }
            if !entry.skip_license {
                let license =
                    reviewed_license(runtime, name, &manifest, (&dir, &root.dir), policy, &mut licenses).await;
                check.license(source, &manifest, &license);
            }
            check.package(&snapshot, (None, None), source, allowed_source, &manifest);
            for dep in &entry.wildcards {
                check.record(
                    "wildcards",
                    format!("give dependency `{dep}` a bounded version requirement"),
                );
            }
            packages.insert((name.to_owned(), entry.version.to_string(), source.to_owned()));
            if !entry.skip_duplicates && counts_duplicate(policy, name, &parents) {
                versions
                    .entry(name)
                    .or_default()
                    .insert((entry.version.to_string(), source, &entry.dir));
            }
        }
        if let Some(scan) = &policy.scan {
            for (i, rule) in scan.bypass.iter().enumerate() {
                if !encountered.contains(&i) {
                    findings
                        .entry((
                            rule.package.clone(),
                            String::new(),
                            "unmatched-bypass".into(),
                            "remove the unused build bypass".into(),
                        ))
                        .or_default();
                }
            }
        }
        duplicates(versions, policy, "full lock", &mut findings);
    }
    let waived = used.waived.take();
    if check_yanks || !waived.is_empty() {
        const BATCH: usize = crate::resolve::YankStatus::BATCH;
        let mut versions = selected.into_iter();
        for _ in 0..versions.len().div_ceil(BATCH) {
            let batch: Vec<_> = versions.by_ref().take(BATCH).collect();
            let ignored = |(registry, name, version): &(String, String, crate::format::semver::Version)| {
                if waived.is_empty() {
                    return None;
                }
                let source = project::registry(&project.settings.registries, registry);
                waived.get(&(name.clone(), version.to_string(), source.to_owned()))
            };
            let patches = batch
                .iter()
                .enumerate()
                .fold(0_u64, |bits, (i, p)| bits | (u64::from(ignored(p).is_some()) << i));
            if !check_yanks && patches == 0 {
                continue;
            }
            let key = (root.clone(), batch, (refresh && !session.client.offline(), patches));
            // Read the current evidence even when the lock and every build input still match.
            let statuses = session
                .engine
                .recompute::<crate::resolve::YankStatus>(runtime, &key)
                .await?;
            for (package, (status, available)) in key.1.iter().zip(&statuses.1) {
                let (registry, name, version) = package;
                if let Some(ids) = ignored(package) {
                    let constraints = coverage
                        .iter()
                        .flat_map(|list| list.iter())
                        .find(|e| {
                            e.name == *name
                                && e.version == *version
                                && matches!(&e.source,project::Source::Registry(r) if r.as_ref()==registry)
                        })
                        .map_or(&[][..], |entry| entry.constraints.as_slice());
                    for (_, issue, _) in snapshot.matching(name).filter(|(_, a, _)| ids.contains(&a.id)) {
                        if let Some(fix) = available
                            .iter()
                            .filter(|v| !issue.affects(v, None, None) && constraints.iter().all(|r| r.matches(v)))
                            .min()
                        {
                            findings
                                .entry((
                                    name.clone(),
                                    version.to_string(),
                                    "patched".into(),
                                    format!("update `{name}` to {fix} and remove the exception for `{}`", issue.id),
                                ))
                                .or_default();
                        }
                    }
                }
                if !check_yanks {
                    continue;
                }
                if *status == Some(true)
                    && let Some(index) = policy.exceptions.iter().position(|e| {
                        e.rule == "yanked"
                            && e.package == *name
                            && now < e.expires
                            && e.via.is_empty()
                            && e.version.as_ref().is_some_and(|r| r.matches(version))
                    })
                {
                    used.exceptions.borrow_mut().insert(index);
                    continue;
                }
                if *status != Some(false) {
                    let why = if status.is_some() {
                        "yanked the version"
                    } else {
                        "does not list the version"
                    };
                    findings
                        .entry((
                            name.to_owned(),
                            version.to_string(),
                            "yanked".to_owned(),
                            format!("`{registry}` {why}. Update or replace the dependency"),
                        ))
                        .or_default();
                }
            }
        }
    }
    let license_hits: BTreeSet<_> = used
        .exceptions
        .borrow()
        .iter()
        .map(|&i| &policy.exceptions[i])
        .filter(|e| e.rule.starts_with("license:"))
        .map(|e| {
            (
                &e.package,
                e.version.as_ref().map(ToString::to_string),
                &e.via,
                e.expires,
            )
        })
        .collect();
    for (_, exception) in policy
        .exceptions
        .iter()
        .enumerate()
        .filter(|(i, e)| now < e.expires && !used.exceptions.borrow().contains(i))
    {
        let rule = if exception.rule.starts_with("RUSTSEC-")
            || exception.rule.starts_with("CVE-")
            || exception.rule == "yanked"
        {
            "unused-advisories"
        } else if exception.rule == "std-replacements" {
            "unmatched-replacement-ignore"
        } else if exception.rule.starts_with("license:") {
            if license_hits.contains(&(
                &exception.package,
                exception.version.as_ref().map(ToString::to_string),
                &exception.via,
                exception.expires,
            )) {
                continue;
            }
            "unused-licenses"
        } else {
            continue;
        };
        findings
            .entry((
                exception.package.clone(),
                String::new(),
                rule.to_owned(),
                format!("remove the unused exception for `{}`", exception.rule),
            ))
            .or_default();
    }
    used.unused(policy, &packages, &mut findings);
    let scope = if root.trial.is_some() {
        "Cargo full lock · audit only"
    } else {
        match (policy.full_lock, project.settings.required.contains(&"supply-chain")) {
            (true, true) => "full lock · required before builds",
            (false, true) => "selected plans · required before builds",
            (true, false) => "full lock · audit only",
            (false, false) => "selected plans · audit only",
        }
    };
    let mut result = report(
        Some(policy),
        scope,
        &snapshot,
        packages.len(),
        findings,
        started.elapsed() + restored,
    );
    result.reviews = reviews.accepted;
    Ok(Ok(result))
}

/// Detached Cargo locks follow cargo-audit's default severity. The workspace sets its own levels.
fn report(
    policy: Option<&Supply>,
    scope: &'static str,
    snapshot: &advisory::Snapshot,
    packages: usize,
    findings: Findings,
    checked: Duration,
) -> Report {
    let detached = policy.is_none();
    let default = Supply::default();
    let policy = policy.unwrap_or(&default);
    let hash = snapshot.hash;
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut deny_exit = 0;
    for (
        (name, version, rule, fix),
        Finding {
            fatal,
            contexts,
            sources,
            direct,
        },
    ) in findings
    {
        let level = match rule.as_str() {
            "detected-executable-script" => policy.scan.as_ref().map_or("deny", |s| s.interpreted.as_str()),
            "unmatched-bypass"
            | "unmatched-path-bypass"
            | "unmatched-glob"
            | "build-checksum-mismatch"
            | "cargo-vet-exemption" => "warn",
            "unused-allowed-source" => policy.unused_allowed_source.as_deref().unwrap_or("allow"),
            "unused-allowed-org" => policy.unused_allowed_org.as_deref().unwrap_or("allow"),
            "workspace-default-features" => policy.workspace_defaults.as_deref().unwrap_or("allow"),
            "external-default-features" => policy.external_defaults.as_deref().unwrap_or("allow"),
            "unused-allowed-licenses" => policy.unused_allowed_licenses.as_deref().unwrap_or("allow"),
            "no-license-field"
            | "unlicensed"
            | "license-parse"
            | "license-file"
            | "unmatched-replacement-ignore"
            | "unmatched-allow-build-script"
            | "allowed-script-without-script"
            | "unnecessary-skip"
            | "unmatched-skip"
            | "unmatched-skip-root" => "warn",
            "unknown-registry" => policy.unknown_registries.as_deref().unwrap_or("deny"),
            "unknown-git" => policy.unknown_git.as_deref().unwrap_or("deny"),
            "yanked" => policy.yank_level(),
            "patched" => policy.patched.as_deref().unwrap_or("allow"),
            "workspace-duplicates" => policy.workspace_duplicates.as_deref().unwrap_or("allow"),
            "workspace-unused" => policy.workspace_unused.as_deref().unwrap_or("allow"),
            "duplicates" => policy.duplicates.as_deref().unwrap_or("allow"),
            "wildcards" => policy.wildcards.as_deref().unwrap_or("allow"),
            "std-replacements" => policy.std_replacements.as_deref().unwrap_or("allow"),
            "unused-advisories" => policy.unused_advisories.as_deref().unwrap_or("allow"),
            "unused-licenses" => policy.unused_licenses.as_deref().unwrap_or("allow"),
            _ if !fatal && !sources.is_empty() => "warn",
            _ if detached
                && snapshot
                    .database
                    .records
                    .binary_search_by(|a| (&a.package, &a.id).cmp(&(&name, &rule)))
                    .is_ok_and(|i| snapshot.database.records[i].informational.is_some()) =>
            {
                "warn"
            }
            _ => "deny",
        };
        let subject = if version.is_empty() {
            name
        } else {
            format!("{name} {version}")
        };
        let expired = rule.strip_prefix("expired-exception:");
        let label = match rule.as_str() {
            "build-checksum-mismatch" => "checksum-mismatch",
            _ if expired.is_some() => "expired-exception",
            other => other,
        };
        let message = if label == "cargo-vet-exemption" {
            format!("package `{subject}` uses a Cargo Vet exemption")
        } else {
            format!("package `{subject}` violates `{label}`")
        };
        let (mut error, out) = match level {
            "allow" => continue,
            "warn" => (Diagnostic::warning("SR6020", message), &mut warnings),
            _ => {
                // cargo-deny assigns one bit to each failed check. Warnings never set a bit.
                deny_exit |= match expired.unwrap_or(&rule) {
                    "yanked" | "patched" | "unused-advisories" => 1,
                    id if id.starts_with("RUSTSEC-") || id.starts_with("CVE-") => 1,
                    id if id.starts_with("license:") => 4,
                    "license" | "unused-licenses" | "unused-allowed-licenses" => 4,
                    "source"
                    | "unknown-git"
                    | "unknown-registry"
                    | "required-git-spec"
                    | "unused-allowed-source"
                    | "unused-allowed-org" => 8,
                    _ => 2,
                };
                (Diagnostic::error("SR6020", message), &mut errors)
            }
        };
        error = error.note(format!("RustSec snapshot {hash}"));
        if let Some(team) = &snapshot.team {
            error = error.note(format!("signed advisory set {team}"));
        }
        if sources.is_empty() {
            error = error.help(fix);
        } else if snapshot.feeds.is_empty() {
            for fix in sources.into_values() {
                error = error.help(fix);
            }
        } else {
            for (origin, fix) in sources {
                error = error.help(format!("{origin} recommends that you {fix}"));
            }
        }
        if !contexts.is_empty() {
            error = error.note(format!(
                "required by {}",
                contexts.into_iter().collect::<Vec<_>>().join(", ")
            ))
        }
        let evidence = match rule.as_str() {
            id if id.starts_with("RUSTSEC-") || id.starts_with("CVE-") => match direct {
                Some(true) => "direct call to an affected function from project code",
                Some(false) => "transitive call to an affected function through a dependency",
                None => "function reachability remains unverified. This finding uses the affected version",
            },
            "features" | "workspace-default-features" | "external-default-features" => {
                "this rule requires the resolved features of the selected build"
            }
            "license" | "license-file" | "license-parse" | "no-license-field" | "unlicensed" | "build-script" => {
                "this rule requires the package sources"
            }
            _ => "",
        };
        if !evidence.is_empty() {
            error = error.note(evidence);
        }
        out.push(error);
    }
    Report {
        scope,
        snapshot: hash,
        team: snapshot.team.clone(),
        reviews: Vec::new(),
        release: None,
        waited: snapshot.waited,
        parsed: snapshot.parsed,
        checked,
        bytes: snapshot.stored,
        packages,
        findings: errors,
        warnings,
        deny_exit,
    }
}

#[derive(Default)]
struct Usage {
    sources: std::cell::RefCell<BTreeSet<String>>,
    exceptions: std::cell::RefCell<BTreeSet<usize>>,
    licenses: std::cell::RefCell<BTreeSet<usize>>,
    disabled: std::cell::RefCell<BTreeMap<String, bool>>,
    scripts: std::cell::RefCell<BTreeSet<String>>,
    waived: std::cell::RefCell<BTreeMap<Package, BTreeSet<String>>>,
}

impl Usage {
    fn allowed(&self, policy: &Supply, source: &str, git: bool) -> bool {
        let exact = if git {
            Some(&policy.git)
        } else {
            policy.registries.as_ref()
        };
        if !git && exact.is_none() && source == crate::source::CRATES_IO {
            return true;
        }
        let origin = source.strip_prefix("sparse+").unwrap_or(source).trim_end_matches('/');
        let matched = exact
            .into_iter()
            .flatten()
            .find(|id| id.strip_prefix("sparse+").unwrap_or(id).trim_end_matches('/') == origin)
            .or_else(|| {
                if policy.private_sources.is_empty() {
                    return None;
                }
                let (host, path) = project::supply::private_source(source)?;
                policy.private_sources.iter().find(|prefix| {
                    project::supply::private_source(prefix)
                        .is_some_and(|(key, base)| host == key && path.starts_with(base))
                })
            })
            .or_else(|| {
                if !git {
                    return None;
                }
                let url = crate::sys::net::client::Url::parse(origin).ok()?;
                let (owner, _) = url.path().trim_start_matches('/').split_once('/')?;
                policy.orgs.iter().find(|org| {
                    org.split_once('/').is_some_and(|(host, group)| {
                        host.eq_ignore_ascii_case(url.host()) && group.eq_ignore_ascii_case(owner)
                    })
                })
            });
        if let Some(id) = matched {
            self.sources.borrow_mut().insert(id.clone());
        }
        matched.is_some()
    }

    fn unused(&self, policy: &Supply, packages: &BTreeSet<Package>, findings: &mut Findings) {
        let mut report = |subject: &str, rule: &str| {
            findings
                .entry((
                    subject.into(),
                    String::new(),
                    rule.into(),
                    format!("review the policy entry for `{subject}`"),
                ))
                .or_default();
        };
        let used = self.sources.borrow();
        for id in policy
            .registries
            .iter()
            .flatten()
            .chain(&policy.git)
            .chain(&policy.private_sources)
        {
            if id != crate::source::CRATES_IO && !used.contains(id) {
                report(id, "unused-allowed-source");
            }
        }
        for org in &policy.orgs {
            if !used.contains(org) {
                report(org, "unused-allowed-org");
            }
        }
        for (i, license) in policy.licenses.iter().flatten().enumerate() {
            if !self.licenses.borrow().contains(&i) {
                report(license, "unused-allowed-licenses");
            }
        }
        for name in policy.build_scripts.iter().flatten() {
            if !self.scripts.borrow().contains(name) {
                report(
                    name,
                    if packages.iter().any(|p| &p.0 == name) {
                        "allowed-script-without-script"
                    } else {
                        "unmatched-allow-build-script"
                    },
                );
            }
        }
        for skip in &policy.skip_duplicates {
            let mut copies = packages.iter().filter(|p| p.0 == skip.package);
            let matched = copies.clone().any(|p| {
                skip.version
                    .as_ref()
                    .is_none_or(|r| crate::format::semver::Version::parse(&p.1).is_ok_and(|v| r.matches(&v)))
            });
            if !matched {
                report(
                    &skip.package,
                    if skip.depth.is_some() {
                        "unmatched-skip-root"
                    } else {
                        "unmatched-skip"
                    },
                );
            } else if skip.depth.is_none() && copies.nth(1).is_none() {
                report(&skip.package, "unnecessary-skip");
            }
        }
    }
}

/// Applies the policy to a package at its source, version, and place in the dependency graph.
struct Check<'a> {
    policy: &'a Supply,
    member: bool,
    source_git: bool,
    registry: bool,
    direct: bool,
    transitive: bool,
    name: &'a str,
    version: Option<&'a crate::format::semver::Version>,
    parents: &'a BTreeSet<&'a str>,
    now: i64,
    context: &'a dyn Fn() -> String,
    findings: &'a mut Findings,
    used: &'a Usage,
}

impl Check<'_> {
    fn git_spec(&mut self, kind: &str) {
        let rank = |name| project::supply::GIT_SPECS.iter().position(|k| *k == name);
        if let Some(minimum) = self.policy.git_spec.as_deref()
            && rank(kind) < rank(minimum)
        {
            self.record(
                "required-git-spec",
                format!("replace the Git reference `{kind}` with `{minimum}` or a more specific reference"),
            );
        }
    }

    fn via(&self, allowed: &[String]) -> bool {
        !self.parents.is_empty() && self.parents.iter().all(|p| allowed.iter().any(|a| a == p))
    }

    fn except(&self, rule: &str) -> bool {
        let matched = self.policy.exceptions.iter().position(|e| {
            (e.package == self.name
                || (e.package == "*" && (e.rule.starts_with("RUSTSEC-") || e.rule.starts_with("CVE-"))))
                && e.rule == rule
                && e.version
                    .as_ref()
                    .is_none_or(|r| self.version.is_some_and(|v| r.matches(v)))
                && self.now < e.expires
                && (e.via.is_empty() || self.via(&e.via))
        });
        if let Some(index) = matched {
            self.used.exceptions.borrow_mut().insert(index);
        }
        matched.is_some()
    }

    fn record(&mut self, rule: &str, fix: String) {
        if !self.except(rule) {
            self.require(rule, fix);
        }
    }

    fn require(&mut self, rule: &str, fix: String) {
        self.findings
            .entry((
                self.name.to_owned(),
                self.version.map(ToString::to_string).unwrap_or_default(),
                rule.to_owned(),
                fix,
            ))
            .or_default()
            .contexts
            .insert((self.context)());
    }

    fn advisories(
        &mut self,
        advisories: &advisory::Snapshot,
        (os, arch): (Option<&str>, Option<&str>),
        source: &str,
        calls: Option<&BTreeMap<&str, bool>>,
        excluded: bool,
    ) {
        let (name, version, policy) = (self.name, self.version, self.policy);
        for (origin, advisory, paths) in advisories.matching(name).filter(|(_, a, _)| !a.toolchain) {
            if (policy.registry_advisories_only || advisory.registry.is_some())
                && !(self.registry && advisory.matches_registry(source))
            {
                continue;
            }
            let scope = match advisory.informational.as_deref() {
                Some("unmaintained") => policy.unmaintained.as_deref(),
                Some("unsound") => policy.unsound.as_deref(),
                _ => None,
            };
            let audit = policy
                .audit
                .as_deref()
                .filter(|_| self.registry && os.is_none() && arch.is_none());
            let native = audit.is_none_or(|a| !a.only && !excluded)
                && scope != Some("none")
                && (scope != Some("workspace") || self.direct)
                && (scope != Some("transitive") || self.transitive);
            let audited = audit.filter(|a| advisory.targets(&a.os, &a.arch));
            if !native && audited.is_none() {
                continue;
            }
            if version.is_none_or(|v| advisory.affects(v, os, arch)) {
                if self.except(&advisory.id) {
                    if self.registry
                        && !advisory.patched.is_empty()
                        && policy.check_patches()
                        && let Some(version) = version
                    {
                        self.used
                            .waived
                            .borrow_mut()
                            .entry((name.to_owned(), version.to_string(), source.to_owned()))
                            .or_default()
                            .insert(advisory.id.clone());
                    }
                    continue;
                }
                let direct = calls.zip(paths).zip(version).and_then(|((calls, paths), version)| {
                    paths
                        .iter()
                        .filter_map(|(path, ranges)| {
                            let direct = *calls.get(path.as_str())?;
                            ranges
                                .iter()
                                .any(|r| {
                                    crate::format::semver::VersionReq::parse(r)
                                        .is_ok_and(|range| range.contains_installed(version))
                                })
                                .then_some(direct)
                        })
                        .max()
                });
                affected(
                    self.findings,
                    advisory,
                    origin,
                    version.map(ToString::to_string).unwrap_or_default(),
                    (self.context)(),
                    direct,
                    native
                        || advisory
                            .informational
                            .as_deref()
                            .is_none_or(|kind| audited.is_some_and(|a| a.denies(kind))),
                );
            }
        }
    }

    fn license(&mut self, source: &str, manifest: &project::Package, review: &License) {
        let (name, policy) = (self.name, self.policy);
        let private = policy.private_licenses.as_ref().is_some_and(|registries| {
            ((self.registry || self.source_git)
                && policy.license_sources.iter().any(|url| {
                    let origin = source
                        .strip_prefix("git+")
                        .unwrap_or(source)
                        .split(['?', '#'])
                        .next()
                        .unwrap_or(source);
                    origin.strip_prefix("sparse+").unwrap_or(origin).trim_end_matches('/')
                        == url.strip_prefix("sparse+").unwrap_or(url).trim_end_matches('/')
                }))
                || manifest
                    .publish
                    .as_ref()
                    .is_some_and(|publish| publish.iter().all(|r| registries.contains(r)))
        });
        if private {
            return;
        }
        let license = review.as_ref().ok().and_then(Option::as_deref);
        if let Err(reason) = review {
            self.record("license-file", reason.clone());
        }
        if let Some(id) = license.and_then(project::supply::deprecated) {
            self.record(
                "license-parse",
                format!("replace the deprecated SPDX identifier `{id}` in the package manifest"),
            );
        }
        let declared = manifest.license.is_some()
            || (license.is_some() && policy.clarifications.iter().any(|c| c.applies(name, manifest)));
        if !declared {
            self.record("no-license-field", "declare the package license in its manifest".into());
        }
        if license.is_none() {
            self.record(
                "unlicensed",
                "supply a verified license expression or a recognizable license file".into(),
            );
        }
        self.expression(license, true);
    }

    fn expression(&mut self, license: Option<&str>, rust: bool) {
        let policy = self.policy;
        let allowed = |id: &str| {
            (rust && self.except(&format!("license:{id}")))
                || policy.licenses.as_ref().map_or_else(
                    || matches!(id, "MIT" | "Apache-2.0"),
                    |allowed| {
                        allowed.iter().position(|item| item == id).is_some_and(|i| {
                            self.used.licenses.borrow_mut().insert(i);
                            true
                        })
                    },
                )
        };
        if !license.is_some_and(|s| licensed(s, allowed)) && !(rust && self.except("license")) {
            self.require(
                "license",
                format!(
                    "review the license expression `{}` and allow an approved license",
                    license.unwrap_or("unknown")
                ),
            );
        }
    }

    fn script(&mut self, manifest: &project::Package) {
        let (policy, name) = (self.policy, self.name);
        if let Some(list) = &policy.build_scripts
            && manifest.crates.iter().any(|c| c.kind == project::CrateKind::Build)
        {
            if list.iter().any(|s| s == name) {
                self.used.scripts.borrow_mut().insert(name.to_owned());
            } else if !self.member || policy.build_scripts_workspace {
                self.record(
                    "build-script",
                    format!("review the build script for `{name}` before allowing it"),
                );
            }
        }
    }

    fn package(
        &mut self,
        advisories: &advisory::Snapshot,
        (os, arch): (Option<&str>, Option<&str>),
        source: &str,
        allowed_source: bool,
        manifest: &project::Package,
    ) {
        let (name, version, policy) = (self.name, self.version, self.policy);
        self.advisories(advisories, (os, arch), source, None, false);
        if policy.scan.is_none() {
            self.script(manifest);
        }
        if !allowed_source {
            let rule = if self.source_git && self.policy.unknown_git.is_some() {
                "unknown-git"
            } else if self.registry && self.policy.unknown_registries.is_some() {
                "unknown-registry"
            } else {
                "source"
            };
            self.record(rule, format!("verify the source `{source}` and allow its exact origin"));
        }
        if !policy.allow.is_empty()
            && !(self.member && policy.allow_workspace)
            && !policy.allow.iter().any(|(package, req)| {
                package == name && req.as_ref().is_none_or(|r| version.is_some_and(|v| r.matches(v)))
            })
        {
            self.record(
                "not-allowed",
                format!("review `{name}` and add its permitted versions to `allow`"),
            );
        }
        for ban in policy.denied.iter().filter(|r| {
            !r.duplicates
                && r.package == name
                && r.version
                    .as_ref()
                    .is_none_or(|req| version.is_none_or(|v| req.matches(v)))
        }) {
            if !self.via(&ban.via) {
                self.record("denied-package", format!("remove or replace `{name}`. {}", ban.reason));
            }
        }
    }
}

fn inspect(
    (plan, manifests, excluded): (&Planned, &Manifests, &BTreeSet<&str>),
    policy: &Supply,
    (advisories, reviewed): (&advisory::Snapshot, &BTreeMap<usize, License>),
    context: &str,
    now: i64,
    (packages, findings, used): Evidence<'_>,
) {
    let names = plan.names.read();
    let units = &plan.units.units;
    let skips: BTreeSet<_> = exempt(
        &policy.skip_duplicates,
        units.iter().enumerate().map(|(i, u)| {
            (
                names.text(u.package),
                plan.actions.abi[plan.actions.package[i] as usize].version.as_deref(),
            )
        }),
        |i| units[i].inputs.iter().map(|e| e.unit().index()),
    )
    .into_iter()
    .map(|i| plan.actions.package[i] as usize)
    .collect();
    let mut parents = vec![BTreeSet::new(); plan.actions.abi.len()];
    let mut dependent_minimum = vec![None; plan.actions.abi.len()];
    for (i, u) in units.iter().enumerate() {
        if excluded.contains(names.text(u.dir)) {
            continue;
        }
        for edge in &u.inputs {
            let target = plan.actions.package[edge.unit().index()] as usize;
            if target != plan.actions.package[i] as usize {
                parents[target].insert(names.text(u.package));
                let scope = if u.member() { "workspace" } else { "transitive" };
                let includes = |value: &str| value == "all" || value == scope;
                if includes(policy.std_scope.as_deref().unwrap_or("workspace")) {
                    let minimum = if policy.std_ignore_rust_version.as_deref().is_some_and(includes) {
                        u64::MAX
                    } else {
                        manifests[&(plan.actions.package[i] as usize)]
                            .rust_version
                            .as_deref()
                            .and_then(crate::resolve::release)
                            .map(|v| v.minor)
                            .or(policy.std_rust_minor)
                            .unwrap_or(u64::MAX)
                    };
                    dependent_minimum[target] = Some(dependent_minimum[target].unwrap_or(0u64).max(minimum));
                }
            }
        }
    }
    let members: BTreeSet<_> = units
        .iter()
        .filter(|u| u.member())
        .map(|u| names.text(u.package))
        .collect();
    let mut versions = Versions::new();
    for (i, u) in units.iter().enumerate() {
        // Another unit builds each crate that Clippy alone reads.
        if excluded.contains(names.text(u.dir)) || u.role == crate::plan::Role::Lint {
            continue;
        }
        let at = plan.actions.package[i] as usize;
        let abi = &plan.actions.abi[at];
        let name = names.text(u.package);
        let version = abi.version.as_deref();
        let release = version.map(ToString::to_string).unwrap_or_default();
        let source = match u.place {
            Place::Member | Place::Path => names.text(u.dir),
            Place::Store { identity, .. } => names.text(identity),
            Place::Git { cargo, .. } => names.text(cargo),
        };
        if !skips.contains(&at) && !policy.full_lock && counts_duplicate(policy, name, &parents[at]) {
            versions
                .entry(name)
                .or_default()
                .insert((release.clone(), source, names.text(u.dir)));
        }
        packages.insert((name.to_owned(), release, source.to_owned()));
        let mut check = Check {
            member: u.member(),
            registry: matches!(u.place, Place::Store { .. }),
            source_git: matches!(u.place, Place::Git { .. }),
            direct: parents[at].iter().any(|s| members.contains(s)),
            transitive: parents[at].iter().any(|s| !members.contains(s)),
            policy,
            name,
            version,
            parents: &parents[at],
            now,
            findings,
            used,
            context: &|| {
                format!(
                    "{context} ({} {}, {})",
                    u.role.as_str(),
                    names.text(u.triple),
                    plan.units.path(&names, i)
                )
            },
        };
        if matches!(u.place, Place::Store { .. })
            && source == crate::source::CRATES_IO
            && let Some(msrv) = dependent_minimum[at]
            && let Some((minor, api)) = project::supply::replacement(name)
            && minor <= msrv
            && policy.std_replacements.as_deref().is_some_and(|level| level != "allow")
        {
            check.record(
                "std-replacements",
                format!("consider `{api}` from Rust 1.{minor} for the API it replaces"),
            );
        }
        let facts = (plan.actions.compiler(u).facts.iter())
            .find(|(triple, _)| *triple == u.triple)
            .map(|(_, facts)| facts);
        let cfg = |key| {
            facts.and_then(|facts| {
                facts
                    .cfg
                    .iter()
                    .find(|(name, _)| name == key)
                    .and_then(|(_, v)| v.as_deref())
            })
        };
        if check.source_git {
            let kind = source
                .split_once('?')
                .and_then(|(_, q)| q.split_once('='))
                .map_or("any", |(k, _)| k);
            check.git_spec(kind);
        }
        let allowed_source = match u.place {
            Place::Member => true,
            Place::Path => allowed_path(policy, source),
            Place::Store { .. } => used.allowed(policy, source, false),
            Place::Git { .. } => source
                .strip_prefix("git+")
                .and_then(|s| s.split(['?', '#']).next())
                .is_some_and(|url| used.allowed(policy, url, true)),
        };
        if !policy.full_lock {
            check.license(source, &manifests[&at], &reviewed[&at]);
        }
        check.package(
            advisories,
            (cfg("target_os"), cfg("target_arch")),
            source,
            allowed_source,
            &manifests[&at],
        );
        let (rule_name, defaults) = if check.member {
            ("workspace-default-features", policy.workspace_defaults.as_deref())
        } else {
            ("external-default-features", policy.external_defaults.as_deref())
        };
        if let Some(scan) = &policy.scan
            && let Some(rule) = scan.bypass.iter().find(|r| {
                r.package == name
                    && r.version
                        .as_ref()
                        .is_none_or(|req| version.is_some_and(|v| req.matches(v)))
            })
            && !rule.features.is_empty()
        {
            let unknown = rule
                .features
                .iter()
                .any(|feature| !manifests[&at].features.iter().any(|f| names.text(f.name) == feature));
            if unknown {
                check.require("unknown-feature", "correct the feature name in the build bypass".into());
            }
            let disabled = !unknown
                && !u
                    .features
                    .iter()
                    .any(|(id, _)| rule.features.iter().any(|f| f == names.text(*id)));
            *used
                .disabled
                .borrow_mut()
                .entry(names.text(u.dir).to_owned())
                .or_insert(true) &= disabled;
        }
        let mut default_allowed = false;
        for rule in policy.features.iter().filter(|r| {
            r.package == name
                && r.version
                    .as_ref()
                    .is_none_or(|req| version.is_none_or(|v| req.matches(v)))
        }) {
            let enabled: BTreeSet<_> = u.features.iter().map(|(id, _)| names.text(*id)).collect();
            let allow: BTreeSet<_> = rule.allow.iter().map(String::as_str).collect();
            default_allowed |= allow.contains("default") || rule.deny.iter().any(|f| f == "default");
            if enabled.iter().any(|f| rule.excludes(f)) || (rule.exact && enabled != allow) {
                check.record(
                    "features",
                    format!(
                        "adjust the dependency features. Enabled features are {}",
                        enabled.into_iter().collect::<Vec<_>>().join(", ")
                    ),
                );
            }
        }
        if (defaults == Some("warn") || (defaults == Some("deny") && !default_allowed))
            && u.features.iter().any(|(id, _)| names.text(*id) == "default")
        {
            check.record(
                rule_name,
                "disable the default feature or allow it for this package".into(),
            );
        }
    }
    duplicates(versions, policy, context, findings);
}

fn allowed_path(policy: &Supply, source: &str) -> bool {
    policy.external_paths.iter().any(|p| p == source)
        || std::path::Path::new(source)
            .components()
            .all(|p| matches!(p, std::path::Component::Normal(_) | std::path::Component::CurDir))
}

// Resolve each declaration against the same locked identities as the other workspace rules.
fn workspace_dependencies(
    project: &project::Project,
    entries: &[lock::Entry],
    policy: &Supply,
    findings: &mut Findings,
) -> Result<(), Vec<Diagnostic>> {
    use project::{Source, Target};
    let mut versions: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for e in entries {
        versions.entry(&e.name).or_default().push((e, 0_usize, BTreeSet::new()));
    }
    for package in &project.packages {
        let member = package.decode()?;
        let names = project.names.read();
        let parent = names.text(member.name);
        if versions
            .get(parent)
            .is_none_or(|v| v.iter().all(|(e, _, _)| !e.member || e.excluded))
        {
            continue;
        }
        for dep in &member.deps {
            let (name, req) = match &dep.target {
                Target::Member(id) => (names.text(*id), None),
                Target::External(req) => (names.text(req.name), Some(req)),
                Target::Crate(_) => continue,
            };
            let Some(candidates) = versions.get_mut(name) else {
                continue;
            };
            for (entry, count, unshared) in candidates {
                if entry.excluded
                    || (policy.workspace_skip_paths && matches!(entry.source, Source::Path(_)))
                    || !entry.parents.iter().any(|p| p == parent)
                    || req.is_some_and(|r| {
                        r.source != entry.source || r.version.as_ref().is_some_and(|v| !v.matches(&entry.version))
                    })
                {
                    continue;
                }
                *count += 1;
                if names.text(dep.name) == name && !req.is_some_and(|r| r.shared) {
                    unshared.insert(parent.to_owned());
                }
            }
        }
    }
    let names = project.names.read();
    for req in project.domains.iter().flat_map(|domain| &domain.requirements) {
        let name = names.text(req.name);
        if !versions.get(name).is_some_and(|rows| {
            rows.iter()
                .any(|(e, _, _)| req.source == e.source && req.version.as_ref().is_none_or(|v| v.matches(&e.version)))
        }) {
            findings
                .entry((
                    name.to_owned(),
                    String::new(),
                    "workspace-unused".into(),
                    "remove the unused workspace dependency or use it in a member".into(),
                ))
                .or_default();
        }
    }
    for (entry, count, unshared) in versions.into_values().flatten() {
        if count > 1 && !unshared.is_empty() {
            findings
                .entry((
                    entry.name.clone(),
                    entry.version.to_string(),
                    "workspace-duplicates".into(),
                    "share the dependency in the workspace root".into(),
                ))
                .or_default()
                .contexts
                .extend(unshared);
        }
    }
    Ok(())
}

/// cargo-deny excludes a compatibility crate when every dependent has the same name.
fn counts_duplicate(policy: &Supply, name: &str, parents: &BTreeSet<&str>) -> bool {
    !policy.skip_forwarded_duplicates || parents.iter().any(|parent| *parent != name)
}

fn duplicates(versions: Versions<'_>, policy: &Supply, context: &str, findings: &mut Findings) {
    for (name, versions) in versions.into_iter().filter(|(_, versions)| versions.len() > 1) {
        let denied = policy.denied.iter().any(|ban| {
            ban.duplicates
                && ban.package == name
                && ban.version.as_ref().is_none_or(|req| {
                    versions
                        .iter()
                        .any(|(text, _, _)| crate::format::semver::Version::parse(text).is_ok_and(|v| req.matches(&v)))
                })
        });
        let releases: BTreeSet<_> = versions.iter().map(|(release, _, _)| release.as_str()).collect();
        let fix = if releases.len() == versions.len() {
            "update the requirements to select one version".to_owned()
        } else {
            let origins = versions
                .iter()
                .map(|(version, source, dir)| format!("{version} {source} ({dir})"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("select one source for each version. The lock contains {origins}")
        };
        findings
            .entry((
                name.to_owned(),
                releases.into_iter().collect::<Vec<_>>().join(", "),
                if denied { "denied-duplicates" } else { "duplicates" }.into(),
                fix,
            ))
            .or_default()
            .contexts
            .insert(context.to_owned());
    }
}

/// Reads a declared license file only for a package whose policy uses its contents.
async fn license_files(
    runtime: &rt::Context,
    (plan, manifests): (&Planned, &Manifests),
    policy: &Supply,
    root: &std::path::Path,
    store: &Store,
    cache: &mut BTreeMap<std::path::PathBuf, License>,
) -> BTreeMap<usize, License> {
    let mut reviewed = BTreeMap::new();
    for (index, unit) in plan.units.units.iter().enumerate() {
        let at = plan.actions.package[index] as usize;
        if reviewed.contains_key(&at) {
            continue;
        }
        let (name, base) = {
            let names = plan.names.read();
            let dir = names.text(unit.dir);
            (
                names.text(unit.package).to_owned(),
                match unit.place {
                    Place::Store { .. } | Place::Git { .. } => store.path(dir),
                    _ => root.join(dir),
                },
            )
        };
        let license = reviewed_license(runtime, &name, &manifests[&at], (&base, root), policy, cache).await;
        reviewed.insert(at, license);
    }
    reviewed
}

async fn reviewed_license(
    runtime: &rt::Context,
    name: &str,
    package: &project::Package,
    (dir, workspace): (&std::path::Path, &std::path::Path),
    policy: &Supply,
    cache: &mut BTreeMap<std::path::PathBuf, License>,
) -> License {
    use std::{io::Read as _, path::PathBuf};
    const LIMIT: u64 = 256 << 10;
    let rules: Vec<_> = policy
        .clarifications
        .iter()
        .filter(|r| r.applies(name, package))
        .cloned()
        .collect();
    if rules.is_empty() && (package.license.is_some() || policy.license_confidence.is_none()) {
        return Ok(package.license.clone());
    }
    if let Some(license) = cache.get(dir) {
        return license.clone();
    }
    let file = package.license_file.as_deref().map(PathBuf::from);
    let threshold = policy.license_confidence.map_or(0.8, f64::from_bits);
    let base = dir.to_owned();
    let boundary = if dir.starts_with(workspace) { workspace } else { dir }.to_owned();
    let declared = package.license.clone();
    let result = runtime
        .blocking(0, move || {
            let io = |e: std::io::Error| format!("cannot read license files in `{}`: {e}", base.display());
            let read = |relative: &std::path::Path| -> Result<_, String> {
                let path = base.join(relative);
                let path = crate::sys::fs::real(&path).map_err(io)?;
                if !path.starts_with(crate::sys::fs::real(&boundary).map_err(io)?) {
                    return Err(format!("license file `{}` leaves its source tree", relative.display()));
                }
                let (file, meta) = crate::sys::fs::open_regular(&path)
                    .map_err(io)?
                    .ok_or_else(|| format!("expected a regular license file at `{}`", relative.display()))?;
                if meta.len() > LIMIT {
                    return Err("the license file exceeds 256 KiB".into());
                }
                let mut bytes = Vec::new();
                file.take(LIMIT + 1).read_to_end(&mut bytes).map_err(io)?;
                if bytes.len() as u64 > LIMIT {
                    return Err("the license file exceeds 256 KiB".into());
                }
                Ok(bytes)
            };
            let mut reviewed = None;
            let mut changed = false;
            for rule in &rules {
                if reviewed
                    .replace(&rule.expression)
                    .is_some_and(|prior| prior != &rule.expression)
                {
                    return Err(format!("conflicting license expressions for `{}`", rule.package));
                }
                let bytes = read(std::path::Path::new(&rule.file))?;
                let matched = if let Some(hash) = rule.xxh32 {
                    use rscrypto::FastHash as _;
                    let text = std::str::from_utf8(&bytes).map_err(|_| "expected UTF-8 license text")?;
                    let mut normalized = String::with_capacity(bytes.len());
                    for line in text.lines() {
                        normalized.push_str(line.trim_end_matches('\r'));
                        normalized.push('\n');
                    }
                    rscrypto::Xxh32::hash_with_seed(0, normalized.as_bytes()) == hash
                } else {
                    rule.digest == Some(crate::digest::B3::of(&bytes))
                };
                if !matched {
                    if rule.xxh32.is_none() {
                        return Err(format!("the reviewed checksum differs for `{}`", rule.file));
                    }
                    changed = true;
                }
            }
            if let Some(expression) = reviewed {
                if !changed {
                    return Ok(Some(expression.clone()));
                }
                if declared.is_some() {
                    return Ok(declared);
                }
            }
            let mut paths = BTreeSet::new();
            for (i, entry) in std::fs::read_dir(&base).map_err(io)?.enumerate() {
                if i == 65_536 {
                    return Err("the package has more than 65536 directory entries".into());
                }
                let entry = entry.map_err(io)?;
                let name = entry.file_name();
                if name
                    .to_str()
                    .is_some_and(|s| s.starts_with("LICENSE") || s.starts_with("COPYING"))
                    && !entry.file_type().map_err(io)?.is_dir()
                {
                    paths.insert(PathBuf::from(name));
                    if paths.len() > 64 {
                        return Err("the package has more than 64 license files".into());
                    }
                }
            }
            paths.extend(file);
            let mut expressions = BTreeSet::new();
            for relative in paths {
                let bad = |why: &str| format!("cannot identify the license in `{}`: {why}", relative.display());
                let bytes = read(&relative)?;
                let text = std::str::from_utf8(&bytes).map_err(|_| bad("expected UTF-8"))?;
                expressions.insert(
                    project::supply::identify(text, threshold)
                        .ok_or_else(|| bad("the license text did not meet the confidence threshold"))?,
                );
            }
            Ok((!expressions.is_empty()).then(|| expressions.into_iter().collect::<Vec<_>>().join(" AND ")))
        })
        .await;
    cache.insert(dir.to_owned(), result.clone());
    result
}

/// Reuses the manifest queries that supplied the linked units. Each package is read once per plan.
async fn manifests(
    session: &mut Session,
    runtime: &rt::Context,
    root: &project::Root,
    plan: &Planned,
) -> Result<Manifests, Vec<Diagnostic>> {
    use std::path::PathBuf;
    let mut manifests = Manifests::new();
    for (i, unit) in plan.units.units.iter().enumerate() {
        let index = plan.actions.package[i] as usize;
        if manifests.contains_key(&index) {
            continue;
        }
        let dir = plan.names.read().text(unit.dir).to_owned();
        let package = match unit.place {
            Place::Member => {
                session
                    .engine
                    .get::<project::Resolve>(runtime, &(root.clone(), PathBuf::from(&dir)))
                    .await?
            }
            Place::Path => {
                session
                    .engine
                    .get::<project::Dependency>(runtime, &(root.dir.clone(), PathBuf::from(&dir)))
                    .await?
            }
            _ => session.engine.get::<crate::source::Acquired>(runtime, &dir).await?,
        };
        manifests.insert(index, package);
    }
    Ok(manifests)
}

/// Checks the declared range of each linked edge.
fn wildcard(plan: &Planned, manifests: &Manifests, policy: &Supply, context: &str, findings: &mut Findings) {
    let mut edges = vec![BTreeSet::new(); plan.actions.abi.len()];
    for (index, unit) in plan.units.units.iter().enumerate() {
        edges[plan.actions.package[index] as usize].extend(
            unit.inputs
                .iter()
                .map(|edge| plan.units.units[edge.unit().index()].package),
        );
    }
    let mut seen = BTreeSet::new();
    for (index, unit) in plan.units.units.iter().enumerate() {
        if matches!(unit.place, Place::Git { .. }) || !seen.insert(plan.actions.package[index]) {
            continue;
        }
        let package = &manifests[&(plan.actions.package[index] as usize)];
        let names = plan.names.read();
        for dep in &package.deps {
            let Some(target) = wildcard_target(dep, package, policy) else {
                continue;
            };
            if edges[plan.actions.package[index] as usize].contains(&target) {
                findings
                    .entry((
                        names.text(unit.package).into(),
                        package.version.as_ref().map(ToString::to_string).unwrap_or_default(),
                        "wildcards".into(),
                        format!(
                            "give dependency `{}` a bounded version requirement",
                            names.text(dep.name)
                        ),
                    ))
                    .or_default()
                    .contexts
                    .insert(context.to_owned());
            }
        }
    }
}

fn wildcard_target(dep: &project::Dep, package: &project::Package, policy: &Supply) -> Option<crate::model::Sym> {
    let (target, registry) = match &dep.target {
        project::Target::External(req)
            if req
                .version
                .as_ref()
                .is_none_or(|v| v == &crate::format::semver::VersionReq::STAR) =>
        {
            (req.name, matches!(req.source, project::Source::Registry(_)))
        }
        project::Target::Member(member)
            if dep
                .spec()
                .member_version
                .as_deref()
                .map_or(dep.class == project::DepClass::Test, |req| {
                    crate::format::semver::VersionReq::parse(req)
                        .is_ok_and(|r| r == crate::format::semver::VersionReq::STAR)
                }) =>
        {
            (*member, false)
        }
        _ => return None,
    };
    let private_path =
        !registry && (package.publish.as_ref().is_some_and(Vec::is_empty) || dep.class == project::DepClass::Test);
    (target != package.name && !(policy.wildcard_paths && private_path)).then_some(target)
}
