//! Supply-chain evidence for the packages that the required contexts build.

mod lock;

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

pub(crate) struct Report {
    pub(crate) snapshot: Sha256,
    pub(crate) waited: Duration,
    pub(crate) parsed: Duration,
    pub(crate) checked: Duration,
    pub(crate) bytes: usize,
    pub(crate) packages: usize,
    pub(crate) findings: Vec<Diagnostic>,
    pub(crate) warnings: Vec<Diagnostic>,
}

type Package = (String, String, String);
type Evidence<'a> = (&'a mut BTreeSet<Package>, &'a mut Findings, &'a Usage);
type Versions<'a> = BTreeMap<&'a str, BTreeSet<(String, &'a str, &'a str)>>;
type License = Result<Option<String>, String>;
type Manifests = BTreeMap<usize, crate::engine::Value<project::Package>>;
type Findings = BTreeMap<(String, String, String, String), BTreeSet<String>>;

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
        let (project, _) = project::load_in(runtime, &mut session.engine, root).await?;
        let default = Supply::default();
        let policy = project.settings.supply.as_deref().unwrap_or(&default);
        let store = Store::new(session.store("supply-chain")?);
        let acquired = Instant::now();
        let snapshot =
            match advisory::snapshot(runtime, &session.client, &store, policy.snapshot.as_ref(), &root.dir).await {
                Ok(snapshot) => snapshot,
                Err(error) => return Ok(Err(error)),
            };
        let hash = snapshot.hash;
        let restored = if snapshot.parsed.is_zero() {
            acquired.elapsed()
        } else {
            Duration::ZERO
        };
        let toolchain_issues: Vec<_> = snapshot.records.iter().filter(|a| a.toolchain).collect();
        session.lend_resolves(request.locked);
        let started = Instant::now();
        let now = crate::resolve::instant();
        let mut findings = Findings::new();
        for exception in policy.exceptions.iter().filter(|e| now >= e.expires) {
            findings
                .entry((
                    exception.package.clone(),
                    String::new(),
                    "expired-exception".into(),
                    format!(
                        "the exception for `{}` expired. Review its expiry and reason ({})",
                        exception.rule, exception.reason
                    ),
                ))
                .or_default();
        }
        let compiler = if toolchain_issues.is_empty() {
            None
        } else {
            let selection = session.engine.get::<project::Selected>(runtime, root).await?;
            Some(
                session
                    .engine
                    .get::<crate::toolchain::Find>(runtime, &compiler(&selection))
                    .await?,
            )
        };
        let mut packages = BTreeSet::new();
        let mut selected = BTreeSet::new();
        let mut licenses = BTreeMap::new();
        let used = Usage::default();
        let check_toolchain = |os: Option<&str>, arch: Option<&str>, label: &str, findings: &mut Findings| {
            let Some(compiler) = &compiler else { return };
            for issue in toolchain_issues
                .iter()
                .filter(|a| a.affects(&compiler.release, os, arch))
            {
                if let Some(i) = policy.exceptions.iter().position(|e| {
                    (e.package.as_str(), e.rule.as_str()) == (issue.package.as_str(), issue.id.as_str())
                        && now < e.expires
                        && e.via.is_empty()
                }) {
                    used.exceptions.borrow_mut().insert(i);
                    continue;
                }
                findings
                    .entry((
                        issue.package.clone(),
                        compiler.release.to_string(),
                        issue.id.clone(),
                        issue.fix(),
                    ))
                    .or_default()
                    .insert(label.to_owned());
            }
        };
        let coverage = if policy.full_lock {
            Some(session.engine.get::<lock::Coverage>(runtime, root).await?)
        } else {
            None
        };
        let needs_plan = !policy.full_lock
            || !policy.features.is_empty()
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
        if !needs_plan {
            check_toolchain(None, None, "full lock", &mut findings);
        }
        for target in targets.into_iter().filter(|_| needs_plan) {
            for mut context in crate::plan::contexts(&project, target)? {
                if !wanted.packages.is_empty() && !context.request.packages.iter().any(|p| wanted.packages.contains(p))
                {
                    continue;
                }
                context.request.profile.clone_from(&wanted.profile);
                context.request.all_features |= policy.all_features;
                context.request.default_features &= !policy.no_default_features;
                let planned = session
                    .planned(runtime, request, root, (&context.request, Mode::Check), None)
                    .await?;
                let label = context.label();
                for (_, facts) in &planned.actions.facts {
                    let cfg = |key: &str| {
                        facts
                            .cfg
                            .iter()
                            .find(|(name, _)| name == key)
                            .and_then(|(_, value)| value.as_deref())
                    };
                    check_toolchain(
                        cfg("target_os"),
                        cfg("target_arch"),
                        &format!("{label} ({})", facts.target),
                        &mut findings,
                    );
                }
                let manifests = manifests(session, runtime, root, &planned).await?;
                let reviewed = license_files(
                    runtime,
                    (&planned, &manifests),
                    policy,
                    &root.dir,
                    &store,
                    &mut licenses,
                )
                .await;
                inspect(
                    (&planned, &manifests),
                    policy,
                    (&snapshot.records, &reviewed),
                    &label,
                    now,
                    (&mut packages, &mut findings, &used),
                );
                for (i, unit) in planned.units.units.iter().enumerate() {
                    if let Place::Store { registry, .. } = unit.place
                        && let Some(version) = &planned.actions.abi[planned.actions.package[i] as usize].version
                    {
                        selected.insert((
                            planned.names.read().text(registry).to_owned(),
                            planned.names.read().text(unit.package).to_owned(),
                            version.as_ref().clone(),
                        ));
                    }
                }
                if !policy.full_lock && policy.wildcards.as_deref().is_some_and(|level| level != "allow") {
                    wildcard(&planned, &manifests, policy, &label, &mut findings);
                }
            }
        }
        if let Some(closure) = coverage {
            let mut versions = Versions::new();
            let members: BTreeSet<_> = closure.iter().filter(|e| e.member).map(|e| e.name.as_str()).collect();
            for entry in closure.iter() {
                let manifest = match &entry.source {
                    project::Source::Path(_) if entry.member => {
                        session
                            .engine
                            .get::<project::Resolve>(runtime, &(root.as_ref().clone(), entry.dir.clone().into()))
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
                        selected.insert((registry.to_string(), entry.name.clone(), entry.version.clone()));
                        (origin, policy.registry(origin))
                    }
                    project::Source::Git { url, .. } => (url.as_str(), policy.git_source(url)),
                    project::Source::Path(dir) => (dir.as_str(), entry.member || allowed_path(dir)),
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
                    context: "full lock".into(),
                    findings: &mut findings,
                    used: &used,
                };
                let dir = match entry.source {
                    project::Source::Path(_) => root.dir.join(&entry.dir),
                    _ => store.path(&entry.dir),
                };
                let license =
                    reviewed_license(runtime, name, &manifest, (&dir, &root.dir), policy, &mut licenses).await;
                check.package(
                    &snapshot.records,
                    (None, None),
                    &license,
                    source,
                    allowed_source,
                    &manifest,
                );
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
            duplicates(versions, policy, "full lock", &mut findings);
        }
        if !selected.is_empty() && policy.yanked.as_deref() != Some("allow") {
            let selected: Vec<_> = selected.into_iter().collect();
            for batch in selected.chunks(crate::resolve::YankStatus::BATCH) {
                let key = (root.as_ref().clone(), batch.to_vec());
                let statuses = session.engine.get::<crate::resolve::YankStatus>(runtime, &key).await?;
                for ((registry, name, version), status) in key.1.iter().zip(statuses.iter()) {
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
            .map(|e| (&e.package, &e.via, e.expires))
            .collect();
        for (_, exception) in policy
            .exceptions
            .iter()
            .enumerate()
            .filter(|(i, e)| now < e.expires && !used.exceptions.borrow().contains(i))
        {
            let rule = if exception.rule.starts_with("RUSTSEC-") || exception.rule.starts_with("CVE-") {
                "unused-advisories"
            } else if exception.rule.starts_with("license:") {
                if license_hits.contains(&(&exception.package, &exception.via, exception.expires)) {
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
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        for ((name, version, rule, fix), contexts) in findings {
            let level = match rule.as_str() {
                "unused-allowed-licenses" => policy.unused_allowed_licenses.as_deref().unwrap_or("allow"),
                "no-license-field"
                | "unlicensed"
                | "license-parse"
                | "license-file"
                | "unmatched-allow-build-script"
                | "allowed-script-without-script"
                | "unnecessary-skip"
                | "unmatched-skip"
                | "unmatched-skip-root" => "warn",
                "unknown-registry" => policy.unknown_registries.as_deref().unwrap_or("deny"),
                "unknown-git" => policy.unknown_git.as_deref().unwrap_or("deny"),
                "yanked" => policy.yanked.as_deref().unwrap_or("deny"),
                "duplicates" => policy.duplicates.as_deref().unwrap_or("allow"),
                "wildcards" => policy.wildcards.as_deref().unwrap_or("allow"),
                "std-replacements" => policy.std_replacements.as_deref().unwrap_or("allow"),
                "unused-advisories" => policy.unused_advisories.as_deref().unwrap_or("allow"),
                "unused-licenses" => policy.unused_licenses.as_deref().unwrap_or("allow"),
                _ => "deny",
            };
            let subject = if version.is_empty() {
                name
            } else {
                format!("{name} {version}")
            };
            let message = format!("package `{subject}` violates `{rule}`");
            let (mut error, out) = match level {
                "allow" => continue,
                "warn" => (Diagnostic::warning("SR6020", message), &mut warnings),
                _ => (Diagnostic::error("SR6020", message), &mut errors),
            };
            error = error.help(fix).note(format!("RustSec snapshot {hash}"));
            if !contexts.is_empty() {
                error = error.note(format!(
                    "required by {}",
                    contexts.into_iter().collect::<Vec<_>>().join(", ")
                ))
            }
            out.push(error);
        }
        Ok(Ok(Report {
            snapshot: hash,
            waited: snapshot.waited,
            parsed: snapshot.parsed,
            checked: started.elapsed() + restored,
            bytes: snapshot.stored,
            packages: packages.len(),
            findings: errors,
            warnings,
        }))
    })
    .await
}

#[derive(Default)]
struct Usage {
    exceptions: std::cell::RefCell<BTreeSet<usize>>,
    licenses: std::cell::RefCell<BTreeSet<usize>>,
    scripts: std::cell::RefCell<BTreeSet<String>>,
}

impl Usage {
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
    context: String,
    findings: &'a mut Findings,
    used: &'a Usage,
}

impl Check<'_> {
    fn via(&self, allowed: &[String]) -> bool {
        !self.parents.is_empty() && self.parents.iter().all(|p| allowed.iter().any(|a| a == p))
    }

    fn except(&self, rule: &str) -> bool {
        let matched = self.policy.exceptions.iter().position(|e| {
            (e.package == self.name
                || (e.package == "*" && (e.rule.starts_with("RUSTSEC-") || e.rule.starts_with("CVE-"))))
                && e.rule == rule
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
            self.findings
                .entry((
                    self.name.to_owned(),
                    self.version.map(ToString::to_string).unwrap_or_default(),
                    rule.to_owned(),
                    fix,
                ))
                .or_default()
                .insert(self.context.clone());
        }
    }

    fn package(
        &mut self,
        advisories: &[advisory::Advisory],
        (os, arch): (Option<&str>, Option<&str>),
        review: &License,
        source: &str,
        allowed_source: bool,
        manifest: &project::Package,
    ) {
        let (name, version, policy) = (self.name, self.version, self.policy);
        let start = advisories.partition_point(|a| a.package.as_str() < name);
        for advisory in advisories[start..]
            .iter()
            .take_while(|a| a.package == name)
            .filter(|a| !a.toolchain)
        {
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
            if matches!(scope, Some("none"))
                || (scope == Some("workspace") && !self.direct)
                || (scope == Some("transitive") && !self.transitive)
            {
                continue;
            }
            if version.is_none_or(|v| advisory.affects(v, os, arch)) {
                self.record(&advisory.id, advisory.fix());
            }
        }
        let private = policy.private_licenses.as_ref().is_some_and(|registries| {
            manifest
                .publish
                .as_ref()
                .is_some_and(|publish| publish.iter().all(|r| registries.contains(r)))
        });
        let license = review.as_ref().ok().and_then(Option::as_deref);
        if !private {
            if let Err(reason) = review {
                self.record("license-file", reason.clone());
            }
            if let Some(id) = license.and_then(project::supply::deprecated) {
                self.record(
                    "license-parse",
                    format!("replace the deprecated SPDX identifier `{id}` in the package manifest"),
                );
            }
        }
        let declared = manifest.license.is_some()
            || (license.is_some() && policy.clarifications.iter().any(|c| c.package == name));
        if !private && !declared {
            self.record("no-license-field", "declare the package license in its manifest".into());
        }
        if !private && license.is_none() {
            self.record(
                "unlicensed",
                "supply a verified license expression or a recognizable license file".into(),
            );
        }
        let allowed = |id: &str| {
            self.except(&format!("license:{id}"))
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
        if !private && !license.is_some_and(|s| licensed(s, allowed)) {
            self.record(
                "license",
                format!(
                    "review the license expression `{}` and allow an approved license",
                    license.unwrap_or("unknown")
                ),
            );
        }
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
        if !allowed_source {
            let rule = if self.source_git && self.policy.unknown_git.is_some() {
                "unknown-git"
            } else if self.policy.unknown_registries.is_some() && !self.source_git {
                "unknown-registry"
            } else {
                "source"
            };
            self.record(rule, format!("verify the source `{source}` and allow its exact origin"));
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
    (plan, manifests): (&Planned, &Manifests),
    policy: &Supply,
    (advisories, reviewed): (&[advisory::Advisory], &BTreeMap<usize, License>),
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
    let mut member_minimum = vec![None; plan.actions.abi.len()];
    for (i, u) in units.iter().enumerate() {
        for edge in &u.inputs {
            let target = plan.actions.package[edge.unit().index()] as usize;
            if target != plan.actions.package[i] as usize {
                parents[target].insert(names.text(u.package));
                if u.member() {
                    let minimum = manifests[&(plan.actions.package[i] as usize)]
                        .rust_version
                        .as_deref()
                        .and_then(crate::resolve::release)
                        .map_or(u64::MAX, |v| v.minor);
                    member_minimum[target] = Some(member_minimum[target].unwrap_or(0u64).max(minimum));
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
            context: format!(
                "{context} ({} {})",
                if u.role == crate::plan::Role::Host {
                    "host"
                } else {
                    "target"
                },
                names.text(u.triple)
            ),
        };
        if matches!(u.place, Place::Store { .. })
            && source == crate::source::CRATES_IO
            && let Some(msrv) = member_minimum[at]
            && let Some((minor, api)) = project::supply::replacement(name)
            && minor <= msrv
            && policy.std_replacements.as_deref().is_some_and(|level| level != "allow")
        {
            check.record(
                "std-replacements",
                format!("consider `{api}` from Rust 1.{minor} for the API it replaces"),
            );
        }
        let facts = plan
            .actions
            .facts
            .iter()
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
        let allowed_source = match u.place {
            Place::Member => true,
            Place::Path => allowed_path(source),
            Place::Store { .. } => policy.registry(source),
            Place::Git { .. } => source
                .strip_prefix("git+")
                .and_then(|s| s.split(['?', '#']).next())
                .is_some_and(|url| policy.git_source(url)),
        };
        check.package(
            advisories,
            (cfg("target_os"), cfg("target_arch")),
            &reviewed[&at],
            source,
            allowed_source,
            &manifests[&at],
        );
        for rule in policy.features.iter().filter(|r| r.package == name) {
            let enabled: BTreeSet<_> = u.features.iter().map(|(id, _)| names.text(*id)).collect();
            let allow: BTreeSet<_> = rule.allow.iter().map(String::as_str).collect();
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
    }
    duplicates(versions, policy, context, findings);
}

fn allowed_path(source: &str) -> bool {
    std::path::Path::new(source)
        .components()
        .all(|p| matches!(p, std::path::Component::Normal(_) | std::path::Component::CurDir))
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
    let rule = policy.clarifications.iter().find(|r| r.package == name);
    if rule.is_none() && (package.license.is_some() || policy.license_confidence.is_none()) {
        return Ok(package.license.clone());
    }
    if let Some(license) = cache.get(dir) {
        return license.clone();
    }
    let file = package.license_file.as_deref().map(PathBuf::from);
    let rule = rule.cloned();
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
            if let Some(rule) = &rule {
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
                if matched {
                    return Ok(Some(rule.expression.clone()));
                }
                if rule.xxh32.is_none() {
                    return Err(format!("the reviewed checksum differs for `{}`", rule.file));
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
