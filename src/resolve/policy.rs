//! Resolve filters. Describes versions removed by policy and root `[patch]` for one package,
//! before the solver reads them. Also the part of the graph that the supply-chain rules judge.

use std::sync::Arc;

use super::{Candidate, Index, Key, Logged, Policy, Prefer, Record, ResolveRequest, Solution, Versions, Written};
use crate::{
    diagnostic::Diagnostic,
    format::semver::{Bucket, Version, VersionReq},
    model::{Interner, Sym, hash::FastMap},
    project::{Dep, Patch, Scope, Source, Target, supply},
};

/// A filter that removes a candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    /// A version ban of the root supply-chain policy, by its index.
    Denied(usize),
    /// The record holds what the encoding cannot state.
    Unsupported,
    /// It comes from the source of a `[patch]` entry of its name, and the `version` of the entry does not match it.
    Patch,
    /// The version does not fix the requested advisory.
    Advisory,
    /// Its registry yanked it.
    Yanked,
    /// Its `rust-version` is above the MSRV bound of the `msrv` solution.
    Msrv,
    /// Its `rust-version` is above the release of the `build` toolchain of the `default` solution.
    Toolchain,
    /// It is newer than `min-publish-age`, or its publish time is unknown.
    PublishAge,
    /// Its bucket holds the version that `sr update --precise` pins, and it is another version.
    Precise,
    /// The checksum log of its registry does not hold it.
    Log,
    /// Its publisher is weaker than a publish before it: `token` after a trusted publish, or another repository.
    Publisher,
}

/// A candidate that a filter removed: its index among the candidates, and the filter. The candidate and the policy hold
/// the rest of what an explanation names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exclusion {
    /// The candidate, as an index into the candidates.
    pub index: usize,
    /// The filter that removed it.
    pub filter: Filter,
}

/// What the filters left of the versions of one package.
#[derive(Debug, Default)]
pub struct Filtered {
    /// Whether each candidate stays, in their order.
    pub kept: Vec<bool>,
    /// Each candidate that a filter removed.
    pub excluded: Vec<Exclusion>,
    /// A warning for each locked version that its registry yanked (SR6002).
    pub warnings: Vec<Diagnostic>,
}

impl ResolveRequest {
    /// Filters the versions of one package, which one index file lists, at the instant `now` (seconds since the Unix
    /// epoch, UTC). Versions in `locked`, and staged versions, bypass `yanked`, `log`, `publisher`, and
    /// `publish-age` filters, but never patch, `msrv`, or `toolchain` filters. A lock builds with its solution's
    /// toolchain. The version that `--precise` pins is in `locked`, and an entry of `[policy.allow]
    /// publisher` is exempt from `publisher`.
    ///
    /// # Errors
    ///
    /// SR6001 when the age policy applies to a candidate and no candidate has a publish time: the registry serves none.
    pub fn filter(
        &self,
        names: &Interner,
        candidates: &[Candidate],
        now: i64,
        prefer: &Prefer,
    ) -> Result<Filtered, Diagnostic> {
        let mut filtered = Filtered {
            kept: vec![true; candidates.len()],
            ..Filtered::default()
        };
        let Some(first) = candidates.first() else {
            return Ok(filtered);
        };
        // The versions of one package share its name and source, so each rule of the package is found once.
        let name = names.text(first.name);
        // A native registry pin limits this registry. A path or git version constrains only the edge it replaces.
        let pin_version = self
            .patch(names, &first.source, first.name)
            .filter(|patch| patch.source == first.source)
            .and_then(|patch| patch.version.as_ref());
        let bans: Vec<_> = self
            .policy
            .denied
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.name == first.name && rule.via.is_empty() && now >= rule.after)
            .collect();
        let age = self.age(name, first, now);
        let trusting = !self.covers("publisher", name, first, now);
        let (locked, pin) = (
            prefer.versions(&first.source, first.name),
            prefer.pinned(&first.source, first.name),
        );
        let repair = prefer.repair(&first.source, first.name);
        let timed = candidates.iter().any(|candidate| candidate.published.is_some());
        for (index, candidate) in candidates.iter().enumerate() {
            let held = locked.contains(&candidate.version);
            let above = |bound: &Version| candidate.rust_version.as_ref().is_some_and(|needs| needs > bound);
            let unpatched = pin_version.is_some_and(|version| !version.matches(&candidate.version));
            let young = age.as_ref().is_some_and(|(span, exempt)| {
                !exempt.iter().any(|version| version.matches(&candidate.version))
                    && (candidate.published).is_none_or(|published| published.saturating_add(*span) > now)
            });
            let other = pin.is_some_and(|pin| {
                *pin != candidate.version && pin.compat_bucket() == candidate.version.compat_bucket()
            });
            let filter = if candidate.unsupported.is_some() {
                Some(Filter::Unsupported)
            } else if let Some(&(index, _)) = bans
                .iter()
                .find(|(_, rule)| rule.version.as_ref().is_none_or(|v| v.matches(&candidate.version)))
            {
                Some(Filter::Denied(index))
            } else if unpatched {
                Some(Filter::Patch)
            } else if repair.is_some_and(|(issue, versions)| {
                if held && !issue.affects(&candidate.version, None, None) {
                    return false;
                }
                let floor = versions
                    .iter()
                    .find(|v| v.compat_bucket() == candidate.version.compat_bucket())
                    .or_else(|| versions.first());
                floor.is_some_and(|floor| candidate.version <= *floor)
                    || !issue.patched.iter().any(|range| range.matches(&candidate.version))
            }) {
                Some(Filter::Advisory)
            } else if other {
                Some(Filter::Precise)
            } else if self.policy.msrv.as_ref().is_some_and(|(bound, _)| above(bound)) {
                Some(Filter::Msrv)
            } else if self.policy.toolchain.as_ref().is_some_and(above) {
                Some(Filter::Toolchain)
            } else if candidate.log == Logged::Absent {
                Some(Filter::Log)
            } else if held || candidate.log == Logged::Staged {
                None
            } else if candidate.yanked {
                Some(Filter::Yanked)
            } else if trusting && matches!(&candidate.log, Logged::Entry(entry) if entry.weaker.is_some()) {
                Some(Filter::Publisher)
            } else if young {
                if !timed {
                    return Err(untimed(names, candidate));
                }
                Some(Filter::PublishAge)
            } else {
                None
            };
            if let Some(filter) = filter {
                filtered.kept[index] = false;
                filtered.excluded.push(Exclusion { index, filter });
            } else if candidate.yanked {
                let message = format!(
                    "`{} {}` is yanked, and it stays because the lock holds it",
                    names.text(candidate.name),
                    candidate.version
                );
                filtered.warnings.push(Diagnostic::warning("SR6002", message));
            }
        }
        Ok(filtered)
    }

    /// Age policy for package `name` of `first` at `now`. Gives `None` if no version is withheld. Otherwise, gives
    /// seconds and requirements that exempt versions. The policy holds back a registry version that no exception
    /// covers, published less than `min-publish-age` before `now`, or at an unknown time. A version that a
    /// first-party requirement of `=` comparators only matches is exempt, because it carries the intent of the user.
    fn age(&self, name: &str, first: &Candidate, now: i64) -> Option<(i64, Vec<&VersionReq>)> {
        let span = i64::try_from(self.policy.min_publish_age).unwrap_or(i64::MAX);
        if !matches!(first.source, Source::Registry(_)) || span <= 0 || self.covers("publish-age", name, first, now) {
            return None;
        }
        let exempt = (self.requirements.iter())
            .filter_map(|requirement| match &requirement.dep.target {
                Target::External(written) if written.name == first.name => written.version.as_ref(),
                _ => None,
            })
            .filter(|version| version.is_exact())
            .collect();
        Some((span, exempt))
    }

    /// Whether an unexpired `[policy.allow]` entry for `rule` at `now` covers package `name` of `first`. Matches by
    /// package name or registry.
    fn covers(&self, rule: &str, name: &str, first: &Candidate, now: i64) -> bool {
        (self.policy.allow.iter()).any(|entry| {
            entry.rule == rule
                && entry.expires.is_none_or(|expires| now < expires)
                && match (&entry.scope, &first.source) {
                    (Scope::Package(package), _) => package == name,
                    (Scope::Registry(scope), Source::Registry(registry)) => **scope == **registry,
                    (Scope::Registry(_), _) => false,
                }
        })
    }
}

impl Patch {
    /// A native replacement wins outright. A registry overlay competes with published versions.
    /// A lock or an exact edge can decide without consulting the registry.
    pub(super) fn preferred(
        &self,
        prefer: &Prefer,
        (original, name, requirement): (&Source, Sym, Option<&VersionReq>),
        version: &Version,
    ) -> Option<bool> {
        if self.from.is_none()
            || self.source == *original
            || requirement.is_some_and(VersionReq::is_exact)
            || prefer.versions(&self.source, name).contains(version)
        {
            return Some(true);
        }
        prefer
            .versions(original, name)
            .iter()
            .find(|held| prefer.takes((original, name), requirement, held))
            .map(|held| held == version)
    }

    /// The replacement must satisfy the edge and its own declared version.
    pub(super) fn accepts(&self, requirement: Option<&VersionReq>, version: Option<&Version>) -> bool {
        match version {
            Some(version) => {
                requirement.is_none_or(|wanted| wanted.matches(version))
                    && self.version.as_ref().is_none_or(|wanted| wanted.matches(version))
            }
            None => requirement.is_none() && self.version.is_none(),
        }
    }
}

impl ResolveRequest {
    /// The domain has at most one patch for each package and registry. A native wildcard occupies the whole name.
    pub(super) fn patch(&self, names: &Interner, source: &Source, name: Sym) -> Option<&Patch> {
        if self.patches.is_empty() {
            return None;
        }
        let Source::Registry(registry) = self.indexed(source) else {
            return None;
        };
        let package = names.text(name);
        let index = self
            .patches
            .binary_search_by(|patch| {
                patch.name.as_str().cmp(package).then_with(|| {
                    patch
                        .from
                        .as_deref()
                        .map_or(std::cmp::Ordering::Equal, |from| from.cmp(registry))
                })
            })
            .ok()?;
        Some(&self.patches[index])
    }

    /// A path replacement can bind a member directly. Both package identity and version must match.
    pub(super) fn bound_member(
        &self,
        names: &Interner,
        (source, name, requirement): (&Source, Sym, Option<&VersionReq>),
    ) -> Option<&super::Member> {
        let patch = self.patch(names, source, name)?;
        self.patch_member(patch)
            .filter(|member| member.name == name && patch.accepts(requirement, member.version.as_ref()))
    }

    /// The member whose directory `patch` names.
    pub(super) fn patch_member(&self, patch: &Patch) -> Option<&super::Member> {
        self.member_at(&patch.source)
    }

    /// The member whose directory `source` names.
    pub(super) fn member_at(&self, source: &Source) -> Option<&super::Member> {
        let Source::Path(dir) = source else { return None };
        // Discovery sorts directories. A domain request keeps that order.
        let at = self
            .roots
            .binary_search_by(|member| member.dir.as_path().cmp(std::path::Path::new(dir)))
            .ok()?;
        Some(&self.roots[at])
    }

    /// Whether duplicate policy forbids buckets `a` and `b` of `name` together at `now`. `deny` forbids
    /// every pair. `deny-public` forbids pairs behind native `public` edges. An entry of `[policy.allow] duplicates`
    /// that names both buckets allows the pair.
    pub(super) fn forbids(&self, names: &Interner, name: Sym, a: Bucket, b: Bucket, now: i64) -> bool {
        self.denies_duplicates(Some(name)) && !self.allows(names.text(name), a, b, now)
    }

    /// Whether the policy forbids duplicate buckets of `name` before exceptions apply. `None` asks about any name.
    pub(super) fn denies_duplicates(&self, name: Option<Sym>) -> bool {
        self.policy.duplicates == "deny"
            || (self.policy.duplicates == "deny-public"
                && (self.requirements.iter()).any(|requirement| {
                    requirement.dep.spec().public
                        && matches!(&requirement.dep.target, Target::External(written)
                            if name.is_none_or(|name| written.name == name))
                }))
    }

    fn allows(&self, name: &str, a: Bucket, b: Bucket, now: i64) -> bool {
        (self.policy.allow.iter()).any(|entry| entry.allows(name, &[a, b], now))
    }

    /// Duplicate policy reports for `solution` at `now`. SR6004 warns about allowed duplicates unless a
    /// `[policy.allow] duplicates` entry covers them. SR6005 reports entries naming absent buckets. An `imported`
    /// entry from `sr import` instead warns when its Cargo lock duplicate disappears. Thus, version moves never fail
    /// on that entry.
    pub(super) fn duplicates(&self, names: &Interner, solution: &Solution, now: i64) -> Vec<Diagnostic> {
        // The records of each name, a run: the solution sorts its records by name.
        let named = (solution.records()).chunk_by(|a, b| a.candidate().name == b.candidate().name);
        let bucket = |record: &Record| record.candidate().version.compat_bucket();
        let mut reports = Vec::new();
        for run in named.clone() {
            let name = names.text(run[0].candidate().name);
            let pairs =
                (run.iter().enumerate()).flat_map(|(at, a)| run[at + 1..].iter().map(move |b| (bucket(a), bucket(b))));
            if !pairs.into_iter().any(|(a, b)| !self.allows(name, a, b, now)) {
                continue;
            }
            let packages: Vec<(Version, Source)> = (run.iter())
                .map(|record| (record.candidate().version.clone(), record.candidate().source.clone()))
                .collect();
            let mut warning = Diagnostic::warning("SR6004", duplicated(name, "the solution", &packages));
            for requirement in &self.requirements {
                if matches!(&requirement.dep.target, Target::External(written) if names.text(written.name) == name) {
                    let Key { manifest, path } = &requirement.id;
                    warning = warning.note(format!("`{manifest}` writes a requirement at `{path}`"));
                }
            }
            let mut buckets: Vec<Bucket> = run.iter().map(bucket).collect();
            buckets.sort_unstable();
            buckets.dedup();
            reports.push(warning.help(consolidate(name, &buckets)));
        }
        for entry in &self.policy.allow {
            let Scope::Package(package) = &entry.scope else {
                continue;
            };
            if entry.rule != "duplicates" || entry.expires.is_some_and(|expires| expires <= now) {
                continue;
            }
            let held: Vec<Bucket> = (named.clone())
                .filter(|run| names.text(run[0].candidate().name) == package)
                .flat_map(|run| run.iter().map(bucket))
                .collect();
            let missing: Vec<String> = (entry.buckets.iter())
                .filter(|bucket| !held.contains(bucket))
                .map(ToString::to_string)
                .collect();
            if !missing.is_empty() {
                let message = format!(
                    "the entry of `{package}` in `[policy.allow] duplicates` names a bucket that the solution does not \
                     hold: {}",
                    missing.join(", ")
                );
                let help = "remove the entry, or each bucket that the solution does not hold";
                reports.push(match entry.imported() {
                    true => Diagnostic::warning("SR6005", message).help(help),
                    false => Diagnostic::error("SR6005", message).help(help),
                });
            }
        }
        reports
    }
}

/// The message of a duplicate of the package `name` in `place` (SR6004): the version of each of its `packages`, then the
/// text of its source, as in the identity of a record.
pub(crate) fn duplicated(name: &str, place: &str, packages: &[(Version, Source)]) -> String {
    let listed: Vec<String> = (packages.iter())
        .map(|(version, source)| format!("{version}{}", super::lock::source_suffix(source)))
        .collect();
    format!(
        "`{name}` has {} packages in {place}: {}",
        packages.len(),
        listed.join(", ")
    )
}

/// The help of a duplicate of the package `name` in `buckets`, sorted and each once (SR6004): an entry of
/// `[policy.allow] duplicates` that allows it, or one bucket for each requirement. Packages of one bucket differ in
/// their source, so the help moves each requirement to one source.
pub(crate) fn consolidate(name: &str, buckets: &[Bucket]) -> String {
    let one = match buckets {
        [_] => "source",
        _ => "bucket",
    };
    format!("{}, or move each requirement to one {one}", allowance(name, buckets))
}

/// The fix that allows a duplicate of the package `name` in `buckets`, in their order: an entry of `[policy.allow]
/// duplicates`.
pub(super) fn allowance(name: &str, buckets: &[Bucket]) -> String {
    let quoted: Vec<String> = buckets.iter().map(|bucket| format!("\"{bucket}\"")).collect();
    format!(
        "allow it with `{{ package = \"{name}\", buckets = [{}], reason = \"…\" }}` in `[policy.allow] duplicates`",
        quoted.join(", ")
    )
}

impl Policy {
    /// Creates a resolver policy with the given duplicate rule and minimum publication age in seconds.
    #[must_use]
    pub const fn new(duplicates: &'static str, min_publish_age: u64) -> Self {
        Self {
            duplicates,
            min_publish_age,
            denied: Vec::new(),
            features: Vec::new(),
            judged: Vec::new(),
            allow: Vec::new(),
            msrv: None,
            toolchain: None,
        }
    }

    pub(super) fn edge_bans(&self, parent: Sym, name: Sym, now: i64) -> impl Iterator<Item = &super::Denied> {
        self.denied
            .iter()
            .filter(move |r| r.name == name && now >= r.after && !r.via.is_empty() && !r.via.contains(&parent))
    }

    pub(super) fn excludes_feature(&self, names: &Interner, candidate: &Candidate, feature: Sym, now: i64) -> bool {
        self.features.iter().any(|(rule, after)| {
            now >= *after
                && rule.package == names.text(candidate.name)
                && rule.version.as_ref().is_none_or(|r| r.matches(&candidate.version))
                && rule.excludes(names.text(feature))
        })
    }

    /// A warning for each entry of `[policy.allow]` that expired at `now` (SR6003): it applies to nothing.
    #[must_use]
    pub fn expired(&self, now: i64) -> Vec<Diagnostic> {
        (self.allow.iter())
            .filter(|entry| entry.expires.is_some_and(|expires| expires <= now))
            .map(|entry| {
                let (Scope::Package(scope) | Scope::Registry(scope)) = &entry.scope;
                let message = format!(
                    "the entry of `{scope}` in `[policy.allow] {}` expired, so it applies to nothing",
                    entry.rule
                );
                Diagnostic::warning("SR6003", message).help("remove it, or move its `expires` date")
            })
            .collect()
    }
}

/// The part of a graph that a target of the supply-chain rules can have. An edge that no such target has binds a member,
/// so it asks for no package. It keeps its place, so each fact of a conflict still names its edge in the whole graph.
pub(super) struct Judged<'a, I> {
    index: I,
    policy: &'a Policy,
    records: FastMap<(Source, Sym), Arc<Versions>>,
    /// Whether no judged target has an edge with the condition, by its text.
    conditions: FastMap<String, bool>,
    /// Whether an edge left the graph.
    pub(super) struck: bool,
}

impl<'a, I> Judged<'a, I> {
    pub(super) fn new(index: I, policy: &'a Policy) -> Self {
        Self {
            index,
            policy,
            records: FastMap::default(),
            conditions: FastMap::default(),
            struck: false,
        }
    }

    fn spare(&mut self, dep: &Dep) -> bool {
        let spec = dep.spec();
        let (Some(when), Some(text)) = (spec.condition(), spec.target_key()) else {
            return false;
        };
        if let Some(&spare) = self.conditions.get(text) {
            return spare;
        }
        let spare = !supply::judges(&self.policy.judged, when);
        self.conditions.insert(text.to_owned(), spare);
        spare
    }

    pub(super) fn strike(&mut self, dep: &mut Dep) {
        if self.spare(dep) {
            dep.target = Target::Member(dep.name);
            self.struck = true;
        }
    }
}

impl<I: Index> Index for Judged<'_, I> {
    fn versions(&mut self, source: &Source, name: Sym) -> Result<Arc<Versions>, Diagnostic> {
        let key = (source.clone(), name);
        if let Some(held) = self.records.get(&key) {
            return Ok(Arc::clone(held));
        }
        let mut versions = self.index.versions(source, name)?;
        if (versions.candidates().iter().flat_map(|candidate| &candidate.deps)).any(|dep| self.spare(dep)) {
            let mut candidates = versions.candidates().to_vec();
            for dep in candidates.iter_mut().flat_map(|candidate| &mut candidate.deps) {
                self.strike(dep);
            }
            versions = Arc::new(Versions::new(candidates));
        }
        self.records.insert(key, Arc::clone(&versions));
        Ok(versions)
    }

    fn want(&mut self, written: Written<'_>) {
        self.index.want(written);
    }
}

/// SR6001 for the registry of `candidate`, which serves no publish time.
fn untimed(names: &Interner, candidate: &Candidate) -> Diagnostic {
    let registry = match &candidate.source {
        Source::Registry(registry) => registry,
        _ => "",
    };
    let message = format!(
        "registry `{registry}` serves no publish time for `{}`, so `min-publish-age` cannot hold back its new versions",
        names.text(candidate.name)
    );
    let help = format!(
        "exempt the registry with `{{ registry = \"{registry}\", reason = \"…\" }}` in `[policy.allow] publish-age`, \
         or set `min-publish-age = \"0\"`"
    );
    Diagnostic::error("SR6001", message).help(help)
}
