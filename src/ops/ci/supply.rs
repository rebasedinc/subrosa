//! Supply-chain evidence for the packages that the required contexts build.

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
type Evidence<'a> = (
    &'a mut BTreeSet<Package>,
    &'a mut Findings,
    &'a std::cell::RefCell<BTreeSet<usize>>,
);
type Manifests = BTreeMap<usize, crate::engine::Value<project::Package>>;
type Findings = BTreeMap<(String, String, String, String), BTreeSet<String>>;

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
        let selection = session.engine.get::<project::Selected>(runtime, root).await?;
        let compiler = session
            .engine
            .get::<crate::toolchain::Find>(runtime, &selection)
            .await?;
        let mut packages = BTreeSet::new();
        let mut selected = BTreeSet::new();
        let mut licenses = BTreeMap::new();
        let used = std::cell::RefCell::new(BTreeSet::new());
        let mut targets: Vec<_> = policy.targets.iter().map(|t| Some(t.as_str())).collect();
        if let Some(target) = wanted.target.as_deref()
            && !targets.contains(&Some(target))
        {
            targets.push(Some(target));
        }
        if targets.is_empty() {
            targets.push(None)
        }
        for target in targets {
            for mut context in crate::plan::contexts(&project, target)? {
                if !wanted.packages.is_empty() && !context.request.packages.iter().any(|p| wanted.packages.contains(p))
                {
                    continue;
                }
                context.request.profile.clone_from(&wanted.profile);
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
                    for issue in toolchain_issues
                        .iter()
                        .filter(|a| a.affects(&compiler.release, cfg("target_os"), cfg("target_arch")))
                    {
                        if let Some(i) = policy.exceptions.iter().position(|e| {
                            (e.package.as_str(), e.rule.as_str()) == (issue.package.as_str(), issue.id.as_str())
                                && now < e.expires
                                && e.via.is_empty()
                        }) {
                            used.borrow_mut().insert(i);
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
                            .insert(format!("{label} ({})", facts.target));
                    }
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
                            unit.package,
                            version.as_ref().clone(),
                        ));
                    }
                }
                if policy.wildcards.as_deref().is_some_and(|level| level != "allow") {
                    wildcard(&planned, &manifests, policy, &label, &mut findings);
                }
            }
        }
        if !selected.is_empty() && policy.yanked.as_deref() != Some("allow") {
            let selected: Vec<_> = selected.into_iter().collect();
            let key = (root.as_ref().clone(), selected);
            let statuses = session.engine.get::<crate::resolve::YankStatus>(runtime, &key).await?;
            let names = project.names.read();
            for ((registry, name, version), status) in key.1.iter().zip(statuses.iter()) {
                let name = names.text(*name);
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
        for (_, exception) in policy
            .exceptions
            .iter()
            .enumerate()
            .filter(|(i, e)| now < e.expires && !used.borrow().contains(i))
        {
            let rule = if exception.rule.starts_with("RUSTSEC-") || exception.rule.starts_with("CVE-") {
                "unused-advisories"
            } else if exception.rule.starts_with("license:") {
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
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        for ((name, version, rule, fix), contexts) in findings {
            let level = match rule.as_str() {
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

/// Applies the policy to a package at its source, version, and place in the dependency graph.
struct Check<'a> {
    policy: &'a Supply,
    name: &'a str,
    version: Option<&'a crate::format::semver::Version>,
    parents: &'a BTreeSet<&'a str>,
    now: i64,
    context: String,
    findings: &'a mut Findings,
    used: &'a std::cell::RefCell<BTreeSet<usize>>,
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
            self.used.borrow_mut().insert(index);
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
        license: Option<&str>,
        source: &str,
        allowed_source: bool,
    ) {
        let (name, version, policy) = (self.name, self.version, self.policy);
        let start = advisories.partition_point(|a| a.package.as_str() < name);
        for advisory in advisories[start..]
            .iter()
            .take_while(|a| a.package == name)
            .filter(|a| !a.toolchain)
        {
            if version.is_none_or(|v| advisory.affects(v, os, arch)) {
                self.record(&advisory.id, advisory.fix());
            }
        }
        let allowed = |id: &str| {
            policy.licenses.as_ref().map_or_else(
                || matches!(id, "MIT" | "Apache-2.0"),
                |allowed| allowed.iter().any(|item| item == id),
            ) || self.except(&format!("license:{id}"))
        };
        if !license.is_some_and(|s| licensed(s, allowed)) {
            self.record(
                "license",
                format!(
                    "review the license expression `{}` and allow an approved license",
                    license.unwrap_or("unknown")
                ),
            );
        }
        if !allowed_source {
            self.record(
                "source",
                format!("verify the source `{source}` and allow its exact origin"),
            );
        }
        for ban in policy.denied.iter().filter(|r| {
            r.package == name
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
    (advisories, reviewed): (&[advisory::Advisory], &BTreeMap<usize, Option<String>>),
    context: &str,
    now: i64,
    (packages, findings, used): Evidence<'_>,
) {
    let names = plan.names.read();
    let units = &plan.units.units;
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
    let mut versions: BTreeMap<&str, BTreeSet<_>> = BTreeMap::new();
    for (i, u) in units.iter().enumerate() {
        let at = plan.actions.package[i] as usize;
        let abi = &plan.actions.abi[at];
        let name = names.text(u.package);
        let version = abi.version.as_deref();
        let release = version.map(ToString::to_string).unwrap_or_default();
        versions.entry(name).or_default().insert(release.clone());
        let source = match u.place {
            Place::Member | Place::Path => names.text(u.dir),
            Place::Store { identity, .. } => names.text(identity),
            Place::Git { cargo, .. } => names.text(cargo),
        };
        packages.insert((name.to_owned(), release.clone(), source.to_owned()));
        let mut check = Check {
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
            Place::Path => std::path::Path::new(source)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_) | std::path::Component::CurDir)),
            Place::Store { .. } => policy
                .registries
                .as_ref()
                .map_or(source == crate::source::CRATES_IO, |allowed| {
                    allowed.iter().any(|id| id == source)
                }),
            Place::Git { .. } => source
                .strip_prefix("git+")
                .and_then(|s| s.split(['?', '#']).next())
                .is_some_and(|url| policy.git.iter().any(|allowed| allowed == url)),
        };
        let license = reviewed
            .get(&at)
            .map_or_else(|| manifests[&at].license.as_deref(), Option::as_deref);
        check.package(
            advisories,
            (cfg("target_os"), cfg("target_arch")),
            license,
            source,
            allowed_source,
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
    for (name, versions) in versions.into_iter().filter(|(_, versions)| versions.len() > 1) {
        findings
            .entry((
                name.to_owned(),
                versions.into_iter().collect::<Vec<_>>().join(", "),
                "duplicates".into(),
                "update the requirements to select one version".into(),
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
    cache: &mut BTreeMap<std::path::PathBuf, Option<String>>,
) -> BTreeMap<usize, Option<String>> {
    use std::{io::Read as _, path::PathBuf};
    const LIMIT: u64 = 256 << 10;
    let mut reviewed = BTreeMap::new();
    for (index, unit) in plan.units.units.iter().enumerate() {
        let at = plan.actions.package[index] as usize;
        if reviewed.contains_key(&at) {
            continue;
        }
        let package = &manifests[&at];
        let (rule, dir, file) = {
            let names = plan.names.read();
            let rule = policy
                .clarifications
                .iter()
                .find(|r| r.package == names.text(unit.package));
            if rule.is_none() && (package.license.is_some() || policy.license_confidence.is_none()) {
                continue;
            }
            let dir = names.text(unit.dir);
            let base = match unit.place {
                Place::Store { .. } | Place::Git { .. } => store.path(dir),
                _ => root.join(dir),
            };
            let file = rule
                .map(|r| r.file.as_str())
                .or_else(|| package.license_file.as_deref())
                .map(PathBuf::from);
            (rule.cloned(), base, file)
        };
        if let Some(cached) = cache.get(&dir) {
            reviewed.insert(at, cached.clone());
            continue;
        }
        let threshold = policy.license_confidence.map(f64::from_bits);
        let base = dir.clone();
        let result = runtime
            .blocking(0, move || {
                let mut expressions = Vec::new();
                let choices = file.map_or_else(
                    || {
                        vec![
                            PathBuf::from("LICENSE"),
                            PathBuf::from("LICENSE.txt"),
                            PathBuf::from("COPYING"),
                        ]
                    },
                    |p| vec![p],
                );
                for relative in choices {
                    let path = base.join(relative);
                    let file = match crate::sys::fs::open_regular(&path) {
                        Ok(Some((file, metadata))) if metadata.len() <= LIMIT => file,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                        _ => return None,
                    };
                    let mut bytes = Vec::new();
                    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
                    if bytes.len() as u64 > LIMIT {
                        return None;
                    }
                    if let Some(rule) = &rule {
                        return (crate::digest::B3::of(&bytes) == rule.digest).then(|| rule.expression.clone());
                    }
                    expressions.push(project::supply::identify(
                        std::str::from_utf8(&bytes).ok()?,
                        threshold?,
                    )?);
                }
                (!expressions.is_empty()).then(|| expressions.join(" AND "))
            })
            .await;
        cache.insert(dir, result.clone());
        reviewed.insert(at, result);
    }
    reviewed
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
        if !seen.insert(plan.actions.package[index]) {
            continue;
        }
        let package = &manifests[&(plan.actions.package[index] as usize)];
        let names = plan.names.read();
        for dep in &package.deps {
            let (target, registry, star) = match &dep.target {
                project::Target::External(req) => (
                    req.name,
                    matches!(req.source, project::Source::Registry(_)),
                    req.version
                        .as_ref()
                        .is_none_or(|v| v == &crate::format::semver::VersionReq::STAR),
                ),
                project::Target::Member(member) => (*member, false, true),
                project::Target::Crate(_) => continue,
            };
            if !star
                || target == unit.package
                || (policy.wildcard_paths
                    && !registry
                    && (package.publish.as_ref().is_some_and(Vec::is_empty) || dep.class == project::DepClass::Test))
            {
                continue;
            }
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
